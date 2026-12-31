//! TASK-55: window commands without a window — the dispatcher `GuiCore::dispatch` on a real `Core`
//! in a temporary directory. Response shapes = what `ui/js/bridge.js` and the screens read.

use std::path::PathBuf;
use std::sync::Arc;

use diktilo_core::api::{Core, CorePaths, RecordingState};
use diktilo_core::config::Config;
use diktilo_core::error::CommandError;
use diktilo_core::history::{HistoryRecord, HistorySource};
use diktilo_tauri_glue::{GuiCore, COMMANDS};
use serde_json::{json, Value};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-glue-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn gui(tag: &str) -> (GuiCore, PathBuf) {
    let dir = tmp(tag);
    let core = Arc::new(Core::new(CorePaths::in_dir(&dir)));
    (GuiCore::new(core), dir)
}

fn with_secret_config(dir: &std::path::Path) {
    let cfg = Config {
        llm_endpoint: "https://openrouter.ai/api/v1".into(),
        llm_api_key: Some("sk-or-tajny".into()),
        speaches_api_key: Some("sp-tajny".into()),
        ..Config::default()
    };
    cfg.save_to(&dir.join("config.toml")).unwrap();
}

fn invalid_fields(e: CommandError) -> Vec<String> {
    match e {
        CommandError::Invalid(v) => v.into_iter().map(|f| f.field).collect(),
        other => panic!("oczekiwano Invalid, jest {other:?}"),
    }
}

/// Simulates `Bridge.setConfig(patch)`: get_config → merge → set_config {config}.
async fn bridge_set_config(g: &GuiCore, patch: Value) -> Result<Value, CommandError> {
    let mut cfg = g.dispatch("get_config", Value::Null).await?;
    for (k, v) in patch.as_object().unwrap() {
        cfg[k] = v.clone();
    }
    g.dispatch("set_config", json!({ "config": cfg })).await
}

#[tokio::test]
async fn get_config_masks_keys_and_adds_ui_extras() {
    let (g, dir) = gui("getcfg");
    with_secret_config(&dir);
    let v = g.dispatch("get_config", json!({})).await.unwrap();
    assert_eq!(v["llm_api_key"], "***");
    assert_eq!(v["speaches_api_key"], "***");
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(v["finish_chips"], json!([]));
    assert!(v["speaches_url"].is_string() && v["hotkey"].is_string());
    let text = v.to_string();
    assert!(!text.contains("sk-or-tajny") && !text.contains("sp-tajny"));
}

/// TASK-65.2 AC3 (the window side): an entry appended to the store by ANOTHER process (the
/// `diktilo run` service, a separate `HistoryStore` instance) is visible in the window's `history_list` /
/// `history_count` right away, without restarting `GuiCore`.
#[tokio::test]
async fn window_sees_history_appended_by_the_service_without_restart() {
    use diktilo_core::history::HistoryStore;
    let (g, dir) = gui("histsvc");
    assert_eq!(
        g.dispatch("history_count", json!({})).await.unwrap(),
        json!(0)
    );
    let service = HistoryStore::new(dir.join("historia.jsonl"));
    for i in 0..3 {
        let rec = HistoryRecord::new(
            format!("surowy {i}"),
            format!("wynik z usługi {i}"),
            None,
            2.5,
            Some("pl".into()),
            HistorySource::Realtime,
        );
        service.append(&rec).unwrap();
        assert_eq!(
            g.dispatch("history_count", json!({})).await.unwrap(),
            json!(i + 1)
        );
    }
    let page = g
        .dispatch("history_list", json!({ "offset": 0, "limit": 10 }))
        .await
        .unwrap();
    assert_eq!(page["total"], 3);
    assert_eq!(page["items"][0]["final_text"], "wynik z usługi 2");
}

/// TASK-65.3 AC1/AC2: `hotkey_label` + `hotkey_kind` in `get_config` result from the backend.
#[tokio::test]
async fn get_config_hotkey_label_follows_backend() {
    use diktilo_core::hotkey::BackendPreference;
    let (g, dir) = gui("hklabel");
    let buttons = dir.join("przyciski.json");
    std::fs::write(
        &buttons,
        r#"{"domyslnie": ["BTN_SELECT", "BTN_START"], "aplikacje": {"luajit": [], "konsole": ["BTN_TL2"]}}"#,
    )
    .unwrap();
    let mut cfg = Config {
        hotkey: "F9".into(),
        hotkey_backend: BackendPreference::Pad,
        pad_buttons_file: Some(buttons.display().to_string()),
        ..Config::default()
    };
    cfg.save_to(&dir.join("config.toml")).unwrap();

    let v = g.dispatch("get_config", json!({})).await.unwrap();
    assert_eq!(v["hotkey_kind"], "pad");
        // herdr-app: since 0.2.48 without a built-in L2, so the label has only the entry from the file (Konsole)
    assert_eq!(v["hotkey_label"], "View + Menu na padzie, w Konsole: L2");
        // only the computed label comes out of the buttons file, not its contents
    let text = v.to_string();
    assert!(!text.contains("luajit") && !text.contains("BTN_"), "{text}");
        // extra fields do not spoil saving the settings
    assert_eq!(
        bridge_set_config(&g, json!({ "language": "eo" }))
            .await
            .unwrap(),
        Value::Null
    );

    for backend in [
        BackendPreference::Auto,
        BackendPreference::Evdev,
        BackendPreference::Portal,
    ] {
        cfg.hotkey_backend = backend;
        cfg.save_to(&dir.join("config.toml")).unwrap();
        let v = g.dispatch("get_config", json!({})).await.unwrap();
        assert_eq!(
            (v["hotkey_kind"].as_str(), v["hotkey_label"].as_str()),
            (Some("key"), Some("F9"))
        );
    }
    cfg.hotkey = String::new();
    cfg.save_to(&dir.join("config.toml")).unwrap();
    let v = g.dispatch("get_config", json!({})).await.unwrap();
    assert_eq!(v["hotkey_kind"], "none");
    assert_eq!(v["hotkey_label"], "brak skrótu — ustaw w Ustawieniach");
}

#[tokio::test]
async fn set_config_round_trip_keeps_masked_keys() {
    let (g, dir) = gui("setcfg");
    with_secret_config(&dir);
    let out = bridge_set_config(&g, json!({ "language": "eo", "hotkey": "F9" }))
        .await
        .unwrap();
    assert_eq!(out, Value::Null);
    let disk = Config::load_from(&dir.join("config.toml")).unwrap();
    assert_eq!(disk.language.as_deref(), Some("eo"));
    assert_eq!(disk.hotkey, "F9");
    assert_eq!(disk.llm_api_key.as_deref(), Some("sk-or-tajny"));
    assert_eq!(disk.speaches_api_key.as_deref(), Some("sp-tajny"));
}

#[tokio::test]
async fn set_config_rejects_masked_key_moved_to_new_endpoint() {
    let (g, dir) = gui("rebind");
    with_secret_config(&dir);
    let e = bridge_set_config(
        &g,
        json!({ "llm_endpoint": "https://atakujacy.example/v1" }),
    )
    .await
    .unwrap_err();
    assert!(invalid_fields(e).contains(&"llm_api_key".to_string()));
    // nothing was saved
    let disk = Config::load_from(&dir.join("config.toml")).unwrap();
    assert_eq!(disk.llm_endpoint, "https://openrouter.ai/api/v1");
    // a new address with a NEW key — OK
    bridge_set_config(
        &g,
        json!({ "llm_endpoint": "https://inny.example/v1", "llm_api_key": "sk-nowy" }),
    )
    .await
    .unwrap();
    let disk = Config::load_from(&dir.join("config.toml")).unwrap();
    assert_eq!(disk.llm_api_key.as_deref(), Some("sk-nowy"));
}

#[tokio::test]
async fn set_config_validation_errors_are_field_errors() {
    let (g, _dir) = gui("cfginv");
    let e = bridge_set_config(&g, json!({ "llm_endpoint": "nie-url" }))
        .await
        .unwrap_err();
    assert!(invalid_fields(e).contains(&"llm_endpoint".to_string()));
        // wrong field type → Invalid on `config`, not a panic
    let e = bridge_set_config(&g, json!({ "hotkey_debounce_ms": "dużo" }))
        .await
        .unwrap_err();
    assert_eq!(invalid_fields(e), vec!["config".to_string()]);
    // missing argument `config`
    let e = g.dispatch("set_config", json!({})).await.unwrap_err();
    assert_eq!(invalid_fields(e), vec!["args".to_string()]);
}

#[tokio::test]
async fn modes_crud_returns_modes_file() {
    let (g, _dir) = gui("modes");
    let f = g.dispatch("list_modes", Value::Null).await.unwrap();
    assert!(f["modes"].is_array() && f["targets"].is_array());

    let target = json!({ "id": "notatki-cel", "name": "Notatki", "icon": "📓", "type": "file",
        "directory": "~/notatki", "filename_template": "{date}-{slug}", "format": "markdown", "append": false });
    let f = g
        .dispatch("add_target", json!({ "target": target }))
        .await
        .unwrap();
    assert_eq!(f["targets"].as_array().unwrap().len(), 1);
    let t = g.dispatch("list_targets", Value::Null).await.unwrap();
    assert_eq!(t[0]["id"], "notatki-cel");
    assert_eq!(t[0]["type"], "file");

    let profile = json!({ "id": "notatka", "name": "Notatka", "icon": "🗒", "output": "file",
        "save_target": "notatki-cel", "enhance": true, "llm_prompt": "Notatka.", "language": "pl" });
    let f = g
        .dispatch("add_mode", json!({ "profile": profile.clone() }))
        .await
        .unwrap();
    assert!(f["modes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["id"] == "notatka"));

    let mut changed = profile.clone();
    changed["name"] = json!("Notatka 2");
    let f = g
        .dispatch("update_mode", json!({ "profile": changed }))
        .await
        .unwrap();
    assert!(f["modes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["name"] == "Notatka 2"));

    let f = g
        .dispatch("set_default_mode", json!({ "id": "notatka" }))
        .await
        .unwrap();
    assert_eq!(f["default_mode"], "notatka");

        // a target used by a mode — a field error, not removal
    let e = g
        .dispatch("remove_target", json!({ "id": "notatki-cel" }))
        .await
        .unwrap_err();
    assert!(matches!(e, CommandError::Invalid(_)));

    let mut t2 = target.clone();
    t2["name"] = json!("Notatki 2");
    g.dispatch("update_target", json!({ "target": t2 }))
        .await
        .unwrap();

    g.dispatch("remove_mode", json!({ "id": "notatka" }))
        .await
        .unwrap();
    let f = g
        .dispatch("remove_target", json!({ "id": "notatki-cel" }))
        .await
        .unwrap();
    assert!(f["targets"].as_array().unwrap().is_empty());

    let e = g
        .dispatch("remove_mode", json!({ "id": "nie-ma" }))
        .await
        .unwrap_err();
    assert!(matches!(e, CommandError::NotFound(_)));
}

#[tokio::test]
async fn targets_are_validated_by_core() {
    let (g, _dir) = gui("tgtinv");
        // a directory with `..` and in the old service's directory — rejected by the core's validation
    for dir in ["~/../etc", "~/.local/state/diktilo/x", "wzgledny"] {
        let t = json!({ "id": "zly", "name": "Zły", "icon": "", "type": "file",
            "directory": dir, "filename_template": "{date}", "format": "markdown", "append": false });
        let e = g
            .dispatch("add_target", json!({ "target": t }))
            .await
            .unwrap_err();
        assert!(matches!(e, CommandError::Invalid(_)), "{dir}: {e:?}");
    }
    let t = json!({ "id": "hak", "name": "Hak", "icon": "", "type": "url", "template": "file:///etc/passwd" });
    assert!(matches!(
        g.dispatch("add_target", json!({ "target": t })).await,
        Err(CommandError::Invalid(_))
    ));
        // unknown target kind — an argument error
    let t = json!({ "id": "x", "name": "X", "icon": "", "type": "shell", "command": "rm -rf ~" });
    assert!(matches!(
        g.dispatch("add_target", json!({ "target": t })).await,
        Err(CommandError::Invalid(_))
    ));
}

#[tokio::test]
async fn history_commands_page_search_count_delete() {
    let (g, _dir) = gui("hist");
    let store = g.core().history_store();
    for i in 0..5 {
        store
            .append(&HistoryRecord::new(
                format!("surowy {i}"),
                format!("Zażółć gęślą jaźń {i}"),
                Some("wklej".into()),
                1.5,
                Some("pl".into()),
                HistorySource::Realtime,
            ))
            .unwrap();
    }
    assert_eq!(
        g.dispatch("history_count", Value::Null).await.unwrap(),
        json!(5)
    );
    let p = g
        .dispatch("history_list", json!({ "offset": 1, "limit": 2 }))
        .await
        .unwrap();
    assert_eq!(p["total"], 5);
    let items = p["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for k in [
        "id",
        "time",
        "raw_text",
        "final_text",
        "mode",
        "duration_secs",
        "language",
        "source",
    ] {
        assert!(items[0].get(k).is_some(), "brak pola {k}");
    }
        // no arguments: the default page
    let p = g.dispatch("history_list", Value::Null).await.unwrap();
    assert_eq!(p["items"].as_array().unwrap().len(), 5);
        // search without diacritics
    let p = g
        .dispatch(
            "history_search",
            json!({ "query": "JAZN 3", "offset": 0, "limit": 1 }),
        )
        .await
        .unwrap();
    assert_eq!(p["total"], 1);
    let id = p["items"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        g.dispatch("history_delete", json!({ "id": id.clone() }))
            .await
            .unwrap(),
        Value::Null
    );
    assert_eq!(
        g.dispatch("history_count", Value::Null).await.unwrap(),
        json!(4)
    );
    let e = g
        .dispatch("history_delete", json!({ "id": id }))
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(&e).unwrap()["kind"],
        json!("not_found")
    );
    // a huge limit gets clamped
    let p = g
        .dispatch(
            "history_list",
            json!({ "offset": 0, "limit": 1_000_000_000u64 }),
        )
        .await
        .unwrap();
    assert_eq!(p["items"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn recording_commands_without_daemon_are_not_running() {
    let (g, _dir) = gui("rec");
    for cmd in ["start_recording", "stop_recording", "cancel_recording"] {
        let e = g.dispatch(cmd, Value::Null).await.unwrap_err();
                // the shape that bridge.js maps (toResult): {kind:'not_running'}
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            json!({ "kind": "not_running" })
        );
    }
    assert!(g.toggle_recording().await.is_err());
}

#[tokio::test]
async fn get_state_follows_tracked_state() {
    let (g, _dir) = gui("state");
    assert_eq!(
        g.dispatch("get_state", Value::Null).await.unwrap(),
        json!({ "state": "idle" })
    );
    g.set_state(RecordingState::Recording);
    assert_eq!(
        g.dispatch("get_state", Value::Null).await.unwrap(),
        json!({ "state": "recording" })
    );
}

#[tokio::test]
async fn command_error_shapes_match_bridge() {
    let (g, _dir) = gui("errs");
    let e = g
        .dispatch("set_config", json!({ "config": 5 }))
        .await
        .unwrap_err();
    let v = serde_json::to_value(&e).unwrap();
    assert_eq!(v["kind"], "invalid");
    assert!(v["detail"][0]["field"].is_string() && v["detail"][0]["message"].is_string());

    let e = g
        .dispatch("reorder_modes", json!({ "ids": [] }))
        .await
        .unwrap_err();
    let v = serde_json::to_value(&e).unwrap();
    assert_eq!(v["kind"], "failed");
    assert!(v["detail"].as_str().unwrap().contains("reorder_modes"));
}

#[tokio::test]
async fn every_command_name_is_dispatched() {
        // every name from COMMANDS is handled (does not fall into "nieznana komenda" (unknown command))
    let (g, _dir) = gui("all");
    for cmd in COMMANDS {
        if let Err(CommandError::Failed(m)) = g.dispatch(cmd, json!({})).await {
            assert!(!m.contains("nieznana komenda"), "{cmd}: {m}");
        }
    }
}
