//! `allow_borrow` on order writes, through the public calls against a local
//! server: a create, a preview and a batch create item send it as given, an
//! order that leaves it out is sent as before the option existed, and the
//! margin refusals it can meet read as the contract says. Nothing is live.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use base64::Engine as _;
use buffa::{Enumeration as _, Message as _};
use polyester::models::{
    AttachedRisk, CreateOrderParams, CreateOrderType, CreateSide, PreviewOrderParams, RiskLeg,
    SubAccountScope,
};
use polyester::proto::orders::v1::{
    BatchCreateAccepted, BatchCreateOrdersRequest, BatchCreateOrdersResponse, BatchCreateRejected,
    BatchCreateResultItem, CreateOrderRequest, CreateOrderResponse, ErrorCode, ErrorDetail,
    FieldViolation, OrderIntent, PreviewOrderRequest, PreviewOrderResponse,
    batch_create_result_item,
};
use polyester::{Client, Config, Error, Price, Quantity};
use serde_json::json;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const PAIR: &str = "BTC-USDT";
const CREATE: &str = "/orders.v1.OrdersService/CreateOrder";
const PREVIEW: &str = "/orders.v1.OrdersService/PreviewOrder";
const BATCH: &str = "/orders.v1.OrdersService/BatchCreateOrders";

type Requests = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// A client of a server that answers every call with `answer`, and the
/// requests it received.
async fn client(
    answer: impl Fn(&str) -> HttpScript + Send + Sync + 'static,
) -> (Client, Requests, MockHttpServer) {
    let requests = Requests::default();
    let seen = requests.clone();
    let http = MockHttpServer::spawn(move |req| {
        seen.lock()
            .unwrap()
            .push((req.path.clone(), req.body.clone()));
        answer(&req.path)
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
        .hydrate_spot_config_json(json!({
            "pairs": [{"symbol": PAIR, "symbol_id": 1, "base_quantity_scale": 8, "quote_quantity_scale": 6}]
        }))
        .expect("catalog");
    (client, requests, http)
}

fn px(decimal: &str) -> Price {
    Price::from_decimal_str(decimal, Some(PAIR.into())).unwrap()
}

fn qty() -> Quantity {
    Quantity::from_decimal_str("0.001", 8, Some(PAIR.into()), Some(1)).unwrap()
}

fn order(id: &str, allow_borrow: Option<bool>) -> CreateOrderParams {
    let mut p = CreateOrderParams::new(PAIR, CreateSide::Buy, CreateOrderType::Limit);
    p.quantity = Some(qty());
    p.price = Some(px("100"));
    p.client_order_id = Some(id.into());
    p.allow_borrow = allow_borrow;
    p
}

fn accepted(path: &str) -> HttpScript {
    match path {
        CREATE => connect_proto_ok(&CreateOrderResponse {
            order_id: 9,
            client_order_id: "o-1".into(),
            ..Default::default()
        }),
        PREVIEW => connect_proto_ok(&PreviewOrderResponse::default()),
        _ => HttpScript::NotFound,
    }
}

/// The body of the one request `path` received.
fn body(requests: &Requests, path: &str) -> Vec<u8> {
    let requests = std::mem::take(&mut *requests.lock().unwrap());
    assert_eq!(requests.len(), 1, "{path}");
    assert_eq!(requests[0].0, path);
    requests[0].1.clone()
}

#[tokio::test]
async fn a_create_and_a_preview_send_allow_borrow_as_given() {
    let (client, requests, _http) = client(accepted).await;
    for (allow_borrow, want) in [(None, false), (Some(false), false), (Some(true), true)] {
        client
            .orders
            .create(order("o-1", allow_borrow))
            .await
            .expect("create");
        let sent = CreateOrderRequest::decode_from_slice(&body(&requests, CREATE)).unwrap();
        assert_eq!(sent.order.allow_borrow, want, "create {allow_borrow:?}");

        let mut preview = PreviewOrderParams::new(PAIR, CreateSide::Buy, CreateOrderType::Limit);
        preview.quantity = Some(qty());
        preview.price = Some(px("100"));
        preview.allow_borrow = allow_borrow;
        // Only the request matters here, not what the empty reply reads as.
        let _ = client.orders.preview(preview).await;
        let sent = PreviewOrderRequest::decode_from_slice(&body(&requests, PREVIEW)).unwrap();
        assert_eq!(sent.order.allow_borrow, want, "preview {allow_borrow:?}");
    }
}

/// Left out and `false` are the same request: the field is not on the wire.
#[tokio::test]
async fn an_order_that_does_not_borrow_is_sent_without_the_field() {
    let (client, requests, _http) = client(accepted).await;
    let mut bodies = Vec::new();
    for allow_borrow in [None, Some(false), Some(true)] {
        client
            .orders
            .create(order("o-1", allow_borrow))
            .await
            .expect("create");
        bodies.push(body(&requests, CREATE));
    }
    assert_eq!(bodies[0], bodies[1]);
    // Field 33, varint: tag 0x88 0x02 and the value, inside the order.
    assert_eq!(bodies[2].len(), bodies[0].len() + 3);
}

/// Each batch item carries its own `allow_borrow`. One beside attached risk
/// is sent, and the API's refusal of that item alone is returned.
#[tokio::test]
async fn a_batch_create_item_sends_its_own_allow_borrow() {
    let accepted = |order_id, id: &str| BatchCreateResultItem {
        client_order_id: id.into(),
        outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
            BatchCreateAccepted {
                order_id,
                ..Default::default()
            },
        ))),
        ..Default::default()
    };
    let rejected = BatchCreateResultItem {
        client_order_id: "o-3".into(),
        outcome: Some(batch_create_result_item::Outcome::Rejected(Box::new(
            BatchCreateRejected {
                error: ErrorDetail {
                    code: ErrorCode::ERROR_CODE_VALIDATION_ERROR.into(),
                    violations: vec![FieldViolation {
                        field_path: "items[2].allow_borrow".into(),
                        rule_id: "no_attached_risk".into(),
                        message: "an order that may borrow cannot carry attached risk".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            },
        ))),
        ..Default::default()
    };
    let reply = BatchCreateOrdersResponse {
        results: vec![accepted(7, "o-1"), accepted(8, "o-2"), rejected],
        accepted_count: 2,
        rejected_count: 1,
        ..Default::default()
    };
    let (client, requests, _http) = client(move |_| connect_proto_ok(&reply)).await;
    let mut with_risk = order("o-3", Some(true));
    with_risk.attached_risk = Some(AttachedRisk {
        take_profit: Some(RiskLeg::market(px("110"))),
        ..Default::default()
    });
    let result = client
        .orders
        .batch_create(
            vec![order("o-1", None), order("o-2", Some(true)), with_risk],
            SubAccountScope::Default,
            Some("batch-1".into()),
        )
        .await
        .expect("batch");
    let sent = BatchCreateOrdersRequest::decode_from_slice(&body(&requests, BATCH)).unwrap();
    let flags = |f: fn(&OrderIntent) -> bool| sent.items.iter().map(f).collect::<Vec<_>>();
    assert_eq!(flags(|i| i.allow_borrow), [false, true, true]);
    assert_eq!(flags(|i| i.attached_risk.is_set()), [false, false, true]);
    let (refused, admitted) = result.results.split_last().unwrap();
    assert!(admitted.iter().all(|item| item.code.is_empty()));
    assert_eq!(refused.code, "ERROR_CODE_VALIDATION_ERROR");
    assert_eq!(refused.violations[0].field_path, "items[2].allow_borrow");
    assert_eq!(refused.violations[0].rule_id, "no_attached_risk");
}

/// The refusals only an order that sets `allow_borrow` meets, answered to a
/// create over ConnectRPC and as a REST problem: nothing was placed, and only
/// `BORROW_CAPACITY_UNAVAILABLE` passes on a later retry.
#[tokio::test]
async fn margin_refusals_of_a_create_are_final_except_for_borrow_capacity() {
    for (name, connect_code, status) in [
        ("ROLE_MARGIN_TRADE_DENY", "permission_denied", 403),
        ("API_KEY_MARGIN_TRADE_DENY", "permission_denied", 403),
        ("POLICY_MARGIN_TRADE_DENY", "permission_denied", 403),
        ("ASSET_NOT_BORROWABLE", "failed_precondition", 400),
        ("BORROW_CAPACITY_UNAVAILABLE", "failed_precondition", 400),
        ("ACCOUNT_MARGIN_NOT_ENABLED", "failed_precondition", 400),
        ("ACCOUNT_DEBT_LIMIT_REACHED", "failed_precondition", 400),
    ] {
        let full = format!("ERROR_CODE_{name}");
        let detail = ErrorDetail {
            code: ErrorCode::from_proto_name(&full).expect(name).into(),
            ..Default::default()
        };
        let value = base64::engine::general_purpose::STANDARD_NO_PAD.encode(detail.encode_to_vec());
        for (content_type, body) in [
            (
                "application/json",
                json!({
                    "code": connect_code,
                    "message": "refused",
                    "details": [{"type": "orders.v1.ErrorDetail", "value": value}],
                }),
            ),
            (
                "application/problem+json",
                json!({"code": name, "status": status, "detail": "refused"}),
            ),
        ] {
            let body = body.to_string().into_bytes();
            let (client, _, _http) = client(move |_| HttpScript::Raw {
                status,
                headers: vec![("Content-Type".into(), content_type.into())],
                body: body.clone(),
            })
            .await;
            let err = client
                .orders
                .create(order("o-1", Some(true)))
                .await
                .expect_err("refused");
            let case = format!("{name} {content_type}: {err:?}");
            let code = match &err {
                Error::PermissionDenied { code, .. } if status == 403 => code,
                Error::Api { code, .. } if status == 400 => code,
                _ => panic!("{case}"),
            };
            assert_eq!(*code, full, "{case}");
            assert!(!err.mutation_outcome_unknown(), "{case}");
            assert_eq!(
                err.is_retryable(),
                name == "BORROW_CAPACITY_UNAVAILABLE",
                "{case}"
            );
        }
    }
}
