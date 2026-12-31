//! Focused window under gamescope (Steam Deck, Gaming mode) and on plain X11 — TASK-49.
//!
//! Gamescope exposes two Xwaylands: `:0` — Steam (overlay, on-screen keyboard,
//! library), `:1` — the running application/game. Which one has focus is told by the atom
//! `GAMESCOPE_FOCUSED_APP` on the root of `:0`: value `769` (the Steam appid) = Steam itself
//! has focus, any other appid = an application on `:1`. The class of the focused window is read by
//! `xdotool getwindowfocus getwindowclassname` on the chosen display.
//!
//! A port of `focused_display()` / `focused_class()` from the old Python client (`diktilo.py`).
//! Commands are run by an injectable [`CommandRunner`] (tests without X), each with a timeout of
//! [`COMMAND_TIMEOUT`]. The single source of truth for choosing the display and window class: it is used
//! by the per-application gamepad button selection (`hotkey::pad`) and the `xdotool_gamescope`
//! pasting mode (`paste.rs`, TASK-50).
//!
//! A missing atom (Desktop mode) / a failed `xprop` has two explicit semantics ([`MissingAtom`]):
//! the gamepad asks [`focused_display`] → `None` (use `$DISPLAY`), pasting asks
//! [`gamescope_display`] → `:0` (as in `diktilo.py`).

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The Steam appid in `GAMESCOPE_FOCUSED_APP` — the Steam client itself has focus (`:0`).
pub const STEAM_APPID: &str = "769";
/// Steam's Xwayland under gamescope.
pub const STEAM_DISPLAY: &str = ":0";
/// Xwayland of the running application under gamescope.
pub const APP_DISPLAY: &str = ":1";
/// Timeout of a single command (`xprop`, `xdotool`), as in the Python version.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

/// Command runner: `display` = `Some(":N")` sets `DISPLAY`, `None` inherits the
/// environment. Returns stdout on exit code 0, otherwise `None` (no program,
/// error, timeout exceeded).
pub trait CommandRunner {
    fn run(&self, program: &str, args: &[&str], display: Option<&str>) -> Option<String>;

    /// Like [`Self::run`], but tells a timeout from a failure: after a timeout the command may have had its
    /// effect already, so it must not be replaced by another one that does the same.
    fn run_checked(&self, program: &str, args: &[&str], display: Option<&str>) -> Result<String, CommandError> {
        self.run(program, args, display).ok_or(CommandError::Failed)
    }
}

/// Why a command gave no output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandError {
    /// No program, exit code != 0 or unreadable output.
    Failed,
    /// Killed after the time limit; its effect is unknown.
    TimedOut,
}

/// Real system commands (with the [`COMMAND_TIMEOUT`] limit).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[&str], display: Option<&str>) -> Option<String> {
        self.run_checked(program, args, display).ok()
    }

    fn run_checked(&self, program: &str, args: &[&str], display: Option<&str>) -> Result<String, CommandError> {
        capture(program, args, display, COMMAND_TIMEOUT)
    }
}

/// Largest accepted stdout of a command; a program that prints more fails (closed pipe).
const MAX_OUTPUT_BYTES: u64 = 8 * 1024 * 1024;

/// Runs `program` for at most `timeout` and returns its stdout. Stdout is read in
/// a separate thread while the program runs: with more than a pipe buffer (64 KiB) of output it would otherwise
/// wait for us forever. Spawning is retried on ETXTBSY.
pub(crate) fn capture(
    program: impl AsRef<std::ffi::OsStr>,
    args: &[&str],
    display: Option<&str>,
    timeout: Duration,
) -> Result<String, CommandError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(d) = display {
        cmd.env("DISPLAY", d);
    }
    let mut child = crate::spawn_util::spawn_retry(&mut cmd).map_err(|_| CommandError::Failed)?;
    let stdout = child.stdout.take().ok_or(CommandError::Failed)?;
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(MAX_OUTPUT_BYTES).read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(if other.is_ok() { CommandError::TimedOut } else { CommandError::Failed });
            }
        }
    };
    if !status.success() {
        return Err(CommandError::Failed);
    }
    // a daemon forked by the program may keep stdout open: wait briefly, not until EOF
    let raw = rx.recv_timeout(Duration::from_millis(500)).map_err(|_| CommandError::Failed)?;
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// Display with focus under gamescope: `Some(":0")` (Steam has focus), `Some(":1")`
/// (an application), `None` — this is not gamescope (no `xprop`/X or no atom, e.g. Desktop
/// mode) and `DISPLAY` from the own environment must be used.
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

/// Display for the `xdotool_gamescope` pasting mode: like [`focused_display`], but a missing
/// atom / `xprop` → [`STEAM_DISPLAY`] (`:0`), like `focused_display()` in `diktilo.py`.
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

/// What to do when the `GAMESCOPE_FOCUSED_APP` atom is missing, `xprop` failed or the value is not
/// a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingAtom {
    /// This is not gamescope — `None`, the caller uses `DISPLAY` from its own environment (gamepad).
    InheritDisplay,
    /// Take Steam's Xwayland `:0` (the `xdotool_gamescope` pasting mode).
    SteamDisplay,
}

/// `xprop -root GAMESCOPE_FOCUSED_APP` on `:0` (stdout or `None`).
fn query_focused_app(runner: &dyn CommandRunner) -> Option<String> {
    runner.run(
        "xprop",
        &["-root", "GAMESCOPE_FOCUSED_APP"],
        Some(STEAM_DISPLAY),
    )
}

/// Choosing the display from `xprop` output (a pure function; `None` = query failed):
/// appid [`STEAM_APPID`] → `:0`, other appid → `:1`, missing/not a number → per `missing`.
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

/// The appid from the output of `xprop -root GAMESCOPE_FOCUSED_APP`
/// (`GAMESCOPE_FOCUSED_APP(CARDINAL) = 1234`). `None` when the atom is missing
/// (`GAMESCOPE_FOCUSED_APP:  not found.`) or the value is not a number.
pub fn parse_focused_app(xprop_out: &str) -> Option<String> {
    let last = xprop_out.split_whitespace().last()?;
    (!last.is_empty() && last.bytes().all(|b| b.is_ascii_digit())).then(|| last.to_owned())
}

/// Class of the focused window (lowercase, e.g. `konsole`, `vivaldi-stable`) on display
/// `display` (`None` = `DISPLAY` from env). `None` when it cannot be determined.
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

/// Title of the focused window (`xdotool getwindowfocus getwindowname`, letter case as in the window);
/// `None` when it cannot be determined or is empty. Feedback (TASK-64) uses it to tell the Spektilo/Kinetoskopo
/// library hosts apart from a plain mpv.
pub fn focused_title_with(runner: &dyn CommandRunner, display: Option<&str>) -> Option<String> {
    let out = runner.run("xdotool", &["getwindowfocus", "getwindowname"], display)?;
    let title = out.trim().to_owned();
    (!title.is_empty()).then_some(title)
}

/// Shortcut: class of the focused window on the display chosen by [`focused_display_with`].
pub fn focused_app_class_with(runner: &dyn CommandRunner) -> Option<String> {
    let display = focused_display_with(runner);
    focused_class_with(runner, display.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_larger_than_the_pipe_buffer_is_read_whole() {
        let started = Instant::now();
        let out = SystemRunner
            .run("sh", &["-c", "head -c 300000 /dev/zero | tr '\\0' x"], None)
            .expect("the program must not hang on a full pipe");
        assert_eq!(out.len(), 300_000);
        assert!(started.elapsed() < COMMAND_TIMEOUT);
    }

    #[test]
    fn failing_missing_and_hanging_programs_give_none() {
        assert_eq!(SystemRunner.run("sh", &["-c", "echo x; exit 3"], None), None);
        assert_eq!(SystemRunner.run("/nonexistent/diktilo-tool", &[], None), None);
        assert_eq!(
            capture("sleep", &["30"], None, Duration::from_millis(100)),
            Err(CommandError::TimedOut)
        );
    }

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
