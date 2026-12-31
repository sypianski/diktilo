//! Desktop notifications for the daemon (TASK-43).
//!
//! [`NotifySend`] runs a `notify-send` subprocess (no libnotify/D-Bus in the process);
//! a missing tool = only a log entry, never an error. [`MockNotifier`] records notifications
//! for tests. The "no spam" rule: the daemon sends exactly one notification per state
//! change (start → processing → result/error); transient states carry the
//! `transient` hint so they do not clutter the notification history.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::beep::{ensure_sounds, Player, Sound};
use crate::hotkey::StopReason;
use crate::lang::tr;
use crate::media::MediaGate;

/// Notification urgency (`notify-send -u`).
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

/// A daemon state change visible to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notification {
    /// Recording started; `queued` = how many previous recordings are still being processed.
    RecordingStarted { queued: usize },
    /// Recording finished; transcription / enhancement / pasting in progress.
    Processing { reason: StopReason },
    /// Recording cancelled from the window: discarded, nothing reaches the text. Only a
    /// sound and a state event — no desktop notification (the user clicked it themselves).
    Cancelled,
    /// Text typed/pasted into the window (and in the clipboard). `llm_error` = the LLM enhancement failed,
    /// the text after the mechanical chain was pasted.
    Pasted {
        preview: String,
        tool: String,
        /// Whether the text also reached the clipboard (stock SteamOS has no clipboard tool).
        clipboard: bool,
        llm_error: Option<String>,
    },
    /// Text only in the clipboard. `reason: None` = `clipboard_only` mode (intended).
    ClipboardOnly {
        preview: String,
        reason: Option<String>,
        /// Typing was interrupted: the window may have a part of the text.
        partial: bool,
    },
    /// Recording empty or nothing recognised.
    NothingRecognized,
    /// New recording rejected — too many recordings are waiting to be processed.
    Rejected { queued: usize },
    /// Failed to start recording, or the tool died midway.
    AudioFailed { error: String },
    /// Transcription (realtime and batch) failed; `saved` = the saved WAV.
    TranscriptionFailed {
        error: String,
        saved: Option<PathBuf>,
    },
    /// Neither the clipboard nor pasting worked; `saved` = the file with the text.
    PasteFailed {
        error: String,
        preview: String,
        saved: Option<PathBuf>,
    },
    /// The global shortcut stopped working / failed to start.
    HotkeyFailed { error: String },
    /// In `remaining_secs` the recording will end because of the limit (`hotkey_max_total_secs`,
    /// TASK-70 AC2) — a warning sound, no state change.
    LimitApproaching { remaining_secs: u64 },
    /// Continuous buffer (TASK-70 AC1): segment `part - 1` went to recognition, recording
    /// continues without a gap as segment `part`. No sound and no state change.
    SegmentSplit { part: u32 },
    /// A segment of the continuous buffer was not recognised or not typed, and recording continues: no state change.
    /// `saved` = the file with the recording or the text (the clipboard will be overwritten by the next segment).
    SegmentFailed { error: String, saved: Option<PathBuf> },
}

impl Notification {
    pub fn summary(&self) -> String {
        let text = match self {
            Notification::RecordingStarted { .. } => tr("nagrywanie…", "recording…"),
            Notification::Processing { .. } => tr("przetwarzanie…", "processing…"),
            Notification::Cancelled => tr("nagranie anulowane", "recording cancelled"),
            Notification::Pasted { .. } => tr("wklejono", "text typed"),
            Notification::ClipboardOnly { reason: None, .. } => {
                tr("skopiowano do schowka", "copied to the clipboard")
            }
            Notification::ClipboardOnly { partial: true, .. } => {
                tr("wpisano tylko część tekstu", "only a part of the text was typed")
            }
            Notification::ClipboardOnly { .. } => tr("tekst jest w schowku", "the text is in the clipboard"),
            Notification::NothingRecognized => tr("nic nie rozpoznano", "nothing recognised"),
            Notification::Rejected { .. } => tr("nagranie odrzucone", "recording rejected"),
            Notification::AudioFailed { .. } => tr("błąd nagrywania", "recording error"),
            Notification::TranscriptionFailed { .. } => tr("błąd transkrypcji", "transcription error"),
            Notification::PasteFailed { .. } => tr("nie udało się wkleić", "the text could not be typed"),
            Notification::HotkeyFailed { .. } => tr("skrót nie działa", "the shortcut does not work"),
            Notification::LimitApproaching { .. } => tr("limit nagrania blisko", "recording limit is near"),
            Notification::SegmentSplit { .. } => tr("nagrywam dalej", "still recording"),
            Notification::SegmentFailed { .. } => {
                tr("część dyktanda nie została wpisana", "a part of the dictation was not typed")
            }
        };
        format!("Diktilo: {text}")
    }

    pub fn body(&self) -> String {
        match self {
            Notification::RecordingStarted { queued: 0 } => tr(
                "Mów. Puść skrót, aby zakończyć.",
                "Speak. Release the shortcut (or tap it again) to finish.",
            )
            .into(),
            Notification::RecordingStarted { queued } => tr(
                format!("Mów. Poprzednie nagrania w kolejce: {queued} — zostaną wklejone po kolei."),
                format!("Speak. Earlier recordings in the queue: {queued}; they will be typed in order."),
            ),
            Notification::Processing { reason } => match reason {
                StopReason::User => tr("Transkrypcja i poprawka tekstu.", "Transcribing the recording."),
                StopReason::Timeout => tr(
                    "Osiągnięto limit długości nagrania — przetwarzam to, co nagrane.",
                    "Recording length limit reached; processing what was recorded.",
                ),
                StopReason::ReleaseLost => tr(
                    "Nie wykryto puszczenia skrótu — przetwarzam to, co nagrane.",
                    "The release of the shortcut was not detected; processing what was recorded.",
                ),
            }
            .into(),
            Notification::Pasted {
                preview,
                tool,
                clipboard,
                llm_error,
            } => match (llm_error, clipboard) {
                (None, true) => tr(
                    format!("{preview}\n(wpisano przez {tool}; tekst jest też w schowku)"),
                    format!("{preview}\n(typed with {tool}; the text is also in the clipboard)"),
                ),
                (None, false) => tr(
                    format!("{preview}\n(wpisano przez {tool})"),
                    format!("{preview}\n(typed with {tool})"),
                ),
                (Some(e), _) => tr(
                    format!("{preview}\n(wpisano przez {tool}; bez poprawki LLM — {e})"),
                    format!("{preview}\n(typed with {tool}; without the LLM correction: {e})"),
                ),
            },
            Notification::ClipboardOnly {
                preview,
                partial: true,
                reason,
            } => {
                let r = reason.as_deref().unwrap_or("timeout");
                tr(
                    format!(
                        "{preview}\nWpisywanie przerwano ({r}); w oknie może być tylko początek tekstu. \
                         Całość jest w schowku: usuń wpisany fragment i wklej ręcznie, Ctrl+V."
                    ),
                    format!(
                        "{preview}\nTyping was interrupted ({r}); the window may have only the beginning of the text. \
                         All of it is in the clipboard: delete the typed part and paste it yourself, Ctrl+V."
                    ),
                )
            }
            Notification::ClipboardOnly {
                preview,
                reason: None,
                ..
            } => format!("{preview}\n{}", tr("Wklej ręcznie: Ctrl+V.", "Paste it yourself: Ctrl+V.")),
            Notification::ClipboardOnly {
                preview,
                reason: Some(r),
                ..
            } => tr(
                format!(
                    "{preview}\nNie udało się wpisać tekstu ({r}). Wklej ręcznie: Ctrl+V. \
                     Podpowiedź: zainstaluj wtype/ydotool (Wayland) lub xdotool (X11)."
                ),
                format!(
                    "{preview}\nThe text could not be typed ({r}). Paste it yourself: Ctrl+V. \
                     Hint: install wtype/ydotool (Wayland) or xdotool (X11)."
                ),
            ),
            Notification::Cancelled => tr(
                "Nagranie porzucone — nic nie wklejono.",
                "Recording dropped; nothing was typed.",
            )
            .into(),
            Notification::NothingRecognized => tr(
                "Nagranie było puste albo ciche — nic nie wklejono.",
                "The recording was empty or too quiet; nothing was typed.",
            )
            .into(),
            Notification::Rejected { queued } => tr(
                format!("W kolejce czeka już {queued} nagrań. Poczekaj, aż zostaną wklejone, i spróbuj ponownie."),
                format!("{queued} recordings are already waiting. Wait until they are typed and try again."),
            ),
            Notification::AudioFailed { error } => tr(
                format!(
                    "{error}\nPodpowiedź: sprawdź `pw-record --list-targets` / `audio_device` w configu \
                     albo uruchom `diktilo record-test`. Demon działa dalej."
                ),
                format!(
                    "{error}\nHint: check `pw-record --list-targets` / `audio_device` in the config, \
                     or run `diktilo record-test`. The service keeps running."
                ),
            ),
            Notification::TranscriptionFailed { error, saved } => {
                let mut s = format!(
                    "{error}\n{}",
                    tr(
                        "Podpowiedź: sprawdź sieć i serwer (`speaches_url`) albo silnik lokalny (`diktilo setup`).",
                        "Hint: check the network and the server (`speaches_url`) or the local engine (`diktilo setup`).",
                    )
                );
                if let Some(p) = saved {
                    s.push_str(&format!("\n{}: {}", tr("Nagranie zapisano", "Recording saved"), p.display()));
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
                    s.push_str(&format!("\n{}: {}", tr("Tekst zapisano", "Text saved"), p.display()));
                }
                s.push_str(tr(
                    "\nPodpowiedź: zainstaluj wl-clipboard (Wayland) lub xclip (X11).",
                    "\nHint: install wl-clipboard (Wayland) or xclip (X11).",
                ));
                s
            }
            Notification::HotkeyFailed { error } => error.clone(),
            Notification::LimitApproaching { remaining_secs } => tr(
                format!("Za {remaining_secs} s nagranie zakończy się z powodu limitu długości."),
                format!("The recording will end in {remaining_secs} s because of the length limit."),
            ),
            Notification::SegmentSplit { part } => tr(
                format!("Poprzedni odcinek idzie do rozpoznania; nagrywam odcinek {part}."),
                format!("The previous segment is being recognised; recording segment {part}."),
            ),
            Notification::SegmentFailed { error, saved } => {
                let mut s = format!("{error}\n{}", tr("Nagrywanie trwa dalej.", "Recording continues."));
                if let Some(p) = saved {
                    s.push_str(&format!("\n{}: {}", tr("Zapisano w pliku", "Saved to a file"), p.display()));
                }
                s
            }
        }
    }

    pub fn urgency(&self) -> Urgency {
        match self {
            Notification::RecordingStarted { .. }
            | Notification::Processing { .. }
            | Notification::Cancelled
            | Notification::SegmentSplit { .. } => Urgency::Low,
            Notification::LimitApproaching { .. } => Urgency::Normal,
            Notification::Pasted { .. }
            | Notification::ClipboardOnly { .. }
            | Notification::NothingRecognized
            | Notification::Rejected { .. } => Urgency::Normal,
            _ => Urgency::Critical,
        }
    }

    /// Transient state — does not go to the notification history.
    pub fn transient(&self) -> bool {
        matches!(
            self,
            Notification::RecordingStarted { .. }
                | Notification::Processing { .. }
                | Notification::Cancelled
                | Notification::LimitApproaching { .. }
                | Notification::SegmentSplit { .. }
        )
    }

    /// Whether this is an error notification (for logs).
    pub fn is_error(&self) -> bool {
        self.urgency() == Urgency::Critical
    }
}

/// Notification receiver. Must not block or fail (errors only in the log).
pub trait Notifier: Send + Sync + 'static {
    fn notify(&self, n: &Notification);
}

/// Notifications via the `notify-send` subprocess (package libnotify-bin / libnotify).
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

    /// `notify-send` arguments for a notification (testable without running it).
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

/// Escapes markup special characters: notification servers (KDE, libnotify) interpret
/// the body as a subset of HTML, so "a < b & c" or tags in an LLM reply would break the display.
/// `&` must come first, otherwise we would double the entities.
pub fn escape_markup(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl Notifier for NotifySend {
    fn notify(&self, n: &Notification) {
        log_notification(n);
        if matches!(n, Notification::Cancelled) {
            return; // cancellation was clicked by the user themselves — no popup
        }
        let spawned = Command::new(&self.program)
            .args(Self::args(n))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match spawned {
            Ok(mut child) => {
                // reap zombies without blocking the daemon loop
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

/// Details of an error for the journal. Unlike [`Notification::body`] it never contains the dictated text: the
/// journal is kept for a long time and users paste it into bug reports.
fn log_details(n: &Notification) -> String {
    match n {
        Notification::PasteFailed { error, saved, .. } => match saved {
            Some(p) => format!("{error}; {}", p.display()),
            None => error.clone(),
        },
        other => other.body(),
    }
}

fn log_notification(n: &Notification) {
    if n.is_error() {
        tracing::warn!(summary = %n.summary(), details = %log_details(n), "powiadomienie");
    } else {
        tracing::info!(summary = %n.summary(), "powiadomienie");
    }
}

/// Kind of daemon state signalling (`feedback` in config, TASK-50).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackMode {
    /// Desktop notifications (`notify-send`) — the previous behaviour.
    #[default]
    Notify,
    /// Sounds only (Steam Deck in Gaming mode).
    Beep,
    /// Notifications and sounds.
    Both,
}

/// How long we wait at most for the decision whether Diktilo paused the music, before playing the
/// start sound (`engage` runs a few `busctl`/`pactl` subprocesses).
const MUSIC_DECISION_WAIT: Duration = Duration::from_millis(250);

/// Sound cues instead of / alongside notifications. Mapping: `RecordingStarted` → start,
/// `Processing` → stop (from the limit: `limit`), `Cancelled` → cancel, `LimitApproaching` →
/// warning, `Pasted`/`ClipboardOnly` → done, errors (critical) and `NothingRecognized` →
/// error, `Rejected` and `SegmentSplit` → no sound. A missing player = a single warning in the
/// log, never an error.
///
/// When Diktilo paused the music (`pause_media`, [`MediaGate`]), the start, stop, cancel
/// and done sounds are skipped — the silence and the music returning signal this on their own; error, limit warning
/// and stop-from-limit always play. Start waits at most [`MUSIC_DECISION_WAIT`] for the `engage`
/// result, in a separate thread, so as not to hold up the daemon loop.
#[derive(Debug)]
pub struct BeepNotifier {
    sounds: Vec<(Sound, PathBuf)>,
    player: Player,
    missing_logged: Arc<AtomicBool>,
    gate: Arc<MediaGate>,
}

impl BeepNotifier {
    /// Generates sound files in `dir` (0700/0600) and uses the player from `player`; music is
    /// tracked by the process gate ([`MediaGate::global`]).
    pub fn new(dir: &std::path::Path, player: Player) -> std::io::Result<Self> {
        Self::with_gate(dir, player, MediaGate::global())
    }

    /// Like [`new`](Self::new), with an explicit music gate (tests).
    pub fn with_gate(
        dir: &std::path::Path,
        player: Player,
        gate: Arc<MediaGate>,
    ) -> std::io::Result<Self> {
        Ok(Self {
            sounds: ensure_sounds(dir)?,
            player,
            missing_logged: Arc::new(AtomicBool::new(false)),
            gate,
        })
    }

    /// Sound for a notification (`None` = silence).
    pub fn sound_for(n: &Notification) -> Option<Sound> {
        match n {
            Notification::RecordingStarted { .. } => Some(Sound::Start),
            Notification::Processing {
                reason: StopReason::Timeout,
            } => Some(Sound::Limit),
            Notification::Processing { .. } => Some(Sound::Stop),
            Notification::Cancelled => Some(Sound::Cancel),
            Notification::LimitApproaching { .. } => Some(Sound::Warn),
            Notification::SegmentSplit { .. } => None,
            Notification::ClipboardOnly { partial: true, .. } => Some(Sound::Error),
            Notification::Pasted { .. } | Notification::ClipboardOnly { .. } => Some(Sound::Done),
            Notification::Rejected { .. } => None,
            Notification::NothingRecognized => Some(Sound::Error),
            _ => Some(Sound::Error),
        }
    }
}

fn play_logged(player: &Player, path: &std::path::Path, missing_logged: &AtomicBool) {
    if let Err(e) = player.play(path) {
        if !missing_logged.swap(true, Ordering::Relaxed) {
            tracing::warn!("dźwięki wyłączone: {e}");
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
        if sound == Sound::Start && self.gate.enabled() {
            // music is paused by a separate media thread — wait for its result outside the daemon loop
            let (gate, player, path, missing) = (
                self.gate.clone(),
                self.player.clone(),
                path.clone(),
                self.missing_logged.clone(),
            );
            let spawned = std::thread::Builder::new()
                .name("diktilo-beep-start".into())
                .spawn(move || {
                    if gate.paused_after_engage(MUSIC_DECISION_WAIT) {
                        tracing::debug!("dźwięk startu pominięty: muzyka zatrzymana");
                    } else {
                        play_logged(&player, &path, &missing);
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!("dźwięk startu: nie udało się uruchomić wątku: {e}");
            }
            return;
        }
        if sound.music_signals() && self.gate.paused() {
            tracing::debug!(?sound, "dźwięk pominięty: muzyka zatrzymana");
            return;
        }
        play_logged(&self.player, path, &self.missing_logged);
    }
}

/// Passes each notification to all notifiers in turn.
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

/// Production notifier per `feedback`. When the sounds cannot be prepared (no
/// state directory / write), it falls back to notifications only — signalling must not block the daemon.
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

/// Test notifier: remembers notifications in order.
#[derive(Debug, Clone, Default)]
pub struct MockNotifier {
    log: Arc<Mutex<Vec<Notification>>>,
}

impl MockNotifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Copy of all notifications so far.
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

    /// B8: content with markup is escaped, `--` still precedes the text.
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
            partial: false,
        }
        .body();
        assert!(b.contains("Ctrl+V") && b.contains("brak wtype"));
        let n = Notification::ClipboardOnly {
            preview: "ala".into(),
            reason: Some("timeout".into()),
            partial: true,
        };
        assert!(n.summary().contains("część") && n.body().contains("Całość jest w schowku"));
    }
}
