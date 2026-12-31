//! Modes (output profiles) and save targets (TASK-47) — the counterpart of `OutputProfile.swift` /
//! `SaveTarget.swift` from macOS, simplified to Linux needs.
//!
//! File: `~/.config/diktilo/tryby.toml` ([`crate::paths::modes_path`]), atomic write `0600`.
//! No file = a single built-in mode „Wklej” ("Paste", the default).
//!
//! ```toml
//! default_mode = "wklej"
//!
//! [[modes]]
//! id = "wklej"
//! name = "Wklej"
//! icon = "📋"
//! output = "paste"            # paste | clipboard | file | command | url
//!
//! [[modes]]
//! id = "notatka"
//! name = "Notatka"
//! output = "file"
//! save_target = "notatki"     # a save target of the matching kind
//! llm_prompt = "Zrób z tego notatkę w punktach."
//! language = "pl"
//!
//! [[targets]]
//! id = "notatki"
//! name = "Notatki"
//! type = "file"               # file | command | url
//! directory = "~/Notatki"
//! filename_template = "{date}-{slug}"
//! format = "markdown"
//! append = false
//! ```
//!
//! **Execution** of save targets ([`deliver_to_target`]) is a stub for now — the model, validation
//! and CRUD work; filename rendering ([`render_filename`]) is ready.

use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::error::{CommandError, FieldError};
use crate::paths;
use crate::util::{self, Civil};

/// Where the text goes in a given mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    /// Typing/pasting into the active window (as the daemon did so far).
    Paste,
    /// Clipboard only.
    Clipboard,
    /// File — a save target of type `file`.
    File,
    /// Command (argv without a shell) with the text on stdin — a target of type `command`.
    Command,
    /// URL with the text — a target of type `url`.
    Url,
}

impl OutputKind {
    /// Whether the mode requires a save target (and of what kind).
    pub fn target_kind(self) -> Option<TargetKind> {
        match self {
            OutputKind::Paste | OutputKind::Clipboard => None,
            OutputKind::File => Some(TargetKind::File),
            OutputKind::Command => Some(TargetKind::Command),
            OutputKind::Url => Some(TargetKind::Url),
        }
    }
}

fn yes() -> bool {
    true
}

/// Mode = output profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputProfile {
    /// Identifier: `[a-z0-9_-]`, 1–64 characters, unique.
    pub id: String,
    pub name: String,
    /// Icon (emoji or an icon name), ≤ 32 characters.
    #[serde(default)]
    pub icon: String,
    pub output: OutputKind,
    /// Id of the save target — required for `file`/`command`/`url`, forbidden for `paste`/`clipboard`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_target: Option<String>,
    /// LLM enhancement enabled (yes by default).
    #[serde(default = "yes")]
    pub enhance: bool,
    /// This mode's own LLM prompt (`None` = the prompt from the config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_prompt: Option<String>,
    /// Dictation language (`None` = from the config).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

impl OutputProfile {
    /// Built-in default mode.
    pub fn builtin_paste() -> Self {
        Self {
            id: "wklej".into(),
            name: "Wklej".into(),
            icon: "📋".into(),
            output: OutputKind::Paste,
            save_target: None,
            enhance: true,
            llm_prompt: None,
            language: None,
        }
    }
}

/// Format of the `file` target file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileFormat {
    #[default]
    Markdown,
    PlainText,
}

impl FileFormat {
    pub fn extension(self) -> &'static str {
        match self {
            FileFormat::Markdown => "md",
            FileFormat::PlainText => "txt",
        }
    }
}

/// Kind of a save target (without parameters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    File,
    Command,
    Url,
}

/// Save target strategy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SaveTargetKind {
    /// A file in the directory `directory` (`/…` or `~/…`) named from the template
    /// (`{date}`, `{time}`, `{datetime}`, `{slug}`) + the format extension.
    File {
        directory: String,
        filename_template: String,
        #[serde(default)]
        format: FileFormat,
        /// Appending to an existing file instead of a new one.
        #[serde(default)]
        append: bool,
    },
    /// A command run WITHOUT a shell: the string is split into argv (the first token = the program,
    /// the rest = arguments), the text via stdin — never `sh -c` nor the text in argv. Creating/changing
    /// a target requires native confirmation (outside the WebView). Validation: non-empty, max 4096,
    /// no control characters (e.g. a newline). Execution (`deliver_to_target`) is still a stub.
    Command { command: String },
    /// A `http(s)://` URL with `{text}` (the text percent-encoded).
    Url { template: String },
}

impl SaveTargetKind {
    pub fn kind(&self) -> TargetKind {
        match self {
            SaveTargetKind::File { .. } => TargetKind::File,
            SaveTargetKind::Command { .. } => TargetKind::Command,
            SaveTargetKind::Url { .. } => TargetKind::Url,
        }
    }
}

/// Save target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveTarget {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub icon: String,
    #[serde(flatten)]
    pub kind: SaveTargetKind,
}

/// Contents of `tryby.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModesFile {
    /// Id of the default mode (must exist when there are modes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<String>,
    #[serde(default)]
    pub modes: Vec<OutputProfile>,
    #[serde(default)]
    pub targets: Vec<SaveTarget>,
}

impl Default for ModesFile {
    fn default() -> Self {
        Self {
            default_mode: Some("wklej".into()),
            modes: vec![OutputProfile::builtin_paste()],
            targets: Vec::new(),
        }
    }
}

const TOKENS: [&str; 4] = ["{date}", "{time}", "{datetime}", "{slug}"];

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Language: `None`, `"auto"` or an ISO 639 code (2–3 lowercase ASCII letters).
pub fn valid_language(lang: Option<&str>) -> bool {
    match lang {
        None | Some("auto") => true,
        Some(l) => (2..=3).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_lowercase()),
    }
}

fn check_common(errs: &mut Vec<FieldError>, prefix: &str, id: &str, name: &str, icon: &str) {
    if !valid_id(id) {
        errs.push(FieldError::new(
            format!("{prefix}.id"),
            "id: 1–64 znaki z zakresu a–z, 0–9, „-”, „_”",
        ));
    }
    let n = name.trim().chars().count();
    if n == 0 || n > 80 {
        errs.push(FieldError::new(
            format!("{prefix}.name"),
            "nazwa nie może być pusta (max 80 znaków)",
        ));
    }
    if icon.chars().count() > 32 {
        errs.push(FieldError::new(
            format!("{prefix}.icon"),
            "ikona: max 32 znaki",
        ));
    }
}

/// Home directory for expanding `~` (factored out for tests).
fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Expands `~`/`~/…` relative to `home`.
pub fn expand_home(dir: &str, home: &Path) -> PathBuf {
    if dir == "~" {
        home.to_path_buf()
    } else if let Some(rest) = dir.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(dir)
    }
}

/// Validation of a save target relative to the home directory `home`.
pub fn validate_target(t: &SaveTarget, home: &Path) -> Vec<FieldError> {
    let mut errs = Vec::new();
    let p = format!("targets[{}]", t.id);
    check_common(&mut errs, &p, &t.id, &t.name, &t.icon);
    match &t.kind {
        SaveTargetKind::File {
            directory,
            filename_template,
            ..
        } => {
            let d = directory.trim();
            if !(d.starts_with('/') || d == "~" || d.starts_with("~/")) || d.contains('\0') {
                errs.push(FieldError::new(
                    format!("{p}.directory"),
                    "katalog musi być ścieżką bezwzględną (/…) albo zaczynać się od ~/",
                ));
            } else {
                let full = expand_home(d, home);
                if full.components().any(|c| c == Component::ParentDir) {
                    errs.push(FieldError::new(
                        format!("{p}.directory"),
                        "katalog nie może zawierać „..”",
                    ));
                } else if paths::is_in_legacy_state_dir(&full, home) {
                    errs.push(FieldError::new(
                        format!("{p}.directory"),
                        "~/.local/state/diktilo należy do starej usługi — wybierz inny katalog",
                    ));
                }
            }
            let tpl = filename_template.trim();
            let mut rest = tpl.to_string();
            for tok in TOKENS {
                rest = rest.replace(tok, "");
            }
            if tpl.is_empty()
                || tpl.starts_with('.')
                || tpl.contains('/')
                || tpl.contains('\0')
                || tpl.chars().count() > 120
            {
                errs.push(FieldError::new(
                    format!("{p}.filename_template"),
                    "szablon nazwy: niepusty, bez „/”, nie zaczyna się od „.”, max 120 znaków",
                ));
            } else if rest.contains('{') || rest.contains('}') {
                errs.push(FieldError::new(
                    format!("{p}.filename_template"),
                    "nieznany znacznik — dozwolone: {date}, {time}, {datetime}, {slug}",
                ));
            }
        }
        SaveTargetKind::Command { command } => {
            if command.trim().is_empty()
                || command.chars().any(char::is_control)
                || command.len() > 4096
            {
                errs.push(FieldError::new(
                    format!("{p}.command"),
                    "polecenie: program i argumenty w jednej linii, bez znaków sterujących \
                     (max 4096 znaków)",
                ));
            }
        }
        SaveTargetKind::Url { template } => {
            let t = template.trim();
            let lower = t.to_ascii_lowercase();
            if !(lower.starts_with("http://") || lower.starts_with("https://"))
                || t.len() > 4096
                || t.chars().any(char::is_whitespace)
            {
                errs.push(FieldError::new(
                    format!("{p}.template"),
                    "URL musi zaczynać się od http:// lub https:// (bez spacji, max 4096 znaków)",
                ));
            }
        }
    }
    errs
}

impl ModesFile {
    /// Full validation: fields, id uniqueness, target references, default mode.
    pub fn validate(&self) -> Vec<FieldError> {
        self.validate_with_home(&home())
    }

    pub fn validate_with_home(&self, home: &Path) -> Vec<FieldError> {
        let mut errs = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for t in &self.targets {
            errs.extend(validate_target(t, home));
            if !seen.insert(t.id.as_str()) {
                errs.push(FieldError::new(
                    format!("targets[{}].id", t.id),
                    "powtórzone id celu",
                ));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for m in &self.modes {
            let p = format!("modes[{}]", m.id);
            check_common(&mut errs, &p, &m.id, &m.name, &m.icon);
            if !seen.insert(m.id.as_str()) {
                errs.push(FieldError::new(format!("{p}.id"), "powtórzone id trybu"));
            }
            match (m.output.target_kind(), &m.save_target) {
                (None, Some(_)) => errs.push(FieldError::new(
                    format!("{p}.save_target"),
                    "wklejanie/schowek nie używa celu zapisu",
                )),
                (Some(_), None) => errs.push(FieldError::new(
                    format!("{p}.save_target"),
                    "ten rodzaj wyjścia wymaga celu zapisu",
                )),
                (Some(kind), Some(tid)) => match self.targets.iter().find(|t| &t.id == tid) {
                    None => errs.push(FieldError::new(
                        format!("{p}.save_target"),
                        format!("nie ma celu zapisu „{tid}”"),
                    )),
                    Some(t) if t.kind.kind() != kind => errs.push(FieldError::new(
                        format!("{p}.save_target"),
                        "rodzaj celu zapisu nie pasuje do wyjścia trybu",
                    )),
                    Some(_) => {}
                },
                (None, None) => {}
            }
            if m.llm_prompt
                .as_deref()
                .is_some_and(|s| s.chars().count() > 8000)
            {
                errs.push(FieldError::new(
                    format!("{p}.llm_prompt"),
                    "prompt: max 8000 znaków",
                ));
            }
            if !valid_language(m.language.as_deref()) {
                errs.push(FieldError::new(
                    format!("{p}.language"),
                    "język: kod ISO (np. „pl”) albo „auto”",
                ));
            }
        }
        match &self.default_mode {
            Some(d) if !self.modes.iter().any(|m| &m.id == d) => errs.push(FieldError::new(
                "default_mode",
                format!("nie ma trybu „{d}”"),
            )),
            None if !self.modes.is_empty() => {
                errs.push(FieldError::new("default_mode", "brak trybu domyślnego"))
            }
            _ => {}
        }
        errs
    }

    /// Default mode (if any).
    pub fn default_profile(&self) -> Option<&OutputProfile> {
        let d = self.default_mode.as_deref()?;
        self.modes.iter().find(|m| m.id == d)
    }

    pub fn from_toml(s: &str) -> crate::error::Result<Self> {
        toml::from_str(s).map_err(|e| crate::error::Error::Config(format!("tryby: {e}")))
    }

    pub fn to_toml(&self) -> crate::error::Result<String> {
        toml::to_string_pretty(self).map_err(|e| crate::error::Error::Config(format!("tryby: {e}")))
    }
}

/// Renders a filename from a template: `{date}` = `2026-10-07`, `{time}` = `14-05-09`,
/// `{datetime}` = `2026-10-07_14-05-09`, `{slug}` = the start of the text ([`util::slug`], ≤40)
/// + `.md`/`.txt`.
pub fn render_filename(template: &str, now: &Civil, text: &str, format: FileFormat) -> String {
    let date = now.date();
    let time = now.time_for_filename();
    let name = template
        .trim()
        .replace("{datetime}", &format!("{date}_{time}"))
        .replace("{date}", &date)
        .replace("{time}", &time)
        .replace("{slug}", &util::slug(text, 40));
    format!("{name}.{}", format.extension())
}

/// Executing a save target — a **stub** (TASK-47: only the model and CRUD).
pub fn deliver_to_target(target: &SaveTarget, _text: &str) -> Result<(), CommandError> {
    Err(CommandError::Failed(format!(
        "wykonanie celu zapisu „{}” nie jest jeszcze zaimplementowane",
        target.name
    )))
}

/// Modes store in a TOML file (load → change → validate → save atomically `0600`).
#[derive(Debug)]
pub struct ModesStore {
    path: PathBuf,
    lock: Mutex<()>,
}

fn invalid(errs: Vec<FieldError>) -> Result<(), CommandError> {
    if errs.is_empty() {
        Ok(())
    } else {
        Err(CommandError::Invalid(errs))
    }
}

impl ModesStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads the file; no file = [`ModesFile::default`].
    pub fn load(&self) -> Result<ModesFile, CommandError> {
        match std::fs::read_to_string(&self.path) {
            Ok(s) => Ok(ModesFile::from_toml(&s)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ModesFile::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Validates and saves the whole.
    pub fn save(&self, file: &ModesFile) -> Result<(), CommandError> {
        invalid(file.validate())?;
        paths::write_atomic_private(&self.path, file.to_toml()?.as_bytes())?;
        Ok(())
    }

    fn modify(
        &self,
        f: impl FnOnce(&mut ModesFile) -> Result<(), CommandError>,
    ) -> Result<ModesFile, CommandError> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.load()?;
        f(&mut file)?;
        self.save(&file)?;
        Ok(file)
    }

    /// Adds a mode; an empty `id` → generated. The first mode becomes the default.
    pub fn add_mode(&self, mut p: OutputProfile) -> Result<ModesFile, CommandError> {
        if p.id.is_empty() {
            p.id = util::new_id().to_ascii_lowercase();
        }
        self.modify(|f| {
            if f.modes.iter().any(|m| m.id == p.id) {
                return invalid(vec![FieldError::new(
                    format!("modes[{}].id", p.id),
                    "tryb o tym id już istnieje",
                )]);
            }
            if f.default_mode.is_none() {
                f.default_mode = Some(p.id.clone());
            }
            f.modes.push(p);
            Ok(())
        })
    }

    /// Replaces the mode with the same id.
    pub fn update_mode(&self, p: OutputProfile) -> Result<ModesFile, CommandError> {
        self.modify(|f| {
            let slot = f
                .modes
                .iter_mut()
                .find(|m| m.id == p.id)
                .ok_or_else(|| CommandError::NotFound(format!("tryb {}", p.id)))?;
            *slot = p;
            Ok(())
        })
    }

    /// Removes a mode; when it was the default, the first remaining one becomes the default.
    pub fn remove_mode(&self, id: &str) -> Result<ModesFile, CommandError> {
        self.modify(|f| {
            let before = f.modes.len();
            f.modes.retain(|m| m.id != id);
            if f.modes.len() == before {
                return Err(CommandError::NotFound(format!("tryb {id}")));
            }
            if f.default_mode.as_deref() == Some(id) {
                f.default_mode = f.modes.first().map(|m| m.id.clone());
            }
            Ok(())
        })
    }

    pub fn set_default_mode(&self, id: &str) -> Result<ModesFile, CommandError> {
        self.modify(|f| {
            if !f.modes.iter().any(|m| m.id == id) {
                return Err(CommandError::NotFound(format!("tryb {id}")));
            }
            f.default_mode = Some(id.to_string());
            Ok(())
        })
    }

    /// Adds a save target; an empty `id` → generated.
    pub fn add_target(&self, mut t: SaveTarget) -> Result<ModesFile, CommandError> {
        if t.id.is_empty() {
            t.id = util::new_id().to_ascii_lowercase();
        }
        self.modify(|f| {
            if f.targets.iter().any(|x| x.id == t.id) {
                return invalid(vec![FieldError::new(
                    format!("targets[{}].id", t.id),
                    "cel o tym id już istnieje",
                )]);
            }
            f.targets.push(t);
            Ok(())
        })
    }

    pub fn update_target(&self, t: SaveTarget) -> Result<ModesFile, CommandError> {
        self.modify(|f| {
            let slot = f
                .targets
                .iter_mut()
                .find(|x| x.id == t.id)
                .ok_or_else(|| CommandError::NotFound(format!("cel zapisu {}", t.id)))?;
            *slot = t;
            Ok(())
        })
    }

    /// Removes a save target — an error when some mode uses it.
    pub fn remove_target(&self, id: &str) -> Result<ModesFile, CommandError> {
        self.modify(|f| {
            if let Some(m) = f
                .modes
                .iter()
                .find(|m| m.save_target.as_deref() == Some(id))
            {
                return invalid(vec![FieldError::new(
                    format!("targets[{id}]"),
                    format!("cel jest używany przez tryb „{}”", m.name),
                )]);
            }
            let before = f.targets.len();
            f.targets.retain(|t| t.id != id);
            if f.targets.len() == before {
                return Err(CommandError::NotFound(format!("cel zapisu {id}")));
            }
            Ok(())
        })
    }
}
