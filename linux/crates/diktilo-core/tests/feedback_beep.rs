//! TASK-50: sound signals — ready-made WAVs with a lead-in, calling the player (fake pw-play)
//! with a timeout, mapping notifications to sounds, notifier combiner.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use diktilo_core::app::beep::{ensure_sounds, wav_bytes, Player, Sound, LEAD_IN_MS, SAMPLE_RATE};
use diktilo_core::app::{BeepNotifier, CompositeNotifier, MockNotifier, Notification, Notifier};
use diktilo_core::hotkey::StopReason;
use diktilo_core::media::MediaGate;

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

/// RMS of the samples in dBFS.
fn rms_dbfs(samples: &[i16]) -> f64 {
    let sum: f64 = samples.iter().map(|v| (*v as f64).powi(2)).sum();
    20.0 * ((sum / samples.len() as f64).sqrt() / 32768.0).log10()
}

fn samples_of(wav: &[u8]) -> Vec<i16> {
    wav[44..]
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect()
}

#[test]
fn wav_header_lead_in_length_and_level() {
    assert_eq!(Sound::ALL.len(), 7);
    for s in Sound::ALL {
        let w = wav_bytes(s);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(&w[36..40], b"data");
        assert_eq!(u16::from_le_bytes(w[22..24].try_into().unwrap()), 1, "mono");
        assert_eq!(
            u32::from_le_bytes(w[24..28].try_into().unwrap()),
            SAMPLE_RATE,
            "{s:?}"
        );
        let data_len = u32::from_le_bytes(w[40..44].try_into().unwrap()) as usize;
        assert_eq!(w.len(), 44 + data_len);
        assert_eq!(
            u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize,
            w.len() - 8
        );
        let samples = samples_of(&w);
        let lead = (SAMPLE_RATE * LEAD_IN_MS / 1000) as usize;
        // length = lead-in silence + the sound from the file
        assert_eq!(samples.len(), lead + s.pcm().len(), "{s:?}");
        // the beginning is silence (wakes the BT speaker), then the sound is heard
        assert!(samples[..lead].iter().all(|v| *v == 0), "{s:?}: cisza na początku");
        let body = &samples[lead..];
        assert!(body.iter().any(|v| v.abs() > 1500), "{s:?}: niesłyszalny");
        // the new sounds are quiet (RMS about −24 dBFS) and short (≤ 300 ms), unlike the old sine waves
        let db = rms_dbfs(body);
        assert!((-27.0..=-21.0).contains(&db), "{s:?}: RMS {db:.1} dBFS");
        assert!(body.iter().all(|v| v.abs() < 12_000), "{s:?}: za głośny szczyt");
        assert!(s.duration_ms() <= 300, "{s:?}: {} ms", s.duration_ms());
        // edges without clicks
        assert!(body[0].abs() < 300 && body[body.len() - 1].abs() < 300, "{s:?}");
    }
}

#[test]
fn sounds_are_distinct_and_start_rises() {
    for (i, a) in Sound::ALL.iter().enumerate() {
        for b in &Sound::ALL[i + 1..] {
            assert_ne!(a.pcm(), b.pcm(), "{a:?} i {b:?} brzmią tak samo");
            assert_ne!(a.file_name(), b.file_name());
        }
    }
    // start rises: more zero crossings in the second half than in the first
    let pcm = Sound::Start.pcm();
    let zc = |x: &[i16]| x.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
    let (first, second) = pcm.split_at(pcm.len() / 2);
    assert!(zc(second) > zc(first), "start ma iść w górę");
    // the error is longer and lower than "ready"
    assert!(Sound::Error.duration_ms() > Sound::Done.duration_ms());
}

#[test]
fn ensure_sounds_private_permissions_and_idempotent() {
    let d = tmp("perm").join("dzwieki");
    // a parent directory with loose permissions does not get in the way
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

#[test]
fn ensure_sounds_overwrites_stale_file_of_the_same_size() {
    // after a sound change the new file may be the same length as the old one — the content is what counts
    let d = tmp("stale").join("dzwieki");
    let files = ensure_sounds(&d).unwrap();
    let (_, start) = files.iter().find(|(s, _)| *s == Sound::Start).unwrap();
    let want = std::fs::read(start).unwrap();
    std::fs::write(start, vec![7u8; want.len()]).unwrap();
    ensure_sounds(&d).unwrap();
    assert_eq!(std::fs::read(start).unwrap(), want);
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
    // TASK-70 AC2: a stop due to the limit sounds different from a normal one, approaching the limit has
    // its own signal, and splitting into segments (continuous buffer) is silent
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
    // cancelling from the window has its own sound (it used to be silent)
    assert_eq!(m(&Notification::Cancelled), Some(Sound::Cancel));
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
            clipboard: true,
            llm_error: None
        }),
        Some(Sound::Done)
    );
    assert_eq!(
        m(&Notification::ClipboardOnly {
            preview: "x".into(),
            reason: None,
            partial: false
        }),
        Some(Sound::Done)
    );
    // a failed segment is heard although recording continues
    assert_eq!(
        m(&Notification::SegmentFailed { error: "x".into(), saved: None }),
        Some(Sound::Error)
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
    let gate = Arc::new(MediaGate::new());
    let beep =
        BeepNotifier::with_gate(&d.join("snd"), Player::new(vec![d.join("bin")]), gate).unwrap();
    let mock = MockNotifier::new();
    let comp = CompositeNotifier::new(vec![Arc::new(mock.clone()), Arc::new(beep)]);
    comp.notify(&Notification::RecordingStarted { queued: 0 });
    comp.notify(&Notification::Pasted {
        preview: "a".into(),
        tool: "xdotool".into(),
        clipboard: true,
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

// ---- music paused by Diktilo signals recording by itself ----

/// Notifications in order: start, stop, cancel, ready (signalled by the music) and error,
/// limit warning and limit stop (always play).
fn all_notifications() -> Vec<Notification> {
    vec![
        Notification::RecordingStarted { queued: 0 },
        Notification::Processing { reason: StopReason::User },
        Notification::Cancelled,
        Notification::Pasted { preview: "a".into(), tool: "xdotool".into(), clipboard: true, llm_error: None },
        Notification::NothingRecognized,
        Notification::LimitApproaching { remaining_secs: 15 },
        Notification::Processing { reason: StopReason::Timeout },
    ]
}

/// Notifier with a fake `pw-play` that appends the file name to a log.
fn beep_with_log(tag: &str, gate: Arc<MediaGate>) -> (BeepNotifier, PathBuf) {
    let d = tmp(tag);
    let log = d.join("calls.log");
    install(
        &d,
        "pw-play",
        &format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"{}\"\n", log.display()),
    );
    let beep =
        BeepNotifier::with_gate(&d.join("snd"), Player::new(vec![d.join("bin")]), gate).unwrap();
    (beep, log)
}

/// Names of the played files, sorted; waits for `n` entries, then a little longer, to
/// catch any surplus ones.
fn played(log: &std::path::Path, n: usize) -> Vec<String> {
    let read = || -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(|l| l.rsplit('/').next().unwrap().to_string())
            .collect();
        v.sort();
        v
    };
    let end = Instant::now() + Duration::from_secs(5);
    while read().len() < n && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(400));
    read()
}

#[test]
fn paused_music_silences_start_stop_cancel_done_but_not_error_warn_limit() {
    let gate = Arc::new(MediaGate::new());
    gate.enable();
    gate.engaged(true); // the media thread paused the music
    let (beep, log) = beep_with_log("music-on", gate.clone());
    for n in all_notifications() {
        beep.notify(&n);
    }
    assert_eq!(
        played(&log, 3),
        vec!["blad.wav", "limit-blisko.wav", "limit.wav"],
        "tylko błąd, ostrzeżenie o limicie i stop z limitu"
    );
    // the music comes back during recognition (`release`), but the recording's result stays:
    // "gotowe" ("ready") after the music resumes is still skipped
    gate.released();
    assert!(gate.paused());
    let (beep, log) = beep_with_log("music-released", gate);
    beep.notify(&Notification::Pasted { preview: "a".into(), tool: "t".into(), clipboard: true, llm_error: None });
    beep.notify(&Notification::Processing { reason: StopReason::User });
    assert!(played(&log, 0).is_empty());
}

#[test]
fn nothing_paused_or_media_off_keeps_every_sound() {
    for (tag, enabled, paused) in [("nothing", true, false), ("off", false, true)] {
        let gate = Arc::new(MediaGate::new());
        if enabled {
            gate.enable();
        }
        gate.engaged(paused); // `off`: gate disabled (pause_media = false) — state ignored
        let (beep, log) = beep_with_log(tag, gate);
        for n in all_notifications() {
            beep.notify(&n);
        }
        assert_eq!(
            played(&log, 7),
            vec![
                "blad.wav",
                "cancel.wav",
                "gotowe.wav",
                "limit-blisko.wav",
                "limit.wav",
                "start.wav",
                "stop.wav"
            ],
            "{tag}"
        );
    }
}

#[test]
fn start_sound_waits_for_media_decision_without_blocking_the_caller() {
    // race: `engage` is still in progress when the "start" notification arrives
    let gate = Arc::new(MediaGate::new());
    gate.enable();
    gate.released(); // new recording: undecided
    let (beep, log) = beep_with_log("race-paused", gate.clone());
    let t0 = Instant::now();
    beep.notify(&Notification::RecordingStarted { queued: 0 });
    assert!(t0.elapsed() < Duration::from_millis(100), "notify() blokuje pętlę demona");
    std::thread::sleep(Duration::from_millis(80));
    gate.engaged(true); // music paused right after the notification
    assert!(played(&log, 0).is_empty(), "start przy zatrzymanej muzyce nie gra");

    // the same, but `engage` did not pause anything → start plays
    let gate = Arc::new(MediaGate::new());
    gate.enable();
    let (beep, log) = beep_with_log("race-free", gate.clone());
    beep.notify(&Notification::RecordingStarted { queued: 0 });
    std::thread::sleep(Duration::from_millis(80));
    gate.engaged(false);
    assert_eq!(played(&log, 1), vec!["start.wav"]);
}

#[test]
fn start_sound_plays_after_timeout_when_media_thread_is_silent() {
    // the media thread does not respond (e.g. a hung busctl): we do not lose the signal
    let gate = Arc::new(MediaGate::new());
    gate.enable();
    gate.released();
    let (beep, log) = beep_with_log("race-timeout", gate);
    beep.notify(&Notification::RecordingStarted { queued: 0 });
    assert_eq!(played(&log, 1), vec!["start.wav"]);
}

#[test]
fn music_signals_flags() {
    for s in [Sound::Start, Sound::Stop, Sound::Cancel, Sound::Done] {
        assert!(s.music_signals(), "{s:?}");
    }
    for s in [Sound::Error, Sound::Warn, Sound::Limit] {
        assert!(!s.music_signals(), "{s:?}");
    }
}

#[test]
fn media_gate_resolution_and_staleness() {
    let g = MediaGate::new();
    assert!(!g.enabled() && !g.paused());
    assert!(!g.paused_after_engage(Duration::from_millis(1)), "wyłączona bramka nie czeka");
    g.enable();
    g.engaged(true);
    assert!(g.paused() && g.paused_after_engage(Duration::from_millis(1)));
    // next recording: after `release` the old result does not decide the start (it waits until the limit)
    g.released();
    assert!(g.paused(), "wynik poprzedniego nagrania zostaje dla dźwięków końca");
    let t0 = Instant::now();
    assert!(!g.paused_after_engage(Duration::from_millis(60)));
    assert!(t0.elapsed() >= Duration::from_millis(55));
    g.engaged(false);
    assert!(!g.paused());
}
