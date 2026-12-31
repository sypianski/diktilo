//! Pasting the transcript into the active window (TASK-42).
//!
//! Overriding principle: **the text is never lost**. It always goes to the clipboard first
//! (a safety net, as on macOS), and only then do we try to "type" or paste it.
//! Each step is independent — a clipboard failure does not block the typing attempt, and a typing
//! failure does not undo the clipboard. [`PasteOutcome`] says plainly what succeeded and what did not.
//!
//! The backends are **subprocesses** (no linking of system libraries), detected at runtime:
//!
//! | Session | Clipboard | Typing / pasting |
//! |---|---|---|
//! | Wayland | `wl-copy` | `wtype`, then `ydotool` |
//! | X11 | `xclip`, then `xsel` | `xdotool`, then `ydotool` |
//! | unknown | all of the above | `wtype`, `xdotool`, `ydotool` |
//!
//! The text is passed via **stdin** (clipboard, `ydotool type`, `xdotool type`) or
//! as a single `argv` argument after `--` (`wtype`, `busctl ... sendText` to Konsole — argv is
//! visible in `/proc/<pid>/cmdline` to other users of the machine, so these two paths assume a
//! single-user device, like the Steam Deck; disable them with `DIKTILO_DBUS_SEND=`). Never through
//! the shell (`sh -c`).
//! tokio does not have the `process` feature, so subprocesses go through `std::process`
//! in `spawn_blocking`.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::focus::{capture, CommandError, CommandRunner, MissingAtom};

/// Variable overriding (instead of `PATH`) the list of directories where we look for tools.
pub const TOOL_PATH_ENV: &str = "DIKTILO_PASTE_TOOL_PATH";

/// Max size of a single `wtype` argument (the kernel limit is 128 KiB per argument).
const WTYPE_CHUNK_BYTES: usize = 64 * 1024;

/// How to deliver the text to the active window (after saving it to the clipboard).
///
/// Default [`PasteMode::Type`]: works the same in terminals, editors and the browser,
/// does not depend on the given application's paste shortcut and does not require the clipboard to have
/// "arrived" in the application yet. Downside: newline characters are typed as Enter (in messengers it will send
/// the message) — then choose `ctrl_v`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteMode {
    /// Simulating keyboard typing (`wtype -- text`, `xdotool type`, `ydotool type`).
    #[default]
    Type,
    /// Simulating the paste shortcut ([`PasteShortcut`]) — the text is taken from the clipboard.
    CtrlV,
    /// Clipboard only, no simulated keys.
    ClipboardOnly,
    /// Steam Deck in Gaming mode (TASK-50): no Wayland tools, the text goes through
    /// `xdotool type` to gamescope's Xwayland chosen by `GAMESCOPE_FOCUSED_APP`
    /// ([`select_gamescope_display`]). Clipboard still first.
    XdotoolGamescope,
}

/// Paste shortcut used in [`PasteMode::CtrlV`] mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteShortcut {
    /// Ctrl+V (most applications).
    #[default]
    CtrlV,
    /// Ctrl+Shift+V (terminals, e.g. Konsole, where Ctrl+V does not paste).
    CtrlShiftV,
}

/// Graphical session type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    Wayland,
    X11,
    Unknown,
}

/// Known external tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tool {
    WlCopy,
    Xclip,
    Xsel,
    Wtype,
    Ydotool,
    Xdotool,
}

impl Tool {
    /// Executable file name.
    pub fn name(self) -> &'static str {
        match self {
            Tool::WlCopy => "wl-copy",
            Tool::Xclip => "xclip",
            Tool::Xsel => "xsel",
            Tool::Wtype => "wtype",
            Tool::Ydotool => "ydotool",
            Tool::Xdotool => "xdotool",
        }
    }
}

/// Which paste step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteStep {
    Clipboard,
    Paste,
}

/// A failure of one step (or of one tool within a step).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteFailure {
    pub step: PasteStep,
    /// `None` = no tool was available.
    pub tool: Option<&'static str>,
    pub error: String,
}

/// Paste result — what succeeded and what did not (for notifications in TASK-43).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PasteOutcome {
    /// The text reached the clipboard.
    pub clipboard: bool,
    /// The clipboard tool that worked.
    pub clipboard_tool: Option<&'static str>,
    /// The tool that typed/pasted the text (`None` = not typed).
    pub pasted_with: Option<&'static str>,
    /// Typing was interrupted (`pasted_with` is then `None`): the window may already have a part of the text, so no
    /// other tool was tried.
    pub partial: bool,
    /// All failed attempts, in order.
    pub failures: Vec<PasteFailure>,
}

impl PasteOutcome {
    /// The text is in the clipboard but was not typed (the user must paste manually).
    pub fn clipboard_only(&self) -> bool {
        self.clipboard && self.pasted_with.is_none()
    }

    /// Readable summary of the failures (empty when there were none).
    pub fn failure_summary(&self) -> String {
        self.failures
            .iter()
            .map(|f| {
                let step = match f.step {
                    PasteStep::Clipboard => "schowek",
                    PasteStep::Paste => "wklejenie",
                };
                format!("{step} [{}]: {}", f.tool.unwrap_or("-"), f.error)
            })
            .collect::<Vec<_>>()
            .join("; ")
    }
}

// ---------------------------------------------------------------------------
// Environment detection (pure functions)
// ---------------------------------------------------------------------------

fn env_set(env: &HashMap<String, String>, key: &str) -> bool {
    env.get(key).is_some_and(|v| !v.is_empty())
}

/// Recognizes the session from `XDG_SESSION_TYPE`, `WAYLAND_DISPLAY`, `DISPLAY`.
/// `XDG_SESSION_TYPE` takes precedence; then `WAYLAND_DISPLAY` (because under Wayland
/// `DISPLAY` is often set too, by XWayland), and finally `DISPLAY`.
pub fn detect_session(env: &HashMap<String, String>) -> Session {
    match env.get("XDG_SESSION_TYPE").map(|s| s.to_ascii_lowercase()) {
        Some(t) if t == "wayland" => return Session::Wayland,
        Some(t) if t == "x11" => return Session::X11,
        _ => {}
    }
    if env_set(env, "WAYLAND_DISPLAY") {
        Session::Wayland
    } else if env_set(env, "DISPLAY") {
        Session::X11
    } else {
        Session::Unknown
    }
}

/// Order of clipboard tools for the session (available ones only).
pub fn clipboard_candidates(session: Session, available: &[Tool]) -> Vec<Tool> {
    let order: &[Tool] = match session {
        Session::Wayland => &[Tool::WlCopy],
        Session::X11 => &[Tool::Xclip, Tool::Xsel],
        Session::Unknown => &[Tool::WlCopy, Tool::Xclip, Tool::Xsel],
    };
    order
        .iter()
        .copied()
        .filter(|t| available.contains(t))
        .collect()
}

/// Order of paste tools for the session (available ones only).
pub fn paste_candidates(session: Session, available: &[Tool]) -> Vec<Tool> {
    let order: &[Tool] = match session {
        Session::Wayland => &[Tool::Wtype, Tool::Ydotool],
        Session::X11 => &[Tool::Xdotool, Tool::Ydotool],
        Session::Unknown => &[Tool::Wtype, Tool::Xdotool, Tool::Ydotool],
    };
    order
        .iter()
        .copied()
        .filter(|t| available.contains(t))
        .collect()
}

const ALL_TOOLS: [Tool; 6] = [
    Tool::WlCopy,
    Tool::Xclip,
    Tool::Xsel,
    Tool::Wtype,
    Tool::Ydotool,
    Tool::Xdotool,
];

/// Looks for the executable `name` in the directories `dirs`.
pub fn find_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    dirs.iter().map(|d| d.join(name)).find(|p| {
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    })
}

// ---------------------------------------------------------------------------
// Tool invocations
// ---------------------------------------------------------------------------

/// A single subprocess run.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Invocation {
    args: Vec<OsString>,
    stdin: Option<Vec<u8>>,
}

fn args(a: &[&str]) -> Vec<OsString> {
    a.iter().map(OsString::from).collect()
}

fn clipboard_invocation(tool: Tool, text: &str) -> Invocation {
    let a = match tool {
        Tool::Xclip => args(&["-selection", "clipboard"]),
        Tool::Xsel => args(&["-ib"]),
        _ => Vec::new(), // wl-copy reads stdin
    };
    Invocation {
        args: a,
        stdin: Some(text.as_bytes().to_vec()),
    }
}

/// Splits the text into chunks ≤ `max` bytes at character boundaries.
fn chunk_str(text: &str, max: usize) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while rest.len() > max {
        let mut cut = max;
        while !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        let (head, tail) = rest.split_at(cut);
        out.push(head);
        rest = tail;
    }
    if !rest.is_empty() || out.is_empty() {
        out.push(rest);
    }
    out
}

fn paste_invocations(
    tool: Tool,
    mode: PasteMode,
    shortcut: PasteShortcut,
    text: &str,
) -> Vec<Invocation> {
    let shift = shortcut == PasteShortcut::CtrlShiftV;
    match (tool, mode) {
        (_, PasteMode::ClipboardOnly) => Vec::new(),
        // gamescope: a separate path (`paste_gamescope`), because it needs DISPLAY and a window check.
        (_, PasteMode::XdotoolGamescope) => Vec::new(),
        (Tool::Wtype, PasteMode::Type) => chunk_str(text, WTYPE_CHUNK_BYTES)
            .into_iter()
            .map(|c| {
                let mut a = args(&["--"]);
                a.push(OsString::from(c));
                Invocation {
                    args: a,
                    stdin: None,
                }
            })
            .collect(),
        (Tool::Wtype, PasteMode::CtrlV) => {
            let a = if shift {
                args(&[
                    "-M", "ctrl", "-M", "shift", "-k", "v", "-m", "shift", "-m", "ctrl",
                ])
            } else {
                args(&["-M", "ctrl", "-k", "v", "-m", "ctrl"])
            };
            vec![Invocation {
                args: a,
                stdin: None,
            }]
        }
        (Tool::Ydotool, PasteMode::Type) => vec![Invocation {
            args: args(&["type", "--file", "-"]),
            stdin: Some(text.as_bytes().to_vec()),
        }],
        (Tool::Ydotool, PasteMode::CtrlV) => {
            // Linux key codes: ctrl=29, shift=42, v=47.
            let a = if shift {
                args(&["key", "29:1", "42:1", "47:1", "47:0", "42:0", "29:0"])
            } else {
                args(&["key", "29:1", "47:1", "47:0", "29:0"])
            };
            vec![Invocation {
                args: a,
                stdin: None,
            }]
        }
        (Tool::Xdotool, PasteMode::Type) => vec![Invocation {
            args: args(&["type", "--clearmodifiers", "--file", "-"]),
            stdin: Some(text.as_bytes().to_vec()),
        }],
        (Tool::Xdotool, PasteMode::CtrlV) => {
            let combo = if shift { "ctrl+shift+v" } else { "ctrl+v" };
            vec![Invocation {
                args: args(&["key", "--clearmodifiers", combo]),
                stdin: None,
            }]
        }
        _ => Vec::new(),
    }
}

/// Default time limit of a single paste subprocess (B6); typing gets more ([`typing_timeout`]).
pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(20);

use crate::spawn_util::spawn_retry;

/// Time limit of typing `chars` characters one by one: `base` plus a few times the default delay of the tool
/// (xdotool 8–12 ms per character, ydotool 40 ms). With a constant limit a long text was cut off halfway.
fn typing_timeout(tool: Tool, chars: usize, base: Duration) -> Duration {
    let per_char = match tool {
        Tool::Ydotool => Duration::from_millis(120),
        Tool::Xdotool => Duration::from_millis(40),
        _ => Duration::from_millis(10),
    };
    base + per_char.saturating_mul(u32::try_from(chars).unwrap_or(u32::MAX))
}

/// A failed run of a tool.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolError {
    message: String,
    /// Killed after the time limit: a part (or all) of its work may be done.
    timed_out: bool,
}

impl ToolError {
    fn failed(message: impl Into<String>) -> Self {
        Self { message: message.into(), timed_out: false }
    }
}

/// Runs the tool, passes stdin, waits for completion for at most `timeout`.
/// After the limit is exceeded the process is killed, and the result is an error with `timed_out`.
/// `quiet` — stdout/stderr to `/dev/null` (clipboard tools fork a daemon that
/// holds these descriptors, so waiting for their EOF would hang the call).
fn run(
    exe: &Path,
    inv: &Invocation,
    quiet: bool,
    timeout: Duration,
) -> std::result::Result<(), ToolError> {
    run_env(exe, inv, quiet, timeout, &[])
}

/// [`run`] with additional subprocess environment variables (e.g. `DISPLAY`).
fn run_env(
    exe: &Path,
    inv: &Invocation,
    quiet: bool,
    timeout: Duration,
    envs: &[(&str, &str)],
) -> std::result::Result<(), ToolError> {
    let mut cmd = Command::new(exe);
    cmd.args(&inv.args)
        .envs(envs.iter().copied())
        .stdin(if inv.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::null())
        .stderr(if quiet { Stdio::null() } else { Stdio::piped() });
    let mut child = spawn_retry(&mut cmd).map_err(|e| ToolError::failed(format!("uruchomienie: {e}")))?;
    let deadline = Instant::now() + timeout;

    // stdin in a separate thread: a tool that does not read cannot block us
    // on a full pipe (after kill() the write ends with BrokenPipe).
    let writer = match (&inv.stdin, child.stdin.take()) {
        (Some(data), Some(mut si)) => {
            let data = data.clone();
            Some(std::thread::spawn(move || si.write_all(&data)))
        }
        _ => None,
    };
    // stderr in a thread too (so a full pipe does not block the tool).
    let (err_tx, err_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    if let Some(mut se) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = std::io::Read::read_to_end(&mut se, &mut buf);
            let _ = err_tx.send(buf);
        });
    }

    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {}
            Err(e) => return Err(ToolError::failed(format!("oczekiwanie: {e}"))),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ToolError {
                message: format!("timeout po {} s (proces zabity)", timeout.as_secs_f32()),
                timed_out: true,
            });
        }
        std::thread::sleep(Duration::from_millis(5));
    };

    if let Some(w) = writer {
        // BrokenPipe = the tool closed its input early; the status decides the result.
        if let Ok(Err(e)) = w.join() {
            if e.kind() != std::io::ErrorKind::BrokenPipe && status.success() {
                return Err(ToolError::failed(format!("zapis na stdin: {e}")));
            }
        }
    }
    if status.success() {
        Ok(())
    } else {
        // A child daemon could hold stderr — we wait briefly, not until EOF.
        let raw = err_rx
            .recv_timeout(Duration::from_millis(200))
            .unwrap_or_default();
        let err = String::from_utf8_lossy(&raw);
        let err = err.trim();
        Err(ToolError::failed(if err.is_empty() {
            format!("kod wyjścia: {status}")
        } else {
            format!("kod wyjścia: {status} ({err})")
        }))
    }
}

// ---------------------------------------------------------------------------
// Gamescope (TASK-50): choosing the display and the window class
// ---------------------------------------------------------------------------

pub use crate::focus::STEAM_APPID;
/// Default list of window classes in which we do NOT type text (letters are shortcuts there);
/// overridden by the `DIKTILO_NO_TYPE` variable (comma-separated list), as in the Python client.
pub const DEFAULT_NO_TYPE: &str = "mpv";
/// Time limit of auxiliary queries (`xprop`, `xdotool getwindowfocus`).
const PROBE_TIMEOUT: Duration = crate::focus::COMMAND_TIMEOUT;

/// Chooses the Xwayland from the output of `xprop -root GAMESCOPE_FOCUSED_APP` (pure function) —
/// [`crate::focus::display_from_xprop`] with the semantics of [`MissingAtom::SteamDisplay`]:
/// `:0` when Steam has focus (AppID 769), when the query failed (`None`) or the
/// value is not a number (e.g. `not found.`); otherwise `:1` (the game/application window).
pub fn select_gamescope_display(xprop_output: Option<&str>) -> &'static str {
    crate::focus::display_from_xprop(xprop_output, MissingAtom::SteamDisplay)
        .unwrap_or(crate::focus::STEAM_DISPLAY)
}

/// A [`CommandRunner`] executor for `focus.rs`, looking for tools in the `Paster`'s directories
/// (`DIKTILO_PASTE_TOOL_PATH`/`PATH`, tests: fake scripts) instead of in the process `PATH`.
/// Runs with retries on ETXTBSY and the [`PROBE_TIMEOUT`] limit.
struct ToolDirsRunner<'a> {
    dirs: &'a [PathBuf],
}

impl CommandRunner for ToolDirsRunner<'_> {
    fn run(&self, program: &str, args: &[&str], display: Option<&str>) -> Option<String> {
        let exe = find_in_dirs(program, self.dirs)?;
        capture(&exe, args, display, PROBE_TIMEOUT).ok()
    }

    fn run_checked(
        &self,
        program: &str,
        args: &[&str],
        display: Option<&str>,
    ) -> std::result::Result<String, CommandError> {
        let exe = find_in_dirs(program, self.dirs).ok_or(CommandError::Failed)?;
        capture(&exe, args, display, PROBE_TIMEOUT)
    }
}

/// The focused display for `xdotool_gamescope` ([`crate::focus::gamescope_display_with`]:
/// `xprop` on `:0`; no `xprop`/atom = `:0`, as in Python), tools from `tool_dirs`.
pub fn gamescope_display(tool_dirs: &[PathBuf]) -> &'static str {
    crate::focus::gamescope_display_with(&ToolDirsRunner { dirs: tool_dirs })
}

/// Class of the focused window on the given display (lowercase; empty = unknown) —
/// [`crate::focus::focused_class_with`], tools from `tool_dirs`.
pub fn gamescope_focused_class(tool_dirs: &[PathBuf], display: &str) -> String {
    crate::focus::focused_class_with(&ToolDirsRunner { dirs: tool_dirs }, Some(display))
        .unwrap_or_default()
}

/// Whether the window class is on the comma-separated list (case-insensitive).
pub fn class_in_list(class: &str, list: &str) -> bool {
    !class.is_empty() && list.split(',').any(|c| c.trim().to_lowercase() == class)
}

/// Whether the window class is on the "do not type" list (`no_type` = comma-separated list).
pub fn is_no_type_class(class: &str, no_type: &str) -> bool {
    class_in_list(class, no_type)
}

/// Window classes to which the text goes **all at once** via D-Bus, instead of being typed character by
/// character (8 ms per character: 500 characters is 4 s). Overridden by the `DIKTILO_DBUS_SEND` variable (comma-separated
/// list; empty = always `xdotool type`).
pub const DEFAULT_DBUS_SEND: &str = "konsole";

/// Longer text does not safely fit in a single `busctl` argument; that goes through `xdotool`.
const DBUS_SEND_MAX_BYTES: usize = 60 * 1024;

/// Ids of the direct children of `parent` in the output of `busctl --list tree` (`/Windows/2` → 2).
fn object_ids(tree: &str, parent: &str) -> BTreeSet<u32> {
    tree.lines()
        .filter_map(|l| l.trim().strip_prefix(parent)?.parse().ok())
        .collect()
}

/// D-Bus path of the Konsole window with focus on `display`. One process may have several windows, and nothing on
/// `/Windows/<n>` says which X11 window it is; `/konsole/MainWindow_<m>` does (`winId`). Main windows take the
/// lowest free number and `/Windows` ids only grow, so the same set of numbers means the same windows. After some
/// windows were closed the sets may differ — then it is not known which window it is (`Err`).
fn konsole_window(runner: &dyn CommandRunner, display: &str, service: &str) -> std::result::Result<String, String> {
    let tree = runner
        .run("busctl", &["--user", "--list", "tree", service], None)
        .ok_or("Konsole nie podała listy okien (D-Bus niedostępny)")?;
    let windows = object_ids(&tree, "/Windows/");
    if windows.len() == 1 {
        return Ok(format!("/Windows/{}", windows.first().unwrap()));
    }
    let main = object_ids(&tree, "/konsole/MainWindow_");
    if windows.is_empty() || windows != main {
        return Err("nie wiem, które okno Konsole ma fokus".into());
    }
    let focused: u64 = runner
        .run("xdotool", &["getwindowfocus"], Some(display))
        .and_then(|o| o.trim().parse().ok())
        .ok_or("nie znam okna z fokusem")?;
    main.iter()
        .find(|n| {
            let path = format!("/konsole/MainWindow_{n}");
            runner
                .run("busctl", &["--user", "--", "call", service, &path, "org.kde.KMainWindow", "winId"], None)
                // reply: `x 4194311`
                .and_then(|o| o.split_whitespace().nth(1)?.parse::<u64>().ok())
                == Some(focused)
        })
        .map(|n| format!("/Windows/{n}"))
        .ok_or_else(|| "żadne okno Konsole nie ma fokusu".into())
}

/// D-Bus service and path of the current session in the Konsole window with focus on `display`
/// (`org.kde.konsole-<pid>`, `/Sessions/<n>`). The overlay uses this too, to ask about the profile.
pub(crate) fn konsole_session(runner: &dyn CommandRunner, display: &str) -> std::result::Result<(String, String), String> {
    let pid: u32 = runner
        .run("xdotool", &["getwindowfocus", "getwindowpid"], Some(display))
        .and_then(|o| o.trim().parse().ok())
        .ok_or("nie znam pid okna z fokusem")?;
    let service = format!("org.kde.konsole-{pid}");
    let window = konsole_window(runner, display, &service)?;
    let session: u32 = runner
        .run(
            "busctl",
            &["--user", "--", "call", &service, &window, "org.kde.konsole.Window", "currentSession"],
            None,
        )
        // reply: `i 1`
        .and_then(|o| o.split_whitespace().nth(1)?.parse().ok())
        .ok_or("Konsole nie podała bieżącej sesji (D-Bus niedostępny albo wyłączony)")?;
    Ok((service, format!("/Sessions/{session}")))
}

/// Inserts the whole `text` into the Konsole session with focus on `display` (`Session.sendText` over D-Bus).
/// Konsole refuses by default ("Security sensitive DBus API is disabled") — you have to enable
/// `EnableSecuritySensitiveDBusAPI=true` in the `[KonsoleWindow]` group in `konsolerc` and restart it.
/// `Err` without `timed_out` = nothing was inserted, the caller falls back to typing character by character.
/// `Err` with `timed_out` = Konsole did not answer in time and may still insert the text.
fn konsole_send_text(runner: &dyn CommandRunner, display: &str, text: &str) -> std::result::Result<(), ToolError> {
    if text.len() > DBUS_SEND_MAX_BYTES {
        return Err(ToolError::failed("tekst za długi na jeden argument"));
    }
    let (service, path) = konsole_session(runner, display).map_err(ToolError::failed)?;
    // `--` after `--user`: text starting with `-` must not be taken as a busctl option
    runner
        .run_checked(
            "busctl",
            &["--user", "--", "call", &service, &path, "org.kde.konsole.Session", "sendText", "s", text],
            None,
        )
        .map(|_| ())
        .map_err(|e| match e {
            CommandError::TimedOut => ToolError {
                message: "timeout: Konsole nie odpowiedziała na sendText".into(),
                timed_out: true,
            },
            CommandError::Failed => {
                ToolError::failed("Konsole odmówiła sendText (włącz EnableSecuritySensitiveDBusAPI w konsolerc)")
            }
        })
}

/// The `xdotool type` call for gamescope: the text ONLY via stdin (`--file -`),
/// so it is neither interpreted as an option, nor by the shell, nor subject to an argv limit.
fn gamescope_type_invocation(text: &str) -> Invocation {
    Invocation {
        args: args(&["type", "--delay", "8", "--file", "-"]),
        stdin: Some(text.as_bytes().to_vec()),
    }
}

// ---------------------------------------------------------------------------
// Paster
// ---------------------------------------------------------------------------

/// Pastes the text into the active window (clipboard first, then typing/pasting).
#[derive(Debug, Clone)]
pub struct Paster {
    mode: PasteMode,
    shortcut: PasteShortcut,
    env: HashMap<String, String>,
    /// Directories searched for tools.
    tool_dirs: Vec<PathBuf>,
    /// Time limit of a single subprocess (B6).
    timeout: Duration,
}

impl Paster {
    /// From the config and the real process environment. `DIKTILO_PASTE_TOOL_PATH` (if
    /// set) replaces `PATH` when looking for tools.
    pub fn from_config(config: &Config) -> Self {
        let env: HashMap<String, String> = std::env::vars().collect();
        let raw = env
            .get(TOOL_PATH_ENV)
            .filter(|v| !v.is_empty())
            .or_else(|| env.get("PATH"))
            .cloned()
            .unwrap_or_default();
        let tool_dirs = std::env::split_paths(&raw).collect();
        Self {
            mode: config.paste_mode,
            shortcut: config.paste_shortcut,
            env,
            tool_dirs,
            timeout: DEFAULT_TOOL_TIMEOUT,
        }
    }

    /// With an explicit environment and tool directories (tests, without touching the process).
    pub fn new(
        mode: PasteMode,
        shortcut: PasteShortcut,
        env: HashMap<String, String>,
        tool_dirs: Vec<PathBuf>,
    ) -> Self {
        Self {
            mode,
            shortcut,
            env,
            tool_dirs,
            timeout: DEFAULT_TOOL_TIMEOUT,
        }
    }

    /// Changes the time limit of a single subprocess (default 20 s).
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn session(&self) -> Session {
        detect_session(&self.env)
    }

    fn available(&self) -> Vec<(Tool, PathBuf)> {
        ALL_TOOLS
            .iter()
            .filter_map(|t| find_in_dirs(t.name(), &self.tool_dirs).map(|p| (*t, p)))
            .collect()
    }

    /// Clipboard → typing/pasting. `Err` only when nothing succeeded
    /// (neither clipboard nor paste); otherwise the details are in [`PasteOutcome`].
    pub async fn paste(&self, text: &str) -> Result<PasteOutcome> {
        let paster = self.clone();
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || paster.paste_blocking(&text))
            .await
            .map_err(|e| Error::Io(std::io::Error::other(format!("paste: {e}"))))?
    }

    /// Typing in gamescope mode: checks the window class, then `xdotool type` with `DISPLAY`.
    fn paste_gamescope(
        &self,
        tools: &[(Tool, PathBuf)],
        display: &str,
        text: &str,
        out: &mut PasteOutcome,
    ) {
        let fail = |out: &mut PasteOutcome, error: String| {
            out.failures.push(PasteFailure {
                step: PasteStep::Paste,
                tool: Some(Tool::Xdotool.name()),
                error,
            });
        };
        let Some((_, xdotool)) = tools.iter().find(|(t, _)| *t == Tool::Xdotool) else {
            out.failures.push(PasteFailure {
                step: PasteStep::Paste,
                tool: None,
                error: "brak xdotool (tryb xdotool_gamescope)".into(),
            });
            return;
        };
        let class = gamescope_focused_class(&self.tool_dirs, display);
        let no_type = self
            .env
            .get("DIKTILO_NO_TYPE")
            .map(String::as_str)
            .unwrap_or(DEFAULT_NO_TYPE);
        if is_no_type_class(&class, no_type) {
            fail(
                out,
                format!("okno „{class}” traktuje litery jako skróty — pominięto wpisywanie"),
            );
            return;
        }
        let dbus_send = self.env.get("DIKTILO_DBUS_SEND").map(String::as_str).unwrap_or(DEFAULT_DBUS_SEND);
        if class_in_list(&class, dbus_send) {
            match konsole_send_text(&ToolDirsRunner { dirs: &self.tool_dirs }, display, text) {
                Ok(()) => {
                    out.pasted_with = Some("konsole-dbus");
                    return;
                }
                // the whole text may still appear in the terminal — typing it again would double it
                Err(e) if e.timed_out => {
                    out.partial = true;
                    out.failures.push(PasteFailure {
                        step: PasteStep::Paste,
                        tool: Some("konsole-dbus"),
                        error: e.message,
                    });
                    return;
                }
                Err(e) => tracing::info!(
                    "wstawienie naraz przez D-Bus nie wyszło ({}) — wpisuję znak po znaku",
                    e.message
                ),
            }
        }
        let inv = gamescope_type_invocation(text);
        let limit = typing_timeout(Tool::Xdotool, text.chars().count(), self.timeout);
        match run_env(xdotool, &inv, false, limit, &[("DISPLAY", display)]) {
            Ok(()) => out.pasted_with = Some(Tool::Xdotool.name()),
            Err(e) => {
                out.partial = e.timed_out;
                fail(out, format!("{display}: {}", e.message));
            }
        }
    }

    fn paste_blocking(&self, text: &str) -> Result<PasteOutcome> {
        let tools = self.available();
        let names: Vec<Tool> = tools.iter().map(|(t, _)| *t).collect();
        let exe = |t: Tool| tools.iter().find(|(x, _)| *x == t).map(|(_, p)| p.clone());
        let session = self.session();
        let mut out = PasteOutcome::default();
        let gamescope = self.mode == PasteMode::XdotoolGamescope;
        // Gamescope: we choose the display once, before the clipboard (the `xprop` query itself
        // changes nothing); xclip/xsel get it as DISPLAY.
        let gs_display: Option<&'static str> =
            gamescope.then(|| gamescope_display(&self.tool_dirs));

        // 1. Clipboard — always first.
        let cands = if gamescope {
            // On the Deck in Gaming mode there is no user Wayland session: X11 first.
            [Tool::Xclip, Tool::Xsel, Tool::WlCopy]
                .into_iter()
                .filter(|t| names.contains(t))
                .collect()
        } else {
            clipboard_candidates(session, &names)
        };
        if cands.is_empty() {
            out.failures.push(PasteFailure {
                step: PasteStep::Clipboard,
                tool: None,
                error: "brak narzędzia schowka (wl-copy / xclip / xsel)".into(),
            });
        }
        for tool in cands {
            let Some(path) = exe(tool) else { continue };
            let clip_env: Vec<(&str, &str)> = match (gs_display, tool) {
                (Some(d), Tool::Xclip | Tool::Xsel) => vec![("DISPLAY", d)],
                _ => Vec::new(),
            };
            match run_env(
                &path,
                &clipboard_invocation(tool, text),
                true,
                self.timeout,
                &clip_env,
            ) {
                Ok(()) => {
                    out.clipboard = true;
                    out.clipboard_tool = Some(tool.name());
                    break;
                }
                Err(e) => out.failures.push(PasteFailure {
                    step: PasteStep::Clipboard,
                    tool: Some(tool.name()),
                    error: e.message,
                }),
            }
        }

        // 2a. Gamescope: a separate path (xdotool on the chosen display).
        if let Some(display) = gs_display {
            self.paste_gamescope(&tools, display, text, &mut out);
        }

        // 2. Typing / pasting (skipped in ClipboardOnly and in gamescope).
        if self.mode != PasteMode::ClipboardOnly && !gamescope {
            let cands = paste_candidates(session, &names);
            if cands.is_empty() {
                out.failures.push(PasteFailure {
                    step: PasteStep::Paste,
                    tool: None,
                    error: "brak narzędzia do wklejania (wtype / xdotool / ydotool)".into(),
                });
            }
            'tools: for tool in cands {
                let Some(path) = exe(tool) else { continue };
                let limit = match self.mode {
                    PasteMode::Type => typing_timeout(tool, text.chars().count(), self.timeout),
                    _ => self.timeout,
                };
                for (i, inv) in paste_invocations(tool, self.mode, self.shortcut, text).iter().enumerate() {
                    if let Err(e) = run(&path, inv, false, limit) {
                        out.failures.push(PasteFailure {
                            step: PasteStep::Paste,
                            tool: Some(tool.name()),
                            error: e.message,
                        });
                        // a part of the text may be in the window already (`i` > 0: earlier pieces surely are):
                        // another tool would type the beginning for the second time
                        if e.timed_out || i > 0 {
                            out.partial = true;
                            break 'tools;
                        }
                        continue 'tools;
                    }
                }
                out.pasted_with = Some(tool.name());
                break;
            }
        }

        if !out.clipboard && out.pasted_with.is_none() {
            let kind = if tools.is_empty() {
                std::io::ErrorKind::NotFound
            } else {
                std::io::ErrorKind::Other
            };
            return Err(Error::Io(std::io::Error::new(
                kind,
                format!("nie udało się wkleić tekstu: {}", out.failure_summary()),
            )));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    /// A stubbed executor: responds according to the program, records `busctl` calls.
    struct FakeRunner {
        pid: Option<&'static str>,
        session: Option<&'static str>,
        send_ok: bool,
        /// Output of `busctl --list tree`.
        tree: &'static str,
        /// X11 id of the focused window; `winId` of `MainWindow_<n>` is 100 + n.
        focused: &'static str,
        send_times_out: bool,
        calls: std::cell::RefCell<Vec<Vec<String>>>,
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[&str], _display: Option<&str>) -> Option<String> {
            self.calls.borrow_mut().push(std::iter::once(program).chain(args.iter().copied()).map(String::from).collect());
            match program {
                "xdotool" if args.contains(&"getwindowpid") => self.pid.map(String::from),
                "xdotool" => Some(self.focused.into()),
                "busctl" if args.contains(&"tree") => Some(self.tree.into()),
                "busctl" if args.contains(&"sendText") => self.send_ok.then(String::new),
                "busctl" if args.contains(&"winId") => {
                    let n = args.iter().find_map(|a| a.strip_prefix("/konsole/MainWindow_"))?;
                    Some(format!("x {}\n", 100 + n.parse::<u32>().unwrap()))
                }
                "busctl" => self.session.map(String::from),
                _ => None,
            }
        }

        fn run_checked(
            &self,
            program: &str,
            args: &[&str],
            display: Option<&str>,
        ) -> std::result::Result<String, CommandError> {
            if self.send_times_out && args.contains(&"sendText") {
                return Err(CommandError::TimedOut);
            }
            self.run(program, args, display).ok_or(CommandError::Failed)
        }
    }

    fn fake(pid: Option<&'static str>, session: Option<&'static str>, send_ok: bool) -> FakeRunner {
        FakeRunner {
            pid,
            session,
            send_ok,
            tree: "/\n/Sessions/1\n/Windows\n/Windows/1\n/konsole/MainWindow_1\n/konsole/MainWindow_1/actions\n",
            focused: "101\n",
            send_times_out: false,
            calls: Default::default(),
        }
    }

    /// The window that was asked about its current session (`None` = the text goes the slow way).
    fn asked_window(tree: &'static str, focused: &'static str) -> Option<String> {
        let r = FakeRunner { tree, focused, ..fake(Some("3551"), Some("i 7"), true) };
        konsole_session(&r, ":1").ok()?;
        let calls = r.calls.borrow();
        let call = calls.iter().find(|c| c.iter().any(|a| a == "currentSession"))?;
        call.iter().find(|a| a.starts_with("/Windows/")).cloned()
    }

    #[test]
    fn konsole_text_goes_to_the_focused_window() {
        let two = "/Windows/1\n/Windows/2\n/konsole/MainWindow_1\n/konsole/MainWindow_2\n/konsole/MainWindow_2/actions\n";
        assert_eq!(asked_window(two, "102").as_deref(), Some("/Windows/2"));
        assert_eq!(asked_window(two, "101").as_deref(), Some("/Windows/1"));
        // the first window was closed: the only one left has another number
        assert_eq!(asked_window("/Windows/3\n/konsole/MainWindow_1\n", "101").as_deref(), Some("/Windows/3"));
    }

    #[test]
    fn unknown_konsole_window_is_not_guessed() {
        // window 1 closed and a new one opened: `MainWindow_1` is now `/Windows/3`
        let reused = "/Windows/2\n/Windows/3\n/konsole/MainWindow_1\n/konsole/MainWindow_2\n";
        assert_eq!(asked_window(reused, "101"), None);
        let two = "/Windows/1\n/Windows/2\n/konsole/MainWindow_1\n/konsole/MainWindow_2\n";
        assert_eq!(asked_window(two, "999"), None, "fokus ma inne okno");
        assert_eq!(asked_window("/\n/Sessions/1\n", "101"), None, "brak okien na liście");
    }

    #[test]
    fn unanswered_send_text_is_a_timeout_not_a_refusal() {
        let r = FakeRunner { send_times_out: true, ..fake(Some("3551"), Some("i 1"), true) };
        assert!(konsole_send_text(&r, ":1", "tekst").unwrap_err().timed_out);
        let r = fake(Some("3551"), Some("i 1"), false);
        assert!(!konsole_send_text(&r, ":1", "tekst").unwrap_err().timed_out);
    }

    #[test]
    fn typing_limit_grows_with_the_text() {
        let base = DEFAULT_TOOL_TIMEOUT;
        assert_eq!(typing_timeout(Tool::Xdotool, 0, base), base);
        // 5000 characters at 8 ms (gamescope) and 12 ms (default) take 40 s and 60 s
        assert!(typing_timeout(Tool::Xdotool, 5_000, base) > Duration::from_secs(120));
        assert!(typing_timeout(Tool::Ydotool, 5_000, base) > Duration::from_secs(400));
        assert!(typing_timeout(Tool::Ydotool, usize::MAX, base) > base);
    }

    #[test]
    fn konsole_gets_the_whole_text_in_one_call_to_the_focused_session() {
        let r = fake(Some("3551\n"), Some("i 2\n"), true);
        assert_eq!(konsole_send_text(&r, ":1", "-pierwsze zdanie.\ndrugie"), Ok(()));
        let calls = r.calls.borrow();
        let send = calls.last().unwrap();
        assert_eq!(send[0], "busctl");
        assert!(send.contains(&"org.kde.konsole-3551".to_string()) && send.contains(&"/Sessions/2".to_string()));
        // the text is the last argument and sits after `--`, so a leading hyphen breaks nothing
        assert_eq!(send.last().unwrap(), "-pierwsze zdanie.\ndrugie");
        assert!(send.iter().position(|a| a == "--") < send.iter().position(|a| a == "sendText"));
    }

    #[test]
    fn konsole_send_fails_cleanly_so_the_caller_can_type_instead() {
        for r in [
            fake(None, Some("i 1"), true),              // unknown which window it is
            fake(Some("3551"), None, true),             // Konsole D-Bus unavailable
            fake(Some("3551"), Some("i 1"), false),     // "Security sensitive DBus API is disabled"
            fake(Some("3551"), Some("brak liczby"), true),
        ] {
            assert!(konsole_send_text(&r, ":1", "tekst").is_err());
        }
        let r = fake(Some("3551"), Some("i 1"), true);
        assert!(konsole_send_text(&r, ":1", &"a".repeat(DBUS_SEND_MAX_BYTES + 1)).is_err());
        assert!(r.calls.borrow().is_empty(), "za długi tekst nie dotyka nawet xdotoola");
    }

    #[test]
    fn dbus_send_list_matches_by_class() {
        assert!(class_in_list("konsole", DEFAULT_DBUS_SEND));
        assert!(class_in_list("konsole", "Foo, KONSOLE"));
        assert!(!class_in_list("konsole", ""));
        assert!(!class_in_list("firefox", DEFAULT_DBUS_SEND));
    }

    #[test]
    fn detect_sessions() {
        assert_eq!(
            detect_session(&env(&[("XDG_SESSION_TYPE", "wayland")])),
            Session::Wayland
        );
        assert_eq!(
            detect_session(&env(&[("XDG_SESSION_TYPE", "X11")])),
            Session::X11
        );
        // XWayland: both set, Wayland wins
        assert_eq!(
            detect_session(&env(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")])),
            Session::Wayland
        );
        assert_eq!(detect_session(&env(&[("DISPLAY", ":0")])), Session::X11);
        // XDG "tty" does not decide — the display variables do
        assert_eq!(
            detect_session(&env(&[("XDG_SESSION_TYPE", "tty"), ("DISPLAY", ":1")])),
            Session::X11
        );
        assert_eq!(detect_session(&env(&[("DISPLAY", "")])), Session::Unknown);
        assert_eq!(detect_session(&HashMap::new()), Session::Unknown);
    }

    #[test]
    fn candidate_order_and_filtering() {
        let all = ALL_TOOLS.to_vec();
        assert_eq!(
            clipboard_candidates(Session::Wayland, &all),
            vec![Tool::WlCopy]
        );
        assert_eq!(
            clipboard_candidates(Session::X11, &all),
            vec![Tool::Xclip, Tool::Xsel]
        );
        assert_eq!(
            paste_candidates(Session::Wayland, &all),
            vec![Tool::Wtype, Tool::Ydotool]
        );
        assert_eq!(
            paste_candidates(Session::X11, &all),
            vec![Tool::Xdotool, Tool::Ydotool]
        );
        assert_eq!(
            paste_candidates(Session::Unknown, &[Tool::Ydotool, Tool::Wtype]),
            vec![Tool::Wtype, Tool::Ydotool]
        );
        assert!(clipboard_candidates(Session::Wayland, &[Tool::Xclip]).is_empty());
    }

    #[test]
    fn invocations_shapes() {
        let t = "a b";
        let w = paste_invocations(Tool::Wtype, PasteMode::Type, PasteShortcut::CtrlV, t);
        assert_eq!(
            w,
            vec![Invocation {
                args: args(&["--", "a b"]),
                stdin: None
            }]
        );
        let k = paste_invocations(
            Tool::Xdotool,
            PasteMode::CtrlV,
            PasteShortcut::CtrlShiftV,
            t,
        );
        assert_eq!(
            k[0].args,
            args(&["key", "--clearmodifiers", "ctrl+shift+v"])
        );
        let y = paste_invocations(Tool::Ydotool, PasteMode::CtrlV, PasteShortcut::CtrlV, t);
        assert_eq!(y[0].args, args(&["key", "29:1", "47:1", "47:0", "29:0"]));
        assert!(paste_invocations(
            Tool::Wtype,
            PasteMode::ClipboardOnly,
            PasteShortcut::CtrlV,
            t
        )
        .is_empty());
    }

    #[test]
    fn chunking_respects_char_boundaries() {
        let s = "ł😀".repeat(10);
        let parts = chunk_str(&s, 7);
        assert!(parts.iter().all(|p| p.len() <= 7));
        assert_eq!(parts.concat(), s);
        assert_eq!(chunk_str("", 5), vec![""]);
    }

    #[test]
    fn gamescope_display_selection() {
        // Steam (769) => :0
        assert_eq!(
            select_gamescope_display(Some("GAMESCOPE_FOCUSED_APP(CARDINAL) = 769\n")),
            ":0"
        );
        // another application => :1
        assert_eq!(
            select_gamescope_display(Some("GAMESCOPE_FOCUSED_APP(CARDINAL) = 1245620\n")),
            ":1"
        );
        // atom unset / no reply / garbage => :0
        assert_eq!(
            select_gamescope_display(Some("GAMESCOPE_FOCUSED_APP:  not found.\n")),
            ":0"
        );
        assert_eq!(select_gamescope_display(None), ":0");
        assert_eq!(select_gamescope_display(Some("")), ":0");
    }

    #[test]
    fn gamescope_invocation_text_only_via_stdin() {
        let inv = gamescope_type_invocation("-rf /; $(x)");
        assert_eq!(inv.args, args(&["type", "--delay", "8", "--file", "-"]));
        assert_eq!(inv.stdin.as_deref(), Some("-rf /; $(x)".as_bytes()));
        assert!(is_no_type_class("mpv", "mpv"));
        assert!(is_no_type_class("mpv", "foo, MPV"));
        assert!(!is_no_type_class("", "mpv"));
        assert!(!is_no_type_class("firefox", "mpv"));
    }
}
