//! The window as the interface of the `diktilo` service (TASK-65.1) and applying settings changes (TASK-65.4) —
//! without a window, without real systemd: a [`ServiceManager`] stub "starts" the service by taking
//! `daemon.lock` in the test directory (like `diktilo run`) and remembers the config read at startup.

use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use diktilo_core::api::{Core, CorePaths, Event, RecordingState};
use diktilo_core::config::Config;
use diktilo_core::daemon_lock::{DaemonLock, DAEMON_LOCK_FILE};
use diktilo_core::error::CommandError;
use diktilo_tauri_glue::daemon::{run_backend, BackendOptions};
use diktilo_tauri_glue::service::{
    self, ApplyStatus, BoxFut, LockProbe, ServiceLink, ServiceManager, ServicePaths,
};
use diktilo_tauri_glue::{GuiCore, GuiEvent};
use serde_json::{json, Value};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-glue-svc-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Inner {
    lock_dir: PathBuf,
    config: PathBuf,
    starts: AtomicUsize,
    restarts: AtomicUsize,
    held: Mutex<Option<DaemonLock>>,
    /// `hotkey` from the config read on every (re)start of the "service".
    seen: Mutex<Vec<String>>,
}

impl Inner {
    fn boot(&self) {
        let hk = Config::load_from(&self.config)
            .map(|c| c.hotkey)
            .unwrap_or_else(|e| format!("błąd: {e}"));
        self.seen.lock().unwrap().push(hk);
        *self.held.lock().unwrap() = Some(DaemonLock::acquire_in(&self.lock_dir).unwrap());
    }
}

#[derive(Clone)]
struct FakeSystemd(Arc<Inner>);

impl FakeSystemd {
    fn new(lock_dir: &Path, config: &Path) -> Self {
        Self(Arc::new(Inner {
            lock_dir: lock_dir.to_owned(),
            config: config.to_owned(),
            starts: AtomicUsize::new(0),
            restarts: AtomicUsize::new(0),
            held: Mutex::new(None),
            seen: Mutex::new(Vec::new()),
        }))
    }
    fn boot_later(&self) {
        let i = self.0.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            i.boot();
        });
    }
}

impl ServiceManager for FakeSystemd {
    fn start(&self) -> BoxFut<'_, Result<(), String>> {
        Box::pin(async move {
            self.0.starts.fetch_add(1, Ordering::SeqCst);
            self.boot_later();
            Ok(())
        })
    }
    fn restart(&self) -> BoxFut<'_, Result<(), String>> {
        Box::pin(async move {
            self.0.restarts.fetch_add(1, Ordering::SeqCst);
            *self.0.held.lock().unwrap() = None; // the service exits…
            self.boot_later(); // …and comes up, reading the config anew
            Ok(())
        })
    }
}

fn write_stato(dir: &Path, stan: &str, id: u64, extra: Value) {
    let mut v = json!({ "stan": stan, "id": id, "cel": "wpisz", "sekundy": 1, "podglad": "", "tekst": "", "blad": "", "zrodlo": "" });
    if let (Value::Object(m), Value::Object(e)) = (&mut v, extra) {
        m.extend(e);
    }
    let tmp = dir.join("stato.json.tmp");
    std::fs::write(&tmp, v.to_string()).unwrap();
    std::fs::rename(tmp, dir.join("stato.json")).unwrap();
}

struct Env {
    dir: PathBuf,
    lock_dir: PathBuf,
    bridge: PathBuf,
    core: Arc<Core>,
    gui: Arc<GuiCore>,
}

fn env(tag: &str) -> Env {
    let dir = tmp(tag);
    let (lock_dir, bridge) = (dir.join("stan"), dir.join("most"));
    std::fs::create_dir_all(&bridge).unwrap();
    std::fs::create_dir_all(dir.join("cfg")).unwrap();
    std::fs::write(
        dir.join("cfg/config.toml"),
        format!("app_bridge_dir = \"{}\"\n", bridge.display()),
    )
    .unwrap();
    let core = Arc::new(Core::new(CorePaths::in_dir(dir.join("cfg"))));
    let gui = Arc::new(GuiCore::new(core.clone()));
    Env {
        dir,
        lock_dir,
        bridge,
        core,
        gui,
    }
}

type Sink = Arc<Mutex<Vec<GuiEvent>>>;

fn spawn_backend(
    e: &Env,
    interface_only: bool,
    manager: Arc<dyn ServiceManager>,
) -> (
    Sink,
    Arc<tokio::sync::Notify>,
    tokio::task::JoinHandle<anyhow::Result<()>>,
) {
    let got: Sink = Arc::default();
    let stop = Arc::new(tokio::sync::Notify::new());
    let (g, s, st) = (got.clone(), stop.clone(), e.gui.clone());
    let opts = BackendOptions {
        interface_only,
        manager,
        ui: diktilo_tauri_glue::window::UiMode::Desktop,
        lock_dir: Some(e.lock_dir.clone()),
    };
    let h = tokio::spawn(async move {
        run_backend(st, opts, async move { s.notified().await }, move |ev| {
            g.lock().unwrap().push(ev)
        })
        .await
    });
    (got, stop, h)
}

fn last_service(got: &Sink) -> Option<Value> {
    got.lock()
        .unwrap()
        .iter()
        .rev()
        .find(|e| e.name == "service")
        .map(|e| e.payload.clone())
}

async fn until(mut f: impl FnMut() -> bool, ms: u64) -> bool {
    for _ in 0..ms / 20 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f()
}

/// TASK-65.1 AC1: interface-only mode does not start the daemon and does not take `daemon.lock`.
#[tokio::test]
async fn interface_only_never_starts_daemon_nor_takes_lock() {
    let e = env("only");
    let fake = FakeSystemd::new(&e.lock_dir, &e.core.paths().config);
    let (got, stop, h) = spawn_backend(&e, true, Arc::new(fake.clone()));
    assert!(until(|| last_service(&got).is_some(), 2_000).await);
    let st = last_service(&got).unwrap();
    assert_eq!(st["interface"], true);
    assert_eq!(st["forced"], true);
    assert_eq!(st["running"], false);
    assert_eq!(st["activity"], "stopped");
    // no lock: the file was not created, and the "service" can take it
    assert!(!e.lock_dir.join(DAEMON_LOCK_FILE).exists());
    assert!(e.core.control_sender().is_none(), "okno podpięło demona");
    let lock = DaemonLock::acquire_in(&e.lock_dir).expect("okno trzyma blokadę");
    drop(lock);
    // buttons: the service is not running → NotRunning (not its own daemon)
    assert!(matches!(
        e.gui.dispatch("start_recording", json!(null)).await,
        Err(CommandError::NotRunning)
    ));
    assert_eq!(
        fake.0.starts.load(Ordering::SeqCst),
        0,
        "okno samo uruchomiło usługę"
    );
    stop.notify_one();
    h.await.unwrap().unwrap();
    let _ = std::fs::remove_dir_all(&e.dir);
}

/// TASK-65.1 AC2: desktop, lock held → the window is the interface of that daemon: the service state
/// matches `stato.json` (live), with no one-off "already running" error and no false „Gotowy” ("Ready").
#[tokio::test]
async fn busy_lock_in_desktop_mode_follows_the_running_daemon() {
    let e = env("busy");
    let held = DaemonLock::acquire_in(&e.lock_dir).unwrap();
    write_stato(&e.bridge, "bezczynny", 1, json!({}));
    let mut rx = e.core.subscribe();
    let fake = FakeSystemd::new(&e.lock_dir, &e.core.paths().config);
    let (got, stop, h) = spawn_backend(&e, false, Arc::new(fake));
    assert!(until(|| last_service(&got).is_some(), 2_000).await);
    let st = last_service(&got).unwrap();
    assert_eq!(
        (st["interface"].clone(), st["forced"].clone()),
        (json!(true), json!(false))
    );
    assert_eq!(st["running"], true);
    assert_eq!(st["pid"], std::process::id());
    assert_eq!(st["activity"], "idle");
    assert_eq!(st["bridge"], true);
    assert_eq!(st["control"], false, "bez FIFO ctl przyciski nie działają");
    let svc = e.gui.dispatch("get_service", json!(null)).await.unwrap();
    assert_eq!(svc["running"], true);
    // recording in the service → `state: recording` and a live preview in the window channel
    write_stato(&e.bridge, "nagrywam", 2, json!({ "podglad": "ala ma" }));
    assert!(
        until(
            || last_service(&got).is_some_and(|s| s["activity"] == "recording"),
            2_000
        )
        .await
    );
    let mut seen = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        seen.push(ev);
    }
    assert!(
        seen.contains(&Event::State {
            state: RecordingState::Recording
        }),
        "{seen:?}"
    );
    assert!(
        seen.contains(&Event::LiveText {
            text: "ala ma".into()
        }),
        "{seen:?}"
    );
    assert!(
        !seen.iter().any(|e| matches!(e, Event::Error { .. })),
        "jednorazowy błąd „już działa” zamiast stanu: {seen:?}"
    );
    assert_eq!(e.core.current_state(), RecordingState::Recording);
    // the daemon is gone → "not running"
    drop(held);
    assert!(
        until(
            || last_service(&got).is_some_and(|s| s["running"] == false),
            2_000
        )
        .await
    );
    stop.notify_one();
    h.await.unwrap().unwrap();
    let _ = std::fs::remove_dir_all(&e.dir);
}

/// TASK-65.1 AC3: „Uruchom usługę” ("Start the service") goes through the service manager layer (in the shell: D-Bus
/// systemd `StartUnit diktilo.service`), and the window sees that the service came up.
#[tokio::test]
async fn start_service_goes_through_the_service_manager() {
    let e = env("start");
    let fake = FakeSystemd::new(&e.lock_dir, &e.core.paths().config);
    let (got, stop, h) = spawn_backend(&e, true, Arc::new(fake.clone()));
    assert!(until(|| e.gui.service_link().is_some(), 2_000).await);
    let st = e.gui.dispatch("start_service", json!(null)).await.unwrap();
    assert_eq!(st["starting"], true);
    assert_eq!(fake.0.starts.load(Ordering::SeqCst), 1);
    assert!(
        until(
            || last_service(&got).is_some_and(|s| s["running"] == true),
            3_000
        )
        .await
    );
    let st = last_service(&got).unwrap();
    assert_eq!(st["starting"], false);
    assert_eq!(
        service::probe_lock(&e.lock_dir.join(DAEMON_LOCK_FILE)),
        LockProbe::Held {
            pid: Some(std::process::id())
        }
    );
    stop.notify_one();
    h.await.unwrap().unwrap();
    let _ = std::fs::remove_dir_all(&e.dir);
}

/// Without an interface (its own daemon) `start_service` is rejected, `get_service` says "own daemon".
#[tokio::test]
async fn own_daemon_window_has_no_service_bar() {
    let e = env("own");
    let st = e.gui.dispatch("get_service", json!(null)).await.unwrap();
    assert_eq!(st["interface"], false);
    assert!(matches!(
        e.gui.dispatch("start_service", json!(null)).await,
        Err(CommandError::Failed(_))
    ));
    let _ = std::fs::remove_dir_all(&e.dir);
}

/// TASK-65.1 (d): Record / Finish / Cancel (Nagrywaj / Zakończ / Anuluj) in interface mode → the bridge's `ctl` FIFO.
#[tokio::test]
async fn record_buttons_write_to_bridge_fifo() {
    let e = env("ctl");
    let _held = DaemonLock::acquire_in(&e.lock_dir).unwrap();
    write_stato(&e.bridge, "bezczynny", 1, json!({}));
    let fifo = e.bridge.join("ctl");
    assert!(std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let mut reader = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&fifo)
        .unwrap();
    let fake = FakeSystemd::new(&e.lock_dir, &e.core.paths().config);
    let (got, stop, h) = spawn_backend(&e, true, Arc::new(fake));
    assert!(
        until(
            || last_service(&got).is_some_and(|s| s["control"] == true),
            2_000
        )
        .await
    );
    for cmd in ["start_recording", "stop_recording", "cancel_recording"] {
        e.gui.dispatch(cmd, json!(null)).await.unwrap();
    }
    let mut buf = String::new();
    let _ = reader.read_to_string(&mut buf);
    // every line ends with the source tag (`z=…`, for the service's journal) — compare the commands alone
    let commands: Vec<&str> = buf.lines().map(|l| l.split(" z=").next().unwrap()).collect();
    assert_eq!(commands, ["start wpisz", "stop", "cancel"]);
    assert!(buf.lines().all(|l| l.contains(" z=")), "{buf}");
    // nobody reads the queue → NotRunning, the window does not hang
    drop(reader);
    assert!(matches!(
        e.gui.dispatch("start_recording", json!(null)).await,
        Err(CommandError::NotRunning)
    ));
    // a regular file instead of a FIFO is not overwritten
    std::fs::remove_file(&fifo).unwrap();
    std::fs::write(&fifo, "x").unwrap();
    assert!(e
        .gui
        .dispatch("start_recording", json!(null))
        .await
        .is_err());
    assert_eq!(std::fs::read_to_string(&fifo).unwrap(), "x");
    stop.notify_one();
    h.await.unwrap().unwrap();
    let _ = std::fs::remove_dir_all(&e.dir);
}

struct Applied {
    e: Env,
    fake: FakeSystemd,
    got: Sink,
    stop: Arc<tokio::sync::Notify>,
    h: tokio::task::JoinHandle<()>,
}

/// The service "runs" (the stub took the lock), the window in interface-only mode with short times.
fn applied_env(tag: &str, stan: &str) -> Applied {
    let e = env(tag);
    let fake = FakeSystemd::new(&e.lock_dir, &e.core.paths().config);
    fake.0.boot();
    write_stato(&e.bridge, stan, 1, json!({}));
    let link = Arc::new(ServiceLink::with_timing(
        true,
        ServicePaths {
            lock: e.lock_dir.join(DAEMON_LOCK_FILE),
            bridge_dir: Some(e.bridge.clone()),
        },
        Arc::new(fake.clone()),
        Duration::from_millis(40),
        Duration::from_millis(250),
    ));
    e.gui.set_service_link(link.clone());
    let got: Sink = Arc::default();
    let stop = Arc::new(tokio::sync::Notify::new());
    let (g, s, gui) = (got.clone(), stop.clone(), e.gui.clone());
    let h = tokio::spawn(service::watch(
        gui,
        link,
        async move { s.notified().await },
        move |ev| g.lock().unwrap().push(ev),
    ));
    Applied {
        e,
        fake,
        got,
        stop,
        h,
    }
}

async fn save_hotkey(gui: &GuiCore, hotkey: &str) {
    let mut cfg = gui.dispatch("get_config", json!(null)).await.unwrap();
    cfg["hotkey"] = json!(hotkey);
    gui.dispatch("set_config", json!({ "config": cfg }))
        .await
        .unwrap();
}

fn apply(got: &Sink) -> String {
    last_service(got)
        .map(|s| s["apply"].as_str().unwrap_or("").to_owned())
        .unwrap_or_default()
}

/// TASK-65.4 AC1: a write in the window → the service (restarted via the manager) has the new value, with no manual action.
#[tokio::test]
async fn saved_setting_reaches_the_service() {
    let a = applied_env("apply", "bezczynny");
    assert_eq!(a.fake.0.seen.lock().unwrap().clone(), vec!["F9".to_owned()]);
    save_hotkey(&a.e.gui, "F8").await;
    assert!(
        until(|| apply(&a.got) == "applied", 4_000).await,
        "{:?}",
        last_service(&a.got)
    );
    assert_eq!(a.fake.0.restarts.load(Ordering::SeqCst), 1);
    assert_eq!(a.fake.0.seen.lock().unwrap().last().unwrap(), "F8");
    assert_eq!(a.e.gui.service_status().apply, ApplyStatus::Applied);
    // a series of writes (field by field) = one restart
    save_hotkey(&a.e.gui, "F7").await;
    save_hotkey(&a.e.gui, "F6").await;
    assert!(
        until(
            || apply(&a.got) == "applied" && a.fake.0.restarts.load(Ordering::SeqCst) == 2,
            4_000
        )
        .await
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(a.fake.0.restarts.load(Ordering::SeqCst), 2);
    assert_eq!(a.fake.0.seen.lock().unwrap().last().unwrap(), "F6");
    a.stop.notify_one();
    a.h.await.unwrap();
    let _ = std::fs::remove_dir_all(&a.e.dir);
}

/// TASK-65.4 AC2+AC3: a write during recording does not restart the service (dictation continues), the window
/// shows „czeka” ("waiting"); after returning to idle the change is applied.
#[tokio::test]
async fn save_during_recording_waits_for_idle() {
    let a = applied_env("rec", "nagrywam");
    save_hotkey(&a.e.gui, "F8").await;
    assert!(until(|| apply(&a.got) == "waiting", 2_000).await);
    let st = last_service(&a.got).unwrap();
    assert_eq!(st["activity"], "recording");
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    assert_eq!(
        a.fake.0.restarts.load(Ordering::SeqCst),
        0,
        "restart przerwałby dyktowanie"
    );
    write_stato(&a.e.bridge, "rozpoznaje", 1, json!({}));
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        a.fake.0.restarts.load(Ordering::SeqCst),
        0,
        "restart w trakcie rozpoznawania"
    );
    assert_eq!(apply(&a.got), "waiting");
    write_stato(&a.e.bridge, "gotowe", 1, json!({ "tekst": "Ala ma kota." }));
    assert!(
        until(|| apply(&a.got) == "applied", 4_000).await,
        "{:?}",
        last_service(&a.got)
    );
    assert_eq!(a.fake.0.restarts.load(Ordering::SeqCst), 1);
    assert_eq!(a.fake.0.seen.lock().unwrap().last().unwrap(), "F8");
    a.stop.notify_one();
    a.h.await.unwrap();
    let _ = std::fs::remove_dir_all(&a.e.dir);
}

/// Lock probe: free after release (an old file with a pid does not pretend to be a running service).
#[test]
fn probe_lock_sees_flock_without_taking_it() {
    let dir = tmp("probe");
    let path = dir.join(DAEMON_LOCK_FILE);
    assert_eq!(service::probe_lock(&path), LockProbe::Free);
    let held = DaemonLock::acquire_in(&dir).unwrap();
    assert_eq!(
        service::probe_lock(&path),
        LockProbe::Held {
            pid: Some(std::process::id())
        }
    );
    // the probe does not interfere: a second attempt to take it still sees the owner
    assert!(DaemonLock::acquire_in(&dir).is_err());
    drop(held);
    assert!(path.exists());
    assert_eq!(service::probe_lock(&path), LockProbe::Free);
    let _ = std::fs::remove_dir_all(&dir);
}
