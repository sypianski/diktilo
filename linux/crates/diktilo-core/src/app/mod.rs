//! Push-to-talk daemon — wiring the modules into a single pipeline (TASK-43).
//!
//! Pipeline of a single recording:
//! `PttAction::Start` → [`Recorder`] + [`RealtimeSession::start`] (connecting in the background, audio
//! buffered until connected) + `Enhancer::begin()` (prewarm) → audio chunks →
//! `send_audio`; every `poll_interval` `poll_events()` and on each `live_text()` change →
//! `PrewarmSession::update` → `PttAction::Stop(_)` (every reason: release, timeout,
//! lost release — handled the same) → stop recording → `finish()` (with automatic
//! batch fallback) → `PrewarmSession::finish` → [`Paster::paste`] → notification.
//!
//! **Queueing** (decision): pressing the shortcut while the previous recording is still being processed
//! immediately starts a new recording (speech is not lost). Transcription and enhancement of each
//! recording run in parallel, but pasting is strictly sequential, in recording order
//! (FIFO) — texts do not interleave in the window. When `max_pending` recordings are
//! already waiting in the queue, a new press is rejected with a notification (nothing was recorded, so
//! nothing is lost).
//!
//! **Resilience**: the transcript is never lost — a paste failure leaves the text in the clipboard
//! (the notification says so), a failure of both clipboard and paste saves the text to a file in
//! `rescue_dir`; a transcription failure (realtime and batch) saves the recording as WAV. An audio
//! tool error = a notification with a hint, the daemon keeps running. Daemon shutdown
//! (SIGTERM) waits for the queue for at most `shutdown_grace`; whatever did not finish lands in
//! `rescue_dir` (a WAV recording or the finished text) — the `Ctx::inflight` registry.
//!
//! **Long utterances** (TASK-70): the shortcut drives a state machine with a continuous buffer
//! ([`Segments`]) — every `hotkey_max_recording_secs` `PttAction::Split` cuts the recording into segments
//! with no gap (the audio tool moves on to a new segment, the old one goes to recognition
//! and pasting; history entries share `utterance`/`part`). Segments > 30 s go to
//! Whisper in chunks split at silences, repetition loops are removed, and audio from the start of a loop is
//! recognized again ([`crate::longform`]). The most recent recordings stay as WAV next to the
//! history ([`RecordingStore`]).

pub mod beep;
pub mod notify;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::api::{ControlCommand, Event, LevelMeter, RecordingState};
use crate::history::{HistoryRecord, HistoryStore};

use crate::audio::{CaptureCommand, PcmChunk, Recorder};
use crate::config::Config;
use crate::enhance::{Clock, EnhanceOutcome, EnhanceSource, Enhancer, PrewarmSession, SystemClock};
use crate::error::{Error, Result};
use crate::hotkey::machine::{self, PttFeedback};
use crate::hotkey::{
    HotkeyBackend, HotkeySpec, PttAction, PttConfig, PttMachine, Segments, StopReason,
};
use crate::lang::tr;
use crate::paste::{PasteMode, PasteOutcome, Paster};
use crate::realtime::{self, RealtimeConfig, RealtimeSession, Transcript};
use crate::recordings::RecordingStore;

pub use notify::{
    BeepNotifier, CompositeNotifier, FeedbackMode, MockNotifier, Notification, Notifier,
    NotifySend, Urgency,
};

/// Default limit of recordings waiting to be pasted.
pub const DEFAULT_MAX_PENDING: usize = 3;
/// Default polling period for realtime events (preview → prewarm).
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// How long we wait for the queue to finish on SIGINT/SIGTERM. 30 s fits the typical worst
/// case of a short recording: connecting (≤10 s) + `finish_timeout` (10 s) + batch/LLM;
/// after it elapses, unfinished recordings end up in rescue files anyway. The systemd
/// unit has `TimeoutStopSec` with headroom above this value (scripts/install-deck.sh).
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(30);
/// Length of the text preview in the notification (characters).
pub const PREVIEW_CHARS: usize = 80;
/// Maximum single `append` when flushing audio buffered during connecting.
const FLUSH_SAMPLES: usize = 4_800;

/// Where to get audio from.
#[derive(Debug, Clone)]
pub enum AudioSource {
    /// Tool detection (`DIKTILO_AUDIO_TOOL` → pw-record → parec → arecord).
    Detect {
        device: Option<String>,
        /// How many ms of the recording start to discard (the recording tool's startup click).
        lead_trim_ms: u32,
    },
    /// Explicit command (tests: a fake tool printing known PCM).
    Command { cmd: CaptureCommand, chunk_ms: u32 },
}

impl AudioSource {
    fn start(&self) -> Result<Recorder> {
        match self {
            AudioSource::Detect { device, lead_trim_ms } => {
                Recorder::start_trimmed(device.as_deref(), *lead_trim_ms)
            }
            AudioSource::Command { cmd, chunk_ms } => Recorder::spawn(cmd, *chunk_ms),
        }
    }
}

/// Report from processing a single recording (logs/tests).
#[derive(Debug, Clone, Default)]
pub struct JobReport {
    pub transcript: Option<Transcript>,
    pub enhance: Option<EnhanceOutcome>,
    /// `Some(Ok)` = something succeeded (clipboard and/or typing), `Some(Err)` = nothing.
    pub paste: Option<std::result::Result<PasteOutcome, String>>,
    /// Recording or transcription error.
    pub error: Option<String>,
    /// Rescue file (WAV or text), if saved.
    pub rescued: Option<PathBuf>,
}

/// Dependencies injected into the daemon — in production [`AppDeps::from_config`], mocks in tests.
pub struct AppDeps {
    pub config: Config,
    pub hotkey: Box<dyn HotkeyBackend>,
    pub audio: AudioSource,
    pub realtime: RealtimeConfig,
    pub enhancer: Enhancer,
    pub paster: Paster,
    pub notifier: Arc<dyn Notifier>,
    pub clock: Arc<dyn Clock>,
    pub poll_interval: Duration,
    pub max_pending: usize,
    /// Directory for rescue files (`None` = do not save).
    pub rescue_dir: Option<PathBuf>,
    pub shutdown_grace: Duration,
    /// Optional report receiver (tests).
    pub reports: Option<mpsc::UnboundedSender<JobReport>>,
    /// Wykrywanie pola tekstowego w trybie cienia (TASK-94): tylko log werdyktu przy starcie
    /// nagrania i przed wklejeniem; `None` = wyłączone (`[pole] tryb = "wylaczone"`, testy).
    pub pole: Option<Arc<crate::pole::Cien>>,
}

/// `RealtimeConfig` from the config (URL, model, language); `engine = "local"` adds the local
/// engine (TASK-48 — the `whisper-server` process starts only on the first recording).
pub fn realtime_config(cfg: &Config) -> RealtimeConfig {
    let mut r = RealtimeConfig::new(cfg.speaches_url.clone(), cfg.model.clone());
    r.language = cfg.language.clone();
    r.prompt = crate::vocabulary::whisper_prompt(&cfg.vocabulary_terms());
    r.api_key = cfg.speaches_api_key.clone().filter(|k| !k.is_empty());
    r.silence_peak = cfg.silence_peak;
    r.remote = cfg
        .korekto_path()
        .and_then(|p| crate::remote::RemoteTranscriber::from_file(&p))
        .map(Arc::new);
    if cfg.engine != crate::local_engine::Engine::Speaches {
        r.local = Some(crate::local_engine::LocalEngine::from_config(cfg));
        r.prefer_remote = cfg.engine == crate::local_engine::Engine::Auto;
    }
    r
}

/// Default rescue directory: `$DIKTILO_STATE_DIR` or `$XDG_STATE_HOME/diktilo-gui`
/// (`~/.local/state/diktilo-gui`). NOT `~/.local/state/diktilo` — that directory belongs to the
/// old Python service on the Deck (TASK-47, [`crate::paths`]).
pub fn default_rescue_dir() -> Option<PathBuf> {
    crate::paths::state_dir()
}

impl AppDeps {
    /// Production dependencies: system clock, `notify-send`, tools from `PATH`.
    pub fn from_config(config: Config, hotkey: Box<dyn HotkeyBackend>) -> Result<Self> {
        Ok(Self {
            audio: AudioSource::Detect {
                device: config.audio_device.clone(),
                lead_trim_ms: config.lead_trim_ms,
            },
            realtime: realtime_config(&config),
            enhancer: Enhancer::from_config(&config)?,
            paster: Paster::from_config(&config),
            notifier: notify::notifier_for(config.feedback),
            clock: Arc::new(SystemClock),
            poll_interval: DEFAULT_POLL_INTERVAL,
            max_pending: DEFAULT_MAX_PENDING,
            rescue_dir: default_rescue_dir(),
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
            reports: None,
            pole: crate::pole::Cien::from_config(&config.pole),
            hotkey,
            config,
        })
    }
}

/// Push-to-talk daemon.
pub struct App {
    deps: AppDeps,
    /// Events for the GUI (TASK-47); `None` = no events (CLI).
    events: Option<broadcast::Sender<Event>>,
    /// Commands from the GUI (start/stop/cancel).
    control: Option<mpsc::UnboundedReceiver<ControlCommand>>,
    /// History store + mode id for entries.
    history: Option<(Arc<HistoryStore>, Option<String>)>,
    /// Daemon process lock (F9) held for the entire `run`.
    daemon_lock: Option<crate::daemon_lock::DaemonLock>,
    /// Authoritative recording state for the GUI (F4).
    state: Option<watch::Sender<RecordingState>>,
}

/// Shared state for the processing and pasting tasks.
struct Ctx {
    realtime: RealtimeConfig,
    paster: Paster,
    paste_mode: PasteMode,
    notifier: Arc<dyn Notifier>,
    rescue_dir: Option<PathBuf>,
    reports: Option<mpsc::UnboundedSender<JobReport>>,
    events: Option<broadcast::Sender<Event>>,
    /// Authoritative state for the GUI (F4): updated on every `Event::State` emission.
    state: Option<watch::Sender<RecordingState>>,
    history: Option<(Arc<HistoryStore>, Option<String>)>,
    /// Most recent recordings as WAV next to the history (TASK-70 AC5); `None` = no history / disabled.
    recordings: Option<RecordingStore>,
    /// Text field detector in shadow mode (TASK-94) — log only, blocks nothing.
    pole: Option<Arc<crate::pole::Cien>>,
    /// Recordings that were stopped but not yet pasted.
    pending: AtomicUsize,
    /// What to save if daemon shutdown interrupts a task (task id → state).
    inflight: Mutex<BTreeMap<u64, Rescuable>>,
    next_job: AtomicU64,
}

/// The most valuable form of a task's result so far — for the rescue save on shutdown.
enum Rescuable {
    Audio(Vec<i16>),
    Text(String),
}

impl Ctx {
    fn notify(&self, n: Notification) {
        if self.events.is_some() || self.state.is_some() {
            for e in events_for(&n) {
                self.emit(e);
            }
        }
        self.notifier.notify(&n);
    }

    fn emit(&self, e: Event) {
        if let (Some(st), Event::State { state }) = (&self.state, &e) {
            st.send_replace(*state);
        }
        if let Some(tx) = &self.events {
            let _ = tx.send(e); // no receivers is not an error
        }
    }

    fn track(&self, id: u64, what: Rescuable) {
        self.inflight.lock().unwrap().insert(id, what);
    }

    fn untrack(&self, id: u64) {
        self.inflight.lock().unwrap().remove(&id);
    }

    /// Saves to `rescue_dir` everything the tasks did not manage to deliver.
    fn rescue_unfinished(&self) -> Vec<PathBuf> {
        let left = std::mem::take(&mut *self.inflight.lock().unwrap());
        let mut saved = Vec::new();
        for what in left.into_values() {
            let error = "demon zamknięty przed dokończeniem przetwarzania".to_string();
            match what {
                Rescuable::Audio(pcm) if !pcm.is_empty() => {
                    let p = rescue(
                        self,
                        "nagranie",
                        "wav",
                        &crate::audio::wav_bytes(&pcm, 24_000, 1),
                    );
                    self.notify(Notification::TranscriptionFailed {
                        error,
                        saved: p.clone(),
                    });
                    saved.extend(p);
                }
                Rescuable::Text(t) if !t.trim().is_empty() => {
                    let p = rescue(self, "tekst", "txt", t.as_bytes());
                    self.notify(Notification::PasteFailed {
                        error,
                        preview: preview(&t),
                        saved: p.clone(),
                    });
                    saved.extend(p);
                }
                _ => {}
            }
        }
        saved
    }
}

enum Slot {
    /// Connecting to realtime in the background; audio waits in `Recording::pcm`.
    Connecting(JoinHandle<RealtimeSession>),
    Ready(Box<RealtimeSession>),
    /// The connecting task failed — on stop, a plain batch over `pcm`.
    Lost,
}

struct Recording {
    recorder: Option<Recorder>,
    slot: Slot,
    prewarm: PrewarmSession,
    /// The whole recording (24 kHz mono) — for flushing after connecting and for the rescue WAV.
    pcm: Vec<i16>,
    /// How many samples of `pcm` were already sent to the realtime session.
    sent: usize,
    last_live: String,
    audio_error: Option<String>,
    level: LevelMeter,
    /// "File" target (bridge for the app): the result only in the `Result` event, no pasting.
    file_only: bool,
    /// Shared id of the segments of one utterance (TASK-70); `None` = not split yet.
    utterance: Option<String>,
    /// Segment number (from 1).
    part: u32,
    /// Segment cut off by the continuous buffer — recording continues, so the result carries no notifications
    /// about the end (state, "ready" sound).
    continues: bool,
    /// Chunks of a long recording recognized remotely already while speaking.
    pipe: ChunkPipe,
    /// Punkt kontroli pola przy starcie (TASK-94, tryb cienia); odcinki ciągłego bufora dzielą
    /// go z pierwszym odcinkiem.
    pole: Option<crate::pole::StartPola>,
    /// Start of the whole utterance (daemon clock); segments share it.
    started: Instant,
    /// Started by a command (window, `ctl`, feedback), so the shortcut machine does not measure its time.
    by_command: bool,
    /// The approaching limit was already signalled (only for `by_command`; otherwise the machine does it).
    warned: bool,
}

/// How much later than the shortcut machine the main loop stops a recording started with the shortcut: the machine is
/// the first to do it, the loop only makes sure that no recording is endless.
const LIMIT_GRACE: Duration = Duration::from_secs(5);

/// What the time limit requires now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LimitStep {
    Warn,
    Stop,
}

impl Recording {
    /// Hard limit of every recording (TASK-99), whatever started it. `segments.max_total` counts from the start of the
    /// utterance. A recording started by a command is not split into segments (its receiver waits for one result), but
    /// it has the same limit and the same warning.
    fn limit_step(&mut self, now: Instant, segments: &Segments) -> Option<LimitStep> {
        let elapsed = now.saturating_duration_since(self.started);
        if !self.by_command {
            return (elapsed >= segments.max_total + LIMIT_GRACE).then_some(LimitStep::Stop);
        }
        if elapsed >= segments.max_total {
            return Some(LimitStep::Stop);
        }
        if !self.warned && elapsed + segments.warn_before >= segments.max_total {
            self.warned = true;
            return Some(LimitStep::Warn);
        }
        None
    }
}

/// Recognition while speaking (pipelining): once a recording exceeds 30 s, the first full
/// chunk (cut at silence, [`crate::longform::next_chunk`]) immediately goes to the Mac in the background, then the
/// following ones. After the button is released only the tail remains, so waiting does not grow with the length of
/// the dictation. The chunks are the same as in the plan for the whole recording (test `incremental_chunks_equal…`),
/// so the text comes out the same as without pipelining.
#[derive(Default)]
struct ChunkPipe {
    /// Start of the next chunk (after the overlap), where the tail begins.
    next_start: usize,
    /// Chunks already sent: sample range + task with the text.
    tasks: Vec<(std::ops::Range<usize>, JoinHandle<Result<String>>)>,
}

impl ChunkPipe {
    /// Drops in-flight tasks (cancel, silence).
    fn abort(&mut self) {
        for (_, h) in self.tasks.drain(..) {
            h.abort();
        }
    }
}

enum RecEvent {
    Chunk(PcmChunk),
    AudioEnded,
    Connected(Option<Box<RealtimeSession>>),
}

/// Next event of the ongoing recording; with no recording — never.
async fn next_rec_event(rec: Option<&mut Recording>) -> RecEvent {
    let Some(Recording { recorder, slot, .. }) = rec else {
        return std::future::pending().await;
    };
    let audio = async {
        match recorder.as_mut() {
            Some(r) => r.recv().await,
            None => std::future::pending().await,
        }
    };
    let conn = async {
        match slot {
            Slot::Connecting(h) => h.await.ok().map(Box::new),
            _ => std::future::pending().await,
        }
    };
    tokio::select! {
        c = audio => match c {
            Some(c) => RecEvent::Chunk(c),
            None => RecEvent::AudioEnded,
        },
        s = conn => RecEvent::Connected(s),
    }
}

impl Recording {
    /// Pipelining: sends to whisper on the Mac every chunk that has just become full.
    /// With no remote recognition, or in the pause after its error, it does nothing — then the whole thing
    /// (including the tail from `next_start`) goes the ordinary way after stop.
    fn pipeline_step(
        &mut self,
        remote: Option<&Arc<crate::remote::RemoteTranscriber>>,
        silence_peak: u32,
    ) {
        let Some(r) = remote else { return };
        let full = crate::longform::CHUNK_MAX.as_secs() as usize * realtime::SAMPLE_RATE as usize;
        if self.pcm.len() <= self.pipe.next_start + full {
            return; // still too short for a full chunk (cheap check on every chunk)
        }
        if !r.available() {
            return;
        }
        while let Some((range, next)) = crate::longform::next_chunk(
            &self.pcm,
            realtime::SAMPLE_RATE,
            crate::longform::CHUNK_MAX,
            crate::longform::CHUNK_OVERLAP,
            self.pipe.next_start,
        ) {
            let chunk = self.pcm[range.clone()].to_vec();
            let r = r.clone();
            let handle = tokio::spawn(async move { remote_piece(&r, silence_peak, chunk).await });
            tracing::debug!(
                from = range.start,
                to = range.end,
                "kawałek idzie do rozpoznania w trakcie mówienia"
            );
            self.pipe.tasks.push((range, handle));
            self.pipe.next_start = next;
        }
    }

    /// Sends to the realtime session the audio that has not been sent yet.
    async fn flush(&mut self) {
        if let Slot::Ready(s) = &mut self.slot {
            while self.sent < self.pcm.len() {
                let end = (self.sent + FLUSH_SAMPLES).min(self.pcm.len());
                s.send_audio(&self.pcm[self.sent..end]).await;
                self.sent = end;
            }
        }
    }

    /// Receives realtime events; preview change → prewarm. `true` = the preview changed.
    fn poll_live(&mut self) -> bool {
        if let Slot::Ready(s) = &mut self.slot {
            let _ = s.poll_events();
            let live = s.live_text();
            if live != self.last_live {
                tracing::debug!(chars = live.chars().count(), "podgląd realtime");
                self.prewarm.update(&live);
                self.last_live = live;
                return true;
            }
        }
        false
    }
}

impl App {
    pub fn new(deps: AppDeps) -> Self {
        Self {
            deps,
            events: None,
            control: None,
            history: None,
            daemon_lock: None,
            state: None,
        }
    }

    /// Authoritative recording state (F4, TASK-57): set in the same place where
    /// `Event::State` is produced (cf. [`crate::api::Core::current_state`]).
    pub fn with_state(mut self, tx: watch::Sender<RecordingState>) -> Self {
        self.state = Some(tx);
        self
    }

    /// Daemon process lock (F9, [`crate::daemon_lock`]) — held until the end of [`App::run`].
    /// In production (CLI, window) taken BEFORE choosing the shortcut backend.
    pub fn with_daemon_lock(mut self, lock: crate::daemon_lock::DaemonLock) -> Self {
        self.daemon_lock = Some(lock);
        self
    }

    /// Events for the GUI (TASK-47): state, live text, RMS level, result, errors.
    pub fn with_events(mut self, tx: broadcast::Sender<Event>) -> Self {
        self.events = Some(tx);
        self
    }

    /// Commands from the GUI: start/stop/cancel recording (alongside the global shortcut).
    pub fn with_control(mut self, rx: mpsc::UnboundedReceiver<ControlCommand>) -> Self {
        self.control = Some(rx);
        self
    }

    /// Saves every result to history (with the `mode` mode id).
    pub fn with_history(mut self, store: Arc<HistoryStore>, mode: Option<String>) -> Self {
        self.history = Some((store, mode));
        self
    }

    /// Main loop. Ends with `Ok` after `shutdown` (having finished the queue, at most
    /// `shutdown_grace`), `Err` when the shortcut fails to start or its backend dies.
    pub async fn run<S: Future<Output = ()>>(self, shutdown: S) -> Result<()> {
        let AppDeps {
            config,
            hotkey,
            audio,
            realtime,
            enhancer,
            paster,
            notifier,
            clock,
            poll_interval,
            max_pending,
            rescue_dir,
            shutdown_grace,
            reports,
            pole,
        } = self.deps;
        let gui_events = self.events;
        let mut control = self.control;
        let history = self.history;
        let _daemon_lock = self.daemon_lock;
        let gui_state = self.state;

        let spec = HotkeySpec::parse(&config.hotkey)?;
        let backend = hotkey.name();
        let stream = hotkey.start(spec).await?;
        let (events, _guard) = stream.into_parts();
        let (actions_tx, mut actions) = mpsc::channel(32);
        let (feedback_tx, feedback_rx) = mpsc::unbounded_channel();
        let segments = Segments::from_config(&config);
        let machine_task = tokio::spawn(machine::run_with_feedback(
            events,
            PttMachine::new(PttConfig::from_config(&config)).with_segments(segments),
            clock.clone(),
            actions_tx,
            Some(feedback_rx),
        ));
        tracing::info!(
            backend,
            hotkey = %config.hotkey,
            mode = ?config.hotkey_mode,
            speaches = %realtime.speaches_url,
            local_engine = realtime.local.is_some(),
            llm = enhancer.is_configured(),
            "diktilo: demon gotowy"
        );

        let recordings = history
            .as_ref()
            .and_then(|(h, _)| RecordingStore::from_config(h.path(), &config));
        let ctx = Arc::new(Ctx {
            realtime,
            paster,
            paste_mode: config.paste_mode,
            notifier,
            rescue_dir,
            reports,
            events: gui_events,
            state: gui_state,
            history,
            recordings,
            pole,
            pending: AtomicUsize::new(0),
            inflight: Mutex::new(BTreeMap::new()),
            next_job: AtomicU64::new(0),
        });
        let (job_tx, job_rx) = mpsc::unbounded_channel::<Job>();
        let worker = tokio::spawn(paste_worker(ctx.clone(), job_rx));
        if let Some(p) = &ctx.pole {
            p.uruchom(); // w tle: opcjonalne włączenie AT-SPI + połączenie z magistralą
        }

        let mut recording: Option<Recording> = None;
        let mut tick = tokio::time::interval(poll_interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::pin!(shutdown);

        let result = loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => {
                    tracing::info!("diktilo: zamykanie");
                    break Ok(());
                }
                action = actions.recv() => match action {
                    Some(PttAction::Start) => {
                        if recording.as_ref().is_some_and(|r| r.by_command) {
                            // the shortcut during a recording started by a command ends it; the machine must not
                            // think that it records (it would cut this recording into segments)
                            if let Some(rec) = recording.take() {
                                submit(&ctx, &job_tx, rec, StopReason::User);
                            }
                            let _ = feedback_tx.send(PttFeedback::StartRejected);
                        } else if recording.is_none() {
                            recording =
                                start_recording(&ctx, &audio, &enhancer, max_pending, false, clock.now());
                            if recording.is_none() {
                                // the machine must know that nothing is recording (toggle: A12)
                                let _ = feedback_tx.send(PttFeedback::StartRejected);
                            }
                        }
                    }
                    Some(PttAction::Stop(reason)) => {
                        if let Some(rec) = recording.take() {
                            submit(&ctx, &job_tx, rec, reason);
                        }
                    }
                    Some(PttAction::Split) => {
                        if let Some(rec) = recording.take() {
                            recording = split(&ctx, &job_tx, &enhancer, rec);
                        }
                    }
                    Some(PttAction::Warn) => {
                        if recording.is_some() {
                            ctx.notify(Notification::LimitApproaching {
                                remaining_secs: segments.warn_before.as_secs(),
                            });
                        }
                    }
                    None => {
                        let msg = format!("backend skrótu ({backend}) zakończył działanie");
                        ctx.notify(Notification::HotkeyFailed { error: msg.clone() });
                        break Err(Error::Io(std::io::Error::other(msg)));
                    }
                },
                cmd = async {
                    match control.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => match cmd {
                    Some(cmd @ (ControlCommand::Start | ControlCommand::StartFile)) => {
                        if recording.is_none() {
                            let file_only = cmd == ControlCommand::StartFile;
                            recording =
                                start_recording(&ctx, &audio, &enhancer, max_pending, file_only, clock.now())
                                    .map(|rec| Recording { by_command: true, ..rec });
                        }
                    }
                    Some(ControlCommand::Stop) => {
                        if let Some(rec) = recording.take() {
                            submit(&ctx, &job_tx, rec, StopReason::User);
                            // the shortcut (toggle) machine must not think it is recording
                            let _ = feedback_tx.send(PttFeedback::StartRejected);
                        }
                    }
                    Some(ControlCommand::Cancel) => {
                        if let Some(rec) = recording.take() {
                            cancel(rec);
                            ctx.notify(Notification::Cancelled); // → Idle + cancel sound
                            let _ = feedback_tx.send(PttFeedback::StartRejected);
                        }
                    }
                    None => control = None, // the sender is gone — only the shortcut from now on
                },
                ev = next_rec_event(recording.as_mut()) => {
                    let Some(rec) = recording.as_mut() else { continue };
                    match ev {
                        RecEvent::Chunk(c) => {
                            rec.pcm.extend_from_slice(&c);
                            rec.pipeline_step(ctx.realtime.remote.as_ref(), ctx.realtime.silence_peak);
                            if ctx.events.is_some() {
                                for rms in rec.level.push(&c) {
                                    ctx.emit(Event::Level { rms });
                                }
                            }
                            rec.flush().await;
                        }
                        RecEvent::AudioEnded => {
                            let mut r = rec.recorder.take().expect("zdarzenie tylko z nagrywaniem");
                            if let Err(e) = tokio::task::spawn_blocking(move || r.join())
                                .await
                                .unwrap_or(Ok(()))
                            {
                                let error = format!("nagrywanie przerwane: {e}");
                                ctx.notify(Notification::AudioFailed { error: error.clone() });
                                rec.audio_error = Some(error);
                            }
                        }
                        RecEvent::Connected(s) => {
                            rec.slot = match s {
                                Some(s) => Slot::Ready(s),
                                None => Slot::Lost,
                            };
                            rec.flush().await;
                        }
                    }
                }
                _ = tick.tick(), if recording.is_some() => {
                    if let Some(rec) = recording.as_mut() {
                        if rec.poll_live() {
                            ctx.emit(Event::LiveText { text: rec.last_live.clone() });
                        }
                    }
                    match recording.as_mut().and_then(|r| r.limit_step(clock.now(), &segments)) {
                        Some(LimitStep::Warn) => ctx.notify(Notification::LimitApproaching {
                            remaining_secs: segments.warn_before.as_secs(),
                        }),
                        Some(LimitStep::Stop) => {
                            if let Some(rec) = recording.take() {
                                submit(&ctx, &job_tx, rec, StopReason::Timeout);
                                let _ = feedback_tx.send(PttFeedback::StartRejected);
                            }
                        }
                        None => {}
                    }
                }
            }
        };

        // A recording in progress at shutdown time is processed too (we do not lose speech).
        if let Some(rec) = recording.take() {
            submit(&ctx, &job_tx, rec, StopReason::User);
        }
        drop(job_tx);
        if tokio::time::timeout(shutdown_grace, worker).await.is_err() {
            tracing::warn!("nie zdążono dokończyć kolejki w {shutdown_grace:?}");
            // the runtime is about to disappear along with the tasks — save recordings/texts
            let saved = ctx.rescue_unfinished();
            tracing::warn!(files = saved.len(), "zapisano niedokończone zadania");
        }
        machine_task.abort();
        if let Some(engine) = &ctx.realtime.local {
            engine.shutdown(); // whisper-server does not outlive the daemon (TASK-48)
        }
        result
    }
}

fn start_recording(
    ctx: &Arc<Ctx>,
    audio: &AudioSource,
    enhancer: &Enhancer,
    max_pending: usize,
    file_only: bool,
    started: Instant,
) -> Option<Recording> {
    let queued = ctx.pending.load(Ordering::SeqCst);
    if queued >= max_pending {
        ctx.notify(Notification::Rejected { queued });
        return None;
    }
    let recorder = match audio.start() {
        Ok(r) => r,
        Err(e) => {
            ctx.notify(Notification::AudioFailed {
                error: e.to_string(),
            });
            return None;
        }
    };
    let handle = tokio::spawn(RealtimeSession::start(ctx.realtime.clone()));
    ctx.notify(Notification::RecordingStarted { queued });
    // tryb cienia (TASK-94): sonda w tle, start nagrania na nią nie czeka; cel „plik” pomijamy
    let pole = if file_only {
        None
    } else {
        ctx.pole.as_ref().map(|p| p.przy_starcie())
    };
    Some(Recording {
        recorder: Some(recorder),
        slot: Slot::Connecting(handle),
        prewarm: enhancer.begin(),
        pcm: Vec::new(),
        sent: 0,
        last_live: String::new(),
        audio_error: None,
        level: LevelMeter::default(),
        file_only,
        utterance: None,
        part: 1,
        continues: false,
        pipe: ChunkPipe::default(),
        pole,
        started,
        by_command: false,
        warned: false,
    })
}

/// Continuous buffer (TASK-70 AC1): segment `rec` goes to recognition and pasting, while recording
/// continues in a new segment with the SAME audio tool — the next chunks already land in the new
/// segment, so nothing is lost between segments. The tool already died → an ordinary stop at the limit.
fn split(
    ctx: &Arc<Ctx>,
    jobs: &mpsc::UnboundedSender<Job>,
    enhancer: &Enhancer,
    mut rec: Recording,
) -> Option<Recording> {
    let Some(recorder) = rec.recorder.take() else {
        submit(ctx, jobs, rec, StopReason::Timeout);
        return None;
    };
    let utterance = rec
        .utterance
        .get_or_insert_with(crate::util::new_id)
        .clone();
    let part = rec.part + 1;
    let next = Recording {
        recorder: Some(recorder),
        slot: Slot::Connecting(tokio::spawn(RealtimeSession::start(ctx.realtime.clone()))),
        prewarm: enhancer.begin(),
        pcm: Vec::new(),
        sent: 0,
        last_live: String::new(),
        audio_error: None,
        level: LevelMeter::default(),
        file_only: rec.file_only,
        utterance: Some(utterance),
        part,
        continues: false,
        pipe: ChunkPipe::default(),
        pole: rec.pole.clone(),
        started: rec.started,
        by_command: rec.by_command,
        warned: rec.warned,
    };
    rec.continues = true;
    tracing::info!(
        part = rec.part,
        samples = rec.pcm.len(),
        "koniec odcinka — rozpoznaję go i nagrywam dalej (ciągły bufor)"
    );
    ctx.notify(Notification::SegmentSplit { part });
    enqueue(ctx, jobs, rec);
    Some(next)
}

/// Cancelling a recording from the GUI: stop the tool, drop the session and prewarm.
fn cancel(mut rec: Recording) {
    tracing::info!(samples = rec.pcm.len(), "nagranie anulowane");
    rec.pipe.abort();
    if let Some(mut r) = rec.recorder.take() {
        tokio::task::spawn_blocking(move || {
            let _ = r.stop();
        });
    }
    if let Slot::Connecting(h) = &rec.slot {
        h.abort();
    }
}

/// A task in the paste queue: id (`Ctx::inflight` registry) + processing.
type Job = (u64, JoinHandle<Processed>);

fn submit(ctx: &Arc<Ctx>, jobs: &mpsc::UnboundedSender<Job>, rec: Recording, reason: StopReason) {
    tracing::info!(?reason, samples = rec.pcm.len(), "stop nagrywania");
    ctx.notify(Notification::Processing { reason });
    enqueue(ctx, jobs, rec);
}

/// A recording (or segment) to process and put in the paste queue.
fn enqueue(ctx: &Arc<Ctx>, jobs: &mpsc::UnboundedSender<Job>, rec: Recording) {
    ctx.pending.fetch_add(1, Ordering::SeqCst);
    let id = ctx.next_job.fetch_add(1, Ordering::SeqCst);
    ctx.track(id, Rescuable::Audio(rec.pcm.clone()));
    let handle = tokio::spawn(process(ctx.clone(), id, rec));
    if jobs.send((id, handle)).is_err() {
        // only when the worker is already dead (shutting down) — should not happen
        tracing::error!("kolejka wklejania zamknięta — nagranie porzucone");
    }
}

/// Result of processing a recording (before pasting).
enum Processed {
    Text {
        transcript: Transcript,
        enhanced: EnhanceOutcome,
        audio_error: Option<String>,
        /// Recording length [s].
        duration_secs: f64,
        job: u64,
        /// No pasting ("file" target).
        file_only: bool,
        /// The recording (for the WAV store next to history, TASK-70 AC5).
        pcm: Vec<i16>,
        /// Utterance of multiple segments: (id, segment number).
        utterance: Option<(String, u32)>,
        /// Recording continues (segment of the continuous buffer) — no end-of-recording notifications.
        continues: bool,
        /// Punkt kontroli pola ze startu (TASK-94).
        pole: Option<crate::pole::StartPola>,
    },
    Nothing {
        transcript: Option<Transcript>,
        audio_error: Option<String>,
        continues: bool,
    },
    Failed {
        error: String,
        saved: Option<PathBuf>,
        /// Recording continues (segment of the continuous buffer).
        continues: bool,
    },
}

/// Stop recording + transcription + enhancement (runs in parallel with the others).
async fn process(ctx: Arc<Ctx>, id: u64, mut rec: Recording) -> Processed {
    let file_only = rec.file_only;
    let continues = rec.continues;
    let utterance = rec.utterance.clone().map(|u| (u, rec.part));
    if let Some(mut r) = rec.recorder.take() {
        // `stop` = kill + (bounded, ≤ ~2 s) wait for the reader thread; the channel is
        // unbounded, so the thread does not wait for us — we drain the remaining chunks AFTER stop
        // until `None` (TASK-45/A2: previously a full channel deadlocked stop)
        let (mut r, res) = tokio::task::spawn_blocking(move || {
            let res = r.stop();
            (r, res)
        })
        .await
        .expect("wątek zatrzymania nagrywania");
        while let Some(c) = r.recv().await {
            rec.pcm.extend_from_slice(&c);
        }
        if let Err(e) = res {
            rec.audio_error.get_or_insert(e.to_string());
        }
        ctx.track(id, Rescuable::Audio(rec.pcm.clone()));
    }
    let audio_error = rec.audio_error.take();
    if rec.pcm.is_empty() {
        return Processed::Nothing {
            transcript: None,
            audio_error,
            continues,
        };
    }

    // connecting is still in progress (short recording / slow server) — wait (≤ connect_timeout)
    rec.slot = match std::mem::replace(&mut rec.slot, Slot::Lost) {
        Slot::Connecting(h) => h
            .await
            .map(|s| Slot::Ready(Box::new(s)))
            .unwrap_or(Slot::Lost),
        other => other,
    };
    rec.flush().await;
    // segment of the continuous buffer: the live view already shows the next segment, not this one
    if rec.poll_live() && !continues {
        ctx.emit(Event::LiveText {
            text: rec.last_live.clone(),
        });
    }

    let pcm = std::mem::take(&mut rec.pcm);
    let duration_secs = pcm.len() as f64 / f64::from(crate::audio::TARGET_RATE);
    // long segments go to Whisper in chunks ≤ 30 s cut at silences (TASK-70 AC4)
    let long = duration_secs > crate::longform::CHUNK_MAX.as_secs_f64();
    let silent =
        crate::local_engine::is_silent(&pcm, realtime::SAMPLE_RATE, ctx.realtime.silence_peak);
    // large-v3 on the Mac is the first choice; no network / error / empty text → the ordinary engine
    let mut pipe = std::mem::take(&mut rec.pipe);
    let remote_text = match &ctx.realtime.remote {
        Some(r) if !silent && long => {
            // chunks recognized while speaking + the tail in waves (the round-trip overhead overlaps,
            // the server computes one by one); the result is joined in recording order
            remote_chunked(r, ctx.realtime.silence_peak, &pcm, pipe)
                .await
                .map_err(|e| tracing::warn!("rozpoznanie zdalne kawałkami nie wyszło: {e}"))
                .ok()
                .map(|c| c.text)
                .filter(|t| !t.trim().is_empty())
        }
        Some(r) if !silent => {
            pipe.abort();
            r.transcribe(&pcm).await.filter(|t| !t.is_empty())
        }
        _ => {
            pipe.abort();
            None
        }
    };
    let slot = std::mem::replace(&mut rec.slot, Slot::Lost);
    let transcript = match remote_text {
        Some(text) => Ok(Transcript {
            text,
            source: realtime::TranscriptSource::Remote,
        }),
        None => match slot {
            Slot::Ready(s) => s.finish().await,
            _ if long => chunked_final(&ctx.realtime, &pcm).await,
            _ => realtime::transcribe_final(&ctx.realtime, &pcm).await,
        },
    };
    // empty realtime result on an audible recording: repeat with batch (a retry error does not spoil the result)
    let transcript = match transcript {
        Ok(t) if realtime::realtime_empty_but_audible(&t, &pcm, ctx.realtime.silence_peak) => {
            tracing::warn!("realtime zwrócił pusty tekst mimo sygnału w nagraniu — batch");
            match realtime::transcribe_fallback(&ctx.realtime, &pcm).await {
                Ok(retry) => Ok(retry),
                Err(e) => {
                    tracing::warn!("powtórka batchem nie wyszła: {e}");
                    Ok(t)
                }
            }
        }
        other => other,
    };
    let transcript = match transcript {
        Ok(t) => t,
        Err(e) => {
            ctx.untrack(id); // we save it ourselves, here and now
            let saved = rescue(
                &ctx,
                "nagranie",
                "wav",
                &crate::audio::wav_bytes(&pcm, 24_000, 1),
            );
            return Processed::Failed {
                error: e.to_string(),
                saved,
                continues,
            };
        }
    };
    // known hallucinated sentence on a silent recording ("Dziękuję za oglądanie", "Thanks for watching") → treat as an empty result
    let transcript = if crate::local_engine::is_hallucination(&transcript.text, &pcm) {
        tracing::warn!(chars = transcript.text.chars().count(), "odrzucono zmyślone zdanie na cichym nagraniu");
        Transcript {
            text: String::new(),
            ..transcript
        }
    } else {
        transcript
    };
    // Whisper loop (TASK-70 AC3) — after every path: remote, realtime, batch, local
    let transcript = match crate::longform::collapse_repetitions(&transcript.text) {
        None => transcript,
        Some(fix) => {
            let cfg = &ctx.realtime;
            let repaired =
                crate::longform::repair_loop(fix, &pcm, realtime::SAMPLE_RATE, move |c| {
                    transcribe_piece(cfg, c)
                })
                .await;
            tracing::warn!(
                removed = repaired.removed,
                from_secs = ?repaired.retranscribed_from_secs,
                "pętla Whispera usunięta"
            );
            Transcript {
                text: repaired.text,
                ..transcript
            }
        }
    };
    tracing::info!(source = ?transcript.source, chars = transcript.text.chars().count(), "transkrypt");
    ctx.track(id, Rescuable::Text(transcript.text.clone()));
    if transcript.text.trim().is_empty() {
        return Processed::Nothing {
            transcript: Some(transcript),
            audio_error,
            continues,
        };
    }
    let enhanced = rec.prewarm.finish(&transcript.text).await;
    tracing::info!(source = ?enhanced.source, "poprawka tekstu");
    ctx.track(id, Rescuable::Text(enhanced.text.clone()));
    if enhanced.text.trim().is_empty() {
        return Processed::Nothing {
            transcript: Some(transcript),
            audio_error,
            continues,
        };
    }
    Processed::Text {
        transcript,
        enhanced,
        audio_error,
        duration_secs,
        job: id,
        file_only,
        pcm,
        utterance,
        continues,
        pole: rec.pole.take(),
    }
}

/// How many chunks of a long recording go to whisper on the Mac at once (`korekto` is multithreaded,
/// whisper-server processes the chunks one by one, so more than a few gains nothing).
const REMOTE_PARALLEL_CHUNKS: usize = 4;

/// A long recording through whisper on the Mac: chunks already recognized while speaking
/// ([`ChunkPipe`]) + the tail (the rest from `next_start`, planned like the rest of the recording) in waves of
/// [`REMOTE_PARALLEL_CHUNKS`]. An error in any chunk = an error of the whole (the caller has a local fallback).
async fn remote_chunked(
    r: &crate::remote::RemoteTranscriber,
    silence_peak: u32,
    pcm: &[i16],
    mut pipe: ChunkPipe,
) -> Result<crate::longform::Chunked> {
    let rate = realtime::SAMPLE_RATE;
    let early = pipe.tasks.len();
    let mut ranges = Vec::new();
    let mut pieces = Vec::new();
    for (range, handle) in std::mem::take(&mut pipe.tasks) {
        let text = handle
            .await
            .map_err(|e| Error::Realtime(format!("zadanie kawałka nie dokończyło się: {e}")))??;
        ranges.push(range);
        pieces.push(text);
    }
    let base = pipe.next_start.min(pcm.len());
    let tail = crate::longform::plan_chunks(
        &pcm[base..],
        rate,
        crate::longform::CHUNK_MAX,
        crate::longform::CHUNK_OVERLAP,
    );
    for wave in tail.chunks(REMOTE_PARALLEL_CHUNKS) {
        let futs: Vec<_> = wave
            .iter()
            .map(|rg| remote_piece(r, silence_peak, pcm[base + rg.start..base + rg.end].to_vec()))
            .collect();
        let got = futures_util::future::try_join_all(futs).await?;
        for (rg, text) in wave.iter().zip(got) {
            ranges.push(base + rg.start..base + rg.end);
            pieces.push(text);
        }
    }
    if early > 0 {
        tracing::info!(
            early,
            tail = ranges.len() - early,
            "kawałki rozpoznane już w trakcie mówienia — po puszczeniu tylko ogon"
        );
    }
    Ok(crate::longform::assemble_chunks(&ranges, pieces, rate))
}

/// A chunk of a long recording for large-v3 (`korekto`): silence → empty text without a request,
/// no response → error (then the whole goes through the ordinary engine).
async fn remote_piece(
    r: &crate::remote::RemoteTranscriber,
    silence_peak: u32,
    pcm: Vec<i16>,
) -> Result<String> {
    if crate::local_engine::is_silent(&pcm, realtime::SAMPLE_RATE, silence_peak) {
        return Ok(String::new());
    }
    let text = r
        .transcribe(&pcm)
        .await
        .ok_or_else(|| Error::Realtime("rozpoznanie zdalne nie odpowiedziało".into()))?;
    Ok(if crate::local_engine::is_hallucination(&text, &pcm) {
        String::new()
    } else {
        text
    })
}

/// Recognition of a single chunk (re-recognition after a loop, `diktilo retranscribe`):
/// large-v3 (`korekto`) when available; without it / on error speaches batch or the local engine.
/// Silence → empty text, a known hallucinated sentence on a silent chunk → empty text.
pub async fn transcribe_piece(cfg: &RealtimeConfig, pcm: Vec<i16>) -> Result<String> {
    if crate::local_engine::is_silent(&pcm, realtime::SAMPLE_RATE, cfg.silence_peak) {
        return Ok(String::new());
    }
    let remote = match &cfg.remote {
        Some(r) => r.transcribe(&pcm).await.filter(|t| !t.is_empty()),
        None => None,
    };
    let text = match remote {
        Some(t) => t,
        None => realtime::transcribe_fallback(cfg, &pcm).await?.text,
    };
    Ok(if crate::local_engine::is_hallucination(&text, &pcm) {
        String::new()
    } else {
        text
    })
}

/// Batch / local engine in chunks (a long segment without a realtime session, TASK-70 AC4).
async fn chunked_final(cfg: &RealtimeConfig, pcm: &[i16]) -> Result<Transcript> {
    let source = Mutex::new(None);
    let source_ref = &source;
    let out = crate::longform::transcribe_chunked(pcm, realtime::SAMPLE_RATE, move |c| async move {
        let t = realtime::transcribe_final(cfg, &c).await?;
        *source_ref.lock().unwrap() = Some(t.source);
        Ok::<String, Error>(t.text)
    })
    .await?;
    let source = (*source.lock().unwrap()).unwrap_or(realtime::TranscriptSource::Batch);
    Ok(Transcript {
        text: out.text,
        source,
    })
}

/// Re-recognition of a saved recording (`diktilo retranscribe <id>`, TASK-70 AC5):
/// in chunks ≤ 30 s, with loop removal.
pub async fn retranscribe(cfg: &RealtimeConfig, pcm: &[i16]) -> Result<String> {
    let out = crate::longform::transcribe_chunked(pcm, realtime::SAMPLE_RATE, move |c| {
        transcribe_piece(cfg, c)
    })
    .await?;
    if out.removed > 0 {
        tracing::warn!(removed = out.removed, "pętla Whispera — usunięto powtórzenia");
    }
    Ok(out.text)
}

/// Pastes results strictly in recording order.
async fn paste_worker(ctx: Arc<Ctx>, mut jobs: mpsc::UnboundedReceiver<Job>) {
    while let Some((id, handle)) = jobs.recv().await {
        let processed = handle.await.unwrap_or_else(|e| Processed::Failed {
            error: format!("wewnętrzny błąd przetwarzania: {e}"),
            saved: None,
            continues: false,
        });
        let report = deliver(&ctx, processed).await;
        ctx.untrack(id);
        ctx.pending.fetch_sub(1, Ordering::SeqCst);
        if let Some(tx) = &ctx.reports {
            let _ = tx.send(report);
        }
    }
}

async fn deliver(ctx: &Ctx, processed: Processed) -> JobReport {
    match processed {
        Processed::Failed { error, saved, continues } => {
            ctx.notify(if continues {
                Notification::SegmentFailed {
                    error: format!("{}: {error}", tr("błąd transkrypcji", "transcription error")),
                    saved: saved.clone(),
                }
            } else {
                Notification::TranscriptionFailed {
                    error: error.clone(),
                    saved: saved.clone(),
                }
            });
            JobReport {
                error: Some(error),
                rescued: saved,
                ..Default::default()
            }
        }
        Processed::Nothing {
            transcript,
            audio_error,
            continues,
        } => {
            // the audio error was already reported at the time of the failure; here only the result
            if continues {
                tracing::info!("odcinek bez tekstu — nagrywanie trwa dalej");
            } else {
                ctx.notify(Notification::NothingRecognized);
            }
            JobReport {
                transcript,
                error: audio_error,
                ..Default::default()
            }
        }
        Processed::Text {
            transcript,
            enhanced,
            audio_error,
            duration_secs,
            job,
            file_only,
            pcm,
            utterance,
            continues,
            pole,
        } => {
            // a segment cut mid-sentence (continuous buffer) gets no period — speech continues
            let text = if continues {
                enhanced.text.trim_end().to_owned()
            } else {
                crate::enhance::chain::ensure_terminal_punctuation(&enhanced.text)
            };
            record_result(
                ctx,
                job,
                &transcript,
                &text,
                duration_secs,
                &pcm,
                utterance.as_ref(),
            );
            drop(pcm);
            if file_only {
                // "file" target: the app takes the text from the Result event (stato.json), nothing
                // goes to the focused window or the clipboard
                if !continues {
                    ctx.emit(Event::State { state: RecordingState::Done });
                }
                return JobReport {
                    transcript: Some(transcript),
                    enhance: Some(enhanced),
                    error: audio_error,
                    ..Default::default()
                };
            }
            let preview = preview(&text);
            let mut report = JobReport {
                transcript: Some(transcript),
                enhance: Some(enhanced.clone()),
                error: audio_error,
                ..Default::default()
            };
            // tryb cienia (TASK-94): sonda rusza w tle równolegle z wklejaniem, wpis po wyniku
            let kontrola = ctx.pole.as_ref().map(|p| p.przed_wklejeniem(pole.as_ref()));
            let wynik = ctx.paster.paste(&for_paste(&text)).await;
            if let Some(k) = kontrola {
                let wklejono = matches!(&wynik, Ok(o) if o.pasted_with.is_some());
                k.zakoncz(wklejono, text.chars().count());
            }
            match wynik {
                Ok(o) => {
                    let n = match o.pasted_with {
                        Some(tool) => Notification::Pasted {
                            preview,
                            tool: tool.into(),
                            clipboard: o.clipboard,
                            llm_error: match &enhanced.source {
                                EnhanceSource::Failed(e) => Some(e.clone()),
                                _ => None,
                            },
                        },
                        None => Notification::ClipboardOnly {
                            preview,
                            reason: (ctx.paste_mode != PasteMode::ClipboardOnly)
                                .then(|| o.failure_summary()),
                            partial: o.partial,
                        },
                    };
                    let not_typed = o.pasted_with.is_none() && ctx.paste_mode != PasteMode::ClipboardOnly;
                    if continues && not_typed {
                        // the next segment will replace this one in the clipboard, hence also a file
                        tracing::warn!("odcinek nie został wpisany: {}", o.failure_summary());
                        let saved = rescue(ctx, "tekst", "txt", text.as_bytes());
                        ctx.notify(Notification::SegmentFailed {
                            error: segment_not_typed(&o),
                            saved: saved.clone(),
                        });
                        report.rescued = saved;
                    } else if continues {
                        // segment of the continuous buffer: recording continues, no "ready"
                        tracing::info!("odcinek wklejony — nagrywanie trwa dalej");
                    } else {
                        ctx.notify(n);
                    }
                    report.paste = Some(Ok(o));
                }
                Err(e) => {
                    tracing::warn!(chars = text.chars().count(), "nie udało się wkleić ani skopiować: {e}");
                    let saved = rescue(ctx, "tekst", "txt", text.as_bytes());
                    ctx.notify(if continues {
                        Notification::SegmentFailed { error: e.to_string(), saved: saved.clone() }
                    } else {
                        Notification::PasteFailed {
                            error: e.to_string(),
                            preview,
                            saved: saved.clone(),
                        }
                    });
                    report.paste = Some(Err(e.to_string()));
                    report.rescued = saved;
                }
            }
            report
        }
    }
}

/// Why a segment is not (wholly) in the window; without the dictated text.
fn segment_not_typed(o: &crate::paste::PasteOutcome) -> String {
    let what = if o.partial {
        tr("wpisano tylko część odcinka", "only a part of the segment was typed")
    } else {
        tr("nie udało się wpisać odcinka", "the segment could not be typed")
    };
    format!("{what} ({})", o.failure_summary())
}

/// Result for the GUI ([`Event::Result`]) and history — before pasting, so the text is not
/// lost even when pasting fails.
fn record_result(
    ctx: &Ctx,
    job: u64,
    transcript: &Transcript,
    text: &str,
    duration_secs: f64,
    pcm: &[i16],
    utterance: Option<&(String, u32)>,
) {
    if ctx.events.is_none() && ctx.history.is_none() {
        return;
    }
    let language = ctx.realtime.language.clone();
    let source = transcript.source.into();
    let mut rec = HistoryRecord::new(
        transcript.text.clone(),
        text,
        ctx.history.as_ref().and_then(|(_, m)| m.clone()),
        duration_secs,
        language.clone(),
        source,
    );
    if let Some((u, part)) = utterance {
        rec = rec.with_utterance(u.clone(), *part);
    }
    if let Some((store, _)) = &ctx.history {
        match store.append(&rec) {
            Err(e) => {
                tracing::error!("nie udało się zapisać historii: {e}");
                ctx.emit(Event::Error {
                    message: format!("nie udało się zapisać historii: {e}"),
                });
            }
            // the recording under the entry id — for `diktilo retranscribe <id>` (TASK-70 AC5)
            Ok(()) => {
                if let Some(r) = &ctx.recordings {
                    if let Err(e) = r.save(&rec.id, pcm, crate::audio::TARGET_RATE) {
                        tracing::warn!("nie udało się zachować nagrania {}: {e}", rec.id);
                    }
                }
            }
        }
    }
    ctx.emit(Event::Result {
        job,
        raw_text: rec.raw_text,
        text: rec.final_text,
        source,
        duration_secs,
        language,
        time: rec.time,
    });
}

/// GUI events corresponding to a notification (a single place mapping the state).
fn events_for(n: &Notification) -> Vec<Event> {
    let state = |state| Event::State { state };
    let error = |message: String| Event::Error { message };
    match n {
        Notification::RecordingStarted { .. } => vec![state(RecordingState::Recording)],
        Notification::Processing { .. } => vec![state(RecordingState::Processing)],
        Notification::Cancelled => vec![state(RecordingState::Idle)],
        Notification::ClipboardOnly { partial: true, .. } => vec![
            error(
                tr(
                    "wpisano tylko część tekstu, całość jest w schowku",
                    "only a part of the text was typed; all of it is in the clipboard",
                )
                .into(),
            ),
            state(RecordingState::Error),
        ],
        Notification::Pasted { .. }
        | Notification::ClipboardOnly { .. }
        | Notification::NothingRecognized => vec![state(RecordingState::Done)],
        Notification::Rejected { queued } => vec![error(tr(
            format!("nagranie odrzucone — w kolejce czeka już {queued} nagrań"),
            format!("recording rejected — {queued} recordings are already waiting"),
        ))],
        Notification::AudioFailed { error: e } => vec![error(format!("{}: {e}", tr("błąd nagrywania", "recording error")))],
        Notification::TranscriptionFailed { error: e, .. } => vec![
            error(format!("{}: {e}", tr("błąd transkrypcji", "transcription error"))),
            state(RecordingState::Error),
        ],
        Notification::PasteFailed { error: e, .. } => vec![
            error(format!("{}: {e}", tr("nie udało się wkleić", "the text could not be typed"))),
            state(RecordingState::Error),
        ],
        Notification::HotkeyFailed { error: e } => vec![
            error(format!("{}: {e}", tr("skrót nie działa", "the shortcut does not work"))),
            state(RecordingState::Error),
        ],
        // recording continues — no state change (signalled only by sound / notification)
        Notification::LimitApproaching { .. }
        | Notification::SegmentSplit { .. }
        | Notification::SegmentFailed { .. } => Vec::new(),
    }
}

/// Text to paste: always ends with a space, so the next dictated phrase does not stick
/// to the previous one. Empty text stays empty; the space is not duplicated.
/// Control characters other than a new line and a tab are dropped: the text comes from a recognition server
/// or an LLM and may land in a terminal, where e.g. ESC or Ctrl+C would act as a key press.
fn for_paste(text: &str) -> String {
    let text: String = text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect();
    if text.is_empty() || text.ends_with(' ') {
        text
    } else {
        format!("{text} ")
    }
}

/// Shortened text preview for the notification.
pub fn preview(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= PREVIEW_CHARS {
        flat
    } else {
        let mut s: String = flat.chars().take(PREVIEW_CHARS).collect();
        s.push('…');
        s
    }
}

/// Saves a rescue file in `rescue_dir`; errors only in the log.
fn rescue(ctx: &Ctx, stem: &str, ext: &str, data: &[u8]) -> Option<PathBuf> {
    let dir = ctx.rescue_dir.as_deref()?;
    match write_rescue(dir, stem, ext, data) {
        Ok(p) => {
            tracing::warn!(path = %p.display(), "zapisano plik ratunkowy");
            Some(p)
        }
        Err(e) => {
            tracing::error!(
                "nie udało się zapisać pliku ratunkowego w {}: {e}",
                dir.display()
            );
            None
        }
    }
}

fn write_rescue(dir: &Path, stem: &str, ext: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    // Recordings and transcripts are private data: directory 0700, files 0600 (regardless of umask).
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // The directory may have been created earlier with loose permissions (e.g. an older version).
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    for n in 0..1000 {
        let p = dir.join(format!("{stem}-{}-{n}.{ext}", ts.as_secs()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&p)
        {
            Ok(mut f) => {
                std::io::Write::write_all(&mut f, data)?;
                return Ok(p);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("za dużo plików ratunkowych"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_truncates_and_flattens() {
        assert_eq!(preview("ala\nma  kota"), "ala ma kota");
        let long = "ż".repeat(200);
        let p = preview(&long);
        assert_eq!(p.chars().count(), PREVIEW_CHARS + 1);
        assert!(p.ends_with('…'));
    }

    #[test]
    fn for_paste_appends_single_trailing_space() {
        assert_eq!(for_paste("ala ma kota"), "ala ma kota ");
        assert_eq!(for_paste("ala ma kota "), "ala ma kota ");
        assert_eq!(for_paste(""), "");
    }

    #[test]
    fn for_paste_drops_control_characters() {
        assert_eq!(for_paste("rm\u{1b}[A\u{3} -r\r\nżółć\t😀\u{9b}"), "rm[A -r\nżółć\t😀 ");
        assert_eq!(for_paste("\u{1b}\u{7f}"), "");
    }

    #[test]
    fn realtime_config_takes_language() {
        let cfg = Config {
            language: Some("pl".into()),
            ..Config::default()
        };
        let r = realtime_config(&cfg);
        assert_eq!(r.language.as_deref(), Some("pl"));
        assert_eq!(r.speaches_url, cfg.speaches_url);
    }

    #[test]
    fn rescue_files_and_dir_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("diktilo-rescue-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // A directory with loose permissions (as after an older version) is to be tightened.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let p = write_rescue(&dir, "nagranie", "wav", b"RIFF").unwrap();
        let mode = |q: &Path| std::fs::metadata(q).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700, "katalog ratunkowy ma być 0700");
        assert_eq!(mode(&p), 0o600, "plik ratunkowy ma być 0600");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// TASK-47: rescue files do NOT go to `~/.local/state/diktilo` (the old Python
    /// service on the Deck), only to `~/.local/state/diktilo-gui`.
    #[test]
    fn default_rescue_dir_is_not_python_state_dir() {
        let d = default_rescue_dir().expect("katalog stanu");
        assert_eq!(Some(d.clone()), crate::paths::state_dir());
        if std::env::var_os(crate::paths::STATE_DIR_ENV).is_none() {
            let base = dirs::state_dir().or_else(dirs::data_local_dir).unwrap();
            assert_eq!(d, base.join("diktilo-gui"));
            assert_ne!(d, base.join("diktilo"));
        }
    }

    #[test]
    fn rescue_files_do_not_overwrite() {
        let dir = std::env::temp_dir().join(format!("diktilo-rescue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = write_rescue(&dir, "tekst", "txt", b"a").unwrap();
        let b = write_rescue(&dir, "tekst", "txt", b"b").unwrap();
        assert_ne!(a, b);
        assert_eq!(std::fs::read(&a).unwrap(), b"a");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
