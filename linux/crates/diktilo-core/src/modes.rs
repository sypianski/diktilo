//! Tryby (profile wyjścia) i cele zapisu (TASK-47) — odpowiednik `OutputProfile.swift` /
//! `SaveTarget.swift` z macOS, w uproszczeniu do potrzeb Linuksa.
//!
//! Plik: `~/.config/diktilo/tryby.toml` ([`crate::paths::modes_path`]), zapis atomowy `0600`.
//! Brak pliku = jeden wbudowany tryb „Wklej” (domyślny).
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
//! save_target = "notatki"     # cel zapisu o pasującym rodzaju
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
//! **Wykonanie** celów zapisu ([`deliver_to_target`]) to na razie stub — model, walidacja
//! i CRUD działają; renderowanie nazwy pliku ([`render_filename`]) jest gotowe.

use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::error::{CommandError, FieldError};
use crate::paths;
use crate::util::{self, Civil};

/// Dokąd trafia tekst w danym trybie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    /// Wpisanie/wklejenie do aktywnego okna (jak dotąd demon).
    Paste,
    /// Tylko schowek.
    Clipboard,
    /// Plik — cel zapisu typu `file`.
    File,
    /// Polecenie (argv bez powłoki) z tekstem na stdin — cel typu `command`.
    Command,
    /// URL z tekstem — cel typu `url`.
    Url,
}

impl OutputKind {
    /// Czy tryb wymaga celu zapisu (i jakiego rodzaju).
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

/// Tryb = profil wyjścia.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputProfile {
    /// Identyfikator: `[a-z0-9_-]`, 1–64 znaki, unikalny.
    pub id: String,
    pub name: String,
    /// Ikona (emoji albo nazwa ikony), ≤ 32 znaki.
    #[serde(default)]
    pub icon: String,
    pub output: OutputKind,
    /// Id celu zapisu — wymagany dla `file`/`command`/`url`, zakazany dla `paste`/`clipboard`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_target: Option<String>,
    /// Poprawka LLM włączona (domyślnie tak).
    #[serde(default = "yes")]
    pub enhance: bool,
    /// Własny prompt LLM tego trybu (`None` = prompt z configu).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_prompt: Option<String>,
    /// Język dyktowania (`None` = z configu).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

impl OutputProfile {
    /// Wbudowany tryb domyślny.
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

/// Format pliku celu `file`.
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

/// Rodzaj celu zapisu (bez parametrów).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    File,
    Command,
    Url,
}

/// Strategia celu zapisu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SaveTargetKind {
    /// Plik w katalogu `directory` (`/…` albo `~/…`) o nazwie z szablonu
    /// (`{date}`, `{time}`, `{datetime}`, `{slug}`) + rozszerzenie formatu.
    File {
        directory: String,
        filename_template: String,
        #[serde(default)]
        format: FileFormat,
        /// Dopisywanie do istniejącego pliku zamiast nowego.
        #[serde(default)]
        append: bool,
    },
    /// Polecenie uruchamiane BEZ powłoki: napis dzielony na argv (pierwszy token = program,
    /// reszta = argumenty), tekst przez stdin — nigdy `sh -c` ani tekst w argv. Utworzenie/zmiana
    /// celu wymaga natywnego potwierdzenia (poza WebView). Walidacja: niepusty, max 4096,
    /// bez znaków sterujących (np. nowej linii). Wykonanie (`deliver_to_target`) to wciąż stub.
    Command { command: String },
    /// URL `http(s)://` z `{text}` (tekst zakodowany procentowo).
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

/// Cel zapisu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveTarget {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub icon: String,
    #[serde(flatten)]
    pub kind: SaveTargetKind,
}

/// Zawartość `tryby.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModesFile {
    /// Id trybu domyślnego (musi istnieć, gdy są tryby).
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

/// Język: `None`, `"auto"` albo kod ISO 639 (2–3 małe litery ASCII).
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

/// Katalog domowy do rozwijania `~` (wydzielone dla testów).
fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Rozwija `~`/`~/…` względem `home`.
pub fn expand_home(dir: &str, home: &Path) -> PathBuf {
    if dir == "~" {
        home.to_path_buf()
    } else if let Some(rest) = dir.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(dir)
    }
}

/// Walidacja celu zapisu względem katalogu domowego `home`.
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
    /// Pełna walidacja: pola, unikalność id, odwołania do celów, tryb domyślny.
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

    /// Tryb domyślny (jeśli jest).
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

/// Renderuje nazwę pliku z szablonu: `{date}` = `2026-10-07`, `{time}` = `14-05-09`,
/// `{datetime}` = `2026-10-07_14-05-09`, `{slug}` = początek tekstu ([`util::slug`], ≤40)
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

/// Wykonanie celu zapisu — **stub** (TASK-47: tylko model i CRUD).
pub fn deliver_to_target(target: &SaveTarget, _text: &str) -> Result<(), CommandError> {
    Err(CommandError::Failed(format!(
        "wykonanie celu zapisu „{}” nie jest jeszcze zaimplementowane",
        target.name
    )))
}

/// Magazyn trybów w pliku TOML (wczytaj → zmień → waliduj → zapisz atomowo `0600`).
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

    /// Wczytuje plik; brak pliku = [`ModesFile::default`].
    pub fn load(&self) -> Result<ModesFile, CommandError> {
        match std::fs::read_to_string(&self.path) {
            Ok(s) => Ok(ModesFile::from_toml(&s)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ModesFile::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Waliduje i zapisuje całość.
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

    /// Dodaje tryb; pusty `id` → wygenerowany. Pierwszy tryb zostaje domyślnym.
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

    /// Zastępuje tryb o tym samym id.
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

    /// Usuwa tryb; gdy był domyślny, domyślnym zostaje pierwszy pozostały.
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

    /// Dodaje cel zapisu; pusty `id` → wygenerowany.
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

    /// Usuwa cel zapisu — błąd, gdy używa go jakiś tryb.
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
