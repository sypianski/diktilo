//! Backend for the `org.freedesktop.portal.GlobalShortcuts` portal (xdg-desktop-portal; KDE
//! Plasma ≥ 5.27) via `zbus` — pure Rust, no libdbus.
//!
//! Protocol (portal specification):
//! 1. `CreateSession(a{sv} options)` with `handle_token` and `session_handle_token` → the path of
//!    the `Request` object. The reply comes as the signal `org.freedesktop.portal.Request.Response
//!    (u response, a{sv} results)` on the path
//!    `/org/freedesktop/portal/desktop/request/SENDER/TOKEN` (SENDER = the unique connection name
//!    without `:` and with `.`→`_`) — we subscribe to it BEFORE the call so as not to
//!    miss a fast reply. `results["session_handle"]` (s or o).
//! 2. `BindShortcuts(o session_handle, a(sa{sv}) shortcuts, s parent_window, a{sv} options)`
//!    — the shortcut `diktilo-ptt` with `description` and `preferred_trigger` (XDG shortcuts format).
//!    KDE may show a confirmation window; the final assignment is chosen by the user.
//! 3. Signals `Activated` / `Deactivated (o session_handle, s shortcut_id, t timestamp,
//!    a{sv} options)` → `Pressed` / `Released`.
//!
//! The session lives as long as the D-Bus connection (held in the forwarding task).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use futures_util::{Stream, StreamExt};
use tokio::sync::mpsc;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Message, Proxy};

use super::spec::HotkeySpec;
use super::{BoxFuture, HotkeyBackend, HotkeyEvent, HotkeyStream};
use crate::error::{Error, Result};

pub const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const GLOBAL_SHORTCUTS_IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
pub const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
pub const SESSION_IFACE: &str = "org.freedesktop.portal.Session";
/// Shortcut identifier within the portal session.
pub const SHORTCUT_ID: &str = "diktilo-ptt";
/// The app-id registered with the portal — it must match the file name `diktilo.desktop`
/// (installed by `scripts/install-deck.sh`). xdg-desktop-portal-kde stores
/// shortcuts per app-id; without registration a process outside the sandbox has no identity.
pub const APP_ID: &str = "diktilo";
/// Registration interface for apps outside the sandbox (xdg-desktop-portal ≥ 1.19).
pub const REGISTRY_IFACE: &str = "org.freedesktop.host.portal.Registry";

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const CREATE_SESSION_TIMEOUT: Duration = Duration::from_secs(30);
/// BindShortcuts may wait for the user's decision in a dialog window.
const BIND_TIMEOUT: Duration = Duration::from_secs(300);

fn portal_err(msg: impl std::fmt::Display) -> Error {
    Error::Io(std::io::Error::other(format!(
        "portal GlobalShortcuts: {msg}"
    )))
}

/// A unique token (only `[A-Za-z0-9_]` allowed).
pub fn new_token(kind: &str) -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    format!(
        "diktilo_{kind}_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Path of the `Request` object for a given unique connection name (e.g. `:1.42`) and token.
pub fn request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{PORTAL_PATH}/request/{sender}/{token}")
}

/// Arguments of `Registry.Register(s app_id, a{sv} options)`.
pub fn registry_register_args() -> (&'static str, HashMap<&'static str, Value<'static>>) {
    (APP_ID, HashMap::new())
}

/// Checks the `BindShortcuts` reply: it must contain our shortcut. Missing = `Err`
/// (e.g. a portal without an app-id returned an empty list), so that `auto` can fall back to evdev
/// instead of leaving a dead F9. `Ok` carries the trigger description (if the portal provided it).
pub fn require_bound(results: &HashMap<String, OwnedValue>) -> Result<Option<String>> {
    let bound = bound_shortcuts(results);
    match bound.into_iter().find(|(id, _)| id == SHORTCUT_ID) {
        Some((_, trigger)) => Ok(trigger),
        None => Err(portal_err(format!(
            "{SHORTCUT_ID} nie został przypisany (portal zwrócił pustą listę — brak app-id \
             `{APP_ID}` / okno przypisania odrzucone?)"
        ))),
    }
}

/// Options of `CreateSession`.
pub fn create_session_options<'a>(
    handle_token: &'a str,
    session_token: &'a str,
) -> HashMap<&'static str, Value<'a>> {
    HashMap::from([
        ("handle_token", Value::from(handle_token)),
        ("session_handle_token", Value::from(session_token)),
    ])
}

/// List of shortcuts for `BindShortcuts`: `a(sa{sv})`.
pub fn shortcuts_arg(
    spec: &HotkeySpec,
) -> Vec<(&'static str, HashMap<&'static str, Value<'static>>)> {
    vec![(
        SHORTCUT_ID,
        HashMap::from([
            (
                "description",
                Value::from(format!("Diktilo: nagrywanie ({spec})")),
            ),
            ("preferred_trigger", Value::from(spec.xdg_trigger())),
        ]),
    )]
}

/// Interprets `Response`: code 0 = success, 1 = cancelled by the user, 2 = other error.
pub fn check_response(
    method: &str,
    code: u32,
    results: HashMap<String, OwnedValue>,
) -> Result<HashMap<String, OwnedValue>> {
    match code {
        0 => Ok(results),
        1 => Err(portal_err(format!("{method}: anulowane przez użytkownika"))),
        c => Err(portal_err(format!("{method}: błąd portalu (response={c})"))),
    }
}

/// `results["session_handle"]` — older portals give `s`, newer ones `o`.
pub fn session_handle_from(results: &HashMap<String, OwnedValue>) -> Result<String> {
    match results.get("session_handle").map(|v| &**v) {
        Some(Value::Str(s)) => Ok(s.to_string()),
        Some(Value::ObjectPath(p)) => Ok(p.to_string()),
        Some(other) => Err(portal_err(format!(
            "session_handle ma typ {}",
            other.value_signature()
        ))),
        None => Err(portal_err("brak session_handle w odpowiedzi CreateSession")),
    }
}

/// Shortcut identifiers from `results["shortcuts"]` (`a(sa{sv})`) of the BindShortcuts reply,
/// together with `trigger_description`, if present.
pub fn bound_shortcuts(results: &HashMap<String, OwnedValue>) -> Vec<(String, Option<String>)> {
    let Some(Value::Array(arr)) = results.get("shortcuts").map(|v| &**v) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let item = match item {
                Value::Value(inner) => inner.as_ref(),
                v => v,
            };
            let Value::Structure(s) = item else {
                return None;
            };
            let fields = s.fields();
            let Some(Value::Str(id)) = fields.first() else {
                return None;
            };
            let trigger = match fields.get(1) {
                Some(Value::Dict(d)) => {
                    d.get::<&str, String>(&"trigger_description").ok().flatten()
                }
                _ => None,
            };
            Some((id.to_string(), trigger))
        })
        .collect()
}

/// Maps a signal (`Activated`/`Deactivated`) to an event, if it concerns our session and shortcut.
pub fn signal_to_event(
    member: &str,
    session: &str,
    our_session: &str,
    shortcut_id: &str,
) -> Option<HotkeyEvent> {
    if session != our_session || shortcut_id != SHORTCUT_ID {
        return None;
    }
    match member {
        "Activated" => Some(HotkeyEvent::Pressed),
        "Deactivated" => Some(HotkeyEvent::Released),
        _ => None,
    }
}

async fn shortcuts_proxy(conn: &Connection) -> zbus::Result<Proxy<'static>> {
    zbus::proxy::Builder::new(conn)
        .destination(PORTAL_DEST)?
        .path(PORTAL_PATH)?
        .interface(GLOBAL_SHORTCUTS_IFACE)?
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

/// Calls `Registry.Register(APP_ID)`. The error is ignored: older portals do not have
/// this interface, and with an already registered app-id (e.g. a process from a systemd unit) the portal
/// also returns an error. It must happen before the first other portal call.
async fn register_app_id(conn: &Connection) {
    let (id, opts) = registry_register_args();
    let res = conn
        .call_method(
            Some(PORTAL_DEST),
            PORTAL_PATH,
            Some(REGISTRY_IFACE),
            "Register",
            &(id, opts),
        )
        .await;
    match res {
        Ok(_) => tracing::debug!(app_id = id, "portal: zarejestrowano app-id"),
        Err(e) => tracing::debug!(%e, "portal: Registry.Register nieudane (ignoruję)"),
    }
}

/// A portal session with an assigned shortcut and subscribed signals.
struct Established {
    session: String,
    activated: zbus::proxy::SignalStream<'static>,
    deactivated: zbus::proxy::SignalStream<'static>,
    /// `Session.Closed`: the portal ended the session (also when the user removed the shortcut).
    closed: zbus::proxy::SignalStream<'static>,
    /// The portal's bus name changed its owner: it crashed or was restarted, and the session went with it.
    owner: zbus::proxy::OwnerChangedStream<'static>,
}

/// Forwards the shortcut signals as [`HotkeyEvent`]s until the receiver disappears or the shortcut session is lost
/// (`closed` or `owner` yields anything, or a stream ends). Returning drops `tx`: the daemon then finishes the recording
/// in progress, reports that the shortcut does not work and exits, and systemd starts it again with a new session.
/// Without this it would wait forever for a shortcut that nobody sends.
async fn forward_signals(
    mut activated: impl Stream<Item = Message> + Unpin,
    mut deactivated: impl Stream<Item = Message> + Unpin,
    closed: impl Stream,
    owner: impl Stream,
    session: &str,
    tx: mpsc::Sender<HotkeyEvent>,
) {
    let mut closed = std::pin::pin!(closed);
    let mut owner = std::pin::pin!(owner);
    loop {
        let (member, msg) = tokio::select! {
            biased;
            m = activated.next() => ("Activated", m),
            m = deactivated.next() => ("Deactivated", m),
            _ = closed.next() => {
                tracing::error!("portal: sesja skrótu została zamknięta");
                return;
            }
            _ = owner.next() => {
                tracing::error!("portal: xdg-desktop-portal zniknął albo wystartował ponownie, sesja skrótu przepadła");
                return;
            }
        };
        let Some(msg) = msg else {
            tracing::error!("portal: koniec sygnałów (połączenie z D-Bus zerwane)");
            return;
        };
        type Sig = (OwnedObjectPath, String, u64, HashMap<String, OwnedValue>);
        let Ok((sess, id, _ts, _)) = msg.body().deserialize::<Sig>() else {
            tracing::warn!(member, "portal: niepoprawne ciało sygnału");
            continue;
        };
        if let Some(ev) = signal_to_event(member, sess.as_str(), session, &id) {
            if tx.send(ev).await.is_err() {
                return;
            }
        }
    }
}

pub struct PortalBackend {
    conn: Connection,
    version: u32,
    established: Option<Established>,
}

impl PortalBackend {
        /// Connects to the session bus and checks whether the portal exposes GlobalShortcuts.
    pub async fn probe() -> Result<Self> {
        let fut = async {
            let conn = Connection::session()
                .await
                .map_err(|e| portal_err(format!("brak sesyjnej szyny D-Bus: {e}")))?;
            register_app_id(&conn).await;
            let proxy = shortcuts_proxy(&conn).await.map_err(portal_err)?;
            let version: u32 = proxy.get_property("version").await.map_err(|e| {
                portal_err(format!(
                    "interfejs niedostępny (xdg-desktop-portal / backend KDE?): {e}"
                ))
            })?;
            Ok(Self {
                conn,
                version,
                established: None,
            })
        };
        tokio::time::timeout(PROBE_TIMEOUT, fut)
            .await
            .map_err(|_| {
                portal_err("timeout sondowania (szyna D-Bus lub xdg-desktop-portal nie odpowiada)")
            })?
    }

    pub fn version(&self) -> u32 {
        self.version
    }

        /// Calls a portal method that returns a `Request` and waits for its `Response`.
    async fn request<B>(
        &self,
        proxy: &Proxy<'_>,
        method: &str,
        token: &str,
        body: &B,
        timeout: Duration,
    ) -> Result<HashMap<String, OwnedValue>>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let unique = self
            .conn
            .unique_name()
            .ok_or_else(|| portal_err("połączenie bez unikalnej nazwy"))?
            .to_string();
        let expected = request_path(&unique, token);
        let req = zbus::proxy::Builder::<Proxy>::new(&self.conn)
            .destination(PORTAL_DEST)
            .and_then(|b| b.path(expected.clone()))
            .and_then(|b| b.interface(REQUEST_IFACE))
            .map_err(portal_err)?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(portal_err)?;
        let mut responses = req.receive_signal("Response").await.map_err(portal_err)?;
        let handle: OwnedObjectPath = proxy
            .call(method, body)
            .await
            .map_err(|e| portal_err(format!("{method}: {e}")))?;
        if handle.as_str() != expected {
                        // Very old portals (<0.9) did not respect handle_token.
            tracing::warn!(%handle, %expected, "portal: nieoczekiwana ścieżka Request");
        }
        let msg = tokio::time::timeout(timeout, responses.next())
            .await
            .map_err(|_| portal_err(format!("{method}: brak odpowiedzi w {timeout:?}")))?
            .ok_or_else(|| portal_err(format!("{method}: strumień odpowiedzi zamknięty")))?;
        let (code, results): (u32, HashMap<String, OwnedValue>) =
            msg.body().deserialize().map_err(portal_err)?;
        check_response(method, code, results)
    }
}

impl PortalBackend {
        /// CreateSession + BindShortcuts. `Err` also when the portal did not assign our
        /// shortcut — called from `select_backend`, so that `auto` can fall back to evdev.
    pub async fn establish(&mut self, spec: &HotkeySpec) -> Result<()> {
        let proxy = shortcuts_proxy(&self.conn).await.map_err(portal_err)?;
        let activated = proxy
            .receive_signal("Activated")
            .await
            .map_err(portal_err)?;
        let deactivated = proxy
            .receive_signal("Deactivated")
            .await
            .map_err(portal_err)?;

        let token = new_token("s");
        let session_token = new_token("session");
        let opts = create_session_options(&token, &session_token);
        let res = self
            .request(
                &proxy,
                "CreateSession",
                &token,
                &(opts,),
                CREATE_SESSION_TIMEOUT,
            )
            .await?;
        let session = session_handle_from(&res)?;
        let session_path = ObjectPath::try_from(session.as_str()).map_err(portal_err)?;
        let closed = zbus::proxy::Builder::<Proxy>::new(&self.conn)
            .destination(PORTAL_DEST)
            .and_then(|b| b.path(session.clone()))
            .and_then(|b| b.interface(SESSION_IFACE))
            .map_err(portal_err)?
            .cache_properties(CacheProperties::No)
            .build()
            .await
            .map_err(portal_err)?
            .receive_signal("Closed")
            .await
            .map_err(portal_err)?;
        let owner = proxy.receive_owner_changed().await.map_err(portal_err)?;

        let token = new_token("b");
        let opts = HashMap::from([("handle_token", Value::from(token.as_str()))]);
        let body = (session_path, shortcuts_arg(spec), "", opts);
        let res = self
            .request(&proxy, "BindShortcuts", &token, &body, BIND_TIMEOUT)
            .await?;
        let trigger = require_bound(&res)?;
        tracing::info!(
            trigger = trigger.as_deref().unwrap_or("?"),
            "portal: skrót przypisany"
        );
        self.established = Some(Established {
            session,
            activated,
            deactivated,
            closed,
            owner,
        });
        Ok(())
    }
}

impl HotkeyBackend for PortalBackend {
    fn name(&self) -> &'static str {
        "portal"
    }

    fn start(mut self: Box<Self>, spec: HotkeySpec) -> BoxFuture<'static, Result<HotkeyStream>> {
        Box::pin(async move {
            if self.established.is_none() {
                self.establish(&spec).await?;
            }
            let Some(Established {
                session,
                activated,
                deactivated,
                closed,
                owner,
            }) = self.established.take()
            else {
                return Err(portal_err("brak sesji po establish"));
            };

            let (tx, rx) = mpsc::channel(64);
            let conn = self.conn.clone();
            let task = tokio::spawn(async move {
                let _conn = conn; // the portal session lives with the connection
                forward_signals(activated, deactivated, closed, owner, &session, tx).await;
            });
            Ok(HotkeyStream::new(rx, task))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::stream;

    const SESSION: &str = "/org/freedesktop/portal/desktop/session/1_42/s";

    fn signal(member: &'static str) -> Message {
        let opts: HashMap<&str, Value> = HashMap::new();
        Message::signal(PORTAL_PATH, GLOBAL_SHORTCUTS_IFACE, member)
            .unwrap()
            .build(&(ObjectPath::try_from(SESSION).unwrap(), SHORTCUT_ID, 0u64, opts))
            .unwrap()
    }

    /// Events delivered before the stream closed; fails when it stays open.
    async fn events(closed: impl Stream, owner: impl Stream) -> Vec<HotkeyEvent> {
        let (tx, mut rx) = mpsc::channel(8);
        let pressed = stream::iter([signal("Activated")]).chain(stream::pending());
        let run = forward_signals(pressed, stream::pending(), closed, owner, SESSION, tx);
        tokio::time::timeout(Duration::from_secs(5), run).await.expect("utrata sesji kończy strumień");
        let mut out = Vec::new();
        while let Some(ev) = rx.recv().await {
            out.push(ev);
        }
        out
    }

    /// TASK-106: a session closed by the portal and a restart of the portal end the event stream.
    #[tokio::test]
    async fn lost_session_closes_the_event_stream() {
        assert_eq!(events(stream::iter([()]), stream::pending::<()>()).await, [HotkeyEvent::Pressed]);
        assert_eq!(events(stream::pending::<()>(), stream::iter([()])).await, [HotkeyEvent::Pressed]);
    }
}
