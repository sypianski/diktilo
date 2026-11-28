//! Barwy pigułki zależne od aplikacji, do której trafi dyktowany tekst.
//!
//! Pigułka ma wyglądać jak część okna, w którym się dyktuje: w Konsole (a więc i w Herdrze,
//! który w nim działa) jest granatowa jak motyw Tokyo Night i pisze czcionką terminala, w
//! pozostałych aplikacjach zostaje ciepły „Notch” z Maka z Alegreyą. Aplikację rozpoznaje klasa okna z fokusem w chwili startu nagrania
//! ([`crate::focus::focused_app_class_with`]); zmieniają się pięć barw (w tym kropka nagrywania)
//! i krój pisma, a zielony ptaszek i pomarańczowy błąd zostają takie same w każdej aplikacji.
//!
//! Wbudowane są barwy z [`ThemeBook::builtin`]; własne i nadpisania wczytuje
//! `kolory.toml` obok `config.toml` (sekcja = klasa okna małymi literami, pola opcjonalne):
//!
//! ```toml
//! [konsole]
//! background = "#1A1B26"
//! ink        = "#C0CAF5"
//! rule       = "#414868"
//! accent     = "#FF9E64"
//! rec        = "#F7768E"                             # kropka nagrywania
//! font       = "FantasqueSansM Nerd Font Mono"   # nazwa rodziny albo ścieżka do pliku
//! ```
//!
//! Czcionki nie ma w pliku? Dla `konsole` nazwę bierze się z domyślnego profilu Konsole
//! ([`konsole_font_family`]), więc pigułka pisze tym samym krojem co terminal i Herdr.
//!
//! Barwy `konsole` nie są na sztywno: przy starcie nagrania [`live_terminal_theme`] pyta
//! Konsole o profil bieżącej sesji (a gdy się nie da — o domyślny z `konsolerc`), czyta jego
//! schemat kolorów i składa z niego motyw ([`theme_from_scheme`]): tło, tekst, linia i kropka
//! nagrywania wprost ze schematu, akcent z jasnego „żółtego” (`Color3Intense`) dosuniętego do
//! kontrastu z tłem. Dzięki temu nocny i dzienny profil (przełączane przez `sunilo`; Herdr
//! idzie za tłem terminala, `theme.auto_switch`) dają własny akcent. Wbudowany Tokyo Night to
//! tylko zapas, gdy schematu nie da się odczytać; `kolory.toml` nadpisuje pojedyncze pola.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::focus::{CommandRunner, SystemRunner};

type Rgb = [u8; 3];

/// Pięć barw i krój pisma zmieniane per aplikacja.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// Tło pigułki.
    pub background: Rgb,
    /// Etykieta i tekst transkrypcji.
    pub ink: Rgb,
    /// Przerywana linia nad tekstem.
    pub rule: Rgb,
    /// Łuk „Przetwarzam…” i słupki fali.
    pub accent: Rgb,
    /// Kropka nagrywania.
    pub rec: Rgb,
    /// Krój pisma: nazwa rodziny (rozwiązywana przez fontconfig) albo ścieżka do pliku
    /// (`/…`, `~/…`). `None` = wbudowana Alegreya Sans.
    pub font: Option<String>,
}

impl Default for Theme {
    /// Ciepły „Notch” z klienta na Maka (węgiel, atrament, bursztyn).
    fn default() -> Self {
        Self {
            background: [0x1E, 0x1B, 0x18],
            ink: [0xF3, 0xEC, 0xE0],
            rule: [0x6A, 0x62, 0x58],
            accent: [0xFD, 0xAE, 0x2C],
            rec: [0xE5, 0x48, 0x4D],
            font: None,
        }
    }
}

/// O ile akcent jest przygaszony w tekście, który już był w polu: udział tła w mieszance.
/// Tło ciemne → akcent ciemnieje, jasne → jaśnieje, więc stary tekst jest tym samym kolorem
/// co nowy, tylko mniej wyrazistym.
const ACCENT_DIM: f32 = 0.45;

/// Minimalny kontrast akcentu do tła (WCAG: 3:1 dla dużego/graficznego elementu).
const ACCENT_MIN_CONTRAST: f32 = 3.0;

impl Theme {
    /// Akcent przygaszony w stronę tła ([`ACCENT_DIM`]): barwa tekstu, który był w polu przed
    /// dyktowaniem (nowy tekst ma pełny `accent`).
    pub fn dimmed(&self) -> Rgb {
        mix(self.accent, self.background, ACCENT_DIM)
    }

    /// Tokyo Night — ten sam schemat co `TokyoNight.colorscheme` Konsole na Decku.
    pub const TOKYO_NIGHT: Theme = Theme {
        background: [0x1A, 0x1B, 0x26],
        ink: [0xC0, 0xCA, 0xF5],
        rule: [0x41, 0x48, 0x68],
        accent: [0xFF, 0x9E, 0x64], // pomarańcz Tokyo Night: mocny kontrast do granatu i niebieskiego tekstu
        rec: [0xF7, 0x76, 0x8E],    // czerwień Tokyo Night — mniej krzycząca niż E5484D na granacie
        font: None,
    };
}

/// Sekcja `kolory.toml`; brakujące pola dziedziczą po barwach wbudowanych (albo domyślnych).
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThemePatch {
    background: Option<String>,
    ink: Option<String>,
    rule: Option<String>,
    accent: Option<String>,
    rec: Option<String>,
    font: Option<String>,
}

impl ThemePatch {
    fn apply(&self, base: &Theme) -> Result<Theme, String> {
        let pick = |v: &Option<String>, fallback: Rgb| match v {
            Some(s) => parse_hex(s).ok_or_else(|| format!("zła barwa „{s}” (oczekiwano #RRGGBB)")),
            None => Ok(fallback),
        };
        Ok(Theme {
            background: pick(&self.background, base.background)?,
            ink: pick(&self.ink, base.ink)?,
            rule: pick(&self.rule, base.rule)?,
            accent: pick(&self.accent, base.accent)?,
            rec: pick(&self.rec, base.rec)?,
            font: self
                .font
                .as_ref()
                .map(|f| f.trim().to_owned())
                .filter(|f| !f.is_empty())
                .or_else(|| base.font.clone()),
        })
    }
}

/// `#RRGGBB` albo `RRGGBB`.
pub fn parse_hex(s: &str) -> Option<Rgb> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// Klasa okna → barwy.
#[derive(Debug, Clone)]
pub struct ThemeBook {
    by_class: BTreeMap<String, Theme>,
    /// Surowe sekcje z `kolory.toml` — nakładane na barwy żywe z terminala.
    patches: BTreeMap<String, ThemePatch>,
}

impl ThemeBook {
    /// Tylko barwy wbudowane: terminal (`konsole`), bez czytania czegokolwiek z dysku.
    pub fn builtin() -> Self {
        Self::builtin_with_terminal_font(None)
    }

    fn builtin_with_terminal_font(font: Option<String>) -> Self {
        let mut by_class = BTreeMap::new();
        by_class.insert("konsole".to_owned(), Theme { font, ..Theme::TOKYO_NIGHT });
        Self { by_class, patches: BTreeMap::new() }
    }

    /// Barwy wbudowane (z czcionką z profilu Konsole) + `kolory.toml` (brak pliku = same
    /// wbudowane). Zły plik lub zła sekcja nie psuje nakładki: ostrzeżenie w logu i pominięcie.
    pub fn load(path: &Path) -> Self {
        let mut book = Self::builtin_with_terminal_font(konsole_font_family());
        match std::fs::read_to_string(path) {
            Ok(text) => book.merge_toml(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!("nakładka: nie czytam {}: {e}", path.display()),
        }
        book
    }

    fn merge_toml(&mut self, text: &str) {
        let sections: BTreeMap<String, ThemePatch> = match toml::from_str(text) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("nakładka: kolory.toml: {e}");
                return;
            }
        };
        for (class, patch) in sections {
            let class = class.to_lowercase();
            let base = self.by_class.get(&class).cloned().unwrap_or_default();
            match patch.apply(&base) {
                Ok(theme) => {
                    self.by_class.insert(class.clone(), theme);
                    self.patches.insert(class, patch);
                }
                Err(e) => tracing::warn!("nakładka: kolory.toml [{class}]: {e}"),
            }
        }
    }

    /// Barwy dla klasy okna (`None` albo nieznana klasa → domyślne).
    pub fn for_class(&self, class: Option<&str>) -> Theme {
        class
            .and_then(|c| self.by_class.get(&c.to_lowercase()))
            .cloned()
            .unwrap_or_default()
    }

    /// Jak [`Self::for_class`], ale dla terminala (`konsole`) barwy bierze z `live` — schematu
    /// kolorów, który właśnie jest w użyciu — a nie z wbudowanego Tokyo Night. Pole z
    /// `kolory.toml` nadal wygrywa; czcionka zostaje ta z motywu (profil Konsole / plik).
    /// `live` zwraca `None` (nie wiemy, jaki schemat) → barwy jak w `for_class`.
    pub fn for_class_live(&self, class: Option<&str>, live: &dyn Fn() -> Option<Theme>) -> Theme {
        let fixed = self.for_class(class);
        let Some(key) = class.map(str::to_lowercase).filter(|k| k == "konsole") else {
            return fixed;
        };
        let Some(scheme) = live() else {
            return fixed;
        };
        let base = Theme { font: fixed.font.clone(), ..scheme };
        match self.patches.get(&key) {
            Some(patch) => patch.apply(&base).unwrap_or(fixed),
            None => base,
        }
    }
}

/// Motyw terminala z schematu kolorów profilu, w którym Konsole z fokusem działa teraz.
/// Profil: `Session.profile` bieżącej sesji przez D-Bus (to ustawia `sunilo` przy zmianie
/// dnia i nocy), a gdy Konsole nie odpowie — `DefaultProfile` z `konsolerc`. `None` = nie
/// udało się dojść do schematu (wtedy wbudowany Tokyo Night).
pub fn live_terminal_theme(runner: &dyn CommandRunner, display: &str) -> Option<Theme> {
    let profile = active_profile(runner, display).or_else(default_profile_name)?;
    let data = dirs::data_dir()?.join("konsole");
    let profile_text = std::fs::read_to_string(data.join(format!("{profile}.profile"))).ok()?;
    let scheme = parse_profile_scheme(&profile_text)?;
    let scheme_text = std::fs::read_to_string(data.join(format!("{scheme}.colorscheme")))
        .or_else(|_| std::fs::read_to_string(format!("/usr/share/konsole/{scheme}.colorscheme")))
        .ok()?;
    theme_from_scheme(&scheme_text)
}

/// Czy domyślny profil Konsole ma ciemne tło (do motywu okna Diktilo na Decku, TASK-80).
/// Okno ma fokus, więc `Session.profile` nie wchodzi w grę (fokus ma nie Konsole) — czyta się
/// `DefaultProfile` z `konsolerc`, który `sunilo` przestawia razem z otwartymi sesjami
/// (`DeckJasny` w dzień, `Deck` w nocy). `None` = brak profilu albo schematu: okno zostaje
/// przy motywie systemowym.
pub fn default_terminal_is_dark() -> Option<bool> {
    let profile = default_profile_name()?;
    let data = dirs::data_dir()?.join("konsole");
    let profile_text = std::fs::read_to_string(data.join(format!("{profile}.profile"))).ok()?;
    let scheme = parse_profile_scheme(&profile_text)?;
    let scheme_text = std::fs::read_to_string(data.join(format!("{scheme}.colorscheme")))
        .or_else(|_| std::fs::read_to_string(format!("/usr/share/konsole/{scheme}.colorscheme")))
        .ok()?;
    scheme_is_dark(&scheme_text)
}

/// Tło schematu ciemniejsze niż połowa luminancji = schemat ciemny. Brak `[Background]` = `None`.
pub fn scheme_is_dark(text: &str) -> Option<bool> {
    scheme_color(text, "Background").map(|bg| luminance(bg) < 0.5)
}

/// Nazwa profilu bieżącej sesji Konsole z fokusem (`Session.profile` po D-Bus).
fn active_profile(runner: &dyn CommandRunner, display: &str) -> Option<String> {
    let (service, path) = crate::paste::konsole_session(runner, display).ok()?;
    let out = runner.run(
        "busctl",
        &["--user", "--", "call", &service, &path, "org.kde.konsole.Session", "profile"],
        None,
    )?;
    parse_busctl_string(&out).filter(|p| safe_name(p))
}

/// Nazwa domyślnego profilu (bez `.profile`) z `konsolerc`.
fn default_profile_name() -> Option<String> {
    let rc = std::fs::read_to_string(dirs::config_dir()?.join("konsolerc")).ok()?;
    let file = parse_default_profile(&rc)?;
    Some(file.strip_suffix(".profile").unwrap_or(&file).to_owned())
}

/// Nazwa pliku bez ścieżki (profil i schemat trafiają do `join`).
fn safe_name(s: &str) -> bool {
    !s.is_empty() && !s.contains('/') && !s.contains("..") && !s.contains('\0')
}

/// `s "TokyoNightDay"` z odpowiedzi `busctl call` → `TokyoNightDay`.
pub fn parse_busctl_string(out: &str) -> Option<String> {
    let rest = out.trim().strip_prefix("s ")?.trim();
    let inner = rest.strip_prefix('"')?.strip_suffix('"')?;
    Some(inner.to_owned())
}

/// `ColorScheme=TokyoNight` z pliku `.profile`.
pub fn parse_profile_scheme(profile: &str) -> Option<String> {
    profile
        .lines()
        .find_map(|l| l.strip_prefix("ColorScheme="))
        .map(|v| v.trim().to_owned())
        .filter(|v| safe_name(v))
}

/// `Color=r,g,b` z sekcji `[section]` pliku `.colorscheme`.
pub fn scheme_color(text: &str, section: &str) -> Option<Rgb> {
    let header = format!("[{section}]");
    let mut in_section = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_section = line == header;
        } else if in_section {
            if let Some(v) = line.strip_prefix("Color=") {
                let mut it = v.split(',').map(|n| n.trim().parse::<u8>().ok());
                return Some([it.next()??, it.next()??, it.next()??]);
            }
        }
    }
    None
}

/// Motyw ze schematu Konsole: tło, tekst, linia (`Color0Intense`) i kropka nagrywania
/// (`Color1`) wprost; akcent z `Color3Intense` (`Color3`, gdy brak), dosunięty do kontrastu
/// 3:1 z tłem. Brak tła albo tekstu = `None` (schemat nieczytelny).
pub fn theme_from_scheme(text: &str) -> Option<Theme> {
    let background = scheme_color(text, "Background")?;
    let ink = scheme_color(text, "Foreground")?;
    let base = Theme::default();
    let pick = |s: &str, fallback: Rgb| scheme_color(text, s).unwrap_or(fallback);
    let accent = scheme_color(text, "Color3Intense").or_else(|| scheme_color(text, "Color3")).unwrap_or(base.accent);
    Some(Theme {
        background,
        ink,
        rule: pick("Color0Intense", mix(ink, background, 0.7)),
        accent: with_contrast(accent, background, ACCENT_MIN_CONTRAST),
        rec: pick("Color1", base.rec),
        font: None,
    })
}

/// Mieszanka `a` z `b`: `t` = udział `b` (0 → `a`, 1 → `b`).
fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (f32::from(x) * (1.0 - t) + f32::from(y) * t).round() as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
}

/// Luminancja względna WCAG 2.x.
fn luminance(c: Rgb) -> f32 {
    let lin = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
}

fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// `color`, a jeśli kontrast do `background` jest za mały — odsunięty od tła (ku bieli na
/// ciemnym, ku czerni na jasnym) minimalnie, by dobić do `min`; odcień zostaje.
fn with_contrast(color: Rgb, background: Rgb, min: f32) -> Rgb {
    let toward = if luminance(background) < 0.5 { [255, 255, 255] } else { [0, 0, 0] };
    (0..=20)
        .map(|i| mix(color, toward, i as f32 / 20.0))
        .find(|c| contrast(*c, background) >= min)
        .unwrap_or(toward)
}

/// Rodzina czcionki z domyślnego profilu Konsole (`konsolerc` → `DefaultProfile` → `Font=`).
pub fn konsole_font_family() -> Option<String> {
    let rc = std::fs::read_to_string(dirs::config_dir()?.join("konsolerc")).ok()?;
    let profile = parse_default_profile(&rc)?;
    let text = std::fs::read_to_string(dirs::data_dir()?.join("konsole").join(profile)).ok()?;
    parse_profile_font_family(&text)
}

/// `DefaultProfile=Deck.profile` z `konsolerc`.
pub fn parse_default_profile(konsolerc: &str) -> Option<String> {
    konsolerc
        .lines()
        .find_map(|l| l.strip_prefix("DefaultProfile="))
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty() && !v.contains('/') && !v.contains(".."))
}

/// `Font=FantasqueSansM Nerd Font Mono,16,-1,5,…` z profilu → rodzina (pole przed pierwszym
/// przecinkiem).
pub fn parse_profile_font_family(profile: &str) -> Option<String> {
    profile
        .lines()
        .find_map(|l| l.strip_prefix("Font="))
        .and_then(|v| v.split(',').next())
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty())
}

/// Plik czcionki dla `font` z motywu: ścieżka (`/…`, `~/…`) albo rodzina rozwiązana przez
/// `fc-list` (zwykły krój, bez kopii `sync-conflict` Syncthinga). `None` = nie znaleziono.
pub fn font_file(font: &str) -> Option<PathBuf> {
    if font.starts_with('/') {
        return Some(PathBuf::from(font));
    }
    if let Some(rest) = font.strip_prefix("~/") {
        return Some(dirs::home_dir()?.join(rest));
    }
    let pattern = format!("{font}:style=Regular");
    let listing = SystemRunner.run("fc-list", &["-f", "%{file}\\n", &pattern], None)?;
    pick_font_file(&listing).map(PathBuf::from)
}

/// Z wyjścia `fc-list -f '%{file}\n'` wybiera plik TTF/OTF, pomijając kopie konfliktów
/// synchronizacji.
pub fn pick_font_file(listing: &str) -> Option<&str> {
    listing
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.contains("sync-conflict"))
        .find(|l| {
            let l = l.to_ascii_lowercase();
            l.ends_with(".ttf") || l.ends_with(".otf")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheme_darkness_follows_background_luminance() {
        // schematy `sunilo`: noc = TokyoNight (ciemny), dzień = TokyoNightDay (jasny)
        assert_eq!(scheme_is_dark(NIGHT), Some(true));
        assert_eq!(scheme_is_dark(DAY), Some(false));
        assert_eq!(scheme_is_dark("[Foreground]\nColor=1,2,3\n"), None, "brak tła = nie wiadomo");
    }

    #[test]
    fn parses_hex_with_and_without_hash() {
        assert_eq!(parse_hex("#7AA2F7"), Some([0x7A, 0xA2, 0xF7]));
        assert_eq!(parse_hex("1a1b26"), Some([0x1A, 0x1B, 0x26]));
        assert_eq!(parse_hex("#12345"), None);
        assert_eq!(parse_hex("#zzzzzz"), None);
        assert_eq!(parse_hex("żółtyy"), None);
    }

    #[test]
    fn konsole_is_blue_everything_else_stays_warm() {
        let book = ThemeBook::builtin();
        assert_eq!(book.for_class(Some("konsole")), Theme::TOKYO_NIGHT);
        assert_eq!(book.for_class(Some("KONSOLE")), Theme::TOKYO_NIGHT);
        assert_eq!(book.for_class(Some("vivaldi-stable")), Theme::default());
        assert_eq!(book.for_class(None), Theme::default());
        assert_ne!(Theme::TOKYO_NIGHT.accent, Theme::default().accent);
    }

    #[test]
    fn file_overrides_builtin_partially_and_adds_classes() {
        let mut book = ThemeBook::builtin();
        book.merge_toml(
            "[konsole]\naccent = \"#FF0000\"\n\n[Ludilo]\nbackground = \"#101010\"\n",
        );
        let k = book.for_class(Some("konsole"));
        assert_eq!(k.accent, [0xFF, 0, 0]);
        assert_eq!(k.background, Theme::TOKYO_NIGHT.background, "reszta z wbudowanych");
        let l = book.for_class(Some("ludilo"));
        assert_eq!(l.background, [0x10, 0x10, 0x10]);
        assert_eq!(l.accent, Theme::default().accent, "nowa klasa dziedziczy po domyślnych");
    }

    #[test]
    fn recording_dot_follows_the_theme_and_can_be_overridden() {
        let mut book = ThemeBook::builtin();
        assert_eq!(book.for_class(Some("konsole")).rec, [0xF7, 0x76, 0x8E]);
        assert_eq!(book.for_class(None).rec, Theme::default().rec);
        assert_ne!(Theme::TOKYO_NIGHT.rec, Theme::default().rec);
        book.merge_toml("[konsole]\nrec = \"#112233\"\n");
        let k = book.for_class(Some("konsole"));
        assert_eq!(k.rec, [0x11, 0x22, 0x33]);
        assert_eq!(k.accent, Theme::TOKYO_NIGHT.accent, "reszta bez zmian");
    }

    const NIGHT: &str = "[Background]\nColor=26,27,38\n\n[Color0Intense]\nColor=65,72,104\n\n[Color1]\nColor=247,118,142\n\n[Color3]\nColor=224,175,104\n\n[Color3Intense]\nColor=250,186,74\n\n[Foreground]\nColor=192,202,245\n\n[General]\nDescription=Tokyo Night\n";
    const DAY: &str = "[Background]\nColor=225,226,231\n\n[Color0Intense]\nColor=161,166,197\n\n[Color1]\nColor=245,42,101\n\n[Color3Intense]\nColor=162,118,41\n\n[Foreground]\nColor=55,96,191\n";

    #[test]
    fn reads_profile_name_from_busctl_and_scheme_from_profile() {
        assert_eq!(parse_busctl_string("s \"TokyoNightDay\"\n").as_deref(), Some("TokyoNightDay"));
        assert_eq!(parse_busctl_string("i 1"), None);
        assert_eq!(parse_busctl_string("s TokyoNight"), None);
        assert_eq!(
            parse_profile_scheme("[Appearance]\nColorScheme=TokyoNight\nFont=x\n").as_deref(),
            Some("TokyoNight")
        );
        assert_eq!(parse_profile_scheme("[Appearance]\nColorScheme=../../x\n"), None);
        assert_eq!(parse_profile_scheme("[General]\n"), None);
    }

    #[test]
    fn scheme_colour_is_read_from_its_own_section() {
        assert_eq!(scheme_color(NIGHT, "Background"), Some([26, 27, 38]));
        assert_eq!(scheme_color(NIGHT, "Color3Intense"), Some([250, 186, 74]));
        assert_eq!(scheme_color(NIGHT, "Color5"), None);
        assert_eq!(scheme_color("[Background]\nColor=1,2\n", "Background"), None, "za mało składowych");
        assert_eq!(scheme_color("[Background]\nColor=1,2,300\n", "Background"), None, "poza zakresem");
    }

    #[test]
    fn night_and_day_schemes_give_their_own_accent() {
        let night = theme_from_scheme(NIGHT).unwrap();
        let day = theme_from_scheme(DAY).unwrap();
        assert_eq!(night.background, [26, 27, 38]);
        assert_eq!(night.ink, [192, 202, 245]);
        assert_eq!(night.rule, [65, 72, 104]);
        assert_eq!(night.rec, [247, 118, 142]);
        assert_eq!(night.accent, [250, 186, 74], "jasny akcent na ciemnym tle zostaje, jak w schemacie");
        assert_eq!(day.background, [225, 226, 231]);
        assert_ne!(night.accent, day.accent, "akcent idzie za schematem, nie jest jeden na sztywno");
        assert_ne!(night.accent, Theme::TOKYO_NIGHT.accent, "to nie wbudowany pomarańcz");
        assert!(contrast(day.accent, day.background) >= ACCENT_MIN_CONTRAST);
        assert_eq!(theme_from_scheme("[Foreground]\nColor=1,2,3\n"), None, "bez tła schemat jest nieczytelny");
    }

    #[test]
    fn weak_accent_is_pushed_away_from_the_background() {
        // żółty prawie jak jasne tło: bez korekty niewidoczny
        let pale = [235, 230, 200];
        let bg = [225, 226, 231];
        assert!(contrast(pale, bg) < ACCENT_MIN_CONTRAST);
        let fixed = with_contrast(pale, bg, ACCENT_MIN_CONTRAST);
        assert!(contrast(fixed, bg) >= ACCENT_MIN_CONTRAST);
        // dobry kontrast zostaje nietknięty
        assert_eq!(with_contrast([250, 186, 74], [26, 27, 38], ACCENT_MIN_CONTRAST), [250, 186, 74]);
    }

    #[test]
    fn dimmed_accent_is_the_accent_pulled_towards_the_background() {
        let night = theme_from_scheme(NIGHT).unwrap();
        let d = night.dimmed();
        assert!(luminance(d) < luminance(night.accent), "na ciemnym terminalu ciemniejszy");
        assert!(luminance(d) > luminance(night.background), "ale wciąż odcina się od tła");
        let day = theme_from_scheme(DAY).unwrap();
        assert!(luminance(day.dimmed()) > luminance(day.accent), "na jasnym — jaśniejszy");
        assert_ne!(d, night.ink, "to nie barwa tekstu terminala");
    }

    #[test]
    fn live_terminal_colours_replace_the_builtin_but_the_file_still_wins() {
        let live = || theme_from_scheme(DAY);
        let mut book = ThemeBook::builtin_with_terminal_font(Some("Terminal Mono".into()));
        let t = book.for_class_live(Some("konsole"), &live);
        assert_eq!(t.background, [225, 226, 231], "jasny profil = jasne tło");
        assert_eq!(t.font.as_deref(), Some("Terminal Mono"), "czcionka z profilu zostaje");
        // pole z kolory.toml wygrywa z paletą z terminala, reszta idzie za terminalem
        book.merge_toml("[konsole]\naccent = \"#FF0000\"\n");
        let t = book.for_class_live(Some("KONSOLE"), &live);
        assert_eq!(t.accent, [0xFF, 0, 0]);
        assert_eq!(t.background, [225, 226, 231]);
        assert_eq!(t.font.as_deref(), Some("Terminal Mono"));
    }

    #[test]
    fn without_a_readable_scheme_or_outside_the_terminal_nothing_changes() {
        let book = ThemeBook::builtin();
        assert_eq!(book.for_class_live(Some("konsole"), &|| None), Theme::TOKYO_NIGHT, "zapas: Tokyo Night");
        let panic_if_asked = || -> Option<Theme> { panic!("inna aplikacja nie pyta o schemat Konsole") };
        assert_eq!(book.for_class_live(Some("vivaldi-stable"), &panic_if_asked), Theme::default());
        assert_eq!(book.for_class_live(None, &panic_if_asked), Theme::default());
    }

    #[test]
    fn broken_file_or_section_keeps_the_rest() {
        let mut book = ThemeBook::builtin();
        book.merge_toml("to nie jest toml [[[");
        assert_eq!(book.for_class(Some("konsole")), Theme::TOKYO_NIGHT);
        book.merge_toml("[konsole]\naccent = \"niebieski\"\n\n[mpv]\nink = \"#000000\"\n");
        assert_eq!(book.for_class(Some("konsole")), Theme::TOKYO_NIGHT, "zła barwa pomija sekcję");
        assert_eq!(book.for_class(Some("mpv")).ink, [0, 0, 0]);
    }

    #[test]
    fn reads_terminal_font_from_konsole_files() {
        let rc = "[Desktop Entry]\nDefaultProfile=Deck.profile\n\n[General]\nx=1\n";
        assert_eq!(parse_default_profile(rc).as_deref(), Some("Deck.profile"));
        assert_eq!(parse_default_profile("[General]\n"), None);
        assert_eq!(parse_default_profile("DefaultProfile=../../etc/passwd\n"), None);
        let profile = "[Appearance]\nFont=FantasqueSansM Nerd Font Mono,16,-1,5,400,0\nColorScheme=TokyoNight\n";
        assert_eq!(
            parse_profile_font_family(profile).as_deref(),
            Some("FantasqueSansM Nerd Font Mono")
        );
        assert_eq!(parse_profile_font_family("[Appearance]\nFont=\n"), None);
    }

    #[test]
    fn font_listing_skips_sync_conflicts_and_non_fonts() {
        let listing = "/f/A-Regular.sync-conflict-20260626-DQ3.ttf\n/f/readme.txt\n/f/A-Regular.ttf\n";
        assert_eq!(pick_font_file(listing), Some("/f/A-Regular.ttf"));
        assert_eq!(pick_font_file("/f/only.sync-conflict-x.otf\n"), None);
        assert_eq!(pick_font_file(""), None);
        assert_eq!(font_file("/abs/Font.ttf"), Some(PathBuf::from("/abs/Font.ttf")));
    }

    #[test]
    fn font_can_be_set_and_inherits_from_builtin() {
        let mut book = ThemeBook::builtin_with_terminal_font(Some("Terminal Mono".into()));
        assert_eq!(book.for_class(Some("konsole")).font.as_deref(), Some("Terminal Mono"));
        book.merge_toml("[konsole]\naccent = \"#FF0000\"\n[mpv]\nfont = \"/x/Y.ttf\"\n");
        assert_eq!(
            book.for_class(Some("konsole")).font.as_deref(),
            Some("Terminal Mono"),
            "nadpisanie barwy nie gubi czcionki terminala"
        );
        assert_eq!(book.for_class(Some("mpv")).font.as_deref(), Some("/x/Y.ttf"));
        assert_eq!(book.for_class(Some("inne")).font, None, "reszta: wbudowana Alegreya");
    }

    #[test]
    fn missing_file_gives_builtin() {
        let book = ThemeBook::load(Path::new("/nieistniejacy/kolory.toml"));
        // czcionkę terminala czyta z maszyny, więc porównujemy same barwy
        let konsole = book.for_class(Some("konsole"));
        assert_eq!(konsole.background, Theme::TOKYO_NIGHT.background);
        assert_eq!(konsole.accent, Theme::TOKYO_NIGHT.accent);
    }
}
