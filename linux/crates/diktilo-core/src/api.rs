//! Public core API for the window (Tauri) — TASK-47.
//!
//! - **Events** ([`Event`]): `tokio::sync::broadcast`, serde-serializable (JSON with a
//!   `type` field). They arise in the daemon loop ([`crate::app::App::with_events`]) without changing its
//!   behaviour: state change, live text, RMS level (~20 Hz), result, error (in Polish).
//! - **Commands** ([`Core`]): start/stop/cancel recording (a channel to the daemon —
//!   [`Core::attach`]), config (read with key masking, write with validation, atomically
//!   `0600`), modes and write targets ([`crate::modes`]), history ([`crate::history`]).
//!
//! Events never contain API keys (the config is not sent in them).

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

/// Event channel capacity (a slow receiver loses the oldest — `RecvError::Lagged`).
pub const EVENT_CAPACITY: usize = 256;
/// How many samples (24 kHz) per level measurement: 1200 = 50 ms → ~20 Hz.
pub const LEVEL_WINDOW_SAMPLES: usize = 1_200;

/// Recording state as seen by the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingState {
    Idle,
    Recording,
    Processing,
    Done,
    Error,
}

/// Core event (JSON: `{"type": "state", "state": "recording"}` etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Recording state change.
    State { state: RecordingState },
    /// Current realtime transcription preview (the whole text, not an increment).
    LiveText { text: String },
    /// RMS sound level 0.0–1.0 (50 ms window, ~20 Hz) — for the indicator.
    Level { rms: f32 },
    /// Recording result.
    Result {
        /// Job number in the daemon (consecutive recordings).
        job: u64,
        raw_text: String,
        text: String,
        source: HistorySource,
        duration_secs: f64,
        language: Option<String>,
        /// Moment of the result, RFC 3339 UTC.
        time: String,
    },
    /// Error (message in Polish).
    Error { message: String },
}

/// New event channel.
pub fn event_channel() -> (broadcast::Sender<Event>, broadcast::Receiver<Event>) {
    broadcast::channel(EVENT_CAPACITY)
}

/// Command controlling the daemon (from the window).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlCommand {
    /// Start recording (like pressing the shortcut).
    Start,
    /// Start recording and hand over the result only as a `Result` event — without pasting (the "file" target
    /// of the app bridge, [`crate::stato`]).
    StartFile,
    /// Finish and process (like releasing the shortcut).
    Stop,
    /// Abort without processing (the recording is discarded).
    Cancel,
}

/// RMS of a PCM16 fragment normalized to 0.0–1.0.
pub fn rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    ((sum / samples.len() as f64).sqrt() / 32_768.0).clamp(0.0, 1.0) as f32
}

/// Level counter: collects samples and every [`LEVEL_WINDOW_SAMPLES`] emits the window's RMS.
/// The rhythm is counted in samples (not by the clock) — deterministic in tests.
#[derive(Debug, Default)]
pub struct LevelMeter {
    sum_sq: f64,
    n: usize,
}

impl LevelMeter {
    /// Adds a chunk; returns measurements for each completed window.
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

/// Core file paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorePaths {
    pub config: PathBuf,
    pub modes: PathBuf,
    pub history: PathBuf,
}

impl CorePaths {
    /// Defaults (respecting `DIKTILO_CONFIG`, `DIKTILO_MODES`, `DIKTILO_DATA_DIR`, `XDG_*`).
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            config: crate::config::config_path()?,
            modes: crate::paths::modes_path()?,
            history: crate::paths::history_path()?,
        })
    }

    /// Everything in one directory (tests).
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        let d = dir.into();
        Self {
            config: d.join("config.toml"),
            modes: d.join(crate::paths::MODES_FILE),
            history: d.join(crate::paths::HISTORY_FILE),
        }
    }
}

/// Attaches history to a daemon started WITHOUT a window (`diktilo run`, TASK-65.2): every result
/// goes to the same `historia.jsonl` file that the window reads ([`CorePaths::from_env`] —
/// the same `DIKTILO_DATA_DIR`), with the default mode id as in [`Core::attach`].
pub fn attach_history(app: App, paths: &CorePaths) -> App {
    let store = Arc::new(HistoryStore::new(paths.history.clone()));
    let mode = ModesStore::new(paths.modes.clone())
        .load()
        .ok()
        .and_then(|m| m.default_profile().map(|p| p.id.clone()));
    app.with_history(store, mode)
}

/// Core for the window: events + commands.
pub struct Core {
    paths: CorePaths,
    modes: ModesStore,
    history: Arc<HistoryStore>,
    events: broadcast::Sender<Event>,
    control: Mutex<Option<mpsc::UnboundedSender<ControlCommand>>>,
    config_lock: tokio::sync::Mutex<()>,
    /// Authoritative current recording state (F4, TASK-57): set by the daemon at the place
    /// where it emits `Event::State` — an event receiver that lost some of them (`Lagged`) can
    /// synchronize with it ([`Core::current_state`]).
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

    /// New event receiver.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Event sender (e.g. for the window's own events).
    pub fn event_sender(&self) -> broadcast::Sender<Event> {
        self.events.clone()
    }

    /// Current recording state according to the daemon (independent of the event channel — not lost on
    /// `RecvError::Lagged`). Without a daemon: `Idle`.
    pub fn current_state(&self) -> RecordingState {
        *self.state.borrow()
    }

    /// Sender of the authoritative state (attached to the daemon in [`Self::attach`]; tests).
    pub fn state_sender(&self) -> watch::Sender<RecordingState> {
        self.state.clone()
    }

    pub fn history_store(&self) -> Arc<HistoryStore> {
        self.history.clone()
    }

    /// Connects the daemon: events → [`Self::subscribe`], start/stop/cancel commands → daemon,
    /// results → history (with the default mode id). Call before `App::run`.
    pub fn attach(&self, app: App) -> App {
        let (tx, rx) = mpsc::unbounded_channel();
        *self.control.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);
        let mode = self.default_mode_id();
        app.with_events(self.events.clone())
            .with_state(self.state.clone())
            .with_control(rx)
            .with_history(self.history.clone(), mode)
    }

    /// Command sender to the daemon (after [`Self::attach`]) — for the app bridge
    /// ([`crate::stato`]), which, commissioning recordings from the `ctl` queue, goes the same way as the window.
    pub fn control_sender(&self) -> Option<mpsc::UnboundedSender<ControlCommand>> {
        self.control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Default mode id from the modes file (`None` on a read error).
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

    /// Config with masked `*_api_key` keys (`"***"`); never in clear.
    pub async fn get_config(&self) -> std::result::Result<Config, CommandError> {
        Ok(self.load_config()?.masked()?)
    }

    /// Validates and saves the config (atomically, `0600`) — only to the core's config file.
    /// Key `"***"` = unchanged (keeps the saved one) — but only when the address associated with it
    /// ([`crate::config::API_KEY_ENDPOINTS`]) has not changed; an address change with `"***"` →
    /// a key field error ("zmieniono adres — wpisz klucz ponownie" (address changed — enter the key again)), nothing is saved.
    /// A key for an `http://`/`ws://` host outside localhost/tailnet is rejected too.
    /// Field errors → `CommandError::Invalid`.
    pub async fn set_config(&self, cfg: Config) -> std::result::Result<(), CommandError> {
        let _g = self.config_lock.lock().await;
        let old = self.load_config()?;
        // F1: fields pointing to a program (`config::PROTECTED_FIELDS`) — only manually in the file.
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

    /// Modes, write targets and the default mode.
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

    /// Write targets.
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

    /// History, newest first.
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
            // the recording of the entry (TASK-70 AC5) disappears together with it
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
        let v = m.push(&[1000; 1500]); // closes the 1200 window, 1300 remains → one more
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
