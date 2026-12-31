//! Tests of the capture backend with a "fake tool" (without a microphone).

use diktilo_core::audio::{record_to_wav, CaptureCommand, Recorder, TARGET_RATE};

fn sh(script: &str, rate: u32, channels: u16) -> CaptureCommand {
    CaptureCommand {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        rate,
        channels,
    }
}

async fn drain(rec: &mut Recorder) -> Vec<Vec<i16>> {
    let mut chunks = Vec::new();
    while let Some(c) = rec.recv().await {
        chunks.push(c);
    }
    chunks
}

#[tokio::test]
async fn fake_tool_known_bytes_are_chunked() {
    // 4800 samples (200 ms): the value 0x0102 (LE: 02 01) repeated.
    let script = "i=0; while [ $i -lt 4800 ]; do printf '\\002\\001'; i=$((i+1)); done";
    let mut rec = Recorder::spawn(&sh(script, TARGET_RATE, 1), 50).unwrap();
    let chunks = drain(&mut rec).await;
    rec.join().unwrap();
    let all: Vec<i16> = chunks.iter().flatten().copied().collect();
    assert_eq!(all.len(), 4800);
    assert!(all.iter().all(|&s| s == 0x0102));
    // Chunks of ~50 ms = 1200 samples, each ≤ 100 ms.
    assert!(chunks.iter().all(|c| c.len() <= 2400));
    assert!(chunks.len() >= 3);
}

#[tokio::test]
async fn fake_tool_native_rate_goes_through_resampler() {
    // 48 kHz stereo, 0.5 s of constant value 1000 → ~12000 samples at 24 kHz with a value of ~1000.
    let script = "i=0; while [ $i -lt 24000 ]; do printf '\\350\\003\\350\\003'; i=$((i+1)); done";
    let mut rec = Recorder::spawn(&sh(script, 48_000, 2), 40).unwrap();
    let all: Vec<i16> = drain(&mut rec).await.into_iter().flatten().collect();
    rec.join().unwrap();
    assert!((all.len() as i64 - 12_000).abs() <= 2, "len {}", all.len());
    // Skip the filter ramp-up.
    assert!(all[100..all.len() - 10]
        .iter()
        .all(|&s| (s - 1000).abs() <= 2));
}

#[tokio::test]
async fn odd_byte_boundary_is_handled() {
    // 5 bytes: 2 full samples + 1 byte of remainder, which has to be discarded.
    let mut rec = Recorder::spawn(
        &sh("printf '\\001\\000\\002\\000\\003'", TARGET_RATE, 1),
        20,
    )
    .unwrap();
    let all: Vec<i16> = drain(&mut rec).await.into_iter().flatten().collect();
    assert_eq!(all, vec![1, 2]);
}

#[tokio::test]
async fn tool_failure_is_reported() {
    let mut rec =
        Recorder::spawn(&sh("echo brak mikrofonu >&2; exit 3", TARGET_RATE, 1), 20).unwrap();
    assert!(drain(&mut rec).await.is_empty());
    let err = rec.join().unwrap_err().to_string();
    assert!(err.contains("brak mikrofonu"), "{err}");
}

#[tokio::test]
async fn stop_kills_endless_tool() {
    let mut rec = Recorder::spawn(
        &sh("while true; do printf '\\001\\000'; done", TARGET_RATE, 1),
        20,
    )
    .unwrap();
    assert!(rec.recv().await.is_some());
    rec.stop().unwrap();
}

#[test]
fn missing_program_is_error() {
    let cmd = CaptureCommand {
        program: "/nie/ma/takiego-narzedzia".into(),
        args: vec![],
        rate: TARGET_RATE,
        channels: 1,
    };
    assert!(Recorder::spawn(&cmd, 40).is_err());
}

/// A manual test on a real microphone (Steam Deck):
/// `DIKTILO_RECORD_OUT=/tmp/test.wav cargo test --test audio_capture record_test_live -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn record_test_live() {
    let out =
        std::env::var("DIKTILO_RECORD_OUT").unwrap_or_else(|_| "diktilo-record-test.wav".into());
    let device = std::env::var("DIKTILO_AUDIO_DEVICE").ok();
    let n = record_to_wav(device.as_deref(), 3, std::path::Path::new(&out))
        .await
        .unwrap();
    println!("zapisano {n} próbek (24 kHz mono) do {out}");
    assert!(n >= 24_000, "nagrano za mało: {n}");
}

#[tokio::test]
async fn lead_trim_drops_first_samples_across_chunks() {
    // 4800 samples rising 0,1,2,…; 120 ms = 2880 samples truncated, the rest stays unchanged
    let script = "i=0; while [ $i -lt 4800 ]; do printf \"\\\\$(printf %03o $((i % 256)))\\\\000\"; i=$((i+1)); done";
    let mut rec = Recorder::spawn_trimmed(&sh(script, TARGET_RATE, 1), 50, 2880).unwrap();
    let all: Vec<i16> = drain(&mut rec).await.into_iter().flatten().collect();
    rec.join().unwrap();
    assert_eq!(all.len(), 4800 - 2880);
    assert_eq!(all[0], (2880 % 256) as i16, "pierwsza zachowana próbka to ta o indeksie 2880");
}
