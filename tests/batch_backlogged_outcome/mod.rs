//! A whole `orders.batch_create` or `orders.batch_cancel` answered
//! `PAIR_BACKLOGGED`, `CELL_BACKLOGGED` or `SHARD_BACKLOGGED` may already have
//! applied some of its items: an unknown outcome, not retryable. The same
//! answer to a single order is still a refusal that changed nothing. Each call
//! goes to a local server; nothing is live.

use super::hardening_support::{HttpScript, MockHttpServer, pid};
use base64::Engine as _;
use buffa::{Enumeration as _, Message as _};
use polyester::models::{
    BatchCancelItem, CreateOrderParams, CreateOrderType, CreateSide, CreateTimeInForce, OrderKey,
    SubAccountScope,
};
use polyester::proto::orders::v1::{ErrorCode, ErrorDetail};
use polyester::public_id::IdKind;
use polyester::{Client, Config, Error, Price, Quantity};
use serde_json::json;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[derive(Debug, Clone, Copy)]
enum Form {
    ConnectDetail,
    ConnectMessage,
    Rest,
}

fn refusal(code: &str, form: Form) -> HttpScript {
    let (content_type, body) = match form {
        Form::ConnectDetail => {
            let detail = ErrorDetail {
                code: ErrorCode::from_proto_name(&format!("ERROR_CODE_{code}"))
                    .expect(code)
                    .into(),
                ..Default::default()
            };
            let value =
                base64::engine::general_purpose::STANDARD_NO_PAD.encode(detail.encode_to_vec());
            (
                "application/json",
                json!({
                    "code": "unavailable",
                    "message": "busy",
                    "details": [{"type": "orders.v1.ErrorDetail", "value": value}],
                }),
            )
        }
        Form::ConnectMessage => (
            "application/json",
            json!({"code": "unavailable", "message": code}),
        ),
        Form::Rest => (
            "application/problem+json",
            json!({"code": code, "status": 503, "detail": "busy"}),
        ),
    };
    let body = body.to_string();
    HttpScript::Raw {
        status: 503,
        headers: vec![
            ("Content-Type".into(), content_type.into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.into_bytes(),
    }
}

fn order() -> CreateOrderParams {
    let mut params = CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
    params.quantity =
        Some(Quantity::from_decimal_str("0.001", 8, Some("BTC-USDT".into()), Some(1)).unwrap());
    params.price = Some(Price::from_decimal_str("60000", Some("BTC-USDT".into())).unwrap());
    params.time_in_force = Some(CreateTimeInForce::Gtc);
    params
}

/// The errors of a batch create, a batch cancel, a create and a cancel, each
/// answered `code`.
async fn errors(code: &'static str, form: Form) -> [(&'static str, Error); 4] {
    let http = MockHttpServer::spawn(move |_| refusal(code, form)).await;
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
    let orders = &client.orders;
    let id = pid(IdKind::Order, 44);
    let request_id = || Some("batch-1".to_owned());
    [
        (
            "batch_create",
            orders
                .batch_create(vec![order()], SubAccountScope::Default, request_id())
                .await
                .expect_err("refused"),
        ),
        (
            "batch_cancel",
            orders
                .batch_cancel(
                    vec![BatchCancelItem {
                        key: OrderKey::OrderId(id.clone()),
                        symbol_id: None,
                    }],
                    SubAccountScope::Default,
                    request_id(),
                )
                .await
                .expect_err("refused"),
        ),
        ("create", orders.create(order()).await.expect_err("refused")),
        (
            "cancel",
            orders
                .cancel_by_order_id(&id, SubAccountScope::Default)
                .await
                .expect_err("refused"),
        ),
    ]
}

#[tokio::test]
async fn backlogged_leaves_only_a_batch_outcome_unknown() {
    for code in ["PAIR_BACKLOGGED", "CELL_BACKLOGGED", "SHARD_BACKLOGGED"] {
        for form in [Form::ConnectDetail, Form::ConnectMessage, Form::Rest] {
            for (method, err) in errors(code, form).await {
                let case = format!("{method} {code} {form:?}: {err:?}");
                let batch = method.starts_with("batch_");
                assert_eq!(err.mutation_outcome_unknown(), batch, "{case}");
                assert_eq!(err.is_retryable(), !batch, "{case}");
                assert_eq!(
                    err.answer().map(|answer| answer.status),
                    Some(503),
                    "{case}"
                );
                let named = match &err {
                    Error::Server { code, .. } if batch => code.clone(),
                    Error::AdmissionUnavailable { code, .. } if !batch => Some(code.clone()),
                    _ => panic!("{case}"),
                };
                assert_eq!(named, Some(format!("ERROR_CODE_{code}")), "{case}");
            }
        }
    }
}

#[tokio::test]
async fn another_busy_refusal_of_a_batch_stays_retryable() {
    for (method, err) in errors("SETTLEMENT_BACKLOGGED", Form::ConnectDetail).await {
        assert!(err.is_retryable(), "{method}: {err:?}");
        assert!(!err.mutation_outcome_unknown(), "{method}: {err:?}");
    }
}
