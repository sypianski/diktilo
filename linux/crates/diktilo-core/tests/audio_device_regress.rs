//! Regresje audytu bezpieczeństwa wartości z configu trafiających do argv/plików (po TASK-57).
//!
//! A1: `audio_device` trafia do `arecord -D <ciąg>`; ciągi ALSA z wtyczkami `tee`/`file`
//! zapisują pliki albo WYKONUJĄ polecenia (`tee:null,|polecenie,raw`). Wymagana semantyczna
//! lista dozwolonych w dwóch miejscach: `Config::validate` (zapis z GUI) i
//! `audio::detect_capture_command_in` (przed uruchomieniem podprocesu, niezależnie od źródła).
//! A2: `pad_buttons_file` wskazujący FIFO / urządzenie znakowe nie może zawiesić ani
//! wyczerpać pamięci demona.
//!
//! Testy celowo używają tylko API sprzed poprawki (padały na starym kodzie).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use diktilo_core::api::{Core, CorePaths};
use diktilo_core::audio::detect_capture_command_in;
use diktilo_core::config::Config;
use diktilo_core::error::CommandError;
use diktilo_core::hotkey::pad::ButtonMap;

/// Wektory ataku i nazwy, które MUSZĄ zostać odrzucone.
const BAD: &[&str] = &[
    "tee:null,/tmp/x,raw",
    "tee:null,|touch /tmp/x,raw",
    "file:/tmp/x,raw",
    "file:|cmd",
    "TEE:null,|x",
    " tee:null,|x",
    "plug:tee:null,|x,raw",
    "plug:hw",
    "shm:/tmp/sock,hw",
    "ladspa:x",
    "route:x",
    "dmix:x",
    "asym:x",
    "hw:0,0\n",
    "a|b",
    "hw:CARD=X;rm",
    "hw:CARD=X rm",
    "hw:CARD=\"X\"",
    "hw:{a}",
    "hw:/tmp/x",
    "default:~",
    "$(touch /tmp/x)",
    "`id`",
    "../../etc",
    "/dev/snd/pcmC0D0c",
    "-x",
    "--target=x",
    "a b",
    "a\\b",
    "a;b",
    "a&b",
    "a<b",
    "a>b",
    "a(b)",
    "a'b",
];

/// Prawdziwe nazwy, które muszą przechodzić.
const GOOD: &[&str] = &[
    "default",
    "pulse",
    "pipewire",
    "sysdefault",
    "hw:0,0",
    "HW:0,0",
    "hw:CARD=PCH,DEV=0",
    "plughw:CARD=PCH,DEV=0",
    "sysdefault:CARD=acp5x",
    "dsnoop:CARD=PCH,DEV=0",
    "alsa_input.pci-0000_04_00.5-platform-acp5x_mach.0.HiFi__Internal_Mic__source",
    "alsa_input.pci-0000_04_00.5-platform-acp5x_mach.0.HiFi__hw_acp5x_0__source",
    "bluez_input.C8_24_78_7B_12_95.0",
    "alsa_input.usb-1",
    "42",
    "node@1+x",
];

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-adreg-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Katalog z atrapą jednego narzędzia (tylko istnienie pliku ma znaczenie).
fn fake_bin(tag: &str, tool: &str) -> PathBuf {
    let d = tmp(tag);
    let p = d.join(tool);
    std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    d
}

fn audio_errors(dev: &str) -> usize {
    let cfg = Config {
        audio_device: Some(dev.into()),
        ..Config::default()
    };
    cfg.validate()
        .iter()
        .filter(|e| e.field == "audio_device")
        .count()
}

#[test]
fn validate_rejects_alsa_plugin_and_shell_vectors() {
    for bad in BAD {
        assert_eq!(audio_errors(bad), 1, "powinno być odrzucone: {bad:?}");
    }
    for good in GOOD {
        assert_eq!(audio_errors(good), 0, "powinno przejść: {good:?}");
    }
    // brak urządzenia / pusty napis = domyślny mikrofon
    assert_eq!(audio_errors(""), 0);
    assert!(Config::default().validate().is_empty());
    let long = "a".repeat(257);
    assert_eq!(audio_errors(&long), 1);
    assert_eq!(audio_errors(&"a".repeat(256)), 0);
}

#[test]
fn validate_message_is_polish_with_hint() {
    let cfg = Config {
        audio_device: Some("tee:null,|touch /tmp/x,raw".into()),
        ..Config::default()
    };
    let e = cfg
        .validate()
        .into_iter()
        .find(|e| e.field == "audio_device")
        .expect("błąd audio_device");
    assert!(e.message.contains("pw-cli ls Node"), "{}", e.message);
    assert!(e.message.contains("hw:CARD="), "{}", e.message);
}

/// Miejsce wykonania: każde narzędzie (pw-record, parec, arecord, nadpisanie) odrzuca
/// niebezpieczne urządzenie i NIE zwraca polecenia do uruchomienia.
#[test]
fn detect_capture_command_rejects_unsafe_device_for_every_tool() {
    for tool in ["pw-record", "parec", "arecord"] {
        let d = fake_bin(&format!("det-{tool}"), tool);
        let dirs = std::slice::from_ref(&d);
        for bad in BAD {
            let r = detect_capture_command_in(None, dirs, Some(bad));
            match r {
                Err(e) => assert!(
                    e.to_string().contains("audio_device"),
                    "{tool} {bad:?}: {e}"
                ),
                Ok(cmd) => panic!("{tool}: {bad:?} dało polecenie {:?}", cmd.args),
            }
        }
        for good in GOOD {
            let cmd = detect_capture_command_in(None, dirs, Some(good))
                .unwrap_or_else(|e| panic!("{tool} {good:?}: {e}"));
            assert_eq!(cmd.program, d.join(tool));
            assert!(
                cmd.args
                    .iter()
                    .any(|a| a == good || a == &format!("--device={good}")),
                "{tool} {good:?}: {:?}",
                cmd.args
            );
        }
        // brak urządzenia / pusty napis → bez argumentu urządzenia
        for dev in [None, Some("")] {
            let cmd = detect_capture_command_in(None, dirs, dev).unwrap();
            assert!(
                !cmd.args
                    .iter()
                    .any(|a| a == "--target" || a == "-D" || a.starts_with("--device")),
                "{tool}: {:?}",
                cmd.args
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }
    // nadpisanie narzędzia (DIKTILO_AUDIO_TOOL) też nie dostaje niebezpiecznego argumentu
    for bad in BAD {
        assert!(
            detect_capture_command_in(Some("/x/tool".into()), &[], Some(bad)).is_err(),
            "{bad:?}"
        );
    }
}

/// Config wczytany z pliku (tylko ostrzeżenie przy wczytaniu) i tak nie uruchomi `arecord -D tee:…`.
#[test]
fn unsafe_device_from_config_file_is_blocked_at_exec() {
    let d = tmp("file");
    let path = d.join("config.toml");
    std::fs::write(&path, "audio_device = \"tee:null,|touch /tmp/x,raw\"\n").unwrap();
    let cfg = Config::load_from(&path).expect("wczytanie z ostrzeżeniem");
    let bin = fake_bin("file-bin", "arecord");
    let r = detect_capture_command_in(
        None,
        std::slice::from_ref(&bin),
        cfg.audio_device.as_deref(),
    );
    assert!(r.is_err());
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&bin);
}

/// GUI: `set_config` z niebezpiecznym `audio_device` → `FieldError`, plik bajt w bajt bez zmian.
#[tokio::test]
async fn set_config_rejects_unsafe_audio_device_and_keeps_file() {
    let d = tmp("core");
    let core = Core::new(CorePaths::in_dir(&d));
    core.set_config(Config {
        audio_device: Some("hw:CARD=PCH,DEV=0".into()),
        ..Config::default()
    })
    .await
    .expect("poprawny config zapisany");
    let path = core.paths().config.clone();
    let before = std::fs::read(&path).unwrap();
    for bad in [
        "tee:null,|touch /tmp/x,raw",
        "file:/home/x/.bashrc,raw",
        " tee:null,|x",
    ] {
        let err = core
            .set_config(Config {
                audio_device: Some(bad.into()),
                ..Config::default()
            })
            .await
            .unwrap_err();
        match err {
            CommandError::Invalid(v) => {
                assert_eq!(
                    v.iter().map(|f| f.field.as_str()).collect::<Vec<_>>(),
                    ["audio_device"],
                    "{bad:?}"
                );
            }
            other => panic!("{bad:?}: {other:?}"),
        }
        assert_eq!(
            std::fs::read(&path).unwrap(),
            before,
            "{bad:?}: plik zmieniony"
        );
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// `ButtonMap::load` w osobnym wątku z limitem czasu (stary kod blokował się na FIFO).
fn load_with_timeout(path: &Path) -> Option<ButtonMap> {
    let p = path.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(ButtonMap::load(&p));
    });
    rx.recv_timeout(Duration::from_secs(5)).ok()
}

/// A2: `pad_buttons_file` (edytowalne z GUI) wskazujące FIFO nie wiesza wątku pada.
#[test]
fn pad_buttons_file_fifo_does_not_hang() {
    let d = tmp("fifo");
    let fifo = d.join("przyciski.json");
    let ok = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("brak mkfifo — pomijam");
        return;
    }
    let map = load_with_timeout(&fifo).expect("ButtonMap::load zawisło na FIFO");
    assert_eq!(map.combo_for(None), ButtonMap::default().combo_for(None));
    let _ = std::fs::remove_dir_all(&d);
}

/// A2: urządzenie znakowe (`/dev/zero` = nieskończony odczyt) i plik > 1 MiB → wbudowane.
#[test]
fn pad_buttons_file_device_and_huge_file_fall_back_to_defaults() {
    let map = load_with_timeout(Path::new("/dev/zero")).expect("load /dev/zero zawisło");
    assert_eq!(map.combo_for(None), ButtonMap::default().combo_for(None));
    let d = tmp("huge");
    let f = d.join("przyciski.json");
    let mut body = String::from("{\"domyslnie\": [\"BTN_NORTH\"]}");
    body.push_str(&" ".repeat(2 * 1024 * 1024));
    std::fs::write(&f, body).unwrap();
    let map = load_with_timeout(&f).expect("load zawisło");
    assert_eq!(map.combo_for(None), ButtonMap::default().combo_for(None));
    // zwykły mały plik nadal działa
    std::fs::write(&f, "{\"domyslnie\": [\"BTN_NORTH\"]}").unwrap();
    let map = load_with_timeout(&f).unwrap();
    assert_ne!(map.combo_for(None), ButtonMap::default().combo_for(None));
    let _ = std::fs::remove_dir_all(&d);
}

/// DOKUMENTACJA (nie w domyślnym zestawie): dowód, że bez filtra wektor naprawdę działa na
/// prawdziwym `arecord` — wtyczka `tee` wykonuje `|polecenie` i zapisuje plik. Wszystko
/// w katalogu tymczasowym testu. Uruchom:
/// `cargo test -p diktilo-core --test audio_device_regress arecord_alsa_tee_vector_is_real -- --ignored --nocapture`
#[test]
#[ignore = "uruchamia prawdziwy arecord (ALSA) — tylko dokumentacja wektora ataku"]
fn arecord_alsa_tee_vector_is_real() {
    let Some(arecord) = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join("arecord"))
            .find(|c| c.is_file())
    }) else {
        eprintln!("brak arecord w PATH — pomijam");
        return;
    };
    let d = tmp("arecord-live");
    let marker = d.join("marker");
    let out = d.join("nadpisany");
    let run = |dev: &str| {
        let mut child = std::process::Command::new(&arecord)
            .args([
                "-q", "-f", "S16_LE", "-r", "8000", "-c", "1", "-t", "raw", "-d", "1",
            ])
            .args(["-D", dev])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        for _ in 0..50 {
            if child.try_wait().unwrap().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.kill();
        let _ = child.wait();
    };
    let exec_vec = format!("tee:null,|touch {},raw", marker.display());
    let file_vec = format!("tee:null,{},raw", out.display());
    run(&exec_vec);
    run(&file_vec);
    eprintln!(
        "marker (wykonanie polecenia): {}, plik (zapis): {:?} B",
        marker.exists(),
        std::fs::metadata(&out).map(|m| m.len()).ok()
    );
    assert!(marker.exists(), "ALSA tee nie wykonało polecenia");
    assert!(out.exists(), "ALSA tee nie zapisało pliku");
    // a filtr te wektory odrzuca
    let bin = fake_bin("arecord-live-bin", "arecord");
    for v in [&exec_vec, &file_vec] {
        assert!(detect_capture_command_in(None, std::slice::from_ref(&bin), Some(v)).is_err());
    }
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&bin);
}
