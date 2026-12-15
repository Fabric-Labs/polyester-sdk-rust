//! A client order ID is sent exactly as given, never trimmed. A blank one
//! (`Some("")` or whitespace) is refused before sending, where it was sent as
//! no ID and the order placed without the caller's lookup key: on create,
//! `create_params`, batch create items, a modify's and a batch replace's new
//! ID. A padded one keeps its spaces, so it breaks the contract's rule and is
//! refused with `ERROR_CODE_INVALID_CLIENT_ORDER_ID`, the code the API
//! answers, or, on a batch create item, sent for the API to refuse alone.
//! Reads and cancels by client order ID refuse a blank one, as before, and
//! send the rest as given. A blank market filter on the order history is
//! refused, as on the trade and trigger lists.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{
    BatchReplaceItem, CreateOrderParams, CreateOrderType, CreateSide, CreateTimeInForce,
    ListOrderHistoryOpts, ModifyOrderParams, OrderKey, SubAccountScope,
};
use polyester::proto::orders::v1::{BatchCreateOrdersRequest, CreateOrderRequest};
use polyester::services::OrdersService;
use polyester::{Client, Config, Error, Price, Quantity};
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CREATE: &str = "/orders.v1.OrdersService/CreateOrder";
const BATCH_CREATE: &str = "/orders.v1.OrdersService/BatchCreateOrders";
const INVALID: &str = "ERROR_CODE_INVALID_CLIENT_ORDER_ID";

type Seen = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// A client whose server records every request and answers none of them.
async fn recording() -> (Client, MockHttpServer, Seen) {
    let seen: Seen = Arc::default();
    let record = seen.clone();
    let http = MockHttpServer::spawn(move |req| {
        record
            .lock()
            .unwrap()
            .push((req.path.clone(), req.body.clone()));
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
    .expect("client");
    client
        .catalogs
        .hydrate_spot_config_json(json!({
            "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8, "quote_quantity_scale": 6}]
        }))
        .expect("catalog");
    (client, http, seen)
}

fn sent<M: buffa::Message + Default>(seen: &Seen, path: &str) -> M {
    let seen = seen.lock().unwrap();
    let body = &seen
        .iter()
        .find(|(p, _)| p == path)
        .unwrap_or_else(|| panic!("nothing sent to {path}"))
        .1;
    M::decode_from_slice(body).expect("request")
}

fn quantity() -> Quantity {
    Quantity::from_decimal_str("0.01", 8, Some("BTC-USDT".into()), Some(1)).unwrap()
}

fn price() -> Price {
    Price::from_decimal_str("60000", Some("BTC-USDT".into())).unwrap()
}

fn limit_order(client_order_id: Option<&str>) -> CreateOrderParams {
    let mut params = CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
    params.quantity = Some(quantity());
    params.price = Some(price());
    params.time_in_force = Some(CreateTimeInForce::Gtc);
    params.client_order_id = client_order_id.map(str::to_owned);
    params
}

fn modify(new_client_order_id: &str) -> ModifyOrderParams {
    ModifyOrderParams {
        symbol: "BTC-USDT".into(),
        key: OrderKey::OrderId("ord_9".into()),
        subaccount_id: SubAccountScope::Default,
        request_id: None,
        new_price: Some(price()),
        new_qty: None,
        new_attached_risk: None,
        clear_attached_risk: false,
        behavior: None,
        new_client_order_id: Some(new_client_order_id.into()),
    }
}

fn replace_item(new_client_order_id: &str) -> BatchReplaceItem {
    BatchReplaceItem {
        key: OrderKey::OrderId("ord_9".into()),
        new_price: Some(price()),
        new_qty: None,
        new_attached_risk: None,
        clear_attached_risk: false,
        new_client_order_id: Some(new_client_order_id.into()),
    }
}

fn assert_blank_refused(result: Result<(), Error>, label: &str) {
    let err = result.expect_err(label);
    assert!(
        matches!(&err, Error::Validation(message) if message.contains("blank")),
        "{label}: {err:?}"
    );
}

fn assert_invalid(result: Result<(), Error>, label: &str) {
    let err = result.expect_err(label);
    assert!(
        matches!(&err, Error::Api { code, .. } if code == INVALID),
        "{label}: {err:?}"
    );
}

#[tokio::test]
async fn a_blank_client_order_id_is_refused_before_sending() {
    let (client, http, _seen) = recording().await;
    let o = &client.orders;
    for id in ["", "   "] {
        assert_blank_refused(
            o.create(limit_order(Some(id))).await.map(drop),
            &format!("create {id:?}"),
        );
        let params = OrdersService::create_params(
            "BTC-USDT",
            CreateSide::Buy,
            CreateOrderType::Limit,
            quantity(),
            Some(price()),
            Some(id),
        );
        assert_blank_refused(
            o.create(params).await.map(drop),
            &format!("create_params {id:?}"),
        );
        assert_blank_refused(
            o.batch_create(
                vec![limit_order(Some("fine-1")), limit_order(Some(id))],
                SubAccountScope::Default,
                None,
            )
            .await
            .map(drop),
            &format!("batch_create {id:?}"),
        );
        assert_blank_refused(
            o.modify(modify(id)).await.map(drop),
            &format!("modify {id:?}"),
        );
        assert_blank_refused(
            o.batch_replace(
                vec![replace_item(id)],
                "BTC-USDT",
                SubAccountScope::Default,
                None,
            )
            .await
            .map(drop),
            &format!("batch_replace {id:?}"),
        );
    }
    assert_eq!(
        http.requests.load(Ordering::SeqCst),
        0,
        "a blank ID was sent"
    );
}

#[tokio::test]
async fn a_padded_client_order_id_is_never_trimmed() {
    let (client, http, seen) = recording().await;
    let o = &client.orders;
    let padded = " cid-1 ";
    assert_invalid(
        o.create(limit_order(Some(padded))).await.map(drop),
        "create",
    );
    assert_invalid(o.modify(modify(padded)).await.map(drop), "modify");
    assert_invalid(
        o.batch_replace(
            vec![replace_item(padded)],
            "BTC-USDT",
            SubAccountScope::Default,
            None,
        )
        .await
        .map(drop),
        "batch_replace",
    );
    assert_invalid(
        o.get(
            OrderKey::ClientOrderId(padded.into()),
            SubAccountScope::Default,
        )
        .await
        .map(drop),
        "get",
    );
    assert_invalid(
        o.cancel_by_client_order_id(padded, Some("BTC-USDT"), SubAccountScope::Default)
            .await
            .map(drop),
        "cancel",
    );
    assert_eq!(
        http.requests.load(Ordering::SeqCst),
        0,
        "a padded ID was sent"
    );
    // A batch create item is sent as given, for the API to refuse alone.
    let _ = o
        .batch_create(
            vec![limit_order(Some("fine-1")), limit_order(Some(padded))],
            SubAccountScope::Default,
            None,
        )
        .await;
    let batch: BatchCreateOrdersRequest = sent(&seen, BATCH_CREATE);
    assert_eq!(batch.items[1].client_order_id, padded);
}

/// Two batch replace items name the same order only when their client order
/// IDs are equal as given: a padded one names no other item's order, and
/// breaks the rule itself, at its item.
#[tokio::test]
async fn batch_replace_compares_client_order_ids_as_given() {
    let (client, http, _seen) = recording().await;
    let key = |id: &str| BatchReplaceItem {
        key: OrderKey::ClientOrderId(id.into()),
        ..replace_item("new-1")
    };
    let err = client
        .orders
        .batch_replace(
            vec![key("known-id"), key(" known-id ")],
            "BTC-USDT",
            SubAccountScope::Default,
            None,
        )
        .await
        .expect_err("a padded key");
    assert!(
        matches!(&err, Error::Api { code, .. } if code == INVALID),
        "{err:?}"
    );
    let [violation] = err.violations() else {
        panic!("one violation: {err:?}");
    };
    assert_eq!(violation.field_path, "items[1].client_order_id");
    assert_eq!(violation.rule_id, "string.pattern");
    assert_eq!(
        http.requests.load(Ordering::SeqCst),
        0,
        "a padded key was sent"
    );
}

#[tokio::test]
async fn a_client_order_id_keeping_the_rule_is_sent_as_given() {
    let (client, _http, seen) = recording().await;
    let _ = client.orders.create(limit_order(Some("cid-1"))).await;
    let create: CreateOrderRequest = sent(&seen, CREATE);
    assert_eq!(create.order.client_order_id, "cid-1");
}

#[tokio::test]
async fn a_blank_order_history_symbol_is_refused() {
    let (client, http, _seen) = recording().await;
    for symbol in ["", "   "] {
        let err = client
            .orders
            .list_history_with(ListOrderHistoryOpts {
                symbol: Some(symbol.into()),
                ..Default::default()
            })
            .await
            .expect_err("a blank symbol");
        assert!(
            matches!(&err, Error::Validation(message)
                if message.contains("symbol must not be blank; leave it None to match every market")),
            "{symbol:?}: {err:?}"
        );
    }
    assert_eq!(
        http.requests.load(Ordering::SeqCst),
        0,
        "a blank filter was sent"
    );
}
