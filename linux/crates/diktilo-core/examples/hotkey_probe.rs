//! Global shortcut probe (TASK-41): picks a backend like the app does and prints the raw
//! Pressed/Released events and the push-to-talk machine actions (Start/Stop).
//!
//! ```bash
//! cargo run --example hotkey_probe                         # shortcut/mode/backend from the config
//! cargo run --example hotkey_probe -- --backend evdev F9
//! cargo run --example hotkey_probe -- --backend portal --mode toggle "Ctrl+Alt+Space"
//! ```
//! Ctrl+C quits. `RUST_LOG=debug` shows the details of the backend choice.

use std::sync::Arc;
use std::time::Instant;

use diktilo_core::config::Config;
use diktilo_core::enhance::SystemClock;
use diktilo_core::hotkey::{
    machine, select_backend, BackendPreference, HotkeyMode, HotkeySpec, PttConfig, PttMachine,
};
use tokio::sync::mpsc;

fn usage() -> ! {
    eprintln!(
        "użycie: hotkey_probe [--backend auto|portal|evdev] [--mode push_to_talk|toggle] [SKRÓT]"
    );
    std::process::exit(2)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut cfg = Config::load()?;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--backend" => {
                cfg.hotkey_backend = match args.next().as_deref() {
                    Some("auto") => BackendPreference::Auto,
                    Some("portal") => BackendPreference::Portal,
                    Some("evdev") => BackendPreference::Evdev,
                    _ => usage(),
                }
            }
            "--mode" => {
                cfg.hotkey_mode = match args.next().as_deref() {
                    Some("push_to_talk" | "ptt") => HotkeyMode::PushToTalk,
                    Some("toggle") => HotkeyMode::Toggle,
                    _ => usage(),
                }
            }
            "-h" | "--help" => usage(),
            s if s.starts_with('-') => usage(),
            s => cfg.hotkey = s.to_owned(),
        }
    }

    let spec = HotkeySpec::parse(&cfg.hotkey)?;
    println!(
        "skrót: {spec} (evdev kod {}, portal \"{}\"), tryb {:?}, backend {:?}",
        spec.key_code,
        spec.xdg_trigger(),
        cfg.hotkey_mode,
        cfg.hotkey_backend
    );
    let backend = select_backend(cfg.hotkey_backend, &spec).await?;
    println!(
        "backend: {} — wciskaj skrót (Ctrl+C kończy)",
        backend.name()
    );
    let mut stream = backend.start(spec).await?;

    let t0 = Instant::now();
    let (ev_tx, ev_rx) = mpsc::channel(64);
    let (act_tx, mut act_rx) = mpsc::channel(16);
    tokio::spawn(machine::run(
        ev_rx,
        PttMachine::new(PttConfig::from_config(&cfg)),
        Arc::new(SystemClock),
        act_tx,
    ));
    loop {
        tokio::select! {
            ev = stream.recv() => match ev {
                Some(ev) => {
                    println!("{:>9.3}s  zdarzenie {ev:?}", t0.elapsed().as_secs_f64());
                    let _ = ev_tx.send(ev).await;
                }
                None => {
                    println!("backend zakończył strumień (odłączone urządzenie / szyna?)");
                    break;
                }
            },
            Some(a) = act_rx.recv() => {
                println!("{:>9.3}s  akcja     {a:?}", t0.elapsed().as_secs_f64());
            }
        }
    }
    Ok(())
}
