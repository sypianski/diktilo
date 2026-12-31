//! TASK-49 AC1: parser of Deck controller hidraw reports and DualSense evdev events on
//! synthetic bytes + toggle on events (without hardware).

use std::collections::BTreeSet;

use diktilo_core::hotkey::evdev::{InputEvent, EV_KEY};
use diktilo_core::hotkey::pad::{
    btn_code, btn_name, deck_buttons_down, deck_report_buttons, ButtonMap, DeckState,
    EvdevPadState, PadKind, PadMatcher, PadToggle, DECK_REPORT_LEN,
};
use diktilo_core::hotkey::{HotkeyEvent, HotkeyMode};

fn c(name: &str) -> u16 {
    btn_code(name).unwrap()
}

fn set(names: &[&str]) -> BTreeSet<u16> {
    names.iter().map(|n| c(n)).collect()
}

/// Deck state report (64 B) with the given bits set (byte, bit).
fn deck_report(bits: &[(usize, u8)]) -> Vec<u8> {
    let mut r = vec![0u8; DECK_REPORT_LEN];
    r[..3].copy_from_slice(&[0x01, 0x00, 0x09]);
    r[4] = 0x7f; // sequence counter — does not affect buttons
    for &(byte, bit) in bits {
        r[byte] |= 1 << bit;
    }
    r
}

fn key(code: u16, value: i32) -> Vec<u8> {
    InputEvent {
        type_: EV_KEY,
        code,
        value,
    }
    .to_bytes()
}

#[test]
fn btn_table_matches_python() {
    assert_eq!(c("BTN_SOUTH"), 304);
    assert_eq!(c("BTN_NORTH"), 307);
    assert_eq!(c("BTN_WEST"), 308);
    assert_eq!(c("BTN_SELECT"), 314);
    assert_eq!(c("BTN_START"), 315);
    assert_eq!(c("BTN_THUMBL"), 317);
    assert_eq!(c("BTN_THUMBR"), 318);
    assert_eq!(c("DECK_L4"), 0x2c0);
    assert_eq!(c("DECK_R4"), 0x2c1);
    assert_eq!(c("DECK_L5"), 0x2c2);
    assert_eq!(c("DECK_R5"), 0x2c3);
    assert_eq!(btn_name(307), Some("BTN_NORTH"));
    assert_eq!(btn_code("BTN_NIEMA"), None);
}

#[test]
fn deck_bits_every_button() {
    let cases: &[((usize, u8), &str)] = &[
        ((8, 0), "BTN_TR2"),
        ((8, 1), "BTN_TL2"),
        ((8, 2), "BTN_TR"),
        ((8, 3), "BTN_TL"),
        ((8, 4), "BTN_NORTH"),
        ((8, 5), "BTN_EAST"),
        ((8, 6), "BTN_WEST"),
        ((8, 7), "BTN_SOUTH"),
        ((9, 4), "BTN_SELECT"),
        ((9, 6), "BTN_START"),
        ((9, 7), "DECK_L5"),
        ((10, 0), "DECK_R5"),
        ((10, 6), "BTN_THUMBL"),
        ((11, 2), "BTN_THUMBR"),
        ((13, 1), "DECK_L4"),
        ((13, 2), "DECK_R4"),
    ];
    for &(bit, name) in cases {
        let raw = deck_report_buttons(&deck_report(&[bit])).unwrap();
        assert_eq!(deck_buttons_down(&raw), set(&[name]), "{bit:?}");
    }
    // d-pad (byte 9, bits 0–3) and unused bits give no buttons
    let raw = deck_report_buttons(&deck_report(&[(9, 0), (9, 3), (12, 5)])).unwrap();
    assert!(deck_buttons_down(&raw).is_empty());
}

#[test]
fn deck_report_header_and_length() {
    let mut r = deck_report(&[(8, 4)]);
    r[2] = 0x0a; // another report type
    assert_eq!(deck_report_buttons(&r), None);
    assert_eq!(deck_report_buttons(&[0x01, 0x00, 0x09, 0, 0]), None); // too short
    assert!(deck_report_buttons(&deck_report(&[])).is_some());
}

#[test]
fn deck_state_fresh_presses_and_combo_state() {
    let mut st = DeckState::default();
    // L3 pressed
    let out = st.feed(&deck_report(&[(10, 6)]));
    assert_eq!(out, vec![(c("BTN_THUMBL"), set(&["BTN_THUMBL"]))]);
    // the same state in consecutive reports (250/s) → nothing
    let mut many = deck_report(&[(10, 6)]);
    many.extend(deck_report(&[(10, 6)]));
    assert!(st.feed(&many).is_empty());
    // R3 joins → only R3 is fresh, state = both
    let out = st.feed(&deck_report(&[(10, 6), (11, 2)]));
    assert_eq!(
        out,
        vec![(c("BTN_THUMBR"), set(&["BTN_THUMBL", "BTN_THUMBR"]))]
    );
    // releasing everything, then two at once in a single report → both fresh
    assert!(st.feed(&deck_report(&[])).is_empty());
    let out = st.feed(&deck_report(&[(8, 4), (13, 2)]));
    let codes: BTreeSet<u16> = out.iter().map(|(code, _)| *code).collect();
    assert_eq!(codes, set(&["BTN_NORTH", "DECK_R4"]));
    assert_eq!(st.down(), &set(&["BTN_NORTH", "DECK_R4"]));
}

#[test]
fn deck_state_skips_foreign_reports_and_partial_tail() {
    let mut st = DeckState::default();
    let mut data = vec![0u8; DECK_REPORT_LEN]; // a report of another type (zeros)
    data.extend(deck_report(&[(8, 7)]));
    data.extend([0x01, 0x00, 0x09]); // incomplete tail
    assert_eq!(st.feed(&data), vec![(c("BTN_SOUTH"), set(&["BTN_SOUTH"]))]);
}

#[test]
fn evdev_state_press_release_repeat() {
    let mut st = EvdevPadState::default();
    let mut data = key(c("BTN_THUMBL"), 1);
    data.extend(key(c("BTN_THUMBL"), 2)); // auto-repeat — skipped
    data.extend(
        InputEvent {
            type_: 0, // EV_SYN
            code: 0,
            value: 0,
        }
        .to_bytes(),
    );
    data.extend(
        InputEvent {
            type_: 3,
            code: 0,
            value: 1,
        }
        .to_bytes(),
    ); // EV_ABS (stick)
    data.extend(key(c("BTN_THUMBR"), 1));
    data.extend(key(c("BTN_THUMBL"), 0));
    data.extend(key(c("BTN_NORTH"), 1));
    data.extend([1, 2, 3]); // incomplete record
    let out = st.feed_bytes(&data);
    assert_eq!(
        out,
        vec![
            (c("BTN_THUMBL"), set(&["BTN_THUMBL"])),
            (c("BTN_THUMBR"), set(&["BTN_THUMBL", "BTN_THUMBR"])),
            (c("BTN_NORTH"), set(&["BTN_THUMBR", "BTN_NORTH"])),
        ]
    );
    assert_eq!(st.down(), &set(&["BTN_THUMBR", "BTN_NORTH"]));
}

#[test]
fn toggle_ptt_is_virtual_hold() {
    let mut t = PadToggle::new(HotkeyMode::PushToTalk);
    assert_eq!(t.on_combo(), vec![HotkeyEvent::Pressed]);
    assert_eq!(t.on_combo(), vec![HotkeyEvent::Released]);
    assert_eq!(t.on_combo(), vec![HotkeyEvent::Pressed]);
}

#[test]
fn toggle_mode_is_tap() {
    let mut t = PadToggle::new(HotkeyMode::Toggle);
    for _ in 0..2 {
        assert_eq!(
            t.on_combo(),
            vec![HotkeyEvent::Pressed, HotkeyEvent::Released]
        );
    }
}

#[test]
fn matcher_toggle_on_deck_reports() {
    // L3+R3 (mode „trzymaj” i.e. "hold", without with_hold = virtually held key): the first closing
    // starts, the second ends; L3 alone does nothing
    let map = ButtonMap::from_json(
        r#"{"domyslnie": ["BTN_THUMBL", "BTN_THUMBR"], "tryb": {"domyslnie": "trzymaj"}}"#,
    )
    .unwrap();
    let mut m = PadMatcher::new(map, HotkeyMode::PushToTalk);
    let mut st = DeckState::default();
    let mut events = Vec::new();
    for bits in [
        &[(10u8 as usize, 6u8)][..],
        &[(10, 6), (11, 2)][..],
        &[][..],
        &[(11, 2)][..],
        &[(11, 2), (10, 6)][..],
    ] {
        for (code, down) in st.feed(&deck_report(bits)) {
            events.extend(m.on_press(code, &down, || None));
        }
    }
    assert_eq!(events, vec![HotkeyEvent::Pressed, HotkeyEvent::Released]);
}

/// PC-020: built-in defaults on Deck reports — the View + ≡ chord (in one report and one after the other) does nothing,
/// and tapping View gives a single `Tap` on release. (Until 2026-11-28 View + ≡ gave `Tap`.)
#[test]
fn matcher_view_tap_on_deck_reports() {
    let mut m = PadMatcher::new(ButtonMap::default(), HotkeyMode::PushToTalk).with_hold(true);
    let mut st = DeckState::default();
    let mut events = Vec::new();
    let t0 = std::time::Instant::now();
    for (i, bits) in [
        &[(9usize, 4u8), (9, 6)][..], // View + Menu in one report
        &[][..],
        &[(9, 6)][..], // Menu, then View in the next report
        &[(9, 6), (9, 4)][..],
        &[(9, 4)][..], // Menu released, View still held — still a chord
        &[][..],
        &[(9, 4)][..], // View alone, briefly
        &[][..],
    ]
    .into_iter()
    .enumerate()
    {
        let t = t0 + std::time::Duration::from_millis(50 * i as u64);
        for (code, pressed, down) in st.feed_changes(&deck_report(bits)) {
            if pressed {
                events.extend(m.on_press_from(PadKind::Deck, code, &down, t, || None));
            } else {
                events.extend(m.on_release_at(code, t, PadKind::Deck));
            }
        }
    }
    assert_eq!(events, vec![HotkeyEvent::Tap]);
}

#[test]
fn matcher_skips_focus_query_for_irrelevant_buttons() {
    let mut m = PadMatcher::new(ButtonMap::default(), HotkeyMode::Toggle);
    let ev = m.on_press(c("BTN_SOUTH"), &set(&["BTN_SOUTH"]), || {
        panic!("fokus nie powinien być sprawdzany")
    });
    assert!(ev.is_empty());
}
