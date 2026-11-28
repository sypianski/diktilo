//! Wklejanie transkryptu do aktywnego okna (TASK-42).
//!
//! Zasada nadrzędna: **tekst nigdy nie ginie**. Zawsze najpierw trafia do schowka
//! (siatka bezpieczeństwa, jak na macOS), dopiero potem próbujemy go „wpisać” lub wkleić.
//! Każdy krok jest niezależny — porażka schowka nie blokuje próby wpisania, a porażka
//! wpisania nie cofa schowka. [`PasteOutcome`] mówi wprost, co się udało i co nie.
//!
//! Backendy to **podprocesy** (bez linkowania bibliotek systemowych), wykrywane w runtime:
//!
//! | Sesja | Schowek | Wpisanie / wklejenie |
//! |---|---|---|
//! | Wayland | `wl-copy` | `wtype`, potem `ydotool` |
//! | X11 | `xclip`, potem `xsel` | `xdotool`, potem `ydotool` |
//! | nieznana | wszystkie powyższe | `wtype`, `xdotool`, `ydotool` |
//!
//! Tekst jest przekazywany przez **stdin** (schowek, `ydotool type`, `xdotool type`) albo
//! jako pojedynczy argument `argv` po `--` (`wtype`, `busctl ... sendText` do Konsole — argv jest
//! widoczny w `/proc/<pid>/cmdline` dla innych użytkowników maszyny, więc te dwie ścieżki zakładają
//! urządzenie jednoosobowe, jak Steam Deck; wyłączysz je `DIKTILO_DBUS_SEND=`). Nigdy przez
//! powłokę (`sh -c`).
//! tokio nie ma feature'u `process`, więc podprocesy idą przez `std::process`
//! w `spawn_blocking`.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::focus::{CommandRunner, MissingAtom};

/// Zmienna nadpisująca (zamiast `PATH`) listę katalogów, w których szukamy narzędzi.
pub const TOOL_PATH_ENV: &str = "DIKTILO_PASTE_TOOL_PATH";

/// Maks. rozmiar jednego argumentu `wtype` (limit jądra to 128 KiB na argument).
const WTYPE_CHUNK_BYTES: usize = 64 * 1024;

/// Jak dostarczyć tekst do aktywnego okna (po zapisaniu go w schowku).
///
/// Domyślnie [`PasteMode::Type`]: działa tak samo w terminalach, edytorach i przeglądarce,
/// nie zależy od skrótu wklejania danej aplikacji i nie wymaga, by schowek już „dojechał”
/// do aplikacji. Wada: znaki nowej linii są wpisywane jako Enter (w komunikatorach wyśle
/// wiadomość) — wtedy wybierz `ctrl_v`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteMode {
    /// Symulacja pisania na klawiaturze (`wtype -- tekst`, `xdotool type`, `ydotool type`).
    #[default]
    Type,
    /// Symulacja skrótu wklejania ([`PasteShortcut`]) — tekst bierze się ze schowka.
    CtrlV,
    /// Tylko schowek, bez symulowania klawiszy.
    ClipboardOnly,
    /// Steam Deck w trybie Gaming (TASK-50): brak Waylandowych narzędzi, tekst idzie przez
    /// `xdotool type` do Xwaylanda gamescope wybranego wg `GAMESCOPE_FOCUSED_APP`
    /// ([`select_gamescope_display`]). Schowek nadal pierwszy.
    XdotoolGamescope,
}

/// Skrót wklejania używany w trybie [`PasteMode::CtrlV`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasteShortcut {
    /// Ctrl+V (większość aplikacji).
    #[default]
    CtrlV,
    /// Ctrl+Shift+V (terminale, np. Konsole, gdzie Ctrl+V nie wkleja).
    CtrlShiftV,
}

/// Typ sesji graficznej.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Session {
    Wayland,
    X11,
    Unknown,
}

/// Znane narzędzia zewnętrzne.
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
    /// Nazwa pliku wykonywalnego.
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

/// Który krok wklejania.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteStep {
    Clipboard,
    Paste,
}

/// Porażka jednego kroku (lub jednego narzędzia w kroku).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasteFailure {
    pub step: PasteStep,
    /// `None` = żadne narzędzie nie było dostępne.
    pub tool: Option<&'static str>,
    pub error: String,
}

/// Wynik wklejania — co się udało, a co nie (dla powiadomień w TASK-43).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PasteOutcome {
    /// Tekst trafił do schowka.
    pub clipboard: bool,
    /// Narzędzie schowka, które zadziałało.
    pub clipboard_tool: Option<&'static str>,
    /// Narzędzie, którym wpisano/wklejono tekst (`None` = nie wpisano).
    pub pasted_with: Option<&'static str>,
    /// Wszystkie nieudane próby, w kolejności.
    pub failures: Vec<PasteFailure>,
}

impl PasteOutcome {
    /// Tekst jest w schowku, ale nie został wpisany (użytkownik musi wkleić ręcznie).
    pub fn clipboard_only(&self) -> bool {
        self.clipboard && self.pasted_with.is_none()
    }

    /// Czytelne podsumowanie porażek (puste, gdy ich nie było).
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
// Wykrywanie środowiska (czyste funkcje)
// ---------------------------------------------------------------------------

fn env_set(env: &HashMap<String, String>, key: &str) -> bool {
    env.get(key).is_some_and(|v| !v.is_empty())
}

/// Rozpoznaje sesję z `XDG_SESSION_TYPE`, `WAYLAND_DISPLAY`, `DISPLAY`.
/// `XDG_SESSION_TYPE` ma pierwszeństwo; potem `WAYLAND_DISPLAY` (bo pod Waylandem
/// `DISPLAY` też bywa ustawiony przez XWayland), na końcu `DISPLAY`.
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

/// Kolejność narzędzi schowka dla sesji (tylko dostępne).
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

/// Kolejność narzędzi wklejania dla sesji (tylko dostępne).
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

/// Szuka pliku wykonywalnego `name` w katalogach `dirs`.
pub fn find_in_dirs(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    dirs.iter().map(|d| d.join(name)).find(|p| {
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    })
}

// ---------------------------------------------------------------------------
// Wywołania narzędzi
// ---------------------------------------------------------------------------

/// Jedno uruchomienie podprocesu.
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
        _ => Vec::new(), // wl-copy czyta stdin
    };
    Invocation {
        args: a,
        stdin: Some(text.as_bytes().to_vec()),
    }
}

/// Dzieli tekst na kawałki ≤ `max` bajtów na granicach znaków.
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
        // gamescope: osobna ścieżka (`paste_gamescope`), bo wymaga DISPLAY i sprawdzenia okna.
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
            // Kody klawiszy linuksowych: ctrl=29, shift=42, v=47.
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

/// Domyślny limit czasu jednego podprocesu wklejania (B6).
pub const DEFAULT_TOOL_TIMEOUT: Duration = Duration::from_secs(20);

use crate::spawn_util::spawn_retry;

/// Uruchamia narzędzie, przekazuje stdin, czeka na zakończenie najwyżej `timeout`.
/// Po przekroczeniu limitu proces jest zabijany, a wynik to błąd zawierający „timeout”.
/// `quiet` — stdout/stderr do `/dev/null` (narzędzia schowka forkują demona, który
/// trzyma te deskryptory, więc czekanie na ich EOF zawiesiłoby wywołanie).
fn run(
    exe: &Path,
    inv: &Invocation,
    quiet: bool,
    timeout: Duration,
) -> std::result::Result<(), String> {
    run_env(exe, inv, quiet, timeout, &[])
}

/// [`run`] z dodatkowymi zmiennymi środowiska podprocesu (np. `DISPLAY`).
fn run_env(
    exe: &Path,
    inv: &Invocation,
    quiet: bool,
    timeout: Duration,
    envs: &[(&str, &str)],
) -> std::result::Result<(), String> {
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
    let mut child = spawn_retry(&mut cmd).map_err(|e| format!("uruchomienie: {e}"))?;
    let deadline = Instant::now() + timeout;

    // stdin w osobnym wątku: narzędzie, które nie czyta, nie może zablokować nas
    // na pełnym potoku (po kill() zapis kończy się BrokenPipe).
    let writer = match (&inv.stdin, child.stdin.take()) {
        (Some(data), Some(mut si)) => {
            let data = data.clone();
            Some(std::thread::spawn(move || si.write_all(&data)))
        }
        _ => None,
    };
    // stderr też w wątku (żeby pełny potok nie blokował narzędzia).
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
            Err(e) => return Err(format!("oczekiwanie: {e}")),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "timeout po {} s (proces zabity)",
                timeout.as_secs_f32()
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    };

    if let Some(w) = writer {
        // BrokenPipe = narzędzie zamknęło wejście wcześniej; o wyniku decyduje status.
        if let Ok(Err(e)) = w.join() {
            if e.kind() != std::io::ErrorKind::BrokenPipe && status.success() {
                return Err(format!("zapis na stdin: {e}"));
            }
        }
    }
    if status.success() {
        Ok(())
    } else {
        // Demon potomny mógłby trzymać stderr — czekamy krótko, nie do EOF.
        let raw = err_rx
            .recv_timeout(Duration::from_millis(200))
            .unwrap_or_default();
        let err = String::from_utf8_lossy(&raw);
        let err = err.trim();
        Err(if err.is_empty() {
            format!("kod wyjścia: {status}")
        } else {
            format!("kod wyjścia: {status} ({err})")
        })
    }
}

// ---------------------------------------------------------------------------
// Gamescope (TASK-50): wybór wyświetlacza i klasy okna
// ---------------------------------------------------------------------------

pub use crate::focus::STEAM_APPID;
/// Domyślna lista klas okien, w których NIE wpisujemy tekstu (litery to tam skróty);
/// nadpisywana zmienną `DIKTILO_NO_TYPE` (lista po przecinku), jak w kliencie Pythona.
pub const DEFAULT_NO_TYPE: &str = "mpv";
/// Limit czasu zapytań pomocniczych (`xprop`, `xdotool getwindowfocus`).
const PROBE_TIMEOUT: Duration = crate::focus::COMMAND_TIMEOUT;

/// Wybiera Xwaylanda z wyjścia `xprop -root GAMESCOPE_FOCUSED_APP` (czysta funkcja) —
/// [`crate::focus::display_from_xprop`] z semantyką [`MissingAtom::SteamDisplay`]:
/// `:0`, gdy fokus ma Steam (AppID 769), gdy zapytanie się nie powiodło (`None`) albo
/// wartość nie jest liczbą (np. `not found.`); inaczej `:1` (okno gry/aplikacji).
pub fn select_gamescope_display(xprop_output: Option<&str>) -> &'static str {
    crate::focus::display_from_xprop(xprop_output, MissingAtom::SteamDisplay)
        .unwrap_or(crate::focus::STEAM_DISPLAY)
}

/// Wykonawca [`CommandRunner`] dla `focus.rs`, szukający narzędzi w katalogach `Paster`
/// (`DIKTILO_PASTE_TOOL_PATH`/`PATH`, testy: fałszywe skrypty) zamiast w `PATH` procesu.
/// Uruchamia z ponawianiem przy ETXTBSY i limitem [`PROBE_TIMEOUT`].
struct ToolDirsRunner<'a> {
    dirs: &'a [PathBuf],
}

impl CommandRunner for ToolDirsRunner<'_> {
    fn run(&self, program: &str, args: &[&str], display: Option<&str>) -> Option<String> {
        let exe = find_in_dirs(program, self.dirs)?;
        capture(&exe, args, display, PROBE_TIMEOUT)
    }
}

/// Uruchamia narzędzie i zwraca stdout (None = brak narzędzia, błąd, kod != 0 albo timeout).
fn capture(exe: &Path, args: &[&str], display: Option<&str>, timeout: Duration) -> Option<String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(d) = display {
        cmd.env("DISPLAY", d);
    }
    let mut child = spawn_retry(&mut cmd).ok()?;
    let mut so = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut so, &mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {}
            Err(_) => return None,
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    if !status.success() {
        return None;
    }
    let raw = rx.recv_timeout(Duration::from_millis(500)).ok()?;
    Some(String::from_utf8_lossy(&raw).into_owned())
}

/// Wyświetlacz z fokusem dla `xdotool_gamescope` ([`crate::focus::gamescope_display_with`]:
/// `xprop` na `:0`; brak `xprop`/atomu = `:0`, jak w Pythonie), narzędzia z `tool_dirs`.
pub fn gamescope_display(tool_dirs: &[PathBuf]) -> &'static str {
    crate::focus::gamescope_display_with(&ToolDirsRunner { dirs: tool_dirs })
}

/// Klasa okna z fokusem na danym wyświetlaczu (małe litery; pusta = nieznana) —
/// [`crate::focus::focused_class_with`], narzędzia z `tool_dirs`.
pub fn gamescope_focused_class(tool_dirs: &[PathBuf], display: &str) -> String {
    crate::focus::focused_class_with(&ToolDirsRunner { dirs: tool_dirs }, Some(display))
        .unwrap_or_default()
}

/// Czy klasa okna jest na liście po przecinku (bez względu na wielkość liter).
pub fn class_in_list(class: &str, list: &str) -> bool {
    !class.is_empty() && list.split(',').any(|c| c.trim().to_lowercase() == class)
}

/// Czy klasa okna jest na liście „nie wpisuj” (`no_type` = lista po przecinku).
pub fn is_no_type_class(class: &str, no_type: &str) -> bool {
    class_in_list(class, no_type)
}

/// Klasy okien, do których tekst trafia **naraz** przez D-Bus, zamiast być wstukiwany znak po
/// znaku (8 ms na znak: 500 znaków to 4 s). Nadpisywana zmienną `DIKTILO_DBUS_SEND` (lista po
/// przecinku; pusta = zawsze `xdotool type`).
pub const DEFAULT_DBUS_SEND: &str = "konsole";

/// Dłuższy tekst nie mieści się bezpiecznie w jednym argumencie `busctl`; takie idzie `xdotool`em.
const DBUS_SEND_MAX_BYTES: usize = 60 * 1024;

/// Usługa D-Bus i ścieżka bieżącej sesji Konsole z fokusem na `display`
/// (`org.kde.konsole-<pid>`, `/Sessions/<n>`). Używa tego też nakładka, żeby spytać o profil.
pub(crate) fn konsole_session(runner: &dyn CommandRunner, display: &str) -> std::result::Result<(String, String), String> {
    let pid: u32 = runner
        .run("xdotool", &["getwindowfocus", "getwindowpid"], Some(display))
        .and_then(|o| o.trim().parse().ok())
        .ok_or("nie znam pid okna z fokusem")?;
    let service = format!("org.kde.konsole-{pid}");
    let session: u32 = runner
        .run(
            "busctl",
            &["--user", "--", "call", &service, "/Windows/1", "org.kde.konsole.Window", "currentSession"],
            None,
        )
        // odpowiedź: `i 1`
        .and_then(|o| o.split_whitespace().nth(1)?.parse().ok())
        .ok_or("Konsole nie podała bieżącej sesji (D-Bus niedostępny albo wyłączony)")?;
    Ok((service, format!("/Sessions/{session}")))
}

/// Wstawia cały `text` do sesji Konsole z fokusem na `display` (`Session.sendText` po D-Bus).
/// Konsole domyślnie odmawia („Security sensitive DBus API is disabled”) — trzeba włączyć
/// `EnableSecuritySensitiveDBusAPI=true` w grupie `[KonsoleWindow]` w `konsolerc` i uruchomić ją
/// od nowa. `Err` = nic nie wstawiono, wołający wraca do wpisywania znak po znaku.
fn konsole_send_text(runner: &dyn CommandRunner, display: &str, text: &str) -> std::result::Result<(), String> {
    if text.len() > DBUS_SEND_MAX_BYTES {
        return Err("tekst za długi na jeden argument".into());
    }
    let (service, path) = konsole_session(runner, display)?;
    // `--` po `--user`: tekst zaczynający się od `-` nie może zostać opcją busctl
    runner
        .run(
            "busctl",
            &["--user", "--", "call", &service, &path, "org.kde.konsole.Session", "sendText", "s", text],
            None,
        )
        .map(|_| ())
        .ok_or_else(|| "Konsole odmówiła sendText (włącz EnableSecuritySensitiveDBusAPI w konsolerc)".into())
}

/// Wywołanie `xdotool type` dla gamescope: tekst WYŁĄCZNIE przez stdin (`--file -`),
/// więc nie jest ani interpretowany jako opcja, ani przez powłokę, ani nie ma limitu argv.
fn gamescope_type_invocation(text: &str) -> Invocation {
    Invocation {
        args: args(&["type", "--delay", "8", "--file", "-"]),
        stdin: Some(text.as_bytes().to_vec()),
    }
}

// ---------------------------------------------------------------------------
// Paster
// ---------------------------------------------------------------------------

/// Wkleja tekst do aktywnego okna (schowek najpierw, potem wpisanie/wklejenie).
#[derive(Debug, Clone)]
pub struct Paster {
    mode: PasteMode,
    shortcut: PasteShortcut,
    env: HashMap<String, String>,
    /// Katalogi przeszukiwane w poszukiwaniu narzędzi.
    tool_dirs: Vec<PathBuf>,
    /// Limit czasu jednego podprocesu (B6).
    timeout: Duration,
}

impl Paster {
    /// Z configu i prawdziwego środowiska procesu. `DIKTILO_PASTE_TOOL_PATH` (jeśli
    /// ustawione) zastępuje `PATH` przy wyszukiwaniu narzędzi.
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

    /// Z jawnym środowiskiem i katalogami narzędzi (testy, bez dotykania procesu).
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

    /// Zmienia limit czasu pojedynczego podprocesu (domyślnie 20 s).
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

    /// Schowek → wpisanie/wklejenie. `Err` tylko wtedy, gdy nic się nie udało
    /// (ani schowek, ani wklejenie); w przeciwnym razie szczegóły są w [`PasteOutcome`].
    pub async fn paste(&self, text: &str) -> Result<PasteOutcome> {
        let paster = self.clone();
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || paster.paste_blocking(&text))
            .await
            .map_err(|e| Error::Io(std::io::Error::other(format!("paste: {e}"))))?
    }

    /// Wpisywanie w trybie gamescope: sprawdza klasę okna, potem `xdotool type` z `DISPLAY`.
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
                Err(e) => tracing::info!("wstawienie naraz przez D-Bus nie wyszło ({e}) — wpisuję znak po znaku"),
            }
        }
        let inv = gamescope_type_invocation(text);
        match run_env(xdotool, &inv, false, self.timeout, &[("DISPLAY", display)]) {
            Ok(()) => out.pasted_with = Some(Tool::Xdotool.name()),
            Err(e) => fail(out, format!("{display}: {e}")),
        }
    }

    fn paste_blocking(&self, text: &str) -> Result<PasteOutcome> {
        let tools = self.available();
        let names: Vec<Tool> = tools.iter().map(|(t, _)| *t).collect();
        let exe = |t: Tool| tools.iter().find(|(x, _)| *x == t).map(|(_, p)| p.clone());
        let session = self.session();
        let mut out = PasteOutcome::default();
        let gamescope = self.mode == PasteMode::XdotoolGamescope;
        // Gamescope: wyświetlacz wybieramy raz, przed schowkiem (samo zapytanie `xprop`
        // niczego nie zmienia); xclip/xsel dostają go jako DISPLAY.
        let gs_display: Option<&'static str> =
            gamescope.then(|| gamescope_display(&self.tool_dirs));

        // 1. Schowek — zawsze pierwszy.
        let cands = if gamescope {
            // Na Decku w trybie Gaming nie ma sesji Wayland użytkownika: najpierw X11.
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
                Err(error) => out.failures.push(PasteFailure {
                    step: PasteStep::Clipboard,
                    tool: Some(tool.name()),
                    error,
                }),
            }
        }

        // 2a. Gamescope: osobna ścieżka (xdotool na wybranym wyświetlaczu).
        if let Some(display) = gs_display {
            self.paste_gamescope(&tools, display, text, &mut out);
        }

        // 2. Wpisanie / wklejenie (pomijane w ClipboardOnly i w gamescope).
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
                for inv in paste_invocations(tool, self.mode, self.shortcut, text) {
                    if let Err(error) = run(&path, &inv, false, self.timeout) {
                        out.failures.push(PasteFailure {
                            step: PasteStep::Paste,
                            tool: Some(tool.name()),
                            error,
                        });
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

    /// Podstawiony wykonawca: odpowiada wg programu, zapamiętuje wywołania `busctl`.
    struct FakeRunner {
        pid: Option<&'static str>,
        session: Option<&'static str>,
        send_ok: bool,
        calls: std::cell::RefCell<Vec<Vec<String>>>,
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, program: &str, args: &[&str], _display: Option<&str>) -> Option<String> {
            self.calls.borrow_mut().push(std::iter::once(program).chain(args.iter().copied()).map(String::from).collect());
            match (program, args.contains(&"sendText")) {
                ("xdotool", _) => self.pid.map(String::from),
                ("busctl", false) => self.session.map(String::from),
                ("busctl", true) => self.send_ok.then(String::new),
                _ => None,
            }
        }
    }

    fn fake(pid: Option<&'static str>, session: Option<&'static str>, send_ok: bool) -> FakeRunner {
        FakeRunner { pid, session, send_ok, calls: Default::default() }
    }

    #[test]
    fn konsole_gets_the_whole_text_in_one_call_to_the_focused_session() {
        let r = fake(Some("3551\n"), Some("i 2\n"), true);
        assert_eq!(konsole_send_text(&r, ":1", "-pierwsze zdanie.\ndrugie"), Ok(()));
        let calls = r.calls.borrow();
        let send = calls.last().unwrap();
        assert_eq!(send[0], "busctl");
        assert!(send.contains(&"org.kde.konsole-3551".to_string()) && send.contains(&"/Sessions/2".to_string()));
        // tekst jest ostatnim argumentem i stoi za `--`, więc początkowy myślnik niczego nie psuje
        assert_eq!(send.last().unwrap(), "-pierwsze zdanie.\ndrugie");
        assert!(send.iter().position(|a| a == "--") < send.iter().position(|a| a == "sendText"));
    }

    #[test]
    fn konsole_send_fails_cleanly_so_the_caller_can_type_instead() {
        for r in [
            fake(None, Some("i 1"), true),              // nie wiadomo, które to okno
            fake(Some("3551"), None, true),             // D-Bus Konsole niedostępny
            fake(Some("3551"), Some("i 1"), false),     // „Security sensitive DBus API is disabled”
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
        // XWayland: oba ustawione, wygrywa Wayland
        assert_eq!(
            detect_session(&env(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")])),
            Session::Wayland
        );
        assert_eq!(detect_session(&env(&[("DISPLAY", ":0")])), Session::X11);
        // XDG „tty” nie przesądza — decydują zmienne display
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
        // inna aplikacja => :1
        assert_eq!(
            select_gamescope_display(Some("GAMESCOPE_FOCUSED_APP(CARDINAL) = 1245620\n")),
            ":1"
        );
        // atom nieustawiony / brak odpowiedzi / śmieci => :0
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
