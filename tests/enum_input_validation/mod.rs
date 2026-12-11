//! A supplied enum value must name a member. `None` (or, for a plain `&str`
//! method, `""`, the server's default) is the only way to leave one out: an
//! empty, blank or unknown value is refused with `Error::Validation`, or an
//! order cancel's side with the contract's `ERROR_CODE_INVALID_SIDE`, and
//! nothing is sent. It is never read as no filter, the unspecified provider
//! or the server's default.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{CancelAllAfterOpts, CancelAllOpts};
use polyester::services::ListChangelogChangesOptions;
use polyester::{Client, Config, Error};
use std::future::Future;
use std::sync::atomic::Ordering;
use std::time::Duration;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

async fn server() -> MockHttpServer {
    MockHttpServer::spawn(|_| HttpScript::NotFound).await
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

async fn assert_refused<T, F>(label: &str, call: F)
where
    F: Future<Output = polyester::Result<T>>,
{
    match tokio::time::timeout(Duration::from_secs(2), call).await {
        Ok(Err(Error::Validation(_))) => {}
        Ok(Err(other)) => panic!("{label}: want Error::Validation, got {other:?}"),
        Ok(Ok(_)) => panic!("{label}: want Error::Validation, the call went ahead"),
        Err(_) => panic!("{label}: want Error::Validation, the call went ahead and waited"),
    }
}

/// The call is refused before sending with the contract's `code`: a definite
/// refusal, never retryable and never an unknown outcome.
async fn assert_coded<T, F>(label: &str, code: &str, call: F)
where
    F: Future<Output = polyester::Result<T>>,
{
    match tokio::time::timeout(Duration::from_secs(2), call).await {
        Ok(Err(err)) => assert!(
            matches!(&err, Error::Api { code: got, answer: None, .. } if got == code)
                && !err.is_retryable()
                && !err.mutation_outcome_unknown(),
            "{label}: want {code}, got {err:?}"
        ),
        Ok(Ok(_)) => panic!("{label}: want {code}, the call went ahead"),
        Err(_) => panic!("{label}: want {code}, the call went ahead and waited"),
    }
}

/// The call's input is accepted, and it reaches signing, where a
/// session-only method is refused (the SDK signs only with an API key):
/// `Error::SessionRequired`, not a validation error, and nothing is sent.
async fn assert_valid_for_a_session_only_method<T, F>(label: &str, http: &MockHttpServer, call: F)
where
    F: Future<Output = polyester::Result<T>>,
{
    let before = http.requests.load(Ordering::SeqCst);
    match tokio::time::timeout(Duration::from_secs(2), call).await {
        Ok(Err(Error::SessionRequired { answer: None, .. })) => {}
        Ok(Err(other)) => panic!("{label}: want Error::SessionRequired, got {other:?}"),
        Ok(Ok(_)) => panic!("{label}: want Error::SessionRequired, the call went ahead"),
        Err(_) => panic!("{label}: want Error::SessionRequired, the call went ahead and waited"),
    }
    assert_eq!(
        http.requests.load(Ordering::SeqCst),
        before,
        "{label}: a session-only method was sent"
    );
}

/// The call goes ahead: here it reaches the local server and fails there,
/// but it is no validation error.
async fn assert_sent<T, F>(label: &str, http: &MockHttpServer, call: F)
where
    F: Future<Output = polyester::Result<T>>,
{
    let before = http.requests.load(Ordering::SeqCst);
    if let Ok(Err(Error::Validation(message))) =
        tokio::time::timeout(Duration::from_secs(2), call).await
    {
        panic!("{label}: refused: {message}");
    }
    assert!(
        http.requests.load(Ordering::SeqCst) > before,
        "{label}: nothing was sent"
    );
}

/// A provider that names none, `""` included, is refused on every social
/// verification call, never sent as the unspecified provider; a method that
/// names none is refused, never sent as the server's default. A valid
/// `start` passes on to the session-only refusal, which comes after its input.
#[tokio::test]
async fn social_verification_refuses_an_unknown_provider_or_method() {
    let http = server().await;
    let c = client(&http);
    for provider in ["", " ", "twiter"] {
        assert_refused(
            &format!("start({provider:?})"),
            c.social_verification.start(provider, "profile", "@alice"),
        )
        .await;
        assert_refused(
            &format!("mark_ready({provider:?})"),
            c.social_verification.mark_ready(provider),
        )
        .await;
        assert_refused(
            &format!("get({provider:?})"),
            c.social_verification.get(provider),
        )
        .await;
    }
    for method in [" ", "dms", "both"] {
        assert_refused(
            &format!("start(method {method:?})"),
            c.social_verification.start("twitter", method, "@alice"),
        )
        .await;
    }
    assert_eq!(http.requests.load(Ordering::SeqCst), 0, "nothing was sent");
    assert_valid_for_a_session_only_method(
        "start(twitter, default method)",
        &http,
        c.social_verification.start("Twitter", "", "@alice"),
    )
    .await;
    assert_valid_for_a_session_only_method(
        "start(discord, dm)",
        &http,
        c.social_verification.start("discord", "DM", ""),
    )
    .await;
}

/// A sort that names no direction, `""` included, is refused, never sent as
/// the server's default order.
#[tokio::test]
async fn changelog_list_changes_refuses_a_sort_that_names_no_direction() {
    let http = server().await;
    let c = client(&http);
    for sort in ["", " ", "both"] {
        assert_refused(
            &format!("list_changes(sort {sort:?})"),
            c.changelog.list_changes(ListChangelogChangesOptions {
                sort: Some(sort.into()),
                ..Default::default()
            }),
        )
        .await;
    }
    assert_eq!(http.requests.load(Ordering::SeqCst), 0, "nothing was sent");
    assert_sent(
        "list_changes(sort None)",
        &http,
        c.changelog
            .list_changes(ListChangelogChangesOptions::default()),
    )
    .await;
}

/// An order cancel's side narrows it only when it names a side: a supplied
/// empty, blank or unknown side is refused with `ERROR_CODE_INVALID_SIDE`,
/// never read as both sides.
#[tokio::test]
async fn cancel_all_refuses_a_side_that_names_no_side() {
    let http = server().await;
    let c = client(&http);
    for side in ["", " ", "both", "0"] {
        assert_coded(
            &format!("cancel_all_with(side {side:?})"),
            "ERROR_CODE_INVALID_SIDE",
            c.orders.cancel_all_with(CancelAllOpts {
                side: Some(side.into()),
                dry_run: true,
                ..Default::default()
            }),
        )
        .await;
        assert_coded(
            &format!("cancel_all_after_with(side {side:?})"),
            "ERROR_CODE_INVALID_SIDE",
            c.orders.cancel_all_after_with(CancelAllAfterOpts {
                timeout_sec: 15,
                side: Some(side.into()),
                ..Default::default()
            }),
        )
        .await;
    }
    assert_eq!(http.requests.load(Ordering::SeqCst), 0, "nothing was sent");
}
