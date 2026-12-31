//! TASK-45: regression tests of the daemon — A2/A3 (a network hang with a large audio stream does not
//! freeze the loop: Stop is handled, batch gets all the audio), A4 (shutdown during a
//! hanging transcription → recording in the rescue file), A12 (toggle: a rejected start does not
//! "eat" the next press).

mod common;

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::wait_until;
use common::ws::greet;
use diktilo_core::app::{App, AppDeps, AudioSource, JobReport, MockNotifier, Notification};
use diktilo_core::audio::{parse_wav, CaptureCommand};
use diktilo_core::config::Config;
use diktilo_core::enhance::{Enhancer, ManualClock};
use diktilo_core::hotkey::machine::{HotkeyMode, PttAction, PttConfig, PttMachine};
use diktilo_core::hotkey::{HotkeyEvent, MockHotkey, MockInjector};
use diktilo_core::paste::{PasteMode, PasteShortcut, Paster};
use diktilo_core::realtime::{RealtimeConfig, TranscriptSource};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};

const N: usize = 4_800;

fn dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-appreg-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    for sub in ["bin", "rescue"] {
        std::fs::create_dir_all(d.join(sub)).unwrap();
    }
    for t in ["wl-copy", "wtype"] {
        let p = d.join("bin").join(t);
        std::fs::write(&p, "#!/bin/sh\ncat >/dev/null\nexit 0\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    d
}

fn known_pcm() -> Vec<i16> {
    (0..N).map(|i| ((i % 200) as i16 - 100) * 50).collect()
}

fn sh_audio(script: String) -> AudioSource {
    AudioSource::Command {
        cmd: CaptureCommand {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            rate: 24_000,
            channels: 1,
        },
        chunk_ms: 40,
    }
}

struct Opts {
    speaches: String,
    audio: AudioSource,
    mode: HotkeyMode,
    grace: Duration,
    connect_timeout: Duration,
    batch_timeout: Duration,
}

struct Harness {
    inj: MockInjector,
    notes: MockNotifier,
    reports: mpsc::UnboundedReceiver<JobReport>,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<diktilo_core::error::Result<()>>,
}

fn start(dir: PathBuf, o: Opts) -> Harness {
    let cfg = Config {
        speaches_url: o.speaches.clone(),
        llm_endpoint: String::new(),
        hotkey: "F9".into(),
        hotkey_mode: o.mode,
        hotkey_debounce_ms: 0,
        language: Some("pl".into()),
        ..Config::default()
    };
    let clock = ManualClock::new();
    let enhancer = Enhancer::with_clock(&cfg, Arc::new(clock.clone())).unwrap();
    let mut realtime = RealtimeConfig::new(cfg.speaches_url.clone(), cfg.model.clone());
    realtime.connect_timeout = o.connect_timeout;
    realtime.finish_timeout = Duration::from_secs(3);
    realtime.batch_timeout = o.batch_timeout;
    let env: HashMap<String, String> = [("XDG_SESSION_TYPE".to_string(), "wayland".to_string())]
        .into_iter()
        .collect();
    let (hotkey, inj) = MockHotkey::new();
    let notes = MockNotifier::new();
    let (rtx, reports) = mpsc::unbounded_channel();
    let deps = AppDeps {
        hotkey: Box::new(hotkey),
        audio: o.audio,
        realtime,
        enhancer,
        paster: Paster::new(
            PasteMode::Type,
            PasteShortcut::CtrlV,
            env,
            vec![dir.join("bin")],
        ),
        notifier: Arc::new(notes.clone()),
        clock: Arc::new(clock),
        poll_interval: Duration::from_millis(10),
        max_pending: 3,
        rescue_dir: Some(dir.join("rescue")),
        shutdown_grace: o.grace,
        reports: Some(rtx),
        pole: None,
        config: cfg,
    };
    let (stop, stop_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(App::new(deps).run(async {
        let _ = stop_rx.await;
    }));
    Harness {
        inj,
        notes,
        reports,
        stop: Some(stop),
        task,
    }
}

impl Harness {
    /// Shuts the daemon down; returns the time from the signal to the end of `run()`.
    async fn shutdown(&mut self, limit: Duration) -> Duration {
        let t0 = Instant::now();
        self.stop.take().unwrap().send(()).unwrap();
        tokio::time::timeout(limit, &mut self.task)
            .await
            .expect("demon nie zakończył się po shutdown")
            .unwrap()
            .expect("demon zwrócił błąd");
        t0.elapsed()
    }
}

/// Speaches that "hangs" after the WS handshake (does not read, does not close), while batch
/// (POST) is served normally; returns the number of WAV samples from the batch request.
async fn stalling_speaches(reply: &'static str) -> (String, oneshot::Receiver<usize>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let mut tx = Some(tx);
        loop {
            let (mut tcp, _) = l.accept().await.unwrap();
            let mut head = [0u8; 4];
            let _ = tcp.peek(&mut head).await;
            if &head == b"GET " {
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
                    greet(&mut ws).await;
                    tokio::time::sleep(Duration::from_secs(120)).await;
                    drop(ws);
                });
                continue;
            }
            // POST batch: we read linearly up to Content-Length
            let mut buf = Vec::new();
            let mut chunk = vec![0u8; 1 << 16];
            let mut need: Option<usize> = None;
            loop {
                let n = tcp.read(&mut chunk).await.unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if need.is_none() {
                    if let Some(h) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&buf[..h]).to_lowercase();
                        let len: usize = headers
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .expect("batch bez Content-Length")
                            .trim()
                            .parse()
                            .unwrap();
                        need = Some(h + 4 + len);
                    }
                }
                if need.is_some_and(|n| buf.len() >= n) {
                    break;
                }
            }
            let riff = buf.windows(4).position(|w| w == b"RIFF").unwrap();
            let data = u32::from_le_bytes(buf[riff + 40..riff + 44].try_into().unwrap());
            let body = serde_json::json!({ "text": reply }).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            tcp.write_all(resp.as_bytes()).await.unwrap();
            if let Some(tx) = tx.take() {
                let _ = tx.send(data as usize / 2);
            }
        }
    });
    (base, rx)
}

/// A2+A3 at the daemon level: the audio tool spits out 16 MB (8 M samples), the realtime server
/// stops reading after the handshake. The loop must not freeze on the WS send: releasing the
/// key must be handled, and batch must get the WHOLE recording.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn network_stall_with_heavy_audio_does_not_freeze_daemon() {
    const BYTES: usize = 16_000_000;
    let (speaches, batch_samples) = stalling_speaches("tekst mimo zwisu").await;
    let d = dir("stall");
    let marker = d.join("audio-written");
    let mut h = start(
        d.clone(),
        Opts {
            speaches,
            audio: sh_audio(format!(
                "head -c {BYTES} /dev/zero; touch '{}'; exec sleep 30",
                marker.display()
            )),
            mode: HotkeyMode::PushToTalk,
            grace: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(5),
            batch_timeout: Duration::from_secs(30),
        },
    );
    h.inj.press().await;
    // all 16 MB is already in the pipe/read (≤ 64 KiB remain) — that counts as "recorded"
    wait_until("narzędzie audio wypisało wszystko", || marker.exists()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    h.inj.release().await;
    let r = tokio::time::timeout(Duration::from_secs(20), h.reports.recv())
        .await
        .expect("brak raportu — pętla demona zamarzła na wysyłce audio")
        .unwrap();
    let t = r.transcript.expect("brak transkryptu");
    assert_eq!(t.source, TranscriptSource::Batch);
    assert_eq!(t.text, "tekst mimo zwisu");
    assert_eq!(batch_samples.await.unwrap(), BYTES / 2);
    h.shutdown(Duration::from_secs(10)).await;
    let _ = std::fs::remove_dir_all(&d);
}

/// A server that accepts connections and never answers anything (neither WS nor batch).
async fn black_hole() -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let (tcp, _) = l.accept().await.unwrap();
            held.push(tcp);
        }
    });
    base
}

fn rescued_wavs(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir.join("rescue"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            n.starts_with("nagranie-") && n.ends_with(".wav")
        })
        .collect();
    v.sort();
    v
}

/// A4: SIGTERM during recording, speaches does not answer (batch hangs longer than
/// `shutdown_grace`) → after `shutdown_grace` a `nagranie-*.wav` ("recording") exists with the exact PCM.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_during_hanging_transcription_rescues_recording() {
    let d = dir("grace");
    let pcm = known_pcm();
    let raw = d.join("pcm.raw");
    std::fs::write(
        &raw,
        pcm.iter()
            .flat_map(|s| s.to_le_bytes())
            .collect::<Vec<u8>>(),
    )
    .unwrap();
    let mut h = start(
        d.clone(),
        Opts {
            speaches: black_hole().await,
            audio: sh_audio(format!("cat '{}'; exec sleep 30", raw.display())),
            mode: HotkeyMode::PushToTalk,
            grace: Duration::from_millis(1500),
            connect_timeout: Duration::from_millis(300),
            batch_timeout: Duration::from_secs(60),
        },
    );
    h.inj.press().await;
    let notes = h.notes.clone();
    wait_until("start nagrywania", || !notes.all().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(400)).await; // PCM from the tool arrived
    let took = h.shutdown(Duration::from_secs(10)).await;
    assert!(took < Duration::from_secs(5), "shutdown trwał {took:?}");
    let wavs = rescued_wavs(&d);
    assert_eq!(wavs.len(), 1, "oczekiwano jednego nagranie-*.wav: {wavs:?}");
    let (rate, ch, samples) = parse_wav(&std::fs::read(&wavs[0]).unwrap()).unwrap();
    assert_eq!((rate, ch), (24_000, 1));
    assert_eq!(samples, pcm);
    assert!(
        h.notes.all().iter().any(|n| matches!(
            n,
            Notification::TranscriptionFailed { saved: Some(p), .. } if p == &wavs[0]
        )),
        "{:?}",
        h.notes.all()
    );
    let _ = std::fs::remove_dir_all(&d);
}

/// A12 (daemon): toggle + start rejected (no audio tool). Every subsequent press
/// must try to start again — two presses = two `AudioFailed` notifications.
#[tokio::test]
async fn toggle_rejected_start_does_not_swallow_next_press() {
    let d = dir("toggle");
    let mut h = start(
        d.clone(),
        Opts {
            speaches: black_hole().await,
            audio: AudioSource::Command {
                cmd: CaptureCommand {
                    program: Path::new("/nonexistent/diktilo-audio-tool").into(),
                    args: vec![],
                    rate: 24_000,
                    channels: 1,
                },
                chunk_ms: 40,
            },
            mode: HotkeyMode::Toggle,
            grace: Duration::from_secs(2),
            connect_timeout: Duration::from_secs(1),
            batch_timeout: Duration::from_secs(1),
        },
    );
    h.inj.press().await;
    h.inj.release().await;
    let notes = h.notes.clone();
    wait_until("pierwsze AudioFailed", || !notes.all().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(50)).await; // feedback to the machine
    h.inj.press().await;
    h.inj.release().await;
    let notes2 = h.notes.clone();
    let deadline = Instant::now() + Duration::from_secs(3);
    while notes2.all().len() < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let all = h.notes.all();
    assert_eq!(all.len(), 2, "drugie wciśnięcie nie wystartowało: {all:?}");
    assert!(all
        .iter()
        .all(|n| matches!(n, Notification::AudioFailed { .. })));
    h.shutdown(Duration::from_secs(10)).await;
    let _ = std::fs::remove_dir_all(&d);
}

/// A12 (machine): after `start_rejected` in Toggle the next press is `Start`, and in PTT
/// releasing no longer sends `Stop`, but the next press starts.
#[test]
fn machine_start_rejected_resets_state() {
    let t0 = Instant::now();
    let ms = |n: u64| t0 + Duration::from_millis(n);
    let cfg = |mode| PttConfig {
        mode,
        debounce: Duration::ZERO,
        ..PttConfig::default()
    };

    let mut m = PttMachine::new(cfg(HotkeyMode::Toggle));
    assert_eq!(
        m.on_event(HotkeyEvent::Pressed, ms(0)),
        vec![PttAction::Start]
    );
    m.start_rejected();
    assert!(!m.is_recording());
    assert!(m.on_event(HotkeyEvent::Released, ms(50)).is_empty());
    assert_eq!(
        m.on_event(HotkeyEvent::Pressed, ms(100)),
        vec![PttAction::Start]
    );

    let mut m = PttMachine::new(cfg(HotkeyMode::PushToTalk));
    assert_eq!(
        m.on_event(HotkeyEvent::Pressed, ms(0)),
        vec![PttAction::Start]
    );
    m.start_rejected();
    assert!(m.on_event(HotkeyEvent::Released, ms(50)).is_empty());
    assert_eq!(
        m.on_event(HotkeyEvent::Pressed, ms(100)),
        vec![PttAction::Start]
    );
    assert!(m.deadline().is_some());
}
