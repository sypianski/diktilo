//! Speaches mock helpers (WebSocket realtime + HTTP batch) — extracted from
//! `realtime_mock.rs` (TASK-38), reused by the daemon tests (TASK-43).

#![allow(dead_code)]

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

pub type Ws = WebSocketStream<TcpStream>;

/// Accepts one WS connection. Like speaches: 403 when there is no non-empty `?model=`.
/// Returns the URI from the handshake.
#[allow(clippy::result_large_err)] // the callback signature is dictated by tungstenite
pub async fn accept(listener: &TcpListener) -> Result<(String, Ws), String> {
    let (tcp, _) = listener.accept().await.unwrap();
    let mut uri = String::new();
    let ws = tokio_tungstenite::accept_hdr_async(tcp, |req: &Request, resp: Response| {
        uri = req.uri().to_string();
        let has_model = req
            .uri()
            .query()
            .unwrap_or("")
            .split('&')
            .any(|kv| kv.starts_with("model=") && kv.len() > "model=".len());
        if has_model {
            Ok(resp)
        } else {
            let mut err = ErrorResponse::new(Some("model required".into()));
            *err.status_mut() = StatusCode::FORBIDDEN;
            Err(err)
        }
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok((uri, ws))
}

/// Server-side protocol handshake: `session.created` → receiving `session.update`.
pub async fn greet(ws: &mut Ws) -> Value {
    ws.send(Message::Text(
        json!({"type": "session.created"}).to_string(),
    ))
    .await
    .unwrap();
    recv_json(ws).await
}

/// Like [`greet`], but the client disconnecting during the handshake (e.g. recording cancelled
/// before the session came up — the client abandons connecting) yields `None`, not a panic. For mocks
/// handling many connections, where an abandoned session is a normal scenario.
pub async fn try_greet(ws: &mut Ws) -> Option<Value> {
    ws.send(Message::Text(
        json!({"type": "session.created"}).to_string(),
    ))
    .await
    .ok()?;
    loop {
        match ws.next().await? {
            Ok(Message::Text(t)) => return serde_json::from_str(&t).ok(),
            Ok(Message::Close(_)) | Err(_) => return None,
            Ok(_) => continue,
        }
    }
}

pub async fn recv_json(ws: &mut Ws) -> Value {
    loop {
        match ws.next().await.expect("klient się rozłączył").unwrap() {
            Message::Text(t) => return serde_json::from_str(&t).unwrap(),
            Message::Close(_) => panic!("klient zamknął połączenie"),
            _ => continue,
        }
    }
}

pub async fn send(ws: &mut Ws, v: Value) {
    ws.send(Message::Text(v.to_string())).await.unwrap();
}

pub fn committed(id: &str) -> Value {
    json!({"type": "input_audio_buffer.committed", "item_id": id})
}

pub fn completed(id: &str, text: &str) -> Value {
    json!({"type": "conversation.item.input_audio_transcription.completed", "item_id": id, "transcript": text})
}

pub fn decode_append(v: &Value) -> Vec<i16> {
    assert_eq!(v["type"], "input_audio_buffer.append");
    let raw = base64::engine::general_purpose::STANDARD
        .decode(v["audio"].as_str().unwrap())
        .unwrap();
    raw.chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect()
}

pub async fn ws_listener() -> (TcpListener, String) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    (l, base)
}

/// Mock of `/v1/audio/transcriptions`: answers 503 to WS-upgrade attempts (GET — simulates
/// a non-working realtime on the same port), and returns the first POST request
/// through a channel (headers + body) and answers `{"text": reply}`.
pub async fn spawn_batch_server(reply: &'static str) -> (String, oneshot::Receiver<Vec<u8>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        loop {
            let (mut tcp, _) = l.accept().await.unwrap();
            let buf = read_request(&mut tcp).await;
            if buf.starts_with(b"GET ") {
                let _ = tcp
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }
            let body = json!({ "text": reply }).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            tcp.write_all(resp.as_bytes()).await.unwrap();
            let _ = tx.send(buf);
            return;
        }
    });
    (base, rx)
}

pub async fn read_request(tcp: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = tcp.read(&mut chunk).await.unwrap();
        if n == 0 {
            return buf;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(hdr_end) = find(&buf, b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buf[..hdr_end]).to_lowercase();
            let len = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map(|v| v.trim().parse::<usize>().unwrap());
            let body = buf.len() - hdr_end - 4;
            let done = match len {
                Some(len) => body >= len,
                None => headers.starts_with("get ") || buf.ends_with(b"--\r\n"),
            };
            if done {
                return buf;
            }
        }
    }
}

pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Scenario of a single [`SpeachesMock`] connection.
#[derive(Debug, Clone, Default)]
pub struct Script {
    /// After receiving this many samples: a "from VAD" utterance during recording (live preview).
    pub live: Option<(usize, String)>,
    /// Transcript of the final commit (may be empty).
    pub final_text: String,
}

/// Speaches realtime mock for daemon tests: accepts successive WS connections, handles the nth
/// one per `scripts[n]` (the last one repeats), counts the received audio samples.
pub struct SpeachesMock {
    pub base: String,
    /// Sum of samples across all connections.
    pub samples: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub connections: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for SpeachesMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl SpeachesMock {
    pub async fn spawn(scripts: Vec<Script>) -> Self {
        use std::sync::atomic::Ordering;
        let (listener, base) = ws_listener().await;
        let samples = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let connections = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (s2, c2) = (samples.clone(), connections.clone());
        let task = tokio::spawn(async move {
            loop {
                let Ok((_, mut ws)) = accept(&listener).await else {
                    continue;
                };
                let n = c2.fetch_add(1, Ordering::SeqCst);
                let script = scripts[n.min(scripts.len() - 1)].clone();
                let samples = s2.clone();
                tokio::spawn(async move {
                    if try_greet(&mut ws).await.is_none() {
                        return; // the client abandoned the session (cancellation) — nothing to handle
                    }
                    let mut mine = 0usize;
                    let mut live_sent = false;
                    while let Some(Ok(msg)) = ws.next().await {
                        let Message::Text(t) = msg else {
                            if msg.is_close() {
                                return;
                            }
                            continue;
                        };
                        let v: Value = serde_json::from_str(&t).unwrap();
                        match v["type"].as_str() {
                            Some("input_audio_buffer.append") => {
                                let k = decode_append(&v).len();
                                mine += k;
                                samples.fetch_add(k, Ordering::SeqCst);
                                if let Some((after, text)) = &script.live {
                                    if !live_sent && mine >= *after {
                                        live_sent = true;
                                        send(&mut ws, committed("live")).await;
                                        send(&mut ws, completed("live", text)).await;
                                    }
                                }
                            }
                            Some("input_audio_buffer.commit") => {
                                send(&mut ws, committed("final")).await;
                                send(&mut ws, completed("final", &script.final_text)).await;
                            }
                            _ => {}
                        }
                    }
                });
            }
        });
        Self {
            base,
            samples,
            connections,
            task,
        }
    }
}
