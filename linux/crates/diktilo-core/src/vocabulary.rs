//! Słownik własnych nazw (TASK-59.9.1) — port idei `CustomVocabularyService` z macOS.
//!
//! `vocabulary` to lista POPRAWNYCH zapisów nazw własnych (projekty, narzędzia, firmy), w
//! odróżnieniu od `replacements` (para „błędny zapis → poprawka” stosowana mechanicznie po
//! transkrypcji). Lista trafia w dwa miejsca:
//!
//! * początek listy → pole `prompt` transkrypcji batch (speaches: `initial_prompt` Whispera;
//!   limit ok. 224 tokenów, więc [`WHISPER_PROMPT_MAX_CHARS`]). Realtime speaches pola `prompt`
//!   nie przyjmuje (`InputAudioTranscription` ma tylko `model` i `language`), więc tam nie idzie;
//! * cała lista → prompt systemowy LLM ([`llm_section`]), żeby poprawiał fonetycznie bliskie
//!   warianty na termin ze słownika.
//!
//! Stary klient Python (`diktilo.py`) trzymał ten sam rodzaj danych w `slownik.txt` (jeden termin
//! na linię, `#` = komentarz). Config wskazuje taki plik jawnie (`vocabulary_file`, np.
//! `~/.config/diktilo/slownik.txt`) — [`load_file`] go wczytuje, a [`merge`] scala z `vocabulary`
//! bez duplikatów. Brak `vocabulary_file` = brak odczytów z dysku (testy nie dotykają `$HOME`).

use std::path::Path;

/// Limit liczby terminów (config i GUI).
pub const MAX_VOCABULARY: usize = 2000;
/// Limit długości jednego terminu [znaki].
pub const MAX_VOCABULARY_TERM_CHARS: usize = 80;
/// Budżet promptu Whispera [znaki]: ~224 tokenów przy polskich/ido nazwach z zapasem. Whisper
/// obcina prompt od początku, więc lepiej oddać mniej terminów, ale całe.
pub const WHISPER_PROMPT_MAX_CHARS: usize = 400;
/// Budżet sekcji w prompcie systemowym LLM [znaki].
pub const LLM_SECTION_MAX_CHARS: usize = 6000;
/// Największy akceptowany plik słownika [bajty]. Ścieżka pochodzi z configu (`vocabulary_file`,
/// edytowalna z GUI), więc czytamy tylko zwykły plik z limitem: FIFO zawiesiłoby demona na
/// `open`, a `/dev/zero` zjadłoby pamięć (jak przy `przyciski.json`).
pub const MAX_FILE_BYTES: u64 = 256 * 1024;

/// Termin poprawny w słowniku: niepusty, ≤ [`MAX_VOCABULARY_TERM_CHARS`], bez znaków
/// sterujących (psułyby strukturę promptu). Limit długości jest też obroną w głąb: przypadkowy
/// plik (klucz, config) składa się z długich linii, które nie trafią do promptu jako „terminy”.
pub fn is_valid_term(term: &str) -> bool {
    !term.trim().is_empty()
        && term.chars().count() <= MAX_VOCABULARY_TERM_CHARS
        && !term.chars().any(char::is_control)
}

/// `slownik.txt` → terminy: jeden na linię, `#` zaczyna komentarz, puste linie pomijane.
pub fn parse_list(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// Wczytuje plik słownika; brak pliku, nie-zwykły plik, rozmiar ponad [`MAX_FILE_BYTES`] albo
/// błąd odczytu = pusta lista (słownik jest dodatkiem, nie może blokować dyktowania).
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

/// Scala listy z zachowaniem kolejności (pierwsza wygrywa); duplikaty bez względu na wielkość
/// liter wypadają, a termin o niepoprawnej treści jest pomijany.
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

/// Początek listy w granicy znaków — tylko CAŁE terminy, kolejność jak w configu.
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

/// Prompt transkrypcji (`initial_prompt` Whispera): „A, B, C.” z początku listy.
/// `None` przy pustej liście — wtedy pole w ogóle nie jest wysyłane.
pub fn whisper_prompt(terms: &[String]) -> Option<String> {
    let head = take_within(terms, ", ", WHISPER_PROMPT_MAX_CHARS);
    (!head.is_empty()).then(|| format!("{}.", head.join(", ")))
}

/// Sekcja dopisywana do promptu systemowego LLM (po angielsku jak `DEFAULT_SYSTEM_PROMPT`,
/// treść jak w `AIPrompts.swift`). `None` przy pustej liście — prompt zostaje bez zmian.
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
        // ostatni termin jest cały (nie ucięty w środku)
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
        // katalog zamiast pliku i plik ponad limitem nie blokują ani nie dają terminów
        assert!(load_file(&dir).is_empty());
        let big = dir.join("duzy.txt");
        std::fs::write(&big, "x\n".repeat(MAX_FILE_BYTES as usize)).unwrap();
        assert!(load_file(&big).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }
}
