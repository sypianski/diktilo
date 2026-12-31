//! Wykrywanie pola tekstowego — etap 1+2: reguły per aplikacja + **tryb cienia** (TASK-94).
//!
//! Cel na przyszłość: dyktowanie włącza się tylko wtedy, gdy fokus jest w polu tekstowym. Dwa
//! błędy są równie kosztowne (dyktowanie poza polem / brak dyktowania w polu), więc na razie
//! detektor **tylko loguje werdykt** i niczego nie blokuje. Na podstawie logu
//! (`pole-cien.jsonl`) później włączymy blokadę per aplikacja (tryb `blokuj` — jeszcze nie ma).
//!
//! Werdykt powstaje w dwóch krokach:
//! 1. **Reguły per klasa okna** z fokusem (`focus::focused_app_class_with`, małe litery):
//!    `zawsze_pole` → [`Werdykt::Pole`], `nigdy_pole` → [`Werdykt::NiePole`], `pytaj_atspi` →
//!    krok 2, każda inna klasa (i brak klasy) → [`Werdykt::NieWiem`].
//! 2. **Sonda AT-SPI** (tylko dla `pytaj_atspi`): na magistrali dostępności szukamy aplikacji
//!    po nazwie korzenia (nie po PID — flatpak idzie przez proxy), w jej oknie ze stanem ACTIVE
//!    schodzimy po dzieciach z FOCUSED do najgłębszego liścia i oceniamy jego rolę/stany.
//!    AT-SPI mówi tylko o fokusie WEWNĄTRZ aplikacji — dlatego zawsze łączymy go z klasą okna
//!    aktywnego w gamescope.
//!
//! Punkty kontroli w demonie (`app/mod.rs`): start nagrania i chwila tuż przed wklejeniem. Obie
//! sondy biegną w tle (osobne zadania tokio) i NIE opóźniają ani startu nagrania, ani
//! wklejenia — wynik jest dopisywany po fakcie (log `tracing` + JSONL). Treść dyktowanego tekstu
//! nigdy nie trafia do logu, tylko jego długość.

use std::collections::BTreeSet;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};

// ---------------------------------------------------------------------------
// Konfiguracja
// ---------------------------------------------------------------------------

/// Tryb detektora pola (`[pole] tryb` w configu). Kiedyś dojdzie `"blokuj"` (dyktowanie tylko
/// w polu, per aplikacja) — celowo jeszcze go nie ma: najpierw zbieramy log trybu cienia.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrybPola {
    /// Tylko log werdyktu (domyślnie) — zachowanie dyktowania bez zmian.
    #[default]
    Cien,
    /// Detektor wyłączony: zero sond, zero wpisów.
    Wylaczone,
}

/// Sekcja `[pole]` configu. Podana lista ZASTĘPUJE domyślną (nie jest z nią scalana).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PoleConfig {
    pub tryb: TrybPola,
    /// Klasy okien, w których fokus zawsze jest w polu tekstowym (terminal).
    pub zawsze_pole: Vec<String>,
    /// Klasy okien bez pola tekstowego (odtwarzacze). Dochodzą do nich klasy z `DIKTILO_NO_TYPE`.
    pub nigdy_pole: Vec<String>,
    /// Klasy, dla których werdykt daje sonda AT-SPI (przeglądarki).
    pub pytaj_atspi: Vec<String>,
    /// Czy demon przy starcie ustawia `org.a11y.Status.IsEnabled = true` na sesyjnym D-Bus.
    /// Bez tego na Decku na magistrali AT-SPI jest tylko steamwebhelper. Uwaga: włączona
    /// dostępność każe aplikacjom Qt/GTK/Chromium ładować mostek a11y (koszt pamięci/CPU) i
    /// zostaje włączona do końca sesji. Domyślnie NIE.
    pub atspi_wlacz: bool,
}

/// Domyślne `zawsze_pole`.
pub const DOMYSLNE_ZAWSZE_POLE: &[&str] = &["konsole"];
/// Domyślne `nigdy_pole` (+ klasy z `DIKTILO_NO_TYPE`, domyślnie `mpv`).
pub const DOMYSLNE_NIGDY_POLE: &[&str] = &["kodi", "mpv"];
/// Domyślne `pytaj_atspi`: przeglądarki. Vivaldi na Decku: `vivaldi-stable` (zwykły pakiet)
/// albo `vivaldi-flatpak` (flatpak, wg `aparati/steamdeck/rado`).
pub const DOMYSLNE_PYTAJ_ATSPI: &[&str] = &[
    "vivaldi-stable",
    "vivaldi-flatpak",
    "vivaldi",
    "chromium",
    "google-chrome",
    "firefox",
];
/// Zmienna z listą klas „nie wpisuj” (ta sama, co w `paste.rs`).
pub const NO_TYPE_ENV: &str = "DIKTILO_NO_TYPE";

impl Default for PoleConfig {
    fn default() -> Self {
        let v = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect();
        Self {
            tryb: TrybPola::Cien,
            zawsze_pole: v(DOMYSLNE_ZAWSZE_POLE),
            nigdy_pole: v(DOMYSLNE_NIGDY_POLE),
            pytaj_atspi: v(DOMYSLNE_PYTAJ_ATSPI),
            atspi_wlacz: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Werdykt
// ---------------------------------------------------------------------------

/// Czy fokus jest w polu tekstowym.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Werdykt {
    Pole,
    NiePole,
    NieWiem,
}

impl Werdykt {
    pub fn as_str(self) -> &'static str {
        match self {
            Werdykt::Pole => "pole",
            Werdykt::NiePole => "nie_pole",
            Werdykt::NieWiem => "nie_wiem",
        }
    }
}

/// Skąd werdykt (albo dlaczego go nie ma).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Powod {
    /// Klasa na liście `zawsze_pole`.
    ZawszePole,
    /// Klasa na liście `nigdy_pole` (albo w `DIKTILO_NO_TYPE`).
    NigdyPole,
    /// Klasa spoza wszystkich list.
    NieznanaKlasa,
    /// Nie udało się odczytać klasy okna z fokusem.
    BrakKlasy,
    /// AT-SPI: rola liścia rozstrzygnęła (tekstowa → pole, nietekstowa → nie pole).
    Rola(String),
    /// AT-SPI: liść ma stan EDITABLE (rola w środku).
    Edytowalny(String),
    /// AT-SPI: rola liścia nic nie mówi (kontener, nieznana rola).
    RolaNieRozstrzyga(String),
    /// AT-SPI: sonda przekroczyła [`LIMIT_CZASU_ATSPI`].
    LimitCzasu,
    /// AT-SPI: sonda przekroczyła [`LIMIT_WEZLOW`] odwiedzonych węzłów.
    LimitWezlow,
    /// AT-SPI: brak magistrali dostępności (adres, połączenie).
    BrakMagistrali(String),
    /// AT-SPI: aplikacji o tej nazwie nie ma na magistrali (`wlaczone` = `IsEnabled`, gdy znane).
    BrakAplikacji { wlaczone: Option<bool> },
    /// AT-SPI: żadne okno aplikacji nie ma stanu ACTIVE.
    BrakAktywnegoOkna,
    /// AT-SPI: kilka kandydatów naraz (okna ACTIVE albo rodzeństwo z FOCUSED).
    Niejednoznaczne(&'static str),
    /// AT-SPI: błąd wywołania D-Bus.
    BladDbus(String),
}

impl Powod {
    /// Źródło do logu: `regula` (listy w configu), `klasa` (brak/nieznana klasa), `atspi`.
    pub fn zrodlo(&self) -> &'static str {
        match self {
            Powod::ZawszePole | Powod::NigdyPole => "regula",
            Powod::NieznanaKlasa | Powod::BrakKlasy => "klasa",
            _ => "atspi",
        }
    }

    /// Krótki kod do logu (bez spacji).
    pub fn kod(&self) -> &'static str {
        match self {
            Powod::ZawszePole => "zawsze_pole",
            Powod::NigdyPole => "nigdy_pole",
            Powod::NieznanaKlasa => "nieznana_klasa",
            Powod::BrakKlasy => "brak_klasy",
            Powod::Rola(_) => "rola",
            Powod::Edytowalny(_) => "edytowalny",
            Powod::RolaNieRozstrzyga(_) => "rola_nie_rozstrzyga",
            Powod::LimitCzasu => "limit_czasu",
            Powod::LimitWezlow => "limit_wezlow",
            Powod::BrakMagistrali(_) => "brak_magistrali",
            Powod::BrakAplikacji { .. } => "brak_aplikacji",
            Powod::BrakAktywnegoOkna => "brak_aktywnego_okna",
            Powod::Niejednoznaczne(_) => "niejednoznaczne",
            Powod::BladDbus(_) => "blad_dbus",
        }
    }

    /// Szczegół (rola, komunikat błędu, `IsEnabled`); `None` = sam kod wystarcza.
    pub fn szczegol(&self) -> Option<String> {
        match self {
            Powod::Rola(r) | Powod::Edytowalny(r) | Powod::RolaNieRozstrzyga(r) => Some(r.clone()),
            Powod::BrakMagistrali(e) | Powod::BladDbus(e) => Some(e.clone()),
            Powod::Niejednoznaczne(gdzie) => Some((*gdzie).to_owned()),
            Powod::BrakAplikacji { wlaczone: Some(w) } => Some(format!("IsEnabled={w}")),
            _ => None,
        }
    }
}

impl std::fmt::Display for Powod {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.szczegol() {
            Some(s) => write!(f, "{} ({s})", self.kod()),
            None => f.write_str(self.kod()),
        }
    }
}

/// Pełna ocena jednego punktu kontroli.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ocena {
    pub klasa: Option<String>,
    pub werdykt: Werdykt,
    pub powod: Powod,
    /// Role na ścieżce fokusu w AT-SPI (okno → liść); bez nazw (mogą być prywatne).
    pub sciezka: Vec<String>,
    /// Czas całej sondy (klasa okna + reguły + AT-SPI).
    pub czas_ms: u64,
}

// ---------------------------------------------------------------------------
// Reguły per klasa okna
// ---------------------------------------------------------------------------

/// Co mówią reguły o klasie okna.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decyzja {
    Gotowe(Werdykt, Powod),
    PytajAtspi,
}

/// Reguły z `[pole]` (klasy małymi literami). Kolejność sprawdzania: `zawsze_pole`,
/// `nigdy_pole`, `pytaj_atspi`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reguly {
    zawsze: BTreeSet<String>,
    nigdy: BTreeSet<String>,
    atspi: BTreeSet<String>,
}

fn klasy<'a>(l: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    l.into_iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

impl Reguly {
    /// `no_type` = wartość `DIKTILO_NO_TYPE` (lista po przecinku), dopisywana do `nigdy_pole`.
    pub fn new(cfg: &PoleConfig, no_type: Option<&str>) -> Self {
        let mut nigdy = klasy(cfg.nigdy_pole.iter().map(String::as_str));
        if let Some(nt) = no_type {
            nigdy.extend(klasy(nt.split(',')));
        }
        Self {
            zawsze: klasy(cfg.zawsze_pole.iter().map(String::as_str)),
            nigdy,
            atspi: klasy(cfg.pytaj_atspi.iter().map(String::as_str)),
        }
    }

    /// Reguły z configu + `DIKTILO_NO_TYPE` ze środowiska procesu.
    pub fn from_config(cfg: &PoleConfig) -> Self {
        Self::new(cfg, std::env::var(NO_TYPE_ENV).ok().as_deref())
    }

    pub fn decyduj(&self, klasa: Option<&str>) -> Decyzja {
        let Some(k) = klasa
            .map(|k| k.trim().to_lowercase())
            .filter(|k| !k.is_empty())
        else {
            return Decyzja::Gotowe(Werdykt::NieWiem, Powod::BrakKlasy);
        };
        if self.zawsze.contains(&k) {
            Decyzja::Gotowe(Werdykt::Pole, Powod::ZawszePole)
        } else if self.nigdy.contains(&k) {
            Decyzja::Gotowe(Werdykt::NiePole, Powod::NigdyPole)
        } else if self.atspi.contains(&k) {
            Decyzja::PytajAtspi
        } else {
            Decyzja::Gotowe(Werdykt::NieWiem, Powod::NieznanaKlasa)
        }
    }

    /// Czy dla jakiejkolwiek klasy trzeba pytać AT-SPI (inaczej nie łączymy się z magistralą).
    pub fn uzywa_atspi(&self) -> bool {
        !self.atspi.is_empty()
    }
}

// ---------------------------------------------------------------------------
// AT-SPI: stany, role, decyzja (bez D-Bus)
// ---------------------------------------------------------------------------

/// Limit czasu całej sondy AT-SPI.
pub const LIMIT_CZASU_ATSPI: Duration = Duration::from_millis(150);
/// Limit odwiedzonych węzłów AT-SPI (aplikacje + okna + dzieci na ścieżce fokusu).
pub const LIMIT_WEZLOW: usize = 300;

/// Stany AT-SPI (`GetState` → `au`: dwa słowa po 32 bity).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stany(pub u64);

impl Stany {
    pub const ACTIVE: u32 = 1;
    pub const EDITABLE: u32 = 7;
    pub const FOCUSED: u32 = 12;
    pub const SHOWING: u32 = 25;
    pub const VISIBLE: u32 = 30;

    /// Z odpowiedzi `GetState` (brakujące słowa = 0).
    pub fn z_slow(slowa: &[u32]) -> Self {
        let lo = u64::from(slowa.first().copied().unwrap_or(0));
        let hi = u64::from(slowa.get(1).copied().unwrap_or(0));
        Self(lo | (hi << 32))
    }

    /// Z listy bitów (testy).
    pub fn z_bitow(bity: &[u32]) -> Self {
        Self(bity.iter().fold(0, |a, b| a | (1u64 << b)))
    }

    pub fn ma(self, bit: u32) -> bool {
        self.0 & (1u64 << bit) != 0
    }
}

/// Role, przy których liść jest polem tekstowym (nazwy z `GetRoleName`, nielokalizowane).
pub const ROLE_TEKSTOWE: &[&str] = &["terminal", "text", "entry", "password text", "editbar"];
/// Role jednoznacznie nietekstowe (gdy liść nie ma stanu EDITABLE).
pub const ROLE_NIETEKSTOWE: &[&str] = &[
    "push button",
    "toggle button",
    "radio button",
    "check box",
    "menu",
    "menu bar",
    "menu item",
    "check menu item",
    "radio menu item",
    "page tab",
    "page tab list",
    "list item",
    "tree item",
    "link",
    "slider",
    "scroll bar",
    "tool bar",
    "combo box",
];

/// Werdykt z liścia ścieżki fokusu (czysta funkcja).
pub fn werdykt_liscia(rola: &str, stany: Stany) -> (Werdykt, Powod) {
    let r = rola.trim().to_lowercase();
    if ROLE_TEKSTOWE.contains(&r.as_str()) {
        (Werdykt::Pole, Powod::Rola(r))
    } else if stany.ma(Stany::EDITABLE) {
        (Werdykt::Pole, Powod::Edytowalny(r))
    } else if ROLE_NIETEKSTOWE.contains(&r.as_str()) {
        (Werdykt::NiePole, Powod::Rola(r))
    } else {
        (Werdykt::NieWiem, Powod::RolaNieRozstrzyga(r))
    }
}

/// Czy nazwa korzenia aplikacji w AT-SPI (`Name`) pasuje do klasy okna: bez wielkości liter,
/// spacje/podkreślniki = `-`; równe albo jedno jest przedrostkiem drugiego do `-`
/// (`vivaldi-stable`/`vivaldi-flatpak` ↔ `Vivaldi`, `Google Chrome` ↔ `google-chrome`).
pub fn nazwa_pasuje(klasa: &str, nazwa: &str) -> bool {
    let norm = |s: &str| {
        s.trim()
            .to_lowercase()
            .chars()
            .map(|c| if c == ' ' || c == '_' { '-' } else { c })
            .collect::<String>()
    };
    let (k, n) = (norm(klasa), norm(nazwa));
    if k.is_empty() || n.is_empty() {
        return false;
    }
    let przedrostek = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|r| r.starts_with('-'));
    k == n || przedrostek(&k, &n) || przedrostek(&n, &k)
}

/// Dostęp do drzewa dostępności (D-Bus albo drzewo w pamięci w testach).
pub(crate) trait Drzewo {
    type Id: Clone;
    /// Korzenie aplikacji zarejestrowanych na magistrali.
    async fn aplikacje(&self) -> Result<Vec<Self::Id>, String>;
    async fn nazwa(&self, id: &Self::Id) -> Result<String, String>;
    async fn dzieci(&self, id: &Self::Id) -> Result<Vec<Self::Id>, String>;
    async fn stany(&self, id: &Self::Id) -> Result<Stany, String>;
    async fn rola(&self, id: &Self::Id) -> Result<String, String>;
}

/// Wynik przejścia drzewa AT-SPI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WynikAtspi {
    pub werdykt: Werdykt,
    pub powod: Powod,
    /// Role od okna do liścia.
    pub sciezka: Vec<String>,
    /// Ile węzłów odwiedzono.
    pub wezly: usize,
}

struct Licznik {
    n: usize,
    limit: usize,
}

impl Licznik {
    fn odwiedz(&mut self) -> Result<(), Powod> {
        self.n += 1;
        if self.n > self.limit {
            Err(Powod::LimitWezlow)
        } else {
            Ok(())
        }
    }
}

/// Przejście drzewa AT-SPI dla klasy okna z fokusem: aplikacja po nazwie → jej okno ze stanem
/// ACTIVE → zejście po dzieciach z FOCUSED do najgłębszego liścia → [`werdykt_liscia`].
/// Gdy na jakimś poziomie FOCUSED ma kilkoro dzieci (Qt zostawia FOCUSED w ukrytych zakładkach
/// i listach), wybieramy jedyne z nich ze stanem SHOWING; nadal kilka → niejednoznaczne.
pub(crate) async fn przejdz<D: Drzewo>(d: &D, klasa: &str, limit: usize) -> WynikAtspi {
    let mut licznik = Licznik { n: 0, limit };
    let mut sciezka = Vec::new();
    let res = przejdz_w(d, klasa, &mut licznik, &mut sciezka).await;
    let (werdykt, powod) = res.unwrap_or_else(|p| (Werdykt::NieWiem, p));
    WynikAtspi {
        werdykt,
        powod,
        sciezka,
        wezly: licznik.n.min(limit),
    }
}

async fn przejdz_w<D: Drzewo>(
    d: &D,
    klasa: &str,
    licznik: &mut Licznik,
    sciezka: &mut Vec<String>,
) -> Result<(Werdykt, Powod), Powod> {
    let apps = d.aplikacje().await.map_err(Powod::BladDbus)?;
    let mut pasujace = Vec::new();
    for app in apps {
        licznik.odwiedz()?;
        // aplikacja, która właśnie znikła z magistrali, nie przesądza o niczym
        if let Ok(n) = d.nazwa(&app).await {
            if nazwa_pasuje(klasa, &n) {
                pasujace.push(app);
            }
        }
    }
    if pasujace.is_empty() {
        return Err(Powod::BrakAplikacji { wlaczone: None });
    }
    let mut aktywne = Vec::new();
    for app in &pasujace {
        for okno in d.dzieci(app).await.map_err(Powod::BladDbus)? {
            licznik.odwiedz()?;
            let st = d.stany(&okno).await.map_err(Powod::BladDbus)?;
            if st.ma(Stany::ACTIVE) {
                aktywne.push((okno, st));
            }
        }
    }
    let (mut biezacy, mut stany) = match aktywne.len() {
        0 => return Err(Powod::BrakAktywnegoOkna),
        1 => aktywne.pop().expect("jedno okno"),
        _ => return Err(Powod::Niejednoznaczne("kilka okien ze stanem ACTIVE")),
    };
    let mut rola = d.rola(&biezacy).await.map_err(Powod::BladDbus)?;
    sciezka.push(rola.clone());
    loop {
        let mut fok = Vec::new();
        for c in d.dzieci(&biezacy).await.map_err(Powod::BladDbus)? {
            licznik.odwiedz()?;
            let st = d.stany(&c).await.map_err(Powod::BladDbus)?;
            if st.ma(Stany::FOCUSED) {
                fok.push((c, st));
            }
        }
        if fok.len() > 1 {
            fok.retain(|(_, st)| st.ma(Stany::SHOWING));
            if fok.len() != 1 {
                return Err(Powod::Niejednoznaczne("kilkoro dzieci z FOCUSED"));
            }
        }
        match fok.pop() {
            None => break,
            Some((c, st)) => {
                rola = d.rola(&c).await.map_err(Powod::BladDbus)?;
                sciezka.push(rola.clone());
                biezacy = c;
                stany = st;
            }
        }
    }
    Ok(werdykt_liscia(&rola, stany))
}

// ---------------------------------------------------------------------------
// AT-SPI przez D-Bus (zbus, bez libdbus)
// ---------------------------------------------------------------------------

const A11Y_BUS_DEST: &str = "org.a11y.Bus";
const A11Y_BUS_PATH: &str = "/org/a11y/bus";
const A11Y_BUS_IFACE: &str = "org.a11y.Bus";
const A11Y_STATUS_IFACE: &str = "org.a11y.Status";
const REGISTRY_DEST: &str = "org.a11y.atspi.Registry";
const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE_IFACE: &str = "org.a11y.atspi.Accessible";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
/// Standardowe nadpisanie adresu magistrali AT-SPI.
const AT_SPI_BUS_ADDRESS_ENV: &str = "AT_SPI_BUS_ADDRESS";
/// Limit łączenia z magistralami (rozgrzewka przy starcie demona, `pole-probe`).
const LIMIT_LACZENIA: Duration = Duration::from_secs(2);

type IdDbus = (String, zbus::zvariant::OwnedObjectPath);

struct DrzewoDbus<'a> {
    conn: &'a zbus::Connection,
}

impl DrzewoDbus<'_> {
    async fn wywolaj<B, T>(
        &self,
        id: &IdDbus,
        iface: &str,
        metoda: &str,
        body: &B,
    ) -> Result<T, String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        T: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
    {
        let msg = self
            .conn
            .call_method(
                Some(id.0.as_str()),
                id.1.as_str(),
                Some(iface),
                metoda,
                body,
            )
            .await
            .map_err(|e| format!("{metoda}: {e}"))?;
        msg.body()
            .deserialize::<T>()
            .map_err(|e| format!("{metoda}: {e}"))
    }
}

impl Drzewo for DrzewoDbus<'_> {
    type Id = IdDbus;

    async fn aplikacje(&self) -> Result<Vec<IdDbus>, String> {
        let root: IdDbus = (
            REGISTRY_DEST.to_owned(),
            zbus::zvariant::OwnedObjectPath::try_from(ROOT_PATH).map_err(|e| e.to_string())?,
        );
        self.dzieci(&root).await
    }

    async fn nazwa(&self, id: &IdDbus) -> Result<String, String> {
        let v: zbus::zvariant::OwnedValue = self
            .wywolaj(id, PROPERTIES_IFACE, "Get", &(ACCESSIBLE_IFACE, "Name"))
            .await?;
        String::try_from(v).map_err(|e| format!("Name: {e}"))
    }

    async fn dzieci(&self, id: &IdDbus) -> Result<Vec<IdDbus>, String> {
        self.wywolaj(id, ACCESSIBLE_IFACE, "GetChildren", &()).await
    }

    async fn stany(&self, id: &IdDbus) -> Result<Stany, String> {
        let slowa: Vec<u32> = self.wywolaj(id, ACCESSIBLE_IFACE, "GetState", &()).await?;
        Ok(Stany::z_slow(&slowa))
    }

    async fn rola(&self, id: &IdDbus) -> Result<String, String> {
        self.wywolaj(id, ACCESSIBLE_IFACE, "GetRoleName", &()).await
    }
}

/// Sonda AT-SPI z zapamiętanymi połączeniami (sesyjna szyna + magistrala dostępności).
/// Połączenie, które zawiodło, jest porzucane i odtwarzane przy następnej sondzie.
#[derive(Default)]
pub struct SondaAtspi {
    sesja: tokio::sync::Mutex<Option<zbus::Connection>>,
    a11y: tokio::sync::Mutex<Option<zbus::Connection>>,
}

impl SondaAtspi {
    pub fn new() -> Self {
        Self::default()
    }

    async fn sesja(&self) -> Result<zbus::Connection, String> {
        let mut g = self.sesja.lock().await;
        if let Some(c) = g.as_ref() {
            return Ok(c.clone());
        }
        let c = zbus::Connection::session()
            .await
            .map_err(|e| format!("sesyjna szyna D-Bus: {e}"))?;
        *g = Some(c.clone());
        Ok(c)
    }

    async fn adres(&self) -> Result<String, String> {
        if let Some(a) = std::env::var(AT_SPI_BUS_ADDRESS_ENV)
            .ok()
            .filter(|a| !a.is_empty())
        {
            return Ok(a);
        }
        let s = self.sesja().await?;
        let msg = s
            .call_method(
                Some(A11Y_BUS_DEST),
                A11Y_BUS_PATH,
                Some(A11Y_BUS_IFACE),
                "GetAddress",
                &(),
            )
            .await
            .map_err(|e| format!("org.a11y.Bus.GetAddress: {e}"))?;
        msg.body()
            .deserialize::<String>()
            .map_err(|e| format!("org.a11y.Bus.GetAddress: {e}"))
    }

    async fn a11y(&self) -> Result<zbus::Connection, String> {
        let mut g = self.a11y.lock().await;
        if let Some(c) = g.as_ref() {
            return Ok(c.clone());
        }
        let adres = self.adres().await?;
        let c = zbus::connection::Builder::address(adres.as_str())
            .map_err(|e| format!("adres magistrali AT-SPI: {e}"))?
            .build()
            .await
            .map_err(|e| format!("magistrala AT-SPI: {e}"))?;
        *g = Some(c.clone());
        Ok(c)
    }

    /// `org.a11y.Status.IsEnabled` (sesyjna szyna); `None` = nie da się odczytać.
    pub async fn wlaczone(&self) -> Option<bool> {
        let s = self.sesja().await.ok()?;
        let msg = s
            .call_method(
                Some(A11Y_BUS_DEST),
                A11Y_BUS_PATH,
                Some(PROPERTIES_IFACE),
                "Get",
                &(A11Y_STATUS_IFACE, "IsEnabled"),
            )
            .await
            .ok()?;
        let v: zbus::zvariant::OwnedValue = msg.body().deserialize().ok()?;
        bool::try_from(v).ok()
    }

    /// Ustawia `org.a11y.Status.IsEnabled = true` — aplikacje rejestrują się na magistrali
    /// na żywo (Konsole sprawdzona na Decku; Vivaldi z flatpaka się nie rejestruje).
    pub async fn wlacz(&self) -> Result<(), String> {
        let s = self.sesja().await?;
        s.call_method(
            Some(A11Y_BUS_DEST),
            A11Y_BUS_PATH,
            Some(PROPERTIES_IFACE),
            "Set",
            &(
                A11Y_STATUS_IFACE,
                "IsEnabled",
                zbus::zvariant::Value::from(true),
            ),
        )
        .await
        .map_err(|e| format!("org.a11y.Status.IsEnabled: {e}"))?;
        Ok(())
    }

    /// Otwiera połączenia zawczasu (żeby pierwsza sonda nie płaciła za łączenie).
    pub async fn rozgrzej(&self) -> Result<(), String> {
        tokio::time::timeout(LIMIT_LACZENIA, self.a11y())
            .await
            .map_err(|_| "łączenie z magistralą AT-SPI trwa za długo".to_owned())?
            .map(|_| ())
    }

    /// Sonda dla klasy okna, z limitami [`LIMIT_CZASU_ATSPI`] i [`LIMIT_WEZLOW`].
    pub async fn sonduj(&self, klasa: &str) -> WynikAtspi {
        self.sonduj_z(klasa, LIMIT_CZASU_ATSPI, LIMIT_WEZLOW).await
    }

    pub async fn sonduj_z(
        &self,
        klasa: &str,
        limit_czasu: Duration,
        limit_wezlow: usize,
    ) -> WynikAtspi {
        let praca = async {
            let conn = match self.a11y().await {
                Ok(c) => c,
                Err(e) => {
                    return WynikAtspi {
                        werdykt: Werdykt::NieWiem,
                        powod: Powod::BrakMagistrali(e),
                        sciezka: Vec::new(),
                        wezly: 0,
                    }
                }
            };
            let w = przejdz(&DrzewoDbus { conn: &conn }, klasa, limit_wezlow).await;
            if matches!(w.powod, Powod::BladDbus(_)) {
                // magistrala mogła wstać od nowa — następna sonda połączy się ponownie
                *self.a11y.lock().await = None;
            }
            w
        };
        let mut w = match tokio::time::timeout(limit_czasu, praca).await {
            Ok(w) => w,
            Err(_) => WynikAtspi {
                werdykt: Werdykt::NieWiem,
                powod: Powod::LimitCzasu,
                sciezka: Vec::new(),
                wezly: 0,
            },
        };
        if let Powod::BrakAplikacji { wlaczone } = &mut w.powod {
            // poza limitem czasu sondy: to tylko diagnoza do logu, werdykt już zapadł
            *wlaczone = tokio::time::timeout(LIMIT_CZASU_ATSPI, self.wlaczone())
                .await
                .ok()
                .flatten();
        }
        w
    }
}

// ---------------------------------------------------------------------------
// Ocena jednego punktu kontroli
// ---------------------------------------------------------------------------

/// Reguły + (gdy trzeba) AT-SPI dla już odczytanej klasy.
pub async fn ocen(
    reguly: &Reguly,
    sonda: &SondaAtspi,
    klasa: Option<&str>,
) -> (Werdykt, Powod, Vec<String>) {
    match reguly.decyduj(klasa) {
        Decyzja::Gotowe(w, p) => (w, p, Vec::new()),
        Decyzja::PytajAtspi => {
            let w = sonda.sonduj(klasa.unwrap_or_default()).await;
            (w.werdykt, w.powod, w.sciezka)
        }
    }
}

// ---------------------------------------------------------------------------
// Zapis: JSONL z rotacją
// ---------------------------------------------------------------------------

/// Plik logu cienia w katalogu stanu.
pub const PLIK_LOGU: &str = "pole-cien.jsonl";
/// Po przekroczeniu tego rozmiaru plik jest przenoszony do `pole-cien.jsonl.1` (nadpisując
/// poprzedni) i zaczyna się nowy.
pub const MAX_LOG_BAJTOW: u64 = 1024 * 1024;

/// Faza punktu kontroli.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Faza {
    Start,
    Wklejenie,
}

/// Jedna linia `pole-cien.jsonl`. Nigdy nie zawiera treści tekstu ani nazw z AT-SPI.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Wpis {
    /// RFC 3339 UTC.
    pub czas: String,
    pub faza: Faza,
    /// Numer nagrania (łączy wpis `start` z `wklejenie`; odcinki ciągłego bufora mają ten sam).
    pub nagranie: u64,
    pub klasa: Option<String>,
    pub werdykt: Werdykt,
    pub zrodlo: &'static str,
    pub powod: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub szczegol: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sciezka: Vec<String>,
    pub czas_sondy_ms: u64,
    /// Tylko `wklejenie`: liczba znaków tekstu (bez treści).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dlugosc_tekstu: Option<usize>,
    /// Tylko `wklejenie`: czy tekst faktycznie wpisano/wklejono (nie tylko schowek).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wklejono: Option<bool>,
    /// Tylko `wklejenie`: klasa okna z fokusem przy starcie nagrania.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub klasa_przy_starcie: Option<String>,
    /// Tylko `wklejenie`: czy klasa zmieniła się od startu (`None` = któraś nieznana).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub klasa_zmieniona: Option<bool>,
}

impl Wpis {
    fn z_oceny(faza: Faza, nagranie: u64, o: &Ocena) -> Self {
        Self {
            czas: crate::util::rfc3339_utc(SystemTime::now()),
            faza,
            nagranie,
            klasa: o.klasa.clone(),
            werdykt: o.werdykt,
            zrodlo: o.powod.zrodlo(),
            powod: o.powod.kod(),
            szczegol: o.powod.szczegol(),
            sciezka: o.sciezka.clone(),
            czas_sondy_ms: o.czas_ms,
            dlugosc_tekstu: None,
            wklejono: None,
            klasa_przy_starcie: None,
            klasa_zmieniona: None,
        }
    }

    pub fn linia(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// Dopisuje linię (z `\n`) do pliku JSONL (0600, katalog 0700). Gdy plik ma już ≥ `max`
/// bajtów, najpierw przenosi go do `<plik>.1` (nadpisując stary).
pub fn dopisz_jsonl(plik: &Path, linia: &str, max: u64) -> std::io::Result<()> {
    if let Some(dir) = plik.parent().filter(|d| !d.as_os_str().is_empty()) {
        if !dir.exists() {
            crate::paths::ensure_private_dir(dir)?;
        }
    }
    if std::fs::metadata(plik).is_ok_and(|m| m.len() >= max) {
        let mut stary = plik.as_os_str().to_owned();
        stary.push(".1");
        std::fs::rename(plik, PathBuf::from(stary))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(plik)?;
    let mut buf = linia.trim_end_matches('\n').to_owned();
    buf.push('\n');
    f.write_all(buf.as_bytes())
}

// ---------------------------------------------------------------------------
// Tryb cienia w demonie
// ---------------------------------------------------------------------------

/// Odczyt klasy okna z fokusem (wstrzykiwany w testach). Wołany w `spawn_blocking`.
pub type CzytnikKlasy = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Detektor pola w trybie cienia: sondy w tle, wynik tylko do logu.
pub struct Cien {
    reguly: Reguly,
    sonda: SondaAtspi,
    atspi_wlacz: bool,
    log: Option<PathBuf>,
    klasa: CzytnikKlasy,
    zapis: std::sync::Mutex<()>,
    nastepne: AtomicU64,
}

/// Punkt kontroli „start” jednego nagrania: numer i (później) klasa okna przy starcie.
#[derive(Clone)]
pub struct StartPola {
    nagranie: u64,
    klasa: watch::Receiver<Option<Option<String>>>,
}

/// Punkt kontroli „wklejenie”: po wklejeniu wołający podaje wynik przez [`Wklejenie::zakoncz`].
pub struct Wklejenie {
    tx: oneshot::Sender<(bool, usize)>,
}

impl Wklejenie {
    /// `wklejono` = tekst wpisano/wklejono w okno (nie tylko schowek); `dlugosc` = liczba znaków.
    pub fn zakoncz(self, wklejono: bool, dlugosc: usize) {
        let _ = self.tx.send((wklejono, dlugosc));
    }
}

/// Jak długo wpis „wklejenie” czeka na wynik wklejenia (`xdotool type` długiego tekstu trwa).
const CZEKAJ_NA_WKLEJENIE: Duration = Duration::from_secs(120);

impl Cien {
    /// `None`, gdy `[pole] tryb = "wylaczone"`.
    pub fn from_config(cfg: &PoleConfig) -> Option<Arc<Self>> {
        if cfg.tryb == TrybPola::Wylaczone {
            return None;
        }
        Some(Arc::new(Self::new(
            Reguly::from_config(cfg),
            cfg.atspi_wlacz,
            crate::paths::state_dir().map(|d| d.join(PLIK_LOGU)),
            Arc::new(|| crate::focus::focused_app_class_with(&crate::focus::SystemRunner)),
        )))
    }

    pub fn new(
        reguly: Reguly,
        atspi_wlacz: bool,
        log: Option<PathBuf>,
        klasa: CzytnikKlasy,
    ) -> Self {
        Self {
            reguly,
            sonda: SondaAtspi::new(),
            atspi_wlacz,
            log,
            klasa,
            zapis: std::sync::Mutex::new(()),
            nastepne: AtomicU64::new(1),
        }
    }

    pub fn reguly(&self) -> &Reguly {
        &self.reguly
    }

    pub fn sonda(&self) -> &SondaAtspi {
        &self.sonda
    }

    pub fn log_path(&self) -> Option<&Path> {
        self.log.as_deref()
    }

    /// Przy starcie demona (w tle): opcjonalnie włącza AT-SPI i otwiera połączenia.
    pub fn uruchom(self: &Arc<Self>) {
        if !self.reguly.uzywa_atspi() {
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            if me.atspi_wlacz {
                match tokio::time::timeout(LIMIT_LACZENIA, me.sonda.wlacz()).await {
                    Ok(Ok(())) => {
                        tracing::info!("pole: włączono AT-SPI (org.a11y.Status.IsEnabled = true)")
                    }
                    Ok(Err(e)) => tracing::warn!("pole: nie udało się włączyć AT-SPI: {e}"),
                    Err(_) => tracing::warn!("pole: włączanie AT-SPI trwa za długo"),
                }
            }
            if let Err(e) = me.sonda.rozgrzej().await {
                tracing::info!("pole: magistrala AT-SPI niedostępna ({e}) — werdykty przeglądarek będą nie_wiem");
            }
        });
    }

    /// Klasa okna z fokusem (w wątku blokującym; polecenia mają własne limity 3 s).
    async fn czytaj_klase(&self) -> Option<String> {
        let f = self.klasa.clone();
        tokio::task::spawn_blocking(move || f())
            .await
            .ok()
            .flatten()
    }

    /// Pełna ocena: klasa okna + reguły + AT-SPI.
    pub async fn ocen_teraz(&self) -> Ocena {
        let t0 = Instant::now();
        let klasa = self.czytaj_klase().await;
        let (werdykt, powod, sciezka) = ocen(&self.reguly, &self.sonda, klasa.as_deref()).await;
        Ocena {
            klasa,
            werdykt,
            powod,
            sciezka,
            czas_ms: t0.elapsed().as_millis() as u64,
        }
    }

    /// Punkt kontroli „start nagrania”: sonda w tle, wołający nie czeka.
    pub fn przy_starcie(self: &Arc<Self>) -> StartPola {
        let nagranie = self.nastepne.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = watch::channel(None);
        let me = self.clone();
        tokio::spawn(async move {
            let o = me.ocen_teraz().await;
            let _ = tx.send(Some(o.klasa.clone()));
            me.zapisz(&Wpis::z_oceny(Faza::Start, nagranie, &o));
        });
        StartPola {
            nagranie,
            klasa: rx,
        }
    }

    /// Punkt kontroli „tuż przed wklejeniem”: sonda rusza w tle od razu (równolegle z
    /// wklejaniem), a wpis powstaje, gdy wołający poda wynik przez [`Wklejenie::zakoncz`].
    pub fn przed_wklejeniem(self: &Arc<Self>, start: Option<&StartPola>) -> Wklejenie {
        let (tx, rx) = oneshot::channel();
        let nagranie = start.map_or(0, |s| s.nagranie);
        let mut klasa_startu = start.map(|s| s.klasa.clone());
        let me = self.clone();
        tokio::spawn(async move {
            let o = me.ocen_teraz().await;
            let wynik = tokio::time::timeout(CZEKAJ_NA_WKLEJENIE, rx)
                .await
                .ok()
                .and_then(Result::ok);
            let przy_starcie = match klasa_startu.as_mut() {
                // sonda startu zwykle dawno skończona; gdyby nie — chwilę na nią czekamy
                Some(rx) => {
                    tokio::time::timeout(Duration::from_secs(5), rx.wait_for(Option::is_some))
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .and_then(|v| v.clone())
                        .flatten()
                }
                None => None,
            };
            let mut w = Wpis::z_oceny(Faza::Wklejenie, nagranie, &o);
            w.wklejono = wynik.map(|(p, _)| p);
            w.dlugosc_tekstu = wynik.map(|(_, n)| n);
            w.klasa_zmieniona = match (&przy_starcie, &o.klasa) {
                (Some(a), Some(b)) => Some(a != b),
                _ => None,
            };
            w.klasa_przy_starcie = przy_starcie;
            me.zapisz(&w);
        });
        Wklejenie { tx }
    }

    /// Log `tracing` + linia JSONL. Błąd zapisu tylko ostrzega (dyktowanie działa dalej).
    fn zapisz(&self, w: &Wpis) {
        tracing::info!(
            faza = ?w.faza,
            nagranie = w.nagranie,
            klasa = w.klasa.as_deref().unwrap_or("?"),
            werdykt = w.werdykt.as_str(),
            zrodlo = w.zrodlo,
            powod = w.powod,
            szczegol = w.szczegol.as_deref().unwrap_or(""),
            ms = w.czas_sondy_ms,
            dlugosc = ?w.dlugosc_tekstu,
            wklejono = ?w.wklejono,
            zmieniona = ?w.klasa_zmieniona,
            "pole (cień)"
        );
        let Some(p) = &self.log else { return };
        let _g = self.zapis.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = dopisz_jsonl(p, &w.linia(), MAX_LOG_BAJTOW) {
            tracing::warn!(path = %p.display(), "pole: nie zapisano wpisu: {e}");
        }
    }
}

// ---------------------------------------------------------------------------
// Testy
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Węzeł drzewa w pamięci.
    #[derive(Clone, Default)]
    pub(crate) struct W {
        pub nazwa: String,
        pub rola: String,
        pub stany: Stany,
        pub dzieci: Vec<usize>,
    }

    /// Drzewo w pamięci: `aplikacje` = korzenie aplikacji (indeksy w `wezly`).
    #[derive(Default)]
    pub(crate) struct Pamiec {
        pub aplikacje: Vec<usize>,
        pub wezly: Vec<W>,
    }

    impl Pamiec {
        fn dodaj(&mut self, rola: &str, stany: &[u32], dzieci: Vec<usize>) -> usize {
            self.wezly.push(W {
                nazwa: String::new(),
                rola: rola.into(),
                stany: Stany::z_bitow(stany),
                dzieci,
            });
            self.wezly.len() - 1
        }
        fn aplikacja(&mut self, nazwa: &str, okna: Vec<usize>) -> usize {
            let i = self.dodaj("application", &[], okna);
            self.wezly[i].nazwa = nazwa.into();
            self.aplikacje.push(i);
            i
        }
    }

    impl Drzewo for Pamiec {
        type Id = usize;
        async fn aplikacje(&self) -> Result<Vec<usize>, String> {
            Ok(self.aplikacje.clone())
        }
        async fn nazwa(&self, id: &usize) -> Result<String, String> {
            Ok(self.wezly[*id].nazwa.clone())
        }
        async fn dzieci(&self, id: &usize) -> Result<Vec<usize>, String> {
            Ok(self.wezly[*id].dzieci.clone())
        }
        async fn stany(&self, id: &usize) -> Result<Stany, String> {
            Ok(self.wezly[*id].stany)
        }
        async fn rola(&self, id: &usize) -> Result<String, String> {
            Ok(self.wezly[*id].rola.clone())
        }
    }

    const A: u32 = Stany::ACTIVE;
    const E: u32 = Stany::EDITABLE;
    const F: u32 = Stany::FOCUSED;
    const S: u32 = Stany::SHOWING;
    const V: u32 = Stany::VISIBLE;

    /// Konsole jak na Decku: FOCUSED mają przodkowie terminala, terminal w ukrytej zakładce,
    /// lista w zamkniętym panelu i obiekty w drugim (nieaktywnym) oknie.
    fn konsole() -> Pamiec {
        let mut d = Pamiec::default();
        // okno 1 (aktywne)
        let term_ukryty = d.dodaj("terminal", &[F, E], vec![]);
        let zakladka_ukryta = d.dodaj("filler", &[F], vec![term_ukryty]);
        let term = d.dodaj("terminal", &[F, S, V, E], vec![]);
        let zakladka = d.dodaj("filler", &[F, S, V], vec![term]);
        let pozycja = d.dodaj("list item", &[F], vec![]);
        let lista = d.dodaj("list", &[F], vec![pozycja]);
        let karta = d.dodaj("page tab", &[S, V], vec![]);
        let karty = d.dodaj("page tab list", &[S, V], vec![karta]);
        let splitter = d.dodaj("filler", &[F, S, V], vec![zakladka_ukryta, zakladka]);
        let srodek = d.dodaj("filler", &[F, S, V], vec![karty, splitter, lista]);
        let menu = d.dodaj("menu bar", &[S, V], vec![]);
        let okno = d.dodaj("frame", &[A, F, S, V], vec![menu, srodek]);
        // okno 2 (nieaktywne, też ma FOCUSED w środku)
        let t2 = d.dodaj("terminal", &[F, S, V], vec![]);
        let okno2 = d.dodaj("frame", &[S, V], vec![t2]);
        d.aplikacja("steamwebhelper", vec![]);
        d.aplikacja("konsole", vec![okno, okno2]);
        d
    }

    fn run<T>(f: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn domyslna_konfiguracja() {
        let c = PoleConfig::default();
        assert_eq!(c.tryb, TrybPola::Cien);
        assert_eq!(c.zawsze_pole, vec!["konsole"]);
        assert_eq!(c.nigdy_pole, vec!["kodi", "mpv"]);
        assert!(c.pytaj_atspi.iter().any(|k| k == "vivaldi-stable"));
        assert!(c.pytaj_atspi.iter().any(|k| k == "firefox"));
        assert!(!c.atspi_wlacz);
    }

    #[test]
    fn konfiguracja_z_toml_nadpisuje_listy() {
        let c: PoleConfig = toml::from_str(
            "tryb = \"wylaczone\"\nzawsze_pole = [\"Alacritty\"]\natspi_wlacz = true\n",
        )
        .unwrap();
        assert_eq!(c.tryb, TrybPola::Wylaczone);
        assert_eq!(c.zawsze_pole, vec!["Alacritty"]);
        // niepodane listy zostają domyślne
        assert_eq!(c.nigdy_pole, PoleConfig::default().nigdy_pole);
        assert!(c.atspi_wlacz);
        // przyszłego trybu "blokuj" jeszcze nie ma — jawny błąd, nie ciche blokowanie
        assert!(toml::from_str::<PoleConfig>("tryb = \"blokuj\"").is_err());
    }

    #[test]
    fn reguly_per_klasa() {
        let r = Reguly::new(&PoleConfig::default(), None);
        assert_eq!(
            r.decyduj(Some("konsole")),
            Decyzja::Gotowe(Werdykt::Pole, Powod::ZawszePole)
        );
        assert_eq!(
            r.decyduj(Some("Konsole")),
            Decyzja::Gotowe(Werdykt::Pole, Powod::ZawszePole)
        );
        assert_eq!(
            r.decyduj(Some("mpv")),
            Decyzja::Gotowe(Werdykt::NiePole, Powod::NigdyPole)
        );
        assert_eq!(
            r.decyduj(Some("kodi")),
            Decyzja::Gotowe(Werdykt::NiePole, Powod::NigdyPole)
        );
        assert_eq!(r.decyduj(Some("vivaldi-stable")), Decyzja::PytajAtspi);
        assert_eq!(r.decyduj(Some("vivaldi-flatpak")), Decyzja::PytajAtspi);
        assert_eq!(
            r.decyduj(Some("steamwebhelper")),
            Decyzja::Gotowe(Werdykt::NieWiem, Powod::NieznanaKlasa)
        );
        assert_eq!(
            r.decyduj(None),
            Decyzja::Gotowe(Werdykt::NieWiem, Powod::BrakKlasy)
        );
        assert_eq!(
            r.decyduj(Some("  ")),
            Decyzja::Gotowe(Werdykt::NieWiem, Powod::BrakKlasy)
        );
        assert!(r.uzywa_atspi());
    }

    #[test]
    fn reguly_z_no_type_i_kolejnosc() {
        let cfg = PoleConfig {
            zawsze_pole: vec!["xterm".into(), "mpv".into()],
            pytaj_atspi: vec![],
            ..PoleConfig::default()
        };
        let r = Reguly::new(&cfg, Some("Gra, inne ,"));
        assert_eq!(
            r.decyduj(Some("gra")),
            Decyzja::Gotowe(Werdykt::NiePole, Powod::NigdyPole)
        );
        assert_eq!(
            r.decyduj(Some("inne")),
            Decyzja::Gotowe(Werdykt::NiePole, Powod::NigdyPole)
        );
        // zawsze_pole sprawdzane przed nigdy_pole
        assert_eq!(
            r.decyduj(Some("mpv")),
            Decyzja::Gotowe(Werdykt::Pole, Powod::ZawszePole)
        );
        // konsole wypadło z nadpisanej listy
        assert_eq!(
            r.decyduj(Some("konsole")),
            Decyzja::Gotowe(Werdykt::NieWiem, Powod::NieznanaKlasa)
        );
        assert_eq!(
            r.decyduj(Some("firefox")),
            Decyzja::Gotowe(Werdykt::NieWiem, Powod::NieznanaKlasa)
        );
        assert!(!r.uzywa_atspi());
    }

    #[test]
    fn stany_z_odpowiedzi_getstate() {
        let s = Stany::z_slow(&[(1 << 12) | (1 << 7), 1]);
        assert!(s.ma(Stany::FOCUSED) && s.ma(Stany::EDITABLE) && !s.ma(Stany::ACTIVE));
        assert!(s.ma(32));
        assert_eq!(Stany::z_slow(&[]), Stany(0));
        assert_eq!(Stany::z_bitow(&[1, 25]), Stany((1 << 1) | (1 << 25)));
    }

    #[test]
    fn werdykt_z_liscia() {
        let nic = Stany::default();
        assert_eq!(werdykt_liscia("terminal", nic).0, Werdykt::Pole);
        assert_eq!(werdykt_liscia("password text", nic).0, Werdykt::Pole);
        assert_eq!(werdykt_liscia("Entry", nic).0, Werdykt::Pole);
        assert_eq!(
            werdykt_liscia("document web", Stany::z_bitow(&[E])),
            (Werdykt::Pole, Powod::Edytowalny("document web".into()))
        );
        assert_eq!(
            werdykt_liscia("push button", nic),
            (Werdykt::NiePole, Powod::Rola("push button".into()))
        );
        assert_eq!(werdykt_liscia("menu item", nic).0, Werdykt::NiePole);
        // edytowalne combo to pole
        assert_eq!(
            werdykt_liscia("combo box", Stany::z_bitow(&[E])).0,
            Werdykt::Pole
        );
        assert_eq!(
            werdykt_liscia("filler", nic),
            (Werdykt::NieWiem, Powod::RolaNieRozstrzyga("filler".into()))
        );
    }

    #[test]
    fn dopasowanie_nazwy_aplikacji() {
        assert!(nazwa_pasuje("konsole", "konsole"));
        assert!(nazwa_pasuje("konsole", "Konsole"));
        assert!(nazwa_pasuje("vivaldi-stable", "Vivaldi"));
        assert!(nazwa_pasuje("vivaldi-flatpak", "vivaldi"));
        assert!(nazwa_pasuje("google-chrome", "Google Chrome"));
        assert!(nazwa_pasuje("chromium", "chromium-browser"));
        assert!(!nazwa_pasuje("konsole", "kon"));
        assert!(!nazwa_pasuje("vivaldi-stable", "viv"));
        assert!(!nazwa_pasuje("firefox", "steamwebhelper"));
        assert!(!nazwa_pasuje("", "x"));
        assert!(!nazwa_pasuje("x", ""));
    }

    #[test]
    fn konsole_terminal_przy_wielu_focused_to_pole() {
        let d = konsole();
        let w = run(przejdz(&d, "konsole", LIMIT_WEZLOW));
        assert_eq!(w.werdykt, Werdykt::Pole, "{w:?}");
        assert_eq!(w.powod, Powod::Rola("terminal".into()));
        assert_eq!(
            w.sciezka,
            vec!["frame", "filler", "filler", "filler", "terminal"]
        );
        assert!(w.wezly > 0 && w.wezly <= LIMIT_WEZLOW);
    }

    #[test]
    fn przycisk_to_nie_pole() {
        let mut d = Pamiec::default();
        let p = d.dodaj("push button", &[F, S], vec![]);
        let inny = d.dodaj("push button", &[S], vec![]);
        let okno = d.dodaj("frame", &[A, S], vec![inny, p]);
        d.aplikacja("Vivaldi", vec![okno]);
        let w = run(przejdz(&d, "vivaldi-stable", LIMIT_WEZLOW));
        assert_eq!(
            (w.werdykt, w.powod),
            (Werdykt::NiePole, Powod::Rola("push button".into()))
        );
        assert_eq!(w.sciezka, vec!["frame", "push button"]);
    }

    #[test]
    fn pole_edytowalne_w_przegladarce() {
        let mut d = Pamiec::default();
        let pole = d.dodaj("section", &[F, S, E], vec![]);
        let dok = d.dodaj("document web", &[F, S], vec![pole]);
        let okno = d.dodaj("frame", &[A, S], vec![dok]);
        d.aplikacja("Firefox", vec![okno]);
        let w = run(przejdz(&d, "firefox", LIMIT_WEZLOW));
        assert_eq!(
            (w.werdykt, w.powod),
            (Werdykt::Pole, Powod::Edytowalny("section".into()))
        );
    }

    #[test]
    fn dwoje_widocznych_rodzenstwa_z_focused_to_nie_wiem() {
        let mut d = Pamiec::default();
        let a = d.dodaj("text", &[F, S], vec![]);
        let b = d.dodaj("push button", &[F, S], vec![]);
        let okno = d.dodaj("frame", &[A, S], vec![a, b]);
        d.aplikacja("konsole", vec![okno]);
        let w = run(przejdz(&d, "konsole", LIMIT_WEZLOW));
        assert_eq!(w.werdykt, Werdykt::NieWiem);
        assert!(matches!(w.powod, Powod::Niejednoznaczne(_)), "{w:?}");
        // dwoje z FOCUSED, ale żadne nie SHOWING — też niejednoznaczne
        let mut d = Pamiec::default();
        let a = d.dodaj("text", &[F], vec![]);
        let b = d.dodaj("text", &[F], vec![]);
        let okno = d.dodaj("frame", &[A, S], vec![a, b]);
        d.aplikacja("konsole", vec![okno]);
        assert!(matches!(
            run(przejdz(&d, "konsole", LIMIT_WEZLOW)).powod,
            Powod::Niejednoznaczne(_)
        ));
    }

    #[test]
    fn pusta_aplikacja_brak_okna_i_brak_aplikacji() {
        let mut d = Pamiec::default();
        d.aplikacja("konsole", vec![]);
        let w = run(przejdz(&d, "konsole", LIMIT_WEZLOW));
        assert_eq!(
            (w.werdykt, w.powod),
            (Werdykt::NieWiem, Powod::BrakAktywnegoOkna)
        );

        let mut d = Pamiec::default();
        let okno = d.dodaj("frame", &[S], vec![]);
        d.aplikacja("konsole", vec![okno]);
        assert_eq!(
            run(przejdz(&d, "konsole", LIMIT_WEZLOW)).powod,
            Powod::BrakAktywnegoOkna
        );

        let mut d = Pamiec::default();
        d.aplikacja("steamwebhelper", vec![]);
        let w = run(przejdz(&d, "vivaldi-stable", LIMIT_WEZLOW));
        assert_eq!(
            (w.werdykt, w.powod),
            (Werdykt::NieWiem, Powod::BrakAplikacji { wlaczone: None })
        );
        // samo okno bez fokusowanych dzieci: liść = frame → nie rozstrzyga
        let mut d = Pamiec::default();
        let okno = d.dodaj("frame", &[A, S], vec![]);
        d.aplikacja("konsole", vec![okno]);
        assert_eq!(
            run(przejdz(&d, "konsole", LIMIT_WEZLOW)).powod,
            Powod::RolaNieRozstrzyga("frame".into())
        );
    }

    #[test]
    fn dwa_aktywne_okna_to_nie_wiem() {
        let mut d = Pamiec::default();
        let o1 = d.dodaj("frame", &[A], vec![]);
        let o2 = d.dodaj("frame", &[A], vec![]);
        d.aplikacja("konsole", vec![o1]);
        d.aplikacja("Konsole", vec![o2]);
        assert!(matches!(
            run(przejdz(&d, "konsole", LIMIT_WEZLOW)).powod,
            Powod::Niejednoznaczne(_)
        ));
    }

    #[test]
    fn limit_wezlow() {
        let mut d = Pamiec::default();
        let dzieci: Vec<usize> = (0..50).map(|_| d.dodaj("filler", &[S], vec![])).collect();
        let okno = d.dodaj("frame", &[A, S], dzieci);
        d.aplikacja("konsole", vec![okno]);
        let w = run(przejdz(&d, "konsole", 20));
        assert_eq!(
            (w.werdykt, w.powod.clone()),
            (Werdykt::NieWiem, Powod::LimitWezlow)
        );
        assert_eq!(w.wezly, 20);
        // ten sam przypadek mieści się w domyślnym limicie
        assert_eq!(
            run(przejdz(&d, "konsole", LIMIT_WEZLOW)).powod,
            Powod::RolaNieRozstrzyga("frame".into())
        );
    }

    #[test]
    fn powod_zrodlo_kod_szczegol() {
        assert_eq!(Powod::ZawszePole.zrodlo(), "regula");
        assert_eq!(Powod::BrakKlasy.zrodlo(), "klasa");
        assert_eq!(Powod::LimitCzasu.zrodlo(), "atspi");
        assert_eq!(
            Powod::Rola("terminal".into()).to_string(),
            "rola (terminal)"
        );
        assert_eq!(
            Powod::BrakAplikacji {
                wlaczone: Some(false)
            }
            .to_string(),
            "brak_aplikacji (IsEnabled=false)"
        );
        assert_eq!(Powod::LimitWezlow.to_string(), "limit_wezlow");
    }

    #[test]
    fn format_jsonl() {
        let o = Ocena {
            klasa: Some("konsole".into()),
            werdykt: Werdykt::Pole,
            powod: Powod::ZawszePole,
            sciezka: vec![],
            czas_ms: 7,
        };
        let w = Wpis::z_oceny(Faza::Start, 3, &o);
        let v: serde_json::Value = serde_json::from_str(&w.linia()).unwrap();
        assert_eq!(v["faza"], "start");
        assert_eq!(v["nagranie"], 3);
        assert_eq!(v["klasa"], "konsole");
        assert_eq!(v["werdykt"], "pole");
        assert_eq!(v["zrodlo"], "regula");
        assert_eq!(v["powod"], "zawsze_pole");
        assert_eq!(v["czas_sondy_ms"], 7);
        assert!(v["czas"].as_str().unwrap().ends_with('Z'));
        // pola wklejenia i puste ścieżki pomijane
        for k in [
            "szczegol",
            "sciezka",
            "dlugosc_tekstu",
            "wklejono",
            "klasa_przy_starcie",
            "klasa_zmieniona",
        ] {
            assert!(v.get(k).is_none(), "{k}");
        }
        let mut w = Wpis::z_oceny(
            Faza::Wklejenie,
            3,
            &Ocena {
                klasa: None,
                werdykt: Werdykt::NieWiem,
                powod: Powod::Rola("filler".into()),
                sciezka: vec!["frame".into(), "filler".into()],
                czas_ms: 0,
            },
        );
        w.dlugosc_tekstu = Some(42);
        w.wklejono = Some(true);
        w.klasa_przy_starcie = Some("konsole".into());
        w.klasa_zmieniona = None;
        let l = w.linia();
        assert!(!l.contains('\n'));
        let v: serde_json::Value = serde_json::from_str(&l).unwrap();
        assert_eq!(v["faza"], "wklejenie");
        assert_eq!(v["klasa"], serde_json::Value::Null);
        assert_eq!(v["werdykt"], "nie_wiem");
        assert_eq!(v["szczegol"], "filler");
        assert_eq!(v["sciezka"], serde_json::json!(["frame", "filler"]));
        assert_eq!(v["dlugosc_tekstu"], 42);
        assert_eq!(v["wklejono"], true);
        assert_eq!(v["klasa_przy_starcie"], "konsole");
    }

    fn tmp(nazwa: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("diktilo-pole-{nazwa}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn rotacja_jsonl() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("rot");
        let p = d.join("sub/pole-cien.jsonl");
        dopisz_jsonl(&p, "{\"a\":1}", 20).unwrap();
        dopisz_jsonl(&p, "{\"a\":2}\n", 20).unwrap();
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "{\"a\":1}\n{\"a\":2}\n"
        );
        let mode = |q: &Path| std::fs::metadata(q).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&p), 0o600);
        assert_eq!(mode(&d.join("sub")), 0o700);
        // 16 B < 20 — jeszcze bez rotacji; po trzecim ≥ 20 → następny idzie do nowego pliku
        dopisz_jsonl(&p, "{\"a\":3}", 20).unwrap();
        dopisz_jsonl(&p, "{\"a\":4}", 20).unwrap();
        let stary = d.join("sub/pole-cien.jsonl.1");
        assert_eq!(
            std::fs::read_to_string(&stary).unwrap(),
            "{\"a\":1}\n{\"a\":2}\n{\"a\":3}\n"
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\"a\":4}\n");
        // druga rotacja nadpisuje .1
        dopisz_jsonl(&p, "{\"a\":5}", 10).unwrap();
        dopisz_jsonl(&p, "{\"a\":6}", 10).unwrap();
        assert_eq!(
            std::fs::read_to_string(&stary).unwrap(),
            "{\"a\":4}\n{\"a\":5}\n"
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\"a\":6}\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn blad_zapisu_nie_panikuje() {
        // katalog w miejscu pliku logu: zapis się nie uda, ale tylko z ostrzeżeniem
        let d = tmp("blad");
        std::fs::create_dir_all(d.join("pole-cien.jsonl")).unwrap();
        let c = Cien::new(
            Reguly::new(&PoleConfig::default(), None),
            false,
            Some(d.join("pole-cien.jsonl")),
            Arc::new(|| None),
        );
        c.zapisz(&Wpis::z_oceny(
            Faza::Start,
            1,
            &Ocena {
                klasa: None,
                werdykt: Werdykt::NieWiem,
                powod: Powod::BrakKlasy,
                sciezka: vec![],
                czas_ms: 0,
            },
        ));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Oba punkty kontroli w tle: wpis `start`, potem `wklejenie` z długością tekstu,
    /// klasą ze startu i zmianą klasy. Bez X i bez D-Bus (klasy spoza `pytaj_atspi`).
    #[tokio::test]
    async fn punkty_kontroli_zapisuja_jsonl() {
        let d = tmp("cien");
        let p = d.join("pole-cien.jsonl");
        let klasy: Arc<std::sync::Mutex<Vec<&'static str>>> =
            Arc::new(std::sync::Mutex::new(vec!["mpv", "konsole"]));
        let k = klasy.clone();
        let c = Arc::new(Cien::new(
            Reguly::new(&PoleConfig::default(), None),
            false,
            Some(p.clone()),
            Arc::new(move || k.lock().unwrap().pop().map(str::to_owned)),
        ));
        let start = c.przy_starcie();
        // poczekaj na wpis startu (sonda w tle)
        for _ in 0..200 {
            if std::fs::read_to_string(&p).is_ok_and(|s| s.lines().count() == 1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let w = c.przed_wklejeniem(Some(&start));
        w.zakoncz(true, 17);
        for _ in 0..200 {
            if std::fs::read_to_string(&p).is_ok_and(|s| s.lines().count() == 2) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let txt = std::fs::read_to_string(&p).unwrap();
        let linie: Vec<serde_json::Value> = txt
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(linie.len(), 2, "{txt}");
        let mut po_fazie: HashMap<String, serde_json::Value> = HashMap::new();
        for l in linie {
            po_fazie.insert(l["faza"].as_str().unwrap().to_owned(), l);
        }
        let s = &po_fazie["start"];
        assert_eq!(
            (s["klasa"].as_str(), s["werdykt"].as_str()),
            (Some("konsole"), Some("pole"))
        );
        let w = &po_fazie["wklejenie"];
        assert_eq!(w["klasa"], "mpv");
        assert_eq!(w["werdykt"], "nie_pole");
        assert_eq!(w["dlugosc_tekstu"], 17);
        assert_eq!(w["wklejono"], true);
        assert_eq!(w["klasa_przy_starcie"], "konsole");
        assert_eq!(w["klasa_zmieniona"], true);
        assert_eq!(w["nagranie"], s["nagranie"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn tryb_wylaczone_nie_tworzy_detektora() {
        let cfg = PoleConfig {
            tryb: TrybPola::Wylaczone,
            ..PoleConfig::default()
        };
        assert!(Cien::from_config(&cfg).is_none());
    }
}
