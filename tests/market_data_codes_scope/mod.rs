//! `PRICE_BAND_STALE`, `PRICE_BAND_UNKNOWN`, `AUCTION_STALE` and
//! `AUCTION_UNKNOWN` belong to the price band and auction reads. An
//! `unavailable` answer to any other call that names one, in a ConnectRPC
//! message or a REST problem, proves nothing: a write keeps an unknown outcome
//! and is never retryable. Each call goes to a local server; nothing is live.

use super::hardening_support::{HttpScript, MockHttpServer, pid};
use polyester::models::{
    BatchCancelItem, CreateOrderParams, CreateOrderType, CreateSide, CreateTimeInForce, OrderKey,
    SubAccountScope,
};
use polyester::public_id::IdKind;
use polyester::{Client, Config, Error, Price, Quantity};
use serde_json::json;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

const CODES: [&str; 4] = [
    "PRICE_BAND_STALE",
    "PRICE_BAND_UNKNOWN",
    "AUCTION_STALE",
    "AUCTION_UNKNOWN",
];

/// How the server names the code.
#[derive(Debug, Clone, Copy)]
enum Form {
    ConnectMessage,
    ConnectDetail,
    Rest,
}

const FORMS: [Form; 3] = [Form::ConnectMessage, Form::ConnectDetail, Form::Rest];

/// A client of a server that answers every call HTTP 503 naming `code`.
async fn client(code: &'static str, form: Form) -> (Client, MockHttpServer) {
    let http = MockHttpServer::spawn(move |_| {
        let (content_type, body) = match form {
            Form::ConnectMessage => (
                "application/json",
                json!({"code": "unavailable", "message": code}),
            ),
            Form::ConnectDetail => (
                "application/json",
                json!({
                    "code": "unavailable",
                    "message": code,
                    "details": [{"type": "marketdata.v1.ErrorDetail", "value": "EAY"}],
                }),
            ),
            Form::Rest => (
                "application/problem+json",
                json!({"code": code, "status": 503, "detail": code}),
            ),
        };
        HttpScript::Raw {
            status: 503,
            headers: vec![("Content-Type".into(), content_type.into())],
            body: body.to_string().into_bytes(),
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
    (client, http)
}

fn order() -> CreateOrderParams {
    let mut params = CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
    params.quantity =
        Some(Quantity::from_decimal_str("0.001", 8, Some("BTC-USDT".into()), Some(1)).unwrap());
    params.price = Some(Price::from_decimal_str("60000", Some("BTC-USDT".into())).unwrap());
    params.time_in_force = Some(CreateTimeInForce::Gtc);
    params
}

/// Adds the call to `misread` unless its outcome is unknown and it is not
/// retryable, so one run names every call that reads the code wrongly.
fn check_unknown_outcome(
    misread: &mut Vec<String>,
    call: &str,
    code: &str,
    form: Form,
    err: &Error,
) {
    let unknown = matches!(err, Error::Server { .. })
        && err.mutation_outcome_unknown()
        && !err.is_retryable()
        && err.to_string().contains(code);
    if !unknown {
        misread.push(format!("{call} {code} {form:?}: {err}"));
    }
}

#[tokio::test]
async fn a_write_answered_a_market_data_code_keeps_an_unknown_outcome() {
    let id = pid(IdKind::Order, 44);
    let trigger = pid(IdKind::Trigger, 45);
    let own = SubAccountScope::Default;
    let mut misread = Vec::new();
    for code in CODES {
        for form in FORMS {
            let (client, _http) = client(code, form).await;
            let orders = &client.orders;
            let request_id = || Some("batch-1".to_owned());
            let item = BatchCancelItem {
                key: OrderKey::OrderId(id.clone()),
                symbol_id: None,
            };
            for (call, err) in [
                ("create", orders.create(order()).await.err()),
                (
                    "batch_create",
                    orders
                        .batch_create(vec![order()], own, request_id())
                        .await
                        .err(),
                ),
                ("cancel", orders.cancel_by_order_id(&id, own).await.err()),
                (
                    "batch_cancel",
                    orders
                        .batch_cancel(vec![item], own, request_id())
                        .await
                        .err(),
                ),
                (
                    "trigger cancel",
                    client.triggers.cancel_by_id(&trigger, own).await.err(),
                ),
            ] {
                check_unknown_outcome(&mut misread, call, code, form, &err.expect("refused"));
            }
        }
    }
    assert!(misread.is_empty(), "{}", misread.join("\n"));
}

#[tokio::test]
async fn another_market_data_read_does_not_take_the_codes() {
    let mut misread = Vec::new();
    for code in CODES {
        for form in FORMS {
            let (client, _http) = client(code, form).await;
            let market_data = &client.market_data;
            for (call, err) in [
                (
                    "get_trades",
                    market_data.get_trades("BTC-USDT", None).await.err(),
                ),
                ("get_spot_config", market_data.get_spot_config().await.err()),
            ] {
                check_unknown_outcome(&mut misread, call, code, form, &err.expect("refused"));
            }
        }
    }
    assert!(misread.is_empty(), "{}", misread.join("\n"));
}
