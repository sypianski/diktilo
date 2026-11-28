//! Dyspozytor komend okna: `dispatch(nazwa, args JSON) -> JSON | CommandError`.
//!
//! Wszystko idzie przez [`Core`] (walidacja configu, trybów, celów zapisu, reguła klucz↔adres) —
//! komendy nie przyjmują ścieżek ani poleceń poza tym, co rdzeń sam waliduje. Nazwy komend i
//! argumentów = `ui/js/bridge.js` (test `bridge_contract.rs`).

use std::sync::{Arc, Mutex, OnceLock};

use diktilo_core::api::{Core, RecordingState};
use diktilo_core::config::Config;
use diktilo_core::error::{CommandError, FieldError};
use diktilo_core::modes::{ModesFile, OutputProfile, SaveTarget};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::fidbek_window::{self, ApproveArgs, Gate, SendArgs};
use crate::tikety;
use crate::service::{Ctl, ServiceLink, ServiceStatus};

/// Komendy z `bridge.js`, których rdzeń nie ma — w Tauri ukryte przez `Bridge.caps`
/// (`reorder_modes` → `caps.reorder`, `paste_text` → `caps.paste`, `list_audio_devices`/`mic_test` → `caps.audio`, TASK-66.5,
/// `copy_to_clipboard` → `caps.clipboard`, TASK-66.6: „Kopiuj tekst” w oknie fidbeku; bez komendy UI używa `navigator.clipboard`).
/// Dyspozytor ich nie zna.
pub const UNSUPPORTED_COMMANDS: &[&str] = &[
    "reorder_modes",
    "paste_text",
    "list_audio_devices",
    "mic_test",
    "copy_to_clipboard",
];

/// Klucze dodawane do odpowiedzi `get_config` poza `Config` (UI: wersja w Ustawieniach,
/// chipy zakończeń w panelu, `hotkey_label`/`hotkey_kind` — podpowiedź skrótu zależna od
/// backendu, TASK-65.3). `set_config` je usuwa przed odczytem `Config`.
pub const UI_EXTRA_KEYS: &[&str] = &["version", "finish_chips", "hotkey_label", "hotkey_kind"];

/// Maksymalny rozmiar strony historii w jednej odpowiedzi.
pub const MAX_PAGE: usize = 1_000;
/// Domyślny rozmiar strony (jak `bridge.js`).
pub const DEFAULT_PAGE: usize = 50;

/// Chip zakończenia nagrania w panelu (`finish_chips` w `get_config`).
/// Rdzeń Linuksa nie ma jeszcze skrótów zakończeń (macOS: „Kopiuj”, „Zapisz”…) — lista pusta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishChip {
    pub id: String,
    pub icon: String,
    pub keys: String,
    pub label: String,
}

/// Rdzeń + stan widziany przez okno.
pub struct GuiCore {
    core: Arc<Core>,
    state: Mutex<RecordingState>,
    version: String,
    finish_chips: Vec<FinishChip>,
    /// Id trybu domyślnego (F7, TASK-57): wczytany raz przy starcie i odświeżany po komendach
    /// zmieniających tryby — pompa zdarzeń nie czyta `tryby.toml` przy każdym `Result`.
    default_mode: Mutex<Option<String>>,
    /// Okno jako interfejs usługi (TASK-65.1): ustawiane, gdy okno NIE ma własnego demona
    /// (flaga tylko-interfejs albo zajęta blokada). Wtedy nagrywanie idzie przez `ctl` mostu,
    /// a zapis ustawień zgłasza się do [`ServiceLink::config_saved`] (TASK-65.4).
    service: OnceLock<Arc<ServiceLink>>,
    /// Prośba formularza fidbeku o zamknięcie (`fidbek_close`); odbiera ją powłoka okna.
    fidbek_gate: Arc<Gate>,
    /// Aplikacja Tikety (TASK-86): prośba o wyjście i strażnik pulsu UI; powłoka pyta [`tikety::Shell::should_exit`].
    tikety: Arc<tikety::Shell>,
}

#[derive(Deserialize)]
struct ConfigArgs {
    config: Value,
}

#[derive(Deserialize)]
struct ProfileArgs {
    profile: OutputProfile,
}

#[derive(Deserialize)]
struct TargetArgs {
    target: SaveTarget,
}

#[derive(Deserialize)]
struct IdArgs {
    id: String,
}

/// `tikety_puls {input}` — `input` = od poprzedniego pulsu user coś nacisnął.
#[derive(Deserialize)]
struct PulseArgs {
    #[serde(default)]
    input: bool,
}

#[derive(Deserialize)]
struct PageArgs {
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
}

fn page_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_PAGE).min(MAX_PAGE)
}

fn parse<T: DeserializeOwned>(cmd: &str, args: Value) -> Result<T, CommandError> {
    let args = if args.is_null() { json!({}) } else { args };
    serde_json::from_value(args).map_err(|e| {
        CommandError::Invalid(vec![FieldError::new(
            "args",
            format!("niepoprawne argumenty komendy {cmd}: {e}"),
        )])
    })
}

/// Katalog stanu, w którym demon zostawia oczekujący fidbek (`DIKTILO_STATE_DIR` albo domyślny).
fn fidbek_state_dir() -> Result<std::path::PathBuf, CommandError> {
    diktilo_core::paths::state_dir()
        .ok_or_else(|| CommandError::Failed("brak katalogu stanu (HOME?)".into()))
}

fn to_json<T: Serialize>(v: T) -> Result<Value, CommandError> {
    serde_json::to_value(v).map_err(|e| CommandError::Failed(format!("serializacja: {e}")))
}

/// `Config` z obiektu wysłanego przez UI (`bridge.js` scala patch z `get_config`, więc
/// przychodzą też [`UI_EXTRA_KEYS`] — usuwane tutaj).
pub fn config_from_ui(v: Value) -> Result<Config, CommandError> {
    let Value::Object(mut map) = v else {
        return Err(CommandError::Invalid(vec![FieldError::new(
            "config",
            "config musi być obiektem",
        )]));
    };
    for k in UI_EXTRA_KEYS {
        map.remove(*k);
    }
    serde_json::from_value(Value::Object(map)).map_err(|e| {
        CommandError::Invalid(vec![FieldError::new(
            "config",
            format!("niepoprawny config: {e}"),
        )])
    })
}

impl GuiCore {
    pub fn new(core: Arc<Core>) -> Self {
        let default_mode = core.default_mode_id();
        Self {
            default_mode: Mutex::new(default_mode),
            core,
            state: Mutex::new(RecordingState::Idle),
            version: env!("CARGO_PKG_VERSION").to_string(),
            finish_chips: Vec::new(),
            service: OnceLock::new(),
            fidbek_gate: Arc::new(Gate::default()),
            tikety: Arc::new(tikety::Shell::default()),
        }
    }

    /// Stan aplikacji Tikety (TASK-86): wyjście na prośbę UI i strażnik (powłoka sprawdza co [`tikety::GUARD_EVERY`]).
    pub fn tikety(&self) -> &Arc<tikety::Shell> {
        &self.tikety
    }

    /// Flaga zamknięcia formularza fidbeku (powłoka sprawdza ją co kilkaset ms).
    pub fn fidbek_gate(&self) -> &Arc<Gate> {
        &self.fidbek_gate
    }

    /// Przełącza okno w tryb interfejsu usługi (raz; kolejne wywołania ignorowane).
    pub fn set_service_link(&self, link: Arc<ServiceLink>) {
        let _ = self.service.set(link);
    }

    /// Połączenie z usługą, gdy okno jest jej interfejsem.
    pub fn service_link(&self) -> Option<&Arc<ServiceLink>> {
        self.service.get()
    }

    /// Stan usługi dla okna (`get_service`); z własnym demonem — [`ServiceStatus::own_daemon`].
    pub fn service_status(&self) -> ServiceStatus {
        self.service_link()
            .map_or_else(ServiceStatus::own_daemon, |l| l.status())
    }

    /// Zapis ustawień udany → w trybie interfejsu usługa ma je zastosować (TASK-65.4).
    fn saved<T>(&self, r: Result<T, CommandError>) -> Result<T, CommandError> {
        if r.is_ok() {
            if let Some(l) = self.service_link() {
                l.config_saved();
            }
        }
        r
    }

    async fn start(&self) -> Result<(), CommandError> {
        match self.service_link() {
            Some(l) => l.control(l.start_cmd()),
            None => self.core.start_recording().await,
        }
    }

    async fn stop(&self) -> Result<(), CommandError> {
        match self.service_link() {
            Some(l) => l.control(Ctl::Stop),
            None => self.core.stop_recording().await,
        }
    }

    async fn cancel(&self) -> Result<(), CommandError> {
        match self.service_link() {
            Some(l) => l.control(Ctl::Cancel),
            None => self.core.cancel_recording().await,
        }
    }

    pub fn core(&self) -> &Arc<Core> {
        &self.core
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    /// Ostatni stan nagrywania (ze zdarzeń; [`crate::events::pump`] go aktualizuje).
    pub fn state(&self) -> RecordingState {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_state(&self, s: RecordingState) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    /// Id trybu domyślnego z pamięci (do `mode` w zdarzeniu `result`).
    pub fn default_mode(&self) -> Option<String> {
        self.default_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Zapamiętuje tryb domyślny z wyniku komendy zmieniającej tryby.
    fn remember_modes(&self, f: &ModesFile) {
        *self.default_mode.lock().unwrap_or_else(|e| e.into_inner()) =
            f.default_profile().map(|p| p.id.clone());
    }

    /// Wynik komendy zmieniającej tryby → odśwież cache trybu domyślnego → JSON.
    fn modes_changed(&self, r: Result<ModesFile, CommandError>) -> Result<Value, CommandError> {
        let f = r?;
        self.remember_modes(&f);
        to_json(f)
    }

    /// Przycisk Start/Stop (tray): nagrywa → stop, inaczej → start.
    pub async fn toggle_recording(&self) -> Result<(), CommandError> {
        if self.state() == RecordingState::Recording {
            self.stop().await
        } else {
            self.start().await
        }
    }

    /// `get_config` dla UI: `Config` z zamaskowanymi kluczami + `version` + `finish_chips` + `hotkey_label`/`hotkey_kind`.
    pub async fn get_config(&self) -> Result<Value, CommandError> {
        let cfg = self.core.get_config().await?;
        // etykieta skrótu liczona w rdzeniu z rzeczywistego backendu (pad → przyciski pada)
        let label = diktilo_core::hotkey::label::hotkey_label(&cfg);
        let mut v = to_json(cfg)?;
        if let Value::Object(m) = &mut v {
            m.insert("hotkey_label".into(), Value::String(label.label));
            m.insert(
                "hotkey_kind".into(),
                Value::String(label.kind.as_str().into()),
            );
            m.insert("version".into(), Value::String(self.version.clone()));
            m.insert("finish_chips".into(), to_json(&self.finish_chips)?);
        }
        Ok(v)
    }

    /// Wykonuje komendę `cmd` z argumentami `args` (obiekt JSON z `invoke`; `null` = brak).
    pub async fn dispatch(&self, cmd: &str, args: Value) -> Result<Value, CommandError> {
        let core = &self.core;
        match cmd {
            "get_config" => self.get_config().await,
            "set_config" => {
                let a: ConfigArgs = parse(cmd, args)?;
                self.saved(core.set_config(config_from_ui(a.config)?).await)?;
                Ok(Value::Null)
            }
            "list_modes" => self.modes_changed(core.list_modes().await),
            "add_mode" => {
                let a: ProfileArgs = parse(cmd, args)?;
                self.modes_changed(self.saved(core.add_mode(a.profile).await))
            }
            "update_mode" => {
                let a: ProfileArgs = parse(cmd, args)?;
                self.modes_changed(self.saved(core.update_mode(a.profile).await))
            }
            "remove_mode" => {
                let a: IdArgs = parse(cmd, args)?;
                self.modes_changed(self.saved(core.remove_mode(&a.id).await))
            }
            "set_default_mode" => {
                let a: IdArgs = parse(cmd, args)?;
                self.modes_changed(self.saved(core.set_default_mode(&a.id).await))
            }
            "list_targets" => to_json(core.list_targets().await?),
            "add_target" => {
                let a: TargetArgs = parse(cmd, args)?;
                to_json(self.saved(core.add_target(a.target).await)?)
            }
            "update_target" => {
                let a: TargetArgs = parse(cmd, args)?;
                to_json(self.saved(core.update_target(a.target).await)?)
            }
            "remove_target" => {
                let a: IdArgs = parse(cmd, args)?;
                to_json(self.saved(core.remove_target(&a.id).await)?)
            }
            "history_list" => {
                let a: PageArgs = parse(cmd, args)?;
                to_json(core.history_list(a.offset, page_limit(a.limit)).await?)
            }
            "history_search" => {
                let a: SearchArgs = parse(cmd, args)?;
                to_json(
                    core.history_search(&a.query, a.offset, page_limit(a.limit))
                        .await?,
                )
            }
            "history_count" => to_json(core.history_count().await?),
            "history_delete" => {
                let a: IdArgs = parse(cmd, args)?;
                core.history_delete(&a.id).await?;
                Ok(Value::Null)
            }
            "start_recording" => {
                self.start().await?;
                Ok(Value::Null)
            }
            "stop_recording" => {
                self.stop().await?;
                Ok(Value::Null)
            }
            "cancel_recording" => {
                self.cancel().await?;
                Ok(Value::Null)
            }
            "get_state" => Ok(json!({ "state": self.state() })),
            // TASK-80: czy tło terminala (domyślny profil Konsole, który `sunilo` przestawia dniem i nocą)
            // jest ciemne — okno na Decku idzie za tym w trybie „Auto”, bo pod gamescope
            // `prefers-color-scheme` zawsze mówi „jasny”. `null` = nie wiadomo (okno zostaje przy systemowym).
            "terminal_theme" => {
                let dark = tokio::task::spawn_blocking(diktilo_core::overlay::theme::default_terminal_is_dark)
                    .await
                    .map_err(|e| CommandError::Failed(format!("motyw terminala: {e}")))?;
                Ok(json!({ "dark": dark }))
            }
            "get_service" => to_json(self.service_status()),
            "start_service" => match self.service_link() {
                Some(l) => {
                    l.start().await?;
                    to_json(l.status())
                }
                None => Err(CommandError::Failed(
                    "okno ma własnego demona dyktowania — usługa nie jest potrzebna".into(),
                )),
            },
            "fidbek_pending" => Ok(fidbek_window::pending(&fidbek_state_dir()?)),
            "fidbek_send" => {
                let a: SendArgs = parse(cmd, args)?;
                let dir = fidbek_state_dir()?;
                let root = core.get_config().await?.fidbek_root_path();
                // zapis prośby i kopia zrzutu (~1 MB) poza wątkiem runtime
                tokio::task::spawn_blocking(move || fidbek_window::send(&dir, &root, &a))
                    .await
                    .map_err(|e| CommandError::Failed(format!("wysyłka fidbeku: {e}")))?
            }
            "fidbek_reply" => {
                let a: IdArgs = parse(cmd, args)?;
                let root = core.get_config().await?.fidbek_root_path();
                Ok(fidbek_window::reply(&root, &a.id))
            }
            "fidbek_approve" => {
                let a: ApproveArgs = parse(cmd, args)?;
                let root = core.get_config().await?.fidbek_root_path();
                tokio::task::spawn_blocking(move || fidbek_window::approve(&root, &a))
                    .await
                    .map_err(|e| CommandError::Failed(format!("zatwierdzenie fidbeku: {e}")))?
            }
            "fidbek_dismiss" => {
                let a: IdArgs = parse(cmd, args)?;
                fidbek_window::dismiss(&fidbek_state_dir()?, &a.id)?;
                Ok(Value::Null)
            }
            "fidbek_close" => {
                fidbek_window::close(&fidbek_state_dir()?, &self.fidbek_gate);
                Ok(Value::Null)
            }
            // TASK-86: aplikacja Tikety (`diktilo-okno --tikety`)
            "tikety_lista" => {
                let root = core.get_config().await?.fidbek_root_path();
                let dir = fidbek_state_dir()?;
                tokio::task::spawn_blocking(move || tikety::hide_dismissed(tikety::list_local(&root), &dir))
                    .await
                    .map_err(|e| CommandError::Failed(format!("lista tiketów: {e}")))
            }
            "tikety_odrzuc" => {
                let a: IdArgs = parse(cmd, args)?;
                tikety::dismiss(&fidbek_state_dir()?, &a.id)
            }
            "tikety_anuluj" => {
                let a: tikety::CancelArgs = parse(cmd, args)?;
                let root = core.get_config().await?.fidbek_root_path();
                tikety::cancel(&root, &a)
            }
            "tikety_odswiez" => {
                let root = core.get_config().await?.fidbek_root_path();
                tikety::request_list(&root)
            }
            "tikety_odpowiedz" => {
                let a: IdArgs = parse(cmd, args)?;
                let root = core.get_config().await?.fidbek_root_path();
                tikety::reply(&root, &a.id)
            }
            "tikety_zatwierdz" => {
                let a: tikety::ApproveArgs = parse(cmd, args)?;
                let root = core.get_config().await?.fidbek_root_path();
                tikety::approve(&root, &a)
            }
            "tikety_popraw" => {
                let a: tikety::FixArgs = parse(cmd, args)?;
                let root = core.get_config().await?.fidbek_root_path();
                tikety::fix(&root, &a)
            }
            "tikety_zrzut" => {
                let a: IdArgs = parse(cmd, args)?;
                let dir = fidbek_state_dir()?;
                let root = core.get_config().await?.fidbek_root_path();
                tokio::task::spawn_blocking(move || tikety::shot(&dir, &root, &a.id))
                    .await
                    .map_err(|e| CommandError::Failed(format!("zrzut: {e}")))?
            }
            "tikety_puls" => {
                let a: PulseArgs = parse(cmd, args)?;
                self.tikety.pulse(a.input);
                Ok(Value::Null)
            }
            "tikety_wyjdz" => {
                self.tikety.request_exit();
                Ok(Value::Null)
            }
            other => Err(CommandError::Failed(format!("nieznana komenda: {other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_limit_defaults_and_caps() {
        assert_eq!(page_limit(None), DEFAULT_PAGE);
        assert_eq!(page_limit(Some(7)), 7);
        assert_eq!(page_limit(Some(usize::MAX)), MAX_PAGE);
    }

    #[test]
    fn config_from_ui_strips_extras_and_rejects_non_object() {
        let mut v = serde_json::to_value(Config::default()).unwrap();
        v["version"] = json!("9.9.9");
        v["finish_chips"] = json!([{ "id": "x" }]);
        assert!(config_from_ui(v).is_ok());
        assert!(matches!(
            config_from_ui(json!("tekst")),
            Err(CommandError::Invalid(_))
        ));
    }
}
