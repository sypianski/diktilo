//! Whisper models (ggml) in the shared Hugging Face cache (TASK-84, PC-012).
//!
//! A contract shared with Bernardino and Diktilo on macOS (`decyzje/PC-012-…`, the same text as
//! `bernardino/docs/wspolny-magazyn-modeli.md`): the file lives in
//! `<cache>/models--{org}--{repo}/blobs/{sha256}`, and `snapshots/{commit}/{file}` is a
//! RELATIVE symlink `../../blobs/{sha256}`. Cache directory: `HF_HUB_CACHE` > `HF_HOME/hub` >
//! `XDG_CACHE_HOME/huggingface/hub` > `~/.cache/huggingface/hub`.
//!
//! The daemon only READS and migrates; the one place that downloads is [`download`], called by
//! `diktilo setup` after the user agreed to it. Rules:
//!
//! * we know the SHA-256 → the blob `blobs/{sha}` of the expected size is the model without computing the sum
//!   (the blob name = the sum); a missing symlink in `snapshots/` is added;
//! * a file outside this convention (someone else's snapshot, the app's old path) is verified with the FULL
//!   SHA-256 — the result is remembered in the process (key: path + size + mtime), so the sum is computed
//!   once per daemon run, and after migration the file already lives as a blob anyway;
//! * a wrong sum/size = an error with a readable message; we NEVER delete someone else's file;
//! * migrating an old file: `rename` to `blobs/{sha}` (same volume) or a copy via
//!   `.incomplete` and `rename`, then a symlink in `snapshots/`; under a `flock` lock from `.locks/`
//!   (held by another program → we use the old file in place, without migration).
//!
//! The environment ([`CacheEnv`]) is injected — tests do not touch the real
//! `~/.cache/huggingface`.

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::lang::tr;

/// A model with a pinned commit and sum (one row of the table from PC-012).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelSpec {
    /// `org/repo` on Hugging Face.
    pub repo: &'static str,
    /// Full commit (40 hex characters).
    pub commit: &'static str,
    /// File in the repository (may have subdirectories).
    pub file: &'static str,
    pub size: u64,
    /// SHA-256 of the content (64 hex characters, lowercase) — at the same time the blob name.
    pub sha256: &'static str,
}

/// The default Diktilo model (the same row as in PC-012 and Bernardino's `catalog.json`).
pub const DEFAULT_SPEC: ModelSpec = ModelSpec {
    repo: "ggerganov/whisper.cpp",
    commit: "5359861c739e955e79d9a303bcbc70fb988958b1",
    file: "ggml-large-v3-turbo-q5_0.bin",
    size: 574_041_195,
    sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
};

/// Smaller models from the same commit, offered by `diktilo setup`.
pub const SMALL_SPEC: ModelSpec = ModelSpec {
    file: "ggml-small.bin",
    size: 487_601_967,
    sha256: "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
    ..DEFAULT_SPEC
};
pub const BASE_SPEC: ModelSpec = ModelSpec {
    file: "ggml-base.bin",
    size: 147_951_465,
    sha256: "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
    ..DEFAULT_SPEC
};

impl ModelSpec {
    /// `models--{org}--{repo}`.
    pub fn repo_dir_name(&self) -> String {
        format!("models--{}", self.repo.replace('/', "--"))
    }

    /// URL with a pinned commit (not `main`).
    pub fn url(&self) -> String {
        format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            self.repo, self.commit, self.file
        )
    }

    /// The bare file name (the last component of `file`).
    pub fn file_name(&self) -> &str {
        self.file.rsplit('/').next().unwrap_or(self.file)
    }
}

/// Environment variables relevant to the cache location (empty = unset).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheEnv {
    pub hf_hub_cache: Option<PathBuf>,
    pub hf_home: Option<PathBuf>,
    pub xdg_cache_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl CacheEnv {
    /// Environment of the current process (the only place that reads global variables).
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

    /// Cache directory per PC-012; `None` only without `$HOME` and without any variable.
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

/// Search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// A ready model file (path `snapshots/{commit}/{file}`, and when that is not possible — the blob).
    Found(PathBuf),
    /// It is neither in the cache nor in the old location.
    Missing,
}

/// Repository directory in the cache: `<cache>/models--{org}--{repo}`.
pub fn repo_dir(spec: &ModelSpec, cache: &Path) -> PathBuf {
    cache.join(spec.repo_dir_name())
}

/// `blobs/{sha256}`.
pub fn blob_path(spec: &ModelSpec, cache: &Path) -> PathBuf {
    repo_dir(spec, cache).join("blobs").join(spec.sha256)
}

/// `snapshots/{commit}/{file}`.
pub fn snapshot_path(spec: &ModelSpec, cache: &Path) -> PathBuf {
    repo_dir(spec, cache)
        .join("snapshots")
        .join(spec.commit)
        .join(spec.file)
}

/// Looks for the model: HF cache → `legacy` (the app's old path, with migration to the cache).
///
/// `Err` = the file exists but has a wrong size/sum (message in Polish, we delete nothing).
pub fn resolve(spec: &ModelSpec, env: &CacheEnv, legacy: Option<&Path>) -> Result<Lookup> {
    let Some(cache) = env.cache_dir() else {
        return Ok(Lookup::Missing);
    };
    let blob = blob_path(spec, &cache);
    let snap = snapshot_path(spec, &cache);

    // 1. a blob with a known name (sum = name): the size is enough.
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

    // 2. someone else's snapshot without a blob of our name (e.g. a copy, another convention): a full sum once.
    if snap.is_file() {
        verify_full(&snap, spec)?;
        return Ok(Lookup::Found(snap));
    }

    // 3. the app's old path → verify the sum and migrate.
    if let Some(old) = legacy {
        if old.is_file() {
            verify_full(old, spec)?;
            let is_symlink = std::fs::symlink_metadata(old)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if is_symlink {
                // the user linked the file themselves — we do not touch it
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

/// Moves the verified old file to `blobs/{sha}` + a symlink in `snapshots/`; at the old
/// path a symlink to the snapshot remains (the old Python service still sees the model).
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
        // someone managed to put the blob there: the old file is no longer needed — but first the blob's size
        if std::fs::metadata(&blob)?.len() != spec.size {
            return Err(std::io::Error::other("blob w cache ma zły rozmiar"));
        }
        std::fs::remove_file(old)?;
    }
    ensure_snapshot_link(spec, cache)?;
    drop(lock);
    let snap = snapshot_path(spec, cache);
    // symlink at the old location — best effort
    if !old.exists() {
        let _ = std::os::unix::fs::symlink(&snap, old);
    }
    Ok(snap)
}

/// `rename`, and when not allowed (another volume) — a copy to `{blob}.incomplete`, `rename`, removing
/// the source only after success.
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

/// Relative symlink `snapshots/{commit}/{file}` → `../../blobs/{sha}` (more `../` for files
/// in subdirectories). A symlink pointing elsewhere is replaced; a regular file stays.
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
            return Ok(()); // a regular file (e.g. a copy) — we do not touch it
        }
    }
    if let Some(dir) = snap.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::os::unix::fs::symlink(target, &snap)
}

/// `CACHEDIR.TAG` as in huggingface_hub (best effort, optional per PC-012).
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

/// Lock `.locks/models--…/{sha}.lock` (exclusive `flock`, non-blocking). `None` = held.
fn lock_blob(spec: &ModelSpec, cache: &Path) -> std::io::Result<Option<LockGuard>> {
    let dir = cache.join(".locks").join(spec.repo_dir_name());
    std::fs::create_dir_all(&dir)?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("{}.lock", spec.sha256)))?;
    // SAFETY: a valid descriptor of an open file; flock does not touch memory.
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        Ok(Some(LockGuard(f)))
    } else {
        Ok(None)
    }
}

/// Releasing the lock = closing the file.
struct LockGuard(#[allow(dead_code)] std::fs::File);

/// No data for this long = the download is broken (it can be resumed).
const DOWNLOAD_STALL: std::time::Duration = std::time::Duration::from_secs(60);
/// Free space required beyond the size of the model.
const DOWNLOAD_MARGIN: u64 = 200 * 1024 * 1024;

/// Downloads the model from `url` (normally [`ModelSpec::url`]) into the shared cache and returns its path.
///
/// Data goes to `blobs/{sha}.incomplete` and becomes `blobs/{sha}` only after its size and SHA-256 match, so
/// nobody ever sees a partial model. An interrupted download is resumed with HTTP `Range`. `progress` gets
/// (bytes ready, all bytes). An `https` address never falls back to plain `http`, also through a redirect.
pub async fn download(
    spec: &ModelSpec,
    env: &CacheEnv,
    url: &str,
    mut progress: impl FnMut(u64, u64),
) -> Result<PathBuf> {
    use std::io::Write;

    let cache = env
        .cache_dir()
        .ok_or_else(|| Error::Config(tr("nie ustalono katalogu cache (brak $HOME)", "no cache directory (no $HOME)").into()))?;
    if let Lookup::Found(p) = resolve(spec, env, None)? {
        return Ok(p);
    }
    let blob = blob_path(spec, &cache);
    std::fs::create_dir_all(blob.parent().expect("blobs/"))?;
    write_cachedir_tag(&cache);
    let _lock = lock_blob(spec, &cache)?.ok_or_else(|| {
        Error::Config(
            tr("ten model pobiera właśnie inny program", "another program is downloading this model right now").into(),
        )
    })?;

    let partial = blob.with_file_name(format!("{}.incomplete", spec.sha256));
    let mut have = std::fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
    if have > spec.size {
        have = 0;
    }
    if have < spec.size {
        let needed = spec.size - have + DOWNLOAD_MARGIN;
        if let Some(free) = free_space(&cache).filter(|f| *f < needed) {
            return Err(Error::Config(tr(
                format!("za mało miejsca na model: wolne {} MB, potrzeba {} MB", free >> 20, needed >> 20),
                format!("not enough space for the model: {} MB free, {} MB needed", free >> 20, needed >> 20),
            )));
        }
        let http = |e: reqwest::Error| Error::Http(e.without_url().to_string());
        let client = reqwest::Client::builder()
            .https_only(url.starts_with("https://"))
            .connect_timeout(std::time::Duration::from_secs(20))
            .read_timeout(DOWNLOAD_STALL)
            .user_agent(concat!("diktilo/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(http)?;
        let mut req = client.get(url);
        if have > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={have}-"));
        }
        let mut resp = req.send().await.map_err(http)?;
        match resp.status() {
            reqwest::StatusCode::PARTIAL_CONTENT => {}
            // the server ignored the range: it sends the file from the beginning
            reqwest::StatusCode::OK => have = 0,
            other => return Err(Error::Http(format!("{}: HTTP {}", spec.file, other.as_u16()))),
        }
        let mut out = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&partial)?;
        out.set_len(have)?;
        std::io::Seek::seek(&mut out, std::io::SeekFrom::Start(have))?;
        progress(have, spec.size);
        while let Some(chunk) = resp.chunk().await.map_err(http)? {
            have += chunk.len() as u64;
            if have > spec.size {
                break;
            }
            out.write_all(&chunk)?;
            progress(have, spec.size);
        }
        out.sync_all()?;
        if have < spec.size {
            return Err(Error::Http(tr(
                format!("pobieranie przerwane po {} MB — uruchom ponownie, ruszy od tego miejsca", have >> 20),
                format!("download interrupted after {} MB — run it again, it will continue from there", have >> 20),
            )));
        }
    }
    let partial_for_sum = partial.clone();
    let sum = tokio::task::spawn_blocking(move || sha256_file(&partial_for_sum))
        .await
        .map_err(|e| Error::Config(e.to_string()))??;
    if have != spec.size || sum != spec.sha256 {
        // our own partial file: a resumed download would never fix it
        let _ = std::fs::remove_file(&partial);
        return Err(Error::Config(tr(
            format!("pobrany plik {} ma złą sumę kontrolną — usunięto go, spróbuj ponownie", spec.file),
            format!("the downloaded file {} has a wrong checksum — it was removed, try again", spec.file),
        )));
    }
    std::fs::rename(&partial, &blob)?;
    if let Err(e) = ensure_snapshot_link(spec, &cache) {
        tracing::warn!("model_cache: no symlink in snapshots: {e}");
    }
    let snap = snapshot_path(spec, &cache);
    Ok(if snap.is_file() { snap } else { blob })
}

/// Free bytes for this user on the file system of `dir`; `None` = unknown.
fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: a zeroed statvfs is valid and the path is a live NUL-terminated string.
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(path.as_ptr(), &mut st) == 0).then(|| st.f_bavail as u64 * st.f_frsize as u64)
    }
}

/// Full verification: size, then SHA-256 (the result remembered in the process).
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

/// SHA-256 (hex) of bytes — for tests and small data.
pub fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

/// SHA-256 (hex) of a file, streaming (1 MiB buffer).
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
        // relative symlink, without copying
        let target = std::fs::read_link(&snap).unwrap();
        assert_eq!(
            target,
            Path::new("../../blobs").join(ABC.sha256),
            "symlink względny do bloba"
        );
        assert_eq!(std::fs::read(&snap).unwrap(), b"abc");
        // idempotent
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
        // same length, different content → wrong sum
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
        // the old path is still readable (a symlink to the snapshot), but it is no longer a separate file
        assert!(std::fs::symlink_metadata(&legacy)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read(&legacy).unwrap(), b"abc");

        // second call: the cache wins, nothing changes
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
        // flock is per open file description — a second open() in the same process blocks too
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
        // rename to a nonexistent target directory fails → the copy path will fail too
        // (no directory), and the source must stay untouched
        let root = tmp("move");
        let src = root.join("a.bin");
        std::fs::write(&src, b"abc").unwrap();
        let dst = root.join("brak-katalogu").join("b");
        assert!(move_file(&src, &dst, ABC.sha256).is_err());
        assert_eq!(std::fs::read(&src).unwrap(), b"abc");
        // ordinary move
        let dst = root.join("b.bin");
        move_file(&src, &dst, ABC.sha256).unwrap();
        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"abc");
    }

    /// A one-file HTTP server; answers `Range` requests and records them. `limit` = bytes sent before it hangs up.
    fn serve(body: &'static [u8], limits: Vec<usize>) -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/m.bin", l.local_addr().unwrap());
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for limit in limits {
                let (mut c, _) = l.accept().unwrap();
                let mut range = String::new();
                for line in BufReader::new(c.try_clone().unwrap()).lines() {
                    let line = line.unwrap();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(r) = line.to_ascii_lowercase().strip_prefix("range: ") {
                        range = r.to_owned();
                    }
                }
                let from: usize = range
                    .strip_prefix("bytes=")
                    .and_then(|r| r.trim_end_matches('-').parse().ok())
                    .unwrap_or(0);
                log.lock().unwrap().push(range);
                let rest = &body[from..];
                let status = if from > 0 { "206 Partial Content" } else { "200 OK" };
                write!(c, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", rest.len()).unwrap();
                c.write_all(&rest[..limit.min(rest.len())]).unwrap();
            }
        });
        (url, seen)
    }

    #[tokio::test]
    async fn download_resumes_and_lands_in_the_shared_cache() {
        let root = tmp("dl");
        let env = env_in(&root);
        let (url, seen) = serve(b"abc", vec![2, 3]);
        assert!(download(&ABC, &env, &url, |_, _| {}).await.is_err(), "hung up after 2 of 3 bytes");
        assert_eq!(resolve(&ABC, &env, None).unwrap(), Lookup::Missing, "a partial file is not a model");
        let mut last = (0, 0);
        let p = download(&ABC, &env, &url, |a, b| last = (a, b)).await.unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"abc");
        assert_eq!(last, (3, 3));
        assert_eq!(*seen.lock().unwrap(), ["", "bytes=2-"]);
        let cache = env.cache_dir().unwrap();
        assert_eq!(p, snapshot_path(&ABC, &cache));
        assert_eq!(resolve(&ABC, &env, None).unwrap(), Lookup::Found(p));
        // the model is there: no request at all
        assert!(download(&ABC, &env, "http://127.0.0.1:1/", |_, _| {}).await.is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn download_rejects_wrong_content() {
        let root = tmp("dlbad");
        let env = env_in(&root);
        let (url, _) = serve(b"abX", vec![3]);
        assert!(download(&ABC, &env, &url, |_, _| {}).await.is_err());
        let blob = blob_path(&ABC, &env.cache_dir().unwrap());
        assert!(!blob.exists());
        assert!(!blob.with_file_name(format!("{}.incomplete", ABC.sha256)).exists());
        std::fs::remove_dir_all(root).unwrap();
    }
}
