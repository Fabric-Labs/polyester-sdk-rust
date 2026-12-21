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

    let replace = |item: BatchReplaceItem| async {
        o.batch_replace(
            vec![replace_item("ord_9"), item],
            PAIR,
            SubAccountScope::Default,
            None,
        )
        .await
        .map(drop)
    };
    let mut other_pair = replace_item("ord_A");
    other_pair.new_price = Some(price(Some("ETH-USDT")));
    check(
        "batch_replace new_price for another pair",
        mismatch(
            replace(other_pair).await,
            None,
            "items[1]: price symbol mismatch: value is for ETH-USDT, destination is BTC-USDT",
        ),
    );
    // A finer scale that divides evenly to the pair's keeps the mismatch,
    // which names no field; one with a digit past the pair's scale is off
    // its step and names its field (QTY_STEP_SIZE).
    let mut finer = replace_item("ord_A");
    finer.new_price = None;
    finer.new_qty =
        Some(Quantity::from_decimal_str("0.00000001", 9, Some(PAIR.into()), Some(1)).unwrap());
    check(
        "batch_replace new_qty at a finer scale than the pair's",
        mismatch(
            replace(finer).await,
            None,
            "items[1]: quantity scale mismatch: value scale is 9, destination is 8",
        ),
    );
    let mut new_id = replace_item("ord_A");
    new_id.new_client_order_id = Some("a b".into());
    // It names its field, under the item's index, so it keeps its message.
    let got = replace(new_id).await;
    let named = match &got {
        Err(Error::Api {
            code,
            message,
            violations,
            answer: None,
            ..
        }) => {
            code == "ERROR_CODE_INVALID_CLIENT_ORDER_ID"
                && message
                    == "new_client_order_id contains invalid characters; allowed: A-Z a-z 0-9 . _ : / -"
                && violations
                    .iter()
                    .map(|v| (v.field_path.as_str(), v.rule_id.as_str()))
                    .eq([("items[1].new_client_order_id", "string.pattern")])
        }
        _ => false,
    };
    check(
        "batch_replace new_client_order_id keeps its message",
        (!named).then(|| format!("got {got:?}")),
    );

    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}
