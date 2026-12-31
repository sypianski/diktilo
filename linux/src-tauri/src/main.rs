// diktilo window (TASK-55): a thin Tauri v2 shell over `diktilo-tauri-glue`.
//
// - every `invoke` from the WebView → `GuiCore::dispatch` (names from `COMMANDS`; ACL from build.rs),
// - core events → `events::pump` → `emit(name, payload)` to both windows + show/hide the
//   recording panel (`recorder`) according to state,
// - the push-to-talk daemon (`daemon::run_backend` → `run_daemon_locked`) in the Tauri runtime, together with the window
//   buttons — or, in interface-only mode (`DIKTILO_INTERFACE_ONLY=1`) or when the daemon lock is taken,
//   the window as an interface to the `diktilo.service` service (TASK-65.1: state, "Uruchom usługę" (start the service) via systemd D-Bus,
//   recording through the bridge `ctl`, restart after a settings change — TASK-65.4),
// - tray (StatusNotifierItem) with a Start/Stop, Open, Quit menu — only when the appindicator
//   library is present and we are not under gamescope; without the tray, closing the window quits the app,
// - a single instance (`single_instance`): a second launch shows the window and exits,
// - Deck mode (TASK-65.5, `window::ui_mode`): under gamescope or with `DIKTILO_UI=deck` the main window
//   is fullscreen and undecorated, the UI gets `window.__DIKTILO_UI__ = "deck"` (a startup
//   script before the page scripts), and we do not show the `recorder` panel (the overlay is in the service),
// - the Tikety app (TASK-86, PC-013; `--tikety` or `DIKTILO_TIKETY=1`, the Steam shortcut "Tikety"): the same binary as a
//   separate process — its own single-instance lock, always interface-only (no daemon), no tray and no feedback
//   observer, page `tikety.html`. Exit: a UI request (B), the UI heartbeat / idleness guard and a B hold read
//   from the gamepad in Rust (`tikety::spawn_b_hold_watch`) — works even when the WebView is stuck.
// - the tiketilo window (TASK-13, PC-7; `--tiketilo`, `DIKTILO_TIKETILO=1` or a start without flags with a fresh handoff, when
//   `tiketilo_okno = true`): like Tikety (own lock, interface-only, no tray and no feedback), but instead of `tikety.html` the window
//   loads the tiketilo service page over the tailnet (address from the config), injects into it the window class/title and the text from the handoff file,
//   dictates with a View tap (Rust reads the gamepad, the result goes to the page via `dopiszTekst`) and exits on a B hold.
//   The remote page has IPC only to `tiketilo_wyjdz` (capability `tiketilo-remote`), and navigation is restricted to
//   the app's pages and the address from the config (`tiketilo::navigation`). No service = the local `tiketilo.html` page with retries.
// - feedback with a window as a popup (TASK-90): on the Deck the window is fullscreen anyway (gamescope), and the form card sits
//   on a dimmed screenshot of the app; on the desktop the main window shrinks to `FIDBEK_POPUP_SIZE` for the duration of the form,
//   centres itself and goes on top, then returns to its previous size. Leaving the form always: B/Escape in the UI,
//   a B hold read from the gamepad in Rust (`tikety::spawn_b_hold_watch_repeat`) and `Watch` (the note disappearing).

use std::ffi::CString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use diktilo_core::api::{Core, RecordingState};
use diktilo_core::tiketilo as tk_core;
use diktilo_tauri_glue::daemon::BackendOptions;
use diktilo_tauri_glue::events::{pump, recorder_visible};
use diktilo_tauri_glue::fidbek_window::{self, Action as FidbekAction, Watch as FidbekWatch};
use diktilo_tauri_glue::service::{interface_only_from_env, SystemdUser};
use diktilo_tauri_glue::single_instance::{self, Instance};
use diktilo_tauri_glue::tikety;
use diktilo_tauri_glue::tiketilo::{self, Nav};
use diktilo_tauri_glue::window::{
    is_gamescope, recorder_position, ui_mode_from_env, UiMode, MAIN_LABEL, RECORDER_BOTTOM_MARGIN,
    RECORDER_LABEL, RECORDER_SIZE,
};
use diktilo_tauri_glue::{daemon, GuiCore, GuiEvent, COMMANDS, REMOTE_COMMANDS};
use tauri::async_runtime::JoinHandle;
use tauri::ipc::{Invoke, InvokeBody, InvokeError};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, RunEvent, Runtime, WebviewWindow, WindowEvent};
use tracing::{error, info, warn};

/// How long to wait for the daemon queue to finish on exit (the daemon itself has a 30 s grace).
const QUIT_GRACE: Duration = Duration::from_secs(35);

/// How often the window peeks at the pending-feedback file (the file is a few hundred bytes).
const FIDBEK_POLL: Duration = Duration::from_millis(300);

/// After a request to exit the Tikety app the process ends after this time at the latest, even when the Tauri/WebKit
/// event loop is stuck (B must ALWAYS exit).
const TIKETY_EXIT_DEADLINE: Duration = Duration::from_secs(3);

/// Size of the feedback popup window on the desktop (logical px). On the Deck the window stays fullscreen.
const FIDBEK_POPUP_SIZE: (f64, f64) = (900.0, 640.0);

/// The feedback form is shown (set by the observer, read by the B-hold thread from the gamepad).
static FIDBEK_FORM_SHOWN: AtomicBool = AtomicBool::new(false);

/// Size and position of the main window from before the feedback popup (desktop) — restored after the form.
type Restore = (tauri::PhysicalSize<u32>, tauri::PhysicalPosition<i32>, bool);
static FIDBEK_RESTORE: Mutex<Option<Restore>> = Mutex::new(None);

/// The main window page has loaded (`on_page_load`): switching to the feedback form before this
/// moment would land on an empty page.
static MAIN_LOADED: AtomicBool = AtomicBool::new(false);

/// Tiketilo window settings: the page address and the state directory with the handoff file. Set once before Tauri starts,
/// because callbacks (`on_page_load`) may run ahead of `setup` and have no access to managed state.
struct TiketiloCfg {
    url: String,
    dir: Option<PathBuf>,
}
static TIKETILO: OnceLock<TiketiloCfg> = OnceLock::new();

/// The remote tiketilo page has finished loading (`Finished` on the address from the config): only then does dictation work
/// and does the window accept further handoffs.
static TIKETILO_REMOTE_LOADED: AtomicBool = AtomicBool::new(false);

/// The recording was commissioned by this window (View tap): only its live text and result go to the page — an old result
/// from `stato.json`, which the service may replay on connection, will not enter the field.
static TIKETILO_MY_REC: AtomicBool = AtomicBool::new(false);

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// Shell state (managed by Tauri).
struct Shell {
    gui: Arc<GuiCore>,
    shutdown: Arc<tokio::sync::Notify>,
    daemon: Mutex<Option<JoinHandle<()>>>,
    tray: AtomicBool,
    quitting: AtomicBool,
    /// Window layout mode (TASK-65.5); in Deck mode the recording panel is not shown.
    ui: UiMode,
    /// The process is the Tikety app (TASK-86): no recording panel, tray or feedback.
    tikety: bool,
    /// The process is the tiketilo window (TASK-13): like Tikety, but with the remote tiketilo service page.
    tiketilo: bool,
}

/// Libraries that `tray-icon` (libappindicator-sys) loads via dlopen. Without them
/// building the tray panics — we check beforehand and run without a tray.
const APPINDICATOR_LIBS: &[&str] = &["libayatana-appindicator3.so.1", "libappindicator3.so.1"];

fn appindicator_available() -> bool {
    APPINDICATOR_LIBS.iter().any(|name| {
        let Ok(c) = CString::new(*name) else {
            return false;
        };
        // SAFETY: dlopen/dlclose with a valid C string; the handle is closed right away.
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

/// The tray makes sense only with a StatusNotifierItem host (Plasma in Desktop mode). Under gamescope
/// (Gaming Mode) there is nowhere to show it — closing the window must then quit the app.
fn tray_wanted() -> bool {
    if std::env::var_os("DIKTILO_NO_TRAY").is_some() {
        return false;
    }
    !is_gamescope(|k| std::env::var(k).ok())
}

fn handle_invoke<R: Runtime>(gui: &Arc<GuiCore>, invoke: Invoke<R>) -> bool {
    let cmd = invoke.message.command().to_string();
    if !COMMANDS.contains(&cmd.as_str()) {
        return false; // "command not found" (the ACL rejects unknown ones anyway)
    }
    // we do not log arguments (the config carries API keys)
    tracing::debug!(cmd = %cmd, "komenda okna");
    // exit for the remote page: outside the ACL (the capability knows only the default host) we check that the call came from the address
    // from the config, and that it is the tiketilo window at all
    if REMOTE_COMMANDS.contains(&cmd.as_str()) {
        let caller = invoke.message.webview_ref().url().map(|u| u.to_string()).unwrap_or_default();
        let allowed = TIKETILO.get().is_some_and(|t| tiketilo::remote_caller_allowed(&caller, &t.url));
        if !allowed {
            warn!(cmd = %cmd, "komenda zdalna odrzucona: wywołanie spoza adresu tiketilo");
            invoke.resolver.reject("komenda dostępna tylko dla strony tiketilo");
            return true;
        }
    }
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

/// Feedback with a window: switches the main window to the form (`fidbek.html`) and gives it focus. The main window
/// is the same one Steam has already put on top (the "Diktilo" shortcut), so focus under gamescope
/// does not depend on a new window.
///
/// Popup (TASK-90): on the desktop (`popup = true`) the window shrinks for the duration of the form, centres on the screen
/// and goes on top; on the Deck it stays fullscreen (gamescope shows the focused app across the whole screen anyway),
/// and the popup impression is given by a card on a dimmed screenshot (`ui/css/fidbek.css`).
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

/// After the form we return to the normal window view (on the desktop also to the size and position from before the popup;
/// a window that was hidden in the tray hides again).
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

/// Runs a script in the main window (an error = the window is already closed, nothing to do).
fn eval_main<R: Runtime>(app: &AppHandle<R>, js: &str) {
    if let Some(w) = app.get_webview_window(MAIN_LABEL) {
        let _ = w.eval(js);
    }
}

/// The tiketilo window: dictation with a View tap. Recording in progress → stop; transcribing → nothing; otherwise start (`start plik`,
/// because `ui = Deck`: nothing is pasted, the result comes back as a `result` event). The same path as Tikety, only triggered from the gamepad in Rust,
/// because the remote page has no IPC beyond exit.
async fn tiketilo_toggle_dictation(gui: Arc<GuiCore>) {
    let cmd = match gui.state() {
        RecordingState::Recording => "stop_recording",
        RecordingState::Processing => return,
        _ => {
            TIKETILO_MY_REC.store(true, Ordering::SeqCst);
            "start_recording"
        }
    };
    if let Err(e) = gui.dispatch(cmd, serde_json::Value::Null).await {
        warn!(cmd, "tiketilo: dyktowanie: {e}");
        if cmd == "start_recording" {
            TIKETILO_MY_REC.store(false, Ordering::SeqCst);
        }
    }
}

/// Core events → the tiketilo page: live text as a preview (`dopiszTekst(text, true)`), the result as the final text.
/// Only for a recording commissioned by this window ([`TIKETILO_MY_REC`]). The dictation content does not go to the log.
fn tiketilo_forward<R: Runtime>(app: &AppHandle<R>, ev: &GuiEvent) {
    if !TIKETILO_MY_REC.load(Ordering::SeqCst) || !TIKETILO_REMOTE_LOADED.load(Ordering::SeqCst) {
        return;
    }
    let text = |key: &str| ev.payload.get(key).and_then(|v| v.as_str()).unwrap_or("").to_owned();
    let js = match ev.name {
        "live_text" => tiketilo::dictation_script(&text("text"), true),
        "result" => {
            TIKETILO_MY_REC.store(false, Ordering::SeqCst);
            tiketilo::dictation_script(&text("final"), false)
        }
        "error" => {
            // transcription error: remove the preview of the utterance in progress
            TIKETILO_MY_REC.store(false, Ordering::SeqCst);
            tiketilo::dictation_script("", false)
        }
        _ => return,
    };
    eval_main(app, &js);
}

/// Remote page loaded: hands it the window class and title and the dictated text from the handoff file (the file disappears).
fn tiketilo_deliver_handoff<R: Runtime>(w: &tauri::Webview<R>, cfg: &TiketiloCfg) {
    let Some(dir) = cfg.dir.as_deref() else { return };
    if let Some(h) = tk_core::take_handoff(dir, now_secs()) {
        info!(?h, "tiketilo: przekazuję stronie okno z fokusem i tekst");
        if let Err(e) = w.eval(tiketilo::handoff_script(&h)) {
            warn!("tiketilo: nie udało się przekazać danych stronie: {e}");
        }
    }
}

/// Connecting to the tiketilo page and retrying. First a service probe (the local `tiketilo.html` page shows "Łączę…" (Connecting…) or an
/// error with the attempt number), then navigation to the remote page and waiting for it to load; when it does not load, we return
/// to the local page and keep trying (instead of a blank screen). After loading the window watches for new handoffs:
/// another note from a different app, while this window hangs in the background, reloads the page.
async fn tiketilo_connect<R: Runtime>(app: AppHandle<R>, url: String, dir: Option<PathBuf>) {
    let host = tiketilo::host_of(&url);
    let Ok(remote) = url.parse::<tauri::Url>() else {
        error!("tiketilo: zły adres strony w configu");
        eval_main(&app, &tiketilo::status_script("blad", 1, "zły adres strony tiketilo w configu", &host));
        return;
    };
    let local = app
        .get_webview_window(MAIN_LABEL)
        .and_then(|w| w.url().ok())
        .and_then(|u| u.join(tiketilo::PAGE).ok())
        .or_else(|| "tauri://localhost/tiketilo.html".parse().ok());
    let navigate = |to: Option<&tauri::Url>| {
        if let (Some(w), Some(to)) = (app.get_webview_window(MAIN_LABEL), to) {
            if let Err(e) = w.navigate(to.clone()) {
                warn!("tiketilo: nawigacja: {e}");
            }
        }
    };
    let mut attempt = 0u32;
    loop {
        if TIKETILO_REMOTE_LOADED.load(Ordering::SeqCst) {
            tokio::time::sleep(tiketilo::HANDOFF_POLL).await;
            let pending = dir.as_deref().is_some_and(|d| tk_core::handoff_pending(d, now_secs()));
            if !pending {
                continue;
            }
            info!("tiketilo: nowe przekazanie — ładuję stronę od nowa");
            attempt = 0;
        }
        attempt += 1;
        eval_main(&app, &tiketilo::status_script("laczenie", attempt, "", &host));
        match tk_core::probe(&url).await {
            Ok(()) => {
                TIKETILO_REMOTE_LOADED.store(false, Ordering::SeqCst);
                navigate(Some(&remote));
                let deadline = Instant::now() + tiketilo::REMOTE_LOAD_TIMEOUT;
                while Instant::now() < deadline && !TIKETILO_REMOTE_LOADED.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                if TIKETILO_REMOTE_LOADED.load(Ordering::SeqCst) {
                    info!(proba = attempt, "tiketilo: strona załadowana");
                    continue;
                }
                warn!("tiketilo: strona nie załadowała się w {:?} — wracam na ekran błędu", tiketilo::REMOTE_LOAD_TIMEOUT);
                navigate(local.as_ref());
                tokio::time::sleep(Duration::from_secs(1)).await;
                eval_main(&app, &tiketilo::status_script("blad", attempt, "strona tiketilo nie załadowała się", &host));
            }
            Err(why) => {
                info!(proba = attempt, "tiketilo: usługa nie odpowiada: {why}");
                eval_main(&app, &tiketilo::status_script("blad", attempt, &why, &host));
            }
        }
        tokio::time::sleep(tiketilo::RETRY_EVERY).await;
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
        // Wayland may ignore the position (the compositor decides) — the panel is then an ordinary window.
        let _ = w.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

fn on_gui_event<R: Runtime>(app: &AppHandle<R>, ev: GuiEvent) {
    if let Err(e) = app.emit(ev.name, &ev.payload) {
        warn!("emit {}: {e}", ev.name);
    }
    let shell = app.state::<Arc<Shell>>();
    if shell.tiketilo {
        tiketilo_forward(app, &ev); // live text and the result of our dictation go to the tiketilo page (events other than `state`)
    }
    let Some(state) = ev.state() else { return };
    if shell.ui == UiMode::Deck || shell.tikety || shell.tiketilo {
        return; // Deck / Tikety / tiketilo: the recording overlay is shown by the systemd service — we do not duplicate it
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

/// Exit: stop the daemon (it finishes the queue), then quit the app.
fn quit<R: Runtime>(app: &AppHandle<R>) {
    let shell = app.state::<Arc<Shell>>().inner().clone();
    if shell.quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    info!("okno: wyjście");
    if shell.tikety || shell.tiketilo {
        // B must always exit: should `app.exit` get stuck (WebKit, daemon), the process ends on its own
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

    // Under gamescope (Gaming Mode on the Deck) WebKitGTK with the DMABUF renderer shows a black
    // window — we set this only if the user has not decided otherwise.
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    let tikety_mode = tikety::mode_from(args.iter().cloned(), |k| std::env::var(k).ok());
    // the tiketilo window (TASK-13): flag/env or — with `tiketilo_okno = true` — a start without flags with a fresh handoff from the daemon
    // (the Steam shortcut "Diktilo" opened via `fidbek_okno_cmd` carries no arguments). Tikety takes precedence.
    let boot_cfg = diktilo_core::config::Config::load().unwrap_or_default();
    let state_dir = diktilo_core::paths::state_dir();
    let handoff_pending = state_dir.as_deref().is_some_and(|d| tk_core::handoff_pending(d, now_secs()));
    let tiketilo_mode = !tikety_mode
        && tk_core::mode_from(args.iter().cloned(), |k| std::env::var(k).ok(), boot_cfg.tiketilo_okno, handoff_pending);
    let tiketilo_url = boot_cfg.tiketilo_url_or_default();
    if tiketilo_mode {
        let _ = TIKETILO.set(TiketiloCfg { url: tiketilo_url.clone(), dir: state_dir.clone() });
    }
    let instance_dir = single_instance::default_dir().map(|d| {
        if tikety_mode {
            d.join(tikety::INSTANCE_DIR)
        } else if tiketilo_mode {
            d.join(tk_core::INSTANCE_DIR)
        } else {
            d
        }
    });
    let primary = match instance_dir.map(|d| single_instance::acquire(&d)) {
        Some(Ok(Instance::Secondary)) => {
            info!(tikety = tikety_mode, tiketilo = tiketilo_mode, "diktilo-okno już działa — pokazuję istniejące okno");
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
        tiketilo: tiketilo_mode,
    });
    let ui = shell.ui;
    info!(ui = ui.as_str(), tikety = tikety_mode, tiketilo = tiketilo_mode, "tryb układu okna");

    let gui_invoke = gui.clone();
    let shell_setup = shell.clone();
    let mut builder = tauri::Builder::default();
    if tikety_mode {
        // layout mode + switch to tikety.html before the index.html scripts
        builder = builder.plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("diktilo-ui")
                .js_init_script(tikety::init_script(ui.as_str()))
                .build(),
        );
    } else if tiketilo_mode {
        // startup script (locally: switch to tiketilo.html; remotely: window.tiketilo.wyjdz) and the navigation allow-list:
        // the window will not go anywhere beyond the app's pages and the address from the config
        let allowed = tiketilo_url.clone();
        builder = builder.plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("diktilo-ui")
                .js_init_script(tiketilo::init_script(ui.as_str()))
                .on_navigation(move |webview, url| match tiketilo::navigation(url.as_str(), &allowed) {
                    Nav::Allow => true,
                    Nav::Exit => {
                        info!("tiketilo: strona poprosiła o wyjście (nawigacja zapasowa)");
                        quit(webview.app_handle());
                        false
                    }
                    Nav::Block => {
                        warn!(scheme = url.scheme(), host = url.host_str().unwrap_or(""), "tiketilo: zablokowano nawigację poza dozwolony adres");
                        false
                    }
                })
                .build(),
        );
    } else if ui == UiMode::Deck {
        // The startup script (a WebKit user script) runs before the page scripts and is not subject to CSP;
        // the plugin has no commands, so it needs no permissions in the capability.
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
                if let Some(cfg) = TIKETILO.get() {
                    if tk_core::same_origin(&cfg.url, payload.url().as_str()) {
                        // remote tiketilo page ready: hand it the window class/title and the text, then unblock dictation
                        tiketilo_deliver_handoff(w, cfg);
                        TIKETILO_REMOTE_LOADED.store(true, Ordering::SeqCst);
                    }
                }
            }
        })
        .on_window_event(|w, ev| {
            if let WindowEvent::CloseRequested { api, .. } = ev {
                let app = w.app_handle();
                let has_tray = app.state::<Arc<Shell>>().tray.load(Ordering::SeqCst);
                if w.label() == MAIN_LABEL {
                    api.prevent_close();
                    if has_tray {
                        let _ = w.hide(); // hides to the tray
                    } else {
                        quit(app); // without the tray there would be no way back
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

            if shell.ui == UiMode::Deck || shell.tikety || shell.tiketilo {
                if let Some(w) = app.get_webview_window(MAIN_LABEL) {
                    if shell.tikety {
                        let _ = w.set_title("Tikety");
                    } else if shell.tiketilo {
                        let _ = w.set_title("Tiketilo");
                    }
                    if shell.ui == UiMode::Deck {
                        // gamescope gives a fullscreen window anyway; without decorations there is no title bar
                        let _ = w.set_decorations(false);
                        if let Err(e) = w.set_fullscreen(true) {
                            warn!("tryb Deck: pełny ekran niedostępny: {e}");
                        }
                    } else {
                        // Tikety / tiketilo on the desktop: the Deck's screen size, so the layout is the same as on the Deck
                        let _ = w.set_size(tauri::LogicalSize::new(1280.0, 800.0));
                    }
                }
            }

            // events: subscription BEFORE the daemon starts (start errors arrive too)
            let rx = core.subscribe();
            let h = handle.clone();
            tauri::async_runtime::spawn(pump(shell.gui.clone(), rx, move |ev| {
                on_gui_event(&h, ev)
            }));

            let sd = shell.shutdown.clone();
            let g = shell.gui.clone();
            let h = handle.clone();
            let opts = BackendOptions {
                // Tikety and tiketilo never start the daemon: the service dictates, the window commissions it via `ctl`
                interface_only: shell.tikety || shell.tiketilo || interface_only_from_env(),
                manager: Arc::new(SystemdUser),
                // Tikety: dictation always to a file (`start plik`), the result comes back as a `result` event, nothing is pasted
                ui: if shell.tikety || shell.tiketilo { UiMode::Deck } else { shell.ui },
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

            if shell.tikety || shell.tiketilo {
                info!("tikety/tiketilo: bez traya — B albo zamknięcie okna kończy aplikację");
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
            if shell.tikety || shell.tiketilo {
                // guard: UI request (B / Quit), no UI heartbeat, idleness → exit
                let h = handle.clone();
                let tk = shell.gui.tikety().clone();
                let own_pulse = shell.tiketilo; // the remote page sends no heartbeats: the shell itself confirms it is alive
                tauri::async_runtime::spawn(async move {
                    loop {
                        tokio::time::sleep(tikety::GUARD_EVERY).await;
                        if own_pulse {
                            tk.pulse(false);
                        }
                        if let Some(reason) = tk.should_exit() {
                            info!(?reason, "tikety: wyjście");
                            quit(&h);
                            return;
                        }
                    }
                });
                // last resort: a B hold read from the gamepad, independent of the WebView and the event loop
                if shell.tiketilo {
                    // tiketilo: the same gamepad reader also handles dictation (View tap) and confirms user activity
                    let gui = shell.gui.clone();
                    let tk = shell.gui.tikety().clone();
                    let dictate = move || {
                        if !TIKETILO_REMOTE_LOADED.load(Ordering::SeqCst) {
                            return; // the page has not loaded yet: nowhere to put the text
                        }
                        tauri::async_runtime::spawn(tiketilo_toggle_dictation(gui.clone()));
                    };
                    if let Err(e) = tiketilo::spawn_pad_watch(|| std::process::exit(0), dictate, move || tk.pulse(true)) {
                        warn!("tiketilo: bez czytnika pada (wyjście B, dyktowanie View): {e}");
                    }
                    if let Some(cfg) = TIKETILO.get() {
                        tauri::async_runtime::spawn(tiketilo_connect(handle.clone(), cfg.url.clone(), cfg.dir.clone()));
                    }
                } else if let Err(e) = tikety::spawn_b_hold_watch(|| std::process::exit(0)) {
                    warn!("tikety: bez awaryjnego wyjścia przez przytrzymanie B: {e}");
                }
            }
            // feedback with a window: the daemon leaves a pending file in the state directory, and we show the form.
            // A process started for feedback (the file already there at startup) ends after the form,
            // so that Steam returns to the previous app. The Tikety app does not show the form.
            if let Some(dir) = diktilo_core::paths::state_dir().filter(|_| !shell.tikety && !shell.tiketilo) {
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
                                // an exit that depends neither on the WebView nor on the Gamepad API: a B hold read from the gamepad
                                // (the readers start only at the first form, not in every Diktilo window)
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
                                            // Deck, a process only for feedback (interface-only, no daemon): should the Tauri loop be stuck, we exit anyway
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
                // e.g. all windows closed by another route — first stop the daemon
                api.prevent_exit();
                quit(app);
            }
        }
    });
    ExitCode::SUCCESS
}
