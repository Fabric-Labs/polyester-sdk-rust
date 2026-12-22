//! Thin helpers around Connect unary calls.

use crate::errors::{Error, Result};
use crate::transport::Factory;
use buffa::Message;
use connectrpc::client::{CallOptions, UnaryResponse};
use connectrpc::{ConnectError, ErrorCode};
use serde::Serialize;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

/// A call whose JSON response decoding reads an enum value this SDK does not
/// know as unset (a repeated enum drops it) instead of rejecting the whole
/// response, as protojson's `DiscardUnknown` does. Binary responses keep
/// their unknown numbers either way.
///
/// The decode runs while the call is polled, and buffa scopes its JSON parse
/// options to the current thread, so they are set around every poll.
struct TolerantJson<F> {
    inner: Pin<Box<F>>,
}

impl<F: Future> Future for TolerantJson<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let opts = buffa::json::JsonParseOptions::new().ignore_unknown_enum_values(true);
        let inner = self.inner.as_mut();
        buffa::json::with_json_parse_options(&opts, || inner.poll(cx))
    }
}

fn tolerant_json<F: Future>(call: F) -> TolerantJson<F> {
    TolerantJson {
        inner: Box::pin(call),
    }
}

/// [`await_public`], keeping the [`ConnectError`] (its code, message and
/// response headers) for a caller that classifies it itself.
pub(crate) async fn await_public_connect<R>(
    call: impl Future<Output = std::result::Result<UnaryResponse<R>, ConnectError>>,
) -> std::result::Result<UnaryResponse<R>, ConnectError> {
    tolerant_json(call).await
}

#[inline]
pub async fn await_public<R>(
    call: impl Future<Output = std::result::Result<UnaryResponse<R>, ConnectError>>,
) -> Result<UnaryResponse<R>> {
    tolerant_json(call).await.map_err(Factory::map_error)
}

#[inline]
pub async fn await_auth<M, R, Fut>(
    factory: &Factory,
    procedure: &str,
    request: M,
    call: impl FnOnce(M, CallOptions) -> Fut,
) -> Result<UnaryResponse<R>>
where
    M: Message + Serialize,
    Fut: Future<Output = std::result::Result<UnaryResponse<R>, ConnectError>>,
{
    let opts = factory.sign_options_async(procedure, &request).await?;
    tolerant_json(call(request, opts))
        .await
        .map_err(|err| Factory::map_error(err).for_procedure(procedure))
}

/// Backoff for a side-effect-free read the server may answer with a
/// retryable `unavailable` while it catches up with recent activity.
#[derive(Debug, Clone, Copy)]
pub(crate) struct UnavailableRetry {
    pub first_delay: Duration,
    pub max_delay: Duration,
    /// No retry starts once the next delay would end past this budget,
    /// counted from the first attempt.
    pub budget: Duration,
}

/// Trigger reads (`GetTrigger`, `ListTriggers`): 25 ms, doubling, capped at
/// 500 ms, giving up after about 2 s.
pub(crate) const TRIGGER_READ_RETRY: UnavailableRetry = UnavailableRetry {
    first_delay: Duration::from_millis(25),
    max_delay: Duration::from_millis(500),
    budget: Duration::from_secs(2),
};

/// The order list read (`GetOrderList`), which the contract says to retry
/// on `unavailable` while history catches up: the trigger reads' backoff.
pub(crate) const ORDER_LIST_READ_RETRY: UnavailableRetry = TRIGGER_READ_RETRY;

/// A trades read back from a known trade (`GetTrades` with
/// `through_trade_id`), which the contract says to retry with backoff while
/// that trade is newer than the trades available: the trigger reads' backoff.
pub(crate) const TRADES_THROUGH_READ_RETRY: UnavailableRetry = TRIGGER_READ_RETRY;

impl UnavailableRetry {
    pub(crate) fn next_delay(&self, delay: Duration) -> Duration {
        delay.saturating_mul(2).min(self.max_delay)
    }
}

/// Sign and send one authenticated call. The outer error is a local signing
/// failure; the inner result is the server's answer, unmapped, so a caller
/// can decide on its Connect code.
pub(crate) async fn try_auth<M, R, Fut>(
    factory: &Factory,
    procedure: &str,
    request: M,
    call: impl FnOnce(M, CallOptions) -> Fut,
) -> Result<std::result::Result<UnaryResponse<R>, ConnectError>>
where
    M: Message + Serialize,
    Fut: Future<Output = std::result::Result<UnaryResponse<R>, ConnectError>>,
{
    let opts = factory.sign_options_async(procedure, &request).await?;
    Ok(tolerant_json(call(request, opts)).await)
}

/// Whether a read may retry, by what the error means and not only its code: a
/// typed refusal at HTTP 503, such as `ACCOUNT_ROUTING_INVALID`, is final.
/// Authentication that was briefly unavailable (`AUTH_TEMPORARILY_UNAVAILABLE`,
/// over REST or ConnectRPC) refused the read before it ran, so it is retried.
fn is_real_unavailability(err: &ConnectError) -> bool {
    if !matches!(
        err.code,
        ErrorCode::Unavailable | ErrorCode::DeadlineExceeded
    ) {
        return false;
    }
    let mapped = Factory::map_error(err.clone());
    mapped.mutation_outcome_unknown()
        || mapped.auth_code()
            == Some(crate::proto::auth::v1::AuthErrorCode::AUTH_TEMPORARILY_UNAVAILABLE)
        || !matches!(mapped, Error::Api { .. } | Error::RateLimit { .. })
}

/// How long a retry of a safe read waits after `err`: `fallback`, or the
/// delay the answer asked for with `Retry-After` when that is longer. Every
/// retry loop reads the delay here, from the one place the SDK keeps it:
/// [`Error::retry_after`] of the mapped error.
pub(crate) fn retry_wait(err: &ConnectError, fallback: Duration) -> Duration {
    match Factory::map_error(err.clone()).retry_after() {
        Some(seconds) => super::retry_clock::retry_after_wait(seconds).max(fallback),
        None => fallback,
    }
}

/// [`await_public`] for a read without side effects: Connect `unavailable`
/// or deadlines are retried with the same request under `policy`, as
/// [`await_auth_retrying_unavailable`] retries a signed one.
pub(crate) async fn await_public_retrying_unavailable<M, R, Fut>(
    request: M,
    policy: UnavailableRetry,
    call: impl Fn(M) -> Fut,
) -> Result<UnaryResponse<R>>
where
    M: Clone,
    Fut: Future<Output = std::result::Result<UnaryResponse<R>, ConnectError>>,
{
    let start = super::retry_clock::start();
    let mut delay = policy.first_delay;
    loop {
        match await_public_connect(call(request.clone())).await {
            Ok(resp) => return Ok(resp),
            Err(err) if is_real_unavailability(&err) => {
                let wait = retry_wait(&err, delay);
                if start.elapsed() + wait > policy.budget {
                    return Err(Factory::map_error(err));
                }
                super::retry_clock::sleep(wait).await;
                delay = policy.next_delay(delay);
            }
            Err(err) => return Err(Factory::map_error(err)),
        }
    }
}

/// [`await_auth`] for a read without side effects: Connect `unavailable` or deadlines
/// are retried with the same request, signed again, under
/// `policy`. Other errors, and `unavailable` once the budget is spent,
/// return as usual.
pub(crate) async fn await_auth_retrying_unavailable<M, R, Fut>(
    factory: &Factory,
    procedure: &str,
    request: M,
    policy: UnavailableRetry,
    call: impl Fn(M, CallOptions) -> Fut,
) -> Result<UnaryResponse<R>>
where
    M: Message + Serialize + Clone,
    Fut: Future<Output = std::result::Result<UnaryResponse<R>, ConnectError>>,
{
    let start = super::retry_clock::start();
    let mut delay = policy.first_delay;
    loop {
        match try_auth(factory, procedure, request.clone(), &call).await? {
            Ok(resp) => return Ok(resp),
            Err(err) if is_real_unavailability(&err) => {
                // Never sooner than the Retry-After the answer asked for, and
                // not at all when that would end past the budget.
                let wait = retry_wait(&err, delay);
                if start.elapsed() + wait > policy.budget {
                    return Err(Factory::map_error(err).for_procedure(procedure));
                }
                super::retry_clock::sleep(wait).await;
                delay = policy.next_delay(delay);
            }
            Err(err) => return Err(Factory::map_error(err).for_procedure(procedure)),
        }
    }
}
