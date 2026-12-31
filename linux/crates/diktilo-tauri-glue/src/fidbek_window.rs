//! Feedback with a window on the Tauri window side (the `fidbek_*` commands and the form-showing state machine).
//!
//! The daemon (`diktilo-core::fidbek`, `fidbek_okno = true`) takes a screenshot and writes the file of
//! the pending feedback (`diktilo_core::fidbek_okno`). The window:
//! - [`Watch`] (a pure state machine, called from the shell every ~300 ms) decides when to switch the main
//!   window to the form (`fidbek.html`) and when to leave it (go back to `index.html` or — when the
//!   process was started only for that — quit the app, so Steam returns to the previous game);
//! - the commands [`pending`], [`send`], [`reply`], [`close`] serve the form. The UI passes
//!   only the text, the screenshot toggle and the „uruchom sesję” ("start session") field; the paths (screenshot, library root) are computed by Rust.
//!
//! Popup (TASK-90): after [`send`] the window closes immediately, and the daemon waits for the server's reply (the
//! [`fidbek_okno::mark_sent`] marker) and shows it as a brief notification. Leaving the form always works:
//! B/Escape in the UI, holding B read from the gamepad in Rust (the shell) and [`Watch`], which leaves when the pending
//! note disappears (sent, expired by TTL, deleted).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use diktilo_core::error::{CommandError, FieldError};
use diktilo_core::fidbek::{self, Reply, MIN_TEXT_CHARS};
use diktilo_core::fidbek_okno::{self, Pending};
use serde::Deserialize;
use serde_json::{json, Value};

/// Largest screenshot shown in the preview (larger: the form works without a thumbnail).
const MAX_PREVIEW_BYTES: u64 = 4 * 1024 * 1024;

/// Arguments of `fidbek_send`.
#[derive(Debug, Deserialize)]
pub struct SendArgs {
    pub text: String,
    /// The „załącz zrzut ekranu” ("attach a screenshot") toggle.
    pub with_shot: bool,
    /// The „od razu uruchom sesję w projekcie” ("start a session in the project right away") field (TASK-90): the request gets `sesja: true` — after creating
    /// the ticket the server starts a Claude Code session in the app's repo. Missing = `false` (the field does not go into the request).
    #[serde(default)]
    pub sesja: bool,
}

/// Arguments of `fidbek_approve`.
#[derive(Debug, Deserialize)]
pub struct ApproveArgs {
    /// Id of the note (`fidbek_send` → `{id}`) to which the server replied with proposals.
    pub id: String,
    /// Numbers of the chosen proposals (from 0).
    pub chosen: Vec<usize>,
    /// Like [`SendArgs::sesja`]: `sesja: true` in the `fidbek_zatwierdz` request.
    #[serde(default)]
    pub sesja: bool,
}

/// Shared flag „the form asked to close” (set by `fidbek_close`, taken by the shell).
#[derive(Debug, Default)]
pub struct Gate {
    close: AtomicBool,
}

impl Gate {
    pub fn request_close(&self) {
        self.close.store(true, Ordering::SeqCst);
    }

    /// Returns `true` once after each close request.
    pub fn take_close(&self) -> bool {
        self.close.swap(false, Ordering::SeqCst)
    }
}

/// What the shell should do with the window after the next state read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    /// Show the form (new feedback): switch the main window to `fidbek.html` and give it focus.
    ShowForm,
    /// The form is done. `exit` = the process was created only for feedback: quit the app;
    /// otherwise return to `index.html`.
    Leave { exit: bool },
}

/// How many consecutive reads without pending feedback with the form open are enough to leave it
/// (~2 s at a read every 300 ms). A grace period, because after sending the file disappears a moment before the close request from the UI.
pub const MISSING_TICKS_TO_LEAVE: u32 = 7;

/// Form-showing state machine. Does no I/O; the input is the id of the pending feedback (if any)
/// and the close-request flag.
#[derive(Debug)]
pub struct Watch {
    shown: Option<String>,
    exit_on_leave: bool,
    missing: u32,
}

impl Watch {
    /// `pending_at_start`: at process start the feedback was already waiting, so the app was
    /// launched for it (a Steam shortcut from the daemon) and should close after the form.
    pub fn new(pending_at_start: bool) -> Self {
        Self {
            shown: None,
            exit_on_leave: pending_at_start,
            missing: 0,
        }
    }

    /// Whether the form is shown now (shell: holding B on the gamepad closes it only then).
    pub fn is_shown(&self) -> bool {
        self.shown.is_some()
    }

    pub fn tick(&mut self, pending_id: Option<&str>, close_requested: bool) -> Action {
        self.missing = if pending_id.is_none() && self.shown.is_some() { self.missing + 1 } else { 0 };
        // the form is open and the note is gone (sent, expired, deleted) — we leave even when the UI is silent
        if (close_requested || self.missing >= MISSING_TICKS_TO_LEAVE) && self.shown.is_some() {
            self.shown = None;
            self.missing = 0;
            let exit = std::mem::take(&mut self.exit_on_leave);
            return Action::Leave { exit };
        }
        match pending_id {
            Some(id) if self.shown.as_deref() != Some(id) => {
                self.shown = Some(id.to_owned());
                Action::ShowForm
            }
            _ => Action::None,
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn failed(msg: impl Into<String>) -> CommandError {
    CommandError::Failed(msg.into())
}

/// Reads the pending feedback in the directory `dir` (shell: the id for [`Watch::tick`]).
pub fn pending_id(dir: &Path) -> Option<String> {
    fidbek_okno::read_pending(dir, now()).map(|p| p.id)
}

fn view(dir: &Path, p: &Pending) -> Value {
    let widok = p.ekran.get("widok").and_then(Value::as_str).unwrap_or("");
    let shot = fidbek_okno::shot_path(dir, &p.id).filter(|s| p.zrzut && s.is_file());
    let preview = shot
        .as_deref()
        .filter(|s| std::fs::metadata(s).map(|m| m.len() <= MAX_PREVIEW_BYTES).unwrap_or(false))
        .and_then(|s| std::fs::read(s).ok())
        .map(|b| format!("data:image/png;base64,{}", base64(&b)));
    json!({
        "active": true,
        "id": p.id,
        "app": p.app,
        "widok": widok,
        "zrzut": shot.is_some(),
        "podglad": preview,
        // "przeglad" ("review") = the window immediately shows this note's proposals (no form); a missing field = the ordinary form
        "tryb": p.tryb,
    })
}

/// `fidbek_pending`: the form data or `{"active": false}`.
pub fn pending(dir: &Path) -> Value {
    match fidbek_okno::read_pending(dir, now()) {
        Some(p) => view(dir, &p),
        None => json!({ "active": false }),
    }
}

/// `fidbek_send`: writes the request (with a screenshot only when `with_shot`, with `sesja: true` when [`SendArgs::sesja`]) to
/// `<root>/.spektilo`, leaves the sent marker for the daemon ([`fidbek_okno::mark_sent`]), then ends the feedback
/// locally (deletes the pending file and the screenshot). Returns `{"id": …}`.
///
/// The popup (TASK-90) sends **ordinary** feedback, without `tryb: "propozycje"`: the server creates the tickets right away, and the user gets
/// only a notification about success or error (review and fixes — the Tikety app).
pub fn send(dir: &Path, root: &Path, a: &SendArgs) -> Result<Value, CommandError> {
    let text = a.text.trim();
    if text.chars().count() < MIN_TEXT_CHARS {
        return Err(CommandError::Invalid(vec![FieldError::new(
            "text",
            format!("uwaga musi mieć co najmniej {MIN_TEXT_CHARS} znaki"),
        )]));
    }
    let pending = fidbek_okno::read_pending(dir, now())
        .ok_or_else(|| failed("brak oczekującego fidbeku (wygasł albo już wysłany)"))?;
    let ctx = fidbek_okno::ctx_for_send(dir, &pending, a.with_shot);
    let sent = fidbek::send_request_extra(root, &ctx, text, false, None, session_field(a.sesja));
    match sent {
        Ok(id) => {
            // without the marker the daemon will not show the result, but the ticket will be created anyway — we do not block sending
            if let Err(e) = fidbek_okno::mark_sent(dir, &id) {
                tracing::warn!("fidbek: znacznik wysłania: {e}");
            }
            fidbek_okno::clear_pending(dir);
            Ok(json!({ "id": id }))
        }
        Err(why) => Err(failed(why)),
    }
}

/// The `sesja` field of the request: the object `{"sesja": true}` or nothing (a server that does not support the field ignores it).
fn session_field(on: bool) -> Value {
    if on {
        json!({ "sesja": true })
    } else {
        Value::Null
    }
}

/// `fidbek_reply`: the server's reply state — `waiting` (the file is not there yet), `pending`,
/// `done` (with `text`) or `failed` (with `text`).
pub fn reply(root: &Path, id: &str) -> Value {
    match fidbek_okno::check_reply(root, id) {
        None => json!({ "state": "waiting" }),
        Some(Reply::Pending) => json!({ "state": "pending" }),
        Some(Reply::Done(text)) => json!({ "state": "done", "text": text }),
        Some(Reply::Failed(text)) => json!({ "state": "failed", "text": text }),
        Some(Reply::Proposals(list)) => json!({
            "state": "proposals",
            "items": list.iter().map(|p| json!({ "title": p.title, "description": p.description, "kind": p.kind })).collect::<Vec<_>>(),
        }),
    }
}

/// `fidbek_approve`: asks the server to create the chosen tickets. Returns `{"id": …}` — under this id
/// (not under the note's id) `fidbek_reply` will give the numbers of the created tickets.
pub fn approve(root: &Path, a: &ApproveArgs) -> Result<Value, CommandError> {
    if a.chosen.is_empty() {
        return Err(CommandError::Invalid(vec![FieldError::new("chosen", "wybierz co najmniej jeden tiket")]));
    }
    let mut body = fidbek::build_approval(&a.id, &a.chosen, now()).map_err(failed)?;
    if a.sesja {
        body["sesja"] = json!(true);
    }
    fidbek::write_request(root, &fidbek::approval_id(&a.id), &body)
        .map(|id| json!({ "id": id }))
        .map_err(failed)
}

/// `fidbek_dismiss`: rejects a note from the review queue (a marker in the state directory; the server does not create tickets).
pub fn dismiss(dir: &Path, id: &str) -> Result<(), CommandError> {
    if !fidbek_okno::valid_id(id) {
        return Err(CommandError::Invalid(vec![FieldError::new("id", "złe id uwagi")]));
    }
    fidbek_okno::review_dismiss(dir, id).map_err(|e| failed(format!("odrzucenie uwagi: {e}")))
}

/// `fidbek_close`: cancels or ends the form — deletes the pending feedback (if left) and
/// asks the shell to leave the form.
pub fn close(dir: &Path, gate: &Gate) {
    fidbek_okno::clear_pending(dir);
    gate.request_close();
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding (the screenshot thumbnail as a `data:` URL; no new dependency).
pub fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { B64[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[n as usize & 63] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use diktilo_core::fidbek::Ctx;
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("diktilo-glue-fidbek-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn fresh_ctx(dir: &Path, id: &str, with_shot: bool) -> Ctx {
        let shot = with_shot.then(|| {
            let p = fidbek_okno::shot_path(dir, id).unwrap();
            std::fs::write(&p, b"\x89PNGfake").unwrap();
            p
        });
        Ctx {
            id: id.into(),
            app: "steamdeck".into(),
            t: now(),
            ekran: json!({"widok": "Konsole", "okno": "konsole"}),
            shot,
        }
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn watch_shows_form_once_per_pending_id() {
        let mut w = Watch::new(false);
        assert_eq!(w.tick(None, false), Action::None);
        assert_eq!(w.tick(Some("1-deck-aa"), false), Action::ShowForm);
        assert_eq!(w.tick(Some("1-deck-aa"), false), Action::None);
        // new feedback while the form is still open → reload
        assert_eq!(w.tick(Some("2-deck-bb"), false), Action::ShowForm);
    }

    #[test]
    fn watch_leaves_when_pending_disappears_even_without_ui_close() {
        // the UI froze (e.g. the Gamepad API does not work under gamescope), and the note expired or was sent
        let mut w = Watch::new(true);
        assert_eq!(w.tick(Some("1-deck-aa"), false), Action::ShowForm);
        assert!(w.is_shown());
        for _ in 1..MISSING_TICKS_TO_LEAVE {
            assert_eq!(w.tick(None, false), Action::None, "krótka zwłoka: UI zwykle samo prosi o zamknięcie");
        }
        assert_eq!(w.tick(None, false), Action::Leave { exit: true });
        assert!(!w.is_shown());
        // without the form a missing note does nothing
        for _ in 0..MISSING_TICKS_TO_LEAVE * 2 {
            assert_eq!(w.tick(None, false), Action::None);
        }
        // the counter resets when the note returns (a momentarily unreadable file does not close the form)
        let mut w = Watch::new(false);
        w.tick(Some("2-deck-bb"), false);
        for _ in 1..MISSING_TICKS_TO_LEAVE {
            w.tick(None, false);
        }
        assert_eq!(w.tick(Some("2-deck-bb"), false), Action::None);
        assert_eq!(w.tick(None, false), Action::None);
    }

    #[test]
    fn watch_leave_returns_to_main_unless_started_for_fidbek() {
        let mut w = Watch::new(false);
        w.tick(Some("1-deck-aa"), false);
        assert_eq!(w.tick(None, true), Action::Leave { exit: false });
        // a close request without an open form does nothing
        assert_eq!(w.tick(None, true), Action::None);

        let mut w = Watch::new(true);
        assert_eq!(w.tick(Some("1-deck-aa"), false), Action::ShowForm);
        assert_eq!(w.tick(None, true), Action::Leave { exit: true });
        // quitting the app only once: the next feedback in the same process returns to index.html
        w.tick(Some("2-deck-bb"), false);
        assert_eq!(w.tick(None, true), Action::Leave { exit: false });
    }

    #[test]
    fn gate_takes_close_once() {
        let g = Gate::default();
        assert!(!g.take_close());
        g.request_close();
        assert!(g.take_close());
        assert!(!g.take_close());
    }

    #[test]
    fn pending_reports_inactive_then_form_with_preview() {
        let d = tmp("pending");
        assert_eq!(pending(&d)["active"], false);
        fidbek_okno::write_pending(&d, &fresh_ctx(&d, "5-deck-aa", true)).unwrap();
        let v = pending(&d);
        assert_eq!(v["active"], true);
        assert_eq!(v["id"], "5-deck-aa");
        assert_eq!(v["widok"], "Konsole");
        assert_eq!(v["zrzut"], true);
        assert!(v["podglad"].as_str().unwrap().starts_with("data:image/png;base64,"));
    }

    #[test]
    fn send_writes_request_with_or_without_shot_and_ends_fidbek() {
        for with_shot in [true, false] {
            let d = tmp(&format!("send-{with_shot}"));
            let root = tmp(&format!("root-{with_shot}"));
            std::fs::create_dir_all(root.join(".spektilo")).unwrap();
            let id = "6-deck-cc";
            fidbek_okno::write_pending(&d, &fresh_ctx(&d, id, true)).unwrap();
            let out = send(&d, &root, &SendArgs { text: "  Przycisk jest za mały  ".into(), with_shot, sesja: false }).unwrap();
            assert_eq!(out["id"], id);
            let body: Value = serde_json::from_slice(
                &std::fs::read(root.join(".spektilo/petoj").join(format!("{id}.json"))).unwrap(),
            )
            .unwrap();
            assert_eq!(body["typ"], "fidbek");
            assert_eq!(body["tekst"], "Przycisk jest za mały");
            assert!(body.get("tryb").is_none(), "popup wysyła zwykły fidbek: serwer od razu zakłada tikety");
            assert!(body.get("sesja").is_none(), "bez zaznaczenia pola sesji prośba go nie niesie");
            assert_eq!(body["app"], "steamdeck");
            let shot = root.join(".spektilo/fidbek").join(format!("{id}-zrzut.png"));
            assert_eq!(shot.exists(), with_shot);
            assert_eq!(body.get("zrzut").is_some(), with_shot);
            // the marker for the daemon (it will show the result), feedback ended locally; a second send will not go through
            assert!(fidbek_okno::sent_marker_path(&d, id).unwrap().is_file());
            assert!(fidbek_okno::read_pending(&d, now()).is_none());
            assert!(send(&d, &root, &SendArgs { text: "jeszcze raz".into(), with_shot, sesja: false }).is_err());
        }
    }

    #[test]
    fn send_with_session_flag_adds_sesja_true() {
        let d = tmp("sesja");
        let root = tmp("sesja-root");
        std::fs::create_dir_all(root.join(".spektilo")).unwrap();
        let id = "12-deck-se";
        fidbek_okno::write_pending(&d, &fresh_ctx(&d, id, false)).unwrap();
        send(&d, &root, &SendArgs { text: "Uruchom sesję do tego".into(), with_shot: false, sesja: true }).unwrap();
        let body: Value =
            serde_json::from_slice(&std::fs::read(root.join(".spektilo/petoj").join(format!("{id}.json"))).unwrap()).unwrap();
        assert_eq!(body["sesja"], true);
        assert_eq!(body["typ"], "fidbek");
        assert!(body.get("zrzut").is_none());
        // arguments from the UI: a missing field = false (the old UI still works)
        let a: SendArgs = serde_json::from_value(json!({"text": "abc", "with_shot": true})).unwrap();
        assert!(!a.sesja);
        let a: ApproveArgs = serde_json::from_value(json!({"id": "1-deck-aa", "chosen": [0], "sesja": true})).unwrap();
        assert!(a.sesja);
    }

    #[test]
    fn cancel_leaves_no_sent_marker() {
        let d = tmp("cancel-marker");
        let g = Gate::default();
        fidbek_okno::write_pending(&d, &fresh_ctx(&d, "13-deck-cm", false)).unwrap();
        close(&d, &g);
        assert!(!fidbek_okno::sent_marker_path(&d, "13-deck-cm").unwrap().exists());
    }

    #[test]
    fn send_rejects_short_text_and_keeps_pending() {
        let d = tmp("short");
        let root = tmp("short-root");
        std::fs::create_dir_all(root.join(".spektilo")).unwrap();
        fidbek_okno::write_pending(&d, &fresh_ctx(&d, "7-deck-dd", false)).unwrap();
        let err = send(&d, &root, &SendArgs { text: " a ".into(), with_shot: false, sesja: false }).unwrap_err();
        assert!(matches!(err, CommandError::Invalid(_)));
        assert!(fidbek_okno::read_pending(&d, now()).is_some());
    }

    #[test]
    fn send_without_library_folder_fails_and_keeps_pending() {
        let d = tmp("nolib");
        let root = tmp("nolib-root"); // without .spektilo
        fidbek_okno::write_pending(&d, &fresh_ctx(&d, "8-deck-ee", true)).unwrap();
        let err = send(&d, &root, &SendArgs { text: "uwaga do wysłania".into(), with_shot: true, sesja: false }).unwrap_err();
        assert!(matches!(err, CommandError::Failed(_)));
        assert!(!fidbek_okno::sent_marker_path(&d, "8-deck-ee").unwrap().exists(), "błąd = bez znacznika");
        assert!(fidbek_okno::read_pending(&d, now()).is_some(), "user może spróbować ponownie");
    }

    #[test]
    fn reply_maps_server_states() {
        let root = tmp("reply");
        let id = "9-deck-ff";
        assert_eq!(reply(&root, id)["state"], "waiting");
        let path = fidbek::reply_path(&root, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"stan":"przyjeta"}"#).unwrap();
        assert_eq!(reply(&root, id)["state"], "pending");
        std::fs::write(&path, r#"{"stan":"gotowe","opis":"TASK-1 — x"}"#).unwrap();
        assert_eq!(reply(&root, id), json!({"state": "done", "text": "TASK-1 — x"}));
        std::fs::write(&path, r#"{"stan":"blad","opis":"zły"}"#).unwrap();
        assert_eq!(reply(&root, id), json!({"state": "failed", "text": "zły"}));
    }

    #[test]
    fn reply_lists_proposals_and_approval_gets_its_own_id() {
        let root = tmp("approve");
        std::fs::create_dir_all(root.join(".spektilo")).unwrap();
        let id = "11-deck-ab";
        let path = fidbek::reply_path(&root, id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"stan":"gotowe","opis":"Propozycje tiketów do zatwierdzenia: 2","wynik":{"propozycje":[
                {"tytul":"Przycisk za mały","opis":"Trudno trafić.","rodzaj":"blad"},
                {"tytul":"Filtr po kanale","opis":"Dodać.","rodzaj":"pomysl"}]}}"#,
        )
        .unwrap();
        let r = reply(&root, id);
        assert_eq!(r["state"], "proposals");
        assert_eq!(r["items"].as_array().unwrap().len(), 2);
        assert_eq!(r["items"][1], json!({"title": "Filtr po kanale", "description": "Dodać.", "kind": "pomysl"}));

        let out = approve(&root, &ApproveArgs { id: id.into(), chosen: vec![1, 0], sesja: false }).unwrap();
        assert_eq!(out["id"], "11-deck-ab-zatw");
        let body: Value =
            serde_json::from_slice(&std::fs::read(root.join(".spektilo/petoj/11-deck-ab-zatw.json")).unwrap()).unwrap();
        assert_eq!(body["typ"], "fidbek_zatwierdz");
        assert_eq!(body["wybrane"], json!([0, 1]));
        assert!(body.get("sesja").is_none());
        approve(&root, &ApproveArgs { id: id.into(), chosen: vec![0], sesja: true }).unwrap();
        let body: Value =
            serde_json::from_slice(&std::fs::read(root.join(".spektilo/petoj/11-deck-ab-zatw.json")).unwrap()).unwrap();
        assert_eq!(body["sesja"], true);
        // an empty choice and a foreign id write nothing
        assert!(matches!(approve(&root, &ApproveArgs { id: id.into(), chosen: vec![], sesja: false }), Err(CommandError::Invalid(_))));
        assert!(approve(&root, &ApproveArgs { id: "../x".into(), chosen: vec![0], sesja: false }).is_err());
    }

    #[test]
    fn close_clears_pending_and_signals_shell() {
        let d = tmp("close");
        let g = Gate::default();
        fidbek_okno::write_pending(&d, &fresh_ctx(&d, "10-deck-aa", true)).unwrap();
        close(&d, &g);
        assert!(fidbek_okno::read_pending(&d, now()).is_none());
        assert!(!fidbek_okno::shot_path(&d, "10-deck-aa").unwrap().exists());
        assert!(g.take_close());
    }
}
