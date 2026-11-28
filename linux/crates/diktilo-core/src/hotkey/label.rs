//! Etykieta skrótu dla UI (TASK-65.3): „czym dyktować" wynika z RZECZYWISTEGO backendu
//! (`hotkey_backend`), a nie z pola `hotkey`, które dla pada jest nieużywane (`HotkeySpec`
//! jest ignorowany — przyciski pochodzą z `przyciski.json`).
//!
//! - `pad`: kombinacja przycisków z [`ButtonMap`] (plik z `pad_buttons_file`, brak pliku =
//!   wbudowane domyślne) po ludzku, z wyjątkami per aplikacja, np.
//!   „View + Menu na padzie” (od 0.2.48 bez wyjątków; wyjątek z `przyciski.json` pokazuje się jako
//!   „View + Menu na padzie, w Konsole: L2”);
//! - `auto` / `portal` / `evdev`: skrót z `hotkey` („Ctrl + Alt + Space");
//! - nic do naciśnięcia (pusty `hotkey`, pad bez żadnego przycisku): [`HotkeyKind::None`].
//!
//! Zwraca wyłącznie wyliczony tekst — treść `przyciski.json` (pole chronione) nie opuszcza
//! rdzenia.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use super::pad::{btn_name, ButtonMap, PadKind, PadOptions};
use super::BackendPreference;
use crate::config::Config;

/// Podpowiedź, gdy nie ma czego nacisnąć.
pub const NO_HOTKEY_LABEL: &str = "brak skrótu — ustaw w Ustawieniach";

/// Rodzaj skrótu (do dobrania sformułowania w UI).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyKind {
    /// Przyciski pada.
    Pad,
    /// Klawisz(e) klawiatury (evdev / portal).
    Key,
    /// Brak skrótu.
    None,
}

impl HotkeyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pad => "pad",
            Self::Key => "key",
            Self::None => "none",
        }
    }
}

/// Etykieta skrótu wyliczona z configu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyLabel {
    pub kind: HotkeyKind,
    pub label: String,
}

/// Nazwa przycisku pada po ludzku (układ Decka; DualSense ma te same pozycje: A = ✕ itd.).
pub fn button_label(code: u16) -> String {
    let name = btn_name(code).unwrap_or("?");
    match name {
        "BTN_SOUTH" => "A",
        "BTN_EAST" => "B",
        "BTN_NORTH" => "Y",
        "BTN_WEST" => "X",
        "BTN_TL" => "L1",
        "BTN_TR" => "R1",
        "BTN_TL2" => "L2",
        "BTN_TR2" => "R2",
        "BTN_SELECT" => "View",
        "BTN_START" => "Menu",
        "BTN_MODE" => "Steam",
        "BTN_THUMBL" => "L3",
        "BTN_THUMBR" => "R3",
        "BTN_C" | "DECK_L4" => "L4",
        "BTN_Z" | "DECK_R4" => "R4",
        "DECK_L5" => "L5",
        "DECK_R5" => "R5",
        other => other,
    }
    .to_owned()
}

fn combo_label(combo: &BTreeSet<u16>) -> String {
    combo
        .iter()
        .map(|c| button_label(*c))
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Nazwa aplikacji (klasa okna) po ludzku.
fn app_label(class: &str) -> String {
    match class {
        "konsole" => "Konsole".into(),
        "herdr-app" => "Herdr".into(),
        other => {
            let mut c = other.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        }
    }
}

/// Ile różnych wyjątków per aplikacja pokazać, zanim etykieta urwie się na „…".
const MAX_APP_GROUPS: usize = 2;

/// Etykieta pada z mapy przycisków; `None` = pad nie ma żadnej kombinacji (ani domyślnej,
/// ani w żadnej aplikacji). Aplikacje z pustą kombinacją (pad wyłączony) są pomijane.
pub fn pad_label(map: &ButtonMap) -> Option<String> {
    // kombinacja → aplikacje, które używają innej niż domyślna (posortowane)
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (app, combo) in &map.apps {
        if !combo.is_empty() && *combo != map.default {
            groups
                .entry(combo_label(combo))
                .or_default()
                .insert(app_label(app));
        }
    }
    let mut parts = Vec::new();
    // PC-020: Deck dyktuje stuknięciem View, zwykły pad Select + Start — gdy domyślne się różnią, etykieta mówi o obu
    let deck = match map.tap_button(None, PadKind::Deck) {
        Some(code) => format!("stuknięcie {}", button_label(code)),
        None => combo_label(&map.deck_default),
    };
    let pad = combo_label(&map.default);
    match (map.deck_default.is_empty(), map.default.is_empty()) {
        (false, false) if deck == pad => parts.push(format!("{pad} na padzie")),
        (deck_off, pad_off) => {
            if !deck_off {
                parts.push(format!("{deck} na Decku"));
            }
            if !pad_off {
                parts.push(format!("{pad} na padzie"));
            }
        }
    }
    let more = groups.len() > MAX_APP_GROUPS;
    for (n, (combo, apps)) in groups.into_iter().take(MAX_APP_GROUPS).enumerate() {
        let apps = apps.into_iter().collect::<Vec<_>>().join(" i ");
        let lead = if n == 0 && map.default.is_empty() && map.deck_default.is_empty() {
            "na padzie "
        } else {
            ""
        };
        parts.push(format!("{lead}w {apps}: {combo}"));
    }
    if parts.is_empty() {
        return None;
    }
    let mut out = parts.join(", ");
    if more {
        out.push_str(", …");
    }
    Some(out)
}

/// Etykieta skrótu klawiaturowego; `None` = pusty `hotkey`.
pub fn key_label(hotkey: &str) -> Option<String> {
    let h = hotkey.trim();
    if h.is_empty() {
        return None;
    }
    // zapis użytkownika zostaje, jak w configu — tylko człony rozdzielone „ + "
    Some(h.split('+').map(str::trim).collect::<Vec<_>>().join(" + "))
}

/// Etykieta skrótu dla `cfg`; dla pada czyta plik przycisków jak demon
/// ([`PadOptions::from_config`] + [`ButtonMap::load`]).
pub fn hotkey_label(cfg: &Config) -> HotkeyLabel {
    let none = || HotkeyLabel {
        kind: HotkeyKind::None,
        label: NO_HOTKEY_LABEL.to_owned(),
    };
    if cfg.hotkey_backend == BackendPreference::Pad {
        let map = match PadOptions::from_config(cfg).buttons_path() {
            Some(p) => ButtonMap::load(&p),
            None => ButtonMap::default(),
        };
        return pad_label(&map).map_or_else(none, |label| HotkeyLabel {
            kind: HotkeyKind::Pad,
            label,
        });
    }
    key_label(&cfg.hotkey).map_or_else(none, |label| HotkeyLabel {
        kind: HotkeyKind::Key,
        label,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DECK_JSON: &str = r#"{"domyslnie": ["BTN_SELECT", "BTN_START"],
        "aplikacje": {"luajit": [], "mpv": []}}"#;

    #[test]
    fn deck_buttons_file_is_described_in_human_terms() {
        let map = ButtonMap::from_json(DECK_JSON).unwrap();
        // mpv/luajit wyłączone — pomijane, Konsole i Herdr bez wyjątku (od 0.2.48)
        assert_eq!(pad_label(&map).as_deref(), Some("View + Menu na padzie"));
    }

    #[test]
    fn a_stale_konsole_l2_entry_in_the_file_is_still_shown() {
        // stary przyciski.json z Decka (do 0.2.47) miał L2 w Konsole i Herdr: ten wpis wygrywa z wbudowanym,
        // więc etykieta ma go pokazać, zamiast udawać View + Menu
        let map = ButtonMap::from_json(
            r#"{"domyslnie": ["BTN_SELECT", "BTN_START"],
                "aplikacje": {"konsole": ["BTN_TL2"], "herdr-app": ["BTN_TL2"], "mpv": []}}"#,
        )
        .unwrap();
        assert_eq!(
            pad_label(&map).as_deref(),
            Some("View + Menu na padzie, w Herdr i Konsole: L2")
        );
    }

    #[test]
    fn builtin_defaults_when_no_file() {
        // PC-020: Deck stuknięcie View, zwykły pad Select + Start (View + Menu)
        assert_eq!(
            pad_label(&ButtonMap::default()).as_deref(),
            Some("stuknięcie View na Decku, View + Menu na padzie")
        );
    }

    #[test]
    fn pad_without_default_combo_and_without_anything() {
        let only_app = ButtonMap::from_json(
            r#"{"domyslnie": [], "aplikacje": {"konsole": ["BTN_TL2"], "mpv": []}}"#,
        )
        .unwrap();
        assert_eq!(
            pad_label(&only_app).as_deref(),
            Some("na padzie w Konsole: L2"),
            "Herdr nie ma już wbudowanego L2 (od 0.2.48)"
        );
        let nothing = ButtonMap::from_json(
            r#"{"domyslnie": [], "aplikacje": {"konsole": [], "herdr-app": []}}"#,
        )
        .unwrap();
        assert_eq!(pad_label(&nothing), None);
    }

    #[test]
    fn many_app_groups_are_truncated() {
        let map = ButtonMap::from_json(
            r#"{"domyslnie": ["BTN_MODE"], "aplikacje": {"a": ["BTN_SOUTH"], "b": ["BTN_EAST"], "c": ["BTN_WEST"]}}"#,
        )
        .unwrap();
        assert_eq!(
            pad_label(&map).as_deref(),
            Some("Steam na padzie, w A: A, w B: B, …")
        );
    }

    #[test]
    fn keyboard_labels() {
        assert_eq!(key_label("F9").as_deref(), Some("F9"));
        assert_eq!(
            key_label("Ctrl+Alt+Space").as_deref(),
            Some("Ctrl + Alt + Space")
        );
        assert_eq!(key_label("  ").as_deref(), None);
        // niepoprawny skrót nie znika — użytkownik widzi, co jest w configu
        assert_eq!(key_label("Hyper+X").as_deref(), Some("Hyper + X"));
        assert_eq!(
            key_label("ctrl + alt+Space").as_deref(),
            Some("ctrl + alt + Space")
        );
    }

    fn tmp_file(tag: &str, body: Option<&str>) -> String {
        let p =
            std::env::temp_dir().join(format!("diktilo-label-{tag}-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        if let Some(b) = body {
            std::fs::write(&p, b).unwrap();
        }
        p.display().to_string()
    }

    #[test]
    fn label_follows_the_backend() {
        let file = tmp_file("deck", Some(DECK_JSON));
        let mut cfg = Config {
            hotkey: "F9".into(),
            hotkey_backend: BackendPreference::Pad,
            pad_buttons_file: Some(file.clone()),
            ..Config::default()
        };
        let l = hotkey_label(&cfg);
        assert_eq!(l.kind, HotkeyKind::Pad);
        assert_eq!(l.label, "View + Menu na padzie");
        assert!(!l.label.contains("F9"));

        for backend in [
            BackendPreference::Auto,
            BackendPreference::Evdev,
            BackendPreference::Portal,
        ] {
            cfg.hotkey_backend = backend;
            assert_eq!(
                hotkey_label(&cfg),
                HotkeyLabel {
                    kind: HotkeyKind::Key,
                    label: "F9".into()
                }
            );
        }
        cfg.hotkey = "".into();
        let l = hotkey_label(&cfg);
        assert_eq!(
            (l.kind, l.label.as_str()),
            (HotkeyKind::None, NO_HOTKEY_LABEL)
        );
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn pad_with_missing_or_broken_file_falls_back_to_defaults() {
        for (tag, body) in [("missing", None), ("broken", Some("{ nie json"))] {
            let cfg = Config {
                hotkey_backend: BackendPreference::Pad,
                pad_buttons_file: Some(tmp_file(tag, body)),
                ..Config::default()
            };
            assert_eq!(
                hotkey_label(&cfg).label,
                "stuknięcie View na Decku, View + Menu na padzie"
            );
        }
    }
}
