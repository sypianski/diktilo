//! Core events → window events.
//!
//! The core sends `Event` with a `type` tag (`{"type":"result","raw_text":…}`), and `bridge.js`
//! listens for the names `state`/`live_text`/`level`/`result`/`error` and gets ONLY the payload. The mapping
//! is here (one place; `bridge.js`, `mock.js` and the screens stay unchanged):
//!
//! | `Event` | name | payload |
//! |---|---|---|
//! | `State { state }` | `state` | `{state}` |
//! | `LiveText { text }` | `live_text` | `{text}` |
//! | `Level { rms }` | `level` | `{rms}` |
//! | `Result { job, raw_text, text, source, duration_secs, language, time }` | `result` | `{raw, final, source, duration_s, mode, language, job, time}` |
//! | `Error { message }` | `error` | `{message}` |
//!
//! The daemon does not return to `idle` on its own after `done`/`error` (only after cancelling), and the recording panel
//! hides only on `idle` — [`pump`] sends a synthetic `idle` after [`DONE_HOLD`] /
//! [`ERROR_HOLD`] (like MOCK: 2.8 s and 4.5 s), unless another state arrives earlier.

use std::sync::Arc;
use std::time::Duration;

use diktilo_core::api::{Event, RecordingState};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::time::Instant;

use crate::GuiCore;

/// Window event names (`Bridge.on(name, …)` in `ui/js/*.js`).
/// `service` = the service state in interface mode (TASK-65.1, [`crate::service::ServiceStatus`]).
pub const EVENT_NAMES: &[&str] = &["state", "live_text", "level", "result", "error", "service"];

/// How long the panel shows the result before `idle`.
pub const DONE_HOLD: Duration = Duration::from_millis(2_800);
/// How long the panel shows the error before `idle`.
pub const ERROR_HOLD: Duration = Duration::from_millis(4_500);

/// Window event: name + JSON payload.
#[derive(Debug, Clone, PartialEq)]
pub struct GuiEvent {
    pub name: &'static str,
    pub payload: Value,
}

impl GuiEvent {
    /// Recording state, if this is a `state` event.
    pub fn state(&self) -> Option<RecordingState> {
        if self.name == "state" {
            serde_json::from_value(self.payload.get("state")?.clone()).ok()
        } else {
            None
        }
    }
}

/// Core `Event` → window event. `mode` = the mode id (the core does not carry it in `Result`).
pub fn map_event(e: &Event, mode: Option<&str>) -> GuiEvent {
    let (name, payload) = match e {
        Event::State { state } => ("state", json!({ "state": state })),
        Event::LiveText { text } => ("live_text", json!({ "text": text })),
        Event::Level { rms } => ("level", json!({ "rms": rms })),
        Event::Result {
            job,
            raw_text,
            text,
            source,
            duration_secs,
            language,
            time,
        } => (
            "result",
            json!({
                "raw": raw_text,
                "final": text,
                "source": source,
                "duration_s": duration_secs,
                "mode": mode,
                "language": language,
                "job": job,
                "time": time,
            }),
        ),
        Event::Error { message } => ("error", json!({ "message": message })),
    };
    GuiEvent { name, payload }
}

/// How long to hold the state before a synthetic `idle` (`None` = do not return on its own).
pub fn hold_for(s: RecordingState) -> Option<Duration> {
    match s {
        RecordingState::Done => Some(DONE_HOLD),
        RecordingState::Error => Some(ERROR_HOLD),
        _ => None,
    }
}

/// Whether the recording panel should be visible in a given state.
pub fn recorder_visible(s: RecordingState) -> bool {
    s != RecordingState::Idle
}

/// Event loop: receives `Event` from the core, updates the state in [`GuiCore`], maps and passes
/// to `sink` (in the shell: `emit` to the windows + show/hide the panel). Ends when the channel is
/// closed (in practice `Core` holds the sender — the shell aborts the task on exit). After
/// `Lagged` (the oldest events lost) the pump emits the current state from
/// [`diktilo_core::api::Core::current_state`] — the panel and `get_state` do not go stale.
/// `mode` in `result` = [`GuiCore::default_mode`] (memory, refreshed by mode commands).
pub async fn pump<F>(gui: Arc<GuiCore>, mut rx: broadcast::Receiver<Event>, mut sink: F)
where
    F: FnMut(GuiEvent) + Send,
{
    let mut idle_at: Option<Instant> = None;
    loop {
        let ev = match idle_at {
            Some(t) => tokio::select! {
                ev = rx.recv() => ev,
                _ = tokio::time::sleep_until(t) => {
                    idle_at = None;
                    Ok(Event::State { state: RecordingState::Idle })
                }
            },
            None => rx.recv().await,
        };
        let ev = match ev {
            Ok(ev) => ev,
            Err(broadcast::error::RecvError::Lagged(n)) => {
                // Lost events may have contained a state change — synchronization with
                // the core's authoritative state (F4, TASK-57), emitted like a regular `state`.
                let state = gui.core().current_state();
                tracing::warn!(
                    skipped = n,
                    ?state,
                    "okno: pominięto zdarzenia rdzenia — stan zsynchronizowany"
                );
                Event::State { state }
            }
            Err(broadcast::error::RecvError::Closed) => return,
        };
        if let Event::State { state } = &ev {
            gui.set_state(*state);
            idle_at = hold_for(*state).map(|d| Instant::now() + d);
        }
        // default mode from `GuiCore` memory (F7) — without reading `tryby.toml` on every result
        let mode = match &ev {
            Event::Result { .. } => gui.default_mode(),
            _ => None,
        };
        sink(map_event(&ev, mode.as_deref()));
    }
}
