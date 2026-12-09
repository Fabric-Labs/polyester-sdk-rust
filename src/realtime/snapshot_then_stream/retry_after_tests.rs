//! A snapshot refresh whose fetch fails waits the delay the failure asked
//! for with `Retry-After` before its retry, up to 30 s: after a gap, at
//! least 200 ms; on a requested refresh, at least the attempt's backoff. A
//! failure asking for longer ends the stream at once with it. A recovery
//! buffer that overflows while the retry waits keeps the failure as its
//! cause. The clock is paused: each wait is read off the fetches' instants.

use super::*;
use crate::errors::AnswerMeta;
use futures_util::future::FutureExt;
use tokio::time::Instant;

const OVERFLOW: &str = "snapshot recovery buffer full; recreate the subscription";

fn rate_limited(retry_after: f64) -> Error {
    Error::RateLimit {
        answer: Some(Box::new(AnswerMeta {
            status: 429,
            retry_after: Some(retry_after),
        })),
        code: Some("RATE_LIMIT_EXCEEDED".to_owned()),
        message: "rate limited".to_owned(),
        retry_after: Some(retry_after),
        detail: None,
        cause_code: None,
        level_index: None,
    }
}

fn unavailable(retry_after: f64) -> Error {
    Error::Server {
        message: "unavailable".to_owned(),
        code: None,
        answer: Some(Box::new(AnswerMeta {
            status: 503,
            retry_after: Some(retry_after),
        })),
    }
}

/// A stream whose fetches fail with `failures`, one per fetch, then
/// succeed, with the instant each fetch started.
struct Fetches {
    sts: SnapshotThenStream<String, u8>,
    at: Arc<Mutex<Vec<Instant>>>,
}

impl Fetches {
    fn new(failures: Vec<Error>, max_buffered: usize) -> Self {
        let at = Arc::new(Mutex::new(Vec::new()));
        let fetch_at = at.clone();
        let failures = Arc::new(Mutex::new(failures.into_iter()));
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client: Client::new(
                "wss://example.invalid",
                "https://example.invalid",
                None,
                None,
            ),
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(move || {
                lock_unpoisoned(&fetch_at).push(Instant::now());
                let next = lock_unpoisoned(&failures).next();
                async move {
                    match next {
                        Some(err) => Err(err),
                        None => Ok("snap".to_owned()),
                    }
                }
                .boxed()
            }),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_s, _p| {}),
            apply_live_publications: Arc::new(|_p| {}),
            apply_drained_publications: None,
            max_buffered,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });
        Self { sts, at }
    }

    fn count(&self) -> usize {
        lock_unpoisoned(&self.at).len()
    }

    /// The wait between each fetch and the next.
    fn waits(&self) -> Vec<Duration> {
        lock_unpoisoned(&self.at)
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .collect()
    }

    /// Wait until `count` fetches started, then let the refresh reach its
    /// wait.
    async fn fetched(&self, count: usize) {
        until("the fetches", || self.count() >= count).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }

    /// Wait until the stream stops.
    async fn stopped(&self) {
        until("the stream to stop", || self.sts.is_disposed()).await;
    }
}

/// Wait until `done`: first without letting the paused clock move, then
/// letting it run, 1 ms at a time, for up to 120 s. A wait that never ends
/// fails the test.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    let deadline = Instant::now() + Duration::from_secs(120);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

#[tokio::test(start_paused = true)]
async fn a_gap_refresh_retries_after_200_ms_or_the_failure_s_retry_after() {
    for (name, failure, wait) in [
        (
            "no Retry-After",
            Error::transport("snapshot fetch failed"),
            ms(200),
        ),
        ("429 asking for 2 s", rate_limited(2.0), secs(2)),
        ("503 asking for 5 s", unavailable(5.0), secs(5)),
        ("Retry-After under 200 ms", rate_limited(0.05), ms(200)),
        ("exactly 30 s", rate_limited(30.0), secs(30)),
    ] {
        let fetches = Fetches::new(vec![failure], 8);
        fetches
            .sts
            .inner
            .refresh_after_gap()
            .await
            .unwrap_or_else(|err| panic!("{name}: {err:?}"));
        assert_eq!(fetches.count(), 2, "{name}");
        assert_eq!(fetches.waits(), [wait], "{name}");
        assert!(fetches.sts.is_ready(), "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_gap_refresh_asked_to_wait_over_30_s_fails_at_once_with_the_failure() {
    for seconds in [31.0, 3600.0] {
        let fetches = Fetches::new(vec![rate_limited(seconds)], 8);
        let start = Instant::now();
        let err = fetches
            .sts
            .inner
            .refresh_after_gap()
            .await
            .expect_err("no retry");
        assert_eq!(Instant::now(), start, "{seconds} s: no wait");
        assert_eq!(fetches.count(), 1, "{seconds} s: one fetch");
        assert!(matches!(err, Error::RateLimit { .. }), "{err:?}");
        assert_eq!(err.retry_after(), Some(seconds));
    }
}

#[tokio::test(start_paused = true)]
async fn a_gap_refresh_whose_retry_fails_returns_the_second_failure() {
    let fetches = Fetches::new(
        vec![rate_limited(2.0), Error::transport("second failure")],
        8,
    );
    let err = fetches
        .sts
        .inner
        .refresh_after_gap()
        .await
        .expect_err("the retry fails");
    assert!(matches!(err, Error::Transport { .. }), "{err:?}");
    assert_eq!(fetches.waits(), [secs(2)]);
}

#[tokio::test(start_paused = true)]
async fn a_close_ends_a_gap_refresh_s_wait_at_once() {
    let fetches = Fetches::new(vec![rate_limited(20.0)], 8);
    let inner = fetches.sts.inner.clone();
    let refresh = tokio::spawn(async move { inner.refresh_after_gap().await });
    fetches.fetched(1).await;
    let closed_at = Instant::now();
    fetches.sts.close();
    refresh
        .await
        .expect("join")
        .expect("a closed stream refreshes no more");
    assert_eq!(Instant::now(), closed_at, "the wait ends at once");
    assert_eq!(fetches.count(), 1, "no retry after a close");
}

#[tokio::test(start_paused = true)]
async fn a_requested_refresh_waits_its_backoff_or_the_failure_s_retry_after() {
    for (name, failures, waits) in [
        (
            "no Retry-After: the backoff",
            vec![
                Error::transport("first failure"),
                Error::transport("second failure"),
            ],
            vec![ms(50), ms(100)],
        ),
        (
            "429 asking for 2 s, then 503 asking for 5 s",
            vec![rate_limited(2.0), unavailable(5.0)],
            vec![secs(2), secs(5)],
        ),
        (
            "Retry-After under the backoff",
            vec![rate_limited(0.01), rate_limited(0.02)],
            vec![ms(50), ms(100)],
        ),
        ("exactly 30 s", vec![rate_limited(30.0)], vec![secs(30)]),
    ] {
        let fetches = Fetches::new(failures, 8);
        fetches.sts.request_refresh();
        let wanted = waits.len() + 1;
        until("the snapshot", || fetches.sts.is_ready()).await;
        assert_eq!(fetches.count(), wanted, "{name}");
        assert_eq!(fetches.waits(), waits, "{name}");
        assert!(fetches.sts.err().is_none(), "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_requested_refresh_asked_to_wait_over_30_s_ends_the_stream_at_once() {
    for seconds in [31.0, 3600.0] {
        let fetches = Fetches::new(vec![rate_limited(seconds)], 8);
        let terminal = Arc::new(Mutex::new(None::<Error>));
        let seen = terminal.clone();
        fetches
            .sts
            .set_on_terminal_error(Arc::new(move |err| *lock_unpoisoned(&seen) = Some(err)));
        let start = Instant::now();
        fetches.sts.request_refresh();
        fetches.stopped().await;
        assert_eq!(Instant::now(), start, "{seconds} s: no wait");
        assert_eq!(fetches.count(), 1, "{seconds} s: one fetch");
        for err in [fetches.sts.err(), lock_unpoisoned(&terminal).clone()] {
            let err = err.expect("the stream ended with the failure");
            assert!(matches!(err, Error::RateLimit { .. }), "{err:?}");
            assert_eq!(err.retry_after(), Some(seconds));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_requested_refresh_whose_retries_fail_ends_the_stream_with_the_last() {
    let fetches = Fetches::new(
        vec![
            rate_limited(2.0),
            unavailable(5.0),
            Error::transport("third failure"),
        ],
        8,
    );
    fetches.sts.request_refresh();
    fetches.stopped().await;
    assert_eq!(fetches.waits(), [secs(2), secs(5)]);
    assert!(matches!(fetches.sts.err(), Some(Error::Transport { .. })));
}

/// The error the stream ends with when its buffer of `max_buffered`
/// overflows while a refresh waits to retry the refusal `failure`.
async fn overflow_while_waiting(gap: bool, failure: Error) -> (Error, usize) {
    let fetches = Fetches::new(vec![failure], 2);
    if gap {
        let inner = fetches.sts.inner.clone();
        tokio::spawn(async move { inner.refresh_after_gap().await });
    } else {
        fetches.sts.request_refresh();
    }
    fetches.fetched(1).await;
    for publication in 0..3 {
        fetches
            .sts
            .inner
            .handle_publication(publication)
            .expect("an overflow is persisted on the stream");
    }
    fetches.stopped().await;
    // A wait still running would retry within a minute.
    tokio::time::sleep(Duration::from_secs(60)).await;
    (fetches.sts.err().expect("ended"), fetches.count())
}

#[tokio::test(start_paused = true)]
async fn an_overflow_while_a_retry_waits_keeps_the_refusal_as_its_cause() {
    for gap in [true, false] {
        for refusal in [rate_limited(20.0), unavailable(20.0)] {
            assert!(refusal.is_retryable() || refusal.mutation_outcome_unknown());
            let (err, fetched) = overflow_while_waiting(gap, refusal.clone()).await;
            let name = format!("gap {gap}, {refusal:?}");
            assert_eq!(fetched, 1, "{name}: the overflow ends the wait");
            assert!(
                matches!(err, Error::QueueOverflow { .. }),
                "{name}: {err:?}"
            );
            assert_eq!(err.to_string(), format!("{OVERFLOW}: {refusal}"), "{name}");
            let source = std::error::Error::source(&err).expect("the refusal is its source");
            assert_eq!(source.to_string(), refusal.to_string(), "{name}");
            assert_eq!(err.retry_after(), Some(20.0), "{name}");
            assert_eq!(
                err.answer().map(|answer| answer.status),
                refusal.answer().map(|answer| answer.status),
                "{name}"
            );
            // The stream is closed: the overflow itself is never retryable,
            // and never an unknown outcome.
            assert!(!err.is_retryable(), "{name}");
            assert!(!err.mutation_outcome_unknown(), "{name}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_overflow_with_no_retry_waiting_has_no_cause() {
    // A refresh whose retry succeeded waits no more.
    let fetches = Fetches::new(vec![rate_limited(1.0)], 2);
    fetches
        .sts
        .inner
        .refresh_after_gap()
        .await
        .expect("retried");
    fetches.sts.inner.begin_buffering();
    for publication in 0..3 {
        fetches.sts.inner.handle_publication(publication).unwrap();
    }
    let err = fetches.sts.err().expect("ended");
    assert_eq!(err.to_string(), OVERFLOW);
    assert!(std::error::Error::source(&err).is_none());
    assert_eq!(err.retry_after(), None);
    assert!(err.answer().is_none());
    assert!(!err.is_retryable());
}
