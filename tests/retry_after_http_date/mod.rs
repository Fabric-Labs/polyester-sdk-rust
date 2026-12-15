//! `Retry-After` in both forms RFC 9110 allows: delta-seconds and an
//! HTTP-date, read the same on a REST problem and a ConnectRPC answer.
//!
//! The wall clock is fixed at [`now`], so a date's delay is the same on
//! every run.

use super::hardening_support::pid;
use super::hardening_support::{
    HttpScript, MockHttpServer, assert_returned_at_once, backoff_waited, connect_proto_ok,
    on_backoff_clock, on_wall_clock,
};
use polyester::models::SubAccountScope;
use polyester::proto::triggers::v1::{GetTriggerResponse, Trigger};
use polyester::public_id::IdKind;
use polyester::{Client, Config, Error};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const JSON: &str = "application/json";
const PROBLEM: &str = "application/problem+json";
const READ_PATH: &str = "/triggers.v1.TriggersService/GetTrigger";

/// Sun, 06 Dec 2026 15:10:00 GMT.
fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_796_569_800)
}

/// Each `Retry-After` case and the delay it asks for at [`now`].
const CASES: [(&str, Option<&str>, Option<f64>); 9] = [
    ("delta", Some("30"), Some(30.0)),
    (
        "future date",
        Some("Sun, 06 Dec 2026 15:11:30 GMT"),
        Some(90.0),
    ),
    // The obsolete forms RFC 9110 still asks a recipient to read.
    (
        "future RFC 850 date",
        Some("Sunday, 06-Dec-26 15:11:30 GMT"),
        Some(90.0),
    ),
    (
        "future asctime date",
        Some("Sun Dec  6 15:11:30 2026"),
        Some(90.0),
    ),
    // A date already reached asks for no wait: retry now, which is not the
    // same as no header.
    (
        "past date",
        Some("Sun, 06 Dec 2026 15:09:00 GMT"),
        Some(0.0),
    ),
    (
        "current date",
        Some("Sun, 06 Dec 2026 15:10:00 GMT"),
        Some(0.0),
    ),
    ("no header", None, None),
    ("unreadable", Some("soon"), None),
    (
        "date without its zone",
        Some("Sun, 06 Dec 2026 15:11:30"),
        None,
    ),
];

const REST_RATE_LIMIT: &str = r#"{"code":"RATE_LIMIT_EXCEEDED","detail":"Rate limit exceeded","rateLimit":{"reason":"QUOTA_EXCEEDED","scope":"CLIENT_IP"},"status":429,"title":"Rate limit exceeded","type":"https://polyester.dev/problems/rate-limit-exceeded"}"#;
const REST_UNAVAILABLE: &str =
    r#"{"code":"UPSTREAM_ERROR","detail":"upstream_unavailable","status":503}"#;
const CONNECT_RATE_LIMIT: &str =
    r#"{"code":"resource_exhausted","message":"rate limit exceeded, retry later"}"#;
const CONNECT_UNAVAILABLE: &str = r#"{"code":"unavailable","message":"temporarily unavailable"}"#;

fn answer(
    status: u16,
    content_type: &str,
    body: &str,
    retry_after: Option<&str>,
    extra: &[(&str, &str)],
) -> HttpScript {
    let mut headers = vec![
        ("Content-Type".to_owned(), content_type.to_owned()),
        ("Content-Length".to_owned(), body.len().to_string()),
    ];
    if let Some(value) = retry_after {
        headers.push(("Retry-After".to_owned(), value.to_owned()));
    }
    headers.extend(
        extra
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
    );
    HttpScript::Raw {
        status,
        headers,
        body: body.as_bytes().to_vec(),
    }
}

fn client(http: &MockHttpServer) -> Client {
    Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client")
}

/// `auth.me`, which is sent once, refused with `status` and `body`.
async fn me_refused(
    status: u16,
    content_type: &'static str,
    body: &'static str,
    retry_after: Option<&'static str>,
) -> (Error, usize) {
    me_refused_with(status, content_type, body, retry_after, &[]).await
}

/// [`me_refused`] with `extra` headers beside `Retry-After`.
async fn me_refused_with(
    status: u16,
    content_type: &'static str,
    body: &'static str,
    retry_after: Option<&'static str>,
    extra: Headers,
) -> (Error, usize) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let http = MockHttpServer::spawn(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        answer(status, content_type, body, retry_after, extra)
    })
    .await;
    let err = client(&http).auth.me().await.expect_err("refused");
    (err, calls.load(Ordering::SeqCst))
}

fn assert_delay(err: &Error, want: Option<f64>, case: &str) {
    assert_eq!(err.retry_after(), want, "{case}: {err:?}");
    assert_eq!(
        err.answer().map(|answer| answer.retry_after),
        Some(want),
        "{case}: {err:?}"
    );
}

#[tokio::test]
async fn rate_limit_reads_retry_after_in_both_forms() {
    on_wall_clock(now(), async {
        for (path, content_type, body) in [
            ("rest", PROBLEM, REST_RATE_LIMIT),
            ("connect", JSON, CONNECT_RATE_LIMIT),
        ] {
            for (name, header, want) in CASES {
                let case = format!("429/{path}/{name}");
                let (err, calls) = me_refused(429, content_type, body, header).await;
                let Error::RateLimit { code, .. } = &err else {
                    panic!("{case}: {err:?}");
                };
                if path == "rest" {
                    assert_eq!(
                        code.as_deref(),
                        Some("ERROR_CODE_RATE_LIMIT_EXCEEDED"),
                        "{case}"
                    );
                }
                assert_delay(&err, want, &case);
                assert!(err.is_retryable(), "{case}");
                assert_eq!(calls, 1, "{case}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn service_unavailable_reads_retry_after_in_both_forms() {
    on_wall_clock(now(), async {
        for (path, content_type, body) in [
            ("rest", PROBLEM, REST_UNAVAILABLE),
            ("connect", JSON, CONNECT_UNAVAILABLE),
        ] {
            for (name, header, want) in CASES {
                let case = format!("503/{path}/{name}");
                let (err, calls) = me_refused(503, content_type, body, header).await;
                assert!(matches!(err, Error::Server { .. }), "{case}: {err:?}");
                assert_eq!(err.answer().map(|a| a.status), Some(503), "{case}");
                assert_delay(&err, want, &case);
                assert_eq!(calls, 1, "{case}");
            }
        }
    })
    .await;
}

/// Header names and values sent beside `Retry-After`.
type Headers = &'static [(&'static str, &'static str)];

/// A date depends on the client's clock, so it is read after the
/// clock-independent headers: beside `Retry-After-Ms` or
/// `grpc-retry-pushback-ms`, the milliseconds win, also when the date has
/// already passed on the client's clock; a date alone keeps its delay.
#[tokio::test]
async fn a_date_is_read_after_the_millisecond_headers() {
    const SOON: &str = "Sun, 06 Dec 2026 15:10:01 GMT";
    const PAST: &str = "Sun, 06 Dec 2026 15:09:59 GMT";
    on_wall_clock(now(), async {
        for (status, content_type, body) in [
            (429, PROBLEM, REST_RATE_LIMIT),
            (429, JSON, CONNECT_RATE_LIMIT),
            (503, PROBLEM, REST_UNAVAILABLE),
            (503, JSON, CONNECT_UNAVAILABLE),
        ] {
            let cases: [(&str, Headers, Option<f64>); 5] = [
                (SOON, &[("Retry-After-Ms", "1500")], Some(1.5)),
                (PAST, &[("Retry-After-Ms", "1500")], Some(1.5)),
                (SOON, &[("Grpc-Retry-Pushback-Ms", "2500")], Some(2.5)),
                (SOON, &[], Some(1.0)),
                (PAST, &[], Some(0.0)),
            ];
            for (date, extra, want) in cases {
                let case = format!("{status}/{content_type}/{date}/{extra:?}");
                let (err, calls) =
                    me_refused_with(status, content_type, body, Some(date), extra).await;
                assert_delay(&err, want, &case);
                assert_eq!(calls, 1, "{case}");
            }
        }
    })
    .await;
}

/// A trigger read sent until it succeeds, refused `fail_for` times with a
/// REST 503 that carries `retry_after`.
async fn trigger_read(retry_after: &'static str, fail_for: usize) -> (Option<Error>, usize) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let http = MockHttpServer::spawn(move |req| {
        if req.path != READ_PATH {
            return HttpScript::NotFound;
        }
        if seen.fetch_add(1, Ordering::SeqCst) < fail_for {
            return answer(503, PROBLEM, REST_UNAVAILABLE, Some(retry_after), &[]);
        }
        connect_proto_ok(&GetTriggerResponse {
            trigger: Trigger {
                trigger_id: 9,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
    })
    .await;
    let err = client(&http)
        .triggers
        .get_by_id(&pid(IdKind::Trigger, 9), SubAccountScope::Default)
        .await
        .err();
    (err, calls.load(Ordering::SeqCst))
}

/// A trigger read's retry keeps its eligibility and its budget (2 seconds):
/// it waits until a date within the budget, retries at once after a date
/// already reached, and returns the error without retrying when the date is
/// past the budget.
#[tokio::test(flavor = "multi_thread")]
async fn read_retry_honours_an_http_date() {
    on_backoff_clock(on_wall_clock(now(), async {
        let (before, started) = (backoff_waited(), std::time::Instant::now());
        let (err, calls) = trigger_read("Sun, 06 Dec 2026 15:10:30 GMT", 1).await;
        assert_returned_at_once(before, started, "past the budget");
        assert_eq!(calls, 1);
        assert_delay(
            &err.expect("past the budget"),
            Some(30.0),
            "past the budget",
        );

        let before = backoff_waited();
        let (err, calls) = trigger_read("Sun, 06 Dec 2026 15:10:01 GMT", 1).await;
        assert!(err.is_none(), "{err:?}");
        assert_eq!(calls, 2);
        if let (Some(before), Some(now)) = (before, backoff_waited()) {
            assert_eq!(
                now - before,
                Duration::from_secs(1),
                "waited until the date"
            );
        }

        let before = backoff_waited();
        let (err, calls) = trigger_read("Sun, 06 Dec 2026 15:09:00 GMT", 1).await;
        assert!(err.is_none(), "{err:?}");
        assert_eq!(calls, 2);
        if let (Some(before), Some(now)) = (before, backoff_waited()) {
            // No wait for the date, but the read's own backoff still runs.
            let waited = now - before;
            assert!(
                waited > Duration::ZERO && waited < Duration::from_secs(1),
                "a past date waits only the backoff: {waited:?}"
            );
        }
    }))
    .await;
}
