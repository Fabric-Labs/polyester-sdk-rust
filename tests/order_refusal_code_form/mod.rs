//! Every order path names a refusal as [`polyester::Error::Api`]'s `code`
//! does: the server refuses the same below-minimum BTC-USDT order on each path
//! with the same `orders.v1.ErrorDetail`, and create's and a trigger
//! cancel's error, preview's rejection, and a batch create, batch replace,
//! batch replace status, batch cancel and trigger batch cancel item all read
//! it in one field, `code`, as the full enum name
//! (`ERROR_CODE_MIN_QTY`), or `UNKNOWN_ERROR_CODE(n)` for a number this SDK
//! does not know. Over the binary and the JSON wire format alike; nothing is
//! live.

use std::collections::BTreeMap;

use super::hardening_support::{HttpScript, MockHttpServer};
use base64::Engine as _;
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use polyester::models::{
    BatchCancelItem, BatchReplaceItem, CreateOrderParams, CreateOrderType, CreateSide,
    CreateTimeInForce, OrderFieldViolation, OrderKey, PreviewOrderParams, SubAccountScope,
};
use polyester::proto::orders::v1::{
    BatchCancelOrdersResponse, BatchCancelResultItem, batch_cancel_result_item,
};
use polyester::proto::orders::v1::{
    BatchCreateOrdersResponse, BatchCreateRejected, BatchCreateResultItem,
    BatchReplaceAdmissionItem, BatchReplaceAdmissionStatus, BatchReplaceItemAdmissionStatus,
    BatchReplaceOrdersResponse, BatchReplacePhase, BatchReplaceStatusItem, ErrorCode, ErrorDetail,
    FieldViolation, GetBatchReplaceStatusResponse, PreviewOrderResponse, batch_create_result_item,
};
use polyester::proto::triggers::v1::{
    BatchCancelTriggersResponse, BatchCancelTriggersResultItem, CancelTriggerRequest,
    batch_cancel_triggers_result_item,
};
use polyester::transport::WireFormat;
use polyester::{Client, Config, Price, Quantity};
use serde_json::json;

const WIRE_FORMATS: [WireFormat; 2] = [WireFormat::Binary, WireFormat::Json];
const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const QTY_FIELD: &str = "order.base_qty_scaled";
const QTY_MESSAGE: &str = "Quantity is below the minimum.";
/// A refusal number this SDK's `ErrorCode` does not define.
const UNKNOWN_NUMBER: i32 = 9999;

fn detail(code: buffa::EnumValue<ErrorCode>) -> ErrorDetail {
    ErrorDetail {
        code,
        violations: vec![FieldViolation {
            field_path: QTY_FIELD.into(),
            rule_id: "minimum".into(),
            message: QTY_MESSAGE.into(),
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// The refusal as a batch replace item's code string carries it: its name
/// without the `ERROR_CODE_` prefix.
fn sent_name(code: buffa::EnumValue<ErrorCode>) -> String {
    use buffa::Enumeration as _;
    code.as_known().map_or_else(
        || "FUTURE_REFUSAL".to_owned(),
        |known| {
            known
                .proto_name()
                .trim_start_matches("ERROR_CODE_")
                .to_owned()
        },
    )
}

/// The answer in the wire format the client sent its request in.
fn answer<M: buffa::Message + serde::Serialize>(wire: WireFormat, msg: &M) -> HttpScript {
    let (content_type, body) = match wire {
        WireFormat::Binary => ("application/proto", msg.encode_to_vec()),
        WireFormat::Json => ("application/json", serde_json::to_vec(msg).unwrap()),
    };
    HttpScript::Raw {
        status: 200,
        headers: vec![("Content-Type".into(), content_type.into())],
        body,
    }
}

fn refused(detail: &ErrorDetail) -> HttpScript {
    let body = json!({
        "code": "invalid_argument",
        "message": "refused",
        "details": [{
            "type": "orders.v1.ErrorDetail",
            "value": base64::engine::general_purpose::STANDARD_NO_PAD.encode(detail.encode_to_vec()),
        }],
    })
    .to_string();
    HttpScript::Raw {
        status: 400,
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.into_bytes(),
    }
}

/// A client using `wire` whose server refuses the order with `code` on every
/// order path.
async fn client(wire: WireFormat, code: buffa::EnumValue<ErrorCode>) -> (Client, MockHttpServer) {
    let http = MockHttpServer::spawn(move |req| match req.path.as_str() {
        "/orders.v1.OrdersService/CreateOrder" | "/triggers.v1.TriggersService/CancelTrigger" => {
            refused(&detail(code))
        }
        "/orders.v1.OrdersService/BatchCancelOrders" => answer(
            wire,
            &BatchCancelOrdersResponse {
                results: vec![
                    BatchCancelResultItem {
                        status: batch_cancel_result_item::Status::Rejected.into(),
                        order_id: 44,
                        code: sent_name(code),
                        error: detail(code).into(),
                        ..Default::default()
                    },
                    // Only the name, with no typed code.
                    BatchCancelResultItem {
                        status: batch_cancel_result_item::Status::Rejected.into(),
                        order_id: 45,
                        code: "ORDER_UNKNOWN".into(),
                        ..Default::default()
                    },
                ],
                rejected_count: 2,
                ..Default::default()
            },
        ),
        "/triggers.v1.TriggersService/BatchCancelTriggers" => answer(
            wire,
            &BatchCancelTriggersResponse {
                results: vec![BatchCancelTriggersResultItem {
                    status: batch_cancel_triggers_result_item::Status::Rejected.into(),
                    trigger_id: 46,
                    code: sent_name(code),
                    error: detail(code).into(),
                    ..Default::default()
                }],
                rejected_count: 1,
                ..Default::default()
            },
        ),
        "/orders.v1.OrdersService/PreviewOrder" => answer(
            wire,
            &PreviewOrderResponse {
                admissible: Some(false),
                rejection: detail(code).into(),
                evaluated_at: Timestamp {
                    seconds: 1,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            },
        ),
        "/orders.v1.OrdersService/BatchCreateOrders" => answer(
            wire,
            &BatchCreateOrdersResponse {
                results: vec![BatchCreateResultItem {
                    client_order_id: "tiny".into(),
                    outcome: Some(batch_create_result_item::Outcome::Rejected(Box::new(
                        BatchCreateRejected {
                            error: detail(code).into(),
                            ..Default::default()
                        },
                    ))),
                    ..Default::default()
                }],
                rejected_count: 1,
                ..Default::default()
            },
        ),
        "/orders.v1.OrdersService/BatchReplaceOrders" => answer(
            wire,
            &BatchReplaceOrdersResponse {
                batch_request_id: 9,
                status: BatchReplaceAdmissionStatus::BATCH_REPLACE_ADMISSION_STATUS_REJECTED.into(),
                results: vec![BatchReplaceAdmissionItem {
                    item_index: 0,
                    status: BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_REJECTED
                        .into(),
                    old_order_id: 44,
                    code: sent_name(code),
                    error: detail(code).into(),
                    ..Default::default()
                }],
                rejected_count: 1,
                ..Default::default()
            },
        ),
        "/orders.v1.OrdersReadService/GetBatchReplaceStatus" => answer(
            wire,
            &GetBatchReplaceStatusResponse {
                batch_request_id: 9,
                admission_status: BatchReplaceAdmissionStatus::BATCH_REPLACE_ADMISSION_STATUS_ADMITTED
                    .into(),
                items: vec![BatchReplaceStatusItem {
                    item_index: 0,
                    phase: BatchReplacePhase::BATCH_REPLACE_PHASE_REJECTED.into(),
                    old_order_id: 44,
                    code: sent_name(code),
                    updated_ts_ns: 1,
                    ..Default::default()
                }],
                // Admitted, then refused: it counts as accepted.
                accepted_count: 1,
                accepted_ts_ns: 1,
                updated_ts_ns: 1,
                ..Default::default()
            },
        ),
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        wire_format: wire,
        ..Default::default()
    })
    .expect("client");
    client
        .catalogs
        .hydrate_spot_config_json(json!({
            "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8, "quote_quantity_scale": 6}]
        }))
        .expect("catalog");
    (client, http)
}

fn quantity() -> Quantity {
    Quantity::from_decimal_str("0.000009", 8, Some("BTC-USDT".into()), Some(1)).unwrap()
}

fn price() -> Price {
    Price::from_decimal_str("600000", Some("BTC-USDT".into())).unwrap()
}

fn below_minimum() -> CreateOrderParams {
    let mut params = CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
    params.quantity = Some(quantity());
    params.price = Some(price());
    params.time_in_force = Some(CreateTimeInForce::Gtc);
    params.client_order_id = Some("tiny".into());
    params
}

fn violations() -> Vec<OrderFieldViolation> {
    vec![OrderFieldViolation {
        field_path: QTY_FIELD.into(),
        rule_id: "minimum".into(),
        message: QTY_MESSAGE.into(),
    }]
}

/// The code each order path reports for the same refusal; each keeps the
/// refusal's field violations.
async fn codes(client: &Client) -> BTreeMap<&'static str, String> {
    let err = client
        .orders
        .create(below_minimum())
        .await
        .expect_err("refused");
    let create = err
        .auth_error_code()
        .unwrap_or_else(|| panic!("create error carries no code: {err:?}"))
        .to_owned();

    let mut preview = PreviewOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
    preview.quantity = Some(quantity());
    preview.price = Some(price());
    preview.time_in_force = Some(CreateTimeInForce::Gtc);
    let preview = client.orders.preview(preview).await.expect("preview");
    let rejection = preview.rejection.expect("rejection");
    assert_eq!(rejection.violations, violations());

    let created = client
        .orders
        .batch_create(vec![below_minimum()], SubAccountScope::Default, None)
        .await
        .expect("batch create");
    assert_eq!(created.results[0].violations, violations());

    let replaced = client
        .orders
        .batch_replace(
            vec![BatchReplaceItem {
                key: OrderKey::OrderId(polyester::codecs::format_uint64_id(44)),
                new_price: None,
                new_qty: Some(quantity()),
                new_attached_risk: None,
                clear_attached_risk: false,
                new_client_order_id: None,
            }],
            "BTC-USDT",
            SubAccountScope::Default,
            None,
        )
        .await
        .expect("batch replace");
    assert_eq!(replaced.results[0].violations, violations());

    let status = client
        .orders
        .get_batch_replace_status(
            &polyester::codecs::format_uint64_id(9),
            SubAccountScope::Default,
        )
        .await
        .expect("batch replace status");

    let canceled = client
        .orders
        .batch_cancel(
            vec![
                BatchCancelItem {
                    key: OrderKey::OrderId(polyester::codecs::format_uint64_id(44)),
                    symbol_id: None,
                },
                BatchCancelItem {
                    key: OrderKey::OrderId(polyester::codecs::format_uint64_id(45)),
                    symbol_id: None,
                },
            ],
            SubAccountScope::Default,
            None,
        )
        .await
        .expect("batch cancel");
    assert_eq!(canceled.results[0].violations, violations());
    // A refusal sent only by name reads the same form.
    assert_eq!(canceled.results[1].code, "ERROR_CODE_ORDER_UNKNOWN");

    let triggers = client
        .triggers
        .batch_cancel(
            vec![polyester::codecs::format_uint64_id(46)],
            SubAccountScope::Default,
            None,
        )
        .await
        .expect("trigger batch cancel");
    assert_eq!(triggers.results[0].violations, violations());
    let trigger_err = client
        .triggers
        .cancel(CancelTriggerRequest {
            trigger_id: 46,
            ..Default::default()
        })
        .await
        .expect_err("trigger cancel refused");
    let cancel_trigger = trigger_err
        .auth_error_code()
        .unwrap_or_else(|| panic!("trigger cancel error carries no code: {trigger_err:?}"))
        .to_owned();

    BTreeMap::from([
        ("create", create),
        ("cancel_trigger", cancel_trigger),
        ("batch_cancel", canceled.results[0].code.clone()),
        ("batch_cancel_triggers", triggers.results[0].code.clone()),
        ("preview", rejection.code),
        ("batch_create", created.results[0].code.clone()),
        ("batch_replace", replaced.results[0].code.clone()),
        ("batch_replace_status", status.items[0].code.clone()),
    ])
}

fn every_path(code: &str) -> BTreeMap<&'static str, String> {
    [
        "create",
        "cancel_trigger",
        "batch_cancel",
        "batch_cancel_triggers",
        "preview",
        "batch_create",
        "batch_replace",
        "batch_replace_status",
    ]
    .into_iter()
    .map(|path| (path, code.to_owned()))
    .collect()
}

#[tokio::test]
async fn a_below_minimum_order_is_refused_with_one_code_on_every_path() {
    for wire in WIRE_FORMATS {
        let (client, _http) = client(wire, ErrorCode::ERROR_CODE_MIN_QTY.into()).await;
        assert_eq!(
            codes(&client).await,
            every_path("ERROR_CODE_MIN_QTY"),
            "{wire:?}"
        );
    }
}

#[tokio::test]
async fn a_code_this_sdk_does_not_know_reads_the_same_on_every_path() {
    for wire in WIRE_FORMATS {
        let (client, _http) = client(wire, buffa::EnumValue::from(UNKNOWN_NUMBER)).await;
        let mut want = every_path(&format!("UNKNOWN_ERROR_CODE({UNKNOWN_NUMBER})"));
        // A status item carries only the refusal's name, which this SDK
        // cannot number: it keeps the name as sent.
        want.insert("batch_replace_status", "FUTURE_REFUSAL".to_owned());
        assert_eq!(codes(&client).await, want, "{wire:?}");
    }
}

/// A refusal answered as a REST problem, as the API's HTTP gateway answers
/// one, names its code as the ConnectRPC detail does.
#[tokio::test]
async fn a_rest_problem_names_its_refusal_as_every_order_path_does() {
    let http = MockHttpServer::spawn(|_| {
        let body = json!({
            "code": "MIN_QTY",
            "status": 400,
            "detail": QTY_MESSAGE,
            "violations": [{"field": "order.baseQtyScaled", "rule": "minimum", "message": QTY_MESSAGE}],
        })
        .to_string();
        HttpScript::Raw {
            status: 400,
            headers: vec![
                ("Content-Type".into(), "application/problem+json".into()),
                ("Content-Length".into(), body.len().to_string()),
            ],
            body: body.into_bytes(),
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
        .hydrate_spot_config_json(json!({
            "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8, "quote_quantity_scale": 6}]
        }))
        .expect("catalog");
    let err = client
        .orders
        .create(below_minimum())
        .await
        .expect_err("refused");
    assert_eq!(err.auth_error_code(), Some("ERROR_CODE_MIN_QTY"), "{err:?}");
}

/// A REST 5xx problem naming an order code reads it as its ConnectRPC detail
/// does (`ERROR_CODE_POLICY_UNAVAILABLE`), at 503, 502 and 500 alike, and
/// keeps its error kind and classification: a 503 admission refusal changed
/// nothing and is retryable; a 502 or 500 may have applied.
#[tokio::test]
async fn a_rest_5xx_problem_names_its_order_code_as_every_path_does() {
    for (status, admission, retryable, outcome_unknown) in [
        (503u16, true, true, false),
        (502, false, false, true),
        (500, false, false, true),
    ] {
        let http = MockHttpServer::spawn(move |_| {
            let body = json!({
                "code": "POLICY_UNAVAILABLE",
                "status": status,
                "detail": "The policy service is unavailable.",
            })
            .to_string();
            HttpScript::Raw {
                status,
                headers: vec![
                    ("Content-Type".into(), "application/problem+json".into()),
                    ("Content-Length".into(), body.len().to_string()),
                ],
                body: body.into_bytes(),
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
            .hydrate_spot_config_json(json!({
                "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8, "quote_quantity_scale": 6}]
            }))
            .expect("catalog");
        let err = client
            .orders
            .create(below_minimum())
            .await
            .expect_err("refused");
        // A 5xx refusal is a server failure; whichever variant carries it,
        // its code is the order code's full name.
        let code = match &err {
            polyester::Error::Api { code, .. }
            | polyester::Error::AdmissionUnavailable { code, .. } => Some(code.clone()),
            polyester::Error::Server { code, .. }
            | polyester::Error::GatewayTimeout { code, .. } => code.clone(),
            _ => None,
        };
        assert_eq!(
            matches!(err, polyester::Error::AdmissionUnavailable { .. }),
            admission,
            "{status}: {err:?}"
        );
        assert!(
            admission || matches!(err, polyester::Error::Server { .. }),
            "{status}: {err:?}"
        );
        assert_eq!(err.is_retryable(), retryable, "{status}");
        assert_eq!(err.mutation_outcome_unknown(), outcome_unknown, "{status}");
        assert_eq!(
            code.as_deref(),
            Some("ERROR_CODE_POLICY_UNAVAILABLE"),
            "{status}: {err:?}"
        );
    }
}
