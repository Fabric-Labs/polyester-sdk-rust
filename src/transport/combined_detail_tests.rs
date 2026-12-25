//! An answer with several typed details is read by all of them together: the
//! outcome is unknown when any leaves it unknown, another service's included;
//! else it is a final refusal when any is one; else it may be sent again. Their
//! order, the HTTP status and the message never change that.

use super::*;
use crate::errors::map_connect_error;

const CREATE_ORDER: &str = "/orders.v1.OrdersService/CreateOrder";
const CANCEL_ORDER: &str = "/orders.v1.OrdersService/CancelOrder";
const MODIFY_ORDER: &str = "/orders.v1.OrdersService/ModifyOrder";
const BATCH_CREATE: &str = "/orders.v1.OrdersService/BatchCreateOrders";
const CREATE_TRIGGER: &str = "/triggers.v1.TriggersService/CreateTrigger";
const WITHDRAW: &str = "/chain.withdraw.v1.WithdrawService/CreateTradingWithdraw";
const TRANSFER: &str = "/transfer.v1.InternalTransferService/CreateInternalTransfer";
const BATCH_TRANSFER: &str = "/transfer.v1.InternalTransferService/BatchCreateInternalTransfers";
const SWAP: &str = "/swap.v1.SwapService/CreateSwap";
const SUPPLY: &str = "/lending.v1.LendingService/Supply";
const ORDER_WRITES: [&str; 4] = [CREATE_ORDER, CANCEL_ORDER, MODIFY_ORDER, CREATE_TRIGGER];

const REST_STATUSES: [u16; 12] = [400, 401, 403, 404, 409, 422, 429, 500, 501, 502, 503, 504];
const CONNECT_CODES: [ErrorCode; 16] = [
    ErrorCode::Canceled,
    ErrorCode::Unknown,
    ErrorCode::InvalidArgument,
    ErrorCode::DeadlineExceeded,
    ErrorCode::NotFound,
    ErrorCode::AlreadyExists,
    ErrorCode::PermissionDenied,
    ErrorCode::ResourceExhausted,
    ErrorCode::FailedPrecondition,
    ErrorCode::Aborted,
    ErrorCode::OutOfRange,
    ErrorCode::Unimplemented,
    ErrorCode::Internal,
    ErrorCode::Unavailable,
    ErrorCode::DataLoss,
    ErrorCode::Unauthenticated,
];

macro_rules! service_detail {
    ($name:ident, $package:ident $(:: $rest:ident)*, $type_name:literal) => {
        fn $name(code: &str) -> ErrorDetail {
            use crate::proto::$package$(::$rest)*::{ErrorCode as Code, ErrorDetail as Detail};
            use buffa::Enumeration as _;
            let known = Code::from_proto_name(code)
                .or_else(|| Code::from_proto_name(&format!("ERROR_CODE_{code}")))
                .expect(code);
            ErrorDetail::from_message(
                $type_name,
                &Detail {
                    code: known.into(),
                    ..Default::default()
                },
            )
        }
    };
}
service_detail!(orders, orders::v1, "orders.v1.ErrorDetail");
service_detail!(
    withdraw,
    chain::withdraw::v1,
    "chain.withdraw.v1.ErrorDetail"
);
service_detail!(transfer, transfer::v1, "transfer.v1.ErrorDetail");
service_detail!(ledger, ledger::read::v1, "ledger.read.v1.ErrorDetail");
service_detail!(swap, swap::v1, "swap.v1.ErrorDetail");
service_detail!(lending, lending::v1, "lending.v1.ErrorDetail");
service_detail!(market_data, marketdata::v1, "marketdata.v1.ErrorDetail");

fn limiter(reason: crate::proto::polyester::ratelimit::v1::FailureReason) -> ErrorDetail {
    ErrorDetail::from_message(
        "polyester.ratelimit.v1.RateLimitDetail",
        &crate::proto::polyester::ratelimit::v1::RateLimitDetail {
            reason: reason.into(),
            retry_after_ms: Some(1500),
            ..Default::default()
        },
    )
}

fn quota() -> ErrorDetail {
    limiter(crate::proto::polyester::ratelimit::v1::FailureReason::QUOTA_EXCEEDED)
}

fn undecided() -> ErrorDetail {
    limiter(crate::proto::polyester::ratelimit::v1::FailureReason::AUTHORITY_UNAVAILABLE)
}

fn auth(code: crate::proto::auth::v1::AuthErrorCode) -> ErrorDetail {
    ErrorDetail::from_message(
        "auth.v1.AuthErrorDetail",
        &crate::proto::auth::v1::AuthErrorDetail {
            code: code.into(),
            ..Default::default()
        },
    )
}

/// The ConnectRPC answer `connect` with `message` and `details` to a call of
/// `path` at `status`, read as the client reads it: by the transport, then,
/// where it leaves the answer, by connectrpc's decoder, then by the mapping.
fn answer(
    path: &str,
    status: u16,
    connect: ErrorCode,
    message: &str,
    details: &[&ErrorDetail],
) -> Error {
    let listed: Vec<_> = details
        .iter()
        .map(|d| serde_json::json!({"type": d.type_url, "value": d.value}))
        .collect();
    let body = serde_json::json!({"code": connect.as_str(), "message": message, "details": listed})
        .to_string();
    let status = StatusCode::from_u16(status).expect("status");
    let mut err = classify_failed_response(status, BodyType::ConnectJson, body.as_bytes(), path)
        .unwrap_or_else(|| {
            let mut err = ConnectError::new(connect, message);
            err.details = details.iter().map(|d| (*d).clone()).collect();
            err
        });
    let mut headers = http::HeaderMap::new();
    headers.insert(
        ANSWER_STATUS_HEADER,
        http::HeaderValue::from(status.as_u16()),
    );
    headers.insert(
        ANSWER_PATH_HEADER,
        http::HeaderValue::from_str(path).expect("path"),
    );
    err.set_response_headers(headers);
    map_connect_error(err).for_procedure(path)
}

/// The REST problem `code` with `details` as the answer to a call of `path` at
/// `status`, read as the client reads it, the same in either order of the
/// details and under either content type.
fn problem(path: &str, status: u16, code: &str, details: &[&ErrorDetail]) -> Error {
    let mut listed: Vec<_> = details
        .iter()
        .map(|d| serde_json::json!({"type": d.type_url, "value": d.value}))
        .collect();
    let mut seen: Vec<Error> = Vec::new();
    for _ in 0..2 {
        listed.reverse();
        let body = serde_json::json!({
            "code": code, "status": status, "detail": "d", "details": listed,
        })
        .to_string();
        for body_type in [BodyType::Json, BodyType::ConnectJson] {
            let mut err = classify_failed_response(
                StatusCode::from_u16(status).expect("status"),
                body_type,
                body.as_bytes(),
                path,
            )
            .expect("the transport reads a problem");
            let mut headers = http::HeaderMap::new();
            headers.insert(ANSWER_STATUS_HEADER, http::HeaderValue::from(status));
            headers.insert(
                ANSWER_PATH_HEADER,
                http::HeaderValue::from_str(path).expect("path"),
            );
            err.set_response_headers(headers);
            seen.push(map_connect_error(err).for_procedure(path));
        }
    }
    for err in &seen {
        assert_eq!(
            format!("{err:?}"),
            format!("{:?}", seen[0]),
            "{path} {status} {code}"
        );
    }
    seen.swap_remove(0)
}

/// `answer` at the status ConnectRPC answers `connect` with, with `details` in
/// both orders, which must read the same.
fn both_orders(path: &str, connect: ErrorCode, one: &ErrorDetail, other: &ErrorDetail) -> Error {
    let status = ConnectError::new(connect, "").http_status().as_u16();
    let forward = answer(path, status, connect, "refused", &[one, other]);
    let back = answer(path, status, connect, "refused", &[other, one]);
    assert_eq!(
        format!("{forward:?}"),
        format!("{back:?}"),
        "{path} {connect:?}: the order of the details changed the error"
    );
    forward
}

fn code_of(err: &Error) -> Option<&str> {
    match err {
        Error::Api { code, .. } | Error::AdmissionUnavailable { code, .. } => Some(code),
        Error::Server { code, .. } | Error::GatewayTimeout { code, .. } => code.as_deref(),
        _ => None,
    }
}

fn assert_unknown(case: &str, err: &Error) {
    assert!(
        err.mutation_outcome_unknown() && !err.is_retryable(),
        "{case}: {err:?}"
    );
    // The helpers that name a refusal, and what to do next, say nothing.
    assert!(!err.is_idempotency_key_abandoned(), "{case}: {err:?}");
    assert!(!err.is_request_deadline_exceeded(), "{case}: {err:?}");
}

/// An order's own deadline beside a withdrawal's, at the HTTP 504 that only a
/// withdrawal's or transfer's own detail stands at.
#[test]
fn a_foreign_deadline_never_makes_an_order_retryable_at_504() {
    let own = orders("REQUEST_DEADLINE_EXCEEDED");
    let foreign = withdraw("REQUEST_DEADLINE_EXCEEDED");
    for path in ORDER_WRITES {
        for connect in [ErrorCode::DeadlineExceeded, ErrorCode::Unavailable] {
            for details in [vec![&own, &foreign], vec![&foreign, &own], vec![&foreign]] {
                let err = answer(path, 504, connect, "late", &details);
                assert_unknown(&format!("{path} {connect:?}"), &err);
                assert_eq!(
                    code_of(&err),
                    Some("ERROR_CODE_REQUEST_DEADLINE_EXCEEDED"),
                    "{path}: {err:?}"
                );
            }
        }
    }
}

/// "Nothing moved, use a new key" stands only when nothing beside it says
/// otherwise, on a single transfer and a batch.
#[test]
fn an_abandoned_transfer_key_beside_a_foreign_deadline_is_unknown() {
    let abandoned = transfer("IDEMPOTENCY_KEY_ABANDONED");
    let foreign = withdraw("REQUEST_DEADLINE_EXCEEDED");
    for path in [TRANSFER, BATCH_TRANSFER] {
        for connect in CONNECT_CODES {
            let case = format!("{path} {connect:?}");
            assert_unknown(&case, &both_orders(path, connect, &abandoned, &foreign));
        }
        let err = answer(path, 400, ErrorCode::FailedPrecondition, "m", &[&abandoned]);
        assert!(err.is_idempotency_key_abandoned(), "{path}: {err:?}");
    }
}

/// A retryable refusal of the called service beside another service's detail,
/// or beside a rate limiter that could not decide.
#[test]
fn a_retryable_detail_is_not_retryable_beside_an_unknown_one() {
    let late_swap = swap("REQUEST_DEADLINE_EXCEEDED");
    for (path, own) in [
        (CREATE_ORDER, orders("PAIR_BACKLOGGED")),
        (CREATE_TRIGGER, orders("PAIR_BACKLOGGED")),
        (WITHDRAW, withdraw("REQUEST_DEADLINE_EXCEEDED")),
        (TRANSFER, transfer("REQUEST_DEADLINE_EXCEEDED")),
    ] {
        for beside in [&late_swap, &undecided()] {
            for connect in CONNECT_CODES {
                let case = format!("{path} {connect:?} beside {}", beside.type_url);
                assert_unknown(&case, &both_orders(path, connect, &own, beside));
            }
        }
    }
}

/// A quota refusal beside another service's detail is a contradictory answer:
/// it reads the safe way, as an unknown outcome. Alone, or beside the called
/// service's own rate refusal, the quota refusal is retryable.
#[test]
fn a_quota_refusal_beside_a_foreign_detail_is_unknown() {
    for path in [CREATE_ORDER, CREATE_TRIGGER, WITHDRAW, TRANSFER] {
        for foreign in [ledger("NOT_FOUND"), market_data("UNAVAILABLE")] {
            let err = both_orders(path, ErrorCode::ResourceExhausted, &quota(), &foreign);
            assert_unknown(path, &err);
        }
        let err = answer(path, 429, ErrorCode::ResourceExhausted, "m", &[&quota()]);
        assert!(err.is_retryable(), "{path}: {err:?}");
    }
    let err = both_orders(
        CREATE_ORDER,
        ErrorCode::ResourceExhausted,
        &quota(),
        &orders("RATE_LIMIT_EXCEEDED"),
    );
    assert!(
        err.is_retryable() && err.retry_after() == Some(1.5),
        "{err:?}"
    );
}

/// A typed detail keeps its code at every status, an HTTP 504 included: from
/// another service, and from the called one.
#[test]
fn a_typed_detail_keeps_its_code_at_504() {
    let late_swap = swap("REQUEST_DEADLINE_EXCEEDED");
    for path in [CREATE_ORDER, CREATE_TRIGGER, WITHDRAW, TRANSFER, SWAP] {
        for connect in CONNECT_CODES {
            for status in [504, ConnectError::new(connect, "").http_status().as_u16()] {
                let err = answer(path, status, connect, "late", &[&late_swap]);
                let case = format!("{path} {connect:?} {status}");
                assert_unknown(&case, &err);
                assert_eq!(
                    code_of(&err),
                    Some("REQUEST_DEADLINE_EXCEEDED"),
                    "{case}: {err:?}"
                );
            }
        }
    }
    let err = answer(
        CREATE_ORDER,
        504,
        ErrorCode::DeadlineExceeded,
        "late",
        &[&orders("INSUFFICIENT_FUNDS")],
    );
    assert_unknown("own", &err);
    assert_eq!(code_of(&err), Some("ERROR_CODE_INSUFFICIENT_FUNDS"));
}

/// A withdrawal or transfer whose attempt alone was refused is sent again with
/// the same key, under every ConnectRPC code, `unavailable` (HTTP 503) included.
#[test]
fn an_own_late_attempt_is_retryable_under_every_status() {
    for (path, late) in [
        (WITHDRAW, withdraw("REQUEST_DEADLINE_EXCEEDED")),
        (TRANSFER, transfer("REQUEST_DEADLINE_EXCEEDED")),
    ] {
        for connect in CONNECT_CODES {
            for status in [504, ConnectError::new(connect, "").http_status().as_u16()] {
                let err = answer(path, status, connect, "late", &[&late]);
                let case = format!("{path} {connect:?} {status}: {err:?}");
                assert!(err.is_retryable(), "{case}");
                assert!(!err.mutation_outcome_unknown(), "{case}");
                assert!(err.is_request_deadline_exceeded(), "{case}");
            }
        }
    }
}

/// At a 504 a detail that stands under every status stands only when all do:
/// the 504 leaves the outcome of any other one unknown.
#[test]
fn a_504_leaves_a_detail_that_does_not_stand_unknown() {
    for (path, stands, other) in [
        (
            WITHDRAW,
            withdraw("REQUEST_DEADLINE_EXCEEDED"),
            withdraw("INSUFFICIENT_FUNDS"),
        ),
        (
            CREATE_ORDER,
            orders("ORDER_SEQUENCE_EXHAUSTED"),
            orders("INSUFFICIENT_FUNDS"),
        ),
        (CREATE_ORDER, orders("ORDER_SEQUENCE_EXHAUSTED"), quota()),
        (
            CREATE_ORDER,
            orders("ORDER_SEQUENCE_EXHAUSTED"),
            ledger("NOT_FOUND"),
        ),
    ] {
        for details in [[&stands, &other], [&other, &stands]] {
            let err = answer(path, 504, ErrorCode::DeadlineExceeded, "late", &details);
            assert!(
                err.mutation_outcome_unknown() && !err.is_retryable(),
                "{path}: {err:?}"
            );
        }
    }
}

/// Neither a status nor a message makes a refusal, or a retry, of an answer
/// that carries another service's detail, decodable or not, or an own final one.
#[test]
fn no_status_or_message_overrides_a_detail() {
    let newer = ErrorDetail {
        type_url: "newer.v1.ErrorDetail".into(),
        value: Some("CAU".into()),
        debug: None,
    };
    for foreign in [
        ledger("NOT_FOUND"),
        swap("REQUEST_DEADLINE_EXCEEDED"),
        newer,
    ] {
        for connect in CONNECT_CODES {
            for status in [400, 401, 403, 404, 409, 429, 500, 501, 503, 504] {
                for message in ["refused", "TIMESTAMP_SKEW", "PAIR_BACKLOGGED"] {
                    let err = answer(CREATE_ORDER, status, connect, message, &[&foreign]);
                    let case = format!("{} {connect:?} {status} {message}", foreign.type_url);
                    assert_unknown(&case, &err);
                }
            }
        }
    }
    let err = answer(
        CREATE_ORDER,
        400,
        ErrorCode::FailedPrecondition,
        "TIMESTAMP_SKEW",
        &[&orders("INSUFFICIENT_FUNDS")],
    );
    assert!(
        !err.is_retryable() && !err.mutation_outcome_unknown(),
        "{err:?}"
    );
}

/// Lending's `OUTCOME_UNKNOWN` says what it is, under every status.
#[test]
fn lendings_unknown_outcome_is_unknown_under_every_status() {
    for connect in CONNECT_CODES {
        let status = ConnectError::new(connect, "").http_status().as_u16();
        let err = answer(SUPPLY, status, connect, "m", &[&lending("OUTCOME_UNKNOWN")]);
        assert_unknown(&format!("{connect:?}"), &err);
        assert_eq!(code_of(&err), Some("OUTCOME_UNKNOWN"), "{err:?}");
    }
}

/// Beside a detail that says nothing, a refusal stands, a retry does not, and
/// an unknown outcome stays one.
#[test]
fn a_detail_without_a_code_never_supports_a_retry() {
    let empty = |type_url: &str| ErrorDetail {
        type_url: type_url.into(),
        value: Some(String::new()),
        debug: None,
    };
    let own = empty("orders.v1.ErrorDetail");
    let backlogged = orders("PAIR_BACKLOGGED");
    let refused = orders("INSUFFICIENT_FUNDS");
    let err = both_orders(CREATE_ORDER, ErrorCode::Unavailable, &backlogged, &own);
    assert_unknown("retry", &err);
    assert_eq!(code_of(&err), Some("ERROR_CODE_PAIR_BACKLOGGED"));
    let err = both_orders(CREATE_ORDER, ErrorCode::FailedPrecondition, &refused, &own);
    assert!(!err.mutation_outcome_unknown(), "{err:?}");
    let foreign = empty("ledger.read.v1.ErrorDetail");
    let err = both_orders(
        CREATE_ORDER,
        ErrorCode::FailedPrecondition,
        &refused,
        &foreign,
    );
    assert_unknown("foreign", &err);
}

/// A detail of a type this SDK reads whose bytes are not one was sent to say
/// something: it leaves the outcome unknown, alone or beside any other detail,
/// at every status.
#[test]
fn an_undecodable_detail_leaves_the_outcome_unknown() {
    // A field key with no value after it.
    let truncated = |type_url: &str| ErrorDetail {
        type_url: type_url.into(),
        value: Some("CA".into()),
        debug: None,
    };
    for type_url in [
        "ledger.read.v1.ErrorDetail",
        "orders.v1.ErrorDetail",
        "swap.v1.ErrorDetail",
        "auth.v1.AuthErrorDetail",
        "polyester.ratelimit.v1.RateLimitDetail",
        "polyester.api.v1.RequestErrorDetail",
    ] {
        let broken = truncated(type_url);
        for own in [
            orders("PAIR_BACKLOGGED"),
            orders("INSUFFICIENT_FUNDS"),
            orders("ORDER_SEQUENCE_EXHAUSTED"),
        ] {
            for connect in CONNECT_CODES {
                let case = format!("{type_url} {connect:?}");
                assert_unknown(&case, &both_orders(CREATE_ORDER, connect, &own, &broken));
                let err = answer(CREATE_ORDER, 504, connect, "m", &[&own, &broken]);
                assert_unknown(&format!("{case} 504"), &err);
            }
        }
        for connect in CONNECT_CODES {
            let status = ConnectError::new(connect, "").http_status().as_u16();
            let err = answer(CREATE_ORDER, status, connect, "m", &[&broken]);
            assert_unknown(&format!("{type_url} {connect:?} alone"), &err);
        }
    }
}

/// Another service's detail without a code leaves the outcome unknown as one with
/// a code does, alone or beside any other detail. The called service's own keeps
/// its reading: with a nested backoff, a retryable rate refusal.
#[test]
fn a_foreign_detail_without_a_code_leaves_the_outcome_unknown() {
    let blank = |type_url: &str| ErrorDetail {
        type_url: type_url.into(),
        value: Some(String::new()),
        debug: None,
    };
    for type_url in [
        "ledger.read.v1.ErrorDetail",
        "chain.withdraw.v1.ErrorDetail",
        "transfer.v1.ErrorDetail",
        "swap.v1.ErrorDetail",
        "marketdata.v1.ErrorDetail",
        "auth.v1.ProfileErrorDetail",
    ] {
        let foreign = blank(type_url);
        for connect in CONNECT_CODES {
            let case = format!("{type_url} {connect:?}");
            for status in [504, ConnectError::new(connect, "").http_status().as_u16()] {
                let err = answer(CREATE_ORDER, status, connect, "m", &[&foreign]);
                assert_unknown(&format!("{case} {status} alone"), &err);
            }
            for own in [
                orders("PAIR_BACKLOGGED"),
                orders("INSUFFICIENT_FUNDS"),
                orders("ORDER_SEQUENCE_EXHAUSTED"),
                quota(),
            ] {
                assert_unknown(&case, &both_orders(CREATE_ORDER, connect, &own, &foreign));
            }
        }
    }
    let hinted = ErrorDetail::from_message(
        "orders.v1.ErrorDetail",
        &crate::proto::orders::v1::ErrorDetail {
            rate_limit: crate::proto::polyester::ratelimit::v1::RateLimitDetail {
                retry_after_ms: Some(1500),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        },
    );
    let err = answer(
        CREATE_ORDER,
        429,
        ErrorCode::ResourceExhausted,
        "m",
        &[&hinted],
    );
    assert!(
        err.is_retryable() && err.retry_after() == Some(1.5),
        "{err:?}"
    );
    let own = blank("orders.v1.ErrorDetail");
    let err = answer(
        CREATE_ORDER,
        400,
        ErrorCode::FailedPrecondition,
        "m",
        &[&own],
    );
    assert!(!err.mutation_outcome_unknown(), "{err:?}");
}

/// A whole batch create or batch cancel answered as backlogged may be in effect
/// in part, whatever status carries it, over ConnectRPC and REST. To a single
/// order the same code is no unknown outcome of its own.
#[test]
fn a_backlogged_batch_is_unknown_under_every_status() {
    const BATCH_CANCEL: &str = "/orders.v1.OrdersService/BatchCancelOrders";
    for code in ["PAIR_BACKLOGGED", "CELL_BACKLOGGED", "SHARD_BACKLOGGED"] {
        let want = format!("ERROR_CODE_{code}");
        for path in [BATCH_CREATE, BATCH_CANCEL] {
            for connect in CONNECT_CODES {
                for status in [504, ConnectError::new(connect, "").http_status().as_u16()] {
                    let err = answer(path, status, connect, "m", &[&orders(code)]);
                    let case = format!("{path} {code} {connect:?} {status}");
                    assert_unknown(&case, &err);
                    assert_eq!(code_of(&err), Some(want.as_str()), "{case}: {err:?}");
                }
            }
            for status in [400, 401, 403, 404, 409, 422, 429, 500, 501, 502, 503, 504] {
                let body =
                    serde_json::json!({"code": code, "status": status, "detail": "d"}).to_string();
                let err = map_connect_error(
                    classify_failed_response(
                        StatusCode::from_u16(status).expect("status"),
                        BodyType::Json,
                        body.as_bytes(),
                        path,
                    )
                    .expect("a problem is classified"),
                )
                .for_procedure(path);
                assert_unknown(&format!("rest {path} {code} {status}"), &err);
            }
        }
        for connect in [ErrorCode::Unavailable, ErrorCode::Unimplemented] {
            let status = ConnectError::new(connect, "").http_status().as_u16();
            let err = answer(CREATE_ORDER, status, connect, "m", &[&orders(code)]);
            assert!(!err.mutation_outcome_unknown(), "{connect:?}: {err:?}");
        }
    }
}

/// A REST problem's code counts as one more detail: beside another service's
/// detail, an undecided rate limiter or bytes that do not decode, the outcome is
/// unknown under every status, whatever the problem says.
#[test]
fn a_rest_problem_is_read_together_with_its_details() {
    let undecodable = ErrorDetail {
        type_url: "orders.v1.ErrorDetail".into(),
        value: Some("CA".into()),
        debug: None,
    };
    let blank = ErrorDetail {
        type_url: "ledger.read.v1.ErrorDetail".into(),
        value: Some(String::new()),
        debug: None,
    };
    let foreign = [
        ledger("NOT_FOUND"),
        market_data("UNAVAILABLE"),
        swap("REQUEST_DEADLINE_EXCEEDED"),
        blank,
        undecodable,
        undecided(),
    ];
    for (path, codes) in [
        (
            CREATE_ORDER,
            [
                "RATE_LIMIT_EXCEEDED",
                "PAIR_BACKLOGGED",
                "INSUFFICIENT_FUNDS",
                "ORDER_SEQUENCE_EXHAUSTED",
                "API_KEY_NOT_ACCEPTED",
            ],
        ),
        (
            TRANSFER,
            [
                "RATE_LIMIT_EXCEEDED",
                "REQUEST_DEADLINE_EXCEEDED",
                "IDEMPOTENCY_KEY_ABANDONED",
                "INSUFFICIENT_FUNDS",
                "TIMESTAMP_SKEW",
            ],
        ),
    ] {
        for status in REST_STATUSES {
            for detail in &foreign {
                for code in codes {
                    let err = problem(path, status, code, &[detail]);
                    let case = format!("{path} {status} {code:?} {}", detail.type_url);
                    assert_unknown(&case, &err);
                    let own = [detail, &quota()];
                    assert_unknown(&case, &problem(path, status, code, &own));
                }
            }
        }
    }
    let limited = "RATE_LIMIT_EXCEEDED";
    assert!(problem(CREATE_ORDER, 429, limited, &[]).is_retryable());
    assert!(problem(CREATE_ORDER, 429, limited, &[&quota()]).is_retryable());
    // A detail of the called service that refuses for good takes the retry back.
    let refused = orders("INSUFFICIENT_FUNDS");
    let err = problem(CREATE_ORDER, 429, limited, &[&refused]);
    assert!(
        !err.is_retryable() && !err.mutation_outcome_unknown(),
        "{err:?}"
    );
    // A final order code beside a detail that repeats it stands at a 504 too.
    let exhausted = orders("ORDER_SEQUENCE_EXHAUSTED");
    let named = "ORDER_SEQUENCE_EXHAUSTED";
    for status in REST_STATUSES {
        let err = problem(CREATE_ORDER, status, named, &[&exhausted]);
        assert!(
            !err.is_retryable() && !err.mutation_outcome_unknown(),
            "{status}: {err:?}"
        );
    }
}

/// Of several codes that each leave the outcome unknown, the error names the
/// called procedure's own, else another explicit one of the called service, else
/// the lowest, in either order, at an HTTP 504 as under any other status, over
/// ConnectRPC and REST: an orders `*_OUTCOME_UNKNOWN` never wins by coming first.
#[test]
fn the_called_procedures_unknown_code_is_named_then_the_lowest() {
    let created = orders("ORDER_CREATE_OUTCOME_UNKNOWN");
    let canceled = orders("ORDER_CANCEL_OUTCOME_UNKNOWN");
    let modified = orders("ORDER_MODIFY_OUTCOME_UNKNOWN");
    let trigger_created = orders("TRIGGER_CREATE_OUTCOME_UNKNOWN");
    let controlled = orders("TRIGGER_CONTROL_OUTCOME_UNKNOWN");
    let refused = orders("INSUFFICIENT_FUNDS");
    let claim = ErrorDetail::from_message(
        "claims.v1.ErrorDetail",
        &crate::proto::claims::v1::ErrorDetail {
            code: crate::proto::claims::v1::ErrorCode::ERROR_CODE_CLAIM_OUTCOME_UNKNOWN.into(),
            ..Default::default()
        },
    );
    let unresolved = withdraw("WITHDRAWAL_UNRESOLVED");
    let conflict = transfer("FUNDS_LOCK_CONFLICT");
    const PAUSE_TRIGGER: &str = "/triggers.v1.TriggersService/PauseTrigger";
    let mut wrong = Vec::new();
    for (path, one, other, want) in [
        (WITHDRAW, &unresolved, &created, "WITHDRAWAL_UNRESOLVED"),
        (WITHDRAW, &unresolved, &claim, "WITHDRAWAL_UNRESOLVED"),
        (TRANSFER, &conflict, &created, "FUNDS_LOCK_CONFLICT"),
        (BATCH_TRANSFER, &conflict, &created, "FUNDS_LOCK_CONFLICT"),
        (
            CREATE_ORDER,
            &created,
            &canceled,
            "ORDER_CREATE_OUTCOME_UNKNOWN",
        ),
        (
            BATCH_CREATE,
            &created,
            &canceled,
            "ORDER_CREATE_OUTCOME_UNKNOWN",
        ),
        (
            CANCEL_ORDER,
            &created,
            &canceled,
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
        ),
        (
            MODIFY_ORDER,
            &canceled,
            &modified,
            "ORDER_MODIFY_OUTCOME_UNKNOWN",
        ),
        // Neither is the procedure's own: the lowest.
        (
            MODIFY_ORDER,
            &created,
            &canceled,
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
        ),
        (
            CREATE_TRIGGER,
            &trigger_created,
            &controlled,
            "TRIGGER_CREATE_OUTCOME_UNKNOWN",
        ),
        (
            PAUSE_TRIGGER,
            &trigger_created,
            &controlled,
            "TRIGGER_CONTROL_OUTCOME_UNKNOWN",
        ),
        (
            CREATE_ORDER,
            &created,
            &claim,
            "ORDER_CREATE_OUTCOME_UNKNOWN",
        ),
        (
            CREATE_ORDER,
            &refused,
            &created,
            "ORDER_CREATE_OUTCOME_UNKNOWN",
        ),
    ] {
        let want = format!("ERROR_CODE_{want}");
        for details in [[one, other], [other, one]] {
            let mut read = Vec::new();
            for (status, connect) in [
                (504, ErrorCode::DeadlineExceeded),
                (504, ErrorCode::Unavailable),
                (503, ErrorCode::Unavailable),
                (400, ErrorCode::FailedPrecondition),
            ] {
                let err = answer(path, status, connect, "m", &details);
                read.push((format!("{connect:?} {status}"), err));
            }
            // A problem code that leaves no outcome unknown by itself: one that
            // does, such as a withdrawal's SERVICE_UNAVAILABLE, is named first.
            let err = problem(path, 504, "INSUFFICIENT_FUNDS", &details);
            read.push(("rest 504".to_owned(), err));
            for (case, err) in read {
                let first = details[0].value.as_deref().unwrap_or_default();
                let case = format!("{path} {case}, {first} first");
                assert_unknown(&case, &err);
                if code_of(&err) != Some(want.as_str()) {
                    wrong.push(format!("{case}: {:?}, not {want}", code_of(&err)));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A REST problem's code ranks with the typed details as a detail of its own
/// service does, under either content type and in either placement: it neither
/// loses to another service's detail nor hides the called procedure's.
#[test]
fn a_problems_code_ranks_with_its_details() {
    let mut wrong = Vec::new();
    let mut check = |path: &str, status: u16, code: &str, detail: &ErrorDetail, want: &str| {
        let err = problem(path, status, code, &[detail]);
        let case = format!("{path} {status} {code}");
        assert_unknown(&case, &err);
        if code_of(&err) != Some(want) {
            let value = detail.value.as_deref().unwrap_or_default();
            wrong.push(format!(
                "{case} beside {} {value} first: {:?}, not {want}",
                detail.type_url,
                code_of(&err)
            ));
        }
    };
    let typed = |code: &str| match code {
        "WITHDRAWAL_UNRESOLVED" => withdraw(code),
        "FUNDS_LOCK_CONFLICT" => transfer(code),
        _ => orders(code),
    };
    for (path, one, other, want) in [
        (
            WITHDRAW,
            "WITHDRAWAL_UNRESOLVED",
            "ORDER_CREATE_OUTCOME_UNKNOWN",
            "WITHDRAWAL_UNRESOLVED",
        ),
        (
            WITHDRAW,
            "WITHDRAWAL_UNRESOLVED",
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
            "WITHDRAWAL_UNRESOLVED",
        ),
        (
            TRANSFER,
            "FUNDS_LOCK_CONFLICT",
            "ORDER_CREATE_OUTCOME_UNKNOWN",
            "FUNDS_LOCK_CONFLICT",
        ),
        (
            CREATE_ORDER,
            "ORDER_CREATE_OUTCOME_UNKNOWN",
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
            "ORDER_CREATE_OUTCOME_UNKNOWN",
        ),
        (
            CANCEL_ORDER,
            "ORDER_CREATE_OUTCOME_UNKNOWN",
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
        ),
        (
            MODIFY_ORDER,
            "ORDER_CREATE_OUTCOME_UNKNOWN",
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
        ),
        (
            WITHDRAW,
            "ORDER_CREATE_OUTCOME_UNKNOWN",
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
        ),
    ] {
        let want = format!("ERROR_CODE_{want}");
        for status in REST_STATUSES {
            check(path, status, one, &typed(other), &want);
            check(path, status, other, &typed(one), &want);
        }
    }
    // At a 504 a problem's code and a detail name what two details do.
    for (path, own) in [
        (
            WITHDRAW,
            [
                "INSUFFICIENT_FUNDS",
                "SERVICE_UNAVAILABLE",
                "WITHDRAWAL_UNRESOLVED",
            ],
        ),
        (
            TRANSFER,
            [
                "INSUFFICIENT_FUNDS",
                "SERVICE_UNAVAILABLE",
                "FUNDS_LOCK_CONFLICT",
            ],
        ),
        (
            CREATE_ORDER,
            [
                "INSUFFICIENT_FUNDS",
                "UNAVAILABLE",
                "ORDER_CREATE_OUTCOME_UNKNOWN",
            ],
        ),
    ] {
        let of = match path {
            WITHDRAW => withdraw,
            TRANSFER => transfer,
            _ => orders,
        };
        for code in own {
            for detail in own.map(of).into_iter().chain([
                orders("ORDER_CANCEL_OUTCOME_UNKNOWN"),
                ledger("NOT_FOUND"),
                swap("REQUEST_DEADLINE_EXCEEDED"),
                undecided(),
            ]) {
                let both = [&of(code), &detail];
                let two = answer(path, 504, ErrorCode::Unavailable, "m", &both);
                let want = code_of(&two).expect("a code").to_owned();
                check(path, 504, code, &detail, &want);
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A detail without a code, blank or not decoding, has none to give: beside
/// another that leaves the outcome unknown, the error names the other's code, in
/// either order and under every status.
#[test]
fn a_detail_without_a_code_never_hides_another_ones() {
    let of = |type_url: &str, value: &str| ErrorDetail {
        type_url: type_url.into(),
        value: Some(value.into()),
        debug: None,
    };
    let mut wrong = Vec::new();
    for codeless in [
        of("ledger.read.v1.ErrorDetail", ""),
        of("ledger.read.v1.ErrorDetail", "CA"),
        of("lending.v1.ErrorDetail", ""),
        of("orders.v1.ErrorDetail", "CA"),
    ] {
        for (coded, want) in [
            (
                withdraw("WITHDRAWAL_UNRESOLVED"),
                "ERROR_CODE_WITHDRAWAL_UNRESOLVED",
            ),
            (
                swap("REQUEST_DEADLINE_EXCEEDED"),
                "REQUEST_DEADLINE_EXCEEDED",
            ),
        ] {
            for connect in CONNECT_CODES {
                for status in REST_STATUSES {
                    for details in [[&codeless, &coded], [&coded, &codeless]] {
                        let err = answer(CREATE_ORDER, status, connect, "m", &details);
                        let case = format!("{connect:?} {status} {}", details[0].type_url);
                        assert_unknown(&case, &err);
                        if code_of(&err) != Some(want) {
                            wrong.push(format!("{case} first: {:?}, not {want}", code_of(&err)));
                        }
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The helpers that name an internal transfer's refusal speak for its calls
/// only: a REST problem that names one in answer to another service's call keeps
/// its reading, and they are false.
#[test]
fn a_transfer_helper_is_false_for_another_services_call() {
    let mut wrong = Vec::new();
    for status in REST_STATUSES {
        for path in [CREATE_ORDER, CREATE_TRIGGER, WITHDRAW, SWAP] {
            for code in ["IDEMPOTENCY_KEY_ABANDONED", "BATCH_REQUEST_HASH_MISMATCH"] {
                let err = problem(path, status, code, &[]);
                if err.is_idempotency_key_abandoned() || err.is_batch_request_hash_mismatch() {
                    wrong.push(format!("{path} {status} {code} first: {err:?}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    for path in [TRANSFER, BATCH_TRANSFER] {
        for status in [400, 429] {
            let err = problem(path, status, "IDEMPOTENCY_KEY_ABANDONED", &[]);
            assert!(err.is_idempotency_key_abandoned(), "{path}: {err:?}");
            let err = problem(path, status, "BATCH_REQUEST_HASH_MISMATCH", &[]);
            assert!(err.is_batch_request_hash_mismatch(), "{path}: {err:?}");
        }
        let abandoned = transfer("IDEMPOTENCY_KEY_ABANDONED");
        let err = answer(path, 400, ErrorCode::FailedPrecondition, "m", &[&abandoned]);
        assert!(err.is_idempotency_key_abandoned(), "{path}: {err:?}");
    }
}

/// At an HTTP 504 a REST problem's own code leaves the outcome unknown, whatever
/// the content type, also beside a detail that stands at a 504 alone.
#[test]
fn a_504_problem_beside_a_detail_that_stands_is_unknown() {
    for (path, code, detail, kept) in [
        (
            WITHDRAW,
            "WITHDRAWAL_UNRESOLVED",
            withdraw("REQUEST_DEADLINE_EXCEEDED"),
            Some("ERROR_CODE_WITHDRAWAL_UNRESOLVED"),
        ),
        (
            TRANSFER,
            "FUNDS_LOCK_CONFLICT",
            transfer("REQUEST_DEADLINE_EXCEEDED"),
            Some("ERROR_CODE_FUNDS_LOCK_CONFLICT"),
        ),
        (
            CREATE_ORDER,
            "UNAVAILABLE",
            orders("ORDER_SEQUENCE_EXHAUSTED"),
            None,
        ),
        (
            CREATE_TRIGGER,
            "UNAVAILABLE",
            orders("TRIGGER_LIMIT_EXCEEDED"),
            None,
        ),
    ] {
        let err = problem(path, 504, code, &[&detail]);
        assert_unknown(&format!("{path} {code}"), &err);
        if kept.is_some() {
            assert_eq!(code_of(&err), kept, "{path}: {err:?}");
        }
        // The detail of a ConnectRPC error, alone, stands.
        let err = answer(path, 504, ErrorCode::DeadlineExceeded, "m", &[&detail]);
        assert!(!err.mutation_outcome_unknown(), "{path}: {err:?}");
    }
}

/// The helpers that name a refusal, and what to do next, never speak for an
/// unknown outcome, on a batch as on a single write, under every status.
#[test]
fn recovery_helpers_are_false_on_an_unknown_outcome() {
    for (path, code, detail) in [
        (
            TRANSFER,
            "IDEMPOTENCY_KEY_ABANDONED",
            transfer("IDEMPOTENCY_KEY_ABANDONED"),
        ),
        (
            BATCH_TRANSFER,
            "IDEMPOTENCY_KEY_ABANDONED",
            transfer("IDEMPOTENCY_KEY_ABANDONED"),
        ),
        (
            TRANSFER,
            "REQUEST_DEADLINE_EXCEEDED",
            transfer("REQUEST_DEADLINE_EXCEEDED"),
        ),
        (
            BATCH_TRANSFER,
            "REQUEST_DEADLINE_EXCEEDED",
            transfer("REQUEST_DEADLINE_EXCEEDED"),
        ),
        (
            WITHDRAW,
            "REQUEST_DEADLINE_EXCEEDED",
            withdraw("REQUEST_DEADLINE_EXCEEDED"),
        ),
    ] {
        let mut read = Vec::new();
        for connect in CONNECT_CODES {
            for status in [504, ConnectError::new(connect, "").http_status().as_u16()] {
                let err = answer(path, status, connect, "m", &[&detail]);
                read.push((format!("{connect:?} {status}"), err));
            }
        }
        for status in REST_STATUSES {
            let err = problem(path, status, code, &[]);
            read.push((format!("rest {status}"), err));
        }
        for (case, err) in read {
            let case = format!("{path} {code} {case}: {err:?}");
            let named = err.is_idempotency_key_abandoned() || err.is_request_deadline_exceeded();
            if err.mutation_outcome_unknown() {
                assert!(!named && !err.is_retryable(), "{case}");
            } else {
                assert_eq!(
                    err.is_retryable(),
                    code == "REQUEST_DEADLINE_EXCEEDED",
                    "{case}"
                );
            }
        }
    }
}

/// A code of the called service that leaves the outcome unknown does so, and is
/// kept, under every status, over ConnectRPC and REST.
#[test]
fn an_own_unknown_code_is_unknown_and_kept_under_every_status() {
    const CANCEL_SWAP: &str = "/swap.v1.SwapService/CancelSwap";
    const BORROW: &str = "/lending.v1.LendingService/Borrow";
    for (path, code, detail) in [
        (
            SWAP,
            "REQUEST_DEADLINE_EXCEEDED",
            swap("REQUEST_DEADLINE_EXCEEDED"),
        ),
        (
            CANCEL_SWAP,
            "REQUEST_DEADLINE_EXCEEDED",
            swap("REQUEST_DEADLINE_EXCEEDED"),
        ),
        (SUPPLY, "OUTCOME_UNKNOWN", lending("OUTCOME_UNKNOWN")),
        (BORROW, "OUTCOME_UNKNOWN", lending("OUTCOME_UNKNOWN")),
        (
            WITHDRAW,
            "WITHDRAWAL_UNRESOLVED",
            withdraw("WITHDRAWAL_UNRESOLVED"),
        ),
        (
            TRANSFER,
            "FUNDS_LOCK_CONFLICT",
            transfer("FUNDS_LOCK_CONFLICT"),
        ),
    ] {
        let mut read = Vec::new();
        for connect in CONNECT_CODES {
            for status in REST_STATUSES {
                let err = answer(path, status, connect, "m", &[&detail]);
                read.push((format!("{connect:?} {status}"), err));
            }
        }
        for status in REST_STATUSES {
            let err = problem(path, status, code, &[]);
            read.push((format!("rest {status}"), err));
        }
        for (case, err) in read {
            let case = format!("{path} {case}");
            assert_unknown(&case, &err);
            assert!(
                code_of(&err).is_some_and(|kept| kept.ends_with(code)),
                "{case}: {err:?}"
            );
        }
    }
}

/// To a whole batch create or batch cancel a backlog code is an unknown outcome
/// before the details are read together: beside a retryable or a final refusal,
/// in either order and in a REST problem too, it decides, and is the code kept.
#[test]
fn a_backlogged_batch_is_unknown_beside_any_other_detail() {
    const BATCH_CANCEL: &str = "/orders.v1.OrdersService/BatchCancelOrders";
    for backlog in ["PAIR_BACKLOGGED", "CELL_BACKLOGGED", "SHARD_BACKLOGGED"] {
        let want = format!("ERROR_CODE_{backlog}");
        for beside in ["POLICY_UNAVAILABLE", "ORDER_SEQUENCE_EXHAUSTED"] {
            let (busy, other) = (orders(backlog), orders(beside));
            for path in [BATCH_CREATE, BATCH_CANCEL] {
                for connect in CONNECT_CODES {
                    let case = format!("{path} {backlog} {beside} {connect:?}");
                    let status = ConnectError::new(connect, "").http_status().as_u16();
                    for status in [504, status] {
                        for details in [[&busy, &other], [&other, &busy]] {
                            let err = answer(path, status, connect, "m", &details);
                            assert_unknown(&case, &err);
                            // Of two unknown outcomes the lowest code is kept.
                            let alone = answer(path, status, connect, "m", &[&other]);
                            if !alone.mutation_outcome_unknown() {
                                assert_eq!(code_of(&err), Some(want.as_str()), "{case}: {err:?}");
                            }
                        }
                    }
                }
                for status in REST_STATUSES {
                    let case = format!("rest {path} {backlog} {beside} {status}");
                    let err = problem(path, status, backlog, &[&other]);
                    assert_unknown(&case, &err);
                    assert_eq!(code_of(&err), Some(want.as_str()), "{case}: {err:?}");
                    let err = problem(path, status, beside, &[&busy]);
                    assert_unknown(&case, &err);
                }
            }
            let err = answer(BATCH_CREATE, 503, ErrorCode::Unavailable, "m", &[&other]);
            assert!(!err.mutation_outcome_unknown(), "{beside} alone: {err:?}");
        }
    }
}

/// Of several codes that leave the outcome unknown, the error names the called
/// service's, else the lowest value, in whatever order they came.
#[test]
fn the_named_code_does_not_depend_on_the_order() {
    let own = [orders("UPSTREAM_ERROR"), orders("UNAVAILABLE")];
    let foreign = [
        swap("REQUEST_DEADLINE_EXCEEDED"),
        ledger("NOT_FOUND"),
        withdraw("WITHDRAWAL_UNRESOLVED"),
    ];
    let lowest = |details: &[ErrorDetail], connect, status, want: &str| {
        for turn in 0..details.len() {
            let mut turned: Vec<_> = details.iter().collect();
            turned.rotate_left(turn);
            for reversed in [false, true] {
                if reversed {
                    turned.reverse();
                }
                let err = answer(CREATE_ORDER, status, connect, "m", &turned);
                assert_unknown(want, &err);
                assert_eq!(code_of(&err), Some(want), "{status} {turn}: {err:?}");
            }
        }
    };
    for (connect, status) in [
        (ErrorCode::Unavailable, 503),
        (ErrorCode::DeadlineExceeded, 504),
    ] {
        let every: Vec<_> = own.iter().chain(&foreign).cloned().collect();
        lowest(&every, connect, status, "ERROR_CODE_UNAVAILABLE");
        lowest(&foreign, connect, status, "ERROR_CODE_NOT_FOUND");
    }
}

/// A 504 reads its details by the same rule: a rate limiter that could not
/// decide beside a REST problem's code, beside a detail that stands at a 504, or
/// alone, is an unknown outcome that keeps its code.
#[test]
fn a_504_beside_an_undecided_rate_limiter_is_unknown() {
    let undecided = undecided();
    for (path, code) in [
        (CREATE_ORDER, "ORDER_SEQUENCE_EXHAUSTED"),
        (CREATE_ORDER, "PAIR_BACKLOGGED"),
        (WITHDRAW, "REQUEST_DEADLINE_EXCEEDED"),
        (TRANSFER, "REQUEST_DEADLINE_EXCEEDED"),
    ] {
        // The called service's code ranks first, unless it stands at a 504.
        let want = if code == "PAIR_BACKLOGGED" {
            "ERROR_CODE_PAIR_BACKLOGGED"
        } else {
            "RATE_LIMIT_AUTHORITY_UNAVAILABLE"
        };
        let body = serde_json::json!({
            "code": code,
            "status": 504,
            "detail": "d",
            "details": [{"type": undecided.type_url, "value": undecided.value}],
        })
        .to_string();
        for body_type in [BodyType::Json, BodyType::ConnectJson] {
            let err = map_connect_error(
                classify_failed_response(
                    StatusCode::GATEWAY_TIMEOUT,
                    body_type,
                    body.as_bytes(),
                    path,
                )
                .expect("a 504 is classified"),
            );
            assert_unknown(code, &err);
            assert_eq!(code_of(&err), Some(want), "{path} {code}: {err:?}");
        }
    }
    for (path, beside) in [
        (WITHDRAW, vec![withdraw("REQUEST_DEADLINE_EXCEEDED")]),
        (TRANSFER, vec![transfer("REQUEST_DEADLINE_EXCEEDED")]),
        (CREATE_ORDER, vec![orders("ORDER_SEQUENCE_EXHAUSTED")]),
        (CREATE_ORDER, vec![]),
    ] {
        let mut details: Vec<_> = beside.iter().chain([&undecided]).collect();
        for _ in 0..2 {
            details.reverse();
            let err = answer(path, 504, ErrorCode::DeadlineExceeded, "m", &details);
            assert_unknown(path, &err);
            assert_eq!(
                code_of(&err),
                Some("RATE_LIMIT_AUTHORITY_UNAVAILABLE"),
                "{path}: {err:?}"
            );
        }
    }
}

/// Every pair of details, under every ConnectRPC code, reads as the rule says
/// of what each says alone, and the same in either order.
#[test]
fn every_pair_reads_as_its_details_say_together() {
    use crate::proto::auth::v1::AuthErrorCode;
    let all = [
        orders("PAIR_BACKLOGGED"),
        orders("REQUEST_DEADLINE_EXCEEDED"),
        orders("ACCOUNT_REPAIRING"),
        orders("INSUFFICIENT_FUNDS"),
        orders("ORDER_SEQUENCE_EXHAUSTED"),
        orders("ORDER_CREATE_OUTCOME_UNKNOWN"),
        orders("UNAVAILABLE"),
        withdraw("REQUEST_DEADLINE_EXCEEDED"),
        withdraw("WITHDRAWAL_UNRESOLVED"),
        withdraw("INSUFFICIENT_FUNDS"),
        withdraw("RATE_LIMIT_EXCEEDED"),
        transfer("REQUEST_DEADLINE_EXCEEDED"),
        transfer("IDEMPOTENCY_KEY_ABANDONED"),
        transfer("FUNDS_LOCK_CONFLICT"),
        ledger("NOT_FOUND"),
        swap("REQUEST_DEADLINE_EXCEEDED"),
        lending("OUTCOME_UNKNOWN"),
        quota(),
        undecided(),
        auth(AuthErrorCode::AUTH_API_KEY_NOT_ACCEPTED),
        auth(AuthErrorCode::AUTH_TEMPORARILY_UNAVAILABLE),
        auth(AuthErrorCode::AUTH_TIMESTAMP_SKEW),
    ];
    let says = |err: &Error| (err.mutation_outcome_unknown(), err.is_retryable());
    for path in [
        CREATE_ORDER,
        BATCH_CREATE,
        CREATE_TRIGGER,
        WITHDRAW,
        TRANSFER,
    ] {
        for connect in CONNECT_CODES {
            let status = ConnectError::new(connect, "").http_status().as_u16();
            let alone: Vec<_> = all
                .iter()
                .map(|detail| says(&answer(path, status, connect, "refused", &[detail])))
                .collect();
            for (i, one) in all.iter().enumerate() {
                for (j, other) in all.iter().enumerate().skip(i) {
                    let err = both_orders(path, connect, one, other);
                    let unknown = alone[i].0 || alone[j].0;
                    let retryable = !unknown && alone[i].1 && alone[j].1;
                    assert_eq!(
                        says(&err),
                        (unknown, retryable),
                        "{path} {connect:?} {i} {j}: {err:?}"
                    );
                    if crate::errors::is_foreign_detail(path, one)
                        || crate::errors::is_foreign_detail(path, other)
                    {
                        assert!(unknown, "{path} {connect:?} {i} {j}: {err:?}");
                    }
                }
            }
        }
    }
}

/// Three details read together too, in all six orders.
#[test]
fn three_details_read_the_same_in_every_order() {
    let (backlogged, refused) = (orders("PAIR_BACKLOGGED"), orders("INSUFFICIENT_FUNDS"));
    let (quota, undecided) = (quota(), undecided());
    for (details, unknown) in [
        ([&backlogged, &refused, &quota], false),
        ([&backlogged, &refused, &undecided], true),
    ] {
        let mut seen = std::collections::BTreeSet::new();
        for (a, b, c) in [
            (0, 1, 2),
            (0, 2, 1),
            (1, 0, 2),
            (1, 2, 0),
            (2, 0, 1),
            (2, 1, 0),
        ] {
            let order = [details[a], details[b], details[c]];
            let err = answer(CREATE_ORDER, 503, ErrorCode::Unavailable, "m", &order);
            assert!(!err.is_retryable(), "{err:?}");
            seen.insert(format!("{err:?}"));
            // INSUFFICIENT_FUNDS answered `unavailable` proves nothing.
            assert!(err.mutation_outcome_unknown(), "{err:?}");
            let err = answer(
                CREATE_ORDER,
                400,
                ErrorCode::FailedPrecondition,
                "m",
                &order,
            );
            assert_eq!(
                (err.mutation_outcome_unknown(), err.is_retryable()),
                (unknown, false),
                "{err:?}"
            );
        }
        assert_eq!(seen.len(), 1, "{seen:?}");
    }
}
