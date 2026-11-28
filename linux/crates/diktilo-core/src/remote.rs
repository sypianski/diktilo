//! Rozpoznawanie zdalne: large-v3 na Macu przez usługę korekto na VPS (port `zdalne_rozpoznanie()`
//! z `diktilo.py`).
//!
//! Konfiguracja leży w pliku JSON usługi korekto (`korekto_file` w configu, ten sam plik co dla
//! klienta Python): `{"url": "https://…/korekto", "token": "…", "transkrypcja": true}`. Nagranie
//! idzie `POST {url}/transkrypcja` (WAV, `Authorization: Bearer`), odpowiedź to `{"tekst": "…"}`.
//! large-v3 jest w benchmarku dokładniejszy od lokalnego turbo na nazwach własnych i angielskich
//! terminach, więc to PIERWSZY wybór; brak sieci, błąd albo przekroczony czas = `None` i dalej
//! zwykły silnik (lokalny / speaches). Po porażce przez [`COOLDOWN`] nie próbujemy ponownie, żeby
//! dyktowanie offline nie czekało za każdym razem na timeout.
//!
//! Token nigdy nie trafia do logów ani do `Debug`.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;

/// Przerwa po błędzie zdalnego rozpoznawania.
pub const COOLDOWN: Duration = Duration::from_secs(60);
/// Limit czasu: 5 s zapasu + pół czasu nagrania (large-v3 liczy ok. 0,2×), najwyżej 40 s.
pub fn timeout_for(seconds: f64) -> Duration {
    Duration::from_secs_f64((5.0 + 0.5 * seconds).min(40.0))
}
/// Największy akceptowany plik korekto [bajty]: zwykły plik, nie FIFO ani `/dev/zero`.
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
        }
    }

    /// Wczytuje plik korekto. `None` = brak pliku / nie zwykły plik / zły JSON / adres nie jest
    /// http(s) / `transkrypcja` wyłączona (zdalne rozpoznawanie jest dodatkiem, nie błędem).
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
        let url_ok = f.url.starts_with("https://") || f.url.starts_with("http://");
        (f.transkrypcja && url_ok && !f.token.is_empty()).then(|| Self::new(&f.url, &f.token))
    }

    /// `true`, gdy nie trwa przerwa po poprzednim błędzie.
    pub fn available(&self) -> bool {
        match *self.down_until.lock().unwrap() {
            Some(t) => Instant::now() >= t,
            None => true,
        }
    }

    fn fail(&self) {
        *self.down_until.lock().unwrap() = Some(Instant::now() + COOLDOWN);
    }

    /// Tekst z large-v3 albo `None` (przerwa po błędzie, sieć, HTTP, zła odpowiedź).
    pub async fn transcribe(&self, pcm: &[i16]) -> Option<String> {
        if !self.available() {
            return None;
        }
        let seconds = pcm.len() as f64 / f64::from(crate::audio::TARGET_RATE);
        let wav = crate::audio::wav_bytes(pcm, crate::audio::TARGET_RATE, 1);
        let t0 = Instant::now();
        let res = reqwest::Client::new()
            .post(&self.endpoint)
            .header("Content-Type", "audio/wav")
            .bearer_auth(&self.token)
            .timeout(timeout_for(seconds))
            .body(wav)
            .send()
            .await
            .and_then(|r| r.error_for_status());
        let body = match res {
            Ok(r) => r.text().await.map_err(|e| e.to_string()),
            Err(e) => Err(e.without_url().to_string()),
        };
        let parsed = body.and_then(|b| parse_response(&b));
        match parsed {
            Ok(text) => {
                tracing::info!(
                    "rozpoznawanie zdalne (large-v3): {:.1} s dla {:.1} s nagrania",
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

/// `{"tekst": "…"}` → tekst. Wynik trafia przez wklejanie do okna z fokusem, więc odrzucamy
/// znaki sterujące (poza białymi, które sprowadzamy do spacji) — jak `isprintable()` w Pythonie.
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
            r#"{"url":"https://x","token":"","transkrypcja":true}"#,
            "nie json",
        ] {
            assert!(RemoteTranscriber::from_json(bad).is_none(), "{bad}");
        }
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
        assert_eq!(timeout_for(0.0), Duration::from_secs(5));
        assert_eq!(timeout_for(10.0), Duration::from_secs(10));
        assert_eq!(timeout_for(500.0), Duration::from_secs(40));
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

    /// Minimalny serwer HTTP: odpowiada `status`/`body` na każde żądanie, liczy żądania i zapamiętuje
    /// nagłówek `authorization`.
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
                    // czytamy do końca nagłówków i całego ciała (Content-Length)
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

    #[tokio::test]
    async fn unreachable_server_is_not_an_error() {
        let r = RemoteTranscriber::new("http://127.0.0.1:1", "TOK");
        assert!(r.transcribe(&vec![1000i16; 24_000]).await.is_none());
        assert!(!r.available());
    }
}
