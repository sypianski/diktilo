//! evdev backend: direct reading of `struct input_event` from `/dev/input/event*`.
//!
//! No libevdev/udev and no ioctl: keyboards are detected from `/proc/bus/input/devices`
//! (the `B: KEY=` bitmap must contain the target key), and events are read as raw
//! 24 B records (64-bit: `timeval` 16 B + `type` u16 + `code` u16 + `value` i32).
//! We do not do `EVIOCGRAB` — the key also reaches the active window (hence F9 by default).
//! Works regardless of the session (Wayland, X11, console), requires read permission on the devices:
//! the `input` group.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use tokio::sync::mpsc;

use super::spec::{HotkeySpec, Modifiers, ALT_CODES, CTRL_CODES, SHIFT_CODES, SUPER_CODES};
use super::{BoxFuture, HotkeyBackend, HotkeyEvent, HotkeyStream};
use crate::error::{Error, Result};

pub const EV_KEY: u16 = 0x01;
pub const PROC_DEVICES: &str = "/proc/bus/input/devices";

/// Size of `struct input_event` on this architecture (`timeval` = 2 × `long`).
pub const INPUT_EVENT_SIZE: usize = 2 * std::mem::size_of::<std::ffi::c_long>() + 8;

/// Hint for missing permissions.
pub const PERMISSION_HINT: &str = "brak prawa odczytu /dev/input/event* — dodaj użytkownika \
do grupy input (Steam Deck: `sudo usermod -aG input deck`, potem wyloguj się i zaloguj \
ponownie / restart) albo użyj portalu GlobalShortcuts (sesja KDE)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputEvent {
    pub type_: u16,
    pub code: u16,
    pub value: i32,
}

impl InputEvent {
        /// Parses one record (`INPUT_EVENT_SIZE` bytes, native byte order).
    pub fn parse(buf: &[u8]) -> Option<Self> {
        if buf.len() != INPUT_EVENT_SIZE {
            return None;
        }
        let o = INPUT_EVENT_SIZE - 8;
        Some(Self {
            type_: u16::from_ne_bytes([buf[o], buf[o + 1]]),
            code: u16::from_ne_bytes([buf[o + 2], buf[o + 3]]),
            value: i32::from_ne_bytes([buf[o + 4], buf[o + 5], buf[o + 6], buf[o + 7]]),
        })
    }

        /// Serialisation to bytes (timestamp = 0) — for tests and fake devices.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = vec![0u8; INPUT_EVENT_SIZE - 8];
        v.extend_from_slice(&self.type_.to_ne_bytes());
        v.extend_from_slice(&self.code.to_ne_bytes());
        v.extend_from_slice(&self.value.to_ne_bytes());
        v
    }
}

/// A device from `/proc/bus/input/devices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    pub name: String,
    /// e.g. `/dev/input/event3`
    pub path: PathBuf,
}

/// Picks from `/proc/bus/input/devices` the devices with EV_KEY and the key `key_code`.
pub fn parse_proc_devices(text: &str, key_code: u16) -> Vec<InputDevice> {
    let mut out = Vec::new();
    for block in text.split("\n\n") {
        let mut name = String::new();
        let mut event = None;
        let mut ev_bits = Vec::new();
        let mut key_bits = Vec::new();
        for line in block.lines() {
            if let Some(n) = line.strip_prefix("N: Name=") {
                name = n.trim().trim_matches('"').to_owned();
            } else if let Some(h) = line.strip_prefix("H: Handlers=") {
                event = h.split_whitespace().find(|t| {
                    t.strip_prefix("event")
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                });
            } else if let Some(b) = line.strip_prefix("B: EV=") {
                ev_bits = parse_bitmap(b);
            } else if let Some(b) = line.strip_prefix("B: KEY=") {
                key_bits = parse_bitmap(b);
            }
        }
        if let Some(ev) = event {
            if bit_set(&ev_bits, EV_KEY as usize) && bit_set(&key_bits, key_code as usize) {
                out.push(InputDevice {
                    name,
                    path: Path::new("/dev/input").join(ev),
                });
            }
        }
    }
    out
}

/// Kernel bitmap: hex words (size of `long`) from the oldest; returns words from the youngest.
fn parse_bitmap(s: &str) -> Vec<u64> {
    s.split_whitespace()
        .rev()
        .map(|w| u64::from_str_radix(w, 16).unwrap_or(0))
        .collect()
}

fn bit_set(words: &[u64], bit: usize) -> bool {
    let wbits = 8 * std::mem::size_of::<std::ffi::c_long>();
    words
        .get(bit / wbits)
        .is_some_and(|w| (w >> (bit % wbits)) & 1 == 1)
}

/// Matching a shortcut on the `InputEvent` stream (a shared modifier state from
/// all keyboards). Requires exactly the given set of modifiers (e.g. "F9"
/// does not fire on Ctrl+F9). After activation, releasing a modifier does not end
/// the recording — only releasing the main key does.
#[derive(Debug, Clone)]
pub struct KeyMatcher {
    spec: HotkeySpec,
    /// Held modifiers: (device, code).
    held: HashSet<(usize, u16)>,
    /// The device on which the shortcut is held (the last one that pressed it).
    active: Option<usize>,
}

impl KeyMatcher {
    pub fn new(spec: HotkeySpec) -> Self {
        Self {
            spec,
            held: HashSet::new(),
            active: None,
        }
    }

    fn held_modifiers(&self) -> Modifiers {
        let any = |codes: &[u16; 2]| self.held.iter().any(|(_, c)| codes.contains(c));
        Modifiers {
            ctrl: any(&CTRL_CODES),
            alt: any(&ALT_CODES),
            shift: any(&SHIFT_CODES),
            super_: any(&SUPER_CODES),
        }
    }

        /// value: 0 = release, 1 = press, 2 = auto-repeat (passed on as
        /// `Pressed`; the state machine will filter it out).
    pub fn feed(&mut self, ev: InputEvent) -> Option<HotkeyEvent> {
        self.feed_from(0, ev)
    }

    /// The device is gone, so its keys will never be released: forgets them, and when the shortcut was held
    /// on it, returns `Released`.
    pub fn device_lost(&mut self, device: usize) -> Option<HotkeyEvent> {
        self.held.retain(|(d, _)| *d != device);
        (self.active == Some(device)).then(|| {
            self.active = None;
            HotkeyEvent::Released
        })
    }

    /// Like [`Self::feed`], for one of several keyboards.
    pub fn feed_from(&mut self, device: usize, ev: InputEvent) -> Option<HotkeyEvent> {
        if ev.type_ != EV_KEY {
            return None;
        }
        if ev.code == self.spec.key_code {
            return match ev.value {
                1 if self.held_modifiers() == self.spec.modifiers => {
                    self.active = Some(device);
                    Some(HotkeyEvent::Pressed)
                }
                2 if self.active == Some(device) => Some(HotkeyEvent::Pressed),
                0 if self.active == Some(device) => {
                    self.active = None;
                    Some(HotkeyEvent::Released)
                }
                _ => None,
            };
        }
        if HotkeySpec::is_modifier_code(ev.code) {
            match ev.value {
                0 => {
                    self.held.remove(&(device, ev.code));
                }
                _ => {
                    self.held.insert((device, ev.code));
                }
            }
        }
        None
    }
}

/// What a reader thread reports.
enum Raw {
    Key(usize, InputEvent),
    /// End of reading (the device was disconnected).
    Lost(usize),
}

pub struct EvdevBackend {
    devices: Vec<InputDevice>,
}

impl EvdevBackend {
        /// Detects keyboards with the shortcut key and checks whether they can be opened.
    pub fn probe(spec: &HotkeySpec) -> Result<Self> {
        let text = std::fs::read_to_string(PROC_DEVICES).map_err(|e| {
            Error::Io(std::io::Error::new(
                e.kind(),
                format!("evdev: nie można odczytać {PROC_DEVICES}: {e}"),
            ))
        })?;
        Self::probe_from(&text, spec)
    }

    fn probe_from(text: &str, spec: &HotkeySpec) -> Result<Self> {
        let found = parse_proc_devices(text, spec.key_code);
        if found.is_empty() {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "evdev: brak klawiatury z klawiszem {} w {PROC_DEVICES}",
                    spec
                ),
            )));
        }
        let mut readable = Vec::new();
        let mut denied = Vec::new();
        for d in found {
            match std::fs::File::open(&d.path) {
                Ok(_) => readable.push(d),
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    denied.push(d.path.display().to_string())
                }
                Err(e) => tracing::debug!(path = %d.path.display(), %e, "evdev: pomijam"),
            }
        }
        if readable.is_empty() {
            let kind = if denied.is_empty() {
                std::io::ErrorKind::NotFound
            } else {
                std::io::ErrorKind::PermissionDenied
            };
            let detail = if denied.is_empty() {
                "nie udało się otworzyć żadnego urządzenia".to_owned()
            } else {
                format!("{PERMISSION_HINT} (odmowa: {})", denied.join(", "))
            };
            return Err(Error::Io(std::io::Error::new(
                kind,
                format!("evdev: {detail}"),
            )));
        }
        Ok(Self { devices: readable })
    }

        /// Backend on explicit paths (tests with fake files / FIFOs).
    pub fn with_devices(devices: Vec<InputDevice>) -> Self {
        Self { devices }
    }

    pub fn devices(&self) -> &[InputDevice] {
        &self.devices
    }
}

impl HotkeyBackend for EvdevBackend {
    fn name(&self) -> &'static str {
        "evdev"
    }

    fn start(self: Box<Self>, spec: HotkeySpec) -> BoxFuture<'static, Result<HotkeyStream>> {
        Box::pin(async move {
            let (raw_tx, mut raw_rx) = mpsc::channel::<Raw>(256);
            for (id, dev) in self.devices.iter().enumerate() {
                let mut file = std::fs::File::open(&dev.path).map_err(|e| {
                    let hint = if e.kind() == std::io::ErrorKind::PermissionDenied {
                        format!(" — {PERMISSION_HINT}")
                    } else {
                        String::new()
                    };
                    Error::Io(std::io::Error::new(
                        e.kind(),
                        format!("evdev: {}: {e}{hint}", dev.path.display()),
                    ))
                })?;
                let tx = raw_tx.clone();
                let path = dev.path.clone();
                                // A blocking thread per device; it ends when the receiver goes away
                                // (on the next event) or the device is disconnected.
                std::thread::Builder::new()
                    .name(format!("evdev-{}", path.display()))
                    .spawn(move || {
                        let mut buf = vec![0u8; INPUT_EVENT_SIZE];
                        loop {
                            if let Err(e) = file.read_exact(&mut buf) {
                                tracing::warn!(path = %path.display(), %e, "evdev: koniec odczytu");
                                // keys held on this device will not send a release any more
                                let _ = tx.blocking_send(Raw::Lost(id));
                                return;
                            }
                            if let Some(ev) = InputEvent::parse(&buf) {
                                if ev.type_ == EV_KEY && tx.blocking_send(Raw::Key(id, ev)).is_err() {
                                    return;
                                }
                            }
                        }
                    })?;
            }
            drop(raw_tx);
            let (tx, rx) = mpsc::channel(64);
            let mut matcher = KeyMatcher::new(spec);
            let task = tokio::spawn(async move {
                while let Some(raw) = raw_rx.recv().await {
                    let event = match raw {
                        Raw::Key(id, ev) => matcher.feed_from(id, ev),
                        Raw::Lost(id) => matcher.device_lost(id),
                    };
                    if let Some(h) = event {
                        if tx.send(h).await.is_err() {
                            return;
                        }
                    }
                }
            });
            Ok(HotkeyStream::new(rx, task))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_from_without_matching_device_is_not_found() {
        let spec = HotkeySpec::parse("F9").unwrap();
        let Err(Error::Io(e)) = EvdevBackend::probe_from("", &spec) else {
            panic!("oczekiwano błędu")
        };
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
    }
}
