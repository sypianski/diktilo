//! Renderuje przykładowe klatki nakładki do plików `<katalog>/<nazwa>.bgra` (BGRA, premultiplikowane)
//! i wypisuje `nazwa szerokość wysokość` — do podglądu bez Decka (patrz `docs`/CLAUDE.md).
//!
//! `cargo run -p diktilo-core --example overlay_preview -- /tmp/podglad`

use std::time::{Duration, Instant};

use diktilo_core::api::{Event, RecordingState};
use diktilo_core::history::HistorySource;
use diktilo_core::overlay::{anchor::Field, model::Model, render::Renderer, theme::Theme};

fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "overlay-preview".into());
    std::fs::create_dir_all(&dir).expect("katalog");
    let t0 = Instant::now();
    let mut r = Renderer::new().expect("czcionka");
    let state = |m: &mut Model, s, t| m.apply(&Event::State { state: s }, t);
    let mut save = |name: &str, m: &Model, at: Duration| {
        let f = r.render(m, t0 + at, 1920).expect("klatka");
        std::fs::write(format!("{dir}/{name}.bgra"), &f.bgra).unwrap();
        println!("{name} {} {}", f.width, f.height);
    };

    let mut m = Model::new(t0);
    state(&mut m, RecordingState::Recording, t0);
    m.apply(&Event::Level { rms: 0.12 }, t0);
    save("1-nagrywanie", &m, Duration::from_millis(7400));

    m.apply(&Event::LiveText { text: "Herdr, KOReader i KOPad działają na Steam Decku".into() }, t0);
    m.apply(&Event::Level { rms: 0.05 }, t0);
    save("2-tekst-na-zywo", &m, Duration::from_millis(9100));

    let long = "Herdr, KOReader i KOPad działają na Steam Decku bez klawiatury, a transkrypcja \
                pojawia się od razu na górze ekranu, tak jak w wersji na Macu, więc widać, że \
                mikrofon naprawdę łapie głos";
    m.apply(&Event::LiveText { text: long.into() }, t0);
    save("3-trzy-linie", &m, Duration::from_millis(14200));

    state(&mut m, RecordingState::Processing, t0);
    save("4-przetwarzanie", &m, Duration::from_millis(15000));

    m.apply(
        &Event::Result {
            job: 1,
            raw_text: long.into(),
            text: "Herdr, KOReader i KOPad działają.".into(),
            source: HistorySource::Local,
            duration_secs: 5.0,
            language: None,
            time: "2026-11-04T00:00:00Z".into(),
        },
        t0,
    );
    save("5-gotowe", &m, Duration::from_millis(16000));

    let mut e = Model::new(t0);
    state(&mut e, RecordingState::Recording, t0);
    e.apply(&Event::Result {
        job: 2, raw_text: String::new(), text: String::new(), source: HistorySource::Local,
        duration_secs: 1.0, language: None, time: "2026-11-04T00:00:00Z".into(),
    }, t0);
    save("6-blad", &e, Duration::from_millis(2000));

    // pole tekstowe Claude Code w Herdrze (zmierzone na Decku: Konsole 114×35, komórka 11×22 px)
    let (cw, ch) = (11.0, 22.0);
    let field = Field { x: 13.0 + 37.0 * cw, y: 15.0 + 31.0 * ch, w: 77.0 * cw, h: 3.0 * ch, cell_w: cw, cell_h: ch, grow_rows: 30 };
    let mut r2 = Renderer::new().expect("czcionka");
    let mut f = Model::new(t0);
    f.theme = Theme::TOKYO_NIGHT;
    state(&mut f, RecordingState::Recording, t0);
    f.field = Some(field);
    let mut save_field = |name: &str, m: &Model, at: Duration| {
        let fr = r2.render(m, t0 + at, 1280).expect("klatka");
        std::fs::write(format!("{dir}/{name}.bgra"), &fr.bgra).unwrap();
        println!("{name} {} {} (x={}, y={})", fr.width, fr.height, fr.x, fr.y);
    };
    f.apply(&Event::Level { rms: 0.12 }, t0);
    save_field("7-pole-nagrywanie", &f, Duration::from_millis(7400));
    f.apply(&Event::LiveText { text: "Herdr, KOReader i KOPad działają na Steam Decku".into() }, t0);
    save_field("8-pole-tekst", &f, Duration::from_millis(9100));
    // pole z tekstem, który użytkownik już miał: wpisany barwą terminala, dyktowany po spacji
    f.typed = vec!["Sprawdź jeszcze, czy usługa działa po restarcie,".into()];
    f.apply(&Event::LiveText { text: "a potem wdróż nową wersję na Decka".into() }, t0);
    save_field("9-pole-z-tekstem", &f, Duration::from_millis(9400));
    f.typed.clear();
    f.apply(&Event::LiveText { text: long.into() }, t0);
    save_field("9-pole-dlugi", &f, Duration::from_millis(14200));
}
