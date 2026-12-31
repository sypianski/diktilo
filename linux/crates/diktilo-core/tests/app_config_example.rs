//! TASK-43: `docs/config.example.toml` must parse and must not contain API keys.

use diktilo_core::config::Config;
use diktilo_core::hotkey::{BackendPreference, HotkeyMode};
use diktilo_core::paste::PasteMode;

#[test]
fn example_config_parses() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/config.example.toml"
    );
    let raw = std::fs::read_to_string(path).unwrap();
    let c = Config::from_toml(&raw).unwrap();
    assert_eq!(c.language.as_deref(), Some("pl"));
    assert_eq!(c.hotkey, "F9");
    assert_eq!(c.hotkey_mode, HotkeyMode::PushToTalk);
    assert_eq!(c.hotkey_backend, BackendPreference::Auto);
    assert_eq!(c.paste_mode, PasteMode::Type);
    assert!(c.llm_api_key.is_none(), "przykład nie może zawierać klucza");
    assert_eq!(c.replacements.len(), 2);
    // every uncommented field exists in Config (serde ignores unknown keys)
    let known = toml::Value::try_from(Config::default()).unwrap();
    let known = known.as_table().unwrap();
    for key in toml::from_str::<toml::Table>(&raw).unwrap().keys() {
        if key != "language" {
            assert!(
                known.contains_key(key),
                "nieznane pole w przykładzie: {key}"
            );
        }
    }
}

/// P4: the example lists ALL `Config` fields — either active (`field = …`) or
/// commented out (`# field = …`), so the documentation does not drift from the code.
/// Field names from serde_json (also covers `Option` fields = `None`, which TOML skips).
#[test]
fn example_config_lists_every_field() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/config.example.toml"
    );
    let raw = std::fs::read_to_string(path).unwrap();
    let mentioned: std::collections::HashSet<String> = raw
        .lines()
        .filter_map(|l| {
            let l = l.trim_start().trim_start_matches('#').trim_start();
            // pole-tabela (`[pole]`, też zakomentowane) liczy się jak `pole = …`
            if let Some(t) = l.strip_prefix('[').and_then(|r| r.trim_end().strip_suffix(']')) {
                return Some(t.trim().to_owned());
            }
            let (k, _) = l.split_once('=')?;
            let k = k.trim();
            (!k.is_empty()
                && k.bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'_' || b.is_ascii_digit()))
            .then(|| k.to_owned())
        })
        .collect();
    let all = serde_json::to_value(Config::default()).unwrap();
    let missing: Vec<&String> = all
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| !mentioned.contains(*k))
        .collect();
    assert!(
        missing.is_empty(),
        "pola Config bez wpisu w przykładzie: {missing:?}"
    );
}
