//! Tests of speculative enhancement (TASK-40) on a hand-written `/v1/chat/completions` mock.
//! Time: [`ManualClock`] — throttling checked deterministically, without real waiting.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{echo, wait_until, Event, LlmMock, Reply};
use diktilo_core::config::Config;
use diktilo_core::enhance::{EnhanceSource, Enhancer, ManualClock, PrewarmSession};

const A: &str = "To jest pierwsze zdanie";
const B: &str = "To jest pierwsze zdanie i jeszcze dalszy ciąg";

fn config(mock: &LlmMock) -> Config {
    Config {
        llm_endpoint: mock.endpoint.clone(),
        llm_model: "test-model".into(),
        llm_api_key: Some("sekret".into()),
        ..Config::default()
    }
}

fn setup(cfg: &Config) -> (Enhancer, ManualClock) {
    let clock = ManualClock::new();
    let e = Enhancer::with_clock(cfg, Arc::new(clock.clone())).unwrap();
    (e, clock)
}

async fn wait_cached(s: &PrewarmSession, input: &str) {
    wait_until(&format!("cache = {input:?}"), || {
        s.stats().cached_input.as_deref() == Some(input)
    })
    .await;
}

fn secs(s: f32) -> Duration {
    Duration::from_secs_f32(s)
}

#[tokio::test]
async fn request_format_and_auth() {
    let mut mock = LlmMock::spawn(|_| Reply::Echo).await;
    let (e, _) = setup(&config(&mock));
    let out = e.enhance(A).await;
    assert_eq!(out.source, EnhanceSource::Fresh);
    assert_eq!(out.text, echo(A));
    let seen = mock.next_request().await;
    assert_eq!(seen.path, "/v1/chat/completions");
    assert_eq!(seen.auth.as_deref(), Some("Bearer sekret"));
    assert_eq!(seen.body["model"], "test-model");
    assert_eq!(seen.user, A);
}

#[tokio::test]
async fn throttle_too_few_new_chars() {
    let mut mock = LlmMock::spawn(|_| Reply::Echo).await;
    let (e, clock) = setup(&config(&mock));
    let s = e.begin();
    s.update("za krótko"); // < 12 characters
    assert_eq!(s.stats().started, 0);
    s.update(A);
    assert_eq!(s.stats().started, 1);
    assert_eq!(mock.next_request().await.user, A);
    wait_cached(&s, A).await;

    clock.advance(secs(3.0));
    s.update(&format!("{A} abc")); // only +4 characters
    let st = s.stats();
    assert_eq!((st.started, st.pending), (1, None));
    s.update(A); // identical input
    assert_eq!(s.stats().started, 1);
    mock.assert_quiet().await;
}

#[tokio::test]
async fn throttle_too_early_waits_for_interval() {
    let mut mock = LlmMock::spawn(|_| Reply::Echo).await;
    let (e, clock) = setup(&config(&mock));
    let s = e.begin();
    s.update(A);
    assert_eq!(mock.next_request().await.user, A);
    wait_cached(&s, A).await;

    clock.advance(secs(1.0));
    s.update(B); // enough characters, but only 1 s since the start of A
    let st = s.stats();
    assert_eq!(st.started, 1);
    assert_eq!(st.pending.as_deref(), Some(B));

    clock.advance(secs(0.5)); // 1.5 s — still too early
    mock.assert_quiet().await;
    assert_eq!(s.stats().started, 1);

    clock.advance(secs(0.5)); // 2 s — the drain timer starts B
    assert_eq!(mock.next_request().await.user, B);
    wait_cached(&s, B).await;
    assert_eq!(s.stats().started, 2);
}

#[tokio::test]
async fn throttle_single_request_in_flight() {
    let mut mock = LlmMock::spawn(|u| if u == A { Reply::Hold } else { Reply::Echo }).await;
    let (e, clock) = setup(&config(&mock));
    let s = e.begin();
    s.update(A);
    assert_eq!(mock.next_request().await.user, A);

    clock.advance(secs(3.0));
    s.update(B); // interval OK, but A is still in flight
    let st = s.stats();
    assert_eq!(st.started, 1);
    assert_eq!(st.in_flight.as_deref(), Some(A));
    assert_eq!(st.pending.as_deref(), Some(B));
    mock.assert_quiet().await;

    mock.release(); // A returns → B right away (the interval has already passed)
    assert_eq!(mock.next_request().await.user, B);
    wait_cached(&s, B).await;
    assert_eq!(s.stats().started, 2);
}

#[tokio::test]
async fn cache_hit_byte_exact() {
    let mut mock = LlmMock::spawn(|_| Reply::Echo).await;
    let (e, _) = setup(&config(&mock));
    let s = e.begin();
    s.update(A);
    assert_eq!(mock.next_request().await.user, A);
    wait_cached(&s, A).await;

        // the raw final differs, but after the mechanical chain it gives A byte for byte
    let out = s.finish(&format!("  um, {A}  [szum] ")).await;
    assert_eq!(out.text_for_ai, A);
    assert_eq!(out.source, EnhanceSource::CacheHit);
    assert_eq!(out.text, echo(A));
    mock.assert_quiet().await;
}

#[tokio::test]
async fn cache_miss_one_char_difference() {
    let mut mock = LlmMock::spawn(|_| Reply::Echo).await;
    let (e, _) = setup(&config(&mock));
    let s = e.begin();
    s.update(A);
    assert_eq!(mock.next_request().await.user, A);
    wait_cached(&s, A).await;

    let fin = format!("{A}.");
    let out = s.finish(&fin).await;
    assert_eq!(out.source, EnhanceSource::Fresh);
    assert_eq!(out.text, echo(&fin));
    assert_eq!(mock.next_request().await.user, fin);
}

#[tokio::test]
async fn stop_cancels_stale_in_flight_request() {
    let mut mock = LlmMock::spawn(|u| if u == A { Reply::Hold } else { Reply::Echo }).await;
    let (e, _) = setup(&config(&mock));
    let s = e.begin();
    s.update(A);
    assert_eq!(mock.next_request().await.user, A);

    let out = s.finish(B).await; // A is stale → aborted, B by a plain request
    assert_eq!(out.source, EnhanceSource::Fresh);
    assert_eq!(out.text, echo(B));

    let mut aborted = false;
    let mut requested_b = false;
    for _ in 0..2 {
        match mock.next().await {
            Event::Aborted(u) if u == A => aborted = true,
            Event::Request(seen) if seen.user == B => requested_b = true,
            ev => panic!("nieoczekiwane zdarzenie: {ev:?}"),
        }
    }
    assert!(aborted && requested_b);
}

#[tokio::test]
async fn stop_joins_matching_in_flight_request() {
    let mut mock = LlmMock::spawn(|u| if u == A { Reply::Hold } else { Reply::Echo }).await;
    let (e, _) = setup(&config(&mock));
    let s = e.begin();
    s.update(A);
    assert_eq!(mock.next_request().await.user, A);

    let fin = tokio::spawn(async move { s.finish(A).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    mock.release();
    let out = fin.await.unwrap();
    assert_eq!(out.source, EnhanceSource::InFlight);
    assert_eq!(out.text, echo(A));
    mock.assert_quiet().await; // no second request
}

#[tokio::test]
async fn drop_without_finish_cancels() {
    let mut mock = LlmMock::spawn(|_| Reply::Hold).await;
    let (e, _) = setup(&config(&mock));
    let s = e.begin();
    s.update(A);
    assert_eq!(mock.next_request().await.user, A);
    drop(s);
    assert!(matches!(mock.next().await, Event::Aborted(u) if u == A));
}

#[tokio::test]
async fn kill_switch_disables_prewarm() {
    let mut mock = LlmMock::spawn(|_| Reply::Echo).await;
    let cfg = Config {
        prewarm_enabled: false,
        ..config(&mock)
    };
    let (e, clock) = setup(&cfg);
    let s = e.begin();
    s.update(A);
    clock.advance(secs(5.0));
    s.update(B);
    assert_eq!(s.stats().started, 0);
    mock.assert_quiet().await;

        // final: a plain request (enhance keeps working)
    let out = s.finish(B).await;
    assert_eq!(out.source, EnhanceSource::Fresh);
    assert_eq!(out.text, echo(B));
    assert_eq!(mock.next_request().await.user, B);
    mock.assert_quiet().await;
}

#[tokio::test]
async fn llm_http_error_returns_original_text() {
    let mut mock = LlmMock::spawn(|_| Reply::Status(500)).await;
    let (e, _) = setup(&config(&mock));
    let s = e.begin();
    s.update(A); // the speculation also gets 500 — a silent error, no cache
    assert_eq!(mock.next_request().await.user, A);
    wait_until("koniec spekulacji", || s.stats().in_flight.is_none()).await;
    assert_eq!(s.stats().cached_input, None);

    let out = s.finish(&format!("um, {A}")).await;
    assert_eq!(out.text, A);
    assert_eq!(out.text_for_ai, A);
    assert!(matches!(out.source, EnhanceSource::Failed(ref m) if m.contains("500")));
}

#[tokio::test]
async fn unreachable_llm_returns_original_text() {
    let cfg = Config {
        llm_endpoint: "http://127.0.0.1:1/v1".into(),
        ..Config::default()
    };
    let (e, _) = setup(&cfg);
    let out = e.enhance(B).await;
    assert_eq!(out.text, B);
    assert!(matches!(out.source, EnhanceSource::Failed(_)));
}
