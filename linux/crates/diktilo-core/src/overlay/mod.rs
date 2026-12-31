//! State overlay of dictation on the Steam Deck screen in Gaming mode (gamescope).
//!
//! In Gaming mode there are no desktop notifications, and sound can be inaudible (a Bluetooth
//! speaker), so a pill is drawn at the top of the screen like the "Notch" panel from the Mac client:
//! a state dot with a counter, a sound wave reacting to the voice and — right while speaking —
//! the transcription text (up to three lines), and after the result the finished text for a moment longer.
//!
//! * [`model`] — core events → state (pure logic),
//! * [`render`] — state → pixel buffer (`tiny-skia` + `ab_glyph`, Alegreya Sans font),
//! * [`x11`] — a window with `GAMESCOPE_EXTERNAL_OVERLAY` and `PutImage`,
//! * [`anchor`] + [`herdr`] — in Konsole with Herdr the pill sits exactly on the Claude Code
//!   text field (terminal grid + the Herdr layout from the VPS over SSH).
//!
//! All in a separate thread that reads the same event stream as the `stato.json` bridge.
//! No display = retry every [`RECONNECT`], never an error.

pub mod anchor;
pub mod herdr;
pub mod model;
pub mod render;
pub mod theme;
pub mod x11;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use tokio::sync::broadcast::{error::TryRecvError, Receiver};

use crate::api::Event;
use crate::focus;
use anchor::Field;
use model::{Model, Note};
use render::Renderer;
use theme::ThemeBook;

/// File with custom colours next to `config.toml` (see [`theme`]).
const THEME_FILE: &str = "kolory.toml";

/// Steam's display in gamescope (separate from the app's `:1`).
pub const DEFAULT_DISPLAY: &str = ":0";
/// Frame interval while the pill is visible (~20/s: as many as `Level` events).
const FRAME: Duration = Duration::from_millis(50);
/// Event-check interval when nothing is visible.
const IDLE: Duration = Duration::from_millis(100);
const RECONNECT: Duration = Duration::from_secs(2);
/// After the window is mapped gamescope needs a moment before it shows the first frame
/// (verified with a prototype on the Deck) — the first frames are drawn again anyway.
const MAP_SETTLE: Duration = Duration::from_millis(300);
/// Upper bound of `overlay_map_settle_ms` (longer makes no sense — the overlay would appear too late).
const MAP_SETTLE_MAX_MS: u64 = 1000;
/// Interval between repeats of the empty frame while hiding the pill.
const CLEAR_SETTLE: Duration = Duration::from_millis(80);
/// Interval between loop turns while waiting for the Herdr layout.
const POLL_WHILE_WAITING: Duration = Duration::from_millis(10);
/// How long in Konsole we draw nothing while waiting for the Herdr layout (SSH ~0.4 s, and ssh gives up
/// after `ConnectTimeout` = 2 s, so we wait slightly longer than it); after that time, a plain pill.
/// Without this the pill would flash at the top of the screen before the field appears.
const FIELD_WAIT: Duration = Duration::from_millis(2500);

/// Interval between field checks during recording (counted from the end of the previous check;
/// a check is xdotool + a query to Herdr over a live session, ~0.1–0.3 s).
const RECHECK: Duration = Duration::from_millis(300);

/// Interval between focus checks during a recording that started over a window silencing the pill.
const FOCUS_CHECK: Duration = Duration::from_secs(1);

/// Result of a field check during recording: does the overlay still stand where the field is.
#[derive(Debug, Clone, PartialEq)]
enum Recheck {
    /// The field is in the same place.
    Same,
    /// The field is elsewhere (different window or font size, the field grew), but read reliably.
    Moved(Probed),
    /// No certainty: another app has focus (`class`), Herdr without a field or without an answer,
    /// unreadable grid. The overlay returns to a plain pill.
    Lost { class: Option<String> },
}

/// Settings for fitting to the text field in Herdr (from the config: `overlay_herdr_*`).
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// SSH host with Herdr (e.g. `my-server`); `None` = always a plain pill at the top.
    pub herdr_host: Option<String>,
    /// Offset of the Herdr chrome in cells (columns, rows); `None` = from the size difference.
    pub chrome: Option<[u32; 2]>,
    /// Correction of the terminal grid's top-left corner relative to the window (pixels).
    pub grid_origin: Option<[i32; 2]>,
    /// How long to wait after the overlay window is mapped before the first frame appears (ms); `None` =
    /// [`MAP_SETTLE`]. Too short → the first frame may be lost and the overlay is not seen.
    pub map_settle_ms: Option<u64>,
}

/// Text field in screen pixels together with the text already in it.
#[derive(Debug, Clone, PartialEq)]
pub struct Probed {
    pub field: Field,
    /// Rows typed by the user before recording (see [`herdr::typed_text`]).
    pub typed: Vec<String>,
}

/// Determines the text field for the focused window; runs in a separate thread (SSH takes a while).
type Anchorer = Arc<dyn Fn() -> Option<Probed> + Send + Sync>;

/// Starts the overlay thread. Ends when the event channel (or the process) closes.
pub fn spawn(display: &str, rx: Receiver<Event>) {
    spawn_with(display, rx, Options::default())
}

/// Like [`spawn`], with fitting to Herdr according to `opts`.
pub fn spawn_with(display: &str, rx: Receiver<Event>, opts: Options) {
    spawn_with_notes(display, rx, opts, None);
}

/// Like [`spawn_with`], with a channel of feedback-panel messages (see [`Note`]). The panel is drawn
/// instead of the pill, in every app (without probing the field in Herdr).
pub fn spawn_with_notes(display: &str, rx: Receiver<Event>, opts: Options, notes: Option<mpsc::Receiver<Note>>) {
    let display = display.to_owned();
    let _ = std::thread::Builder::new()
        .name("diktilo-overlay".into())
        .spawn(move || {
            let book = ThemeBook::load(&theme_path());
            let focused = || focus::focused_app_class_with(&focus::SystemRunner);
            // terminal colours from the scheme Konsole has now, not from a hard-coded table
            let terminal = || theme::live_terminal_theme(&focus::SystemRunner, focus::APP_DISPLAY);
            let slot: Arc<herdr::SessionSlot> = Arc::default();
            if let Some(host) = opts.herdr_host.clone() {
                // Herdr session opened in advance: the first recording does not wait for the connection
                let slot = slot.clone();
                let _ = std::thread::Builder::new().name("diktilo-overlay-warm".into()).spawn(move || {
                    let t = Instant::now();
                    if herdr::warm(&slot, &host) {
                        tracing::info!("nakładka: sesja z Herdrem gotowa po {} ms", t.elapsed().as_millis());
                    }
                });
            }
            let map_settle = opts
                .map_settle_ms
                .map_or(MAP_SETTLE, |ms| Duration::from_millis(ms.min(MAP_SETTLE_MAX_MS)));
            let anchorer: Option<Anchorer> = opts.herdr_host.clone().map(|host| {
                let rewarming = Arc::new(AtomicBool::new(false));
                Arc::new(move || {
                    let probed = probe_field(&focus::SystemRunner, &host, &opts, Some(&slot));
                    // the session died on this query: we open a new one right away in the background, not only
                    // at the next recording (which would pay for the connection ~0.5–1.6 s)
                    if !herdr::session_ready(&slot) && !rewarming.swap(true, Ordering::AcqRel) {
                        let (slot, host, rewarming) = (slot.clone(), host.clone(), rewarming.clone());
                        let _ = std::thread::Builder::new().name("diktilo-overlay-warm".into()).spawn(move || {
                            let t = Instant::now();
                            if herdr::warm(&slot, &host) {
                                tracing::info!("nakładka: sesja z Herdrem otwarta ponownie po {} ms", t.elapsed().as_millis());
                            }
                            rewarming.store(false, Ordering::Release);
                        });
                    }
                    probed
                }) as Anchorer
            });
            worker(&display, rx, notes, &book, &focused, &terminal, anchorer, map_settle)
        });
}

/// Focused window's grid + Herdr layout → the field rectangle in screen pixels.
/// `None` = it is not Herdr with a `❯` field or something failed (then a plain pill).
pub fn probe_field(
    runner: &dyn focus::CommandRunner,
    host: &str,
    opts: &Options,
    session: Option<&herdr::SessionSlot>,
) -> Option<Probed> {
    let t0 = Instant::now();
    let Some(grid) = anchor::probe_grid(runner, focus::APP_DISPLAY, opts.grid_origin) else {
        tracing::info!("nakładka: nie odczytałem siatki terminala (okno z fokusem bez pty Konsole?)");
        return None;
    };
    let grid_ms = t0.elapsed().as_millis();
    let t1 = Instant::now();
    let layout = match session {
        Some(slot) => herdr::query_fast(runner, slot, host),
        None => herdr::query(runner, host),
    };
    tracing::info!("nakładka: sonda — siatka {grid_ms} ms, zapytanie do Herdra {} ms", t1.elapsed().as_millis());
    let Some(layout) = layout else {
        tracing::info!("nakładka: Herdr na {host} nie odpowiedział (ssh albo nieczytelna odpowiedź)");
        return None;
    };
    let Some(input) = layout.input else {
        tracing::info!("nakładka: w pane'ie Herdra z fokusem nie ma pola `❯` (inny panel albo okno dialogowe)");
        return None;
    };
    let field = anchor::field_for(&grid, layout.pane, layout.area, input, opts.chrome);
    // no `layout:?` — it contains text typed by the user, and the log is no place for it
    tracing::debug!(
        "nakładka: siatka {grid:?}, pane {:?}, pole {field:?}, wpisanych wierszy: {}",
        layout.pane,
        layout.typed.len()
    );
    field.map(|field| Probed { field, typed: layout.typed })
}

/// Field check during recording. First a cheap focus check (an app other than the
/// terminal → immediately [`Recheck::Lost`], without asking Herdr), then a full probe as at start.
/// Probe result: the same place → [`Recheck::Same`], a different one → [`Recheck::Moved`], none → `Lost`.
fn recheck(focused: &dyn Fn() -> Option<String>, probe: &dyn Fn() -> Option<Probed>, current: &Field) -> Recheck {
    let class = focused();
    if class.as_deref() != Some("konsole") {
        return Recheck::Lost { class };
    }
    match probe() {
        Some(p) if p.field.same_place(current) => Recheck::Same,
        Some(p) => Recheck::Moved(p),
        None => Recheck::Lost { class },
    }
}

/// Applies the check result to the model. `Lost` drops the field and picks colours for the app that now
/// has focus (in the terminal the live Konsole theme, e.g. Tokyo Night), and windows that show
/// the recording state themselves get a muted pill, as at start. After the recording/processing phase it does nothing.
fn apply_recheck(
    model: &mut Model,
    verdict: Recheck,
    book: &ThemeBook,
    terminal: &dyn Fn() -> Option<theme::Theme>,
) {
    if !model.tracks_field() {
        return;
    }
    match verdict {
        Recheck::Same => {}
        Recheck::Moved(p) => {
            tracing::info!("nakładka: pole zmieniło miejsce, przesuwam");
            model.field = Some(p.field);
            model.typed = p.typed;
        }
        Recheck::Lost { class } => {
            tracing::info!("nakładka: pole niepewne (okno z fokusem: {class:?}), wracam do pigułki");
            model.drop_field();
            model.theme = book.for_class_live(class.as_deref(), terminal);
            model.suppressed = Model::is_own_window(class.as_deref());
            model.follow_focus |= model.suppressed;
        }
    }
}

/// Applies the class of the window that has focus now (`None` = unknown) to a recording whose pill was silenced
/// (TASK-99): the window that ordered the recording lost focus or is gone, and the microphone is still on.
fn apply_focus(
    model: &mut Model,
    class: Option<String>,
    book: &ThemeBook,
    terminal: &dyn Fn() -> Option<theme::Theme>,
) {
    if model.focus_changed(class.as_deref()) && !model.suppressed {
        tracing::info!("nakładka: fokus ma inne okno ({class:?}), pokazuję pigułkę");
        model.theme = book.for_class_live(class.as_deref(), terminal);
    }
}

fn theme_path() -> std::path::PathBuf {
    crate::config::config_path()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(THEME_FILE)))
        .unwrap_or_else(|| THEME_FILE.into())
}

/// Whether to hold off drawing because the field query from `since` is still running (and has not exceeded
/// [`FIELD_WAIT`]).
fn waiting_for_field(since: Option<Instant>, now: Instant) -> bool {
    since.is_some_and(|t| now.saturating_duration_since(t) < FIELD_WAIT)
}

/// `focused` returns the class of the focused window, `terminal` the theme from the current Konsole scheme
/// (substituted in the test, without X and D-Bus).
#[allow(clippy::too_many_arguments)]
fn worker(
    disp: &str,
    mut rx: Receiver<Event>,
    notes: Option<mpsc::Receiver<Note>>,
    book: &ThemeBook,
    focused: &dyn Fn() -> Option<String>,
    terminal: &dyn Fn() -> Option<theme::Theme>,
    anchorer: Option<Anchorer>,
    map_settle: Duration,
) {
    let Some(mut renderer) = Renderer::new() else {
        tracing::warn!("nakładka: nie udało się wczytać czcionki");
        return;
    };
    let mut model = Model::new(Instant::now());
    let mut win: Option<x11::Window> = None;
    let mut next_connect = Instant::now();
    let mut warned = false;
    let mut pending: Option<(mpsc::Receiver<Option<Probed>>, Instant)> = None;
    // field check during recording: a background task and the deadline of the next one
    let mut checking: Option<mpsc::Receiver<Recheck>> = None;
    let mut next_recheck = Instant::now();
    // the same for the focus, while the pill is (or was) silenced
    let mut focus_check: Option<mpsc::Receiver<Option<String>>> = None;
    let mut next_focus_check = Instant::now();
    loop {
        let now = Instant::now();
        // messages before events: the feedback panel announces the recording before it starts
        if let Some(n) = &notes {
            while let Ok(note) = n.try_recv() {
                model.apply_note(&note, now);
            }
        }
        loop {
            match rx.try_recv() {
                Ok(ev) => {
                    let starts = Model::starts_recording(&ev);
                    // with the feedback panel colours and the Herdr field are unnecessary (the panel has its own look)
                    let started = (starts && model.note.is_none()).then(|| {
                        // the text goes to the window that has focus now — adapt the colours to it
                        let class = focused();
                        model.theme = book.for_class_live(class.as_deref(), terminal);
                        tracing::debug!("nakładka: okno z fokusem {class:?}");
                        class
                    });
                    model.apply(&ev, now);
                    if starts {
                        // the Diktilo window shows live text itself (the form field) — the pill would cover it
                        model.suppressed = started.as_ref().is_some_and(|c| Model::is_own_window(c.as_deref()));
                        model.follow_focus = model.suppressed;
                        focus_check = None;
                        next_focus_check = now + FOCUS_CHECK;
                    }
                    if starts {
                        // a late check of the previous recording has no right to move the new field
                        checking = None;
                    }
                    if starts && started.is_none() {
                        pending = None;
                    }
                    if let Some(class) = started {
                        // new recording: drop the late answer of the previous one; in Konsole
                        // ask for the text field (SSH to Herdr takes a while, so in the background)
                        pending = None;
                        if let (Some(a), Some("konsole")) = (&anchorer, class.as_deref()) {
                            let (tx, rx) = mpsc::channel();
                            let a = a.clone();
                            let _ = std::thread::Builder::new()
                                .name("diktilo-overlay-herdr".into())
                                .spawn(move || {
                                    let _ = tx.send(a());
                                });
                            pending = Some((rx, now));
                        }
                    }
                }
                Err(TryRecvError::Lagged(_)) => continue,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Closed) => {
                    if let Some(w) = win.take() {
                        w.close();
                    }
                    return;
                }
            }
        }
        if let Some((rx, since)) = &pending {
            match rx.try_recv() {
                Ok(probed) => {
                    tracing::info!(
                        "nakładka: odpowiedź Herdra po {} ms — {}",
                        now.saturating_duration_since(*since).as_millis(),
                        if probed.is_some() { "pole" } else { "brak pola, zwykła pigułka" }
                    );
                    if model.visible() {
                        let (field, typed) = probed.map(|p| (Some(p.field), p.typed)).unwrap_or_default();
                        model.field = field;
                        model.typed = typed;
                        next_recheck = now + RECHECK;
                    }
                    pending = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => pending = None,
            }
        }
        // the field determined at start may stop fitting (app switch, resize of the
        // terminal, screen, a panel in Herdr): we check it in the background every [`RECHECK`], and when in doubt
        // return to a plain pill
        if let Some(rx) = &checking {
            match rx.try_recv() {
                Ok(verdict) => {
                    apply_recheck(&mut model, verdict, book, terminal);
                    checking = None;
                    next_recheck = now + RECHECK;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    checking = None;
                    next_recheck = now + RECHECK;
                }
            }
        } else if now >= next_recheck && model.note.is_none() && model.review.is_none() && model.tracks_field() {
            if let (Some(a), Some(current)) = (&anchorer, model.field) {
                let (tx, rx) = mpsc::channel();
                let a = a.clone();
                let _ = std::thread::Builder::new().name("diktilo-overlay-recheck".into()).spawn(move || {
                    let focused = || focus::focused_app_class_with(&focus::SystemRunner);
                    let _ = tx.send(recheck(&focused, &|| a(), &current));
                });
                checking = Some(rx);
            }
        }
        if let Some(rx) = &focus_check {
            match rx.try_recv() {
                Ok(class) => {
                    apply_focus(&mut model, class, book, terminal);
                    focus_check = None;
                    next_focus_check = now + FOCUS_CHECK;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    focus_check = None;
                    next_focus_check = now + FOCUS_CHECK;
                }
            }
        } else if now >= next_focus_check && model.tracks_focus() {
            let (tx, rx) = mpsc::channel();
            let _ = std::thread::Builder::new().name("diktilo-overlay-focus".into()).spawn(move || {
                let _ = tx.send(focus::focused_app_class_with(&focus::SystemRunner));
            });
            focus_check = Some(rx);
        }
        model.tick(now);

        if !model.visible() {
            if let Some(mut w) = win.take() {
                // empty frame, a moment to show it (Xwayland passes the image on subsequent
                // commits), only then destroy the window
                if let Some(f) = renderer.clear_frame(w.screen_width()) {
                    for _ in 0..3 {
                        let _ = w.put(&f);
                        std::thread::sleep(CLEAR_SETTLE);
                    }
                }
                w.close();
            }
            std::thread::sleep(IDLE);
            continue;
        }

        if win.is_none() && Instant::now() >= next_connect {
            match x11::Window::open(disp) {
                Ok(mut w) => {
                    // the first frame right after map is lost — we map an empty one and give a moment
                    let _ = w.put(&render::Frame {
                        x: 0,
                        y: 0,
                        width: 1,
                        height: 1,
                        bgra: vec![0; 4],
                    });
                    std::thread::sleep(map_settle);
                    win = Some(w);
                }
                Err(e) => {
                    if !warned {
                        tracing::warn!("nakładka: brak połączenia z {disp}: {e}");
                        warned = true;
                    }
                    next_connect = Instant::now() + RECONNECT;
                }
            }
        }
        let holding = model.note.is_none()
            && model.review.is_none()
            && waiting_for_field(pending.as_ref().map(|(_, since)| *since), Instant::now());
        if let Some(w) = win.as_mut() {
            // while waiting for the field: only wiping what was left from the previous recording
            let frame = if holding {
                renderer.clear_frame(w.screen_width())
            } else {
                renderer.render(&model, Instant::now(), w.screen_width())
            };
            let drawn = frame.map(|f| w.put(&f)).unwrap_or(Ok(()));
            if let Err(e) = drawn {
                tracing::warn!("nakładka: {e} — łączę ponownie");
                win = None;
                next_connect = Instant::now() + RECONNECT;
            }
        }
        // while waiting for the field we peek at the answer more often (nothing is drawn, so it costs
        // only empty turns), so the field appears right after it, not up to 50 ms later
        std::thread::sleep(if holding { POLL_WHILE_WAITING } else { FRAME });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{event_channel, RecordingState};

    #[test]
    fn drawing_waits_for_the_field_but_not_forever() {
        let t0 = Instant::now();
        assert!(!waiting_for_field(None, t0), "bez zapytania rysujemy od razu");
        assert!(waiting_for_field(Some(t0), t0 + Duration::from_millis(300)));
        assert!(!waiting_for_field(Some(t0), t0 + FIELD_WAIT), "po limicie zwykła pigułka");
    }

    #[test]
    fn worker_survives_missing_display_and_exits_when_channel_closes() {
        let (tx, rx) = event_channel();
        let book = ThemeBook::builtin();
        let h = std::thread::spawn(move || {
            worker("nieistniejacy:99", rx, None, &book, &|| Some("konsole".to_owned()), &|| None, None, MAP_SETTLE)
        });
        tx.send(Event::State { state: RecordingState::Recording }).unwrap();
        std::thread::sleep(Duration::from_millis(250));
        drop(tx);
        h.join().expect("wątek kończy się po zamknięciu kanału");
    }

    fn field_at(y: f32) -> Field {
        Field { x: 450.0, y, w: 847.0, h: 66.0, cell_w: 11.0, cell_h: 22.0, grow_rows: 30 }
    }

    fn probed(y: f32) -> Probed {
        Probed { field: field_at(y), typed: vec!["wpisane".into()] }
    }

    fn recording_over_field() -> Model {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.apply(&Event::State { state: RecordingState::Recording }, t0);
        m.field = Some(field_at(697.0));
        m.typed = vec!["wpisane".into()];
        m.text = "tekst na żywo".into();
        m
    }

    #[test]
    fn recheck_keeps_a_field_that_has_not_moved() {
        let f = field_at(697.0);
        let v = recheck(&|| Some("konsole".into()), &|| Some(probed(697.0)), &f);
        assert_eq!(v, Recheck::Same);
    }

    #[test]
    fn recheck_follows_a_field_that_moved_within_the_terminal() {
        let v = recheck(&|| Some("konsole".into()), &|| Some(probed(719.0)), &field_at(697.0));
        assert_eq!(v, Recheck::Moved(probed(719.0)));
    }

    #[test]
    fn recheck_gives_up_at_once_when_another_app_has_the_focus_without_asking_herdr() {
        let asked = std::cell::Cell::new(false);
        let v = recheck(
            &|| Some("vivaldi-stable".into()),
            &|| {
                asked.set(true);
                Some(probed(697.0))
            },
            &field_at(697.0),
        );
        assert_eq!(v, Recheck::Lost { class: Some("vivaldi-stable".into()) });
        assert!(!asked.get(), "po przełączeniu aplikacji nie ma po co pytać Herdra");
    }

    #[test]
    fn recheck_gives_up_when_the_probe_has_doubts() {
        let v = recheck(&|| Some("konsole".into()), &|| None, &field_at(697.0));
        assert_eq!(v, Recheck::Lost { class: Some("konsole".into()) });
    }

    #[test]
    fn losing_the_field_in_the_terminal_keeps_the_live_terminal_theme_on_the_pill() {
        let mut m = recording_over_field();
        let book = ThemeBook::builtin();
        let terminal = || Some(book.for_class(Some("konsole")));
        apply_recheck(&mut m, Recheck::Lost { class: Some("konsole".into()) }, &book, &terminal);
        assert!(m.field.is_none() && m.typed.is_empty());
        assert_eq!(m.text, "tekst na żywo", "tekst dyktowany zostaje w pigułce");
        assert_eq!(m.theme, book.for_class(Some("konsole")), "styl terminala (Tokyo Night) zostaje");
        assert!(!m.suppressed);
    }

    #[test]
    fn switching_to_another_app_gives_the_standard_pill_in_that_apps_colours() {
        let mut m = recording_over_field();
        let book = ThemeBook::builtin();
        let terminal = || Some(book.for_class(Some("konsole")));
        apply_recheck(&mut m, Recheck::Lost { class: Some("vivaldi-stable".into()) }, &book, &terminal);
        assert!(m.field.is_none());
        assert_eq!(m.theme, book.for_class(Some("vivaldi-stable")));
        assert_ne!(m.theme, book.for_class(Some("konsole")));
    }

    #[test]
    fn switching_to_a_window_that_shows_its_own_state_silences_the_pill() {
        let mut m = recording_over_field();
        let book = ThemeBook::builtin();
        apply_recheck(&mut m, Recheck::Lost { class: Some("diktilo-okno".into()) }, &book, &|| None);
        assert!(m.suppressed && !m.visible());
    }

    /// TASK-99: recording ordered from the Diktilo window, then another application gets the focus.
    #[test]
    fn pill_appears_once_the_window_that_silenced_it_loses_focus() {
        let t0 = Instant::now();
        let book = ThemeBook::builtin();
        let mut m = Model::new(t0);
        m.apply(&Event::State { state: RecordingState::Recording }, t0);
        m.suppressed = true;
        m.follow_focus = true;
        apply_focus(&mut m, Some("diktilo-okno".into()), &book, &|| None);
        assert!(!m.visible(), "okno dalej ma fokus");
        apply_focus(&mut m, None, &book, &|| None);
        assert!(!m.visible(), "nieudane pytanie o fokus niczego nie zmienia");
        apply_focus(&mut m, Some("vivaldi-stable".into()), &book, &|| None);
        assert!(m.visible(), "mikrofon włączony, a okna nie widać");
        assert_eq!(m.theme, book.for_class(Some("vivaldi-stable")));
        apply_focus(&mut m, Some("diktilo-okno".into()), &book, &|| None);
        assert!(!m.visible(), "powrót do okna znów wycisza");
    }

    #[test]
    fn focus_is_followed_only_for_a_silenced_recording_in_progress() {
        let mut m = recording_over_field();
        assert!(!m.tracks_focus());
        apply_recheck(&mut m, Recheck::Lost { class: Some("mpv".into()) }, &ThemeBook::builtin(), &|| None);
        assert!(m.suppressed && m.tracks_focus());
        m.phase = model::Phase::Hidden;
        assert!(!m.tracks_focus());
    }

    #[test]
    fn a_late_verdict_does_not_touch_a_finished_recording() {
        let mut m = recording_over_field();
        m.apply(&Event::Result {
            job: 1,
            raw_text: "x".into(),
            text: "x".into(),
            source: crate::history::HistorySource::Local,
            duration_secs: 1.0,
            language: None,
            time: "2026-11-28T00:00:00Z".into(),
        }, Instant::now());
        let before = m.clone().field;
        apply_recheck(&mut m, Recheck::Lost { class: None }, &ThemeBook::builtin(), &|| None);
        assert_eq!(m.field, before, "po wyniku pole zostaje do końca ✓");
    }

    #[test]
    fn a_moved_field_replaces_the_old_one_together_with_the_typed_text() {
        let mut m = recording_over_field();
        let mut p = probed(719.0);
        p.typed = vec!["inne".into(), "wiersze".into()];
        apply_recheck(&mut m, Recheck::Moved(p), &ThemeBook::builtin(), &|| None);
        assert_eq!(m.field, Some(field_at(719.0)));
        assert_eq!(m.typed, vec!["inne".to_string(), "wiersze".to_string()]);
    }
}
