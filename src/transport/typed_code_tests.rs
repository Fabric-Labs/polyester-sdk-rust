//! A REST problem's typed code reads as the same service's ConnectRPC detail
//! does: the request path names the service, so a code two services share
//! keeps the meaning it has for the service that answered.

use super::*;
use crate::errors::map_connect_error;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_NO_PAD;

fn rest(status: u16, code: &str, path: &str) -> Error {
    let body = serde_json::json!({
        "type": "https://polyester.dev/problems/x",
        "title": "t",
        "status": status,
        "code": code,
        "detail": "d",
    })
    .to_string();
    let err = classify_failed_response(
        StatusCode::from_u16(status).expect("status"),
        BodyType::Json,
        body.as_bytes(),
        path,
    )
    .expect("a problem is classified");
    map_connect_error(answered(err, status))
}

/// A failed answer read as the client reads it: by the transport, then,
/// where the transport leaves it, by connectrpc's decoder (a ConnectRPC error
/// body, else the code its HTTP status implies), then by the error mapping.
fn read_answer(status: u16, body_type: BodyType, body: &str, path: &str) -> Error {
    #[derive(serde::Deserialize)]
    struct Wire {
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        details: Vec<ErrorDetail>,
    }
    let http_status = StatusCode::from_u16(status).expect("status");
    let by_status = match status {
        400 => ErrorCode::Internal,
        401 => ErrorCode::Unauthenticated,
        403 => ErrorCode::PermissionDenied,
        404 => ErrorCode::Unimplemented,
        408 => ErrorCode::DeadlineExceeded,
        429 | 502..=504 => ErrorCode::Unavailable,
        _ => ErrorCode::Unknown,
    };
    let err = classify_failed_response(http_status, body_type, body.as_bytes(), path)
        .unwrap_or_else(|| match serde_json::from_str::<Wire>(body) {
            Ok(wire) => {
                let code = wire
                    .code
                    .and_then(|code| code.parse().ok())
                    .unwrap_or(by_status);
                let mut err = ConnectError::new(code, wire.message.unwrap_or_default());
                err.details = wire.details;
                err
            }
            Err(_) => ConnectError::new(by_status, format!("HTTP error {status}")),
        });
    map_connect_error(answered(err, status))
}

/// `err` with the HTTP status of its answer, as the transport records it.
fn answered(mut err: ConnectError, status: u16) -> ConnectError {
    let mut headers = http::HeaderMap::new();
    headers.insert(ANSWER_STATUS_HEADER, http::HeaderValue::from(status));
    err.set_response_headers(headers);
    err
}

/// A ConnectRPC answer of `code` with `detail` to a call of `path`, as the
/// transport records it.
fn answer_to(path: &str, code: ErrorCode, detail: ErrorDetail) -> Error {
    let err = ConnectError::new(code, "d").with_detail(detail);
    let status = err.http_status().as_u16();
    map_connect_error(called(answered(err, status), path))
}

/// `err` with the called path of its answer, as the transport records it.
fn called(mut err: ConnectError, path: &str) -> ConnectError {
    let mut headers = err.response_headers().clone();
    headers.insert(
        ANSWER_PATH_HEADER,
        http::HeaderValue::from_str(path).expect("path"),
    );
    err.set_response_headers(headers);
    err
}

fn connect(detail: ErrorDetail) -> Error {
    map_connect_error(answered(
        ConnectError::new(ErrorCode::Unavailable, "d").with_detail(detail),
        503,
    ))
}

/// The code and flags an error reads with.
fn reading(err: &Error) -> (Option<String>, bool, bool) {
    let code = match err {
        Error::Api { code, .. } | Error::AdmissionUnavailable { code, .. } => Some(code.clone()),
        Error::Server { code, .. } => code.clone(),
        _ => None,
    };
    (code, err.mutation_outcome_unknown(), err.is_retryable())
}

fn detail<M: buffa::Message>(type_name: &str, message: &M) -> ErrorDetail {
    ErrorDetail::from_message(type_name, message)
}

fn orders(code: &str) -> ErrorDetail {
    use crate::proto::orders::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    detail("orders.v1.ErrorDetail", &message)
}

fn withdraw(code: &str) -> ErrorDetail {
    use crate::proto::chain::withdraw::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    detail("chain.withdraw.v1.ErrorDetail", &message)
}

fn transfer(code: &str) -> ErrorDetail {
    use crate::proto::transfer::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    detail("transfer.v1.ErrorDetail", &message)
}

fn ledger(code: &str) -> ErrorDetail {
    use crate::proto::ledger::read::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    detail("ledger.read.v1.ErrorDetail", &message)
}

fn claims(code: &str) -> ErrorDetail {
    use crate::proto::claims::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    detail("claims.v1.ErrorDetail", &message)
}

fn market_overview(code: &str) -> ErrorDetail {
    use crate::proto::marketoverview::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    detail("marketoverview.v1.ErrorDetail", &message)
}

fn alerts(code: &str) -> ErrorDetail {
    use crate::proto::alerts::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    detail("alerts.v1.ErrorDetail", &message)
}

fn notifications(code: &str) -> ErrorDetail {
    use crate::proto::notifications::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    detail("notifications.v1.ErrorDetail", &message)
}

fn swap(code: &str) -> ErrorDetail {
    use crate::proto::swap::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    detail("swap.v1.ErrorDetail", &message)
}

fn ai(code: &str) -> ErrorDetail {
    use crate::proto::ai::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    detail("ai.v1.ErrorDetail", &message)
}

fn strategies(code: &str) -> ErrorDetail {
    use crate::proto::strategies::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    detail("strategies.v1.ErrorDetail", &message)
}

fn market_data(code: &str) -> ErrorDetail {
    use crate::proto::marketdata::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    detail("marketdata.v1.ErrorDetail", &message)
}

fn order_book(code: &str) -> ErrorDetail {
    use crate::proto::orderbook::v1::{ErrorCode as Code, ErrorDetail as Detail};
    let message = Detail {
        code: Code::from_proto_name(code).expect(code).into(),
        ..Default::default()
    };
    detail("orderbook.v1.ErrorDetail", &message)
}

const CREATE_ORDER: &str = "/orders.v1.OrdersService/CreateOrder";
const CREATE_TRIGGER: &str = "/triggers.v1.TriggersService/CreateTrigger";
const GET_TRIGGER: &str = "/triggers.v1.TriggersService/GetTrigger";
const WITHDRAW: &str = "/chain.withdraw.v1.WithdrawService/CreateTradingWithdraw";
const TRANSFER: &str = "/transfer.v1.InternalTransferService/CreateInternalTransfer";
const LEDGER: &str = "/ledger.read.v1.LedgerReadService/ListTransfers";
const CLAIMS: &str = "/claims.v1.ClaimsService/ClaimDailyReward";
const OVERVIEW: &str = "/marketoverview.v1.MarketOverviewService/GetMarketOverview";
const ALERTS: &str = "/alerts.v1.PriceAlertService/CreatePriceAlert";
const NOTIFICATIONS: &str = "/notifications.v1.NotificationService/ListNotifications";
const SWAP: &str = "/swap.v1.SwapService/CreateSwap";
const QUICKSWAP: &str = "/swap.quickswap.v1.QuickSwapService/CreateQuickSwap";
const AI: &str = "/ai.v1.AssistantService/StartRun";
const STRATEGIES: &str = "/strategies.v1.StrategiesService/ReturnBotFunds";

/// A REST 503 problem whose code the path's service names reads as that
/// service's ConnectRPC `unavailable` detail, with the same code and flags:
/// the generic codes leave a write unknown, a code whose own status is
/// unavailable is definite and retryable, the applied or misconfigured ones
/// are final, and any other code proves nothing.
#[test]
fn rest_unavailable_problems_read_as_the_services_connect_detail() {
    let cases = [
        (CREATE_ORDER, "UNAVAILABLE", orders("UNAVAILABLE")),
        (GET_TRIGGER, "UNAVAILABLE", orders("UNAVAILABLE")),
        (CREATE_ORDER, "UPSTREAM_ERROR", orders("UPSTREAM_ERROR")),
        (GET_TRIGGER, "UPSTREAM_ERROR", orders("UPSTREAM_ERROR")),
        (
            WITHDRAW,
            "SERVICE_UNAVAILABLE",
            withdraw("SERVICE_UNAVAILABLE"),
        ),
        (
            TRANSFER,
            "SERVICE_UNAVAILABLE",
            transfer("SERVICE_UNAVAILABLE"),
        ),
        (SWAP, "SERVICE_UNAVAILABLE", swap("SERVICE_UNAVAILABLE")),
        (AI, "SERVICE_UNAVAILABLE", ai("SERVICE_UNAVAILABLE")),
        (
            STRATEGIES,
            "SERVICE_UNAVAILABLE",
            strategies("SERVICE_UNAVAILABLE"),
        ),
        (ALERTS, "SERVICE_UNAVAILABLE", alerts("SERVICE_UNAVAILABLE")),
        (
            NOTIFICATIONS,
            "SERVICE_UNAVAILABLE",
            notifications("SERVICE_UNAVAILABLE"),
        ),
        (CLAIMS, "SERVICE_UNAVAILABLE", claims("SERVICE_UNAVAILABLE")),
        (
            CLAIMS,
            "CLAIM_PAYOUT_UNAVAILABLE",
            claims("CLAIM_PAYOUT_UNAVAILABLE"),
        ),
        (LEDGER, "UPSTREAM_ERROR", ledger("UPSTREAM_ERROR")),
        (OVERVIEW, "UNAVAILABLE", market_overview("UNAVAILABLE")),
        (
            OVERVIEW,
            "UPSTREAM_ERROR",
            market_overview("UPSTREAM_ERROR"),
        ),
        (
            WITHDRAW,
            "ACCOUNT_SHARD_UNAVAILABLE",
            withdraw("ACCOUNT_SHARD_UNAVAILABLE"),
        ),
        (
            WITHDRAW,
            "SUPPLY_UNAVAILABLE",
            withdraw("SUPPLY_UNAVAILABLE"),
        ),
        (
            TRANSFER,
            "CAPITAL_VIEW_UNAVAILABLE",
            transfer("CAPITAL_VIEW_UNAVAILABLE"),
        ),
        (
            CREATE_ORDER,
            "ACCOUNT_ROUTING_INVALID",
            orders("ACCOUNT_ROUTING_INVALID"),
        ),
        (
            CREATE_ORDER,
            "QUICKSWAP_BROKER_FEE_TERMS_UNAVAILABLE",
            orders("QUICKSWAP_BROKER_FEE_TERMS_UNAVAILABLE"),
        ),
        (CREATE_ORDER, "PAIR_BACKLOGGED", orders("PAIR_BACKLOGGED")),
    ];
    for (path, code, detail) in cases {
        let expected = reading(&connect(detail));
        let case = format!("{path} {code}");
        assert_eq!(reading(&rest(503, code, path)), expected, "{case}");
    }
}

/// A market data, heatmap or order book read answered `UNAVAILABLE`, whose
/// contract status is 503, is a refusal to retry later over both transports,
/// not an unknown outcome: the read changed nothing. So are the price band and
/// auction codes, each from its own read. The same `UNAVAILABLE` from the orders
/// service stays an unknown outcome.
#[test]
fn market_reads_unavailable_is_a_refusal_to_retry() {
    const HEATMAP: &str = "/marketdata.v1.HeatmapService/GetOrderbookHeatmap";
    const PRICE_BAND: &str = "/marketdata.v1.MarketDataService/GetPriceBand";
    const AUCTION: &str = "/marketdata.v1.MarketDataService/GetAuction";
    const ORDER_BOOK: &str = "/orderbook.v1.OrderbookService/GetOrderBook";
    for (path, code, detail) in [
        (PRICE_BAND, "UNAVAILABLE", market_data("UNAVAILABLE")),
        (HEATMAP, "UNAVAILABLE", market_data("UNAVAILABLE")),
        (ORDER_BOOK, "UNAVAILABLE", order_book("UNAVAILABLE")),
        (
            PRICE_BAND,
            "PRICE_BAND_STALE",
            market_data("PRICE_BAND_STALE"),
        ),
        (
            PRICE_BAND,
            "PRICE_BAND_UNKNOWN",
            market_data("PRICE_BAND_UNKNOWN"),
        ),
        (AUCTION, "AUCTION_STALE", market_data("AUCTION_STALE")),
        (AUCTION, "AUCTION_UNKNOWN", market_data("AUCTION_UNKNOWN")),
    ] {
        for err in [
            rest(503, code, path),
            answer_to(path, ErrorCode::Unavailable, detail),
        ] {
            assert!(
                matches!(&err, Error::AdmissionUnavailable { code: got, .. } if got == code),
                "{path} {code}: {err:?}"
            );
            assert!(
                err.is_retryable() && !err.mutation_outcome_unknown(),
                "{path} {code}"
            );
        }
    }
    let orders = rest(503, "UNAVAILABLE", CREATE_ORDER);
    assert!(
        orders.mutation_outcome_unknown() && !orders.is_retryable(),
        "{orders:?}"
    );
}

/// Named by the answer to any call but the read that answers it, a market data
/// or order book code proves nothing, in a typed detail as in a REST problem:
/// a write keeps an unknown outcome and is never retryable.
#[test]
fn a_market_data_code_proves_nothing_of_another_call() {
    let writes = [
        CREATE_ORDER,
        "/orders.v1.OrdersService/BatchCreateOrders",
        "/triggers.v1.TriggersService/CancelTrigger",
        WITHDRAW,
        TRANSFER,
    ];
    for (code, detail) in [
        ("UNAVAILABLE", market_data("UNAVAILABLE")),
        ("UNAVAILABLE", order_book("UNAVAILABLE")),
        ("PRICE_BAND_STALE", market_data("PRICE_BAND_STALE")),
        ("PRICE_BAND_UNKNOWN", market_data("PRICE_BAND_UNKNOWN")),
        ("AUCTION_STALE", market_data("AUCTION_STALE")),
        ("AUCTION_UNKNOWN", market_data("AUCTION_UNKNOWN")),
    ] {
        for path in writes {
            for err in [
                answer_to(path, ErrorCode::Unavailable, detail.clone()),
                rest(503, code, path),
            ] {
                assert!(
                    matches!(&err, Error::Server { .. })
                        && err.mutation_outcome_unknown()
                        && !err.is_retryable(),
                    "{path} {code}: {err:?}"
                );
            }
        }
    }
}

/// A typed detail is its own service's refusal. As the answer to a call of that
/// service a retryable code may be retried; as the answer to any other call, a
/// write above all, it proves nothing: the outcome is unknown, the error is not
/// retryable and keeps the code.
#[test]
fn a_retryable_detail_counts_only_from_the_called_service() {
    const FEES: &str = "/fees.v1.FeeService/GetSpotFeeRates";
    let calls = [
        CREATE_ORDER,
        "/orders.v1.OrdersService/CancelOrder",
        "/orders.v1.OrdersService/BatchCreateOrders",
        CREATE_TRIGGER,
        WITHDRAW,
        TRANSFER,
        DUST,
        STRATEGIES,
        CLAIMS,
        ALERTS,
        FEES,
    ];
    let order_calls: &[&str] = &[CREATE_ORDER, CREATE_TRIGGER];
    use ErrorCode::{
        Aborted, DeadlineExceeded, FailedPrecondition, ResourceExhausted, Unavailable,
    };
    for (own, connect, detail) in [
        (&[LEDGER][..], Unavailable, ledger("UPSTREAM_ERROR")),
        (order_calls, Unavailable, orders("PAIR_BACKLOGGED")),
        (order_calls, FailedPrecondition, orders("ACCOUNT_REPAIRING")),
        (
            order_calls,
            ResourceExhausted,
            orders("PRICE_LEVELS_EXHAUSTED"),
        ),
        (
            &[WITHDRAW],
            ResourceExhausted,
            withdraw("RATE_LIMIT_EXCEEDED"),
        ),
        (
            &[WITHDRAW],
            DeadlineExceeded,
            withdraw("REQUEST_DEADLINE_EXCEEDED"),
        ),
        (
            &[TRANSFER, DUST],
            DeadlineExceeded,
            transfer("REQUEST_DEADLINE_EXCEEDED"),
        ),
        (&[TRANSFER, DUST], ResourceExhausted, transfer("DUST_BUSY")),
        (
            &[TRANSFER],
            Unavailable,
            transfer("BATCH_OUTCOME_UNAVAILABLE"),
        ),
        (&[CLAIMS], Aborted, claims("CONFLICT")),
        (
            &[CLAIMS],
            Unavailable,
            claims("CLAIM_TEMPORARILY_UNAVAILABLE"),
        ),
        (&[ALERTS], Unavailable, alerts("PRICE_UNAVAILABLE")),
    ] {
        let code = crate::errors::typed_detail_code(&detail).expect("code");
        let service = crate::errors::path_package(own[0]);
        for path in own {
            let err = answer_to(path, connect, detail.clone());
            assert!(err.is_retryable(), "{code} answering {path}: {err:?}");
            assert!(!err.mutation_outcome_unknown(), "{code} answering {path}");
        }
        for path in calls {
            if crate::errors::path_package(path) == service {
                continue;
            }
            let err = answer_to(path, connect, detail.clone());
            assert!(
                matches!(&err, Error::Server { code: Some(kept), .. } if *kept == code),
                "{code} answering {path}: {err:?}"
            );
            assert!(
                err.mutation_outcome_unknown() && !err.is_retryable(),
                "{code} answering {path}: {err:?}"
            );
            assert!(err.answer().is_some(), "{code} answering {path}");
        }
        // A call that is not known reads by the detail, as before.
        assert!(
            map_connect_error(answered(
                ConnectError::new(connect, "d").with_detail(detail.clone()),
                ConnectError::new(connect, "d").http_status().as_u16(),
            ))
            .is_retryable(),
            "{code}"
        );
    }
}

/// A refusal that is not retryable proves as little: "nothing happened, use a
/// new key" from another service would place a write twice. Whatever a detail of
/// another service says, under whatever ConnectRPC code, the outcome is unknown.
#[test]
fn a_refusal_of_another_service_is_never_final() {
    let writes = [
        CREATE_ORDER,
        "/orders.v1.OrdersService/BatchCreateOrders",
        CREATE_TRIGGER,
        WITHDRAW,
        TRANSFER,
        DUST,
        STRATEGIES,
        CLAIMS,
        "/fees.v1.FeeService/GetSpotFeeRates",
    ];
    for (own, detail) in [
        (LEDGER, ledger("NOT_FOUND")),
        (CREATE_ORDER, orders("INSUFFICIENT_FUNDS")),
        (CREATE_ORDER, orders("ORDER_SEQUENCE_EXHAUSTED")),
        (WITHDRAW, withdraw("WITHDRAWAL_NOT_ACCEPTED")),
        (TRANSFER, transfer("INSUFFICIENT_FUNDS")),
        (CLAIMS, claims("CLAIM_UNAVAILABLE")),
        (ALERTS, alerts("ALERT_NOT_FOUND")),
        (
            "/marketdata.v1.MarketDataService/GetTrades",
            market_data("UNKNOWN_SYMBOL"),
        ),
    ] {
        let code = crate::errors::typed_detail_code(&detail).expect("code");
        for connect in [
            ErrorCode::NotFound,
            ErrorCode::FailedPrecondition,
            ErrorCode::InvalidArgument,
            ErrorCode::Aborted,
            ErrorCode::AlreadyExists,
            ErrorCode::PermissionDenied,
            ErrorCode::Unauthenticated,
            ErrorCode::ResourceExhausted,
            ErrorCode::Unimplemented,
            ErrorCode::Internal,
        ] {
            let case = format!("{code} {connect:?}");
            if !matches!(connect, ErrorCode::ResourceExhausted | ErrorCode::Internal) {
                let err = answer_to(own, connect, detail.clone());
                assert!(!err.mutation_outcome_unknown(), "{case} {own}: {err:?}");
                assert!(!err.is_retryable(), "{case} {own}: {err:?}");
            }
            for path in writes {
                if crate::errors::path_package(path) == crate::errors::path_package(own) {
                    continue;
                }
                let err = answer_to(path, connect, detail.clone());
                assert!(
                    matches!(&err, Error::Server { code: Some(kept), .. } if *kept == code),
                    "{case} {path}: {err:?}"
                );
                assert!(
                    err.mutation_outcome_unknown() && !err.is_retryable(),
                    "{case} {path}: {err:?}"
                );
            }
        }
    }
}

/// Beside a detail that speaks for the call, another service's is passed over,
/// in either order: the called service's own refusal, and an authentication
/// detail, which every service answers. A detail this SDK does not decode is
/// another service's by its type name.
#[test]
fn a_detail_that_speaks_for_the_call_decides() {
    use crate::proto::auth::v1::{AuthErrorCode, AuthErrorDetail};
    let auth = detail(
        "auth.v1.AuthErrorDetail",
        &AuthErrorDetail {
            code: AuthErrorCode::AUTH_API_KEY_NOT_ACCEPTED.into(),
            ..Default::default()
        },
    );
    for (connect, own, unknown, retryable) in [
        (
            ErrorCode::FailedPrecondition,
            orders("INSUFFICIENT_FUNDS"),
            false,
            false,
        ),
        (
            ErrorCode::ResourceExhausted,
            orders("ORDER_SEQUENCE_EXHAUSTED"),
            false,
            false,
        ),
        (
            ErrorCode::Unavailable,
            orders("PAIR_BACKLOGGED"),
            false,
            true,
        ),
        (
            ErrorCode::FailedPrecondition,
            orders("ORDER_CREATE_OUTCOME_UNKNOWN"),
            true,
            false,
        ),
        (ErrorCode::PermissionDenied, auth, false, false),
    ] {
        let foreign = ledger("NOT_FOUND");
        for details in [
            vec![own.clone()],
            vec![own.clone(), foreign.clone()],
            vec![foreign.clone(), own.clone()],
        ] {
            let mut err = ConnectError::new(connect, "d");
            for detail in details {
                err = err.with_detail(detail);
            }
            let status = err.http_status().as_u16();
            let err = map_connect_error(called(answered(err, status), CREATE_ORDER));
            assert_eq!(err.mutation_outcome_unknown(), unknown, "{err:?}");
            assert_eq!(err.is_retryable(), retryable, "{err:?}");
        }
    }
    let newer = ErrorDetail {
        type_url: "newer.v1.ErrorDetail".into(),
        value: Some("CAU".into()),
        debug: None,
    };
    let err = answer_to(CREATE_ORDER, ErrorCode::NotFound, newer);
    assert!(err.mutation_outcome_unknown(), "{err:?}");
}

/// Any other market data or order book code reads by its ConnectRPC status,
/// and the error names it: a refused field, whose request validation detail
/// comes first, included.
#[test]
fn market_read_refusals_name_their_code() {
    let err = connect_with(ErrorCode::NotFound, &[order_book("UNKNOWN_SYMBOL")], false);
    assert_eq!(
        reading(&err),
        (Some("UNKNOWN_SYMBOL".to_owned()), false, false),
        "{err:?}"
    );
    let err = connect_with(ErrorCode::Internal, &[market_data("INTERNAL_ERROR")], false);
    assert_eq!(
        reading(&err),
        (Some("INTERNAL_ERROR".to_owned()), true, false),
        "{err:?}"
    );
    // `buf.validate.Violations`: `depth` breaks `enum.not_in`.
    let violations = ErrorDetail {
        type_url: "buf.validate.Violations".to_owned(),
        value: Some(
            STANDARD_NO_PAD.encode(b"\x0a\x18\x12\x0benum.not_in\x2a\x09\x0a\x07\x12\x05depth"),
        ),
        debug: None,
    };
    let err = connect_with(
        ErrorCode::InvalidArgument,
        &[violations, market_data("INVALID_DEPTH")],
        false,
    );
    assert!(
        matches!(&err, Error::Api { code, violations, .. }
            if code == "INVALID_DEPTH" && violations.len() == 1 && violations[0].field_path == "depth"),
        "{err:?}"
    );
}

/// A withdrawal or internal transfer whose time limit passed before it was
/// committed moved no funds in this attempt: a refusal to send again with the
/// same request and idempotency key, over ConnectRPC (`deadline_exceeded`,
/// HTTP 504) and REST (HTTP 503) alike.
#[test]
fn a_late_withdrawal_or_transfer_is_sent_again_with_the_same_request() {
    let body = |detail: &ErrorDetail, message: &str| {
        serde_json::json!({
            "code": "deadline_exceeded",
            "message": message,
            "details": [{"type": detail.type_url, "value": detail.value}],
        })
        .to_string()
    };
    for (path, late) in [
        (WITHDRAW, withdraw("REQUEST_DEADLINE_EXCEEDED")),
        (
            "/chain.withdraw.v1.AutoWithdrawService/SetAutoWithdrawRule",
            withdraw("REQUEST_DEADLINE_EXCEEDED"),
        ),
        (TRANSFER, transfer("REQUEST_DEADLINE_EXCEEDED")),
        (DUST, transfer("REQUEST_DEADLINE_EXCEEDED")),
    ] {
        for err in [
            rest(503, "REQUEST_DEADLINE_EXCEEDED", path),
            read_answer(504, BodyType::ConnectJson, &body(&late, "late"), path),
        ] {
            let err = err.for_procedure(path);
            assert!(
                matches!(&err, Error::Api { code, .. }
                    if code == crate::order_codes::REQUEST_DEADLINE_EXCEEDED),
                "{path}: {err:?}"
            );
            assert!(err.is_request_deadline_exceeded(), "{path}: {err:?}");
            assert!(
                err.is_retryable() && !err.mutation_outcome_unknown(),
                "{path}: {err:?}"
            );
        }
        // Nothing else about a 504 changes.
        for (case, answer) in [
            (
                "no detail",
                r#"{"code":"deadline_exceeded","message":"REQUEST_DEADLINE_EXCEEDED"}"#.to_owned(),
            ),
            (
                "a problem",
                r#"{"code":"REQUEST_DEADLINE_EXCEEDED","status":504,"detail":"d"}"#.to_owned(),
            ),
            (
                "another code",
                body(&withdraw("INSUFFICIENT_FUNDS"), "late"),
            ),
            (
                "an unknown outcome",
                body(&late, "ORDER_CREATE_OUTCOME_UNKNOWN"),
            ),
        ] {
            let err = read_answer(504, BodyType::ConnectJson, &answer, path).for_procedure(path);
            assert!(
                err.mutation_outcome_unknown() && !err.is_retryable(),
                "{path} {case}: {err:?}"
            );
        }
    }
}

/// A REST 502 problem reads as it always did, with any code: an unknown
/// outcome.
#[test]
fn rest_502_problem_stays_unknown() {
    for (path, code) in [
        (WITHDRAW, "ACCOUNT_SHARD_UNAVAILABLE"),
        (CREATE_ORDER, "PAIR_BACKLOGGED"),
        (ALERTS, "SERVICE_UNAVAILABLE"),
    ] {
        let err = rest(502, code, path);
        assert!(err.mutation_outcome_unknown(), "{path} {code}: {err:?}");
        assert!(!err.is_retryable(), "{path} {code}: {err:?}");
    }
}

/// A code in the contract's form that this SDK doesn't know proves nothing
/// at a 5xx: it could be a write that may have applied.
#[test]
fn unrecognised_rest_code_at_5xx_stays_unknown() {
    for code in ["UNDEFINED_EXAMPLE_CODE", "ADDRESS_UNAVAILABLE"] {
        for path in [WITHDRAW, TRANSFER, CREATE_ORDER, QUICKSWAP] {
            for status in [503, 500] {
                let case = format!("{status} {path} {code}");
                let err = rest(status, code, path);
                assert!(matches!(err, Error::Server { .. }), "{case}: {err:?}");
                assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
                assert!(!err.is_retryable(), "{case}: {err:?}");
            }
        }
    }
}

/// `UNAVAILABLE` from a service with no such code of its own is the status
/// echoed back, not a typed code: an unknown outcome.
#[test]
fn rest_unavailable_echo_stays_unknown() {
    for path in ["/auth.v1.AuthService/Me", WITHDRAW, CLAIMS] {
        let err = rest(503, "UNAVAILABLE", path);
        assert!(err.mutation_outcome_unknown(), "{path}: {err:?}");
        assert!(!err.is_retryable(), "{path}: {err:?}");
    }
}

/// A REST 4xx (other than 401 and 403) whose code is in the contract's form
/// but unknown to this SDK is a definite refusal that keeps the code as
/// sent, never retried blindly.
#[test]
fn unrecognised_rest_code_at_4xx_is_a_definite_refusal() {
    {
        let code = "UNDEFINED_EXAMPLE_CODE";
        for path in [GET_TRIGGER, CREATE_ORDER, STRATEGIES] {
            for status in [409, 400, 404, 412, 422] {
                let case = format!("{status} {path} {code}");
                let err = rest(status, code, path);
                assert!(
                    matches!(&err, Error::Api { code: found, .. } if found == code),
                    "{case}: {err:?}"
                );
                assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
                assert!(!err.is_retryable(), "{case}: {err:?}");
            }
        }
    }
    let err = rest(409, "ADDRESS_CONFLICT", QUICKSWAP);
    assert!(
        matches!(&err, Error::Api { code, .. } if code == "ADDRESS_CONFLICT"),
        "{err:?}"
    );
    assert!(
        !err.mutation_outcome_unknown() && !err.is_retryable(),
        "{err:?}"
    );
}

/// Over REST the request path names the service, and only that service's
/// codes are typed (trigger calls answer with the orders codes). A code it
/// does not define proves nothing at a 5xx, even when another service
/// defines it: a money write stays an unknown outcome.
#[test]
fn rest_5xx_code_the_paths_service_does_not_define_is_unknown() {
    for (path, code) in [
        (CREATE_ORDER, "CONFLICT"),
        (CREATE_TRIGGER, "CONFLICT"),
        (CREATE_ORDER, "ACCOUNT_SHARD_UNAVAILABLE"),
        (CREATE_TRIGGER, "BATCH_OUTCOME_UNAVAILABLE"),
        (WITHDRAW, "QUOTE_UNAVAILABLE"),
        (WITHDRAW, "ADDRESS_UNAVAILABLE"),
        (TRANSFER, "QUOTE_UNAVAILABLE"),
        (TRANSFER, "ADDRESS_UNAVAILABLE"),
        (WITHDRAW, "PAIR_BACKLOGGED"),
        (WITHDRAW, "OVERLOADED"),
        (TRANSFER, "FEE_UNAVAILABLE"),
        ("/auth.v1.AuthService/Me", "PAIR_BACKLOGGED"),
        (
            "/fees.v1.FeeService/GetFeeSchedule",
            "ACCOUNT_SHARD_UNAVAILABLE",
        ),
        ("/not-a-procedure", "PAIR_BACKLOGGED"),
    ] {
        for status in [503, 500] {
            let case = format!("{status} {path} {code}");
            let err = rest(status, code, path);
            assert!(matches!(err, Error::Server { .. }), "{case}: {err:?}");
            assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
        }
    }
}

const DUST: &str = "/transfer.v1.DustConversionService/CreateDustConversion";
const CLAIMS_STATUS: &str = "/claims.v1.ClaimsService/GetDailyClaimStatus";

/// A code that is retryable by its contract is retryable only from the
/// service that defines it: over REST the request path names the service
/// (trigger calls answer with the orders codes). From another service it is
/// a code that service does not define, a definite refusal at a 4xx.
#[test]
fn rest_retryable_code_is_retryable_only_from_its_own_service() {
    for (status, code, path, retryable) in [
        (400, "ACCOUNT_REPAIRING", CREATE_ORDER, true),
        (400, "ACCOUNT_REPAIRING", GET_TRIGGER, true),
        (400, "ACCOUNT_REPAIRING", WITHDRAW, false),
        (400, "ACCOUNT_REPAIRING", TRANSFER, false),
        (400, "REQUEST_DEADLINE_EXCEEDED", CREATE_TRIGGER, true),
        (400, "REQUEST_DEADLINE_EXCEEDED", WITHDRAW, true),
        (400, "REQUEST_DEADLINE_EXCEEDED", TRANSFER, true),
        (400, "REQUEST_DEADLINE_EXCEEDED", CLAIMS, false),
        (400, "REQUEST_TIMESTAMP_AHEAD", CREATE_ORDER, true),
        (400, "REQUEST_TIMESTAMP_AHEAD", GET_TRIGGER, true),
        (400, "REQUEST_TIMESTAMP_AHEAD", WITHDRAW, false),
        (429, "DUST_BUSY", DUST, true),
        (429, "DUST_BUSY", CREATE_ORDER, false),
        (429, "DUST_BUSY", WITHDRAW, false),
        (400, "PRICE_UNAVAILABLE", CREATE_ORDER, false),
        (400, "PRICE_UNAVAILABLE", WITHDRAW, false),
        (400, "CLAIM_TEMPORARILY_UNAVAILABLE", CLAIMS_STATUS, true),
        (400, "CLAIM_TEMPORARILY_UNAVAILABLE", CREATE_ORDER, false),
        (400, "CLAIM_TEMPORARILY_UNAVAILABLE", TRANSFER, false),
    ] {
        let case = format!("{status} {path} {code}");
        let err = rest(status, code, path);
        assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
        assert_eq!(err.is_retryable(), retryable, "{case}: {err:?}");
    }
}

/// A REST problem with a generic code of the called service is an unknown
/// outcome before any other reading, at any status: a 401 or 403 does not
/// make it an authentication or permission refusal, a 501 not an
/// unimplemented call, and a 4xx not a definite refusal. `INTERNAL_ERROR`
/// with field violations at a 500 is an unknown outcome too.
#[test]
fn rest_generic_code_reads_before_every_shortcut() {
    for (path, code) in [
        (CREATE_ORDER, "UNAVAILABLE"),
        (CREATE_ORDER, "UPSTREAM_ERROR"),
        (GET_TRIGGER, "UNAVAILABLE"),
        (CREATE_ORDER, "INTERNAL_ERROR"),
        (CREATE_TRIGGER, "INTERNAL_ERROR"),
        (WITHDRAW, "SERVICE_UNAVAILABLE"),
        (WITHDRAW, "INTERNAL_ERROR"),
        (TRANSFER, "SERVICE_UNAVAILABLE"),
        (TRANSFER, "INTERNAL_ERROR"),
        (CLAIMS, "INTERNAL_ERROR"),
        (SWAP, "SERVICE_UNAVAILABLE"),
        (AI, "SERVICE_UNAVAILABLE"),
        (STRATEGIES, "SERVICE_UNAVAILABLE"),
    ] {
        for status in [401, 403, 501, 400, 409, 412, 422, 500, 503] {
            let case = format!("{status} {path} {code}");
            let err = rest(status, code, path);
            assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
        }
    }
    let body = serde_json::json!({
        "code": "INTERNAL_ERROR",
        "detail": "d",
        "violations": [{"field": "price", "description": "bad"}],
    })
    .to_string();
    for path in [CREATE_ORDER, WITHDRAW, TRANSFER] {
        let err = classify_failed_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            BodyType::Json,
            body.as_bytes(),
            path,
        )
        .expect("classified");
        let err = map_connect_error(answered(err, 500));
        assert!(
            err.mutation_outcome_unknown() && !err.is_retryable(),
            "{path}: {err:?}"
        );
    }
}

/// The claims service's `CONFLICT` is retryable only at HTTP 409.
#[test]
fn rest_claims_conflict_is_retryable_only_at_409() {
    for (status, retryable) in [(409, true), (400, false), (412, false)] {
        let err = rest(status, "CONFLICT", CLAIMS);
        assert!(!err.mutation_outcome_unknown(), "{status}: {err:?}");
        assert_eq!(err.is_retryable(), retryable, "{status}: {err:?}");
    }
}

const FINAL_RESOURCE_CODES: [&str; 5] = [
    "ORDER_SEQUENCE_EXHAUSTED",
    "TRIGGER_FIRE_LIMIT_REACHED",
    "QUICKSWAP_CAPACITY_REACHED",
    "ACCOUNT_RESERVATION_LIMIT_REACHED",
    "TRIGGER_LIMIT_EXCEEDED",
];

/// The orders resource limits the contract marks not retryable are a
/// definite `Error::Api` that is not retryable at every REST status, when the
/// orders or triggers service answers. From another service they are codes
/// it does not define: a definite refusal at a 4xx, an unknown outcome at a
/// 5xx.
#[test]
fn rest_final_resource_limits_are_definite_from_orders() {
    for code in FINAL_RESOURCE_CODES {
        let want = format!("ERROR_CODE_{code}");
        for path in [CREATE_ORDER, CREATE_TRIGGER, GET_TRIGGER] {
            for status in [
                400, 401, 403, 404, 409, 412, 422, 429, 500, 501, 502, 503, 504,
            ] {
                let case = format!("{status} {path} {code}");
                let err = rest(status, code, path);
                assert!(
                    matches!(&err, Error::Api { code, .. } if *code == want),
                    "{case}: {err:?}"
                );
                assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
                assert!(!err.is_retryable(), "{case}: {err:?}");
            }
        }
        for path in [WITHDRAW, TRANSFER] {
            for status in [400, 409, 429] {
                let case = format!("{status} {path} {code}");
                let err = rest(status, code, path);
                assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
                assert!(!err.is_retryable(), "{case}: {err:?}");
            }
            for status in [500, 501, 503, 504] {
                let case = format!("{status} {path} {code}");
                let err = rest(status, code, path);
                assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
                assert!(!err.is_retryable(), "{case}: {err:?}");
            }
        }
    }
}

/// A ConnectRPC answer whose orders detail names one of those limits is the
/// same definite `Error::Api` under every ConnectRPC code, a deadline at a
/// 504 included, unless a generic code comes with it.
#[test]
fn connect_final_resource_limits_are_definite_under_every_code() {
    use base64::Engine as _;
    for code in FINAL_RESOURCE_CODES {
        let want = format!("ERROR_CODE_{code}");
        let value = base64::engine::general_purpose::STANDARD.encode(
            crate::proto::orders::v1::ErrorDetail {
                code: crate::proto::orders::v1::ErrorCode::from_proto_name(&want)
                    .expect(code)
                    .into(),
                ..Default::default()
            }
            .encode_to_vec(),
        );
        for connect in [
            "canceled",
            "unknown",
            "invalid_argument",
            "deadline_exceeded",
            "not_found",
            "already_exists",
            "permission_denied",
            "resource_exhausted",
            "failed_precondition",
            "aborted",
            "out_of_range",
            "unimplemented",
            "internal",
            "unavailable",
            "data_loss",
            "unauthenticated",
        ] {
            let connect_code: ErrorCode = connect.parse().expect(connect);
            let mapped = map_connect_error(answered(
                ConnectError::new(connect_code, "refused").with_detail(orders(code)),
                connect_code_http_status(connect_code),
            ));
            let case = format!("{connect} {code}");
            assert!(
                matches!(&mapped, Error::Api { code, .. } if *code == want),
                "{case}: {mapped:?}"
            );
            assert!(
                !mapped.mutation_outcome_unknown() && !mapped.is_retryable(),
                "{case}"
            );
        }
        // A deadline answered at 504 through the transport.
        let body = serde_json::json!({
            "code": "deadline_exceeded",
            "message": "m",
            "details": [{"type": "orders.v1.ErrorDetail", "value": value}],
        })
        .to_string();
        let mapped = read_answer(504, BodyType::ConnectJson, &body, CREATE_ORDER);
        assert!(
            matches!(&mapped, Error::Api { code, .. } if *code == want),
            "504 {code}: {mapped:?}"
        );
        assert!(
            !mapped.mutation_outcome_unknown() && !mapped.is_retryable(),
            "504 {code}"
        );
    }
    // A generic code still reads first.
    let mapped = map_connect_error(answered(
        ConnectError::new(ErrorCode::ResourceExhausted, "refused")
            .with_detail(orders("TRIGGER_LIMIT_EXCEEDED"))
            .with_detail(orders("UNAVAILABLE")),
        429,
    ));
    assert!(
        mapped.mutation_outcome_unknown() && !mapped.is_retryable(),
        "{mapped:?}"
    );
}

fn connect_code_http_status(code: ErrorCode) -> u16 {
    ConnectError::new(code, "").http_status().as_u16()
}

/// A code the called service defines, in a REST 409 problem, is a definite
/// refusal that is not retryable, unless the contract says to retry it: a
/// rate code, an orders `ACCOUNT_REPAIRING` or `REQUEST_DEADLINE_EXCEEDED`,
/// an internal transfer `DUST_BUSY`, and the claims service's `CONFLICT` and
/// `CLAIM_TEMPORARILY_UNAVAILABLE`.
#[test]
fn rest_409_typed_code_reads_as_the_contract_says() {
    for (path, code, retryable) in [
        (CREATE_ORDER, "RATE_LIMIT_EXCEEDED", true),
        (CREATE_ORDER, "SYSTEM_RATE_LIMITED", true),
        (CREATE_ORDER, "OVERLOADED", true),
        (CREATE_ORDER, "ACCOUNT_REPAIRING", true),
        (CREATE_TRIGGER, "REQUEST_DEADLINE_EXCEEDED", true),
        (CREATE_ORDER, "PAIR_BACKLOGGED", false),
        (WITHDRAW, "RATE_LIMIT_EXCEEDED", true),
        (WITHDRAW, "IDEMPOTENCY_CONFLICT", false),
        (TRANSFER, "CONFLICT", false),
        (DUST, "DUST_BUSY", true),
        (WITHDRAW, "DUST_BUSY", false),
        (ALERTS, "PRICE_UNAVAILABLE", false),
        (CLAIMS, "CLAIM_TEMPORARILY_UNAVAILABLE", true),
        (CLAIMS, "CONFLICT", true),
        (STRATEGIES, "UNDEFINED_EXAMPLE_CODE", false),
    ] {
        let case = format!("409 {path} {code}");
        let err = rest(409, code, path);
        assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
        assert_eq!(err.is_retryable(), retryable, "{case}: {err:?}");
    }
}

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
const REST_STATUSES: [u16; 12] = [400, 401, 403, 404, 409, 422, 429, 500, 501, 502, 503, 504];

/// A ConnectRPC answer of `code` with `details`, at the HTTP status the
/// code is answered with, with a `Retry-After` when `retry_after`.
fn connect_with(code: ErrorCode, details: &[ErrorDetail], retry_after: bool) -> Error {
    let mut err = ConnectError::new(code, "refused");
    for detail in details {
        err = err.with_detail(detail.clone());
    }
    let status = err.http_status().as_u16();
    let mut headers = http::HeaderMap::new();
    headers.insert(ANSWER_STATUS_HEADER, http::HeaderValue::from(status));
    if retry_after {
        headers.insert(http::header::RETRY_AFTER, http::HeaderValue::from(2));
    }
    err.set_response_headers(headers);
    map_connect_error(err)
}

/// A REST problem with `code` at `status` on `path`, with field violations,
/// a `rateLimit` member and a `Retry-After` as asked.
fn rest_with(status: u16, code: &str, path: &str, extras: (bool, bool, bool)) -> Error {
    let (violations, rate_limit, retry_after) = extras;
    let mut body = serde_json::json!({"code": code, "detail": "d", "status": status});
    if violations {
        body["violations"] =
            serde_json::json!([{"fieldPath": "price", "ruleId": "r", "message": "m"}]);
    }
    if rate_limit {
        body["rateLimit"] = serde_json::json!({"retryAfterMs": "1250"});
    }
    let body = body.to_string();
    let err = classify_failed_response(
        StatusCode::from_u16(status).expect("status"),
        BodyType::Json,
        body.as_bytes(),
        path,
    )
    .expect("classified");
    let mut err = answered(err, status);
    if retry_after {
        let mut headers = err.response_headers().clone();
        headers.insert(http::header::RETRY_AFTER, http::HeaderValue::from(2));
        err.set_response_headers(headers);
    }
    map_connect_error(err)
}

/// Every variant of a REST problem: plain, with field violations, with a
/// `rateLimit` member, and with a `Retry-After`.
const REST_EXTRAS: [(bool, bool, bool); 4] = [
    (false, false, false),
    (true, false, false),
    (false, true, false),
    (false, false, true),
];

fn orders_hinted(code: &str) -> ErrorDetail {
    use crate::proto::orders::v1::{ErrorCode as Code, ErrorDetail as Detail};
    use crate::proto::polyester::ratelimit::v1::RateLimitDetail as Backoff;
    let message = Detail {
        code: Code::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        rate_limit: Some(Backoff {
            retry_after_ms: Some(1250),
            ..Default::default()
        })
        .into(),
        violations: vec![crate::proto::orders::v1::FieldViolation {
            field_path: "price".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    detail("orders.v1.ErrorDetail", &message)
}

fn backoff_detail() -> ErrorDetail {
    use crate::proto::polyester::ratelimit::v1::RateLimitDetail as Backoff;
    detail(
        "polyester.ratelimit.v1.RateLimitDetail",
        &Backoff {
            retry_after_ms: Some(1250),
            ..Default::default()
        },
    )
}

/// Every generic code, from its own service, is an unknown outcome that is
/// not retryable under every ConnectRPC code and at every REST status, with
/// or without a backoff hint, a backoff detail, field violations, another
/// detail or a `Retry-After`.
#[test]
fn generic_codes_are_unknown_under_every_shape() {
    let generic: [(&str, &str, ErrorDetail); 12] = [
        (CREATE_ORDER, "UNAVAILABLE", orders("UNAVAILABLE")),
        (GET_TRIGGER, "UPSTREAM_ERROR", orders("UPSTREAM_ERROR")),
        (CREATE_TRIGGER, "INTERNAL_ERROR", orders("INTERNAL_ERROR")),
        (
            WITHDRAW,
            "SERVICE_UNAVAILABLE",
            withdraw("SERVICE_UNAVAILABLE"),
        ),
        (WITHDRAW, "INTERNAL_ERROR", withdraw("INTERNAL_ERROR")),
        (
            TRANSFER,
            "SERVICE_UNAVAILABLE",
            transfer("SERVICE_UNAVAILABLE"),
        ),
        (TRANSFER, "INTERNAL_ERROR", transfer("INTERNAL_ERROR")),
        (CLAIMS, "INTERNAL_ERROR", claims("INTERNAL_ERROR")),
        (SWAP, "SERVICE_UNAVAILABLE", swap("SERVICE_UNAVAILABLE")),
        (AI, "SERVICE_UNAVAILABLE", ai("SERVICE_UNAVAILABLE")),
        (
            STRATEGIES,
            "SERVICE_UNAVAILABLE",
            strategies("SERVICE_UNAVAILABLE"),
        ),
        (ALERTS, "SERVICE_UNAVAILABLE", alerts("SERVICE_UNAVAILABLE")),
    ];
    for (path, code, typed) in generic {
        let mut shapes = vec![
            vec![typed.clone()],
            vec![backoff_detail(), typed.clone()],
            vec![orders("PAIR_BACKLOGGED"), typed.clone()],
        ];
        if path == CREATE_ORDER || path == GET_TRIGGER || path == CREATE_TRIGGER {
            shapes.push(vec![orders_hinted(code)]);
        }
        for connect in CONNECT_CODES {
            for (index, details) in shapes.iter().enumerate() {
                for retry_after in [false, true] {
                    let case =
                        format!("{code} {connect:?} shape {index} retry-after {retry_after}");
                    let err = connect_with(connect, details, retry_after);
                    assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
                    assert!(!err.is_retryable(), "{case}: {err:?}");
                }
            }
        }
        for status in REST_STATUSES {
            for extras in REST_EXTRAS {
                let case = format!("{status} {path} {code} {extras:?}");
                let err = rest_with(status, code, path, extras);
                assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
                assert!(!err.is_retryable(), "{case}: {err:?}");
            }
        }
    }
}

/// The five final order limits, answered by the orders or triggers service,
/// are a definite refusal that is not retryable under every ConnectRPC code
/// and at every REST status, with or without hints, violations or another
/// detail. From another service they are a code it does not define: a
/// definite refusal at a 4xx, an unknown outcome at a 5xx.
#[test]
fn final_order_codes_under_every_shape() {
    for code in FINAL_RESOURCE_CODES {
        for connect in CONNECT_CODES {
            for (index, details) in [
                vec![orders(code)],
                vec![orders_hinted(code)],
                vec![backoff_detail(), orders(code)],
                vec![orders("PAIR_BACKLOGGED"), orders(code)],
            ]
            .iter()
            .enumerate()
            {
                let case = format!("{code} {connect:?} shape {index}");
                let err = connect_with(connect, details, index == 0);
                assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
                assert!(!err.is_retryable(), "{case}: {err:?}");
            }
        }
        for status in REST_STATUSES {
            for extras in REST_EXTRAS {
                for path in [CREATE_ORDER, CREATE_TRIGGER, GET_TRIGGER] {
                    let case = format!("{status} {path} {code} {extras:?}");
                    let err = rest_with(status, code, path, extras);
                    assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
                    assert!(!err.is_retryable(), "{case}: {err:?}");
                }
                for path in [WITHDRAW, TRANSFER] {
                    let case = format!("{status} {path} {code} {extras:?}");
                    let err = rest_with(status, code, path, extras);
                    if status >= 500 {
                        assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
                    } else if !matches!(status, 401 | 403) {
                        assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
                    }
                    assert!(!err.is_retryable(), "{case}: {err:?}");
                }
            }
        }
    }
}

/// The claims service's `CONFLICT` is retryable only answered `aborted` or
/// HTTP 409, under no other ConnectRPC code or status.
#[test]
fn claims_conflict_under_every_status() {
    for connect in CONNECT_CODES {
        let err = connect_with(connect, &[claims("CONFLICT")], false);
        assert_eq!(
            err.is_retryable(),
            connect == ErrorCode::Aborted,
            "{connect:?}: {err:?}"
        );
    }
    for status in REST_STATUSES {
        let err = rest(status, "CONFLICT", CLAIMS);
        assert_eq!(err.is_retryable(), status == 409, "{status}: {err:?}");
        assert_eq!(
            err.mutation_outcome_unknown(),
            status >= 500 && status != 501,
            "{status}: {err:?}"
        );
    }
}

/// Every code of every service whose detail this SDK reads, answered
/// `aborted` or in a REST 409 problem of its own service: a definite refusal
/// that is not retryable, apart from an explicit or generic unknown outcome,
/// the alert service failing, and the codes the contract says to retry.
#[test]
fn every_code_under_aborted_and_at_409() {
    use buffa::Enumeration;
    fn all<T: Enumeration + 'static>() -> Vec<String> {
        T::values()
            .iter()
            .filter(|code| code.to_i32() != 0)
            .map(|code| code.proto_name().to_owned())
            .collect()
    }
    // (package, its codes, the detail naming a code, its REST path)
    type Service = (
        &'static str,
        Vec<String>,
        fn(&str) -> ErrorDetail,
        Option<&'static str>,
    );
    let services: Vec<Service> = vec![
        (
            "orders.v1",
            all::<crate::proto::orders::v1::ErrorCode>(),
            |c| orders(c.trim_start_matches("ERROR_CODE_")),
            Some(CREATE_ORDER),
        ),
        (
            "chain.withdraw.v1",
            all::<crate::proto::chain::withdraw::v1::ErrorCode>(),
            |c| withdraw(c.trim_start_matches("ERROR_CODE_")),
            Some(WITHDRAW),
        ),
        (
            "transfer.v1",
            all::<crate::proto::transfer::v1::ErrorCode>(),
            |c| transfer(c.trim_start_matches("ERROR_CODE_")),
            Some(DUST),
        ),
        (
            "ledger.read.v1",
            all::<crate::proto::ledger::read::v1::ErrorCode>(),
            |c| ledger(c.trim_start_matches("ERROR_CODE_")),
            Some(LEDGER),
        ),
        (
            "alerts.v1",
            all::<crate::proto::alerts::v1::ErrorCode>(),
            alerts,
            Some(ALERTS),
        ),
        (
            "claims.v1",
            all::<crate::proto::claims::v1::ErrorCode>(),
            |c| claims(c.trim_start_matches("ERROR_CODE_")),
            Some(CLAIMS),
        ),
        (
            "ai.v1",
            all::<crate::proto::ai::v1::ErrorCode>(),
            ai,
            Some(AI),
        ),
        (
            "strategies.v1",
            all::<crate::proto::strategies::v1::ErrorCode>(),
            strategies,
            Some(STRATEGIES),
        ),
        (
            "swap.v1",
            all::<crate::proto::swap::v1::ErrorCode>(),
            swap,
            Some(SWAP),
        ),
        (
            "notifications.v1",
            all::<crate::proto::notifications::v1::ErrorCode>(),
            notifications,
            Some(NOTIFICATIONS),
        ),
        (
            "marketoverview.v1",
            all::<crate::proto::marketoverview::v1::ErrorCode>(),
            |c| market_overview(c.trim_start_matches("ERROR_CODE_")),
            Some(OVERVIEW),
        ),
        (
            "marketdata.v1",
            all::<crate::proto::marketdata::v1::ErrorCode>(),
            market_data,
            Some("/marketdata.v1.MarketDataService/GetPriceBand"),
        ),
        (
            "orderbook.v1",
            all::<crate::proto::orderbook::v1::ErrorCode>(),
            order_book,
            Some("/orderbook.v1.OrderbookService/GetOrderBook"),
        ),
    ];
    // The generic codes, each from its own service.
    let generic = |package: &str, name: &str| {
        matches!(
            (package, name),
            ("orders.v1", "UPSTREAM_ERROR" | "UNAVAILABLE")
                | (
                    "orders.v1" | "chain.withdraw.v1" | "transfer.v1" | "claims.v1",
                    "INTERNAL_ERROR"
                )
                | (
                    "chain.withdraw.v1"
                        | "transfer.v1"
                        | "swap.v1"
                        | "ai.v1"
                        | "strategies.v1"
                        | "alerts.v1",
                    "SERVICE_UNAVAILABLE"
                )
                | (
                    "chain.withdraw.v1",
                    "CONFLICT"
                        | "FUNDS_LOCK_CONFLICT"
                        | "WITHDRAWAL_UNRESOLVED"
                        | "ACCOUNT_SHARD_UNAVAILABLE"
                        | "CAPITAL_VIEW_UNAVAILABLE"
                        | "DESTINATION_VALIDATION_UNAVAILABLE"
                        | "FEE_UNAVAILABLE"
                        | "STEP_UP_UNAVAILABLE"
                        | "SUPPLY_UNAVAILABLE"
                )
                | (
                    "transfer.v1",
                    "FUNDS_LOCK_CONFLICT"
                        | "ACCOUNT_SHARD_UNAVAILABLE"
                        | "CAPITAL_VIEW_UNAVAILABLE"
                        | "STEP_UP_UNAVAILABLE"
                )
        )
    };
    // The rate codes, which read as a rate refusal by name.
    let rate_code = |name: &str| {
        matches!(
            name,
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
    };
    for (package, codes, typed, path) in services {
        for code in codes {
            let name = code.trim_start_matches("ERROR_CODE_");
            let unknown = name.ends_with("_OUTCOME_UNKNOWN") || generic(package, name);
            let rate = rate_code(name) && package == "orders.v1" || name == "RATE_LIMIT_EXCEEDED";
            let retry = !unknown
                && (rate
                    || (package == "orders.v1"
                        && matches!(
                            name,
                            "ACCOUNT_REPAIRING"
                                | "REQUEST_DEADLINE_EXCEEDED"
                                | "REQUEST_TIMESTAMP_AHEAD"
                                // Retryable whatever status carries them, as
                                // the orders codes only: withdraw's and
                                // internal transfers' CAPITAL_VIEW_UNAVAILABLE
                                // is an unknown outcome.
                                | "BORROW_CAPACITY_UNAVAILABLE"
                                | "INDEX_PRICE_STALE"
                                | "LENDING_POOL_UNAVAILABLE"
                                | "CAPITAL_VIEW_UNAVAILABLE"
                        ))
                    || (matches!(package, "chain.withdraw.v1" | "transfer.v1")
                        && name == "REQUEST_DEADLINE_EXCEEDED")
                    || (package == "transfer.v1" && name == "DUST_BUSY")
                    || (package == "claims.v1"
                        && matches!(name, "CONFLICT" | "CLAIM_TEMPORARILY_UNAVAILABLE")));
            let connect_retry = retry || (package == "alerts.v1" && name == "PRICE_UNAVAILABLE");
            let err = connect_with(ErrorCode::Aborted, &[typed(&code)], false);
            let case = format!("aborted {package} {code}");
            assert_eq!(err.mutation_outcome_unknown(), unknown, "{case}: {err:?}");
            assert_eq!(err.is_retryable(), connect_retry, "{case}: {err:?}");
            if let Some(path) = path {
                // A REST rate code reads as a rate refusal whichever service
                // answers it, so only its own service's rate code counts.
                let rest_rate = rate_code(name);
                let err = rest(409, name, path);
                let case = format!("409 {path} {name}");
                assert_eq!(err.mutation_outcome_unknown(), unknown, "{case}: {err:?}");
                assert_eq!(err.is_retryable(), retry || rest_rate, "{case}: {err:?}");
            }
        }
    }
}

/// An HTTP 408 whose body names no ConnectRPC code reads by its status as
/// connect-go and the other SDKs read it, `unknown`, not `deadline_exceeded`
/// (connectrpc's own table): an answer that proves nothing, never the call's
/// deadline.
#[test]
fn undecodable_408_reads_as_unknown() {
    let detail = orders("BAD_PRICE");
    let details = serde_json::json!([{"type": detail.type_url, "value": detail.value}]);
    // A JSON body that is no ConnectRPC error reads by its status alone, its
    // details and code unread: a server failure, not the call's deadline.
    let by_status = [
        (
            BodyType::Json,
            serde_json::json!({"message": "slow", "details": details}),
        ),
        (
            BodyType::Json,
            serde_json::json!({"code": "internal", "message": "slow"}),
        ),
    ];
    for (body_type, body) in by_status {
        let case = format!("{body_type:?} {body}");
        let err = read_answer(408, body_type, &body.to_string(), CREATE_ORDER);
        assert!(
            matches!(err, Error::Server { code: None, .. }),
            "{case}: {err:?}"
        );
        assert_eq!(reading(&err), (None, true, false), "{case}: {err:?}");
    }
    // A ConnectRPC error body with no code, or with only a placeholder code
    // that names none, keeps its message and details, read under `unknown`.
    let expected = map_connect_error(answered(
        ConnectError::new(ErrorCode::Unknown, "slow").with_detail(detail.clone()),
        408,
    ));
    for body in [
        serde_json::json!({"message": "slow", "details": details}),
        serde_json::json!({"code": "ERROR_CODE_UNSPECIFIED", "message": "slow", "details": details}),
    ] {
        let err = read_answer(408, BodyType::ConnectJson, &body.to_string(), CREATE_ORDER);
        assert_eq!(format!("{err:?}"), format!("{expected:?}"), "{body}");
    }
    // A null detail beside a typed one still makes a malformed answer, as at
    // any status.
    let typed = serde_json::json!({"type": detail.type_url, "value": detail.value});
    let body = serde_json::json!({"message": "slow", "details": [null, typed]}).to_string();
    let err = read_answer(408, BodyType::ConnectJson, &body, CREATE_ORDER);
    assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
}

/// A REST create without an order, and a REST batch create without items,
/// answer 400 `VALIDATION_ERROR` naming the field and rule: they read as
/// ConnectRPC answers them, and as the SDK's own refusal of an empty batch
/// names it, `ERROR_CODE_VALIDATION_ERROR` with that one violation.
#[test]
fn rest_create_without_an_order_or_items_reads_as_validation() {
    for (path, field, rule) in [
        (CREATE_ORDER, "order", "required"),
        (
            "/orders.v1.OrdersService/BatchCreateOrders",
            "items",
            "min_items",
        ),
    ] {
        let body = serde_json::json!({
            "code": "VALIDATION_ERROR",
            "status": 400,
            "detail": "d",
            "violations": [{"fieldPath": field, "ruleId": rule, "message": "m"}],
        })
        .to_string();
        let err = map_connect_error(answered(
            classify_failed_response(
                StatusCode::BAD_REQUEST,
                BodyType::Json,
                body.as_bytes(),
                path,
            )
            .expect("classified"),
            400,
        ));
        match &err {
            Error::Api {
                code, violations, ..
            } => {
                assert_eq!(code, "ERROR_CODE_VALIDATION_ERROR", "{path}");
                assert_eq!(
                    violations
                        .iter()
                        .map(|v| (v.field_path.as_str(), v.rule_id.as_str()))
                        .collect::<Vec<_>>(),
                    [(field, rule)],
                    "{path}"
                );
            }
            other => panic!("{path}: {other:?}"),
        }
        assert!(
            !err.is_retryable() && !err.mutation_outcome_unknown(),
            "{path}"
        );
    }
}

/// The price band read's REST route, `GET /v1/spot/markets/{symbol}/price-band`,
/// answers its unavailable codes at 503 ("Retry after a second."): through the
/// transport, as over its ConnectRPC procedure, a refusal that changed
/// nothing, to retry.
#[tokio::test]
async fn rest_price_band_route_unavailable_is_a_refusal_to_retry() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const ROUTE: &str = "/v1/spot/markets/BTC-USDT/price-band";
    for code in ["PRICE_BAND_STALE", "PRICE_BAND_UNKNOWN"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body = serde_json::json!({"code": code, "status": 503, "detail": "d"}).to_string();
        tokio::spawn(async move {
            // Other processes probe local ports: answer only the route's GET.
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = vec![0u8; 4096];
                let n = stream.read(&mut head).await.unwrap_or(0);
                if !head[..n].starts_with(format!("GET {ROUTE} ").as_bytes()) {
                    continue;
                }
                let answer = format!(
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/problem+json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
                return;
            }
        });
        let request = Request::builder()
            .method("GET")
            .uri(format!("http://{addr}{ROUTE}"))
            .body(connectrpc::client::full_body(Bytes::new()))
            .unwrap();
        let err = GatewayTransport::new(HttpClient::plaintext())
            .send(request)
            .await
            .expect_err("a 503 is refused");
        let err = map_connect_error(err);
        assert!(
            err.is_retryable() && !err.mutation_outcome_unknown(),
            "{code}: {err:?}"
        );
    }
}

/// A refused session reads the same over REST and ConnectRPC: the same
/// variant and the same auth code, never retryable and never an unknown
/// outcome. `AUTH_SESSION_ENDED` is answered HTTP 401, and
/// `AUTH_AUTHENTICATION_REQUIRED` too (REST `UNAUTHENTICATED`).
#[test]
fn a_refused_session_reads_the_same_over_rest_and_connect() {
    use crate::proto::auth::v1::{AuthErrorCode, AuthErrorDetail};
    for (rest_code, auth_code) in [
        ("AUTH_SESSION_ENDED", AuthErrorCode::AUTH_SESSION_ENDED),
        (
            "UNAUTHENTICATED",
            AuthErrorCode::AUTH_AUTHENTICATION_REQUIRED,
        ),
    ] {
        let over_rest = rest(401, rest_code, "/auth.v1.AuthService/ListSessions");
        let detail = AuthErrorDetail {
            code: auth_code.into(),
            message: "ended".into(),
            ..Default::default()
        };
        let over_connect = map_connect_error(
            ConnectError::new(ErrorCode::Unauthenticated, "ended").with_detail(
                ErrorDetail::from_message("auth.v1.AuthErrorDetail", &detail),
            ),
        );
        assert_eq!(
            std::mem::discriminant(&over_rest),
            std::mem::discriminant(&over_connect),
            "{rest_code}: REST {over_rest:?}, ConnectRPC {over_connect:?}"
        );
        assert_eq!(
            over_connect.auth_code(),
            Some(auth_code),
            "{over_connect:?}"
        );
        assert_eq!(over_rest.auth_code(), Some(auth_code), "{over_rest:?}");
        for err in [&over_rest, &over_connect] {
            assert!(!err.is_retryable(), "{err:?}");
            assert!(!err.mutation_outcome_unknown(), "{err:?}");
        }
    }
}

/// Swap `INTERNAL_ERROR` (20, ConnectRPC `internal`) changed nothing, as its
/// contract says: no Swap was created, reserved or canceled. A definite
/// failure, not retryable, never an unknown outcome.
#[cfg(feature = "swap")]
#[test]
fn swap_internal_error_is_a_definite_failure() {
    use crate::proto::swap::v1::{ErrorCode as SwapErrorCode, ErrorDetail as SwapErrorDetail};
    let detail = SwapErrorDetail {
        code: SwapErrorCode::INTERNAL_ERROR.into(),
        ..Default::default()
    };
    let err = map_connect_error(
        ConnectError::new(ErrorCode::Internal, "unexpected error")
            .with_detail(ErrorDetail::from_message("swap.v1.ErrorDetail", &detail)),
    );
    assert!(!err.mutation_outcome_unknown(), "{err:?}");
    assert!(!err.is_retryable(), "{err:?}");
}

/// The orders codes 351, 356, 357 and 360, from the orders or triggers
/// service, are retryable whatever status carries them: under every
/// ConnectRPC code, `permission_denied` and `unauthenticated` included, and
/// at every REST 4xx, 401 and 403 included. A 503 is a refusal to retry
/// later; 500, 502 and 504 stay an unknown outcome, never retried, and 501 a
/// route the server lacks. `ACCOUNT_REPAIRING`, `REQUEST_DEADLINE_EXCEEDED`
/// and `REQUEST_TIMESTAMP_AHEAD` read the same at 401 and 403.
#[test]
fn any_status_order_codes_under_every_status() {
    for code in [
        "BORROW_CAPACITY_UNAVAILABLE",
        "INDEX_PRICE_STALE",
        "LENDING_POOL_UNAVAILABLE",
        "CAPITAL_VIEW_UNAVAILABLE",
    ] {
        for connect in CONNECT_CODES {
            let case = format!("{code} {connect:?}");
            let err = connect_with(connect, &[orders(code)], false);
            assert!(err.is_retryable(), "{case}: {err:?}");
            assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
        }
        for status in REST_STATUSES {
            for path in [CREATE_ORDER, CREATE_TRIGGER] {
                let case = format!("{status} {path} {code}");
                let err = rest(status, code, path);
                let unknown = matches!(status, 500 | 502 | 504);
                assert_eq!(err.mutation_outcome_unknown(), unknown, "{case}: {err:?}");
                assert_eq!(
                    err.is_retryable(),
                    !unknown && status != 501,
                    "{case}: {err:?}"
                );
            }
        }
    }
    for code in [
        "ACCOUNT_REPAIRING",
        "REQUEST_DEADLINE_EXCEEDED",
        "REQUEST_TIMESTAMP_AHEAD",
    ] {
        for status in [401, 403] {
            for path in [CREATE_ORDER, CREATE_TRIGGER] {
                let case = format!("{status} {path} {code}");
                let err = rest(status, code, path);
                assert!(err.is_retryable(), "{case}: {err:?}");
                assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
            }
        }
    }
    // From another service, a code of the same name keeps that service's
    // reading: a withdraw refusal at 403 is no retryable orders code.
    let err = rest(403, "CAPITAL_VIEW_UNAVAILABLE", WITHDRAW);
    assert!(!err.is_retryable(), "{err:?}");
}

/// The rate limiter could not decide: the contract says that proves neither
/// that the write failed nor that it succeeded, on either transport.
#[test]
fn rate_limit_authority_failure_is_an_unknown_outcome() {
    use crate::proto::polyester::ratelimit::v1::{FailureReason, RateLimitDetail};
    let code = "RATE_LIMIT_AUTHORITY_UNAVAILABLE";
    let typed = detail(
        "polyester.ratelimit.v1.RateLimitDetail",
        &RateLimitDetail {
            reason: FailureReason::AUTHORITY_UNAVAILABLE.into(),
            operation_id: "orders.create".into(),
            ..Default::default()
        },
    );
    for (case, err) in [
        (
            "rest",
            rest_with(503, code, CREATE_ORDER, (false, false, true)),
        ),
        (
            "connect",
            connect_with(ErrorCode::Unavailable, &[typed], true),
        ),
    ] {
        assert!(matches!(err, Error::Server { .. }), "{case}: {err:?}");
        assert_eq!(
            reading(&err),
            (Some(code.to_owned()), true, false),
            "{case}: {err:?}"
        );
        assert_eq!(err.retry_after(), Some(2.0), "{case}: {err:?}");
        assert_eq!(err.answer().map(|a| a.status), Some(503), "{case}: {err:?}");
    }
}

/// `ATTACHED_RISK_NOT_SUPPORTED` is the same not-implemented refusal on both
/// transports, and keeps its code.
#[test]
fn unsupported_attached_risk_is_not_implemented() {
    let connect = |code: &str| connect_with(ErrorCode::Unimplemented, &[orders(code)], false);
    for (case, err) in [
        (
            "rest",
            rest(501, "ATTACHED_RISK_NOT_SUPPORTED", CREATE_ORDER),
        ),
        ("connect", connect("ATTACHED_RISK_NOT_SUPPORTED")),
    ] {
        assert!(err.is_not_implemented(), "{case}: {err:?}");
        assert_eq!(
            err.auth_error_code(),
            Some("ERROR_CODE_ATTACHED_RISK_NOT_SUPPORTED"),
            "{case}: {err:?}"
        );
        assert!(
            !err.mutation_outcome_unknown() && !err.is_retryable(),
            "{case}: {err:?}"
        );
    }
    // A code that says to retry keeps saying so whatever ConnectRPC code
    // carries it.
    let err = connect("ACCOUNT_REPAIRING");
    assert!(err.is_retryable(), "{err:?}");
}

/// A transfer's funds lock that conflicts with an existing or finalized
/// reservation may be the earlier attempt's own: an unknown outcome on a
/// single, batch and dust call, under every status and over both transports.
#[test]
fn transfer_funds_lock_conflict_is_unknown_under_every_status() {
    const BATCH: &str = "/transfer.v1.InternalTransferService/BatchCreateInternalTransfers";
    let code = "FUNDS_LOCK_CONFLICT";
    for connect in CONNECT_CODES {
        let err = connect_with(connect, &[transfer(code)], false);
        assert!(err.mutation_outcome_unknown(), "{connect:?}: {err:?}");
        assert!(!err.is_retryable(), "{connect:?}: {err:?}");
    }
    for path in [TRANSFER, BATCH, DUST] {
        for status in REST_STATUSES {
            let err = rest(status, code, path);
            assert!(err.mutation_outcome_unknown(), "{status} {path}: {err:?}");
            assert!(!err.is_retryable(), "{status} {path}: {err:?}");
        }
    }
}
