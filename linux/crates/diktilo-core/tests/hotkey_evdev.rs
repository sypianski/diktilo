//! evdev backend (TASK-41): parsing raw `struct input_event`, detecting
//! keyboards from `/proc/bus/input/devices`, modifier matching and the
//! end-to-end backend on a file with synthetic events (without /dev/input).

use diktilo_core::hotkey::evdev::{
    parse_proc_devices, EvdevBackend, InputDevice, InputEvent, KeyMatcher, EV_KEY, INPUT_EVENT_SIZE,
};
use diktilo_core::hotkey::{HotkeyBackend, HotkeyEvent, HotkeySpec};

const EV_SYN: u16 = 0;
const EV_MSC: u16 = 4;
const KEY_F9: u16 = 67;
const KEY_LEFTCTRL: u16 = 29;
const KEY_RIGHTALT: u16 = 100;
const KEY_SPACE: u16 = 57;

fn key(code: u16, value: i32) -> InputEvent {
    InputEvent {
        type_: EV_KEY,
        code,
        value,
    }
}

fn syn() -> InputEvent {
    InputEvent {
        type_: EV_SYN,
        code: 0,
        value: 0,
    }
}

#[test]
fn input_event_layout_64bit() {
    if cfg!(target_pointer_width = "64") {
        assert_eq!(INPUT_EVENT_SIZE, 24);
    }
}

#[test]
fn parse_raw_bytes_with_timestamp() {
    // timeval {sec=1700000000, usec=123456}, EV_KEY, KEY_F9, value=1
    let half = INPUT_EVENT_SIZE / 2 - 4; // size of long
    let mut b = Vec::new();
    match half {
        8 => {
            b.extend_from_slice(&1_700_000_000i64.to_ne_bytes());
            b.extend_from_slice(&123_456i64.to_ne_bytes());
        }
        _ => {
            b.extend_from_slice(&1_700_000_000i32.to_ne_bytes());
            b.extend_from_slice(&123_456i32.to_ne_bytes());
        }
    }
    b.extend_from_slice(&EV_KEY.to_ne_bytes());
    b.extend_from_slice(&KEY_F9.to_ne_bytes());
    b.extend_from_slice(&1i32.to_ne_bytes());
    assert_eq!(InputEvent::parse(&b), Some(key(KEY_F9, 1)));
    assert_eq!(InputEvent::parse(&b[1..]), None);
    let ev = InputEvent {
        type_: EV_MSC,
        code: 4,
        value: -7,
    };
    assert_eq!(InputEvent::parse(&ev.to_bytes()), Some(ev));
}

const PROC: &str = r#"I: Bus=0019 Vendor=0000 Product=0001 Version=0000
N: Name="Power Button"
P: Phys=LNXPWRBN/button/input0
H: Handlers=kbd event0
B: PROP=0
B: EV=3
B: KEY=10000000000000 0

I: Bus=0011 Vendor=0001 Product=0001 Version=ab83
N: Name="AT Translated Set 2 keyboard"
H: Handlers=sysrq kbd leds event3 
B: PROP=0
B: EV=120013
B: KEY=402000000 3803078f800d001 feffffdfffefffff fffffffffffffffe
B: MSC=10
B: LED=7

I: Bus=0003 Vendor=28de Product=1205 Version=0111
N: Name="Valve Software Steam Deck Controller"
H: Handlers=event7 js0
B: PROP=0
B: EV=1b
B: KEY=ffff0000000000 0 0 0 0
B: ABS=3273

I: Bus=0003 Vendor=046d Product=c52b Version=0111
N: Name="Logitech Mouse"
H: Handlers=mouse0 event5
B: EV=17
B: REL=1943
"#;

#[test]
fn proc_devices_selects_keyboards_with_target_key() {
    let devs = parse_proc_devices(PROC, KEY_F9);
    assert_eq!(
        devs,
        vec![InputDevice {
            name: "AT Translated Set 2 keyboard".into(),
            path: "/dev/input/event3".into(),
        }]
    );
        // KEY_POWER (116) has only the power button (and the AT keyboard)
    let power: Vec<_> = parse_proc_devices(PROC, 116)
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert!(power.contains(&"Power Button".to_string()));
    assert!(parse_proc_devices("", KEY_F9).is_empty());
}

#[test]
fn matcher_plain_key_with_repeat() {
    let mut m = KeyMatcher::new(HotkeySpec::parse("F9").unwrap());
    assert_eq!(m.feed(syn()), None);
    assert_eq!(m.feed(key(KEY_F9, 1)), Some(HotkeyEvent::Pressed));
    assert_eq!(m.feed(key(KEY_F9, 2)), Some(HotkeyEvent::Pressed)); // repeat → the machine will filter it out
    assert_eq!(m.feed(key(KEY_F9, 0)), Some(HotkeyEvent::Released));
        // repeat/release without activation are ignored
    assert_eq!(m.feed(key(KEY_F9, 2)), None);
    assert_eq!(m.feed(key(KEY_F9, 0)), None);
}

#[test]
fn matcher_requires_exact_modifiers() {
    let mut m = KeyMatcher::new(HotkeySpec::parse("Ctrl+Alt+Space").unwrap());
    assert_eq!(m.feed(key(KEY_SPACE, 1)), None);
    assert_eq!(m.feed(key(KEY_SPACE, 0)), None);
    m.feed(key(KEY_LEFTCTRL, 1));
    assert_eq!(m.feed(key(KEY_SPACE, 1)), None, "brak Alt");
    m.feed(key(KEY_SPACE, 0));
    m.feed(key(KEY_RIGHTALT, 1)); // the right Alt is also an Alt
    assert_eq!(m.feed(key(KEY_SPACE, 1)), Some(HotkeyEvent::Pressed));
        // releasing a modifier midway does not interrupt — the main key counts
    m.feed(key(KEY_LEFTCTRL, 0));
    assert_eq!(m.feed(key(KEY_SPACE, 0)), Some(HotkeyEvent::Released));

    let mut plain = KeyMatcher::new(HotkeySpec::parse("F9").unwrap());
    plain.feed(key(KEY_LEFTCTRL, 1));
    assert_eq!(plain.feed(key(KEY_F9, 1)), None, "Ctrl+F9 ≠ F9");
}

#[tokio::test]
async fn backend_reads_synthetic_device_file() {
    let dir = std::env::temp_dir().join(format!("diktilo-evdev-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("event99");
    let events = [
        key(KEY_LEFTCTRL, 1),
        syn(),
        key(KEY_F9, 1), // Ctrl+F9 — ignored
        key(KEY_F9, 0),
        key(KEY_LEFTCTRL, 0),
        InputEvent {
            type_: EV_MSC,
            code: 4,
            value: 0x3e,
        },
        key(KEY_F9, 1),
        syn(),
        key(KEY_F9, 2),
        key(KEY_F9, 0),
        syn(),
    ];
    let bytes: Vec<u8> = events.iter().flat_map(|e| e.to_bytes()).collect();
    std::fs::write(&path, bytes).unwrap();

    let backend = EvdevBackend::with_devices(vec![InputDevice {
        name: "fake".into(),
        path: path.clone(),
    }]);
    assert_eq!(backend.name(), "evdev");
    let mut stream = Box::new(backend)
        .start(HotkeySpec::parse("F9").unwrap())
        .await
        .unwrap();
    let mut got = Vec::new();
    while let Some(ev) = stream.recv().await {
        got.push(ev);
    }
    assert_eq!(
        got,
        [
            HotkeyEvent::Pressed,
            HotkeyEvent::Pressed,
            HotkeyEvent::Released
        ]
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// TASK-100: keys held on a keyboard that disappears are released, those on another one stay.
#[test]
fn lost_keyboard_releases_only_its_own_keys() {
    let mut m = KeyMatcher::new(HotkeySpec::parse("Ctrl+F9").unwrap());
    assert_eq!(m.feed_from(0, key(KEY_LEFTCTRL, 1)), None);
    assert_eq!(m.feed_from(1, key(KEY_F9, 1)), Some(HotkeyEvent::Pressed), "Ctrl z innej klawiatury");
    assert_eq!(m.feed_from(0, key(KEY_F9, 0)), None, "to nie ten klawisz jest trzymany");
    assert_eq!(m.device_lost(0), None);
    assert_eq!(m.device_lost(1), Some(HotkeyEvent::Released));
    assert_eq!(m.device_lost(1), None);
    // the lost Ctrl is no longer held
    assert_eq!(m.feed_from(2, key(KEY_F9, 1)), None);
}

#[tokio::test]
async fn keyboard_unplugged_while_the_shortcut_is_held_sends_a_release() {
    let dir = std::env::temp_dir().join(format!("diktilo-evdev-lost-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("event98");
    std::fs::write(&path, key(KEY_F9, 1).to_bytes()).unwrap();
    let backend = EvdevBackend::with_devices(vec![InputDevice { name: "fake".into(), path }]);
    let mut stream = Box::new(backend).start(HotkeySpec::parse("F9").unwrap()).await.unwrap();
    assert_eq!(stream.recv().await, Some(HotkeyEvent::Pressed));
    assert_eq!(stream.recv().await, Some(HotkeyEvent::Released));
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn backend_missing_device_gives_error() {
    let backend = EvdevBackend::with_devices(vec![InputDevice {
        name: "brak".into(),
        path: "/nonexistent/diktilo/event0".into(),
    }]);
    assert!(Box::new(backend)
        .start(HotkeySpec::parse("F9").unwrap())
        .await
        .is_err());
}
