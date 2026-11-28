//! Czysta maszyna stanów push-to-talk: zdarzenia klawisza + czas → akcje start/stop.
//!
//! Bez I/O i bez zegara systemowego: każde wejście niesie `now`, a [`PttMachine::deadline`]
//! mówi, kiedy wywołać [`PttMachine::tick`]. Pętla async ([`run`]) używa wstrzykiwanego
//! [`Clock`], więc testy z `ManualClock` są deterministyczne.
//!
//! Reguły:
//! - **Powtórzenia**: `Pressed`, gdy klawisz już jest wciśnięty (auto-repeat evdev
//!   value=2, zdublowane `Activated`), jest ignorowane; `Released` bez `Pressed` też.
//! - **Debounce** (`debounce`): w `PushToTalk` puszczenie nie kończy nagrania od razu —
//!   stop zapada dopiero, gdy klawisz pozostanie puszczony przez `debounce`; ponowne
//!   wciśnięcie w tym oknie (drganie styku) kontynuuje nagranie. W `Toggle` wciśnięcie
//!   w ciągu `debounce` od poprzedniego przełączenia jest ignorowane.
//! - **Utrata `Released`**: (a) nagranie kończy się po `max_recording` (domyślnie 120 s,
//!   `StopReason::Timeout`); (b) `Pressed` przy „wciśniętym” klawiszu, gdy od ostatniego
//!   zdarzenia minęło ≥ `stale_after`, traktowane jest jako nowe wciśnięcie (auto-repeat
//!   przychodzi co ~30 ms, portal w ogóle nie powtarza — taka przerwa oznacza zgubione
//!   puszczenie). W `PushToTalk` takie wciśnięcie w trakcie nagrania kończy je
//!   (`StopReason::ReleaseLost`), w `Toggle` działa jak zwykłe przełączenie.
//! - **Przełącznik pada** (`HotkeyEvent::Tap`, TASK-88): w każdym trybie przełącza nagrywanie jak
//!   wciśnięcie w `Toggle` (z tym samym debounce), nie zmieniając stanu klawisza — więc w jednej
//!   maszynie PTT działa i View + ≡ (przełącznik), i przytrzymanie (`trzymaj` z `przyciski.json`; wbudowane nie używają go od 0.2.48).
//! - **Ciągły bufor** (TASK-70, [`PttMachine::with_segments`]): `max_recording` staje się
//!   długością ODCINKA — po jej upływie maszyna wysyła `PttAction::Split` (demon rozpoznaje
//!   odcinek i nagrywa dalej bez luki), a nagranie trwa. Bezpiecznikiem na zgubione puszczenie
//!   jest wtedy `Segments::max_total` (cała wypowiedź) → `Stop(Timeout)`; `warn_before` przed
//!   nim idzie jednorazowo `PttAction::Warn`. Bez `with_segments` zachowanie jak dawniej.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::HotkeyEvent;
use crate::enhance::clock::Clock;

/// Tryb działania skrótu.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyMode {
    /// Trzymanie = nagrywanie: wciśnięcie → start, puszczenie → stop.
    #[default]
    PushToTalk,
    /// Każde wciśnięcie przełącza nagrywanie.
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// Puszczenie (PTT) albo ponowne wciśnięcie (Toggle).
    User,
    /// Przekroczony `max_recording`.
    Timeout,
    /// Wykryto zgubione `Released` (PTT).
    ReleaseLost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttAction {
    Start,
    Stop(StopReason),
    /// Ciągły bufor (TASK-70): koniec odcinka — rozpoznaj go, nagrywaj dalej bez przerwy.
    Split,
    /// Zbliża się `Segments::max_total` (TASK-70 AC2) — sygnał dla użytkownika.
    Warn,
}

/// Informacja zwrotna od konsumenta akcji do maszyny.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttFeedback {
    /// `PttAction::Start` nie wystartował nagrania (pełna kolejka, błąd audio) — patrz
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
/// Domyślny limit całej wypowiedzi przy ciągłym buforze (`hotkey_max_total_secs`).
pub const DEFAULT_MAX_TOTAL: Duration = Duration::from_secs(1800);
/// Ile przed `max_total` ostrzegać (najwyżej ćwierć limitu — przy krótkim limicie wcześniej).
pub const DEFAULT_WARN_BEFORE: Duration = Duration::from_secs(15);

/// Ciągły bufor (TASK-70 AC1): po każdym `max_recording` → `Split`, koniec dopiero po
/// `max_total` całej wypowiedzi (albo puszczeniu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segments {
    pub max_total: Duration,
    pub warn_before: Duration,
}

impl Segments {
    /// `max_total` z `hotkey_max_total_secs`; ostrzeżenie [`DEFAULT_WARN_BEFORE`] przed końcem,
    /// ale nie wcześniej niż w ostatniej ćwiartce limitu.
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
        /// PTT: puszczono klawisz; stop zapadnie w tej chwili, o ile nie wróci wciśnięcie.
        stop_at: Option<Instant>,
    },
    /// PTT: nagranie zakończone przez timeout/utratę puszczenia, a klawisz wciąż
    /// (formalnie) wciśnięty — czekamy na `Released`, nie startujemy ponownie.
    Latched,
}

#[derive(Debug, Clone)]
pub struct PttMachine {
    cfg: PttConfig,
    state: State,
    key_down: bool,
    last_event: Option<Instant>,
    last_toggle: Option<Instant>,
    /// Ciągły bufor (TASK-70); `None` = `max_recording` kończy nagranie jak dawniej.
    segments: Option<Segments>,
    /// Początek całej wypowiedzi (pierwszego odcinka) — dla `Segments::max_total`.
    utterance_started: Option<Instant>,
    /// `Warn` już wysłany dla tej wypowiedzi.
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

    /// Włącza ciągły bufor (TASK-70 AC1): `max_recording` = długość odcinka.
    pub fn with_segments(mut self, segments: Segments) -> Self {
        self.segments = Some(segments);
        self
    }

    /// Nowe nagranie (pierwszy odcinek wypowiedzi).
    fn begin(&mut self, now: Instant) -> Option<PttAction> {
        self.state = State::Recording {
            started: now,
            stop_at: None,
        };
        self.utterance_started = Some(now);
        self.warned = false;
        Some(PttAction::Start)
    }

    /// Koniec całej wypowiedzi i chwila ostrzeżenia (przy ciągłym buforze).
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

    /// Czy trwa nagranie (z punktu widzenia konsumenta akcji).
    pub fn is_recording(&self) -> bool {
        matches!(self.state, State::Recording { .. })
    }

    /// Konsument odrzucił ostatni `Start` (nic nie nagrywa). Bez tego maszyna zostałaby
    /// w `Recording` i w `Toggle` następne wciśnięcie dałoby `Stop` (no-op), a dopiero
    /// trzecie — start (TASK-45/A12). W PTT przy wciśniętym klawiszu → `Latched` (puszczenie
    /// nie wysyła już `Stop`), inaczej → `Idle`.
    pub fn start_rejected(&mut self) {
        if let State::Recording { .. } = self.state {
            self.state = if self.cfg.mode == HotkeyMode::PushToTalk && self.key_down {
                State::Latched
            } else {
                State::Idle
            };
        }
    }

    /// Najbliższa chwila, w której trzeba wywołać [`Self::tick`] (stop po debounce albo timeout).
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

    /// Upływ czasu: odpala odroczony stop albo timeout.
    pub fn tick(&mut self, now: Instant) -> Option<PttAction> {
        let State::Recording { started, stop_at } = self.state else {
            return None;
        };
        if let Some((end, warn)) = self.total_deadlines(started) {
            // ciągły bufor: limit całej wypowiedzi > puszczenie > ostrzeżenie > koniec odcinka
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

    /// Zdarzenie klawisza. Najpierw rozlicza zaległy termin (`tick`) — pętla mogła
    /// obudzić się po nim — więc wynik może mieć 0–2 akcji (np. `Stop(Timeout)`, `Start`).
    pub fn on_event(&mut self, ev: HotkeyEvent, now: Instant) -> Vec<PttAction> {
        self.tick(now)
            .into_iter()
            .chain(self.handle(ev, now))
            .collect()
    }

    fn handle(&mut self, ev: HotkeyEvent, now: Instant) -> Option<PttAction> {
        if ev == HotkeyEvent::Tap {
            // przełącznik pada (TASK-88): nie rusza `key_down` ani `last_event`, więc nie myli się
            // z trwającym przytrzymaniem innego skrótu; debounce jak w `Toggle`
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
                    return None; // auto-repeat / zdublowane wciśnięcie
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
            HotkeyEvent::Tap => None, // obsłużone na początku `handle`
        }
    }

    fn ptt_press(&mut self, now: Instant, lost_release: bool) -> Option<PttAction> {
        match self.state {
            State::Idle => self.begin(now),
            State::Recording {
                started,
                stop_at: Some(_),
            } => {
                // drganie: ponowne wciśnięcie w oknie debounce — nagrywamy dalej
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
            // Latched + zgubione puszczenie: traktuj jak świeży start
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

/// Pętla async: zdarzenia z backendu → maszyna → akcje do `actions`. Kończy się, gdy
/// zamknie się źródło zdarzeń (trwające nagranie dostaje wtedy `Stop(ReleaseLost)`)
/// albo odbiorca akcji.
pub async fn run(
    events: mpsc::Receiver<HotkeyEvent>,
    machine: PttMachine,
    clock: Arc<dyn Clock>,
    actions: mpsc::Sender<PttAction>,
) {
    run_with_feedback(events, machine, clock, actions, None).await
}

/// Jak [`run`], plus kanał informacji zwrotnej od konsumenta akcji ([`PttFeedback`]),
/// obsługiwany przed zdarzeniami klawisza.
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
