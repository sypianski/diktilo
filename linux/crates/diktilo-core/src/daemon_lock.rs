//! Daemon process lock (F9, TASK-57): `diktilo run` (CLI) and the daemon in the window (`diktilo-okno`)
//! must not run at the same time — two shortcut backends would produce double recordings.
//!
//! `File::try_lock` (flock) on `<state_dir>/daemon.lock` (`~/.local/state/diktilo-gui/`, directory
//! `0700`, file `0600`; NEVER `~/.local/state/diktilo/` of the old Python service). The kernel releases
//! the flock when the descriptor is closed, also after a crash/SIGKILL — a stale file does not block
//! startup. The file contains the owner's pid (for the message only). flock applies to the open file
//! description, so a second `acquire` in the same process is rejected too.
//!
//! The lock is taken BEFORE choosing the shortcut backend (a second daemon does not touch evdev/the portal) and
//! held for the whole `App::run` ([`crate::app::App::with_daemon_lock`]).

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Lock file name in the state directory.
pub const DAEMON_LOCK_FILE: &str = "daemon.lock";

/// Error acquiring the daemon lock.
#[derive(Debug)]
pub enum DaemonLockError {
    /// Another diktilo daemon holds the lock (`pid` from the file, if readable).
    Busy { pid: Option<u32> },
    /// No state directory, the old service's directory, or a filesystem error.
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

/// A held daemon lock — released on `Drop` (or when the process ends).
#[derive(Debug)]
pub struct DaemonLock {
    _file: File,
    path: PathBuf,
}

impl DaemonLock {
    /// Lock in [`crate::paths::state_dir`] (respects `DIKTILO_STATE_DIR`).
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

    /// Lock in the given directory (created `0700`).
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

    /// Like [`Self::acquire_in`], but refuses the old Python service's directory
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

    /// Lock file path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}
