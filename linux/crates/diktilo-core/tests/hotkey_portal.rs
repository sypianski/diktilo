//! GlobalShortcuts portal (TASK-41): building requests and parsing responses/signals
//! without D-Bus. The live test (`#[ignore]`) requires a graphical session with the portal (Deck).

use std::collections::HashMap;

use diktilo_core::hotkey::portal::{
    bound_shortcuts, check_response, create_session_options, new_token, registry_register_args,
    request_path, require_bound, session_handle_from, shortcuts_arg, signal_to_event, APP_ID,
    SHORTCUT_ID,
};
use diktilo_core::hotkey::{HotkeyEvent, HotkeySpec};
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

fn ov(v: Value<'_>) -> OwnedValue {
    OwnedValue::try_from(v).unwrap()
}

#[test]
fn request_path_from_unique_name() {
    assert_eq!(
        request_path(":1.42", "diktilo_s_7_0"),
        "/org/freedesktop/portal/desktop/request/1_42/diktilo_s_7_0"
    );
}

#[test]
fn tokens_are_unique_and_valid_path_elements() {
    let a = new_token("s");
    let b = new_token("s");
    assert_ne!(a, b);
    for t in [&a, &b] {
        assert!(
            t.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'),
            "{t}"
        );
        ObjectPath::try_from(request_path(":1.5", t)).unwrap();
    }
}

#[test]
fn create_session_options_carry_both_tokens() {
    let o = create_session_options("h1", "s1");
    assert_eq!(o.get("handle_token"), Some(&Value::from("h1")));
    assert_eq!(o.get("session_handle_token"), Some(&Value::from("s1")));
}

#[test]
fn shortcuts_arg_has_preferred_trigger_and_signature() {
    let spec = HotkeySpec::parse("Ctrl+Alt+Space").unwrap();
    let arg = shortcuts_arg(&spec);
    assert_eq!(arg.len(), 1);
    assert_eq!(arg[0].0, SHORTCUT_ID);
    assert_eq!(
        arg[0].1.get("preferred_trigger"),
        Some(&Value::from("CTRL+ALT+space"))
    );
    assert!(arg[0].1.contains_key("description"));
    use zbus::zvariant::Type;
    assert_eq!(
        <Vec<(&str, HashMap<&str, Value>)> as Type>::SIGNATURE.to_string(),
        "a(sa{sv})"
    );
}

#[test]
fn response_codes() {
    assert!(check_response("X", 0, HashMap::new()).is_ok());
    let e = check_response("CreateSession", 1, HashMap::new())
        .unwrap_err()
        .to_string();
    assert!(e.contains("anulowane"), "{e}");
    assert!(check_response("X", 2, HashMap::new()).is_err());
}

#[test]
fn session_handle_string_or_object_path() {
    let p = "/org/freedesktop/portal/desktop/session/1_42/diktilo_session_1";
    let s = HashMap::from([("session_handle".to_string(), ov(Value::from(p)))]);
    assert_eq!(session_handle_from(&s).unwrap(), p);
    let o = HashMap::from([(
        "session_handle".to_string(),
        ov(Value::from(ObjectPath::try_from(p).unwrap())),
    )]);
    assert_eq!(session_handle_from(&o).unwrap(), p);
    assert!(session_handle_from(&HashMap::new()).is_err());
    let bad = HashMap::from([("session_handle".to_string(), ov(Value::from(7u32)))]);
    assert!(session_handle_from(&bad).is_err());
}

#[test]
fn bound_shortcuts_parsed_from_results() {
    let props: HashMap<&str, Value> =
        HashMap::from([("trigger_description", Value::from("Ctrl+Alt+Space"))]);
    // as after deserializing a(sa{sv}) from D-Bus
    let res = HashMap::from([(
        "shortcuts".to_string(),
        ov(Value::from(vec![(SHORTCUT_ID, props)])),
    )]);
    assert_eq!(res["shortcuts"].value_signature().to_string(), "a(sa{sv})");
    assert_eq!(
        bound_shortcuts(&res),
        vec![(SHORTCUT_ID.to_string(), Some("Ctrl+Alt+Space".to_string()))]
    );
    assert!(bound_shortcuts(&HashMap::new()).is_empty());
}

#[test]
fn signals_map_to_events_only_for_our_session_and_id() {
    let s = "/org/freedesktop/portal/desktop/session/1_42/x";
    assert_eq!(
        signal_to_event("Activated", s, s, SHORTCUT_ID),
        Some(HotkeyEvent::Pressed)
    );
    assert_eq!(
        signal_to_event("Deactivated", s, s, SHORTCUT_ID),
        Some(HotkeyEvent::Released)
    );
    assert_eq!(signal_to_event("Activated", "/inna", s, SHORTCUT_ID), None);
    assert_eq!(signal_to_event("Activated", s, s, "inny"), None);
    assert_eq!(signal_to_event("ShortcutsChanged", s, s, SHORTCUT_ID), None);
}

/// B5: arguments of `Registry.Register` — app-id matching `diktilo.desktop`, empty options,
/// signature `(sa{sv})`.
#[test]
fn registry_register_args_match_desktop_file_id() {
    let (id, opts) = registry_register_args();
    assert_eq!(id, "diktilo");
    assert_eq!(id, APP_ID);
    assert!(opts.is_empty());
    use zbus::zvariant::Type;
    assert_eq!(
        <(&str, HashMap<&str, Value>) as Type>::SIGNATURE.to_string(),
        "(sa{sv})"
    );
    // install-deck.sh installs `<APP_ID>.desktop` — the file name is the portal's app-id.
    let script = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/install-deck.sh"
    ))
    .unwrap();
    assert!(script.contains(&format!("{APP_ID}.desktop")));
}

/// B5: a BindShortcuts response without our shortcut (e.g. KDE without an app-id → empty list)
/// is an error, not just a warning in the log.
#[test]
fn bind_response_without_our_shortcut_is_error() {
    let empty: HashMap<String, OwnedValue> = HashMap::new();
    assert!(require_bound(&empty).is_err());

    let props: HashMap<&str, Value> = HashMap::new();
    let other = HashMap::from([(
        "shortcuts".to_string(),
        ov(Value::from(vec![("inny-skrot", props.clone())])),
    )]);
    let e = require_bound(&other).unwrap_err().to_string();
    assert!(e.contains(SHORTCUT_ID) && e.contains(APP_ID), "{e}");

    let ours = HashMap::from([(
        "shortcuts".to_string(),
        ov(Value::from(vec![(SHORTCUT_ID, props)])),
    )]);
    assert_eq!(require_bound(&ours).unwrap(), None);
}

/// B5: a portal that failed (e.g. did not bind the shortcut) means, in `auto` mode, a
/// fallback to evdev; `portal` does not fall back; both failing = a combined message.
#[tokio::test]
async fn select_backend_falls_back_to_evdev_when_portal_errs() {
    use diktilo_core::error::Error;
    use diktilo_core::hotkey::{select_backend_with, BackendPreference, HotkeyBackend, MockHotkey};

    let portal_err = || async {
        Err::<Box<dyn HotkeyBackend>, _>(Error::Io(std::io::Error::other("skrót nie przypisany")))
    };
    let evdev_ok = || {
        let (mock, _inj) = MockHotkey::new();
        Ok(Box::new(mock) as Box<dyn HotkeyBackend>)
    };
    let evdev_err = || -> Result<Box<dyn HotkeyBackend>, Error> {
        Err(Error::Io(std::io::Error::other("brak /dev/input")))
    };

    let b = select_backend_with(BackendPreference::Auto, portal_err, evdev_ok)
        .await
        .unwrap();
    assert_eq!(
        b.name(),
        "mock",
        "auto ma spaść na evdev po błędzie portalu"
    );

    // pref=portal does not try evdev
    let called = std::sync::atomic::AtomicBool::new(false);
    let r = select_backend_with(BackendPreference::Portal, portal_err, || {
        called.store(true, std::sync::atomic::Ordering::SeqCst);
        evdev_ok()
    })
    .await;
    assert!(r.is_err() && !called.load(std::sync::atomic::Ordering::SeqCst));

    // both failed → an error with both causes
    let e = select_backend_with(BackendPreference::Auto, portal_err, evdev_err)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(e.contains("portal:") && e.contains("evdev:"), "{e}");
}

/// On the Deck (Desktop Mode, terminal):
/// `cargo test --test hotkey_portal portal_live -- --ignored --nocapture`, then
/// press/release the shortcut (default F9; `DIKTILO_HOTKEY` overrides) within 30 s.
#[tokio::test]
#[ignore = "wymaga sesji D-Bus z portalem GlobalShortcuts (Steam Deck, KDE)"]
async fn portal_live() {
    use diktilo_core::hotkey::{portal::PortalBackend, HotkeyBackend};
    let spec = HotkeySpec::parse(&std::env::var("DIKTILO_HOTKEY").unwrap_or("F9".into())).unwrap();
    let backend = PortalBackend::probe().await.expect("portal niedostępny");
    eprintln!("portal GlobalShortcuts v{}", backend.version());
    let mut stream = Box::new(backend).start(spec).await.unwrap();
    let mut got = Vec::new();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while let Some(ev) = stream.recv().await {
            eprintln!("{ev:?}");
            got.push(ev);
            if ev == HotkeyEvent::Released {
                break;
            }
        }
    })
    .await;
    assert!(got.contains(&HotkeyEvent::Pressed), "brak Activated w 30 s");
}
