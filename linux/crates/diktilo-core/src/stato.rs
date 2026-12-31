//! Bridge for applications (TASK-56 AC4) — `stato.json` and the `ctl` FIFO queue, compatible with the old
//! `diktilo.py`, so that Ludilo (voice-over for a video) and Spektilo work unchanged.
//!
//! * `stato.json` — live state: `stan` (state: `bezczynny` | `nagrywam` | `rozpoznaje` | `gotowe` |
//!   `blad`), `id` (recording number), `cel` (target), `sekundy` (seconds), `podglad` (live text), `tekst`
//!   (result), `blad` (error), `zrodlo` (source). Written atomically ([`write_atomic_private`]) after every
//!   state change; live preview and seconds every [`FLUSH_EVERY`], so as not to `fsync` on every
//!   word.
//! * `ctl` — a FIFO with commands (one per line): `start|toggle <target>`, `stop`, `cancel`.
//!   Target `wpisz` = regular dictation (text goes to the focused window), target `plik` = the text
//!   stays in `stato.json` and is picked up by the application that ordered the recording
//!   ([`ControlCommand::StartFile`]).
//!
//! The bridge is opt-in (`app_bridge_dir` in the config, usually `~/.local/state/diktilo`): the old
//! Python service writes to the same directory, so two clients cannot use it at the
//! same time (see `paths.rs`). The field is protected from changes via the GUI.

use std::io;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};
use tokio::net::unix::pipe;
use tokio::sync::{broadcast, mpsc};

use crate::api::{ControlCommand, Event, RecordingState};
use crate::paths::write_atomic_private;

pub const STATO_FILE: &str = "stato.json";
pub const CTL_FILE: &str = "ctl";
/// Hint when finishing without any text (the application shows it instead of emptiness).
pub const NOTHING_HINT: &str = "nie rozpoznano mowy — mikrofon wyciszony albo za daleko";
/// The same hint in English ([`crate::lang`]); the bridge file keeps the Polish one (contract with the apps).
pub const NOTHING_HINT_EN: &str = "no speech recognised — microphone muted or too far away";
/// How often to dump the live preview and seconds to the file.
const FLUSH_EVERY: Duration = Duration::from_millis(200);
const CEL_TYPE: &str = "wpisz";
const CEL_FILE: &str = "plik";

/// Contents of `stato.json` (field names as in `diktilo.py`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stato {
    pub stan: &'static str,
    pub id: u64,
    pub cel: String,
    pub sekundy: u64,
    pub podglad: String,
    pub tekst: String,
    pub blad: String,
    pub zrodlo: String,
}

impl Default for Stato {
    fn default() -> Self {
        Self {
            stan: "bezczynny",
            id: 0,
            cel: String::new(),
            sekundy: 0,
            podglad: String::new(),
            tekst: String::new(),
            blad: String::new(),
            zrodlo: String::new(),
        }
    }
}

/// How urgently to write a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    None,
    /// On the nearest tick (live preview).
    Lazy,
    /// Immediately (state change, result, error).
    Now,
}

/// State machine: core events → `stato.json`. No I/O, so testable.
#[derive(Debug, Default)]
pub struct Bridge {
    pub stato: Stato,
    /// Target ordered by a `ctl` command that will take over the nearest recording.
    pending_cel: Option<&'static str>,
    got_result: bool,
    started: Option<Instant>,
}

impl Bridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// Remembers the target for the recording that is about to start (the `start <target>` command).
    fn expect(&mut self, cel: &'static str) {
        self.pending_cel = Some(cel);
    }

    fn reset_texts(&mut self) {
        self.stato.podglad.clear();
        self.stato.tekst.clear();
        self.stato.blad.clear();
    }

    /// The result of a previous job must not overwrite a recording that is already in progress.
    fn awaiting_result(&self) -> bool {
        self.stato.stan == "rozpoznaje"
    }

    pub fn apply(&mut self, ev: &Event) -> Change {
        match ev {
            Event::State { state } => match state {
                RecordingState::Recording => {
                    self.stato.id += 1;
                    self.stato.cel = self.pending_cel.take().unwrap_or(CEL_TYPE).to_owned();
                    self.stato.stan = "nagrywam";
                    self.stato.sekundy = 0;
                    self.reset_texts();
                    self.got_result = false;
                    self.started = Some(Instant::now());
                    Change::Now
                }
                RecordingState::Processing => {
                    self.stato.stan = "rozpoznaje";
                    self.started = None;
                    Change::Now
                }
                RecordingState::Done if self.awaiting_result() => {
                    self.stato.stan = "gotowe";
                    if !self.got_result {
                        self.stato.blad = NOTHING_HINT.to_owned();
                    }
                    Change::Now
                }
                RecordingState::Error if self.awaiting_result() => {
                    self.stato.stan = "blad";
                    Change::Now
                }
                RecordingState::Idle => {
                    self.stato.stan = "bezczynny";
                    self.reset_texts();
                    self.started = None;
                    self.pending_cel = None;
                    Change::Now
                }
                RecordingState::Done | RecordingState::Error => Change::None,
            },
            Event::LiveText { text } => {
                if self.stato.stan == "nagrywam" && self.stato.podglad != *text {
                    self.stato.podglad = text.clone();
                    Change::Lazy
                } else {
                    Change::None
                }
            }
            Event::Result { text, .. } if self.awaiting_result() => {
                self.stato.tekst = text.clone();
                self.stato.podglad = text.clone();
                self.got_result = true;
                Change::Now
            }
            Event::Error { message } => {
                self.stato.stan = "blad";
                self.stato.blad = message.clone();
                self.started = None;
                self.pending_cel = None;
                Change::Now
            }
            Event::Result { .. } | Event::Level { .. } => Change::None,
        }
    }

    /// Clock tick: the recording seconds counter. `true` = a change to write.
    pub fn tick(&mut self) -> bool {
        match (self.stato.stan, self.started) {
            ("nagrywam", Some(t)) if t.elapsed().as_secs() != self.stato.sekundy => {
                self.stato.sekundy = t.elapsed().as_secs();
                true
            }
            _ => false,
        }
    }

    /// Command from `ctl` → command for the daemon (`None` = unknown or out of place).
    pub fn command(&mut self, line: &str) -> Option<ControlCommand> {
        let mut words = line.split_whitespace();
        let verb = words.next()?;
        let cel = words.next().unwrap_or(CEL_TYPE);
        let recording = self.stato.stan == "nagrywam";
        let start = |this: &mut Self| {
            let (cmd, cel) = match cel {
                CEL_TYPE => (ControlCommand::Start, CEL_TYPE),
                CEL_FILE => (ControlCommand::StartFile, CEL_FILE),
                _ => return None,
            };
            if recording {
                return None; // the daemon would ignore it anyway; we do not leave a false target behind
            }
            this.expect(cel);
            Some(cmd)
        };
        match verb {
            "start" => start(self),
            "toggle" if recording => Some(ControlCommand::Stop),
            "toggle" => start(self),
            "stop" => Some(ControlCommand::Stop),
            "cancel" => Some(ControlCommand::Cancel),
            _ => None,
        }
    }
}

fn write_stato(dir: &Path, stato: &Stato) {
    let result = serde_json::to_vec(stato)
        .map_err(io::Error::other)
        .and_then(|json| write_atomic_private(&dir.join(STATO_FILE), &json));
    if let Err(e) = result {
        tracing::warn!(dir = %dir.display(), "stato.json: {e}");
    }
}

/// Opens (and creates if missing) the `ctl` queue. A file with that name that is not a FIFO is an
/// error — we do not overwrite other people's files.
fn open_ctl(dir: &Path) -> io::Result<Lines<BufReader<pipe::Receiver>>> {
    let path = dir.join(CTL_FILE);
    match std::fs::symlink_metadata(&path) {
        Ok(m) if m.file_type().is_fifo() => {}
        Ok(_) => {
            return Err(io::Error::other(format!(
                "{} istnieje i nie jest kolejką FIFO",
                path.display()
            )))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let status = std::process::Command::new("mkfifo")
                .args(["-m", "600"])
                .arg(&path)
                .status()?;
            if !status.success() {
                return Err(io::Error::other(format!("mkfifo {} nie powiodło się", path.display())));
            }
        }
        Err(e) => return Err(e),
    }
    // read_write: the queue does not report EOF when the writer disconnects
    let rx = pipe::OpenOptions::new().read_write(true).open_receiver(&path)?;
    Ok(BufReader::new(rx).lines())
}

/// Bridge loop: core events → `stato.json`, commands from `ctl` → daemon commands.
/// Ends when the event channel closes (end of the daemon).
pub async fn run(
    dir: PathBuf,
    mut events: broadcast::Receiver<Event>,
    control: mpsc::UnboundedSender<ControlCommand>,
) {
    let mut bridge = Bridge::new();
    write_stato(&dir, &bridge.stato);
    let mut ctl = match open_ctl(&dir) {
        Ok(lines) => Some(lines),
        Err(e) => {
            tracing::error!(dir = %dir.display(), "kolejka ctl nie działa, polecenia z aplikacji wyłączone: {e}");
            None
        }
    };
    tracing::info!(dir = %dir.display(), "most dla aplikacji: stato.json i ctl");

    let mut tick = tokio::time::interval(FLUSH_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut dirty = false;
    loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Ok(ev) => match bridge.apply(&ev) {
                    Change::Now => { write_stato(&dir, &bridge.stato); dirty = false; }
                    Change::Lazy => dirty = true,
                    Change::None => {}
                },
                // lost events: the next state changes will overwrite the file anyway
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            line = async {
                match ctl.as_mut() {
                    Some(lines) => lines.next_line().await,
                    None => std::future::pending().await,
                }
            } => match line {
                Ok(Some(line)) => {
                    if !line.trim().is_empty() {
                        // TASK-86: commands from applications left no trace in the log, so a recording
                        // ordered by the window looked like a start without a shortcut from the gamepad
                        tracing::info!(line = %line.trim(), stan = %bridge.stato.stan, "ctl: polecenie z aplikacji");
                    }
                    if let Some(cmd) = bridge.command(line.trim()) {
                        if control.send(cmd).is_err() {
                            break; // the daemon is no longer listening
                        }
                    } else if !line.trim().is_empty() {
                        tracing::warn!(line = %line.trim(), "ctl: nieznane polecenie");
                    }
                }
                Ok(None) | Err(_) => ctl = None,
            },
            _ = tick.tick() => {
                if bridge.tick() { dirty = true; }
                if dirty { write_stato(&dir, &bridge.stato); dirty = false; }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistorySource;

    fn st(state: RecordingState) -> Event {
        Event::State { state }
    }

    fn result(text: &str) -> Event {
        Event::Result {
            job: 0,
            raw_text: text.into(),
            text: text.into(),
            source: HistorySource::Realtime,
            duration_secs: 1.0,
            language: None,
            time: String::new(),
        }
    }

    #[test]
    fn stato_json_has_the_fields_the_python_client_wrote() {
        let json = serde_json::to_value(Stato::default()).unwrap();
        let mut keys: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            ["blad", "cel", "id", "podglad", "sekundy", "stan", "tekst", "zrodlo"]
        );
        assert_eq!(json["stan"], "bezczynny");
    }

    #[test]
    fn full_dictation_cycle() {
        let mut b = Bridge::new();
        assert_eq!(b.apply(&st(RecordingState::Recording)), Change::Now);
        assert_eq!((b.stato.stan, b.stato.id, b.stato.cel.as_str()), ("nagrywam", 1, "wpisz"));
        assert_eq!(b.apply(&Event::LiveText { text: "ala ma".into() }), Change::Lazy);
        assert_eq!(b.apply(&Event::LiveText { text: "ala ma".into() }), Change::None);
        assert_eq!(b.stato.podglad, "ala ma");
        b.apply(&st(RecordingState::Processing));
        assert_eq!(b.stato.stan, "rozpoznaje");
        b.apply(&result("Ala ma kota."));
        b.apply(&st(RecordingState::Done));
        assert_eq!(b.stato.stan, "gotowe");
        assert_eq!((b.stato.tekst.as_str(), b.stato.blad.as_str()), ("Ala ma kota.", ""));
        // the next recording clears the previous result and bumps the id
        b.apply(&st(RecordingState::Recording));
        assert_eq!((b.stato.id, b.stato.tekst.as_str(), b.stato.podglad.as_str()), (2, "", ""));
    }

    #[test]
    fn done_without_result_gives_a_hint() {
        let mut b = Bridge::new();
        b.apply(&st(RecordingState::Recording));
        b.apply(&st(RecordingState::Processing));
        b.apply(&st(RecordingState::Done));
        assert_eq!(b.stato.stan, "gotowe");
        assert_eq!(b.stato.blad, NOTHING_HINT);
        assert!(b.stato.tekst.is_empty());
    }

    #[test]
    fn cancel_and_error() {
        let mut b = Bridge::new();
        b.apply(&st(RecordingState::Recording));
        b.apply(&Event::LiveText { text: "x".into() });
        b.apply(&st(RecordingState::Idle));
        assert_eq!((b.stato.stan, b.stato.podglad.as_str()), ("bezczynny", ""));
        b.apply(&Event::Error { message: "błąd nagrywania: brak mikrofonu".into() });
        assert_eq!(b.stato.stan, "blad");
        assert_eq!(b.stato.blad, "błąd nagrywania: brak mikrofonu");
    }

    #[test]
    fn late_result_of_previous_job_does_not_touch_running_recording() {
        let mut b = Bridge::new();
        b.apply(&st(RecordingState::Recording));
        b.apply(&st(RecordingState::Processing));
        b.apply(&st(RecordingState::Recording)); // new recording before the previous one finished
        assert_eq!(b.apply(&result("stary")), Change::None);
        assert_eq!(b.apply(&st(RecordingState::Done)), Change::None);
        assert_eq!((b.stato.stan, b.stato.tekst.as_str()), ("nagrywam", ""));
    }

    #[test]
    fn commands_and_targets() {
        let mut b = Bridge::new();
        assert_eq!(b.command("start wpisz"), Some(ControlCommand::Start));
        b.apply(&st(RecordingState::Recording));
        assert_eq!(b.stato.cel, "wpisz");
        // during recording: start is ignored, toggle ends it
        assert_eq!(b.command("start plik"), None);
        assert_eq!(b.command("toggle plik"), Some(ControlCommand::Stop));
        assert_eq!(b.command("stop"), Some(ControlCommand::Stop));
        assert_eq!(b.command("cancel"), Some(ControlCommand::Cancel));
        b.apply(&st(RecordingState::Idle));
        assert_eq!(b.command("toggle plik"), Some(ControlCommand::StartFile));
        b.apply(&st(RecordingState::Recording));
        assert_eq!(b.stato.cel, "plik");
        // no target = wpisz; unknown target and unknown command = nothing
        b.apply(&st(RecordingState::Idle));
        assert_eq!(b.command("start"), Some(ControlCommand::Start));
        assert_eq!(b.command("start cos"), None);
        assert_eq!(b.command("zrob cos"), None);
        assert_eq!(b.command(""), None);
    }

    #[test]
    fn rejected_start_does_not_leave_a_stale_target() {
        let mut b = Bridge::new();
        assert_eq!(b.command("start plik"), Some(ControlCommand::StartFile));
        b.apply(&Event::Error { message: "nagranie odrzucone".into() });
        b.apply(&st(RecordingState::Idle));
        b.apply(&st(RecordingState::Recording)); // keyboard shortcut
        assert_eq!(b.stato.cel, "wpisz");
    }

    #[tokio::test]
    async fn fifo_command_reaches_the_daemon_and_stato_is_written() {
        let dir = std::env::temp_dir().join(format!("diktilo-stato-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (ev_tx, ev_rx) = crate::api::event_channel();
        let (ctl_tx, mut ctl_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(dir.clone(), ev_rx, ctl_tx));

        // wait until the bridge creates the FIFO and writes the initial state
        let fifo = dir.join(CTL_FILE);
        for _ in 0..100 {
            if fifo.exists() && dir.join(STATO_FILE).exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(std::fs::symlink_metadata(&fifo).unwrap().file_type().is_fifo());
        std::fs::write(&fifo, "start plik\n").unwrap();
        let cmd = tokio::time::timeout(Duration::from_secs(2), ctl_rx.recv()).await;
        assert_eq!(cmd.unwrap(), Some(ControlCommand::StartFile));

        ev_tx.send(st(RecordingState::Recording)).unwrap();
        let mut seen = String::new();
        for _ in 0..100 {
            seen = std::fs::read_to_string(dir.join(STATO_FILE)).unwrap_or_default();
            if seen.contains("nagrywam") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let json: serde_json::Value = serde_json::from_str(&seen).unwrap();
        assert_eq!((json["stan"].as_str(), json["cel"].as_str()), (Some("nagrywam"), Some("plik")));

        drop(ev_tx);
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn regular_file_named_ctl_is_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("diktilo-stato-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(CTL_FILE), "moje dane").unwrap();
        assert!(open_ctl(&dir).is_err());
        assert_eq!(std::fs::read_to_string(dir.join(CTL_FILE)).unwrap(), "moje dane");
        std::fs::remove_dir_all(&dir).ok();
    }
}
