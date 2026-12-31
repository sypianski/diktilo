//! Shortcut description parser (TASK-41): evdev codes, modifiers, XDG `preferred_trigger`.

use diktilo_core::hotkey::{HotkeySpec, Modifiers};

fn p(s: &str) -> HotkeySpec {
    HotkeySpec::parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))
}

#[test]
fn single_function_key() {
    let s = p("F9");
    assert_eq!(s.key_code, 67);
    assert!(s.modifiers.is_empty());
    assert_eq!(s.xdg_trigger(), "F9");
    assert_eq!(s.to_string(), "F9");
}

#[test]
fn key_prefix_and_case_insensitive() {
    assert_eq!(p("KEY_F9"), p("F9"));
    assert_eq!(p("key_f9"), p("f9"));
    assert_eq!(p("KEY_SPACE").key_code, 57);
    assert_eq!(p("KEY_RIGHTCTRL").key_code, 97);
}

#[test]
fn modifiers_and_space() {
    let s = p("Ctrl+Alt+Space");
    assert_eq!(s.key_code, 57);
    assert_eq!(
        s.modifiers,
        Modifiers {
            ctrl: true,
            alt: true,
            shift: false,
            super_: false
        }
    );
    assert_eq!(s.xdg_trigger(), "CTRL+ALT+space");
    assert_eq!(p(" control + alt + space "), s);
}

#[test]
fn super_letter_maps_to_logo() {
    let s = p("Super+D");
    assert_eq!(s.key_code, 32);
    assert!(s.modifiers.super_);
    assert_eq!(s.xdg_trigger(), "LOGO+d");
    assert_eq!(p("Meta+d"), s);
    assert_eq!(p("Win+D"), s);
}

#[test]
fn xdg_modifier_order_is_canonical() {
    assert_eq!(
        p("Shift+Super+Ctrl+F12").xdg_trigger(),
        "CTRL+SHIFT+LOGO+F12"
    );
}

#[test]
fn modifier_key_alone_and_misc_names() {
    let s = p("RightCtrl");
    assert_eq!((s.key_code, s.xdg_trigger().as_str()), (97, "Control_R"));
    assert_eq!(p("Page_Up").key_code, 104);
    assert_eq!(p("Return"), p("Enter"));
    assert_eq!(p("Esc").xdg_trigger(), "Escape");
    assert_eq!(p("F13").key_code, 183);
    assert_eq!(p("F24").key_code, 194);
    assert_eq!(p("0").key_code, 11);
    assert_eq!(p("Pause").xdg_trigger(), "Pause");
}

#[test]
fn invalid_specs_are_rejected() {
    for bad in [
        "",
        "Ctrl+",
        "+F9",
        "Ctrl+Ctrl+F9",
        "Foo+F9",
        "F99",
        "Ctrl+Bogus",
        "F9+Ctrl",
    ] {
        assert!(
            HotkeySpec::parse(bad).is_err(),
            "{bad:?} powinno być błędem"
        );
    }
}

#[test]
fn default_config_hotkey_parses() {
    let cfg = diktilo_core::config::Config::default();
    assert_eq!(p(&cfg.hotkey).key_code, 67);
}
