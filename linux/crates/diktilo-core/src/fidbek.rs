//! Fidbek głosowy na Decku (TASK-64) — port z `diktilo.py` (`~/aparati/steamdeck/diktilo-deck`,
//! źródło: commit `d192637`).
//!
//! Przytrzymanie kombinacji przycisków (Deck: L4+R4 wg PC-006, zwykły pad: L2+R2+View+Menu) przez [`HOLD`]:
//! - pierwsze przytrzymanie robi zrzut ekranu (`gamescopectl screenshot`, PRZED sygnałem startu)
//!   i zaczyna nagranie ([`ControlCommand::StartFile`] — tekst nie jest wklejany, tylko
//!   odbierany ze zdarzenia [`Event::Result`]);
//! - kolejne kończy nagranie, a wynik jedzie jako prośba `fidbek` do folderu Syncthinga
//!   biblioteki wideo (`<root>/.spektilo/petoj/<id>.json` + `<root>/.spektilo/fidbek/<id>-zrzut.png`,
//!   zapis przez `*.part`, więc Syncthing nie rozsyła połówek). Serwer zamienia ją w tiket w repo
//!   aplikacji (`yt_smart/fidbek.py`).
//! - w oknach z wpisu `klawisz` (mpv: Ludilo, Kinetoskopo) demon tylko wysyła skrót
//!   (`xdotool key ctrl+alt+f`), bo fidbek robi tam moduł Lua z kontekstem ekranu; wyjątek to okno
//!   o tytule z wpisu `tytul` (host biblioteki Spektilo) — tam nagrywa sam demon.
//!
//! Architektura: [`spawn_pad_watch`] to osobny wątek z własnymi czytnikami pada (te same
//! `detect`/`open_device`/`spawn_reader` co `hotkey::pad`, hidraw i evdev pozwalają na wielu
//! czytelników, nie ma `EVIOCGRAB`), więc fidbek działa niezależnie od `hotkey_backend`, a
//! `PadBackend` zostaje bez zmian. Wątek przekłada wciśnięcia na „trafienia” ([`HoldMachine`]),
//! a zadanie tokio ([`spawn`]) prowadzi cykl nagrania ([`Flow`]) na strumieniu zdarzeń rdzenia.
//!
//! Przyciski, slugi aplikacji i skróty: sekcja `fidbek` w `przyciski.json` (ten sam plik co
//! dyktowanie z pada), parsowana tu niezależnie od `ButtonMap`; brak sekcji = wbudowane wartości.
//! Tekstu uwagi nie ma w logach.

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

/// Jak długo kombinacja musi być trzymana (dłużej niż atrapa 0,3 s w układach Steam Input, krócej
/// niż zamykanie aplikacji).
pub const HOLD: Duration = Duration::from_millis(500);
/// Tryb przełącznika (`fidbek_przelacznik`): tyle trzeba trzymać kombinację, żeby otworzyć przegląd tiketów
/// (krótsze wciśnięcie to „stuk”: start albo koniec nagrania uwagi).
pub const HOLD_REVIEW: Duration = Duration::from_millis(700);
/// Pasek postępu przytrzymania pojawia się dopiero po tylu ms, żeby zwykły stuk go nie błyskał.
pub const PROGRESS_AFTER: Duration = Duration::from_millis(150);
/// Trafienia bliżej siebie niż to są drganiem i są pomijane.
pub const DEBOUNCE: Duration = Duration::from_millis(400);
/// Po tylu sekundach bez `Recording` uznajemy, że start został odrzucony (pełna kolejka, błąd audio).
const STARTING_TIMEOUT: Duration = Duration::from_secs(5);
/// Krótsza uwaga (po `trim`) to cisza albo przypadkowe przytrzymanie.
pub const MIN_TEXT_CHARS: usize = 3;
/// Dłuższa uwaga jest ucinana (limit jak w `diktilo.py`).
pub const MAX_TEXT_CHARS: usize = 4000;
/// Pole `od` w prośbie.
pub const DEVICE: &str = "deck";
/// Slug aplikacji, gdy klasa okna nie jest na liście.
pub const DEFAULT_SLUG: &str = "steamdeck";

// ── przyciski.json: sekcja „fidbek” ──────────────────────────────────────────

/// Rodzaj urządzenia (od PC-020 wspólny z dyktowaniem, [`pad::PadKind`]).
pub use crate::hotkey::pad::PadKind;

/// Kombinacja per rodzaj urządzenia (wbudowany Deck nadaje też `BTN_START`, a zwykłe pady nie mają
/// tylnych łopatek, więc jeden zestaw dla wszystkich by nie wystarczył).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Combos {
    pub deck: BTreeSet<u16>,
    pub pad: BTreeSet<u16>,
}

impl Combos {
    /// Czytelna nazwa kombinacji Decka do komunikatów: `DECK_L4`+`DECK_R4` → „L4+R4”, `BTN_C`+`BTN_Z` → „C+Z”.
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

/// Lista nazw przycisków albo osobne listy dla Decka i zwykłych padów (format `diktilo.py`).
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
    aplikacje: Option<HashMap<String, Names>>,
    klawisz: Option<HashMap<String, String>>,
    tytul: Option<HashMap<String, String>>,
    slug: Option<HashMap<String, String>>,
    domyslny_slug: Option<String>,
}

/// Skrót dla `xdotool key`: tylko nazwy klawiszy i `+` (wartość z pliku trafia do argv).
pub fn is_safe_key_combo(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'+')
}

/// Ustawienia fidbeku: przyciski, skróty dla okien mpv, mapa okno → slug aplikacji.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FidbekMap {
    /// Kombinacja wszędzie, gdzie `apps` nie mówi inaczej.
    pub default: Combos,
    /// Klasa okna (małymi literami) → kombinacja; pusta wyłącza fidbek w tej aplikacji.
    pub apps: HashMap<String, Combos>,
    /// Klasa okna → skrót wysyłany do niego zamiast nagrywania w demonie.
    pub keys: HashMap<String, String>,
    /// Fragment tytułu okna (małymi literami) → slug; takie okno NIE dostaje skrótu.
    pub titles: BTreeMap<String, String>,
    /// Klasa okna (małymi literami) → slug aplikacji (repo z backlogiem).
    pub slugs: HashMap<String, String>,
    pub default_slug: String,
}

fn pairs(list: &[(&str, &str)]) -> HashMap<String, String> {
    list.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
}

impl Default for FidbekMap {
    /// Wbudowane domyślne z `DEFAULT_BUTTONS["fidbek"]` w `diktilo.py`.
    fn default() -> Self {
        Self {
            // Deck: L4 + R4 (tylne górne łopatki; decyzja usera 2026-11-21, PC-006 w repo steamdeck, TASK-88). Pojedyncze
            // L4/R4 przełączają aplikacje w saltilo-deck (po ≥ 120 ms przytrzymania); druga łopatka dociśnięta wcześniej
            // = akord, saltilo nic nie robi, a fidbek odpala dopiero po HOLD (0,5 s) obu.
            // Zwykłe pady: L2 + R2 + View + Menu (decyzja usera 2026-11-12; Y+Menu naraz nie da się wcisnąć jednym
            // kciukiem; 8BitDo ustawia C + Z w `przyciski.json`). R2 trzymany pierwszy robi z tego skrót rozłączny
            // z dyktowaniem (View+Menu): `ButtonMap::closes` nie domyka dyktowania przy trzymanym R2.
            default: Combos {
                deck: codes(&["DECK_L4", "DECK_R4"]),
                pad: codes(&["BTN_TL2", "BTN_TR2", "BTN_SELECT", "BTN_START"]),
            },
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
    /// Parsuje `przyciski.json` i nakłada sekcję `fidbek` na wbudowane (jak Python: `domyslnie` i
    /// `domyslny_slug` zastępują, reszta dopisuje/nadpisuje wpisy). Nieznane nazwy przycisków są
    /// pomijane; skrót z niedozwolonymi znakami też, a pusty skrót usuwa wpis okna.
    pub fn from_json(text: &str) -> Result<Self, String> {
        // Bez `e.to_string()`: komunikat serde zawiera fragmenty wartości z pliku (jak w ButtonMap).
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

    /// Wczytuje plik; brak pliku → wbudowane bez komunikatu, nieczytelny albo za duży →
    /// wbudowane + ostrzeżenie (jak `ButtonMap::load`: tylko zwykły plik ≤ 1 MiB).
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

    /// Kombinacja dla klasy okna i rodzaju urządzenia (pusta = fidbek wyłączony w tej aplikacji).
    pub fn combo_for(&self, class: Option<&str>, kind: PadKind) -> &BTreeSet<u16> {
        class
            .and_then(|c| self.apps.get(&c.to_lowercase()))
            .unwrap_or(&self.default)
            .for_kind(kind)
    }

    /// Wszystkie przyciski z jakiejkolwiek kombinacji — tylko ich wciśnięcie warto sprawdzać
    /// (pytanie o fokus to podprocesy).
    pub fn candidates(&self) -> BTreeSet<u16> {
        std::iter::once(&self.default)
            .chain(self.apps.values())
            .flat_map(|c| c.deck.iter().chain(c.pad.iter()))
            .copied()
            .collect()
    }

    /// Skrót, który demon wysyła do okna tej klasy zamiast nagrywać.
    pub fn key_for(&self, class: Option<&str>) -> Option<&str> {
        self.keys.get(&class?.to_lowercase()).map(String::as_str)
    }

    /// Slug z wpisu `tytul`, gdy tytuł okna zawiera jego fragment.
    pub fn slug_from_title(&self, title: &str) -> Option<&str> {
        let low = title.to_lowercase();
        self.titles
            .iter()
            .find(|(part, _)| low.contains(part.as_str()))
            .map(|(_, slug)| slug.as_str())
    }

    /// Slug aplikacji: z tytułu okna, potem z klasy, na końcu domyślny.
    pub fn slug_for(&self, class: Option<&str>, title: &str) -> &str {
        self.slug_from_title(title)
            .or_else(|| class.and_then(|c| self.slugs.get(&c.to_lowercase())).map(String::as_str))
            .unwrap_or(&self.default_slug)
    }
}

// ── przytrzymanie ────────────────────────────────────────────────────────────

/// Co zrobić teraz: nic, czekać (najwyżej tyle), albo „trafienie” (zwracane raz).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Poll {
    Idle,
    Wait(Duration),
    Fire,
}

/// Maszyna przytrzymania: uzbrojona kombinacja strzela raz, gdy wszystkie jej przyciski są trzymane
/// przez `hold`; puszczenie któregokolwiek przed czasem rozbraja ją (to nie był fidbek).
#[derive(Debug)]
pub struct HoldMachine {
    hold: Duration,
    armed: Option<(BTreeSet<u16>, Instant)>,
    /// Kombinacja, która wystrzeliła i nadal jest trzymana (do zgłoszenia puszczenia).
    fired: Option<BTreeSet<u16>>,
    /// Chwila domknięcia uzbrojonej kombinacji (początek paska postępu).
    down_at: Option<Instant>,
    /// Pasek postępu już zgłoszony dla tego wciśnięcia.
    progress_sent: bool,
    /// Kombinacja właśnie się domknęła (do odebrania przez [`HoldMachine::take_down`]).
    down_edge: bool,
    /// Kombinację puszczono przed czasem (do odebrania przez [`HoldMachine::take_tap`]).
    tapped: bool,
}

impl HoldMachine {
    pub fn new(hold: Duration) -> Self {
        Self { hold, armed: None, fired: None, down_at: None, progress_sent: false, down_edge: false, tapped: false }
    }

    /// Kombinacja właśnie się domknęła. Już uzbrojona albo trzymana zostaje przy swoim.
    pub fn press(&mut self, combo: BTreeSet<u16>, now: Instant) {
        if self.armed.is_none() && self.fired.is_none() {
            self.armed = Some((combo, now + self.hold));
            self.down_at = Some(now);
            self.progress_sent = false;
            self.down_edge = true;
        }
    }

    /// `true` raz po domknięciu kombinacji (tryb przełącznika: natychmiastowy koniec trwającego nagrania).
    pub fn take_down(&mut self) -> bool {
        std::mem::take(&mut self.down_edge)
    }

    /// `true` raz po puszczeniu kombinacji przed upływem `hold` („stuk”).
    pub fn take_tap(&mut self) -> bool {
        std::mem::take(&mut self.tapped)
    }

    /// `true` raz na wciśnięcie, gdy minęło `after` od domknięcia, a `hold` jeszcze nie (pasek postępu).
    pub fn take_progress(&mut self, now: Instant, after: Duration) -> bool {
        match (self.armed.as_ref(), self.down_at) {
            (Some(_), Some(t)) if !self.progress_sent && now.saturating_duration_since(t) >= after => {
                self.progress_sent = true;
                true
            }
            _ => false,
        }
    }

    /// Za ile pokazać pasek postępu (`None` = nie dotyczy: nic uzbrojone albo już pokazany).
    pub fn progress_wait(&self, now: Instant, after: Duration) -> Option<Duration> {
        match (self.armed.as_ref(), self.down_at) {
            (Some(_), Some(t)) if !self.progress_sent => Some((t + after).saturating_duration_since(now)),
            _ => None,
        }
    }

    /// Puszczenie przycisku. `true` = puszczono kombinację, która już wystrzeliła (koniec
    /// przytrzymania); puszczenie przed czasem tylko rozbraja.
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

/// Co obserwator pada zgłasza zadaniu fidbeku.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadEvent {
    /// Kombinacja przytrzymana przez [`HOLD`] (tryb przełącznika: [`HOLD_REVIEW`]).
    Held,
    /// Puszczono przytrzymaną kombinację.
    Released,
    /// Tylko tryb przełącznika: kombinacja się domknęła.
    Down,
    /// Tylko tryb przełącznika: minęło [`PROGRESS_AFTER`], a [`HOLD_REVIEW`] jeszcze nie (pasek postępu).
    Progress,
    /// Tylko tryb przełącznika: kombinację puszczono przed [`HOLD_REVIEW`] („stuk”).
    Tap,
    /// Tylko tryb przełącznika, gdy otwarty jest przegląd w nakładce: wciśnięto przycisk grzbietowy (sterowanie listą).
    Key(ReviewKey),
}

/// Sterowanie przeglądem w nakładce. Tylko L5 i R5 (krótko albo długo): L4/R4 służą na Decku do przełączania
/// aplikacji, a A/B/≡/D-pad trafiałyby do aplikacji z fokusem. L5/R5 demon czyta z hidraw niezależnie od Steam Input
/// (tak samo jak skrót L5+R5), więc naciśnięcie nie wycieka do aplikacji.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewKey {
    /// R5 krótko: kursor na następną propozycję (cyklicznie).
    Next,
    /// L5 krótko: zaznacz / odznacz propozycję pod kursorem.
    Toggle,
    /// R5 długo: zatwierdź zaznaczone.
    Approve,
    /// L5 długo: odrzuć uwagę (zamyka przegląd).
    Dismiss,
}

/// Kody L5 i R5 (`DECK_L5`, `DECK_R5`).
const BACK_L5: u16 = 0x2c2;
const BACK_R5: u16 = 0x2c3;
/// Odpowiedniki na zwykłym padzie 8BitDo Ultimate 2C (bez tylnych łopatek): `BTN_C` = lewy, `BTN_Z` = prawy.
const PAD_L: u16 = 0x132;
const PAD_R: u16 = 0x135;
/// Jak długo trzeba trzymać L5/R5 w przeglądzie, żeby naciśnięcie było „długie” (zatwierdź / odrzuć).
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

/// Rozróżnia krótkie i długie naciśnięcie L5/R5 w przeglądzie. Długie strzela po [`REVIEW_LONG`] jeszcze przy
/// trzymaniu (bez czekania na puszczenie), krótkie przy puszczeniu. Dwa przyciski naraz (akord L5+R5) nic nie robią.
#[derive(Debug, Default)]
struct ReviewPad {
    held: Option<(u16, Instant)>,
    /// Naciśnięcie już obsłużone (długie wystrzeliło albo to był akord) — puszczenie nie robi nic.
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

    /// Za ile upłynie próg długiego naciśnięcia (`None` = nic nie czeka).
    fn wait(&self, now: Instant) -> Option<Duration> {
        let (_, since) = self.held?;
        (!self.spent).then(|| (since + REVIEW_LONG).saturating_duration_since(now))
    }

    fn reset(&mut self) {
        self.held = None;
        self.spent = false;
    }
}

/// Dopasowanie wciśnięć do kombinacji aplikacji z fokusem + przytrzymanie.
#[derive(Debug)]
pub struct Matcher {
    map: Arc<FidbekMap>,
    candidates: BTreeSet<u16>,
    machine: HoldMachine,
    kinds: HashMap<PathBuf, PadKind>,
}

impl Matcher {
    pub fn new(map: Arc<FidbekMap>, hold: Duration) -> Self {
        Self {
            candidates: map.candidates(),
            map,
            machine: HoldMachine::new(hold),
            kinds: HashMap::new(),
        }
    }

    pub fn set_kind(&mut self, device: PathBuf, kind: PadKind) {
        self.kinds.insert(device, kind);
    }

    /// `focus` (klasa okna z fokusem) jest wołane leniwie, tylko dla przycisku z jakiejś kombinacji.
    /// `true` = puszczono przytrzymaną (wystrzeloną) kombinację.
    pub fn on_change(&mut self, p: &PadPress, now: Instant, focus: impl FnOnce() -> Option<String>) -> bool {
        if !p.pressed {
            return self.machine.release(p.code);
        }
        if !self.candidates.contains(&p.code) {
            return false;
        }
        let kind = self.kinds.get(&p.device).copied().unwrap_or(PadKind::Pad);
        let class = focus();
        let combo = self.map.combo_for(class.as_deref(), kind);
        if !combo.is_empty() && combo.contains(&p.code) && combo.is_subset(&p.down) {
            let combo = combo.clone();
            self.machine.press(combo, now);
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

/// Wątek z własnymi czytnikami pada: po przytrzymaniu kombinacji wysyła [`PadEvent::Held`], po jej
/// puszczeniu [`PadEvent::Released`]. `toggle` (tryb przełącznika) zmienia czas przytrzymania na [`HOLD_REVIEW`]
/// i dodaje zdarzenia [`PadEvent::Down`], [`PadEvent::Progress`], [`PadEvent::Tap`]. Kończy się, gdy odbiorca zniknie.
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
                // przegląd w nakładce: wciśnięcia idą do sterowania listą, nie do rozpoznawania skrótu
                // (puszczenia nadal trafiają do maszyny, żeby przytrzymanie, które otworzyło przegląd, się domknęło)
                if review_active.load(Ordering::Relaxed) {
                    let key = if p.pressed {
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

// ── cykl nagrania ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    /// `StartFile` poszło, czekamy na `Recording`.
    Starting(Instant),
    Recording,
    /// Nagranie zakończone, czekamy na `Result`.
    Processing,
}

/// Decyzja po trafieniu (poza przypadkiem skrótu dla mpv, który zapada wcześniej).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitAction {
    Ignore,
    Start,
    Stop,
}

/// Skutek zdarzenia rdzenia dla trwającego fidbeku.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    /// Przycisk puszczono w trakcie startu: nagranie już ruszyło, trzeba je zakończyć.
    Stop,
    /// Tekst uwagi gotowy do wysłania.
    Deliver(String),
    /// Nagranie padło albo nic nie rozpoznano (powód bez treści uwagi).
    Failed(String),
}

/// Maszyna cyklu: trafienie → start/stop, zdarzenia rdzenia → wynik. Nie robi I/O.
#[derive(Debug)]
pub struct Flow {
    phase: Phase,
    /// Trwa nagranie, którego nie zleciliśmy (zwykłe dyktowanie) — fidbek go nie przerywa.
    other_busy: bool,
    last_hit: Option<Instant>,
    /// Kombinacja jest trzymana od naszego startu (puszczenie ma zakończyć nagranie).
    held: bool,
    /// Puszczono przy `Starting`: zatrzymaj, gdy tylko ruszy nagranie.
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

    /// Trwa nagranie zlecone przez fidbek.
    pub fn is_recording(&self) -> bool {
        self.phase == Phase::Recording
    }

    /// Tryb przełącznika: „stuk” startuje nagranie albo je kończy; nikt nie woła potem `release()`.
    pub fn decide_toggle(&mut self, now: Instant) -> HitAction {
        let action = self.decide(now);
        self.held = false;
        action
    }

    /// `true` = trafienie za blisko poprzedniego (drgania), do pominięcia.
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
                // kolejne przytrzymanie w trakcie nagrania (np. po zgubionym puszczeniu) kończy je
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

    /// Puszczono przytrzymaną kombinację. Kończy tylko nagranie, które sami zaczęliśmy tym
    /// przytrzymaniem; puszczenie w trakcie startu odkłada zatrzymanie do `Recording`.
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
                    // anulowanie: nic do wysłania, bez sygnału błędu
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

// ── kontekst, prośba, zapis ──────────────────────────────────────────────────

/// Okno z fokusem w chwili trafienia.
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

/// `xdotool key -- <skrót>` do okna z fokusem na `display`; `--`, żeby skrót nie został opcją.
pub fn send_key(runner: &dyn CommandRunner, display: Option<&str>, key: &str) -> bool {
    runner.run("xdotool", &["key", "--", key], display).is_some()
}

/// Co user ma na ekranie w chwili trafienia: slug aplikacji, opis okna i zrzut.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub id: String,
    pub app: String,
    pub t: u64,
    pub ekran: Value,
    pub shot: Option<PathBuf>,
}

impl Ctx {
    /// Odkłada lokalny zrzut do archiwum podglądu (`<katalog stanu>/zrzuty/<id>.png`, aplikacja Tikety, TASK-86);
    /// kopia w folderze Syncthinga jest osobna i serwer ją zabiera.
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

/// Identyfikator prośby: `<sekundy>-deck-<6 cyfr szesnastkowych>` jak w `diktilo.py`.
pub fn new_id(now: SystemTime) -> String {
    let d = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let r = (d.subsec_nanos() ^ (std::process::id() << 12)) & 0x00FF_FFFF;
    format!("{}-{DEVICE}-{r:06x}", d.as_secs())
}

/// Pole `tryb` prośby `fidbek`: serwer dzieli uwagę na propozycje tiketów i ich nie zakłada
/// (zakłada dopiero [`build_approval`] po akceptacji w oknie).
pub const MODE_PROPOSALS: &str = "propozycje";
/// Najwięcej propozycji tiketów z jednej uwagi (jak `MAX_PROPOZYCJE` serwera).
pub const MAX_PROPOSALS: usize = 8;

/// Treść prośby `fidbek` (jeden tiket od razu). `Err` = uwaga za krótka (cisza z mikrofonu).
pub fn build_request(ctx: &Ctx, text: &str, shot_name: Option<&str>) -> Result<Value, String> {
    build_request_mode(ctx, text, shot_name, false)
}

/// Jak [`build_request`]; `propose` = `tryb: "propozycje"`.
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

/// `*.part` → rename: Syncthing ignoruje `*.part` (`.stignore` folderu yt-video), więc nie rozsyła
/// pół pliku.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".part");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, data)?;
    std::fs::rename(&tmp, path)
}

/// Zapisuje prośbę (i zrzut) w `<root>/.spektilo`. `Ok(id)` albo powód porażki.
pub fn send_request(root: &Path, ctx: &Ctx, text: &str) -> Result<String, String> {
    send_request_mode(root, ctx, text, false)
}

/// Jak [`send_request`]; `propose` = serwer odpowie propozycjami tiketów ([`Reply::Proposals`]).
pub fn send_request_mode(root: &Path, ctx: &Ctx, text: &str, propose: bool) -> Result<String, String> {
    send_request_timed(root, ctx, text, propose, None)
}

/// Sekundy epoki z milisekundami (znaczniki czasu kroków fidbeku, TASK-86.6).
pub fn epoch_secs_f64(t: SystemTime) -> f64 {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    (d.as_millis() as f64) / 1000.0
}

/// Jak [`send_request_mode`]; `czasy` (np. `{"nagranie_koniec": …, "tekst": …}`, sekundy epoki) trafia do prośby
/// jako pole `czasy` — serwer składa z nich oś czasu opóźnienia (`python3 -m yt_smart.fidbek_czasy`).
pub fn send_request_timed(root: &Path, ctx: &Ctx, text: &str, propose: bool, czasy: Option<Value>) -> Result<String, String> {
    send_request_extra(root, ctx, text, propose, czasy, Value::Null)
}

/// Jak [`send_request_timed`]; `extra` (obiekt JSON) = dodatkowe pola prośby dopisywane na końcu — okno fidbeku
/// wysyła tak `sesja: true` (TASK-90: po założeniu tiketu uruchom sesję w repo aplikacji). Inna wartość niż obiekt = bez zmian.
pub fn send_request_extra(root: &Path, ctx: &Ctx, text: &str, propose: bool, czasy: Option<Value>, extra: Value) -> Result<String, String> {
    build_request_mode(ctx, text, None, propose)?; // za krótka uwaga: bez kopiowania zrzutu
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

/// Dostarcza prośbę `body` o `id` na serwer (TASK-86.6): najpierw HTTPS po tailnecie ([`crate::fidbek_http`], gdy
/// skonfigurowany), przy braku kanału albo błędzie plik w `<root>/.spektilo/petoj/` (Syncthing — zapas, ten sam `id`,
/// więc serwer i tak założy jeden tiket). `base` = `<root>/.spektilo`.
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

/// Id prośby zatwierdzającej (`fidbek_zatwierdz`) dla prośby `id`.
pub fn approval_id(id: &str) -> String {
    format!("{id}-zatw")
}

/// Treść prośby `fidbek_zatwierdz`: numery (od 0) wybranych propozycji prośby `id`.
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

/// Zapisuje prośbę zatwierdzającą w `<root>/.spektilo/petoj`. `Ok(id prośby zatwierdzającej)`; odpowiedź
/// serwera (tikety) czyta się pod tym id, nie pod id uwagi.
pub fn send_approval(root: &Path, id: &str, chosen: &[usize], t: u64) -> Result<String, String> {
    let body = build_approval(id, chosen, t)?;
    write_request(root, &approval_id(id), &body)
}

/// Zapisuje dowolną prośbę `body` pod `<root>/.spektilo/petoj/<id>.json` (atomowo, przez `*.part`).
/// Wspólne dla zatwierdzenia i próśb aplikacji Tikety (TASK-86). `Ok(id)` albo powód porażki.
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

/// Zrzut ekranu z gamescope (`gamescopectl screenshot`). Gamescope zapisuje plik już po poleceniu,
/// więc czekamy, aż przestanie rosnąć (do ~3 s). `None` = fidbek idzie bez zrzutu.
pub fn take_screenshot(dir: &Path, id: &str) -> Option<PathBuf> {
    let path = dir.join(format!("zrzut-{id}.png"));
    let mut cmd = Command::new("gamescopectl");
    cmd.arg("screenshot")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        // SAFETY: getuid nie ma warunków wstępnych ani skutków ubocznych.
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

// ── odpowiedź serwera ────────────────────────────────────────────────────────

/// Jak często zaglądać do `respondoj/` i jak długo czekać (serwer pisze odpowiedź dopiero po
/// pracy modelu, a Syncthing dokłada opóźnienie).
const REPLY_EVERY: Duration = Duration::from_secs(1);
const REPLY_TIMEOUT: Duration = Duration::from_secs(90);
/// Jak długo widać ostateczny komunikat panelu (tiket / błąd).
const NOTE_FINAL: Duration = Duration::from_secs(6);
/// Zapas na komunikaty bez własnego końca (nagrywanie, oczekiwanie): panel sam nie zostanie.
const NOTE_LIMIT: Duration = Duration::from_secs(150);
/// Krótki komunikat bez następstw (np. „brak tiketów do przejrzenia”).
const NOTE_QUICK: Duration = Duration::from_secs(3);

/// Stan prośby wg pliku odpowiedzi.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// `przyjeta` / `w_toku` — serwer pracuje.
    Pending,
    /// `gotowe` — opis do pokazania (tiket).
    Done(String),
    /// `blad` — powód od serwera.
    Failed(String),
    /// `gotowe` na prośbę z `tryb=propozycje` — tikety do zatwierdzenia (nic jeszcze nie założono).
    Proposals(Vec<Proposal>),
}

/// Propozycja tiketu od serwera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub title: String,
    pub description: String,
    /// `blad` | `pomysl` | `uwaga`.
    pub kind: String,
}

fn clip(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

/// `wynik.propozycje` z odpowiedzi serwera (puste albo bez tytułu = brak).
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

/// Odpowiedź serwera na prośbę `id`: `<root>/.spektilo/respondoj/<id>.json` albo (prośba poszła HTTPS) jej lustro.
pub fn reply_path(root: &Path, id: &str) -> PathBuf {
    let synced = root.join(".spektilo").join("respondoj").join(format!("{id}.json"));
    // odpowiedź na prośbę wysłaną przez HTTPS leży w lustrze poza Syncthingiem (`fidbek_http::pick_reply_path`)
    crate::fidbek_http::pick_reply_path(id, synced)
}

/// Czyta plik odpowiedzi. Błąd = plik nieczytelny albo nieznany stan (powód bez treści pliku).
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

/// Czeka na ostateczną odpowiedź (`Done`/`Failed`), zaglądając co `every`, najdłużej `timeout`.
/// `None` = limit czasu. Nieczytelny albo niepełny plik (Syncthing dopisuje) traktuje jak brak.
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

/// Wysyłka komunikatów panelu nakładki (cicho, gdy panelu nie ma).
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

/// Komunikat panelu po odpowiedzi serwera na uwagę: jeden krótki (`NOTE_FINAL`) o sukcesie albo błędzie. Wspólny dla
/// uwagi głosowej i uwagi wysłanej z okna fidbeku.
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

// Znacznik `<SENT_MARKER_PREFIX><id>` (pusty plik 0600) zostawia w katalogu stanu okno fidbeku po wysłaniu uwagi
// (`fidbek_okno::mark_sent`); okno zamyka się od razu, a demon odbiera znacznik i pokazuje wynik.
use crate::fidbek_okno::SENT_MARKER_PREFIX;
/// Znacznik starszy niż to jest sprzątany bez komunikatu (okno padło po zapisie, demon dawno nie żył).
const SENT_MARKER_TTL: Duration = Duration::from_secs(600);

/// Zbiera znaczniki wysłania z `dir`: usuwa je wszystkie (też przeterminowane i z nieprawidłowym id) i zwraca id świeżych,
/// posortowane. Tylko zwykłe pliki; id to `[A-Za-z0-9-]{1,64}` (trafia do ścieżki odpowiedzi).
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

// ── przegląd propozycji w nakładce ───────────────────────────────────────────

/// Po tylu sekundach bez przycisku przegląd sam się zamyka (uwaga zostaje w kolejce, nic nie jest odrzucone).
const REVIEW_IDLE: Duration = Duration::from_secs(300);
/// Najdłużej czekamy na propozycje serwera po otwarciu przeglądu.
const REVIEW_LOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// Stan listy propozycji jednej uwagi. Czysta logika (bez I/O), żeby dało się ją testować.
#[derive(Debug)]
struct Review {
    id: String,
    items: Vec<Proposal>,
    selected: Vec<bool>,
    cursor: usize,
    /// Komunikat pod listą (pusty = podpowiedź przycisków); przed nadejściem propozycji „Czekam…”.
    status: String,
}

#[derive(Debug, PartialEq, Eq)]
enum ReviewAct {
    None,
    /// Zmienił się widok — wyślij go do nakładki.
    Redraw,
    /// Zatwierdź propozycje o tych numerach (od 0).
    Approve(Vec<usize>),
    Dismiss,
}

impl Review {
    fn new(id: String) -> Self {
        Self { id, items: Vec::new(), selected: Vec::new(), cursor: 0, status: "Czekam na propozycje…".into() }
    }

    /// Propozycje nadeszły: wszystkie zaznaczone, kursor na pierwszej.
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

/// Wiadomości z zadań w tle przeglądu do pętli `run`.
#[derive(Debug)]
enum ReviewMsg {
    /// Propozycje uwagi `id` gotowe.
    Loaded { id: String, items: Vec<Proposal> },
    /// Przegląd nie ma czego pokazać (stary serwer zrobił tiket od razu, błąd, brak odpowiedzi).
    Finished { id: String, text: String, error: bool },
}

fn close_review(review: &mut Option<Review>, active: &AtomicBool, notes: &Notes) {
    *review = None;
    active.store(false, Ordering::Relaxed);
    notes.hide();
}

// ── sygnały ──────────────────────────────────────────────────────────────────

/// Dźwięk „gotowe”/„błąd” i powiadomienie wg `feedback`. Start i koniec nagrania sygnalizuje
/// zwykły notifier demona (to samo zdarzenia co dyktowanie).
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

// ── zadanie ──────────────────────────────────────────────────────────────────

/// Ustawienia zadania fidbeku.
#[derive(Debug, Clone)]
pub struct Options {
    /// Korzeń biblioteki wideo (w nim `.spektilo/`).
    pub root: PathBuf,
    pub map: Arc<FidbekMap>,
    pub feedback: FeedbackMode,
    /// Kanał komunikatów panelu nakładki (`overlay::spawn_with_notes`); `None` = bez panelu.
    pub notes: Option<std_mpsc::Sender<Note>>,
    /// Fidbek z oknem (`fidbek_okno`): zamiast nagrywać na przytrzymanie, zrzut + otwarcie okna.
    pub window: Option<WindowMode>,
    /// Tryb przełącznika (`fidbek_przelacznik`): stuk = start/koniec nagrania, przytrzymanie [`HOLD_REVIEW`] = przegląd
    /// propozycji w oknie (`window`); formularz z polem tekstowym zostaje wyciszony.
    pub toggle: bool,
    /// Polecenie otwierające aplikację Tikety (`fidbek_tikety_cmd`): w trybie przełącznika przytrzymanie skrótu uruchamia
    /// je zamiast przeglądu w nakładce, a komunikaty po uwadze podpowiadają to przytrzymanie.
    pub tikety: Option<Vec<String>>,
    /// Zrzut ekranu przy fidbeku głosowym (`fidbek_zrzut`); `false` = uwaga idzie bez zrzutu.
    pub screenshot: bool,
}

/// Ustawienia fidbeku z oknem (patrz [`crate::fidbek_okno`]).
#[derive(Debug, Clone)]
pub struct WindowMode {
    /// Katalog stanu: plik oczekującego fidbeku i zrzut (`paths::state_dir`).
    pub dir: PathBuf,
    /// Polecenie otwarcia okna (argv).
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
            toggle: cfg.fidbek_przelacznik,
            screenshot: cfg.fidbek_zrzut,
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

    /// Podpina panel nakładki: wynik to opcje i odbiorca do `overlay::spawn_with_notes`.
    pub fn with_panel(mut self) -> (Self, std_mpsc::Receiver<Note>) {
        let (tx, rx) = std_mpsc::channel();
        self.notes = Some(tx);
        (self, rx)
    }
}

/// Uruchamia obserwatora pada i zadanie fidbeku. `events` to ten sam strumień co most/nakładka,
/// `control` — kanał komend demona (`App::with_control`). Wymaga runtime'u tokio.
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

/// Skrót w trybie okna: zrzut ekranu, plik oczekującego fidbeku, otwarcie okna. Gdy fidbek już
/// czeka (okno otwarte albo dopiero się otwiera), tylko ponawia otwarcie — nowy zrzut pokazałby
/// samo okno fidbeku.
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

/// Przegląd propozycji (tryb przełącznika): najnowsza nierozstrzygnięta uwaga z kolejki trafia do pliku oczekującego
/// (`tryb = "przeglad"`) i otwiera się okno. Gdy nie ma czego przeglądać, krótki komunikat zamiast okna.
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
    // chwila wysłania Stop (koniec nagrania uwagi) — do znaczników czasu prośby (TASK-86.6)
    let mut stop_at: Option<SystemTime> = None;
    let toggle = opts.toggle;
    // podpowiedź w komunikatach po uwadze: „przytrzymaj L4+R4, żeby obejrzeć w Tikety” (tylko gdy jest polecenie Tikety)
    let tikety_hint: Option<String> =
        (toggle && opts.tikety.is_some()).then(|| opts.map.default.deck_label()).filter(|l| !l.is_empty());
    // tryb przełącznika: to wciśnięcie już zakończyło nagranie (na Down), więc jego „stuk” ani przytrzymanie nie robią nic więcej
    let mut swallow = false;
    // przegląd propozycji w nakładce (tryb przełącznika): stan listy, wiadomości z zadań w tle, zamknięcie po bezczynności
    let mut review: Option<Review> = None;
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel::<ReviewMsg>();
    let mut review_until = tokio::time::Instant::now();
    // znaczniki „okno fidbeku wysłało uwagę” (SENT_MARKER_PREFIX): okno zamyka się od razu, wynik pokazuje demon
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
                    _ => {} // spóźniona odpowiedź zamkniętego przeglądu
                }
            }
            pad_ev = pad_events.recv() => {
                match pad_ev {
                    None => break,
                    Some(PadEvent::Released) => {
                        swallow = false;
                        // puszczenie kończy nagranie, które to przytrzymanie zaczęło
                        if flow.release() == HitAction::Stop {
                            tracing::info!("fidbek: puszczono — koniec nagrania");
                            stop_at = Some(SystemTime::now());
                            let _ = control.send(ControlCommand::Stop);
                        }
                    }
                    Some(PadEvent::Down) => {
                        swallow = false;
                        if flow.is_recording() {
                            // kolejne wciśnięcie w trakcie nagrania kończy je od razu, bez czekania na puszczenie
                            swallow = true;
                            tracing::info!("fidbek: kombinacja w trakcie nagrania — koniec");
                            let _ = flow.decide_toggle(Instant::now());
                            notes.show(NoteKind::Waiting, "", Some(NOTE_LIMIT));
                            stop_at = Some(SystemTime::now());
                            let _ = control.send(ControlCommand::Stop);
                        }
                    }
                    Some(PadEvent::Progress) => {
                        // pasek postępu przytrzymania (do otwarcia przeglądu); nie dla wciśnięcia, które kończy nagranie
                        if !swallow {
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
                    Some(PadEvent::Held) if toggle && opts.tikety.is_some() => {
                        // przytrzymanie = przejście do aplikacji Tikety (osobny skrót Steam), bez przeglądu w nakładce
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
                            notes.hide(); // pasek postępu, jeśli zdążył się pokazać
                        }
                        if flow.debounced(Instant::now()) {
                            continue;
                        }
                        let info = tokio::task::spawn_blocking(|| window_info(&SystemRunner))
                            .await
                            .unwrap_or_default();
                        // mpv (Ludilo, Kinetoskopo) ma własny moduł fidbeku: dostaje tylko skrót
                        // (po stronie Lua nadal przełącznik: nie zna puszczenia)
                        if let Some(key) = opts.map.key_for(info.class.as_deref()) {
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
                        // fidbek z oknem: zrzut PRZED oknem, plik oczekującego i otwarcie okna;
                        // bez nagrywania na przytrzymanie (uwagę wpisuje albo dyktuje user w oknie)
                        if !tap {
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
                                let id = new_id(SystemTime::now());
                                let (dir, id_shot) = (shots_dir.clone(), id.clone());
                                // zrzut PRZED panelem i startem nagrania (gamescope robi go bez panelu); opcjonalny (`fidbek_zrzut`)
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
                                    // tryb przełącznika: sam pasek (czas i poziom), bez tekstu; kończy kolejne wciśnięcie skrótu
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
                match flow.event(&ev) {
                    Outcome::Stop => {
                        // puszczono przyciski, zanim nagranie ruszyło
                        tracing::info!("fidbek: puszczono w trakcie startu — koniec nagrania");
                        stop_at = Some(SystemTime::now());
                        let _ = control.send(ControlCommand::Stop);
                    }
                    Outcome::Deliver(text) => {
                        // znaczniki czasu kroków (TASK-86.6): koniec nagrania i gotowa transkrypcja; zapis dopisze send
                        let mut czasy = json!({ "tekst": epoch_secs_f64(SystemTime::now()) });
                        if let Some(t) = stop_at.take() {
                            czasy["nagranie_koniec"] = json!(epoch_secs_f64(t));
                        }
                        if let Some(c) = ctx.take() {
                            let (root, feedback, notes) = (opts.root.clone(), feedback.clone(), notes.clone());
                            let tikety_hint = tikety_hint.clone();
                            let review_dir = if toggle { shots_dir.clone() } else { None };
                            // bez await: zapis, sygnał i czekanie na tiket nie wstrzymują strumienia zdarzeń
                            tokio::task::spawn_blocking(move || {
                                // tryb przełącznika: serwer odpowiada propozycjami, tiket powstaje dopiero po przyjęciu w przeglądzie
                                let sent = send_request_timed(&root, &c, &text, toggle, Some(czasy));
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
                                        // nic nie wisi na ekranie w trakcie czekania na tiket (to trwa 5–30 s, a user robi coś innego):
                                        // panel „Mów uwagę” znika, a po odpowiedzi serwera pojawia się jeden krótki komunikat
                                        notes.hide();
                                        let reply = await_reply(&root, &id, REPLY_EVERY, REPLY_TIMEOUT);
                                        // TASK-86.6: ile Deck czekał od zapisu prośby do odczytu odpowiedzi (Syncthing ×2 + cron + serwer)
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
                        tracing::warn!("fidbek: nie wysłany: {reason}");
                        notes.show(NoteKind::Error, format!("Nie wysłano: {reason}"), Some(NOTE_FINAL));
                        let feedback = feedback.clone();
                        tokio::task::spawn_blocking(move || {
                            feedback.err(&format!("Fidbek nie wysłany: {reason}"));
                        });
                    }
                    Outcome::None => {
                        // anulowany albo odrzucony start: zrzut nie ma już po co leżeć, panel znika
                        if flow.is_idle() {
                            if let Some(c) = ctx.take() {
                                c.discard();
                                notes.hide();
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
    /// L4, R4 Decka — domyślny skrót fidbeku na Decku (PC-006, TASK-88).
    const L4: u16 = 0x2c0;
    const R4: u16 = 0x2c1;
    /// L2, R2, View, Menu — domyślny skrót fidbeku zwykłych padów (`BTN_TL2`, `BTN_TR2`, `BTN_SELECT`, `BTN_START`).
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

    // ── mapa ──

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
        // `domyslnie` na poziomie pliku (dyktowanie) nie rusza fidbeku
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

    // ── przytrzymanie ──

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
        m.release(0x130); // inny przycisk nie rozbraja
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
            // samo View+Menu to dyktowanie, nie fidbek
            m.on_change(&press(VIEW, true, &[VIEW], dev), t0, || Some("konsole".into()));
            m.on_change(&press(MENU, true, &[VIEW, MENU], dev), t0, || Some("konsole".into()));
            assert_eq!(m.poll(t0), Poll::Idle, "{dev}: View+Menu nie uzbraja fidbeku");
            m.on_change(&press(MENU, false, &[VIEW], dev), t0, || None);
            m.on_change(&press(VIEW, false, &[], dev), t0, || None);
        }
        // Deck: L4 samo (przełączanie aplikacji w saltilo) nic nie robi, L4+R4 uzbraja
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
        // Deck: dawne skróty (L2+R2+View+Menu, L5+R5) już nie
        m.on_change(&press(MENU, true, &[R2, L2, VIEW, MENU], deck), t0, || None);
        assert_eq!(m.poll(t0), Poll::Idle, "Deck: L2+R2+View+Menu nie jest już skrótem");
        m.on_change(&press(MENU, false, &[], deck), t0, || None);
        m.on_change(&press(R5, true, &[L5, R5], deck), t0, || None);
        assert_eq!(m.poll(t0), Poll::Idle, "Deck: L5+R5 nie jest skrótem");
        m.on_change(&press(R5, false, &[], deck), t0, || None);
        // zwykły pad: R2, L2, View, Menu — uzbrojone dopiero z całą czwórką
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

    // ── cykl ──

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
        f.event(&state(RecordingState::Recording)); // zwykłe dyktowanie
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
        // start odrzucony (pełna kolejka): Recording nigdy nie przyszło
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

    // ── prośba ──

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
        // tytuł równy klasie nie powtarza się
        let c = make_ctx(&m, &info("audilo", "Audilo"), "x".into(), 7, None);
        assert_eq!(c.ekran, json!({"widok": "Audilo", "okno": "audilo"}));
        assert_eq!(c.app, "audilo");
        // bez tytułu i klasy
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
        // żadnych niedokończonych plików
        for dir in ["petoj", "fidbek"] {
            for e in std::fs::read_dir(root.join(".spektilo").join(dir)).unwrap() {
                assert!(!e.unwrap().file_name().to_string_lossy().ends_with(".part"));
            }
        }
        c.discard();
        assert!(!root.join("zrzut.png").exists(), "lokalny zrzut zdjęty z katalogu");
        assert!(root.join("zrzuty/9-deck-00ff00.png").is_file(), "zrzut w archiwum podglądu (TASK-86)");
        // znaczniki czasu kroków (TASK-86.6): prośba niesie czasy z Decka i czas zapisu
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
        // pusta lista albo brak propozycji = zwykły tiket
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
        // brak folderu .spektilo
        let e = send_request(&root, &c, "Uwaga do aplikacji.").unwrap_err();
        assert!(e.contains("brak folderu biblioteki"), "{e}");
        std::fs::create_dir_all(root.join(".spektilo")).unwrap();
        // za krótka uwaga: nic nie zapisane
        assert!(send_request(&root, &c, "ee").is_err());
        assert!(!root.join(".spektilo/petoj").exists());
        // bez zrzutu: sama prośba, bez pola `zrzut`
        send_request(&root, &c, "Uwaga do aplikacji.").unwrap();
        let req: Value =
            serde_json::from_slice(&std::fs::read(root.join(".spektilo/petoj/1-deck-000001.json")).unwrap()).unwrap();
        assert!(req.get("zrzut").is_none());
        assert!(!root.join(".spektilo/fidbek").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    // ── okno i skrót ──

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

    // ── przytrzymanie: start na hold, stop na puszczenie ──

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

    // ── odpowiedź serwera ──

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
        mk("zły id.json"); // id spoza dozwolonych znaków: usunięty, nie zwrócony
        std::fs::write(dir.join("fidbek-okno.json"), b"{}").unwrap(); // cudzy plik zostaje
        std::fs::create_dir(dir.join(format!("{SENT_MARKER_PREFIX}katalog"))).unwrap(); // katalog nie jest znacznikiem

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
        Notes(None).show(NoteKind::Ok, "nic", None); // bez panelu nie panikuje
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
        // L4/R4 przełączają aplikacje, A/B/≡ trafiałyby do aplikacji z fokusem — żaden nie steruje przeglądem
        for name in ["DECK_L4", "DECK_R4", "BTN_SOUTH", "BTN_EAST"] {
            if let Some(code) = btn_code(name) {
                assert_eq!(ReviewKey::from_press(code, false), None, "{name}");
                assert_eq!(ReviewKey::from_press(code, true), None, "{name}");
            }
        }
        // kody w tabeli przycisków zgadzają się ze stałymi
        assert_eq!(btn_code("DECK_L5"), Some(BACK_L5));
        assert_eq!(btn_code("DECK_R5"), Some(BACK_R5));
        assert_eq!(btn_code("BTN_C"), Some(PAD_L));
        assert_eq!(btn_code("BTN_Z"), Some(PAD_R));
        // 8BitDo: małe przyciski „L4/R4” sterują przeglądem tak samo jak L5/R5 na Decku
        assert_eq!(ReviewKey::from_press(PAD_R, false), Some(ReviewKey::Next));
        assert_eq!(ReviewKey::from_press(PAD_L, false), Some(ReviewKey::Toggle));
        assert_eq!(ReviewKey::from_press(PAD_R, true), Some(ReviewKey::Approve));
        assert_eq!(ReviewKey::from_press(PAD_L, true), Some(ReviewKey::Dismiss));
        // Y (część skrótu otwierającego) nie steruje przeglądem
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
        // akord L5+R5 (np. dalszy ciąg przytrzymania, które otworzyło przegląd) nie steruje listą
        p.press(BACK_L5, t0);
        p.press(BACK_R5, t0);
        assert_eq!(p.release(BACK_R5), None);
        assert_eq!(p.release(BACK_L5), None);
        assert_eq!(p.poll(t0 + REVIEW_LONG * 2), None);
        // inne przyciski są ignorowane
        p.press(0x130, t0);
        assert_eq!(p.release(0x130), None);
        // puszczenie przycisku, którego naciśnięcia nie widzieliśmy (trzymany od przed przeglądem)
        assert_eq!(p.release(BACK_R5), None);
        // po akordzie następne naciśnięcie znów działa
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
        assert_eq!(r.key(ReviewKey::Toggle), ReviewAct::Redraw); // odznacza B
        assert_eq!(r.view().cursor, 1);
        assert_eq!(r.key(ReviewKey::Next), ReviewAct::Redraw);
        assert_eq!(r.key(ReviewKey::Next), ReviewAct::Redraw); // wraca na A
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
        // następny przycisk zdejmuje komunikat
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
}
