//! A market overview row carries the contract's rolling and 24h stats: the
//! 1h, 4h and 7-day windows, the 24h open, trade count and VWAP, and the UTC
//! day's open. Each is decoded the same way in the list snapshot and in a
//! stream batch; one the server leaves out, or sends as 0 for unavailable,
//! is `None`, never zero.

use super::hardening_support::{MockHttpServer, connect_proto_ok};
use buffa::Message as _;
use polyester::Price;
use polyester::codecs::decode::market_overview_batch_from_bytes;
use polyester::models::{MarketOverviewEntry, RollingWindowStats};
use polyester::proto::marketoverview::v1::{
    ListMarketOverviewResponse, MarketOverview, MarketOverviewBatch,
    RollingWindowStats as ProtoStats,
};
use polyester::services::ListMarketOverviewOptions;
use polyester::{Client, Config};

const TICKS: i64 = 1_000_000_000;

fn price(ticks: i64) -> Price {
    Price::from_ticks(ticks, None).unwrap()
}

fn with_stats() -> MarketOverview {
    MarketOverview {
        symbol_id: 1,
        last_price_ticks: 61_000 * TICKS,
        open_24h_ticks: 60_000 * TICKS,
        trade_count_24h: 12_345,
        vwap_24h_ticks: Some(60_512 * TICKS),
        open_utc_day_ticks: 60_250 * TICKS,
        stats_1h: ProtoStats {
            open_ticks: 60_900 * TICKS,
            high_ticks: 61_100 * TICKS,
            low_ticks: 60_800 * TICKS,
            change_bps: 16,
            ..Default::default()
        }
        .into(),
        stats_4h: ProtoStats {
            open_ticks: 60_400 * TICKS,
            high_ticks: 61_200 * TICKS,
            low_ticks: 60_300 * TICKS,
            change_bps: 99,
            ..Default::default()
        }
        .into(),
        stats_7d: ProtoStats {
            open_ticks: 55_000 * TICKS,
            high_ticks: 62_000 * TICKS,
            low_ticks: 54_000 * TICKS,
            change_bps: -1_090,
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

/// A row whose history is unavailable: no windows, no VWAP, and the opens
/// at 0, as the contract sends them then.
fn without_stats() -> MarketOverview {
    MarketOverview {
        symbol_id: 2,
        last_price_ticks: 3 * TICKS,
        ..Default::default()
    }
}

fn assert_stats(row: &MarketOverviewEntry) {
    assert_eq!(row.open_24h, Some(price(60_000 * TICKS)));
    assert_eq!(row.trade_count_24h, 12_345);
    assert_eq!(row.vwap_24h, Some(price(60_512 * TICKS)));
    assert_eq!(row.open_utc_day, Some(price(60_250 * TICKS)));
    assert_eq!(
        row.stats_1h,
        Some(RollingWindowStats {
            open: Some(price(60_900 * TICKS)),
            high: Some(price(61_100 * TICKS)),
            low: Some(price(60_800 * TICKS)),
            change_bps: 16,
        })
    );
    assert_eq!(row.stats_4h.as_ref().map(|s| s.change_bps), Some(99));
    assert_eq!(
        row.stats_7d
            .as_ref()
            .map(|s| (s.open.clone(), s.change_bps)),
        Some((Some(price(55_000 * TICKS)), -1_090))
    );
}

fn assert_absent(row: &MarketOverviewEntry) {
    assert_eq!(
        (&row.open_24h, &row.vwap_24h, &row.open_utc_day),
        (&None, &None, &None)
    );
    assert_eq!(row.trade_count_24h, 0);
    assert_eq!(
        (&row.stats_1h, &row.stats_4h, &row.stats_7d),
        (&None, &None, &None)
    );
}

#[tokio::test]
async fn the_list_snapshot_decodes_the_rolling_and_24h_stats() {
    let http = MockHttpServer::spawn(|_request| {
        connect_proto_ok(&ListMarketOverviewResponse {
            markets: vec![with_stats(), without_stats()],
            ..Default::default()
        })
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .unwrap();
    let list = client
        .market_overview
        .list(ListMarketOverviewOptions::default())
        .await
        .unwrap();
    assert_stats(&list.markets[0]);
    assert_absent(&list.markets[1]);
}

#[test]
fn a_stream_batch_decodes_the_rolling_and_24h_stats() {
    let payload = MarketOverviewBatch {
        markets: vec![with_stats(), without_stats()],
        ..Default::default()
    }
    .encode_to_vec();
    let batch = market_overview_batch_from_bytes(&payload).unwrap();
    assert_stats(&batch.markets[0]);
    assert_absent(&batch.markets[1]);
}
