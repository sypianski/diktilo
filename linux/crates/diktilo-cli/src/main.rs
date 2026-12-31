//! Entry point of `diktilo` (TASK-43): the push-to-talk daemon and helper tools.
//! Arguments parsed by hand (no additional dependencies).

use std::path::PathBuf;
use std::process::ExitCode;

use diktilo_core::app::{App, AppDeps, Notification, Notifier, NotifySend};
use diktilo_core::config::{config_path, Config};
use diktilo_core::hotkey::{select_backend_for, HotkeySpec};
use diktilo_core::lang::{self, tr, UiLanguage};
use diktilo_core::setup;
use tracing::{error, info, warn};

const HELP_EN: &str = "\
diktilo — push-to-talk dictation for Linux / Steam Deck

USAGE:
  diktilo setup [options]            first settings: speech engine, model, language; asks without options.
                                     --engine local|server, --server URL, --server-model NAME,
                                     --model turbo|small|base, --language CODE|auto,
                                     --ui-language pl|en|auto, --device deck|pc,
                                     --yes (no questions), --force (replace settings, a copy is kept),
                                     --no-download; server key: variable DIKTILO_SERVER_API_KEY
  diktilo [run] [--print-config]     run the service (default)
  diktilo transcribe FILE.wav        recognise speech from a WAV file (PCM 16-bit), text on stdout
  diktilo record-test [S] [FILE]     record S seconds (default 5) to a WAV file
                                     (default /tmp/diktilo-test.wav)
  diktilo retranscribe <ID>          recognise the kept recording of a history entry again
  diktilo config-path                print the path of the config file
  diktilo --version                  print the version
  diktilo --help                     this help

Config: ~/.config/diktilo/config.toml (or $DIKTILO_CONFIG). Logs: RUST_LOG=debug diktilo run.
";

const HELP: &str = "\
diktilo — dyktowanie push-to-talk (speaches + LLM) dla Linuksa / Steam Decka

UŻYCIE:
  diktilo setup [opcje]              pierwsze ustawienia: silnik mowy, model, język; bez opcji pyta.
                                     --engine local|server, --server ADRES, --server-model NAZWA,
                                     --model turbo|small|base, --language KOD|auto,
                                     --ui-language pl|en|auto, --device deck|pc,
                                     --yes (bez pytań), --force (zastąp ustawienia, kopia zostaje),
                                     --no-download; klucz serwera: zmienna DIKTILO_SERVER_API_KEY
  diktilo transcribe PLIK.wav        rozpoznaj mowę z pliku WAV (PCM 16-bit) i wypisz tekst na stdout
  diktilo [run] [--print-config]     uruchom demona (domyślnie)
  diktilo record-test [S] [PLIK]     nagraj S sekund (domyślnie 5) do WAV
                                     (domyślnie /tmp/diktilo-test.wav)
  diktilo config-path                wypisz ścieżkę pliku konfiguracji
  diktilo media-test [S]             zatrzymaj odtwarzacze i wycisz gry na S sekund (domyślnie 4),
                                     potem przywróć (test pause_media / duck_percent)
  diktilo overlay-probe              pokaż, gdzie nakładka usiądzie na polu tekstowym Herdra
                                     (okno z fokusem w Konsole; do kalibracji overlay_herdr_*)
  diktilo pole-probe [S] [--wlacz-atspi]
                                     wykrywanie pola tekstowego (TASK-94): klasa okna z fokusem,
                                     werdykt reguł i AT-SPI, ścieżka fokusu, czas sondy; S = ile
                                     sekund czekać na przełączenie fokusu (domyślnie 0);
                                     --wlacz-atspi ustawia najpierw org.a11y.Status.IsEnabled
  diktilo retranscribe <ID>          rozpoznaj ponownie zachowane nagranie wpisu historii <ID>
                                     (nagrania/<ID>.wav obok historia.jsonl; kawałkami ≤ 30 s,
                                     z usuwaniem pętli powtórzeń) i wypisz tekst na stdout
  diktilo --version                  wypisz wersję
  diktilo --help                     ta pomoc

Konfiguracja: ~/.config/diktilo/config.toml (albo $DIKTILO_CONFIG); przykład:
docs/config.example.toml. Logi: RUST_LOG=debug diktilo run.
";

enum Cmd {
    Setup(setup::Options),
    Transcribe { path: PathBuf },
    Run { print_config: bool },
    RecordTest { secs: u32, path: PathBuf },
    ConfigPath,
    OverlayProbe,
    PoleProbe { czekaj: u64, wlacz_atspi: bool },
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
        Some("setup") => setup::parse_options(&it.collect::<Vec<_>>()).map(Cmd::Setup),
        Some("transcribe") => match (it.next(), it.next()) {
            (Some(f), None) => Ok(Cmd::Transcribe { path: f.into() }),
            _ => Err(tr("podaj jeden plik: diktilo transcribe PLIK.wav", "give one file: diktilo transcribe FILE.wav").into()),
        },
        Some("config-path") => Ok(Cmd::ConfigPath),
        Some("overlay-probe") => Ok(Cmd::OverlayProbe),
        Some("pole-probe") => {
            let (mut czekaj, mut wlacz_atspi) = (0, false);
            for a in it {
                match a {
                    "--wlacz-atspi" => wlacz_atspi = true,
                    s => {
                        czekaj = s
                            .parse::<u64>()
                            .ok()
                            .filter(|n| *n <= 60)
                            .ok_or_else(|| format!("nieznany argument: {s} (S = 0–60 albo --wlacz-atspi)"))?
                    }
                }
            }
            Ok(Cmd::PoleProbe { czekaj, wlacz_atspi })
        }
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

/// Exit code of `run` without settings (`EX_CONFIG`); the systemd unit does not restart the service after it.
const EXIT_NO_SETTINGS: u8 = 78;

/// A public build has no server compiled in, so without a config file there is nothing to recognise speech with.
fn settings_missing() -> bool {
    diktilo_core::config::BUILTIN_SPEACHES_URL.is_none() && config_path().is_ok_and(|p| !p.exists())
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
    lang::set(cfg.ui_language);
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
        // F9: one daemon at a time (CLI or window) — the lock comes BEFORE choosing the shortcut backend.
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
        // the feedback panel is drawn by the overlay: without it the message receiver goes away, while feedback keeps working
    let (fidbek_opts, fidbek_panel) = match cfg.fidbek.then(|| diktilo_core::fidbek::Options::from_config(&cfg)) {
        Some(opts) => {
            let (opts, panel) = opts.with_panel();
            (Some(opts), overlay_on.then_some(panel))
        }
        None => (None, None),
    };
    let deps = AppDeps::from_config(cfg, backend)?;
    let mut app = App::new(deps).with_daemon_lock(lock);
        // history (TASK-65.2): the service writes results to the store that the window reads
    match diktilo_core::api::CorePaths::from_env() {
        Ok(paths) => {
            info!(history = %paths.history.display(), "historia: zapis wyników włączony");
            app = diktilo_core::api::attach_history(app, &paths);
        }
        Err(e) => warn!("historia wyłączona (brak ścieżek danych): {e}"),
    }
        // bridge for apps (Ludilo, Spektilo): stato.json + the ctl queue, only when enabled in the config
    let mut bridge = None;
    let mut fidbek = None;
    if bridge_dir.is_some() || overlay_on || media_on || fidbek_opts.is_some() {
        let (events_tx, events_rx) = diktilo_core::api::event_channel();
                // pausing players and muting games for the duration of the recording (the same event stream)
        if media_on {
            diktilo_core::media::spawn(events_tx.subscribe(), duck_percent);
        }
                // the on-screen overlay (gamescope) reads the same event stream as the bridge
        if overlay_on {
            diktilo_core::overlay::spawn_with_notes(
                diktilo_core::overlay::DEFAULT_DISPLAY,
                events_tx.subscribe(),
                overlay_opts,
                fidbek_panel,
            );
        }
                // commands for the daemon (from the bridge and from feedback): one receiver, there may be many senders
        let control_tx = if bridge_dir.is_some() || fidbek_opts.is_some() {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            app = app.with_control(rx);
            Some(tx)
        } else {
            None
        };
        if let (Some(opts), Some(tx)) = (fidbek_opts, control_tx.clone()) {
                        // voice feedback (TASK-64): L5+R5 → a screenshot + a note to the Syncthing folder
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

/// SIGINT (Ctrl+C) or SIGTERM (systemd, kill).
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

/// `diktilo setup`: questions go to stdout, answers come from the terminal.
async fn run_setup(o: setup::Options) -> anyhow::Result<()> {
    use std::io::IsTerminal;
    let stdin = std::io::stdin();
    if !o.yes && !stdin.is_terminal() {
        anyhow::bail!(tr(
            "setup pyta w terminalu; bez niego użyj --yes (i np. --engine local)",
            "setup asks questions in a terminal; without one use --yes (and e.g. --engine local)"
        ));
    }
    let env = diktilo_core::model_cache::CacheEnv::from_process();
    setup::run(
        &o,
        &config_path()?,
        &env,
        &mut setup::Console { input: &mut stdin.lock(), output: &mut std::io::stdout() },
    )
    .await?;
    Ok(())
}

/// `diktilo transcribe FILE.wav`: the configured engine without the microphone, the shortcut and typing.
async fn transcribe(path: PathBuf) -> anyhow::Result<()> {
    let (_, cfg) = load_config()?;
    let bytes = std::fs::read(&path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let (rate, channels, pcm) = diktilo_core::audio::parse_wav(&bytes)?;
    let pcm = diktilo_core::audio::Resampler::new(rate, channels)?.process(&pcm);
    let realtime = diktilo_core::app::realtime_config(&cfg);
    let res = recognize_file(&realtime, &pcm).await;
    println!("{}", res?);
    Ok(())
}

/// Recognises a whole recording. Ctrl+C or SIGTERM also stops the local `whisper-server`; otherwise it would
/// stay behind and block its port for the next start.
async fn recognize_file(realtime: &diktilo_core::realtime::RealtimeConfig, pcm: &[i16]) -> anyhow::Result<String> {
    let res = tokio::select! {
        r = diktilo_core::app::retranscribe(realtime, pcm) => r.map_err(Into::into),
        _ = shutdown_signal() => Err(anyhow::anyhow!("{}", tr("przerwano", "interrupted"))),
    };
    if let Some(engine) = &realtime.local {
        engine.shutdown();
    }
    res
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

/// `diktilo media-test [S]`: the same as the daemon does for the duration of a recording, without recording.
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

/// `diktilo overlay-probe`: the same as the overlay does at the start of a recording in Konsole, but
/// printing the intermediate results (the terminal grid, the Herdr layout, the field in pixels).
fn overlay_probe() -> anyhow::Result<()> {
    use diktilo_core::focus::{self, SystemRunner};
    use diktilo_core::overlay::{anchor, herdr};
    let (_, cfg) = load_config()?;
    let Some(host) = cfg.overlay_herdr_host.as_deref() else {
        anyhow::bail!("ustaw overlay_herdr_host w config.toml (np. \"my-server\")");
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

/// `diktilo pole-probe` (TASK-94): the same as the daemon does in shadow mode at the start of a recording,
/// printing the intermediate results. The AT-SPI probe runs here for EVERY class (also `konsole`,
/// which the daemon does not ask about, because it has a rule) — for checking the tree on the Deck.
async fn pole_probe(czekaj: u64, wlacz_atspi: bool) -> anyhow::Result<()> {
    use diktilo_core::focus::{self, SystemRunner};
    use diktilo_core::pole::{self, Reguly, SondaAtspi};
    use std::time::Instant;
    let (_, cfg) = load_config()?;
    let ms = |t: Instant| t.elapsed().as_millis();
    if czekaj > 0 {
        println!("czekam {czekaj} s — przełącz fokus na okno docelowe…");
        tokio::time::sleep(std::time::Duration::from_secs(czekaj)).await;
    }
    let reguly = Reguly::from_config(&cfg.pole);
    let sonda = SondaAtspi::new();
    println!("tryb: {:?}, atspi_wlacz = {}", cfg.pole.tryb, cfg.pole.atspi_wlacz);
    if wlacz_atspi {
        match sonda.wlacz().await {
            Ok(()) => println!("AT-SPI włączone (IsEnabled = true); aplikacje rejestrują się na żywo"),
            Err(e) => println!("nie udało się włączyć AT-SPI: {e}"),
        }
    }
    let t = Instant::now();
    let klasa = tokio::task::spawn_blocking(|| focus::focused_app_class_with(&SystemRunner)).await?;
    println!("klasa okna z fokusem: {klasa:?} ({} ms)", ms(t));
    println!("AT-SPI IsEnabled: {:?}", sonda.wlaczone().await);
    let t = Instant::now();
    match sonda.rozgrzej().await {
        Ok(()) => println!("magistrala AT-SPI: połączono ({} ms)", ms(t)),
        Err(e) => println!("magistrala AT-SPI: {e}"),
    }
    if let Some(k) = klasa.as_deref() {
        let t = Instant::now();
        let w = sonda.sonduj(k).await;
        println!(
            "AT-SPI: {} — {} ({} ms, węzły: {}, limit {} ms / {} węzłów)",
            w.werdykt.as_str(),
            w.powod,
            ms(t),
            w.wezly,
            pole::LIMIT_CZASU_ATSPI.as_millis(),
            pole::LIMIT_WEZLOW
        );
        if !w.sciezka.is_empty() {
            println!("ścieżka fokusu (role): {}", w.sciezka.join(" › "));
        }
    }
    let t = Instant::now();
    let (werdykt, powod, _) = pole::ocen(&reguly, &sonda, klasa.as_deref()).await;
    println!(
        "werdykt demona: {} — {} [źródło: {}] ({} ms)",
        werdykt.as_str(),
        powod,
        powod.zrodlo(),
        ms(t)
    );
    match diktilo_core::paths::state_dir() {
        Some(d) => println!("log cienia demona: {}", d.join(pole::PLIK_LOGU).display()),
        None => println!("log cienia demona: brak katalogu stanu"),
    }
    Ok(())
}

/// `diktilo retranscribe <id>` (TASK-70 AC5): the kept WAV of a history entry → re-
/// recognition (large-v3 via korekto when available; otherwise a speaches batch / local engine)
/// in chunks of ≤ 30 s with loop removal. Text on stdout; history unchanged.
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
                // no text in the log — only the entry's metadata
        info!(time = %rec.time, secs = rec.duration_secs, utterance = ?rec.utterance, part = ?rec.part, "wpis historii");
    }
    let realtime = diktilo_core::app::realtime_config(&cfg);
    let res = recognize_file(&realtime, &pcm).await;
    println!("{}", res?);
    Ok(())
}

fn main() -> ExitCode {
        // logs go to stderr — stdout is left for `--print-config` / `config-path`
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    // until a config says otherwise: a private build speaks Polish, a public one follows the locale
    lang::set(match diktilo_core::config::BUILTIN_SPEACHES_URL {
        Some(_) => UiLanguage::Pl,
        None => UiLanguage::Auto,
    });
    let help = tr(HELP, HELP_EN);
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match parse_args(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}\n\n{help}");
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
            print!("{help}");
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
        Cmd::PoleProbe { czekaj, wlacz_atspi } => rt.block_on(pole_probe(czekaj, wlacz_atspi)),
        Cmd::MediaTest { secs } => media_test(secs),
        Cmd::RecordTest { secs, path } => rt.block_on(record_test(secs, path)),
        Cmd::Retranscribe { id } => rt.block_on(retranscribe(id)),
        Cmd::Setup(o) => rt.block_on(run_setup(o)),
        Cmd::Transcribe { path } => rt.block_on(transcribe(path)),
        Cmd::Run { print_config: false } if settings_missing() => {
            error!("{}", tr("brak ustawień — uruchom w terminalu: diktilo setup", "no settings yet — run in a terminal: diktilo setup"));
            return ExitCode::from(EXIT_NO_SETTINGS);
        }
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
        assert!(matches!(
            p(&["pole-probe"]),
            Ok(Cmd::PoleProbe { czekaj: 0, wlacz_atspi: false })
        ));
        assert!(matches!(
            p(&["pole-probe", "5", "--wlacz-atspi"]),
            Ok(Cmd::PoleProbe { czekaj: 5, wlacz_atspi: true })
        ));
        assert!(p(&["pole-probe", "61"]).is_err());
        assert!(p(&["pole-probe", "--nope"]).is_err());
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
    fn parses_setup_and_transcribe() {
        assert!(matches!(p(&["setup", "--yes", "--engine=local"]), Ok(Cmd::Setup(o)) if o.yes));
        assert!(p(&["setup", "--nope"]).is_err());
        assert!(matches!(p(&["transcribe", "a.wav"]), Ok(Cmd::Transcribe { .. })));
        assert!(p(&["transcribe"]).is_err());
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
