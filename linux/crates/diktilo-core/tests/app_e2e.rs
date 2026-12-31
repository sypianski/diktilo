//! TASK-43: tests of the push-to-talk daemon on mocks — shortcut (`MockHotkey`), audio (a fake
//! `sh` tool printing known PCM), speaches (mock WS / HTTP batch), LLM (mock
//! `/v1/chat/completions`), clipboard/pasting (fake scripts), notifications
//! (`MockNotifier`). The `ManualClock` clock + `hotkey_debounce_ms = 0` — the stop takes effect immediately.

mod common;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use common::ws::{spawn_batch_server, Script, SpeachesMock};
use common::{echo, wait_until, LlmMock, Reply};
use diktilo_core::api::CorePaths;
use diktilo_core::app::{App, AppDeps, AudioSource, JobReport, MockNotifier, Notification};
use diktilo_core::audio::CaptureCommand;
use diktilo_core::config::Config;
use diktilo_core::enhance::chain::ensure_terminal_punctuation as fin;
use diktilo_core::enhance::{EnhanceSource, Enhancer, ManualClock};
use diktilo_core::hotkey::{MockHotkey, MockInjector, StopReason};
use diktilo_core::paste::{PasteMode, PasteShortcut, Paster};
use diktilo_core::realtime::{RealtimeConfig, TranscriptSource};
use tokio::sync::{mpsc, oneshot};

/// Samples per recording: 0.2 s = 5 chunks of 40 ms.
const N: usize = 4_800;
const LIVE: &str = "Dzisiaj testujemy demona dyktowania na Steam Decku";

/// Test working directory: fake tools, PCM, rescue files.
struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let d = std::env::temp_dir().join(format!("diktilo-app-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for sub in ["bin", "calls", "rescue"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        Dir(d)
    }

    /// A fake clipboard/paste tool (records argv and stdin, exits with `code`).
    fn tool(&self, name: &str, code: i32) {
        let script = format!(
            "#!/bin/sh\nf=\"{}/$(date +%s%N)-{name}\"\nprintf '%s\\0' \"$@\" > \"$f.argv\"\ncat > \"$f.stdin\"\nexit {code}\n",
            self.0.join("calls").display()
        );
        let p = self.0.join("bin").join(name);
        std::fs::write(&p, script).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Calls of the tool `name` in order: (argv, stdin).
    fn calls(&self, name: &str) -> Vec<(Vec<String>, String)> {
        let mut files: Vec<PathBuf> = std::fs::read_dir(self.0.join("calls"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.extension().is_some_and(|e| e == "argv")
                    && p.file_stem()
                        .unwrap()
                        .to_string_lossy()
                        .ends_with(&format!("-{name}"))
            })
            .collect();
        files.sort();
        files
            .iter()
            .map(|p| {
                let raw = std::fs::read(p).unwrap();
                let mut argv: Vec<String> = raw
                    .split(|b| *b == 0)
                    .map(|s| String::from_utf8(s.to_vec()).unwrap())
                    .collect();
                argv.pop();
                (
                    argv,
                    std::fs::read_to_string(p.with_extension("stdin")).unwrap(),
                )
            })
            .collect()
    }

    /// A fake audio tool: prints N known samples, then `tail` (e.g. `exec sleep 30`).
    fn audio(&self, tail: &str) -> AudioSource {
        let pcm = self.0.join("pcm.raw");
        let bytes: Vec<u8> = (0..N)
            .flat_map(|i| (((i % 200) as i16 - 100) * 50).to_le_bytes())
            .collect();
        std::fs::write(&pcm, bytes).unwrap();
        AudioSource::Command {
            cmd: CaptureCommand {
                program: "sh".into(),
                // `{pcm}` in `tail` = the same PCM file (e.g. a second fragment of speech, TASK-70)
                args: vec![
                    "-c".into(),
                    format!(
                        "cat '{}'; {}",
                        pcm.display(),
                        tail.replace("{pcm}", &pcm.display().to_string())
                    ),
                ],
                rate: 24_000,
                channels: 1,
            },
            chunk_ms: 40,
        }
    }
}

struct Opts {
    speaches: String,
    llm: String,
    prewarm: bool,
    tools: Vec<(&'static str, i32)>,
    audio_tail: &'static str,
    audio: Option<AudioSource>,
    max_pending: usize,
    /// History as in `diktilo run` ([`diktilo_core::api::attach_history`], TASK-65.2).
    history: bool,
    /// `hotkey_max_recording_secs` (segment length, TASK-70); `None` = default.
    max_recording_secs: Option<u64>,
    /// Remote recognition (whisper on the Mac via `korekto`); `None` = without it.
    remote: Option<Arc<diktilo_core::remote::RemoteTranscriber>>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            speaches: String::new(),
            llm: String::new(),
            prewarm: true,
            tools: vec![("wl-copy", 0), ("wtype", 0)],
            audio_tail: "exec sleep 30",
            audio: None,
            max_pending: 3,
            history: false,
            max_recording_secs: None,
            remote: None,
        }
    }
}

struct Harness {
    inj: MockInjector,
    notes: MockNotifier,
    reports: mpsc::UnboundedReceiver<JobReport>,
    enhancer: Enhancer,
    dir: Dir,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<diktilo_core::error::Result<()>>,
    history: Option<CorePaths>,
    /// Daemon clock (the shortcut machine) — `advance` moves the segment deadlines (TASK-70).
    clock: ManualClock,
}

fn start(tag: &str, o: Opts) -> Harness {
    let dir = Dir::new(tag);
    for (t, code) in &o.tools {
        dir.tool(t, *code);
    }
    let cfg = Config {
        speaches_url: o.speaches.clone(),
        llm_endpoint: o.llm.clone(),
        llm_model: "mock-model".into(),
        prewarm_enabled: o.prewarm,
        hotkey: "F9".into(),
        hotkey_debounce_ms: 0,
        language: Some("pl".into()),
        hotkey_max_recording_secs: o.max_recording_secs.unwrap_or(120),
        ..Config::default()
    };
    let clock = ManualClock::new();
    let clock_handle = clock.clone();
    let enhancer = Enhancer::with_clock(&cfg, Arc::new(clock.clone())).unwrap();
    let mut realtime = RealtimeConfig::new(cfg.speaches_url.clone(), cfg.model.clone());
    realtime.language = cfg.language.clone();
    realtime.remote = o.remote.clone();
    realtime.connect_timeout = Duration::from_secs(5);
    realtime.finish_timeout = Duration::from_secs(5);
    realtime.batch_timeout = Duration::from_secs(5);
    let env: HashMap<String, String> = [("XDG_SESSION_TYPE".to_string(), "wayland".to_string())]
        .into_iter()
        .collect();
    let (hotkey, inj) = MockHotkey::new();
    let notes = MockNotifier::new();
    let (rtx, reports) = mpsc::unbounded_channel();
    let deps = AppDeps {
        hotkey: Box::new(hotkey),
        audio: o.audio.unwrap_or_else(|| dir.audio(o.audio_tail)),
        realtime,
        enhancer: enhancer.clone(),
        paster: Paster::new(
            PasteMode::Type,
            PasteShortcut::CtrlV,
            env,
            vec![dir.0.join("bin")],
        ),
        notifier: Arc::new(notes.clone()),
        clock: Arc::new(clock),
        poll_interval: Duration::from_millis(10),
        max_pending: o.max_pending,
        rescue_dir: Some(dir.0.join("rescue")),
        shutdown_grace: Duration::from_secs(5),
        reports: Some(rtx),
        pole: None,
        config: cfg,
    };
    let (stop, stop_rx) = oneshot::channel::<()>();
    let history = o.history.then(|| CorePaths::in_dir(dir.0.join("data")));
    let app = match &history {
        Some(p) => diktilo_core::api::attach_history(App::new(deps), p),
        None => App::new(deps),
    };
    let task = tokio::spawn(app.run(async {
        let _ = stop_rx.await;
    }));
    Harness {
        inj,
        notes,
        reports,
        enhancer,
        dir,
        stop: Some(stop),
        task,
        history,
        clock: clock_handle,
    }
}

impl Harness {
    async fn report(&mut self) -> JobReport {
        tokio::time::timeout(Duration::from_secs(10), self.reports.recv())
            .await
            .expect("brak raportu z demona")
            .unwrap()
    }

    async fn wait_notes(&self, n: usize) -> Vec<Notification> {
        let notes = self.notes.clone();
        wait_until(&format!("{n} powiadomień"), || notes.all().len() >= n).await;
        self.notes.all()
    }

    async fn shutdown(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .expect("demon nie zakończył się po shutdown")
            .unwrap()
            .expect("demon zwrócił błąd");
        let _ = std::fs::remove_dir_all(&self.dir.0);
    }
}

async fn wait_samples(mock: &SpeachesMock, n: usize) {
    let s = mock.samples.clone();
    wait_until("audio u serwera", || s.load(Ordering::SeqCst) >= n).await;
}

fn pasted_text(report: &JobReport) -> String {
    report
        .enhance
        .as_ref()
        .expect("brak wyniku enhance")
        .text
        .clone()
}

/// (a) Full pipeline: press → chunks → realtime preview → speculative LLM request
/// during recording → release → completed → prewarm hit (no second
/// request) → clipboard + typing of the exact text → notifications in order.
#[tokio::test]
async fn e2e_press_stream_prewarm_paste() {
    let speaches = SpeachesMock::spawn(vec![Script {
        live: Some((N, LIVE.into())),
        final_text: String::new(),
    }])
    .await;
    let mut llm = LlmMock::spawn(|_| Reply::Echo).await;
    let mut h = start(
        "e2e",
        Opts {
            speaches: speaches.base.clone(),
            llm: llm.endpoint.clone(),
            ..Opts::default()
        },
    );
    let for_ai = h.enhancer.text_for_ai(LIVE);
    let expected = echo(&for_ai);

    h.inj.press().await;
    wait_samples(&speaches, N).await;
    // speculative request during recording (key still pressed)
    let seen = llm.next_request().await;
    assert_eq!(seen.user, for_ai);
    assert_eq!(seen.path, "/v1/chat/completions");
    h.inj.release().await;

    let r = h.report().await;
    let t = r.transcript.clone().unwrap();
    assert_eq!(t.source, TranscriptSource::Realtime);
    assert_eq!(t.text, LIVE);
    let enh = r.enhance.clone().unwrap();
    assert!(
        matches!(
            enh.source,
            EnhanceSource::CacheHit | EnhanceSource::InFlight
        ),
        "prewarm nie trafił: {:?}",
        enh.source
    );
    assert_eq!(enh.text, expected);
    let p = r.paste.clone().unwrap().unwrap();
    assert_eq!(
        (p.clipboard_tool, p.pasted_with),
        (Some("wl-copy"), Some("wtype"))
    );
    llm.assert_quiet().await; // no second request at stop

    let copy = h.dir.calls("wl-copy");
    assert_eq!(copy.len(), 1);
    assert_eq!(copy[0].1, format!("{} ", fin(&expected)));
    let typed = h.dir.calls("wtype");
    assert_eq!(typed.len(), 1);
    assert_eq!(typed[0].0.last().unwrap(), &format!("{} ", fin(&expected)));

    assert_eq!(
        h.notes.all(),
        vec![
            Notification::RecordingStarted { queued: 0 },
            Notification::Processing {
                reason: StopReason::User
            },
            Notification::Pasted {
                preview: fin(&expected),
                tool: "wtype".into(),
                clipboard: true,
                llm_error: None
            },
        ]
    );
    assert_eq!(speaches.connections.load(Ordering::SeqCst), 1);
    h.shutdown().await;
}

/// (b) Realtime server unavailable (503 on the WS upgrade) → batch fallback → text pasted.
#[tokio::test]
async fn realtime_down_falls_back_to_batch_and_pastes() {
    let (base, batch_req) = spawn_batch_server("tekst z fallbacku batch").await;
    let mut h = start(
        "batch",
        Opts {
            speaches: base,
            ..Opts::default()
        },
    );
    h.inj.press().await;
    let notes = h.wait_notes(1).await;
    assert_eq!(notes[0], Notification::RecordingStarted { queued: 0 });
    // wait until the audio tool hands over the whole PCM (without a server this cannot be seen
    // on the WS side — a moment of real time is enough; 5 chunks take ~ms)
    tokio::time::sleep(Duration::from_millis(200)).await;
    h.inj.release().await;

    let r = h.report().await;
    assert_eq!(
        r.transcript.as_ref().unwrap().source,
        TranscriptSource::Batch
    );
    let expected = h.enhancer.text_for_ai("tekst z fallbacku batch");
    assert_eq!(pasted_text(&r), expected);
    assert_eq!(
        r.enhance.as_ref().unwrap().source,
        EnhanceSource::Passthrough
    );
    assert_eq!(
        h.dir.calls("wtype")[0].0.last().unwrap(),
        &format!("{} ", fin(&expected))
    );
    // batch received the WAV with the recording
    let req = batch_req.await.unwrap();
    assert!(req.windows(4).any(|w| w == b"RIFF"));
    h.shutdown().await;
}

/// TASK-65.2 AC1: a daemon run like `diktilo run` (without the window) writes the result to the history
/// store in the data directory — the same file the window reads (`Core::history_store`).
#[tokio::test]
async fn daemon_without_window_records_result_to_window_history() {
    let (base, _req) = spawn_batch_server("zapisz mnie w historii").await;
    let mut h = start(
        "histwrite",
        Opts {
            speaches: base,
            history: true,
            ..Opts::default()
        },
    );
    h.inj.press().await;
    h.wait_notes(1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    h.inj.release().await;
    let r = h.report().await;
    let pasted = pasted_text(&r);

    // window: a separate Core on the same paths (another store instance = another process)
    let paths = h.history.clone().unwrap();
    let window = diktilo_core::api::Core::new(paths.clone());
    let page = window.history_store().list(0, 10).unwrap();
    assert_eq!(page.total, 1, "wynik usługi nie trafił do historii");
    let rec = &page.items[0];
    assert_eq!(rec.raw_text, "zapisz mnie w historii");
    assert_eq!(rec.final_text, fin(&pasted)); // text as pasted (with the final period)
    assert_eq!(rec.source, diktilo_core::history::HistorySource::Batch);
    assert_eq!(
        rec.mode,
        window.default_mode_id(),
        "tryb domyślny jak w oknie"
    );
    assert_eq!(paths.history.file_name().unwrap(), "historia.jsonl");
    h.shutdown().await;
}

/// (c1) No typing tool → text in the clipboard, the notification says so.
#[tokio::test]
async fn paste_tool_missing_leaves_text_in_clipboard() {
    let speaches = SpeachesMock::spawn(vec![Script {
        live: None,
        final_text: "tekst tylko do schowka".into(),
    }])
    .await;
    let mut h = start(
        "clip",
        Opts {
            speaches: speaches.base.clone(),
            tools: vec![("wl-copy", 0)],
            ..Opts::default()
        },
    );
    h.inj.press().await;
    wait_samples(&speaches, N).await;
    h.inj.release().await;
    let r = h.report().await;
    let expected = h.enhancer.text_for_ai("tekst tylko do schowka");
    let p = r.paste.clone().unwrap().unwrap();
    assert!(p.clipboard_only());
    assert_eq!(h.dir.calls("wl-copy")[0].1, format!("{} ", fin(&expected)));
    match h.notes.all().last().unwrap() {
        Notification::ClipboardOnly {
            preview,
            reason: Some(reason),
            partial: false,
        } => {
            assert_eq!(preview, &fin(&expected));
            assert!(reason.contains("wklejenie"), "{reason}");
        }
        n => panic!("oczekiwano ClipboardOnly, jest {n:?}"),
    }
    h.shutdown().await;
}

/// (c2) Neither clipboard nor typing → text saved to a rescue file + notification.
#[tokio::test]
async fn no_paste_tools_rescues_text_to_file() {
    let speaches = SpeachesMock::spawn(vec![Script {
        live: None,
        final_text: "tekst do ocalenia".into(),
    }])
    .await;
    let mut h = start(
        "rescue",
        Opts {
            speaches: speaches.base.clone(),
            tools: vec![],
            ..Opts::default()
        },
    );
    h.inj.press().await;
    wait_samples(&speaches, N).await;
    h.inj.release().await;
    let r = h.report().await;
    assert!(r.paste.as_ref().unwrap().is_err());
    let saved = r.rescued.clone().expect("brak pliku ratunkowego");
    let expected = h.enhancer.text_for_ai("tekst do ocalenia");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), fin(&expected));
    assert!(matches!(
        h.notes.all().last().unwrap(),
        Notification::PasteFailed { saved: Some(p), .. } if p == &saved
    ));
    h.shutdown().await;
}

/// Everything the daemon logs in this test binary (tests run in parallel, so look for unique text only).
#[derive(Clone, Default)]
struct LogBuf(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The dictated text never reaches the journal, also when typing, the clipboard and the LLM fail (TASK-98).
#[tokio::test]
async fn dictated_text_is_not_logged_when_everything_fails() {
    let log = LogBuf::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::DEBUG)
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .init();
    let speaches = SpeachesMock::spawn(vec![Script {
        live: Some((N / 2, "poufnehaslo na żywo i jeszcze trochę słów".into())),
        final_text: "poufnehaslo do ocalenia".into(),
    }])
    .await;
    let llm = LlmMock::spawn(|_| Reply::NoContent).await;
    let mut h = start(
        "log-privacy",
        Opts {
            speaches: speaches.base.clone(),
            llm: llm.endpoint.clone(),
            tools: vec![],
            ..Opts::default()
        },
    );
    h.inj.press().await;
    wait_samples(&speaches, N).await;
    h.inj.release().await;
    let r = h.report().await;
    assert!(r.paste.as_ref().unwrap().is_err());
    assert!(matches!(r.enhance.as_ref().unwrap().source, EnhanceSource::Failed(_)));
    // the real notifier logs too; `true` stands in for notify-send
    let failed = h.notes.all().last().unwrap().clone();
    assert!(matches!(&failed, Notification::PasteFailed { preview, .. } if preview.contains("poufnehaslo")));
    diktilo_core::app::Notifier::notify(&diktilo_core::app::NotifySend::with_program("true"), &failed);
    h.shutdown().await;
    let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(text.contains("nie udało się wkleić ani skopiować"), "log działa: {text}");
    assert!(text.contains("enhancement nieudany") && text.contains("powiadomienie"), "{text}");
    let leak: Vec<&str> = text.lines().filter(|l| l.contains("poufnehaslo")).collect();
    assert!(leak.is_empty(), "{leak:#?}");
}

/// (d) A press during processing: a new recording starts right away, pasting
/// in recording order.
#[tokio::test]
async fn press_during_processing_is_queued_and_pasted_in_order() {
    let speaches = SpeachesMock::spawn(vec![
        Script {
            live: None,
            final_text: "pierwsze nagranie w kolejce".into(),
        },
        Script {
            live: None,
            final_text: "drugie nagranie w kolejce".into(),
        },
    ])
    .await;
    let mut llm = LlmMock::spawn(|_| Reply::Hold).await;
    let mut h = start(
        "queue",
        Opts {
            speaches: speaches.base.clone(),
            llm: llm.endpoint.clone(),
            prewarm: false,
            ..Opts::default()
        },
    );
    let t1 = h.enhancer.text_for_ai("pierwsze nagranie w kolejce");
    let t2 = h.enhancer.text_for_ai("drugie nagranie w kolejce");

    h.inj.press().await;
    wait_samples(&speaches, N).await;
    h.inj.release().await;
    assert_eq!(llm.next_request().await.user, t1); // held — processing continues

    h.inj.press().await;
    wait_samples(&speaches, 2 * N).await;
    h.inj.release().await;
    assert_eq!(llm.next_request().await.user, t2);
    assert!(h.dir.calls("wtype").is_empty());

    llm.release();
    llm.release();
    let r1 = h.report().await;
    let r2 = h.report().await;
    assert_eq!(pasted_text(&r1), echo(&t1));
    assert_eq!(pasted_text(&r2), echo(&t2));
    let typed: Vec<String> = h
        .dir
        .calls("wtype")
        .into_iter()
        .map(|(a, _)| a.last().unwrap().clone())
        .collect();
    assert_eq!(
        typed,
        vec![
            format!("{} ", fin(&echo(&t1))),
            format!("{} ", fin(&echo(&t2)))
        ]
    );

    let notes = h.notes.all();
    assert_eq!(notes.len(), 6, "{notes:?}");
    assert_eq!(notes[0], Notification::RecordingStarted { queued: 0 });
    assert!(matches!(notes[1], Notification::Processing { .. }));
    assert_eq!(notes[2], Notification::RecordingStarted { queued: 1 });
    assert!(matches!(notes[3], Notification::Processing { .. }));
    assert!(
        matches!(&notes[4], Notification::Pasted { preview, .. } if preview == &fin(&echo(&t1)))
    );
    assert!(
        matches!(&notes[5], Notification::Pasted { preview, .. } if preview == &fin(&echo(&t2)))
    );
    h.shutdown().await;
}

/// (d2) Full queue (`max_pending = 1`) → the new press is rejected with a notification;
/// after the queue drains, recording works again.
#[tokio::test]
async fn press_with_full_queue_is_rejected() {
    let speaches = SpeachesMock::spawn(vec![Script {
        live: None,
        final_text: "jedyne nagranie".into(),
    }])
    .await;
    let mut llm = LlmMock::spawn(|_| Reply::Hold).await;
    let mut h = start(
        "reject",
        Opts {
            speaches: speaches.base.clone(),
            llm: llm.endpoint.clone(),
            prewarm: false,
            max_pending: 1,
            ..Opts::default()
        },
    );
    h.inj.press().await;
    wait_samples(&speaches, N).await;
    h.inj.release().await;
    llm.next_request().await;

    h.inj.press().await;
    let notes = h.wait_notes(3).await;
    assert_eq!(notes[2], Notification::Rejected { queued: 1 });
    h.inj.release().await; // stop of the rejected recording — ignored

    llm.release();
    h.report().await;
    h.inj.press().await;
    let notes = h.wait_notes(5).await;
    assert!(matches!(notes[3], Notification::Pasted { .. }), "{notes:?}");
    assert_eq!(notes[4], Notification::RecordingStarted { queued: 0 });
    assert_eq!(speaches.connections.load(Ordering::SeqCst), 2);
    h.inj.release().await;
    llm.release();
    h.report().await;
    h.shutdown().await;
}

/// (e) No audio tool → a notification with a hint, the daemon keeps running.
#[tokio::test]
async fn missing_audio_tool_notifies_and_daemon_survives() {
    let speaches = SpeachesMock::spawn(vec![Script::default()]).await;
    let h = start(
        "noaudio",
        Opts {
            speaches: speaches.base.clone(),
            audio: Some(AudioSource::Command {
                cmd: CaptureCommand {
                    program: Path::new("/nonexistent/diktilo-audio-tool").into(),
                    args: vec![],
                    rate: 24_000,
                    channels: 1,
                },
                chunk_ms: 40,
            }),
            ..Opts::default()
        },
    );
    for _ in 0..2 {
        h.inj.press().await;
        h.inj.release().await;
    }
    let notes = h.wait_notes(2).await;
    for n in &notes {
        match n {
            Notification::AudioFailed { error } => {
                assert!(error.contains("diktilo-audio-tool"), "{error}");
                assert!(n.body().contains("record-test"));
            }
            n => panic!("oczekiwano AudioFailed, jest {n:?}"),
        }
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.notes.all().len(), 2, "bez dodatkowych powiadomień");
    assert!(!h.task.is_finished(), "demon nie może się zakończyć");
    assert_eq!(speaches.connections.load(Ordering::SeqCst), 0);
    h.shutdown().await;
}

/// (e2) The audio tool dies during recording → a notification right away, and what
/// was recorded is still transcribed and pasted.
#[tokio::test]
async fn audio_tool_crash_mid_recording_still_pastes_recorded_part() {
    let speaches = SpeachesMock::spawn(vec![Script {
        live: None,
        final_text: "zdanie przed awarią".into(),
    }])
    .await;
    let mut h = start(
        "crash",
        Opts {
            speaches: speaches.base.clone(),
            audio_tail: "echo 'urządzenie zniknęło' >&2; exit 3",
            ..Opts::default()
        },
    );
    h.inj.press().await;
    let notes = h.wait_notes(2).await;
    assert!(
        matches!(&notes[1], Notification::AudioFailed { error } if error.contains("urządzenie zniknęło")),
        "{notes:?}"
    );
    wait_samples(&speaches, N).await;
    h.inj.release().await;
    let r = h.report().await;
    assert_eq!(
        pasted_text(&r),
        h.enhancer.text_for_ai("zdanie przed awarią")
    );
    assert!(r.error.is_some());
    h.shutdown().await;
}

/// SIGINT/SIGTERM during recording: the recording is finished and pasted before exit.
#[tokio::test]
async fn shutdown_while_recording_finishes_the_recording() {
    let speaches = SpeachesMock::spawn(vec![Script {
        live: None,
        final_text: "ostatnie słowa".into(),
    }])
    .await;
    let mut h = start(
        "shutdown",
        Opts {
            speaches: speaches.base.clone(),
            ..Opts::default()
        },
    );
    h.inj.press().await;
    wait_samples(&speaches, N).await;
    let mut reports = std::mem::replace(&mut h.reports, mpsc::unbounded_channel().1);
    let expected = h.enhancer.text_for_ai("ostatnie słowa");
    let notes = h.notes.clone();
    h.shutdown().await; // waits for run() to finish
    let r = reports
        .try_recv()
        .expect("nagranie nie zostało przetworzone");
    assert_eq!(pasted_text(&r), expected);
    assert!(matches!(
        notes.all().last().unwrap(),
        Notification::Pasted { .. }
    ));
}

// ---------------------------------------------------------------- TASK-70

/// A batch mock answering EVERY POST request (the ordinary `spawn_batch_server` answers once).
async fn spawn_batch_server_many(reply: &'static str) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    use tokio::io::AsyncWriteExt;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let p = posts.clone();
    tokio::spawn(async move {
        loop {
            let (mut tcp, _) = l.accept().await.unwrap();
            let buf = common::ws::read_request(&mut tcp).await;
            if buf.starts_with(b"GET ") {
                let _ = tcp
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }
            p.fetch_add(1, Ordering::SeqCst);
            let body = serde_json::json!({ "text": reply }).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = tcp.write_all(resp.as_bytes()).await;
        }
    });
    (base, posts)
}

/// TASK-101: a segment that could not be typed is reported although recording continues, and its text goes to a file,
/// because the next segment replaces it in the clipboard.
#[tokio::test]
async fn segment_that_was_not_typed_is_reported_and_saved() {
    let (base, _posts) = spawn_batch_server_many("odcinek długiej wypowiedzi").await;
    let mut h = start(
        "segment-fail",
        Opts {
            speaches: base,
            tools: vec![("wl-copy", 0), ("wtype", 1)],
            max_recording_secs: Some(1),
            audio_tail: "sleep 1; cat '{pcm}'; exec sleep 30",
            ..Opts::default()
        },
    );
    h.inj.press().await;
    h.wait_notes(1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    h.clock.advance(Duration::from_secs(1));
    let first = h.report().await;
    let saved = first.rescued.clone().expect("odcinek w pliku ratunkowym");
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "odcinek długiej wypowiedzi");
    let notes = h.notes.all();
    let failed = notes.iter().find(|n| matches!(n, Notification::SegmentFailed { .. })).expect("powiadomienie");
    assert!(matches!(failed, Notification::SegmentFailed { saved: Some(p), .. } if *p == saved));
    assert!(!failed.body().contains("wypowiedzi"), "bez treści dyktanda: {}", failed.body());
    tokio::time::sleep(Duration::from_millis(1500)).await;
    h.inj.release().await;
    let last = h.report().await;
    assert!(last.rescued.is_none(), "ostatni odcinek zostaje w schowku");
    assert!(matches!(h.notes.all().last().unwrap(), Notification::ClipboardOnly { partial: false, .. }));
    h.shutdown().await;
}

/// TASK-70 AC1/AC5/AC6: a synthetic recording longer than the segment limit (1 s on the daemon
/// clock) — the limit does NOT end dictation: the first segment is recognized and pasted,
/// recording continues with no gap (the second fragment of speech lands in the second segment, the sample total
/// matches), a release ends the whole. History has two entries with the same `utterance`, and each
/// has its own `0600` WAV in `nagrania/` next to `historia.jsonl`.
#[tokio::test]
async fn long_dictation_is_split_into_segments_without_loss() {
    let (base, posts) = spawn_batch_server_many("odcinek długiej wypowiedzi").await;
    let mut h = start(
        "segments",
        Opts {
            speaches: base,
            history: true,
            max_recording_secs: Some(1),
            // the second fragment of speech only after the cut into segments
            audio_tail: "sleep 1; cat '{pcm}'; exec sleep 30",
            ..Opts::default()
        },
    );
    h.inj.press().await;
    let notes = h.wait_notes(1).await;
    assert_eq!(notes[0], Notification::RecordingStarted { queued: 0 });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // the segment limit elapses during speech
    h.clock.advance(Duration::from_secs(1));
    let notes = h.wait_notes(2).await;
    assert_eq!(notes[1], Notification::SegmentSplit { part: 2 });
    let first = h.report().await;
    assert_eq!(
        first.transcript.as_ref().unwrap().text,
        "odcinek długiej wypowiedzi"
    );
    // recording continues: the second fragment (after `sleep 1`) falls into the second segment
    tokio::time::sleep(Duration::from_millis(1500)).await;
    h.inj.release().await;
    let second = h.report().await;
    assert!(second.transcript.is_some(), "{second:?}");
    assert_eq!(posts.load(Ordering::SeqCst), 2, "każdy odcinek rozpoznany osobno");
    assert_eq!(h.dir.calls("wtype").len(), 2, "oba odcinki wklejone");

    let notes = h.notes.all();
    assert!(
        !notes.iter().any(|n| matches!(n, Notification::Processing { reason: StopReason::Timeout })),
        "limit odcinka to nie stop: {notes:?}"
    );
    assert_eq!(
        notes.iter().filter(|n| matches!(n, Notification::Pasted { .. })).count(),
        1,
        "„gotowe” dopiero po ostatnim odcinku: {notes:?}"
    );
    assert!(notes.contains(&Notification::Processing { reason: StopReason::User }));

    let paths = h.history.clone().unwrap();
    let page = diktilo_core::history::HistoryStore::new(paths.history.clone())
        .list(0, 10)
        .unwrap();
    assert_eq!(page.total, 2);
    let (p2, p1) = (&page.items[0], &page.items[1]);
    assert!(p1.utterance.is_some());
    assert_eq!(p1.utterance, p2.utterance, "jedna wypowiedź");
    assert_eq!((p1.part, p2.part), (Some(1), Some(2)));
    // no gap: both fragments of N samples, nothing was lost between segments
    let total: f64 = page.items.iter().map(|r| r.duration_secs).sum();
    assert!((total - 2.0 * N as f64 / 24_000.0).abs() < 1e-9, "{total}");
    for r in &page.items {
        let wav = paths.history.parent().unwrap().join("nagrania").join(format!("{}.wav", r.id));
        let meta = std::fs::metadata(&wav).unwrap_or_else(|e| panic!("{wav:?}: {e}"));
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let (_, _, pcm) = diktilo_core::audio::parse_wav(&std::fs::read(&wav).unwrap()).unwrap();
        assert_eq!(pcm.len(), N);
    }
    h.shutdown().await;
}

// ---------------------------------------------------------------- pipelining

/// `korekto` mock: to each `POST /transkrypcja` it replies with the next text from `replies`
/// (`{"tekst": …}`), counts requests and records the WAV length (body bytes) of each.
async fn spawn_remote_mock(
    replies: Vec<&'static str>,
) -> (String, Arc<std::sync::atomic::AtomicUsize>, Arc<std::sync::Mutex<Vec<usize>>>) {
    use tokio::io::AsyncWriteExt;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sizes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (p, sz) = (posts.clone(), sizes.clone());
    tokio::spawn(async move {
        loop {
            let (mut tcp, _) = l.accept().await.unwrap();
            let (p, sz) = (p.clone(), sz.clone());
            let replies = replies.clone();
            tokio::spawn(async move {
                let buf = common::ws::read_request(&mut tcp).await;
                let n = p.fetch_add(1, Ordering::SeqCst);
                let body_len = buf
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map_or(0, |i| buf.len() - i - 4);
                sz.lock().unwrap().push(body_len);
                let tekst = replies.get(n).copied().unwrap_or("nadmiarowe żądanie");
                let body = serde_json::json!({ "tekst": tekst }).to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tcp.write_all(resp.as_bytes()).await;
            });
        }
    });
    (base, posts, sizes)
}

/// Pipelining: a recording longer than 30 s — the first full chunk goes to whisper on the Mac
/// WHILE STILL SPEAKING (before the shortcut is released), after release only the tail remains,
/// and the pasted text is both chunks joined in recording order.
#[tokio::test]
async fn long_dictation_sends_first_chunk_before_release() {
    let (base, posts, sizes) = spawn_remote_mock(vec![
        "pierwszy kawałek wypowiedzi",
        "drugi kawałek wypowiedzi",
    ])
    .await;
    // 35 s of non-silent sound (a sawtooth), supplied at once; then the tool "stays silent"
    let secs = 35usize;
    let pcm_path = std::env::temp_dir().join(format!("diktilo-pipe-{}.raw", std::process::id()));
    let bytes: Vec<u8> = (0..secs * 24_000)
        .flat_map(|i| (((i % 200) as i16 - 100) * 50).to_le_bytes())
        .collect();
    std::fs::write(&pcm_path, bytes).unwrap();
    let audio = AudioSource::Command {
        cmd: CaptureCommand {
            program: "sh".into(),
            args: vec![
                "-c".into(),
                format!("cat '{}'; exec sleep 30", pcm_path.display()),
            ],
            rate: 24_000,
            channels: 1,
        },
        chunk_ms: 40,
    };
    let remote = Arc::new(diktilo_core::remote::RemoteTranscriber::new(&base, "TOK"));
    let mut h = start(
        "pipeline",
        Opts {
            audio: Some(audio),
            remote: Some(remote),
            ..Opts::default()
        },
    );
    h.inj.press().await;
    // the first chunk goes to the server while the shortcut is still pressed
    let p = posts.clone();
    wait_until("kawałek rozpoznany w trakcie mówienia", || {
        p.load(Ordering::SeqCst) >= 1
    })
    .await;
    assert_eq!(posts.load(Ordering::SeqCst), 1, "przed puszczeniem tylko pierwszy kawałek");
    h.inj.release().await;
    let report = h.report().await;
    assert_eq!(
        report.transcript.as_ref().unwrap().source,
        TranscriptSource::Remote
    );
    assert_eq!(posts.load(Ordering::SeqCst), 2, "pierwszy kawałek + ogon, nic więcej");
    let text = pasted_text(&report);
    assert!(
        text.starts_with("pierwszy kawałek wypowiedzi drugi kawałek wypowiedzi"),
        "{text}"
    );
    // the early chunk ≈ 30 s (24 kHz 16-bit WAV + header), the tail ≈ 6 s
    let sizes = sizes.lock().unwrap().clone();
    assert!(sizes[0] > 28 * 48_000 && sizes[0] <= 30 * 48_000 + 64, "{sizes:?}");
    assert!(sizes[1] < 8 * 48_000, "{sizes:?}");
    let _ = std::fs::remove_file(&pcm_path);
    h.shutdown().await;
}
