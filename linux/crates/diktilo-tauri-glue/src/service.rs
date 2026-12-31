//! The window as an interface to the `diktilo` service (TASK-65.1) and applying settings changes in the service
//! (TASK-65.4).
//!
//! **Interface-only mode** (`DIKTILO_INTERFACE_ONLY=1`, [`interface_only_from_env`]): the window does not
//! start a daemon and does not take `daemon.lock` — dictation is done by the systemd service `diktilo.service`
//! (`diktilo run`). The window also ends up in this mode without the flag when the daemon lock is taken
//! (a desktop with a running `diktilo run`) — it then shows that daemon's state instead of "Gotowy" (Ready).
//!
//! * **Service state** ([`ServicePaths::snapshot`]): `daemon.lock` is checked WITHOUT taking the lock
//!   ([`probe_lock`]: a `FLOCK` entry in `/proc/locks` by the file's inode, falling back to a live pid from the file
//!   named `diktilo*`) + the `stato.json` bridge from `app_bridge_dir` (recording state, preview, result).
//!   Polled every [`POLL`]; [`StatoFollower`] turns `stato.json` changes into ordinary core `Event`s
//!   (`state`/`live_text`/`result`/`error`), and a [`ServiceStatus`] goes out as a `service` event.
//! * **Start the service**: [`ServiceManager`] — in the shell [`SystemdUser`]: the D-Bus of the user's systemd
//!   manager (`org.freedesktop.systemd1.Manager.StartUnit`/`RestartUnit`), the unit name
//!   hard-coded ([`SERVICE_UNIT`]), no shell. It works from inside distrobox because the session bus
//!   (`/run/user/<uid>/bus`) is shared.
//! * **Record**: commands `start wpisz` / `stop` / `cancel` to the bridge's `ctl` FIFO ([`send_ctl`];
//!   opened `O_NONBLOCK`, only if it is a FIFO — no reader = `NotRunning`, the window does not hang).
//! * **Settings changes** ([`ApplyMachine`], TASK-65.4): after the config/modes are saved the window (only
//!   in the mode forced by the flag — that is the systemd service) restarts `diktilo.service` when the service is
//!   idle; during a recording it waits for it to end. The restart recreates feedback, the overlay and the bridge,
//!   which `run_daemon` creates once at startup.

use std::future::Future;
use std::io::{Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use diktilo_core::api::{Event, RecordingState};
use diktilo_core::error::CommandError;
use diktilo_core::history::HistorySource;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::events::GuiEvent;
use crate::GuiCore;

/// Environment variable for interface-only mode (`1`/`true`/`yes`/`tak`).
pub const INTERFACE_ONLY_ENV: &str = "DIKTILO_INTERFACE_ONLY";
/// The only unit the window starts/restarts (never a name from the WebView).
pub const SERVICE_UNIT: &str = "diktilo.service";
/// systemd job mode for `StartUnit`/`RestartUnit`.
pub const JOB_MODE: &str = "replace";
pub const SYSTEMD_DEST: &str = "org.freedesktop.systemd1";
pub const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
pub const SYSTEMD_IFACE: &str = "org.freedesktop.systemd1.Manager";
/// How often to read the service state (≤ 1 s per TASK-65.1).
pub const POLL: Duration = Duration::from_millis(500);
/// How much time must pass since the last write and since the service became idle before a restart
/// (Settings saves field by field — one restart per series of changes).
pub const QUIET: Duration = Duration::from_millis(1_500);
/// How long to wait for the service to come back after a restart.
pub const RESTART_TIMEOUT: Duration = Duration::from_secs(20);
/// How long to wait for a started service to take the lock.
pub const START_TIMEOUT: Duration = Duration::from_secs(15);
/// How long to show "zastosowano" (applied).
pub const APPLIED_HOLD: Duration = Duration::from_secs(8);
const MAX_STATO_BYTES: u64 = 256 * 1024;

/// Interface-only mode from the given variable reader (testable without env).
pub fn interface_only_from<F: Fn(&str) -> Option<String>>(get: F) -> bool {
    matches!(
        get(INTERFACE_ONLY_ENV)
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "tak")
    )
}

/// Interface-only mode from the process environment.
pub fn interface_only_from_env() -> bool {
    interface_only_from(|k| std::env::var(k).ok())
}

// ---------------------------------------------------------------------------------------------
// Service manager (systemd over D-Bus)

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Starting/restarting the service — in the shell [`SystemdUser`], a mock in tests.
pub trait ServiceManager: Send + Sync {
    fn start(&self) -> BoxFut<'_, Result<(), String>>;
    fn restart(&self) -> BoxFut<'_, Result<(), String>>;
}

/// Action on the [`SERVICE_UNIT`] unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitAction {
    Start,
    Restart,
}

impl UnitAction {
    /// A method of `org.freedesktop.systemd1.Manager`.
    pub fn method(self) -> &'static str {
        match self {
            Self::Start => "StartUnit",
            Self::Restart => "RestartUnit",
        }
    }

        /// Method arguments: (unit, job mode) — the unit is always [`SERVICE_UNIT`].
    pub fn args(self) -> (&'static str, &'static str) {
        (SERVICE_UNIT, JOB_MODE)
    }
}

/// The user's systemd manager on the session bus.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemdUser;

async fn systemd_call(action: UnitAction) -> Result<(), String> {
    use zbus::proxy::CacheProperties;
    use zbus::zvariant::OwnedObjectPath;
    let conn = zbus::Connection::session()
        .await
        .map_err(|e| format!("magistrala sesji D-Bus niedostępna: {e}"))?;
    let proxy = zbus::proxy::Builder::<zbus::Proxy>::new(&conn)
        .destination(SYSTEMD_DEST)
        .and_then(|b| b.path(SYSTEMD_PATH))
        .and_then(|b| b.interface(SYSTEMD_IFACE))
        .map_err(|e| format!("systemd: {e}"))?
        .cache_properties(CacheProperties::No)
        .build()
        .await
        .map_err(|e| format!("systemd: {e}"))?;
    let _job: OwnedObjectPath = proxy
        .call(action.method(), &action.args())
        .await
        .map_err(|e| format!("systemd {} {SERVICE_UNIT}: {e}", action.method()))?;
    tracing::info!(
        method = action.method(),
        unit = SERVICE_UNIT,
        "okno: zlecono systemd"
    );
    Ok(())
}

impl ServiceManager for SystemdUser {
    fn start(&self) -> BoxFut<'_, Result<(), String>> {
        Box::pin(systemd_call(UnitAction::Start))
    }
    fn restart(&self) -> BoxFut<'_, Result<(), String>> {
        Box::pin(systemd_call(UnitAction::Restart))
    }
}

// ---------------------------------------------------------------------------------------------
// Lock probe and the bridge

/// Result of checking `daemon.lock` (without taking the lock).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockProbe {
    Free,
    Held { pid: Option<u32> },
}

fn dev_major(dev: u64) -> u64 {
    ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff)
}

fn dev_minor(dev: u64) -> u64 {
    (dev & 0xff) | ((dev >> 12) & !0xff)
}

/// Pid of the owner of the `flock` lock on a file (`dev`, `ino`) per the contents of `/proc/locks`
/// (`1: FLOCK  ADVISORY  WRITE 1234 08:02:131 0 EOF`; waiting `->` entries are skipped). The device
/// may not match (btrfs, container) — then the pid from the lock file is enough.
pub fn flock_holder(text: &str, dev: u64, ino: u64, file_pid: Option<u32>) -> Option<u32> {
    for line in text.lines() {
        if line.contains("->") {
            continue;
        }
        let f: Vec<&str> = line.split_whitespace().collect();
        let Some(i) = f.iter().position(|t| *t == "FLOCK") else {
            continue;
        };
        let (Some(pid), Some(id)) = (f.get(i + 3), f.get(i + 4)) else {
            continue;
        };
        let mut parts = id.split(':');
        let (Some(maj), Some(min), Some(inode)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if inode.parse::<u64>().ok() != Some(ino) {
            continue;
        }
        let pid = pid.parse::<u32>().ok();
        let same_dev = u64::from_str_radix(maj, 16).ok() == Some(dev_major(dev))
            && u64::from_str_radix(min, 16).ok() == Some(dev_minor(dev));
        if same_dev || (pid.is_some() && pid == file_pid) {
            return Some(pid.unwrap_or(0));
        }
    }
    None
}

fn proc_is_diktilo(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/comm"))
        .map(|c| c.trim().starts_with("diktilo"))
        .unwrap_or(false)
}

/// Whether someone holds `daemon.lock` — without `flock` (the window never takes the service's lock).
pub fn probe_lock(path: &Path) -> LockProbe {
    let locks = std::fs::read_to_string("/proc/locks").ok();
    probe_lock_with(path, locks.as_deref(), proc_is_diktilo)
}

/// [`probe_lock`] with an explicit `/proc/locks` and a process check (tests).
pub fn probe_lock_with(
    path: &Path,
    proc_locks: Option<&str>,
    alive_diktilo: impl Fn(u32) -> bool,
) -> LockProbe {
    let Ok(meta) = std::fs::metadata(path) else {
        return LockProbe::Free;
    };
    let file_pid: Option<u32> = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse().ok());
    if let Some(text) = proc_locks {
        if let Some(pid) = flock_holder(text, meta.dev(), meta.ino(), file_pid) {
            return LockProbe::Held {
                pid: Some(pid).filter(|p| *p > 0).or(file_pid),
            };
        }
    }
        // fallback (e.g. /proc/locks without entries from another pid namespace): the pid from the file is alive and it is diktilo
    match file_pid {
        Some(p) if p != std::process::id() && alive_diktilo(p) => LockProbe::Held { pid: Some(p) },
        _ => LockProbe::Free,
    }
}

/// Reading the bridge's `stato.json` (fields as in [`diktilo_core::stato::Stato`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct StatoView {
    pub stan: String,
    pub id: u64,
    pub cel: String,
    pub sekundy: u64,
    pub podglad: String,
    pub tekst: String,
    pub blad: String,
}

impl StatoView {
        /// Recording or transcribing — a restart would interrupt dictation. An unknown state too (to be safe).
    pub fn busy(&self) -> bool {
        !matches!(self.stan.as_str(), "bezczynny" | "gotowe" | "blad")
    }

    pub fn state(&self) -> RecordingState {
        match self.stan.as_str() {
            "nagrywam" => RecordingState::Recording,
            "rozpoznaje" => RecordingState::Processing,
            "gotowe" => RecordingState::Done,
            "blad" => RecordingState::Error,
            _ => RecordingState::Idle,
        }
    }
}

/// `stato.json` from the bridge directory (a regular file ≤ 256 KiB; missing/invalid = `None`).
pub fn read_stato(dir: &Path) -> Option<StatoView> {
    let path = dir.join(diktilo_core::stato::STATO_FILE);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_STATO_BYTES {
        return None;
    }
    let mut s = String::new();
    std::fs::File::open(&path)
        .ok()?
        .take(MAX_STATO_BYTES)
        .read_to_string(&mut s)
        .ok()?;
    serde_json::from_str(&s).ok()
}

/// Whether `<dir>/ctl` is a FIFO.
pub fn ctl_available(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir.join(diktilo_core::stato::CTL_FILE))
        .map(|m| m.file_type().is_fifo())
        .unwrap_or(false)
}

/// A command to the bridge's `ctl` FIFO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctl {
        /// `start wpisz` — the text goes to the focused window (desktop).
    Start,
        /// `start plik` — no pasting, the result only in `stato.json`/the window (Deck: the window itself has focus).
    StartFile,
    Stop,
    Cancel,
}

impl Ctl {
    pub fn line(self) -> &'static str {
        match self {
            Self::Start => "start wpisz\n",
            Self::StartFile => "start plik\n",
            Self::Stop => "stop\n",
            Self::Cancel => "cancel\n",
        }
    }
}

/// Who writes to `ctl`: program name, mode (`tikety` or an ordinary window) and PID — no spaces.
fn ctl_source() -> String {
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "okno".into());
    let tikety = std::env::args().skip(1).any(|a| a == "--tikety")
        || std::env::var("DIKTILO_TIKETY").is_ok_and(|v| v == "1");
    format!("z={exe}:{}:{}", if tikety { "tikety" } else { "glowne" }, std::process::id())
}

/// Sends a command to `<dir>/ctl`: FIFO only, non-blocking open (no reader =
/// the service is not listening → [`CommandError::NotRunning`]).
pub fn send_ctl(dir: &Path, cmd: Ctl) -> Result<(), CommandError> {
    let path = dir.join(diktilo_core::stato::CTL_FILE);
    if !ctl_available(dir) {
        return Err(CommandError::NotRunning);
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ENXIO) => CommandError::NotRunning,
            _ => CommandError::Failed(format!("kolejka ctl usługi: {e}")),
        })?;
        // line < PIPE_BUF — the write is atomic; the source tag (`z=…`) goes to the service's journal
        // (TASK-86: working out who orders a recording), and the parser on the service side ignores further words
    let line = cmd.line().trim_end().to_string() + " " + &ctl_source() + "\n";
    f.write_all(line.as_bytes())
        .map_err(|e| CommandError::Failed(format!("kolejka ctl usługi: {e}")))
}

/// Where the window looks for the service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServicePaths {
        /// The service's `<state_dir>/daemon.lock`.
    pub lock: PathBuf,
        /// `app_bridge_dir` from the config (the `stato.json` + `ctl` bridge); `None` = bridge disabled.
    pub bridge_dir: Option<PathBuf>,
}

/// One reading of the service state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub running: bool,
    pub pid: Option<u32>,
        /// `stato.json` (only when the service is running — after it ends the file may be stale).
    pub stato: Option<StatoView>,
    /// The `ctl` FIFO exists.
    pub control: bool,
}

impl ServicePaths {
    pub fn snapshot(&self) -> Snapshot {
        let (running, pid) = match probe_lock(&self.lock) {
            LockProbe::Held { pid } => (true, pid),
            LockProbe::Free => (false, None),
        };
        let stato = self
            .bridge_dir
            .as_deref()
            .filter(|_| running)
            .and_then(read_stato);
        let control = running && self.bridge_dir.as_deref().is_some_and(ctl_available);
        Snapshot {
            running,
            pid,
            stato,
            control,
        }
    }
}

impl Snapshot {
        /// The service is running, the bridge exists and nothing is being recorded or transcribed.
    pub fn idle_for_restart(&self) -> bool {
        self.running && self.stato.as_ref().is_some_and(|s| !s.busy())
    }

    pub fn activity(&self) -> Activity {
        if !self.running {
            return Activity::Stopped;
        }
        match self.stato.as_ref().map(StatoView::state) {
            Some(RecordingState::Recording) => Activity::Recording,
            Some(RecordingState::Processing) => Activity::Processing,
            Some(RecordingState::Done) => Activity::Done,
            Some(RecordingState::Error) => Activity::Error,
            _ => Activity::Idle,
        }
    }
}

/// What the service is doing (the `activity` field of the `service` event).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Stopped,
    Idle,
    Recording,
    Processing,
    Done,
    Error,
}

// ---------------------------------------------------------------------------------------------
// stato.json → core events

/// Turns successive `stato.json` readings into `Event`s (for `events::pump` and window screens).
#[derive(Debug, Default)]
pub struct StatoFollower {
    last: Option<(RecordingState, u64)>,
    podglad: String,
    reported_result: Option<u64>,
    reported_error: Option<(u64, String)>,
}

impl StatoFollower {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe(&mut self, snap: &Snapshot) -> Vec<Event> {
        let (state, id) = match &snap.stato {
            Some(s) if snap.running => (s.state(), s.id),
            _ => (RecordingState::Idle, 0),
        };
        let mut out = Vec::new();
        let Some(last) = self.last else {
                        // first reading: the result/error of a previous recording is not a new event
            let st = match state {
                RecordingState::Done | RecordingState::Error => RecordingState::Idle,
                s => s,
            };
            self.last = Some((st, id));
            self.reported_result = Some(id);
            self.reported_error = snap.stato.as_ref().map(|s| (id, s.blad.clone()));
            if st != RecordingState::Idle {
                out.push(Event::State { state: st });
            }
            return out;
        };
        let stato = snap.stato.as_ref().filter(|_| snap.running);
        if let Some(s) = stato {
            if state == RecordingState::Done
                && !s.tekst.is_empty()
                && self.reported_result != Some(id)
            {
                self.reported_result = Some(id);
                out.push(Event::Result {
                    job: id,
                    raw_text: s.tekst.clone(),
                    text: s.tekst.clone(),
                    source: HistorySource::Realtime,
                    duration_secs: s.sekundy as f64,
                    language: None,
                    time: diktilo_core::util::rfc3339_utc(SystemTime::now()),
                });
            }
            if state == RecordingState::Error
                && !s.blad.is_empty()
                && self.reported_error.as_ref() != Some(&(id, s.blad.clone()))
            {
                self.reported_error = Some((id, s.blad.clone()));
                out.push(Event::Error {
                    message: s.blad.clone(),
                });
            }
        }
        if (state, id) != last {
            if state == RecordingState::Recording && id != last.1 {
                self.podglad.clear();
            }
            self.last = Some((state, id));
            out.push(Event::State { state });
        }
        if let Some(s) = stato {
            if state == RecordingState::Recording && s.podglad != self.podglad {
                self.podglad = s.podglad.clone();
                if !s.podglad.is_empty() {
                    out.push(Event::LiveText {
                        text: s.podglad.clone(),
                    });
                }
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Applying settings changes (TASK-65.4)

/// State of applying changes (the `apply` field of the `service` event).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyStatus {
    /// No unapplied changes.
    None,
        /// Change saved, the restart waits for the service to be idle (end of recording) and for writes to go quiet.
    Waiting,
        /// Restart ordered, waiting for the service to come back.
    Applying,
        /// The service runs with the new settings (or was not running — it will load them at startup).
    Applied,
    Failed,
        /// The window does not restart this daemon itself (desktop / no bridge) — it has to be done manually.
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    None,
    Waiting,
    Applying {
        old_pid: Option<u32>,
        since: Instant,
        saw_down: bool,
    },
    Applied {
        at: Instant,
    },
    Failed,
    Manual,
}

/// A pure "when to restart the service after a save" machine (no window and no D-Bus; time from outside).
#[derive(Debug, Clone)]
pub struct ApplyMachine {
    auto: bool,
    quiet: Duration,
    phase: Phase,
    last_save: Option<Instant>,
    idle_since: Option<Instant>,
    again: bool,
    message: Option<String>,
}

/// The machine's decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyAction {
        /// Check the state once more ([`ApplyMachine::confirm`]) and restart the service.
    Restart,
}

impl ApplyMachine {
        /// `auto` = the window restarts the service itself (mode forced by the flag); `quiet` = [`QUIET`].
    pub fn new(auto: bool, quiet: Duration) -> Self {
        Self {
            auto,
            quiet,
            phase: Phase::None,
            last_save: None,
            idle_since: None,
            again: false,
            message: None,
        }
    }

    /// Config / modes saved.
    pub fn saved(&mut self, now: Instant) {
        self.last_save = Some(now);
        if !self.auto {
            self.phase = Phase::Manual;
            self.message =
                Some("zmiany zadziałają po ponownym uruchomieniu demona dyktowania".into());
            return;
        }
        match self.phase {
            Phase::Applying { .. } => self.again = true,
            _ => {
                self.phase = Phase::Waiting;
                self.message = None;
            }
        }
    }

        /// Next reading of the service state.
    pub fn observe(&mut self, now: Instant, snap: &Snapshot) -> Option<ApplyAction> {
        if snap.idle_for_restart() {
            self.idle_since.get_or_insert(now);
        } else {
            self.idle_since = None;
        }
        let quiet = |t: Option<Instant>, q: Duration| t.is_some_and(|t| now >= t + q);
        match self.phase {
            Phase::Waiting => {
                if !snap.running {
                    self.phase = Phase::Applied { at: now };
                    self.message = Some("usługa nie działa — wczyta zmiany przy starcie".into());
                } else if snap.stato.is_none() {
                    self.phase = Phase::Manual;
                    self.message = Some(
                        "bez mostu (app_bridge_dir) okno nie wie, czy trwa nagranie — zrestartuj usługę ręcznie"
                            .into(),
                    );
                } else if quiet(self.idle_since, self.quiet) && quiet(self.last_save, self.quiet) {
                    return Some(ApplyAction::Restart);
                }
            }
            Phase::Applying {
                old_pid,
                since,
                saw_down,
            } => {
                let new_pid = snap.pid.is_some() && old_pid.is_some() && snap.pid != old_pid;
                if snap.running && (saw_down || new_pid) {
                    self.message = None;
                    if std::mem::take(&mut self.again) {
                        self.phase = Phase::Waiting;
                    } else {
                        self.phase = Phase::Applied { at: now };
                    }
                } else if now >= since + RESTART_TIMEOUT {
                    self.phase = Phase::Failed;
                    self.message = Some("usługa nie wróciła po restarcie".into());
                } else if !snap.running {
                    self.phase = Phase::Applying {
                        old_pid,
                        since,
                        saw_down: true,
                    };
                }
            }
            Phase::Applied { at } if now >= at + APPLIED_HOLD => {
                self.phase = Phase::None;
                self.message = None;
            }
            _ => {}
        }
        None
    }

        /// A fresh reading right before the restart: `true` = restart now (the service is still idle).
        /// If a recording started in the meantime — it does not restart and keeps waiting.
    pub fn confirm(&mut self, now: Instant, fresh: &Snapshot) -> bool {
        if self.phase != Phase::Waiting {
            return false;
        }
        if !fresh.idle_for_restart() {
            self.idle_since = None;
            return false;
        }
        self.phase = Phase::Applying {
            old_pid: fresh.pid,
            since: now,
            saw_down: false,
        };
        true
    }

        /// The restart did not go through (D-Bus error).
    pub fn restart_failed(&mut self, msg: String) {
        self.phase = Phase::Failed;
        self.again = false;
        self.message = Some(msg);
    }

    pub fn status(&self) -> ApplyStatus {
        match self.phase {
            Phase::None => ApplyStatus::None,
            Phase::Waiting => ApplyStatus::Waiting,
            Phase::Applying { .. } => ApplyStatus::Applying,
            Phase::Applied { .. } => ApplyStatus::Applied,
            Phase::Failed => ApplyStatus::Failed,
            Phase::Manual => ApplyStatus::Manual,
        }
    }

    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

// ---------------------------------------------------------------------------------------------
// State for the window

/// Payload of the `service` event and the response of `get_service`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceStatus {
        /// The window is the service's interface (no daemon of its own).
    pub interface: bool,
        /// Interface-only mode enabled by the flag (systemd service).
    pub forced: bool,
    pub running: bool,
        /// Start ordered, the service has not yet taken the lock.
    pub starting: bool,
    pub pid: Option<u32>,
    pub activity: Activity,
        /// The `stato.json` bridge is enabled in the config.
    pub bridge: bool,
        /// The recording buttons work (the `ctl` FIFO).
    pub control: bool,
    pub message: Option<String>,
    pub apply: ApplyStatus,
    pub apply_message: Option<String>,
}

impl ServiceStatus {
        /// A window with its own daemon (desktop, as before TASK-65.1) — the service status bar is hidden.
    pub fn own_daemon() -> Self {
        Self {
            interface: false,
            forced: false,
            running: true,
            starting: false,
            pid: Some(std::process::id()),
            activity: Activity::Idle,
            bridge: false,
            control: false,
            message: None,
            apply: ApplyStatus::None,
            apply_message: None,
        }
    }

    pub fn to_event(&self) -> GuiEvent {
        GuiEvent {
            name: "service",
            payload: serde_json::to_value(self).unwrap_or_default(),
        }
    }
}

struct LinkState {
    follower: StatoFollower,
    apply: ApplyMachine,
    starting_since: Option<Instant>,
    message: Option<String>,
    snap: Snapshot,
    last_sent: Option<ServiceStatus>,
}

/// Command to start a recording from the window per layout: Deck → `start plik` (the window has focus, nothing is
/// pasted, the result is visible in the window), desktop → `start wpisz`.
pub fn start_ctl(ui: crate::window::UiMode) -> Ctl {
    match ui {
        crate::window::UiMode::Deck => Ctl::StartFile,
        crate::window::UiMode::Desktop => Ctl::Start,
    }
}

/// The window's connection to the service: state, start, recording control, applying changes.
pub struct ServiceLink {
    forced: bool,
    /// The command of the Nagrywaj (Record) button ([`start_ctl`]).
    start_cmd: Ctl,
    paths: ServicePaths,
    manager: Arc<dyn ServiceManager>,
    poll: Duration,
    inner: Mutex<LinkState>,
    wake: tokio::sync::Notify,
}

impl ServiceLink {
        /// `forced` = interface-only mode from the flag (the window then restarts the service itself after a save).
    pub fn new(forced: bool, paths: ServicePaths, manager: Arc<dyn ServiceManager>) -> Self {
        Self::with_timing(forced, paths, manager, POLL, QUIET)
    }

        /// Like [`Self::new`] with custom times (tests).
    pub fn with_timing(
        forced: bool,
        paths: ServicePaths,
        manager: Arc<dyn ServiceManager>,
        poll: Duration,
        quiet: Duration,
    ) -> Self {
        Self {
            forced,
            start_cmd: Ctl::Start,
            paths,
            manager,
            poll,
            inner: Mutex::new(LinkState {
                follower: StatoFollower::new(),
                apply: ApplyMachine::new(forced, quiet),
                starting_since: None,
                message: None,
                snap: Snapshot::default(),
                last_sent: None,
            }),
            wake: tokio::sync::Notify::new(),
        }
    }

        /// The window layout decides the recording target from the button ([`start_ctl`]).
    pub fn with_ui(mut self, ui: crate::window::UiMode) -> Self {
        self.start_cmd = start_ctl(ui);
        self
    }

        /// The command sent by the Nagrywaj (Record) button.
    pub fn start_cmd(&self) -> Ctl {
        self.start_cmd
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, LinkState> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn paths(&self) -> &ServicePaths {
        &self.paths
    }

    fn compute(&self, st: &LinkState) -> ServiceStatus {
        let snap = &st.snap;
        ServiceStatus {
            interface: true,
            forced: self.forced,
            running: snap.running,
            starting: st.starting_since.is_some() && !snap.running,
            pid: snap.pid,
            activity: snap.activity(),
            bridge: self.paths.bridge_dir.is_some(),
            control: snap.control,
            message: st.message.clone(),
            apply: st.apply.status(),
            apply_message: st.apply.message().map(str::to_owned),
        }
    }

        /// Current state (the last reading).
    pub fn status(&self) -> ServiceStatus {
        let st = self.lock();
        self.compute(&st)
    }

        /// The "Uruchom usługę" (Start the service) button.
    pub async fn start(&self) -> Result<(), CommandError> {
        let res = self.manager.start().await;
        {
            let mut st = self.lock();
            match &res {
                Ok(()) => {
                    st.starting_since = Some(Instant::now());
                    st.message = None;
                }
                Err(e) => st.message = Some(e.clone()),
            }
        }
        self.wake.notify_one();
        res.map_err(CommandError::Failed)
    }

        /// Nagrywaj / Zakończ / Anuluj (Record / Finish / Cancel) → the bridge's `ctl` FIFO.
    pub fn control(&self, cmd: Ctl) -> Result<(), CommandError> {
        let dir = self
            .paths
            .bridge_dir
            .as_deref()
            .ok_or(CommandError::NotRunning)?;
        let res = send_ctl(dir, cmd);
        self.wake.notify_one();
        res
    }

    /// Settings saved (config, modes, targets).
    pub fn config_saved(&self) {
        self.lock().apply.saved(Instant::now());
        self.wake.notify_one();
    }

        /// One step: read the state, events from `stato.json`, a possible restart. Returns the core events
        /// to inject and the new state, if it changed.
    pub async fn step(&self, now: Instant) -> (Vec<Event>, Option<ServiceStatus>) {
        let snap = self.paths.snapshot();
        let (events, action) = {
            let mut st = self.lock();
            let events = st.follower.observe(&snap);
            if snap.running {
                st.starting_since = None;
            } else if st.starting_since.is_some_and(|t| now >= t + START_TIMEOUT) {
                st.starting_since = None;
                st.message =
                    Some("usługa nie wystartowała — sprawdź: journalctl --user -u diktilo".into());
            }
            let action = st.apply.observe(now, &snap);
            st.snap = snap;
            (events, action)
        };
        if action == Some(ApplyAction::Restart) {
                        // race: a recording may have started since the previous reading — check right before the restart
            let fresh = self.paths.snapshot();
            let go = self.lock().apply.confirm(now, &fresh);
            if go {
                tracing::info!("okno: restart {SERVICE_UNIT} — zastosowanie zmian ustawień");
                if let Err(e) = self.manager.restart().await {
                    tracing::warn!("restart {SERVICE_UNIT}: {e}");
                    self.lock().apply.restart_failed(e);
                }
            }
        }
        let mut st = self.lock();
        let status = self.compute(&st);
        if st.last_sent.as_ref() == Some(&status) {
            (events, None)
        } else {
            st.last_sent = Some(status.clone());
            (events, Some(status))
        }
    }
}

/// The service state loop until `shutdown`: events from `stato.json` go through the core channel (the window's pump
/// emits them as from its own daemon), the service state — to `sink` as `service`.
pub async fn watch<S, F>(gui: Arc<GuiCore>, link: Arc<ServiceLink>, shutdown: S, mut sink: F)
where
    S: Future<Output = ()>,
    F: FnMut(GuiEvent),
{
    tokio::pin!(shutdown);
    let core = gui.core().clone();
    let events = core.event_sender();
    let state = core.state_sender();
    tracing::info!(lock = %link.paths.lock.display(), bridge = ?link.paths.bridge_dir, forced = link.forced, "okno: tryb interfejsu usługi");
    loop {
        let (evs, status) = link.step(Instant::now()).await;
        for e in evs {
            if let Event::State { state: s } = &e {
                state.send_replace(*s);
            }
            let _ = events.send(e);
        }
        if let Some(s) = status {
            sink(s.to_event());
        }
        tokio::select! {
            _ = &mut shutdown => return,
            _ = tokio::time::sleep(link.poll) => {}
            _ = link.wake.notified() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stato(stan: &str, id: u64) -> StatoView {
        StatoView {
            stan: stan.into(),
            id,
            ..Default::default()
        }
    }

    fn snap(running: bool, pid: Option<u32>, st: Option<StatoView>) -> Snapshot {
        Snapshot {
            running,
            pid,
            stato: st,
            control: running,
        }
    }

    const Q: Duration = Duration::from_millis(1_500);

    #[test]
    fn record_button_target_follows_ui_mode() {
        use crate::window::UiMode;
        assert_eq!(start_ctl(UiMode::Deck), Ctl::StartFile);
        assert_eq!(start_ctl(UiMode::Desktop), Ctl::Start);
        assert_eq!(Ctl::StartFile.line(), "start plik\n");
        assert_eq!(Ctl::Start.line(), "start wpisz\n");
        let paths = ServicePaths {
            lock: PathBuf::from("/nie/ma/daemon.lock"),
            bridge_dir: None,
        };
        let link =
            ServiceLink::new(true, paths.clone(), Arc::new(SystemdUser)).with_ui(UiMode::Deck);
        assert_eq!(link.start_cmd(), Ctl::StartFile);
        let link = ServiceLink::new(true, paths, Arc::new(SystemdUser)).with_ui(UiMode::Desktop);
        assert_eq!(link.start_cmd(), Ctl::Start);
    }

    #[test]
    fn interface_flag_values() {
        let f = |v: Option<&str>| interface_only_from(|_| v.map(str::to_owned));
        assert!(f(Some("1")) && f(Some("true")) && f(Some(" TAK ")));
        assert!(!f(None) && !f(Some("0")) && !f(Some("")));
    }

    #[test]
    fn unit_name_and_methods_are_fixed() {
        assert_eq!(UnitAction::Start.method(), "StartUnit");
        assert_eq!(UnitAction::Restart.method(), "RestartUnit");
        assert_eq!(UnitAction::Start.args(), ("diktilo.service", "replace"));
        assert_eq!(UnitAction::Restart.args(), ("diktilo.service", "replace"));
    }

    #[test]
    fn flock_holder_parses_proc_locks() {
        let dev = (8u64 << 8) | 2; // 08:02
        let text = "1: POSIX  ADVISORY  WRITE 99 08:02:131 0 EOF\n\
                    2: FLOCK  ADVISORY  WRITE 1234 08:02:131 0 EOF\n\
                    2: -> FLOCK  ADVISORY  WRITE 777 08:02:131 0 EOF\n";
        assert_eq!(flock_holder(text, dev, 131, None), Some(1234));
        assert_eq!(flock_holder(text, dev, 132, None), None);
                // another device (btrfs/container): a matching pid from the lock file is enough
        assert_eq!(flock_holder(text, 0, 131, None), None);
        assert_eq!(flock_holder(text, 0, 131, Some(1234)), Some(1234));
    }

    #[test]
    fn follower_maps_a_dictation_cycle() {
        let mut f = StatoFollower::new();
                // window start with an old result: no result and no done state
        let mut old = stato("gotowe", 3);
        old.tekst = "stare".into();
        assert!(f.observe(&snap(true, Some(1), Some(old))).is_empty());
        let mut rec = stato("nagrywam", 4);
        assert_eq!(
            f.observe(&snap(true, Some(1), Some(rec.clone()))),
            vec![Event::State {
                state: RecordingState::Recording
            }]
        );
        rec.podglad = "ala ma".into();
        assert_eq!(
            f.observe(&snap(true, Some(1), Some(rec.clone()))),
            vec![Event::LiveText {
                text: "ala ma".into()
            }]
        );
        assert!(f.observe(&snap(true, Some(1), Some(rec))).is_empty());
        let mut done = stato("gotowe", 4);
        done.tekst = "Ala ma kota.".into();
        let evs = f.observe(&snap(true, Some(1), Some(done.clone())));
        assert!(matches!(&evs[0], Event::Result { text, job: 4, .. } if text == "Ala ma kota."));
        assert_eq!(
            evs[1],
            Event::State {
                state: RecordingState::Done
            }
        );
        assert!(f.observe(&snap(true, Some(1), Some(done))).is_empty());
                // the service died → idle
        assert_eq!(
            f.observe(&snap(false, None, None)),
            vec![Event::State {
                state: RecordingState::Idle
            }]
        );
    }

    #[test]
    fn follower_reports_error_once() {
        let mut f = StatoFollower::new();
        f.observe(&snap(true, Some(1), Some(stato("bezczynny", 1))));
        let mut e = stato("blad", 1);
        e.blad = "serwer nie odpowiada".into();
        let evs = f.observe(&snap(true, Some(1), Some(e.clone())));
        assert_eq!(evs.len(), 2);
        assert!(matches!(&evs[0], Event::Error { message } if message == "serwer nie odpowiada"));
        assert!(f.observe(&snap(true, Some(1), Some(e))).is_empty());
    }

    #[test]
    fn apply_waits_for_idle_and_quiet() {
        let t0 = Instant::now();
        let mut m = ApplyMachine::new(true, Q);
        let idle = snap(true, Some(10), Some(stato("bezczynny", 1)));
        let rec = snap(true, Some(10), Some(stato("nagrywam", 2)));
        assert_eq!(m.status(), ApplyStatus::None);
        m.saved(t0);
        assert_eq!(m.status(), ApplyStatus::Waiting);
                // recording in progress: no restart, however long we wait
        for s in 0..60 {
            assert_eq!(m.observe(t0 + Duration::from_secs(s), &rec), None);
        }
        assert_eq!(m.status(), ApplyStatus::Waiting);
                // end of recording: restart only after QUIET of idleness
        let t1 = t0 + Duration::from_secs(61);
        assert_eq!(m.observe(t1, &idle), None);
        assert_eq!(m.observe(t1 + Duration::from_millis(1_000), &idle), None);
        assert_eq!(m.observe(t1 + Q, &idle), Some(ApplyAction::Restart));
        assert!(m.confirm(t1 + Q, &idle));
        assert_eq!(m.status(), ApplyStatus::Applying);
                // the service comes back with a new pid → applied
        let back = snap(true, Some(11), Some(stato("bezczynny", 0)));
        assert_eq!(m.observe(t1 + Q + Duration::from_secs(1), &back), None);
        assert_eq!(m.status(), ApplyStatus::Applied);
        m.observe(t1 + Q + Duration::from_secs(1) + APPLIED_HOLD, &back);
        assert_eq!(m.status(), ApplyStatus::None);
    }

    #[test]
    fn apply_debounces_saves() {
        let t0 = Instant::now();
        let mut m = ApplyMachine::new(true, Q);
        let idle = snap(true, Some(10), Some(stato("bezczynny", 1)));
        m.observe(t0, &idle);
        m.saved(t0);
        m.saved(t0 + Duration::from_millis(1_000));
        assert_eq!(m.observe(t0 + Duration::from_millis(1_600), &idle), None);
        assert_eq!(
            m.observe(t0 + Duration::from_millis(2_500), &idle),
            Some(ApplyAction::Restart)
        );
    }

    #[test]
    fn apply_race_recording_started_before_restart() {
        let t0 = Instant::now();
        let mut m = ApplyMachine::new(true, Q);
        let idle = snap(true, Some(10), Some(stato("bezczynny", 1)));
        let rec = snap(true, Some(10), Some(stato("nagrywam", 2)));
        m.observe(t0, &idle);
        m.saved(t0);
        assert_eq!(m.observe(t0 + Q, &idle), Some(ApplyAction::Restart));
                // fresh reading right before the restart: the recording started → no restart
        assert!(!m.confirm(t0 + Q, &rec));
        assert_eq!(m.status(), ApplyStatus::Waiting);
                // and not right after returning to idleness
        assert_eq!(m.observe(t0 + Q * 2, &idle), None);
        assert_eq!(m.observe(t0 + Q * 3, &idle), Some(ApplyAction::Restart));
    }

    #[test]
    fn apply_edge_cases() {
        let t0 = Instant::now();
                // the service is not running → it will load at startup
        let mut m = ApplyMachine::new(true, Q);
        m.saved(t0);
        m.observe(t0, &snap(false, None, None));
        assert_eq!(m.status(), ApplyStatus::Applied);
                // without the bridge it is unknown whether a recording is in progress → manual
        let mut m = ApplyMachine::new(true, Q);
        m.saved(t0);
        m.observe(t0, &snap(true, Some(1), None));
        assert_eq!(m.status(), ApplyStatus::Manual);
                // desktop (someone else's daemon) → manual
        let mut m = ApplyMachine::new(false, Q);
        m.saved(t0);
        assert_eq!(m.status(), ApplyStatus::Manual);
                // a save during a restart → a second restart; the service does not come back → error
        let idle = snap(true, Some(10), Some(stato("bezczynny", 1)));
        let mut m = ApplyMachine::new(true, Q);
        m.observe(t0, &idle);
        m.saved(t0);
        assert_eq!(m.observe(t0 + Q, &idle), Some(ApplyAction::Restart));
        assert!(m.confirm(t0 + Q, &idle));
        m.saved(t0 + Q);
        m.observe(
            t0 + Q + Duration::from_millis(100),
            &snap(false, None, None),
        );
        m.observe(t0 + Q + Duration::from_millis(900), &idle); // same pid, but it was "down"
        assert_eq!(m.status(), ApplyStatus::Waiting);
        assert_eq!(m.observe(t0 + Q * 3, &idle), Some(ApplyAction::Restart));
        assert!(m.confirm(t0 + Q * 3, &idle));
        m.observe(t0 + Q * 3 + RESTART_TIMEOUT, &idle);
        assert_eq!(m.status(), ApplyStatus::Failed);
    }
}
