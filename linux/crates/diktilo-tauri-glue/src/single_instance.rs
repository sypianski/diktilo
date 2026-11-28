//! Jedna instancja okna bez dodatkowych zależności (TASK-55).
//!
//! Zamiast `tauri-plugin-single-instance` (na Linuksie: nazwa na sesyjnej szynie D-Bus przez
//! własną kopię `zbus`, plus uprawnienia pluginu) — blokada pliku i gniazdo uniksowe w
//! prywatnym katalogu:
//!
//! 1. `diktilo-okno.lock` — `File::try_lock` (flock, zwalniany przez jądro także po awarii).
//!    Kto ją ma, jest instancją główną: usuwa stare gniazdo i nasłuchuje na `diktilo-okno.sock`.
//! 2. Kolejne uruchomienie nie dostaje blokady → łączy się z gniazdem, wysyła `show\n` i kończy;
//!    instancja główna pokazuje okno.
//!
//! Katalog: `$XDG_RUNTIME_DIR` (tylko użytkownik, czyszczony przy wylogowaniu), inaczej katalog
//! stanu rdzenia `~/.local/state/diktilo-gui/` (`0700`). Protokół przyjmuje wyłącznie `show`
//! (maks. 16 bajtów, limit czasu odczytu) — nic innego nie wywołuje żadnej akcji.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Nazwa pliku blokady.
pub const LOCK_FILE: &str = "diktilo-okno.lock";
/// Nazwa gniazda.
pub const SOCKET_FILE: &str = "diktilo-okno.sock";
/// Jedyna obsługiwana wiadomość.
pub const SHOW: &[u8] = b"show\n";

/// Wynik próby zostania instancją główną.
#[derive(Debug)]
pub enum Instance {
    /// Ta instancja jest główna — trzymaj wartość przez cały czas życia procesu.
    Primary(Primary),
    /// Inna instancja już działa i dostała prośbę o pokazanie okna.
    Secondary,
}

/// Instancja główna: blokada + gniazdo.
#[derive(Debug)]
pub struct Primary {
    _lock: File,
    listener: UnixListener,
    socket: PathBuf,
}

/// Domyślny katalog blokady/gniazda.
pub fn default_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .or_else(diktilo_core::paths::state_dir)
}

/// Próbuje zostać instancją główną w `dir`. Gdy inna działa, wysyła jej `show`.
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
            let _ = std::fs::remove_file(&socket); // po awarii poprzedniej instancji
            let listener = UnixListener::bind(&socket)?;
            Ok(Instance::Primary(Primary {
                _lock: lock,
                listener,
                socket,
            }))
        }
        Err(std::fs::TryLockError::WouldBlock) => {
            // Główna instancja mogła jeszcze nie zdążyć z bind — kilka prób.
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

    /// Nasłuch w osobnym wątku: każde poprawne `show` wywołuje `on_show`.
    /// Wątek żyje do końca procesu (blokada jest przenoszona do wątku).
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
