//! Łańcuch mechaniczny przed enhancementem: filtr → trim → formatowanie akapitów →
//! zamiana słów. Port fragmentu `TranscriptionPipeline.swift` (oraz
//! `TranscriptionOutputFilter`, `ParagraphFormatter`, `WordReplacementService`).
//!
//! Ten sam łańcuch przechodzą wejścia spekulatywne i finalny transkrypt — dzięki temu
//! finalny `text_for_ai` może być BAJT W BAJT równy ostatniemu wejściu spekulatywnemu
//! (trafienie cache). Implementacja jest ręczna (bez crate `regex`, który nie ma
//! odwołań wstecznych ani lookaroundów używanych przez wzorce ze Swifta).

/// Domyślna lista wypełniaczy — `FillerWordManager.defaultFillerWords`.
pub const DEFAULT_FILLER_WORDS: &[&str] = &[
    "uh", "um", "uhm", "umm", "uhh", "uhhh", "hmm", "hm", "mmm", "mm", "mh", "ehh",
];

/// Parametry łańcucha mechanicznego (z configu).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChainConfig {
    /// Słowa-wypełniacze usuwane przez filtr (bez rozróżniania wielkości liter).
    pub filler_words: Vec<String>,
    /// Czy dzielić tekst na akapity (`IsTextFormattingEnabled` w Swifcie).
    pub text_formatting: bool,
    /// Pary (oryginał, zamiennik); oryginał może zawierać warianty po przecinku.
    pub replacements: Vec<(String, String)>,
}

/// Cały łańcuch: wynik to `textForAI` z pipeline'u Swifta.
pub fn text_for_ai(raw: &str, cfg: &ChainConfig) -> String {
    let mut text = filter(raw, &cfg.filler_words);
    text = text.trim().to_owned();
    if cfg.text_formatting {
        text = format_paragraphs(&text);
    }
    apply_replacements(&text, &cfg.replacements)
}

/// Gwarantuje znak interpunkcyjny na końcu gotowego tekstu (niezależnie od tego, czy LLM
/// go postawił): bez `.!?…:;` na końcu — także przed zamykającym cudzysłowem lub nawiasem —
/// dopisuje kropkę. Pusty tekst zostaje pusty. Stosować na WYNIKU, nie na wejściu LLM
/// (wejścia spekulatywne muszą się zgadzać bajt w bajt z cache).
pub fn ensure_terminal_punctuation(text: &str) -> String {
    const TERMINAL: &[char] = &['.', '!', '?', '…', ':', ';'];
    const CLOSERS: &[char] = &['"', '\'', ')', ']', '}', '»', '”', '’'];
    let trimmed = text.trim_end();
    let mut rev = trimmed.chars().rev().skip_while(|c| CLOSERS.contains(c));
    match rev.next() {
        None => trimmed.to_owned(),
        Some(c) if TERMINAL.contains(&c) => trimmed.to_owned(),
        Some(_) => format!("{trimmed}."),
    }
}

// ---------------------------------------------------------------------------
// Filtr (TranscriptionOutputFilter)
// ---------------------------------------------------------------------------

/// Usuwa bloki `<TAG>…</TAG>`, halucynacje w nawiasach `[]`, `()`, `{}` (w obrębie
/// linii), wypełniacze; zwija ciągi ≥2 białych znaków do spacji i przycina.
pub fn filter(text: &str, filler_words: &[String]) -> String {
    let mut s = remove_tag_blocks(text);
    for (open, close) in [('[', ']'), ('(', ')'), ('{', '}')] {
        s = remove_bracketed(&s, open, close);
    }
    for word in filler_words.iter().filter(|w| !w.is_empty()) {
        s = remove_filler(&s, word);
    }
    collapse_whitespace(&s).trim().to_owned()
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-')
}

/// `<([A-Za-z][A-Za-z0-9:_-]*)[^>]*>[\s\S]*?</\1>` — z semantyką backtrackingu:
/// najpierw najdłuższa nazwa, potem krótsze prefiksy; treść leniwa (najbliższe zamknięcie).
fn remove_tag_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    'outer: while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with('<') && rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            let name_len = rest[1..]
                .find(|c: char| !is_name_char(c))
                .unwrap_or(rest.len() - 1);
            for k in (1..=name_len).rev() {
                let name = &rest[1..1 + k];
                // `[^>]*>`: pierwszy `>` po prefiksie nazwy
                let Some(gt) = rest[1 + k..].find('>') else {
                    break;
                };
                let body_start = 1 + k + gt + 1;
                let closing = format!("</{name}>");
                if let Some(pos) = rest[body_start..].find(&closing) {
                    i += body_start + pos + closing.len();
                    continue 'outer;
                }
            }
        }
        let c = rest.chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// `\[.*?\]` itd. — `.` nie dopasowuje nowej linii (domyślnie w NSRegularExpression).
fn remove_bracketed(text: &str, open: char, close: char) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let c = rest.chars().next().unwrap();
        if c == open {
            let after = &rest[c.len_utf8()..];
            let end = after.find([close, '\n']);
            if let Some(e) = end.filter(|&e| after[e..].starts_with(close)) {
                i += c.len_utf8() + e + close.len_utf8();
                continue;
            }
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Znak „słowny” w sensie ICU `\w` (przybliżenie: alfanumeryczne + `_`).
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn chars_eq_ci(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

/// Dopasowanie bez rozróżniania wielkości liter od `chars[i]`; zwraca indeks końca.
fn match_ci(chars: &[char], i: usize, pat: &[char]) -> Option<usize> {
    let end = i + pat.len();
    (end <= chars.len()
        && chars[i..end]
            .iter()
            .zip(pat)
            .all(|(&a, &b)| chars_eq_ci(a, b)))
    .then_some(end)
}

/// Granica słowa ICU `\b` między `chars[i-1]` a `chars[i]`.
fn word_boundary(chars: &[char], i: usize) -> bool {
    let before = i > 0 && is_word(chars[i - 1]);
    let after = i < chars.len() && is_word(chars[i]);
    before != after
}

/// `\b<word>\b[,.]?` bez rozróżniania wielkości liter → usunięcie.
fn remove_filler(text: &str, word: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let pat: Vec<char> = word.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if word_boundary(&chars, i) {
            if let Some(end) = match_ci(&chars, i, &pat).filter(|&e| word_boundary(&chars, e)) {
                i = end;
                if i < chars.len() && matches!(chars[i], ',' | '.') {
                    i += 1;
                }
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// `\s{2,}` → `" "` (pojedyncze białe znaki, także `\n`, zostają bez zmian).
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for c in text.chars() {
        if c.is_whitespace() {
            run.push(c);
            continue;
        }
        flush_ws(&mut out, &mut run);
        out.push(c);
    }
    flush_ws(&mut out, &mut run);
    out
}

fn flush_ws(out: &mut String, run: &mut String) {
    if run.chars().count() >= 2 {
        out.push(' ');
    } else {
        out.push_str(run);
    }
    run.clear();
}

// ---------------------------------------------------------------------------
// Akapity (ParagraphFormatter)
// ---------------------------------------------------------------------------

const TARGET_WORD_COUNT: usize = 50;
const MAX_SENTENCES_PER_CHUNK: usize = 4;
const MIN_WORDS_FOR_SIGNIFICANT_SENTENCE: usize = 4;

/// Dzieli tekst na zdania: koniec zdania po ciągu `.`, `!`, `?`, `…` (z ewentualnymi
/// domykającymi cudzysłowami/nawiasami), po którym jest biały znak albo koniec tekstu.
/// Przybliżenie `NLTokenizer(unit: .sentence)` — nie musi być identyczne ze Swiftem,
/// bo spekulacja i finał przechodzą przez ten sam kod.
pub fn split_sentences(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut sentences = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < chars.len() {
        if matches!(chars[i], '.' | '!' | '?' | '…') {
            let mut j = i + 1;
            while j < chars.len()
                && matches!(
                    chars[j],
                    '.' | '!' | '?' | '…' | '"' | '\'' | '”' | '»' | ')'
                )
            {
                j += 1;
            }
            if j == chars.len() || chars[j].is_whitespace() {
                push_sentence(&mut sentences, &chars[start..j]);
                start = j;
            }
            i = j;
            continue;
        }
        i += 1;
    }
    push_sentence(&mut sentences, &chars[start..]);
    sentences
}

fn push_sentence(out: &mut Vec<String>, chars: &[char]) {
    let s: String = chars.iter().collect();
    let s = s.trim();
    if !s.is_empty() {
        out.push(s.to_owned());
    }
}

/// Liczba słów: tokeny rozdzielone białymi znakami zawierające znak alfanumeryczny.
pub fn count_words(sentence: &str) -> usize {
    sentence
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .count()
}

/// Port `ParagraphFormatter.format`: kawałki ~50 słów, max 4 „znaczące” zdania
/// (≥4 słowa) na akapit, akapity rozdzielone `\n\n`.
pub fn format_paragraphs(text: &str) -> String {
    let sentences = split_sentences(text);
    let mut paragraphs: Vec<String> = Vec::new();
    let mut idx = 0;
    while idx < sentences.len() {
        let mut tentative = Vec::new();
        let mut words = 0;
        let mut significant = 0;
        for s in &sentences[idx..] {
            let n = count_words(s);
            tentative.push(s.as_str());
            words += n;
            if n >= MIN_WORDS_FOR_SIGNIFICANT_SENTENCE {
                significant += 1;
            }
            if words >= TARGET_WORD_COUNT {
                break;
            }
        }
        let chunk: Vec<&str> = if significant > MAX_SENTENCES_PER_CHUNK {
            let mut kept = Vec::new();
            let mut counted = 0;
            for s in tentative {
                kept.push(s);
                if count_words(s) >= MIN_WORDS_FOR_SIGNIFICANT_SENTENCE {
                    counted += 1;
                    if counted >= MAX_SENTENCES_PER_CHUNK {
                        break;
                    }
                }
            }
            kept
        } else {
            tentative
        };
        idx += chunk.len();
        paragraphs.push(chunk.join(" "));
    }
    paragraphs.join("\n\n").trim().to_owned()
}

// ---------------------------------------------------------------------------
// Zamiana słów (WordReplacementService)
// ---------------------------------------------------------------------------

/// Pismo bez spacji między słowami (CJK, tajski) — tam zamiana podciągu bez granic.
fn uses_word_boundaries(text: &str) -> bool {
    !text.chars().any(|c| {
        matches!(c as u32,
            0x3040..=0x309F | 0x30A0..=0x30FF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0x0E00..=0x0E7F)
    })
}

/// Zamiany jak w Swifcie: grupy od najdłuższego oryginału, warianty po przecinku
/// (przycięte, od najdłuższego), bez rozróżniania wielkości liter; granice słowa to
/// `(?<![a-zA-Z0-9])…(?![a-zA-Z0-9])` (interpunkcja jest granicą). Zamiennik wstawiany
/// dosłownie (Swift interpretowałby `$1`/`\` w szablonie — tu świadomie nie).
///
/// Kolejne grupy działają na wyniku poprzednich, więc zamiany typu `a` → `a a a a` w wielu
/// grupach rosłyby wykładniczo: wynik nie może przekroczyć [`replacement_budget`] — zamiana,
/// która by go przekroczyła, jest pomijana (z ostrzeżeniem), a pozostałe kończą się.
pub fn apply_replacements(text: &str, replacements: &[(String, String)]) -> String {
    let mut sorted: Vec<&(String, String)> = replacements.iter().collect();
    sorted.sort_by_key(|(orig, _)| std::cmp::Reverse(orig.chars().count()));
    let budget = replacement_budget(text.len());
    let mut out = text.to_owned();
    for (group, replacement) in sorted {
        let mut variants: Vec<&str> = group
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .collect();
        variants.sort_by_key(|v| std::cmp::Reverse(v.chars().count()));
        for original in variants {
            let boundaries = uses_word_boundaries(original);
            let Some(next) = replace_ci(&out, original, replacement, boundaries, budget) else {
                tracing::warn!(
                    "zamiany: wynik przekroczyłby {budget} B — pomijam pozostałe zamiany"
                );
                return out;
            };
            out = next;
        }
    }
    out
}

/// Maksymalny rozmiar wyniku [`apply_replacements`] dla tekstu o `len` bajtach.
pub fn replacement_budget(len: usize) -> usize {
    len.saturating_mul(8).max(64 * 1024)
}

/// `None` = wynik przekroczyłby `budget` bajtów (budowanie przerywane od razu).
fn replace_ci(
    text: &str,
    original: &str,
    replacement: &str,
    boundaries: bool,
    budget: usize,
) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let pat: Vec<char> = original.chars().collect();
    let ascii_word = |i: usize| i < chars.len() && chars[i].is_ascii_alphanumeric();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let ok_before = !boundaries || i == 0 || !chars[i - 1].is_ascii_alphanumeric();
        if ok_before {
            if let Some(end) = match_ci(&chars, i, &pat).filter(|&e| !boundaries || !ascii_word(e))
            {
                if out.len() + replacement.len() > budget {
                    return None;
                }
                out.push_str(replacement);
                i = end;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    (out.len() <= budget).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fillers() -> Vec<String> {
        DEFAULT_FILLER_WORDS.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn terminal_punctuation_is_appended_only_when_missing() {
        assert_eq!(ensure_terminal_punctuation("ala ma kota"), "ala ma kota.");
        assert_eq!(ensure_terminal_punctuation("ala ma kota.  \n"), "ala ma kota.");
        assert_eq!(ensure_terminal_punctuation("czy ma kota?"), "czy ma kota?");
        assert_eq!(ensure_terminal_punctuation("ma kota!"), "ma kota!");
        assert_eq!(ensure_terminal_punctuation("ma kota…"), "ma kota…");
        assert_eq!(ensure_terminal_punctuation("on rzekł: \"tak.\""), "on rzekł: \"tak.\"");
        assert_eq!(ensure_terminal_punctuation("on rzekł \"tak\""), "on rzekł \"tak\".");
        assert_eq!(ensure_terminal_punctuation(""), "");
        assert_eq!(ensure_terminal_punctuation("   "), "");
        assert_eq!(ensure_terminal_punctuation("\""), "\"");
    }

    #[test]
    fn filter_removes_tag_blocks() {
        assert_eq!(filter("a <noise attr=1>xx\nyy</noise> b", &[]), "a b");
        // backtracking nazwy: `<ab>` domknięte przez `</a>` (nazwa `a`, atrybut `b`)
        assert_eq!(filter("x <ab>y</a> z", &[]), "x z");
        assert_eq!(
            filter("bez <zamkniecia> tagu", &[]),
            "bez <zamkniecia> tagu"
        );
    }

    #[test]
    fn filter_removes_bracketed_hallucinations() {
        assert_eq!(
            filter("[muzyka] Cześć (śmiech) świecie {szum}", &[]),
            "Cześć świecie"
        );
        // `.` nie przechodzi przez nową linię
        assert_eq!(filter("a [b\nc] d", &[]), "a [b\nc] d");
    }

    #[test]
    fn filter_removes_fillers_with_boundaries() {
        assert_eq!(filter("Um, no więc uh. tak", &fillers()), "no więc tak");
        // `um` wewnątrz słowa zostaje (\b), `HMM` bez rozróżniania wielkości liter
        assert_eq!(filter("album HMM forum", &fillers()), "album forum");
    }

    #[test]
    fn filter_collapses_whitespace_only_runs_of_two() {
        assert_eq!(filter("  a   b\tc\n\nd\ne  ", &[]), "a b\tc d\ne");
    }

    #[test]
    fn paragraphs_short_text_single_paragraph() {
        assert_eq!(
            format_paragraphs("Ala ma kota.  Kot ma Alę!"),
            "Ala ma kota. Kot ma Alę!"
        );
        assert_eq!(format_paragraphs("   "), "");
    }

    #[test]
    fn paragraphs_max_four_significant_sentences() {
        let s = "Jedno dwa trzy cztery. ";
        let text = s.repeat(6);
        let out = format_paragraphs(text.trim());
        let paras: Vec<&str> = out.split("\n\n").collect();
        assert_eq!(paras.len(), 2);
        assert_eq!(paras[0], s.repeat(4).trim());
        assert_eq!(paras[1], s.repeat(2).trim());
    }

    #[test]
    fn paragraphs_split_on_word_target() {
        // 3 zdania po 20 słów: limit 50 słów osiągnięty po trzecim → jeden akapit,
        // czwarte zdanie trafia do następnego
        let long = format!("{}.", vec!["słowo"; 20].join(" "));
        let text = [long.as_str(); 4].join(" ");
        let out = format_paragraphs(&text);
        assert_eq!(out.matches("\n\n").count(), 1);
        assert!(out.ends_with(&format!("\n\n{long}")));
    }

    #[test]
    fn replacements_longest_first_ci_and_variants() {
        let r = vec![
            ("diktilo, dyktilo".to_string(), "Diktilo".to_string()),
            ("diktilo app".to_string(), "aplikacja Diktilo".to_string()),
        ];
        assert_eq!(
            apply_replacements("DIKTILO APP i dyktilo.", &r),
            "aplikacja Diktilo i Diktilo."
        );
    }

    #[test]
    fn replacements_respect_ascii_boundaries() {
        let r = vec![("cat".to_string(), "kot".to_string())];
        assert_eq!(
            apply_replacements("cat, concat cats (cat)", &r),
            "kot, concat cats (kot)"
        );
    }

    #[test]
    fn replacements_growth_is_bounded() {
        // regresja audytu: 40 grup `a` → `a a a a` dawało 4^40 × tekst (wyczerpanie pamięci)
        let r: Vec<(String, String)> = (0..40).map(|_| ("a".into(), "a a a a".into())).collect();
        let text = "a ".repeat(100);
        let out = apply_replacements(&text, &r);
        assert!(out.len() <= replacement_budget(text.len()), "{}", out.len());
        assert!(out.len() > text.len(), "pierwsze zamiany nadal działają");
        // pojedynczy olbrzymi zamiennik też jest ograniczony
        let big = vec![("a".to_string(), "x".repeat(1 << 20))];
        let out = apply_replacements(&text, &big);
        assert!(out.len() <= replacement_budget(text.len()));
        // zwykłe zamiany bez zmian
        let r = vec![("foo".to_string(), "Bar".to_string())];
        assert_eq!(apply_replacements("foo baz", &r), "Bar baz");
    }

    #[test]
    fn replacements_cjk_substring() {
        let r = vec![("東京".to_string(), "Tokio".to_string())];
        assert_eq!(apply_replacements("私は東京都に", &r), "私はTokio都に");
    }

    #[test]
    fn full_chain_order() {
        let cfg = ChainConfig {
            filler_words: fillers(),
            text_formatting: true,
            replacements: vec![("vps".into(), "VPS".into())],
        };
        assert_eq!(
            text_for_ai("  [szum] um, restartuję vps.   Gotowe!  ", &cfg),
            "restartuję VPS. Gotowe!"
        );
        // ten sam wynik dla tego samego wejścia — warunek trafienia cache
        assert_eq!(text_for_ai("um vps", &cfg), text_for_ai("um vps", &cfg));
    }
}
