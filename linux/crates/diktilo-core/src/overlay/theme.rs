//! Pill colours depending on the application the dictated text goes to.
//!
//! The pill should look like part of the window you are dictating in: in Konsole (and so in Herdr,
//! which runs in it) it is navy like the Tokyo Night theme and uses the terminal font, in
//! other applications the warm "Notch" from the Mac client with Alegreya stays. The application is recognised by the class of the focused window at the moment recording starts
//! ([`crate::focus::focused_app_class_with`]); five colours change (including the recording dot)
//! and the typeface, while the green check mark and the orange error stay the same in every application.
//!
//! Built-in colours come from [`ThemeBook::builtin`]; custom ones and overrides are loaded from
//! `kolory.toml` next to `config.toml` (section = window class in lowercase, optional fields):
//!
//! ```toml
//! [konsole]
//! background = "#1A1B26"
//! ink        = "#C0CAF5"
//! rule       = "#414868"
//! accent     = "#FF9E64"
//! rec        = "#F7768E"                             # recording dot
//! font       = "FantasqueSansM Nerd Font Mono"   # family name or path to a file
//! ```
//!
//! No font in the file? For `konsole` the name is taken from the default Konsole profile
//! ([`konsole_font_family`]), so the pill writes in the same typeface as the terminal and Herdr.
//!
//! The `konsole` colours are not hard-coded: at the start of recording [`live_terminal_theme`] asks
//! Konsole for the profile of the current session (and when that is not possible — for the default one from `konsolerc`), reads its
//! colour scheme and builds a theme from it ([`theme_from_scheme`]): background, text, line and recording
//! dot straight from the scheme, the accent from the bright "yellow" (`Color3Intense`) pushed toward
//! contrast with the background. Thanks to that the night and day profiles (switched by `sunilo`; Herdr
//! follows the terminal background, `theme.auto_switch`) each give their own accent. The built-in Tokyo Night is
//! only a fallback when the scheme cannot be read; `kolory.toml` overrides single fields.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::focus::{CommandRunner, SystemRunner};

type Rgb = [u8; 3];

/// Five colours and a typeface changed per application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// Pill background.
    pub background: Rgb,
    /// Label and transcription text.
    pub ink: Rgb,
    /// Dashed line above the text.
    pub rule: Rgb,
    /// The "Przetwarzam…" ("Processing…") arc and the wave bars.
    pub accent: Rgb,
    /// Recording dot.
    pub rec: Rgb,
    /// Typeface: a family name (resolved by fontconfig) or a path to a file
    /// (`/…`, `~/…`). `None` = the built-in Alegreya Sans.
    pub font: Option<String>,
}

impl Default for Theme {
    /// Warm "Notch" from the Mac client (charcoal, ink, amber).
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

/// How much the accent is dimmed in text that was already in the field: the share of the background in the mix.
/// Dark background → the accent darkens, light → it lightens, so old text is the same colour
/// as the new, just less vivid.
const ACCENT_DIM: f32 = 0.45;

/// Minimum contrast of the accent against the background (WCAG: 3:1 for a large/graphical element).
const ACCENT_MIN_CONTRAST: f32 = 3.0;

impl Theme {
    /// Accent dimmed toward the background ([`ACCENT_DIM`]): the colour of text that was in the field before
    /// dictation (new text has the full `accent`).
    pub fn dimmed(&self) -> Rgb {
        mix(self.accent, self.background, ACCENT_DIM)
    }

    /// Tokyo Night — the same scheme as Konsole's `TokyoNight.colorscheme` on the Deck.
    pub const TOKYO_NIGHT: Theme = Theme {
        background: [0x1A, 0x1B, 0x26],
        ink: [0xC0, 0xCA, 0xF5],
        rule: [0x41, 0x48, 0x68],
        accent: [0xFF, 0x9E, 0x64], // Tokyo Night orange: strong contrast to the navy and blue text
        rec: [0xF7, 0x76, 0x8E],    // Tokyo Night red — less loud than E5484D on navy
        font: None,
    };
}

/// A `kolory.toml` section; missing fields inherit from the built-in (or default) colours.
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

/// `#RRGGBB` or `RRGGBB`.
pub fn parse_hex(s: &str) -> Option<Rgb> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// Window class → colours.
#[derive(Debug, Clone)]
pub struct ThemeBook {
    by_class: BTreeMap<String, Theme>,
    /// Raw sections from `kolory.toml` — layered over the live colours from the terminal.
    patches: BTreeMap<String, ThemePatch>,
}

impl ThemeBook {
    /// Built-in colours only: the terminal (`konsole`), without reading anything from disk.
    pub fn builtin() -> Self {
        Self::builtin_with_terminal_font(None)
    }

    fn builtin_with_terminal_font(font: Option<String>) -> Self {
        let mut by_class = BTreeMap::new();
        by_class.insert("konsole".to_owned(), Theme { font, ..Theme::TOKYO_NIGHT });
        Self { by_class, patches: BTreeMap::new() }
    }

    /// Built-in colours (with the font from the Konsole profile) + `kolory.toml` (no file = just
    /// the built-in ones). A bad file or a bad section does not break the overlay: a warning in the log and it is skipped.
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

    /// Colours for a window class (`None` or an unknown class → defaults).
    pub fn for_class(&self, class: Option<&str>) -> Theme {
        class
            .and_then(|c| self.by_class.get(&c.to_lowercase()))
            .cloned()
            .unwrap_or_default()
    }

    /// Like [`Self::for_class`], but for the terminal (`konsole`) the colours come from `live` — the colour
    /// scheme that is currently in use — and not from the built-in Tokyo Night. A field from
    /// `kolory.toml` still wins; the font stays the one from the theme (Konsole profile / file).
    /// `live` returns `None` (we do not know which scheme) → colours as in `for_class`.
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

/// Terminal theme from the colour scheme of the profile in which the focused Konsole is running now.
/// Profile: `Session.profile` of the current session over D-Bus (set by `sunilo` on the change of
/// day and night), and when Konsole does not answer — `DefaultProfile` from `konsolerc`. `None` = could
/// not reach the scheme (then the built-in Tokyo Night).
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

/// Whether the default Konsole profile has a dark background (for the Diktilo window theme on the Deck, TASK-80).
/// The window has focus, so `Session.profile` is out of the question (Konsole does not have focus) — we read
/// `DefaultProfile` from `konsolerc`, which `sunilo` switches together with the open sessions
/// (`DeckJasny` by day, `Deck` by night). `None` = no profile or scheme: the window stays
/// on the system theme.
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

/// A scheme background darker than half the luminance = a dark scheme. No `[Background]` = `None`.
pub fn scheme_is_dark(text: &str) -> Option<bool> {
    scheme_color(text, "Background").map(|bg| luminance(bg) < 0.5)
}

/// Name of the profile of the current focused Konsole session (`Session.profile` over D-Bus).
fn active_profile(runner: &dyn CommandRunner, display: &str) -> Option<String> {
    let (service, path) = crate::paste::konsole_session(runner, display).ok()?;
    let out = runner.run(
        "busctl",
        &["--user", "--", "call", &service, &path, "org.kde.konsole.Session", "profile"],
        None,
    )?;
    parse_busctl_string(&out).filter(|p| safe_name(p))
}

/// Name of the default profile (without `.profile`) from `konsolerc`.
fn default_profile_name() -> Option<String> {
    let rc = std::fs::read_to_string(dirs::config_dir()?.join("konsolerc")).ok()?;
    let file = parse_default_profile(&rc)?;
    Some(file.strip_suffix(".profile").unwrap_or(&file).to_owned())
}

/// File name without a path (the profile and scheme go to `join`).
fn safe_name(s: &str) -> bool {
    !s.is_empty() && !s.contains('/') && !s.contains("..") && !s.contains('\0')
}

/// `s "TokyoNightDay"` from the `busctl call` reply → `TokyoNightDay`.
pub fn parse_busctl_string(out: &str) -> Option<String> {
    let rest = out.trim().strip_prefix("s ")?.trim();
    let inner = rest.strip_prefix('"')?.strip_suffix('"')?;
    Some(inner.to_owned())
}

/// `ColorScheme=TokyoNight` from a `.profile` file.
pub fn parse_profile_scheme(profile: &str) -> Option<String> {
    profile
        .lines()
        .find_map(|l| l.strip_prefix("ColorScheme="))
        .map(|v| v.trim().to_owned())
        .filter(|v| safe_name(v))
}

/// `Color=r,g,b` from the `[section]` section of a `.colorscheme` file.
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

/// Theme from a Konsole scheme: background, text, line (`Color0Intense`) and recording dot
/// (`Color1`) straight; the accent from `Color3Intense` (`Color3` when missing), pushed to a 3:1
/// contrast against the background. No background or text = `None` (an unreadable scheme).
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

/// Mix of `a` with `b`: `t` = the share of `b` (0 → `a`, 1 → `b`).
fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (f32::from(x) * (1.0 - t) + f32::from(y) * t).round() as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
}

/// WCAG 2.x relative luminance.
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

/// `color`, and if the contrast against `background` is too small — moved away from the background (toward white on
/// dark, toward black on light) by the minimum needed to reach `min`; the hue stays.
fn with_contrast(color: Rgb, background: Rgb, min: f32) -> Rgb {
    let toward = if luminance(background) < 0.5 { [255, 255, 255] } else { [0, 0, 0] };
    (0..=20)
        .map(|i| mix(color, toward, i as f32 / 20.0))
        .find(|c| contrast(*c, background) >= min)
        .unwrap_or(toward)
}

/// Font family from the default Konsole profile (`konsolerc` → `DefaultProfile` → `Font=`).
pub fn konsole_font_family() -> Option<String> {
    let rc = std::fs::read_to_string(dirs::config_dir()?.join("konsolerc")).ok()?;
    let profile = parse_default_profile(&rc)?;
    let text = std::fs::read_to_string(dirs::data_dir()?.join("konsole").join(profile)).ok()?;
    parse_profile_font_family(&text)
}

/// `DefaultProfile=Deck.profile` from `konsolerc`.
pub fn parse_default_profile(konsolerc: &str) -> Option<String> {
    konsolerc
        .lines()
        .find_map(|l| l.strip_prefix("DefaultProfile="))
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty() && !v.contains('/') && !v.contains(".."))
}

/// `Font=FantasqueSansM Nerd Font Mono,16,-1,5,…` from the profile → family (the field before the first
/// comma).
pub fn parse_profile_font_family(profile: &str) -> Option<String> {
    profile
        .lines()
        .find_map(|l| l.strip_prefix("Font="))
        .and_then(|v| v.split(',').next())
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty())
}

/// Font file for `font` from the theme: a path (`/…`, `~/…`) or a family resolved by
/// `fc-list` (a regular face, without Syncthing `sync-conflict` copies). `None` = not found.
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

/// From the output of `fc-list -f '%{file}\n'` picks a TTF/OTF file, skipping synchronization
/// conflict copies.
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
        // `sunilo` schemes: night = TokyoNight (dark), day = TokyoNightDay (light)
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
        // yellow almost like the light background: invisible without correction
        let pale = [235, 230, 200];
        let bg = [225, 226, 231];
        assert!(contrast(pale, bg) < ACCENT_MIN_CONTRAST);
        let fixed = with_contrast(pale, bg, ACCENT_MIN_CONTRAST);
        assert!(contrast(fixed, bg) >= ACCENT_MIN_CONTRAST);
        // good contrast stays untouched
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
        // a kolory.toml field wins over the terminal palette, the rest follows the terminal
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
        // the terminal font is read from the machine, so we compare only the colours
        let konsole = book.for_class(Some("konsole"));
        assert_eq!(konsole.background, Theme::TOKYO_NIGHT.background);
        assert_eq!(konsole.accent, Theme::TOKYO_NIGHT.accent);
    }
}
