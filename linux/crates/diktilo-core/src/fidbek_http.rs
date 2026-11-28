//! Kanał HTTPS fidbeku (TASK-86.6; decyzja PC-013 w repo yt): prośby `fidbek*` jednym wywołaniem po tailnecie,
//! pliki w Syncthingu zostają zapasem.
//!
//! Kolejność w kliencie ([`try_deliver`]): `POST <fidbek_http_url>` z tokenem Decka (`X-Auth-Token`, osobny od innych
//! usług; zakres na serwerze to tylko `fidbek*`) z krótkim limitem czasu → przy jakimkolwiek błędzie (brak sieci,
//! 401/403/413/429/5xx, nieczytelna odpowiedź) wywołujący zapisuje tę samą prośbę o tym samym `id` do
//! `<root>/.spektilo/petoj/` jak dotąd. Serwer składa obie drogi przez `prosby.przyjmij()` (dziennik po `id`), więc
//! nawet gdy HTTP się powiodło, a klient o tym nie wie (przerwany odczyt odpowiedzi), tiket powstaje raz.
//!
//! Odpowiedź serwera ląduje w **lustrze** poza Syncthingiem (`<katalog stanu>/fidbek-http/<id>.json`, ten sam kształt co
//! `respondoj/<id>.json`). Gdyby klient zapisywał ją do `respondoj/`, ten sam plik pisałby też serwer i Syncthing
//! robiłby pliki konfliktów. [`pick_reply_path`] (używany przez `fidbek::reply_path`) wskazuje lustro, więc cały kod
//! czytający odpowiedzi działa bez zmian. Gdy serwer jeszcze pracuje (`przyjeta`), wątek w tle odpytuje
//! `GET ?id=<id>` co sekundę i uaktualnia lustro, aż do `gotowe`/`blad` (albo [`POLL_LIMIT`]).
//!
//! Token nigdy nie trafia do logów ani do adresu (tylko nagłówek, oznaczony jako wrażliwy).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::Value;

use crate::config::Config;

/// Łączny limit czasu `POST` (sieć + obsługa; `fidbek` odpowiada od razu „przyjeta”, bo model liczy w tle).
pub const POST_TIMEOUT: Duration = Duration::from_secs(6);
/// Limit samego nawiązania połączenia — przy braku sieci szybko spadamy na pliki.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Limit pojedynczego `GET ?id=` w odpytywaniu.
pub const GET_TIMEOUT: Duration = Duration::from_secs(5);
/// Jak często odpytywać o odpowiedź (limit serwera to 120 GET/min).
pub const POLL_EVERY: Duration = Duration::from_secs(1);
/// Jak długo odpytywać, zanim wątek się podda (potem odpowiedź i tak przyjdzie plikiem przez Syncthing).
pub const POLL_LIMIT: Duration = Duration::from_secs(150);
/// Lustra starsze niż to są sprzątane przy zapisie.
const MIRROR_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Tyle odpowiedzi serwera czytamy najwyżej (zwykła odpowiedź ma kilka KB).
const MAX_REPLY_BYTES: u64 = 512 * 1024;
const TOKEN_MIN_LEN: usize = 24;

/// Wynik próby dostarczenia prośby kanałem HTTP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Serwer przyjął prośbę; odpowiedź jest w lustrze, a wątek w tle ją uaktualnia.
    Sent,
    /// Kanał nie skonfigurowany (brak `fidbek_http_url`/`fidbek_token_file`) — wysyłka plikiem, bez ostrzeżeń.
    Disabled,
    /// Kanał skonfigurowany, ale się nie udał — wysyłka plikiem; powód bez tokenu.
    Failed(String),
}

/// Adres i token kanału HTTPS.
#[derive(Clone)]
pub struct Channel {
    pub url: String,
    token: String,
}

impl std::fmt::Debug for Channel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Channel").field("url", &self.url).field("token", &"***").finish()
    }
}

impl Channel {
    pub fn new(url: impl Into<String>, token: impl Into<String>) -> Self {
        Self { url: url.into(), token: token.into() }
    }

    /// Kanał z configu: wymaga obu pól; błąd tokenu (zły plik) to `Err` z powodem do logu, brak pól to `Ok(None)`.
    pub fn from_config(cfg: &Config) -> Result<Option<Self>, String> {
        let url = cfg.fidbek_http_url.as_deref().map(str::trim).filter(|u| !u.is_empty());
        let Some(path) = cfg.fidbek_token_path() else {
            return Ok(None);
        };
        let Some(url) = url else {
            return Ok(None);
        };
        let token = read_token(&path)?;
        Ok(Some(Self { url: url.to_owned(), token }))
    }
}

/// Czyta token z pliku: zwykły plik (bez dowiązania), bez uprawnień grupy/innych, ≥ 24 znaki, bez białych znaków w środku.
pub fn read_token(path: &Path) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("plik tokenu {}: {}", path.display(), e.kind()))?;
    if !meta.is_file() {
        return Err(format!("plik tokenu {}: to ma być zwykły plik", path.display()));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!("plik tokenu {}: uprawnienia za szerokie (chmod 600)", path.display()));
    }
    let token = std::fs::read_to_string(path).map_err(|e| format!("plik tokenu {}: {}", path.display(), e.kind()))?;
    let token = token.trim();
    if token.len() < TOKEN_MIN_LEN || token.chars().any(char::is_whitespace) {
        return Err(format!("plik tokenu {}: za krótki albo ze spacjami", path.display()));
    }
    Ok(token.to_owned())
}

// ── lustro odpowiedzi ──────────────────────────────────────────────────────────

#[cfg(test)]
thread_local! {
    /// Testy: kanał i lustro podstawiane per wątek (nie dotykają configu ani katalogu stanu użytkownika).
    static TEST_CHANNEL: std::cell::RefCell<Option<Channel>> = const { std::cell::RefCell::new(None) };
    static TEST_MIRROR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Katalog lustra poza Syncthingiem (`<katalog stanu>/fidbek-http`).
pub fn mirror_dir() -> Option<PathBuf> {
    #[cfg(test)]
    {
        return TEST_MIRROR.with(|m| m.borrow().clone());
    }
    #[cfg(not(test))]
    {
        crate::paths::state_dir().map(|d| d.join("fidbek-http"))
    }
}

/// Plik lustra dla `id` (`None` = brak katalogu stanu albo złe id).
pub fn mirror_path(id: &str) -> Option<PathBuf> {
    mirror_path_in(mirror_dir()?.as_path(), id)
}

fn mirror_path_in(dir: &Path, id: &str) -> Option<PathBuf> {
    crate::fidbek_okno::valid_id(id).then(|| dir.join(format!("{id}.json")))
}

/// Pliki lustra (najnowsze po nazwie na końcu) — dla list budowanych z odpowiedzi lokalnych.
pub fn mirror_files() -> Vec<PathBuf> {
    let Some(dir) = mirror_dir() else { return Vec::new() };
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Czy treść odpowiedzi jest ostateczna (`gotowe` / `blad`); nieczytelna = nie.
pub fn is_final(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("stan").and_then(Value::as_str).map(|s| matches!(s, "gotowe" | "blad")))
        .unwrap_or(false)
}

fn is_final_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_REPLY_BYTES)
        && std::fs::read_to_string(path).is_ok_and(|t| is_final(&t))
}

/// Którą odpowiedź czytać: lustro HTTP (jeśli jest), chyba że to wciąż „w toku”, a plik z Syncthinga jest już ostateczny
/// (wątek odpytywania umarł razem z procesem, a serwer dokończył i zapisał plik).
pub fn pick_reply_path(id: &str, synced: PathBuf) -> PathBuf {
    match mirror_dir().and_then(|d| mirror_path_in(&d, id)) {
        Some(m) if m.is_file() => {
            if is_final_file(&m) || !is_final_file(&synced) {
                m
            } else {
                synced
            }
        }
        _ => synced,
    }
}

fn write_mirror(dir: &Path, id: &str, text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let path = mirror_path_in(dir, id).ok_or("złe id prośby")?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| format!("lustro odpowiedzi: {}", e.kind()))?;
    let tmp = dir.join(format!("{id}.json.tmp"));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| format!("lustro odpowiedzi: {}", e.kind()))?;
    f.write_all(text.as_bytes()).map_err(|e| format!("lustro odpowiedzi: {}", e.kind()))?;
    drop(f);
    std::fs::rename(&tmp, &path).map_err(|e| format!("lustro odpowiedzi: {}", e.kind()))?;
    prune(dir);
    Ok(())
}

/// Usuwa lustra starsze niż [`MIRROR_MAX_AGE`] (best effort).
fn prune(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for e in rd.filter_map(|e| e.ok()) {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > MIRROR_MAX_AGE);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

// ── HTTP ───────────────────────────────────────────────────────────────────────

/// Wykonuje future na własnym wątku z własnym, jednowątkowym środowiskiem tokio — działa z dowolnego kontekstu
/// (zwykły wątek demona, wątek polecenia Tauri, test), także z wnętrza innego środowiska async.
fn block_on<T: Send + 'static>(fut: impl Future<Output = T> + Send + 'static) -> Result<T, String> {
    std::thread::Builder::new()
        .name("fidbek-http".into())
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|rt| rt.block_on(fut))
                .map_err(|e| format!("środowisko async: {e}"))
        })
        .map_err(|e| format!("wątek HTTP: {e}"))?
        .join()
        .map_err(|_| "wątek HTTP: panika".to_owned())?
}

fn client(token: &str, timeout: Duration) -> Result<reqwest::Client, String> {
    let mut headers = HeaderMap::new();
    let mut v = HeaderValue::from_str(token).map_err(|_| "token ma niedozwolone znaki".to_owned())?;
    v.set_sensitive(true);
    headers.insert("X-Auth-Token", v);
    reqwest::Client::builder()
        .default_headers(headers)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none()) // token nie idzie za przekierowaniem na inny adres
        .build()
        .map_err(|e| format!("klient HTTP: {}", e.without_url()))
}

/// Odpowiedź serwera: kod i treść (≤ [`MAX_REPLY_BYTES`]).
async fn finish(resp: reqwest::Response) -> Result<(u16, String), String> {
    let code = resp.status().as_u16();
    if resp.content_length().is_some_and(|n| n > MAX_REPLY_BYTES) {
        return Err("odpowiedź serwera za duża".into());
    }
    let bytes = resp.bytes().await.map_err(|e| format!("odczyt odpowiedzi: {}", e.without_url()))?;
    if bytes.len() as u64 > MAX_REPLY_BYTES {
        return Err("odpowiedź serwera za duża".into());
    }
    Ok((code, String::from_utf8_lossy(&bytes).into_owned()))
}

async fn http_post(ch: Channel, body: Value) -> Result<(u16, String), String> {
    let resp = client(&ch.token, POST_TIMEOUT)?
        .post(&ch.url)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("POST: {}", e.without_url()))?;
    finish(resp).await
}

async fn http_get(client: &reqwest::Client, url: &str, id: &str) -> Result<(u16, String), String> {
    let resp = client.get(url).query(&[("id", id)]).send().await.map_err(|e| format!("GET: {}", e.without_url()))?;
    finish(resp).await
}

/// Odpowiedź ma stan znany klientowi (`przyjeta`/`w_toku`/`gotowe`/`blad`) — inaczej to nie rekord prośby.
fn is_reply(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("stan").and_then(Value::as_str).map(|s| matches!(s, "przyjeta" | "w_toku" | "gotowe" | "blad")))
        .unwrap_or(false)
}

/// Wątek w tle: uaktualnia lustro odpowiedzi na `id`, aż będzie ostateczna (`gotowe`/`blad`), do [`POLL_LIMIT`].
/// Kończy od razu po `401`/`403` (zły token — odpowiedź przyjdzie plikiem), błędy sieci pomija i próbuje dalej.
fn spawn_poller(ch: Channel, dir: PathBuf, id: String) {
    let _ = std::thread::Builder::new().name("fidbek-http-poll".into()).spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
        rt.block_on(async move {
            let Ok(client) = client(&ch.token, GET_TIMEOUT) else { return };
            let start = std::time::Instant::now();
            let mut last = String::new();
            while start.elapsed() < POLL_LIMIT {
                tokio::time::sleep(POLL_EVERY).await;
                match http_get(&client, &ch.url, &id).await {
                    Ok((200..=299, text)) if is_reply(&text) => {
                        if text != last {
                            if write_mirror(&dir, &id, &text).is_err() {
                                return;
                            }
                            last = text;
                        }
                        if is_final(&last) {
                            return;
                        }
                    }
                    Ok((401 | 403, _)) => return,
                    _ => {}
                }
            }
        });
    });
}

/// Próbuje dostarczyć prośbę `body` (o `id`) kanałem HTTPS. Kanał i lustro wynikają z configu i katalogu stanu.
/// `Sent` = serwer przyjął; `Disabled`/`Failed` = wywołujący zapisuje plik do `petoj/`.
pub fn try_deliver(id: &str, body: &Value) -> Outcome {
    let ch = match channel() {
        Ok(Some(c)) => c,
        Ok(None) => return Outcome::Disabled,
        Err(why) => return Outcome::Failed(why),
    };
    let Some(dir) = mirror_dir() else {
        return Outcome::Failed("brak katalogu stanu na odpowiedzi HTTP".into());
    };
    deliver_via(&ch, &dir, id, body)
}

/// Jak [`try_deliver`] dla jawnego kanału i katalogu lustra (testowalne bez configu).
pub fn deliver_via(ch: &Channel, dir: &Path, id: &str, body: &Value) -> Outcome {
    if !crate::fidbek_okno::valid_id(id) {
        return Outcome::Failed("złe id prośby".into());
    }
    let started = std::time::Instant::now();
    let (code, text) = match block_on(http_post(ch.clone(), body.clone())) {
        Ok(Ok(r)) => r,
        Ok(Err(e)) | Err(e) => return Outcome::Failed(e),
    };
    if !(200..=299).contains(&code) {
        return Outcome::Failed(format!("serwer odpowiedział {code}"));
    }
    if !is_reply(&text) {
        return Outcome::Failed("odpowiedź serwera nie jest rekordem prośby".into());
    }
    if let Err(e) = write_mirror(dir, id, &text) {
        return Outcome::Failed(e);
    }
    tracing::info!(id, ms = started.elapsed().as_millis() as u64, "fidbek: prośba przyjęta przez HTTPS");
    if !is_final(&text) {
        spawn_poller(ch.clone(), dir.to_owned(), id.to_owned());
    }
    Outcome::Sent
}

/// Kanał z configu (`Ok(None)` = wyłączony; `Err` = skonfigurowany, ale token nieczytelny).
fn channel() -> Result<Option<Channel>, String> {
    #[cfg(test)]
    {
        return Ok(TEST_CHANNEL.with(|c| c.borrow().clone()));
    }
    #[cfg(not(test))]
    {
        match Config::load() {
            Ok(cfg) => Channel::from_config(&cfg),
            Err(_) => Ok(None), // zepsuty config zgłaszają inne ścieżki; fidbek dalej działa plikiem
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("diktilo-fidbek-http-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const TOKEN: &str = "tok-0123456789abcdef0123456789";

    type Seen = Arc<Mutex<Vec<(String, String, Option<String>, String)>>>;

    /// Mały serwer HTTP: `POST` → `przyjeta`, każdy `GET` → `gotowe` (albo `status` zamiast tego); zapisuje
    /// (metoda, ścieżka, nagłówek tokenu, treść).
    fn mock(post_status: u16, get_final: bool) -> (String, Seen) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/prosba", listener.local_addr().unwrap());
        let seen: Seen = Arc::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let (head, body_start) = loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break (String::new(), 0);
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break (String::from_utf8_lossy(&buf[..p]).into_owned(), p + 4);
                    }
                };
                let len = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                    .unwrap_or(0);
                while buf.len() < body_start + len {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let body = String::from_utf8_lossy(&buf[body_start.min(buf.len())..]).into_owned();
                let mut first = head.lines().next().unwrap_or("").split_whitespace();
                let (method, path) = (first.next().unwrap_or("").to_owned(), first.next().unwrap_or("").to_owned());
                let token = head.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("x-auth-token").then(|| v.trim().to_owned())
                });
                log.lock().unwrap().push((method.clone(), path, token, body));
                let (status, payload) = if method == "POST" {
                    (post_status, r#"{"id":"1-deck-aa","typ":"fidbek","stan":"przyjeta"}"#)
                } else if get_final {
                    (200, r#"{"id":"1-deck-aa","typ":"fidbek","stan":"gotowe","opis":"TASK-7 — x"}"#)
                } else {
                    (200, r#"{"id":"1-deck-aa","typ":"fidbek","stan":"w_toku"}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });
        (url, seen)
    }

    #[test]
    fn delivers_with_token_header_and_mirrors_final_reply() {
        let (url, seen) = mock(200, true);
        let dir = tmp("deliver");
        let out = deliver_via(&Channel::new(url, TOKEN), &dir, "1-deck-aa", &json!({"typ": "fidbek", "tekst": "x"}));
        assert_eq!(out, Outcome::Sent);
        let m = mirror_path_in(&dir, "1-deck-aa").unwrap();
        assert!(m.is_file(), "lustro zapisane po POST");
        // poller doprowadza do stanu ostatecznego
        let t0 = std::time::Instant::now();
        while !is_final_file(&m) && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(is_final_file(&m), "lustro uaktualnione do gotowe");
        let seen = seen.lock().unwrap();
        let post = &seen[0];
        assert_eq!(post.0, "POST");
        assert_eq!(post.2.as_deref(), Some(TOKEN), "token tylko w nagłówku");
        assert!(!post.1.contains("tok-"), "token nie trafia do adresu");
        assert!(post.3.contains("\"typ\":\"fidbek\""));
        let get = seen.iter().find(|r| r.0 == "GET").expect("odpytanie GET");
        assert!(get.1.contains("id=1-deck-aa"));
        assert_eq!(get.2.as_deref(), Some(TOKEN));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&m).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn non_success_status_falls_back_and_writes_nothing() {
        for code in [401u16, 403, 413, 429, 500] {
            let (url, _) = mock(code, true);
            let dir = tmp(&format!("status-{code}"));
            let out = deliver_via(&Channel::new(url, TOKEN), &dir, "1-deck-aa", &json!({"typ": "fidbek"}));
            assert!(matches!(&out, Outcome::Failed(w) if w.contains(&code.to_string())), "{code}: {out:?}");
            assert!(!mirror_path_in(&dir, "1-deck-aa").unwrap().exists(), "{code}: brak lustra");
        }
    }

    #[test]
    fn network_error_falls_back() {
        let dead = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}/api/prosba", l.local_addr().unwrap())
        }; // port zwolniony: nikt nie słucha
        let out = deliver_via(&Channel::new(dead, TOKEN), &tmp("dead"), "1-deck-aa", &json!({"typ": "fidbek"}));
        assert!(matches!(out, Outcome::Failed(_)), "{out:?}");
    }

    #[test]
    fn rejects_bad_id_and_non_reply_body() {
        let (url, _) = mock(200, true);
        assert!(matches!(deliver_via(&Channel::new(url, TOKEN), &tmp("badid"), "../x", &json!({})), Outcome::Failed(_)));
        assert!(!is_reply(r#"{"error":"x"}"#) && !is_reply("nie json") && is_reply(r#"{"stan":"w_toku"}"#));
    }

    #[test]
    fn pick_prefers_mirror_unless_pending_and_synced_final() {
        let dir = tmp("pick");
        TEST_MIRROR.with(|m| *m.borrow_mut() = Some(dir.join("mirror")));
        let synced = dir.join("synced.json");
        // brak lustra → plik z Syncthinga
        assert_eq!(pick_reply_path("5-deck-aa", synced.clone()), synced);
        write_mirror(&dir.join("mirror"), "5-deck-aa", r#"{"stan":"przyjeta"}"#).unwrap();
        // lustro w toku, pliku nie ma → lustro
        assert_eq!(pick_reply_path("5-deck-aa", synced.clone()), dir.join("mirror/5-deck-aa.json"));
        // lustro w toku, a plik z serwera już ostateczny → plik
        std::fs::write(&synced, r#"{"stan":"gotowe"}"#).unwrap();
        assert_eq!(pick_reply_path("5-deck-aa", synced.clone()), synced);
        // lustro ostateczne → lustro
        write_mirror(&dir.join("mirror"), "5-deck-aa", r#"{"stan":"gotowe"}"#).unwrap();
        assert_eq!(pick_reply_path("5-deck-aa", synced.clone()), dir.join("mirror/5-deck-aa.json"));
        TEST_MIRROR.with(|m| *m.borrow_mut() = None);
    }

    #[test]
    fn token_file_rules() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp("token");
        let p = dir.join("t");
        std::fs::write(&p, format!("{TOKEN}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_token(&p).unwrap_err().contains("uprawnienia"));
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(read_token(&p).unwrap(), TOKEN);
        std::fs::write(&p, "krotki").unwrap();
        assert!(read_token(&p).unwrap_err().contains("za krótki"));
        assert!(read_token(&dir.join("brak")).is_err());
        let link = dir.join("link");
        std::fs::write(&p, format!("{TOKEN}\n")).unwrap();
        std::os::unix::fs::symlink(&p, &link).unwrap();
        assert!(read_token(&link).unwrap_err().contains("zwykły plik"));
    }

    #[test]
    fn channel_debug_hides_token() {
        let s = format!("{:?}", Channel::new("https://x/api/prosba", TOKEN));
        assert!(!s.contains(TOKEN) && s.contains("***"));
    }

    #[test]
    fn try_deliver_is_disabled_without_config() {
        assert_eq!(try_deliver("1-deck-aa", &json!({})), Outcome::Disabled);
    }

    #[test]
    fn prune_removes_only_old_mirrors() {
        let dir = tmp("prune");
        write_mirror(&dir, "1-deck-aa", r#"{"stan":"gotowe"}"#).unwrap();
        write_mirror(&dir, "2-deck-bb", r#"{"stan":"gotowe"}"#).unwrap();
        let old = SystemTime::now() - MIRROR_MAX_AGE - Duration::from_secs(3600);
        let f = std::fs::File::options().write(true).open(dir.join("1-deck-aa.json")).unwrap();
        f.set_modified(old).unwrap();
        drop(f);
        prune(&dir);
        assert!(!dir.join("1-deck-aa.json").exists());
        assert!(dir.join("2-deck-bb.json").exists());
    }
}
