//! The push-to-talk daemon in the window's background — the same path as `diktilo run`
//! (`select_backend_for` → `AppDeps::from_config` → `App::run`), but attached to [`Core`]
//! (`Core::attach`: events, start/stop/cancel from the window, history).
//!
//! Difference from the CLI: when the global shortcut fails to start (no portal, no `input` group),
//! the CLI exits with an error, while the window starts the daemon with an "empty" shortcut backend (never
//! pressed) — the window buttons and the tray keep recording; the user gets an `error` event
//! and a notification with the cause.
//!
//! [`run_backend`] (TASK-65.1) chooses the window's role: in interface-only mode (a flag) it does not start
//! the daemon and does not touch `daemon.lock`; without the flag it takes the lock and starts the daemon, and when the lock
//! is held (`diktilo run` / the service is running) — it switches to being the interface of that daemon
//! ([`crate::service`]) instead of pretending to be „Gotowy” ("Ready").

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use diktilo_core::api::{Core, Event};
use diktilo_core::app::{App, AppDeps, Notification, Notifier, NotifySend};
use diktilo_core::config::Config;
use diktilo_core::daemon_lock::{DaemonLock, DaemonLockError};
use diktilo_core::hotkey::{select_backend_for, HotkeyBackend, HotkeySpec, MockHotkey};

use crate::service::{ServiceLink, ServiceManager, ServicePaths};
use crate::{GuiCore, GuiEvent};

fn emit_error(core: &Core, message: String) {
    tracing::error!("{message}");
    let _ = core.event_sender().send(Event::Error { message });
}

/// Starts the daemon from the core config (`CorePaths::config`) until `shutdown`.
pub async fn run_daemon<S>(core: Arc<Core>, shutdown: S) -> anyhow::Result<()>
where
    S: Future<Output = ()>,
{
    // F9: one daemon at a time — a second one (e.g. `diktilo run` is already running) does not start; the window keeps working
    // as the interface only (recording buttons → `NotRunning`).
    let lock = lock_daemon(&core, DaemonLock::acquire())?;
    run_daemon_locked(core, lock, shutdown).await
}

/// Like [`run_daemon`], with the daemon lock already taken.
pub async fn run_daemon_locked<S>(
    core: Arc<Core>,
    lock: DaemonLock,
    shutdown: S,
) -> anyhow::Result<()>
where
    S: Future<Output = ()>,
{
    let _lock = lock;
    let path = core.paths().config.clone();
    let cfg = match Config::load_from(&path) {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("błąd konfiguracji {}: {e}", path.display());
            emit_error(&core, msg.clone());
            anyhow::bail!(msg);
        }
    };
    let backend = match HotkeySpec::parse(&cfg.hotkey) {
        Ok(spec) => select_backend_for(&cfg, &spec)
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(format!("niepoprawny skrót `{}`: {e}", cfg.hotkey)),
    };
    run_daemon_with(core, cfg, backend, shutdown).await
}

/// Result of an attempt to take the daemon lock (F9): an error → an `error` event in Polish (like a missing
/// shortcut backend) and `Err` — the daemon does not start, the window keeps working as an interface.
pub fn lock_daemon(
    core: &Core,
    res: Result<DaemonLock, DaemonLockError>,
) -> anyhow::Result<DaemonLock> {
    res.map_err(|e| {
        let msg = match &e {
            DaemonLockError::Busy { .. } => {
                format!("{e}; nagrywanie z okna wyłączone, dopóki działa tamten demon")
            }
            DaemonLockError::Io(_) => format!("{e} — demon dyktowania nie wystartował"),
        };
        emit_error(core, msg.clone());
        anyhow::anyhow!(msg)
    })
}

/// Like [`run_daemon`], with a ready config and the result of the shortcut backend choice (tests).
/// `Err(reason)` = a daemon without a global shortcut (only the window/tray buttons).
pub async fn run_daemon_with<S>(
    core: Arc<Core>,
    cfg: Config,
    backend: Result<Box<dyn HotkeyBackend>, String>,
    shutdown: S,
) -> anyhow::Result<()>
where
    S: Future<Output = ()>,
{
    // `_injector` keeps the empty backend's channel open until the daemon finishes.
    let (backend, _injector): (Box<dyn HotkeyBackend>, _) = match backend {
        Ok(b) => (b, None),
        Err(reason) => {
            NotifySend::new().notify(&Notification::HotkeyFailed {
                error: reason.clone(),
            });
            emit_error(
                &core,
                format!("skrót globalny nie działa ({reason}) — nagrywaj przyciskiem w oknie"),
            );
            let (mock, injector) = MockHotkey::new();
            (Box::new(mock), Some(injector))
        }
    };
    tracing::info!(backend = backend.name(), hotkey = %cfg.hotkey, "okno: start demona");
    let bridge_dir = cfg.app_bridge_path();
    let overlay_on = cfg.overlay;
    // the feedback panel is drawn by the overlay: without it the message receiver disappears, and feedback keeps working
    let (fidbek_opts, fidbek_panel) = match cfg
        .fidbek
        .then(|| diktilo_core::fidbek::Options::from_config(&cfg))
    {
        Some(opts) => {
            let (opts, panel) = opts.with_panel();
            (Some(opts), overlay_on.then_some(panel))
        }
        None => (None, None),
    };
    let deps = AppDeps::from_config(cfg, backend)?;
    let app = core.attach(App::new(deps));
    // overlay on screen (gamescope): the same event stream as the window and the bridge
    if overlay_on {
        diktilo_core::overlay::spawn_with_notes(
            diktilo_core::overlay::DEFAULT_DISPLAY,
            core.subscribe(),
            diktilo_core::overlay::Options::default(),
            fidbek_panel,
        );
    }
    // bridge for apps (Ludilo, Spektilo): stato.json + the ctl queue, only when enabled in the config
    let bridge = bridge_dir.zip(core.control_sender()).map(|(dir, control)| {
        tokio::spawn(diktilo_core::stato::run(dir, core.subscribe(), control))
    });
    // voice feedback (TASK-64): commands go through the same channel as the window buttons
    let fidbek = fidbek_opts
        .zip(core.control_sender())
        .map(|(opts, control)| diktilo_core::fidbek::spawn(opts, core.subscribe(), control));
    let res = app.run(shutdown).await;
    if let Some(task) = bridge {
        task.abort();
    }
    if let Some(task) = fidbek {
        task.abort();
    }
    if let Err(e) = &res {
        emit_error(&core, format!("demon dyktowania zatrzymany: {e}"));
    }
    Ok(res?)
}

/// Settings of the window's role ([`run_backend`]).
pub struct BackendOptions {
    /// Interface-only mode (`DIKTILO_INTERFACE_ONLY`): never its own daemon or `daemon.lock`.
    pub interface_only: bool,
    /// Service start/restart (shell: [`crate::service::SystemdUser`]).
    pub manager: Arc<dyn ServiceManager>,
    /// Window layout: in Deck mode the Record button ("Nagrywaj") sends `start plik` (no pasting), on desktop `start wpisz`.
    pub ui: crate::window::UiMode,
    /// Directory of `daemon.lock` (`None` = [`diktilo_core::paths::state_dir`]; tests supply their own).
    pub lock_dir: Option<PathBuf>,
}

/// The window's role until `shutdown`: its own daemon (desktop, free lock) or the service's interface
/// (flag or held lock). `sink` receives the `service` events (the other events go through
/// the core channel to [`crate::events::pump`]).
pub async fn run_backend<S, F>(
    gui: Arc<GuiCore>,
    opts: BackendOptions,
    shutdown: S,
    sink: F,
) -> anyhow::Result<()>
where
    S: Future<Output = ()>,
    F: FnMut(GuiEvent),
{
    tokio::pin!(shutdown);
    let core = gui.core().clone();
    let lock_dir = opts
        .lock_dir
        .clone()
        .or_else(diktilo_core::paths::state_dir);
    if !opts.interface_only {
        let lock = match &opts.lock_dir {
            Some(d) => DaemonLock::acquire_in(d),
            None => DaemonLock::acquire(),
        };
        match lock {
            Ok(lock) => return run_daemon_locked(core, lock, shutdown).await,
            Err(DaemonLockError::Busy { pid }) => {
                tracing::info!(
                    ?pid,
                    "inny demon diktilo trzyma blokadę — okno jako jego interfejs"
                );
            }
            Err(e) => {
                // as before: an `error` event; the window stays an interface (state + „Uruchom usługę” — "Start the service")
                let _ = lock_daemon(&core, Err(e));
            }
        }
    }
    let Some(lock_dir) = lock_dir else {
        let msg = "brak katalogu stanu — okno nie sprawdzi usługi diktilo".to_owned();
        emit_error(&core, msg.clone());
        anyhow::bail!(msg);
    };
    let bridge_dir = match Config::load_from(&core.paths().config) {
        Ok(cfg) => cfg.app_bridge_path(),
        Err(e) => {
            tracing::warn!("okno: config nieczytelny, bez mostu usługi: {e}");
            None
        }
    };
    let paths = ServicePaths {
        lock: lock_dir.join(diktilo_core::daemon_lock::DAEMON_LOCK_FILE),
        bridge_dir,
    };
    let link =
        Arc::new(ServiceLink::new(opts.interface_only, paths, opts.manager).with_ui(opts.ui));
    gui.set_service_link(link.clone());
    crate::service::watch(gui, link, shutdown, sink).await;
    Ok(())
}
