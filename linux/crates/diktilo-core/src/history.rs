//! Magazyn historii transkrypcji (TASK-47): JSON Lines w
//! `~/.local/share/diktilo/historia.jsonl` (katalog `0700`, plik `0600`).
//!
//! - dopisanie = `O_APPEND` + jeden `write` całej linii + `fsync` (bez zależności C);
//! - usunięcie = przepisanie pliku atomowo ([`crate::paths::write_atomic_private`]);
//!   nieparsowalne linie są pomijane przy odczycie, ale zachowywane przy przepisaniu;
//! - lista i wyszukiwanie od najnowszych (odwrotna kolejność dopisania), z paginacją;
//! - wyszukiwanie: podciąg bez rozróżniania wielkości liter i znaków diakrytycznych
//!   ([`crate::util::fold`]) w tekście surowym i końcowym.
//!
//! Zapisy w obrębie procesu są szeregowane mutexem, a między procesami (usługa `diktilo run`
//! dopisuje, okno czyta i usuwa — TASK-65.2) advisory `flock` na pliku `historia.jsonl.lock`
//! obok magazynu: dopis i usunięcie wykluczają się, więc usunięcie w oknie nie zgubi wpisu
//! dopisanego w tej samej chwili przez usługę. Odczyt nie blokuje: dopis (`O_APPEND`, jedna
//! linia) i atomowa podmiana pliku dają czytelnikowi albo stary, albo nowy stan, a ułamek
//! linii jest pomijany jak każda uszkodzona.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::paths;
use crate::util;

/// Źródło transkrypcji.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistorySource {
    /// Strumień realtime speaches.
    Realtime,
    /// Zapytanie batch `/v1/audio/transcriptions` (fallback).
    Batch,
    /// Lokalny model (na przyszłość).
    Local,
    /// large-v3 na Macu przez usługę korekto.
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

/// Jeden wpis historii (jedna linia JSON).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryRecord {
    /// Identyfikator w stylu ULID ([`util::new_id`]).
    pub id: String,
    /// Chwila zapisu, RFC 3339 UTC.
    pub time: String,
    /// Transkrypt przed poprawką.
    pub raw_text: String,
    /// Tekst dostarczony użytkownikowi (po łańcuchu i LLM).
    pub final_text: String,
    /// Tryb (id profilu wyjścia), jeśli znany.
    #[serde(default)]
    pub mode: Option<String>,
    /// Długość nagrania [s].
    pub duration_secs: f64,
    /// Język dyktowania (`None` = autodetekcja).
    #[serde(default)]
    pub language: Option<String>,
    pub source: HistorySource,
    /// Wspólny identyfikator odcinków jednej wypowiedzi (TASK-70, ciągły bufor); `None` =
    /// wypowiedź z jednego odcinka. Pomijany w JSON, gdy pusty (stare wpisy bez zmian).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utterance: Option<String>,
    /// Numer odcinka w wypowiedzi (od 1), razem z `utterance`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<u32>,
}

impl HistoryRecord {
    /// Nowy wpis z bieżącym czasem i świeżym id.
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

    /// Oznacza wpis jako odcinek `part` wypowiedzi `utterance` (TASK-70 AC1).
    pub fn with_utterance(mut self, utterance: impl Into<String>, part: u32) -> Self {
        self.utterance = Some(utterance.into());
        self.part = Some(part);
        self
    }
}

/// Strona wyników.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HistoryPage {
    pub items: Vec<HistoryRecord>,
    /// Liczba wszystkich pasujących wpisów (przed paginacją).
    pub total: usize,
}

/// Czy plik jest pusty albo jego ostatni bajt to `\n` (odczyt jednego bajtu z końca)?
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

/// Magazyn historii w jednym pliku JSONL.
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

    /// Domyślne położenie ([`paths::history_path`], respektuje `DIKTILO_DATA_DIR`).
    pub fn open_default() -> Result<Self> {
        Ok(Self::new(paths::history_path()?))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Blokada międzyprocesowa (patrz nagłówek modułu); zwalniana przy zamknięciu pliku.
    /// Brak możliwości założenia blokady nie blokuje zapisu — to zabezpieczenie dodatkowe.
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
        // SAFETY: flock na prawidłowym deskryptorze własnego pliku.
        let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
        (rc == 0).then_some(f)
    }

    fn dir(&self) -> &Path {
        self.path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
    }

    /// Dopisuje wpis (linia + `fsync`). Katalog `0700`, plik `0600`.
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
        // plik mógł istnieć z luźniejszymi uprawnieniami
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        // F3 (TASK-57): przerwany dopis (ENOSPC, awaria) zostawia ułamek linii bez `\n` —
        // separator przed nowym rekordem, żeby nie przykleił się do uszkodzonej linii
        // (ta jest pomijana przy odczycie, nowy rekord przeżywa). Jeden `write_all` — przy
        // `O_APPEND` separator i rekord trafiają razem na koniec pliku.
        if !ends_with_newline_or_empty(&f)? {
            line.insert(0, '\n');
        }
        f.write_all(line.as_bytes())?;
        f.sync_data()?;
        Ok(())
    }

    /// Surowe linie pliku (brak pliku = pusto).
    fn read_lines(&self) -> Result<Vec<String>> {
        match std::fs::read_to_string(&self.path) {
            Ok(s) => Ok(s.lines().map(str::to_owned).collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    /// Wszystkie poprawne wpisy, od najnowszych.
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
                Err(e) => tracing::warn!(line = n + 1, "historia: pominięto uszkodzoną linię: {e}"),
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

    /// Strona wpisów od najnowszych.
    pub fn list(&self, offset: usize, limit: usize) -> Result<HistoryPage> {
        Ok(Self::page(self.all_newest_first()?, offset, limit))
    }

    /// Wyszukiwanie podciągu (bez wielkości liter i diakrytyków) w tekście surowym i końcowym.
    /// Puste zapytanie = [`Self::list`].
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

    /// Wpis o danym id.
    pub fn get(&self, id: &str) -> Result<Option<HistoryRecord>> {
        Ok(self.all_newest_first()?.into_iter().find(|r| r.id == id))
    }

    /// Usuwa wpis (przepisanie pliku atomowo). `false` = nie było takiego id.
    pub fn delete(&self, id: &str) -> Result<bool> {
        let _g = self.guard();
        // katalog musi istnieć dla pliku blokady; brak katalogu = brak historii = nic do usunięcia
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

    /// Liczba poprawnych wpisów.
    pub fn count(&self) -> Result<usize> {
        Ok(self.all_newest_first()?.len())
    }
}
