//! Language of the messages shown to the user: overlay, notifications, `diktilo setup` and the most common errors.
//!
//! The interface was written in Polish; `ui_language` in the config switches the texts that have an English
//! version. No field = Polish, so existing installations stay as they are; `diktilo setup` writes the field
//! for new ones. The choice is one value per process, set once when the config is loaded.

use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

/// `ui_language` in the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiLanguage {
    #[default]
    Pl,
    En,
    /// From the environment (`LC_ALL` > `LC_MESSAGES` > `LANG`): Polish for `pl*`, English for the rest.
    Auto,
}

impl UiLanguage {
    /// `Pl` or `En` (never `Auto`), with an injected environment.
    pub fn resolve_with(self, var: impl Fn(&str) -> Option<String>) -> Self {
        match self {
            UiLanguage::Auto => {
                let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
                    .iter()
                    .find_map(|k| var(k).filter(|v| !v.trim().is_empty()));
                if locale.is_some_and(|l| l.trim().to_ascii_lowercase().starts_with("pl")) {
                    UiLanguage::Pl
                } else {
                    UiLanguage::En
                }
            }
            fixed => fixed,
        }
    }

    pub fn resolve(self) -> Self {
        self.resolve_with(|k| std::env::var(k).ok())
    }
}

static ENGLISH: AtomicBool = AtomicBool::new(false);

/// Sets the language of the whole process.
pub fn set(lang: UiLanguage) {
    ENGLISH.store(lang.resolve() == UiLanguage::En, Ordering::Relaxed);
}

pub fn is_english() -> bool {
    ENGLISH.load(Ordering::Relaxed)
}

/// Picks the text in the language of the process.
pub fn tr<T>(pl: T, en: T) -> T {
    if is_english() {
        en
    } else {
        pl
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_follows_the_locale_and_fixed_values_ignore_it() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
        };
        assert_eq!(UiLanguage::Auto.resolve_with(env(&[("LANG", "pl_PL.UTF-8")])), UiLanguage::Pl);
        assert_eq!(UiLanguage::Auto.resolve_with(env(&[("LANG", "en_US.UTF-8")])), UiLanguage::En);
        assert_eq!(
            UiLanguage::Auto.resolve_with(env(&[("LC_ALL", "de_DE"), ("LANG", "pl_PL")])),
            UiLanguage::En,
            "LC_ALL wins"
        );
        assert_eq!(UiLanguage::Auto.resolve_with(env(&[])), UiLanguage::En);
        assert_eq!(UiLanguage::Pl.resolve_with(env(&[("LANG", "en_US")])), UiLanguage::Pl);
    }

    #[test]
    fn missing_field_means_polish() {
        assert_eq!(UiLanguage::default(), UiLanguage::Pl);
    }
}
