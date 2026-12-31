//! Gaming mode probe on the Steam Deck (TASK-50):
//! `gamescope_probe [--delay SEK] [--beep] [TEKST]` (default 5 s, text „Test diktilo zażółć 😀”).
//! Prints the chosen gamescope display, the class of the focused window and types the text through
//! `xdotool` (clipboard first) exactly as the daemon does in `paste_mode = "xdotool_gamescope"`.
//! `--beep` additionally plays three signals (start/stop/error). On the Deck in Gaming mode
//! run it from SSH / a terminal in the background and, within the delay, switch focus to the target window.

use std::collections::HashMap;
use std::time::Duration;

use diktilo_core::app::beep::{ensure_sounds, Player};
use diktilo_core::paste::{
    gamescope_display, gamescope_focused_class, PasteMode, PasteShortcut, Paster,
};

#[tokio::main]
async fn main() {
    let mut delay = 5u64;
    let mut beep = false;
    let mut text = "Test diktilo zażółć gęślą jaźń 😀".to_string();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--delay" => delay = it.next().and_then(|v| v.parse().ok()).unwrap_or(5),
            "--beep" => beep = true,
            _ => text = a,
        }
    }
    let raw = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<_> = std::env::split_paths(&raw).collect();

    if beep {
        let player = Player::from_env();
        println!("odtwarzacz: {:?}", player.detect());
        match diktilo_core::paths::state_dir()
            .map(|d| d.join("dzwieki"))
            .map(|d| ensure_sounds(&d))
        {
            Some(Ok(files)) => {
                for (s, p) in files {
                    println!("{s:?} -> {}", p.display());
                    if let Err(e) = player.play(&p) {
                        println!("  błąd: {e}");
                    }
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            }
            other => println!("dźwięki niedostępne: {other:?}"),
        }
    }

    println!("Przełącz fokus na okno docelowe — start za {delay} s…");
    tokio::time::sleep(Duration::from_secs(delay)).await;
    let display = gamescope_display(&dirs);
    let class = gamescope_focused_class(&dirs, display);
    println!("wyświetlacz: {display}, klasa okna: {class:?}");

    let paster = Paster::new(
        PasteMode::XdotoolGamescope,
        PasteShortcut::CtrlV,
        std::env::vars().collect::<HashMap<_, _>>(),
        dirs,
    );
    match paster.paste(&text).await {
        Ok(o) => println!("wynik: {o:#?}"),
        Err(e) => println!("błąd: {e}"),
    }
}
