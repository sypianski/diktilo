//! Geometry of the recording panel (`recorder.html`, TASK-52/55) and the window layout mode (TASK-65.5).

/// Label of the main window.
pub const MAIN_LABEL: &str = "main";
/// Label of the recording panel.
pub const RECORDER_LABEL: &str = "recorder";
/// Panel size in logical pixels (like `tauri.conf.json`).
pub const RECORDER_SIZE: (f64, f64) = (500.0, 170.0);
/// Panel distance from the bottom edge of the monitor (logical px).
pub const RECORDER_BOTTOM_MARGIN: f64 = 24.0;

/// Environment variable forcing the window layout mode: `deck` or `desktop` (TASK-65.5).
pub const UI_MODE_ENV: &str = "DIKTILO_UI";

/// Layout mode of the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiMode {
    /// Regular Linux: a 900x600 window with decorations, a recording panel.
    Desktop,
    /// Steam Deck in game mode: 1280x800 fullscreen, no scrolling, no recording panel
    /// (the overlay is shown by the systemd service).
    Deck,
}

impl UiMode {
    /// Value passed to the UI (`window.__DIKTILO_UI__`, `?ui=`).
    pub fn as_str(self) -> &'static str {
        match self {
            UiMode::Desktop => "desktop",
            UiMode::Deck => "deck",
        }
    }

    /// Script injected into the WebView before the page scripts (`ui/js/deck-init.js` reads it).
    pub fn init_script(self) -> String {
        format!("window.__DIKTILO_UI__ = {:?};", self.as_str())
    }
}

/// Whether we run under gamescope (Gaming Mode on the Deck). `env` = reading an environment variable.
pub fn is_gamescope(env: impl Fn(&str) -> Option<String>) -> bool {
    env("GAMESCOPE_WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || env("XDG_CURRENT_DESKTOP")
            .map(|d| d.to_ascii_lowercase().contains("gamescope"))
            .unwrap_or(false)
}

/// Layout mode: explicitly `DIKTILO_UI=deck|desktop` (case-insensitive), otherwise
/// automatically Deck under gamescope. An unknown value = as absent (automatic detection).
pub fn ui_mode(env: impl Fn(&str) -> Option<String>) -> UiMode {
    match env(UI_MODE_ENV)
        .map(|v| v.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("deck") => UiMode::Deck,
        Some("desktop") => UiMode::Desktop,
        _ if is_gamescope(&env) => UiMode::Deck,
        _ => UiMode::Desktop,
    }
}

/// [`ui_mode`] for the process's current environment.
pub fn ui_mode_from_env() -> UiMode {
    ui_mode(|k| std::env::var(k).ok())
}

/// Panel position (physical px): centred horizontally, `margin` above the bottom edge of the monitor.
/// `monitor_pos`/`monitor_size` in physical px, `win`/`margin` in logical, `scale` = the scale.
pub fn recorder_position(
    monitor_pos: (i32, i32),
    monitor_size: (u32, u32),
    scale: f64,
    win: (f64, f64),
    margin: f64,
) -> (i32, i32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let w = (win.0 * scale).round() as i64;
    let h = (win.1 * scale).round() as i64;
    let m = (margin * scale).round() as i64;
    let (mw, mh) = (i64::from(monitor_size.0), i64::from(monitor_size.1));
    let x = i64::from(monitor_pos.0) + ((mw - w) / 2).max(0);
    let y = i64::from(monitor_pos.1) + (mh - h - m).max(0);
    (
        x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deck_screen_centered_bottom() {
        // Deck: 1280x800, scale 1
        assert_eq!(
            recorder_position((0, 0), (1280, 800), 1.0, RECORDER_SIZE, 24.0),
            (390, 606)
        );
        // 4K, scale 2, a second monitor with an offset
        assert_eq!(
            recorder_position((1920, 0), (3840, 2160), 2.0, RECORDER_SIZE, 24.0),
            (1920 + 1420, 2160 - 340 - 48)
        );
        // monitor too small / bad scale — no negative offsets
        assert_eq!(
            recorder_position((0, 0), (300, 100), f64::NAN, RECORDER_SIZE, 24.0),
            (0, 0)
        );
    }

    fn envs<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn ui_mode_desktop_by_default() {
        assert_eq!(ui_mode(envs(&[])), UiMode::Desktop);
        assert_eq!(
            ui_mode(envs(&[("XDG_CURRENT_DESKTOP", "KDE")])),
            UiMode::Desktop
        );
        assert_eq!(
            ui_mode(envs(&[("GAMESCOPE_WAYLAND_DISPLAY", "")])),
            UiMode::Desktop
        );
        assert_eq!(
            ui_mode(envs(&[("DIKTILO_UI", "cokolwiek")])),
            UiMode::Desktop
        );
        assert!(!is_gamescope(envs(&[("XDG_CURRENT_DESKTOP", "KDE")])));
    }

    #[test]
    fn ui_mode_deck_under_gamescope() {
        assert_eq!(
            ui_mode(envs(&[("GAMESCOPE_WAYLAND_DISPLAY", "gamescope-0")])),
            UiMode::Deck
        );
        assert_eq!(
            ui_mode(envs(&[("XDG_CURRENT_DESKTOP", "gamescope")])),
            UiMode::Deck
        );
        assert_eq!(
            ui_mode(envs(&[("XDG_CURRENT_DESKTOP", "KDE:Gamescope")])),
            UiMode::Deck
        );
    }

    #[test]
    fn ui_mode_explicit_wins() {
        assert_eq!(ui_mode(envs(&[("DIKTILO_UI", "deck")])), UiMode::Deck);
        assert_eq!(ui_mode(envs(&[("DIKTILO_UI", " DECK ")])), UiMode::Deck);
        assert_eq!(
            ui_mode(envs(&[
                ("DIKTILO_UI", "desktop"),
                ("GAMESCOPE_WAYLAND_DISPLAY", "gamescope-0")
            ])),
            UiMode::Desktop
        );
        assert_eq!(
            UiMode::Deck.init_script(),
            "window.__DIKTILO_UI__ = \"deck\";"
        );
    }
}
