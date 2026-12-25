//! SDK error types (parity with Go/Python).

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use buffa::{Enumeration, Message};
use connectrpc::{ConnectError, ErrorCode, ErrorDetail};
use std::time::{Duration, SystemTime};
use thiserror::Error;

use crate::models::{OrderFieldViolation, RateLimitDetail};
#[cfg(feature = "ai")]
use crate::proto::ai::v1::{ErrorCode as AiErrorCode, ErrorDetail as AiErrorDetail};
#[cfg(feature = "alerts")]
use crate::proto::alerts::v1::{ErrorCode as AlertErrorCode, ErrorDetail as AlertErrorDetail};
use crate::proto::auth::v1::{AuthErrorCode, AuthErrorDetail, ProfileErrorDetail};
#[cfg(feature = "withdraw")]
use crate::proto::chain::withdraw::v1::{
    ErrorCode as WithdrawErrorCode, ErrorDetail as WithdrawErrorDetail,
};
#[cfg(feature = "claims")]
use crate::proto::claims::v1::{ErrorCode as ClaimErrorCode, ErrorDetail as ClaimErrorDetail};
use crate::proto::ledger::read::v1::{
    ErrorCode as LedgerErrorCode, ErrorDetail as LedgerErrorDetail,
};
#[cfg(feature = "lending")]
use crate::proto::lending::v1::ErrorDetail as LendingErrorDetail;
use crate::proto::marketdata::v1::{
    ErrorCode as MarketDataErrorCode, ErrorDetail as MarketDataErrorDetail,
};
#[cfg(feature = "marketoverview")]
use crate::proto::marketoverview::v1::{
    ErrorCode as MarketOverviewErrorCode, ErrorDetail as MarketOverviewErrorDetail,
};
#[cfg(feature = "notifications")]
use crate::proto::notifications::v1::{
    ErrorCode as NotificationErrorCode, ErrorDetail as NotificationErrorDetail,
};
#[cfg(feature = "orderbook")]
use crate::proto::orderbook::v1::{
    ErrorCode as OrderBookErrorCode, ErrorDetail as OrderBookErrorDetail,
};
use crate::proto::orders::v1::{ErrorCode as OrderErrorCode, ErrorDetail as OrderErrorDetail};
use crate::proto::polyester::api::v1::{RequestErrorCode, RequestErrorDetail};
use crate::proto::polyester::ratelimit::v1::{
    FailureReason, RateLimitDetail as ProtoRateLimitDetail,
};
#[cfg(feature = "strategies")]
use crate::proto::strategies::v1::{
    ErrorCode as StrategiesErrorCode, ErrorDetail as StrategiesErrorDetail,
};
#[cfg(feature = "swap")]
use crate::proto::swap::v1::{ErrorCode as SwapErrorCode, ErrorDetail as SwapErrorDetail};
#[cfg(feature = "transfers")]
use crate::proto::transfer::v1::{
    DustNotEligibleDetail, ErrorCode as TransferErrorCode, ErrorDetail as TransferErrorDetail,
};
use crate::user_agent::{cloudflare_1010_message, is_cloudflare_browser_ban};

fn catalog_hydration_message(failure: &Error) -> String {
    let message = failure.to_string();
    if message.starts_with("catalog hydration failed") {
        message
    } else {
        format!("catalog hydration failed: {message}")
    }
}

/// Why a catalog the client loads when it is created could not be loaded;
/// see [`Error::CatalogLoad`].
#[derive(Debug, Clone)]
pub struct CatalogLoadFailure {
    /// `"spot"` or `"funding"`.
    pub catalog: &'static str,
    /// The Connect procedure, such as
    /// `chain.zipper.v1.ZipperService/GetDepositWithdrawConfig`.
    pub operation: &'static str,
    /// `"timeout"`, `"connection_closed"`, `"connect_failed"`,
    /// `"unavailable"`, `"invalid"` (the response did not validate) or
    /// `"error"`.
    pub failure: &'static str,
    /// How many times the catalog was read.
    pub attempts: u32,
    /// How long the reads took.
    pub elapsed: Duration,
    /// The edge's reference of the last failed response (its `cf-ray`
    /// header), when one arrived.
    pub response_ref: Option<String>,
    /// The last failure.
    pub source: Error,
}

impl CatalogLoadFailure {
    fn catalog_name(&self) -> &'static str {
        if self.catalog == "spot" {
            "spot config"
        } else {
            "funding config"
        }
    }
}

impl std::fmt::Display for CatalogLoadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cause = crate::transport::redact_text(&self.source.to_string());
        if self.failure == "invalid" {
            return write!(
                f,
                "catalog hydration failed: {} ({}) is invalid: {cause}",
                self.catalog_name(),
                self.operation
            );
        }
        let words = match self.failure {
            "timeout" => "timed out",
            "connection_closed" => "connection closed",
            "connect_failed" => "could not connect",
            "unavailable" => "server unavailable",
            _ => "request failed",
        };
        let noun = if self.attempts == 1 {
            "attempt"
        } else {
            "attempts"
        };
        write!(
            f,
            "catalog hydration failed: {} ({}) {words} after {} {noun} in {:.1}s",
            self.catalog_name(),
            self.operation,
            self.attempts,
            self.elapsed.as_secs_f64()
        )?;
        if let Some(reference) = &self.response_ref {
            write!(f, "; response ref {reference}")?;
        }
        write!(f, ": {cause}")
    }
}

impl std::error::Error for CatalogLoadFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Root result alias for the SDK.
pub type Result<T> = std::result::Result<T, Error>;

/// The HTTP answer an error came from: its status and the delay it asked for
/// with `Retry-After` (or `Retry-After-Ms`), in seconds. `Retry-After` is
/// read in both forms RFC 9110 allows: delta-seconds, or an HTTP-date, whose
/// delay is the time left until that date, measured when the SDK reads the
/// answer, and zero once the date has passed. A date is read last, after
/// `Retry-After-Ms` and `grpc-retry-pushback-ms`, as it depends on the
/// client's clock. A missing or unreadable `Retry-After` falls back to those
/// headers, and gives no delay without them. Every
/// [`Error`](enum@Error) variant that can come from an answer carries it,
/// captured once where the SDK maps the answer; an error with no answer
/// behind it, such as a refused connection or a check made before sending,
/// carries none.
#[derive(Debug, Clone, PartialEq)]
pub struct AnswerMeta {
    /// The answer's HTTP status.
    pub status: u16,
    /// The delay in seconds the answer asked for, when it named one.
    pub retry_after: Option<f64>,
}

/// Whether a JSON-RPC error answer's `code` proves the call to `method` was
/// refused: a JSON-RPC 2.0 request error (parse error, invalid request, method
/// not found, invalid params) for any method, or an ERC-7769 rejection for
/// `eth_sendUserOperation`, the method that defines those codes. Any other code
/// proves nothing about the call's outcome.
pub(crate) fn is_jsonrpc_refusal_code(method: &str, code: i64) -> bool {
    matches!(code, -32700 | -32600 | -32601 | -32602)
        || (method == "eth_sendUserOperation" && matches!(code, -32505..=-32500 | -32507 | -32508))
}

fn stop_all_incomplete_message(result: &crate::models::StopAllTradingResult) -> String {
    let orders = &result.orders;
    if orders.status != "submitted" {
        format!(
            "stop all trading was answered {}, not submitted, and canceled nothing; call it again",
            orders.status
        )
    } else {
        format!(
            "stop all trading could not submit {} matched orders for cancellation, which may still be open; call it again",
            orders.failed_cancels
        )
    }
}

/// Polyester SDK error.
#[derive(Debug, Clone, Error)]
pub enum Error {
    #[error("{message}")]
    Auth {
        message: String,
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
    },
    /// The credentials were accepted, but the operation is not allowed: a
    /// REST 403 problem with a contract code such as
    /// `SUBACCOUNT_READ_FORBIDDEN` or `QUICKSWAP_NOT_PERMITTED`, or a refused
    /// realtime token. `code` is the code as sent, `endpoint` the request
    /// path or URL and `context` what was refused. Not retryable: the same
    /// request is refused until the account, sub-account or key policy allows
    /// it. A refused credential is [`Error::ApiKeyRejected`] instead.
    #[error("{context}: permission denied (HTTP {status}, code {code}): {message} [{endpoint}]")]
    PermissionDenied {
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
        message: String,
        status: u16,
        code: String,
        context: String,
        endpoint: String,
        problem: Option<Box<crate::problem::HttpProblem>>,
    },
    #[error("{0}")]
    Validation(String),
    /// A call that needs the catalogs found the client's construction-time
    /// catalog hydration failed, instead of refusing the symbol. The boxed
    /// error is that failure, the one [`crate::Client::wait_for_catalogs`]
    /// returns and [`crate::Client::catalogs_last_error`] holds. Repeating the
    /// call does not help until `wait_for_catalogs` or `hydrate_catalogs`
    /// hydrates the catalogs again.
    #[error("{}", catalog_hydration_message(.0))]
    CatalogHydration(Box<Error>),
    /// A catalog the client loads when it is created could not be loaded:
    /// [`crate::Client::wait_for_catalogs`] returns it for the spot config,
    /// [`crate::Client::wait_for_funding_catalog`] for the funding
    /// (deposit/withdraw) config, and a call that needs that catalog returns
    /// it inside [`Error::CatalogHydration`]. It names the catalog, the
    /// operation, the kind of failure and the response reference, and keeps
    /// the last failure as its [`std::error::Error::source`].
    #[error(transparent)]
    CatalogLoad(Box<CatalogLoadFailure>),
    /// A network or deadline failure: a call that got no complete HTTP
    /// answer, such as a connection refused or reset, a request dropped
    /// without an answer or a success answer whose body was cut short, or a
    /// call whose deadline passed. The request may or may not have reached
    /// the server: not retryable, and its outcome is unknown.
    #[error("{message}")]
    Transport {
        message: String,
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
    },
    /// A JSON-RPC endpoint (the chain RPC, the bundler or the paymaster)
    /// answered a call with a well-formed error object, an integer code and a
    /// string message: `method` is the call, `code` and `message` the
    /// endpoint's own. Any other error object is an [`Error::Transport`].
    ///
    /// Only a code that proves the call was refused makes
    /// [`Self::mutation_outcome_unknown`] false: a JSON-RPC 2.0 request error
    /// (`-32700`, `-32600`, `-32601`, `-32602`) for any method, or, for
    /// `eth_sendUserOperation` only, an ERC-7769 rejection (`-32500` to
    /// `-32505`, `-32507`, `-32508`). Any other code, such as an internal error
    /// (`-32603`), a server error (`-32000` to `-32099`), an application code,
    /// or an ERC-7769 code answered to another method, proves nothing, and its
    /// outcome is unknown; [`crate::chain::PolyesterSmartAccount::send_calls`]
    /// returns it as [`Error::UserOperationOutcomeUnknown`]. Not retryable.
    #[error("jsonrpc {method}: {message} (code {code})")]
    JsonRpc {
        method: String,
        code: i64,
        message: String,
    },
    /// A UserOperation was handed to the bundler, but its outcome is unknown:
    /// [`crate::chain::PolyesterSmartAccount::send_calls`] returns it for any
    /// failure once `eth_sendUserOperation` was attempted (a transport error,
    /// a timeout or an HTTP error on the send, or a receipt wait that did not
    /// end with a receipt). The bundler may hold the operation, and it may
    /// still execute. [`Self::mutation_outcome_unknown`] is true and
    /// [`Self::is_retryable`] false; [`Self::answer`] reads the failed answer,
    /// if any, and `source` is the failure.
    ///
    /// Recover with
    /// [`crate::chain::PolyesterSmartAccount::wait_for_receipt`] on
    /// `user_operation_hash`. Never call `send_calls` again for the same
    /// calls: that signs a second operation, which executes too.
    #[error(
        "UserOperation {user_operation_hash} outcome unknown: {source}; wait for its receipt instead of sending it again"
    )]
    UserOperationOutcomeUnknown {
        user_operation_hash: String,
        source: Box<Error>,
    },
    /// A successful RPC returned a payload that violates the documented
    /// response contract.
    ///
    /// This is not retryable: repeating a mutation blindly can duplicate work.
    /// Because the server may already have accepted the mutation, callers must
    /// reconcile when [`Self::mutation_outcome_unknown`] returns true.
    #[error("{context}: response contract violation: {message}")]
    ResponseContract { context: String, message: String },
    /// [`crate::Client::stop_all_trading`]'s cancel-all was accepted but did
    /// not cancel every matched order: `failed_cancels` of them could not be
    /// submitted for cancellation and may still be open, or the answer's
    /// `status` was not `submitted` (a `dry_run` canceled nothing). `result`
    /// is the stop's result. The outcome is known, so
    /// [`Self::mutation_outcome_unknown`] is false. Call `stop_all_trading`
    /// again: each call cancels fresh, so a second call covers the orders this
    /// one left.
    #[error("{}", stop_all_incomplete_message(.result))]
    StopAllTradingIncomplete {
        result: Box<crate::models::StopAllTradingResult>,
    },
    #[error("{message}")]
    RateLimit {
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
        /// Structured service code, or None without a service detail.
        /// An orders detail without a code uses `ERROR_CODE_UNSPECIFIED`.
        /// Known order codes use the `ERROR_CODE_` prefix.
        code: Option<String>,
        message: String,
        retry_after: Option<f64>,
        /// Structured `polyester.ratelimit.v1.RateLimitDetail` when attached:
        /// ConnectRPC details, an in-band order rejection, or the
        /// `rateLimit` object of a REST `RATE_LIMIT_EXCEEDED` problem, whose
        /// fields are all optional. The gateway's own refusal names only
        /// `reason` and `scope` (`CLIENT_IP`, no `operation_id`); a service's
        /// also names the operation, the policy class and the remaining quota.
        /// `retry_after` prefers its `retry_after_ms`, then the `Retry-After`
        /// header, and is `None` when the server gave no hint, as for a
        /// refusal of too many concurrent requests: back off on your own
        /// schedule then.
        /// Boxed so `Error` stays small enough for Clippy's `result_large_err`.
        detail: Option<Box<RateLimitDetail>>,
        /// With `ERROR_CODE_LADDER_LEVEL_REJECTED`: the code the refused
        /// ladder order would return as a single order, such as
        /// `ERROR_CODE_RATE_LIMIT_EXCEEDED`; `None` otherwise. Read it with
        /// [`Error::cause_code`].
        cause_code: Option<String>,
        /// With `ERROR_CODE_LADDER_LEVEL_REJECTED`: the refused order's
        /// zero-based index among the ladder's orders (`Some(0)` is the
        /// first); `None` otherwise. Read it with [`Error::level_index`].
        level_index: Option<u32>,
    },
    /// A server-side failure, or an HTTP error answer that can't prove a
    /// refusal: a 5xx, or a 4xx other than 401 and 403 with no code (a gateway or an
    /// edge can send those too), and the generic codes
    /// [`Error::mutation_outcome_unknown`] lists. Its outcome is unknown.
    /// `code` keeps the answer's code (a service detail's code, a generic
    /// code such as a 503's `ERROR_CODE_UPSTREAM_ERROR`, named as the
    /// service's ConnectRPC detail names it, or a code kept for diagnosis
    /// only), `status` the HTTP status when known, and `retry_after`
    /// the delay in seconds a temporary failure's `Retry-After` (or
    /// `Retry-After-Ms`) asked for, on an HTTP 503 or 502 answer or a
    /// ConnectRPC `unavailable` one. The SDK's own retries of safe reads wait
    /// at least that long.
    #[error("{message}")]
    Server {
        message: String,
        code: Option<String>,
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
    },
    /// A typed refusal whose own contract status is `unavailable`, answered
    /// as ConnectRPC `unavailable` or as a REST 503 problem of the service
    /// that defines the code: the request changed nothing. Retryable after
    /// backoff ([`Error::is_retryable`] lists the codes);
    /// [`Error::mutation_outcome_unknown`] is false. `code` is the code as the
    /// service's ConnectRPC detail names it, such as
    /// `ERROR_CODE_PAIR_BACKLOGGED` or `ERROR_CODE_FEE_SCHEDULE_UNAVAILABLE`.
    #[error("{message}")]
    AdmissionUnavailable {
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
        message: String,
        code: String,
        problem: Option<Box<crate::problem::HttpProblem>>,
    },
    /// An HTTP 504 without a recognised mutation outcome code, whatever code
    /// its body names: a retryable rate-limit, admission or authentication
    /// code at 504 does not prove the request was refused. The write may have
    /// applied; reconcile before retrying. Safe reads may retry. `code` keeps
    /// the body's code, and `retry_after` the delay a `Retry-After` asked
    /// for, when sent. A ConnectRPC 504 whose typed detail names a code of the
    /// called service keeps it in `code`.
    #[error("{message}")]
    GatewayTimeout {
        message: String,
        code: Option<String>,
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
        problem: Option<Box<crate::problem::HttpProblem>>,
    },
    #[error("{message}")]
    Api {
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
        message: String,
        code: String,
        metadata: Vec<(String, String)>,
        /// The request fields to fix, from `orders.v1.ErrorDetail.violations`,
        /// with ConnectRPC field paths such as `order.base_qty_scaled` or
        /// `order.attached_risk.trailing_stop.limit_price_ticks`. Empty when
        /// the refusal names no field. Branch on `code`, then on
        /// `field_path`; `rule_id` is advisory, as the server names some
        /// mistakes with one rule on create and another on other calls.
        violations: Vec<OrderFieldViolation>,
    },
    #[error(
        "RPC not exposed on this API host{procedure}. The procedure may be unimplemented on \
         devnet or disabled in this environment."
    )]
    RouteNotFound {
        procedure: String,
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
    },
    /// The server does not implement this call or feature: Connect
    /// `unimplemented`, or a contract code at HTTP 501. A bare HTTP 404 is
    /// [`Error::RouteNotFound`] instead. Not retryable.
    #[error("not implemented: {message}")]
    NotImplemented {
        message: String,
        /// The service's code, such as
        /// `ERROR_CODE_ATTACHED_RISK_NOT_SUPPORTED`; `None` when the answer
        /// named none.
        code: Option<String>,
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
    },
    /// The API-key request timestamp is outside the server's allowed skew
    /// window (`TIMESTAMP_SKEW`), usually because the local clock is off.
    ///
    /// Retryable: the API gateway rejected the request before any service
    /// saw it, and a retry signs it again with a fresh timestamp. If it
    /// persists, fix the local clock. For large bursts, bound concurrency so
    /// requests do not wait locally past the skew window.
    #[error(
        "API-key request timestamp is outside the allowed skew window (HTTP {status}); check the local clock"
    )]
    TimestampSkew {
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
        status: u16,
        problem: Option<Box<crate::problem::HttpProblem>>,
        /// The server time and the window the timestamp was checked
        /// against, as the refusal states it (ConnectRPC
        /// `AuthErrorDetail.timestamp_window`, REST `timestampWindow`);
        /// `None` when the refusal carries none or carries one this SDK
        /// cannot read. See [`Error::timestamp_window`].
        window: Option<TimestampWindow>,
    },
    /// An API-key request's credentials were refused, for example
    /// `SIGNATURE_INVALID`, `KEY_DISABLED` or `IP_NOT_ALLOWED`: by the API
    /// gateway before any service saw it, or by the service with an
    /// `auth.v1.AuthErrorDetail` (`AUTH_SIGNATURE_INVALID`, ...). `code` is
    /// the reason without the `AUTH_` prefix either way. Not retryable: fix
    /// the key, signature or allowlist. A refused session reads so too, with
    /// the code REST names: `AUTH_SESSION_ENDED` (sign in again) or
    /// `UNAUTHENTICATED`. [`Error::auth_error_code`] returns `code`,
    /// [`Error::auth_code`] the typed reason.
    #[error("API-key request rejected (HTTP {status}, code {code})")]
    ApiKeyRejected {
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
        status: u16,
        code: String,
        problem: Option<Box<crate::problem::HttpProblem>>,
    },
    /// The method accepts only an interactive session token, and the request
    /// carried an account API key (or a session token that carries one):
    /// `AUTH_SESSION_KIND_NOT_ALLOWED`, HTTP 403. Every session-only method
    /// answers it the same way, for example a wallet trading withdraw, the
    /// auto-withdraw rule writes and the portfolio equity reads. Not
    /// retryable: call the method with a session token.
    #[error("{message}")]
    SessionRequired {
        /// The HTTP answer behind the error, when there was one: its status
        /// and the delay it asked for. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
        message: String,
        problem: Option<Box<crate::problem::HttpProblem>>,
    },
    /// A request signed with the API key was answered with an HTTP redirect,
    /// which the SDK never follows: following it would send the signed
    /// request, its signature, key ID and timestamp included, to the redirect
    /// target. Asking again gets the same redirect, so it is not retryable:
    /// point the API URL at the API's own origin. A realtime token request
    /// returns it, and it ends the subscription that asked for the token.
    #[error("{context}: HTTP {status}: redirect not followed")]
    RedirectRefused {
        /// What the request was for, such as a realtime subscription token.
        context: String,
        /// The redirect's HTTP status.
        status: u16,
        /// The redirect answer: its status and the delay it asked for. See
        /// [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
    },
    #[error("{message}")]
    Realtime {
        message: String,
        /// The HTTP answer behind the error, when there was one: a realtime
        /// token or subscription answer. See [`Error::answer`].
        answer: Option<Box<AnswerMeta>>,
    },
    #[cfg(feature = "marketdata")]
    /// The binary market-data stream refused a message: one of another
    /// schema, one whose layout or values break the protocol, or a depth
    /// update its book could not apply.
    #[error(transparent)]
    MarketStream(crate::marketstream::StreamError),
    #[cfg(feature = "tradews")]
    /// The trading WebSocket refused a command, lost its answer, refused to
    /// send it, or refused the connection. An unknown outcome
    /// ([`crate::tradews::TradeError::OutcomeUnknown`], or a refusal whose code
    /// ends in `_OUTCOME_UNKNOWN`) makes [`Self::mutation_outcome_unknown`]
    /// true.
    #[error(transparent)]
    TradeSession(crate::tradews::TradeError),
    /// Realtime subscription queue was full; the subscription fails instead of
    /// silently dropping updates.
    ///
    /// `cause` is the failure the subscription was waiting to recover from
    /// when its buffer filled, if any: a snapshot refresh's refusal whose
    /// `Retry-After` it was waiting for before its retry. It is the error's
    /// [`std::error::Error::source`], the message ends with it, and
    /// [`Error::answer`] and [`Error::retry_after`] report it. The overflow
    /// itself is never retryable, whatever its cause: the subscription is
    /// closed, so create it again.
    #[error(
        "{message}{}",
        .cause.as_ref().map(|cause| format!(": {cause}")).unwrap_or_default()
    )]
    QueueOverflow {
        message: String,
        #[source]
        cause: Option<Box<Error>>,
    },
    /// Realtime setup did not complete within its deadline: the server kept the
    /// connection alive, or stayed silent, without confirming the subscription.
    #[error("realtime setup of {channel:?} did not complete within {deadline:?}")]
    RealtimeSetupTimeout { channel: String, deadline: Duration },
    /// The server ended a realtime subscription and the SDK stopped. Queued
    /// messages stay readable; `reason` says why it did not resume.
    #[error(
        "server ended realtime subscription to {channel:?} (code {code}: {server_reason}): {reason}{}",
        .cause.as_ref().map(|cause| format!(": {cause}")).unwrap_or_default()
    )]
    SubscriptionEnded {
        channel: String,
        /// The server's unsubscribe code.
        code: u32,
        /// The server's unsubscribe text.
        server_reason: String,
        reason: SubscriptionEndReason,
        /// The refusal or last failure behind `reason`, if any.
        cause: Option<Box<Error>>,
    },
}

/// Why a subscription the server ended did not resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionEndReason {
    /// No sub-account's access governs the channel, or automatic reconnection
    /// is off. Subscribe again if the channel should still be live.
    NotResubscribable,
    /// A sub-account update on this client said `removed` true.
    AccessRemoved,
    /// `ListSubaccounts` no longer lists the sub-account with a role.
    NotListed,
    /// `ListSubaccounts` refused this API key; `cause` holds the refusal.
    ListRefused,
    /// A fresh subscribe token was refused; `cause` holds the refusal.
    TokenRefused,
    /// Bounded attempts to subscribe again did not hold.
    RetriesExhausted,
}

impl std::fmt::Display for SubscriptionEndReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotResubscribable => "not_resubscribable",
            Self::AccessRemoved => "access_removed",
            Self::NotListed => "not_listed",
            Self::ListRefused => "list_refused",
            Self::TokenRefused => "token_refused",
            Self::RetriesExhausted => "retries_exhausted",
        })
    }
}

/// Stable auth.v1.AuthErrorDetail codes used for MFA control flow.
/// Prefer these over ConnectError message text.
pub mod auth_codes {
    /// The X/Twitter or Discord account was unlinked from another Polyester
    /// account less than 30 days ago (HTTP 412). Not retryable before
    /// [`super::Error::retry_at`].
    pub const SOCIAL_ACCOUNT_COOLDOWN: &str = "AUTH_SOCIAL_ACCOUNT_COOLDOWN";
    /// The account changed or unlinked that provider's account less than 30
    /// days ago: one change per provider every 30 days (HTTP 412). Not
    /// retryable before [`super::Error::retry_at`].
    pub const SOCIAL_CHANGE_LIMIT_REACHED: &str = "AUTH_SOCIAL_CHANGE_LIMIT_REACHED";
    pub const MFA_NOT_ENROLLED: &str = "AUTH_MFA_NOT_ENROLLED";
    pub const STEP_UP_REQUIRED: &str = "AUTH_STEP_UP_REQUIRED";
    pub const MFA_ELEVATION_REQUIRED: &str = "AUTH_MFA_ELEVATION_REQUIRED";
    pub const MFA_LAST_FACTOR_REQUIRED: &str = "AUTH_MFA_LAST_FACTOR_REQUIRED";
    pub const INTERNAL_ERROR: &str = "AUTH_INTERNAL_ERROR";
    /// The account request changed nothing; send the same request again.
    pub const TEMPORARILY_UNAVAILABLE: &str = "AUTH_TEMPORARILY_UNAVAILABLE";
    /// The member call targeted the sub-account's owner: an owner cannot be
    /// invited to its own sub-account, and its role can be neither changed
    /// nor removed. The request changed nothing; see
    /// [`super::Error::is_subaccount_owner_role_locked`].
    pub const SUBACCOUNT_OWNER_ROLE_LOCKED: &str = "AUTH_SUBACCOUNT_OWNER_ROLE_LOCKED";
    /// API-gateway rejection of an API-key request whose timestamp is outside
    /// the allowed skew window; see [`super::Error::TimestampSkew`]. A
    /// service answers the same reason as `AUTH_TIMESTAMP_SKEW`, which maps
    /// to the same error.
    pub const TIMESTAMP_SKEW: &str = "TIMESTAMP_SKEW";
    /// A request with no credentials, or with a missing, malformed or expired
    /// session token. REST answers it as `UNAUTHENTICATED`.
    pub const AUTHENTICATION_REQUIRED: &str = "AUTH_AUTHENTICATION_REQUIRED";
    /// A session-only method called with an account API key; see
    /// [`super::Error::SessionRequired`].
    pub const SESSION_KIND_NOT_ALLOWED: &str = "AUTH_SESSION_KIND_NOT_ALLOWED";
    /// The interactive session has ended: it was signed out or ended from
    /// another session (HTTP 401). Terminal: sign in again. Over REST and
    /// ConnectRPC alike an [`super::Error::ApiKeyRejected`] with this code.
    pub const SESSION_ENDED: &str = "AUTH_SESSION_ENDED";
    /// A strategy bot manages the key, policy or sub-account the call would
    /// change (HTTP 412). Stop the bot, or disable its sub-account, instead.
    pub const STRATEGY_BOT_MANAGED: &str = "AUTH_STRATEGY_BOT_MANAGED";
    /// The sub-account was a strategy bot's and the bot's access has ended
    /// (HTTP 412): it takes no API key scoped to it, from `create_api_key` or
    /// `set_assistant_keys`, and nothing was created. Final for the request;
    /// act with a main-account key instead. While a bot still holds the
    /// sub-account the answer is [`STRATEGY_BOT_MANAGED`].
    pub const STRATEGY_BOT_SUBACCOUNT_KEY_REFUSED: &str =
        "AUTH_STRATEGY_BOT_SUBACCOUNT_KEY_REFUSED";
    /// A policy or key change only the main account's owner may make
    /// (permission denied, HTTP 403): a grant of `TRADE_MARGIN`, which only
    /// the owner gives and only to a standard API key, never an assistant
    /// or admin key, or a copy of a policy's actions to another policy or
    /// key by a caller that is not the owner or to a key that is not a
    /// standard key. Nothing changed. Final for the request: the same caller
    /// is refused the same way, so have the owner make the change.
    pub const OWNER_GRANT_REQUIRED: &str = "AUTH_OWNER_GRANT_REQUIRED";
    /// The sub-account cannot hold a strategy bot (HTTP 412); only the
    /// deploy flow meets it.
    pub const STRATEGY_BOT_SUBACCOUNT_INELIGIBLE: &str = "AUTH_STRATEGY_BOT_SUBACCOUNT_INELIGIBLE";
    /// Another strategy bot access change is in progress (HTTP 409); only the
    /// deploy flow meets it.
    pub const STRATEGY_BOT_OPERATION_CONFLICT: &str = "AUTH_STRATEGY_BOT_OPERATION_CONFLICT";
    /// The API key signature does not verify, or the key is unknown.
    pub const SIGNATURE_INVALID: &str = "AUTH_SIGNATURE_INVALID";
    /// The timestamp or signature header is missing.
    pub const MISSING_HEADERS: &str = "AUTH_MISSING_HEADERS";
    /// The API key has expired.
    pub const KEY_EXPIRED: &str = "AUTH_KEY_EXPIRED";
    /// The API key is disabled or revoked.
    pub const KEY_DISABLED: &str = "AUTH_KEY_DISABLED";
    /// The key's IP allowlist does not include the request's source address.
    pub const IP_NOT_ALLOWED: &str = "AUTH_IP_NOT_ALLOWED";
    /// The API does not accept API keys.
    pub const API_KEY_NOT_ACCEPTED: &str = "AUTH_API_KEY_NOT_ACCEPTED";
    /// The `X-API-RECV-WINDOW` header is not one whole number of milliseconds
    /// from 1 to 60000, is empty, or is repeated (REST `RECV_WINDOW_INVALID`,
    /// HTTP 401; ConnectRPC `unauthenticated`). An
    /// [`super::Error::ApiKeyRejected`]: the request was not processed and
    /// the same header is refused again, so fix `Config::recv_window_ms`. See
    /// [`super::Error::is_recv_window_invalid`].
    pub const RECV_WINDOW_INVALID: &str = "AUTH_RECV_WINDOW_INVALID";
    /// The API key, or its account, holds its full share of the record that
    /// keeps signed requests from being replayed until their receive windows
    /// end (REST `REPLAY_CAPACITY_EXHAUSTED`, HTTP 429; ConnectRPC
    /// `resource_exhausted` with `auth.v1.AuthErrorDetail`). It is an
    /// [`super::Error::RateLimit`] with this code, not an authentication
    /// failure: the credentials are valid, the request was not processed, and
    /// the share frees as earlier windows end, so it is retryable. It carries
    /// no `Retry-After`: back off briefly and send again, which signs again
    /// with a fresh timestamp. A shorter `Config::recv_window_ms` makes room
    /// sooner. See
    /// [`super::Error::is_replay_capacity_exhausted`].
    pub const REPLAY_CAPACITY_EXHAUSTED: &str = "AUTH_REPLAY_CAPACITY_EXHAUSTED";
    /// The server already saw this exact signed login or request (REST
    /// `REPLAY_DETECTED`, HTTP 401): a final [`super::Error::ApiKeyRejected`],
    /// not retryable as is, since the first copy may have been applied. Each
    /// request this SDK signs gets its own timestamp, so it means one signed
    /// request was sent twice; read a mutation back before sending it again.
    /// Signed trading and market-data WebSocket upgrades also carry a
    /// single-use login nonce; this SDK's private streams authenticate with
    /// realtime tokens over signed HTTP and send none.
    pub const REPLAY_DETECTED: &str = "AUTH_REPLAY_DETECTED";
    /// A valid signed wallet login named an account address no account uses,
    /// and the signing wallet is already linked to another account
    /// (ConnectRPC `already_exists`, REST 409). Wallets are not moved between
    /// accounts and nothing changed. Terminal: the same request is refused
    /// again. Log in with the account address the wallet already uses; see
    /// [`super::Error::is_wallet_already_linked`].
    pub const WALLET_ALREADY_LINKED: &str = "AUTH_WALLET_ALREADY_LINKED";
    /// The call accepts an API key only when it is an admin key, and the key
    /// that signed it is not one (HTTP 403). Final.
    pub const ADMIN_KEY_REQUIRED: &str = "AUTH_ADMIN_KEY_REQUIRED";
    /// An API key tried to create, promote or change an admin key, or attach
    /// an admin permission (`MANAGE_*`); only the main account's owner may,
    /// in a signed-in session with a fresh step-up proof (HTTP 403). Final.
    pub const ADMIN_KEY_ESCALATION_DENIED: &str = "AUTH_ADMIN_KEY_ESCALATION_DENIED";
    /// An admin key's change would give a key more than the admin key's own
    /// scope: an IP allowlist entry outside its allowlist, or more actions or
    /// markets on a sub-account key than the sub-account's policy (HTTP 403).
    /// Final.
    pub const ADMIN_KEY_SCOPE_EXCEEDED: &str = "AUTH_ADMIN_KEY_SCOPE_EXCEEDED";
    /// An admin key can never reach this target: an assistant key, a key or
    /// policy that allows a money-out action, a locked sub-account policy, or
    /// a sub-account the main account does not own (HTTP 403). Final.
    pub const ADMIN_KEY_FORBIDDEN_TARGET: &str = "AUTH_ADMIN_KEY_FORBIDDEN_TARGET";
    /// An admin key's IP allowlist is empty or has an entry broader than /24
    /// (IPv4) or /48 (IPv6), or an IPv4-mapped IPv6 entry (HTTP 400). Final.
    pub const ADMIN_KEY_ALLOWLIST_INVALID: &str = "AUTH_ADMIN_KEY_ALLOWLIST_INVALID";
    /// An admin key's policy can never allow an action that moves value out
    /// of the account or manages where it goes (`EXTERNAL_WITHDRAW`,
    /// `INTERNAL_TRANSFER`, `MANAGE_ADDRESS_BOOK`, `MANAGE_AUTO_WITHDRAW`)
    /// (HTTP 412). Final.
    pub const ADMIN_KEY_ACTION_NOT_ALLOWED: &str = "AUTH_ADMIN_KEY_ACTION_NOT_ALLOWED";
    /// The account already has the most connected apps it may have (20);
    /// disconnect one before connecting another (`failed_precondition`).
    pub const CONNECTED_APP_LIMIT_REACHED: &str = "AUTH_CONNECTED_APP_LIMIT_REACHED";

    /// The `auth.v1.AuthErrorCode` of a REST problem `code` or an API-gateway
    /// rejection code: the code with the `AUTH_` prefix added
    /// (`SIGNATURE_INVALID` reads `AUTH_SIGNATURE_INVALID`), a code that
    /// already has it unchanged, and `UNAUTHENTICATED` as
    /// `AUTH_AUTHENTICATION_REQUIRED`. `None` for a code that is no auth
    /// reason this SDK version knows.
    pub fn from_rest_code(code: &str) -> Option<crate::proto::auth::v1::AuthErrorCode> {
        use crate::proto::auth::v1::AuthErrorCode;
        use buffa::Enumeration;

        let code = code.trim();
        if code == "UNAUTHENTICATED" {
            return Some(AuthErrorCode::AUTH_AUTHENTICATION_REQUIRED);
        }
        AuthErrorCode::from_proto_name(code)
            .or_else(|| AuthErrorCode::from_proto_name(&format!("AUTH_{code}")))
            .filter(|value| value.to_i32() != 0)
    }
}

/// Stable `alerts.v1.ErrorDetail` codes of the price alert service, read from
/// [`Error::Api`]'s `code`. `SUBACCOUNT_KEY_REFUSED` (an API key scoped to a
/// sub-account; alerts belong to the root account) is an
/// [`Error::PermissionDenied`] with that code instead.
pub mod alert_codes {
    /// The market's price could not be read; nothing changed. Retryable.
    pub const PRICE_UNAVAILABLE: &str = "PRICE_UNAVAILABLE";
    /// "A required service is temporarily unavailable; retry the same
    /// request." The service can answer it after its write committed, so
    /// under every status, its own `unavailable` (HTTP 503) included, the
    /// outcome of a create, update or cancel is unknown
    /// ([`super::Error::mutation_outcome_unknown`]) and it is not retryable.
    /// It is an [`super::Error::Server`] with this code, except at HTTP 504,
    /// where it is an [`super::Error::GatewayTimeout`] with it. Send it again only with the same idempotency key
    /// (cancel is idempotent), or read the alerts back.
    pub const SERVICE_UNAVAILABLE: &str = "SERVICE_UNAVAILABLE";
    /// `expected_revision` is stale: read the alert again.
    pub const REVISION_CONFLICT: &str = "REVISION_CONFLICT";
    /// The idempotency key was used for another request.
    pub const IDEMPOTENCY_CONFLICT: &str = "IDEMPOTENCY_CONFLICT";
    /// The alert already holds 1000 update keys; updates without a key, and
    /// repeats of stored keys, still work.
    pub const ALERT_UPDATE_LIMIT_REACHED: &str = "ALERT_UPDATE_LIMIT_REACHED";
    /// The account holds as many alerts as it may.
    pub const ALERT_LIMIT_REACHED: &str = "ALERT_LIMIT_REACHED";
    /// No such alert; another account's alert reads the same.
    pub const ALERT_NOT_FOUND: &str = "ALERT_NOT_FOUND";
    /// The root account's API key was refused because it is scoped to a
    /// sub-account.
    pub const SUBACCOUNT_KEY_REFUSED: &str = "SUBACCOUNT_KEY_REFUSED";
    /// A create, or an update that changes an alert whose channels then
    /// include Telegram, for an account without a linked Telegram account.
    /// Nothing changed. Final: link Telegram in the account settings, or
    /// send the alert in-app only.
    pub const TELEGRAM_NOT_LINKED: &str = "TELEGRAM_NOT_LINKED";
    /// Telegram alerts are not offered in this environment. Nothing changed.
    /// Final: send the alert in-app only.
    pub const TELEGRAM_UNAVAILABLE: &str = "TELEGRAM_UNAVAILABLE";
}

/// `claims.v1.ErrorCode` names of daily reward refusals, read from
/// [`Error::Api`]'s `code` (a missing grant is an [`Error::PermissionDenied`]
/// with [`PERMISSION_DENIED`](claim_codes::PERMISSION_DENIED)). An API key
/// without `READ_DAILY_CLAIMS` or `CLAIM_DAILY_REWARD` is refused with
/// `AUTH_API_KEY_ACCESS_DENIED` instead
/// ([`Error::auth_error_code`]).
pub mod claim_codes {
    /// "The claim reward is temporarily unavailable. Please try again
    /// later." Answered `unavailable`, but nothing was paid: an
    /// [`super::Error::Api`] with a known outcome
    /// ([`super::Error::mutation_outcome_unknown`] is false), over ConnectRPC
    /// and REST. Retryable ([`super::Error::is_retryable`]). Also a
    /// [`crate::models::DailyClaimStatus`] `payout_delay_reason`: the
    /// recorded claim is paid automatically.
    pub const CLAIM_TEMPORARILY_UNAVAILABLE: &str = "ERROR_CODE_CLAIM_TEMPORARILY_UNAVAILABLE";
    /// No reward is available for the current UTC day. Final for the day.
    pub const CLAIM_UNAVAILABLE: &str = "ERROR_CODE_CLAIM_UNAVAILABLE";
    /// "The request encountered concurrent claim activity. Retry the
    /// request." Retryable ([`super::Error::is_retryable`]) only when the
    /// daily claims service answered it as ConnectRPC `aborted` or as a REST
    /// HTTP 409 problem: withdraw and internal transfers use the same code
    /// for a conflict with existing state.
    pub const CONFLICT: &str = "ERROR_CODE_CONFLICT";
    /// The claim request was not permitted (an [`super::Error::PermissionDenied`]).
    pub const PERMISSION_DENIED: &str = "ERROR_CODE_PERMISSION_DENIED";
    /// A required condition for completing the claim was not satisfied.
    pub const FAILED_PRECONDITION: &str = "ERROR_CODE_FAILED_PRECONDITION";
    /// Verify an X or Discord account before claiming. Final until verified.
    pub const SOCIAL_VERIFICATION_REQUIRED: &str = "ERROR_CODE_SOCIAL_VERIFICATION_REQUIRED";
    /// The destination sub-account does not exist or is not owned by the
    /// main account. Final.
    pub const SUBACCOUNT_NOT_FOUND: &str = "ERROR_CODE_SUBACCOUNT_NOT_FOUND";
    /// The destination sub-account is owned by the main account but is not
    /// active. Final.
    pub const SUBACCOUNT_INACTIVE: &str = "ERROR_CODE_SUBACCOUNT_INACTIVE";
    /// "Reward payouts for this campaign are paused. Today's claim is kept
    /// and paid automatically once payouts resume." Answered `unavailable`,
    /// but nothing was paid now: an [`super::Error::Api`] with a known
    /// outcome, over ConnectRPC and REST. Not retryable: read the status
    /// later.
    pub const CLAIM_PAYOUT_UNAVAILABLE: &str = "ERROR_CODE_CLAIM_PAYOUT_UNAVAILABLE";
    /// Today's claim is recorded and its payout was submitted, but its
    /// result could not be confirmed. The claim is never paid twice: read
    /// the status first. Claiming again is safe only on the same UTC day:
    /// after the reset it claims the next day's reward.
    /// [`super::Error::claim_id`] names the claim, on every transport, and
    /// [`super::Error::mutation_outcome_unknown`] is true.
    pub const CLAIM_OUTCOME_UNKNOWN: &str = "ERROR_CODE_CLAIM_OUTCOME_UNKNOWN";
}

/// Stable REST problem codes that every service answers alike.
pub mod problem_codes {
    /// A request body over the endpoint's size limit (HTTP 413). The API
    /// refuses it before reading or authenticating the request, so nothing
    /// changed, and the same body is refused again: reduce it to fit the
    /// limit. It is an [`super::Error::Api`] with this code and the problem
    /// in [`super::Error::http_problem`]; see
    /// [`super::Error::is_request_too_large`].
    pub const REQUEST_TOO_LARGE: &str = "REQUEST_TOO_LARGE";
    /// The rate limiter could not decide (HTTP 503, or ConnectRPC
    /// `unavailable` with a `RateLimitDetail` whose reason is
    /// `AUTHORITY_UNAVAILABLE`). It proves neither that a write failed nor
    /// that it succeeded: an [`super::Error::Server`] with this code, whose
    /// [`super::Error::mutation_outcome_unknown`] is true. Keep the
    /// idempotency key, wait [`super::Error::retry_after`] and reconcile
    /// before sending a new request.
    pub const RATE_LIMIT_AUTHORITY_UNAVAILABLE: &str = "RATE_LIMIT_AUTHORITY_UNAVAILABLE";
}

/// Stable orders.v1.ErrorDetail codes used for retry control flow.
/// `chain.withdraw.v1.ErrorCode` names this SDK branches on.
pub mod withdraw_codes {
    /// A broker-vault withdrawal to a destination whitelisted less than 24
    /// hours ago; see [`super::Error::is_withdraw_destination_cooling_down`].
    pub const EXTERNAL_DESTINATION_COOLING_DOWN: &str =
        "ERROR_CODE_EXTERNAL_DESTINATION_COOLING_DOWN";
    /// Withdrawals of the asset to the destination network are temporarily
    /// suspended (REST `ROUTE_SUSPENDED`, Connect `failed_precondition`, HTTP
    /// 400); see [`super::Error::is_withdraw_route_suspended`].
    pub const ROUTE_SUSPENDED: &str = "ERROR_CODE_ROUTE_SUSPENDED";
    /// The destination is a deposit address issued for a Quick Swap, which is
    /// never a withdrawal destination (REST `DESTINATION_SWAP_DEPOSIT_ADDRESS`);
    /// see [`super::Error::is_withdraw_destination_swap_deposit_address`].
    pub const DESTINATION_SWAP_DEPOSIT_ADDRESS: &str =
        "ERROR_CODE_DESTINATION_SWAP_DEPOSIT_ADDRESS";
    /// The withdrawal names a `destination_chain_id` that is not a Polyester
    /// chain ID, such as the network's native chain ID (`invalid_argument`,
    /// HTTP 400). Final: send `ZipperChainConfig::chain_id` from the deposit and
    /// withdraw config.
    pub const INVALID_DESTINATION_CHAIN: &str = "ERROR_CODE_INVALID_DESTINATION_CHAIN";
    /// The request breaks a rule of its schema, named by its one violation,
    /// or a rule of the API with no code of its own, such as a withdrawal
    /// nonce of 0 (`invalid_argument`).
    pub const INVALID_REQUEST: &str = "ERROR_CODE_INVALID_REQUEST";
    /// The amount is not positive (`invalid_argument`).
    pub const INVALID_AMOUNT: &str = "ERROR_CODE_INVALID_AMOUNT";
    /// An external-chain withdrawal names no destination address, or one the
    /// destination whitelist refuses (`invalid_argument`).
    pub const INVALID_DESTINATION_ADDRESS: &str = "ERROR_CODE_INVALID_DESTINATION_ADDRESS";
    /// A wallet withdrawal's sub-account ID is no public ID
    /// (`invalid_argument`).
    pub const INVALID_SUBACCOUNT_ID: &str = "ERROR_CODE_INVALID_SUBACCOUNT_ID";
}

/// `transfer.v1.ErrorCode` names of dust conversion, internal transfer and
/// batch transfer refusals.
pub mod transfer_codes {
    /// The quote is older than 30 seconds, unknown, or another account's:
    /// quote again. Final.
    pub const DUST_QUOTE_EXPIRED: &str = "ERROR_CODE_DUST_QUOTE_EXPIRED";
    /// The payout fell more than 1% below the quote: quote again. Final.
    pub const DUST_PRICE_MOVED: &str = "ERROR_CODE_DUST_PRICE_MOVED";
    /// A quoted balance no longer converts as dust, or the payout rounds to
    /// zero: quote again. Final.
    pub const DUST_NOT_ELIGIBLE: &str = "ERROR_CODE_DUST_NOT_ELIGIBLE";
    /// The account converted dust within the last 6 hours, or a conversion
    /// is still processing (HTTP 429). Not retryable: try much later.
    pub const DUST_WINDOW_ACTIVE: &str = "ERROR_CODE_DUST_WINDOW_ACTIVE";
    /// The target's daily dust conversion limit is reached (HTTP 429). Not
    /// retryable: try later.
    pub const DUST_DAILY_LIMIT: &str = "ERROR_CODE_DUST_DAILY_LIMIT";
    /// Too many dust conversions are in progress (HTTP 429). Retryable
    /// shortly.
    pub const DUST_BUSY: &str = "ERROR_CODE_DUST_BUSY";
    /// The target cannot be paid now, or has no current price: quote again
    /// later. Final.
    pub const DUST_TARGET_UNAVAILABLE: &str = "ERROR_CODE_DUST_TARGET_UNAVAILABLE";
    /// A source balance moved since the quote: quote again. Final.
    pub const DUST_BALANCE_CHANGED: &str = "ERROR_CODE_DUST_BALANCE_CHANGED";
    /// The conversion could not complete; nothing moved: quote again. Final.
    pub const DUST_CONVERSION_FAILED: &str = "ERROR_CODE_DUST_CONVERSION_FAILED";
    /// A batch of internal transfers debits more than 10 distinct source
    /// accounts (`invalid_argument`, HTTP 400). Final: send fewer source
    /// accounts per batch.
    pub const BATCH_TOO_MANY_SOURCES: &str = "ERROR_CODE_BATCH_TOO_MANY_SOURCES";
    /// A batch of internal transfers under an idempotency key that was
    /// abandoned before any batch was submitted under it
    /// (`failed_precondition`, HTTP 400); see
    /// [`super::Error::is_idempotency_key_abandoned`].
    pub const IDEMPOTENCY_KEY_ABANDONED: &str = "ERROR_CODE_IDEMPOTENCY_KEY_ABANDONED";
    /// The batch stored under an idempotency key came from another create
    /// request than the one whose fingerprint was given
    /// (`failed_precondition`); see
    /// [`super::Error::is_batch_request_hash_mismatch`].
    pub const BATCH_REQUEST_HASH_MISMATCH: &str = "ERROR_CODE_BATCH_REQUEST_HASH_MISMATCH";
    /// The request breaks a rule of its schema, named by its one violation,
    /// or a rule of the API with no code of its own, such as a blank
    /// idempotency key (`invalid_argument`).
    pub const INVALID_REQUEST: &str = "ERROR_CODE_INVALID_REQUEST";
    /// A transfer's or batch leg's amount is not positive.
    pub const INVALID_AMOUNT: &str = "ERROR_CODE_INVALID_AMOUNT";
    /// A transfer's or batch leg's destination account or sub-account ID is
    /// no public ID.
    pub const INVALID_DESTINATION: &str = "ERROR_CODE_INVALID_DESTINATION";
    /// A transfer's or batch leg's sub-account ID is no public ID.
    pub const INVALID_SUBACCOUNT_ID: &str = "ERROR_CODE_INVALID_SUBACCOUNT_ID";
}

/// `ledger.read.v1.ErrorCode` names of statement export refusals.
pub mod ledger_codes {
    /// The idempotency key was used for a create with other fields
    /// (REST 409). Final.
    pub const IDEMPOTENCY_KEY_REUSED: &str = "ERROR_CODE_IDEMPOTENCY_KEY_REUSED";
    /// The main account already has 5 exports queued or processing
    /// (REST 429). Not retryable: wait for one to finish.
    pub const STATEMENT_EXPORT_LIMIT_REACHED: &str = "ERROR_CODE_STATEMENT_EXPORT_LIMIT_REACHED";
    /// The export's file is not ready yet.
    pub const STATEMENT_EXPORT_NOT_READY: &str = "ERROR_CODE_STATEMENT_EXPORT_NOT_READY";
    /// The export's file expired and was deleted; create a new export.
    pub const STATEMENT_EXPORT_EXPIRED: &str = "ERROR_CODE_STATEMENT_EXPORT_EXPIRED";
    /// The export failed and has no file.
    pub const STATEMENT_EXPORT_FAILED: &str = "ERROR_CODE_STATEMENT_EXPORT_FAILED";
    /// The export already finished (`ready`, `failed` or `expired`) and
    /// cannot be canceled (REST 409). Final.
    pub const STATEMENT_EXPORT_NOT_CANCELABLE: &str = "ERROR_CODE_STATEMENT_EXPORT_NOT_CANCELABLE";
    /// The export was canceled and has no file (REST 409). Final.
    pub const STATEMENT_EXPORT_CANCELED: &str = "ERROR_CODE_STATEMENT_EXPORT_CANCELED";
    /// A balances export's period starts before the earliest instant whose
    /// balances the account history holds (REST 409). Nothing was created:
    /// create it again from
    /// [`super::Error::statement_history_available_from`] on. Not retryable
    /// as is.
    pub const STATEMENT_HISTORY_UNAVAILABLE: &str = "ERROR_CODE_STATEMENT_HISTORY_UNAVAILABLE";
}

pub mod order_codes {
    use std::sync::LazyLock;

    use buffa::Enumeration;

    use crate::proto::orders::v1::ErrorCode;

    pub const ORDER_CANCEL_OUTCOME_UNKNOWN: &str = "ERROR_CODE_ORDER_CANCEL_OUTCOME_UNKNOWN";
    pub const ORDER_MODIFY_OUTCOME_UNKNOWN: &str = "ERROR_CODE_ORDER_MODIFY_OUTCOME_UNKNOWN";
    pub const ORDER_CREATE_OUTCOME_UNKNOWN: &str = "ERROR_CODE_ORDER_CREATE_OUTCOME_UNKNOWN";
    pub const TRIGGER_CREATE_OUTCOME_UNKNOWN: &str = "ERROR_CODE_TRIGGER_CREATE_OUTCOME_UNKNOWN";
    pub const TRIGGER_CONTROL_OUTCOME_UNKNOWN: &str = "ERROR_CODE_TRIGGER_CONTROL_OUTCOME_UNKNOWN";
    /// The account's new orders, changes and trigger orders are paused for a
    /// short time while its balances are brought back in line. Nothing
    /// changed; send the same request again shortly.
    pub const ACCOUNT_REPAIRING: &str = "ERROR_CODE_ACCOUNT_REPAIRING";
    /// The order has already ended; see
    /// [`super::Error::is_order_already_terminal`].
    pub const ORDER_ALREADY_TERMINAL: &str = "ERROR_CODE_ORDER_ALREADY_TERMINAL";
    /// The trigger has already ended (completed, canceled or failed); see
    /// [`super::Error::is_trigger_already_ended`].
    pub const TRIGGER_STATUS_INVALID: &str = "ERROR_CODE_TRIGGER_STATUS_INVALID";
    /// The trigger ID names none of the account's triggers. More than 90
    /// seconds after a trigger ended, a cancel, pause, resume or modify of it
    /// may answer this too.
    pub const TRIGGER_NOT_FOUND: &str = "ERROR_CODE_TRIGGER_NOT_FOUND";
    /// One leg of an OCO placed its fourth order
    /// ([`crate::models::OCO_LEG_MAX_ORDERS`]) and quantity was still left,
    /// so that leg ended FAILED instead of placing another; the other leg keeps
    /// protecting the rest. Only a trigger's failure reason.
    pub const LEG_CHILD_LIMIT: &str = "ERROR_CODE_LEG_CHILD_LIMIT";
    /// The market's order book held its maximum number of resting orders,
    /// so the order could not rest (338). Nothing changed and nothing stays
    /// reserved. An admitted order ends `REJECTED` with this reason; where an
    /// error reply carries it, it is answered `unavailable` (REST 503) and is
    /// retryable ([`super::Error::AdmissionUnavailable`]). Retry with
    /// backoff, not in a tight loop: it clears only once resting orders leave
    /// the book, such as by cancelling ones no longer needed. An
    /// immediate-or-cancel or fill-or-kill order never rests, so it is not
    /// refused for it.
    pub const CELL_BOOK_FULL: &str = "ERROR_CODE_CELL_BOOK_FULL";
    /// The order is unknown, or a cancel named another market than the
    /// order's. A cancel by client order ID more than 90 seconds after the
    /// order ended can answer this once the ID no longer names the order.
    pub const ORDER_UNKNOWN: &str = "ERROR_CODE_ORDER_UNKNOWN";
    /// An order or trigger write whose receive window ended before it was
    /// sent on for admission (308; REST 400 `REQUEST_DEADLINE_EXCEEDED`,
    /// ConnectRPC `failed_precondition`). It passed authentication, but
    /// nothing changed and it is never an unknown outcome: it is retryable,
    /// and sending it again signs it with a fresh timestamp. See
    /// [`super::Error::is_request_deadline_exceeded`].
    ///
    /// A withdrawal, an auto-withdraw rule change, an internal transfer and a
    /// dust conversion answer the same code (ConnectRPC `deadline_exceeded`,
    /// REST 503) when their time limit passed before they were committed. It
    /// is retryable too, but it speaks of this attempt alone: this attempt
    /// moved no funds, and an earlier one with the same idempotency key may
    /// have. Send the same request again with the same key, which returns the
    /// earlier one if it was accepted; never use a new key.
    pub const REQUEST_DEADLINE_EXCEEDED: &str = "ERROR_CODE_REQUEST_DEADLINE_EXCEEDED";
    /// An order or trigger write whose deadline, timestamp plus receive
    /// window plus 1 ms, lay more than 61001 ms ahead of the exchange clock
    /// when it would have been recorded (330; REST 400
    /// `REQUEST_TIMESTAMP_AHEAD`, ConnectRPC `failed_precondition`). This
    /// attempt was refused and nothing executed; it is never an unknown
    /// outcome, it is retryable, and [`super::Error::deadline_horizon`]
    /// states what decided. If an earlier attempt's outcome is unknown,
    /// reconcile it (read the order back by its client order ID) instead of
    /// sending it again: a call signs again with a fresh timestamp, so a new
    /// deadline, and a create without a client order ID has nothing that
    /// recognises a repeat. See [`super::Error::is_request_timestamp_ahead`].
    pub const REQUEST_TIMESTAMP_AHEAD: &str = "ERROR_CODE_REQUEST_TIMESTAMP_AHEAD";
    /// No borrow capacity is free for an order that sets `allow_borrow` right
    /// now: the asset's lending pool has none to lend, or lending from it is
    /// paused (351; REST 400, ConnectRPC `failed_precondition`). Nothing was
    /// placed. A later retry of the same order can pass: it is retryable,
    /// with backoff, never in a tight loop. Margin trading is not available
    /// yet.
    pub const BORROW_CAPACITY_UNAVAILABLE: &str = "ERROR_CODE_BORROW_CAPACITY_UNAVAILABLE";
    /// The account is being liquidated, so it takes no new order and no
    /// change to an order until the liquidation has ended (359; REST 400,
    /// ConnectRPC `failed_precondition`). Nothing changed; cancels still
    /// work. Not retryable: the same request is refused until the
    /// liquidation has ended. Margin trading is not available yet.
    pub const ACCOUNT_LIQUIDATING: &str = "ERROR_CODE_ACCOUNT_LIQUIDATING";
    /// A cancel-all-after arm by an API key on an account whose timers eight
    /// other keys have armed (342; REST 429, ConnectRPC
    /// `resource_exhausted`). Nothing was armed. Not retryable by backoff:
    /// room comes only from another key's disarm or fire.
    pub const CANCEL_ALL_AFTER_KEY_LIMIT_REACHED: &str =
        "ERROR_CODE_CANCEL_ALL_AFTER_KEY_LIMIT_REACHED";

    /// A mutation that was sent but not confirmed in time; it may still
    /// apply. The server returns these as Connect `deadline_exceeded` with
    /// an orders error detail. Read the order or trigger back before
    /// retrying, and reuse the original idempotency key.
    ///
    /// Every generated `orders.v1.ErrorCode` whose name ends in
    /// `_OUTCOME_UNKNOWN`, so a code added to the API is covered when the
    /// SDK is regenerated.
    pub static OUTCOME_UNKNOWN: LazyLock<Box<[&'static str]>> = LazyLock::new(|| {
        ErrorCode::values()
            .iter()
            .map(Enumeration::proto_name)
            .filter(|name| name.ends_with("_OUTCOME_UNKNOWN"))
            .collect()
    });

    /// An orders error code given as its name, with or without the
    /// `ERROR_CODE_` prefix, as batch replace items carry it, named as every
    /// order path and an [`super::Error::Api`] name it
    /// (`ERROR_CODE_POST_ONLY_CROSS`). A name this SDK version does not know
    /// carries no number, so it is kept unchanged. `None` for an empty code.
    pub fn from_status_code(code: &str) -> Option<String> {
        if code.is_empty() {
            return None;
        }
        let prefixed = format!("ERROR_CODE_{code}");
        let known =
            ErrorCode::from_proto_name(code).or_else(|| ErrorCode::from_proto_name(&prefixed));
        Some(known.map_or_else(
            || code.to_owned(),
            |known| super::order_error_code(buffa::EnumValue::Known(known)),
        ))
    }
}

/// API-key credential refusals a service answers with an
/// `auth.v1.AuthErrorDetail`. They map to [`Error::ApiKeyRejected`], as the
/// API gateway's answers for the same reasons do.
const API_KEY_REJECTIONS: [AuthErrorCode; 8] = [
    AuthErrorCode::AUTH_SIGNATURE_INVALID,
    AuthErrorCode::AUTH_MISSING_HEADERS,
    AuthErrorCode::AUTH_KEY_EXPIRED,
    AuthErrorCode::AUTH_KEY_DISABLED,
    AuthErrorCode::AUTH_IP_NOT_ALLOWED,
    AuthErrorCode::AUTH_API_KEY_NOT_ACCEPTED,
    AuthErrorCode::AUTH_RECV_WINDOW_INVALID,
    AuthErrorCode::AUTH_REPLAY_DETECTED,
];

/// Whether a REST or API-gateway `code` refuses the API key's credentials,
/// as [`Error::ApiKeyRejected`] or [`Error::TimestampSkew`] reports it, rather
/// than the operation.
pub(crate) fn is_credential_refusal_code(code: &str) -> bool {
    auth_codes::from_rest_code(code).is_some_and(|reason| {
        reason == AuthErrorCode::AUTH_TIMESTAMP_SKEW || API_KEY_REJECTIONS.contains(&reason)
    })
}

/// [`Error::Api`] metadata key holding [`Error::existing_order_id`].
const EXISTING_ORDER_ID_METADATA: &str = "existing_order_id";
/// [`Error::Api`] metadata key holding [`Error::claim_id`].
const CLAIM_ID_METADATA: &str = "claim_id";
/// Metadata naming the service an [`Error::Api`] came from, where a code's
/// meaning depends on it.
const SERVICE_METADATA: &str = "service";
const ORDERS_SERVICE: &str = "orders.v1.OrdersService";
const CLAIMS_SERVICE: &str = "claims.v1.ClaimsService";
const ALERTS_SERVICE: &str = "alerts.v1.PriceAlertService";
/// [`Error::Api`] metadata key holding [`Error::cause_code`].
const CAUSE_CODE_METADATA: &str = "cause_code";
/// [`Error::Api`] metadata key holding [`Error::level_index`].
const LEVEL_INDEX_METADATA: &str = "level_index";
/// [`Error::Api`] metadata key holding [`Error::retry_at`], as
/// `<unix seconds>.<nanoseconds>`.
const AUTH_RETRY_AFTER_METADATA: &str = "auth_retry_after";
/// The size limit, in bytes, a `REQUEST_TOO_LARGE` refusal names.
const REQUEST_LIMIT_BYTES_METADATA: &str = "request_limit_bytes";

/// A `Timestamp` at or after the epoch as `<unix seconds>.<nanoseconds>`.
fn timestamp_metadata(at: &buffa_types::google::protobuf::Timestamp) -> Option<String> {
    (at.seconds >= 0 && (0..1_000_000_000).contains(&at.nanos))
        .then(|| format!("{}.{:09}", at.seconds, at.nanos))
}
/// [`Error::Api`] metadata key holding [`Error::withdraw_field_path`].
const WITHDRAW_FIELD_PATH_METADATA: &str = "withdraw_field_path";
/// [`Error::Api`] metadata key holding [`Error::market_data_reason`].
const MARKET_DATA_REASON_METADATA: &str = "market_data_reason";
/// [`Error::Api`] metadata keys holding [`Error::deadline_horizon`].
const DEADLINE_HORIZON_METADATA: [&str; 3] = [
    "deadline_horizon_server_time_ms",
    "deadline_horizon_deadline_ms",
    "deadline_horizon_max_deadline_ahead_ms",
];
/// [`Error::Api`] metadata key holding [`Error::withdraw_min_floor_e18`].
const WITHDRAW_MIN_FLOOR_METADATA: &str = "withdraw_min_floor_e18";
/// [`Error::Api`] metadata key holding [`Error::withdraw_payable_from`], as
/// `<unix seconds>.<nanoseconds>`.
const WITHDRAW_PAYABLE_FROM_METADATA: &str = "withdraw_payable_from";

/// [`Error::Api`] metadata key holding
/// [`Error::statement_history_available_from`], as
/// `<unix seconds>.<nanoseconds>`.
const STATEMENT_HISTORY_AVAILABLE_FROM_METADATA: &str = "statement_history_available_from";
/// [`Error::Api`] metadata key holding [`Error::dust_not_eligible`], as
/// `<asset ID>:<eligibility>` items joined by `,`, empty when the detail names
/// no balance.
const DUST_NOT_ELIGIBLE_METADATA: &str = "dust_not_eligible";
/// [`Error::Api`] metadata key holding [`Error::dust_payout_rounds_to_zero`],
/// as `true` or `false`.
const DUST_PAYOUT_ROUNDS_TO_ZERO_METADATA: &str = "dust_payout_rounds_to_zero";

/// The optional fields of a `ledger.read.v1.ErrorDetail`, as [`Error::Api`]
/// metadata.
fn ledger_detail_metadata(detail: &LedgerErrorDetail) -> Vec<(String, String)> {
    detail
        .history_available_from
        .as_option()
        .and_then(timestamp_metadata)
        .map(|at| (STATEMENT_HISTORY_AVAILABLE_FROM_METADATA.to_owned(), at))
        .into_iter()
        .collect()
}

#[cfg(feature = "withdraw")]
/// The optional fields of a `chain.withdraw.v1.ErrorDetail`, as
/// [`Error::Api`] metadata.
fn withdraw_detail_metadata(detail: &WithdrawErrorDetail) -> Vec<(String, String)> {
    let mut metadata = Vec::new();
    if !detail.field_path.is_empty() {
        metadata.push((
            WITHDRAW_FIELD_PATH_METADATA.to_owned(),
            detail.field_path.clone(),
        ));
    }
    if let Some(floor) = detail.min_floor_e18.as_option() {
        metadata.push((
            WITHDRAW_MIN_FLOOR_METADATA.to_owned(),
            crate::codecs::scalars::u128_to_str(floor.hi, floor.lo),
        ));
    }
    if let Some(at) = detail.payable_from.as_option().and_then(timestamp_metadata) {
        metadata.push((WITHDRAW_PAYABLE_FROM_METADATA.to_owned(), at));
    }
    metadata
}

/// The server time and the window a signed request's timestamp must fall
/// in, as a timestamp-skew refusal states it ([`Error::timestamp_window`]):
/// enough to resync a clock from the refusal alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimestampWindow {
    /// The server clock reading the timestamp was checked against, in
    /// milliseconds since the Unix epoch (UTC).
    pub server_time_ms: i64,
    /// Receive window the timestamp was checked against, in milliseconds:
    /// the request's `X-API-RECV-WINDOW`, or 5000 when it sent none.
    pub recv_window_ms: u32,
    /// How far a timestamp may run ahead of the server time, in
    /// milliseconds.
    pub max_future_ms: u32,
}

impl TimestampWindow {
    fn from_proto(window: &crate::proto::auth::v1::TimestampWindow) -> Self {
        Self {
            server_time_ms: window.server_time_ms,
            recv_window_ms: window.recv_window_ms,
            max_future_ms: window.max_future_ms,
        }
    }

    /// The REST problem's `timestampWindow` member (`serverTimeMs` as a
    /// decimal string or number, `recvWindowMs` and `maxFutureMs` as
    /// numbers or decimal strings). Anything else, a missing member or a
    /// value out of range included, reads as no window: the refusal itself
    /// is kept whatever its metadata holds.
    pub(crate) fn from_problem_json(value: &serde_json::Value) -> Option<Self> {
        let fields = value.as_object()?;
        Some(Self {
            server_time_ms: problem_i64(fields, "serverTimeMs")?,
            recv_window_ms: problem_u32(fields, "recvWindowMs")?,
            max_future_ms: problem_u32(fields, "maxFutureMs")?,
        })
    }

    /// The `timestampWindow` member of a REST problem body, if it has a
    /// readable one.
    pub(crate) fn from_problem_body(body: &[u8]) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_slice(body).ok()?;
        Self::from_problem_json(value.get("timestampWindow")?)
    }
}

/// Whether `text` is an integer of at most 20 digits, with a leading `-`
/// when `signed`.
fn problem_digits(text: &str, signed: bool) -> bool {
    let unsigned = if signed {
        text.strip_prefix('-').unwrap_or(text)
    } else {
        text
    };
    !unsigned.is_empty() && unsigned.len() <= 20 && unsigned.bytes().all(|b| b.is_ascii_digit())
}

/// A REST problem member's signed milliseconds, a decimal string or a number.
fn problem_i64(fields: &serde_json::Map<String, serde_json::Value>, name: &str) -> Option<i64> {
    match fields.get(name)? {
        serde_json::Value::Number(number) => number.as_i64(),
        serde_json::Value::String(text) if problem_digits(text, true) => text.parse().ok(),
        _ => None,
    }
}

/// A REST problem member's unsigned 32-bit milliseconds, a number or a
/// decimal string.
fn problem_u32(fields: &serde_json::Map<String, serde_json::Value>, name: &str) -> Option<u32> {
    match fields.get(name)? {
        serde_json::Value::Number(number) => u32::try_from(number.as_u64()?).ok(),
        serde_json::Value::String(text) if problem_digits(text, false) => text.parse().ok(),
        _ => None,
    }
}

/// What decided a [`order_codes::REQUEST_TIMESTAMP_AHEAD`] refusal, as it
/// states it ([`Error::deadline_horizon`]): the request was refused because
/// `deadline_ms - server_time_ms` is over `max_deadline_ahead_ms`.
/// `server_time_ms` is the exchange's own clock, not the one
/// [`crate::Client::get_time`] reads: never correct a clock with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeadlineHorizon {
    /// The exchange clock reading that decided, in milliseconds since the
    /// Unix epoch (UTC), rounded down.
    pub server_time_ms: i64,
    /// The request's deadline, in milliseconds since the Unix epoch (UTC):
    /// its timestamp plus its receive window plus 1.
    pub deadline_ms: i64,
    /// How far a deadline may lie ahead of `server_time_ms`, in
    /// milliseconds (61001).
    pub max_deadline_ahead_ms: u32,
}

impl DeadlineHorizon {
    fn from_proto(horizon: &crate::proto::orders::v1::DeadlineHorizon) -> Self {
        Self {
            server_time_ms: horizon.server_time_ms,
            deadline_ms: horizon.deadline_ms,
            max_deadline_ahead_ms: horizon.max_deadline_ahead_ms,
        }
    }

    /// The REST problem's `deadlineHorizon` member, read as
    /// [`TimestampWindow::from_problem_json`] reads its window.
    fn from_problem_json(value: &serde_json::Value) -> Option<Self> {
        let fields = value.as_object()?;
        Some(Self {
            server_time_ms: problem_i64(fields, "serverTimeMs")?,
            deadline_ms: problem_i64(fields, "deadlineMs")?,
            max_deadline_ahead_ms: problem_u32(fields, "maxDeadlineAheadMs")?,
        })
    }
}

/// Error for an API-gateway rejection of an API-key request: `code` comes
/// from the gateway's `{"code": ...}` JSON body.
pub(crate) fn gateway_rejection_error(status: u16, code: &str) -> Error {
    if code == auth_codes::TIMESTAMP_SKEW {
        Error::TimestampSkew {
            status,
            problem: None,
            answer: None,
            window: None,
        }
    } else {
        Error::ApiKeyRejected {
            status,
            code: code.to_owned(),
            problem: None,
            answer: None,
        }
    }
}

fn is_outcome_unknown_code(code: &str) -> bool {
    code.ends_with("_OUTCOME_UNKNOWN")
}

// The proto packages of the services' `ErrorDetail`s.
const ORDERS_PACKAGE: &str = "orders.v1";
const WITHDRAW_PACKAGE: &str = "chain.withdraw.v1";
const TRANSFER_PACKAGE: &str = "transfer.v1";
const LEDGER_PACKAGE: &str = "ledger.read.v1";
const CLAIMS_PACKAGE: &str = "claims.v1";
const ALERTS_PACKAGE: &str = "alerts.v1";
const MARKETDATA_PACKAGE: &str = "marketdata.v1";
const ORDERBOOK_PACKAGE: &str = "orderbook.v1";

/// Generic codes that a service can answer after it already sent a write
/// on, each with the proto package of the service's `ErrorDetail` (the
/// triggers service answers with the orders codes). The contract gives them
/// no outcome of their own, so under every status, read before anything else
/// the answer carries, the outcome of a mutation is unknown
/// ([`Error::mutation_outcome_unknown`]) and it is not retryable
/// ([`Error::is_retryable`]). Each is an [`Error::Server`], except at HTTP
/// 504, where it is an [`Error::GatewayTimeout`] with the code. Send the write
/// again only with the same request or idempotency key, or read it back. A read wrote nothing and
/// may be sent again; the SDK's trigger reads retry these codes. The same
/// name from any other service reads as that service's code.
///
/// The withdraw and internal transfer codes other than `SERVICE_UNAVAILABLE`
/// and `INTERNAL_ERROR` are those whose contract says to send the same request
/// again with the same idempotency key: an earlier attempt may have moved the
/// funds.
///
/// Swap's `REQUEST_DEADLINE_EXCEEDED` speaks of its own attempt alone: an
/// earlier one with the same idempotency key may have created the Swap.
/// Lending's `OUTCOME_UNKNOWN` says so by its name.
const GENERIC_OUTCOME_UNKNOWN_CODES: [(&str, &str); 27] = [
    (ORDERS_PACKAGE, "UNAVAILABLE"),
    (ORDERS_PACKAGE, "UPSTREAM_ERROR"),
    (ORDERS_PACKAGE, "INTERNAL_ERROR"),
    (WITHDRAW_PACKAGE, "SERVICE_UNAVAILABLE"),
    (WITHDRAW_PACKAGE, "INTERNAL_ERROR"),
    (WITHDRAW_PACKAGE, "CONFLICT"),
    (WITHDRAW_PACKAGE, "FUNDS_LOCK_CONFLICT"),
    (WITHDRAW_PACKAGE, "WITHDRAWAL_UNRESOLVED"),
    (WITHDRAW_PACKAGE, "ACCOUNT_SHARD_UNAVAILABLE"),
    (WITHDRAW_PACKAGE, "CAPITAL_VIEW_UNAVAILABLE"),
    (WITHDRAW_PACKAGE, "DESTINATION_VALIDATION_UNAVAILABLE"),
    (WITHDRAW_PACKAGE, "FEE_UNAVAILABLE"),
    (WITHDRAW_PACKAGE, "STEP_UP_UNAVAILABLE"),
    (WITHDRAW_PACKAGE, "SUPPLY_UNAVAILABLE"),
    (TRANSFER_PACKAGE, "SERVICE_UNAVAILABLE"),
    (TRANSFER_PACKAGE, "INTERNAL_ERROR"),
    (TRANSFER_PACKAGE, "FUNDS_LOCK_CONFLICT"),
    (TRANSFER_PACKAGE, "ACCOUNT_SHARD_UNAVAILABLE"),
    (TRANSFER_PACKAGE, "CAPITAL_VIEW_UNAVAILABLE"),
    (TRANSFER_PACKAGE, "STEP_UP_UNAVAILABLE"),
    (CLAIMS_PACKAGE, "INTERNAL_ERROR"),
    ("swap.v1", "SERVICE_UNAVAILABLE"),
    ("swap.v1", "REQUEST_DEADLINE_EXCEEDED"),
    ("lending.v1", "OUTCOME_UNKNOWN"),
    ("ai.v1", "SERVICE_UNAVAILABLE"),
    ("strategies.v1", "SERVICE_UNAVAILABLE"),
    (ALERTS_PACKAGE, "SERVICE_UNAVAILABLE"),
];

/// The names of the codes whose own contract status is `unavailable` (HTTP
/// 503), without their `ERROR_CODE_` prefix. Answered as `unavailable` by a
/// service of [`UNAVAILABLE_REFUSAL_SERVICES`] that defines one, the request
/// changed nothing: a definite refusal to retry later
/// ([`Error::AdmissionUnavailable`]). `ACCOUNT_ROUTING_INVALID` is final
/// instead: the contract marks it not retryable. A generic code reads first.
const UNAVAILABLE_STATUS_NAMES: [&str; 32] = [
    "ACCOUNT_ROUTING_INVALID",
    "ACCOUNT_SHARD_UNAVAILABLE",
    "AUCTION_STALE",
    "AUCTION_UNKNOWN",
    "BATCH_OUTCOME_UNAVAILABLE",
    "CAPITAL_VIEW_UNAVAILABLE",
    "CELL_BACKLOGGED",
    "CELL_BOOK_FULL",
    "DESTINATION_VALIDATION_UNAVAILABLE",
    "FEE_SCHEDULE_UNAVAILABLE",
    "FEE_UNAVAILABLE",
    "INDEX_PRICE_STALE",
    "LENDING_POOL_UNAVAILABLE",
    "ORDER_MODIFY_IN_PROGRESS",
    "ORDER_PLACEMENT_PENDING",
    "PAIR_BACKLOGGED",
    "POLICY_UNAVAILABLE",
    "PRICE_BAND_STALE",
    "PRICE_BAND_UNKNOWN",
    "QUICKSWAP_ACCOUNT_OWNER_UNKNOWN",
    "QUICKSWAP_BROKER_ACCOUNT_UNAVAILABLE",
    "QUICKSWAP_BROKER_FEE_TERMS_UNAVAILABLE",
    "RATE_LIMIT_POLICY_UNAVAILABLE",
    "SERVICE_UNAVAILABLE",
    "SETTLEMENT_BACKLOGGED",
    "SHARD_BACKLOGGED",
    "STEP_UP_UNAVAILABLE",
    "SUPPLY_UNAVAILABLE",
    "TRIGGER_CONTROLS_BUSY",
    "TRIGGER_CONTROL_IN_PROGRESS",
    "UNAVAILABLE",
    "UPSTREAM_ERROR",
];

/// The services whose codes of [`UNAVAILABLE_STATUS_NAMES`] read as a
/// refusal to retry later when answered as `unavailable`.
const UNAVAILABLE_REFUSAL_SERVICES: [&str; 7] = [
    ORDERS_PACKAGE,
    WITHDRAW_PACKAGE,
    TRANSFER_PACKAGE,
    LEDGER_PACKAGE,
    ALERTS_PACKAGE,
    MARKETDATA_PACKAGE,
    ORDERBOOK_PACKAGE,
];

/// Whether `code` of the service of proto package `service` refuses one
/// attempt alone, under any status: a withdrawal or internal transfer whose
/// time limit passed before it was committed. This attempt moved no funds and
/// changed nothing, but an earlier one with the same idempotency key may have
/// moved them, so the same request is sent again with the same key, never a
/// new one. ConnectRPC answers it `deadline_exceeded` and REST HTTP 503. The
/// orders code of the same name is a [`retryable_refusal_order_code`].
fn is_attempt_refused_code(service: &str, code: &str) -> bool {
    matches!(service, WITHDRAW_PACKAGE | TRANSFER_PACKAGE)
        && code.trim_start_matches("ERROR_CODE_") == "REQUEST_DEADLINE_EXCEEDED"
}

/// The error of a refused attempt ([`is_attempt_refused_code`]), the same under
/// every ConnectRPC code: retryable, with the same idempotency key.
#[cfg(any(feature = "withdraw", feature = "transfers"))]
fn attempt_refused_error(code: String, message: String) -> Error {
    Error::Api {
        message,
        code,
        metadata: Vec::new(),
        violations: Vec::new(),
        answer: None,
    }
}

/// Whether a typed detail refuses one attempt alone
/// ([`is_attempt_refused_code`]).
pub(crate) fn attempt_refused(detail: &ErrorDetail) -> bool {
    typed_detail_code(detail).is_some_and(|code| {
        detail_package(detail).is_some_and(|package| is_attempt_refused_code(package, &code))
    })
}

/// Whether the REST problem `code`, answered by the service the request
/// `path` calls, refuses one attempt alone ([`is_attempt_refused_code`]).
pub(crate) fn rest_attempt_refused(path: &str, code: &str) -> bool {
    path_package(path).is_some_and(|package| {
        package_defines(package, code) && is_attempt_refused_code(package, code)
    })
}

/// Whether `code` (with or without its `ERROR_CODE_` prefix) is a generic
/// code of the service of proto package `service`.
fn is_generic_code(service: &str, code: &str) -> bool {
    let name = code.trim_start_matches("ERROR_CODE_");
    GENERIC_OUTCOME_UNKNOWN_CODES
        .iter()
        .any(|(package, generic)| *package == service && *generic == name)
}

/// Whether `code` of the service of proto package `service`, answered as
/// `unavailable`, is a refusal to retry later.
fn is_unavailable_refusal(service: &str, code: &str) -> bool {
    let name = code.trim_start_matches("ERROR_CODE_");
    UNAVAILABLE_REFUSAL_SERVICES.contains(&service)
        && (UNAVAILABLE_STATUS_NAMES.contains(&name)
            || (service == ORDERS_PACKAGE && retryable_order_code(name)))
        && name != "ACCOUNT_ROUTING_INVALID"
        && !is_generic_code(service, code)
        && !is_outcome_unknown_code(name)
}

/// The proto package of a typed detail's service, from its type name
/// (`orders.v1.ErrorDetail`, `auth.v1.ProfileErrorDetail`).
fn detail_package(detail: &ErrorDetail) -> Option<&str> {
    let name = detail.type_url.rsplit('/').next()?;
    name.rsplit_once('.').map(|(package, _)| package)
}

/// The code of `detail` when it is one of [`GENERIC_OUTCOME_UNKNOWN_CODES`]
/// for the service whose `ErrorDetail` it is.
pub(crate) fn generic_outcome_unknown_code(detail: &ErrorDetail) -> Option<String> {
    let code = typed_detail_code(detail)?;
    is_generic_code(detail_package(detail)?, &code).then_some(code)
}

/// The proto package of the service a REST request `path` calls
/// (`/orders.v1.OrdersService/CreateOrder`), when it is one whose codes this
/// SDK reads; the triggers service answers with the orders codes.
pub(crate) fn path_package(path: &str) -> Option<&'static str> {
    // The price band read's REST route, `/v1/spot/markets/{symbol}/price-band`,
    // answers market data's codes.
    let parts: Vec<&str> = path.trim_end_matches('/').rsplit('/').take(5).collect();
    if let ["price-band", symbol, "markets", "spot", "v1"] = parts[..]
        && !symbol.is_empty()
    {
        return Some(MARKETDATA_PACKAGE);
    }
    let service = path.trim_end_matches('/').rsplit('/').nth(1)?;
    let (package, _) = service.rsplit_once('.')?;
    [
        ORDERS_PACKAGE,
        WITHDRAW_PACKAGE,
        TRANSFER_PACKAGE,
        LEDGER_PACKAGE,
        CLAIMS_PACKAGE,
        ALERTS_PACKAGE,
        "ai.v1",
        "swap.v1",
        "strategies.v1",
        "notifications.v1",
        "marketoverview.v1",
        MARKETDATA_PACKAGE,
        ORDERBOOK_PACKAGE,
        "auth.v1",
    ]
    .into_iter()
    .find(|known| *known == package)
    .or((package == "triggers.v1").then_some(ORDERS_PACKAGE))
}

/// The name the service of proto package `package` gives the REST problem
/// `code`, when it defines one, tried as sent and with its `ERROR_CODE_` or
/// `AUTH_` prefix. An authentication code keeps the name it was sent with.
fn package_code_name(package: &str, code: &str) -> Option<String> {
    package_code(package, code).map(|(name, _)| name)
}

/// [`package_code_name`], with the code's number.
fn package_code(package: &str, code: &str) -> Option<(String, i32)> {
    fn named<T: Enumeration>(code: &str) -> Option<(String, i32)> {
        let name = code.trim_start_matches("ERROR_CODE_");
        [
            name.to_owned(),
            format!("ERROR_CODE_{name}"),
            format!("AUTH_{name}"),
        ]
        .into_iter()
        .find_map(|name| {
            let number = T::from_proto_name(&name)?.to_i32();
            (number != 0).then_some((name, number))
        })
    }
    match package {
        ORDERS_PACKAGE => named::<OrderErrorCode>(code),
        #[cfg(feature = "withdraw")]
        WITHDRAW_PACKAGE => named::<WithdrawErrorCode>(code),
        #[cfg(feature = "transfers")]
        TRANSFER_PACKAGE => named::<TransferErrorCode>(code),
        LEDGER_PACKAGE => named::<LedgerErrorCode>(code),
        #[cfg(feature = "claims")]
        CLAIMS_PACKAGE => named::<ClaimErrorCode>(code),
        #[cfg(feature = "alerts")]
        ALERTS_PACKAGE => named::<AlertErrorCode>(code),
        #[cfg(feature = "ai")]
        "ai.v1" => named::<AiErrorCode>(code),
        #[cfg(feature = "swap")]
        "swap.v1" => named::<SwapErrorCode>(code),
        #[cfg(feature = "strategies")]
        "strategies.v1" => named::<StrategiesErrorCode>(code),
        #[cfg(feature = "notifications")]
        "notifications.v1" => named::<NotificationErrorCode>(code),
        #[cfg(feature = "marketoverview")]
        "marketoverview.v1" => named::<MarketOverviewErrorCode>(code),
        MARKETDATA_PACKAGE => named::<MarketDataErrorCode>(code),
        #[cfg(feature = "orderbook")]
        ORDERBOOK_PACKAGE => named::<OrderBookErrorCode>(code),
        "auth.v1" => named::<AuthErrorCode>(code)
            .or_else(|| named::<crate::proto::auth::v1::ProfileErrorCode>(code))
            .map(|(_, number)| (code.to_owned(), number)),
        _ => None,
    }
}

/// The typed detail a REST problem's `code` stands for in answer to the call
/// `path`: the called service's, else the one every service answers, else an
/// orders or claims code, which is another service's there. `None` for a code
/// none of them defines. With it a problem's code is ranked as a detail is.
fn problem_code_detail(path: &str, code: &str) -> Option<ErrorDetail> {
    let limiter = problem_codes::RATE_LIMIT_AUTHORITY_UNAVAILABLE;
    let coded = |package: &str| {
        let (_, number) = package_code(package, code)?;
        let message = match package {
            "auth.v1" if is_auth_code(code) => "AuthErrorDetail",
            "auth.v1" => "ProfileErrorDetail",
            _ => "ErrorDetail",
        };
        // Every service's error detail carries its code as field 1.
        let mut value = vec![0x08];
        buffa::encoding::encode_varint(u64::try_from(number).ok()?, &mut value);
        Some(ErrorDetail {
            type_url: format!("{package}.{message}"),
            value: Some(STANDARD_NO_PAD.encode(value)),
            debug: None,
        })
    };
    path_package(path)
        .filter(|package| market_read_answers(path, package, code))
        .and_then(coded)
        .or_else(|| {
            (code == limiter).then(|| {
                ErrorDetail::from_message(
                    "polyester.ratelimit.v1.RateLimitDetail",
                    &crate::proto::polyester::ratelimit::v1::RateLimitDetail {
                        reason: FailureReason::AUTHORITY_UNAVAILABLE.into(),
                        ..Default::default()
                    },
                )
            })
        })
        .or_else(|| is_auth_code(code).then(|| coded("auth.v1")).flatten())
        .or_else(|| coded(ORDERS_PACKAGE))
        .or_else(|| coded(CLAIMS_PACKAGE))
}

/// `details`, with the typed detail each of `codes` a REST problem names stands
/// for ([`problem_code_detail`]), unless one of `details` names it already.
pub(crate) fn with_problem_codes(
    path: &str,
    codes: &[&str],
    details: &[ErrorDetail],
) -> Vec<ErrorDetail> {
    let mut all = details.to_vec();
    for named in codes
        .iter()
        .filter_map(|code| problem_code_detail(path, code))
    {
        let same = |detail: &ErrorDetail| {
            detail.type_url.rsplit('/').next() == Some(named.type_url.as_str())
                && named_code(detail) == named_code(&named)
        };
        if !all.iter().any(same) {
            all.push(named);
        }
    }
    all
}

/// Whether the service of proto package `package` defines the REST problem
/// `code`.
pub(crate) fn package_defines(package: &str, code: &str) -> bool {
    package_code_name(package, code).is_some()
}

/// A REST problem `code` as the service the request `path` calls names it
/// (`ERROR_CODE_SERVICE_UNAVAILABLE` on a withdraw call), as its ConnectRPC
/// detail does; a code it does not define as the orders service names it,
/// or as sent.
pub(crate) fn path_code_name(path: &str, code: &str) -> String {
    path_package(path)
        .and_then(|package| package_code_name(package, code))
        .unwrap_or_else(|| order_codes::from_status_code(code).unwrap_or_else(|| code.to_owned()))
}

/// Whether the REST problem `code` is a generic code of the service the
/// request `path` calls.
pub(crate) fn rest_generic_code(path: &str, code: &str) -> bool {
    path_package(path)
        .is_some_and(|package| package_defines(package, code) && is_generic_code(package, code))
}

/// Whether the REST problem `code`, answered at HTTP 503 by the service the
/// request `path` calls, is a refusal to retry later.
pub(crate) fn rest_unavailable_refusal(path: &str, code: &str) -> bool {
    path_package(path).is_some_and(|package| {
        package_defines(package, code)
            && is_unavailable_refusal(package, code)
            && market_read_answers(path, package, code)
    })
}

/// Whether the call `path` answers `code`, a code of the service of proto
/// package `package`, as its own: the price band codes are the price band
/// read's alone, by its procedure or its REST route, the auction codes the
/// auction read's, and any other market data or order book code a read's of
/// that service. As the answer to any other call, a write above all, they
/// prove nothing, even in a typed detail. Any other service's code: true.
fn market_read_answers(path: &str, package: &str, code: &str) -> bool {
    if !matches!(package, MARKETDATA_PACKAGE | ORDERBOOK_PACKAGE) {
        return true;
    }
    let called = path.trim_end_matches('/');
    match code {
        "PRICE_BAND_STALE" | "PRICE_BAND_UNKNOWN" => {
            called.ends_with("/marketdata.v1.MarketDataService/GetPriceBand")
                || called.ends_with("/price-band")
        }
        "AUCTION_STALE" | "AUCTION_UNKNOWN" => {
            called.ends_with("/marketdata.v1.MarketDataService/GetAuction")
        }
        _ => path_package(path) == Some(package),
    }
}

/// Whether `code` names an authentication code (`AUTH_<code>`), which
/// every service answers.
pub(crate) fn is_auth_code(code: &str) -> bool {
    AuthErrorCode::from_proto_name(&format!("AUTH_{}", code.trim_start_matches("AUTH_")))
        .is_some_and(|c| c.to_i32() != 0)
}

/// Whether `name` is only a status name, which names no code of its own.
pub(crate) fn is_status_echo_code(name: &str) -> bool {
    matches!(
        name,
        "UNAVAILABLE" | "DEADLINE_EXCEEDED" | "ABORTED" | "INTERNAL" | "UNKNOWN" | "DATA_LOSS"
    )
}

/// How a code this SDK names, from the `ErrorDetail` of `service` (its proto
/// package), reads before the service's own refusal mapping: answered as
/// `unavailable`, a code of [`UNAVAILABLE_STATUS_NAMES`] is a definite
/// refusal to retry later ([`Error::AdmissionUnavailable`]). `None`: the
/// service's mapping reads it.
///
/// [`combine_details`] takes back what another service's detail says of the
/// call.
fn typed_code_error(service: &str, code: &str, connect: ErrorCode, message: &str) -> Option<Error> {
    (connect == ErrorCode::Unavailable && is_unavailable_refusal(service, code)).then(|| {
        Error::AdmissionUnavailable {
            message: message.to_owned(),
            code: code.to_owned(),
            problem: None,
            answer: None,
        }
    })
}

/// Whether `code` is an enum's zero value: "no code was provided", never a code
/// of its own.
pub(crate) fn is_placeholder_code(code: &str) -> bool {
    matches!(
        code,
        "UNSPECIFIED" | "ERROR_UNSPECIFIED" | "ERROR_CODE_UNSPECIFIED" | "AUTH_UNSPECIFIED"
    )
}

/// Whether a service detail says nothing: no code and no backoff. Field
/// violations alone name what to fix, not an outcome.
fn is_placeholder_detail(detail: &ErrorDetail) -> bool {
    if let Some(auth) = decode_auth_error_detail(detail) {
        return auth.code.to_i32() == 0;
    }
    if let Some(rate_limit) = decode_rate_limit_detail(detail) {
        return rate_limit.encode_to_bytes().is_empty();
    }
    if let Some(order) = decode_order_error_detail(detail) {
        return order.code.to_i32() == 0
            && order
                .rate_limit
                .as_option()
                .is_none_or(|rate_limit| rate_limit.encode_to_bytes().is_empty());
    }
    if let Some(ledger) = decode_ledger_error_detail(detail) {
        return ledger.code.to_i32() == 0;
    }
    if let Some(service) = gated_detail_code(detail).or_else(|| decode_service_code(detail)) {
        return service.number == 0;
    }
    false
}

/// Whether a service detail has a code this SDK's enum can't name. Its type shows
/// that a service sent it, not what the code means: it could be a future refusal
/// or a future unknown outcome.
pub(crate) fn has_future_code(detail: &ErrorDetail) -> bool {
    future_code_label(detail).is_some()
}

/// The label a code from [`has_future_code`] is reported under.
fn future_code_label(detail: &ErrorDetail) -> Option<String> {
    let raw = if let Some(auth) = decode_auth_error_detail(detail) {
        auth.code.as_known().is_none().then(|| auth.code.to_i32())
    } else if let Some(order) = decode_order_error_detail(detail) {
        order_code_name(order.code)
            .is_none()
            .then(|| order.code.to_i32())
    } else if let Some(ledger) = decode_ledger_error_detail(detail) {
        ledger
            .code
            .as_known()
            .is_none()
            .then(|| ledger.code.to_i32())
    } else if let Some(service) = gated_detail_code(detail).or_else(|| decode_service_code(detail))
    {
        service.name.is_none().then_some(service.number)
    } else {
        None
    };
    raw.map(|raw| known_or_unknown_code(None, raw))
}

/// Whether a detail is a service detail with a code this SDK can name. One that
/// is empty or undecodable proves nothing.
/// The code of an order detail whose code ends in `_OUTCOME_UNKNOWN`, a
/// write that may have applied, or `None`.
pub(crate) fn outcome_unknown_code(detail: &ErrorDetail) -> Option<String> {
    let order = decode_order_error_detail(detail)?;
    let code = order_error_code(order.code);
    is_outcome_unknown_code(&code).then_some(code)
}

pub(crate) fn carries_contract_code(detail: &ErrorDetail) -> bool {
    let decodes = decode_auth_error_detail(detail).is_some()
        || decode_rate_limit_detail(detail).is_some()
        || decode_order_error_detail(detail).is_some()
        || decode_ledger_error_detail(detail).is_some()
        || gated_detail_code(detail).is_some()
        || decode_service_code(detail).is_some();
    decodes && !is_placeholder_detail(detail) && !has_future_code(detail)
}

/// Contract REST codes that no generated error enum names.
const REST_ONLY_CODES: [&str; 19] = [
    "API_KEY_POLICY_NOT_FOUND",
    "INVALID_BEFORE_TS_NS",
    "INVALID_DEPTH",
    "INVALID_END_TIME",
    "INVALID_LIMIT",
    "INVALID_OFFSET",
    "INVALID_ORDER_STATUS",
    "INVALID_PAGE_TOKEN",
    "INVALID_START_TIME",
    "INVALID_SYMBOL",
    "INVALID_TRIGGER_ID",
    "INVALID_TRIGGER_STATUS",
    "ORDER_ID_REQUIRED",
    "REQUEST_TOO_LARGE",
    "ROLE_SPOT_TRADE_DENY",
    // The server refuses an SDK version below the environment's minimum with
    // its upgrade message.
    "SDK_VERSION_UNSUPPORTED",
    "SERVER_ERROR",
    "TRAILING_STOP_ORDER_TYPE_UNSUPPORTED",
    "TRIGGER_ID_REQUIRED",
];

/// Whether the contract defines this REST problem `code`. A mutation's unknown
/// outcome is recognised by its suffix, including one added to the contract
/// after this SDK was generated.
pub(crate) fn is_recognised_rest_code(code: &str) -> bool {
    if code.is_empty() || is_placeholder_code(code) {
        return false;
    }
    if is_outcome_unknown_code(code) || REST_ONLY_CODES.contains(&code) {
        return true;
    }
    let prefixed = format!("ERROR_CODE_{code}");
    let auth = format!("AUTH_{code}");
    [code, prefixed.as_str()].iter().any(|name| {
        OrderErrorCode::from_proto_name(name).is_some()
            || gated_code_named(name)
            || LedgerErrorCode::from_proto_name(name).is_some()
    }) || [code, auth.as_str()]
        .iter()
        .any(|name| AuthErrorCode::from_proto_name(name).is_some())
}

impl Error {
    /// Original REST metadata, when a REST problem supplied this error.
    /// For `Error::Api`, this decodes the synthetic JSON `http_problem` metadata entry.
    pub fn http_problem(&self) -> Option<crate::problem::HttpProblem> {
        match self {
            Self::AdmissionUnavailable { problem, .. }
            | Self::GatewayTimeout { problem, .. }
            | Self::ApiKeyRejected { problem, .. }
            | Self::PermissionDenied { problem, .. }
            | Self::TimestampSkew { problem, .. }
            | Self::SessionRequired { problem, .. } => problem.as_deref().cloned(),
            Self::Api { metadata, .. } => metadata
                .iter()
                .find(|(key, _)| key == "http_problem")
                .and_then(|(_, value)| serde_json::from_str(value).ok()),
            _ => None,
        }
    }

    pub(crate) fn with_http_problem(mut self, value: crate::problem::HttpProblem) -> Self {
        match &mut self {
            Self::GatewayTimeout { code, problem, .. } => {
                // An order code reads as every order path names it.
                if code.is_none() && !value.code.is_empty() {
                    *code = order_codes::from_status_code(&value.code);
                }
                *problem = Some(Box::new(value));
            }
            Self::AdmissionUnavailable { problem, .. }
            | Self::ApiKeyRejected { problem, .. }
            | Self::PermissionDenied { problem, .. }
            | Self::TimestampSkew { problem, .. }
            | Self::SessionRequired { problem, .. } => *problem = Some(Box::new(value)),
            Self::Server { code, .. } => {
                // A REST problem's code: an order code reads as every order
                // path names it (ERROR_CODE_UPSTREAM_ERROR), and any other
                // code (SERVICE_UNAVAILABLE) as sent.
                if code.is_none() && !value.code.is_empty() {
                    *code = order_codes::from_status_code(&value.code);
                }
            }
            Self::Api { metadata, .. } => {
                if let Ok(encoded) = serde_json::to_string(&value) {
                    metadata.push(("http_problem".into(), encoded));
                }
            }
            _ => {}
        }
        self
    }

    /// This error with every URL its fields quote as
    /// [`crate::transport::redact_text`] names it: no userinfo, query or
    /// fragment, and a proxy URL from the environment as `[proxy]`. The
    /// variant, codes and causes stay as they are.
    pub(crate) fn redacted(self) -> Self {
        fn text(value: String) -> String {
            crate::transport::redact_text(&value)
        }
        fn problem(
            value: Option<Box<crate::problem::HttpProblem>>,
        ) -> Option<Box<crate::problem::HttpProblem>> {
            value.map(|mut problem| {
                problem.code = text(std::mem::take(&mut problem.code));
                problem.detail = text(std::mem::take(&mut problem.detail));
                problem.problem_type = text(std::mem::take(&mut problem.problem_type));
                problem
            })
        }
        match self {
            Self::Auth { message, answer } => Self::Auth {
                message: text(message),
                answer,
            },
            Self::PermissionDenied {
                message,
                status,
                code,
                context,
                endpoint,
                problem: p,
                answer,
            } => Self::PermissionDenied {
                message: text(message),
                status,
                code,
                context: text(context),
                endpoint: text(endpoint),
                problem: problem(p),
                answer,
            },
            Self::Validation(message) => Self::Validation(text(message)),
            Self::CatalogHydration(inner) => Self::CatalogHydration(Box::new(inner.redacted())),
            Self::CatalogLoad(mut failure) => {
                failure.source = failure.source.redacted();
                Self::CatalogLoad(failure)
            }
            Self::Transport { message, answer } => Self::Transport {
                message: text(message),
                answer,
            },
            Self::JsonRpc {
                method,
                code,
                message,
            } => Self::JsonRpc {
                method,
                code,
                message: text(message),
            },
            Self::UserOperationOutcomeUnknown {
                user_operation_hash,
                source,
            } => Self::UserOperationOutcomeUnknown {
                user_operation_hash,
                source: Box::new(source.redacted()),
            },
            Self::ResponseContract { context, message } => Self::ResponseContract {
                context: text(context),
                message: text(message),
            },
            // Counts, a status and order IDs: nothing to redact.
            incomplete @ Self::StopAllTradingIncomplete { .. } => incomplete,
            Self::RateLimit {
                code,
                message,
                retry_after,
                detail,
                cause_code,
                level_index,
                answer,
            } => Self::RateLimit {
                code,
                cause_code,
                level_index,
                message: text(message),
                retry_after,
                detail: detail.map(|mut detail| {
                    for field in [
                        &mut detail.reason,
                        &mut detail.operation_id,
                        &mut detail.policy_class,
                        &mut detail.scope,
                        &mut detail.refill_model,
                    ] {
                        *field = text(std::mem::take(field));
                    }
                    detail
                }),
                answer,
            },
            Self::Server {
                message,
                code,
                answer,
            } => Self::Server {
                message: text(message),
                code,
                answer,
            },
            Self::AdmissionUnavailable {
                message,
                code,
                problem: p,
                answer,
            } => Self::AdmissionUnavailable {
                message: text(message),
                code,
                problem: problem(p),
                answer,
            },
            Self::GatewayTimeout {
                message,
                code,
                problem: p,
                answer,
            } => Self::GatewayTimeout {
                message: text(message),
                code,
                answer,
                problem: problem(p),
            },
            Self::Api {
                message,
                code,
                metadata,
                violations,
                answer,
            } => Self::Api {
                message: text(message),
                code,
                metadata: metadata
                    .into_iter()
                    .map(|(key, value)| (key, text(value)))
                    .collect(),
                violations: violations
                    .into_iter()
                    .map(|mut violation| {
                        violation.message = text(violation.message);
                        violation
                    })
                    .collect(),
                answer,
            },
            Self::RouteNotFound { procedure, answer } => Self::RouteNotFound {
                procedure: text(procedure),
                answer,
            },
            Self::NotImplemented {
                message,
                code,
                answer,
            } => Self::NotImplemented {
                message: text(message),
                code,
                answer,
            },
            Self::TimestampSkew {
                status,
                problem: p,
                answer,
                window,
            } => Self::TimestampSkew {
                status,
                problem: problem(p),
                answer,
                window,
            },
            Self::ApiKeyRejected {
                status,
                code,
                problem: p,
                answer,
            } => Self::ApiKeyRejected {
                status,
                code,
                problem: problem(p),
                answer,
            },
            Self::SessionRequired {
                message,
                problem: p,
                answer,
            } => Self::SessionRequired {
                message: text(message),
                problem: problem(p),
                answer,
            },
            Self::Realtime { message, answer } => Self::Realtime {
                message: text(message),
                answer,
            },
            Self::RedirectRefused {
                context,
                status,
                answer,
            } => Self::RedirectRefused {
                context: text(context),
                status,
                answer,
            },
            // Template IDs, pair IDs and protocol positions only: nothing to
            // redact.
            #[cfg(feature = "marketdata")]
            Self::MarketStream(err) => Self::MarketStream(err),
            #[cfg(feature = "tradews")]
            Self::TradeSession(err) => Self::TradeSession(err.redacted()),
            Self::QueueOverflow { message, cause } => Self::QueueOverflow {
                message: text(message),
                cause: cause.map(|cause| Box::new(cause.redacted())),
            },
            Self::RealtimeSetupTimeout { channel, deadline } => {
                Self::RealtimeSetupTimeout { channel, deadline }
            }
            Self::SubscriptionEnded {
                channel,
                code,
                server_reason,
                reason,
                cause,
            } => Self::SubscriptionEnded {
                channel,
                code,
                server_reason: text(server_reason),
                reason,
                cause: cause.map(|cause| Box::new(cause.redacted())),
            },
        }
    }

    pub fn auth(msg: impl Into<String>) -> Self {
        Self::Auth {
            message: msg.into(),
            answer: None,
        }
    }

    /// [`Error::CatalogHydration`] for a hydration failure, unless it is one.
    pub(crate) fn catalog_hydration(failure: Error) -> Self {
        match failure {
            Self::CatalogHydration(_) => failure,
            other => Self::CatalogHydration(Box::new(other)),
        }
    }

    /// The hash of the UserOperation an [`Error::UserOperationOutcomeUnknown`]
    /// names: wait on it with
    /// [`crate::chain::PolyesterSmartAccount::wait_for_receipt`] instead of
    /// sending the calls again. `None` for any other error.
    pub fn user_operation_hash(&self) -> Option<&str> {
        match self {
            Self::UserOperationOutcomeUnknown {
                user_operation_hash,
                ..
            } => Some(user_operation_hash),
            _ => None,
        }
    }

    pub fn validation(msg: impl Into<String>) -> Self {
        Self::Validation(msg.into())
    }

    /// A request refused before sending for a mistake its API answers with
    /// `code`, naming no field: [`Error::Api`] with no answer, never
    /// retryable and never an unknown outcome.
    pub(crate) fn code_refusal(code: &str, message: impl Into<String>) -> Self {
        Self::Api {
            message: message.into(),
            code: code.to_owned(),
            metadata: Vec::new(),
            violations: Vec::new(),
            answer: None,
        }
    }

    pub fn transport(msg: impl Into<String>) -> Self {
        Self::Transport {
            message: msg.into(),
            answer: None,
        }
    }

    pub fn response_contract(context: impl Into<String>, message: impl Into<String>) -> Self {
        Self::ResponseContract {
            context: context.into(),
            message: message.into(),
        }
    }

    pub fn realtime(msg: impl Into<String>) -> Self {
        Self::Realtime {
            message: msg.into(),
            answer: None,
        }
    }

    pub fn queue_overflow(msg: impl Into<String>) -> Self {
        Self::QueueOverflow {
            message: msg.into(),
            cause: None,
        }
    }

    /// [`Error::QueueOverflow`] of a subscription whose buffer filled while
    /// it waited to recover from `cause`, if any.
    pub(crate) fn queue_overflow_after(msg: impl Into<String>, cause: Option<Error>) -> Self {
        Self::QueueOverflow {
            message: msg.into(),
            cause: cause.map(Box::new),
        }
    }

    /// Whether retrying may succeed after backoff.
    ///
    /// Unknown mutation outcomes ([`Self::mutation_outcome_unknown`]) always
    /// return false, including bare server and transport failures. Read back
    /// before sending a mutation again; safe reads may retry explicitly. A
    /// client order ID enables lookup, not exact replay.
    ///
    /// A service error code is read by the service that answered it: the
    /// ConnectRPC detail's, or over REST the one the request path names
    /// (trigger calls answer with the orders codes). As the answer to a call
    /// of another service a detail proves nothing, whatever its code: the
    /// outcome is unknown. An answer with several details is retryable only
    /// when every one is, in any order. A code is retryable only where the
    /// contract says to retry it:
    ///
    /// - a code whose own contract status is `unavailable`, answered
    ///   ConnectRPC `unavailable` or HTTP 503 by an orders, triggers,
    ///   withdraw, internal transfer, ledger, alerts, market data, heatmap or
    ///   order book call ([`Error::AdmissionUnavailable`]), such as
    ///   `ERROR_CODE_PAIR_BACKLOGGED` or `ERROR_CODE_FEE_SCHEDULE_UNAVAILABLE`,
    ///   and the price band read's `PRICE_BAND_STALE` and `PRICE_BAND_UNKNOWN`
    ///   and the auction read's `AUCTION_STALE` and `AUCTION_UNKNOWN`, never as
    ///   the answer to a write; not `ERROR_CODE_ACCOUNT_ROUTING_INVALID`, nor a
    ///   withdraw or internal transfer code that leaves the outcome unknown
    ///   ([`Self::mutation_outcome_unknown`]);
    /// - rate refusals (replay capacity included), but not a rate limiter that
    ///   could not decide ([`problem_codes::RATE_LIMIT_AUTHORITY_UNAVAILABLE`]),
    ///   and timestamp skew;
    /// - orders `ERROR_CODE_ACCOUNT_REPAIRING`,
    ///   `ERROR_CODE_REQUEST_DEADLINE_EXCEEDED` and
    ///   `ERROR_CODE_REQUEST_TIMESTAMP_AHEAD`, and internal transfer
    ///   `ERROR_CODE_DUST_BUSY`, each from its own service and under any
    ///   status but `unavailable`;
    /// - withdraw and internal transfer `ERROR_CODE_REQUEST_DEADLINE_EXCEEDED`,
    ///   under any status, to send again with the same idempotency key;
    /// - orders `ERROR_CODE_BORROW_CAPACITY_UNAVAILABLE`,
    ///   `ERROR_CODE_INDEX_PRICE_STALE`, `ERROR_CODE_LENDING_POOL_UNAVAILABLE`
    ///   and `ERROR_CODE_CAPITAL_VIEW_UNAVAILABLE`, from the orders or
    ///   triggers service under any status;
    /// - `AUTH_TEMPORARILY_UNAVAILABLE`, the alert service's
    ///   `PRICE_UNAVAILABLE` from its ConnectRPC detail, and the claims
    ///   service's `ERROR_CODE_CLAIM_TEMPORARILY_UNAVAILABLE` and
    ///   `ERROR_CODE_CONFLICT`, the latter only answered `aborted` or HTTP
    ///   409.
    ///
    /// A trading WebSocket refusal is retryable by the same orders codes, such
    /// as `PAIR_BACKLOGGED`, `POLICY_UNAVAILABLE` and `PRICE_LEVELS_EXHAUSTED`,
    /// and `UNAVAILABLE`, unless its outcome is unknown.
    ///
    /// Any other code answered `aborted` or HTTP 409 is a definite refusal
    /// that is not retryable.
    pub fn is_retryable(&self) -> bool {
        if self.mutation_outcome_unknown() {
            return false;
        }
        match self {
            #[cfg(feature = "tradews")]
            Self::TradeSession(trade) => trade.is_retryable(),
            Self::RateLimit { .. }
            | Self::AdmissionUnavailable { .. }
            | Self::TimestampSkew { .. } => true,
            // A code retryable by its contract is retryable only from the
            // service that defines it (trigger calls answer with the orders
            // codes), and only under the status the contract says.
            Self::Api { code, .. } => {
                let not_unavailable = self.answer().is_none_or(|answer| answer.status != 503);
                code == auth_codes::TEMPORARILY_UNAVAILABLE
                    // Retryable by their contract whatever status carries them.
                    || (retryable_order_code(code)
                        && (self.service_is(ORDERS_PACKAGE) || self.service_is("triggers.v1")))
                    || ((code == order_codes::ACCOUNT_REPAIRING
                        || code == order_codes::REQUEST_DEADLINE_EXCEEDED
                        || code == order_codes::REQUEST_TIMESTAMP_AHEAD)
                        && not_unavailable
                        && self.answered_by(&[ORDERS_PACKAGE, "triggers.v1"]))
                    // This attempt was not committed in time: send the same
                    // request again with the same idempotency key.
                    || (code == order_codes::REQUEST_DEADLINE_EXCEEDED
                        && self.answered_by(&[WITHDRAW_PACKAGE, TRANSFER_PACKAGE]))
                    || (code == transfer_codes::DUST_BUSY
                        && not_unavailable
                        && self.answered_by(&[TRANSFER_PACKAGE]))
                    // A ConnectRPC alerts detail: nothing was created or changed.
                    || (code == alert_codes::PRICE_UNAVAILABLE
                        && self.service_is(ALERTS_PACKAGE)
                        && self.http_problem().is_none())
                    // "Please try again later." Nothing was paid.
                    || (code == claim_codes::CLAIM_TEMPORARILY_UNAVAILABLE
                        && self.service_is(CLAIMS_PACKAGE))
                    // "Retry the request." only as the claims service's
                    // refusal answered `aborted` (HTTP 409): withdraw and
                    // internal transfers use the same code for a conflict
                    // with existing state.
                    || (code == claim_codes::CONFLICT
                        && self.api_metadata(SERVICE_METADATA) == Some(CLAIMS_SERVICE)
                        && self.answer().is_some_and(|answer| answer.status == 409))
            }
            _ => false,
        }
    }

    /// Whether this error can occur after the server accepted a mutation.
    ///
    /// A service error code is read by the service that answered it: the
    /// ConnectRPC detail's, or over REST the one the request path names
    /// (trigger calls answer with the orders codes). True when nothing
    /// proves the outcome: transport, server and response-contract errors
    /// (a ConnectRPC error with a `null` detail included), deadlines, a 504
    /// (apart from the final order codes below and a withdraw or internal
    /// transfer detail's `ERROR_CODE_REQUEST_DEADLINE_EXCEEDED`), any HTTP error with no
    /// recognised code except a 401 or 403, a bare 404, and a code answered
    /// `unavailable` or 503 whose own contract status is another. True for a
    /// rate limiter that could not decide
    /// ([`problem_codes::RATE_LIMIT_AUTHORITY_UNAVAILABLE`]), under any
    /// status. True when any one of an answer's ConnectRPC details leaves the
    /// outcome unknown, in whatever order they came: another service's detail
    /// and one that does not decode always do. True for
    /// `ERROR_CODE_PAIR_BACKLOGGED`, `ERROR_CODE_CELL_BACKLOGGED` and
    /// `ERROR_CODE_SHARD_BACKLOGGED` answering a whole `orders.batch_create`
    /// or `orders.batch_cancel` under any status (an [`Error::Server`]): other
    /// items may be in effect. To any other call they are a retryable refusal.
    /// True for
    /// an unrecognised code answered with a server failure: an enum number
    /// this SDK can't name under ConnectRPC `unavailable`, `internal`,
    /// `unknown`, `data_loss`, `canceled` or `deadline_exceeded`, or a REST
    /// code the called service does not define at any 5xx.
    ///
    /// True for every code ending in `_OUTCOME_UNKNOWN`, such as an order
    /// create, cancel or modify or a trigger create or change that was sent
    /// but not confirmed in time ([`order_codes::OUTCOME_UNKNOWN`]): it may
    /// still apply. True for the generic codes a service can answer for a
    /// write it may have applied, under every status: orders and triggers
    /// `ERROR_CODE_UNAVAILABLE` and `ERROR_CODE_UPSTREAM_ERROR`,
    /// `ERROR_CODE_INTERNAL_ERROR` from orders, triggers, withdraw, internal
    /// transfers and claims, `SERVICE_UNAVAILABLE` from withdraw, internal
    /// transfers, swap, the AI assistant, strategies and price alerts, swap
    /// `REQUEST_DEADLINE_EXCEEDED`, lending `OUTCOME_UNKNOWN`, and
    /// the withdraw codes `ERROR_CODE_CONFLICT`,
    /// `ERROR_CODE_FUNDS_LOCK_CONFLICT`, `ERROR_CODE_WITHDRAWAL_UNRESOLVED`,
    /// `ERROR_CODE_ACCOUNT_SHARD_UNAVAILABLE`,
    /// `ERROR_CODE_CAPITAL_VIEW_UNAVAILABLE`, `ERROR_CODE_FEE_UNAVAILABLE`,
    /// `ERROR_CODE_SUPPLY_UNAVAILABLE`, `ERROR_CODE_STEP_UP_UNAVAILABLE` and
    /// `ERROR_CODE_DESTINATION_VALIDATION_UNAVAILABLE`, and the internal
    /// transfer codes `ERROR_CODE_FUNDS_LOCK_CONFLICT`,
    /// `ERROR_CODE_ACCOUNT_SHARD_UNAVAILABLE`,
    /// `ERROR_CODE_CAPITAL_VIEW_UNAVAILABLE` and
    /// `ERROR_CODE_STEP_UP_UNAVAILABLE`, for which an earlier attempt with the same idempotency key may have moved the funds. These are
    /// read before anything else the answer carries, so no backoff hint,
    /// field violation, other detail or status changes them. None of these
    /// is retryable. On a read they mean nothing was written, and the read
    /// may be sent again.
    ///
    /// False for a definite answer: a refusal with a code its service
    /// defines, the five order codes the contract marks final from an orders
    /// or triggers call under every status (504 included), and an
    /// unrecognised code answered `aborted` or in a REST 4xx problem other
    /// than a 401 or 403 (an [`Error::Api`] that keeps the code as sent). A
    /// version or ID mismatch is such a refusal: read the resource again,
    /// then decide.
    ///
    /// Callers must treat these failures as ambiguous: read the order or
    /// trigger back first and reuse the original request or idempotency key
    /// if a retry is necessary.
    pub fn mutation_outcome_unknown(&self) -> bool {
        match self {
            Self::Transport { .. }
            | Self::UserOperationOutcomeUnknown { .. }
            | Self::ResponseContract { .. }
            | Self::Server { .. }
            | Self::GatewayTimeout { .. }
            | Self::RouteNotFound { .. } => true,
            Self::Api { code, .. } => is_outcome_unknown_code(code),
            Self::JsonRpc { method, code, .. } => !is_jsonrpc_refusal_code(method, *code),
            #[cfg(feature = "tradews")]
            Self::TradeSession(trade) => trade.mutation_outcome_unknown(),
            _ => false,
        }
    }

    /// The HTTP answer this error came from, its status and the delay it
    /// asked for: on every variant that can come from an answer, a server
    /// deadline ([`Error::Transport`]), an authentication or permission
    /// refusal and an answer whose body cannot be read included. `None` for an
    /// error with no answer behind it, such as a refused connection or a check
    /// made before sending. The SDK captures it once, where it maps the
    /// answer.
    pub fn answer(&self) -> Option<&AnswerMeta> {
        match self {
            Self::Auth { answer, .. }
            | Self::PermissionDenied { answer, .. }
            | Self::Transport { answer, .. }
            | Self::RateLimit { answer, .. }
            | Self::Server { answer, .. }
            | Self::AdmissionUnavailable { answer, .. }
            | Self::GatewayTimeout { answer, .. }
            | Self::Api { answer, .. }
            | Self::RouteNotFound { answer, .. }
            | Self::NotImplemented { answer, .. }
            | Self::TimestampSkew { answer, .. }
            | Self::ApiKeyRejected { answer, .. }
            | Self::SessionRequired { answer, .. }
            | Self::Realtime { answer, .. }
            | Self::RedirectRefused { answer, .. } => answer.as_deref(),
            Self::UserOperationOutcomeUnknown { source, .. } => source.answer(),
            // The refusal the overflowed subscription waited on.
            Self::QueueOverflow {
                cause: Some(cause), ..
            } => cause.answer(),
            #[cfg(feature = "tradews")]
            Self::TradeSession(crate::tradews::TradeError::Upgrade { answer, .. }) => {
                answer.as_deref()
            }
            _ => None,
        }
    }

    /// The delay in seconds the answer behind this error asked for with
    /// `Retry-After` (or `Retry-After-Ms`), or a rate-limit detail's
    /// `retry_after_ms` first for [`Error::RateLimit`]; `None` when it named
    /// none (a missing or unreadable `Retry-After` and no other delay
    /// header) or there was no answer. A `Retry-After` HTTP-date gives the
    /// time left until that date, measured when the SDK reads the answer, and
    /// `Some(0.0)`, retry now, once it has passed; it is read after
    /// `Retry-After-Ms`, which wins when both are sent. The SDK's own retries
    /// of safe reads wait at least this long, and at least their own backoff.
    pub fn retry_after(&self) -> Option<f64> {
        match self {
            Self::RateLimit {
                retry_after: Some(seconds),
                ..
            } => Some(*seconds),
            #[cfg(feature = "tradews")]
            Self::TradeSession(crate::tradews::TradeError::Upgrade { answer, .. }) => {
                answer.as_deref().and_then(|answer| answer.retry_after)
            }
            #[cfg(feature = "tradews")]
            Self::TradeSession(trade) => trade.retry_after().map(|d| d.as_secs_f64()),
            Self::QueueOverflow {
                cause: Some(cause), ..
            } => cause.retry_after(),
            _ => self.answer().and_then(|answer| answer.retry_after),
        }
    }

    /// This error carrying `answer`, the HTTP answer it came from, unless it
    /// already carries one or cannot come from an answer.
    pub(crate) fn with_answer(mut self, meta: AnswerMeta) -> Self {
        // A variant's own status reports the answer's real one too.
        match &mut self {
            Self::PermissionDenied { status, .. }
            | Self::TimestampSkew { status, .. }
            | Self::ApiKeyRejected { status, .. }
            | Self::RedirectRefused { status, .. } => *status = meta.status,
            _ => {}
        }
        match &mut self {
            Self::Auth { answer, .. }
            | Self::PermissionDenied { answer, .. }
            | Self::Transport { answer, .. }
            | Self::RateLimit { answer, .. }
            | Self::Server { answer, .. }
            | Self::AdmissionUnavailable { answer, .. }
            | Self::GatewayTimeout { answer, .. }
            | Self::Api { answer, .. }
            | Self::RouteNotFound { answer, .. }
            | Self::NotImplemented { answer, .. }
            | Self::TimestampSkew { answer, .. }
            | Self::ApiKeyRejected { answer, .. }
            | Self::SessionRequired { answer, .. }
            | Self::Realtime { answer, .. }
            | Self::RedirectRefused { answer, .. } => {
                if answer.is_none() {
                    *answer = Some(Box::new(meta));
                }
            }
            _ => {}
        }
        self
    }

    /// Structured error code: the auth.v1.AuthErrorDetail (or other service)
    /// code of an [`Error::Api`] or [`Error::NotImplemented`], the code of an
    /// [`Error::ApiKeyRejected`], `TIMESTAMP_SKEW` for [`Error::TimestampSkew`],
    /// `AUTH_SESSION_KIND_NOT_ALLOWED` for [`Error::SessionRequired`], and the
    /// auth code of an [`Error::RateLimit`], such as
    /// `AUTH_REPLAY_CAPACITY_EXHAUSTED`.
    pub fn auth_error_code(&self) -> Option<&str> {
        match self {
            Self::Api { code, .. } | Self::ApiKeyRejected { code, .. } => Some(code.as_str()),
            Self::NotImplemented { code, .. } => code.as_deref(),
            Self::RateLimit {
                code: Some(code), ..
            } if code.starts_with("AUTH_") => Some(code.as_str()),
            Self::TimestampSkew { .. } => Some(auth_codes::TIMESTAMP_SKEW),
            Self::SessionRequired { .. } => Some(auth_codes::SESSION_KIND_NOT_ALLOWED),
            _ => None,
        }
    }

    /// Why the request's credentials or session were refused, as an
    /// `auth.v1.AuthErrorCode`, whichever transport answered: ConnectRPC's
    /// `auth.v1.AuthErrorDetail`, or a REST problem or API-gateway `code`
    /// read as [`auth_codes::from_rest_code`] does. For example
    /// `AUTH_TIMESTAMP_SKEW` (retryable, see [`Self::TimestampSkew`]),
    /// `AUTH_SIGNATURE_INVALID`, `AUTH_IP_NOT_ALLOWED` or
    /// `AUTH_SESSION_KIND_NOT_ALLOWED`.
    ///
    /// `None` for an error that carries no auth reason, and for a reason
    /// this SDK version does not know: [`Self::auth_error_code`] still
    /// returns its raw code.
    pub fn auth_code(&self) -> Option<AuthErrorCode> {
        match self {
            Self::Api { code, .. }
            | Self::ApiKeyRejected { code, .. }
            | Self::PermissionDenied { code, .. } => auth_codes::from_rest_code(code),
            Self::RateLimit {
                code: Some(code), ..
            } => AuthErrorCode::from_proto_name(code),
            Self::TimestampSkew { .. } => Some(AuthErrorCode::AUTH_TIMESTAMP_SKEW),
            Self::SessionRequired { .. } => Some(AuthErrorCode::AUTH_SESSION_KIND_NOT_ALLOWED),
            _ => None,
        }
    }

    /// True for [`Self::SessionRequired`]: a session-only method was called
    /// with an account API key.
    pub fn is_session_required(&self) -> bool {
        matches!(self, Self::SessionRequired { .. })
    }

    /// The request fields an [`Error::Api`] names to fix; empty for every
    /// other error.
    pub fn violations(&self) -> &[OrderFieldViolation] {
        match self {
            Self::Api { violations, .. } => violations,
            _ => &[],
        }
    }

    /// True when an order cancel (or change) was refused because the order
    /// has already ended (`ERROR_CODE_ORDER_ALREADY_TERMINAL`): filled,
    /// expired or canceled, by an earlier cancel or otherwise. A repeated
    /// cancel of an order it ended answers this too. Treat it as "already
    /// done" and read the order for how it ended.
    ///
    /// It matches that code only. An ended order can also answer
    /// `ERROR_CODE_ORDER_UNKNOWN` ([`Self::is_order_unknown`]); for an order
    /// the caller knows ended, that is done too.
    pub fn is_order_already_terminal(&self) -> bool {
        self.auth_error_code() == Some(order_codes::ORDER_ALREADY_TERMINAL)
    }

    /// Sets the window a timestamp-skew refusal states, when it has none yet;
    /// any other error is returned unchanged.
    pub(crate) fn with_timestamp_window(mut self, found: Option<TimestampWindow>) -> Self {
        if let Self::TimestampSkew { window, .. } = &mut self
            && window.is_none()
        {
            *window = found;
        }
        self
    }

    /// The server time and receive window a timestamp-skew refusal states
    /// ([`Error::TimestampSkew`]), to resync the clock from the refusal
    /// alone; `None` for every other error, and for a skew refusal that
    /// carries no readable window.
    pub fn timestamp_window(&self) -> Option<TimestampWindow> {
        match self {
            Self::TimestampSkew { window, .. } => *window,
            _ => None,
        }
    }

    /// True when a cancel or change named an order the exchange cannot
    /// confirm (`ERROR_CODE_ORDER_UNKNOWN`, ConnectRPC `not_found`). It does
    /// not prove the order never existed: an order that ended answers it by
    /// client order ID once that ID's window (at least 90 seconds after the
    /// order ended) has passed, and by order ID after exchange maintenance,
    /// such as a market listing or a recovery, that the order ended before.
    /// An open order is never reported unknown under its own order ID and
    /// market. For an order the caller placed and knows ended, treat it as
    /// done; otherwise read the order: an ended status means nothing is left
    /// to cancel or modify. Not retryable.
    pub fn is_order_unknown(&self) -> bool {
        self.auth_error_code() == Some(order_codes::ORDER_UNKNOWN)
    }

    /// Names the called procedure (`/package.Service/Method`) on an
    /// [`Error::PermissionDenied`] whose answer did not: a ConnectRPC error
    /// carries no request path. A batch create or batch cancel answered a
    /// code of [`batch_backlogged`], under any status, becomes an
    /// [`Error::Server`], whose outcome is unknown.
    pub(crate) fn for_procedure(self, procedure: &str) -> Self {
        if let Some(code) = kept_code(&self).filter(|code| batch_backlogged(procedure, code)) {
            // A REST problem at 401 or 403 keeps its code as sent.
            let code = order_codes::from_status_code(&code).unwrap_or(code);
            return as_unknown_outcome(self, Some(code));
        }
        match self {
            Self::PermissionDenied {
                message,
                status,
                code,
                context,
                endpoint,
                problem,
                answer,
            } if endpoint.is_empty() => Self::PermissionDenied {
                message,
                status,
                code,
                context: if context.is_empty() {
                    procedure.trim_start_matches('/').to_owned()
                } else {
                    context
                },
                endpoint: procedure.to_owned(),
                problem,
                answer,
            },
            other => other,
        }
    }

    /// True when a trigger cancel, pause, resume or modify was refused
    /// because the trigger has already ended
    /// (`ERROR_CODE_TRIGGER_STATUS_INVALID`, HTTP 400): completed, canceled
    /// or failed, by an earlier cancel or otherwise. A repeat of a cancel
    /// that succeeded answers this too, for at least 90 seconds after the
    /// trigger ended. Treat it as "already done" and read the trigger for
    /// how it ended.
    ///
    /// After those 90 seconds the same call may answer
    /// `ERROR_CODE_TRIGGER_NOT_FOUND` ([`order_codes::TRIGGER_NOT_FOUND`])
    /// instead, which this does not report: that code also means the ID names
    /// none of the account's triggers. Treat it as done only for a trigger
    /// you know you created.
    pub fn is_trigger_already_ended(&self) -> bool {
        self.auth_error_code() == Some(order_codes::TRIGGER_STATUS_INVALID)
    }

    /// True when a request over the endpoint's size limit was refused
    /// ([`problem_codes::REQUEST_TOO_LARGE`]): REST HTTP 413, or ConnectRPC
    /// `resource_exhausted` with a `polyester.api.v1.RequestErrorDetail`
    /// naming it. Nothing changed, and the same request is refused again:
    /// reduce it to fit the limit ([`Self::request_limit_bytes`]). Never
    /// retried, and never a rate limit.
    pub fn is_request_too_large(&self) -> bool {
        matches!(self, Self::Api { code, .. } if code == problem_codes::REQUEST_TOO_LARGE)
    }

    /// With [`Self::is_request_too_large`]: the size limit the request is
    /// over, in bytes, as the ConnectRPC refusal's `limit_bytes` names it;
    /// `None` when the refusal names none, as a REST 413 does not.
    pub fn request_limit_bytes(&self) -> Option<u64> {
        if !self.is_request_too_large() {
            return None;
        }
        self.api_metadata(REQUEST_LIMIT_BYTES_METADATA)?
            .parse()
            .ok()
    }

    /// True when the request's `X-API-RECV-WINDOW` header was refused
    /// ([`auth_codes::RECV_WINDOW_INVALID`]). Not retryable without fixing
    /// the window.
    pub fn is_recv_window_invalid(&self) -> bool {
        self.auth_code() == Some(AuthErrorCode::AUTH_RECV_WINDOW_INVALID)
    }

    /// True when the API key's or account's share of the replay record is
    /// full ([`auth_codes::REPLAY_CAPACITY_EXHAUSTED`]). Retryable after a
    /// short backoff.
    pub fn is_replay_capacity_exhausted(&self) -> bool {
        matches!(self, Self::RateLimit { code: Some(code), .. } if code == auth_codes::REPLAY_CAPACITY_EXHAUSTED)
    }

    /// True when a write's time limit passed before it was admitted or
    /// committed ([`order_codes::REQUEST_DEADLINE_EXCEEDED`]). This attempt
    /// changed nothing; retryable. Send a withdrawal or an internal transfer
    /// again with the same idempotency key, never a new one.
    pub fn is_request_deadline_exceeded(&self) -> bool {
        match self {
            Self::Api { code, .. } => code == order_codes::REQUEST_DEADLINE_EXCEEDED,
            #[cfg(feature = "tradews")]
            Self::TradeSession(crate::tradews::TradeError::Rejected(reject)) => {
                reject.code == crate::tradews::RejectCode::REQUEST_DEADLINE_EXCEEDED
            }
            _ => false,
        }
    }

    /// True when a write's deadline lay too far ahead of the exchange clock
    /// ([`order_codes::REQUEST_TIMESTAMP_AHEAD`], trade WebSocket
    /// [`crate::tradews::RejectCode::REQUEST_TIMESTAMP_AHEAD`]). Nothing was
    /// executed; retryable.
    pub fn is_request_timestamp_ahead(&self) -> bool {
        match self {
            Self::Api { code, .. } => code == order_codes::REQUEST_TIMESTAMP_AHEAD,
            #[cfg(feature = "tradews")]
            Self::TradeSession(crate::tradews::TradeError::Rejected(reject)) => {
                reject.code == crate::tradews::RejectCode::REQUEST_TIMESTAMP_AHEAD
            }
            _ => false,
        }
    }

    /// What decided a [`Self::is_request_timestamp_ahead`] refusal over the
    /// API (ConnectRPC `ErrorDetail.deadline_horizon`, REST
    /// `deadlineHorizon`); `None` for every other error, and for one that
    /// carries no readable horizon. The trade WebSocket states its reading as
    /// [`crate::tradews::Reject::rejected_at`].
    pub fn deadline_horizon(&self) -> Option<DeadlineHorizon> {
        let [server, deadline, max] = DEADLINE_HORIZON_METADATA.map(|key| self.api_metadata(key));
        Some(DeadlineHorizon {
            server_time_ms: server?.parse().ok()?,
            deadline_ms: deadline?.parse().ok()?,
            max_deadline_ahead_ms: max?.parse().ok()?,
        })
    }

    /// True when a wallet login was refused because the wallet is already
    /// linked to another account ([`auth_codes::WALLET_ALREADY_LINKED`]).
    /// Terminal: log in with the account address the wallet already uses.
    pub fn is_wallet_already_linked(&self) -> bool {
        self.auth_error_code() == Some(auth_codes::WALLET_ALREADY_LINKED)
    }

    /// True for [`Self::NotImplemented`] and its narrower case
    /// [`Self::RouteNotFound`]: the server does not offer this call.
    pub fn is_not_implemented(&self) -> bool {
        matches!(
            self,
            Self::NotImplemented { .. } | Self::RouteNotFound { .. }
        )
    }

    /// Public ID of the order that already holds the client order ID, when a
    /// create is rejected with `ERROR_CODE_CONFLICT_DUPLICATE_CLIENT_ORDER_ID`
    /// and the server knows the holder. Read it with `orders.get` to learn
    /// its current state.
    pub fn existing_order_id(&self) -> Option<&str> {
        match self {
            Self::Api { metadata, .. } => metadata
                .iter()
                .find(|(key, _)| key == EXISTING_ORDER_ID_METADATA)
                .map(|(_, value)| value.as_str()),
            _ => None,
        }
    }

    /// With [`claim_codes::CLAIM_OUTCOME_UNKNOWN`]: the ID of today's claim
    /// whose payout result could not be confirmed, from
    /// `claims.v1.ErrorDetail.claim_id`. `None` for every other error.
    pub fn claim_id(&self) -> Option<&str> {
        self.api_metadata(CLAIM_ID_METADATA)
    }

    /// Marks an [`Error::Api`] read from a claims detail as the claims
    /// service's refusal (metadata `service` = `claims.v1.ClaimsService`), so
    /// its [`claim_codes::CONFLICT`] keeps the claims meaning. A REST problem
    /// names its service from the request path.
    pub(crate) fn with_claims_origin(self) -> Self {
        self.with_service(CLAIMS_SERVICE.to_owned())
    }

    /// Marks an [`Error::Api`] as `service`'s answer (metadata `service`,
    /// such as `orders.v1.OrdersService`), unless it already names one.
    fn with_service(mut self, service: String) -> Self {
        if let Self::Api { metadata, .. } = &mut self
            && !metadata.iter().any(|(key, _)| key == SERVICE_METADATA)
        {
            metadata.push((SERVICE_METADATA.to_owned(), service));
        }
        self
    }

    /// Whether an [`Error::Api`] names the service of proto package
    /// `package` as the one that answered it.
    fn service_is(&self, package: &str) -> bool {
        self.api_metadata(SERVICE_METADATA)
            .and_then(|service| service.rsplit_once('.'))
            .is_some_and(|(answered, _)| answered == package)
    }

    /// Whether an [`Error::Api`] came from a service of one of `packages`,
    /// or names no service: a typed detail names its own service, and a REST
    /// problem's code belongs to the service the request went to.
    fn answered_by(&self, packages: &[&str]) -> bool {
        self.api_metadata(SERVICE_METADATA).is_none_or(|service| {
            service
                .rsplit_once('.')
                .is_some_and(|(package, _)| packages.contains(&package))
        })
    }

    /// Whether the answer behind this error was HTTP 503, the status of
    /// ConnectRPC `unavailable`.
    fn api_metadata(&self, key: &str) -> Option<&str> {
        match self {
            Self::Api { metadata, .. } => metadata
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str()),
            _ => None,
        }
    }

    /// Why a market data request the caller can correct was refused (a bad
    /// page token, an unknown symbol, a timeframe a series lacks), from its
    /// `marketdata.v1.ErrorDetail`: for display, never to branch on, since
    /// its wording can change. Branch on the error's `code` (for example
    /// `PAGE_TOKEN_INVALID`), or on the message of a server that sends no
    /// code. `None` for every other error, and over
    /// REST, whose problem `detail` carries the same text.
    pub fn market_data_reason(&self) -> Option<&str> {
        self.api_metadata(MARKET_DATA_REASON_METADATA)
    }

    /// With `ERROR_CODE_DUST_NOT_ELIGIBLE`: each balance the refusal names
    /// and why it does not convert, from the ConnectRPC refusal's
    /// `transfer.v1.DustNotEligibleDetail`, in ascending asset ID order. Empty
    /// when that detail names no balance:
    /// [`Self::dust_payout_rounds_to_zero`] is then `Some(true)`. `None` for
    /// every other error, and over REST, whose refusal names the refused
    /// asset IDs only in its message.
    pub fn dust_not_eligible(&self) -> Option<Vec<crate::models::DustIneligibleSource>> {
        let sources = self.api_metadata(DUST_NOT_ELIGIBLE_METADATA)?;
        Some(
            sources
                .split(',')
                .filter_map(|item| {
                    let (asset_id, eligibility) = item.split_once(':')?;
                    Some(crate::models::DustIneligibleSource {
                        asset_id: asset_id.parse().ok()?,
                        eligibility: eligibility.to_owned(),
                    })
                })
                .collect(),
        )
    }

    /// With `ERROR_CODE_DUST_NOT_ELIGIBLE`, from the same detail as
    /// [`Self::dust_not_eligible`]: `Some(true)` when every quoted balance
    /// still converts but their payout, less the fee, rounds down to zero in
    /// the target asset, `Some(false)` when the refusal names refused balances
    /// instead. Never true for a quote. `None` whenever
    /// [`Self::dust_not_eligible`] is.
    pub fn dust_payout_rounds_to_zero(&self) -> Option<bool> {
        self.api_metadata(DUST_PAYOUT_ROUNDS_TO_ZERO_METADATA)?
            .parse()
            .ok()
    }

    /// The request field a withdraw-service refusal is about, from
    /// `chain.withdraw.v1.ErrorDetail.field_path`, such as
    /// `destinations[0].min_amount_e18`; `None` when it names none.
    pub fn withdraw_field_path(&self) -> Option<&str> {
        self.api_metadata(WITHDRAW_FIELD_PATH_METADATA)
    }

    /// With `ERROR_CODE_MIN_AMOUNT_BELOW_FLOOR`: the least amount, an
    /// unsigned integer in 18-decimal asset units as a decimal string, that a
    /// destination's minimum may be.
    pub fn withdraw_min_floor_e18(&self) -> Option<&str> {
        self.api_metadata(WITHDRAW_MIN_FLOOR_METADATA)
    }

    /// True for `ERROR_CODE_EXTERNAL_DESTINATION_COOLING_DOWN`: a withdrawal
    /// from a broker vault to an external destination added to its whitelist
    /// less than 24 hours ago. The destination is listed, so this is not a
    /// whitelist refusal; nothing was reserved, and the same withdrawal
    /// succeeds from [`Self::withdraw_payable_from`] on. Not
    /// [`Self::is_retryable`]: wait until then rather than retrying at once.
    pub fn is_withdraw_destination_cooling_down(&self) -> bool {
        matches!(self, Self::Api { code, .. } if code == withdraw_codes::EXTERNAL_DESTINATION_COOLING_DOWN)
    }

    /// True for `ERROR_CODE_ROUTE_SUSPENDED` (REST `ROUTE_SUSPENDED`):
    /// withdrawals of the asset to the destination network are temporarily
    /// suspended, so the withdrawal was refused before anything was
    /// reserved. The suspension is temporary: submit a new request once the
    /// route's `withdrawal_status` in `GetDepositWithdrawConfig` is `NORMAL`
    /// again. Nothing was reserved for the refused request, so a fresh
    /// request is safe. Final and not [`Self::is_retryable`]: repeating it
    /// while the route is `SUSPENDED` is refused the same way.
    pub fn is_withdraw_route_suspended(&self) -> bool {
        matches!(self, Self::Api { code, .. } if code == withdraw_codes::ROUTE_SUSPENDED)
    }

    /// True for `ERROR_CODE_DESTINATION_SWAP_DEPOSIT_ADDRESS` (REST
    /// `DESTINATION_SWAP_DEPOSIT_ADDRESS`): the withdrawal, or an auto-withdraw
    /// destination, names a deposit address issued for a Quick Swap. Such an
    /// address is never a withdrawal destination: a withdrawal could reach it
    /// after its swap stopped accepting deposits, and could then be neither
    /// swapped nor returned. A Polyester account's own deposit address is not
    /// affected. Nothing was reserved; on an auto-withdraw destination,
    /// [`Self::withdraw_field_path`] names it. Final and not
    /// [`Self::is_retryable`]: choose another destination.
    pub fn is_withdraw_destination_swap_deposit_address(&self) -> bool {
        matches!(self, Self::Api { code, .. } if code == withdraw_codes::DESTINATION_SWAP_DEPOSIT_ADDRESS)
    }

    /// True for `ERROR_CODE_IDEMPOTENCY_KEY_ABANDONED` (REST
    /// `IDEMPOTENCY_KEY_ABANDONED`): an internal transfer or batch was refused
    /// because its idempotency key is finished. A batch's key was abandoned
    /// with [`crate::services::InternalTransfersService::abandon_batch`] before
    /// any batch was submitted under it; a single transfer's funds could not
    /// be reserved, and another check then refused its retry. Nothing moved
    /// under the key and nothing ever will. Final and not
    /// [`Self::is_retryable`], and not an unknown outcome: submit the transfer
    /// or batch under a new idempotency key. False for the same code from any
    /// other service's call.
    pub fn is_idempotency_key_abandoned(&self) -> bool {
        self.is_transfer_refusal(transfer_codes::IDEMPOTENCY_KEY_ABANDONED)
    }

    /// Whether an internal transfer call was refused with `refusal`. A REST
    /// problem names the service it answered for; a ConnectRPC detail of the
    /// transfer service is a refusal only of that service's calls.
    fn is_transfer_refusal(&self, refusal: &str) -> bool {
        matches!(self, Self::Api { code, .. } if code == refusal)
            && self
                .api_metadata(SERVICE_METADATA)
                .is_none_or(|service| service.starts_with("transfer.v1."))
    }

    /// True for `ERROR_CODE_BATCH_REQUEST_HASH_MISMATCH`:
    /// [`crate::services::InternalTransfersService::abandon_batch_matching`]
    /// was refused because the batch stored under the idempotency key came
    /// from another create request than the legs given. The key and the funds
    /// are unchanged. Final and not [`Self::is_retryable`]: check which legs
    /// the key was created with. False for the same code from any other
    /// service's call.
    pub fn is_batch_request_hash_mismatch(&self) -> bool {
        self.is_transfer_refusal(transfer_codes::BATCH_REQUEST_HASH_MISMATCH)
    }

    /// With `AUTH_SOCIAL_ACCOUNT_COOLDOWN` or
    /// `AUTH_SOCIAL_CHANGE_LIMIT_REACHED`: the time from which the same
    /// request may succeed, from `auth.v1.AuthErrorDetail.retry_after`;
    /// `None` when the server sent none.
    pub fn retry_at(&self) -> Option<std::time::SystemTime> {
        let (seconds, nanos) = self
            .api_metadata(AUTH_RETRY_AFTER_METADATA)?
            .split_once('.')?;
        let duration = Duration::new(seconds.parse().ok()?, nanos.parse().ok()?);
        std::time::UNIX_EPOCH.checked_add(duration)
    }

    /// Why the refused order of a ladder can't be placed, when a trigger
    /// create is refused with `ERROR_CODE_LADDER_LEVEL_REJECTED`: the code
    /// that order would return as a single order, spelled like the error's
    /// own code (for example `ERROR_CODE_MAX_OPEN_ORDERS_PER_PAIR`), from
    /// `orders.v1.ErrorDetail.cause_code`. `None` for every other refusal.
    /// A ladder order refused for the account's rate limit is an
    /// [`Error::RateLimit`] whose code is `ERROR_CODE_LADDER_LEVEL_REJECTED`;
    /// it carries the cause (`ERROR_CODE_RATE_LIMIT_EXCEEDED`) and the index
    /// too.
    pub fn cause_code(&self) -> Option<&str> {
        match self {
            Self::RateLimit { cause_code, .. } => cause_code.as_deref(),
            _ => self.api_metadata(CAUSE_CODE_METADATA),
        }
    }

    /// With `ERROR_CODE_LADDER_LEVEL_REJECTED`: the refused order's
    /// zero-based index among the ladder's orders, the `i` of the violation
    /// path `trigger.strategy.ladder.levels[i]`, so `Some(0)` is the first
    /// order. `None` for every other refusal.
    pub fn level_index(&self) -> Option<u32> {
        match self {
            Self::RateLimit { level_index, .. } => *level_index,
            _ => self.api_metadata(LEVEL_INDEX_METADATA)?.parse().ok(),
        }
    }

    /// With `ERROR_CODE_EXTERNAL_DESTINATION_COOLING_DOWN`: when the
    /// destination can be paid; `None` when the server does not know yet.
    pub fn withdraw_payable_from(&self) -> Option<std::time::SystemTime> {
        self.api_metadata_time(WITHDRAW_PAYABLE_FROM_METADATA)
    }

    /// True for `ERROR_CODE_STATEMENT_HISTORY_UNAVAILABLE`
    /// ([`ledger_codes::STATEMENT_HISTORY_UNAVAILABLE`]): a balances
    /// statement export whose period starts before the account history.
    /// Nothing was created; create it again from
    /// [`Self::statement_history_available_from`] on. Not
    /// [`Self::is_retryable`].
    pub fn is_statement_history_unavailable(&self) -> bool {
        matches!(self, Self::Api { code, .. } if code == ledger_codes::STATEMENT_HISTORY_UNAVAILABLE)
    }

    /// With `ERROR_CODE_STATEMENT_HISTORY_UNAVAILABLE`: the earliest instant
    /// whose balances the account history holds, to the nanosecond, where a
    /// balances export's period may start. Read from the ConnectRPC detail's
    /// `history_available_from` or the REST problem's `historyAvailableFrom`;
    /// `None` when the answer names none.
    pub fn statement_history_available_from(&self) -> Option<std::time::SystemTime> {
        self.api_metadata_time(STATEMENT_HISTORY_AVAILABLE_FROM_METADATA)
    }

    /// An [`Error::Api`] metadata time written by `timestamp_metadata`.
    fn api_metadata_time(&self, key: &str) -> Option<std::time::SystemTime> {
        let (seconds, nanos) = self.api_metadata(key)?.split_once('.')?;
        let duration = Duration::new(seconds.parse().ok()?, nanos.parse().ok()?);
        std::time::UNIX_EPOCH.checked_add(duration)
    }

    /// True when the caller must enroll an MFA factor before continuing.
    pub fn is_mfa_enrollment_required(&self) -> bool {
        self.auth_error_code() == Some(auth_codes::MFA_NOT_ENROLLED)
    }

    /// True when the caller must retry with a fresh `X-Auth-Step-Up` proof.
    pub fn is_step_up_required(&self) -> bool {
        self.auth_error_code() == Some(auth_codes::STEP_UP_REQUIRED)
    }

    /// True when the caller needs a recent MFA-elevated interactive session.
    pub fn is_mfa_elevation_required(&self) -> bool {
        self.auth_error_code() == Some(auth_codes::MFA_ELEVATION_REQUIRED)
    }

    /// True when the final active MFA factor cannot be removed.
    pub fn is_mfa_last_factor_required(&self) -> bool {
        self.auth_error_code() == Some(auth_codes::MFA_LAST_FACTOR_REQUIRED)
    }

    /// True when a sub-account member call targeted the sub-account's owner
    /// ([`auth_codes::SUBACCOUNT_OWNER_ROLE_LOCKED`]): inviting the owner,
    /// accepting an invite for the owner, changing the owner's role or
    /// removing the owner. The owner's role can't be changed; the request
    /// changed nothing and is not retryable.
    ///
    /// ConnectRPC answers it as `failed_precondition` with an
    /// `auth.v1.AuthErrorDetail`, REST as HTTP 412 with the same code. Both
    /// map to [`Error::Api`] with this code.
    pub fn is_subaccount_owner_role_locked(&self) -> bool {
        self.auth_error_code() == Some(auth_codes::SUBACCOUNT_OWNER_ROLE_LOCKED)
    }
}

fn decode_detail_bytes(detail: &ErrorDetail) -> Option<Vec<u8>> {
    let value = detail.value.as_ref()?;
    STANDARD_NO_PAD
        .decode(value)
        .or_else(|_| STANDARD.decode(value))
        .ok()
}

fn decode_auth_error_detail(detail: &ErrorDetail) -> Option<AuthErrorDetail> {
    if !detail.type_url.ends_with("auth.v1.AuthErrorDetail") {
        return None;
    }
    AuthErrorDetail::decode_from_slice(&decode_detail_bytes(detail)?).ok()
}

fn decode_order_error_detail(detail: &ErrorDetail) -> Option<OrderErrorDetail> {
    if !detail.type_url.ends_with("orders.v1.ErrorDetail") {
        return None;
    }
    OrderErrorDetail::decode_from_slice(&decode_detail_bytes(detail)?).ok()
}

#[cfg(feature = "withdraw")]
fn decode_withdraw_error_detail(detail: &ErrorDetail) -> Option<WithdrawErrorDetail> {
    if !detail.type_url.ends_with("chain.withdraw.v1.ErrorDetail") {
        return None;
    }
    WithdrawErrorDetail::decode_from_slice(&decode_detail_bytes(detail)?).ok()
}

#[cfg(feature = "alerts")]
fn decode_alert_error_detail(detail: &ErrorDetail) -> Option<AlertErrorDetail> {
    if !detail.type_url.ends_with("alerts.v1.ErrorDetail") {
        return None;
    }
    AlertErrorDetail::decode_from_slice(&decode_detail_bytes(detail)?).ok()
}

#[cfg(feature = "claims")]
/// A daily reward refusal (`claims.v1.ErrorDetail`), keeping its code:
/// a rate limit is [`Error::RateLimit`], a payout delay and an unknown payout
/// result (naming the claim, [`Error::claim_id`]) an [`Error::Api`], any
/// other code answered as `unavailable` an [`Error::Server`], a missing
/// grant [`Error::PermissionDenied`], and every other code an [`Error::Api`].
fn claim_error(
    detail: ClaimErrorDetail,
    connect: ErrorCode,
    status: u16,
    raw_message: &str,
    fallback_message: String,
    header_retry: Option<f64>,
) -> Error {
    let code = known_or_unknown_code(
        detail.code.as_known().map(|c| c.proto_name()),
        detail.code.to_i32(),
    );
    match detail.code.as_known() {
        Some(ClaimErrorCode::ERROR_CODE_RATE_LIMIT_EXCEEDED) => {
            rate_limit_error(fallback_message, None, header_retry, Some(code))
        }
        // The contract states the outcome: nothing is paid now, and a
        // recorded claim is paid automatically. A known refusal.
        Some(
            ClaimErrorCode::ERROR_CODE_CLAIM_TEMPORARILY_UNAVAILABLE
            | ClaimErrorCode::ERROR_CODE_CLAIM_PAYOUT_UNAVAILABLE,
        ) => Error::Api {
            message: fallback_message,
            code,
            metadata: Vec::new(),
            violations: Vec::new(),
            answer: None,
        },
        Some(ClaimErrorCode::ERROR_CODE_CLAIM_OUTCOME_UNKNOWN) => Error::Api {
            message: fallback_message,
            code,
            metadata: if detail.claim_id.is_empty() {
                Vec::new()
            } else {
                vec![(CLAIM_ID_METADATA.to_owned(), detail.claim_id)]
            },
            violations: Vec::new(),
            answer: None,
        },
        // Answered unavailable, any other code proves no refusal.
        _ if connect == ErrorCode::Unavailable => Error::Server {
            message: fallback_message,
            code: Some(code),
            answer: None,
        },
        Some(ClaimErrorCode::ERROR_CODE_PERMISSION_DENIED)
            if connect == ErrorCode::PermissionDenied =>
        {
            Error::PermissionDenied {
                message: if raw_message.is_empty() {
                    fallback_message
                } else {
                    raw_message.to_owned()
                },
                status,
                code,
                context: "claims.v1.ClaimsService".to_owned(),
                endpoint: String::new(),
                problem: None,
                answer: None,
            }
        }
        Some(ClaimErrorCode::ERROR_CODE_UNAUTHENTICATED) => Error::auth(fallback_message),
        _ => Error::Api {
            message: fallback_message,
            code,
            metadata: Vec::new(),
            violations: Vec::new(),
            answer: None,
        },
    }
}

/// Whether `code`, with or without its `ERROR_CODE_` prefix, is
/// [`claim_codes::CLAIM_OUTCOME_UNKNOWN`].
fn is_claim_outcome_code(code: &str) -> bool {
    format!(
        "ERROR_CODE_{}",
        code.trim().trim_start_matches("ERROR_CODE_")
    ) == claim_codes::CLAIM_OUTCOME_UNKNOWN
}

/// The claim ID metadata of a REST problem that names one (a
/// CLAIM_OUTCOME_UNKNOWN), or none.
fn problem_claim_id_metadata(err: &ConnectError) -> Vec<(String, String)> {
    err.details
        .iter()
        .find(|d| d.type_url == crate::transport::PROBLEM_CLAIM_ID_TYPE)
        .and_then(|d| d.debug.as_ref())
        .and_then(|d| d.get("claim_id"))
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.is_empty())
        .map(|id| vec![(CLAIM_ID_METADATA.to_owned(), id.to_owned())])
        .unwrap_or_default()
}

/// Whether `detail` is a typed `claims.v1.ErrorDetail` naming
/// `ERROR_CODE_CLAIM_OUTCOME_UNKNOWN`.
pub(crate) fn is_claim_outcome_unknown(detail: &ErrorDetail) -> bool {
    #[cfg(feature = "claims")]
    return decode_claim_error_detail(detail).is_some_and(|claim| {
        claim.code.as_known() == Some(ClaimErrorCode::ERROR_CODE_CLAIM_OUTCOME_UNKNOWN)
    });
    #[cfg(not(feature = "claims"))]
    {
        let _ = detail;
        false
    }
}

#[cfg(feature = "claims")]
fn decode_claim_error_detail(detail: &ErrorDetail) -> Option<ClaimErrorDetail> {
    if !detail.type_url.ends_with("claims.v1.ErrorDetail") {
        return None;
    }
    ClaimErrorDetail::decode_from_slice(&decode_detail_bytes(detail)?).ok()
}

/// The code of a published service's `ErrorDetail` that carries no field this
/// SDK reads beyond its code: the AI assistant, strategies, swap,
/// notifications, market overview, market data, order book and profile
/// details.
struct ServiceCode {
    /// The proto package of the service's `ErrorDetail`, such as `ai.v1`.
    package: &'static str,
    /// The code's proto name, `None` for a number this SDK can't name.
    name: Option<&'static str>,
    number: i32,
}

/// The [`ServiceCode`] of `detail`, read only under its exact type name, so
/// that `swap.v1.ErrorDetail` never reads another package's detail.
fn decode_service_code(detail: &ErrorDetail) -> Option<ServiceCode> {
    fn read<M: Message, T: Enumeration>(
        detail: &ErrorDetail,
        package: &'static str,
        type_name: &str,
        code: impl Fn(&M) -> &buffa::EnumValue<T>,
    ) -> Option<ServiceCode> {
        if detail.type_url.rsplit('/').next() != Some(type_name) {
            return None;
        }
        let message = M::decode_from_slice(&decode_detail_bytes(detail)?).ok()?;
        let code = code(&message);
        Some(ServiceCode {
            package,
            name: code.as_known().map(|known| known.proto_name()),
            number: code.to_i32(),
        })
    }
    // A service's detail is read only when its feature compiles the service.
    #[cfg(feature = "ai")]
    if let Some(code) = read(detail, "ai.v1", "ai.v1.ErrorDetail", |d: &AiErrorDetail| {
        &d.code
    }) {
        return Some(code);
    }
    #[cfg(feature = "strategies")]
    if let Some(code) = read(
        detail,
        "strategies.v1",
        "strategies.v1.ErrorDetail",
        |d: &StrategiesErrorDetail| &d.code,
    ) {
        return Some(code);
    }
    #[cfg(feature = "swap")]
    if let Some(code) = read(
        detail,
        "swap.v1",
        "swap.v1.ErrorDetail",
        |d: &SwapErrorDetail| &d.code,
    ) {
        return Some(code);
    }
    #[cfg(feature = "lending")]
    if let Some(code) = read(
        detail,
        "lending.v1",
        "lending.v1.ErrorDetail",
        |d: &LendingErrorDetail| &d.code,
    ) {
        return Some(code);
    }
    #[cfg(feature = "notifications")]
    if let Some(code) = read(
        detail,
        "notifications.v1",
        "notifications.v1.ErrorDetail",
        |d: &NotificationErrorDetail| &d.code,
    ) {
        return Some(code);
    }
    #[cfg(feature = "marketoverview")]
    if let Some(code) = read(
        detail,
        "marketoverview.v1",
        "marketoverview.v1.ErrorDetail",
        |d: &MarketOverviewErrorDetail| &d.code,
    ) {
        return Some(code);
    }
    #[cfg(feature = "orderbook")]
    if let Some(code) = read(
        detail,
        ORDERBOOK_PACKAGE,
        "orderbook.v1.ErrorDetail",
        |d: &OrderBookErrorDetail| &d.code,
    ) {
        return Some(code);
    }
    if let Some(code) = read(
        detail,
        MARKETDATA_PACKAGE,
        "marketdata.v1.ErrorDetail",
        |d: &MarketDataErrorDetail| &d.code,
    ) {
        return Some(code);
    }
    read(
        detail,
        "auth.v1",
        "auth.v1.ProfileErrorDetail",
        |d: &ProfileErrorDetail| &d.code,
    )
}

/// The code of a withdraw, internal transfer, price alert or daily reward
/// detail, in [`ServiceCode`]'s shape, when its service's feature compiles
/// the service; `None` for any other detail.
fn gated_detail_code(detail: &ErrorDetail) -> Option<ServiceCode> {
    #[cfg(any(
        feature = "withdraw",
        feature = "transfers",
        feature = "alerts",
        feature = "claims"
    ))]
    fn code<T: Enumeration>(package: &'static str, code: &buffa::EnumValue<T>) -> ServiceCode {
        ServiceCode {
            package,
            name: code.as_known().map(|known| known.proto_name()),
            number: code.to_i32(),
        }
    }
    #[cfg(feature = "withdraw")]
    if let Some(d) = decode_withdraw_error_detail(detail) {
        return Some(code(WITHDRAW_PACKAGE, &d.code));
    }
    #[cfg(feature = "transfers")]
    if let Some(d) = decode_transfer_error_detail(detail) {
        return Some(code(TRANSFER_PACKAGE, &d.code));
    }
    #[cfg(feature = "alerts")]
    if let Some(d) = decode_alert_error_detail(detail) {
        return Some(code(ALERTS_PACKAGE, &d.code));
    }
    #[cfg(feature = "claims")]
    if let Some(d) = decode_claim_error_detail(detail) {
        return Some(code(CLAIMS_PACKAGE, &d.code));
    }
    let _ = detail;
    None
}

/// Whether the withdraw or internal transfer service, when its feature
/// compiles it, names the code `name`.
fn gated_code_named(name: &str) -> bool {
    #[cfg(feature = "withdraw")]
    if WithdrawErrorCode::from_proto_name(name).is_some() {
        return true;
    }
    #[cfg(feature = "transfers")]
    if TransferErrorCode::from_proto_name(name).is_some() {
        return true;
    }
    let _ = name;
    false
}

/// The HTTP answer behind `err`: its real status, as the transport recorded
/// it, and the delay it asked for. `None` when the transport saw no answer.
pub(crate) fn answer_meta(err: &ConnectError) -> Option<AnswerMeta> {
    answer_status(err).map(|status| AnswerMeta {
        status,
        retry_after: retry_after_seconds(err),
    })
}

/// The real status of the HTTP answer behind `err`, as the transport
/// recorded it; `None` when the transport saw no answer.
fn answer_status(err: &ConnectError) -> Option<u16> {
    err.response_headers()
        .get(crate::transport::ANSWER_STATUS_HEADER)
        .and_then(|value| value.to_str().ok()?.parse::<u16>().ok())
}

/// The path the answer behind `err` was called on, as the transport recorded
/// it; `None` when it is not known.
fn answer_path(err: &ConnectError) -> Option<&str> {
    err.response_headers()
        .get(crate::transport::ANSWER_PATH_HEADER)?
        .to_str()
        .ok()
}

/// Whether `detail` belongs to another service than the one the call `path`
/// calls. A typed detail speaks for its own service alone (the triggers service
/// answers with the orders codes): in the answer to any other call, a write
/// above all, it proves nothing. Its type name alone says whose it is, whether
/// or not this SDK decodes it. Authentication, rate-limit, request-size and
/// request-validation details are answered for every service.
pub(crate) fn is_foreign_detail(path: &str, detail: &ErrorDetail) -> bool {
    let name = detail.type_url.rsplit('/').next().unwrap_or_default();
    let Some((package, _)) = name.rsplit_once('.') else {
        return false;
    };
    if name == "auth.v1.AuthErrorDetail"
        || ["polyester.", "buf.", "google."]
            .iter()
            .any(|shared| name.starts_with(shared))
    {
        return false;
    }
    let called = path
        .trim_end_matches('/')
        .rsplit('/')
        .nth(1)
        .and_then(|service| service.rsplit_once('.'))
        .map(|(package, _)| package);
    path_package(path) != Some(package) && called != Some(package)
}

/// Whether `detail` says something of the call it answers: a code, or a
/// backoff. An unset code and a request error this SDK does not name say
/// nothing.
fn detail_speaks(detail: &ErrorDetail) -> bool {
    if let Some(request) = decode_request_error_detail(detail) {
        return request
            .code
            .as_known()
            .is_some_and(|code| code.to_i32() != 0);
    }
    !is_placeholder_detail(detail)
        && (typed_detail_code(detail).is_some()
            || decode_rate_limit_detail(detail).is_some()
            || decode_order_error_detail(detail).is_some())
}

/// Whether `detail` is an error detail of a type this SDK reads whose bytes are
/// not one. It was sent to say something, and nobody can tell what: it leaves
/// the outcome unknown.
pub(crate) fn is_undecodable_detail(detail: &ErrorDetail) -> bool {
    let reads = |detail: &ErrorDetail| {
        decode_request_error_detail(detail).is_some()
            || decode_auth_error_detail(detail).is_some()
            || decode_rate_limit_detail(detail).is_some()
            || decode_order_error_detail(detail).is_some()
            || decode_ledger_error_detail(detail).is_some()
            || gated_detail_code(detail).is_some()
            || decode_service_code(detail).is_some()
    };
    // An empty message of a type this SDK reads always decodes.
    let empty = ErrorDetail {
        value: Some(String::new()),
        ..detail.clone()
    };
    detail.value.is_some() && !reads(detail) && reads(&empty)
}

/// Whether the status alone never decides an answer that carries `detail`: it
/// has a code this SDK names, does not decode, or is another service's.
pub(crate) fn detail_counts(path: &str, detail: &ErrorDetail) -> bool {
    carries_contract_code(detail)
        || is_undecodable_detail(detail)
        || is_foreign_detail(path, detail)
}

/// Whether `detail` has a part in how an answer reads: an error detail of the
/// called service, one every service answers, or another service's detail. What
/// comes beside one, such as the request's field violations, has none.
fn is_error_detail(path: Option<&str>, detail: &ErrorDetail) -> bool {
    let name = detail.type_url.rsplit('/').next().unwrap_or_default();
    !name.starts_with("polyester.sdk.")
        && (name.ends_with("ErrorDetail")
            || name.ends_with(".RateLimitDetail")
            || path.is_some_and(|path| is_foreign_detail(path, detail)))
}

/// What one detail says of the call, read as if it came alone.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// The call may have applied.
    Unknown,
    /// It was refused, and is refused again.
    Final,
    /// It was refused, and may be sent again.
    Retry,
}

impl Verdict {
    fn of(err: &Error) -> Self {
        if err.mutation_outcome_unknown() {
            Self::Unknown
        } else if err.is_retryable() {
            Self::Retry
        } else {
            Self::Final
        }
    }
}

/// The code with which the order or trigger write `path` calls says that its own
/// outcome is unknown; `None` for any other call.
fn procedure_outcome_code(path: &str) -> Option<&'static str> {
    let mut parts = path.trim_end_matches('/').rsplit('/');
    let (method, service) = (parts.next()?, parts.next()?);
    match service {
        "triggers.v1.TriggersService" if method.starts_with("Create") => {
            Some(order_codes::TRIGGER_CREATE_OUTCOME_UNKNOWN)
        }
        "triggers.v1.TriggersService" => Some(order_codes::TRIGGER_CONTROL_OUTCOME_UNKNOWN),
        "orders.v1.OrdersService" if method.contains("Cancel") => {
            Some(order_codes::ORDER_CANCEL_OUTCOME_UNKNOWN)
        }
        "orders.v1.OrdersService" if method.contains("Modify") || method.contains("Replace") => {
            Some(order_codes::ORDER_MODIFY_OUTCOME_UNKNOWN)
        }
        "orders.v1.OrdersService" if method.contains("Create") => {
            Some(order_codes::ORDER_CREATE_OUTCOME_UNKNOWN)
        }
        _ => None,
    }
}

/// The order [`detail_rank`] gives: whether the detail names no code, whose it
/// is, how plainly it names an unknown outcome of the call, its code, its type
/// and its content.
type DetailRank = (bool, u8, u8, i32, String, String);

/// Which of the details that read alike names the error, lowest first, in
/// whatever order they came. One without a code has none to give, and comes
/// last. Then the called service's detail, then one every service answers, then
/// another service's. Of the called service's, one that leaves the outcome
/// unknown by itself comes before one that only the status does: the called
/// procedure's own ([`procedure_outcome_code`]), any other `_OUTCOME_UNKNOWN`, a
/// backlog of a whole batch ([`batch_backlogged`]), a generic code. Then the
/// lowest code value, then by type and content. A REST problem's code ranks as
/// the detail it stands for ([`problem_code_detail`]).
fn detail_rank(path: Option<&str>, detail: &ErrorDetail) -> DetailRank {
    let name = detail.type_url.rsplit('/').next().unwrap_or_default();
    let whose = if path.is_some_and(|path| is_foreign_detail(path, detail)) {
        2
    } else {
        u8::from(name == "auth.v1.AuthErrorDetail" || name.starts_with("polyester."))
    };
    let plainly = match typed_detail_code(detail).filter(|_| whose == 0) {
        Some(code) if path.and_then(procedure_outcome_code) == Some(code.as_str()) => 0,
        Some(code) if is_outcome_unknown_code(&code) => 1,
        Some(code) if path.is_some_and(|path| batch_backlogged(path, &code)) => 2,
        Some(_) if generic_outcome_unknown_code(detail).is_some() => 3,
        _ => 4,
    };
    let number = decode_auth_error_detail(detail)
        .map(|d| d.code.to_i32())
        .or_else(|| decode_rate_limit_detail(detail).map(|d| d.reason.to_i32()))
        .or_else(|| decode_order_error_detail(detail).map(|d| d.code.to_i32()))
        .or_else(|| decode_ledger_error_detail(detail).map(|d| d.code.to_i32()))
        .or_else(|| decode_request_error_detail(detail).map(|d| d.code.to_i32()))
        .or_else(|| gated_detail_code(detail).map(|d| d.number))
        .or_else(|| decode_service_code(detail).map(|d| d.number))
        .unwrap_or(i32::MAX);
    (
        named_code(detail).is_none(),
        whose,
        plainly,
        number,
        name.to_owned(),
        detail.value.clone().unwrap_or_default(),
    )
}

/// The [`detail_rank`] of a REST problem, by the code it names; `codeless` when
/// its error keeps none. One no detail stands for comes after every one that
/// names a code. An HTTP 504 comes first: the transport named its code from the
/// problem and all its details together ([`naming_detail_at_504`]).
fn problem_rank(err: &ConnectError, path: Option<&str>, codeless: bool) -> DetailRank {
    let last = i32::MAX;
    let code = err
        .details
        .iter()
        .find(|detail| detail.type_url == crate::transport::HTTP_PROBLEM_TYPE)
        .and_then(|detail| detail.debug.as_ref()?.get("code")?.as_str());
    let (Some(path), Some(code), false) = (path, code, answer_status(err) == Some(504)) else {
        return (codeless, 0, 0, i32::MIN, String::new(), String::new());
    };
    match problem_code_detail(path, code) {
        Some(detail) => {
            let (_, whose, plainly, number, name, value) = detail_rank(Some(path), &detail);
            (codeless, whose, plainly, number, name, value)
        }
        None => (codeless, 2, 4, last, String::new(), code.to_owned()),
    }
}

/// The code `detail` names: its own, or for a rate limiter that could not
/// decide the REST problem's.
fn named_code(detail: &ErrorDetail) -> Option<String> {
    typed_detail_code(detail).or_else(|| {
        decode_rate_limit_detail(detail)
            .filter(|limit| limit.reason.as_known() == Some(FailureReason::AUTHORITY_UNAVAILABLE))
            .map(|_| problem_codes::RATE_LIMIT_AUTHORITY_UNAVAILABLE.to_owned())
    })
}

/// Of the details of an HTTP 504 to the call `path` that leave its outcome
/// unknown, every one that does not stand under every status, the first by
/// [`detail_rank`] that names a code: the one the error names.
pub(crate) fn naming_detail_at_504<'a>(
    path: &str,
    details: &'a [ErrorDetail],
) -> Option<&'a ErrorDetail> {
    details
        .iter()
        .filter(|detail| !stands_at_504(path, detail) && named_code(detail).is_some())
        .min_by_key(|detail| detail_rank(Some(path), detail))
}

/// The code [`naming_detail_at_504`] names, and whether it is another service's.
pub(crate) fn code_at_504(path: &str, details: &[ErrorDetail]) -> Option<(String, bool)> {
    let detail = naming_detail_at_504(path, details)?;
    Some((named_code(detail)?, is_foreign_detail(path, detail)))
}

/// Whether `detail` says what stands under every status, an HTTP 504 included: a
/// withdraw or internal transfer attempt that was refused alone
/// ([`attempt_refused`]) or a final orders resource limit
/// ([`final_resource_code`]), from the service the call `path` calls.
fn stands_at_504(path: &str, detail: &ErrorDetail) -> bool {
    !is_foreign_detail(path, detail)
        && (attempt_refused(detail)
            || decode_order_error_detail(detail)
                .is_some_and(|order| final_resource_code(&order_error_code(order.code))))
}

/// Whether the details of an HTTP 504 to the call `path` decide it: each that
/// says something stands under every status ([`stands_at_504`]). A 504 leaves
/// the outcome of any other detail unknown.
pub(crate) fn details_stand_at_504(path: &str, details: &[ErrorDetail]) -> bool {
    let mut speaking = details
        .iter()
        .filter(|detail| detail_speaks(detail) || detail_counts(path, detail))
        .peekable();
    speaking.peek().is_some() && speaking.all(|detail| stands_at_504(path, detail))
}

/// The code an error keeps, for diagnosis.
fn kept_code(err: &Error) -> Option<String> {
    match err {
        Error::Api { code, .. }
        | Error::AdmissionUnavailable { code, .. }
        | Error::ApiKeyRejected { code, .. }
        | Error::PermissionDenied { code, .. } => Some(code.clone()),
        Error::RateLimit { code, .. }
        | Error::Server { code, .. }
        | Error::GatewayTimeout { code, .. }
        | Error::NotImplemented { code, .. } => code.clone(),
        _ => None,
    }
}

/// `message`, with `code` when it is one this SDK can't name and the message
/// does not say it: its number is then all there is to report.
fn labelled(message: String, code: Option<&str>) -> String {
    match code {
        Some(code) if code.starts_with("UNKNOWN_ERROR_CODE(") && !message.contains(code) => {
            format!("{message} ({code})")
        }
        _ => message,
    }
}

/// `mapped`, whatever it is, as an unknown outcome that names `code`.
fn as_unknown_outcome(mapped: Error, code: Option<String>) -> Error {
    if mapped.mutation_outcome_unknown() && (code.is_none() || kept_code(&mapped).is_some()) {
        return mapped;
    }
    Error::Server {
        message: labelled(mapped.to_string(), code.as_deref()),
        code,
        answer: mapped.answer().cloned().map(Box::new),
    }
}

/// Reads an answer by all its details together, so that their order never
/// changes the result. Each is read as if it came alone ([`map_answer`]), then:
///
/// - the outcome is unknown when any detail leaves it unknown. Another
///   service's detail always does ([`is_foreign_detail`]), whatever it says and
///   without a code too, and so does one that does not decode
///   ([`is_undecodable_detail`]);
/// - else it is a final refusal when any detail is one;
/// - else it may be sent again, as every detail says. Beside one that says
///   nothing, that is not known, and the outcome is unknown.
///
/// A sole detail decides alone, and with none that says anything the message
/// and the status do. A REST problem is read by its code first (`own`), which
/// then counts as one more detail of the called service.
fn combine_details(err: &ConnectError, own: Option<Error>) -> Error {
    let path = answer_path(err);
    let (details, beside): (Vec<_>, Vec<_>) = if own.is_some() {
        let mut details = details_beside(err);
        details.retain(|detail| is_error_detail(path, detail));
        (details, Vec::new())
    } else {
        err.details
            .iter()
            .cloned()
            .partition(|detail| is_error_detail(path, detail))
    };
    // A whole batch refused as busy may be in effect in part.
    let for_call = |mapped: Error| match path.map(|path| mapped.clone().for_procedure(path)) {
        Some(called) if called.mutation_outcome_unknown() => called,
        _ => mapped,
    };
    let foreign = |detail: &ErrorDetail| path.is_some_and(|path| is_foreign_detail(path, detail));
    let mut silent = false;
    let mut readings = Vec::with_capacity(details.len() + 1);
    if let Some(own) = own.map(for_call) {
        let rank = problem_rank(err, path, kept_code(&own).is_none());
        readings.push((Verdict::of(&own), rank, own));
    }
    for detail in &details {
        let proves_nothing = foreign(detail) || is_undecodable_detail(detail);
        if !proves_nothing && !detail_speaks(detail) {
            silent = true;
            continue;
        }
        let mut alone = err.clone();
        alone.details = beside.clone();
        alone.details.push(detail.clone());
        let mut mapped = map_answer(alone);
        if proves_nothing {
            mapped = as_unknown_outcome(mapped, typed_detail_code(detail));
        } else {
            mapped = for_call(mapped);
        }
        readings.push((Verdict::of(&mapped), detail_rank(path, detail), mapped));
    }
    if readings.is_empty() {
        return map_answer(err.clone());
    }
    let decided = [Verdict::Unknown, Verdict::Final, Verdict::Retry]
        .into_iter()
        .find(|verdict| readings.iter().any(|(read, _, _)| read == verdict));
    readings.retain(|(read, _, _)| Some(*read) == decided);
    readings.sort_by(|(verdict, rank, err), (_, other_rank, other)| {
        // Of several delays, the longest is the one that satisfies them all.
        let delays = if *verdict == Verdict::Retry {
            let delay = |err: &Error| err.retry_after().unwrap_or_default();
            delay(other).total_cmp(&delay(err))
        } else {
            std::cmp::Ordering::Equal
        };
        delays.then_with(|| rank.cmp(other_rank))
    });
    let (verdict, _, mapped) = readings.swap_remove(0);
    if verdict == Verdict::Retry && silent {
        let code = kept_code(&mapped);
        return as_unknown_outcome(mapped, code);
    }
    mapped
}

/// Whether `err` is a REST problem, which names its service by its path and was
/// read so by the transport, whose own details it carries. A ConnectRPC error
/// body, whose `code` is lowercase, can be kept as a problem too: it is still
/// read by its details.
fn is_rest_problem(err: &ConnectError) -> bool {
    err.details.iter().any(|detail| {
        detail.type_url == crate::transport::HTTP_PROBLEM_TYPE
            && detail
                .debug
                .as_ref()
                .and_then(|problem| problem.get("code")?.as_str())
                .is_some_and(is_rest_code)
    })
}

/// Whether `code` is spelled as a REST problem's: a ConnectRPC error's is
/// lowercase.
pub(crate) fn is_rest_code(code: &str) -> bool {
    code.contains(|c: char| c.is_ascii_uppercase())
}

/// The typed details the transport kept beside a REST problem's code
/// ([`BESIDE_TYPE`](crate::transport::BESIDE_TYPE)).
fn details_beside(err: &ConnectError) -> Vec<ErrorDetail> {
    let text = |detail: &serde_json::Value, field: &str| {
        detail
            .get(field)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    err.details
        .iter()
        .filter(|detail| detail.type_url == crate::transport::BESIDE_TYPE)
        .filter_map(|detail| detail.debug.as_ref()?.as_array())
        .flatten()
        .map(|detail| ErrorDetail {
            type_url: text(detail, "type").unwrap_or_default(),
            value: text(detail, "value"),
            debug: None,
        })
        .collect()
}

/// The structured code a failed answer names: a typed detail's code (auth,
/// orders, transfer, withdraw, ledger, alerts, claims or the request-size
/// detail, read as given even when the detail is otherwise malformed), in
/// whatever order the details came ([`detail_rank`]), else
/// a REST problem's own `code`. `None` when it names none. Diagnostic only:
/// it never makes a refusal of the code it names.
pub(crate) fn answer_error_code(err: &ConnectError) -> Option<String> {
    let path = answer_path(err);
    err.details
        .iter()
        .filter_map(|detail| Some((detail_rank(path, detail), named_code(detail)?)))
        .min()
        .map(|(_, code)| code)
        .or_else(|| {
            err.details
                .iter()
                .find(|d| d.type_url == crate::transport::DIAGNOSTIC_CODE_TYPE)
                .and_then(|d| d.debug.as_ref()?.get("code")?.as_str().map(str::to_owned))
        })
        .or_else(|| {
            err.details
                .iter()
                .find(|d| d.type_url == crate::transport::HTTP_PROBLEM_TYPE)
                .and_then(|d| d.debug.as_ref()?.get("code")?.as_str().map(str::to_owned))
                .filter(|code| !code.is_empty())
        })
}

/// The code one typed detail names (auth, orders, transfer, withdraw,
/// ledger, alerts, claims, another published service's or the request-size
/// detail), as its proto name; `None` for
/// another detail or an unset code.
pub(crate) fn typed_detail_code(detail: &ErrorDetail) -> Option<String> {
    fn label<T: Enumeration>(code: &buffa::EnumValue<T>) -> Option<String> {
        (code.to_i32() != 0)
            .then(|| known_or_unknown_code(code.as_known().map(|c| c.proto_name()), code.to_i32()))
    }
    decode_auth_error_detail(detail)
        .and_then(|d| label(&d.code))
        .or_else(|| {
            decode_order_error_detail(detail)
                .and_then(|d| (d.code.to_i32() != 0).then(|| order_error_code(d.code)))
        })
        .or_else(|| decode_ledger_error_detail(detail).and_then(|d| label(&d.code)))
        .or_else(|| decode_request_error_detail(detail).and_then(|d| label(&d.code)))
        .or_else(|| {
            gated_detail_code(detail)
                .or_else(|| decode_service_code(detail))
                .filter(|service| service.number != 0)
                .map(|service| known_or_unknown_code(service.name, service.number))
        })
}

#[cfg(feature = "transfers")]
fn decode_transfer_error_detail(detail: &ErrorDetail) -> Option<TransferErrorDetail> {
    if !detail.type_url.ends_with("transfer.v1.ErrorDetail") {
        return None;
    }
    TransferErrorDetail::decode_from_slice(&decode_detail_bytes(detail)?).ok()
}

/// A `transfer.v1.DustNotEligibleDetail` as [`Error::Api`] metadata: its
/// refused balances ([`DUST_NOT_ELIGIBLE_METADATA`]) and whether the payout
/// rounds down to zero ([`DUST_PAYOUT_ROUNDS_TO_ZERO_METADATA`]).
#[cfg(feature = "transfers")]
fn decode_dust_not_eligible(detail: &ErrorDetail) -> Option<[(String, String); 2]> {
    const NAME: &str = "transfer.v1.DustNotEligibleDetail";
    let url = detail.type_url.as_str();
    if url != NAME && url.strip_prefix("type.googleapis.com/") != Some(NAME) {
        return None;
    }
    let detail = DustNotEligibleDetail::decode_from_slice(&decode_detail_bytes(detail)?).ok()?;
    let sources = detail
        .sources
        .iter()
        .map(|source| {
            let eligibility = crate::codecs::decode::prefixed_label(
                &source.eligibility,
                "DUST_ASSET_ELIGIBILITY_",
            );
            format!("{}:{eligibility}", source.asset_id)
        })
        .collect::<Vec<_>>()
        .join(",");
    Some([
        (DUST_NOT_ELIGIBLE_METADATA.to_owned(), sources),
        (
            DUST_PAYOUT_ROUNDS_TO_ZERO_METADATA.to_owned(),
            detail.payout_rounds_to_zero.to_string(),
        ),
    ])
}

fn decode_ledger_error_detail(detail: &ErrorDetail) -> Option<LedgerErrorDetail> {
    if !detail.type_url.ends_with("ledger.read.v1.ErrorDetail") {
        return None;
    }
    LedgerErrorDetail::decode_from_slice(&decode_detail_bytes(detail)?).ok()
}

/// Whether a service error code refuses the caller's credentials or their
/// scope. A sub-account policy code is one only when the status says so
/// (`permission_denied` or `unauthenticated`, such as POLICY_SPOT_TRADE_DENY):
/// a policy cap such as POLICY_MAX_NOTIONAL or POLICY_MAX_OPEN_ORDERS is
/// `invalid_argument`, an order refusal like any other, and stays an
/// [`Error::Api`] that keeps its code.
fn is_auth_like_error_code(code: &str, status: ErrorCode) -> bool {
    code.contains("UNAUTHENTICATED")
        || code.contains("PERMISSION")
        || code.contains("API_KEY")
        || code.contains("WALLET_BINDING")
        || (code.contains("POLICY")
            && matches!(
                status,
                ErrorCode::PermissionDenied | ErrorCode::Unauthenticated
            ))
}

/// The request-size detail, read only under its exact type name: bare, as
/// the Connect protocol sends it, or as the standard `Any` type URL.
fn decode_request_error_detail(detail: &ErrorDetail) -> Option<RequestErrorDetail> {
    const NAME: &str = "polyester.api.v1.RequestErrorDetail";
    let url = detail.type_url.as_str();
    if url != NAME && url.strip_prefix("type.googleapis.com/") != Some(NAME) {
        return None;
    }
    RequestErrorDetail::decode_from_slice(&decode_detail_bytes(detail)?).ok()
}

/// The non-empty reason of a `marketdata.v1.ErrorDetail`.
fn decode_market_data_reason(detail: &ErrorDetail) -> Option<String> {
    const NAME: &str = "marketdata.v1.ErrorDetail";
    let url = detail.type_url.as_str();
    if url != NAME && url.strip_prefix("type.googleapis.com/") != Some(NAME) {
        return None;
    }
    crate::proto::marketdata::v1::ErrorDetail::decode_from_slice(&decode_detail_bytes(detail)?)
        .ok()
        .map(|detail| detail.reason)
        .filter(|reason| !reason.is_empty())
}

fn decode_rate_limit_detail(detail: &ErrorDetail) -> Option<ProtoRateLimitDetail> {
    if !detail
        .type_url
        .ends_with("polyester.ratelimit.v1.RateLimitDetail")
    {
        return None;
    }
    ProtoRateLimitDetail::decode_from_slice(&decode_detail_bytes(detail)?).ok()
}

fn enum_label<T: Enumeration>(value: &buffa::EnumValue<T>, unknown_prefix: &str) -> String {
    match value.as_known() {
        Some(known) => known.proto_name().to_owned(),
        None => format!("{unknown_prefix}({})", value.to_i32()),
    }
}

fn rate_limit_detail_from_proto_local(msg: &ProtoRateLimitDetail) -> RateLimitDetail {
    // Kept local to avoid a codecs::decode ↔ errors import cycle.
    RateLimitDetail {
        reason: enum_label(&msg.reason, "UNKNOWN_FAILURE_REASON"),
        limit: msg.limit,
        remaining: msg.remaining,
        retry_after_ms: msg.retry_after_ms,
        policy_version: msg.policy_version,
        operation_id: msg.operation_id.clone(),
        policy_class: enum_label(&msg.policy_class, "UNKNOWN_POLICY_CLASS"),
        scope: enum_label(&msg.scope, "UNKNOWN_LIMITER_SCOPE"),
        refill_model: enum_label(&msg.refill_model, "UNKNOWN_REFILL_MODEL"),
    }
}

/// A REST problem code as its typed ConnectRPC detail names it:
/// `SAME_SOURCE_DESTINATION` reads `ERROR_CODE_SAME_SOURCE_DESTINATION` when any
/// service's `ErrorCode` (orders, withdraw, transfer, ledger) names it. A
/// non-order code the auth service also names, such as `INVALID_REQUEST`, can't
/// be told apart over REST and is kept unchanged, so [`Error::auth_code`] still
/// reads it. A code none of them names is kept unchanged.
pub(crate) fn rest_code_name(code: &str) -> String {
    error_code_from_name(code)
}

fn error_code_from_name(code: &str) -> String {
    let prefixed = format!("ERROR_CODE_{code}");
    if OrderErrorCode::from_proto_name(&prefixed).is_some() {
        return prefixed;
    }
    if AuthErrorCode::from_proto_name(&format!("AUTH_{code}")).is_some() {
        return code.to_owned();
    }
    if gated_code_named(&prefixed) || LedgerErrorCode::from_proto_name(&prefixed).is_some() {
        prefixed
    } else {
        code.to_owned()
    }
}

pub(crate) fn is_service_code_message(code: &str) -> bool {
    code.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// The orders codes the contract says to retry whatever status carries them:
/// a later retry of the same request can pass.
fn retryable_order_code(code: &str) -> bool {
    matches!(
        code.trim_start_matches("ERROR_CODE_"),
        "BORROW_CAPACITY_UNAVAILABLE"
            | "INDEX_PRICE_STALE"
            | "LENDING_POOL_UNAVAILABLE"
            | "CAPITAL_VIEW_UNAVAILABLE"
    )
}

/// The orders codes the contract says to retry from the orders or triggers
/// service under any status but `unavailable` (which reads them by the
/// unavailable set): `ACCOUNT_REPAIRING`, `REQUEST_DEADLINE_EXCEEDED`,
/// `REQUEST_TIMESTAMP_AHEAD` and the four of [`retryable_order_code`]. None
/// of them is a permission refusal, at ConnectRPC `permission_denied` or at
/// HTTP 401 or 403.
pub(crate) fn retryable_refusal_order_code(code: &str) -> bool {
    retryable_order_code(code)
        || matches!(
            code.trim_start_matches("ERROR_CODE_"),
            "ACCOUNT_REPAIRING" | "REQUEST_DEADLINE_EXCEEDED" | "REQUEST_TIMESTAMP_AHEAD"
        )
}

/// The orders codes never retried by backoff whatever their status or hint:
/// `CANCEL_ALL_AFTER_KEY_LIMIT_REACHED` (HTTP 429) clears only when another
/// key disarms its timer or the timer fires.
fn never_retried_code(code: &str) -> bool {
    code.trim_start_matches("ERROR_CODE_") == "CANCEL_ALL_AFTER_KEY_LIMIT_REACHED"
}

/// Whether `procedure` is a batch create or batch cancel answered with a
/// whole-request busy `code` that proves nothing there: other items of the
/// request may already be in effect. The same code refuses a single order.
pub(crate) fn batch_backlogged(procedure: &str, code: &str) -> bool {
    matches!(
        procedure,
        "/orders.v1.OrdersService/BatchCreateOrders" | "/orders.v1.OrdersService/BatchCancelOrders"
    ) && matches!(
        code.trim_start_matches("ERROR_CODE_"),
        "PAIR_BACKLOGGED" | "CELL_BACKLOGGED" | "SHARD_BACKLOGGED"
    )
}

/// Whether the Orders API's refusal with `code` changed nothing and may be
/// retried later: a resource limit that frees up, a code whose status is
/// `unavailable`, or one retried under any status. A trading WebSocket reject,
/// which carries a code and no status, reads by it. Never one of
/// [`GENERIC_OUTCOME_UNKNOWN_CODES`].
pub(crate) fn retryable_order_refusal(code: &str) -> bool {
    retryable_resource_code(code)
        || retryable_refusal_order_code(code)
        || is_unavailable_refusal(ORDERS_PACKAGE, code)
}

/// The orders admission refusals a code-only ConnectRPC `unavailable`
/// message names.
fn known_admission_refusal(code: &str) -> bool {
    matches!(
        code.trim_start_matches("ERROR_CODE_"),
        "FEE_SCHEDULE_UNAVAILABLE"
            | "CAPITAL_VIEW_UNAVAILABLE"
            | "INDEX_PRICE_STALE"
            | "LENDING_POOL_UNAVAILABLE"
            | "POLICY_UNAVAILABLE"
            | "RATE_LIMIT_POLICY_UNAVAILABLE"
            | "PAIR_BACKLOGGED"
            | "CELL_BACKLOGGED"
            | "SHARD_BACKLOGGED"
            | "CELL_BOOK_FULL"
            | "SETTLEMENT_BACKLOGGED"
            | "ORDER_MODIFY_IN_PROGRESS"
            | "ORDER_PLACEMENT_PENDING"
            | "TRIGGER_CONTROLS_BUSY"
            | "TRIGGER_CONTROL_IN_PROGRESS"
            | "QUICKSWAP_ACCOUNT_OWNER_UNKNOWN"
    )
}

/// Whether `code` is an orders resource limit the contract marks not
/// retryable. Answered by the orders or triggers service, it is a definite
/// refusal under every status.
pub(crate) fn final_resource_code(code: &str) -> bool {
    matches!(
        code.trim_start_matches("ERROR_CODE_"),
        "ORDER_SEQUENCE_EXHAUSTED"
            | "TRIGGER_FIRE_LIMIT_REACHED"
            | "QUICKSWAP_CAPACITY_REACHED"
            | "ACCOUNT_RESERVATION_LIMIT_REACHED"
            | "TRIGGER_LIMIT_EXCEEDED"
    )
}

pub(crate) fn retryable_resource_code(code: &str) -> bool {
    matches!(
        code.trim_start_matches("ERROR_CODE_"),
        "OVERLOADED"
            | "SYSTEM_RATE_LIMITED"
            | "RATE_LIMIT_EXCEEDED"
            | "PRICE_LEVELS_EXHAUSTED"
            | "CLIENT_ORDER_IDS_EXHAUSTED"
            | "CLIENT_ORDER_ID_CAPACITY_REACHED"
            | "MARKET_LADDER_LIMIT_EXCEEDED"
            | "MARKET_TRIGGER_LIMIT_EXCEEDED"
            | "MARKET_TWAP_LIMIT_EXCEEDED"
            | "NEW_ACCOUNT_CAPACITY_REACHED"
            | "REQUEST_RECEIPTS_EXHAUSTED"
            | "RESERVATION_CAPACITY_REACHED"
            | "TRIGGER_CAPACITY_REACHED"
            | "TRIGGER_CONTROL_SHARE_EXHAUSTED"
            | "TWAP_CAPACITY_REACHED"
    )
}

/// An `orders.v1.ErrorDetail.cause_code`, spelled like the error's own
/// code; `None` when unspecified.
fn ladder_cause_code(detail: &OrderErrorDetail) -> Option<String> {
    (detail.cause_code.to_i32() != 0).then(|| order_error_code(detail.cause_code))
}

fn rate_limit_error(
    message: String,
    detail: Option<RateLimitDetail>,
    header_retry: Option<f64>,
    code: Option<String>,
) -> Error {
    let retry_after = detail
        .as_ref()
        .and_then(RateLimitDetail::retry_after_seconds)
        .or(header_retry);
    Error::RateLimit {
        code,
        message,
        retry_after,
        detail: detail.map(Box::new),
        cause_code: None,
        level_index: None,
        answer: None,
    }
}

fn parse_nonnegative_f64(value: &http::HeaderValue) -> Option<f64> {
    let parsed = value.to_str().ok()?.trim().parse::<f64>().ok()?;
    (parsed.is_finite() && parsed >= 0.0).then_some(parsed)
}

/// The delay in seconds a clock-independent header of `headers` asks for:
/// a delta-seconds `Retry-After`, else `Retry-After-Ms`, else
/// `grpc-retry-pushback-ms`.
fn retry_after_seconds_in(headers: &http::HeaderMap) -> Option<f64> {
    if let Some(seconds) = headers.get("retry-after").and_then(parse_nonnegative_f64) {
        return Some(seconds);
    }
    ["retry-after-ms", "grpc-retry-pushback-ms"]
        .into_iter()
        .find_map(|name| headers.get(name).and_then(parse_nonnegative_f64))
        .map(|milliseconds| milliseconds / 1_000.0)
}

/// The delay in seconds an HTTP-date `Retry-After` of `headers` asks for
/// (RFC 9110: IMF-fixdate, or the obsolete RFC 850 and asctime forms),
/// measured from `now`, when the SDK reads the answer. A date already
/// reached asks for no wait, `Some(0.0)`; no date is `None`.
fn retry_after_date_in(headers: &http::HeaderMap, now: SystemTime) -> Option<f64> {
    let value = headers.get("retry-after")?.to_str().ok()?;
    let date = httpdate::parse_http_date(value.trim()).ok()?;
    Some(
        date.duration_since(now)
            .map_or(0.0, |delay| delay.as_secs_f64()),
    )
}

/// The delay in seconds the header maps of one answer ask for, the first map
/// first. A date is read last, after every clock-independent header of every
/// map: it depends on the client's clock agreeing with the server's, so a
/// client a little ahead must not read an explicit `Retry-After-Ms` beside a
/// date about to pass as no wait. `None` when none names a delay in a form it
/// allows.
fn retry_after_in(maps: &[&http::HeaderMap], now: SystemTime) -> Option<f64> {
    maps.iter()
        .find_map(|headers| retry_after_seconds_in(headers))
        .or_else(|| {
            maps.iter()
                .find_map(|headers| retry_after_date_in(headers, now))
        })
}

/// The answer metadata of an HTTP answer the SDK reads outside ConnectRPC:
/// its status and the delay its headers ask for.
pub(crate) fn answer_from_headers(status: u16, headers: &http::HeaderMap) -> AnswerMeta {
    AnswerMeta {
        status,
        retry_after: retry_after_from_headers(headers),
    }
}

fn retry_after_from_headers(headers: &http::HeaderMap) -> Option<f64> {
    retry_after_in(&[headers], crate::services::retry_clock::wall_now())
}

fn retry_after_seconds(err: &ConnectError) -> Option<f64> {
    retry_after_in(
        &[err.response_headers(), err.trailers()],
        crate::services::retry_clock::wall_now(),
    )
}

/// Map a ConnectRPC error into an SDK error. The typed details of an answer
/// are read together, whatever their order, a REST problem's beside its code.
pub fn map_connect_error(err: ConnectError) -> Error {
    let err = crate::transport::dry_run::explain_refusal(err);
    let beside = err
        .details
        .iter()
        .any(|detail| detail.type_url == crate::transport::BESIDE_TYPE);
    let own = (beside || is_rest_problem(&err)).then(|| map_answer(err.clone()));
    combine_details(&err, own)
}

/// [`map_connect_error`]'s reading of an answer that carries at most one error
/// detail.
fn map_answer(err: ConnectError) -> Error {
    if err
        .details
        .iter()
        .any(|d| d.type_url == crate::transport::NO_ANSWER_TYPE)
    {
        // No answer, so no server error: the request may or may not have
        // reached the server.
        return Error::transport(err.to_string()).redacted();
    }
    let problem = err
        .details
        .iter()
        .find(|d| d.type_url == crate::transport::HTTP_PROBLEM_TYPE)
        .and_then(|d| d.debug.as_ref())
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    // The HTTP answer behind the error, captured once: its status and the
    // delay it asked for, from the response headers the transport attached
    // (a classified answer) or connectrpc kept (a decoded ConnectRPC error).
    // An error with no answer behind it, such as a refused connection, has no
    // response headers.
    // The status is the answer's own, recorded by the transport, never one
    // inferred from the error's code; an error the transport saw no answer
    // for, such as a refused connection, has none.
    // The delay is read once, so the error's own and its answer's are the
    // same: an HTTP-date `Retry-After` is counted from the wall clock.
    let retry_after = retry_after_seconds(&err);
    let answer = answer_status(&err).map(|status| AnswerMeta {
        status,
        retry_after,
    });
    // The window a skew refusal states: an `auth.v1.AuthErrorDetail`'s
    // typed window, whichever path names the refusal (its detail code, or
    // the code in the message as the gateway answers it), or a REST
    // problem's `timestampWindow`, kept by the transport in an SDK-local
    // detail.
    let problem_window = err
        .details
        .iter()
        .find_map(|d| {
            decode_auth_error_detail(d)?
                .timestamp_window
                .as_option()
                .map(TimestampWindow::from_proto)
        })
        .or_else(|| {
            err.details
                .iter()
                .find(|d| d.type_url == crate::transport::TIMESTAMP_WINDOW_PROBLEM_TYPE)
                .and_then(|d| d.debug.as_ref())
                .and_then(TimestampWindow::from_problem_json)
        });
    // A REST statement-history problem's `historyAvailableFrom`, kept by the
    // transport in an SDK-local detail, as the ConnectRPC detail's
    // `history_available_from` is kept.
    let problem_history = err
        .details
        .iter()
        .find(|d| d.type_url == crate::transport::STATEMENT_HISTORY_PROBLEM_TYPE)
        .and_then(|d| d.debug.as_ref())
        .and_then(serde_json::Value::as_str)
        .and_then(|value| {
            <buffa_types::google::protobuf::Timestamp as serde::Deserialize>::deserialize(
                serde::de::value::StrDeserializer::<serde::de::value::Error>::new(value),
            )
            .ok()
        })
        .and_then(|at| timestamp_metadata(&at));
    let problem_service = err
        .details
        .iter()
        .find(|d| d.type_url == crate::transport::PROBLEM_SERVICE_TYPE)
        .and_then(|d| {
            d.debug
                .as_ref()?
                .get("service")?
                .as_str()
                .map(str::to_owned)
        });
    let market_data_reason = err.details.iter().find_map(decode_market_data_reason);
    #[cfg(feature = "transfers")]
    let dust_not_eligible = err.details.iter().find_map(decode_dust_not_eligible);
    #[cfg(not(feature = "transfers"))]
    let dust_not_eligible: Option<[(String, String); 2]> = None;
    // What decided a REQUEST_TIMESTAMP_AHEAD: the orders detail's horizon, or
    // a REST problem's `deadlineHorizon`, kept by the transport in an
    // SDK-local detail.
    let deadline_horizon = err
        .details
        .iter()
        .find_map(|d| {
            decode_order_error_detail(d)?
                .deadline_horizon
                .as_option()
                .map(DeadlineHorizon::from_proto)
        })
        .or_else(|| {
            err.details
                .iter()
                .find(|d| d.type_url == crate::transport::DEADLINE_HORIZON_PROBLEM_TYPE)
                .and_then(|d| d.debug.as_ref())
                .and_then(DeadlineHorizon::from_problem_json)
        });
    let mut mapped = map_connect_error_inner(err, retry_after);
    if let Error::Api { code, metadata, .. } = &mut mapped
        && code == order_codes::REQUEST_TIMESTAMP_AHEAD
        && let Some(horizon) = deadline_horizon
    {
        let values = [
            horizon.server_time_ms.to_string(),
            horizon.deadline_ms.to_string(),
            horizon.max_deadline_ahead_ms.to_string(),
        ];
        for (key, value) in DEADLINE_HORIZON_METADATA.into_iter().zip(values) {
            metadata.push((key.to_owned(), value));
        }
    }
    if let Error::Api { metadata, .. } = &mut mapped
        && let Some(reason) = market_data_reason
    {
        metadata.push((MARKET_DATA_REASON_METADATA.to_owned(), reason));
    }
    if let Error::Api { metadata, .. } = &mut mapped
        && let Some(entries) = dust_not_eligible
    {
        metadata.extend(entries);
    }
    if let Error::TimestampSkew { window, .. } = &mut mapped
        && window.is_none()
    {
        *window = problem_window;
    }
    if let Error::Api { code, metadata, .. } = &mut mapped
        && code == ledger_codes::STATEMENT_HISTORY_UNAVAILABLE
        && let Some(at) = problem_history
        && !metadata
            .iter()
            .any(|(key, _)| key == STATEMENT_HISTORY_AVAILABLE_FROM_METADATA)
    {
        metadata.push((STATEMENT_HISTORY_AVAILABLE_FROM_METADATA.to_owned(), at));
    }
    let mapped = match answer {
        Some(answer) => mapped.with_answer(answer),
        None => mapped,
    };
    let mapped = if let Some(problem) = problem {
        mapped.with_http_problem(problem)
    } else {
        mapped
    };
    // A REST problem's code belongs to the service the request went to.
    let mapped = match problem_service {
        Some(service) => mapped.with_service(service),
        None => mapped,
    };
    // Every SDK error for a call is mapped here: redact it once, so no field
    // its Display, Debug or source() prints holds a credential.
    mapped.redacted()
}

/// [`map_connect_error`] for an answer to the price band read
/// (`/marketdata.v1.MarketDataService/GetPriceBand`) and no other call: a
/// ConnectRPC `unavailable` whose message is `PRICE_BAND_STALE` or
/// `PRICE_BAND_UNKNOWN` is that read's refusal to retry after a second. The
/// same message proves nothing of any other call, least of all a write, whose
/// outcome stays unknown.
#[cfg(feature = "marketdata")]
pub(crate) fn map_price_band_error(err: ConnectError) -> Error {
    let named = ["PRICE_BAND_STALE", "PRICE_BAND_UNKNOWN"]
        .into_iter()
        .find(|code| err.code == ErrorCode::Unavailable && err.message.as_deref() == Some(code));
    match (map_connect_error(err), named) {
        (
            Error::Server {
                message,
                code: None,
                answer: Some(answer),
            },
            Some(code),
        ) if answer.status == 503 => Error::AdmissionUnavailable {
            message,
            code: code.to_owned(),
            problem: None,
            answer: Some(answer),
        },
        (mapped, _) => mapped,
    }
}

/// The `rateLimit` object of a REST rate-limit problem, with camelCase fields.
/// Every field is optional: the gateway's own refusal sends only `reason` and
/// `scope`. Integers arrive as decimal strings (problem bodies) or JSON
/// numbers; enum names are kept as sent, including ones newer than this SDK.
/// Anything that is not an object reads as no detail, and a field of the wrong
/// type reads as absent.
fn rate_limit_detail_from_json(value: &serde_json::Value) -> Option<RateLimitDetail> {
    let fields = value.as_object()?;
    let text = |name: &str| {
        fields
            .get(name)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let integer = |name: &str| match fields.get(name)? {
        serde_json::Value::Number(number) => number.as_u64(),
        // Only ASCII digits within uint64: `str::parse` also accepts a `+`.
        serde_json::Value::String(text) => {
            let text = text.trim();
            (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
                .then(|| text.parse::<u64>().ok())
                .flatten()
        }
        _ => None,
    };
    Some(RateLimitDetail {
        reason: text("reason"),
        limit: integer("limit"),
        remaining: integer("remaining"),
        retry_after_ms: integer("retryAfterMs"),
        policy_version: integer("policyVersion"),
        operation_id: text("operationId"),
        policy_class: text("policyClass"),
        scope: text("scope"),
        refill_model: text("refillModel"),
    })
}

/// [`map_connect_error`]'s reading of `err`, with the delay its answer asks
/// for, `header_retry`, read once by the caller.
fn map_connect_error_inner(err: ConnectError, header_retry: Option<f64>) -> Error {
    // A request validation refusal names the fields to fix: alone, or behind
    // a service detail with no code, it reads with the ConnectRPC code and
    // the request's violations. One that a service also coded reads with the
    // service's code, as its detail names it. The service sends its detail
    // after the request's violations, and names none of its own unless it
    // maps the rule to its own code: the request's violations are kept when
    // it names none.
    let request_violations = answer_request_violations(&err);
    if request_violations.is_empty() || err.code != ErrorCode::InvalidArgument {
        return map_connect_answer(err, header_retry);
    }
    match map_connect_answer(err, header_retry) {
        // An unknown outcome and a final resource limit keep their reading.
        Error::Api {
            message,
            code,
            metadata,
            violations,
            answer,
        } if violations.is_empty()
            && !is_outcome_unknown_code(&code)
            && !final_resource_code(&code) =>
        {
            Error::Api {
                message,
                code,
                metadata,
                violations: request_violations,
                answer,
            }
        }
        mapped => mapped,
    }
}

/// The field violations of the answer's request validation refusal
/// (`buf.validate.Violations`): the first detail that lists any, or none.
/// One that does not decode is passed over.
fn answer_request_violations(err: &ConnectError) -> Vec<OrderFieldViolation> {
    err.details
        .iter()
        .filter(|detail| detail.type_url.rsplit('/').next() == Some("buf.validate.Violations"))
        .filter_map(|detail| request_violations::decode(&decode_detail_bytes(detail)?))
        .find(|violations| !violations.is_empty())
        .unwrap_or_default()
}

/// [`map_connect_error`]'s reading of `err`, before it takes the request's
/// violations, with the delay its answer asks for,
/// `header_retry`.
fn map_connect_answer(err: ConnectError, header_retry: Option<f64>) -> Error {
    let problem_rate_limit = err
        .details
        .iter()
        .find(|d| d.type_url == crate::transport::RATE_LIMIT_PROBLEM_TYPE)
        .and_then(|d| d.debug.as_ref())
        .and_then(rate_limit_detail_from_json);
    let fallback_message = {
        let message = err.to_string();
        if message.trim().is_empty() {
            "request failed without server error details".to_owned()
        } else {
            message
        }
    };
    let status = err.http_status().as_u16();
    let raw_message = err.message.as_deref().unwrap_or_default();
    let has_marker = |marker: &str| err.details.iter().any(|detail| detail.type_url == marker);
    // A REST problem the transport already read, in the same order as below.
    if let Some(reading) = err
        .details
        .iter()
        .find(|detail| detail.type_url == crate::transport::REST_READING_TYPE)
    {
        return rest_reading_error(reading, fallback_message);
    }
    if has_marker(crate::transport::GATEWAY_REJECTION_TYPE) {
        return gateway_rejection_error(status, raw_message);
    }
    if let Some(refusal) = err
        .details
        .iter()
        .find(|detail| detail.type_url == crate::transport::PERMISSION_REFUSAL_TYPE)
    {
        let field = |name: &str| {
            refusal
                .debug
                .as_ref()
                .and_then(|debug| debug.get(name))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let endpoint = field("endpoint");
        // An order code reads as every order path and the ConnectRPC detail
        // name it (ERROR_CODE_POLICY_SPOT_TRADE_DENY); an auth code, and a
        // code no order ErrorCode names, as the problem sent it.
        let code = field("code");
        let code = if auth_codes::from_rest_code(&code).is_some() {
            code
        } else {
            order_codes::from_status_code(&code).unwrap_or(code)
        };
        return Error::PermissionDenied {
            message: raw_message.to_owned(),
            status,
            code,
            context: endpoint.trim_start_matches('/').to_owned(),
            endpoint,
            problem: None,
            answer: None,
        };
    }
    // An HTTP 504 that names a code in a typed detail keeps it: an unknown
    // outcome, whichever service named it.
    if let Some(named) = err
        .details
        .iter()
        .find(|detail| detail.type_url == crate::transport::DIAGNOSTIC_CODE_TYPE)
        .and_then(|detail| detail.debug.as_ref())
        && status == 504
    {
        let code = named
            .get("code")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        if named.get("foreign").and_then(serde_json::Value::as_bool) == Some(true) {
            return Error::Server {
                message: labelled(fallback_message, code.as_deref()),
                code,
                answer: None,
            };
        }
        return Error::GatewayTimeout {
            message: fallback_message,
            code,
            answer: None,
            problem: None,
        };
    }
    if has_marker(crate::transport::BARE_HTTP_ERROR_TYPE) {
        // A bare 404 means the route is missing; a contract code at 501 that
        // the server does not implement the call.
        return if status == 404 {
            Error::RouteNotFound {
                procedure: String::new(),
                answer: None,
            }
        } else if status == 504 {
            Error::GatewayTimeout {
                message: fallback_message,
                code: None,
                answer: None,
                problem: None,
            }
        } else {
            Error::NotImplemented {
                message: fallback_message,
                code: None,
                answer: None,
            }
        };
    }
    // The answer is read in one fixed order, and the first step that applies
    // decides. Steps 1 to 4 look at every detail and the message first, so
    // no backoff hint, field violation, other detail or status turns an
    // unknown outcome into a refusal or a retry.
    // 1. An explicit unknown outcome: an orders or claims `_OUTCOME_UNKNOWN`
    //    code, wherever it sits, or a message that is only such a code.
    if let Some(order) = err.details.iter().find_map(|detail| {
        decode_order_error_detail(detail)
            .filter(|order| is_outcome_unknown_code(&order_error_code(order.code)))
    }) {
        return Error::Api {
            message: fallback_message,
            code: order_error_code(order.code),
            metadata: order
                .existing_order_id
                .filter(|id| *id != 0)
                .map(|id| {
                    vec![(
                        EXISTING_ORDER_ID_METADATA.to_owned(),
                        crate::public_id::text(
                            crate::public_id::fields::orders_v1::error_detail::EXISTING_ORDER_ID,
                            id,
                        ),
                    )]
                })
                .unwrap_or_default(),
            violations: Vec::new(),
            answer: None,
        };
    }
    #[cfg(feature = "claims")]
    if let Some(claim) = err.details.iter().find_map(|detail| {
        decode_claim_error_detail(detail).filter(|claim| {
            claim.code.as_known() == Some(ClaimErrorCode::ERROR_CODE_CLAIM_OUTCOME_UNKNOWN)
        })
    }) {
        return claim_error(
            claim,
            err.code,
            status,
            raw_message,
            fallback_message,
            header_retry,
        )
        .with_claims_origin();
    }
    if is_outcome_unknown_code(raw_message) {
        // A claims outcome named by its code alone (a REST problem read
        // back, or a code-only message) keeps the REST problem's claim.
        let claim_code = is_claim_outcome_code(raw_message);
        return Error::Api {
            message: fallback_message,
            code: if claim_code {
                claim_codes::CLAIM_OUTCOME_UNKNOWN.to_owned()
            } else {
                error_code_from_name(raw_message)
            },
            metadata: if claim_code {
                problem_claim_id_metadata(&err)
            } else {
                Vec::new()
            },
            violations: Vec::new(),
            answer: None,
        };
    }
    // 2. A generic code of the service whose detail carries it.
    if let Some(code) = err.details.iter().find_map(generic_outcome_unknown_code) {
        return Error::Server {
            message: fallback_message,
            code: Some(code),
            answer: None,
        };
    }
    // 3. A message that is only TIMESTAMP_SKEW, when no detail says more.
    if raw_message == auth_codes::TIMESTAMP_SKEW && !err.details.iter().any(detail_speaks) {
        return Error::TimestampSkew {
            status,
            problem: None,
            answer: None,
            window: None,
        };
    }
    // 4. An orders resource limit the contract marks not retryable: the
    //    service's refusal under every ConnectRPC code.
    if let Some(order) = err.details.iter().find_map(|detail| {
        decode_order_error_detail(detail)
            .filter(|order| final_resource_code(&order_error_code(order.code)))
    }) {
        return Error::Api {
            message: fallback_message,
            code: order_error_code(order.code),
            metadata: ladder_cause_code(&order)
                .map(|cause| vec![(CAUSE_CODE_METADATA.to_owned(), cause)])
                .unwrap_or_default(),
            violations: Vec::new(),
            answer: None,
        };
    }
    // A request every API refuses alike for its size, before reading it:
    // `resource_exhausted` like a rate limit, but only this typed detail
    // tells them apart, and waiting does not help. Without the detail,
    // `resource_exhausted` stays a rate limit.
    if let Some(too_large) = err.details.iter().find_map(|detail| {
        decode_request_error_detail(detail)
            .filter(|d| d.code.as_known() == Some(RequestErrorCode::REQUEST_TOO_LARGE))
    }) {
        // The contract sets the limit for this code: a refusal without it is
        // malformed, and fails closed rather than reading as a plain final
        // size refusal.
        if too_large.limit_bytes == 0 {
            return Error::response_contract(
                "polyester.api.v1.RequestErrorDetail",
                "REQUEST_TOO_LARGE without limit_bytes",
            );
        }
        return Error::Api {
            message: fallback_message,
            code: problem_codes::REQUEST_TOO_LARGE.to_owned(),
            metadata: vec![(
                REQUEST_LIMIT_BYTES_METADATA.to_owned(),
                too_large.limit_bytes.to_string(),
            )],
            violations: Vec::new(),
            answer: None,
        };
    }
    // Any other request error code this SDK names, such as
    // SDK_VERSION_UNSUPPORTED, is the refusal's code, as REST's problem code
    // is. A code it does not name reads as the plain refusal.
    if let Some(code) = err.details.iter().find_map(|detail| {
        decode_request_error_detail(detail)
            .and_then(|d| d.code.as_known())
            .filter(|code| *code != RequestErrorCode::CODE_UNSPECIFIED)
    }) {
        return Error::Api {
            message: fallback_message,
            code: code.proto_name().to_owned(),
            metadata: Vec::new(),
            violations: Vec::new(),
            answer: None,
        };
    }
    // 5. The details, in the order sent.
    let details: Vec<_> = err.details.iter().collect();
    // A detail with no code says nothing about the outcome, but its field
    // violations still name what to fix on a recognised Connect code.
    let mut placeholder_violations = Vec::new();
    let mut future_code = None;
    // The code of a newly read service detail, kept on the error its status
    // gives.
    let mut surfaced_code: Option<String> = None;
    // A code this SDK can't name, answered as one of these, could mean a
    // write that may have applied: it proves nothing.
    let server_failure = matches!(
        err.code,
        ErrorCode::Internal
            | ErrorCode::Unknown
            | ErrorCode::DataLoss
            | ErrorCode::Canceled
            | ErrorCode::Unavailable
            | ErrorCode::DeadlineExceeded
    );
    for detail in details {
        if is_placeholder_detail(detail) {
            if let Some(order) = decode_order_error_detail(detail) {
                placeholder_violations.extend(order.violations.iter().map(|v| {
                    OrderFieldViolation {
                        field_path: v.field_path.clone(),
                        rule_id: v.rule_id.clone(),
                        message: v.message.clone(),
                    }
                }));
            }
            continue;
        }
        // A code this SDK can't name stands only behind a recognised refusal.
        if server_failure && has_future_code(detail) {
            future_code = future_code.or_else(|| future_code_label(detail));
            continue;
        }
        if let Some(auth_detail) = decode_auth_error_detail(detail) {
            match auth_detail.code.as_known() {
                Some(AuthErrorCode::AUTH_TIMESTAMP_SKEW) => {
                    return Error::TimestampSkew {
                        status,
                        problem: None,
                        answer: None,
                        window: auth_detail
                            .timestamp_window
                            .as_option()
                            .map(TimestampWindow::from_proto),
                    };
                }
                Some(AuthErrorCode::AUTH_REPLAY_CAPACITY_EXHAUSTED) => {
                    // Valid credentials, not processed: a retryable rate refusal.
                    let message = if auth_detail.message.is_empty() {
                        fallback_message
                    } else {
                        auth_detail.message
                    };
                    return rate_limit_error(
                        message,
                        None,
                        header_retry,
                        Some(auth_codes::REPLAY_CAPACITY_EXHAUSTED.to_owned()),
                    );
                }
                Some(AuthErrorCode::AUTH_SESSION_KIND_NOT_ALLOWED) => {
                    return Error::SessionRequired {
                        problem: None,
                        message: if auth_detail.message.is_empty() {
                            fallback_message
                        } else {
                            auth_detail.message
                        },
                        answer: None,
                    };
                }
                Some(known) if API_KEY_REJECTIONS.contains(&known) => {
                    return Error::ApiKeyRejected {
                        status,
                        code: known.proto_name().trim_start_matches("AUTH_").to_owned(),
                        problem: None,
                        answer: None,
                    };
                }
                // A refused session reads as the same refusal does over REST
                // (HTTP 401 `AUTH_SESSION_ENDED` or `UNAUTHENTICATED`), with
                // the code REST names.
                Some(AuthErrorCode::AUTH_SESSION_ENDED) => {
                    return Error::ApiKeyRejected {
                        status,
                        code: auth_codes::SESSION_ENDED.to_owned(),
                        problem: None,
                        answer: None,
                    };
                }
                Some(AuthErrorCode::AUTH_AUTHENTICATION_REQUIRED) => {
                    return Error::ApiKeyRejected {
                        status,
                        code: "UNAUTHENTICATED".to_owned(),
                        problem: None,
                        answer: None,
                    };
                }
                _ => {}
            }
            let code = known_or_unknown_code(
                auth_detail.code.as_known().map(|c| c.proto_name()),
                auth_detail.code.to_i32(),
            );
            let message = if auth_detail.message.is_empty() {
                fallback_message.clone()
            } else {
                auth_detail.message
            };
            let metadata = auth_detail
                .retry_after
                .as_option()
                .and_then(timestamp_metadata)
                .map(|at| vec![(AUTH_RETRY_AFTER_METADATA.to_owned(), at)])
                .unwrap_or_default();
            return Error::Api {
                message,
                code,
                metadata,
                violations: Vec::new(),
                answer: None,
            };
        }
        if let Some(rl) = decode_rate_limit_detail(detail) {
            // The rate limiter could not decide, which proves nothing about
            // the write under any status: the same error as the REST problem.
            if rl.reason.as_known() == Some(FailureReason::AUTHORITY_UNAVAILABLE) {
                return Error::Server {
                    message: fallback_message,
                    code: Some(problem_codes::RATE_LIMIT_AUTHORITY_UNAVAILABLE.to_owned()),
                    answer: None,
                };
            }
            return rate_limit_error(
                fallback_message.clone(),
                Some(rate_limit_detail_from_proto_local(&rl)),
                header_retry,
                None,
            );
        }
        if let Some(order_detail) = decode_order_error_detail(detail) {
            let code = order_error_code(order_detail.code);
            let is_rate_limit = order_detail.rate_limit.is_set() || retryable_resource_code(&code);
            if is_rate_limit
                && !is_outcome_unknown_code(&code)
                && !final_resource_code(&code)
                && !never_retried_code(&code)
            {
                let detail = order_detail
                    .rate_limit
                    .as_option()
                    .map(rate_limit_detail_from_proto_local)
                    .or(problem_rate_limit);
                let mut limited =
                    rate_limit_error(fallback_message.clone(), detail, header_retry, Some(code));
                if let Error::RateLimit {
                    cause_code,
                    level_index,
                    ..
                } = &mut limited
                {
                    *cause_code = ladder_cause_code(&order_detail);
                    *level_index = order_detail.level_index;
                }
                return limited;
            }
            // Backoff hints and unknown mutation outcomes take precedence. A
            // resource limit without retry guidance stays final.
            if !final_resource_code(&code)
                && let Some(typed) =
                    typed_code_error(ORDERS_PACKAGE, &code, err.code, &fallback_message)
            {
                return typed;
            }
            if err.code == ErrorCode::Unavailable
                && !is_outcome_unknown_code(&code)
                && code != "ERROR_CODE_ACCOUNT_ROUTING_INVALID"
                && !final_resource_code(&code)
            {
                return Error::Server {
                    message: fallback_message.clone(),
                    code: Some(code),
                    answer: None,
                };
            }
            // An order permission refusal (`permission_denied`, such as
            // ERROR_CODE_POLICY_SPOT_TRADE_DENY, ERROR_CODE_API_KEY_SPOT_TRADE_DENY
            // or ERROR_CODE_SUBACCOUNT_READ_FORBIDDEN) keeps its code, named as
            // every order path and the REST problem of the same refusal name it:
            // the credentials were accepted, the operation is not allowed.
            // A code the contract says to retry is no permission refusal.
            if err.code == ErrorCode::PermissionDenied
                && order_code_name(order_detail.code).is_some()
                && !retryable_refusal_order_code(&code)
            {
                return Error::PermissionDenied {
                    message: if raw_message.is_empty() {
                        fallback_message.clone()
                    } else {
                        raw_message.to_owned()
                    },
                    status,
                    code: order_error_code(order_detail.code),
                    context: String::new(),
                    endpoint: String::new(),
                    problem: None,
                    answer: None,
                };
            }
            if is_auth_like_error_code(&code, err.code) {
                return Error::auth(fallback_message.clone());
            }
            // The same error as the REST problem at HTTP 501
            // (ERROR_CODE_ATTACHED_RISK_NOT_SUPPORTED).
            if err.code == ErrorCode::Unimplemented
                && order_detail.violations.is_empty()
                && !retryable_refusal_order_code(&code)
            {
                return Error::NotImplemented {
                    message: fallback_message,
                    code: Some(code),
                    answer: None,
                };
            }
            let mut metadata = order_detail
                .existing_order_id
                .filter(|id| *id != 0)
                .map(|id| {
                    vec![(
                        EXISTING_ORDER_ID_METADATA.to_owned(),
                        crate::public_id::text(
                            crate::public_id::fields::orders_v1::error_detail::EXISTING_ORDER_ID,
                            id,
                        ),
                    )]
                })
                .unwrap_or_default();
            if let Some(cause) = ladder_cause_code(&order_detail) {
                metadata.push((CAUSE_CODE_METADATA.to_owned(), cause));
            }
            if let Some(index) = order_detail.level_index {
                metadata.push((LEVEL_INDEX_METADATA.to_owned(), index.to_string()));
            }
            let violations = order_detail
                .violations
                .iter()
                .map(|v| OrderFieldViolation {
                    field_path: v.field_path.clone(),
                    rule_id: v.rule_id.clone(),
                    message: v.message.clone(),
                })
                .collect();
            // Withdraw and internal transfers define a code of the same name
            // with their own meaning: the orders one names its service, so
            // only it is retryable whatever its status.
            let origin = retryable_order_code(&code).then(|| ORDERS_SERVICE.to_owned());
            let refusal = Error::Api {
                message: fallback_message.clone(),
                code,
                metadata,
                violations,
                answer: None,
            };
            return match origin {
                Some(service) => refusal.with_service(service),
                None => refusal,
            };
        }
        #[cfg(feature = "withdraw")]
        if let Some(withdraw_detail) = decode_withdraw_error_detail(detail) {
            let code = known_or_unknown_code(
                withdraw_detail.code.as_known().map(|c| c.proto_name()),
                withdraw_detail.code.to_i32(),
            );
            if is_attempt_refused_code(WITHDRAW_PACKAGE, &code) {
                return attempt_refused_error(code, fallback_message);
            }
            if matches!(
                withdraw_detail.code.as_known(),
                Some(WithdrawErrorCode::RateLimitExceeded)
            ) {
                return rate_limit_error(fallback_message.clone(), None, header_retry, Some(code));
            }
            if let Some(typed) =
                typed_code_error(WITHDRAW_PACKAGE, &code, err.code, &fallback_message)
            {
                return typed;
            }
            if err.code == ErrorCode::Unavailable {
                return Error::Server {
                    message: fallback_message.clone(),
                    code: Some(code),
                    answer: None,
                };
            }
            if is_auth_like_error_code(&code, err.code) {
                return Error::auth(fallback_message.clone());
            }
            return Error::Api {
                message: fallback_message.clone(),
                code,
                metadata: withdraw_detail_metadata(&withdraw_detail),
                violations: Vec::new(),
                answer: None,
            };
        }
        #[cfg(feature = "alerts")]
        if let Some(alert_detail) = decode_alert_error_detail(detail) {
            let code = known_or_unknown_code(
                alert_detail.code.as_known().map(|c| c.proto_name()),
                alert_detail.code.to_i32(),
            );
            if alert_detail.code.as_known() == Some(AlertErrorCode::SUBACCOUNT_KEY_REFUSED) {
                return Error::PermissionDenied {
                    message: raw_message.to_owned(),
                    status,
                    code,
                    context: "alerts.v1.PriceAlertService".to_owned(),
                    endpoint: String::new(),
                    problem: None,
                    answer: None,
                };
            }
            // Its own service named, so its PRICE_UNAVAILABLE keeps the
            // alert service's meaning. Its SERVICE_UNAVAILABLE, a generic
            // code, is read before.
            return Error::Api {
                message: fallback_message.clone(),
                code,
                metadata: Vec::new(),
                violations: Vec::new(),
                answer: None,
            }
            .with_service(ALERTS_SERVICE.to_owned());
        }
        #[cfg(feature = "claims")]
        if let Some(claim_detail) = decode_claim_error_detail(detail) {
            // "Retry the request." stands as the claims service's own
            // ERROR_CODE_CONFLICT only as the contract answers it, `aborted`.
            let conflict =
                claim_detail.code.as_known() == Some(ClaimErrorCode::ERROR_CODE_CONFLICT);
            let refusal = claim_error(
                claim_detail,
                err.code,
                status,
                raw_message,
                fallback_message.clone(),
                header_retry,
            );
            return if conflict && err.code != ErrorCode::Aborted {
                refusal
            } else {
                refusal.with_claims_origin()
            };
        }
        if let Some(ledger_detail) = decode_ledger_error_detail(detail) {
            let code = known_or_unknown_code(
                ledger_detail.code.as_known().map(|c| c.proto_name()),
                ledger_detail.code.to_i32(),
            );
            if let Some(typed) =
                typed_code_error(LEDGER_PACKAGE, &code, err.code, &fallback_message)
            {
                return typed;
            }
            if err.code == ErrorCode::Unavailable {
                return Error::Server {
                    message: fallback_message.clone(),
                    code: Some(code),
                    answer: None,
                };
            }
            if is_auth_like_error_code(&code, err.code) {
                return Error::auth(fallback_message.clone());
            }
            return Error::Api {
                message: fallback_message.clone(),
                code,
                metadata: ledger_detail_metadata(&ledger_detail),
                violations: Vec::new(),
                answer: None,
            };
        }
        #[cfg(feature = "transfers")]
        if let Some(transfer_detail) = decode_transfer_error_detail(detail) {
            let code = known_or_unknown_code(
                transfer_detail.code.as_known().map(|c| c.proto_name()),
                transfer_detail.code.to_i32(),
            );
            if is_attempt_refused_code(TRANSFER_PACKAGE, &code) {
                return attempt_refused_error(code, fallback_message);
            }
            if matches!(
                transfer_detail.code.as_known(),
                Some(TransferErrorCode::RateLimitExceeded)
            ) {
                return rate_limit_error(fallback_message.clone(), None, header_retry, Some(code));
            }
            // A missing grant (`ERROR_CODE_PERMISSION_DENIED`, or
            // `ERROR_CODE_POLICY_DENIED` for a sub-account role) keeps its code
            // and the message naming the action to grant: the credentials
            // were accepted, the operation is not allowed. A batch read
            // refused this way is not an unknown batch.
            if err.code == ErrorCode::PermissionDenied
                && matches!(
                    transfer_detail.code.as_known(),
                    Some(TransferErrorCode::PermissionDenied | TransferErrorCode::PolicyDenied)
                )
            {
                return Error::PermissionDenied {
                    message: if raw_message.is_empty() {
                        fallback_message.clone()
                    } else {
                        raw_message.to_owned()
                    },
                    status,
                    code,
                    context: String::new(),
                    endpoint: String::new(),
                    problem: None,
                    answer: None,
                };
            }
            if let Some(typed) =
                typed_code_error(TRANSFER_PACKAGE, &code, err.code, &fallback_message)
            {
                return typed;
            }
            if err.code == ErrorCode::Unavailable {
                return Error::Server {
                    message: fallback_message.clone(),
                    code: Some(code),
                    answer: None,
                };
            }
            if is_auth_like_error_code(&code, err.code) {
                return Error::auth(fallback_message.clone());
            }
            return Error::Api {
                message: fallback_message.clone(),
                code,
                metadata: Vec::new(),
                violations: Vec::new(),
                answer: None,
            };
        }
        if let Some(service) = decode_service_code(detail) {
            let code = known_or_unknown_code(service.name, service.number);
            // Swap INTERNAL_ERROR changed nothing, as its contract says: no
            // Swap was created, reserved or canceled. A definite failure,
            // which retrying does not resolve.
            if service.package == "swap.v1" && service.name == Some("INTERNAL_ERROR") {
                return Error::Api {
                    message: fallback_message.clone(),
                    code,
                    metadata: Vec::new(),
                    violations: Vec::new(),
                    answer: None,
                };
            }
            // The price band and auction codes refuse only their own read.
            if market_read_answers(
                answer_path(&err).unwrap_or_default(),
                service.package,
                &code,
            ) && let Some(typed) =
                typed_code_error(service.package, &code, err.code, &fallback_message)
            {
                return typed;
            }
            // Otherwise the answer reads by its status, as it did before
            // this SDK read these details, and keeps the code.
            surfaced_code = surfaced_code.or(Some(code));
        }
    }
    let problem = err
        .details
        .iter()
        .find(|d| d.type_url == crate::transport::HTTP_PROBLEM_TYPE)
        .and_then(|d| d.debug.as_ref());
    let problem_code = problem
        .and_then(|d| d.get("code"))
        .and_then(serde_json::Value::as_str);
    let named_code = problem_code.unwrap_or(raw_message);
    // The size refusal is read from its typed detail (above) or a REST
    // problem's own code, never from message text alone.
    let untyped_size_text =
        named_code == problem_codes::REQUEST_TOO_LARGE && problem_code != Some(named_code);
    let named_code = if is_placeholder_code(named_code) || untyped_size_text {
        ""
    } else {
        named_code
    };
    let normalized_code = error_code_from_name(named_code);
    // A REST problem at a 5xx whose code the called service does not define
    // proves nothing: the transport made it an answer without a code.
    let rest_5xx = problem_code.is_some() && status >= 500;
    // A daily reward payout delay named by a REST problem reads as its
    // ConnectRPC detail does (claim_error): a known outcome, nothing paid.
    let claim_code = format!(
        "ERROR_CODE_{}",
        named_code.trim_start_matches("ERROR_CODE_")
    );
    if problem_code.is_some()
        && !rest_5xx
        && (claim_code == claim_codes::CLAIM_TEMPORARILY_UNAVAILABLE
            || claim_code == claim_codes::CLAIM_PAYOUT_UNAVAILABLE)
    {
        return Error::Api {
            message: fallback_message,
            code: claim_code,
            metadata: Vec::new(),
            violations: Vec::new(),
            answer: None,
        };
    }
    // A code-only ConnectRPC message names an admission refusal by name.
    if err.code == ErrorCode::Unavailable
        && status == 503
        && !rest_5xx
        && known_admission_refusal(&normalized_code)
    {
        return Error::AdmissionUnavailable {
            message: fallback_message,
            code: normalized_code,
            problem: None,
            answer: None,
        };
    }
    // A code-only `resource_exhausted` message names an orders code as the
    // orders service does, and any other code as sent. Either is read as an
    // orders code: no other service's contract makes it retryable.
    let message_code = |name: &str| {
        let prefixed = format!("ERROR_CODE_{}", name.trim_start_matches("ERROR_CODE_"));
        if OrderErrorCode::from_proto_name(&prefixed).is_some() {
            prefixed
        } else {
            name.to_owned()
        }
    };
    if problem_code.is_none()
        && err.code == ErrorCode::ResourceExhausted
        && named_code != problem_codes::REQUEST_TOO_LARGE
        && (OrderErrorCode::from_proto_name(&message_code(named_code)).is_some()
            || is_service_code_message(named_code))
        && !retryable_resource_code(&normalized_code)
    {
        return Error::Api {
            message: fallback_message,
            code: message_code(named_code),
            metadata: Vec::new(),
            violations: Vec::new(),
            answer: None,
        }
        .with_service(ORDERS_SERVICE.to_owned());
    }
    if (err.code == ErrorCode::Unavailable
        && status == 503
        && !rest_5xx
        && normalized_code == "ERROR_CODE_ACCOUNT_ROUTING_INVALID")
        || is_outcome_unknown_code(named_code)
        || (err.code == ErrorCode::ResourceExhausted
            && (OrderErrorCode::from_proto_name(&normalized_code).is_some()
                || is_service_code_message(named_code))
            && !retryable_resource_code(&normalized_code))
    {
        let claim_outcome = is_claim_outcome_code(named_code);
        return Error::Api {
            message: fallback_message,
            code: if claim_outcome {
                claim_codes::CLAIM_OUTCOME_UNKNOWN.to_owned()
            } else {
                error_code_from_name(named_code)
            },
            metadata: if claim_outcome {
                problem_claim_id_metadata(&err)
            } else {
                Vec::new()
            },
            violations: Vec::new(),
            answer: None,
        };
    }
    let code = err.code;
    let message = fallback_message;
    if is_cloudflare_browser_ban(&message) {
        return Error::transport(cloudflare_1010_message());
    }
    match code {
        ErrorCode::Unauthenticated | ErrorCode::PermissionDenied => Error::auth(message),
        ErrorCode::ResourceExhausted => {
            let code = error_code_from_name(named_code);
            let code = OrderErrorCode::from_proto_name(&code)
                .map(|_| code)
                .or(surfaced_code);
            rate_limit_error(message, None, header_retry, code)
        }
        // The contract never uses unknown, data_loss or canceled, and none of
        // them says a request was refused.
        ErrorCode::Unavailable
        | ErrorCode::Internal
        | ErrorCode::Unknown
        | ErrorCode::DataLoss
        | ErrorCode::Canceled => Error::Server {
            message: match &future_code {
                Some(label) => format!("{message} ({label})"),
                None => message,
            },
            // A newly read service's code, or a code this SDK can't name,
            // kept for diagnosis only.
            code: surfaced_code.or(future_code),
            answer: None,
        },
        // A deadline that names a code keeps it.
        ErrorCode::DeadlineExceeded => match surfaced_code.or(future_code) {
            Some(code) => Error::Server {
                message,
                code: Some(code),
                answer: None,
            },
            None => Error::transport(message),
        },
        ErrorCode::Unimplemented => Error::NotImplemented {
            message,
            code: surfaced_code,
            answer: None,
        },
        _ => Error::Api {
            message,
            code: if has_marker(crate::transport::HTTP_PROBLEM_TYPE) && !untyped_size_text {
                error_code_from_name(named_code)
            } else {
                surfaced_code.unwrap_or_else(|| format!("{code:?}"))
            },
            metadata: Vec::new(),
            violations: placeholder_violations,
            answer: None,
        },
    }
}

/// The error a REST problem reads as, as the transport read it in the same
/// order as [`map_connect_error`] reads a ConnectRPC answer: `debug.reading`
/// names the kind, `debug.code` the code and `debug.violations` the field
/// violations.
fn rest_reading_error(reading: &ErrorDetail, message: String) -> Error {
    let field = |name: &str| {
        reading
            .debug
            .as_ref()
            .and_then(|debug| debug.get(name))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let code = field("code");
    match field("reading").as_str() {
        "server" => Error::Server {
            message,
            code: Some(code),
            answer: None,
        },
        "admission" => Error::AdmissionUnavailable {
            message,
            code,
            problem: None,
            answer: None,
        },
        "not_implemented" => Error::NotImplemented {
            message,
            code: Some(code),
            answer: None,
        },
        "contract" => Error::response_contract("error answer", message),
        _ => Error::Api {
            message,
            code,
            metadata: Vec::new(),
            violations: reading
                .debug
                .as_ref()
                .and_then(|debug| debug.get("violations"))
                .and_then(serde_json::Value::as_array)
                .map(|violations| {
                    violations
                        .iter()
                        .map(|violation| {
                            let text = |name: &str| {
                                violation
                                    .get(name)
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned()
                            };
                            OrderFieldViolation {
                                field_path: text("fieldPath"),
                                rule_id: text("ruleId"),
                                message: text("message"),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default(),
            answer: None,
        },
    }
}

/// Proto name of a known error code, or `UNKNOWN_ERROR_CODE(<n>)` for a code
/// this SDK version does not know yet, so the server's code is never lost.
pub(crate) fn known_or_unknown_code(known: Option<&str>, raw: i32) -> String {
    known.map_or_else(|| format!("UNKNOWN_ERROR_CODE({raw})"), str::to_owned)
}

/// An Orders API refusal as every order path names it, and as
/// [`Error::Api`]'s `code` does: the full `orders.v1.ErrorCode` name
/// (`ERROR_CODE_MIN_QTY`), or `UNKNOWN_ERROR_CODE(<number>)` for a number
/// this SDK does not know.
pub(crate) fn order_error_code(code: buffa::EnumValue<OrderErrorCode>) -> String {
    known_or_unknown_code(order_code_name(code), code.to_i32())
}

/// The full `orders.v1.ErrorCode` name of `code`; `None` for a number this
/// SDK does not know.
pub(crate) fn order_code_name(code: buffa::EnumValue<OrderErrorCode>) -> Option<&'static str> {
    code.as_known().map(|c| c.proto_name())
}

/// A batch item's refusal as [`order_error_code`] names it: from the code of
/// its `orders.v1.ErrorDetail`, or from the name the item carries when the
/// detail has no code. Empty for an item with neither.
pub(crate) fn order_refusal_code(detail: Option<&OrderErrorDetail>, name: &str) -> String {
    match detail {
        Some(detail) if detail.code.to_i32() != 0 => order_error_code(detail.code),
        _ => order_codes::from_status_code(name).unwrap_or_default(),
    }
}

mod request_violations;
#[cfg(test)]
mod request_violations_tests;
#[cfg(test)]
mod typed_code_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::auth::v1::AuthErrorCode;
    use buffa::EnumValue;

    fn map_auth(code: AuthErrorCode, message: &str) -> Error {
        let detail_msg = AuthErrorDetail {
            code: EnumValue::Known(code),
            message: message.into(),
            ..Default::default()
        };
        map_connect_error(ConnectError::permission_denied("denied").with_detail(
            ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail_msg),
        ))
    }

    #[test]
    fn map_connect_error_surfaces_auth_revision_conflict() {
        match map_auth(AuthErrorCode::AUTH_REVISION_CONFLICT, "resource changed") {
            Error::Api { message, code, .. } => {
                assert_eq!(code, "AUTH_REVISION_CONFLICT");
                assert_eq!(message, "resource changed");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn map_connect_error_names_the_stopped_bot_subaccount_key_refusal() {
        let detail = AuthErrorDetail {
            code: EnumValue::Known(AuthErrorCode::AUTH_STRATEGY_BOT_SUBACCOUNT_KEY_REFUSED),
            ..Default::default()
        };
        let err = map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "bot sub-account key").with_detail(
                ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail),
            ),
        );
        assert_eq!(
            err.auth_error_code(),
            Some(auth_codes::STRATEGY_BOT_SUBACCOUNT_KEY_REFUSED),
            "{err:?}"
        );
        // Final for the request: nothing was created, and sending it again
        // is refused the same way.
        assert!(!err.is_retryable());
        assert!(!err.mutation_outcome_unknown());
    }

    /// `AUTH_OWNER_GRANT_REQUIRED` is final for the request over ConnectRPC,
    /// whatever code carries its detail: never retryable and never an
    /// unknown outcome. `tests/readable_error_bodies` covers REST.
    #[test]
    fn owner_grant_required_is_a_final_refusal() {
        assert_eq!(
            auth_codes::OWNER_GRANT_REQUIRED,
            AuthErrorCode::AUTH_OWNER_GRANT_REQUIRED.proto_name()
        );
        let detail = AuthErrorDetail {
            code: EnumValue::Known(AuthErrorCode::AUTH_OWNER_GRANT_REQUIRED),
            message: "only the owner may grant it".into(),
            ..Default::default()
        };
        for code in [
            ErrorCode::PermissionDenied,
            ErrorCode::FailedPrecondition,
            ErrorCode::Unavailable,
        ] {
            let err =
                map_connect_error(ConnectError::new(code, "owner grant required").with_detail(
                    ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail),
                ));
            assert_eq!(
                err.auth_error_code(),
                Some(auth_codes::OWNER_GRANT_REQUIRED),
                "{code:?}: {err:?}"
            );
            assert!(!err.is_retryable(), "{code:?}: {err:?}");
            assert!(!err.mutation_outcome_unknown(), "{code:?}: {err:?}");
        }
    }

    #[test]
    fn map_connect_error_types_the_subaccount_owner_role_lock() {
        let detail = AuthErrorDetail {
            code: EnumValue::Known(AuthErrorCode::AUTH_SUBACCOUNT_OWNER_ROLE_LOCKED),
            ..Default::default()
        };
        let err = map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "owner role locked").with_detail(
                ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail),
            ),
        );
        assert!(
            matches!(&err, Error::Api { code, .. } if code == auth_codes::SUBACCOUNT_OWNER_ROLE_LOCKED),
            "{err:?}"
        );
        assert!(err.is_subaccount_owner_role_locked());
        assert!(!err.is_retryable());
        assert!(!err.mutation_outcome_unknown());

        let other = map_auth(AuthErrorCode::AUTH_INVALID_REQUEST, "bad");
        assert!(!other.is_subaccount_owner_role_locked());
    }

    #[test]
    fn batch_replace_status_codes_map_to_order_error_codes() {
        let map = order_codes::from_status_code;
        assert_eq!(
            map("POST_ONLY_CROSS").as_deref(),
            Some("ERROR_CODE_POST_ONLY_CROSS")
        );
        assert_eq!(
            map("PRICE_LEVELS_EXHAUSTED").as_deref(),
            Some("ERROR_CODE_PRICE_LEVELS_EXHAUSTED")
        );
        // Already prefixed, or unknown to this SDK version: kept as given.
        assert_eq!(
            map("ERROR_CODE_POST_ONLY_CROSS").as_deref(),
            Some("ERROR_CODE_POST_ONLY_CROSS")
        );
        assert_eq!(
            map("SOME_FUTURE_REFUSAL").as_deref(),
            Some("SOME_FUTURE_REFUSAL")
        );
        assert_eq!(map(""), None);
    }

    #[test]
    fn map_connect_error_never_returns_an_empty_auth_message() {
        let mapped = map_connect_error(ConnectError::unauthenticated(""));
        match mapped {
            Error::Auth { message, .. } => assert!(!message.trim().is_empty()),
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn map_connect_error_surfaces_rate_limits() {
        let mut headers = http::HeaderMap::new();
        headers.insert("retry-after", http::HeaderValue::from_static("2.5"));
        let mapped = map_connect_error(
            ConnectError::new(ErrorCode::ResourceExhausted, "request rate exceeded")
                .with_headers(headers),
        );
        match mapped {
            Error::RateLimit {
                message,
                retry_after,
                detail,
                code,
                ..
            } => {
                assert_eq!(message, "resource_exhausted: request rate exceeded");
                assert_eq!(retry_after, Some(2.5));
                assert!(detail.is_none());
                assert!(code.is_none());
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn map_connect_error_surfaces_nested_rate_limit_detail() {
        use crate::proto::orders::v1::{
            ErrorCode as OrderErrorCode, ErrorDetail as OrderErrorDetail,
        };
        use crate::proto::polyester::ratelimit::v1::{
            FailureReason, LimiterScope, PolicyClass, RateLimitDetail as ProtoRateLimitDetail,
            RefillModel,
        };

        let mut headers = http::HeaderMap::new();
        headers.insert("retry-after", http::HeaderValue::from_static("9"));
        let detail_msg = OrderErrorDetail {
            code: OrderErrorCode::RateLimitExceeded.into(),
            rate_limit: ProtoRateLimitDetail {
                reason: FailureReason::QUOTA_EXCEEDED.into(),
                limit: Some(100),
                remaining: Some(0),
                retry_after_ms: Some(2500),
                policy_version: Some(3),
                operation_id: "orders.create".into(),
                policy_class: PolicyClass::TRADING_PLACE.into(),
                scope: LimiterScope::API_KEY.into(),
                refill_model: RefillModel::CONTINUOUS.into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let mapped = map_connect_error(
            ConnectError::new(ErrorCode::ResourceExhausted, "slow down")
                .with_headers(headers)
                .with_detail(ErrorDetail::from_message(
                    "orders.v1.ErrorDetail",
                    &detail_msg,
                )),
        );
        match mapped {
            Error::RateLimit {
                retry_after,
                detail,
                ..
            } => {
                assert_eq!(retry_after, Some(2.5));
                let detail = detail.expect("detail");
                assert_eq!(detail.reason, "QUOTA_EXCEEDED");
                assert_eq!(detail.limit, Some(100));
                assert_eq!(detail.remaining, Some(0));
                assert_eq!(detail.retry_after_ms, Some(2500));
                assert_eq!(detail.policy_version, Some(3));
                assert_eq!(detail.operation_id, "orders.create");
                assert_eq!(detail.policy_class, "TRADING_PLACE");
                assert_eq!(detail.scope, "API_KEY");
                assert_eq!(detail.refill_model, "CONTINUOUS");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn map_connect_error_reads_retry_pushback_milliseconds_from_trailers() {
        let mut trailers = http::HeaderMap::new();
        trailers.insert(
            "grpc-retry-pushback-ms",
            http::HeaderValue::from_static("1250"),
        );
        let mapped = map_connect_error(
            ConnectError::new(ErrorCode::ResourceExhausted, "slow down").with_trailers(trailers),
        );
        assert_eq!(mapped.retry_after(), Some(1.25));
    }

    #[test]
    fn retry_classification_is_conservative_for_mutations() {
        let timeout = Error::transport("deadline exceeded");
        assert!(!timeout.is_retryable());
        assert!(timeout.mutation_outcome_unknown());

        let limited = Error::RateLimit {
            code: None,
            message: "slow down".into(),
            retry_after: Some(1.0),
            detail: None,
            cause_code: None,
            level_index: None,
            answer: None,
        };
        assert!(limited.is_retryable());
        assert!(!limited.mutation_outcome_unknown());

        let contract =
            Error::response_contract("BatchCreateOrders", "reported counts do not match items");
        assert!(!contract.is_retryable());
        assert!(contract.mutation_outcome_unknown());

        assert!(!Error::validation("bad price").is_retryable());
    }

    #[test]
    fn order_unavailable_classification() {
        for name in [
            "ERROR_CODE_RATE_LIMIT_POLICY_UNAVAILABLE",
            "ERROR_CODE_POLICY_UNAVAILABLE",
            "ERROR_CODE_FEE_SCHEDULE_UNAVAILABLE",
            "ERROR_CODE_UNAVAILABLE",
            "ERROR_CODE_PAIR_BACKLOGGED",
            "ERROR_CODE_CELL_BACKLOGGED",
            "ERROR_CODE_SHARD_BACKLOGGED",
            "ERROR_CODE_ORDER_MODIFY_IN_PROGRESS",
            "ERROR_CODE_ORDER_PLACEMENT_PENDING",
            "ERROR_CODE_SETTLEMENT_BACKLOGGED",
            "ERROR_CODE_TRIGGER_CONTROLS_BUSY",
            "ERROR_CODE_TRIGGER_CONTROL_IN_PROGRESS",
            "ERROR_CODE_ACCOUNT_ROUTING_INVALID",
            "ERROR_CODE_UPSTREAM_ERROR",
        ] {
            let code = OrderErrorCode::from_proto_name(name).unwrap();
            let mapped = map_order(code, ErrorCode::Unavailable);
            // The two generic orders codes leave a write's outcome unknown; a
            // route that is not configured is final; every other typed code
            // answered as unavailable is a definite refusal to retry later.
            let generic = matches!(name, "ERROR_CODE_UNAVAILABLE" | "ERROR_CODE_UPSTREAM_ERROR");
            let routing = name == "ERROR_CODE_ACCOUNT_ROUTING_INVALID";
            match (generic, routing) {
                (true, _) => assert!(matches!(mapped, Error::Server { .. }), "{mapped:?}"),
                (_, true) => assert!(matches!(mapped, Error::Api { .. }), "{mapped:?}"),
                _ => assert!(
                    matches!(mapped, Error::AdmissionUnavailable { .. }),
                    "{mapped:?}"
                ),
            }
            assert_eq!(
                mapped.is_retryable(),
                !generic && !routing,
                "{code:?}: {mapped:?}"
            );
            assert_eq!(mapped.mutation_outcome_unknown(), generic, "{code:?}");
        }
    }

    #[test]
    fn withdraw_unavailable_classification() {
        for name in [
            "ERROR_CODE_SERVICE_UNAVAILABLE",
            "ERROR_CODE_ACCOUNT_SHARD_UNAVAILABLE",
            "ERROR_CODE_CAPITAL_VIEW_UNAVAILABLE",
            "ERROR_CODE_DESTINATION_VALIDATION_UNAVAILABLE",
            "ERROR_CODE_FEE_UNAVAILABLE",
            "ERROR_CODE_STEP_UP_UNAVAILABLE",
            "ERROR_CODE_SUPPLY_UNAVAILABLE",
        ] {
            let detail = WithdrawErrorDetail {
                code: WithdrawErrorCode::from_proto_name(name).unwrap().into(),
                ..Default::default()
            };
            let mapped = map_connect_error(
                ConnectError::new(ErrorCode::Unavailable, "retry later").with_detail(
                    ErrorDetail::from_message("chain.withdraw.v1.ErrorDetail", &detail),
                ),
            );
            // An earlier attempt with the same key may have moved the funds.
            assert!(matches!(mapped, Error::Server { .. }), "{name}: {mapped:?}");
            assert!(!mapped.is_retryable(), "{name}: {mapped:?}");
            assert!(mapped.mutation_outcome_unknown(), "{name}");
        }
    }

    /// `ERROR_CODE_CONFLICT` is retryable only as the claims service's
    /// refusal ("Retry the request."): withdraw answers the same code for a
    /// withdrawal still being processed, an unknown outcome, and a problem
    /// that names no service is a refusal.
    #[test]
    fn only_a_claims_conflict_is_retryable() {
        let withdraw = WithdrawErrorDetail {
            code: buffa::EnumValue::Known(WithdrawErrorCode::ERROR_CODE_CONFLICT),
            ..Default::default()
        };
        for err in [
            map_connect_error(
                ConnectError::new(ErrorCode::Aborted, "conflict").with_detail(
                    ErrorDetail::from_message("chain.withdraw.v1.ErrorDetail", &withdraw),
                ),
            ),
            map_connect_error(
                ConnectError::new(ErrorCode::Aborted, "conflict").with_detail(ErrorDetail {
                    type_url: crate::transport::HTTP_PROBLEM_TYPE.into(),
                    value: None,
                    debug: Some(serde_json::json!({"status": 409, "code": "CONFLICT"})),
                }),
            ),
        ] {
            let code = match &err {
                Error::Server { code, .. } => code.as_deref(),
                Error::Api { code, .. } => Some(code.as_str()),
                _ => None,
            };
            assert_eq!(code, Some("ERROR_CODE_CONFLICT"), "{err:?}");
            assert!(!err.is_retryable(), "{err:?}");
        }
    }

    /// A REST problem names the size refusal only by its own `code`: one
    /// without a code whose message text reads `REQUEST_TOO_LARGE` is not one.
    #[test]
    fn only_a_problem_code_names_the_rest_size_refusal() {
        let problem = |debug: serde_json::Value| ErrorDetail {
            type_url: crate::transport::HTTP_PROBLEM_TYPE.into(),
            value: None,
            debug: Some(debug),
        };
        for code in [ErrorCode::ResourceExhausted, ErrorCode::InvalidArgument] {
            let err = map_connect_error(
                ConnectError::new(code, "REQUEST_TOO_LARGE")
                    .with_detail(problem(serde_json::json!({"status": 413}))),
            );
            assert!(!err.is_request_too_large(), "{code:?}: {err:?}");
        }
        let err = map_connect_error(
            ConnectError::new(ErrorCode::InvalidArgument, "request too large").with_detail(
                problem(serde_json::json!({"status": 413, "code": "REQUEST_TOO_LARGE"})),
            ),
        );
        assert!(err.is_request_too_large(), "{err:?}");
    }

    /// A POV refusal reads the same over ConnectRPC, by its typed detail, and
    /// over REST, by the catalog name its problem carries, as
    /// `TWAP_DURATION_INVALID` does: the full `ERROR_CODE_` name, final.
    #[test]
    fn pov_refusals_read_alike_over_connect_and_rest() {
        let problem = |code: &str| ErrorDetail {
            type_url: crate::transport::HTTP_PROBLEM_TYPE.into(),
            value: None,
            debug: Some(serde_json::json!({"status": 400, "code": code})),
        };
        for (code, number, want) in [
            (
                OrderErrorCode::ERROR_CODE_POV_RATE_INVALID,
                316,
                "ERROR_CODE_POV_RATE_INVALID",
            ),
            (
                OrderErrorCode::ERROR_CODE_POV_DURATION_INVALID,
                317,
                "ERROR_CODE_POV_DURATION_INVALID",
            ),
            (
                OrderErrorCode::ERROR_CODE_POV_LIMIT_PRICE_REQUIRED,
                320,
                "ERROR_CODE_POV_LIMIT_PRICE_REQUIRED",
            ),
            (
                OrderErrorCode::ERROR_CODE_TWAP_DURATION_INVALID,
                266,
                "ERROR_CODE_TWAP_DURATION_INVALID",
            ),
            (
                OrderErrorCode::ERROR_CODE_TWAP_SIZE_VARIANCE_INVALID,
                343,
                "ERROR_CODE_TWAP_SIZE_VARIANCE_INVALID",
            ),
        ] {
            assert_eq!(code.to_i32(), number, "{want}");
            let connect = map_connect_error(
                ConnectError::new(ErrorCode::InvalidArgument, "refused").with_detail(
                    ErrorDetail::from_message(
                        "orders.v1.ErrorDetail",
                        &OrderErrorDetail {
                            code: code.into(),
                            ..Default::default()
                        },
                    ),
                ),
            );
            let name = want.trim_start_matches("ERROR_CODE_");
            let rest = map_connect_error(
                ConnectError::new(ErrorCode::InvalidArgument, name).with_detail(problem(name)),
            );
            for (path, err) in [("connect", connect), ("rest", rest)] {
                assert!(
                    matches!(&err, Error::Api { code, .. } if code == want),
                    "{path}: {err:?}"
                );
                assert!(!err.is_retryable(), "{path}: {err:?}");
                assert!(!err.mutation_outcome_unknown(), "{path}: {err:?}");
            }
        }
    }

    #[test]
    fn admin_key_and_connected_app_codes_are_the_contract_names() {
        for (constant, code) in [
            (
                auth_codes::ADMIN_KEY_REQUIRED,
                AuthErrorCode::AUTH_ADMIN_KEY_REQUIRED,
            ),
            (
                auth_codes::ADMIN_KEY_ESCALATION_DENIED,
                AuthErrorCode::AUTH_ADMIN_KEY_ESCALATION_DENIED,
            ),
            (
                auth_codes::ADMIN_KEY_SCOPE_EXCEEDED,
                AuthErrorCode::AUTH_ADMIN_KEY_SCOPE_EXCEEDED,
            ),
            (
                auth_codes::ADMIN_KEY_FORBIDDEN_TARGET,
                AuthErrorCode::AUTH_ADMIN_KEY_FORBIDDEN_TARGET,
            ),
            (
                auth_codes::ADMIN_KEY_ALLOWLIST_INVALID,
                AuthErrorCode::AUTH_ADMIN_KEY_ALLOWLIST_INVALID,
            ),
            (
                auth_codes::ADMIN_KEY_ACTION_NOT_ALLOWED,
                AuthErrorCode::AUTH_ADMIN_KEY_ACTION_NOT_ALLOWED,
            ),
            (
                auth_codes::CONNECTED_APP_LIMIT_REACHED,
                AuthErrorCode::AUTH_CONNECTED_APP_LIMIT_REACHED,
            ),
        ] {
            assert_eq!(constant, code.proto_name());
            assert_eq!(auth_codes::from_rest_code(constant), Some(code));
            let err = map_auth(code, "refused");
            assert_eq!(err.auth_error_code(), Some(constant), "{err:?}");
            assert!(!err.is_retryable(), "{err:?}");
        }
    }

    /// The codes whose own contract status is `unavailable` are the
    /// contract's: every code the published code table answers
    /// `unavailable`, and no other.
    #[test]
    fn unavailable_status_names_are_the_contracts() {
        let table: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/rest_error_codes.json")).unwrap();
        // The lending service's codes are not read by name by this SDK: its
        // `unavailable` ones (such as OVERLOADED, which orders answer as a
        // rate refusal) stay out.
        let contract: std::collections::BTreeSet<&str> = table["codes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["connect"] == "unavailable")
            .filter(|row| {
                row["catalogs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|c| !c.as_str().unwrap().starts_with("lending"))
            })
            .map(|row| row["code"].as_str().unwrap())
            .collect();
        let listed: std::collections::BTreeSet<&str> =
            UNAVAILABLE_STATUS_NAMES.into_iter().collect();
        // CELL_BOOK_FULL (338), CELL_BACKLOGGED (332) and SHARD_BACKLOGGED
        // (333) are newer than the catalog.
        let mut contract = contract;
        contract.extend(["CELL_BOOK_FULL", "CELL_BACKLOGGED", "SHARD_BACKLOGGED"]);
        assert_eq!(listed, contract);
    }

    /// The auction read answers `AUCTION_STALE` and `AUCTION_UNKNOWN` at
    /// HTTP 503 with `Retry-After: 1`, as the price band read its codes: a
    /// refusal to retry later, not an unknown outcome.
    #[test]
    fn auction_state_codes_are_refusals_to_retry_later() {
        for code in ["AUCTION_STALE", "AUCTION_UNKNOWN"] {
            assert!(
                rest_unavailable_refusal("/marketdata.v1.MarketDataService/GetAuction", code),
                "{code}"
            );
            for other in [
                "/orders.v1.OrdersService/CreateOrder",
                "/marketdata.v1.MarketDataService/GetPriceBand",
                "/marketdata.v1.MarketDataService/GetTrades",
            ] {
                assert!(!rest_unavailable_refusal(other, code), "{other} {code}");
            }
        }
    }

    /// The price band read answers `PRICE_BAND_STALE` and
    /// `PRICE_BAND_UNKNOWN`, by its procedure and its REST route; no other
    /// call does, another market data read included.
    #[test]
    fn price_band_codes_are_refusals_of_the_price_band_read_only() {
        for code in ["PRICE_BAND_STALE", "PRICE_BAND_UNKNOWN"] {
            for (path, refusal) in [
                ("/marketdata.v1.MarketDataService/GetPriceBand", true),
                ("/v1/spot/markets/BTC-USDT/price-band", true),
                ("/marketdata.v1.MarketDataService/GetTrades", false),
                ("/marketdata.v1.MarketDataService/GetAuction", false),
                ("/marketdata.v1.HeatmapService/GetOrderbookHeatmap", false),
                ("/orders.v1.OrdersService/CreateOrder", false),
                ("/triggers.v1.TriggersService/CancelTrigger", false),
                ("/not-a-procedure", false),
            ] {
                assert_eq!(rest_unavailable_refusal(path, code), refusal, "{path}");
            }
        }
    }

    /// Each code the market data service attaches a
    /// `marketdata.v1.ErrorDetail` to keeps its reading; the detail's reason
    /// is exposed, and an error without it, or with an empty one, has none.
    #[test]
    fn market_data_refusal_exposes_its_reason() {
        let with = |code: ErrorCode, stable: &str, reason: &str| {
            let detail = crate::proto::marketdata::v1::ErrorDetail {
                reason: reason.into(),
                ..Default::default()
            };
            map_connect_error(ConnectError::new(code, stable).with_detail(
                ErrorDetail::from_message("marketdata.v1.ErrorDetail", &detail),
            ))
        };
        for (code, stable) in [
            (ErrorCode::InvalidArgument, "PAGE_TOKEN_INVALID"),
            (ErrorCode::InvalidArgument, "INVALID_ARGUMENT"),
            (ErrorCode::InvalidArgument, "BAD_REQUEST"),
            (ErrorCode::NotFound, "UNKNOWN_SYMBOL"),
            (ErrorCode::NotFound, "NOT_FOUND"),
        ] {
            let err = with(code, stable, "bad page_token");
            assert_eq!(err.market_data_reason(), Some("bad page_token"), "{stable}");
            let plain = map_connect_error(ConnectError::new(code, stable));
            assert_eq!(err.to_string(), plain.to_string(), "{stable}");
            assert_eq!(err.auth_error_code(), plain.auth_error_code(), "{stable}");
            assert_eq!(plain.market_data_reason(), None, "{stable}");
            assert_eq!(
                with(code, stable, "").market_data_reason(),
                None,
                "{stable}"
            );
        }
    }

    #[test]
    fn transfer_unavailable_classification() {
        for name in [
            "ERROR_CODE_SERVICE_UNAVAILABLE",
            "ERROR_CODE_ACCOUNT_SHARD_UNAVAILABLE",
            "ERROR_CODE_CAPITAL_VIEW_UNAVAILABLE",
            "ERROR_CODE_STEP_UP_UNAVAILABLE",
            // A batch read (or abandon) whose batch's outcome cannot be
            // returned yet: retry the read.
            "ERROR_CODE_BATCH_OUTCOME_UNAVAILABLE",
        ] {
            let detail = TransferErrorDetail {
                code: TransferErrorCode::from_proto_name(name).unwrap().into(),
                ..Default::default()
            };
            let mapped = map_connect_error(
                ConnectError::new(ErrorCode::Unavailable, "retry later").with_detail(
                    ErrorDetail::from_message("transfer.v1.ErrorDetail", &detail),
                ),
            );
            // An earlier attempt with the same key may have moved the funds;
            // a batch read wrote nothing.
            let generic = name != "ERROR_CODE_BATCH_OUTCOME_UNAVAILABLE";
            assert_eq!(
                matches!(mapped, Error::Server { .. }),
                generic,
                "{name}: {mapped:?}"
            );
            assert_eq!(mapped.is_retryable(), !generic, "{name}: {mapped:?}");
            assert_eq!(mapped.mutation_outcome_unknown(), generic, "{name}");
        }
    }

    #[test]
    fn fund_movement_unavailable_preconditions_are_not_retryable() {
        let withdraw = WithdrawErrorDetail {
            code: WithdrawErrorCode::from_proto_name("ERROR_CODE_SOURCE_SMART_ACCOUNT_UNAVAILABLE")
                .unwrap()
                .into(),
            ..Default::default()
        };
        let transfer = TransferErrorDetail {
            code: TransferErrorCode::from_proto_name("ERROR_CODE_SMART_ACCOUNT_UNAVAILABLE")
                .unwrap()
                .into(),
            ..Default::default()
        };
        for detail in [
            ErrorDetail::from_message("chain.withdraw.v1.ErrorDetail", &withdraw),
            ErrorDetail::from_message("transfer.v1.ErrorDetail", &transfer),
        ] {
            let mapped = map_connect_error(
                ConnectError::new(ErrorCode::FailedPrecondition, "not ready").with_detail(detail),
            );
            assert!(matches!(mapped, Error::Api { .. }), "{mapped:?}");
            assert!(!mapped.is_retryable(), "{mapped:?}");
        }
    }

    /// An order permission refusal is a final `Error::PermissionDenied` that
    /// keeps its full code, as every order path names it: the API key's own
    /// refusals (`ERROR_CODE_API_KEY_SPOT_TRADE_DENY`,
    /// `ERROR_CODE_API_KEY_POLICY_REQUIRED`, `ERROR_CODE_API_KEY_MARKET_DENY`)
    /// exactly as the sub-account policy's (`ERROR_CODE_POLICY_SPOT_TRADE_DENY`,
    /// `ERROR_CODE_POLICY_MARKET_DENY`).
    #[test]
    fn order_policy_denial_classification() {
        for name in [
            "ERROR_CODE_POLICY_MARKET_DENY",
            "ERROR_CODE_POLICY_TRADING_HALTED",
            "ERROR_CODE_POLICY_SPOT_TRADE_DENY",
            "ERROR_CODE_POLICY_SPOT_READ_DENY",
            "ERROR_CODE_API_KEY_SPOT_TRADE_DENY",
            "ERROR_CODE_API_KEY_POLICY_REQUIRED",
            "ERROR_CODE_API_KEY_MARKET_DENY",
            "ERROR_CODE_API_KEY_SPOT_READ_DENY",
            "ERROR_CODE_API_KEY_ROOT_SCOPE_ONLY",
            "ERROR_CODE_PERMISSION_DENIED",
            "ERROR_CODE_SUBACCOUNT_READ_FORBIDDEN",
            "ERROR_CODE_QUICKSWAP_NOT_PERMITTED",
        ] {
            let code = OrderErrorCode::from_proto_name(name).unwrap();
            let mapped = map_order(code, ErrorCode::PermissionDenied);
            assert!(
                matches!(
                    &mapped,
                    Error::PermissionDenied { code, status: 403, .. } if code == name
                ),
                "{name}: {mapped:?}"
            );
            assert!(!mapped.is_retryable(), "{name}: {mapped:?}");
            assert!(!mapped.mutation_outcome_unknown(), "{name}: {mapped:?}");
        }
        assert_eq!(
            OrderErrorCode::from_proto_name("ERROR_CODE_API_KEY_SPOT_TRADE_DENY")
                .unwrap()
                .to_i32(),
            78
        );
        // An unauthenticated order refusal is still an authentication error.
        let unauthenticated = map_order(
            OrderErrorCode::from_proto_name("ERROR_CODE_UNAUTHENTICATED").unwrap(),
            ErrorCode::Unauthenticated,
        );
        assert!(
            matches!(unauthenticated, Error::Auth { .. }),
            "{unauthenticated:?}"
        );
        // A call names its procedure on the refusal, as a REST problem does.
        let named = map_order(
            OrderErrorCode::from_proto_name("ERROR_CODE_API_KEY_SPOT_TRADE_DENY").unwrap(),
            ErrorCode::PermissionDenied,
        )
        .for_procedure("/orders.v1.OrdersService/CreateOrder");
        assert!(
            matches!(
                &named,
                Error::PermissionDenied { endpoint, context, .. }
                    if endpoint == "/orders.v1.OrdersService/CreateOrder"
                        && context == "orders.v1.OrdersService/CreateOrder"
            ),
            "{named:?}"
        );
    }

    /// A trigger cancel, pause, resume or modify of an ended trigger answers
    /// `TRIGGER_STATUS_INVALID`: already done. `TRIGGER_NOT_FOUND` can also
    /// mean a wrong ID, so it is not reported as ended.
    #[test]
    fn trigger_status_invalid_is_already_ended() {
        let ended = map_order(
            OrderErrorCode::ERROR_CODE_TRIGGER_STATUS_INVALID,
            ErrorCode::FailedPrecondition,
        );
        assert!(ended.is_trigger_already_ended(), "{ended:?}");
        assert!(!ended.is_order_already_terminal());
        assert!(!ended.is_retryable() && !ended.mutation_outcome_unknown());
        assert_eq!(
            ended.auth_error_code(),
            Some(order_codes::TRIGGER_STATUS_INVALID)
        );
        let gone = map_order(
            OrderErrorCode::ERROR_CODE_TRIGGER_NOT_FOUND,
            ErrorCode::NotFound,
        );
        assert!(!gone.is_trigger_already_ended(), "{gone:?}");
        assert_eq!(gone.auth_error_code(), Some(order_codes::TRIGGER_NOT_FOUND));
        let order_ended = map_order(
            OrderErrorCode::ERROR_CODE_ORDER_ALREADY_TERMINAL,
            ErrorCode::FailedPrecondition,
        );
        assert!(!order_ended.is_trigger_already_ended());
        assert!(!Error::transport("down").is_trigger_already_ended());
    }

    /// A price-alert call an API key's policy does not grant
    /// (`READ_PRICE_ALERTS` to list, `MANAGE_PRICE_ALERTS` to create, update
    /// or cancel) keeps the auth code `AUTH_API_KEY_ACCESS_DENIED`.
    #[test]
    fn price_alert_permission_refusal_keeps_its_auth_code() {
        let mapped = map_auth(
            AuthErrorCode::AUTH_API_KEY_ACCESS_DENIED,
            "API key policy does not grant MANAGE_PRICE_ALERTS",
        );
        assert_eq!(
            mapped.auth_error_code(),
            Some("AUTH_API_KEY_ACCESS_DENIED"),
            "{mapped:?}"
        );
        assert!(matches!(mapped, Error::Api { .. }), "{mapped:?}");
        assert!(!mapped.is_retryable());
    }

    #[test]
    fn order_unavailable_precondition_classification() {
        for name in [
            "ERROR_CODE_MARKET_PRICE_UNAVAILABLE",
            "ERROR_CODE_ORDER_LIMITS_UNAVAILABLE",
        ] {
            let code = OrderErrorCode::from_proto_name(name).unwrap();
            let mapped = map_order(code, ErrorCode::FailedPrecondition);
            assert!(matches!(mapped, Error::Api { .. }), "{name}: {mapped:?}");
            assert!(!mapped.is_retryable(), "{name}: {mapped:?}");
        }
    }

    fn map_order(code: OrderErrorCode, connect_code: ErrorCode) -> Error {
        let detail = OrderErrorDetail {
            code: EnumValue::Known(code),
            ..Default::default()
        };
        map_connect_error(
            ConnectError::new(connect_code, "order error")
                .with_detail(ErrorDetail::from_message("orders.v1.ErrorDetail", &detail)),
        )
    }

    /// A sub-account policy cap refusal (`POLICY_MAX_NOTIONAL`,
    /// `POLICY_MAX_OPEN_ORDERS`) is `invalid_argument` (HTTP 400): an order
    /// refusal that maps by its status to an `Error::Api` keeping its code,
    /// never to `Error::Auth`, whatever "POLICY" its name contains.
    #[test]
    fn policy_cap_refusal_is_an_api_error_that_keeps_its_code() {
        for name in [
            "ERROR_CODE_POLICY_MAX_NOTIONAL",
            "ERROR_CODE_POLICY_MAX_OPEN_ORDERS",
        ] {
            let mapped = map_order(
                OrderErrorCode::from_proto_name(name).unwrap(),
                ErrorCode::InvalidArgument,
            );
            assert!(
                matches!(&mapped, Error::Api { code, .. } if code == name),
                "{name}: {mapped:?}"
            );
            assert!(!mapped.is_retryable(), "{name}: {mapped:?}");
            assert!(!mapped.mutation_outcome_unknown(), "{name}: {mapped:?}");
        }
        // With permission_denied a policy code stays a permission refusal,
        // and with unauthenticated an authentication error.
        for name in [
            "ERROR_CODE_POLICY_SPOT_TRADE_DENY",
            "ERROR_CODE_POLICY_MARKET_DENY",
        ] {
            let code = OrderErrorCode::from_proto_name(name).unwrap();
            let denied = map_order(code, ErrorCode::PermissionDenied);
            assert!(
                matches!(&denied, Error::PermissionDenied { .. }),
                "{name}: {denied:?}"
            );
            let unauthenticated = map_order(code, ErrorCode::Unauthenticated);
            assert!(
                matches!(&unauthenticated, Error::Auth { .. }),
                "{name}: {unauthenticated:?}"
            );
        }
    }

    /// Orders and triggers answer insufficient funds with `failed_precondition`
    /// (it was `invalid_argument`): the same typed refusal either way, an
    /// account-state refusal that is neither retryable nor of unknown outcome.
    #[test]
    fn insufficient_funds_reads_the_same_at_either_connect_code() {
        for connect_code in [ErrorCode::FailedPrecondition, ErrorCode::InvalidArgument] {
            let mapped = map_order(OrderErrorCode::ERROR_CODE_INSUFFICIENT_FUNDS, connect_code);
            match &mapped {
                Error::Api {
                    code, violations, ..
                } => {
                    assert_eq!(code, "ERROR_CODE_INSUFFICIENT_FUNDS", "{connect_code:?}");
                    assert!(violations.is_empty(), "{connect_code:?}");
                }
                other => panic!("{connect_code:?}: {other:?}"),
            }
            assert!(!mapped.is_retryable(), "{connect_code:?}");
            assert!(!mapped.mutation_outcome_unknown(), "{connect_code:?}");
        }
    }

    #[test]
    fn attached_leg_and_trigger_refusals_follow_retry_guidance() {
        for (proto_code, connect_code) in [
            (
                OrderErrorCode::ERROR_CODE_ATTACHED_LEGS_EXCEEDED,
                ErrorCode::FailedPrecondition,
            ),
            (
                OrderErrorCode::ERROR_CODE_FEE_ASSET_INVALID,
                ErrorCode::InvalidArgument,
            ),
            (
                OrderErrorCode::ERROR_CODE_FEE_CEILING_INVALID,
                ErrorCode::InvalidArgument,
            ),
            (
                OrderErrorCode::ERROR_CODE_UNSUPPORTED_FIELD_SET,
                ErrorCode::InvalidArgument,
            ),
            (
                OrderErrorCode::ERROR_CODE_TRIGGER_FIRE_LIMIT_REACHED,
                ErrorCode::FailedPrecondition,
            ),
            (
                OrderErrorCode::ERROR_CODE_CONDITION_FLAGS_INVALID,
                ErrorCode::InvalidArgument,
            ),
            (
                OrderErrorCode::ERROR_CODE_CONDITION_PARAMETER_SET,
                ErrorCode::InvalidArgument,
            ),
            // TWAP capacity explicitly permits retrying later.
            (
                OrderErrorCode::ERROR_CODE_TWAP_CAPACITY_REACHED,
                ErrorCode::ResourceExhausted,
            ),
            (
                OrderErrorCode::ERROR_CODE_CHILD_ORDER_INCONSISTENT,
                ErrorCode::FailedPrecondition,
            ),
        ] {
            let want = proto_code.proto_name();
            let mapped = map_order(proto_code, connect_code);
            if proto_code == OrderErrorCode::ERROR_CODE_TWAP_CAPACITY_REACHED {
                assert!(matches!(&mapped,Error::RateLimit{code:Some(code),..} if code==want));
                assert!(mapped.is_retryable());
                assert!(!mapped.mutation_outcome_unknown());
                continue;
            }
            match &mapped {
                Error::Api { code, .. } => assert_eq!(code, want),
                other => panic!("{want}: unexpected error {other:?}"),
            }
            assert!(!mapped.is_retryable(), "{want} must not be retryable");
            assert!(
                !mapped.mutation_outcome_unknown(),
                "{want} has a known outcome"
            );
        }
    }

    /// `LEG_CHILD_LIMIT` is the contract's code, and the leg limit the one
    /// `OcoIntent` states.
    #[test]
    fn leg_child_limit_names_the_contracts_code_and_limit() {
        assert_eq!(
            super::order_codes::LEG_CHILD_LIMIT,
            crate::codecs::decode::enum_proto_name(&buffa::EnumValue::from(
                OrderErrorCode::ERROR_CODE_LEG_CHILD_LIMIT
            ))
        );
        let docs = include_str!("gen/buffa/triggers.v1.rs");
        assert!(docs.contains(&format!(
            "Each leg places at most {} orders.",
            crate::models::OCO_LEG_MAX_ORDERS
        )));
    }

    #[test]
    fn outcome_unknown_set_is_every_generated_outcome_unknown_order_code() {
        let generated: Vec<&str> = OrderErrorCode::values()
            .iter()
            .map(|code| code.proto_name())
            .filter(|name| name.ends_with("_OUTCOME_UNKNOWN"))
            .collect();
        for want in [
            "ERROR_CODE_ORDER_CREATE_OUTCOME_UNKNOWN",
            "ERROR_CODE_ORDER_CANCEL_OUTCOME_UNKNOWN",
            "ERROR_CODE_ORDER_MODIFY_OUTCOME_UNKNOWN",
            "ERROR_CODE_TRIGGER_CREATE_OUTCOME_UNKNOWN",
            "ERROR_CODE_TRIGGER_CONTROL_OUTCOME_UNKNOWN",
        ] {
            assert!(generated.contains(&want), "{want} missing from orders.v1");
        }
        let mut listed: Vec<&str> = order_codes::OUTCOME_UNKNOWN.to_vec();
        let mut expected = generated.clone();
        listed.sort_unstable();
        expected.sort_unstable();
        assert_eq!(listed, expected);
    }

    #[test]
    fn outcome_unknown_order_codes_require_reconciliation_and_are_not_retryable() {
        let codes: Vec<OrderErrorCode> = OrderErrorCode::values()
            .iter()
            .copied()
            .filter(|code| code.proto_name().ends_with("_OUTCOME_UNKNOWN"))
            .collect();
        assert!(codes.contains(&OrderErrorCode::ERROR_CODE_TRIGGER_CONTROL_OUTCOME_UNKNOWN));
        let mut wrong = Vec::new();
        for proto_code in codes {
            let want = proto_code.proto_name();
            let mapped = map_order(proto_code, ErrorCode::DeadlineExceeded);
            match &mapped {
                Error::Api { code, .. } => assert_eq!(code, want),
                other => panic!("unexpected error: {other:?}"),
            }
            if !mapped.mutation_outcome_unknown() {
                wrong.push(format!("{want}: mutation_outcome_unknown() is false"));
            }
            // A blind retry of a create could place a second order.
            if mapped.is_retryable() {
                wrong.push(format!("{want}: is_retryable() is true"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");

        let definite = OrderErrorDetail {
            code: EnumValue::Known(OrderErrorCode::ERROR_CODE_TRIGGER_WOULD_TRIGGER_IMMEDIATELY),
            ..Default::default()
        };
        let mapped = map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "would trigger now").with_detail(
                ErrorDetail::from_message("orders.v1.ErrorDetail", &definite),
            ),
        );
        match &mapped {
            Error::Api { code, .. } => {
                assert_eq!(code, "ERROR_CODE_TRIGGER_WOULD_TRIGGER_IMMEDIATELY")
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(!mapped.mutation_outcome_unknown());
        assert!(!mapped.is_retryable());
    }

    #[test]
    fn duplicate_client_order_id_rejection_exposes_existing_order_id() {
        let detail = OrderErrorDetail {
            code: EnumValue::Known(OrderErrorCode::ERROR_CODE_CONFLICT_DUPLICATE_CLIENT_ORDER_ID),
            existing_order_id: Some(77),
            ..Default::default()
        };
        let err = map_connect_error(
            ConnectError::new(ErrorCode::AlreadyExists, "duplicate client order id").with_detail(
                ErrorDetail::from_message("type.googleapis.com/orders.v1.ErrorDetail", &detail),
            ),
        );
        assert_eq!(
            err.existing_order_id(),
            Some(crate::public_id::test_id(crate::public_id::IdKind::Order, 77).as_str())
        );
        assert_eq!(
            err.auth_error_code(),
            Some("ERROR_CODE_CONFLICT_DUPLICATE_CLIENT_ORDER_ID")
        );
        assert!(!err.is_retryable());

        let without_holder = map_connect_error(
            ConnectError::new(ErrorCode::AlreadyExists, "duplicate client order id").with_detail(
                ErrorDetail::from_message(
                    "type.googleapis.com/orders.v1.ErrorDetail",
                    &OrderErrorDetail {
                        code: EnumValue::Known(
                            OrderErrorCode::ERROR_CODE_CONFLICT_DUPLICATE_CLIENT_ORDER_ID,
                        ),
                        ..Default::default()
                    },
                ),
            ),
        );
        assert_eq!(without_holder.existing_order_id(), None);
    }

    /// The ledger reads' retired deny codes left the contract for
    /// `PERMISSION_DENIED`; the SDK no longer names them as contract codes.
    #[test]
    fn retired_deny_codes_are_not_contract_codes() {
        for retired in [
            "API_KEY_ACTION_DENY",
            "ROLE_ACTION_DENY",
            "SUBACCOUNT_POLICY_DENY",
        ] {
            assert!(!is_recognised_rest_code(retired), "{retired}");
        }
        assert!(is_recognised_rest_code("PERMISSION_DENIED"));
    }

    /// The server's refusal of an SDK version below the environment's minimum.
    #[test]
    fn sdk_version_unsupported_is_a_contract_code() {
        assert!(is_recognised_rest_code("SDK_VERSION_UNSUPPORTED"));
    }

    #[test]
    fn timestamp_skew_message_is_a_retryable_skew_error() {
        let err = map_connect_error(ConnectError::new(
            ErrorCode::Unauthenticated,
            auth_codes::TIMESTAMP_SKEW,
        ));
        assert!(
            matches!(err, Error::TimestampSkew { status: 401, .. }),
            "{err:?}"
        );
        assert!(err.is_retryable() && !err.mutation_outcome_unknown());
    }

    fn map_auth_with(connect_code: ErrorCode, code: AuthErrorCode, message: &str) -> Error {
        let detail = AuthErrorDetail {
            code: EnumValue::Known(code),
            message: message.into(),
            ..Default::default()
        };
        map_connect_error(ConnectError::new(connect_code, message).with_detail(
            ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail),
        ))
    }

    /// A ConnectRPC skew refusal keeps every field of its timestamp window;
    /// one without a window reads none.
    #[test]
    fn connect_timestamp_skew_keeps_its_window() {
        use crate::proto::auth::v1::TimestampWindow as ProtoWindow;
        let detail = AuthErrorDetail {
            code: EnumValue::Known(AuthErrorCode::AUTH_TIMESTAMP_SKEW),
            timestamp_window: ProtoWindow {
                server_time_ms: 1_763_337_600_000,
                recv_window_ms: 10_000,
                max_future_ms: 1000,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let err = map_connect_error(
            ConnectError::new(ErrorCode::Unauthenticated, "skew").with_detail(
                ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail),
            ),
        );
        assert_eq!(
            err.timestamp_window(),
            Some(TimestampWindow {
                server_time_ms: 1_763_337_600_000,
                recv_window_ms: 10_000,
                max_future_ms: 1000,
            })
        );
        let bare = map_auth_with(
            ErrorCode::Unauthenticated,
            AuthErrorCode::AUTH_TIMESTAMP_SKEW,
            "skew",
        );
        assert_eq!(bare.timestamp_window(), None);
        assert_eq!(Error::transport("down").timestamp_window(), None);

        // Every ConnectRPC form of the refusal keeps the typed window: the
        // code in the message, as the gateway answers it, included.
        for message in [auth_codes::TIMESTAMP_SKEW, "AUTH_TIMESTAMP_SKEW"] {
            let err = map_connect_error(
                ConnectError::new(ErrorCode::Unauthenticated, message).with_detail(
                    ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail),
                ),
            );
            assert!(
                matches!(err, Error::TimestampSkew { .. }),
                "{message}: {err:?}"
            );
            assert_eq!(
                err.timestamp_window().map(|w| w.recv_window_ms),
                Some(10_000),
                "{message}"
            );
        }
    }

    #[test]
    fn connect_timestamp_skew_detail_is_the_retryable_skew_error() {
        let err = map_auth_with(
            ErrorCode::Unauthenticated,
            AuthErrorCode::AUTH_TIMESTAMP_SKEW,
            "API key timestamp is outside the allowed window",
        );
        assert!(
            matches!(err, Error::TimestampSkew { status: 401, .. }),
            "{err:?}"
        );
        assert!(err.is_retryable() && !err.mutation_outcome_unknown());
        assert_eq!(err.auth_code(), Some(AuthErrorCode::AUTH_TIMESTAMP_SKEW));
        assert_eq!(err.auth_error_code(), Some(auth_codes::TIMESTAMP_SKEW));
    }

    #[test]
    fn connect_api_key_refusals_map_like_the_gateway_answers() {
        for (proto_code, rest_code) in [
            (AuthErrorCode::AUTH_SIGNATURE_INVALID, "SIGNATURE_INVALID"),
            (AuthErrorCode::AUTH_MISSING_HEADERS, "MISSING_HEADERS"),
            (AuthErrorCode::AUTH_KEY_EXPIRED, "KEY_EXPIRED"),
            (AuthErrorCode::AUTH_KEY_DISABLED, "KEY_DISABLED"),
            (AuthErrorCode::AUTH_IP_NOT_ALLOWED, "IP_NOT_ALLOWED"),
            (
                AuthErrorCode::AUTH_API_KEY_NOT_ACCEPTED,
                "API_KEY_NOT_ACCEPTED",
            ),
        ] {
            let err = map_auth_with(ErrorCode::Unauthenticated, proto_code, "refused");
            assert!(
                matches!(&err, Error::ApiKeyRejected { status: 401, code, .. } if code == rest_code),
                "{err:?}"
            );
            assert_eq!(err.auth_code(), Some(proto_code));
            assert!(!err.is_retryable(), "{rest_code} is not retryable");

            // The gateway's REST code reads as the same typed reason.
            let gateway = gateway_rejection_error(401, rest_code);
            assert_eq!(gateway.auth_code(), Some(proto_code), "{rest_code}");
            assert!(!gateway.is_retryable());
        }
        let skew = gateway_rejection_error(401, auth_codes::TIMESTAMP_SKEW);
        assert_eq!(skew.auth_code(), Some(AuthErrorCode::AUTH_TIMESTAMP_SKEW));
    }

    #[test]
    fn rest_auth_codes_read_as_auth_error_codes() {
        let read = auth_codes::from_rest_code;
        assert_eq!(
            read("SIGNATURE_INVALID"),
            Some(AuthErrorCode::AUTH_SIGNATURE_INVALID)
        );
        assert_eq!(
            read("AUTH_SESSION_KIND_NOT_ALLOWED"),
            Some(AuthErrorCode::AUTH_SESSION_KIND_NOT_ALLOWED)
        );
        assert_eq!(
            read("UNAUTHENTICATED"),
            Some(AuthErrorCode::AUTH_AUTHENTICATION_REQUIRED)
        );
        assert_eq!(read("UNSPECIFIED"), None);
        assert_eq!(read("SOME_FUTURE_REASON"), None);
        assert_eq!(read(""), None);

        let unauthenticated = gateway_rejection_error(401, "UNAUTHENTICATED");
        assert_eq!(
            unauthenticated.auth_code(),
            Some(AuthErrorCode::AUTH_AUTHENTICATION_REQUIRED)
        );
        // An auth reason newer than this SDK keeps its raw code.
        let detail = AuthErrorDetail {
            code: EnumValue::Unknown(99),
            ..Default::default()
        };
        let unknown = map_connect_error(ConnectError::unauthenticated("new reason").with_detail(
            ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail),
        ));
        assert_eq!(unknown.auth_code(), None);
        assert_eq!(unknown.auth_error_code(), Some("UNKNOWN_ERROR_CODE(99)"));
        // Errors without an auth reason have none.
        assert_eq!(Error::transport("down").auth_code(), None);
        assert_eq!(
            map_order(
                OrderErrorCode::ERROR_CODE_BAD_PRICE,
                ErrorCode::InvalidArgument
            )
            .auth_code(),
            None
        );
    }

    #[test]
    fn session_kind_not_allowed_is_one_typed_session_required_error() {
        let err = map_auth_with(
            ErrorCode::PermissionDenied,
            AuthErrorCode::AUTH_SESSION_KIND_NOT_ALLOWED,
            "interactive session required",
        );
        match &err {
            Error::SessionRequired { message, .. } => {
                assert_eq!(message, "interactive session required")
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(err.is_session_required());
        assert_eq!(
            err.auth_code(),
            Some(AuthErrorCode::AUTH_SESSION_KIND_NOT_ALLOWED)
        );
        assert_eq!(
            err.auth_error_code(),
            Some(auth_codes::SESSION_KIND_NOT_ALLOWED)
        );
        assert!(!err.is_retryable() && !err.mutation_outcome_unknown());
        assert!(!map_auth(AuthErrorCode::AUTH_INVALID_REQUEST, "bad").is_session_required());
    }

    #[test]
    fn withdraw_policy_refusal_message_reaches_the_caller() {
        let detail = WithdrawErrorDetail {
            code: EnumValue::Known(WithdrawErrorCode::PermissionDenied),
            ..Default::default()
        };
        let err = map_connect_error(
            ConnectError::permission_denied("api key policy does not allow READ_AUTO_WITHDRAW")
                .with_detail(ErrorDetail::from_message(
                    "chain.withdraw.v1.ErrorDetail",
                    &detail,
                )),
        );
        assert!(matches!(err, Error::Auth { .. }), "{err:?}");
        assert!(
            err.to_string()
                .contains("api key policy does not allow READ_AUTO_WITHDRAW"),
            "{err}"
        );
    }

    #[test]
    fn order_errors_carry_their_field_violations() {
        use crate::proto::orders::v1::FieldViolation;
        let detail = OrderErrorDetail {
            code: EnumValue::Known(OrderErrorCode::ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT),
            violations: vec![FieldViolation {
                field_path: "order.attached_risk.trailing_stop.limit_price_ticks".into(),
                rule_id: "buy_required".into(),
                message: "limit_price_ticks is required when the parent order sells".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = map_connect_error(
            ConnectError::new(ErrorCode::InvalidArgument, "trailing stop maximum required")
                .with_detail(ErrorDetail::from_message("orders.v1.ErrorDetail", &detail)),
        );
        assert_eq!(
            err.auth_error_code(),
            Some("ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT")
        );
        assert_eq!(
            err.violations(),
            [OrderFieldViolation {
                field_path: "order.attached_risk.trailing_stop.limit_price_ticks".into(),
                rule_id: "buy_required".into(),
                message: "limit_price_ticks is required when the parent order sells".into(),
            }]
        );
        assert!(Error::transport("down").violations().is_empty());
    }

    #[test]
    fn cancel_of_an_ended_order_is_already_terminal() {
        let ended = map_order(
            OrderErrorCode::ERROR_CODE_ORDER_ALREADY_TERMINAL,
            ErrorCode::FailedPrecondition,
        );
        assert!(ended.is_order_already_terminal());
        assert!(!ended.is_retryable() && !ended.mutation_outcome_unknown());
        let unknown = map_order(
            OrderErrorCode::ERROR_CODE_ORDER_UNKNOWN,
            ErrorCode::NotFound,
        );
        assert!(!unknown.is_order_already_terminal());
        assert_eq!(unknown.auth_error_code(), Some(order_codes::ORDER_UNKNOWN));
        // Each helper stays exact, and neither code is retryable: an ended
        // order may answer either one.
        assert!(unknown.is_order_unknown() && !ended.is_order_unknown());
        assert!(!unknown.is_retryable() && !unknown.mutation_outcome_unknown());
    }

    #[test]
    fn unavailable_keeps_nested_rate_limit_delay() {
        use crate::proto::polyester::ratelimit::v1::FailureReason;
        for code in [
            OrderErrorCode::ERROR_CODE_UNAVAILABLE,
            OrderErrorCode::ERROR_CODE_RATE_LIMIT_POLICY_UNAVAILABLE,
            OrderErrorCode::RateLimitExceeded,
        ] {
            let detail = OrderErrorDetail {
                code: code.into(),
                rate_limit: ProtoRateLimitDetail {
                    reason: FailureReason::AUTHORITY_UNAVAILABLE.into(),
                    retry_after_ms: Some(1250),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            };
            let mapped = map_connect_error(
                ConnectError::new(ErrorCode::Unavailable, "back off")
                    .with_detail(ErrorDetail::from_message("orders.v1.ErrorDetail", &detail)),
            );
            // The generic orders UNAVAILABLE can follow a write already sent
            // on: an unknown outcome before any backoff hint.
            if code == OrderErrorCode::ERROR_CODE_UNAVAILABLE {
                assert!(matches!(mapped, Error::Server { .. }), "{mapped:?}");
                assert!(!mapped.is_retryable() && mapped.mutation_outcome_unknown());
                continue;
            }
            assert!(
                matches!(
                    mapped,
                    Error::RateLimit {
                        retry_after: Some(1.25),
                        ..
                    }
                ),
                "{mapped:?}"
            );
            assert!(mapped.is_retryable());
            assert!(!mapped.mutation_outcome_unknown());
        }
    }

    #[test]
    fn unavailable_keeps_rate_limit_classification() {
        let details = [
            ErrorDetail::from_message(
                "orders.v1.ErrorDetail",
                &OrderErrorDetail {
                    code: OrderErrorCode::RateLimitExceeded.into(),
                    ..Default::default()
                },
            ),
            ErrorDetail::from_message(
                "chain.withdraw.v1.ErrorDetail",
                &WithdrawErrorDetail {
                    code: WithdrawErrorCode::RateLimitExceeded.into(),
                    ..Default::default()
                },
            ),
            ErrorDetail::from_message(
                "transfer.v1.ErrorDetail",
                &TransferErrorDetail {
                    code: TransferErrorCode::RateLimitExceeded.into(),
                    ..Default::default()
                },
            ),
        ];
        for detail in details {
            let mut headers = http::HeaderMap::new();
            headers.insert("retry-after", http::HeaderValue::from_static("2"));
            let mapped = map_connect_error(
                ConnectError::new(ErrorCode::Unavailable, "back off")
                    .with_headers(headers)
                    .with_detail(detail),
            );
            assert!(
                matches!(
                    mapped,
                    Error::RateLimit {
                        retry_after: Some(2.0),
                        ..
                    }
                ),
                "{mapped:?}"
            );
            assert!(mapped.is_retryable());
            assert!(!mapped.mutation_outcome_unknown());
        }
    }

    #[test]
    fn unavailable_outcome_unknown_stays_non_retryable() {
        for code in OrderErrorCode::values().iter().copied() {
            if !code.proto_name().ends_with("_OUTCOME_UNKNOWN") {
                continue;
            }
            let mapped = map_order(code, ErrorCode::Unavailable);
            assert!(matches!(mapped, Error::Api { .. }), "{mapped:?}");
            assert_eq!(mapped.auth_error_code(), Some(code.proto_name()));
            assert!(!mapped.is_retryable(), "{mapped:?}");
            assert!(mapped.mutation_outcome_unknown(), "{mapped:?}");
        }
    }

    #[test]
    fn account_repairing_is_retryable_and_changed_nothing() {
        let repairing = map_order(
            OrderErrorCode::ERROR_CODE_ACCOUNT_REPAIRING,
            ErrorCode::FailedPrecondition,
        );
        assert!(matches!(repairing, Error::Api { .. }), "{repairing:?}");
        assert_eq!(
            repairing.auth_error_code(),
            Some(order_codes::ACCOUNT_REPAIRING)
        );
        assert!(repairing.is_retryable(), "{repairing:?}");
        assert!(!repairing.mutation_outcome_unknown());

        // The order itself is being canceled; retrying the change cannot succeed.
        let order_repairing = map_order(
            OrderErrorCode::ERROR_CODE_ORDER_REPAIRING,
            ErrorCode::FailedPrecondition,
        );
        assert!(!order_repairing.is_retryable());
        assert!(!order_repairing.mutation_outcome_unknown());
    }

    #[test]
    fn auth_temporarily_unavailable_is_retryable_and_changed_nothing() {
        let mapped = map_auth(AuthErrorCode::AUTH_TEMPORARILY_UNAVAILABLE, "try again");
        assert_eq!(
            mapped.auth_error_code(),
            Some(auth_codes::TEMPORARILY_UNAVAILABLE)
        );
        assert!(mapped.is_retryable());
        assert!(!mapped.mutation_outcome_unknown());

        let other = map_auth(AuthErrorCode::AUTH_REVISION_CONFLICT, "resource changed");
        assert!(!other.is_retryable());
    }

    #[test]
    fn map_connect_error_surfaces_auth_internal_error() {
        let mapped = map_auth(AuthErrorCode::AUTH_INTERNAL_ERROR, "auth backend failed");
        assert_eq!(mapped.auth_error_code(), Some(auth_codes::INTERNAL_ERROR));
        match mapped {
            Error::Api { message, code, .. } => {
                assert_eq!(code, "AUTH_INTERNAL_ERROR");
                assert_eq!(message, "auth backend failed");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn map_connect_error_surfaces_stable_mfa_codes() {
        let cases = [
            (
                AuthErrorCode::AUTH_MFA_NOT_ENROLLED,
                auth_codes::MFA_NOT_ENROLLED,
                Error::is_mfa_enrollment_required as fn(&Error) -> bool,
            ),
            (
                AuthErrorCode::AUTH_STEP_UP_REQUIRED,
                auth_codes::STEP_UP_REQUIRED,
                Error::is_step_up_required,
            ),
            (
                AuthErrorCode::AUTH_MFA_ELEVATION_REQUIRED,
                auth_codes::MFA_ELEVATION_REQUIRED,
                Error::is_mfa_elevation_required,
            ),
            (
                AuthErrorCode::AUTH_MFA_LAST_FACTOR_REQUIRED,
                auth_codes::MFA_LAST_FACTOR_REQUIRED,
                Error::is_mfa_last_factor_required,
            ),
        ];
        for (proto_code, want, predicate) in cases {
            let mapped = map_auth(proto_code, "mfa control flow");
            assert_eq!(mapped.auth_error_code(), Some(want));
            assert!(predicate(&mapped));
            for (_, other_code, other_predicate) in cases {
                if other_code == want {
                    continue;
                }
                assert!(!other_predicate(&mapped));
            }
        }
    }

    #[test]
    fn map_connect_error_surfaces_withdraw_and_transfer_details() {
        let withdraw = crate::proto::chain::withdraw::v1::ErrorDetail {
            code: EnumValue::Known(WithdrawErrorCode::InsufficientFunds),
            ..Default::default()
        };
        match map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "insufficient").with_detail(
                ErrorDetail::from_message("chain.withdraw.v1.ErrorDetail", &withdraw),
            ),
        ) {
            Error::Api { code, .. } => assert_eq!(code, "ERROR_CODE_INSUFFICIENT_FUNDS"),
            other => panic!("unexpected withdraw error: {other:?}"),
        }

        let transfer = TransferErrorDetail {
            code: EnumValue::Known(TransferErrorCode::PermissionDenied),
            ..Default::default()
        };
        match map_connect_error(ConnectError::permission_denied("denied").with_detail(
            ErrorDetail::from_message("transfer.v1.ErrorDetail", &transfer),
        )) {
            Error::PermissionDenied { code, message, .. } => {
                assert_eq!(code, "ERROR_CODE_PERMISSION_DENIED");
                assert_eq!(message, "denied");
            }
            other => panic!("unexpected transfer error: {other:?}"),
        }

        let expired = OrderErrorDetail {
            code: EnumValue::Known(OrderErrorCode::CancelRequestExpired),
            ..Default::default()
        };
        match map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "expired")
                .with_detail(ErrorDetail::from_message("orders.v1.ErrorDetail", &expired)),
        ) {
            Error::Api { code, .. } => assert_eq!(code, "ERROR_CODE_CANCEL_REQUEST_EXPIRED"),
            other => panic!("unexpected expired error: {other:?}"),
        }
    }

    /// `ERROR_CODE_CELL_BOOK_FULL` (338), as read from the wire: answered
    /// `unavailable` it is a definite refusal to retry with backoff, as
    /// `PAIR_BACKLOGGED` is, never an unknown outcome or a future code; under
    /// another status it keeps its name.
    #[test]
    fn cell_book_full_reads_as_an_admission_refusal() {
        let detail = OrderErrorDetail {
            code: EnumValue::from(338),
            ..Default::default()
        };
        let error = ErrorDetail::from_message("orders.v1.ErrorDetail", &detail);
        assert!(!has_future_code(&error));
        let mapped = map_connect_error(
            ConnectError::new(ErrorCode::Unavailable, "book full").with_detail(error.clone()),
        );
        assert!(
            matches!(&mapped, Error::AdmissionUnavailable { code, .. }
                if code == order_codes::CELL_BOOK_FULL),
            "{mapped:?}"
        );
        assert!(mapped.is_retryable(), "{mapped:?}");
        assert!(!mapped.mutation_outcome_unknown(), "{mapped:?}");
        let mapped = map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "book full").with_detail(error),
        );
        assert_eq!(mapped.auth_error_code(), Some(order_codes::CELL_BOOK_FULL));
        assert_eq!(
            order_codes::from_status_code("CELL_BOOK_FULL").as_deref(),
            Some(order_codes::CELL_BOOK_FULL)
        );
        assert_eq!(
            crate::codecs::decode::order_reject_reason(EnumValue::from(338)).as_deref(),
            Some("cell_book_full")
        );
    }

    #[test]
    fn map_connect_error_keeps_unknown_error_codes() {
        let order = OrderErrorDetail {
            code: EnumValue::Unknown(999),
            ..Default::default()
        };
        match map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "new rule")
                .with_detail(ErrorDetail::from_message("orders.v1.ErrorDetail", &order)),
        ) {
            Error::Api { code, message, .. } => {
                assert_eq!(code, "UNKNOWN_ERROR_CODE(999)");
                assert!(message.ends_with("new rule"), "{message}");
            }
            other => panic!("unexpected order error: {other:?}"),
        }

        let transfer = TransferErrorDetail {
            code: EnumValue::Unknown(998),
            ..Default::default()
        };
        match map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "new rule").with_detail(
                ErrorDetail::from_message("transfer.v1.ErrorDetail", &transfer),
            ),
        ) {
            Error::Api { code, .. } => assert_eq!(code, "UNKNOWN_ERROR_CODE(998)"),
            other => panic!("unexpected transfer error: {other:?}"),
        }
    }

    #[test]
    fn map_connect_error_surfaces_auth_terms_not_accepted() {
        match map_auth(AuthErrorCode::AUTH_TERMS_NOT_ACCEPTED, "terms") {
            Error::Api { message, code, .. } => {
                assert_eq!(code, "AUTH_TERMS_NOT_ACCEPTED");
                assert_eq!(message, "terms");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn mfa_predicates_ignore_message_text() {
        assert!(!Error::auth("must enroll mfa").is_mfa_enrollment_required());
        assert!(
            !Error::Api {
                message: "step-up required".into(),
                code: "permission_denied".into(),
                metadata: Vec::new(),
                violations: Vec::new(),
                answer: None,
            }
            .is_step_up_required()
        );
        assert!(
            !Error::Api {
                message: "api key mfa".into(),
                code: "AUTH_API_KEY_MFA_REQUIRED".into(),
                metadata: Vec::new(),
                violations: Vec::new(),
                answer: None,
            }
            .is_mfa_enrollment_required()
        );
    }

    /// A path and body ID mismatch keeps its specific code on either service
    /// and is no retryable or credential refusal.
    #[test]
    fn path_body_id_mismatch_codes_stay_specific() {
        let order = map_order(
            OrderErrorCode::ERROR_CODE_PATH_BODY_ID_MISMATCH,
            ErrorCode::InvalidArgument,
        );
        match &order {
            Error::Api { code, .. } => assert_eq!(code, "ERROR_CODE_PATH_BODY_ID_MISMATCH"),
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(order.auth_code(), None);
        assert!(!order.is_retryable() && !order.mutation_outcome_unknown());

        let auth = map_auth_with(
            ErrorCode::InvalidArgument,
            AuthErrorCode::AUTH_PATH_BODY_ID_MISMATCH,
            "Path and Body ID Mismatch",
        );
        assert_eq!(
            auth.auth_code(),
            Some(AuthErrorCode::AUTH_PATH_BODY_ID_MISMATCH)
        );
        assert_eq!(auth.auth_error_code(), Some("AUTH_PATH_BODY_ID_MISMATCH"));
        assert!(!auth.is_retryable() && !auth.is_session_required());

        assert_eq!(
            auth_codes::from_rest_code("AUTH_PATH_BODY_ID_MISMATCH"),
            Some(AuthErrorCode::AUTH_PATH_BODY_ID_MISMATCH)
        );
        assert!(is_recognised_rest_code("PATH_BODY_ID_MISMATCH"));
        assert!(is_recognised_rest_code("AUTH_PATH_BODY_ID_MISMATCH"));
        assert!(!is_credential_refusal_code("AUTH_PATH_BODY_ID_MISMATCH"));
    }

    /// The e339360 auth codes read by their REST and contract names: a
    /// replayed WebSocket login, and the refusals of assistant-key setup.
    #[test]
    fn e339360_auth_codes_are_recognised() {
        assert_eq!(auth_codes::REPLAY_DETECTED, "AUTH_REPLAY_DETECTED");
        assert_eq!(
            auth_codes::from_rest_code("REPLAY_DETECTED"),
            Some(AuthErrorCode::AUTH_REPLAY_DETECTED)
        );
        for name in [
            "AUTH_ASSISTANT_KEY_ACTION_NOT_ALLOWED",
            "AUTH_ASSISTANT_KEY_DEADLINE_TOO_FAR",
            "AUTH_ASSISTANT_KEY_PROOF_INVALID",
            "AUTH_ASSISTANT_KEY_REGISTRATION_EXPIRED",
        ] {
            assert!(auth_codes::from_rest_code(name).is_some(), "{name}");
            assert!(is_recognised_rest_code(name), "{name}");
        }
        // A replayed signed request is a final credential refusal: the server
        // already saw that exact request, so the first may have applied.
        assert!(is_credential_refusal_code("REPLAY_DETECTED"));
        let replayed = map_connect_error(
            ConnectError::new(ErrorCode::Unauthenticated, "request replay detected").with_detail(
                ErrorDetail::from_message(
                    "auth.v1.AuthErrorDetail",
                    &AuthErrorDetail {
                        code: EnumValue::Known(AuthErrorCode::AUTH_REPLAY_DETECTED),
                        ..Default::default()
                    },
                ),
            ),
        );
        assert!(
            matches!(&replayed, Error::ApiKeyRejected { code, .. } if code == "REPLAY_DETECTED"),
            "{replayed:?}"
        );
        assert!(!replayed.is_retryable());
    }

    /// A withdrawal from a broker vault to a destination still in its 24-hour
    /// whitelist cool-down names when the destination can be paid; it is not
    /// a whitelist refusal and changed nothing. A refusal about one field
    /// names it, and a minimum below the floor carries the floor.
    #[test]
    fn withdraw_error_detail_fields_reach_the_caller() {
        use crate::proto::chain::withdraw::v1::ErrorDetail as WithdrawErrorDetail;
        use crate::proto::polyester::r#type::v1::U128;
        use buffa_types::google::protobuf::Timestamp;
        use std::time::{Duration as StdDuration, UNIX_EPOCH};

        let cooling = map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "cooling down").with_detail(
                ErrorDetail::from_message(
                    "chain.withdraw.v1.ErrorDetail",
                    &WithdrawErrorDetail {
                        code: WithdrawErrorCode::ERROR_CODE_EXTERNAL_DESTINATION_COOLING_DOWN
                            .into(),
                        payable_from: Timestamp {
                            seconds: 1_794_405_600,
                            nanos: 5,
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    },
                ),
            ),
        );
        assert!(
            matches!(&cooling, Error::Api { code, .. } if code == "ERROR_CODE_EXTERNAL_DESTINATION_COOLING_DOWN"),
            "{cooling:?}"
        );
        assert!(cooling.is_withdraw_destination_cooling_down());
        assert_eq!(
            cooling.withdraw_payable_from(),
            Some(UNIX_EPOCH + StdDuration::new(1_794_405_600, 5))
        );
        assert!(!cooling.is_retryable() && !cooling.mutation_outcome_unknown());

        // A balances export before the account history names where it starts.
        let history = map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "statement_history_unavailable")
                .with_detail(ErrorDetail::from_message(
                    "ledger.read.v1.ErrorDetail",
                    &LedgerErrorDetail {
                        code: crate::proto::ledger::read::v1::ErrorCode::ERROR_CODE_STATEMENT_HISTORY_UNAVAILABLE
                            .into(),
                        history_available_from: Timestamp {
                            seconds: 1_795_964_102,
                            nanos: 123_456_789,
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    },
                )),
        );
        assert!(history.is_statement_history_unavailable(), "{history:?}");
        assert_eq!(
            history.statement_history_available_from(),
            Some(UNIX_EPOCH + StdDuration::new(1_795_964_102, 123_456_789))
        );
        assert!(!history.is_retryable() && !history.mutation_outcome_unknown());
        let not_ready = map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "not ready").with_detail(
                ErrorDetail::from_message(
                    "ledger.read.v1.ErrorDetail",
                    &LedgerErrorDetail {
                        code: crate::proto::ledger::read::v1::ErrorCode::ERROR_CODE_STATEMENT_EXPORT_NOT_READY
                            .into(),
                        ..Default::default()
                    },
                ),
            ),
        );
        assert!(!not_ready.is_statement_history_unavailable());
        assert_eq!(not_ready.statement_history_available_from(), None);

        let floor = map_connect_error(
            ConnectError::new(ErrorCode::InvalidArgument, "below floor").with_detail(
                ErrorDetail::from_message(
                    "chain.withdraw.v1.ErrorDetail",
                    &WithdrawErrorDetail {
                        code: WithdrawErrorCode::ERROR_CODE_MIN_AMOUNT_BELOW_FLOOR.into(),
                        field_path: "destinations[0].min_amount_e18".into(),
                        min_floor_e18: U128 {
                            hi: 0,
                            lo: 2_500_000_000_000_000_000,
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    },
                ),
            ),
        );
        assert_eq!(
            floor.withdraw_field_path(),
            Some("destinations[0].min_amount_e18")
        );
        assert_eq!(floor.withdraw_min_floor_e18(), Some("2500000000000000000"));
        assert!(!floor.is_withdraw_destination_cooling_down());
        assert_eq!(floor.withdraw_payable_from(), None);

        let plain = map_connect_error(
            ConnectError::new(ErrorCode::FailedPrecondition, "insufficient").with_detail(
                ErrorDetail::from_message(
                    "chain.withdraw.v1.ErrorDetail",
                    &WithdrawErrorDetail {
                        code: WithdrawErrorCode::ERROR_CODE_INSUFFICIENT_FUNDS.into(),
                        ..Default::default()
                    },
                ),
            ),
        );
        assert_eq!(plain.withdraw_field_path(), None);
        assert_eq!(plain.withdraw_min_floor_e18(), None);
    }

    /// A destination that is a Quick Swap deposit address is a final refusal
    /// that keeps the auto-withdraw destination it names, under either status
    /// the service may answer it with.
    #[test]
    fn withdraw_swap_deposit_address_refusal_is_final() {
        use crate::proto::chain::withdraw::v1::ErrorDetail as WithdrawErrorDetail;

        for status in [ErrorCode::FailedPrecondition, ErrorCode::InvalidArgument] {
            let err = map_connect_error(
                ConnectError::new(status, "swap deposit address").with_detail(
                    ErrorDetail::from_message(
                        "chain.withdraw.v1.ErrorDetail",
                        &WithdrawErrorDetail {
                            code: WithdrawErrorCode::ERROR_CODE_DESTINATION_SWAP_DEPOSIT_ADDRESS
                                .into(),
                            field_path: "destinations[0]".into(),
                            ..Default::default()
                        },
                    ),
                ),
            );
            assert!(
                matches!(&err, Error::Api { code, .. } if code == withdraw_codes::DESTINATION_SWAP_DEPOSIT_ADDRESS),
                "{err:?}"
            );
            assert!(err.is_withdraw_destination_swap_deposit_address());
            assert_eq!(err.withdraw_field_path(), Some("destinations[0]"));
            assert!(!err.is_retryable() && !err.mutation_outcome_unknown());
            assert!(!err.is_withdraw_route_suspended());
        }

        let other = map_connect_error(
            ConnectError::new(ErrorCode::InvalidArgument, "invalid").with_detail(
                ErrorDetail::from_message(
                    "chain.withdraw.v1.ErrorDetail",
                    &WithdrawErrorDetail {
                        code: WithdrawErrorCode::ERROR_CODE_DESTINATION_INVALID.into(),
                        ..Default::default()
                    },
                ),
            ),
        );
        assert!(!other.is_withdraw_destination_swap_deposit_address());
    }

    /// Sun, 06 Dec 2026 15:10:00 GMT, the wall time the HTTP-date tests fix.
    #[cfg(feature = "test-util")]
    fn http_date_now() -> std::time::SystemTime {
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_796_569_800)
    }

    /// Each `Retry-After` header and the delay it asks for at
    /// [`http_date_now`]: delta-seconds, the three HTTP-date forms of RFC
    /// 9110, a date already reached (no wait, which is not no header), and
    /// values that are neither.
    #[cfg(feature = "test-util")]
    const RETRY_AFTER_CASES: [(Option<&str>, Option<f64>); 11] = [
        (Some("30"), Some(30.0)),
        (Some("Sun, 06 Dec 2026 15:11:30 GMT"), Some(90.0)),
        (Some(" Sun, 06 Dec 2026 15:11:30 GMT "), Some(90.0)),
        (Some("Sunday, 06-Dec-26 15:11:30 GMT"), Some(90.0)),
        (Some("Sun Dec  6 15:11:30 2026"), Some(90.0)),
        (Some("Sun, 06 Dec 2026 15:09:00 GMT"), Some(0.0)),
        (Some("Sun, 06 Dec 2026 15:10:00 GMT"), Some(0.0)),
        (None, None),
        (Some("soon"), None),
        (Some("Sun, 06 Dec 2026 15:11:30"), None),
        (Some("-5"), None),
    ];

    #[cfg(feature = "test-util")]
    fn retry_after_headers(value: Option<&str>) -> http::HeaderMap {
        let mut headers = http::HeaderMap::new();
        if let Some(value) = value {
            headers.insert("retry-after", http::HeaderValue::from_str(value).unwrap());
        }
        headers
    }

    /// A date is read after every clock-independent header: beside
    /// `Retry-After-Ms` or `grpc-retry-pushback-ms`, in the same map or the
    /// other one, the milliseconds win; a delta-seconds `Retry-After` still
    /// wins over both, and a date alone keeps its delay.
    #[cfg(feature = "test-util")]
    #[tokio::test]
    async fn retry_after_date_is_read_after_the_clock_independent_headers() {
        let date = "Sun, 06 Dec 2026 15:10:01 GMT";
        let with = |pairs: &[(&'static str, &str)]| {
            let mut headers = http::HeaderMap::new();
            for (name, value) in pairs {
                headers.insert(*name, http::HeaderValue::from_str(value).unwrap());
            }
            headers
        };
        crate::services::retry_clock::wall::scope(http_date_now(), async {
            let cases = [
                (
                    with(&[("retry-after", date), ("retry-after-ms", "1500")]),
                    Some(1.5),
                ),
                (
                    with(&[("retry-after", date), ("grpc-retry-pushback-ms", "2500")]),
                    Some(2.5),
                ),
                (
                    with(&[("retry-after", "3"), ("retry-after-ms", "1500")]),
                    Some(3.0),
                ),
                (
                    with(&[("retry-after", "soon"), ("retry-after-ms", "1500")]),
                    Some(1.5),
                ),
                (with(&[("retry-after", date)]), Some(1.0)),
            ];
            for (headers, want) in &cases {
                assert_eq!(
                    answer_from_headers(429, headers).retry_after,
                    *want,
                    "{headers:?}"
                );
            }
            // Over ConnectRPC, a date in the headers is read after
            // milliseconds in the trailers.
            let mapped = map_connect_error(
                ConnectError::new(ErrorCode::ResourceExhausted, "slow down")
                    .with_headers(with(&[("retry-after", date)]))
                    .with_trailers(with(&[("retry-after-ms", "1500")])),
            );
            assert_eq!(mapped.retry_after(), Some(1.5));
            for (headers, want) in cases {
                let mapped = map_connect_error(
                    ConnectError::new(ErrorCode::ResourceExhausted, "slow down")
                        .with_headers(headers),
                );
                assert_eq!(mapped.retry_after(), want, "{mapped:?}");
            }
        })
        .await;
    }

    /// A ConnectRPC error reads the wall clock once, for an HTTP-date
    /// `Retry-After`: its own delay and its answer's are the same delay, on a
    /// clock that moves on between two reads.
    #[cfg(feature = "test-util")]
    #[test]
    fn connect_error_reads_the_wall_clock_once_for_a_date() {
        let start = http_date_now();
        let step = std::time::Duration::from_secs(1);
        for in_trailers in [false, true] {
            let mut headers = http::HeaderMap::new();
            headers.insert(
                crate::transport::ANSWER_STATUS_HEADER,
                http::HeaderValue::from_static("429"),
            );
            let date = retry_after_headers(Some("Sun, 06 Dec 2026 15:11:30 GMT"));
            let mut err = ConnectError::new(ErrorCode::ResourceExhausted, "slow down");
            if in_trailers {
                err = err.with_headers(headers).with_trailers(date);
            } else {
                headers.extend(date);
                err = err.with_headers(headers);
            }
            let (mapped, next) =
                crate::services::retry_clock::ticking::with(start, step, || map_connect_error(err));
            assert!(matches!(mapped, Error::RateLimit { .. }), "{mapped:?}");
            assert_eq!(mapped.retry_after(), Some(90.0), "trailers: {in_trailers}");
            assert_eq!(
                mapped.answer().map(|answer| answer.retry_after),
                Some(Some(90.0)),
                "trailers: {in_trailers}"
            );
            assert_eq!(next, start + step, "one read, trailers: {in_trailers}");
        }
    }

    /// An HTTP answer read outside ConnectRPC (realtime token, WebSocket
    /// upgrade, JSON-RPC) reads both forms of `Retry-After`.
    #[cfg(feature = "test-util")]
    #[tokio::test]
    async fn http_answer_reads_retry_after_in_both_forms() {
        crate::services::retry_clock::wall::scope(http_date_now(), async {
            for (value, want) in RETRY_AFTER_CASES {
                let answer = answer_from_headers(503, &retry_after_headers(value));
                assert_eq!(answer.retry_after, want, "{value:?}");
            }
        })
        .await;
    }

    /// A ConnectRPC error reads both forms of `Retry-After`, in its headers
    /// or its trailers, for its own delay and its answer's.
    #[cfg(feature = "test-util")]
    #[tokio::test]
    async fn connect_error_reads_retry_after_in_both_forms() {
        crate::services::retry_clock::wall::scope(http_date_now(), async {
            for (value, want) in RETRY_AFTER_CASES {
                for in_trailers in [false, true] {
                    let mut headers = http::HeaderMap::new();
                    headers.insert(
                        crate::transport::ANSWER_STATUS_HEADER,
                        http::HeaderValue::from_static("429"),
                    );
                    let mut err = ConnectError::new(ErrorCode::ResourceExhausted, "slow down");
                    if in_trailers {
                        err = err
                            .with_headers(headers)
                            .with_trailers(retry_after_headers(value));
                    } else {
                        headers.extend(retry_after_headers(value));
                        err = err.with_headers(headers);
                    }
                    let mapped = map_connect_error(err);
                    let case = format!("{value:?}, trailers: {in_trailers}");
                    assert!(
                        matches!(mapped, Error::RateLimit { .. }),
                        "{case}: {mapped:?}"
                    );
                    assert_eq!(mapped.retry_after(), want, "{case}");
                    assert_eq!(
                        mapped.answer().map(|answer| answer.retry_after),
                        Some(want),
                        "{case}"
                    );
                }
            }
        })
        .await;
    }
}
