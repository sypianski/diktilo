//! Single window instance without extra dependencies (TASK-55).
//!
//! Instead of `tauri-plugin-single-instance` (on Linux: a name on the session D-Bus bus through
//! its own copy of `zbus`, plus the plugin's permissions) — a file lock and a Unix socket in a
//! private directory:
//!
//! 1. `diktilo-okno.lock` — `File::try_lock` (flock, released by the kernel even after a crash).
//!    Whoever holds it is the main instance: removes the old socket and listens on `diktilo-okno.sock`.
//! 2. A subsequent launch does not get the lock → connects to the socket, sends `show\n` and exits;
//!    the main instance shows the window.
//!
//! Directory: `$XDG_RUNTIME_DIR` (user only, cleaned on logout), otherwise the core's state
//! directory `~/.local/state/diktilo-gui/` (`0700`). The protocol accepts only `show`
//! (max 16 bytes, read timeout) — nothing else triggers any action.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Lock file name.
pub const LOCK_FILE: &str = "diktilo-okno.lock";
/// Socket name.
pub const SOCKET_FILE: &str = "diktilo-okno.sock";
/// The only supported message.
pub const SHOW: &[u8] = b"show\n";

/// Result of an attempt to become the main instance.
#[derive(Debug)]
pub enum Instance {
    /// This instance is the main one — hold the value for the whole lifetime of the process.
    Primary(Primary),
    /// Another instance is already running and received a request to show the window.
    Secondary,
}

/// Main instance: lock + socket.
#[derive(Debug)]
pub struct Primary {
    _lock: File,
    listener: UnixListener,
    socket: PathBuf,
}

/// Default lock/socket directory.
pub fn default_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .or_else(diktilo_core::paths::state_dir)
}

/// Tries to become the main instance in `dir`. When another is running, sends it `show`.
pub fn acquire(dir: &Path) -> std::io::Result<Instance> {
    diktilo_core::paths::ensure_private_dir(dir)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK_FILE))?;
    let socket = dir.join(SOCKET_FILE);
    match lock.try_lock() {
        Ok(()) => {
            let _ = std::fs::remove_file(&socket); // after the previous instance crashed
            let listener = UnixListener::bind(&socket)?;
            Ok(Instance::Primary(Primary {
                _lock: lock,
                listener,
                socket,
            }))
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            // The main instance may not have finished bind yet — a few attempts.
            let mut last = None;
            for _ in 0..20 {
                match UnixStream::connect(&socket) {
                    Ok(mut s) => {
                        s.write_all(SHOW)?;
                        return Ok(Instance::Secondary);
                    }
                    Err(e) => last = Some(e),
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(last.unwrap_or_else(|| std::io::Error::other("brak gniazda instancji")))
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

impl Primary {
    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// Listens in a separate thread: every valid `show` calls `on_show`.
    /// The thread lives until the end of the process (the lock is moved into the thread).
    pub fn listen<F>(self, on_show: F) -> std::io::Result<std::thread::JoinHandle<()>>
    where
        F: Fn() + Send + 'static,
    {
        std::thread::Builder::new()
            .name("diktilo-instancja".into())
            .spawn(move || {
                let Primary {
                    _lock, listener, ..
                } = self;
                for conn in listener.incoming() {
                    let Ok(mut c) = conn else { continue };
                    let _ = c.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut buf = [0u8; 16];
                    let mut n = 0;
                    while n < buf.len() {
                        match c.read(&mut buf[n..]) {
                            Ok(0) | Err(_) => break,
                            Ok(k) => n += k,
                        }
                        if buf[..n].ends_with(b"\n") {
                            break;
                        }
                    }
                    if &buf[..n] == SHOW {
                        on_show();
                    } else {
                        tracing::warn!("gniazdo instancji: nieznana wiadomość — pomijam");
                    }
                }
            })
    }
}
