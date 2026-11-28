//! Układ Herdra z VPS: pane z fokusem, jego prostokąt w komórkach i wiersze pola `❯`.
//!
//! Herdr działa na VPS (`ssh myvps` w Konsole na Decku), więc układ pobiera jedno zapytanie do
//! jego powłoki (długo żyjąca sesja, a przy jej awarii jednorazowe `ssh <host> bash -c '…'`):
//! `herdr pane layout` (bez argumentów: pane z globalnym fokusem, jego prostokąt i obszar) +
//! widoczne linie tego pane'u z kolorami (`herdr pane read --format ansi`). Odpowiedź to JSON,
//! linia `---` i tekst z sekwencjami ANSI; z niego wychodzą i wiersze pola (`────`, `❯`), i tekst,
//! który użytkownik już wpisał (odróżniony od przyciemnionej podpowiedzi). Parsowanie jest czyste
//! (testy bez sieci).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::anchor::CellRect;
use crate::focus::CommandRunner;

/// Skrypt wykonywany na hoście Herdra (bez apostrofów: w razie spadku całość idzie w
/// `bash -c '…'`, a login shell na VPS to fish). `herdr pane layout` bez argumentów daje układ
/// pane'u z globalnym fokusem (to samo co `focused_pane_id` ze snapshotu, sprawdzone), id pane'u
/// wycinamy z jego JSON-a samym bashem (bez `jq` i bez 30 KB snapshotu: ~40 → ~14 ms na VPS).
/// Wypisuje JSON układu, linię `---` i widoczny tekst z kolorami.
const REMOTE_SCRIPT: &str = r#"L=$(herdr pane layout) || exit 1; P=${L#*\"focused_pane_id\":\"}; P=${P%%\"*}; printf "%s\n" "$L"; echo ---; herdr pane read "$P" --source visible --format ansi"#;

/// Układ pane'u z fokusem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrLayout {
    pub pane: CellRect,
    pub area: CellRect,
    /// Pierwszy i ostatni wiersz pola tekstowego w pane'ie (z liniami), od 0.
    pub input: Option<(u32, u32)>,
    /// Tekst, który użytkownik już wpisał w polu (wiersze bez `❯` i wcięcia, bez podpowiedzi
    /// Claude Code); puste = pole puste albo nie dało się go bezpiecznie odczytać.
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

/// Odpowiedź `herdr pane layout`: `{"result":{"layout":{…}}}`.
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

/// Pyta Herdra na `host` przez SSH. `None` = brak połączenia, brak Herdra albo nieczytelna
/// odpowiedź (nakładka wraca wtedy do zwykłej pigułki).
pub fn query(runner: &dyn CommandRunner, host: &str) -> Option<HerdrLayout> {
    query_with(runner, host, runtime_dir().as_deref())
}

fn runtime_dir() -> Option<String> {
    std::env::var("XDG_RUNTIME_DIR").ok()
}

fn host_is_safe(host: &str) -> bool {
    !(host.is_empty() || host.starts_with('-') || host.chars().any(|c| c.is_whitespace() || c.is_control()))
}

/// Opcje SSH współdzielące jedno połączenie między zapytaniami (`ControlMaster`): bez tego
/// każde nagranie płaci za nowe połączenie, a pierwsze po przerwie trwa ponad sekundę. Gniazdo
/// leży w prywatnym katalogu użytkownika (`XDG_RUNTIME_DIR`); bez niego (albo z dziwną ścieżką)
/// zostaje zwykłe połączenie na zapytanie.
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

/// Znacznik końca odpowiedzi w sesji (osobna linia po wyniku skryptu).
const END: &str = "__DIKTILO_END__";
/// Ile czekamy na odpowiedź ustabilizowanej sesji.
const REPLY: Duration = Duration::from_millis(1500);
/// Pierwsza odpowiedź nowej sesji: wlicza nawiązanie połączenia i start fisha (~1,3 s).
const FIRST_REPLY: Duration = Duration::from_secs(3);

/// Długo żyjąca powłoka `bash` na hoście Herdra: każde zapytanie to jedna linia na jej stdin i
/// odpowiedź do znacznika [`END`]. Start fisha jako login shella (~220 ms: `config.fish` robi
/// `brew shellenv`, `op whoami`…) i handshake płacimy raz, nie przy każdym nagraniu; samo
/// zapytanie to wtedy sieć + 15 ms. Sesja, która nie odpowiedziała w czasie albo padła, jest
/// uznana za zepsutą i porzucana (drop zabija proces) — wołający wraca do zapytania jednorazowego.
pub struct Session {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
    answered: bool,
    broken: bool,
}

/// Miejsce na sesję współdzielone między zapytaniami (nagrania idą z osobnych wątków).
pub type SessionSlot = Mutex<Option<Session>>;

impl Session {
    /// Otwiera sesję z hostem (host sprawdzony; polecenie zdalne jest stałe). Połączenie
    /// nawiązuje się w tle — pierwsze `ask` czeka na nie ([`FIRST_REPLY`]).
    pub fn open(host: &str) -> Option<Session> {
        if !host_is_safe(host) {
            return None;
        }
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-o", "BatchMode=yes",
            "-o", "ConnectTimeout=2",
            // zerwane łącze kończy sesję w ~30 s zamiast wisieć do pierwszego zapytania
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

    /// Uruchamia `script` w podpowłoce (jego `exit` nie zabija sesji) i zwraca wszystko, co
    /// wypisał, do znacznika końca. `None` = brak odpowiedzi w `timeout`, koniec sesji albo błąd
    /// zapisu; sesja jest wtedy zepsuta.
    fn ask(&mut self, script: &str, timeout: Duration) -> Option<String> {
        if self.broken {
            return None;
        }
        while self.lines.try_recv().is_ok() {} // resztki, których nikt nie czeka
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

/// Jedno zapytanie przez sesję z `slot` (w razie potrzeby otwieranej przez `open`). `Err` = sesja
/// niedostępna albo nie odpowiedziała (wołający spada na zapytanie jednorazowe); `Ok(None)` =
/// sesja działa, ale to nie Herdr z polem albo odpowiedź nieczytelna.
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

/// Układ Herdra przez długo żyjącą sesję; bez sesji zwykłe jednorazowe [`query`].
pub fn query_fast(runner: &dyn CommandRunner, slot: &SessionSlot, host: &str) -> Option<HerdrLayout> {
    match query_session(slot, host, &Session::open, REMOTE_SCRIPT) {
        Ok(layout) => layout,
        Err(()) => {
            tracing::info!("nakładka: sesja z Herdrem niedostępna — zapytanie jednorazowe");
            query(runner, host)
        }
    }
}

/// Czy w `slot` jest żywa sesja. Po błędzie [`query_fast`] jej nie ma — wołający może wtedy otworzyć
/// nową w tle ([`warm`]), zamiast płacić za połączenie dopiero przy następnym nagraniu.
pub fn session_ready(slot: &SessionSlot) -> bool {
    slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|s| !s.broken)
}

/// Otwiera sesję z góry (przy starcie nakładki), żeby pierwsze nagranie nie płaciło za jej
/// nawiązanie. `true` = sesja odpowiada.
pub fn warm(slot: &SessionSlot, host: &str) -> bool {
    query_session(slot, host, &Session::open, "true").is_ok()
}

/// Rozbiera odpowiedź [`REMOTE_SCRIPT`]: JSON układu, `---`, widoczne linie z kolorami.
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

/// Linia złożona z samych znaków poziomej kreski (obramowanie pola Claude Code).
fn is_rule(line: &str) -> bool {
    let t = line.trim();
    t.chars().count() >= 8 && t.chars().all(|c| c == '─' || c == '━' || c == '—')
}

/// Wiersze pola `❯`: ostatnia para linii `────` z linią zaczynającą się od `❯`/`>` między
/// nimi (pod polem jest pasek stanu, więc to nie ostatnia linia pane'u). Zwraca wiersz górnej
/// i dolnej linii, od 0.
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

/// Tekst wpisany w polu: wiersze między liniami `────` (od `first` do `last`) z wersji ANSI,
/// bez `❯` i wcięcia (dwie kolumny), bez tekstu przyciemnionego (SGR 2 — tak Claude Code rysuje
/// podpowiedź w pustym polu) i bez kursora (negatyw spacji na końcu). Gdy wiersze ANSI nie
/// pokrywają się z układem (linie `────` nie leżą tam, gdzie powinny) — pusty wynik, lepiej nie
/// pokazać tekstu niż pokazać cudzy.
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

/// Znaki wiersza bez sekwencji ANSI i znaków sterujących. Z `drop_dim` pomija też tekst
/// przyciemniony, ale nie dwie pierwsze kolumny (znacznik `❯` i wcięcie).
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

/// Zmienia stan „przyciemnione” według parametrów SGR (`ESC [ … m`).
fn sgr(params: &str, dim: &mut bool) {
    let mut it = params.split(';');
    while let Some(p) = it.next() {
        match p {
            "" | "0" | "22" => *dim = false,
            "2" => *dim = true,
            // kolor 256 / truecolor: podparametry nie są kodami atrybutów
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

    /// Odpowiedź `herdr pane layout` dla pane'u 77×34 (jedyny w kafelku).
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
        // kolor w środku wpisanego tekstu (np. polecenie /clear) zostaje
        let b = ansi(&["❯\u{a0}\u{1b}[38;2;1;2;3m/clear\u{1b}[0m teraz"]);
        assert_eq!(typed_text(&b, 1, 3), ["/clear teraz"]);
        // `2` w podparametrach koloru to nie atrybut dim
        let c = ansi(&["❯\u{a0}\u{1b}[38;5;2mzielony\u{1b}[0m"]);
        assert_eq!(typed_text(&c, 1, 3), ["zielony"]);
    }

    #[test]
    fn empty_field_and_misaligned_rows_give_no_text() {
        assert!(typed_text(&ansi(&["❯\u{a0}"]), 1, 3).is_empty());
        // wiersze ANSI przesunięte względem układu (linia `────` nie tam, gdzie trzeba)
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
        // pusty prompt z samym `❯` i NBSP: pole jest, tekstu nie ma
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
        assert!(query_with(&f, "myvps", None).is_some());
        let calls = f.0.borrow();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("ssh -o BatchMode=yes -o ConnectTimeout=2 -- myvps bash -c '"));
        assert!(!REMOTE_SCRIPT.contains('\''), "apostrof zepsułby bash -c '…' pod fishem");
    }

    #[test]
    fn query_shares_one_connection_when_there_is_a_private_runtime_dir() {
        let f = Fake(Default::default());
        assert!(query_with(&f, "myvps", Some("/run/user/1000")).is_some());
        let call = f.0.borrow()[0].clone();
        assert!(call.starts_with("ssh -o BatchMode=yes -o ConnectTimeout=2 -o ControlMaster=auto "));
        assert!(call.contains("-o ControlPath=/run/user/1000/diktilo-herdr-%C "));
        assert!(call.contains("-o ControlPersist=3600"));
        assert!(call.contains(" -- myvps bash -c '"), "opcje przed `--`, host po nim");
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
            let l = query_session(&slot, "myvps", &open, &script).unwrap().unwrap();
            assert_eq!(l.pane, CellRect { x: 0, y: 0, w: 77, h: 34 });
        }
        assert_eq!(opened.get(), 1, "druga odpowiedź z tej samej sesji");
        assert_eq!(query_session(&slot, "myvps", &open, "echo nic").unwrap(), None, "to nie Herdr");
        assert_eq!(opened.get(), 1, "nieczytelna odpowiedź nie psuje sesji");
        assert!(session_ready(&slot));
        *slot.lock().unwrap() = None;
        assert!(!session_ready(&slot), "po zerwaniu nie ma sesji i można otworzyć nową");
        assert!(query_session(&slot, "myvps", &|_| None, &script).is_err(), "brak sesji → zapytanie jednorazowe");
        assert_eq!(query_session(&slot, "-oProxyCommand=x", &open, &script).unwrap(), None);
    }

    #[test]
    fn suspicious_hosts_never_reach_ssh() {
        let f = Fake(Default::default());
        for h in ["", "-oProxyCommand=x", "a b", "myvps\n"] {
            assert!(query(&f, h).is_none(), "{h:?}");
        }
        assert!(f.0.borrow().is_empty());
    }
}
