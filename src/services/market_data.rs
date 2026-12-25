use super::ServiceContext;
use super::limits::{
    CANDLES_LIMIT_MAX, MARKET_OVERVIEW_LIMIT_MAX, MARKET_TRADES_LIMIT_MAX, check_limit,
};
use super::unary;
#[cfg(feature = "orderbook")]
use crate::codecs::decode::{
    DEPTH_TIERS, depth_tier_for_levels, orderbook_from_proto, orderbook_snapshot_depth,
    orderbook_stream_tier, require_published_stream_depth,
};
#[cfg(feature = "marketdata")]
use crate::codecs::decode::{
    asset_info_list_from_proto, candles_columns_from_proto, candles_from_proto,
    index_price_candles_from_proto, market_trades_from_proto, price_band_from_response,
    spot_config_from_proto,
};
#[cfg(feature = "marketoverview")]
use crate::codecs::decode::{
    currency_conversion_config_from_proto, currency_conversion_rates_from_proto,
    market_overview_list_from_proto, spot_volume_history_from_proto,
};
#[cfg(feature = "marketdata")]
use crate::connect::marketdata::v1::MarketDataServiceClient;
#[cfg(feature = "marketoverview")]
use crate::connect::marketoverview::v1::MarketOverviewServiceClient;
#[cfg(feature = "orderbook")]
use crate::connect::orderbook::v1::OrderbookServiceClient;
use crate::errors::{Error, Result};
use crate::models::{
    AssetInfo, Candle, CandlesResult, CreateSide, CurrencyConversionConfig,
    CurrencyConversionRates, GetCandlesOpts, GetIndexPriceCandlesOpts, GetTradesOpts,
    IndexPriceCandlesResult, LivePriceBand, MarketOverviewList, MarketTradesResult, OrderbookData,
    SpotConfig, SpotVolumeHistory,
};
use crate::models::{MarketOverviewEntry, MarketTrade, OrderBookDeltaUpdate};
use crate::proto::marketdata::v1::{
    GetCandlesColumnsRequest, GetCandlesRequest, GetIndexPriceCandlesRequest, GetPriceBandRequest,
    GetSpotConfigRequest, GetTradesRequest, ListAssetInfoRequest, SideFilter, Timeframe,
};
#[cfg(feature = "marketoverview")]
use crate::proto::marketoverview::v1::{
    BpsRange, GetCurrencyConversionConfigRequest, GetCurrencyConversionRatesRequest,
    GetSpotVolumeHistoryRequest, ListMarketOverviewRequest, MarketOrderBy, PriceTicksRange,
    SortDirection, SparklineInterval, UsdVolumeRange,
};
#[cfg(feature = "orderbook")]
use crate::proto::orderbook::v1::GetOrderBookRequest;
use crate::proto::polyester::r#type::v1::DepthTier;
use crate::types::money::Quantity;
use buffa_types::google::protobuf::Timestamp;

#[cfg(feature = "marketdata")]
#[cfg_attr(docsrs, doc(cfg(feature = "marketdata")))]
#[derive(Clone)]
pub struct MarketDataService {
    ctx: ServiceContext,
}

#[cfg(feature = "marketdata")]
impl MarketDataService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    fn client(&self) -> MarketDataServiceClient<crate::transport::SharedTransport> {
        MarketDataServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        )
    }

    fn resolve_symbol_id(
        &self,
        symbol: Option<&str>,
        symbol_id: Option<u32>,
        label: &str,
    ) -> Result<u32> {
        if let Some(id) = symbol_id.filter(|id| *id != 0) {
            self.ctx
                .catalogs
                .require_symbol_matches_id(symbol, id, label)?;
            return Ok(id);
        }
        let Some(symbol) = symbol.filter(|s| !s.is_empty()) else {
            return Err(Error::validation(format!(
                "{label} requires symbol or symbol_id"
            )));
        };
        self.ctx
            .catalogs
            .symbol_id_for_symbol(symbol)
            .ok_or_else(|| {
                Error::validation(format!(
                    "unknown symbol {symbol}; call hydrate_catalogs / get_spot_config first"
                ))
            })
    }

    fn require_market_data_volume_scale(&self, symbol_id: u32, label: &str) -> Result<u32> {
        self.ctx
            .catalogs
            .market_data_volume_scale_for_symbol_id(symbol_id)
            .ok_or_else(|| {
                Error::validation(format!(
                    "{label} requires a hydrated market_data_volume_scale for symbol_id {symbol_id}"
                ))
            })
    }

    fn require_quantity_scale(&self, symbol_id: u32, label: &str) -> Result<u32> {
        self.ctx
            .catalogs
            .base_quantity_scale_for_symbol_id(symbol_id)
            .ok_or_else(|| {
                Error::validation(format!(
                    "{label} requires a catalog quantity scale for symbol_id {symbol_id}; \
                     wait_for_catalogs or hydrate the spot catalog first"
                ))
            })
    }

    fn timestamp_field(secs: Option<i64>) -> buffa::MessageField<Timestamp> {
        Self::timestamp_at(secs.map(|seconds| (seconds, 0)))
    }

    fn timestamp_at(bound: Option<(i64, i32)>) -> buffa::MessageField<Timestamp> {
        match bound {
            Some((seconds, nanos)) => Timestamp {
                seconds,
                nanos,
                ..Default::default()
            }
            .into(),
            None => buffa::MessageField::none(),
        }
    }

    /// One inclusive `get_trades_with` bound, given in Unix seconds or Unix
    /// nanoseconds, as `(seconds, nanos)`: nanoseconds map exactly. `None`
    /// when neither is given; both is refused.
    fn trades_bound(
        secs: Option<i64>,
        ts_ns: Option<u64>,
        name: &str,
    ) -> Result<Option<(i64, i32)>> {
        match (secs, ts_ns) {
            (Some(_), Some(_)) => Err(Error::validation(format!(
                "get_trades {name} and {name}_ts_ns cannot both be set; give one"
            ))),
            (Some(seconds), None) => Ok(Some((seconds, 0))),
            // Both parts fit: u64 nanoseconds are below 2**35 seconds.
            (None, Some(ns)) => Ok(Some((
                (ns / 1_000_000_000) as i64,
                (ns % 1_000_000_000) as i32,
            ))),
            (None, None) => Ok(None),
        }
    }

    /// Spot pair catalog (Go `SpotConfig` raw-map escape hatch) with typed
    /// order limits. A malformed order limit is an error.
    ///
    /// Every pair of `raw` carries its own market protection defaults,
    /// `defaultMarketSlippageBpsBuy`, `defaultMarketSlippageBpsSell` and
    /// `maxClientRefDriftBps`, each 1 to 10000 basis points and never
    /// absent: the exact values the exchange applies to a market order, or a
    /// trigger's market child, that sets no slippage of its own. There is no
    /// separate exchange-wide fallback.
    pub async fn get_spot_config(&self) -> Result<SpotConfig> {
        let resp = unary::await_public(
            self.client()
                .get_spot_config(GetSpotConfigRequest::default()),
        )
        .await?
        .into_owned();
        spot_config_from_proto(&resp)
    }

    /// Asset information (`marketdata.v1.MarketDataService/ListAssetInfo`):
    /// team-maintained descriptions, official links and known launch dates
    /// and prices, and market datapoints (supply, market capitalization,
    /// rank) with their source and observation time.
    /// Public: no API key is needed and the request is never signed.
    ///
    /// Pass the numeric asset IDs to read (the spot config's `ledger_id`), or
    /// none for every saved entry. Duplicate and unknown IDs are ignored, and
    /// assets with neither an editorial nor market datapoints are left out;
    /// an asset with datapoints only has an empty editorial. The result is
    /// complete, with no paging, in ascending `asset_id` order.
    ///
    /// At most 1000 IDs, each from 1 to 2147483647, as the contract allows;
    /// any other list is refused with [`Error::Validation`] before sending.
    pub async fn list_asset_info(&self, asset_ids: &[u32]) -> Result<Vec<AssetInfo>> {
        super::limits::check_asset_info_ids(asset_ids)?;
        let req = ListAssetInfoRequest {
            asset_ids: asset_ids.to_vec(),
            ..Default::default()
        };
        // "/marketdata.v1.MarketDataService/ListAssetInfo"
        let resp = unary::await_public(self.client().list_asset_info(req))
            .await?
            .into_owned();
        asset_info_list_from_proto(&resp)
    }

    /// Recent public trades for a symbol (resolves `symbol_id` via catalogs after hydrate).
    pub async fn get_trades(&self, symbol: &str, limit: Option<u32>) -> Result<MarketTradesResult> {
        self.get_trades_with(GetTradesOpts {
            symbol: Some(symbol.to_owned()),
            limit,
            ..Default::default()
        })
        .await
    }

    /// The trades of pair `symbol_id` after `after_trade_id`, decoded with
    /// `quantity_scale` rather than the client's catalog: the market-data
    /// stream reads its trade gaps with the catalog of the connection that
    /// found them.
    pub(crate) async fn trades_after_scaled(
        &self,
        symbol_id: u32,
        quantity_scale: u32,
        after_trade_id: u64,
        limit: u32,
    ) -> Result<MarketTradesResult> {
        let req = GetTradesRequest {
            symbol_id,
            limit,
            after_trade_id: Some(after_trade_id),
            ..Default::default()
        };
        let resp = unary::await_public(self.client().get_trades(req))
            .await?
            .into_owned();
        market_trades_from_proto(&resp, quantity_scale)
    }

    pub async fn get_trades_with(&self, opts: GetTradesOpts) -> Result<MarketTradesResult> {
        let limit = opts.limit.unwrap_or(0);
        check_limit("get_trades", limit, MARKET_TRADES_LIMIT_MAX)?;
        // The input alone decides these, so they are refused before the
        // catalog wait: an unavailable catalog never hides them.
        let page_token = opts.page_token.unwrap_or_default();
        let start = Self::trades_bound(opts.start, opts.start_ts_ns, "start")?;
        let end = Self::trades_bound(opts.end, opts.end_ts_ns, "end")?;
        if opts.after_trade_id.is_some()
            && (start.is_some() || end.is_some() || opts.side.is_some() || !page_token.is_empty())
        {
            return Err(Error::validation(
                "get_trades after_trade_id cannot be combined with start, end, start_ts_ns, \
                 end_ts_ns, side or page_token",
            ));
        }
        if opts.through_trade_id.is_some()
            && (opts.after_trade_id.is_some()
                || start.is_some()
                || end.is_some()
                || opts.side.is_some())
        {
            return Err(Error::validation(
                "get_trades through_trade_id cannot be combined with after_trade_id, start, end, \
                 start_ts_ns, end_ts_ns or side",
            ));
        }
        if let (Some(from), Some(to)) = (start, end)
            && (opts.start_ts_ns.is_some() || opts.end_ts_ns.is_some())
        {
            let ns = |(seconds, nanos): (i64, i32)| {
                i128::from(seconds) * 1_000_000_000 + i128::from(nanos)
            };
            if ns(from) > ns(to) {
                return Err(Error::validation(format!(
                    "get_trades start ({} ns) must be <= end ({} ns) when both are set",
                    ns(from),
                    ns(to)
                )));
            }
        }
        // Decoded with the pair's catalog scales.
        self.ctx.wait_for_catalogs().await?;
        let symbol_id =
            self.resolve_symbol_id(opts.symbol.as_deref(), opts.symbol_id, "get_trades")?;
        let quantity_scale = self.require_quantity_scale(symbol_id, "get_trades")?;
        let req = GetTradesRequest {
            symbol_id,
            limit,
            start_time: Self::timestamp_at(start),
            end_time: Self::timestamp_at(end),
            side: match opts.side {
                None => SideFilter::SIDE_UNSPECIFIED,
                Some(CreateSide::Buy) => SideFilter::BUY,
                Some(CreateSide::Sell) => SideFilter::SELL,
            }
            .into(),
            page_token,
            after_trade_id: opts.after_trade_id,
            through_trade_id: opts.through_trade_id,
            ..Default::default()
        };
        // A trade id newer than the trades available yet is answered
        // `unavailable`: the contract says to retry with backoff.
        let resp = if req.through_trade_id.is_some() {
            let client = self.client();
            unary::await_public_retrying_unavailable(req, unary::TRADES_THROUGH_READ_RETRY, |req| {
                client.get_trades(req)
            })
            .await?
        } else {
            unary::await_public(self.client().get_trades(req)).await?
        }
        .into_owned();
        market_trades_from_proto(&resp, quantity_scale)
    }

    /// Candle series for a symbol, ordered newest-first by `ts_sec`.
    ///
    /// `interval` is a documented label or `Timeframe` enum name exactly as
    /// written, such as `"1m"`, `"MIN_1"`, `"5m"` or `"1mo"`; anything else,
    /// an empty string or `"1M"` included, is a validation error before any
    /// catalog wait or request. When incomplete candles are requested, the
    /// current open candle is prepended.
    pub async fn get_candles(
        &self,
        symbol: &str,
        interval: &str,
        limit: Option<u32>,
    ) -> Result<CandlesResult> {
        self.get_candles_with(GetCandlesOpts {
            symbol: Some(symbol.to_owned()),
            timeframe: interval.to_owned(),
            limit,
            ..Default::default()
        })
        .await
    }

    pub async fn get_candles_with(&self, opts: GetCandlesOpts) -> Result<CandlesResult> {
        check_limit("get_candles", opts.limit.unwrap_or(0), CANDLES_LIMIT_MAX)?;
        // An unknown timeframe is refused before the catalog wait or any request.
        candle_timeframe(&opts)?;
        // Decoded with the pair's catalog scales.
        self.ctx.wait_for_catalogs().await?;
        let (req, volume_scale) = self.build_candles_request(&opts)?;
        let symbol_id = req.symbol_id;
        let resp = unary::await_public(self.client().get_candles(req))
            .await?
            .into_owned();
        candles_from_proto(
            &resp,
            volume_scale,
            self.ctx
                .catalogs
                .reference_price_scale_for_symbol_id(symbol_id),
        )
    }

    /// Latest candle for a symbol/timeframe, or `None` when the market has no rows.
    pub async fn get_current_candle(
        &self,
        symbol: &str,
        timeframe: &str,
    ) -> Result<Option<Candle>> {
        let result = self
            .get_candles_with(GetCandlesOpts {
                symbol: Some(symbol.to_owned()),
                timeframe: timeframe.to_owned(),
                limit: Some(1),
                include_incomplete: true,
                ..Default::default()
            })
            .await?;
        Ok(newest_candle(result))
    }

    /// Columnar OHLCV candles decoded into row-oriented [`CandlesResult`].
    ///
    /// Each primary row's [`Candle::is_closed`] is the server's `is_closed`
    /// flag, as [`Self::get_candles`] reports it: with `include_incomplete`
    /// the current open candle is appended last on the first page and is the
    /// only row that reads `false`; it does not count toward `limit`.
    /// Reference rows are always closed buckets and read `true`.
    ///
    /// From a server that predates the flag (an empty `is_closed` column),
    /// every row reads `true` except, on a first page (no `page_token`) read
    /// with `include_incomplete`, the newest primary row, which reads `false`,
    /// meaning "not known to be closed".
    pub async fn get_candles_columns(&self, opts: GetCandlesOpts) -> Result<CandlesResult> {
        check_limit(
            "get_candles_columns",
            opts.limit.unwrap_or(0),
            CANDLES_LIMIT_MAX,
        )?;
        // An unknown timeframe is refused before the catalog wait or any request.
        candle_timeframe(&opts)?;
        // Decoded with the pair's catalog scales.
        self.ctx.wait_for_catalogs().await?;
        let (base, volume_scale) = self.build_candles_request(&opts)?;
        // Only a first page can hold the open candle: a continuation page
        // holds only older, closed candles.
        let may_hold_open_candle = base.include_incomplete && base.page_token.is_empty();
        let req = GetCandlesColumnsRequest {
            symbol_id: base.symbol_id,
            timeframe: base.timeframe,
            limit: base.limit,
            start_time: base.start_time,
            end_time: base.end_time,
            include_incomplete: base.include_incomplete,
            include_reference: base.include_reference,
            page_token: base.page_token,
            ..Default::default()
        };
        let resp = unary::await_public(self.client().get_candles_columns(req))
            .await?
            .into_owned();
        // A server that predates the `is_closed` column leaves it empty.
        let flags_provided = !resp.is_closed.is_empty();
        let mut result = candles_columns_from_proto(
            &resp,
            volume_scale,
            self.ctx
                .catalogs
                .reference_price_scale_for_symbol_id(base.symbol_id),
        )?;
        if may_hold_open_candle
            && !flags_provided
            && let Some(newest) = result.candles.last_mut()
        {
            // The open candle, when one is in range, comes last in the
            // oldest-first primary series, unflagged.
            newest.is_closed = false;
        }
        Ok(result)
    }

    /// Index price candles for a symbol
    /// (`marketdata.v1.MarketDataService/GetIndexPriceCandles`), newest first
    /// by `ts_sec`: one continuous series of the market's composite reference
    /// candles before the bucket containing its listing, and its index price
    /// candles from that bucket on, each marked with its
    /// [`IndexPriceCandle::source`](crate::models::IndexPriceCandle::source).
    /// Public: no API key is needed and the request is never signed.
    ///
    /// `interval` is read as [`Self::get_candles`] reads it, except that one
    /// second (`"1s"`, `"SEC_1"`) has no index price candles; that, an empty
    /// string or any other unknown label is a validation error before any
    /// catalog wait or request.
    pub async fn get_index_price_candles(
        &self,
        symbol: &str,
        interval: &str,
        limit: Option<u32>,
    ) -> Result<IndexPriceCandlesResult> {
        self.get_index_price_candles_with(GetIndexPriceCandlesOpts {
            symbol: Some(symbol.to_owned()),
            timeframe: interval.to_owned(),
            limit,
            ..Default::default()
        })
        .await
    }

    /// [`Self::get_index_price_candles`] with a time range and paging.
    ///
    /// Only closed candles are returned; a bucket without a valid index price
    /// is omitted, so a missing `ts_sec` is a gap. Prices use the pair's
    /// `reference_price_scale`, and a pair whose catalog has none is refused
    /// with [`Error::Validation`] before sending. A `limit` above 10000 is
    /// refused before sending; `None` takes the server's default of 500.
    /// Follow `next_page_token` with the same symbol, timeframe, `start` and
    /// `end`; a page token of another candle method is refused by the API.
    pub async fn get_index_price_candles_with(
        &self,
        opts: GetIndexPriceCandlesOpts,
    ) -> Result<IndexPriceCandlesResult> {
        let limit = opts.limit.unwrap_or(0);
        check_limit("get_index_price_candles", limit, CANDLES_LIMIT_MAX)?;
        // An unknown timeframe is refused before the catalog wait or any request.
        let timeframe = parse_index_price_timeframe(&opts.timeframe)?;
        // Decoded with the pair's catalog scales.
        self.ctx.wait_for_catalogs().await?;
        let symbol_id = self.resolve_symbol_id(
            opts.symbol.as_deref(),
            opts.symbol_id,
            "get_index_price_candles",
        )?;
        let price_scale = self
            .ctx
            .catalogs
            .reference_price_scale_for_symbol_id(symbol_id)
            .ok_or_else(|| {
                Error::validation(format!(
                    "index price candles require reference_price_scale for symbol_id {symbol_id}"
                ))
            })?;
        let req = GetIndexPriceCandlesRequest {
            symbol_id,
            timeframe: timeframe.into(),
            limit,
            start_time: Self::timestamp_field(opts.start),
            end_time: Self::timestamp_field(opts.end),
            page_token: opts.page_token.unwrap_or_default(),
            ..Default::default()
        };
        // "/marketdata.v1.MarketDataService/GetIndexPriceCandles"
        let resp = unary::await_public(self.client().get_index_price_candles(req))
            .await?
            .into_owned();
        index_price_candles_from_proto(&resp, price_scale)
    }

    fn build_candles_request(&self, opts: &GetCandlesOpts) -> Result<(GetCandlesRequest, u32)> {
        let symbol_id =
            self.resolve_symbol_id(opts.symbol.as_deref(), opts.symbol_id, "get_candles")?;
        let timeframe = candle_timeframe(opts)?;
        let volume_scale = self.require_market_data_volume_scale(symbol_id, "get_candles")?;
        if opts.include_reference
            && self
                .ctx
                .catalogs
                .reference_price_scale_for_symbol_id(symbol_id)
                .is_none()
        {
            return Err(Error::validation(format!(
                "candle reference prices require reference_price_scale for symbol_id {symbol_id}"
            )));
        }
        let req = GetCandlesRequest {
            symbol_id,
            timeframe: timeframe.into(),
            limit: opts.limit.unwrap_or(0),
            start_time: Self::timestamp_field(opts.start),
            end_time: Self::timestamp_field(opts.end),
            include_incomplete: opts.include_incomplete,
            include_reference: opts.include_reference,
            page_token: opts.page_token.clone().unwrap_or_default(),
            ..Default::default()
        };
        Ok((req, volume_scale))
    }

    /// One pair's live price band, by `symbol` or `symbol_id`
    /// (`marketdata.v1.MarketDataService/GetPriceBand`): its reference price
    /// and the limit prices the pair admits now. Public: no API key is needed
    /// and the request is never signed. An ID alone needs no catalogs.
    ///
    /// The band was confirmed current within the last 5 seconds, and is known
    /// until its `valid_until_ts_ns` ([`LivePriceBand::is_fresh_at`]). When none
    /// was, the read fails with a retryable [`Error::AdmissionUnavailable`],
    /// code `PRICE_BAND_STALE` or `PRICE_BAND_UNKNOWN`: read again after a
    /// second. It never means that the pair has no band, whose `state` is
    /// `off`. The band is advisory: each order is checked against the pair's
    /// own band when it arrives.
    pub async fn get_price_band(
        &self,
        symbol: Option<&str>,
        symbol_id: Option<u32>,
    ) -> Result<LivePriceBand> {
        let symbol_id = self
            .price_band_symbol_id(symbol, symbol_id, "get_price_band")
            .await?;
        let req = GetPriceBandRequest {
            symbol_id,
            ..Default::default()
        };
        let resp = unary::await_public(self.client().get_price_band(req))
            .await?
            .into_owned();
        price_band_from_response(&resp, symbol_id)
    }

    /// Subscribe to one pair's live price band, by `symbol` or `symbol_id`
    /// (requires the `realtime` feature). An ID alone needs no catalogs.
    ///
    /// A changed band arrives at once, and an unchanged one again about every
    /// 2 seconds while it stays current. When no band was confirmed within the
    /// last 5 seconds, one whose `state` is `unknown`, without prices, arrives
    /// once, then nothing until the band returns. A new subscription receives
    /// no earlier band: read [`Self::get_price_band`] for the current one. Each
    /// band replaces the one before. Between the two, keep the one with the
    /// greater `epoch`, then `update_id`, then `as_of_ts_ns`, and at equal ones
    /// the `unknown` one.
    pub async fn subscribe_price_band(
        &self,
        symbol: Option<&str>,
        symbol_id: Option<u32>,
    ) -> Result<crate::realtime::TypedSubscription<LivePriceBand>> {
        let symbol_id = self
            .price_band_symbol_id(symbol, symbol_id, "subscribe_price_band")
            .await?;
        self.ctx
            .realtime
            .subscribe_proto(
                &format!("public:spot:market:price_band:{symbol_id}:proto"),
                crate::codecs::decode::price_band_from_bytes(symbol_id),
            )
            .await
    }

    /// The pair a price band call names. Its prices need no catalog scale, so
    /// only a name waits for the catalogs.
    async fn price_band_symbol_id(
        &self,
        symbol: Option<&str>,
        symbol_id: Option<u32>,
        label: &str,
    ) -> Result<u32> {
        if symbol.is_some_and(|symbol| !symbol.is_empty()) {
            self.ctx.wait_for_catalogs().await?;
        }
        self.resolve_symbol_id(symbol, symbol_id, label)
    }

    /// Subscribe to public spot trades for a symbol (requires `realtime` feature + hydrated catalogs).
    ///
    /// Each publication batches trades; every trade arrives on its own, in
    /// execution order.
    pub async fn subscribe_trades(
        &self,
        symbol: &str,
    ) -> Result<crate::realtime::TypedSubscription<MarketTrade>> {
        // Decoded with the pair's catalog scales.
        self.ctx.wait_for_catalogs().await?;
        let symbol_id = self
            .ctx
            .catalogs
            .symbol_id_for_symbol(symbol)
            .ok_or_else(|| {
                Error::validation(format!(
                    "unknown symbol {symbol}; call hydrate_catalogs / get_spot_config first"
                ))
            })?;
        let quantity_scale = self.require_quantity_scale(symbol_id, "subscribe_trades")?;
        let channel = format!("public:spot:market:trades:{symbol_id}:proto");
        self.ctx
            .realtime
            .subscribe_proto_batch(
                &channel,
                crate::codecs::decode::market_trade_batch_from_bytes(quantity_scale),
            )
            .await
    }

    /// Subscribe to public candle updates (requires `realtime` feature + hydrated catalogs).
    pub async fn subscribe_candles(
        &self,
        symbol: &str,
        timeframe: &str,
    ) -> Result<crate::realtime::TypedSubscription<Candle>> {
        // An unknown timeframe is refused before the catalog wait or subscribing.
        let resolved = parse_timeframe(timeframe)?;
        // Decoded with the pair's catalog scales.
        self.ctx.wait_for_catalogs().await?;
        let symbol_id = self
            .ctx
            .catalogs
            .symbol_id_for_symbol(symbol)
            .ok_or_else(|| {
                Error::validation(format!(
                    "unknown symbol {symbol}; call hydrate_catalogs / get_spot_config first"
                ))
            })?;
        // Live Centrifugo channels use human labels (`1m`), not REST enum names (`MIN_1`).
        let channel_tf = crate::codecs::decode::timeframe_label(resolved);
        if channel_tf.is_empty() {
            return Err(Error::validation(format!(
                "unsupported candle interval {timeframe:?}"
            )));
        }
        let volume_scale = self.require_market_data_volume_scale(symbol_id, "subscribe_candles")?;
        let channel = format!("public:spot:market:candles:{channel_tf}:{symbol_id}:proto");
        let decode = crate::codecs::decode::candle_point_from_bytes(
            symbol_id,
            channel_tf.to_owned(),
            volume_scale,
        );
        self.ctx.realtime.subscribe_proto(&channel, decode).await
    }

    /// Channel segment for candle subscriptions after alias normalization.
    #[cfg(test)]
    pub(crate) fn candle_channel_timeframe(timeframe: &str) -> Result<&'static str> {
        let resolved = parse_timeframe(timeframe)?;
        let label = crate::codecs::decode::timeframe_label(resolved);
        if label.is_empty() {
            return Err(Error::validation(format!(
                "unsupported candle interval {timeframe:?}"
            )));
        }
        Ok(label)
    }
}

#[cfg(feature = "marketdata")]
/// Every accepted candle timeframe, exactly as written: a documented label
/// (`"1s"`, `"1m"`, `"3m"`, … `"1w"`, `"1mo"`) or a `Timeframe` enum name
/// (`"SEC_1"`, `"MIN_1"`, … `"MONTH_1"`). The Go and Python SDKs accept the
/// same set.
const CANDLE_TIMEFRAMES: [(&str, &str, Timeframe); 16] = [
    ("1s", "SEC_1", Timeframe::Sec1),
    ("1m", "MIN_1", Timeframe::Min1),
    ("3m", "MIN_3", Timeframe::Min3),
    ("5m", "MIN_5", Timeframe::Min5),
    ("15m", "MIN_15", Timeframe::Min15),
    ("30m", "MIN_30", Timeframe::Min30),
    ("1h", "HOUR_1", Timeframe::Hour1),
    ("2h", "HOUR_2", Timeframe::Hour2),
    ("4h", "HOUR_4", Timeframe::Hour4),
    ("6h", "HOUR_6", Timeframe::Hour6),
    ("8h", "HOUR_8", Timeframe::Hour8),
    ("12h", "HOUR_12", Timeframe::Hour12),
    ("1d", "DAY_1", Timeframe::Day1),
    ("3d", "DAY_3", Timeframe::Day3),
    ("1w", "WEEK_1", Timeframe::Week1),
    ("1mo", "MONTH_1", Timeframe::Month1),
];

#[cfg(feature = "marketdata")]
/// Reads a candle timeframe exactly as written (see [`CANDLE_TIMEFRAMES`]).
/// No other case, spelling or padding is read, so `"1M"` is never taken for
/// `"1m"` (one minute) nor for `"1mo"` (one month); anything else is a
/// validation error.
fn parse_timeframe(interval: &str) -> Result<Timeframe> {
    CANDLE_TIMEFRAMES
        .iter()
        .find(|(label, name, _)| interval == *label || interval == *name)
        .map(|(_, _, timeframe)| *timeframe)
        .ok_or_else(|| {
            Error::validation(format!(
                "unsupported candle interval {interval:?}; use a label such as \"1m\", \"1h\", \"1d\" or \"1mo\" (one month), or an enum name such as \"MIN_1\""
            ))
        })
}

#[cfg(feature = "marketdata")]
/// The timeframe a candles call reads: [`GetCandlesOpts::timeframe`] exactly
/// as written. An empty one is refused like any other unknown label; leaving
/// the field out through [`GetCandlesOpts::default`] asks for `"1m"`.
fn candle_timeframe(opts: &GetCandlesOpts) -> Result<Timeframe> {
    parse_timeframe(&opts.timeframe)
}

#[cfg(feature = "marketdata")]
/// The timeframe an index price candles call reads: any candle timeframe
/// [`parse_timeframe`] reads except one second, which has no index price
/// candles.
fn parse_index_price_timeframe(interval: &str) -> Result<Timeframe> {
    match parse_timeframe(interval)? {
        Timeframe::Sec1 => Err(Error::validation(format!(
            "unsupported index price candle interval {interval:?}; one second has no index price candles, use \"1m\" or longer"
        ))),
        timeframe => Ok(timeframe),
    }
}

#[cfg(feature = "marketdata")]
fn newest_candle(result: CandlesResult) -> Option<Candle> {
    result.candles.into_iter().next()
}

#[cfg(feature = "marketoverview")]
/// Fills each row's symbol and formatted base volume from the catalogs, for
/// list rows and live rows alike.
fn enrich_market_overview_rows(
    catalogs: &crate::catalogs::Manager,
    rows: &mut [MarketOverviewEntry],
) -> Result<()> {
    for market in rows {
        if market.symbol.is_empty() {
            market.symbol = catalogs.display_symbol(market.symbol_id);
        }
        // Book sizes are base quantities: give them the pair's scale and symbol.
        if let Some(scale) = catalogs.base_quantity_scale_for_symbol_id(market.symbol_id) {
            for qty in [&mut market.best_bid_qty, &mut market.best_ask_qty] {
                if let Some(raw) = qty.as_ref() {
                    *qty = Some(
                        Quantity::from_scaled(
                            raw.as_scaled(),
                            Some(scale),
                            raw.domain(),
                            Some(market.symbol.clone()).filter(|symbol| !symbol.is_empty()),
                            Some(market.symbol_id),
                        )
                        .map_err(|e| {
                            Error::validation(format!("market overview book size invalid: {e}"))
                        })?,
                    );
                }
            }
        }
        if let (Some(raw), Some(scale)) = (
            market.volume_24h_base_scaled.as_deref(),
            catalogs.market_data_volume_scale_for_symbol_id(market.symbol_id),
        ) && let Ok(value) = raw.parse::<i64>()
        {
            market.volume_24h_base = Some(
                crate::codecs::scalars::format_qty_scaled(value, scale).map_err(|e| {
                    Error::validation(format!("market overview base volume scale invalid: {e}"))
                })?,
            );
        }
    }
    Ok(())
}

#[cfg(feature = "marketoverview")]
/// Decodes a live overview batch and enriches its rows like list rows.
fn enriched_market_overview_batch(
    catalogs: &crate::catalogs::Manager,
    payload: &[u8],
) -> Result<MarketOverviewList> {
    let mut batch = crate::codecs::decode::market_overview_batch_from_bytes(payload)?;
    enrich_market_overview_rows(catalogs, &mut batch.markets)?;
    Ok(batch)
}

#[cfg(feature = "marketoverview")]
fn market_order_by(order_by: crate::models::MarketOverviewOrderBy) -> MarketOrderBy {
    use crate::models::MarketOverviewOrderBy as By;
    match order_by {
        By::Change24hBps => MarketOrderBy::ORDER_BY_CHANGE_24H_BPS,
        By::Volume24hUsd => MarketOrderBy::ORDER_BY_VOLUME_24H_USD,
        By::LastPrice => MarketOrderBy::ORDER_BY_LAST_PRICE,
        By::DateAdded => MarketOrderBy::ORDER_BY_DATE_ADDED,
    }
}

#[cfg(feature = "marketoverview")]
fn sort_direction(sort: crate::models::MarketOverviewSort) -> SortDirection {
    match sort {
        crate::models::MarketOverviewSort::Asc => SortDirection::SORT_ASC,
        crate::models::MarketOverviewSort::Desc => SortDirection::SORT_DESC,
    }
}

#[cfg(feature = "marketoverview")]
fn sparkline_interval(
    interval: crate::models::MarketOverviewSparklineInterval,
) -> SparklineInterval {
    use crate::models::MarketOverviewSparklineInterval as Interval;
    match interval {
        Interval::OneHour => SparklineInterval::SPARKLINE_1H,
        Interval::TwentyFourHours => SparklineInterval::SPARKLINE_24H,
        Interval::OneWeek => SparklineInterval::SPARKLINE_1W,
        Interval::OneMonth => SparklineInterval::SPARKLINE_1M,
    }
}

#[cfg(feature = "marketoverview")]
type OverviewRows =
    std::sync::Arc<std::sync::Mutex<std::collections::HashMap<u32, MarketOverviewEntry>>>;
#[cfg(feature = "marketoverview")]
type OverviewBatchesFn = std::sync::Arc<dyn Fn(Vec<MarketOverviewList>) + Send + Sync>;

#[cfg(feature = "marketoverview")]
/// The callbacks a managed market overview gives its snapshot coordinator.
struct OverviewCallbacks {
    apply_snapshot:
        std::sync::Arc<dyn Fn(MarketOverviewList, Vec<MarketOverviewList>) + Send + Sync>,
    apply_drained: OverviewBatchesFn,
    apply_live: OverviewBatchesFn,
}

#[cfg(feature = "marketoverview")]
/// Builds the callbacks that merge a managed market overview into `rows`,
/// calling `emit` after each merge. The snapshot replaces the set. The
/// publications buffered while it loaded, the ones the coordinator drains
/// while it is applied and the ones it dispatches live are merged by version
/// (see [`overview_row_is_stale`]).
fn overview_stream_callbacks(
    rows: OverviewRows,
    symbol_ids: std::collections::HashSet<u32>,
    emit: std::sync::Arc<dyn Fn() + Send + Sync>,
) -> OverviewCallbacks {
    let symbol_ids = std::sync::Arc::new(symbol_ids);
    let merge = || -> OverviewBatchesFn {
        let rows = rows.clone();
        let symbol_ids = symbol_ids.clone();
        let emit = emit.clone();
        std::sync::Arc::new(move |batches: Vec<MarketOverviewList>| {
            {
                let mut map = crate::realtime::lock_unpoisoned(&rows);
                for batch in batches {
                    merge_overview_rows(&mut map, &symbol_ids, batch.markets);
                }
            }
            emit();
        })
    };
    let apply_drained = merge();
    let apply_live = merge();
    let apply_snapshot = {
        let rows = rows.clone();
        let symbol_ids = symbol_ids.clone();
        let emit = emit.clone();
        std::sync::Arc::new(
            move |snapshot: MarketOverviewList, buffered: Vec<MarketOverviewList>| {
                {
                    let mut map = crate::realtime::lock_unpoisoned(&rows);
                    map.clear();
                    merge_overview_rows(&mut map, &symbol_ids, snapshot.markets);
                    for batch in buffered {
                        merge_overview_rows(&mut map, &symbol_ids, batch.markets);
                    }
                }
                emit();
            },
        )
    };
    OverviewCallbacks {
        apply_snapshot,
        apply_drained,
        apply_live,
    }
}

#[cfg(feature = "marketoverview")]
/// Merges `rows` into a managed market overview's set, keeping only the
/// markets in `symbol_ids` (all when empty). A row that predates the row it
/// would replace does not replace it (see [`overview_row_is_stale`]).
fn merge_overview_rows(
    map: &mut std::collections::HashMap<u32, MarketOverviewEntry>,
    symbol_ids: &std::collections::HashSet<u32>,
    rows: Vec<MarketOverviewEntry>,
) {
    for mut row in rows {
        if !symbol_ids.is_empty() && !symbol_ids.contains(&row.symbol_id) {
            continue;
        }
        if map
            .get(&row.symbol_id)
            .is_some_and(|previous| overview_row_is_stale(&row, previous))
        {
            continue;
        }
        // Live publications carry no sparklines: keep the snapshot's.
        if row.sparklines.is_empty()
            && let Some(previous) = map.get(&row.symbol_id)
        {
            row.sparklines = previous.sparklines.clone();
        }
        map.insert(row.symbol_id, row);
    }
}

#[cfg(feature = "marketoverview")]
/// Whether a buffered, drained or live row predates the held row it would
/// replace. Every change to a row gives it a strictly greater version, so it
/// replaces the held row only with a greater version: an equal one is the
/// same row sent again, an older one arrived out of order. A held row without
/// a version (0) takes the incoming row.
fn overview_row_is_stale(row: &MarketOverviewEntry, held: &MarketOverviewEntry) -> bool {
    held.version != 0 && row.version <= held.version
}

#[cfg(feature = "marketoverview")]
/// Refuse a blank entry of a market name filter: it would resolve to no
/// market, and an empty filter reads as every market. It needs no catalogs.
fn check_blank_symbols(op: &str, symbols: Option<&[String]>) -> Result<()> {
    if let Some(i) = symbols
        .unwrap_or_default()
        .iter()
        .position(|s| s.trim().is_empty())
    {
        return Err(Error::validation(format!(
            "{op} symbols[{i}] must not be blank; leave symbols empty to match every market"
        )));
    }
    Ok(())
}

#[cfg(feature = "marketoverview")]
#[cfg_attr(docsrs, doc(cfg(feature = "marketoverview")))]
/// Options for [`MarketOverviewService::list`].
///
/// `symbols` and the range filters (`last_price`, `change_24h`,
/// `volume_24h`) combine: a market is listed only when it matches every
/// filter given. Filters apply before sorting and paging.
#[derive(Debug, Clone, Default)]
pub struct ListMarketOverviewOptions {
    /// Markets by name; `None` or empty selects every market. A blank entry
    /// is refused before sending, never read as every market.
    pub symbols: Option<Vec<String>>,
    pub limit: Option<u32>,
    /// Opaque token from the previous page. It is bound to the symbols, range
    /// filters, `order_by` and `sort` it was returned for: reuse the same
    /// ones, or the server refuses it.
    pub page_token: Option<String>,
    pub include_sparklines: bool,
    /// Sort key; `None` sends none, and the server sorts by descending 24h
    /// USD volume.
    pub order_by: Option<crate::models::MarketOverviewOrderBy>,
    /// Sort direction; `None` sends none, for the server's default.
    pub sort: Option<crate::models::MarketOverviewSort>,
    /// The sparklines `include_sparklines` returns; empty asks for the
    /// server's default, the 24h one.
    pub sparkline_intervals: Vec<crate::models::MarketOverviewSparklineInterval>,
    /// Only markets whose last price is within these inclusive bounds, in
    /// price ticks; `None` sends no range. With a bound set, a market with
    /// no trade yet never matches.
    pub last_price: Option<crate::models::MarketOverviewPriceTicksRange>,
    /// Only markets whose signed 24h change is within these inclusive
    /// bounds, in basis points; `None` sends no range. With a bound set, a
    /// market whose 24h open is unknown never matches. Sorting by
    /// `change_24h_bps` still uses the absolute change.
    pub change_24h: Option<crate::models::MarketOverviewBpsRange>,
    /// Only markets whose 24h USD volume is within these inclusive bounds,
    /// in USD scaled by 10^6; `None` sends no range. With a bound set, a
    /// market without a USD volume never matches.
    pub volume_24h: Option<crate::models::MarketOverviewUsdVolumeRange>,
}

#[cfg(feature = "marketoverview")]
impl From<Option<u32>> for ListMarketOverviewOptions {
    fn from(limit: Option<u32>) -> Self {
        Self {
            limit,
            ..Default::default()
        }
    }
}

#[cfg(feature = "marketoverview")]
#[cfg_attr(docsrs, doc(cfg(feature = "marketoverview")))]
/// Options for managed market-overview subscriptions.
#[derive(Debug, Clone, Default)]
pub struct MarketOverviewCreateSubscriptionOptions {
    /// Markets by name; `None` or empty selects every market. A blank entry
    /// is refused before sending, never read as every market.
    pub symbols: Option<Vec<String>>,
    pub limit: Option<u32>,
    pub include_sparklines: bool,
}

#[cfg(feature = "marketoverview")]
#[cfg_attr(docsrs, doc(cfg(feature = "marketoverview")))]
#[derive(Clone)]
pub struct MarketOverviewService {
    ctx: ServiceContext,
}

#[cfg(feature = "marketoverview")]
impl MarketOverviewService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    pub async fn list(
        &self,
        opts: impl Into<ListMarketOverviewOptions>,
    ) -> Result<MarketOverviewList> {
        let opts = opts.into();
        check_blank_symbols("market_overview.list", opts.symbols.as_deref())?;
        check_limit(
            "market_overview.list",
            opts.limit.unwrap_or_default(),
            MARKET_OVERVIEW_LIMIT_MAX,
        )?;
        self.ctx.wait_for_catalogs().await?;
        let req = ListMarketOverviewRequest {
            symbol_id: self
                .ctx
                .catalogs
                .resolve_symbol_ids(opts.symbols.as_deref())?,
            // Proto u32: 0 means omit / server default (typically 50).
            limit: opts.limit.unwrap_or_default(),
            page_token: opts.page_token.unwrap_or_default(),
            include_sparklines: opts.include_sparklines,
            order_by: opts
                .order_by
                .map_or(MarketOrderBy::MARKET_ORDER_BY_UNSPECIFIED, market_order_by)
                .into(),
            sort: opts
                .sort
                .map_or(SortDirection::SORT_DIRECTION_UNSPECIFIED, sort_direction)
                .into(),
            sparkline_intervals: opts
                .sparkline_intervals
                .iter()
                .map(|interval| sparkline_interval(*interval).into())
                .collect(),
            last_price: opts
                .last_price
                .map(|range| PriceTicksRange {
                    min_ticks: range.min_ticks,
                    max_ticks: range.max_ticks,
                    ..Default::default()
                })
                .into(),
            change_24h: opts
                .change_24h
                .map(|range| BpsRange {
                    min_bps: range.min_bps,
                    max_bps: range.max_bps,
                    ..Default::default()
                })
                .into(),
            volume_24h: opts
                .volume_24h
                .map(|range| UsdVolumeRange {
                    min_usd_scaled: range.min_usd_scaled,
                    max_usd_scaled: range.max_usd_scaled,
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        };
        let client = MarketOverviewServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = unary::await_public(client.list_market_overview(req))
            .await?
            .into_owned();
        let mut list = market_overview_list_from_proto(&resp)?;
        enrich_market_overview_rows(&self.ctx.catalogs, &mut list.markets)?;
        Ok(list)
    }

    /// Trailing 24-hour USD volume samples for configured spot pairs.
    ///
    /// Select pairs by name (`symbols`) or by ID (`symbol_ids`), not both: an
    /// empty slice is the same as `None`, so names beside an empty ID slice
    /// are resolved, and a blank name or one the catalog does not list is
    /// refused before sending. Omit both filters to select every configured pair. Send at
    /// most 2,000 distinct positive pair IDs. Do not sum the overlapping
    /// samples.
    pub async fn get_spot_volume_history(
        &self,
        symbols: Option<&[String]>,
        symbol_ids: Option<&[u32]>,
    ) -> Result<SpotVolumeHistory> {
        const MAX_SYMBOL_IDS: usize = 2000;
        // An empty slice selects nothing: it is no selector, so the other one
        // still applies.
        check_blank_symbols("market_overview.get_spot_volume_history", symbols)?;
        let symbols = symbols.filter(|items| !items.is_empty());
        let symbol_ids = symbol_ids.filter(|items| !items.is_empty());
        if symbols.is_some() && symbol_ids.is_some() {
            return Err(Error::validation(
                "market_overview.get_spot_volume_history accepts only one of symbols or symbol_ids",
            ));
        }
        let mut resolved = Vec::new();
        let mut seen = std::collections::HashSet::new();
        if let Some(ids) = symbol_ids {
            for id in ids {
                if *id == 0 {
                    return Err(Error::validation(
                        "market_overview.get_spot_volume_history symbol_ids must be positive",
                    ));
                }
                if seen.insert(*id) {
                    resolved.push(*id);
                }
            }
        } else if let Some(symbols) = symbols {
            self.ctx.wait_for_catalogs().await?;
            for id in self.ctx.catalogs.resolve_symbol_ids(Some(symbols))? {
                if seen.insert(id) {
                    resolved.push(id);
                }
            }
        }
        if resolved.len() > MAX_SYMBOL_IDS {
            return Err(Error::validation(
                "market_overview.get_spot_volume_history accepts at most 2000 symbol_ids",
            ));
        }
        // Pairs are labelled from the catalogs.
        self.ctx.settle_catalogs().await;
        let req = GetSpotVolumeHistoryRequest {
            symbol_id: resolved,
            ..Default::default()
        };
        let client = MarketOverviewServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = unary::await_public(client.get_spot_volume_history(req))
            .await?
            .into_owned();
        let mut history = spot_volume_history_from_proto(&resp);
        for pair in &mut history.pairs {
            if pair.symbol.is_empty() {
                pair.symbol = self.ctx.catalogs.display_symbol(pair.symbol_id);
            }
        }
        Ok(history)
    }

    /// Supported fiat and stablecoin display metadata.
    ///
    /// Entries are ordered by code. Names, symbols, and fraction digits are
    /// presentation defaults; fraction digits do not specify rate precision.
    /// Configuration remains available before rates are observed.
    pub async fn get_currency_conversion_config(&self) -> Result<CurrencyConversionConfig> {
        let client = MarketOverviewServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = unary::await_public(
            client.get_currency_conversion_config(GetCurrencyConversionConfigRequest::default()),
        )
        .await?
        .into_owned();
        Ok(currency_conversion_config_from_proto(&resp))
    }

    /// Fiat units per USD and USD per stablecoin unit.
    ///
    /// Fiat `units_per_usd_e8` is currency units per 1 USD at 1e8 scale (USD
    /// identity is 100_000_000). Stablecoin `usd_per_unit_e8` is observed USD
    /// per unit at the same scale. A missing fiat snapshot or omitted
    /// stablecoin is unobserved, not zero. The request fails with unavailable
    /// (HTTP 503) before any observation exists.
    pub async fn get_currency_conversion_rates(&self) -> Result<CurrencyConversionRates> {
        let client = MarketOverviewServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = unary::await_public(
            client.get_currency_conversion_rates(GetCurrencyConversionRatesRequest::default()),
        )
        .await?
        .into_owned();
        Ok(currency_conversion_rates_from_proto(&resp))
    }

    /// Subscribe to public market overview batches.
    pub async fn subscribe(
        &self,
    ) -> Result<crate::realtime::TypedSubscription<MarketOverviewList>> {
        // Rows are labelled and scaled from the catalogs.
        self.ctx.settle_catalogs().await;
        self.ctx
            .realtime
            .subscribe_proto("public:spot:market_overview:updates:proto", {
                let catalogs = self.ctx.catalogs.clone();
                move |payload: &[u8]| enriched_market_overview_batch(&catalogs, payload)
            })
            .await
    }

    /// Snapshot-then-stream merged overview rows.
    pub async fn create_subscription(
        &self,
        opts: MarketOverviewCreateSubscriptionOptions,
    ) -> Result<crate::marketoverview::Subscription> {
        use crate::realtime::{SnapshotThenStream, SnapshotThenStreamConfig};
        use std::collections::HashMap;
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Mutex};
        use tokio::sync::mpsc;

        check_blank_symbols(
            "market_overview.create_subscription",
            opts.symbols.as_deref(),
        )?;
        // Snapshot fetch uses the list default when omitted/zero.
        let limit = opts.limit.filter(|n| *n > 0).unwrap_or(50);
        if opts
            .symbols
            .as_ref()
            .is_some_and(|symbols| !symbols.is_empty())
        {
            self.ctx.wait_for_catalogs().await?;
        }
        let symbol_ids: std::collections::HashSet<u32> = self
            .ctx
            .catalogs
            .resolve_symbol_ids(opts.symbols.as_deref())?
            .into_iter()
            .collect();
        // Keep the original display list for snapshot fetch; wire IDs are
        // resolved again in `list`.
        let symbols = (!symbol_ids.is_empty()).then_some(opts.symbols.clone().unwrap_or_default());
        let include_sparklines = opts.include_sparklines;
        let channel = "public:spot:market_overview:updates:proto".to_owned();

        let by_symbol_id: Arc<Mutex<HashMap<u32, MarketOverviewEntry>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let last_error: Arc<Mutex<Option<crate::Error>>> = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::channel::<Vec<MarketOverviewEntry>>(50);
        let tx_slot: Arc<Mutex<Option<mpsc::Sender<Vec<MarketOverviewEntry>>>>> =
            Arc::new(Mutex::new(Some(tx)));
        let stream_slot: Arc<
            Mutex<Option<SnapshotThenStream<MarketOverviewList, MarketOverviewList>>>,
        > = Arc::new(Mutex::new(None));

        let emit = {
            let by_symbol_id = by_symbol_id.clone();
            let closed = closed.clone();
            let last_error = last_error.clone();
            let tx_slot = tx_slot.clone();
            let stream_slot = stream_slot.clone();
            Arc::new(move || {
                if closed.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let rows: Vec<MarketOverviewEntry> =
                    crate::realtime::lock_unpoisoned(&by_symbol_id)
                        .values()
                        .cloned()
                        .collect();
                let Some(tx) = crate::realtime::lock_unpoisoned(&tx_slot).as_ref().cloned() else {
                    return;
                };
                if !crate::realtime::try_enqueue(
                    &tx,
                    rows,
                    &closed,
                    &last_error,
                    "market overview subscription queue full; consumer too slow",
                ) && let Some(err @ Error::QueueOverflow { .. }) =
                    crate::realtime::lock_unpoisoned(&last_error).clone()
                {
                    let _ = crate::realtime::lock_unpoisoned(&tx_slot).take();
                    if let Some(stream) = crate::realtime::lock_unpoisoned(&stream_slot).as_ref() {
                        stream.fail(err);
                    }
                }
            }) as Arc<dyn Fn() + Send + Sync>
        };

        // The channel carries every market; a filtered subscription keeps
        // only its own, in buffered and live updates alike.
        let callbacks = overview_stream_callbacks(by_symbol_id.clone(), symbol_ids, emit.clone());

        let svc = self.clone();
        let fetch_symbols = symbols.clone();
        let stream = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client: self.ctx.realtime.clone(),
            channel,
            decode: {
                let catalogs = self.ctx.catalogs.clone();
                Arc::new(move |payload: &[u8]| enriched_market_overview_batch(&catalogs, payload))
            },
            fetch_snapshot: Arc::new(move || {
                let svc = svc.clone();
                let symbols = fetch_symbols.clone();
                Box::pin(async move {
                    svc.list(ListMarketOverviewOptions {
                        symbols,
                        limit: Some(limit),
                        include_sparklines,
                        ..Default::default()
                    })
                    .await
                })
            }),
            read_publication: Arc::new(|batch: MarketOverviewList| vec![batch]),
            apply_snapshot: callbacks.apply_snapshot,
            apply_live_publications: callbacks.apply_live,
            apply_drained_publications: Some(callbacks.apply_drained),
            max_buffered: 2000,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });
        *crate::realtime::lock_unpoisoned(&stream_slot) = Some(stream.clone());

        let subscription = crate::marketoverview::Subscription::new(
            rx,
            stream.clone(),
            closed,
            last_error,
            tx_slot,
        );
        if let Err(err) = stream.start().await {
            subscription.close();
            return Err(err);
        }
        Ok(subscription)
    }
}

#[cfg(feature = "orderbook")]
#[cfg_attr(docsrs, doc(cfg(feature = "orderbook")))]
/// Options for managed orderbook subscriptions.
#[derive(Debug, Clone, Default)]
pub struct CreateSubscriptionOptions {
    pub symbol: String,
    pub symbol_id: Option<u32>,
    pub depth: Option<u32>,
    pub bucket: Option<String>,
}

#[cfg(feature = "orderbook")]
#[cfg_attr(docsrs, doc(cfg(feature = "orderbook")))]
#[derive(Clone)]
pub struct OrderbookService {
    ctx: ServiceContext,
}

#[cfg(feature = "orderbook")]
impl OrderbookService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    /// Snapshot orderbook for `symbol`, `depth` levels per side: one of the
    /// contract's depth tiers, 1, 5, 10, 20, 50, 100, 200, 500, 1000 or 5000
    /// ([`crate::codecs::decode::DEPTH_TIERS`]), sent as that tier. `None`
    /// sends no tier, and the server serves 50. Any other count, 0 included,
    /// is refused with [`Error::Validation`] before sending. The result's `depth` is the
    /// tier the server served.
    ///
    /// Order snapshots by `(book_epoch, book_seq)` with
    /// [`crate::codecs::decode::compare_snapshots`]. A snapshot is a frozen view:
    /// never apply stream updates to it, and fetch it again to refresh it. Its
    /// `ts` is the server's snapshot time, `None` when the reply has none.
    pub async fn get(&self, symbol: &str, depth: Option<u32>) -> Result<OrderbookData> {
        let tier = match depth {
            None => DepthTier::DEPTH_UNSPECIFIED,
            Some(levels) => depth_tier_for_levels(levels).ok_or_else(|| {
                Error::validation(format!(
                    "orderbook depth {levels} is no depth tier; use one of {DEPTH_TIERS:?}, or None for 50"
                ))
            })?,
        };
        let depth = orderbook_snapshot_depth(depth.unwrap_or(0));
        // Levels are decoded with the pair's catalog quantity scale.
        self.ctx.wait_for_catalogs().await?;
        let req = GetOrderBookRequest {
            symbol_id: self.ctx.catalogs.require_symbol_id(symbol)?,
            depth: tier.into(),
            ..Default::default()
        };
        let quantity_scale = self
            .ctx
            .catalogs
            .base_quantity_scale_for_symbol(symbol)
            .ok_or_else(|| {
                Error::validation(format!(
                    "orderbook get requires a catalog quantity scale for {symbol}; \
                     wait_for_catalogs or hydrate the spot catalog first"
                ))
            })?;
        let client = OrderbookServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = unary::await_public(client.get_order_book(req))
            .await?
            .into_owned();
        orderbook_from_proto(&resp, symbol, depth, quantity_scale)
    }

    /// Subscribe to the raw orderbook deltas of one published stream depth,
    /// [`crate::codecs::decode::ORDERBOOK_STREAM_DEPTHS`]; any other depth is a
    /// validation error (requires `realtime` feature).
    pub async fn subscribe_deltas(
        &self,
        symbol_id: u32,
        depth: Option<u32>,
    ) -> Result<crate::realtime::TypedSubscription<OrderBookDeltaUpdate>> {
        let stream_depth = require_published_stream_depth(depth.unwrap_or(50))?;
        let channel =
            format!("public:spot:orderbook:deltas:depth:{stream_depth}:{symbol_id}:proto");
        self.ctx
            .realtime
            .subscribe_proto(&channel, crate::codecs::decode::orderbook_delta_from_bytes)
            .await
    }

    /// Snapshot-then-stream orderbook merging (requires `realtime` feature).
    ///
    /// `depth` is any level count from 1 to the deepest published stream tier,
    /// 50 when `None`. The book rides the smallest tier covering it, snapshot
    /// included, and each view is trimmed to it; a depth no tier covers is a
    /// validation error before connecting.
    ///
    /// Each view's `ts` is the server time of the latest snapshot or delta
    /// applied to the book, `None` when that one carried none; a stale or
    /// out-of-sequence delta, which is not applied, leaves it unchanged.
    pub async fn create_subscription(
        &self,
        opts: CreateSubscriptionOptions,
    ) -> Result<crate::orderbook::Subscription> {
        use crate::orderbook::{build_orderbook_data, parse_bucket_ticks};
        use crate::realtime::{SnapshotThenStream, SnapshotThenStreamConfig};
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Mutex};
        use tokio::sync::mpsc;

        let mut symbol = opts.symbol;
        let depth = opts.depth.unwrap_or(50);
        let stream_depth = orderbook_stream_tier(depth)?;
        let bucket_ticks = Arc::new(Mutex::new(parse_bucket_ticks(
            opts.bucket.as_deref().unwrap_or(""),
        )?));
        let mut resolved_symbol_id = opts.symbol_id;
        if self.ctx.hydrate_catalogs_enabled {
            // Levels are decoded with the pair's catalog quantity scale.
            self.ctx.wait_for_catalogs().await?;
            if resolved_symbol_id.is_none() {
                resolved_symbol_id = Some(self.ctx.catalogs.require_symbol_id(&symbol)?);
            }
        }
        let resolved_symbol_id =
            resolved_symbol_id.or_else(|| self.ctx.catalogs.symbol_id_for_symbol(&symbol));
        let Some(symbol_id) = resolved_symbol_id.filter(|id| *id != 0) else {
            return Err(Error::validation(format!(
                "symbol_id is required for orderbook subscriptions ({symbol:?})"
            )));
        };
        if let Some(catalog_id) = self.ctx.catalogs.symbol_id_for_symbol(&symbol)
            && catalog_id != symbol_id
        {
            return Err(Error::validation(format!(
                "orderbook symbol {symbol:?} does not match symbol_id {symbol_id}"
            )));
        }
        if opts.symbol_id.is_some() {
            self.ctx.catalogs.require_symbol_matches_id(
                Some(&symbol),
                symbol_id,
                "orderbook subscription",
            )?;
        }
        if symbol.trim().is_empty() {
            // Selected by symbol_id alone: the catalog names the pair, whose
            // quantity scale decodes the levels.
            symbol = self
                .ctx
                .catalogs
                .symbol_for_symbol_id(symbol_id)
                .ok_or_else(|| {
                    Error::validation(format!(
                        "orderbook subscription for symbol_id {symbol_id} needs that pair in \
                         the spot catalog; wait_for_catalogs or hydrate the spot catalog first"
                    ))
                })?;
        }
        let channel =
            format!("public:spot:orderbook:deltas:depth:{stream_depth}:{symbol_id}:proto");
        let quantity_scale = self
            .ctx
            .catalogs
            .base_quantity_scale_for_symbol(&symbol)
            .ok_or_else(|| {
                Error::validation(format!(
                    "orderbook subscription requires a catalog quantity scale for {symbol}; \
                     wait_for_catalogs or hydrate the spot catalog first"
                ))
            })?;

        let state = Arc::new(Mutex::new(BookState::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let last_error: Arc<Mutex<Option<crate::Error>>> = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::channel::<OrderbookData>(200);
        // Dropping this slot closes the consumer channel so recv() cannot hang
        // forever after close/error.
        let tx_slot: Arc<Mutex<Option<mpsc::Sender<OrderbookData>>>> =
            Arc::new(Mutex::new(Some(tx)));
        // Filled after stream construction so synchronous emit callbacks can
        // terminate the underlying socket on local queue overflow.
        let stream_slot: Arc<
            Mutex<Option<SnapshotThenStream<OrderbookData, OrderBookDeltaUpdate>>>,
        > = Arc::new(Mutex::new(None));

        let emit = {
            let state = state.clone();
            let bucket_ticks = bucket_ticks.clone();
            let closed = closed.clone();
            let last_error = last_error.clone();
            let tx_slot = tx_slot.clone();
            let stream_slot = stream_slot.clone();
            let symbol = symbol.clone();
            Arc::new(move || {
                if closed.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let (bids, asks, book_seq, available, ts) = {
                    let mut s = crate::realtime::lock_unpoisoned(&state);
                    // A book that missed an update is not current until the
                    // next reset, whatever its snapshot said.
                    let available = s.available && !s.awaiting_reset;
                    s.last_view_unavailable = !available;
                    (s.bids.clone(), s.asks.clone(), s.book_seq, available, s.ts)
                };
                let ticks = *crate::realtime::lock_unpoisoned(&bucket_ticks);
                let data = match build_orderbook_data(
                    &symbol,
                    depth,
                    book_seq,
                    &bids,
                    &asks,
                    ticks,
                    quantity_scale,
                    available,
                ) {
                    Ok(data) => OrderbookData { ts, ..data },
                    Err(err) => {
                        closed.store(true, std::sync::atomic::Ordering::SeqCst);
                        *crate::realtime::lock_unpoisoned(&last_error) = Some(err.clone());
                        let _ = crate::realtime::lock_unpoisoned(&tx_slot).take();
                        if let Some(stream) =
                            crate::realtime::lock_unpoisoned(&stream_slot).as_ref()
                        {
                            stream.fail(err);
                        }
                        return;
                    }
                };
                let Some(tx) = crate::realtime::lock_unpoisoned(&tx_slot).as_ref().cloned() else {
                    return;
                };
                if !crate::realtime::try_enqueue(
                    &tx,
                    data,
                    &closed,
                    &last_error,
                    "orderbook subscription queue full; consumer too slow",
                ) && let Some(err @ Error::QueueOverflow { .. }) =
                    crate::realtime::lock_unpoisoned(&last_error).clone()
                {
                    let _ = crate::realtime::lock_unpoisoned(&tx_slot).take();
                    if let Some(stream) = crate::realtime::lock_unpoisoned(&stream_slot).as_ref() {
                        stream.fail(err);
                    }
                }
            }) as Arc<dyn Fn() + Send + Sync>
        };

        // Applies one delta to the book without emitting a view, and reports
        // whether the view changed. An update that does not continue the book
        // (a sequence gap, or a malformed update) leaves it out of sync: the
        // next view reports it unavailable and later updates are ignored until
        // a reset, the full view the publisher sends about every 30 seconds
        // and after a gap, or a new snapshot replaces it. A snapshot fetched
        // now would not line up with the stream either, so none is requested.
        // A live reset replaces the book and ends the wait whatever its
        // sequence; one `buffered` behind a snapshot may predate it, and
        // applies only when it advances the sequence, until one buffered
        // update has moved the book past the snapshot.
        let apply_one = {
            let state = state.clone();
            Arc::new(move |delta: OrderBookDeltaUpdate, buffered: bool| {
                crate::realtime::lock_unpoisoned(&state).apply_update(&delta, buffered)
            }) as Arc<dyn Fn(OrderBookDeltaUpdate, bool) -> bool + Send + Sync>
        };
        // A live delta is one book state: one view. A drained one may predate
        // the snapshot just applied, as a buffered one may.
        let handle_delta = {
            let apply_one = apply_one.clone();
            let emit = emit.clone();
            Arc::new(move |delta: OrderBookDeltaUpdate, buffered: bool| {
                let applied = apply_one(delta, buffered);
                if applied {
                    emit();
                }
                applied
            }) as Arc<dyn Fn(OrderBookDeltaUpdate, bool) -> bool + Send + Sync>
        };

        // An unavailable book's levels are unknown, not empty: ask again later,
        // with a paced delay, until it is available or the stream stops.
        let recheck_unavailable_snapshot = {
            let state = state.clone();
            let stream_slot = stream_slot.clone();
            Arc::new(move |available: bool| {
                let mut s = crate::realtime::lock_unpoisoned(&state);
                if available {
                    // A pending request for the older unavailable snapshot is obsolete.
                    s.recheck_delay = UNAVAILABLE_SNAPSHOT_INITIAL_DELAY;
                    s.recheck_pending = false;
                    s.recheck_generation = s.recheck_generation.wrapping_add(1);
                    return;
                }
                if s.recheck_pending {
                    return;
                }
                let Some(stream) = crate::realtime::lock_unpoisoned(&stream_slot)
                    .as_ref()
                    .cloned()
                else {
                    return;
                };
                s.recheck_pending = true;
                let delay = s.recheck_delay;
                s.recheck_delay = delay.saturating_mul(2).min(UNAVAILABLE_SNAPSHOT_MAX_DELAY);
                let generation = s.recheck_generation;
                drop(s);
                let state = state.clone();
                stream.request_refresh_after(delay, move || {
                    let mut s = crate::realtime::lock_unpoisoned(&state);
                    if s.recheck_generation != generation {
                        return false;
                    }
                    s.recheck_pending = false;
                    true
                });
            }) as Arc<dyn Fn(bool) + Send + Sync>
        };

        let publications = crate::orderbook::PublicationClock::new();
        let svc = self.clone();
        let fetch_symbol = symbol.clone();
        let stream = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client: self.ctx.realtime.clone(),
            channel,
            decode: Arc::new(crate::codecs::decode::orderbook_delta_from_bytes),
            fetch_snapshot: Arc::new(move || {
                let svc = svc.clone();
                let symbol = fetch_symbol.clone();
                // At the tier, not the requested depth: deltas diff the tier's whole
                // view, and a level promoted into a trimmed view must already be known.
                Box::pin(async move { svc.get(&symbol, Some(stream_depth)).await })
            }),
            read_publication: {
                let publications = publications.clone();
                Arc::new(move |delta: OrderBookDeltaUpdate| {
                    publications.note();
                    vec![delta]
                })
            },
            apply_snapshot: {
                let state = state.clone();
                let apply_one = apply_one.clone();
                let emit = emit.clone();
                let stream_slot = stream_slot.clone();
                let last_error = last_error.clone();
                let recheck_unavailable_snapshot = recheck_unavailable_snapshot.clone();
                Arc::new(
                    move |snapshot: OrderbookData, buffered: Vec<OrderBookDeltaUpdate>| {
                        let parsed_seq = match snapshot.book_seq.parse::<u64>() {
                            Ok(seq) => seq,
                            Err(_) => {
                                // Fail toward refresh — never treat garbage as seq 0 silently.
                                *crate::realtime::lock_unpoisoned(&last_error) =
                                    Some(Error::realtime(
                                        "orderbook snapshot book_seq is not a valid u64".to_owned(),
                                    ));
                                if let Some(stream) =
                                    crate::realtime::lock_unpoisoned(&stream_slot).as_ref()
                                {
                                    stream.request_refresh();
                                }
                                return;
                            }
                        };
                        // A repeated unavailable answer adds no view.
                        let (taken, repeated) = {
                            let mut s = crate::realtime::lock_unpoisoned(&state);
                            let repeated = !snapshot.available
                                && s.last_view_unavailable
                                && buffered.is_empty();
                            (s.take_snapshot(&snapshot, parsed_seq), repeated)
                        };
                        if !taken {
                            // Older than the book already shown, such as a
                            // lagging read after a reconnect or one of an
                            // older epoch: keep the book,
                            // and continue it from the updates buffered
                            // meanwhile. One that no longer lines up waits for
                            // the next reset.
                            let mut changed = false;
                            for delta in buffered {
                                changed |= apply_one(delta, true);
                            }
                            if changed {
                                emit();
                            }
                            let available = crate::realtime::lock_unpoisoned(&state).available;
                            recheck_unavailable_snapshot(available);
                            return;
                        }
                        // The snapshot and the deltas buffered behind it are one
                        // book state, so they yield one view: a view per delta
                        // would queue stale copies of it. A buffered update that
                        // does not continue the snapshot leaves that view
                        // unavailable until a reset, which may be buffered too.
                        for delta in buffered {
                            apply_one(delta, true);
                        }
                        if !repeated {
                            emit();
                        }
                        recheck_unavailable_snapshot(snapshot.available);
                    },
                )
            },
            apply_live_publications: {
                let handle_delta = handle_delta.clone();
                Arc::new(move |deltas: Vec<OrderBookDeltaUpdate>| {
                    for delta in deltas {
                        handle_delta(delta, false);
                    }
                })
            },
            apply_drained_publications: Some({
                let handle_delta = handle_delta.clone();
                Arc::new(move |deltas: Vec<OrderBookDeltaUpdate>| {
                    for delta in deltas {
                        handle_delta(delta, true);
                    }
                })
            }),
            max_buffered: 200,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });
        *crate::realtime::lock_unpoisoned(&stream_slot) = Some(stream.clone());

        let subscription = crate::orderbook::Subscription::new(
            rx,
            stream.clone(),
            closed,
            bucket_ticks,
            emit,
            last_error,
            tx_slot,
        )
        .with_publication_clock(publications);
        if let Err(err) = stream.start().await {
            subscription.close();
            return Err(err);
        }
        Ok(subscription)
    }
}

#[cfg(feature = "orderbook")]
struct BookState {
    bids: crate::orderbook::BookSide,
    asks: crate::orderbook::BookSide,
    book_seq: u64,
    /// Whether the last snapshot was current; see
    /// [`OrderbookData::available`].
    available: bool,
    /// The server time of the latest snapshot or update applied to the book,
    /// `None` when that one carried none; see [`OrderbookData::ts`].
    ts: Option<std::time::SystemTime>,
    /// An update did not continue the book: it is out of sync until the next
    /// reset or snapshot.
    awaiting_reset: bool,
    /// `(book_epoch, book_seq)` of the book last shown available, `None`
    /// before the first available snapshot. A snapshot of an older epoch, or
    /// behind it in the same epoch, is older than the book; a newer epoch is
    /// newer whatever its sequence. Updates carry no epoch: a reset that
    /// restarts the sequence keeps it.
    applied_position: Option<(u64, u64)>,
    /// An update buffered or drained behind the last snapshot has moved the
    /// book past it: what follows that update in the stream is newer than
    /// the snapshot, so it takes the live rule.
    past_snapshot: bool,
    /// Whether the last view emitted reported the book unavailable.
    last_view_unavailable: bool,
    /// A request for an unavailable snapshot is scheduled.
    recheck_pending: bool,
    /// Delay before the next request for an unavailable snapshot.
    recheck_delay: std::time::Duration,
    /// Invalidates a scheduled request once a newer snapshot is available.
    recheck_generation: u64,
}

#[cfg(feature = "orderbook")]
impl BookState {
    fn new() -> Self {
        Self {
            bids: crate::orderbook::BookSide::new(),
            asks: crate::orderbook::BookSide::new(),
            book_seq: 0,
            available: false,
            ts: None,
            awaiting_reset: false,
            applied_position: None,
            past_snapshot: false,
            last_view_unavailable: false,
            recheck_pending: false,
            recheck_delay: UNAVAILABLE_SNAPSHOT_INITIAL_DELAY,
            recheck_generation: 0,
        }
    }

    /// Applies one update to the book without a view, and reports whether
    /// the view changed. An update that does not continue the book leaves it
    /// out of sync until a reset or a new snapshot. A live reset replaces the
    /// book and ends the wait whatever its sequence; one `buffered` behind a
    /// snapshot may predate it, and applies only when it advances the
    /// sequence, until one buffered update has moved the book past the
    /// snapshot.
    fn apply_update(&mut self, delta: &OrderBookDeltaUpdate, buffered: bool) -> bool {
        if self.awaiting_reset && !delta.reset {
            return false;
        }
        // Once one buffered update moved the book past the snapshot,
        // the rest follow it in the stream: a reset among them
        // replaces the book.
        let buffered = buffered && !self.past_snapshot;
        let BookState {
            bids,
            asks,
            book_seq,
            ..
        } = self;
        let (new_seq, out_of_sync) = if buffered {
            crate::orderbook::apply_buffered_delta(bids, asks, *book_seq, delta)
        } else {
            crate::orderbook::apply_delta(bids, asks, *book_seq, delta)
        };
        let applied = !out_of_sync && (new_seq != *book_seq || (delta.reset && !buffered));
        *book_seq = new_seq;
        if applied && buffered {
            self.past_snapshot = true;
        }
        if applied {
            // Applied: the book is now this update's state, at its
            // time. A stale or out-of-sequence update is not applied
            // and leaves the book's time as it was.
            self.ts = delta.ts;
            if self.available
                && let Some((epoch, _)) = self.applied_position
            {
                self.applied_position = Some((epoch, new_seq));
            }
        }
        if out_of_sync {
            // The first gap of an episode changes the view: it is no
            // longer current.
            let first = !self.awaiting_reset;
            self.awaiting_reset = true;
            return first;
        }
        if delta.reset && applied {
            self.awaiting_reset = false;
        }
        true
    }

    /// Takes `snapshot`, at `seq`, as the book, unless it is older than the
    /// book already shown available: of an older epoch whatever its sequence,
    /// or behind it in the same epoch, such as a lagging read after a
    /// reconnect. Returns whether it was taken; a discarded one leaves the
    /// book as it was, to continue from the updates buffered behind it.
    fn take_snapshot(&mut self, snapshot: &OrderbookData, seq: u64) -> bool {
        self.past_snapshot = false;
        let epoch = snapshot.book_epoch.parse::<u64>().ok();
        if snapshot.available
            && matches!(
                (epoch, self.applied_position),
                (Some(epoch), Some(applied)) if (epoch, seq) < applied
            )
        {
            return false;
        }
        if snapshot.available
            && let Some(epoch) = epoch
        {
            self.applied_position = Some((epoch, seq));
        }
        self.bids = crate::orderbook::levels_from_orderbook_side(&snapshot.bids);
        self.asks = crate::orderbook::levels_from_orderbook_side(&snapshot.asks);
        self.book_seq = seq;
        self.available = snapshot.available;
        self.ts = snapshot.ts;
        self.awaiting_reset = false;
        true
    }
}

#[cfg(feature = "orderbook")]
/// A snapshot that came back unavailable is requested again after these delays:
/// the first delay doubles up to the limit, for as long as the stream runs.
const UNAVAILABLE_SNAPSHOT_INITIAL_DELAY: std::time::Duration = std::time::Duration::from_secs(1);
#[cfg(feature = "orderbook")]
const UNAVAILABLE_SNAPSHOT_MAX_DELAY: std::time::Duration = std::time::Duration::from_secs(8);

#[cfg(all(test, feature = "orderbook"))]
mod book_state_tests {
    //! The managed book's state as the coordinator drives it: `take_snapshot`,
    //! then `apply_update(_, true)` for each update buffered while the
    //! snapshot was read (`apply_snapshot`), and for each one drained while it
    //! was applied (`apply_drained_publications`); live ones take `false`.
    use super::BookState;
    use crate::models::{OrderBookDeltaUpdate, OrderbookData, PriceQtyPair};
    use crate::orderbook::{BookSide, build_orderbook_data};

    const PRICE: i64 = 100;

    fn snapshot(epoch: u64, seq: u64, qty: i64) -> OrderbookData {
        let bids = BookSide::from([(PRICE, qty)]);
        OrderbookData {
            book_epoch: epoch.to_string(),
            ..build_orderbook_data("BTC-USDT", 10, seq, &bids, &BookSide::new(), 0, 8, true)
                .unwrap()
        }
    }

    fn update(start: u64, end: u64, qty: i64, reset: bool) -> OrderBookDeltaUpdate {
        OrderBookDeltaUpdate {
            symbol_id: 1,
            book_seq_start: start,
            book_seq_end: end,
            reset,
            bids: vec![PriceQtyPair {
                price_ticks: PRICE,
                qty_scaled: qty,
            }],
            asks: Vec::new(),
            ts: None,
        }
    }

    /// `(book_seq, best bid quantity, awaiting a reset)`.
    fn book(state: &BookState) -> (u64, Option<i64>, bool) {
        (
            state.book_seq,
            state.bids.get(&PRICE).copied(),
            state.awaiting_reset,
        )
    }

    fn at_snapshot() -> BookState {
        let mut state = BookState::new();
        assert!(state.take_snapshot(&snapshot(7, 5, 1), 5));
        state
    }

    #[test]
    fn a_buffered_reset_at_or_below_the_snapshot_is_dropped() {
        for end in [3, 5] {
            let mut state = at_snapshot();
            state.apply_update(&update(0, end, 9, true), true);
            assert_eq!(book(&state), (5, Some(1), false), "reset ending at {end}");
        }
    }

    #[test]
    fn a_drained_reset_at_or_below_the_snapshot_is_dropped() {
        for end in [3, 5] {
            let mut state = at_snapshot();
            // Nothing was buffered; the reset is drained after the snapshot.
            state.apply_update(&update(0, end, 9, true), true);
            state.apply_update(&update(5, 6, 6, false), true);
            assert_eq!(book(&state), (6, Some(6), false), "reset ending at {end}");
        }
    }

    #[test]
    fn a_drained_reset_after_a_buffered_one_past_the_snapshot_replaces_the_book() {
        let mut state = at_snapshot();
        state.apply_update(&update(0, 150, 150, true), true);
        state.apply_update(&update(0, 150, 7, true), true);
        assert_eq!(book(&state), (150, Some(7), false));
    }

    #[test]
    fn a_live_reset_at_or_below_the_book_replaces_it() {
        for end in [3, 5] {
            let mut state = at_snapshot();
            state.apply_update(&update(0, end, 9, true), false);
            assert_eq!(book(&state), (end, Some(9), false), "reset ending at {end}");
        }
    }

    #[test]
    fn a_snapshot_older_than_the_book_is_not_taken() {
        let mut state = at_snapshot();
        state.apply_update(&update(5, 6, 6, false), false);
        // Behind the book in its epoch, or of an older epoch at any sequence.
        assert!(!state.take_snapshot(&snapshot(7, 5, 2), 5));
        assert!(!state.take_snapshot(&snapshot(6, 5000, 2), 5000));
        assert_eq!(book(&state), (6, Some(6), false));
        // A newer epoch is newer at any sequence.
        assert!(state.take_snapshot(&snapshot(8, 1, 3), 1));
        assert_eq!(book(&state), (1, Some(3), false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    const SNAPSHOT_TRADE: u64 = 1_795_721_087_978_971_514;
    const OLDER_TRADE: u64 = 1_795_721_087_185_742_363;

    // Row versions. Every change to a row gives it a strictly greater version.
    // A buffered or drained row replaces the held row for its market only when
    // the held row has no version (0) or the buffered row's version is greater.
    const V_SNAPSHOT: u64 = 1_800_000_000_123_456_789;
    const V_OLDER: u64 = V_SNAPSHOT - 1_000;
    const V_NEWER: u64 = V_SNAPSHOT + 1_000;

    fn overview_row(symbol_id: u32, version: u64, change: i32) -> MarketOverviewEntry {
        crate::codecs::decode::market_overview_entry_from_proto(
            &crate::proto::marketoverview::v1::MarketOverview {
                symbol_id,
                last_trade_ts_ns: SNAPSHOT_TRADE,
                change_24h_bps: change,
                version,
                ..Default::default()
            },
        )
        .expect("row")
    }

    fn overview_batch(markets: Vec<MarketOverviewEntry>) -> MarketOverviewList {
        MarketOverviewList {
            markets,
            next_page_token: String::new(),
        }
    }

    type OverviewView = Arc<Mutex<std::collections::HashMap<u32, MarketOverviewEntry>>>;

    // The callbacks create_subscription gives the snapshot coordinator, over a
    // fresh set, and the last view they emitted.
    fn overview_test_callbacks() -> (OverviewCallbacks, OverviewView) {
        let rows: OverviewRows = Arc::default();
        let view: OverviewView = Arc::default();
        let emit = {
            let rows = rows.clone();
            let view = view.clone();
            Arc::new(move || {
                *view.lock().expect("view") = rows.lock().expect("rows").clone();
            }) as Arc<dyn Fn() + Send + Sync>
        };
        (
            overview_stream_callbacks(rows, std::collections::HashSet::new(), emit),
            view,
        )
    }

    fn overview_row_with_stats(version: u64, open_1h: i64, count: u64) -> MarketOverviewEntry {
        use crate::proto::marketoverview::v1::{MarketOverview, RollingWindowStats};
        crate::codecs::decode::market_overview_entry_from_proto(&MarketOverview {
            symbol_id: 1,
            last_trade_ts_ns: SNAPSHOT_TRADE,
            version,
            open_24h_ticks: 5,
            trade_count_24h: count,
            stats_1h: RollingWindowStats {
                open_ticks: open_1h,
                high_ticks: open_1h + 2,
                low_ticks: open_1h - 1,
                change_bps: 7,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .expect("row")
    }

    // The rolling and 24h stats travel with their row through the merge: a
    // buffered row's stats replace the snapshot's with the row, a drained
    // row's too, and a live row's as it applies.
    #[test]
    fn overview_merge_keeps_each_rows_stats() {
        let open = |view: &OverviewView| {
            let row = view.lock().expect("view")[&1].clone();
            (
                row.stats_1h.and_then(|s| s.open).map(|p| p.as_ticks()),
                row.trade_count_24h,
            )
        };
        let (callbacks, view) = overview_test_callbacks();
        (callbacks.apply_snapshot)(
            overview_batch(vec![overview_row(1, V_SNAPSHOT, 0)]),
            vec![overview_batch(vec![overview_row_with_stats(
                V_NEWER, 100, 3,
            )])],
        );
        assert_eq!(open(&view), (Some(100), 3));
        (callbacks.apply_drained)(vec![overview_batch(vec![overview_row_with_stats(
            V_NEWER + 1,
            110,
            4,
        )])]);
        assert_eq!(open(&view), (Some(110), 4));
        (callbacks.apply_live)(vec![overview_batch(vec![overview_row_with_stats(
            V_NEWER + 2,
            120,
            5,
        )])]);
        assert_eq!(open(&view), (Some(120), 5));
        // A row without stats clears them: they are the server's current ones.
        (callbacks.apply_live)(vec![overview_batch(vec![overview_row(1, V_NEWER + 3, 0)])]);
        assert_eq!(open(&view), (None, 0));
    }

    // Rows buffered while the snapshot loaded are merged by version: an older
    // or equal one does not replace the snapshot's row, a newer one does with
    // its changes, and a market the snapshot did not have is added.
    #[test]
    fn overview_buffered_rows_are_merged_by_version() {
        let mut newer = overview_row(1, V_NEWER, 5);
        newer.volume_24h_usd_scaled = Some("250".to_owned());
        for (name, buffered, want_version, want_change) in [
            ("older", overview_row(1, V_OLDER, 3), V_SNAPSHOT, 0),
            ("equal", overview_row(1, V_SNAPSHOT, 7), V_SNAPSHOT, 0),
            ("newer", newer, V_NEWER, 5),
        ] {
            let (callbacks, view) = overview_test_callbacks();
            (callbacks.apply_snapshot)(
                overview_batch(vec![overview_row(1, V_SNAPSHOT, 0)]),
                vec![overview_batch(vec![buffered, overview_row(2, V_OLDER, 1)])],
            );
            let view = view.lock().expect("view");
            assert_eq!(view[&1].version, want_version, "{name}");
            assert_eq!(view[&1].change_24h_bps, want_change, "{name}");
            if name == "newer" {
                assert_eq!(view[&1].volume_24h_usd_scaled.as_deref(), Some("250"));
            }
            assert!(view.contains_key(&2), "{name}: buffered market 2 not added");
        }
    }

    // Publications the coordinator drains while the snapshot is being applied,
    // and the ones it dispatches live, are merged with the same rule.
    #[test]
    fn overview_drained_and_live_publications_are_merged_by_version() {
        let (callbacks, view) = overview_test_callbacks();
        (callbacks.apply_snapshot)(
            overview_batch(vec![overview_row(1, V_SNAPSHOT, 0)]),
            Vec::new(),
        );
        let row = |view: &OverviewView| view.lock().expect("view")[&1].clone();

        (callbacks.apply_drained)(vec![overview_batch(vec![overview_row(1, V_OLDER, 3)])]);
        assert_eq!(row(&view).version, V_SNAPSHOT);
        (callbacks.apply_drained)(vec![overview_batch(vec![overview_row(1, V_NEWER, 7)])]);
        assert_eq!(row(&view).change_24h_bps, 7);
        (callbacks.apply_live)(vec![overview_batch(vec![overview_row(1, V_OLDER, 9)])]);
        let live = row(&view);
        assert_eq!((live.version, live.change_24h_bps), (V_NEWER, 7));
        (callbacks.apply_live)(vec![overview_batch(vec![overview_row(1, V_NEWER + 1, 9)])]);
        let live = row(&view);
        assert_eq!((live.version, live.change_24h_bps), (V_NEWER + 1, 9));
    }

    // The version rule, with the original report's case: a buffered row with
    // the same last-trade time, a trade or none, and an older price band.

    fn versioned_row(
        trade: u64,
        change: i32,
        band_update_id: u64,
        version: u64,
    ) -> MarketOverviewEntry {
        use crate::proto::marketdata::v1::LivePriceBand;
        use crate::proto::marketoverview::v1::MarketOverview;
        crate::codecs::decode::market_overview_entry_from_proto(&MarketOverview {
            symbol_id: 1,
            last_trade_ts_ns: trade,
            change_24h_bps: change,
            price_band: LivePriceBand {
                symbol_id: 1,
                epoch: 1,
                update_id: band_update_id,
                ..Default::default()
            }
            .into(),
            version,
            ..Default::default()
        })
        .expect("row")
    }

    fn merged_row(
        snapshot: MarketOverviewEntry,
        buffered: MarketOverviewEntry,
    ) -> MarketOverviewEntry {
        let (callbacks, view) = overview_test_callbacks();
        (callbacks.apply_snapshot)(
            overview_batch(vec![snapshot]),
            vec![overview_batch(vec![buffered])],
        );
        view.lock().expect("view")[&1].clone()
    }

    fn band_update_id(row: &MarketOverviewEntry) -> Option<u64> {
        row.price_band.as_ref().map(|band| band.update_id)
    }

    #[test]
    fn overview_older_version_with_an_equal_trade_time_does_not_replace_the_snapshot_row() {
        for trade in [SNAPSHOT_TRADE, 0] {
            let got = merged_row(
                versioned_row(trade, 7, 200, V_SNAPSHOT),
                versioned_row(trade, 3, 100, V_OLDER),
            );
            assert_eq!(
                (got.version, band_update_id(&got), got.change_24h_bps),
                (V_SNAPSHOT, Some(200), 7),
                "trade {trade}"
            );
        }
    }

    #[test]
    fn overview_older_version_drained_while_the_snapshot_is_applied_does_not_replace_it() {
        let (callbacks, view) = overview_test_callbacks();
        (callbacks.apply_snapshot)(
            overview_batch(vec![versioned_row(SNAPSHOT_TRADE, 7, 200, V_SNAPSHOT)]),
            Vec::new(),
        );
        (callbacks.apply_drained)(vec![overview_batch(vec![versioned_row(
            SNAPSHOT_TRADE,
            3,
            100,
            V_OLDER,
        )])]);
        let got = view.lock().expect("view")[&1].clone();
        assert_eq!((got.version, got.change_24h_bps), (V_SNAPSHOT, 7));
    }

    #[test]
    fn overview_newer_version_replaces_the_snapshot_row() {
        let got = merged_row(
            versioned_row(SNAPSHOT_TRADE, 7, 100, V_SNAPSHOT),
            versioned_row(SNAPSHOT_TRADE, 3, 200, V_NEWER),
        );
        assert_eq!(
            (got.version, band_update_id(&got), got.change_24h_bps),
            (V_NEWER, Some(200), 3)
        );
    }

    #[test]
    fn overview_equal_version_does_not_replace_the_snapshot_row() {
        let got = merged_row(
            versioned_row(SNAPSHOT_TRADE, 7, 200, V_SNAPSHOT),
            versioned_row(SNAPSHOT_TRADE, 3, 100, V_SNAPSHOT),
        );
        assert_eq!((band_update_id(&got), got.change_24h_bps), (Some(200), 7));
    }

    #[test]
    fn overview_held_row_without_a_version_takes_the_incoming_row() {
        for incoming in [V_OLDER, 0] {
            let got = merged_row(
                versioned_row(SNAPSHOT_TRADE, 7, 200, 0),
                versioned_row(SNAPSHOT_TRADE, 3, 100, incoming),
            );
            assert_eq!(
                (got.version, got.change_24h_bps),
                (incoming, 3),
                "incoming {incoming}"
            );
        }
    }

    #[test]
    fn overview_incoming_row_without_a_version_does_not_replace_a_versioned_row() {
        let got = merged_row(
            versioned_row(SNAPSHOT_TRADE, 7, 200, V_SNAPSHOT),
            versioned_row(SNAPSHOT_TRADE, 3, 100, 0),
        );
        assert_eq!((got.version, got.change_24h_bps), (V_SNAPSHOT, 7));
    }

    #[test]
    fn overview_newer_version_with_an_older_trade_time_still_replaces_the_snapshot_row() {
        let got = merged_row(
            versioned_row(SNAPSHOT_TRADE, 7, 200, V_SNAPSHOT),
            versioned_row(OLDER_TRADE, 3, 100, V_NEWER),
        );
        assert_eq!(got.version, V_NEWER);
    }

    /// The row held after a snapshot of `held` and then `live`, one by one.
    fn live_row(held: MarketOverviewEntry, live: Vec<MarketOverviewEntry>) -> MarketOverviewEntry {
        let (callbacks, view) = overview_test_callbacks();
        (callbacks.apply_snapshot)(overview_batch(vec![held]), Vec::new());
        for row in live {
            (callbacks.apply_live)(vec![overview_batch(vec![row])]);
        }
        view.lock().expect("view")[&1].clone()
    }

    #[test]
    fn overview_an_older_live_row_after_a_newer_one_is_skipped() {
        let got = live_row(
            versioned_row(SNAPSHOT_TRADE, 7, 100, V_SNAPSHOT),
            vec![
                versioned_row(SNAPSHOT_TRADE, 5, 200, V_NEWER),
                versioned_row(SNAPSHOT_TRADE, 3, 150, V_NEWER - 1),
            ],
        );
        assert_eq!(
            (got.version, got.change_24h_bps, band_update_id(&got)),
            (V_NEWER, 5, Some(200))
        );
    }

    #[test]
    fn overview_an_equal_version_live_resend_is_skipped() {
        let got = live_row(
            versioned_row(SNAPSHOT_TRADE, 7, 200, V_SNAPSHOT),
            vec![versioned_row(SNAPSHOT_TRADE, 3, 100, V_SNAPSHOT)],
        );
        assert_eq!((got.change_24h_bps, band_update_id(&got)), (7, Some(200)));
    }

    #[test]
    fn overview_a_newer_live_row_applies() {
        let got = live_row(
            versioned_row(SNAPSHOT_TRADE, 7, 100, V_SNAPSHOT),
            vec![versioned_row(SNAPSHOT_TRADE, 3, 200, V_NEWER)],
        );
        assert_eq!(
            (got.version, got.change_24h_bps, band_update_id(&got)),
            (V_NEWER, 3, Some(200))
        );
    }

    #[test]
    fn overview_a_held_row_without_a_version_takes_any_live_row() {
        for incoming in [V_OLDER, 0] {
            let got = live_row(
                versioned_row(SNAPSHOT_TRADE, 7, 200, 0),
                vec![versioned_row(SNAPSHOT_TRADE, 3, 100, incoming)],
            );
            assert_eq!(
                (got.version, got.change_24h_bps),
                (incoming, 3),
                "incoming {incoming}"
            );
        }
    }

    #[test]
    fn overview_a_live_row_without_a_version_does_not_replace_a_versioned_row() {
        let got = live_row(
            versioned_row(SNAPSHOT_TRADE, 7, 200, V_SNAPSHOT),
            vec![versioned_row(SNAPSHOT_TRADE, 3, 100, 0)],
        );
        assert_eq!((got.version, got.change_24h_bps), (V_SNAPSHOT, 7));
    }
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn after_trade_id_cannot_be_combined_with_time_or_page_filters() {
        let client = crate::Client::new(crate::Config {
            api_url: Some("http://127.0.0.1:1".into()),
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        client
            .catalogs
            .hydrate_spot_config_json(serde_json::json!({
                "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8}]
            }))
            .unwrap();
        let base = GetTradesOpts {
            symbol: Some("BTC-USDT".into()),
            after_trade_id: Some(0),
            ..Default::default()
        };
        for opts in [
            GetTradesOpts {
                start: Some(1_700_000_000),
                ..base.clone()
            },
            GetTradesOpts {
                end: Some(1_700_000_000),
                ..base.clone()
            },
            GetTradesOpts {
                page_token: Some("next".into()),
                ..base.clone()
            },
        ] {
            let err = client.market_data.get_trades_with(opts).await.unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{err:?}");
            assert!(err.to_string().contains("after_trade_id"), "{err}");
        }
    }

    // List and live rows carry the best bid and ask sizes at the pair's base
    // quantity scale, with its symbol.
    #[test]
    fn overview_rows_size_the_top_of_book_from_the_catalogs() {
        use buffa::Message as _;
        let catalogs = crate::catalogs::Manager::new();
        catalogs
            .hydrate_spot_config_json(serde_json::json!({
                "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8}]
            }))
            .unwrap();
        let payload = crate::proto::marketoverview::v1::MarketOverviewBatch {
            markets: vec![crate::proto::marketoverview::v1::MarketOverview {
                symbol_id: 1,
                best_bid_ticks: 74_883_900_000_000,
                best_bid_qty_scaled: 6_166_686,
                best_ask_ticks: 74_921_360_000_000,
                best_ask_qty_scaled: 5_532_396,
                ..Default::default()
            }],
            ..Default::default()
        }
        .encode_to_vec();
        let batch = enriched_market_overview_batch(&catalogs, &payload).unwrap();
        let row = &batch.markets[0];
        for (qty, scaled) in [
            (&row.best_bid_qty, 6_166_686),
            (&row.best_ask_qty, 5_532_396),
        ] {
            let qty = qty.as_ref().expect("size is set");
            assert_eq!(qty.as_scaled(), scaled);
            assert_eq!(qty.scale(), Some(8));
            assert_eq!(qty.symbol(), Some("BTC-USDT"));
            assert_eq!(qty.symbol_id(), Some(1));
        }
        assert_eq!(row.symbol, "BTC-USDT");
    }

    #[test]
    fn candle_channel_accepts_every_published_timeframe() {
        for (alias, label) in [
            ("3m", "3m"),
            ("MIN_3", "3m"),
            ("2h", "2h"),
            ("HOUR_6", "6h"),
            ("8h", "8h"),
            ("DAY_3", "3d"),
        ] {
            assert_eq!(
                MarketDataService::candle_channel_timeframe(alias).unwrap(),
                label,
                "alias {alias}"
            );
        }
    }

    /// Exactly the documented labels and the enum names are accepted, the
    /// same set the Go and Python SDKs accept. Another case or spelling of a
    /// label (`"1M"` is neither one minute nor one month), an enum name in
    /// another case or without its underscore, the unspecified value, padding
    /// and side names are refused.
    #[test]
    fn candle_timeframes_accept_only_the_documented_set() {
        let accepted = [
            ("1s", Timeframe::Sec1, "1s"),
            ("SEC_1", Timeframe::Sec1, "1s"),
            ("1m", Timeframe::Min1, "1m"),
            ("MIN_1", Timeframe::Min1, "1m"),
            ("3m", Timeframe::Min3, "3m"),
            ("MIN_3", Timeframe::Min3, "3m"),
            ("5m", Timeframe::Min5, "5m"),
            ("MIN_5", Timeframe::Min5, "5m"),
            ("15m", Timeframe::Min15, "15m"),
            ("MIN_15", Timeframe::Min15, "15m"),
            ("30m", Timeframe::Min30, "30m"),
            ("MIN_30", Timeframe::Min30, "30m"),
            ("1h", Timeframe::Hour1, "1h"),
            ("HOUR_1", Timeframe::Hour1, "1h"),
            ("2h", Timeframe::Hour2, "2h"),
            ("HOUR_2", Timeframe::Hour2, "2h"),
            ("4h", Timeframe::Hour4, "4h"),
            ("HOUR_4", Timeframe::Hour4, "4h"),
            ("6h", Timeframe::Hour6, "6h"),
            ("HOUR_6", Timeframe::Hour6, "6h"),
            ("8h", Timeframe::Hour8, "8h"),
            ("HOUR_8", Timeframe::Hour8, "8h"),
            ("12h", Timeframe::Hour12, "12h"),
            ("HOUR_12", Timeframe::Hour12, "12h"),
            ("1d", Timeframe::Day1, "1d"),
            ("DAY_1", Timeframe::Day1, "1d"),
            ("3d", Timeframe::Day3, "3d"),
            ("DAY_3", Timeframe::Day3, "3d"),
            ("1w", Timeframe::Week1, "1w"),
            ("WEEK_1", Timeframe::Week1, "1w"),
            ("1mo", Timeframe::Month1, "1mo"),
            ("MONTH_1", Timeframe::Month1, "1mo"),
        ];
        assert_eq!(accepted.len(), CANDLE_TIMEFRAMES.len() * 2);
        for (label, timeframe, channel) in accepted {
            assert_eq!(parse_timeframe(label).unwrap(), timeframe, "{label}");
            assert_eq!(
                MarketDataService::candle_channel_timeframe(label).unwrap(),
                channel,
                "{label}"
            );
        }
        for label in [
            "1M",
            "1H",
            "1D",
            "1S",
            "1W",
            "1MO",
            "1Mo",
            "15M",
            "min_1",
            "min1",
            "MIN1",
            "Min_1",
            "month_1",
            "month1",
            "sec1",
            "TIMEFRAME_UNSPECIFIED",
            "BUY",
            "SELL",
            "buy",
            "sell",
            " 1m",
            "1m ",
            "",
            "1",
            "60",
            "1min",
            "1month",
        ] {
            assert!(
                matches!(parse_timeframe(label), Err(Error::Validation(_))),
                "{label:?} accepted"
            );
            assert!(
                MarketDataService::candle_channel_timeframe(label).is_err(),
                "{label:?} accepted"
            );
        }
    }

    /// Index price candles take every candle timeframe, in either spelling,
    /// except one second, and refuse what `parse_timeframe` refuses, an
    /// empty timeframe included.
    #[test]
    fn index_price_timeframes_are_the_candle_timeframes_but_one_second() {
        for (label, name, timeframe) in CANDLE_TIMEFRAMES {
            for spelling in [label, name] {
                let parsed = parse_index_price_timeframe(spelling);
                if timeframe == Timeframe::Sec1 {
                    assert!(
                        matches!(&parsed, Err(Error::Validation(msg)) if msg.contains("one second")),
                        "{spelling:?}: {parsed:?}"
                    );
                } else {
                    assert_eq!(parsed.unwrap(), timeframe, "{spelling:?}");
                }
            }
        }
        for spelling in ["", " 1h", "1H", "1M", "hour_1", "TIMEFRAME_UNSPECIFIED"] {
            assert!(
                matches!(
                    parse_index_price_timeframe(spelling),
                    Err(Error::Validation(_))
                ),
                "{spelling:?} accepted"
            );
        }
    }

    /// A pair whose catalog row has no reference price scale cannot have its
    /// index price candles decoded, so the call is refused before sending
    /// (the client's API URL refuses every connection).
    #[tokio::test]
    async fn index_price_candles_need_the_reference_price_scale() {
        let client = crate::Client::new(crate::Config {
            api_url: Some("http://127.0.0.1:1".into()),
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        client
            .catalogs
            .hydrate_spot_config_json(serde_json::json!({
                "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8}]
            }))
            .unwrap();
        let err = client
            .market_data
            .get_index_price_candles("BTC-USDT", "1h", None)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Validation(msg) if msg.contains("reference_price_scale")),
            "{err:?}"
        );
    }

    #[test]
    fn candle_channel_normalizes_aliases_to_human_label() {
        for alias in ["1m", "MIN_1"] {
            assert_eq!(
                MarketDataService::candle_channel_timeframe(alias).unwrap(),
                "1m",
                "alias {alias}"
            );
        }
        assert_eq!(
            MarketDataService::candle_channel_timeframe("1h").unwrap(),
            "1h"
        );
    }

    #[test]
    fn current_candle_selects_first_newest_row() {
        let candle = |ts_sec| Candle {
            ts_sec,
            open: "1".into(),
            high: "1".into(),
            low: "1".into(),
            close: "1".into(),
            volume: "1".into(),
            quote_volume: String::new(),
            symbol_id: 1,
            timeframe: "1m".into(),
            is_closed: true,
        };
        let newest = newest_candle(CandlesResult {
            symbol_id: 1,
            timeframe: "1m".into(),
            candles: vec![candle(20), candle(10)],
            reference_candles: Vec::new(),
            next_page_token: String::new(),
        })
        .expect("current candle");
        assert_eq!(newest.ts_sec, 20);
    }

    #[tokio::test]
    async fn orderbook_close_unblocks_recv() {
        let (tx, rx) = mpsc::channel::<crate::models::OrderbookData>(2);
        let tx_slot = Arc::new(Mutex::new(Some(tx)));
        let closed = Arc::new(AtomicBool::new(false));
        let last_error = Arc::new(Mutex::new(None));
        let stream =
            crate::realtime::SnapshotThenStream::new(crate::realtime::SnapshotThenStreamConfig {
                client: crate::realtime::Client::new(
                    "wss://example.invalid",
                    "https://example.invalid",
                    None,
                    None,
                ),
                channel: "public:test".into(),
                decode: Arc::new(|_: &[u8]| {
                    Ok(crate::models::OrderBookDeltaUpdate {
                        symbol_id: 1,
                        book_seq_start: 1,
                        book_seq_end: 1,
                        reset: false,
                        bids: vec![],
                        asks: vec![],
                        ts: None,
                    })
                }),
                fetch_snapshot: Arc::new(|| {
                    Box::pin(async {
                        Ok(crate::models::OrderbookData {
                            symbol: "BTC-USDT".into(),
                            depth: 1,
                            book_seq: "1".into(),
                            book_epoch: "1".into(),
                            bids: vec![],
                            asks: vec![],
                            available: true,
                            ts: None,
                        })
                    })
                }),
                read_publication: Arc::new(|d| vec![d]),
                apply_snapshot: Arc::new(|_, _| {}),
                apply_live_publications: Arc::new(|_| {}),
                apply_drained_publications: None,
                max_buffered: 10,
                on_reconnect: None,
                on_snapshot_refresh: None,
                on_error: None,
            });
        let mut sub = crate::orderbook::Subscription::new(
            rx,
            stream,
            closed,
            Arc::new(Mutex::new(0)),
            Arc::new(|| {}),
            last_error,
            tx_slot,
        );
        sub.close();
        let finished =
            tokio::time::timeout(std::time::Duration::from_secs(1), sub.updates().recv())
                .await
                .expect("recv must not hang after close");
        assert!(finished.is_none());
    }
    #[tokio::test]
    async fn terminal_transport_unblocks_recv() {
        let (tx, rx) = mpsc::channel::<crate::models::OrderbookData>(2);
        let tx_slot = Arc::new(Mutex::new(Some(tx)));
        let closed = Arc::new(AtomicBool::new(false));
        let last_error = Arc::new(Mutex::new(None));
        let stream =
            crate::realtime::SnapshotThenStream::new(crate::realtime::SnapshotThenStreamConfig {
                client: crate::realtime::Client::new(
                    "wss://example.invalid",
                    "https://example.invalid",
                    None,
                    None,
                ),
                channel: "public:test".into(),
                decode: Arc::new(|_: &[u8]| {
                    Ok(crate::models::OrderBookDeltaUpdate {
                        symbol_id: 1,
                        book_seq_start: 1,
                        book_seq_end: 1,
                        reset: false,
                        bids: vec![],
                        asks: vec![],
                        ts: None,
                    })
                }),
                fetch_snapshot: Arc::new(|| {
                    Box::pin(async {
                        Ok(crate::models::OrderbookData {
                            symbol: "BTC-USDT".into(),
                            depth: 1,
                            book_seq: "1".into(),
                            book_epoch: "1".into(),
                            bids: vec![],
                            asks: vec![],
                            available: true,
                            ts: None,
                        })
                    })
                }),
                read_publication: Arc::new(|d| vec![d]),
                apply_snapshot: Arc::new(|_, _| {}),
                apply_live_publications: Arc::new(|_| {}),
                apply_drained_publications: None,
                max_buffered: 10,
                on_reconnect: None,
                on_snapshot_refresh: None,
                on_error: None,
            });
        let mut sub = crate::orderbook::Subscription::new(
            rx,
            stream.clone(),
            closed,
            Arc::new(Mutex::new(0)),
            Arc::new(|| {}),
            last_error,
            tx_slot.clone(),
        );
        let errors = Arc::new(Mutex::new(Vec::new()));
        let reported = errors.clone();
        sub.set_on_error(move |error| reported.lock().unwrap().push(error));
        tx_slot
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .try_send(crate::models::OrderbookData {
                symbol: "BTC-USDT".into(),
                depth: 1,
                book_seq: "1".into(),
                book_epoch: String::new(),
                bids: vec![],
                asks: vec![],
                available: true,
                ts: None,
            })
            .unwrap();
        stream.fail(Error::transport("terminal transport failure"));
        assert_eq!(
            sub.updates()
                .recv()
                .await
                .expect("queued view must drain")
                .book_seq,
            "1"
        );
        let finished =
            tokio::time::timeout(std::time::Duration::from_secs(1), sub.updates().recv())
                .await
                .expect("recv must not hang after close");
        assert!(finished.is_none());
        assert!(matches!(sub.err(), Some(Error::Transport { .. })));
        assert_eq!(errors.lock().unwrap().len(), 1);
        assert_eq!(
            sub.err().unwrap().to_string(),
            errors.lock().unwrap()[0].to_string()
        );
    }
}
