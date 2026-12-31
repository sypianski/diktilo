//! Long recordings (TASK-70): detecting Whisper loops and recognizing in chunks.
//!
//! Incident of 2026-11-10: large-v3 on a 119.5 s segment returned 18 × „To jest to, co się
//! dzieje." ("That's what's going on.") instead of the last ~10–15 s of speech. Hence three pure tools:
//!
//! - [`collapse_repetitions`] — text with ≥ [`MIN_REPEATS`] consecutive repetitions of the same
//!   word n-gram (sentences or phrases, up to [`MAX_NGRAM_WORDS`] words; a single word only from
//!   [`MIN_REPEATS_SINGLE_WORD`], because „nie, nie, nie” ("no, no, no") is ordinary speech) → text with the first
//!   occurrence, the number of removed repetitions and the place where the loop starts;
//! - [`plan_chunks`] — cutting PCM into chunks ≤ [`CHUNK_MAX`] with an overlap of [`CHUNK_OVERLAP`], the cut point
//!   in the quietest 100 ms window of the second half of the chunk (silence between words);
//! - [`merge_overlap`] — joining the texts of adjacent chunks without duplicating the overlap.
//!
//! Plus two async functions with injected recognition (tests without a network):
//! [`transcribe_chunked`] and [`repair_loop`] (re-recognizing audio from the start of the loop).
//! Words are compared ignoring case and punctuation.

use std::future::Future;
use std::ops::Range;
use std::time::Duration;

use crate::error::Result;

/// How many consecutive occurrences of an n-gram (≥ 2 words) already make a loop.
pub const MIN_REPEATS: usize = 3;
/// As above, for a single word (fewer false alarms on „tak, tak, tak” — "yes, yes, yes").
pub const MIN_REPEATS_SINGLE_WORD: usize = 5;
/// Longest n-gram searched for [words] — Whisper does not produce longer loop "sentences" anyway.
pub const MAX_NGRAM_WORDS: usize = 24;
/// Longest chunk of audio sent to Whisper.
pub const CHUNK_MAX: Duration = Duration::from_secs(30);
/// Overlap between chunks.
pub const CHUNK_OVERLAP: Duration = Duration::from_secs(1);
/// Window for rating silence when looking for the cut point.
const CUT_FRAME: Duration = Duration::from_millis(100);
/// How many anchor words to look for at the join of two texts.
const ANCHOR_WORDS: usize = 3;
/// By how many words from the end of the first text the anchor may be shifted.
const ANCHOR_SHIFTS: usize = 12;
/// How many initial words of the second text to search.
const ANCHOR_WINDOW: usize = 200;
/// Margin before the estimated loop start on re-recognition [s].
const REPAIR_MARGIN_SECS: f64 = 5.0;
/// Conservative speech rate [words/s] for estimating when the loop started.
const WORDS_PER_SEC: f64 = 3.0;

/// Result of [`collapse_repetitions`].
#[derive(Debug, Clone, PartialEq)]
pub struct LoopFix {
    /// Text without repetitions (the first occurrence of each loop stays).
    pub text: String,
    /// How many repetitions were removed (all loops together; a truncated last repetition does not count).
    pub removed: usize,
    /// Index of the word in `text` where the first loop starts.
    pub loop_start_word: usize,
    /// Number of words in `text`.
    pub words: usize,
}

impl LoopFix {
    /// Estimated moment of the loop start in a recording of `duration_secs` — the earlier of the two
    /// estimates (share of words before the loop and the [`WORDS_PER_SEC`] rate), because the loop eats the time
    /// of real speech whose words are no longer in the text.
    pub fn loop_start_secs(&self, duration_secs: f64) -> f64 {
        if self.words == 0 {
            return 0.0;
        }
        let by_share = duration_secs * self.loop_start_word as f64 / self.words as f64;
        let by_rate = self.loop_start_word as f64 / WORDS_PER_SEC;
        by_share.min(by_rate).clamp(0.0, duration_secs)
    }

    /// Text before the first loop (what stays without re-recognition).
    pub fn prefix(&self) -> String {
        self.text
            .split_whitespace()
            .take(self.loop_start_word)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Word comparison key: letters/digits only, lowercase.
fn key(w: &str) -> String {
    w.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Removes repetition loops (see the module). `None` = no loop (text unchanged).
pub fn collapse_repetitions(text: &str) -> Option<LoopFix> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let keys: Vec<String> = words.iter().map(|w| key(w)).collect();
    let n = words.len();
    let mut keep: Vec<usize> = Vec::with_capacity(n);
    let mut removed = 0usize;
    let mut first: Option<usize> = None;
    let mut i = 0;
    while i < n {
        // the longest coverage (size × repetitions) starting at `i`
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
                // a truncated last repetition at the very end („To jest to, co”) goes too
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

/// Joins the text `a` and the following `b` (from an audio chunk overlapping the end of `a`),
/// removing the duplicated overlap: looks in the start of `b` for an anchor made of the final words of `a`, then
/// for an exact join of 1–2 words; with no match — a plain join with a space (better a doubled
/// word than a lost one).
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
                // anchor words in the version from `b` (punctuation continues further in `b`)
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

/// Sample ranges of chunks ≤ `max` with an overlap of `overlap` (≤ a quarter of `max`). A shorter recording =
/// one chunk. The end of a chunk (other than the last) = the middle of the quietest 100 ms window in the second
/// half of the chunk; on a tie the later one (fewer chunks).
pub fn plan_chunks(pcm: &[i16], rate: u32, max: Duration, overlap: Duration) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0usize;
    while let Some((chunk, next)) = next_chunk(pcm, rate, max, overlap, start) {
        out.push(chunk);
        start = next;
    }
    out.push(start..pcm.len());
    out
}

/// One step of the plan: the chunk starting at `start` and the start of the next one (with overlap) —
/// but only when MORE than `max` remains until the end of the recording, i.e. the chunk is certainly
/// full and its end (the quietest window in the second half) does not depend on further audio.
/// `None` = the rest (`start..len`) is the last chunk. [`plan_chunks`] is this step in a loop, so
/// called during recording (growing `pcm`) it yields exactly the same chunks as the plan for the whole
/// (pipelining: a chunk goes to recognition as soon as it is full).
pub fn next_chunk(
    pcm: &[i16],
    rate: u32,
    max: Duration,
    overlap: Duration,
    start: usize,
) -> Option<(Range<usize>, usize)> {
    let samples = |d: Duration| (d.as_secs_f64() * f64::from(rate)).round() as usize;
    let max_s = samples(max).max(1);
    let len = pcm.len();
    if len.saturating_sub(start) <= max_s {
        return None;
    }
    let overlap_s = samples(overlap).min(max_s / 4);
    let frame = samples(CUT_FRAME).clamp(1, max_s / 2 + 1);
    let lo = start + max_s / 2;
    let hi = start + max_s; // the end of the chunk is here at the latest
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
    let next = end.saturating_sub(overlap_s).max(start + 1);
    Some((start..end, next))
}

/// Result of [`transcribe_chunked`].
#[derive(Debug, Clone, PartialEq)]
pub struct Chunked {
    pub text: String,
    /// Number of chunks sent to recognition.
    pub chunks: usize,
    /// Repetitions removed from the chunk texts.
    pub removed: usize,
}

/// Recognizes `pcm` in chunks ([`plan_chunks`] with [`CHUNK_MAX`]/[`CHUNK_OVERLAP`]) through
/// `transcribe` (one chunk at a time, in order), removes loops in each chunk and joins the texts
/// ([`merge_overlap`]). An error in any chunk = an error of the whole (the caller has its own fallback).
pub async fn transcribe_chunked<F, Fut>(pcm: &[i16], rate: u32, transcribe: F) -> Result<Chunked>
where
    F: FnMut(Vec<i16>) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    transcribe_chunked_n(pcm, rate, 1, transcribe).await
}

/// Like [`transcribe_chunked`], but the chunks go in waves of `parallel` in flight at once. The order
/// of the texts is preserved (joining goes by chunk order, not by response order),
/// so the result is the same as with sequential recognition; the gain is overlapping the round-trip
/// overhead (TLS, tunnel, queue) of consecutive chunks. The first error aborts the whole and drops
/// chunks still in flight. `parallel = 1` = recognition one by one (local engine).
///
/// Waves via `try_join_all`, not `StreamExt::buffered`: a stream with closures returning
/// futures that borrow references loses `Send` ("implementation of `Send` is not general
/// enough"), and the caller runs this in `tokio::spawn`.
pub async fn transcribe_chunked_n<F, Fut>(
    pcm: &[i16],
    rate: u32,
    parallel: usize,
    mut transcribe: F,
) -> Result<Chunked>
where
    F: FnMut(Vec<i16>) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let plan = plan_chunks(pcm, rate, CHUNK_MAX, CHUNK_OVERLAP);
    let mut pieces: Vec<String> = Vec::with_capacity(plan.len());
    for wave in plan.chunks(parallel.max(1)) {
        let futs: Vec<Fut> = wave
            .iter()
            .map(|r| transcribe(pcm[r.clone()].to_vec()))
            .collect();
        pieces.extend(futures_util::future::try_join_all(futs).await?);
    }
    Ok(assemble_chunks(&plan, pieces, rate))
}

/// Joins the texts of consecutive chunks (`ranges[i]` ↔ `pieces[i]`, in recording order): removes
/// Whisper loops in each chunk and merges the overlaps ([`merge_overlap`]). Shared by sequential, wave
/// recognition and by chunks already recognized while speaking.
pub fn assemble_chunks(ranges: &[Range<usize>], pieces: Vec<String>, rate: u32) -> Chunked {
    let mut text = String::new();
    let mut removed = 0;
    for (r, mut piece) in ranges.iter().zip(pieces) {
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
    Chunked {
        text,
        chunks: ranges.len(),
        removed,
    }
}

/// Result of [`repair_loop`].
#[derive(Debug, Clone, PartialEq)]
pub struct Repaired {
    pub text: String,
    /// Repetitions removed from the original text (+ from the re-recognition chunks).
    pub removed: usize,
    /// From which second the recording was recognized again (`None` = failed; text =
    /// [`LoopFix::text`]).
    pub retranscribed_from_secs: Option<f64>,
}

/// Loop repair (TASK-70 AC3): the audio from the (estimated, with margin) start of the loop goes to
/// re-recognition in chunks ≤ 30 s; the result replaces the loop and everything after it. An empty
/// result or an error → text without repetitions ([`LoopFix::text`]). Logs the number of removed repetitions.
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
        // a truncated last repetition at the end disappears too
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
        // a single word only from 5 repetitions
        assert!(collapse_repetitions("tak tak tak tak tak").is_some());
    }

    #[test]
    fn merge_overlap_drops_duplicated_words() {
        assert_eq!(
            merge_overlap("ala ma kota i psa", "kota i psa oraz chomika"),
            "ala ma kota i psa oraz chomika"
        );
        // different punctuation/case in the overlap
        assert_eq!(
            merge_overlap("Poszliśmy do lasu.", "do lasu, a tam grzyby"),
            "Poszliśmy do lasu, a tam grzyby"
        );
        // re-recognition starts earlier than the loop: a duplicate of a dozen or so words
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

    /// Noise with quiet gaps every `gap_every` s (cuts should land in them).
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
            // 1 s overlap, no gaps
            assert_eq!(w[0].end - w[1].start, RATE as usize);
            // chunk end in silence
            assert_eq!(pcm[w[0].end], 0, "cięcie w {}", w[0].end);
        }
        // a short recording = one chunk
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
                // second chunk "looped"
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

    /// Pipelining: chunks cut during recording (`next_chunk` on a growing `pcm`) and the tail
    /// after it ends are exactly the same ranges as the plan for the whole recording.
    #[test]
    fn incremental_chunks_equal_the_full_plan() {
        for (secs, gap_every) in [(29, 5), (31, 6), (61, 7), (95, 8), (130, 9), (200, 6)] {
            let pcm = speech_like(secs, gap_every);
            let full = plan_chunks(&pcm, RATE, CHUNK_MAX, CHUNK_OVERLAP);
            // "recording": audio arrives every 40 ms, after each step we try to cut a chunk
            let step = (RATE as usize) / 25;
            let mut got = Vec::new();
            let mut start = 0usize;
            let mut len = 0usize;
            while len < pcm.len() {
                len = (len + step).min(pcm.len());
                while let Some((r, next)) =
                    next_chunk(&pcm[..len], RATE, CHUNK_MAX, CHUNK_OVERLAP, start)
                {
                    got.push(r);
                    start = next;
                }
            }
            // after stop: the tail planned from `start` (as in `process`)
            for r in plan_chunks(&pcm[start..], RATE, CHUNK_MAX, CHUNK_OVERLAP) {
                got.push(start + r.start..start + r.end);
            }
            assert_eq!(got, full, "{secs} s");
        }
    }

    /// Parallel recognition: the same text as sequential (even when later chunks
    /// answer faster), no more than `parallel` chunks in flight, and an error aborts the whole.
    #[tokio::test]
    async fn parallel_chunks_keep_order_and_bound_concurrency() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let pcm = speech_like(100, 9);
        let n_chunks = plan_chunks(&pcm, RATE, CHUNK_MAX, CHUNK_OVERLAP).len();
        assert!(n_chunks >= 4, "{n_chunks}");

        // chunk text depends on its start; delay decreasing with the number (reverse order)
        let run = |parallel: usize| {
            let pcm = pcm.clone();
            async move {
                let inflight = Arc::new(AtomicUsize::new(0));
                let peak = Arc::new(AtomicUsize::new(0));
                let seq = Arc::new(AtomicUsize::new(0));
                let (i2, p2, s2) = (inflight.clone(), peak.clone(), seq);
                let out = transcribe_chunked_n(&pcm, RATE, parallel, move |_c| {
                    let (i, p) = (i2.clone(), p2.clone());
                    // chunk number assigned in the synchronous part (called in order)
                    let k = s2.fetch_add(1, Ordering::SeqCst);
                    async move {
                        let now = i.fetch_add(1, Ordering::SeqCst) + 1;
                        p.fetch_max(now, Ordering::SeqCst);
                        tokio::time::sleep(std::time::Duration::from_millis(
                            (60 - 10 * k.min(5)) as u64,
                        ))
                        .await;
                        i.fetch_sub(1, Ordering::SeqCst);
                        Ok::<String, crate::error::Error>(format!("zdanie{k} ala ma kota{k}"))
                    }
                })
                .await
                .unwrap();
                (out, peak.load(Ordering::SeqCst))
            }
        };
        let (seq_out, seq_peak) = run(1).await;
        let (par_out, par_peak) = run(3).await;
        assert_eq!(seq_peak, 1);
        assert!(par_peak > 1 && par_peak <= 3, "szczyt {par_peak}");
        assert_eq!(par_out.text, seq_out.text);
        assert_eq!(par_out.chunks, seq_out.chunks);

        // an error of one chunk = an error of the whole
        let err = transcribe_chunked_n(&pcm, RATE, 3, |c| async move {
            if !c.is_empty() {
                Err(crate::error::Error::Realtime("test".into()))
            } else {
                Ok(String::new())
            }
        })
        .await;
        assert!(err.is_err());
    }

    /// TASK-70 AC6: a transcription stub with a repetition loop on a 119.5 s segment — loop detected,
    /// audio from its start recognized again in chunks ≤ 30 s, the true ending comes back.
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
        // 10 words before the loop ≈ 3.3 s of speech — with a 5 s margin: from the start of the recording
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
        // a long prefix (≈ 60 words) → re-recognition only from the middle of the recording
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
