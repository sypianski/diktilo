//! Backend pada (TASK-49): DualSense przez evdev + wbudowany kontroler Steam Decka przez
//! surowe raporty hidraw. Port klasy `Pads` i `load_buttons()` z
//! `~/aparati/steamdeck/diktilo-deck/diktilo.py`.
//!
//! - **DualSense** (USB/Bluetooth): urządzenia z `/proc/bus/input/devices`, których nazwa
//!   zawiera „DualSense”, „Wireless Controller” albo „8BitDo” (bez „Motion Sensors”/„Touchpad”);
//!   wątek na urządzenie czyta surowe `struct input_event` (jak [`super::evdev`]).
//! - **Kontroler Decka** (`28DE:1205`): Steam trzyma go dla siebie i evdev milczy, ale
//!   surowe raporty hidraw (64 B, ~250/s) może czytać równolegle każdy proces użytkownika.
//!   Urządzenie: `/sys/class/hidraw/hidraw*/device/uevent` z `28DE:00001205`, z trzech
//!   interfejsów USB tylko ostatni (`…:1.2`) nadaje stan przycisków.
//! - **Kombinacje**: skrót = wszystkie przyciski z listy wciśnięte naraz; odpala się w chwili
//!   wciśnięcia ostatniego brakującego, o ile wszystkie wciśnięto w ciągu [`CHORD_WINDOW`]
//!   (TASK-88: ≡ przytrzymane dla ściągawki + później View nie dyktuje).
//! - **Stuknięcie** (PC-020, TASK-93): na kontrolerze Decka dyktuje stuknięcie View (puszczenie < [`TAP_MAX`] bez
//!   innego przycisku), na zwykłym padzie Select + Start; domyślne osobno dla [`PadKind`].
//! - **Tryb per aplikacja** (TASK-88, PC-006): przy `hotkey_mode = "push_to_talk"` kombinacja w
//!   trybie `przelacznik` (wbudowany domyślny, View + ≡) wysyła [`HotkeyEvent::Tap`] — jedno
//!   naciśnięcie zaczyna, drugie kończy — a w trybie `trzymaj` (nieużywanym przez wbudowane
//!   domyślne; wybierany w `przyciski.json`) nagrywa, dopóki jest wciśnięta. `hotkey_mode = "toggle"` przełącza każdą kombinację ([`PadToggle`]).
//! - **Per aplikacja**: `~/.config/diktilo/przyciski.json` w formacie starego klienta
//!   (`{"domyslnie": [...], "aplikacje": {"konsole": [...]}, "tryb": {"domyslnie": "przelacznik",
//!   "aplikacje": {"konsole": "trzymaj"}}}`), klucz = klasa okna z fokusem ([`crate::focus`]);
//!   pusta lista wyłącza pada w tej aplikacji.
//! - **Hotplug**: co [`RESCAN_INTERVAL`] ponowne wykrycie (pad Bluetooth połączony później,
//!   odłączenie i powrót).
//!
//! Bez `EVIOCGRAB` i bez blokad: stara usługa Python (`diktilo.service`) może czytać te same
//! urządzenia równolegle. Wymaga prawa odczytu: na SteamOS ACL (`uaccess`) dla usera `deck`
//! z reguł udev Steama, poza Deckiem grupa `input` (evdev) / reguła udev (hidraw).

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

/// Nazwy przycisków → kody. Te same nazwy dla obu padów według POŁOŻENIA przycisku
/// (BTN_NORTH = △ na DualSense = Y na Decku, BTN_WEST = □ = X). Kody 304–318 jak w
/// `input-event-codes.h`; tylne łopatki Decka dostały własne numery (DualSense ich nie ma).
pub const BTN: &[(&str, u16)] = &[
    ("BTN_SOUTH", 304),  // ✕ / A
    ("BTN_EAST", 305),   // ○ / B
    ("BTN_NORTH", 307),  // △ / Y
    ("BTN_WEST", 308),   // □ / X
    ("BTN_TL", 310),     // L1 / L
    ("BTN_TR", 311),     // R1 / R
    ("BTN_TL2", 312),    // L2 (cyfrowo)
    ("BTN_TR2", 313),    // R2 (cyfrowo)
    ("BTN_SELECT", 314), // Create / View (⧉)
    ("BTN_START", 315),  // Options / Menu (☰)
    ("BTN_MODE", 316),   // PS / Steam
    ("BTN_THUMBL", 317), // L3 (wciśnięcie lewej gałki)
    ("BTN_THUMBR", 318), // R3 (wciśnięcie prawej gałki)
    ("BTN_C", 0x132),    // 8BitDo Ultimate 2C: lewy z dwóch małych przycisków pod palcami wskazującymi („L4”)
    ("BTN_Z", 0x135),    // 8BitDo Ultimate 2C: prawy („R4”); ten pad nie ma tylnych łopatek
    ("DECK_L4", 0x2c0),  // tylna łopatka lewa górna
    ("DECK_R4", 0x2c1),  // tylna łopatka prawa górna
    ("DECK_L5", 0x2c2),  // tylna łopatka lewa dolna
    ("DECK_R5", 0x2c3),  // tylna łopatka prawa dolna
];

/// R2 (`BTN_TR2`): modyfikator skrótu fidbeku L2+R2+View+Menu — przy trzymanym R2 dyktowanie się nie domyka
/// (View+Menu to domyślne dyktowanie, także w Konsole i Herdr; R2 nie ma w żadnym zestawie dyktowania).
pub const FIDBEK_MODIFIER: u16 = 313;

/// Kod przycisku po nazwie (`"BTN_NORTH"` → 307); nieznana nazwa → `None`.
pub fn btn_code(name: &str) -> Option<u16> {
    BTN.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

/// Nazwa przycisku po kodzie (do logów i `pad_probe`).
pub fn btn_name(code: u16) -> Option<&'static str> {
    BTN.iter().find(|(_, c)| *c == code).map(|(n, _)| *n)
}

/// Podciągi nazwy evdev, po których rozpoznajemy pady: DualSense, DS4 („Wireless Controller”)
/// i 8BitDo (zewnętrzny pad użytkownika, jak `PAD_NAMES` w `diktilo.py`).
pub const PAD_NAMES: &[&str] = &["DualSense", "Wireless Controller", "8BitDo"];
/// Pomijane podurządzenia DualSense (żyroskop, panel dotykowy — nie mają przycisków).
pub const PAD_SKIP: &[&str] = &["Motion Sensors", "Touchpad"];

/// Identyfikator HID kontrolera Decka w `uevent` (`HID_ID=0003:000028DE:00001205`):
/// vendor Valve `28DE`, produkt `1205` (Steam Deck).
pub const DECK_HID: &str = "28DE:00001205";
/// Interfejs USB, który nadaje raporty stanu (trzeci z trzech: `…:1.0`, `…:1.1`, `…:1.2`).
pub const DECK_INTERFACE_SUFFIX: &str = ":1.2";
/// Katalog klas hidraw w sysfs.
pub const SYS_HIDRAW: &str = "/sys/class/hidraw";
/// Długość raportu wejściowego kontrolera Decka.
pub const DECK_REPORT_LEN: usize = 64;
/// Nagłówek raportu stanu: bajt 0 = 0x01 (typ), bajt 1 = 0x00, bajt 2 = 0x09
/// (`ID_CONTROLLER_DECK_STATE` w sterowniku jądra `hid-steam`).
pub const DECK_REPORT_HEADER: [u8; 3] = [0x01, 0x00, 0x09];
/// Bajty 8..14 raportu niosą bitmapę przycisków (porównujemy je, by pominąć raporty bez zmian).
pub const DECK_BUTTONS_RANGE: std::ops::Range<usize> = 8..14;

/// (bajt raportu, bit, przycisk) — układ jak w `hid-steam` (`steam_do_deck_input_event`).
/// Y/X nazwane według położenia, żeby zgadzały się z △/□ DualSense.
pub const DECK_BITS: &[(usize, u8, &str)] = &[
    // bajt 8: spusty i przyciski twarzowe
    (8, 0, "BTN_TR2"),   // R2 wciśnięty do końca
    (8, 1, "BTN_TL2"),   // L2 wciśnięty do końca
    (8, 2, "BTN_TR"),    // R1
    (8, 3, "BTN_TL"),    // L1
    (8, 4, "BTN_NORTH"), // Y (góra)
    (8, 5, "BTN_EAST"),  // B (prawo)
    (8, 6, "BTN_WEST"),  // X (lewo)
    (8, 7, "BTN_SOUTH"), // A (dół)
    // bajt 9: (bity 0–3 = d-pad, pomijane) View, Menu, lewa dolna łopatka
    (9, 4, "BTN_SELECT"), // View (⧉)
    (9, 6, "BTN_START"),  // Menu (☰)
    (9, 7, "DECK_L5"),    // tylna łopatka L5
    // bajt 10: prawa dolna łopatka, L3
    (10, 0, "DECK_R5"),    // tylna łopatka R5
    (10, 6, "BTN_THUMBL"), // L3 — wciśnięcie lewej gałki
    // bajt 11: R3
    (11, 2, "BTN_THUMBR"), // R3 — wciśnięcie prawej gałki
    // bajt 13: górne łopatki
    (13, 1, "DECK_L4"), // tylna łopatka L4
    (13, 2, "DECK_R4"), // tylna łopatka R4
];

/// Co ile sekund szukać nowych/odłączonych padów (jak w Pythonie).
pub const RESCAN_INTERVAL: Duration = Duration::from_secs(3);

/// Okno akordu (TASK-88): kombinacja z dwóch i więcej przycisków odpala się tylko wtedy, gdy WSZYSTKIE
/// jej przyciski wciśnięto w ciągu tego czasu. Na Decku przytrzymane ≡ (> 400 ms, układ Steam Input
/// wysyła F1) otwiera ściągawkę skrótów — View dociśnięte do już trzymanego ≡ nie może wtedy zaczynać
/// dyktowania. 200 ms: wygodnie dla dwóch kciuków, a z zapasem poniżej progu przytrzymania 400 ms.
pub const CHORD_WINDOW: Duration = Duration::from_millis(200);

/// Najdłuższe stuknięcie (PC-020 w repo steamdeck): View puszczone wcześniej niż po tylu ms to stuknięcie =
/// dyktowanie; dłużej to przytrzymanie, które w układzie Steam Input otwiera ściągawkę skrótów (PC-016). Ten sam
/// próg co `LONG_S` w frapo (`~/utensili/konsoleto/konsole-deck/frapo/frapo.py`).
pub const TAP_MAX: Duration = Duration::from_millis(400);

/// Podpowiedź przy braku uprawnień do urządzeń pada.
pub const PAD_PERMISSION_HINT: &str = "brak prawa odczytu urządzenia pada. Na Steam Decku \
(SteamOS) reguły udev Steama nadają ACL (uaccess) dla usera deck zalogowanego w sesji — \
sprawdź `getfacl /dev/hidrawN` / `getfacl /dev/input/eventN` i uruchom diktilo w sesji \
użytkownika (nie przez ssh/su). Poza Deckiem: DualSense przez evdev wymaga grupy input \
(`sudo usermod -aG input $USER`, potem ponowne zalogowanie), hidraw — reguły udev z \
TAG+=\"uaccess\"";

// ── przyciski.json ───────────────────────────────────────────────────────────

/// Domyślna ścieżka pliku przycisków: `~/.config/diktilo/przyciski.json`.
pub fn default_buttons_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("diktilo").join("przyciski.json"))
}

#[derive(Debug, Deserialize)]
struct ButtonsFile {
    domyslnie: Option<PerKindFile<Vec<String>>>,
    aplikacje: Option<HashMap<String, Vec<String>>>,
    tryb: Option<ModesFile>,
}

/// Sekcja `tryb` w `przyciski.json` (TASK-88): `{"domyslnie": "przelacznik", "aplikacje": {"konsole": "trzymaj"}}`;
/// od PC-020 `domyslnie` także `{"deck": "stukniecie", "pad": "przelacznik"}`.
#[derive(Debug, Deserialize)]
struct ModesFile {
    domyslnie: Option<PerKindFile<String>>,
    aplikacje: Option<HashMap<String, String>>,
}

/// Wartość dla wszystkich padów albo osobno dla kontrolera Decka i zwykłych padów (jak w sekcji `fidbek`).
/// Brak klucza w obiekcie = wartość wbudowana dla tego rodzaju.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum PerKindFile<T> {
    Both(T),
    Kinds { deck: Option<T>, pad: Option<T> },
}

impl<T> PerKindFile<T> {
    /// (Deck, zwykły pad).
    fn split(&self) -> (Option<&T>, Option<&T>) {
        match self {
            Self::Both(v) => (Some(v), Some(v)),
            Self::Kinds { deck, pad } => (deck.as_ref(), pad.as_ref()),
        }
    }
}

/// Rodzaj urządzenia: wbudowany kontroler Decka (hidraw) albo zwykły pad (evdev).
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

/// Jak kombinacja steruje nagraniem, gdy `hotkey_mode = "push_to_talk"` (TASK-88, PC-006).
/// Przy `hotkey_mode = "toggle"` każda kombinacja przełącza i tryb per aplikacja nie ma znaczenia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadMode {
    /// `"trzymaj"`: nagrywa, dopóki kombinacja jest wciśnięta (wbudowane domyślne nie używają go nigdzie;
    /// wybierany w `przyciski.json`).
    Hold,
    /// `"przelacznik"`: pierwsze naciśnięcie zaczyna, drugie kończy (Select + Start na zwykłym padzie).
    Toggle,
    /// `"stukniecie"` (PC-020): przełącznik odpalany przy PUSZCZENIU jednego przycisku, gdy był trzymany krócej niż
    /// [`TAP_MAX`] i bez żadnego innego przycisku (stuknięcie View na Decku). Przytrzymanie (ściągawka) i akord
    /// (View + ≡, w dowolnej kolejności) nic nie robią. Kombinacja z kilku przycisków w tym trybie działa jak
    /// [`PadMode::Toggle`]. Zwykła lista w `domyslnie` (format sprzed PC-020) wyłącza stuknięcie na Decku (tryb jak
    /// na padzie), więc stary plik z `"domyslnie": ["BTN_SELECT", "BTN_START"]` dyktuje dalej na akordzie.
    Tap,
}

impl PadMode {
    /// `"trzymaj"` / `"przelacznik"` (także `"przełącznik"`) / `"stukniecie"` (także `"stuknięcie"`); inne → `None`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "trzymaj" => Some(Self::Hold),
            "przelacznik" | "przełącznik" => Some(Self::Toggle),
            "stukniecie" | "stuknięcie" => Some(Self::Tap),
            _ => None,
        }
    }
}

/// Zestawy przycisków: domyślny + per klasa okna (klucze małymi literami), oraz tryb
/// (przytrzymanie / przełącznik / stuknięcie) domyślny i per klasa okna.
///
/// Domyślne są osobno dla kontrolera Decka (`deck_*`) i zwykłych padów (`default`, `default_mode`), bo od PC-020
/// Deck dyktuje stuknięciem View, a zwykłe pady zostają na Select + Start (ich układy Steam Input mają stuknięcie
/// Select, np. Esc w Konsole). Wpisy `apps` i `modes` dotyczą obu rodzajów.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ButtonMap {
    /// Kombinacja domyślna zwykłych padów (evdev).
    pub default: BTreeSet<u16>,
    /// Kombinacja domyślna kontrolera Decka (hidraw).
    pub deck_default: BTreeSet<u16>,
    pub apps: HashMap<String, BTreeSet<u16>>,
    /// Tryb kombinacji domyślnej i aplikacji bez wpisu w `modes` na zwykłym padzie; `None` = jak `hotkey_mode`
    /// (w `push_to_talk`: przytrzymanie, jak przed TASK-88).
    pub default_mode: Option<PadMode>,
    /// Jak `default_mode`, dla kontrolera Decka.
    pub deck_default_mode: Option<PadMode>,
    pub modes: HashMap<String, PadMode>,
}

fn codes<S: AsRef<str>>(names: &[S]) -> BTreeSet<u16> {
    names.iter().filter_map(|n| btn_code(n.as_ref())).collect()
}

impl Default for ButtonMap {
    /// Wbudowane domyślne (PC-020, 2026-11-28): na kontrolerze Decka **stuknięcie View** (`BTN_SELECT`, tryb
    /// [`PadMode::Tap`]); na zwykłym padzie **Select + Start** jako przełącznik. Akord View + ≡ na Decku nic nie robi
    /// (rezerwa globalna, konstytucja UI §9). Do PC-020 (TASK-88, PC-006): **View + ≡** (`BTN_SELECT`+`BTN_START`)
    /// wszędzie jako **przełącznik**, także w Konsole i Herdr (od 2026-11-27;
    /// wcześniej dyktowały tam na L2 — najpierw z przytrzymaniem, od 0.2.46 z przełącznikiem; L2 jest teraz wolne, a
    /// `przyciski.json` ze starym wpisem `konsole: [BTN_TL2]` ten wpis nadal wygrywa, więc trzeba go usunąć); mpv wyłączone (Ludilo/Spektilo/Kinetoskopo
    /// mają własny „komentarz głosowy”); własne okno `diktilo-okno` wyłączone (nagrywa przyciskiem
    /// przez most `ctl`). Do TASK-88 było tu L3+R3 i △ w Konsoli z dawnego `diktilo.py`.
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

/// Maksymalny rozmiar `przyciski.json` (patrz [`ButtonMap::load`]).
pub const MAX_BUTTONS_FILE_BYTES: u64 = 1024 * 1024;

impl ButtonMap {
    /// Parsuje `przyciski.json` i nakłada na wbudowane domyślne jak Python:
    /// `domyslnie` zastępuje domyślny zestaw, `aplikacje` dopisuje/nadpisuje wpisy.
    /// Nieznane nazwy przycisków są pomijane.
    pub fn from_json(text: &str) -> std::result::Result<Self, String> {
        // Bez `e.to_string()`: komunikat serde zawiera fragmenty wartości z pliku, a błąd trafia
        // do logu — `pad_buttons_file` może wskazywać cudzy plik (F6, TASK-57).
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
            // zwykła lista (format sprzed PC-020) = jedna kombinacja dla wszystkich padów i jeden tryb, jak dawniej;
            // stuknięcie na Decku daje dopiero wbudowane domyślne albo forma {"deck": …, "pad": …}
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
            // nieznana wartość jest pomijana (jak nieznane nazwy przycisków), a nie psuje całego pliku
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

    /// PC-020: akord View + ≡ na Decku jest w rezerwie globalnej (konstytucja UI §9), a dyktowanie przeszło na
    /// stuknięcie View. Plik, który nadal wpisuje Deckowi View + ≡, działa jak dawniej, ale log podpowiada migrację.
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

    /// Tryb kombinacji dla klasy okna na zwykłym padzie: wpis aplikacji → tryb domyślny → `None` (jak `hotkey_mode`).
    pub fn mode_for(&self, class: Option<&str>) -> Option<PadMode> {
        self.mode_for_kind(class, PadKind::Pad)
    }

    /// Jak [`Self::mode_for`], dla danego rodzaju urządzenia.
    pub fn mode_for_kind(&self, class: Option<&str>, kind: PadKind) -> Option<PadMode> {
        let default = match kind {
            PadKind::Deck => self.deck_default_mode,
            PadKind::Pad => self.default_mode,
        };
        class
            .and_then(|c| self.modes.get(&c.to_lowercase()).copied())
            .or(default)
    }

    /// Wczytuje plik; brak pliku → domyślne bez komunikatu, nieczytelny/błędny JSON →
    /// domyślne + ostrzeżenie w logu (nigdy błąd — pad ma działać).
    ///
    /// Tylko zwykły plik ≤ [`MAX_BUTTONS_FILE_BYTES`]: `pad_buttons_file` jest edytowalne
    /// z GUI, a `/dev/zero` (nieskończony odczyt → brak pamięci) albo FIFO (`open` blokuje
    /// wątek pada na zawsze) nie mogą unieruchomić demona.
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

    /// Zestaw dla klasy okna na zwykłym padzie (`None`/nieznana klasa → domyślny).
    pub fn combo_for(&self, class: Option<&str>) -> &BTreeSet<u16> {
        self.combo_for_kind(class, PadKind::Pad)
    }

    /// Jak [`Self::combo_for`], dla danego rodzaju urządzenia (wpis aplikacji dotyczy obu).
    pub fn combo_for_kind(&self, class: Option<&str>, kind: PadKind) -> &BTreeSet<u16> {
        let default = match kind {
            PadKind::Deck => &self.deck_default,
            PadKind::Pad => &self.default,
        };
        class
            .and_then(|c| self.apps.get(&c.to_lowercase()))
            .unwrap_or(default)
    }

    /// Czy dla tej klasy okna i rodzaju urządzenia dyktowanie idzie stuknięciem jednego przycisku (zwraca ten
    /// przycisk): tryb [`PadMode::Tap`] i kombinacja z dokładnie jednego przycisku.
    pub fn tap_button(&self, class: Option<&str>, kind: PadKind) -> Option<u16> {
        let combo = self.combo_for_kind(class, kind);
        (combo.len() == 1 && self.mode_for_kind(class, kind) == Some(PadMode::Tap))
            .then(|| *combo.iter().next().unwrap())
    }

    /// Wszystkie przyciski występujące w jakimkolwiek zestawie — tylko ich wciśnięcie
    /// warto sprawdzać (pytanie o fokus kosztuje dwa podprocesy).
    pub fn candidates(&self) -> BTreeSet<u16> {
        self.apps
            .values()
            .flatten()
            .chain(&self.default)
            .chain(&self.deck_default)
            .copied()
            .collect()
    }

    /// Czy wciśnięcie `code` (przy wciśniętych `down`, łącznie z `code`) domyka kombinację
    /// aplikacji `class` na zwykłym padzie. Pusty zestaw = pad wyłączony w tej aplikacji.
    ///
    /// Trzymane [`FIDBEK_MODIFIER`] (R2), którego nie ma w zestawie, blokuje dyktowanie: skrót fidbeku to L2+R2+View+Menu,
    /// więc View+Menu domknięte przy trzymanym R2 należy do fidbeku, nie do nagrywania tekstu.
    pub fn closes(&self, code: u16, down: &BTreeSet<u16>, class: Option<&str>) -> bool {
        self.closes_kind(code, down, class, PadKind::Pad)
    }

    /// Jak [`Self::closes`], dla danego rodzaju urządzenia.
    pub fn closes_kind(&self, code: u16, down: &BTreeSet<u16>, class: Option<&str>, kind: PadKind) -> bool {
        let combo = self.combo_for_kind(class, kind);
        if combo.is_empty() || !combo.contains(&code) || !combo.is_subset(down) {
            return false;
        }
        !(down.contains(&FIDBEK_MODIFIER) && !combo.contains(&FIDBEK_MODIFIER))
    }
}

// ── toggle → zdarzenia maszyny ───────────────────────────────────────────────

/// Tłumaczy kolejne domknięte kombinacje (toggle: start, stop, start…) na zdarzenia
/// [`super::PttMachine`] tak, by działało to w obu trybach `hotkey_mode`:
/// - `push_to_talk`: „wirtualnie trzymany klawisz” — 1. kombinacja = `Pressed`,
///   2. = `Released` (maszyna kończy po debounce);
/// - `toggle`: każda kombinacja = `Pressed` + `Released` (maszyna przełącza na `Pressed`).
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

/// Wciśnięcie przycisku pada: `code` właśnie wciśnięty, `down` = wszystkie wciśnięte na
/// tym urządzeniu (łącznie z `code`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PadPress {
    pub device: PathBuf,
    pub code: u16,
    /// `true` = wciśnięcie, `false` = puszczenie (potrzebne do „przytrzymaj i mów”).
    pub pressed: bool,
    /// Wciśnięte przyciski PO tej zmianie.
    pub down: BTreeSet<u16>,
    /// Chwila odczytu z urządzenia (okno akordu liczy się od niej, nie od dopasowania, które może
    /// czekać na zapytanie o fokus).
    pub at: std::time::Instant,
    /// Kontroler Decka czy zwykły pad (inne kombinacje domyślne, PC-020).
    pub kind: PadKind,
}

/// Trwające (jeszcze nierozstrzygnięte) stuknięcie przycisku dyktowania (PC-020).
#[derive(Debug, Clone)]
struct PendingTap {
    code: u16,
    kind: PadKind,
    at: std::time::Instant,
    /// Inny przycisk był wciśnięty razem z nim (w dowolnej kolejności): akord, nie stuknięcie.
    used: bool,
}

/// Dopasowanie wciśnięć do zestawu aplikacji z fokusem + toggle.
#[derive(Debug, Clone)]
pub struct PadMatcher {
    map: ButtonMap,
    candidates: BTreeSet<u16>,
    toggle: PadToggle,
    mode: HotkeyMode,
    /// Prawdziwe „przytrzymaj i mów” w trybie `push_to_talk`: kombinacja wciśnięta = nagrywanie,
    /// puszczenie któregokolwiek jej przycisku = koniec (jak w `diktilo.py`). Bez tego (domyślnie)
    /// kolejne kombinacje przełączają start/stop.
    hold: bool,
    /// Kombinacja, która trwa (tylko w trybie `hold`).
    holding: Option<BTreeSet<u16>>,
    /// Chwila wciśnięcia każdego trzymanego przycisku z jakiegoś zestawu (okno akordu, [`CHORD_WINDOW`]).
    pressed_at: HashMap<u16, std::time::Instant>,
    window: Duration,
    /// Kombinacja przełącznika, która już odpaliła i wciąż jest trzymana: drugi przycisk z tego samego
    /// raportu hidraw (View i ≡ w jednym raporcie = dwa „świeże” wciśnięcia z pełnym stanem) nie może
    /// przełączyć drugi raz. Zwalnia ją puszczenie któregokolwiek jej przycisku.
    tapped: Option<BTreeSet<u16>>,
    /// Przycisk trybu [`PadMode::Tap`] wciśnięty i jeszcze nie puszczony.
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

    /// Zmienia próg stuknięcia (testy).
    pub fn with_tap_max(mut self, tap_max: Duration) -> Self {
        self.tap_max = tap_max;
        self
    }

    /// Zmienia okno akordu (testy, `pad_probe`).
    pub fn with_chord_window(mut self, window: Duration) -> Self {
        self.window = window;
        self
    }

    pub fn map(&self) -> &ButtonMap {
        &self.map
    }

    /// Włącza „przytrzymaj i mów” (dotyczy tylko `push_to_talk`).
    pub fn with_hold(mut self, hold: bool) -> Self {
        self.hold = hold;
        self
    }

    fn holds(&self) -> bool {
        self.hold && self.mode == HotkeyMode::PushToTalk
    }

    /// Puszczenie przycisku: kończy trwającą kombinację (tylko w trybie `hold`). Bez czasu puszczenia, więc nie
    /// rozstrzyga stuknięcia (trwające stuknięcie tego przycisku przepada) — demon woła [`Self::on_release_at`].
    pub fn on_release(&mut self, code: u16) -> Vec<HotkeyEvent> {
        if self.pending_tap.as_ref().is_some_and(|t| t.code == code) {
            self.pending_tap = None;
        }
        self.release_combo(code)
    }

    /// Puszczenie przycisku w chwili `now` z urządzenia `kind`. Stuknięcie (PC-020) odpala tutaj: przycisk trybu
    /// [`PadMode::Tap`] puszczony krócej niż [`TAP_MAX`] po wciśnięciu i bez innego przycisku w międzyczasie.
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

    /// Przełączenie z kombinacji/stuknięcia: `Tap` przy `push_to_talk` w trybie przełącznika, inaczej [`PadToggle`].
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

    /// `focus` jest wołane (leniwie) tylko dla przycisku z jakiegoś zestawu. Czas wciśnięcia = teraz.
    pub fn on_press(
        &mut self,
        code: u16,
        down: &BTreeSet<u16>,
        focus: impl FnOnce() -> Option<String>,
    ) -> Vec<HotkeyEvent> {
        self.on_press_at(code, down, std::time::Instant::now(), focus)
    }

    /// Jak [`Self::on_press`], z jawnym czasem wciśnięcia (testy okna akordu), dla zwykłego pada.
    pub fn on_press_at(
        &mut self,
        code: u16,
        down: &BTreeSet<u16>,
        now: std::time::Instant,
        focus: impl FnOnce() -> Option<String>,
    ) -> Vec<HotkeyEvent> {
        self.on_press_from(PadKind::Pad, code, down, now, focus)
    }

    /// Wciśnięcie z urządzenia `kind` w chwili `now`.
    ///
    /// Kombinacja w trybie przełącznika ([`PadMode::Toggle`] przy `push_to_talk`) daje
    /// [`HotkeyEvent::Tap`]; w trybie przytrzymania — `Pressed` teraz i `Released` przy puszczeniu; w trybie
    /// stuknięcia ([`PadMode::Tap`], jeden przycisk) nic teraz — rozstrzyga puszczenie ([`Self::on_release_at`]).
    pub fn on_press_from(
        &mut self,
        kind: PadKind,
        code: u16,
        down: &BTreeSet<u16>,
        now: std::time::Instant,
        focus: impl FnOnce() -> Option<String>,
    ) -> Vec<HotkeyEvent> {
        // puszczenia, których wywołujący nie zgłosił (`on_release`), widać po stanie `down`
        if self.tapped.as_ref().is_some_and(|t| !t.is_subset(down)) {
            self.tapped = None;
        }
        // stuknięcie: każdy inny przycisk wciśnięty w trakcie (z tego samego urządzenia) zużywa je — akord View + ≡
        // w dowolnej kolejności nic nie robi; puszczenie zgubione (przycisku już nie ma w `down`) je kasuje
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
        // przyciski puszczone bez zdarzenia (zgubiony raport) nie mogą liczyć się do akordu
        self.pressed_at.retain(|c, _| down.contains(c));
        // trzymany przycisk bez odnotowanego wciśnięcia przyszedł w tym samym raporcie hidraw
        // (View i ≡ razem: pierwsze zdarzenie ma już pełny stan) — jego wciśnięcie to „teraz”
        for c in down.intersection(&self.candidates) {
            self.pressed_at.entry(*c).or_insert(now);
        }
        let class = focus();
        if self.map.tap_button(class.as_deref(), kind) == Some(code) {
            // inny przycisk już trzymany (także z tego samego raportu hidraw) = akord od początku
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
        // tryb stuknięcia z kombinacją wielu przycisków działa jak przełącznik (stary plik z View + ≡)
        let tap = self.mode == HotkeyMode::PushToTalk
            && matches!(
                self.map.mode_for_kind(class.as_deref(), kind),
                Some(PadMode::Toggle | PadMode::Tap)
            );
        if self.holds() && !tap {
            if self.holding.is_some() {
                return Vec::new(); // kombinacja już trwa
            }
            tracing::info!(class = class.as_deref().unwrap_or("?"), "pad: kombinacja (trzymaj)");
            self.holding = Some(combo);
            return vec![HotkeyEvent::Pressed];
        }
        if self.tapped.as_ref() == Some(&combo) {
            return Vec::new(); // ta sama kombinacja wciąż trzymana (np. drugi przycisk z tego samego raportu)
        }
        tracing::info!(class = class.as_deref().unwrap_or("?"), "pad: kombinacja (przełącz)");
        self.tapped = Some(combo);
        self.fire_toggle(tap)
    }

    /// Czy wszystkie przyciski kombinacji (≥ 2) wciśnięto w ciągu [`CHORD_WINDOW`] do `now`.
    fn within_window(&self, combo: &BTreeSet<u16>, now: std::time::Instant) -> bool {
        combo.len() < 2
            || combo.iter().all(|c| {
                self.pressed_at
                    .get(c)
                    .is_some_and(|t| now.saturating_duration_since(*t) <= self.window)
            })
    }
}

// ── parsery ──────────────────────────────────────────────────────────────────

/// Stan przycisków DualSense z evdev (zbiór wciśniętych kodów EV_KEY).
#[derive(Debug, Clone, Default)]
pub struct EvdevPadState {
    down: BTreeSet<u16>,
}

impl EvdevPadState {
    /// value 1 = wciśnięcie (zwraca kod + stan), 0 = puszczenie, 2 (auto-repeat) pomijane.
    pub fn feed(&mut self, ev: InputEvent) -> Option<(u16, BTreeSet<u16>)> {
        self.feed_change(ev)
            .filter(|(_, pressed, _)| *pressed)
            .map(|(code, _, down)| (code, down))
    }

    /// Jak [`Self::feed`], ale także puszczenia: `(kod, wciśnięty?, stan po zmianie)`.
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

    /// Bufor wielu rekordów `struct input_event` (niepełna końcówka pomijana).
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

/// Bajty przycisków (8..14) z raportu stanu Decka; `None` dla innych raportów.
pub fn deck_report_buttons(report: &[u8]) -> Option<[u8; 6]> {
    if report.len() < DECK_BUTTONS_RANGE.end || report[..3] != DECK_REPORT_HEADER {
        return None;
    }
    report[DECK_BUTTONS_RANGE].try_into().ok()
}

/// Kody wciśniętych przycisków z bajtów 8..14 raportu (wg [`DECK_BITS`]).
pub fn deck_buttons_down(raw: &[u8; 6]) -> BTreeSet<u16> {
    DECK_BITS
        .iter()
        .filter(|(byte, bit, _)| raw[byte - DECK_BUTTONS_RANGE.start] >> bit & 1 == 1)
        .filter_map(|(_, _, name)| btn_code(name))
        .collect()
}

/// Stan kontrolera Decka z kolejnych raportów hidraw.
#[derive(Debug, Clone, Default)]
pub struct DeckState {
    last: Option<[u8; 6]>,
    down: BTreeSet<u16>,
}

impl DeckState {
    /// Bufor z jednym lub wieloma raportami po [`DECK_REPORT_LEN`] B. Zwraca świeżo wciśnięte
    /// przyciski (każdy z pełnym stanem). Raporty bez zmian w bajtach przycisków są pomijane;
    /// przyciski trzymane w chwili pierwszego raportu liczą się jako świeżo wciśnięte.
    pub fn feed(&mut self, data: &[u8]) -> Vec<(u16, BTreeSet<u16>)> {
        self.feed_changes(data)
            .into_iter()
            .filter(|(_, pressed, _)| *pressed)
            .map(|(code, _, down)| (code, down))
            .collect()
    }

    /// Jak [`Self::feed`], ale także puszczenia: `(kod, wciśnięty?, stan po zmianie)`.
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

// ── wykrywanie ───────────────────────────────────────────────────────────────

/// Wykryte urządzenie pada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PadDevice {
    /// DualSense (lub inny pad o pasującej nazwie) przez evdev.
    Evdev(InputDevice),
    /// Wbudowany kontroler Decka przez hidraw (`/dev/hidrawN`).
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

/// Pady evdev z treści `/proc/bus/input/devices` (po nazwie, bez podurządzeń ruchu/dotyku).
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

/// Kontroler Decka w katalogu klas hidraw (`/sys/class/hidraw` albo atrapa w testach):
/// `hidrawN/device/uevent` zawiera [`DECK_HID`], a katalog nadrzędny rzeczywistej ścieżki
/// `hidrawN/device` (interfejs USB) kończy się na [`DECK_INTERFACE_SUFFIX`].
/// Zwraca `/dev/hidrawN`.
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

/// Wszystkie pady: evdev z `proc_devices` + kontroler Decka z `hidraw_class`.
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

/// Wykrywanie na prawdziwym systemie (`/proc/bus/input/devices`, `/sys/class/hidraw`).
pub fn detect() -> Vec<PadDevice> {
    let text = std::fs::read_to_string(PROC_DEVICES).unwrap_or_default();
    detect_in(&text, Path::new(SYS_HIDRAW))
}

/// Otwiera urządzenie do odczytu (bez `O_EXCL`/`EVIOCGRAB`); odmowa → błąd z podpowiedzią.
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

/// Zostawia urządzenia, które da się otworzyć. Gdy wykryto pady, ale do żadnego nie ma
/// prawa odczytu → `Io(PermissionDenied)` z [`PAD_PERMISSION_HINT`]. Pusta lista → `Ok`
/// (pad Bluetooth może dołączyć później — hotplug).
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

/// Wątek czytający jedno urządzenie; wysyła [`PadPress`] dla każdego świeżego wciśnięcia.
/// Kończy się przy błędzie odczytu (odłączenie), zamkniętym odbiorcy albo `stop`
/// (sprawdzane po każdym odczycie; hidraw nadaje ~250 raportów/s). `on_exit` jest wołane
/// zawsze przy wyjściu (zwolnienie miejsca do ponownego wykrycia).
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
            let send = |code: u16, pressed: bool, down: BTreeSet<u16>| {
                tx.send(PadPress {
                    device: path.clone(),
                    code,
                    pressed,
                    down,
                    at: std::time::Instant::now(),
                    kind,
                })
                .is_ok()
            };
            match dev {
                PadDevice::Evdev(_) => {
                    let mut st = EvdevPadState::default();
                    let mut buf = vec![0u8; INPUT_EVENT_SIZE];
                    loop {
                        if let Err(e) = file.read_exact(&mut buf) {
                            tracing::info!(path = %path.display(), %e, "pad odłączony");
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

/// Ustawienia backendu pada.
#[derive(Debug, Clone)]
pub struct PadOptions {
    /// Tryb maszyny skrótu (`hotkey_mode`) — wpływa na kształt zdarzeń ([`PadToggle`]).
    pub mode: HotkeyMode,
    /// Plik przycisków; `None` = [`default_buttons_path`].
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

/// Backend skrótu z pada (`hotkey_backend = "pad"`). `HotkeySpec` jest ignorowany —
/// przyciski pochodzą z `przyciski.json`.
pub struct PadBackend {
    map: ButtonMap,
    mode: HotkeyMode,
    devices: Vec<PadDevice>,
    focus: FocusFn,
    detect: Arc<dyn Fn() -> Vec<PadDevice> + Send + Sync>,
}

impl PadBackend {
    /// Wczytuje przyciski, wykrywa pady i sprawdza uprawnienia (patrz [`check_readable`]).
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

    /// Backend na jawnych urządzeniach (testy z FIFO / plikami); bez hotplugu, fokus
    /// wstrzyknięty.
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

/// Ustawia flagę zatrzymania wątków czytających, gdy task backendu zostanie przerwany.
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

            // Dopasowanie w osobnym wątku: pytanie o fokus to podprocesy (do 2 × 3 s).
            let mut matcher = PadMatcher::new(self.map, self.mode).with_hold(true);
            let focus = self.focus;
            std::thread::Builder::new()
                .name("pad-matcher".into())
                .spawn(move || {
                    while let Ok(p) = press_rx.recv() {
                        tracing::debug!(
                            button = btn_name(p.code).unwrap_or("?"),
                            code = p.code,
                            pressed = p.pressed,
                            "pad: zmiana przycisku"
                        );
                        let events = if p.pressed {
                            matcher.on_press_from(p.kind, p.code, &p.down, p.at, || focus())
                        } else {
                            matcher.on_release_at(p.code, p.at, p.kind)
                        };
                        for ev in events {
                            if tx.blocking_send(ev).is_err() {
                                return;
                            }
                        }
                    }
                })?;

            // Task = hotplug co RESCAN_INTERVAL; jego przerwanie (drop strumienia)
            // zatrzymuje wątki czytające (StopOnDrop).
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
