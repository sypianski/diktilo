//! Paste probe (TASK-42): `paste_probe [--mode type|ctrl-v|clipboard] [--shortcut ctrl-shift-v] [TEKST]`.
//! Without TEKST (the TEXT argument) it reads stdin. Prints the detected environment and `PasteOutcome`.
//! On the Deck: switch focus to the target window within 5 s (the `--delay` delay).

use std::io::Read;
use std::time::Duration;

use diktilo_core::config::Config;
use diktilo_core::paste::{PasteMode, PasteShortcut, Paster};

#[tokio::main]
async fn main() {
    let mut cfg = Config::load().unwrap_or_default();
    let mut delay = 5u64;
    let mut text: Option<String> = None;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--mode" => {
                cfg.paste_mode = match it.next().as_deref() {
                    Some("type") => PasteMode::Type,
                    Some("ctrl-v") => PasteMode::CtrlV,
                    Some("clipboard") => PasteMode::ClipboardOnly,
                    other => return eprintln!("zły --mode: {other:?}"),
                }
            }
            "--shortcut" => {
                cfg.paste_shortcut = match it.next().as_deref() {
                    Some("ctrl-v") => PasteShortcut::CtrlV,
                    Some("ctrl-shift-v") => PasteShortcut::CtrlShiftV,
                    other => return eprintln!("zły --shortcut: {other:?}"),
                }
            }
            "--delay" => delay = it.next().and_then(|v| v.parse().ok()).unwrap_or(5),
            _ => text = Some(a),
        }
    }
    let text = text.unwrap_or_else(|| {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s).expect("stdin");
        s
    });
    let paster = Paster::from_config(&cfg);
    println!(
        "sesja: {:?}, tryb: {:?}, skrót: {:?}",
        paster.session(),
        cfg.paste_mode,
        cfg.paste_shortcut
    );
    if delay > 0 && cfg.paste_mode != PasteMode::ClipboardOnly {
        println!("czekam {delay} s — ustaw fokus na oknie docelowym…");
        tokio::time::sleep(Duration::from_secs(delay)).await;
    }
    match paster.paste(&text).await {
        Ok(o) => println!("{o:#?}\nporażki: {}", o.failure_summary()),
        Err(e) => println!("BŁĄD: {e}"),
    }
}
