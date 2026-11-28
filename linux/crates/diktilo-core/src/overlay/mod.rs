//! Nakładka stanu dyktowania na ekranie Steam Decka w trybie Gaming (gamescope).
//!
//! W trybie Gaming nie ma powiadomień pulpitu, a dźwięk bywa niesłyszalny (głośnik
//! Bluetooth), więc u góry ekranu rysuje się pigułka jak panel „Notch” z klienta na Maka:
//! kropka stanu z licznikiem, fala dźwięku reagująca na głos i — od razu w trakcie mówienia —
//! tekst transkrypcji (do trzech linii), a po wyniku gotowy tekst jeszcze przez chwilę.
//!
//! * [`model`] — zdarzenia rdzenia → stan (czysta logika),
//! * [`render`] — stan → bufor pikseli (`tiny-skia` + `ab_glyph`, czcionka Alegreya Sans),
//! * [`x11`] — okno z `GAMESCOPE_EXTERNAL_OVERLAY` i `PutImage`,
//! * [`anchor`] + [`herdr`] — w Konsole z Herdrem pigułka siada dokładnie na polu tekstowym
//!   Claude Code (siatka terminala + układ Herdra z VPS przez SSH).
//!
//! Wszystko w osobnym wątku, który czyta ten sam strumień zdarzeń co most `stato.json`.
//! Brak wyświetlacza = ponowna próba co [`RECONNECT`], nigdy błąd.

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

/// Plik z własnymi barwami obok `config.toml` (patrz [`theme`]).
const THEME_FILE: &str = "kolory.toml";

/// Wyświetlacz Steama w gamescope (osobno od `:1` aplikacji).
pub const DEFAULT_DISPLAY: &str = ":0";
/// Odstęp klatek przy widocznej pigułce (~20/s: tyle co zdarzenia `Level`).
const FRAME: Duration = Duration::from_millis(50);
/// Odstęp sprawdzania zdarzeń, gdy nic nie widać.
const IDLE: Duration = Duration::from_millis(100);
const RECONNECT: Duration = Duration::from_secs(2);
/// Po zmapowaniu okna gamescope potrzebuje chwili, zanim pokaże pierwszą klatkę
/// (sprawdzone prototypem na Decku) — pierwsze klatki rysowane są i tak ponownie.
const MAP_SETTLE: Duration = Duration::from_millis(300);
/// Górna granica `overlay_map_settle_ms` (dłużej nie ma sensu — nakładka pojawiłaby się za późno).
const MAP_SETTLE_MAX_MS: u64 = 1000;
/// Odstęp między powtórzeniami pustej klatki przy chowaniu pigułki.
const CLEAR_SETTLE: Duration = Duration::from_millis(80);
/// Odstęp między obrotami pętli, gdy czekamy na układ Herdra.
const POLL_WHILE_WAITING: Duration = Duration::from_millis(10);
/// Jak długo w Konsole nic nie rysujemy, czekając na układ Herdra (SSH ~0,4 s, a ssh poddaje się
/// po `ConnectTimeout` = 2 s, więc czekamy trochę dłużej niż on); po tym czasie zwykła pigułka.
/// Bez tego u góry ekranu mignęłaby pigułka, zanim pojawi się pole.
const FIELD_WAIT: Duration = Duration::from_millis(2500);

/// Odstęp między kontrolami pola w trakcie nagrania (liczony od końca poprzedniej kontroli;
/// kontrola to xdotool + zapytanie do Herdra przez żywą sesję, ~0,1–0,3 s).
const RECHECK: Duration = Duration::from_millis(300);

/// Wynik kontroli pola w trakcie nagrania: czy nakładka nadal stoi tam, gdzie jest pole.
#[derive(Debug, Clone, PartialEq)]
enum Recheck {
    /// Pole w tym samym miejscu.
    Same,
    /// Pole gdzie indziej (inny rozmiar okna lub czcionki, pole urosło), ale odczytane pewnie.
    Moved(Probed),
    /// Brak pewności: inna aplikacja z fokusem (`class`), Herdr bez pola albo bez odpowiedzi,
    /// siatka nieczytelna. Nakładka wraca do zwykłej pigułki.
    Lost { class: Option<String> },
}

/// Ustawienia dopasowania do pola tekstowego w Herdrze (z configu: `overlay_herdr_*`).
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Host SSH z Herdrem (np. `myvps`); `None` = zawsze zwykła pigułka u góry.
    pub herdr_host: Option<String>,
    /// Przesunięcie chromu Herdra w komórkach (kolumny, rzędy); `None` = z różnicy rozmiarów.
    pub chrome: Option<[u32; 2]>,
    /// Korekta lewego górnego rogu siatki terminala względem okna (piksele).
    pub grid_origin: Option<[i32; 2]>,
    /// Ile czekać po zmapowaniu okna nakładki, zanim pojawi się pierwsza klatka (ms); `None` =
    /// [`MAP_SETTLE`]. Za krótko → pierwsza klatka może zginąć i nakładki nie widać.
    pub map_settle_ms: Option<u64>,
}

/// Pole tekstowe w pikselach ekranu razem z tekstem, który już w nim jest.
#[derive(Debug, Clone, PartialEq)]
pub struct Probed {
    pub field: Field,
    /// Wiersze wpisane przez użytkownika przed nagraniem (patrz [`herdr::typed_text`]).
    pub typed: Vec<String>,
}

/// Wyznacza pole tekstowe dla okna z fokusem; działa w osobnym wątku (SSH trwa).
type Anchorer = Arc<dyn Fn() -> Option<Probed> + Send + Sync>;

/// Uruchamia wątek nakładki. Kończy się z zamknięciem kanału zdarzeń (albo procesu).
pub fn spawn(display: &str, rx: Receiver<Event>) {
    spawn_with(display, rx, Options::default())
}

/// Jak [`spawn`], z dopasowaniem do Herdra według `opts`.
pub fn spawn_with(display: &str, rx: Receiver<Event>, opts: Options) {
    spawn_with_notes(display, rx, opts, None);
}

/// Jak [`spawn_with`], z kanałem komunikatów panelu fidbeku (patrz [`Note`]). Panel rysuje się
/// zamiast pigułki, w każdej aplikacji (bez sondy pola w Herdrze).
pub fn spawn_with_notes(display: &str, rx: Receiver<Event>, opts: Options, notes: Option<mpsc::Receiver<Note>>) {
    let display = display.to_owned();
    let _ = std::thread::Builder::new()
        .name("diktilo-overlay".into())
        .spawn(move || {
            let book = ThemeBook::load(&theme_path());
            let focused = || focus::focused_app_class_with(&focus::SystemRunner);
            // barwy terminala z schematu, który Konsole ma teraz, nie z tabeli na sztywno
            let terminal = || theme::live_terminal_theme(&focus::SystemRunner, focus::APP_DISPLAY);
            let slot: Arc<herdr::SessionSlot> = Arc::default();
            if let Some(host) = opts.herdr_host.clone() {
                // sesja z Herdrem otwarta z góry: pierwsze nagranie nie czeka na połączenie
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
                    // sesja padła przy tym zapytaniu: nową otwieramy od razu w tle, a nie dopiero
                    // przy następnym nagraniu (które zapłaciłoby za połączenie ~0,5–1,6 s)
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

/// Siatka okna z fokusem + układ Herdra → prostokąt pola w pikselach ekranu.
/// `None` = to nie Herdr z polem `❯` albo coś zawiodło (wtedy zwykła pigułka).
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
    // bez `layout:?` — w nim jest wpisany przez użytkownika tekst, a log nie jest na niego miejscem
    tracing::debug!(
        "nakładka: siatka {grid:?}, pane {:?}, pole {field:?}, wpisanych wierszy: {}",
        layout.pane,
        layout.typed.len()
    );
    field.map(|field| Probed { field, typed: layout.typed })
}

/// Kontrola pola w trakcie nagrania. Najpierw tanie sprawdzenie fokusu (inna aplikacja niż
/// terminal → od razu [`Recheck::Lost`], bez pytania Herdra), potem pełna sonda tak jak na starcie.
/// Wynik sondy: to samo miejsce → [`Recheck::Same`], inne → [`Recheck::Moved`], brak → `Lost`.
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

/// Stosuje wynik kontroli do modelu. `Lost` zrzuca pole i dobiera barwy do aplikacji, która ma
/// teraz fokus (w terminalu nadal żywy motyw Konsole, np. Tokyo Night), a okna, które same pokazują
/// stan nagrania, wyciszają pigułkę jak na starcie. Po fazie nagrania/przetwarzania nic nie robi.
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
        }
    }
}

fn theme_path() -> std::path::PathBuf {
    crate::config::config_path()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(THEME_FILE)))
        .unwrap_or_else(|| THEME_FILE.into())
}

/// Czy wstrzymać rysowanie, bo zapytanie o pole z `since` jeszcze trwa (i nie przekroczyło
/// [`FIELD_WAIT`]).
fn waiting_for_field(since: Option<Instant>, now: Instant) -> bool {
    since.is_some_and(|t| now.saturating_duration_since(t) < FIELD_WAIT)
}

/// `focused` zwraca klasę okna z fokusem, `terminal` motyw z aktualnego schematu Konsole
/// (w teście podstawiane, bez X i D-Bus).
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
    // kontrola pola w trakcie nagrania: zadanie w tle i termin następnego
    let mut checking: Option<mpsc::Receiver<Recheck>> = None;
    let mut next_recheck = Instant::now();
    loop {
        let now = Instant::now();
        // komunikaty przed zdarzeniami: panel fidbeku zapowiada nagranie, zanim ruszy
        if let Some(n) = &notes {
            while let Ok(note) = n.try_recv() {
                model.apply_note(&note, now);
            }
        }
        loop {
            match rx.try_recv() {
                Ok(ev) => {
                    let starts = Model::starts_recording(&ev);
                    // przy panelu fidbeku barwy i pole Herdra są zbędne (panel ma własny wygląd)
                    let started = (starts && model.note.is_none()).then(|| {
                        // tekst trafi do okna, które ma fokus teraz — dostosuj do niego barwy
                        let class = focused();
                        model.theme = book.for_class_live(class.as_deref(), terminal);
                        tracing::debug!("nakładka: okno z fokusem {class:?}");
                        class
                    });
                    model.apply(&ev, now);
                    if starts {
                        // okno Diktilo samo pokazuje tekst na żywo (pole formularza) — pigułka by je zasłoniła
                        model.suppressed = started.as_ref().is_some_and(|c| Model::is_own_window(c.as_deref()));
                    }
                    if starts {
                        // spóźniona kontrola poprzedniego nagrania nie ma prawa ruszyć nowego pola
                        checking = None;
                    }
                    if starts && started.is_none() {
                        pending = None;
                    }
                    if let Some(class) = started {
                        // nowe nagranie: porzuć spóźnioną odpowiedź poprzedniego; w Konsole
                        // zapytaj o pole tekstowe (SSH do Herdra trwa, więc w tle)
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
        // pole ustalone na starcie może przestać pasować (przełączenie aplikacji, zmiana rozmiaru
        // terminala, ekranu, panelu w Herdrze): sprawdzamy je w tle co [`RECHECK`], a przy wątpliwości
        // wracamy do zwykłej pigułki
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
        model.tick(now);

        if !model.visible() {
            if let Some(mut w) = win.take() {
                // pusta klatka, chwila na jej pokazanie (Xwayland przekazuje obraz przy kolejnych
                // commitach), dopiero potem zniszczenie okna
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
                    // pierwsza klatka tuż po map ginie — mapujemy pustą i dajemy chwilę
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
            // w oczekiwaniu na pole: tylko zmazanie tego, co zostało po poprzednim nagraniu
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
        // w oczekiwaniu na pole zaglądamy do odpowiedzi częściej (nic się nie rysuje, więc kosztuje
        // to tylko puste obroty), żeby pole pojawiło się zaraz po niej, a nie do 50 ms później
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
