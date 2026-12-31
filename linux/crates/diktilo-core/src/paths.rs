//! Core data and state directories + safe writing of private files (TASK-47).
//!
//! NOTE (Steam Deck): the old Python service uses `~/.local/state/diktilo/` (FIFO `ctl`,
//! `stato.json`, WAV). New code writes NOTHING there — state (rescue files) goes to
//! `~/.local/state/diktilo-gui/`, history to `~/.local/share/diktilo/`.
//!
//! Every path can be overridden by an environment variable (tests do not touch `$HOME`):
//! `DIKTILO_STATE_DIR`, `DIKTILO_DATA_DIR`, `DIKTILO_MODES` (+ `DIKTILO_CONFIG` from `config`);
//! without them `XDG_STATE_HOME` / `XDG_DATA_HOME` / `XDG_CONFIG_HOME` apply (the `dirs` crate).

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Override of the state directory (rescue files).
pub const STATE_DIR_ENV: &str = "DIKTILO_STATE_DIR";
/// Override of the data directory (history).
pub const DATA_DIR_ENV: &str = "DIKTILO_DATA_DIR";
/// Override of the modes file.
pub const MODES_ENV: &str = "DIKTILO_MODES";
/// Name of the state directory — deliberately NOT `diktilo` (collision with the old Python service on the Deck).
pub const STATE_DIR_NAME: &str = "diktilo-gui";
/// Directory of the old Python service in `$XDG_STATE_HOME` — forbidden for new code.
pub const LEGACY_STATE_DIR_NAME: &str = "diktilo";
/// History file in the data directory.
pub const HISTORY_FILE: &str = "historia.jsonl";
/// Modes file next to `config.toml`.
pub const MODES_FILE: &str = "tryby.toml";

/// State directory: `$DIKTILO_STATE_DIR` or `$XDG_STATE_HOME/diktilo-gui`
/// (`~/.local/state/diktilo-gui`).
pub fn state_dir() -> Option<PathBuf> {
    state_dir_from(
        std::env::var_os(STATE_DIR_ENV),
        dirs::state_dir().or_else(dirs::data_local_dir),
    )
}

/// A version of [`state_dir`] with explicit inputs (testable without environment variables).
pub fn state_dir_from(env: Option<OsString>, xdg_state: Option<PathBuf>) -> Option<PathBuf> {
    match env.filter(|v| !v.is_empty()) {
        Some(p) => Some(PathBuf::from(p)),
        None => xdg_state.map(|d| d.join(STATE_DIR_NAME)),
    }
}

/// Data directory: `$DIKTILO_DATA_DIR` or `$XDG_DATA_HOME/diktilo` (`~/.local/share/diktilo`).
pub fn data_dir() -> Option<PathBuf> {
    match std::env::var_os(DATA_DIR_ENV).filter(|v| !v.is_empty()) {
        Some(p) => Some(PathBuf::from(p)),
        None => dirs::data_dir().map(|d| d.join("diktilo")),
    }
}

/// Transcription history file (`historia.jsonl` in [`data_dir`]).
pub fn history_path() -> Result<PathBuf> {
    data_dir()
        .map(|d| d.join(HISTORY_FILE))
        .ok_or_else(|| Error::Config("brak katalogu danych".into()))
}

/// Modes file: `$DIKTILO_MODES` or `tryby.toml` next to the config file
/// (respects `DIKTILO_CONFIG`).
pub fn modes_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os(MODES_ENV).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let cfg = crate::config::config_path()?;
    Ok(cfg
        .parent()
        .map(|d| d.join(MODES_FILE))
        .unwrap_or_else(|| PathBuf::from(MODES_FILE)))
}

/// Whether `p` lies in the directory of the old Python service (`<home>/.local/state/diktilo`)?
pub fn is_in_legacy_state_dir(p: &Path, home: &Path) -> bool {
    p.starts_with(home.join(".local/state").join(LEGACY_STATE_DIR_NAME))
}

/// Creates a `0700` directory (recursively) and tightens its permissions if it already existed.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Atomic write of a private file: a `0600` temporary file in the same directory → `fsync` →
/// `rename` → `fsync` of the directory. A missing directory is created with `0700` (an existing one
/// is not changed). The target file always has `0600` after the write.
pub fn write_atomic_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if !dir.exists() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let name = path
        .file_name()
        .ok_or_else(|| std::io::Error::other("ścieżka bez nazwy pliku"))?
        .to_string_lossy()
        .into_owned();
    let mut tmp = None;
    for n in 0..100u32 {
        let p = dir.join(format!(".{name}.tmp-{}-{n}", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&p)
        {
            Ok(f) => {
                tmp = Some((p, f));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    let (tmp_path, mut f) =
        tmp.ok_or_else(|| std::io::Error::other("brak wolnej nazwy pliku tymczasowego"))?;
    let res = (|| {
        f.write_all(data)?;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp_path, path)?;
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_dir_is_not_legacy_python_dir() {
        let xdg = PathBuf::from("/home/deck/.local/state");
        let d = state_dir_from(None, Some(xdg.clone())).unwrap();
        assert_eq!(d, xdg.join("diktilo-gui"));
        assert_ne!(d, xdg.join("diktilo"));
        assert!(!is_in_legacy_state_dir(&d, Path::new("/home/deck")));
        assert!(is_in_legacy_state_dir(
            &xdg.join("diktilo/stato.json"),
            Path::new("/home/deck")
        ));
        // override by variable (empty = no override)
        assert_eq!(
            state_dir_from(Some("/tmp/x".into()), Some(xdg.clone())).unwrap(),
            PathBuf::from("/tmp/x")
        );
        assert_eq!(
            state_dir_from(Some("".into()), Some(xdg.clone())).unwrap(),
            xdg.join("diktilo-gui")
        );
    }

    #[test]
    fn atomic_write_is_private_and_replaces() {
        let dir = std::env::temp_dir().join(format!("diktilo-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join("sub/plik.toml");
        write_atomic_private(&p, b"a").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_atomic_private(&p, b"bb").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"bb");
        let mode = |q: &Path| std::fs::metadata(q).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&p), 0o600);
        assert_eq!(mode(&dir.join("sub")), 0o700);
        // no leftovers from temporary files
        assert_eq!(std::fs::read_dir(dir.join("sub")).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
