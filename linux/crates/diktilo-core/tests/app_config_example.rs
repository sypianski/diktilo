//! TASK-43: `docs/config.example.toml` musi się parsować i nie może zawierać kluczy API.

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
    // każde nieskomentowane pole istnieje w Config (serde ignoruje nieznane klucze)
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

/// P4: przykład wymienia WSZYSTKIE pola `Config` — jako aktywne (`pole = …`) albo
/// zakomentowane (`# pole = …`), żeby dokumentacja nie rozjeżdżała się z kodem.
/// Nazwy pól z serde_json (obejmuje też pola `Option` = `None`, które TOML pomija).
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
