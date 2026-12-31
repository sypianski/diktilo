//! Shared helpers of the integration tests: a hand-written mock of the OpenAI-compatible endpoint
//! `/v1/chat/completions` on a `TcpListener` (the pattern as in `realtime_mock.rs`).
//! Supports keep-alive (reqwest reuses connections) and detects aborted requests.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};

/// The mock's reply to a given user input.
#[derive(Debug, Clone)]
pub enum Reply {
    /// 200 with `content = "E:" + text`.
    Echo,
        /// HTTP error code.
    Status(u16),
    /// 200 with `content: null`, repeating the user's text elsewhere in the response.
    NoContent,
        /// Hold until [`LlmMock::release`] (then `Echo`) or until the connection is closed
        /// by the client (→ [`Event::Aborted`]).
    Hold,
}

#[derive(Debug, Clone)]
pub struct Seen {
    pub path: String,
    pub auth: Option<String>,
    pub body: Value,
    /// The text from `<USER_MESSAGE>`.
    pub user: String,
}

#[derive(Debug, Clone)]
pub enum Event {
    Request(Seen),
    Aborted(String),
}

pub struct LlmMock {
    /// Base for `llm_endpoint`, e.g. `http://127.0.0.1:port/v1`.
    pub endpoint: String,
    events: mpsc::UnboundedReceiver<Event>,
    release: Arc<Semaphore>,
}

pub fn echo(user: &str) -> String {
    format!("E:{user}")
}

impl LlmMock {
    pub async fn spawn<F>(responder: F) -> Self
    where
        F: Fn(&str) -> Reply + Send + Sync + 'static,
    {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1", l.local_addr().unwrap());
        let (tx, events) = mpsc::unbounded_channel();
        let release = Arc::new(Semaphore::new(0));
        let responder = Arc::new(responder);
        let rel = release.clone();
        tokio::spawn(async move {
            loop {
                let (tcp, _) = l.accept().await.unwrap();
                tokio::spawn(serve_conn(tcp, responder.clone(), tx.clone(), rel.clone()));
            }
        });
        Self {
            endpoint,
            events,
            release,
        }
    }

        /// Next event (5 s real-time limit — only a safeguard).
    pub async fn next(&mut self) -> Event {
        tokio::time::timeout(Duration::from_secs(5), self.events.recv())
            .await
            .expect("brak zdarzenia z mocka LLM")
            .unwrap()
    }

    pub async fn next_request(&mut self) -> Seen {
        match self.next().await {
            Event::Request(s) => s,
            e => panic!("oczekiwano zapytania, jest {e:?}"),
        }
    }

        /// Makes sure the mock received nothing more (after a short moment for delivery).
    pub async fn assert_quiet(&mut self) {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Ok(e) = self.events.try_recv() {
            panic!("nieoczekiwane zdarzenie mocka: {e:?}");
        }
    }

    /// Releases one held (`Hold`) request.
    pub fn release(&self) {
        self.release.add_permits(1);
    }
}

async fn serve_conn<F>(
    mut tcp: TcpStream,
    responder: Arc<F>,
    tx: mpsc::UnboundedSender<Event>,
    release: Arc<Semaphore>,
) where
    F: Fn(&str) -> Reply + Send + Sync + 'static,
{
    loop {
        let Some((head, body)) = read_request(&mut tcp).await else {
            return;
        };
        let path = head.split_whitespace().nth(1).unwrap_or("").to_owned();
        let auth = head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("authorization")
                .then(|| v.trim().to_owned())
        });
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let user = body
            .pointer("/messages/1/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim_start_matches("\n<USER_MESSAGE>\n")
            .trim_end_matches("\n</USER_MESSAGE>")
            .to_owned();
        let reply = responder(&user);
        let _ = tx.send(Event::Request(Seen {
            path,
            auth,
            body,
            user: user.clone(),
        }));
        let no_content = matches!(reply, Reply::NoContent);
        let status = match reply {
            Reply::Echo | Reply::NoContent => 200,
            Reply::Status(code) => code,
            Reply::Hold => {
                let mut probe = [0u8; 1];
                tokio::select! {
                    p = release.acquire() => { p.unwrap().forget(); 200 }
                    _ = tcp.read(&mut probe) => {
                                                // the client closed the connection (request abort)
                        let _ = tx.send(Event::Aborted(user));
                        return;
                    }
                }
            }
        };
        let resp_body = if no_content {
            json!({"choices": [{"message": {"role": "assistant", "content": null, "refusal": user}}]}).to_string()
        } else if status == 200 {
            json!({"choices": [{"message": {"role": "assistant", "content": echo(&user)}}]})
                .to_string()
        } else {
            json!({"error": {"message": "mock"}}).to_string()
        };
        let resp = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{resp_body}",
            resp_body.len()
        );
        if tcp.write_all(resp.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// Reads one HTTP/1.1 request (headers + body per Content-Length). `None` = EOF.
async fn read_request(tcp: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(hdr_end) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..hdr_end]).into_owned();
            let len = head
                .to_lowercase()
                .lines()
                .find_map(|l| {
                    l.strip_prefix("content-length:")
                        .map(|v| v.trim().to_owned())
                })
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            if buf.len() - hdr_end - 4 >= len {
                let body = buf[hdr_end + 4..hdr_end + 4 + len].to_vec();
                return Some((head, body));
            }
        }
        let n = tcp.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Waits (real time, max 5 s) until the condition is met.
pub async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("nie doczekano się: {what}");
}
pub mod ws;
