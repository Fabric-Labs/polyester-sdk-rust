//! Heatmap, market overview, candle and price band reads and streams, through public paths
//! against real local sockets.

use super::centrifugo::{Centrifugo, centrifugo_publication};
use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use buffa::{Enumeration as _, Message as _};
use polyester::models::GetCandlesOpts;
use polyester::proto::chain::zipper::v1::{
    AssetConfig as ZipperAsset, GetDepositWithdrawConfigResponse,
};
use polyester::proto::marketdata::v1::{
    AssetConfig, CandlePoint, GetCandlesRequest, GetCandlesResponse, GetOrderbookHeatmapRequest,
    GetOrderbookHeatmapResponse, GetPriceBandRequest, GetPriceBandResponse, GetSpotConfigResponse,
    HeatmapInterval, HeatmapLiveBucket, LivePriceBand, PairConfig, PairMarketdataConfig,
    PriceBandReferenceSource, PriceBandState, Timeframe,
};
use polyester::proto::marketoverview::v1::{
    GetSpotVolumeHistoryRequest, GetSpotVolumeHistoryResponse, ListMarketOverviewRequest,
    ListMarketOverviewResponse, MarketOverview, MarketOverviewBatch, Sparkline, SparklineInterval,
};
use polyester::services::{ListMarketOverviewOptions, MarketOverviewCreateSubscriptionOptions};
use polyester::{Client, Config, Error};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);
const SPOT_CONFIG: &str = "/marketdata.v1.MarketDataService/GetSpotConfig";
const ZIPPER_CONFIG: &str = "/chain.zipper.v1.ZipperService/GetDepositWithdrawConfig";
const HEATMAP: &str = "/marketdata.v1.HeatmapService/GetOrderbookHeatmap";
const OVERVIEW: &str = "/marketoverview.v1.MarketOverviewService/ListMarketOverview";
const VOLUME_HISTORY: &str = "/marketoverview.v1.MarketOverviewService/GetSpotVolumeHistory";
const OVERVIEW_CHANNEL: &str = "public:spot:market_overview:updates:proto";

fn spot_config() -> GetSpotConfigResponse {
    let asset = |asset: &str, scale| AssetConfig {
        asset: asset.into(),
        quantity_scale: scale,
        market_data_volume_scale: scale,
        ..Default::default()
    };
    let pair = |symbol_id, symbol: &str, base: &str, scale, buckets: Vec<f64>| PairConfig {
        symbol_id,
        symbol: symbol.into(),
        base_asset: base.into(),
        quote_asset: "USDT".into(),
        base_quantity_scale: scale,
        quote_quantity_scale: 6,
        reference_price_scale: 9,
        marketdata: PairMarketdataConfig {
            orderbook_price_buckets: buckets,
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    GetSpotConfigResponse {
        assets: vec![asset("BTC", 8), asset("BONK", 0), asset("USDT", 6)],
        pairs: vec![
            pair(1, "BTC-USDT", "BTC", 8, vec![0.01, 0.1, 1.0, 10.0, 100.0]),
            pair(
                7,
                "BONK-USDT",
                "BONK",
                0,
                vec![1e-9, 1e-8, 1e-7, 1e-6, 1e-5],
            ),
        ],
        ts_sec: 1,
        ..Default::default()
    }
}

fn zipper_config() -> GetDepositWithdrawConfigResponse {
    GetDepositWithdrawConfigResponse {
        ts_sec: 1,
        assets: vec![ZipperAsset {
            asset: "USDT".into(),
            ledger_id: 99,
            quantity_scale: 6,
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// An API answering catalogs, heatmap reads (echoing the requested depth),
/// overview lists and volume history reads; it records every heatmap,
/// overview and volume history request.
struct Api {
    http: MockHttpServer,
    heatmap: Arc<Mutex<Vec<GetOrderbookHeatmapRequest>>>,
    overview: Arc<Mutex<Vec<ListMarketOverviewRequest>>>,
    volume_history: Arc<Mutex<Vec<GetSpotVolumeHistoryRequest>>>,
}

impl Api {
    async fn spawn(snapshot: ListMarketOverviewResponse) -> Self {
        let heatmap: Arc<Mutex<Vec<GetOrderbookHeatmapRequest>>> = Arc::default();
        let overview: Arc<Mutex<Vec<ListMarketOverviewRequest>>> = Arc::default();
        let volume_history: Arc<Mutex<Vec<GetSpotVolumeHistoryRequest>>> = Arc::default();
        let (heatmap_sink, overview_sink) = (heatmap.clone(), overview.clone());
        let volume_history_sink = volume_history.clone();
        let http = MockHttpServer::spawn(move |request| match request.path.as_str() {
            SPOT_CONFIG => connect_proto_ok(&spot_config()),
            ZIPPER_CONFIG => connect_proto_ok(&zipper_config()),
            HEATMAP => {
                let message = GetOrderbookHeatmapRequest::decode_from_slice(&request.body).unwrap();
                let response = GetOrderbookHeatmapResponse {
                    symbol_id: message.symbol_id,
                    depth: message.depth,
                    ..Default::default()
                };
                heatmap_sink.lock().unwrap().push(message);
                connect_proto_ok(&response)
            }
            OVERVIEW => {
                let message = ListMarketOverviewRequest::decode_from_slice(&request.body).unwrap();
                let mut response = snapshot.clone();
                if !message.include_sparklines {
                    for market in &mut response.markets {
                        market.sparklines.clear();
                    }
                }
                overview_sink.lock().unwrap().push(message);
                connect_proto_ok(&response)
            }
            VOLUME_HISTORY => {
                let message =
                    GetSpotVolumeHistoryRequest::decode_from_slice(&request.body).unwrap();
                volume_history_sink.lock().unwrap().push(message);
                connect_proto_ok(&GetSpotVolumeHistoryResponse::default())
            }
            _ => HttpScript::NotFound,
        })
        .await;
        Self {
            http,
            heatmap,
            overview,
            volume_history,
        }
    }

    async fn client(&self, ws_url: String) -> Client {
        let client = Client::new(Config {
            api_url: Some(self.http.base_url()),
            ws_url: Some(ws_url),
            hydrate_catalogs: true,
            timeout: Duration::from_secs(2),
            ..Default::default()
        })
        .unwrap();
        client.wait_for_catalogs().await.unwrap();
        client
    }
}

// The server acknowledges a subscribe to any channel but publishes
// live buckets only on public:spot:market:heatmap:<1s|1m|5m|1h>:<id>:proto.
#[tokio::test]
async fn heatmap_subscribe_live_receives_published_buckets_for_every_interval() {
    let cases = [
        ("1s", "1s", HeatmapInterval::INTERVAL_1S),
        ("1m", "1m", HeatmapInterval::INTERVAL_1M),
        ("5m", "5m", HeatmapInterval::INTERVAL_5M),
        ("1h", "1h", HeatmapInterval::INTERVAL_1H),
        ("INTERVAL_1S", "1s", HeatmapInterval::INTERVAL_1S),
        ("interval_5m", "5m", HeatmapInterval::INTERVAL_5M),
    ];
    let api = Api::spawn(ListMarketOverviewResponse::default()).await;
    for (interval, label, value) in cases {
        let ws = Centrifugo::spawn().await;
        let client = api.client(ws.url.clone()).await;
        let mut sub = client
            .heatmap
            .subscribe_live("BTC-USDT", interval)
            .await
            .unwrap();
        ws.await_subscribes(1).await;
        let published = format!("public:spot:market:heatmap:{label}:1:proto");
        let bucket = HeatmapLiveBucket {
            symbol_id: 1,
            interval: value.into(),
            ts_sec: 1_700_000_000,
            updates_in_bucket: 3,
            ..Default::default()
        };
        assert!(
            ws.try_push(&published, centrifugo_publication(&bucket.encode_to_vec())),
            "{interval}: the SDK did not subscribe to {published}"
        );
        let Some(polyester::realtime::SubscriptionEvent::Publication(got)) =
            tokio::time::timeout(WAIT, sub.recv())
                .await
                .unwrap_or_else(|_| panic!("{interval}: no live bucket"))
        else {
            panic!("{interval}: no live bucket publication");
        };
        assert_eq!(got.raw["symbolId"], 1, "{interval}: {:?}", got.raw);
    }
}

#[tokio::test]
async fn heatmap_subscribe_live_refuses_intervals_the_server_does_not_publish() {
    let api = Api::spawn(ListMarketOverviewResponse::default()).await;
    let ws = Centrifugo::spawn().await;
    let client = api.client(ws.url.clone()).await;
    for interval in ["", "2m", "PEAK", "close", "INTERVAL_UNSPECIFIED"] {
        let err = client
            .heatmap
            .subscribe_live("BTC-USDT", interval)
            .await
            .err()
            .unwrap_or_else(|| panic!("{interval:?} was accepted"));
        assert!(matches!(err, Error::Validation(_)), "{interval:?}: {err:?}");
    }
    assert_eq!(ws.connects.load(std::sync::atomic::Ordering::SeqCst), 0);
}

// A heatmap depth between the HeatmapDepth values rides the smallest one covering it.
#[tokio::test]
async fn heatmap_get_requests_the_smallest_supported_depth_covering_the_request() {
    let cases = [
        (0, "DEPTH_50"),
        (1, "DEPTH_1"),
        (2, "DEPTH_5"),
        (5, "DEPTH_5"),
        (11, "DEPTH_20"),
        (50, "DEPTH_50"),
        (101, "DEPTH_200"),
        (200, "DEPTH_200"),
        (201, "DEPTH_500"),
        (500, "DEPTH_500"),
        (501, "DEPTH_1000"),
        (1000, "DEPTH_1000"),
    ];
    let api = Api::spawn(ListMarketOverviewResponse::default()).await;
    let client = api.client("ws://127.0.0.1:9".into()).await;
    for (depth, want) in cases {
        let result = client
            .heatmap
            .get("BTC-USDT", "1m", depth, 1, "close")
            .await
            .unwrap();
        let sent = api.heatmap.lock().unwrap().pop().unwrap();
        assert_eq!(
            sent.depth.as_known().map(|d| d.proto_name()),
            Some(want),
            "depth {depth}"
        );
        assert_eq!(result.raw["depth"], want, "depth {depth}");
    }
    for depth in [1001, 5000, u32::MAX] {
        let err = client
            .heatmap
            .get("BTC-USDT", "1m", depth, 1, "close")
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::Validation(_)),
            "depth {depth}: {err:?}"
        );
    }
    assert!(api.heatmap.lock().unwrap().is_empty());
}

// Each heatmap argument resolves against its own enum only.
#[tokio::test]
async fn heatmap_get_refuses_a_value_of_the_other_enum() {
    let api = Api::spawn(ListMarketOverviewResponse::default()).await;
    let client = api.client("ws://127.0.0.1:9".into()).await;
    for (interval, mode) in [("PEAK", "peak"), ("1m", "INTERVAL_1M"), ("CLOSE", "close")] {
        let err = client
            .heatmap
            .get("BTC-USDT", interval, 50, 1, mode)
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::Validation(_)),
            "{interval}/{mode}: {err:?}"
        );
    }
    assert!(api.heatmap.lock().unwrap().is_empty());
}

// Buckets hydrated from the API keep every digit.
#[tokio::test]
async fn hydrated_price_buckets_keep_sub_micro_increments() {
    let api = Api::spawn(ListMarketOverviewResponse::default()).await;
    let client = api.client("ws://127.0.0.1:9".into()).await;
    assert_eq!(
        client
            .catalogs
            .orderbook_price_buckets_for_symbol("BONK-USDT"),
        [
            "0.000000001",
            "0.00000001",
            "0.0000001",
            "0.000001",
            "0.00001"
        ]
    );
    assert_eq!(
        client
            .catalogs
            .orderbook_price_buckets_for_symbol("BTC-USDT"),
        ["0.01", "0.1", "1", "10", "100"]
    );
}

fn overview_snapshot() -> ListMarketOverviewResponse {
    ListMarketOverviewResponse {
        markets: vec![MarketOverview {
            symbol_id: 1,
            last_price_ticks: 101,
            change_24h_bps: -14,
            volume_24h_base_scaled: Some(250),
            sparklines: vec![
                Sparkline {
                    interval: SparklineInterval::SPARKLINE_24H.into(),
                    close_ticks: vec![101, 100, 99],
                    ..Default::default()
                },
                Sparkline {
                    interval: SparklineInterval::SPARKLINE_1H.into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn sparkline_ticks(row: &polyester::models::MarketOverviewEntry) -> Vec<(String, Vec<i64>)> {
    row.sparklines
        .iter()
        .map(|s| {
            (
                s.interval.clone(),
                s.close_prices.iter().map(|p| p.as_ticks()).collect(),
            )
        })
        .collect()
}

fn expected_sparklines() -> Vec<(String, Vec<i64>)> {
    vec![
        ("SPARKLINE_24H".to_owned(), vec![101, 100, 99]),
        ("SPARKLINE_1H".to_owned(), vec![]),
    ]
}

// List exposes requested sparklines and the 24-hour change.
#[tokio::test]
async fn overview_list_exposes_requested_sparklines_and_the_24h_change() {
    let api = Api::spawn(overview_snapshot()).await;
    let client = api.client("ws://127.0.0.1:9".into()).await;
    let with = client
        .market_overview
        .list(ListMarketOverviewOptions {
            include_sparklines: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let without = client
        .market_overview
        .list(ListMarketOverviewOptions::default())
        .await
        .unwrap();
    let sent: Vec<bool> = api
        .overview
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.include_sparklines)
        .collect();
    assert_eq!(sent, [true, false]);
    assert_eq!(with.markets[0].change_24h_bps, -14);
    assert_eq!(sparkline_ticks(&with.markets[0]), expected_sparklines());
    assert!(without.markets[0].sparklines.is_empty());
    assert_eq!(without.markets[0].change_24h_bps, -14);
}

/// The volume history reads one selector: an empty slice is no selector, so
/// names beside an empty ID slice are resolved and sent, an unknown name
/// beside one is refused before sending, and IDs beside an empty name slice
/// are sent. Two selectors that both select pairs are refused.
#[tokio::test]
async fn volume_history_reads_an_empty_selector_as_absent() {
    let api = Api::spawn(overview_snapshot()).await;
    let client = api.client("ws://127.0.0.1:9".into()).await;
    let btc = ["BTC-USDT".to_owned()];
    let overview = &client.market_overview;
    overview
        .get_spot_volume_history(Some(&btc), Some(&[]))
        .await
        .unwrap();
    overview
        .get_spot_volume_history(Some(&[]), Some(&[7]))
        .await
        .unwrap();
    overview
        .get_spot_volume_history(Some(&[]), Some(&[]))
        .await
        .unwrap();
    let sent: Vec<Vec<u32>> = std::mem::take(&mut *api.volume_history.lock().unwrap())
        .into_iter()
        .map(|r| r.symbol_id)
        .collect();
    assert_eq!(sent, [vec![1], vec![7], vec![]]);

    let unknown = overview
        .get_spot_volume_history(Some(&["NOPE-USDT".to_owned()]), Some(&[]))
        .await
        .unwrap_err();
    assert!(matches!(unknown, Error::Validation(_)), "{unknown:?}");
    assert!(unknown.to_string().contains("NOPE-USDT"), "{unknown}");
    let both = overview
        .get_spot_volume_history(Some(&btc), Some(&[7]))
        .await
        .unwrap_err();
    assert!(matches!(both, Error::Validation(_)), "{both:?}");
    assert!(api.volume_history.lock().unwrap().is_empty());
}

/// A blank market name never reads as every market: the volume history, the
/// overview list and the managed overview refuse a blank entry, by its
/// index, before anything is sent.
#[tokio::test]
async fn overview_reads_refuse_a_blank_market_name_before_sending() {
    let api = Api::spawn(overview_snapshot()).await;
    let client = api.client("ws://127.0.0.1:9".into()).await;
    for names in [vec![""], vec!["   "], vec!["BTC-USDT", " \t"]] {
        let names: Vec<String> = names.into_iter().map(str::to_owned).collect();
        let index = names.len() - 1;
        let want = |op: &str| {
            format!(
                "{op} symbols[{index}] must not be blank; leave symbols empty to match every market"
            )
        };
        for ids in [None, Some(&[][..])] {
            let err = client
                .market_overview
                .get_spot_volume_history(Some(&names), ids)
                .await
                .unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{names:?}: {err:?}");
            assert!(
                err.to_string()
                    .contains(&want("market_overview.get_spot_volume_history")),
                "{err}"
            );
        }
        let err = client
            .market_overview
            .list(ListMarketOverviewOptions {
                symbols: Some(names.clone()),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{names:?}: {err:?}");
        assert!(
            err.to_string().contains(&want("market_overview.list")),
            "{err}"
        );
        let err = client
            .market_overview
            .create_subscription(MarketOverviewCreateSubscriptionOptions {
                symbols: Some(names.clone()),
                ..Default::default()
            })
            .await
            .err()
            .expect("a blank name is refused");
        assert!(matches!(err, Error::Validation(_)), "{names:?}: {err:?}");
        assert!(
            err.to_string()
                .contains(&want("market_overview.create_subscription")),
            "{err}"
        );
    }
    assert!(api.volume_history.lock().unwrap().is_empty());
    assert!(api.overview.lock().unwrap().is_empty());
}

// A live update keeps the symbol and the formatted base volume, and the
// snapshot's sparklines, which live publications never carry.
#[tokio::test]
async fn managed_overview_live_updates_keep_symbol_volume_and_sparklines() {
    let api = Api::spawn(overview_snapshot()).await;
    let ws = Centrifugo::spawn().await;
    let client = api.client(ws.url.clone()).await;
    let mut sub = client
        .market_overview
        .create_subscription(MarketOverviewCreateSubscriptionOptions {
            include_sparklines: true,
            ..Default::default()
        })
        .await
        .unwrap();
    ws.await_subscribed(OVERVIEW_CHANNEL).await;
    let first = tokio::time::timeout(WAIT, sub.updates().recv())
        .await
        .expect("snapshot")
        .unwrap();
    assert_eq!(first[0].symbol, "BTC-USDT");
    let live = MarketOverviewBatch {
        markets: vec![MarketOverview {
            symbol_id: 1,
            last_price_ticks: 102,
            change_24h_bps: 7,
            volume_24h_base_scaled: Some(300),
            ..Default::default()
        }],
        ..Default::default()
    };
    ws.push(
        OVERVIEW_CHANNEL,
        centrifugo_publication(&live.encode_to_vec()),
    );
    let rows = tokio::time::timeout(WAIT, sub.updates().recv())
        .await
        .expect("live update")
        .unwrap();
    let row = &rows[0];
    assert_eq!(row.last_price.as_ref().map(|p| p.as_ticks()), Some(102));
    assert_eq!(row.symbol, "BTC-USDT");
    assert_eq!(row.volume_24h_base.as_deref(), Some("0.000003"));
    assert_eq!(row.change_24h_bps, 7);
    assert_eq!(sparkline_ticks(row), expected_sparklines());
    sub.close();
}

// The raw overview stream is enriched like list rows.
#[tokio::test]
async fn overview_subscribe_enriches_live_rows() {
    let api = Api::spawn(ListMarketOverviewResponse::default()).await;
    let ws = Centrifugo::spawn().await;
    let client = api.client(ws.url.clone()).await;
    let mut sub = client.market_overview.subscribe().await.unwrap();
    ws.await_subscribed(OVERVIEW_CHANNEL).await;
    let live = MarketOverviewBatch {
        markets: vec![MarketOverview {
            symbol_id: 1,
            volume_24h_base_scaled: Some(250),
            ..Default::default()
        }],
        ..Default::default()
    };
    ws.push(
        OVERVIEW_CHANNEL,
        centrifugo_publication(&live.encode_to_vec()),
    );
    let Some(polyester::realtime::SubscriptionEvent::Publication(batch)) =
        tokio::time::timeout(WAIT, sub.recv())
            .await
            .expect("live batch")
    else {
        panic!("no live batch publication");
    };
    assert_eq!(batch.markets[0].symbol, "BTC-USDT");
    assert_eq!(
        batch.markets[0].volume_24h_base.as_deref(),
        Some("0.0000025")
    );
}

// A heatmap names the depth it was read at: a reply with no tier, another
// tier, a tier this SDK does not know, or 5000, which the heatmap refuses,
// breaks the contract and is refused.
#[tokio::test]
async fn heatmap_get_refuses_a_reply_of_another_or_no_depth() {
    use polyester::proto::polyester::r#type::v1::DepthTier;
    for served in [
        DepthTier::DEPTH_UNSPECIFIED.into(),
        DepthTier::DEPTH_20.into(),
        DepthTier::DEPTH_5000.into(),
        buffa::EnumValue::<DepthTier>::from(99),
    ] {
        let http = MockHttpServer::spawn(move |request| match request.path.as_str() {
            SPOT_CONFIG => connect_proto_ok(&spot_config()),
            ZIPPER_CONFIG => connect_proto_ok(&zipper_config()),
            HEATMAP => connect_proto_ok(&GetOrderbookHeatmapResponse {
                symbol_id: 1,
                depth: served,
                ..Default::default()
            }),
            _ => HttpScript::NotFound,
        })
        .await;
        let client = Client::new(Config {
            api_url: Some(http.base_url()),
            ws_url: Some("ws://127.0.0.1:9".into()),
            hydrate_catalogs: true,
            timeout: Duration::from_secs(2),
            ..Default::default()
        })
        .unwrap();
        client.wait_for_catalogs().await.unwrap();
        let got = client.heatmap.get("BTC-USDT", "1m", 50, 1, "close").await;
        assert!(
            matches!(&got, Err(Error::ResponseContract { .. })),
            "served {served:?}: {got:?}"
        );
    }
}

const CANDLES: &str = "/marketdata.v1.MarketDataService/GetCandles";

fn candle_point(ts_sec: u64, is_closed: bool) -> CandlePoint {
    CandlePoint {
        ts_sec,
        open: 1_000_000_000,
        high: 1_000_000_000,
        low: 1_000_000_000,
        close: 1_000_000_000,
        volume: 100_000_000,
        is_closed,
        ..Default::default()
    }
}

async fn candles_client(rows: Vec<CandlePoint>) -> (MockHttpServer, Client) {
    let http = MockHttpServer::spawn(move |request| match request.path.as_str() {
        SPOT_CONFIG => connect_proto_ok(&spot_config()),
        ZIPPER_CONFIG => connect_proto_ok(&zipper_config()),
        CANDLES => connect_proto_ok(&GetCandlesResponse {
            symbol_id: 1,
            timeframe: Timeframe::Min1.into(),
            candles: rows.clone(),
            reference_candles: rows.clone(),
            ..Default::default()
        }),
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        ws_url: Some("ws://127.0.0.1:9".into()),
        hydrate_catalogs: true,
        timeout: Duration::from_secs(2),
        ..Default::default()
    })
    .unwrap();
    client.wait_for_catalogs().await.unwrap();
    (http, client)
}

// Options left at their default ask for one-minute candles: the default is a
// real "1m", which the strict parser reads, while an explicitly empty
// timeframe is refused before anything is sent.
#[tokio::test]
async fn default_candle_options_ask_for_one_minute_candles() {
    assert_eq!(GetCandlesOpts::default().timeframe, "1m");
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = sent.clone();
    let http = MockHttpServer::spawn(move |request| match request.path.as_str() {
        SPOT_CONFIG => connect_proto_ok(&spot_config()),
        ZIPPER_CONFIG => connect_proto_ok(&zipper_config()),
        CANDLES => {
            seen.lock()
                .unwrap()
                .push(GetCandlesRequest::decode_from_slice(&request.body).unwrap());
            connect_proto_ok(&GetCandlesResponse {
                symbol_id: 1,
                timeframe: Timeframe::Min1.into(),
                candles: vec![candle_point(60, true)],
                ..Default::default()
            })
        }
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        ws_url: Some("ws://127.0.0.1:9".into()),
        hydrate_catalogs: true,
        timeout: Duration::from_secs(2),
        ..Default::default()
    })
    .unwrap();
    client.wait_for_catalogs().await.unwrap();
    let got = client
        .market_data
        .get_candles_with(GetCandlesOpts {
            symbol: Some("BTC-USDT".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(got.candles.len(), 1);
    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].timeframe.as_known(), Some(Timeframe::Min1));
}

// A candle row says whether its bucket is closed, as the server sends it: the
// open bucket `include_incomplete` prepends reads `false`, finished ones `true`.
#[tokio::test]
async fn candles_say_which_rows_are_closed() {
    let (_http, client) =
        candles_client(vec![candle_point(120, false), candle_point(60, true)]).await;
    let got = client
        .market_data
        .get_candles_with(GetCandlesOpts {
            symbol: Some("BTC-USDT".into()),
            timeframe: "1m".into(),
            include_incomplete: true,
            include_reference: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let flags = |rows: &[polyester::models::Candle]| {
        rows.iter()
            .map(|c| (c.ts_sec, c.is_closed))
            .collect::<Vec<_>>()
    };
    assert_eq!(flags(&got.candles), [(120, false), (60, true)]);
    assert_eq!(flags(&got.reference_candles), [(120, false), (60, true)]);
}

// The current candle is `false` while its bucket is still open and `true` once
// the newest row the server answers is closed.
#[tokio::test]
async fn current_candle_says_whether_it_is_closed() {
    for is_closed in [false, true] {
        let (_http, client) = candles_client(vec![candle_point(120, is_closed)]).await;
        let current = client
            .market_data
            .get_current_candle("BTC-USDT", "1m")
            .await
            .unwrap()
            .expect("current candle");
        assert_eq!((current.ts_sec, current.is_closed), (120, is_closed));
    }
}

// A live candle update is `false` while its bucket is open and `true` on the
// bucket's terminal update.
#[tokio::test]
async fn candle_stream_says_when_a_bucket_closes() {
    let api = Api::spawn(ListMarketOverviewResponse::default()).await;
    let ws = Centrifugo::spawn().await;
    let client = api.client(ws.url.clone()).await;
    let mut sub = client
        .market_data
        .subscribe_candles("BTC-USDT", "1m")
        .await
        .unwrap();
    ws.await_subscribes(1).await;
    let channel = "public:spot:market:candles:1m:1:proto";
    for is_closed in [false, true] {
        let point = candle_point(120, is_closed);
        assert!(
            ws.try_push(channel, centrifugo_publication(&point.encode_to_vec())),
            "the SDK did not subscribe to {channel}"
        );
        let Some(polyester::realtime::SubscriptionEvent::Publication(got)) =
            tokio::time::timeout(WAIT, sub.recv())
                .await
                .expect("no live candle")
        else {
            panic!("no live candle publication");
        };
        assert_eq!((got.ts_sec, got.is_closed), (120, is_closed));
    }
}

const CANDLES_COLUMNS: &str = "/marketdata.v1.MarketDataService/GetCandlesColumns";

// Each case serves the same two primary and two reference rows, oldest first,
// with the server's `is_closed` column (empty from a server that predates it),
// and returns `(ts_sec, is_closed)` for each row.
async fn candle_columns_closed_flags_from(
    is_closed: Vec<bool>,
    include_incomplete: bool,
    page_token: Option<&str>,
) -> (Vec<(i64, bool)>, Vec<(i64, bool)>) {
    use polyester::proto::marketdata::v1::GetCandlesColumnsResponse;

    let columns = GetCandlesColumnsResponse {
        symbol_id: 1,
        timeframe: Timeframe::Min1.into(),
        ts_sec: vec![60, 120],
        open: vec![1, 1],
        high: vec![1, 1],
        low: vec![1, 1],
        close: vec![1, 1],
        volume: vec![1, 1],
        is_closed,
        reference_ts_sec: vec![60, 120],
        reference_open: vec![1, 1],
        reference_high: vec![1, 1],
        reference_low: vec![1, 1],
        reference_close: vec![1, 1],
        reference_volume: vec![1, 1],
        ..Default::default()
    };
    let http = MockHttpServer::spawn(move |request| match request.path.as_str() {
        SPOT_CONFIG => connect_proto_ok(&spot_config()),
        ZIPPER_CONFIG => connect_proto_ok(&zipper_config()),
        CANDLES_COLUMNS => connect_proto_ok(&columns),
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        ws_url: Some("ws://127.0.0.1:9".into()),
        hydrate_catalogs: true,
        timeout: Duration::from_secs(2),
        ..Default::default()
    })
    .unwrap();
    client.wait_for_catalogs().await.unwrap();
    let got = client
        .market_data
        .get_candles_columns(GetCandlesOpts {
            symbol: Some("BTC-USDT".into()),
            timeframe: "1m".into(),
            include_incomplete,
            include_reference: true,
            page_token: page_token.map(str::to_owned),
            ..Default::default()
        })
        .await
        .unwrap();
    let flags = |rows: &[polyester::models::Candle]| {
        rows.iter()
            .map(|c| (c.ts_sec, c.is_closed))
            .collect::<Vec<_>>()
    };
    (flags(&got.candles), flags(&got.reference_candles))
}

// A server that predates the `is_closed` column sends it empty: then
// `get_candles_columns` derives `is_closed` from the request.
async fn candle_columns_closed_flags(
    include_incomplete: bool,
    page_token: Option<&str>,
) -> (Vec<(i64, bool)>, Vec<(i64, bool)>) {
    candle_columns_closed_flags_from(Vec::new(), include_incomplete, page_token).await
}

// The server's `is_closed` column is read row by row: the open candle it
// marks reads `false`, and a newest row it marks closed reads `true` even on
// a first page read with `include_incomplete`. Reference rows stay closed.
#[tokio::test]
async fn candle_columns_read_the_servers_closed_flags() {
    let (primary, reference) =
        candle_columns_closed_flags_from(vec![true, false], true, None).await;
    assert_eq!(primary, [(60, true), (120, false)]);
    assert_eq!(reference, [(60, true), (120, true)]);
    let (primary, _) = candle_columns_closed_flags_from(vec![true, true], true, None).await;
    assert_eq!(primary, [(60, true), (120, true)]);
}

// Without `include_incomplete` every row is a closed candle, on any page.
#[tokio::test]
async fn candle_columns_without_incomplete_are_all_closed() {
    for page_token in [None, Some("older")] {
        let (primary, _) = candle_columns_closed_flags(false, page_token).await;
        assert_eq!(
            primary,
            [(60, true), (120, true)],
            "page_token={page_token:?}"
        );
    }
}

// On a first page (no page token, or an empty one) with `include_incomplete`,
// the newest primary row reads `false`, not known to be closed: the open
// bucket comes last when one is in range, but nothing says whether it was.
// Earlier rows read `true`.
#[tokio::test]
async fn candle_columns_first_page_newest_row_is_not_known_closed() {
    for page_token in [None, Some("")] {
        let (primary, _) = candle_columns_closed_flags(true, page_token).await;
        assert_eq!(
            primary,
            [(60, true), (120, false)],
            "page_token={page_token:?}"
        );
    }
}

// A continuation page holds only candles older than the first page's, all
// closed, so every row reads `true` even with `include_incomplete`.
#[tokio::test]
async fn candle_columns_continuation_page_is_all_closed() {
    let (primary, _) = candle_columns_closed_flags(true, Some("older")).await;
    assert_eq!(primary, [(60, true), (120, true)]);
}

// Reference rows are always closed buckets, whatever the request.
#[tokio::test]
async fn candle_columns_reference_rows_are_always_closed() {
    for include_incomplete in [false, true] {
        for page_token in [None, Some("older")] {
            let (_, reference) = candle_columns_closed_flags(include_incomplete, page_token).await;
            assert_eq!(
                reference,
                [(60, true), (120, true)],
                "include_incomplete={include_incomplete} page_token={page_token:?}"
            );
        }
    }
}

const INDEX_PRICE_CANDLES: &str = "/marketdata.v1.MarketDataService/GetIndexPriceCandles";

// Index price candles send the resolved market, the timeframe, the page size,
// both bounds and the page token, unsigned, and read the reply's columns as
// rows at the pair's reference price scale, newest first, each with its source.
#[tokio::test]
async fn index_price_candles_send_the_request_and_read_the_columns() {
    use polyester::models::{GetIndexPriceCandlesOpts, IndexPriceCandle};
    use polyester::proto::marketdata::v1::{
        GetIndexPriceCandlesRequest, GetIndexPriceCandlesResponse, IndexPriceCandleSource,
    };

    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = sent.clone();
    let http = MockHttpServer::spawn(move |request| match request.path.as_str() {
        SPOT_CONFIG => connect_proto_ok(&spot_config()),
        ZIPPER_CONFIG => connect_proto_ok(&zipper_config()),
        INDEX_PRICE_CANDLES => {
            seen.lock().unwrap().push((
                GetIndexPriceCandlesRequest::decode_from_slice(&request.body).unwrap(),
                request
                    .headers
                    .iter()
                    .any(|(name, _)| name.starts_with("x-api-")),
            ));
            connect_proto_ok(&GetIndexPriceCandlesResponse {
                symbol_id: 1,
                timeframe: Timeframe::Hour1.into(),
                ts_sec: vec![7_200, 3_600, 0],
                open: vec![95_012_500_000_000, 94_990_000_000_000, 1],
                high: vec![95_120_000_000_000, 95_020_000_000_000, 1],
                low: vec![94_980_250_000_000, 94_975_000_000_000, 1],
                close: vec![95_101_000_000_000, 95_012_500_000_000, 1],
                source: vec![
                    IndexPriceCandleSource::INDEX_PRICE_CANDLE_SOURCE_INDEX.into(),
                    IndexPriceCandleSource::INDEX_PRICE_CANDLE_SOURCE_REFERENCE.into(),
                    buffa::EnumValue::from(99),
                ],
                next_page_token: "older".into(),
                ..Default::default()
            })
        }
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        ws_url: Some("ws://127.0.0.1:9".into()),
        hydrate_catalogs: true,
        timeout: Duration::from_secs(2),
        ..Default::default()
    })
    .unwrap();
    client.wait_for_catalogs().await.unwrap();

    let got = client
        .market_data
        .get_index_price_candles_with(GetIndexPriceCandlesOpts {
            symbol: Some("BTC-USDT".into()),
            timeframe: "HOUR_1".into(),
            limit: Some(3),
            start: Some(0),
            end: Some(7_200),
            page_token: Some("token".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let candle =
        |ts_sec, open: &str, high: &str, low: &str, close: &str, source: &str| IndexPriceCandle {
            ts_sec,
            open: open.into(),
            high: high.into(),
            low: low.into(),
            close: close.into(),
            source: source.into(),
        };
    assert_eq!(
        got.candles,
        [
            candle(7_200, "95012.5", "95120", "94980.25", "95101", "index"),
            candle(3_600, "94990", "95020", "94975", "95012.5", "reference"),
            candle(
                0,
                "0.000000001",
                "0.000000001",
                "0.000000001",
                "0.000000001",
                "unspecified"
            ),
        ]
    );
    assert_eq!(
        (
            got.symbol_id,
            got.timeframe.as_str(),
            got.next_page_token.as_str()
        ),
        (1, "1h", "older")
    );

    // The plain call asks for the server's default page size and no bounds.
    client
        .market_data
        .get_index_price_candles("BTC-USDT", "1d", None)
        .await
        .unwrap();

    let sent = sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    let (with, signed) = &sent[0];
    assert!(!signed, "a public read is never signed");
    assert_eq!(with.symbol_id, 1);
    assert_eq!(with.timeframe.as_known(), Some(Timeframe::Hour1));
    assert_eq!(with.limit, 3);
    assert_eq!(with.start_time.as_option().map(|t| t.seconds), Some(0));
    assert_eq!(with.end_time.as_option().map(|t| t.seconds), Some(7_200));
    assert_eq!(with.page_token, "token");
    let (plain, _) = &sent[1];
    assert_eq!(plain.timeframe.as_known(), Some(Timeframe::Day1));
    assert_eq!(plain.limit, 0);
    assert!(plain.start_time.as_option().is_none() && plain.end_time.as_option().is_none());
    assert!(plain.page_token.is_empty());
}

// A reply whose columns disagree in length is refused, not read short.
#[tokio::test]
async fn index_price_candles_refuse_misaligned_columns() {
    use polyester::proto::marketdata::v1::GetIndexPriceCandlesResponse;

    let http = MockHttpServer::spawn(move |request| match request.path.as_str() {
        SPOT_CONFIG => connect_proto_ok(&spot_config()),
        ZIPPER_CONFIG => connect_proto_ok(&zipper_config()),
        INDEX_PRICE_CANDLES => connect_proto_ok(&GetIndexPriceCandlesResponse {
            symbol_id: 1,
            timeframe: Timeframe::Min1.into(),
            ts_sec: vec![60, 0],
            open: vec![1, 1],
            high: vec![1, 1],
            low: vec![1, 1],
            close: vec![1],
            source: Vec::new(),
            ..Default::default()
        }),
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        ws_url: Some("ws://127.0.0.1:9".into()),
        hydrate_catalogs: true,
        timeout: Duration::from_secs(2),
        ..Default::default()
    })
    .unwrap();
    client.wait_for_catalogs().await.unwrap();
    let err = client
        .market_data
        .get_index_price_candles("BTC-USDT", "1m", None)
        .await
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("GetIndexPriceCandles response lengths"),
        "{err}"
    );
}

const TRADES: &str = "/marketdata.v1.MarketDataService/GetTrades";

/// A market data refusal the caller can correct carries a
/// `marketdata.v1.ErrorDetail`: over the wire, its reason reaches the error,
/// for display, while the error reads as it did (the stable code in its
/// message, its ConnectRPC code as its code).
#[tokio::test]
async fn a_market_data_refusal_exposes_its_reason() {
    use base64::Engine as _;
    const REASON: &str = "page_token does not match request";
    let detail = polyester::proto::marketdata::v1::ErrorDetail {
        reason: REASON.into(),
        ..Default::default()
    };
    let body = serde_json::json!({
        "code": "invalid_argument",
        "message": "PAGE_TOKEN_INVALID",
        "details": [{
            "type": "marketdata.v1.ErrorDetail",
            "value": base64::engine::general_purpose::STANDARD_NO_PAD.encode(detail.encode_to_vec()),
        }],
    })
    .to_string();
    let http = MockHttpServer::spawn(move |request| match request.path.as_str() {
        SPOT_CONFIG => connect_proto_ok(&spot_config()),
        ZIPPER_CONFIG => connect_proto_ok(&zipper_config()),
        TRADES => HttpScript::Raw {
            status: 400,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.clone().into_bytes(),
        },
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        hydrate_catalogs: true,
        timeout: Duration::from_secs(2),
        ..Default::default()
    })
    .unwrap();
    client.wait_for_catalogs().await.unwrap();
    let err = client
        .market_data
        .get_trades_with(polyester::models::GetTradesOpts {
            symbol: Some("BTC-USDT".into()),
            page_token: Some("stale".into()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(err.market_data_reason(), Some(REASON), "{err:?}");
    assert!(err.to_string().contains("PAGE_TOKEN_INVALID"), "{err}");
    assert!(
        !err.is_retryable() && !err.mutation_outcome_unknown(),
        "{err:?}"
    );
}

const PRICE_BAND: &str = "/marketdata.v1.MarketDataService/GetPriceBand";

fn proto_band(symbol_id: u32) -> LivePriceBand {
    LivePriceBand {
        symbol_id,
        state: PriceBandState::ACTIVE.into(),
        reference_price_ticks: Some(61_000_250_000_000),
        reference_source: PriceBandReferenceSource::LAST_TRADE.into(),
        max_buy_price_ticks: Some(64_050_260_000_000),
        min_sell_price_ticks: Some(57_950_240_000_000),
        epoch: 3,
        update_id: 41,
        as_of_ts_ns: 1_000_000_000,
        valid_until_ts_ns: 6_000_000_000,
        ..Default::default()
    }
}

fn band_response(band: LivePriceBand) -> GetPriceBandResponse {
    GetPriceBandResponse {
        band: band.into(),
        ..Default::default()
    }
}

/// A client of a server that answers `GetPriceBand` with `answer`, and the
/// pairs it was asked for.
async fn band_client(
    hydrate_catalogs: bool,
    ws_url: Option<String>,
    answer: impl Fn(u32) -> HttpScript + Send + Sync + 'static,
) -> (MockHttpServer, Client, Arc<Mutex<Vec<u32>>>) {
    let asked: Arc<Mutex<Vec<u32>>> = Arc::default();
    let sink = asked.clone();
    let http = MockHttpServer::spawn(move |request| match request.path.as_str() {
        SPOT_CONFIG => connect_proto_ok(&spot_config()),
        ZIPPER_CONFIG => connect_proto_ok(&zipper_config()),
        PRICE_BAND => {
            let symbol_id = GetPriceBandRequest::decode_from_slice(&request.body)
                .unwrap()
                .symbol_id;
            sink.lock().unwrap().push(symbol_id);
            answer(symbol_id)
        }
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        ws_url: Some(ws_url.unwrap_or_else(|| "ws://127.0.0.1:9".into())),
        hydrate_catalogs,
        timeout: Duration::from_secs(2),
        ..Default::default()
    })
    .unwrap();
    if hydrate_catalogs {
        client.wait_for_catalogs().await.unwrap();
    }
    (http, client, asked)
}

// The band is read by name or by ID with the prices the server sent.
#[tokio::test]
async fn price_band_is_read_by_symbol_or_symbol_id() {
    let (_http, client, asked) = band_client(true, None, |id| {
        connect_proto_ok(&band_response(proto_band(id)))
    })
    .await;
    for (symbol, symbol_id, want) in [
        (Some("BONK-USDT"), None, 7),
        (None, Some(1), 1),
        (Some("BTC-USDT"), Some(1), 1),
    ] {
        let band = client
            .market_data
            .get_price_band(symbol, symbol_id)
            .await
            .unwrap();
        assert_eq!(asked.lock().unwrap().pop(), Some(want));
        assert_eq!((band.symbol_id, band.state.as_str()), (want, "active"));
        assert_eq!(band.reference_source, "last_trade");
        let ticks = |price: &Option<polyester::Price>| price.as_ref().map(|p| p.as_ticks());
        assert_eq!(ticks(&band.reference_price), Some(61_000_250_000_000));
        assert_eq!(ticks(&band.max_buy_price), Some(64_050_260_000_000));
        assert_eq!(ticks(&band.min_sell_price), Some(57_950_240_000_000));
        assert_eq!(ticks(&band.min_buy_price), None);
        assert_eq!((band.epoch, band.update_id), (3, 41));
    }
    // No pair, an unknown one, or two that differ: refused before sending.
    for (symbol, symbol_id) in [
        (None, None),
        (Some("NOPE-USDT"), None),
        (Some("BTC-USDT"), Some(7)),
    ] {
        let err = client
            .market_data
            .get_price_band(symbol, symbol_id)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{err:?}");
    }
    assert!(asked.lock().unwrap().is_empty());
}

// Band prices need no catalog scale: an ID alone is read without catalogs.
#[tokio::test]
async fn price_band_by_symbol_id_needs_no_catalogs() {
    let (_http, client, _) = band_client(false, None, |id| {
        connect_proto_ok(&band_response(proto_band(id)))
    })
    .await;
    let band = client.market_data.get_price_band(None, Some(9)).await;
    assert_eq!(band.unwrap().symbol_id, 9);
}

// A reply without a band, or with another pair's, breaks the contract.
#[tokio::test]
async fn price_band_reply_must_carry_the_pairs_band() {
    for reply in [
        GetPriceBandResponse::default(),
        band_response(proto_band(2)),
    ] {
        let (_http, client, _) = band_client(false, None, move |_| connect_proto_ok(&reply)).await;
        let err = client
            .market_data
            .get_price_band(None, Some(1))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
    }
}

// No band confirmed within the last 5 seconds: a refusal to read again, with
// the code the ConnectRPC answer names in its message.
#[tokio::test]
async fn an_unconfirmed_price_band_is_a_retryable_refusal() {
    // Each answer's detail names its own code: 6 for stale, 7 for unknown.
    for (code, detail) in [("PRICE_BAND_STALE", "EAY"), ("PRICE_BAND_UNKNOWN", "EAc")] {
        let body = serde_json::json!({
            "code": "unavailable",
            "message": code,
            "details": [{"type": "marketdata.v1.ErrorDetail", "value": detail}],
        })
        .to_string();
        let (_http, client, _) = band_client(false, None, move |_| HttpScript::Raw {
            status: 503,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.clone().into_bytes(),
        })
        .await;
        let err = client
            .market_data
            .get_price_band(None, Some(1))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::AdmissionUnavailable { code: got, .. } if got == code),
            "{code}: {err:?}"
        );
        assert!(
            err.is_retryable() && !err.mutation_outcome_unknown(),
            "{code}: {err:?}"
        );
    }
}

// The price band read's error when it is answered HTTP 503 with `body`.
async fn price_band_error(content_type: &'static str, body: serde_json::Value) -> Error {
    let body = body.to_string();
    let (_http, client, _) = band_client(false, None, move |_| HttpScript::Raw {
        status: 503,
        headers: vec![("Content-Type".into(), content_type.into())],
        body: body.clone().into_bytes(),
    })
    .await;
    client
        .market_data
        .get_price_band(None, Some(1))
        .await
        .unwrap_err()
}

fn rest_problem(code: &str) -> serde_json::Value {
    serde_json::json!({"code": code, "status": 503, "detail": code})
}

// A REST problem with the same codes reads as the ConnectRPC answer does.
#[tokio::test]
async fn an_unconfirmed_price_band_is_the_same_refusal_over_rest() {
    for code in ["PRICE_BAND_STALE", "PRICE_BAND_UNKNOWN"] {
        let err = price_band_error("application/problem+json", rest_problem(code)).await;
        assert!(
            matches!(&err, Error::AdmissionUnavailable { code: got, .. } if got == code),
            "{code}: {err:?}"
        );
        assert!(
            err.is_retryable() && !err.mutation_outcome_unknown(),
            "{code}: {err:?}"
        );
    }
}

// The auction read's codes are not the price band read's: nothing is known.
#[tokio::test]
async fn a_price_band_read_does_not_take_the_auction_codes() {
    for code in ["AUCTION_STALE", "AUCTION_UNKNOWN"] {
        let connect = serde_json::json!({"code": "unavailable", "message": code});
        for (content_type, body) in [
            ("application/json", connect),
            ("application/problem+json", rest_problem(code)),
        ] {
            let err = price_band_error(content_type, body).await;
            assert!(
                matches!(&err, Error::Server { .. }) && !err.is_retryable(),
                "{code} {content_type}: {err:?}"
            );
        }
    }
}

// The stream delivers each band of the pair's channel, one that lapsed to
// `unknown` included, and starts by name or by ID.
#[tokio::test]
async fn price_band_stream_delivers_each_band() {
    let lapsed = LivePriceBand {
        symbol_id: 7,
        state: PriceBandState::UNKNOWN.into(),
        epoch: 3,
        update_id: 41,
        ..Default::default()
    };
    for (symbol, symbol_id) in [(Some("BONK-USDT"), None), (None, Some(7))] {
        let ws = Centrifugo::spawn().await;
        let (_http, client, asked) =
            band_client(true, Some(ws.url.clone()), |_| HttpScript::NotFound).await;
        let mut sub = client
            .market_data
            .subscribe_price_band(symbol, symbol_id)
            .await
            .unwrap();
        ws.await_subscribes(1).await;
        let channel = "public:spot:market:price_band:7:proto";
        for (band, state, max_buy) in [
            (proto_band(7), "active", Some(64_050_260_000_000)),
            (lapsed.clone(), "unknown", None),
        ] {
            assert!(
                ws.try_push(
                    channel,
                    centrifugo_publication(&band_response(band).encode_to_vec())
                ),
                "the SDK did not subscribe to {channel}"
            );
            let Some(polyester::realtime::SubscriptionEvent::Publication(got)) =
                tokio::time::timeout(WAIT, sub.recv())
                    .await
                    .expect("no price band")
            else {
                panic!("no price band publication");
            };
            assert_eq!((got.symbol_id, got.state.as_str()), (7, state));
            assert_eq!(got.max_buy_price.as_ref().map(|p| p.as_ticks()), max_buy);
        }
        assert!(asked.lock().unwrap().is_empty(), "the stream reads nothing");
    }
}
