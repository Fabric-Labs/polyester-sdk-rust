//! Market-data SDK models (Go `models/market.go` / `models/common.go` parity).

use super::CreateSide;
use crate::types::{Price, Quantity};
use serde_json::Value;

/// Options for [`crate::services::MarketDataService::get_candles_with`].
///
/// [`Default::default`] asks for one-minute candles (`timeframe` `"1m"`).
#[derive(Debug, Clone)]
pub struct GetCandlesOpts {
    pub symbol: Option<String>,
    pub symbol_id: Option<u32>,
    /// Candle interval: a label (`"1s"`, `"1m"`, `"3m"`, `"5m"`, `"15m"`,
    /// `"30m"`, `"1h"`, `"2h"`, `"4h"`, `"6h"`, `"8h"`, `"12h"`, `"1d"`,
    /// `"3d"`, `"1w"`, `"1mo"`) or a `Timeframe` enum name (`"MIN_1"`, …),
    /// exactly as written: `"1M"` is refused, not read as one minute, and so
    /// is an empty string. [`Default::default`] sets it to `"1m"`.
    pub timeframe: String,
    pub limit: Option<u32>,
    /// Inclusive lower bound (unix seconds UTC).
    pub start: Option<i64>,
    /// Inclusive upper bound (unix seconds UTC).
    pub end: Option<i64>,
    pub include_incomplete: bool,
    /// When true, request composite reference candles. Their OHLC uses
    /// `reference_price_scale`; primary OHLC uses the fixed price scale 9.
    pub include_reference: bool,
    pub page_token: Option<String>,
}

impl Default for GetCandlesOpts {
    fn default() -> Self {
        Self {
            symbol: None,
            symbol_id: None,
            timeframe: "1m".to_owned(),
            limit: None,
            start: None,
            end: None,
            include_incomplete: false,
            include_reference: false,
            page_token: None,
        }
    }
}

/// Options for [`crate::services::MarketDataService::get_trades_with`].
#[derive(Debug, Clone, Default)]
pub struct GetTradesOpts {
    pub symbol: Option<String>,
    pub symbol_id: Option<u32>,
    pub limit: Option<u32>,
    /// Inclusive lower bound (unix seconds UTC).
    pub start: Option<i64>,
    /// Inclusive upper bound (unix seconds UTC).
    pub end: Option<i64>,
    /// Inclusive lower bound in Unix nanoseconds, as `trades.list` takes it:
    /// sent as the request's Timestamp exactly, so a trade's `ts_ns` bounds
    /// the range at that trade. Give `start` or `start_ts_ns`, not both.
    pub start_ts_ns: Option<u64>,
    /// Inclusive upper bound in Unix nanoseconds, as for `start_ts_ns`. Give
    /// `end` or `end_ts_ns`, not both. A start after the end is refused when
    /// either bound is in nanoseconds.
    pub end_ts_ns: Option<u64>,
    /// Only the trades whose aggressor (taker) bought (`Buy`) or sold
    /// (`Sell`) the base asset. An auction print has no aggressor, so either
    /// side leaves auction prints out. `None` returns every print. Cannot be
    /// combined with `after_trade_id` or `through_trade_id`.
    pub side: Option<CreateSide>,
    /// Continue with the same `side` and time bounds the token was returned
    /// for.
    pub page_token: Option<String>,
    /// Gap-free backfill cursor: return the symbol's trades with `match_id`
    /// greater than this, ascending by `match_id`, up to `limit`. Pass 0 to
    /// start from the first trade, then the response's
    /// [`MarketTradesResult::next_after_trade_id`]. Cannot be combined with
    /// a time bound, `side` or `page_token`.
    pub after_trade_id: Option<u64>,
    /// Read back from a known trade: return the symbol's newest prints whose
    /// [`MarketTrade::first_trade_id`] is at or below this (a print that
    /// covers it included), newest first and gap-free, up to `limit`. Pass 0 for an empty page; continue with the response's
    /// [`MarketTradesResult::next_page_token`] as `page_token` and the same
    /// `through_trade_id`. A value newer than the trades available yet is
    /// answered `unavailable`, which this read retries with backoff for
    /// about 2 s before returning the error. Cannot be combined with
    /// `after_trade_id`, a time bound or `side`.
    pub through_trade_id: Option<u64>,
}

/// Spot pair catalog payload (Go `SpotConfig` raw-map escape hatch) with its
/// typed order limits.
#[derive(Debug, Clone, PartialEq)]
pub struct SpotConfig {
    pub raw: Value,
    /// Order limits of each pair, in catalog order.
    pub pair_order_limits: Vec<PairOrderLimits>,
    /// Default resting-order (GTC and GTD) limit for a typical account across
    /// all pairs; 0 when unpublished. An account may have a lower limit of
    /// its own.
    pub max_open_orders_total: u32,
    /// Every asset of the spot config, in catalog order.
    pub assets: Vec<SpotAsset>,
}

/// One asset of the spot config.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SpotAsset {
    /// Asset code, such as `"BTC"`.
    pub asset: String,
    /// Numeric asset ID used by balance and order APIs.
    pub ledger_id: u32,
    /// Display name, such as `"Bitcoin"`.
    pub name: String,
    /// Suggested decimal places for showing amounts of the asset.
    pub quantity_display_decimals: u32,
    /// Scale of the asset's order quantities.
    pub quantity_scale: u32,
    /// Scale of public candle and market-overview base volume.
    pub market_data_volume_scale: u32,
    /// Whether the asset counts in the account's total equity. `None` means
    /// unknown (a server that predates the field), never `false`: value only
    /// assets where it is `Some(true)`, list `Some(false)` assets by amount
    /// without a value, and show no value for an unknown one. An asset outside
    /// equity can still have a market and an index price.
    pub included_in_equity: Option<bool>,
}

/// Per-order and open-order limits of one spot pair.
///
/// The decimal maxima are strings in the pair's units, exactly as published,
/// and `None` when the pair has no maximum (not zero). An order above one is
/// rejected with `MAX_QTY` or `MAX_NOTIONAL`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PairOrderLimits {
    pub symbol: String,
    pub symbol_id: u32,
    /// Largest quantity of one limit order in base units. A replacement is
    /// checked on its new total less the quantity already filled.
    pub max_limit_qty_base: Option<String>,
    /// Largest quantity of one market order in base units, after converting
    /// a quote-sized order to base.
    pub max_market_qty_base: Option<String>,
    /// Largest notional of one order in quote units: quantity times limit
    /// price, or times protection price for a market order.
    pub max_order_notional_quote: Option<String>,
    /// Largest notional of one market order in quote units, compared exactly:
    /// a buy is valued at its protection price, a sell at its reference price
    /// (the touch or the client's reference price), before slippage.
    pub max_market_notional_quote: Option<String>,
    /// Default resting-order (GTC and GTD) limit for a typical account on
    /// this pair; 0 when unpublished. An account may have a lower limit of
    /// its own.
    pub max_open_orders_per_pair: u32,
    /// The pair's price band; `None` when the pair has none.
    pub price_band: Option<PriceBand>,
}

/// How far from the market an order on a pair may be priced or trade.
///
/// With the band's reference price R and the pair's tick size T, the lower
/// limit is `ceil(R * (1 - lower_bps / 10000) / T) * T` and the upper limit
/// `floor(R * (1 + upper_bps / 10000) / T) * T`. A limit buy priced above the
/// upper limit, or a limit sell priced below the lower limit, is refused with
/// `ERROR_CODE_PRICE_BAND_VIOLATION`, as is a replace that would add exposure
/// beyond the band. A market order, or another order whose price the exchange
/// sets, trades only up to the limit, and its unfilled remainder is canceled
/// with `cancel_reason` `price_band`. The band never cancels a resting order,
/// and a limit order priced away from the market on the passive side is
/// accepted.
///
/// R itself is not published: it follows the pair's last trade, moving at
/// most once per `reference_window_ms`, and moves to the pair's index price
/// when the two diverge by more than the band. The last trade price is a
/// close estimate, so checking a limit price against
/// `last * (1 ± bps / 10000)` before sending avoids most refusals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PriceBand {
    /// How far below the reference price a sell may be priced or trade, in
    /// basis points (1 bp = 0.01%).
    pub lower_bps: u32,
    /// How far above the reference price a buy may be priced or trade, in
    /// basis points.
    pub upper_bps: u32,
    /// How long the reference price stays fixed before it can move to a
    /// newer trade, in milliseconds; 0 moves it with every order.
    pub reference_window_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candle {
    pub ts_sec: i64,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    pub volume: String,
    pub quote_volume: String,
    pub symbol_id: u32,
    pub timeframe: String,
    /// Whether the bucket is closed: `true` for a closed bucket, including
    /// historical rows and a live stream's terminal update, `false` only while
    /// the bucket is still open and its values can still change.
    ///
    /// The columnar reply carries the same flag; see
    /// [`MarketDataService::get_candles_columns`](crate::services::MarketDataService::get_candles_columns)
    /// for how its rows read from a server that predates it.
    pub is_closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandlesResult {
    pub symbol_id: u32,
    pub timeframe: String,
    pub candles: Vec<Candle>,
    pub reference_candles: Vec<Candle>,
    pub next_page_token: String,
}

/// Options for [`crate::services::MarketDataService::get_index_price_candles_with`].
///
/// [`Default::default`] asks for one-minute candles (`timeframe` `"1m"`).
#[derive(Debug, Clone)]
pub struct GetIndexPriceCandlesOpts {
    pub symbol: Option<String>,
    pub symbol_id: Option<u32>,
    /// Candle interval, read exactly as [`GetCandlesOpts::timeframe`] is,
    /// except that one second (`"1s"`, `"SEC_1"`) is refused: it has no
    /// index price candles. An empty string is refused too.
    /// [`Default::default`] sets it to `"1m"`.
    pub timeframe: String,
    /// Page size, at most 10000; `None` takes the server's default of 500.
    pub limit: Option<u32>,
    /// Inclusive lower bound on the bucket start (unix seconds UTC).
    pub start: Option<i64>,
    /// Inclusive upper bound on the bucket start (unix seconds UTC).
    pub end: Option<i64>,
    /// `next_page_token` of a previous page, sent with the same symbol,
    /// timeframe, `start` and `end`.
    pub page_token: Option<String>,
}

impl Default for GetIndexPriceCandlesOpts {
    fn default() -> Self {
        Self {
            symbol: None,
            symbol_id: None,
            timeframe: "1m".to_owned(),
            limit: None,
            start: None,
            end: None,
            page_token: None,
        }
    }
}

/// One closed index price candle. Prices use the pair's
/// `reference_price_scale`; there is no volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexPriceCandle {
    /// Bucket start, in unix seconds (UTC).
    pub ts_sec: i64,
    pub open: String,
    pub high: String,
    pub low: String,
    pub close: String,
    /// The series the candle comes from: `"reference"` for a composite
    /// reference candle (a bucket before the pair's listing), `"index"` for
    /// an index price candle (from the bucket containing the listing on), or
    /// `"unspecified"` for a value this SDK version does not know.
    pub source: String,
}

/// One page of a market's index price candles, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexPriceCandlesResult {
    pub symbol_id: u32,
    pub timeframe: String,
    /// Closed candles, newest first by `ts_sec`. A missing bucket is a gap.
    pub candles: Vec<IndexPriceCandle>,
    /// Cursor for the next, older page; empty when there is none.
    pub next_page_token: String,
}

/// One public trade print. A print covers the trade IDs `first_trade_id`
/// through `last_trade_id`, both inclusive: one ID for a continuous trade,
/// every match of a call auction for an auction print. Prints are contiguous
/// per pair (a print's `first_trade_id` is the previous print's
/// `last_trade_id` + 1) and never cross a book epoch. `last_trade_id`
/// identifies the print: a print read again with the same `last_trade_id`
/// replaces the earlier copy, and the trade cursors (`after_trade_id`,
/// `next_after_trade_id`, `complete_through_trade_id`) fall only on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketTrade {
    pub symbol_id: u32,
    /// The print's first trade ID, inclusive.
    pub first_trade_id: u64,
    /// The print's last trade ID, inclusive; it identifies the print.
    pub last_trade_id: u64,
    pub price: Option<Price>,
    /// The print's total quantity.
    pub qty: Option<Quantity>,
    pub ts_ns: String,
    /// The side that took liquidity: `buy` or `sell` for a continuous trade,
    /// `none` for an auction print, `""` when unset, or `UNKNOWN(<number>)`.
    pub aggressor_side: String,
    /// `continuous`, `auction`, `""` when unset, or `UNKNOWN(<number>)`.
    pub trade_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketTradesResult {
    pub trades: Vec<MarketTrade>,
    /// Opaque cursor for the next page; always empty with `after_trade_id`.
    pub next_page_token: String,
    /// With `after_trade_id` only (0 otherwise): every trade with `match_id`
    /// at or below this exists and is returned by this method. It only grows.
    pub complete_through_trade_id: u64,
    /// With `after_trade_id` only (0 otherwise): the `after_trade_id` of the
    /// next call. It never moves backwards; when it equals the request's
    /// `after_trade_id`, nothing newer is available yet, so retry later with
    /// backoff.
    pub next_after_trade_id: u64,
    /// With `after_trade_id` only: every trade-ID epoch that ended between
    /// `after_trade_id` and `next_after_trade_id`, ascending by epoch.
    pub epoch_ends: Vec<TradeEpochEnd>,
}

/// Where one epoch of a symbol's trade IDs ended. Trade IDs of epoch `e` are
/// greater than `(e-1) * 2^47` and less than `e * 2^47`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TradeEpochEnd {
    pub epoch: u64,
    /// `match_id` of the epoch's last trade; `(epoch-1) * 2^47` when the epoch
    /// ended without trades.
    pub last_trade_id: u64,
}

/// One rolling window's stats on a market overview row
/// ([`MarketOverviewEntry::stats_1h`], `stats_4h`, `stats_7d`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollingWindowStats {
    /// The price at the start of the window: the last trade price before the
    /// window's first minute or, for a market that first traded later, its
    /// first trade.
    pub open: Option<Price>,
    /// Highest price in the window, counting the open and every trade.
    pub high: Option<Price>,
    /// Lowest price in the window, counting the open and every trade.
    pub low: Option<Price>,
    /// Change from the open to the last price in basis points, truncated
    /// toward zero: +123 is +1.23%.
    pub change_bps: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketOverviewEntry {
    pub symbol_id: u32,
    pub symbol: String,
    pub last_price: Option<Price>,
    pub index_price: Option<Price>,
    pub volume_24h_base_scaled: Option<String>,
    /// Base volume decoded with the asset `market_data_volume_scale`.
    pub volume_24h_base: Option<String>,
    pub volume_24h_quote_scaled: Option<String>,
    pub volume_24h_usd_scaled: Option<String>,
    /// Change of the last price over 24 hours, in basis points.
    pub change_24h_bps: i32,
    /// Sparklines the server sent, only when `include_sparklines` was requested.
    pub sparklines: Vec<MarketOverviewSparkline>,
    /// Highest trade price over the last 24 hours; `None` when the server sent none.
    pub high_24h: Option<Price>,
    /// Lowest trade price over the last 24 hours; `None` when the server sent none.
    pub low_24h: Option<Price>,
    /// Best bid price; `None` when the bid side of the book is empty.
    pub best_bid: Option<Price>,
    /// Base quantity at the best bid, at the pair's base quantity scale when the
    /// catalogs know it; `None` when the bid side is empty.
    pub best_bid_qty: Option<Quantity>,
    /// Best ask price; `None` when the ask side of the book is empty.
    pub best_ask: Option<Price>,
    /// Base quantity at the best ask, at the pair's base quantity scale when the
    /// catalogs know it; `None` when the ask side is empty.
    pub best_ask_qty: Option<Quantity>,
    /// Time of the last trade, in epoch nanoseconds; empty when there was none.
    pub last_trade_ts_ns: String,
    /// Time the market was listed, in epoch nanoseconds; empty when unknown.
    pub listed_ts_ns: String,
    /// The pair's live price band, a convenience copy of what the price band
    /// read returns. `None` means no fresh band is known, never that the pair
    /// has no band; a band past its `valid_until_ts_ns` is unknown too (see
    /// [`LivePriceBand::is_fresh_at`]). The overview stream sends a row again
    /// when its band changes, appears or lapses, not on each confirmation.
    /// To check an order price, read the price band itself.
    pub price_band: Option<LivePriceBand>,
    /// The 24h open that `change_24h_bps` is measured from; `None` while it
    /// is unavailable (the server sends 0 then): the market has no trade
    /// yet, its first trade is a few seconds old, or its trade history cannot
    /// be read for a while.
    pub open_24h: Option<Price>,
    /// Number of trades executed in the 24h window.
    pub trade_count_24h: u64,
    /// Volume-weighted average trade price over the 24h window; `None` when
    /// the window has no base volume or the server omits it.
    pub vwap_24h: Option<Price>,
    /// The price at the start of the current UTC day; `None` while it is
    /// unavailable (the server sends 0 then), such as a few seconds after
    /// 00:00 UTC while the new day's first price is still being recorded.
    pub open_utc_day: Option<Price>,
    /// Rolling 1-hour stats; `None` while the window's open is unavailable.
    pub stats_1h: Option<RollingWindowStats>,
    /// Rolling 4-hour stats; `None` under the same conditions as `stats_1h`.
    pub stats_4h: Option<RollingWindowStats>,
    /// Rolling 7-day stats; `None` under the same conditions as `stats_1h`.
    pub stats_7d: Option<RollingWindowStats>,
    /// The row's version. Every change to the row's values, sparklines aside,
    /// gives it a strictly greater version, and a row sent again unchanged
    /// keeps its version. The list and the stream carry the same version for
    /// the same row. 0 means the server did not set it. A server that sets it
    /// never sends 0.
    pub version: u64,
}

/// A pair's live price band, as
/// [`crate::services::MarketDataService::get_price_band`] reads it,
/// [`crate::services::MarketDataService::subscribe_price_band`] streams it and
/// a market overview row copies it. Prices are exact price ticks (quote units
/// scaled by 1e9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePriceBand {
    pub symbol_id: u32,
    /// `active` (at least one price lies inside the band), `off` (the pair
    /// applies no band), `empty` (the band is on and no price lies inside it:
    /// every order that adds exposure is refused until the reference or the
    /// settings change; not a trading halt) or `unknown` (no band was
    /// confirmed current within the last 5 seconds); `unknown(<n>)` for a
    /// state newer than this SDK.
    pub state: String,
    /// The reference price; set when `state` is `active` or `empty`.
    pub reference_price: Option<Price>,
    /// `last_trade`, `listing_reference` or `index_price`; empty when `state`
    /// is `off` or `unknown`.
    pub reference_source: String,
    /// The highest buy and lowest sell limit prices admitted, inclusive; set
    /// only when `state` is `active`.
    pub max_buy_price: Option<Price>,
    pub min_sell_price: Option<Price>,
    /// The lowest buy and highest sell limit prices admitted, inclusive; set
    /// only when the band limits passive prices too.
    pub min_buy_price: Option<Price>,
    pub max_sell_price: Option<Price>,
    /// When the band last changed, in epoch nanoseconds.
    pub updated_ts_ns: u64,
    /// From when the next order operation on the pair may move the reference
    /// price, in epoch nanoseconds; `None` unless `state` is `active` or
    /// `empty`.
    pub reanchor_eligible_ts_ns: Option<u64>,
    /// A trade newer than the reference price is waiting to move it.
    pub reanchor_pending: bool,
    /// The band's settings, as the spot config returns them; `None` when
    /// `state` is `off` or they cannot be expressed exactly. The limits above
    /// are authoritative either way.
    pub parameters: Option<PriceBand>,
    /// Never decreases; a band of a greater epoch is newer.
    pub epoch: u64,
    /// Orders bands within one epoch: a greater value is newer.
    pub update_id: u64,
    /// When the band was last confirmed current, in epoch nanoseconds.
    pub as_of_ts_ns: u64,
    /// `as_of_ts_ns` plus 5 seconds: after it, treat the band as unknown.
    pub valid_until_ts_ns: u64,
}

impl LivePriceBand {
    /// Whether this band is known to be current at `now`: not `unknown` and
    /// not past `valid_until_ts_ns`. A band that is not fresh means no band
    /// is known, never that the pair has none.
    pub fn is_fresh_at(&self, now: std::time::SystemTime) -> bool {
        if self.state == "unknown" || self.state.starts_with("unknown(") || self.state.is_empty() {
            return false;
        }
        now.duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_nanos()).ok())
            .is_some_and(|nanos| nanos <= self.valid_until_ts_ns)
    }
}

/// Sort key of a market overview list, the contract's `MarketOrderBy`
/// ([`crate::services::ListMarketOverviewOptions::order_by`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarketOverviewOrderBy {
    /// The absolute 24h change, in basis points.
    Change24hBps,
    /// The 24h USD volume; markets without one sort last either way.
    Volume24hUsd,
    /// The last traded price.
    LastPrice,
    /// The listing time.
    DateAdded,
}

impl MarketOverviewOrderBy {
    /// `"change_24h_bps"`, `"volume_24h_usd"`, `"last_price"` or `"date_added"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Change24hBps => "change_24h_bps",
            Self::Volume24hUsd => "volume_24h_usd",
            Self::LastPrice => "last_price",
            Self::DateAdded => "date_added",
        }
    }
}

/// A last-price range of a market overview list, the contract's
/// `PriceTicksRange` ([`crate::services::ListMarketOverviewOptions::last_price`]).
///
/// Inclusive bounds in price ticks; a bound left `None` leaves that side open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct MarketOverviewPriceTicksRange {
    pub min_ticks: Option<i64>,
    pub max_ticks: Option<i64>,
}

/// A signed 24h change range of a market overview list, the contract's
/// `BpsRange` ([`crate::services::ListMarketOverviewOptions::change_24h`]).
///
/// Inclusive bounds in basis points; a bound left `None` leaves that side open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct MarketOverviewBpsRange {
    pub min_bps: Option<i32>,
    pub max_bps: Option<i32>,
}

/// A 24h USD volume range of a market overview list, the contract's
/// `UsdVolumeRange` ([`crate::services::ListMarketOverviewOptions::volume_24h`]).
///
/// Inclusive bounds in USD scaled by 10^6, as
/// [`MarketOverviewEntry::volume_24h_usd_scaled`] reads it; a bound left
/// `None` leaves that side open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct MarketOverviewUsdVolumeRange {
    pub min_usd_scaled: Option<i64>,
    pub max_usd_scaled: Option<i64>,
}

/// Sort direction of a market overview list, the contract's `SortDirection`
/// ([`crate::services::ListMarketOverviewOptions::sort`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarketOverviewSort {
    /// Lowest or oldest first.
    Asc,
    /// Highest or newest first.
    Desc,
}

impl MarketOverviewSort {
    /// `"asc"` or `"desc"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }
}

/// A sparkline a market overview list asks for, the contract's
/// `SparklineInterval`
/// ([`crate::services::ListMarketOverviewOptions::sparkline_intervals`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarketOverviewSparklineInterval {
    OneHour,
    TwentyFourHours,
    OneWeek,
    OneMonth,
}

impl MarketOverviewSparklineInterval {
    /// `"SPARKLINE_1H"`, `"SPARKLINE_24H"`, `"SPARKLINE_1W"` or
    /// `"SPARKLINE_1M"`, as [`MarketOverviewSparkline::interval`] reads it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OneHour => "SPARKLINE_1H",
            Self::TwentyFourHours => "SPARKLINE_24H",
            Self::OneWeek => "SPARKLINE_1W",
            Self::OneMonth => "SPARKLINE_1M",
        }
    }
}

/// A market's recent closing prices over `interval`, newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketOverviewSparkline {
    /// `SPARKLINE_1H`, `SPARKLINE_24H`, `SPARKLINE_1W` or `SPARKLINE_1M`.
    pub interval: String,
    pub close_prices: Vec<Price>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotPairVolumeSeries {
    pub symbol_id: u32,
    pub symbol: String,
    pub volume_usd_scaled: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotVolumeHistory {
    pub bucket: String,
    pub start_ts_sec: u32,
    pub end_ts_sec: u32,
    pub points: u32,
    pub pairs: Vec<SpotPairVolumeSeries>,
    pub total_volume_usd_scaled: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketOverviewList {
    pub markets: Vec<MarketOverviewEntry>,
    pub next_page_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrencyMetadata {
    pub code: String,
    pub default_english_name: String,
    pub symbol: String,
    pub fraction_digits: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrencyConversionConfig {
    pub fiat: Vec<CurrencyMetadata>,
    pub stablecoins: Vec<CurrencyMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiatConversionRate {
    pub code: String,
    pub units_per_usd_e8: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiatConversionSnapshot {
    pub rates: Vec<FiatConversionRate>,
    pub source_ts_sec: u64,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StablecoinConversionRate {
    pub code: String,
    pub usd_per_unit_e8: i64,
    pub source_ts_sec: u64,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrencyConversionRates {
    pub fiat: Option<FiatConversionSnapshot>,
    pub stablecoins: Vec<StablecoinConversionRate>,
    pub snapshot_ts_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderbookLevel {
    pub price: Option<Price>,
    pub qty: Option<Quantity>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderbookData {
    pub symbol: String,
    /// Levels per side requested: the `depth` passed to `orderbook.get`, or 50
    /// when it was 0 or `None`; the depth a managed subscription was created
    /// with.
    pub depth: u32,
    /// Book sequence as a decimal u64, monotonic within one `book_epoch`;
    /// compare it only with sequences of the same epoch.
    pub book_seq: String,
    /// Epoch of `book_seq` as a decimal u64, set on `orderbook.get` snapshots
    /// only. Order snapshots by `(book_epoch, book_seq)` with
    /// [`crate::codecs::decode::compare_snapshots`]: a higher epoch is newer
    /// whatever its `book_seq`, and a new epoch may restart `book_seq`. "0"
    /// while `available` is false. A managed [`crate::orderbook::Subscription`]
    /// view leaves it empty: its delta stream carries no epoch.
    ///
    /// A snapshot is a frozen view at its own `(book_epoch, book_seq)`: keep it
    /// apart from a live book and never apply stream updates to it.
    pub book_epoch: String,
    pub bids: Vec<OrderbookLevel>,
    pub asks: Vec<OrderbookLevel>,
    /// True when the book is current: `bids` and `asks` are its levels, and
    /// an empty side means no liquidity. False while the server is building
    /// the book or after it was invalidated: its levels are unknown, not
    /// empty, so fetch the snapshot again later instead of treating empty
    /// sides as no liquidity.
    ///
    /// This is the server's value as sent, never inferred from the levels. A
    /// live [`crate::orderbook::Subscription`] view carries the value of the
    /// last snapshot it fetched, and false from an update the book missed
    /// (an update that does not start at the book's `book_seq`) until the
    /// next full `reset` view the publisher sends, about every 30 seconds
    /// and after a gap. A server that predates this field always reports
    /// false.
    pub available: bool,
    /// The server's best-effort time of this book state: the snapshot's time
    /// on `orderbook.get`, and on a managed [`crate::orderbook::Subscription`]
    /// view the time of the latest snapshot or update applied to the book.
    /// `None` when the server sent none; never the local receipt time. Its
    /// precision is the platform's `SystemTime`: the server's nanoseconds on
    /// Unix-like targets, truncated to 100 ns intervals on Windows. Order
    /// snapshots by `(book_epoch, book_seq)`, not by `ts`.
    pub ts: Option<std::time::SystemTime>,
}
