//! A reply that carries a typed contract code is a definite server decision,
//! read from the ConnectRPC detail of every published service.

use super::*;
use buffa::EnumValue;

/// A detail of `type_name` whose field 1 (its code) is 999999, a number this
/// SDK's enums don't name.
fn unknown_number(type_name: &str) -> ErrorDetail {
    ErrorDetail {
        type_url: type_name.to_owned(),
        value: Some(STANDARD_NO_PAD.encode([0x08, 0xBF, 0x84, 0x3D])),
        debug: None,
    }
}

/// The error a ConnectRPC answer of `status` carrying `detail` maps to, with
/// the HTTP status the answer has, as the transport records it.
fn map(status: ErrorCode, detail: ErrorDetail) -> Error {
    let mut err = ConnectError::new(status, "refused").with_detail(detail);
    let mut headers = http::HeaderMap::new();
    headers.insert(
        crate::transport::ANSWER_STATUS_HEADER,
        http::HeaderValue::from(err.http_status().as_u16()),
    );
    err.set_response_headers(headers);
    map_connect_error(err)
}

fn code_of(err: &Error) -> Option<&str> {
    match err {
        Error::Api { code, .. }
        | Error::AdmissionUnavailable { code, .. }
        | Error::PermissionDenied { code, .. } => Some(code),
        Error::Server { code, .. } | Error::RateLimit { code, .. } => code.as_deref(),
        _ => None,
    }
}

fn orders(code: &str) -> ErrorDetail {
    let detail = OrderErrorDetail {
        code: OrderErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("orders.v1.ErrorDetail", &detail)
}

fn withdraw(code: &str) -> ErrorDetail {
    let detail = WithdrawErrorDetail {
        code: WithdrawErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("chain.withdraw.v1.ErrorDetail", &detail)
}

fn transfer(code: &str) -> ErrorDetail {
    let detail = TransferErrorDetail {
        code: TransferErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("transfer.v1.ErrorDetail", &detail)
}

fn ledger(code: &str) -> ErrorDetail {
    let detail = LedgerErrorDetail {
        code: LedgerErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("ledger.read.v1.ErrorDetail", &detail)
}

fn alerts(code: &str) -> ErrorDetail {
    let detail = AlertErrorDetail {
        code: AlertErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("alerts.v1.ErrorDetail", &detail)
}

fn claims(code: &str) -> ErrorDetail {
    let detail = ClaimErrorDetail {
        code: ClaimErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("claims.v1.ErrorDetail", &detail)
}

fn ai(code: &str) -> ErrorDetail {
    use crate::proto::ai::v1::{ErrorCode, ErrorDetail as Detail};
    let detail = Detail {
        code: ErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("ai.v1.ErrorDetail", &detail)
}

fn strategies(code: &str) -> ErrorDetail {
    use crate::proto::strategies::v1::{ErrorCode, ErrorDetail as Detail};
    let detail = Detail {
        code: ErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("strategies.v1.ErrorDetail", &detail)
}

fn swap(code: &str) -> ErrorDetail {
    use crate::proto::swap::v1::{ErrorCode, ErrorDetail as Detail};
    let detail = Detail {
        code: ErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("swap.v1.ErrorDetail", &detail)
}

fn notifications(code: &str) -> ErrorDetail {
    use crate::proto::notifications::v1::{ErrorCode, ErrorDetail as Detail};
    let detail = Detail {
        code: ErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("notifications.v1.ErrorDetail", &detail)
}

fn market_overview(code: &str) -> ErrorDetail {
    use crate::proto::marketoverview::v1::{ErrorCode, ErrorDetail as Detail};
    let detail = Detail {
        code: ErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("marketoverview.v1.ErrorDetail", &detail)
}

fn profile(code: &str) -> ErrorDetail {
    use crate::proto::auth::v1::{ProfileErrorCode, ProfileErrorDetail};
    let detail = ProfileErrorDetail {
        code: ProfileErrorCode::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    ErrorDetail::from_message("auth.v1.ProfileErrorDetail", &detail)
}

/// The generic codes a service still answers after it may already have
/// forwarded a write: per service, an unknown outcome that is not retryable,
/// at any ConnectRPC status. The same names from other services are not.
#[test]
fn generic_outcome_unknown_codes_are_named_per_service() {
    let cases = [
        ("orders UNAVAILABLE", orders("ERROR_CODE_UNAVAILABLE")),
        ("orders UPSTREAM_ERROR", orders("ERROR_CODE_UPSTREAM_ERROR")),
        (
            "withdraw SERVICE_UNAVAILABLE",
            withdraw("ERROR_CODE_SERVICE_UNAVAILABLE"),
        ),
        (
            "transfer SERVICE_UNAVAILABLE",
            transfer("ERROR_CODE_SERVICE_UNAVAILABLE"),
        ),
        ("swap SERVICE_UNAVAILABLE", swap("SERVICE_UNAVAILABLE")),
        ("ai SERVICE_UNAVAILABLE", ai("SERVICE_UNAVAILABLE")),
        (
            "strategies SERVICE_UNAVAILABLE",
            strategies("SERVICE_UNAVAILABLE"),
        ),
    ];
    for (case, detail) in cases {
        let expected = typed_detail_code(&detail).expect(case);
        for status in [ErrorCode::Unavailable, ErrorCode::Internal] {
            let err = map(status, detail.clone());
            assert!(
                matches!(err, Error::Server { .. }),
                "{case}/{status:?}: {err:?}"
            );
            assert_eq!(code_of(&err), Some(expected.as_str()), "{case}/{status:?}");
            assert!(err.mutation_outcome_unknown(), "{case}/{status:?}: {err:?}");
            assert!(!err.is_retryable(), "{case}/{status:?}: {err:?}");
        }
    }
}

/// A typed code whose own contract status is unavailable, answered as
/// `unavailable`, is definite and retryable: the status says try again
/// later, the code that nothing was done.
#[test]
fn typed_unavailable_codes_are_definite_and_retryable() {
    let mut cases = vec![
        (
            "ERROR_CODE_QUICKSWAP_BROKER_FEE_TERMS_UNAVAILABLE",
            orders("ERROR_CODE_QUICKSWAP_BROKER_FEE_TERMS_UNAVAILABLE"),
        ),
        (
            "ERROR_CODE_QUICKSWAP_BROKER_ACCOUNT_UNAVAILABLE",
            orders("ERROR_CODE_QUICKSWAP_BROKER_ACCOUNT_UNAVAILABLE"),
        ),
        (
            "ERROR_CODE_PAIR_BACKLOGGED",
            orders("ERROR_CODE_PAIR_BACKLOGGED"),
        ),
    ];
    for code in [
        "ERROR_CODE_ACCOUNT_SHARD_UNAVAILABLE",
        "ERROR_CODE_CAPITAL_VIEW_UNAVAILABLE",
        "ERROR_CODE_DESTINATION_VALIDATION_UNAVAILABLE",
        "ERROR_CODE_FEE_UNAVAILABLE",
        "ERROR_CODE_STEP_UP_UNAVAILABLE",
        "ERROR_CODE_SUPPLY_UNAVAILABLE",
    ] {
        cases.push((code, withdraw(code)));
    }
    for code in [
        "ERROR_CODE_ACCOUNT_SHARD_UNAVAILABLE",
        "ERROR_CODE_CAPITAL_VIEW_UNAVAILABLE",
        "ERROR_CODE_STEP_UP_UNAVAILABLE",
    ] {
        cases.push((code, transfer(code)));
    }
    cases.extend([
        (
            "ERROR_CODE_WALLET_RESOLUTION_UNAVAILABLE",
            ledger("ERROR_CODE_WALLET_RESOLUTION_UNAVAILABLE"),
        ),
        (
            "ERROR_CODE_UPSTREAM_ERROR",
            ledger("ERROR_CODE_UPSTREAM_ERROR"),
        ),
        ("PRICE_UNAVAILABLE", alerts("PRICE_UNAVAILABLE")),
    ]);
    for (code, detail) in cases {
        let case = format!("{}/{code}", detail.type_url);
        let err = map(ErrorCode::Unavailable, detail);
        assert_eq!(code_of(&err), Some(code), "{case}: {err:?}");
        assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
        assert!(err.is_retryable(), "{case}: {err:?}");
    }
}

/// A typed auth code answered as `unavailable` stays the definite
/// `Error::Api` it was, with its auth reason; only
/// `AUTH_TEMPORARILY_UNAVAILABLE` is retryable.
#[test]
fn typed_auth_code_under_unavailable_keeps_its_reason() {
    let detail = AuthErrorDetail {
        code: EnumValue::Known(AuthErrorCode::AUTH_STEP_UP_PROOF_UNAVAILABLE),
        ..Default::default()
    };
    let err = map(
        ErrorCode::Unavailable,
        ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail),
    );
    assert_eq!(
        err.auth_code(),
        Some(AuthErrorCode::AUTH_STEP_UP_PROOF_UNAVAILABLE),
        "{err:?}"
    );
    assert!(matches!(err, Error::Api { .. }), "{err:?}");
    assert!(!err.mutation_outcome_unknown(), "{err:?}");
    assert!(!err.is_retryable(), "{err:?}");
}

/// Two typed codes answered as `unavailable` stay final: a write that was
/// applied (a claim kept until payouts resume) and a trading route that is
/// not configured.
#[test]
fn applied_and_misconfigured_unavailable_codes_are_final() {
    for (code, detail) in [
        (
            "ERROR_CODE_CLAIM_PAYOUT_UNAVAILABLE",
            claims("ERROR_CODE_CLAIM_PAYOUT_UNAVAILABLE"),
        ),
        (
            "ERROR_CODE_ACCOUNT_ROUTING_INVALID",
            orders("ERROR_CODE_ACCOUNT_ROUTING_INVALID"),
        ),
    ] {
        let err = map(ErrorCode::Unavailable, detail);
        assert!(
            matches!(&err, Error::Api { code: found, .. } if found == code),
            "{code}: {err:?}"
        );
        assert!(!err.mutation_outcome_unknown(), "{code}: {err:?}");
        assert!(!err.is_retryable(), "{code}: {err:?}");
    }
}

/// Every published service's `ErrorDetail` names its code, so a refusal
/// such as a revision or idempotency conflict is a typed API error.
#[test]
fn every_published_error_detail_names_its_code() {
    for (code, detail) in [
        ("IDEMPOTENCY_CONFLICT", ai("IDEMPOTENCY_CONFLICT")),
        (
            "DRAFT_REVISION_CONFLICT",
            strategies("DRAFT_REVISION_CONFLICT"),
        ),
        ("IDEMPOTENCY_CONFLICT", swap("IDEMPOTENCY_CONFLICT")),
        (
            "NOTIFICATION_NOT_FOUND",
            notifications("NOTIFICATION_NOT_FOUND"),
        ),
        (
            "ERROR_CODE_NOT_FOUND",
            market_overview("ERROR_CODE_NOT_FOUND"),
        ),
        ("PROFILE_FIELD_TOO_LONG", profile("PROFILE_FIELD_TOO_LONG")),
    ] {
        for status in [
            ErrorCode::Aborted,
            ErrorCode::FailedPrecondition,
            ErrorCode::AlreadyExists,
        ] {
            let case = format!("{code}/{status:?}");
            let err = map(status, detail.clone());
            assert!(
                matches!(&err, Error::Api { code: found, .. } if found == code),
                "{case}: {err:?}"
            );
            assert_eq!(typed_detail_code(&detail).as_deref(), Some(code), "{case}");
            assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
        }
    }
}

/// A code number this SDK can't name, answered as `aborted`, is a definite
/// refusal to read again and decide, never an unknown outcome.
#[test]
fn unknown_code_number_under_aborted_is_definite() {
    for detail_type in [
        "orders.v1.ErrorDetail",
        "strategies.v1.ErrorDetail",
        "ai.v1.ErrorDetail",
        "swap.v1.ErrorDetail",
        "notifications.v1.ErrorDetail",
        "marketoverview.v1.ErrorDetail",
        "auth.v1.ProfileErrorDetail",
    ] {
        let err = map(ErrorCode::Aborted, unknown_number(detail_type));
        assert!(
            matches!(&err, Error::Api { code, .. } if code == "UNKNOWN_ERROR_CODE(999999)"),
            "{detail_type}: {err:?}"
        );
        assert!(!err.mutation_outcome_unknown(), "{detail_type}: {err:?}");
        assert!(!err.is_retryable(), "{detail_type}: {err:?}");
    }
}

/// A code this SDK can't name, answered as `unavailable` or `internal`,
/// proves nothing: it could be a write that may have applied, such as a
/// withdrawal's precise outcome-unknown code newer than this SDK.
#[test]
fn unknown_code_number_under_unavailable_or_internal_stays_unknown() {
    for detail_type in [
        "orders.v1.ErrorDetail",
        "chain.withdraw.v1.ErrorDetail",
        "transfer.v1.ErrorDetail",
        "ledger.read.v1.ErrorDetail",
        "alerts.v1.ErrorDetail",
        "claims.v1.ErrorDetail",
        "strategies.v1.ErrorDetail",
        "swap.v1.ErrorDetail",
        "ai.v1.ErrorDetail",
        "notifications.v1.ErrorDetail",
        "marketoverview.v1.ErrorDetail",
    ] {
        for status in [ErrorCode::Unavailable, ErrorCode::Internal] {
            let case = format!("{detail_type}/{status:?}");
            let err = map(status, unknown_number(detail_type));
            assert!(matches!(err, Error::Server { .. }), "{case}: {err:?}");
            assert!(err.to_string().contains("999999"), "{case}: {err}");
            assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
        }
    }
}

/// The claims service's "Retry the request." and "Please try again later."
/// refusals are definite and retryable.
#[test]
fn claims_retry_refusals_are_definite_and_retryable() {
    for (status, code) in [
        (ErrorCode::Aborted, "ERROR_CODE_CONFLICT"),
        (
            ErrorCode::FailedPrecondition,
            "ERROR_CODE_CLAIM_TEMPORARILY_UNAVAILABLE",
        ),
        (
            ErrorCode::Unavailable,
            "ERROR_CODE_CLAIM_TEMPORARILY_UNAVAILABLE",
        ),
    ] {
        let case = format!("{code}/{status:?}");
        let err = map(status, claims(code));
        assert_eq!(code_of(&err), Some(code), "{case}: {err:?}");
        assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
        assert!(err.is_retryable(), "{case}: {err:?}");
    }
}

/// A code this SDK names, answered with a status that is not its own, keeps
/// the reading it had: answered as `unavailable`, an unknown outcome that
/// keeps its code. So do the codes of the services whose details are newly
/// read, answered as `unavailable` or `internal`.
#[test]
fn recognised_code_off_its_own_status_keeps_its_reading() {
    let mut cases = vec![
        (ErrorCode::Unavailable, orders("ERROR_CODE_NOT_FOUND")),
        (
            ErrorCode::Unavailable,
            orders("ERROR_CODE_TRIGGER_NOT_FOUND"),
        ),
        (ErrorCode::Unavailable, withdraw("ERROR_CODE_CONFLICT")),
        (
            ErrorCode::Unavailable,
            withdraw("ERROR_CODE_FAILED_PRECONDITION"),
        ),
        (
            ErrorCode::Unavailable,
            transfer("ERROR_CODE_IDEMPOTENCY_CONFLICT"),
        ),
        (ErrorCode::Unavailable, transfer("ERROR_CODE_NOT_FOUND")),
        (ErrorCode::Unavailable, ledger("ERROR_CODE_NOT_FOUND")),
        (
            ErrorCode::Unavailable,
            claims("ERROR_CODE_SERVICE_UNAVAILABLE"),
        ),
        (
            ErrorCode::Unavailable,
            claims("ERROR_CODE_FAILED_PRECONDITION"),
        ),
        (ErrorCode::Unavailable, notifications("SERVICE_UNAVAILABLE")),
        (
            ErrorCode::Unavailable,
            market_overview("ERROR_CODE_NOT_FOUND"),
        ),
    ];
    for status in [
        ErrorCode::Unavailable,
        ErrorCode::Internal,
        ErrorCode::Unknown,
    ] {
        cases.push((status, strategies("DRAFT_REVISION_CONFLICT")));
        cases.push((status, ai("RUN_NOT_FOUND")));
        cases.push((status, swap("SWAP_NOT_FOUND")));
        cases.push((status, profile("PROFILE_FIELD_TOO_LONG")));
    }
    for (status, detail) in cases {
        let code = typed_detail_code(&detail).expect("a code");
        let case = format!("{code}/{status:?}");
        let err = map(status, detail);
        assert!(matches!(err, Error::Server { .. }), "{case}: {err:?}");
        assert_eq!(code_of(&err), Some(code.as_str()), "{case}");
        assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
        assert!(!err.is_retryable(), "{case}: {err:?}");
    }
}

/// "The request failed because of an unexpected server error": the server
/// can't say whether a write applied, so `ERROR_CODE_INTERNAL_ERROR` is an
/// unknown outcome under every status, and keeps the variant it had. The
/// authentication service's `AUTH_INTERNAL_ERROR` keeps its own reading.
#[test]
fn internal_error_is_unknown_under_every_status() {
    for status in [
        ErrorCode::Internal,
        ErrorCode::Aborted,
        ErrorCode::FailedPrecondition,
        ErrorCode::InvalidArgument,
        ErrorCode::Unavailable,
    ] {
        for (case, err) in [
            ("orders", map(status, orders("ERROR_CODE_INTERNAL_ERROR"))),
            (
                "withdraw",
                map(status, withdraw("ERROR_CODE_INTERNAL_ERROR")),
            ),
            (
                "transfer",
                map(status, transfer("ERROR_CODE_INTERNAL_ERROR")),
            ),
            ("claims", map(status, claims("ERROR_CODE_INTERNAL_ERROR"))),
        ] {
            let case = format!("{case}/{status:?}");
            assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
        }
    }
    let detail = AuthErrorDetail {
        code: EnumValue::Known(AuthErrorCode::AUTH_INTERNAL_ERROR),
        ..Default::default()
    };
    let err = map(
        ErrorCode::Internal,
        ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail),
    );
    assert!(matches!(err, Error::Api { .. }), "{err:?}");
    assert_eq!(err.auth_code(), Some(AuthErrorCode::AUTH_INTERNAL_ERROR));
    assert!(!err.mutation_outcome_unknown(), "{err:?}");
}

/// The alert service can answer `SERVICE_UNAVAILABLE` after its write
/// committed, so it leaves a mutation's outcome unknown under every status,
/// its own `unavailable` included, and is not retryable. `PRICE_UNAVAILABLE`
/// is decided before any write: a refusal to retry.
#[test]
fn alerts_service_unavailable_is_unknown_under_every_status() {
    for status in [
        ErrorCode::Unavailable,
        ErrorCode::Internal,
        ErrorCode::FailedPrecondition,
    ] {
        let err = map(status, alerts("SERVICE_UNAVAILABLE"));
        assert!(matches!(err, Error::Server { .. }), "{status:?}: {err:?}");
        assert!(err.mutation_outcome_unknown(), "{status:?}: {err:?}");
        assert!(!err.is_retryable(), "{status:?}: {err:?}");
    }
    let err = map(ErrorCode::Unavailable, alerts("PRICE_UNAVAILABLE"));
    assert!(
        !err.mutation_outcome_unknown() && err.is_retryable(),
        "{err:?}"
    );
}

/// The generic codes are an unknown outcome before any other reading: a
/// backoff hint (nested in the orders detail, or as its own detail), and a
/// permission, authentication or not-implemented status, never make them a
/// retryable rate limit or a definite refusal.
#[test]
fn generic_code_reads_before_every_shortcut() {
    use crate::proto::polyester::ratelimit::v1::RateLimitDetail as Backoff;
    let backoff = || Backoff {
        retry_after_ms: Some(1250),
        ..Default::default()
    };
    let hinted = |code: &str| {
        let detail = OrderErrorDetail {
            code: OrderErrorCode::from_proto_name(code).expect(code).into(),
            rate_limit: Some(backoff()).into(),
            ..Default::default()
        };
        ErrorDetail::from_message("orders.v1.ErrorDetail", &detail)
    };
    let backoff_detail =
        || ErrorDetail::from_message("polyester.ratelimit.v1.RateLimitDetail", &backoff());
    let with_backoff = |status: ErrorCode, detail: ErrorDetail| {
        let mut err = ConnectError::new(status, "refused")
            .with_detail(backoff_detail())
            .with_detail(detail);
        let mut headers = http::HeaderMap::new();
        headers.insert(
            crate::transport::ANSWER_STATUS_HEADER,
            http::HeaderValue::from(err.http_status().as_u16()),
        );
        err.set_response_headers(headers);
        map_connect_error(err)
    };
    let mut cases = Vec::new();
    for status in [
        ErrorCode::Unavailable,
        ErrorCode::ResourceExhausted,
        ErrorCode::Internal,
        ErrorCode::PermissionDenied,
        ErrorCode::Unauthenticated,
        ErrorCode::Unimplemented,
        ErrorCode::FailedPrecondition,
    ] {
        for code in [
            "ERROR_CODE_UNAVAILABLE",
            "ERROR_CODE_UPSTREAM_ERROR",
            "ERROR_CODE_INTERNAL_ERROR",
        ] {
            cases.push((
                format!("hinted {code}/{status:?}"),
                map(status, hinted(code)),
            ));
            cases.push((
                format!("backoff + {code}/{status:?}"),
                with_backoff(status, orders(code)),
            ));
        }
        for (name, detail) in [
            (
                "withdraw SERVICE_UNAVAILABLE",
                withdraw("ERROR_CODE_SERVICE_UNAVAILABLE"),
            ),
            (
                "transfer SERVICE_UNAVAILABLE",
                transfer("ERROR_CODE_SERVICE_UNAVAILABLE"),
            ),
            (
                "withdraw INTERNAL_ERROR",
                withdraw("ERROR_CODE_INTERNAL_ERROR"),
            ),
            (
                "transfer INTERNAL_ERROR",
                transfer("ERROR_CODE_INTERNAL_ERROR"),
            ),
            ("claims INTERNAL_ERROR", claims("ERROR_CODE_INTERNAL_ERROR")),
            ("swap SERVICE_UNAVAILABLE", swap("SERVICE_UNAVAILABLE")),
            (
                "strategies SERVICE_UNAVAILABLE",
                strategies("SERVICE_UNAVAILABLE"),
            ),
        ] {
            cases.push((format!("{name}/{status:?}"), map(status, detail.clone())));
            cases.push((
                format!("backoff + {name}/{status:?}"),
                with_backoff(status, detail),
            ));
        }
    }
    for (case, err) in cases {
        assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
        assert!(!err.is_retryable(), "{case}: {err:?}");
    }
}

/// The claims service's `ERROR_CODE_CONFLICT` ("Retry the request.") is
/// retryable only as the contract answers it, `aborted`: not as
/// `already_exists`, though both are HTTP 409.
#[test]
fn claims_conflict_is_retryable_only_as_aborted() {
    for (status, retryable) in [
        (ErrorCode::Aborted, true),
        (ErrorCode::AlreadyExists, false),
        (ErrorCode::FailedPrecondition, false),
        (ErrorCode::InvalidArgument, false),
    ] {
        let err = map(status, claims("ERROR_CODE_CONFLICT"));
        assert!(!err.mutation_outcome_unknown(), "{status:?}: {err:?}");
        assert_eq!(err.is_retryable(), retryable, "{status:?}: {err:?}");
    }
}

/// A code this SDK names, answered as `aborted` (HTTP 409), is a definite
/// refusal that is not retryable, whichever service answers (a code number
/// this SDK can't name included), unless the contract says to retry
/// it: a rate refusal or backoff hint, an orders `ACCOUNT_REPAIRING` or
/// `REQUEST_DEADLINE_EXCEEDED`, an internal transfer `DUST_BUSY`, the alert
/// service's `PRICE_UNAVAILABLE`, and the claims service's `CONFLICT` and
/// `CLAIM_TEMPORARILY_UNAVAILABLE`. The alert service failing proves nothing.
#[test]
fn aborted_typed_code_reads_as_the_contract_says() {
    use crate::proto::polyester::ratelimit::v1::RateLimitDetail as Backoff;
    let hinted = |code: &str| {
        let detail = OrderErrorDetail {
            code: OrderErrorCode::from_proto_name(code).expect(code).into(),
            rate_limit: Some(Backoff {
                retry_after_ms: Some(1250),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        ErrorDetail::from_message("orders.v1.ErrorDetail", &detail)
    };
    // (case, detail, unknown, retryable)
    let cases = [
        (
            "orders RATE_LIMIT_EXCEEDED",
            orders("ERROR_CODE_RATE_LIMIT_EXCEEDED"),
            false,
            true,
        ),
        (
            "orders SYSTEM_RATE_LIMITED",
            orders("ERROR_CODE_SYSTEM_RATE_LIMITED"),
            false,
            true,
        ),
        (
            "orders OVERLOADED",
            orders("ERROR_CODE_OVERLOADED"),
            false,
            true,
        ),
        (
            "orders NOT_FOUND hinted",
            hinted("ERROR_CODE_NOT_FOUND"),
            false,
            true,
        ),
        (
            "orders ACCOUNT_REPAIRING",
            orders("ERROR_CODE_ACCOUNT_REPAIRING"),
            false,
            true,
        ),
        (
            "orders REQUEST_DEADLINE_EXCEEDED",
            orders("ERROR_CODE_REQUEST_DEADLINE_EXCEEDED"),
            false,
            true,
        ),
        (
            "orders REQUEST_TIMESTAMP_AHEAD",
            orders("ERROR_CODE_REQUEST_TIMESTAMP_AHEAD"),
            false,
            true,
        ),
        (
            "orders PAIR_BACKLOGGED",
            orders("ERROR_CODE_PAIR_BACKLOGGED"),
            false,
            false,
        ),
        (
            "orders NOT_FOUND",
            orders("ERROR_CODE_NOT_FOUND"),
            false,
            false,
        ),
        (
            "withdraw RATE_LIMIT_EXCEEDED",
            withdraw("ERROR_CODE_RATE_LIMIT_EXCEEDED"),
            false,
            true,
        ),
        (
            "withdraw CONFLICT",
            withdraw("ERROR_CODE_CONFLICT"),
            false,
            false,
        ),
        (
            "transfer RATE_LIMIT_EXCEEDED",
            transfer("ERROR_CODE_RATE_LIMIT_EXCEEDED"),
            false,
            true,
        ),
        (
            "withdraw REQUEST_DEADLINE_EXCEEDED",
            withdraw("ERROR_CODE_REQUEST_DEADLINE_EXCEEDED"),
            false,
            true,
        ),
        (
            "transfer REQUEST_DEADLINE_EXCEEDED",
            transfer("ERROR_CODE_REQUEST_DEADLINE_EXCEEDED"),
            false,
            true,
        ),
        (
            "transfer DUST_BUSY",
            transfer("ERROR_CODE_DUST_BUSY"),
            false,
            true,
        ),
        (
            "transfer IDEMPOTENCY_CONFLICT",
            transfer("ERROR_CODE_IDEMPOTENCY_CONFLICT"),
            false,
            false,
        ),
        (
            "alerts PRICE_UNAVAILABLE",
            alerts("PRICE_UNAVAILABLE"),
            false,
            true,
        ),
        (
            "alerts SERVICE_UNAVAILABLE",
            alerts("SERVICE_UNAVAILABLE"),
            true,
            false,
        ),
        (
            "alerts REVISION_CONFLICT",
            alerts("REVISION_CONFLICT"),
            false,
            false,
        ),
        (
            "claims RATE_LIMIT_EXCEEDED",
            claims("ERROR_CODE_RATE_LIMIT_EXCEEDED"),
            false,
            true,
        ),
        (
            "claims CLAIM_TEMPORARILY_UNAVAILABLE",
            claims("ERROR_CODE_CLAIM_TEMPORARILY_UNAVAILABLE"),
            false,
            true,
        ),
        (
            "claims CONFLICT",
            claims("ERROR_CODE_CONFLICT"),
            false,
            true,
        ),
        (
            "strategies DRAFT_REVISION_CONFLICT",
            strategies("DRAFT_REVISION_CONFLICT"),
            false,
            false,
        ),
        (
            "ai IDEMPOTENCY_CONFLICT",
            ai("IDEMPOTENCY_CONFLICT"),
            false,
            false,
        ),
        (
            "swap IDEMPOTENCY_CONFLICT",
            swap("IDEMPOTENCY_CONFLICT"),
            false,
            false,
        ),
        (
            "notifications NOTIFICATION_NOT_FOUND",
            notifications("NOTIFICATION_NOT_FOUND"),
            false,
            false,
        ),
        (
            "market overview NOT_FOUND",
            market_overview("ERROR_CODE_NOT_FOUND"),
            false,
            false,
        ),
        (
            "profile PROFILE_FIELD_TOO_LONG",
            profile("PROFILE_FIELD_TOO_LONG"),
            false,
            false,
        ),
        (
            "strategies unknown number",
            unknown_number("strategies.v1.ErrorDetail"),
            false,
            false,
        ),
        (
            "orders unknown number",
            unknown_number("orders.v1.ErrorDetail"),
            false,
            false,
        ),
    ];
    for (case, detail, unknown, retryable) in cases {
        let err = map(ErrorCode::Aborted, detail);
        assert_eq!(err.mutation_outcome_unknown(), unknown, "{case}: {err:?}");
        assert_eq!(err.is_retryable(), retryable, "{case}: {err:?}");
    }
}

/// Market overview and swap codes answered as `unavailable` prove nothing:
/// neither service is one whose own unavailable codes read as a refusal.
#[test]
fn market_overview_and_swap_unavailable_codes_stay_unknown() {
    for detail in [
        market_overview("ERROR_CODE_UNAVAILABLE"),
        market_overview("ERROR_CODE_UPSTREAM_ERROR"),
        swap("QUOTE_UNAVAILABLE"),
    ] {
        let err = map(ErrorCode::Unavailable, detail);
        assert!(matches!(err, Error::Server { .. }), "{err:?}");
        assert!(
            err.mutation_outcome_unknown() && !err.is_retryable(),
            "{err:?}"
        );
    }
}
