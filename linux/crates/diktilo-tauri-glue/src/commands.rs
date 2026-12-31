//! Window command dispatcher: `dispatch(name, JSON args) -> JSON | CommandError`.
//!
//! Everything goes through [`Core`] (validation of the config, modes, write targets, the key↔address rule) —
//! commands accept no paths or commands beyond what the core itself validates. Command and
//! argument names = `ui/js/bridge.js` (test `bridge_contract.rs`).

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

/// Commands from `bridge.js` that the core does not have — hidden in Tauri by `Bridge.caps`
/// (`reorder_modes` → `caps.reorder`, `paste_text` → `caps.paste`, `list_audio_devices`/`mic_test` → `caps.audio`, TASK-66.5,
/// `copy_to_clipboard` → `caps.clipboard`, TASK-66.6: "Kopiuj tekst" (Copy text) in the feedback window; without the command the UI uses `navigator.clipboard`).
/// The dispatcher does not know them.
pub const UNSUPPORTED_COMMANDS: &[&str] = &[
    "reorder_modes",
    "paste_text",
    "list_audio_devices",
    "mic_test",
    "copy_to_clipboard",
];

/// Keys added to the `get_config` response beyond `Config` (UI: the version in Settings,
/// finish chips in the panel, `hotkey_label`/`hotkey_kind` — the shortcut hint depending on the
/// backend, TASK-65.3). `set_config` removes them before reading `Config`.
pub const UI_EXTRA_KEYS: &[&str] = &["version", "finish_chips", "hotkey_label", "hotkey_kind"];

/// Maximum history page size in one response.
pub const MAX_PAGE: usize = 1_000;
/// Default page size (like `bridge.js`).
pub const DEFAULT_PAGE: usize = 50;

/// Recording finish chip in the panel (`finish_chips` in `get_config`).
/// The Linux core does not have finish shortcuts yet (macOS: "Kopiuj" (Copy), "Zapisz" (Save)…) — the list is empty.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishChip {
    pub id: String,
    pub icon: String,
    pub keys: String,
    pub label: String,
}

/// Core + the state seen by the window.
pub struct GuiCore {
    core: Arc<Core>,
    state: Mutex<RecordingState>,
    version: String,
    finish_chips: Vec<FinishChip>,
    /// Default mode id (F7, TASK-57): loaded once at startup and refreshed after commands
    /// that change modes — the event pump does not read `tryby.toml` on every `Result`.
    default_mode: Mutex<Option<String>>,
    /// The window as a service interface (TASK-65.1): set when the window has NO daemon of its own
    /// (the interface-only flag or a taken lock). Then recording goes through the bridge `ctl`,
    /// and saving settings is reported to [`ServiceLink::config_saved`] (TASK-65.4).
    service: OnceLock<Arc<ServiceLink>>,
    /// The feedback form's request to close (`fidbek_close`); picked up by the window shell.
    fidbek_gate: Arc<Gate>,
    /// The Tikety app (TASK-86): the exit request and the UI heartbeat guard; the shell asks [`tikety::Shell::should_exit`].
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

/// `tikety_puls {input}` — `input` = the user pressed something since the previous heartbeat.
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

/// State directory in which the daemon leaves pending feedback (`DIKTILO_STATE_DIR` or the default).
fn fidbek_state_dir() -> Result<std::path::PathBuf, CommandError> {
    diktilo_core::paths::state_dir()
        .ok_or_else(|| CommandError::Failed("brak katalogu stanu (HOME?)".into()))
}

fn to_json<T: Serialize>(v: T) -> Result<Value, CommandError> {
    serde_json::to_value(v).map_err(|e| CommandError::Failed(format!("serializacja: {e}")))
}

/// `Config` from an object sent by the UI (`bridge.js` merges the patch with `get_config`, so
/// [`UI_EXTRA_KEYS`] arrive too — removed here).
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

    /// State of the Tikety app (TASK-86): exit on a UI request and the guard (the shell checks every [`tikety::GUARD_EVERY`]).
    pub fn tikety(&self) -> &Arc<tikety::Shell> {
        &self.tikety
    }

    /// Flag for closing the feedback form (the shell checks it every few hundred ms).
    pub fn fidbek_gate(&self) -> &Arc<Gate> {
        &self.fidbek_gate
    }

    /// Switches the window to service-interface mode (once; subsequent calls ignored).
    pub fn set_service_link(&self, link: Arc<ServiceLink>) {
        let _ = self.service.set(link);
    }

    /// Connection to the service when the window is its interface.
    pub fn service_link(&self) -> Option<&Arc<ServiceLink>> {
        self.service.get()
    }

    /// Service state for the window (`get_service`); with its own daemon — [`ServiceStatus::own_daemon`].
    pub fn service_status(&self) -> ServiceStatus {
        self.service_link()
            .map_or_else(ServiceStatus::own_daemon, |l| l.status())
    }

    /// Saving settings succeeded → in interface mode the service must apply them (TASK-65.4).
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

    /// Last recording state (from events; [`crate::events::pump`] updates it).
    pub fn state(&self) -> RecordingState {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_state(&self, s: RecordingState) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = s;
    }

    /// Default mode id from memory (for `mode` in the `result` event).
    pub fn default_mode(&self) -> Option<String> {
        self.default_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Remembers the default mode from the result of a mode-changing command.
    fn remember_modes(&self, f: &ModesFile) {
        *self.default_mode.lock().unwrap_or_else(|e| e.into_inner()) =
            f.default_profile().map(|p| p.id.clone());
    }

    /// Result of a mode-changing command → refresh the default-mode cache → JSON.
    fn modes_changed(&self, r: Result<ModesFile, CommandError>) -> Result<Value, CommandError> {
        let f = r?;
        self.remember_modes(&f);
        to_json(f)
    }

    /// Start/Stop button (tray): recording → stop, otherwise → start.
    pub async fn toggle_recording(&self) -> Result<(), CommandError> {
        if self.state() == RecordingState::Recording {
            self.stop().await
        } else {
            self.start().await
        }
    }

    /// `get_config` for the UI: `Config` with masked keys + `version` + `finish_chips` + `hotkey_label`/`hotkey_kind`.
    pub async fn get_config(&self) -> Result<Value, CommandError> {
        let cfg = self.core.get_config().await?;
        // shortcut label computed in the core from the actual backend (pad → gamepad buttons)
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

    /// Executes command `cmd` with arguments `args` (a JSON object from `invoke`; `null` = none).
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
            // TASK-80: whether the terminal background (the default Konsole profile, which `sunilo` switches day and night)
            // is dark — the window on the Deck follows it in "Auto" mode, because under gamescope
            // `prefers-color-scheme` always says "light". `null` = unknown (the window stays with the system).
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
                // saving the request and copying the screenshot (~1 MB) off the runtime thread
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
            // TASK-86: the Tikety app (`diktilo-okno --tikety`)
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
            // TASK-13: exit from the tiketilo window; called by the remote page (capability `tiketilo-remote`), the shell additionally checks
            // that the call came from the address from the config
            "tikety_wyjdz" | "tiketilo_wyjdz" => {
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
