//! Nagrywanie mikrofonu i resampling do PCM16 mono 24 kHz (TASK-39).
//!
//! Dwie niezależne części:
//! * [`Resampler`] — czysty Rust, strumieniowy: dowolna częstotliwość i liczba kanałów
//!   → 24 kHz mono (`i16`). Plus minimalne helpery WAV ([`wav_bytes`], [`parse_wav`]).
//! * [`Recorder`] — backend przechwytywania jako **podproces** (`pw-record` → `parec` →
//!   `arecord`, wykrywany w runtime), czytany ze stdout i dzielony na chunki 20–100 ms.
//!   Bez linkowania bibliotek systemowych.
//!
//! Tokio w `Cargo.toml` nie ma feature'u `process`, więc podproces jest obsługiwany przez
//! `std::process` + wątek czytający, który wysyła chunki nieograniczonym kanałem
//! `tokio::sync::mpsc` (bez czekania na odbiorcę), oraz wątek drenujący stderr.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::error::{Error, Result};

/// Docelowa częstotliwość próbkowania (wymaga jej `realtime::send_audio`).
pub const TARGET_RATE: u32 = 24_000;

/// Fragment PCM 16-bit mono 24 kHz.
pub type PcmChunk = Vec<i16>;

// ---------------------------------------------------------------------------
// Resampler
// ---------------------------------------------------------------------------

/// Liczba odczepów filtra dolnoprzepustowego (nieparzysta) używanego przy decymacji.
const FIR_TAPS: usize = 63;

/// Strumieniowy konwerter: `N` kanałów @ `in_rate` → mono @ 24 kHz.
///
/// Etapy: downmix (średnia kanałów) → (tylko gdy `in_rate > 24 kHz`) filtr FIR
/// dolnoprzepustowy → interpolacja liniowa. Stan (historia filtra, niedokończona ramka,
/// pozycja ułamkowa) przechodzi między wywołaniami [`Resampler::process`], więc wynik
/// chunkami jest identyczny z wynikiem „na raz” (brak trzasków na granicach).
pub struct Resampler {
    channels: usize,
    /// Krok w próbkach wejściowych na jedną próbkę wyjściową (`in_rate / 24000`).
    step: f64,
    taps: Vec<f32>,
    /// Ostatnie `taps.len() - 1` próbek mono (kontekst filtra).
    hist: Vec<f32>,
    /// Niepełna ramka z końca poprzedniego wywołania.
    pending: Vec<i16>,
    /// Przefiltrowane próbki mono, jeszcze nie w pełni zużyte przez interpolator.
    buf: Vec<f32>,
    /// Ile próbek odrzuciliśmy z początku `buf` (pozycja bezwzględna = `consumed + indeks`).
    consumed: u64,
    out_count: u64,
}

impl Resampler {
    /// `in_rate` w Hz (>0), `channels` ≥ 1.
    pub fn new(in_rate: u32, channels: u16) -> Result<Self> {
        if in_rate == 0 || channels == 0 {
            return Err(Error::Config(format!(
                "resampler: nieprawidłowy format wejścia ({in_rate} Hz, {channels} kan.)"
            )));
        }
        let taps = if in_rate > TARGET_RATE {
            lowpass_taps(in_rate)
        } else {
            vec![1.0]
        };
        Ok(Self {
            channels: channels as usize,
            step: f64::from(in_rate) / f64::from(TARGET_RATE),
            hist: vec![0.0; taps.len() - 1],
            taps,
            pending: Vec::new(),
            buf: Vec::new(),
            consumed: 0,
            out_count: 0,
        })
    }

    /// Przetwarza kolejny kawałek **przeplecionych** próbek wejściowych (dowolnej długości;
    /// niepełna ramka jest zachowana do następnego wywołania).
    pub fn process(&mut self, input: &[i16]) -> Vec<i16> {
        self.pending.extend_from_slice(input);
        let frames = self.pending.len() / self.channels;
        let used = frames * self.channels;
        let mono: Vec<f32> = self.pending[..used]
            .chunks_exact(self.channels)
            .map(|f| {
                f.iter().map(|&s| f32::from(s)).sum::<f32>() / (self.channels as f32 * 32768.0)
            })
            .collect();
        self.pending.drain(..used);

        // Filtr FIR (identyczność przy jednym odczepie 1.0).
        let n = self.taps.len();
        if n == 1 {
            self.buf.extend_from_slice(&mono);
        } else {
            let mut ext = std::mem::take(&mut self.hist);
            ext.extend_from_slice(&mono);
            for i in 0..mono.len() {
                // ext[i + n - 1] to bieżąca próbka; splot z symetrycznymi odczepami.
                let acc: f32 = self
                    .taps
                    .iter()
                    .zip(ext[i..i + n].iter().rev())
                    .map(|(t, x)| t * x)
                    .sum();
                self.buf.push(acc);
            }
            self.hist = ext.split_off(ext.len() - (n - 1));
        }

        // Interpolacja liniowa.
        let mut out = Vec::with_capacity((mono.len() as f64 / self.step) as usize + 1);
        loop {
            let pos = self.out_count as f64 * self.step - self.consumed as f64;
            let i = pos.floor() as usize;
            let frac = (pos - i as f64) as f32;
            // Próbka wypada dokładnie na wejściowej (frac == 0) → nie czekamy na następną.
            if i >= self.buf.len() || (frac > 0.0 && i + 1 >= self.buf.len()) {
                break;
            }
            let next = self.buf.get(i + 1).copied().unwrap_or(self.buf[i]);
            let v = self.buf[i] * (1.0 - frac) + next * frac;
            out.push((v * 32768.0).round().clamp(-32768.0, 32767.0) as i16);
            self.out_count += 1;
        }
        let next = (self.out_count as f64 * self.step - self.consumed as f64).floor() as usize;
        let drop = next.min(self.buf.len());
        self.buf.drain(..drop);
        self.consumed += drop as u64;
        out
    }
}

/// Filtr sinc z oknem Hamminga, odcięcie ≈ 0,9 · (24 kHz / 2), znormalizowany do wzmocnienia 1 w DC.
fn lowpass_taps(in_rate: u32) -> Vec<f32> {
    let fc = 0.9 * 0.5 * f64::from(TARGET_RATE) / f64::from(in_rate); // cykle/próbkę
    let m = (FIR_TAPS - 1) as f64 / 2.0;
    let mut t: Vec<f64> = (0..FIR_TAPS)
        .map(|k| {
            let x = k as f64 - m;
            let sinc = if x == 0.0 {
                2.0 * fc
            } else {
                (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x)
            };
            let w =
                0.54 - 0.46 * (2.0 * std::f64::consts::PI * k as f64 / (FIR_TAPS - 1) as f64).cos();
            sinc * w
        })
        .collect();
    let sum: f64 = t.iter().sum();
    t.iter_mut().for_each(|v| *v /= sum);
    t.into_iter().map(|v| v as f32).collect()
}

/// Wygodny wariant „na raz” (WAV, testy).
pub fn resample_all(input: &[i16], in_rate: u32, channels: u16) -> Result<Vec<i16>> {
    Ok(Resampler::new(in_rate, channels)?.process(input))
}

// ---------------------------------------------------------------------------
// WAV (minimalny RIFF PCM16)
// ---------------------------------------------------------------------------

/// Buduje plik WAV PCM16 z przeplecionych próbek.
pub fn wav_bytes(samples: &[i16], rate: u32, channels: u16) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut v = Vec::with_capacity(44 + samples.len() * 2);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
    v.extend_from_slice(&(channels * 2).to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    v.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
    v
}

/// Parsuje WAV PCM16 → `(rate, channels, próbki)`. Pomija obce chunki (LIST itd.).
pub fn parse_wav(bytes: &[u8]) -> Result<(u32, u16, Vec<i16>)> {
    let bad = |m: &str| Error::Config(format!("WAV: {m}"));
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(bad("brak nagłówka RIFF/WAVE"));
    }
    let (mut rate, mut channels) = (0u32, 0u16);
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = pos + 8;
        let end = (body + len).min(bytes.len());
        if id == b"fmt " && end - body >= 16 {
            let fmt = u16::from_le_bytes([bytes[body], bytes[body + 1]]);
            channels = u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]);
            rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().unwrap());
            let bits = u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]);
            if fmt != 1 || bits != 16 {
                return Err(bad("obsługiwany tylko PCM 16-bit"));
            }
        } else if id == b"data" {
            if rate == 0 || channels == 0 {
                return Err(bad("chunk data przed fmt"));
            }
            let samples = bytes[body..end]
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]))
                .collect();
            return Ok((rate, channels, samples));
        }
        pos = body + len + (len & 1);
    }
    Err(bad("brak chunka data"))
}

// ---------------------------------------------------------------------------
// Backend przechwytywania (podproces)
// ---------------------------------------------------------------------------

/// Zmienna środowiskowa: ścieżka własnego narzędzia przechwytującego (nadpisuje wykrywanie;
/// używane przez testy z „fałszywym narzędziem” i do debugowania). Narzędzie ma pisać
/// PCM16 LE mono 24 kHz na stdout; dostaje urządzenie jako jedyny argument (jeśli ustawione).
pub const TOOL_ENV: &str = "DIKTILO_AUDIO_TOOL";

/// Polecenie przechwytujące wraz z formatem strumienia, jaki produkuje.
#[derive(Debug, Clone)]
pub struct CaptureCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Format surowego strumienia na stdout (PCM16 LE). Gdy ≠ 24 kHz mono, Recorder
    /// przepuszcza go przez [`Resampler`].
    pub rate: u32,
    pub channels: u16,
}

fn find_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(name)).find(|c| c.is_file())
}

/// Wykrywa dostępne narzędzie: `DIKTILO_AUDIO_TOOL` → `pw-record` → `parec` → `arecord`
/// (szukane w `PATH`). Brak jakiegokolwiek → czytelny błąd.
pub fn detect_capture_command(device: Option<&str>) -> Result<CaptureCommand> {
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    detect_capture_command_in(std::env::var_os(TOOL_ENV), &dirs, device)
}

/// Jak [`detect_capture_command`], ale z jawnym nadpisaniem narzędzia i listą katalogów
/// (testy — bez dotykania globalnego `PATH` procesu).
///
/// Wszystkie trzy narzędzia muszą pisać **surowe** PCM16 LE na stdout:
/// * `pw-record` (pw-cat) bez `--raw` przy wyjściu `-` zapisuje kontener Sun AU (nagłówek +
///   próbki big-endian) przez libsndfile — `--raw` jest obowiązkowe, i to przed `-`;
/// * `parec` (pacat) jest surowy domyślnie, ale `--raw` podajemy jawnie (dowiązanie pod
///   nazwą `parecord` domyślnie zapisuje plik formatowany);
/// * `arecord` — `-t raw`.
///
/// Urządzenie (`device`, pusty napis = domyślne) jest sprawdzane PRZED zbudowaniem polecenia
/// przez [`crate::config::is_safe_audio_device`] — niezależnie od źródła (plik configu, GUI,
/// env). Ciąg ALSA w rodzaju `tee:null,|polecenie,raw` / `file:/ścieżka` w `arecord -D`
/// uruchomiłby polecenie albo nadpisał plik, więc niebezpieczne urządzenie → `Error::Config`
/// i żaden podproces nie startuje.
pub fn detect_capture_command_in(
    tool_override: Option<std::ffi::OsString>,
    dirs: &[PathBuf],
    device: Option<&str>,
) -> Result<CaptureCommand> {
    let device = device.filter(|d| !d.is_empty());
    if device.is_some_and(|d| !crate::config::is_safe_audio_device(d)) {
        return Err(Error::Config(format!(
            "audio_device: {}",
            crate::config::AUDIO_DEVICE_MESSAGE
        )));
    }
    let r = TARGET_RATE;
    if let Some(tool) = tool_override {
        return Ok(CaptureCommand {
            program: tool.into(),
            args: device.map(|d| vec![d.to_string()]).unwrap_or_default(),
            rate: r,
            channels: 1,
        });
    }
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    if let Some(program) = find_in(dirs, "pw-record") {
        let mut args = s(&[
            "--raw",
            "--rate",
            "24000",
            "--channels",
            "1",
            "--format",
            "s16",
        ]);
        if let Some(d) = device {
            args.extend(s(&["--target", d]));
        }
        args.push("-".into());
        return Ok(CaptureCommand {
            program,
            args,
            rate: r,
            channels: 1,
        });
    }
    if let Some(program) = find_in(dirs, "parec") {
        let mut args = s(&["--raw", "--rate=24000", "--channels=1", "--format=s16le"]);
        if let Some(d) = device {
            args.push(format!("--device={d}"));
        }
        return Ok(CaptureCommand {
            program,
            args,
            rate: r,
            channels: 1,
        });
    }
    if let Some(program) = find_in(dirs, "arecord") {
        let mut args = s(&["-f", "S16_LE", "-r", "24000", "-c", "1", "-t", "raw", "-q"]);
        if let Some(d) = device {
            args.extend(s(&["-D", d]));
        }
        return Ok(CaptureCommand {
            program,
            args,
            rate: r,
            channels: 1,
        });
    }
    Err(Error::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "brak narzędzia do nagrywania: zainstaluj/udostępnij `pw-record` (PipeWire), `parec` \
         (PulseAudio) lub `arecord` (ALSA), albo ustaw DIKTILO_AUDIO_TOOL",
    )))
}

/// Maksymalny czas oczekiwania `stop()` na zakończenie wątku czytającego.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// Po `stop()` wątek dobiera z potoku to, co narzędzie już nagrało (do EOF), ale nie dłużej
/// niż tyle — na wypadek procesu potomnego, który trzyma stdout otwarte i dalej pisze.
const DRAIN_AFTER_KILL: Duration = Duration::from_millis(500);
/// Ile ostatnich bajtów stderr narzędzia trzymamy do komunikatu błędu.
const STDERR_TAIL: usize = 8 * 1024;

/// Aktywne nagrywanie: chunki PCM16 mono 24 kHz odbierasz przez [`Recorder::recv`].
///
/// Kanał chunków jest **nieograniczony**: wątek czytający nigdy nie czeka na odbiorcę, więc
/// `stop()` nie może się zakleszczyć z niedrenowanym kanałem (TASK-45/A2). Pamięć jest
/// ograniczona tempem narzędzia (24 kHz × 2 B ≈ 48 KB/s) i bezpiecznikiem długości nagrania.
pub struct Recorder {
    rx: mpsc::UnboundedReceiver<PcmChunk>,
    child: Arc<Mutex<Child>>,
    /// Chwila `stop()`/`drop` (ustawiona = nagrywanie przerwane przez nas).
    killed: Arc<OnceLock<Instant>>,
    reader: Option<JoinHandle<Option<String>>>,
}

impl Recorder {
    /// Wykrywa narzędzie i startuje nagrywanie (`audio_device` z configu), chunki po 40 ms.
    pub fn start(device: Option<&str>) -> Result<Self> {
        Self::start_trimmed(device, 0)
    }

    /// Jak [`Self::start`], ale pierwsze `lead_trim_ms` ms nagrania jest odrzucane: narzędzia
    /// nagrywające (pw-record na Decku) zaczynają od pełnoskalowego trzasku ~20 ms, który
    /// zawyża szczyt i zaśmieca początek dla modelu.
    pub fn start_trimmed(device: Option<&str>, lead_trim_ms: u32) -> Result<Self> {
        Self::spawn_trimmed(
            &detect_capture_command(device)?,
            40,
            TARGET_RATE as usize * lead_trim_ms as usize / 1000,
        )
    }

    /// Startuje podane polecenie; `chunk_ms` jest ograniczone do 20–100 ms.
    pub fn spawn(cmd: &CaptureCommand, chunk_ms: u32) -> Result<Self> {
        Self::spawn_trimmed(cmd, chunk_ms, 0)
    }

    /// [`Self::spawn`] z odrzuceniem pierwszych `skip_samples` próbek (po resamplingu, 24 kHz).
    pub fn spawn_trimmed(cmd: &CaptureCommand, chunk_ms: u32, skip_samples: usize) -> Result<Self> {
        let mut child = Command::new(&cmd.program)
            .args(&cmd.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                Error::Io(std::io::Error::new(
                    e.kind(),
                    format!("nie można uruchomić {}: {e}", cmd.program.display()),
                ))
            })?;
        let mut stdout = child.stdout.take().expect("stdout piped");
        let mut stderr = child.stderr.take().expect("stderr piped");
        let child = Arc::new(Mutex::new(child));
        let killed: Arc<OnceLock<Instant>> = Arc::new(OnceLock::new());

        let mut resampler = Resampler::new(cmd.rate, cmd.channels)?;
        let in_samples =
            (cmd.rate as usize * cmd.channels as usize * chunk_ms.clamp(20, 100) as usize / 1000)
                .max(1);
        let (tx, rx) = mpsc::unbounded_channel::<PcmChunk>();
        let (child_t, killed_t) = (child.clone(), killed.clone());

        // stderr drenowany od startu (TASK-45/A7): inaczej po ~64 KiB ostrzeżeń narzędzie
        // blokuje się na write(2) i nagranie „cichnie”. Trzymamy tylko ogon do komunikatu.
        let err_tail = Arc::new(Mutex::new(Vec::<u8>::new()));
        let err_tail_t = err_tail.clone();
        let err_thread = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let mut t = err_tail_t.lock().unwrap();
                        t.extend_from_slice(&buf[..n]);
                        if t.len() > STDERR_TAIL {
                            let cut = t.len() - STDERR_TAIL;
                            t.drain(..cut);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });

        let reader = std::thread::spawn(move || {
            let mut skip = skip_samples;
            let mut raw = vec![0u8; in_samples * 2];
            let mut filled = 0;
            let mut eof = false;
            while !eof {
                match stdout.read(&mut raw[filled..]) {
                    Ok(0) => eof = true,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => eof = true,
                }
                // Wysyłamy pełne chunki; na EOF także resztę (bez ostatniego pół-próbki).
                if filled == raw.len() || (eof && filled >= 2) {
                    let even = filled & !1;
                    let pcm: Vec<i16> = raw[..even]
                        .chunks_exact(2)
                        .map(|b| i16::from_le_bytes([b[0], b[1]]))
                        .collect();
                    filled = 0;
                    let mut out = resampler.process(&pcm);
                    if skip > 0 {
                        let n = skip.min(out.len());
                        out.drain(..n);
                        skip -= n;
                    }
                    if !out.is_empty() && tx.send(out).is_err() {
                        // Odbiorca porzucony — kończymy narzędzie.
                        let _ = killed_t.set(Instant::now());
                        let _ = child_t.lock().unwrap().kill();
                        break;
                    }
                }
                if killed_t
                    .get()
                    .is_some_and(|t| t.elapsed() >= DRAIN_AFTER_KILL)
                {
                    break;
                }
            }
            drop(tx);
            // Status wyjścia: błąd tylko gdy narzędzie padło samo (nie z naszego kill).
            // `try_wait` w pętli — nie trzymamy blokady `child` (potrzebnej `stop()` do kill).
            let status = loop {
                match child_t.lock().unwrap().try_wait() {
                    Ok(Some(s)) => break Some(s),
                    Ok(None) => {}
                    Err(_) => break None,
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            // Ogon stderr: po wyjściu narzędzia EOF przychodzi od razu; dajemy chwilę.
            let until = Instant::now() + Duration::from_millis(200);
            while !err_thread.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            let err = String::from_utf8_lossy(&err_tail.lock().unwrap()).into_owned();
            match status {
                Some(s) if !s.success() && killed_t.get().is_none() => Some(format!(
                    "narzędzie nagrywające zakończyło się z {s}: {}",
                    err.trim()
                )),
                _ => None,
            }
        });

        Ok(Self {
            rx,
            child,
            killed,
            reader: Some(reader),
        })
    }

    /// Następny chunk; `None` po zakończeniu strumienia (stop lub koniec narzędzia).
    pub async fn recv(&mut self) -> Option<PcmChunk> {
        self.rx.recv().await
    }

    /// Zatrzymuje nagrywanie (kill narzędzia) i zwraca błąd, jeśli narzędzie padło samo.
    /// Nigdy nie wisi dłużej niż ~2 s, niezależnie od tego, czy ktoś odbiera chunki.
    /// Wszystko, co narzędzie zdążyło nagrać, można **po** `stop()` odebrać przez `recv`
    /// (aż do `None`).
    pub fn stop(&mut self) -> Result<()> {
        let _ = self.killed.set(Instant::now());
        let _ = self.child.lock().unwrap().kill();
        let Some(handle) = self.reader.take() else {
            return Ok(());
        };
        let deadline = Instant::now() + STOP_WAIT;
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if handle.is_finished() {
            return Self::reader_result(handle);
        }
        // Np. proces potomny narzędzia trzyma stdout bez danych — nie czekamy dłużej;
        // `recv` odda to, co już w kanale, i zwróci `None`.
        tracing::warn!("wątek nagrywania nie zakończył się w {STOP_WAIT:?} — porzucam go");
        self.rx.close();
        Ok(())
    }

    /// Czeka na naturalny koniec strumienia (np. narzędzie z limitem czasu / test) i zwraca
    /// ewentualny błąd narzędzia.
    pub fn join(&mut self) -> Result<()> {
        match self.reader.take() {
            Some(h) => Self::reader_result(h),
            None => Ok(()),
        }
    }

    fn reader_result(handle: JoinHandle<Option<String>>) -> Result<()> {
        match handle.join().ok().flatten() {
            Some(msg) => Err(Error::Io(std::io::Error::other(msg))),
            None => Ok(()),
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.killed.set(Instant::now());
        let _ = self.child.lock().unwrap().kill();
    }
}

/// Nagrywa `secs` sekund do pliku WAV 24 kHz mono (ręczny test na Decku).
pub async fn record_to_wav(
    device: Option<&str>,
    secs: u32,
    path: &std::path::Path,
) -> Result<usize> {
    let mut rec = Recorder::start(device)?;
    let wanted = secs as usize * TARGET_RATE as usize;
    let mut all: Vec<i16> = Vec::with_capacity(wanted);
    while all.len() < wanted {
        match rec.recv().await {
            Some(c) => all.extend(c),
            None => break,
        }
    }
    let res = rec.stop();
    all.truncate(wanted);
    std::fs::File::create(path)?.write_all(&wav_bytes(&all, TARGET_RATE, 1))?;
    res?;
    Ok(all.len())
}
