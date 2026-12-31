//! Pure push-to-talk state machine: key events + time → start/stop actions.
//!
//! No I/O and no system clock: every input carries `now`, and [`PttMachine::deadline`]
//! says when to call [`PttMachine::tick`]. The async loop ([`run`]) uses an injected
//! [`Clock`], so tests with `ManualClock` are deterministic.
//!
//! Rules:
//! - **Repeats**: `Pressed` when the key is already down (evdev auto-repeat
//!   value=2, duplicated `Activated`) is ignored; so is `Released` without `Pressed`.
//! - **Debounce** (`debounce`): in `PushToTalk` a release does not end the recording right away —
//!   the stop happens only when the key stays released for `debounce`; pressing again
//!   within that window (contact bounce) continues the recording. In `Toggle` a press
//!   within `debounce` of the previous toggle is ignored.
//! - **Lost `Released`**: (a) the recording ends after `max_recording` (default 120 s,
//!   `StopReason::Timeout`); (b) `Pressed` while the key is "pressed", when at least `stale_after` has passed since the last
//!   event, is treated as a new press (auto-repeat
//!   arrives every ~30 ms, the portal does not repeat at all — such a gap means a lost
//!   release). In `PushToTalk` such a press during recording ends it
//!   (`StopReason::ReleaseLost`), in `Toggle` it acts as an ordinary toggle.
//! - **Gamepad toggle** (`HotkeyEvent::Tap`, TASK-88): in every mode it toggles recording like a
//!   press in `Toggle` (with the same debounce), without changing the key state — so a single
//!   PTT machine handles both View + ≡ (the toggle) and holding (`trzymaj` from `przyciski.json`; the built-ins have not used it since 0.2.48).
//! - **Continuous buffer** (TASK-70, [`PttMachine::with_segments`]): `max_recording` becomes
//!   the SEGMENT length — when it elapses the machine emits `PttAction::Split` (the daemon recognizes the
//!   segment and keeps recording with no gap), and the recording continues. The safeguard against a lost release
//!   is then `Segments::max_total` (the whole utterance) → `Stop(Timeout)`; `warn_before` ahead of
//!   it a one-off `PttAction::Warn` goes out. Without `with_segments` the behavior is as before.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::HotkeyEvent;
use crate::enhance::clock::Clock;

/// Shortcut operating mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyMode {
    /// Hold = record: press → start, release → stop.
    #[default]
    PushToTalk,
    /// Each press toggles recording.
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// Release (PTT) or a repeated press (Toggle).
    User,
    /// `max_recording` exceeded.
    Timeout,
    /// A lost `Released` was detected (PTT).
    ReleaseLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttAction {
    Start,
    Stop(StopReason),
    /// Continuous buffer (TASK-70): end of segment — recognize it, keep recording without a break.
    Split,
    /// `Segments::max_total` is approaching (TASK-70 AC2) — a signal for the user.
    Warn,
}

/// Feedback from the action consumer to the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttFeedback {
    /// `PttAction::Start` did not start a recording (full queue, audio error) — see
    /// [`PttMachine::start_rejected`].
    StartRejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PttConfig {
    pub mode: HotkeyMode,
    pub debounce: Duration,
    pub max_recording: Duration,
    pub stale_after: Duration,
}

pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(30);
pub const DEFAULT_MAX_RECORDING: Duration = Duration::from_secs(120);
pub const DEFAULT_STALE_AFTER: Duration = Duration::from_secs(1);
/// Default limit of the whole utterance with the continuous buffer (`hotkey_max_total_secs`).
pub const DEFAULT_MAX_TOTAL: Duration = Duration::from_secs(1800);
/// How long before `max_total` to warn (at most a quarter of the limit — earlier with a short limit).
pub const DEFAULT_WARN_BEFORE: Duration = Duration::from_secs(15);

/// Continuous buffer (TASK-70 AC1): `Split` after every `max_recording`, the end only after
/// `max_total` of the whole utterance (or a release).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segments {
    pub max_total: Duration,
    pub warn_before: Duration,
}

impl Segments {
    /// `max_total` from `hotkey_max_total_secs`; the warning [`DEFAULT_WARN_BEFORE`] before the end,
    /// but not earlier than in the last quarter of the limit.
    pub fn new(max_total: Duration) -> Self {
        Self {
            max_total,
            warn_before: DEFAULT_WARN_BEFORE.min(max_total / 4),
        }
    }

    pub fn from_config(cfg: &crate::config::Config) -> Self {
        Self::new(Duration::from_secs(cfg.hotkey_max_total_secs))
    }
}

impl Default for PttConfig {
    fn default() -> Self {
        Self {
            mode: HotkeyMode::PushToTalk,
            debounce: DEFAULT_DEBOUNCE,
            max_recording: DEFAULT_MAX_RECORDING,
            stale_after: DEFAULT_STALE_AFTER,
        }
    }
}

impl PttConfig {
    pub fn from_config(cfg: &crate::config::Config) -> Self {
        Self {
            mode: cfg.hotkey_mode,
            debounce: Duration::from_millis(cfg.hotkey_debounce_ms),
            max_recording: Duration::from_secs(cfg.hotkey_max_recording_secs),
            stale_after: DEFAULT_STALE_AFTER,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Recording {
        started: Instant,
        /// PTT: the key was released; the stop takes effect at this moment unless a press comes back.
        stop_at: Option<Instant>,
    },
    /// PTT: recording ended by timeout/lost release, and the key is still
    /// (formally) pressed — we wait for `Released`, we do not start again.
    Latched,
}

#[derive(Debug, Clone)]
pub struct PttMachine {
    cfg: PttConfig,
    state: State,
    key_down: bool,
    last_event: Option<Instant>,
    last_toggle: Option<Instant>,
    /// Continuous buffer (TASK-70); `None` = `max_recording` ends the recording as before.
    segments: Option<Segments>,
    /// Start of the whole utterance (the first segment) — for `Segments::max_total`.
    utterance_started: Option<Instant>,
    /// `Warn` already sent for this utterance.
    warned: bool,
}

impl PttMachine {
    pub fn new(cfg: PttConfig) -> Self {
        Self {
            cfg,
            state: State::Idle,
            key_down: false,
            last_event: None,
            last_toggle: None,
            segments: None,
            utterance_started: None,
            warned: false,
        }
    }

    /// Enables the continuous buffer (TASK-70 AC1): `max_recording` = segment length.
    pub fn with_segments(mut self, segments: Segments) -> Self {
        self.segments = Some(segments);
        self
    }

    /// New recording (the first segment of an utterance).
    fn begin(&mut self, now: Instant) -> Option<PttAction> {
        self.state = State::Recording {
            started: now,
            stop_at: None,
        };
        self.utterance_started = Some(now);
        self.warned = false;
        Some(PttAction::Start)
    }

    /// End of the whole utterance and the warning moment (with the continuous buffer).
    fn total_deadlines(&self, started: Instant) -> Option<(Instant, Option<Instant>)> {
        let seg = self.segments?;
        let ut = self.utterance_started.unwrap_or(started);
        let end = ut + seg.max_total;
        let warn = (!self.warned && !seg.warn_before.is_zero())
            .then(|| end.checked_sub(seg.warn_before).unwrap_or(ut).max(ut));
        Some((end, warn))
    }

    pub fn config(&self) -> &PttConfig {
        &self.cfg
    }

    /// Whether a recording is in progress (from the action consumer's point of view).
    pub fn is_recording(&self) -> bool {
        matches!(self.state, State::Recording { .. })
    }

    /// The consumer rejected the last `Start` (nothing is recording). Without this the machine would stay
    /// in `Recording` and in `Toggle` the next press would give `Stop` (a no-op), and only the
    /// third — a start (TASK-45/A12). In PTT with the key held → `Latched` (the release
    /// no longer sends `Stop`), otherwise → `Idle`.
    pub fn start_rejected(&mut self) {
        if let State::Recording { .. } = self.state {
            self.state = if self.cfg.mode == HotkeyMode::PushToTalk && self.key_down {
                State::Latched
            } else {
                State::Idle
            };
        }
    }

    /// The nearest moment at which [`Self::tick`] must be called (stop after debounce or timeout).
    pub fn deadline(&self) -> Option<Instant> {
        match self.state {
            State::Recording { started, stop_at } => {
                let mut timeout = started + self.cfg.max_recording;
                if let Some((end, warn)) = self.total_deadlines(started) {
                    timeout = timeout.min(end);
                    if let Some(w) = warn {
                        timeout = timeout.min(w);
                    }
                }
                Some(stop_at.map_or(timeout, |s| s.min(timeout)))
            }
            _ => None,
        }
    }

    /// Passage of time: fires the deferred stop or the timeout.
    pub fn tick(&mut self, now: Instant) -> Option<PttAction> {
        let State::Recording { started, stop_at } = self.state else {
            return None;
        };
        if let Some((end, warn)) = self.total_deadlines(started) {
            // continuous buffer: whole-utterance limit > release > warning > end of segment
            if now >= end {
                self.state = if self.key_down {
                    State::Latched
                } else {
                    State::Idle
                };
                return Some(PttAction::Stop(StopReason::Timeout));
            }
            if stop_at.is_some_and(|s| now >= s) {
                self.state = State::Idle;
                return Some(PttAction::Stop(StopReason::User));
            }
            if warn.is_some_and(|w| now >= w) {
                self.warned = true;
                return Some(PttAction::Warn);
            }
            if now >= started + self.cfg.max_recording {
                self.state = State::Recording {
                    started: now,
                    stop_at,
                };
                return Some(PttAction::Split);
            }
            return None;
        }
        if now >= started + self.cfg.max_recording {
            self.state = if self.key_down {
                State::Latched
            } else {
                State::Idle
            };
            return Some(PttAction::Stop(StopReason::Timeout));
        }
        if stop_at.is_some_and(|s| now >= s) {
            self.state = State::Idle;
            return Some(PttAction::Stop(StopReason::User));
        }
        None
    }

    /// Key event. First settles the overdue deadline (`tick`) — the loop may have
    /// woken up after it — so the result may have 0–2 actions (e.g. `Stop(Timeout)`, `Start`).
    pub fn on_event(&mut self, ev: HotkeyEvent, now: Instant) -> Vec<PttAction> {
        self.tick(now)
            .into_iter()
            .chain(self.handle(ev, now))
            .collect()
    }

    fn handle(&mut self, ev: HotkeyEvent, now: Instant) -> Option<PttAction> {
        if ev == HotkeyEvent::Tap {
            // gamepad toggle (TASK-88): does not touch `key_down` or `last_event`, so it does not get mixed up
            // with an ongoing hold of another shortcut; debounce as in `Toggle`
            return self.toggle_press(now);
        }
        let stale = self
            .last_event
            .is_none_or(|t| now.saturating_duration_since(t) >= self.cfg.stale_after);
        self.last_event = Some(now);
        match ev {
            HotkeyEvent::Pressed => {
                let lost_release = self.key_down && stale;
                if self.key_down && !lost_release {
                    return None; // auto-repeat / duplicated press
                }
                self.key_down = true;
                match self.cfg.mode {
                    HotkeyMode::PushToTalk => self.ptt_press(now, lost_release),
                    HotkeyMode::Toggle => self.toggle_press(now),
                }
            }
            HotkeyEvent::Released => {
                if !self.key_down {
                    return None;
                }
                self.key_down = false;
                if self.cfg.mode == HotkeyMode::Toggle {
                    return None;
                }
                match self.state {
                    State::Recording {
                        started,
                        stop_at: None,
                    } => {
                        if self.cfg.debounce.is_zero() {
                            self.state = State::Idle;
                            return Some(PttAction::Stop(StopReason::User));
                        }
                        self.state = State::Recording {
                            started,
                            stop_at: Some(now + self.cfg.debounce),
                        };
                        None
                    }
                    State::Latched => {
                        self.state = State::Idle;
                        None
                    }
                    _ => None,
                }
            }
            HotkeyEvent::Tap => None, // handled at the start of `handle`
        }
    }

    fn ptt_press(&mut self, now: Instant, lost_release: bool) -> Option<PttAction> {
        match self.state {
            State::Idle => self.begin(now),
            State::Recording {
                started,
                stop_at: Some(_),
            } => {
                // bounce: pressed again within the debounce window — we keep recording
                self.state = State::Recording {
                    started,
                    stop_at: None,
                };
                None
            }
            State::Recording { stop_at: None, .. } if lost_release => {
                self.state = State::Latched;
                Some(PttAction::Stop(StopReason::ReleaseLost))
            }
            // Latched + lost release: treat as a fresh start
            State::Latched if lost_release => self.begin(now),
            _ => None,
        }
    }

    fn toggle_press(&mut self, now: Instant) -> Option<PttAction> {
        if self
            .last_toggle
            .is_some_and(|t| now.saturating_duration_since(t) < self.cfg.debounce)
        {
            return None;
        }
        self.last_toggle = Some(now);
        match self.state {
            State::Recording { .. } => {
                self.state = State::Idle;
                Some(PttAction::Stop(StopReason::User))
            }
            _ => self.begin(now),
        }
    }
}

/// Async loop: events from the backend → machine → actions to `actions`. Ends when
/// the event source closes (a recording in progress then gets `Stop(ReleaseLost)`)
/// or the action receiver does.
pub async fn run(
    events: mpsc::Receiver<HotkeyEvent>,
    machine: PttMachine,
    clock: Arc<dyn Clock>,
    actions: mpsc::Sender<PttAction>,
) {
    run_with_feedback(events, machine, clock, actions, None).await
}

/// Like [`run`], plus a feedback channel from the action consumer ([`PttFeedback`]),
/// handled before key events.
pub async fn run_with_feedback(
    mut events: mpsc::Receiver<HotkeyEvent>,
    mut machine: PttMachine,
    clock: Arc<dyn Clock>,
    actions: mpsc::Sender<PttAction>,
    mut feedback: Option<mpsc::UnboundedReceiver<PttFeedback>>,
) {
    loop {
        let wait = machine
            .deadline()
            .map(|d| clock.sleep(d.saturating_duration_since(clock.now())));
        let action: Vec<PttAction> = tokio::select! {
            biased;
            fb = async { feedback.as_mut().expect("gałąź aktywna tylko z kanałem").recv().await },
                if feedback.is_some() =>
            {
                match fb {
                    Some(PttFeedback::StartRejected) => machine.start_rejected(),
                    None => feedback = None,
                }
                Vec::new()
            }
            ev = events.recv() => match ev {
                Some(ev) => machine.on_event(ev, clock.now()),
                None => {
                    if machine.is_recording() {
                        let _ = actions.send(PttAction::Stop(StopReason::ReleaseLost)).await;
                    }
                    return;
                }
            },
            _ = async { wait.expect("gałąź aktywna tylko z terminem").await }, if wait.is_some() => {
                machine.tick(clock.now()).into_iter().collect()
            }
        };
        for a in action {
            if actions.send(a).await.is_err() {
                return;
            }
        }
    }
}
