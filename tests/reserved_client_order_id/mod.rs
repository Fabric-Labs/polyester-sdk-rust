//! The API reserves the client order ID prefix `trg:` for the orders a
//! trigger places. A new order is refused before sending when its client
//! order ID starts with it, on create and preview, with the code the API
//! answers, `ERROR_CODE_INVALID_CLIENT_ORDER_ID`. The check is
//! case-sensitive and on the literal prefix only. A batch create item with
//! one is sent: the API rejects that item alone, with the same code.
//!
//! A modify or batch replace that sets a `trg:` name as the new client
//! order ID is sent: an order a trigger placed may keep its own name, and
//! only the server knows whether it is the order's own. Reads, cancels and
//! modifies that name a trigger's order by its client order ID are sent too.
//!
//! The prefix `liq:` is reserved for the orders the exchange places to
//! liquidate an account. A new order named with it is refused before sending
//! as one named `trg:` is, and so is a modify's or a batch replace's new
//! client order ID starting with it: no order takes a `liq:` name by a
//! change, and an order already named so takes no change.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{
    BatchReplaceItem, CreateOrderParams, CreateOrderType, CreateSide, CreateTimeInForce,
    ModifyOrderParams, OrderKey, PreviewOrderParams, SubAccountScope,
};
use polyester::proto::orders::v1::{
    BatchCreateOrdersRequest, BatchReplaceOrdersRequest, CancelOrderRequest, CreateOrderRequest,
    GetOrderRequest, ModifyOrderRequest, PreviewOrderRequest, batch_replace_order_item,
    cancel_order_request, get_order_request, modify_order_request,
};
use polyester::{Client, Config, Error, Price, Quantity};
use serde_json::json;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CREATE: &str = "/orders.v1.OrdersService/CreateOrder";
const PREVIEW: &str = "/orders.v1.OrdersService/PreviewOrder";
const BATCH_CREATE: &str = "/orders.v1.OrdersService/BatchCreateOrders";
const MODIFY: &str = "/orders.v1.OrdersService/ModifyOrder";
const BATCH_REPLACE: &str = "/orders.v1.OrdersService/BatchReplaceOrders";
const CANCEL: &str = "/orders.v1.OrdersService/CancelOrder";
const GET: &str = "/orders.v1.OrdersReadService/GetOrder";
/// The name a trigger gave the order it placed.
const CHILD: &str = "trg:40:1";

type Seen = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// A client whose server records every request and answers none of them:
/// what is checked is what was sent.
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

/// The body of the one request sent to `path`.
fn sent<M: buffa::Message + Default>(seen: &Seen, path: &str) -> M {
    let seen = seen.lock().unwrap();
    let bodies: Vec<_> = seen.iter().filter(|(p, _)| p == path).collect();
    assert!(!bodies.is_empty(), "nothing sent to {path}");
    M::decode_from_slice(&bodies[0].1).expect("request")
}

fn quantity() -> Quantity {
    Quantity::from_decimal_str("0.01", 8, Some("BTC-USDT".into()), Some(1)).unwrap()
}

fn price() -> Price {
    Price::from_decimal_str("60000", Some("BTC-USDT".into())).unwrap()
}

fn limit_order(client_order_id: &str) -> CreateOrderParams {
    let mut params = CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
    params.quantity = Some(quantity());
    params.price = Some(price());
    params.time_in_force = Some(CreateTimeInForce::Gtc);
    params.client_order_id = Some(client_order_id.into());
    params
}

fn preview(client_order_id: &str) -> PreviewOrderParams {
    let mut params = PreviewOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
    params.quantity = Some(quantity());
    params.price = Some(price());
    params.time_in_force = Some(CreateTimeInForce::Gtc);
    params.client_order_id = Some(client_order_id.into());
    params
}

fn assert_reserved(err: &Error, label: &str) {
    assert!(
        matches!(err, Error::Api { code, message, violations, .. }
            if code == "ERROR_CODE_INVALID_CLIENT_ORDER_ID" && message.contains("trg:")
                && violations.len() == 1
                && violations[0].field_path == "order.client_order_id"
                && violations[0].rule_id == "reserved_prefix"),
        "{label}: {err:?}"
    );
    assert!(!err.is_retryable(), "{label}: {err:?}");
}

#[tokio::test]
async fn a_new_order_named_with_the_trigger_prefix_is_refused_before_sending() {
    let (client, http, seen) = recording().await;
    for id in ["trg:1", CHILD, "trg:"] {
        let err = client.orders.create(limit_order(id)).await.unwrap_err();
        assert_reserved(&err, &format!("create {id:?}"));
        let err = client.orders.preview(preview(id)).await.unwrap_err();
        assert_reserved(&err, &format!("preview {id:?}"));
    }
    assert!(seen.lock().unwrap().is_empty(), "a refused order was sent");
    assert_eq!(
        http.requests.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a refused order was sent"
    );
}

/// A batch create item named with the prefix is sent as given, as any client
/// order ID is: the API rejects that item alone, with
/// `ERROR_CODE_INVALID_CLIENT_ORDER_ID`, and admits the others.
#[tokio::test]
async fn a_batch_create_item_named_with_the_trigger_prefix_is_sent() {
    for (id, want) in [
        ("trg:1", "trg:1"),
        (CHILD, CHILD),
        (" trg:40:1 ", " trg:40:1 "),
        ("trg:", "trg:"),
    ] {
        let (client, _http, seen) = recording().await;
        client
            .orders
            .batch_create(
                vec![limit_order("fine-1"), limit_order(id)],
                SubAccountScope::Default,
                None,
            )
            .await
            .expect_err("the server answers none");
        let req: BatchCreateOrdersRequest = sent(&seen, BATCH_CREATE);
        let ids: Vec<_> = req
            .items
            .iter()
            .map(|i| i.client_order_id.as_str())
            .collect();
        assert_eq!(ids, ["fine-1", want], "{id:?}");
    }
}

/// Only the literal, lowercase prefix is reserved.
#[tokio::test]
async fn other_client_order_ids_are_sent() {
    for id in ["TRG:1", "Trg:1", "xtrg:1", "trg-1", "trg", "trg.1"] {
        let (client, _http, seen) = recording().await;
        let _ = client.orders.create(limit_order(id)).await;
        let create: CreateOrderRequest = sent(&seen, CREATE);
        assert_eq!(create.order.as_option().unwrap().client_order_id, id);
        let _ = client.orders.preview(preview(id)).await;
        let preview: PreviewOrderRequest = sent(&seen, PREVIEW);
        assert_eq!(preview.order.as_option().unwrap().client_order_id, id);
        let _ = client
            .orders
            .batch_create(vec![limit_order(id)], SubAccountScope::Default, None)
            .await;
        let batch: BatchCreateOrdersRequest = sent(&seen, BATCH_CREATE);
        assert_eq!(batch.items[0].client_order_id, id);
    }
}

/// A modify and a batch replace may give an order a `trg:` name: an order a
/// trigger placed keeps its own name, and the server answers for any other.
/// Reads and cancels by a trigger's order name are sent as before.
#[tokio::test]
async fn modify_replace_and_lookups_send_trigger_names() {
    let (client, _http, seen) = recording().await;
    let _ = client
        .orders
        .modify(ModifyOrderParams {
            symbol: "BTC-USDT".into(),
            key: OrderKey::ClientOrderId(CHILD.into()),
            subaccount_id: SubAccountScope::Default,
            request_id: None,
            new_price: Some(price()),
            new_qty: None,
            new_attached_risk: None,
            clear_attached_risk: false,
            behavior: None,
            new_client_order_id: Some(CHILD.into()),
        })
        .await;
    let modify: ModifyOrderRequest = sent(&seen, MODIFY);
    assert_eq!(modify.new_client_order_id, CHILD);
    assert_eq!(
        modify.key,
        Some(modify_order_request::Key::ClientOrderId(CHILD.into()))
    );

    let _ = client
        .orders
        .batch_replace(
            vec![BatchReplaceItem {
                key: OrderKey::ClientOrderId(CHILD.into()),
                new_price: Some(price()),
                new_qty: None,
                new_attached_risk: None,
                clear_attached_risk: false,
                new_client_order_id: Some(CHILD.into()),
            }],
            "BTC-USDT",
            SubAccountScope::Default,
            None,
        )
        .await;
    let replace: BatchReplaceOrdersRequest = sent(&seen, BATCH_REPLACE);
    assert_eq!(replace.items[0].new_client_order_id, CHILD);
    assert_eq!(
        replace.items[0].key,
        Some(batch_replace_order_item::Key::ClientOrderId(CHILD.into()))
    );

    let _ = client
        .orders
        .cancel_by_client_order_id(CHILD, Some("BTC-USDT"), SubAccountScope::Default)
        .await;
    let cancel: CancelOrderRequest = sent(&seen, CANCEL);
    assert_eq!(
        cancel.key,
        Some(cancel_order_request::Key::ClientOrderId(CHILD.into()))
    );

    let _ = client
        .orders
        .get(
            OrderKey::ClientOrderId(CHILD.into()),
            SubAccountScope::Default,
        )
        .await;
    let get: GetOrderRequest = sent(&seen, GET);
    assert_eq!(
        get.key,
        Some(get_order_request::Key::ClientOrderId(CHILD.into()))
    );
}

fn assert_liquidation_reserved(err: &Error, label: &str) {
    assert!(
        matches!(err, Error::Api { code, message, .. }
            if code == "ERROR_CODE_INVALID_CLIENT_ORDER_ID" && message.contains("liq:")),
        "{label}: {err:?}"
    );
    assert!(!err.is_retryable(), "{label}: {err:?}");
}

fn modify_to(new_client_order_id: &str) -> ModifyOrderParams {
    ModifyOrderParams {
        symbol: "BTC-USDT".into(),
        key: OrderKey::ClientOrderId("mine-1".into()),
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

fn replace_to(new_client_order_id: &str) -> BatchReplaceItem {
    BatchReplaceItem {
        key: OrderKey::ClientOrderId("mine-1".into()),
        new_price: Some(price()),
        new_qty: None,
        new_attached_risk: None,
        clear_attached_risk: false,
        new_client_order_id: Some(new_client_order_id.into()),
    }
}

#[tokio::test]
async fn a_liquidation_prefix_is_refused_before_sending() {
    let (client, http, seen) = recording().await;
    for id in ["liq:1", "liq:acc:9", "liq:"] {
        let err = client.orders.create(limit_order(id)).await.unwrap_err();
        assert_liquidation_reserved(&err, &format!("create {id:?}"));
        let err = client.orders.preview(preview(id)).await.unwrap_err();
        assert_liquidation_reserved(&err, &format!("preview {id:?}"));
        let err = client.orders.modify(modify_to(id)).await.unwrap_err();
        assert_liquidation_reserved(&err, &format!("modify {id:?}"));
        let err = client
            .orders
            .batch_replace(
                vec![replace_to(id)],
                "BTC-USDT",
                SubAccountScope::Default,
                None,
            )
            .await
            .unwrap_err();
        assert_liquidation_reserved(&err, &format!("batch replace {id:?}"));
    }
    assert!(
        seen.lock().unwrap().is_empty(),
        "a refused request was sent"
    );
    assert_eq!(http.requests.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// A batch create item named `liq:` is sent as given, as one named `trg:` is:
/// the API rejects that item alone. Only the literal, lowercase prefix is
/// reserved.
#[tokio::test]
async fn a_batch_item_or_another_case_of_the_liquidation_prefix_is_sent() {
    let (client, _http, seen) = recording().await;
    client
        .orders
        .batch_create(
            vec![limit_order("fine-1"), limit_order("liq:1")],
            SubAccountScope::Default,
            None,
        )
        .await
        .expect_err("the server answers none");
    let req: BatchCreateOrdersRequest = sent(&seen, BATCH_CREATE);
    assert_eq!(req.items[1].client_order_id, "liq:1");
    for id in ["LIQ:1", "liq-1", "xliq:1"] {
        let (client, _http, seen) = recording().await;
        let _ = client.orders.create(limit_order(id)).await;
        let create: CreateOrderRequest = sent(&seen, CREATE);
        assert_eq!(create.order.as_option().unwrap().client_order_id, id);
        let _ = client.orders.modify(modify_to(id)).await;
        let modify: ModifyOrderRequest = sent(&seen, MODIFY);
        assert_eq!(modify.new_client_order_id, id);
    }
}
