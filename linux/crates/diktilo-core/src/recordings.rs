//! Recent recordings as WAV next to the history (TASK-70 AC5).
//!
//! `<history directory>/nagrania/<history entry id>.wav` (by default
//! `~/.local/share/diktilo/nagrania/`, next to `historia.jsonl`; NOT `~/.local/state/diktilo` —
//! that is the old Python service's directory, [`crate::paths`]). Directory `0700`, files `0600` (atomic
//! write [`crate::paths::write_atomic_private`]). After every write a rotation: at most
//! `keep` newest remain and at most `max_bytes` in total (the newest recording always
//! stays, even above the limit — it is the most valuable for re-recognition). Order
//! = id (ULID-style, [`crate::util::new_id`], grows with time). Re-recognition:
//! `diktilo retranscribe <id>`.

use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Subdirectory of recordings next to the history file.
pub const RECORDINGS_DIR: &str = "nagrania";
const EXT: &str = "wav";

/// Recording store with rotation.
#[derive(Debug, Clone)]
pub struct RecordingStore {
    dir: PathBuf,
    keep: usize,
    max_bytes: u64,
}

/// Whether `id` is suitable as a file name (history id: letters, digits, `-`, `_`; ≤ 64 characters)?
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Recordings directory for the history file `history` (`…/historia.jsonl` → `…/nagrania`).
pub fn dir_beside(history: &Path) -> PathBuf {
    history
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .join(RECORDINGS_DIR)
}

impl RecordingStore {
    pub fn new(dir: impl Into<PathBuf>, keep: usize, max_bytes: u64) -> Self {
        Self {
            dir: dir.into(),
            keep,
            max_bytes,
        }
    }

    /// Store next to the history per `recordings_keep`/`recordings_max_mb`; `None` when `keep = 0`.
    pub fn from_config(history: &Path, cfg: &crate::config::Config) -> Option<Self> {
        (cfg.recordings_keep > 0).then(|| {
            Self::new(
                dir_beside(history),
                cfg.recordings_keep as usize,
                cfg.recordings_max_mb.saturating_mul(1024 * 1024),
            )
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of the recording of entry `id` (`None` = invalid id).
    pub fn path_for(&self, id: &str) -> Option<PathBuf> {
        valid_id(id).then(|| self.dir.join(format!("{id}.{EXT}")))
    }

    /// Saves a recording (PCM16 mono `rate`) as `<id>.wav` and rotates the directory.
    pub fn save(&self, id: &str, pcm: &[i16], rate: u32) -> std::io::Result<PathBuf> {
        let path = self
            .path_for(id)
            .ok_or_else(|| std::io::Error::other(format!("niepoprawne id nagrania: {id:?}")))?;
        crate::paths::ensure_private_dir(&self.dir)?;
        crate::paths::write_atomic_private(&path, &crate::audio::wav_bytes(pcm, rate, 1))?;
        if let Err(e) = self.rotate() {
            tracing::warn!("rotacja nagrań w {} nie wyszła: {e}", self.dir.display());
        }
        Ok(path)
    }

    /// Loads the recording of entry `id`: `(sample rate, mono samples)`.
    pub fn load(&self, id: &str) -> Result<(u32, Vec<i16>)> {
        let path = self
            .path_for(id)
            .ok_or_else(|| Error::Config(format!("niepoprawne id wpisu: {id:?}")))?;
        let bytes = std::fs::read(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::Config(if self.keep == 0 {
                    format!("brak nagrania dla wpisu {id} (zachowywanie nagrań jest wyłączone: recordings_keep = 0)")
                } else {
                    format!("brak nagrania dla wpisu {id} (zachowywane jest tylko {} ostatnich)", self.keep)
                })
            } else {
                Error::Io(e)
            }
        })?;
        let (rate, channels, samples) = crate::audio::parse_wav(&bytes)?;
        if channels != 1 {
            return Err(Error::Config(format!(
                "nagranie {id}: oczekiwano mono, jest {channels} kanałów"
            )));
        }
        Ok((rate, samples))
    }

    /// Deletes the recording of entry `id` (`false` = there was none).
    pub fn remove(&self, id: &str) -> std::io::Result<bool> {
        let Some(path) = self.path_for(id) else {
            return Ok(false);
        };
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Recordings from the newest: `(id, size in bytes)`. No directory = an empty list.
    pub fn list(&self) -> std::io::Result<Vec<(String, u64)>> {
        let rd = match std::fs::read_dir(&self.dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for entry in rd {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(id) = name.strip_suffix(".wav") else {
                continue;
            };
            let meta = entry.metadata()?;
            if !meta.is_file() || !valid_id(id) {
                continue;
            }
            out.push((id.to_owned(), meta.len()));
        }
        out.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(out)
    }

    /// Deletes the oldest recordings beyond `keep` items / `max_bytes` in total. Returns the number deleted.
    pub fn rotate(&self) -> std::io::Result<usize> {
        let mut total = 0u64;
        let mut removed = 0;
        for (i, (id, size)) in self.list()?.into_iter().enumerate() {
            total = total.saturating_add(size);
            let fits = i < self.keep && (i == 0 || total <= self.max_bytes);
            if !fits && self.remove(&id)? {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

/// Deletes the recording of history entry `id` next to `history` (when deleting an entry; errors in the log).
pub fn remove_beside_history(history: &Path, id: &str) {
    if let Err(e) = RecordingStore::new(dir_beside(history), 0, 0).remove(id) {
        tracing::warn!("nie udało się usunąć nagrania wpisu {id}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("diktilo-nagr-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn pcm(n: usize) -> Vec<i16> {
        (0..n).map(|i| (i % 300) as i16 - 150).collect()
    }

    #[test]
    fn save_load_roundtrip_private_beside_history() {
        let base = tmp("rt");
        let history = base.join("historia.jsonl");
        let cfg = crate::config::Config::default();
        let store = RecordingStore::from_config(&history, &cfg).expect("domyślnie włączone");
        assert_eq!(store.dir(), base.join("nagrania"));
        let p = store.save("01JABC", &pcm(2400), 24_000).unwrap();
        assert_eq!(p, base.join("nagrania/01JABC.wav"));
        let mode = |q: &Path| std::fs::metadata(q).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(store.dir()), 0o700);
        assert_eq!(mode(&p), 0o600);
        assert_eq!(store.load("01JABC").unwrap(), (24_000, pcm(2400)));
        assert!(store.load("01JINNY").is_err());
        assert!(store.remove("01JABC").unwrap());
        assert!(!store.remove("01JABC").unwrap());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn bad_ids_are_rejected() {
        let store = RecordingStore::new(tmp("ids"), 10, 1 << 20);
        let long = "x".repeat(65);
        for id in ["", "../x", "a/b", ".wav", "a b", long.as_str()] {
            assert!(store.path_for(id).is_none(), "{id:?}");
            assert!(store.save(id, &pcm(10), 24_000).is_err());
        }
    }

    #[test]
    fn rotation_by_count_and_size_keeps_newest() {
        let d = tmp("rot");
        // 24 kHz wav: 44 B header + 2 B/sample
        let store = RecordingStore::new(&d, 3, 3 * (44 + 2000));
        for id in ["01A", "01B", "01C", "01D", "01E"] {
            store.save(id, &pcm(1000), 24_000).unwrap();
        }
        let ids: Vec<String> = store.list().unwrap().into_iter().map(|(i, _)| i).collect();
        assert_eq!(ids, ["01E", "01D", "01C"]);
        // byte limit: a larger recording displaces older ones, but the newest always stays
        let small = RecordingStore::new(&d, 10, 44 + 2000);
        small.save("01F", &pcm(5000), 24_000).unwrap();
        let ids: Vec<String> = small.list().unwrap().into_iter().map(|(i, _)| i).collect();
        assert_eq!(ids, ["01F"]);
        // foreign files stay untouched
        std::fs::write(d.join("notatka.txt"), b"x").unwrap();
        small.rotate().unwrap();
        assert!(d.join("notatka.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn disabled_with_zero_keep() {
        let cfg = crate::config::Config {
            recordings_keep: 0,
            ..Default::default()
        };
        assert!(RecordingStore::from_config(Path::new("/tmp/h.jsonl"), &cfg).is_none());
        // recordings from before the change stay and can still be recognised again
        let d = tmp("off");
        RecordingStore::new(&d, 10, 1 << 20).save("01A", &pcm(100), 24_000).unwrap();
        let off = RecordingStore::new(&d, 0, 1 << 20);
        assert_eq!(off.load("01A").unwrap().1, pcm(100));
        assert!(off.load("01B").unwrap_err().to_string().contains("recordings_keep = 0"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
