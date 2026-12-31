//! TASK-55: window events without a window — `Event` → (name, payload) mapping consistent with
//! `bridge.js`/the screens, state tracking, synthetic `idle`, no keys in events,
//! a daemon in the window's background without a global shortcut.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use diktilo_core::api::{Core, CorePaths, Event, RecordingState};
use diktilo_core::config::Config;
use diktilo_core::history::HistorySource;
use diktilo_tauri_glue::events::{hold_for, pump, recorder_visible, DONE_HOLD, ERROR_HOLD};
use diktilo_tauri_glue::{map_event, GuiCore, GuiEvent, EVENT_NAMES};
use serde_json::json;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-glue-ev-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn result_event() -> Event {
    Event::Result {
        job: 7,
        raw_text: "zazolc gesla jazn".into(),
        text: "Zażółć gęślą jaźń.".into(),
        source: HistorySource::Batch,
        duration_secs: 4.25,
        language: Some("pl".into()),
        time: "2026-10-07T10:00:00Z".into(),
    }
}

#[test]
fn maps_every_event_to_bridge_name_and_payload() {
    let e = map_event(
        &Event::State {
            state: RecordingState::Processing,
        },
        None,
    );
    assert_eq!(
        (e.name, e.payload.clone()),
        ("state", json!({ "state": "processing" }))
    );
    assert_eq!(e.state(), Some(RecordingState::Processing));

    let e = map_event(&Event::LiveText { text: "ż".into() }, None);
    assert_eq!((e.name, e.payload), ("live_text", json!({ "text": "ż" })));

    let e = map_event(&Event::Level { rms: 0.5 }, None);
    assert_eq!((e.name, e.payload), ("level", json!({ "rms": 0.5 })));

    let e = map_event(
        &Event::Error {
            message: "błąd".into(),
        },
        None,
    );
    assert_eq!((e.name, e.payload), ("error", json!({ "message": "błąd" })));
    assert_eq!(
        map_event(
            &Event::Error {
                message: "x".into()
            },
            None
        )
        .state(),
        None
    );

    // result: fields read by views.js (p.final) and recorder.js (final, duration_s)
    let e = map_event(&result_event(), Some("wklej"));
    assert_eq!(e.name, "result");
    assert_eq!(
        e.payload,
        json!({
            "raw": "zazolc gesla jazn",
            "final": "Zażółć gęślą jaźń.",
            "source": "batch",
            "duration_s": 4.25,
            "mode": "wklej",
            "language": "pl",
            "job": 7,
            "time": "2026-10-07T10:00:00Z",
        })
    );
    assert_eq!(
        map_event(&result_event(), None).payload["mode"],
        json!(null)
    );
}

#[test]
fn event_names_cover_all_variants_and_no_type_tag() {
    let all = [
        Event::State {
            state: RecordingState::Idle,
        },
        Event::LiveText {
            text: String::new(),
        },
        Event::Level { rms: 0.0 },
        result_event(),
        Event::Error {
            message: String::new(),
        },
    ];
    let names: Vec<_> = all.iter().map(|e| map_event(e, None).name).collect();
    // `service` does not come from a core `Event` — it is emitted by the service state loop (TASK-65.1)
    assert_eq!(names, &EVENT_NAMES[..EVENT_NAMES.len() - 1]);
    assert_eq!(EVENT_NAMES.last(), Some(&"service"));
    for e in &all {
        // the bridge gets just the payload — without the serde `type` tag
        assert!(map_event(e, None).payload.get("type").is_none());
    }
}

#[test]
fn recorder_visibility_and_hold() {
    assert!(!recorder_visible(RecordingState::Idle));
    for s in [
        RecordingState::Recording,
        RecordingState::Processing,
        RecordingState::Done,
        RecordingState::Error,
    ] {
        assert!(recorder_visible(s));
    }
    assert_eq!(hold_for(RecordingState::Done), Some(DONE_HOLD));
    assert_eq!(hold_for(RecordingState::Error), Some(ERROR_HOLD));
    assert_eq!(hold_for(RecordingState::Recording), None);
}

type Sink = Arc<Mutex<Vec<GuiEvent>>>;

fn spawn_pump(core: Arc<Core>) -> (Arc<GuiCore>, Sink, tokio::task::JoinHandle<()>) {
    let gui = Arc::new(GuiCore::new(core.clone()));
    let seen: Sink = Arc::default();
    let s = seen.clone();
    let h = tokio::spawn(pump(gui.clone(), core.subscribe(), move |e| {
        s.lock().unwrap().push(e)
    }));
    (gui, seen, h)
}

fn names(seen: &Sink) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|e| match e.state() {
            Some(s) => format!(
                "state:{}",
                serde_json::to_value(s).unwrap().as_str().unwrap()
            ),
            None => e.name.to_string(),
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn pump_tracks_state_and_sends_synthetic_idle_after_done() {
    let dir = tmp("pump");
    let core = Arc::new(Core::new(CorePaths::in_dir(&dir)));
    let tx = core.event_sender();
    let (gui, seen, h) = spawn_pump(core.clone());
    tokio::task::yield_now().await;

    tx.send(Event::State {
        state: RecordingState::Recording,
    })
    .unwrap();
    tx.send(Event::Level { rms: 0.3 }).unwrap();
    tx.send(Event::LiveText { text: "ala".into() }).unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(gui.state(), RecordingState::Recording);

    tx.send(Event::State {
        state: RecordingState::Processing,
    })
    .unwrap();
    tx.send(result_event()).unwrap();
    tx.send(Event::State {
        state: RecordingState::Done,
    })
    .unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(gui.state(), RecordingState::Done);
    // the result has the default mode id (no modes file = built-in "wklej" (paste))
    let result = seen
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.name == "result")
        .cloned()
        .unwrap();
    assert!(result.payload["mode"].is_string());

    tokio::time::sleep(DONE_HOLD + Duration::from_millis(50)).await;
    assert_eq!(gui.state(), RecordingState::Idle);
    assert_eq!(
        names(&seen),
        [
            "state:recording",
            "level",
            "live_text",
            "state:processing",
            "result",
            "state:done",
            "state:idle"
        ]
    );
    h.abort();
}

#[tokio::test(start_paused = true)]
async fn pump_new_recording_cancels_pending_idle_and_error_holds_longer() {
    let dir = tmp("pump2");
    let core = Arc::new(Core::new(CorePaths::in_dir(&dir)));
    let tx = core.event_sender();
    let (gui, seen, h) = spawn_pump(core.clone());
    tokio::task::yield_now().await;

    tx.send(Event::State {
        state: RecordingState::Done,
    })
    .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    // a new recording before DONE_HOLD elapses — no synthetic idle in between
    tx.send(Event::State {
        state: RecordingState::Recording,
    })
    .unwrap();
    tokio::time::sleep(DONE_HOLD * 2).await;
    assert_eq!(gui.state(), RecordingState::Recording);

    tx.send(Event::Error {
        message: "błąd transkrypcji".into(),
    })
    .unwrap();
    tx.send(Event::State {
        state: RecordingState::Error,
    })
    .unwrap();
    tokio::time::sleep(DONE_HOLD + Duration::from_millis(100)).await;
    assert_eq!(
        gui.state(),
        RecordingState::Error,
        "błąd trzymany dłużej niż wynik"
    );
    tokio::time::sleep(ERROR_HOLD).await;
    assert_eq!(gui.state(), RecordingState::Idle);
    assert_eq!(
        names(&seen),
        [
            "state:done",
            "state:recording",
            "error",
            "state:error",
            "state:idle"
        ]
    );
    h.abort();
}

#[tokio::test]
async fn events_never_carry_api_keys() {
    let dir = tmp("keys");
    Config {
        llm_api_key: Some("sk-or-tajny".into()),
        ..Config::default()
    }
    .save_to(&dir.join("config.toml"))
    .unwrap();
    let all = [
        Event::State {
            state: RecordingState::Error,
        },
        Event::LiveText {
            text: "tekst".into(),
        },
        result_event(),
        Event::Error {
            message: "błąd".into(),
        },
    ];
    for e in &all {
        assert!(!map_event(e, Some("wklej"))
            .payload
            .to_string()
            .contains("sk-or-tajny"));
    }
}

/// A daemon in the window's background without a global shortcut: an `error` event with the cause, while the
/// recording commands from the window work (control channel attached), closing ends the daemon.
#[tokio::test]
async fn daemon_without_hotkey_backend_accepts_window_commands() {
    let dir = tmp("daemon");
    std::env::set_var("DIKTILO_STATE_DIR", dir.join("stan"));
    let core = Arc::new(Core::new(CorePaths::in_dir(&dir)));
    let mut rx = core.subscribe();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let c = core.clone();
    let d = tokio::spawn(async move {
        diktilo_tauri_glue::daemon::run_daemon_with(
            c,
            Config::default(),
            Err("brak portalu (test)".into()),
            async {
                let _ = stop_rx.await;
            },
        )
        .await
    });
    let first = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    match first {
        Event::Error { message } => assert!(message.contains("brak portalu"), "{message}"),
        other => panic!("oczekiwano Error, jest {other:?}"),
    }
    // control channel attached — cancelling at rest accepted
    let gui = GuiCore::new(core.clone());
    let mut ok = false;
    for _ in 0..50 {
        if gui.dispatch("cancel_recording", json!({})).await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(ok, "demon nie przyjął komendy z okna");
    stop_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), d)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
