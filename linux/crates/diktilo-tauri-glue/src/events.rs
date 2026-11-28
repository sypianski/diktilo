//! Zdarzenia rdzenia → zdarzenia okna.
//!
//! Rdzeń wysyła `Event` z tagiem `type` (`{"type":"result","raw_text":…}`), a `bridge.js`
//! słucha nazw `state`/`live_text`/`level`/`result`/`error` i dostaje SAM payload. Mapowanie
//! jest tutaj (jedno miejsce; `bridge.js`, `mock.js` i ekrany zostają bez zmian):
//!
//! | `Event` | nazwa | payload |
//! |---|---|---|
//! | `State { state }` | `state` | `{state}` |
//! | `LiveText { text }` | `live_text` | `{text}` |
//! | `Level { rms }` | `level` | `{rms}` |
//! | `Result { job, raw_text, text, source, duration_secs, language, time }` | `result` | `{raw, final, source, duration_s, mode, language, job, time}` |
//! | `Error { message }` | `error` | `{message}` |
//!
//! Demon nie wraca sam do `idle` po `done`/`error` (tylko po anulowaniu), a panel nagrywania
//! chowa się dopiero na `idle` — [`pump`] dosyła syntetyczne `idle` po [`DONE_HOLD`] /
//! [`ERROR_HOLD`] (jak MOCK: 2,8 s i 4,5 s), chyba że wcześniej przyjdzie inny stan.

use std::sync::Arc;
use std::time::Duration;

use diktilo_core::api::{Event, RecordingState};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio::time::Instant;

use crate::GuiCore;

/// Nazwy zdarzeń okna (`Bridge.on(nazwa, …)` w `ui/js/*.js`).
/// `service` = stan usługi w trybie interfejsu (TASK-65.1, [`crate::service::ServiceStatus`]).
pub const EVENT_NAMES: &[&str] = &["state", "live_text", "level", "result", "error", "service"];

/// Jak długo panel pokazuje wynik przed `idle`.
pub const DONE_HOLD: Duration = Duration::from_millis(2_800);
/// Jak długo panel pokazuje błąd przed `idle`.
pub const ERROR_HOLD: Duration = Duration::from_millis(4_500);

/// Zdarzenie dla okna: nazwa + payload JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct GuiEvent {
    pub name: &'static str,
    pub payload: Value,
}

impl GuiEvent {
    /// Stan nagrywania, jeśli to zdarzenie `state`.
    pub fn state(&self) -> Option<RecordingState> {
        if self.name == "state" {
            serde_json::from_value(self.payload.get("state")?.clone()).ok()
        } else {
            None
        }
    }
}

/// `Event` rdzenia → zdarzenie okna. `mode` = id trybu (rdzeń nie niesie go w `Result`).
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

/// Ile trzymać stan przed syntetycznym `idle` (`None` = nie wracać samemu).
pub fn hold_for(s: RecordingState) -> Option<Duration> {
    match s {
        RecordingState::Done => Some(DONE_HOLD),
        RecordingState::Error => Some(ERROR_HOLD),
        _ => None,
    }
}

/// Czy panel nagrywania ma być widoczny w danym stanie.
pub fn recorder_visible(s: RecordingState) -> bool {
    s != RecordingState::Idle
}

/// Pętla zdarzeń: odbiera `Event` z rdzenia, aktualizuje stan w [`GuiCore`], mapuje i podaje
/// do `sink` (w powłoce: `emit` do okien + pokaż/schowaj panel). Kończy się, gdy kanał zostanie
/// zamknięty (w praktyce `Core` trzyma nadajnik — powłoka przerywa zadanie przy wyjściu). Po
/// `Lagged` (zgubione najstarsze zdarzenia) pompa emituje bieżący stan z
/// [`diktilo_core::api::Core::current_state`] — panel i `get_state` nie zostają nieaktualne.
/// `mode` w `result` = [`GuiCore::default_mode`] (pamięć, odświeżana komendami trybów).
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
                // Zgubione zdarzenia mogły zawierać zmianę stanu — synchronizacja z
                // autorytatywnym stanem rdzenia (F4, TASK-57), emitowanym jak zwykły `state`.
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
        // tryb domyślny z pamięci `GuiCore` (F7) — bez odczytu `tryby.toml` przy każdym wyniku
        let mode = match &ev {
            Event::Result { .. } => gui.default_mode(),
            _ => None,
        };
        sink(map_event(&ev, mode.as_deref()));
    }
}
