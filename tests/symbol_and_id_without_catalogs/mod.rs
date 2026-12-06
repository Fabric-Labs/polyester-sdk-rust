//! A read or order-book subscription given both a market name and a market
//! ID, by a client whose catalogs are not loaded, is refused before sending:
//! nothing can say the two name the same market, and sending the ID alone
//! used to answer with another market's data. With the catalogs loaded, a
//! matching pair is sent and a conflicting one refused, as before.

use super::hardening_support::{HttpScript, MockHttpServer};
use buffa::Message as _;
use polyester::models::{
    GetCandlesOpts, GetIndexPriceCandlesOpts, GetTradesOpts, ListOrderHistoryOpts,
};
use polyester::proto::orders::v1::{GetOrderHistoryRequest, GetOrderHistoryResponse};
use polyester::services::CreateSubscriptionOptions;
use polyester::transport::WireFormat;
use polyester::{Client, Config, Error};
use serde_json::json;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const HISTORY: &str = "/orders.v1.OrdersReadService/GetOrderHistory";

/// The paths the server was asked for, and the order history requests.
type Sent = Arc<Mutex<Vec<String>>>;
type Histories = Arc<Mutex<Vec<GetOrderHistoryRequest>>>;

/// A binary-wire client that loads no catalogs of its own.
async fn server() -> (Client, MockHttpServer, Sent, Histories) {
    let sent = Sent::default();
    let histories = Histories::default();
    let (seen, history) = (sent.clone(), histories.clone());
    let http = MockHttpServer::spawn(move |req| {
        seen.lock().unwrap().push(req.path.clone());
        if req.path != HISTORY {
            return HttpScript::NotFound;
        }
        history
            .lock()
            .unwrap()
            .push(GetOrderHistoryRequest::decode_from_slice(&req.body).expect("request"));
        HttpScript::Raw {
            status: 200,
            headers: vec![("Content-Type".into(), "application/proto".into())],
            body: GetOrderHistoryResponse::default().encode_to_vec(),
        }
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        wire_format: WireFormat::Binary,
        ..Default::default()
    })
    .expect("client");
    (client, http, sent, histories)
}

/// The refusal of a name and an ID that no loaded catalog can check.
fn assert_unchecked_pair(label: &str, err: Error) {
    let Error::Validation(msg) = &err else {
        panic!("{label}: expected a validation error, got {err:?}");
    };
    for part in ["symbol or symbol_id", "catalogs"] {
        assert!(msg.contains(part), "{label}: {msg:?} should name {part:?}");
    }
}

#[tokio::test]
async fn name_and_id_without_catalogs_are_refused_before_sending() {
    let (client, _http, sent, _) = server().await;
    let (symbol, symbol_id) = (Some("ETH-USDT".to_owned()), Some(1));

    let err = client
        .orders
        .list_history_with(ListOrderHistoryOpts {
            symbol: symbol.clone(),
            symbol_id,
            ..Default::default()
        })
        .await
        .expect_err("list_history_with");
    assert_unchecked_pair("orders.list_history_with", err);

    let err = client
        .market_data
        .get_trades_with(GetTradesOpts {
            symbol: symbol.clone(),
            symbol_id,
            ..Default::default()
        })
        .await
        .expect_err("get_trades_with");
    assert_unchecked_pair("get_trades_with", err);

    let err = client
        .market_data
        .get_candles_with(GetCandlesOpts {
            symbol: symbol.clone(),
            symbol_id,
            timeframe: "1m".into(),
            ..Default::default()
        })
        .await
        .expect_err("get_candles_with");
    assert_unchecked_pair("get_candles_with", err);

    let err = client
        .market_data
        .get_candles_columns(GetCandlesOpts {
            symbol: symbol.clone(),
            symbol_id,
            timeframe: "1m".into(),
            ..Default::default()
        })
        .await
        .expect_err("get_candles_columns");
    assert_unchecked_pair("get_candles_columns", err);

    let err = client
        .orderbook
        .create_subscription(CreateSubscriptionOptions {
            symbol: symbol.clone().unwrap(),
            symbol_id,
            ..Default::default()
        })
        .await
        .err()
        .expect("orderbook.create_subscription");
    assert_unchecked_pair("orderbook.create_subscription", err);

    let err = client
        .market_data
        .get_index_price_candles_with(GetIndexPriceCandlesOpts {
            symbol,
            symbol_id,
            timeframe: "1m".into(),
            ..Default::default()
        })
        .await
        .expect_err("get_index_price_candles_with");
    assert_unchecked_pair("get_index_price_candles_with", err);

    assert!(sent.lock().unwrap().is_empty(), "nothing may be sent");
}

#[tokio::test]
async fn an_id_alone_without_catalogs_is_still_sent() {
    let (client, _http, _, histories) = server().await;
    for symbol in [None, Some(String::new())] {
        client
            .orders
            .list_history_with(ListOrderHistoryOpts {
                symbol,
                symbol_id: Some(1),
                ..Default::default()
            })
            .await
            .expect("an ID alone needs no catalog");
    }
    let sent: Vec<_> = histories
        .lock()
        .unwrap()
        .iter()
        .map(|req| req.symbol_id.clone())
        .collect();
    assert_eq!(sent, vec![vec![1], vec![1]]);
}

#[tokio::test]
async fn loaded_catalogs_still_check_the_pair() {
    let (client, _http, _, histories) = server().await;
    client
        .catalogs
        .hydrate_spot_config_json(json!({
            "pairs": [
                {"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8},
                {"symbol": "ETH-USDT", "symbol_id": 2, "base_quantity_scale": 8},
            ]
        }))
        .expect("catalogs");

    client
        .orders
        .list_history_with(ListOrderHistoryOpts {
            symbol: Some("BTC-USDT".into()),
            symbol_id: Some(1),
            ..Default::default()
        })
        .await
        .expect("a matching pair is sent");

    let err = client
        .orders
        .list_history_with(ListOrderHistoryOpts {
            symbol: Some("ETH-USDT".into()),
            symbol_id: Some(1),
            ..Default::default()
        })
        .await
        .expect_err("a conflicting pair is refused");
    let Error::Validation(msg) = &err else {
        panic!("expected a validation error, got {err:?}");
    };
    assert!(msg.contains("symbol mismatch"), "{msg:?}");

    let sent: Vec<_> = histories
        .lock()
        .unwrap()
        .iter()
        .map(|req| req.symbol_id.clone())
        .collect();
    assert_eq!(sent, vec![vec![1]]);
}
