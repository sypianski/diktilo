//! speaches realtime client (OpenAI Realtime API over WebSocket) with an automatic
//! batch fallback — TASK-38. A port of `OpenAICompatibleStreamingProvider.swift`.
//!
//! Protocol (verified on macOS against speaches, see `../macos/CLAUDE.md` §1):
//! - URL: `http(s)://host:port` → `ws(s)://host:port/v1/realtime?model=<model>`;
//!   the `model` parameter is mandatory — without it the handshake ends with 403.
//! - The server greets with `session.created`; the client answers `session.update` with a COMPLETE
//!   `turn_detection` object and `create_response: false` (otherwise speaches fires
//!   an LLM turn after every commit and kills the session).
//! - Audio: PCM16 LE mono **24 kHz**, base64 in `input_audio_buffer.append`.
//!   This module does NOT resample — the caller already supplies 24 kHz (resampling: TASK-39).
//! - No word-level partials: the server VAD commits per utterance and sends
//!   `conversation.item.input_audio_transcription.completed`. Empty transcripts are
//!   passed on as `Committed("")` — they confirm the final explicit commit.
//!
//! Fallback: [`RealtimeSession`] buffers the whole recording's PCM. If streaming fails
//! at any stage (connection, server error, drop, final-commit timeout),
//! [`RealtimeSession::finish`] automatically sends the collected audio as WAV to
//! `/v1/audio/transcriptions` and returns the batch text.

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

/// Sampling rate required by the realtime API (and used in the fallback WAV).
pub const SAMPLE_RATE: u32 = 24_000;

/// Configuration of the realtime client + the batch fallback.
#[derive(Clone)]
pub struct RealtimeConfig {
    /// Base URL of speaches, e.g. `http://100.64.0.10:8000` (also accepts `ws(s)://`
    /// and full paths `/v1`, `/v1/audio/transcriptions`, `/v1/realtime`).
    pub speaches_url: String,
    /// Whisper model name, e.g. `Systran/faster-whisper-small`.
    pub model: String,
    /// Language code; `None`, empty or `"auto"` = autodetection.
    pub language: Option<String>,
    /// Whisper prompt (`initial_prompt`) from the start of the vocabulary (TASK-59.9.1) — batch only:
    /// speaches realtime does not accept a `prompt` field. `None`/empty = no field.
    pub prompt: Option<String>,
    /// Optional key (`speaches_api_key` from the config) — sent as
    /// `Authorization: Bearer …` in the WS handshake and in the batch request; empty = no header.
    /// Masked in `Debug`.
    pub api_key: Option<String>,
    /// Timeout for the WS handshake + `session.created`.
    pub connect_timeout: Duration,
    /// Timeout for waiting for the final commit confirmation in `finish()`;
    /// after it is exceeded — batch fallback.
    pub finish_timeout: Duration,
    /// Timeout of the whole batch request.
    pub batch_timeout: Duration,
    /// Local engine (TASK-48, `engine = "local"`): when set, the session does not connect to
    /// speaches — the preview and final transcription go through `whisper-server`.
    pub local: Option<std::sync::Arc<crate::local_engine::LocalEngine>>,
    /// `engine = "auto"`: speaches first (when reachable within [`REACH_TIMEOUT`]), only without
    /// it the `local` engine. With `false` and `local` set, the local engine is the only one.
    pub prefer_remote: bool,
    /// Sample peak below which the recording is considered silence (like `silence_peak` in the config).
    pub silence_peak: u32,
    /// Remote recognition (large-v3 on the Mac): first choice when available; an error = the regular engine.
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

/// How many messages (≈ 40–200 ms of audio each) may wait to be sent over WS. Overflow
/// = the network cannot keep up / hang → the session switches to batch (the audio is in the buffer anyway).
pub const SEND_QUEUE_MESSAGES: usize = 128;

/// Events for the UI (live preview), the counterpart of `StreamingTranscriptionEvent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptionEvent {
    SessionStarted,
    /// A committed utterance (may be empty).
    Committed(String),
    /// Streaming failed — `finish()` will switch to batch.
    Error(String),
}

/// Where the final text comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptSource {
    Realtime,
    Batch,
    /// Local `whisper-server` (TASK-48).
    Local,
    /// large-v3 on the Mac through the korekto service (`remote.rs`).
    Remote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
    pub source: TranscriptSource,
}

// ---------------------------------------------------------------------------
// Pure protocol functions (unit-tested)
// ---------------------------------------------------------------------------

/// Splits a URL into (scheme, authority, path) — without depending on the `url` crate.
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

/// How long we wait for the TCP connection to the server before declaring it unreachable (`engine = "auto"`).
/// Short: packets dropped by a network rule give no refusal, just silence, and the full handshake
/// timeout (10 s) would eat the whole recording.
pub const REACH_TIMEOUT: Duration = Duration::from_millis(1500);

/// Whether the server from `speaches_url` answers on TCP (host:port from the address; default 443/80).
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

/// API base path (`…/v1`) derived from any variant of the endpoint.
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
/// The `model` parameter is always added (without it speaches rejects the handshake with 403).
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

/// Batch fallback URL: `http(s)://host:port/v1/audio/transcriptions`.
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

/// Minimal percent-encoding of a query value (model names contain `/`, `.`, `-`).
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

/// The `session.update` message — `turn_detection` fields 1:1 from Swift. The object must be
/// complete (the server schema requires all fields); `prefix_padding_ms` gives a harmless
/// "not supported" warning on speaches, but is needed for validation.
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

/// `input_audio_buffer.append` with PCM16 LE (24 kHz mono) encoded in base64.
pub fn append_message(pcm: &[i16]) -> Value {
    let bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
    json!({
        "type": "input_audio_buffer.append",
        "audio": base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// A server event relevant to the client (the rest is ignored).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    SessionCreated,
    /// `input_audio_buffer.committed` — the server committed the buffer (VAD or explicit commit).
    BufferCommitted {
        item_id: Option<String>,
    },
    /// `conversation.item.input_audio_transcription.completed`.
    Completed {
        item_id: Option<String>,
        transcript: String,
    },
    /// A "buffer too small/empty" error: the explicit commit raced with the VAD auto-commit,
    /// everything is already transcribed — we treat it as a confirmation with empty text.
    BufferEmpty,
    Error(String),
}

/// Parses a server text message. `None` = an event of no significance
/// (`session.updated`, `speech_started/stopped`, `conversation.item.created`,
/// "is not supported" warnings).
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
                tracing::info!("ignoruję ostrzeżenie serwera o nieobsługiwanym polu");
                None
            } else if msg.contains("buffer too small") || msg.contains("buffer is empty") {
                Some(ServerEvent::BufferEmpty)
            } else {
                // only the code: the message may quote a transcript, and the batch fallback reports its own reason
                let code = ["/error/code", "/error/type"]
                    .iter()
                    .filter_map(|p| v.pointer(p).and_then(Value::as_str))
                    .find(|c| is_error_code(c));
                Some(ServerEvent::Error(code.unwrap_or("realtime error").to_owned()))
            }
        }
        _ => None,
    }
}

/// An identifier like `invalid_request_error`, not a sentence.
fn is_error_code(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.contains('_') && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// WAV (RIFF, PCM16 LE, mono) from samples — for the batch fallback.
pub fn encode_wav(pcm: &[i16], sample_rate: u32) -> Vec<u8> {
    let data_len = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // size of the fmt chunk
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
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

/// Error for an HTTP response other than 2xx. A redirect (3xx) has its own message: API clients
/// (speaches, LLM, local server) do not follow redirects, so that the API key does not
/// end up at another address (F2, TASK-57). `sent` = what the request contained and the message must not repeat:
/// dictated text, prompt, API key.
pub(crate) fn http_status_error(url: &str, status: reqwest::StatusCode, body: &str, sent: &[&str]) -> Error {
    if status.is_redirection() {
        return Error::Http(format!(
            "{url}: serwer odpowiedział przekierowaniem (HTTP {status}) — diktilo nie podąża za \
             przekierowaniami (klucz API); wpisz w configu adres docelowy"
        ));
    }
    match server_reason(body).filter(|r| !sent.iter().any(|s| repeats(r, s))) {
        Some(reason) => Error::Http(format!("{url}: HTTP {status}: {reason}")),
        None => Error::Http(format!("{url}: HTTP {status}")),
    }
}

/// Longest part of a server's own error message that we repeat.
const MAX_REASON_CHARS: usize = 200;

/// The reason given by the server in an error response (OpenAI: `error.message`, whisper-server: `error`,
/// FastAPI: `detail`). Nothing else is quoted: the rest of a response may repeat the dictated text (e.g. the
/// `input` of a validation error), and errors go to the journal and to notifications.
fn server_reason(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    let reason = ["/error/message", "/error", "/detail", "/message"]
        .iter()
        .find_map(|p| v.pointer(p).and_then(Value::as_str))?;
    let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    (!reason.is_empty()).then(|| reason.chars().take(MAX_REASON_CHARS).collect())
}

/// Whether `reason` quotes `sent`: the whole of it, or any 12 characters in a row.
fn repeats(reason: &str, sent: &str) -> bool {
    const FRAGMENT: usize = 12;
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let (reason, sent) = (norm(reason), norm(sent));
    let chars: Vec<char> = sent.chars().collect();
    if chars.len() <= FRAGMENT {
        return !sent.is_empty() && reason.contains(&sent);
    }
    chars.windows(FRAGMENT).any(|w| reason.contains(&w.iter().collect::<String>()))
}

/// Batch transcription: POST multipart (WAV 24 kHz mono + `model` [+ `language`])
/// to `/v1/audio/transcriptions`; returns the `text` field of the JSON response.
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
        // F2 (TASK-57): a single endpoint with an API key — without following redirects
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
        let sent = [config.prompt.as_deref().unwrap_or(""), config.api_key().unwrap_or("")];
        return Err(http_status_error(&url, status, &body, &sent));
    }
    let v: Value = resp.json().await.map_err(|e| Error::Http(e.to_string()))?;
    v.get("text")
        .and_then(Value::as_str)
        .map(|t| t.trim().to_owned())
        .ok_or_else(|| Error::Http("brak pola `text` w odpowiedzi serwera".into()))
}

/// Whether an empty realtime result must be repeated with batch: speaches may return empty text
/// (its VAD commits utterances on its own along the way, and the final commit hits an empty buffer), even though
/// the recording contains speech. True silence (below `silence_peak`) stays empty.
pub fn realtime_empty_but_audible(t: &Transcript, pcm: &[i16], silence_peak: u32) -> bool {
    t.source == TranscriptSource::Realtime
        && t.text.trim().is_empty()
        && !crate::local_engine::is_silent(pcm, SAMPLE_RATE, silence_peak)
}

/// Re-transcription of the whole recording after an empty realtime result: speaches batch, and with
/// `engine = "auto"` also the local engine.
pub async fn transcribe_fallback(config: &RealtimeConfig, pcm: &[i16]) -> Result<Transcript> {
    batch_or_local(config, pcm).await
}

/// Batch on speaches; when it fails and there is a local engine (`engine = "auto"`) — locally.
async fn batch_or_local(config: &RealtimeConfig, pcm: &[i16]) -> Result<Transcript> {
    // `engine = "local"`: there is no server to try, and none may receive the recording
    if let Some(engine) = config.local.as_ref().filter(|_| !config.prefer_remote) {
        return Ok(Transcript {
            text: engine.transcribe(pcm).await?,
            source: TranscriptSource::Local,
        });
    }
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

/// Transcription of the whole recording without streaming: the local engine (when `config.local`)
/// or speaches batch. Used when the session was not created (e.g. the connect task failed).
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
// Realtime session
// ---------------------------------------------------------------------------

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Internal event from the reader thread.
enum Incoming {
    Event(ServerEvent),
    Closed(String),
}

/// WS connection. Sending is handled by a separate task (`writer`) with a bounded queue `out`,
/// so `send_audio` never waits for the network (TASK-45/A3): a Tailscale/Wi-Fi hang must not
/// freeze the daemon loop. The writer reports a send error as `Incoming::Closed`.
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

/// Sending task: queue → `sink.send`. Ends after sending `Close`, closing the
/// queue or an error (reported through `events`).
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

/// One recording: streaming to speaches + a PCM buffer for the batch fallback.
///
/// Typical usage:
/// ```no_run
/// # async fn demo() -> diktilo_core::error::Result<()> {
/// use diktilo_core::realtime::{RealtimeConfig, RealtimeSession};
/// let cfg = RealtimeConfig::new("http://100.64.0.10:8000", "Systran/faster-whisper-small");
/// let mut s = RealtimeSession::start(cfg).await; // does not fail — on error batch mode
/// s.send_audio(&[0i16; 2400]).await;            // PCM16 mono 24 kHz
/// let _live = s.poll_events();                  // live preview (optional)
/// let t = s.finish().await?;                     // realtime or automatic batch
/// println!("{} ({:?})", t.text, t.source);
/// # Ok(()) }
/// ```
pub struct RealtimeSession {
    config: RealtimeConfig,
    pcm: Vec<i16>,
    stream: Option<Stream>,
    /// Reason streaming was abandoned (then `finish()` does a batch).
    failure: Option<String>,
    texts: Vec<String>,
    /// item_ids committed by the server but not yet transcribed.
    pending_items: HashSet<String>,
    /// Whether the server sends `input_audio_buffer.committed` at all.
    saw_buffer_committed: bool,
    events: Vec<TranscriptionEvent>,
    /// Local mode (TASK-48): preview "last ~28 s every moment" + `whisper-server`.
    local: Option<crate::local_engine::LocalPreview>,
}

impl RealtimeSession {
    /// Connects to speaches; on error returns a batch-only session
    /// (the audio is buffered anyway, `finish()` will use the fallback).
    /// With `config.local` — a local session: no connection, `whisper-server` starts in the background
    /// (the model loads while the user speaks).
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
                // `finish()` will try again and return an error with a hint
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

    /// Strict connection: a handshake/`session.created` error returned as `Err`.
    pub async fn connect(config: RealtimeConfig) -> Result<Self> {
        if config.model.trim().is_empty() {
            return Err(Error::Config(
                "pusty model — speaches odrzuci handshake (403)".into(),
            ));
        }
        let url = realtime_url(&config.speaches_url, &config.model)?;
        Self::connect_url(&url, config).await
    }

    /// Connects to the given ready WebSocket URL (without appending `?model=`).
    /// Mainly for tests and diagnostics; normally use [`Self::connect`].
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
            // Protocol handshake: the server greets with `session.created`.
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

    /// Whether streaming is still active (false = `finish()` will do a batch).
    pub fn is_streaming(&self) -> bool {
        self.stream.is_some()
    }

    /// Reason for switching to batch mode, if it happened.
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Sends an audio fragment. **Requires PCM16 mono 24 kHz** (resampling is TASK-39).
    /// Never fails and **never waits for the network**: the message goes to the bounded
    /// queue of the sending task; a full queue (network cannot keep up / hang) or a closed
    /// writer switches the session to batch mode. Samples always go to the fallback buffer.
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

    /// Non-blockingly receives server events and returns new events for the UI.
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

    /// Text of the utterances committed so far (live preview).
    pub fn live_text(&self) -> String {
        if let Some(preview) = &self.local {
            return preview.text().to_owned();
        }
        join_texts(&self.texts)
    }

    /// Finishes the recording: explicit commit, waiting for the last transcripts and returning the text.
    /// On any streaming error (earlier or now) or exceeding
    /// `finish_timeout` — an automatic batch fallback on the buffered audio.
    pub async fn finish(mut self) -> Result<Transcript> {
        if let Some(mut preview) = self.local.take() {
            preview.abort(); // the server computes one request at a time — the final has priority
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
        // Events from before the commit (e.g. VAD utterances) — settle them first.
        while let Some(incoming) = self.stream.as_mut().and_then(|s| s.rx.try_recv().ok()) {
            self.handle(incoming)?;
        }
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| Error::Realtime("brak połączenia".into()))?;
        let commit = json!({ "type": "input_audio_buffer.commit" }).to_string();
        // through the writer queue (order after the audio); waiting limited by `finish_timeout`
        stream
            .out
            .send(Message::Text(commit))
            .await
            .map_err(|_| Error::Realtime("commit: połączenie zamknięte".into()))?;

        // End when our commit is confirmed (`input_audio_buffer.committed`
        // or "buffer empty") and all committed items have a transcript.
        // If the server does not send `input_audio_buffer.committed`, the confirmation is the
        // first `completed` after the commit.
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

    /// Abandons streaming (batch only from now on).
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
            // the writer will send `Close` after the rest of the queue and finish by itself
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
    fn http_errors_quote_only_the_servers_own_message() {
        let err = |body: &str| http_status_error("http://x", reqwest::StatusCode::BAD_REQUEST, body, &[]).to_string();
        assert!(err(r#"{"error":{"message":"model not\n found","metadata":{"flagged_input":"SEKRET"}}}"#)
            .ends_with("HTTP 400 Bad Request: model not found"));
        assert!(err(r#"{"error":"failed to read audio"}"#).ends_with(": failed to read audio"));
        for body in [
            r#"{"detail":[{"loc":["body"],"input":"SEKRET"}]}"#,
            "<html>SEKRET</html>",
            r#""SEKRET""#,
            "",
        ] {
            assert!(err(body).ends_with("HTTP 400 Bad Request"), "{body}");
        }
        let long = format!(r#"{{"detail":"{}"}}"#, "ż".repeat(5000));
        assert!(err(&long).chars().count() < 300);
        // a message that quotes what we sent (moderation, wrong key) is dropped, others stay
        let quoting = |msg: &str| {
            let body = json!({"error": {"message": msg}}).to_string();
            http_status_error("http://x", reqwest::StatusCode::FORBIDDEN, &body, &["Spotkajmy się jutro o ósmej", "tak", "sk-1234567890abcdef"])
                .to_string()
        };
        for msg in ["flagged: \"spotkajmy  się jutro…\"", "input 'Tak' refused", "Incorrect API key: sk-1234567890abcdef"] {
            assert!(quoting(msg).ends_with("HTTP 403 Forbidden"), "{msg}");
        }
        assert!(quoting("model not found").ends_with(": model not found"));
    }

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
            Some(ServerEvent::Error("realtime error".into()))
        );
        let err = r#"{"type":"error","error":{"message":"SEKRET","code":"SEKRET x","type":"invalid_request_error"}}"#;
        assert_eq!(parse_server_message(err), Some(ServerEvent::Error("invalid_request_error".into())));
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
        // speaches behind `tailscale serve` under /speaches (port 443): the prefix must survive
        let base = "https://deck-host.example.ts.net/speaches/v1";
        assert_eq!(
            realtime_url(base, "m").unwrap(),
            "wss://deck-host.example.ts.net/speaches/v1/realtime?model=m"
        );
        assert_eq!(
            batch_url(base).unwrap(),
            "https://deck-host.example.ts.net/speaches/v1/audio/transcriptions"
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
        // speaches unreachable → local session (local preview), without waiting for the handshake
        let t = std::time::Instant::now();
        let s = RealtimeSession::start(down()).await;
        assert!(s.local.is_some() && s.stream.is_none());
        assert!(t.elapsed() < Duration::from_secs(5));

        // speaches reachable → the normal path (not local), even when the local engine is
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
        // empty realtime + signal → batch
        assert!(realtime_empty_but_audible(&t("  ", TranscriptSource::Realtime), &speech, peak));
        // silence and a too-short recording → stays empty
        assert!(!realtime_empty_but_audible(&t("", TranscriptSource::Realtime), &silence, peak));
        assert!(!realtime_empty_but_audible(&t("", TranscriptSource::Realtime), &short, peak));
        // non-empty text or another source → no repeat
        assert!(!realtime_empty_but_audible(&t("ala", TranscriptSource::Realtime), &speech, peak));
        assert!(!realtime_empty_but_audible(&t("", TranscriptSource::Batch), &speech, peak));
        assert!(!realtime_empty_but_audible(&t("", TranscriptSource::Local), &speech, peak));
    }
}
