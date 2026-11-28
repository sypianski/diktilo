//! Wspólne helpery testów integracyjnych: ręczny mock endpointu OpenAI-compatible
//! `/v1/chat/completions` na `TcpListener` (wzorzec jak w `realtime_mock.rs`).
//! Obsługuje keep-alive (reqwest reużywa połączeń) i wykrywa przerwane zapytania.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Semaphore};

/// Odpowiedź mocka na dane wejście użytkownika.
#[derive(Debug, Clone)]
pub enum Reply {
    /// 200 z `content = "E:" + tekst`.
    Echo,
    /// Kod błędu HTTP.
    Status(u16),
    /// Wstrzymanie do [`LlmMock::release`] (potem `Echo`) albo do zamknięcia połączenia
    /// przez klienta (→ [`Event::Aborted`]).
    Hold,
}

#[derive(Debug, Clone)]
pub struct Seen {
    pub path: String,
    pub auth: Option<String>,
    pub body: Value,
    /// Tekst z `<USER_MESSAGE>`.
    pub user: String,
}

#[derive(Debug, Clone)]
pub enum Event {
    Request(Seen),
    Aborted(String),
}

pub struct LlmMock {
    /// Baza do `llm_endpoint`, np. `http://127.0.0.1:port/v1`.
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

    /// Następne zdarzenie (limit 5 s czasu rzeczywistego — tylko zabezpieczenie).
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

    /// Upewnia się, że mock nie dostał nic więcej (po krótkiej chwili na dostarczenie).
    pub async fn assert_quiet(&mut self) {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Ok(e) = self.events.try_recv() {
            panic!("nieoczekiwane zdarzenie mocka: {e:?}");
        }
    }

    /// Zwalnia jedno wstrzymane (`Hold`) zapytanie.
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
        let status = match reply {
            Reply::Echo => 200,
            Reply::Status(code) => code,
            Reply::Hold => {
                let mut probe = [0u8; 1];
                tokio::select! {
                    p = release.acquire() => { p.unwrap().forget(); 200 }
                    _ = tcp.read(&mut probe) => {
                        // klient zamknął połączenie (abort zapytania)
                        let _ = tx.send(Event::Aborted(user));
                        return;
                    }
                }
            }
        };
        let resp_body = if status == 200 {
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

/// Czyta jedno zapytanie HTTP/1.1 (nagłówki + ciało wg Content-Length). `None` = EOF.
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

/// Czeka (czas rzeczywisty, max 5 s), aż warunek będzie spełniony.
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
