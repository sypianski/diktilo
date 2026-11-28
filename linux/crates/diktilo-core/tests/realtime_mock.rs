//! Testy klienta realtime na zamockowanym serwerze speaches (TASK-38).
//!
//! Serwer WebSocket: tokio-tungstenite na 127.0.0.1:0. Serwer HTTP (fallback batch):
//! ręczny `TcpListener` — czyta jedno zapytanie i odsyła stały JSON. Helpery serwerów
//! są w `common/ws.rs` (reużywane przez testy demona, TASK-43).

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

/// Pełny przebieg: handshake (asercje URL i session.update), append, wypowiedź z VAD,
/// jawny commit i odbiór `completed`.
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
        // niegroźne ostrzeżenie speaches — klient ma je zignorować
        send(
            &mut ws,
            json!({"type":"error","error":{"message":"prefix_padding_ms is not supported"}}),
        )
        .await;

        assert_eq!(decode_append(&recv_json(&mut ws).await), vec![1, -2, 3]);
        // wypowiedź zatwierdzona przez VAD w trakcie nagrywania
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
        // klient powinien zamknąć połączenie
        while let Some(Ok(m)) = ws.next().await {
            if m.is_close() {
                break;
            }
        }
    });

    let mut s = RealtimeSession::connect(config(&base)).await.unwrap();
    assert!(s.is_streaming());
    s.send_audio(&[1, -2, 3]).await;
    // poczekaj na wypowiedź z VAD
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

/// Pusty transkrypt końcowego commitu (sama cisza) potwierdza commit i nie psuje tekstu.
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

/// Wariant: commit ścigał się z auto-commitem VAD → błąd „buffer too small”
/// traktowany jak `Committed("")`, bez fallbacku.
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

/// Zerwanie połączenia w trakcie nagrywania → `finish()` sam robi batch na CAŁYM
/// zbuforowanym audio (także wysłanym przed zerwaniem).
#[tokio::test]
async fn connection_drop_falls_back_to_batch() {
    let (listener, ws_base) = ws_listener().await;
    let (batch_base, req_rx) = spawn_batch_server("z batcha").await;
    let (dropped_tx, dropped_rx) = oneshot::channel();
    tokio::spawn(async move {
        let (_, mut ws) = accept(&listener).await.unwrap();
        greet(&mut ws).await;
        decode_append(&recv_json(&mut ws).await);
        drop(ws); // zerwanie bez ramki Close
        let _ = dropped_tx.send(());
    });

    // WS i HTTP na różnych portach w teście: łączymy się jawnym URL WS,
    // a `speaches_url` wskazuje mock batch.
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
    // 1500 próbek × 2 bajty — całe nagranie, nie tylko część po zerwaniu
    assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 3000);
}

/// Serwer milczy po commicie → timeout `finish_timeout` → automatyczny batch.
#[tokio::test]
async fn finish_timeout_falls_back_to_batch() {
    let (listener, ws_base) = ws_listener().await;
    let (batch_base, _req) = spawn_batch_server("po timeoucie").await;
    tokio::spawn(async move {
        let (_, mut ws) = accept(&listener).await.unwrap();
        greet(&mut ws).await;
        while let Some(Ok(_)) = ws.next().await {} // ignoruje commit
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

/// Błąd serwera w trakcie sesji (np. tura LLM) → batch.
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

/// Brak `?model=` → serwer odrzuca handshake 403; klient zgłasza czytelny błąd.
/// `start()` w tej sytuacji nie zawodzi, tylko przechodzi na batch.
#[tokio::test]
async fn handshake_403_without_model() {
    let (listener, ws_base) = ws_listener().await;
    let server = tokio::spawn(async move {
        let r1 = accept(&listener).await; // bez `?model=`
        let r2 = accept(&listener).await; // z pustym `?model=`
        (r1.is_err(), r2.is_err())
    });
    let no_model = format!("{}/v1/realtime", ws_base.replace("http://", "ws://"));
    let err = RealtimeSession::connect_url(&no_model, config(&ws_base))
        .await
        .err()
        .expect("handshake powinien zawieść");
    let msg = err.to_string();
    assert!(msg.contains("403"), "{msg}");

    // drugi raz z pustym `model=` (też 403 u serwera)
    let empty_model = format!("{no_model}?model=");
    assert!(RealtimeSession::connect_url(&empty_model, config(&ws_base))
        .await
        .is_err());
    assert_eq!(server.await.unwrap(), (true, true));

    // pusty model w konfiguracji jest odrzucany lokalnie, przed handshake'iem
    let mut cfg = config(&ws_base);
    cfg.model = String::new();
    assert!(RealtimeSession::connect(cfg).await.is_err());
}

/// Realtime niedostępny od początku (WS-upgrade odrzucony) → `start()` zwraca
/// sesję batch-only, a `finish()` automatycznie robi batch na tym samym hoście.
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

/// TASK-59.9.1: początek słownika jedzie w polu `prompt` batcha (speaches → `initial_prompt`
/// Whispera); bez promptu pole w ogóle nie jest wysyłane.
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

/// Test na żywo przeciw prawdziwemu speaches (AC3). Z VPS Tailscale-IP speaches
/// nie odpowiada (HTTP 000), więc domyślnie pominięty. Uruchomienie (np. na Decku):
///
/// ```text
/// DIKTILO_LIVE_URL=http://100.64.0.10:8000 \
///   [DIKTILO_LIVE_MODEL=Systran/faster-whisper-small] \
///   [DIKTILO_LIVE_WAV=/ścieżka/mowa-24k-mono-pcm16.wav] \
///   cargo test --test realtime_mock live_speaches -- --ignored --nocapture
/// ```
///
/// Bez `DIKTILO_LIVE_WAV` wysyła 2 s ciszy (oczekiwany pusty tekst). Test wymaga,
/// by transkrypt przyszedł ze streamingu (`TranscriptSource::Realtime`), nie z batcha.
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
        tokio::time::sleep(Duration::from_millis(100)).await; // tempo czasu rzeczywistego
        for e in s.poll_events() {
            eprintln!("zdarzenie: {e:?}");
        }
    }
    let t = s.finish().await.expect("finish");
    eprintln!("transkrypt: {:?}", t);
    assert_eq!(t.source, TranscriptSource::Realtime);
}
