//! Modele Whisper (ggml) we wspólnym cache Hugging Face (TASK-84, PC-012).
//!
//! Kontrakt dzielony z Bernardinem i Diktilo na macOS (`decyzje/PC-012-…`, ten sam tekst co
//! `bernardino/docs/wspolny-magazyn-modeli.md`): plik leży w
//! `<cache>/models--{org}--{repo}/blobs/{sha256}`, a `snapshots/{commit}/{plik}` to symlink
//! WZGLĘDNY `../../blobs/{sha256}`. Katalog cache: `HF_HUB_CACHE` > `HF_HOME/hub` >
//! `XDG_CACHE_HOME/huggingface/hub` > `~/.cache/huggingface/hub`.
//!
//! Ten moduł tylko ODCZYTUJE i migruje (Diktilo Linux nie pobiera modeli samo — komunikat o
//! braku modelu wskazuje `hf download` z przypiętym commitem). Zasady:
//!
//! * znamy SHA-256 → blob `blobs/{sha}` o oczekiwanym rozmiarze jest modelem bez liczenia sumy
//!   (nazwa bloba = suma); brakujący symlink w `snapshots/` jest dopisywany;
//! * plik spoza tej konwencji (cudzy snapshot, stara ścieżka apki) jest weryfikowany PEŁNYM
//!   SHA-256 — wynik pamiętany w procesie (klucz: ścieżka + rozmiar + mtime), więc suma liczy
//!   się raz na uruchomienie demona, a po migracji plik i tak leży już jako blob;
//! * zła suma/rozmiar = błąd z czytelnym komunikatem; cudzego pliku NIGDY nie kasujemy;
//! * migracja starego pliku: `rename` do `blobs/{sha}` (ten sam wolumen) albo kopia przez
//!   `.incomplete` i `rename`, potem symlink w `snapshots/`; pod blokadą `flock` z `.locks/`
//!   (zajęta przez inny program → używamy starego pliku w miejscu, bez migracji).
//!
//! Środowisko ([`CacheEnv`]) jest wstrzykiwane — testy nie dotykają prawdziwego
//! `~/.cache/huggingface`.

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};

/// Model z przypiętym commitem i sumą (jeden wiersz tabeli z PC-012).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    /// `org/repo` na Hugging Face.
    pub repo: &'static str,
    /// Pełny commit (40 znaków hex).
    pub commit: &'static str,
    /// Plik w repozytorium (może mieć podkatalogi).
    pub file: &'static str,
    pub size: u64,
    /// SHA-256 treści (64 znaki hex, małe litery) — jednocześnie nazwa bloba.
    pub sha256: &'static str,
}

/// Domyślny model Diktilo (identyczny wiersz jak w PC-012 i `catalog.json` Bernardina).
pub const DEFAULT_SPEC: ModelSpec = ModelSpec {
    repo: "ggerganov/whisper.cpp",
    commit: "5359861c739e955e79d9a303bcbc70fb988958b1",
    file: "ggml-large-v3-turbo-q5_0.bin",
    size: 574_041_195,
    sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
};

impl ModelSpec {
    /// `models--{org}--{repo}`.
    pub fn repo_dir_name(&self) -> String {
        format!("models--{}", self.repo.replace('/', "--"))
    }

    /// URL z przypiętym commitem (nie `main`).
    pub fn url(&self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repo, self.commit, self.file
        )
    }

    /// Sama nazwa pliku (ostatni składnik `file`).
    pub fn file_name(&self) -> &str {
        self.file.rsplit('/').next().unwrap_or(self.file)
    }
}

/// Zmienne środowiska istotne dla położenia cache (puste = nieustawione).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheEnv {
    pub hf_hub_cache: Option<PathBuf>,
    pub hf_home: Option<PathBuf>,
    pub xdg_cache_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl CacheEnv {
    /// Środowisko bieżącego procesu (jedyne miejsce, które czyta zmienne globalnie).
    pub fn from_process() -> Self {
        let var = |k: &str| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            hf_hub_cache: var("HF_HUB_CACHE"),
            hf_home: var("HF_HOME"),
            xdg_cache_home: var("XDG_CACHE_HOME"),
            home: dirs::home_dir(),
        }
    }

    /// Katalog cache wg PC-012; `None` tylko bez `$HOME` i bez żadnej zmiennej.
    pub fn cache_dir(&self) -> Option<PathBuf> {
        if let Some(p) = &self.hf_hub_cache {
            return Some(p.clone());
        }
        if let Some(p) = &self.hf_home {
            return Some(p.join("hub"));
        }
        if let Some(p) = &self.xdg_cache_home {
            return Some(p.join("huggingface").join("hub"));
        }
        self.home
            .as_ref()
            .map(|h| h.join(".cache").join("huggingface").join("hub"))
    }
}

/// Wynik szukania.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// Gotowy plik modelu (ścieżka `snapshots/{commit}/{plik}`, a gdy się nie da — blob).
    Found(PathBuf),
    /// Nie ma go ani w cache, ani w starym miejscu.
    Missing,
}

/// Katalog repozytorium w cache: `<cache>/models--{org}--{repo}`.
pub fn repo_dir(spec: &ModelSpec, cache: &Path) -> PathBuf {
    cache.join(spec.repo_dir_name())
}

/// `blobs/{sha256}`.
pub fn blob_path(spec: &ModelSpec, cache: &Path) -> PathBuf {
    repo_dir(spec, cache).join("blobs").join(spec.sha256)
}

/// `snapshots/{commit}/{plik}`.
pub fn snapshot_path(spec: &ModelSpec, cache: &Path) -> PathBuf {
    repo_dir(spec, cache)
        .join("snapshots")
        .join(spec.commit)
        .join(spec.file)
}

/// Szuka modelu: cache HF → `legacy` (stara ścieżka apki, z migracją do cache).
///
/// `Err` = plik jest, ale ma złą wielkość/sumę (komunikat po polsku, nic nie kasujemy).
pub fn resolve(spec: &ModelSpec, env: &CacheEnv, legacy: Option<&Path>) -> Result<Lookup> {
    let Some(cache) = env.cache_dir() else {
        return Ok(Lookup::Missing);
    };
    let blob = blob_path(spec, &cache);
    let snap = snapshot_path(spec, &cache);

    // 1. blob o znanej nazwie (suma = nazwa): wystarczy rozmiar.
    if let Ok(m) = std::fs::metadata(&blob) {
        if m.is_file() {
            if m.len() != spec.size {
                return Err(Error::Config(format!(
                    "plik modelu {} we wspólnym cache Hugging Face ma zły rozmiar ({} B, \
                     oczekiwano {} B) — pobieranie przerwane? Usuń go ręcznie i pobierz od nowa \
                     (nic nie kasuję sam)",
                    spec.file,
                    m.len(),
                    spec.size
                )));
            }
            if let Err(e) = ensure_snapshot_link(spec, &cache) {
                tracing::warn!("model_cache: nie udało się dopisać symlinku w snapshots: {e}");
            }
            return Ok(Lookup::Found(if snap.is_file() { snap } else { blob }));
        }
    }

    // 2. cudzy snapshot bez bloba o naszej nazwie (np. kopia, inna konwencja): pełna suma raz.
    if snap.is_file() {
        verify_full(&snap, spec)?;
        return Ok(Lookup::Found(snap));
    }

    // 3. stara ścieżka apki → weryfikacja sumy i migracja.
    if let Some(old) = legacy {
        if old.is_file() {
            verify_full(old, spec)?;
            let is_symlink = std::fs::symlink_metadata(old)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if is_symlink {
                // użytkownik sam podlinkował plik — nie ruszamy
                return Ok(Lookup::Found(old.to_path_buf()));
            }
            return Ok(Lookup::Found(match migrate(spec, &cache, old) {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!("model_cache: migracja do cache nie powiodła się ({e}); używam starego pliku");
                    old.to_path_buf()
                }
            }));
        }
    }
    Ok(Lookup::Missing)
}

/// Przenosi zweryfikowany stary plik do `blobs/{sha}` + symlink w `snapshots/`; na starej
/// ścieżce zostaje symlink do snapshotu (stara usługa Python nadal widzi model).
fn migrate(spec: &ModelSpec, cache: &Path, old: &Path) -> std::io::Result<PathBuf> {
    let blob = blob_path(spec, cache);
    let blobs_dir = blob.parent().expect("blobs/");
    std::fs::create_dir_all(blobs_dir)?;
    write_cachedir_tag(cache);
    let lock = match lock_blob(spec, cache)? {
        Some(l) => l,
        None => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "blob blokuje inny program",
            ))
        }
    };
    if !blob.exists() {
        move_file(old, &blob, spec.sha256)?;
    } else {
        // ktoś zdążył położyć blob: stary plik już niepotrzebny — ale najpierw rozmiar bloba
        if std::fs::metadata(&blob)?.len() != spec.size {
            return Err(std::io::Error::other("blob w cache ma zły rozmiar"));
        }
        std::fs::remove_file(old)?;
    }
    ensure_snapshot_link(spec, cache)?;
    drop(lock);
    let snap = snapshot_path(spec, cache);
    // symlink na starym miejscu — best effort
    if !old.exists() {
        let _ = std::os::unix::fs::symlink(&snap, old);
    }
    Ok(snap)
}

/// `rename`, a gdy nie wolno (inny wolumen) — kopia do `{blob}.incomplete`, `rename`, usunięcie
/// źródła dopiero po sukcesie.
fn move_file(src: &Path, dst: &Path, sha: &str) -> std::io::Result<()> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let tmp = dst.with_file_name(format!("{sha}.incomplete"));
    let res = (|| {
        let mut from = std::fs::File::open(src)?;
        let mut to = std::fs::File::create(&tmp)?;
        std::io::copy(&mut from, &mut to)?;
        to.sync_all()?;
        std::fs::rename(&tmp, dst)
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::remove_file(src)
}

/// Symlink względny `snapshots/{commit}/{plik}` → `../../blobs/{sha}` (więcej `../` dla plików
/// w podkatalogach). Symlink wskazujący gdzie indziej jest podmieniany; zwykły plik zostaje.
fn ensure_snapshot_link(spec: &ModelSpec, cache: &Path) -> std::io::Result<()> {
    let snap = snapshot_path(spec, cache);
    let depth = 1 + spec.file.split('/').count();
    let target = format!("{}blobs/{}", "../".repeat(depth), spec.sha256);
    if let Ok(m) = std::fs::symlink_metadata(&snap) {
        if m.file_type().is_symlink() {
            if std::fs::read_link(&snap).ok().as_deref() == Some(Path::new(&target)) {
                return Ok(());
            }
            std::fs::remove_file(&snap)?;
        } else {
            return Ok(()); // zwykły plik (np. kopia) — nie ruszamy
        }
    }
    if let Some(dir) = snap.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::os::unix::fs::symlink(target, &snap)
}

/// `CACHEDIR.TAG` jak w huggingface_hub (best effort, opcjonalny wg PC-012).
fn write_cachedir_tag(cache: &Path) {
    let tag = cache.join("CACHEDIR.TAG");
    if !tag.exists() {
        let _ = std::fs::write(
            tag,
            "Signature: 8a477f597d28d172789f06886806bc55\n\
             # This file is a cache directory tag created by diktilo (TASK-84).\n\
             # For information about cache directory tags see https://bford.info/cachedir/\n",
        );
    }
}

/// Blokada `.locks/models--…/{sha}.lock` (exclusive `flock`, nieblokująca). `None` = zajęta.
fn lock_blob(spec: &ModelSpec, cache: &Path) -> std::io::Result<Option<LockGuard>> {
    let dir = cache.join(".locks").join(spec.repo_dir_name());
    std::fs::create_dir_all(&dir)?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{}.lock", spec.sha256)))?;
    // SAFETY: poprawny deskryptor otwartego pliku; flock nie dotyka pamięci.
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(Some(LockGuard(f)))
    } else {
        Ok(None)
    }
}

/// Zwolnienie blokady = zamknięcie pliku.
struct LockGuard(#[allow(dead_code)] std::fs::File);

/// Pełna weryfikacja: rozmiar, potem SHA-256 (wynik pamiętany w procesie).
fn verify_full(path: &Path, spec: &ModelSpec) -> Result<()> {
    let meta = std::fs::metadata(path)?;
    if meta.len() != spec.size {
        return Err(Error::Config(format!(
            "plik modelu {} ma zły rozmiar ({} B, oczekiwano {} B) — to nie jest model \
             `{}` z commitu {}; nie ruszam go. Pobierz właściwy do cache Hugging Face albo \
             wskaż własny plik w local_model",
            spec.file,
            meta.len(),
            spec.size,
            spec.file,
            &spec.commit[..8.min(spec.commit.len())]
        )));
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    type MemoKey = (PathBuf, u64, u128, &'static str);
    static MEMO: OnceLock<Mutex<HashMap<MemoKey, bool>>> = OnceLock::new();
    let key = (path.to_path_buf(), meta.len(), mtime, spec.sha256);
    let memo = MEMO.get_or_init(Default::default);
    let known = memo.lock().unwrap().get(&key).copied();
    let ok = match known {
        Some(v) => v,
        None => {
            let v = sha256_file(path)? == spec.sha256;
            memo.lock().unwrap().insert(key, v);
            v
        }
    };
    if ok {
        Ok(())
    } else {
        Err(Error::Config(format!(
            "plik modelu {} ma złą sumę SHA-256 (oczekiwano {}) — uszkodzony albo to inny model; \
             nie używam go i nie kasuję. Pobierz model do cache Hugging Face od nowa",
            spec.file, spec.sha256
        )))
    }
}

/// SHA-256 (hex) bajtów — dla testów i małych danych.
pub fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

/// SHA-256 (hex) pliku, strumieniowo (bufor 1 MiB).
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const ABC: ModelSpec = ModelSpec {
        repo: "org/repo",
        commit: "0123456789012345678901234567890123456789",
        file: "m.bin",
        size: 3,
        sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
    };

    fn tmp(tag: &str) -> PathBuf {
        static N: AtomicUsize = AtomicUsize::new(0);
        let d = std::env::temp_dir().join(format!(
            "diktilo-mc-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn env_in(root: &Path) -> CacheEnv {
        CacheEnv {
            home: Some(root.join("home")),
            ..CacheEnv::default()
        }
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(sha256_hex(b"abc"), ABC.sha256);
    }

    #[test]
    fn cache_dir_precedence() {
        let p = |s: &str| Some(PathBuf::from(s));
        let mut e = CacheEnv {
            hf_hub_cache: p("/a"),
            hf_home: p("/b"),
            xdg_cache_home: p("/c"),
            home: p("/h"),
        };
        assert_eq!(e.cache_dir(), p("/a"));
        e.hf_hub_cache = None;
        assert_eq!(e.cache_dir(), p("/b/hub"));
        e.hf_home = None;
        assert_eq!(e.cache_dir(), p("/c/huggingface/hub"));
        e.xdg_cache_home = None;
        assert_eq!(e.cache_dir(), p("/h/.cache/huggingface/hub"));
        e.home = None;
        assert_eq!(e.cache_dir(), None);
    }

    #[test]
    fn layout_names() {
        let c = Path::new("/c");
        assert_eq!(
            blob_path(&ABC, c),
            Path::new("/c/models--org--repo/blobs").join(ABC.sha256)
        );
        assert_eq!(
            snapshot_path(&ABC, c),
            Path::new("/c/models--org--repo/snapshots")
                .join(ABC.commit)
                .join("m.bin")
        );
        assert!(DEFAULT_SPEC.url().ends_with(
            "/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-large-v3-turbo-q5_0.bin"
        ));
    }

    #[test]
    fn missing_everywhere() {
        let root = tmp("missing");
        let legacy = root.join("stary.bin");
        assert_eq!(
            resolve(&ABC, &env_in(&root), Some(&legacy)).unwrap(),
            Lookup::Missing
        );
        assert_eq!(
            resolve(&ABC, &CacheEnv::default(), None).unwrap(),
            Lookup::Missing
        );
    }

    #[test]
    fn blob_in_cache_is_used_in_place_and_symlink_added() {
        let root = tmp("blob");
        let env = env_in(&root);
        let cache = env.cache_dir().unwrap();
        let blob = blob_path(&ABC, &cache);
        std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
        std::fs::write(&blob, b"abc").unwrap();
        let snap = snapshot_path(&ABC, &cache);
        assert_eq!(
            resolve(&ABC, &env, None).unwrap(),
            Lookup::Found(snap.clone())
        );
        // symlink względny, bez kopiowania
        let target = std::fs::read_link(&snap).unwrap();
        assert_eq!(
            target,
            Path::new("../../blobs").join(ABC.sha256),
            "symlink względny do bloba"
        );
        assert_eq!(std::fs::read(&snap).unwrap(), b"abc");
        // idempotentnie
        assert_eq!(resolve(&ABC, &env, None).unwrap(), Lookup::Found(snap));
    }

    #[test]
    fn symlink_depth_for_subdirectory_files() {
        let root = tmp("subdir");
        let spec = ModelSpec {
            file: "a/b.bin",
            ..ABC
        };
        let env = env_in(&root);
        let cache = env.cache_dir().unwrap();
        let blob = blob_path(&spec, &cache);
        std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
        std::fs::write(&blob, b"abc").unwrap();
        let Lookup::Found(p) = resolve(&spec, &env, None).unwrap() else {
            panic!("brak")
        };
        assert_eq!(std::fs::read(&p).unwrap(), b"abc");
        assert_eq!(
            std::fs::read_link(&p).unwrap(),
            Path::new("../../../blobs").join(spec.sha256)
        );
    }

    #[test]
    fn blob_with_wrong_size_is_an_error_and_is_kept() {
        let root = tmp("badsize");
        let env = env_in(&root);
        let cache = env.cache_dir().unwrap();
        let blob = blob_path(&ABC, &cache);
        std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
        std::fs::write(&blob, b"ab").unwrap();
        let e = resolve(&ABC, &env, None).unwrap_err().to_string();
        assert!(e.contains("zły rozmiar"), "{e}");
        assert!(blob.exists(), "cudzego pliku nie kasujemy");
    }

    #[test]
    fn foreign_snapshot_is_verified_by_sum() {
        let root = tmp("foreign");
        let env = env_in(&root);
        let cache = env.cache_dir().unwrap();
        let snap = snapshot_path(&ABC, &cache);
        std::fs::create_dir_all(snap.parent().unwrap()).unwrap();
        std::fs::write(&snap, b"abc").unwrap();
        assert_eq!(
            resolve(&ABC, &env, None).unwrap(),
            Lookup::Found(snap.clone())
        );
    }

    #[test]
    fn foreign_snapshot_with_bad_sum_is_refused_and_kept() {
        let root = tmp("foreignbad");
        let env = env_in(&root);
        let snap = snapshot_path(&ABC, &env.cache_dir().unwrap());
        std::fs::create_dir_all(snap.parent().unwrap()).unwrap();
        // ta sama długość, inna treść → zła suma
        std::fs::write(&snap, b"abd").unwrap();
        let e = resolve(&ABC, &env, None).unwrap_err().to_string();
        assert!(e.contains("złą sumę"), "{e}");
        assert_eq!(std::fs::read(&snap).unwrap(), b"abd", "nie kasujemy");
    }

    #[test]
    fn legacy_file_migrates_once_and_idempotently() {
        let root = tmp("migrate");
        let env = env_in(&root);
        let cache = env.cache_dir().unwrap();
        let legacy = root.join("stary.bin");
        std::fs::write(&legacy, b"abc").unwrap();

        let snap = snapshot_path(&ABC, &cache);
        assert_eq!(
            resolve(&ABC, &env, Some(&legacy)).unwrap(),
            Lookup::Found(snap.clone())
        );
        let blob = blob_path(&ABC, &cache);
        assert_eq!(std::fs::read(&blob).unwrap(), b"abc");
        assert!(std::fs::symlink_metadata(&blob).unwrap().is_file());
        assert!(std::fs::symlink_metadata(&snap)
            .unwrap()
            .file_type()
            .is_symlink());
        // stara ścieżka nadal czytelna (symlink do snapshotu), ale to już nie osobny plik
        assert!(std::fs::symlink_metadata(&legacy)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&legacy).unwrap(), b"abc");

        // drugie wywołanie: cache wygrywa, nic się nie zmienia
        assert_eq!(
            resolve(&ABC, &env, Some(&legacy)).unwrap(),
            Lookup::Found(snap.clone())
        );
        assert_eq!(std::fs::read(&blob).unwrap(), b"abc");
    }

    #[test]
    fn legacy_with_bad_sum_is_refused_and_untouched() {
        let root = tmp("legacybad");
        let env = env_in(&root);
        let legacy = root.join("stary.bin");
        std::fs::write(&legacy, b"xyz").unwrap();
        let e = resolve(&ABC, &env, Some(&legacy)).unwrap_err().to_string();
        assert!(e.contains("złą sumę"), "{e}");
        assert_eq!(std::fs::read(&legacy).unwrap(), b"xyz");
        assert!(!blob_path(&ABC, &env.cache_dir().unwrap()).exists());
    }

    #[test]
    fn legacy_symlink_is_used_in_place() {
        let root = tmp("legacylink");
        let env = env_in(&root);
        let real = root.join("gdzie-indziej.bin");
        std::fs::write(&real, b"abc").unwrap();
        let legacy = root.join("stary.bin");
        std::os::unix::fs::symlink(&real, &legacy).unwrap();
        assert_eq!(
            resolve(&ABC, &env, Some(&legacy)).unwrap(),
            Lookup::Found(legacy.clone())
        );
        assert!(!blob_path(&ABC, &env.cache_dir().unwrap()).exists());
    }

    #[test]
    fn locked_blob_falls_back_to_legacy_in_place() {
        let root = tmp("locked");
        let env = env_in(&root);
        let cache = env.cache_dir().unwrap();
        let legacy = root.join("stary.bin");
        std::fs::write(&legacy, b"abc").unwrap();
        let _held = lock_blob(&ABC, &cache).unwrap().expect("blokada wolna");
        // flock jest per otwarty opis pliku — drugi open() w tym samym procesie też się blokuje
        assert_eq!(
            resolve(&ABC, &env, Some(&legacy)).unwrap(),
            Lookup::Found(legacy.clone())
        );
        assert!(legacy.is_file());
        assert!(!std::fs::symlink_metadata(&legacy)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn move_file_copy_fallback_keeps_content_and_removes_source() {
        // rename na nieistniejący katalog docelowy zawodzi → ścieżka kopii też zawiedzie
        // (brak katalogu), a źródło ma zostać nietknięte
        let root = tmp("move");
        let src = root.join("a.bin");
        std::fs::write(&src, b"abc").unwrap();
        let dst = root.join("brak-katalogu").join("b");
        assert!(move_file(&src, &dst, ABC.sha256).is_err());
        assert_eq!(std::fs::read(&src).unwrap(), b"abc");
        // zwykły ruch
        let dst = root.join("b.bin");
        move_file(&src, &dst, ABC.sha256).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"abc");
    }
}
