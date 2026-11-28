//! Okno z fokusem pod gamescope (Steam Deck, tryb Gaming) i na zwykłym X11 — TASK-49.
//!
//! Gamescope wystawia dwa Xwaylandy: `:0` — Steam (overlay, klawiatura ekranowa,
//! biblioteka), `:1` — uruchomiona aplikacja/gra. Który ma fokus, mówi atom
//! `GAMESCOPE_FOCUSED_APP` na korzeniu `:0`: wartość `769` (appid Steama) = fokus ma sam
//! Steam, każdy inny appid = aplikacja na `:1`. Klasę okna z fokusem czyta
//! `xdotool getwindowfocus getwindowclassname` na wybranym wyświetlaczu.
//!
//! Port `focused_display()` / `focused_class()` z `~/aparati/steamdeck/diktilo-deck/diktilo.py`.
//! Polecenia uruchamia wstrzykiwalny [`CommandRunner`] (testy bez X), każde z limitem
//! [`COMMAND_TIMEOUT`]. Jedyne źródło prawdy dla wyboru wyświetlacza i klasy okna: używa
//! go wybór przycisków pada per aplikacja (`hotkey::pad`) i tryb wklejania
//! `xdotool_gamescope` (`paste.rs`, TASK-50).
//!
//! Brak atomu (tryb Desktop) / nieudane `xprop` ma dwie jawne semantyki ([`MissingAtom`]):
//! pad pyta [`focused_display`] → `None` (użyj `$DISPLAY`), wklejanie pyta
//! [`gamescope_display`] → `:0` (jak `diktilo.py`).

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Appid Steama w `GAMESCOPE_FOCUSED_APP` — fokus ma sam klient Steam (`:0`).
pub const STEAM_APPID: &str = "769";
/// Xwayland Steama pod gamescope.
pub const STEAM_DISPLAY: &str = ":0";
/// Xwayland uruchomionej aplikacji pod gamescope.
pub const APP_DISPLAY: &str = ":1";
/// Limit czasu jednego polecenia (`xprop`, `xdotool`), jak w Pythonie.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

/// Wykonawca poleceń: `display` = `Some(":N")` ustawia `DISPLAY`, `None` dziedziczy
/// środowisko. Zwraca stdout przy kodzie wyjścia 0, inaczej `None` (brak programu,
/// błąd, przekroczony czas).
pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str], display: Option<&str>) -> Option<String>;
}

/// Prawdziwe polecenia systemowe (z limitem [`COMMAND_TIMEOUT`]).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[&str], display: Option<&str>) -> Option<String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(d) = display {
            cmd.env("DISPLAY", d);
        }
        let mut child = cmd.spawn().ok()?;
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };
        let mut out = String::new();
        child.stdout.take()?.read_to_string(&mut out).ok()?;
        status.success().then_some(out)
    }
}

/// Wyświetlacz z fokusem pod gamescope: `Some(":0")` (fokus ma Steam), `Some(":1")`
/// (aplikacja), `None` — to nie gamescope (brak `xprop`/X albo brak atomu, np. tryb
/// Desktop) i trzeba użyć `DISPLAY` z własnego środowiska.
pub fn focused_display() -> Option<String> {
    focused_display_with(&SystemRunner)
}

pub fn focused_display_with(runner: &dyn CommandRunner) -> Option<String> {
    display_from_xprop(
        query_focused_app(runner).as_deref(),
        MissingAtom::InheritDisplay,
    )
    .map(str::to_owned)
}

/// Wyświetlacz dla trybu wklejania `xdotool_gamescope`: jak [`focused_display`], ale brak
/// atomu / `xprop` → [`STEAM_DISPLAY`] (`:0`), jak `focused_display()` w `diktilo.py`.
pub fn gamescope_display() -> &'static str {
    gamescope_display_with(&SystemRunner)
}

pub fn gamescope_display_with(runner: &dyn CommandRunner) -> &'static str {
    display_from_xprop(
        query_focused_app(runner).as_deref(),
        MissingAtom::SteamDisplay,
    )
    .unwrap_or(STEAM_DISPLAY)
}

/// Co zrobić, gdy atomu `GAMESCOPE_FOCUSED_APP` nie ma, `xprop` zawiódł albo wartość nie
/// jest liczbą.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingAtom {
    /// To nie gamescope — `None`, wołający używa `DISPLAY` z własnego środowiska (pad).
    InheritDisplay,
    /// Przyjmij Xwaylanda Steama `:0` (tryb wklejania `xdotool_gamescope`).
    SteamDisplay,
}

/// `xprop -root GAMESCOPE_FOCUSED_APP` na `:0` (stdout albo `None`).
fn query_focused_app(runner: &dyn CommandRunner) -> Option<String> {
    runner.run(
        "xprop",
        &["-root", "GAMESCOPE_FOCUSED_APP"],
        Some(STEAM_DISPLAY),
    )
}

/// Wybór wyświetlacza z wyjścia `xprop` (czysta funkcja; `None` = zapytanie nieudane):
/// appid [`STEAM_APPID`] → `:0`, inny appid → `:1`, brak/nie-liczba → wg `missing`.
pub fn display_from_xprop(xprop_out: Option<&str>, missing: MissingAtom) -> Option<&'static str> {
    match xprop_out.and_then(parse_focused_app) {
        Some(appid) if appid == STEAM_APPID => Some(STEAM_DISPLAY),
        Some(_) => Some(APP_DISPLAY),
        None => match missing {
            MissingAtom::InheritDisplay => None,
            MissingAtom::SteamDisplay => Some(STEAM_DISPLAY),
        },
    }
}

/// Appid z wyjścia `xprop -root GAMESCOPE_FOCUSED_APP`
/// (`GAMESCOPE_FOCUSED_APP(CARDINAL) = 1234`). `None`, gdy atomu nie ma
/// (`GAMESCOPE_FOCUSED_APP:  not found.`) albo wartość nie jest liczbą.
pub fn parse_focused_app(xprop_out: &str) -> Option<String> {
    let last = xprop_out.split_whitespace().last()?;
    (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit())).then(|| last.to_owned())
}

/// Klasa okna z fokusem (małymi literami, np. `konsole`, `vivaldi-stable`) na wyświetlaczu
/// `display` (`None` = `DISPLAY` z env). `None`, gdy nie da się jej ustalić.
pub fn focused_class(display: Option<&str>) -> Option<String> {
    focused_class_with(&SystemRunner, display)
}

pub fn focused_class_with(runner: &dyn CommandRunner, display: Option<&str>) -> Option<String> {
    let out = runner.run(
        "xdotool",
        &["getwindowfocus", "getwindowclassname"],
        display,
    )?;
    let class = out.trim().to_lowercase();
    (!class.is_empty()).then_some(class)
}

/// Tytuł okna z fokusem (`xdotool getwindowfocus getwindowname`, wielkość liter jak w oknie);
/// `None`, gdy go nie da się ustalić albo jest pusty. Fidbek (TASK-64) po nim odróżnia hosty
/// bibliotek Spektilo/Kinetoskopo od zwykłego mpv.
pub fn focused_title_with(runner: &dyn CommandRunner, display: Option<&str>) -> Option<String> {
    let out = runner.run("xdotool", &["getwindowfocus", "getwindowname"], display)?;
    let title = out.trim().to_owned();
    (!title.is_empty()).then_some(title)
}

/// Skrót: klasa okna z fokusem na wyświetlaczu wybranym przez [`focused_display_with`].
pub fn focused_app_class_with(runner: &dyn CommandRunner) -> Option<String> {
    let display = focused_display_with(runner);
    focused_class_with(runner, display.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xprop_output() {
        assert_eq!(
            parse_focused_app("GAMESCOPE_FOCUSED_APP(CARDINAL) = 769\n").as_deref(),
            Some("769")
        );
        assert_eq!(
            parse_focused_app("GAMESCOPE_FOCUSED_APP:  not found.\n"),
            None
        );
        assert_eq!(parse_focused_app(""), None);
    }
}
