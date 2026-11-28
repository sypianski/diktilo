//! Publiczne API rdzenia dla okna (Tauri) — TASK-47.
//!
//! - **Zdarzenia** ([`Event`]): `tokio::sync::broadcast`, serializowalne serde (JSON z polem
//!   `type`). Powstają w pętli demona ([`crate::app::App::with_events`]) bez zmiany jego
//!   zachowania: zmiana stanu, tekst na żywo, poziom RMS (~20 Hz), wynik, błąd (po polsku).
//! - **Komendy** ([`Core`]): start/stop/anuluj nagrania (kanał do demona —
//!   [`Core::attach`]), config (odczyt z maskowaniem kluczy, zapis z walidacją, atomowo
//!   `0600`), tryby i cele zapisu ([`crate::modes`]), historia ([`crate::history`]).
//!
//! Zdarzenia nigdy nie zawierają kluczy API (config nie jest w nich przesyłany).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};

use crate::app::App;
use crate::config::Config;
use crate::error::{CommandError, Result};
use crate::history::{HistoryPage, HistorySource, HistoryStore};
use crate::modes::{ModesFile, ModesStore, OutputProfile, SaveTarget};

pub use crate::error::FieldError;

/// Pojemność kanału zdarzeń (wolny odbiorca gubi najstarsze — `RecvError::Lagged`).
pub const EVENT_CAPACITY: usize = 256;
/// Ile próbek (24 kHz) na jeden pomiar poziomu: 1200 = 50 ms → ~20 Hz.
pub const LEVEL_WINDOW_SAMPLES: usize = 1_200;

/// Stan nagrywania widziany przez okno.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingState {
    Idle,
    Recording,
    Processing,
    Done,
    Error,
}

/// Zdarzenie rdzenia (JSON: `{"type": "state", "state": "recording"}` itd.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Zmiana stanu nagrywania.
    State { state: RecordingState },
    /// Bieżący podgląd transkrypcji realtime (cały tekst, nie przyrost).
    LiveText { text: String },
    /// Poziom dźwięku RMS 0.0–1.0 (okno 50 ms, ~20 Hz) — do wskaźnika.
    Level { rms: f32 },
    /// Wynik nagrania.
    Result {
        /// Numer zadania w demonie (kolejne nagrania).
        job: u64,
        raw_text: String,
        text: String,
        source: HistorySource,
        duration_secs: f64,
        language: Option<String>,
        /// Chwila wyniku, RFC 3339 UTC.
        time: String,
    },
    /// Błąd (komunikat po polsku).
    Error { message: String },
}

/// Nowy kanał zdarzeń.
pub fn event_channel() -> (broadcast::Sender<Event>, broadcast::Receiver<Event>) {
    broadcast::channel(EVENT_CAPACITY)
}

/// Komenda sterująca demonem (z okna).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlCommand {
    /// Zacznij nagrywać (jak wciśnięcie skrótu).
    Start,
    /// Zacznij nagrywać, a wynik oddaj tylko zdarzeniem `Result` — bez wklejania (cel „plik”
    /// mostu dla aplikacji, [`crate::stato`]).
    StartFile,
    /// Zakończ i przetwórz (jak puszczenie skrótu).
    Stop,
    /// Przerwij bez przetwarzania (nagranie odrzucone).
    Cancel,
}

/// RMS fragmentu PCM16 znormalizowany do 0.0–1.0.
pub fn rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    ((sum / samples.len() as f64).sqrt() / 32_768.0).clamp(0.0, 1.0) as f32
}

/// Licznik poziomu: zbiera próbki i co [`LEVEL_WINDOW_SAMPLES`] oddaje RMS okna.
/// Rytm liczony po próbkach (nie zegarze) — deterministyczny w testach.
#[derive(Debug, Default)]
pub struct LevelMeter {
    sum_sq: f64,
    n: usize,
}

impl LevelMeter {
    /// Dodaje chunk; zwraca pomiary dla każdego domkniętego okna.
    pub fn push(&mut self, samples: &[i16]) -> Vec<f32> {
        let mut out = Vec::new();
        for &s in samples {
            self.sum_sq += f64::from(s) * f64::from(s);
            self.n += 1;
            if self.n == LEVEL_WINDOW_SAMPLES {
                let v = ((self.sum_sq / self.n as f64).sqrt() / 32_768.0).clamp(0.0, 1.0);
                out.push(v as f32);
                self.sum_sq = 0.0;
                self.n = 0;
            }
        }
        out
    }
}

/// Ścieżki plików rdzenia.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorePaths {
    pub config: PathBuf,
    pub modes: PathBuf,
    pub history: PathBuf,
}

impl CorePaths {
    /// Domyślne (respektują `DIKTILO_CONFIG`, `DIKTILO_MODES`, `DIKTILO_DATA_DIR`, `XDG_*`).
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            config: crate::config::config_path()?,
            modes: crate::paths::modes_path()?,
            history: crate::paths::history_path()?,
        })
    }

    /// Wszystko w jednym katalogu (testy).
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        let d = dir.into();
        Self {
            config: d.join("config.toml"),
            modes: d.join(crate::paths::MODES_FILE),
            history: d.join(crate::paths::HISTORY_FILE),
        }
    }
}

/// Podpina historię do demona uruchomionego BEZ okna (`diktilo run`, TASK-65.2): każdy wynik
/// trafia do tego samego pliku `historia.jsonl`, który czyta okno ([`CorePaths::from_env`] —
/// ten sam `DIKTILO_DATA_DIR`), z id trybu domyślnego jak w [`Core::attach`].
pub fn attach_history(app: App, paths: &CorePaths) -> App {
    let store = Arc::new(HistoryStore::new(paths.history.clone()));
    let mode = ModesStore::new(paths.modes.clone())
        .load()
        .ok()
        .and_then(|m| m.default_profile().map(|p| p.id.clone()));
    app.with_history(store, mode)
}

/// Rdzeń dla okna: zdarzenia + komendy.
pub struct Core {
    paths: CorePaths,
    modes: ModesStore,
    history: Arc<HistoryStore>,
    events: broadcast::Sender<Event>,
    control: Mutex<Option<mpsc::UnboundedSender<ControlCommand>>>,
    config_lock: tokio::sync::Mutex<()>,
    /// Autorytatywny bieżący stan nagrywania (F4, TASK-57): ustawiany przez demona w miejscu
    /// emisji `Event::State` — odbiorca zdarzeń, który zgubił część z nich (`Lagged`), może
    /// się z nim zsynchronizować ([`Core::current_state`]).
    state: watch::Sender<RecordingState>,
}

impl Core {
    pub fn new(paths: CorePaths) -> Self {
        let (events, _) = event_channel();
        Self {
            modes: ModesStore::new(paths.modes.clone()),
            history: Arc::new(HistoryStore::new(paths.history.clone())),
            paths,
            events,
            control: Mutex::new(None),
            config_lock: tokio::sync::Mutex::new(()),
            state: watch::channel(RecordingState::Idle).0,
        }
    }

    pub fn from_env() -> Result<Self> {
        Ok(Self::new(CorePaths::from_env()?))
    }

    pub fn paths(&self) -> &CorePaths {
        &self.paths
    }

    /// Nowy odbiorca zdarzeń.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Nadajnik zdarzeń (np. do własnych zdarzeń okna).
    pub fn event_sender(&self) -> broadcast::Sender<Event> {
        self.events.clone()
    }

    /// Bieżący stan nagrywania wg demona (niezależny od kanału zdarzeń — nie ginie przy
    /// `RecvError::Lagged`). Bez demona: `Idle`.
    pub fn current_state(&self) -> RecordingState {
        *self.state.borrow()
    }

    /// Nadajnik autorytatywnego stanu (podpinany do demona w [`Self::attach`]; testy).
    pub fn state_sender(&self) -> watch::Sender<RecordingState> {
        self.state.clone()
    }

    pub fn history_store(&self) -> Arc<HistoryStore> {
        self.history.clone()
    }

    /// Podłącza demona: zdarzenia → [`Self::subscribe`], komendy start/stop/anuluj → demon,
    /// wyniki → historia (z id trybu domyślnego). Wywołać przed `App::run`.
    pub fn attach(&self, app: App) -> App {
        let (tx, rx) = mpsc::unbounded_channel();
        *self.control.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let mode = self.default_mode_id();
        app.with_events(self.events.clone())
            .with_state(self.state.clone())
            .with_control(rx)
            .with_history(self.history.clone(), mode)
    }

    /// Nadajnik komend do demona (po [`Self::attach`]) — dla mostu dla aplikacji
    /// ([`crate::stato`]), który zlecając nagrania z kolejki `ctl` idzie tą samą drogą co okno.
    pub fn control_sender(&self) -> Option<mpsc::UnboundedSender<ControlCommand>> {
        self.control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Id trybu domyślnego z pliku trybów (`None` przy błędzie odczytu).
    pub fn default_mode_id(&self) -> Option<String> {
        self.modes
            .load()
            .ok()
            .and_then(|m| m.default_profile().map(|p| p.id.clone()))
    }

    fn send(&self, c: ControlCommand) -> std::result::Result<(), CommandError> {
        let guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(tx) => tx.send(c).map_err(|_| CommandError::NotRunning),
            None => Err(CommandError::NotRunning),
        }
    }

    pub async fn start_recording(&self) -> std::result::Result<(), CommandError> {
        self.send(ControlCommand::Start)
    }

    pub async fn stop_recording(&self) -> std::result::Result<(), CommandError> {
        self.send(ControlCommand::Stop)
    }

    pub async fn cancel_recording(&self) -> std::result::Result<(), CommandError> {
        self.send(ControlCommand::Cancel)
    }

    fn load_config(&self) -> std::result::Result<Config, CommandError> {
        Ok(Config::load_from(&self.paths.config)?)
    }

    /// Config z zamaskowanymi kluczami `*_api_key` (`"***"`); nigdy jawnie.
    pub async fn get_config(&self) -> std::result::Result<Config, CommandError> {
        Ok(self.load_config()?.masked()?)
    }

    /// Waliduje i zapisuje config (atomowo, `0600`) — tylko do pliku configu rdzenia.
    /// Klucz `"***"` = bez zmian (zachowuje zapisany) — ale tylko gdy powiązany z nim adres
    /// ([`crate::config::API_KEY_ENDPOINTS`]) się nie zmienił; zmiana adresu z `"***"` →
    /// błąd pola klucza („zmieniono adres — wpisz klucz ponownie”), nic nie jest zapisywane.
    /// Klucz do `http://`/`ws://` hosta spoza localhost/tailnetu też jest odrzucany.
    /// Błędy pól → `CommandError::Invalid`.
    pub async fn set_config(&self, cfg: Config) -> std::result::Result<(), CommandError> {
        let _g = self.config_lock.lock().await;
        let old = self.load_config()?;
        // F1: pola wskazujące program (`config::PROTECTED_FIELDS`) — tylko ręcznie w pliku.
        let protected = cfg.protected_changes(&old)?;
        if !protected.is_empty() {
            return Err(CommandError::Invalid(protected));
        }
        let rebinds = cfg.masked_key_rebinds(&old)?;
        if !rebinds.is_empty() {
            return Err(CommandError::Invalid(rebinds));
        }
        let cfg = cfg.unmask_from(&old)?;
        let errs = cfg.validate();
        if !errs.is_empty() {
            return Err(CommandError::Invalid(errs));
        }
        cfg.save_to(&self.paths.config)?;
        Ok(())
    }

    /// Tryby, cele zapisu i tryb domyślny.
    pub async fn list_modes(&self) -> std::result::Result<ModesFile, CommandError> {
        self.modes.load()
    }

    pub async fn add_mode(&self, p: OutputProfile) -> std::result::Result<ModesFile, CommandError> {
        self.modes.add_mode(p)
    }

    pub async fn update_mode(
        &self,
        p: OutputProfile,
    ) -> std::result::Result<ModesFile, CommandError> {
        self.modes.update_mode(p)
    }

    pub async fn remove_mode(&self, id: &str) -> std::result::Result<ModesFile, CommandError> {
        self.modes.remove_mode(id)
    }

    pub async fn set_default_mode(&self, id: &str) -> std::result::Result<ModesFile, CommandError> {
        self.modes.set_default_mode(id)
    }

    /// Cele zapisu.
    pub async fn list_targets(&self) -> std::result::Result<Vec<SaveTarget>, CommandError> {
        Ok(self.modes.load()?.targets)
    }

    pub async fn add_target(&self, t: SaveTarget) -> std::result::Result<ModesFile, CommandError> {
        self.modes.add_target(t)
    }

    pub async fn update_target(
        &self,
        t: SaveTarget,
    ) -> std::result::Result<ModesFile, CommandError> {
        self.modes.update_target(t)
    }

    pub async fn remove_target(&self, id: &str) -> std::result::Result<ModesFile, CommandError> {
        self.modes.remove_target(id)
    }

    /// Historia od najnowszych.
    pub async fn history_list(
        &self,
        offset: usize,
        limit: usize,
    ) -> std::result::Result<HistoryPage, CommandError> {
        Ok(self.history.list(offset, limit)?)
    }

    pub async fn history_search(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> std::result::Result<HistoryPage, CommandError> {
        Ok(self.history.search(query, offset, limit)?)
    }

    pub async fn history_delete(&self, id: &str) -> std::result::Result<(), CommandError> {
        if self.history.delete(id)? {
            // nagranie wpisu (TASK-70 AC5) znika razem z nim
            crate::recordings::remove_beside_history(&self.paths.history, id);
            Ok(())
        } else {
            Err(CommandError::NotFound(format!("wpis historii {id}")))
        }
    }

    pub async fn history_count(&self) -> std::result::Result<usize, CommandError> {
        Ok(self.history.count()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rms_and_meter() {
        assert_eq!(rms(&[]), 0.0);
        assert!((rms(&[16_384; 100]) - 0.5).abs() < 1e-6);
        assert!((rms(&[i16::MIN; 10]) - 1.0).abs() < 1e-6);
        let mut m = LevelMeter::default();
        assert!(m.push(&[1000; 1000]).is_empty());
        let v = m.push(&[1000; 1500]); // domyka okno 1200, zostaje 1300 → jeszcze jedno
        assert_eq!(v.len(), 2);
        assert!((v[0] - 1000.0 / 32_768.0).abs() < 1e-6);
    }

    #[test]
    fn event_json_shape() {
        let e = Event::State {
            state: RecordingState::Recording,
        };
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"type":"state","state":"recording"}"#
        );
        let e = Event::Level { rms: 0.25 };
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"type":"level","rms":0.25}"#
        );
        let back: Event = serde_json::from_str(r#"{"type":"live_text","text":"ż"}"#).unwrap();
        assert_eq!(back, Event::LiveText { text: "ż".into() });
    }
}
