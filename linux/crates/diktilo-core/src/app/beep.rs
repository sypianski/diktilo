//! Sound signals (TASK-50): ready-made short WAVs and playback through a subprocess.
//!
//! On the Steam Deck in Gaming mode there are no desktop notifications, so the daemon state is signalled
//! by quiet, short sounds: two rising tones = recording start, drop = recording end
//! (recognition starts), tick = recording cancelled and text ready, drop
//! (lower, longer) = error / silence, drop = limit approaching, marimba = stop due to the limit.
//! The user picked the sounds in the Aspektilo series "diktilo-dzwieki" (1 XII 2026, "diktilo sounds") out of six
//! families; the files live in `assets/sounds/` (source: `design/sounds/make_sounds.py`, description in
//! `assets/sounds/README.md`) and are embedded in the binary. Previously these were loud, raw
//! sine waves generated in code (`notes()`), each starting with silence [`LEAD_IN_MS`], because a sleeping
//! Bluetooth speaker swallows the start of the first sound — that stayed: the lead-in is added by
//! [`wav_bytes`] before the samples from the file.
//!
//! When Diktilo itself paused the music (`pause_media`), the silence alone signals recording —
//! sounds from [`Sound::music_signals`] are then not played (see `notify.rs`, `media::MediaGate`).
//!
//! The player (`pw-play`, `paplay`, `aplay` — in that order) is detected at runtime.
//! The subprocess has a timeout and runs in a separate thread, so the daemon loop never waits.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::spawn_util::spawn_retry;

/// Sound signalling an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    /// Recording start: two rising tones.
    Start,
    /// Recording end (recognition starts): drop.
    Stop,
    /// Recording cancelled from the window: tick.
    Cancel,
    /// Text ready (typed or on the clipboard): tick.
    Done,
    /// Error / silence: low, gentle drop.
    Error,
    /// Recording length limit approaching (TASK-70): drop.
    Warn,
    /// Stop because of the limit (TASK-70): marimba — different from a normal stop.
    Limit,
}

impl Sound {
    pub const ALL: [Sound; 7] = [
        Sound::Start,
        Sound::Stop,
        Sound::Cancel,
        Sound::Done,
        Sound::Error,
        Sound::Warn,
        Sound::Limit,
    ];

    pub fn file_name(self) -> &'static str {
        match self {
            Sound::Start => "start.wav",
            Sound::Stop => "stop.wav",
            Sound::Cancel => "cancel.wav",
            Sound::Done => "gotowe.wav",
            Sound::Error => "blad.wav",
            Sound::Warn => "limit-blisko.wav",
            Sound::Limit => "limit.wav",
        }
    }

    /// Raw WAV from `assets/sounds/` (PCM 16 bit mono, 44.1 kHz, no lead-in silence).
    fn asset(self) -> &'static [u8] {
        match self {
            Sound::Start => include_bytes!("../../assets/sounds/start.wav"),
            Sound::Stop => include_bytes!("../../assets/sounds/stop.wav"),
            Sound::Cancel => include_bytes!("../../assets/sounds/cancel.wav"),
            Sound::Done => include_bytes!("../../assets/sounds/gotowe.wav"),
            Sound::Error => include_bytes!("../../assets/sounds/blad.wav"),
            Sound::Warn => include_bytes!("../../assets/sounds/limit-blisko.wav"),
            Sound::Limit => include_bytes!("../../assets/sounds/limit.wav"),
        }
    }

    /// Whether the mere fact that Diktilo paused the music is enough as a signal, so the sound is skipped:
    /// start, end, cancel and "ready" (the music goes quiet at start and comes back at the end of
    /// recording). Error, limit warning and limit stop always play — the music does not
    /// signal them.
    pub fn music_signals(self) -> bool {
        matches!(self, Sound::Start | Sound::Stop | Sound::Cancel | Sound::Done)
    }

    /// Sound samples from the file (without lead-in silence).
    pub fn pcm(self) -> Vec<i16> {
        let (rate, channels, pcm) = crate::audio::parse_wav(self.asset())
            .unwrap_or_else(|e| panic!("osadzony dźwięk {}: {e}", self.file_name()));
        assert!(
            rate == SAMPLE_RATE && channels == 1,
            "osadzony dźwięk {}: oczekiwano {SAMPLE_RATE} Hz mono, jest {rate} Hz / {channels} kan.",
            self.file_name()
        );
        pcm
    }

    /// Length of the sound itself [ms], without lead-in silence.
    pub fn duration_ms(self) -> u32 {
        (self.pcm().len() as u64 * 1000 / SAMPLE_RATE as u64) as u32
    }
}

pub const SAMPLE_RATE: u32 = 44_100;
/// Silence before the sound [ms] — wakes up the Bluetooth speaker.
pub const LEAD_IN_MS: u32 = 200;

/// WAV (RIFF, PCM 16 bit, mono) for the player: [`LEAD_IN_MS`] of silence + samples from the file.
pub fn wav_bytes(sound: Sound) -> Vec<u8> {
    let mut pcm = vec![0i16; (SAMPLE_RATE as u64 * LEAD_IN_MS as u64 / 1000) as usize];
    pcm.extend(sound.pcm());
    crate::audio::wav_bytes(&pcm, SAMPLE_RATE, 1)
}

/// Creates the missing sound files (0600) in `dir` (0700) and returns their paths.
/// Files with different content (e.g. after a sound change) are overwritten: size alone is not
/// enough, because a new sound may be the same length as the old one.
pub fn ensure_sounds(dir: &Path) -> std::io::Result<Vec<(Sound, PathBuf)>> {
    crate::paths::ensure_private_dir(dir)?;
    let mut out = Vec::new();
    for s in Sound::ALL {
        let p = dir.join(s.file_name());
        let wav = wav_bytes(s);
        let ok = std::fs::read(&p).is_ok_and(|b| b == wav);
        if !ok {
            crate::paths::write_atomic_private(&p, &wav)?;
        }
        out.push((s, p));
    }
    Ok(out)
}

/// WAV player through an external tool.
#[derive(Debug, Clone)]
pub struct Player {
    tool_dirs: Vec<PathBuf>,
    timeout: Duration,
}

/// Default timeout for playing a single sound.
pub const DEFAULT_PLAY_TIMEOUT: Duration = Duration::from_secs(5);

const PLAYERS: [&str; 3] = ["pw-play", "paplay", "aplay"];

impl Player {
    /// Tools from `PATH`.
    pub fn from_env() -> Self {
        let raw = std::env::var_os("PATH").unwrap_or_default();
        Self::new(std::env::split_paths(&raw).collect())
    }

    pub fn new(tool_dirs: Vec<PathBuf>) -> Self {
        Self {
            tool_dirs,
            timeout: DEFAULT_PLAY_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// First available player (`pw-play` > `paplay` > `aplay`).
    pub fn detect(&self) -> Option<PathBuf> {
        PLAYERS
            .iter()
            .find_map(|n| crate::paste::find_in_dirs(n, &self.tool_dirs))
    }

    /// Player arguments for a file (`aplay` gets `-q`).
    fn args(tool: &Path, file: &Path) -> Vec<std::ffi::OsString> {
        let mut a = Vec::new();
        if tool.file_name().is_some_and(|n| n == "aplay") {
            a.push("-q".into());
        }
        a.push(file.as_os_str().to_owned());
        a
    }

    /// Plays the file in the background. `Err` only when there is no player; the process itself is supervised
    /// in a separate thread (killed after the timeout, always "reaped").
    pub fn play(&self, file: &Path) -> Result<(), String> {
        let tool = self
            .detect()
            .ok_or_else(|| "brak pw-play / paplay / aplay".to_string())?;
        let mut cmd = Command::new(&tool);
        cmd.args(Self::args(&tool, file))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = spawn_retry(&mut cmd).map_err(|e| format!("{}: {e}", tool.display()))?;
        let timeout = self.timeout;
        std::thread::spawn(move || {
            let deadline = Instant::now() + timeout;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => return,
                    Ok(None) => {}
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    tracing::warn!("odtwarzacz dźwięku przekroczył limit czasu — zabity");
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Ok(())
    }
}
