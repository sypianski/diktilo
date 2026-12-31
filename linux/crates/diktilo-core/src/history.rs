//! Transcription history store (TASK-47): JSON Lines in
//! `~/.local/share/diktilo/historia.jsonl` (directory `0700`, file `0600`).
//!
//! - append = `O_APPEND` + a single `write` of the whole line + `fsync` (no C dependency);
//! - delete = rewriting the file atomically ([`crate::paths::write_atomic_private`]);
//!   unparseable lines are skipped on read, but preserved on rewrite;
//! - listing and search newest first (reverse of append order), with pagination;
//! - search: a substring ignoring case and diacritics
//!   ([`crate::util::fold`]) in the raw and final text.
//!
//! Writes within a process are serialized by a mutex, and between processes (the `diktilo run` service
//! appends, the window reads and deletes — TASK-65.2) by an advisory `flock` on the file `historia.jsonl.lock`
//! next to the store: append and delete exclude each other, so a delete in the window will not lose an entry
//! appended at the same moment by the service. Reads do not block: an append (`O_APPEND`, a single
//! line) and an atomic file replacement give the reader either the old or the new state, and a fragment of a
//! line is skipped like any corrupted one.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::paths;
use crate::util;

/// Transcription source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistorySource {
    /// speaches realtime stream.
    Realtime,
    /// Batch request `/v1/audio/transcriptions` (fallback).
    Batch,
    /// Local model (for the future).
    Local,
    /// large-v3 on the Mac via the `korekto` service.
    Remote,
}

impl From<crate::realtime::TranscriptSource> for HistorySource {
    fn from(s: crate::realtime::TranscriptSource) -> Self {
        match s {
            crate::realtime::TranscriptSource::Realtime => HistorySource::Realtime,
            crate::realtime::TranscriptSource::Batch => HistorySource::Batch,
            crate::realtime::TranscriptSource::Local => HistorySource::Local,
            crate::realtime::TranscriptSource::Remote => HistorySource::Remote,
        }
    }
}

/// A single history entry (one JSON line).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryRecord {
    /// ULID-style identifier ([`util::new_id`]).
    pub id: String,
    /// Time of writing, RFC 3339 UTC.
    pub time: String,
    /// Transcript before enhancement.
    pub raw_text: String,
    /// Text delivered to the user (after the chain and the LLM).
    pub final_text: String,
    /// Mode (output profile id), if known.
    #[serde(default)]
    pub mode: Option<String>,
    /// Recording length [s].
    pub duration_secs: f64,
    /// Dictation language (`None` = autodetect).
    #[serde(default)]
    pub language: Option<String>,
    pub source: HistorySource,
    /// Shared identifier of the segments of one utterance (TASK-70, continuous buffer); `None` =
    /// a single-segment utterance. Omitted from JSON when empty (old entries unchanged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utterance: Option<String>,
    /// Segment number within the utterance (from 1), together with `utterance`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<u32>,
}

impl HistoryRecord {
    /// A new entry with the current time and a fresh id.
    pub fn new(
        raw_text: impl Into<String>,
        final_text: impl Into<String>,
        mode: Option<String>,
        duration_secs: f64,
        language: Option<String>,
        source: HistorySource,
    ) -> Self {
        Self {
            id: util::new_id(),
            time: util::rfc3339_utc(SystemTime::now()),
            raw_text: raw_text.into(),
            final_text: final_text.into(),
            mode,
            duration_secs,
            language,
            source,
            utterance: None,
            part: None,
        }
    }

    /// Marks the entry as segment `part` of the utterance `utterance` (TASK-70 AC1).
    pub fn with_utterance(mut self, utterance: impl Into<String>, part: u32) -> Self {
        self.utterance = Some(utterance.into());
        self.part = Some(part);
        self
    }
}

/// Results page.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryPage {
    pub items: Vec<HistoryRecord>,
    /// Number of all matching entries (before pagination).
    pub total: usize,
}

/// Whether the file is empty or its last byte is `\n` (reads one byte from the end)?
fn ends_with_newline_or_empty(f: &std::fs::File) -> std::io::Result<bool> {
    use std::os::unix::fs::FileExt;
    let len = f.metadata()?.len();
    if len == 0 {
        return Ok(true);
    }
    let mut b = [0u8; 1];
    f.read_exact_at(&mut b, len - 1)?;
    Ok(b[0] == b'\n')
}

/// History store in a single JSONL file.
#[derive(Debug)]
pub struct HistoryStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl HistoryStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    /// Default location ([`paths::history_path`], respects `DIKTILO_DATA_DIR`).
    pub fn open_default() -> Result<Self> {
        Ok(Self::new(paths::history_path()?))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Inter-process lock (see the module header); released when the file is closed.
    /// Being unable to create the lock does not block writing — it is an additional safeguard.
    fn xlock(&self) -> Option<std::fs::File> {
        use std::os::unix::io::AsRawFd;
        let mut name = self.path.clone().into_os_string();
        name.push(".lock");
        let f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .mode(0o600)
            .open(PathBuf::from(name))
            .ok()?;
        // SAFETY: flock on a valid descriptor of our own file.
        let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
        (rc == 0).then_some(f)
    }

    fn dir(&self) -> &Path {
        self.path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    }

    /// Appends an entry (line + `fsync`). Directory `0700`, file `0600`.
    pub fn append(&self, rec: &HistoryRecord) -> Result<()> {
        let mut line = serde_json::to_string(rec)
            .map_err(|e| crate::error::Error::Config(format!("historia: {e}")))?;
        line.push('\n');
        let _g = self.guard();
        paths::ensure_private_dir(self.dir())?;
        let _x = self.xlock();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .read(true)
            .create(true)
            .mode(0o600)
            .open(&self.path)?;
        // the file may have existed with looser permissions
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        // F3 (TASK-57): an interrupted append (ENOSPC, crash) leaves a line fragment without `\n` —
        // a separator before the new record, so it does not stick to the corrupted line
        // (that one is skipped on read, the new record survives). A single `write_all` — with
        // `O_APPEND` the separator and the record land together at the end of the file.
        if !ends_with_newline_or_empty(&f)? {
            line.insert(0, '\n');
        }
        f.write_all(line.as_bytes())?;
        f.sync_data()?;
        Ok(())
    }

    /// Raw lines of the file (no file = empty).
    fn read_lines(&self) -> Result<Vec<String>> {
        match std::fs::read_to_string(&self.path) {
            Ok(s) => Ok(s.lines().map(str::to_owned).collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    /// All valid entries, newest first.
    fn all_newest_first(&self) -> Result<Vec<HistoryRecord>> {
        let lines = {
            let _g = self.guard();
            self.read_lines()?
        };
        let mut out = Vec::with_capacity(lines.len());
        for (n, l) in lines.iter().enumerate() {
            if l.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<HistoryRecord>(l) {
                Ok(r) => out.push(r),
                // without `{e}`: serde quotes the offending value, which may be dictated text
                Err(e) => tracing::warn!(line = n + 1, column = e.column(), kind = ?e.classify(), "historia: pominięto uszkodzoną linię"),
            }
        }
        out.reverse();
        Ok(out)
    }

    fn page(all: Vec<HistoryRecord>, offset: usize, limit: usize) -> HistoryPage {
        let total = all.len();
        HistoryPage {
            items: all.into_iter().skip(offset).take(limit).collect(),
            total,
        }
    }

    /// A page of entries, newest first.
    pub fn list(&self, offset: usize, limit: usize) -> Result<HistoryPage> {
        Ok(Self::page(self.all_newest_first()?, offset, limit))
    }

    /// Substring search (ignoring case and diacritics) in the raw and final text.
    /// Empty query = [`Self::list`].
    pub fn search(&self, query: &str, offset: usize, limit: usize) -> Result<HistoryPage> {
        let q = util::fold(query.trim());
        let all = self.all_newest_first()?;
        if q.is_empty() {
            return Ok(Self::page(all, offset, limit));
        }
        let hits = all
            .into_iter()
            .filter(|r| {
                util::fold(&r.final_text).contains(&q) || util::fold(&r.raw_text).contains(&q)
            })
            .collect();
        Ok(Self::page(hits, offset, limit))
    }

    /// Entry with the given id.
    pub fn get(&self, id: &str) -> Result<Option<HistoryRecord>> {
        Ok(self.all_newest_first()?.into_iter().find(|r| r.id == id))
    }

    /// Deletes an entry (atomic file rewrite). `false` = there was no such id.
    pub fn delete(&self, id: &str) -> Result<bool> {
        let _g = self.guard();
        // the directory must exist for the lock file; no directory = no history = nothing to delete
        let _x = self.dir().is_dir().then(|| self.xlock()).flatten();
        let lines = self.read_lines()?;
        let before = lines.len();
        let kept: Vec<&String> = lines
            .iter()
            .filter(|l| {
                serde_json::from_str::<HistoryRecord>(l)
                    .map(|r| r.id != id)
                    .unwrap_or(true)
            })
            .collect();
        if kept.len() == before {
            return Ok(false);
        }
        let mut data = String::new();
        for l in kept {
            data.push_str(l);
            data.push('\n');
        }
        paths::ensure_private_dir(self.dir())?;
        paths::write_atomic_private(&self.path, data.as_bytes())?;
        Ok(true)
    }

    /// Number of valid entries.
    pub fn count(&self) -> Result<usize> {
        Ok(self.all_newest_first()?.len())
    }
}
