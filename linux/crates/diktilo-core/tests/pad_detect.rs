//! TASK-49: gamepad detection (a sample `/proc/bus/input/devices`, a mock
//! `/sys/class/hidraw`), permissions, the focused window (`focus.rs` with a fake executor)
//! and a backend on files with synthetic bytes.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use diktilo_core::focus::{
    display_from_xprop, focused_app_class_with, focused_class_with, focused_display_with,
    gamescope_display_with, CommandRunner, MissingAtom,
};
use diktilo_core::hotkey::evdev::{InputDevice, InputEvent, EV_KEY};
use diktilo_core::hotkey::pad::{
    btn_code, check_readable, detect_in, find_deck_hidraw_in, parse_pad_devices, ButtonMap,
    PadBackend, PadDevice, DECK_REPORT_LEN,
};
use diktilo_core::hotkey::{HotkeyBackend, HotkeyEvent, HotkeyMode, HotkeySpec};

const PROC: &str = r#"I: Bus=0011 Vendor=0001 Product=0001 Version=ab83
N: Name="AT Translated Set 2 keyboard"
P: Phys=isa0060/serio0/input0
H: Handlers=sysrq kbd event3 leds
B: EV=120013
B: KEY=402000000 3803078f800d001 feffffdfffefffff fffffffffffffffe

I: Bus=0003 Vendor=054c Product=0ce6 Version=8111
N: Name="Sony Interactive Entertainment DualSense Wireless Controller"
P: Phys=usb-0000:04:00.3-1/input3
H: Handlers=event16 js0
B: EV=20000b
B: KEY=7fdb000000000000 0 0 0 0

I: Bus=0003 Vendor=054c Product=0ce6 Version=8111
N: Name="Sony Interactive Entertainment DualSense Wireless Controller Motion Sensors"
H: Handlers=event17
B: EV=19

I: Bus=0003 Vendor=054c Product=0ce6 Version=8111
N: Name="Sony Interactive Entertainment DualSense Wireless Controller Touchpad"
H: Handlers=mouse2 event18
B: EV=b

I: Bus=0005 Vendor=054c Product=0ce6 Version=8100
N: Name="DualSense Wireless Controller"
H: Handlers=event21 js1
B: EV=20000b

I: Bus=0003 Vendor=28de Product=1205 Version=0111
N: Name="Valve Software Steam Deck"
H: Handlers=kbd event7
B: EV=13
"#;

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-pad-detect-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn parses_dualsense_from_proc_devices() {
    let devs = parse_pad_devices(PROC);
    let paths: Vec<_> = devs.iter().map(|d| d.path.display().to_string()).collect();
    assert_eq!(paths, vec!["/dev/input/event16", "/dev/input/event21"]);
    assert!(devs[0].name.contains("DualSense"));
}

/// The user's external gamepad on the Deck (an entry from a real `/proc/bus/input/devices`).
#[test]
fn parses_8bitdo_from_proc_devices() {
    let proc = "I: Bus=0003 Vendor=2dc8 Product=310a Version=0111\n\
N: Name=\"8BitDo Ultimate 2C Wireless\"\nH: Handlers=event10 js0\nB: EV=20000b\n";
    let devs = parse_pad_devices(proc);
    assert_eq!(devs.len(), 1);
    assert_eq!(devs[0].path.display().to_string(), "/dev/input/event10");
}

/// Mock `/sys/class/hidraw`: `hidrawN/device` → the HID device directory under the USB interface.
fn fake_hidraw(root: &Path, name: &str, iface: &str, hid_id: &str) {
    let dev = root
        .join("devices/usb3/3-3")
        .join(iface)
        .join(format!("0003:{name}"));
    std::fs::create_dir_all(&dev).unwrap();
    std::fs::write(
        dev.join("uevent"),
        format!(
            "DRIVER=hid-steam\nHID_ID={hid_id}\nHID_NAME=Valve Software Steam Deck Controller\n"
        ),
    )
    .unwrap();
    let class = root.join("class/hidraw").join(name);
    std::fs::create_dir_all(&class).unwrap();
    std::os::unix::fs::symlink(&dev, class.join("device")).unwrap();
}

#[test]
fn finds_deck_controller_interface_1_2() {
    let root = tmpdir("deck");
    fake_hidraw(&root, "hidraw0", "3-3:1.0", "0003:000028DE:00001205");
    fake_hidraw(&root, "hidraw1", "3-3:1.1", "0003:000028DE:00001205");
    fake_hidraw(&root, "hidraw2", "3-3:1.2", "0003:000028DE:00001205");
    fake_hidraw(&root, "hidraw3", "1-1:1.2", "0003:0000054C:00000CE6"); // DualSense hidraw
    let class = root.join("class/hidraw");
    assert_eq!(
        find_deck_hidraw_in(&class),
        Some(PathBuf::from("/dev/hidraw2"))
    );
    let all = detect_in(PROC, &class);
    assert_eq!(all.len(), 3);
    assert_eq!(all[2], PadDevice::DeckHidraw("/dev/hidraw2".into()));
}

#[test]
fn no_deck_without_matching_interface_or_dir() {
    let root = tmpdir("nodeck");
    fake_hidraw(&root, "hidraw0", "3-3:1.0", "0003:000028DE:00001205");
    assert_eq!(find_deck_hidraw_in(&root.join("class/hidraw")), None);
    assert_eq!(find_deck_hidraw_in(&root.join("nie-ma")), None);
    assert!(detect_in("", &root.join("nie-ma")).is_empty());
}

#[test]
fn permission_denied_gives_hint() {
    use std::os::unix::fs::PermissionsExt;
    let d = tmpdir("perm");
    let p = d.join("event99");
    std::fs::write(&p, b"").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&p).is_ok() {
        eprintln!("pomijam: root czyta wszystko");
        return;
    }
    let dev = PadDevice::Evdev(InputDevice {
        name: "DualSense".into(),
        path: p,
    });
    let err = check_readable(vec![dev]).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("ACL"), "{msg}");
    assert!(msg.contains("grupy input"), "{msg}");
    assert!(msg.contains("event99"), "{msg}");
    // no devices is not an error (hotplug), a missing file = skipped
    assert!(check_readable(vec![]).unwrap().is_empty());
    let gone = PadDevice::DeckHidraw(d.join("hidraw-nie-ma"));
    assert!(check_readable(vec![gone]).unwrap().is_empty());
}

/// Fake executor: (program, display) → response; records the calls.
struct Fake {
    xprop: Option<&'static str>,
    xdotool: Option<&'static str>,
    calls: RefCell<Vec<(String, Option<String>)>>,
}

impl CommandRunner for Fake {
    fn run(&self, program: &str, _args: &[&str], display: Option<&str>) -> Option<String> {
        self.calls
            .borrow_mut()
            .push((program.to_owned(), display.map(str::to_owned)));
        match program {
            "xprop" => self.xprop.map(str::to_owned),
            "xdotool" => self.xdotool.map(str::to_owned),
            _ => None,
        }
    }
}

fn fake(xprop: Option<&'static str>, xdotool: Option<&'static str>) -> Fake {
    Fake {
        xprop,
        xdotool,
        calls: RefCell::default(),
    }
}

#[test]
fn focus_display_selection() {
    let steam = fake(Some("GAMESCOPE_FOCUSED_APP(CARDINAL) = 769\n"), None);
    assert_eq!(focused_display_with(&steam).as_deref(), Some(":0"));
    assert_eq!(steam.calls.borrow()[0], ("xprop".into(), Some(":0".into())));
    let app = fake(Some("GAMESCOPE_FOCUSED_APP(CARDINAL) = 1234567\n"), None);
    assert_eq!(focused_display_with(&app).as_deref(), Some(":1"));
    let desktop = fake(Some("GAMESCOPE_FOCUSED_APP:  not found.\n"), None);
    assert_eq!(focused_display_with(&desktop), None);
    let none = fake(None, None);
    assert_eq!(focused_display_with(&none), None);
}

/// P3: both semantics of a missing atom expressed explicitly in `focus.rs` (a single source of truth):
/// pad/`focused_display` → `None` (= `$DISPLAY`), the `xdotool_gamescope` mode → `:0`;
/// `paste::select_gamescope_display` returns exactly the same as `focus`.
#[test]
fn focus_gamescope_semantics_shared_with_paste() {
    let cases: [Option<&str>; 7] = [
        Some("GAMESCOPE_FOCUSED_APP(CARDINAL) = 769\n"),
        Some("GAMESCOPE_FOCUSED_APP(CARDINAL) = 1234567\n"),
        Some("GAMESCOPE_FOCUSED_APP(CARDINAL) =\t1234567\n"), // tab before the number
        Some("GAMESCOPE_FOCUSED_APP:  not found.\n"),
        Some(""),
        Some("  \n"),
        None,
    ];
    for out in cases {
        let gs = display_from_xprop(out, MissingAtom::SteamDisplay);
        assert_eq!(
            diktilo_core::paste::select_gamescope_display(out),
            gs.expect("SteamDisplay zawsze daje wyświetlacz"),
            "{out:?}"
        );
        assert_eq!(
            display_from_xprop(out, MissingAtom::InheritDisplay),
            if gs == Some(":1") || out.is_some_and(|o| o.contains("= 769")) {
                gs
            } else {
                None
            },
            "{out:?}"
        );
        let f = Fake {
            xprop: out.map(|o| Box::leak(o.to_owned().into_boxed_str()) as &str),
            xdotool: None,
            calls: RefCell::default(),
        };
        assert_eq!(gamescope_display_with(&f), gs.unwrap(), "{out:?}");
        assert_eq!(
            focused_display_with(&f).as_deref(),
            display_from_xprop(out, MissingAtom::InheritDisplay),
            "{out:?}"
        );
    }
    // tab: an app on :1 (earlier paste.rs split only on a space → :0)
    assert_eq!(
        diktilo_core::paste::select_gamescope_display(Some("X(CARDINAL) =\t42")),
        ":1"
    );
}

#[test]
fn focus_class_lowercase_on_display() {
    let f = fake(
        Some("GAMESCOPE_FOCUSED_APP(CARDINAL) = 42\n"),
        Some("Vivaldi-Stable\n"),
    );
    assert_eq!(
        focused_app_class_with(&f).as_deref(),
        Some("vivaldi-stable")
    );
    assert_eq!(f.calls.borrow()[1], ("xdotool".into(), Some(":1".into())));
    assert_eq!(focused_class_with(&fake(None, Some("  \n")), None), None);
    assert_eq!(focused_class_with(&fake(None, None), Some(":0")), None);
}

fn key(code: u16, value: i32) -> Vec<u8> {
    InputEvent {
        type_: EV_KEY,
        code,
        value,
    }
    .to_bytes()
}

async fn collect(backend: PadBackend, n: usize) -> Vec<HotkeyEvent> {
    let mut s = Box::new(backend)
        .start(HotkeySpec::parse("F9").unwrap())
        .await
        .unwrap();
    let mut out = Vec::new();
    for _ in 0..n {
        let ev = tokio::time::timeout(Duration::from_secs(5), s.recv())
            .await
            .expect("timeout")
            .expect("koniec strumienia");
        out.push(ev);
    }
    out
}

/// Like [`collect`], then checks that nothing more arrives for a while (e.g. a chord that is not supposed to dictate).
async fn collect_exactly(backend: PadBackend, n: usize) -> Vec<HotkeyEvent> {
    let mut s = Box::new(backend)
        .start(HotkeySpec::parse("F9").unwrap())
        .await
        .unwrap();
    let mut out = Vec::new();
    for _ in 0..n {
        let ev = tokio::time::timeout(Duration::from_secs(5), s.recv())
            .await
            .expect("timeout")
            .expect("koniec strumienia");
        out.push(ev);
    }
    let extra = tokio::time::timeout(Duration::from_millis(400), s.recv()).await;
    assert!(matches!(extra, Err(_) | Ok(None)), "nadmiarowe zdarzenie: {extra:?} (po {out:?})");
    out
}

/// Deck state report (64 B) with set bits (byte, bit); View = (9, 4), ≡ = (9, 6).
fn deck_report(bits: &[(usize, u8)]) -> Vec<u8> {
    let mut r = vec![0u8; DECK_REPORT_LEN];
    r[..3].copy_from_slice(&[0x01, 0x00, 0x09]);
    for &(byte, bit) in bits {
        r[byte] |= 1 << bit;
    }
    r
}

#[tokio::test]
async fn backend_evdev_file_toggle_ptt() {
    let d = tmpdir("be-evdev");
    let p = d.join("event16");
    let (l3, r3) = (
        btn_code("BTN_THUMBL").unwrap(),
        btn_code("BTN_THUMBR").unwrap(),
    );
    let mut data = Vec::new();
    for _ in 0..2 {
        data.extend(key(l3, 1));
        data.extend(key(r3, 1));
        data.extend(key(r3, 0));
        data.extend(key(l3, 0));
    }
    std::fs::write(&p, data).unwrap();
    let dev = PadDevice::Evdev(InputDevice {
        name: "DualSense".into(),
        path: p,
    });
    // L3+R3 with a hold (the built-in default since TASK-88 is View+Menu as a toggle)
    let map = ButtonMap::from_json(
        r#"{"domyslnie": ["BTN_THUMBL", "BTN_THUMBR"], "tryb": {"domyslnie": "trzymaj"}}"#,
    )
    .unwrap();
    let b = PadBackend::with_devices(vec![dev], map, HotkeyMode::PushToTalk, || {
        Some("steam".into())
    });
    assert_eq!(
        collect(b, 2).await,
        vec![HotkeyEvent::Pressed, HotkeyEvent::Released]
    );
}

#[tokio::test]
async fn backend_deck_hidraw_file_toggle_mode_per_app() {
    let d = tmpdir("be-deck");
    let p = d.join("hidraw2");
    let mut data = Vec::new();
    // Konsole: two View taps (9,4) — since PC-020 like everywhere (until 2026-11-28 View + ≡, earlier L2, before TASK-88 △);
    // reports from a file are read in microseconds, so the release fits within the tap threshold
    for bits in [&[(9, 4)][..], &[][..], &[(9, 4)][..], &[][..]] {
        data.extend(deck_report(bits));
    }
    std::fs::write(&p, data).unwrap();
    let b = PadBackend::with_devices(
        vec![PadDevice::DeckHidraw(p)],
        ButtonMap::default(),
        HotkeyMode::Toggle,
        || Some("konsole".into()),
    );
    assert_eq!(
        collect(b, 4).await,
        vec![
            HotkeyEvent::Pressed,
            HotkeyEvent::Released,
            HotkeyEvent::Pressed,
            HotkeyEvent::Released
        ]
    );
}

/// PC-020: on the Deck with `push_to_talk` a View tap dictates (`Tap` on release), also in Konsole; the chord
/// View + ≡ (in one report and one after another) and ≡ alone do nothing.
#[tokio::test]
async fn backend_deck_view_tap_dictates_and_view_menu_chord_is_free() {
    let d = tmpdir("be-deck-tap");
    let (view, menu) = ((9, 4), (9, 6));
    let mut data = Vec::new();
    for bits in [
        &[view, menu][..], // a chord in one report
        &[][..],
        &[view][..], // a chord one after another: View, then ≡, released in the opposite order
        &[view, menu][..],
        &[menu][..],
        &[][..],
        &[menu][..], // ≡ alone (a tap is the keyboard from frapo, not dictation)
        &[][..],
        &[view][..], // a View tap = the only dictation
        &[][..],
    ] {
        data.extend(deck_report(bits));
    }
    for (i, class) in ["steam", "konsole"].into_iter().enumerate() {
        let p = d.join(format!("hidraw{}", 4 + i));
        std::fs::write(&p, &data).unwrap();
        let b = PadBackend::with_devices(
            vec![PadDevice::DeckHidraw(p)],
            ButtonMap::default(),
            HotkeyMode::PushToTalk,
            move || Some(class.into()),
        );
        assert_eq!(collect_exactly(b, 1).await, vec![HotkeyEvent::Tap], "{class}");
    }
}

/// TASK-100: a pad that disappears while the combo is held ends the recording ("hold and speak").
#[tokio::test]
async fn backend_pad_lost_while_held_sends_a_release() {
    let d = tmpdir("be-lost");
    let p = d.join("event17");
    let mut data = key(btn_code("BTN_THUMBL").unwrap(), 1);
    data.extend(key(btn_code("BTN_THUMBR").unwrap(), 1));
    std::fs::write(&p, data).unwrap();
    let dev = PadDevice::Evdev(InputDevice { name: "DualSense".into(), path: p });
    let map = ButtonMap::from_json(
        r#"{"domyslnie": ["BTN_THUMBL", "BTN_THUMBR"], "tryb": {"domyslnie": "trzymaj"}}"#,
    )
    .unwrap();
    let b = PadBackend::with_devices(vec![dev], map, HotkeyMode::PushToTalk, || None);
    assert_eq!(collect_exactly(b, 2).await, vec![HotkeyEvent::Pressed, HotkeyEvent::Released]);
}

/// TASK-100: View held when the controller disappears is not a tap — nobody released it.
#[tokio::test]
async fn backend_pad_lost_with_view_down_does_not_dictate() {
    let d = tmpdir("be-lost-tap");
    let p = d.join("hidraw7");
    std::fs::write(&p, deck_report(&[(9, 4)])).unwrap();
    let b = PadBackend::with_devices(
        vec![PadDevice::DeckHidraw(p)],
        ButtonMap::default(),
        HotkeyMode::PushToTalk,
        || None,
    );
    assert_eq!(collect_exactly(b, 0).await, vec![]);
}

/// TASK-100: the same button on two pads is two buttons.
#[test]
fn buttons_of_two_pads_do_not_mix() {
    use diktilo_core::hotkey::pad::{PadKind, PadMatcher, PadMatchers, PadPress};
    let (l3, r3) = (btn_code("BTN_THUMBL").unwrap(), btn_code("BTN_THUMBR").unwrap());
    let map = ButtonMap::from_json(
        r#"{"domyslnie": ["BTN_THUMBL", "BTN_THUMBR"], "tryb": {"domyslnie": "trzymaj"}}"#,
    )
    .unwrap();
    let mut m = PadMatchers::new(PadMatcher::new(map, HotkeyMode::PushToTalk).with_hold(true));
    let at = std::time::Instant::now();
    let press = |dev: &str, code: u16, pressed: bool, down: &[u16]| PadPress {
        device: dev.into(),
        code,
        pressed,
        down: down.iter().copied().collect(),
        at,
        kind: PadKind::Pad,
        lost: false,
    };
    assert!(m.feed(&press("a", l3, true, &[l3]), || None).is_empty());
    assert!(m.feed(&press("b", r3, true, &[r3]), || None).is_empty(), "akord z dwóch padów to nie akord");
    assert_eq!(m.feed(&press("a", r3, true, &[l3, r3]), || None), [HotkeyEvent::Pressed]);
    assert!(m.feed(&press("b", l3, true, &[l3, r3]), || None).is_empty(), "nagranie już trwa");
    assert!(m.feed(&press("b", r3, false, &[l3]), || None).is_empty(), "drugi pad nie kończy nagrania pierwszego");
    assert!(m.feed(&PadPress { lost: true, ..press("b", l3, false, &[]) }, || None).is_empty());
    assert_eq!(m.feed(&PadPress { lost: true, ..press("a", l3, false, &[r3]) }, || None), [HotkeyEvent::Released]);
    assert!(m.feed(&PadPress { lost: true, ..press("a", r3, false, &[]) }, || None).is_empty());
}

#[tokio::test]
async fn backend_start_fails_with_hint_on_denied_device() {
    use std::os::unix::fs::PermissionsExt;
    let d = tmpdir("be-perm");
    let p = d.join("hidraw9");
    std::fs::write(&p, b"").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::File::open(&p).is_ok() {
        return; // root
    }
    let b = PadBackend::with_devices(
        vec![PadDevice::DeckHidraw(p)],
        ButtonMap::default(),
        HotkeyMode::Toggle,
        || None,
    );
    let err = Box::new(b)
        .start(HotkeySpec::parse("F9").unwrap())
        .await
        .unwrap_err();
    assert!(err.to_string().contains("uaccess"), "{err}");
}
