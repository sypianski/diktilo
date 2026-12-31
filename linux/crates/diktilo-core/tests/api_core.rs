//! TASK-47: core commands without the daemon — config (masking, validation, 0600 write),
//! modes and write targets (model, validation, CRUD), history (append/list/search/delete,
//! pagination, permissions, Polish characters). Everything in temporary directories — without `$HOME`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use diktilo_core::api::{Core, CorePaths};
use diktilo_core::config::Config;
use diktilo_core::error::CommandError;
use diktilo_core::history::{HistoryRecord, HistorySource, HistoryStore};
use diktilo_core::modes::{
    deliver_to_target, render_filename, validate_target, FileFormat, ModesFile, ModesStore,
    OutputKind, OutputProfile, SaveTarget, SaveTargetKind,
};
use diktilo_core::util::Civil;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-core-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn mode_of(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn fields(e: CommandError) -> Vec<String> {
    match e {
        CommandError::Invalid(v) => v.into_iter().map(|f| f.field).collect(),
        other => panic!("oczekiwano Invalid, jest {other:?}"),
    }
}

// ---------------------------------------------------------------- config

#[tokio::test]
async fn get_config_masks_keys_and_set_config_keeps_them() {
    let dir = tmp("cfg");
    let core = Core::new(CorePaths::in_dir(&dir));
    let path = core.paths().config.clone();
    let cfg = Config {
        llm_endpoint: "https://openrouter.ai/api/v1".into(),
        llm_api_key: Some("sk-or-tajny".into()),
        speaches_api_key: Some("speaches-tajny".into()),
        ..Config::default()
    };
    core.set_config(cfg.clone()).await.unwrap();
    assert_eq!(mode_of(&path), 0o600);
    assert_eq!(mode_of(&dir), 0o700);

    let got = core.get_config().await.unwrap();
    assert_eq!(got.llm_api_key.as_deref(), Some("***"));
    assert_eq!(got.speaches_api_key.as_deref(), Some("***"));
    let dump = format!(
        "{got:?} {} {}",
        serde_json::to_string(&got).unwrap(),
        got.to_toml().unwrap()
    );
    assert!(!dump.contains("tajny"), "{dump}");

    // the window sends back the masked config with another field changed → the keys stay real
    let mut edited = got.clone();
    edited.hotkey = "Ctrl+Alt+Space".into();
    core.set_config(edited).await.unwrap();
    let on_disk = Config::load_from(&path).unwrap();
    assert_eq!(on_disk.hotkey, "Ctrl+Alt+Space");
    assert_eq!(on_disk.llm_api_key.as_deref(), Some("sk-or-tajny"));
    assert_eq!(on_disk.speaches_api_key.as_deref(), Some("speaches-tajny"));

    // a new key given explicitly → saved
    let mut edited = core.get_config().await.unwrap();
    edited.llm_api_key = Some("sk-nowy".into());
    core.set_config(edited).await.unwrap();
    assert_eq!(
        Config::load_from(&path).unwrap().llm_api_key.as_deref(),
        Some("sk-nowy")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn set_config_validates_fields_and_does_not_write() {
    let dir = tmp("cfgval");
    let core = Core::new(CorePaths::in_dir(&dir));
    let bad = Config {
        speaches_url: "ftp://x".into(),
        model: " ".into(),
        llm_endpoint: "nie-url".into(),
        hotkey: "Ctrl+Bzdura".into(),
        hotkey_max_recording_secs: 0,
        hotkey_max_total_secs: 0,
        recordings_keep: 5000,
        recordings_max_mb: 0,
        hotkey_debounce_ms: 5000,
        language: Some("Polski".into()),
        audio_device: Some("a\nb".into()),
        ..Config::default()
    };
    let mut f = fields(core.set_config(bad).await.unwrap_err());
    f.sort();
    assert_eq!(
        f,
        [
            "audio_device",
            "hotkey",
            "hotkey_debounce_ms",
            "hotkey_max_recording_secs",
            "hotkey_max_total_secs",
            "language",
            "llm_endpoint",
            "model",
            "recordings_keep",
            "recordings_max_mb",
            "speaches_url"
        ]
    );
    assert!(
        !core.paths().config.exists(),
        "błędny config nie jest zapisywany"
    );
    assert!(Config::default().validate().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// TASK-70: a config from before the continuous buffer (only `hotkey_max_recording_secs = 120`, as on
/// the Deck) loads unchanged — 120 s is now the segment length, and the new fields have defaults.
#[test]
fn old_config_keeps_segment_length_and_gets_new_defaults() {
    let dir = tmp("cfgseg");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(&path, "hotkey_max_recording_secs = 120\n").unwrap();
    let c = Config::load_from(&path).unwrap();
    assert_eq!(c.hotkey_max_recording_secs, 120);
    assert_eq!(c.hotkey_max_total_secs, 1800);
    // `diktilo setup` writes 0 for new public installations; a config without the field keeps 10 (TASK-98)
    assert_eq!((c.recordings_keep, c.recordings_max_mb), (10, 60));
    assert!(c.validate().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Writes a config with keys and returns the core + path (for tests of key pinning).
async fn core_with_keys(tag: &str) -> (Core, PathBuf, PathBuf) {
    let dir = tmp(tag);
    let core = Core::new(CorePaths::in_dir(&dir));
    let path = core.paths().config.clone();
    let cfg = Config {
        speaches_url: "http://100.64.0.10:8000".into(),
        speaches_api_key: Some("speaches-tajny".into()),
        llm_endpoint: "https://openrouter.ai/api/v1".into(),
        llm_api_key: Some("sk-or-tajny".into()),
        ..Config::default()
    };
    core.set_config(cfg).await.unwrap();
    (core, path, dir)
}

/// P1 (confused deputy): the window sends back `"***"` with a changed `llm_endpoint` → refusal,
/// the key does not get pinned to the new address, file unchanged.
#[tokio::test]
async fn set_config_rejects_masked_llm_key_with_changed_endpoint() {
    let (core, path, dir) = core_with_keys("rebind-llm").await;
    let before = std::fs::read_to_string(&path).unwrap();
    let mut evil = core.get_config().await.unwrap();
    evil.llm_endpoint = "https://atakujacy.example/v1".into();
    let err = core.set_config(evil).await.unwrap_err();
    let CommandError::Invalid(errs) = err else {
        panic!("oczekiwano Invalid")
    };
    assert!(
        errs.iter()
            .any(|e| e.field == "llm_api_key" && e.message.contains("zmieniono adres")),
        "{errs:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let on_disk = Config::load_from(&path).unwrap();
    assert_eq!(on_disk.llm_endpoint, "https://openrouter.ai/api/v1");
    assert_eq!(on_disk.llm_api_key.as_deref(), Some("sk-or-tajny"));
    // changing just the scheme/port/path also counts as changing the address
    for u in [
        "http://openrouter.ai/api/v1",
        "https://openrouter.ai:8443/api/v1",
        "https://openrouter.ai/inna/v1",
    ] {
        let mut c = core.get_config().await.unwrap();
        c.llm_endpoint = u.into();
        assert_eq!(
            fields(core.set_config(c).await.unwrap_err()),
            ["llm_api_key"],
            "{u}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// P1: the same for `speaches_url` ↔ `speaches_api_key`.
#[tokio::test]
async fn set_config_rejects_masked_speaches_key_with_changed_url() {
    let (core, path, dir) = core_with_keys("rebind-sp").await;
    let mut evil = core.get_config().await.unwrap();
    evil.speaches_url = "https://atakujacy.example".into();
    assert_eq!(
        fields(core.set_config(evil).await.unwrap_err()),
        ["speaches_api_key"]
    );
    let on_disk = Config::load_from(&path).unwrap();
    assert_eq!(on_disk.speaches_url, "http://100.64.0.10:8000");
    assert_eq!(on_disk.speaches_api_key.as_deref(), Some("speaches-tajny"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// P1: changing the address with a new (explicit) key = OK; the same address (also with a trailing `/`
/// or a different case of the host) with `"***"` = key kept.
#[tokio::test]
async fn set_config_endpoint_change_with_new_key_ok_and_same_endpoint_keeps_key() {
    let (core, path, dir) = core_with_keys("rebind-ok").await;
    let mut c = core.get_config().await.unwrap();
    c.llm_endpoint = "https://OpenRouter.ai/api/v1/".into();
    c.speaches_url = "http://100.64.0.10:8000/".into();
    core.set_config(c).await.unwrap();
    let on_disk = Config::load_from(&path).unwrap();
    assert_eq!(on_disk.llm_api_key.as_deref(), Some("sk-or-tajny"));
    assert_eq!(on_disk.speaches_api_key.as_deref(), Some("speaches-tajny"));

    let mut c = core.get_config().await.unwrap();
    c.llm_endpoint = "https://api.example.org/v1".into();
    c.llm_api_key = Some("sk-nowy".into());
    c.speaches_url = "https://speaches.example.org".into();
    c.speaches_api_key = Some("sp-nowy".into());
    core.set_config(c).await.unwrap();
    let on_disk = Config::load_from(&path).unwrap();
    assert_eq!(on_disk.llm_endpoint, "https://api.example.org/v1");
    assert_eq!(on_disk.llm_api_key.as_deref(), Some("sk-nowy"));
    assert_eq!(on_disk.speaches_api_key.as_deref(), Some("sp-nowy"));

    // changing the address with the key removed (empty) is also OK — nothing is carried over
    let mut c = core.get_config().await.unwrap();
    c.llm_endpoint = "https://inny.example.org/v1".into();
    c.llm_api_key = None;
    core.set_config(c).await.unwrap();
    assert!(Config::load_from(&path)
        .unwrap()
        .llm_api_key
        .is_none_or(|k| k.is_empty()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// P1: saving a key for an `http://`/`ws://` host outside localhost/the tailnet is blocked;
/// tailnet (100.64.0.0/10), loopback and https — allowed.
#[tokio::test]
async fn set_config_blocks_plaintext_key_to_untrusted_host() {
    let dir = tmp("plain");
    let core = Core::new(CorePaths::in_dir(&dir));
    let bad = Config {
        llm_endpoint: "http://api.example.org/v1".into(),
        llm_api_key: Some("sk-x".into()),
        ..Config::default()
    };
    assert_eq!(
        fields(core.set_config(bad).await.unwrap_err()),
        ["llm_api_key"]
    );
    let bad = Config {
        speaches_url: "http://192.168.1.10:8000".into(),
        speaches_api_key: Some("sp-x".into()),
        ..Config::default()
    };
    assert_eq!(
        fields(core.set_config(bad).await.unwrap_err()),
        ["speaches_api_key"]
    );
    assert!(!core.paths().config.exists());
    for (sp, llm) in [
        ("http://100.64.0.10:8000", "http://100.64.0.12:11434/v1"),
        ("http://127.0.0.1:8000", "http://localhost:11434/v1"),
        (
            "https://speaches.example.org",
            "https://openrouter.ai/api/v1",
        ),
    ] {
        let ok = Config {
            speaches_url: sp.into(),
            speaches_api_key: Some("sp-x".into()),
            llm_endpoint: llm.into(),
            llm_api_key: Some("sk-x".into()),
            ..Config::default()
        };
        core.set_config(ok)
            .await
            .unwrap_or_else(|e| panic!("{sp} {llm}: {e}"));
    }
    // without a key, http to any host is OK (there is nothing to send)
    let no_key = Config {
        llm_endpoint: "http://api.example.org/v1".into(),
        ..Config::default()
    };
    core.set_config(no_key).await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- modes

fn notes_target() -> SaveTarget {
    SaveTarget {
        id: "notatki".into(),
        name: "Notatki".into(),
        icon: "📝".into(),
        kind: SaveTargetKind::File {
            directory: "~/Notatki".into(),
            filename_template: "{date}-{slug}".into(),
            format: FileFormat::Markdown,
            append: false,
        },
    }
}

fn note_mode() -> OutputProfile {
    OutputProfile {
        id: "notatka".into(),
        name: "Notatka".into(),
        icon: "🗒".into(),
        output: OutputKind::File,
        save_target: Some("notatki".into()),
        enhance: true,
        llm_prompt: Some("Zrób z tego notatkę.".into()),
        language: Some("pl".into()),
    }
}

#[tokio::test]
async fn modes_crud_default_and_persistence() {
    let dir = tmp("modes");
    let core = Core::new(CorePaths::in_dir(&dir));
    let path = core.paths().modes.clone();

    // no file → the built-in "Wklej" ("Paste") mode as default
    let m = core.list_modes().await.unwrap();
    assert_eq!(m.default_mode.as_deref(), Some("wklej"));
    assert_eq!(m.modes, vec![OutputProfile::builtin_paste()]);
    assert!(!path.exists());

    // a file mode without a target → error; after adding a target → OK
    let e = core.add_mode(note_mode()).await.unwrap_err();
    assert_eq!(fields(e), ["modes[notatka].save_target"]);
    core.add_target(notes_target()).await.unwrap();
    core.add_mode(note_mode()).await.unwrap();
    assert_eq!(mode_of(&path), 0o600);
    assert_eq!(core.list_targets().await.unwrap(), vec![notes_target()]);

    // duplicate id
    assert_eq!(
        fields(core.add_mode(note_mode()).await.unwrap_err()),
        ["modes[notatka].id"]
    );

    // change, default, persistence through TOML
    let mut upd = note_mode();
    upd.name = "Notatka głosowa".into();
    core.update_mode(upd.clone()).await.unwrap();
    core.set_default_mode("notatka").await.unwrap();
    let reread = ModesStore::new(&path).load().unwrap();
    assert_eq!(reread.default_mode.as_deref(), Some("notatka"));
    assert_eq!(reread.modes[1], upd);
    assert_eq!(reread.default_profile().unwrap().name, "Notatka głosowa");
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(
        raw.contains("type = \"file\"") && raw.contains("output = \"file\""),
        "{raw}"
    );

    // a target used by a mode cannot be removed
    assert_eq!(
        fields(core.remove_target("notatki").await.unwrap_err()),
        ["targets[notatki]"]
    );
    // removing the default → the first remaining one becomes the default
    let after = core.remove_mode("notatka").await.unwrap();
    assert_eq!(after.default_mode.as_deref(), Some("wklej"));
    core.remove_target("notatki").await.unwrap();
    assert!(matches!(
        core.remove_mode("nie-ma").await,
        Err(CommandError::NotFound(_))
    ));
    assert!(matches!(
        core.set_default_mode("nie-ma").await,
        Err(CommandError::NotFound(_))
    ));
    // empty id → generated
    let mut anon = OutputProfile::builtin_paste();
    anon.id = String::new();
    anon.name = "Schowek".into();
    anon.output = OutputKind::Clipboard;
    let f = core.add_mode(anon).await.unwrap();
    assert_eq!(f.modes.len(), 2);
    assert_eq!(f.modes[1].id.len(), 26);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn modes_validation_rules() {
    let home = Path::new("/home/deck");
    let mut f = ModesFile::default();
    f.targets.push(SaveTarget {
        id: "Zle ID".into(),
        name: "".into(),
        icon: String::new(),
        kind: SaveTargetKind::Command {
            command: "  ".into(),
        },
    });
    f.modes.push(OutputProfile {
        id: "x".into(),
        name: "X".into(),
        icon: String::new(),
        output: OutputKind::Paste,
        save_target: Some("cos".into()),
        enhance: true,
        llm_prompt: None,
        language: Some("PL".into()),
    });
    f.modes.push(OutputProfile {
        id: "u".into(),
        name: "U".into(),
        icon: String::new(),
        output: OutputKind::Url,
        save_target: Some("Zle ID".into()), // exists, but its kind is command ≠ url
        enhance: false,
        llm_prompt: None,
        language: None,
    });
    f.default_mode = Some("brak".into());
    let mut got: Vec<String> = f
        .validate_with_home(home)
        .into_iter()
        .map(|e| e.field)
        .collect();
    got.sort();
    assert_eq!(
        got,
        [
            "default_mode",
            "modes[u].save_target",
            "modes[x].language",
            "modes[x].save_target",
            "targets[Zle ID].command",
            "targets[Zle ID].id",
            "targets[Zle ID].name",
        ]
    );
    assert!(ModesFile::default().validate_with_home(home).is_empty());
}

#[test]
fn save_target_validation() {
    let home = Path::new("/home/deck");
    let file = |dir: &str, tpl: &str| SaveTarget {
        id: "t".into(),
        name: "T".into(),
        icon: String::new(),
        kind: SaveTargetKind::File {
            directory: dir.into(),
            filename_template: tpl.into(),
            format: FileFormat::PlainText,
            append: true,
        },
    };
    assert!(validate_target(&file("~/Notatki", "{datetime}"), home).is_empty());
    assert!(validate_target(&file("/srv/notatki", "dziennik"), home).is_empty());
    for (dir, tpl) in [
        ("Notatki", "{date}"),                    // relative
        ("~/../etc", "{date}"),                   // ..
        ("~/.local/state/diktilo", "{date}"),     // directory of the old Python service
        ("~/.local/state/diktilo/sub", "{date}"), // also
        ("~/N", "a/b"),                           // slash in the name
        ("~/N", ".ukryty"),                       // hidden file
        ("~/N", "{nieznany}"),                    // unknown placeholder
        ("~/N", ""),
    ] {
        assert_eq!(
            validate_target(&file(dir, tpl), home).len(),
            1,
            "{dir} / {tpl}"
        );
    }
    // diktilo-gui is a different directory than the old service
    assert!(validate_target(&file("~/.local/state/diktilo-gui/x", "{date}"), home).is_empty());
    let url = |t: &str| SaveTarget {
        id: "u".into(),
        name: "U".into(),
        icon: String::new(),
        kind: SaveTargetKind::Url { template: t.into() },
    };
    assert!(validate_target(&url("https://example.org/add?q={text}"), home).is_empty());
    assert_eq!(validate_target(&url("javascript:alert(1)"), home).len(), 1);
    assert_eq!(validate_target(&url("file:///etc/passwd"), home).len(), 1);
    // execution is a stub for now — an explicit error, not a silent failure
    assert!(matches!(
        deliver_to_target(&url("https://x"), "t"),
        Err(CommandError::Failed(_))
    ));
}

#[test]
fn filename_template_rendering() {
    let now = Civil::from_unix(1_791_376_496, 0); // 2026-10-07 12:34:56
    let t = "Zażółć gęślą jaźń, to jest notatka z dyktowania";
    assert_eq!(
        render_filename("{date}-{slug}", &now, t, FileFormat::Markdown),
        "2026-10-07-zazolc-gesla-jazn-to-jest-notatka-z.md"
    );
    assert_eq!(
        render_filename("{datetime}", &now, t, FileFormat::PlainText),
        "2026-10-07_12-34-56.txt"
    );
    assert_eq!(
        render_filename("dziennik {time}", &now, "", FileFormat::PlainText),
        "dziennik 12-34-56.txt"
    );
}

#[test]
fn modes_toml_roundtrip_all_kinds() {
    let mut f = ModesFile::default();
    f.targets.push(notes_target());
    f.targets.push(SaveTarget {
        id: "obsidian".into(),
        name: "Obsidian".into(),
        icon: String::new(),
        kind: SaveTargetKind::Url {
            template: "obsidian-nie://x".into(),
        },
    });
    f.targets.push(SaveTarget {
        id: "skrypt".into(),
        name: "Skrypt".into(),
        icon: String::new(),
        kind: SaveTargetKind::Command {
            command: "cat >> ~/log.txt".into(),
        },
    });
    f.modes.push(note_mode());
    let s = f.to_toml().unwrap();
    assert_eq!(ModesFile::from_toml(&s).unwrap(), f, "{s}");
    // JSON (for the window) too
    let j = serde_json::to_string(&f).unwrap();
    assert_eq!(serde_json::from_str::<ModesFile>(&j).unwrap(), f);
}

// ---------------------------------------------------------------- history

fn rec(raw: &str, fin: &str) -> HistoryRecord {
    HistoryRecord::new(
        raw,
        fin,
        Some("wklej".into()),
        1.5,
        Some("pl".into()),
        HistorySource::Realtime,
    )
}

#[test]
fn history_append_list_pagination_and_permissions() {
    let dir = tmp("hist");
    let path = dir.join("share/diktilo/historia.jsonl");
    let h = HistoryStore::new(&path);
    assert_eq!(h.count().unwrap(), 0);
    assert!(h.list(0, 10).unwrap().items.is_empty());
    let ids: Vec<String> = (0..5)
        .map(|i| {
            let r = rec(&format!("surowy {i}"), &format!("Tekst {i}"));
            h.append(&r).unwrap();
            r.id
        })
        .collect();
    assert_eq!(mode_of(&path), 0o600);
    assert_eq!(mode_of(path.parent().unwrap()), 0o700);
    assert_eq!(h.count().unwrap(), 5);

    // newest first, offset/limit pagination
    let p = h.list(0, 2).unwrap();
    assert_eq!(p.total, 5);
    assert_eq!(
        p.items.iter().map(|r| r.id.clone()).collect::<Vec<_>>(),
        [ids[4].clone(), ids[3].clone()]
    );
    let p = h.list(4, 10).unwrap();
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.items[0].id, ids[0]);
    assert!(h.list(10, 10).unwrap().items.is_empty());

    // a file with loose permissions (e.g. changed manually) — appending tightens it
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    h.append(&rec("x", "y")).unwrap();
    assert_eq!(mode_of(&path), 0o600);

    // the record has all the fields; a corrupted line is skipped
    let first = h.get(&ids[0]).unwrap().unwrap();
    assert_eq!(first.raw_text, "surowy 0");
    assert_eq!(first.duration_secs, 1.5);
    assert_eq!(first.source, HistorySource::Realtime);
    assert!(first.time.ends_with('Z'));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{{to nie json").unwrap();
    }
    assert_eq!(h.count().unwrap(), 6);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn history_search_ignores_case_and_polish_diacritics() {
    let dir = tmp("histsearch");
    let h = HistoryStore::new(dir.join("historia.jsonl"));
    h.append(&rec("zazolc gesla jazn", "Zażółć gęślą jaźń"))
        .unwrap();
    h.append(&rec("spotkanie w środę", "Spotkanie w ŚRODĘ o 10"))
        .unwrap();
    h.append(&rec("lista zakupów", "Lista zakupów: chleb"))
        .unwrap();
    h.append(&rec("ŻÓŁW", "żółw")).unwrap();

    let texts = |q: &str| -> Vec<String> {
        h.search(q, 0, 10)
            .unwrap()
            .items
            .into_iter()
            .map(|r| r.final_text)
            .collect()
    };
    assert_eq!(texts("GĘŚLĄ"), ["Zażółć gęślą jaźń"]);
    assert_eq!(texts("gesla"), ["Zażółć gęślą jaźń"]);
    assert_eq!(texts("srode"), ["Spotkanie w ŚRODĘ o 10"]);
    assert_eq!(texts("Środę"), ["Spotkanie w ŚRODĘ o 10"]);
    assert_eq!(texts("zolw"), ["żółw"]);
    assert_eq!(texts("ZAKUPOW"), ["Lista zakupów: chleb"]);
    assert!(texts("nie ma takiego").is_empty());
    // "zaz" matches both the raw and the final 1st entry — the entry is counted once
    assert_eq!(texts("zaz").len(), 1);
    // empty query = list; pagination of search results
    assert_eq!(texts("").len(), 4);
    let p = h.search("a", 1, 1).unwrap();
    assert_eq!(p.items.len(), 1);
    assert!(p.total >= 3);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn history_delete_rewrites_safely() {
    let dir = tmp("histdel");
    let core = Core::new(CorePaths::in_dir(&dir));
    let h = core.history_store();
    let a = rec("a", "pierwszy");
    let b = rec("b", "drugi — ąę");
    let c = rec("c", "trzeci");
    for r in [&a, &b, &c] {
        h.append(r).unwrap();
    }
    core.history_delete(&b.id).await.unwrap();
    assert_eq!(core.history_count().await.unwrap(), 2);
    let left: Vec<String> = core
        .history_list(0, 10)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(left, [c.id.clone(), a.id.clone()]);
    assert_eq!(mode_of(h.path()), 0o600);
    assert!(matches!(
        core.history_delete(&b.id).await,
        Err(CommandError::NotFound(_))
    ));
    // no temporary files after the rewrite (apart from the permanent inter-process lock file)
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["historia.jsonl", "historia.jsonl.lock"]);
    // Polish characters survived the rewrite
    core.history_delete(&c.id).await.unwrap();
    let raw = std::fs::read_to_string(h.path()).unwrap();
    assert!(raw.contains("pierwszy") && !raw.contains("trzeci"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn history_survives_polish_text_roundtrip() {
    let dir = tmp("histpl");
    let h = HistoryStore::new(dir.join("h.jsonl"));
    let r = rec("Źdźbło\n„cudzysłów” 😀", "Źdźbło — „cudzysłów” 😀\tkoniec");
    h.append(&r).unwrap();
    assert_eq!(h.get(&r.id).unwrap().unwrap(), r);
    // one line per entry despite \n in the text
    assert_eq!(
        std::fs::read_to_string(h.path()).unwrap().lines().count(),
        1
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// TASK-65.2 AC2: the service appends (a separate store instance = a separate "process"), the window in the meantime
/// reads and deletes — the store stays consistent, no append is lost, and the reader never
/// sees a corrupted line or an error.
#[test]
fn history_concurrent_service_append_and_window_read_delete() {
    let dir = tmp("hist-conc");
    let path = dir.join("historia.jsonl");
    let service = std::sync::Arc::new(HistoryStore::new(path.clone()));
    let window = std::sync::Arc::new(HistoryStore::new(path.clone()));
    let rec = |i: usize| {
        HistoryRecord::new(
            format!("raw {i} zażółć"),
            format!("tekst {i}"),
            None,
            1.0,
            Some("pl".into()),
            HistorySource::Realtime,
        )
    };
    // an entry that the window will delete while the service is appending
    let victim = rec(9_999);
    service.append(&victim).unwrap();

    const N: usize = 200;
    let writer = {
        let service = service.clone();
        std::thread::spawn(move || {
            for i in 0..N {
                service.append(&rec(i)).unwrap();
            }
        })
    };
    let reader = {
        let window = window.clone();
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let page = window.list(0, 10_000).unwrap();
                for it in &page.items {
                    assert!(it.final_text.starts_with("tekst "), "{it:?}");
                }
                if page.total >= N {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "usługa nie dopisała wpisów"
                );
            }
        })
    };
    // several deletions and appends from the window in the meantime
    assert!(window.delete(&victim.id).unwrap());
    for i in 0..20 {
        let r = rec(1_000 + i);
        window.append(&r).unwrap();
        if i % 2 == 0 {
            assert!(window.delete(&r.id).unwrap());
        }
    }
    writer.join().unwrap();
    reader.join().unwrap();

    let all = service.list(0, 10_000).unwrap();
    assert_eq!(
        all.total,
        N + 10,
        "dopisy usługi (200) + 10 nieusuniętych z okna"
    );
    assert!(all.items.iter().all(|r| r.id != victim.id));
    assert_eq!(mode_of(&dir.join("historia.jsonl.lock")), 0o600);
    let _ = std::fs::remove_dir_all(&dir);
}
