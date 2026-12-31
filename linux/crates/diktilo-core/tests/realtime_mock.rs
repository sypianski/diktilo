//! Tests of the realtime client against a mocked speaches server (TASK-38).
//!
//! WebSocket server: tokio-tungstenite on 127.0.0.1:0. HTTP server (batch fallback):
//! a hand-written `TcpListener` — reads one request and sends back a fixed JSON. The server helpers
//! are in `common/ws.rs` (reused by the daemon tests, TASK-43).

mod common;

use std::time::Duration;

use common::ws::*;
use diktilo_core::realtime::{
    realtime_url, RealtimeConfig, RealtimeSession, TranscriptSource, TranscriptionEvent,
};
use futures_util::StreamExt;
use serde_json::json;
use tokio::sync::oneshot;

fn config(base: &str) -> RealtimeConfig {
    let mut c = RealtimeConfig::new(base, "Systran/faster-whisper-small");
    c.language = Some("pl".into());
    c.connect_timeout = Duration::from_secs(5);
    c.finish_timeout = Duration::from_secs(5);
    c.batch_timeout = Duration::from_secs(5);
    c
}

/// Full run: handshake (URL and session.update assertions), append, a VAD utterance,
/// an explicit commit and receiving `completed`.
#[tokio::test]
async fn handshake_append_commit_completed() {
    let (listener, base) = ws_listener().await;
    let server = tokio::spawn(async move {
        let (uri, mut ws) = accept(&listener).await.unwrap();
        assert_eq!(uri, "/v1/realtime?model=Systran/faster-whisper-small");
        let update = greet(&mut ws).await;
        assert_eq!(update["type"], "session.update");
        let s = &update["session"];
        assert_eq!(
            s["input_audio_transcription"]["model"],
            "Systran/faster-whisper-small"
        );
        assert_eq!(s["input_audio_transcription"]["language"], "pl");
        assert_eq!(
            s["turn_detection"],
            json!({
                "type": "server_vad",
                "threshold": 0.5,
                "prefix_padding_ms": 300,
                "silence_duration_ms": 550,
                "create_response": false,
            })
        );
                // a harmless speaches warning — the client should ignore it
        send(
            &mut ws,
            json!({"type":"error","error":{"message":"prefix_padding_ms is not supported"}}),
        )
        .await;

        assert_eq!(decode_append(&recv_json(&mut ws).await), vec![1, -2, 3]);
                // an utterance committed by VAD during recording
        send(&mut ws, committed("i1")).await;
        send(&mut ws, completed("i1", "ala ma kota")).await;
        assert_eq!(decode_append(&recv_json(&mut ws).await), vec![4, 5]);

        assert_eq!(
            recv_json(&mut ws).await["type"],
            "input_audio_buffer.commit"
        );
        send(&mut ws, committed("i2")).await;
        send(&mut ws, json!({"type": "conversation.item.created"})).await;
        send(&mut ws, completed("i2", "a kot ma alę")).await;
                // the client should close the connection
        while let Some(Ok(m)) = ws.next().await {
            if m.is_close() {
                break;
            }
        }
    });

    let mut s = RealtimeSession::connect(config(&base)).await.unwrap();
    assert!(s.is_streaming());
    s.send_audio(&[1, -2, 3]).await;
        // wait for the VAD utterance
    let mut events = s.poll_events();
    for _ in 0..100 {
        if events
            .iter()
            .any(|e| matches!(e, TranscriptionEvent::Committed(_)))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        events.extend(s.poll_events());
    }
    assert_eq!(events[0], TranscriptionEvent::SessionStarted);
    assert!(events.contains(&TranscriptionEvent::Committed("ala ma kota".into())));
    assert_eq!(s.live_text(), "ala ma kota");

    s.send_audio(&[4, 5]).await;
    let t = s.finish().await.unwrap();
    assert_eq!(t.source, TranscriptSource::Realtime);
    assert_eq!(t.text, "ala ma kota a kot ma alę");
    server.await.unwrap();
}

/// An empty final-commit transcript (pure silence) confirms the commit and does not spoil the text.
#[tokio::test]
async fn empty_transcript_acknowledges_commit() {
    let (listener, base) = ws_listener().await;
    let server = tokio::spawn(async move {
        let (_, mut ws) = accept(&listener).await.unwrap();
        greet(&mut ws).await;
        decode_append(&recv_json(&mut ws).await);
        send(&mut ws, committed("i1")).await;
        send(&mut ws, completed("i1", "tekst")).await;
        assert_eq!(
            recv_json(&mut ws).await["type"],
            "input_audio_buffer.commit"
        );
        send(&mut ws, committed("i2")).await;
        send(&mut ws, completed("i2", "")).await;
        let _ = ws.next().await;
    });
    let mut s = RealtimeSession::connect(config(&base)).await.unwrap();
    s.send_audio(&[0; 480]).await;
    let t = s.finish().await.unwrap();
    assert_eq!(
        t,
        diktilo_core::realtime::Transcript {
            text: "tekst".into(),
            source: TranscriptSource::Realtime
        }
    );
    server.await.unwrap();
}

/// Variant: the commit raced with the VAD auto-commit → the "buffer too small" error
/// treated like `Committed("")`, without a fallback.
#[tokio::test]
async fn buffer_too_small_counts_as_empty_commit() {
    let (listener, base) = ws_listener().await;
    let server = tokio::spawn(async move {
        let (_, mut ws) = accept(&listener).await.unwrap();
        greet(&mut ws).await;
        decode_append(&recv_json(&mut ws).await);
        assert_eq!(
            recv_json(&mut ws).await["type"],
            "input_audio_buffer.commit"
        );
        send(&mut ws, completed("i1", "zdanie")).await;
        send(&mut ws, json!({"type":"error","error":{"message":"Error committing input audio buffer: buffer too small"}})).await;
        let _ = ws.next().await;
    });
    let mut s = RealtimeSession::connect(config(&base)).await.unwrap();
    s.send_audio(&[7; 10]).await;
    let t = s.finish().await.unwrap();
    assert_eq!(t.source, TranscriptSource::Realtime);
    assert_eq!(t.text, "zdanie");
    server.await.unwrap();
}

/// A dropped connection during recording → `finish()` does a batch itself on the WHOLE
/// buffered audio (also what was sent before the drop).
#[tokio::test]
async fn connection_drop_falls_back_to_batch() {
    let (listener, ws_base) = ws_listener().await;
    let (batch_base, req_rx) = spawn_batch_server("z batcha").await;
    let (dropped_tx, dropped_rx) = oneshot::channel();
    tokio::spawn(async move {
        let (_, mut ws) = accept(&listener).await.unwrap();
        greet(&mut ws).await;
        decode_append(&recv_json(&mut ws).await);
        drop(ws); // a drop without a Close frame
        let _ = dropped_tx.send(());
    });

        // WS and HTTP on different ports in the test: we connect with an explicit WS URL,
        // and `speaches_url` points at the batch mock.
    let ws_url = realtime_url(&ws_base, "Systran/faster-whisper-small").unwrap();
    let mut s = RealtimeSession::connect_url(&ws_url, config(&batch_base))
        .await
        .unwrap();
    s.send_audio(&[100; 1000]).await;
    dropped_rx.await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    s.send_audio(&[200; 500]).await;
    let events = s.poll_events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TranscriptionEvent::Error(_))),
        "{events:?}"
    );
    assert!(!s.is_streaming());

    let t = s.finish().await.unwrap();
    assert_eq!(t.source, TranscriptSource::Batch);
    assert_eq!(t.text, "z batcha");

    let req = req_rx.await.unwrap();
    let head = String::from_utf8_lossy(&req[..find(&req, b"\r\n\r\n").unwrap()]).to_string();
    assert!(head.starts_with("POST /v1/audio/transcriptions "), "{head}");
    assert!(head.to_lowercase().contains("multipart/form-data"));
    let text = String::from_utf8_lossy(&req);
    assert!(text.contains("name=\"model\"\r\n\r\nSystran/faster-whisper-small"));
    assert!(text.contains("name=\"language\"\r\n\r\npl"));
    assert!(text.contains("filename=\"audio.wav\""));
    let riff = find(&req, b"RIFF").expect("brak WAV w multipart");
    let wav = &req[riff..];
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 24_000);
    assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        // 1500 samples × 2 bytes — the whole recording, not only the part after the drop
    assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 3000);
}

/// The server stays silent after the commit → `finish_timeout` times out → an automatic batch.
#[tokio::test]
async fn finish_timeout_falls_back_to_batch() {
    let (listener, ws_base) = ws_listener().await;
    let (batch_base, _req) = spawn_batch_server("po timeoucie").await;
    tokio::spawn(async move {
        let (_, mut ws) = accept(&listener).await.unwrap();
        greet(&mut ws).await;
        while let Some(Ok(_)) = ws.next().await {} // ignores the commit
    });
    let ws_url = realtime_url(&ws_base, "m").unwrap();
    let mut cfg = config(&batch_base);
    cfg.finish_timeout = Duration::from_millis(300);
    let mut s = RealtimeSession::connect_url(&ws_url, cfg).await.unwrap();
    s.send_audio(&[1; 100]).await;
    let t = s.finish().await.unwrap();
    assert_eq!(
        t,
        diktilo_core::realtime::Transcript {
            text: "po timeoucie".into(),
            source: TranscriptSource::Batch
        }
    );
}

/// A server error during the session (e.g. an LLM turn) → batch.
#[tokio::test]
async fn server_error_falls_back_to_batch() {
    let (listener, ws_base) = ws_listener().await;
    let (batch_base, _req) = spawn_batch_server("ok").await;
    tokio::spawn(async move {
        let (_, mut ws) = accept(&listener).await.unwrap();
        greet(&mut ws).await;
        assert_eq!(
            recv_json(&mut ws).await["type"],
            "input_audio_buffer.append"
        );
        assert_eq!(
            recv_json(&mut ws).await["type"],
            "input_audio_buffer.commit"
        );
        send(
            &mut ws,
            json!({"type":"error","error":{"message":"response.create failed"}}),
        )
        .await;
        while let Some(Ok(_)) = ws.next().await {}
    });
    let ws_url = realtime_url(&ws_base, "m").unwrap();
    let mut s = RealtimeSession::connect_url(&ws_url, config(&batch_base))
        .await
        .unwrap();
    s.send_audio(&[1; 100]).await;
    let t = s.finish().await.unwrap();
    assert_eq!(t.source, TranscriptSource::Batch);
    assert_eq!(t.text, "ok");
}

/// No `?model=` → the server rejects the handshake with 403; the client reports a readable error.
/// `start()` does not fail in this situation, it switches to batch.
#[tokio::test]
async fn handshake_403_without_model() {
    let (listener, ws_base) = ws_listener().await;
    let server = tokio::spawn(async move {
        let r1 = accept(&listener).await; // without `?model=`
        let r2 = accept(&listener).await; // with an empty `?model=`
        (r1.is_err(), r2.is_err())
    });
    let no_model = format!("{}/v1/realtime", ws_base.replace("http://", "ws://"));
    let err = RealtimeSession::connect_url(&no_model, config(&ws_base))
        .await
        .err()
        .expect("handshake powinien zawieść");
    let msg = err.to_string();
    assert!(msg.contains("403"), "{msg}");

        // a second time with an empty `model=` (also 403 on the server)
    let empty_model = format!("{no_model}?model=");
    assert!(RealtimeSession::connect_url(&empty_model, config(&ws_base))
        .await
        .is_err());
    assert_eq!(server.await.unwrap(), (true, true));

        // an empty model in the configuration is rejected locally, before the handshake
    let mut cfg = config(&ws_base);
    cfg.model = String::new();
    assert!(RealtimeSession::connect(cfg).await.is_err());
}

/// Realtime unavailable from the start (WS upgrade rejected) → `start()` returns
/// a batch-only session, and `finish()` automatically does a batch on the same host.
#[tokio::test]
async fn start_without_realtime_uses_batch() {
    let (base, req) = spawn_batch_server("offline").await;
    let mut s = RealtimeSession::start(config(&base)).await;
    assert!(!s.is_streaming());
    assert!(s.failure().unwrap().contains("503"), "{:?}", s.failure());
    s.send_audio(&[5; 240]).await;
    let t = s.finish().await.unwrap();
    assert_eq!(
        t,
        diktilo_core::realtime::Transcript {
            text: "offline".into(),
            source: TranscriptSource::Batch
        }
    );
    let req = req.await.unwrap();
    assert!(req.starts_with(b"POST /v1/audio/transcriptions "));
}

/// TASK-59.9.1: the beginning of the vocabulary goes in the batch's `prompt` field (speaches → Whisper's
/// `initial_prompt`); without a prompt the field is not sent at all.
#[tokio::test]
async fn batch_sends_prompt_only_when_set() {
    for (prompt, expect) in [
        (Some("Herdr, KOReader."), true),
        (Some(""), false),
        (None, false),
    ] {
        let (base, req) = spawn_batch_server("tekst").await;
        let mut cfg = config(&base);
        cfg.prompt = prompt.map(str::to_owned);
        let mut s = RealtimeSession::start(cfg).await;
        s.send_audio(&[5; 240]).await;
        s.finish().await.unwrap();
        let req = req.await.unwrap();
        let text = String::from_utf8_lossy(&req);
        assert_eq!(text.contains("name=\"prompt\""), expect, "{prompt:?}");
        if expect {
            assert!(text.contains("name=\"prompt\"\r\n\r\nHerdr, KOReader."));
        }
    }
}

/// A live test against a real speaches. From the VPS the Tailscale IP of speaches
/// does not answer (HTTP 000), so it is skipped by default. Running it (e.g. on the Deck):
///
/// ```text
/// DIKTILO_LIVE_URL=http://100.64.0.10:8000 \
///   [DIKTILO_LIVE_MODEL=Systran/faster-whisper-small] \
///   [DIKTILO_LIVE_WAV=/ścieżka/mowa-24k-mono-pcm16.wav] \
///   cargo test --test realtime_mock live_speaches -- --ignored --nocapture
/// ```
///
/// Without `DIKTILO_LIVE_WAV` it sends 2 s of silence (an empty text is expected). The test requires
/// the transcript to come from streaming (`TranscriptSource::Realtime`), not from batch.
#[tokio::test]
#[ignore = "wymaga speaches przez Tailscale; ustaw DIKTILO_LIVE_URL"]
async fn live_speaches() {
    let url = std::env::var("DIKTILO_LIVE_URL").expect("ustaw DIKTILO_LIVE_URL");
    let model = std::env::var("DIKTILO_LIVE_MODEL")
        .unwrap_or_else(|_| "Systran/faster-whisper-small".into());
    let pcm: Vec<i16> = match std::env::var("DIKTILO_LIVE_WAV") {
        Ok(p) => {
            let wav = std::fs::read(p).unwrap();
            let data = find(&wav, b"data").expect("brak chunku data") + 8;
            wav[data..]
                .chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect()
        }
        Err(_) => vec![0; 48_000],
    };
    let mut s = RealtimeSession::connect(RealtimeConfig::new(url, model))
        .await
        .expect("połączenie realtime");
    for chunk in pcm.chunks(2_400) {
        s.send_audio(chunk).await;
        tokio::time::sleep(Duration::from_millis(100)).await; // real-time pace
        for e in s.poll_events() {
            eprintln!("zdarzenie: {e:?}");
        }
    }
    let t = s.finish().await.expect("finish");
    eprintln!("transkrypt: {:?}", t);
    assert_eq!(t.source, TranscriptSource::Realtime);
}
