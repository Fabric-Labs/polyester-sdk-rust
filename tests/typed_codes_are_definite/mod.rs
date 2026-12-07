//! How a typed contract code reads, through the public services against a
//! local server.
//!
//! The generic codes a service can answer after it already sent a write on
//! (orders `UNAVAILABLE` and `UPSTREAM_ERROR`, withdraw and internal-transfer
//! `SERVICE_UNAVAILABLE`) leave a write's outcome unknown: a write is sent
//! once, and a trigger read retries them. A typed code whose own status is
//! unavailable, answered so by the service that defines it, is definite and
//! retryable; a code newer than this SDK at a REST 4xx is a definite refusal;
//! and a code the called service does not define proves nothing at a 5xx.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok, on_backoff_clock};
use base64::Engine as _;
use buffa::Enumeration as _;
use polyester::codecs::scalars::format_id;
use polyester::models::{
    CreateApiKeyTradingWithdrawParams, CreateInternalTransferParams, CreateOrderParams,
    CreateOrderType, CreateSide, CreateTimeInForce, SubAccountScope,
};
use polyester::proto::triggers::v1::{GetTriggerResponse, Trigger};
use polyester::{AssetAmount, Client, Config, Error, Price, Quantity, QuantityDomain};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const JSON: &str = "application/json";
const PROBLEM: &str = "application/problem+json";

#[derive(Clone, Copy, PartialEq)]
enum Op {
    CreateOrder,
    GetTrigger,
    Withdraw,
    Transfer,
}

impl Op {
    fn path(self) -> &'static str {
        match self {
            Op::CreateOrder => "/orders.v1.OrdersService/CreateOrder",
            Op::GetTrigger => "/triggers.v1.TriggersService/GetTrigger",
            Op::Withdraw => "/chain.withdraw.v1.WithdrawService/CreateTradingWithdraw",
            Op::Transfer => "/transfer.v1.InternalTransferService/CreateInternalTransfer",
        }
    }
}

/// Answer one public call with `status` and `body`; a trigger read gets a
/// success after `fail_for` failures. Returns its error and the requests
/// made to the procedure.
async fn call(
    op: Op,
    status: u16,
    content_type: &'static str,
    body: String,
    fail_for: Option<usize>,
) -> (Option<Error>, usize) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let http = MockHttpServer::spawn(move |req| {
        if req.path != op.path() {
            return HttpScript::NotFound;
        }
        let n = seen.fetch_add(1, Ordering::SeqCst) + 1;
        if fail_for.is_some_and(|limit| n > limit) {
            return connect_proto_ok(&GetTriggerResponse {
                trigger: Trigger {
                    trigger_id: 9,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            });
        }
        HttpScript::Raw {
            status,
            headers: vec![
                ("Content-Type".into(), content_type.into()),
                ("Content-Length".into(), body.len().to_string()),
            ],
            body: body.as_bytes().to_vec(),
        }
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client");
    client
        .catalogs
        .hydrate_spot_config_json(
            json!({"pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8}]}),
        )
        .expect("catalog");
    let amount = || AssetAmount::from_scaled(1, Some(18), QuantityDomain::LedgerE18, Some(7));
    let error = match op {
        Op::CreateOrder => {
            let mut params =
                CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
            params.quantity = Some(
                Quantity::from_scaled(
                    1,
                    Some(8),
                    QuantityDomain::OrderBase,
                    Some("BTC-USDT".into()),
                    Some(1),
                )
                .expect("quantity"),
            );
            params.price = Some(Price::from_ticks(1, Some("BTC-USDT".into())).expect("price"));
            params.time_in_force = Some(CreateTimeInForce::Gtc);
            client.orders.create(params).await.err()
        }
        Op::GetTrigger => client
            .triggers
            .get_by_id(&format_id(9), SubAccountScope::Default)
            .await
            .err(),
        Op::Withdraw => {
            let prepared = client
                .withdraw
                .prepare_api_key_to_funding(CreateApiKeyTradingWithdrawParams {
                    asset_id: 7,
                    amount: amount().expect("amount"),
                    destination_address: String::new(),
                    idempotency_key: "typed-codes".into(),
                    amount_scale: Some(18),
                    deadline_ts_sec: Some(4_000_000_000),
                    nonce: Some(42),
                })
                .expect("prepared");
            client.withdraw.submit_prepared(&prepared).await.err()
        }
        Op::Transfer => client
            .internal_transfers
            .create(CreateInternalTransferParams {
                asset_id: 7,
                quantity: amount().expect("amount"),
                idempotency_key: "typed-codes".into(),
                subaccount_id: SubAccountScope::Main,
                destination_account_id: Some(format_id(9)),
                destination_subaccount_id: None,
                destination_smart_account_address: None,
                quantity_scale: Some(18),
            })
            .await
            .err(),
    };
    (error, calls.load(Ordering::SeqCst))
}

/// A ConnectRPC `unavailable` answer carrying `type_name` with `message`.
fn connect_body<M: buffa::Message>(type_name: &str, message: &M) -> String {
    json!({
        "code": "unavailable",
        "message": "try again",
        "details": [{
            "type": type_name,
            "value": base64::engine::general_purpose::STANDARD.encode(message.encode_to_vec()),
        }],
    })
    .to_string()
}

fn problem_body(status: u16, code: &str) -> String {
    json!({
        "type": "https://polyester.dev/problems/service-unavailable",
        "title": "Service Unavailable",
        "status": status,
        "code": code,
        "detail": "d",
    })
    .to_string()
}

fn orders_body(code: &str) -> String {
    use polyester::proto::orders::v1::{ErrorCode, ErrorDetail};
    let detail = ErrorDetail {
        code: ErrorCode::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    connect_body("orders.v1.ErrorDetail", &detail)
}

fn withdraw_body(code: &str) -> String {
    use polyester::proto::chain::withdraw::v1::{ErrorCode, ErrorDetail};
    let detail = ErrorDetail {
        code: ErrorCode::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    connect_body("chain.withdraw.v1.ErrorDetail", &detail)
}

fn transfer_body(code: &str) -> String {
    use polyester::proto::transfer::v1::{ErrorCode, ErrorDetail};
    let detail = ErrorDetail {
        code: ErrorCode::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    connect_body("transfer.v1.ErrorDetail", &detail)
}

fn server_code(err: &Error) -> Option<&str> {
    match err {
        Error::Server { code, .. } => code.as_deref(),
        _ => None,
    }
}

/// The two generic orders codes, over a ConnectRPC detail and a REST 503
/// problem: a create is sent once and its outcome is unknown, and a trigger
/// read retries them until it succeeds.
#[tokio::test(flavor = "multi_thread")]
async fn generic_orders_codes_leave_a_create_unknown_and_trigger_reads_retry() {
    on_backoff_clock(async {
        for code in ["UNAVAILABLE", "UPSTREAM_ERROR"] {
            let expected = format!("ERROR_CODE_{code}");
            for (shape, content_type, body) in [
                ("connect", JSON, orders_body(code)),
                ("rest", PROBLEM, problem_body(503, code)),
            ] {
                let case = format!("{code}/{shape}");
                let (err, calls) =
                    call(Op::CreateOrder, 503, content_type, body.clone(), None).await;
                let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
                assert_eq!(
                    server_code(&err),
                    Some(expected.as_str()),
                    "{case}: {err:?}"
                );
                assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
                assert!(!err.is_retryable(), "{case}: {err:?}");
                assert_eq!(calls, 1, "{case}: a create is sent once");
                let (err, calls) = call(Op::GetTrigger, 503, content_type, body, Some(2)).await;
                assert!(err.is_none(), "{case}: {err:?}");
                assert_eq!(calls, 3, "{case}: a read succeeds on its third request");
            }
        }
    })
    .await;
}

/// Withdraw and internal-transfer `SERVICE_UNAVAILABLE`, over a ConnectRPC
/// detail and a REST 503 problem: the write is sent once and its outcome is
/// unknown.
#[tokio::test(flavor = "multi_thread")]
async fn fund_movement_service_unavailable_leaves_a_write_unknown() {
    for (op, connect) in [
        (Op::Withdraw, withdraw_body("SERVICE_UNAVAILABLE")),
        (Op::Transfer, transfer_body("SERVICE_UNAVAILABLE")),
    ] {
        for (shape, content_type, body) in [
            ("connect", JSON, connect.clone()),
            ("rest", PROBLEM, problem_body(503, "SERVICE_UNAVAILABLE")),
        ] {
            let case = format!("{}/{shape}", op.path());
            let (err, calls) = call(op, 503, content_type, body, None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert_eq!(
                server_code(&err),
                Some("ERROR_CODE_SERVICE_UNAVAILABLE"),
                "{case}: {err:?}"
            );
            assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
            assert_eq!(calls, 1, "{case}: a write is sent once");
        }
    }
}

/// Every other typed fund-movement code answered as unavailable is definite
/// and retryable, over a ConnectRPC detail and a REST 503 problem alike.
#[tokio::test(flavor = "multi_thread")]
async fn typed_fund_movement_unavailable_codes_are_definite_and_retryable() {
    let mut cases = Vec::new();
    for code in [
        "ACCOUNT_SHARD_UNAVAILABLE",
        "CAPITAL_VIEW_UNAVAILABLE",
        "CHAIN_METADATA_UNAVAILABLE",
        "DESTINATION_VALIDATION_UNAVAILABLE",
        "FEE_UNAVAILABLE",
        "STEP_UP_UNAVAILABLE",
        "SUPPLY_UNAVAILABLE",
    ] {
        cases.push((Op::Withdraw, code, withdraw_body(code)));
    }
    for code in [
        "ACCOUNT_SHARD_UNAVAILABLE",
        "CAPITAL_VIEW_UNAVAILABLE",
        "STEP_UP_UNAVAILABLE",
    ] {
        cases.push((Op::Transfer, code, transfer_body(code)));
    }
    for (op, code, connect) in cases {
        let expected = format!("ERROR_CODE_{code}");
        for (shape, content_type, body) in [
            ("connect", JSON, connect),
            ("rest", PROBLEM, problem_body(503, code)),
        ] {
            let case = format!("{}/{code}/{shape}", op.path());
            let (err, calls) = call(op, 503, content_type, body, None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert!(
                matches!(&err, Error::AdmissionUnavailable { code, .. } if *code == expected),
                "{case}: {err:?}"
            );
            assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(err.is_retryable(), "{case}: {err:?}");
            assert_eq!(calls, 1, "{case}: the SDK never resends a write");
        }
    }
}

/// A trading route that is not configured is final over either path, and a
/// trigger read does not retry it.
#[tokio::test(flavor = "multi_thread")]
async fn account_routing_invalid_stays_final() {
    let code = "ACCOUNT_ROUTING_INVALID";
    for (shape, content_type, body) in [
        ("connect", JSON, orders_body(code)),
        ("rest", PROBLEM, problem_body(503, code)),
    ] {
        for op in [Op::CreateOrder, Op::GetTrigger] {
            let case = format!("{}/{shape}", op.path());
            let (err, calls) = call(op, 503, content_type, body.clone(), Some(2)).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert!(
                matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_ACCOUNT_ROUTING_INVALID"),
                "{case}: {err:?}"
            );
            assert!(
                !err.mutation_outcome_unknown() && !err.is_retryable(),
                "{case}"
            );
            assert_eq!(calls, 1, "{case}");
        }
    }
}

/// A trigger write's version mismatch or a bot pause's ID mismatch, newer
/// than this SDK: as a REST 409 problem, and as a ConnectRPC `aborted` detail
/// with a code number this SDK can't name, it is a definite refusal to read
/// again and decide. It is never retried, and a write is sent once.
#[tokio::test(flavor = "multi_thread")]
async fn version_and_id_mismatches_newer_than_the_sdk_are_definite() {
    for code in ["TRIGGER_WRITE_VERSION_MISMATCH", "BOT_PAUSE_ID_MISMATCH"] {
        for op in [Op::CreateOrder, Op::GetTrigger] {
            let case = format!("{code}/{}", op.path());
            let body = json!({"code": code, "detail": "read it again"}).to_string();
            let (err, calls) = call(op, 409, PROBLEM, body, Some(2)).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert!(
                matches!(&err, Error::Api { code: found, .. } if found == code),
                "{case}: {err:?}"
            );
            assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
            assert_eq!(calls, 1, "{case}");
        }
    }
    for detail_type in ["orders.v1.ErrorDetail", "strategies.v1.ErrorDetail"] {
        for op in [Op::CreateOrder, Op::GetTrigger] {
            let case = format!("{detail_type}/{}", op.path());
            let body = json!({
                "code": "aborted",
                "message": "read it again",
                "details": [{
                    "type": detail_type,
                    // Field 1, the code, is 999999: a number this SDK can't name.
                    "value": base64::engine::general_purpose::STANDARD.encode([0x08, 0xBF, 0x84, 0x3D]),
                }],
            })
            .to_string();
            let (err, calls) = call(op, 409, JSON, body, Some(2)).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert!(
                matches!(&err, Error::Api { code, .. } if code == "UNKNOWN_ERROR_CODE(999999)"),
                "{case}: {err:?}"
            );
            assert!(!err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
            assert_eq!(calls, 1, "{case}");
        }
    }
}

/// A code this SDK can't name, answered as unavailable, proves nothing: a
/// ConnectRPC `unavailable` detail with an unknown code number, or a REST 503
/// problem with an unknown code. A write is sent once and its outcome is
/// unknown.
#[tokio::test(flavor = "multi_thread")]
async fn unrecognised_codes_under_unavailable_leave_a_write_unknown() {
    for (op, detail_type) in [
        (Op::Withdraw, "chain.withdraw.v1.ErrorDetail"),
        (Op::Transfer, "transfer.v1.ErrorDetail"),
        (Op::CreateOrder, "orders.v1.ErrorDetail"),
    ] {
        let connect = json!({
            "code": "unavailable",
            "message": "try again",
            "details": [{
                "type": detail_type,
                // Field 1, the code, is 999999: a number this SDK can't name.
                "value": base64::engine::general_purpose::STANDARD.encode([0x08, 0xBF, 0x84, 0x3D]),
            }],
        })
        .to_string();
        for (shape, content_type, body) in [
            ("connect", JSON, connect),
            ("rest", PROBLEM, problem_body(503, "SOME_FUTURE_CODE")),
        ] {
            let case = format!("{}/{shape}", op.path());
            let (err, calls) = call(op, 503, content_type, body, None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert!(matches!(err, Error::Server { .. }), "{case}: {err:?}");
            assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
            assert_eq!(calls, 1, "{case}: a write is sent once");
        }
    }
}

/// A REST 503 problem whose code the called service does not define proves
/// nothing, even when another service defines it: a `CONFLICT` or an
/// `ACCOUNT_SHARD_UNAVAILABLE` on an order create, or a QuickSwap
/// `QUOTE_UNAVAILABLE` or `ADDRESS_UNAVAILABLE` on a withdraw or an internal
/// transfer. The write is sent once and its outcome is unknown.
#[tokio::test(flavor = "multi_thread")]
async fn another_services_code_leaves_a_money_write_unknown() {
    for (op, code) in [
        (Op::CreateOrder, "CONFLICT"),
        (Op::CreateOrder, "ACCOUNT_SHARD_UNAVAILABLE"),
        (Op::Withdraw, "QUOTE_UNAVAILABLE"),
        (Op::Withdraw, "ADDRESS_UNAVAILABLE"),
        (Op::Transfer, "QUOTE_UNAVAILABLE"),
        (Op::Transfer, "ADDRESS_UNAVAILABLE"),
    ] {
        let case = format!("{}/{code}", op.path());
        let (err, calls) = call(op, 503, PROBLEM, problem_body(503, code), None).await;
        let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
        assert!(matches!(err, Error::Server { .. }), "{case}: {err:?}");
        assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
        assert!(!err.is_retryable(), "{case}: {err:?}");
        assert_eq!(calls, 1, "{case}: a write is sent once");
    }
}
