//! TASK-45: regression tests of the realtime client — A3 (sending audio must not wait for a
//! hung network) and A8 (`speaches_api_key` → `Authorization: Bearer` in WS and batch).

mod common;

use std::time::{Duration, Instant};

use common::ws::{accept, greet, ws_listener};
use diktilo_core::app::realtime_config;
use diktilo_core::config::Config;
use diktilo_core::realtime::{transcribe_batch, RealtimeConfig, RealtimeSession, TranscriptSource};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

/// A complete HTTP request (headers + body per Content-Length or to the end of the multipart),
/// linearly — the bodies here are a dozen or so MB.
async fn read_http(tcp: &mut TcpStream) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 1 << 16];
    let mut hdr_end = None;
    let mut scanned: usize = 0;
    loop {
        let n = tcp.read(&mut chunk).await.unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if hdr_end.is_none() {
            let from = scanned.saturating_sub(3);
            hdr_end = buf[from..]
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|i| from + i + 4);
            scanned = buf.len();
        }
        if let Some(h) = hdr_end {
            let headers = String::from_utf8_lossy(&buf[..h]).to_lowercase();
            let len = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map(|v| v.trim().parse::<usize>().unwrap());
            let done = match len {
                Some(len) => buf.len() - h >= len,
                None => buf.ends_with(b"--\r\n") || buf.ends_with(b"0\r\n\r\n"),
            };
            if done {
                let body = buf.split_off(h);
                return (String::from_utf8_lossy(&buf).into_owned(), body);
            }
        }
    }
    let h = hdr_end.unwrap_or(buf.len());
    let body = buf.split_off(h);
    (String::from_utf8_lossy(&buf).into_owned(), body)
}

/// Batch mock: one POST request → (headers, body) through a channel, reply `{"text": …}`.
async fn batch_server(reply: &'static str) -> (String, oneshot::Receiver<(String, Vec<u8>)>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut tcp, _) = l.accept().await.unwrap();
        let req = read_http(&mut tcp).await;
        let body = serde_json::json!({ "text": reply }).to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        tcp.write_all(resp.as_bytes()).await.unwrap();
        let _ = tx.send(req);
    });
    (base, rx)
}

/// Number of samples in the WAV embedded in the multipart body (the `data` field of the RIFF header).
fn wav_samples_in(body: &[u8]) -> usize {
    let riff = body
        .windows(4)
        .position(|w| w == b"RIFF")
        .expect("brak WAV");
    let len = u32::from_le_bytes(body[riff + 40..riff + 44].try_into().unwrap()) as usize;
    len / 2
}

fn ws_url(base: &str) -> String {
    format!("{}/v1/realtime?model=m", base.replacen("http", "ws", 1))
}

/// A3: the server stops reading after the handshake (the socket stays open). The client pushes ~25 MB of audio:
/// `send_audio` must return immediately (< 3 s in total), the session switches to batch, and batch
/// receives ALL the audio.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_socket_does_not_block_send_audio_and_batch_gets_all_audio() {
    let (ws_l, ws_base) = ws_listener().await;
    tokio::spawn(async move {
        let (_uri, mut ws) = accept(&ws_l).await.unwrap();
        greet(&mut ws).await;
        tokio::time::sleep(Duration::from_secs(120)).await; // we neither read nor close
        drop(ws);
    });
    let (batch_base, req) = batch_server("tekst z batcha").await;
    let mut cfg = RealtimeConfig::new(batch_base, "m");
    cfg.finish_timeout = Duration::from_secs(2);
    cfg.batch_timeout = Duration::from_secs(30);
    let mut s = RealtimeSession::connect_url(&ws_url(&ws_base), cfg)
        .await
        .unwrap();

    const CHUNKS: usize = 2_000;
    let chunk: Vec<i16> = (0..4_800).map(|i| (i % 300) as i16).collect();
    let t0 = Instant::now();
    tokio::time::timeout(Duration::from_secs(3), async {
        for _ in 0..CHUNKS {
            s.send_audio(&chunk).await;
        }
    })
    .await
    .expect("send_audio czeka na zawieszoną sieć");
    assert!(t0.elapsed() < Duration::from_secs(3));
    assert!(
        !s.is_streaming(),
        "zwis sieci powinien przełączyć sesję na batch"
    );
    assert!(
        s.failure().unwrap().contains("wysyłka audio"),
        "{:?}",
        s.failure()
    );

    let t = tokio::time::timeout(Duration::from_secs(30), s.finish())
        .await
        .expect("finish wisi")
        .unwrap();
    assert_eq!(t.source, TranscriptSource::Batch);
    assert_eq!(t.text, "tekst z batcha");
    let (_headers, body) = req.await.unwrap();
    assert_eq!(wav_samples_in(&body), CHUNKS * 4_800);
}

/// A WS server recording the `Authorization` header from the handshake.
#[allow(clippy::result_large_err)] // callback signature imposed by tungstenite
async fn ws_auth_server() -> (String, oneshot::Receiver<Option<String>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let (tcp, _) = l.accept().await.unwrap();
        let mut auth = None;
        let mut ws = tokio_tungstenite::accept_hdr_async(tcp, |req: &Request, resp: Response| {
            auth = req
                .headers()
                .get("authorization")
                .map(|v| v.to_str().unwrap().to_string());
            Ok(resp)
        })
        .await
        .unwrap();
        let _ = tx.send(auth);
        greet(&mut ws).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    (base, rx)
}

fn header(headers: &str, name: &str) -> Option<String> {
    headers.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim()
            .eq_ignore_ascii_case(name)
            .then(|| v.trim().to_string())
    })
}

/// A8: `speaches_api_key` from the config goes into `RealtimeConfig` and as a Bearer to the WS
/// handshake and the batch request; empty/missing → no header. The key does not leak in `Debug`.
#[tokio::test]
async fn speaches_api_key_is_sent_as_bearer_only_when_set() {
    for (key, want) in [
        (Some("tajny-klucz-123"), Some("Bearer tajny-klucz-123")),
        (Some(""), None),
        (None, None),
    ] {
        let cfg = Config {
            speaches_api_key: key.map(str::to_owned),
            ..Config::default()
        };
        let mut rc = realtime_config(&cfg);
        assert!(!format!("{rc:?}").contains("tajny-klucz"), "{rc:?}");

        let (base, auth) = ws_auth_server().await;
        rc.speaches_url = base.clone();
        let _s = RealtimeSession::connect_url(&ws_url(&base), rc.clone())
            .await
            .unwrap();
        assert_eq!(auth.await.unwrap().as_deref(), want, "WS, klucz {key:?}");

        let (base, req) = batch_server("ok").await;
        rc.speaches_url = base;
        assert_eq!(transcribe_batch(&rc, &[1, 2, 3]).await.unwrap(), "ok");
        let (headers, _) = req.await.unwrap();
        assert_eq!(
            header(&headers, "authorization").as_deref(),
            want,
            "batch, klucz {key:?}"
        );
    }
}
