//! TOML configuration (by default `~/.config/diktilo/config.toml`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::error::{Error, FieldError, Result};

/// Environment variable overriding the config path (used in tests).
pub const CONFIG_ENV: &str = "DIKTILO_CONFIG";

/// Server address compiled into a private build (`DIKTILO_DEFAULT_SPEACHES_URL` at build time, see
/// `scripts/private-env.sh`). Public builds have none: a new installation chooses its engine in `diktilo setup`.
pub const BUILTIN_SPEACHES_URL: Option<&str> = option_env!("DIKTILO_DEFAULT_SPEACHES_URL");

/// Default `speaches_url`: the compiled-in address or a server on this machine.
pub const DEFAULT_SPEACHES_URL: &str = match BUILTIN_SPEACHES_URL {
    Some(url) => url,
    None => "http://127.0.0.1:8000",
};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub speaches_url: String,
    pub model: String,
    pub llm_endpoint: String,
    pub llm_model: String,
    pub llm_api_key: Option<String>,
    pub hotkey: String,
    pub prewarm_enabled: bool,
    pub audio_device: Option<String>,
    /// Custom LLM system prompt; absent/empty → `enhance::DEFAULT_SYSTEM_PROMPT`.
    pub llm_system_prompt: Option<String>,
    /// Filler words removed before the LLM (by default the list from the Swift app).
    pub filler_words: Vec<String>,
    /// Paragraph splitting before the LLM (`IsTextFormattingEnabled`, enabled by default).
    pub text_formatting: bool,
    /// Replacement vocabulary `[["original, variant", "replacement"], …]` applied before the LLM.
    #[serde(default)]
    pub replacements: Vec<(String, String)>,
    /// Correct spellings of proper names (TASK-59.9.1): the beginning goes into the batch transcription prompt,
    /// the whole list into the LLM system prompt. Order = importance (most important first).
    /// Merged with the `vocabulary_file` file ([`Config::vocabulary_terms`]).
    #[serde(default)]
    pub vocabulary: Vec<String>,
    /// Optional file with terms (one per line, `#` = comment; the `slownik.txt` format
    /// of the old `diktilo.py`), e.g. `~/.config/diktilo/slownik.txt`. Absent/empty = only `vocabulary`.
    #[serde(default)]
    pub vocabulary_file: Option<String>,
    /// App bridge directory (TASK-56): `stato.json` + the `ctl` queue, compatible with the old
    /// `diktilo.py` (Ludilo, Spektilo). Usually `~/.local/state/diktilo`. Absent = bridge disabled
    /// (so it does not collide with a running Python service). Field protected from GUI changes.
    #[serde(default)]
    pub app_bridge_dir: Option<String>,
    /// Voice feedback (TASK-64): holding L5+R5 (Deck) or Y+L4+R4 (8BitDo gamepad: small buttons BTN_C/BTN_Z) for 0.5 s
    /// takes a screenshot and records a note, which the next hold sends as a request to the
    /// Syncthing folder (`fidbek_root`). Disabled by default. Field protected from GUI changes
    /// (taking a screenshot and writing files outside the Diktilo directories).
    #[serde(default)]
    pub fidbek: bool,
    /// Root of the video library whose `.spektilo/` receives feedback requests (by default
    /// `~/video/YouTube`). Field protected from GUI changes.
    #[serde(default)]
    pub fidbek_root: Option<String>,
    /// Feedback with a window: the shortcut does not record on hold, but takes a screenshot and opens a window with a
    /// text field (typing, dictation, an "attach screenshot" switch). Requires `fidbek = true`.
    /// Field protected from GUI changes.
    #[serde(default)]
    pub fidbek_okno: bool,
    /// Screenshot for voice feedback (L4+R4 shortcut on the Deck, no window): `false` = the note is sent without a screenshot
    /// (the server creates the ticket the same way, with "none" in the description). Default `true`. In the feedback window (`fidbek_okno`) the screenshot is
    /// decided by the "attach screenshot" switch. Field protected from GUI changes (like `fidbek`).
    #[serde(default = "default_true")]
    pub fidbek_zrzut: bool,
    /// "Toggle" feedback (TASK-79): a short press of the shortcut (Deck L5+R5) starts recording a note (a small bar at the top,
    /// no text), the next one ends it and sends it; holding for 0.7 s (with a progress bar) opens a review of ticket proposals
    /// from the last note directly in the daemon overlay (no window and no Steam; controlled only with L5/R5:
    /// R5 next, L5 select, held R5 confirms, held L5 rejects). The form with a text field is not opened then. Requires
    /// `fidbek = true`; the review window (`fidbek_okno = true`) is only a fallback when there is no overlay. Field protected from GUI changes.
    #[serde(default)]
    pub fidbek_przelacznik: bool,
    /// Command opening the feedback window (argv without a shell, arguments separated by whitespace;
    /// the first token is the program). Absent = `diktilo-okno`. On the Deck in game mode the window gets focus
    /// only from Steam, e.g. `steam steam://rungameid/<non-Steam shortcut id>`. Protected field.
    #[serde(default)]
    pub fidbek_okno_cmd: Option<String>,
    /// Command opening the Tikety app (argv without a shell, arguments separated by whitespace), e.g.
    /// `steam steam://rungameid/<id of the non-Steam shortcut "Tikety">`. In toggle mode (`fidbek_przelacznik`)
    /// holding the feedback shortcut (0.7 s) launches it instead of the overlay review, and the message after the tickets hints at
    /// this hold. Absent = review in the overlay / window as before. Field protected from GUI changes.
    #[serde(default)]
    pub fidbek_tikety_cmd: Option<String>,
    /// HTTPS address of feedback requests on the server (TASK-86.6, PC-013 in the yt repo), e.g.
    /// `https://deck-host.example.ts.net/api/prosba` (a `tailscale serve` route, tailnet only). When set together with
    /// `fidbek_token_file`, `fidbek*` requests go in a single HTTPS call (answer within seconds), and the files in Syncthing
    /// are a fallback when there is no network. Absent = files only. `https://` allowed; `http://` only for loopback (tests).
    /// Field protected from GUI changes (the address the token is sent to).
    #[serde(default)]
    pub fidbek_http_url: Option<String>,
    /// Deck token file for `fidbek_http_url` (a regular file, mode 0600, `~/…` or an absolute path). The token is
    /// separate from other services' tokens and covers only `fidbek*` requests on the server. Protected field.
    #[serde(default)]
    pub fidbek_token_file: Option<String>,
    /// Tiketilo on the Deck (PC-7, TASK-13): the feedback shortcut (L4+R4) does not send the note to the yt-smart server, but records it
    /// (overlay pill with live text) and, after the result, opens a fullscreen `diktilo-okno --tiketilo` window with the page of
    /// the tiketilo service ([`Config::tiketilo_url`]), passing it the class and title of the focused window and the dictated text.
    /// Requires `fidbek = true` (the same shortcut observer); replaces the behaviour of `fidbek_okno` and `fidbek_przelacznik`.
    /// Disabled by default — then Diktilo works exactly as before. Field protected from GUI changes.
    #[serde(default)]
    pub tiketilo_okno: bool,
    /// Address of the tiketilo service page in Deck mode, e.g. `https://deck-host.example.ts.net:10011/?ui=deck`. The tiketilo
    /// window may navigate only to this address (same site). Absent = default address. The window's remote origin
    /// (IPC) has permission only for the default address (`src-tauri/capabilities/tiketilo.json`). Protected field.
    #[serde(default)]
    pub tiketilo_url: Option<String>,
    /// Command opening the tiketilo window (argv without a shell, arguments separated by whitespace), e.g. a separate Steam shortcut
    /// with the `--tiketilo` option. Absent = `fidbek_okno_cmd` (the "Diktilo" shortcut; the window recognizes the mode by a fresh
    /// handoff), and when that is absent too — `diktilo-okno --tiketilo`. Field protected from GUI changes.
    #[serde(default)]
    pub tiketilo_okno_cmd: Option<String>,
    /// JSON file of the korekto service (`{"url": "...", "token": "...", "transkrypcja": true}`, the same as
    /// in `diktilo.py`, usually `~/.config/diktilo/korekto.json`). When `transkrypcja` (transcription) is `true`,
    /// the recording first goes to large-v3 on the Mac (via the VPS), and only on error to the
    /// local engine. It contains a token, so the field is protected from GUI changes. Absent =
    /// only the engine from `engine`.
    #[serde(default)]
    pub korekto_file: Option<String>,
    /// How many ms of the beginning of the recording to discard: the recording tool on the Deck starts with a full-scale
    /// click of ~20 ms. (Our own start signal is not trimmed — the first 0.5 s just does not count
    /// toward silence detection, see `local_engine::GATE_SKIP_MS`.) 0 = no trimming.
    #[serde(default = "default_lead_trim_ms")]
    pub lead_trim_ms: u32,
    /// Shortcut mode: `push_to_talk` (default) | `toggle` (TASK-41).
    #[serde(default)]
    pub hotkey_mode: crate::hotkey::HotkeyMode,
    /// Shortcut backend: `auto` (portal → evdev) | `portal` | `evdev`.
    #[serde(default)]
    pub hotkey_backend: crate::hotkey::BackendPreference,
    /// Length of a recording SEGMENT [s] (TASK-70, continuous buffer): after it the daemon transcribes and pastes
    /// the segment while recording continues without a gap (history entries with the same `utterance`).
    /// Up to 0.2.37 this was a hard recording limit; now the limit of the whole is `hotkey_max_total_secs`.
    pub hotkey_max_recording_secs: u64,
    /// Safety limit for the whole utterance [s] (a lost key release, TASK-70): after it a stop
    /// with a different signal than usual; ~15 s earlier a warning signal. Equal to
    /// `hotkey_max_recording_secs` = the old behaviour (one segment, then stop).
    pub hotkey_max_total_secs: u64,
    /// Key bounce debounce threshold [ms].
    pub hotkey_debounce_ms: u64,
    /// How many recent recordings to keep as WAV next to `historia.jsonl` (`nagrania/<id>.wav`,
    /// TASK-70 AC5; `diktilo retranscribe <id>`). 0 = do not save (recordings that are already there stay).
    /// No field = 10, as in installations from before 0.2.58; `diktilo setup` writes 0 in the public build.
    pub recordings_keep: u32,
    /// Total limit of the recordings directory [MB]; the oldest are removed on a rotating basis.
    pub recordings_max_mb: u64,
    /// Gamepad buttons file for `hotkey_backend = "pad"` (TASK-49); absent/empty =
    /// `~/.config/diktilo/przyciski.json` (the format of the old Deck client).
    #[serde(default)]
    pub pad_buttons_file: Option<String>,
    /// How text is delivered to the window: `type` | `ctrl_v` | `clipboard_only` (TASK-42).
    pub paste_mode: crate::paste::PasteMode,
    /// Shortcut in `ctrl_v` mode: `ctrl_v` | `ctrl_shift_v` (terminals).
    pub paste_shortcut: crate::paste::PasteShortcut,
    /// Dictation language for speaches (e.g. `"pl"`); absent/`"auto"` = autodetection (TASK-43).
    #[serde(default)]
    pub language: Option<String>,
    /// Optional speaches API key (`Authorization: Bearer …` in WS and batch); absent/empty =
    /// no header. Masked in `--print-config` like every `*_api_key` (TASK-45/A8).
    #[serde(default)]
    pub speaches_api_key: Option<String>,
    /// State signalling: `notify` (default) | `beep` | `both` (TASK-50).
    #[serde(default)]
    pub feedback: crate::app::notify::FeedbackMode,
    /// Coloured state marker on screen under gamescope (red = recording, orange =
    /// transcribing, green = done, purple = error), next to `feedback`. Disabled by default.
    #[serde(default)]
    pub overlay: bool,
    /// SSH host with Herdr (e.g. `my-server`): in Konsole the overlay then sits on the Claude Code text field
    /// in the focused pane instead of at the top of the screen. Protected field (where `ssh` connects).
    #[serde(default)]
    pub overlay_herdr_host: Option<String>,
    /// For the duration of dictation pauses MPRIS players (mpv, browser) and mutes other
    /// audio streams (games). Everything returns after recording. Disabled by default.
    #[serde(default)]
    pub pause_media: bool,
    /// To what percent to lower non-MPRIS streams (games) with `pause_media`; `0` = mute.
    #[serde(default)]
    pub duck_percent: u8,
    /// Offset of the Herdr chrome (side panel, bar) in cells `[columns, rows]`; absent =
    /// derived from the difference between the terminal grid and the panes area.
    #[serde(default)]
    pub overlay_herdr_chrome: Option<[u32; 2]>,
    /// Correction of the terminal grid's top-left corner relative to the window in pixels `[x, y]`.
    #[serde(default)]
    pub overlay_grid_origin: Option<[i32; 2]>,
    /// Wait after mapping the overlay window before the first frame, in ms (default 300, max 1000).
    /// This is the earliest the overlay appears after the shortcut press; too little → the first frame is lost.
    #[serde(default)]
    pub overlay_map_settle_ms: Option<u64>,
    /// Transcription engine: `speaches` (default) | `local` (whisper-server, TASK-48).
    #[serde(default)]
    pub engine: crate::local_engine::Engine,
    /// The `whisper-server` binary (full path or a name in `PATH`).
    #[serde(default = "default_local_server_path")]
    pub local_server_path: String,
    /// whisper.cpp model (`ggml-*.bin`, `~/` is expanded).
    #[serde(default = "default_local_model")]
    pub local_model: String,
    /// `whisper-server` threads (`-t`).
    #[serde(default = "default_local_threads")]
    pub local_threads: u32,
    /// Local server port (different from `DIKTILO_PORT` = 8177 of the old Python service).
    #[serde(default = "default_local_port")]
    pub local_port: u16,
    /// After this many seconds of idleness the server process is shut down.
    #[serde(default = "default_local_idle_secs")]
    pub local_idle_secs: u64,
    /// Silence gate of the local engine: sample peak (scale 32767) below = silence;
    /// 0 = only rejecting recordings < 0.5 s.
    #[serde(default = "default_silence_peak")]
    pub silence_peak: u32,
    /// Language of the overlay, notifications and common errors: `pl` (default, also when absent) | `en` | `auto`.
    #[serde(default)]
    pub ui_language: crate::lang::UiLanguage,
    /// Wykrywanie pola tekstowego (TASK-94, sekcja `[pole]`): na razie tylko tryb cienia — werdykt
    /// do logu `pole-cien.jsonl`, bez zmiany zachowania. Pole chronione przed zmianą z GUI
    /// (`atspi_wlacz` przełącza dostępność całej sesji, przyszły tryb `blokuj` zmieni dyktowanie).
    /// Ostatnie w strukturze: w TOML to tabela, więc idzie za zwykłymi wartościami.
    #[serde(default)]
    pub pole: crate::pole::PoleConfig,
}

fn default_local_server_path() -> String {
    crate::local_engine::DEFAULT_SERVER_PATH.into()
}
fn default_local_model() -> String {
    crate::local_engine::DEFAULT_MODEL.into()
}
fn default_local_threads() -> u32 {
    crate::local_engine::DEFAULT_THREADS
}
fn default_local_port() -> u16 {
    crate::local_engine::DEFAULT_PORT
}
fn default_local_idle_secs() -> u64 {
    crate::local_engine::DEFAULT_IDLE_SECS
}
/// Default start click: ~42 ms (20 ms begins after ~22 ms), with a margin.
pub const DEFAULT_LEAD_TRIM_MS: u32 = 120;
/// Upper bound of `lead_trim_ms` (more would eat speech).
pub const MAX_LEAD_TRIM_MS: u32 = 1000;
fn default_true() -> bool {
    true
}
fn default_lead_trim_ms() -> u32 {
    DEFAULT_LEAD_TRIM_MS
}

fn default_silence_peak() -> u32 {
    crate::local_engine::DEFAULT_SILENCE_PEAK
}

impl Default for Config {
    fn default() -> Self {
        Self {
            speaches_url: DEFAULT_SPEACHES_URL.into(),
            model: "Systran/faster-whisper-small".into(),
            llm_endpoint: String::new(),
            llm_model: String::new(),
            llm_api_key: None,
            hotkey: "F9".into(),
            prewarm_enabled: true,
            audio_device: None,
            llm_system_prompt: None,
            filler_words: crate::enhance::chain::DEFAULT_FILLER_WORDS
                .iter()
                .map(|w| (*w).to_owned())
                .collect(),
            text_formatting: true,
            replacements: Vec::new(),
            vocabulary: Vec::new(),
            vocabulary_file: None,
            app_bridge_dir: None,
            fidbek: false,
            fidbek_root: None,
            fidbek_okno: false,
            fidbek_zrzut: true,
            fidbek_przelacznik: false,
            fidbek_okno_cmd: None,
            fidbek_tikety_cmd: None,
            fidbek_http_url: None,
            fidbek_token_file: None,
            tiketilo_okno: false,
            tiketilo_url: None,
            tiketilo_okno_cmd: None,
            hotkey_mode: crate::hotkey::HotkeyMode::PushToTalk,
            hotkey_backend: crate::hotkey::BackendPreference::Auto,
            hotkey_max_recording_secs: 120,
            hotkey_max_total_secs: 1800,
            hotkey_debounce_ms: 30,
            recordings_keep: 10,
            recordings_max_mb: 60,
            pad_buttons_file: None,
            paste_mode: Default::default(),
            paste_shortcut: Default::default(),
            language: None,
            speaches_api_key: None,
            feedback: Default::default(),
            overlay: false,
            overlay_herdr_host: None,
            pause_media: false,
            duck_percent: 0,
            overlay_herdr_chrome: None,
            overlay_grid_origin: None,
            overlay_map_settle_ms: None,
            engine: Default::default(),
            local_server_path: default_local_server_path(),
            local_model: default_local_model(),
            local_threads: default_local_threads(),
            local_port: default_local_port(),
            local_idle_secs: default_local_idle_secs(),
            silence_peak: default_silence_peak(),
            korekto_file: None,
            lead_trim_ms: default_lead_trim_ms(),
            ui_language: Default::default(),
            pole: Default::default(),
        }
    }
}

/// Config file path: `$DIKTILO_CONFIG` or `~/.config/diktilo/config.toml`.
pub fn config_path() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os(CONFIG_ENV) {
        return Ok(PathBuf::from(p));
    }
    dirs::config_dir()
        .map(|d| d.join("diktilo").join("config.toml"))
        .ok_or_else(|| Error::Config("brak katalogu konfiguracji".into()))
}

impl Config {
    /// Parses TOML; missing fields get default values.
    pub fn from_toml(s: &str) -> Result<Self> {
        toml::from_str(s).map_err(|e| Error::Config(e.to_string()))
    }

    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| Error::Config(e.to_string()))
    }

    /// TOML table with masked (`"***"`) non-empty fields ending in `_api_key`.
    /// Masking is generic (by suffix), so it also covers future keys; it is used by
    /// both `--print-config` and the manual `Debug` (so that `{:?}` does not reveal keys).
    fn masked_table(&self) -> Result<toml::Table> {
        let mut table = toml::Table::try_from(self).map_err(|e| Error::Config(e.to_string()))?;
        for (k, v) in table.iter_mut() {
            if k.ends_with("_api_key") && v.as_str().is_some_and(|s| !s.is_empty()) {
                *v = toml::Value::String(MASK.into());
            }
        }
        Ok(table)
    }

    /// Like [`Config::to_toml`], but every non-empty field ending in `_api_key`
    /// is masked (`"***"`) — for printing (`--print-config`), not for saving.
    pub fn to_toml_masked(&self) -> Result<String> {
        toml::to_string_pretty(&self.masked_table()?).map_err(|e| Error::Config(e.to_string()))
    }

    /// Pairs (key field, address, key) per [`API_KEY_ENDPOINTS`] — values extracted
    /// generically from the TOML table (absent/`None` → empty string / `None`).
    fn key_bindings(&self) -> Result<Vec<(&'static str, String, Option<String>)>> {
        let t = toml::Table::try_from(self).map_err(|e| Error::Config(e.to_string()))?;
        let get = |k: &str| t.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        Ok(API_KEY_ENDPOINTS
            .iter()
            .map(|(key, url)| (*key, get(url).unwrap_or_default(), get(key)))
            .collect())
    }

    /// API keys (non-empty) that would go over an unencrypted channel (`http://`/`ws://`)
    /// to a host outside the trusted ranges (loopback, Tailscale): (key field, address field, address).
    fn plaintext_secrets(&self) -> Vec<(&'static str, &'static str, String)> {
        self.key_bindings()
            .unwrap_or_default()
            .into_iter()
            .filter(|(_, url, key)| {
                key.as_deref().is_some_and(|k| !k.is_empty()) && is_plaintext_untrusted(url)
            })
            .map(|(key, url, _)| (key, endpoint_field(key).unwrap_or("?"), url))
            .collect()
    }

    /// Warnings about API keys sent over an unencrypted channel (`http://`/`ws://`)
    /// to a host outside the trusted ranges (loopback, Tailscale). Does not block loading —
    /// saving from the GUI is blocked by [`Config::validate`].
    pub fn plaintext_secret_warnings(&self) -> Vec<String> {
        self.plaintext_secrets()
            .into_iter()
            .map(|(_, name, url)| {
                format!(
                    "{name} ({url}) używa nieszyfrowanego http/ws, a klucz API zostanie wysłany \
                     jawnym tekstem — użyj https/wss albo adresu w tailnecie/localhost"
                )
            })
            .collect()
    }

    /// Warning when the config file is readable by group/others (`mode & 0o077`)
    /// AND contains a non-empty API key. `None` = all fine.
    pub fn loose_permissions_warning(&self, path: &std::path::Path) -> Option<String> {
        use std::os::unix::fs::PermissionsExt;
        let has_secret = toml::Table::try_from(self)
            .ok()?
            .iter()
            .any(|(k, v)| k.ends_with("_api_key") && v.as_str().is_some_and(|s| !s.is_empty()));
        if !has_secret {
            return None;
        }
        let mode = std::fs::metadata(path).ok()?.permissions().mode() & 0o777;
        (mode & 0o077 != 0).then(|| {
            format!(
                "plik configu {} zawiera klucz API, a ma uprawnienia {:o} (czytelny dla innych) — \
                 ustaw `chmod 600 {}`",
                path.display(),
                mode,
                path.display()
            )
        })
    }

    /// Loads the file; when it does not exist — returns the default configuration.
    pub fn load_from(path: &std::path::Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => {
                let cfg = Self::from_toml(&s)?;
                if let Some(w) = cfg.loose_permissions_warning(path) {
                    tracing::warn!("{w}");
                }
                for w in cfg.plaintext_secret_warnings() {
                    tracing::warn!("{w}");
                }
                for e in cfg.exec_field_errors() {
                    tracing::warn!("config {}: {} ({})", path.display(), e.message, e.field);
                }
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn load() -> Result<Self> {
        Self::load_from(&config_path()?)
    }

    /// Copy with masked (`"***"`) non-empty `*_api_key` fields — for the GUI (TASK-47).
    pub fn masked(&self) -> Result<Self> {
        self.masked_table()?
            .try_into()
            .map_err(|e: toml::de::Error| Error::Config(e.to_string()))
    }

    /// Field errors for `*_api_key` keys sent back as [`MASK`], although the address associated with them
    /// ([`API_KEY_ENDPOINTS`]) differs from the one saved in `old` (after normalization
    /// [`same_endpoint`]). A saved key MUST NOT be pinned to a new address
    /// (confused deputy: a compromised window swaps the address and sends back `"***"`).
    /// A key without a table entry is treated like one with a changed address.
    pub fn masked_key_rebinds(&self, old: &Config) -> Result<Vec<FieldError>> {
        let new = toml::Table::try_from(self).map_err(|e| Error::Config(e.to_string()))?;
        let old = toml::Table::try_from(old).map_err(|e| Error::Config(e.to_string()))?;
        let s = |t: &toml::Table, k: &str| t.get(k).and_then(|v| v.as_str()).map(str::to_owned);
        let mut errs = Vec::new();
        for k in new.keys().filter(|k| k.ends_with("_api_key")) {
            if s(&new, k).as_deref() != Some(MASK) {
                continue;
            }
            if s(&old, k).is_none_or(|v| v.is_empty()) {
                continue; // nothing to carry over — `unmask_from` will give an empty key
            }
            let same = endpoint_field(k).is_some_and(|u| {
                same_endpoint(
                    &s(&new, u).unwrap_or_default(),
                    &s(&old, u).unwrap_or_default(),
                )
            });
            if !same {
                errs.push(FieldError::new(
                    k.as_str(),
                    "zmieniono adres — wpisz klucz ponownie",
                ));
            }
        }
        Ok(errs)
    }

    /// `*_api_key` fields equal to [`MASK`] (the window sends back the masked value) take the value
    /// from `old` — a masked key never overwrites the real one. The key is carried over
    /// ONLY when the associated address has not changed; otherwise it stays empty (cf.
    /// [`Config::masked_key_rebinds`], with which `Core::set_config` rejects such a save).
    pub fn unmask_from(&self, old: &Config) -> Result<Self> {
        let rebinds: Vec<String> = self
            .masked_key_rebinds(old)?
            .into_iter()
            .map(|e| e.field)
            .collect();
        let mut new = toml::Table::try_from(self).map_err(|e| Error::Config(e.to_string()))?;
        let old = toml::Table::try_from(old).map_err(|e| Error::Config(e.to_string()))?;
        for (k, v) in new.iter_mut() {
            if k.ends_with("_api_key") && v.as_str() == Some(MASK) {
                match old.get(k) {
                    Some(o) if !rebinds.contains(k) => *v = o.clone(),
                    _ => *v = toml::Value::String(String::new()),
                }
            }
        }
        new.try_into()
            .map_err(|e: toml::de::Error| Error::Config(e.to_string()))
    }

    /// Field validation before saving from the GUI (TASK-47). Empty list = valid config.
    pub fn validate(&self) -> Vec<FieldError> {
        let mut errs = Vec::new();
        let url_ok = |u: &str, schemes: &[&str]| {
            let u = u.trim();
            !u.chars().any(char::is_whitespace)
                && u.split_once("://").is_some_and(|(s, rest)| {
                    schemes.contains(&s.to_ascii_lowercase().as_str()) && !rest.is_empty()
                })
        };
        if !url_ok(&self.speaches_url, &["http", "https"]) {
            errs.push(FieldError::new(
                "speaches_url",
                "adres speaches musi zaczynać się od http:// lub https://",
            ));
        }
        if self.model.trim().is_empty() {
            errs.push(FieldError::new("model", "model nie może być pusty"));
        }
        if !self.llm_endpoint.trim().is_empty() && !url_ok(&self.llm_endpoint, &["http", "https"]) {
            errs.push(FieldError::new(
                "llm_endpoint",
                "adres LLM musi być pusty albo zaczynać się od http:// lub https://",
            ));
        }
        if let Err(e) = crate::hotkey::HotkeySpec::parse(&self.hotkey) {
            errs.push(FieldError::new("hotkey", format!("niepoprawny skrót: {e}")));
        }
        if !(1..=3600).contains(&self.hotkey_max_recording_secs) {
            errs.push(FieldError::new(
                "hotkey_max_recording_secs",
                "limit nagrania: 1–3600 s",
            ));
        }
        if !(1..=14_400).contains(&self.hotkey_max_total_secs) {
            errs.push(FieldError::new(
                "hotkey_max_total_secs",
                "limit całej wypowiedzi: 1–14400 s",
            ));
        }
        if self.recordings_keep > 1000 {
            errs.push(FieldError::new(
                "recordings_keep",
                "liczba zachowanych nagrań: 0–1000",
            ));
        }
        if !(1..=10_000).contains(&self.recordings_max_mb) {
            errs.push(FieldError::new(
                "recordings_max_mb",
                "limit katalogu nagrań: 1–10000 MB",
            ));
        }
        if self.hotkey_debounce_ms > 1000 {
            errs.push(FieldError::new("hotkey_debounce_ms", "debounce: 0–1000 ms"));
        }
        if !crate::modes::valid_language(self.language.as_deref()) {
            errs.push(FieldError::new(
                "language",
                "język: kod ISO (np. „pl”) albo „auto”",
            ));
        }
        errs.extend(self.exec_field_errors());
        errs.extend(self.text_list_errors());
        for (name, key) in [
            ("llm_api_key", &self.llm_api_key),
            ("speaches_api_key", &self.speaches_api_key),
        ] {
            if key
                .as_deref()
                .is_some_and(|k| k.chars().any(char::is_control) || k == MASK)
            {
                errs.push(FieldError::new(name, "niepoprawny klucz API"));
            }
        }
        for (key, _, _) in self.plaintext_secrets() {
            errs.push(FieldError::new(
                key,
                "klucz API poszedłby jawnym tekstem (http/ws) do hosta spoza localhost/tailnetu \
                 — użyj https albo adresu w tailnecie",
            ));
        }
        if self
            .llm_system_prompt
            .as_deref()
            .is_some_and(|p| p.chars().count() > 8000)
        {
            errs.push(FieldError::new(
                "llm_system_prompt",
                "prompt: max 8000 znaków",
            ));
        }
        errs
    }

    /// Errors of fields that go into `exec`/argv of subprocesses or point to files (F1, TASK-57):
    /// `local_server_path` (program), `local_model` (`-m`), `pad_buttons_file`, `local_port`,
    /// `audio_device` (`--target`/`-D`/`--device=`). Part of [`Config::validate`] (blocks saving
    /// from the GUI); [`Config::load_from`] only prints them as warnings.
    ///
    /// Rule: a field pointing to a PROGRAM is protected ([`PROTECTED_FIELDS`]); data values
    /// going into argv/paths are subject to a SEMANTIC allow-list (what the value means
    /// to the target program), not a character blacklist. Example: `arecord -D
    /// "tee:null,|command,raw"` runs the command via the ALSA plugin, although it contains no
    /// control characters or leading `-`. Fields whose value reaches a subprocess
    /// from other sources too (file, env) are checked a second time at the point of execution
    /// (`audio::detect_capture_command_in` → [`is_safe_audio_device`]).
    pub fn exec_field_errors(&self) -> Vec<FieldError> {
        let mut errs = Vec::new();
        if let Some(why) = path_problem(&self.local_server_path, true) {
            errs.push(FieldError::new(
                "local_server_path",
                format!("program whisper-server: {why}"),
            ));
        }
        if let Some(why) = path_problem(&self.local_model, false) {
            errs.push(FieldError::new(
                "local_model",
                format!("model whisper: {why}"),
            ));
        }
        if let Some(why) = self
            .pad_buttons_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new(
                "pad_buttons_file",
                format!("plik przycisków pada: {why}"),
            ));
        }
        if let Some(why) = self
            .vocabulary_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new(
                "vocabulary_file",
                format!("plik słownika: {why}"),
            ));
        }
        if let Some(why) = self
            .korekto_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new(
                "korekto_file",
                format!("plik usługi korekto: {why}"),
            ));
        }
        if self.lead_trim_ms > MAX_LEAD_TRIM_MS {
            errs.push(FieldError::new(
                "lead_trim_ms",
                format!("wycinanie początku: 0–{MAX_LEAD_TRIM_MS} ms"),
            ));
        }
        if let Some(why) = self
            .app_bridge_dir
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new(
                "app_bridge_dir",
                format!("katalog mostu dla aplikacji: {why}"),
            ));
        }
        if let Some(why) = self
            .fidbek_root
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new(
                "fidbek_root",
                format!("korzeń biblioteki dla fidbeku: {why}"),
            ));
        }
        if let Some(cmd) = self.fidbek_okno_cmd.as_deref() {
            if cmd.chars().count() > 512 || cmd.chars().any(char::is_control) {
                errs.push(FieldError::new(
                    "fidbek_okno_cmd",
                    "polecenie okna fidbeku: do 512 znaków, bez znaków sterujących",
                ));
            }
        }
        if let Some(cmd) = self.fidbek_tikety_cmd.as_deref() {
            if cmd.chars().count() > 512 || cmd.chars().any(char::is_control) {
                errs.push(FieldError::new(
                    "fidbek_tikety_cmd",
                    "polecenie aplikacji Tikety: do 512 znaków, bez znaków sterujących",
                ));
            }
        }
        if let Some(url) = self.fidbek_http_url.as_deref().filter(|u| !u.trim().is_empty()) {
            if let Some(why) = http_url_problem(url) {
                errs.push(FieldError::new("fidbek_http_url", format!("adres HTTPS fidbeku: {why}")));
            }
        }
        if let Some(why) = self
            .fidbek_token_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .and_then(|p| path_problem(p, false))
        {
            errs.push(FieldError::new("fidbek_token_file", format!("plik tokenu fidbeku: {why}")));
        }
        if let Some(url) = self.tiketilo_url.as_deref().filter(|u| !u.trim().is_empty()) {
            if let Some(why) = http_url_problem(url.trim()) {
                errs.push(FieldError::new("tiketilo_url", format!("adres strony tiketilo: {why}")));
            }
        }
        if let Some(cmd) = self.tiketilo_okno_cmd.as_deref() {
            if cmd.chars().count() > 512 || cmd.chars().any(char::is_control) {
                errs.push(FieldError::new(
                    "tiketilo_okno_cmd",
                    "polecenie okna tiketilo: do 512 znaków, bez znaków sterujących",
                ));
            }
        }
        if self.local_port < 1024 || self.local_port == LEGACY_PYTHON_PORT {
            errs.push(FieldError::new(
                "local_port",
                "port lokalny: 1024–65535, inny niż 8177 (stara usługa na Decku)",
            ));
        }
        // Allow-list, not a character blacklist: the ALSA string `tee:…,|command` / `file:…`
        // runs a command or overwrites a file in `arecord -D` (see `is_safe_audio_device`).
        if self
            .audio_device
            .as_deref()
            .is_some_and(|d| !d.is_empty() && !is_safe_audio_device(d))
        {
            errs.push(FieldError::new("audio_device", AUDIO_DEVICE_MESSAGE));
        }
        errs
    }

    /// Size limits of the text-processing lists (`filler_words`, `replacements`) — without them
    /// the replacement chain (`a` → `a a a a` repeated in a dozen groups) grows exponentially
    /// and exhausts the daemon's memory. Part of [`Config::validate`].
    fn text_list_errors(&self) -> Vec<FieldError> {
        let mut errs = Vec::new();
        if self.filler_words.len() > MAX_FILLER_WORDS
            || self
                .filler_words
                .iter()
                .any(|w| w.chars().count() > MAX_FILLER_WORD_CHARS)
        {
            errs.push(FieldError::new(
                "filler_words",
                format!(
                    "wypełniacze: max {MAX_FILLER_WORDS} słów, każde max \
                     {MAX_FILLER_WORD_CHARS} znaków"
                ),
            ));
        }
        if self.replacements.len() > MAX_REPLACEMENTS
            || self.replacements.iter().any(|(o, r)| {
                o.chars().count() > MAX_REPLACEMENT_ORIGINAL_CHARS
                    || r.chars().count() > MAX_REPLACEMENT_CHARS
            })
        {
            errs.push(FieldError::new(
                "replacements",
                format!(
                    "zamiany: max {MAX_REPLACEMENTS} pozycji, oryginał max \
                     {MAX_REPLACEMENT_ORIGINAL_CHARS} znaków, zamiennik max \
                     {MAX_REPLACEMENT_CHARS} znaków"
                ),
            ));
        }
        if self.vocabulary.len() > crate::vocabulary::MAX_VOCABULARY
            || self.vocabulary.iter().any(|t| {
                !crate::vocabulary::is_valid_term(t)
                    || t.chars().count() > crate::vocabulary::MAX_VOCABULARY_TERM_CHARS
            })
        {
            errs.push(FieldError::new(
                "vocabulary",
                format!(
                    "słownik: max {} terminów, każdy niepusty, bez znaków sterujących, max {} znaków",
                    crate::vocabulary::MAX_VOCABULARY,
                    crate::vocabulary::MAX_VOCABULARY_TERM_CHARS
                ),
            ));
        }
        errs
    }

    /// Vocabulary terms: `vocabulary` from the config + the `vocabulary_file` file (if set),
    /// without duplicates; the config takes precedence. An absent/unreadable file is not an error. Without
    /// `vocabulary_file` there is no disk read at all.
    pub fn vocabulary_terms(&self) -> Vec<String> {
        let from_file = self
            .vocabulary_file
            .as_deref()
            .filter(|p| !p.trim().is_empty())
            .map(|p| crate::vocabulary::load_file(&expand_home_path(p)))
            .unwrap_or_default();
        crate::vocabulary::merge(&self.vocabulary, from_file)
    }

    /// The korekto service file (`korekto_file`) after expanding `~`; `None` = no remote transcription.
    pub fn korekto_path(&self) -> Option<std::path::PathBuf> {
        self.korekto_file
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(expand_home_path)
    }

    /// App bridge directory (`app_bridge_dir`) after expanding `~`; `None` = disabled.
    pub fn app_bridge_path(&self) -> Option<std::path::PathBuf> {
        self.app_bridge_dir
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(expand_home_path)
    }

    /// Feedback token file (`fidbek_token_file`) after expanding `~`; absent/empty = `None`.
    pub fn fidbek_token_path(&self) -> Option<std::path::PathBuf> {
        self.fidbek_token_file
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(expand_home_path)
    }

    /// Tiketilo page address ([`Config::tiketilo_url`]) or [`crate::tiketilo::DEFAULT_URL`].
    pub fn tiketilo_url_or_default(&self) -> String {
        self.tiketilo_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .unwrap_or(crate::tiketilo::DEFAULT_URL)
            .to_owned()
    }

    /// Library root for feedback (`fidbek_root`) after expanding `~`; absent/empty =
    /// [`DEFAULT_FIDBEK_ROOT`].
    pub fn fidbek_root_path(&self) -> std::path::PathBuf {
        let raw = self
            .fidbek_root
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .unwrap_or(DEFAULT_FIDBEK_ROOT);
        expand_home_path(raw)
    }

    /// Errors for [`PROTECTED_FIELDS`] fields whose value differs from the one saved in `old`.
    /// Such fields point to a program to run — they are changed only manually in the config
    /// file, never from the GUI (`Core::set_config`), since a compromised WebView could otherwise
    /// run an arbitrary file (F1, TASK-57).
    pub fn protected_changes(&self, old: &Config) -> Result<Vec<FieldError>> {
        let new = toml::Table::try_from(self).map_err(|e| Error::Config(e.to_string()))?;
        let old = toml::Table::try_from(old).map_err(|e| Error::Config(e.to_string()))?;
        Ok(PROTECTED_FIELDS
            .iter()
            .filter(|k| new.get(**k) != old.get(**k))
            .map(|k| FieldError::new(*k, PROTECTED_FIELD_MESSAGE))
            .collect())
    }

    /// Atomic write with `0600` permissions (temp file + `rename`).
    pub fn save_to(&self, path: &std::path::Path) -> Result<()> {
        crate::paths::write_atomic_private(path, self.to_toml()?.as_bytes())?;
        Ok(())
    }
}

/// Value of a masked API key.
pub const MASK: &str = "***";

/// Port `DIKTILO_PORT` of the old Python service on the Deck — `local_port` must not take it.
pub const LEGACY_PYTHON_PORT: u16 = 8177;

/// Protected fields (F1, TASK-57): they point to a PROGRAM/executable launched by the daemon.
/// They cannot be changed from the GUI (`Core::set_config`) — only manually in the config file. Other
/// fields going into argv (`local_model` → `-m`, `audio_device` → `--target`/`-D`/`--device=`,
/// `language` → `-l`, `hotkey`, `paste_*`) are data, not programs: they are subject to a semantic
/// allow-list ([`Config::exec_field_errors`], [`is_safe_audio_device`], `valid_language`,
/// shortcut parsing, enums) — not a character blacklist. Every [`Config`] field must be
/// in [`PROTECTED_FIELDS`] or [`GUI_FIELDS`] (test `field_classes_cover_all_config_fields`).
///
/// `vocabulary_file` is here for a different reason than `local_server_path`: it does not launch a program,
/// but points to a file whose LINES go as "terms" into the LLM prompt (`llm_endpoint`) and
/// the transcription (`speaches_url`) — the GUI changes both addresses, so a compromised window could
/// set `~/.ssh/…` or `config.toml` itself and exfiltrate its content to its own server.
///
/// `app_bridge_dir` points to the directory where the daemon creates a FIFO and to which it writes
/// dictation results (`stato.json`) — the window must not redirect or enable it.
pub const PROTECTED_FIELDS: &[&str] = &[
    "local_server_path",
    "vocabulary_file",
    "app_bridge_dir",
    "fidbek",
    "fidbek_root",
    "fidbek_okno",
    "fidbek_zrzut",
    "fidbek_przelacznik",
    "fidbek_okno_cmd",
    "fidbek_tikety_cmd",
    "fidbek_http_url",
    "fidbek_token_file",
    "tiketilo_okno",
    "tiketilo_url",
    "tiketilo_okno_cmd",
    "korekto_file",
    "overlay_herdr_host",
    "pole",
];

/// Default video library root for feedback (`fidbek_root`).
pub const DEFAULT_FIDBEK_ROOT: &str = "~/video/YouTube";

/// Fields editable from the GUI (with validation by [`Config::validate`]).
pub const GUI_FIELDS: &[&str] = &[
    "speaches_url",
    "model",
    "llm_endpoint",
    "llm_model",
    "llm_api_key",
    "hotkey",
    "prewarm_enabled",
    "audio_device",
    "llm_system_prompt",
    "filler_words",
    "text_formatting",
    "replacements",
    "vocabulary",
    "hotkey_mode",
    "hotkey_backend",
    "hotkey_max_recording_secs",
    "hotkey_max_total_secs",
    "hotkey_debounce_ms",
    "recordings_keep",
    "recordings_max_mb",
    "pad_buttons_file",
    "paste_mode",
    "paste_shortcut",
    "language",
    "speaches_api_key",
    "feedback",
    "overlay",
    "pause_media",
    "duck_percent",
    "overlay_herdr_chrome",
    "overlay_grid_origin",
    "overlay_map_settle_ms",
    "engine",
    "local_model",
    "local_threads",
    "local_port",
    "local_idle_secs",
    "silence_peak",
    "lead_trim_ms",
    "ui_language",
];

/// Error message when trying to change a protected field from the GUI.
pub const PROTECTED_FIELD_MESSAGE: &str =
    "to pole wskazuje program albo plik czytany przez demona — zmień je ręcznie w ~/.config/diktilo/config.toml";

/// Problem with a path from the config (`None` = valid): no control characters, no `..` component,
/// absolute (`/…`) or `~/…`; `bare_name` allows a bare name without `/` (looked up in `PATH`).
/// Limits of the text-processing lists (see `Config::text_list_errors`).
pub const MAX_FILLER_WORDS: usize = 1000;
pub const MAX_FILLER_WORD_CHARS: usize = 100;
pub const MAX_REPLACEMENTS: usize = 1000;
pub const MAX_REPLACEMENT_ORIGINAL_CHARS: usize = 500;
pub const MAX_REPLACEMENT_CHARS: usize = 2000;

/// ALSA device string prefixes (the part before the first `:`) allowed in `audio_device`.
/// Each of them takes only card/device/format-type arguments — none has a
/// file, socket or nested-PCM argument. The `tee`, `file` (write to a file or
/// `|command`), `shm`, `ladspa`, `plug`, `route`, `dmix`, `asym`, `multi`… plugins are rejected.
pub const ALSA_DEVICE_PREFIXES: &[&str] = &[
    "hw",
    "plughw",
    "default",
    "sysdefault",
    "front",
    "rear",
    "center_lfe",
    "side",
    "surround40",
    "surround51",
    "surround71",
    "iec958",
    "dsnoop",
    "pulse",
    "pipewire",
    "usbstream",
];

/// Rejection message for `audio_device` (config validation and the error at the point of execution).
pub const AUDIO_DEVICE_MESSAGE: &str =
    "niedozwolona nazwa urządzenia audio — podaj nazwę węzła PipeWire/PulseAudio z \
     `pw-cli ls Node` (znaki A–Z a–z 0–9 . _ @ + -) albo urządzenie ALSA, np. \
     `hw:CARD=PCH,DEV=0`, `plughw:…`, `default`; wtyczki ALSA w rodzaju tee/file/shm są \
     zablokowane (zapisują pliki albo uruchamiają polecenia)";

/// Semantic allow-list for `audio_device` (the value goes to `pw-record --target`,
/// `parec --device=` and `arecord -D`):
/// * without `:` — a PipeWire/PulseAudio node name or a simple ALSA PCM name: only
///   `[A-Za-z0-9._@+-]`, 1–256 characters, not starting with `-`;
/// * with `:` — an ALSA string: the prefix before the first `:` from [`ALSA_DEVICE_PREFIXES`] (case-
///   insensitive, no whitespace), the rest only `[A-Za-z0-9._=,:@+-]`
///   (no `|`, `/`, spaces, quotes, `$`, `` ` ``, `\`, `~`, `;`, `&`, `<`, `>`, parentheses).
///
/// Used in [`Config::exec_field_errors`] (blocking saves from the GUI) and in
/// `audio::detect_capture_command_in` (before launching a subprocess, regardless of the source).
pub fn is_safe_audio_device(dev: &str) -> bool {
    if dev.is_empty() || dev.len() > 256 || dev.starts_with('-') {
        return false;
    }
    match dev.split_once(':') {
        None => dev
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._@+-".contains(&b)),
        Some((prefix, rest)) => {
            ALSA_DEVICE_PREFIXES
                .iter()
                .any(|p| p.eq_ignore_ascii_case(prefix))
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._=,:@+-".contains(&b))
        }
    }
}

/// `~/…` → a path in the home directory; the rest unchanged (`path_problem` guards the form).
fn expand_home_path(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

/// HTTP(S) address that receives a token (feedback, korekto): `https://…` or `http://` solely to loopback; no whitespace,
/// no credentials in the address, up to 512 characters.
pub(crate) fn http_url_problem(u: &str) -> Option<&'static str> {
    if u.chars().count() > 512 || u.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Some("do 512 znaków, bez spacji i znaków sterujących");
    }
    let (https, rest) = match (u.strip_prefix("https://"), u.strip_prefix("http://")) {
        (Some(r), _) => (true, r),
        (None, Some(r)) => (false, r),
        _ => return Some("musi zaczynać się od https://"),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Some("brak hosta albo dane logowania w adresie");
    }
    let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
    if !https && !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return Some("http:// tylko dla pętli zwrotnej (127.0.0.1, localhost); reszta przez https://");
    }
    None
}

fn path_problem(p: &str, bare_name: bool) -> Option<&'static str> {
    if p.trim().is_empty() {
        return Some("nie może być puste");
    }
    if p.chars().any(char::is_control) {
        return Some("bez znaków sterujących");
    }
    if p.split('/').any(|c| c == "..") {
        return Some("ścieżka bez „..”");
    }
    if p.starts_with('/') || (p.starts_with("~/") && p.len() > 2) {
        return None;
    }
    if bare_name && !p.contains('/') && !p.starts_with('-') && p != "~" && p != "." {
        return None;
    }
    Some(if bare_name {
        "nazwa programu (bez „/”, szukana w PATH) albo ścieżka bezwzględna /… lub ~/…"
    } else {
        "ścieżka bezwzględna /… lub ~/…"
    })
}

/// Table: API key field → the address field the key is sent to.
/// EVERY `*_api_key` field in [`Config`] must have an entry here (guarded by the test
/// `api_key_table_covers_all_key_fields`) — the block on pinning a key to a
/// changed address ([`Config::masked_key_rebinds`]) and the http/ws check depend on it.
pub const API_KEY_ENDPOINTS: &[(&str, &str)] = &[
    ("speaches_api_key", "speaches_url"),
    ("llm_api_key", "llm_endpoint"),
];

/// Address field associated with a key field (per [`API_KEY_ENDPOINTS`]).
pub fn endpoint_field(key_field: &str) -> Option<&'static str> {
    API_KEY_ENDPOINTS
        .iter()
        .find(|(k, _)| *k == key_field)
        .map(|(_, u)| *u)
}

/// Canonical form of an address for comparisons: scheme and host lowercase, explicit port
/// (default for the scheme), user/password, path without a trailing `/`, query.
/// Unparsable address → trimmed string without a trailing `/`.
fn normalize_endpoint(u: &str) -> String {
    let u = u.trim();
    match reqwest::Url::parse(u) {
        Ok(p) => format!(
            "{}://{}:{}@{}:{}{}?{}",
            p.scheme(),
            p.username(),
            p.password().unwrap_or(""),
            p.host_str().unwrap_or(""),
            p.port_or_known_default()
                .map(|n| n.to_string())
                .unwrap_or_default(),
            p.path().trim_end_matches('/'),
            p.query().unwrap_or(""),
        ),
        Err(_) => u.trim_end_matches('/').to_owned(),
    }
}

/// Do two addresses point to the same endpoint (see `normalize_endpoint`)?
pub fn same_endpoint(a: &str, b: &str) -> bool {
    normalize_endpoint(a) == normalize_endpoint(b)
}

/// Manual `Debug` without secrets: prints the masked table (see [`Config::masked_table`]).
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.masked_table() {
            Ok(t) => f.debug_map().entries(t.iter()).finish(),
            Err(_) => f.write_str("Config { <nie do wyświetlenia> }"),
        }
    }
}

/// Is the URL unencrypted (`http`/`ws`) and pointing to a host outside the trusted ranges
/// (loopback, Tailscale CGNAT 100.64.0.0/10, `*.ts.net`)? Addresses without a scheme → `false`.
fn is_plaintext_untrusted(url: &str) -> bool {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "ws") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(h) = hostport.strip_prefix('[') {
        h.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    }
    .to_ascii_lowercase();
    if host.is_empty() {
        return false;
    }
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".ts.net") {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                !(v4.is_loopback()
                    || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1])))
            }
            std::net::IpAddr::V6(v6) => !v6.is_loopback(),
        };
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let c = Config::default();
        assert_eq!(c.speaches_url, DEFAULT_SPEACHES_URL);
        assert_eq!(c.model, "Systran/faster-whisper-small");
        assert_eq!(c.hotkey, "F9");
        assert!(c.prewarm_enabled);
        assert!(c.llm_api_key.is_none() && c.audio_device.is_none());
    }

    #[test]
    fn vocabulary_defaults_and_toml() {
        let d = Config::default();
        assert!(d.vocabulary.is_empty() && d.vocabulary_file.is_none());
        assert!(
            d.vocabulary_terms().is_empty(),
            "bez pliku brak odczytów z dysku"
        );
        let c = Config::from_toml(
            "vocabulary = [\"Herdr\", \"KOReader\"]\nvocabulary_file = \"~/slownik.txt\"\n",
        )
        .unwrap();
        assert_eq!(c.vocabulary, ["Herdr", "KOReader"]);
        assert_eq!(c.vocabulary_file.as_deref(), Some("~/slownik.txt"));
    }

    #[test]
    fn vocabulary_terms_merge_file_without_duplicates() {
        let dir = std::env::temp_dir().join(format!("diktilo-cfgvocab-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("slownik.txt");
        std::fs::write(&f, "# stary słownik\nherdr\nSyncthing\n\nKOReader\n").unwrap();
        let c = Config {
            vocabulary: vec!["Herdr".into(), "KOPad".into()],
            vocabulary_file: Some(f.to_string_lossy().into_owned()),
            ..Config::default()
        };
        // the config takes precedence and the order; "herdr" from the file is a duplicate of "Herdr"
        assert_eq!(
            c.vocabulary_terms(),
            ["Herdr", "KOPad", "Syncthing", "KOReader"]
        );
        // a missing file is not an error
        let missing = Config {
            vocabulary_file: Some(dir.join("brak.txt").to_string_lossy().into_owned()),
            ..Config::default()
        };
        assert!(missing.vocabulary_terms().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn vocabulary_validation() {
        let errs = |c: Config| {
            c.validate()
                .into_iter()
                .map(|e| e.field)
                .collect::<Vec<_>>()
        };
        assert!(errs(Config::default()).is_empty());
        let ok = Config {
            vocabulary: vec!["Herdr".into()],
            ..Config::default()
        };
        assert!(errs(ok).is_empty());
        for bad in [
            "",
            "zły\ntermin",
            &"x".repeat(crate::vocabulary::MAX_VOCABULARY_TERM_CHARS + 1),
        ] {
            let c = Config {
                vocabulary: vec![bad.to_owned()],
                ..Config::default()
            };
            assert_eq!(errs(c), ["vocabulary"], "{bad:?}");
        }
        let too_many = Config {
            vocabulary: vec!["a".into(); crate::vocabulary::MAX_VOCABULARY + 1],
            ..Config::default()
        };
        assert_eq!(errs(too_many), ["vocabulary"]);
        for p in ["../etc/passwd", "slownik.txt", "~/a/../b"] {
            let c = Config {
                vocabulary_file: Some(p.into()),
                ..Config::default()
            };
            assert_eq!(errs(c), ["vocabulary_file"], "{p}");
        }
        let good = Config {
            vocabulary_file: Some("~/.config/diktilo/slownik.txt".into()),
            ..Config::default()
        };
        assert!(errs(good).is_empty());
    }

    #[test]
    fn partial_toml_uses_defaults() {
        let c = Config::from_toml("hotkey = \"F10\"\nprewarm_enabled = false\n").unwrap();
        assert_eq!(c.hotkey, "F10");
        assert!(!c.prewarm_enabled);
        assert_eq!(c.model, Config::default().model);
    }

    #[test]
    fn roundtrip() {
        let c = Config {
            llm_api_key: Some("k".into()),
            ..Config::default()
        };
        assert_eq!(Config::from_toml(&c.to_toml().unwrap()).unwrap(), c);
    }

    #[test]
    fn enhance_fields_default_and_parse() {
        let d = Config::default();
        assert!(d.replacements.is_empty() && d.text_formatting && d.llm_system_prompt.is_none());
        assert!(d.filler_words.iter().any(|w| w == "um"));
        let c = Config::from_toml(
            "replacements = [[\"vps, wiele ps\", \"VPS\"], [\"diktilo\", \"Diktilo\"]]\n\
             filler_words = []\ntext_formatting = false\nllm_system_prompt = \"Popraw.\"\n",
        )
        .unwrap();
        assert_eq!(
            c.replacements,
            vec![
                ("vps, wiele ps".to_string(), "VPS".to_string()),
                ("diktilo".to_string(), "Diktilo".to_string())
            ]
        );
        assert!(c.filler_words.is_empty() && !c.text_formatting);
        assert_eq!(c.llm_system_prompt.as_deref(), Some("Popraw."));
        let r = Config {
            replacements: c.replacements.clone(),
            ..Config::default()
        };
        assert_eq!(Config::from_toml(&r.to_toml().unwrap()).unwrap(), r);
    }

    #[test]
    fn paste_fields_default_and_parse() {
        use crate::paste::{PasteMode, PasteShortcut};
        let d = Config::default();
        assert_eq!(d.paste_mode, PasteMode::Type);
        assert_eq!(d.paste_shortcut, PasteShortcut::CtrlV);
        let c = Config::from_toml("paste_mode = \"ctrl_v\"\npaste_shortcut = \"ctrl_shift_v\"\n")
            .unwrap();
        assert_eq!(c.paste_mode, PasteMode::CtrlV);
        assert_eq!(c.paste_shortcut, PasteShortcut::CtrlShiftV);
        assert_eq!(Config::from_toml(&c.to_toml().unwrap()).unwrap(), c);
        assert!(Config::from_toml("paste_mode = \"nonsens\"").is_err());
    }

    #[test]
    fn gamescope_paste_and_feedback_fields() {
        use crate::app::notify::FeedbackMode;
        use crate::paste::PasteMode;
        assert_eq!(Config::default().feedback, FeedbackMode::Notify);
        let c =
            Config::from_toml("paste_mode = \"xdotool_gamescope\"\nfeedback = \"both\"\n").unwrap();
        assert_eq!(c.paste_mode, PasteMode::XdotoolGamescope);
        assert_eq!(c.feedback, FeedbackMode::Both);
        assert_eq!(Config::from_toml(&c.to_toml().unwrap()).unwrap(), c);
        assert!(Config::from_toml("feedback = \"krzyk\"").is_err());
    }

    #[test]
    fn pad_fields() {
        use crate::hotkey::BackendPreference;
        let d = Config::default();
        assert_eq!(d.pad_buttons_file, None);
        let c = Config::from_toml("hotkey_backend = \"pad\"\npad_buttons_file = \"~/pad.json\"\n")
            .unwrap();
        assert_eq!(c.hotkey_backend, BackendPreference::Pad);
        assert_eq!(c.pad_buttons_file.as_deref(), Some("~/pad.json"));
    }

    #[test]
    fn local_engine_fields() {
        use crate::local_engine::Engine;
        let d = Config::default();
        assert_eq!(d.engine, Engine::Speaches);
        assert_eq!(
            d.local_server_path,
            "/home/linuxbrew/.linuxbrew/bin/whisper-server"
        );
        assert_eq!(d.local_port, 18080, "nie 8177 starej usługi Python");
        assert_eq!(
            (d.local_threads, d.local_idle_secs, d.silence_peak),
            (6, 300, 600)
        );
        let c = Config::from_toml(
            "engine = \"local\"\nlocal_model = \"/m/ggml-small.bin\"\nlocal_port = 9000\nsilence_peak = 0\n",
        )
        .unwrap();
        assert_eq!(c.engine, Engine::Local);
        assert_eq!(c.local_model, "/m/ggml-small.bin");
        assert_eq!(
            (c.local_port, c.silence_peak, c.local_threads),
            (9000, 0, 6)
        );
        assert_eq!(Config::from_toml(&c.to_toml().unwrap()).unwrap(), c);
        assert!(Config::from_toml("engine = \"chmura\"").is_err());
    }

    #[test]
    fn hotkey_fields_default_and_parse() {
        use crate::hotkey::{BackendPreference, HotkeyMode};
        let d = Config::default();
        assert_eq!(d.hotkey_mode, HotkeyMode::PushToTalk);
        assert_eq!(d.hotkey_backend, BackendPreference::Auto);
        assert_eq!(
            (d.hotkey_max_recording_secs, d.hotkey_debounce_ms),
            (120, 30)
        );
        let c = Config::from_toml(
            "hotkey_mode = \"toggle\"\nhotkey_backend = \"evdev\"\n\
             hotkey_max_recording_secs = 30\nhotkey_debounce_ms = 0\n",
        )
        .unwrap();
        assert_eq!(c.hotkey_mode, HotkeyMode::Toggle);
        assert_eq!(c.hotkey_backend, BackendPreference::Evdev);
        assert_eq!((c.hotkey_max_recording_secs, c.hotkey_debounce_ms), (30, 0));
        assert_eq!(Config::from_toml(&c.to_toml().unwrap()).unwrap(), c);
        assert!(Config::from_toml("hotkey_mode = \"hold\"\n").is_err());
    }

    /// B9: the printout masks all `*_api_key`, empty ones stay empty.
    #[test]
    fn masked_toml_hides_api_keys_generically() {
        let c = Config {
            llm_api_key: Some("sk-tajny".into()),
            ..Config::default()
        };
        let m = c.to_toml_masked().unwrap();
        assert!(!m.contains("sk-tajny"), "{m}");
        assert!(m.contains("llm_api_key = \"***\""), "{m}");
        assert!(m.contains("speaches_url"), "reszta configu zostaje: {m}");
        // The result is still a valid config TOML.
        assert!(Config::from_toml(&m).is_ok());
        // Empty/absent → no masking.
        let c = Config {
            llm_api_key: Some(String::new()),
            ..Config::default()
        };
        assert!(c.to_toml_masked().unwrap().contains("llm_api_key = \"\""));
        assert!(!Config::default().to_toml_masked().unwrap().contains("***"));
    }

    /// B9: warning about permissions only when the file is readable by others AND there is a key.
    #[test]
    fn warns_on_loose_permissions_only_with_api_key() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("diktilo-cfgperm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let with_key = Config {
            llm_api_key: Some("sk-x".into()),
            ..Config::default()
        };
        std::fs::write(&path, with_key.to_toml().unwrap()).unwrap();
        let set = |m| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();
        set(0o644);
        let w = with_key
            .loose_permissions_warning(&path)
            .expect("ostrzeżenie");
        assert!(w.contains("chmod 600") && !w.contains("sk-x"), "{w}");
        set(0o640);
        assert!(with_key.loose_permissions_warning(&path).is_some());
        set(0o600);
        assert!(with_key.loose_permissions_warning(&path).is_none());
        set(0o644);
        assert!(Config::default().loose_permissions_warning(&path).is_none());
        // load_from still returns the config (the warning is not an error).
        assert_eq!(Config::load_from(&path).unwrap(), with_key);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B9: the LLM client's `Debug` does not reveal the API key.
    #[test]
    fn llm_client_debug_hides_api_key() {
        let c = Config {
            llm_endpoint: "http://127.0.0.1:1/v1".into(),
            llm_api_key: Some("sk-bardzo-tajny".into()),
            ..Config::default()
        };
        let client = crate::enhance::LlmClient::from_config(&c).unwrap().unwrap();
        let d = format!("{client:?}");
        assert!(!d.contains("sk-bardzo-tajny"), "{d}");
        assert!(d.contains("LlmClient"));
    }

    #[test]
    fn missing_file_gives_default() {
        let p = std::env::temp_dir().join("diktilo-nie-istnieje-xyz/config.toml");
        assert_eq!(Config::load_from(&p).unwrap(), Config::default());
    }

    #[test]
    fn env_overrides_path() {
        // the only test touching an environment variable
        std::env::set_var(CONFIG_ENV, "/tmp/diktilo-test.toml");
        assert_eq!(
            config_path().unwrap(),
            PathBuf::from("/tmp/diktilo-test.toml")
        );
        std::env::remove_var(CONFIG_ENV);
    }

    /// Review: `{:?}` on `Config` must not reveal API keys (manual Debug).
    #[test]
    fn debug_does_not_leak_api_keys() {
        let c = Config {
            llm_api_key: Some("sk-tajny-llm".into()),
            speaches_api_key: Some("tajny-speaches".into()),
            ..Config::default()
        };
        let d = format!("{c:?} {c:#?}");
        assert!(
            !d.contains("sk-tajny-llm") && !d.contains("tajny-speaches"),
            "{d}"
        );
        assert!(d.contains("***"), "{d}");
        assert!(d.contains("speaches_url"), "{d}");
    }

    /// P1: every `*_api_key` field must have an entry in `API_KEY_ENDPOINTS` (with an existing
    /// address field) — adding a key without an entry breaks this test.
    #[test]
    fn api_key_table_covers_all_key_fields() {
        let v = serde_json::to_value(Config::default()).unwrap();
        let obj = v.as_object().unwrap();
        let keys: Vec<&String> = obj.keys().filter(|k| k.ends_with("_api_key")).collect();
        assert!(keys.len() >= 2, "{keys:?}");
        for k in keys {
            let url =
                endpoint_field(k).unwrap_or_else(|| panic!("{k} bez wpisu w API_KEY_ENDPOINTS"));
            assert!(obj.contains_key(url), "{k} → {url}: brak takiego pola");
        }
        for (k, u) in API_KEY_ENDPOINTS {
            assert!(obj.contains_key(*k) && obj.contains_key(*u), "{k}/{u}");
        }
    }

    /// F1 (TASK-57): every `Config` field is classified — protected (program, from the file only)
    /// or editable from the GUI; a new field without a classification breaks this test.
    #[test]
    fn fidbek_http_fields_are_protected_and_validated() {
        for f in ["fidbek_http_url", "fidbek_token_file", "fidbek_tikety_cmd"] {
            assert!(PROTECTED_FIELDS.contains(&f), "{f} musi być chronione (adres, do którego idzie token)");
        }
        for ok in [
            "https://deck-host.example.ts.net/api/prosba",
            "https://host:8443/api/prosba",
            "http://127.0.0.1:9877/api/prosba",
            "http://localhost:9877/api/prosba",
        ] {
            assert_eq!(http_url_problem(ok), None, "{ok}");
        }
        for bad in [
            "http://deck-host.example.ts.net/api/prosba",
            "http://100.64.0.10:9877/api/prosba",
            "ftp://x/api",
            "https://",
            "https://user:haslo@host/api/prosba",
            "https://host/a b",
            "host/api/prosba",
            "https://host/\u{7}",
        ] {
            assert!(http_url_problem(bad).is_some(), "{bad}");
        }
        let mut cfg = Config::default();
        cfg.fidbek_http_url = Some("http://example.com/api/prosba".into());
        cfg.fidbek_token_file = Some("token".into());
        let errs = cfg.validate();
        assert!(errs.iter().any(|e| e.field == "fidbek_http_url"));
        assert!(errs.iter().any(|e| e.field == "fidbek_token_file"));
        cfg.fidbek_http_url = Some("https://h.ts.net/api/prosba".into());
        cfg.fidbek_token_file = Some("~/.config/diktilo/fidbek-token".into());
        assert!(cfg.validate().iter().all(|e| e.field != "fidbek_http_url" && e.field != "fidbek_token_file"));
        assert!(cfg.fidbek_token_path().unwrap().ends_with(".config/diktilo/fidbek-token"));
    }

    #[test]
    fn tiketilo_fields_are_protected_validated_and_off_by_default() {
        for f in ["tiketilo_okno", "tiketilo_url", "tiketilo_okno_cmd"] {
            assert!(PROTECTED_FIELDS.contains(&f), "{f} musi być chronione (otwiera okno ze zdalną stroną)");
        }
        let mut cfg = Config::default();
        assert!(!cfg.tiketilo_okno, "domyślnie wyłączony: Diktilo działa jak dotąd");
        assert_eq!(cfg.tiketilo_url_or_default(), crate::tiketilo::DEFAULT_URL);
        assert!(cfg.validate().iter().all(|e| !e.field.starts_with("tiketilo")));
        cfg.tiketilo_url = Some("  https://host.ts.net:10011/?ui=deck ".into());
        assert_eq!(cfg.tiketilo_url_or_default(), "https://host.ts.net:10011/?ui=deck");
        assert!(cfg.validate().iter().all(|e| e.field != "tiketilo_url"), "https po tailnecie przechodzi");
        cfg.tiketilo_url = Some("   ".into());
        assert_eq!(cfg.tiketilo_url_or_default(), crate::tiketilo::DEFAULT_URL, "puste = domyślny");
        for bad in ["http://host.ts.net:10011/", "https://u:p@host/", "ftp://x", "https://host/a b", "host:10011"] {
            cfg.tiketilo_url = Some(bad.into());
            assert!(cfg.validate().iter().any(|e| e.field == "tiketilo_url"), "{bad}");
        }
        cfg.tiketilo_url = None;
        cfg.tiketilo_okno_cmd = Some("steam steam://rungameid/1\n".into());
        assert!(cfg.validate().iter().any(|e| e.field == "tiketilo_okno_cmd"));
        cfg.tiketilo_okno_cmd = Some("diktilo-okno-box --tiketilo".into());
        assert!(cfg.validate().iter().all(|e| e.field != "tiketilo_okno_cmd"));
        // from a TOML file
        let c = Config::from_toml("tiketilo_okno = true\ntiketilo_url = \"https://h.ts.net/\"\n").unwrap();
        assert!(c.tiketilo_okno);
    }

    #[test]
    fn field_classes_cover_all_config_fields() {
        let v = serde_json::to_value(Config::default()).unwrap();
        let obj = v.as_object().unwrap();
        for k in obj.keys() {
            let p = PROTECTED_FIELDS.contains(&k.as_str());
            let g = GUI_FIELDS.contains(&k.as_str());
            assert!(
                p ^ g,
                "{k}: musi być dokładnie w PROTECTED_FIELDS albo GUI_FIELDS"
            );
        }
        for k in PROTECTED_FIELDS.iter().chain(GUI_FIELDS) {
            assert!(obj.contains_key(*k), "{k}: brak takiego pola w Config");
        }
        assert!(PROTECTED_FIELDS.contains(&"local_server_path"));
        // fields pointing to a program — protected; a name with `_path` in the config = program
        for k in obj.keys().filter(|k| k.ends_with("_server_path")) {
            assert!(PROTECTED_FIELDS.contains(&k.as_str()), "{k}");
        }
    }

    #[test]
    fn protected_changes_only_on_difference() {
        let old = Config::default();
        assert!(old.protected_changes(&old).unwrap().is_empty());
        let new = Config {
            local_server_path: "/tmp/x".into(),
            engine: crate::local_engine::Engine::Local,
            ..Config::default()
        };
        let e = new.protected_changes(&old).unwrap();
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].field, "local_server_path");
        assert!(e[0].message.contains("config.toml"));
    }

    #[test]
    fn endpoint_normalization() {
        assert!(same_endpoint(
            "https://OpenRouter.ai/api/v1/",
            "https://openrouter.ai/api/v1"
        ));
        assert!(same_endpoint(
            "https://a.example:443/v1",
            "https://a.example/v1"
        ));
        assert!(same_endpoint(" http://h:8000 ", "http://h:8000/"));
        assert!(!same_endpoint(
            "http://a.example/v1",
            "https://a.example/v1"
        ));
        assert!(!same_endpoint(
            "https://a.example/v1",
            "https://a.example:8443/v1"
        ));
        assert!(!same_endpoint(
            "https://a.example/v1",
            "https://a.example/v2"
        ));
        assert!(!same_endpoint(
            "https://a.example/v1",
            "https://b.example/v1"
        ));
        assert!(!same_endpoint(
            "https://u@a.example/v1",
            "https://a.example/v1"
        ));
        assert!(same_endpoint("", ""));
        assert!(!same_endpoint("", "https://a.example"));
    }

    /// P1: `unmask_from` alone does not carry the key over to a changed address.
    #[test]
    fn unmask_does_not_carry_key_to_changed_endpoint() {
        let old = Config {
            llm_endpoint: "https://openrouter.ai/api/v1".into(),
            llm_api_key: Some("sk-tajny".into()),
            ..Config::default()
        };
        let mut new = old.masked().unwrap();
        assert_eq!(
            new.unmask_from(&old).unwrap().llm_api_key.as_deref(),
            Some("sk-tajny")
        );
        new.llm_endpoint = "https://zly.example/v1".into();
        assert_eq!(new.masked_key_rebinds(&old).unwrap().len(), 1);
        let un = new.unmask_from(&old).unwrap();
        assert!(
            un.llm_api_key.as_deref().is_none_or(str::is_empty),
            "{un:?}"
        );
    }

    /// Review: warning about a key sent in clear text to an untrusted host.
    #[test]
    fn plaintext_secret_warns_only_for_untrusted_hosts() {
        let mk = |url: &str, key: Option<&str>| Config {
            speaches_url: url.into(),
            speaches_api_key: key.map(Into::into),
            ..Config::default()
        };
        // default address in the tailnet, loopback, ts.net, https — no warnings
        for u in [
            "http://100.64.0.10:8000",
            "http://127.0.0.1:8000",
            "http://localhost:8000",
            "ws://[::1]:8000",
            "http://host.example.ts.net:8000",
            "https://example.org/v1",
            "wss://example.org",
        ] {
            assert!(
                mk(u, Some("k")).plaintext_secret_warnings().is_empty(),
                "{u}"
            );
        }
        // public host over http/ws with a key → warning
        for u in [
            "http://example.org:8000",
            "ws://203.0.113.5",
            "http://192.168.1.10:8000",
            "http://100.128.0.1",
        ] {
            assert_eq!(mk(u, Some("k")).plaintext_secret_warnings().len(), 1, "{u}");
        }
        // without a key (or empty) — nothing to warn about
        assert!(mk("http://example.org", None)
            .plaintext_secret_warnings()
            .is_empty());
        assert!(mk("http://example.org", Some(""))
            .plaintext_secret_warnings()
            .is_empty());
        // llm_endpoint too
        let c = Config {
            llm_endpoint: "http://api.example.org/v1".into(),
            llm_api_key: Some("sk".into()),
            ..Config::default()
        };
        assert_eq!(c.plaintext_secret_warnings().len(), 1);
    }

    #[test]
    fn audio_device_allowlist_is_semantic() {
        for ok in [
            "default",
            "pulse",
            "hw:0,0",
            "Hw:CARD=PCH,DEV=0",
            "plughw:CARD=PCH,DEV=0",
            "front:CARD=x",
            "usbstream:CARD=1",
            "alsa_input.pci-0000_04_00.5-platform-acp5x_mach.0.HiFi__Internal_Mic__source",
            "bluez_input.C8_24_78_7B_12_95.0",
        ] {
            assert!(is_safe_audio_device(ok), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "tee:null,/tmp/x,raw",
            "tee:null,|touch /tmp/x,raw",
            "file:/tmp/x,raw",
            "file:|cmd",
            "TEE:null,|x",
            " tee:null,|x",
            "hw :0",
            "plug:tee:a",
            "shm:a,b",
            "ladspa:a",
            "dmix:a",
            "hw:0,0\n",
            "a|b",
            "hw:CARD=X;rm",
            "$(touch /tmp/x)",
            "`id`",
            "../../etc",
            "hw:a/b",
            "hw:a b",
            "hw:~",
        ] {
            assert!(!is_safe_audio_device(bad), "{bad:?}");
        }
        assert!(!is_safe_audio_device(&"a".repeat(257)));
        // every allowed prefix is a plain name (no separators)
        for p in ALSA_DEVICE_PREFIXES {
            assert!(is_safe_audio_device(&format!("{p}:CARD=0,DEV=0")), "{p}");
        }
        for p in [
            "tee", "file", "shm", "ladspa", "plug", "route", "dmix", "asym", "multi",
        ] {
            assert!(!is_safe_audio_device(&format!("{p}:x")), "{p}");
        }
    }

    #[test]
    fn text_lists_are_bounded() {
        let errs = |c: Config| {
            c.validate()
                .into_iter()
                .map(|e| e.field)
                .collect::<Vec<_>>()
        };
        assert!(errs(Config::default()).is_empty());
        let c = Config {
            filler_words: vec!["um".into(); MAX_FILLER_WORDS + 1],
            ..Config::default()
        };
        assert_eq!(errs(c), ["filler_words"]);
        let c = Config {
            filler_words: vec!["x".repeat(MAX_FILLER_WORD_CHARS + 1)],
            ..Config::default()
        };
        assert_eq!(errs(c), ["filler_words"]);
        let c = Config {
            replacements: vec![("a".into(), "b".into()); MAX_REPLACEMENTS + 1],
            ..Config::default()
        };
        assert_eq!(errs(c), ["replacements"]);
        let c = Config {
            replacements: vec![("a".into(), "b".repeat(MAX_REPLACEMENT_CHARS + 1))],
            ..Config::default()
        };
        assert_eq!(errs(c), ["replacements"]);
        let c = Config {
            replacements: vec![("a".repeat(MAX_REPLACEMENT_ORIGINAL_CHARS + 1), "b".into())],
            ..Config::default()
        };
        assert_eq!(errs(c), ["replacements"]);
    }
    #[test]
    fn lead_trim_and_korekto_file_are_validated() {
        let ok = Config::default();
        assert_eq!(ok.lead_trim_ms, DEFAULT_LEAD_TRIM_MS);
        assert!(ok.korekto_path().is_none());
        let c = Config {
            lead_trim_ms: MAX_LEAD_TRIM_MS + 1,
            ..Config::default()
        };
        assert!(c.validate().iter().any(|f| f.field == "lead_trim_ms"));
        let c = Config {
            korekto_file: Some("../etc/passwd".into()),
            ..Config::default()
        };
        assert!(c.validate().iter().any(|f| f.field == "korekto_file"));
        let c = Config {
            korekto_file: Some("~/.config/diktilo/korekto.json".into()),
            ..Config::default()
        };
        assert!(c.validate().is_empty());
        assert!(c.korekto_path().unwrap().ends_with(".config/diktilo/korekto.json"));
    }
}
