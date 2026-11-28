//! TASK-50: sygnały dźwiękowe — generowanie WAV, wywołanie odtwarzacza (fałszywy pw-play)
//! z limitem czasu, mapowanie powiadomień na dźwięki, łącznik notifierów.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use diktilo_core::app::beep::{ensure_sounds, wav_bytes, Player, Sound, LEAD_IN_MS, SAMPLE_RATE};
use diktilo_core::app::{BeepNotifier, CompositeNotifier, MockNotifier, Notification, Notifier};
use diktilo_core::hotkey::StopReason;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("diktilo-beep-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn install(dir: &std::path::Path, name: &str, body: &str) {
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let p = dir.join("bin").join(name);
    std::fs::write(&p, body).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn wav_header_length_and_melody() {
    for s in Sound::ALL {
        let w = wav_bytes(s);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(&w[36..40], b"data");
        let data_len = u32::from_le_bytes(w[40..44].try_into().unwrap()) as usize;
        assert_eq!(w.len(), 44 + data_len);
        assert_eq!(
            u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize,
            w.len() - 8
        );
        // długość = suma nut (z ciszą na początku), mono 16 bit
        let ms: u32 = s.notes().iter().map(|n| n.1).sum();
        let want = (SAMPLE_RATE as u64 * ms as u64 / 1000) as usize * 2;
        assert!(data_len.abs_diff(want) <= 2 * s.notes().len() * 2, "{s:?}");
        // początek to cisza (budzi głośnik BT), potem słychać ton
        let samples: Vec<i16> = w[44..]
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect();
        let lead = (SAMPLE_RATE * LEAD_IN_MS / 1000) as usize;
        assert!(samples[..lead].iter().all(|v| *v == 0), "{s:?}: cisza na początku");
        assert!(samples[lead..].iter().any(|v| v.abs() > 8000), "{s:?}: za cicho");
    }
}

#[test]
fn melodies_are_distinct_and_directional() {
    let f = |s: Sound| -> Vec<u32> { s.notes().iter().map(|n| n.0).filter(|f| *f > 0).collect() };
    let (start, stop) = (f(Sound::Start), f(Sound::Stop));
    assert!(start[0] < start[1], "start rośnie");
    assert!(stop[0] > stop[1], "stop maleje");
    let all: Vec<Vec<u32>> = Sound::ALL.iter().map(|s| f(*s)).collect();
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            assert_ne!(a, b);
        }
    }
    assert!(Sound::Error.freq() < Sound::Stop.freq());
}

#[test]
fn ensure_sounds_private_permissions_and_idempotent() {
    let d = tmp("perm").join("dzwieki");
    // katalog nadrzędny z luźnymi uprawnieniami nie przeszkadza
    let files = ensure_sounds(&d).unwrap();
    assert_eq!(files.len(), Sound::ALL.len());
    let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&d), 0o700);
    for (_, p) in &files {
        assert_eq!(mode(p), 0o600, "{p:?}");
        assert_eq!(&std::fs::read(p).unwrap()[0..4], b"RIFF");
    }
    ensure_sounds(&d).unwrap();
}

fn wait_for(path: &std::path::Path) -> String {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if let Ok(s) = std::fs::read_to_string(path) {
            if !s.is_empty() {
                return s;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("brak {path:?}");
}

#[test]
fn player_calls_pw_play_with_file_and_prefers_it() {
    let d = tmp("play");
    let log = d.join("pw.log");
    install(
        &d,
        "pw-play",
        &format!("#!/bin/sh\nprintf '%s' \"$*\" > \"{}\"\n", log.display()),
    );
    install(&d, "aplay", "#!/bin/sh\nexit 1\n");
    let p = Player::new(vec![d.join("bin")]);
    assert!(p.detect().unwrap().ends_with("pw-play"));
    p.play(std::path::Path::new("/x/start.wav")).unwrap();
    assert_eq!(wait_for(&log), "/x/start.wav");
}

#[test]
fn player_missing_tool_is_error_and_aplay_gets_q() {
    let d = tmp("noplay");
    let p = Player::new(vec![d.join("bin")]);
    assert!(p.play(std::path::Path::new("/x.wav")).is_err());
    let log = d.join("a.log");
    install(
        &d,
        "aplay",
        &format!("#!/bin/sh\nprintf '%s' \"$*\" > \"{}\"\n", log.display()),
    );
    p.play(std::path::Path::new("/x.wav")).unwrap();
    assert_eq!(wait_for(&log), "-q /x.wav");
}

#[test]
fn hanging_player_is_killed_after_timeout_without_blocking() {
    let d = tmp("hang");
    let pidf = d.join("pid");
    install(
        &d,
        "pw-play",
        &format!(
            "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 60\n",
            pidf.display()
        ),
    );
    let p = Player::new(vec![d.join("bin")]).with_timeout(Duration::from_millis(300));
    let t0 = Instant::now();
    p.play(std::path::Path::new("/x.wav")).unwrap();
    assert!(t0.elapsed() < Duration::from_millis(250), "play() blokuje");
    let pid: i32 = wait_for(&pidf).trim().parse().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let alive = std::path::Path::new(&format!("/proc/{pid}")).exists()
            && !std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map(|s| s.contains(") Z "))
                .unwrap_or(true);
        if !alive {
            break;
        }
        assert!(Instant::now() < end, "proces nie został zabity");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn notification_to_sound_mapping() {
    let m = BeepNotifier::sound_for;
    assert_eq!(
        m(&Notification::RecordingStarted { queued: 0 }),
        Some(Sound::Start)
    );
    assert_eq!(
        m(&Notification::Processing {
            reason: StopReason::User
        }),
        Some(Sound::Stop)
    );
    // TASK-70 AC2: stop z powodu limitu brzmi inaczej niż zwykły, zbliżanie się do limitu ma
    // własny sygnał, a cięcie na odcinki (ciągły bufor) jest ciche
    assert_eq!(
        m(&Notification::Processing {
            reason: StopReason::Timeout
        }),
        Some(Sound::Limit)
    );
    assert_ne!(Sound::Limit, Sound::Stop);
    assert_eq!(
        m(&Notification::LimitApproaching { remaining_secs: 15 }),
        Some(Sound::Warn)
    );
    assert_eq!(m(&Notification::SegmentSplit { part: 2 }), None);
    assert_eq!(m(&Notification::NothingRecognized), Some(Sound::Error));
    assert_eq!(
        m(&Notification::AudioFailed { error: "x".into() }),
        Some(Sound::Error)
    );
    assert_eq!(
        m(&Notification::TranscriptionFailed {
            error: "x".into(),
            saved: None
        }),
        Some(Sound::Error)
    );
    assert_eq!(
        m(&Notification::PasteFailed {
            error: "x".into(),
            preview: "y".into(),
            saved: None
        }),
        Some(Sound::Error)
    );
    assert_eq!(
        m(&Notification::Pasted {
            preview: "x".into(),
            tool: "t".into(),
            llm_error: None
        }),
        Some(Sound::Done)
    );
    assert_eq!(
        m(&Notification::ClipboardOnly {
            preview: "x".into(),
            reason: None
        }),
        Some(Sound::Done)
    );
}

#[test]
fn beep_notifier_plays_matching_file_and_composite_calls_both() {
    let d = tmp("comp");
    let log = d.join("calls.log");
    install(
        &d,
        "pw-play",
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"{}\"\n",
            log.display()
        ),
    );
    let beep = BeepNotifier::new(&d.join("snd"), Player::new(vec![d.join("bin")])).unwrap();
    let mock = MockNotifier::new();
    let comp = CompositeNotifier::new(vec![Arc::new(mock.clone()), Arc::new(beep)]);
    comp.notify(&Notification::RecordingStarted { queued: 0 });
    comp.notify(&Notification::Pasted {
        preview: "a".into(),
        tool: "xdotool".into(),
        llm_error: None,
    });
    comp.notify(&Notification::NothingRecognized);
    assert_eq!(mock.all().len(), 3, "łącznik przekazuje wszystko");
    let end = Instant::now() + Duration::from_secs(5);
    let lines = loop {
        let s = std::fs::read_to_string(&log).unwrap_or_default();
        if s.lines().count() >= 3 || Instant::now() > end {
            break s;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut got: Vec<&str> = lines
        .lines()
        .map(|l| l.rsplit('/').next().unwrap())
        .collect();
    got.sort();
    assert_eq!(
        got,
        vec!["blad.wav", "gotowe.wav", "start.wav"],
        "Pasted = sygnał „gotowe”"
    );
}
