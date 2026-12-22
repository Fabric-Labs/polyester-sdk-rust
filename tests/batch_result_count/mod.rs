//! A batch create, batch cancel, batch replace or trigger batch cancel answer
//! has one result per requested item, in request order. One with another
//! number of results breaks the response contract: a result could not be
//! matched to its item. Each call goes to a local server; nothing is live.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok, pid};
use polyester::models::{
    BatchCancelItem, BatchReplaceItem, CreateOrderParams, CreateOrderType, CreateSide,
    CreateTimeInForce, OrderKey, SubAccountScope,
};
use polyester::proto::orders::v1::{
    BatchCancelOrdersResponse, BatchCancelResultItem, BatchCreateAccepted,
    BatchCreateOrdersResponse, BatchCreateResultItem, BatchReplaceAdmissionItem,
    BatchReplaceAdmissionStatus, BatchReplaceItemAdmissionStatus, BatchReplaceOrdersResponse,
    ModifyActionTaken, batch_cancel_result_item, batch_create_result_item,
};
use polyester::proto::triggers::v1::{
    BatchCancelTriggersResponse, BatchCancelTriggersResultItem, batch_cancel_triggers_result_item,
};
use polyester::public_id::IdKind;
use polyester::{Client, Config, Error, Price, Quantity};
use serde_json::json;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const METHODS: [&str; 4] = [
    "BatchCreateOrders",
    "BatchCancelOrders",
    "BatchReplaceOrders",
    "BatchCancelTriggers",
];

/// An answer accepting `count` items, its own counts in agreement.
fn answer(path: &str, count: u32) -> HttpScript {
    let ids = 44..44 + u64::from(count);
    match path.rsplit('/').next().unwrap() {
        "BatchCreateOrders" => connect_proto_ok(&BatchCreateOrdersResponse {
            results: ids
                .map(|order_id| BatchCreateResultItem {
                    outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
                        BatchCreateAccepted {
                            order_id,
                            ..Default::default()
                        },
                    ))),
                    ..Default::default()
                })
                .collect(),
            accepted_count: count,
            ..Default::default()
        }),
        "BatchCancelOrders" => connect_proto_ok(&BatchCancelOrdersResponse {
            results: ids
                .map(|order_id| BatchCancelResultItem {
                    status: batch_cancel_result_item::Status::Accepted.into(),
                    order_id,
                    ..Default::default()
                })
                .collect(),
            accepted_count: count,
            ..Default::default()
        }),
        "BatchReplaceOrders" => connect_proto_ok(&BatchReplaceOrdersResponse {
            batch_request_id: 9,
            status: BatchReplaceAdmissionStatus::BATCH_REPLACE_ADMISSION_STATUS_ADMITTED.into(),
            results: ids
                .map(|old_order_id| BatchReplaceAdmissionItem {
                    item_index: (old_order_id - 44) as u32,
                    status: BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_ADMITTED
                        .into(),
                    action_taken: ModifyActionTaken::AMENDED.into(),
                    old_order_id,
                    ..Default::default()
                })
                .collect(),
            accepted_count: count,
            accepted_ts_ns: 1,
            ..Default::default()
        }),
        "BatchCancelTriggers" => connect_proto_ok(&BatchCancelTriggersResponse {
            results: ids
                .map(|trigger_id| BatchCancelTriggersResultItem {
                    status: batch_cancel_triggers_result_item::Status::Accepted.into(),
                    trigger_id,
                    ..Default::default()
                })
                .collect(),
            accepted_count: count,
            ..Default::default()
        }),
        other => panic!("unexpected request: {other}"),
    }
}

fn quantity() -> Quantity {
    Quantity::from_decimal_str("0.001", 8, Some("BTC-USDT".into()), Some(1)).unwrap()
}

fn order() -> CreateOrderParams {
    let mut params = CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
    params.quantity = Some(quantity());
    params.price = Some(Price::from_decimal_str("60000", Some("BTC-USDT".into())).unwrap());
    params.time_in_force = Some(CreateTimeInForce::Gtc);
    params
}

/// How many results `method` returns for a batch of two items answered with
/// `count` results.
async fn call(method: &str, count: u32) -> Result<usize, Error> {
    let http = MockHttpServer::spawn(move |req| answer(&req.path, count)).await;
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
    let scope = SubAccountScope::Default;
    let keys = [44, 45].map(|n| OrderKey::OrderId(pid(IdKind::Order, n)));
    Ok(match method {
        "BatchCreateOrders" => {
            let items = vec![order(), order()];
            let result = client.orders.batch_create(items, scope, None).await?;
            result.results.len()
        }
        "BatchCancelOrders" => {
            let items = keys.map(|key| BatchCancelItem {
                key,
                symbol_id: None,
            });
            let result = client
                .orders
                .batch_cancel(items.to_vec(), scope, None)
                .await?;
            result.results.len()
        }
        "BatchReplaceOrders" => {
            let items = keys.map(|key| BatchReplaceItem {
                key,
                new_price: None,
                new_qty: Some(quantity()),
                new_attached_risk: None,
                clear_attached_risk: false,
                new_client_order_id: None,
            });
            let result = client
                .orders
                .batch_replace(items.to_vec(), "BTC-USDT", scope, None)
                .await?;
            result.results.len()
        }
        _ => {
            let ids = [44, 45].map(|n| pid(IdKind::Trigger, n));
            let result = client
                .triggers
                .batch_cancel(ids.to_vec(), scope, None)
                .await?;
            result.results.len()
        }
    })
}

#[tokio::test]
async fn batch_result_count_other_than_the_items_is_refused() {
    let mut read = Vec::new();
    for method in METHODS {
        for count in [0, 1, 3] {
            match call(method, count).await {
                Err(err) => {
                    let Error::ResponseContract { context, message } = &err else {
                        panic!("{method} {count}: {err:?}");
                    };
                    assert_eq!(context, method);
                    assert!(
                        message.contains(&format!("results={count} items=2")),
                        "{method} {count}: {message}"
                    );
                    // The server answered success: the batch may have applied.
                    assert!(err.mutation_outcome_unknown() && !err.is_retryable());
                }
                Ok(_) => read.push(format!("{method} {count}")),
            }
        }
    }
    assert!(read.is_empty(), "read as a result: {read:?}");
}

#[tokio::test]
async fn batch_result_count_of_the_items_is_read() {
    for method in METHODS {
        assert_eq!(call(method, 2).await.expect(method), 2, "{method}");
    }
}
