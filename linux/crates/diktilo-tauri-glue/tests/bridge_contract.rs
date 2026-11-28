//! TASK-55: kontrakt z frontendem — czyta `ui/js/*.js` i `src-tauri/` i sprawdza, że:
//! - każda komenda wołana przez `bridge.js` (`call('…'`) jest w dyspozytorze albo jest
//!   jawnie nieobsługiwana i ukryta przez `Bridge.caps` w Tauri,
//! - każda komenda dyspozytora jest używana przez bridge (brak martwych komend),
//! - nazwy argumentów w `bridge.js` = nazwy pól, które przyjmuje dyspozytor,
//! - nazwy zdarzeń `Bridge.on('…'` w ekranach = [`EVENT_NAMES`],
//! - capability okna nadaje dokładnie `allow-<komenda>` dla [`COMMANDS`] i nic szerokiego,
//! - CSP w `tauri.conf.json` nie jest `null` i ma tylko lokalne źródła.

use std::collections::BTreeSet;
use std::path::PathBuf;

use diktilo_tauri_glue::{COMMANDS, EVENT_NAMES, UNSUPPORTED_COMMANDS};
use serde_json::Value;

fn linux_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(linux_dir().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// Wywołania `call('nazwa'[, { klucz: …, … }])` i `file('nazwa', {…})` (komendy zwracające
/// `ModesFile`) z bridge.js → (nazwa, klucze argumentów).
fn bridge_calls() -> Vec<(String, BTreeSet<String>)> {
    let src = read("ui/js/bridge.js");
    let mut out = Vec::new();
    for prefix in ["call('", "file('"] {
        out.extend(calls_with(&src, prefix));
    }
    out
}

fn calls_with(src: &str, prefix: &str) -> Vec<(String, BTreeSet<String>)> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(i) = rest.find(prefix) {
        rest = &rest[i + prefix.len()..];
        let end = rest.find('\'').unwrap();
        let name = rest[..end].to_string();
        let after = &rest[end + 1..];
        let mut keys = BTreeSet::new();
        let trimmed = after.trim_start();
        if let Some(obj) = trimmed.strip_prefix(',') {
            let obj = obj.trim_start();
            if let Some(body) = obj.strip_prefix('{') {
                let body = &body[..body.find('}').unwrap()];
                for part in body.split(',') {
                    if let Some((k, _)) = part.split_once(':') {
                        keys.insert(k.trim().to_string());
                    }
                }
            }
        }
        out.push((name, keys));
    }
    out
}

/// Argumenty, które przyjmuje dyspozytor (pola struktur w `commands.rs`).
fn dispatcher_args(cmd: &str) -> &'static [&'static str] {
    match cmd {
        "set_config" => &["config"],
        "add_mode" | "update_mode" => &["profile"],
        "add_target" | "update_target" => &["target"],
        "remove_mode" | "set_default_mode" | "remove_target" | "history_delete" => &["id"],
        "history_list" => &["offset", "limit"],
        "history_search" => &["query", "offset", "limit"],
        "fidbek_send" => &["text", "with_shot", "sesja"],
        "fidbek_reply" | "fidbek_dismiss" => &["id"],
        "fidbek_approve" => &["id", "chosen", "sesja"],
        "tikety_odpowiedz" | "tikety_zrzut" | "tikety_odrzuc" => &["id"],
        "tikety_zatwierdz" => &["id", "chosen", "edits"],
        "tikety_popraw" => &["app", "ticket", "title", "description", "source"],
        "tikety_anuluj" => &["app", "ticket", "source"],
        "tikety_puls" => &["input"],
        _ => &[],
    }
}

#[test]
fn bridge_commands_are_known_and_args_match() {
    let calls = bridge_calls();
    assert!(calls.len() >= 20, "za mało wywołań w bridge.js: {calls:?}");
    let mut used = BTreeSet::new();
    for (name, keys) in &calls {
        used.insert(name.clone());
        if UNSUPPORTED_COMMANDS.contains(&name.as_str()) {
            continue;
        }
        assert!(
            COMMANDS.contains(&name.as_str()),
            "bridge.js woła `{name}`, którego dyspozytor nie zna"
        );
        let expected: BTreeSet<String> = dispatcher_args(name)
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(keys, &expected, "argumenty `{name}`");
    }
    for cmd in COMMANDS {
        assert!(
            used.contains(*cmd),
            "komenda `{cmd}` nieużywana w bridge.js"
        );
    }
}

#[test]
fn unsupported_commands_are_hidden_by_caps_in_tauri() {
    let src = read("ui/js/bridge.js");
    assert!(src.contains("reorder: impl.kind === 'mock'"));
    assert!(src.contains("paste: impl.kind === 'mock'"));
    assert!(src.contains("audio: impl.kind === 'mock'"));
    assert!(src.contains("clipboard: impl.kind === 'mock'"));
    let used: BTreeSet<_> = bridge_calls().into_iter().map(|(n, _)| n).collect();
    for u in UNSUPPORTED_COMMANDS {
        assert!(
            used.contains(*u),
            "{u} nie występuje już w bridge.js — usuń z listy"
        );
        assert!(!COMMANDS.contains(u));
    }
}

#[test]
fn ui_event_names_match_glue() {
    let mut seen = BTreeSet::new();
    for entry in std::fs::read_dir(linux_dir().join("ui/js")).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|e| e.to_str()) != Some("js") {
            continue;
        }
        let src = std::fs::read_to_string(&p).unwrap();
        let mut rest = src.as_str();
        while let Some(i) = rest.find("Bridge.on('") {
            rest = &rest[i + 11..];
            seen.insert(rest[..rest.find('\'').unwrap()].to_string());
        }
    }
    // `nav` (padnav.js `connectCore`, TASK-65.6) to zapowiedziane zdarzenie rdzenia, którego nikt jeszcze nie emituje:
    // UI już go słucha, glue go nie ma w EVENT_NAMES. Reszta musi się zgadzać dokładnie.
    seen.remove("nav");
    let ours: BTreeSet<String> = EVENT_NAMES.iter().map(|s| s.to_string()).collect();
    assert_eq!(seen, ours);
}

#[test]
fn capability_grants_exactly_app_commands_and_event_listen() {
    let dir = linux_dir().join("src-tauri/capabilities");
    let mut perms = BTreeSet::new();
    let mut files = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        files += 1;
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert!(v.get("remote").is_none(), "{p:?}: zdalne URL zabronione");
        let windows: BTreeSet<_> = v["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w.as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            windows,
            ["main", "recorder"].map(String::from).into_iter().collect()
        );
        for perm in v["permissions"].as_array().unwrap() {
            perms.insert(
                perm.as_str()
                    .expect("tylko proste identyfikatory")
                    .to_string(),
            );
        }
    }
    assert_eq!(files, 1);
    let mut expected: BTreeSet<String> = COMMANDS
        .iter()
        .map(|c| format!("allow-{}", c.replace('_', "-")))
        .collect();
    expected.insert("core:event:allow-listen".into());
    expected.insert("core:event:allow-unlisten".into());
    assert_eq!(perms, expected);
}

#[test]
fn tauri_conf_is_locked_down() {
    let v: Value = serde_json::from_str(&read("src-tauri/tauri.conf.json")).unwrap();
    assert_eq!(v["build"]["frontendDist"], "../ui");
    assert!(v["build"].get("devUrl").is_none());
    assert_eq!(v["app"]["withGlobalTauri"], true);
    let csp = v["app"]["security"]["csp"]
        .as_str()
        .expect("csp nie może być null");
    for d in [
        "default-src 'self'",
        "img-src 'self' data:",
        "font-src 'self'",
        "connect-src 'self' ipc: http://ipc.localhost",
        "object-src 'none'",
    ] {
        assert!(csp.contains(d), "brak `{d}` w CSP: {csp}");
    }
    for bad in ["http:", "https:", "*", "unsafe-eval", "ws:"] {
        let without_ipc = csp.replace("http://ipc.localhost", "");
        assert!(!without_ipc.contains(bad), "CSP zawiera `{bad}`: {csp}");
    }
    let script = csp
        .split(';')
        .find(|d| d.trim().starts_with("script-src"))
        .unwrap_or("");
    assert!(!script.contains("unsafe-inline"));
    // okna: main + recorder z parametrami z TASK-52
    let wins = v["app"]["windows"].as_array().unwrap();
    let rec = wins.iter().find(|w| w["label"] == "recorder").unwrap();
    assert_eq!(rec["url"], "recorder.html");
    for (k, val) in [
        ("decorations", false),
        ("transparent", true),
        ("alwaysOnTop", true),
        ("skipTaskbar", true),
        ("resizable", false),
        ("focus", false),
        ("visible", false),
    ] {
        assert_eq!(rec[k], val, "recorder.{k}");
    }
    assert!(wins.iter().any(|w| w["label"] == "main"));
    // brak pluginów z szerokimi uprawnieniami w Cargo.toml powłoki
    let cargo = read("src-tauri/Cargo.toml");
    for p in [
        "tauri-plugin-fs",
        "tauri-plugin-shell",
        "tauri-plugin-http",
        "tauri-plugin-opener",
        "tauri-plugin-dialog",
    ] {
        assert!(!cargo.contains(p), "{p} w src-tauri/Cargo.toml");
    }
}

#[test]
fn build_rs_uses_shared_command_list() {
    let b = read("src-tauri/build.rs");
    assert!(b.contains("command_names.rs"));
    assert!(b.contains("AppManifest"));
}
