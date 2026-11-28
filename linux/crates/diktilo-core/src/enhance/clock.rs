//! Zegar wstrzykiwany do prewarmu — testy throttlingu są deterministyczne i natychmiastowe.
//!
//! Świadomie NIE `tokio::time::pause` (feature `test-util`): przy zatrzymanym czasie
//! tokio auto-przesuwa zegar, gdy runtime czeka na I/O, więc timeouty reqwest i timer
//! drenażu odpalałyby się „same” w trakcie rozmowy z mockiem HTTP po TCP — kolejność
//! zdarzeń przestałaby być deterministyczna. [`ManualClock`] przesuwa się tylko jawnie.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::watch;

pub type SleepFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Źródło czasu: `now()` do throttlingu i `sleep()` do opóźnionego drenażu.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Instant;
    fn sleep(&self, d: Duration) -> SleepFuture;
}

/// Zegar produkcyjny: `Instant::now()` + `tokio::time::sleep`.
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

/// Zegar ręczny do testów: czas stoi, dopóki nie wywołasz [`ManualClock::advance`];
/// `sleep()` kończy się dokładnie wtedy, gdy przesunięcie osiągnie cel.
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

    /// Przesuwa czas i budzi oczekujące `sleep()`.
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
