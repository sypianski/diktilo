//! TASK-47: API events and commands for the GUI on mocks (the `MockHotkey` shortcut, a fake
//! audio tool, a mock speaches WS, fake `wl-copy`/`wtype`).

mod common;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use common::wait_until;
use common::ws::{Script, SpeachesMock};
use diktilo_core::api::{rms, Core, CorePaths, Event, RecordingState, LEVEL_WINDOW_SAMPLES};
use diktilo_core::app::{App, AppDeps, AudioSource, MockNotifier};
use diktilo_core::audio::CaptureCommand;
use diktilo_core::config::Config;
use diktilo_core::enhance::{Enhancer, ManualClock};
use diktilo_core::error::CommandError;
use diktilo_core::history::HistorySource;
use diktilo_core::hotkey::{MockHotkey, MockInjector};
use diktilo_core::paste::{PasteMode, PasteShortcut, Paster};
use diktilo_core::realtime::RealtimeConfig;
use tokio::sync::{broadcast, oneshot};

/// 0.2 s of audio = 4 level windows of 50 ms.
const N: usize = 4_800;
const LIVE: &str = "Zażółć gęślą jaźń — test zdarzeń";
const SECRET: &str = "tajny-klucz-speaches-123";

fn sample(i: usize) -> i16 {
    ((i % 200) as i16 - 100) * 50
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let d = std::env::temp_dir().join(format!("diktilo-api-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("bin")).unwrap();
        for name in ["wl-copy", "wtype"] {
            let p = d.join("bin").join(name);
                        // calls are logged to paste.log: the test of the "plik" (file) target checks that nothing reached the window
            let log = d.join("paste.log");
            std::fs::write(
                &p,
                format!("#!/bin/sh\necho \"$@\" >> '{0}'\ncat >> '{0}'\nexit 0\n", log.display()),
            )
            .unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Dir(d)
    }

    fn audio(&self) -> AudioSource {
        let pcm = self.0.join("pcm.raw");
        let bytes: Vec<u8> = (0..N).flat_map(|i| sample(i).to_le_bytes()).collect();
        std::fs::write(&pcm, bytes).unwrap();
        AudioSource::Command {
            cmd: CaptureCommand {
                program: "sh".into(),
                args: vec![
                    "-c".into(),
                    format!("cat '{}'; exec sleep 30", pcm.display()),
                ],
                rate: 24_000,
                channels: 1,
            },
            chunk_ms: 40,
        }
    }
}

struct Harness {
    inj: MockInjector,
    core: Arc<Core>,
    rx: broadcast::Receiver<Event>,
    dir: Dir,
    notes: MockNotifier,
    clock: ManualClock,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<diktilo_core::error::Result<()>>,
}

fn start(tag: &str, speaches: &str, attach: bool) -> Harness {
    let dir = Dir::new(tag);
    let cfg = Config {
        speaches_url: speaches.into(),
        speaches_api_key: Some(SECRET.into()),
        hotkey: "F9".into(),
        hotkey_debounce_ms: 0,
        language: Some("pl".into()),
        ..Config::default()
    };
    let clock = ManualClock::new();
    let clock_handle = clock.clone();
    let enhancer = Enhancer::with_clock(&cfg, Arc::new(clock.clone())).unwrap();
    let mut realtime = RealtimeConfig::new(cfg.speaches_url.clone(), cfg.model.clone());
    realtime.language = cfg.language.clone();
    realtime.api_key = cfg.speaches_api_key.clone();
    realtime.connect_timeout = Duration::from_secs(5);
    realtime.finish_timeout = Duration::from_secs(5);
    realtime.batch_timeout = Duration::from_secs(5);
    let env: HashMap<String, String> = [("XDG_SESSION_TYPE".to_string(), "wayland".to_string())]
        .into_iter()
        .collect();
    let (hotkey, inj) = MockHotkey::new();
    let notes = MockNotifier::new();
    let deps = AppDeps {
        hotkey: Box::new(hotkey),
        audio: dir.audio(),
        realtime,
        enhancer,
        paster: Paster::new(
            PasteMode::Type,
            PasteShortcut::CtrlV,
            env,
            vec![dir.0.join("bin")],
        ),
        notifier: Arc::new(notes.clone()),
        clock: Arc::new(clock),
        poll_interval: Duration::from_millis(10),
        max_pending: 3,
        rescue_dir: Some(dir.0.join("rescue")),
        shutdown_grace: Duration::from_secs(5),
        reports: None,
        pole: None,
        config: cfg,
    };
    let core = Arc::new(Core::new(CorePaths::in_dir(dir.0.join("cfg"))));
    let rx = core.subscribe();
    let app = App::new(deps);
    let app = if attach {
        core.attach(app)
    } else {
        app.with_events(core.event_sender())
    };
    let (stop, stop_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(app.run(async {
        let _ = stop_rx.await;
    }));
    Harness {
        inj,
        core,
        rx,
        dir,
        notes,
        clock: clock_handle,
        stop: Some(stop),
        task,
    }
}

impl Harness {
        /// Collects events up to (and including) the first one satisfying `until`.
    async fn collect_until(&mut self, until: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut out = Vec::new();
        loop {
            let e = tokio::time::timeout(Duration::from_secs(10), self.rx.recv())
                .await
                .unwrap_or_else(|_| panic!("brak zdarzenia; dotąd: {out:?}"))
                .expect("kanał zdarzeń");
            let stop = until(&e);
            out.push(e);
            if stop {
                return out;
            }
        }
    }

    async fn shutdown(mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .expect("demon nie zakończył się")
            .unwrap()
            .expect("demon zwrócił błąd");
        let _ = std::fs::remove_dir_all(&self.dir.0);
    }
}

fn is_state(e: &Event, s: RecordingState) -> bool {
    matches!(e, Event::State { state } if *state == s)
}

fn pos(events: &[Event], f: impl Fn(&Event) -> bool) -> usize {
    events
        .iter()
        .position(f)
        .unwrap_or_else(|| panic!("brak zdarzenia w {events:?}"))
}

/// Event order of a full recording, RMS level, live text, result; no API key
/// in the serialisation of events.
#[tokio::test]
async fn events_order_rms_live_and_result() {
    let speaches = SpeachesMock::spawn(vec![Script {
        live: Some((N, LIVE.into())),
        final_text: String::new(),
    }])
    .await;
    let mut h = start("order", &speaches.base, false);
    h.inj.press().await;
    let s = speaches.samples.clone();
    wait_until("audio u serwera", || s.load(Ordering::SeqCst) >= N).await;
    let mut events = h
        .collect_until(|e| matches!(e, Event::LiveText { .. }))
        .await;
    h.inj.release().await;
    events.extend(h.collect_until(|e| is_state(e, RecordingState::Done)).await);

        // order: Recording → levels → Processing → Result → Done
    assert!(
        is_state(&events[0], RecordingState::Recording),
        "{events:?}"
    );
    let processing = pos(&events, |e| is_state(e, RecordingState::Processing));
    let result = pos(&events, |e| matches!(e, Event::Result { .. }));
    let done = pos(&events, |e| is_state(e, RecordingState::Done));
    let live = pos(
        &events,
        |e| matches!(e, Event::LiveText { text } if text == LIVE),
    );
    assert!(
        live < result && processing < result && result < done,
        "{events:?}"
    );

        // RMS: exactly N / 1200 measurements, value = RMS of the window of a known signal
    let levels: Vec<f32> = events
        .iter()
        .filter_map(|e| match e {
            Event::Level { rms } => Some(*rms),
            _ => None,
        })
        .collect();
    assert_eq!(levels.len(), N / LEVEL_WINDOW_SAMPLES, "{levels:?}");
    let first_level = pos(&events, |e| matches!(e, Event::Level { .. }));
    assert!(first_level > 0 && first_level < processing);
    for (k, v) in levels.iter().enumerate() {
        let window: Vec<i16> = (k * LEVEL_WINDOW_SAMPLES..(k + 1) * LEVEL_WINDOW_SAMPLES)
            .map(sample)
            .collect();
        assert!((v - rms(&window)).abs() < 1e-4, "okno {k}: {v}");
        assert!(*v > 0.0 && *v <= 1.0);
    }

    match &events[result] {
        Event::Result {
            raw_text,
            text,
            source,
            duration_secs,
            language,
            time,
            ..
        } => {
            assert_eq!(raw_text, LIVE);
            assert_eq!(text, &format!("{LIVE}.")); // without an LLM: the chain changes nothing, only the final full stop is added
            assert_eq!(*source, HistorySource::Realtime);
            assert!((duration_secs - N as f64 / 24_000.0).abs() < 1e-9);
            assert_eq!(language.as_deref(), Some("pl"));
            assert!(time.ends_with('Z') && time.contains('T'), "{time}");
        }
        _ => unreachable!(),
    }

        // no event carries the API key
    let json = serde_json::to_string(&events).unwrap();
    assert!(!json.contains(SECRET), "{json}");
    assert!(json.contains(r#""type":"state""#));
    h.shutdown().await;
}

/// Start/stop/cancel commands from the "window" + saving the result to history.
#[tokio::test]
async fn core_commands_start_stop_cancel_and_history() {
    let speaches = SpeachesMock::spawn(vec![Script {
        live: None,
        final_text: "tekst z okna".into(),
    }])
    .await;
    let mut h = start("cmds", &speaches.base, true);

    assert_eq!(h.core.current_state(), RecordingState::Idle);
    h.core.start_recording().await.unwrap();
    h.collect_until(|e| is_state(e, RecordingState::Recording))
        .await;
        // F4 (TASK-57): the core holds the authoritative state, set at the place where `State` is emitted.
    assert_eq!(h.core.current_state(), RecordingState::Recording);
    let s = speaches.samples.clone();
    wait_until("audio u serwera", || s.load(Ordering::SeqCst) >= N).await;
    h.core.stop_recording().await.unwrap();
    let ev = h.collect_until(|e| is_state(e, RecordingState::Done)).await;
    assert!(ev.iter().any(|e| is_state(e, RecordingState::Processing)));
    assert!(ev
        .iter()
        .any(|e| matches!(e, Event::Result { text, .. } if text == "tekst z okna.")));
    assert_eq!(h.core.current_state(), RecordingState::Done);

    let page = h.core.history_list(0, 10).await.unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].final_text, "tekst z okna.");
    assert_eq!(page.items[0].mode.as_deref(), Some("wklej")); // the default mode
    let mode = std::fs::metadata(&h.core.paths().history)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

        // cancelling: Recording → Idle, no result and no history entry
    h.core.start_recording().await.unwrap();
    h.collect_until(|e| is_state(e, RecordingState::Recording))
        .await;
    h.core.cancel_recording().await.unwrap();
    let ev = h.collect_until(|e| is_state(e, RecordingState::Idle)).await;
    assert!(
        !ev.iter().any(|e| matches!(e, Event::Result { .. })),
        "{ev:?}"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(h.rx.try_recv().is_err(), "po anulowaniu nic więcej");
        // cancelling has its own notification (the abort sound), exactly one
    let cancelled = h
        .notes
        .all()
        .into_iter()
        .filter(|n| matches!(n, diktilo_core::app::Notification::Cancelled))
        .count();
    assert_eq!(cancelled, 1);
    assert_eq!(h.core.history_count().await.unwrap(), 1);

        // the shortcut still works after commands from the window. We release only once the daemon has audio
        // (the first level measurement): under load the fake tool (`sh -c 'cat …'`)
        // may not deliver a single sample before `kill` on an immediate release — then
        // the daemon rightly ends with "nothing recognised" (Done without a result), and history has 1 entry.
    h.inj.press().await;
    h.collect_until(|e| is_state(e, RecordingState::Recording))
        .await;
    h.collect_until(|e| matches!(e, Event::Level { .. })).await;
    h.inj.release().await;
    let ev = h.collect_until(|e| is_state(e, RecordingState::Done)).await;
    assert!(
        ev.iter()
            .any(|e| matches!(e, Event::Result { text, .. } if text == "tekst z okna.")),
        "{ev:?}"
    );
    assert_eq!(h.core.history_count().await.unwrap(), 2);
    h.shutdown().await;
}

/// The "plik" (file) target (bridge for apps): the result is in the `Result` event, and nothing goes to the window
/// or the clipboard; a plain start after it pastes as usual.
#[tokio::test]
async fn start_file_delivers_result_without_pasting() {
    let speaches = SpeachesMock::spawn(vec![
        Script { live: None, final_text: "tekst do pliku".into() },
        Script { live: None, final_text: "tekst do okna".into() },
    ])
    .await;
    let mut h = start("file", &speaches.base, true);
    let log = h.dir.0.join("paste.log");
    let tx = h.core.control_sender().expect("demon podłączony");

    tx.send(diktilo_core::api::ControlCommand::StartFile).unwrap();
    h.collect_until(|e| is_state(e, RecordingState::Recording)).await;
    h.collect_until(|e| matches!(e, Event::Level { .. })).await;
    h.core.stop_recording().await.unwrap();
    let ev = h.collect_until(|e| is_state(e, RecordingState::Done)).await;
    assert!(
        ev.iter()
            .any(|e| matches!(e, Event::Result { text, .. } if text == "tekst do pliku.")),
        "{ev:?}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        std::fs::read_to_string(&log).unwrap_or_default().is_empty(),
        "cel plik nie wkleja: {:?}",
        std::fs::read_to_string(&log)
    );

        // a plain start after the "plik" target pastes
    h.core.start_recording().await.unwrap();
    h.collect_until(|e| is_state(e, RecordingState::Recording)).await;
    h.collect_until(|e| matches!(e, Event::Level { .. })).await;
    h.core.stop_recording().await.unwrap();
    h.collect_until(|e| is_state(e, RecordingState::Done)).await;
    wait_until("wklejenie", || {
        std::fs::read_to_string(&log).is_ok_and(|t| t.contains("tekst do okna"))
    })
    .await;
    h.shutdown().await;
}

/// TASK-99: a recording started by a command (`ctl`, window, feedback) has the same time limit as one started with the
/// shortcut, although the shortcut machine knows nothing about it. It stays one recording: its receiver waits for one
/// result.
#[tokio::test]
async fn recording_started_by_a_command_ends_at_the_limit() {
    use diktilo_core::app::Notification;
    use diktilo_core::hotkey::StopReason;
    let speaches = SpeachesMock::spawn(vec![Script { live: None, final_text: "tekst do limitu".into() }]).await;
    let mut h = start("limit", &speaches.base, true);
    let tx = h.core.control_sender().expect("demon podłączony");
    tx.send(diktilo_core::api::ControlCommand::StartFile).unwrap();
    h.collect_until(|e| is_state(e, RecordingState::Recording)).await;
    h.collect_until(|e| matches!(e, Event::Level { .. })).await;

    h.clock.advance(Duration::from_secs(1700));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.notes.all().len(), 1, "przed limitem nic: {:?}", h.notes.all());
    h.clock.advance(Duration::from_secs(90));
    let notes = h.notes.clone();
    wait_until("ostrzeżenie", || {
        notes.all().iter().any(|n| matches!(n, Notification::LimitApproaching { .. }))
    })
    .await;
    assert_eq!(h.core.current_state(), RecordingState::Recording);
    h.clock.advance(Duration::from_secs(10));
    let ev = h.collect_until(|e| is_state(e, RecordingState::Done)).await;
    assert!(
        ev.iter().any(|e| matches!(e, Event::Result { text, .. } if text == "tekst do limitu.")),
        "{ev:?}"
    );
    let notes = h.notes.all();
    assert_eq!(notes.iter().filter(|n| matches!(n, Notification::LimitApproaching { .. })).count(), 1);
    assert!(notes.contains(&Notification::Processing { reason: StopReason::Timeout }), "{notes:?}");
    assert!(!notes.iter().any(|n| matches!(n, Notification::SegmentSplit { .. })), "{notes:?}");
    h.shutdown().await;
}

/// The shortcut pressed during a recording started by a command ends it (it used to be ignored, and the shortcut
/// machine then cut that recording into segments); the next press starts a new recording.
#[tokio::test]
async fn shortcut_ends_a_recording_started_by_a_command() {
    let speaches = SpeachesMock::spawn(vec![
        Script { live: None, final_text: "z polecenia".into() },
        Script { live: None, final_text: "ze skrótu".into() },
    ])
    .await;
    let mut h = start("cmd-key", &speaches.base, true);
    h.core.start_recording().await.unwrap();
    h.collect_until(|e| is_state(e, RecordingState::Recording)).await;
    h.collect_until(|e| matches!(e, Event::Level { .. })).await;
    h.inj.press().await;
    let ev = h.collect_until(|e| is_state(e, RecordingState::Done)).await;
    assert!(ev.iter().any(|e| matches!(e, Event::Result { text, .. } if text == "z polecenia.")), "{ev:?}");
    h.inj.release().await;
    h.inj.press().await;
    h.collect_until(|e| is_state(e, RecordingState::Recording)).await;
    h.collect_until(|e| matches!(e, Event::Level { .. })).await;
    h.inj.release().await;
    let ev = h.collect_until(|e| is_state(e, RecordingState::Done)).await;
    assert!(ev.iter().any(|e| matches!(e, Event::Result { text, .. } if text == "ze skrótu.")), "{ev:?}");
    h.shutdown().await;
}

/// Without a connected daemon, the recording commands return `NotRunning`.
#[tokio::test]
async fn commands_without_daemon_are_not_running() {
    let dir = std::env::temp_dir().join(format!("diktilo-api-nodaemon-{}", std::process::id()));
    let core = Core::new(CorePaths::in_dir(&dir));
    assert_eq!(core.start_recording().await, Err(CommandError::NotRunning));
    assert_eq!(core.stop_recording().await, Err(CommandError::NotRunning));
    assert_eq!(core.cancel_recording().await, Err(CommandError::NotRunning));
    assert!(!dir.exists(), "komendy nie tworzą plików");
}

/// Failed transcription (server unreachable, batch too) → an error in Polish + the Error state.
#[tokio::test]
async fn transcription_failure_emits_polish_error() {
    let mut h = start("fail", "http://127.0.0.1:1", false);
    h.inj.press().await;
    h.collect_until(|e| is_state(e, RecordingState::Recording))
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await; // the tool delivers PCM
    h.inj.release().await;
    let ev = h
        .collect_until(|e| is_state(e, RecordingState::Error))
        .await;
    let msg = ev
        .iter()
        .find_map(|e| match e {
            Event::Error { message } => Some(message.clone()),
            _ => None,
        })
        .expect("zdarzenie błędu");
    assert!(msg.starts_with("błąd transkrypcji"), "{msg}");
    assert!(!serde_json::to_string(&ev).unwrap().contains(SECRET));
    h.shutdown().await;
}
