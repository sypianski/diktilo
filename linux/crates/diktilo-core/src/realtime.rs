//! Klient realtime speaches (OpenAI Realtime API przez WebSocket) z automatycznym
//! fallbackiem batch — TASK-38. Port `OpenAICompatibleStreamingProvider.swift`.
//!
//! Protokół (zweryfikowany na macOS przeciw speaches, patrz `../macos/CLAUDE.md` §1):
//! - URL: `http(s)://host:port` → `ws(s)://host:port/v1/realtime?model=<model>`;
//!   parametr `model` jest obowiązkowy — bez niego handshake kończy się 403.
//! - Serwer wita `session.created`; klient odpowiada `session.update` z KOMPLETNYM
//!   obiektem `turn_detection` i `create_response: false` (inaczej speaches odpala
//!   turę LLM po każdym commicie i zabija sesję).
//! - Audio: PCM16 LE mono **24 kHz**, base64 w `input_audio_buffer.append`.
//!   Ten moduł NIE resampluje — wywołujący podaje już 24 kHz (resampling: TASK-39).
//! - Brak partiali słownych: serwerowy VAD commituje per wypowiedź i wysyła
//!   `conversation.item.input_audio_transcription.completed`. Puste transkrypty są
//!   przekazywane jako `Committed("")` — potwierdzają końcowy jawny commit.
//!
//! Fallback: [`RealtimeSession`] buforuje całe PCM nagrania. Jeśli streaming zawiedzie
//! na dowolnym etapie (połączenie, błąd serwera, zerwanie, timeout końcowego commitu),
//! [`RealtimeSession::finish`] automatycznie wysyła zebrane audio jako WAV do
//! `/v1/audio/transcriptions` i zwraca tekst z batcha.

use std::collections::HashSet;
use std::time::Duration;

use base64::Engine as _;
use futures_util::stream::{SplitSink, StreamExt};
use futures_util::SinkExt;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::error::{Error, Result};

/// Częstotliwość próbkowania wymagana przez API realtime (i używana w WAV fallbacku).
pub const SAMPLE_RATE: u32 = 24_000;

/// Konfiguracja klienta realtime + fallbacku batch.
#[derive(Clone)]
pub struct RealtimeConfig {
    /// Bazowy URL speaches, np. `http://100.64.0.10:8000` (akceptuje też `ws(s)://`
    /// oraz pełne ścieżki `/v1`, `/v1/audio/transcriptions`, `/v1/realtime`).
    pub speaches_url: String,
    /// Nazwa modelu Whisper, np. `Systran/faster-whisper-small`.
    pub model: String,
    /// Kod języka; `None`, pusty albo `"auto"` = autodetekcja.
    pub language: Option<String>,
    /// Prompt Whispera (`initial_prompt`) z początku słownika (TASK-59.9.1) — tylko batch:
    /// realtime speaches pola `prompt` nie przyjmuje. `None`/pusty = bez pola.
    pub prompt: Option<String>,
    /// Opcjonalny klucz (`speaches_api_key` z configu) — wysyłany jako
    /// `Authorization: Bearer …` w handshake'u WS i w zapytaniu batch; pusty = brak nagłówka.
    /// Maskowany w `Debug`.
    pub api_key: Option<String>,
    /// Limit na handshake WS + `session.created`.
    pub connect_timeout: Duration,
    /// Limit oczekiwania na potwierdzenie końcowego commitu w `finish()`;
    /// po przekroczeniu — fallback batch.
    pub finish_timeout: Duration,
    /// Limit całego zapytania batch.
    pub batch_timeout: Duration,
    /// Silnik lokalny (TASK-48, `engine = "local"`): gdy ustawiony, sesja nie łączy się ze
    /// speaches — podgląd i transkrypcja końcowa idą przez `whisper-server`.
    pub local: Option<std::sync::Arc<crate::local_engine::LocalEngine>>,
    /// `engine = "auto"`: najpierw speaches (gdy osiągalny w [`REACH_TIMEOUT`]), dopiero bez
    /// niego silnik `local`. Przy `false` i ustawionym `local` silnik lokalny jest jedynym.
    pub prefer_remote: bool,
    /// Szczyt próbki, poniżej którego nagranie uznajemy za ciszę (jak `silence_peak` w configu).
    pub silence_peak: u32,
    /// Rozpoznawanie zdalne (large-v3 na Macu): pierwszy wybór, gdy dostępne; błąd = zwykły silnik.
    pub remote: Option<std::sync::Arc<crate::remote::RemoteTranscriber>>,
}

impl RealtimeConfig {
    pub fn new(speaches_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            speaches_url: speaches_url.into(),
            model: model.into(),
            language: None,
            prompt: None,
            api_key: None,
            connect_timeout: Duration::from_secs(10),
            finish_timeout: Duration::from_secs(10),
            batch_timeout: Duration::from_secs(120),
            local: None,
            prefer_remote: false,
            silence_peak: crate::local_engine::DEFAULT_SILENCE_PEAK,
            remote: None,
        }
    }

    fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref().filter(|k| !k.is_empty())
    }

    fn language(&self) -> Option<&str> {
        self.language
            .as_deref()
            .filter(|l| !l.is_empty() && *l != "auto")
    }
}

impl std::fmt::Debug for RealtimeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealtimeConfig")
            .field("speaches_url", &self.speaches_url)
            .field("model", &self.model)
            .field("language", &self.language)
            .field("api_key", &self.api_key().map(|_| "***"))
            .field("connect_timeout", &self.connect_timeout)
            .field("finish_timeout", &self.finish_timeout)
            .field("batch_timeout", &self.batch_timeout)
            .field("local", &self.local.is_some())
            .finish()
    }
}

/// Ile wiadomości (≈ 40–200 ms audio każda) może czekać na wysłanie przez WS. Przepełnienie
/// = sieć nie nadąża / zwis → sesja przechodzi na batch (audio i tak jest w buforze).
pub const SEND_QUEUE_MESSAGES: usize = 128;

/// Zdarzenia dla UI (podgląd na żywo), odpowiednik `StreamingTranscriptionEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptionEvent {
    SessionStarted,
    /// Zatwierdzona wypowiedź (może być pusta).
    Committed(String),
    /// Streaming zawiódł — `finish()` przejdzie na batch.
    Error(String),
}

/// Skąd pochodzi końcowy tekst.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptSource {
    Realtime,
    Batch,
    /// Lokalny `whisper-server` (TASK-48).
    Local,
    /// large-v3 na Macu przez usługę korekto (`remote.rs`).
    Remote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
    pub source: TranscriptSource,
}

// ---------------------------------------------------------------------------
// Czyste funkcje protokołu (testowane jednostkowo)
// ---------------------------------------------------------------------------

/// Rozbija URL na (schemat, authority, ścieżka) — bez zależności od crate `url`.
fn split_url(endpoint: &str) -> Result<(&str, &str, &str)> {
    let (scheme, rest) = endpoint
        .split_once("://")
        .ok_or_else(|| Error::Config(format!("niepoprawny URL: {endpoint}")))?;
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if authority.is_empty() {
        return Err(Error::Config(format!("brak hosta w URL: {endpoint}")));
    }
    Ok((scheme, authority, path))
}

/// Ile czekamy na połączenie TCP z serwerem, zanim uznamy go za nieosiągalny (`engine = "auto"`).
/// Krótko: pakiety zrzucane przez regułę sieci nie dają odmowy, tylko ciszę, a pełny timeout
/// uścisku dłoni (10 s) zjadłby całe nagranie.
pub const REACH_TIMEOUT: Duration = Duration::from_millis(1500);

/// Czy serwer z `speaches_url` odpowiada na TCP (host:port z adresu; domyślnie 443/80).
pub async fn remote_reachable(config: &RealtimeConfig) -> bool {
    let Ok((scheme, authority, _)) = split_url(&config.speaches_url) else {
        return false;
    };
    let default_port = if matches!(scheme, "https" | "wss") { 443 } else { 80 };
    let addr = if authority.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) {
        authority.to_owned()
    } else {
        format!("{authority}:{default_port}")
    };
    matches!(
        tokio::time::timeout(REACH_TIMEOUT, tokio::net::TcpStream::connect(addr)).await,
        Ok(Ok(_))
    )
}

/// Ścieżka bazowa API (`…/v1`) wyprowadzona z dowolnego wariantu endpointu.
fn api_base_path(path: &str) -> String {
    let mut p = path.trim_end_matches('/').to_string();
    for suffix in ["/audio/transcriptions", "/realtime"] {
        if let Some(stripped) = p.strip_suffix(suffix) {
            p = stripped.to_string();
        }
    }
    if p.is_empty() {
        "/v1".into()
    } else {
        p
    }
}

/// `http(s)://host:port[/v1[/audio/transcriptions]]` → `ws(s)://host:port/v1/realtime?model=<model>`.
/// Parametr `model` jest zawsze dodawany (bez niego speaches odrzuca handshake 403).
pub fn realtime_url(endpoint: &str, model: &str) -> Result<String> {
    let (scheme, authority, path) = split_url(endpoint.trim())?;
    let ws_scheme = match scheme {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        other => {
            return Err(Error::Config(format!(
                "nieobsługiwany schemat URL: {other}"
            )))
        }
    };
    Ok(format!(
        "{ws_scheme}://{authority}{}/realtime?model={}",
        api_base_path(path),
        encode_query(model)
    ))
}

/// URL fallbacku batch: `http(s)://host:port/v1/audio/transcriptions`.
pub fn batch_url(endpoint: &str) -> Result<String> {
    let (scheme, authority, path) = split_url(endpoint.trim())?;
    let http_scheme = match scheme {
        "https" | "wss" => "https",
        "http" | "ws" => "http",
        other => {
            return Err(Error::Config(format!(
                "nieobsługiwany schemat URL: {other}"
            )))
        }
    };
    Ok(format!(
        "{http_scheme}://{authority}{}/audio/transcriptions",
        api_base_path(path)
    ))
}

/// Minimalne percent-encoding wartości query (nazwy modeli mają `/`, `.`, `-`).
fn encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Wiadomość `session.update` — pola `turn_detection` 1:1 ze Swifta. Obiekt musi być
/// kompletny (schemat serwera wymaga wszystkich pól); `prefix_padding_ms` daje na
/// speaches niegroźne ostrzeżenie „not supported”, ale jest potrzebne do walidacji.
pub fn session_update(model: &str, language: Option<&str>) -> Value {
    let mut transcription = json!({ "model": model });
    if let Some(lang) = language.filter(|l| !l.is_empty() && *l != "auto") {
        transcription["language"] = json!(lang);
    }
    json!({
        "type": "session.update",
        "session": {
            "input_audio_transcription": transcription,
            "turn_detection": {
                "type": "server_vad",
                "threshold": 0.5,
                "prefix_padding_ms": 300,
                "silence_duration_ms": 550,
                "create_response": false,
            },
        },
    })
}

/// `input_audio_buffer.append` z PCM16 LE (24 kHz mono) zakodowanym w base64.
pub fn append_message(pcm: &[i16]) -> Value {
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    json!({
        "type": "input_audio_buffer.append",
        "audio": base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// Zdarzenie serwera istotne dla klienta (reszta jest ignorowana).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    SessionCreated,
    /// `input_audio_buffer.committed` — serwer zatwierdził bufor (VAD lub jawny commit).
    BufferCommitted {
        item_id: Option<String>,
    },
    /// `conversation.item.input_audio_transcription.completed`.
    Completed {
        item_id: Option<String>,
        transcript: String,
    },
    /// Błąd „buffer too small/empty”: jawny commit ścigał się z auto-commitem VAD,
    /// wszystko już przepisane — traktujemy jak potwierdzenie z pustym tekstem.
    BufferEmpty,
    Error(String),
}

/// Parsuje wiadomość tekstową serwera. `None` = zdarzenie bez znaczenia
/// (`session.updated`, `speech_started/stopped`, `conversation.item.created`,
/// ostrzeżenia „is not supported”).
pub fn parse_server_message(text: &str) -> Option<ServerEvent> {
    let v: Value = serde_json::from_str(text).ok()?;
    let item_id = || v.get("item_id").and_then(Value::as_str).map(str::to_owned);
    match v.get("type")?.as_str()? {
        "session.created" => Some(ServerEvent::SessionCreated),
        "input_audio_buffer.committed" => Some(ServerEvent::BufferCommitted { item_id: item_id() }),
        "conversation.item.input_audio_transcription.completed" => Some(ServerEvent::Completed {
            item_id: item_id(),
            transcript: v
                .get("transcript")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
        }),
        "error" => {
            let msg = v
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("Realtime server error");
            if msg.contains("is not supported") {
                tracing::info!("ignoruję ostrzeżenie o nieobsługiwanym polu: {msg}");
                None
            } else if msg.contains("buffer too small") || msg.contains("buffer is empty") {
                Some(ServerEvent::BufferEmpty)
            } else {
                Some(ServerEvent::Error(msg.to_owned()))
            }
        }
        _ => None,
    }
}

/// WAV (RIFF, PCM16 LE, mono) z próbek — do fallbacku batch.
pub fn encode_wav(pcm: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_len = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // rozmiar chunku fmt
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bity na próbkę
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------------------
// Batch
// ---------------------------------------------------------------------------

/// Błąd odpowiedzi HTTP innej niż 2xx. Przekierowanie (3xx) ma osobny komunikat: klienci API
/// (speaches, LLM, lokalny serwer) nie podążają za przekierowaniami, żeby klucz API nie
/// trafił pod inny adres (F2, TASK-57).
pub(crate) fn http_status_error(url: &str, status: reqwest::StatusCode, body: &str) -> Error {
    if status.is_redirection() {
        return Error::Http(format!(
            "{url}: serwer odpowiedział przekierowaniem (HTTP {status}) — diktilo nie podąża za \
             przekierowaniami (klucz API); wpisz w configu adres docelowy"
        ));
    }
    Error::Http(format!("{url}: HTTP {status}: {body}"))
}

/// Transkrypcja batch: POST multipart (WAV 24 kHz mono + `model` [+ `language`])
/// do `/v1/audio/transcriptions`; zwraca pole `text` odpowiedzi JSON.
pub async fn transcribe_batch(config: &RealtimeConfig, pcm: &[i16]) -> Result<String> {
    let url = batch_url(&config.speaches_url)?;
    let file = reqwest::multipart::Part::bytes(encode_wav(pcm, SAMPLE_RATE))
        .file_name("audio.wav")
        .mime_str("audio/wav")
        .map_err(|e| Error::Http(e.to_string()))?;
    let mut form = reqwest::multipart::Form::new()
        .part("file", file)
        .text("model", config.model.clone())
        .text("response_format", "json");
    if let Some(lang) = config.language() {
        form = form.text("language", lang.to_owned());
    }
    if let Some(prompt) = config.prompt.as_deref().filter(|p| !p.is_empty()) {
        form = form.text("prompt", prompt.to_owned());
    }
    let client = reqwest::Client::builder()
        .timeout(config.batch_timeout)
        // F2 (TASK-57): pojedynczy endpoint z kluczem API — bez podążania za przekierowaniami
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| Error::Http(e.to_string()))?;
    let mut req = client.post(&url).multipart(form);
    if let Some(key) = config.api_key() {
        req = req.bearer_auth(key);
    }
    let resp = req.send().await.map_err(|e| Error::Http(e.to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(http_status_error(&url, status, &body));
    }
    let v: Value = resp.json().await.map_err(|e| Error::Http(e.to_string()))?;
    v.get("text")
        .and_then(Value::as_str)
        .map(|t| t.trim().to_owned())
        .ok_or_else(|| Error::Http(format!("brak pola `text` w odpowiedzi: {v}")))
}

/// Czy pusty wynik realtime trzeba powtórzyć batchem: speaches potrafi zwrócić pusty tekst
/// (jego VAD sam komituje wypowiedzi w trakcie, a końcowy commit trafia w pusty bufor), choć
/// nagranie zawiera mowę. Prawdziwa cisza (poniżej `silence_peak`) zostaje pusta.
pub fn realtime_empty_but_audible(t: &Transcript, pcm: &[i16], silence_peak: u32) -> bool {
    t.source == TranscriptSource::Realtime
        && t.text.trim().is_empty()
        && !crate::local_engine::is_silent(pcm, SAMPLE_RATE, silence_peak)
}

/// Ponowna transkrypcja całego nagrania po pustym wyniku realtime: batch speaches, a przy
/// `engine = "auto"` także silnik lokalny.
pub async fn transcribe_fallback(config: &RealtimeConfig, pcm: &[i16]) -> Result<Transcript> {
    batch_or_local(config, pcm).await
}

/// Batch na speaches; gdy zawiedzie, a jest silnik lokalny (`engine = "auto"`) — lokalnie.
async fn batch_or_local(config: &RealtimeConfig, pcm: &[i16]) -> Result<Transcript> {
    match transcribe_batch(config, pcm).await {
        Ok(text) => Ok(Transcript {
            text,
            source: TranscriptSource::Batch,
        }),
        Err(e) => match &config.local {
            Some(engine) if config.prefer_remote => {
                tracing::warn!("batch speaches nie wyszedł ({e}) — silnik lokalny");
                Ok(Transcript {
                    text: engine.transcribe(pcm).await?,
                    source: TranscriptSource::Local,
                })
            }
            _ => Err(e),
        },
    }
}

/// Transkrypcja całego nagrania bez streamingu: silnik lokalny (gdy `config.local`)
/// albo batch speaches. Używane, gdy sesja nie powstała (np. padło zadanie łączenia).
pub async fn transcribe_final(config: &RealtimeConfig, pcm: &[i16]) -> Result<Transcript> {
    if let Some(engine) = &config.local {
        if !(config.prefer_remote && remote_reachable(config).await) {
            return Ok(Transcript {
                text: engine.transcribe(pcm).await?,
                source: TranscriptSource::Local,
            });
        }
    }
    batch_or_local(config, pcm).await
}

// ---------------------------------------------------------------------------
// Sesja realtime
// ---------------------------------------------------------------------------

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Wewnętrzne zdarzenie z wątku czytającego.
enum Incoming {
    Event(ServerEvent),
    Closed(String),
}

/// Połączenie WS. Wysyłką zajmuje się osobny task (`writer`) z ograniczoną kolejką `out`,
/// więc `send_audio` nigdy nie czeka na sieć (TASK-45/A3): zwis Tailscale/Wi-Fi nie może
/// zamrozić pętli demona. Błąd wysyłki writer zgłasza jako `Incoming::Closed`.
struct Stream {
    out: mpsc::Sender<Message>,
    rx: mpsc::UnboundedReceiver<Incoming>,
    reader: JoinHandle<()>,
    writer: JoinHandle<()>,
}

impl Stream {
    fn abort(self) {
        self.reader.abort();
        self.writer.abort();
    }
}

/// Task wysyłający: kolejka → `sink.send`. Kończy się po wysłaniu `Close`, zamknięciu
/// kolejki albo błędzie (zgłoszonym przez `events`).
async fn write_loop(
    mut sink: SplitSink<WsStream, Message>,
    mut out: mpsc::Receiver<Message>,
    events: mpsc::UnboundedSender<Incoming>,
) {
    while let Some(msg) = out.recv().await {
        let is_close = matches!(msg, Message::Close(_));
        if let Err(e) = sink.send(msg).await {
            let _ = events.send(Incoming::Closed(format!("wysyłka: {e}")));
            return;
        }
        if is_close {
            return;
        }
    }
}

/// Jedno nagranie: streaming do speaches + bufor PCM na fallback batch.
///
/// Typowe użycie:
/// ```no_run
/// # async fn demo() -> diktilo_core::error::Result<()> {
/// use diktilo_core::realtime::{RealtimeConfig, RealtimeSession};
/// let cfg = RealtimeConfig::new("http://100.64.0.10:8000", "Systran/faster-whisper-small");
/// let mut s = RealtimeSession::start(cfg).await; // nie zawodzi — w razie błędu tryb batch
/// s.send_audio(&[0i16; 2400]).await;            // PCM16 mono 24 kHz
/// let _live = s.poll_events();                  // podgląd na żywo (opcjonalnie)
/// let t = s.finish().await?;                     // realtime albo automatyczny batch
/// println!("{} ({:?})", t.text, t.source);
/// # Ok(()) }
/// ```
pub struct RealtimeSession {
    config: RealtimeConfig,
    pcm: Vec<i16>,
    stream: Option<Stream>,
    /// Powód porzucenia streamingu (wtedy `finish()` robi batch).
    failure: Option<String>,
    texts: Vec<String>,
    /// Zatwierdzone przez serwer, a jeszcze nieprzepisane item_id.
    pending_items: HashSet<String>,
    /// Czy serwer w ogóle wysyła `input_audio_buffer.committed`.
    saw_buffer_committed: bool,
    events: Vec<TranscriptionEvent>,
    /// Tryb lokalny (TASK-48): podgląd „ostatnie ~28 s co chwilę” + `whisper-server`.
    local: Option<crate::local_engine::LocalPreview>,
}

impl RealtimeSession {
    /// Łączy się ze speaches; przy błędzie zwraca sesję w trybie batch-only
    /// (audio i tak jest buforowane, `finish()` użyje fallbacku).
    /// Z `config.local` — sesja lokalna: bez połączenia, start `whisper-server` w tle
    /// (model ładuje się, gdy użytkownik mówi).
    pub async fn start(config: RealtimeConfig) -> Self {
        let use_local = match &config.local {
            Some(_) if config.prefer_remote => !remote_reachable(&config).await,
            Some(_) => true,
            None => false,
        };
        if let (true, Some(engine)) = (use_local, config.local.clone()) {
            if config.prefer_remote {
                tracing::warn!("speaches nieosiągalny — silnik lokalny");
            }
            if let Err(e) = engine.ensure_started() {
                // `finish()` spróbuje ponownie i zwróci błąd z podpowiedzią
                tracing::warn!("silnik lokalny: {e}");
            }
            let mut s = Self::offline(config);
            s.local = Some(crate::local_engine::LocalPreview::new(engine));
            return s;
        }
        match Self::connect(config.clone()).await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("realtime niedostępny, będzie fallback batch: {e}");
                let mut s = Self::offline(config);
                s.fail(e.to_string());
                s
            }
        }
    }

    /// Ścisłe połączenie: błąd handshake'u/`session.created` zwracany jako `Err`.
    pub async fn connect(config: RealtimeConfig) -> Result<Self> {
        if config.model.trim().is_empty() {
            return Err(Error::Config(
                "pusty model — speaches odrzuci handshake (403)".into(),
            ));
        }
        let url = realtime_url(&config.speaches_url, &config.model)?;
        Self::connect_url(&url, config).await
    }

    /// Łączy z podanym gotowym URL WebSocket (bez dopisywania `?model=`).
    /// Głównie do testów i diagnostyki; normalnie używaj [`Self::connect`].
    pub async fn connect_url(ws_url: &str, config: RealtimeConfig) -> Result<Self> {
        let mut request = ws_url
            .into_client_request()
            .map_err(|e| Error::Realtime(format!("niepoprawny URL {ws_url}: {e}")))?;
        if let Some(key) = config.api_key() {
            let value = HeaderValue::from_str(&format!("Bearer {key}"))
                .map_err(|e| Error::Config(format!("niepoprawny api_key: {e}")))?;
            request.headers_mut().insert("Authorization", value);
        }
        let timeout = config.connect_timeout;
        let handshake = async {
            let (ws, _) = tokio_tungstenite::connect_async(request)
                .await
                .map_err(|e| Error::Realtime(describe_ws_error(e)))?;
            let (mut sink, mut source) = ws.split();
            // Handshake protokołu: serwer wita `session.created`.
            loop {
                match source.next().await {
                    Some(Ok(Message::Text(t))) => match parse_server_message(&t) {
                        Some(ServerEvent::SessionCreated) => break,
                        Some(ServerEvent::Error(m)) => return Err(Error::Realtime(m)),
                        _ => {
                            return Err(Error::Realtime(
                                "oczekiwano session.created od serwera".into(),
                            ))
                        }
                    },
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(other)) => {
                        return Err(Error::Realtime(format!(
                            "oczekiwano session.created, przyszło: {other:?}"
                        )))
                    }
                    Some(Err(e)) => return Err(Error::Realtime(e.to_string())),
                    None => {
                        return Err(Error::Realtime("połączenie zamknięte w handshake'u".into()))
                    }
                }
            }
            let update = session_update(&config.model, config.language());
            sink.send(Message::Text(update.to_string()))
                .await
                .map_err(|e| Error::Realtime(e.to_string()))?;
            Ok((sink, source))
        };
        let (sink, mut source) = tokio::time::timeout(timeout, handshake)
            .await
            .map_err(|_| Error::Realtime(format!("timeout handshake'u ({timeout:?})")))??;

        let (tx, rx) = mpsc::unbounded_channel();
        let tx_w = tx.clone();
        let reader = tokio::spawn(async move {
            while let Some(msg) = source.next().await {
                let text = match msg {
                    Ok(Message::Text(t)) => t,
                    Ok(Message::Binary(b)) => match String::from_utf8(b) {
                        Ok(t) => t,
                        Err(_) => continue,
                    },
                    Ok(Message::Close(frame)) => {
                        let _ = tx.send(Incoming::Closed(format!(
                            "serwer zamknął połączenie: {frame:?}"
                        )));
                        return;
                    }
                    Ok(_) => continue,
                    Err(e) => {
                        let _ = tx.send(Incoming::Closed(e.to_string()));
                        return;
                    }
                };
                if let Some(ev) = parse_server_message(&text) {
                    if tx.send(Incoming::Event(ev)).is_err() {
                        return;
                    }
                }
            }
            let _ = tx.send(Incoming::Closed("połączenie zerwane".into()));
        });

        let (out, out_rx) = mpsc::channel(SEND_QUEUE_MESSAGES);
        let writer = tokio::spawn(write_loop(sink, out_rx, tx_w));
        let mut s = Self::offline(config);
        s.stream = Some(Stream {
            out,
            rx,
            reader,
            writer,
        });
        s.events.push(TranscriptionEvent::SessionStarted);
        Ok(s)
    }

    fn offline(config: RealtimeConfig) -> Self {
        Self {
            config,
            pcm: Vec::new(),
            stream: None,
            failure: None,
            texts: Vec::new(),
            pending_items: HashSet::new(),
            saw_buffer_committed: false,
            events: Vec::new(),
            local: None,
        }
    }

    /// Czy streaming jest nadal aktywny (fałsz = `finish()` zrobi batch).
    pub fn is_streaming(&self) -> bool {
        self.stream.is_some()
    }

    /// Powód przejścia w tryb batch, jeśli nastąpiło.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Wysyła fragment audio. **Wymaga PCM16 mono 24 kHz** (resampling to TASK-39).
    /// Nigdy nie zawodzi i **nigdy nie czeka na sieć**: wiadomość trafia do ograniczonej
    /// kolejki taska wysyłającego; pełna kolejka (sieć nie nadąża / zwis) albo zamknięty
    /// writer przełącza sesję w tryb batch. Próbki zawsze trafiają do bufora fallbacku.
    pub async fn send_audio(&mut self, pcm: &[i16]) {
        self.pcm.extend_from_slice(pcm);
        if pcm.is_empty() {
            return;
        }
        if let Some(stream) = self.stream.as_mut() {
            let msg = Message::Text(append_message(pcm).to_string());
            match stream.out.try_send(msg) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => self.fail(format!(
                    "wysyłka audio: kolejka pełna ({SEND_QUEUE_MESSAGES} wiadomości) — sieć nie nadąża"
                )),
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.fail("wysyłka audio: połączenie zamknięte".into())
                }
            }
        }
    }

    /// Nieblokująco odbiera zdarzenia serwera i zwraca nowe zdarzenia dla UI.
    pub fn poll_events(&mut self) -> Vec<TranscriptionEvent> {
        if let Some(preview) = self.local.as_mut() {
            preview.poll(&self.pcm);
        }
        while let Some(incoming) = self.stream.as_mut().and_then(|s| s.rx.try_recv().ok()) {
            if let Err(e) = self.handle(incoming) {
                self.fail(e.to_string());
            }
        }
        std::mem::take(&mut self.events)
    }

    /// Tekst zatwierdzonych dotąd wypowiedzi (podgląd na żywo).
    pub fn live_text(&self) -> String {
        if let Some(preview) = &self.local {
            return preview.text().to_owned();
        }
        join_texts(&self.texts)
    }

    /// Kończy nagranie: jawny commit, czekanie na ostatnie transkrypty i zwrot tekstu.
    /// Przy dowolnym błędzie streamingu (wcześniej lub teraz) albo przekroczeniu
    /// `finish_timeout` — automatyczny fallback batch na zbuforowanym audio.
    pub async fn finish(mut self) -> Result<Transcript> {
        if let Some(mut preview) = self.local.take() {
            preview.abort(); // serwer liczy jedno zapytanie naraz — finał ma pierwszeństwo
            return Ok(Transcript {
                text: preview.engine().transcribe(&self.pcm).await?,
                source: TranscriptSource::Local,
            });
        }
        if self.stream.is_some() {
            let timeout = self.config.finish_timeout;
            match tokio::time::timeout(timeout, self.finish_realtime()).await {
                Ok(Ok(text)) => {
                    self.close().await;
                    return Ok(Transcript {
                        text,
                        source: TranscriptSource::Realtime,
                    });
                }
                Ok(Err(e)) => self.fail(e.to_string()),
                Err(_) => self.fail(format!("timeout końcowego commitu ({timeout:?})")),
            }
        }
        tracing::warn!(
            "fallback batch ({} próbek): {}",
            self.pcm.len(),
            self.failure.as_deref().unwrap_or("?")
        );
        if self.pcm.is_empty() {
            return Ok(Transcript {
                text: String::new(),
                source: TranscriptSource::Batch,
            });
        }
        batch_or_local(&self.config, &self.pcm).await
    }

    async fn finish_realtime(&mut self) -> Result<String> {
        // Zdarzenia sprzed commitu (np. wypowiedzi z VAD) — rozlicz najpierw.
        while let Some(incoming) = self.stream.as_mut().and_then(|s| s.rx.try_recv().ok()) {
            self.handle(incoming)?;
        }
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| Error::Realtime("brak połączenia".into()))?;
        let commit = json!({ "type": "input_audio_buffer.commit" }).to_string();
        // przez kolejkę writera (kolejność po audio); czekanie ograniczone `finish_timeout`
        stream
            .out
            .send(Message::Text(commit))
            .await
            .map_err(|_| Error::Realtime("commit: połączenie zamknięte".into()))?;

        // Koniec, gdy nasz commit jest potwierdzony (`input_audio_buffer.committed`
        // albo „buffer empty”) i wszystkie zatwierdzone elementy mają transkrypt.
        // Jeśli serwer nie wysyła `input_audio_buffer.committed`, potwierdzeniem jest
        // pierwszy `completed` po commicie.
        let mut commit_acked = false;
        let mut completed_after_commit = false;
        loop {
            let incoming = self
                .stream
                .as_mut()
                .ok_or_else(|| Error::Realtime("brak połączenia".into()))?
                .rx
                .recv()
                .await
                .unwrap_or_else(|| Incoming::Closed("kanał zamknięty".into()));
            match &incoming {
                Incoming::Event(ServerEvent::BufferCommitted { .. }) => commit_acked = true,
                Incoming::Event(ServerEvent::BufferEmpty) => {
                    commit_acked = true;
                    completed_after_commit = true;
                }
                Incoming::Event(ServerEvent::Completed { .. }) => completed_after_commit = true,
                _ => {}
            }
            self.handle(incoming)?;
            let acked = commit_acked || !self.saw_buffer_committed;
            if acked && completed_after_commit && self.pending_items.is_empty() {
                return Ok(join_texts(&self.texts));
            }
        }
    }

    fn handle(&mut self, incoming: Incoming) -> Result<()> {
        match incoming {
            Incoming::Closed(reason) => Err(Error::Realtime(reason)),
            Incoming::Event(ev) => match ev {
                ServerEvent::SessionCreated => Ok(()),
                ServerEvent::BufferCommitted { item_id } => {
                    self.saw_buffer_committed = true;
                    if let Some(id) = item_id {
                        self.pending_items.insert(id);
                    }
                    Ok(())
                }
                ServerEvent::Completed {
                    item_id,
                    transcript,
                } => {
                    if let Some(id) = item_id {
                        self.pending_items.remove(&id);
                    }
                    let t = transcript.trim().to_owned();
                    if !t.is_empty() {
                        self.texts.push(t);
                    }
                    self.events.push(TranscriptionEvent::Committed(transcript));
                    Ok(())
                }
                ServerEvent::BufferEmpty => {
                    self.events
                        .push(TranscriptionEvent::Committed(String::new()));
                    Ok(())
                }
                ServerEvent::Error(m) => Err(Error::Realtime(format!("błąd serwera: {m}"))),
            },
        }
    }

    /// Porzuca streaming (od teraz tylko batch).
    fn fail(&mut self, reason: String) {
        tracing::warn!("streaming porzucony: {reason}");
        if let Some(s) = self.stream.take() {
            s.abort();
        }
        self.events.push(TranscriptionEvent::Error(reason.clone()));
        self.failure.get_or_insert(reason);
    }

    async fn close(&mut self) {
        if let Some(s) = self.stream.take() {
            // writer wyśle `Close` po reszcie kolejki i sam się zakończy
            let _ = s.out.try_send(Message::Close(None));
            s.reader.abort();
        }
    }
}

impl Drop for RealtimeSession {
    fn drop(&mut self) {
        if let Some(s) = self.stream.take() {
            s.abort();
        }
    }
}

fn join_texts(texts: &[String]) -> String {
    texts.join(" ")
}

fn describe_ws_error(e: tokio_tungstenite::tungstenite::Error) -> String {
    use tokio_tungstenite::tungstenite::Error as WsError;
    match e {
        WsError::Http(resp) => {
            let status = resp.status();
            let hint = if status.as_u16() == 403 {
                " (brak/niepoprawny ?model= w URL?)"
            } else {
                ""
            };
            format!("handshake odrzucony: HTTP {status}{hint}")
        }
        other => format!("połączenie WebSocket: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realtime_url_variants() {
        let m = "Systran/faster-whisper-small";
        let want = "ws://100.64.0.10:8000/v1/realtime?model=Systran/faster-whisper-small";
        for base in [
            "http://100.64.0.10:8000",
            "http://100.64.0.10:8000/",
            "http://100.64.0.10:8000/v1",
            "http://100.64.0.10:8000/v1/audio/transcriptions",
            "ws://100.64.0.10:8000/v1/realtime",
        ] {
            assert_eq!(realtime_url(base, m).unwrap(), want, "{base}");
        }
        assert_eq!(
            realtime_url("https://ex.org/api/v1", "a b").unwrap(),
            "wss://ex.org/api/v1/realtime?model=a%20b"
        );
        assert!(realtime_url("ftp://x", m).is_err());
        assert!(realtime_url("nie-url", m).is_err());
    }

    #[test]
    fn batch_url_variants() {
        assert_eq!(
            batch_url("http://h:8000").unwrap(),
            "http://h:8000/v1/audio/transcriptions"
        );
        assert_eq!(
            batch_url("wss://h/v1/realtime").unwrap(),
            "https://h/v1/audio/transcriptions"
        );
    }

    #[test]
    fn session_update_has_full_turn_detection() {
        let v = session_update("m", Some("pl"));
        assert_eq!(v["type"], "session.update");
        assert_eq!(v["session"]["input_audio_transcription"]["model"], "m");
        assert_eq!(v["session"]["input_audio_transcription"]["language"], "pl");
        let td = &v["session"]["turn_detection"];
        assert_eq!(td["type"], "server_vad");
        assert_eq!(td["threshold"], 0.5);
        assert_eq!(td["prefix_padding_ms"], 300);
        assert_eq!(td["silence_duration_ms"], 550);
        assert_eq!(td["create_response"], false);
        assert!(
            session_update("m", Some("auto"))["session"]["input_audio_transcription"]
                .get("language")
                .is_none()
        );
    }

    #[test]
    fn append_is_base64_pcm16_le() {
        let v = append_message(&[1, -2]);
        let raw = base64::engine::general_purpose::STANDARD
            .decode(v["audio"].as_str().unwrap())
            .unwrap();
        assert_eq!(raw, vec![1, 0, 0xFE, 0xFF]);
    }

    #[test]
    fn parse_messages() {
        let c = r#"{"type":"conversation.item.input_audio_transcription.completed","item_id":"i1","transcript":"ala"}"#;
        assert_eq!(
            parse_server_message(c),
            Some(ServerEvent::Completed {
                item_id: Some("i1".into()),
                transcript: "ala".into()
            })
        );
        let empty = r#"{"type":"conversation.item.input_audio_transcription.completed"}"#;
        assert!(matches!(
            parse_server_message(empty),
            Some(ServerEvent::Completed { transcript, .. }) if transcript.is_empty()
        ));
        let warn = r#"{"type":"error","error":{"message":"prefix_padding_ms is not supported"}}"#;
        assert_eq!(parse_server_message(warn), None);
        let small = r#"{"type":"error","error":{"message":"buffer too small"}}"#;
        assert_eq!(parse_server_message(small), Some(ServerEvent::BufferEmpty));
        let err = r#"{"type":"error","error":{"message":"boom"}}"#;
        assert_eq!(
            parse_server_message(err),
            Some(ServerEvent::Error("boom".into()))
        );
        assert_eq!(parse_server_message(r#"{"type":"session.updated"}"#), None);
        assert_eq!(parse_server_message("nie json"), None);
    }

    #[test]
    fn wav_header() {
        let w = encode_wav(&[0, 1, 2], SAMPLE_RATE);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 24_000);
        assert_eq!(u16::from_le_bytes(w[22..24].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), 6);
        assert_eq!(w.len(), 44 + 6);
    }

    #[test]
    fn realtime_url_keeps_path_prefix_of_a_proxied_server() {
        // speaches za `tailscale serve` pod /speaches (port 443): prefiks musi przetrwać
        let base = "https://vps.example.ts.net/speaches/v1";
        assert_eq!(
            realtime_url(base, "m").unwrap(),
            "wss://vps.example.ts.net/speaches/v1/realtime?model=m"
        );
        assert_eq!(
            batch_url(base).unwrap(),
            "https://vps.example.ts.net/speaches/v1/audio/transcriptions"
        );
    }

    #[tokio::test]
    async fn remote_reachable_probes_tcp() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = RealtimeConfig::new(format!("http://{}", listener.local_addr().unwrap()), "m");
        assert!(remote_reachable(&up).await);
        drop(listener);
        assert!(!remote_reachable(&up).await, "port zamknięty");
        assert!(!remote_reachable(&RealtimeConfig::new("bez-schematu", "m")).await);
    }

    #[tokio::test]
    async fn auto_uses_local_engine_only_when_remote_is_down() {
        let local = crate::local_engine::LocalEngine::from_config(&crate::config::Config {
            local_server_path: "/nie/ma/takiego-serwera".into(),
            ..Default::default()
        });
        let down = || {
            let mut c = RealtimeConfig::new("http://127.0.0.1:1", "m");
            c.local = Some(local.clone());
            c.prefer_remote = true;
            c
        };
        // speaches nieosiągalny → sesja lokalna (podgląd lokalny), bez czekania na uścisk dłoni
        let t = std::time::Instant::now();
        let s = RealtimeSession::start(down()).await;
        assert!(s.local.is_some() && s.stream.is_none());
        assert!(t.elapsed() < Duration::from_secs(5));

        // speaches osiągalny → zwykła ścieżka (nie lokalna), nawet gdy silnik lokalny jest
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut up = down();
        up.speaches_url = format!("http://{}", listener.local_addr().unwrap());
        let s = RealtimeSession::start(up).await;
        assert!(s.local.is_none(), "przy osiągalnym serwerze nie startujemy lokalnego podglądu");
    }

    #[test]
    fn empty_realtime_result_is_retried_only_when_audio_is_audible() {
        let t = |text: &str, source| Transcript {
            text: text.into(),
            source,
        };
        let speech: Vec<i16> = (0..SAMPLE_RATE as usize * 2).map(|i| ((i % 100) as i16 - 50) * 100).collect();
        let silence = vec![0i16; SAMPLE_RATE as usize * 2];
        let short = vec![5000i16; 100];
        let peak = crate::local_engine::DEFAULT_SILENCE_PEAK;
        // pusty realtime + sygnał → batch
        assert!(realtime_empty_but_audible(&t("  ", TranscriptSource::Realtime), &speech, peak));
        // cisza i zbyt krótkie nagranie → zostaje puste
        assert!(!realtime_empty_but_audible(&t("", TranscriptSource::Realtime), &silence, peak));
        assert!(!realtime_empty_but_audible(&t("", TranscriptSource::Realtime), &short, peak));
        // niepusty tekst albo inne źródło → bez powtórki
        assert!(!realtime_empty_but_audible(&t("ala", TranscriptSource::Realtime), &speech, peak));
        assert!(!realtime_empty_but_audible(&t("", TranscriptSource::Batch), &speech, peak));
        assert!(!realtime_empty_but_audible(&t("", TranscriptSource::Local), &speech, peak));
    }
}
