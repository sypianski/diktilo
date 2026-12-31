//! First-run setup (`diktilo setup`): the user chooses the speech engine and gets a small config file.
//!
//! Two ways of use: an interactive one in a terminal, and flags for installers (`--yes --engine local …`). An
//! existing config is never changed without `--force` (which keeps a copy): `setup` then only makes sure that the
//! local model is there. The config is written last, so an interrupted download can simply be repeated.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::error::{Error, Result};
use crate::lang::{self, tr, UiLanguage};
use crate::local_engine::{Engine, LocalConfig, DEFAULT_SERVER_PATH};
use crate::model_cache::{self, CacheEnv, Lookup, ModelSpec, BASE_SPEC, DEFAULT_SPEC, SMALL_SPEC};

/// `whisper-server` of the public package, relative to the directory of the `diktilo` binary.
pub const BUNDLED_SERVER: &str = "../lib/diktilo/whisper-server";
/// Environment variable with the API key of the user's server (not an argument: those are visible in `ps`).
pub const SERVER_KEY_ENV: &str = "DIKTILO_SERVER_API_KEY";

/// `recordings_keep` written for a new installation: the public build keeps no voice recordings unless the user asks
/// for it. A config without the field still means 10 ([`Config::default`]), so older installations do not change.
pub const NEW_RECORDINGS_KEEP: u32 = if crate::config::BUILTIN_SPEACHES_URL.is_some() { 10 } else { 0 };

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Turbo,
    Small,
    Base,
}

impl Model {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "turbo" => Some(Model::Turbo),
            "small" => Some(Model::Small),
            "base" => Some(Model::Base),
            _ => None,
        }
    }

    pub fn spec(self) -> &'static ModelSpec {
        match self {
            Model::Turbo => &DEFAULT_SPEC,
            Model::Small => &SMALL_SPEC,
            Model::Base => &BASE_SPEC,
        }
    }
}

/// What the config is written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    /// Steam Deck: the View button of the pad, typing through gamescope, overlay and sounds.
    Deck,
    /// Another Linux computer: the F9 key and automatic detection of the session.
    Pc,
}

impl Device {
    /// By the board name (`Jupiter` = LCD, `Galileo` = OLED).
    pub fn detect_in(product_name: &Path) -> Self {
        match std::fs::read_to_string(product_name).unwrap_or_default().trim() {
            "Jupiter" | "Galileo" => Device::Deck,
            _ => Device::Pc,
        }
    }

    pub fn detect() -> Self {
        Self::detect_in(Path::new("/sys/class/dmi/id/product_name"))
    }
}

/// Command-line choices; `None` = ask (or the default with `yes`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub engine: Option<Engine>,
    pub server: Option<String>,
    pub server_model: Option<String>,
    pub model: Option<Model>,
    /// Dictation language: an ISO code or `auto`.
    pub language: Option<String>,
    pub ui_language: Option<UiLanguage>,
    pub device: Option<Device>,
    /// No questions: defaults for everything that was not given.
    pub yes: bool,
    /// Replace an existing config (a copy is kept).
    pub force: bool,
    /// Write the config without downloading the model.
    pub no_download: bool,
}

/// Parses the arguments of `diktilo setup`.
pub fn parse_options(args: &[&str]) -> std::result::Result<Options, String> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (name, mut inline) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None => (*a, None),
        };
        let mut value = || {
            inline
                .take()
                .or_else(|| it.next().map(|v| v.to_string()))
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{name}: {}", tr("brak wartości", "missing value")))
        };
        let bad = |v: &str| format!("{name}: {} „{v}”", tr("niepoprawna wartość", "invalid value"));
        match name {
            "--engine" => {
                let v = value()?;
                o.engine = Some(match v.as_str() {
                    "local" => Engine::Local,
                    "server" => Engine::Speaches,
                    _ => return Err(bad(&v)),
                });
            }
            "--server" => {
                let v = value()?;
                o.server = Some(check_server_url(&v).map_err(|e| format!("{name}: {e}"))?);
            }
            "--server-model" => o.server_model = Some(value()?),
            "--model" => {
                let v = value()?;
                o.model = Some(Model::parse(&v).ok_or_else(|| bad(&v))?);
            }
            "--language" => {
                let v = value()?;
                if !crate::modes::valid_language(Some(&v)) {
                    return Err(bad(&v));
                }
                o.language = Some(v);
            }
            "--ui-language" => {
                let v = value()?;
                o.ui_language = Some(match v.as_str() {
                    "pl" => UiLanguage::Pl,
                    "en" => UiLanguage::En,
                    "auto" => UiLanguage::Auto,
                    _ => return Err(bad(&v)),
                });
            }
            "--device" => {
                let v = value()?;
                o.device = Some(match v.as_str() {
                    "deck" => Device::Deck,
                    "pc" => Device::Pc,
                    _ => return Err(bad(&v)),
                });
            }
            "--yes" | "-y" => o.yes = true,
            "--force" => o.force = true,
            "--no-download" => o.no_download = true,
            _ => return Err(format!("{}: {a}", tr("nieznany argument", "unknown argument"))),
        }
    }
    match (o.engine, &o.server) {
        (None, Some(_)) => o.engine = Some(Engine::Speaches),
        (Some(Engine::Local), Some(_)) => {
            return Err(tr("--server wyklucza --engine local", "--server excludes --engine local").into())
        }
        (Some(Engine::Speaches), None) if o.yes => {
            return Err(tr("--engine server wymaga --server ADRES", "--engine server needs --server URL").into())
        }
        _ => {}
    }
    Ok(o)
}

/// `http(s)://host[:port]` without credentials in the address; returns it without a trailing `/`.
fn check_server_url(raw: &str) -> std::result::Result<String, String> {
    let msg = || {
        tr("adres ma mieć postać http://komputer:8000 albo https://…", "the address must look like http://computer:8000 or https://…")
            .to_owned()
    };
    let raw = raw.trim().trim_end_matches('/');
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(msg());
    }
    let u = reqwest::Url::parse(raw).map_err(|_| msg())?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() || !u.username().is_empty() || u.password().is_some() {
        return Err(msg());
    }
    Ok(raw.to_owned())
}

/// Everything decided: the content of the config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub engine: Engine,
    pub speaches_url: Option<String>,
    pub server_model: Option<String>,
    pub server_key: Option<String>,
    pub model: Model,
    /// `None` = detect.
    pub language: Option<String>,
    pub ui_language: UiLanguage,
    pub device: Device,
    /// `local_server_path`, when a bundled or another installed binary was found.
    pub whisper_server: Option<PathBuf>,
    /// `local_model`: only for models other than the default one (that one is looked up by the program itself).
    pub model_path: Option<PathBuf>,
    /// `recordings_keep`: how many voice recordings stay on the disk.
    pub recordings_keep: u32,
}

impl Plan {
    /// A short, commented config: fields not listed keep the defaults of the program.
    pub fn to_toml(&self) -> String {
        let q = |s: &str| toml::Value::String(s.to_owned()).to_string();
        let mut out = String::new();
        let mut line = |s: &str| {
            out.push_str(s);
            out.push('\n');
        };
        line(tr(
            "# Diktilo — ustawienia zapisane przez `diktilo setup`. Opis wszystkich pól: ~/.local/lib/diktilo/config.example.toml.",
            "# Diktilo — settings written by `diktilo setup`. All fields: ~/.local/lib/diktilo/config.example.toml.",
        ));
        line("");
        line(tr(
            "# Rozpoznawanie mowy: \"local\" = na tym urządzeniu, \"speaches\" = własny serwer (speaches_url).",
            "# Speech recognition: \"local\" = on this device, \"speaches\" = your own server (speaches_url).",
        ));
        line(match self.engine {
            Engine::Local => "engine = \"local\"",
            _ => "engine = \"speaches\"",
        });
        if let Some(u) = &self.speaches_url {
            line(&format!("speaches_url = {}", q(u)));
        }
        if let Some(m) = &self.server_model {
            line(&format!("model = {}", q(m)));
        }
        if let Some(k) = &self.server_key {
            line(&format!("speaches_api_key = {}", q(k)));
        }
        if let Some(p) = &self.whisper_server {
            line(&format!("local_server_path = {}", q(&p.to_string_lossy())));
        }
        if let Some(p) = &self.model_path {
            line(&format!("local_model = {}", q(&p.to_string_lossy())));
        }
        line("");
        line(tr("# Język dyktowania: \"pl\", \"en\", … albo \"auto\".", "# Dictation language: \"en\", \"pl\", … or \"auto\"."));
        line(&format!("language = {}", q(self.language.as_deref().unwrap_or("auto"))));
        line(tr("# Język komunikatów: \"pl\", \"en\", \"auto\".", "# Language of messages: \"pl\", \"en\", \"auto\"."));
        line(match self.ui_language {
            UiLanguage::Pl => "ui_language = \"pl\"",
            UiLanguage::En => "ui_language = \"en\"",
            UiLanguage::Auto => "ui_language = \"auto\"",
        });
        line("");
        line(tr(
            "# Ile ostatnich nagrań głosu zachowywać na dysku (~/.local/share/diktilo/nagrania). 0 = żadnych.",
            "# How many last voice recordings to keep on the disk (~/.local/share/diktilo/nagrania). 0 = none.",
        ));
        line(&format!("recordings_keep = {}", self.recordings_keep));
        line("");
        match self.device {
            Device::Deck => {
                line(tr(
                    "# Steam Deck: stuknięcie przycisku View zaczyna i kończy nagranie, tekst wpisuje xdotool.",
                    "# Steam Deck: a tap of the View button starts and stops the recording, xdotool types the text.",
                ));
                line("hotkey_backend = \"pad\"");
                line("paste_mode = \"xdotool_gamescope\"");
                line("feedback = \"both\"");
                line("overlay = true");
            }
            Device::Pc => {
                line(tr("# Przytrzymaj F9, mów, puść.", "# Hold F9, speak, release."));
                line("hotkey = \"F9\"");
            }
        }
        out
    }
}

/// Where the questions go and the answers come from.
pub struct Console<'a> {
    pub input: &'a mut dyn BufRead,
    pub output: &'a mut dyn Write,
}

impl Console<'_> {
    fn say(&mut self, s: &str) -> Result<()> {
        writeln!(self.output, "{s}")?;
        Ok(())
    }

    /// One line of the answer; `None` = Enter. End of input is an error, not a silent default.
    fn ask(&mut self, prompt: &str) -> Result<Option<String>> {
        write!(self.output, "{prompt} ")?;
        self.output.flush()?;
        let mut line = String::new();
        if self.input.read_line(&mut line)? == 0 {
            return Err(Error::Config(tr("przerwano", "interrupted").into()));
        }
        let line = line.trim();
        Ok((!line.is_empty()).then(|| line.to_owned()))
    }

    /// A numbered choice; Enter = the first option.
    fn choose(&mut self, question: &str, options: &[&str]) -> Result<usize> {
        self.say(&format!("\n{question}"))?;
        for (i, o) in options.iter().enumerate() {
            self.say(&format!("  {}) {o}", i + 1))?;
        }
        loop {
            match self.ask(&format!("[1-{}, Enter = 1]:", options.len()))? {
                None => return Ok(0),
                Some(a) => match a.parse::<usize>() {
                    Ok(n) if (1..=options.len()).contains(&n) => return Ok(n - 1),
                    _ => self.say(tr("Podaj numer z listy.", "Type a number from the list."))?,
                },
            }
        }
    }
}

/// Fills in what the flags left open: by asking, or with defaults when `yes`.
pub fn make_plan(
    o: &Options,
    device: Device,
    whisper_server: Option<PathBuf>,
    server_key: Option<String>,
    con: &mut Console,
) -> Result<Plan> {
    let ui_language = match (o.ui_language, o.yes) {
        (Some(l), _) => l,
        (None, _) => UiLanguage::Auto.resolve(),
    };
    lang::set(ui_language);
    let no_engine = || {
        Error::Config(
            tr(
                "brak programu whisper-server, więc rozpoznawanie na tym urządzeniu nie zadziała — zainstaluj pełną \
                 paczkę Diktilo albo podaj własny serwer (--server ADRES)",
                "whisper-server is missing, so recognition on this device cannot work — install the full Diktilo \
                 package or give your own server (--server URL)",
            )
            .into(),
        )
    };

    let engine = match o.engine {
        Some(e) => e,
        None if o.yes => Engine::Local,
        None => {
            let i = con.choose(
                tr("Gdzie rozpoznawać mowę?", "Where should speech be recognised?"),
                &[
                    tr(
                        "Na tym urządzeniu — nagrania nigdzie nie są wysyłane; jednorazowe pobranie modelu",
                        "On this device — recordings are not sent anywhere; the model is downloaded once",
                    ),
                    tr(
                        "Na moim serwerze — zgodnym z OpenAI (np. speaches) w sieci domowej albo VPN",
                        "On my own server — OpenAI-compatible (e.g. speaches), in the home network or a VPN",
                    ),
                ],
            )?;
            [Engine::Local, Engine::Speaches][i]
        }
    };

    let mut plan = Plan {
        engine,
        speaches_url: None,
        server_model: o.server_model.clone(),
        server_key: None,
        model: o.model.unwrap_or(Model::Turbo),
        language: None,
        ui_language,
        device,
        whisper_server,
        model_path: None,
        recordings_keep: NEW_RECORDINGS_KEEP,
    };

    if engine == Engine::Local {
        if plan.whisper_server.is_none() {
            return Err(no_engine());
        }
        if o.model.is_none() && !o.yes {
            let i = con.choose(
                tr("Który model mowy pobrać?", "Which speech model should be downloaded?"),
                &[
                    tr("turbo — najdokładniejszy, 574 MB (zalecany)", "turbo — the most accurate, 574 MB (recommended)"),
                    tr("small — 488 MB, słabszy w językach innych niż angielski", "small — 488 MB, weaker in languages other than English"),
                    tr("base — 148 MB, szybki, ale często się myli", "base — 148 MB, fast but often wrong"),
                ],
            )?;
            plan.model = [Model::Turbo, Model::Small, Model::Base][i];
        }
    } else {
        plan.server_key = server_key;
        plan.speaches_url = Some(match &o.server {
            Some(u) => u.clone(),
            None if o.yes => {
                return Err(Error::Config(tr("--engine server wymaga --server ADRES", "--engine server needs --server URL").into()))
            }
            None => loop {
                let a = con.ask(tr("\nAdres serwera (np. http://192.168.1.20:8000):", "\nServer address (e.g. http://192.168.1.20:8000):"))?;
                match check_server_url(a.as_deref().unwrap_or("")) {
                    Ok(u) => break u,
                    Err(e) => con.say(&e)?,
                }
            },
        });
        if plan.server_model.is_none() && !o.yes {
            let d = Config::default().model;
            plan.server_model = con.ask(&format!("{} [Enter = {d}]:", tr("Nazwa modelu na serwerze", "Model name on the server")))?;
        }
        if plan.server_key.is_none() && !o.yes {
            plan.server_key = con.ask(tr("Klucz API serwera [Enter = brak]:", "API key of the server [Enter = none]:"))?;
        }
    }

    plan.language = match &o.language {
        Some(l) => Some(l.clone()),
        None if o.yes => None,
        None => loop {
            match con.ask(tr(
                "\nJęzyk dyktowania — kod, np. pl, en, de [Enter = wykrywaj sam]:",
                "\nDictation language — a code, e.g. en, de, pl [Enter = detect]:",
            ))? {
                None => break None,
                Some(l) if crate::modes::valid_language(Some(&l)) => break Some(l),
                Some(_) => con.say(tr("Podaj dwu- lub trzyliterowy kod.", "Type a two- or three-letter code."))?,
            }
        },
    }
    .filter(|l| l != "auto");
    Ok(plan)
}

/// `whisper-server`: the one from the package, then the default place, then `PATH`.
pub fn find_whisper_server(exe: Option<&Path>, path_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let bundled = exe.and_then(Path::parent).map(|d| d.join(BUNDLED_SERVER));
    bundled
        .and_then(|p| p.canonicalize().ok())
        .into_iter()
        .chain([PathBuf::from(DEFAULT_SERVER_PATH)])
        .chain(path_env.into_iter().flat_map(std::env::split_paths).map(|d| d.join("whisper-server")))
        .find(|p| p.is_file())
}

/// Copy of the previous config next to it: `config.toml.bak`, `config.toml.bak2`, …
fn backup(path: &Path) -> Result<PathBuf> {
    for n in 1..100 {
        let suffix = if n == 1 { "bak".to_owned() } else { format!("bak{n}") };
        let to = PathBuf::from(format!("{}.{suffix}", path.display()));
        if !to.exists() {
            crate::paths::write_atomic_private(&to, &std::fs::read(path)?)?;
            return Ok(to);
        }
    }
    Err(Error::Config(format!("{}: too many backups", path.display())))
}

/// Makes sure that the model is in the cache, showing the progress; returns its path.
async fn ensure_model(spec: &ModelSpec, env: &CacheEnv, con: &mut Console<'_>) -> Result<PathBuf> {
    if let Lookup::Found(p) = model_cache::resolve(spec, env, None)? {
        con.say(&format!("{}: {}", tr("Model jest już pobrany", "The model is already downloaded"), p.display()))?;
        return Ok(p);
    }
    con.say(&format!(
        "{} {} ({} MB) — huggingface.co/{}",
        tr("Pobieram model", "Downloading the model"),
        spec.file,
        spec.size / 1_000_000,
        spec.repo
    ))?;
    let mut shown = None;
    let p = model_cache::download(spec, env, &spec.url(), |have, all| {
        let percent = have * 100 / all.max(1);
        if shown != Some(percent / 5) {
            shown = Some(percent / 5);
            let _ = writeln!(con.output, "  {percent}%");
        }
    })
    .await?;
    con.say(tr("Model pobrany, suma kontrolna się zgadza.", "Model downloaded, the checksum matches."))?;
    Ok(p)
}

/// Lines about things outside the config that dictation needs.
pub fn environment_report(cfg: &Config) -> Vec<String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let have = |tools: &[&str]| {
        std::env::split_paths(&path).any(|d| tools.iter().any(|t| d.join(t).is_file()))
    };
    let mut out = Vec::new();
    let mut check = |ok: bool, what: &str, hint: &str| {
        out.push(if ok { format!("  OK  {what}") } else { format!("  !!  {what} — {hint}") });
    };
    check(
        have(&["pw-record", "parec", "arecord"]),
        tr("nagrywanie z mikrofonu", "microphone recording"),
        tr("brak pw-record (PipeWire)", "pw-record (PipeWire) is missing"),
    );
    check(
        have(&["xdotool", "wtype", "ydotool"]),
        tr("wpisywanie tekstu", "typing text"),
        tr("brak xdotool / wtype / ydotool", "xdotool / wtype / ydotool is missing"),
    );
    if cfg.hotkey_backend == crate::hotkey::BackendPreference::Pad {
        let pads = crate::hotkey::pad::detect();
        let (ok, hint) = if pads.is_empty() {
            (false, tr("nie widać kontrolera", "no controller found").to_owned())
        } else {
            match crate::hotkey::pad::check_readable(pads) {
                Ok(_) => (true, String::new()),
                Err(_) => (
                    false,
                    tr("brak prawa odczytu /dev/hidraw* (uruchom Steam)", "no permission to read /dev/hidraw* (start Steam)").to_owned(),
                ),
            }
        };
        check(ok, tr("przycisk View", "View button"), &hint);
    }
    out
}

/// The whole command. `path` = config file.
pub async fn run(o: &Options, path: &Path, env: &CacheEnv, con: &mut Console<'_>) -> Result<()> {
    if path.exists() && !o.force {
        let cfg = Config::load_from(path)?;
        lang::set(o.ui_language.unwrap_or(cfg.ui_language));
        con.say(&format!(
            "{}: {}\n{}",
            tr("Ustawienia już są i zostają bez zmian", "Settings already exist and stay unchanged"),
            path.display(),
            tr("(nowe: `diktilo setup --force`; stary plik zostanie zachowany)", "(new ones: `diktilo setup --force`; the old file is kept)")
        ))?;
        let local = LocalConfig::from_config(&cfg);
        if cfg.engine == Engine::Local && !o.no_download {
            if local.uses_default_model() {
                // the daemon's own lookup first: it also knows the old location of the model
                match local.resolve_model(env) {
                    Ok(p) => con.say(&format!("Model: {}", p.display()))?,
                    Err(_) => {
                        ensure_model(&DEFAULT_SPEC, env, con).await?;
                    }
                }
            } else if !local.model_path().is_file() {
                return Err(Error::Config(format!("local_model: {} — {}", local.model_path().display(), tr("brak pliku", "no such file"))));
            }
        }
        for l in environment_report(&cfg) {
            con.say(&l)?;
        }
        return Ok(());
    }

    let exe = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok());
    let server = find_whisper_server(exe.as_deref(), std::env::var_os("PATH").as_deref());
    let key = std::env::var(SERVER_KEY_ENV).ok().filter(|k| !k.trim().is_empty());
    let device = o.device.unwrap_or_else(Device::detect);
    let mut plan = make_plan(o, device, server, key, con)?;

    if plan.engine == Engine::Local {
        let spec = plan.model.spec();
        let snapshot = if o.no_download {
            env.cache_dir().map(|c| model_cache::snapshot_path(spec, &c))
        } else {
            Some(ensure_model(spec, env, con).await?)
        };
        // the default model is found by the daemon in the cache; others need an explicit path
        plan.model_path = snapshot.filter(|_| plan.model != Model::Turbo);
    }

    // `--force` replaces the settings of an existing installation, but does not silently stop keeping recordings
    if path.exists() {
        if let Ok(old) = Config::load_from(path) {
            plan.recordings_keep = old.recordings_keep;
        }
    }
    let text = plan.to_toml();
    let cfg = Config::from_toml(&text)?;
    if let Some(e) = cfg.validate().first() {
        return Err(Error::Config(format!("{}: {}", e.field, e.message)));
    }
    if path.exists() {
        con.say(&format!("{}: {}", tr("Poprzednie ustawienia", "Previous settings"), backup(path)?.display()))?;
    }
    crate::paths::write_atomic_private(path, text.as_bytes())?;
    con.say(&format!("{}: {}", tr("Ustawienia zapisane", "Settings written"), path.display()))?;
    if let Some(u) = &plan.speaches_url {
        if !server_answers(u, plan.server_key.as_deref()).await {
            con.say(&format!("  !!  {u} — {}", tr("serwer teraz nie odpowiada; sprawdź adres i sieć", "the server does not answer now; check the address and the network")))?;
        }
    }
    for l in environment_report(&cfg) {
        con.say(&l)?;
    }
    con.say(match plan.device {
        Device::Deck => tr(
            "\nDyktowanie: ustaw kursor w polu tekstowym, stuknij View, mów, stuknij View jeszcze raz.",
            "\nTo dictate: put the cursor in a text field, tap View, speak, tap View again.",
        ),
        Device::Pc => tr("\nDyktowanie: przytrzymaj F9, mów, puść.", "\nTo dictate: hold F9, speak, release."),
    })
}

/// Whether anything OpenAI-compatible answers at the address (`GET /v1/models`).
async fn server_answers(url: &str, key: Option<&str>) -> bool {
    let Ok(client) = reqwest::Client::builder().timeout(std::time::Duration::from_secs(5)).build() else {
        return false;
    };
    let Ok(batch) = crate::realtime::batch_url(url) else { return false };
    let mut req = client.get(batch.replace("/audio/transcriptions", "/models"));
    if let Some(k) = key {
        req = req.bearer_auth(k);
    }
    req.send().await.is_ok_and(|r| r.status().is_success())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(o: &Options, answers: &str) -> (Result<Plan>, String) {
        let mut input = answers.as_bytes();
        let mut output = Vec::new();
        let r = make_plan(
            o,
            Device::Deck,
            Some("/opt/whisper-server".into()),
            None,
            &mut Console { input: &mut input, output: &mut output },
        );
        (r, String::from_utf8(output).unwrap())
    }

    /// Texts are not compared here: the language is one global of the process and tests run in parallel.
    fn polish() -> Options {
        Options { ui_language: Some(UiLanguage::Pl), ..Options::default() }
    }

    #[test]
    fn flags() {
        let o = parse_options(&["--engine", "local", "--model=small", "--language", "de", "--yes", "--device=deck"]).unwrap();
        assert_eq!((o.engine, o.model, o.yes), (Some(Engine::Local), Some(Model::Small), true));
        assert_eq!((o.language.as_deref(), o.device), (Some("de"), Some(Device::Deck)));
        let o = parse_options(&["--server", "http://nas:8000/"]).unwrap();
        assert_eq!((o.engine, o.server.as_deref()), (Some(Engine::Speaches), Some("http://nas:8000")));
        for bad in [
            &["--engine", "cloud"][..],
            &["--engine"],
            &["--model", "huge"],
            &["--language", "-x"],
            &["--server", "nas:8000"],
            &["--server", "http://me:secret@nas"],
            &["--engine", "local", "--server", "http://nas"],
            &["--engine", "server", "--yes"],
            &["--what"],
        ] {
            assert!(parse_options(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn enter_everywhere_gives_the_local_engine_on_the_deck() {
        let (p, _) = plan(&polish(), "\n\n\n");
        let p = p.unwrap();
        assert_eq!((p.engine, p.model, p.language.as_deref()), (Engine::Local, Model::Turbo, None));
        let c = Config::from_toml(&p.to_toml()).unwrap();
        assert!(c.validate().is_empty(), "{:?}", c.validate());
        assert_eq!(c.engine, Engine::Local);
        assert_eq!(c.local_server_path, "/opt/whisper-server");
        assert!(LocalConfig::from_config(&c).uses_default_model());
        assert_eq!(c.hotkey_backend, crate::hotkey::BackendPreference::Pad);
        assert_eq!(c.paste_mode, crate::paste::PasteMode::XdotoolGamescope);
        assert_eq!(c.recordings_keep, NEW_RECORDINGS_KEEP);
        if crate::config::BUILTIN_SPEACHES_URL.is_none() {
            assert_eq!(c.recordings_keep, 0, "a new public installation keeps no voice recordings");
        }
        assert!(c.overlay && c.llm_endpoint.is_empty() && !c.fidbek && !c.tiketilo_okno);
    }

    #[test]
    fn own_server_is_asked_until_valid() {
        let (p, _) = plan(&polish(), "9\n2\nnas\nhttp://nas:8000/\n\nkey\"1\npl\n");
        let p = p.unwrap();
        let c = Config::from_toml(&p.to_toml()).unwrap();
        assert_eq!(c.engine, Engine::Speaches);
        assert_eq!(c.speaches_url, "http://nas:8000");
        assert_eq!(c.speaches_api_key.as_deref(), Some("key\"1"), "quoted correctly");
        assert_eq!(c.language.as_deref(), Some("pl"));
        assert_eq!(c.model, Config::default().model);
    }

    #[test]
    fn yes_asks_nothing_and_end_of_input_is_an_error() {
        let (p, out) = plan(&Options { yes: true, ..polish() }, "");
        assert_eq!(p.unwrap().engine, Engine::Local);
        assert!(out.is_empty(), "{out}");
        assert!(plan(&polish(), "").0.is_err());
    }

    #[test]
    fn local_engine_needs_whisper_server() {
        let mut out = Vec::new();
        let r = make_plan(
            &Options { yes: true, ..polish() },
            Device::Pc,
            None,
            None,
            &mut Console { input: &mut &b""[..], output: &mut out },
        );
        assert!(r.is_err());
    }

    #[tokio::test]
    async fn existing_config_is_not_touched_and_force_keeps_a_copy() {
        let dir = std::env::temp_dir().join(format!("diktilo-setup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let old = "speaches_url = \"http://127.0.0.1:1\"\n# mine\n";
        std::fs::write(&path, old).unwrap();
        let env = CacheEnv { home: Some(dir.clone()), ..CacheEnv::default() };
        let mut o = Options { yes: true, no_download: true, ui_language: Some(UiLanguage::Pl), ..Options::default() };
        let mut sink = Vec::new();
        run(&o, &path, &env, &mut Console { input: &mut &b""[..], output: &mut sink }).await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old);

        o = Options { force: true, engine: Some(Engine::Speaches), server: Some("http://127.0.0.1:2".into()), ..o };
        run(&o, &path, &env, &mut Console { input: &mut &b""[..], output: &mut sink }).await.unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("config.toml.bak")).unwrap(), old);
        let new = Config::load_from(&path).unwrap();
        assert_eq!(new.speaches_url, "http://127.0.0.1:2");
        assert_eq!(new.recordings_keep, 10, "the old config had no value, which means 10");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn device_by_board_name() {
        let f = std::env::temp_dir().join(format!("diktilo-dmi-{}", std::process::id()));
        for (name, want) in [("Jupiter\n", Device::Deck), ("Galileo\n", Device::Deck), ("ThinkPad\n", Device::Pc)] {
            std::fs::write(&f, name).unwrap();
            assert_eq!(Device::detect_in(&f), want, "{name}");
        }
        std::fs::remove_file(&f).unwrap();
        assert_eq!(Device::detect_in(&f), Device::Pc);
    }

    #[test]
    fn bundled_server_goes_first() {
        let dir = std::env::temp_dir().join(format!("diktilo-bundle-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("lib/diktilo")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let ws = dir.join("lib/diktilo/whisper-server");
        std::fs::write(&ws, "").unwrap();
        assert_eq!(find_whisper_server(Some(&dir.join("bin/diktilo")), None), Some(ws));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
