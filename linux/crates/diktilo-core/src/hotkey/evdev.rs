//! Backend evdev: bezpośredni odczyt `struct input_event` z `/dev/input/event*`.
//!
//! Bez libevdev/udev i bez ioctl: klawiatury wykrywane są z `/proc/bus/input/devices`
//! (bitmapa `B: KEY=` musi zawierać klawisz docelowy), a zdarzenia czytane jako surowe
//! rekordy 24 B (64-bit: `timeval` 16 B + `type` u16 + `code` u16 + `value` i32).
//! Nie robimy `EVIOCGRAB` — klawisz trafia też do aktywnego okna (dlatego domyślnie F9).
//! Działa niezależnie od sesji (Wayland, X11, konsola), wymaga prawa odczytu urządzeń:
//! grupa `input`.

use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use tokio::sync::mpsc;

use super::spec::{HotkeySpec, Modifiers, ALT_CODES, CTRL_CODES, SHIFT_CODES, SUPER_CODES};
use super::{BoxFuture, HotkeyBackend, HotkeyEvent, HotkeyStream};
use crate::error::{Error, Result};

pub const EV_KEY: u16 = 0x01;
pub const PROC_DEVICES: &str = "/proc/bus/input/devices";

/// Rozmiar `struct input_event` na tej architekturze (`timeval` = 2 × `long`).
pub const INPUT_EVENT_SIZE: usize = 2 * std::mem::size_of::<std::ffi::c_long>() + 8;

/// Podpowiedź przy braku uprawnień.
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
    /// Parsuje jeden rekord (`INPUT_EVENT_SIZE` bajtów, kolejność natywna).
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

    /// Serializacja do bajtów (znacznik czasu = 0) — do testów i fałszywych urządzeń.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = vec![0u8; INPUT_EVENT_SIZE - 8];
        v.extend_from_slice(&self.type_.to_ne_bytes());
        v.extend_from_slice(&self.code.to_ne_bytes());
        v.extend_from_slice(&self.value.to_ne_bytes());
        v
    }
}

/// Urządzenie z `/proc/bus/input/devices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDevice {
    pub name: String,
    /// np. `/dev/input/event3`
    pub path: PathBuf,
}

/// Wybiera z `/proc/bus/input/devices` urządzenia z EV_KEY i klawiszem `key_code`.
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

/// Bitmapa jądra: słowa hex (rozmiar `long`) od najstarszego; zwraca słowa od najmłodszego.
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

/// Dopasowanie skrótu na strumieniu `InputEvent` (wspólny stan modyfikatorów ze
/// wszystkich klawiatur). Wymaga dokładnie zadanego zestawu modyfikatorów (np. „F9”
/// nie odpala się na Ctrl+F9). Po aktywacji puszczenie modyfikatora nie kończy
/// nagrania — dopiero puszczenie klawisza głównego.
#[derive(Debug, Clone)]
pub struct KeyMatcher {
    spec: HotkeySpec,
    held: HashSet<u16>,
    active: bool,
}

impl KeyMatcher {
    pub fn new(spec: HotkeySpec) -> Self {
        Self {
            spec,
            held: HashSet::new(),
            active: false,
        }
    }

    fn held_modifiers(&self) -> Modifiers {
        let any = |codes: &[u16; 2]| codes.iter().any(|c| self.held.contains(c));
        Modifiers {
            ctrl: any(&CTRL_CODES),
            alt: any(&ALT_CODES),
            shift: any(&SHIFT_CODES),
            super_: any(&SUPER_CODES),
        }
    }

    /// value: 0 = puszczenie, 1 = wciśnięcie, 2 = auto-repeat (przekazywane jako
    /// `Pressed`; maszyna stanów je odfiltruje).
    pub fn feed(&mut self, ev: InputEvent) -> Option<HotkeyEvent> {
        if ev.type_ != EV_KEY {
            return None;
        }
        if ev.code == self.spec.key_code {
            return match ev.value {
                1 if self.held_modifiers() == self.spec.modifiers => {
                    self.active = true;
                    Some(HotkeyEvent::Pressed)
                }
                2 if self.active => Some(HotkeyEvent::Pressed),
                0 if self.active => {
                    self.active = false;
                    Some(HotkeyEvent::Released)
                }
                _ => None,
            };
        }
        if HotkeySpec::is_modifier_code(ev.code) {
            match ev.value {
                0 => {
                    self.held.remove(&ev.code);
                }
                _ => {
                    self.held.insert(ev.code);
                }
            }
        }
        None
    }
}

pub struct EvdevBackend {
    devices: Vec<InputDevice>,
}

impl EvdevBackend {
    /// Wykrywa klawiatury z klawiszem skrótu i sprawdza, czy da się je otworzyć.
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

    /// Backend na jawnych ścieżkach (testy z fałszywymi plikami / FIFO).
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
            let (raw_tx, mut raw_rx) = mpsc::channel::<InputEvent>(256);
            for dev in &self.devices {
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
                // Wątek blokujący na urządzenie; kończy się, gdy odbiorca zniknie
                // (przy następnym zdarzeniu) albo urządzenie zostanie odłączone.
                std::thread::Builder::new()
                    .name(format!("evdev-{}", path.display()))
                    .spawn(move || {
                        let mut buf = vec![0u8; INPUT_EVENT_SIZE];
                        loop {
                            if let Err(e) = file.read_exact(&mut buf) {
                                tracing::warn!(path = %path.display(), %e, "evdev: koniec odczytu");
                                return;
                            }
                            if let Some(ev) = InputEvent::parse(&buf) {
                                if ev.type_ == EV_KEY && tx.blocking_send(ev).is_err() {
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
                while let Some(ev) = raw_rx.recv().await {
                    if let Some(h) = matcher.feed(ev) {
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
