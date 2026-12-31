//! Gamepad backend (TASK-49): DualSense via evdev + the Steam Deck's built-in controller via
//! raw hidraw reports. Port of the `Pads` class and `load_buttons()` from
//! the old Python client (`diktilo.py`).
//!
//! - **DualSense** (USB/Bluetooth): devices from `/proc/bus/input/devices` whose name
//!   contains "DualSense", "Wireless Controller" or "8BitDo" (excluding "Motion Sensors"/"Touchpad");
//!   one thread per device reads raw `struct input_event` (like [`super::evdev`]).
//! - **Deck controller** (`28DE:1205`): Steam keeps it for itself and evdev stays silent, but
//!   raw hidraw reports (64 B, ~250/s) can be read in parallel by any user process.
//!   Device: `/sys/class/hidraw/hidraw*/device/uevent` with `28DE:00001205`; of the three
//!   USB interfaces only the last one (`…:1.2`) reports button state.
//! - **Combos**: a shortcut = all buttons from the list pressed together; it fires the moment
//!   the last missing one is pressed, provided all were pressed within [`CHORD_WINDOW`]
//!   (TASK-88: ≡ held for the cheat sheet + View pressed later does not start dictation).
//! - **Tap** (PC-020, TASK-93): on the Deck controller a tap of View dictates (released < [`TAP_MAX`] without
//!   any other button), on a regular gamepad Select + Start; defaults are separate per [`PadKind`].
//! - **Per-app mode** (TASK-88, PC-006): with `hotkey_mode = "push_to_talk"` a combo in
//!   `przelacznik` (toggle) mode (built-in default, View + ≡) sends [`HotkeyEvent::Tap`] — one
//!   press starts, the second ends — while in `trzymaj` (hold) mode (not used by the built-in
//!   defaults; selected in `przyciski.json`) it records for as long as it is held. `hotkey_mode = "toggle"` toggles on every combo ([`PadToggle`]).
//! - **Per app**: `~/.config/diktilo/przyciski.json` in the old client's format
//!   (`{"domyslnie": [...], "aplikacje": {"konsole": [...]}, "tryb": {"domyslnie": "przelacznik",
//!   "aplikacje": {"konsole": "trzymaj"}}}`), key = class of the focused window ([`crate::focus`]);
//!   an empty list disables the gamepad in that app.
//! - **Hotplug**: re-detection every [`RESCAN_INTERVAL`] (a Bluetooth gamepad connected later,
//!   disconnect and return).
//!
//! No `EVIOCGRAB` and no locks: the old Python service (`diktilo.service`) can read the same
//! devices in parallel. Requires read permission: on SteamOS an ACL (`uaccess`) for the `deck` user
//! from Steam's udev rules, off the Deck the `input` group (evdev) / a udev rule (hidraw).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::mpsc;

use super::evdev::{InputDevice, InputEvent, EV_KEY, INPUT_EVENT_SIZE, PROC_DEVICES};
use super::machine::HotkeyMode;
use super::spec::HotkeySpec;
use super::{BoxFuture, HotkeyBackend, HotkeyEvent, HotkeyStream};
use crate::error::{Error, Result};

/// Button names → codes. The same names for both pads by button POSITION
/// (BTN_NORTH = △ on DualSense = Y on the Deck, BTN_WEST = □ = X). Codes 304–318 as in
/// `input-event-codes.h`; the Deck's back paddles got their own numbers (DualSense has none).
pub const BTN: &[(&str, u16)] = &[
    ("BTN_SOUTH", 304),  // ✕ / A
    ("BTN_EAST", 305),   // ○ / B
    ("BTN_NORTH", 307),  // △ / Y
    ("BTN_WEST", 308),   // □ / X
    ("BTN_TL", 310),     // L1 / L
    ("BTN_TR", 311),     // R1 / R
    ("BTN_TL2", 312),    // L2 (digital)
    ("BTN_TR2", 313),    // R2 (digital)
    ("BTN_SELECT", 314), // Create / View (⧉)
    ("BTN_START", 315),  // Options / Menu (☰)
    ("BTN_MODE", 316),   // PS / Steam
    ("BTN_THUMBL", 317), // L3 (left stick click)
    ("BTN_THUMBR", 318), // R3 (right stick click)
    ("BTN_C", 0x132),    // 8BitDo Ultimate 2C: the left of the two small buttons under the index fingers ("L4")
    ("BTN_Z", 0x135),    // 8BitDo Ultimate 2C: the right one ("R4"); this pad has no back paddles
    ("DECK_L4", 0x2c0),  // back paddle, upper left
    ("DECK_R4", 0x2c1),  // back paddle, upper right
    ("DECK_L5", 0x2c2),  // back paddle, lower left
    ("DECK_R5", 0x2c3),  // back paddle, lower right
];

/// R2 (`BTN_TR2`): modifier of the feedback shortcut L2+R2+View+Menu — while R2 is held, dictation does not close
/// (View+Menu is the default dictation, also in Konsole and Herdr; R2 is in no dictation set).
pub const FIDBEK_MODIFIER: u16 = 313;

/// Button code by name (`"BTN_NORTH"` → 307); an unknown name → `None`.
pub fn btn_code(name: &str) -> Option<u16> {
    BTN.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

/// Button name by code (for logs and `pad_probe`).
pub fn btn_name(code: u16) -> Option<&'static str> {
    BTN.iter().find(|(_, c)| *c == code).map(|(n, _)| *n)
}

/// Substrings of the evdev name by which we recognise pads: DualSense, DS4 ("Wireless Controller")
/// and 8BitDo (the user's external pad, like `PAD_NAMES` in `diktilo.py`).
pub const PAD_NAMES: &[&str] = &["DualSense", "Wireless Controller", "8BitDo"];
/// DualSense sub-devices that are skipped (gyroscope, touch panel — they have no buttons).
pub const PAD_SKIP: &[&str] = &["Motion Sensors", "Touchpad"];

/// HID identifier of the Deck controller in `uevent` (`HID_ID=0003:000028DE:00001205`):
/// vendor Valve `28DE`, product `1205` (Steam Deck).
pub const DECK_HID: &str = "28DE:00001205";
/// The USB interface that reports state (the third of three: `…:1.0`, `…:1.1`, `…:1.2`).
pub const DECK_INTERFACE_SUFFIX: &str = ":1.2";
/// The hidraw class directory in sysfs.
pub const SYS_HIDRAW: &str = "/sys/class/hidraw";
/// Length of the Deck controller's input report.
pub const DECK_REPORT_LEN: usize = 64;
/// State report header: byte 0 = 0x01 (type), byte 1 = 0x00, byte 2 = 0x09
/// (`ID_CONTROLLER_DECK_STATE` in the kernel's `hid-steam` driver).
pub const DECK_REPORT_HEADER: [u8; 3] = [0x01, 0x00, 0x09];
/// Report bytes 8..14 carry the button bitmap (we compare them to skip reports with no change).
pub const DECK_BUTTONS_RANGE: std::ops::Range<usize> = 8..14;

/// (report byte, bit, button) — layout as in `hid-steam` (`steam_do_deck_input_event`).
/// Y/X named by position so they match DualSense △/□.
pub const DECK_BITS: &[(usize, u8, &str)] = &[
        // byte 8: triggers and face buttons
    (8, 0, "BTN_TR2"),   // R2 pressed all the way
    (8, 1, "BTN_TL2"),   // L2 pressed all the way
    (8, 2, "BTN_TR"),    // R1
    (8, 3, "BTN_TL"),    // L1
    (8, 4, "BTN_NORTH"), // Y (top)
    (8, 5, "BTN_EAST"),  // B (right)
    (8, 6, "BTN_WEST"),  // X (left)
    (8, 7, "BTN_SOUTH"), // A (bottom)
        // byte 9: (bits 0–3 = d-pad, skipped) View, Menu, lower left paddle
    (9, 4, "BTN_SELECT"), // View (⧉)
    (9, 6, "BTN_START"),  // Menu (☰)
    (9, 7, "DECK_L5"),    // back paddle L5
        // byte 10: lower right paddle, L3
    (10, 0, "DECK_R5"),    // back paddle R5
    (10, 6, "BTN_THUMBL"), // L3 — left stick click
        // byte 11: R3
    (11, 2, "BTN_THUMBR"), // R3 — right stick click
        // byte 13: upper paddles
    (13, 1, "DECK_L4"), // back paddle L4
    (13, 2, "DECK_R4"), // back paddle R4
];

/// How many seconds between scans for new/disconnected pads (as in Python).
pub const RESCAN_INTERVAL: Duration = Duration::from_secs(3);

/// Chord window (TASK-88): a combo of two or more buttons fires only if ALL
/// of its buttons were pressed within this time. On the Deck a held ≡ (> 400 ms, the Steam Input layout
/// sends F1) opens the shortcut cheat sheet — View pressed on top of an already held ≡ must not then start
/// dictation. 200 ms: comfortable for two thumbs, and well below the 400 ms hold threshold.
pub const CHORD_WINDOW: Duration = Duration::from_millis(200);

/// Longest tap (PC-020 in the steamdeck repo): View released sooner than this many ms is a tap =
/// dictation; longer is a hold, which in the Steam Input layout opens the shortcut cheat sheet (PC-016). The same
/// threshold as `LONG_S` in frapo (`frapo.py`, the pad daemon of konsoleto).
pub const TAP_MAX: Duration = Duration::from_millis(400);

/// Hint for missing permissions to the pad devices.
pub const PAD_PERMISSION_HINT: &str = "brak prawa odczytu urządzenia pada. Na Steam Decku \
(SteamOS) reguły udev Steama nadają ACL (uaccess) dla usera deck zalogowanego w sesji — \
sprawdź `getfacl /dev/hidrawN` / `getfacl /dev/input/eventN` i uruchom diktilo w sesji \
użytkownika (nie przez ssh/su). Poza Deckiem: DualSense przez evdev wymaga grupy input \
(`sudo usermod -aG input $USER`, potem ponowne zalogowanie), hidraw — reguły udev z \
TAG+=\"uaccess\"";

// ── przyciski.json ───────────────────────────────────────────────────────────

/// Default path of the buttons file: `~/.config/diktilo/przyciski.json`.
pub fn default_buttons_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("diktilo").join("przyciski.json"))
}

#[derive(Debug, Deserialize)]
struct ButtonsFile {
    domyslnie: Option<PerKindFile<Vec<String>>>,
    aplikacje: Option<HashMap<String, Vec<String>>>,
    tryb: Option<ModesFile>,
}

/// The `tryb` (mode) section in `przyciski.json` (TASK-88): `{"domyslnie": "przelacznik", "aplikacje": {"konsole": "trzymaj"}}`;
/// since PC-020 `domyslnie` can also be `{"deck": "stukniecie", "pad": "przelacznik"}`.
#[derive(Debug, Deserialize)]
struct ModesFile {
    domyslnie: Option<PerKindFile<String>>,
    aplikacje: Option<HashMap<String, String>>,
}

/// One value for all pads, or separate ones for the Deck controller and regular pads (like the `fidbek` section).
/// A missing key in the object = the built-in value for that kind.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum PerKindFile<T> {
    Both(T),
    Kinds { deck: Option<T>, pad: Option<T> },
}

impl<T> PerKindFile<T> {
        /// (Deck, regular pad).
    fn split(&self) -> (Option<&T>, Option<&T>) {
        match self {
            Self::Both(v) => (Some(v), Some(v)),
            Self::Kinds { deck, pad } => (deck.as_ref(), pad.as_ref()),
        }
    }
}

/// Device kind: the Deck's built-in controller (hidraw) or a regular pad (evdev).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PadKind {
    Deck,
    Pad,
}

impl PadKind {
    pub fn of(dev: &PadDevice) -> Self {
        match dev {
            PadDevice::DeckHidraw(_) => Self::Deck,
            PadDevice::Evdev(_) => Self::Pad,
        }
    }
}

/// How a combo controls recording when `hotkey_mode = "push_to_talk"` (TASK-88, PC-006).
/// With `hotkey_mode = "toggle"` every combo toggles and the per-app mode is irrelevant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadMode {
        /// `"trzymaj"` (hold): records for as long as the combo is held (the built-in defaults use it nowhere;
        /// selected in `przyciski.json`).
    Hold,
        /// `"przelacznik"` (toggle): the first press starts, the second ends (Select + Start on a regular pad).
    Toggle,
        /// `"stukniecie"` (tap, PC-020): a toggle fired on RELEASE of a single button, when it was held shorter than
        /// [`TAP_MAX`] and with no other button (a tap of View on the Deck). A hold (cheat sheet) and a chord
        /// (View + ≡, in any order) do nothing. A multi-button combo in this mode works like
        /// [`PadMode::Toggle`]. A plain list in `domyslnie` (the pre-PC-020 format) disables the tap on the Deck (mode as
        /// on a pad), so an old file with `"domyslnie": ["BTN_SELECT", "BTN_START"]` keeps dictating on the chord.
    Tap,
}

impl PadMode {
        /// `"trzymaj"` / `"przelacznik"` (also `"przełącznik"`) / `"stukniecie"` (also `"stuknięcie"`); anything else → `None`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "trzymaj" => Some(Self::Hold),
            "przelacznik" | "przełącznik" => Some(Self::Toggle),
            "stukniecie" | "stuknięcie" => Some(Self::Tap),
            _ => None,
        }
    }
}

/// Button sets: default + per window class (keys in lowercase), and the mode
/// (hold / toggle / tap) default and per window class.
///
/// Defaults are separate for the Deck controller (`deck_*`) and regular pads (`default`, `default_mode`), because since PC-020
/// the Deck dictates with a View tap, while regular pads stay on Select + Start (their Steam Input layouts have a Select
/// tap, e.g. Esc in Konsole). The `apps` and `modes` entries apply to both kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ButtonMap {
        /// Default combo of regular pads (evdev).
    pub default: BTreeSet<u16>,
        /// Default combo of the Deck controller (hidraw).
    pub deck_default: BTreeSet<u16>,
    pub apps: HashMap<String, BTreeSet<u16>>,
        /// Mode of the default combo and of apps with no `modes` entry on a regular pad; `None` = like `hotkey_mode`
        /// (in `push_to_talk`: hold, as before TASK-88).
    pub default_mode: Option<PadMode>,
        /// Like `default_mode`, for the Deck controller.
    pub deck_default_mode: Option<PadMode>,
    pub modes: HashMap<String, PadMode>,
}

fn codes<S: AsRef<str>>(names: &[S]) -> BTreeSet<u16> {
    names.iter().filter_map(|n| btn_code(n.as_ref())).collect()
}

impl Default for ButtonMap {
        /// Built-in defaults (PC-020, 2026-11-28): on the Deck controller a **View tap** (`BTN_SELECT`, mode
        /// [`PadMode::Tap`]); on a regular pad **Select + Start** as a toggle. The View + ≡ chord on the Deck does nothing
        /// (global reserve, UI constitution §9). Before PC-020 (TASK-88, PC-006): **View + ≡** (`BTN_SELECT`+`BTN_START`)
        /// everywhere as a **toggle**, also in Konsole and Herdr (since 2026-11-27;
        /// before that they dictated there on L2 — first with hold, since 0.2.46 with a toggle; L2 is now free, and
        /// a `przyciski.json` with the old `konsole: [BTN_TL2]` entry still lets that entry win, so it has to be removed); mpv disabled (Ludilo/Spektilo/Kinetoskopo
        /// have their own "voice comment"); the own `diktilo-okno` window is disabled (it records via a button
        /// through the `ctl` bridge). Before TASK-88 it was L3+R3 and △ in Konsole from the old `diktilo.py`.
    fn default() -> Self {
        Self {
            default: codes(&["BTN_SELECT", "BTN_START"]),
            deck_default: codes(&["BTN_SELECT"]),
            apps: HashMap::from([
                ("mpv".to_owned(), BTreeSet::new()),
                ("diktilo-okno".to_owned(), BTreeSet::new()),
            ]),
            default_mode: Some(PadMode::Toggle),
            deck_default_mode: Some(PadMode::Tap),
            modes: HashMap::new(),
        }
    }
}

/// Maximum size of `przyciski.json` (see [`ButtonMap::load`]).
pub const MAX_BUTTONS_FILE_BYTES: u64 = 1024 * 1024;

impl ButtonMap {
        /// Parses `przyciski.json` and layers it over the built-in defaults like Python:
        /// `domyslnie` replaces the default set, `aplikacje` adds/overrides entries.
        /// Unknown button names are skipped.
    pub fn from_json(text: &str) -> std::result::Result<Self, String> {
                // Without `e.to_string()`: the serde message contains fragments of the file's values, and the error goes
                // to the log — `pad_buttons_file` may point at someone else's file (F6, TASK-57).
        let file: ButtonsFile = serde_json::from_str(text).map_err(|e| {
            let kind = match e.classify() {
                serde_json::error::Category::Io => "błąd odczytu",
                serde_json::error::Category::Syntax => "błąd składni JSON",
                serde_json::error::Category::Data => "zły format (oczekiwano list nazw przycisków)",
                serde_json::error::Category::Eof => "plik urwany",
            };
            format!("{kind} (linia {}, kolumna {})", e.line(), e.column())
        })?;
        let mut map = Self::default();
        if let Some(d) = &file.domyslnie {
                        // a plain list (pre-PC-020 format) = one combo for all pads and one mode, as before;
                        // the tap on the Deck comes only from the built-in defaults or the {"deck": …, "pad": …} form
            if matches!(d, PerKindFile::Both(_)) {
                map.deck_default_mode = map.default_mode;
            }
            let (deck, pad) = d.split();
            if let Some(names) = deck {
                map.deck_default = codes(names);
            }
            if let Some(names) = pad {
                map.default = codes(names);
            }
        }
        for (app, names) in file.aplikacje.unwrap_or_default() {
            map.apps.insert(app.to_lowercase(), codes(&names));
        }
        if let Some(tryb) = file.tryb {
                        // an unknown value is skipped (like unknown button names), rather than spoiling the whole file
            if let Some(d) = &tryb.domyslnie {
                let (deck, pad) = d.split();
                for (value, slot) in [(deck, &mut map.deck_default_mode), (pad, &mut map.default_mode)] {
                    let Some(v) = value else { continue };
                    match PadMode::parse(v) {
                        Some(m) => *slot = Some(m),
                        None => tracing::warn!(
                            "przyciski.json: tryb.domyslnie nieznany (trzymaj | przelacznik | stukniecie), pomijam"
                        ),
                    }
                }
            }
            for (app, mode) in tryb.aplikacje.unwrap_or_default() {
                match PadMode::parse(&mode) {
                    Some(m) => {
                        map.modes.insert(app.to_lowercase(), m);
                    }
                    None => tracing::warn!(
                        "przyciski.json: nieznany tryb aplikacji (trzymaj | przelacznik | stukniecie), pomijam"
                    ),
                }
            }
        }
        map.warn_reserved_chord();
        Ok(map)
    }

        /// PC-020: the View + ≡ chord on the Deck is in the global reserve (UI constitution §9), and dictation moved to
        /// the View tap. A file that still sets View + ≡ for the Deck works as before, but the log hints at migration.
    fn warn_reserved_chord(&self) {
        let chord = codes(&["BTN_SELECT", "BTN_START"]);
        if self.deck_default == chord {
            tracing::warn!(
                "przyciski.json: „domyslnie” daje Deckowi View + ≡ (akord w rezerwie od PC-020) — usuń ten klucz \
                 (wbudowane: stuknięcie View na Decku, Select + Start na padzie), żeby dyktować stuknięciem View"
            );
        }
        let mut apps: Vec<&str> = self
            .apps
            .iter()
            .filter(|(_, combo)| **combo == chord)
            .map(|(app, _)| app.as_str())
            .collect();
        apps.sort_unstable();
        if !apps.is_empty() {
            tracing::warn!(
                apps = %apps.join(", "),
                "przyciski.json: aplikacje z View + ≡ dyktują na nim także na Decku (akord w rezerwie od PC-020) — \
                 usuń te wpisy, żeby dyktowały stuknięciem View"
            );
        }
    }

        /// Mode of the combo for a window class on a regular pad: app entry → default mode → `None` (like `hotkey_mode`).
    pub fn mode_for(&self, class: Option<&str>) -> Option<PadMode> {
        self.mode_for_kind(class, PadKind::Pad)
    }

        /// Like [`Self::mode_for`], for a given device kind.
    pub fn mode_for_kind(&self, class: Option<&str>, kind: PadKind) -> Option<PadMode> {
        let default = match kind {
            PadKind::Deck => self.deck_default_mode,
            PadKind::Pad => self.default_mode,
        };
        class
            .and_then(|c| self.modes.get(&c.to_lowercase()).copied())
            .or(default)
    }

        /// Loads the file; missing file → defaults without a message, unreadable/invalid JSON →
        /// defaults + a warning in the log (never an error — the pad must work).
        ///
        /// Only a regular file ≤ [`MAX_BUTTONS_FILE_BYTES`]: `pad_buttons_file` is editable
        /// from the GUI, and `/dev/zero` (endless read → out of memory) or a FIFO (`open` blocks
        /// the pad thread forever) must not be able to paralyse the daemon.
    pub fn load(path: &Path) -> Self {
        match std::fs::metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Ok(m) if !m.is_file() || m.len() > MAX_BUTTONS_FILE_BYTES => {
                tracing::warn!(path = %path.display(), "przyciski.json: to nie jest zwykły plik ≤ 1 MiB, używam domyślnych");
                return Self::default();
            }
            _ => {}
        }
        let read = std::fs::File::open(path).and_then(|f| {
            use std::io::Read;
            let mut s = String::new();
            f.take(MAX_BUTTONS_FILE_BYTES + 1).read_to_string(&mut s)?;
            if s.len() as u64 > MAX_BUTTONS_FILE_BYTES {
                return Err(std::io::Error::other("plik większy niż 1 MiB"));
            }
            Ok(s)
        });
        match read {
            Ok(text) => Self::from_json(&text).unwrap_or_else(|e| {
                tracing::warn!(path = %path.display(), %e, "przyciski.json nieczytelny, używam domyślnych");
                Self::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::warn!(path = %path.display(), %e, "przyciski.json nieczytelny, używam domyślnych");
                Self::default()
            }
        }
    }

        /// Set for a window class on a regular pad (`None`/unknown class → default).
    pub fn combo_for(&self, class: Option<&str>) -> &BTreeSet<u16> {
        self.combo_for_kind(class, PadKind::Pad)
    }

        /// Like [`Self::combo_for`], for a given device kind (the app entry applies to both).
    pub fn combo_for_kind(&self, class: Option<&str>, kind: PadKind) -> &BTreeSet<u16> {
        let default = match kind {
            PadKind::Deck => &self.deck_default,
            PadKind::Pad => &self.default,
        };
        class
            .and_then(|c| self.apps.get(&c.to_lowercase()))
            .unwrap_or(default)
    }

        /// Whether for this window class and device kind dictation goes via a tap of a single button (returns that
        /// button): [`PadMode::Tap`] mode and a combo of exactly one button.
    pub fn tap_button(&self, class: Option<&str>, kind: PadKind) -> Option<u16> {
        let combo = self.combo_for_kind(class, kind);
        (combo.len() == 1 && self.mode_for_kind(class, kind) == Some(PadMode::Tap))
            .then(|| *combo.iter().next().unwrap())
    }

        /// All buttons occurring in any set — only their press is
        /// worth checking (asking about focus costs two subprocesses).
    pub fn candidates(&self) -> BTreeSet<u16> {
        self.apps
            .values()
            .flatten()
            .chain(&self.default)
            .chain(&self.deck_default)
            .copied()
            .collect()
    }

        /// Whether pressing `code` (with `down` pressed, including `code`) closes the combo
        /// of the app `class` on a regular pad. Empty set = pad disabled in that app.
    ///
        /// A held [`FIDBEK_MODIFIER`] (R2) that is not in the set blocks dictation: the feedback shortcut is L2+R2+View+Menu,
        /// so View+Menu closed with R2 held belongs to feedback, not to text recording.
    pub fn closes(&self, code: u16, down: &BTreeSet<u16>, class: Option<&str>) -> bool {
        self.closes_kind(code, down, class, PadKind::Pad)
    }

        /// Like [`Self::closes`], for a given device kind.
    pub fn closes_kind(&self, code: u16, down: &BTreeSet<u16>, class: Option<&str>, kind: PadKind) -> bool {
        let combo = self.combo_for_kind(class, kind);
        if combo.is_empty() || !combo.contains(&code) || !combo.is_subset(down) {
            return false;
        }
        !(down.contains(&FIDBEK_MODIFIER) && !combo.contains(&FIDBEK_MODIFIER))
    }
}

// ── toggle → state machine events ────────────────────────────────────────────

/// Translates successive closed combos (toggle: start, stop, start…) into
/// [`super::PttMachine`] events so that it works in both `hotkey_mode` modes:
/// - `push_to_talk`: a "virtually held key" — 1st combo = `Pressed`,
///   2nd = `Released` (the machine finishes after debounce).
/// - `toggle`: every combo = `Pressed` + `Released` (the machine toggles on `Pressed`).
#[derive(Debug, Clone)]
pub struct PadToggle {
    mode: HotkeyMode,
    held: bool,
}

impl PadToggle {
    pub fn new(mode: HotkeyMode) -> Self {
        Self { mode, held: false }
    }

    pub fn on_combo(&mut self) -> Vec<HotkeyEvent> {
        match self.mode {
            HotkeyMode::Toggle => vec![HotkeyEvent::Pressed, HotkeyEvent::Released],
            HotkeyMode::PushToTalk => {
                self.held = !self.held;
                vec![if self.held {
                    HotkeyEvent::Pressed
                } else {
                    HotkeyEvent::Released
                }]
            }
        }
    }
}

/// A gamepad button press: `code` was just pressed, `down` = all buttons pressed on
/// that device (including `code`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadPress {
    pub device: PathBuf,
    pub code: u16,
        /// `true` = press, `false` = release (needed for "hold and speak").
    pub pressed: bool,
        /// Buttons pressed AFTER this change.
    pub down: BTreeSet<u16>,
        /// The moment of reading from the device (the chord window counts from it, not from the match, which may
        /// wait for the focus query).
    pub at: std::time::Instant,
    /// Deck controller or regular pad (different default combos, PC-020).
    pub kind: PadKind,
    /// A release made up by the reader because the device is gone ([`spawn_reader`] sends one for every button
        /// that was held). It ends a hold, but the user released nothing: it must never count as a tap.
    pub lost: bool,
}

/// A pending (not yet decided) tap of the dictation button (PC-020).
#[derive(Debug, Clone)]
struct PendingTap {
    code: u16,
    kind: PadKind,
    at: std::time::Instant,
        /// Another button was pressed together with it (in any order): a chord, not a tap.
    used: bool,
}

/// Matching of presses to the focused app's set + toggle.
#[derive(Debug, Clone)]
pub struct PadMatcher {
    map: ButtonMap,
    candidates: BTreeSet<u16>,
    toggle: PadToggle,
    mode: HotkeyMode,
        /// True "hold and speak" in `push_to_talk` mode: combo pressed = recording,
        /// releasing any of its buttons = end (like in `diktilo.py`). Without it (default)
        /// successive combos toggle start/stop.
    hold: bool,
        /// The combo that is in progress (only in `hold` mode).
    holding: Option<BTreeSet<u16>>,
        /// The press time of every held button from any set (chord window, [`CHORD_WINDOW`]).
    pressed_at: HashMap<u16, std::time::Instant>,
    window: Duration,
        /// A toggle combo that has already fired and is still held: a second button from the same
        /// hidraw report (View and ≡ in one report = two "fresh" presses with the full state) must not
        /// toggle a second time. Released when any of its buttons is released.
    tapped: Option<BTreeSet<u16>>,
        /// A [`PadMode::Tap`] button that is pressed and not yet released.
    pending_tap: Option<PendingTap>,
    tap_max: Duration,
}

impl PadMatcher {
    pub fn new(map: ButtonMap, mode: HotkeyMode) -> Self {
        Self {
            candidates: map.candidates(),
            map,
            toggle: PadToggle::new(mode),
            mode,
            hold: false,
            holding: None,
            pressed_at: HashMap::new(),
            window: CHORD_WINDOW,
            tapped: None,
            pending_tap: None,
            tap_max: TAP_MAX,
        }
    }

        /// Changes the tap threshold (tests).
    pub fn with_tap_max(mut self, tap_max: Duration) -> Self {
        self.tap_max = tap_max;
        self
    }

        /// Changes the chord window (tests, `pad_probe`).
    pub fn with_chord_window(mut self, window: Duration) -> Self {
        self.window = window;
        self
    }

    pub fn map(&self) -> &ButtonMap {
        &self.map
    }

        /// Enables "hold and speak" (applies only to `push_to_talk`).
    pub fn with_hold(mut self, hold: bool) -> Self {
        self.hold = hold;
        self
    }

    fn holds(&self) -> bool {
        self.hold && self.mode == HotkeyMode::PushToTalk
    }

        /// Button release: ends the in-progress combo (only in `hold` mode). Without a release time, so it does not
        /// decide a tap (a pending tap of that button is dropped) — the daemon calls [`Self::on_release_at`].
    pub fn on_release(&mut self, code: u16) -> Vec<HotkeyEvent> {
        if self.pending_tap.as_ref().is_some_and(|t| t.code == code) {
            self.pending_tap = None;
        }
        self.release_combo(code)
    }

        /// Button release at moment `now` from device `kind`. The tap (PC-020) fires here: a [`PadMode::Tap`] mode button
        /// released less than [`TAP_MAX`] after being pressed and with no other button in between.
    pub fn on_release_at(&mut self, code: u16, now: std::time::Instant, kind: PadKind) -> Vec<HotkeyEvent> {
        let mut out = self.release_combo(code);
        let ours = self
            .pending_tap
            .as_ref()
            .is_some_and(|t| t.code == code && t.kind == kind);
        if ours {
            let t = self.pending_tap.take().unwrap();
            let held = now.saturating_duration_since(t.at);
            if t.used {
                tracing::debug!("pad: akord z przyciskiem stuknięcia — nic (rezerwa, PC-020)");
            } else if held >= self.tap_max {
                tracing::debug!(ms = held.as_millis() as u64, "pad: przytrzymanie, nie stuknięcie — nic");
            } else {
                tracing::info!(ms = held.as_millis() as u64, "pad: stuknięcie (przełącz)");
                out.extend(self.fire_toggle(true));
            }
        }
        out
    }

        /// Switching from a combo/tap: `Tap` with `push_to_talk` in toggle mode, otherwise [`PadToggle`].
    fn fire_toggle(&mut self, tap: bool) -> Vec<HotkeyEvent> {
        if tap && self.mode == HotkeyMode::PushToTalk {
            vec![HotkeyEvent::Tap]
        } else {
            self.toggle.on_combo()
        }
    }

    fn release_combo(&mut self, code: u16) -> Vec<HotkeyEvent> {
        self.pressed_at.remove(&code);
        if self.tapped.as_ref().is_some_and(|t| t.contains(&code)) {
            self.tapped = None;
        }
        match &self.holding {
            Some(combo) if combo.contains(&code) => {
                self.holding = None;
                vec![HotkeyEvent::Released]
            }
            _ => Vec::new(),
        }
    }

        /// `focus` is called (lazily) only for a button from some set. Press time = now.
    pub fn on_press(
        &mut self,
        code: u16,
        down: &BTreeSet<u16>,
        focus: impl FnOnce() -> Option<String>,
    ) -> Vec<HotkeyEvent> {
        self.on_press_at(code, down, std::time::Instant::now(), focus)
    }

        /// Like [`Self::on_press`], with an explicit press time (chord window tests), for a regular pad.
    pub fn on_press_at(
        &mut self,
        code: u16,
        down: &BTreeSet<u16>,
        now: std::time::Instant,
        focus: impl FnOnce() -> Option<String>,
    ) -> Vec<HotkeyEvent> {
        self.on_press_from(PadKind::Pad, code, down, now, focus)
    }

        /// A press from device `kind` at moment `now`.
        ///
        /// A combo in toggle mode ([`PadMode::Toggle`] with `push_to_talk`) yields
        /// [`HotkeyEvent::Tap`]; in hold mode — `Pressed` now and `Released` on release; in tap
        /// mode ([`PadMode::Tap`], one button) nothing now — the release decides ([`Self::on_release_at`]).
    pub fn on_press_from(
        &mut self,
        kind: PadKind,
        code: u16,
        down: &BTreeSet<u16>,
        now: std::time::Instant,
        focus: impl FnOnce() -> Option<String>,
    ) -> Vec<HotkeyEvent> {
                // releases that the caller did not report (`on_release`) show up in the `down` state
        if self.tapped.as_ref().is_some_and(|t| !t.is_subset(down)) {
            self.tapped = None;
        }
                // tap: any other button pressed in the meantime (from the same device) consumes it — the View + ≡ chord
                // in any order does nothing; a lost release (the button is no longer in `down`) cancels it
        if let Some(t) = &mut self.pending_tap {
            if t.kind == kind {
                if !down.contains(&t.code) {
                    self.pending_tap = None;
                } else if t.code != code {
                    t.used = true;
                }
            }
        }
        if !self.candidates.contains(&code) {
            return Vec::new();
        }
        self.pressed_at.insert(code, now);
                // buttons released without an event (a lost report) must not count towards the chord
        self.pressed_at.retain(|c, _| down.contains(c));
                // a held button without a recorded press arrived in the same hidraw report
                // (View and ≡ together: the first event already has the full state) — its press is "now"
        for c in down.intersection(&self.candidates) {
            self.pressed_at.entry(*c).or_insert(now);
        }
        let class = focus();
        if self.map.tap_button(class.as_deref(), kind) == Some(code) {
                        // another button already held (also from the same hidraw report) = a chord from the start
            let used = down.iter().any(|c| *c != code);
            self.pending_tap = Some(PendingTap { code, kind, at: now, used });
            return Vec::new();
        }
        if !self.map.closes_kind(code, down, class.as_deref(), kind) {
            return Vec::new();
        }
        let combo = self.map.combo_for_kind(class.as_deref(), kind).clone();
        if !self.within_window(&combo, now) {
            tracing::debug!(class = class.as_deref().unwrap_or("?"), "pad: kombinacja poza oknem akordu — pomijam");
            return Vec::new();
        }
                // tap mode with a multi-button combo works like a toggle (old file with View + ≡)
        let tap = self.mode == HotkeyMode::PushToTalk
            && matches!(
                self.map.mode_for_kind(class.as_deref(), kind),
                Some(PadMode::Toggle | PadMode::Tap)
            );
        if self.holds() && !tap {
            if self.holding.is_some() {
                return Vec::new(); // the combo is already in progress
            }
            tracing::info!(class = class.as_deref().unwrap_or("?"), "pad: kombinacja (trzymaj)");
            self.holding = Some(combo);
            return vec![HotkeyEvent::Pressed];
        }
        if self.tapped.as_ref() == Some(&combo) {
            return Vec::new(); // the same combo is still held (e.g. a second button from the same report)
        }
        tracing::info!(class = class.as_deref().unwrap_or("?"), "pad: kombinacja (przełącz)");
        self.tapped = Some(combo);
        self.fire_toggle(tap)
    }

        /// Whether all buttons of the combo (≥ 2) were pressed within [`CHORD_WINDOW`] up to `now`.
    fn within_window(&self, combo: &BTreeSet<u16>, now: std::time::Instant) -> bool {
        combo.len() < 2
            || combo.iter().all(|c| {
                self.pressed_at
                    .get(c)
                    .is_some_and(|t| now.saturating_duration_since(*t) <= self.window)
            })
    }
}

/// One [`PadMatcher`] per device: the same button on two pads is two buttons, and a disconnected pad leaves nothing
/// behind. Only one device at a time holds the recording ("hold and speak").
#[derive(Debug, Clone)]
pub struct PadMatchers {
    template: PadMatcher,
    devices: HashMap<PathBuf, PadMatcher>,
    /// The device whose combo is held (`Pressed` sent, `Released` not yet).
    holder: Option<PathBuf>,
}

impl PadMatchers {
    /// `template` = a matcher in its initial state, copied for every device.
    pub fn new(template: PadMatcher) -> Self {
        Self { template, devices: HashMap::new(), holder: None }
    }

    pub fn feed(&mut self, p: &PadPress, focus: impl FnOnce() -> Option<String>) -> Vec<HotkeyEvent> {
        if p.lost {
            self.devices.remove(&p.device);
            if self.holder.as_ref() == Some(&p.device) {
                self.holder = None;
                tracing::info!(device = %p.device.display(), "pad: odłączony w trakcie trzymania — koniec nagrania");
                return vec![HotkeyEvent::Released];
            }
            return Vec::new();
        }
        let matcher = self
            .devices
            .entry(p.device.clone())
            .or_insert_with(|| self.template.clone());
        let events = if p.pressed {
            matcher.on_press_from(p.kind, p.code, &p.down, p.at, focus)
        } else {
            matcher.on_release_at(p.code, p.at, p.kind)
        };
        if !self.template.holds() {
            return events; // `toggle`: Pressed + Released at once, nothing is held
        }
        events
            .into_iter()
            .filter(|ev| match ev {
                HotkeyEvent::Pressed if self.holder.is_none() => {
                    self.holder = Some(p.device.clone());
                    true
                }
                HotkeyEvent::Released if self.holder.as_ref() == Some(&p.device) => {
                    self.holder = None;
                    true
                }
                HotkeyEvent::Pressed | HotkeyEvent::Released => false,
                HotkeyEvent::Tap => true,
            })
            .collect()
    }
}

// ── parsers ──────────────────────────────────────────────────────────────────

/// DualSense button state from evdev (the set of pressed EV_KEY codes).
#[derive(Debug, Clone, Default)]
pub struct EvdevPadState {
    down: BTreeSet<u16>,
}

impl EvdevPadState {
        /// value 1 = press (returns code + state), 0 = release, 2 (auto-repeat) skipped.
    pub fn feed(&mut self, ev: InputEvent) -> Option<(u16, BTreeSet<u16>)> {
        self.feed_change(ev)
            .filter(|(_, pressed, _)| *pressed)
            .map(|(code, _, down)| (code, down))
    }

        /// Like [`Self::feed`], but with releases too: `(code, pressed?, state after the change)`.
    pub fn feed_change(&mut self, ev: InputEvent) -> Option<(u16, bool, BTreeSet<u16>)> {
        if ev.type_ != EV_KEY {
            return None;
        }
        match ev.value {
            0 => {
                self.down.remove(&ev.code);
                Some((ev.code, false, self.down.clone()))
            }
            1 => {
                self.down.insert(ev.code);
                Some((ev.code, true, self.down.clone()))
            }
            _ => None,
        }
    }

        /// A buffer of several `struct input_event` records (an incomplete tail is skipped).
    pub fn feed_bytes(&mut self, data: &[u8]) -> Vec<(u16, BTreeSet<u16>)> {
        data.chunks_exact(INPUT_EVENT_SIZE)
            .filter_map(InputEvent::parse)
            .filter_map(|ev| self.feed(ev))
            .collect()
    }

    pub fn down(&self) -> &BTreeSet<u16> {
        &self.down
    }
}

/// Button bytes (8..14) of the Deck state report; `None` for other reports.
pub fn deck_report_buttons(report: &[u8]) -> Option<[u8; 6]> {
    if report.len() < DECK_BUTTONS_RANGE.end || report[..3] != DECK_REPORT_HEADER {
        return None;
    }
    report[DECK_BUTTONS_RANGE].try_into().ok()
}

/// Codes of pressed buttons from report bytes 8..14 (per [`DECK_BITS`]).
pub fn deck_buttons_down(raw: &[u8; 6]) -> BTreeSet<u16> {
    DECK_BITS
        .iter()
        .filter(|(byte, bit, _)| raw[byte - DECK_BUTTONS_RANGE.start] >> bit & 1 == 1)
        .filter_map(|(_, _, name)| btn_code(name))
        .collect()
}

/// Deck controller state from successive hidraw reports.
#[derive(Debug, Clone, Default)]
pub struct DeckState {
    last: Option<[u8; 6]>,
    down: BTreeSet<u16>,
}

impl DeckState {
        /// A buffer with one or more reports of [`DECK_REPORT_LEN`] B each. Returns freshly pressed
        /// buttons (each with the full state). Reports with no change in the button bytes are skipped;
        /// buttons held at the moment of the first report count as freshly pressed.
    pub fn feed(&mut self, data: &[u8]) -> Vec<(u16, BTreeSet<u16>)> {
        self.feed_changes(data)
            .into_iter()
            .filter(|(_, pressed, _)| *pressed)
            .map(|(code, _, down)| (code, down))
            .collect()
    }

        /// Like [`Self::feed`], but with releases too: `(code, pressed?, state after the change)`.
    pub fn feed_changes(&mut self, data: &[u8]) -> Vec<(u16, bool, BTreeSet<u16>)> {
        let mut out = Vec::new();
        for report in data.chunks_exact(DECK_REPORT_LEN) {
            let Some(raw) = deck_report_buttons(report) else {
                continue;
            };
            if self.last == Some(raw) {
                continue;
            }
            self.last = Some(raw);
            let now = deck_buttons_down(&raw);
            for &code in now.difference(&self.down) {
                out.push((code, true, now.clone()));
            }
            for &code in self.down.difference(&now) {
                out.push((code, false, now.clone()));
            }
            self.down = now;
        }
        out
    }

    pub fn down(&self) -> &BTreeSet<u16> {
        &self.down
    }
}

// ── detection ────────────────────────────────────────────────────────────────

/// A detected pad device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PadDevice {
        /// DualSense (or another pad with a matching name) via evdev.
    Evdev(InputDevice),
        /// The Deck's built-in controller via hidraw (`/dev/hidrawN`).
    DeckHidraw(PathBuf),
}

impl PadDevice {
    pub fn path(&self) -> &Path {
        match self {
            Self::Evdev(d) => &d.path,
            Self::DeckHidraw(p) => p,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Self::Evdev(d) => format!("{} ({})", d.name, d.path.display()),
            Self::DeckHidraw(p) => format!("kontroler Steam Decka ({})", p.display()),
        }
    }
}

/// evdev pads from the contents of `/proc/bus/input/devices` (by name, without motion/touch sub-devices).
pub fn parse_pad_devices(text: &str) -> Vec<InputDevice> {
    let mut out = Vec::new();
    for block in text.split("\n\n") {
        let mut name = None;
        let mut event = None;
        for line in block.lines() {
            if let Some(n) = line.strip_prefix("N: Name=") {
                name = Some(n.trim().trim_matches('"').to_owned());
            } else if let Some(h) = line.strip_prefix("H: Handlers=") {
                event = h.split_whitespace().find(|t| {
                    t.strip_prefix("event")
                        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                });
            }
        }
        if let (Some(name), Some(ev)) = (name, event) {
            let is_pad = PAD_NAMES.iter().any(|p| name.contains(p));
            let skip = PAD_SKIP.iter().any(|s| name.contains(s));
            if is_pad && !skip {
                out.push(InputDevice {
                    name,
                    path: Path::new("/dev/input").join(ev),
                });
            }
        }
    }
    out
}

/// The Deck controller in the hidraw class directory (`/sys/class/hidraw` or a mock in tests):
/// `hidrawN/device/uevent` contains [`DECK_HID`], and the parent directory of the real path of
/// `hidrawN/device` (the USB interface) ends in [`DECK_INTERFACE_SUFFIX`].
/// Returns `/dev/hidrawN`.
pub fn find_deck_hidraw_in(class_dir: &Path) -> Option<PathBuf> {
    let mut entries: Vec<_> = std::fs::read_dir(class_dir)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("hidraw"))
        .collect();
    entries.sort();
    entries.into_iter().find_map(|name| {
        let device = class_dir.join(&name).join("device");
        let uevent = std::fs::read_to_string(device.join("uevent")).ok()?;
        if !uevent.contains(DECK_HID) {
            return None;
        }
        let real = std::fs::canonicalize(&device).ok()?;
        let iface = real.parent()?.file_name()?.to_string_lossy().into_owned();
        iface
            .ends_with(DECK_INTERFACE_SUFFIX)
            .then(|| Path::new("/dev").join(&name))
    })
}

/// All pads: evdev from `proc_devices` + the Deck controller from `hidraw_class`.
pub fn detect_in(proc_devices: &str, hidraw_class: &Path) -> Vec<PadDevice> {
    let mut out: Vec<PadDevice> = parse_pad_devices(proc_devices)
        .into_iter()
        .map(PadDevice::Evdev)
        .collect();
    if let Some(p) = find_deck_hidraw_in(hidraw_class) {
        out.push(PadDevice::DeckHidraw(p));
    }
    out
}

/// Detection on a real system (`/proc/bus/input/devices`, `/sys/class/hidraw`).
pub fn detect() -> Vec<PadDevice> {
    let text = std::fs::read_to_string(PROC_DEVICES).unwrap_or_default();
    detect_in(&text, Path::new(SYS_HIDRAW))
}

/// Opens the device for reading (without `O_EXCL`/`EVIOCGRAB`); denied → an error with a hint.
pub fn open_device(dev: &PadDevice) -> Result<std::fs::File> {
    std::fs::File::open(dev.path()).map_err(|e| {
        let hint = if e.kind() == std::io::ErrorKind::PermissionDenied {
            format!(" — {PAD_PERMISSION_HINT}")
        } else {
            String::new()
        };
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("pad: {}: {e}{hint}", dev.path().display()),
        ))
    })
}

/// Keeps the devices that can be opened. When pads were detected but there is no
/// read permission for any of them → `Io(PermissionDenied)` with [`PAD_PERMISSION_HINT`]. An empty list → `Ok`
/// (a Bluetooth pad can join later — hotplug).
pub fn check_readable(devices: Vec<PadDevice>) -> Result<Vec<PadDevice>> {
    if devices.is_empty() {
        return Ok(devices);
    }
    let mut readable = Vec::new();
    let mut denied = Vec::new();
    for d in devices {
        match std::fs::File::open(d.path()) {
            Ok(_) => readable.push(d),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                denied.push(d.path().display().to_string())
            }
            Err(e) => tracing::debug!(path = %d.path().display(), %e, "pad: pomijam"),
        }
    }
    if readable.is_empty() && !denied.is_empty() {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("pad: {PAD_PERMISSION_HINT} (odmowa: {})", denied.join(", ")),
        )));
    }
    Ok(readable)
}

/// A thread reading one device; sends [`PadPress`] for every fresh press.
/// Ends on a read error (disconnect), a closed receiver or `stop`
/// (checked after each read; hidraw sends ~250 reports/s). After a disconnect it sends a release of every
/// button that was held ([`PadPress::lost`]). `on_exit` is always called
/// on exit (freeing the slot for re-detection).
pub fn spawn_reader(
    dev: PadDevice,
    mut file: std::fs::File,
    tx: std_mpsc::Sender<PadPress>,
    stop: Arc<AtomicBool>,
    on_exit: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    let path = dev.path().to_path_buf();
    let kind = PadKind::of(&dev);
    std::thread::Builder::new()
        .name(format!("pad-{}", path.display()))
        .spawn(move || {
            let press = |code: u16, pressed: bool, down: BTreeSet<u16>, lost: bool| {
                tx.send(PadPress {
                    device: path.clone(),
                    code,
                    pressed,
                    down,
                    at: std::time::Instant::now(),
                    kind,
                    lost,
                })
                .is_ok()
            };
            let send = |code: u16, pressed: bool, down: BTreeSet<u16>| press(code, pressed, down, false);
            let release_held = |held: &BTreeSet<u16>| {
                let mut down = held.clone();
                for &code in held {
                    down.remove(&code);
                    if !press(code, false, down.clone(), true) {
                        return;
                    }
                }
            };
            match dev {
                PadDevice::Evdev(_) => {
                    let mut st = EvdevPadState::default();
                    let mut buf = vec![0u8; INPUT_EVENT_SIZE];
                    loop {
                        if let Err(e) = file.read_exact(&mut buf) {
                            tracing::info!(path = %path.display(), %e, "pad odłączony");
                            release_held(st.down());
                            break;
                        }
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        let ok = InputEvent::parse(&buf)
                            .and_then(|ev| st.feed_change(ev))
                            .is_none_or(|(c, p, d)| send(c, p, d));
                        if !ok {
                            break;
                        }
                    }
                }
                PadDevice::DeckHidraw(_) => {
                    let mut st = DeckState::default();
                    let mut buf = vec![0u8; DECK_REPORT_LEN * 4];
                    loop {
                        let n = match file.read(&mut buf) {
                            Ok(0) | Err(_) => {
                                tracing::info!(path = %path.display(), "pad odłączony: kontroler Decka");
                                release_held(st.down());
                                break;
                            }
                            Ok(n) => n,
                        };
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        if !st
                            .feed_changes(&buf[..n])
                            .into_iter()
                            .all(|(c, p, d)| send(c, p, d))
                        {
                            break;
                        }
                    }
                }
            }
            on_exit();
        })
        .map(|_| ())
}

// ── backend ──────────────────────────────────────────────────────────────────

/// Pad backend settings.
#[derive(Debug, Clone)]
pub struct PadOptions {
        /// Mode of the shortcut machine (`hotkey_mode`) — affects the shape of events ([`PadToggle`]).
    pub mode: HotkeyMode,
        /// Buttons file; `None` = [`default_buttons_path`].
    pub buttons_file: Option<PathBuf>,
}

impl Default for PadOptions {
    fn default() -> Self {
        Self {
            mode: HotkeyMode::PushToTalk,
            buttons_file: None,
        }
    }
}

impl PadOptions {
    pub fn from_config(cfg: &crate::config::Config) -> Self {
        Self {
            mode: cfg.hotkey_mode,
            buttons_file: cfg
                .pad_buttons_file
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(expand_tilde),
        }
    }

    pub fn buttons_path(&self) -> Option<PathBuf> {
        self.buttons_file.clone().or_else(default_buttons_path)
    }
}

fn expand_tilde(s: &str) -> PathBuf {
    match (s.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(s),
    }
}

type FocusFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Shortcut backend from the pad (`hotkey_backend = "pad"`). `HotkeySpec` is ignored —
/// the buttons come from `przyciski.json`.
pub struct PadBackend {
    map: ButtonMap,
    mode: HotkeyMode,
    devices: Vec<PadDevice>,
    focus: FocusFn,
    detect: Arc<dyn Fn() -> Vec<PadDevice> + Send + Sync>,
}

impl PadBackend {
        /// Loads the buttons, detects pads and checks permissions (see [`check_readable`]).
    pub fn probe(opts: PadOptions) -> Result<Self> {
        let map = opts
            .buttons_path()
            .map(|p| ButtonMap::load(&p))
            .unwrap_or_default();
        let devices = check_readable(detect())?;
        if devices.is_empty() {
            tracing::warn!("pad: nie wykryto pada (DualSense/Deck) — czekam na podłączenie");
        }
        Ok(Self {
            map,
            mode: opts.mode,
            devices,
            focus: Arc::new(|| {
                crate::focus::focused_class(crate::focus::focused_display().as_deref())
            }),
            detect: Arc::new(detect),
        })
    }

        /// Backend on explicit devices (tests with FIFOs / files); no hotplug, focus
        /// injected.
    pub fn with_devices(
        devices: Vec<PadDevice>,
        map: ButtonMap,
        mode: HotkeyMode,
        focus: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            map,
            mode,
            devices,
            focus: Arc::new(focus),
            detect: Arc::new(Vec::new),
        }
    }

    pub fn devices(&self) -> &[PadDevice] {
        &self.devices
    }

    pub fn buttons(&self) -> &ButtonMap {
        &self.map
    }
}

/// Sets the stop flag of the reader threads when the backend task is aborted.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn attach(
    dev: PadDevice,
    active: &Arc<Mutex<HashSet<PathBuf>>>,
    tx: &std_mpsc::Sender<PadPress>,
    stop: &Arc<AtomicBool>,
) -> Result<()> {
    let path = dev.path().to_path_buf();
    if active.lock().unwrap().contains(&path) {
        return Ok(());
    }
    let file = open_device(&dev)?;
    tracing::info!(device = %dev.label(), "pad: podłączony");
    active.lock().unwrap().insert(path.clone());
    let active2 = active.clone();
    spawn_reader(dev, file, tx.clone(), stop.clone(), move || {
        active2.lock().unwrap().remove(&path);
    })?;
    Ok(())
}

impl HotkeyBackend for PadBackend {
    fn name(&self) -> &'static str {
        "pad"
    }

    fn start(self: Box<Self>, _spec: HotkeySpec) -> BoxFuture<'static, Result<HotkeyStream>> {
        Box::pin(async move {
            let (press_tx, press_rx) = std_mpsc::channel::<PadPress>();
            let (tx, rx) = mpsc::channel(64);
            let stop = Arc::new(AtomicBool::new(false));
            let active = Arc::new(Mutex::new(HashSet::new()));
            for dev in self.devices.iter().cloned() {
                attach(dev, &active, &press_tx, &stop)?;
            }

                        // Matching in a separate thread: the focus query means subprocesses (up to 2 × 3 s).
            let mut matchers = PadMatchers::new(PadMatcher::new(self.map, self.mode).with_hold(true));
            let focus = self.focus;
            std::thread::Builder::new()
                .name("pad-matcher".into())
                .spawn(move || {
                    while let Ok(p) = press_rx.recv() {
                        tracing::debug!(
                            button = btn_name(p.code).unwrap_or("?"),
                            code = p.code,
                            pressed = p.pressed,
                            lost = p.lost,
                            "pad: zmiana przycisku"
                        );
                        for ev in matchers.feed(&p, || focus()) {
                            if tx.blocking_send(ev).is_err() {
                                return;
                            }
                        }
                    }
                })?;

                        // The task = hotplug every RESCAN_INTERVAL; aborting it (dropping the stream)
                        // stops the reader threads (StopOnDrop).
            let detect = self.detect;
            let task = tokio::spawn(async move {
                let _guard = StopOnDrop(stop.clone());
                let mut warned = HashSet::new();
                loop {
                    tokio::time::sleep(RESCAN_INTERVAL).await;
                    let found = {
                        let detect = detect.clone();
                        tokio::task::spawn_blocking(move || detect())
                            .await
                            .unwrap_or_default()
                    };
                    for dev in found {
                        let path = dev.path().to_path_buf();
                        if let Err(e) = attach(dev, &active, &press_tx, &stop) {
                            if warned.insert(path) {
                                tracing::warn!(%e, "pad: nie można otworzyć");
                            }
                        }
                    }
                }
            });
            Ok(HotkeyStream::new(rx, task))
        })
    }
}
