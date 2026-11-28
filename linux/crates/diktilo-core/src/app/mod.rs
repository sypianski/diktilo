//! Demon push-to-talk — spięcie modułów w jeden potok (TASK-43).
//!
//! Potok jednego nagrania:
//! `PttAction::Start` → [`Recorder`] + [`RealtimeSession::start`] (łączenie w tle, audio
//! buforowane do czasu połączenia) + `Enhancer::begin()` (prewarm) → chunki audio →
//! `send_audio`; co `poll_interval` `poll_events()` i przy zmianie `live_text()` →
//! `PrewarmSession::update` → `PttAction::Stop(_)` (każdy powód: puszczenie, timeout,
//! zgubione puszczenie — tak samo) → zatrzymanie nagrywania → `finish()` (z automatycznym
//! fallbackiem batch) → `PrewarmSession::finish` → [`Paster::paste`] → powiadomienie.
//!
//! **Kolejkowanie** (decyzja): wciśnięcie skrótu w trakcie przetwarzania poprzedniego nagrania
//! od razu startuje nowe nagrywanie (mowa nie ginie). Transkrypcja i poprawka każdego
//! nagrania biegną równolegle, ale wklejanie jest ściśle sekwencyjne, w kolejności nagrań
//! (FIFO) — teksty nie przeplatają się w oknie. Gdy w kolejce czeka już `max_pending`
//! nagrań, nowe wciśnięcie jest odrzucane z powiadomieniem (nic nie zostało nagrane, więc
//! nic nie ginie).
//!
//! **Odporność**: transkrypt nie ginie — porażka wklejenia zostawia tekst w schowku
//! (powiadomienie to mówi), porażka i schowka, i wklejenia zapisuje tekst do pliku w
//! `rescue_dir`; porażka transkrypcji (realtime i batch) zapisuje nagranie WAV. Błąd
//! narzędzia audio = powiadomienie z podpowiedzią, demon działa dalej. Zamknięcie demona
//! (SIGTERM) czeka na kolejkę najwyżej `shutdown_grace`; co nie zdążyło, ląduje w
//! `rescue_dir` (nagranie WAV albo gotowy tekst) — rejestr `Ctx::inflight`.
//!
//! **Długie wypowiedzi** (TASK-70): skrót steruje maszyną z ciągłym buforem
//! ([`Segments`]) — co `hotkey_max_recording_secs` `PttAction::Split` tnie nagranie na odcinki
//! bez luki (narzędzie audio przechodzi do nowego odcinka, stary idzie do rozpoznania
//! i wklejenia; wpisy historii mają wspólne `utterance`/`part`). Odcinki > 30 s idą do
//! Whispera kawałkami po ciszy, pętle powtórzeń są usuwane, a audio od początku pętli
//! rozpoznawane ponownie ([`crate::longform`]). Ostatnie nagrania zostają jako WAV obok
//! historii ([`RecordingStore`]).

pub mod beep;
pub mod notify;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
use crate::paste::{PasteMode, PasteOutcome, Paster};
use crate::realtime::{self, RealtimeConfig, RealtimeSession, Transcript};
use crate::recordings::RecordingStore;

pub use notify::{
    BeepNotifier, CompositeNotifier, FeedbackMode, MockNotifier, Notification, Notifier,
    NotifySend, Urgency,
};

/// Domyślny limit nagrań czekających na wklejenie.
pub const DEFAULT_MAX_PENDING: usize = 3;
/// Domyślny okres odpytywania zdarzeń realtime (podgląd → prewarm).
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Ile czekamy na dokończenie kolejki przy SIGINT/SIGTERM. 30 s mieści typowy najgorszy
/// przypadek krótkiego nagrania: łączenie (≤10 s) + `finish_timeout` (10 s) + batch/LLM;
/// po upływie niedokończone nagrania i tak trafiają do plików ratunkowych. Jednostka
/// systemd ma `TimeoutStopSec` z zapasem ponad tę wartość (scripts/install-deck.sh).
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(30);
/// Długość podglądu tekstu w powiadomieniu (znaki).
pub const PREVIEW_CHARS: usize = 80;
/// Maksymalny pojedynczy `append` przy dosyłaniu audio zbuforowanego w trakcie łączenia.
const FLUSH_SAMPLES: usize = 4_800;

/// Skąd brać audio.
#[derive(Debug, Clone)]
pub enum AudioSource {
    /// Wykrywanie narzędzia (`DIKTILO_AUDIO_TOOL` → pw-record → parec → arecord).
    Detect {
        device: Option<String>,
        /// Ile ms początku nagrania odrzucić (trzask startu narzędzia nagrywającego).
        lead_trim_ms: u32,
    },
    /// Jawne polecenie (testy: fałszywe narzędzie wypisujące znane PCM).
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

/// Raport z przetworzenia jednego nagrania (logi/testy).
#[derive(Debug, Clone, Default)]
pub struct JobReport {
    pub transcript: Option<Transcript>,
    pub enhance: Option<EnhanceOutcome>,
    /// `Some(Ok)` = coś się udało (schowek i/lub wpisanie), `Some(Err)` = nic.
    pub paste: Option<std::result::Result<PasteOutcome, String>>,
    /// Błąd nagrywania lub transkrypcji.
    pub error: Option<String>,
    /// Plik ratunkowy (WAV albo tekst), jeśli zapisano.
    pub rescued: Option<PathBuf>,
}

/// Wstrzykiwane zależności demona — produkcyjnie [`AppDeps::from_config`], w testach mocki.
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
    /// Katalog na pliki ratunkowe (`None` = nie zapisuj).
    pub rescue_dir: Option<PathBuf>,
    pub shutdown_grace: Duration,
    /// Opcjonalny odbiorca raportów (testy).
    pub reports: Option<mpsc::UnboundedSender<JobReport>>,
}

/// `RealtimeConfig` z configu (URL, model, język); `engine = "local"` dokłada silnik
/// lokalny (TASK-48 — proces `whisper-server` startuje dopiero przy pierwszym nagraniu).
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

/// Domyślny katalog ratunkowy: `$DIKTILO_STATE_DIR` albo `$XDG_STATE_HOME/diktilo-gui`
/// (`~/.local/state/diktilo-gui`). NIE `~/.local/state/diktilo` — ten katalog należy do
/// starej usługi Python na Decku (TASK-47, [`crate::paths`]).
pub fn default_rescue_dir() -> Option<PathBuf> {
    crate::paths::state_dir()
}

impl AppDeps {
    /// Zależności produkcyjne: zegar systemowy, `notify-send`, narzędzia z `PATH`.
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
            hotkey,
            config,
        })
    }
}

/// Demon push-to-talk.
pub struct App {
    deps: AppDeps,
    /// Zdarzenia dla GUI (TASK-47); `None` = bez zdarzeń (CLI).
    events: Option<broadcast::Sender<Event>>,
    /// Komendy z GUI (start/stop/anuluj).
    control: Option<mpsc::UnboundedReceiver<ControlCommand>>,
    /// Magazyn historii + id trybu do wpisów.
    history: Option<(Arc<HistoryStore>, Option<String>)>,
    /// Blokada procesu demona (F9) trzymana przez cały `run`.
    daemon_lock: Option<crate::daemon_lock::DaemonLock>,
    /// Autorytatywny stan nagrywania dla GUI (F4).
    state: Option<watch::Sender<RecordingState>>,
}

/// Wspólny stan dla zadań przetwarzania i wklejania.
struct Ctx {
    realtime: RealtimeConfig,
    paster: Paster,
    paste_mode: PasteMode,
    notifier: Arc<dyn Notifier>,
    rescue_dir: Option<PathBuf>,
    reports: Option<mpsc::UnboundedSender<JobReport>>,
    events: Option<broadcast::Sender<Event>>,
    /// Autorytatywny stan dla GUI (F4): aktualizowany przy każdej emisji `Event::State`.
    state: Option<watch::Sender<RecordingState>>,
    history: Option<(Arc<HistoryStore>, Option<String>)>,
    /// Ostatnie nagrania jako WAV obok historii (TASK-70 AC5); `None` = bez historii / wyłączone.
    recordings: Option<RecordingStore>,
    /// Nagrania zatrzymane, a jeszcze niewklejone.
    pending: AtomicUsize,
    /// Co ocalić, gdyby zamknięcie demona przerwało zadanie (id zadania → stan).
    inflight: Mutex<BTreeMap<u64, Rescuable>>,
    next_job: AtomicU64,
}

/// Najcenniejsza dotąd postać wyniku zadania — do zapisu ratunkowego przy zamknięciu.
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
            let _ = tx.send(e); // brak odbiorców to nie błąd
        }
    }

    fn track(&self, id: u64, what: Rescuable) {
        self.inflight.lock().unwrap().insert(id, what);
    }

    fn untrack(&self, id: u64) {
        self.inflight.lock().unwrap().remove(&id);
    }

    /// Zapisuje do `rescue_dir` wszystko, czego zadania nie zdążyły dostarczyć.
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
    /// Łączenie z realtime w tle; audio czeka w `Recording::pcm`.
    Connecting(JoinHandle<RealtimeSession>),
    Ready(Box<RealtimeSession>),
    /// Zadanie łączenia padło — przy stopie zwykły batch na `pcm`.
    Lost,
}

struct Recording {
    recorder: Option<Recorder>,
    slot: Slot,
    prewarm: PrewarmSession,
    /// Całe nagranie (24 kHz mono) — do dosłania po połączeniu i do ratunkowego WAV.
    pcm: Vec<i16>,
    /// Ile próbek z `pcm` wysłano już do sesji realtime.
    sent: usize,
    last_live: String,
    audio_error: Option<String>,
    level: LevelMeter,
    /// Cel „plik” (most dla aplikacji): wynik tylko w zdarzeniu `Result`, bez wklejania.
    file_only: bool,
    /// Wspólne id odcinków jednej wypowiedzi (TASK-70); `None` = jeszcze nie cięta.
    utterance: Option<String>,
    /// Numer odcinka (od 1).
    part: u32,
    /// Odcinek ucięty przez ciągły bufor — nagrywanie trwa dalej, więc wynik bez powiadomień
    /// o końcu (stan, dźwięk „gotowe”).
    continues: bool,
}

enum RecEvent {
    Chunk(PcmChunk),
    AudioEnded,
    Connected(Option<Box<RealtimeSession>>),
}

/// Następne zdarzenie trwającego nagrania; bez nagrania — nigdy.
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
    /// Dosyła do sesji realtime audio, którego jeszcze nie wysłano.
    async fn flush(&mut self) {
        if let Slot::Ready(s) = &mut self.slot {
            while self.sent < self.pcm.len() {
                let end = (self.sent + FLUSH_SAMPLES).min(self.pcm.len());
                s.send_audio(&self.pcm[self.sent..end]).await;
                self.sent = end;
            }
        }
    }

    /// Odbiera zdarzenia realtime; zmiana podglądu → prewarm. `true` = podgląd się zmienił.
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

    /// Autorytatywny stan nagrywania (F4, TASK-57): ustawiany w tym samym miejscu, w którym
    /// powstaje `Event::State` (por. [`crate::api::Core::current_state`]).
    pub fn with_state(mut self, tx: watch::Sender<RecordingState>) -> Self {
        self.state = Some(tx);
        self
    }

    /// Blokada procesu demona (F9, [`crate::daemon_lock`]) — trzymana do końca [`App::run`].
    /// Produkcyjnie (CLI, okno) brana PRZED wyborem backendu skrótu.
    pub fn with_daemon_lock(mut self, lock: crate::daemon_lock::DaemonLock) -> Self {
        self.daemon_lock = Some(lock);
        self
    }

    /// Zdarzenia dla GUI (TASK-47): stan, tekst na żywo, poziom RMS, wynik, błędy.
    pub fn with_events(mut self, tx: broadcast::Sender<Event>) -> Self {
        self.events = Some(tx);
        self
    }

    /// Komendy z GUI: start/stop/anuluj nagrania (obok skrótu globalnego).
    pub fn with_control(mut self, rx: mpsc::UnboundedReceiver<ControlCommand>) -> Self {
        self.control = Some(rx);
        self
    }

    /// Zapis każdego wyniku do historii (z id trybu `mode`).
    pub fn with_history(mut self, store: Arc<HistoryStore>, mode: Option<String>) -> Self {
        self.history = Some((store, mode));
        self
    }

    /// Główna pętla. Kończy się `Ok` po `shutdown` (dokończywszy kolejkę, max
    /// `shutdown_grace`), `Err` gdy skrót nie wystartuje albo jego backend padnie.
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
            clock,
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
            pending: AtomicUsize::new(0),
            inflight: Mutex::new(BTreeMap::new()),
            next_job: AtomicU64::new(0),
        });
        let (job_tx, job_rx) = mpsc::unbounded_channel::<Job>();
        let worker = tokio::spawn(paste_worker(ctx.clone(), job_rx));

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
                        if recording.is_none() {
                            recording = start_recording(&ctx, &audio, &enhancer, max_pending, false);
                            if recording.is_none() {
                                // maszyna musi wiedzieć, że nic nie nagrywa (toggle: A12)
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
                                start_recording(&ctx, &audio, &enhancer, max_pending, file_only);
                        }
                    }
                    Some(ControlCommand::Stop) => {
                        if let Some(rec) = recording.take() {
                            submit(&ctx, &job_tx, rec, StopReason::User);
                            // maszyna skrótu (toggle) nie może myśleć, że nagrywa
                            let _ = feedback_tx.send(PttFeedback::StartRejected);
                        }
                    }
                    Some(ControlCommand::Cancel) => {
                        if let Some(rec) = recording.take() {
                            cancel(rec);
                            ctx.emit(Event::State { state: RecordingState::Idle });
                            let _ = feedback_tx.send(PttFeedback::StartRejected);
                        }
                    }
                    None => control = None, // nadawca zniknął — dalej tylko skrót
                },
                ev = next_rec_event(recording.as_mut()) => {
                    let Some(rec) = recording.as_mut() else { continue };
                    match ev {
                        RecEvent::Chunk(c) => {
                            rec.pcm.extend_from_slice(&c);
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
                }
            }
        };

        // Nagranie trwające w chwili zamknięcia też przetwarzamy (nie gubimy mowy).
        if let Some(rec) = recording.take() {
            submit(&ctx, &job_tx, rec, StopReason::User);
        }
        drop(job_tx);
        if tokio::time::timeout(shutdown_grace, worker).await.is_err() {
            tracing::warn!("nie zdążono dokończyć kolejki w {shutdown_grace:?}");
            // runtime zaraz zniknie razem z zadaniami — ocal nagrania/teksty
            let saved = ctx.rescue_unfinished();
            tracing::warn!(files = saved.len(), "zapisano niedokończone zadania");
        }
        machine_task.abort();
        if let Some(engine) = &ctx.realtime.local {
            engine.shutdown(); // whisper-server nie przeżywa demona (TASK-48)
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
    })
}

/// Ciągły bufor (TASK-70 AC1): odcinek `rec` idzie do rozpoznania i wklejenia, a nagrywanie
/// trwa w nowym odcinku z TYM SAMYM narzędziem audio — następne chunki trafiają już do nowego
/// odcinka, więc nic nie ginie między odcinkami. Narzędzie już padło → zwykły stop z limitu.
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

/// Anulowanie nagrania z GUI: zatrzymanie narzędzia, porzucenie sesji i prewarmu.
fn cancel(mut rec: Recording) {
    tracing::info!(samples = rec.pcm.len(), "nagranie anulowane");
    if let Some(mut r) = rec.recorder.take() {
        tokio::task::spawn_blocking(move || {
            let _ = r.stop();
        });
    }
    if let Slot::Connecting(h) = &rec.slot {
        h.abort();
    }
}

/// Zadanie w kolejce wklejania: id (rejestr `Ctx::inflight`) + przetwarzanie.
type Job = (u64, JoinHandle<Processed>);

fn submit(ctx: &Arc<Ctx>, jobs: &mpsc::UnboundedSender<Job>, rec: Recording, reason: StopReason) {
    tracing::info!(?reason, samples = rec.pcm.len(), "stop nagrywania");
    ctx.notify(Notification::Processing { reason });
    enqueue(ctx, jobs, rec);
}

/// Nagranie (albo odcinek) do przetworzenia i do kolejki wklejania.
fn enqueue(ctx: &Arc<Ctx>, jobs: &mpsc::UnboundedSender<Job>, rec: Recording) {
    ctx.pending.fetch_add(1, Ordering::SeqCst);
    let id = ctx.next_job.fetch_add(1, Ordering::SeqCst);
    ctx.track(id, Rescuable::Audio(rec.pcm.clone()));
    let handle = tokio::spawn(process(ctx.clone(), id, rec));
    if jobs.send((id, handle)).is_err() {
        // tylko gdy worker już nie żyje (zamykanie) — nie powinno się zdarzyć
        tracing::error!("kolejka wklejania zamknięta — nagranie porzucone");
    }
}

/// Wynik przetworzenia nagrania (przed wklejeniem).
enum Processed {
    Text {
        transcript: Transcript,
        enhanced: EnhanceOutcome,
        audio_error: Option<String>,
        /// Długość nagrania [s].
        duration_secs: f64,
        job: u64,
        /// Bez wklejania (cel „plik”).
        file_only: bool,
        /// Nagranie (do magazynu WAV obok historii, TASK-70 AC5).
        pcm: Vec<i16>,
        /// Wypowiedź z wielu odcinków: (id, numer odcinka).
        utterance: Option<(String, u32)>,
        /// Nagrywanie trwa dalej (odcinek z ciągłego bufora) — bez powiadomień o końcu.
        continues: bool,
    },
    Nothing {
        transcript: Option<Transcript>,
        audio_error: Option<String>,
        continues: bool,
    },
    Failed {
        error: String,
        saved: Option<PathBuf>,
    },
}

/// Zatrzymanie nagrywania + transkrypcja + poprawka (biegnie równolegle z innymi).
async fn process(ctx: Arc<Ctx>, id: u64, mut rec: Recording) -> Processed {
    let file_only = rec.file_only;
    let continues = rec.continues;
    let utterance = rec.utterance.clone().map(|u| (u, rec.part));
    if let Some(mut r) = rec.recorder.take() {
        // `stop` = kill + (ograniczone, ≤ ~2 s) czekanie na wątek czytający; kanał jest
        // nieograniczony, więc wątek nie czeka na nas — resztę chunków drenujemy PO stop
        // aż do `None` (TASK-45/A2: wcześniej pełny kanał zakleszczał stop)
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

    // łączenie wciąż trwa (krótkie nagranie / wolny serwer) — poczekaj (≤ connect_timeout)
    rec.slot = match std::mem::replace(&mut rec.slot, Slot::Lost) {
        Slot::Connecting(h) => h
            .await
            .map(|s| Slot::Ready(Box::new(s)))
            .unwrap_or(Slot::Lost),
        other => other,
    };
    rec.flush().await;
    // odcinek z ciągłego bufora: na żywo pokazuje się już następny odcinek, nie ten
    if rec.poll_live() && !continues {
        ctx.emit(Event::LiveText {
            text: rec.last_live.clone(),
        });
    }

    let pcm = std::mem::take(&mut rec.pcm);
    let duration_secs = pcm.len() as f64 / f64::from(crate::audio::TARGET_RATE);
    // długie odcinki idą do Whispera kawałkami ≤ 30 s cięte po ciszy (TASK-70 AC4)
    let long = duration_secs > crate::longform::CHUNK_MAX.as_secs_f64();
    let silent =
        crate::local_engine::is_silent(&pcm, realtime::SAMPLE_RATE, ctx.realtime.silence_peak);
    // large-v3 na Macu to pierwszy wybór; brak sieci / błąd / pusty tekst → zwykły silnik
    let remote_text = match &ctx.realtime.remote {
        Some(r) if !silent && long => {
            let silence_peak = ctx.realtime.silence_peak;
            crate::longform::transcribe_chunked(&pcm, realtime::SAMPLE_RATE, move |c| {
                remote_piece(r, silence_peak, c)
            })
            .await
            .map_err(|e| tracing::warn!("rozpoznanie zdalne kawałkami nie wyszło: {e}"))
            .ok()
            .map(|c| c.text)
            .filter(|t| !t.trim().is_empty())
        }
        Some(r) if !silent => r.transcribe(&pcm).await.filter(|t| !t.is_empty()),
        _ => None,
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
    // pusty wynik realtime przy słyszalnym nagraniu: powtórz batchem (błąd powtórki nie psuje wyniku)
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
            ctx.untrack(id); // ratujemy sami, tu i teraz
            let saved = rescue(
                &ctx,
                "nagranie",
                "wav",
                &crate::audio::wav_bytes(&pcm, 24_000, 1),
            );
            return Processed::Failed {
                error: e.to_string(),
                saved,
            };
        }
    };
    // znane zmyślone zdanie na cichym nagraniu ("Dziękuję za oglądanie") → traktuj jak pusty wynik
    let transcript = if crate::local_engine::is_hallucination(&transcript.text, &pcm) {
        tracing::warn!(text = %transcript.text, "odrzucono zmyślone zdanie na cichym nagraniu");
        Transcript {
            text: String::new(),
            ..transcript
        }
    } else {
        transcript
    };
    // pętla Whispera (TASK-70 AC3) — po każdej ścieżce: zdalnej, realtime, batch, lokalnej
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
    }
}

/// Kawałek długiego nagrania dla large-v3 (korekto): cisza → pusty tekst bez zapytania,
/// brak odpowiedzi → błąd (wtedy całość idzie zwykłym silnikiem).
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

/// Rozpoznanie jednego kawałka (ponowne rozpoznanie po pętli, `diktilo retranscribe`):
/// large-v3 (korekto), gdy jest; bez niego / przy błędzie batch speaches albo silnik lokalny.
/// Cisza → pusty tekst, znane zmyślone zdanie na cichym kawałku → pusty tekst.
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

/// Batch / silnik lokalny kawałkami (długi odcinek bez sesji realtime, TASK-70 AC4).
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

/// Ponowne rozpoznanie zapisanego nagrania (`diktilo retranscribe <id>`, TASK-70 AC5):
/// kawałkami ≤ 30 s, z usuwaniem pętli.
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

/// Wkleja wyniki ściśle w kolejności nagrań.
async fn paste_worker(ctx: Arc<Ctx>, mut jobs: mpsc::UnboundedReceiver<Job>) {
    while let Some((id, handle)) = jobs.recv().await {
        let processed = handle.await.unwrap_or_else(|e| Processed::Failed {
            error: format!("wewnętrzny błąd przetwarzania: {e}"),
            saved: None,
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
        Processed::Failed { error, saved } => {
            ctx.notify(Notification::TranscriptionFailed {
                error: error.clone(),
                saved: saved.clone(),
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
            // błąd audio był już zgłoszony w chwili awarii; tu tylko wynik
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
        } => {
            // odcinek ucięty w pół zdania (ciągły bufor) nie dostaje kropki — mowa trwa dalej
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
                // cel „plik”: tekst odbiera aplikacja ze zdarzenia Result (stato.json), nic nie
                // trafia do okna z fokusem ani do schowka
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
            match ctx.paster.paste(&for_paste(&text)).await {
                Ok(o) => {
                    let n = match o.pasted_with {
                        Some(tool) => Notification::Pasted {
                            preview,
                            tool: tool.into(),
                            llm_error: match &enhanced.source {
                                EnhanceSource::Failed(e) => Some(e.clone()),
                                _ => None,
                            },
                        },
                        None => Notification::ClipboardOnly {
                            preview,
                            reason: (ctx.paste_mode != PasteMode::ClipboardOnly)
                                .then(|| o.failure_summary()),
                        },
                    };
                    if continues {
                        // odcinek z ciągłego bufora: nagrywanie trwa, bez „gotowe”
                        tracing::info!("odcinek wklejony — nagrywanie trwa dalej");
                    } else {
                        ctx.notify(n);
                    }
                    report.paste = Some(Ok(o));
                }
                Err(e) => {
                    tracing::warn!(text = %text, "nie udało się wkleić ani skopiować: {e}");
                    let saved = rescue(ctx, "tekst", "txt", text.as_bytes());
                    ctx.notify(Notification::PasteFailed {
                        error: e.to_string(),
                        preview,
                        saved: saved.clone(),
                    });
                    report.paste = Some(Err(e.to_string()));
                    report.rescued = saved;
                }
            }
            report
        }
    }
}

/// Wynik do GUI ([`Event::Result`]) i do historii — przed wklejeniem, żeby tekst nie
/// zginął, nawet gdy wklejanie zawiedzie.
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
            // nagranie pod id wpisu — do `diktilo retranscribe <id>` (TASK-70 AC5)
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

/// Zdarzenia GUI odpowiadające powiadomieniu (jedno miejsce mapowania stanu).
fn events_for(n: &Notification) -> Vec<Event> {
    let state = |state| Event::State { state };
    let error = |message: String| Event::Error { message };
    match n {
        Notification::RecordingStarted { .. } => vec![state(RecordingState::Recording)],
        Notification::Processing { .. } => vec![state(RecordingState::Processing)],
        Notification::Pasted { .. }
        | Notification::ClipboardOnly { .. }
        | Notification::NothingRecognized => vec![state(RecordingState::Done)],
        Notification::Rejected { queued } => vec![error(format!(
            "nagranie odrzucone — w kolejce czeka już {queued} nagrań"
        ))],
        Notification::AudioFailed { error: e } => vec![error(format!("błąd nagrywania: {e}"))],
        Notification::TranscriptionFailed { error: e, .. } => vec![
            error(format!("błąd transkrypcji: {e}")),
            state(RecordingState::Error),
        ],
        Notification::PasteFailed { error: e, .. } => vec![
            error(format!("nie udało się wkleić: {e}")),
            state(RecordingState::Error),
        ],
        Notification::HotkeyFailed { error: e } => vec![
            error(format!("skrót nie działa: {e}")),
            state(RecordingState::Error),
        ],
        // nagrywanie trwa — bez zmiany stanu (sygnał tylko dźwiękiem / powiadomieniem)
        Notification::LimitApproaching { .. } | Notification::SegmentSplit { .. } => Vec::new(),
    }
}

/// Tekst do wklejenia: zawsze kończy się spacją, żeby kolejna dyktowana fraza nie sklejała
/// się z poprzednią. Pusty tekst zostaje pusty; spacja nie jest dublowana.
fn for_paste(text: &str) -> String {
    if text.is_empty() || text.ends_with(' ') {
        text.to_owned()
    } else {
        format!("{text} ")
    }
}

/// Skrócony podgląd tekstu do powiadomienia.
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

/// Zapisuje plik ratunkowy w `rescue_dir`; błędy tylko w logu.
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
    // Nagrania i transkrypty to prywatne dane: katalog 0700, pliki 0600 (niezależnie od umask).
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    // Katalog mógł powstać wcześniej z luźnymi uprawnieniami (np. starsza wersja).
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
        // Katalog z luźnymi uprawnieniami (jak po starszej wersji) ma zostać zaostrzony.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let p = write_rescue(&dir, "nagranie", "wav", b"RIFF").unwrap();
        let mode = |q: &Path| std::fs::metadata(q).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700, "katalog ratunkowy ma być 0700");
        assert_eq!(mode(&p), 0o600, "plik ratunkowy ma być 0600");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// TASK-47: pliki ratunkowe NIE trafiają do `~/.local/state/diktilo` (stara usługa
    /// Python na Decku), tylko do `~/.local/state/diktilo-gui`.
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
