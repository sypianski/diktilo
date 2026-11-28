//! Silnik lokalny: whisper.cpp (`whisper-server`) jako alternatywa dla speaches — TASK-48.
//!
//! Port klasy `Whisper` z `~/aparati/steamdeck/diktilo-deck/diktilo.py`:
//! - proces `whisper-server` startuje przy pierwszym nagraniu ([`LocalEngine::ensure_started`]
//!   wołane już na początku nagrania — model ładuje się, gdy użytkownik mówi);
//! - gotowość = `GET /health` → 200 (serwer ładuje model PRZED `listen`, więc odpowiedź
//!   oznacza gotowy model), z limitem `start_timeout`; proces, który padł, daje błąd z ogonem
//!   jego stderr;
//! - po `idle` bezczynności (domyślnie 300 s, jak `DIKTILO_SERVER_IDLE`) proces jest
//!   zabijany — model zajmuje ~1 GB pamięci dzielonej z grami;
//! - jedno zapytanie naraz (serwer i tak liczy sekwencyjnie);
//! - **bramka ciszy** ([`is_silent`]): nagrania krótsze niż 0,5 s albo o szczycie poniżej
//!   `silence_peak` nie trafiają do modelu — Whisper „słyszy” w ciszy zmyślone zdania;
//! - tekst czyszczony z adnotacji `[MUZYKA]`, `(cisza)` itp. ([`clean_text`]).
//!
//! **Ścieżka HTTP**: `whisper-server` ma opcję `--inference-path` (domyślnie `/inference`);
//! uruchamiamy go z `--inference-path /v1/audio/transcriptions`. Pola multipart
//! (`file`, `response_format=json`, `language`) i odpowiedź `{"text": …}` są zgodne
//! z OpenAI, a dekoder audio (miniaudio) sam resampluje WAV do 16 kHz mono — więc
//! transkrypcję robi istniejący klient batch [`crate::realtime::transcribe_batch`]
//! (WAV 24 kHz; pole `model` serwer ignoruje).
//!
//! Bezpieczeństwo procesu: argumenty jako lista (nigdy `sh -c`), stdin/stdout → `/dev/null`,
//! stderr drenowany wątkiem (ostatnie ~8 KiB do komunikatów błędów), `kill` + `wait` przy
//! wygaszeniu, [`LocalEngine::shutdown`] i `Drop` (brak zombie), serwer tylko na `127.0.0.1`.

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
use crate::model_cache::{self, CacheEnv, Lookup, DEFAULT_SPEC};
use crate::realtime::{self, RealtimeConfig, SAMPLE_RATE};

/// Silnik transkrypcji (`engine` w configu).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    /// Serwer speaches (realtime WS + fallback batch) — domyślny.
    #[default]
    Speaches,
    /// Lokalny `whisper-server` (whisper.cpp).
    Local,
    /// Speaches, gdy osiągalny (próba TCP przy każdym nagraniu), a bez niego lokalny
    /// `whisper-server`. Dla Decka: serwer pod `https://…ts.net/speaches/v1` (port 443),
    /// poza domem/tailnetem offline.
    Auto,
}

/// Domyślna ścieżka binarki z Homebrew na Decku.
pub const DEFAULT_SERVER_PATH: &str = "/home/linuxbrew/.linuxbrew/bin/whisper-server";
/// Domyślna wartość `local_model` = STARA ścieżka modelu (ten sam plik, którego używa stara
/// usługa Python). Od TASK-84 (PC-012) pusta wartość i ta stała oznaczają „model domyślny”:
/// szukany w cache Hugging Face ([`crate::model_cache::DEFAULT_SPEC`]), a ta ścieżka jest tylko
/// źródłem jednorazowej migracji. Każda inna wartość to jawny plik użytkownika (bez zmian).
pub const DEFAULT_MODEL: &str = "~/.local/share/diktilo/ggml-large-v3-turbo-q5_0.bin";
/// Domyślny port — inny niż `DIKTILO_PORT` starej usługi (8177), żeby obie mogły działać.
pub const DEFAULT_PORT: u16 = 18080;
pub const DEFAULT_THREADS: u32 = 6;
pub const DEFAULT_IDLE_SECS: u64 = 300;
/// Szczyt próbki (skala do 32767), poniżej którego nagranie uznajemy za ciszę.
pub const DEFAULT_SILENCE_PEAK: u32 = 600;
/// Ścieżka zgodna z OpenAI, pod którą wystawiamy inferencję.
pub const INFERENCE_PATH: &str = "/v1/audio/transcriptions";

/// Podgląd na żywo: ostatnie tyle sekund (Whisper liczy okna po 30 s).
pub const PREVIEW_TAIL_SECS: usize = 28;
/// Podgląd startuje, gdy nagranie ma co najmniej tyle audio.
pub const PREVIEW_MIN_SAMPLES: usize = SAMPLE_RATE as usize * 3 / 2;
/// Przerwa między kolejnymi podglądami (jak `time.sleep(0.3)` w diktilo.py).
pub const PREVIEW_PAUSE: Duration = Duration::from_millis(300);

const STDERR_TAIL: usize = 8 * 1024;
const HEALTH_POLL: Duration = Duration::from_millis(200);
const ETXTBSY_RETRIES: u32 = 50;

/// Ustawienia silnika lokalnego.
#[derive(Debug, Clone)]
pub struct LocalConfig {
    /// `local_server_path`: pełna ścieżka albo sama nazwa (szukana w `PATH`).
    pub server_path: String,
    /// `local_model`: plik `ggml-*.bin` (`~/` rozwijane). Puste albo [`DEFAULT_MODEL`] = model
    /// domyślny z cache Hugging Face (TASK-84, PC-012).
    pub model: String,
    pub threads: u32,
    pub port: u16,
    /// Kod języka; `None`/pusty/`auto` = autodetekcja.
    pub language: Option<String>,
    /// Bezczynność, po której proces jest zabijany.
    pub idle: Duration,
    /// Limit oczekiwania na gotowość (`/health`) po starcie.
    pub start_timeout: Duration,
    /// Limit jednego zapytania transkrypcji.
    pub request_timeout: Duration,
    /// Bramka ciszy; 0 = tylko odrzucanie nagrań < 0,5 s.
    pub silence_peak: u32,
    /// Sprawdzenie przed startem, że port jest wolny (testy z atrapą na porcie: `false`).
    pub port_precheck: bool,
    /// Podgląd na żywo „ostatnie ~28 s co chwilę”.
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

    /// Język dla `-l` i zapytań: tylko kod ISO z [`crate::modes::valid_language`] (2–3 małe
    /// litery) — inna wartość z pliku configu (np. `-x`, `pl --foo`) daje autodetekcję, nigdy
    /// nie trafia do argv `whisper-server` (obrona w głębi; GUI odrzuca ją już przy zapisie).
    fn language(&self) -> Option<&str> {
        self.language
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty() && *l != "auto" && crate::modes::valid_language(Some(l)))
    }

    /// Czy `local_model` wskazuje model domyślny (pusty albo stara domyślna ścieżka), a nie
    /// jawny plik użytkownika (TASK-84).
    pub fn uses_default_model(&self) -> bool {
        let m = self.model.trim();
        m.is_empty() || m == DEFAULT_MODEL
    }

    /// Ścieżka modelu po rozwinięciu `~/` — dla modelu domyślnego to STARA ścieżka
    /// (źródło migracji); do uruchomienia serwera służy [`Self::resolve_model`].
    pub fn model_path(&self) -> PathBuf {
        expand_home(if self.model.trim().is_empty() {
            DEFAULT_MODEL
        } else {
            self.model.trim()
        })
    }

    /// Ścieżka modelu do `-m` (TASK-84, PC-012). Kolejność: jawne `local_model` (bez zmian) >
    /// cache Hugging Face > stara ścieżka z jednorazową migracją do cache
    /// ([`crate::model_cache::resolve`]). Brak modelu domyślnego = błąd z poleceniem pobrania do
    /// cache; zła suma = błąd bez kasowania pliku.
    pub fn resolve_model(&self, env: &CacheEnv) -> Result<PathBuf> {
        if !self.uses_default_model() {
            return Ok(self.model_path());
        }
        // stara ścieżka liczona od `env.home` (a nie od globalnego $HOME) — testy ze
        // wstrzykniętym środowiskiem nie dotykają prawdziwego katalogu domowego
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

    /// Bazowy URL serwera.
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

/// Komunikat o braku modelu domyślnego (TASK-84, PC-012): polecenia zapisujące do cache HF
/// z przypiętym commitem. Pierwsze — `hf` (huggingface_hub); drugie — czysty `curl` + symlink
/// względny, bez zmiennych powłoki (działa i w bash, i w fish na Decku).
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
    format!(
        "brak modelu whisper.cpp {name} we wspólnym cache Hugging Face ({cache}) — pobierz go \
         tam z przypiętym commitem: `hf download {repo_id} {name} --revision {commit}` \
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

/// Znajduje binarkę: skonfigurowana ścieżka (jeśli istnieje) → nazwa z configu w `PATH`
/// (gdy bez `/`) → `whisper-server` w `PATH`. Brak → błąd z podpowiedzią instalacji.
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
    Err(Error::Config(format!(
        "nie znaleziono whisper-server (local_server_path = {configured:?}, szukano też w PATH). \
         Zainstaluj whisper.cpp przez Homebrew: `brew install whisper-cpp` \
         (na Decku binarka trafia do {DEFAULT_SERVER_PATH}) albo ustaw local_server_path"
    )))
}

/// Argumenty `whisper-server` (lista — nigdy przez powłokę).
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

/// Początek nagrania [ms], który NIE liczy się do oceny ciszy i zmyślonych zdań: tam trafia własny
/// sygnał startowy (głośnik słychać w mikrofonie) i trzask startu narzędzia nagrywającego,
/// które zawyżają szczyt do pełnej skali i unieważniały obie bramki. Dźwięk i tak idzie do modelu
/// w całości — to tylko okno oceny (diktilo.py obcinał tu 0,4 s fizycznie, a Rust zachowuje mowę).
pub const GATE_SKIP_MS: usize = 500;

/// Szczyt |próbki| z pominięciem początku ([`GATE_SKIP_MS`]; dla krótkich nagrań najwyżej
/// połowy, żeby jakakolwiek mowa wciąż była widoczna).
pub fn gated_peak(pcm: &[i16], sample_rate: u32) -> u32 {
    let skip = (sample_rate as usize * GATE_SKIP_MS / 1000).min(pcm.len() / 2);
    pcm[skip..]
        .iter()
        .map(|s| s.unsigned_abs() as u32)
        .max()
        .unwrap_or(0)
}

/// Bramka ciszy (`silent()` z diktilo.py): `true` = nie wysyłać do modelu.
/// Cisza = mniej niż 0,5 s audio albo szczyt |próbki| (po pominięciu [`GATE_SKIP_MS`]) < `peak`
/// (`peak = 0` wyłącza próg).
pub fn is_silent(pcm: &[i16], sample_rate: u32, peak: u32) -> bool {
    if pcm.len() < sample_rate as usize / 2 {
        return true;
    }
    gated_peak(pcm, sample_rate) < peak
}

/// Szczyt próbki, poniżej którego znane zmyślone zdanie uznajemy za zmyślone (`HALLUCINATION_PEAK`
/// w diktilo.py): to samo zdanie wypowiedziane głośno zostaje.
pub const HALLUCINATION_PEAK: u32 = 3000;
/// Zdania, które Whisper zmyśla na szumie i ciszy.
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

/// Znane zmyślone zdanie Whispera na cichym nagraniu (`hallucination()` z diktilo.py): tekst
/// bez interpunkcji i wielkości liter jest na liście, a szczyt nagrania < [`HALLUCINATION_PEAK`].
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

/// Usuwa adnotacje `[…]` i `(…)` (np. `[MUZYKA]`, `(cisza)`) i normalizuje białe znaki.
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
        // jak regex `\[[^\]]*\]`: bez domknięcia znak zostaje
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

    /// Po wyjściu procesu: daje wątkowi stderr chwilę (≤ 500 ms) na dobranie potoku do EOF.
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
    let _ = p.child.wait(); // zbiera status — brak zombie
    tracing::info!(pid, "whisper-server zatrzymany");
}

struct State {
    proc: Option<Proc>,
    last_used: Instant,
}

/// Zarządca procesu `whisper-server` (współdzielony przez wszystkie nagrania — `Arc`).
pub struct LocalEngine {
    cfg: LocalConfig,
    clock: Arc<dyn Clock>,
    state: Mutex<State>,
    /// Serwer liczy jedno zapytanie naraz.
    request: tokio::sync::Mutex<()>,
    /// Zapytania w toku — wygaszanie ich nie przerywa.
    busy: AtomicUsize,
    reaper: AtomicBool,
    path_env: Option<std::ffi::OsString>,
    /// Zmienne środowiska wyznaczające cache Hugging Face (wstrzykiwane w testach, TASK-84).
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

    /// Jak [`Self::new`], ale z jawnym środowiskiem cache Hugging Face (testy, TASK-84).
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

    /// PID działającego procesu (diagnostyka, testy).
    pub fn pid(&self) -> Option<u32> {
        let mut st = self.state.lock().unwrap();
        Self::reap_exited(&mut st);
        st.proc.as_ref().map(|p| p.child.id())
    }

    pub fn is_running(&self) -> bool {
        self.pid().is_some()
    }

    /// Zbiera proces, który zakończył się sam (bez zombie).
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

    /// Uruchamia `whisper-server`, jeśli nie działa (nie czeka na gotowość). Odświeża
    /// licznik bezczynności. Przy pierwszym wywołaniu w runtime tokio startuje wygaszacz.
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
        // TASK-84 (PC-012): model domyślny z cache HF (z migracją starej ścieżki); jawne
        // `local_model` bez zmian.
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

    /// Czeka, aż serwer odpowie `200` na `/health` (≤ `start_timeout`). Proces, który
    /// padł, albo przekroczony limit → błąd (proces zabity).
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
                    // port mógł odpowiedzieć, zanim nasz proces padł — sprawdź jeszcze raz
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

    /// Transkrypcja PCM16 mono 24 kHz. Cisza (bramka) → `""` bez kontaktu z modelem.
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

    /// Zabija proces, jeśli bezczynny dłużej niż `idle` (i nic nie jest w toku).
    /// `true` = zatrzymano.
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

    /// Zatrzymuje proces (zamknięcie demona). Bezpieczne wielokrotnie.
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
// Podgląd na żywo: „ostatnie ~28 s co chwilę”
// ---------------------------------------------------------------------------

/// Podgląd na żywo dla silnika lokalnego (`_preview` z diktilo.py): co chwilę transkrybuje
/// końcówkę nagrania (≤ [`PREVIEW_TAIL_SECS`]); jedno zapytanie naraz. Używany przez
/// `RealtimeSession` w trybie lokalnym — `poll` z `poll_events()`.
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

    /// Ostatni podgląd (z „… ”, gdy obejmuje tylko końcówkę nagrania).
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Odbiera gotowy wynik i ewentualnie zleca następny podgląd. `true` = tekst się zmienił.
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

    /// Przerywa podgląd w toku (przed transkrypcją końcową).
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
        pcm[rate as usize - 1] = i16::MIN; // bez przepełnienia abs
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
        // audyt A2: `language` z pliku (bez walidacji GUI) nie może wnieść opcji do argv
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
        // jawne local_model: ścieżka jak w configu, cache HF w ogóle nieczytany (TASK-84)
        let mut cfg = LocalConfig::from_config(&Config::default());
        cfg.model = "/m/ggml-small.bin".into();
        let env = CacheEnv::default(); // bez $HOME i zmiennych: cache nie istnieje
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
        // 3 s ciszy z pełnoskalowym trzaskiem 20 ms po 22 ms (jak na początku nagrań z Decka)
        let mut pcm = vec![0i16; rate as usize * 3];
        for s in pcm.iter_mut().skip(528).take(480) {
            *s = i16::MAX;
        }
        assert!(is_silent(&pcm, rate, 600), "trzask na starcie to wciąż cisza");
        assert!(is_hallucination("Dziękuje za oglądanie!", &pcm));
        // prawdziwa mowa po pierwszych 0,5 s nadal przechodzi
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
