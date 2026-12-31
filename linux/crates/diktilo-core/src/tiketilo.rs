//! Tiketilo on the Steam Deck (PC-7 in the tiketilo repo, TASK-13): daemon → window handoff and the address settings.
//!
//! With `tiketilo_okno = true` the feedback shortcut (Deck: L4+R4) does not send the note to the yt-smart server. The daemon reads the class
//! and title of the focused window, records the note (the overlay pill with live text), and after the result writes a "przekazanie" (handoff)
//! ([`Handoff`]: class, title, text, time) to the state directory and launches the `diktilo-okno --tiketilo` window. The window loads
//! the tiketilo service page over the tailnet and injects this data into it via `window.tiketilo.ustawKlase` / `dopiszTekst`.
//!
//! Privacy: the window title and the dictated text never go to the log — [`Handoff`] has a manual `Debug` that
//! shows only lengths, and the file is written atomically with `0600` permissions, valid for [`HANDOFF_TTL_SECS`] seconds
//! and deleted by the window right after handing it to the page ([`take_handoff`]).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Name of the handoff file in the state directory.
pub const HANDOFF_FILE: &str = "tiketilo-przekazanie.json";
/// After this many seconds since writing the handoff counts as abandoned (the window will not show it).
pub const HANDOFF_TTL_SECS: u64 = 600;
/// Upper size limit of the file (4000 characters of text × 4 UTF-8 bytes + the rest).
const MAX_HANDOFF_BYTES: u64 = 64 * 1024;
/// Field limits — the same as `GET /api/projekt` of the tiketilo service accepts (class up to 120 characters, title up to 200).
pub const MAX_CLASS_CHARS: usize = 120;
pub const MAX_TITLE_CHARS: usize = 200;
/// Longest text passed on (like a feedback note).
pub const MAX_TEXT_CHARS: usize = crate::fidbek::MAX_TEXT_CHARS;
/// Address of the tiketilo service page in Deck mode, compiled into a private build
/// (`DIKTILO_DEFAULT_TIKETILO_URL`). Public builds have none (empty): the mode then needs `tiketilo_url`.
pub const DEFAULT_URL: &str = match option_env!("DIKTILO_DEFAULT_TIKETILO_URL") {
    Some(url) => url,
    None => "",
};
/// Command-line flag of the window mode (`diktilo-okno --tiketilo`).
pub const FLAG: &str = "--tiketilo";
/// Environment variable equivalent to the flag.
pub const ENV: &str = "DIKTILO_TIKETILO";
/// Single-instance lock subdirectory (separate from the diktilo window and Tikety).
pub const INSTANCE_DIR: &str = "diktilo-tiketilo";

/// What the daemon passes to the window: the window focused at the moment of the shortcut and the dictated note.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
        /// Window class (lowercase); empty = unknown.
    pub klasa: String,
        /// Window title; empty = unknown.
    pub tytul: String,
        /// Dictated text; empty = window opened without dictation.
    pub tekst: String,
        /// Epoch seconds at the moment of writing.
    pub t: u64,
}

impl std::fmt::Debug for Handoff {
        // deliberately without the contents: the window title and the dictation must not go to the log
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Handoff")
            .field("klasa_znakow", &self.klasa.chars().count())
            .field("tytul_znakow", &self.tytul.chars().count())
            .field("tekst_znakow", &self.tekst.chars().count())
            .field("t", &self.t)
            .finish()
    }
}

/// One line without control characters, truncated to `max` characters.
fn one_line(s: &str, max: usize) -> String {
    let joined: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// Text with line endings preserved, without other control characters, truncated to `max` characters.
fn multi_line(s: &str, max: usize) -> String {
    let s = s.replace("\r\n", "\n").replace('\r', "\n");
    s.chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .filter(|c| *c == '\n' || !c.is_control())
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

impl Handoff {
        /// Builds a handoff with the fields sanitised (class lowercase, one line, length limits).
    pub fn new(klasa: &str, tytul: &str, tekst: &str, t: u64) -> Self {
        Self {
            klasa: one_line(klasa, MAX_CLASS_CHARS).to_lowercase(),
            tytul: one_line(tytul, MAX_TITLE_CHARS),
            tekst: multi_line(tekst, MAX_TEXT_CHARS),
            t,
        }
    }

        /// The same sanitisation for a file that someone else may have written.
    fn sanitized(self) -> Self {
        Self::new(&self.klasa, &self.tytul, &self.tekst, self.t)
    }
}

pub fn handoff_path(dir: &Path) -> PathBuf {
    dir.join(HANDOFF_FILE)
}

/// Writes the handoff (atomically, `0600`).
pub fn write_handoff(dir: &Path, h: &Handoff) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(h).map_err(std::io::Error::other)?;
    crate::paths::ensure_private_dir(dir)?;
    crate::paths::write_atomic_private(&handoff_path(dir), &bytes)
}

/// Reads the handoff if it is fresh ([`HANDOFF_TTL_SECS`]); a file that is not a regular file (a link),
/// too large, broken or expired gives `None`. Does not delete the file.
pub fn read_handoff(dir: &Path, now: u64) -> Option<Handoff> {
    let path = handoff_path(dir);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_HANDOFF_BYTES {
        return None;
    }
    let h: Handoff = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    (h.t.saturating_add(HANDOFF_TTL_SECS) >= now).then(|| h.sanitized())
}

/// Whether a fresh handoff exists.
pub fn handoff_pending(dir: &Path, now: u64) -> bool {
    read_handoff(dir, now).is_some()
}

/// Deletes the handoff file (no error when it is missing).
pub fn clear_handoff(dir: &Path) {
    let _ = std::fs::remove_file(handoff_path(dir));
}

/// Receives the handoff: reads and deletes the file (also a broken or expired one, so it does not linger).
pub fn take_handoff(dir: &Path, now: u64) -> Option<Handoff> {
    let h = read_handoff(dir, now);
    clear_handoff(dir);
    h
}

/// Mode settings on the daemon side (`tiketilo_okno = true`).
#[derive(Debug, Clone)]
pub struct Mode {
        /// State directory: the handoff file (`paths::state_dir`).
    pub dir: PathBuf,
        /// Command that opens the window (argv without a shell), see [`window_argv`].
    pub argv: Vec<String>,
}

/// The command that opens the tiketilo window: `tiketilo_okno_cmd` (e.g. a separate Steam shortcut with the `--tiketilo` option), and when it is not
/// there — `fidbek_okno_cmd` (the Steam shortcut "Diktilo"; the window then recognises the mode by a fresh handoff, see [`mode_from`]),
/// and when that is missing too — `diktilo-okno --tiketilo`.
pub fn window_argv(tiketilo_cmd: Option<&str>, okno_cmd: Option<&str>) -> Vec<String> {
    let pick = |c: Option<&str>| c.map(str::trim).filter(|c| !c.is_empty()).map(str::to_owned);
    match pick(tiketilo_cmd).or_else(|| pick(okno_cmd)) {
        Some(cmd) => cmd.split_whitespace().map(str::to_owned).collect(),
        None => vec![crate::fidbek_okno::DEFAULT_COMMAND.to_owned(), FLAG.to_owned()],
    }
}

/// Writes the handoff and launches the window. When `tekst` is empty (opened without dictation) and a fresh handoff already
/// exists, it only retries opening the window — a new handoff with empty text would overwrite the dictated note.
pub fn open(mode: &Mode, klasa: &str, tytul: &str, tekst: &str, now: u64) -> std::io::Result<()> {
    if tekst.trim().is_empty() && handoff_pending(&mode.dir, now) {
        tracing::info!("tiketilo: przekazanie już czeka — otwieram okno ponownie");
    } else {
        let h = Handoff::new(klasa, tytul, tekst, now);
        tracing::info!(?h, "tiketilo: zapisuję przekazanie");
        write_handoff(&mode.dir, &h)?;
    }
    crate::fidbek_okno::launch(&mode.argv)
}

/// Whether the process should be the tiketilo window: the [`FLAG`] flag, `DIKTILO_TIKETILO=1|true|yes|tak`, or — when the mode is enabled
/// in the config (`enabled`) and a fresh handoff exists (`handoff_pending`) — a start without flags (the Steam shortcut "Diktilo" opened
/// via `fidbek_okno_cmd`, which does not pass arguments).
pub fn mode_from(
    args: impl IntoIterator<Item = String>,
    env: impl Fn(&str) -> Option<String>,
    enabled: bool,
    handoff_pending: bool,
) -> bool {
    args.into_iter().any(|a| a == FLAG)
        || env(ENV).is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "tak"))
        || (enabled && handoff_pending)
}

/// `scheme://host[:port]` of an address (for comparing "the same site"); `None` for something that is not an http(s) address.
pub fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(format!("{scheme}://{}", authority.to_ascii_lowercase()))
}

/// Whether `candidate` belongs to the same site as `allowed` (the address from the config): this is the only place the tiketilo
/// window allows navigating to (navigation allowlist).
pub fn same_origin(allowed: &str, candidate: &str) -> bool {
    match (origin_of(allowed), origin_of(candidate)) {
        (Some(a), Some(c)) => a == c,
        _ => false,
    }
}

/// Whether this address is the one that redirects to "exit" (the page's fallback exit route, without IPC): `diktilo-exit://wyjdz`.
pub const EXIT_URL: &str = "diktilo-exit://wyjdz";

/// Service availability probe: GET of the address with a short timeout, no redirects. `Ok` = a 2xx response.
/// The error is a short description without the response body.
pub async fn probe(url: &str) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .connect_timeout(std::time::Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("klient HTTP: {e}"))?;
    let resp = client.get(url).send().await.map_err(|e| {
        if e.is_timeout() {
            "przekroczono czas oczekiwania".to_owned()
        } else if e.is_connect() {
            "nie można się połączyć".to_owned()
        } else {
            "błąd połączenia".to_owned()
        }
    })?;
    let status = resp.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(format!("usługa odpowiada kodem {}", status.as_u16()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("diktilo-tiketilo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn handoff_is_sanitized_and_limited() {
        let h = Handoff::new(" Konsole\n", "  Tytuł\twith\ncontrol\u{7} chars  ", " pierwsza\r\ndruga\u{0}\t linia \n", 5);
        assert_eq!(h.klasa, "konsole");
        assert_eq!(h.tytul, "Tytuł with control chars");
        assert_eq!(h.tekst, "pierwsza\ndruga  linia");
        let long = Handoff::new(&"k".repeat(500), &"ł".repeat(500), &"a".repeat(MAX_TEXT_CHARS + 50), 1);
        assert_eq!(long.klasa.chars().count(), MAX_CLASS_CHARS);
        assert_eq!(long.tytul.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(long.tekst.chars().count(), MAX_TEXT_CHARS);
    }

    #[test]
    fn debug_never_prints_title_or_dictation() {
        let h = Handoff::new("konsole", "Tajny tytuł okna", "tajna treść dyktanda", 7);
        let s = format!("{h:?}");
        assert!(!s.contains("Tajny") && !s.contains("tajna") && !s.contains("konsole"), "{s}");
        assert!(s.contains("tekst_znakow"), "{s}");
    }

    #[test]
    fn handoff_roundtrip_is_private_atomic_and_expires() {
        let d = tmp("obieg");
        assert!(read_handoff(&d, 100).is_none());
        let h = Handoff::new("vivaldi-stable", "Strona — Vivaldi", "uwaga do tiketu", 1000);
        write_handoff(&d, &h).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(handoff_path(&d)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "plik tylko dla właściciela");
        let leftovers: Vec<_> = std::fs::read_dir(&d)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != HANDOFF_FILE)
            .collect();
        assert!(leftovers.is_empty(), "zapis atomowy nie zostawia plików tymczasowych: {leftovers:?}");
        assert_eq!(read_handoff(&d, 1000 + HANDOFF_TTL_SECS), Some(h.clone()), "ostatnia ważna sekunda");
        assert!(read_handoff(&d, 1000 + HANDOFF_TTL_SECS + 1).is_none(), "po TTL");
        assert!(handoff_pending(&d, 1001));
                // receiving reads and deletes
        assert_eq!(take_handoff(&d, 1001), Some(h));
        assert!(!handoff_path(&d).exists());
        assert!(take_handoff(&d, 1001).is_none());
                // an expired file also disappears on receipt
        write_handoff(&d, &Handoff::new("a", "b", "c", 1)).unwrap();
        assert!(take_handoff(&d, 99_999).is_none());
        assert!(!handoff_path(&d).exists());
    }

    #[test]
    fn hostile_files_are_ignored_or_cleaned() {
        let d = tmp("wrogie");
        std::fs::write(handoff_path(&d), b"{niepelny").unwrap();
        assert!(read_handoff(&d, 10).is_none());
                // a file written by someone else with control characters and over-long fields gets sanitised
        let raw = serde_json::json!({"klasa": "KONSOLE\n", "tytul": "x\u{7}y", "tekst": "a\u{1b}b", "t": 10});
        std::fs::write(handoff_path(&d), serde_json::to_vec(&raw).unwrap()).unwrap();
        let h = read_handoff(&d, 11).unwrap();
        assert_eq!((h.klasa.as_str(), h.tytul.as_str(), h.tekst.as_str()), ("konsole", "xy", "ab"));
                // a symlink is not read
        let target = d.join("cel.json");
        std::fs::rename(handoff_path(&d), &target).unwrap();
        std::os::unix::fs::symlink(&target, handoff_path(&d)).unwrap();
        assert!(read_handoff(&d, 11).is_none());
                // a file that is too large
        std::fs::remove_file(handoff_path(&d)).unwrap();
        std::fs::write(handoff_path(&d), vec![b' '; (MAX_HANDOFF_BYTES + 1) as usize]).unwrap();
        assert!(read_handoff(&d, 11).is_none());
        assert!(take_handoff(&d, 11).is_none());
        assert!(!handoff_path(&d).exists(), "odbiór sprząta też zepsuty plik");
    }

    #[test]
    fn window_command_resolution() {
        assert_eq!(window_argv(None, None), ["diktilo-okno", "--tiketilo"]);
        assert_eq!(window_argv(Some("  "), Some("")), ["diktilo-okno", "--tiketilo"]);
                // the Steam shortcut "Diktilo" (no way to pass flags) — the window recognises the mode by the handoff
        assert_eq!(window_argv(None, Some("steam steam://rungameid/1")), ["steam", "steam://rungameid/1"]);
                // a separate command takes precedence
        assert_eq!(
            window_argv(Some(" diktilo-okno-box --tiketilo "), Some("steam steam://rungameid/1")),
            ["diktilo-okno-box", "--tiketilo"]
        );
    }

    #[test]
    fn mode_is_chosen_by_flag_env_or_pending_handoff_when_enabled() {
        let none = |_: &str| None;
        let args = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(mode_from(args(&["diktilo-okno", "--tiketilo"]), none, false, false));
        assert!(!mode_from(args(&["diktilo-okno", "--tiketilo=1"]), none, false, false));
        assert!(mode_from(Vec::new(), |k: &str| (k == ENV).then(|| " Tak ".into()), false, false));
        assert!(!mode_from(Vec::new(), |_: &str| Some("0".into()), false, false));
                // start without flags: only with the mode enabled and a fresh handoff
        assert!(mode_from(Vec::new(), none, true, true));
        assert!(!mode_from(Vec::new(), none, true, false), "zwykłe Diktilo bez przekazania zostaje zwykłym Diktilo");
        assert!(!mode_from(Vec::new(), none, false, true), "tryb wyłączony w configu: nic się nie zmienia");
    }

    #[test]
    fn navigation_allowlist_compares_origins_only() {
        let ok = "https://deck-host.example.ts.net:10011/?ui=deck";
        assert!(same_origin(ok, "https://deck-host.example.ts.net:10011/inna/sciezka?x=1"));
        assert!(same_origin(ok, "HTTPS://DECK-HOST.EXAMPLE.TS.NET:10011/"));
        for bad in [
            "https://deck-host.example.ts.net:10012/",
            "https://deck-host.example.ts.net/",
            "http://deck-host.example.ts.net:10011/",
            "https://deck-host.example.ts.net:10011@zly.example/",
            "https://zly.example/?https://deck-host.example.ts.net:10011/",
            "https://deck-host.example.ts.net.zly.example:10011/",
            "tauri://localhost/tiketilo.html",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!same_origin(ok, bad), "{bad}");
        }
        assert!(!same_origin("not a url", ok), "zły adres z configu nic nie dopuszcza");
        assert_eq!(origin_of("ftp://host/"), None);
    }

    #[test]
    fn open_writes_handoff_and_keeps_a_waiting_one_on_reopen() {
        let d = tmp("otwarcie");
                // `true` (a program with no effect) stands in for the window
        let mode = Mode { dir: d.clone(), argv: vec!["true".into()] };
        open(&mode, "Konsole", "Tytuł", "uwaga", 1000).unwrap();
        let h = read_handoff(&d, 1001).unwrap();
        assert_eq!((h.klasa.as_str(), h.tekst.as_str()), ("konsole", "uwaga"));
                // opening without dictation does not overwrite a waiting note
        open(&mode, "vivaldi", "inny", "", 1002).unwrap();
        assert_eq!(read_handoff(&d, 1003).unwrap().tekst, "uwaga");
                // when nothing is waiting, opening without dictation writes just the class and title
        clear_handoff(&d);
        open(&mode, "vivaldi", "inny", "  ", 1004).unwrap();
        let h = read_handoff(&d, 1005).unwrap();
        assert_eq!((h.klasa.as_str(), h.tytul.as_str(), h.tekst.as_str()), ("vivaldi", "inny", ""));
                // no window program = an error, but the handoff stays (it can be opened again)
        let broken = Mode { dir: d, argv: vec!["/nie/ma/takiego-okna".into()] };
        assert!(open(&broken, "a", "b", "c", 1006).is_err());
    }
}
