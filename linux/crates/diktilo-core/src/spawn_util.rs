//! Shared retrying of `spawn` on ETXTBSY (`Text file busy`).
//!
//! A parallel fork in another thread may briefly inherit the write descriptor of a freshly
//! written tool script; the window lasts until the child's `exec`. Under heavy load it can be
//! long (hundreds of ms), so the budget is about 1 s; in normal operation ETXTBSY does not occur.

use std::io;
use std::process::{Child, Command};
use std::time::Duration;

/// Maximum number of retries on ETXTBSY.
pub const ETXTBSY_RETRIES: u32 = 50;
/// Pause between retries.
pub const ETXTBSY_RETRY_DELAY: Duration = Duration::from_millis(20);

/// Calls `spawn`, retrying (up to `max` times, every `delay`) only on ETXTBSY.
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

/// `Command::spawn` with retries on ETXTBSY (default budget about 1 s).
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
