//! Powiadomienia pulpitu dla demona (TASK-43).
//!
//! [`NotifySend`] uruchamia podproces `notify-send` (bez libnotify/D-Bus w procesie);
//! brak narzędzia = tylko wpis w logu, nigdy błąd. [`MockNotifier`] zapisuje powiadomienia
//! do testów. Zasada „bez spamu”: demon wysyła dokładnie jedno powiadomienie na zmianę
//! stanu (start → przetwarzanie → wynik/błąd); stany przejściowe mają podpowiedź
//! `transient`, żeby nie zaśmiecały historii powiadomień.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::beep::{ensure_sounds, Player, Sound};
use crate::hotkey::StopReason;

/// Pilność powiadomienia (`notify-send -u`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    Low,
    Normal,
    Critical,
}

impl Urgency {
    pub fn as_str(self) -> &'static str {
        match self {
            Urgency::Low => "low",
            Urgency::Normal => "normal",
            Urgency::Critical => "critical",
        }
    }
}

/// Zmiana stanu demona widoczna dla użytkownika.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notification {
    /// Nagrywanie wystartowało; `queued` = ile poprzednich nagrań jeszcze się przetwarza.
    RecordingStarted { queued: usize },
    /// Nagrywanie zakończone, trwa transkrypcja / poprawka / wklejanie.
    Processing { reason: StopReason },
    /// Tekst wpisany/wklejony do okna (i w schowku). `llm_error` = poprawka LLM zawiodła,
    /// wklejono tekst po łańcuchu mechanicznym.
    Pasted {
        preview: String,
        tool: String,
        llm_error: Option<String>,
    },
    /// Tekst tylko w schowku. `reason: None` = tryb `clipboard_only` (zamierzone).
    ClipboardOnly {
        preview: String,
        reason: Option<String>,
    },
    /// Nagranie puste albo nic nie rozpoznano.
    NothingRecognized,
    /// Nowe nagranie odrzucone — za dużo nagrań czeka na przetworzenie.
    Rejected { queued: usize },
    /// Nie udało się uruchomić nagrywania albo narzędzie padło w trakcie.
    AudioFailed { error: String },
    /// Transkrypcja (realtime i batch) nie powiodła się; `saved` = zapisany WAV.
    TranscriptionFailed {
        error: String,
        saved: Option<PathBuf>,
    },
    /// Ani schowek, ani wklejenie nie zadziałały; `saved` = plik z tekstem.
    PasteFailed {
        error: String,
        preview: String,
        saved: Option<PathBuf>,
    },
    /// Skrót globalny przestał działać / nie wystartował.
    HotkeyFailed { error: String },
    /// Za `remaining_secs` nagranie skończy się z powodu limitu (`hotkey_max_total_secs`,
    /// TASK-70 AC2) — dźwięk ostrzegawczy, bez zmiany stanu.
    LimitApproaching { remaining_secs: u64 },
    /// Ciągły bufor (TASK-70 AC1): odcinek `part - 1` poszedł do rozpoznania, nagrywanie
    /// trwa dalej bez luki jako odcinek `part`. Bez dźwięku i bez zmiany stanu.
    SegmentSplit { part: u32 },
}

impl Notification {
    pub fn summary(&self) -> String {
        match self {
            Notification::RecordingStarted { .. } => "Diktilo: nagrywanie…".into(),
            Notification::Processing { .. } => "Diktilo: przetwarzanie…".into(),
            Notification::Pasted { .. } => "Diktilo: wklejono".into(),
            Notification::ClipboardOnly { reason: None, .. } => {
                "Diktilo: skopiowano do schowka".into()
            }
            Notification::ClipboardOnly { .. } => "Diktilo: tekst jest w schowku".into(),
            Notification::NothingRecognized => "Diktilo: nic nie rozpoznano".into(),
            Notification::Rejected { .. } => "Diktilo: nagranie odrzucone".into(),
            Notification::AudioFailed { .. } => "Diktilo: błąd nagrywania".into(),
            Notification::TranscriptionFailed { .. } => "Diktilo: błąd transkrypcji".into(),
            Notification::PasteFailed { .. } => "Diktilo: nie udało się wkleić".into(),
            Notification::HotkeyFailed { .. } => "Diktilo: skrót nie działa".into(),
            Notification::LimitApproaching { .. } => "Diktilo: limit nagrania blisko".into(),
            Notification::SegmentSplit { .. } => "Diktilo: nagrywam dalej".into(),
        }
    }

    pub fn body(&self) -> String {
        match self {
            Notification::RecordingStarted { queued: 0 } => "Mów. Puść skrót, aby zakończyć.".into(),
            Notification::RecordingStarted { queued } => format!(
                "Mów. Poprzednie nagrania w kolejce: {queued} — zostaną wklejone po kolei."
            ),
            Notification::Processing { reason } => match reason {
                StopReason::User => "Transkrypcja i poprawka tekstu.".into(),
                StopReason::Timeout => {
                    "Osiągnięto limit długości nagrania — przetwarzam to, co nagrane.".into()
                }
                StopReason::ReleaseLost => {
                    "Nie wykryto puszczenia skrótu — przetwarzam to, co nagrane.".into()
                }
            },
            Notification::Pasted {
                preview,
                tool,
                llm_error,
            } => match llm_error {
                None => format!("{preview}\n(wpisano przez {tool}; tekst jest też w schowku)"),
                Some(e) => format!(
                    "{preview}\n(wpisano przez {tool}; bez poprawki LLM — {e})"
                ),
            },
            Notification::ClipboardOnly {
                preview,
                reason: None,
            } => format!("{preview}\nWklej ręcznie: Ctrl+V."),
            Notification::ClipboardOnly {
                preview,
                reason: Some(r),
            } => format!(
                "{preview}\nNie udało się wpisać tekstu ({r}). Wklej ręcznie: Ctrl+V. \
                 Podpowiedź: zainstaluj wtype/ydotool (Wayland) lub xdotool (X11)."
            ),
            Notification::NothingRecognized => {
                "Nagranie było puste albo ciche — nic nie wklejono.".into()
            }
            Notification::Rejected { queued } => format!(
                "W kolejce czeka już {queued} nagrań. Poczekaj, aż zostaną wklejone, i spróbuj ponownie."
            ),
            Notification::AudioFailed { error } => format!(
                "{error}\nPodpowiedź: sprawdź `pw-record --list-targets` / `audio_device` w configu \
                 albo uruchom `diktilo record-test`. Demon działa dalej."
            ),
            Notification::TranscriptionFailed { error, saved } => {
                let mut s = format!(
                    "{error}\nPodpowiedź: sprawdź Tailscale i serwer speaches (`speaches_url`)."
                );
                if let Some(p) = saved {
                    s.push_str(&format!("\nNagranie zapisano: {}", p.display()));
                }
                s
            }
            Notification::PasteFailed {
                error,
                preview,
                saved,
            } => {
                let mut s = format!("{preview}\n{error}");
                if let Some(p) = saved {
                    s.push_str(&format!("\nTekst zapisano: {}", p.display()));
                }
                s.push_str("\nPodpowiedź: zainstaluj wl-clipboard (Wayland) lub xclip (X11).");
                s
            }
            Notification::HotkeyFailed { error } => error.clone(),
            Notification::LimitApproaching { remaining_secs } => format!(
                "Za {remaining_secs} s nagranie zakończy się z powodu limitu długości."
            ),
            Notification::SegmentSplit { part } => {
                format!("Poprzedni odcinek idzie do rozpoznania; nagrywam odcinek {part}.")
            }
        }
    }

    pub fn urgency(&self) -> Urgency {
        match self {
            Notification::RecordingStarted { .. }
            | Notification::Processing { .. }
            | Notification::SegmentSplit { .. } => Urgency::Low,
            Notification::LimitApproaching { .. } => Urgency::Normal,
            Notification::Pasted { .. }
            | Notification::ClipboardOnly { .. }
            | Notification::NothingRecognized
            | Notification::Rejected { .. } => Urgency::Normal,
            _ => Urgency::Critical,
        }
    }

    /// Stan przejściowy — nie trafia do historii powiadomień.
    pub fn transient(&self) -> bool {
        matches!(
            self,
            Notification::RecordingStarted { .. }
                | Notification::Processing { .. }
                | Notification::LimitApproaching { .. }
                | Notification::SegmentSplit { .. }
        )
    }

    /// Czy to powiadomienie o błędzie (do logów).
    pub fn is_error(&self) -> bool {
        self.urgency() == Urgency::Critical
    }
}

/// Odbiorca powiadomień. Nie może blokować ani zawodzić (błędy tylko w logu).
pub trait Notifier: Send + Sync + 'static {
    fn notify(&self, n: &Notification);
}

/// Powiadomienia przez podproces `notify-send` (pakiet libnotify-bin / libnotify).
#[derive(Debug)]
pub struct NotifySend {
    program: PathBuf,
    missing_logged: AtomicBool,
}

impl Default for NotifySend {
    fn default() -> Self {
        Self::new()
    }
}

impl NotifySend {
    pub fn new() -> Self {
        Self::with_program("notify-send")
    }

    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            missing_logged: AtomicBool::new(false),
        }
    }

    /// Argumenty `notify-send` dla powiadomienia (testowalne bez uruchamiania).
    pub fn args(n: &Notification) -> Vec<String> {
        let mut a: Vec<String> = vec![
            "--app-name=Diktilo".into(),
            "--icon=audio-input-microphone".into(),
            format!("--urgency={}", n.urgency().as_str()),
        ];
        if n.transient() {
            a.push("--hint=int:transient:1".into());
            a.push("--expire-time=4000".into());
        }
        a.push("--".into());
        a.push(escape_markup(&n.summary()));
        a.push(escape_markup(&n.body()));
        a
    }
}

/// Escapuje znaki specjalne markupu: serwery powiadomień (KDE, libnotify) interpretują
/// body jako podzbiór HTML, więc „a < b & c” albo tagi w odpowiedzi LLM psułyby wyświetlanie.
/// `&` musi być pierwszy, inaczej podwoilibyśmy encje.
pub fn escape_markup(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl Notifier for NotifySend {
    fn notify(&self, n: &Notification) {
        log_notification(n);
        let spawned = Command::new(&self.program)
            .args(Self::args(n))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match spawned {
            Ok(mut child) => {
                // zbieranie zombie bez blokowania pętli demona
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !self.missing_logged.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        "brak `{}` — powiadomienia tylko w logu (zainstaluj libnotify)",
                        self.program.display()
                    );
                }
            }
            Err(e) => tracing::warn!("notify-send: {e}"),
        }
    }
}

fn log_notification(n: &Notification) {
    if n.is_error() {
        tracing::warn!(summary = %n.summary(), body = %n.body(), "powiadomienie");
    } else {
        tracing::info!(summary = %n.summary(), "powiadomienie");
    }
}

/// Rodzaj sygnalizacji stanu demona (`feedback` w configu, TASK-50).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackMode {
    /// Powiadomienia pulpitu (`notify-send`) — zachowanie dotychczasowe.
    #[default]
    Notify,
    /// Tylko dźwięki (Steam Deck w trybie Gaming).
    Beep,
    /// Powiadomienia i dźwięki.
    Both,
}

/// Sygnały dźwiękowe zamiast / obok powiadomień. Mapowanie: `RecordingStarted` → start,
/// `Processing` → stop, błędy (krytyczne) → niski dźwięk, `NothingRecognized` → niski
/// (cisza = jak błąd w kliencie Pythona), wynik OK (`Pasted`, `ClipboardOnly`) i
/// `Rejected` → bez dźwięku. Brak odtwarzacza = jedno ostrzeżenie w logu, nigdy błąd.
#[derive(Debug)]
pub struct BeepNotifier {
    sounds: Vec<(Sound, PathBuf)>,
    player: Player,
    missing_logged: AtomicBool,
}

impl BeepNotifier {
    /// Generuje pliki dźwięków w `dir` (0700/0600) i używa odtwarzacza z `player`.
    pub fn new(dir: &std::path::Path, player: Player) -> std::io::Result<Self> {
        Ok(Self {
            sounds: ensure_sounds(dir)?,
            player,
            missing_logged: AtomicBool::new(false),
        })
    }

    /// Dźwięk dla powiadomienia (`None` = cisza).
    pub fn sound_for(n: &Notification) -> Option<Sound> {
        match n {
            Notification::RecordingStarted { .. } => Some(Sound::Start),
            Notification::Processing {
                reason: StopReason::Timeout,
            } => Some(Sound::Limit),
            Notification::Processing { .. } => Some(Sound::Stop),
            Notification::LimitApproaching { .. } => Some(Sound::Warn),
            Notification::SegmentSplit { .. } => None,
            Notification::Pasted { .. } | Notification::ClipboardOnly { .. } => Some(Sound::Done),
            Notification::Rejected { .. } => None,
            Notification::NothingRecognized => Some(Sound::Error),
            _ => Some(Sound::Error),
        }
    }
}

impl Notifier for BeepNotifier {
    fn notify(&self, n: &Notification) {
        let Some(sound) = Self::sound_for(n) else {
            return;
        };
        let Some((_, path)) = self.sounds.iter().find(|(s, _)| *s == sound) else {
            return;
        };
        if let Err(e) = self.player.play(path) {
            if !self.missing_logged.swap(true, Ordering::Relaxed) {
                tracing::warn!("dźwięki wyłączone: {e}");
            }
        }
    }
}

/// Przekazuje każde powiadomienie wszystkim notifierom po kolei.
pub struct CompositeNotifier {
    parts: Vec<Arc<dyn Notifier>>,
}

impl CompositeNotifier {
    pub fn new(parts: Vec<Arc<dyn Notifier>>) -> Self {
        Self { parts }
    }
}

impl Notifier for CompositeNotifier {
    fn notify(&self, n: &Notification) {
        for p in &self.parts {
            p.notify(n);
        }
    }
}

/// Notifier produkcyjny wg `feedback`. Gdy dźwięków nie da się przygotować (brak
/// katalogu stanu / zapis), wraca do samych powiadomień — sygnalizacja nie może blokować demona.
pub fn notifier_for(mode: FeedbackMode) -> Arc<dyn Notifier> {
    let notify: Arc<dyn Notifier> = Arc::new(NotifySend::new());
    let beep = (mode != FeedbackMode::Notify).then(|| {
        crate::paths::state_dir()
            .ok_or_else(|| "brak katalogu stanu".to_string())
            .and_then(|d| {
                BeepNotifier::new(&d.join("dzwieki"), Player::from_env()).map_err(|e| e.to_string())
            })
    });
    let mut parts: Vec<Arc<dyn Notifier>> = match (mode, beep) {
        (FeedbackMode::Beep, Some(Ok(b))) => vec![Arc::new(b)],
        (FeedbackMode::Both, Some(Ok(b))) => vec![notify, Arc::new(b)],
        (_, Some(Err(e))) => {
            tracing::warn!("dźwięki niedostępne ({e}) — tylko powiadomienia");
            vec![notify]
        }
        _ => vec![notify],
    };
    if parts.len() == 1 {
        return parts.remove(0);
    }
    Arc::new(CompositeNotifier::new(parts))
}

/// Notifier testowy: zapamiętuje powiadomienia w kolejności.
#[derive(Debug, Clone, Default)]
pub struct MockNotifier {
    log: Arc<Mutex<Vec<Notification>>>,
}

impl MockNotifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Kopia wszystkich dotychczasowych powiadomień.
    pub fn all(&self) -> Vec<Notification> {
        self.log.lock().unwrap().clone()
    }
}

impl Notifier for MockNotifier {
    fn notify(&self, n: &Notification) {
        log_notification(n);
        self.log.lock().unwrap().push(n.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notify_send_args_transient_and_text_after_double_dash() {
        let a = NotifySend::args(&Notification::RecordingStarted { queued: 0 });
        assert!(a.contains(&"--hint=int:transient:1".to_string()));
        assert!(a.contains(&"--urgency=low".to_string()));
        let dd = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(a.len(), dd + 3);
        let a = NotifySend::args(&Notification::PasteFailed {
            error: "-n oops".into(),
            preview: "x".into(),
            saved: None,
        });
        assert!(!a.iter().any(|x| x.contains("transient")));
        assert!(a.contains(&"--urgency=critical".to_string()));
    }

    /// B8: treść z markupem jest escapowana, `--` nadal poprzedza tekst.
    #[test]
    fn notify_send_escapes_markup_in_summary_and_body() {
        let a = NotifySend::args(&Notification::PasteFailed {
            error: "a < b & c > d <b>x</b> zażółć gęślą".into(),
            preview: "<a href=\"x\">&amp;</a>".into(),
            saved: None,
        });
        let dd = a.iter().position(|x| x == "--").unwrap();
        let text = a[dd + 1..].join("\n");
        assert!(
            text.contains("a &lt; b &amp; c &gt; d &lt;b&gt;x&lt;/b&gt; zażółć gęślą"),
            "{text}"
        );
        assert!(
            text.contains("&lt;a href=\"x\"&gt;&amp;amp;&lt;/a&gt;"),
            "{text}"
        );
        assert!(!text.contains("<b>") && !text.contains("<a "), "{text}");
        assert_eq!(escape_markup("zwykły tekst ąę"), "zwykły tekst ąę");
    }

    #[test]
    fn missing_notify_send_is_not_an_error() {
        let n = NotifySend::with_program("/nonexistent/diktilo-notify-send");
        n.notify(&Notification::NothingRecognized);
        n.notify(&Notification::NothingRecognized);
        assert!(n.missing_logged.load(Ordering::Relaxed));
    }

    #[test]
    fn bodies_are_polish_and_mention_clipboard() {
        let b = Notification::ClipboardOnly {
            preview: "ala".into(),
            reason: Some("brak wtype".into()),
        }
        .body();
        assert!(b.contains("Ctrl+V") && b.contains("brak wtype"));
    }
}
