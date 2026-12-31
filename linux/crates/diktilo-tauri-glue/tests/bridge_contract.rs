//! TASK-55: contract with the frontend — reads `ui/js/*.js` and `src-tauri/` and checks that:
//! - every command called by `bridge.js` (`call('…'`) is in the dispatcher or is
//!   explicitly unsupported and hidden by `Bridge.caps` in Tauri,
//! - every dispatcher command is used by the bridge (no dead commands),
//! - argument names in `bridge.js` = the field names the dispatcher accepts,
//! - event names `Bridge.on('…'` in the screens = [`EVENT_NAMES`],
//! - the window capability grants exactly `allow-<command>` for [`COMMANDS`] and nothing broad,
//! - the CSP in `tauri.conf.json` is not `null` and has only local sources.

use std::collections::BTreeSet;
use std::path::PathBuf;

use diktilo_tauri_glue::{COMMANDS, EVENT_NAMES, REMOTE_COMMANDS, UNSUPPORTED_COMMANDS};
use serde_json::Value;

fn linux_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(linux_dir().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// Calls `call('name'[, { key: …, … }])` and `file('name', {…})` (commands returning
/// `ModesFile`) from bridge.js → (name, argument keys).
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

/// Arguments the dispatcher accepts (fields of structs in `commands.rs`).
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
        if REMOTE_COMMANDS.contains(cmd) {
                        // only the remote side of the tiketilo window calls them (not `bridge.js`), and the local windows have no permission for them
            assert!(!used.contains(*cmd), "komenda zdalna `{cmd}` nie może być w bridge.js");
            continue;
        }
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
        // `nav` (padnav.js `connectCore`, TASK-65.6) is an announced core event that nobody emits yet:
        // the UI already listens to it, the glue does not have it in EVENT_NAMES. The rest must match exactly.
    seen.remove("nav");
    let ours: BTreeSet<String> = EVENT_NAMES.iter().map(|s| s.to_string()).collect();
    assert_eq!(seen, ours);
}

#[test]
fn capability_grants_exactly_app_commands_and_event_listen() {
    let dir = linux_dir().join("src-tauri/capabilities");
    let mut perms = BTreeSet::new();
    let (mut local_files, mut remote_files) = (0, 0);
    for entry in std::fs::read_dir(&dir).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        let windows: BTreeSet<_> = v["windows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w.as_str().unwrap().to_string())
            .collect();
        if let Some(remote) = v.get("remote") {
                        // TASK-13: the only remote capability — the tiketilo window, one command, one site (the default tiketilo address)
            remote_files += 1;
            assert_eq!(v["identifier"], "tiketilo-remote", "{p:?}");
            assert_eq!(windows, ["main"].map(String::from).into_iter().collect(), "{p:?}");
            // the default address exists only in private builds (DIKTILO_DEFAULT_TIKETILO_URL)
            if let Some(origin) = diktilo_core::tiketilo::origin_of(diktilo_core::tiketilo::DEFAULT_URL) {
                assert_eq!(remote["urls"], serde_json::json!([format!("{origin}/*")]), "{p:?}: tylko domyślna witryna tiketilo po https");
            }
            let granted: BTreeSet<String> = v["permissions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().expect("tylko proste identyfikatory").to_string())
                .collect();
            let want: BTreeSet<String> =
                REMOTE_COMMANDS.iter().map(|c| format!("allow-{}", c.replace('_', "-"))).collect();
            assert_eq!(granted, want, "{p:?}: zdalna strona dostaje wyłącznie REMOTE_COMMANDS");
            continue;
        }
        local_files += 1;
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
    assert_eq!((local_files, remote_files), (1, 1));
    let mut expected: BTreeSet<String> = COMMANDS
        .iter()
        .filter(|c| !REMOTE_COMMANDS.contains(c))
        .map(|c| format!("allow-{}", c.replace('_', "-")))
        .collect();
    expected.insert("core:event:allow-listen".into());
    expected.insert("core:event:allow-unlisten".into());
    assert_eq!(perms, expected, "lokalna capability nie nadaje komend zdalnych");
}

#[test]
fn only_the_two_known_capabilities_are_enabled() {
    let v: Value = serde_json::from_str(&read("src-tauri/tauri.conf.json")).unwrap();
    assert_eq!(v["app"]["security"]["capabilities"], serde_json::json!(["main", "tiketilo-remote"]));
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
        // windows: main + recorder with the parameters from TASK-52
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
        // no plugins with broad permissions in the shell's Cargo.toml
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
