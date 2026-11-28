//! Demon push-to-talk w tle okna — ta sama ścieżka co `diktilo run`
//! (`select_backend_for` → `AppDeps::from_config` → `App::run`), ale podpięta do [`Core`]
//! (`Core::attach`: zdarzenia, start/stop/anuluj z okna, historia).
//!
//! Różnica względem CLI: gdy skrót globalny nie wystartuje (brak portalu, brak grupy `input`),
//! CLI kończy się błędem, a okno uruchamia demona z „pustym” backendem skrótu (nigdy nie
//! naciśnięty) — przyciski okna i tray dalej nagrywają; użytkownik dostaje zdarzenie `error`
//! i powiadomienie z przyczyną.
//!
//! [`run_backend`] (TASK-65.1) wybiera rolę okna: w trybie tylko-interfejs (flaga) nie startuje
//! demona i nie dotyka `daemon.lock`; bez flagi bierze blokadę i startuje demona, a gdy blokada
//! jest zajęta (działa `diktilo run` / usługa) — przechodzi w tryb interfejsu tamtego demona
//! ([`crate::service`]) zamiast udawać „Gotowy”.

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

/// Uruchamia demona z configu rdzenia (`CorePaths::config`) do `shutdown`.
pub async fn run_daemon<S>(core: Arc<Core>, shutdown: S) -> anyhow::Result<()>
where
    S: Future<Output = ()>,
{
    // F9: jeden demon naraz — drugi (np. `diktilo run` już działa) nie startuje; okno działa
    // dalej jako sam interfejs (przyciski nagrywania → `NotRunning`).
    let lock = lock_daemon(&core, DaemonLock::acquire())?;
    run_daemon_locked(core, lock, shutdown).await
}

/// Jak [`run_daemon`], z już wziętą blokadą demona.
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

/// Wynik próby przejęcia blokady demona (F9): błąd → zdarzenie `error` po polsku (jak brak
/// backendu skrótu) i `Err` — demon nie startuje, okno działa dalej jako interfejs.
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

/// Jak [`run_daemon`], z gotowym configiem i wynikiem wyboru backendu skrótu (testy).
/// `Err(powód)` = demon bez skrótu globalnego (tylko przyciski okna/tray).
pub async fn run_daemon_with<S>(
    core: Arc<Core>,
    cfg: Config,
    backend: Result<Box<dyn HotkeyBackend>, String>,
    shutdown: S,
) -> anyhow::Result<()>
where
    S: Future<Output = ()>,
{
    // `_injector` trzyma kanał pustego backendu otwarty do końca pracy demona.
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
    // panel fidbeku rysuje nakładka: bez niej odbiorca komunikatów znika, a fidbek działa dalej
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
    // nakładka na ekranie (gamescope): ten sam strumień zdarzeń co okno i most
    if overlay_on {
        diktilo_core::overlay::spawn_with_notes(
            diktilo_core::overlay::DEFAULT_DISPLAY,
            core.subscribe(),
            diktilo_core::overlay::Options::default(),
            fidbek_panel,
        );
    }
    // most dla aplikacji (Ludilo, Spektilo): stato.json + kolejka ctl, tylko gdy włączony w configu
    let bridge = bridge_dir.zip(core.control_sender()).map(|(dir, control)| {
        tokio::spawn(diktilo_core::stato::run(dir, core.subscribe(), control))
    });
    // fidbek głosowy (TASK-64): komendy idą tym samym kanałem co przyciski okna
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

/// Ustawienia roli okna ([`run_backend`]).
pub struct BackendOptions {
    /// Tryb tylko-interfejs (`DIKTILO_INTERFACE_ONLY`): nigdy własny demon ani `daemon.lock`.
    pub interface_only: bool,
    /// Start/restart usługi (powłoka: [`crate::service::SystemdUser`]).
    pub manager: Arc<dyn ServiceManager>,
    /// Układ okna: w trybie Deck Nagrywaj wysyła `start plik` (bez wklejania), na desktopie `start wpisz`.
    pub ui: crate::window::UiMode,
    /// Katalog `daemon.lock` (`None` = [`diktilo_core::paths::state_dir`]; testy podają własny).
    pub lock_dir: Option<PathBuf>,
}

/// Rola okna do `shutdown`: własny demon (desktop, wolna blokada) albo interfejs usługi
/// (flaga albo zajęta blokada). `sink` dostaje zdarzenia `service` (pozostałe zdarzenia idą
/// kanałem rdzenia do [`crate::events::pump`]).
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
                // jak dotąd: zdarzenie `error`; okno zostaje interfejsem (stan + „Uruchom usługę”)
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
