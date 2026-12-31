//! Gamepad probe (TASK-49): prints the detected pads (DualSense evdev, the Deck's hidraw controller),
//! the button sets from `przyciski.json`, and then every press: the button name,
//! all held buttons, the class of the focused window and whether the combo closed
//! (START/STOP on hold, PRZEŁĄCZ (toggle) for a combo in toggle mode — as in the daemon).
//!
//! ```bash
//! cargo run -p diktilo-core --example pad_probe                    # ~/.config/diktilo/przyciski.json
//! cargo run -p diktilo-core --example pad_probe -- --buttons /tmp/p.json
//! ```
//! Ctrl+C quits. It blocks nothing (no EVIOCGRAB) — it can run alongside the old service.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{mpsc, Arc};

use diktilo_core::focus;
use diktilo_core::hotkey::pad::{
    btn_name, check_readable, default_buttons_path, detect, open_device, spawn_reader, ButtonMap,
    PadMatcher,
};
use diktilo_core::hotkey::{HotkeyEvent, HotkeyMode};

fn names(codes: &BTreeSet<u16>) -> String {
    let v: Vec<String> = codes
        .iter()
        .map(|c| btn_name(*c).map_or_else(|| format!("#{c}"), str::to_owned))
        .collect();
    if v.is_empty() {
        "(wyłączony)".into()
    } else {
        v.join("+")
    }
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let mut args = std::env::args().skip(1);
    let mut buttons: Option<PathBuf> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--buttons" => buttons = args.next().map(PathBuf::from),
            _ => {
                eprintln!("użycie: pad_probe [--buttons PLIK.json]");
                std::process::exit(2);
            }
        }
    }
    let path = buttons.or_else(default_buttons_path);
    let map = path.as_deref().map(ButtonMap::load).unwrap_or_default();
    println!(
        "przyciski: {}",
        path.as_ref()
            .map_or("(brak ścieżki)".into(), |p| p.display().to_string())
    );
    println!("  domyślnie (Deck): {}", names(&map.deck_default));
    println!("  domyślnie (pad): {}", names(&map.default));
    let mut apps: Vec<_> = map.apps.iter().collect();
    apps.sort();
    for (app, combo) in apps {
        println!("  {app}: {}", names(combo));
    }

    let display = focus::focused_display();
    println!(
        "fokus: wyświetlacz {} klasa {}",
        display.as_deref().unwrap_or("(nie gamescope — $DISPLAY)"),
        focus::focused_class(display.as_deref()).unwrap_or_else(|| "?".into())
    );

    let found = detect();
    if found.is_empty() {
        println!("nie wykryto pada (DualSense / kontroler Decka)");
        return Ok(());
    }
    for d in &found {
        println!("wykryto: {}", d.label());
    }
    let devices = check_readable(found)?;

    let (tx, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    for d in devices {
        let file = open_device(&d)?;
        println!("czytam: {}", d.label());
        spawn_reader(d, file, tx.clone(), stop.clone(), || {})?;
    }
    drop(tx);
    println!("wciskaj przyciski (Ctrl+C kończy)…");

        // as in the daemon: hold for the "trzymaj" (hold) mode, toggle (TASK-88) for the "przelacznik" (toggle) mode
    let mut matcher = PadMatcher::new(map, HotkeyMode::PushToTalk).with_hold(true);
    for p in rx {
        let mut class = None;
        if p.lost {
            println!("{}: odłączony, puszczam {}", p.device.display(), btn_name(p.code).unwrap_or("?"));
            matcher.on_release(p.code);
            continue;
        }
        if !p.pressed {
            let events = matcher.on_release_at(p.code, p.at, p.kind);
            if events.contains(&HotkeyEvent::Released) {
                println!("{}: puszczone → STOP", p.device.display());
            } else if events.contains(&HotkeyEvent::Tap) {
                println!("{}: {} puszczone → STUKNIĘCIE, PRZEŁĄCZ (start/stop)", p.device.display(), btn_name(p.code).unwrap_or("?"));
            }
            continue; // otherwise the probe shows only presses and taps
        }
        let events = matcher.on_press_from(p.kind, p.code, &p.down, p.at, || {
            class = focus::focused_class(focus::focused_display().as_deref());
            class.clone()
        });
        let verdict = match events.first() {
            Some(HotkeyEvent::Pressed) => " → START",
            Some(HotkeyEvent::Released) => " → STOP",
            Some(HotkeyEvent::Tap) => " → PRZEŁĄCZ (start/stop)",
            None => "",
        };
        println!(
            "{}: {} (trzymane: {}){}{}",
            p.device.display(),
            btn_name(p.code).unwrap_or("?"),
            names(&p.down),
            class.map(|c| format!(" [okno: {c}]")).unwrap_or_default(),
            verdict
        );
    }
    println!("wszystkie pady odłączone");
    Ok(())
}
