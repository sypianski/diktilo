//! Remote transcription: large-v3 on the Mac via the korekto service on the VPS (a port of `zdalne_rozpoznanie()`
//! from `diktilo.py`).
//!
//! The configuration lives in the korekto service JSON file (`korekto_file` in the config, the same file as for the
//! Python client): `{"url": "https://…/korekto", "token": "…", "transkrypcja": true}`. The recording
//! goes by `POST {url}/transkrypcja` (WAV, `Authorization: Bearer`), the response is `{"tekst": "…"}`.
//! large-v3 is more accurate in the benchmark than the local turbo on proper names and English
//! terms, so it is the FIRST choice; no network, an error or a timeout = `None` and on to the
//! regular engine (local / speaches). After a failure we do not try again for [`COOLDOWN`], so that
//! offline dictation does not wait for a timeout every time.
//!
//! The token never reaches the logs or `Debug`.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;

/// Pause after a remote transcription error.
pub const COOLDOWN: Duration = Duration::from_secs(60);
/// Time limit: 4 s margin + 0.3× the recording time, at most 20 s. Measured 2026-11-28: a 30 s
/// chunk takes 1.7–3.6 s (turbo / large-v3), and with several chunks in flight the last one waits
/// in the server queue — 13 s for a 30 s chunk has a margin, and a dead tunnel does not block dictation
/// for 40 s (the earlier formula 5 s + 0.5×, ≤ 40 s).
pub fn timeout_for(seconds: f64) -> Duration {
    Duration::from_secs_f64((4.0 + 0.3 * seconds).min(20.0))
}
/// Connection establishment limit (TCP + TLS over the tailnet).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Largest accepted korekto file [bytes]: a regular file, not a FIFO or `/dev/zero`.
const MAX_FILE_BYTES: u64 = 64 * 1024;

#[derive(Deserialize)]
struct KorektoFile {
    url: String,
    token: String,
    #[serde(default)]
    transkrypcja: bool,
}

pub struct RemoteTranscriber {
    endpoint: String,
    token: String,
    down_until: Mutex<Option<Instant>>,
    /// One client for the whole lifetime of the daemon: subsequent chunks ride the same connection
    /// (keep-alive), without a new TCP + TLS over the tailnet on every request (~0.1–0.3 s).
    /// `None` = the client could not be built (then remote transcription is simply off).
    client: Option<reqwest::Client>,
}

impl std::fmt::Debug for RemoteTranscriber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteTranscriber")
            .field("endpoint", &self.endpoint)
            .field("token", &"***")
            .finish()
    }
}

impl RemoteTranscriber {
    pub fn new(base_url: &str, token: &str) -> Self {
        Self {
            endpoint: format!("{}/transkrypcja", base_url.trim_end_matches('/')),
            token: token.to_owned(),
            down_until: Mutex::new(None),
            client: reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .pool_idle_timeout(Duration::from_secs(120))
                .tcp_keepalive(Duration::from_secs(30))
                // the token and the recording do not follow a redirect to another address
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| tracing::warn!("korekto: brak klienta HTTP: {e}"))
                .ok(),
        }
    }

    /// Loads the korekto file. `None` = no file / not a regular file / bad JSON / the address is not
    /// https (http only to loopback: the token and the voice would travel in the clear) / `transkrypcja`
    /// disabled (remote transcription is an add-on, not an error).
    pub fn from_file(path: &Path) -> Option<Self> {
        use std::io::Read;
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            tracing::warn!(path = %path.display(), "korekto: to nie jest zwykły plik ≤ 64 KiB, pomijam");
            return None;
        }
        let mut text = String::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX_FILE_BYTES + 1)
            .read_to_string(&mut text)
            .ok()?;
        Self::from_json(&text)
    }

    pub fn from_json(text: &str) -> Option<Self> {
        let f: KorektoFile = serde_json::from_str(text).ok()?;
        if !f.transkrypcja || f.token.is_empty() {
            return None;
        }
        if let Some(why) = crate::config::http_url_problem(&f.url) {
            tracing::warn!("korekto: adres odrzucony ({why}) — bez rozpoznawania zdalnego");
            return None;
        }
        Some(Self::new(&f.url, &f.token))
    }

    /// `true` when no pause after a previous error is in effect.
    pub fn available(&self) -> bool {
        match *self.down_until.lock().unwrap() {
            Some(t) => Instant::now() >= t,
            None => true,
        }
    }

    fn fail(&self) {
        *self.down_until.lock().unwrap() = Some(Instant::now() + COOLDOWN);
    }

    /// Text from large-v3 or `None` (pause after an error, network, HTTP, bad response).
    pub async fn transcribe(&self, pcm: &[i16]) -> Option<String> {
        if !self.available() {
            return None;
        }
        let client = self.client.as_ref()?;
        let seconds = pcm.len() as f64 / f64::from(crate::audio::TARGET_RATE);
        let wav = crate::audio::wav_bytes(pcm, crate::audio::TARGET_RATE, 1);
        let t0 = Instant::now();
        let res = client
            .post(&self.endpoint)
            .header("Content-Type", "audio/wav")
            .bearer_auth(&self.token)
            .timeout(timeout_for(seconds))
            .body(wav)
            .send()
            .await
            .and_then(|r| r.error_for_status());
        let body = match res {
            // `error_for_status` lets 3xx through
            Ok(r) if !r.status().is_success() => Err(format!("HTTP {}, bez podążania za przekierowaniem", r.status())),
            Ok(r) => r.text().await.map_err(|e| e.to_string()),
            Err(e) => Err(e.without_url().to_string()),
        };
        let parsed = body.and_then(|b| parse_response(&b));
        match parsed {
            Ok(text) => {
                tracing::info!(
                    "rozpoznawanie zdalne (whisper na Macu): {:.1} s dla {:.1} s nagrania",
                    t0.elapsed().as_secs_f64(),
                    seconds
                );
                Some(text)
            }
            Err(e) => {
                tracing::warn!(
                    "rozpoznawanie zdalne: błąd po {:.1} s ({e}) — silnik lokalny, ponowna próba za {} s",
                    t0.elapsed().as_secs_f64(),
                    COOLDOWN.as_secs()
                );
                self.fail();
                None
            }
        }
    }
}

/// `{"tekst": "…"}` → text. The result goes through pasting into the focused window, so we reject
/// control characters (other than whitespace, which we reduce to a space) — like `isprintable()` in Python.
pub fn parse_response(body: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("zły JSON: {e}"))?;
    let text = v
        .get("tekst")
        .and_then(|t| t.as_str())
        .ok_or("brak pola `tekst`")?;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().any(char::is_control) {
        return Err("odpowiedź zawiera znaki sterujące".into());
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn json_requires_flag_url_and_token() {
        let ok = r#"{"url":"https://x.ts.net/korekto/","token":"t","transkrypcja":true}"#;
        let r = RemoteTranscriber::from_json(ok).unwrap();
        assert_eq!(r.endpoint, "https://x.ts.net/korekto/transkrypcja");
        for bad in [
            r#"{"url":"https://x","token":"t"}"#,
            r#"{"url":"https://x","token":"t","transkrypcja":false}"#,
            r#"{"url":"ftp://x","token":"t","transkrypcja":true}"#,
            r#"{"url":"http://korekto.example.ts.net","token":"t","transkrypcja":true}"#,
            r#"{"url":"http://100.64.0.10:8080","token":"t","transkrypcja":true}"#,
            r#"{"url":"http://127.0.0.1@example.com","token":"t","transkrypcja":true}"#,
            r#"{"url":"https://x","token":"","transkrypcja":true}"#,
            "nie json",
        ] {
            assert!(RemoteTranscriber::from_json(bad).is_none(), "{bad}");
        }
        let local = r#"{"url":"http://127.0.0.1:8178","token":"t","transkrypcja":true}"#;
        assert!(RemoteTranscriber::from_json(local).is_some(), "loopback");
    }

    #[test]
    fn debug_hides_token() {
        let r = RemoteTranscriber::new("https://x", "SEKRET");
        assert!(!format!("{r:?}").contains("SEKRET"));
    }

    #[test]
    fn response_parsing_normalizes_and_rejects_controls() {
        assert_eq!(parse_response(r#"{"tekst":" Herdr\n i  KOReader. "}"#).unwrap(), "Herdr i KOReader.");
        assert!(parse_response(r#"{"tekst":"a\u0007b"}"#).is_err());
        assert!(parse_response(r#"{"inne":"x"}"#).is_err());
        assert!(parse_response("<html>502</html>").is_err());
    }

    #[test]
    fn timeout_grows_with_audio_up_to_cap() {
        assert_eq!(timeout_for(0.0), Duration::from_secs(4));
        assert_eq!(timeout_for(10.0), Duration::from_secs(7));
        assert_eq!(timeout_for(30.0), Duration::from_secs(13));
        assert_eq!(timeout_for(500.0), Duration::from_secs(20));
    }

    #[test]
    fn from_file_reads_regular_file_only() {
        let d = std::env::temp_dir().join(format!("diktilo-korekto-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("korekto.json");
        std::fs::write(&f, r#"{"url":"https://x","token":"t","transkrypcja":true}"#).unwrap();
        assert!(RemoteTranscriber::from_file(&f).is_some());
        assert!(RemoteTranscriber::from_file(&d).is_none(), "katalog");
        assert!(RemoteTranscriber::from_file(&d.join("brak.json")).is_none());
        std::fs::remove_dir_all(&d).ok();
    }

    /// A minimal HTTP server: answers `status`/`body` to every request, counts requests and remembers
    /// the `authorization` header.
    async fn mock(status: u16, body: &'static str) -> (String, Arc<AtomicUsize>, Arc<Mutex<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let auth = Arc::new(Mutex::new(String::new()));
        let (h, a) = (hits.clone(), auth.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else { return };
                let (h, a) = (h.clone(), a.clone());
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 1 << 16];
                    let mut got = 0;
                    // we read to the end of the headers and the whole body (Content-Length)
                    loop {
                        let n = s.read(&mut buf[got..]).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        got += n;
                        let text = String::from_utf8_lossy(&buf[..got]).to_string();
                        if let Some(i) = text.find("\r\n\r\n") {
                            let len = text
                                .lines()
                                .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                                .unwrap_or(0);
                            if got >= i + 4 + len {
                                if let Some(l) = text.lines().find(|l| l.to_lowercase().starts_with("authorization:")) {
                                    *a.lock().unwrap() = l.to_string();
                                }
                                break;
                            }
                        }
                    }
                    h.fetch_add(1, Ordering::SeqCst);
                    let resp = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                    let _ = s.shutdown().await;
                });
            }
        });
        (url, hits, auth)
    }

    #[tokio::test]
    async fn success_returns_text_and_sends_bearer() {
        let (url, hits, auth) = mock(200, r#"{"tekst":"Herdr, KOReader i KOPad."}"#).await;
        let r = RemoteTranscriber::new(&url, "TOK");
        let text = r.transcribe(&vec![1000i16; 24_000]).await;
        assert_eq!(text.as_deref(), Some("Herdr, KOReader i KOPad."));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(auth.lock().unwrap().to_lowercase().contains("bearer tok"));
    }

    #[tokio::test]
    async fn failure_starts_cooldown_and_skips_next_call() {
        let (url, hits, _) = mock(502, r#"{"blad":"tunel"}"#).await;
        let r = RemoteTranscriber::new(&url, "TOK");
        assert!(r.available());
        assert!(r.transcribe(&vec![1000i16; 24_000]).await.is_none());
        assert!(!r.available(), "przerwa po błędzie");
        assert!(r.transcribe(&vec![1000i16; 24_000]).await.is_none());
        assert_eq!(hits.load(Ordering::SeqCst), 1, "w przerwie nie pytamy ponownie");
    }

    /// The token and the recording must not reach the address from a redirect.
    #[tokio::test]
    async fn redirect_is_not_followed() {
        let (target, target_hits, _) = mock(200, r#"{"tekst":"z innego adresu"}"#).await;
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 1 << 16];
            let mut got = Vec::new();
            // 1000 samples of WAV follow the headers; read until the client has sent everything
            while !got.windows(4).any(|w| w == b"\r\n\r\n") || got.len() < 2_000 {
                let n = s.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                got.extend_from_slice(&buf[..n]);
            }
            let resp = format!(
                "HTTP/1.1 307 X\r\nLocation: {target}/transkrypcja\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            s.write_all(resp.as_bytes()).await.unwrap();
            let _ = s.shutdown().await;
        });
        let r = RemoteTranscriber::new(&url, "TOK");
        assert!(r.transcribe(&vec![1000i16; 1_000]).await.is_none());
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);
        assert!(!r.available());
    }

    #[tokio::test]
    async fn unreachable_server_is_not_an_error() {
        let r = RemoteTranscriber::new("http://127.0.0.1:1", "TOK");
        assert!(r.transcribe(&vec![1000i16; 24_000]).await.is_none());
        assert!(!r.available());
    }
}
