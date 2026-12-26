//! How a typed contract code reads, through the public services against a
//! local server.
//!
//! The generic codes a service can answer after it already sent a write on
//! (orders `UNAVAILABLE` and `UPSTREAM_ERROR`, withdraw and internal-transfer
//! `SERVICE_UNAVAILABLE`) leave a write's outcome unknown: a write is sent
//! once, and a trigger read retries them. A typed code whose own status is
//! unavailable, answered so by the service that defines it, is definite and
//! retryable; a code newer than this SDK at a REST 4xx is a definite refusal;
//! and a code the called service does not define proves nothing at a 5xx. An
//! unknown outcome is read before a final order code, whichever part of the
//! answer carries either.

use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok, on_backoff_clock};
use base64::Engine as _;
use buffa::Enumeration as _;
use polyester::models::{
    BatchCreateInternalTransfersParams, CreateApiKeyTradingWithdrawParams,
    CreateInternalTransferParams, CreateOrderParams, CreateOrderType, CreateSide,
    CreateTimeInForce, CreateTriggerParams, CreateTriggerType, InternalTransferBatchLeg,
    ModifyOrderParams, ModifyTriggerParams, OrderKey, SubAccountScope,
};
use polyester::proto::triggers::v1::{GetTriggerResponse, Trigger};
use polyester::public_id::IdKind;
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
    CancelOrder,
    ModifyOrder,
    CreateTrigger,
    GetTrigger,
    ModifyTrigger,
    Withdraw,
    Transfer,
    BatchTransfer,
}

impl Op {
    fn path(self) -> &'static str {
        match self {
            Op::CreateOrder => "/orders.v1.OrdersService/CreateOrder",
            Op::CancelOrder => "/orders.v1.OrdersService/CancelOrder",
            Op::ModifyOrder => "/orders.v1.OrdersService/ModifyOrder",
            Op::CreateTrigger => "/triggers.v1.TriggersService/CreateTrigger",
            Op::GetTrigger => "/triggers.v1.TriggersService/GetTrigger",
            Op::ModifyTrigger => "/triggers.v1.TriggersService/ModifyTrigger",
            Op::Withdraw => "/chain.withdraw.v1.WithdrawService/CreateTradingWithdraw",
            Op::Transfer => "/transfer.v1.InternalTransferService/CreateInternalTransfer",
            Op::BatchTransfer => {
                "/transfer.v1.InternalTransferService/BatchCreateInternalTransfers"
            }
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
                // The SDK's own record of the called path, which no server
                // can supply.
                (
                    "polyester-sdk-answer-path".into(),
                    "/ledger.read.v1.LedgerReadService/GetBalances".into(),
                ),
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
        Op::CancelOrder => client
            .orders
            .cancel_by_order_id(&pid(IdKind::Order, 9), SubAccountScope::Default)
            .await
            .err(),
        Op::ModifyOrder => client
            .orders
            .modify(ModifyOrderParams {
                symbol: "BTC-USDT".into(),
                key: OrderKey::OrderId(pid(IdKind::Order, 9)),
                subaccount_id: SubAccountScope::Default,
                request_id: Some("typed-codes".into()),
                new_price: Some(Price::from_ticks(1, Some("BTC-USDT".into())).expect("price")),
                new_qty: None,
                new_attached_risk: None,
                clear_attached_risk: false,
                behavior: None,
                new_client_order_id: None,
            })
            .await
            .err(),
        Op::CreateTrigger => {
            let mut params = CreateTriggerParams::new(
                "BTC-USDT",
                CreateTriggerType::StopLoss,
                CreateSide::Sell,
                CreateOrderType::Market,
                Quantity::from_scaled(
                    1,
                    Some(8),
                    QuantityDomain::OrderBase,
                    Some("BTC-USDT".into()),
                    Some(1),
                )
                .expect("quantity"),
            );
            params.client_trigger_id = "typed-codes".into();
            params.trigger_price =
                Some(Price::from_ticks(1, Some("BTC-USDT".into())).expect("price"));
            client.triggers.create(params).await.err()
        }
        Op::BatchTransfer => client
            .internal_transfers
            .batch_create(BatchCreateInternalTransfersParams {
                legs: vec![InternalTransferBatchLeg {
                    asset_id: 7,
                    quantity: amount().expect("amount"),
                    quantity_scale: Some(18),
                    subaccount_id: SubAccountScope::Main,
                    destination_account_id: Some(pid(IdKind::Account, 9)),
                    destination_subaccount_id: None,
                    destination_smart_account_address: None,
                }],
                idempotency_key: "typed-codes".into(),
            })
            .await
            .err(),
        Op::GetTrigger => client
            .triggers
            .get_by_id(&pid(IdKind::Trigger, 9), SubAccountScope::Default)
            .await
            .err(),
        Op::ModifyTrigger => client
            .triggers
            .modify(ModifyTriggerParams {
                trigger_id: pid(IdKind::Trigger, 9),
                subaccount_id: SubAccountScope::Default,
                symbol: Some("BTC-USDT".into()),
                symbol_id: None,
                trigger_price: None,
                activation_price: None,
                trailing_distance_ticks: None,
                trailing_distance_bps: None,
                max_slippage_ticks: None,
                max_slippage_bps: Some(50),
            })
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
                destination_account_id: Some(pid(IdKind::Account, 9)),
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

/// A typed detail as an error body carries it.
fn typed_detail<M: buffa::Message>(type_name: &str, message: &M) -> serde_json::Value {
    json!({
        "type": type_name,
        "value": base64::engine::general_purpose::STANDARD.encode(message.encode_to_vec()),
    })
}

fn orders_detail(code: &str) -> serde_json::Value {
    use polyester::proto::orders::v1::{ErrorCode, ErrorDetail};
    let detail = ErrorDetail {
        code: ErrorCode::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    typed_detail("orders.v1.ErrorDetail", &detail)
}

fn claims_detail(code: &str) -> serde_json::Value {
    use polyester::proto::claims::v1::{ErrorCode, ErrorDetail};
    let detail = ErrorDetail {
        code: ErrorCode::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    typed_detail("claims.v1.ErrorDetail", &detail)
}

fn transfer_detail(code: &str) -> serde_json::Value {
    use polyester::proto::transfer::v1::{ErrorCode, ErrorDetail};
    let detail = ErrorDetail {
        code: ErrorCode::from_proto_name(&format!("ERROR_CODE_{code}"))
            .expect(code)
            .into(),
        ..Default::default()
    };
    typed_detail("transfer.v1.ErrorDetail", &detail)
}

/// Field 1, the code, is 999999: a number this SDK can't name.
fn unnamed_detail(type_name: &str) -> serde_json::Value {
    json!({
        "type": type_name,
        "value": base64::engine::general_purpose::STANDARD.encode([0x08, 0xBF, 0x84, 0x3D]),
    })
}

/// The code an error names and its two flags.
fn reading(err: &Error) -> (Option<&str>, bool, bool) {
    let code = match err {
        Error::Api { code, .. } => Some(code.as_str()),
        Error::Server { code, .. } => code.as_deref(),
        _ => None,
    };
    (code, err.mutation_outcome_unknown(), err.is_retryable())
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

/// A write answered with another service's detail keeps an unknown
/// outcome: that service refused some other call, not this one. The server
/// cannot make it its own by naming a called path itself.
#[tokio::test(flavor = "multi_thread")]
async fn another_services_detail_leaves_a_write_unknown() {
    use polyester::proto::ledger::read::v1::{ErrorCode, ErrorDetail};
    // A retryable refusal, and a final one: "nothing happened, use a new key"
    // would place the write twice.
    for (code, connect, status) in [
        (ErrorCode::ERROR_CODE_UPSTREAM_ERROR, "unavailable", 503),
        (ErrorCode::ERROR_CODE_NOT_FOUND, "not_found", 404),
    ] {
        let name = code.proto_name();
        let ledger = connect_body(
            "ledger.read.v1.ErrorDetail",
            &ErrorDetail {
                code: code.into(),
                ..Default::default()
            },
        )
        .replacen("unavailable", connect, 1);
        for op in [
            Op::CreateOrder,
            Op::ModifyTrigger,
            Op::Withdraw,
            Op::Transfer,
        ] {
            let case = format!("{name} {}", op.path());
            let (err, calls) = call(op, status, JSON, ledger.clone(), None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert_eq!(server_code(&err), Some(name), "{case}: {err:?}");
            assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
            assert_eq!(calls, 1, "{case}: the SDK never resends a write");
        }
    }

    // The one refusal read at HTTP 504, a withdrawal's or transfer's late
    // attempt, counts only from its own service too.
    let late = |body: String| body.replacen("unavailable", "deadline_exceeded", 1);
    let code = "REQUEST_DEADLINE_EXCEEDED";
    for (op, body, own) in [
        (Op::Withdraw, withdraw_body(code), true),
        (Op::Transfer, transfer_body(code), true),
        (Op::CreateOrder, withdraw_body(code), false),
        (Op::ModifyTrigger, transfer_body(code), false),
        (Op::Withdraw, transfer_body(code), false),
        (Op::Transfer, withdraw_body(code), false),
    ] {
        let case = format!("504 {} own={own}", op.path());
        let (err, _) = call(op, 504, JSON, late(body), None).await;
        let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
        assert_eq!(err.is_retryable(), own, "{case}: {err:?}");
        assert_eq!(err.mutation_outcome_unknown(), !own, "{case}: {err:?}");
    }
}

/// Several typed details of one answer are read together, whatever their order,
/// through the public calls: another service's makes the outcome unknown beside
/// any other, and the helpers that name a refusal say nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_detail_beside_an_own_one_leaves_a_write_unknown() {
    let withdraw_late: serde_json::Value =
        serde_json::from_str(&withdraw_body("REQUEST_DEADLINE_EXCEEDED")).expect("body");
    let foreign = &withdraw_late["details"][0];
    let own_deadline = orders_detail("REQUEST_DEADLINE_EXCEEDED");
    let abandoned = transfer_detail("IDEMPOTENCY_KEY_ABANDONED");
    let mut cases = Vec::new();
    for op in [
        Op::CreateOrder,
        Op::CancelOrder,
        Op::ModifyOrder,
        Op::CreateTrigger,
        Op::ModifyTrigger,
    ] {
        cases.push((op, 504, "deadline_exceeded", &own_deadline));
    }
    for op in [Op::Transfer, Op::BatchTransfer] {
        cases.push((op, 400, "failed_precondition", &abandoned));
        cases.push((op, 504, "deadline_exceeded", &abandoned));
    }
    for (op, status, connect, own) in cases {
        for details in [[own, foreign], [foreign, own]] {
            let body = json!({"code": connect, "message": "m", "details": details}).to_string();
            let case = format!("{} {status} {body}", op.path());
            let (err, calls) = call(op, status, JSON, body, None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert_eq!(
                (err.mutation_outcome_unknown(), err.is_retryable()),
                (true, false),
                "{case}: {err:?}"
            );
            assert!(
                !err.is_idempotency_key_abandoned() && !err.is_request_deadline_exceeded(),
                "{case}: {err:?}"
            );
            assert_eq!(calls, 1, "{case}: the SDK never resends a write");
        }
    }
    // Alone, an abandoned batch key is final, as a single transfer's is.
    let body = json!({"code": "failed_precondition", "message": "m", "details": [abandoned]});
    let (err, _) = call(Op::BatchTransfer, 400, JSON, body.to_string(), None).await;
    let err = err.expect("an error");
    assert!(err.is_idempotency_key_abandoned(), "{err:?}");
}

/// Under every status, a helper that names a transfer batch's refusal is true
/// only of a known outcome. An abandoned key is the one a batch create has, and
/// only below HTTP 500; its late attempt, unlike a single transfer's, leaves
/// the batch unknown.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_transfers_helpers_are_false_on_an_unknown_outcome() {
    let abandoned = transfer_detail("IDEMPOTENCY_KEY_ABANDONED");
    let late = transfer_detail("REQUEST_DEADLINE_EXCEEDED");
    for (status, connect) in [
        (400, "failed_precondition"),
        (429, "resource_exhausted"),
        (500, "internal"),
        (501, "unimplemented"),
        (503, "unavailable"),
        (504, "deadline_exceeded"),
        (504, "unavailable"),
    ] {
        for (detail, code, known) in [
            (
                &abandoned,
                "ERROR_CODE_IDEMPOTENCY_KEY_ABANDONED",
                status < 500,
            ),
            (&late, "ERROR_CODE_REQUEST_DEADLINE_EXCEEDED", false),
        ] {
            let body = json!({"code": connect, "message": "m", "details": [detail]}).to_string();
            let case = format!("{status} {connect} {code}");
            let (err, calls) = call(Op::BatchTransfer, status, JSON, body, None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert_eq!(
                reading(&err),
                (Some(code), !known, false),
                "{case}: {err:?}"
            );
            assert_eq!(err.is_idempotency_key_abandoned(), known, "{case}: {err:?}");
            assert!(!err.is_request_deadline_exceeded(), "{case}: {err:?}");
            assert_eq!(calls, 1, "{case}: the SDK never resends a write");
        }
    }
}

/// A withdrawal answered with a code whose contract says to send the same
/// request again with the same idempotency key may have been accepted by an
/// earlier attempt: an unknown outcome over a ConnectRPC detail and a REST
/// problem alike, never a refusal and never a plain retry.
#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawal_an_earlier_attempt_may_have_made_is_unknown() {
    for (code, connect_code, status) in [
        ("CONFLICT", "aborted", 409),
        ("FUNDS_LOCK_CONFLICT", "aborted", 409),
        ("WITHDRAWAL_UNRESOLVED", "failed_precondition", 400),
        ("ACCOUNT_SHARD_UNAVAILABLE", "unavailable", 503),
        ("CAPITAL_VIEW_UNAVAILABLE", "unavailable", 503),
        ("DESTINATION_VALIDATION_UNAVAILABLE", "unavailable", 503),
        ("FEE_UNAVAILABLE", "unavailable", 503),
        ("STEP_UP_UNAVAILABLE", "unavailable", 503),
        ("SUPPLY_UNAVAILABLE", "unavailable", 503),
    ] {
        for (shape, content_type, body) in withdraw_answers(code, connect_code, status) {
            let case = format!("{code}/{shape}");
            let (err, calls) = call(Op::Withdraw, status, content_type, body, None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert_eq!(
                server_code(&err),
                Some(format!("ERROR_CODE_{code}").as_str()),
                "{case}: {err:?}"
            );
            assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
            assert_eq!(calls, 1, "{case}: a write is sent once");
        }
    }
}

/// The codes that settle the withdrawal of an idempotency key stay refusals
/// that are not retryable: only a new request, with a new key, can follow.
#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawal_refused_for_its_key_is_final() {
    for (code, connect_code, status) in [
        ("WITHDRAWAL_NOT_ACCEPTED", "failed_precondition", 400),
        ("WITHDRAWAL_CAPACITY_EXCEEDED", "failed_precondition", 400),
        ("IDEMPOTENCY_CONFLICT", "already_exists", 409),
    ] {
        for (shape, content_type, body) in withdraw_answers(code, connect_code, status) {
            let case = format!("{code}/{shape}");
            let (err, _) = call(Op::Withdraw, status, content_type, body, None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            let expected = format!("ERROR_CODE_{code}");
            assert!(
                matches!(&err, Error::Api { code, .. } if *code == expected),
                "{case}: {err:?}"
            );
            assert!(
                !err.mutation_outcome_unknown() && !err.is_retryable(),
                "{case}: {err:?}"
            );
        }
    }
}

/// A withdraw refusal as a ConnectRPC error and as a REST problem.
fn withdraw_answers(
    code: &str,
    connect_code: &str,
    status: u16,
) -> [(&'static str, &'static str, String); 2] {
    let connect = withdraw_body(code).replacen("unavailable", connect_code, 1);
    [
        ("connect", JSON, connect),
        ("rest", PROBLEM, problem_body(status, code)),
    ]
}

/// An internal transfer answered with a code whose contract says to send the
/// same request again with the same idempotency key did not go through or has
/// an outcome not known yet: an unknown outcome over a ConnectRPC detail and a
/// REST 503 problem alike.
#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_an_earlier_attempt_may_have_made_is_unknown() {
    for code in [
        "ACCOUNT_SHARD_UNAVAILABLE",
        "CAPITAL_VIEW_UNAVAILABLE",
        "STEP_UP_UNAVAILABLE",
    ] {
        for (shape, content_type, body) in [
            ("connect", JSON, transfer_body(code)),
            ("rest", PROBLEM, problem_body(503, code)),
        ] {
            let case = format!("{code}/{shape}");
            let (err, calls) = call(Op::Transfer, 503, content_type, body, None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert_eq!(
                server_code(&err),
                Some(format!("ERROR_CODE_{code}").as_str()),
                "{case}: {err:?}"
            );
            assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
            assert!(!err.is_retryable(), "{case}: {err:?}");
            assert_eq!(calls, 1, "{case}: the SDK never resends a write");
        }
    }
}

/// An idempotency key that can never move funds again is final: the transfer
/// goes out again under a new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_transfer_under_an_abandoned_key_is_final() {
    let code = "IDEMPOTENCY_KEY_ABANDONED";
    let connect = transfer_body(code).replacen("unavailable", "failed_precondition", 1);
    for (shape, content_type, body) in [
        ("connect", JSON, connect),
        ("rest", PROBLEM, problem_body(400, code)),
    ] {
        let (err, _) = call(Op::Transfer, 400, content_type, body, None).await;
        let err = err.unwrap_or_else(|| panic!("{shape}: expected an error"));
        assert!(err.is_idempotency_key_abandoned(), "{shape}: {err:?}");
        assert!(
            !err.mutation_outcome_unknown() && !err.is_retryable(),
            "{shape}: {err:?}"
        );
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

/// A code this SDK can't name, as a REST 409 problem, and as a ConnectRPC
/// `aborted` detail with a code number it can't name, is a definite refusal:
/// read the resource again, then decide. It is never retried, and a write is
/// sent once.
#[tokio::test(flavor = "multi_thread")]
async fn codes_unknown_to_the_sdk_under_aborted_or_409_are_definite() {
    {
        let code = "UNDEFINED_EXAMPLE_CODE";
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
    {
        // The detail of the orders service, which both calls are answered with.
        let detail_type = "orders.v1.ErrorDetail";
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
            ("rest", PROBLEM, problem_body(503, "UNDEFINED_EXAMPLE_CODE")),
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

/// An unknown outcome is read before a final order code, wherever either
/// sits: an orders or claims `_OUTCOME_UNKNOWN` detail beside a final code at
/// a REST 504, a problem's message that is only such a code at a 504, and an
/// orders outcome detail beside an orders detail with a final code in a
/// ConnectRPC error, in either order and under any ConnectRPC code. A write
/// is sent once.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_outcome_reads_before_a_final_order_code() {
    let unknown = orders_detail("ORDER_CREATE_OUTCOME_UNKNOWN");
    let claim = claims_detail("CLAIM_OUTCOME_UNKNOWN");
    let fin = orders_detail("TRIGGER_LIMIT_EXCEEDED");
    let order_unknown = "ERROR_CODE_ORDER_CREATE_OUTCOME_UNKNOWN";
    let mut cases = Vec::new();
    for content_type in [PROBLEM, JSON] {
        cases.push((
            504,
            content_type,
            json!({"status": 504, "code": "ORDER_SEQUENCE_EXHAUSTED", "details": [unknown]}),
            order_unknown,
        ));
        cases.push((
            504,
            content_type,
            json!({"status": 504, "code": "TRIGGER_LIMIT_EXCEEDED", "details": [claim]}),
            "ERROR_CODE_CLAIM_OUTCOME_UNKNOWN",
        ));
        cases.push((
            504,
            content_type,
            json!({
                "status": 504,
                "code": "TRIGGER_LIMIT_EXCEEDED",
                "message": "ORDER_CREATE_OUTCOME_UNKNOWN",
            }),
            order_unknown,
        ));
    }
    for (status, connect) in [
        (504, "deadline_exceeded"),
        (429, "resource_exhausted"),
        (400, "failed_precondition"),
        (403, "permission_denied"),
        (503, "unavailable"),
    ] {
        for details in [[&fin, &unknown], [&unknown, &fin]] {
            cases.push((
                status,
                JSON,
                json!({"code": connect, "message": "m", "details": details}),
                order_unknown,
            ));
        }
    }
    for op in [Op::CreateOrder, Op::ModifyTrigger] {
        for (status, content_type, body, expected) in &cases {
            let case = format!("{}/{status}/{body}", op.path());
            let (err, calls) = call(op, *status, content_type, body.to_string(), None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert_eq!(
                reading(&err),
                (Some(*expected), true, false),
                "{case}: {err:?}"
            );
            assert_eq!(calls, 1, "{case}: a write is sent once");
        }
    }
}

/// A final order code alone is a refusal that is not retryable at every
/// status, a 504 included, from an orders or triggers call. A problem's
/// message is read for an unknown outcome only at a 504, so a message that
/// names one changes nothing at any other status.
#[tokio::test(flavor = "multi_thread")]
async fn a_final_order_code_alone_is_definite_at_every_status() {
    let fin = "ERROR_CODE_TRIGGER_LIMIT_EXCEEDED";
    for op in [Op::CreateOrder, Op::ModifyTrigger] {
        for status in [400, 404, 409, 412, 422, 429, 500, 501, 502, 503, 504] {
            let mut bodies = vec![(
                PROBLEM,
                json!({"status": status, "code": "TRIGGER_LIMIT_EXCEEDED"}),
            )];
            if status != 504 {
                for message in [
                    "ERROR_CODE_ORDER_CREATE_OUTCOME_UNKNOWN",
                    "ORDER_CREATE_OUTCOME_UNKNOWN",
                ] {
                    for content_type in [PROBLEM, JSON] {
                        bodies.push((
                            content_type,
                            json!({
                                "status": status,
                                "code": "TRIGGER_LIMIT_EXCEEDED",
                                "message": message,
                            }),
                        ));
                    }
                }
            }
            for (content_type, body) in bodies {
                let case = format!("{}/{status}/{content_type}/{body}", op.path());
                let (err, calls) = call(op, status, content_type, body.to_string(), None).await;
                let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
                assert_eq!(reading(&err), (Some(fin), false, false), "{case}: {err:?}");
                assert_eq!(calls, 1, "{case}");
            }
        }
        let body = json!({
            "code": "deadline_exceeded",
            "message": "m",
            "details": [orders_detail("TRIGGER_LIMIT_EXCEEDED")],
        });
        let (err, calls) = call(op, 504, JSON, body.to_string(), None).await;
        let err = err.expect("a ConnectRPC deadline at 504");
        assert_eq!(reading(&err), (Some(fin), false, false), "{err:?}");
        assert_eq!(calls, 1);
    }
}

/// A `null` detail makes a ConnectRPC error malformed, an unknown outcome,
/// but a REST problem is read by its code: a `null` among its details hides
/// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_null_detail_hides_no_problem_code() {
    let mut cases = vec![(400, "MIN_QTY")];
    for status in [400, 409, 500, 503, 504] {
        cases.push((status, "TRIGGER_LIMIT_EXCEEDED"));
    }
    for op in [Op::CreateOrder, Op::ModifyTrigger] {
        for (status, code) in &cases {
            for content_type in [PROBLEM, JSON] {
                let body = json!({"status": status, "code": code, "details": [null]});
                let case = format!("{}/{status}/{content_type}/{body}", op.path());
                let (err, calls) = call(op, *status, content_type, body.to_string(), None).await;
                let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
                let expected = format!("ERROR_CODE_{code}");
                assert_eq!(
                    reading(&err),
                    (Some(expected.as_str()), false, false),
                    "{case}: {err:?}"
                );
                assert_eq!(calls, 1, "{case}");
            }
        }
        let body = json!({"code": "failed_precondition", "message": "m", "details": [null]});
        let (err, calls) = call(op, 400, JSON, body.to_string(), None).await;
        let err = err.expect("a malformed ConnectRPC error");
        assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
        assert!(
            err.mutation_outcome_unknown() && !err.is_retryable(),
            "{err:?}"
        );
        assert_eq!(calls, 1);
    }
}

/// A ConnectRPC message that is only a code names it as an orders code, as
/// the other SDKs read it: under `resource_exhausted`, the internal transfer
/// `ERROR_CODE_DUST_BUSY` named so is a refusal that is not retryable, while
/// the same code in a typed internal-transfer detail, and an orders
/// `ERROR_CODE_ACCOUNT_REPAIRING` named so, may be retried.
#[tokio::test(flavor = "multi_thread")]
async fn a_code_only_message_reads_as_an_orders_code() {
    let dust = "ERROR_CODE_DUST_BUSY";
    let cases = [
        (
            Op::Transfer,
            json!({"code": "resource_exhausted", "message": dust}),
            dust,
            false,
        ),
        (
            Op::Transfer,
            json!({
                "code": "resource_exhausted",
                "message": "busy",
                "details": [transfer_detail("DUST_BUSY")],
            }),
            dust,
            true,
        ),
        (
            Op::CreateOrder,
            json!({"code": "resource_exhausted", "message": "ERROR_CODE_ACCOUNT_REPAIRING"}),
            "ERROR_CODE_ACCOUNT_REPAIRING",
            true,
        ),
    ];
    for (op, body, expected, retryable) in cases {
        let case = format!("{}/{body}", op.path());
        let (err, calls) = call(op, 429, JSON, body.to_string(), None).await;
        let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
        assert!(matches!(err, Error::Api { .. }), "{case}: {err:?}");
        assert_eq!(
            reading(&err),
            (Some(expected), false, retryable),
            "{case}: {err:?}"
        );
        assert_eq!(calls, 1, "{case}: a write is sent once");
    }
}

/// An answer without a code of its own is read by its typed details only as
/// a ConnectRPC error, which has the content type `application/json`. A
/// problem (`application/problem+json`) with a typed detail and no code reads
/// by its status, as the other SDKs read it: an unknown outcome. A typed
/// detail with a number this SDK can't name, and no code, proves nothing in
/// either.
#[tokio::test(flavor = "multi_thread")]
async fn a_typed_detail_without_a_code_reads_as_a_connect_error_only() {
    for op in [Op::CreateOrder, Op::ModifyTrigger] {
        for status in [400, 409, 422] {
            let body = json!({"status": status, "details": [orders_detail("MIN_QTY")]});
            let case = format!("{}/{status}", op.path());
            let (err, _) = call(op, status, JSON, body.to_string(), None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert_eq!(
                reading(&err),
                (Some("ERROR_CODE_MIN_QTY"), false, false),
                "{case}: {err:?}"
            );
            let (err, calls) = call(op, status, PROBLEM, body.to_string(), None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert!(matches!(err, Error::Server { .. }), "{case}: {err:?}");
            assert!(
                err.mutation_outcome_unknown() && !err.is_retryable(),
                "{case}: {err:?}"
            );
            assert_eq!(calls, 1, "{case}");
        }
    }
    for (op, detail_type) in [
        (Op::CreateOrder, "orders.v1.ErrorDetail"),
        (Op::Withdraw, "chain.withdraw.v1.ErrorDetail"),
    ] {
        for status in [400, 404, 409, 412, 422] {
            for content_type in [JSON, PROBLEM] {
                let body = json!({"status": status, "details": [unnamed_detail(detail_type)]});
                let case = format!("{}/{status}/{content_type}", op.path());
                let (err, calls) = call(op, status, content_type, body.to_string(), None).await;
                let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
                assert!(
                    !matches!(err, Error::Api { .. }),
                    "{case}: proves no refusal: {err:?}"
                );
                assert!(
                    err.mutation_outcome_unknown() && !err.is_retryable(),
                    "{case}: {err:?}"
                );
                assert_eq!(calls, 1, "{case}");
            }
        }
    }
}

/// The content type of a ConnectRPC error is matched exactly, as the other
/// SDKs match it: `application/json`, alone or with `charset=utf-8`. A body
/// whose content type differs only in case (`application/json;
/// charset=UTF-8`, `Application/JSON`) is no ConnectRPC error, so a typed
/// detail in it, with no code of its own, proves nothing: it reads by its
/// status alone, as an `application/problem+json` body does. At 400 an orders
/// `ORDER_SEQUENCE_EXHAUSTED` detail is then an unknown outcome, not a
/// refusal; at 401 and 403 an `ORDER_CREATE_OUTCOME_UNKNOWN` detail is a
/// refused credential, not an unknown outcome.
#[tokio::test(flavor = "multi_thread")]
async fn a_connect_error_content_type_is_matched_exactly() {
    let cases = [
        (400, "ORDER_SEQUENCE_EXHAUSTED", false),
        (401, "ORDER_SEQUENCE_EXHAUSTED", false),
        (403, "ORDER_SEQUENCE_EXHAUSTED", false),
        (401, "ORDER_CREATE_OUTCOME_UNKNOWN", true),
        (403, "ORDER_CREATE_OUTCOME_UNKNOWN", true),
    ];
    for (status, code, unknown) in cases {
        let body = json!({"details": [orders_detail(code)]}).to_string();
        let expected = format!("ERROR_CODE_{code}");
        for content_type in ["application/json", "application/json; charset=utf-8"] {
            let case = format!("{status}/{code}/{content_type}");
            let (err, calls) =
                call(Op::CreateOrder, status, content_type, body.clone(), None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert_eq!(
                reading(&err),
                (Some(expected.as_str()), unknown, false),
                "{case}: {err:?}"
            );
            assert_eq!(calls, 1, "{case}");
        }
        let (by_status, _) = call(Op::CreateOrder, status, PROBLEM, body.clone(), None).await;
        let by_status = by_status.expect("a problem read by its status");
        for content_type in ["application/json; charset=UTF-8", "Application/JSON"] {
            let case = format!("{status}/{code}/{content_type}");
            let (err, calls) =
                call(Op::CreateOrder, status, content_type, body.clone(), None).await;
            let err = err.unwrap_or_else(|| panic!("{case}: expected an error"));
            assert!(!matches!(err, Error::Api { .. }), "{case}: {err:?}");
            assert_eq!(
                std::mem::discriminant(&err),
                std::mem::discriminant(&by_status),
                "{case}: {err:?} / {by_status:?}"
            );
            assert_eq!(
                (err.mutation_outcome_unknown(), err.is_retryable()),
                (status == 400, false),
                "{case}: {err:?}"
            );
            assert_eq!(calls, 1, "{case}");
        }
    }
}
