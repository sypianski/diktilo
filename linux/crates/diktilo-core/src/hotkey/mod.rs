//! Globalny skrót push-to-talk — TASK-41.
//!
//! - [`spec`]: parser `config.hotkey` → kody evdev + `preferred_trigger` portalu.
//! - [`machine`]: czysta maszyna stanów (PTT/Toggle, powtórzenia, debounce, timeout).
//! - [`label`]: etykieta skrótu dla UI zależna od backendu (pad → przyciski pada, TASK-65.3).
//! - Backendy ([`HotkeyBackend`]): [`portal`] (`org.freedesktop.portal.GlobalShortcuts`,
//!   zbus), [`evdev`] (surowe `/dev/input/event*`), [`pad`] (DualSense evdev + kontroler
//!   Decka hidraw, tylko jawnie `hotkey_backend = "pad"`, TASK-49); [`MockHotkey`] do testów.
//! - [`select_backend`]: wybór w runtime — portal, gdy jest sesja D-Bus i interfejs;
//!   inaczej evdev; inaczej błąd z diagnostyką obu prób.
//!
//! Użycie: `select_backend(pref, &spec).await?.start(spec).await?` → [`HotkeyStream`]
//! (`recv().await`), a dalej `machine::run(rx, PttMachine::new(cfg), clock, actions_tx)`.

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

/// Surowe zdarzenie skrótu z backendu (powtórzenia filtruje dopiero [`PttMachine`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyEvent {
    Pressed,
    Released,
    /// Przełącz nagrywanie (start ↔ stop) niezależnie od `hotkey_mode` i bez udziału stanu klawisza.
    /// Wysyła je pad dla kombinacji w trybie „przełącznik” (TASK-88, PC-006: View + ≡ na Decku), gdy
    /// reszta skrótów zostaje na przytrzymaniu (tylko z `przyciski.json`: tryb `trzymaj`). Maszyna zna prawdziwy stan nagrania,
    /// więc po timeoucie albo zatrzymaniu z zewnątrz kolejne `Tap` od razu startuje.
    Tap,
}

/// Źródło zdarzeń skrótu. `start` rejestruje skrót i zwraca strumień zdarzeń; backend
/// (wątki, połączenie D-Bus) żyje tak długo jak [`HotkeyStream`].
pub trait HotkeyBackend: Send {
    fn name(&self) -> &'static str;
    fn start(self: Box<Self>, spec: HotkeySpec) -> BoxFuture<'static, Result<HotkeyStream>>;
}

/// Przerywa task backendu przy porzuceniu.
#[derive(Debug, Default)]
pub struct TaskGuard(Option<JoinHandle<()>>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            t.abort();
        }
    }
}

/// Strumień zdarzeń skrótu.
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

    /// `None` = backend się zakończył (np. odłączona klawiatura, zerwana szyna).
    pub async fn recv(&mut self) -> Option<HotkeyEvent> {
        self.rx.recv().await
    }

    /// Kanał do [`machine::run`] + strażnik, którego trzeba trzymać przy życiu.
    pub fn into_parts(self) -> (mpsc::Receiver<HotkeyEvent>, TaskGuard) {
        (self.rx, self.guard)
    }
}

/// Backend testowy: zdarzenia wstrzykiwane przez [`MockInjector`].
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
    /// Skrót przekazany do `start` (sprawdzenie rejestracji).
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

/// Preferencja backendu (`config.hotkey_backend`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendPreference {
    #[default]
    Auto,
    Portal,
    Evdev,
    /// Pad (DualSense / kontroler Decka) — tylko jawnie; `auto` go nie wybiera (TASK-49).
    Pad,
}

/// Wybór backendu w runtime. `Auto`: portal → evdev; błąd zawiera powód porażki każdej próby.
///
/// Próba portalu obejmuje cały handshake (probe + CreateSession + BindShortcuts), nie samo
/// sprawdzenie wersji interfejsu: portal, który nie przypisał skrótu (np. KDE bez app-id),
/// jest „niedziałający” i w trybie `Auto` następuje spadek na evdev.
pub async fn select_backend(
    pref: BackendPreference,
    spec: &HotkeySpec,
) -> Result<Box<dyn HotkeyBackend>> {
    select_backend_pad(pref, spec, pad::PadOptions::default()).await
}

/// Jak [`select_backend`], z ustawieniami pada z configu (`hotkey_mode`,
/// `pad_buttons_file`) — tej wersji używa demon.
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

/// Logika wyboru z wstrzykiwanymi próbami backendów (testowalna bez D-Bus i /dev/input).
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
