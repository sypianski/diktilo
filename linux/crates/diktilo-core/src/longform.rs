//! Długie nagrania (TASK-70): wykrywanie pętli Whispera i rozpoznawanie kawałkami.
//!
//! Zdarzenie z 2026-11-10: large-v3 na odcinku 119,5 s oddał 18 × „To jest to, co się
//! dzieje." zamiast ostatnich ~10–15 s mowy. Stąd trzy czyste narzędzia:
//!
//! - [`collapse_repetitions`] — tekst z ≥ [`MIN_REPEATS`] kolejnymi powtórzeniami tego samego
//!   n-gramu słów (zdania albo frazy, do [`MAX_NGRAM_WORDS`] słów; pojedyncze słowo dopiero od
//!   [`MIN_REPEATS_SINGLE_WORD`], bo „nie, nie, nie” to zwykła mowa) → tekst z pierwszym
//!   wystąpieniem, liczba usuniętych powtórzeń i miejsce początku pętli;
//! - [`plan_chunks`] — cięcie PCM na kawałki ≤ [`CHUNK_MAX`] z zakładką [`CHUNK_OVERLAP`], punkt
//!   cięcia w najcichszym oknie 100 ms drugiej połowy kawałka (cisza między słowami);
//! - [`merge_overlap`] — sklejenie tekstów sąsiednich kawałków bez dublowania zakładki.
//!
//! Do tego dwie funkcje async z wstrzykiwanym rozpoznawaniem (testy bez sieci):
//! [`transcribe_chunked`] i [`repair_loop`] (ponowne rozpoznanie audio od początku pętli).
//! Porównania słów bez wielkości liter i interpunkcji.

use std::future::Future;
use std::ops::Range;
use std::time::Duration;

use crate::error::Result;

/// Ile kolejnych wystąpień n-gramu (≥ 2 słowa) to już pętla.
pub const MIN_REPEATS: usize = 3;
/// Jak wyżej dla pojedynczego słowa (mniej fałszywych alarmów na „tak, tak, tak”).
pub const MIN_REPEATS_SINGLE_WORD: usize = 5;
/// Najdłuższy szukany n-gram [słowa] — dłuższe „zdania” pętli Whisper i tak nie daje.
pub const MAX_NGRAM_WORDS: usize = 24;
/// Najdłuższy kawałek audio wysyłany do Whispera.
pub const CHUNK_MAX: Duration = Duration::from_secs(30);
/// Zakładka między kawałkami.
pub const CHUNK_OVERLAP: Duration = Duration::from_secs(1);
/// Okno oceny ciszy przy szukaniu punktu cięcia.
const CUT_FRAME: Duration = Duration::from_millis(100);
/// Ile słów kotwicy szukać na styku dwóch tekstów.
const ANCHOR_WORDS: usize = 3;
/// O ile słów od końca pierwszego tekstu wolno przesunąć kotwicę.
const ANCHOR_SHIFTS: usize = 12;
/// Ile początkowych słów drugiego tekstu przeszukiwać.
const ANCHOR_WINDOW: usize = 200;
/// Zapas przed szacowanym początkiem pętli przy ponownym rozpoznaniu [s].
const REPAIR_MARGIN_SECS: f64 = 5.0;
/// Konserwatywne tempo mowy [słowa/s] do szacowania, kiedy zaczęła się pętla.
const WORDS_PER_SEC: f64 = 3.0;

/// Wynik [`collapse_repetitions`].
#[derive(Debug, Clone, PartialEq)]
pub struct LoopFix {
    /// Tekst bez powtórzeń (pierwsze wystąpienie każdej pętli zostaje).
    pub text: String,
    /// Ile powtórzeń usunięto (wszystkie pętle razem; urwane ostatnie powtórzenie nie liczy się).
    pub removed: usize,
    /// Indeks słowa w `text`, od którego zaczyna się pierwsza pętla.
    pub loop_start_word: usize,
    /// Liczba słów w `text`.
    pub words: usize,
}

impl LoopFix {
    /// Szacowany moment początku pętli w nagraniu `duration_secs` — wcześniejszy z dwóch
    /// szacunków (udział słów przed pętlą i tempo [`WORDS_PER_SEC`]), bo pętla zjada czas
    /// prawdziwej mowy, której słów w tekście już nie ma.
    pub fn loop_start_secs(&self, duration_secs: f64) -> f64 {
        if self.words == 0 {
            return 0.0;
        }
        let by_share = duration_secs * self.loop_start_word as f64 / self.words as f64;
        let by_rate = self.loop_start_word as f64 / WORDS_PER_SEC;
        by_share.min(by_rate).clamp(0.0, duration_secs)
    }

    /// Tekst przed pierwszą pętlą (to, co zostaje bez ponownego rozpoznania).
    pub fn prefix(&self) -> String {
        self.text
            .split_whitespace()
            .take(self.loop_start_word)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Klucz porównania słowa: tylko litery/cyfry, małe litery.
fn key(w: &str) -> String {
    w.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Usuwa pętle powtórzeń (patrz moduł). `None` = brak pętli (tekst bez zmian).
pub fn collapse_repetitions(text: &str) -> Option<LoopFix> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let keys: Vec<String> = words.iter().map(|w| key(w)).collect();
    let n = words.len();
    let mut keep: Vec<usize> = Vec::with_capacity(n);
    let mut removed = 0usize;
    let mut first: Option<usize> = None;
    let mut i = 0;
    while i < n {
        // najdłuższe pokrycie (rozmiar × powtórzenia) zaczynające się w `i`
        let mut best: Option<(usize, usize)> = None;
        for size in 1..=MAX_NGRAM_WORDS.min((n - i) / 2) {
            let gram = &keys[i..i + size];
            if gram.iter().all(String::is_empty) {
                continue;
            }
            let mut reps = 1;
            while i + (reps + 1) * size <= n
                && keys[i + reps * size..i + (reps + 1) * size] == *gram
            {
                reps += 1;
            }
            let need = if size == 1 {
                MIN_REPEATS_SINGLE_WORD
            } else {
                MIN_REPEATS
            };
            if reps >= need && best.is_none_or(|(bs, br)| size * reps > bs * br) {
                best = Some((size, reps));
            }
        }
        match best {
            Some((size, reps)) => {
                if first.is_none() {
                    first = Some(keep.len());
                }
                keep.extend(i..i + size);
                removed += reps - 1;
                i += size * reps;
                // urwane ostatnie powtórzenie na samym końcu („To jest to, co”) też precz
                let tail = n - i;
                if tail > 0 && tail < size && keys[i..n] == keys[i - size..i - size + tail] {
                    i = n;
                }
            }
            None => {
                keep.push(i);
                i += 1;
            }
        }
    }
    let loop_start_word = first?;
    Some(LoopFix {
        text: keep.iter().map(|&k| words[k]).collect::<Vec<_>>().join(" "),
        removed,
        loop_start_word,
        words: keep.len(),
    })
}

/// Skleja tekst `a` i następujący po nim `b` (z kawałka audio zachodzącego na koniec `a`),
/// usuwając zdublowaną zakładkę: szuka w początku `b` kotwicy z końcowych słów `a`, potem
/// dokładnego styku 1–2 słów; bez dopasowania — zwykłe złączenie spacją (lepiej podwójne
/// słowo niż zgubione).
pub fn merge_overlap(a: &str, b: &str) -> String {
    let aw: Vec<&str> = a.split_whitespace().collect();
    let bw: Vec<&str> = b.split_whitespace().collect();
    if aw.is_empty() {
        return bw.join(" ");
    }
    if bw.is_empty() {
        return aw.join(" ");
    }
    let ak: Vec<String> = aw.iter().map(|w| key(w)).collect();
    let bk: Vec<String> = bw.iter().map(|w| key(w)).collect();
    let join = |x: &[&str], y: &[&str]| -> String {
        x.iter().chain(y).copied().collect::<Vec<_>>().join(" ")
    };
    if aw.len() >= ANCHOR_WORDS && bw.len() >= ANCHOR_WORDS {
        let shifts = ANCHOR_SHIFTS.min(aw.len() - ANCHOR_WORDS + 1);
        let last_p = (bw.len() - ANCHOR_WORDS).min(ANCHOR_WINDOW);
        for shift in 0..shifts {
            let end = aw.len() - shift;
            let anchor = &ak[end - ANCHOR_WORDS..end];
            if anchor.iter().any(String::is_empty) {
                continue;
            }
            if let Some(p) = (0..=last_p).find(|&p| bk[p..p + ANCHOR_WORDS] == *anchor) {
                // słowa kotwicy w wersji z `b` (interpunkcja ciągnie się dalej w `b`)
                return join(&aw[..end - ANCHOR_WORDS], &bw[p..]);
            }
        }
    }
    for k in (1..=2usize.min(aw.len()).min(bw.len())).rev() {
        if ak[aw.len() - k..] == bk[..k] && ak[aw.len() - k..].iter().all(|s| !s.is_empty()) {
            return join(&aw[..aw.len() - k], &bw[..]);
        }
    }
    join(&aw[..], &bw[..])
}

/// Zakresy próbek kawałków ≤ `max` z zakładką `overlap` (≤ ćwierć `max`). Krótsze nagranie =
/// jeden kawałek. Koniec kawałka (poza ostatnim) = środek najcichszego okna 100 ms w drugiej
/// połowie kawałka; przy remisie późniejsze (mniej kawałków).
pub fn plan_chunks(pcm: &[i16], rate: u32, max: Duration, overlap: Duration) -> Vec<Range<usize>> {
    let samples = |d: Duration| (d.as_secs_f64() * f64::from(rate)).round() as usize;
    let max_s = samples(max).max(1);
    let overlap_s = samples(overlap).min(max_s / 4);
    let frame = samples(CUT_FRAME).clamp(1, max_s / 2 + 1);
    let len = pcm.len();
    let mut out = Vec::new();
    let mut start = 0usize;
    loop {
        if len - start <= max_s {
            out.push(start..len);
            return out;
        }
        let lo = start + max_s / 2;
        let hi = start + max_s; // koniec kawałka najpóźniej tu
        let mut best = (u64::MAX, hi);
        let mut f = lo;
        while f + frame <= hi {
            let energy: u64 = pcm[f..f + frame]
                .iter()
                .map(|s| u64::from(s.unsigned_abs()))
                .sum();
            if energy <= best.0 {
                best = (energy, f + frame / 2);
            }
            f += frame;
        }
        let end = best.1.clamp(lo.max(start + 1), hi);
        out.push(start..end);
        start = end.saturating_sub(overlap_s).max(start + 1);
    }
}

/// Wynik [`transcribe_chunked`].
#[derive(Debug, Clone, PartialEq)]
pub struct Chunked {
    pub text: String,
    /// Liczba kawałków wysłanych do rozpoznania.
    pub chunks: usize,
    /// Powtórzenia usunięte z tekstów kawałków.
    pub removed: usize,
}

/// Rozpoznaje `pcm` kawałkami ([`plan_chunks`] z [`CHUNK_MAX`]/[`CHUNK_OVERLAP`]) przez
/// `transcribe` (jeden kawałek naraz, po kolei), usuwa pętle w każdym kawałku i skleja teksty
/// ([`merge_overlap`]). Błąd dowolnego kawałka = błąd całości (wołający ma swój zapas).
pub async fn transcribe_chunked<F, Fut>(
    pcm: &[i16],
    rate: u32,
    mut transcribe: F,
) -> Result<Chunked>
where
    F: FnMut(Vec<i16>) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let plan = plan_chunks(pcm, rate, CHUNK_MAX, CHUNK_OVERLAP);
    let mut text = String::new();
    let mut removed = 0;
    for r in &plan {
        let mut piece = transcribe(pcm[r.clone()].to_vec()).await?;
        if let Some(fix) = collapse_repetitions(&piece) {
            tracing::warn!(
                removed = fix.removed,
                from_secs = r.start as f64 / f64::from(rate),
                "pętla Whispera w kawałku — usunięto powtórzenia"
            );
            removed += fix.removed;
            piece = fix.text;
        }
        text = merge_overlap(&text, &piece);
    }
    Ok(Chunked {
        text,
        chunks: plan.len(),
        removed,
    })
}

/// Wynik [`repair_loop`].
#[derive(Debug, Clone, PartialEq)]
pub struct Repaired {
    pub text: String,
    /// Powtórzenia usunięte z pierwotnego tekstu (+ z kawałków ponownego rozpoznania).
    pub removed: usize,
    /// Od której sekundy nagranie rozpoznano ponownie (`None` = nie udało się; tekst =
    /// [`LoopFix::text`]).
    pub retranscribed_from_secs: Option<f64>,
}

/// Naprawa pętli (TASK-70 AC3): audio od (szacowanego, z zapasem) początku pętli idzie do
/// ponownego rozpoznania kawałkami ≤ 30 s; wynik zastępuje pętlę i wszystko po niej. Pusty
/// wynik albo błąd → tekst bez powtórzeń ([`LoopFix::text`]). Log z liczbą usuniętych powtórzeń.
pub async fn repair_loop<F, Fut>(fix: LoopFix, pcm: &[i16], rate: u32, transcribe: F) -> Repaired
where
    F: FnMut(Vec<i16>) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let duration = pcm.len() as f64 / f64::from(rate);
    let from_secs = (fix.loop_start_secs(duration) - REPAIR_MARGIN_SECS).max(0.0);
    let from = ((from_secs * f64::from(rate)) as usize).min(pcm.len());
    tracing::warn!(
        removed = fix.removed,
        from_secs,
        "pętla Whispera — usunięto powtórzenia, rozpoznaję fragment od początku pętli ponownie"
    );
    if from >= pcm.len() {
        return Repaired {
            text: fix.text,
            removed: fix.removed,
            retranscribed_from_secs: None,
        };
    }
    match transcribe_chunked(&pcm[from..], rate, transcribe).await {
        Ok(again) if !again.text.trim().is_empty() => {
            let text = if from == 0 {
                again.text
            } else {
                merge_overlap(&fix.prefix(), &again.text)
            };
            Repaired {
                text,
                removed: fix.removed + again.removed,
                retranscribed_from_secs: Some(from_secs),
            }
        }
        Ok(_) => Repaired {
            text: fix.text,
            removed: fix.removed,
            retranscribed_from_secs: None,
        },
        Err(e) => {
            tracing::warn!("ponowne rozpoznanie fragmentu po pętli nie wyszło: {e}");
            Repaired {
                text: fix.text,
                removed: fix.removed,
                retranscribed_from_secs: None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    const RATE: u32 = 24_000;
    const LOOP: &str = "To jest to, co się dzieje.";

    fn incident_text() -> String {
        let mut t = String::from("Dzisiaj rano poszedłem do sklepu i kupiłem chleb oraz mleko.");
        for _ in 0..18 {
            t.push(' ');
            t.push_str(LOOP);
        }
        t
    }

    #[test]
    fn detects_incident_loop_at_the_end() {
        let fix = collapse_repetitions(&incident_text()).expect("pętla");
        assert_eq!(fix.removed, 17);
        assert_eq!(
            fix.text,
            format!("Dzisiaj rano poszedłem do sklepu i kupiłem chleb oraz mleko. {LOOP}")
        );
        assert_eq!(fix.loop_start_word, 10);
        assert_eq!(
            fix.prefix(),
            "Dzisiaj rano poszedłem do sklepu i kupiłem chleb oraz mleko."
        );
    }

    #[test]
    fn detects_loop_in_the_middle_and_truncated_tail() {
        let t = format!("Ala ma kota. {LOOP} {LOOP} {LOOP} A potem wyszło słońce.");
        let fix = collapse_repetitions(&t).unwrap();
        assert_eq!(fix.removed, 2);
        assert_eq!(
            fix.text,
            format!("Ala ma kota. {LOOP} A potem wyszło słońce.")
        );
        // urwane ostatnie powtórzenie na końcu też znika
        let t = format!("{LOOP} {LOOP} {LOOP} To jest to, co");
        let fix = collapse_repetitions(&t).unwrap();
        assert_eq!(fix.text, LOOP);
        assert_eq!(fix.loop_start_word, 0);
    }

    #[test]
    fn case_and_punctuation_do_not_hide_a_loop() {
        let t = "dziękuję bardzo. Dziękuję bardzo! dziękuję, bardzo";
        let fix = collapse_repetitions(t).unwrap();
        assert_eq!((fix.text.as_str(), fix.removed), ("dziękuję bardzo.", 2));
    }

    #[test]
    fn normal_speech_is_untouched() {
        for t in [
            "",
            "Ala ma kota, a kot ma Alę.",
            "nie, nie, nie — tak nie będzie",
            "to jest to, co się dzieje, i to jest to, co się dzieje dalej",
            "bardzo bardzo bardzo dobrze",
        ] {
            assert_eq!(collapse_repetitions(t), None, "{t}");
        }
        // pojedyncze słowo dopiero od 5 powtórzeń
        assert!(collapse_repetitions("tak tak tak tak tak").is_some());
    }

    #[test]
    fn merge_overlap_drops_duplicated_words() {
        assert_eq!(
            merge_overlap("ala ma kota i psa", "kota i psa oraz chomika"),
            "ala ma kota i psa oraz chomika"
        );
        // inna interpunkcja/wielkość liter w zakładce
        assert_eq!(
            merge_overlap("Poszliśmy do lasu.", "do lasu, a tam grzyby"),
            "Poszliśmy do lasu, a tam grzyby"
        );
        // ponowne rozpoznanie zaczyna się wcześniej niż pętla: dubel kilkunastu słów
        assert_eq!(
            merge_overlap(
                "raz dwa trzy cztery pięć sześć",
                "trzy cztery pięć sześć siedem osiem"
            ),
            "raz dwa trzy cztery pięć sześć siedem osiem"
        );
        assert_eq!(merge_overlap("", "b c"), "b c");
        assert_eq!(merge_overlap("a b", ""), "a b");
        assert_eq!(merge_overlap("ala ma", "kota"), "ala ma kota");
    }

    /// Szum z cichymi przerwami co `gap_every` s (cięcia powinny w nie trafiać).
    fn speech_like(secs: usize, gap_every: usize) -> Vec<i16> {
        let mut pcm = Vec::with_capacity(secs * RATE as usize);
        let mut x: u32 = 12345;
        for i in 0..secs * RATE as usize {
            let t = i as f64 / f64::from(RATE);
            let in_gap = (t % gap_every as f64) > gap_every as f64 - 0.4;
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let v = ((x >> 16) as i16) / 4;
            pcm.push(if in_gap { 0 } else { v });
        }
        pcm
    }

    #[test]
    fn plan_chunks_cuts_long_audio_on_silence_with_overlap() {
        let pcm = speech_like(130, 7);
        let plan = plan_chunks(&pcm, RATE, CHUNK_MAX, CHUNK_OVERLAP);
        assert!(plan.len() >= 5, "{plan:?}");
        let max = 30 * RATE as usize;
        assert_eq!(plan[0].start, 0);
        assert_eq!(plan.last().unwrap().end, pcm.len());
        for w in plan.windows(2) {
            assert!(w[0].end - w[0].start <= max);
            // zakładka 1 s, bez dziur
            assert_eq!(w[0].end - w[1].start, RATE as usize);
            // koniec kawałka w ciszy
            assert_eq!(pcm[w[0].end], 0, "cięcie w {}", w[0].end);
        }
        // krótkie nagranie = jeden kawałek
        assert_eq!(
            plan_chunks(&pcm[..RATE as usize * 20], RATE, CHUNK_MAX, CHUNK_OVERLAP).len(),
            1
        );
        assert_eq!(plan_chunks(&[], RATE, CHUNK_MAX, CHUNK_OVERLAP), vec![0..0]);
    }

    #[tokio::test]
    async fn chunked_transcription_sends_pieces_and_collapses_loops() {
        let pcm = speech_like(70, 6);
        let lens = Arc::new(Mutex::new(Vec::new()));
        let l = lens.clone();
        let out = transcribe_chunked(&pcm, RATE, move |c| {
            let l = l.clone();
            async move {
                let n = {
                    let mut v = l.lock().unwrap();
                    v.push(c.len());
                    v.len()
                };
                // drugi kawałek „zapętlony”
                Ok::<String, crate::error::Error>(if n == 2 {
                    format!("{LOOP} {LOOP} {LOOP} {LOOP}")
                } else {
                    format!("kawałek {n}")
                })
            }
        })
        .await
        .unwrap();
        let lens = lens.lock().unwrap();
        assert_eq!(out.chunks, lens.len());
        assert!(lens.iter().all(|&n| n <= 30 * RATE as usize), "{lens:?}");
        assert_eq!(out.removed, 3);
        assert!(
            out.text.starts_with(&format!("kawałek 1 {LOOP} kawałek 3")),
            "{}",
            out.text
        );
    }

    /// TASK-70 AC6: atrapa transkrypcji z pętlą powtórzeń na odcinku 119,5 s — pętla wykryta,
    /// audio od jej początku rozpoznane ponownie kawałkami ≤ 30 s, prawdziwa końcówka wraca.
    #[tokio::test]
    async fn repair_loop_retranscribes_from_loop_start() {
        let pcm = speech_like(119, 8);
        let fix = collapse_repetitions(&incident_text()).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let c2 = calls.clone();
        let out = repair_loop(fix, &pcm, RATE, move |c| {
            let c2 = c2.clone();
            async move {
                c2.lock().unwrap().push(c.len());
                Ok::<String, crate::error::Error>(
                    "i kupiłem chleb oraz mleko. A potem wróciłem do domu.".to_string(),
                )
            }
        })
        .await;
        let calls = calls.lock().unwrap();
        assert!(!calls.is_empty());
        assert!(calls.iter().all(|&n| n <= 30 * RATE as usize));
        assert_eq!(out.removed, 17);
        let from = out.retranscribed_from_secs.expect("ponowne rozpoznanie");
        // 10 słów przed pętlą ≈ 3,3 s mowy — z zapasem 5 s: od początku nagrania
        assert_eq!(from, 0.0);
        assert!(!out.text.contains("dzieje"), "{}", out.text);
        assert!(
            out.text.ends_with("A potem wróciłem do domu."),
            "{}",
            out.text
        );
    }

    #[tokio::test]
    async fn repair_loop_keeps_prefix_and_merges_when_loop_is_late() {
        // długi prefiks (≈ 60 słów) → ponowne rozpoznanie dopiero od środka nagrania
        let prefix: Vec<String> = (0..60).map(|i| format!("słowo{i}")).collect();
        let text = format!("{} {LOOP} {LOOP} {LOOP} {LOOP}", prefix.join(" "));
        let fix = collapse_repetitions(&text).unwrap();
        let pcm = speech_like(60, 5);
        let out = repair_loop(fix, &pcm, RATE, |_c| async {
            Ok::<String, crate::error::Error>(
                "słowo57 słowo58 słowo59 i prawdziwy koniec".to_string(),
            )
        })
        .await;
        let from = out.retranscribed_from_secs.unwrap();
        assert!(from > 10.0 && from < 20.0, "{from}");
        assert!(out.text.starts_with("słowo0 słowo1"));
        assert!(
            out.text.ends_with("słowo59 i prawdziwy koniec"),
            "{}",
            out.text
        );
        assert_eq!(out.text.matches("słowo59").count(), 1);
    }

    #[tokio::test]
    async fn repair_loop_falls_back_to_collapsed_text_on_error() {
        let fix = collapse_repetitions(&incident_text()).unwrap();
        let want = fix.text.clone();
        let out = repair_loop(fix, &speech_like(10, 3), RATE, |_c| async {
            Err::<String, _>(crate::error::Error::Realtime("brak sieci".into()))
        })
        .await;
        assert_eq!(out.text, want);
        assert_eq!(out.retranscribed_from_secs, None);
    }
}
