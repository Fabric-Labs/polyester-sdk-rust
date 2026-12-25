//! Public market-data decoders (trades / candles).

use serde_json::Value;

use super::common::api_data_from_proto;
use super::money::{decode_price_ticks, decode_price_ticks_allow_zero, decode_qty_scaled};
use crate::codecs::scalars::{TsNs, format_price_ticks, format_qty_scaled};
use crate::errors::{Error, Result};
use crate::models::{
    Candle, CandlesResult, IndexPriceCandle, IndexPriceCandlesResult, LivePriceBand, MarketTrade,
    MarketTradesResult, PairOrderLimits, PriceBand, SpotAsset, SpotConfig, TradeEpochEnd,
};
use crate::proto::marketdata::v1::{
    CandlePoint, GetCandlesColumnsResponse, GetCandlesResponse, GetIndexPriceCandlesResponse,
    GetPriceBandResponse, GetSpotConfigResponse, GetTradesResponse, IndexPriceCandleSource,
    LivePriceBand as ProtoLivePriceBand, MarketTrade as ProtoMarketTrade, PairConfig, Timeframe,
    market_trade::{AggressorSide, TradeType},
};

/// Decode a live price band, as the price band read and stream and a market
/// overview row carry it.
pub fn live_price_band_from_proto(band: &ProtoLivePriceBand) -> LivePriceBand {
    use crate::proto::marketdata::v1::{
        PriceBandReferenceSource as Source, PriceBandState as State,
    };
    let price = |ticks: Option<i64>| ticks.and_then(|t| decode_price_ticks_allow_zero(t, None));
    let state = match band.state.as_known() {
        Some(State::ACTIVE) => "active".to_owned(),
        Some(State::OFF) => "off".to_owned(),
        Some(State::EMPTY) => "empty".to_owned(),
        Some(State::UNKNOWN) => "unknown".to_owned(),
        Some(State::BAND_STATE_UNSPECIFIED) => String::new(),
        None => format!("unknown({})", band.state.to_i32()),
    };
    let reference_source = match band.reference_source.as_known() {
        Some(Source::LAST_TRADE) => "last_trade".to_owned(),
        Some(Source::LISTING_REFERENCE) => "listing_reference".to_owned(),
        Some(Source::INDEX_PRICE) => "index_price".to_owned(),
        Some(Source::REFERENCE_SOURCE_UNSPECIFIED) => String::new(),
        None => format!("unknown({})", band.reference_source.to_i32()),
    };
    LivePriceBand {
        symbol_id: band.symbol_id,
        state,
        reference_price: price(band.reference_price_ticks),
        reference_source,
        max_buy_price: price(band.max_buy_price_ticks),
        min_sell_price: price(band.min_sell_price_ticks),
        min_buy_price: price(band.min_buy_price_ticks),
        max_sell_price: price(band.max_sell_price_ticks),
        updated_ts_ns: band.updated_ts_ns,
        reanchor_eligible_ts_ns: band.reanchor_eligible_ts_ns,
        reanchor_pending: band.reanchor_pending,
        parameters: band.parameters.as_option().map(|p| PriceBand {
            lower_bps: p.lower_bps,
            upper_bps: p.upper_bps,
            reference_window_ms: p.reference_window_ms,
        }),
        epoch: band.epoch,
        update_id: band.update_id,
        as_of_ts_ns: band.as_of_ts_ns,
        valid_until_ts_ns: band.valid_until_ts_ns,
    }
}

/// Decode a `GetPriceBandResponse`, the price band read's reply and the price
/// band stream's publication, for the pair `symbol_id`.
///
/// # Errors
///
/// [`Error::ResponseContract`] when it carries no band, or another pair's.
pub fn price_band_from_response(
    msg: &GetPriceBandResponse,
    symbol_id: u32,
) -> Result<LivePriceBand> {
    let band = msg
        .band
        .as_option()
        .ok_or_else(|| Error::response_contract("GetPriceBand", "missing band"))?;
    if band.symbol_id != symbol_id {
        return Err(Error::response_contract(
            "GetPriceBand",
            format!(
                "reply names symbol_id {}, not the requested {symbol_id}",
                band.symbol_id
            ),
        ));
    }
    Ok(live_price_band_from_proto(band))
}

/// Decode a spot config. Fails when an order limit is not a decimal string.
pub fn spot_config_from_proto(msg: &GetSpotConfigResponse) -> Result<SpotConfig> {
    let mut raw = api_data_from_proto(msg).raw;
    // proto3 omits scalar zeroes during proto-JSON conversion. Quantity scale
    // zero is nevertheless valid, so restore the typed wire value rather than
    // treating an omitted JSON key as an unknown scale.
    if let Some(pairs) = raw.get_mut("pairs").and_then(Value::as_array_mut) {
        for (pair, typed) in pairs.iter_mut().zip(&msg.pairs) {
            if let Some(object) = pair.as_object_mut() {
                // Proto-JSON uses camelCase. Writing the snake_case alias as a
                // second key makes serde reject the object as a duplicate field
                // when consumers re-deserialize into generated PairConfig types.
                object.remove("base_quantity_scale");
                object.insert(
                    "baseQuantityScale".to_owned(),
                    Value::from(typed.base_quantity_scale),
                );
                object.remove("quote_quantity_scale");
                object.insert(
                    "quoteQuantityScale".to_owned(),
                    Value::from(typed.quote_quantity_scale),
                );
                object.remove("reference_price_scale");
                object.insert(
                    "referencePriceScale".to_owned(),
                    Value::from(typed.reference_price_scale),
                );
            }
        }
    }
    if let Some(assets) = raw.get_mut("assets").and_then(Value::as_array_mut) {
        for (asset, typed) in assets.iter_mut().zip(&msg.assets) {
            if let Some(object) = asset.as_object_mut() {
                object.remove("market_data_volume_scale");
                object.insert(
                    "marketDataVolumeScale".to_owned(),
                    Value::from(typed.market_data_volume_scale),
                );
            }
        }
    }
    let pair_order_limits = msg
        .pairs
        .iter()
        .map(pair_order_limits_from_proto)
        .collect::<Result<Vec<_>>>()?;
    let assets = msg
        .assets
        .iter()
        .map(|asset| SpotAsset {
            asset: asset.asset.clone(),
            ledger_id: asset.ledger_id,
            name: asset.name.clone(),
            quantity_display_decimals: asset.quantity_display_decimals,
            quantity_scale: asset.quantity_scale,
            market_data_volume_scale: asset.market_data_volume_scale,
            included_in_equity: asset.included_in_equity,
        })
        .collect();
    Ok(SpotConfig {
        raw,
        pair_order_limits,
        max_open_orders_total: msg.max_open_orders_total,
        assets,
    })
}

fn pair_order_limits_from_proto(pair: &PairConfig) -> Result<PairOrderLimits> {
    let decimal = |field: &str, value: &Option<String>| -> Result<Option<String>> {
        if let Some(limit) = value {
            crate::catalogs::validate_decimal_limit(field, limit)
                .map_err(|e| Error::response_contract("GetSpotConfig", e.to_string()))?;
        }
        Ok(value.clone())
    };
    Ok(PairOrderLimits {
        symbol: pair.symbol.clone(),
        symbol_id: pair.symbol_id,
        max_limit_qty_base: decimal("max_limit_qty_base", &pair.max_limit_qty_base)?,
        max_market_qty_base: decimal("max_market_qty_base", &pair.max_market_qty_base)?,
        max_order_notional_quote: decimal(
            "max_order_notional_quote",
            &pair.max_order_notional_quote,
        )?,
        max_market_notional_quote: decimal(
            "max_market_notional_quote",
            &pair.max_market_notional_quote,
        )?,
        max_open_orders_per_pair: pair.max_open_orders_per_pair,
        price_band: pair.price_band.as_option().map(|band| PriceBand {
            lower_bps: band.lower_bps,
            upper_bps: band.upper_bps,
            reference_window_ms: band.reference_window_ms,
        }),
    })
}

pub fn timeframe_label(tf: Timeframe) -> &'static str {
    match tf {
        Timeframe::Sec1 => "1s",
        Timeframe::Min1 => "1m",
        Timeframe::Min3 => "3m",
        Timeframe::Min5 => "5m",
        Timeframe::Min15 => "15m",
        Timeframe::Min30 => "30m",
        Timeframe::Hour1 => "1h",
        Timeframe::Hour2 => "2h",
        Timeframe::Hour4 => "4h",
        Timeframe::Hour6 => "6h",
        Timeframe::Hour8 => "8h",
        Timeframe::Hour12 => "12h",
        Timeframe::Day1 => "1d",
        Timeframe::Day3 => "3d",
        Timeframe::Week1 => "1w",
        Timeframe::Month1 => "1mo",
        Timeframe::TimeframeUnspecified => "",
    }
}

fn enum_value_timeframe(value: buffa::EnumValue<Timeframe>) -> String {
    value
        .as_known()
        .map(|known| timeframe_label(known).to_owned())
        .unwrap_or_else(|| format!("UNKNOWN({})", value.to_i32()))
}

pub fn market_trade_from_proto(msg: &ProtoMarketTrade, quantity_scale: u32) -> Result<MarketTrade> {
    let symbol_id = msg.symbol_id;
    let symbol_id_opt = if symbol_id == 0 {
        None
    } else {
        Some(symbol_id)
    };
    Ok(MarketTrade {
        symbol_id,
        first_trade_id: msg.first_trade_id,
        last_trade_id: msg.last_trade_id,
        price: decode_price_ticks(msg.price_ticks, None),
        qty: decode_qty_scaled(
            msg.qty_scaled,
            Some(quantity_scale),
            None,
            symbol_id_opt,
            "MarketTrade.qty_scaled",
        )?,
        ts_ns: TsNs::from_wire(msg.ts_ns, "MarketTrade.ts_ns")?.optional_string(),
        aggressor_side: match msg.aggressor_side.as_known() {
            Some(AggressorSide::AGGRESSOR_SIDE_UNSPECIFIED) => String::new(),
            Some(AggressorSide::BUY) => "buy".to_owned(),
            Some(AggressorSide::SELL) => "sell".to_owned(),
            Some(AggressorSide::NONE) => "none".to_owned(),
            None => format!("UNKNOWN({})", msg.aggressor_side.to_i32()),
        },
        trade_type: match msg.trade_type.as_known() {
            Some(TradeType::TRADE_TYPE_UNSPECIFIED) => String::new(),
            Some(TradeType::CONTINUOUS) => "continuous".to_owned(),
            Some(TradeType::AUCTION) => "auction".to_owned(),
            None => format!("UNKNOWN({})", msg.trade_type.to_i32()),
        },
    })
}

pub fn market_trades_from_proto(
    msg: &GetTradesResponse,
    quantity_scale: u32,
) -> Result<MarketTradesResult> {
    Ok(MarketTradesResult {
        trades: msg
            .trades
            .iter()
            .map(|trade| market_trade_from_proto(trade, quantity_scale))
            .collect::<Result<Vec<_>>>()?,
        next_page_token: msg.next_page_token.clone(),
        complete_through_trade_id: msg.complete_through_trade_id,
        next_after_trade_id: msg.next_after_trade_id,
        epoch_ends: msg
            .epoch_ends
            .iter()
            .map(|end| TradeEpochEnd {
                epoch: end.epoch,
                last_trade_id: end.last_trade_id,
            })
            .collect(),
    })
}

pub fn candle_point_from_proto(
    msg: &CandlePoint,
    volume_scale: u32,
    symbol_id: u32,
    timeframe: &str,
) -> Result<Candle> {
    Ok(Candle {
        ts_sec: msg.ts_sec as i64,
        open: format_price_ticks(msg.open),
        high: format_price_ticks(msg.high),
        low: format_price_ticks(msg.low),
        close: format_price_ticks(msg.close),
        volume: format_qty_scaled(msg.volume, volume_scale)
            .map_err(|e| Error::validation(format!("candle volume scale invalid: {e}")))?,
        quote_volume: msg.quote_volume.clone(),
        symbol_id,
        timeframe: timeframe.to_owned(),
        is_closed: msg.is_closed,
    })
}

pub fn candles_from_proto(
    msg: &GetCandlesResponse,
    volume_scale: u32,
    reference_price_scale: Option<u32>,
) -> Result<CandlesResult> {
    let timeframe = enum_value_timeframe(msg.timeframe);
    let symbol_id = msg.symbol_id;
    let mut candles = Vec::with_capacity(msg.candles.len());
    for c in &msg.candles {
        candles.push(candle_point_from_proto(
            c,
            volume_scale,
            symbol_id,
            &timeframe,
        )?);
    }
    let reference_candles = reference_candles_from_points(
        &msg.reference_candles,
        volume_scale,
        reference_price_scale,
        symbol_id,
        &timeframe,
    )?;
    Ok(CandlesResult {
        symbol_id,
        timeframe,
        candles,
        reference_candles,
        next_page_token: msg.next_page_token.clone(),
    })
}

fn reference_candles_from_points(
    points: &[CandlePoint],
    volume_scale: u32,
    reference_price_scale: Option<u32>,
    symbol_id: u32,
    timeframe: &str,
) -> Result<Vec<Candle>> {
    if points.is_empty() {
        return Ok(Vec::new());
    }
    let price_scale = reference_price_scale.ok_or_else(|| {
        Error::validation(
            "candle reference prices require reference_price_scale from GetSpotConfig",
        )
    })?;
    let mut out = Vec::with_capacity(points.len());
    for point in points {
        out.push(Candle {
            ts_sec: point.ts_sec as i64,
            open: format_qty_scaled(point.open, price_scale).map_err(|e| {
                Error::validation(format!("reference candle price scale invalid: {e}"))
            })?,
            high: format_qty_scaled(point.high, price_scale).map_err(|e| {
                Error::validation(format!("reference candle price scale invalid: {e}"))
            })?,
            low: format_qty_scaled(point.low, price_scale).map_err(|e| {
                Error::validation(format!("reference candle price scale invalid: {e}"))
            })?,
            close: format_qty_scaled(point.close, price_scale).map_err(|e| {
                Error::validation(format!("reference candle price scale invalid: {e}"))
            })?,
            volume: format_qty_scaled(point.volume, volume_scale)
                .map_err(|e| Error::validation(format!("candle volume scale invalid: {e}")))?,
            quote_volume: point.quote_volume.clone(),
            symbol_id,
            timeframe: timeframe.to_owned(),
            is_closed: point.is_closed,
        });
    }
    Ok(out)
}

/// Decode columnar OHLCV into row-oriented [`CandlesResult`] (Go `CandlesColumnsFromProto`).
///
/// Each primary row's `is_closed` is the server's `is_closed[i]`, aligned
/// with `ts_sec`: with `include_incomplete` the current open candle comes last
/// on the first page and is the only row that reads `false`. Every reference
/// row is a closed bucket and reads `true`. A server that predates the column
/// sends it empty: then every primary row reads `true`, and for a first page
/// requested with `include_incomplete` the newest primary row may be the open
/// bucket, which `MarketDataService::get_candles_columns` marks `false`. A
/// non-empty column of another length than `ts_sec` is refused.
pub fn candles_columns_from_proto(
    msg: &GetCandlesColumnsResponse,
    volume_scale: u32,
    reference_price_scale: Option<u32>,
) -> Result<CandlesResult> {
    let rows = msg.ts_sec.len();
    let lengths = [
        ("open", msg.open.len()),
        ("high", msg.high.len()),
        ("low", msg.low.len()),
        ("close", msg.close.len()),
        ("volume", msg.volume.len()),
    ];
    if lengths.iter().any(|(_, len)| *len != rows)
        || (!msg.quote_volume.is_empty() && msg.quote_volume.len() != rows)
        || (!msg.is_closed.is_empty() && msg.is_closed.len() != rows)
    {
        return Err(Error::transport(format!(
            "invalid GetCandlesColumns response lengths: ts_sec={rows}, open={}, high={}, low={}, close={}, volume={}, quote_volume={}, is_closed={}",
            msg.open.len(),
            msg.high.len(),
            msg.low.len(),
            msg.close.len(),
            msg.volume.len(),
            msg.quote_volume.len(),
            msg.is_closed.len()
        )));
    }

    let timeframe = enum_value_timeframe(msg.timeframe);
    let symbol_id = msg.symbol_id;
    let mut candles = Vec::with_capacity(rows);
    for (i, &ts) in msg.ts_sec.iter().enumerate() {
        let volume = format_qty_scaled(msg.volume[i], volume_scale)
            .map_err(|e| Error::validation(format!("candle volume scale invalid: {e}")))?;
        candles.push(Candle {
            ts_sec: ts as i64,
            open: format_price_ticks(msg.open[i]),
            high: format_price_ticks(msg.high[i]),
            low: format_price_ticks(msg.low[i]),
            close: format_price_ticks(msg.close[i]),
            volume,
            quote_volume: msg.quote_volume.get(i).cloned().unwrap_or_default(),
            symbol_id,
            timeframe: timeframe.clone(),
            // An empty column is "not provided", not "every row open".
            is_closed: msg.is_closed.get(i).copied().unwrap_or(true),
        });
    }
    let reference_candles = reference_candles_from_columns(
        msg,
        volume_scale,
        reference_price_scale,
        symbol_id,
        &timeframe,
    )?;
    Ok(CandlesResult {
        symbol_id,
        timeframe,
        candles,
        reference_candles,
        next_page_token: msg.next_page_token.clone(),
    })
}

/// Decode one page of `GetIndexPriceCandles` into rows, newest first as the
/// server orders them. `price_scale` is the pair's `reference_price_scale`.
/// Columns of another length than `ts_sec` are refused.
pub fn index_price_candles_from_proto(
    msg: &GetIndexPriceCandlesResponse,
    price_scale: u32,
) -> Result<IndexPriceCandlesResult> {
    let rows = msg.ts_sec.len();
    let lengths = [
        msg.open.len(),
        msg.high.len(),
        msg.low.len(),
        msg.close.len(),
        msg.source.len(),
    ];
    if lengths.iter().any(|len| *len != rows) {
        return Err(Error::transport(format!(
            "invalid GetIndexPriceCandles response lengths: ts_sec={rows}, open={}, high={}, low={}, close={}, source={}",
            msg.open.len(),
            msg.high.len(),
            msg.low.len(),
            msg.close.len(),
            msg.source.len()
        )));
    }
    let price = |value: i64| {
        format_qty_scaled(value, price_scale)
            .map_err(|e| Error::validation(format!("index price candle scale invalid: {e}")))
    };
    let mut candles = Vec::with_capacity(rows);
    for (i, &ts) in msg.ts_sec.iter().enumerate() {
        candles.push(IndexPriceCandle {
            ts_sec: ts as i64,
            open: price(msg.open[i])?,
            high: price(msg.high[i])?,
            low: price(msg.low[i])?,
            close: price(msg.close[i])?,
            source: match msg.source[i].as_known() {
                Some(IndexPriceCandleSource::INDEX_PRICE_CANDLE_SOURCE_REFERENCE) => "reference",
                Some(IndexPriceCandleSource::INDEX_PRICE_CANDLE_SOURCE_INDEX) => "index",
                _ => "unspecified",
            }
            .to_owned(),
        });
    }
    Ok(IndexPriceCandlesResult {
        symbol_id: msg.symbol_id,
        timeframe: enum_value_timeframe(msg.timeframe),
        candles,
        next_page_token: msg.next_page_token.clone(),
    })
}

fn reference_candles_from_columns(
    msg: &GetCandlesColumnsResponse,
    volume_scale: u32,
    reference_price_scale: Option<u32>,
    symbol_id: u32,
    timeframe: &str,
) -> Result<Vec<Candle>> {
    let rows = msg.reference_ts_sec.len();
    let empty = rows == 0
        && msg.reference_open.is_empty()
        && msg.reference_high.is_empty()
        && msg.reference_low.is_empty()
        && msg.reference_close.is_empty()
        && msg.reference_volume.is_empty();
    if empty {
        return Ok(Vec::new());
    }
    if msg.reference_open.len() != rows
        || msg.reference_high.len() != rows
        || msg.reference_low.len() != rows
        || msg.reference_close.len() != rows
        || msg.reference_volume.len() != rows
    {
        return Err(Error::transport(format!(
            "invalid GetCandlesColumns reference lengths: reference_ts_sec={rows}, reference_open={}, reference_high={}, reference_low={}, reference_close={}, reference_volume={}",
            msg.reference_open.len(),
            msg.reference_high.len(),
            msg.reference_low.len(),
            msg.reference_close.len(),
            msg.reference_volume.len()
        )));
    }
    let price_scale = reference_price_scale.ok_or_else(|| {
        Error::validation(
            "candle reference prices require reference_price_scale from GetSpotConfig",
        )
    })?;
    let mut out = Vec::with_capacity(rows);
    for (i, &ts) in msg.reference_ts_sec.iter().enumerate() {
        out.push(Candle {
            ts_sec: ts as i64,
            open: format_qty_scaled(msg.reference_open[i], price_scale).map_err(|e| {
                Error::validation(format!("reference candle price scale invalid: {e}"))
            })?,
            high: format_qty_scaled(msg.reference_high[i], price_scale).map_err(|e| {
                Error::validation(format!("reference candle price scale invalid: {e}"))
            })?,
            low: format_qty_scaled(msg.reference_low[i], price_scale).map_err(|e| {
                Error::validation(format!("reference candle price scale invalid: {e}"))
            })?,
            close: format_qty_scaled(msg.reference_close[i], price_scale).map_err(|e| {
                Error::validation(format!("reference candle price scale invalid: {e}"))
            })?,
            volume: format_qty_scaled(msg.reference_volume[i], volume_scale)
                .map_err(|e| Error::validation(format!("candle volume scale invalid: {e}")))?,
            quote_volume: String::new(),
            symbol_id,
            timeframe: timeframe.to_owned(),
            is_closed: true,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_trade_refuses_a_negative_quantity_naming_the_field() {
        let trade = ProtoMarketTrade {
            symbol_id: 1,
            first_trade_id: 7,
            last_trade_id: 7,
            price_ticks: 5,
            qty_scaled: 3,
            ..Default::default()
        };
        market_trade_from_proto(&trade, 8).unwrap();
        match market_trade_from_proto(
            &ProtoMarketTrade {
                qty_scaled: -1,
                ..trade
            },
            8,
        ) {
            Err(Error::ResponseContract { context, message }) => assert_eq!(
                (context.as_str(), message.as_str()),
                ("MarketTrade.qty_scaled", "negative quantity -1")
            ),
            other => panic!("want Error::ResponseContract, got {other:?}"),
        }
    }

    /// Index price candles keep the server's newest-first order, read their
    /// prices at the given scale and their source as a label, and refuse
    /// columns of unequal length.
    #[test]
    fn index_price_candles_read_rows_at_the_reference_price_scale() {
        let msg = GetIndexPriceCandlesResponse {
            symbol_id: 3,
            timeframe: Timeframe::Day1.into(),
            ts_sec: vec![172_800, 86_400],
            open: vec![150, -5],
            high: vec![175, 0],
            low: vec![100, -10],
            close: vec![125, 1],
            source: vec![
                IndexPriceCandleSource::INDEX_PRICE_CANDLE_SOURCE_INDEX.into(),
                IndexPriceCandleSource::INDEX_PRICE_CANDLE_SOURCE_UNSPECIFIED.into(),
            ],
            next_page_token: "next".into(),
            ..Default::default()
        };
        let got = index_price_candles_from_proto(&msg, 2).unwrap();
        assert_eq!(
            (
                got.symbol_id,
                got.timeframe.as_str(),
                got.next_page_token.as_str()
            ),
            (3, "1d", "next")
        );
        let rows: Vec<_> = got
            .candles
            .iter()
            .map(|c| {
                (
                    c.ts_sec,
                    c.open.as_str(),
                    c.high.as_str(),
                    c.low.as_str(),
                    c.close.as_str(),
                    c.source.as_str(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (172_800, "1.5", "1.75", "1", "1.25", "index"),
                (86_400, "-0.05", "0", "-0.1", "0.01", "unspecified"),
            ]
        );

        let empty =
            index_price_candles_from_proto(&GetIndexPriceCandlesResponse::default(), 9).unwrap();
        assert!(empty.candles.is_empty() && empty.next_page_token.is_empty());

        let mut short = msg.clone();
        short.source.pop();
        let err = index_price_candles_from_proto(&short, 2).unwrap_err();
        assert!(err.to_string().contains("source=1"), "{err}");
    }

    fn limited_pair(symbol_id: u32, symbol: &str) -> PairConfig {
        PairConfig {
            symbol_id,
            symbol: symbol.into(),
            ..Default::default()
        }
    }

    #[test]
    fn spot_config_exposes_typed_order_limits() {
        let mut btc = limited_pair(1, "BTC-USDT");
        btc.max_limit_qty_base = Some("100".into());
        btc.max_market_qty_base = Some("25.5".into());
        btc.max_order_notional_quote = Some("5000000".into());
        btc.max_market_notional_quote = Some("250000.25".into());
        btc.max_open_orders_per_pair = 200;
        let msg = GetSpotConfigResponse {
            pairs: vec![btc, limited_pair(2, "ETH-USDT")],
            max_open_orders_total: 1000,
            ..Default::default()
        };
        let spot = spot_config_from_proto(&msg).expect("decode");
        assert_eq!(spot.max_open_orders_total, 1000);
        assert_eq!(
            spot.pair_order_limits,
            vec![
                PairOrderLimits {
                    symbol: "BTC-USDT".into(),
                    symbol_id: 1,
                    max_limit_qty_base: Some("100".into()),
                    max_market_qty_base: Some("25.5".into()),
                    max_order_notional_quote: Some("5000000".into()),
                    max_market_notional_quote: Some("250000.25".into()),
                    max_open_orders_per_pair: 200,
                    price_band: None,
                },
                // Absent limits mean "no maximum", not zero.
                PairOrderLimits {
                    symbol: "ETH-USDT".into(),
                    symbol_id: 2,
                    ..Default::default()
                },
            ]
        );
    }

    /// A pair's price band reads with its limits; a pair without one reads
    /// `None`. The catalogs read the same band from the spot config.
    #[test]
    fn spot_config_exposes_the_price_band() {
        use crate::proto::marketdata::v1::PriceBand as ProtoPriceBand;
        let mut btc = limited_pair(1, "BTC-USDT");
        btc.base_quantity_scale = 8;
        btc.price_band = ProtoPriceBand {
            lower_bps: 500,
            upper_bps: 400,
            reference_window_ms: 60_000,
            ..Default::default()
        }
        .into();
        // A band whose fields are all zero is still a band.
        let mut eth = limited_pair(2, "ETH-USDT");
        eth.base_quantity_scale = 8;
        eth.price_band = ProtoPriceBand::default().into();
        let mut sol = limited_pair(3, "SOL-USDT");
        sol.base_quantity_scale = 8;
        let msg = GetSpotConfigResponse {
            pairs: vec![btc, eth, sol],
            ..Default::default()
        };
        let spot = spot_config_from_proto(&msg).unwrap();
        let bands: Vec<_> = spot
            .pair_order_limits
            .iter()
            .map(|limits| limits.price_band)
            .collect();
        let want = vec![
            Some(PriceBand {
                lower_bps: 500,
                upper_bps: 400,
                reference_window_ms: 60_000,
            }),
            Some(PriceBand::default()),
            None,
        ];
        assert_eq!(bands, want);

        let catalogs = crate::catalogs::Manager::new();
        catalogs.hydrate_spot_config_json(spot.raw.clone()).unwrap();
        for (id, band) in (1..=3).zip(want) {
            assert_eq!(
                catalogs
                    .pair_order_limits_for_symbol_id(id)
                    .unwrap()
                    .price_band,
                band,
                "{id}"
            );
        }
    }

    /// Each asset says whether it counts in total equity, keeping presence:
    /// an absent value is unknown, never false. `false` reads back as false,
    /// also in the raw JSON.
    #[test]
    fn spot_config_assets_keep_included_in_equity_presence() {
        use crate::models::SpotAsset;
        use crate::proto::marketdata::v1::AssetConfig;
        let asset = |code: &str, ledger_id: u32, included: Option<bool>| AssetConfig {
            asset: code.into(),
            ledger_id,
            name: format!("{code} name"),
            quantity_display_decimals: 4,
            quantity_scale: 8,
            market_data_volume_scale: 0,
            included_in_equity: included,
            ..Default::default()
        };
        let msg = GetSpotConfigResponse {
            assets: vec![
                asset("BTC", 3, Some(true)),
                asset("PTS", 9, Some(false)),
                asset("OLD", 11, None),
            ],
            ..Default::default()
        };
        let spot = spot_config_from_proto(&msg).expect("decode");
        assert_eq!(
            spot.assets,
            vec![
                SpotAsset {
                    asset: "BTC".into(),
                    ledger_id: 3,
                    name: "BTC name".into(),
                    quantity_display_decimals: 4,
                    quantity_scale: 8,
                    market_data_volume_scale: 0,
                    included_in_equity: Some(true),
                },
                SpotAsset {
                    asset: "PTS".into(),
                    ledger_id: 9,
                    name: "PTS name".into(),
                    quantity_display_decimals: 4,
                    quantity_scale: 8,
                    market_data_volume_scale: 0,
                    included_in_equity: Some(false),
                },
                SpotAsset {
                    asset: "OLD".into(),
                    ledger_id: 11,
                    name: "OLD name".into(),
                    quantity_display_decimals: 4,
                    quantity_scale: 8,
                    market_data_volume_scale: 0,
                    included_in_equity: None,
                },
            ]
        );
        assert_eq!(spot.raw["assets"][1]["includedInEquity"], false);
        assert!(spot.raw["assets"][2].get("includedInEquity").is_none());
    }

    #[test]
    fn spot_config_rejects_malformed_order_limits() {
        type Setter = fn(&mut PairConfig, String);
        let setters: [(&str, Setter); 4] = [
            ("max_limit_qty_base", |p, v| p.max_limit_qty_base = Some(v)),
            ("max_market_qty_base", |p, v| {
                p.max_market_qty_base = Some(v)
            }),
            ("max_order_notional_quote", |p, v| {
                p.max_order_notional_quote = Some(v)
            }),
            ("max_market_notional_quote", |p, v| {
                p.max_market_notional_quote = Some(v)
            }),
        ];
        for (field, set) in setters {
            for bad in ["", "-1", "1e6", "1.", ".5", "1,000", " 5", "NaN"] {
                let mut pair = limited_pair(1, "BTC-USDT");
                set(&mut pair, bad.to_owned());
                let msg = GetSpotConfigResponse {
                    pairs: vec![pair],
                    ..Default::default()
                };
                let err =
                    spot_config_from_proto(&msg).expect_err("a malformed limit must not decode");
                assert!(
                    matches!(err, Error::ResponseContract { .. })
                        && err.to_string().contains(field),
                    "{field}={bad:?}: {err}"
                );
            }
        }
    }

    #[test]
    fn gap_free_backfill_fields_decode() {
        use crate::proto::marketdata::v1::TradeEpochEnd as ProtoTradeEpochEnd;

        let msg = GetTradesResponse {
            trades: vec![ProtoMarketTrade {
                symbol_id: 1,
                first_trade_id: 140_737_488_355_329,
                last_trade_id: 140_737_488_355_329,
                price_ticks: 83_589_000_000_000,
                qty_scaled: 1_000_000,
                ..Default::default()
            }],
            complete_through_trade_id: 140_737_488_355_342,
            next_after_trade_id: 140_737_488_355_329,
            epoch_ends: vec![ProtoTradeEpochEnd {
                epoch: 1,
                last_trade_id: 140_737_488_354_552,
                ..Default::default()
            }],
            ..Default::default()
        };
        let result = market_trades_from_proto(&msg, 8).unwrap();
        assert_eq!(result.trades[0].last_trade_id, 140_737_488_355_329);
        assert_eq!(result.trades[0].price.as_ref().unwrap().format(), "83589");
        assert_eq!(result.complete_through_trade_id, 140_737_488_355_342);
        assert_eq!(result.next_after_trade_id, 140_737_488_355_329);
        assert_eq!(
            result.epoch_ends,
            vec![TradeEpochEnd {
                epoch: 1,
                last_trade_id: 140_737_488_354_552,
            }]
        );
        assert!(result.next_page_token.is_empty());
    }

    #[test]
    fn an_empty_backfill_page_still_carries_its_cursors_and_epoch_ends() {
        use crate::proto::marketdata::v1::TradeEpochEnd as ProtoTradeEpochEnd;

        // No trades yet past the cursor, but the walk still moves across an
        // empty epoch: all three fields must survive an empty page.
        let msg = GetTradesResponse {
            complete_through_trade_id: 281_474_976_710_656,
            next_after_trade_id: 281_474_976_710_656,
            epoch_ends: vec![ProtoTradeEpochEnd {
                epoch: 2,
                last_trade_id: 140_737_488_355_328,
                ..Default::default()
            }],
            ..Default::default()
        };
        let result = market_trades_from_proto(&msg, 8).unwrap();
        assert!(result.trades.is_empty());
        assert_eq!(result.complete_through_trade_id, 281_474_976_710_656);
        assert_eq!(result.next_after_trade_id, 281_474_976_710_656);
        assert_eq!(
            result.epoch_ends,
            vec![TradeEpochEnd {
                epoch: 2,
                last_trade_id: 140_737_488_355_328,
            }]
        );
    }

    /// An auction print covers a range of trade IDs and has no aggressor: it
    /// reads `none`, never `buy` or `sell`, and its type `auction`.
    #[test]
    fn an_auction_print_has_a_range_and_no_aggressor() {
        use crate::proto::marketdata::v1::market_trade::{AggressorSide, TradeType};
        let wire = |side: AggressorSide, kind: TradeType| ProtoMarketTrade {
            symbol_id: 3,
            first_trade_id: 11,
            last_trade_id: 19,
            aggressor_side: side.into(),
            trade_type: kind.into(),
            price_ticks: 1_500_000,
            qty_scaled: 100,
            ..Default::default()
        };
        let t = market_trade_from_proto(&wire(AggressorSide::NONE, TradeType::AUCTION), 6).unwrap();
        assert_eq!((t.first_trade_id, t.last_trade_id), (11, 19));
        assert_eq!(
            (t.aggressor_side.as_str(), t.trade_type.as_str()),
            ("none", "auction")
        );
        let unset = market_trade_from_proto(
            &wire(
                AggressorSide::AGGRESSOR_SIDE_UNSPECIFIED,
                TradeType::TRADE_TYPE_UNSPECIFIED,
            ),
            6,
        )
        .unwrap();
        assert_eq!(
            (unset.aggressor_side.as_str(), unset.trade_type.as_str()),
            ("", "")
        );
    }

    #[test]
    fn market_trades_maps_side_and_ids() {
        let msg = GetTradesResponse {
            trades: vec![ProtoMarketTrade {
                symbol_id: 3,
                first_trade_id: 99,
                last_trade_id: 99,
                aggressor_side: crate::proto::marketdata::v1::market_trade::AggressorSide::BUY
                    .into(),
                trade_type: crate::proto::marketdata::v1::market_trade::TradeType::CONTINUOUS
                    .into(),
                price_ticks: 1_500_000,
                qty_scaled: 100,
                ts_ns: 1_700_000_000_000_000_000,
                ..Default::default()
            }],
            next_page_token: "page-2".into(),
            ..Default::default()
        };
        let list = market_trades_from_proto(&msg, 6).unwrap();
        assert_eq!(list.trades.len(), 1);
        assert_eq!(list.next_page_token, "page-2");
        let t = &list.trades[0];
        assert_eq!(t.symbol_id, 3);
        assert_eq!((t.first_trade_id, t.last_trade_id), (99, 99));
        assert_eq!(
            (t.aggressor_side.as_str(), t.trade_type.as_str()),
            ("buy", "continuous")
        );
        assert_eq!(t.price.as_ref().unwrap().as_ticks(), 1_500_000);
        assert_eq!(t.qty.as_ref().unwrap().as_scaled(), 100);
        assert_eq!(t.qty.as_ref().unwrap().format(None).unwrap(), "0.0001");
        assert_eq!(t.ts_ns, "1700000000000000000");
    }

    #[test]
    fn market_trade_accepts_millisecond_shaped_ts_ns() {
        let msg = ProtoMarketTrade {
            symbol_id: 1,
            ts_ns: 1_700_000_000_000,
            ..Default::default()
        };
        let trade = market_trade_from_proto(&msg, 8).unwrap();
        assert_eq!(trade.ts_ns, "1700000000000");
    }

    #[test]
    fn spot_config_preserves_valid_zero_quantity_scale() {
        let msg = GetSpotConfigResponse {
            pairs: vec![crate::proto::marketdata::v1::PairConfig {
                symbol: "WHOLE-USDT".into(),
                symbol_id: 9,
                base_quantity_scale: 0,
                quote_quantity_scale: 0,
                ..Default::default()
            }],
            ..Default::default()
        };
        let spot = spot_config_from_proto(&msg).unwrap();
        assert_eq!(spot.raw["pairs"][0]["baseQuantityScale"], 0);
        assert_eq!(spot.raw["pairs"][0]["quoteQuantityScale"], 0);
        assert!(spot.raw["pairs"][0].get("base_quantity_scale").is_none());
        assert!(spot.raw["pairs"][0].get("quote_quantity_scale").is_none());
        let round_trip: GetSpotConfigResponse =
            serde_json::from_value(spot.raw.clone()).expect("spot config round-trip");
        assert_eq!(round_trip.pairs[0].base_quantity_scale, 0);
        assert_eq!(round_trip.pairs[0].quote_quantity_scale, 0);
        assert_eq!(spot.raw["pairs"][0]["referencePriceScale"], 0);
        assert_eq!(round_trip.pairs[0].reference_price_scale, 0);
    }

    #[test]
    fn spot_config_names_halted_pairs() {
        use crate::proto::marketdata::v1::{PairConfig, PairStatus};

        let msg = GetSpotConfigResponse {
            pairs: vec![PairConfig {
                symbol: "BTC-USDT".into(),
                symbol_id: 1,
                status: PairStatus::PAIR_STATUS_HALTED.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let spot = spot_config_from_proto(&msg).unwrap();
        assert_eq!(spot.raw["pairs"][0]["status"], "PAIR_STATUS_HALTED");
    }

    #[test]
    fn unknown_timeframe_preserves_numeric_value() {
        let msg = GetCandlesResponse {
            timeframe: buffa::EnumValue::from(77),
            ..Default::default()
        };
        assert_eq!(
            candles_from_proto(&msg, 8, None).unwrap().timeframe,
            "UNKNOWN(77)"
        );
    }

    #[test]
    fn candles_format_ohlcv() {
        let msg = GetCandlesResponse {
            symbol_id: 1,
            timeframe: Timeframe::Min1.into(),
            candles: vec![CandlePoint {
                ts_sec: 10,
                open: 1_000_000_000,
                high: 2_000_000_000,
                low: 500_000_000,
                close: 1_500_000_000,
                volume: 100_000_000,
                quote_volume: "150.25".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let result = candles_from_proto(&msg, 8, None).expect("candles");
        assert_eq!(result.symbol_id, 1);
        assert_eq!(result.timeframe, "1m");
        assert_eq!(result.candles.len(), 1);
        let c = &result.candles[0];
        assert_eq!(c.ts_sec, 10);
        assert_eq!(c.open, "1");
        assert_eq!(c.high, "2");
        assert_eq!(c.low, "0.5");
        assert_eq!(c.close, "1.5");
        assert_eq!(c.volume, "1");
        assert_eq!(c.quote_volume, "150.25");
    }

    #[test]
    fn reference_candles_use_reference_price_scale() {
        let msg = GetCandlesResponse {
            symbol_id: 1,
            timeframe: Timeframe::Min1.into(),
            candles: vec![CandlePoint {
                ts_sec: 1,
                open: 1_000_000_000,
                high: 1_000_000_000,
                low: 1_000_000_000,
                close: 1_000_000_000,
                volume: 100_000_000,
                ..Default::default()
            }],
            reference_candles: vec![CandlePoint {
                ts_sec: 1,
                open: 100_000_000,
                high: 100_000_000,
                low: 100_000_000,
                close: 100_000_000,
                volume: 100_000_000,
                ..Default::default()
            }],
            ..Default::default()
        };
        let result = candles_from_proto(&msg, 8, Some(8)).expect("candles");
        assert_eq!(result.candles[0].open, "1");
        assert_eq!(result.candles[0].volume, "1");
        assert_eq!(result.reference_candles[0].open, "1");
        assert_eq!(result.reference_candles[0].volume, "1");
    }

    // A candle says whether its bucket is closed: `false` for the open bucket
    // `include_incomplete` prepends, `true` for every finished one, in the
    // primary and the reference series alike.
    #[test]
    fn candles_keep_whether_each_bucket_is_closed() {
        let point = |ts_sec, is_closed| CandlePoint {
            ts_sec,
            open: 1_000_000_000,
            high: 1_000_000_000,
            low: 1_000_000_000,
            close: 1_000_000_000,
            volume: 100_000_000,
            is_closed,
            ..Default::default()
        };
        let msg = GetCandlesResponse {
            symbol_id: 1,
            timeframe: Timeframe::Min1.into(),
            candles: vec![point(120, false), point(60, true)],
            reference_candles: vec![point(120, false), point(60, true)],
            ..Default::default()
        };
        let result = candles_from_proto(&msg, 8, Some(9)).expect("candles");
        let flags = |rows: &[Candle]| {
            rows.iter()
                .map(|c| (c.ts_sec, c.is_closed))
                .collect::<Vec<_>>()
        };
        assert_eq!(flags(&result.candles), [(120, false), (60, true)]);
        assert_eq!(flags(&result.reference_candles), [(120, false), (60, true)]);
    }

    #[test]
    fn candle_decode_rejects_invalid_volume_scale() {
        let msg = GetCandlesResponse {
            symbol_id: 1,
            timeframe: Timeframe::Min1.into(),
            candles: vec![CandlePoint {
                ts_sec: 10,
                volume: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = candles_from_proto(&msg, 65535, None).expect_err("invalid scale");
        assert!(err.to_string().to_ascii_lowercase().contains("scale"));
    }

    #[test]
    fn candles_columns_decode_rejects_invalid_volume_scale() {
        let msg = GetCandlesColumnsResponse {
            symbol_id: 1,
            timeframe: Timeframe::Min1.into(),
            ts_sec: vec![10],
            open: vec![1],
            high: vec![1],
            low: vec![1],
            close: vec![1],
            volume: vec![1],
            ..Default::default()
        };
        let err = candles_columns_from_proto(&msg, 65535, None).expect_err("invalid scale");
        assert!(err.to_string().to_ascii_lowercase().contains("scale"));
    }

    #[test]
    fn candles_columns_rejects_short_parallel_arrays() {
        let msg = GetCandlesColumnsResponse {
            symbol_id: 1,
            timeframe: Timeframe::Min1.into(),
            ts_sec: vec![10, 20],
            open: vec![1, 2],
            high: vec![1],
            low: vec![1, 2],
            close: vec![1, 2],
            volume: vec![1, 2],
            ..Default::default()
        };
        let err = candles_columns_from_proto(&msg, 8, None)
            .expect_err("misaligned columnar response must fail closed");
        assert!(err.to_string().contains("response lengths"));
        assert!(err.to_string().contains("high=1"));
    }

    /// `is_closed` is read row by row; an empty column (a server that
    /// predates it) reads every row closed; a misaligned one is refused.
    #[test]
    fn candles_columns_read_the_closed_column() {
        let columns = |is_closed: Vec<bool>| GetCandlesColumnsResponse {
            symbol_id: 1,
            timeframe: Timeframe::Min1.into(),
            ts_sec: vec![10, 20],
            open: vec![1, 2],
            high: vec![1, 2],
            low: vec![1, 2],
            close: vec![1, 2],
            volume: vec![1, 2],
            is_closed,
            ..Default::default()
        };
        let closed = |msg| {
            candles_columns_from_proto(&msg, 8, None)
                .unwrap()
                .candles
                .iter()
                .map(|c| c.is_closed)
                .collect::<Vec<_>>()
        };
        assert_eq!(closed(columns(vec![true, false])), vec![true, false]);
        assert_eq!(closed(columns(Vec::new())), vec![true, true]);
        let err = candles_columns_from_proto(&columns(vec![false]), 8, None)
            .expect_err("a misaligned is_closed column must fail closed");
        assert!(err.to_string().contains("is_closed=1"), "{err}");
    }
}
