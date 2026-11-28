//! Backend portalu `org.freedesktop.portal.GlobalShortcuts` (xdg-desktop-portal; KDE
//! Plasma ≥ 5.27) przez `zbus` — czysty Rust, bez libdbus.
//!
//! Protokół (specyfikacja portalu):
//! 1. `CreateSession(a{sv} options)` z `handle_token` i `session_handle_token` → ścieżka
//!    obiektu `Request`. Odpowiedź przychodzi sygnałem `org.freedesktop.portal.Request.Response
//!    (u response, a{sv} results)` na ścieżce
//!    `/org/freedesktop/portal/desktop/request/SENDER/TOKEN` (SENDER = unikalna nazwa
//!    połączenia bez `:` i z `.`→`_`) — subskrybujemy ją PRZED wywołaniem, żeby nie
//!    zgubić szybkiej odpowiedzi. `results["session_handle"]` (s lub o).
//! 2. `BindShortcuts(o session_handle, a(sa{sv}) shortcuts, s parent_window, a{sv} options)`
//!    — skrót `diktilo-ptt` z `description` i `preferred_trigger` (format XDG shortcuts).
//!    KDE może pokazać okno potwierdzenia; ostateczne przypisanie wybiera użytkownik.
//! 3. Sygnały `Activated` / `Deactivated (o session_handle, s shortcut_id, t timestamp,
//!    a{sv} options)` → `Pressed` / `Released`.
//!
//! Sesja żyje tak długo, jak połączenie D-Bus (trzymane w tasku przekazującym).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use tokio::sync::mpsc;
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

use super::spec::HotkeySpec;
use super::{BoxFuture, HotkeyBackend, HotkeyEvent, HotkeyStream};
use crate::error::{Error, Result};

pub const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const GLOBAL_SHORTCUTS_IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
pub const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
/// Identyfikator skrótu w sesji portalu.
pub const SHORTCUT_ID: &str = "diktilo-ptt";
/// app-id rejestrowany w portalu — musi zgadzać się z nazwą pliku `diktilo.desktop`
/// (instalowanego przez `scripts/install-deck.sh`). xdg-desktop-portal-kde zapisuje
/// skróty per app-id; bez rejestracji proces spoza sandboxa nie ma tożsamości.
pub const APP_ID: &str = "diktilo";
/// Interfejs rejestracji aplikacji spoza sandboxa (xdg-desktop-portal ≥ 1.19).
pub const REGISTRY_IFACE: &str = "org.freedesktop.host.portal.Registry";

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const CREATE_SESSION_TIMEOUT: Duration = Duration::from_secs(30);
/// BindShortcuts może czekać na decyzję użytkownika w oknie dialogowym.
const BIND_TIMEOUT: Duration = Duration::from_secs(300);

fn portal_err(msg: impl std::fmt::Display) -> Error {
    Error::Io(std::io::Error::other(format!(
        "portal GlobalShortcuts: {msg}"
    )))
}

/// Unikalny token (dozwolone tylko `[A-Za-z0-9_]`).
pub fn new_token(kind: &str) -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    format!(
        "diktilo_{kind}_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// Ścieżka obiektu `Request` dla danej unikalnej nazwy połączenia (np. `:1.42`) i tokenu.
pub fn request_path(unique_name: &str, token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{PORTAL_PATH}/request/{sender}/{token}")
}

/// Argumenty `Registry.Register(s app_id, a{sv} options)`.
pub fn registry_register_args() -> (&'static str, HashMap<&'static str, Value<'static>>) {
    (APP_ID, HashMap::new())
}

/// Sprawdza odpowiedź `BindShortcuts`: musi zawierać nasz skrót. Brak = `Err`
/// (np. portal bez app-id zwrócił pustą listę), żeby `auto` mógł spaść na evdev
/// zamiast zostawić martwy F9. `Ok` niesie opis wyzwalacza (jeśli portal go podał).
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

/// Opcje `CreateSession`.
pub fn create_session_options<'a>(
    handle_token: &'a str,
    session_token: &'a str,
) -> HashMap<&'static str, Value<'a>> {
    HashMap::from([
        ("handle_token", Value::from(handle_token)),
        ("session_handle_token", Value::from(session_token)),
    ])
}

/// Lista skrótów dla `BindShortcuts`: `a(sa{sv})`.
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

/// Interpretuje `Response`: kod 0 = sukces, 1 = anulowane przez użytkownika, 2 = inny błąd.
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

/// `results["session_handle"]` — starsze portale dają `s`, nowsze `o`.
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

/// Identyfikatory skrótów z `results["shortcuts"]` (`a(sa{sv})`) odpowiedzi BindShortcuts,
/// razem z `trigger_description`, jeśli jest.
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

/// Mapuje sygnał (`Activated`/`Deactivated`) na zdarzenie, jeśli dotyczy naszej sesji i skrótu.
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

/// Wywołuje `Registry.Register(APP_ID)`. Błąd jest ignorowany: starsze portale nie mają
/// tego interfejsu, a przy już zarejestrowanym app-id (np. proces z unitu systemd) portal
/// też zwraca błąd. Musi nastąpić przed pierwszym innym wywołaniem portalu.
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

/// Sesja portalu z przypisanym skrótem i zasubskrybowanymi sygnałami.
struct Established {
    session: String,
    activated: zbus::proxy::SignalStream<'static>,
    deactivated: zbus::proxy::SignalStream<'static>,
}

pub struct PortalBackend {
    conn: Connection,
    version: u32,
    established: Option<Established>,
}

impl PortalBackend {
    /// Łączy się z sesyjną szyną i sprawdza, czy portal wystawia GlobalShortcuts.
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

    /// Wywołuje metodę portalu zwracającą `Request` i czeka na jego `Response`.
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
            // Bardzo stare portale (<0.9) nie respektowały handle_token.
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
    /// CreateSession + BindShortcuts. `Err` także wtedy, gdy portal nie przypisał naszego
    /// skrótu — wywoływane z `select_backend`, by `auto` mógł spaść na evdev.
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
                mut activated,
                mut deactivated,
            }) = self.established.take()
            else {
                return Err(portal_err("brak sesji po establish"));
            };

            let (tx, rx) = mpsc::channel(64);
            let conn = self.conn.clone();
            let task = tokio::spawn(async move {
                let _conn = conn; // sesja portalu żyje z połączeniem
                loop {
                    let (member, msg) = tokio::select! {
                        m = activated.next() => ("Activated", m),
                        m = deactivated.next() => ("Deactivated", m),
                    };
                    let Some(msg) = msg else { return };
                    type Sig = (OwnedObjectPath, String, u64, HashMap<String, OwnedValue>);
                    let Ok((sess, id, _ts, _)) = msg.body().deserialize::<Sig>() else {
                        tracing::warn!(member, "portal: niepoprawne ciało sygnału");
                        continue;
                    };
                    if let Some(ev) = signal_to_event(member, sess.as_str(), &session, &id) {
                        if tx.send(ev).await.is_err() {
                            return;
                        }
                    }
                }
            });
            Ok(HotkeyStream::new(rx, task))
        })
    }
}
