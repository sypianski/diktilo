//! Push-to-talk state machine (TASK-41 AC1): pure tests on explicit `Instant`s
//! and the async loop `machine::run` with `MockHotkey` + `ManualClock`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use diktilo_core::enhance::ManualClock;
use diktilo_core::hotkey::{
    machine, HotkeyBackend, HotkeyEvent::*, HotkeyMode, HotkeySpec, MockHotkey, PttAction,
    PttConfig, PttMachine, Segments, StopReason,
};
use tokio::sync::mpsc;

const MS: Duration = Duration::from_millis(1);

fn cfg(mode: HotkeyMode) -> PttConfig {
    PttConfig {
        mode,
        debounce: 30 * MS,
        max_recording: Duration::from_secs(120),
        stale_after: Duration::from_secs(1),
    }
}

/// Helper: a machine + relative time in ms.
struct H {
    m: PttMachine,
    t0: Instant,
}

impl H {
    fn new(c: PttConfig) -> Self {
        Self {
            m: PttMachine::new(c),
            t0: Instant::now(),
        }
    }
    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }
    fn ev(&mut self, ms: u64, e: diktilo_core::hotkey::HotkeyEvent) -> Vec<PttAction> {
        self.m.on_event(e, self.at(ms))
    }
    fn tick(&mut self, ms: u64) -> Option<PttAction> {
        self.m.tick(self.at(ms))
    }
}

#[test]
fn ptt_press_starts_release_stops_after_debounce() {
    let mut h = H::new(cfg(HotkeyMode::PushToTalk));
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    assert!(h.m.is_recording());
    assert_eq!(h.ev(500, Released), []);
    assert_eq!(h.m.deadline(), Some(h.at(530)));
    assert_eq!(h.tick(529), None);
    assert_eq!(h.tick(530), Some(PttAction::Stop(StopReason::User)));
    assert!(!h.m.is_recording() && h.m.deadline().is_none());
}

#[test]
fn ptt_zero_debounce_stops_immediately() {
    let mut h = H::new(PttConfig {
        debounce: Duration::ZERO,
        ..cfg(HotkeyMode::PushToTalk)
    });
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    assert_eq!(h.ev(10, Released), [PttAction::Stop(StopReason::User)]);
}

#[test]
fn ptt_ignores_autorepeat_and_duplicate_press() {
    let mut h = H::new(cfg(HotkeyMode::PushToTalk));
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    // evdev auto-repeat (value=2 → Pressed) every ~33 ms for 2 s
    for t in (250..2000).step_by(33) {
        assert_eq!(h.ev(t, Pressed), [], "repeat w {t} ms");
    }
    assert_eq!(h.ev(2010, Released), []);
    assert_eq!(h.tick(2040), Some(PttAction::Stop(StopReason::User)));
}

#[test]
fn ptt_spurious_release_is_ignored() {
    let mut h = H::new(cfg(HotkeyMode::PushToTalk));
    assert_eq!(h.ev(0, Released), []);
    assert!(!h.m.is_recording());
}

#[test]
fn ptt_bounce_within_debounce_keeps_recording() {
    let mut h = H::new(cfg(HotkeyMode::PushToTalk));
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    assert_eq!(h.ev(400, Released), []);
    assert_eq!(h.ev(410, Pressed), []); // contact bounce
    assert!(h.m.is_recording());
    assert_eq!(h.tick(1000), None);
    assert_eq!(h.ev(1500, Released), []);
    assert_eq!(h.tick(1530), Some(PttAction::Stop(StopReason::User)));
}

#[test]
fn ptt_press_after_debounce_window_is_new_recording() {
    let mut h = H::new(cfg(HotkeyMode::PushToTalk));
    h.ev(0, Pressed);
    h.ev(400, Released);
    // the loop was late with tick — on_event settles the overdue stop before the new start
    assert_eq!(
        h.ev(500, Pressed),
        [PttAction::Stop(StopReason::User), PttAction::Start]
    );
}

#[test]
fn ptt_timeout_when_release_lost_then_latched_until_release() {
    let mut h = H::new(PttConfig {
        max_recording: Duration::from_secs(5),
        ..cfg(HotkeyMode::PushToTalk)
    });
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    assert_eq!(h.m.deadline(), Some(h.at(5000)));
    // holding on evdev = continuous auto-repeat (the portal does not repeat at all)
    for t in (250..5000).step_by(33) {
        assert_eq!(h.ev(t, Pressed), []);
    }
    assert_eq!(h.tick(5000), Some(PttAction::Stop(StopReason::Timeout)));
    // the key is still held: further repeats do not start a recording
    assert_eq!(h.ev(5020, Pressed), []);
    assert_eq!(h.ev(5100, Released), []);
    assert_eq!(h.ev(6000, Pressed), [PttAction::Start]);
}

#[test]
fn ptt_stale_press_without_release_stops_recording() {
    let mut h = H::new(cfg(HotkeyMode::PushToTalk));
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    // the portal lost Deactivated; after 3 s of silence a new Activated
    assert_eq!(
        h.ev(3000, Pressed),
        [PttAction::Stop(StopReason::ReleaseLost)]
    );
    assert_eq!(h.ev(4000, Released), []);
    assert_eq!(h.ev(5000, Pressed), [PttAction::Start]);
}

#[test]
fn toggle_each_press_toggles_and_release_is_ignored() {
    let mut h = H::new(cfg(HotkeyMode::Toggle));
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    assert_eq!(h.ev(100, Released), []);
    assert!(h.m.is_recording());
    assert_eq!(h.ev(2000, Pressed), [PttAction::Stop(StopReason::User)]);
    assert_eq!(h.ev(2100, Released), []);
    assert_eq!(h.ev(3000, Pressed), [PttAction::Start]);
}

#[test]
fn toggle_ignores_autorepeat() {
    let mut h = H::new(cfg(HotkeyMode::Toggle));
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    for t in (250..900).step_by(33) {
        assert_eq!(h.ev(t, Pressed), [], "repeat w {t} ms");
    }
    assert_eq!(h.ev(910, Released), []);
    assert!(h.m.is_recording());
    assert_eq!(h.ev(1500, Pressed), [PttAction::Stop(StopReason::User)]);
}

#[test]
fn toggle_bounce_within_debounce_after_toggle_ignored() {
    let mut h = H::new(cfg(HotkeyMode::Toggle));
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    assert_eq!(h.ev(5, Released), []);
    assert_eq!(h.ev(10, Pressed), []); // 10 ms since the toggle < 30 ms
    assert!(h.m.is_recording());
}

#[test]
fn toggle_timeout_and_stale_press() {
    let mut h = H::new(PttConfig {
        max_recording: Duration::from_secs(10),
        ..cfg(HotkeyMode::Toggle)
    });
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    // Released lost; timeout 10 s later
    assert_eq!(h.tick(10_000), Some(PttAction::Stop(StopReason::Timeout)));
    // another press despite the "pressed" key (gap > stale_after) → start
    assert_eq!(h.ev(12_000, Pressed), [PttAction::Start]);
}

// ---------------------------------------------------------------- TASK-88 Tap (gamepad toggle)

/// `Tap` toggles in the PTT machine (Deck: View + ≡), and Pressed/Released still work as a
/// hold (`trzymaj` (hold) from `przyciski.json`) — both in one machine.
#[test]
fn tap_toggles_in_ptt_machine_and_hold_still_works() {
    let mut h = H::new(cfg(HotkeyMode::PushToTalk));
    assert_eq!(h.ev(0, Tap), [PttAction::Start]);
    assert!(h.m.is_recording());
    assert_eq!(h.m.deadline(), Some(h.at(120_000)), "bez puszczenia — tylko bezpiecznik");
    assert_eq!(h.ev(10, Tap), [], "drganie < debounce ignorowane");
    assert_eq!(h.ev(3000, Tap), [PttAction::Stop(StopReason::User)]);
    assert!(!h.m.is_recording());
    // hold after a toggle
    assert_eq!(h.ev(5000, Pressed), [PttAction::Start]);
    assert_eq!(h.ev(6000, Released), []);
    assert_eq!(h.tick(6030), Some(PttAction::Stop(StopReason::User)));
    assert_eq!(h.ev(8000, Tap), [PttAction::Start]);
}

/// After a timeout or a stop from outside (window, `ctl stop` → `start_rejected`) the next `Tap`
/// starts right away — without a "lost" press that a virtually held key would have had.
#[test]
fn tap_after_timeout_or_external_stop_starts_right_away() {
    let mut h = H::new(PttConfig {
        max_recording: Duration::from_secs(10),
        ..cfg(HotkeyMode::PushToTalk)
    });
    assert_eq!(h.ev(0, Tap), [PttAction::Start]);
    assert_eq!(h.tick(10_000), Some(PttAction::Stop(StopReason::Timeout)));
    assert!(!h.m.is_recording());
    assert_eq!(h.ev(11_000, Tap), [PttAction::Start]);
    h.m.start_rejected(); // e.g. stopped from the window
    assert!(!h.m.is_recording());
    assert_eq!(h.ev(12_000, Tap), [PttAction::Start]);
}

/// In the Toggle machine `Tap` works like a press, it does not touch the key state.
#[test]
fn tap_in_toggle_machine() {
    let mut h = H::new(cfg(HotkeyMode::Toggle));
    assert_eq!(h.ev(0, Tap), [PttAction::Start]);
    assert_eq!(h.ev(1000, Pressed), [PttAction::Stop(StopReason::User)]);
    assert_eq!(h.ev(1100, Released), []);
    assert_eq!(h.ev(2000, Tap), [PttAction::Start]);
}

/// Continuous buffer (TASK-70) with a toggle: segments keep being cut, the end only with the second `Tap`.
#[test]
fn tap_with_segments_splits_and_second_tap_stops() {
    let mut h = H::new(cfg(HotkeyMode::PushToTalk));
    h.m = PttMachine::new(cfg(HotkeyMode::PushToTalk)).with_segments(Segments::new(Duration::from_secs(1800)));
    assert_eq!(h.ev(0, Tap), [PttAction::Start]);
    assert_eq!(h.tick(120_000), Some(PttAction::Split));
    assert!(h.m.is_recording());
    assert_eq!(h.ev(130_000, Tap), [PttAction::Stop(StopReason::User)]);
}

// ---------------------------------------------------------------- TASK-70 continuous buffer

/// A machine with 120 s segments and a whole-utterance limit `total_s`.
fn seg(mode: HotkeyMode, total_s: u64) -> H {
    let mut h = H::new(cfg(mode));
    h.m = PttMachine::new(cfg(mode)).with_segments(Segments::new(Duration::from_secs(total_s)));
    h
}

/// AC1/AC6: a recording longer than the segment limit (300 s ≫ 120 s, like 2026-11-10) does not end with
/// `Stop(Timeout)` — the machine sends `Split` every 120 s and keeps recording, and only the release
/// ends the whole utterance.
#[test]
fn ptt_long_utterance_splits_every_segment_without_stopping() {
    let mut h = seg(HotkeyMode::PushToTalk, 1800);
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    assert_eq!(h.m.deadline(), Some(h.at(120_000)));
    assert_eq!(h.tick(119_999), None);
    assert_eq!(h.tick(120_000), Some(PttAction::Split));
    assert!(h.m.is_recording());
    // the next segment counts from the cut
    assert_eq!(h.m.deadline(), Some(h.at(240_000)));
    assert_eq!(h.tick(240_000), Some(PttAction::Split));
    assert_eq!(h.ev(300_000, Released), []);
    assert_eq!(h.tick(300_030), Some(PttAction::Stop(StopReason::User)));
    assert!(!h.m.is_recording());
}

/// AC2: before the whole-utterance limit a one-time `Warn`, then a stop with reason `Timeout` (a different signal).
#[test]
fn ptt_total_limit_warns_then_stops_with_timeout() {
    // 300 s limit → warning 15 s earlier
    let mut h = seg(HotkeyMode::PushToTalk, 300);
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    assert_eq!(h.tick(120_000), Some(PttAction::Split));
    assert_eq!(h.tick(240_000), Some(PttAction::Split));
    assert_eq!(h.m.deadline(), Some(h.at(285_000)));
    assert_eq!(h.tick(285_000), Some(PttAction::Warn));
    assert_eq!(h.tick(290_000), None, "ostrzeżenie tylko raz");
    assert_eq!(h.m.deadline(), Some(h.at(300_000)));
    assert_eq!(h.tick(300_000), Some(PttAction::Stop(StopReason::Timeout)));
    // key still pressed → latch until release, no new start
    assert_eq!(h.ev(300_500, Released), []);
    assert_eq!(h.ev(301_000, Pressed), [PttAction::Start]);
    // a new utterance has its own limit and warning
    assert_eq!(h.tick(421_000), Some(PttAction::Split));
}

/// Toggle also cuts into segments; a short whole-utterance limit warns in the last quarter.
#[test]
fn toggle_splits_and_short_total_warns_early() {
    let mut h = seg(HotkeyMode::Toggle, 40);
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    assert_eq!(h.ev(50, Released), []);
    // 40 s / 4 = 10 s before the end
    assert_eq!(h.tick(30_000), Some(PttAction::Warn));
    assert_eq!(h.tick(40_000), Some(PttAction::Stop(StopReason::Timeout)));
    // whole-utterance limit equal to the segment = the old behaviour: stop without a cut
    let mut h = seg(HotkeyMode::Toggle, 120);
    assert_eq!(h.ev(0, Pressed), [PttAction::Start]);
    assert_eq!(h.tick(105_000), Some(PttAction::Warn));
    assert_eq!(h.tick(120_000), Some(PttAction::Stop(StopReason::Timeout)));
    // an ordinary toggle during a segment
    assert_eq!(h.ev(130_000, Pressed), [PttAction::Start]);
    assert_eq!(h.ev(131_000, Released), []);
    assert_eq!(h.ev(140_000, Pressed), [PttAction::Stop(StopReason::User)]);
}

/// Lets the tasks (mock → loop) process events before the clock is advanced.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn run_loop_with_mock_backend_and_manual_clock() {
    let clock = ManualClock::new();
    let (mock, inj) = MockHotkey::new();
    let spec = HotkeySpec::parse("Ctrl+Alt+Space").unwrap();
    let stream = Box::new(mock).start(spec.clone()).await.unwrap();
    assert_eq!(inj.registered(), Some(spec));
    let (rx, _guard) = stream.into_parts();
    let (atx, mut arx) = mpsc::channel(16);
    let c = PttConfig {
        max_recording: Duration::from_secs(5),
        ..cfg(HotkeyMode::PushToTalk)
    };
    let task = tokio::spawn(machine::run(
        rx,
        PttMachine::new(c),
        Arc::new(clock.clone()),
        atx,
    ));

    inj.press().await;
    assert_eq!(arx.recv().await, Some(PttAction::Start));
    inj.press().await; // repeat
    inj.release().await;
    settle().await;
    assert!(arx.try_recv().is_err(), "stop dopiero po debounce");
    clock.advance(30 * MS);
    assert_eq!(arx.recv().await, Some(PttAction::Stop(StopReason::User)));

    // timeout with a lost Released
    inj.press().await;
    assert_eq!(arx.recv().await, Some(PttAction::Start));
    settle().await;
    clock.advance(Duration::from_secs(5));
    assert_eq!(arx.recv().await, Some(PttAction::Stop(StopReason::Timeout)));

    // closing the source during recording → Stop(ReleaseLost) and the end of the loop
    inj.release().await;
    settle().await;
    clock.advance(Duration::from_secs(2));
    inj.press().await;
    assert_eq!(arx.recv().await, Some(PttAction::Start));
    drop(inj);
    drop(_guard);
    assert_eq!(
        arx.recv().await,
        Some(PttAction::Stop(StopReason::ReleaseLost))
    );
    task.await.unwrap();
}
