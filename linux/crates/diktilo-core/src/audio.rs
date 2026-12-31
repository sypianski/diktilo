//! Microphone recording and resampling to PCM16 mono 24 kHz (TASK-39).
//!
//! Two independent parts:
//! * [`Resampler`] — pure Rust, streaming: any sample rate and channel count
//!   → 24 kHz mono (`i16`). Plus minimal WAV helpers ([`wav_bytes`], [`parse_wav`]).
//! * [`Recorder`] — a capture backend as a **subprocess** (`pw-record` → `parec` →
//!   `arecord`, detected at runtime), read from stdout and split into 20–100 ms chunks.
//!   No linking of system libraries.
//!
//! Tokio in `Cargo.toml` has no `process` feature, so the subprocess is handled via
//! `std::process` + a reader thread that sends chunks over an unbounded
//! `tokio::sync::mpsc` channel (without waiting for the receiver), plus a thread draining stderr.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::error::{Error, Result};

/// Target sample rate (required by `realtime::send_audio`).
pub const TARGET_RATE: u32 = 24_000;

/// A PCM 16-bit mono 24 kHz fragment.
pub type PcmChunk = Vec<i16>;

// ---------------------------------------------------------------------------
// Resampler
// ---------------------------------------------------------------------------

/// Number of taps of the low-pass filter (odd) used for decimation.
const FIR_TAPS: usize = 63;

/// Streaming converter: `N` channels @ `in_rate` → mono @ 24 kHz.
///
/// Stages: downmix (channel average) → (only when `in_rate > 24 kHz`) a low-pass
/// FIR filter → linear interpolation. The state (filter history, incomplete frame,
/// fractional position) carries over between [`Resampler::process`] calls, so the result
/// in chunks is identical to the result "all at once" (no clicks at the boundaries).
pub struct Resampler {
    channels: usize,
        /// Step in input samples per one output sample (`in_rate / 24000`).
    step: f64,
    taps: Vec<f32>,
        /// The last `taps.len() - 1` mono samples (filter context).
    hist: Vec<f32>,
        /// An incomplete frame from the end of the previous call.
    pending: Vec<i16>,
        /// Filtered mono samples, not yet fully consumed by the interpolator.
    buf: Vec<f32>,
        /// How many samples we have discarded from the start of `buf` (absolute position = `consumed + index`).
    consumed: u64,
    out_count: u64,
}

impl Resampler {
    /// `in_rate` in Hz (>0), `channels` ≥ 1.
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

        /// Processes the next piece of **interleaved** input samples (any length;
        /// an incomplete frame is kept for the next call).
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

                // FIR filter (identity with a single tap of 1.0).
        let n = self.taps.len();
        if n == 1 {
            self.buf.extend_from_slice(&mono);
        } else {
            let mut ext = std::mem::take(&mut self.hist);
            ext.extend_from_slice(&mono);
            for i in 0..mono.len() {
                                // ext[i + n - 1] is the current sample; convolution with symmetric taps.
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

        // Linear interpolation.
        let mut out = Vec::with_capacity((mono.len() as f64 / self.step) as usize + 1);
        loop {
            let pos = self.out_count as f64 * self.step - self.consumed as f64;
            let i = pos.floor() as usize;
            let frac = (pos - i as f64) as f32;
                        // The sample falls exactly on an input one (frac == 0) → we do not wait for the next.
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

/// A sinc filter with a Hamming window, cutoff ≈ 0.9 · (24 kHz / 2), normalised to unity gain at DC.
fn lowpass_taps(in_rate: u32) -> Vec<f32> {
    let fc = 0.9 * 0.5 * f64::from(TARGET_RATE) / f64::from(in_rate); // cycles/sample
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

/// A convenient "all at once" variant (WAV, tests).
pub fn resample_all(input: &[i16], in_rate: u32, channels: u16) -> Result<Vec<i16>> {
    Ok(Resampler::new(in_rate, channels)?.process(input))
}

// ---------------------------------------------------------------------------
// WAV (minimal RIFF PCM16)
// ---------------------------------------------------------------------------

/// Builds a PCM16 WAV file from interleaved samples.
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

/// Parses a PCM16 WAV → `(rate, channels, samples)`. Skips foreign chunks (LIST etc.).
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
// Capture backend (subprocess)
// ---------------------------------------------------------------------------

/// Environment variable: the path of a custom capture tool (overrides detection;
/// used by tests with a "fake tool" and for debugging). The tool is to write
/// PCM16 LE mono 24 kHz to stdout; it gets the device as its only argument (if set).
pub const TOOL_ENV: &str = "DIKTILO_AUDIO_TOOL";

/// The capture command together with the format of the stream it produces.
#[derive(Debug, Clone)]
pub struct CaptureCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
        /// Format of the raw stream on stdout (PCM16 LE). When ≠ 24 kHz mono, the Recorder
        /// passes it through the [`Resampler`].
    pub rate: u32,
    pub channels: u16,
}

fn find_in(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(name)).find(|c| c.is_file())
}

/// Detects an available tool: `DIKTILO_AUDIO_TOOL` → `pw-record` → `parec` → `arecord`
/// (searched in `PATH`). If there is none → a readable error.
pub fn detect_capture_command(device: Option<&str>) -> Result<CaptureCommand> {
    let dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    detect_capture_command_in(std::env::var_os(TOOL_ENV), &dirs, device)
}

/// Like [`detect_capture_command`], but with an explicit tool override and a list of directories
/// (tests — without touching the process's global `PATH`).
///
/// All three tools must write **raw** PCM16 LE to stdout:
/// * `pw-record` (pw-cat) without `--raw` with output `-` writes a Sun AU container (header +
///   big-endian samples) through libsndfile — `--raw` is mandatory, and before `-`;
/// * `parec` (pacat) is raw by default, but we pass `--raw` explicitly (a symlink under the
///   name `parecord` writes a formatted file by default);
/// * `arecord` — `-t raw`.
///
/// The device (`device`, empty string = default) is checked BEFORE building the command
/// by [`crate::config::is_safe_audio_device`] — regardless of source (config file, GUI,
/// env). An ALSA string like `tee:null,|command,raw` / `file:/path` in `arecord -D`
/// would run a command or overwrite a file, so an unsafe device → `Error::Config`
/// and no subprocess starts.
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

/// Maximum time `stop()` waits for the reader thread to finish.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// After `stop()` the thread pulls from the pipe whatever the tool has already recorded (up to EOF), but no longer
/// than this — in case of a child process that keeps stdout open and keeps writing.
const DRAIN_AFTER_KILL: Duration = Duration::from_millis(500);
/// How many of the last bytes of the tool's stderr we keep for the error message.
const STDERR_TAIL: usize = 8 * 1024;

/// An active recording: you receive PCM16 mono 24 kHz chunks via [`Recorder::recv`].
///
/// The chunk channel is **unbounded**: the reader thread never waits for the receiver, so
/// `stop()` cannot deadlock with an undrained channel (TASK-45/A2). Memory is
/// bounded by the tool's rate (24 kHz × 2 B ≈ 48 KB/s) and by a recording-length safety limit.
pub struct Recorder {
    rx: mpsc::UnboundedReceiver<PcmChunk>,
    child: Arc<Mutex<Child>>,
    /// The moment of `stop()`/`drop` (set = recording interrupted by us).
    killed: Arc<OnceLock<Instant>>,
    reader: Option<JoinHandle<Option<String>>>,
}

impl Recorder {
        /// Detects the tool and starts recording (`audio_device` from the config), 40 ms chunks.
    pub fn start(device: Option<&str>) -> Result<Self> {
        Self::start_trimmed(device, 0)
    }

        /// Like [`Self::start`], but the first `lead_trim_ms` ms of the recording are discarded: recording tools
        /// (pw-record on the Deck) start with a full-scale click of ~20 ms, which
        /// inflates the peak and pollutes the beginning for the model.
    pub fn start_trimmed(device: Option<&str>, lead_trim_ms: u32) -> Result<Self> {
        Self::spawn_trimmed(
            &detect_capture_command(device)?,
            40,
            TARGET_RATE as usize * lead_trim_ms as usize / 1000,
        )
    }

        /// Starts the given command; `chunk_ms` is clamped to 20–100 ms.
    pub fn spawn(cmd: &CaptureCommand, chunk_ms: u32) -> Result<Self> {
        Self::spawn_trimmed(cmd, chunk_ms, 0)
    }

        /// [`Self::spawn`] discarding the first `skip_samples` samples (after resampling, 24 kHz).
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

                // stderr is drained from the start (TASK-45/A7): otherwise after ~64 KiB of warnings the tool
                // blocks on write(2) and the recording "goes quiet". We keep only the tail for the message.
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
                                // We send full chunks; at EOF also the remainder (without the last half-sample).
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
                                                // The receiver was dropped — we end the tool.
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
                        // Exit status: an error only when the tool died on its own (not from our kill).
                        // `try_wait` in a loop — we do not hold the `child` lock (needed by `stop()` for kill).
            let status = loop {
                match child_t.lock().unwrap().try_wait() {
                    Ok(Some(s)) => break Some(s),
                    Ok(None) => {}
                    Err(_) => break None,
                }
                std::thread::sleep(Duration::from_millis(10));
            };
                        // stderr tail: after the tool exits EOF comes right away; we give it a moment.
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

        /// Next chunk; `None` after the stream ends (stop or the tool ending).
    pub async fn recv(&mut self) -> Option<PcmChunk> {
        self.rx.recv().await
    }

        /// Stops the recording (kills the tool) and returns an error if the tool died on its own.
        /// Never hangs longer than ~2 s, regardless of whether anyone is receiving chunks.
        /// Everything the tool managed to record can be received **after** `stop()` via `recv`
        /// (until `None`).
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
                // E.g. the tool's child process holds stdout with no data — we do not wait longer;
                // `recv` returns what is already in the channel and returns `None`.
        tracing::warn!("wątek nagrywania nie zakończył się w {STOP_WAIT:?} — porzucam go");
        self.rx.close();
        Ok(())
    }

        /// Waits for the natural end of the stream (e.g. a tool with a time limit / a test) and returns
        /// the tool's error, if any.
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

/// Records `secs` seconds to a 24 kHz mono WAV file (a manual test on the Deck).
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
