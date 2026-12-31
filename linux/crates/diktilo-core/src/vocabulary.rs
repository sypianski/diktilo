//! Vocabulary of proper names (TASK-59.9.1) — a port of the idea of `CustomVocabularyService` from macOS.
//!
//! `vocabulary` is a list of CORRECT spellings of proper names (projects, tools, companies), as
//! opposed to `replacements` (a "wrong spelling → correction" pair applied mechanically after
//! transcription). The list goes to two places:
//!
//! * the beginning of the list → the `prompt` field of batch transcription (speaches: Whisper's `initial_prompt`;
//!   a limit of about 224 tokens, hence [`WHISPER_PROMPT_MAX_CHARS`]). Realtime speaches does not
//!   accept a `prompt` field (`InputAudioTranscription` has only `model` and `language`), so it does not go there;
//! * the whole list → the LLM system prompt ([`llm_section`]), so that it corrects phonetically close
//!   variants to the term from the vocabulary.
//!
//! The old Python client (`diktilo.py`) kept the same kind of data in `slownik.txt` (one term
//! per line, `#` = comment). The config points to such a file explicitly (`vocabulary_file`, e.g.
//! `~/.config/diktilo/slownik.txt`) — [`load_file`] loads it and [`merge`] merges it with `vocabulary`
//! without duplicates. No `vocabulary_file` = no reads from disk (tests do not touch `$HOME`).

use std::path::Path;

/// Limit on the number of terms (config and GUI).
pub const MAX_VOCABULARY: usize = 2000;
/// Length limit of a single term [characters].
pub const MAX_VOCABULARY_TERM_CHARS: usize = 80;
/// Whisper prompt budget [characters]: ~224 tokens with Polish/Ido names, with a margin. Whisper
/// truncates the prompt from the beginning, so it is better to give fewer terms, but whole ones.
pub const WHISPER_PROMPT_MAX_CHARS: usize = 400;
/// Section budget in the LLM system prompt [characters].
pub const LLM_SECTION_MAX_CHARS: usize = 6000;
/// Largest accepted vocabulary file [bytes]. The path comes from the config (`vocabulary_file`,
/// editable from the GUI), so we read only a regular file with a limit: a FIFO would hang the daemon on
/// `open`, and `/dev/zero` would eat memory (as with `przyciski.json`).
pub const MAX_FILE_BYTES: u64 = 256 * 1024;

/// A valid term in the vocabulary: non-empty, ≤ [`MAX_VOCABULARY_TERM_CHARS`], without control
/// characters (they would break the prompt structure). The length limit is also defence in depth: an accidental
/// file (a key, a config) consists of long lines, which will not get into the prompt as "terms".
pub fn is_valid_term(term: &str) -> bool {
    !term.trim().is_empty()
        && term.chars().count() <= MAX_VOCABULARY_TERM_CHARS
        && !term.chars().any(char::is_control)
}

/// `slownik.txt` → terms: one per line, `#` starts a comment, empty lines skipped.
pub fn parse_list(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// Loads the vocabulary file; a missing file, a non-regular file, a size over [`MAX_FILE_BYTES`] or
/// a read error = an empty list (the vocabulary is an extra, it must not block dictation).
pub fn load_file(path: &Path) -> Vec<String> {
    use std::io::Read;
    match std::fs::metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Ok(m) if !m.is_file() || m.len() > MAX_FILE_BYTES => {
            tracing::warn!(path = %path.display(), "słownik: to nie jest zwykły plik ≤ 256 KiB, pomijam");
            return Vec::new();
        }
        _ => {}
    }
    let read = std::fs::File::open(path).and_then(|f| {
        let mut s = String::new();
        f.take(MAX_FILE_BYTES + 1).read_to_string(&mut s)?;
        Ok(s)
    });
    match read {
        Ok(text) if text.len() as u64 <= MAX_FILE_BYTES => parse_list(&text),
        Ok(_) => Vec::new(),
        Err(e) => {
            tracing::warn!(path = %path.display(), "słownik: {e}");
            Vec::new()
        }
    }
}

/// Merges lists preserving order (the first wins); duplicates regardless of letter
/// case are dropped, and a term with invalid content is skipped.
pub fn merge(first: &[String], more: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for term in first.iter().cloned().chain(more) {
        let term = term.trim().to_owned();
        if is_valid_term(&term) && seen.insert(term.to_lowercase()) {
            out.push(term);
        }
    }
    out
}

/// The beginning of the list within the character limit — only WHOLE terms, in config order.
fn take_within<'a>(terms: &'a [String], sep: &str, max_chars: usize) -> Vec<&'a str> {
    let mut used = 0usize;
    let mut out = Vec::new();
    for t in terms {
        let add = t.chars().count()
            + if out.is_empty() {
                0
            } else {
                sep.chars().count()
            };
        if used + add > max_chars {
            break;
        }
        used += add;
        out.push(t.as_str());
    }
    out
}

/// Transcription prompt (Whisper's `initial_prompt`): "A, B, C." from the beginning of the list.
/// `None` for an empty list — then the field is not sent at all.
pub fn whisper_prompt(terms: &[String]) -> Option<String> {
    let head = take_within(terms, ", ", WHISPER_PROMPT_MAX_CHARS);
    (!head.is_empty()).then(|| format!("{}.", head.join(", ")))
}

/// A section appended to the LLM system prompt (in English like `DEFAULT_SYSTEM_PROMPT`,
/// content as in `AIPrompts.swift`). `None` for an empty list — the prompt stays unchanged.
pub fn llm_section(terms: &[String]) -> Option<String> {
    let head = take_within(terms, ", ", LLM_SECTION_MAX_CHARS);
    (!head.is_empty()).then(|| {
        format!(
            "\n\nCustom vocabulary (correct spellings of names and terms the speaker uses): {}.\n\
             Replace likely transcription mistakes with the matching vocabulary term when the text \
             clearly refers to it, including similar-sounding or phonetically close variants. Use \
             the surrounding context: do not force a vocabulary term when the text clearly means \
             something else.",
            head.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parse_list_skips_comments_and_blanks() {
        let text = "# nagłówek\nClaude Code\n\n  Steam Deck  \n# kolejny\nherdr\n";
        assert_eq!(parse_list(text), v(&["Claude Code", "Steam Deck", "herdr"]));
    }

    #[test]
    fn merge_dedups_case_insensitively_and_keeps_first() {
        let merged = merge(
            &v(&["Herdr", "KOReader"]),
            v(&["herdr", "Syncthing", "koreader", "  ", "Syncthing"]),
        );
        assert_eq!(merged, v(&["Herdr", "KOReader", "Syncthing"]));
    }

    #[test]
    fn merge_drops_control_characters() {
        let merged = merge(&v(&["ok"]), v(vec!["zły\ntermin", "dobry"].as_slice()));
        assert_eq!(merged, v(&["ok", "dobry"]));
    }

    #[test]
    fn merge_drops_overlong_terms() {
        let long = "x".repeat(MAX_VOCABULARY_TERM_CHARS + 1);
        let ok = "y".repeat(MAX_VOCABULARY_TERM_CHARS);
        let merged = merge(&[], vec![long, ok.clone(), "Herdr".to_owned()]);
        assert_eq!(merged, v(&[ok.as_str(), "Herdr"]));
    }

    #[test]
    fn empty_vocabulary_changes_nothing() {
        assert_eq!(whisper_prompt(&[]), None);
        assert_eq!(llm_section(&[]), None);
    }

    #[test]
    fn whisper_prompt_is_comma_list() {
        assert_eq!(
            whisper_prompt(&v(&["Herdr", "KOReader"])).as_deref(),
            Some("Herdr, KOReader.")
        );
    }

    #[test]
    fn whisper_prompt_keeps_only_whole_terms_within_budget() {
        let terms: Vec<String> = (0..200).map(|i| format!("termin{i:03}")).collect();
        let p = whisper_prompt(&terms).unwrap();
        assert!(
            p.chars().count() <= WHISPER_PROMPT_MAX_CHARS + 1,
            "{}",
            p.len()
        );
        assert!(p.starts_with("termin000, termin001"));
                // the last term is whole (not cut in the middle)
        let last = p.trim_end_matches('.').rsplit(", ").next().unwrap();
        assert_eq!(last.len(), "termin000".len());
    }

    #[test]
    fn llm_section_lists_terms_and_tells_to_use_context() {
        let s = llm_section(&v(&["KOPad", "Herdr"])).unwrap();
        assert!(s.contains("KOPad, Herdr"));
        assert!(s.contains("phonetically close"));
        assert!(s.starts_with("\n\n"), "sekcja doklejana do promptu");
    }

    #[test]
    fn load_file_missing_is_empty_and_reads_existing() {
        let dir = std::env::temp_dir().join(format!("diktilo-vocab-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(load_file(&dir.join("brak.txt")).is_empty());
        let f = dir.join("slownik.txt");
        std::fs::write(&f, "# c\nFable\nHaiku\n").unwrap();
        assert_eq!(load_file(&f), v(&["Fable", "Haiku"]));
                // a directory instead of a file and a file over the limit neither block nor yield terms
        assert!(load_file(&dir).is_empty());
        let big = dir.join("duzy.txt");
        std::fs::write(&big, "x\n".repeat(MAX_FILE_BYTES as usize)).unwrap();
        assert!(load_file(&big).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }
}
