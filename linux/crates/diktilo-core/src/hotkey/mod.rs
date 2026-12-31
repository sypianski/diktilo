//! Global push-to-talk shortcut — TASK-41.
//!
//! - [`spec`]: parser of `config.hotkey` → evdev codes + the portal's `preferred_trigger`.
//! - [`machine`]: pure state machine (PTT/Toggle, repeats, debounce, timeout).
//! - [`label`]: shortcut label for the UI depending on the backend (gamepad → gamepad buttons, TASK-65.3).
//! - Backends ([`HotkeyBackend`]): [`portal`] (`org.freedesktop.portal.GlobalShortcuts`,
//!   zbus), [`evdev`] (raw `/dev/input/event*`), [`pad`] (DualSense evdev + Deck
//!   controller hidraw, only explicitly `hotkey_backend = "pad"`, TASK-49); [`MockHotkey`] for tests.
//! - [`select_backend`]: runtime selection — portal when there is a D-Bus session and the interface;
//!   otherwise evdev; otherwise an error with diagnostics of both attempts.
//!
//! Usage: `select_backend(pref, &spec).await?.start(spec).await?` → [`HotkeyStream`]
//! (`recv().await`), then `machine::run(rx, PttMachine::new(cfg), clock, actions_tx)`.

pub mod evdev;
pub mod label;
pub mod machine;
pub mod pad;
pub mod portal;
pub mod spec;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::error::{Error, Result};

pub use machine::{HotkeyMode, PttAction, PttConfig, PttMachine, Segments, StopReason};
pub use spec::{HotkeySpec, Modifiers};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Raw shortcut event from the backend (repeats are filtered only by [`PttMachine`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    Pressed,
    Released,
    /// Toggle recording (start ↔ stop) regardless of `hotkey_mode` and without involving the key state.
    /// Sent by the gamepad for combinations in "toggle" mode (TASK-88, PC-006: View + ≡ on the Deck), while
    /// the remaining shortcuts stay on hold (only from `przyciski.json`: mode `trzymaj`, i.e. "hold"). The machine knows the true recording state,
    /// so after a timeout or an external stop the next `Tap` starts immediately.
    Tap,
}

/// Source of shortcut events. `start` registers the shortcut and returns an event stream; the backend
/// (threads, D-Bus connection) lives as long as the [`HotkeyStream`].
pub trait HotkeyBackend: Send {
    fn name(&self) -> &'static str;
    fn start(self: Box<Self>, spec: HotkeySpec) -> BoxFuture<'static, Result<HotkeyStream>>;
}

/// Aborts the backend task when dropped.
#[derive(Debug, Default)]
pub struct TaskGuard(Option<JoinHandle<()>>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            t.abort();
        }
    }
}

/// Shortcut event stream.
#[derive(Debug)]
pub struct HotkeyStream {
    rx: mpsc::Receiver<HotkeyEvent>,
    guard: TaskGuard,
}

impl HotkeyStream {
    pub fn new(rx: mpsc::Receiver<HotkeyEvent>, task: JoinHandle<()>) -> Self {
        Self {
            rx,
            guard: TaskGuard(Some(task)),
        }
    }

    /// `None` = the backend has finished (e.g. keyboard disconnected, bus broken).
    pub async fn recv(&mut self) -> Option<HotkeyEvent> {
        self.rx.recv().await
    }

    /// Channel to [`machine::run`] + a guard that must be kept alive.
    pub fn into_parts(self) -> (mpsc::Receiver<HotkeyEvent>, TaskGuard) {
        (self.rx, self.guard)
    }
}

/// Test backend: events injected through [`MockInjector`].
pub struct MockHotkey {
    rx: mpsc::Receiver<HotkeyEvent>,
    registered: Arc<Mutex<Option<HotkeySpec>>>,
}

#[derive(Debug, Clone)]
pub struct MockInjector {
    tx: mpsc::Sender<HotkeyEvent>,
    registered: Arc<Mutex<Option<HotkeySpec>>>,
}

impl MockHotkey {
    pub fn new() -> (Self, MockInjector) {
        let (tx, rx) = mpsc::channel(256);
        let registered = Arc::new(Mutex::new(None));
        (
            Self {
                rx,
                registered: registered.clone(),
            },
            MockInjector { tx, registered },
        )
    }
}

impl MockInjector {
    pub async fn send(&self, ev: HotkeyEvent) {
        let _ = self.tx.send(ev).await;
    }
    pub async fn press(&self) {
        self.send(HotkeyEvent::Pressed).await
    }
    pub async fn release(&self) {
        self.send(HotkeyEvent::Released).await
    }
    /// Shortcut passed to `start` (registration check).
    pub fn registered(&self) -> Option<HotkeySpec> {
        self.registered.lock().unwrap().clone()
    }
}

impl HotkeyBackend for MockHotkey {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn start(self: Box<Self>, spec: HotkeySpec) -> BoxFuture<'static, Result<HotkeyStream>> {
        Box::pin(async move {
            *self.registered.lock().unwrap() = Some(spec);
            let (tx, rx) = mpsc::channel(256);
            let mut src = self.rx;
            let task = tokio::spawn(async move {
                while let Some(ev) = src.recv().await {
                    if tx.send(ev).await.is_err() {
                        return;
                    }
                }
            });
            Ok(HotkeyStream::new(rx, task))
        })
    }
}

/// Backend preference (`config.hotkey_backend`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendPreference {
    #[default]
    Auto,
    Portal,
    Evdev,
    /// Gamepad (DualSense / Deck controller) — only explicitly; `auto` does not pick it (TASK-49).
    Pad,
}

/// Runtime backend selection. `Auto`: portal → evdev; the error contains the failure reason of each attempt.
///
/// The portal attempt covers the whole handshake (probe + CreateSession + BindShortcuts), not just
/// checking the interface version: a portal that did not bind the shortcut (e.g. KDE without an app-id)
/// is "non-working" and in `Auto` mode falls back to evdev.
pub async fn select_backend(
    pref: BackendPreference,
    spec: &HotkeySpec,
) -> Result<Box<dyn HotkeyBackend>> {
    select_backend_pad(pref, spec, pad::PadOptions::default()).await
}

/// Like [`select_backend`], with the gamepad settings from the config (`hotkey_mode`,
/// `pad_buttons_file`) — this version is used by the daemon.
pub async fn select_backend_for(
    cfg: &crate::config::Config,
    spec: &HotkeySpec,
) -> Result<Box<dyn HotkeyBackend>> {
    select_backend_pad(cfg.hotkey_backend, spec, pad::PadOptions::from_config(cfg)).await
}

async fn select_backend_pad(
    pref: BackendPreference,
    spec: &HotkeySpec,
    pad_opts: pad::PadOptions,
) -> Result<Box<dyn HotkeyBackend>> {
    if pref == BackendPreference::Pad {
        let b = pad::PadBackend::probe(pad_opts)?;
        tracing::info!(devices = ?b.devices().iter().map(|d| d.label()).collect::<Vec<_>>(), "hotkey: backend pad");
        return Ok(Box::new(b));
    }
    select_backend_with(
        pref,
        || async {
            let mut p = portal::PortalBackend::probe().await?;
            tracing::info!(
                version = p.version(),
                "hotkey: portal GlobalShortcuts dostępny"
            );
            p.establish(spec).await?;
            Ok(Box::new(p) as Box<dyn HotkeyBackend>)
        },
        || {
            let b = evdev::EvdevBackend::probe(spec)?;
            tracing::info!(devices = ?b.devices(), "hotkey: backend evdev");
            Ok(Box::new(b) as Box<dyn HotkeyBackend>)
        },
    )
    .await
}

/// Selection logic with injected backend attempts (testable without D-Bus and /dev/input).
pub async fn select_backend_with<PF, P, E>(
    pref: BackendPreference,
    portal: P,
    evdev: E,
) -> Result<Box<dyn HotkeyBackend>>
where
    PF: Future<Output = Result<Box<dyn HotkeyBackend>>>,
    P: FnOnce() -> PF,
    E: FnOnce() -> Result<Box<dyn HotkeyBackend>>,
{
    let mut reasons = Vec::new();
    if matches!(pref, BackendPreference::Auto | BackendPreference::Portal) {
        match portal().await {
            Ok(b) => return Ok(b),
            Err(e) => {
                tracing::debug!(%e, "hotkey: portal niedostępny");
                reasons.push(format!("portal: {e}"));
            }
        }
    }
    if matches!(pref, BackendPreference::Auto | BackendPreference::Evdev) {
        match evdev() {
            Ok(b) => return Ok(b),
            Err(e) => reasons.push(format!("evdev: {e}")),
        }
    }
    Err(Error::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        format!(
            "brak działającego backendu skrótu ({pref:?}):\n  - {}",
            reasons.join("\n  - ")
        ),
    )))
}
