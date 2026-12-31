//! Local engine (TASK-48): a `whisper-server` stub (sh script) + an HTTP stub on a
//! hand-written `TcpListener`. No real whisper.cpp; live test: `local_live` (#[ignore]).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use diktilo_core::config::Config;
use diktilo_core::enhance::{Clock, ManualClock};
use diktilo_core::local_engine::{Engine, LocalConfig, LocalEngine, INFERENCE_PATH};
use diktilo_core::realtime::{RealtimeConfig, RealtimeSession, TranscriptSource, SAMPLE_RATE};

// ---------------------------------------------------------------------------
// Whisper-server HTTP stub
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Req {
    method: String,
    path: String,
    body: Vec<u8>,
}

struct HttpMock {
    port: u16,
    seen: Arc<Mutex<Vec<Req>>>,
}

impl HttpMock {
    /// `GET /health` → `{"status":"ok"}`, `POST <INFERENCE_PATH>` → `{"text": reply}`.
    fn spawn(reply: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (seen2, reply) = (seen.clone(), reply.to_owned());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { break };
                let (seen, reply) = (seen2.clone(), reply.clone());
                std::thread::spawn(move || serve(conn, &seen, &reply));
            }
        });
        Self { port, seen }
    }

    fn posts(&self) -> Vec<Req> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "POST")
            .cloned()
            .collect()
    }
}

fn serve(mut conn: TcpStream, seen: &Mutex<Vec<Req>>, reply: &str) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        match conn.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut first = head.lines().next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("").to_owned();
    let path = first.next().unwrap_or("").to_owned();
    let len: usize = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())?
        })
        .unwrap_or(0);
    let mut body = buf[head_end..].to_vec();
    while body.len() < len {
        match conn.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    let (status, json) = match (method.as_str(), path.as_str()) {
        ("GET", "/health") => ("200 OK", r#"{"status":"ok"}"#.to_owned()),
        ("POST", p) if p == INFERENCE_PATH => {
            ("200 OK", serde_json::json!({ "text": reply }).to_string())
        }
        _ => ("404 Not Found", r#"{"error":"nie ma"}"#.to_owned()),
    };
    seen.lock().unwrap().push(Req { method, path, body });
    let _ = write!(
        conn,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
        json.len()
    );
}

// ---------------------------------------------------------------------------
// Fake whisper-server process
// ---------------------------------------------------------------------------

struct Fake {
    dir: PathBuf,
    script: PathBuf,
    model: PathBuf,
}

impl Fake {
    /// The script writes the arguments and PID, then `body` (default: sleeps like a server).
    fn new(tag: &str, body: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("diktilo-local-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("whisper-server");
        let text = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{d}/args'\necho $$ >> '{d}/pids'\n{body}\n",
            d = dir.display()
        );
        {
            use std::os::unix::fs::PermissionsExt;
            let mut f = std::fs::File::create(&script).unwrap();
            f.write_all(text.as_bytes()).unwrap();
            f.sync_all().unwrap();
            drop(f);
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let model = dir.join("ggml-test.bin");
        std::fs::write(&model, b"atrapa").unwrap();
        Self { dir, script, model }
    }

    fn sleeping(tag: &str) -> Self {
        Self::new(tag, "exec sleep 600")
    }

    fn config(&self, port: u16) -> LocalConfig {
        let mut cfg = Config {
            local_server_path: self.script.display().to_string(),
            local_model: self.model.display().to_string(),
            local_port: port,
            language: Some("pl".into()),
            ..Config::default()
        };
        cfg.engine = Engine::Local;
        let mut c = LocalConfig::from_config(&cfg);
        c.port_precheck = false; // the HTTP stub already occupies the port
        c.start_timeout = Duration::from_secs(5);
        c
    }

    fn args(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("args"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn pids(&self) -> Vec<u32> {
        std::fs::read_to_string(self.dir.join("pids"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The process does not exist — neither alive nor as a zombie (the /proc entry disappears only after `wait`).
fn gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
}

fn wait_gone(pid: u32) -> bool {
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        if gone(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// "Speech": a 440 Hz sine with amplitude 8000.
fn speech(secs: f32) -> Vec<i16> {
    let n = (SAMPLE_RATE as f32 * secs) as usize;
    (0..n)
        .map(|i| {
            (8000.0 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / SAMPLE_RATE as f32).sin())
                as i16
        })
        .collect()
}

/// "Silence": background noise with a peak of 100 (< `silence_peak` 600).
fn silence(secs: f32) -> Vec<i16> {
    let n = (SAMPLE_RATE as f32 * secs) as usize;
    (0..n).map(|i| ((i % 201) as i16) - 100).collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fake_server_start_health_transcribe_and_shutdown() {
    let mock = HttpMock::spawn(" [MUZYKA] Ala ma kota (cisza) ");
    let fake = Fake::sleeping("basic");
    let engine = LocalEngine::new(fake.config(mock.port));
    assert!(
        !engine.is_running(),
        "proces startuje dopiero przy nagraniu"
    );

    let text = engine.transcribe(&speech(1.0)).await.unwrap();
    assert_eq!(text, "Ala ma kota", "adnotacje [..]/(..) usunięte");

    let pid = engine.pid().expect("proces działa");
    assert_eq!(fake.pids(), vec![pid]);
    let args = fake.args();
    let has = |a: &str, b: &str| args.windows(2).any(|w| w[0] == a && w[1] == b);
    assert!(has("-m", &fake.model.display().to_string()), "{args:?}");
    assert!(has("--port", &mock.port.to_string()), "{args:?}");
    assert!(has("--host", "127.0.0.1"), "{args:?}");
    assert!(
        has("--inference-path", "/v1/audio/transcriptions"),
        "{args:?}"
    );
    assert!(has("-l", "pl") && has("-t", "6"), "{args:?}");

    let posts = mock.posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].path, "/v1/audio/transcriptions");
    let body = String::from_utf8_lossy(&posts[0].body);
    assert!(
        body.contains("RIFF") && body.contains("WAVE"),
        "WAV w multipart"
    );
    assert!(body.contains("name=\"response_format\"\r\n\r\njson"));
    assert!(body.contains("name=\"language\"\r\n\r\npl"));

    // second recording — the same process
    engine.transcribe(&speech(1.0)).await.unwrap();
    assert_eq!(fake.pids().len(), 1);

    engine.shutdown();
    assert!(wait_gone(pid), "proces zabity i zebrany (bez zombie)");
    assert!(!engine.is_running());
}

#[tokio::test]
async fn silence_never_reaches_model() {
    let mock = HttpMock::spawn("zmyślone zdanie");
    let fake = Fake::sleeping("silence");
    let engine = LocalEngine::new(fake.config(mock.port));

    assert_eq!(engine.transcribe(&silence(3.0)).await.unwrap(), "");
    assert_eq!(
        engine.transcribe(&speech(0.3)).await.unwrap(),
        "",
        "< 0,5 s"
    );
    assert_eq!(engine.transcribe(&[]).await.unwrap(), "");
    assert!(mock.posts().is_empty(), "cisza nie trafiła do modelu");

    // the same through a session in local mode
    let mut rc = RealtimeConfig::new("http://127.0.0.1:1", "x");
    rc.local = Some(engine.clone());
    let mut s = RealtimeSession::start(rc).await;
    s.send_audio(&silence(2.0)).await;
    let t = s.finish().await.unwrap();
    assert_eq!((t.text.as_str(), t.source), ("", TranscriptSource::Local));
    assert!(
        mock.posts().is_empty(),
        "cisza nie trafiła do modelu (sesja)"
    );
    engine.shutdown();
}

#[tokio::test]
async fn idle_shutdown_with_manual_clock_and_restart() {
    let mock = HttpMock::spawn("tekst");
    let fake = Fake::sleeping("idle");
    let clock = ManualClock::new();
    let engine = LocalEngine::with_clock(fake.config(mock.port), Arc::new(clock.clone()));
    assert_eq!(engine.config().idle, Duration::from_secs(300));

    engine.transcribe(&speech(1.0)).await.unwrap();
    let pid = engine.pid().unwrap();

    clock.advance(Duration::from_secs(299));
    assert!(!engine.reap_idle(), "jeszcze nie minęło 300 s");
    assert!(engine.is_running());

    // the idle reaper (a background task on the same clock) closes the process itself
    clock.advance(Duration::from_secs(80));
    tokio::time::sleep(Duration::from_millis(50)).await;
    clock.advance(Duration::from_secs(80));
    let end = Instant::now() + Duration::from_secs(3);
    while engine.is_running() && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!engine.is_running(), "proces wygaszony po bezczynności");
    assert!(wait_gone(pid), "bez zombie");

    // next recording — a new process
    assert_eq!(engine.transcribe(&speech(1.0)).await.unwrap(), "tekst");
    let pid2 = engine.pid().unwrap();
    assert_ne!(pid, pid2);
    assert_eq!(fake.pids().len(), 2);
    let _ = clock.now();
    drop(engine);
    assert!(wait_gone(pid2));
}

#[tokio::test]
async fn drop_kills_process() {
    let mock = HttpMock::spawn("x");
    let fake = Fake::sleeping("drop");
    let engine = LocalEngine::new(fake.config(mock.port));
    engine.ensure_started().unwrap();
    engine.wait_ready().await.unwrap();
    let pid = engine.pid().unwrap();
    assert!(!gone(pid));
    drop(engine);
    assert!(wait_gone(pid), "Drop zabija i zbiera proces");
}

#[tokio::test]
async fn crashing_server_reports_stderr_and_upgrade_hint() {
    let mock = HttpMock::spawn("x");
    let fake = Fake::new(
        "crash",
        "echo 'error: unknown argument: --inference-path' >&2\nexit 1",
    );
    // a port with no listener — otherwise the stub would answer /health
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    drop(mock);
    let engine = LocalEngine::new(fake.config(port));
    let e = engine
        .transcribe(&speech(1.0))
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("unknown argument"), "{e}");
    assert!(e.contains("brew upgrade whisper-cpp"), "{e}");
    assert!(!engine.is_running());
    for pid in fake.pids() {
        assert!(wait_gone(pid));
    }
}

#[tokio::test]
async fn start_timeout_kills_process() {
    let fake = Fake::sleeping("timeout");
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut cfg = fake.config(port);
    cfg.start_timeout = Duration::from_millis(600);
    let engine = LocalEngine::new(cfg);
    let t0 = Instant::now();
    let e = engine
        .transcribe(&speech(1.0))
        .await
        .unwrap_err()
        .to_string();
    assert!(e.contains("nie odpowiada"), "{e}");
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert!(!engine.is_running());
    let pids = fake.pids();
    assert_eq!(pids.len(), 1);
    assert!(wait_gone(pids[0]), "proces po timeoucie zabity");
}

#[tokio::test]
async fn missing_binary_and_model_give_polish_hints() {
    let fake = Fake::sleeping("missing");
    let mut cfg = fake.config(1);
    cfg.server_path = fake.dir.join("brak-binarki").display().to_string();
    let e = LocalEngine::new(cfg)
        .ensure_started()
        .unwrap_err()
        .to_string();
    // (unless there is a real whisper-server in PATH)
    if !e.contains("brak modelu") {
        assert!(e.contains("brew install whisper-cpp"), "{e}");
    }

    let mut cfg = fake.config(1);
    cfg.model = fake.dir.join("ggml-nie-ma.bin").display().to_string();
    let e = LocalEngine::new(cfg)
        .ensure_started()
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("brak modelu") && e.contains("huggingface.co"),
        "{e}"
    );
    assert!(e.contains("ggml-nie-ma.bin"), "{e}");
    assert!(fake.pids().is_empty(), "nic nie uruchomiono");
}

/// TASK-84 (PC-012): the default model with no file in the HF cache and in the old location → a message with
/// a command that saves to the cache with a pinned commit; nothing starts.
#[tokio::test]
async fn missing_default_model_gives_hf_cache_hint() {
    let fake = Fake::sleeping("defmodel");
    let mut cfg = fake.config(1);
    cfg.model = String::new(); // default model
    let env = diktilo_core::model_cache::CacheEnv {
        hf_hub_cache: Some(fake.dir.join("hf-hub")),
        home: Some(fake.dir.join("home")),
        ..Default::default()
    };
    let e = LocalEngine::with_model_env(cfg, env)
        .ensure_started()
        .unwrap_err()
        .to_string();
    assert!(e.contains("brak modelu"), "{e}");
    assert!(
        e.contains(
            "hf download ggerganov/whisper.cpp ggml-large-v3-turbo-q5_0.bin --revision 5359861c"
        ),
        "{e}"
    );
    assert!(e.contains("hf-hub"), "{e}");
    assert!(fake.pids().is_empty(), "nic nie uruchomiono");
}

#[tokio::test]
async fn busy_port_is_detected_before_start() {
    let fake = Fake::sleeping("busy");
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut cfg = fake.config(other.local_addr().unwrap().port());
    cfg.port_precheck = true;
    let e = LocalEngine::new(cfg)
        .ensure_started()
        .unwrap_err()
        .to_string();
    assert!(e.contains("zajęty"), "{e}");
    assert!(fake.pids().is_empty());
}

#[tokio::test]
async fn local_session_live_preview_and_final() {
    let mock = HttpMock::spawn("podgląd i finał");
    let fake = Fake::sleeping("session");
    let engine = LocalEngine::new(fake.config(mock.port));
    // speaches at a dead address: in local mode nobody connects to it
    let mut rc = RealtimeConfig::new("http://127.0.0.1:1", "x");
    rc.local = Some(engine.clone());
    let mut s = RealtimeSession::start(rc).await;
    assert!(!s.is_streaming() && s.failure().is_none());
    assert!(engine.is_running(), "serwer startuje na początku nagrania");

    s.send_audio(&speech(1.0)).await;
    s.poll_events();
    assert!(mock.posts().is_empty(), "podgląd dopiero od 1,5 s audio");
    s.send_audio(&speech(1.0)).await;
    let end = Instant::now() + Duration::from_secs(5);
    while s.live_text().is_empty() && Instant::now() < end {
        s.poll_events();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(s.live_text(), "podgląd i finał");

    let t = s.finish().await.unwrap();
    assert_eq!(t.source, TranscriptSource::Local);
    assert_eq!(t.text, "podgląd i finał");
    let posts = mock.posts();
    assert!(posts.len() >= 2, "podgląd + finał: {}", posts.len());
    engine.shutdown();
}

/// `engine = "local"`: long recordings and `diktilo transcribe` (chunks, without a session) also go to
/// the local model; the server address must never receive the recording.
#[tokio::test]
async fn local_engine_chunks_never_go_to_the_server() {
    let mock = HttpMock::spawn("tekst lokalny");
    let server = HttpMock::spawn("tekst z serwera");
    let fake = Fake::sleeping("chunks");
    let engine = LocalEngine::new(fake.config(mock.port));
    let mut rc = RealtimeConfig::new(format!("http://127.0.0.1:{}", server.port), "x");
    rc.local = Some(engine.clone());
    let text = diktilo_core::app::retranscribe(&rc, &speech(1.0)).await.unwrap();
    assert_eq!(text, "tekst lokalny");
    let t = diktilo_core::realtime::transcribe_fallback(&rc, &speech(1.0)).await.unwrap();
    assert_eq!((t.text.as_str(), t.source), ("tekst lokalny", TranscriptSource::Local));
    assert!(server.posts().is_empty(), "nagranie nie idzie do serwera");
    engine.shutdown();
}

#[test]
fn app_realtime_config_selects_engine() {
    let cfg = Config::default();
    assert!(diktilo_core::app::realtime_config(&cfg).local.is_none());
    let cfg = Config {
        engine: Engine::Local,
        ..Config::default()
    };
    let r = diktilo_core::app::realtime_config(&cfg);
    let local = r.local.as_ref().expect("silnik lokalny");
    assert!(!local.is_running(), "bez procesu do pierwszego nagrania");
    assert_eq!(local.config().port, 18080);
}

/// On the Deck with a real whisper-server (AC3 of TASK-48):
/// `DIKTILO_LIVE_WAV=mowa-24k-mono.wav [DIKTILO_LOCAL_MODEL=…] [DIKTILO_LOCAL_SERVER=…]
///  cargo test --test local_engine local_live -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn local_live() {
    let mut cfg = Config {
        engine: Engine::Local,
        language: Some(std::env::var("DIKTILO_LANG").unwrap_or_else(|_| "pl".into())),
        ..Config::default()
    };
    if let Ok(p) = std::env::var("DIKTILO_LOCAL_SERVER") {
        cfg.local_server_path = p;
    }
    if let Ok(m) = std::env::var("DIKTILO_LOCAL_MODEL") {
        cfg.local_model = m;
    }
    let engine = LocalEngine::new(LocalConfig::from_config(&cfg));
    let t0 = Instant::now();
    engine.ensure_started().expect("start whisper-server");
    engine.wait_ready().await.expect("gotowość /health");
    println!("gotowy po {:?}", t0.elapsed());

    assert_eq!(
        engine.transcribe(&silence(3.0)).await.unwrap(),
        "",
        "bramka ciszy"
    );

    if let Ok(wav) = std::env::var("DIKTILO_LIVE_WAV") {
        let (rate, ch, pcm) =
            diktilo_core::audio::parse_wav(&std::fs::read(&wav).unwrap()).unwrap();
        assert_eq!((rate, ch), (SAMPLE_RATE, 1), "potrzebny WAV 24 kHz mono");
        let t1 = Instant::now();
        let text = engine.transcribe(&pcm).await.expect("transkrypcja");
        println!("tekst ({:?}): {text}", t1.elapsed());
        assert!(!text.is_empty());
    }
    let pid = engine.pid().unwrap();
    drop(engine);
    assert!(wait_gone(pid), "proces zamknięty");
}
