//! TASK-55: pojedyncza instancja okna — blokada + gniazdo „show”.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use diktilo_tauri_glue::single_instance::{acquire, Instance, LOCK_FILE, SOCKET_FILE};

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-glue-si-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[test]
fn second_instance_asks_primary_to_show_window() {
    let dir = tmp("show");
    let Instance::Primary(p) = acquire(&dir).unwrap() else {
        panic!("pierwsza instancja powinna być główna");
    };
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(p.socket_path().ends_with(SOCKET_FILE));
    let (tx, rx) = mpsc::channel();
    p.listen(move || tx.send(()).unwrap()).unwrap();

    for _ in 0..2 {
        assert!(matches!(acquire(&dir).unwrap(), Instance::Secondary));
        rx.recv_timeout(Duration::from_secs(5))
            .expect("główna instancja nie dostała `show`");
    }
}

#[test]
fn garbage_on_socket_does_not_trigger_show() {
    let dir = tmp("garbage");
    let Instance::Primary(p) = acquire(&dir).unwrap() else {
        panic!()
    };
    let sock = p.socket_path().to_path_buf();
    let (tx, rx) = mpsc::channel();
    p.listen(move || tx.send(()).unwrap()).unwrap();
    let mut s = UnixStream::connect(&sock).unwrap();
    s.write_all(b"exec rm -rf ~\n").unwrap();
    drop(s);
    let mut s = UnixStream::connect(&sock).unwrap();
    s.write_all(&[b'x'; 64]).unwrap();
    drop(s);
    assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
}

#[test]
fn stale_socket_after_crash_is_replaced() {
    let dir = tmp("stale");
    std::fs::create_dir_all(&dir).unwrap();
    // pozostałość po awarii: gniazdo-plik bez nasłuchu i niezablokowany plik blokady
    std::fs::write(dir.join(SOCKET_FILE), b"").unwrap();
    std::fs::write(dir.join(LOCK_FILE), b"").unwrap();
    let first = acquire(&dir).unwrap();
    assert!(matches!(first, Instance::Primary(_)));
    drop(first); // zwolnienie blokady = koniec procesu głównego
    assert!(matches!(acquire(&dir).unwrap(), Instance::Primary(_)));
}
