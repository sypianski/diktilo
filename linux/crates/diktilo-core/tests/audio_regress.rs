//! TASK-45: testy regresyjne backendu przechwytywania (A1 — surowe PCM z pw-record,
//! A2 — `stop()` bez zakleszczenia przy niedrenowanym kanale, A7 — stderr drenowany od startu).
//! Bez mikrofonu: fałszywe narzędzia `sh` i katalogi z atrapami programów (bez zmiany `PATH`).

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use diktilo_core::audio::{detect_capture_command_in, CaptureCommand, Recorder, TARGET_RATE};

fn sh(script: &str) -> CaptureCommand {
    CaptureCommand {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        rate: TARGET_RATE,
        channels: 1,
    }
}

/// Katalog z atrapami podanych programów (tylko istnienie pliku ma znaczenie).
fn fake_bin(tag: &str, tools: &[&str]) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-areg-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for t in tools {
        let p = d.join(t);
        std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    d
}

/// A1: pw-record bez `--raw` pisze na stdout kontener Sun AU (big-endian) — szum zamiast
/// mowy. `--raw` musi być w argumentach, przed końcowym `-`.
#[test]
fn pw_record_args_request_raw_output_before_stdout_dash() {
    let d = fake_bin("pw", &["pw-record", "parec", "arecord"]);
    for device in [None, Some("alsa_input.mic")] {
        let cmd = detect_capture_command_in(None, std::slice::from_ref(&d), device).unwrap();
        assert_eq!(cmd.program, d.join("pw-record"));
        let raw = cmd.args.iter().position(|a| a == "--raw");
        assert!(raw.is_some(), "brak --raw: {:?}", cmd.args);
        assert_eq!(
            cmd.args.last().map(String::as_str),
            Some("-"),
            "{:?}",
            cmd.args
        );
        assert!(raw.unwrap() < cmd.args.len() - 1);
        for want in ["--rate", "24000", "--channels", "1", "--format", "s16"] {
            assert!(cmd.args.iter().any(|a| a == want), "{want}: {:?}", cmd.args);
        }
        if let Some(dev) = device {
            let t = cmd.args.iter().position(|a| a == "--target").unwrap();
            assert_eq!(cmd.args[t + 1], dev);
        }
        assert_eq!((cmd.rate, cmd.channels), (24_000, 1));
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// A1: parec i arecord też muszą jawnie żądać surowego PCM16 LE.
#[test]
fn parec_and_arecord_args_request_raw_pcm() {
    let d = fake_bin("pa", &["parec", "arecord"]);
    let cmd = detect_capture_command_in(None, std::slice::from_ref(&d), Some("src")).unwrap();
    assert_eq!(cmd.program, d.join("parec"));
    for want in [
        "--raw",
        "--format=s16le",
        "--rate=24000",
        "--channels=1",
        "--device=src",
    ] {
        assert!(cmd.args.iter().any(|a| a == want), "{want}: {:?}", cmd.args);
    }
    std::fs::remove_file(d.join("parec")).unwrap();
    let cmd = detect_capture_command_in(None, std::slice::from_ref(&d), None).unwrap();
    assert_eq!(cmd.program, d.join("arecord"));
    let t = cmd.args.iter().position(|a| a == "-t").unwrap();
    assert_eq!(cmd.args[t + 1], "raw");
    let f = cmd.args.iter().position(|a| a == "-f").unwrap();
    assert_eq!(cmd.args[f + 1], "S16_LE");
    std::fs::remove_file(d.join("arecord")).unwrap();
    let err = detect_capture_command_in(None, std::slice::from_ref(&d), None).unwrap_err();
    assert!(err.to_string().contains("pw-record"), "{err}");
    // nadpisanie (DIKTILO_AUDIO_TOOL) wygrywa z wykrywaniem
    let cmd = detect_capture_command_in(Some("/x/tool".into()), &[], Some("dev")).unwrap();
    assert_eq!(
        (cmd.program, cmd.args),
        (PathBuf::from("/x/tool"), vec!["dev".into()])
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// `stop()` + drenaż w osobnym wątku z twardym limitem (żeby test PADŁ, a nie zawisł,
/// gdy `stop()` się zakleszczy). Zwraca wszystkie próbki odebrane po `stop()`.
fn stop_and_drain(mut rec: Recorder, limit: Duration) -> (usize, Result<(), String>) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let res = rec.stop().map_err(|e| e.to_string());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let n = rt.block_on(async {
            let mut n = 0;
            while let Some(c) = rec.recv().await {
                n += c.len();
            }
            n
        });
        let _ = tx.send((n, res));
    });
    rx.recv_timeout(limit)
        .expect("stop()/drenaż zawisł — zakleszczenie wątku czytającego z pełnym kanałem")
}

/// A2: narzędzie wypluwa dużo danych (≫ dawna pojemność kanału 64 chunków), nikt nie
/// odbiera przez >300 ms, potem `stop()` — musi wrócić (limit 3 s) i oddać DOKŁADNIE to,
/// co narzędzie nagrało (2 MB = 1 000 000 próbek).
#[test]
fn stop_with_full_undrained_channel_does_not_deadlock_and_keeps_samples() {
    let rec = Recorder::spawn(&sh("head -c 2000000 /dev/zero; exec sleep 30"), 40).unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let (n, res) = stop_and_drain(rec, Duration::from_secs(3));
    res.unwrap();
    assert_eq!(n, 1_000_000);
}

/// A2: `stop()` nie wisi także wtedy, gdy proces potomny narzędzia trzyma stdout
/// (kill trafia tylko w bezpośrednie dziecko) i nic nie pisze. Pełne chunki odebrane przed
/// porzuceniem wątku zostają (niepełny ostatni chunk < `chunk_ms` w tym patologicznym
/// przypadku ginie).
#[test]
fn stop_returns_even_if_grandchild_keeps_stdout_open() {
    // 960 B = dokładnie jeden chunk 20 ms (480 próbek)
    let rec = Recorder::spawn(&sh("head -c 960 /dev/zero; sleep 30; true"), 20).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let (n, res) = stop_and_drain(rec, Duration::from_secs(4));
    res.unwrap();
    assert_eq!(n, 480);
}

/// A7: >200 KiB ostrzeżeń na stderr PRZED danymi — bez drenażu stderr narzędzie staje na
/// write(2) i nie wysyła PCM. Recorder ma dostać pełne PCM, a błąd narzędzia ma zawierać
/// ostatnią linię stderr (ogon ograniczony do ~8 KiB).
#[test]
fn stderr_flood_does_not_block_capture() {
    let script = "i=0; while [ $i -lt 2200 ]; do \
                  echo 'ostrzezenie ostrzezenie ostrzezenie ostrzezenie ostrzezenie ostrzezenie ostrzezenie ostrzezenie' >&2; \
                  i=$((i+1)); done; \
                  head -c 48000 /dev/zero; echo 'ostatnia linia bledu' >&2; exit 5";
    let mut rec = Recorder::spawn(&sh(script), 40).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let n = rt.block_on(async {
            let mut n = 0;
            while let Some(c) = rec.recv().await {
                n += c.len();
            }
            n
        });
        let err = rec.join().unwrap_err().to_string();
        let _ = tx.send((n, err));
    });
    let (n, err) = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("nagrywanie zawisło — stderr nie jest drenowany");
    assert_eq!(n, 24_000);
    assert!(err.contains("ostatnia linia bledu"), "{err}");
    assert!(
        err.len() < 9 * 1024,
        "ogon stderr nieograniczony: {} B",
        err.len()
    );
}
