//! Overlay model: core events ([`Event`]) → what should be visible.
//!
//! Pure logic without X11 and without drawing, so testable on the VPS. Counterpart of the
//! `RecorderStateProvider` state from the Mac client (`recordingState`, `partialTranscript`,
//! `audioMeter`), but without user actions: the overlay only displays.

use std::time::{Duration, Instant};

use crate::api::{Event, RecordingState};
use crate::lang::tr;
use crate::stato::{NOTHING_HINT, NOTHING_HINT_EN};

use super::anchor::Field;
use super::theme::Theme;

/// How long the finished text stays visible after the result.
pub const DONE_SHOWN: Duration = Duration::from_millis(2500);
/// The `✓` over the Claude Code field lasts shorter: it covers the text that has just appeared in it.
pub const DONE_SHOWN_FIELD: Duration = Duration::from_millis(500);
/// How long the error message stays visible.
pub const ERROR_SHOWN: Duration = Duration::from_secs(4);
/// Window class of the Diktilo interface (WM_CLASS of the Tauri window; same name in `przyciski.json`).
pub const OWN_WINDOW_CLASS: &str = "diktilo-okno";
/// Application windows that draw the recording state themselves (Ludilo and Kinetoskopo are mpv: a "● Nagrywam…" ("● Recording…") bar with a
/// text preview). Their recordings are ordered from the daemon through `ctl` ("start plik" — "start file"), so the daemon's pill would be a second screen
/// next to the app's bar (TASK-87, a workaround until Tikety is fully separated from Diktilo).
pub const APP_UI_CLASSES: &[&str] = &["mpv"];
/// RMS gain (speech is usually 0.02–0.2) before mapping into 0–1 for the bars.
pub const LEVEL_GAIN: f32 = 8.0;
/// Bar decay per frame (at ~20 frames/s).
const LEVEL_DECAY: f32 = 0.82;

/// Kind of feedback panel message (marker colour and label).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteKind {
    /// A note is being recorded.
    Recording,
    /// Sent, waiting for the server's reply.
    Waiting,
    /// Ticket ready.
    Ok,
    Error,
    /// The shortcut is being held (toggle mode): a progress bar towards opening the ticket review; the message `ttl`
    /// is the time at which the bar reaches its end.
    Hold,
    /// Recording a note for a ticket in Tiketilo mode (TASK-13): the same pill as [`NoteKind::Recording`], but with live text
    /// underneath (the last lines); `since` stays across subsequent messages, so the timer does not jump.
    Ticket,
}

/// Command for the feedback panel — a separate channel next to the core events, because it is not dictation
/// state, but a message for the user from another module (`fidbek`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// Show (or replace) a message; `ttl` = after what time it disappears on its own (`None` = until `Hide`
    /// or the next message).
    Show { kind: NoteKind, text: String, ttl: Option<Duration> },
    /// Show (or refresh) the ticket-proposal review panel (controlled with the gamepad's shoulder buttons).
    Review(ReviewView),
    /// Hides the message and the review panel.
    Hide,
}

/// A single proposal in the review list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewItem {
    pub title: String,
    pub description: String,
    /// `blad` / `pomysl` / `uwaga` (`bug` / `idea` / `remark`).
    pub kind: String,
    pub selected: bool,
}

/// Review panel: a list of proposals with a cursor; it changes with every button press, so the daemon
/// sends the whole view each time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewView {
    pub items: Vec<ReviewItem>,
    pub cursor: usize,
    /// First row of the hint bar (e.g. "Czekam na propozycje…" ("Waiting for proposals…") before they arrive).
    pub status: String,
}

/// The message visible now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteView {
    pub kind: NoteKind,
    pub text: String,
    pub since: Instant,
    pub until: Option<Instant>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    Hidden,
    Recording { since: Instant },
    Processing,
    Done { until: Instant },
    Error { until: Instant, message: String },
}

#[derive(Debug, Clone)]
pub struct Model {
    pub phase: Phase,
    /// Smoothed level 0–1 (after gain) — height of the wave bars.
    pub level: f32,
    target: f32,
    /// Live transcription preview, and after the result — the finished text.
    pub text: String,
    /// Pill colours for the application the text will go to (set when recording starts).
    pub theme: Theme,
    /// Claude Code text field in Herdr on which the overlay should sit (set when the
    /// Herdr response arrives; `None` = a regular pill at the top of the screen).
    pub field: Option<Field>,
    /// Text the user already had in the field before recording (rows); the overlay shows it
    /// in the terminal colour, and appends the dictated text after a space in the accent colour. Set together with `field`.
    pub typed: Vec<String>,
    /// Feedback panel; when present, it is drawn instead of the pill (see [`Note`]).
    pub note: Option<NoteView>,
    /// Proposal review panel (takes precedence over the message).
    pub review: Option<ReviewView>,
    /// Recording started from the Diktilo window (feedback form): live text and the result are visible in its field,
    /// and the overlay pill would be drawn above the form and cover it — so we do not draw it at all.
    /// Set when recording starts (see [`Model::is_own_window`]); does not apply to feedback panel messages.
    pub suppressed: bool,
    /// This recording started (or continued) over a window that silences the pill, so the focus must be followed:
    /// once another window has it, nothing else shows that the microphone is on (see [`Self::focus_changed`]).
    pub follow_focus: bool,
    epoch: Instant,
}

impl Model {
    pub fn new(now: Instant) -> Self {
        Self {
            phase: Phase::Hidden,
            level: 0.0,
            target: 0.0,
            text: String::new(),
            theme: Theme::default(),
            field: None,
            typed: Vec::new(),
            note: None,
            review: None,
            suppressed: false,
            follow_focus: false,
            epoch: now,
        }
    }

    /// Whether the event starts a new recording — then the focused application must be determined.
    pub fn starts_recording(ev: &Event) -> bool {
        matches!(
            ev,
            Event::State {
                state: RecordingState::Recording
            }
        )
    }

    /// Seconds since the model started — animation phase (wave, pulsing, rotation).
    pub fn clock(&self, now: Instant) -> f32 {
        now.saturating_duration_since(self.epoch).as_secs_f32()
    }

    /// Phase after recognition: short above the field (the text will appear in it right away), longer on the pill.
    fn done(&self, now: Instant) -> Phase {
        let shown = if self.field.is_some() { DONE_SHOWN_FIELD } else { DONE_SHOWN };
        Phase::Done { until: now + shown }
    }

    pub fn visible(&self) -> bool {
        (self.phase != Phase::Hidden && !self.suppressed) || self.note.is_some() || self.review.is_some()
    }

    /// Whether the focused window shows the recording state itself — the Diktilo window (`diktilo-okno`: a form field) or an application
    /// from [`APP_UI_CLASSES`] (its own bar) — then the overlay pill stays silent.
    pub fn is_own_window(class: Option<&str>) -> bool {
        class.is_some_and(|c| {
            c.eq_ignore_ascii_case(OWN_WINDOW_CLASS) || APP_UI_CLASSES.iter().any(|a| c.eq_ignore_ascii_case(a))
        })
    }

    /// Whether it still makes sense to track the Herdr field: only during recording and processing
    /// (after the result the field disappears within a fraction of a second, and the pill is no longer worth redrawing).
    pub fn tracks_field(&self) -> bool {
        self.field.is_some() && matches!(self.phase, Phase::Recording { .. } | Phase::Processing)
    }

    /// Whether to check which window has focus now ([`Self::follow_focus`], only while recording or processing).
    pub fn tracks_focus(&self) -> bool {
        self.follow_focus && matches!(self.phase, Phase::Recording { .. } | Phase::Processing)
    }

    /// The window with focus during the recording has the class `class`: silences the pill over a window that shows the
    /// state itself, shows it over any other. `None` (the check failed) changes nothing. `true` = a change.
    pub fn focus_changed(&mut self, class: Option<&str>) -> bool {
        let own = Self::is_own_window(class);
        if class.is_none() || !self.tracks_focus() || own == self.suppressed {
            return false;
        }
        self.suppressed = own;
        true
    }

    /// Returns to the regular pill at the top of the screen: the field stopped being certain (another application focused,
    /// terminal resized, Herdr not responding). The live text stays, the text typed in the field disappears.
    pub fn drop_field(&mut self) {
        self.field = None;
        self.typed.clear();
    }

    pub fn apply_note(&mut self, note: &Note, now: Instant) {
        match note {
            Note::Show { kind, text, ttl } => {
                // subsequent live-text refreshes do not reset the recording timer
                let since = match &self.note {
                    Some(old) if old.kind == NoteKind::Ticket && *kind == NoteKind::Ticket => old.since,
                    _ => now,
                };
                self.note = Some(NoteView {
                    kind: *kind,
                    text: text.clone(),
                    since,
                    until: ttl.map(|d| now + d),
                });
            }
            Note::Review(v) => self.review = Some(v.clone()),
            Note::Hide => {
                self.note = None;
                self.review = None;
            }
        }
    }

    pub fn apply(&mut self, ev: &Event, now: Instant) {
        match ev {
            Event::State { state } => match state {
                RecordingState::Recording => {
                    self.phase = Phase::Recording { since: now };
                    self.field = None;
                    self.typed.clear();
                    self.text.clear();
                    self.level = 0.0;
                    self.target = 0.0;
                }
                RecordingState::Processing => {
                    self.phase = Phase::Processing;
                    self.target = 0.0;
                }
                RecordingState::Done => {
                    if !matches!(self.phase, Phase::Done { .. }) {
                        self.phase = self.done(now);
                    }
                }
                RecordingState::Idle => {
                    // cancelled recording: nothing to show (Done/Error fade out on their own)
                    if matches!(self.phase, Phase::Recording { .. } | Phase::Processing) {
                        self.phase = Phase::Hidden;
                    }
                }
                RecordingState::Error => {
                    if !matches!(self.phase, Phase::Error { .. }) {
                        self.phase = Phase::Error {
                            until: now + ERROR_SHOWN,
                            message: tr("błąd dyktowania", "dictation error").into(),
                        };
                    }
                }
            },
            Event::Level { rms } => {
                if matches!(self.phase, Phase::Recording { .. }) {
                    self.target = (rms * LEVEL_GAIN).clamp(0.0, 1.0);
                    self.level = self.level.max(self.target);
                }
            }
            Event::LiveText { text } => {
                if matches!(self.phase, Phase::Recording { .. } | Phase::Processing) {
                    self.text = text.clone();
                }
            }
            Event::Result { text, .. } => {
                if text.trim().is_empty() {
                    self.phase = Phase::Error {
                        until: now + ERROR_SHOWN,
                        message: tr(NOTHING_HINT, NOTHING_HINT_EN).into(),
                    };
                } else {
                    self.text = text.clone();
                    self.phase = self.done(now);
                }
            }
            Event::Error { message } => {
                self.phase = Phase::Error {
                    until: now + ERROR_SHOWN,
                    message: message.clone(),
                };
            }
        }
    }

    /// A single frame: level decay and fading of Done/Error.
    pub fn tick(&mut self, now: Instant) {
        self.level = (self.level * LEVEL_DECAY).max(self.target * 0.5);
        if self.level < 0.01 {
            self.level = 0.0;
        }
        self.target *= 0.6;
        let expired = match &self.phase {
            Phase::Done { until } | Phase::Error { until, .. } => now >= *until,
            _ => false,
        };
        if self.note.as_ref().and_then(|n| n.until).is_some_and(|u| now >= u) {
            self.note = None;
        }
        if expired {
            self.phase = Phase::Hidden;
            self.field = None;
            self.typed.clear();
            self.text.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistorySource;

    fn result(text: &str) -> Event {
        Event::Result {
            job: 1,
            raw_text: text.into(),
            text: text.into(),
            source: HistorySource::Local,
            duration_secs: 1.0,
            language: None,
            time: "2026-11-04T00:00:00Z".into(),
        }
    }

    fn state(s: RecordingState) -> Event {
        Event::State { state: s }
    }

    #[test]
    fn over_the_field_the_result_leaves_quickly_so_it_does_not_cover_the_typed_text() {
        let t0 = Instant::now();
        let field = || Some(Field { x: 0.0, y: 0.0, w: 100.0, h: 40.0, cell_w: 11.0, cell_h: 22.0, grow_rows: 0 });
        let mut m = Model::new(t0);
        m.apply(&state(RecordingState::Recording), t0);
        m.field = field();
        m.apply(&result("Gotowe."), t0);
        m.tick(t0 + DONE_SHOWN_FIELD + Duration::from_millis(1));
        assert!(!m.visible(), "po {DONE_SHOWN_FIELD:?} pole jest odsłonięte");
        // without a field (regular pill) it stays longer
        m.apply(&state(RecordingState::Recording), t0);
        m.apply(&result("Gotowe."), t0);
        m.tick(t0 + DONE_SHOWN_FIELD + Duration::from_millis(1));
        assert!(m.visible());
    }

    #[test]
    fn dropping_the_field_keeps_the_live_text_for_the_pill() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.apply(&state(RecordingState::Recording), t0);
        m.field = Some(Field { x: 0.0, y: 0.0, w: 100.0, h: 40.0, cell_w: 11.0, cell_h: 22.0, grow_rows: 0 });
        m.typed = vec!["wpisane".into()];
        m.apply(&Event::LiveText { text: "na żywo".into() }, t0);
        assert!(m.tracks_field());
        m.drop_field();
        assert!(!m.tracks_field());
        assert!(m.field.is_none() && m.typed.is_empty());
        assert_eq!(m.text, "na żywo");
        assert!(m.visible(), "pigułka dalej widoczna");
        // after the result the field is no longer tracked
        m.field = Some(Field { x: 0.0, y: 0.0, w: 100.0, h: 40.0, cell_w: 11.0, cell_h: 22.0, grow_rows: 0 });
        m.apply(&result("Gotowe."), t0);
        assert!(!m.tracks_field());
    }

    #[test]
    fn recording_flow_shows_live_text_then_result_then_hides() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        assert!(!m.visible());
        m.apply(&state(RecordingState::Recording), t0);
        assert!(matches!(m.phase, Phase::Recording { .. }));
        m.apply(&Event::LiveText { text: "Herdr i KOReader".into() }, t0);
        assert_eq!(m.text, "Herdr i KOReader");
        m.apply(&state(RecordingState::Processing), t0);
        assert_eq!(m.phase, Phase::Processing);
        assert_eq!(m.text, "Herdr i KOReader", "tekst zostaje na czas rozpoznawania");
        m.apply(&result("Herdr i KOReader."), t0);
        assert!(matches!(m.phase, Phase::Done { .. }));
        assert_eq!(m.text, "Herdr i KOReader.");
        m.tick(t0 + Duration::from_secs(1));
        assert!(m.visible());
        m.tick(t0 + DONE_SHOWN + Duration::from_millis(1));
        assert!(!m.visible());
        assert!(m.text.is_empty());
    }

    #[test]
    fn empty_result_is_a_hint_not_done() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.apply(&state(RecordingState::Recording), t0);
        m.apply(&result("  "), t0);
        match &m.phase {
            Phase::Error { message, .. } => assert!(message.contains("mikrofon")),
            p => panic!("{p:?}"),
        }
    }

    #[test]
    fn level_is_boosted_clamped_and_decays() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.apply(&Event::Level { rms: 0.5 }, t0);
        assert_eq!(m.level, 0.0, "poziom liczy się tylko w nagrywaniu");
        m.apply(&state(RecordingState::Recording), t0);
        m.apply(&Event::Level { rms: 0.05 }, t0);
        assert!((m.level - 0.4).abs() < 1e-6);
        m.apply(&Event::Level { rms: 0.9 }, t0);
        assert_eq!(m.level, 1.0);
        for _ in 0..40 {
            m.tick(t0);
        }
        assert_eq!(m.level, 0.0);
    }

    #[test]
    fn own_window_suppresses_the_pill_but_not_the_note() {
        let t0 = Instant::now();
        assert!(Model::is_own_window(Some("diktilo-okno")));
        assert!(Model::is_own_window(Some("Diktilo-Okno")));
        assert!(Model::is_own_window(Some("mpv")), "mpv (Ludilo) ma własny pasek nagrywania");
        assert!(Model::is_own_window(Some("MPV")));
        assert!(!Model::is_own_window(Some("konsole")));
        assert!(!Model::is_own_window(None));
        let mut m = Model::new(t0);
        m.suppressed = true;
        m.apply(&state(RecordingState::Recording), t0);
        assert!(!m.visible(), "pigułka nie zasłania formularza okna");
        m.apply_note(&Note::Show { kind: NoteKind::Waiting, text: "x".into(), ttl: None }, t0);
        assert!(m.visible(), "komunikat panelu pokazuje się mimo wyciszenia");
    }

    #[test]
    fn cancel_hides_and_error_event_shows_message() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.apply(&state(RecordingState::Recording), t0);
        m.apply(&state(RecordingState::Idle), t0);
        assert!(!m.visible());
        m.apply(&Event::Error { message: "brak sieci".into() }, t0);
        assert!(matches!(&m.phase, Phase::Error { message, .. } if message == "brak sieci"));
        // State::Error alone does not overwrite the message from Event::Error
        m.apply(&state(RecordingState::Error), t0);
        assert!(matches!(&m.phase, Phase::Error { message, .. } if message == "brak sieci"));
    }

    #[test]
    fn only_a_recording_state_starts_a_recording() {
        assert!(Model::starts_recording(&state(RecordingState::Recording)));
        assert!(!Model::starts_recording(&state(RecordingState::Processing)));
        assert!(!Model::starts_recording(&Event::Level { rms: 0.1 }));
    }

    #[test]
    fn theme_survives_the_whole_recording_flow() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.theme = Theme::TOKYO_NIGHT;
        m.apply(&state(RecordingState::Recording), t0);
        m.apply(&state(RecordingState::Processing), t0);
        m.apply(&result("gotowe"), t0);
        assert_eq!(m.theme, Theme::TOKYO_NIGHT);
    }

    #[test]
    fn field_is_dropped_by_a_new_recording_and_when_hidden() {
        use super::super::anchor::Field;
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        let f = Field { x: 1.0, y: 2.0, w: 3.0, h: 4.0, cell_w: 1.0, cell_h: 1.0, grow_rows: 0 };
        m.apply(&state(RecordingState::Recording), t0);
        m.field = Some(f);
        m.apply(&result("gotowe"), t0);
        assert_eq!(m.field, Some(f), "pole zostaje na czas pokazania wyniku");
        m.tick(t0 + DONE_SHOWN + Duration::from_millis(1));
        assert_eq!(m.field, None);
        m.field = Some(f);
        m.apply(&state(RecordingState::Recording), t0);
        assert_eq!(m.field, None);
    }

    #[test]
    fn note_shows_expires_and_hides_on_command() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        let show = |ttl| Note::Show { kind: NoteKind::Waiting, text: "Wysłano".into(), ttl };
        m.apply_note(&show(Some(Duration::from_secs(3))), t0);
        assert!(m.visible(), "sam komunikat wystarcza, by nakładka była widoczna");
        m.tick(t0 + Duration::from_secs(2));
        assert!(m.visible());
        m.tick(t0 + Duration::from_secs(3));
        assert!(!m.visible(), "po ttl znika");
        m.apply_note(&show(None), t0);
        m.tick(t0 + Duration::from_secs(600));
        assert!(m.visible(), "bez ttl zostaje do Hide");
        m.apply_note(&Note::Hide, t0);
        assert!(!m.visible());
    }

    #[test]
    fn note_does_not_disturb_the_dictation_phase() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.apply_note(&Note::Show { kind: NoteKind::Recording, text: "x".into(), ttl: None }, t0);
        m.apply(&state(RecordingState::Recording), t0);
        m.apply(&state(RecordingState::Processing), t0);
        m.apply(&result("gotowe"), t0);
        assert!(matches!(m.phase, Phase::Done { .. }));
        assert!(m.note.is_some());
    }

    #[test]
    fn live_text_ignored_outside_recording() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        m.apply(&Event::LiveText { text: "x".into() }, t0);
        assert!(m.text.is_empty());
    }

    #[test]
    fn ticket_note_keeps_its_clock_while_the_live_text_changes() {
        let t0 = Instant::now();
        let mut m = Model::new(t0);
        let show = |text: &str| Note::Show { kind: NoteKind::Ticket, text: text.into(), ttl: Some(Duration::from_secs(150)) };
        m.apply_note(&show(""), t0);
        m.apply_note(&show("pierwsze słowa"), t0 + Duration::from_secs(4));
        m.apply_note(&show("pierwsze słowa i dalej"), t0 + Duration::from_secs(9));
        let n = m.note.as_ref().unwrap();
        assert_eq!(n.since, t0, "licznik liczy od startu nagrania");
        assert_eq!(n.text, "pierwsze słowa i dalej");
        // a different kind of message starts anew, and after hiding the recording starts from zero
        m.apply_note(&Note::Show { kind: NoteKind::Waiting, text: "x".into(), ttl: None }, t0 + Duration::from_secs(10));
        assert_eq!(m.note.as_ref().unwrap().since, t0 + Duration::from_secs(10));
        m.apply_note(&Note::Hide, t0 + Duration::from_secs(11));
        m.apply_note(&show(""), t0 + Duration::from_secs(20));
        assert_eq!(m.note.as_ref().unwrap().since, t0 + Duration::from_secs(20));
    }
}
