//! Wspólne ponawianie `spawn` przy ETXTBSY (`Text file busy`).
//!
//! Równoległy fork w innym wątku może chwilowo odziedziczyć deskryptor zapisu świeżo
//! zapisanego skryptu narzędzia; okno trwa do `exec` dziecka. Pod dużym obciążeniu bywa
//! długie (setki ms), więc budżet to ok. 1 s; w normalnej pracy ETXTBSY nie występuje.

use std::io;
use std::process::{Child, Command};
use std::time::Duration;

/// Maksymalna liczba ponowień przy ETXTBSY.
pub const ETXTBSY_RETRIES: u32 = 50;
/// Przerwa między ponowieniami.
pub const ETXTBSY_RETRY_DELAY: Duration = Duration::from_millis(20);

/// Wywołuje `spawn`, ponawiając (do `max` razy, co `delay`) tylko przy ETXTBSY.
pub fn retry_on_etxtbsy<T>(
    max: u32,
    delay: Duration,
    mut spawn: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut tries = 0;
    loop {
        match spawn() {
            Err(e) if e.raw_os_error() == Some(26) && tries < max => {
                tries += 1;
                std::thread::sleep(delay);
            }
            r => return r,
        }
    }
}

/// `Command::spawn` z ponawianiem przy ETXTBSY (domyślny budżet ok. 1 s).
pub fn spawn_retry(cmd: &mut Command) -> io::Result<Child> {
    retry_on_etxtbsy(ETXTBSY_RETRIES, ETXTBSY_RETRY_DELAY, || cmd.spawn())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_etxtbsy_then_succeeds() {
        let mut n = 0;
        let r = retry_on_etxtbsy(5, Duration::ZERO, || {
            n += 1;
            if n < 3 {
                Err(io::Error::from_raw_os_error(26))
            } else {
                Ok(n)
            }
        });
        assert_eq!(r.unwrap(), 3);
    }

    #[test]
    fn gives_up_after_max_and_ignores_other_errors() {
        let mut n = 0;
        let r: io::Result<()> = retry_on_etxtbsy(2, Duration::ZERO, || {
            n += 1;
            Err(io::Error::from_raw_os_error(26))
        });
        assert_eq!(r.unwrap_err().raw_os_error(), Some(26));
        assert_eq!(n, 3);
        let mut m = 0;
        let r: io::Result<()> = retry_on_etxtbsy(5, Duration::ZERO, || {
            m += 1;
            Err(io::Error::from_raw_os_error(2))
        });
        assert!(r.is_err());
        assert_eq!(m, 1);
    }
}
