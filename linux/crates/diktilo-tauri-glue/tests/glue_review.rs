//! Regressions from the TASK-57 review on the window side: F4 (the pump after `Lagged` synchronises state
//! with the core), F7 (default mode from memory, not from disk on every `Result`), F9 (the second
//! daemon rejected, the window keeps working as an interface).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use diktilo_core::api::{Core, CorePaths, Event, RecordingState};
use diktilo_core::daemon_lock::DaemonLock;
use diktilo_core::error::CommandError;
use diktilo_core::history::HistorySource;
use diktilo_tauri_glue::daemon::lock_daemon;
use diktilo_tauri_glue::events::pump;
use diktilo_tauri_glue::{GuiCore, GuiEvent};
use serde_json::json;
use tokio::sync::broadcast;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-glue-rev-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn result_event() -> Event {
    Event::Result {
        job: 1,
        raw_text: "a".into(),
        text: "A".into(),
        source: HistorySource::Batch,
        duration_secs: 1.0,
        language: None,
        time: "2026-10-07T10:00:00Z".into(),
    }
}

/// F4: a flood of `Level` overflows the channel, `State{Idle}` is lost (`Lagged`) — the pump synchronises
/// with the core's authoritative state and emits it to the windows.
#[tokio::test]
async fn f4_pump_resyncs_state_after_lagged() {
    let dir = tmp("f4");
    let core = Arc::new(Core::new(CorePaths::in_dir(&dir)));
    let gui = Arc::new(GuiCore::new(core.clone()));
    gui.set_state(RecordingState::Recording); // stale window state
    core.state_sender().send_replace(RecordingState::Idle); // authoritative core state

    let (tx, rx) = broadcast::channel::<Event>(4);
    tx.send(Event::State {
        state: RecordingState::Idle,
    })
    .unwrap();
    for _ in 0..20 {
        tx.send(Event::Level { rms: 0.5 }).unwrap();
    }
    drop(tx); // the pump ends after the channel is drained

    let got: Arc<Mutex<Vec<GuiEvent>>> = Arc::default();
    let g = got.clone();
    pump(gui.clone(), rx, move |e| g.lock().unwrap().push(e)).await;

    assert_eq!(
        gui.state(),
        RecordingState::Idle,
        "get_state = autorytatywny"
    );
    let got = got.lock().unwrap();
    let states: Vec<_> = got.iter().filter_map(GuiEvent::state).collect();
    assert_eq!(
        states.first(),
        Some(&RecordingState::Idle),
        "po Lagged pompa emituje bieżący stan: {got:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// F7: `Result` does not read the modes file (cache in `GuiCore`), and commands that change modes
/// refresh the cache.
#[tokio::test]
async fn f7_result_mode_from_cache_and_refreshed_by_commands() {
    let dir = tmp("f7");
    let core = Arc::new(Core::new(CorePaths::in_dir(&dir)));
    let gui = Arc::new(GuiCore::new(core.clone()));
    assert_eq!(gui.default_mode().as_deref(), Some("wklej"));
    gui.dispatch(
        "add_mode",
        json!({"profile": {"id": "moj", "name": "Mój", "output": "paste", "enhance": true}}),
    )
    .await
    .unwrap();
    gui.dispatch("set_default_mode", json!({"id": "moj"}))
        .await
        .unwrap();
    assert_eq!(gui.default_mode().as_deref(), Some("moj"));

    // the modes file disappears (or is unreadable) — `Result` still has the mode from memory
    std::fs::remove_file(&core.paths().modes).unwrap();
    let (tx, rx) = broadcast::channel::<Event>(8);
    tx.send(result_event()).unwrap();
    drop(tx);
    let got: Arc<Mutex<Vec<GuiEvent>>> = Arc::default();
    let g = got.clone();
    pump(gui.clone(), rx, move |e| g.lock().unwrap().push(e)).await;
    let got = got.lock().unwrap();
    assert_eq!(got[0].name, "result");
    assert_eq!(got[0].payload["mode"], "moj", "{:?}", got[0]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// F9: a daemon in the window without the lock (e.g. `diktilo run` is running) → an `error` event in Polish,
/// the daemon does not start, the window's buttons return `NotRunning`, the rest of the window works.
#[tokio::test]
async fn f9_window_daemon_without_lock_reports_error() {
    let dir = tmp("f9");
    let core = Arc::new(Core::new(CorePaths::in_dir(dir.join("cfg"))));
    let mut rx = core.subscribe();
    let held = DaemonLock::acquire_in(&dir.join("stan")).unwrap();
    let res = lock_daemon(&core, DaemonLock::acquire_in(&dir.join("stan")));
    assert!(res.is_err());
    match rx.try_recv().unwrap() {
        Event::Error { message } => assert!(
            message.contains("diktilo już działa") && message.contains("pid"),
            "{message}"
        ),
        other => panic!("oczekiwano Error, jest {other:?}"),
    }
    let gui = GuiCore::new(core.clone());
    assert!(matches!(
        gui.dispatch("start_recording", json!(null)).await,
        Err(CommandError::NotRunning)
    ));
    assert!(gui.dispatch("get_config", json!(null)).await.is_ok());
    drop(held);
    assert!(lock_daemon(&core, DaemonLock::acquire_in(&dir.join("stan"))).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}
