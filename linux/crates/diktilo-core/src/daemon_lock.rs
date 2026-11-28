//! Blokada procesu demona (F9, TASK-57): `diktilo run` (CLI) i demon w oknie (`diktilo-okno`)
//! nie mogą działać jednocześnie — dwa backendy skrótu dawałyby podwójne nagrania.
//!
//! `File::try_lock` (flock) na `<state_dir>/daemon.lock` (`~/.local/state/diktilo-gui/`, katalog
//! `0700`, plik `0600`; NIGDY `~/.local/state/diktilo/` starej usługi Python). Jądro zwalnia
//! flock przy zamknięciu deskryptora, także po awarii/SIGKILL — stary plik nie blokuje
//! startu. Plik zawiera pid właściciela (tylko do komunikatu). flock dotyczy otwartego opisu
//! pliku, więc drugi `acquire` w tym samym procesie też jest odrzucany.
//!
//! Blokadę bierze się PRZED wyborem backendu skrótu (drugi demon nie dotyka evdev/portalu) i
//! trzyma przez cały `App::run` ([`crate::app::App::with_daemon_lock`]).

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Nazwa pliku blokady w katalogu stanu.
pub const DAEMON_LOCK_FILE: &str = "daemon.lock";

/// Błąd przejęcia blokady demona.
#[derive(Debug)]
pub enum DaemonLockError {
    /// Inny demon diktilo trzyma blokadę (`pid` z pliku, jeśli czytelny).
    Busy { pid: Option<u32> },
    /// Brak katalogu stanu, katalog starej usługi albo błąd systemu plików.
    Io(std::io::Error),
}

impl fmt::Display for DaemonLockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy { pid } => {
                let pid = pid.map_or_else(|| "?".to_owned(), |p| p.to_string());
                write!(
                    f,
                    "diktilo już działa (pid {pid}) — zatrzymaj je albo użyj okna"
                )
            }
            Self::Io(e) => write!(f, "blokada demona diktilo: {e}"),
        }
    }
}

impl std::error::Error for DaemonLockError {}

impl From<std::io::Error> for DaemonLockError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// Trzymana blokada demona — zwalniana przy `Drop` (albo zakończeniu procesu).
#[derive(Debug)]
pub struct DaemonLock {
    _file: File,
    path: PathBuf,
}

impl DaemonLock {
    /// Blokada w [`crate::paths::state_dir`] (respektuje `DIKTILO_STATE_DIR`).
    pub fn acquire() -> Result<Self, DaemonLockError> {
        let dir = crate::paths::state_dir().ok_or_else(|| {
            DaemonLockError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "brak katalogu stanu",
            ))
        })?;
        match dirs::home_dir() {
            Some(home) => Self::acquire_in_with_home(&dir, &home),
            None => Self::acquire_in(&dir),
        }
    }

    /// Blokada w podanym katalogu (tworzonym `0700`).
    pub fn acquire_in(dir: &Path) -> Result<Self, DaemonLockError> {
        crate::paths::ensure_private_dir(dir)?;
        let path = dir.join(DAEMON_LOCK_FILE);
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        match file.try_lock() {
            Ok(()) => {
                file.set_len(0)?;
                file.rewind()?;
                writeln!(file, "{}", std::process::id())?;
                Ok(Self { _file: file, path })
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                let mut s = String::new();
                let _ = file.read_to_string(&mut s);
                Err(DaemonLockError::Busy {
                    pid: s.trim().parse().ok(),
                })
            }
            Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// Jak [`Self::acquire_in`], ale odmawia katalogu starej usługi Python
    /// (`<home>/.local/state/diktilo`).
    pub fn acquire_in_with_home(dir: &Path, home: &Path) -> Result<Self, DaemonLockError> {
        if crate::paths::is_in_legacy_state_dir(dir, home) {
            return Err(DaemonLockError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "{} należy do starej usługi Python — ustaw inny DIKTILO_STATE_DIR",
                    dir.display()
                ),
            )));
        }
        Self::acquire_in(dir)
    }

    /// Ścieżka pliku blokady.
    pub fn path(&self) -> &Path {
        &self.path
    }
}
