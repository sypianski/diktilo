//! Katalogi danych i stanu rdzenia + bezpieczny zapis plików prywatnych (TASK-47).
//!
//! UWAGA (Steam Deck): stara usługa Python używa `~/.local/state/diktilo/` (FIFO `ctl`,
//! `stato.json`, WAV). Nowy kod NIE zapisuje tam niczego — stan (pliki ratunkowe) idzie do
//! `~/.local/state/diktilo-gui/`, historia do `~/.local/share/diktilo/`.
//!
//! Każdą ścieżkę da się nadpisać zmienną środowiskową (testy nie dotykają `$HOME`):
//! `DIKTILO_STATE_DIR`, `DIKTILO_DATA_DIR`, `DIKTILO_MODES` (+ `DIKTILO_CONFIG` z `config`);
//! bez nich obowiązują `XDG_STATE_HOME` / `XDG_DATA_HOME` / `XDG_CONFIG_HOME` (crate `dirs`).

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};

/// Nadpisanie katalogu stanu (pliki ratunkowe).
pub const STATE_DIR_ENV: &str = "DIKTILO_STATE_DIR";
/// Nadpisanie katalogu danych (historia).
pub const DATA_DIR_ENV: &str = "DIKTILO_DATA_DIR";
/// Nadpisanie pliku trybów.
pub const MODES_ENV: &str = "DIKTILO_MODES";
/// Nazwa katalogu stanu — celowo NIE `diktilo` (kolizja ze starą usługą Python na Decku).
pub const STATE_DIR_NAME: &str = "diktilo-gui";
/// Katalog starej usługi Python w `$XDG_STATE_HOME` — zakazany dla nowego kodu.
pub const LEGACY_STATE_DIR_NAME: &str = "diktilo";
/// Plik historii w katalogu danych.
pub const HISTORY_FILE: &str = "historia.jsonl";
/// Plik trybów obok `config.toml`.
pub const MODES_FILE: &str = "tryby.toml";

/// Katalog stanu: `$DIKTILO_STATE_DIR` albo `$XDG_STATE_HOME/diktilo-gui`
/// (`~/.local/state/diktilo-gui`).
pub fn state_dir() -> Option<PathBuf> {
    state_dir_from(
        std::env::var_os(STATE_DIR_ENV),
        dirs::state_dir().or_else(dirs::data_local_dir),
    )
}

/// Wersja [`state_dir`] z jawnymi wejściami (testowalna bez zmiennych środowiskowych).
pub fn state_dir_from(env: Option<OsString>, xdg_state: Option<PathBuf>) -> Option<PathBuf> {
    match env.filter(|v| !v.is_empty()) {
        Some(p) => Some(PathBuf::from(p)),
        None => xdg_state.map(|d| d.join(STATE_DIR_NAME)),
    }
}

/// Katalog danych: `$DIKTILO_DATA_DIR` albo `$XDG_DATA_HOME/diktilo` (`~/.local/share/diktilo`).
pub fn data_dir() -> Option<PathBuf> {
    match std::env::var_os(DATA_DIR_ENV).filter(|v| !v.is_empty()) {
        Some(p) => Some(PathBuf::from(p)),
        None => dirs::data_dir().map(|d| d.join("diktilo")),
    }
}

/// Plik historii transkrypcji (`historia.jsonl` w [`data_dir`]).
pub fn history_path() -> Result<PathBuf> {
    data_dir()
        .map(|d| d.join(HISTORY_FILE))
        .ok_or_else(|| Error::Config("brak katalogu danych".into()))
}

/// Plik trybów: `$DIKTILO_MODES` albo `tryby.toml` obok pliku configu
/// (respektuje `DIKTILO_CONFIG`).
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

/// Czy `p` leży w katalogu starej usługi Python (`<home>/.local/state/diktilo`)?
pub fn is_in_legacy_state_dir(p: &Path, home: &Path) -> bool {
    p.starts_with(home.join(".local/state").join(LEGACY_STATE_DIR_NAME))
}

/// Tworzy katalog `0700` (rekurencyjnie) i zaostrza jego uprawnienia, gdy już istniał.
pub fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

/// Zapis atomowy pliku prywatnego: plik tymczasowy `0600` w tym samym katalogu → `fsync` →
/// `rename` → `fsync` katalogu. Brakujący katalog powstaje z `0700` (istniejącego nie
/// zmienia). Plik docelowy po zapisie ma zawsze `0600`.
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
        // nadpisanie zmienną (pusta = brak nadpisania)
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
        // brak śmieci po plikach tymczasowych
        assert_eq!(std::fs::read_dir(dir.join("sub")).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
