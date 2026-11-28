//! Regresje z przeglądu TASK-57 po stronie okna: F4 (pompa po `Lagged` synchronizuje stan
//! z rdzeniem), F7 (tryb domyślny z pamięci, nie z dysku przy każdym `Result`), F9 (drugi
//! demon odrzucony, okno działa dalej jako interfejs).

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

/// F4: zalew `Level` przepełnia kanał, `State{Idle}` ginie (`Lagged`) — pompa synchronizuje
/// się z autorytatywnym stanem rdzenia i emituje go do okien.
#[tokio::test]
async fn f4_pump_resyncs_state_after_lagged() {
    let dir = tmp("f4");
    let core = Arc::new(Core::new(CorePaths::in_dir(&dir)));
    let gui = Arc::new(GuiCore::new(core.clone()));
    gui.set_state(RecordingState::Recording); // nieaktualny stan okna
    core.state_sender().send_replace(RecordingState::Idle); // autorytatywny stan rdzenia

    let (tx, rx) = broadcast::channel::<Event>(4);
    tx.send(Event::State {
        state: RecordingState::Idle,
    })
    .unwrap();
    for _ in 0..20 {
        tx.send(Event::Level { rms: 0.5 }).unwrap();
    }
    drop(tx); // pompa kończy się po opróżnieniu kanału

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

/// F7: `Result` nie czyta pliku trybów (cache w `GuiCore`), a komendy zmieniające tryby
/// odświeżają cache.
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

    // plik trybów znika (albo jest nieczytelny) — `Result` nadal ma tryb z pamięci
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

/// F9: demon w oknie bez blokady (np. działa `diktilo run`) → zdarzenie `error` po polsku,
/// demon nie startuje, przyciski okna zwracają `NotRunning`, reszta okna działa.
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
