//! Resampler tests without a microphone: 16/44.1/48 kHz sines → 24 kHz mono.

use diktilo_core::audio::{parse_wav, resample_all, wav_bytes, Resampler, TARGET_RATE};
use std::f64::consts::PI;

fn sine(freq: f64, rate: u32, secs: f64, channels: usize, amp: f64) -> Vec<i16> {
    let n = (rate as f64 * secs) as usize;
    let mut v = Vec::with_capacity(n * channels);
    for i in 0..n {
        let s = (amp * (2.0 * PI * freq * i as f64 / rate as f64).sin() * 32767.0) as i16;
        for _ in 0..channels {
            v.push(s);
        }
    }
    v
}

/// Amplitude of the `freq` component (Goertzel/DFT of a single bin), normalised to the signal amplitude.
fn tone_amp(x: &[i16], rate: u32, freq: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &s) in x.iter().enumerate() {
        let ph = 2.0 * PI * freq * i as f64 / rate as f64;
        re += f64::from(s) * ph.cos();
        im += f64::from(s) * ph.sin();
    }
    2.0 * (re * re + im * im).sqrt() / x.len() as f64 / 32767.0
}

fn check_rate(rate: u32) {
    let input = sine(1000.0, rate, 1.0, 1, 0.5);
    let out = resample_all(&input, rate, 1).unwrap();
    assert!(
        (out.len() as i64 - TARGET_RATE as i64).abs() <= 1,
        "{rate}: len {}",
        out.len()
    );
    // Skip the beginning (filter ramp-up).
    let body = &out[200..out.len() - 200];
    let a1000 = tone_amp(body, TARGET_RATE, 1000.0);
    assert!(
        a1000 > 0.45 && a1000 < 0.55,
        "{rate}: amplituda 1 kHz = {a1000}"
    );
    for f in [500.0, 1500.0, 2000.0, 3000.0] {
        assert!(
            tone_amp(body, TARGET_RATE, f) < 0.02,
            "{rate}: energia przy {f} Hz"
        );
    }
    // Zero crossings: 1 kHz for 1 s ≈ 2000.
    let zc = body.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
    let expect = 2000.0 * body.len() as f64 / TARGET_RATE as f64;
    assert!(
        (zc as f64 - expect).abs() < 6.0,
        "{rate}: zero-crossings {zc} vs {expect}"
    );
}

#[test]
fn resample_16k_to_24k() {
    check_rate(16_000);
}

#[test]
fn resample_44k1_to_24k() {
    check_rate(44_100);
}

#[test]
fn resample_48k_to_24k() {
    check_rate(48_000);
}

#[test]
fn resample_via_wav_roundtrip() {
    for rate in [16_000u32, 44_100, 48_000] {
        let wav = wav_bytes(&sine(1000.0, rate, 0.5, 1, 0.5), rate, 1);
        let (r, ch, pcm) = parse_wav(&wav).unwrap();
        assert_eq!((r, ch), (rate, 1));
        let out = resample_all(&pcm, r, ch).unwrap();
        assert!((out.len() as i64 - 12_000).abs() <= 1);
    }
}

#[test]
fn identity_24k_mono_is_passthrough() {
    let input = sine(440.0, 24_000, 0.2, 1, 0.5);
    let out = resample_all(&input, 24_000, 1).unwrap();
    assert!((out.len() as i64 - input.len() as i64).abs() <= 1);
    assert!(out.iter().zip(&input).all(|(a, b)| (a - b).abs() <= 1));
}

#[test]
fn stereo_downmix_averages_channels() {
    // L = sine, R = the same sine in antiphase → average ≈ 0.
    let mono = sine(1000.0, 48_000, 0.5, 1, 0.5);
    let anti: Vec<i16> = mono.iter().flat_map(|&s| [s, -s]).collect();
    let out = resample_all(&anti, 48_000, 2).unwrap();
    assert!(out.iter().all(|&s| s.abs() <= 1));
    // Matching channels → same amplitude as mono.
    let same = sine(1000.0, 48_000, 1.0, 2, 0.5);
    let out = resample_all(&same, 48_000, 2).unwrap();
    let a = tone_amp(&out[200..out.len() - 200], TARGET_RATE, 1000.0);
    assert!(a > 0.45 && a < 0.55, "amplituda po downmixie {a}");
}

#[test]
fn chunked_equals_whole() {
    for (rate, ch) in [(16_000u32, 1u16), (44_100, 2), (48_000, 1), (48_000, 2)] {
        let input = sine(1000.0, rate, 0.7, ch as usize, 0.5);
        let whole = resample_all(&input, rate, ch).unwrap();
        // Irregular chunks, including odd ones (they split stereo frames).
        let mut r = Resampler::new(rate, ch).unwrap();
        let mut chunked = Vec::new();
        let mut pos = 0;
        let mut k = 0;
        while pos < input.len() {
            let n = [1usize, 7, 333, 960, 1001][k % 5].min(input.len() - pos);
            chunked.extend(r.process(&input[pos..pos + n]));
            pos += n;
            k += 1;
        }
        assert!(
            (whole.len() as i64 - chunked.len() as i64).abs() <= 1,
            "{rate}/{ch}"
        );
        let m = whole.len().min(chunked.len());
        let maxdiff = (0..m).map(|i| (whole[i] - chunked[i]).abs()).max().unwrap();
        assert!(maxdiff <= 1, "{rate}/{ch}: maxdiff {maxdiff}");
    }
}

#[test]
fn downsampling_attenuates_aliasing() {
    // 16 kHz @ 48 kHz after decimation without a filter would alias to 8 kHz.
    let input = sine(16_000.0, 48_000, 1.0, 1, 0.8);
    let out = resample_all(&input, 48_000, 1).unwrap();
    let body = &out[200..out.len() - 200];
    assert!(
        tone_amp(body, TARGET_RATE, 8000.0) < 0.8 * 0.02,
        "alias 8 kHz nie stłumiony"
    );
}

#[test]
fn rejects_invalid_format() {
    assert!(Resampler::new(0, 1).is_err());
    assert!(Resampler::new(48_000, 0).is_err());
}
