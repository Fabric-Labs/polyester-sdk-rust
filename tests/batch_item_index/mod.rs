//! A batch refusal made before sending that names no field names the item
//! it refuses before its message, `items[i]: `, with its error and code
//! unchanged; one that names a field names the item in the field's path
//! (`items[i].`) and keeps its message. Nothing is sent. The cases the
//! create, cancel and order key suites don't already cover, and the
//! refusals that keep their message, as the Go SDK's do.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{
    BatchReplaceItem, CreateOrderParams, CreateOrderType, CreateSide, OrderKey, SubAccountScope,
};
use polyester::{Client, Config, Error, Price, Quantity};
use serde_json::json;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const PAIR: &str = "BTC-USDT";

/// A client whose server counts every request and answers none, with a spot
/// catalog that lists [`PAIR`].
async fn client() -> (Client, Arc<Mutex<Vec<String>>>, MockHttpServer) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_server = seen.clone();
    let http = MockHttpServer::spawn(move |req| {
        seen_server.lock().unwrap().push(req.path.clone());
        HttpScript::NotFound
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .unwrap();
    client
        .catalogs
        .hydrate_spot_config_json(json!({
            "pairs": [{"symbol": PAIR, "symbol_id": 1, "base_quantity_scale": 8, "quote_quantity_scale": 6}]
        }))
        .unwrap();
    (client, seen, http)
}

fn price(symbol: Option<&str>) -> Price {
    Price::from_decimal_str("100", symbol.map(Into::into)).unwrap()
}

fn limit(client_order_id: Option<&str>) -> CreateOrderParams {
    let mut p = CreateOrderParams::new(PAIR, CreateSide::Buy, CreateOrderType::Limit);
    p.quantity = Some(Quantity::from_decimal_str("0.001", 8, Some(PAIR.into()), Some(1)).unwrap());
    p.price = Some(price(Some(PAIR)));
    p.client_order_id = client_order_id.map(Into::into);
    p
}

fn replace_item(order_id: &str) -> BatchReplaceItem {
    BatchReplaceItem {
        key: OrderKey::OrderId(order_id.into()),
        new_price: Some(price(None)),
        new_qty: None,
        new_attached_risk: None,
        clear_attached_risk: false,
        new_client_order_id: None,
    }
}

/// The refusal must be `Error::Validation` with `message`, or, when `code`
/// is set, `Error::Api` with that code, `message` and no violation.
fn mismatch(result: polyester::Result<()>, code: Option<&str>, message: &str) -> Option<String> {
    match (result, code) {
        (Err(Error::Validation(got)), None) if got == message => None,
        (
            Err(Error::Api {
                code: got_code,
                message: got,
                violations,
                answer: None,
                ..
            }),
            Some(code),
        ) if got_code == code && got == message && violations.is_empty() => None,
        (other, _) => Some(format!("got {other:?}, want {code:?} {message:?}")),
    }
}

#[tokio::test]
async fn a_batch_item_refusal_with_no_field_names_the_item() {
    let (client, seen, _http) = client().await;
    let o = &client.orders;
    let mut failures = Vec::new();
    let mut check = |name: &str, why: Option<String>| {
        if let Some(why) = why {
            failures.push(format!("{name}: {why}"));
        }
    };

    let result = o
        .batch_create(
            vec![limit(None), limit(Some("c1")), limit(Some("c1"))],
            SubAccountScope::Default,
            None,
        )
        .await
        .map(drop);
    // The Go SDK sends a reused client order ID, so it has no such refusal
    // to name the item in: the message is kept.
    check(
        "batch_create duplicate client order ID keeps its message",
        mismatch(
            result,
            None,
            "duplicate client_order_id \"c1\" in batch_create",
        ),
    );

    let mut scoped = limit(None);
    scoped.subaccount_id = SubAccountScope::Id(5);
    let result = o
        .batch_create(vec![limit(None), scoped], SubAccountScope::Default, None)
        .await
        .map(drop);
    check(
        "batch_create item scope",
        mismatch(
            result,
            None,
            "items[1]: batch_create item scope is unsupported; use the batch-level subaccount_id",
        ),
    );

    let result = o
        .batch_create(
            vec![limit(None), limit(Some("trg:1"))],
            SubAccountScope::Default,
            None,
        )
        .await
        .map(drop);
    check(
        "batch_create client order ID with the trigger prefix",
        mismatch(
            result,
            Some("ERROR_CODE_INVALID_CLIENT_ORDER_ID"),
            "items[1]: client_order_id \"trg:1\" starts with \"trg:\", which the API reserves for the orders a trigger places",
        ),
    );

    let replace = |item: BatchReplaceItem| async {
        o.batch_replace(
            vec![replace_item("9"), item],
            PAIR,
            SubAccountScope::Default,
            None,
        )
        .await
        .map(drop)
    };
    let mut other_pair = replace_item("A");
    other_pair.new_price = Some(price(Some("ETH-USDT")));
    check(
        "batch_replace new_price for another pair",
        mismatch(
            replace(other_pair).await,
            None,
            "items[1]: price symbol mismatch: value is for ETH-USDT, destination is BTC-USDT",
        ),
    );
    let mut finer = replace_item("A");
    finer.new_price = None;
    finer.new_qty =
        Some(Quantity::from_decimal_str("0.000000001", 9, Some(PAIR.into()), Some(1)).unwrap());
    check(
        "batch_replace new_qty finer than the pair's scale",
        mismatch(
            replace(finer).await,
            None,
            "items[1]: quantity scale mismatch: value scale is 9, destination is 8",
        ),
    );
    let mut new_id = replace_item("A");
    new_id.new_client_order_id = Some("a b".into());
    // The Go SDK names this refusal's field, so it keeps its message.
    check(
        "batch_replace new_client_order_id keeps its message",
        mismatch(
            replace(new_id).await,
            Some("ERROR_CODE_INVALID_CLIENT_ORDER_ID"),
            "new_client_order_id contains invalid characters; allowed: A-Z a-z 0-9 . _ : / -",
        ),
    );

    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}
