//! Local engine: whisper.cpp (`whisper-server`) as an alternative to speaches — TASK-48.
//!
//! A port of the `Whisper` class from `~/aparati/steamdeck/diktilo-deck/diktilo.py`:
//! - the `whisper-server` process starts at the first recording ([`LocalEngine::ensure_started`]
//!   called already at the start of recording — the model loads while the user speaks);
//! - readiness = `GET /health` → 200 (the server loads the model BEFORE `listen`, so the answer
//!   means a ready model), with the `start_timeout` limit; a process that died gives an error with the tail of
//!   its stderr;
//! - after `idle` of inactivity (default 300 s, like `DIKTILO_SERVER_IDLE`) the process is
//!   killed — the model takes ~1 GB of memory shared with games;
//! - one request at a time (the server computes sequentially anyway);
//! - **silence gate** ([`is_silent`]): recordings shorter than 0.5 s or with a peak below
//!   `silence_peak` do not reach the model — Whisper "hears" made-up sentences in silence;
//! - text cleaned of annotations such as `[MUZYKA]` ("music"), `(cisza)` ("silence") ([`clean_text`]).
//!
//! **HTTP path**: `whisper-server` has the `--inference-path` option (default `/inference`);
//! we start it with `--inference-path /v1/audio/transcriptions`. The multipart fields
//! (`file`, `response_format=json`, `language`) and the `{"text": …}` response are compatible
//! with OpenAI, and the audio decoder (miniaudio) resamples WAV to 16 kHz mono by itself — so
//! the transcription is done by the existing batch client [`crate::realtime::transcribe_batch`]
//! (WAV 24 kHz; the server ignores the `model` field).
//!
//! Process safety: arguments as a list (never `sh -c`), stdin/stdout → `/dev/null`,
//! stderr drained by a thread (last ~8 KiB for error messages), `kill` + `wait` on
//! idle shutdown, [`LocalEngine::shutdown`] and `Drop` (no zombies), server only on `127.0.0.1`.

use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::enhance::{Clock, SystemClock};
use crate::error::{Error, Result};
use crate::lang::tr;
use crate::model_cache::{self, CacheEnv, Lookup, DEFAULT_SPEC};
use crate::realtime::{self, RealtimeConfig, SAMPLE_RATE};

/// Transcription engine (`engine` in the config).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    /// speaches server (realtime WS + batch fallback) — the default.
    #[default]
    Speaches,
    /// Local `whisper-server` (whisper.cpp).
    Local,
    /// speaches when reachable (a TCP attempt at every recording), and without it the local
    /// `whisper-server`. For the Deck: the server under `https://…ts.net/speaches/v1` (port 443),
    /// away from home/the tailnet offline.
    Auto,
}

/// Default path of the Homebrew binary on the Deck.
pub const DEFAULT_SERVER_PATH: &str = "/home/linuxbrew/.linuxbrew/bin/whisper-server";
/// Default value of `local_model` = the OLD model path (the same file used by the old
/// Python service). Since TASK-84 (PC-012) an empty value and this constant mean "the default model":
/// looked up in the Hugging Face cache ([`crate::model_cache::DEFAULT_SPEC`]), and this path is only
/// the source of a one-time migration. Any other value is the user's explicit file (unchanged).
pub const DEFAULT_MODEL: &str = "~/.local/share/diktilo/ggml-large-v3-turbo-q5_0.bin";
/// Default port — different from `DIKTILO_PORT` of the old service (8177), so both can run.
pub const DEFAULT_PORT: u16 = 18080;
pub const DEFAULT_THREADS: u32 = 6;
pub const DEFAULT_IDLE_SECS: u64 = 300;
/// Sample peak (scale up to 32767) below which we consider a recording to be silence.
pub const DEFAULT_SILENCE_PEAK: u32 = 600;
/// OpenAI-compatible path under which we expose inference.
pub const INFERENCE_PATH: &str = "/v1/audio/transcriptions";

/// Live preview: the last this many seconds (Whisper computes 30 s windows).
pub const PREVIEW_TAIL_SECS: usize = 28;
/// The preview starts when the recording has at least this much audio.
pub const PREVIEW_MIN_SAMPLES: usize = SAMPLE_RATE as usize * 3 / 2;
/// Pause between consecutive previews (like `time.sleep(0.3)` in diktilo.py).
pub const PREVIEW_PAUSE: Duration = Duration::from_millis(300);

const STDERR_TAIL: usize = 8 * 1024;
const HEALTH_POLL: Duration = Duration::from_millis(200);
const ETXTBSY_RETRIES: u32 = 50;

/// Local engine settings.
#[derive(Debug, Clone)]
pub struct LocalConfig {
    /// `local_server_path`: a full path or just a name (looked up in `PATH`).
    pub server_path: String,
    /// `local_model`: a `ggml-*.bin` file (`~/` expanded). Empty or [`DEFAULT_MODEL`] = the default
    /// model from the Hugging Face cache (TASK-84, PC-012).
    pub model: String,
    pub threads: u32,
    pub port: u16,
    /// Language code; `None`/empty/`auto` = autodetection.
    pub language: Option<String>,
    /// Inactivity after which the process is killed.
    pub idle: Duration,
    /// Timeout for readiness (`/health`) after start.
    pub start_timeout: Duration,
    /// Timeout of a single transcription request.
    pub request_timeout: Duration,
    /// Silence gate; 0 = only reject recordings < 0.5 s.
    pub silence_peak: u32,
    /// Check before start that the port is free (tests with a stub on the port: `false`).
    pub port_precheck: bool,
    /// Live preview "last ~28 s every moment".
    pub live_preview: bool,
}

impl LocalConfig {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            server_path: cfg.local_server_path.clone(),
            model: cfg.local_model.clone(),
            threads: cfg.local_threads.max(1),
            port: cfg.local_port,
            language: cfg.language.clone(),
            idle: Duration::from_secs(cfg.local_idle_secs.max(1)),
            start_timeout: Duration::from_secs(120),
            request_timeout: Duration::from_secs(300),
            silence_peak: cfg.silence_peak,
            port_precheck: true,
            live_preview: true,
        }
    }

    /// Language for `-l` and requests: only an ISO code from [`crate::modes::valid_language`] (2–3 lowercase
    /// letters) — another value from the config file (e.g. `-x`, `pl --foo`) gives autodetection and never
    /// reaches the `whisper-server` argv (defence in depth; the GUI rejects it already on save).
    fn language(&self) -> Option<&str> {
        self.language
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty() && *l != "auto" && crate::modes::valid_language(Some(l)))
    }

    /// Whether `local_model` points to the default model (empty or the old default path), and not
    /// an explicit user file (TASK-84).
    pub fn uses_default_model(&self) -> bool {
        let m = self.model.trim();
        m.is_empty() || m == DEFAULT_MODEL
    }

    /// Model path after expanding `~/` — for the default model this is the OLD path
    /// (the migration source); [`Self::resolve_model`] is used to start the server.
    pub fn model_path(&self) -> PathBuf {
        expand_home(if self.model.trim().is_empty() {
            DEFAULT_MODEL
        } else {
            self.model.trim()
        })
    }

    /// Model path for `-m` (TASK-84, PC-012). Order: explicit `local_model` (unchanged) >
    /// Hugging Face cache > old path with a one-time migration to the cache
    /// ([`crate::model_cache::resolve`]). No default model = an error with the download command for the
    /// cache; a bad checksum = an error without deleting the file.
    pub fn resolve_model(&self, env: &CacheEnv) -> Result<PathBuf> {
        if !self.uses_default_model() {
            return Ok(self.model_path());
        }
        // the old path is computed from `env.home` (not from the global $HOME) — tests with an
        // injected environment do not touch the real home directory
        let legacy = env
            .home
            .as_ref()
            .zip(DEFAULT_MODEL.strip_prefix("~/"))
            .map(|(home, rest)| home.join(rest));
        match model_cache::resolve(&DEFAULT_SPEC, env, legacy.as_deref())? {
            Lookup::Found(p) => Ok(p),
            Lookup::Missing => Err(Error::Config(missing_default_model_message(env))),
        }
    }

    /// Base URL of the server.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

/// Message about a missing default model (TASK-84, PC-012): commands that write to the HF cache
/// with a pinned commit. The first — `hf` (huggingface_hub); the second — plain `curl` + a relative
/// symlink, without shell variables (works in both bash and fish on the Deck).
fn missing_default_model_message(env: &CacheEnv) -> String {
    let spec = &DEFAULT_SPEC;
    let name = spec.file_name();
    let Some(cache) = env.cache_dir() else {
        return format!(
            "brak modelu whisper.cpp {name}: nie ustalono katalogu cache Hugging Face (brak $HOME) \
             — ustaw HF_HOME albo local_model"
        );
    };
    let repo = model_cache::repo_dir(spec, &cache);
    let blob = model_cache::blob_path(spec, &cache);
    let snap = model_cache::snapshot_path(spec, &cache);
    let snap_dir = snap.parent().unwrap_or(&repo);
    if crate::lang::is_english() {
        return format!("speech model {name} is not downloaded yet — run `diktilo setup` in a terminal");
    }
    format!(
        "brak modelu whisper.cpp {name} we wspólnym cache Hugging Face ({cache}) — pobierz go \
         tam: `diktilo setup`, albo ręcznie z przypiętym commitem: `hf download {repo_id} {name} --revision {commit}` \
         (hf: `pip install -U huggingface_hub`) albo bez hf: \
         `mkdir -p {blobs} {snap_dir} && curl -L -C - -o {blob} {url} && \
         ln -s ../../blobs/{sha} {snap}` \
         (suma SHA-256 {sha}; kontrakt: PC-012). Albo ustaw local_model na własny plik",
        cache = cache.display(),
        repo_id = spec.repo,
        commit = spec.commit,
        blobs = repo.join("blobs").display(),
        snap_dir = snap_dir.display(),
        blob = blob.display(),
        url = spec.url(),
        sha = spec.sha256,
        snap = snap.display(),
    )
}

fn expand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Finds the binary: the configured path (if it exists) → the config name in `PATH`
/// (when without `/`) → `whisper-server` in `PATH`. None → an error with an installation hint.
pub fn resolve_server_path(configured: &str, path_env: Option<&OsStr>) -> Result<PathBuf> {
    let configured = configured.trim();
    let configured = if configured.is_empty() {
        DEFAULT_SERVER_PATH
    } else {
        configured
    };
    let mut names = Vec::new();
    if configured.contains('/') {
        let p = expand_home(configured);
        if is_executable(&p) {
            return Ok(p);
        }
    } else {
        names.push(configured);
    }
    names.push("whisper-server");
    if let Some(path) = path_env {
        for dir in std::env::split_paths(path) {
            for name in &names {
                let p = dir.join(name);
                if is_executable(&p) {
                    return Ok(p);
                }
            }
        }
    }
    Err(Error::Config(tr(
        format!(
            "nie znaleziono whisper-server (local_server_path = {configured:?}, szukano też w PATH). \
             Zainstaluj whisper.cpp przez Homebrew: `brew install whisper-cpp` \
             (na Decku binarka trafia do {DEFAULT_SERVER_PATH}) albo ustaw local_server_path"
        ),
        format!(
            "whisper-server not found (local_server_path = {configured:?}, also looked for in PATH). \
             Reinstall the Diktilo package, or install whisper.cpp yourself and set local_server_path"
        ),
    )))
}

/// Arguments of `whisper-server` (a list — never through a shell).
pub fn server_args(cfg: &LocalConfig, model: &Path) -> Vec<String> {
    vec![
        "-m".into(),
        model.to_string_lossy().into_owned(),
        "-l".into(),
        cfg.language().unwrap_or("auto").to_owned(),
        "-t".into(),
        cfg.threads.max(1).to_string(),
        "-nt".into(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        cfg.port.to_string(),
        "--inference-path".into(),
        INFERENCE_PATH.into(),
    ]
}

/// The start of the recording [ms] that does NOT count toward judging silence and made-up sentences: it contains our own
/// start signal (the speaker is audible in the microphone) and the click of the recording tool starting,
/// which inflate the peak to full scale and used to invalidate both gates. The audio still goes to the model
/// in full — this is only the evaluation window (diktilo.py cut 0.4 s here physically, while Rust keeps the speech).
pub const GATE_SKIP_MS: usize = 500;

/// Sample peak |sample| skipping the beginning ([`GATE_SKIP_MS`]; for short recordings at most
/// half, so that any speech is still visible).
pub fn gated_peak(pcm: &[i16], sample_rate: u32) -> u32 {
    let skip = (sample_rate as usize * GATE_SKIP_MS / 1000).min(pcm.len() / 2);
    pcm[skip..]
        .iter()
        .map(|s| s.unsigned_abs() as u32)
        .max()
        .unwrap_or(0)
}

/// Silence gate (`silent()` from diktilo.py): `true` = do not send to the model.
/// Silence = less than 0.5 s of audio or a sample peak |sample| (after skipping [`GATE_SKIP_MS`]) < `peak`
/// (`peak = 0` disables the threshold).
pub fn is_silent(pcm: &[i16], sample_rate: u32, peak: u32) -> bool {
    if pcm.len() < sample_rate as usize / 2 {
        return true;
    }
    gated_peak(pcm, sample_rate) < peak
}

/// Sample peak below which a known made-up sentence is judged made up (`HALLUCINATION_PEAK`
/// in diktilo.py): the same sentence spoken loudly stays.
pub const HALLUCINATION_PEAK: u32 = 3000;
/// Sentences that Whisper makes up on noise and silence.
const HALLUCINATIONS: &[&str] = &[
    "dziękuję za uwagę",
    "dziękuje za uwagę",
    "dzięki za uwagę",
    "dziękuję za oglądanie",
    "dziękuje za oglądanie",
    "dzięki za oglądanie",
    "dziękuję",
    "dziękuje",
    "do zobaczenia",
    "thank you",
    "thanks for watching",
];
const HALLUCINATION_PREFIXES: &[&str] = &[
    "napisy stworzone przez",
    "napisy wykonane przez",
    "tłumaczenie i napisy",
];

/// A known Whisper made-up sentence on a quiet recording (`hallucination()` from diktilo.py): text
/// without punctuation and letter case is on the list, and the recording peak < [`HALLUCINATION_PEAK`].
pub fn is_hallucination(text: &str, pcm: &[i16]) -> bool {
    let norm = text
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace() || *c == '_')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let known = HALLUCINATIONS.contains(&norm.as_str())
        || HALLUCINATION_PREFIXES.iter().any(|p| norm.starts_with(p));
    known && gated_peak(pcm, SAMPLE_RATE) < HALLUCINATION_PEAK
}

/// Removes `[…]` and `(…)` annotations (e.g. `[MUZYKA]`, `(cisza)`) and normalizes whitespace.
pub fn clean_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let close = match c {
            '[' => ']',
            '(' => ')',
            _ => {
                out.push(c);
                continue;
            }
        };
        // like the regex `\[[^\]]*\]`: without a closing bracket the character stays
        let rest: String = chars.clone().collect();
        match rest.find(close) {
            Some(end) => {
                let n = rest[..end].chars().count() + 1;
                for _ in 0..n {
                    chars.next();
                }
                out.push(' ');
            }
            None => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Proc {
    child: Child,
    stderr: Arc<Mutex<Vec<u8>>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl Proc {
    fn stderr_tail(&self) -> String {
        tail_text(&self.stderr)
    }

    /// After the process exits: gives the stderr thread a moment (≤ 500 ms) to drain the pipe to EOF.
    fn drain_stderr(&mut self) {
        let Some(h) = self.reader.take() else { return };
        let end = Instant::now() + Duration::from_millis(500);
        while !h.is_finished() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        if h.is_finished() {
            let _ = h.join();
        }
    }
}

fn tail_text(buf: &Arc<Mutex<Vec<u8>>>) -> String {
    let b = buf.lock().unwrap();
    String::from_utf8_lossy(&b).trim().to_owned()
}

fn kill_and_reap(mut p: Proc) {
    let pid = p.child.id();
    if matches!(p.child.try_wait(), Ok(None)) {
        let _ = p.child.kill();
    }
    let _ = p.child.wait(); // collects the status — no zombie
    tracing::info!(pid, "whisper-server zatrzymany");
}

struct State {
    proc: Option<Proc>,
    last_used: Instant,
}

/// Manager of the `whisper-server` process (shared by all recordings — `Arc`).
pub struct LocalEngine {
    cfg: LocalConfig,
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
    /// The server computes one request at a time.
    request: tokio::sync::Mutex<()>,
    /// Requests in progress — idle shutdown does not interrupt them.
    busy: AtomicUsize,
    reaper: AtomicBool,
    path_env: Option<std::ffi::OsString>,
    /// Environment variables that determine the Hugging Face cache (injected in tests, TASK-84).
    model_env: CacheEnv,
}

impl std::fmt::Debug for LocalEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalEngine")
            .field("cfg", &self.cfg)
            .field("running", &self.is_running())
            .finish()
    }
}

struct BusyGuard<'a>(&'a AtomicUsize);
impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl LocalEngine {
    pub fn new(cfg: LocalConfig) -> Arc<Self> {
        Self::with_clock(cfg, Arc::new(SystemClock))
    }

    pub fn from_config(cfg: &Config) -> Arc<Self> {
        Self::new(LocalConfig::from_config(cfg))
    }

    pub fn with_clock(cfg: LocalConfig, clock: Arc<dyn Clock>) -> Arc<Self> {
        Self::build(cfg, clock, CacheEnv::from_process())
    }

    /// Like [`Self::new`], but with an explicit Hugging Face cache environment (tests, TASK-84).
    pub fn with_model_env(cfg: LocalConfig, model_env: CacheEnv) -> Arc<Self> {
        Self::build(cfg, Arc::new(SystemClock), model_env)
    }

    fn build(cfg: LocalConfig, clock: Arc<dyn Clock>, model_env: CacheEnv) -> Arc<Self> {
        let now = clock.now();
        Arc::new(Self {
            cfg,
            clock,
            state: Mutex::new(State {
                proc: None,
                last_used: now,
            }),
            request: tokio::sync::Mutex::new(()),
            busy: AtomicUsize::new(0),
            reaper: AtomicBool::new(false),
            path_env: std::env::var_os("PATH"),
            model_env,
        })
    }

    pub fn config(&self) -> &LocalConfig {
        &self.cfg
    }

    /// PID of the running process (diagnostics, tests).
    pub fn pid(&self) -> Option<u32> {
        let mut st = self.state.lock().unwrap();
        Self::reap_exited(&mut st);
        st.proc.as_ref().map(|p| p.child.id())
    }

    pub fn is_running(&self) -> bool {
        self.pid().is_some()
    }

    /// Reaps a process that exited on its own (no zombies).
    fn reap_exited(st: &mut State) -> Option<String> {
        let exited = match st.proc.as_mut().map(|p| p.child.try_wait()) {
            Some(Ok(Some(status))) => Some(status.to_string()),
            Some(Err(e)) => Some(e.to_string()),
            _ => None,
        }?;
        let mut p = st.proc.take()?;
        p.drain_stderr();
        let tail = p.stderr_tail();
        kill_and_reap(p);
        Some(format!("{exited}; stderr: {tail}"))
    }

    fn touch(&self) {
        self.state.lock().unwrap().last_used = self.clock.now();
    }

    /// Starts `whisper-server` if it is not running (does not wait for readiness). Refreshes
    /// the inactivity counter. On the first call inside the tokio runtime it starts the idle-shutdown task.
    pub fn ensure_started(self: &Arc<Self>) -> Result<()> {
        self.start_reaper();
        let mut st = self.state.lock().unwrap();
        st.last_used = self.clock.now();
        if let Some(why) = Self::reap_exited(&mut st) {
            tracing::warn!("whisper-server zakończył się sam: {why}");
        }
        if st.proc.is_some() {
            return Ok(());
        }
        let server = resolve_server_path(&self.cfg.server_path, self.path_env.as_deref())?;
        // TASK-84 (PC-012): the default model from the HF cache (with migration of the old path); an explicit
        // `local_model` unchanged.
        let model = self.cfg.resolve_model(&self.model_env)?;
        if !model.is_file() {
            let name = model
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| DEFAULT_SPEC.file_name().into());
            return Err(Error::Config(format!(
                "brak modelu whisper.cpp: {} — pobierz go, np.: `curl -L -o {} \
                 https://huggingface.co/ggerganov/whisper.cpp/resolve/{}/{name}` \
                 albo ustaw local_model (model domyślny trzymamy w cache Hugging Face, PC-012)",
                model.display(),
                model.display(),
                DEFAULT_SPEC.commit
            )));
        }
        if self.cfg.port_precheck
            && std::net::TcpListener::bind(("127.0.0.1", self.cfg.port)).is_err()
        {
            return Err(Error::Config(format!(
                "port {} (local_port) jest zajęty — zmień local_port albo zamknij proces \
                 (np. osierocony whisper-server: `pkill -f 'whisper-server.*--port {}'`)",
                self.cfg.port, self.cfg.port
            )));
        }
        let args = server_args(&self.cfg, &model);
        tracing::info!(server = %server.display(), model = %model.display(), port = self.cfg.port, "uruchamiam whisper-server");
        let mut cmd = Command::new(&server);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = spawn_retry(&mut cmd).map_err(|e| {
            Error::Io(std::io::Error::new(
                e.kind(),
                format!("nie udało się uruchomić {}: {e}", server.display()),
            ))
        })?;
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let reader = child.stderr.take().map(|mut pipe| {
            let buf = stderr.clone();
            std::thread::spawn(move || {
                let mut chunk = [0u8; 4096];
                while let Ok(n) = pipe.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    let mut b = buf.lock().unwrap();
                    b.extend_from_slice(&chunk[..n]);
                    if b.len() > STDERR_TAIL {
                        let cut = b.len() - STDERR_TAIL;
                        b.drain(..cut);
                    }
                }
            })
        });
        st.proc = Some(Proc {
            child,
            stderr,
            reader,
        });
        Ok(())
    }

    /// Waits until the server answers `200` on `/health` (≤ `start_timeout`). A process that
    /// died, or an exceeded timeout → an error (the process is killed).
    pub async fn wait_ready(&self) -> Result<()> {
        let url = format!("{}/health", self.cfg.base_url());
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| Error::Http(e.to_string()))?;
        let deadline = tokio::time::Instant::now() + self.cfg.start_timeout;
        loop {
            {
                let mut st = self.state.lock().unwrap();
                if let Some(why) = Self::reap_exited(&mut st) {
                    let mut msg =
                        format!("whisper-server zakończył działanie przed gotowością ({why})");
                    if why.contains("inference-path") || why.contains("unknown argument") {
                        msg.push_str(
                            " — wersja whisper.cpp może być za stara (brak --inference-path): \
                             `brew upgrade whisper-cpp`",
                        );
                    }
                    return Err(Error::Http(msg));
                }
                if st.proc.is_none() {
                    return Err(Error::Http("whisper-server nie działa".into()));
                }
            }
            if let Ok(r) = client.get(&url).send().await {
                if r.status().is_success() {
                    // the port may have answered before our process died — check once more
                    let mut st = self.state.lock().unwrap();
                    if Self::reap_exited(&mut st).is_none() && st.proc.is_some() {
                        return Ok(());
                    }
                    return Err(Error::Http(
                        "whisper-server zakończył działanie, a port odpowiada — inny proces na local_port?".into(),
                    ));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                let tail = {
                    let mut st = self.state.lock().unwrap();
                    let tail = st.proc.as_ref().map(Proc::stderr_tail).unwrap_or_default();
                    if let Some(p) = st.proc.take() {
                        kill_and_reap(p);
                    }
                    tail
                };
                return Err(Error::Http(format!(
                    "whisper-server nie odpowiada na {url} po {:?} (proces zatrzymany); stderr: {tail}",
                    self.cfg.start_timeout
                )));
            }
            tokio::time::sleep(HEALTH_POLL).await;
        }
    }

    /// Transcription of PCM16 mono 24 kHz. Silence (the gate) → `""` without contacting the model.
    pub async fn transcribe(self: &Arc<Self>, pcm: &[i16]) -> Result<String> {
        if is_silent(pcm, SAMPLE_RATE, self.cfg.silence_peak) {
            tracing::debug!(samples = pcm.len(), "bramka ciszy: nie wysyłam do modelu");
            return Ok(String::new());
        }
        self.busy.fetch_add(1, Ordering::SeqCst);
        let _busy = BusyGuard(&self.busy);
        self.ensure_started()?;
        let _one = self.request.lock().await;
        self.wait_ready().await?;
        let mut rc = RealtimeConfig::new(self.cfg.base_url(), "whisper.cpp");
        rc.language = self.cfg.language().map(str::to_owned);
        rc.batch_timeout = self.cfg.request_timeout;
        let res = realtime::transcribe_batch(&rc, pcm).await;
        self.touch();
        res.map(|t| clean_text(&t))
            .map_err(|e| Error::Http(format!("whisper-server: {e}")))
    }

    /// Kills the process if it has been idle longer than `idle` (and nothing is in progress).
    /// `true` = stopped.
    pub fn reap_idle(&self) -> bool {
        if self.busy.load(Ordering::SeqCst) > 0 {
            return false;
        }
        let mut st = self.state.lock().unwrap();
        Self::reap_exited(&mut st);
        if st.proc.is_none() || self.clock.now().duration_since(st.last_used) < self.cfg.idle {
            return false;
        }
        tracing::info!("whisper-server bezczynny — zwalniam pamięć");
        if let Some(p) = st.proc.take() {
            kill_and_reap(p);
        }
        true
    }

    /// Stops the process (daemon shutdown). Safe to call repeatedly.
    pub fn shutdown(&self) {
        let p = self.state.lock().unwrap().proc.take();
        if let Some(p) = p {
            kill_and_reap(p);
        }
    }

    fn start_reaper(self: &Arc<Self>) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self.reaper.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak: Weak<Self> = Arc::downgrade(self);
        let clock = self.clock.clone();
        let every = (self.cfg.idle / 4).clamp(Duration::from_millis(10), Duration::from_secs(30));
        rt.spawn(async move {
            loop {
                clock.sleep(every).await;
                let Some(engine) = weak.upgrade() else { break };
                engine.reap_idle();
            }
        });
    }
}

impl Drop for LocalEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_retry(cmd: &mut Command) -> std::io::Result<Child> {
    let mut tries = 0;
    loop {
        match cmd.spawn() {
            Err(e) if e.raw_os_error() == Some(26) && tries < ETXTBSY_RETRIES => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            r => return r,
        }
    }
}

// ---------------------------------------------------------------------------
// Live preview: "last ~28 s every moment"
// ---------------------------------------------------------------------------

/// Live preview for the local engine (`_preview` from diktilo.py): every moment it transcribes
/// the tail of the recording (≤ [`PREVIEW_TAIL_SECS`]); one request at a time. Used by
/// `RealtimeSession` in local mode — `poll` from `poll_events()`.
pub struct LocalPreview {
    engine: Arc<LocalEngine>,
    task: Option<(JoinHandle<()>, oneshot::Receiver<Result<String>>)>,
    text: String,
    next_at: Option<Instant>,
}

impl LocalPreview {
    pub fn new(engine: Arc<LocalEngine>) -> Self {
        Self {
            engine,
            task: None,
            text: String::new(),
            next_at: None,
        }
    }

    pub fn engine(&self) -> &Arc<LocalEngine> {
        &self.engine
    }

    /// Last preview (with "… " when it covers only the tail of the recording).
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Receives a ready result and possibly orders the next preview. `true` = the text changed.
    pub fn poll(&mut self, pcm: &[i16]) -> bool {
        let mut changed = false;
        if let Some((_, rx)) = self.task.as_mut() {
            match rx.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return false,
                Ok(Ok(t)) => {
                    if !t.is_empty() && t != self.text {
                        self.text = t;
                        changed = true;
                    }
                }
                Ok(Err(e)) => tracing::debug!("podgląd lokalny: {e}"),
                Err(oneshot::error::TryRecvError::Closed) => {}
            }
            self.task = None;
            self.next_at = Some(self.engine.clock.now() + PREVIEW_PAUSE);
        }
        if !self.engine.cfg.live_preview || pcm.len() < PREVIEW_MIN_SAMPLES {
            return changed;
        }
        if self.next_at.is_some_and(|t| self.engine.clock.now() < t) {
            return changed;
        }
        let tail_len = PREVIEW_TAIL_SECS * SAMPLE_RATE as usize;
        let truncated = pcm.len() > tail_len;
        let tail = pcm[pcm.len().saturating_sub(tail_len)..].to_vec();
        let engine = self.engine.clone();
        let (tx, rx) = oneshot::channel();
        let handle = tokio::spawn(async move {
            let r = engine.transcribe(&tail).await.map(|t| {
                if truncated && !t.is_empty() {
                    format!("… {t}")
                } else {
                    t
                }
            });
            let _ = tx.send(r);
        });
        self.task = Some((handle, rx));
        changed
    }

    /// Aborts a preview in progress (before the final transcription).
    pub fn abort(&mut self) {
        if let Some((h, _)) = self.task.take() {
            h.abort();
        }
    }
}

impl Drop for LocalPreview {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_gate() {
        let rate = SAMPLE_RATE;
        assert!(is_silent(&[20_000; 100], rate, 600), "za krótkie");
        assert!(is_silent(&vec![300i16; rate as usize], rate, 600));
        assert!(!is_silent(&vec![-700i16; rate as usize], rate, 600));
        assert!(
            !is_silent(&vec![0i16; rate as usize], rate, 0),
            "0 = próg wyłączony"
        );
        let mut pcm = vec![0i16; rate as usize];
        pcm[rate as usize - 1] = i16::MIN; // without abs overflow
        assert!(!is_silent(&pcm, rate, 600));
    }

    #[test]
    fn clean_text_removes_annotations() {
        assert_eq!(
            clean_text(" [MUZYKA] Ala  ma (cisza) kota\n"),
            "Ala ma kota"
        );
        assert_eq!(clean_text("bez [domknięcia"), "bez [domknięcia");
        assert_eq!(clean_text("Zażółć gęślą jaźń"), "Zażółć gęślą jaźń");
    }

    #[test]
    fn args_are_a_list_with_openai_path() {
        let cfg = LocalConfig::from_config(&Config::default());
        let a = server_args(&cfg, Path::new("/m/ggml.bin"));
        assert_eq!(a[..2], ["-m", "/m/ggml.bin"]);
        assert!(a.windows(2).any(|w| w == ["--port", "18080"]));
        assert!(a.windows(2).any(|w| w == ["--host", "127.0.0.1"]));
        assert!(a
            .windows(2)
            .any(|w| w == ["--inference-path", INFERENCE_PATH]));
        assert!(a.windows(2).any(|w| w == ["-l", "auto"]));
    }

    #[test]
    fn language_from_file_is_allowlisted_before_argv() {
        // audit A2: `language` from the file (without GUI validation) must not bring an option into argv
        let mk = |l: &str| {
            let c = Config {
                language: Some(l.into()),
                ..Config::default()
            };
            server_args(&LocalConfig::from_config(&c), Path::new("/m/ggml.bin"))
        };
        assert!(mk("pl").windows(2).any(|w| w == ["-l", "pl"]));
        for bad in ["-x", "--help", "pl --foo", "PL", "polski", "p/l"] {
            let a = mk(bad);
            assert!(a.windows(2).any(|w| w == ["-l", "auto"]), "{bad}: {a:?}");
            assert!(!a.iter().any(|x| x.contains(bad)), "{bad}: {a:?}");
        }
    }

    #[test]
    fn default_model_expands_home() {
        let cfg = LocalConfig::from_config(&Config::default());
        assert!(!cfg.model_path().starts_with("~"));
        assert!(cfg.model_path().ends_with("ggml-large-v3-turbo-q5_0.bin"));
    }

    #[test]
    fn default_model_is_empty_or_legacy_path_only() {
        let mut cfg = LocalConfig::from_config(&Config::default());
        assert!(cfg.uses_default_model());
        cfg.model = "  ".into();
        assert!(cfg.uses_default_model());
        cfg.model = "~/inny/ggml-small.bin".into();
        assert!(!cfg.uses_default_model());
    }

    #[test]
    fn explicit_model_bypasses_the_cache() {
        // explicit local_model: path as in the config, HF cache not read at all (TASK-84)
        let mut cfg = LocalConfig::from_config(&Config::default());
        cfg.model = "/m/ggml-small.bin".into();
        let env = CacheEnv::default(); // without $HOME and variables: the cache does not exist
        assert_eq!(
            cfg.resolve_model(&env).unwrap(),
            PathBuf::from("/m/ggml-small.bin")
        );
    }

    #[test]
    fn missing_default_model_points_to_hf_cache_with_pinned_commit() {
        let root = std::env::temp_dir().join(format!("diktilo-le-miss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let env = CacheEnv {
            hf_home: Some(root.join("hf")),
            home: Some(root.join("home")),
            ..CacheEnv::default()
        };
        let cfg = LocalConfig::from_config(&Config::default());
        let e = cfg.resolve_model(&env).unwrap_err().to_string();
        assert!(e.contains("brak modelu"), "{e}");
        assert!(
            e.contains("hf download ggerganov/whisper.cpp ggml-large-v3-turbo-q5_0.bin --revision 5359861c739e955e79d9a303bcbc70fb988958b1"),
            "{e}"
        );
        assert!(
            e.contains(&root.join("hf/hub").display().to_string()),
            "{e}"
        );
        assert!(
            e.contains("models--ggerganov--whisper.cpp/blobs/394221709cd5"),
            "{e}"
        );
        assert!(e.contains("PC-012"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_server_hints_homebrew() {
        let e = resolve_server_path("/nie/ma/whisper-server", Some(OsStr::new("/nie/ma")))
            .unwrap_err()
            .to_string();
        assert!(e.contains("brew install whisper-cpp"), "{e}");
    }

    #[test]
    fn start_click_does_not_defeat_the_gates() {
        let rate = SAMPLE_RATE;
        // 3 s of silence with a full-scale 20 ms click at 22 ms (like at the start of Deck recordings)
        let mut pcm = vec![0i16; rate as usize * 3];
        for s in pcm.iter_mut().skip(528).take(480) {
            *s = i16::MAX;
        }
        assert!(is_silent(&pcm, rate, 600), "trzask na starcie to wciąż cisza");
        assert!(is_hallucination("Dziękuje za oglądanie!", &pcm));
        // real speech after the first 0.5 s still passes
        for s in pcm.iter_mut().skip(rate as usize).take(2000) {
            *s = 5000;
        }
        assert!(!is_silent(&pcm, rate, 600));
        assert!(!is_hallucination("Dziękuje za oglądanie!", &pcm));
    }

    #[test]
    fn hallucination_only_on_quiet_audio() {
        let quiet = vec![800i16; 24_000];
        let loud = vec![9000i16; 24_000];
        assert!(is_hallucination("Dziękuje za oglądanie!", &quiet));
        assert!(is_hallucination("  Dziękuję. ", &quiet));
        assert!(is_hallucination("Napisy stworzone przez społeczność Amara.org", &quiet));
        assert!(!is_hallucination("Dziękuje za oglądanie!", &loud), "głośno wypowiedziane zostaje");
        assert!(!is_hallucination("Dziękuję Ci za pomoc z Herdrem", &quiet), "tylko całe znane zdania");
        assert!(!is_hallucination("", &quiet));
    }
}
