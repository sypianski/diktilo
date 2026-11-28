// Okno diktilo (TASK-55): cienka powłoka Tauri v2 nad `diktilo-tauri-glue`.
//
// - każde `invoke` z WebView → `GuiCore::dispatch` (nazwy z `COMMANDS`; ACL z build.rs),
// - zdarzenia rdzenia → `events::pump` → `emit(nazwa, payload)` do obu okien + pokaż/schowaj
//   panel nagrywania (`recorder`) wg stanu,
// - demon push-to-talk (`daemon::run_backend` → `run_daemon_locked`) w runtime Tauri, razem z przyciskami
//   okna — albo, w trybie tylko-interfejs (`DIKTILO_INTERFACE_ONLY=1`) lub przy zajętej blokadzie demona,
//   okno jako interfejs usługi `diktilo.service` (TASK-65.1: stan, „Uruchom usługę” przez D-Bus systemd,
//   nagrywanie przez `ctl` mostu, restart po zmianie ustawień — TASK-65.4),
// - tray (StatusNotifierItem) z menu Start/Stop, Otwórz, Wyjdź — tylko gdy jest biblioteka
//   appindicator i nie jesteśmy pod gamescope; bez traya zamknięcie okna kończy aplikację,
// - jedna instancja (`single_instance`): drugie uruchomienie pokazuje okno i kończy się,
// - tryb Deck (TASK-65.5, `window::ui_mode`): pod gamescope albo z `DIKTILO_UI=deck` okno main
//   jest pełnoekranowe i bez dekoracji, UI dostaje `window.__DIKTILO_UI__ = "deck"` (skrypt
//   startowy przed skryptami strony), a panelu `recorder` nie pokazujemy (nakładka jest w usłudze),
// - aplikacja Tikety (TASK-86, PC-013; `--tikety` albo `DIKTILO_TIKETY=1`, skrót Steam „Tikety”): ta sama binarka jako
//   osobny proces — własna blokada jednej instancji, zawsze tylko-interfejs (bez demona), bez traya i bez obserwatora
//   fidbeku, strona `tikety.html`. Wyjście: prośba UI (B), strażnik pulsu UI / bezczynności i przytrzymanie B czytane
//   z pada w Rust (`tikety::spawn_b_hold_watch`) — działa nawet wtedy, gdy WebView stoi.
// - fidbek z oknem jako popup (TASK-90): na Decku okno i tak jest pełnoekranowe (gamescope), a karta formularza leży
//   na przyciemnionym zrzucie aplikacji; na pulpicie okno main na czas formularza zmniejsza się do `FIDBEK_POPUP_SIZE`,
//   staje na środku i na wierzchu, potem wraca do poprzedniego rozmiaru. Wyjście z formularza zawsze: B/Escape w UI,
//   przytrzymanie B czytane z pada w Rust (`tikety::spawn_b_hold_watch_repeat`) i `Watch` (zniknięcie uwagi).

use std::ffi::CString;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use diktilo_core::api::Core;
use diktilo_tauri_glue::daemon::BackendOptions;
use diktilo_tauri_glue::events::{pump, recorder_visible};
use diktilo_tauri_glue::fidbek_window::{self, Action as FidbekAction, Watch as FidbekWatch};
use diktilo_tauri_glue::service::{interface_only_from_env, SystemdUser};
use diktilo_tauri_glue::single_instance::{self, Instance};
use diktilo_tauri_glue::tikety;
use diktilo_tauri_glue::window::{
    is_gamescope, recorder_position, ui_mode_from_env, UiMode, MAIN_LABEL, RECORDER_BOTTOM_MARGIN,
    RECORDER_LABEL, RECORDER_SIZE,
};
use diktilo_tauri_glue::{daemon, GuiCore, GuiEvent, COMMANDS};
use tauri::async_runtime::JoinHandle;
use tauri::ipc::{Invoke, InvokeBody, InvokeError};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, RunEvent, Runtime, WebviewWindow, WindowEvent};
use tracing::{error, info, warn};

/// Ile czekać na dokończenie kolejki demona przy wyjściu (demon sam ma 30 s grace).
const QUIT_GRACE: Duration = Duration::from_secs(35);

/// Jak często okno zagląda do pliku oczekującego fidbeku (plik ma kilkaset bajtów).
const FIDBEK_POLL: Duration = Duration::from_millis(300);

/// Po prośbie o wyjście z aplikacji Tikety proces kończy się najpóźniej po tym czasie, nawet gdy pętla zdarzeń
/// Tauri/WebKit stoi (B ma ZAWSZE wychodzić).
const TIKETY_EXIT_DEADLINE: Duration = Duration::from_secs(3);

/// Rozmiar okna popupu fidbeku na pulpicie (px logiczne). Na Decku okno zostaje pełnoekranowe.
const FIDBEK_POPUP_SIZE: (f64, f64) = (900.0, 640.0);

/// Formularz fidbeku jest pokazany (ustawia obserwator, czyta wątek przytrzymania B z pada).
static FIDBEK_FORM_SHOWN: AtomicBool = AtomicBool::new(false);

/// Rozmiar i pozycja okna main sprzed popupu fidbeku (pulpit) — przywracane po formularzu.
type Restore = (tauri::PhysicalSize<u32>, tauri::PhysicalPosition<i32>, bool);
static FIDBEK_RESTORE: Mutex<Option<Restore>> = Mutex::new(None);

/// Strona okna głównego załadowana (`on_page_load`): przełączenie na formularz fidbeku przed tym
/// momentem trafiłoby w pustą stronę.
static MAIN_LOADED: AtomicBool = AtomicBool::new(false);

/// Stan powłoki (zarządzany przez Tauri).
struct Shell {
    gui: Arc<GuiCore>,
    shutdown: Arc<tokio::sync::Notify>,
    daemon: Mutex<Option<JoinHandle<()>>>,
    tray: AtomicBool,
    quitting: AtomicBool,
    /// Tryb układu okna (TASK-65.5); w trybie Deck panel nagrywania się nie pokazuje.
    ui: UiMode,
    /// Proces jest aplikacją Tikety (TASK-86): bez panelu nagrywania, traya i fidbeku.
    tikety: bool,
}

/// Biblioteki, które `tray-icon` (libappindicator-sys) ładuje przez dlopen. Bez nich
/// budowa traya panikuje — sprawdzamy wcześniej i działamy bez traya.
const APPINDICATOR_LIBS: &[&str] = &["libayatana-appindicator3.so.1", "libappindicator3.so.1"];

fn appindicator_available() -> bool {
    APPINDICATOR_LIBS.iter().any(|name| {
        let Ok(c) = CString::new(*name) else {
            return false;
        };
        // SAFETY: dlopen/dlclose z poprawnym C-stringiem; uchwyt zamykany od razu.
        unsafe {
            let h = libc::dlopen(c.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if h.is_null() {
                false
            } else {
                libc::dlclose(h);
                true
            }
        }
    })
}

/// Tray ma sens tylko z hostem StatusNotifierItem (Plasma w trybie Desktop). Pod gamescope
/// (Gaming Mode) nie ma gdzie go pokazać — zamknięcie okna musi wtedy kończyć aplikację.
fn tray_wanted() -> bool {
    if std::env::var_os("DIKTILO_NO_TRAY").is_some() {
        return false;
    }
    !is_gamescope(|k| std::env::var(k).ok())
}

fn handle_invoke<R: Runtime>(gui: &Arc<GuiCore>, invoke: Invoke<R>) -> bool {
    let cmd = invoke.message.command().to_string();
    if !COMMANDS.contains(&cmd.as_str()) {
        return false; // „command not found” (ACL i tak odrzuca nieznane)
    }
    // argumentów nie logujemy (config niesie klucze API)
    tracing::debug!(cmd = %cmd, "komenda okna");
    let args = match invoke.message.payload() {
        InvokeBody::Json(v) => v.clone(),
        InvokeBody::Raw(_) => serde_json::Value::Null,
    };
    let gui = gui.clone();
    invoke
        .resolver
        .respond_async(async move { gui.dispatch(&cmd, args).await.map_err(InvokeError::from) });
    true
}

fn show_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window(MAIN_LABEL) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Fidbek z oknem: przełącza okno główne na formularz (`fidbek.html`) i daje mu fokus. Okno główne
/// jest to samo, które Steam już ustawił na wierzchu (skrót „Diktilo”), więc fokus pod gamescope
/// nie zależy od nowego okna.
///
/// Popup (TASK-90): na pulpicie (`popup = true`) okno na czas formularza zmniejsza się, staje na środku ekranu
/// i na wierzchu; na Decku zostaje pełnoekranowe (gamescope i tak pokazuje aplikację z fokusem na całym ekranie),
/// a wrażenie popupu daje karta na przyciemnionym zrzucie (`ui/css/fidbek.css`).
fn show_fidbek_form<R: Runtime>(app: &AppHandle<R>, popup: bool) {
    if let Some(w) = app.get_webview_window(MAIN_LABEL) {
        let _ = w.eval("window.location.replace('fidbek.html')");
        if popup {
            let mut keep = FIDBEK_RESTORE.lock().unwrap_or_else(|e| e.into_inner());
            if keep.is_none() {
                if let (Ok(size), Ok(pos)) = (w.outer_size(), w.outer_position()) {
                    *keep = Some((size, pos, w.is_visible().unwrap_or(true)));
                }
            }
            let _ = w.set_size(tauri::LogicalSize::new(FIDBEK_POPUP_SIZE.0, FIDBEK_POPUP_SIZE.1));
            let _ = w.center();
            let _ = w.set_always_on_top(true);
        }
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Po formularzu wracamy do zwykłego widoku okna (na pulpicie także do rozmiaru i pozycji sprzed popupu;
/// okno, które było schowane w trayu, chowa się z powrotem).
fn leave_fidbek_form<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window(MAIN_LABEL) {
        let _ = w.eval("window.location.replace('index.html')");
        if let Some((size, pos, visible)) = FIDBEK_RESTORE.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = w.set_always_on_top(false);
            let _ = w.set_size(size);
            let _ = w.set_position(pos);
            if !visible {
                let _ = w.hide();
            }
        }
    }
}

fn place_recorder<R: Runtime>(w: &WebviewWindow<R>) {
    let mon = w
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| w.primary_monitor().ok().flatten());
    if let Some(m) = mon {
        let (x, y) = recorder_position(
            (m.position().x, m.position().y),
            (m.size().width, m.size().height),
            m.scale_factor(),
            RECORDER_SIZE,
            RECORDER_BOTTOM_MARGIN,
        );
        // Wayland może zignorować pozycję (kompozytor decyduje) — panel jest wtedy zwykłym oknem.
        let _ = w.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

fn on_gui_event<R: Runtime>(app: &AppHandle<R>, ev: GuiEvent) {
    if let Err(e) = app.emit(ev.name, &ev.payload) {
        warn!("emit {}: {e}", ev.name);
    }
    let Some(state) = ev.state() else { return };
    let shell = app.state::<Arc<Shell>>();
    if shell.ui == UiMode::Deck || shell.tikety {
        return; // Deck / Tikety: nakładkę nagrywania pokazuje usługa systemd — nie dublujemy jej
    }
    let Some(w) = app.get_webview_window(RECORDER_LABEL) else {
        return;
    };
    if recorder_visible(state) {
        if !w.is_visible().unwrap_or(false) {
            place_recorder(&w);
            let _ = w.show();
        }
    } else {
        let _ = w.hide();
    }
}

/// Wyjście: zatrzymaj demona (dokończy kolejkę), potem zakończ aplikację.
fn quit<R: Runtime>(app: &AppHandle<R>) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    if shell.quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    info!("okno: wyjście");
    if shell.tikety {
        // B ma zawsze wychodzić: gdyby `app.exit` utknął (WebKit, demon), proces kończy się sam
        std::thread::spawn(|| {
            std::thread::sleep(TIKETY_EXIT_DEADLINE);
            warn!("tikety: wyjście nie zakończyło się w {TIKETY_EXIT_DEADLINE:?} — kończę proces");
            std::process::exit(0);
        });
    }
    for label in [MAIN_LABEL, RECORDER_LABEL] {
        if let Some(w) = app.get_webview_window(label) {
            let _ = w.hide();
        }
    }
    shell.shutdown.notify_one();
    let daemon = shell
        .daemon
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(h) = daemon {
            if tokio::time::timeout(QUIT_GRACE, h).await.is_err() {
                warn!("demon nie zakończył się w {QUIT_GRACE:?}");
            }
        }
        app.exit(0);
    });
}

fn build_tray<R: Runtime>(app: &tauri::App<R>) -> tauri::Result<()> {
    let toggle = MenuItem::with_id(app, "toggle", "Start/Stop nagrywania", true, None::<&str>)?;
    let open = MenuItem::with_id(app, "open", "Otwórz", true, None::<&str>)?;
    let exit = MenuItem::with_id(app, "quit", "Wyjdź", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&toggle, &open, &exit])?;
    let mut b = TrayIconBuilder::with_id("diktilo")
        .tooltip("Diktilo")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "toggle" => {
                let gui = app.state::<Arc<Shell>>().gui.clone();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = gui.toggle_recording().await {
                        warn!("tray Start/Stop: {e}");
                    }
                });
            }
            "open" => show_main(app),
            "quit" => quit(app),
            _ => {}
        });
    if let Some(icon) = app.default_window_icon() {
        b = b.icon(icon.clone());
    }
    b.build(app)?;
    Ok(())
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    // Pod gamescope (Gaming Mode na Decku) WebKitGTK z rendererem DMABUF pokazuje czarne
    // okno — ustawiamy tylko, jeśli użytkownik nie zdecydował inaczej.
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    let tikety_mode = tikety::mode_from(std::env::args().skip(1), |k| std::env::var(k).ok());
    let instance_dir = single_instance::default_dir().map(|d| if tikety_mode { d.join(tikety::INSTANCE_DIR) } else { d });
    let primary = match instance_dir.map(|d| single_instance::acquire(&d)) {
        Some(Ok(Instance::Secondary)) => {
            info!(tikety = tikety_mode, "diktilo-okno już działa — pokazuję istniejące okno");
            return ExitCode::SUCCESS;
        }
        Some(Ok(Instance::Primary(p))) => Some(p),
        Some(Err(e)) => {
            warn!("bez ochrony jednej instancji: {e}");
            None
        }
        None => {
            warn!("bez ochrony jednej instancji: brak katalogu stanu");
            None
        }
    };

    let core = match Core::from_env() {
        Ok(c) => Arc::new(c),
        Err(e) => {
            error!("rdzeń diktilo: {e}");
            return ExitCode::FAILURE;
        }
    };
    let gui = Arc::new(GuiCore::new(core.clone()));
    let shell = Arc::new(Shell {
        gui: gui.clone(),
        shutdown: Arc::new(tokio::sync::Notify::new()),
        daemon: Mutex::new(None),
        tray: AtomicBool::new(false),
        quitting: AtomicBool::new(false),
        ui: ui_mode_from_env(),
        tikety: tikety_mode,
    });
    let ui = shell.ui;
    info!(ui = ui.as_str(), tikety = tikety_mode, "tryb układu okna");

    let gui_invoke = gui.clone();
    let shell_setup = shell.clone();
    let mut builder = tauri::Builder::default();
    if tikety_mode {
        // tryb układu + przejście na tikety.html przed skryptami index.html
        builder = builder.plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("diktilo-ui")
                .js_init_script(tikety::init_script(ui.as_str()))
                .build(),
        );
    } else if ui == UiMode::Deck {
        // Skrypt startowy (WebKit user script) działa przed skryptami strony i nie podlega CSP;
        // plugin bez komend, więc nie potrzebuje uprawnień w capability.
        builder = builder.plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("diktilo-ui")
                .js_init_script(ui.init_script())
                .build(),
        );
    }
    let app = builder
        .invoke_handler(move |invoke| handle_invoke(&gui_invoke, invoke))
        .on_page_load(|w, payload| {
            if w.label() == MAIN_LABEL && matches!(payload.event(), tauri::webview::PageLoadEvent::Finished) {
                MAIN_LOADED.store(true, Ordering::SeqCst);
            }
        })
        .on_window_event(|w, ev| {
            if let WindowEvent::CloseRequested { api, .. } = ev {
                let app = w.app_handle();
                let has_tray = app.state::<Arc<Shell>>().tray.load(Ordering::SeqCst);
                if w.label() == MAIN_LABEL {
                    api.prevent_close();
                    if has_tray {
                        let _ = w.hide(); // chowa do traya
                    } else {
                        quit(app); // bez traya nie byłoby jak wrócić
                    }
                } else if w.label() == RECORDER_LABEL {
                    api.prevent_close();
                    let _ = w.hide();
                }
            }
        })
        .setup(move |app| {
            let shell = shell_setup;
            app.manage(shell.clone());
            let handle = app.handle().clone();

            if shell.ui == UiMode::Deck || shell.tikety {
                if let Some(w) = app.get_webview_window(MAIN_LABEL) {
                    if shell.tikety {
                        let _ = w.set_title("Tikety");
                    }
                    if shell.ui == UiMode::Deck {
                        // gamescope i tak daje okno na cały ekran; bez dekoracji nie ma paska tytułu
                        let _ = w.set_decorations(false);
                        if let Err(e) = w.set_fullscreen(true) {
                            warn!("tryb Deck: pełny ekran niedostępny: {e}");
                        }
                    } else {
                        // Tikety na pulpicie: rozmiar ekranu Decka, żeby układ był ten sam co na Decku
                        let _ = w.set_size(tauri::LogicalSize::new(1280.0, 800.0));
                    }
                }
            }

            // zdarzenia: subskrypcja PRZED startem demona (błędy startu też dochodzą)
            let rx = core.subscribe();
            let h = handle.clone();
            tauri::async_runtime::spawn(pump(shell.gui.clone(), rx, move |ev| {
                on_gui_event(&h, ev)
            }));

            let sd = shell.shutdown.clone();
            let g = shell.gui.clone();
            let h = handle.clone();
            let opts = BackendOptions {
                // Tikety nigdy nie uruchamiają demona: dyktuje usługa, okno zleca przez `ctl`
                interface_only: shell.tikety || interface_only_from_env(),
                manager: Arc::new(SystemdUser),
                // Tikety: dyktowanie zawsze do pliku (`start plik`), wynik wraca zdarzeniem `result`, nic się nie wkleja
                ui: if shell.tikety { UiMode::Deck } else { shell.ui },
                lock_dir: None,
            };
            info!(interface_only = opts.interface_only, "rola okna");
            let d = tauri::async_runtime::spawn(async move {
                let stop = async move { sd.notified().await };
                if let Err(e) = daemon::run_backend(g, opts, stop, move |ev| on_gui_event(&h, ev)).await {
                    error!("demon dyktowania: {e:#}");
                }
            });
            *shell.daemon.lock().unwrap_or_else(|e| e.into_inner()) = Some(d);

            if shell.tikety {
                info!("tikety: bez traya — B albo zamknięcie okna kończy aplikację");
            } else if !tray_wanted() {
                info!("tray wyłączony (gamescope albo DIKTILO_NO_TRAY) — zamknięcie okna kończy aplikację");
            } else if !appindicator_available() {
                warn!(
                    "brak {} — okno bez traya; zamknięcie okna kończy aplikację",
                    APPINDICATOR_LIBS.join(" / ")
                );
            } else {
                match build_tray(app) {
                    Ok(()) => shell.tray.store(true, Ordering::SeqCst),
                    Err(e) => warn!("tray niedostępny: {e}"),
                }
            }

            if let Some(p) = primary {
                let h = handle.clone();
                if let Err(e) = p.listen(move || show_main(&h)) {
                    warn!("nasłuch drugiej instancji: {e}");
                }
            }
            if shell.tikety {
                // strażnik: prośba UI (B / Wyjdź), brak pulsu UI, bezczynność → wyjście
                let h = handle.clone();
                let tk = shell.gui.tikety().clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(tikety::GUARD_EVERY).await;
                        if let Some(reason) = tk.should_exit() {
                            info!(?reason, "tikety: wyjście");
                            quit(&h);
                            return;
                        }
                    }
                });
                // ostatnia deska ratunku: przytrzymanie B czytane z pada, niezależnie od WebView i pętli zdarzeń
                if let Err(e) = tikety::spawn_b_hold_watch(|| std::process::exit(0)) {
                    warn!("tikety: bez awaryjnego wyjścia przez przytrzymanie B: {e}");
                }
            }
            // fidbek z oknem: demon zostawia plik oczekujący w katalogu stanu, a my pokazujemy formularz.
            // Proces uruchomiony dla fidbeku (plik już leży przy starcie) po formularzu się kończy,
            // żeby Steam wrócił do poprzedniej aplikacji. Aplikacja Tikety formularza nie pokazuje.
            if let Some(dir) = diktilo_core::paths::state_dir().filter(|_| !shell.tikety) {
                let h = handle.clone();
                let gate = shell.gui.fidbek_gate().clone();
                let started_for_fidbek = fidbek_window::pending_id(&dir).is_some();
                let mut watch = FidbekWatch::new(started_for_fidbek);
                let popup = shell.ui != UiMode::Deck;
                let mut b_watch = false;
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(FIDBEK_POLL).await;
                        if !MAIN_LOADED.load(Ordering::SeqCst) {
                            continue;
                        }
                        let id = fidbek_window::pending_id(&dir);
                        let action = watch.tick(id.as_deref(), gate.take_close());
                        FIDBEK_FORM_SHOWN.store(watch.is_shown(), Ordering::SeqCst);
                        match action {
                            FidbekAction::None => {}
                            FidbekAction::ShowForm => {
                                info!("okno: formularz fidbeku");
                                show_fidbek_form(&h, popup);
                                // wyjście, które nie zależy od WebView ani od Gamepad API: przytrzymanie B czytane z pada
                                // (czytniki startują dopiero przy pierwszym formularzu, nie w każdym oknie Diktilo)
                                if !b_watch {
                                    b_watch = true;
                                    let (d2, g2) = (dir.clone(), gate.clone());
                                    let spawned = tikety::spawn_b_hold_watch_repeat(move || {
                                        if !FIDBEK_FORM_SHOWN.load(Ordering::SeqCst) {
                                            return;
                                        }
                                        info!("fidbek: przytrzymano B — zamykam formularz");
                                        fidbek_window::close(&d2, &g2);
                                        if started_for_fidbek && !popup {
                                            // Deck, proces tylko dla fidbeku (tylko-interfejs, bez demona): gdyby pętla Tauri stała, i tak wychodzimy
                                            std::thread::spawn(|| {
                                                std::thread::sleep(TIKETY_EXIT_DEADLINE);
                                                std::process::exit(0);
                                            });
                                        }
                                    });
                                    if let Err(e) = spawned {
                                        warn!("fidbek: bez awaryjnego wyjścia przez przytrzymanie B: {e}");
                                    }
                                }
                            }
                            FidbekAction::Leave { exit: true } => {
                                info!("okno: koniec fidbeku — zamykam aplikację");
                                quit(&h);
                            }
                            FidbekAction::Leave { exit: false } => leave_fidbek_form(&h),
                        }
                    }
                });
            }
            info!(version = shell.gui.version(), "diktilo-okno gotowe");
            Ok(())
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(a) => a,
        Err(e) => {
            error!("nie udało się uruchomić okna diktilo: {e}");
            return ExitCode::FAILURE;
        }
    };
    app.run(|app, ev| {
        if let RunEvent::ExitRequested { api, code, .. } = ev {
            let quitting = app.state::<Arc<Shell>>().quitting.load(Ordering::SeqCst);
            if code.is_none() && !quitting {
                // np. zamknięto wszystkie okna inną drogą — najpierw zatrzymaj demona
                api.prevent_exit();
                quit(app);
            }
        }
    });
    ExitCode::SUCCESS
}
