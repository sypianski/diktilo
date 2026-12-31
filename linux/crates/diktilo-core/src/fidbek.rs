//! Voice feedback on the Deck (TASK-64) — a port from the old
//! Python client (`diktilo.py`).
//!
//! Holding a button combination (Deck: L4+R4 per PC-006, regular gamepad: L2+R2+View+Menu) for [`HOLD`]:
//! - the first hold takes a screenshot (`gamescopectl screenshot`, BEFORE the start signal)
//!   and starts recording ([`ControlCommand::StartFile`] — the text is not pasted, it is
//!   received from the [`Event::Result`] event);
//! - the next one ends the recording, and the result travels as a `fidbek` request to the Syncthing folder
//!   of the video library (`<root>/.spektilo/petoj/<id>.json` + `<root>/.spektilo/fidbek/<id>-zrzut.png`,
//!   written via `*.part`, so Syncthing does not distribute half-files). The server turns it into a ticket in the app's
//!   repo (`yt_smart/fidbek.py`).
//! - in windows with a `klawisz` (key) entry (mpv: Ludilo, Kinetoskopo) the daemon only sends the shortcut
//!   (`xdotool key ctrl+alt+f`), because feedback there is handled by a Lua module with screen context; the exception is a window
//!   with a title from the `tytul` (title) entry (Spektilo library host) — there the daemon records itself.
//!
//! Architecture: [`spawn_pad_watch`] is a separate thread with its own gamepad readers (the same
//! `detect`/`open_device`/`spawn_reader` as `hotkey::pad`; hidraw and evdev allow multiple
//! readers, there is no `EVIOCGRAB`), so feedback works independently of `hotkey_backend`, and
//! `PadBackend` stays unchanged. The thread turns presses into "hits" ([`HoldMachine`]),
//! and a tokio task ([`spawn`]) drives the recording cycle ([`Flow`]) on the stream of core events.
//!
//! Buttons, application slugs and shortcuts: the `fidbek` section in `przyciski.json` (the same file as
//! gamepad dictation), parsed here independently of `ButtonMap`; no section = built-in values.
//! The note text is not in the logs.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::api::{ControlCommand, Event, RecordingState};
use crate::app::beep::{ensure_sounds, Player, Sound};
use crate::app::notify::FeedbackMode;
use crate::config::Config;
use crate::focus::{self, CommandRunner, SystemRunner};
use crate::hotkey::pad::{self, btn_code, PadPress};
use crate::overlay::model::{Note, NoteKind, ReviewItem, ReviewView};
use crate::spawn_util::spawn_retry;

/// How long the combination must be held (longer than the 0.3 s dummy in the Steam Input layouts, shorter
/// than closing an application).
pub const HOLD: Duration = Duration::from_millis(500);
/// Toggle mode (`fidbek_przelacznik`): the combination must be held this long to open the ticket review
/// (a shorter press is a "tap": start or end of recording a note).
pub const HOLD_REVIEW: Duration = Duration::from_millis(700);
/// The hold progress bar appears only after this many ms, so an ordinary tap does not flash it.
pub const PROGRESS_AFTER: Duration = Duration::from_millis(150);
/// Hits closer to each other than this are bounce and are skipped.
pub const DEBOUNCE: Duration = Duration::from_millis(400);
/// After this many seconds without `Recording` we conclude the start was rejected (full queue, audio error).
const STARTING_TIMEOUT: Duration = Duration::from_secs(5);
/// A shorter note (after `trim`) is silence or an accidental hold.
pub const MIN_TEXT_CHARS: usize = 3;
/// A longer note is truncated (limit as in `diktilo.py`).
pub const MAX_TEXT_CHARS: usize = 4000;
/// The `od` (from) field in the request.
pub const DEVICE: &str = "deck";
/// Application slug when the window class is not on the list.
pub const DEFAULT_SLUG: &str = "steamdeck";

// ── przyciski.json: the „fidbek” section ──

/// Device kind (since PC-020 shared with dictation, [`pad::PadKind`]).
pub use crate::hotkey::pad::PadKind;

/// Combination per device kind (the built-in Deck also emits `BTN_START`, and regular gamepads have no
/// back paddles, so a single set for everyone would not suffice).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Combos {
    pub deck: BTreeSet<u16>,
    pub pad: BTreeSet<u16>,
}

impl Combos {
    /// Readable name of the Deck combination for messages: `DECK_L4`+`DECK_R4` → „L4+R4”, `BTN_C`+`BTN_Z` → „C+Z”.
    pub fn deck_label(&self) -> String {
        let names: Vec<String> = self
            .deck
            .iter()
            .map(|c| {
                let n = pad::btn_name(*c).unwrap_or("?");
                n.strip_prefix("DECK_").or_else(|| n.strip_prefix("BTN_")).unwrap_or(n).to_owned()
            })
            .collect();
        names.join("+")
    }

    fn from_names(names: &Names) -> Self {
        match names {
            Names::Both(list) => Self {
                deck: codes(list),
                pad: codes(list),
            },
            Names::Kinds { deck, pad } => Self {
                deck: codes(deck),
                pad: codes(pad),
            },
        }
    }

    pub fn for_kind(&self, kind: PadKind) -> &BTreeSet<u16> {
        match kind {
            PadKind::Deck => &self.deck,
            PadKind::Pad => &self.pad,
        }
    }
}

fn codes<S: AsRef<str>>(names: &[S]) -> BTreeSet<u16> {
    names.iter().filter_map(|n| btn_code(n.as_ref())).collect()
}

/// A list of button names or separate lists for the Deck and regular gamepads (format of `diktilo.py`).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Names {
    Both(Vec<String>),
    Kinds {
        #[serde(default)]
        deck: Vec<String>,
        #[serde(default)]
        pad: Vec<String>,
    },
}

#[derive(Debug, Default, Deserialize)]
struct ButtonsFile {
    fidbek: Option<FidbekSection>,
}

#[derive(Debug, Default, Deserialize)]
struct FidbekSection {
    domyslnie: Option<Names>,
    /// Lista dodatkowych skrótów (każdy jak `domyslnie`); pusta lista wyłącza wbudowany L3 + R3.
    dodatkowe: Option<Vec<Names>>,
    aplikacje: Option<HashMap<String, Names>>,
    klawisz: Option<HashMap<String, String>>,
    tytul: Option<HashMap<String, String>>,
    slug: Option<HashMap<String, String>>,
    domyslny_slug: Option<String>,
}

/// Shortcut for `xdotool key`: only key names and `+` (the value from the file goes to argv).
pub fn is_safe_key_combo(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'+')
}

/// Feedback settings: buttons, shortcuts for mpv windows, window → application slug map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FidbekMap {
    /// Combination everywhere `apps` does not say otherwise.
    pub default: Combos,
    /// Additional shortcuts next to the main one (same effect): they work wherever the main shortcut is not disabled.
    /// Built in: L3 + R3 (both stick clicks) on the Deck and ordinary pads; the apps' Steam Input layouts mute them in the chord.
    pub extra: Vec<Combos>,
    /// Window class (lowercase) → combination; empty disables feedback in that application.
    pub apps: HashMap<String, Combos>,
    /// Window class → shortcut sent to it instead of recording in the daemon.
    pub keys: HashMap<String, String>,
    /// Window title fragment (lowercase) → slug; such a window does NOT get the shortcut.
    pub titles: BTreeMap<String, String>,
    /// Window class (lowercase) → application slug (a repo with a backlog).
    pub slugs: HashMap<String, String>,
    pub default_slug: String,
}

fn pairs(list: &[(&str, &str)]) -> HashMap<String, String> {
    list.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

impl Default for FidbekMap {
    /// Built-in defaults from `DEFAULT_BUTTONS["fidbek"]` in `diktilo.py`.
    fn default() -> Self {
        Self {
            // Deck: L4 + R4 (the upper back paddles; the user's decision 2026-11-21, PC-006 in the steamdeck repo, TASK-88). A single
            // L4/R4 switches applications in saltilo-deck (after ≥ 120 ms of holding); a second paddle pressed earlier
            // = a chord, saltilo does nothing, and feedback fires only after HOLD (0.5 s) of both.
            // Regular gamepads: L2 + R2 + View + Menu (the user's decision 2026-11-12; Y+Menu cannot be pressed together with one
            // thumb; 8BitDo sets C + Z in `przyciski.json`). R2 held first makes this a shortcut disjoint
            // from dictation (View+Menu): `ButtonMap::closes` does not close dictation while R2 is held.
            default: Combos {
                deck: codes(&["DECK_L4", "DECK_R4"]),
                pad: codes(&["BTN_TL2", "BTN_TR2", "BTN_SELECT", "BTN_START"]),
            },
            extra: vec![Combos { deck: codes(&["BTN_THUMBL", "BTN_THUMBR"]), pad: codes(&["BTN_THUMBL", "BTN_THUMBR"]) }],
            apps: HashMap::new(),
            keys: pairs(&[("mpv", "ctrl+alt+f")]),
            titles: pairs(&[("spektilo", "spektilo"), ("kinetoskopo", "kinetoskopo")])
                .into_iter()
                .collect(),
            slugs: pairs(&[
                ("konsole", "steamdeck"),
                ("vivaldi-stable", "steamdeck"),
                ("kodi", "steamdeck"),
                ("luajit", "steamdeck"),
                ("audilo", "audilo"),
                ("audilo-ekran", "audilo"),
                ("qml runtime", "audilo"),
            ]),
            default_slug: DEFAULT_SLUG.to_owned(),
        }
    }
}

impl FidbekMap {
    /// Parses `przyciski.json` and overlays the `fidbek` section on the built-in one (like Python: `domyslnie` and
    /// `domyslny_slug` replace, the rest adds/overwrites entries). Unknown button names are
    /// skipped; so is a shortcut with disallowed characters, and an empty shortcut removes the window's entry.
    pub fn from_json(text: &str) -> Result<Self, String> {
        // Without `e.to_string()`: the serde message contains fragments of the file's value (as in ButtonMap).
        let file: ButtonsFile = serde_json::from_str(text).map_err(|e| {
            let kind = match e.classify() {
                serde_json::error::Category::Io => "błąd odczytu",
                serde_json::error::Category::Syntax => "błąd składni JSON",
                serde_json::error::Category::Data => "zły format sekcji fidbek",
                serde_json::error::Category::Eof => "plik urwany",
            };
            format!("{kind} (linia {}, kolumna {})", e.line(), e.column())
        })?;
        let mut map = Self::default();
        let Some(section) = file.fidbek else {
            return Ok(map);
        };
        if let Some(names) = &section.domyslnie {
            map.default = Combos::from_names(names);
        }
        if let Some(list) = &section.dodatkowe {
            map.extra = list.iter().map(Combos::from_names).collect();
        }
        for (class, names) in section.aplikacje.unwrap_or_default() {
            map.apps.insert(class.to_lowercase(), Combos::from_names(&names));
        }
        for (class, key) in section.klawisz.unwrap_or_default() {
            let class = class.to_lowercase();
            if key.is_empty() {
                map.keys.remove(&class);
            } else if is_safe_key_combo(&key) {
                map.keys.insert(class, key);
            } else {
                tracing::warn!(class = %class, "fidbek: skrót w przyciski.json ma niedozwolone znaki — pomijam");
            }
        }
        for (part, slug) in section.tytul.unwrap_or_default() {
            map.titles.insert(part.to_lowercase(), slug);
        }
        for (class, slug) in section.slug.unwrap_or_default() {
            map.slugs.insert(class.to_lowercase(), slug);
        }
        if let Some(slug) = section.domyslny_slug.filter(|s| !s.trim().is_empty()) {
            map.default_slug = slug;
        }
        Ok(map)
    }

    /// Loads the file; no file → built-ins without a message, unreadable or too large →
    /// built-ins + a warning (like `ButtonMap::load`: only a regular file ≤ 1 MiB).
    pub fn load(path: &Path) -> Self {
        let text = match std::fs::metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Ok(m) if !m.is_file() || m.len() > pad::MAX_BUTTONS_FILE_BYTES => {
                tracing::warn!(path = %path.display(), "fidbek: przyciski.json to nie zwykły plik ≤ 1 MiB, używam domyślnych");
                return Self::default();
            }
            _ => match std::fs::read_to_string(path) {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!(path = %path.display(), %e, "fidbek: przyciski.json nieczytelny, używam domyślnych");
                    return Self::default();
                }
            },
        };
        Self::from_json(&text).unwrap_or_else(|e| {
            tracing::warn!(path = %path.display(), %e, "fidbek: przyciski.json nieczytelny, używam domyślnych");
            Self::default()
        })
    }

    /// Combination for a window class and device kind (empty = feedback disabled in that application).
    pub fn combo_for(&self, class: Option<&str>, kind: PadKind) -> &BTreeSet<u16> {
        class
            .and_then(|c| self.apps.get(&c.to_lowercase()))
            .unwrap_or(&self.default)
            .for_kind(kind)
    }

    /// All feedback combinations for a window class and device kind: the main one, then the extra ones. An empty main one
    /// (feedback disabled in that application) disables the extra ones too; empty extra ones are skipped.
    pub fn combos_for(&self, class: Option<&str>, kind: PadKind) -> Vec<&BTreeSet<u16>> {
        let main = self.combo_for(class, kind);
        if main.is_empty() {
            return Vec::new();
        }
        std::iter::once(main)
            .chain(self.extra.iter().map(|c| c.for_kind(kind)).filter(|c| !c.is_empty()))
            .collect()
    }

    /// All buttons from any combination — only their presses are worth checking
    /// (the focus query means subprocesses).
    pub fn candidates(&self) -> BTreeSet<u16> {
        std::iter::once(&self.default)
            .chain(self.apps.values())
            .chain(self.extra.iter())
            .flat_map(|c| c.deck.iter().chain(c.pad.iter()))
            .copied()
            .collect()
    }

    /// The shortcut the daemon sends to a window of this class instead of recording.
    pub fn key_for(&self, class: Option<&str>) -> Option<&str> {
        self.keys.get(&class?.to_lowercase()).map(String::as_str)
    }

    /// Slug from a `tytul` entry when the window title contains its fragment.
    pub fn slug_from_title(&self, title: &str) -> Option<&str> {
        let low = title.to_lowercase();
        self.titles
            .iter()
            .find(|(part, _)| low.contains(part.as_str()))
            .map(|(_, slug)| slug.as_str())
    }

    /// Application slug: from the window title, then from the class, finally the default.
    pub fn slug_for(&self, class: Option<&str>, title: &str) -> &str {
        self.slug_from_title(title)
            .or_else(|| class.and_then(|c| self.slugs.get(&c.to_lowercase())).map(String::as_str))
            .unwrap_or(&self.default_slug)
    }
}

// ── hold ──

/// What to do now: nothing, wait (at most this long), or a "hit" (returned once).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Poll {
    Idle,
    Wait(Duration),
    Fire,
}

/// Hold machine: an armed combination fires once when all its buttons are held
/// for `hold`; releasing any of them early disarms it (it was not feedback).
#[derive(Debug)]
pub struct HoldMachine {
    hold: Duration,
    armed: Option<(BTreeSet<u16>, Instant)>,
    /// The combination that fired and is still held (to report the release).
    fired: Option<BTreeSet<u16>>,
    /// The moment the armed combination closed (start of the progress bar).
    down_at: Option<Instant>,
    /// Progress bar already reported for this press.
    progress_sent: bool,
    /// The combination has just closed (to be picked up by [`HoldMachine::take_down`]).
    down_edge: bool,
    /// The combination was released early (to be picked up by [`HoldMachine::take_tap`]).
    tapped: bool,
}

impl HoldMachine {
    pub fn new(hold: Duration) -> Self {
        Self { hold, armed: None, fired: None, down_at: None, progress_sent: false, down_edge: false, tapped: false }
    }

    /// The combination has just closed. One already armed or held stays as it is (`false`).
    pub fn press(&mut self, combo: BTreeSet<u16>, now: Instant) -> bool {
        if self.armed.is_none() && self.fired.is_none() {
            self.armed = Some((combo, now + self.hold));
            self.down_at = Some(now);
            self.progress_sent = false;
            self.down_edge = true;
            return true;
        }
        false
    }

    /// `true` once after the combination closes (toggle mode: immediate end of an ongoing recording).
    pub fn take_down(&mut self) -> bool {
        std::mem::take(&mut self.down_edge)
    }

    /// `true` once after the combination is released before `hold` elapses (a "tap").
    pub fn take_tap(&mut self) -> bool {
        std::mem::take(&mut self.tapped)
    }

    /// `true` once per press, when `after` has elapsed since closing and `hold` has not yet (progress bar).
    pub fn take_progress(&mut self, now: Instant, after: Duration) -> bool {
        match (self.armed.as_ref(), self.down_at) {
            (Some(_), Some(t)) if !self.progress_sent && now.saturating_duration_since(t) >= after => {
                self.progress_sent = true;
                true
            }
            _ => false,
        }
    }

    /// In how long to show the progress bar (`None` = not applicable: nothing armed or already shown).
    pub fn progress_wait(&self, now: Instant, after: Duration) -> Option<Duration> {
        match (self.armed.as_ref(), self.down_at) {
            (Some(_), Some(t)) if !self.progress_sent => Some((t + after).saturating_duration_since(now)),
            _ => None,
        }
    }

    /// Button release. `true` = a combination that already fired was released (end of
    /// the hold); releasing early only disarms.
    pub fn release(&mut self, code: u16) -> bool {
        if self.armed.as_ref().is_some_and(|(combo, _)| combo.contains(&code)) {
            self.armed = None;
            self.down_at = None;
            self.tapped = true;
        }
        if self.fired.as_ref().is_some_and(|combo| combo.contains(&code)) {
            self.fired = None;
            return true;
        }
        false
    }

    /// The device is gone: like [`Self::release`] of the whole combination, but never a tap.
    pub fn cancel(&mut self) -> bool {
        self.armed = None;
        self.down_at = None;
        self.down_edge = false;
        self.fired.take().is_some()
    }

    pub fn poll(&mut self, now: Instant) -> Poll {
        let Some((_, deadline)) = self.armed.as_ref() else {
            return Poll::Idle;
        };
        let deadline = *deadline;
        if now >= deadline {
            self.fired = self.armed.take().map(|(combo, _)| combo);
            self.down_at = None;
            Poll::Fire
        } else {
            Poll::Wait(deadline - now)
        }
    }
}

/// What the gamepad observer reports to the feedback task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadEvent {
    /// A combination held for [`HOLD`] (toggle mode: [`HOLD_REVIEW`]).
    Held,
    /// The held combination was released.
    Released,
    /// Toggle mode only: the combination closed.
    Down,
    /// Toggle mode only: [`PROGRESS_AFTER`] has elapsed and [`HOLD_REVIEW`] has not yet (progress bar).
    Progress,
    /// Toggle mode only: the combination was released before [`HOLD_REVIEW`] (a "tap").
    Tap,
    /// Toggle mode only, when the review is open in the overlay: a shoulder button was pressed (list control).
    Key(ReviewKey),
}

/// Review control in the overlay. Only L5 and R5 (short or long): L4/R4 serve on the Deck to switch
/// applications, and A/B/≡/D-pad would reach the focused application. The daemon reads L5/R5 from hidraw independently of Steam Input
/// (same as the L5+R5 shortcut), so the press does not leak to the application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewKey {
    /// R5 short: cursor to the next proposal (cyclically).
    Next,
    /// L5 short: select / deselect the proposal under the cursor.
    Toggle,
    /// R5 long: approve the selected.
    Approve,
    /// L5 long: reject the note (closes the review).
    Dismiss,
}

/// Codes of L5 and R5 (`DECK_L5`, `DECK_R5`).
const BACK_L5: u16 = 0x2c2;
const BACK_R5: u16 = 0x2c3;
/// Counterparts on a regular 8BitDo Ultimate 2C gamepad (without back paddles): `BTN_C` = left, `BTN_Z` = right.
const PAD_L: u16 = 0x132;
const PAD_R: u16 = 0x135;
/// How long L5/R5 must be held in the review for the press to be "long" (approve / reject).
pub const REVIEW_LONG: Duration = Duration::from_millis(600);

impl ReviewKey {
    pub fn from_press(code: u16, long: bool) -> Option<Self> {
        match (code, long) {
            (BACK_R5 | PAD_R, false) => Some(Self::Next),
            (BACK_L5 | PAD_L, false) => Some(Self::Toggle),
            (BACK_R5 | PAD_R, true) => Some(Self::Approve),
            (BACK_L5 | PAD_L, true) => Some(Self::Dismiss),
            _ => None,
        }
    }
}

/// Distinguishes a short and a long press of L5/R5 in the review. A long one fires after [`REVIEW_LONG`] while still
/// held (without waiting for the release), a short one on release. Two buttons at once (an L5+R5 chord) do nothing.
#[derive(Debug, Default)]
struct ReviewPad {
    held: Option<(u16, Instant)>,
    /// Press already handled (the long one fired or it was a chord) — the release does nothing.
    spent: bool,
}

impl ReviewPad {
    fn press(&mut self, code: u16, now: Instant) {
        if !matches!(code, BACK_L5 | BACK_R5 | PAD_L | PAD_R) {
            return;
        }
        if self.held.is_some() {
            self.spent = true;
        } else {
            self.held = Some((code, now));
            self.spent = false;
        }
    }

    fn release(&mut self, code: u16) -> Option<ReviewKey> {
        if self.held.is_some_and(|(c, _)| c == code) {
            self.held = None;
            if !std::mem::take(&mut self.spent) {
                return ReviewKey::from_press(code, false);
            }
        }
        None
    }

    fn poll(&mut self, now: Instant) -> Option<ReviewKey> {
        let (code, since) = self.held?;
        if !self.spent && now.saturating_duration_since(since) >= REVIEW_LONG {
            self.spent = true;
            return ReviewKey::from_press(code, true);
        }
        None
    }

    /// In how long the long-press threshold elapses (`None` = nothing is waiting).
    fn wait(&self, now: Instant) -> Option<Duration> {
        let (_, since) = self.held?;
        (!self.spent).then(|| (since + REVIEW_LONG).saturating_duration_since(now))
    }

    fn reset(&mut self) {
        self.held = None;
        self.spent = false;
    }
}

/// Matching presses to the combination of the focused application + hold.
#[derive(Debug)]
pub struct Matcher {
    map: Arc<FidbekMap>,
    candidates: BTreeSet<u16>,
    machine: HoldMachine,
    /// The device on which the current combination was pressed; the same button on another one does not release it.
    holder: Option<PathBuf>,
    kinds: HashMap<PathBuf, PadKind>,
}

impl Matcher {
    pub fn new(map: Arc<FidbekMap>, hold: Duration) -> Self {
        Self {
            candidates: map.candidates(),
            map,
            machine: HoldMachine::new(hold),
            holder: None,
            kinds: HashMap::new(),
        }
    }

    pub fn set_kind(&mut self, device: PathBuf, kind: PadKind) {
        self.kinds.insert(device, kind);
    }

    /// `focus` (the focused window class) is called lazily, only for a button from some combination.
    /// `true` = the held (fired) combination was released.
    pub fn on_change(&mut self, p: &PadPress, now: Instant, focus: impl FnOnce() -> Option<String>) -> bool {
        if !p.pressed {
            if self.holder.as_ref() != Some(&p.device) {
                return false;
            }
            return if p.lost { self.machine.cancel() } else { self.machine.release(p.code) };
        }
        if !self.candidates.contains(&p.code) {
            return false;
        }
        let kind = self.kinds.get(&p.device).copied().unwrap_or(PadKind::Pad);
        let class = focus();
        let hit = self
            .map
            .combos_for(class.as_deref(), kind)
            .into_iter()
            .find(|combo| combo.contains(&p.code) && combo.is_subset(&p.down))
            .cloned();
        if let Some(combo) = hit {
            if self.machine.press(combo, now) {
                self.holder = Some(p.device.clone());
            }
        }
        false
    }

    pub fn poll(&mut self, now: Instant) -> Poll {
        self.machine.poll(now)
    }

    pub fn take_down(&mut self) -> bool {
        self.machine.take_down()
    }

    pub fn take_tap(&mut self) -> bool {
        self.machine.take_tap()
    }

    pub fn take_progress(&mut self, now: Instant, after: Duration) -> bool {
        self.machine.take_progress(now, after)
    }

    pub fn progress_wait(&self, now: Instant, after: Duration) -> Option<Duration> {
        self.machine.progress_wait(now, after)
    }
}

/// A thread with its own gamepad readers: after a combination is held it sends [`PadEvent::Held`], after it
/// is released [`PadEvent::Released`]. `toggle` (toggle mode) changes the hold time to [`HOLD_REVIEW`]
/// and adds the events [`PadEvent::Down`], [`PadEvent::Progress`], [`PadEvent::Tap`]. Ends when the receiver disappears.
pub fn spawn_pad_watch(
    map: Arc<FidbekMap>,
    hits: mpsc::UnboundedSender<PadEvent>,
    toggle: bool,
    review_active: Arc<AtomicBool>,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("fidbek-pad".into())
        .spawn(move || watch(map, hits, toggle, review_active))
        .map(|_| ())
}

fn watch(map: Arc<FidbekMap>, hits: mpsc::UnboundedSender<PadEvent>, toggle: bool, review_active: Arc<AtomicBool>) {
    let (tx, rx) = std_mpsc::channel::<PadPress>();
    let stop = Arc::new(AtomicBool::new(false));
    let active: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));
    let mut warned: HashSet<PathBuf> = HashSet::new();
    let mut matcher = Matcher::new(map, if toggle { HOLD_REVIEW } else { HOLD });
    let mut next_scan = Instant::now();
    let mut review_pad = ReviewPad::default();
    loop {
        let now = Instant::now();
        if now >= next_scan {
            next_scan = now + pad::RESCAN_INTERVAL;
            for dev in pad::detect() {
                let path = dev.path().to_path_buf();
                if active.lock().unwrap().contains(&path) {
                    continue;
                }
                match pad::open_device(&dev) {
                    Ok(file) => {
                        matcher.set_kind(path.clone(), PadKind::of(&dev));
                        active.lock().unwrap().insert(path.clone());
                        tracing::info!(device = %dev.label(), "fidbek: pad podłączony");
                        let (active2, path2) = (active.clone(), path.clone());
                        let spawned = pad::spawn_reader(dev, file, tx.clone(), stop.clone(), move || {
                            active2.lock().unwrap().remove(&path2);
                        });
                        if let Err(e) = spawned {
                            active.lock().unwrap().remove(&path);
                            tracing::warn!(%e, "fidbek: nie udało się uruchomić czytnika pada");
                        }
                    }
                    Err(e) => {
                        if warned.insert(path) {
                            tracing::warn!(%e, "fidbek: nie można otworzyć pada");
                        }
                    }
                }
            }
        }
        let now = Instant::now();
        let mut wait = next_scan.saturating_duration_since(now);
        match matcher.poll(now) {
            Poll::Fire => {
                if hits.send(PadEvent::Held).is_err() {
                    break;
                }
            }
            Poll::Wait(d) => wait = wait.min(d),
            Poll::Idle => {}
        }
        if review_active.load(Ordering::Relaxed) {
            if let Some(k) = review_pad.poll(now) {
                if hits.send(PadEvent::Key(k)).is_err() {
                    break;
                }
            }
            if let Some(d) = review_pad.wait(now) {
                wait = wait.min(d.max(Duration::from_millis(5)));
            }
        }
        if toggle {
            if matcher.take_progress(now, PROGRESS_AFTER) && hits.send(PadEvent::Progress).is_err() {
                break;
            }
            if let Some(d) = matcher.progress_wait(now, PROGRESS_AFTER) {
                wait = wait.min(d.max(Duration::from_millis(5)));
            }
        }
        match rx.recv_timeout(wait) {
            Ok(p) => {
                // review in the overlay: presses go to the list control, not to shortcut recognition
                // (releases still reach the machine, so that the hold that opened the review gets closed)
                if review_active.load(Ordering::Relaxed) {
                    let key = if p.lost {
                        review_pad.reset(); // a disconnected pad has not chosen anything
                        None
                    } else if p.pressed {
                        review_pad.press(p.code, Instant::now());
                        None
                    } else {
                        review_pad.release(p.code)
                    };
                    if let Some(k) = key {
                        if hits.send(PadEvent::Key(k)).is_err() {
                            break;
                        }
                    }
                    if p.pressed {
                        continue;
                    }
                } else {
                    review_pad.reset();
                }
                let released = matcher.on_change(&p, Instant::now(), || {
                    focus::focused_class(focus::focused_display().as_deref())
                });
                if toggle {
                    if matcher.take_down() && hits.send(PadEvent::Down).is_err() {
                        break;
                    }
                    if matcher.take_tap() && hits.send(PadEvent::Tap).is_err() {
                        break;
                    }
                }
                if released && hits.send(PadEvent::Released).is_err() {
                    break;
                }
            }
            Err(std_mpsc::RecvTimeoutError::Timeout) => {}
            Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    stop.store(true, Ordering::Relaxed);
}

// ── recording cycle ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    /// `StartFile` went out, waiting for `Recording`.
    Starting(Instant),
    Recording,
    /// Recording finished, waiting for `Result`.
    Processing,
}

/// Decision after a hit (apart from the mpv shortcut case, which is decided earlier).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitAction {
    Ignore,
    Start,
    Stop,
}

/// Effect of a core event on an ongoing feedback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    /// The button was released during the start: the recording has already begun, it must be ended.
    Stop,
    /// The note text is ready to be sent.
    Deliver(String),
    /// The recording failed or nothing was recognised (a reason without the note content).
    Failed(String),
}

/// Cycle machine: hit → start/stop, core events → result. Does no I/O.
#[derive(Debug)]
pub struct Flow {
    phase: Phase,
    /// A recording we did not order is in progress (regular dictation) — feedback does not interrupt it.
    other_busy: bool,
    last_hit: Option<Instant>,
    /// The combination is held since our start (releasing is to end the recording).
    held: bool,
    /// Released during `Starting`: stop as soon as the recording starts.
    stop_pending: bool,
}

impl Default for Flow {
    fn default() -> Self {
        Self::new()
    }
}

impl Flow {
    pub fn new() -> Self {
        Self {
            phase: Phase::Idle,
            other_busy: false,
            last_hit: None,
            held: false,
            stop_pending: false,
        }
    }

    pub fn is_idle(&self) -> bool {
        self.phase == Phase::Idle
    }

    /// A recording ordered by feedback is in progress.
    pub fn is_recording(&self) -> bool {
        self.phase == Phase::Recording
    }

    /// Toggle mode: a "tap" starts the recording or ends it; nobody calls `release()` afterwards.
    pub fn decide_toggle(&mut self, now: Instant) -> HitAction {
        let action = self.decide(now);
        self.held = false;
        action
    }

    /// `true` = the hit is too close to the previous one (bounce), to be skipped.
    pub fn debounced(&mut self, now: Instant) -> bool {
        if self.last_hit.is_some_and(|t| now.saturating_duration_since(t) <= DEBOUNCE) {
            return true;
        }
        self.last_hit = Some(now);
        false
    }

    pub fn decide(&mut self, now: Instant) -> HitAction {
        if let Phase::Starting(t) = self.phase {
            if now.saturating_duration_since(t) > STARTING_TIMEOUT {
                self.reset();
            }
        }
        match self.phase {
            Phase::Recording => {
                // another hold during recording (e.g. after a lost release) ends it
                self.held = false;
                HitAction::Stop
            }
            Phase::Starting(_) | Phase::Processing => HitAction::Ignore,
            Phase::Idle if self.other_busy => HitAction::Ignore,
            Phase::Idle => {
                self.phase = Phase::Starting(now);
                self.held = true;
                self.stop_pending = false;
                HitAction::Start
            }
        }
    }

    /// The held combination was released. Ends only a recording that we started with this
    /// hold; a release during the start postpones the stop until `Recording`.
    pub fn release(&mut self) -> HitAction {
        if !std::mem::take(&mut self.held) {
            return HitAction::Ignore;
        }
        match self.phase {
            Phase::Recording => HitAction::Stop,
            Phase::Starting(_) => {
                self.stop_pending = true;
                HitAction::Ignore
            }
            Phase::Idle | Phase::Processing => HitAction::Ignore,
        }
    }

    fn reset(&mut self) {
        self.phase = Phase::Idle;
        self.held = false;
        self.stop_pending = false;
    }

    pub fn event(&mut self, ev: &Event) -> Outcome {
        match ev {
            Event::State { state } => match state {
                RecordingState::Recording => {
                    if matches!(self.phase, Phase::Starting(_)) {
                        self.phase = Phase::Recording;
                        if std::mem::take(&mut self.stop_pending) {
                            return Outcome::Stop;
                        }
                    } else {
                        self.other_busy = true;
                    }
                    Outcome::None
                }
                RecordingState::Processing => {
                    self.other_busy = false;
                    if self.phase == Phase::Recording {
                        self.phase = Phase::Processing;
                        self.held = false;
                    }
                    Outcome::None
                }
                RecordingState::Done => {
                    self.other_busy = false;
                    if self.phase == Phase::Processing {
                        self.phase = Phase::Idle;
                        Outcome::Failed("nic nie rozpoznano".into())
                    } else {
                        Outcome::None
                    }
                }
                RecordingState::Error => {
                    self.other_busy = false;
                    self.fail("błąd rozpoznawania".into())
                }
                RecordingState::Idle => {
                    // cancellation: nothing to send, no error signal
                    self.other_busy = false;
                    if matches!(self.phase, Phase::Starting(_) | Phase::Recording) {
                        self.reset();
                    }
                    Outcome::None
                }
            },
            Event::Result { text, .. } if self.phase == Phase::Processing => {
                self.phase = Phase::Idle;
                Outcome::Deliver(text.clone())
            }
            Event::Error { message } => self.fail(message.clone()),
            _ => Outcome::None,
        }
    }

    fn fail(&mut self, reason: String) -> Outcome {
        if self.phase == Phase::Idle {
            Outcome::None
        } else {
            self.reset();
            Outcome::Failed(reason)
        }
    }
}

// ── context, request, write ──

/// The window with focus at the moment of the hit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowInfo {
    pub display: Option<String>,
    pub class: Option<String>,
    pub title: String,
}

pub fn window_info(runner: &dyn CommandRunner) -> WindowInfo {
    let display = focus::focused_display_with(runner);
    let class = focus::focused_class_with(runner, display.as_deref());
    let title = focus::focused_title_with(runner, display.as_deref()).unwrap_or_default();
    WindowInfo { display, class, title }
}

/// `xdotool key -- <shortcut>` to the focused window on `display`; `--` so the shortcut is not taken as an option.
pub fn send_key(runner: &dyn CommandRunner, display: Option<&str>, key: &str) -> bool {
    runner.run("xdotool", &["key", "--", key], display).is_some()
}

/// What the user has on screen at the moment of the hit: application slug, window description and screenshot.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub id: String,
    pub app: String,
    pub t: u64,
    pub ekran: Value,
    pub shot: Option<PathBuf>,
}

impl Ctx {
    /// Stores the local screenshot in the preview archive (`<state directory>/zrzuty/<id>.png`, the Tikety app, TASK-86);
    /// the copy in the Syncthing folder is separate and the server takes it.
    pub fn discard(&self) {
        if let Some(p) = &self.shot {
            crate::fidbek_okno::archive_shot(p, &self.id);
        }
    }
}

pub fn make_ctx(map: &FidbekMap, info: &WindowInfo, id: String, t: u64, shot: Option<PathBuf>) -> Ctx {
    let class = info.class.as_deref();
    let title = info.title.as_str();
    let mut ekran = serde_json::Map::new();
    ekran.insert("widok".into(), json!(if title.is_empty() { class.unwrap_or("?") } else { title }));
    ekran.insert("okno".into(), json!(class.unwrap_or("?")));
    if let Some(c) = class {
        if !title.is_empty() && title.to_lowercase() != c {
            ekran.insert("tytul_okna".into(), json!(title));
        }
    }
    Ctx {
        id,
        app: map.slug_for(class, title).to_owned(),
        t,
        ekran: Value::Object(ekran),
        shot,
    }
}

/// Request identifier: `<seconds>-deck-<6 hex digits>` as in `diktilo.py`.
pub fn new_id(now: SystemTime) -> String {
    let d = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let r = (d.subsec_nanos() ^ (std::process::id() << 12)) & 0x00FF_FFFF;
    format!("{}-{DEVICE}-{r:06x}", d.as_secs())
}

/// The `tryb` (mode) field of the `fidbek` request: the server splits the note into ticket proposals and does not create them
/// (they are created only by [`build_approval`] after acceptance in the window).
pub const MODE_PROPOSALS: &str = "propozycje";
/// Maximum number of ticket proposals from one note (like the server's `MAX_PROPOZYCJE`).
pub const MAX_PROPOSALS: usize = 8;

/// Body of the `fidbek` request (one ticket right away). `Err` = the note is too short (silence from the microphone).
pub fn build_request(ctx: &Ctx, text: &str, shot_name: Option<&str>) -> Result<Value, String> {
    build_request_mode(ctx, text, shot_name, false)
}

/// Like [`build_request`]; `propose` = `tryb: "propozycje"`.
pub fn build_request_mode(ctx: &Ctx, text: &str, shot_name: Option<&str>, propose: bool) -> Result<Value, String> {
    let text = text.trim();
    if text.chars().count() < MIN_TEXT_CHARS {
        return Err("za krótka uwaga albo cisza z mikrofonu".into());
    }
    let tekst: String = text.chars().take(MAX_TEXT_CHARS).collect();
    let mut body = json!({
        "typ": "fidbek",
        "od": DEVICE,
        "t": ctx.t,
        "app": ctx.app,
        "tekst": tekst,
        "ekran": ctx.ekran,
    });
    if let Some(name) = shot_name {
        body["zrzut"] = json!(name);
    }
    if propose {
        body["tryb"] = json!(MODE_PROPOSALS);
    }
    Ok(body)
}

/// `*.part` → rename: Syncthing ignores `*.part` (`.stignore` of the yt-video folder), so it does not distribute
/// half a file.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".part");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

/// Writes the request (and the screenshot) in `<root>/.spektilo`. `Ok(id)` or the failure reason.
pub fn send_request(root: &Path, ctx: &Ctx, text: &str) -> Result<String, String> {
    send_request_mode(root, ctx, text, false)
}

/// Like [`send_request`]; `propose` = the server will answer with ticket proposals ([`Reply::Proposals`]).
pub fn send_request_mode(root: &Path, ctx: &Ctx, text: &str, propose: bool) -> Result<String, String> {
    send_request_timed(root, ctx, text, propose, None)
}

/// Epoch seconds with milliseconds (timestamps of feedback steps, TASK-86.6).
pub fn epoch_secs_f64(t: SystemTime) -> f64 {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    (d.as_millis() as f64) / 1000.0
}

/// Like [`send_request_mode`]; `czasy` (timings; e.g. `{"nagranie_koniec": …, "tekst": …}`, epoch seconds) goes into the request
/// as the `czasy` field — the server uses them to assemble a delay timeline (`python3 -m yt_smart.fidbek_czasy`).
pub fn send_request_timed(root: &Path, ctx: &Ctx, text: &str, propose: bool, czasy: Option<Value>) -> Result<String, String> {
    send_request_extra(root, ctx, text, propose, czasy, Value::Null)
}

/// Like [`send_request_timed`]; `extra` (a JSON object) = additional request fields appended at the end — the feedback window
/// sends `sesja: true` this way (TASK-90: after the ticket is created, start a session in the app's repo). A value other than an object = no change.
pub fn send_request_extra(root: &Path, ctx: &Ctx, text: &str, propose: bool, czasy: Option<Value>, extra: Value) -> Result<String, String> {
    build_request_mode(ctx, text, None, propose)?; // note too short: without copying the screenshot
    let base = root.join(".spektilo");
    if !base.is_dir() {
        return Err(format!("brak folderu biblioteki {}", base.display()));
    }
    let io = |what: &str, e: std::io::Error| format!("{what}: {e}");
    let mut shot_name = None;
    if let Some(shot) = &ctx.shot {
        let name = format!("{}-zrzut.png", ctx.id);
        let data = std::fs::read(shot).map_err(|e| io("odczyt zrzutu", e))?;
        std::fs::create_dir_all(base.join("fidbek")).map_err(|e| io("zapis prośby", e))?;
        write_atomic(&base.join("fidbek").join(&name), &data).map_err(|e| io("zapis zrzutu", e))?;
        shot_name = Some(name);
    }
    let mut body = build_request_mode(ctx, text, shot_name.as_deref(), propose)?;
    if let Some(mut c) = czasy.filter(Value::is_object) {
        c["zapis"] = json!(epoch_secs_f64(SystemTime::now()));
        body["czasy"] = c;
    }
    if let Value::Object(m) = extra {
        for (k, v) in m {
            body[k] = v;
        }
    }
    deliver(&base, &ctx.id, &body)?;
    Ok(ctx.id.clone())
}

/// Delivers request `body` with `id` to the server (TASK-86.6): first HTTPS over the tailnet ([`crate::fidbek_http`], when
/// configured), and with no channel or on error a file in `<root>/.spektilo/petoj/` (Syncthing — a fallback, the same `id`,
/// so the server creates just one ticket anyway). `base` = `<root>/.spektilo`.
fn deliver(base: &Path, id: &str, body: &Value) -> Result<(), String> {
    match crate::fidbek_http::try_deliver(id, body) {
        crate::fidbek_http::Outcome::Sent => return Ok(()),
        crate::fidbek_http::Outcome::Disabled => {}
        crate::fidbek_http::Outcome::Failed(why) => {
            tracing::warn!(id, %why, "fidbek: HTTPS nie wyszedł — wysyłam plikiem (Syncthing)");
        }
    }
    let io = |e: std::io::Error| format!("zapis prośby: {e}");
    let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(base.join("petoj")).map_err(io)?;
    write_atomic(&base.join("petoj").join(format!("{id}.json")), &bytes).map_err(io)
}

/// Id of the approving request (`fidbek_zatwierdz`) for request `id`.
pub fn approval_id(id: &str) -> String {
    format!("{id}-zatw")
}

/// Body of the `fidbek_zatwierdz` request: numbers (from 0) of the chosen proposals of request `id`.
pub fn build_approval(id: &str, chosen: &[usize], t: u64) -> Result<Value, String> {
    if !crate::fidbek_okno::valid_id(id) {
        return Err("niepoprawny identyfikator fidbeku".into());
    }
    let mut ids = chosen.to_vec();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Err("nie wybrano żadnego tiketu".into());
    }
    if ids.len() != chosen.len() || ids.len() > MAX_PROPOSALS || ids.last().is_some_and(|&i| i >= MAX_PROPOSALS) {
        return Err("niepoprawny wybór tiketów".into());
    }
    Ok(json!({ "typ": "fidbek_zatwierdz", "od": DEVICE, "t": t, "id": id, "wybrane": ids }))
}

/// Writes the approving request to `<root>/.spektilo/petoj`. `Ok(id of the approving request)`; the server's
/// response (tickets) is read under this id, not under the note id.
pub fn send_approval(root: &Path, id: &str, chosen: &[usize], t: u64) -> Result<String, String> {
    let body = build_approval(id, chosen, t)?;
    write_request(root, &approval_id(id), &body)
}

/// Writes any request `body` under `<root>/.spektilo/petoj/<id>.json` (atomically, via `*.part`).
/// Shared by approval and the Tikety app requests (TASK-86). `Ok(id)` or the failure reason.
pub fn write_request(root: &Path, id: &str, body: &Value) -> Result<String, String> {
    if !crate::fidbek_okno::valid_id(id) {
        return Err("niepoprawny identyfikator prośby".into());
    }
    let base = root.join(".spektilo");
    if !base.is_dir() {
        return Err(format!("brak folderu biblioteki {}", base.display()));
    }
    deliver(&base, id, body)?;
    Ok(id.to_owned())
}

/// Gamescope screenshot (`gamescopectl screenshot`). Gamescope writes the file only after the command,
/// so we wait until it stops growing (up to ~3 s). `None` = feedback goes without a screenshot.
pub fn take_screenshot(dir: &Path, id: &str) -> Option<PathBuf> {
    let path = dir.join(format!("zrzut-{id}.png"));
    let mut cmd = Command::new("gamescopectl");
    cmd.arg("screenshot")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        // SAFETY: getuid has no preconditions or side effects.
        cmd.env("XDG_RUNTIME_DIR", format!("/run/user/{}", unsafe { libc::getuid() }));
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        cmd.env("WAYLAND_DISPLAY", "gamescope-0");
    }
    let mut child = match spawn_retry(&mut cmd) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(%e, "fidbek: zrzut ekranu nie wyszedł");
            return None;
        }
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let mut size: i64 = -1;
    for _ in 0..30 {
        let now = std::fs::metadata(&path).map(|m| m.len() as i64).unwrap_or(0);
        if now > 0 && now == size {
            return Some(path);
        }
        size = now;
        std::thread::sleep(Duration::from_millis(100));
    }
    tracing::warn!("fidbek: zrzut ekranu — brak pliku po 3 s");
    None
}

// ── server response ──

/// How often to look into `respondoj/` and how long to wait (the server writes the response only after
/// the model's work, and Syncthing adds delay).
const REPLY_EVERY: Duration = Duration::from_secs(1);
const REPLY_TIMEOUT: Duration = Duration::from_secs(90);
/// How long the final panel message (ticket / error) is visible.
const NOTE_FINAL: Duration = Duration::from_secs(6);
/// Margin for messages without their own end (recording, waiting): the panel will not stay on its own.
const NOTE_LIMIT: Duration = Duration::from_secs(150);
/// A short message without follow-ups (e.g. „brak tiketów do przejrzenia” — no tickets to review).
const NOTE_QUICK: Duration = Duration::from_secs(3);

/// Request state according to the response file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// `przyjeta` / `w_toku` (accepted / in progress) — the server is working.
    Pending,
    /// `gotowe` (done) — the description to show (ticket).
    Done(String),
    /// `blad` (error) — the reason from the server.
    Failed(String),
    /// `gotowe` for a request with `tryb=propozycje` — tickets to approve (nothing created yet).
    Proposals(Vec<Proposal>),
}

/// Ticket proposal from the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub title: String,
    pub description: String,
    /// `blad` | `pomysl` | `uwaga` (`bug` | `idea` | `remark`).
    pub kind: String,
}

fn clip(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

/// `wynik.propozycje` from the server response (empty or without a title = none).
fn proposals_from(v: &Value) -> Vec<Proposal> {
    let Some(list) = v.get("wynik").and_then(|w| w.get("propozycje")).and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .take(MAX_PROPOSALS)
        .filter_map(|p| {
            let get = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("");
            let title = clip(get("tytul"), 120);
            if title.is_empty() {
                return None;
            }
            let kind = match get("rodzaj") {
                k @ ("blad" | "pomysl" | "uwaga") => k.to_owned(),
                _ => "uwaga".to_owned(),
            };
            Some(Proposal { title, description: clip(get("opis"), 1500), kind })
        })
        .collect()
}

/// Server response to request `id`: `<root>/.spektilo/respondoj/<id>.json` or (the request went over HTTPS) its mirror.
pub fn reply_path(root: &Path, id: &str) -> PathBuf {
    let synced = root.join(".spektilo").join("respondoj").join(format!("{id}.json"));
    // a response to a request sent over HTTPS lies in a mirror outside Syncthing (`fidbek_http::pick_reply_path`)
    crate::fidbek_http::pick_reply_path(id, synced)
}

/// Reads the response file. Error = unreadable file or unknown state (a reason without the file content).
pub fn parse_reply(text: &str) -> Result<Reply, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("odpowiedź nie jest JSON-em ({:?})", e.classify()))?;
    let field = |name: &str| v.get(name).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    match v.get("stan").and_then(Value::as_str) {
        Some("przyjeta") | Some("w_toku") => Ok(Reply::Pending),
        Some("gotowe") => {
            let proposals = proposals_from(&v);
            if !proposals.is_empty() {
                return Ok(Reply::Proposals(proposals));
            }
            let by_result = || {
                let w = v.get("wynik")?;
                let tiket = w.get("tiket").and_then(Value::as_str)?;
                Some(match w.get("tytul").and_then(Value::as_str) {
                    Some(t) => format!("{tiket} — {t}"),
                    None => tiket.to_owned(),
                })
            };
            Ok(Reply::Done(field("opis").map(str::to_owned).or_else(by_result).unwrap_or_else(|| "Tiket gotowy".into())))
        }
        Some("blad") => Ok(Reply::Failed(field("opis").unwrap_or("serwer zgłosił błąd").to_owned())),
        Some(other) => Err(format!("nieznany stan odpowiedzi „{}”", other.chars().take(20).collect::<String>())),
        None => Err("odpowiedź bez pola stan".into()),
    }
}

/// Waits for the final response (`Done`/`Failed`), looking in every `every`, at most `timeout`.
/// `None` = timeout. An unreadable or incomplete file (Syncthing is still appending) is treated as missing.
pub fn await_reply(root: &Path, id: &str, every: Duration, timeout: Duration) -> Option<Reply> {
    let path = reply_path(root, id);
    let start = Instant::now();
    loop {
        if let Some(reply) = std::fs::read_to_string(&path).ok().and_then(|t| parse_reply(&t).ok()) {
            if reply != Reply::Pending {
                return Some(reply);
            }
        }
        if start.elapsed() >= timeout {
            return None;
        }
        std::thread::sleep(every);
    }
}

/// Sending overlay panel messages (quietly, when there is no panel).
#[derive(Debug, Clone, Default)]
struct Notes(Option<std_mpsc::Sender<Note>>);

impl Notes {
    fn show(&self, kind: NoteKind, text: impl Into<String>, ttl: Option<Duration>) {
        if let Some(tx) = &self.0 {
            let _ = tx.send(Note::Show { kind, text: text.into(), ttl });
        }
    }

    fn hide(&self) {
        if let Some(tx) = &self.0 {
            let _ = tx.send(Note::Hide);
        }
    }

    fn review(&self, view: ReviewView) {
        if let Some(tx) = &self.0 {
            let _ = tx.send(Note::Review(view));
        }
    }
}

/// Panel message after the server's response to a note: one short (`NOTE_FINAL`) about success or error. Shared by
/// a voice note and a note sent from the feedback window.
fn show_reply(notes: &Notes, id: &str, reply: Option<Reply>, tikety_hint: &Option<String>) {
    match reply {
        Some(Reply::Proposals(list)) => {
            tracing::info!(id = %id, n = list.len(), "fidbek: propozycje gotowe");
            let how = match tikety_hint {
                Some(l) => format!("przytrzymaj {l}, żeby przejrzeć w Tikety"),
                None => "przytrzymaj skrót, żeby przejrzeć".to_owned(),
            };
            notes.show(NoteKind::Ok, format!("Propozycje tiketów gotowe: {} — {how}", list.len()), Some(NOTE_FINAL));
        }
        Some(Reply::Done(opis)) => {
            tracing::info!(id = %id, "fidbek: tiket gotowy");
            let text = match tikety_hint {
                Some(l) => format!("{opis} — przytrzymaj {l}, żeby obejrzeć w Tikety"),
                None => opis,
            };
            notes.show(NoteKind::Ok, text, Some(NOTE_FINAL));
        }
        Some(Reply::Failed(why)) => {
            tracing::warn!(id = %id, "fidbek: serwer odrzucił: {why}");
            notes.show(NoteKind::Error, format!("Serwer: {why}"), Some(NOTE_FINAL));
        }
        _ => {
            tracing::warn!(id = %id, "fidbek: brak odpowiedzi serwera w {REPLY_TIMEOUT:?}");
            notes.show(NoteKind::Error, "Brak odpowiedzi serwera — tiket może jeszcze powstać", Some(NOTE_FINAL));
        }
    }
}

// The `<SENT_MARKER_PREFIX><id>` marker (an empty 0600 file) is left in the state directory by the feedback window after sending a note
// (`fidbek_okno::mark_sent`); the window closes at once, and the daemon picks up the marker and shows the result.
use crate::fidbek_okno::SENT_MARKER_PREFIX;
/// A marker older than this is cleaned up without a message (the window died after writing, the daemon was down for ages).
const SENT_MARKER_TTL: Duration = Duration::from_secs(600);

/// Collects sent markers from `dir`: removes them all (also expired and with an invalid id) and returns the ids of the fresh ones,
/// sorted. Only regular files; the id is `[A-Za-z0-9-]{1,64}` (it goes into the response path).
pub fn take_sent_markers(dir: &Path, now: SystemTime) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|n| n.strip_prefix(SENT_MARKER_PREFIX)) else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let fresh = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .map_or(true, |age| age <= SENT_MARKER_TTL);
        let valid = !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        let _ = std::fs::remove_file(&path);
        if valid && fresh {
            ids.push(id.to_owned());
        }
    }
    ids.sort();
    ids
}

// ── proposal review in the overlay ──

/// After this many seconds without a button the review closes itself (the note stays in the queue, nothing is rejected).
const REVIEW_IDLE: Duration = Duration::from_secs(300);
/// At most we wait for the server's proposals after opening the review.
const REVIEW_LOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// State of the proposal list of one note. Pure logic (no I/O), so that it can be tested.
#[derive(Debug)]
struct Review {
    id: String,
    items: Vec<Proposal>,
    selected: Vec<bool>,
    cursor: usize,
    /// Message under the list (empty = button hint); before the proposals arrive „Czekam…” (Waiting…).
    status: String,
}

#[derive(Debug, PartialEq, Eq)]
enum ReviewAct {
    None,
    /// The view changed — send it to the overlay.
    Redraw,
    /// Approve the proposals with these numbers (from 0).
    Approve(Vec<usize>),
    Dismiss,
}

impl Review {
    fn new(id: String) -> Self {
        Self { id, items: Vec::new(), selected: Vec::new(), cursor: 0, status: "Czekam na propozycje…".into() }
    }

    /// Proposals arrived: all selected, cursor on the first.
    fn load(&mut self, items: Vec<Proposal>) {
        self.selected = vec![true; items.len()];
        self.items = items;
        self.cursor = 0;
        self.status.clear();
    }

    fn key(&mut self, k: ReviewKey) -> ReviewAct {
        if k == ReviewKey::Dismiss {
            return ReviewAct::Dismiss;
        }
        if self.items.is_empty() {
            return ReviewAct::None;
        }
        self.status.clear();
        match k {
            ReviewKey::Next => {
                self.cursor = (self.cursor + 1) % self.items.len();
                ReviewAct::Redraw
            }
            ReviewKey::Toggle => {
                self.selected[self.cursor] = !self.selected[self.cursor];
                ReviewAct::Redraw
            }
            ReviewKey::Approve => {
                let chosen: Vec<usize> = (0..self.items.len()).filter(|&i| self.selected[i]).collect();
                if chosen.is_empty() {
                    self.status = "Zaznacz co najmniej jeden tiket (L5) albo odrzuć (przytrzymaj L5)".into();
                    ReviewAct::Redraw
                } else {
                    ReviewAct::Approve(chosen)
                }
            }
            ReviewKey::Dismiss => ReviewAct::Dismiss,
        }
    }

    fn view(&self) -> ReviewView {
        ReviewView {
            items: self
                .items
                .iter()
                .zip(&self.selected)
                .map(|(p, &selected)| ReviewItem {
                    title: p.title.clone(),
                    description: p.description.clone(),
                    kind: p.kind.clone(),
                    selected,
                })
                .collect(),
            cursor: self.cursor,
            status: self.status.clone(),
        }
    }
}

/// Messages from the review's background tasks to the `run` loop.
#[derive(Debug)]
enum ReviewMsg {
    /// Proposals of note `id` are ready.
    Loaded { id: String, items: Vec<Proposal> },
    /// The review has nothing to show (an old server created the ticket right away, an error, no response).
    Finished { id: String, text: String, error: bool },
}

fn close_review(review: &mut Option<Review>, active: &AtomicBool, notes: &Notes) {
    *review = None;
    active.store(false, Ordering::Relaxed);
    notes.hide();
}

// ── signals ──

/// The „ready”/„error” sound and a notification per `feedback`. The start and end of recording are signalled by
/// the daemon's regular notifier (the same events as dictation).
struct Feedback {
    mode: FeedbackMode,
    sounds: Vec<(Sound, PathBuf)>,
    player: Player,
}

impl Feedback {
    fn new(mode: FeedbackMode) -> Self {
        let sounds = crate::paths::state_dir()
            .map(|d| d.join("dzwieki"))
            .and_then(|d| ensure_sounds(&d).ok())
            .unwrap_or_default();
        Self {
            mode,
            sounds,
            player: Player::from_env(),
        }
    }

    fn ok(&self, msg: &str) {
        self.emit(Sound::Done, msg);
    }

    fn err(&self, msg: &str) {
        self.emit(Sound::Error, msg);
    }

    fn emit(&self, sound: Sound, msg: &str) {
        if matches!(self.mode, FeedbackMode::Beep | FeedbackMode::Both) {
            if let Some((_, file)) = self.sounds.iter().find(|(s, _)| *s == sound) {
                if let Err(e) = self.player.play(file) {
                    tracing::warn!("fidbek: dźwięk: {e}");
                }
            }
        }
        if matches!(self.mode, FeedbackMode::Notify | FeedbackMode::Both) {
            let _ = Command::new("notify-send")
                .args(["-a", "Diktilo", "-t", "4000", "Fidbek", msg])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

// ── task ──

/// How long „Otwieram tiketilo…” (Opening tiketilo…) is shown (it covers the „Gotowe” (Done) pill until the window appears).
const NOTE_TIKETILO_OPEN: Duration = Duration::from_secs(4);

/// The focused window is Diktilo itself (`diktilo-okno`, also the tiketilo window): the tiketilo shortcut does nothing there.
fn is_own_window_class(class: Option<&str>) -> bool {
    class.is_some_and(|c| c.eq_ignore_ascii_case(crate::overlay::model::OWN_WINDOW_CLASS))
}

/// Feedback task settings.
#[derive(Debug, Clone)]
pub struct Options {
    /// Root of the video library (`.spektilo/` is in it).
    pub root: PathBuf,
    pub map: Arc<FidbekMap>,
    pub feedback: FeedbackMode,
    /// Overlay panel message channel (`overlay::spawn_with_notes`); `None` = no panel.
    pub notes: Option<std_mpsc::Sender<Note>>,
    /// Feedback with a window (`fidbek_okno`): instead of recording on hold, a screenshot + opening the window.
    pub window: Option<WindowMode>,
    /// Toggle mode (`fidbek_przelacznik`): tap = start/end of recording, holding [`HOLD_REVIEW`] = review of
    /// proposals in the window (`window`); the form with the text field stays muted.
    pub toggle: bool,
    /// Command that opens the Tikety app (`fidbek_tikety_cmd`): in toggle mode holding the shortcut starts
    /// it instead of the overlay review, and the messages after a note suggest this hold.
    pub tikety: Option<Vec<String>>,
    /// Screenshot with voice feedback (`fidbek_zrzut`); `false` = the note goes without a screenshot.
    pub screenshot: bool,
    /// Tiketilo mode (`tiketilo_okno`, TASK-13): the shortcut records a note without a screenshot and a request to the server, and after the result writes
    /// a handover (class and title of the focused window + text) and opens the tiketilo window ([`crate::tiketilo`]). Requires toggle
    /// mode (set together in [`Options::from_config`]).
    pub tiketilo: Option<crate::tiketilo::Mode>,
}

impl Options {
    /// Whether a note should come back as proposals to review (rather than as a single ticket right away): only in toggle mode
    /// and only when there is something to review them with (the window or the Tikety app). `fidbek_przelacznik` alone = a tap
    /// starts and ends the recording, and the note goes like the old voice feedback: one ticket, no review.
    pub fn proposes(&self) -> bool {
        self.toggle && (self.window.is_some() || self.tikety.is_some())
    }
}

/// Feedback-with-a-window settings (see [`crate::fidbek_okno`]).
#[derive(Debug, Clone)]
pub struct WindowMode {
    /// State directory: the pending-feedback file and the screenshot (`paths::state_dir`).
    pub dir: PathBuf,
    /// Command that opens the window (argv).
    pub argv: Vec<String>,
}

impl Options {
    pub fn from_config(cfg: &Config) -> Self {
        let map = pad::PadOptions::from_config(cfg)
            .buttons_path()
            .map(|p| FidbekMap::load(&p))
            .unwrap_or_default();
        Self {
            root: cfg.fidbek_root_path(),
            map: Arc::new(map),
            feedback: cfg.feedback,
            notes: None,
            // tiketilo uses the toggle events: tap = start/end of recording, hold = a window without dictation
            toggle: cfg.fidbek_przelacznik || cfg.tiketilo_okno,
            screenshot: cfg.fidbek_zrzut,
            tiketilo: cfg
                .tiketilo_okno
                .then(|| {
                    crate::paths::state_dir().map(|dir| crate::tiketilo::Mode {
                        dir,
                        argv: crate::tiketilo::window_argv(
                            cfg.tiketilo_okno_cmd.as_deref(),
                            cfg.fidbek_okno_cmd.as_deref(),
                        ),
                    })
                })
                .flatten(),
            tikety: cfg
                .fidbek_tikety_cmd
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(|c| c.split_whitespace().map(str::to_owned).collect()),
            window: cfg
                .fidbek_okno
                .then(|| {
                    crate::paths::state_dir().map(|dir| WindowMode {
                        dir,
                        argv: crate::fidbek_okno::window_argv(cfg.fidbek_okno_cmd.as_deref()),
                    })
                })
                .flatten(),
        }
    }

    /// Attaches the overlay panel: the result is the options and a receiver for `overlay::spawn_with_notes`.
    pub fn with_panel(mut self) -> (Self, std_mpsc::Receiver<Note>) {
        let (tx, rx) = std_mpsc::channel();
        self.notes = Some(tx);
        (self, rx)
    }
}

/// Starts the gamepad observer and the feedback task. `events` is the same stream as for the bridge/overlay,
/// `control` — the daemon command channel (`App::with_control`). Requires a tokio runtime.
pub fn spawn(
    opts: Options,
    events: broadcast::Receiver<Event>,
    control: mpsc::UnboundedSender<ControlCommand>,
) -> JoinHandle<()> {
    let (pad_tx, pad_rx) = mpsc::unbounded_channel();
    let review_active = Arc::new(AtomicBool::new(false));
    match spawn_pad_watch(opts.map.clone(), pad_tx, opts.toggle, review_active.clone()) {
        Ok(()) => tracing::info!(root = %opts.root.display(), "fidbek: włączony"),
        Err(e) => tracing::warn!(%e, "fidbek: nie uruchomiono obserwatora pada"),
    }
    tokio::spawn(run(opts, pad_rx, events, control, review_active))
}

/// Shortcut in window mode: screenshot, the pending-feedback file, opening the window. When feedback is already
/// waiting (the window is open or just opening), it only retries opening — a new screenshot would show
/// the feedback window itself.
fn open_window(win: &WindowMode, map: &FidbekMap, info: &WindowInfo) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    if crate::fidbek_okno::read_pending(&win.dir, now).is_some() {
        tracing::info!("fidbek: okno już czeka — otwieram ponownie");
    } else {
        let id = new_id(SystemTime::now());
        let shot = crate::paths::ensure_private_dir(&win.dir)
            .ok()
            .and_then(|()| take_screenshot(&win.dir, &id));
        let ctx = make_ctx(map, info, id, now, shot);
        tracing::info!(app = %ctx.app, zrzut = ctx.shot.is_some(), "fidbek: okno");
        if let Err(e) = crate::fidbek_okno::write_pending(&win.dir, &ctx) {
            tracing::warn!(%e, "fidbek: nie zapisano pliku oczekującego");
            ctx.discard();
            return;
        }
    }
    if let Err(e) = crate::fidbek_okno::launch(&win.argv) {
        tracing::warn!(%e, argv = ?win.argv.first(), "fidbek: nie otwarto okna");
    }
}

/// Proposal review (toggle mode): the newest unresolved note from the queue goes to the pending file
/// (`tryb = "przeglad"`) and a window opens. When there is nothing to review, a short message instead of a window.
fn open_review(win: &WindowMode, root: &Path, notes: &Notes) {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let Some(entry) = crate::fidbek_okno::review_pick(&win.dir, root, now) else {
        tracing::info!("fidbek: brak uwag do przeglądu");
        notes.show(NoteKind::Ok, "Brak tiketów do przejrzenia", Some(NOTE_QUICK));
        return;
    };
    tracing::info!(id = %entry.id, app = %entry.app, "fidbek: przegląd propozycji");
    if let Err(e) = crate::fidbek_okno::write_review_pending(&win.dir, &entry, now) {
        tracing::warn!(%e, "fidbek: nie zapisano pliku przeglądu");
        return;
    }
    if let Err(e) = crate::fidbek_okno::launch(&win.argv) {
        tracing::warn!(%e, argv = ?win.argv.first(), "fidbek: nie otwarto okna przeglądu");
    }
}

async fn run(
    opts: Options,
    mut pad_events: mpsc::UnboundedReceiver<PadEvent>,
    mut events: broadcast::Receiver<Event>,
    control: mpsc::UnboundedSender<ControlCommand>,
    review_active: Arc<AtomicBool>,
) {
    let shots_dir = crate::paths::state_dir();
    let feedback = Arc::new(Feedback::new(opts.feedback));
    let notes = Notes(opts.notes.clone());
    let mut flow = Flow::new();
    let mut ctx: Option<Ctx> = None;
    // moment of sending Stop (end of note recording) — for the request timestamps (TASK-86.6)
    let mut stop_at: Option<SystemTime> = None;
    let toggle = opts.toggle;
    let propose = opts.proposes();
    // Tiketilo mode: the focused window at the moment the recording starts (class and title — never to the log), the last live text
    let tiketilo = opts.tiketilo.clone();
    let mut tk_info: Option<WindowInfo> = None;
    let mut last_live = String::new();
    // hint in messages after a note: „przytrzymaj L4+R4, żeby obejrzeć w Tikety” (hold L4+R4 to view in Tikety) (only when there is a Tikety command)
    let tikety_hint: Option<String> =
        (toggle && opts.tikety.is_some()).then(|| opts.map.default.deck_label()).filter(|l| !l.is_empty());
    // toggle mode: this press already ended the recording (on Down), so its "tap" or hold do nothing more
    let mut swallow = false;
    // proposal review in the overlay (toggle mode): list state, messages from background tasks, closing after inactivity
    let mut review: Option<Review> = None;
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel::<ReviewMsg>();
    let mut review_until = tokio::time::Instant::now();
    // markers „the feedback window sent a note” (SENT_MARKER_PREFIX): the window closes at once, the daemon shows the result
    let mut marker_tick = tokio::time::interval(Duration::from_secs(1));
    marker_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = marker_tick.tick(), if shots_dir.is_some() => {
                if let Some(dir) = shots_dir.clone() {
                    for id in take_sent_markers(&dir, SystemTime::now()) {
                        tracing::info!(id = %id, "fidbek: okno wysłało uwagę — czekam na tiket w tle");
                        let (root, notes, hint) = (opts.root.clone(), notes.clone(), tikety_hint.clone());
                        tokio::task::spawn_blocking(move || {
                            let reply = await_reply(&root, &id, REPLY_EVERY, REPLY_TIMEOUT);
                            show_reply(&notes, &id, reply, &hint);
                        });
                    }
                }
            }
            _ = tokio::time::sleep_until(review_until), if review.is_some() => {
                tracing::info!("fidbek: przegląd zamknięty po bezczynności");
                close_review(&mut review, &review_active, &notes);
            }
            msg = rev_rx.recv() => {
                match (msg, review.as_mut()) {
                    (Some(ReviewMsg::Loaded { id, items }), Some(r)) if r.id == id => {
                        r.load(items);
                        notes.review(r.view());
                    }
                    (Some(ReviewMsg::Finished { id, text, error }), Some(r)) if r.id == id => {
                        close_review(&mut review, &review_active, &notes);
                        notes.show(if error { NoteKind::Error } else { NoteKind::Ok }, text, Some(NOTE_FINAL));
                    }
                    _ => {} // a late response of a closed review
                }
            }
            pad_ev = pad_events.recv() => {
                match pad_ev {
                    None => break,
                    Some(PadEvent::Released) => {
                        swallow = false;
                        // the release ends the recording that this hold started
                        if flow.release() == HitAction::Stop {
                            tracing::info!("fidbek: puszczono — koniec nagrania");
                            stop_at = Some(SystemTime::now());
                            let _ = control.send(ControlCommand::Stop);
                        }
                    }
                    Some(PadEvent::Down) => {
                        swallow = false;
                        if flow.is_recording() {
                            // another press during recording ends it at once, without waiting for the release
                            swallow = true;
                            tracing::info!("fidbek: kombinacja w trakcie nagrania — koniec");
                            let _ = flow.decide_toggle(Instant::now());
                            let waiting = if tiketilo.is_some() { "Rozpoznaję uwagę…" } else { "" };
                            notes.show(NoteKind::Waiting, waiting, Some(NOTE_LIMIT));
                            stop_at = Some(SystemTime::now());
                            let _ = control.send(ControlCommand::Stop);
                        }
                    }
                    Some(PadEvent::Progress) => {
                        // hold progress bar (towards opening the review); not for a press that ends a recording
                        // (in Tiketilo mode a hold does not open the review, so there is no bar)
                        if !swallow && tiketilo.is_none() {
                            notes.show(NoteKind::Hold, "", Some(HOLD_REVIEW - PROGRESS_AFTER));
                        }
                    }
                    Some(PadEvent::Key(k)) => {
                        let Some(r) = review.as_mut() else { continue };
                        review_until = tokio::time::Instant::now() + REVIEW_IDLE;
                        match r.key(k) {
                            ReviewAct::None => {}
                            ReviewAct::Redraw => notes.review(r.view()),
                            ReviewAct::Approve(chosen) => {
                                let id = r.id.clone();
                                tracing::info!(id = %id, n = chosen.len(), "fidbek: przegląd — zatwierdzenie");
                                close_review(&mut review, &review_active, &notes);
                                notes.show(NoteKind::Waiting, "Zakładam tikety…", Some(NOTE_LIMIT));
                                let (root, notes) = (opts.root.clone(), notes.clone());
                                tokio::task::spawn_blocking(move || {
                                    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                                    match send_approval(&root, &id, &chosen, t) {
                                        Ok(aid) => match await_reply(&root, &aid, REPLY_EVERY, REPLY_TIMEOUT) {
                                            Some(Reply::Done(opis)) => notes.show(NoteKind::Ok, opis, Some(NOTE_FINAL)),
                                            Some(Reply::Failed(why)) => notes.show(NoteKind::Error, format!("Serwer: {why}"), Some(NOTE_FINAL)),
                                            _ => notes.show(
                                                NoteKind::Error,
                                                "Brak odpowiedzi serwera — tikety mogą jeszcze powstać",
                                                Some(NOTE_FINAL),
                                            ),
                                        },
                                        Err(e) => notes.show(NoteKind::Error, format!("Nie zatwierdzono: {e}"), Some(NOTE_FINAL)),
                                    }
                                });
                            }
                            ReviewAct::Dismiss => {
                                let id = r.id.clone();
                                tracing::info!(id = %id, "fidbek: przegląd — odrzucenie");
                                close_review(&mut review, &review_active, &notes);
                                if let Some(dir) = shots_dir.clone() {
                                    tokio::task::spawn_blocking(move || {
                                        if let Err(e) = crate::fidbek_okno::review_dismiss(&dir, &id) {
                                            tracing::warn!(%e, "fidbek: nie zapisano odrzucenia");
                                        }
                                    });
                                }
                                notes.show(NoteKind::Ok, "Odrzucono", Some(NOTE_QUICK));
                            }
                        }
                    }
                    Some(PadEvent::Held) if tiketilo.is_some() => {
                        // hold = the tiketilo window without dictation (class and title from the focused window); when this hold
                        // ended a recording or recording/recognition is in progress, it does nothing
                        if std::mem::take(&mut swallow) || !flow.is_idle() {
                            continue;
                        }
                        notes.hide();
                        let Some(tk) = tiketilo.clone() else { continue };
                        let info = tokio::task::spawn_blocking(|| window_info(&SystemRunner)).await.unwrap_or_default();
                        if is_own_window_class(info.class.as_deref()) {
                            continue;
                        }
                        let notes = notes.clone();
                        tokio::task::spawn_blocking(move || {
                            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                            match crate::tiketilo::open(&tk, info.class.as_deref().unwrap_or(""), &info.title, "", now) {
                                Ok(()) => notes.show(NoteKind::Ok, "Otwieram tiketilo…", Some(NOTE_TIKETILO_OPEN)),
                                Err(e) => {
                                    tracing::warn!(%e, "tiketilo: nie otwarto okna");
                                    notes.show(NoteKind::Error, "Nie udało się otworzyć tiketilo", Some(NOTE_FINAL));
                                }
                            }
                        });
                    }
                    Some(PadEvent::Held) if toggle && opts.tikety.is_some() => {
                        // hold = switch to the Tikety app (a separate Steam shortcut), without the overlay review
                        if std::mem::take(&mut swallow) {
                            continue;
                        }
                        notes.hide();
                        let argv = opts.tikety.clone().unwrap_or_default();
                        tracing::info!(cmd = %argv.join(" "), "fidbek: przytrzymanie — otwieram aplikację Tikety");
                        let notes = notes.clone();
                        tokio::task::spawn_blocking(move || {
                            if let Err(e) = crate::fidbek_okno::launch(&argv) {
                                tracing::warn!(%e, "fidbek: nie uruchomiono aplikacji Tikety");
                                notes.show(NoteKind::Error, "Nie udało się otworzyć Tikety", Some(NOTE_FINAL));
                            }
                        });
                    }
                    Some(PadEvent::Held) if toggle && opts.notes.is_some() => {
                        if std::mem::take(&mut swallow) {
                            continue;
                        }
                        notes.hide();
                        let Some(dir) = shots_dir.clone() else {
                            notes.show(NoteKind::Error, "Brak katalogu stanu", Some(NOTE_FINAL));
                            continue;
                        };
                        let root = opts.root.clone();
                        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                        let picked = tokio::task::spawn_blocking(move || crate::fidbek_okno::review_pick(&dir, &root, now))
                            .await
                            .ok()
                            .flatten();
                        let Some(entry) = picked else {
                            tracing::info!("fidbek: brak uwag do przeglądu");
                            notes.show(NoteKind::Ok, "Brak tiketów do przejrzenia", Some(NOTE_QUICK));
                            continue;
                        };
                        tracing::info!(id = %entry.id, app = %entry.app, "fidbek: przegląd propozycji w nakładce");
                        let r = Review::new(entry.id.clone());
                        notes.review(r.view());
                        review = Some(r);
                        review_active.store(true, Ordering::Relaxed);
                        review_until = tokio::time::Instant::now() + REVIEW_IDLE;
                        let (root, tx, id) = (opts.root.clone(), rev_tx.clone(), entry.id);
                        tokio::task::spawn_blocking(move || {
                            let msg = match await_reply(&root, &id, Duration::from_millis(300), REVIEW_LOAD_TIMEOUT) {
                                Some(Reply::Proposals(items)) => ReviewMsg::Loaded { id, items },
                                Some(Reply::Done(text)) => ReviewMsg::Finished { id, text, error: false },
                                Some(Reply::Failed(why)) => ReviewMsg::Finished { id, text: format!("Serwer: {why}"), error: true },
                                Some(Reply::Pending) | None => ReviewMsg::Finished { id, text: "Brak odpowiedzi serwera".into(), error: true },
                            };
                            let _ = tx.send(msg);
                        });
                    }
                    Some(PadEvent::Held) if toggle => {
                        if std::mem::take(&mut swallow) {
                            continue;
                        }
                        notes.hide();
                        match opts.window.clone() {
                            Some(win) => {
                                let (root, notes) = (opts.root.clone(), notes.clone());
                                tokio::task::spawn_blocking(move || open_review(&win, &root, &notes))
                                    .await
                                    .ok();
                            }
                            None => notes.show(NoteKind::Error, "Przegląd wymaga fidbek_okno = true", Some(NOTE_FINAL)),
                        }
                    }
                    Some(ev @ (PadEvent::Tap | PadEvent::Held)) => {
                        let tap = ev == PadEvent::Tap;
                        if tap {
                            if std::mem::take(&mut swallow) {
                                continue;
                            }
                            notes.hide(); // progress bar, if it managed to show
                        }
                        if flow.debounced(Instant::now()) {
                            continue;
                        }
                        let info = tokio::task::spawn_blocking(|| window_info(&SystemRunner))
                            .await
                            .unwrap_or_default();
                        let tk = tiketilo.is_some();
                        // Tiketilo mode: in the tiketilo window (diktilo-okno) the window itself dictates, the shortcut does nothing here
                        if tk && is_own_window_class(info.class.as_deref()) {
                            tracing::info!("tiketilo: skrót w oknie diktilo — pomijam");
                            continue;
                        }
                        // mpv (Ludilo, Kinetoskopo) has its own feedback module: it gets only the shortcut
                        // (on the Lua side still a toggle: it does not know the release); in Tiketilo mode mpv is a regular application
                        if let Some(key) = opts.map.key_for(info.class.as_deref()).filter(|_| !tk) {
                            if opts.map.slug_from_title(&info.title).is_none() {
                                let (key, display) = (key.to_owned(), info.display.clone());
                                let sent = tokio::task::spawn_blocking(move || {
                                    send_key(&SystemRunner, display.as_deref(), &key)
                                })
                                .await
                                .unwrap_or(false);
                                tracing::info!(sent, "fidbek: skrót wysłany do okna aplikacji");
                                continue;
                            }
                        }
                        // feedback with a window: screenshot BEFORE the window, the pending file and opening the window;
                        // no recording on hold (the user types or dictates the note in the window)
                        if !tap && !tk {
                            if let Some(win) = opts.window.clone() {
                                let (map, info) = (opts.map.clone(), info.clone());
                                tokio::task::spawn_blocking(move || open_window(&win, &map, &info))
                                    .await
                                    .ok();
                                continue;
                            }
                        }
                        let action = if tap { flow.decide_toggle(Instant::now()) } else { flow.decide(Instant::now()) };
                        match action {
                            HitAction::Ignore => {}
                            HitAction::Stop => {
                                tracing::info!("fidbek: koniec nagrania");
                                stop_at = Some(SystemTime::now());
                                let _ = control.send(ControlCommand::Stop);
                            }
                            HitAction::Start => {
                                if let Some(old) = ctx.take() {
                                    old.discard();
                                }
                                stop_at = None;
                                if tk {
                                    // Tiketilo: no screenshot and no request to the server; the „Uwaga do tiketu” (Ticket note) pill with live text
                                    tracing::info!("tiketilo: start nagrania uwagi");
                                    tk_info = Some(info);
                                    last_live.clear();
                                    notes.show(NoteKind::Ticket, "", Some(NOTE_LIMIT));
                                    if control.send(ControlCommand::StartFile).is_err() {
                                        break;
                                    }
                                    continue;
                                }
                                let id = new_id(SystemTime::now());
                                let (dir, id_shot) = (shots_dir.clone(), id.clone());
                                // screenshot BEFORE the panel and the recording start (gamescope takes it without the panel); optional (`fidbek_zrzut`)
                                let shot = if opts.screenshot {
                                    tokio::task::spawn_blocking(move || {
                                        let dir = dir?;
                                        crate::paths::ensure_private_dir(&dir).ok()?;
                                        take_screenshot(&dir, &id_shot)
                                    })
                                    .await
                                    .unwrap_or(None)
                                } else {
                                    None
                                };
                                let t = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_secs();
                                tracing::info!(app = %opts.map.slug_for(info.class.as_deref(), &info.title), zrzut = shot.is_some(), "fidbek: start nagrania");
                                ctx = Some(make_ctx(&opts.map, &info, id, t, shot));
                                if tap {
                                    // toggle mode: just the bar (time and level), without text; ended by the next press of the shortcut
                                    notes.show(NoteKind::Recording, "", Some(NOTE_LIMIT));
                                } else {
                                    notes.show(NoteKind::Recording, "Mów uwagę — puść przyciski, żeby wysłać", Some(NOTE_LIMIT));
                                }
                                if control.send(ControlCommand::StartFile).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            ev = events.recv() => {
                let ev = match ev {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                // Tiketilo: live text lands in the „Uwaga do tiketu” pill (dictation visible only there, not on the application)
                if tiketilo.is_some() && flow.is_recording() {
                    if let Event::LiveText { text } = &ev {
                        if *text != last_live {
                            last_live.clone_from(text);
                            notes.show(NoteKind::Ticket, text.clone(), Some(NOTE_LIMIT));
                        }
                    }
                }
                match flow.event(&ev) {
                    Outcome::Stop => {
                        // buttons released before the recording started
                        tracing::info!("fidbek: puszczono w trakcie startu — koniec nagrania");
                        stop_at = Some(SystemTime::now());
                        let _ = control.send(ControlCommand::Stop);
                    }
                    Outcome::Deliver(text) if tiketilo.is_some() => {
                        // Tiketilo: a handover (class, title, text) to a file and the window; nothing goes to the yt-smart server
                        stop_at = None;
                        let info = tk_info.take().unwrap_or_default();
                        if text.trim().is_empty() {
                            tracing::warn!("tiketilo: nic nie rozpoznano");
                            notes.show(NoteKind::Error, "Nie rozpoznano uwagi", Some(NOTE_FINAL));
                        } else if let Some(tk) = tiketilo.clone() {
                            tracing::info!(znaki = text.chars().count(), "tiketilo: uwaga gotowa — otwieram okno");
                            let notes = notes.clone();
                            tokio::task::spawn_blocking(move || {
                                let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
                                match crate::tiketilo::open(&tk, info.class.as_deref().unwrap_or(""), &info.title, &text, now) {
                                    Ok(()) => notes.show(NoteKind::Ok, "Otwieram tiketilo…", Some(NOTE_TIKETILO_OPEN)),
                                    Err(e) => {
                                        tracing::warn!(%e, "tiketilo: nie otwarto okna");
                                        notes.show(NoteKind::Error, "Nie udało się otworzyć tiketilo", Some(NOTE_FINAL));
                                    }
                                }
                            });
                        }
                    }
                    Outcome::Deliver(text) => {
                        // timestamps of the steps (TASK-86.6): end of recording and finished transcription; the write will append them in send
                        let mut czasy = json!({ "tekst": epoch_secs_f64(SystemTime::now()) });
                        if let Some(t) = stop_at.take() {
                            czasy["nagranie_koniec"] = json!(epoch_secs_f64(t));
                        }
                        if let Some(c) = ctx.take() {
                            let (root, feedback, notes) = (opts.root.clone(), feedback.clone(), notes.clone());
                            let tikety_hint = tikety_hint.clone();
                            let review_dir = if propose { shots_dir.clone() } else { None };
                            // without await: writing, the signal and waiting for the ticket do not hold up the event stream
                            tokio::task::spawn_blocking(move || {
                                // toggle mode: the server answers with proposals, the ticket is created only after acceptance in the review
                                let sent = send_request_timed(&root, &c, &text, propose, Some(czasy));
                                let sent_at = Instant::now();
                                let (app, t) = (c.app.clone(), c.t);
                                c.discard();
                                match sent {
                                    Ok(id) => {
                                        tracing::info!(id = %id, "fidbek: wysłany");
                                        feedback.ok("Fidbek wysłany");
                                        if let Some(dir) = review_dir {
                                            let entry = crate::fidbek_okno::ReviewEntry { id: id.clone(), t, app };
                                            if let Err(e) = crate::fidbek_okno::review_push(&dir, entry, t) {
                                                tracing::warn!(%e, "fidbek: nie zapisano kolejki przeglądu");
                                            }
                                        }
                                        // nothing hangs on the screen while waiting for the ticket (it takes 5–30 s, and the user does something else):
                                        // the „Mów uwagę” (Speak the note) panel disappears, and after the server's response one short message appears
                                        notes.hide();
                                        let reply = await_reply(&root, &id, REPLY_EVERY, REPLY_TIMEOUT);
                                        // TASK-86.6: how long the Deck waited from writing the request to reading the response (Syncthing ×2 + cron + server)
                                        tracing::info!(id = %id, czekanie_s = sent_at.elapsed().as_secs_f32(), odpowiedz = reply.is_some(), "fidbek: koniec czekania na serwer");
                                        show_reply(&notes, &id, reply, &tikety_hint);
                                    }
                                    Err(e) => {
                                        tracing::warn!("fidbek: nie wysłany: {e}");
                                        feedback.err(&format!("Fidbek nie wysłany: {e}"));
                                        notes.show(NoteKind::Error, format!("Nie wysłano: {e}"), Some(NOTE_FINAL));
                                    }
                                }
                            });
                        }
                    }
                    Outcome::Failed(reason) => {
                        if let Some(c) = ctx.take() {
                            c.discard();
                        }
                        tk_info = None;
                        tracing::warn!("fidbek: nie wysłany: {reason}");
                        notes.show(NoteKind::Error, format!("Nie wysłano: {reason}"), Some(NOTE_FINAL));
                        let feedback = feedback.clone();
                        tokio::task::spawn_blocking(move || {
                            feedback.err(&format!("Fidbek nie wysłany: {reason}"));
                        });
                    }
                    Outcome::None => {
                        // cancelled or rejected start: the screenshot has no reason to lie around, the panel disappears
                        if flow.is_idle() {
                            if let Some(c) = ctx.take() {
                                c.discard();
                                notes.hide();
                            }
                            if tk_info.take().is_some() {
                                notes.hide(); // Tiketilo: cancelled note recording
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(c) = ctx.take() {
        c.discard();
        notes.hide();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistorySource;

    const L5: u16 = 0x2c2;
    const R5: u16 = 0x2c3;
    /// L4, R4 of the Deck — the default feedback shortcut on the Deck (PC-006, TASK-88).
    const L4: u16 = 0x2c0;
    const R4: u16 = 0x2c1;
    /// L2, R2, View, Menu — the default feedback shortcut of regular gamepads (`BTN_TL2`, `BTN_TR2`, `BTN_SELECT`, `BTN_START`).
    const L2: u16 = 312;
    const R2: u16 = 313;
    const VIEW: u16 = 314;
    const MENU: u16 = 315;

    fn set(codes: &[u16]) -> BTreeSet<u16> {
        codes.iter().copied().collect()
    }

    fn press(code: u16, pressed: bool, down: &[u16], device: &str) -> PadPress {
        PadPress {
            device: PathBuf::from(device),
            code,
            pressed,
            down: set(down),
            at: Instant::now(),
            kind: if device.contains("hidraw") { PadKind::Deck } else { PadKind::Pad },
            lost: false,
        }
    }

    fn result(text: &str) -> Event {
        Event::Result {
            job: 1,
            raw_text: text.into(),
            text: text.into(),
            source: HistorySource::Batch,
            duration_secs: 1.0,
            language: None,
            time: "2026-11-08T10:00:00Z".into(),
        }
    }

    fn state(state: RecordingState) -> Event {
        Event::State { state }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "diktilo-fidbek-{name}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().subsec_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    // ── map ──

    #[test]
    fn defaults_match_python() {
        let m = FidbekMap::default();
        assert_eq!(m.default.deck, set(&[L4, R4]), "Deck: L4 + R4 (PC-006)");
        assert_eq!(m.default.deck, codes(&["DECK_L4", "DECK_R4"]));
        assert_eq!(m.default.deck_label(), "L4+R4");
        assert_eq!(m.default.pad, set(&[L2, R2, VIEW, MENU]), "zwykłe pady bez łopatek: L2+R2+View+Menu");
        assert_eq!(m.key_for(Some("mpv")), Some("ctrl+alt+f"));
        assert_eq!(m.key_for(Some("MPV")), Some("ctrl+alt+f"));
        assert_eq!(m.key_for(Some("konsole")), None);
        assert_eq!(m.key_for(None), None);
        assert_eq!(m.default_slug, "steamdeck");
    }

    #[test]
    fn slug_prefers_title_then_class_then_default() {
        let m = FidbekMap::default();
        assert_eq!(m.slug_for(Some("mpv"), "Spektilo — biblioteka"), "spektilo");
        assert_eq!(m.slug_for(Some("mpv"), "KINETOSKOPO"), "kinetoskopo");
        assert_eq!(m.slug_for(Some("konsole"), "bash"), "steamdeck");
        assert_eq!(m.slug_for(Some("Qml Runtime"), "audilo"), "audilo");
        assert_eq!(m.slug_for(Some("firefox"), "coś"), "steamdeck");
        assert_eq!(m.slug_for(None, ""), "steamdeck");
    }

    #[test]
    fn json_overrides_like_python() {
        let m = FidbekMap::from_json(
            r#"{"domyslnie": ["BTN_SELECT"],
                "fidbek": {
                  "domyslnie": {"deck": ["DECK_L4", "DECK_R4"]},
                  "aplikacje": {"Konsole": ["BTN_TL2", "BTN_TR2"]},
                  "klawisz": {"mpv": "", "Vivaldi-Stable": "ctrl+alt+f", "zly": "a b;c"},
                  "tytul": {"Audilo": "audilo"},
                  "slug": {"Firefox": "przegladarka"},
                  "domyslny_slug": "inny"}}"#,
        )
        .unwrap();
        // `domyslnie` at file level (dictation) does not touch feedback
        assert_eq!(m.default.deck, codes(&["DECK_L4", "DECK_R4"]));
        assert!(m.default.pad.is_empty(), "podany tylko deck: pad pusty, jak w Pythonie");
        assert_eq!(m.combo_for(Some("KONSOLE"), PadKind::Pad), &codes(&["BTN_TL2", "BTN_TR2"]));
        assert_eq!(m.combo_for(Some("konsole"), PadKind::Deck), &codes(&["BTN_TL2", "BTN_TR2"]));
        assert_eq!(m.key_for(Some("mpv")), None, "pusty skrót usuwa wpis");
        assert_eq!(m.key_for(Some("vivaldi-stable")), Some("ctrl+alt+f"));
        assert_eq!(m.key_for(Some("zly")), None, "niedozwolone znaki odrzucone");
        assert_eq!(m.slug_for(None, "Okno Audilo"), "audilo");
        assert_eq!(m.slug_for(Some("firefox"), ""), "przegladarka");
        assert_eq!(m.slug_for(Some("xterm"), ""), "inny");
    }

    #[test]
    fn plain_list_applies_to_both_kinds_and_missing_section_keeps_defaults() {
        let m = FidbekMap::from_json(r#"{"fidbek": {"domyslnie": ["BTN_THUMBL", "BTN_THUMBR"]}}"#).unwrap();
        assert_eq!(m.default.deck, m.default.pad);
        let d = FidbekMap::from_json(r#"{"domyslnie": ["BTN_SELECT", "BTN_START"], "aplikacje": {}}"#).unwrap();
        assert_eq!(d, FidbekMap::default());
    }

    #[test]
    fn broken_json_is_an_error_without_leaking_content() {
        let e = FidbekMap::from_json(r#"{"fidbek": {"domyslnie": "TAJNE"}}"#).unwrap_err();
        assert!(e.contains("zły format"), "{e}");
        assert!(!e.contains("TAJNE"), "{e}");
        assert!(FidbekMap::from_json("{").is_err());
    }

    #[test]
    fn load_missing_file_gives_defaults() {
        let dir = scratch("load");
        assert_eq!(FidbekMap::load(&dir.join("nie-ma.json")), FidbekMap::default());
        let f = dir.join("przyciski.json");
        std::fs::write(&f, r#"{"fidbek": {"domyslny_slug": "x"}}"#).unwrap();
        assert_eq!(FidbekMap::load(&f).default_slug, "x");
        std::fs::write(&f, "to nie json").unwrap();
        assert_eq!(FidbekMap::load(&f), FidbekMap::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn key_combo_allowlist() {
        for ok in ["ctrl+alt+f", "Return", "KP_Enter", "super+F9"] {
            assert!(is_safe_key_combo(ok), "{ok}");
        }
        for bad in ["", "-h", "--version", "a b", "a;b", "a$(x)", "ctrl+alt+f\n", &"a".repeat(65)] {
            assert!(!is_safe_key_combo(bad), "{bad:?}");
        }
    }

    // ── hold ──

    /// TASK-100: a pad that disappears while its shortcut is held ends the note; released early it is not a tap.
    #[test]
    fn disconnected_pad_ends_the_hold_but_does_not_tap() {
        let lost = |code, device: &str| PadPress { lost: true, ..press(code, false, &[], device) };
        let t0 = Instant::now();
        let mut m = Matcher::new(Arc::new(FidbekMap::default()), HOLD);
        m.set_kind("/dev/hidraw2".into(), PadKind::Deck);
        let focus = || Some("konsole".to_string());
        m.on_change(&press(R4, true, &[L4, R4], "/dev/hidraw2"), t0, focus);
        assert_eq!(m.poll(t0 + HOLD), Poll::Fire);
        assert!(!m.on_change(&press(R4, false, &[], "/dev/input/event9"), t0 + HOLD, focus), "inny pad");
        assert!(m.on_change(&lost(L4, "/dev/hidraw2"), t0 + HOLD, focus));
        assert!(!m.on_change(&lost(R4, "/dev/hidraw2"), t0 + HOLD, focus), "koniec tylko raz");
        // lost before the hold time
        let t1 = t0 + HOLD * 3;
        m.on_change(&press(R4, true, &[L4, R4], "/dev/hidraw2"), t1, focus);
        assert!(!m.on_change(&lost(L4, "/dev/hidraw2"), t1, focus));
        assert!(!m.take_tap() && !m.take_down());
        assert_eq!(m.poll(t1 + HOLD), Poll::Idle);
    }

    #[test]
    fn hold_fires_once_after_deadline() {
        let t0 = Instant::now();
        let mut m = HoldMachine::new(HOLD);
        assert_eq!(m.poll(t0), Poll::Idle);
        m.press(set(&[L5, R5]), t0);
        assert_eq!(m.poll(t0 + Duration::from_millis(100)), Poll::Wait(Duration::from_millis(400)));
        assert_eq!(m.poll(t0 + HOLD), Poll::Fire);
        assert_eq!(m.poll(t0 + HOLD + Duration::from_secs(1)), Poll::Idle, "strzela raz");
    }

    #[test]
    fn release_before_deadline_disarms() {
        let t0 = Instant::now();
        let mut m = HoldMachine::new(HOLD);
        m.press(set(&[L5, R5]), t0);
        m.release(0x130); // another button does not disarm
        assert!(matches!(m.poll(t0), Poll::Wait(_)));
        m.release(R5);
        assert_eq!(m.poll(t0 + Duration::from_secs(2)), Poll::Idle);
    }

    #[test]
    fn second_press_does_not_extend_deadline() {
        let t0 = Instant::now();
        let mut m = HoldMachine::new(HOLD);
        m.press(set(&[L5, R5]), t0);
        m.press(set(&[L5, R5]), t0 + Duration::from_millis(300));
        assert_eq!(m.poll(t0 + HOLD), Poll::Fire);
    }

    #[test]
    fn matcher_arms_only_when_whole_combo_is_down_for_the_device_kind() {
        let t0 = Instant::now();
        let mut m = Matcher::new(Arc::new(FidbekMap::default()), HOLD);
        m.set_kind("/dev/hidraw3".into(), PadKind::Deck);
        m.set_kind("/dev/input/event9".into(), PadKind::Pad);
        for dev in ["/dev/hidraw3", "/dev/input/event9"] {
            // View+Menu alone is dictation, not feedback
            m.on_change(&press(VIEW, true, &[VIEW], dev), t0, || Some("konsole".into()));
            m.on_change(&press(MENU, true, &[VIEW, MENU], dev), t0, || Some("konsole".into()));
            assert_eq!(m.poll(t0), Poll::Idle, "{dev}: View+Menu nie uzbraja fidbeku");
            m.on_change(&press(MENU, false, &[VIEW], dev), t0, || None);
            m.on_change(&press(VIEW, false, &[], dev), t0, || None);
        }
        // Deck: L4 alone (application switching in saltilo) does nothing, L4+R4 arms
        let deck = "/dev/hidraw3";
        m.on_change(&press(L4, true, &[L4], deck), t0, || Some("konsole".into()));
        assert_eq!(m.poll(t0 + HOLD), Poll::Idle, "Deck: samo L4 to nie fidbek");
        m.on_change(&press(L4, false, &[], deck), t0, || None);
        m.on_change(&press(R4, true, &[R4], deck), t0, || None);
        assert_eq!(m.poll(t0 + HOLD), Poll::Idle, "Deck: samo R4 to nie fidbek");
        m.on_change(&press(L4, true, &[R4, L4], deck), t0, || None);
        assert!(matches!(m.poll(t0), Poll::Wait(_)), "Deck: L4+R4 uzbraja");
        m.on_change(&press(R4, false, &[L4], deck), t0, || None);
        assert_eq!(m.poll(t0), Poll::Idle, "puszczenie którejś łopatki rozbraja");
        m.on_change(&press(L4, false, &[], deck), t0, || None);
        // Deck: the old shortcuts (L2+R2+View+Menu, L5+R5) no more
        m.on_change(&press(MENU, true, &[R2, L2, VIEW, MENU], deck), t0, || None);
        assert_eq!(m.poll(t0), Poll::Idle, "Deck: L2+R2+View+Menu nie jest już skrótem");
        m.on_change(&press(MENU, false, &[], deck), t0, || None);
        m.on_change(&press(R5, true, &[L5, R5], deck), t0, || None);
        assert_eq!(m.poll(t0), Poll::Idle, "Deck: L5+R5 nie jest skrótem");
        m.on_change(&press(R5, false, &[], deck), t0, || None);
        // regular gamepad: R2, L2, View, Menu — armed only with all four
        let dev = "/dev/input/event9";
        m.on_change(&press(R2, true, &[R2], dev), t0, || Some("konsole".into()));
        m.on_change(&press(L2, true, &[R2, L2], dev), t0, || None);
        m.on_change(&press(VIEW, true, &[R2, L2, VIEW], dev), t0, || None);
        assert_eq!(m.poll(t0), Poll::Idle, "pad: L2+R2+View to za mało");
        m.on_change(&press(MENU, true, &[R2, L2, VIEW, MENU], dev), t0, || None);
        assert!(matches!(m.poll(t0), Poll::Wait(_)), "pad: L2+R2+View+Menu uzbraja");
        m.on_change(&press(MENU, false, &[R2, L2, VIEW], dev), t0, || None);
        assert_eq!(m.poll(t0), Poll::Idle);
    }

    #[test]
    fn extra_shortcut_l3_plus_r3_works_next_to_the_main_one() {
        const R1: u16 = 318; // R3
        const L3: u16 = 317;
        let t0 = Instant::now();
        let mut m = Matcher::new(Arc::new(FidbekMap::default()), HOLD);
        m.set_kind("/dev/hidraw3".into(), PadKind::Deck);
        m.set_kind("/dev/input/event9".into(), PadKind::Pad);
        for dev in ["/dev/hidraw3", "/dev/input/event9"] {
            m.on_change(&press(R1, true, &[R1], dev), t0, || Some("mpv".into()));
            assert_eq!(m.poll(t0), Poll::Idle, "{dev}: samo R3 to nie fidbek");
            m.on_change(&press(L3, true, &[R1, L3], dev), t0, || Some("mpv".into()));
            assert!(matches!(m.poll(t0), Poll::Wait(_)), "{dev}: L3+R3 uzbraja");
            assert_eq!(m.poll(t0 + HOLD), Poll::Fire, "{dev}: po przytrzymaniu strzela");
            m.on_change(&press(L3, false, &[R1], dev), t0 + HOLD, || None);
            m.on_change(&press(R1, false, &[], dev), t0 + HOLD, || None);
        }
        // główny skrót Decka działa dalej obok dodatkowego
        m.on_change(&press(R4, true, &[L4, R4], "/dev/hidraw3"), t0, || Some("mpv".into()));
        assert!(matches!(m.poll(t0), Poll::Wait(_)), "Deck: L4+R4 nadal uzbraja");
    }

    #[test]
    fn extra_shortcut_follows_the_main_one_and_the_config_can_replace_or_drop_it() {
        // fidbek wyłączony w aplikacji (pusta główna) wyłącza też dodatkowy
        let map = FidbekMap::from_json(r#"{"fidbek": {"aplikacje": {"konsole": []}}}"#).unwrap();
        assert!(map.combos_for(Some("konsole"), PadKind::Deck).is_empty());
        assert_eq!(map.combos_for(Some("vivaldi-stable"), PadKind::Deck).len(), 2);
        // pusta lista `dodatkowe` zostawia sam główny
        let map = FidbekMap::from_json(r#"{"fidbek": {"dodatkowe": []}}"#).unwrap();
        assert_eq!(map.combos_for(None, PadKind::Pad).len(), 1);
        // własny dodatkowy zastępuje wbudowany
        let map = FidbekMap::from_json(r#"{"fidbek": {"dodatkowe": [["BTN_TL", "BTN_THUMBR"]]}}"#).unwrap();
        let combos = map.combos_for(None, PadKind::Deck);
        assert_eq!(combos.len(), 2);
        assert_eq!(combos[1], &codes(&["BTN_TL", "BTN_THUMBR"]));
        assert!(map.candidates().contains(&318));
    }

    #[test]
    fn matcher_asks_for_focus_only_for_candidate_buttons() {
        let t0 = Instant::now();
        let mut m = Matcher::new(Arc::new(FidbekMap::default()), HOLD);
        let mut asked = 0;
        m.on_change(&press(0x130, true, &[0x130], "/dev/x"), t0, || {
            asked += 1;
            None
        });
        assert_eq!(asked, 0, "A nie jest w żadnej kombinacji fidbeku");
        m.on_change(&press(R2, true, &[R2], "/dev/x"), t0, || {
            asked += 1;
            None
        });
        assert_eq!(asked, 1);
    }

    #[test]
    fn empty_combo_for_app_disables_fidbek_there() {
        let map = FidbekMap::from_json(r#"{"fidbek": {"aplikacje": {"konsole": []}}}"#).unwrap();
        let t0 = Instant::now();
        let mut m = Matcher::new(Arc::new(map), HOLD);
        m.set_kind("/d".into(), PadKind::Deck);
        m.on_change(&press(R4, true, &[L4, R4], "/d"), t0, || Some("konsole".into()));
        assert_eq!(m.poll(t0), Poll::Idle);
        m.on_change(&press(R4, true, &[L4, R4], "/d"), t0, || Some("vivaldi-stable".into()));
        assert!(matches!(m.poll(t0), Poll::Wait(_)));
    }

    // ── cycle ──

    #[test]
    fn flow_start_stop_deliver() {
        let t0 = Instant::now();
        let mut f = Flow::new();
        assert_eq!(f.decide(t0), HitAction::Start);
        assert_eq!(f.decide(t0), HitAction::Ignore, "start już poszedł");
        assert_eq!(f.event(&state(RecordingState::Recording)), Outcome::None);
        assert_eq!(f.decide(t0), HitAction::Stop);
        assert_eq!(f.event(&state(RecordingState::Processing)), Outcome::None);
        assert_eq!(f.decide(t0), HitAction::Ignore, "przetwarzanie trwa");
        assert_eq!(f.event(&result("brakuje przycisku")), Outcome::Deliver("brakuje przycisku".into()));
        assert!(f.is_idle());
        assert_eq!(f.event(&state(RecordingState::Done)), Outcome::None, "Done po Result nic nie robi");
        assert_eq!(f.decide(t0), HitAction::Start);
    }

    #[test]
    fn flow_ignores_foreign_recordings_and_results() {
        let t0 = Instant::now();
        let mut f = Flow::new();
        f.event(&state(RecordingState::Recording)); // regular dictation
        assert_eq!(f.decide(t0), HitAction::Ignore);
        assert_eq!(f.event(&result("cudze dyktowanie")), Outcome::None);
        f.event(&state(RecordingState::Processing));
        f.event(&state(RecordingState::Done));
        assert_eq!(f.decide(t0), HitAction::Start);
    }

    #[test]
    fn flow_nothing_recognized_and_errors_fail() {
        let t0 = Instant::now();
        let mut f = Flow::new();
        f.decide(t0);
        f.event(&state(RecordingState::Recording));
        f.event(&state(RecordingState::Processing));
        assert!(matches!(f.event(&state(RecordingState::Done)), Outcome::Failed(_)));
        assert!(f.is_idle());
        f.decide(t0);
        let out = f.event(&Event::Error { message: "mikrofon padł".into() });
        assert_eq!(out, Outcome::Failed("mikrofon padł".into()));
        assert_eq!(f.event(&Event::Error { message: "drugi".into() }), Outcome::None, "bez fidbeku błąd nie jest nasz");
    }

    #[test]
    fn flow_cancel_and_rejected_start_recover() {
        let t0 = Instant::now();
        let mut f = Flow::new();
        f.decide(t0);
        f.event(&state(RecordingState::Recording));
        assert_eq!(f.event(&state(RecordingState::Idle)), Outcome::None);
        assert!(f.is_idle());
        // start rejected (full queue): Recording never came
        assert_eq!(f.decide(t0), HitAction::Start);
        assert_eq!(f.decide(t0 + Duration::from_secs(1)), HitAction::Ignore);
        assert_eq!(f.decide(t0 + STARTING_TIMEOUT + Duration::from_millis(1)), HitAction::Start);
    }

    #[test]
    fn debounce_drops_close_hits() {
        let t0 = Instant::now();
        let mut f = Flow::new();
        assert!(!f.debounced(t0));
        assert!(f.debounced(t0 + Duration::from_millis(300)));
        assert!(!f.debounced(t0 + Duration::from_millis(401)));
    }

    // ── request ──

    fn info(class: &str, title: &str) -> WindowInfo {
        WindowInfo {
            display: Some(":1".into()),
            class: (!class.is_empty()).then(|| class.to_owned()),
            title: title.to_owned(),
        }
    }

    #[test]
    fn ctx_describes_the_window() {
        let m = FidbekMap::default();
        let c = make_ctx(&m, &info("konsole", "bash — Konsole"), "1-deck-0000ab".into(), 7, None);
        assert_eq!(c.app, "steamdeck");
        assert_eq!(c.ekran, json!({"widok": "bash — Konsole", "okno": "konsole", "tytul_okna": "bash — Konsole"}));
        // a title equal to the class is not repeated
        let c = make_ctx(&m, &info("audilo", "Audilo"), "x".into(), 7, None);
        assert_eq!(c.ekran, json!({"widok": "Audilo", "okno": "audilo"}));
        assert_eq!(c.app, "audilo");
        // without title and class
        let c = make_ctx(&m, &info("", ""), "x".into(), 7, None);
        assert_eq!(c.ekran, json!({"widok": "?", "okno": "?"}));
        assert_eq!(c.app, "steamdeck");
        let c = make_ctx(&m, &info("mpv", "Spektilo"), "x".into(), 7, None);
        assert_eq!(c.app, "spektilo");
    }

    #[test]
    fn request_has_python_shape() {
        let m = FidbekMap::default();
        let c = make_ctx(&m, &info("konsole", ""), "1-deck-0000ab".into(), 42, None);
        let r = build_request(&c, "  Przycisk nie reaguje.  ", Some("1-deck-0000ab-zrzut.png")).unwrap();
        assert_eq!(
            r,
            json!({"typ": "fidbek", "od": "deck", "t": 42, "app": "steamdeck",
                   "tekst": "Przycisk nie reaguje.", "ekran": {"widok": "konsole", "okno": "konsole"},
                   "zrzut": "1-deck-0000ab-zrzut.png"})
        );
        assert!(build_request(&c, "xyz", None).unwrap().get("zrzut").is_none());
    }

    #[test]
    fn request_rejects_short_and_truncates_long_text() {
        let c = make_ctx(&FidbekMap::default(), &info("konsole", ""), "i".into(), 1, None);
        assert!(build_request(&c, "  ab ", None).is_err());
        assert!(build_request(&c, "", None).is_err());
        assert!(build_request(&c, "abc", None).is_ok());
        let long = "ł".repeat(MAX_TEXT_CHARS + 50);
        let r = build_request(&c, &long, None).unwrap();
        assert_eq!(r["tekst"].as_str().unwrap().chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn id_format_matches_python() {
        let id = new_id(UNIX_EPOCH + Duration::from_secs(1_800_000_000));
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts[0], "1800000000");
        assert_eq!(parts[1], "deck");
        assert_eq!(parts[2].len(), 6);
        assert!(parts[2].bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn send_request_writes_json_and_screenshot_atomically() {
        let root = scratch("send");
        std::fs::create_dir_all(root.join(".spektilo")).unwrap();
        let shot = root.join("zrzut.png");
        std::fs::write(&shot, b"PNG").unwrap();
        let c = make_ctx(&FidbekMap::default(), &info("konsole", ""), "9-deck-00ff00".into(), 9, Some(shot));
        assert_eq!(send_request(&root, &c, "Uwaga do aplikacji.").unwrap(), "9-deck-00ff00");
        let req: Value =
            serde_json::from_slice(&std::fs::read(root.join(".spektilo/petoj/9-deck-00ff00.json")).unwrap()).unwrap();
        assert_eq!(req["zrzut"], "9-deck-00ff00-zrzut.png");
        assert_eq!(req["typ"], "fidbek");
        assert_eq!(std::fs::read(root.join(".spektilo/fidbek/9-deck-00ff00-zrzut.png")).unwrap(), b"PNG");
        // no unfinished files
        for dir in ["petoj", "fidbek"] {
            for e in std::fs::read_dir(root.join(".spektilo").join(dir)).unwrap() {
                assert!(!e.unwrap().file_name().to_string_lossy().ends_with(".part"));
            }
        }
        c.discard();
        assert!(!root.join("zrzut.png").exists(), "lokalny zrzut zdjęty z katalogu");
        assert!(root.join("zrzuty/9-deck-00ff00.png").is_file(), "zrzut w archiwum podglądu (TASK-86)");
        // step timestamps (TASK-86.6): the request carries the Deck's timings and the write time
        let c2 = make_ctx(&FidbekMap::default(), &info("konsole", ""), "9-deck-00ff01".into(), 9, None);
        send_request_timed(&root, &c2, "Uwaga do aplikacji.", true, Some(json!({"tekst": 12.5, "nagranie_koniec": 10.25}))).unwrap();
        let req: Value =
            serde_json::from_slice(&std::fs::read(root.join(".spektilo/petoj/9-deck-00ff01.json")).unwrap()).unwrap();
        assert_eq!(req["czasy"]["tekst"], 12.5);
        assert_eq!(req["czasy"]["nagranie_koniec"], 10.25);
        assert!(req["czasy"]["zapis"].as_f64().unwrap() > 1.7e9);
        assert_eq!(req["tryb"], MODE_PROPOSALS);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn request_carries_proposal_mode_only_when_asked() {
        let c = make_ctx(&FidbekMap::default(), &info("konsole", ""), "1-deck-000001".into(), 1, None);
        assert!(build_request_mode(&c, "Uwaga do aplikacji.", None, false).unwrap().get("tryb").is_none());
        assert_eq!(build_request_mode(&c, "Uwaga do aplikacji.", None, true).unwrap()["tryb"], "propozycje");
        assert!(build_request(&c, "Uwaga do aplikacji.", None).unwrap().get("tryb").is_none());
    }

    #[test]
    fn reply_with_proposals_is_recognised_and_sanitised() {
        let r = parse_reply(
            r#"{"stan":"gotowe","opis":"Propozycje tiketów do zatwierdzenia: 3","wynik":{"propozycje":[
                {"tytul":" Przycisk za mały ","opis":"Trudno trafić.","rodzaj":"blad"},
                {"tytul":"","opis":"bez tytułu","rodzaj":"blad"},
                {"tytul":"Filtr po kanale","opis":"x","rodzaj":"dziwny"}]}}"#,
        )
        .unwrap();
        assert_eq!(
            r,
            Reply::Proposals(vec![
                Proposal { title: "Przycisk za mały".into(), description: "Trudno trafić.".into(), kind: "blad".into() },
                Proposal { title: "Filtr po kanale".into(), description: "x".into(), kind: "uwaga".into() },
            ])
        );
        // an empty list or no proposals = a regular ticket
        assert!(matches!(parse_reply(r#"{"stan":"gotowe","opis":"TASK-1 — x","wynik":{"propozycje":[]}}"#).unwrap(), Reply::Done(_)));
        assert!(matches!(parse_reply(r#"{"stan":"przyjeta","wynik":{"propozycje":[{"tytul":"x"}]}}"#).unwrap(), Reply::Pending));
    }

    #[test]
    fn approval_validates_choice_and_writes_request_under_its_own_id() {
        assert_eq!(approval_id("9-deck-00ff00"), "9-deck-00ff00-zatw");
        let b = build_approval("9-deck-00ff00", &[2, 0], 1790000000).unwrap();
        assert_eq!(b["typ"], "fidbek_zatwierdz");
        assert_eq!(b["id"], "9-deck-00ff00");
        assert_eq!(b["wybrane"], json!([0, 2]));
        assert!(build_approval("9-deck-00ff00", &[], 1).is_err());
        assert!(build_approval("9-deck-00ff00", &[1, 1], 1).is_err());
        assert!(build_approval("9-deck-00ff00", &[MAX_PROPOSALS], 1).is_err());
        assert!(build_approval("../x", &[0], 1).is_err());
        assert!(build_approval("", &[0], 1).is_err());

        let root = scratch("approval");
        assert!(send_approval(&root, "9-deck-00ff00", &[0], 1).is_err(), "bez .spektilo nic się nie zapisze");
        std::fs::create_dir_all(root.join(".spektilo")).unwrap();
        let req = send_approval(&root, "9-deck-00ff00", &[1, 0], 5).unwrap();
        assert_eq!(req, "9-deck-00ff00-zatw");
        let body: Value = serde_json::from_slice(&std::fs::read(root.join(".spektilo/petoj/9-deck-00ff00-zatw.json")).unwrap()).unwrap();
        assert_eq!(body["wybrane"], json!([0, 1]));
        assert!(!root.join(".spektilo/petoj/9-deck-00ff00-zatw.json.part").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn send_request_without_screenshot_and_failures() {
        let root = scratch("send2");
        let c = make_ctx(&FidbekMap::default(), &info("konsole", ""), "1-deck-000001".into(), 1, None);
        // no .spektilo folder
        let e = send_request(&root, &c, "Uwaga do aplikacji.").unwrap_err();
        assert!(e.contains("brak folderu biblioteki"), "{e}");
        std::fs::create_dir_all(root.join(".spektilo")).unwrap();
        // note too short: nothing written
        assert!(send_request(&root, &c, "ee").is_err());
        assert!(!root.join(".spektilo/petoj").exists());
        // without a screenshot: just the request, without the `zrzut` field
        send_request(&root, &c, "Uwaga do aplikacji.").unwrap();
        let req: Value =
            serde_json::from_slice(&std::fs::read(root.join(".spektilo/petoj/1-deck-000001.json")).unwrap()).unwrap();
        assert!(req.get("zrzut").is_none());
        assert!(!root.join(".spektilo/fidbek").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    // ── window and shortcut ──

    struct FakeRunner {
        calls: std::cell::RefCell<Vec<(String, Vec<String>, Option<String>)>>,
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[&str], display: Option<&str>) -> Option<String> {
            self.calls.borrow_mut().push((
                program.to_owned(),
                args.iter().map(|a| (*a).to_owned()).collect(),
                display.map(str::to_owned),
            ));
            match (program, args.first().copied(), args.get(1).copied()) {
                ("xprop", _, _) => Some("GAMESCOPE_FOCUSED_APP(CARDINAL) = 1234\n".into()),
                ("xdotool", Some("getwindowfocus"), Some("getwindowclassname")) => Some("Konsole\n".into()),
                ("xdotool", Some("getwindowfocus"), Some("getwindowname")) => Some("bash — Konsole\n".into()),
                ("xdotool", Some("key"), _) => Some(String::new()),
                _ => None,
            }
        }
    }

    #[test]
    fn window_info_reads_class_and_title_from_the_app_display() {
        let r = FakeRunner { calls: Default::default() };
        let w = window_info(&r);
        assert_eq!(w.display.as_deref(), Some(":1"));
        assert_eq!(w.class.as_deref(), Some("konsole"));
        assert_eq!(w.title, "bash — Konsole");
    }

    #[test]
    fn combo_label_names_the_deck_chord_and_options_parse_the_tikety_command() {
        let c = Combos { deck: codes(&["DECK_L4", "DECK_R4"]), pad: codes(&["BTN_C", "BTN_Z"]) };
        assert_eq!(c.deck_label(), "L4+R4");
        let pad_only = Combos { deck: codes(&["BTN_C", "BTN_Z"]), pad: BTreeSet::new() };
        assert_eq!(pad_only.deck_label(), "C+Z");
        assert_eq!(Combos::default().deck_label(), "");
        let mut cfg = Config::default();
        assert_eq!(Options::from_config(&cfg).tikety, None, "domyślnie przytrzymanie nie otwiera Tikety");
        cfg.fidbek_tikety_cmd = Some("  steam steam://rungameid/1  ".into());
        assert_eq!(
            Options::from_config(&cfg).tikety,
            Some(vec!["steam".to_owned(), "steam://rungameid/1".to_owned()])
        );
        cfg.fidbek_tikety_cmd = Some("   ".into());
        assert_eq!(Options::from_config(&cfg).tikety, None, "puste polecenie = wyłączone");
    }

    #[test]
    fn send_key_puts_the_combo_after_double_dash() {
        let r = FakeRunner { calls: Default::default() };
        assert!(send_key(&r, Some(":1"), "ctrl+alt+f"));
        let calls = r.calls.borrow();
        assert_eq!(calls[0].0, "xdotool");
        assert_eq!(calls[0].1, ["key", "--", "ctrl+alt+f"]);
        assert_eq!(calls[0].2.as_deref(), Some(":1"));
    }

    // ── hold: start on hold, stop on release ──

    #[test]
    fn releasing_a_fired_combo_is_reported_once_and_early_release_is_not() {
        let t0 = Instant::now();
        let mut m = HoldMachine::new(HOLD);
        m.press(set(&[L5, R5]), t0);
        assert!(!m.release(R5), "puszczenie przed czasem tylko rozbraja");
        assert_eq!(m.poll(t0 + HOLD), Poll::Idle);

        m.press(set(&[L5, R5]), t0);
        assert_eq!(m.poll(t0 + HOLD), Poll::Fire);
        assert!(!m.release(0x130), "obcy przycisk nie kończy przytrzymania");
        m.press(set(&[L5, R5]), t0 + HOLD);
        assert_eq!(m.poll(t0 + HOLD * 3), Poll::Idle, "trzymana kombinacja nie strzela drugi raz");
        assert!(m.release(L5), "puszczenie któregokolwiek przycisku kończy");
        assert!(!m.release(R5), "raz");
    }

    #[test]
    fn matcher_reports_release_of_the_held_combo() {
        let t0 = Instant::now();
        let mut m = Matcher::new(Arc::new(FidbekMap::default()), HOLD);
        m.set_kind(PathBuf::from("/dev/input/event9"), PadKind::Pad);
        assert!(!m.on_change(&press(R2, true, &[R2], "/dev/input/event9"), t0, || Some("konsole".into())));
        assert!(!m.on_change(&press(L2, true, &[R2, L2], "/dev/input/event9"), t0, || Some("konsole".into())));
        assert!(!m.on_change(&press(VIEW, true, &[R2, L2, VIEW], "/dev/input/event9"), t0, || Some("konsole".into())));
        assert!(!m.on_change(&press(MENU, true, &[R2, L2, VIEW, MENU], "/dev/input/event9"), t0, || Some("konsole".into())));
        assert_eq!(m.poll(t0 + HOLD), Poll::Fire);
        assert!(m.on_change(&press(MENU, false, &[R2, L2, VIEW], "/dev/input/event9"), t0 + HOLD, || None));
    }

    #[test]
    fn hold_starts_and_release_stops_the_recording() {
        let t0 = Instant::now();
        let mut f = Flow::new();
        assert_eq!(f.release(), HitAction::Ignore, "puszczenie bez naszego startu nic nie robi");
        assert_eq!(f.decide(t0), HitAction::Start);
        assert_eq!(f.event(&state(RecordingState::Recording)), Outcome::None);
        assert_eq!(f.release(), HitAction::Stop);
        assert_eq!(f.release(), HitAction::Ignore, "stop tylko raz");
        assert_eq!(f.event(&state(RecordingState::Processing)), Outcome::None);
        assert_eq!(f.event(&result("uwaga")), Outcome::Deliver("uwaga".into()));
    }

    #[test]
    fn release_during_startup_stops_as_soon_as_recording_begins() {
        let t0 = Instant::now();
        let mut f = Flow::new();
        assert_eq!(f.decide(t0), HitAction::Start);
        assert_eq!(f.release(), HitAction::Ignore, "nagranie jeszcze nie ruszyło");
        assert_eq!(f.event(&state(RecordingState::Recording)), Outcome::Stop);
        assert_eq!(f.event(&state(RecordingState::Processing)), Outcome::None);
    }

    #[test]
    fn release_does_not_stop_a_dictation_we_did_not_start() {
        let t0 = Instant::now();
        let mut f = Flow::new();
        assert_eq!(f.event(&state(RecordingState::Recording)), Outcome::None, "cudze dyktowanie");
        assert_eq!(f.release(), HitAction::Ignore);
        assert_eq!(f.decide(t0), HitAction::Ignore);
    }

    #[test]
    fn cancelled_or_rejected_start_forgets_the_pending_release() {
        let t0 = Instant::now();
        let mut f = Flow::new();
        assert_eq!(f.decide(t0), HitAction::Start);
        assert_eq!(f.release(), HitAction::Ignore);
        assert_eq!(f.event(&state(RecordingState::Idle)), Outcome::None, "start odrzucony");
        assert_eq!(f.decide(t0), HitAction::Start);
        assert_eq!(
            f.event(&state(RecordingState::Recording)),
            Outcome::None,
            "stare puszczenie nie zatrzymuje nowego nagrania"
        );
    }

    // ── server response ──

    #[test]
    fn reply_states_map_to_pending_done_failed() {
        let parse = |s: &str| parse_reply(s).unwrap();
        assert_eq!(parse(r#"{"stan":"przyjeta"}"#), Reply::Pending);
        assert_eq!(parse(r#"{"stan":"w_toku"}"#), Reply::Pending);
        assert_eq!(
            parse(r#"{"stan":"gotowe","opis":"Fidbek zapisany: TASK-7 — Przycisk","wynik":{"tiket":"TASK-7"}}"#),
            Reply::Done("Fidbek zapisany: TASK-7 — Przycisk".into())
        );
        assert_eq!(
            parse(r#"{"stan":"gotowe","wynik":{"tiket":"TASK-7","tytul":"Przycisk"}}"#),
            Reply::Done("TASK-7 — Przycisk".into()),
            "bez opisu składamy z wyniku"
        );
        assert_eq!(parse(r#"{"stan":"gotowe"}"#), Reply::Done("Tiket gotowy".into()));
        assert_eq!(
            parse(r#"{"stan":"blad","opis":"Model nie odpowiedział: HTTP 400","kod":"llm"}"#),
            Reply::Failed("Model nie odpowiedział: HTTP 400".into())
        );
        assert_eq!(parse(r#"{"stan":"blad"}"#), Reply::Failed("serwer zgłosił błąd".into()));
    }

    #[test]
    fn broken_or_unknown_reply_is_an_error_without_leaking_content() {
        let e = parse_reply("{to nie json z sekretem").unwrap_err();
        assert!(!e.contains("sekretem"), "{e}");
        assert!(parse_reply(r#"{"stan":"dziwny"}"#).is_err());
        assert!(parse_reply(r#"{"id":"1"}"#).is_err());
    }

    #[test]
    fn sent_markers_are_collected_once_and_stale_or_bad_ones_are_dropped() {
        let dir = scratch("markery");
        let mk = |name: &str| std::fs::write(dir.join(format!("{SENT_MARKER_PREFIX}{name}")), b"").unwrap();
        mk("1795641587-deck-c430f8");
        mk("1795641588-deck-aaaaaa");
        mk("zły id.json"); // an id outside the allowed characters: removed, not returned
        std::fs::write(dir.join("fidbek-okno.json"), b"{}").unwrap(); // someone else's file stays
        std::fs::create_dir(dir.join(format!("{SENT_MARKER_PREFIX}katalog"))).unwrap(); // a directory is not a marker

        let ids = take_sent_markers(&dir, SystemTime::now());
        assert_eq!(ids, vec!["1795641587-deck-c430f8".to_owned(), "1795641588-deck-aaaaaa".to_owned()]);
        assert!(dir.join("fidbek-okno.json").exists(), "plik okna nietknięty");
        assert!(take_sent_markers(&dir, SystemTime::now()).is_empty(), "znacznik odbierany raz");

        mk("1795641589-deck-bbbbbb");
        let za_kwadrans = SystemTime::now() + Duration::from_secs(900);
        assert!(take_sent_markers(&dir, za_kwadrans).is_empty(), "przeterminowany znacznik sprzątany bez komunikatu");
        assert!(!dir.join(format!("{SENT_MARKER_PREFIX}1795641589-deck-bbbbbb")).exists());
        assert!(take_sent_markers(&dir.join("brak"), SystemTime::now()).is_empty(), "brak katalogu = nic");
    }

    #[test]
    fn show_reply_gives_one_short_message_per_outcome() {
        let (tx, rx) = std_mpsc::channel();
        let notes = Notes(Some(tx));
        let hint = None;
        show_reply(&notes, "1-deck-aaaaaa", Some(Reply::Done("Fidbek zapisany: TASK-5 — x".into())), &hint);
        show_reply(&notes, "1-deck-aaaaaa", Some(Reply::Failed("zły".into())), &hint);
        show_reply(&notes, "1-deck-aaaaaa", None, &hint);
        let got: Vec<_> = rx.try_iter().collect();
        assert_eq!(got.len(), 3);
        assert!(matches!(&got[0], Note::Show { kind: NoteKind::Ok, text, ttl: Some(t) } if text.contains("TASK-5") && *t == NOTE_FINAL));
        assert!(matches!(&got[1], Note::Show { kind: NoteKind::Error, text, .. } if text.starts_with("Serwer:")));
        assert!(matches!(&got[2], Note::Show { kind: NoteKind::Error, .. }));
        assert!(got.iter().all(|n| !matches!(n, Note::Show { kind: NoteKind::Waiting, .. })), "żadnego wiszącego „czekam”");
    }

    #[test]
    fn await_reply_waits_through_pending_and_gives_up_on_timeout() {
        let root = scratch("reply");
        let path = reply_path(&root, "9-deck-aaaaaa");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let tick = Duration::from_millis(10);

        assert_eq!(await_reply(&root, "9-deck-aaaaaa", tick, Duration::from_millis(40)), None, "brak pliku");
        std::fs::write(&path, r#"{"stan":"w_toku"}"#).unwrap();
        assert_eq!(await_reply(&root, "9-deck-aaaaaa", tick, Duration::from_millis(40)), None, "dalej w toku");

        let p2 = path.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            std::fs::write(&p2, r#"{"stan":"gotowe","opis":"Fidbek zapisany: TASK-3"}"#).unwrap();
        });
        let got = await_reply(&root, "9-deck-aaaaaa", tick, Duration::from_secs(5));
        writer.join().unwrap();
        assert_eq!(got, Some(Reply::Done("Fidbek zapisany: TASK-3".into())));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn half_written_reply_is_treated_as_not_there_yet() {
        let root = scratch("reply-half");
        let path = reply_path(&root, "1-deck-bbbbbb");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"stan":"got"#).unwrap();
        assert_eq!(await_reply(&root, "1-deck-bbbbbb", Duration::from_millis(10), Duration::from_millis(30)), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn notes_reach_the_panel_and_are_silent_without_one() {
        let (opts, rx) = Options {
            root: PathBuf::from("/x"),
            map: Arc::new(FidbekMap::default()),
            feedback: FeedbackMode::Beep,
            notes: None,
            window: None,
            toggle: false,
            tikety: None,
            screenshot: true,
            tiketilo: None,
        }
        .with_panel();
        let notes = Notes(opts.notes.clone());
        notes.show(NoteKind::Waiting, "Wysłano", Some(Duration::from_secs(1)));
        notes.hide();
        assert_eq!(
            rx.try_recv().unwrap(),
            Note::Show { kind: NoteKind::Waiting, text: "Wysłano".into(), ttl: Some(Duration::from_secs(1)) }
        );
        assert_eq!(rx.try_recv().unwrap(), Note::Hide);
        Notes(None).show(NoteKind::Ok, "nic", None); // without a panel it does not panic
    }

    fn prop(title: &str) -> Proposal {
        Proposal { title: title.into(), description: format!("opis {title}"), kind: "uwaga".into() }
    }

    #[test]
    fn review_keys_use_only_l5_and_r5() {
        assert_eq!(ReviewKey::from_press(BACK_R5, false), Some(ReviewKey::Next));
        assert_eq!(ReviewKey::from_press(BACK_L5, false), Some(ReviewKey::Toggle));
        assert_eq!(ReviewKey::from_press(BACK_R5, true), Some(ReviewKey::Approve));
        assert_eq!(ReviewKey::from_press(BACK_L5, true), Some(ReviewKey::Dismiss));
        // L4/R4 switch applications, A/B/≡ would reach the focused application — none controls the review
        for name in ["DECK_L4", "DECK_R4", "BTN_SOUTH", "BTN_EAST"] {
            if let Some(code) = btn_code(name) {
                assert_eq!(ReviewKey::from_press(code, false), None, "{name}");
                assert_eq!(ReviewKey::from_press(code, true), None, "{name}");
            }
        }
        // codes in the button table agree with the constants
        assert_eq!(btn_code("DECK_L5"), Some(BACK_L5));
        assert_eq!(btn_code("DECK_R5"), Some(BACK_R5));
        assert_eq!(btn_code("BTN_C"), Some(PAD_L));
        assert_eq!(btn_code("BTN_Z"), Some(PAD_R));
        // 8BitDo: the small buttons „L4/R4” control the review the same as L5/R5 on the Deck
        assert_eq!(ReviewKey::from_press(PAD_R, false), Some(ReviewKey::Next));
        assert_eq!(ReviewKey::from_press(PAD_L, false), Some(ReviewKey::Toggle));
        assert_eq!(ReviewKey::from_press(PAD_R, true), Some(ReviewKey::Approve));
        assert_eq!(ReviewKey::from_press(PAD_L, true), Some(ReviewKey::Dismiss));
        // Y (part of the opening shortcut) does not control the review
        assert_eq!(ReviewKey::from_press(btn_code("BTN_NORTH").unwrap(), false), None);
    }

    #[test]
    fn review_pad_short_press_fires_on_release_long_on_timeout() {
        let t0 = Instant::now();
        let mut p = ReviewPad::default();
        p.press(BACK_R5, t0);
        assert_eq!(p.poll(t0 + Duration::from_millis(100)), None);
        assert_eq!(p.release(BACK_R5), Some(ReviewKey::Next), "krótkie: przy puszczeniu");
        p.press(BACK_L5, t0);
        assert_eq!(p.wait(t0), Some(REVIEW_LONG));
        assert_eq!(p.poll(t0 + REVIEW_LONG), Some(ReviewKey::Dismiss), "długie: bez czekania na puszczenie");
        assert_eq!(p.poll(t0 + REVIEW_LONG * 2), None, "tylko raz");
        assert_eq!(p.release(BACK_L5), None, "puszczenie po długim nic nie robi");
        assert_eq!(p.wait(t0), None);
    }

    #[test]
    fn review_pad_chord_and_foreign_buttons_do_nothing() {
        let t0 = Instant::now();
        let mut p = ReviewPad::default();
        // an L5+R5 chord (e.g. a continuation of the hold that opened the review) does not control the list
        p.press(BACK_L5, t0);
        p.press(BACK_R5, t0);
        assert_eq!(p.release(BACK_R5), None);
        assert_eq!(p.release(BACK_L5), None);
        assert_eq!(p.poll(t0 + REVIEW_LONG * 2), None);
        // other buttons are ignored
        p.press(0x130, t0);
        assert_eq!(p.release(0x130), None);
        // release of a button whose press we did not see (held from before the review)
        assert_eq!(p.release(BACK_R5), None);
        // after a chord the next press works again
        p.press(BACK_R5, t0);
        assert_eq!(p.release(BACK_R5), Some(ReviewKey::Next));
    }

    #[test]
    fn review_before_proposals_arrive_only_dismisses() {
        let mut r = Review::new("1-a".into());
        assert_eq!(r.view().status, "Czekam na propozycje…");
        assert_eq!(r.key(ReviewKey::Next), ReviewAct::None);
        assert_eq!(r.key(ReviewKey::Toggle), ReviewAct::None);
        assert_eq!(r.key(ReviewKey::Approve), ReviewAct::None);
        assert_eq!(r.key(ReviewKey::Dismiss), ReviewAct::Dismiss);
    }

    #[test]
    fn review_cursor_wraps_toggle_and_approve_chosen() {
        let mut r = Review::new("1-a".into());
        r.load(vec![prop("A"), prop("B"), prop("C")]);
        let v = r.view();
        assert!(v.items.iter().all(|i| i.selected), "po załadowaniu wszystko zaznaczone");
        assert_eq!((v.cursor, v.status.as_str()), (0, ""));
        assert_eq!(r.key(ReviewKey::Next), ReviewAct::Redraw);
        assert_eq!(r.key(ReviewKey::Toggle), ReviewAct::Redraw); // deselects B
        assert_eq!(r.view().cursor, 1);
        assert_eq!(r.key(ReviewKey::Next), ReviewAct::Redraw);
        assert_eq!(r.key(ReviewKey::Next), ReviewAct::Redraw); // returns to A
        assert_eq!(r.view().cursor, 0);
        assert_eq!(r.key(ReviewKey::Approve), ReviewAct::Approve(vec![0, 2]));
    }

    #[test]
    fn review_approve_with_nothing_selected_asks_instead_of_sending() {
        let mut r = Review::new("1-a".into());
        r.load(vec![prop("A")]);
        assert_eq!(r.key(ReviewKey::Toggle), ReviewAct::Redraw);
        assert_eq!(r.key(ReviewKey::Approve), ReviewAct::Redraw);
        assert!(r.view().status.contains("Zaznacz"), "{:?}", r.view().status);
        // the next button clears the message
        assert_eq!(r.key(ReviewKey::Toggle), ReviewAct::Redraw);
        assert_eq!(r.view().status, "");
    }

    #[test]
    fn notes_review_sends_whole_view() {
        let (opts, rx) = Options {
            root: PathBuf::from("/x"),
            map: Arc::new(FidbekMap::default()),
            feedback: FeedbackMode::Beep,
            notes: None,
            window: None,
            toggle: true,
            tikety: None,
            screenshot: true,
            tiketilo: None,
        }
        .with_panel();
        let notes = Notes(opts.notes.clone());
        let mut r = Review::new("1-a".into());
        r.load(vec![prop("A")]);
        notes.review(r.view());
        match rx.try_recv().unwrap() {
            Note::Review(v) => assert_eq!(v.items[0].title, "A"),
            other => panic!("{other:?}"),
        }
    }

    // ── Tiketilo mode (TASK-13) ──

    #[test]
    fn tap_mode_without_a_review_surface_sends_a_single_ticket_not_proposals() {
        let mut cfg = Config::default();
        cfg.fidbek_przelacznik = true;
        let o = Options::from_config(&cfg);
        assert!(o.toggle, "fidbek_przelacznik daje zdarzenia stuknięcia");
        assert!(o.window.is_none() && o.tikety.is_none());
        assert!(!o.proposes(), "nie ma gdzie przejrzeć propozycji, więc uwaga idzie jako jeden tiket");
        cfg.fidbek_tikety_cmd = Some("steam steam://rungameid/1".into());
        assert!(Options::from_config(&cfg).proposes(), "z aplikacją Tikety propozycje wracają jak dotąd");
    }

    #[test]
    fn tiketilo_options_follow_config_and_force_the_toggle_events() {
        let mut cfg = Config::default();
        let o = Options::from_config(&cfg);
        assert!(o.tiketilo.is_none() && !o.toggle, "domyślnie nic się nie zmienia: stary fidbek");
        cfg.tiketilo_okno = true;
        let o = Options::from_config(&cfg);
        assert!(o.toggle, "tiketilo korzysta ze zdarzeń przełącznika (stuk, przytrzymanie)");
        if let Some(tk) = o.tiketilo {
            assert_eq!(tk.argv, ["diktilo-okno", "--tiketilo"]);
        }
        cfg.tiketilo_okno_cmd = Some("diktilo-okno-box --tiketilo".into());
        if let Some(tk) = Options::from_config(&cfg).tiketilo {
            assert_eq!(tk.argv, ["diktilo-okno-box", "--tiketilo"]);
        }
        assert!(is_own_window_class(Some("diktilo-okno")) && is_own_window_class(Some("Diktilo-Okno")));
        assert!(!is_own_window_class(Some("konsole")) && !is_own_window_class(None));
    }

    /// Waits for the first panel message satisfying the condition (skips earlier ones: e.g. `Hide` on a tap).
    async fn wait_note(rx: &std_mpsc::Receiver<Note>, want: impl Fn(&Note) -> bool) -> Note {
        for _ in 0..500 {
            while let Ok(n) = rx.try_recv() {
                if want(&n) {
                    return n;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("oczekiwany komunikat panelu nie przyszedł");
    }

    fn ticket(text: &str) -> Note {
        Note::Show { kind: NoteKind::Ticket, text: text.into(), ttl: Some(NOTE_LIMIT) }
    }

    async fn wait_for_handoff(dir: &Path) -> crate::tiketilo::Handoff {
        for _ in 0..500 {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
            if let Some(h) = crate::tiketilo::read_handoff(dir, now) {
                return h;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("przekazanie nie powstało");
    }

    fn tiketilo_options(dir: &Path) -> (Options, std_mpsc::Receiver<Note>) {
        Options {
            root: dir.join("biblioteka"),
            map: Arc::new(FidbekMap::default()),
            feedback: FeedbackMode::Notify,
            notes: None,
            window: None,
            toggle: true,
            tikety: None,
            screenshot: true,
            // `true` (a program with no effect) poses as the tiketilo window
            tiketilo: Some(crate::tiketilo::Mode { dir: dir.to_path_buf(), argv: vec!["true".into()] }),
        }
        .with_panel()
    }

    #[tokio::test]
    async fn tiketilo_records_with_live_text_in_the_pill_and_hands_the_text_to_the_window() {
        let dir = scratch("tiketilo-obieg");
        let (opts, notes) = tiketilo_options(&dir);
        let (pad_tx, pad_rx) = mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = broadcast::channel(32);
        let (ctl_tx, mut ctl_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(opts, pad_rx, ev_rx, ctl_tx, Arc::new(AtomicBool::new(false))));

        // shortcut tap: recording starts at once, the „Uwaga do tiketu” (Ticket note) pill, no screenshot
        pad_tx.send(PadEvent::Tap).unwrap();
        assert_eq!(ctl_rx.recv().await, Some(ControlCommand::StartFile));
        wait_note(&notes, |n| *n == ticket("")).await;
        ev_tx.send(state(RecordingState::Recording)).unwrap();
        ev_tx.send(Event::LiveText { text: "pierwsze słowa".into() }).unwrap();
        ev_tx.send(Event::LiveText { text: "pierwsze słowa uwagi".into() }).unwrap();
        // live text goes to the overlay pill (dictation visible only there)
        wait_note(&notes, |n| *n == ticket("pierwsze słowa")).await;
        wait_note(&notes, |n| *n == ticket("pierwsze słowa uwagi")).await;
        // the next press ends the recording
        pad_tx.send(PadEvent::Down).unwrap();
        assert_eq!(ctl_rx.recv().await, Some(ControlCommand::Stop));
        wait_note(&notes, |n| matches!(n, Note::Show { kind: NoteKind::Waiting, .. })).await;
        ev_tx.send(state(RecordingState::Processing)).unwrap();
        ev_tx.send(result("podyktowana uwaga do tiketu")).unwrap();

        let h = wait_for_handoff(&dir).await;
        assert_eq!(h.tekst, "podyktowana uwaga do tiketu");
        wait_note(&notes, |n| matches!(n, Note::Show { kind: NoteKind::Ok, .. })).await; // „Otwieram tiketilo…” (Opening tiketilo…)
        // nothing went to the yt-smart server nor took a screenshot
        assert!(!dir.join("biblioteka").exists(), "żadnej prośby fidbek w folderze Syncthinga");
        let shots: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("zrzut-"))
            .collect();
        assert!(shots.is_empty(), "bez zrzutu ekranu");
        drop(pad_tx);
        let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
    }

    #[tokio::test]
    async fn tiketilo_hold_opens_the_window_without_dictation_and_failures_leave_no_window() {
        let dir = scratch("tiketilo-przytrzymanie");
        let (opts, notes) = tiketilo_options(&dir);
        let (pad_tx, pad_rx) = mpsc::unbounded_channel();
        let (ev_tx, ev_rx) = broadcast::channel(32);
        let (ctl_tx, mut ctl_rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(opts, pad_rx, ev_rx, ctl_tx, Arc::new(AtomicBool::new(false))));

        // hold when idle: a window without dictation (empty text); the review progress bar does not show
        pad_tx.send(PadEvent::Progress).unwrap();
        pad_tx.send(PadEvent::Held).unwrap();
        let h = wait_for_handoff(&dir).await;
        assert!(h.tekst.is_empty());
        wait_note(&notes, |n| matches!(n, Note::Show { kind: NoteKind::Ok, .. })).await;
        while let Ok(n) = notes.try_recv() {
            assert!(!matches!(n, Note::Show { kind: NoteKind::Hold, .. }), "w trybie Tiketilo nie ma paska przeglądu");
        }

        // a cancelled recording hides the „Uwaga do tiketu” (Ticket note) pill
        crate::tiketilo::clear_handoff(&dir);
        pad_tx.send(PadEvent::Tap).unwrap();
        assert_eq!(ctl_rx.recv().await, Some(ControlCommand::StartFile));
        wait_note(&notes, |n| *n == ticket("")).await;
        ev_tx.send(state(RecordingState::Recording)).unwrap();
        ev_tx.send(state(RecordingState::Idle)).unwrap();
        wait_note(&notes, |n| *n == Note::Hide).await;

        // nothing recognised: an error message and no window
        tokio::time::sleep(DEBOUNCE + Duration::from_millis(100)).await; // taps closer than DEBOUNCE are bounce
        pad_tx.send(PadEvent::Tap).unwrap();
        assert_eq!(ctl_rx.recv().await, Some(ControlCommand::StartFile));
        ev_tx.send(state(RecordingState::Recording)).unwrap();
        ev_tx.send(Event::LiveText { text: "szum".into() }).unwrap();
        wait_note(&notes, |n| *n == ticket("szum")).await; // the recording is already in progress in the cycle machine
        pad_tx.send(PadEvent::Down).unwrap();
        assert_eq!(ctl_rx.recv().await, Some(ControlCommand::Stop));
        ev_tx.send(state(RecordingState::Processing)).unwrap();
        ev_tx.send(result("   ")).unwrap();
        wait_note(&notes, |n| matches!(n, Note::Show { kind: NoteKind::Error, .. })).await;
        assert!(!crate::tiketilo::handoff_path(&dir).exists());
        drop(pad_tx);
        let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
    }
}
