//! Okno jako interfejs usługi `diktilo` (TASK-65.1) i stosowanie zmian ustawień (TASK-65.4) —
//! bez okna, bez prawdziwego systemd: atrapa [`ServiceManager`] „uruchamia” usługę biorąc
//! `daemon.lock` w katalogu testu (jak `diktilo run`) i zapamiętuje config wczytany przy starcie.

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
    /// `hotkey` z configu wczytanego przy każdym (re)starcie „usługi”.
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
            *self.0.held.lock().unwrap() = None; // usługa kończy się…
            self.boot_later(); // …i wstaje, czytając config od nowa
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

/// TASK-65.1 AC1: tryb tylko-interfejs nie startuje demona i nie bierze `daemon.lock`.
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
    // żadnej blokady: plik nie powstał, a „usługa” może ją wziąć
    assert!(!e.lock_dir.join(DAEMON_LOCK_FILE).exists());
    assert!(e.core.control_sender().is_none(), "okno podpięło demona");
    let lock = DaemonLock::acquire_in(&e.lock_dir).expect("okno trzyma blokadę");
    drop(lock);
    // przyciski: usługa nie działa → NotRunning (nie własny demon)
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

/// TASK-65.1 AC2: desktop, blokada zajęta → okno jest interfejsem tamtego demona: stan usługi
/// zgodny z `stato.json` (na żywo), bez jednorazowego błędu „już działa” i bez fałszywego „Gotowy”.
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
    // nagranie w usłudze → `state: recording` i podgląd na żywo w kanale okna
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
    // demon zniknął → „nie działa”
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

/// TASK-65.1 AC3: „Uruchom usługę” idzie przez warstwę menedżera usługi (w powłoce: D-Bus
/// systemd `StartUnit diktilo.service`), a okno widzi, że usługa wstała.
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

/// Bez interfejsu (własny demon) `start_service` jest odrzucane, `get_service` mówi „własny demon”.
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

/// TASK-65.1 (d): Nagrywaj / Zakończ / Anuluj w trybie interfejsu → FIFO `ctl` mostu.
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
    assert_eq!(buf, "start wpisz\nstop\ncancel\n");
    // nikt nie czyta kolejki → NotRunning, okno nie wisi
    drop(reader);
    assert!(matches!(
        e.gui.dispatch("start_recording", json!(null)).await,
        Err(CommandError::NotRunning)
    ));
    // zwykły plik zamiast FIFO nie jest nadpisywany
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

/// Usługa „działa” (atrapa wzięła blokadę), okno w trybie tylko-interfejs z krótkimi czasami.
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

/// TASK-65.4 AC1: zapis w oknie → usługa (restart przez menedżera) ma nową wartość, bez ręcznej akcji.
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
    // seria zapisów (pole po polu) = jeden restart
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

/// TASK-65.4 AC2+AC3: zapis w trakcie nagrania nie restartuje usługi (dyktowanie trwa), okno
/// pokazuje „czeka”; po powrocie do bezczynności zmiana jest stosowana.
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

/// Sonda blokady: wolna po zwolnieniu (stary plik z pid nie udaje działającej usługi).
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
    // sonda nie przeszkadza: druga próba wzięcia dalej widzi właściciela
    assert!(DaemonLock::acquire_in(&dir).is_err());
    drop(held);
    assert!(path.exists());
    assert_eq!(service::probe_lock(&path), LockProbe::Free);
    let _ = std::fs::remove_dir_all(&dir);
}
