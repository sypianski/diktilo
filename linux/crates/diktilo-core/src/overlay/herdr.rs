//! Herdr layout from the VPS: the focused pane, its rectangle in cells and the rows of the `❯` field.
//!
//! Herdr runs on a remote server (`ssh my-server` in Konsole on the Deck), so the layout is fetched with a single query to
//! its shell (a long-lived session, and if it fails a one-off `ssh <host> bash -c '…'`):
//! `herdr pane layout` (no arguments: the globally focused pane, its rectangle and area) +
//! the visible lines of that pane with colours (`herdr pane read --format ansi`). The response is JSON,
//! a `---` line and text with ANSI sequences; from it come both the field rows (`────`, `❯`) and the text
//! the user has already typed (distinguished from the dimmed hint). Parsing is pure
//! (tests without a network).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::anchor::CellRect;
use crate::focus::CommandRunner;

/// Script executed on the Herdr host (no apostrophes: on fallback the whole thing goes into
/// `bash -c '…'`, and the login shell on the VPS is fish). `herdr pane layout` without arguments gives the layout of the
/// globally focused pane (same as `focused_pane_id` from the snapshot, verified), the pane id
/// is cut out of its JSON with bash alone (no `jq` and no 30 KB snapshot: ~40 → ~14 ms on the VPS).
/// Prints the layout JSON, a `---` line and the visible text with colours.
const REMOTE_SCRIPT: &str = r#"L=$(herdr pane layout) || exit 1; P=${L#*\"focused_pane_id\":\"}; P=${P%%\"*}; printf "%s\n" "$L"; echo ---; herdr pane read "$P" --source visible --format ansi"#;

/// Layout of the focused pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrLayout {
    pub pane: CellRect,
    pub area: CellRect,
    /// First and last row of the text field in the pane (with the lines), from 0.
    pub input: Option<(u32, u32)>,
    /// Text the user has already typed in the field (rows without `❯` and indentation, without the Claude Code
    /// hint); empty = the field is empty or could not be read safely.
    pub typed: Vec<String>,
}

#[derive(Deserialize)]
struct RawRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[derive(Deserialize)]
struct RawPane {
    pane_id: String,
    rect: RawRect,
    #[serde(default)]
    focused: bool,
}

#[derive(Deserialize)]
struct RawLayout {
    area: RawRect,
    #[serde(default)]
    focused_pane_id: String,
    panes: Vec<RawPane>,
}

/// Response of `herdr pane layout`: `{"result":{"layout":{…}}}`.
#[derive(Deserialize)]
struct RawEnvelope {
    result: RawEnvelopeResult,
}

#[derive(Deserialize)]
struct RawEnvelopeResult {
    layout: RawLayout,
}

impl From<RawRect> for CellRect {
    fn from(r: RawRect) -> Self {
        CellRect { x: r.x, y: r.y, w: r.width, h: r.height }
    }
}

/// Queries Herdr on `host` over SSH. `None` = no connection, no Herdr, or an unreadable
/// response (the overlay then falls back to the regular pill).
pub fn query(runner: &dyn CommandRunner, host: &str) -> Option<HerdrLayout> {
    query_with(runner, host, runtime_dir().as_deref())
}

fn runtime_dir() -> Option<String> {
    std::env::var("XDG_RUNTIME_DIR").ok()
}

fn host_is_safe(host: &str) -> bool {
    !(host.is_empty() || host.starts_with('-') || host.chars().any(|c| c.is_whitespace() || c.is_control()))
}

/// SSH options sharing one connection between queries (`ControlMaster`): without them
/// every recording pays for a new connection, and the first after a pause takes over a second. The socket
/// lies in the user's private directory (`XDG_RUNTIME_DIR`); without it (or with a strange path)
/// a regular connection per query remains.
fn mux_options(runtime_dir: Option<&str>) -> Vec<String> {
    let ok = |d: &&str| d.starts_with('/') && !d.chars().any(|c| c.is_whitespace() || c.is_control() || c == '%');
    match runtime_dir.filter(ok) {
        Some(d) => [
            "-o", "ControlMaster=auto",
            "-o", &format!("ControlPath={d}/diktilo-herdr-%C"),
            "-o", "ControlPersist=3600",
            "-o", "ServerAliveInterval=30",
        ]
        .map(String::from)
        .to_vec(),
        None => Vec::new(),
    }
}

fn ssh(runner: &dyn CommandRunner, host: &str, runtime_dir: Option<&str>, remote: &str) -> Option<String> {
    let mut args: Vec<String> = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=2"].map(String::from).to_vec();
    args.extend(mux_options(runtime_dir));
    args.extend(["--".to_owned(), host.to_owned(), remote.to_owned()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    runner.run("ssh", &args, None)
}

fn query_with(runner: &dyn CommandRunner, host: &str, runtime_dir: Option<&str>) -> Option<HerdrLayout> {
    if !host_is_safe(host) {
        return None;
    }
    let out = ssh(runner, host, runtime_dir, &format!("bash -c '{REMOTE_SCRIPT}'"))?;
    parse_response(&out)
}

/// Marker of the end of a reply in the session (a separate line after the script result).
const END: &str = "__DIKTILO_END__";
/// How long we wait for a reply from a settled session.
const REPLY: Duration = Duration::from_millis(1500);
/// First reply of a new session: includes establishing the connection and starting fish (~1.3 s).
const FIRST_REPLY: Duration = Duration::from_secs(3);

/// A long-lived `bash` shell on the Herdr host: each query is one line on its stdin and the
/// reply runs up to the [`END`] marker. Starting fish as a login shell (~220 ms: `config.fish` does
/// `brew shellenv`, `op whoami`…) and the handshake are paid once, not at every recording; the
/// query itself is then network + 15 ms. A session that did not respond in time or died is
/// considered broken and dropped (drop kills the process) — the caller falls back to a one-off query.
pub struct Session {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
    answered: bool,
    broken: bool,
}

/// A session slot shared between queries (recordings come from separate threads).
pub type SessionSlot = Mutex<Option<Session>>;

impl Session {
    /// Opens a session with the host (host checked; the remote command is fixed). The connection
    /// is established in the background — the first `ask` waits for it ([`FIRST_REPLY`]).
    pub fn open(host: &str) -> Option<Session> {
        if !host_is_safe(host) {
            return None;
        }
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-o", "BatchMode=yes",
            "-o", "ConnectTimeout=2",
            // a broken link ends the session in ~30 s instead of hanging until the first query
            "-o", "ServerAliveInterval=15",
            "-o", "ServerAliveCountMax=2",
            "--", host, "bash --noprofile --norc -s",
        ]);
        Self::spawn(cmd)
    }

    fn spawn(mut cmd: Command) -> Option<Session> {
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let (stdin, stdout) = (child.stdin.take()?, child.stdout.take()?);
        let (tx, lines) = mpsc::channel();
        std::thread::Builder::new()
            .name("diktilo-herdr-session".into())
            .spawn(move || {
                let (mut reader, mut buf) = (BufReader::new(stdout), Vec::new());
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buf);
                            if tx.send(line.trim_end_matches('\n').to_owned()).is_err() {
                                break;
                            }
                        }
                    }
                }
            })
            .ok()?;
        Some(Session { child, stdin, lines, answered: false, broken: false })
    }

    /// Runs `script` in a subshell (its `exit` does not kill the session) and returns everything it
    /// printed, up to the end marker. `None` = no reply within `timeout`, end of session or a write
    /// error; the session is then broken.
    fn ask(&mut self, script: &str, timeout: Duration) -> Option<String> {
        if self.broken {
            return None;
        }
        while self.lines.try_recv().is_ok() {} // leftovers nobody is waiting for
        let request = format!("( {script} ); echo; echo {END}\n");
        if self.stdin.write_all(request.as_bytes()).and_then(|()| self.stdin.flush()).is_err() {
            self.broken = true;
            return None;
        }
        let sent = Instant::now();
        let deadline = sent + timeout;
        let mut out = String::new();
        let mut first = None;
        loop {
            match self.lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(line) if line == END => {
                    self.answered = true;
                    tracing::info!(
                        "nakładka: sesja Herdra — pierwsza linia po {} ms, koniec po {} ms",
                        first.map_or(0, |t: Instant| t.duration_since(sent).as_millis()),
                        sent.elapsed().as_millis()
                    );
                    return Some(out);
                }
                Ok(line) => {
                    first.get_or_insert_with(Instant::now);
                    out.push_str(&line);
                    out.push('\n');
                }
                Err(_) => {
                    self.broken = true;
                    return None;
                }
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A single query through the session from `slot` (opened via `open` if needed). `Err` = session
/// unavailable or did not respond (the caller falls back to a one-off query); `Ok(None)` =
/// the session works, but this is not Herdr with a field, or the reply is unreadable.
fn query_session(
    slot: &SessionSlot,
    host: &str,
    open: &dyn Fn(&str) -> Option<Session>,
    script: &str,
) -> Result<Option<HerdrLayout>, ()> {
    if !host_is_safe(host) {
        return Ok(None);
    }
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|s| s.broken) {
        *guard = None;
    }
    if guard.is_none() {
        *guard = open(host);
    }
    let session = guard.as_mut().ok_or(())?;
    let timeout = if session.answered { REPLY } else { FIRST_REPLY };
    match session.ask(script, timeout) {
        Some(out) => Ok(parse_response(&out)),
        None => {
            *guard = None;
            Err(())
        }
    }
}

/// Herdr layout through the long-lived session; without a session a regular one-off [`query`].
pub fn query_fast(runner: &dyn CommandRunner, slot: &SessionSlot, host: &str) -> Option<HerdrLayout> {
    match query_session(slot, host, &Session::open, REMOTE_SCRIPT) {
        Ok(layout) => layout,
        Err(()) => {
            tracing::info!("nakładka: sesja z Herdrem niedostępna — zapytanie jednorazowe");
            query(runner, host)
        }
    }
}

/// Whether `slot` holds a live session. After an [`query_fast`] error there is none — the caller can then open
/// a new one in the background ([`warm`]) instead of paying for the connection only at the next recording.
pub fn session_ready(slot: &SessionSlot) -> bool {
    slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| !s.broken)
}

/// Opens a session in advance (when the overlay starts), so that the first recording does not pay for establishing
/// it. `true` = the session responds.
pub fn warm(slot: &SessionSlot, host: &str) -> bool {
    query_session(slot, host, &Session::open, "true").is_ok()
}

/// Takes apart the [`REMOTE_SCRIPT`] reply: layout JSON, `---`, visible lines with colours.
pub fn parse_response(out: &str) -> Option<HerdrLayout> {
    let (json, ansi) = out.split_once("\n---\n").or_else(|| out.split_once("\n---"))?;
    let RawLayout { area, focused_pane_id, mut panes } = serde_json::from_str::<RawEnvelope>(json.trim()).ok()?.result.layout;
    let at = panes
        .iter()
        .position(|p| p.pane_id == focused_pane_id)
        .or_else(|| panes.iter().position(|p| p.focused))?;
    let pane: CellRect = panes.swap_remove(at).rect.into();
    let visible: String = ansi.lines().map(|l| plain(l, false)).collect::<Vec<_>>().join("\n");
    let input = find_input_rows(&visible).filter(|&(_, last)| last < pane.h);
    let typed = input.map(|(first, last)| typed_text(ansi, first, last)).unwrap_or_default();
    Some(HerdrLayout { input, typed, area: area.into(), pane })
}

/// A line made only of horizontal-rule characters (border of the Claude Code field).
fn is_rule(line: &str) -> bool {
    let t = line.trim();
    t.chars().count() >= 8 && t.chars().all(|c| c == '─' || c == '━' || c == '—')
}

/// Rows of the `❯` field: the last pair of `────` lines with a line starting with `❯`/`>` between
/// them (below the field there is a status bar, so it is not the last line of the pane). Returns the row of the upper
/// and lower line, from 0.
pub fn find_input_rows(visible: &str) -> Option<(u32, u32)> {
    let lines: Vec<&str> = visible.lines().collect();
    let rules: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| is_rule(l)).map(|(i, _)| i).collect();
    rules.windows(2).rev().find_map(|w| {
        let (a, b) = (w[0], w[1]);
        let prompt = lines.get(a + 1)?.trim_start();
        (b > a + 1 && b - a <= 12 && (prompt.starts_with('❯') || prompt.starts_with('>')))
            .then_some((a as u32, b as u32))
    })
}

/// Text typed in the field: the rows between the `────` lines (from `first` to `last`) from the ANSI version,
/// without `❯` and indentation (two columns), without dimmed text (SGR 2 — that is how Claude Code draws the
/// hint in an empty field) and without the cursor (a negative-video space at the end). When the ANSI rows do not
/// match the layout (the `────` lines are not where they should be) — empty result, better not to
/// show text than to show someone else's.
pub fn typed_text(ansi: &str, first: u32, last: u32) -> Vec<String> {
    let lines: Vec<&str> = ansi.lines().collect();
    let (first, last) = (first as usize, last as usize);
    let rule = |i: usize| lines.get(i).is_some_and(|l| is_rule(&plain(l, false)));
    if last <= first || !rule(first) || !rule(last) {
        return Vec::new();
    }
    let mut out: Vec<String> = (first + 1..last)
        .map(|i| {
            let text = plain(lines[i], true);
            let text = if i == first + 1 { text.trim_start() } else { text.as_str() };
            let rest: String = text.chars().skip(2).collect();
            rest.replace('\u{a0}', " ").trim_end().to_owned()
        })
        .collect();
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}

/// Row characters without ANSI sequences and control characters. With `drop_dim` it also skips dimmed
/// text, but not the first two columns (the `❯` marker and indentation).
fn plain(line: &str, drop_dim: bool) -> String {
    let mut out = String::new();
    let (mut dim, mut col) = (false, 0usize);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            let mut params = String::new();
            let mut fin = None;
            if chars.clone().next() == Some('[') {
                chars.next();
                for d in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&d) {
                        fin = Some(d);
                        break;
                    }
                    params.push(d);
                }
            }
            if fin == Some('m') {
                sgr(&params, &mut dim);
            }
        } else if !c.is_control() {
            if !(drop_dim && dim && col >= 2) {
                out.push(c);
            }
            col += 1;
        }
    }
    out
}

/// Changes the "dimmed" state according to SGR parameters (`ESC [ … m`).
fn sgr(params: &str, dim: &mut bool) {
    let mut it = params.split(';');
    while let Some(p) = it.next() {
        match p {
            "" | "0" | "22" => *dim = false,
            "2" => *dim = true,
            // 256-colour / truecolor: the sub-parameters are not attribute codes
            "38" | "48" | "58" => match it.next() {
                Some("5") => {
                    it.next();
                }
                Some("2") => {
                    for _ in 0..3 {
                        it.next();
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "  - ar5iv 2202.08970\n\n※ recap: coś\n\n──────────────────────────────\n❯ wysłałem podziękowanie\n──────────────────────────────\n  🏠 🦉 │ 18:53\n  -- INSERT -- ⏵⏵ auto mode on";

    /// Response of `herdr pane layout` for a 77×34 pane (the only one in the tile).
    fn json() -> String {
        json_h(34)
    }

    fn json_h(h: u32) -> String {
        format!(
            r#"{{"id":"cli:pane:layout","result":{{"layout":{{"area":{{"height":{h},"width":77,"x":0,"y":0}},"focused_pane_id":"wSM:p1","panes":[{{"focused":true,"pane_id":"wSM:p1","rect":{{"height":{h},"width":77,"x":0,"y":0}}}}],"splits":[],"tab_id":"wSM:t1","workspace_id":"wSM","zoomed":false}},"type":"pane_layout"}}}}"#
        )
    }

    #[test]
    fn input_box_is_found_between_the_last_rules() {
        assert_eq!(find_input_rows(SESSION), Some((4, 6)));
    }

    #[test]
    fn multiline_input_box_spans_all_its_rows() {
        let v = "tekst\n────────────\n❯ pierwsza\n  druga\n  trzecia\n────────────\npasek";
        assert_eq!(find_input_rows(v), Some((1, 5)));
    }

    #[test]
    fn last_box_wins_and_plain_rules_are_not_a_box() {
        let v = "────────────\n❯ stare\n────────────\ndiff\n────────────\n❯ nowe\n────────────\npasek";
        assert_eq!(find_input_rows(v), Some((4, 6)));
        assert_eq!(find_input_rows("────────────\nzwykły tekst\n────────────"), None);
        assert_eq!(find_input_rows("nic tu nie ma"), None);
    }

    const RULE: &str = "\u{1b}[0m\u{1b}[38;2;46;125;233m────────────────\u{1b}[0m";

    fn ansi(rows: &[&str]) -> String {
        std::iter::once("coś nad polem")
            .chain(std::iter::once(RULE))
            .chain(rows.iter().copied())
            .chain([RULE, "pasek"])
            .collect::<Vec<_>>()
            .join("\r\n")
    }

    #[test]
    fn typed_text_drops_the_prompt_the_indent_and_the_cursor() {
        let a = ansi(&["\u{1b}[0m❯\u{a0}Ala ma kota,\u{1b}[7m \u{1b}[27m", "  i psa"]);
        assert_eq!(typed_text(&a, 1, 4), ["Ala ma kota,", "i psa"]);
    }

    #[test]
    fn dim_placeholder_is_not_typed_text() {
        let a = ansi(&["❯\u{a0}\u{1b}[2mTry \"fix lint errors\"\u{1b}[22m"]);
        assert!(typed_text(&a, 1, 3).is_empty());
        // a colour inside the typed text (e.g. the /clear command) stays
        let b = ansi(&["❯\u{a0}\u{1b}[38;2;1;2;3m/clear\u{1b}[0m teraz"]);
        assert_eq!(typed_text(&b, 1, 3), ["/clear teraz"]);
        // `2` in the colour sub-parameters is not an attribute
        let c = ansi(&["❯\u{a0}\u{1b}[38;5;2mzielony\u{1b}[0m"]);
        assert_eq!(typed_text(&c, 1, 3), ["zielony"]);
    }

    #[test]
    fn empty_field_and_misaligned_rows_give_no_text() {
        assert!(typed_text(&ansi(&["❯\u{a0}"]), 1, 3).is_empty());
        // ANSI rows shifted relative to the layout (the `────` line not where it should be)
        let a = ansi(&["❯\u{a0}cudzy tekst"]);
        assert!(typed_text(&a, 0, 3).is_empty());
        assert!(typed_text(&a, 1, 9).is_empty());
        assert!(typed_text(&a, 3, 1).is_empty());
    }

    #[test]
    fn response_carries_the_typed_text_and_the_rows_come_from_the_same_ansi() {
        let a = ansi(&["❯\u{a0}Ala ma kota"]);
        let l = parse_response(&format!("{}\n---\n{}\n", json(), a)).unwrap();
        assert_eq!(l.input, Some((1, 3)), "wiersze pola z tekstu z sekwencjami ANSI");
        assert_eq!(l.typed, ["Ala ma kota"]);
        // an empty prompt with just `❯` and NBSP: the field is there, there is no text
        let empty = ansi(&["❯\u{a0}"]);
        let l = parse_response(&format!("{}\n---\n{}\n", json(), empty)).unwrap();
        assert_eq!(l.input, Some((1, 3)));
        assert!(l.typed.is_empty());
    }

    #[test]
    fn the_pane_is_picked_by_the_focused_id_with_a_fallback_to_the_focused_flag() {
        let two = |id: &str| {
            format!(
                r#"{{"result":{{"layout":{{"area":{{"height":34,"width":114,"x":0,"y":0}},"focused_pane_id":"{id}","panes":[{{"focused":false,"pane_id":"a","rect":{{"height":34,"width":50,"x":0,"y":0}}}},{{"focused":true,"pane_id":"b","rect":{{"height":34,"width":63,"x":51,"y":0}}}}]}}}}}}"#
            )
        };
        let rect = |id: &str| parse_response(&format!("{}\n---\nx\n", two(id))).map(|l| l.pane);
        assert_eq!(rect("a"), Some(CellRect { x: 0, y: 0, w: 50, h: 34 }));
        assert_eq!(rect("b"), Some(CellRect { x: 51, y: 0, w: 63, h: 34 }));
        assert_eq!(rect("zniknął"), Some(CellRect { x: 51, y: 0, w: 63, h: 34 }), "wg flagi `focused`");
    }

    #[test]
    fn response_gives_pane_rect_and_input_rows() {
        let out = format!("{}\n---\n{}\n", json(), SESSION);
        let l = parse_response(&out).unwrap();
        assert_eq!(l.pane, CellRect { x: 0, y: 0, w: 77, h: 34 });
        assert_eq!(l.area, l.pane);
        assert_eq!(l.input, Some((4, 6)));
    }

    #[test]
    fn response_without_a_box_still_gives_the_layout() {
        let out = format!("{}\n---\nbash$ ls\n", json());
        assert_eq!(parse_response(&out).unwrap().input, None);
    }

    #[test]
    fn rows_beyond_the_pane_are_dropped() {
        let out = format!(
            "{}\n---\nx\n────────────\n❯ a\n────────────\np\nq\nr\n────────────\n❯ b\n────────────\n",
            json_h(5)
        );
        assert_eq!(parse_response(&out).unwrap().input, None);
    }

    #[test]
    fn garbage_gives_nothing() {
        assert!(parse_response("").is_none());
        assert!(parse_response("Error: no server\n---\n").is_none());
    }

    struct Fake(std::cell::RefCell<Vec<String>>);
    impl CommandRunner for Fake {
        fn run(&self, program: &str, args: &[&str], _display: Option<&str>) -> Option<String> {
            self.0.borrow_mut().push(format!("{program} {}", args.join(" ")));
            Some(format!("{}\n---\n{}", json(), SESSION))
        }
    }

    #[test]
    fn query_runs_one_ssh_with_a_bash_wrapped_script() {
        let f = Fake(Default::default());
        assert!(query_with(&f, "my-server", None).is_some());
        let calls = f.0.borrow();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("ssh -o BatchMode=yes -o ConnectTimeout=2 -- my-server bash -c '"));
        assert!(!REMOTE_SCRIPT.contains('\''), "apostrof zepsułby bash -c '…' pod fishem");
    }

    #[test]
    fn query_shares_one_connection_when_there_is_a_private_runtime_dir() {
        let f = Fake(Default::default());
        assert!(query_with(&f, "my-server", Some("/run/user/1000")).is_some());
        let call = f.0.borrow()[0].clone();
        assert!(call.starts_with("ssh -o BatchMode=yes -o ConnectTimeout=2 -o ControlMaster=auto "));
        assert!(call.contains("-o ControlPath=/run/user/1000/diktilo-herdr-%C "));
        assert!(call.contains("-o ControlPersist=3600"));
        assert!(call.contains(" -- my-server bash -c '"), "opcje przed `--`, host po nim");
    }

    #[test]
    fn odd_runtime_dirs_fall_back_to_a_plain_connection() {
        for d in ["", "względna/ścieżka", "/run/user/1 000", "/run/user/%h", "/run/a\nb"] {
            assert!(mux_options(Some(d)).is_empty(), "{d:?}");
        }
        assert!(mux_options(None).is_empty());
    }

    fn local() -> Session {
        let mut cmd = Command::new("bash");
        cmd.args(["--noprofile", "--norc", "-s"]);
        Session::spawn(cmd).unwrap()
    }

    const SEC: Duration = Duration::from_secs(2);

    #[test]
    fn session_reuses_one_shell_and_survives_an_exit_in_the_script() {
        let mut s = local();
        let a = s.ask("echo $$", SEC).unwrap();
        assert_eq!(s.ask("exit 1", SEC).as_deref(), Some("\n"), "exit kończy podpowłokę, nie sesję");
        let b = s.ask("echo $$", SEC).unwrap();
        assert!(!a.trim().is_empty() && a == b, "ta sama powłoka: {a:?} vs {b:?}");
        assert!(s.answered && !s.broken);
    }

    #[test]
    fn session_that_is_silent_or_dead_is_broken_and_stays_so() {
        let mut slow = local();
        assert!(slow.ask("sleep 3", Duration::from_millis(200)).is_none());
        assert!(slow.broken);
        assert!(slow.ask("echo x", SEC).is_none(), "zepsutej sesji nie używamy ponownie");
        let mut dead = local();
        assert!(dead.ask("kill -9 $$", SEC).is_none(), "powłoka zabita w środku zapytania");
        assert!(dead.broken);
    }

    #[test]
    fn query_session_opens_once_parses_and_reports_a_lost_session() {
        let slot: SessionSlot = Mutex::new(None);
        let opened = std::cell::Cell::new(0);
        let open = |_: &str| {
            opened.set(opened.get() + 1);
            let mut cmd = Command::new("bash");
            cmd.args(["--noprofile", "--norc", "-s"]);
            Session::spawn(cmd)
        };
        let script = format!("echo '{}'; echo ---; echo tekst", json());
        for _ in 0..2 {
            let l = query_session(&slot, "my-server", &open, &script).unwrap().unwrap();
            assert_eq!(l.pane, CellRect { x: 0, y: 0, w: 77, h: 34 });
        }
        assert_eq!(opened.get(), 1, "druga odpowiedź z tej samej sesji");
        assert_eq!(query_session(&slot, "my-server", &open, "echo nic").unwrap(), None, "to nie Herdr");
        assert_eq!(opened.get(), 1, "nieczytelna odpowiedź nie psuje sesji");
        assert!(session_ready(&slot));
        *slot.lock().unwrap() = None;
        assert!(!session_ready(&slot), "po zerwaniu nie ma sesji i można otworzyć nową");
        assert!(query_session(&slot, "my-server", &|_| None, &script).is_err(), "brak sesji → zapytanie jednorazowe");
        assert_eq!(query_session(&slot, "-oProxyCommand=x", &open, &script).unwrap(), None);
    }

    #[test]
    fn suspicious_hosts_never_reach_ssh() {
        let f = Fake(Default::default());
        for h in ["", "-oProxyCommand=x", "a b", "my-server\n"] {
            assert!(query(&f, h).is_none(), "{h:?}");
        }
        assert!(f.0.borrow().is_empty());
    }
}
