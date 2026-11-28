//! Regresje z przeglądu TASK-57 (F1 — pola wykonywalne configu; pozostałe znaleziska
//! w osobnych sekcjach). Wszystko w katalogach tymczasowych — bez `$HOME`.

use std::path::PathBuf;

use diktilo_core::api::{Core, CorePaths};
use diktilo_core::config::Config;
use diktilo_core::error::{CommandError, FieldError};
use diktilo_core::local_engine::Engine;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-regress-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn invalid(e: CommandError) -> Vec<FieldError> {
    match e {
        CommandError::Invalid(v) => v,
        other => panic!("oczekiwano Invalid, jest {other:?}"),
    }
}

fn fields_of(errs: &[FieldError]) -> Vec<&str> {
    let mut f: Vec<&str> = errs.iter().map(|e| e.field.as_str()).collect();
    f.sort();
    f.dedup();
    f
}

/// Przegląd po TASK-59.9.1: `vocabulary_file` wskazuje plik, którego linie jadą do promptu LLM /
/// transkrypcji. Skompromitowany WebView nie może przez `set_config` wskazać cudzego pliku
/// (np. klucza SSH) ani zmienić jej razem z adresem LLM. Plik configu zostaje bajt w bajt.
#[tokio::test]
async fn set_config_rejects_vocabulary_file_change_and_keeps_file() {
    let dir = tmp("vocab-file");
    let core = Core::new(CorePaths::in_dir(&dir));
    core.set_config(Config::default()).await.unwrap();
    let before = std::fs::read(&core.paths().config).unwrap();

    let mut evil = core.get_config().await.unwrap();
    evil.vocabulary_file = Some("~/.ssh/id_ed25519".into());
    evil.llm_endpoint = "https://zly.example/v1".into();
    let errs = invalid(core.set_config(evil).await.unwrap_err());
    assert!(fields_of(&errs).contains(&"vocabulary_file"), "{errs:?}");
    assert_eq!(
        std::fs::read(&core.paths().config).unwrap(),
        before,
        "config bajt w bajt niezmieniony"
    );

    // Ręcznie wpisany w pliku `vocabulary_file` zostaje: niezmieniona wartość przechodzi.
    let manual = Config {
        vocabulary_file: Some("~/.config/diktilo/slownik.txt".into()),
        ..Config::default()
    };
    manual.save_to(&core.paths().config).unwrap();
    let same = core.get_config().await.unwrap();
    assert_eq!(
        same.vocabulary_file.as_deref(),
        Some("~/.config/diktilo/slownik.txt")
    );
    core.set_config(same).await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Most dla aplikacji (TASK-56): `app_bridge_dir` wskazuje katalog, w którym demon tworzy FIFO i
/// zapisuje wyniki dyktowania — okno nie może go włączyć ani przekierować.
#[tokio::test]
async fn set_config_rejects_app_bridge_dir_change_and_keeps_file() {
    let dir = tmp("bridge-dir");
    let core = Core::new(CorePaths::in_dir(&dir));
    core.set_config(Config::default()).await.unwrap();
    let before = std::fs::read(&core.paths().config).unwrap();

    let mut evil = core.get_config().await.unwrap();
    evil.app_bridge_dir = Some("~/.ssh".into());
    let errs = invalid(core.set_config(evil).await.unwrap_err());
    assert!(fields_of(&errs).contains(&"app_bridge_dir"), "{errs:?}");
    assert_eq!(std::fs::read(&core.paths().config).unwrap(), before);

    // ręcznie wpisany w pliku zostaje: niezmieniona wartość przechodzi
    let manual = Config {
        app_bridge_dir: Some("~/.local/state/diktilo".into()),
        ..Config::default()
    };
    manual.save_to(&core.paths().config).unwrap();
    let same = core.get_config().await.unwrap();
    assert_eq!(same.app_bridge_dir.as_deref(), Some("~/.local/state/diktilo"));
    core.set_config(same).await.unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- F1

/// F1: skompromitowany WebView nie może przez `set_config` wskazać programu do uruchomienia
/// (`engine = "local"` + `local_server_path` = dowolny plik). Plik configu zostaje bajt w bajt.
#[tokio::test]
async fn f1_set_config_rejects_local_server_path_change_and_keeps_file() {
    let dir = tmp("f1-exec");
    let core = Core::new(CorePaths::in_dir(&dir));
    core.set_config(Config::default()).await.unwrap();
    let before = std::fs::read(&core.paths().config).unwrap();

    let mut evil = core.get_config().await.unwrap();
    evil.engine = Engine::Local;
    evil.local_server_path = "/tmp/dowolny-program".into();
    let errs = invalid(core.set_config(evil).await.unwrap_err());
    assert_eq!(fields_of(&errs), ["local_server_path"], "{errs:?}");
    let msg = &errs[0].message;
    assert!(
        msg.contains("program") && msg.contains("config.toml"),
        "komunikat po polsku z podpowiedzią: {msg}"
    );
    assert_eq!(
        std::fs::read(&core.paths().config).unwrap(),
        before,
        "config bajt w bajt niezmieniony"
    );

    // Bez pliku configu (zapisany = domyślny) — tak samo, plik nie powstaje.
    let dir2 = tmp("f1-exec-nofile");
    let core2 = Core::new(CorePaths::in_dir(&dir2));
    let evil = Config {
        local_server_path: "whisper-zly".into(),
        ..Config::default()
    };
    assert_eq!(
        fields_of(&invalid(core2.set_config(evil).await.unwrap_err())),
        ["local_server_path"]
    );
    assert!(!core2.paths().config.exists());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

/// F1: niezmieniony `local_server_path` przechodzi; `engine` da się przełączać z GUI.
#[tokio::test]
async fn f1_unchanged_server_path_ok_and_engine_switchable() {
    let dir = tmp("f1-ok");
    let core = Core::new(CorePaths::in_dir(&dir));
    // Ręcznie ustawiona ścieżka w pliku (jak użytkownik w edytorze).
    std::fs::write(
        &core.paths().config,
        "local_server_path = \"~/bin/whisper-server\"\n",
    )
    .unwrap();
    let mut c = core.get_config().await.unwrap();
    assert_eq!(c.local_server_path, "~/bin/whisper-server");
    c.engine = Engine::Local;
    c.local_model = "~/modele/ggml-small.bin".into();
    core.set_config(c.clone()).await.unwrap();
    let saved = Config::load_from(&core.paths().config).unwrap();
    assert_eq!(saved.engine, Engine::Local);
    assert_eq!(saved.local_server_path, "~/bin/whisper-server");
    c.engine = Engine::Speaches;
    core.set_config(c).await.unwrap();
    assert_eq!(
        Config::load_from(&core.paths().config).unwrap().engine,
        Engine::Speaches
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// F1: eksperyment z przeglądu — teraz `validate()` nie jest pusta dla złych ścieżek/portu,
/// a złe formaty ścieżek są odrzucane.
#[test]
fn f1_validate_exec_paths_and_port() {
    let e = |toml: &str| {
        let c = Config::from_toml(toml).unwrap();
        let v = c.validate();
        fields_of(&v)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let none: Vec<String> = Vec::new();
    // poprawne
    assert_eq!(e("local_server_path = \"whisper-server\"\n"), none);
    assert_eq!(e("local_server_path = \"/opt/w/whisper-server\"\n"), none);
    assert_eq!(e("local_server_path = \"~/bin/whisper-server\"\n"), none);
    assert_eq!(e("local_model = \"/m/ggml-small.bin\"\n"), none);
    assert_eq!(e("pad_buttons_file = \"~/pad.json\"\n"), none);
    assert_eq!(e("pad_buttons_file = \"\"\n"), none);
    assert_eq!(e("local_port = 1024\n"), none);
    assert_eq!(e("local_port = 65535\n"), none);
    // ścieżka względna z ukośnikiem, `..`, znaki sterujące
    for bad in [
        "bin/whisper-server",
        "./whisper-server",
        "/opt/../tmp/x",
        "~/a/../../b",
        "/a\u{7}b",
        "",
        "~",
    ] {
        let t = format!("local_server_path = {}\n", toml_str(bad));
        assert_eq!(e(&t), ["local_server_path"], "{bad:?}");
    }
    for bad in ["ggml.bin", "m/ggml.bin", "/m/../ggml.bin", "/m\nx.bin", ""] {
        let t = format!("local_model = {}\n", toml_str(bad));
        assert_eq!(e(&t), ["local_model"], "{bad:?}");
    }
    for bad in ["pad.json", "/x/../pad.json", "/x\tpad.json"] {
        let t = format!("pad_buttons_file = {}\n", toml_str(bad));
        assert_eq!(e(&t), ["pad_buttons_file"], "{bad:?}");
    }
    for bad in [0u32, 80, 1023, 8177] {
        assert_eq!(e(&format!("local_port = {bad}\n")), ["local_port"], "{bad}");
    }
    // argument danych (audio_device → `--target`/`-D`) nie może udawać opcji
    assert_eq!(e("audio_device = \"-x\"\n"), ["audio_device"]);
    assert_eq!(e("audio_device = \"alsa_input.usb-1\"\n"), none);
}

/// Napis TOML w cudzysłowie (znaki sterujące jako `\uXXXX`).
fn toml_str(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------- F9

/// F9: dwa demony (CLI + okno) — drugi nie dostaje blokady `daemon.lock`, błąd po polsku z pid.
#[test]
fn f9_second_daemon_lock_rejected_until_released() {
    use diktilo_core::daemon_lock::{DaemonLock, DaemonLockError, DAEMON_LOCK_FILE};
    use std::os::unix::fs::PermissionsExt;
    let dir = tmp("f9-lock").join("stan");
    let first = DaemonLock::acquire_in(&dir).expect("pierwszy demon");
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join(DAEMON_LOCK_FILE)), 0o600);
    match DaemonLock::acquire_in(&dir) {
        Err(e @ DaemonLockError::Busy { .. }) => {
            let DaemonLockError::Busy { pid } = &e else {
                unreachable!()
            };
            assert_eq!(*pid, Some(std::process::id()));
            let msg = e.to_string();
            assert!(
                msg.contains("diktilo już działa") && msg.contains(&std::process::id().to_string()),
                "{msg}"
            );
        }
        other => panic!("drugi demon powinien być odrzucony: {other:?}"),
    }
    drop(first);
    let again = DaemonLock::acquire_in(&dir).expect("po zwolnieniu można wystartować");
    drop(again);
    let _ = std::fs::remove_dir_all(dir.parent().unwrap());
}

/// F9: stary/uszkodzony plik blokady (po awarii, bez flock) nie blokuje startu.
#[test]
fn f9_stale_or_garbage_lock_file_does_not_block() {
    use diktilo_core::daemon_lock::{DaemonLock, DAEMON_LOCK_FILE};
    let dir = tmp("f9-stale");
    std::fs::write(dir.join(DAEMON_LOCK_FILE), b"\xff\xfe nie-pid \n999999999").unwrap();
    let l = DaemonLock::acquire_in(&dir).expect("stary plik nie blokuje");
    let s = std::fs::read_to_string(dir.join(DAEMON_LOCK_FILE)).unwrap();
    assert_eq!(s.trim(), std::process::id().to_string());
    drop(l);
    let _ = std::fs::remove_dir_all(&dir);
}

/// F9: blokada nie trafia do katalogu starej usługi Python (`~/.local/state/diktilo`).
#[test]
fn f9_lock_refuses_legacy_state_dir() {
    use diktilo_core::daemon_lock::DaemonLock;
    let home = tmp("f9-legacy");
    let legacy = home.join(".local/state/diktilo");
    assert!(DaemonLock::acquire_in_with_home(&legacy, &home).is_err());
    assert!(!legacy.join("daemon.lock").exists());
    let _ = std::fs::remove_dir_all(&home);
}

// ---------------------------------------------------------------- F3

fn hrec(text: &str) -> diktilo_core::history::HistoryRecord {
    diktilo_core::history::HistoryRecord::new(
        text,
        text,
        Some("wklej".into()),
        1.0,
        Some("pl".into()),
        diktilo_core::history::HistorySource::Realtime,
    )
}

/// F3: ENOSPC/awaria w trakcie dopisu zostawia ułamek linii bez `\n` — następny rekord nie
/// może się do niego przykleić (inaczej przepadają oba).
#[test]
fn f3_append_after_torn_line_keeps_next_record() {
    use diktilo_core::history::HistoryStore;
    let dir = tmp("f3-torn");
    let path = dir.join("historia.jsonl");
    let h = HistoryStore::new(&path);
    h.append(&hrec("pierwszy")).unwrap();
    h.append(&hrec("drugi")).unwrap();
    // symulacja przerwanego zapisu: obcięcie w połowie drugiego rekordu
    let full = std::fs::read(&path).unwrap();
    let first_end = full.iter().position(|&b| b == b'\n').unwrap() + 1;
    let cut = first_end + (full.len() - first_end) / 2;
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(cut as u64)
        .unwrap();
    h.append(&hrec("trzeci")).unwrap();
    let page = h.list(0, 10).unwrap();
    let texts: Vec<&str> = page.items.iter().map(|r| r.final_text.as_str()).collect();
    assert_eq!(texts, ["trzeci", "pierwszy"], "nowy rekord przeżywa");
    assert_eq!(h.count().unwrap(), 2);
    h.append(&hrec("czwarty")).unwrap();
    assert_eq!(h.count().unwrap(), 3);
    let s = std::fs::read_to_string(&path).unwrap();
    assert!(!s.contains("\n\n"), "bez podwójnych separatorów: {s:?}");
    assert!(s.ends_with('\n'));
    let _ = std::fs::remove_dir_all(&dir);
}

/// F3: pusty plik i plik kończący się `\n` — bez dodatkowych separatorów.
#[test]
fn f3_append_to_empty_and_clean_file_no_extra_newlines() {
    use diktilo_core::history::HistoryStore;
    let dir = tmp("f3-clean");
    let path = dir.join("historia.jsonl");
    std::fs::write(&path, b"").unwrap();
    let h = HistoryStore::new(&path);
    h.append(&hrec("a")).unwrap();
    let s = std::fs::read_to_string(&path).unwrap();
    assert!(
        !s.starts_with('\n') && s.ends_with('\n') && s.lines().count() == 1,
        "{s:?}"
    );
    h.append(&hrec("b")).unwrap();
    let s = std::fs::read_to_string(&path).unwrap();
    assert_eq!(s.lines().count(), 2);
    assert!(!s.contains("\n\n"), "{s:?}");
    assert_eq!(h.count().unwrap(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- F2

/// Serwer HTTP jednym strzałem: na każde połączenie odpowiada `resp`; zlicza połączenia
/// i zapamiętuje, czy przyszedł nagłówek `Authorization`.
async fn one_shot_server(
    resp: String,
) -> (
    String,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let auth = std::sync::Arc::new(AtomicBool::new(false));
    let (h, a) = (hits.clone(), auth.clone());
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            h.fetch_add(1, Ordering::SeqCst);
            let mut buf = vec![0u8; 64 * 1024];
            let mut got = Vec::new();
            // nagłówki wystarczą (ciało nieistotne)
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                match tokio::time::timeout(std::time::Duration::from_secs(2), s.read(&mut buf))
                    .await
                {
                    Ok(Ok(n)) if n > 0 => got.extend_from_slice(&buf[..n]),
                    _ => break,
                }
            }
            if String::from_utf8_lossy(&got)
                .to_ascii_lowercase()
                .contains("\r\nauthorization:")
            {
                a.store(true, Ordering::SeqCst);
            }
            let _ = s.write_all(resp.as_bytes()).await;
            let _ = s.shutdown().await;
        }
    });
    (base, hits, auth)
}

fn redirect_to(location: &str) -> String {
    format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

/// F2: speaches batch i LLM nie podążają za przekierowaniem (307 na inny port) — drugi serwer
/// nie widzi żadnego żądania (ani klucza API); błąd HTTP po polsku.
#[tokio::test]
async fn f2_api_clients_do_not_follow_redirects_with_key() {
    use std::sync::atomic::Ordering;
    let ok = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"text\":\"x\"}".to_owned();
    let (evil, evil_hits, evil_auth) = one_shot_server(ok).await;
    let (redir, redir_hits, redir_auth) =
        one_shot_server(redirect_to(&format!("{evil}/v1/audio/transcriptions"))).await;

    // LLM
    let cfg = Config {
        llm_endpoint: format!("{redir}/v1"),
        llm_model: "m".into(),
        llm_api_key: Some("sk-tajny".into()),
        ..Config::default()
    };
    let llm = diktilo_core::enhance::LlmClient::from_config(&cfg)
        .unwrap()
        .unwrap();
    let err = llm.complete("tekst").await.expect_err("307").to_string();
    assert!(err.contains("przekierowa"), "{err}");
    assert_eq!(
        evil_hits.load(Ordering::SeqCst),
        0,
        "LLM: drugi serwer bez żądań"
    );

    // speaches batch
    let mut rc = diktilo_core::realtime::RealtimeConfig::new(&redir, "m");
    rc.api_key = Some("tajny-klucz".into());
    rc.batch_timeout = std::time::Duration::from_secs(5);
    let err = diktilo_core::realtime::transcribe_batch(&rc, &[0i16; 2400])
        .await
        .expect_err("przekierowanie nie jest sukcesem")
        .to_string();
    assert!(err.contains("przekierowa"), "błąd po polsku: {err}");
    assert_eq!(redir_hits.load(Ordering::SeqCst), 2);
    assert!(
        redir_auth.load(Ordering::SeqCst),
        "klucz poszedł tylko do skonfigurowanego adresu"
    );

    assert_eq!(
        evil_hits.load(Ordering::SeqCst),
        0,
        "drugi serwer nie widzi żadnego żądania"
    );
    assert!(!evil_auth.load(Ordering::SeqCst));
}

// ---------------------------------------------------------------- F5

/// F5: cel `command` to argv bez powłoki (pierwszy token = program, tekst na stdin) —
/// walidacja strukturalna: niepusty, bez znaków sterujących (nowa linia nie przemyci drugiego
/// polecenia, gdyby ktoś kiedyś przekazał go do powłoki).
#[test]
fn f5_command_target_structural_validation() {
    use diktilo_core::modes::{validate_target, SaveTarget, SaveTargetKind};
    let home = std::path::Path::new("/home/u");
    let t = |cmd: &str| SaveTarget {
        id: "cmd".into(),
        name: "Polecenie".into(),
        icon: String::new(),
        kind: SaveTargetKind::Command {
            command: cmd.into(),
        },
    };
    assert!(validate_target(&t("notify-send Diktilo"), home).is_empty());
    assert!(validate_target(&t("/usr/bin/tee -a /tmp/x.txt"), home).is_empty());
    for bad in [
        "",
        "   ",
        "echo a\nrm -rf ~",
        "echo a\r",
        "a\u{0}b",
        "x\u{1b}[31m",
    ] {
        let e = validate_target(&t(bad), home);
        assert_eq!(e.len(), 1, "{bad:?}: {e:?}");
        assert_eq!(e[0].field, "targets[cmd].command");
    }
}

// ---------------------------------------------------------------- F6

/// F6: błąd `przyciski.json` (np. `pad_buttons_file` wskazuje cudzy plik) nie niesie treści
/// pliku — tylko rodzaj błędu i pozycję (to trafia do logu).
#[test]
fn f6_pad_buttons_error_does_not_leak_file_content() {
    use diktilo_core::hotkey::pad::ButtonMap;
    for text in [
        r#"{"domyslnie": "SEKRET-root:x:0:0"}"#,
        r#"{"aplikacje": {"konsole": "SEKRET-hash"}}"#,
        "SEKRET-root:x:0:0:root:/root:/bin/bash",
        r#"{"domyslnie": ["BTN_NORTH"], "SEKRET"#,
    ] {
        let e = ButtonMap::from_json(text).expect_err(text);
        assert!(!e.contains("SEKRET"), "{e}");
        assert!(e.contains("linia"), "{e}");
    }
}
