//! TASK-49 AC2: `przyciski.json` w formacie starego klienta z Decka i dopasowanie
//! kombinacji per aplikacja (klasa okna z fokusem).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use diktilo_core::hotkey::pad::{btn_code, ButtonMap, PadKind, PadMatcher, PadMode, CHORD_WINDOW, TAP_MAX};
use diktilo_core::hotkey::{HotkeyEvent, HotkeyMode};

fn set(names: &[&str]) -> BTreeSet<u16> {
    names.iter().map(|n| btn_code(n).unwrap()).collect()
}

fn c(name: &str) -> u16 {
    btn_code(name).unwrap()
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-pad-buttons-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join("przyciski.json")
}

const EXAMPLE: &str = r#"{"domyslnie": ["BTN_THUMBL","BTN_THUMBR"],
  "aplikacje": {"konsole": ["BTN_NORTH"], "vivaldi-stable": ["BTN_SELECT","BTN_START"]}}"#;

/// Jak `EXAMPLE`, ale z przytrzymaniem wszędzie (testy mechaniki „przytrzymaj i mów”).
const EXAMPLE_HOLD: &str = r#"{"domyslnie": ["BTN_THUMBL","BTN_THUMBR"],
  "aplikacje": {"konsole": ["BTN_NORTH"], "vivaldi-stable": ["BTN_SELECT","BTN_START"]},
  "tryb": {"domyslnie": "trzymaj"}}"#;

/// PC-020 (wcześniej TASK-88, PC-006): wbudowane domyślne — Deck stuknięcie View, zwykły pad Select + Start.
#[test]
fn builtin_defaults_are_the_deck_layout() {
    let m = ButtonMap::default();
    assert_eq!(m.default, set(&["BTN_SELECT", "BTN_START"]), "zwykły pad: Select + Start");
    assert_eq!(m.deck_default, set(&["BTN_SELECT"]), "Deck: samo View");
    assert_eq!(m.deck_default_mode, Some(PadMode::Tap));
    assert_eq!(m.mode_for_kind(Some("konsole"), PadKind::Deck), Some(PadMode::Tap));
    assert_eq!(m.tap_button(None, PadKind::Deck), Some(c("BTN_SELECT")));
    assert_eq!(m.tap_button(None, PadKind::Pad), None);
    assert_eq!(m.tap_button(Some("mpv"), PadKind::Deck), None, "mpv: komentarz głosowy robi Lua");
    // od 0.2.48 Konsole i Herdr nie mają wyjątku: dyktują na View + ≡ jak reszta, L2 jest wolne
    assert!(!m.apps.contains_key("konsole"));
    assert!(!m.apps.contains_key("herdr-app"));
    assert!(m.apps["mpv"].is_empty(), "mpv: komentarz głosowy robi Lua");
    assert!(m.apps["diktilo-okno"].is_empty());
    assert_eq!(m.default_mode, Some(PadMode::Toggle));
    assert_eq!(m.mode_for(None), Some(PadMode::Toggle));
    assert_eq!(m.mode_for(Some("vivaldi-stable")), Some(PadMode::Toggle));
    assert_eq!(m.mode_for(Some("Konsole")), Some(PadMode::Toggle));
    assert_eq!(m.mode_for(Some("herdr-app")), Some(PadMode::Toggle));
}

#[test]
fn mode_section_overrides_and_bad_values_are_skipped() {
    let m = ButtonMap::from_json(
        r#"{"tryb": {"domyslnie": "trzymaj", "aplikacje": {"Vivaldi-Stable": "przełącznik", "konsole": "przelacznik", "x": "cos"}}}"#,
    )
    .unwrap();
    assert_eq!(m.mode_for(None), Some(PadMode::Hold));
    assert_eq!(m.mode_for(Some("vivaldi-stable")), Some(PadMode::Toggle));
    assert_eq!(m.mode_for(Some("konsole")), Some(PadMode::Toggle));
    assert_eq!(m.mode_for(Some("x")), Some(PadMode::Hold), "nieznana wartość pominięta");
    // plik bez sekcji `tryb` zostawia wbudowane tryby
    let plain = ButtonMap::from_json(r#"{"domyslnie": ["BTN_NORTH"]}"#).unwrap();
    assert_eq!(plain.mode_for(None), Some(PadMode::Toggle));
    assert_eq!(plain.mode_for(Some("konsole")), Some(PadMode::Toggle));
    // zły typ sekcji = zły plik (wbudowane + ostrzeżenie, jak inne błędy formatu)
    assert!(ButtonMap::from_json(r#"{"tryb": {"domyslnie": 5}}"#).is_err());
}

#[test]
fn parses_existing_format() {
    let m = ButtonMap::from_json(EXAMPLE).unwrap();
    assert_eq!(m.default, set(&["BTN_THUMBL", "BTN_THUMBR"]));
    assert_eq!(m.apps["konsole"], set(&["BTN_NORTH"]));
    assert_eq!(m.apps["vivaldi-stable"], set(&["BTN_SELECT", "BTN_START"]));
    // wbudowane wpisy, których plik nie nadpisuje, zostają (jak dict.update w Pythonie)
    assert!(m.apps["mpv"].is_empty());
}

#[test]
fn per_app_matching() {
    let m = ButtonMap::from_json(EXAMPLE).unwrap();
    let both = set(&["BTN_THUMBL", "BTN_THUMBR"]);
    // domyślna kombinacja w nieznanej aplikacji i bez fokusu
    assert!(m.closes(c("BTN_THUMBR"), &both, Some("steam")));
    assert!(m.closes(c("BTN_THUMBR"), &both, None));
    assert!(!m.closes(c("BTN_THUMBL"), &set(&["BTN_THUMBL"]), None));
    // Konsole: △ samo, L3+R3 tam nie działa
    assert!(m.closes(c("BTN_NORTH"), &set(&["BTN_NORTH"]), Some("konsole")));
    assert!(!m.closes(c("BTN_THUMBR"), &both, Some("konsole")));
    // Vivaldi: View+Menu; klasa porównywana bez względu na wielkość liter
    let vm = set(&["BTN_SELECT", "BTN_START"]);
    assert!(m.closes(c("BTN_START"), &vm, Some("Vivaldi-Stable")));
    // dodatkowy przycisk trzymany obok kombinacji nie przeszkadza (podzbiór)
    let mut more = vm.clone();
    more.insert(c("BTN_SOUTH"));
    assert!(m.closes(c("BTN_SELECT"), &more, Some("vivaldi-stable")));
    // wciśnięcie spoza kombinacji jej nie domyka, nawet gdy reszta jest trzymana
    assert!(!m.closes(c("BTN_SOUTH"), &more, Some("vivaldi-stable")));
}

#[test]
fn empty_list_disables_pad_in_app() {
    let m = ButtonMap::from_json(r#"{"domyslnie": ["BTN_THUMBL","BTN_THUMBR"], "aplikacje": {"mpv": [], "retroarch": []}}"#).unwrap();
    let both = set(&["BTN_THUMBL", "BTN_THUMBR"]);
    assert!(!m.closes(c("BTN_THUMBR"), &both, Some("mpv")));
    assert!(!m.closes(c("BTN_THUMBR"), &both, Some("retroarch")));
    assert!(m.closes(c("BTN_THUMBR"), &both, Some("dolphin")));
    // pusta lista domyślna = pad wyłączony wszędzie poza wpisami aplikacji
    let off = ButtonMap::from_json(r#"{"domyslnie": []}"#).unwrap();
    assert!(!off.closes(c("BTN_THUMBR"), &both, None));
    // wbudowane wpisy aplikacji niczego nie włączają: Konsole nie ma wyjątku (od 0.2.48)
    assert!(!off.closes(c("BTN_TL2"), &set(&["BTN_TL2"]), Some("konsole")));
    assert!(!off.closes(c("BTN_START"), &set(&["BTN_SELECT", "BTN_START"]), Some("konsole")));
}

#[test]
fn unknown_names_are_ignored() {
    let m = ButtonMap::from_json(r#"{"domyslnie": ["BTN_NIEMA", "DECK_L4"]}"#).unwrap();
    assert_eq!(m.default, set(&["DECK_L4"]));
    assert!(m.closes(c("DECK_L4"), &set(&["DECK_L4"]), None));
}

#[test]
fn missing_file_gives_defaults() {
    let p = tmp("missing");
    let _ = std::fs::remove_file(&p);
    assert_eq!(ButtonMap::load(&p), ButtonMap::default());
}

#[test]
fn invalid_json_gives_defaults() {
    for (i, bad) in [
        "{nie json",
        "[1, 2]",
        r#"{"domyslnie": "BTN_NORTH"}"#,
        r#"{"aplikacje": {"konsole": [1]}}"#,
        "",
    ]
    .iter()
    .enumerate()
    {
        let p = tmp(&format!("bad{i}"));
        std::fs::write(&p, bad).unwrap();
        assert_eq!(ButtonMap::load(&p), ButtonMap::default(), "{bad:?}");
    }
}

#[test]
fn load_reads_file() {
    let p = tmp("ok");
    std::fs::write(&p, EXAMPLE).unwrap();
    assert_eq!(ButtonMap::load(&p), ButtonMap::from_json(EXAMPLE).unwrap());
}

#[test]
fn matcher_uses_focused_class() {
    let mut m = PadMatcher::new(ButtonMap::from_json(EXAMPLE).unwrap(), HotkeyMode::Toggle);
    let tap = vec![HotkeyEvent::Pressed, HotkeyEvent::Released];
    assert_eq!(
        m.on_press(c("BTN_NORTH"), &set(&["BTN_NORTH"]), || Some(
            "konsole".into()
        )),
        tap
    );
    assert!(m
        .on_press(c("BTN_NORTH"), &set(&["BTN_NORTH"]), || Some(
            "steam".into()
        ))
        .is_empty());
    assert!(m
        .on_press(c("BTN_THUMBR"), &set(&["BTN_THUMBL", "BTN_THUMBR"]), || {
            Some("mpv".into())
        })
        .is_empty());
}

#[test]
fn hold_mode_starts_on_combo_and_stops_on_release_of_any_combo_button() {
    let map = ButtonMap::from_json(EXAMPLE_HOLD).unwrap();
    let mut m = PadMatcher::new(map, HotkeyMode::PushToTalk).with_hold(true);
    let (l, r) = (c("BTN_THUMBL"), c("BTN_THUMBR"));
    // L3 samo nie zamyka kombinacji
    assert!(m.on_press(l, &set(&["BTN_THUMBL"]), || None).is_empty());
    // R3 zamyka → start
    let down = set(&["BTN_THUMBL", "BTN_THUMBR"]);
    assert_eq!(m.on_press(r, &down, || None), vec![HotkeyEvent::Pressed]);
    // puszczenie obcego przycisku nie kończy
    assert!(m.on_release(c("BTN_SOUTH")).is_empty());
    // puszczenie którego z przycisków kombinacji → stop, tylko raz
    assert_eq!(m.on_release(r), vec![HotkeyEvent::Released]);
    assert!(m.on_release(l).is_empty());
}

#[test]
fn hold_mode_ignores_repeated_combo_while_held() {
    let map = ButtonMap::from_json(EXAMPLE_HOLD).unwrap();
    let mut m = PadMatcher::new(map, HotkeyMode::PushToTalk).with_hold(true);
    let down = set(&["BTN_THUMBL", "BTN_THUMBR"]);
    assert_eq!(m.on_press(c("BTN_THUMBR"), &down, || None), vec![HotkeyEvent::Pressed]);
    assert!(m.on_press(c("BTN_THUMBR"), &down, || None).is_empty());
}

#[test]
fn hold_flag_does_not_change_toggle_mode() {
    let map = ButtonMap::from_json(EXAMPLE).unwrap();
    let mut m = PadMatcher::new(map, HotkeyMode::Toggle).with_hold(true);
    let down = set(&["BTN_THUMBL", "BTN_THUMBR"]);
    let first = m.on_press(c("BTN_THUMBR"), &down, || None);
    assert!(!first.is_empty());
    assert!(m.on_release(c("BTN_THUMBR")).is_empty());
}

#[test]
fn held_r2_blocks_dictation_but_not_a_combo_that_contains_r2() {
    // Skrót fidbeku to L2+R2+View+Menu; View+Menu (dyktowanie) i L2 ustawione w przyciski.json (tu: Konsole) domknięte
    // przy trzymanym R2 należą do fidbeku.
    let m = ButtonMap::from_json(r#"{"domyslnie": ["BTN_SELECT","BTN_START"], "aplikacje": {"konsole": ["BTN_TL2"], "gra": ["BTN_TR2"]}}"#).unwrap();
    let vm = set(&["BTN_SELECT", "BTN_START"]);
    assert!(m.closes(c("BTN_START"), &vm, None), "bez R2 dyktowanie działa");
    assert!(m.closes(c("BTN_TL2"), &set(&["BTN_TL2"]), Some("konsole")), "L2 w Konsole bez R2 dyktuje");
    let with_r2 = set(&["BTN_TR2", "BTN_SELECT", "BTN_START"]);
    assert!(!m.closes(c("BTN_START"), &with_r2, None), "z trzymanym R2 dyktowanie milczy");
    assert!(!m.closes(c("BTN_SELECT"), &with_r2, None));
    assert!(!m.closes(c("BTN_TL2"), &set(&["BTN_TR2", "BTN_TL2"]), Some("konsole")), "R2 przed L2 w Konsole też");
    // zestaw zawierający samo R2 nadal działa
    assert!(m.closes(c("BTN_TR2"), &set(&["BTN_TR2"]), Some("gra")));
}

// ── TASK-88 (PC-006): przełącznik View + ≡ (także w Konsole i Herdr), okno akordu ──
// Od PC-020 to zachowanie zwykłego pada (Select + Start; `on_press_at` = `PadKind::Pad`) i starego pliku z View + ≡;
// Deck dyktuje stuknięciem View (sekcja PC-020 niżej).

fn pad_matcher() -> PadMatcher {
    PadMatcher::new(ButtonMap::default(), HotkeyMode::PushToTalk).with_hold(true)
}

#[test]
fn view_menu_is_a_toggle_and_release_does_nothing() {
    let mut m = pad_matcher();
    let (v, menu) = (c("BTN_SELECT"), c("BTN_START"));
    let t0 = Instant::now();
    let vm = set(&["BTN_SELECT", "BTN_START"]);
    assert!(m.on_press_at(v, &set(&["BTN_SELECT"]), t0, || None).is_empty(), "samo View nic");
    assert_eq!(m.on_press_at(menu, &vm, t0 + Duration::from_millis(40), || None), vec![HotkeyEvent::Tap]);
    assert!(m.on_release(menu).is_empty(), "puszczenie nie kończy (przełącznik)");
    assert!(m.on_release(v).is_empty());
    // drugie naciśnięcie = drugi Tap (maszyna skrótu kończy nim nagranie)
    let t1 = t0 + Duration::from_secs(3);
    assert!(m.on_press_at(menu, &set(&["BTN_START"]), t1, || None).is_empty());
    assert_eq!(m.on_press_at(v, &vm, t1 + Duration::from_millis(10), || None), vec![HotkeyEvent::Tap]);
}

#[test]
fn both_buttons_in_one_report_toggle_once() {
    // hidraw: View i ≡ w jednym raporcie = dwa wciśnięcia, każde z pełnym stanem
    let mut m = pad_matcher();
    let t0 = Instant::now();
    let vm = set(&["BTN_SELECT", "BTN_START"]);
    assert_eq!(m.on_press_at(c("BTN_SELECT"), &vm, t0, || None), vec![HotkeyEvent::Tap]);
    assert!(m.on_press_at(c("BTN_START"), &vm, t0, || None).is_empty(), "jeden Tap na naciśnięcie");
    // puszczenie bez on_release (np. sonda) widać po stanie — następne naciśnięcie znów przełącza
    assert!(m.on_press_at(c("BTN_SELECT"), &set(&["BTN_SELECT"]), t0 + Duration::from_secs(1), || None).is_empty());
    assert_eq!(
        m.on_press_at(c("BTN_START"), &vm, t0 + Duration::from_millis(1050), || None),
        vec![HotkeyEvent::Tap]
    );
}

#[test]
fn held_menu_for_cheat_sheet_then_view_does_not_dictate() {
    // przytrzymane ≡ (> 400 ms) otwiera ściągawkę w aplikacji (F1 z układu Steam Input);
    // View dociśnięte później nie może zaczynać dyktowania
    let mut m = pad_matcher();
    let t0 = Instant::now();
    assert!(m.on_press_at(c("BTN_START"), &set(&["BTN_START"]), t0, || None).is_empty());
    let late = t0 + CHORD_WINDOW + Duration::from_millis(1);
    assert!(m
        .on_press_at(c("BTN_SELECT"), &set(&["BTN_SELECT", "BTN_START"]), late, || None)
        .is_empty());
    assert!(m
        .on_press_at(c("BTN_SELECT"), &set(&["BTN_SELECT", "BTN_START"]), t0 + Duration::from_millis(500), || None)
        .is_empty());
    // granica okna jeszcze się liczy
    let mut m = pad_matcher();
    assert!(m.on_press_at(c("BTN_START"), &set(&["BTN_START"]), t0, || None).is_empty());
    assert_eq!(
        m.on_press_at(c("BTN_SELECT"), &set(&["BTN_SELECT", "BTN_START"]), t0 + CHORD_WINDOW, || None),
        vec![HotkeyEvent::Tap]
    );
}

#[test]
fn menu_and_view_pressed_one_after_another_do_not_combine() {
    // ≡ puszczone, potem View (po kolei, nie naraz): kombinacja się nie domyka
    let mut m = pad_matcher();
    let t0 = Instant::now();
    assert!(m.on_press_at(c("BTN_START"), &set(&["BTN_START"]), t0, || None).is_empty());
    assert!(m.on_release(c("BTN_START")).is_empty());
    assert!(m
        .on_press_at(c("BTN_SELECT"), &set(&["BTN_SELECT"]), t0 + Duration::from_millis(160), || None)
        .is_empty());
    // samo ≡ (ściągawka) nigdy nie dyktuje
    assert!(m.on_press_at(c("BTN_START"), &set(&["BTN_START"]), t0 + Duration::from_secs(2), || None).is_empty());
}

#[test]
fn konsole_and_herdr_dictate_on_view_menu_l2_is_free_and_mpv_stays_off() {
    let mut m = pad_matcher();
    let l2 = c("BTN_TL2");
    let t0 = Instant::now();
    let vm = set(&["BTN_SELECT", "BTN_START"]);
    // View + ≡ w Konsole i Herdr: jedno naciśnięcie = jedno przełączenie (Tap), puszczenie nic nie robi
    for (i, class) in ["konsole", "herdr-app"].into_iter().enumerate() {
        let t = t0 + Duration::from_secs(5 * i as u64);
        assert!(m.on_press_at(c("BTN_SELECT"), &set(&["BTN_SELECT"]), t, || Some(class.into())).is_empty(), "{class}");
        assert_eq!(
            m.on_press_at(c("BTN_START"), &vm, t + Duration::from_millis(40), || Some(class.into())),
            vec![HotkeyEvent::Tap],
            "{class}"
        );
        assert!(m.on_release(c("BTN_START")).is_empty());
        assert!(m.on_release(c("BTN_SELECT")).is_empty());
    }
    // L2 jest wolne wszędzie (od 0.2.48 nie dyktuje już w Konsole ani Herdr)
    for class in ["konsole", "herdr-app", "vivaldi-stable"] {
        assert!(m.on_press_at(l2, &set(&["BTN_TL2"]), t0, || Some(class.into())).is_empty(), "L2 w {class}");
        assert!(m.on_release(l2).is_empty());
    }
    // w mpv i oknie Diktilo View + ≡ nie dyktuje
    for class in ["mpv", "diktilo-okno"] {
        assert!(m.on_press_at(c("BTN_START"), &vm, t0, || Some(class.into())).is_empty(), "{class}");
        m.on_release(c("BTN_START"));
    }
}

#[test]
fn global_toggle_mode_keeps_old_tap_events() {
    // hotkey_mode = "toggle": każda kombinacja (także w Konsole) = Pressed+Released, jak przed TASK-88
    let mut m = PadMatcher::new(ButtonMap::default(), HotkeyMode::Toggle).with_hold(true);
    let tap = vec![HotkeyEvent::Pressed, HotkeyEvent::Released];
    assert_eq!(m.on_press(c("BTN_START"), &set(&["BTN_SELECT", "BTN_START"]), || Some("konsole".into())), tap);
    assert!(m.on_release(c("BTN_START")).is_empty());
    assert_eq!(m.on_press(c("BTN_START"), &set(&["BTN_SELECT", "BTN_START"]), || None), tap);
}

#[test]
fn l4_r4_are_not_dictation() {
    // L4/R4 to przełączanie aplikacji (saltilo) i fidbek (L4 + R4) — nie dyktowanie
    let mut m = pad_matcher();
    let t0 = Instant::now();
    for (code, down) in [("DECK_L4", &["DECK_L4"][..]), ("DECK_R4", &["DECK_L4", "DECK_R4"][..])] {
        assert!(m.on_press_at(c(code), &set(down), t0, || panic!("fokus niepotrzebny")).is_empty());
        let d = set(down);
        assert!(m.on_press_from(PadKind::Deck, c(code), &d, t0, || panic!("fokus niepotrzebny")).is_empty());
        assert!(m.on_release_at(c(code), t0 + ms(50), PadKind::Deck).is_empty());
    }
}

// ── PC-020: stuknięcie View na Decku ──

fn deck() -> PadMatcher {
    PadMatcher::new(ButtonMap::default(), HotkeyMode::PushToTalk).with_hold(true)
}

/// Wciśnięcie z kontrolera Decka.
fn dp(m: &mut PadMatcher, name: &str, down: &[&str], t: Instant, class: Option<&str>) -> Vec<HotkeyEvent> {
    let class = class.map(str::to_owned);
    m.on_press_from(PadKind::Deck, c(name), &set(down), t, || class)
}

/// Puszczenie na kontrolerze Decka.
fn dr(m: &mut PadMatcher, name: &str, t: Instant) -> Vec<HotkeyEvent> {
    m.on_release_at(c(name), t, PadKind::Deck)
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn view_tap_toggles_on_release() {
    let mut m = deck();
    let t0 = Instant::now();
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0, None).is_empty(), "wciśnięcie jeszcze nic");
    assert_eq!(dr(&mut m, "BTN_SELECT", t0 + ms(120)), vec![HotkeyEvent::Tap], "puszczenie = przełącz");
    // drugie stuknięcie = drugi Tap (maszyna skrótu kończy nim nagranie)
    let t1 = t0 + Duration::from_secs(4);
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t1, None).is_empty());
    assert_eq!(dr(&mut m, "BTN_SELECT", t1 + ms(60)), vec![HotkeyEvent::Tap]);
    // puszczenie bez wciśnięcia nic nie robi
    assert!(dr(&mut m, "BTN_SELECT", t1 + ms(200)).is_empty());
}

#[test]
fn held_view_is_the_cheat_sheet_not_dictation() {
    // przytrzymane View (≥ 0,4 s) to ściągawka z układu Steam Input (PC-016)
    let mut m = deck();
    let t0 = Instant::now();
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0, None).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t0 + TAP_MAX).is_empty(), "dokładnie próg = przytrzymanie");
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0 + ms(1000), None).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t0 + ms(3000)).is_empty());
    // tuż poniżej progu jeszcze stuknięcie
    let t1 = t0 + Duration::from_secs(5);
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t1, None).is_empty());
    assert_eq!(dr(&mut m, "BTN_SELECT", t1 + TAP_MAX - ms(1)), vec![HotkeyEvent::Tap]);
}

#[test]
fn view_menu_chord_does_nothing_in_either_order() {
    let mut m = deck();
    let t0 = Instant::now();
    let vm = ["BTN_SELECT", "BTN_START"];
    // View, potem ≡; puszczenie w obu kolejnościach
    for (i, first_release) in ["BTN_START", "BTN_SELECT"].into_iter().enumerate() {
        let t = t0 + Duration::from_secs(i as u64);
        assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t, None).is_empty());
        assert!(dp(&mut m, "BTN_START", &vm, t + ms(30), None).is_empty(), "akord nie dyktuje (rezerwa §9)");
        let other = if first_release == "BTN_START" { "BTN_SELECT" } else { "BTN_START" };
        assert!(dr(&mut m, first_release, t + ms(80)).is_empty());
        assert!(dr(&mut m, other, t + ms(100)).is_empty(), "View puszczone po akordzie to nie stuknięcie");
    }
    // ≡ najpierw, potem View
    let t = t0 + Duration::from_secs(5);
    assert!(dp(&mut m, "BTN_START", &["BTN_START"], t, None).is_empty());
    assert!(dp(&mut m, "BTN_SELECT", &vm, t + ms(30), None).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t + ms(90)).is_empty());
    assert!(dr(&mut m, "BTN_START", t + ms(120)).is_empty());
    // oba w jednym raporcie hidraw (dwa wciśnięcia, każde z pełnym stanem)
    let t = t0 + Duration::from_secs(6);
    assert!(dp(&mut m, "BTN_SELECT", &vm, t, None).is_empty());
    assert!(dp(&mut m, "BTN_START", &vm, t, None).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t + ms(50)).is_empty());
    assert!(dr(&mut m, "BTN_START", t + ms(50)).is_empty());
    // samo ≡ (stuknięcie = klawiatura z frapo, przytrzymanie = menu apki) nigdy nie dyktuje
    let t = t0 + Duration::from_secs(7);
    assert!(dp(&mut m, "BTN_START", &["BTN_START"], t, None).is_empty());
    assert!(dr(&mut m, "BTN_START", t + ms(50)).is_empty());
    // po akordach zwykłe stuknięcie View działa
    let t = t0 + Duration::from_secs(8);
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t, None).is_empty());
    assert_eq!(dr(&mut m, "BTN_SELECT", t + ms(70)), vec![HotkeyEvent::Tap]);
}

#[test]
fn view_tapped_while_menu_is_held_does_not_dictate() {
    // ≡ przytrzymane (menu apki, PC-016), w trakcie krótkie View: to akord, nie dyktowanie
    let mut m = deck();
    let t0 = Instant::now();
    assert!(dp(&mut m, "BTN_START", &["BTN_START"], t0, None).is_empty());
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT", "BTN_START"], t0 + ms(700), None).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t0 + ms(760)).is_empty(), "View puszczone przy trzymanym ≡");
    assert!(dr(&mut m, "BTN_START", t0 + ms(900)).is_empty());
}

#[test]
fn any_other_button_makes_view_a_chord() {
    // R2 (fidbek na zwykłym padzie), A, łopatki: każdy inny przycisk razem z View = nie stuknięcie
    let mut m = deck();
    let t0 = Instant::now();
    for (i, other) in ["BTN_TR2", "BTN_SOUTH", "DECK_L4"].into_iter().enumerate() {
        let t = t0 + Duration::from_secs(i as u64);
        // inny trzymany wcześniej
        assert!(dp(&mut m, other, &[other], t, None).is_empty());
        assert!(dp(&mut m, "BTN_SELECT", &[other, "BTN_SELECT"], t + ms(20), None).is_empty());
        assert!(dr(&mut m, "BTN_SELECT", t + ms(60)).is_empty(), "{other} trzymany przed View");
        assert!(dr(&mut m, other, t + ms(80)).is_empty());
        // inny wciśnięty w trakcie
        let t = t + ms(500);
        assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t, None).is_empty());
        assert!(dp(&mut m, other, &["BTN_SELECT", other], t + ms(20), None).is_empty());
        assert!(dr(&mut m, other, t + ms(40)).is_empty());
        assert!(dr(&mut m, "BTN_SELECT", t + ms(60)).is_empty(), "{other} wciśnięty w trakcie View");
    }
}

#[test]
fn view_tap_works_in_konsole_and_herdr_but_not_in_mpv_and_own_window() {
    let mut m = deck();
    let t0 = Instant::now();
    for (i, class) in ["konsole", "herdr-app", "vivaldi-stable"].into_iter().enumerate() {
        let t = t0 + Duration::from_secs(i as u64);
        assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t, Some(class)).is_empty());
        assert_eq!(dr(&mut m, "BTN_SELECT", t + ms(80)), vec![HotkeyEvent::Tap], "{class}");
    }
    for (i, class) in ["mpv", "diktilo-okno"].into_iter().enumerate() {
        let t = t0 + Duration::from_secs(10 + i as u64);
        assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t, Some(class)).is_empty());
        assert!(dr(&mut m, "BTN_SELECT", t + ms(80)).is_empty(), "{class}");
    }
    // pusta lista w przyciski.json wyłącza też stuknięcie
    let map = ButtonMap::from_json(r#"{"aplikacje": {"konsole": []}}"#).unwrap();
    let mut m = PadMatcher::new(map, HotkeyMode::PushToTalk).with_hold(true);
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0, Some("konsole")).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t0 + ms(80)).is_empty());
}

#[test]
fn class_is_taken_at_press_time() {
    // fokus pytany raz, przy wciśnięciu (jak frapo): okno, które dostało fokus w trakcie, nie zmienia decyzji
    let mut m = deck();
    let t0 = Instant::now();
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0, Some("mpv")).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t0 + ms(80)).is_empty());
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0 + ms(500), Some("konsole")).is_empty());
    assert_eq!(dr(&mut m, "BTN_SELECT", t0 + ms(560)), vec![HotkeyEvent::Tap]);
}

#[test]
fn ordinary_pad_keeps_select_start_and_view_alone_does_nothing() {
    let mut m = deck();
    let t0 = Instant::now();
    // samo Select na zwykłym padzie nic nie robi (stuknięcie Select ma w układach własną akcję, np. Esc)
    assert!(m.on_press_from(PadKind::Pad, c("BTN_SELECT"), &set(&["BTN_SELECT"]), t0, || None).is_empty());
    assert!(m.on_release_at(c("BTN_SELECT"), t0 + ms(80), PadKind::Pad).is_empty());
    // Select + Start = przełącznik na wciśnięciu
    let t = t0 + Duration::from_secs(1);
    assert!(m.on_press_from(PadKind::Pad, c("BTN_SELECT"), &set(&["BTN_SELECT"]), t, || None).is_empty());
    assert_eq!(
        m.on_press_from(PadKind::Pad, c("BTN_START"), &set(&["BTN_SELECT", "BTN_START"]), t + ms(40), || None),
        vec![HotkeyEvent::Tap]
    );
    assert!(m.on_release_at(c("BTN_START"), t + ms(90), PadKind::Pad).is_empty());
    assert!(m.on_release_at(c("BTN_SELECT"), t + ms(100), PadKind::Pad).is_empty());
}

#[test]
fn two_devices_do_not_mix() {
    // ≡ na zewnętrznym padzie nie zużywa stuknięcia View na Decku (osobne urządzenia, osobny stan `down`)
    let mut m = deck();
    let t0 = Instant::now();
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0, None).is_empty());
    assert!(m.on_press_from(PadKind::Pad, c("BTN_SOUTH"), &set(&["BTN_SOUTH"]), t0 + ms(20), || None).is_empty());
    assert_eq!(dr(&mut m, "BTN_SELECT", t0 + ms(80)), vec![HotkeyEvent::Tap]);
}

#[test]
fn lost_release_does_not_fire_later() {
    let mut m = deck();
    let t0 = Instant::now();
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0, None).is_empty());
    // puszczenie zgubione: następny raport już bez View, za to z A
    assert!(dp(&mut m, "BTN_SOUTH", &["BTN_SOUTH"], t0 + ms(50), None).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t0 + ms(60)).is_empty(), "stuknięcie skasowane, nie odpala po czasie");
    // `on_release` bez czasu (np. sonda) też je kasuje
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0 + ms(500), None).is_empty());
    assert!(m.on_release(c("BTN_SELECT")).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t0 + ms(520)).is_empty());
}

#[test]
fn global_toggle_mode_turns_view_tap_into_pressed_released() {
    let mut m = PadMatcher::new(ButtonMap::default(), HotkeyMode::Toggle).with_hold(true);
    let t0 = Instant::now();
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0, None).is_empty());
    assert_eq!(
        dr(&mut m, "BTN_SELECT", t0 + ms(80)),
        vec![HotkeyEvent::Pressed, HotkeyEvent::Released]
    );
}

#[test]
fn legacy_file_with_view_menu_keeps_the_chord_on_the_deck() {
    // plik na Decku sprzed PC-020: zwykła lista View + ≡ — działa jak dawniej, dopóki go nie zmigrujemy
    let map = ButtonMap::from_json(
        r#"{"domyslnie": ["BTN_SELECT", "BTN_START"], "aplikacje": {"mpv": [], "konsole": []}}"#,
    )
    .unwrap();
    assert_eq!(map.deck_default, set(&["BTN_SELECT", "BTN_START"]));
    assert_eq!(map.deck_default_mode, Some(PadMode::Toggle), "zwykła lista = tryb jak na padzie");
    let mut m = PadMatcher::new(map, HotkeyMode::PushToTalk).with_hold(true);
    let t0 = Instant::now();
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t0, None).is_empty());
    assert_eq!(
        dp(&mut m, "BTN_START", &["BTN_SELECT", "BTN_START"], t0 + ms(40), None),
        vec![HotkeyEvent::Tap],
        "akord przełącza na wciśnięciu"
    );
    assert!(dr(&mut m, "BTN_START", t0 + ms(80)).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t0 + ms(90)).is_empty());
    // samo stuknięcie View nic nie robi
    let t = t0 + Duration::from_secs(1);
    assert!(dp(&mut m, "BTN_SELECT", &["BTN_SELECT"], t, None).is_empty());
    assert!(dr(&mut m, "BTN_SELECT", t + ms(60)).is_empty());
    // zwykła lista z jednym przyciskiem też zostaje przełącznikiem na wciśnięciu (np. dawne △ w Konsole)
    let one = ButtonMap::from_json(r#"{"domyslnie": ["BTN_NORTH"]}"#).unwrap();
    assert_eq!(one.tap_button(None, PadKind::Deck), None);
}

#[test]
fn per_kind_defaults_and_tap_mode_in_the_file() {
    let map = ButtonMap::from_json(
        r#"{"domyslnie": {"deck": ["BTN_SELECT"], "pad": ["BTN_SELECT", "BTN_START"]},
            "tryb": {"domyslnie": {"deck": "stuknięcie", "pad": "przelacznik"}}}"#,
    )
    .unwrap();
    assert_eq!(map, ButtonMap::default(), "jawny zapis wbudowanych domyślnych");
    // klucz tylko dla jednego rodzaju zostawia drugi wbudowany
    let only_pad = ButtonMap::from_json(r#"{"domyslnie": {"pad": ["BTN_THUMBL", "BTN_THUMBR"]}}"#).unwrap();
    assert_eq!(only_pad.default, set(&["BTN_THUMBL", "BTN_THUMBR"]));
    assert_eq!(only_pad.deck_default, set(&["BTN_SELECT"]));
    assert_eq!(only_pad.tap_button(None, PadKind::Deck), Some(c("BTN_SELECT")));
    // stuknięcie dowolnego przycisku na zwykłym padzie, ustawione w pliku
    let pad_tap = ButtonMap::from_json(
        r#"{"domyslnie": {"pad": ["BTN_THUMBR"]}, "tryb": {"domyslnie": {"pad": "stukniecie"}}}"#,
    )
    .unwrap();
    assert_eq!(pad_tap.tap_button(None, PadKind::Pad), Some(c("BTN_THUMBR")));
    // tryb stuknięcia z kombinacją wielu przycisków = przełącznik na wciśnięciu
    let multi = ButtonMap::from_json(
        r#"{"aplikacje": {"gra": ["BTN_THUMBL", "BTN_THUMBR"]}, "tryb": {"aplikacje": {"gra": "stukniecie"}}}"#,
    )
    .unwrap();
    assert_eq!(multi.tap_button(Some("gra"), PadKind::Deck), None);
    let mut m = PadMatcher::new(multi, HotkeyMode::PushToTalk).with_hold(true);
    let t0 = Instant::now();
    assert!(dp(&mut m, "BTN_THUMBL", &["BTN_THUMBL"], t0, Some("gra")).is_empty());
    assert_eq!(
        dp(&mut m, "BTN_THUMBR", &["BTN_THUMBL", "BTN_THUMBR"], t0 + ms(30), Some("gra")),
        vec![HotkeyEvent::Tap]
    );
    // nieznana wartość trybu dla jednego rodzaju pominięta, drugi przyjęty
    let bad = ButtonMap::from_json(r#"{"tryb": {"domyslnie": {"deck": "cos", "pad": "trzymaj"}}}"#).unwrap();
    assert_eq!(bad.deck_default_mode, Some(PadMode::Tap));
    assert_eq!(bad.default_mode, Some(PadMode::Hold));
}
