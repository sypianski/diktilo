//! Fidbek z oknem po stronie okna Tauri (komendy `fidbek_*` i maszyna pokazywania formularza).
//!
//! Demon (`diktilo-core::fidbek`, `fidbek_okno = true`) robi zrzut ekranu i zapisuje plik
//! oczekującego fidbeku (`diktilo_core::fidbek_okno`). Okno:
//! - [`Watch`] (czysta maszyna, wołana z powłoki co ~300 ms) decyduje, kiedy przełączyć okno
//!   główne na formularz (`fidbek.html`) i kiedy z niego wyjść (wrócić do `index.html` albo — gdy
//!   proces wystartował tylko po to — zakończyć aplikację, żeby Steam wrócił do poprzedniej gry);
//! - komendy [`pending`], [`send`], [`reply`], [`close`] obsługują formularz. UI przekazuje
//!   wyłącznie tekst, przełącznik zrzutu i pole „uruchom sesję”; ścieżki (zrzut, korzeń biblioteki) liczy Rust.
//!
//! Popup (TASK-90): po [`send`] okno zamyka się od razu, a na odpowiedź serwera czeka demon (znacznik
//! [`fidbek_okno::mark_sent`]) i pokazuje ją jako krótkie powiadomienie. Wyjście z formularza działa zawsze:
//! B/Escape w UI, przytrzymanie B czytane z pada w Rust (powłoka) i [`Watch`], który wychodzi, gdy oczekująca
//! uwaga zniknie (wysłana, wygasła po TTL, skasowana).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use diktilo_core::error::{CommandError, FieldError};
use diktilo_core::fidbek::{self, Reply, MIN_TEXT_CHARS};
use diktilo_core::fidbek_okno::{self, Pending};
use serde::Deserialize;
use serde_json::{json, Value};

/// Największy zrzut pokazywany w podglądzie (większy: formularz działa bez miniatury).
const MAX_PREVIEW_BYTES: u64 = 4 * 1024 * 1024;

/// Argumenty `fidbek_send`.
#[derive(Debug, Deserialize)]
pub struct SendArgs {
    pub text: String,
    /// Przełącznik „załącz zrzut ekranu”.
    pub with_shot: bool,
    /// Pole „od razu uruchom sesję w projekcie” (TASK-90): prośba dostaje `sesja: true` — serwer po założeniu
    /// tiketu uruchamia sesję Claude Code w repo aplikacji. Brak = `false` (pole nie trafia do prośby).
    #[serde(default)]
    pub sesja: bool,
}

/// Argumenty `fidbek_approve`.
#[derive(Debug, Deserialize)]
pub struct ApproveArgs {
    /// Id uwagi (`fidbek_send` → `{id}`), na którą serwer odpowiedział propozycjami.
    pub id: String,
    /// Numery wybranych propozycji (od 0).
    pub chosen: Vec<usize>,
    /// Jak [`SendArgs::sesja`]: `sesja: true` w prośbie `fidbek_zatwierdz`.
    #[serde(default)]
    pub sesja: bool,
}

/// Wspólna flaga „formularz poprosił o zamknięcie” (ustawia `fidbek_close`, odbiera powłoka).
#[derive(Debug, Default)]
pub struct Gate {
    close: AtomicBool,
}

impl Gate {
    pub fn request_close(&self) {
        self.close.store(true, Ordering::SeqCst);
    }

    /// Zwraca `true` raz po każdej prośbie o zamknięcie.
    pub fn take_close(&self) -> bool {
        self.close.swap(false, Ordering::SeqCst)
    }
}

/// Co powłoka ma zrobić z oknem po kolejnym odczycie stanu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    None,
    /// Pokaż formularz (nowy fidbek): przełącz okno główne na `fidbek.html` i daj mu fokus.
    ShowForm,
    /// Formularz skończył. `exit` = proces powstał tylko dla fidbeku: zakończ aplikację;
    /// inaczej wróć do `index.html`.
    Leave { exit: bool },
}

/// Ile kolejnych odczytów bez oczekującego fidbeku przy otwartym formularzu wystarczy, żeby z niego wyjść
/// (~2 s przy odczycie co 300 ms). Zwłoka, bo po wysyłce plik znika chwilę przed prośbą o zamknięcie z UI.
pub const MISSING_TICKS_TO_LEAVE: u32 = 7;

/// Maszyna pokazywania formularza. Nie robi I/O; wejście to id oczekującego fidbeku (jeśli jest)
/// i flaga prośby o zamknięcie.
#[derive(Debug)]
pub struct Watch {
    shown: Option<String>,
    exit_on_leave: bool,
    missing: u32,
}

impl Watch {
    /// `pending_at_start`: w chwili startu procesu fidbek już czekał, więc aplikacja została
    /// uruchomiona dla niego (skrót Steam z demona) i po formularzu ma się zamknąć.
    pub fn new(pending_at_start: bool) -> Self {
        Self {
            shown: None,
            exit_on_leave: pending_at_start,
            missing: 0,
        }
    }

    /// Czy formularz jest teraz pokazany (powłoka: przytrzymanie B z pada zamyka go tylko wtedy).
    pub fn is_shown(&self) -> bool {
        self.shown.is_some()
    }

    pub fn tick(&mut self, pending_id: Option<&str>, close_requested: bool) -> Action {
        self.missing = if pending_id.is_none() && self.shown.is_some() { self.missing + 1 } else { 0 };
        // formularz otwarty, a uwagi już nie ma (wysłana, wygasła, skasowana) — wychodzimy, nawet gdy UI milczy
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

/// Odczyt oczekującego fidbeku w katalogu `dir` (powłoka: id do [`Watch::tick`]).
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
        // "przeglad" = okno pokazuje od razu propozycje tej uwagi (bez formularza); brak pola = zwykły formularz
        "tryb": p.tryb,
    })
}

/// `fidbek_pending`: dane formularza albo `{"active": false}`.
pub fn pending(dir: &Path) -> Value {
    match fidbek_okno::read_pending(dir, now()) {
        Some(p) => view(dir, &p),
        None => json!({ "active": false }),
    }
}

/// `fidbek_send`: zapisuje prośbę (z zrzutem tylko przy `with_shot`, z `sesja: true` przy [`SendArgs::sesja`]) w
/// `<root>/.spektilo`, zostawia znacznik wysłania dla demona ([`fidbek_okno::mark_sent`]), potem kończy fidbek
/// lokalnie (kasuje plik oczekujący i zrzut). Zwraca `{"id": …}`.
///
/// Popup (TASK-90) wysyła **zwykły** fidbek, bez `tryb: "propozycje"`: serwer od razu zakłada tikety, a user dostaje
/// tylko powiadomienie o sukcesie albo błędzie (przegląd i poprawki — aplikacja Tikety).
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
            // bez znacznika demon nie pokaże wyniku, ale tiket i tak powstanie — nie blokujemy wysyłki
            if let Err(e) = fidbek_okno::mark_sent(dir, &id) {
                tracing::warn!("fidbek: znacznik wysłania: {e}");
            }
            fidbek_okno::clear_pending(dir);
            Ok(json!({ "id": id }))
        }
        Err(why) => Err(failed(why)),
    }
}

/// Pole `sesja` prośby: obiekt `{"sesja": true}` albo nic (serwer bez obsługi pola je pomija).
fn session_field(on: bool) -> Value {
    if on {
        json!({ "sesja": true })
    } else {
        Value::Null
    }
}

/// `fidbek_reply`: stan odpowiedzi serwera — `waiting` (pliku jeszcze nie ma), `pending`,
/// `done` (z `text`) albo `failed` (z `text`).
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

/// `fidbek_approve`: prosi serwer o założenie wybranych tiketów. Zwraca `{"id": …}` — pod tym id
/// (nie pod id uwagi) `fidbek_reply` poda numery założonych tiketów.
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

/// `fidbek_dismiss`: odrzuca uwagę z kolejki przeglądu (znacznik w katalogu stanu; serwer nie zakłada tiketów).
pub fn dismiss(dir: &Path, id: &str) -> Result<(), CommandError> {
    if !fidbek_okno::valid_id(id) {
        return Err(CommandError::Invalid(vec![FieldError::new("id", "złe id uwagi")]));
    }
    fidbek_okno::review_dismiss(dir, id).map_err(|e| failed(format!("odrzucenie uwagi: {e}")))
}

/// `fidbek_close`: anuluje albo kończy formularz — kasuje oczekujący fidbek (jeśli został) i
/// prosi powłokę o wyjście z formularza.
pub fn close(dir: &Path, gate: &Gate) {
    fidbek_okno::clear_pending(dir);
    gate.request_close();
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standardowy base64 z dopełnieniem (miniatura zrzutu jako `data:` URL; bez nowej zależności).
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
        // nowy fidbek, gdy formularz jeszcze otwarty → przeładowanie
        assert_eq!(w.tick(Some("2-deck-bb"), false), Action::ShowForm);
    }

    #[test]
    fn watch_leaves_when_pending_disappears_even_without_ui_close() {
        // UI zamarło (np. Gamepad API nie działa pod gamescope), a uwaga wygasła albo została wysłana
        let mut w = Watch::new(true);
        assert_eq!(w.tick(Some("1-deck-aa"), false), Action::ShowForm);
        assert!(w.is_shown());
        for _ in 1..MISSING_TICKS_TO_LEAVE {
            assert_eq!(w.tick(None, false), Action::None, "krótka zwłoka: UI zwykle samo prosi o zamknięcie");
        }
        assert_eq!(w.tick(None, false), Action::Leave { exit: true });
        assert!(!w.is_shown());
        // bez formularza brak uwagi nic nie robi
        for _ in 0..MISSING_TICKS_TO_LEAVE * 2 {
            assert_eq!(w.tick(None, false), Action::None);
        }
        // licznik zeruje się, gdy uwaga wraca (chwilowo nieczytelny plik nie zamyka formularza)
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
        // prośba o zamknięcie bez otwartego formularza nic nie robi
        assert_eq!(w.tick(None, true), Action::None);

        let mut w = Watch::new(true);
        assert_eq!(w.tick(Some("1-deck-aa"), false), Action::ShowForm);
        assert_eq!(w.tick(None, true), Action::Leave { exit: true });
        // wyjście z aplikacji tylko raz: następny fidbek w tym samym procesie wraca do index.html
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
            // znacznik dla demona (on pokaże wynik), fidbek zakończony lokalnie; drugie wysłanie nie przejdzie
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
        // argumenty z UI: brak pola = false (stare UI nadal działa)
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
        let root = tmp("nolib-root"); // bez .spektilo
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
        // pusty wybór i obcy id nie zapisują nic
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
