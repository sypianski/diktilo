//! Test wykrywania narzędzia przechwytywania (zmienia `PATH` i `DIKTILO_AUDIO_TOOL`).
//! Celowo w OSOBNEJ binarce testowej (= osobny proces): `set_var` w binarce
//! wielowątkowej to wyścig danych, a podmieniony `PATH` psuł inne testy spawnujące `sh`
//! (B10). Tu jest dokładnie jeden test, więc nic nie działa równolegle.

use diktilo_core::audio::Recorder;

async fn drain(rec: &mut Recorder) -> Vec<Vec<i16>> {
    let mut chunks = Vec::new();
    while let Some(c) = rec.recv().await {
        chunks.push(c);
    }
    chunks
}

#[tokio::test]
async fn detect_uses_env_override_and_reports_missing_tools() {
    let dir = std::env::temp_dir().join(format!("diktilo-audio-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let tool = dir.join("fake-rec");
    std::fs::write(&tool, "#!/bin/sh\nprintf '\\001\\000\\002\\000'\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::env::set_var("DIKTILO_AUDIO_TOOL", &tool);
    let mut rec = Recorder::start(None).unwrap();
    let all: Vec<i16> = drain(&mut rec).await.into_iter().flatten().collect();
    assert_eq!(all, vec![1, 2]);
    std::env::remove_var("DIKTILO_AUDIO_TOOL");

    // Pusty PATH → czytelny błąd.
    let old = std::env::var_os("PATH");
    std::env::set_var("PATH", &dir);
    let err = Recorder::start(Some("jakies-urzadzenie"))
        .err()
        .expect("powinien być błąd");
    assert!(err.to_string().contains("pw-record"), "{err}");
    if let Some(p) = old {
        std::env::set_var("PATH", p);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
