//! Punkt wejścia `diktilo` (TASK-43): demon push-to-talk i narzędzia pomocnicze.
//! Argumenty parsowane ręcznie (bez dodatkowych zależności).

use std::path::PathBuf;
use std::process::ExitCode;

use diktilo_core::app::{App, AppDeps, Notification, Notifier, NotifySend};
use diktilo_core::config::{config_path, Config};
use diktilo_core::hotkey::{select_backend_for, HotkeySpec};
use tracing::{error, info, warn};

const HELP: &str = "\
diktilo — dyktowanie push-to-talk (speaches + LLM) dla Linuksa / Steam Decka

UŻYCIE:
  diktilo [run] [--print-config]     uruchom demona (domyślnie)
  diktilo record-test [S] [PLIK]     nagraj S sekund (domyślnie 5) do WAV
                                     (domyślnie /tmp/diktilo-test.wav)
  diktilo config-path                wypisz ścieżkę pliku konfiguracji
  diktilo media-test [S]             zatrzymaj odtwarzacze i wycisz gry na S sekund (domyślnie 4),
                                     potem przywróć (test pause_media / duck_percent)
  diktilo overlay-probe              pokaż, gdzie nakładka usiądzie na polu tekstowym Herdra
                                     (okno z fokusem w Konsole; do kalibracji overlay_herdr_*)
  diktilo retranscribe <ID>          rozpoznaj ponownie zachowane nagranie wpisu historii <ID>
                                     (nagrania/<ID>.wav obok historia.jsonl; kawałkami ≤ 30 s,
                                     z usuwaniem pętli powtórzeń) i wypisz tekst na stdout
  diktilo --version                  wypisz wersję
  diktilo --help                     ta pomoc

Konfiguracja: ~/.config/diktilo/config.toml (albo $DIKTILO_CONFIG); przykład:
docs/config.example.toml. Logi: RUST_LOG=debug diktilo run.
";

enum Cmd {
    Run { print_config: bool },
    RecordTest { secs: u32, path: PathBuf },
    ConfigPath,
    OverlayProbe,
    MediaTest { secs: u64 },
    Retranscribe { id: String },
    Help,
    Version,
}

fn parse_args(args: &[String]) -> Result<Cmd, String> {
    let mut it = args.iter().map(String::as_str);
    match it.next() {
        None | Some("run") => {
            let mut print_config = false;
            for a in it {
                match a {
                    "--print-config" => print_config = true,
                    other => return Err(format!("nieznany argument: {other}")),
                }
            }
            Ok(Cmd::Run { print_config })
        }
        Some("--print-config") => Ok(Cmd::Run { print_config: true }),
        Some("record-test") => {
            let secs = match it.next() {
                Some(s) => s
                    .parse::<u32>()
                    .ok()
                    .filter(|s| (1..=600).contains(s))
                    .ok_or_else(|| format!("niepoprawna liczba sekund: {s} (1–600)"))?,
                None => 5,
            };
            let path = it
                .next()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/tmp/diktilo-test.wav"));
            if let Some(extra) = it.next() {
                return Err(format!("nieznany argument: {extra}"));
            }
            Ok(Cmd::RecordTest { secs, path })
        }
        Some("config-path") => Ok(Cmd::ConfigPath),
        Some("overlay-probe") => Ok(Cmd::OverlayProbe),
        Some("media-test") => {
            let secs = match it.next() {
                None => 4,
                Some(s) => s.parse::<u64>().ok().filter(|n| (1..=60).contains(n)).ok_or("S musi być liczbą 1–60")?,
            };
            Ok(Cmd::MediaTest { secs })
        }
        Some("retranscribe") => {
            let id = it
                .next()
                .ok_or("podaj id wpisu historii: diktilo retranscribe <ID>")?
                .to_owned();
            if let Some(extra) = it.next() {
                return Err(format!("nieznany argument: {extra}"));
            }
            Ok(Cmd::Retranscribe { id })
        }
        Some("-h" | "--help" | "help") => Ok(Cmd::Help),
        Some("-V" | "--version") => Ok(Cmd::Version),
        Some(other) => Err(format!("nieznane polecenie: {other}")),
    }
}

fn load_config() -> anyhow::Result<(PathBuf, Config)> {
    let path = config_path()?;
    if !path.exists() {
        warn!(
            path = %path.display(),
            "brak pliku konfiguracji — używam wartości domyślnych (przykład: docs/config.example.toml)"
        );
    }
    let cfg = Config::load_from(&path)
        .map_err(|e| anyhow::anyhow!("błąd konfiguracji {}: {e}", path.display()))?;
    Ok((path, cfg))
}

const HOTKEY_HINTS: &str = "\
Podpowiedzi:
  - KDE/GNOME (Wayland): portal GlobalShortcuts wymaga sesji graficznej i D-Bus
    (uruchom z terminala w trybie Desktop, nie przez ssh); hotkey_backend = \"portal\".
  - evdev: użytkownik musi należeć do grupy input — na Decku
    `sudo usermod -aG input deck` i ponowne zalogowanie; hotkey_backend = \"evdev\".
  - Diagnostyka: `cargo run --example hotkey_probe -- --backend evdev F9`.";

async fn run_daemon(print_config: bool) -> anyhow::Result<()> {
    let (path, cfg) = load_config()?;
    if print_config {
        println!("# {}", path.display());
        print!("{}", cfg.to_toml_masked()?);
        return Ok(());
    }
    info!(path = %path.display(), speaches_url = %cfg.speaches_url, hotkey = %cfg.hotkey, "diktilo: start");

    let spec = HotkeySpec::parse(&cfg.hotkey)
        .map_err(|e| anyhow::anyhow!("niepoprawny skrót `{}`: {e}", cfg.hotkey))?;
    // F9: jeden demon naraz (CLI albo okno) — blokada PRZED wyborem backendu skrótu.
    let lock =
        diktilo_core::daemon_lock::DaemonLock::acquire().map_err(|e| anyhow::anyhow!("{e}"))?;
    let backend = match select_backend_for(&cfg, &spec).await {
        Ok(b) => b,
        Err(e) => {
            error!("nie udało się uruchomić skrótu globalnego: {e}\n{HOTKEY_HINTS}");
            NotifySend::new().notify(&Notification::HotkeyFailed {
                error: format!("{e}"),
            });
            anyhow::bail!("brak backendu skrótu");
        }
    };
    let bridge_dir = cfg.app_bridge_path();
    let overlay_on = cfg.overlay;
    let (media_on, duck_percent) = (cfg.pause_media, cfg.duck_percent);
    let overlay_opts = diktilo_core::overlay::Options {
        herdr_host: cfg.overlay_herdr_host.clone(),
        chrome: cfg.overlay_herdr_chrome,
        grid_origin: cfg.overlay_grid_origin,
        map_settle_ms: cfg.overlay_map_settle_ms,
    };
    // panel fidbeku rysuje nakładka: bez niej odbiorca komunikatów znika, a fidbek działa dalej
    let (fidbek_opts, fidbek_panel) = match cfg.fidbek.then(|| diktilo_core::fidbek::Options::from_config(&cfg)) {
        Some(opts) => {
            let (opts, panel) = opts.with_panel();
            (Some(opts), overlay_on.then_some(panel))
        }
        None => (None, None),
    };
    let deps = AppDeps::from_config(cfg, backend)?;
    let mut app = App::new(deps).with_daemon_lock(lock);
    // historia (TASK-65.2): usługa zapisuje wyniki do magazynu, który czyta okno
    match diktilo_core::api::CorePaths::from_env() {
        Ok(paths) => {
            info!(history = %paths.history.display(), "historia: zapis wyników włączony");
            app = diktilo_core::api::attach_history(app, &paths);
        }
        Err(e) => warn!("historia wyłączona (brak ścieżek danych): {e}"),
    }
    // most dla aplikacji (Ludilo, Spektilo): stato.json + kolejka ctl, tylko gdy włączony w configu
    let mut bridge = None;
    let mut fidbek = None;
    if bridge_dir.is_some() || overlay_on || media_on || fidbek_opts.is_some() {
        let (events_tx, events_rx) = diktilo_core::api::event_channel();
        // pauza odtwarzaczy i wyciszanie gier na czas nagrania (ten sam strumień zdarzeń)
        if media_on {
            diktilo_core::media::spawn(events_tx.subscribe(), duck_percent);
        }
        // nakładka na ekranie (gamescope) czyta ten sam strumień zdarzeń co most
        if overlay_on {
            diktilo_core::overlay::spawn_with_notes(
                diktilo_core::overlay::DEFAULT_DISPLAY,
                events_tx.subscribe(),
                overlay_opts,
                fidbek_panel,
            );
        }
        // komendy dla demona (z mostu i z fidbeku): jeden odbiorca, nadawców może być wielu
        let control_tx = if bridge_dir.is_some() || fidbek_opts.is_some() {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            app = app.with_control(rx);
            Some(tx)
        } else {
            None
        };
        if let (Some(opts), Some(tx)) = (fidbek_opts, control_tx.clone()) {
            // fidbek głosowy (TASK-64): L5+R5 → zrzut ekranu + uwaga do folderu Syncthinga
            fidbek = Some(diktilo_core::fidbek::spawn(opts, events_tx.subscribe(), tx));
        }
        app = app.with_events(events_tx);
        if let (Some(dir), Some(tx)) = (bridge_dir, control_tx) {
            bridge = Some(tokio::spawn(diktilo_core::stato::run(dir, events_rx, tx)));
        }
    }
    let res = app.run(shutdown_signal()).await;
    if let Some(task) = bridge {
        task.abort();
    }
    if let Some(task) = fidbek {
        task.abort();
    }
    res?;
    Ok(())
}

/// SIGINT (Ctrl+C) albo SIGTERM (systemd, kill).
async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    match signal(SignalKind::terminate()) {
        Ok(mut term) => {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => info!("SIGINT"),
                _ = term.recv() => info!("SIGTERM"),
            }
        }
        Err(e) => {
            warn!("brak obsługi SIGTERM: {e}");
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

async fn record_test(secs: u32, path: PathBuf) -> anyhow::Result<()> {
    let (_, cfg) = load_config()?;
    println!(
        "Nagrywam {secs} s (urządzenie: {}) do {} — mów teraz…",
        cfg.audio_device.as_deref().unwrap_or("domyślne"),
        path.display()
    );
    let n = diktilo_core::audio::record_to_wav(cfg.audio_device.as_deref(), secs, &path).await?;
    println!(
        "Zapisano {n} próbek ({:.1} s, 24 kHz mono): {}",
        n as f64 / diktilo_core::audio::TARGET_RATE as f64,
        path.display()
    );
    Ok(())
}

/// `diktilo media-test [S]`: to samo, co demon robi na czas nagrania, bez nagrywania.
fn media_test(secs: u64) -> anyhow::Result<()> {
    use diktilo_core::focus::SystemRunner;
    use diktilo_core::media::Media;
    let (_, cfg) = load_config()?;
    let mut media = Media::new(&SystemRunner, cfg.duck_percent, None);
    media.engage();
    println!("zatrzymane/wyciszone na {secs} s (pause_media = {}, duck_percent = {})", cfg.pause_media, cfg.duck_percent);
    std::thread::sleep(std::time::Duration::from_secs(secs));
    media.release();
    println!("przywrócone");
    Ok(())
}

/// `diktilo overlay-probe`: to samo, co nakładka robi przy starcie nagrania w Konsole, ale
/// z wydrukiem pośrednich wyników (siatka terminala, układ Herdra, pole w pikselach).
fn overlay_probe() -> anyhow::Result<()> {
    use diktilo_core::focus::{self, SystemRunner};
    use diktilo_core::overlay::{anchor, herdr};
    let (_, cfg) = load_config()?;
    let Some(host) = cfg.overlay_herdr_host.as_deref() else {
        anyhow::bail!("ustaw overlay_herdr_host w config.toml (np. \"myvps\")");
    };
    println!("klasa okna z fokusem: {:?}", focus::focused_app_class_with(&SystemRunner));
    let grid = anchor::probe_grid(&SystemRunner, focus::APP_DISPLAY, cfg.overlay_grid_origin);
    println!("siatka terminala: {grid:?}");
    let layout = herdr::query(&SystemRunner, host);
    println!("układ Herdra ({host}): {layout:?}");
    if let (Some(g), Some(l)) = (grid, layout) {
        let field = l
            .input
            .and_then(|i| anchor::field_for(&g, l.pane, l.area, i, cfg.overlay_herdr_chrome));
        println!("pole tekstowe w pikselach: {field:?}");
    }
    Ok(())
}

/// `diktilo retranscribe <id>` (TASK-70 AC5): zachowany WAV wpisu historii → ponowne
/// rozpoznanie (large-v3 przez korekto, gdy jest; inaczej batch speaches / silnik lokalny)
/// kawałkami ≤ 30 s z usuwaniem pętli. Tekst na stdout; historia bez zmian.
async fn retranscribe(id: String) -> anyhow::Result<()> {
    let (_, cfg) = load_config()?;
    let paths = diktilo_core::api::CorePaths::from_env()?;
    let store = diktilo_core::recordings::RecordingStore::new(
        diktilo_core::recordings::dir_beside(&paths.history),
        cfg.recordings_keep as usize,
        cfg.recordings_max_mb.saturating_mul(1024 * 1024),
    );
    let (rate, pcm) = store.load(&id)?;
    if rate != diktilo_core::audio::TARGET_RATE {
        anyhow::bail!(
            "nagranie {id}: {rate} Hz, oczekiwano {} Hz",
            diktilo_core::audio::TARGET_RATE
        );
    }
    if let Ok(Some(rec)) = diktilo_core::history::HistoryStore::new(paths.history.clone()).get(&id)
    {
        // bez tekstu w logu — tylko metadane wpisu
        info!(time = %rec.time, secs = rec.duration_secs, utterance = ?rec.utterance, part = ?rec.part, "wpis historii");
    }
    let realtime = diktilo_core::app::realtime_config(&cfg);
    let res = diktilo_core::app::retranscribe(&realtime, &pcm).await;
    if let Some(engine) = &realtime.local {
        engine.shutdown();
    }
    println!("{}", res?);
    Ok(())
}

fn main() -> ExitCode {
    // logi na stderr — stdout zostaje dla `--print-config` / `config-path`
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match parse_args(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("nie można uruchomić runtime'u tokio: {e}");
            return ExitCode::FAILURE;
        }
    };
    let res = match cmd {
        Cmd::Help => {
            print!("{HELP}");
            Ok(())
        }
        Cmd::Version => {
            println!("diktilo {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Cmd::ConfigPath => config_path()
            .map(|p| println!("{}", p.display()))
            .map_err(Into::into),
        Cmd::OverlayProbe => overlay_probe(),
        Cmd::MediaTest { secs } => media_test(secs),
        Cmd::RecordTest { secs, path } => rt.block_on(record_test(secs, path)),
        Cmd::Retranscribe { id } => rt.block_on(retranscribe(id)),
        Cmd::Run { print_config } => rt.block_on(run_daemon(print_config)),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(a: &[&str]) -> Result<Cmd, String> {
        parse_args(&a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_commands() {
        assert!(matches!(
            p(&[]),
            Ok(Cmd::Run {
                print_config: false
            })
        ));
        assert!(matches!(
            p(&["run"]),
            Ok(Cmd::Run {
                print_config: false
            })
        ));
        assert!(matches!(
            p(&["run", "--print-config"]),
            Ok(Cmd::Run { print_config: true })
        ));
        assert!(matches!(p(&["config-path"]), Ok(Cmd::ConfigPath)));
        assert!(matches!(p(&["--help"]), Ok(Cmd::Help)));
        assert!(matches!(p(&["--version"]), Ok(Cmd::Version)));
        assert!(matches!(p(&["-V"]), Ok(Cmd::Version)));
        match p(&["record-test", "3", "/tmp/x.wav"]) {
            Ok(Cmd::RecordTest { secs, path }) => {
                assert_eq!(secs, 3);
                assert_eq!(path, PathBuf::from("/tmp/x.wav"));
            }
            _ => panic!(),
        }
        assert!(matches!(
            p(&["record-test"]),
            Ok(Cmd::RecordTest { secs: 5, .. })
        ));
        assert!(p(&["record-test", "0"]).is_err());
        assert!(p(&["run", "--nope"]).is_err());
        assert!(p(&["foo"]).is_err());
    }

    #[test]
    fn parses_retranscribe() {
        match p(&["retranscribe", "01JABCDEF"]) {
            Ok(Cmd::Retranscribe { id }) => assert_eq!(id, "01JABCDEF"),
            _ => panic!("retranscribe"),
        }
        assert!(p(&["retranscribe"]).is_err());
        assert!(p(&["retranscribe", "a", "b"]).is_err());
    }
}
