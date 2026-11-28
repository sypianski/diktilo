//! Aplikacja „Tikety” (TASK-86, decyzja PC-013): pełnoekranowy przegląd i poprawianie tiketów z fidbeku.
//!
//! To osobny proces tej samej binarki (`diktilo-okno --tikety`, skrót Steam „Tikety”): bez demona, bez obserwatora
//! `fidbek_okno`, strona `tikety.html`. Ten moduł nie zna Tauri — powłoka (`src-tauri/src/main.rs`) tylko:
//! - woła komendy `tikety_*` przez [`crate::GuiCore::dispatch`],
//! - co [`GUARD_EVERY`] pyta [`Shell::should_exit`] (prośba UI o wyjście albo [`Guard`]: brak pulsu UI / bezczynność),
//! - uruchamia [`spawn_b_hold_watch`] — przytrzymanie B czytane z pada (hidraw/evdev) kończy proces nawet wtedy,
//!   gdy WebView stoi (lekcja z okna fidbeku, które zasłoniło ekran i nie dało się z niego wyjść).
//!
//! Dane: lista lokalna z `<root>/.spektilo/respondoj/` (od razu, także offline) i odświeżenie z serwera prośbą
//! `fidbek_lista` (bieżące tytuły, opisy i statusy tiketów). Zmiany: `fidbek_zatwierdz` z `zmiany` (propozycje przed
//! założeniem) i `fidbek_popraw` (tiket już założony). Protokół: `~/utensili/yt/docs/prosby.md`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use diktilo_core::error::{CommandError, FieldError};
use diktilo_core::fidbek::{self, MAX_PROPOSALS};
use diktilo_core::fidbek_http;
use diktilo_core::fidbek_okno;
use diktilo_core::hotkey::pad::{self, PadPress};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::fidbek_window::{base64, Gate};

/// Ile uwag pokazuje lista lokalna i o ile prosi serwer.
pub const LIST_LIMIT: usize = 30;
/// Najdłuższy tytuł i opis poprawki (jak serwer: `TYTUL_MAX`, `OPIS_MAX`).
pub const TITLE_MAX: usize = 100;
pub const DESCRIPTION_MAX: usize = 1500;
/// Plik odpowiedzi większy niż to jest pomijany (odpowiedzi fidbeku mają kilka KB, lista ~20 KB).
const MAX_REPLY_BYTES: u64 = 512 * 1024;
/// Najwięcej plików `respondoj/` czytanych przy budowie listy lokalnej (najnowsze po nazwie).
const MAX_REPLY_FILES: usize = 600;
/// Największy zrzut pokazywany w podglądzie.
const MAX_SHOT_BYTES: u64 = 4 * 1024 * 1024;

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn invalid(field: &str, msg: impl Into<String>) -> CommandError {
    CommandError::Invalid(vec![FieldError::new(field, msg.into())])
}

fn respondoj(root: &Path) -> PathBuf {
    root.join(".spektilo").join("respondoj")
}

fn read_json(path: &Path) -> Option<Value> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_REPLY_BYTES {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Sekundy epoki z id prośby (`<sekundy>-<urządzenie>-<hex>`); 0 = nie da się odczytać.
fn id_secs(id: &str) -> u64 {
    id.split('-').next().and_then(|s| s.parse().ok()).unwrap_or(0)
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

// ── lista lokalna ──────────────────────────────────────────────────────────────────

/// Wpis tiketu w kształcie odpowiedzi serwera (`tiket`, `tytul`, `opis`, `rodzaj`, `plik`).
fn ticket_entry(t: &Value) -> Option<Value> {
    let tiket = str_of(t, "tiket");
    if tiket.is_empty() {
        return None;
    }
    let mut out = serde_json::Map::new();
    for k in ["tiket", "tytul", "opis", "rodzaj", "plik"] {
        if let Some(s) = t.get(k).and_then(Value::as_str) {
            out.insert(k.into(), json!(s));
        }
    }
    Some(Value::Object(out))
}

/// `tikety_lista`: ostatnie uwagi z plików odpowiedzi serwera w folderze Syncthinga — od razu, bez sieci.
/// Kształt jak `wynik.fidbeki` prośby `fidbek_lista` (bez transkrypcji i bieżącego statusu tiketów; `lokalne: true`).
/// Zatwierdzenia (`<id>-zatw`) dokładają tikety do swojej uwagi, a poprawki (`fidbek_popraw`) nadpisują tytuł i opis.
pub fn list_local(root: &Path) -> Value {
    let mut names: Vec<String> = std::fs::read_dir(respondoj(root))
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".json"))
                .collect()
        })
        .unwrap_or_default();
    // odpowiedzi na prośby wysłane przez HTTPS (TASK-86.6) leżą w lustrze poza Syncthingiem — dochodzą do listy tak samo
    names.extend(
        fidbek_http::mirror_files().iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned())),
    );
    // nazwy zaczynają się od sekund epoki: najnowsze na końcu po sortowaniu (ta sama liczba cyfr do 2286 r.)
    names.sort();
    names.dedup();
    let skip = names.len().saturating_sub(MAX_REPLY_FILES);
    let mut items: BTreeMap<String, Value> = BTreeMap::new();
    let mut approvals: HashMap<String, Vec<Value>> = HashMap::new();
    let mut fixes: Vec<(u64, String, String, Value)> = Vec::new();
    for name in &names[skip..] {
        let id = name.trim_end_matches(".json");
        if !fidbek_okno::valid_id(id) {
            continue;
        }
        let Some(v) = read_json(&fidbek::reply_path(root, id)) else { continue };
        let stan = str_of(&v, "stan");
        let wynik = v.get("wynik").cloned().unwrap_or(Value::Null);
        match str_of(&v, "typ") {
            "fidbek" => {
                let mut item = json!({
                    "id": id,
                    "app": str_of(&wynik, "app"),
                    "t": id_secs(id),
                    "t_prosby": v.get("t_prosby").cloned().unwrap_or(Value::Null),
                    "stan": stan,
                    "opis": str_of(&v, "opis"),
                    "kod": v.get("kod").cloned().unwrap_or(Value::Null),
                    "tikety": ticket_entry(&wynik).into_iter().collect::<Vec<_>>(),
                    "lokalne": true,
                });
                if let Some(p) = wynik.get("propozycje").and_then(Value::as_array) {
                    item["propozycje"] = json!(p.iter().take(MAX_PROPOSALS).cloned().collect::<Vec<_>>());
                }
                items.insert(id.to_owned(), item);
            }
            "fidbek_zatwierdz" if stan == "gotowe" => {
                if let Some(base) = id.strip_suffix("-zatw") {
                    let list = wynik.get("tikety").and_then(Value::as_array).cloned().unwrap_or_default();
                    approvals.insert(base.to_owned(), list.iter().filter_map(ticket_entry).collect());
                }
            }
            "fidbek_popraw" if stan == "gotowe" => {
                let t = v.get("t").and_then(Value::as_u64).unwrap_or_else(|| id_secs(id));
                fixes.push((t, str_of(&wynik, "app").to_owned(), str_of(&wynik, "tiket").to_owned(), wynik.clone()));
            }
            _ => {}
        }
    }
    fixes.sort_by_key(|f| f.0);
    let mut out: Vec<Value> = items
        .into_iter()
        .map(|(id, mut item)| {
            if let Some(list) = approvals.remove(&id) {
                item["tikety"] = json!(list);
                item["zatwierdzone"] = json!(true);
            }
            let app = str_of(&item, "app").to_owned();
            if let Some(tikety) = item.get_mut("tikety").and_then(Value::as_array_mut) {
                for t in tikety.iter_mut() {
                    for (_, fapp, ftiket, w) in &fixes {
                        if (fapp.is_empty() || *fapp == app) && str_of(t, "tiket") == ftiket {
                            for k in ["tytul", "opis"] {
                                if let Some(s) = w.get(k).and_then(Value::as_str) {
                                    t[k] = json!(s);
                                }
                            }
                        }
                    }
                }
            }
            item
        })
        .collect();
    out.sort_by(|a, b| {
        let key = |v: &Value| (v["t"].as_u64().unwrap_or(0), str_of(v, "id").to_owned());
        key(b).cmp(&key(a))
    });
    out.truncate(LIST_LIMIT);
    json!({ "fidbeki": out, "lokalne": true })
}

// ── prośby do serwera ──────────────────────────────────────────────────────────────

fn write(root: &Path, id: &str, body: &Value) -> Result<Value, CommandError> {
    fidbek::write_request(root, id, body).map(|id| json!({ "id": id })).map_err(CommandError::Failed)
}

/// `tikety_odswiez`: prośba `fidbek_lista` (serwer odpowiada od razu po podjęciu). Zwraca `{"id"}`.
pub fn request_list(root: &Path) -> Result<Value, CommandError> {
    let id = fidbek::new_id(SystemTime::now());
    write(root, &id, &json!({ "typ": "fidbek_lista", "od": fidbek::DEVICE, "t": now_secs(), "limit": LIST_LIMIT }))
}

/// `tikety_odpowiedz`: stan odpowiedzi na dowolną prośbę aplikacji — `waiting` (pliku jeszcze nie ma albo jest
/// niepełny), `pending`, `done` (z `opis`, `wynik`) albo `failed` (z `opis`, `kod`).
pub fn reply(root: &Path, id: &str) -> Result<Value, CommandError> {
    if !fidbek_okno::valid_id(id) {
        return Err(invalid("id", "złe id prośby"));
    }
    let Some(v) = read_json(&fidbek::reply_path(root, id)) else {
        return Ok(json!({ "state": "waiting" }));
    };
    Ok(match str_of(&v, "stan") {
        "przyjeta" | "w_toku" => json!({ "state": "pending" }),
        "gotowe" => json!({ "state": "done", "opis": str_of(&v, "opis"), "wynik": v.get("wynik").cloned().unwrap_or(Value::Null) }),
        "blad" => json!({ "state": "failed", "opis": str_of(&v, "opis"), "kod": v.get("kod").cloned().unwrap_or(Value::Null) }),
        _ => json!({ "state": "waiting" }),
    })
}

/// Tytuł od usera: jedna linia, bez wiodących `-#*` i kropki na końcu (jak tytuły od modelu).
fn clean_title(s: &str) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    one.trim_start_matches(['-', '#', '*', ' ']).trim_end_matches('.').trim().to_owned()
}

fn clean_description(s: &str) -> String {
    let s = s.replace('\r', "");
    let mut out = String::new();
    let mut blank = 0;
    for line in s.lines() {
        if line.trim().is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out.trim().to_owned()
}

fn checked(field: &str, v: Option<&str>, max: usize, title: bool) -> Result<Option<String>, CommandError> {
    let Some(raw) = v else { return Ok(None) };
    let s = if title { clean_title(raw) } else { clean_description(raw) };
    let n = s.chars().count();
    if n == 0 || n > max {
        return Err(invalid(field, format!("{} musi mieć 1–{max} znaków", if title { "tytuł" } else { "opis" })));
    }
    Ok(Some(s))
}

/// Poprawka propozycji przed założeniem (`tikety_zatwierdz` → `zmiany`).
#[derive(Debug, Deserialize)]
pub struct Edit {
    pub nr: usize,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// Argumenty `tikety_zatwierdz`.
#[derive(Debug, Deserialize)]
pub struct ApproveArgs {
    /// Id uwagi (prośby `fidbek` z propozycjami).
    pub id: String,
    /// Numery wybranych propozycji (od 0).
    pub chosen: Vec<usize>,
    #[serde(default)]
    pub edits: Vec<Edit>,
}

/// `tikety_zatwierdz`: `fidbek_zatwierdz` z poprawionymi tytułami/opisami. Zwraca `{"id"}` (= `<id>-zatw`).
pub fn approve(root: &Path, a: &ApproveArgs) -> Result<Value, CommandError> {
    let mut body = fidbek::build_approval(&a.id, &a.chosen, now_secs()).map_err(|e| invalid("chosen", e))?;
    let mut seen = Vec::new();
    let mut zmiany = Vec::new();
    for e in &a.edits {
        if !a.chosen.contains(&e.nr) || seen.contains(&e.nr) {
            return Err(invalid("edits", "poprawka dotyczy niewybranej propozycji albo powtarza numer"));
        }
        seen.push(e.nr);
        let title = checked("edits", e.title.as_deref(), TITLE_MAX, true)?;
        let description = checked("edits", e.description.as_deref(), DESCRIPTION_MAX, false)?;
        let mut z = json!({ "nr": e.nr });
        if let Some(t) = title {
            z["tytul"] = json!(t);
        }
        if let Some(d) = description {
            z["opis"] = json!(d);
        }
        if z.as_object().is_some_and(|o| o.len() > 1) {
            zmiany.push(z);
        }
    }
    if !zmiany.is_empty() {
        body["zmiany"] = json!(zmiany);
    }
    write(root, &fidbek::approval_id(&a.id), &body)
}

/// Argumenty `tikety_popraw`.
#[derive(Debug, Deserialize)]
pub struct FixArgs {
    pub app: String,
    pub ticket: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// Id uwagi, z której powstał tiket (informacyjnie, dla dziennika serwera).
    #[serde(default)]
    pub source: Option<String>,
}

fn valid_slug(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 40
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

/// `TASK-12`, `TASK-12.3` (prefiks z liter).
fn valid_ticket(s: &str) -> bool {
    let Some((prefix, num)) = s.split_once('-') else { return false };
    !prefix.is_empty()
        && prefix.len() <= 16
        && prefix.bytes().all(|c| c.is_ascii_alphabetic())
        && !num.is_empty()
        && num.split('.').all(|p| !p.is_empty() && p.len() <= 6 && p.bytes().all(|c| c.is_ascii_digit()))
}

/// `tikety_popraw`: prośba `fidbek_popraw` (nowy tytuł i/lub opis założonego tiketu). Zwraca `{"id"}`.
pub fn fix(root: &Path, a: &FixArgs) -> Result<Value, CommandError> {
    if !valid_slug(&a.app) {
        return Err(invalid("app", "zły slug aplikacji"));
    }
    let ticket = a.ticket.trim().to_ascii_uppercase();
    if !valid_ticket(&ticket) {
        return Err(invalid("ticket", "zły numer tiketu (np. TASK-12)"));
    }
    let title = checked("title", a.title.as_deref(), TITLE_MAX, true)?;
    let description = checked("description", a.description.as_deref(), DESCRIPTION_MAX, false)?;
    if title.is_none() && description.is_none() {
        return Err(invalid("title", "nic do poprawienia"));
    }
    let mut body = json!({ "typ": "fidbek_popraw", "od": fidbek::DEVICE, "t": now_secs(), "app": a.app, "tiket": ticket });
    if let Some(t) = title {
        body["tytul"] = json!(t);
    }
    if let Some(d) = description {
        body["opis"] = json!(d);
    }
    if let Some(src) = a.source.as_deref().filter(|s| fidbek_okno::valid_id(s)) {
        body["zrodlo"] = json!(src);
    }
    write(root, &fidbek::new_id(SystemTime::now()), &body)
}

/// Argumenty `tikety_anuluj`.
#[derive(Debug, Deserialize)]
pub struct CancelArgs {
    pub app: String,
    pub ticket: String,
    /// Id uwagi, z której powstał tiket (informacyjnie, dla dziennika serwera).
    #[serde(default)]
    pub source: Option<String>,
}

/// `tikety_anuluj`: prośba `fidbek_anuluj` — serwer archiwizuje założony tiket w backlogu aplikacji (odwracalne).
/// Jedna prośba na tiket. Zwraca `{"id"}`; wynik (`stan` gotowe/blad) czyta się przez `tikety_odpowiedz`.
pub fn cancel(root: &Path, a: &CancelArgs) -> Result<Value, CommandError> {
    if !valid_slug(&a.app) {
        return Err(invalid("app", "zły slug aplikacji"));
    }
    let ticket = a.ticket.trim().to_ascii_uppercase();
    if !valid_ticket(&ticket) {
        return Err(invalid("ticket", "zły numer tiketu (np. TASK-12)"));
    }
    let mut body = json!({ "typ": "fidbek_anuluj", "od": fidbek::DEVICE, "t": now_secs(), "app": a.app, "tiket": ticket });
    if let Some(src) = a.source.as_deref().filter(|s| fidbek_okno::valid_id(s)) {
        body["zrodlo"] = json!(src);
    }
    write(root, &fidbek::new_id(SystemTime::now()), &body)
}

/// `tikety_odrzuc`: uwaga znika z listy tego Decka — trwały znacznik `odrzucone-<id>` w katalogu stanu (ten sam co przegląd
/// w nakładce). Nic nie jest kasowane ani wysyłane do serwera; tikety już założone z uwagi archiwizuje osobno `tikety_anuluj`.
pub fn dismiss(state_dir: &Path, id: &str) -> Result<Value, CommandError> {
    if !fidbek_okno::valid_id(id) {
        return Err(invalid("id", "złe id uwagi"));
    }
    fidbek_okno::review_dismiss(state_dir, id).map_err(|e| CommandError::Failed(format!("odrzucenie uwagi: {e}")))?;
    Ok(json!({ "id": id, "odrzucone": true }))
}

/// Usuwa z listy (`fidbeki`) odrzucone uwagi i dopisuje `odrzucone` (id) — UI filtruje po nich także listę z serwera.
pub fn hide_dismissed(mut list: Value, state_dir: &Path) -> Value {
    let hidden = fidbek_okno::dismissed_ids(state_dir);
    if let Some(items) = list.get_mut("fidbeki").and_then(Value::as_array_mut) {
        items.retain(|it| !hidden.iter().any(|h| h == str_of(it, "id")));
    }
    list["odrzucone"] = json!(hidden);
    list
}

/// `tikety_zrzut`: podgląd zrzutu uwagi `id` — archiwum katalogu stanu (`zrzuty/<id>.png`), zrzut jeszcze w katalogu
/// stanu albo kopia czekająca w folderze Syncthinga. Serwer po założeniu tiketu zabiera kopię z Syncthinga, więc
/// starszych zrzutów może już nie być: `{"available": false}`.
pub fn shot(state_dir: &Path, root: &Path, id: &str) -> Result<Value, CommandError> {
    if !fidbek_okno::valid_id(id) {
        return Err(invalid("id", "złe id uwagi"));
    }
    let candidates = [
        fidbek_okno::archived_shot_path(state_dir, id),
        fidbek_okno::shot_path(state_dir, id),
        Some(root.join(".spektilo").join("fidbek").join(format!("{id}-zrzut.png"))),
    ];
    for p in candidates.into_iter().flatten() {
        let ok = std::fs::metadata(&p).map(|m| m.is_file() && m.len() <= MAX_SHOT_BYTES).unwrap_or(false);
        if let Some(bytes) = ok.then(|| std::fs::read(&p).ok()).flatten() {
            return Ok(json!({ "available": true, "podglad": format!("data:image/png;base64,{}", base64(&bytes)) }));
        }
    }
    Ok(json!({ "available": false }))
}

// ── tryb procesu (powłoka) ─────────────────────────────────────────────────────────

/// Flaga wiersza poleceń trybu Tikety (skrót Steam: `diktilo-okno --tikety`).
pub const FLAG: &str = "--tikety";
/// Strona aplikacji w `ui/`.
pub const PAGE: &str = "tikety.html";
/// Podkatalog blokady jednej instancji (osobny od okna diktilo, więc obie aplikacje mogą działać naraz).
pub const INSTANCE_DIR: &str = "diktilo-tikety";

/// Czy proces ma być aplikacją Tikety: flaga [`FLAG`] albo `DIKTILO_TIKETY=1|true|yes|tak`.
pub fn mode_from(args: impl IntoIterator<Item = String>, env: impl Fn(&str) -> Option<String>) -> bool {
    args.into_iter().any(|a| a == FLAG)
        || env("DIKTILO_TIKETY").is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "tak"))
}

/// Skrypt startowy WebView w trybie Tikety (przed skryptami strony, poza CSP): tryb układu, znacznik aplikacji
/// i przejście z `index.html` (okno `main` z `tauri.conf.json`) na [`PAGE`] — zanim załaduje się UI okna diktilo.
pub fn init_script(ui: &str) -> String {
    format!(
        "window.__DIKTILO_UI__ = {ui:?}; window.__DIKTILO_APP__ = \"tikety\"; \
         if (!/\\/{page}$/.test(window.location.pathname)) window.location.replace({page:?});",
        page = PAGE
    )
}

// ── wyjście: prośba UI, strażnik, przytrzymanie B ────────────────────────────────

/// Jak często powłoka sprawdza [`Shell::should_exit`].
pub const GUARD_EVERY: Duration = Duration::from_millis(200);
/// Bez żadnej akcji usera tak długo → koniec aplikacji (zapomniana na ekranie).
pub const IDLE_LIMIT: Duration = Duration::from_secs(15 * 60);
/// UI przestało wysyłać puls (WebView stoi / skrypt padł) → koniec.
pub const PULSE_TIMEOUT: Duration = Duration::from_secs(60);
/// Pierwszy puls nie przyszedł (strona się nie załadowała, czarny ekran) → koniec.
pub const FIRST_PULSE_TIMEOUT: Duration = Duration::from_secs(90);
/// Przytrzymanie B tak długo = ostatnia deska ratunku (czytane z pada, niezależnie od WebView).
pub const B_HOLD: Duration = Duration::from_millis(1500);
/// Kod evdev przycisku B (`BTN_EAST`; hidraw Decka mapuje go na ten sam kod).
pub const BTN_EAST: u16 = 305;

/// Dlaczego strażnik kończy aplikację.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    /// UI poprosiło (B, przycisk Wyjdź).
    Requested,
    /// Brak akcji usera przez [`IDLE_LIMIT`].
    Idle,
    /// UI przestało wysyłać puls.
    NoPulse,
    /// Strona nie odezwała się wcale.
    NeverLoaded,
}

/// Czysta maszyna strażnika (bez zegara systemowego — czas przychodzi z zewnątrz).
#[derive(Debug)]
pub struct Guard {
    start: Instant,
    last_pulse: Option<Instant>,
    last_input: Instant,
}

impl Guard {
    pub fn new(now: Instant) -> Self {
        Self { start: now, last_pulse: None, last_input: now }
    }

    /// Puls UI (co kilka sekund); `input` = od poprzedniego pulsu user coś nacisnął.
    pub fn pulse(&mut self, now: Instant, input: bool) {
        self.last_pulse = Some(now);
        if input {
            self.last_input = now;
        }
    }

    pub fn check(&self, now: Instant) -> Option<ExitReason> {
        match self.last_pulse {
            None if now.saturating_duration_since(self.start) >= FIRST_PULSE_TIMEOUT => Some(ExitReason::NeverLoaded),
            Some(p) if now.saturating_duration_since(p) >= PULSE_TIMEOUT => Some(ExitReason::NoPulse),
            _ if now.saturating_duration_since(self.last_input) >= IDLE_LIMIT => Some(ExitReason::Idle),
            _ => None,
        }
    }
}

/// Stan aplikacji Tikety współdzielony przez komendy i powłokę.
#[derive(Debug)]
pub struct Shell {
    gate: Gate,
    guard: Mutex<Guard>,
}

impl Default for Shell {
    fn default() -> Self {
        Self { gate: Gate::default(), guard: Mutex::new(Guard::new(Instant::now())) }
    }
}

impl Shell {
    /// `tikety_wyjdz`.
    pub fn request_exit(&self) {
        self.gate.request_close();
    }

    /// `tikety_puls`.
    pub fn pulse(&self, input: bool) {
        self.guard.lock().unwrap_or_else(|e| e.into_inner()).pulse(Instant::now(), input);
    }

    /// Powłoka co [`GUARD_EVERY`]: czy kończyć aplikację.
    pub fn should_exit(&self) -> Option<ExitReason> {
        if self.gate.take_close() {
            return Some(ExitReason::Requested);
        }
        self.guard.lock().unwrap_or_else(|e| e.into_inner()).check(Instant::now())
    }
}

/// Czysta maszyna przytrzymania B (wejście: zmiany przycisków z dowolnego pada).
#[derive(Debug, Default)]
pub struct HoldB {
    since: Option<Instant>,
    /// Pady, na których B jest wciśnięte (B na dwóch padach naraz liczy się jak jedno).
    down: Vec<PathBuf>,
}

impl HoldB {
    pub fn feed(&mut self, device: &Path, code: u16, pressed: bool, now: Instant) {
        if code != BTN_EAST {
            return;
        }
        if pressed {
            if !self.down.iter().any(|d| d == device) {
                self.down.push(device.to_path_buf());
            }
            self.since.get_or_insert(now);
        } else {
            self.down.retain(|d| d != device);
            if self.down.is_empty() {
                self.since = None;
            }
        }
    }

    pub fn due(&self, now: Instant) -> bool {
        self.since.is_some_and(|s| now.saturating_duration_since(s) >= B_HOLD)
    }
}

/// Wątek z własnymi czytnikami pada (jak `fidbek::spawn_pad_watch`, bez `EVIOCGRAB`): po przytrzymaniu B przez
/// [`B_HOLD`] woła `on_hold` (powłoka: natychmiastowe wyjście z procesu) i kończy się.
pub fn spawn_b_hold_watch(on_hold: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    let mut once = Some(on_hold);
    std::thread::Builder::new()
        .name("tikety-b".into())
        .spawn(move || {
            b_hold_watch(move || {
                if let Some(f) = once.take() {
                    f();
                }
                true
            })
        })
        .map(|_| ())
}

/// Jak [`spawn_b_hold_watch`], ale czuwa dalej po każdym przytrzymaniu: `on_hold` woła się przy każdym
/// przytrzymaniu B przez [`B_HOLD`] (okno fidbeku, TASK-90: przytrzymanie zamyka formularz, gdy jest otwarty).
pub fn spawn_b_hold_watch_repeat(on_hold: impl FnMut() + Send + 'static) -> std::io::Result<()> {
    let mut f = on_hold;
    std::thread::Builder::new()
        .name("fidbek-b".into())
        .spawn(move || {
            b_hold_watch(move || {
                f();
                false
            })
        })
        .map(|_| ())
}

/// Pętla czytania pada; `on_hold` zwraca `true` = koniec czuwania (czytniki się zatrzymują).
fn b_hold_watch(mut on_hold: impl FnMut() -> bool) {
    let (tx, rx) = std_mpsc::channel::<PadPress>();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let active: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let mut hold = HoldB::default();
    let mut next_scan = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next_scan {
            next_scan = now + pad::RESCAN_INTERVAL;
            for dev in pad::detect() {
                let path = dev.path().to_path_buf();
                if active.lock().unwrap_or_else(|e| e.into_inner()).contains(&path) {
                    continue;
                }
                let Ok(file) = pad::open_device(&dev) else { continue };
                active.lock().unwrap_or_else(|e| e.into_inner()).push(path.clone());
                let (active2, path2) = (active.clone(), path.clone());
                let spawned = pad::spawn_reader(dev, file, tx.clone(), stop.clone(), move || {
                    active2.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p != &path2);
                });
                if spawned.is_err() {
                    active.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| p != &path);
                }
            }
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(p) => hold.feed(&p.device, p.code, p.pressed, Instant::now()),
            Err(std_mpsc::RecvTimeoutError::Timeout) => {}
            Err(std_mpsc::RecvTimeoutError::Disconnected) => {} // brak czytników — czekamy na skan
        }
        if hold.due(Instant::now()) {
            tracing::info!("przytrzymano B — wyjście awaryjne");
            if on_hold() {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                return;
            }
            hold = HoldB::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("diktilo-tikety-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(".spektilo/respondoj")).unwrap();
        d
    }

    fn put(root: &Path, id: &str, v: Value) {
        std::fs::write(respondoj(root).join(format!("{id}.json")), serde_json::to_vec(&v).unwrap()).unwrap();
    }

    fn petoj(root: &Path, id: &str) -> Value {
        serde_json::from_slice(&std::fs::read(root.join(format!(".spektilo/petoj/{id}.json"))).unwrap()).unwrap()
    }

    #[test]
    fn local_list_merges_approvals_and_fixes_newest_first() {
        let r = tmp("lista");
        put(&r, "100-deck-aaaaaa", json!({"typ": "fidbek", "stan": "gotowe", "t_prosby": 105, "opis": "Fidbek zapisany: TASK-3 — Stary",
            "wynik": {"tiket": "TASK-3", "tytul": "Stary", "opis": "Stary opis.", "rodzaj": "blad", "app": "spektilo"}}));
        put(&r, "200-deck-bbbbbb", json!({"typ": "fidbek", "stan": "gotowe", "opis": "Propozycje tiketów do zatwierdzenia: 2",
            "wynik": {"app": "steamdeck", "propozycje": [{"tytul": "A", "opis": "a", "rodzaj": "uwaga"}, {"tytul": "B", "opis": "b", "rodzaj": "pomysl"}]}}));
        put(&r, "200-deck-bbbbbb-zatw", json!({"typ": "fidbek_zatwierdz", "stan": "gotowe",
            "wynik": {"tikety": [{"tiket": "TASK-9", "tytul": "B", "rodzaj": "pomysl", "plik": "/x/task-9.md"}], "app": "steamdeck"}}));
        put(&r, "300-deck-cccccc", json!({"typ": "fidbek", "stan": "w_toku"}));
        put(&r, "310-deck-dddddd", json!({"typ": "fidbek_popraw", "stan": "gotowe", "t": 310,
            "wynik": {"app": "spektilo", "tiket": "TASK-3", "tytul": "Nowy", "opis": "Nowy opis."}}));
        put(&r, "320-deck-eeeeee", json!({"typ": "fidbek_lista", "stan": "gotowe", "wynik": {"fidbeki": []}}));
        std::fs::write(respondoj(&r).join("400-deck-ffffff.json"), b"{niepelny").unwrap();
        std::fs::write(respondoj(&r).join("..json"), b"{}").unwrap();
        let v = list_local(&r);
        let f = v["fidbeki"].as_array().unwrap();
        let ids: Vec<&str> = f.iter().map(|x| x["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["300-deck-cccccc", "200-deck-bbbbbb", "100-deck-aaaaaa"], "tylko prośby fidbek, najnowsze pierwsze");
        assert_eq!(f[0]["stan"], "w_toku");
        assert_eq!(f[1]["zatwierdzone"], true);
        assert_eq!(f[1]["propozycje"].as_array().unwrap().len(), 2);
        assert_eq!(f[1]["tikety"][0]["tiket"], "TASK-9");
        assert_eq!(f[1]["app"], "steamdeck");
        assert_eq!(f[2]["tikety"][0]["tytul"], "Nowy", "poprawka nadpisuje tytuł");
        assert_eq!(f[2]["tikety"][0]["opis"], "Nowy opis.");
        assert_eq!(f[2]["t"], 100);
        assert_eq!(v["lokalne"], true);
        // brak katalogu = pusta lista
        assert_eq!(list_local(Path::new("/nie/ma/takiego"))["fidbeki"], json!([]));
    }

    #[test]
    fn cancel_request_is_validated_and_carries_ticket() {
        let r = tmp("anuluj");
        let id = cancel(&r, &CancelArgs { app: "spektilo".into(), ticket: " task-12.3 ".into(), source: Some("100-deck-aa".into()) })
            .unwrap()["id"].as_str().unwrap().to_owned();
        let b = petoj(&r, &id);
        assert_eq!((b["typ"].as_str(), b["od"].as_str(), b["app"].as_str(), b["tiket"].as_str()), (Some("fidbek_anuluj"), Some("deck"), Some("spektilo"), Some("TASK-12.3")));
        assert_eq!(b["zrodlo"], "100-deck-aa");
        let a = |app: &str, t: &str, src: Option<&str>| CancelArgs { app: app.into(), ticket: t.into(), source: src.map(Into::into) };
        let id = cancel(&r, &a("steamdeck", "TASK-1", Some("../zle"))).unwrap()["id"].as_str().unwrap().to_owned();
        assert!(petoj(&r, &id).get("zrodlo").is_none(), "złe id uwagi nie jedzie do serwera");
        for bad in [a("Zly Slug", "TASK-1", None), a("spektilo", "12", None), a("spektilo", "TASK-1; rm", None), a("", "TASK-1", None)] {
            assert!(cancel(&r, &bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn dismiss_hides_note_from_local_and_server_lists() {
        let r = tmp("odrzuc");
        let st = tmp("odrzuc-stan");
        put(&r, "100-deck-aaaaaa", json!({"typ": "fidbek", "stan": "gotowe", "wynik": {"app": "spektilo", "propozycje": [{"tytul": "A", "opis": "a", "rodzaj": "uwaga"}]}}));
        put(&r, "200-deck-bbbbbb", json!({"typ": "fidbek", "stan": "w_toku"}));
        assert_eq!(hide_dismissed(list_local(&r), &st)["fidbeki"].as_array().unwrap().len(), 2);
        assert_eq!(dismiss(&st, "100-deck-aaaaaa").unwrap()["odrzucone"], true);
        let v = hide_dismissed(list_local(&r), &st);
        assert_eq!(v["fidbeki"].as_array().unwrap().len(), 1);
        assert_eq!(v["fidbeki"][0]["id"], "200-deck-bbbbbb");
        assert_eq!(v["odrzucone"], json!(["100-deck-aaaaaa"]), "UI filtruje po tej liście także odpowiedź serwera");
        assert!(dismiss(&st, "../x").is_err());
        assert!(dismiss(&st, "").is_err());
    }

    #[test]
    fn reply_states() {
        let r = tmp("odp");
        assert_eq!(reply(&r, "1-deck-aa").unwrap()["state"], "waiting");
        put(&r, "1-deck-aa", json!({"stan": "przyjeta"}));
        assert_eq!(reply(&r, "1-deck-aa").unwrap()["state"], "pending");
        put(&r, "1-deck-aa", json!({"stan": "gotowe", "opis": "ok", "wynik": {"x": 1}}));
        let v = reply(&r, "1-deck-aa").unwrap();
        assert_eq!((v["state"].as_str(), v["wynik"]["x"].as_i64()), (Some("done"), Some(1)));
        put(&r, "1-deck-aa", json!({"stan": "blad", "opis": "nie ma", "kod": "brak"}));
        assert_eq!(reply(&r, "1-deck-aa").unwrap()["kod"], "brak");
        assert!(reply(&r, "../etc").is_err());
    }

    #[test]
    fn requests_are_written_atomically_with_validation() {
        let r = tmp("prosby");
        let id = request_list(&r).unwrap()["id"].as_str().unwrap().to_owned();
        let b = petoj(&r, &id);
        assert_eq!((b["typ"].as_str(), b["limit"].as_u64()), (Some("fidbek_lista"), Some(LIST_LIMIT as u64)));

        let a = ApproveArgs {
            id: "5-deck-aa".into(),
            chosen: vec![2, 0],
            edits: vec![Edit { nr: 2, title: Some("  Poprawiony tytuł.  ".into()), description: Some("Opis\r\n\n\n\ndrugi".into()) }],
        };
        assert_eq!(approve(&r, &a).unwrap()["id"], "5-deck-aa-zatw");
        let b = petoj(&r, "5-deck-aa-zatw");
        assert_eq!(b["wybrane"], json!([0, 2]));
        assert_eq!(b["zmiany"], json!([{"nr": 2, "tytul": "Poprawiony tytuł", "opis": "Opis\n\ndrugi"}]));
        for bad in [
            ApproveArgs { id: "5-deck-aa".into(), chosen: vec![0], edits: vec![Edit { nr: 1, title: Some("x".into()), description: None }] },
            ApproveArgs { id: "5-deck-aa".into(), chosen: vec![0], edits: vec![Edit { nr: 0, title: Some(" . ".into()), description: None }] },
            ApproveArgs { id: "5-deck-aa".into(), chosen: vec![], edits: vec![] },
            ApproveArgs { id: "../x".into(), chosen: vec![0], edits: vec![] },
        ] {
            assert!(approve(&r, &bad).is_err(), "{bad:?}");
        }
        // poprawka bez zmian treści = samo zatwierdzenie
        let a = ApproveArgs { id: "6-deck-aa".into(), chosen: vec![0], edits: vec![Edit { nr: 0, title: None, description: None }] };
        approve(&r, &a).unwrap();
        assert!(petoj(&r, "6-deck-aa-zatw").get("zmiany").is_none());

        let f = FixArgs { app: "spektilo".into(), ticket: " task-12.1 ".into(), title: Some("Nowy".into()), description: None, source: Some("5-deck-aa".into()) };
        let id = fix(&r, &f).unwrap()["id"].as_str().unwrap().to_owned();
        let b = petoj(&r, &id);
        assert_eq!((b["typ"].as_str(), b["tiket"].as_str(), b["tytul"].as_str()), (Some("fidbek_popraw"), Some("TASK-12.1"), Some("Nowy")));
        assert!(b.get("opis").is_none());
        assert_eq!(b["zrodlo"], "5-deck-aa");
        for bad in [
            FixArgs { app: "Zly".into(), ticket: "TASK-1".into(), title: Some("x".into()), description: None, source: None },
            FixArgs { app: "a".into(), ticket: "../1".into(), title: Some("x".into()), description: None, source: None },
            FixArgs { app: "a".into(), ticket: "TASK-1".into(), title: None, description: None, source: None },
            FixArgs { app: "a".into(), ticket: "TASK-1".into(), title: None, description: Some("x".repeat(DESCRIPTION_MAX + 1)), source: None },
        ] {
            assert!(fix(&r, &bad).is_err(), "{bad:?}");
        }
        // brak folderu biblioteki = błąd, nie panika
        assert!(request_list(Path::new("/nie/ma")).is_err());
    }

    #[test]
    fn shot_prefers_archive_then_state_then_library() {
        let r = tmp("zrzut");
        let s = r.join("stan");
        std::fs::create_dir_all(s.join("zrzuty")).unwrap();
        assert_eq!(shot(&s, &r, "7-deck-aa").unwrap()["available"], false);
        std::fs::create_dir_all(r.join(".spektilo/fidbek")).unwrap();
        std::fs::write(r.join(".spektilo/fidbek/7-deck-aa-zrzut.png"), b"lib").unwrap();
        assert_eq!(shot(&s, &r, "7-deck-aa").unwrap()["podglad"], format!("data:image/png;base64,{}", base64(b"lib")));
        std::fs::write(s.join("zrzuty/7-deck-aa.png"), b"arch").unwrap();
        assert_eq!(shot(&s, &r, "7-deck-aa").unwrap()["podglad"], format!("data:image/png;base64,{}", base64(b"arch")));
        assert!(shot(&s, &r, "../x").is_err());
    }

    #[test]
    fn guard_exits_on_idle_missing_pulse_and_never_loaded() {
        let t0 = Instant::now();
        let mut g = Guard::new(t0);
        assert_eq!(g.check(t0 + FIRST_PULSE_TIMEOUT - Duration::from_secs(1)), None);
        assert_eq!(g.check(t0 + FIRST_PULSE_TIMEOUT), Some(ExitReason::NeverLoaded));
        g.pulse(t0 + Duration::from_secs(1), true);
        assert_eq!(g.check(t0 + Duration::from_secs(30)), None);
        assert_eq!(g.check(t0 + Duration::from_secs(1) + PULSE_TIMEOUT), Some(ExitReason::NoPulse));
        // pulsy bez akcji usera: po IDLE_LIMIT koniec
        let mut t = t0 + Duration::from_secs(1);
        while t < t0 + IDLE_LIMIT {
            t += Duration::from_secs(5);
            g.pulse(t, false);
        }
        assert_eq!(g.check(t), Some(ExitReason::Idle));
        g.pulse(t, true);
        assert_eq!(g.check(t), None);
    }

    #[test]
    fn shell_exit_request_is_taken_once() {
        let s = Shell::default();
        s.pulse(true);
        assert_eq!(s.should_exit(), None);
        s.request_exit();
        assert_eq!(s.should_exit(), Some(ExitReason::Requested));
        assert_eq!(s.should_exit(), None);
    }

    #[test]
    fn hold_b_needs_continuous_press() {
        let (t0, d1, d2) = (Instant::now(), Path::new("/dev/hidraw2"), Path::new("/dev/input/event9"));
        let mut h = HoldB::default();
        h.feed(d1, 304, true, t0); // A nie liczy się
        assert!(!h.due(t0 + B_HOLD));
        h.feed(d1, BTN_EAST, true, t0);
        assert!(!h.due(t0 + B_HOLD - Duration::from_millis(1)));
        assert!(h.due(t0 + B_HOLD));
        h.feed(d1, BTN_EAST, false, t0 + Duration::from_millis(500));
        assert!(!h.due(t0 + B_HOLD * 2), "puszczenie zeruje");
        // ten sam B widziany przez dwa urządzenia (hidraw + wirtualny pad Steama): puszczenie na jednym nie zeruje
        h.feed(d1, BTN_EAST, true, t0);
        h.feed(d2, BTN_EAST, true, t0 + Duration::from_millis(5));
        h.feed(d2, BTN_EAST, false, t0 + Duration::from_millis(100));
        assert!(h.due(t0 + B_HOLD));
    }

    #[test]
    fn mode_and_init_script() {
        let none = |_: &str| None;
        assert!(mode_from(["diktilo-okno".into(), "--tikety".into()], none));
        assert!(!mode_from(["diktilo-okno".into(), "--tikety=1".into()], none));
        assert!(mode_from(Vec::<String>::new(), |k: &str| (k == "DIKTILO_TIKETY").then(|| " Tak ".into())));
        assert!(!mode_from(Vec::<String>::new(), |_: &str| Some("0".into())));
        let js = init_script("deck");
        assert!(js.starts_with("window.__DIKTILO_UI__ = \"deck\"; window.__DIKTILO_APP__ = \"tikety\";"), "{js}");
        assert!(js.contains(r#"if (!/\/tikety.html$/.test(window.location.pathname)) window.location.replace("tikety.html");"#), "{js}");
    }

    #[test]
    fn ticket_and_slug_validation() {
        for ok in ["TASK-1", "TASK-12.3", "DIP-4"] {
            assert!(valid_ticket(ok), "{ok}");
        }
        for bad in ["TASK-", "-1", "TASK-1.", "TASK-a", "TA SK-1", "TASK-1/2"] {
            assert!(!valid_ticket(bad), "{bad}");
        }
        assert!(valid_slug("spektilo") && valid_slug("kino-teko_2"));
        assert!(!valid_slug("Spektilo") && !valid_slug("-x") && !valid_slug(""));
        assert_eq!(clean_title("  - Tytuł \n z kropką. "), "Tytuł z kropką");
    }
}
