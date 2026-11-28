//! Model nakładki: zdarzenia rdzenia ([`Event`]) → to, co ma być widać.
//!
//! Czysta logika bez X11 i bez rysowania, więc testowalna na VPS. Odpowiednik stanu
//! `RecorderStateProvider` z klienta na Maka (`recordingState`, `partialTranscript`,
//! `audioMeter`), ale bez czynności użytkownika: nakładka tylko pokazuje.

use std::time::{Duration, Instant};

use crate::api::{Event, RecordingState};
use crate::stato::NOTHING_HINT;

use super::anchor::Field;
use super::theme::Theme;

/// Jak długo po wyniku widać gotowy tekst.
pub const DONE_SHOWN: Duration = Duration::from_millis(2500);
/// `✓` nad polem Claude Code trwa krócej: zasłania tekst, który właśnie się w nim pojawił.
pub const DONE_SHOWN_FIELD: Duration = Duration::from_millis(500);
/// Jak długo widać komunikat błędu.
pub const ERROR_SHOWN: Duration = Duration::from_secs(4);
/// Klasa okna interfejsu Diktilo (WM_CLASS okna Tauri; ta sama nazwa w `przyciski.json`).
pub const OWN_WINDOW_CLASS: &str = "diktilo-okno";
/// Okna aplikacji, które same rysują stan nagrania (Ludilo i Kinetoskopo to mpv: pasek „● Nagrywam…” z podglądem
/// tekstu). Ich nagrania zleca demonowi przez `ctl` („start plik”), więc pigułka demona byłaby drugim ekranem
/// obok paska aplikacji (TASK-87, obejście do czasu pełnego rozdzielenia Tikety od Diktilo).
pub const APP_UI_CLASSES: &[&str] = &["mpv"];
/// Wzmocnienie RMS (mowa to zwykle 0,02–0,2) przed ujęciem w 0–1 do słupków.
pub const LEVEL_GAIN: f32 = 8.0;
/// Opadanie słupków na klatkę (przy ~20 klatkach/s).
const LEVEL_DECAY: f32 = 0.82;

/// Rodzaj komunikatu panelu fidbeku (barwa znacznika i etykieta).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteKind {
    /// Trwa nagrywanie uwagi.
    Recording,
    /// Wysłano, czekamy na odpowiedź serwera.
    Waiting,
    /// Tiket gotowy.
    Ok,
    Error,
    /// Trwa przytrzymanie skrótu (tryb przełącznika): pasek postępu do otwarcia przeglądu tiketów; `ttl` komunikatu
    /// to czas, w którym pasek dobiega końca.
    Hold,
}

/// Polecenie dla panelu fidbeku — osobny kanał obok zdarzeń rdzenia, bo to nie jest stan
/// dyktowania, tylko komunikat dla użytkownika z innego modułu (`fidbek`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Note {
    /// Pokaż (albo podmień) komunikat; `ttl` = po jakim czasie zniknie sam (`None` = do `Hide`
    /// albo następnego komunikatu).
    Show { kind: NoteKind, text: String, ttl: Option<Duration> },
    /// Pokaż (albo odśwież) panel przeglądu propozycji tiketów (sterowany przyciskami grzbietowymi pada).
    Review(ReviewView),
    /// Chowa komunikat i panel przeglądu.
    Hide,
}

/// Jedna propozycja na liście przeglądu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewItem {
    pub title: String,
    pub description: String,
    /// `blad` / `pomysl` / `uwaga`.
    pub kind: String,
    pub selected: bool,
}

/// Panel przeglądu: lista propozycji z kursorem; zmienia się z każdym przyciskiem, więc demon
/// wysyła cały widok za każdym razem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewView {
    pub items: Vec<ReviewItem>,
    pub cursor: usize,
    /// Pierwszy wiersz paska podpowiedzi (np. „Czekam na propozycje…” przed ich nadejściem).
    pub status: String,
}

/// Komunikat widoczny teraz.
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
    /// Wygładzony poziom 0–1 (po wzmocnieniu) — wysokość słupków fali.
    pub level: f32,
    target: f32,
    /// Podgląd transkrypcji na żywo, a po wyniku — gotowy tekst.
    pub text: String,
    /// Barwy pigułki dla aplikacji, do której trafi tekst (ustawiane przy starcie nagrania).
    pub theme: Theme,
    /// Pole tekstowe Claude Code w Herdrze, na którym ma siedzieć nakładka (ustawiane, gdy
    /// odpowiedź z Herdra dotrze; `None` = zwykła pigułka u góry ekranu).
    pub field: Option<Field>,
    /// Tekst, który użytkownik już miał w polu przed nagraniem (wiersze); nakładka pokazuje go
    /// barwą terminala, a dyktowany tekst dopisuje po spacji barwą akcentu. Ustawiane razem z `field`.
    pub typed: Vec<String>,
    /// Panel fidbeku; gdy jest, rysuje się zamiast pigułki (patrz [`Note`]).
    pub note: Option<NoteView>,
    /// Panel przeglądu propozycji (ma pierwszeństwo przed komunikatem).
    pub review: Option<ReviewView>,
    /// Nagranie ruszyło z okna Diktilo (formularz fidbeku): tekst na żywo i wynik widać w jego polu,
    /// a pigułka nakładki rysowałaby się nad formularzem i go zasłaniała — więc nie rysujemy jej wcale.
    /// Ustawiane przy starcie nagrania (patrz [`Model::is_own_window`]); komunikaty panelu fidbeku to nie dotyczy.
    pub suppressed: bool,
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
            epoch: now,
        }
    }

    /// Czy zdarzenie rozpoczyna nowe nagranie — wtedy trzeba ustalić aplikację z fokusem.
    pub fn starts_recording(ev: &Event) -> bool {
        matches!(
            ev,
            Event::State {
                state: RecordingState::Recording
            }
        )
    }

    /// Sekundy od startu modelu — faza animacji (fala, pulsowanie, obrót).
    pub fn clock(&self, now: Instant) -> f32 {
        now.saturating_duration_since(self.epoch).as_secs_f32()
    }

    /// Faza po rozpoznaniu: nad polem krótka (tekst zaraz się w nim pojawi), na pigułce dłuższa.
    fn done(&self, now: Instant) -> Phase {
        let shown = if self.field.is_some() { DONE_SHOWN_FIELD } else { DONE_SHOWN };
        Phase::Done { until: now + shown }
    }

    pub fn visible(&self) -> bool {
        (self.phase != Phase::Hidden && !self.suppressed) || self.note.is_some() || self.review.is_some()
    }

    /// Czy okno z fokusem pokazuje stan nagrania samo — okno Diktilo (`diktilo-okno`: pole formularza) albo aplikacja
    /// z [`APP_UI_CLASSES`] (własny pasek) — wtedy pigułka nakładki milczy.
    pub fn is_own_window(class: Option<&str>) -> bool {
        class.is_some_and(|c| {
            c.eq_ignore_ascii_case(OWN_WINDOW_CLASS) || APP_UI_CLASSES.iter().any(|a| c.eq_ignore_ascii_case(a))
        })
    }

    /// Czy pole z Herdra ma jeszcze sens kontrolować: tylko w trakcie nagrania i przetwarzania
    /// (po wyniku pole znika za ułamek sekundy, a pigułki nie warto już przerysowywać).
    pub fn tracks_field(&self) -> bool {
        self.field.is_some() && matches!(self.phase, Phase::Recording { .. } | Phase::Processing)
    }

    /// Wraca do zwykłej pigułki u góry ekranu: pole przestało być pewne (inna aplikacja z fokusem,
    /// zmiana rozmiaru terminala, Herdr nie odpowiada). Tekst na żywo zostaje, wpisany w polu znika.
    pub fn drop_field(&mut self) {
        self.field = None;
        self.typed.clear();
    }

    pub fn apply_note(&mut self, note: &Note, now: Instant) {
        match note {
            Note::Show { kind, text, ttl } => {
                self.note = Some(NoteView {
                    kind: *kind,
                    text: text.clone(),
                    since: now,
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
                    // anulowane nagranie: nic do pokazania (Done/Error dogasają same)
                    if matches!(self.phase, Phase::Recording { .. } | Phase::Processing) {
                        self.phase = Phase::Hidden;
                    }
                }
                RecordingState::Error => {
                    if !matches!(self.phase, Phase::Error { .. }) {
                        self.phase = Phase::Error {
                            until: now + ERROR_SHOWN,
                            message: "błąd dyktowania".into(),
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
                        message: NOTHING_HINT.into(),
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

    /// Jedna klatka: opadanie poziomu i wygaszanie Done/Error.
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
        // bez pola (zwykła pigułka) zostaje dłużej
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
        // po wyniku pole nie jest już kontrolowane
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
        // sam State::Error nie nadpisuje komunikatu z Event::Error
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
}
