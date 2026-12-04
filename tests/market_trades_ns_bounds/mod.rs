//! Public trades bounded to the nanosecond: `GetTradesOpts::start_ts_ns` and
//! `end_ts_ns`. A trade's `ts_ns` (13:39:53.193339465Z) cannot be sent through
//! the seconds fields `start` / `end` without losing its sub-second digits;
//! the nanosecond fields map to the request's inclusive `start_time` /
//! `end_time` Timestamps exactly. Each request is decoded by a local server;
//! nothing is live.

use super::hardening_support::{MockHttpServer, connect_proto_ok};
use buffa::Message as _;
use polyester::models::GetTradesOpts;
use polyester::proto::marketdata::v1::{GetTradesRequest, GetTradesResponse};
use polyester::{Client, Config, Error};
use serde_json::json;
use std::sync::{Arc, Mutex};

/// A trade's `ts_ns`: 2026-11-30T13:39:53.193339465Z.
const TRADE_TS_NS: u64 = 1_796_045_993_193_339_465;
const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

type Sent = Arc<Mutex<Vec<GetTradesRequest>>>;

async fn client() -> (Client, MockHttpServer, Sent) {
    let sent: Sent = Arc::new(Mutex::new(Vec::new()));
    let seen = sent.clone();
    let http = MockHttpServer::spawn(move |req| {
        assert_eq!(req.path, "/marketdata.v1.MarketDataService/GetTrades");
        seen.lock()
            .unwrap()
            .push(GetTradesRequest::decode_from_slice(&req.body).expect("GetTradesRequest"));
        connect_proto_ok(&GetTradesResponse::default())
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
            "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8}]
        }))
        .expect("catalog");
    (client, http, sent)
}

fn opts() -> GetTradesOpts {
    GetTradesOpts {
        symbol: Some("BTC-USDT".into()),
        ..Default::default()
    }
}

/// `(seconds, nanos)` of a request bound, or `None` when it is unset.
fn bound(ts: &buffa::MessageField<buffa_types::google::protobuf::Timestamp>) -> Option<(i64, i32)> {
    ts.as_option().map(|ts| (ts.seconds, ts.nanos))
}

fn split(ns: u64) -> Option<(i64, i32)> {
    Some(((ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i32))
}

async fn sent_for(opts: GetTradesOpts) -> GetTradesRequest {
    let (client, _http, sent) = client().await;
    client
        .market_data
        .get_trades_with(opts)
        .await
        .expect("get_trades_with");
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    sent[0].clone()
}

#[tokio::test]
async fn a_returned_ts_ns_reused_as_both_bounds_maps_exactly() {
    let req = sent_for(GetTradesOpts {
        start_ts_ns: Some(TRADE_TS_NS),
        end_ts_ns: Some(TRADE_TS_NS),
        ..opts()
    })
    .await;
    assert_eq!(bound(&req.start_time), Some((1_796_045_993, 193_339_465)));
    assert_eq!(bound(&req.end_time), Some((1_796_045_993, 193_339_465)));
}

#[tokio::test]
async fn bounds_one_nanosecond_apart_map_exactly() {
    let second = 1_796_045_993 * 1_000_000_000;
    for (start, end) in [
        (TRADE_TS_NS - 1, TRADE_TS_NS + 1),
        // Across a second boundary both ways.
        (second - 1, second),
        (0, 1),
    ] {
        let req = sent_for(GetTradesOpts {
            start_ts_ns: Some(start),
            end_ts_ns: Some(end),
            ..opts()
        })
        .await;
        assert_eq!(bound(&req.start_time), split(start), "{start}");
        assert_eq!(bound(&req.end_time), split(end), "{end}");
    }
}

#[tokio::test]
async fn a_seconds_bound_and_a_nanosecond_bound_combine() {
    let req = sent_for(GetTradesOpts {
        start: Some(1_796_045_000),
        end_ts_ns: Some(TRADE_TS_NS),
        ..opts()
    })
    .await;
    assert_eq!(bound(&req.start_time), Some((1_796_045_000, 0)));
    assert_eq!(bound(&req.end_time), split(TRADE_TS_NS));
}

#[tokio::test]
async fn seconds_bounds_keep_their_mapping() {
    let req = sent_for(GetTradesOpts {
        start: Some(1_796_045_000),
        end: Some(1_796_045_993),
        ..opts()
    })
    .await;
    assert_eq!(bound(&req.start_time), Some((1_796_045_000, 0)));
    assert_eq!(bound(&req.end_time), Some((1_796_045_993, 0)));
    // Seconds bounds alone are not ordered by the SDK; the server checks them.
    let req = sent_for(GetTradesOpts {
        start: Some(1_796_045_993),
        end: Some(1_796_045_000),
        ..opts()
    })
    .await;
    assert_eq!(bound(&req.start_time), Some((1_796_045_993, 0)));
    let req = sent_for(opts()).await;
    assert_eq!((bound(&req.start_time), bound(&req.end_time)), (None, None));
}

#[tokio::test]
async fn invalid_bounds_are_refused_before_sending() {
    for (case, opts, needle) in [
        (
            "start both ways",
            GetTradesOpts {
                start: Some(1_796_045_993),
                start_ts_ns: Some(TRADE_TS_NS),
                ..opts()
            },
            "cannot both be set",
        ),
        (
            "end both ways",
            GetTradesOpts {
                end: Some(1_796_045_993),
                end_ts_ns: Some(TRADE_TS_NS),
                ..opts()
            },
            "cannot both be set",
        ),
        (
            "start after end",
            GetTradesOpts {
                start_ts_ns: Some(TRADE_TS_NS + 1),
                end_ts_ns: Some(TRADE_TS_NS),
                ..opts()
            },
            "must be <=",
        ),
        (
            "seconds start after a nanosecond end",
            GetTradesOpts {
                start: Some(1_796_045_994),
                end_ts_ns: Some(TRADE_TS_NS),
                ..opts()
            },
            "must be <=",
        ),
        (
            "a time range with after_trade_id",
            GetTradesOpts {
                after_trade_id: Some(0),
                end_ts_ns: Some(TRADE_TS_NS),
                ..opts()
            },
            "after_trade_id",
        ),
    ] {
        let (client, _http, sent) = client().await;
        let err = client.market_data.get_trades_with(opts).await.unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{case}: {err:?}");
        assert!(err.to_string().contains(needle), "{case}: {err}");
        assert!(sent.lock().unwrap().is_empty(), "{case}: sent");
    }
}

/// The bounds' own checks need only the input: with the catalog unavailable
/// they still refuse with `Error::Validation`, never `Error::CatalogHydration`,
/// and nothing is sent.
#[tokio::test]
async fn invalid_bounds_are_refused_before_the_catalog_is_awaited() {
    use super::hardening_support::HttpScript;
    for (case, opts) in [
        (
            "end both ways",
            GetTradesOpts {
                end: Some(1_796_045_993),
                end_ts_ns: Some(TRADE_TS_NS),
                ..opts()
            },
        ),
        (
            "seconds start after a nanosecond end",
            GetTradesOpts {
                start: Some(1_796_045_994),
                end_ts_ns: Some(TRADE_TS_NS),
                ..opts()
            },
        ),
        (
            "a nanosecond bound with after_trade_id",
            GetTradesOpts {
                after_trade_id: Some(0),
                start_ts_ns: Some(TRADE_TS_NS),
                ..opts()
            },
        ),
    ] {
        let trades = Arc::new(Mutex::new(0usize));
        let seen = trades.clone();
        // Every catalog read fails, so the catalog never loads.
        let http = MockHttpServer::spawn(move |req| {
            if req.path.ends_with("/GetTrades") {
                *seen.lock().unwrap() += 1;
            }
            HttpScript::NotFound
        })
        .await;
        let client = Client::new(Config {
            api_url: Some(http.base_url()),
            hydrate_catalogs: true,
            timeout: std::time::Duration::from_millis(500),
            catalog_timeout: Some(std::time::Duration::from_millis(500)),
            ..Default::default()
        })
        .expect("client");
        let err = client.market_data.get_trades_with(opts).await.unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{case}: {err:?}");
        assert_eq!(*trades.lock().unwrap(), 0, "{case}: GetTrades sent");
    }
}
