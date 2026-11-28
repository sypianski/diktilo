//! Sygnały dźwiękowe (TASK-50): generowanie krótkich WAV i odtwarzanie przez podproces.
//!
//! Na Steam Decku w trybie Gaming nie ma powiadomień pulpitu, więc stan demona sygnalizują
//! melodie: dwa tony w górę = start nagrywania, w dół = koniec nagrywania (zaczyna się
//! rozpoznawanie), krótki + wysoki = tekst gotowy, dwa niskie = błąd / cisza. Poprzednio (jak
//! w kliencie Pythona, `make_beep()`) był pojedynczy sinus 0,12 s, który na uśpionym głośniku
//! Bluetooth ginął; teraz każdy dźwięk zaczyna się ciszą [`LEAD_IN_MS`] i jest głośniejszy.
//!
//! Odtwarzacz (`pw-play`, `paplay`, `aplay` — w tej kolejności) jest wykrywany w runtime.
//! Podproces ma limit czasu i działa w osobnym wątku, więc pętla demona nigdy nie czeka.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::spawn_util::spawn_retry;

/// Dźwięk sygnalizujący zdarzenie.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    /// Początek nagrywania: dwa tony w górę.
    Start,
    /// Koniec nagrywania (zaczyna się rozpoznawanie): dwa tony w dół.
    Stop,
    /// Tekst gotowy (wpisany albo w schowku): krótki ton i wysoki, dłuższy.
    Done,
    /// Błąd / cisza: dwa niskie, przedzielone przerwą.
    Error,
    /// Zbliża się limit długości nagrania (TASK-70): trzy krótkie, wysokie piki.
    Warn,
    /// Stop z powodu limitu (TASK-70): trzy tony w dół — inny niż zwykły stop.
    Limit,
}

/// Kawałek melodii: częstotliwość [Hz] (0 = cisza) i czas [ms].
type Note = (u32, u32);

impl Sound {
    pub const ALL: [Sound; 6] = [
        Sound::Start,
        Sound::Stop,
        Sound::Done,
        Sound::Error,
        Sound::Warn,
        Sound::Limit,
    ];

    /// Melodia dźwięku. Pierwsza pozycja to cisza [`LEAD_IN_MS`]: głośnik Bluetooth usypia
    /// w bezczynności i połyka początek pierwszego dźwięku, więc krótki pik bywa niesłyszalny.
    pub fn notes(self) -> Vec<Note> {
        let body: &[Note] = match self {
            Sound::Start => &[(660, 110), (880, 170)],
            Sound::Stop => &[(880, 110), (587, 170)],
            Sound::Done => &[(784, 80), (0, 40), (1047, 220)],
            Sound::Error => &[(220, 200), (0, 90), (220, 200)],
            Sound::Warn => &[(1175, 70), (0, 70), (1175, 70), (0, 70), (1175, 70)],
            Sound::Limit => &[(880, 120), (659, 120), (440, 260)],
        };
        let mut notes = vec![(0, LEAD_IN_MS)];
        notes.extend_from_slice(body);
        notes
    }

    /// Częstotliwość pierwszego tonu (rośnie przy starcie, maleje przy stopie).
    pub fn freq(self) -> u32 {
        self.notes().iter().map(|n| n.0).find(|f| *f > 0).unwrap_or(0)
    }

    pub fn file_name(self) -> &'static str {
        match self {
            Sound::Start => "start.wav",
            Sound::Stop => "stop.wav",
            Sound::Done => "gotowe.wav",
            Sound::Error => "blad.wav",
            Sound::Warn => "limit-blisko.wav",
            Sound::Limit => "limit.wav",
        }
    }
}

pub const SAMPLE_RATE: u32 = 44_100;
/// Cisza przed melodią [ms] — budzi uśpiony głośnik Bluetooth.
pub const LEAD_IN_MS: u32 = 200;
/// Amplituda 16 bit: ok. połowy skali (poprzednio 9000 ≈ 27%).
const AMPLITUDE: f64 = 16000.0;
const FADE_SAMPLES: usize = 800;

/// Generuje WAV (RIFF, PCM 16 bit, mono) z melodii dźwięku.
pub fn wav_bytes(sound: Sound) -> Vec<u8> {
    let mut pcm: Vec<i16> = Vec::new();
    for (freq, ms) in sound.notes() {
        let n = (SAMPLE_RATE as u64 * ms as u64 / 1000) as usize;
        for i in 0..n {
            if freq == 0 {
                pcm.push(0);
                continue;
            }
            let fade = ((i + 1).min(n - i) as f64 / FADE_SAMPLES as f64).min(1.0);
            let t = i as f64 / SAMPLE_RATE as f64;
            let v = AMPLITUDE * (2.0 * std::f64::consts::PI * freq as f64 * t).sin() * fade;
            pcm.push(v as i16);
        }
    }
    let data_len = (pcm.len() * 2) as u32;
    let mut w = Vec::with_capacity(44 + pcm.len() * 2);
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data_len).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&16u32.to_le_bytes());
    w.extend_from_slice(&1u16.to_le_bytes()); // PCM
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    w.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    w.extend_from_slice(&2u16.to_le_bytes()); // block align
    w.extend_from_slice(&16u16.to_le_bytes());
    w.extend_from_slice(b"data");
    w.extend_from_slice(&data_len.to_le_bytes());
    for v in pcm {
        w.extend_from_slice(&v.to_le_bytes());
    }
    w
}

/// Tworzy w `dir` (0700) brakujące pliki dźwięków (0600) i zwraca ich ścieżki.
/// Istniejące pliki o właściwym rozmiarze zostają bez zmian.
pub fn ensure_sounds(dir: &Path) -> std::io::Result<Vec<(Sound, PathBuf)>> {
    crate::paths::ensure_private_dir(dir)?;
    let mut out = Vec::new();
    for s in Sound::ALL {
        let p = dir.join(s.file_name());
        let wav = wav_bytes(s);
        let ok = std::fs::metadata(&p).is_ok_and(|m| m.len() == wav.len() as u64);
        if !ok {
            crate::paths::write_atomic_private(&p, &wav)?;
        }
        out.push((s, p));
    }
    Ok(out)
}

/// Odtwarzacz WAV przez zewnętrzne narzędzie.
#[derive(Debug, Clone)]
pub struct Player {
    tool_dirs: Vec<PathBuf>,
    timeout: Duration,
}

/// Domyślny limit czasu odtwarzania jednego dźwięku.
pub const DEFAULT_PLAY_TIMEOUT: Duration = Duration::from_secs(5);

const PLAYERS: [&str; 3] = ["pw-play", "paplay", "aplay"];

impl Player {
    /// Narzędzia z `PATH`.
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

    /// Pierwszy dostępny odtwarzacz (`pw-play` > `paplay` > `aplay`).
    pub fn detect(&self) -> Option<PathBuf> {
        PLAYERS
            .iter()
            .find_map(|n| crate::paste::find_in_dirs(n, &self.tool_dirs))
    }

    /// Argumenty odtwarzacza dla pliku (`aplay` dostaje `-q`).
    fn args(tool: &Path, file: &Path) -> Vec<std::ffi::OsString> {
        let mut a = Vec::new();
        if tool.file_name().is_some_and(|n| n == "aplay") {
            a.push("-q".into());
        }
        a.push(file.as_os_str().to_owned());
        a
    }

    /// Odtwarza plik w tle. `Err` tylko gdy brak odtwarzacza; sam proces jest pilnowany
    /// w osobnym wątku (zabijany po limicie czasu, zawsze „zbierany”).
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
