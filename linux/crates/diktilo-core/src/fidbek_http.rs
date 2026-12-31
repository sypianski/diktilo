//! HTTPS feedback channel (TASK-86.6; decision PC-013 in the yt repo): `fidbek*` requests in a single call over the tailnet,
//! the files in Syncthing stay as a fallback.
//!
//! Order in the client ([`try_deliver`]): `POST <fidbek_http_url>` with the Deck token (`X-Auth-Token`, separate from other
//! services; the server scope is only `fidbek*`) with a short timeout → on any error (no network,
//! 401/403/413/429/5xx, unreadable response) the caller writes the same request with the same `id` to
//! `<root>/.spektilo/petoj/` as before. The server merges both paths through `prosby.przyjmij()` (a journal keyed by `id`), so
//! even when HTTP succeeded and the client does not know it (an interrupted response read), the ticket is created once.
//!
//! The server response lands in a **mirror** outside Syncthing (`<state dir>/fidbek-http/<id>.json`, the same shape as
//! `respondoj/<id>.json`). If the client wrote it to `respondoj/`, the server would write the same file too and Syncthing
//! would make conflict files. [`pick_reply_path`] (used by `fidbek::reply_path`) points to the mirror, so all the code
//! reading responses works unchanged. While the server is still working (`przyjeta`, i.e. "accepted"), a background thread polls
//! `GET ?id=<id>` every second and updates the mirror, until `gotowe`/`blad` ("ready"/"error") (or [`POLL_LIMIT`]).
//!
//! The token never reaches logs or the address (only a header, marked as sensitive).

use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::Value;

use crate::config::Config;

/// Total `POST` timeout (network + handling; `fidbek` answers immediately with "przyjeta" (accepted), because the model computes in the background).
pub const POST_TIMEOUT: Duration = Duration::from_secs(6);
/// Timeout for establishing the connection alone — with no network we quickly fall back to files.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeout of a single `GET ?id=` while polling.
pub const GET_TIMEOUT: Duration = Duration::from_secs(5);
/// How often to poll for the response (the server limit is 120 GET/min).
pub const POLL_EVERY: Duration = Duration::from_secs(1);
/// How long to poll before the thread gives up (the response will arrive anyway as a file through Syncthing).
pub const POLL_LIMIT: Duration = Duration::from_secs(150);
/// Mirrors older than this are cleaned up on write.
const MIRROR_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// We read at most this much of a server response (a normal response is a few KB).
const MAX_REPLY_BYTES: u64 = 512 * 1024;
const TOKEN_MIN_LEN: usize = 24;

/// Result of an attempt to deliver a request over the HTTP channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The server accepted the request; the response is in the mirror, and a background thread updates it.
    Sent,
    /// Channel not configured (no `fidbek_http_url`/`fidbek_token_file`) — sending by file, without warnings.
    Disabled,
    /// Channel configured but it failed — sending by file; the reason without the token.
    Failed(String),
}

/// Address and token of the HTTPS channel.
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

    /// Channel from the config: requires both fields; a token error (bad file) is an `Err` with a reason for the log, missing fields give `Ok(None)`.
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

/// Reads the token from a file: a regular file (no symlink), without group/other permissions, ≥ 24 characters, no whitespace inside.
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

// ── response mirror ──────────────────────────────────────────────────────────

#[cfg(test)]
thread_local! {
    /// Tests: the channel and mirror are injected per thread (they do not touch the user's config or state directory).
    static TEST_CHANNEL: std::cell::RefCell<Option<Channel>> = const { std::cell::RefCell::new(None) };
    static TEST_MIRROR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Mirror directory outside Syncthing (`<state dir>/fidbek-http`).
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

/// Mirror file for `id` (`None` = no state directory or a bad id).
pub fn mirror_path(id: &str) -> Option<PathBuf> {
    mirror_path_in(mirror_dir()?.as_path(), id)
}

fn mirror_path_in(dir: &Path, id: &str) -> Option<PathBuf> {
    crate::fidbek_okno::valid_id(id).then(|| dir.join(format!("{id}.json")))
}

/// Mirror files (newest by name at the end) — for lists built from local responses.
pub fn mirror_files() -> Vec<PathBuf> {
    let Some(dir) = mirror_dir() else { return Vec::new() };
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Whether the response content is final (`gotowe` / `blad`); unreadable = no.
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

/// Which response to read: the HTTP mirror (if present), unless it is still "in progress" and the Syncthing file is already final
/// (the polling thread died with the process, and the server finished and wrote the file).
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

/// Removes mirrors older than [`MIRROR_MAX_AGE`] (best effort).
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

/// Runs a future on its own thread with its own single-threaded tokio runtime — works from any context
/// (a plain daemon thread, a Tauri command thread, a test), also from inside another async runtime.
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
        .redirect(reqwest::redirect::Policy::none()) // the token does not follow a redirect to another address
        .build()
        .map_err(|e| format!("klient HTTP: {}", e.without_url()))
}

/// Server response: code and body (≤ [`MAX_REPLY_BYTES`]).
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

/// The response has a state known to the client (`przyjeta`/`w_toku`/`gotowe`/`blad`) — otherwise it is not a request record.
fn is_reply(text: &str) -> bool {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("stan").and_then(Value::as_str).map(|s| matches!(s, "przyjeta" | "w_toku" | "gotowe" | "blad")))
        .unwrap_or(false)
}

/// Background thread: updates the response mirror for `id` until it is final (`gotowe`/`blad`), up to [`POLL_LIMIT`].
/// Finishes immediately on `401`/`403` (bad token — the response will arrive as a file), skips network errors and keeps trying.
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

/// Tries to deliver the request `body` (with `id`) over the HTTPS channel. The channel and mirror come from the config and state directory.
/// `Sent` = the server accepted; `Disabled`/`Failed` = the caller writes a file to `petoj/`.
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

/// Like [`try_deliver`] for an explicit channel and mirror directory (testable without a config).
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

/// Channel from the config (`Ok(None)` = disabled; `Err` = configured but the token is unreadable).
fn channel() -> Result<Option<Channel>, String> {
    #[cfg(test)]
    {
        return Ok(TEST_CHANNEL.with(|c| c.borrow().clone()));
    }
    #[cfg(not(test))]
    {
        match Config::load() {
            Ok(cfg) => Channel::from_config(&cfg),
            Err(_) => Ok(None), // a broken config is reported by other paths; feedback keeps working by file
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

    /// Small HTTP server: `POST` → `przyjeta`, every `GET` → `gotowe` (or `status` instead); records
    /// (method, path, token header, body).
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
        // the poller drives it to the final state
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
        }; // port released: nobody is listening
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
        // no mirror → the file from Syncthing
        assert_eq!(pick_reply_path("5-deck-aa", synced.clone()), synced);
        write_mirror(&dir.join("mirror"), "5-deck-aa", r#"{"stan":"przyjeta"}"#).unwrap();
        // mirror in progress, no file → the mirror
        assert_eq!(pick_reply_path("5-deck-aa", synced.clone()), dir.join("mirror/5-deck-aa.json"));
        // mirror in progress, but the server file already final → the file
        std::fs::write(&synced, r#"{"stan":"gotowe"}"#).unwrap();
        assert_eq!(pick_reply_path("5-deck-aa", synced.clone()), synced);
        // mirror final → the mirror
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
