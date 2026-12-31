//! A clock injected into prewarm — throttling tests are deterministic and instant.
//!
//! Deliberately NOT `tokio::time::pause` (the `test-util` feature): with time paused
//! tokio auto-advances the clock when the runtime waits on I/O, so the reqwest timeouts and the
//! drain timer would fire "by themselves" during a conversation with the HTTP mock over TCP — the order
//! of events would stop being deterministic. [`ManualClock`] advances only explicitly.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::watch;

pub type SleepFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Time source: `now()` for throttling and `sleep()` for the delayed drain.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Instant;
    fn sleep(&self, d: Duration) -> SleepFuture;
}

/// Production clock: `Instant::now()` + `tokio::time::sleep`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&self, d: Duration) -> SleepFuture {
        Box::pin(tokio::time::sleep(d))
    }
}

/// A manual clock for tests: time stands still until you call [`ManualClock::advance`];
/// `sleep()` ends exactly when the advance reaches the target.
#[derive(Debug, Clone)]
pub struct ManualClock {
    base: Instant,
    offset: Arc<watch::Sender<Duration>>,
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl ManualClock {
    pub fn new() -> Self {
        Self {
            base: Instant::now(),
            offset: Arc::new(watch::channel(Duration::ZERO).0),
        }
    }

        /// Advances time and wakes pending `sleep()`s.
    pub fn advance(&self, d: Duration) {
        self.offset.send_modify(|o| *o += d);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.base + *self.offset.borrow()
    }

    fn sleep(&self, d: Duration) -> SleepFuture {
        let target = *self.offset.borrow() + d;
        let mut rx = self.offset.subscribe();
        Box::pin(async move {
            while *rx.borrow_and_update() < target {
                if rx.changed().await.is_err() {
                    return;
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn manual_sleep_wakes_only_after_advance() {
        let clock = ManualClock::new();
        let t0 = clock.now();
        let mut sleep = tokio::spawn(clock.sleep(Duration::from_secs(2)));
        clock.advance(Duration::from_secs(1));
        tokio::task::yield_now().await;
        assert!(tokio::time::timeout(Duration::from_millis(20), &mut sleep)
            .await
            .is_err());
        clock.advance(Duration::from_secs(1));
        sleep.await.unwrap();
        assert_eq!(clock.now() - t0, Duration::from_secs(2));
    }
}
