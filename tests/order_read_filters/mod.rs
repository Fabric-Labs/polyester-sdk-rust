//! Side, status and market filters on `orders.list_open_with`,
//! `orders.list_history_with` and `trades.list_with`, against a local server:
//! each read sends the filters it is given on its first page and on the page
//! its `next_page_token` continues, and refuses a bad side, status or market
//! before sending.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{ListOpenOrdersOpts, ListOrderHistoryOpts, ListUserTradesOpts};
use polyester::proto::orders::v1::{
    GetOpenOrdersRequest, GetOpenOrdersResponse, GetOrderHistoryRequest, GetOrderHistoryResponse,
    GetUserTradesRequest, GetUserTradesResponse, OrderStatus, Side,
};
use polyester::{Client, Config, Error};
use serde_json::json;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn answer<M: buffa::Message>(msg: &M) -> HttpScript {
    HttpScript::Raw {
        status: 200,
        headers: vec![("Content-Type".into(), "application/proto".into())],
        body: msg.encode_to_vec(),
    }
}

#[derive(Default)]
struct Sent {
    open: Vec<GetOpenOrdersRequest>,
    history: Vec<GetOrderHistoryRequest>,
    trades: Vec<GetUserTradesRequest>,
}

struct Server {
    client: Client,
    _http: MockHttpServer,
    sent: Arc<Mutex<Sent>>,
}

/// A server whose every page continues to "page-2", and a client whose
/// catalog lists BTC-USDT as market 1.
async fn server() -> Server {
    let sent = Arc::new(Mutex::new(Sent::default()));
    let s = sent.clone();
    let http = MockHttpServer::spawn(move |req| {
        let mut sent = s.lock().unwrap();
        let next = "page-2".to_string();
        match req.path.as_str() {
            "/orders.v1.OrdersReadService/GetOpenOrders" => {
                sent.open
                    .push(buffa::Message::decode_from_slice(&req.body).unwrap());
                answer(&GetOpenOrdersResponse {
                    next_page_token: next,
                    ..Default::default()
                })
            }
            "/orders.v1.OrdersReadService/GetOrderHistory" => {
                sent.history
                    .push(buffa::Message::decode_from_slice(&req.body).unwrap());
                answer(&GetOrderHistoryResponse {
                    next_page_token: next,
                    ..Default::default()
                })
            }
            "/orders.v1.OrdersReadService/GetUserTrades" => {
                sent.trades
                    .push(buffa::Message::decode_from_slice(&req.body).unwrap());
                answer(&GetUserTradesResponse {
                    next_page_token: next,
                    ..Default::default()
                })
            }
            _ => HttpScript::NotFound,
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
            "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 5}]
        }))
        .expect("catalog");
    Server {
        client,
        _http: http,
        sent,
    }
}

fn side(value: &str) -> Option<String> {
    Some(value.to_string())
}

/// Open orders send their side and markets on both pages.
#[tokio::test]
async fn open_orders_send_their_filters_on_every_page() {
    for (opts, want_side, want_ids) in [
        (
            ListOpenOrdersOpts {
                side: side("sell"),
                symbol_ids: vec![1, 7],
                ..Default::default()
            },
            Side::SELL as i32,
            vec![1, 7],
        ),
        (
            ListOpenOrdersOpts {
                symbols: vec!["BTC-USDT".into()],
                ..Default::default()
            },
            Side::SIDE_UNSPECIFIED as i32,
            vec![1],
        ),
    ] {
        let s = server().await;
        let first = s.client.orders.list_open_with(opts.clone()).await.unwrap();
        s.client
            .orders
            .list_open_with(ListOpenOrdersOpts {
                page_token: Some(first.next_page_token),
                ..opts
            })
            .await
            .unwrap();
        let sent = s.sent.lock().unwrap();
        assert_eq!(sent.open.len(), 2);
        assert_eq!(sent.open[1].page_token, "page-2");
        for req in &sent.open {
            assert_eq!(req.side.to_i32(), want_side);
            assert_eq!(req.symbol_id, want_ids);
        }
    }
}

/// History sends its side, status and markets on both pages, repeats
/// dropped, and still sends one market given alone.
#[tokio::test]
async fn order_history_sends_its_filters_on_every_page() {
    for (opts, want_side, want_status, want_ids) in [
        (
            ListOrderHistoryOpts {
                side: side("BUY"),
                status: Some("FILLED".into()),
                symbol_ids: vec![7, 1, 7],
                ..Default::default()
            },
            Side::BUY as i32,
            OrderStatus::FILLED as i32,
            vec![7, 1],
        ),
        (
            ListOrderHistoryOpts {
                status: Some("canceled".into()),
                symbols: vec!["BTC-USDT".into()],
                ..Default::default()
            },
            Side::SIDE_UNSPECIFIED as i32,
            OrderStatus::CANCELED as i32,
            vec![1],
        ),
        (
            ListOrderHistoryOpts {
                symbol: Some("BTC-USDT".into()),
                ..Default::default()
            },
            Side::SIDE_UNSPECIFIED as i32,
            OrderStatus::ORDER_STATUS_UNSPECIFIED as i32,
            vec![1],
        ),
    ] {
        let s = server().await;
        let first = s
            .client
            .orders
            .list_history_with(opts.clone())
            .await
            .unwrap();
        s.client
            .orders
            .list_history_with(ListOrderHistoryOpts {
                page_token: Some(first.next_page_token),
                ..opts
            })
            .await
            .unwrap();
        let sent = s.sent.lock().unwrap();
        assert_eq!(sent.history.len(), 2);
        assert_eq!(sent.history[1].page_token, "page-2");
        for req in &sent.history {
            assert_eq!(req.side.to_i32(), want_side);
            assert_eq!(req.status.to_i32(), want_status);
            assert_eq!(req.symbol_id, want_ids);
        }
    }
}

/// Fills send their side on both pages.
#[tokio::test]
async fn user_trades_send_their_side_on_every_page() {
    let s = server().await;
    let opts = ListUserTradesOpts {
        side: side("sell"),
        ..Default::default()
    };
    let first = s.client.trades.list_with(opts.clone()).await.unwrap();
    s.client
        .trades
        .list_with(ListUserTradesOpts {
            page_token: Some(first.next_page_token),
            ..opts
        })
        .await
        .unwrap();
    let sent = s.sent.lock().unwrap();
    assert_eq!(sent.trades.len(), 2);
    assert_eq!(sent.trades[1].page_token, "page-2");
    for req in &sent.trades {
        assert_eq!(req.side.to_i32(), Side::SELL as i32);
    }
}

fn assert_invalid_side(result: Result<(), Error>, what: &str) {
    match result {
        Err(Error::Api { code, .. }) => assert_eq!(code, "ERROR_CODE_INVALID_SIDE", "{what}"),
        other => panic!("{what}: {other:?}, want ERROR_CODE_INVALID_SIDE"),
    }
}

/// A bad side, history status or market list is refused before sending.
#[tokio::test]
async fn bad_filters_are_refused_before_sending() {
    let s = server().await;
    let (orders, trades) = (&s.client.orders, &s.client.trades);
    for bad in ["long", ""] {
        let open = ListOpenOrdersOpts {
            side: side(bad),
            ..Default::default()
        };
        assert_invalid_side(orders.list_open_with(open).await.map(drop), "open orders");
        let history = ListOrderHistoryOpts {
            side: side(bad),
            ..Default::default()
        };
        assert_invalid_side(orders.list_history_with(history).await.map(drop), "history");
        let fills = ListUserTradesOpts {
            side: side(bad),
            ..Default::default()
        };
        assert_invalid_side(trades.list_with(fills).await.map(drop), "fills");
    }
    let refused = [
        ListOrderHistoryOpts {
            status: Some("working".into()),
            ..Default::default()
        },
        ListOrderHistoryOpts {
            symbol_ids: vec![1, 0],
            ..Default::default()
        },
        ListOrderHistoryOpts {
            symbol_ids: (1..=101).collect(),
            ..Default::default()
        },
        ListOrderHistoryOpts {
            symbols: vec![" ".into()],
            ..Default::default()
        },
        ListOrderHistoryOpts {
            symbols: vec!["DOGE-USDT".into()],
            ..Default::default()
        },
        ListOrderHistoryOpts {
            symbols: vec!["BTC-USDT".into()],
            symbol_ids: vec![1],
            ..Default::default()
        },
        ListOrderHistoryOpts {
            symbol: Some("BTC-USDT".into()),
            symbol_ids: vec![1],
            ..Default::default()
        },
    ];
    for opts in refused {
        let what = format!("{opts:?}");
        assert!(orders.list_history_with(opts).await.is_err(), "{what}");
    }
    let open = ListOpenOrdersOpts {
        symbol_ids: (1..=101).collect(),
        ..Default::default()
    };
    assert!(orders.list_open_with(open).await.is_err());
    let sent = s.sent.lock().unwrap();
    assert!(sent.open.is_empty() && sent.history.is_empty() && sent.trades.is_empty());
}

/// An empty name list resolves nothing: it sends no market filter and never
/// waits for the catalog, even when the catalog load fails; a name still
/// needs it.
#[tokio::test]
async fn an_empty_name_list_sends_no_filter_without_the_catalog() {
    let sent = Arc::new(Mutex::new(Vec::<GetOpenOrdersRequest>::new()));
    let s = sent.clone();
    let http = MockHttpServer::spawn(move |req| match req.path.as_str() {
        "/orders.v1.OrdersReadService/GetOpenOrders" => {
            s.lock()
                .unwrap()
                .push(buffa::Message::decode_from_slice(&req.body).unwrap());
            answer(&GetOpenOrdersResponse::default())
        }
        // The catalog load fails.
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: true,
        ..Default::default()
    })
    .expect("client");
    let opts = ListOpenOrdersOpts {
        symbols: vec![],
        ..Default::default()
    };
    client
        .orders
        .list_open_with(opts)
        .await
        .expect("no catalog needed");
    assert!(sent.lock().unwrap()[0].symbol_id.is_empty());
    let opts = ListOpenOrdersOpts {
        symbols: vec!["BTC-USDT".into()],
        ..Default::default()
    };
    assert!(client.orders.list_open_with(opts).await.is_err());
    assert_eq!(sent.lock().unwrap().len(), 1);
}

/// A bad side or status is refused with its own refusal before the catalog
/// is awaited, so a failed catalog load never hides it.
#[tokio::test]
async fn a_bad_side_or_status_is_refused_before_a_failed_catalog_load() {
    let http = MockHttpServer::spawn(|_| HttpScript::NotFound).await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: true,
        ..Default::default()
    })
    .expect("client");
    let btc = || Some("BTC-USDT".to_string());
    let fills = ListUserTradesOpts {
        side: side("long"),
        symbol: btc(),
        ..Default::default()
    };
    assert_invalid_side(client.trades.list_with(fills).await.map(drop), "fills");
    let open = ListOpenOrdersOpts {
        side: side("long"),
        symbols: vec!["BTC-USDT".into()],
        ..Default::default()
    };
    assert_invalid_side(
        client.orders.list_open_with(open).await.map(drop),
        "open orders",
    );
    let history = ListOrderHistoryOpts {
        side: side("long"),
        symbol: btc(),
        ..Default::default()
    };
    assert_invalid_side(
        client.orders.list_history_with(history).await.map(drop),
        "history",
    );
    let history = ListOrderHistoryOpts {
        status: Some("working".into()),
        symbols: vec!["BTC-USDT".into()],
        ..Default::default()
    };
    let err = client.orders.list_history_with(history).await.unwrap_err();
    assert!(
        matches!(err, Error::Validation(ref msg) if msg.contains("status")),
        "{err:?}"
    );
}
