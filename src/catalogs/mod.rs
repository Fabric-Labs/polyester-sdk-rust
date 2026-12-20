//! Spot / zipper catalog cache for scale lookups.
//!
//! Zipper supply is read through [`Manager::zipped_asset_supply`] and
//! [`Manager::supply_for_zipped_asset_id`] (keyed by `zipped_asset_id`),
//! seeded from the hydrated zipper config. Full enriched zipper config rows
//! are not mutated; use [`Manager::patch_zipper_supply`] from
//! `subscribe_zipped_asset_supply(true)`.

use crate::codecs::scalars::{MAX_PROTOCOL_SCALE, validate_protocol_scale};
use crate::errors::{Error, Result};
use crate::models::{
    DepositWithdrawConfig, PairOrderLimits, PriceBand, ZippedAssetSupplyUpdate,
    supply_status_carries_supply,
};
use crate::realtime::{lock_unpoisoned, read_unpoisoned, write_unpoisoned};
use crate::types::Quantity;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError, RwLock};
use tokio::task::AbortHandle;

mod floor;
mod ladder;

pub use floor::QuantityInput;

/// The contract's code for a market it does not list.
const UNKNOWN_SYMBOL: &str = "ERROR_CODE_UNKNOWN_SYMBOL";
/// The contract's code for a cancel-all naming more than 100 markets.
const CANCEL_SCOPE_TOO_LARGE: &str = "ERROR_CODE_CANCEL_SCOPE_TOO_LARGE";

fn unknown_symbol_message(symbol: &str) -> String {
    format!("unknown symbol {symbol}; call hydrate_catalogs / get_spot_config first")
}

/// An order or trigger refused before sending, as [`Error::Api`] with the
/// contract's code for the same mistake and no violation.
fn order_refusal(code: &str, message: String) -> Error {
    Error::Api {
        message,
        code: code.to_owned(),
        metadata: Vec::new(),
        violations: Vec::new(),
        answer: None,
    }
}

/// An order or trigger call's market name that the spot catalog does not
/// list, refused before sending. Once the loaded catalog lists pairs
/// (`pairs_listed`), the lookup tells the market is not listed: an
/// [`Error::Api`] with `ERROR_CODE_UNKNOWN_SYMBOL` and no violation. Before
/// that, the name may be a market the client has not loaded: an uncoded
/// [`Error::Validation`] with the same message.
fn unknown_symbol_refusal(symbol: &str, pairs_listed: bool) -> Error {
    let message = unknown_symbol_message(symbol);
    if pairs_listed {
        order_refusal(UNKNOWN_SYMBOL, message)
    } else {
        Error::validation(message)
    }
}

fn parse_u32_id(value: Option<&Value>, field: &str) -> Result<u32> {
    let Some(value) = value else {
        return Err(Error::validation(format!("catalog {field} is required")));
    };
    let Some(raw) = value.as_u64() else {
        return Err(Error::validation(format!(
            "catalog {field} must be a positive integer"
        )));
    };
    let id = u32::try_from(raw)
        .map_err(|_| Error::validation(format!("catalog {field} {raw} exceeds u32 range")))?;
    if id == 0 {
        return Err(Error::validation(format!(
            "catalog {field} must be non-zero"
        )));
    }
    Ok(id)
}

fn parse_scale(value: Option<&Value>, field: &str) -> Result<u32> {
    let Some(value) = value else {
        return Err(Error::validation(format!("catalog {field} is required")));
    };
    let Some(raw) = value.as_u64() else {
        return Err(Error::validation(format!(
            "catalog {field} must be a non-negative integer"
        )));
    };
    let scale = u32::try_from(raw).map_err(|_| {
        Error::validation(format!(
            "catalog {field} {raw} exceeds u32 range (max protocol scale {MAX_PROTOCOL_SCALE})"
        ))
    })?;
    validate_protocol_scale(scale)?;
    Ok(scale)
}

fn parse_optional_scale(value: Option<&Value>, field: &str) -> Result<Option<u32>> {
    value
        .map(|value| parse_scale(Some(value), field))
        .transpose()
}

/// Check a spot-config order limit: a non-negative decimal string such as
/// `"5000000"` or `"0.5"`, as the API publishes it.
pub(crate) fn validate_decimal_limit(field: &str, value: &str) -> Result<()> {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, "0"));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if digits(whole) && digits(fraction) {
        Ok(())
    } else {
        Err(Error::validation(format!(
            "spot config {field} must be a decimal string, got {value:?}"
        )))
    }
}

fn parse_decimal_limit(value: Option<&Value>, field: &str) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(limit)) => {
            validate_decimal_limit(field, limit)?;
            Ok(Some(limit.clone()))
        }
        Some(_) => Err(Error::validation(format!(
            "spot config {field} must be a decimal string"
        ))),
    }
}

/// An open-order count; omitted (proto3 zero) reads as 0, "unpublished".
fn parse_open_orders_limit(value: Option<&Value>, field: &str) -> Result<u32> {
    let Some(value) = value else {
        return Ok(0);
    };
    value
        .as_u64()
        .and_then(|raw| u32::try_from(raw).ok())
        .ok_or_else(|| {
            Error::validation(format!(
                "spot config {field} must be an unsigned 32-bit integer"
            ))
        })
}

/// A pair's `price_band`: `None` when absent or null. Its JSON form leaves
/// out a zero field.
fn parse_price_band(value: Option<&Value>) -> Result<Option<PriceBand>> {
    let band = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(band) => band,
    };
    if !band.is_object() {
        return Err(Error::validation(
            "spot config price_band must be an object",
        ));
    }
    let number = |snake: &str, camel: &str| {
        parse_u32_number(field(band, snake, camel), &format!("price_band.{snake}"))
    };
    Ok(Some(PriceBand {
        lower_bps: number("lower_bps", "lowerBps")?,
        upper_bps: number("upper_bps", "upperBps")?,
        reference_window_ms: number("reference_window_ms", "referenceWindowMs")?,
    }))
}

/// An unsigned 32-bit JSON number, or the decimal string proto-JSON may use;
/// 0 when absent.
fn parse_u32_number(value: Option<&Value>, field: &str) -> Result<u32> {
    let parsed = match value {
        None => return Ok(0),
        Some(Value::String(text))
            if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) =>
        {
            text.parse::<u32>().ok()
        }
        Some(value) => value.as_u64().and_then(|raw| u32::try_from(raw).ok()),
    };
    parsed.ok_or_else(|| {
        Error::validation(format!(
            "spot config {field} must be an unsigned 32-bit integer"
        ))
    })
}

fn field<'a>(object: &'a Value, snake: &str, camel: &str) -> Option<&'a Value> {
    object.get(snake).or_else(|| object.get(camel))
}

#[derive(Debug, Default)]
pub struct Manager {
    inner: RwLock<Inner>,
    /// A client's startup loads of these catalogs, stopped when the manager
    /// is dropped (see [`Manager::stop_on_drop`]).
    startup_loads: Mutex<Vec<AbortHandle>>,
}

impl Drop for Manager {
    fn drop(&mut self) {
        let loads = self
            .startup_loads
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        for load in loads.drain(..) {
            load.abort();
        }
    }
}

/// A catalog market and the scales a write encodes with, read together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Market {
    /// The catalog's display symbol (the caller's, trimmed).
    pub symbol: String,
    pub symbol_id: u32,
    pub base_quantity_scale: u32,
    pub quote_quantity_scale: Option<u32>,
}

#[derive(Debug, Default)]
struct Inner {
    symbol_to_id: HashMap<String, u32>,
    id_to_symbol: HashMap<u32, String>,
    id_to_base_scale: HashMap<u32, u32>,
    symbol_to_base_scale: HashMap<String, u32>,
    id_to_quote_scale: HashMap<u32, u32>,
    symbol_to_quote_scale: HashMap<String, u32>,
    id_to_market_data_volume_scale: HashMap<u32, u32>,
    id_to_reference_price_scale: HashMap<u32, u32>,
    id_to_order_limits: HashMap<u32, PairOrderLimits>,
    /// Each pair's `step_size` as the spot config gives it, unchecked: only
    /// [`Manager::floor_quantity_for_symbol`] reads it.
    id_to_step_size: HashMap<u32, Value>,
    /// Each pair's spot config row as given, unchecked: only
    /// [`Manager::preview_ladder`] reads it.
    id_to_pair_row: HashMap<u32, Value>,
    max_open_orders_total: u32,
    asset_to_ledger_id: HashMap<String, u32>,
    asset_to_qty_scale: HashMap<String, u32>,
    zipped_id_to_scale: HashMap<u32, u32>,
    /// Live supply state by `zipped_asset_id` (updated via [`Manager::patch_zipper_supply`]).
    zipped_id_to_supply: HashMap<u32, ZippedAssetSupplyUpdate>,
    orderbook_buckets: HashMap<String, Vec<String>>,
    spot_config: Option<Value>,
    zipper_config: Option<Value>,
}

#[derive(Default)]
struct SpotSnapshot {
    symbol_to_id: HashMap<String, u32>,
    id_to_symbol: HashMap<u32, String>,
    id_to_base_scale: HashMap<u32, u32>,
    symbol_to_base_scale: HashMap<String, u32>,
    id_to_quote_scale: HashMap<u32, u32>,
    symbol_to_quote_scale: HashMap<String, u32>,
    id_to_market_data_volume_scale: HashMap<u32, u32>,
    id_to_reference_price_scale: HashMap<u32, u32>,
    id_to_order_limits: HashMap<u32, PairOrderLimits>,
    /// Each pair's `step_size` as the spot config gives it, unchecked: only
    /// [`Manager::floor_quantity_for_symbol`] reads it.
    id_to_step_size: HashMap<u32, Value>,
    /// Each pair's spot config row as given, unchecked: only
    /// [`Manager::preview_ladder`] reads it.
    id_to_pair_row: HashMap<u32, Value>,
    max_open_orders_total: u32,
    orderbook_buckets: HashMap<String, Vec<String>>,
    spot_config: Value,
}

#[derive(Default)]
struct ZipperSnapshot {
    asset_to_ledger_id: HashMap<String, u32>,
    asset_to_qty_scale: HashMap<String, u32>,
    zipped_id_to_scale: HashMap<u32, u32>,
    /// Each variant's supply state as the config reports it, one entry per
    /// variant, a missing supply included.
    zipped_id_to_supply: HashMap<u32, ZippedAssetSupplyUpdate>,
    zipper_config: Value,
}

/// `n` as plain decimal text with every digit of its shortest round-trip form:
/// `1e-9` reads `0.000000001` and `1.0` reads `1`, as in the Go and Python SDKs.
fn plain_decimal(n: &serde_json::Number) -> String {
    match n.as_f64() {
        Some(value) if !n.is_u64() && !n.is_i64() => format!("{value}"),
        _ => n.to_string(),
    }
}

fn build_spot_snapshot(value: Value) -> Result<SpotSnapshot> {
    let mut snap = SpotSnapshot {
        max_open_orders_total: parse_open_orders_limit(
            field(&value, "max_open_orders_total", "maxOpenOrdersTotal"),
            "max_open_orders_total",
        )?,
        spot_config: value.clone(),
        ..Default::default()
    };
    let markets = value
        .get("pairs")
        .or_else(|| value.get("markets"))
        .and_then(|m| m.as_array());
    let Some(markets) = markets else {
        return Err(Error::validation(
            "catalog spot config must contain a pairs or markets array",
        ));
    };
    let mut asset_volume_scales = HashMap::<String, u32>::new();
    if let Some(assets) = value.get("assets").and_then(Value::as_array) {
        for asset in assets {
            let Some(code) = asset.get("asset").and_then(Value::as_str) else {
                continue;
            };
            if let Some(scale) = parse_optional_scale(
                asset
                    .get("market_data_volume_scale")
                    .or_else(|| asset.get("marketDataVolumeScale")),
                "market_data_volume_scale",
            )? {
                asset_volume_scales.insert(code.to_owned(), scale);
            }
        }
    }
    let mut id_to_symbol = HashMap::<u32, String>::new();
    for m in markets {
        let symbol = m
            .get("symbol")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|symbol| !symbol.is_empty())
            .ok_or_else(|| Error::validation("catalog symbol must be non-empty"))?;
        let symbol_id = parse_u32_id(
            m.get("symbol_id").or_else(|| m.get("symbolId")),
            "symbol_id",
        )?;
        let scale = parse_scale(
            m.get("base_quantity_scale")
                .or_else(|| m.get("baseQuantityScale")),
            "base_quantity_scale",
        )?;
        let quote_scale = parse_optional_scale(
            m.get("quote_quantity_scale")
                .or_else(|| m.get("quoteQuantityScale")),
            "quote_quantity_scale",
        )?;
        if snap.symbol_to_id.contains_key(symbol) {
            return Err(Error::validation(format!(
                "catalog contains duplicate symbol {symbol}"
            )));
        }
        if let Some(existing) = id_to_symbol.get(&symbol_id) {
            return Err(Error::validation(format!(
                "catalog symbol_id {symbol_id} is shared by {existing} and {symbol}"
            )));
        }
        snap.symbol_to_id.insert(symbol.to_owned(), symbol_id);
        snap.symbol_to_base_scale.insert(symbol.to_owned(), scale);
        snap.id_to_base_scale.insert(symbol_id, scale);
        if let Some(quote_scale) = quote_scale {
            snap.symbol_to_quote_scale
                .insert(symbol.to_owned(), quote_scale);
            snap.id_to_quote_scale.insert(symbol_id, quote_scale);
        }
        if let Some(base_asset) = m
            .get("base_asset")
            .or_else(|| m.get("baseAsset"))
            .and_then(Value::as_str)
            && let Some(scale) = asset_volume_scales.get(base_asset)
        {
            snap.id_to_market_data_volume_scale
                .insert(symbol_id, *scale);
        }
        if let Some(reference_scale) = parse_optional_scale(
            m.get("reference_price_scale")
                .or_else(|| m.get("referencePriceScale")),
            "reference_price_scale",
        )? {
            snap.id_to_reference_price_scale
                .insert(symbol_id, reference_scale);
        }
        snap.id_to_order_limits.insert(
            symbol_id,
            PairOrderLimits {
                symbol: symbol.to_owned(),
                symbol_id,
                max_limit_qty_base: parse_decimal_limit(
                    field(m, "max_limit_qty_base", "maxLimitQtyBase"),
                    "max_limit_qty_base",
                )?,
                max_market_qty_base: parse_decimal_limit(
                    field(m, "max_market_qty_base", "maxMarketQtyBase"),
                    "max_market_qty_base",
                )?,
                max_order_notional_quote: parse_decimal_limit(
                    field(m, "max_order_notional_quote", "maxOrderNotionalQuote"),
                    "max_order_notional_quote",
                )?,
                max_market_notional_quote: parse_decimal_limit(
                    field(m, "max_market_notional_quote", "maxMarketNotionalQuote"),
                    "max_market_notional_quote",
                )?,
                max_open_orders_per_pair: parse_open_orders_limit(
                    field(m, "max_open_orders_per_pair", "maxOpenOrdersPerPair"),
                    "max_open_orders_per_pair",
                )?,
                price_band: parse_price_band(field(m, "price_band", "priceBand"))?,
            },
        );
        // Optional catalog minima/tick/step fields are not checked here.
        // Venue admission owns those checks; zero-valued optional minima must
        // not block hydration of otherwise valid spot rows. The step is kept
        // as given, for the opt-in `floor_quantity_for_symbol` to check. A
        // null `step_size` is absent, so `stepSize` is read, as the Go and
        // Python SDKs read it.
        let step = m
            .get("step_size")
            .filter(|step| !step.is_null())
            .or_else(|| m.get("stepSize"));
        if let Some(step) = step {
            snap.id_to_step_size.insert(symbol_id, step.clone());
        }
        snap.id_to_pair_row.insert(symbol_id, m.clone());
        id_to_symbol.insert(symbol_id, symbol.to_owned());
        snap.id_to_symbol.insert(symbol_id, symbol.to_owned());
        // The API sends them under `marketdata`, as `orderbookPriceBuckets`.
        let marketdata = m.get("marketdata").or_else(|| m.get("marketData"));
        let buckets = m
            .get("orderbook_price_buckets")
            .or_else(|| m.get("orderbookPriceBuckets"))
            .or_else(|| marketdata.and_then(|md| md.get("orderbook_price_buckets")))
            .or_else(|| marketdata.and_then(|md| md.get("orderbookPriceBuckets")))
            .and_then(|b| b.as_array());
        if let Some(buckets) = buckets {
            let list: Vec<String> = buckets
                .iter()
                .filter_map(|b| match b {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(plain_decimal(n)),
                    _ => None,
                })
                .collect();
            if !list.is_empty() {
                snap.orderbook_buckets.insert(symbol.to_owned(), list);
            }
        }
    }
    if snap.symbol_to_base_scale.is_empty() {
        return Err(Error::validation(
            "catalog spot config contains no usable markets",
        ));
    }
    Ok(snap)
}

fn build_zipper_snapshot(value: Value) -> Result<ZipperSnapshot> {
    let mut snap = ZipperSnapshot {
        zipper_config: value.clone(),
        ..Default::default()
    };
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::validation("catalog zipper config must contain an assets array"))?;
    let mut ledger_id_to_asset = HashMap::<u32, String>::new();
    let mut zipped_id_to_asset = HashMap::<u32, String>::new();
    for a in assets {
        let sym = a
            .get("asset")
            .or_else(|| a.get("symbol"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|asset| !asset.is_empty())
            .ok_or_else(|| Error::validation("catalog asset must be non-empty"))?;
        let ledger_id = parse_u32_id(
            a.get("ledger_id").or_else(|| a.get("ledgerId")),
            "ledger_id",
        )?;
        let scale = parse_scale(
            a.get("quantity_scale").or_else(|| a.get("quantityScale")),
            "quantity_scale",
        )?;
        if snap.asset_to_ledger_id.contains_key(sym) {
            return Err(Error::validation(format!(
                "catalog contains duplicate asset {sym}"
            )));
        }
        if let Some(existing) = ledger_id_to_asset.get(&ledger_id) {
            return Err(Error::validation(format!(
                "catalog ledger_id {ledger_id} is shared by {existing} and {sym}"
            )));
        }
        snap.asset_to_ledger_id.insert(sym.to_owned(), ledger_id);
        snap.asset_to_qty_scale.insert(sym.to_owned(), scale);
        ledger_id_to_asset.insert(ledger_id, sym.to_owned());

        if let Some(variants) = a.get("variants").and_then(Value::as_array) {
            for variant in variants {
                let zipped_id = parse_u32_id(
                    variant
                        .get("zipped_asset_id")
                        .or_else(|| variant.get("zippedAssetId")),
                    "zipped_asset_id",
                )?;
                if let Some(existing) = zipped_id_to_asset.get(&zipped_id) {
                    return Err(Error::validation(format!(
                        "catalog zipped_asset_id {zipped_id} is shared by {existing} and {sym}"
                    )));
                }
                if snap.zipped_id_to_scale.insert(zipped_id, scale).is_some() {
                    return Err(Error::validation(format!(
                        "catalog contains duplicate zipped_asset_id {zipped_id}"
                    )));
                }
                zipped_id_to_asset.insert(zipped_id, sym.to_owned());
                snap.zipped_id_to_supply
                    .insert(zipped_id, variant_supply(zipped_id, variant)?);
            }
        }
    }
    if snap.asset_to_qty_scale.is_empty() {
        return Err(Error::validation(
            "catalog zipper config contains no usable assets",
        ));
    }
    Ok(snap)
}

/// A config variant's supply state. The supply and its observation time are
/// kept only while the status is available or stale (`supply_status` or
/// `supplyStatus`, in any case); a variant without such a status has no known
/// supply, whatever `supply` holds. An available or stale supply without a
/// readable observation time is an [`Error::ResponseContract`], as the
/// contract sets the time of every such supply.
fn variant_supply(zipped_asset_id: u32, variant: &Value) -> Result<ZippedAssetSupplyUpdate> {
    let status = variant
        .get("supply_status")
        .or_else(|| variant.get("supplyStatus"))
        .and_then(Value::as_str)
        .map(|status| status.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !supply_status_carries_supply(&status) {
        return Ok(ZippedAssetSupplyUpdate {
            zipped_asset_id,
            status,
            ..Default::default()
        });
    }
    let supply = variant
        .get("supply")
        .and_then(Value::as_str)
        .filter(|supply| !supply.is_empty())
        .map(str::to_owned);
    let observed_at: buffa_types::google::protobuf::Timestamp = variant
        .get("supply_observed_at")
        .or_else(|| variant.get("supplyObservedAt"))
        .filter(|observed_at| !observed_at.is_null())
        .and_then(|observed_at| serde_json::from_value(observed_at.clone()).ok())
        .ok_or_else(|| {
            Error::response_contract(
                "GetDepositWithdrawConfig",
                format!(
                    "{status} supply of zipped asset {zipped_asset_id} has no observation time"
                ),
            )
        })?;
    Ok(ZippedAssetSupplyUpdate {
        zipped_asset_id,
        observed_at: Some(observed_at),
        supply,
        status,
    })
}

impl Manager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Stops `load`, a client's startup load of these catalogs, when the
    /// manager is dropped: once nothing holds the client's catalogs any more,
    /// nothing could wait for the load.
    pub(crate) fn stop_on_drop(&self, load: AbortHandle) {
        lock_unpoisoned(&self.startup_loads).push(load);
    }

    /// True once both the spot and the zipper (funding) snapshots are
    /// installed.
    pub fn is_ready(&self) -> bool {
        let inner = read_unpoisoned(&self.inner);
        inner.spot_config.is_some() && inner.zipper_config.is_some()
    }

    /// True once a validated spot snapshot, which spot trading needs, is
    /// installed.
    pub fn is_spot_ready(&self) -> bool {
        read_unpoisoned(&self.inner).spot_config.is_some()
    }

    /// True once a validated zipper (funding, deposit/withdraw) snapshot is
    /// installed.
    pub fn is_funding_ready(&self) -> bool {
        read_unpoisoned(&self.inner).zipper_config.is_some()
    }

    /// Validate and install spot config atomically (no partial row mutation).
    pub fn hydrate_spot_config_json(&self, value: Value) -> Result<()> {
        let snap = build_spot_snapshot(value)?;
        let mut inner = write_unpoisoned(&self.inner);
        apply_spot(&mut inner, snap);
        Ok(())
    }

    /// Typed Zipper hydrate — consumers do not need a direct `serde_json` dependency.
    pub fn hydrate_zipper_config(&self, config: &DepositWithdrawConfig) -> Result<()> {
        let value = serde_json::to_value(config)
            .map_err(|e| Error::validation(format!("catalog zipper encode failed: {e}")))?;
        self.hydrate_zipper_config_json(value)
    }

    /// Validate and install zipper config atomically (no partial row mutation).
    pub fn hydrate_zipper_config_json(&self, value: Value) -> Result<()> {
        let snap = build_zipper_snapshot(value)?;
        let mut inner = write_unpoisoned(&self.inner);
        apply_zipper(&mut inner, snap);
        Ok(())
    }

    /// Validate spot + zipper, then commit both under one write lock.
    ///
    /// On any validation error neither catalog is mutated.
    pub fn hydrate_spot_and_zipper_json(&self, spot: Value, zipper: Value) -> Result<()> {
        let spot_snap = build_spot_snapshot(spot)?;
        let zipper_snap = build_zipper_snapshot(zipper)?;
        let mut inner = write_unpoisoned(&self.inner);
        apply_spot(&mut inner, spot_snap);
        apply_zipper(&mut inner, zipper_snap);
        Ok(())
    }

    pub fn symbol_id_for_symbol(&self, symbol: &str) -> Option<u32> {
        read_unpoisoned(&self.inner)
            .symbol_to_id
            .get(symbol)
            .copied()
    }

    /// Reverse lookup for a Connect `symbol_id`. Zero and unknown IDs return `None`.
    pub fn symbol_for_symbol_id(&self, symbol_id: u32) -> Option<String> {
        if symbol_id == 0 {
            return None;
        }
        read_unpoisoned(&self.inner)
            .id_to_symbol
            .get(&symbol_id)
            .cloned()
    }

    /// Display symbol for `symbol_id`, or `""` when the catalog has no row.
    pub fn display_symbol(&self, symbol_id: u32) -> String {
        self.symbol_for_symbol_id(symbol_id).unwrap_or_default()
    }

    /// Resolve a required display symbol to a Connect `symbol_id`. Fails closed.
    pub fn require_symbol_id(&self, symbol: &str) -> Result<u32> {
        self.symbol_id_or(symbol, |symbol| {
            Error::validation(unknown_symbol_message(symbol))
        })
    }

    /// [`Self::require_symbol_id`] for an order or trigger call: a name the
    /// catalog does not list is refused with [`Self::unknown_order_symbol`].
    pub(crate) fn require_order_symbol_id(&self, symbol: &str) -> Result<u32> {
        self.symbol_id_or(symbol, |symbol| self.unknown_order_symbol(symbol))
    }

    /// An order or trigger call's refusal of a market name the catalog does
    /// not list: coded `ERROR_CODE_UNKNOWN_SYMBOL` only once the loaded spot
    /// catalog lists pairs, uncoded before (see [`unknown_symbol_refusal`]).
    pub(crate) fn unknown_order_symbol(&self, symbol: &str) -> Error {
        let pairs_listed = !read_unpoisoned(&self.inner).symbol_to_id.is_empty();
        unknown_symbol_refusal(symbol, pairs_listed)
    }

    fn symbol_id_or(&self, symbol: &str, unknown: impl Fn(&str) -> Error) -> Result<u32> {
        let Some(symbol) = Self::normalize_raw_symbol_filter(Some(symbol)) else {
            return Err(Error::validation("symbol must be non-empty"));
        };
        self.symbol_id_for_symbol(&symbol)
            .ok_or_else(|| unknown(&symbol))
    }

    /// Resolve a display symbol to its market for a write. The symbol is
    /// trimmed once and the ID and scales come from the same catalog read, so
    /// a quantity is always checked against the market that is sent. Fails
    /// closed: a name the catalog does not list is refused with
    /// [`Self::unknown_order_symbol`].
    pub(crate) fn require_market(&self, symbol: &str) -> Result<Market> {
        let Some(symbol) = Self::normalize_raw_symbol_filter(Some(symbol)) else {
            return Err(Error::validation("symbol must be non-empty"));
        };
        let inner = read_unpoisoned(&self.inner);
        let Some(symbol_id) = inner.symbol_to_id.get(&symbol).copied() else {
            return Err(unknown_symbol_refusal(
                &symbol,
                !inner.symbol_to_id.is_empty(),
            ));
        };
        let Some(base_quantity_scale) = inner.id_to_base_scale.get(&symbol_id).copied() else {
            return Err(Error::validation(format!(
                "quantity scale for {symbol:?} is unavailable; await client.wait_for_catalogs() before placing orders"
            )));
        };
        let quote_quantity_scale = inner.id_to_quote_scale.get(&symbol_id).copied();
        Ok(Market {
            symbol,
            symbol_id,
            base_quantity_scale,
            quote_quantity_scale,
        })
    }

    /// The market an order names by display symbol, by Connect ID, or by both.
    ///
    /// An empty `symbol` with a `symbol_id` names the market by ID; both set
    /// must name the same market.
    pub(crate) fn require_order_market(
        &self,
        symbol: &str,
        symbol_id: Option<u32>,
    ) -> Result<Market> {
        let Some(symbol_id) = symbol_id else {
            return self.require_market(symbol);
        };
        if symbol_id == 0 {
            return Err(Error::validation(
                "symbol_id must be non-zero when supplied",
            ));
        }
        let Some(canonical) = self.symbol_for_symbol_id(symbol_id) else {
            return Err(Error::validation(format!(
                "unknown symbol_id {symbol_id}; call hydrate_catalogs / get_spot_config first"
            )));
        };
        if let Some(named) = Self::normalize_raw_symbol_filter(Some(symbol))
            && named != canonical
        {
            return Err(Error::validation(format!(
                "symbol {named:?} does not match symbol_id {symbol_id} ({canonical})"
            )));
        }
        self.require_market(&canonical)
    }

    /// Optional Connect symbol filter. Omitted (`None`) stays `0` (all
    /// symbols). A supplied display symbol is resolved and fails closed; a
    /// blank one is refused, never read as every market.
    pub fn optional_symbol_id(&self, symbol: Option<&str>, symbol_id: Option<u32>) -> Result<u32> {
        self.optional_symbol_id_with(symbol, symbol_id, |symbol| self.require_symbol_id(symbol))
    }

    /// [`Self::optional_symbol_id`] for an order or trigger call: a name the
    /// catalog does not list is refused with
    /// [`Self::unknown_order_symbol`].
    pub(crate) fn optional_order_symbol_id(
        &self,
        symbol: Option<&str>,
        symbol_id: Option<u32>,
    ) -> Result<u32> {
        self.optional_symbol_id_with(symbol, symbol_id, |symbol| {
            self.require_order_symbol_id(symbol)
        })
    }

    fn optional_symbol_id_with(
        &self,
        symbol: Option<&str>,
        symbol_id: Option<u32>,
        resolve: impl Fn(&str) -> Result<u32>,
    ) -> Result<u32> {
        Self::check_optional_symbol(symbol)?;
        match (Self::normalize_raw_symbol_filter(symbol), symbol_id) {
            (None, None) => Ok(0),
            (_, Some(0)) => Err(Error::validation(
                "symbol_id must be non-zero when explicitly supplied",
            )),
            (Some(_), Some(_)) => Err(Error::validation(
                "request accepts symbol or symbol_id, not both",
            )),
            (None, Some(symbol_id)) => Ok(symbol_id),
            (Some(symbol), None) => resolve(&symbol),
        }
    }

    /// Refuse a supplied but blank (empty or whitespace-only) market name for
    /// an optional market filter: it would resolve to no market and so match
    /// every market. Leave it `None` for every market. It needs no catalogs,
    /// so a call checks it before waiting for them.
    pub(crate) fn check_optional_symbol(symbol: Option<&str>) -> Result<()> {
        if symbol.is_some_and(|symbol| symbol.trim().is_empty()) {
            return Err(Error::validation(
                "symbol must not be blank; leave it None to match every market",
            ));
        }
        Ok(())
    }

    /// Refuse a market name given with a market ID when the two name different
    /// markets: the catalog maps the name to another ID, or names the ID
    /// differently. Without a loaded spot catalog nothing can check the two,
    /// so any name with an ID is refused. With one, a name and an ID it
    /// doesn't know pass, so the ID is sent as before. An empty name passes.
    pub(crate) fn require_symbol_matches_id(
        &self,
        symbol: Option<&str>,
        symbol_id: u32,
        label: &str,
    ) -> Result<()> {
        let Some(symbol) = Self::normalize_raw_symbol_filter(symbol) else {
            return Ok(());
        };
        if !self.is_spot_ready() {
            return Err(Error::validation(format!(
                "{label} cannot check symbol {symbol:?} against symbol_id {symbol_id} \
                 without loaded catalogs: pass symbol or symbol_id, not both, or load \
                 the catalogs first"
            )));
        }
        let canonical = self.symbol_for_symbol_id(symbol_id);
        let named = self.symbol_id_for_symbol(&symbol);
        if canonical.as_deref().is_none_or(|name| name == symbol)
            && named.is_none_or(|id| id == symbol_id)
        {
            return Ok(());
        }
        let mut msg =
            format!("{label} symbol mismatch: {symbol:?} does not match symbol_id {symbol_id}");
        if let Some(canonical) = canonical {
            msg.push_str(&format!(" ({canonical})"));
        }
        Err(Error::validation(msg))
    }

    /// Required Connect `symbol_id` from display `symbol` and/or numeric id.
    pub fn required_symbol_id(
        &self,
        symbol: Option<&str>,
        symbol_id: Option<u32>,
        label: &str,
    ) -> Result<u32> {
        self.required_symbol_id_with(symbol, symbol_id, label, |symbol| {
            self.require_symbol_id(symbol)
        })
    }

    /// [`Self::required_symbol_id`] for an order or trigger call: a name the
    /// catalog does not list is refused with
    /// [`Self::unknown_order_symbol`].
    pub(crate) fn required_order_symbol_id(
        &self,
        symbol: Option<&str>,
        symbol_id: Option<u32>,
        label: &str,
    ) -> Result<u32> {
        self.required_symbol_id_with(symbol, symbol_id, label, |symbol| {
            self.require_order_symbol_id(symbol)
        })
    }

    fn required_symbol_id_with(
        &self,
        symbol: Option<&str>,
        symbol_id: Option<u32>,
        label: &str,
        resolve: impl Fn(&str) -> Result<u32>,
    ) -> Result<u32> {
        match (Self::normalize_raw_symbol_filter(symbol), symbol_id) {
            (None, None) => Err(Error::validation(format!(
                "{label} requires symbol or symbol_id"
            ))),
            (_, Some(0)) => Err(Error::validation(
                "symbol_id must be non-zero when explicitly supplied",
            )),
            (Some(_), Some(_)) => Err(Error::validation(format!(
                "{label} accepts symbol or symbol_id, not both"
            ))),
            (None, Some(symbol_id)) => Ok(symbol_id),
            (Some(symbol), None) => resolve(&symbol),
        }
    }

    /// Resolve a list of display symbols to Connect `symbol_id`s. Fails closed.
    pub fn resolve_symbol_ids(&self, symbols: Option<&[String]>) -> Result<Vec<u32>> {
        Self::normalize_raw_symbol_filters(symbols)
            .into_iter()
            .map(|symbol| self.require_symbol_id(&symbol))
            .collect()
    }

    /// Resolve cancel-all Connect `symbol_ids`.
    ///
    /// Empty means all symbols. Duplicates are ignored. At most 100 positive IDs
    /// are accepted: more are refused as [`Error::Api`] with
    /// `ERROR_CODE_CANCEL_SCOPE_TOO_LARGE` and the violation `symbol_ids` (rule
    /// `repeated.max_items`), then an ID of 0 with
    /// `ERROR_CODE_VALIDATION_ERROR` and the violation `symbol_ids[i]` (rule
    /// `uint32.gt`), `i` its index among the IDs sent, and a name the catalog does not
    /// list with `ERROR_CODE_UNKNOWN_SYMBOL` once the loaded catalog lists
    /// pairs (uncoded before), the contract's codes for the same mistakes.
    /// `symbol`, `symbols`, and `symbol_ids` are mutually exclusive once any
    /// of them selects at least one pair.
    pub fn resolve_cancel_all_symbol_ids(
        &self,
        symbol: Option<&str>,
        symbols: Option<&[String]>,
        symbol_ids: Option<&[u32]>,
        label: &str,
    ) -> Result<Vec<u32>> {
        const MAX_CANCEL_ALL_SYMBOL_IDS: usize = 100;
        let normalized_symbol = Self::normalize_raw_symbol_filter(symbol);
        let normalized_symbols = Self::normalize_raw_symbol_filters(symbols);
        let raw_ids = symbol_ids.unwrap_or_default();
        let selected = usize::from(normalized_symbol.is_some())
            + usize::from(!normalized_symbols.is_empty())
            + usize::from(!raw_ids.is_empty());
        if selected > 1 {
            return Err(Error::validation(format!(
                "{label} accepts only one of symbol, symbols, or symbol_ids"
            )));
        }

        let mut resolved = Vec::new();
        if !raw_ids.is_empty() {
            resolved.extend_from_slice(raw_ids);
        } else if let Some(symbol) = normalized_symbol {
            resolved.push(self.require_order_symbol_id(&symbol)?);
        } else {
            for symbol in &normalized_symbols {
                resolved.push(self.require_order_symbol_id(symbol)?);
            }
        }

        let mut unique = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for id in resolved {
            if seen.insert(id) {
                unique.push(id);
            }
        }
        // The scope's size has its own code, which answers before a zero ID.
        if unique.len() > MAX_CANCEL_ALL_SYMBOL_IDS {
            // The server's violation: `symbol_ids`, rule `repeated.max_items`.
            return Err(crate::services::violation_text::refusal(
                CANCEL_SCOPE_TOO_LARGE,
                "symbol_ids",
                "repeated.max_items",
                format!("{label} accepts at most {MAX_CANCEL_ALL_SYMBOL_IDS} symbol_ids"),
                crate::services::violation_text::max_items(MAX_CANCEL_ALL_SYMBOL_IDS),
            ));
        }
        // The contract's `uint32.gt` rule on each ID, named at the zero's
        // index among the IDs sent, each sent once.
        if let Some(index) = unique.iter().position(|id| *id == 0) {
            return Err(crate::services::violation_text::rule_refusal(
                format!("symbol_ids[{index}]"),
                "uint32.gt",
                format!("{label} symbol_ids must be positive"),
                crate::services::violation_text::greater_than(0),
            ));
        }
        Ok(unique)
    }

    /// Trim an optional display symbol before catalog resolution.
    ///
    /// Empty/whitespace values remain omitted. These helpers only normalize
    /// caller-facing display symbols; do not assign the result onto Connect
    /// `symbol` fields that no longer exist. Resolve via
    /// [`Self::symbol_id_for_symbol`] / [`Self::require_symbol_id`] instead.
    pub fn normalize_raw_symbol_filter(symbol: Option<&str>) -> Option<String> {
        symbol
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| value.to_owned())
    }

    /// Trim a list of display symbols (omit empty entries) before catalog resolution.
    pub fn normalize_raw_symbol_filters(symbols: Option<&[String]>) -> Vec<String> {
        symbols
            .unwrap_or_default()
            .iter()
            .filter_map(|symbol| Self::normalize_raw_symbol_filter(Some(symbol)))
            .collect()
    }

    /// Returns the pair base quantity scale, or `None` when unknown/unhydrated.
    ///
    /// Never invents scale 8 for missing symbols — callers that need a decode
    /// fallback must choose it explicitly.
    pub fn base_quantity_scale_for_symbol(&self, symbol: &str) -> Option<u32> {
        read_unpoisoned(&self.inner)
            .symbol_to_base_scale
            .get(symbol)
            .copied()
    }

    pub fn base_quantity_scale_for_symbol_id(&self, id: u32) -> Option<u32> {
        read_unpoisoned(&self.inner)
            .id_to_base_scale
            .get(&id)
            .copied()
    }

    /// The pair's base quantity scale and display symbol from one read of the
    /// catalog, so a reload never pairs one row's scale with another's
    /// symbol. `None` when the scale is unknown or unhydrated.
    pub fn base_quantity_scale_and_symbol_for_symbol_id(
        &self,
        id: u32,
    ) -> Option<(u32, Option<String>)> {
        let inner = read_unpoisoned(&self.inner);
        let scale = inner.id_to_base_scale.get(&id).copied()?;
        Some((scale, inner.id_to_symbol.get(&id).cloned()))
    }

    /// Returns the pair quote quantity scale, or `None` when unknown/unhydrated.
    ///
    /// Quote-debit budgets must use this scale. Callers must not infer it from
    /// the base quantity scale or from the quote asset's display decimals.
    pub fn quote_quantity_scale_for_symbol(&self, symbol: &str) -> Option<u32> {
        read_unpoisoned(&self.inner)
            .symbol_to_quote_scale
            .get(symbol)
            .copied()
    }

    pub fn quote_quantity_scale_for_symbol_id(&self, id: u32) -> Option<u32> {
        read_unpoisoned(&self.inner)
            .id_to_quote_scale
            .get(&id)
            .copied()
    }

    /// Base-asset scale for public candle and market-overview base volume.
    ///
    /// `Some(0)` is a valid whole-unit scale. `None` means the catalog did not
    /// include `market_data_volume_scale` for the pair's base asset.
    pub fn market_data_volume_scale_for_symbol_id(&self, id: u32) -> Option<u32> {
        read_unpoisoned(&self.inner)
            .id_to_market_data_volume_scale
            .get(&id)
            .copied()
    }

    /// Per-order and open-order limits of a pair, or `None` when the symbol
    /// is unknown or the spot catalog is not hydrated.
    pub fn pair_order_limits_for_symbol(&self, symbol: &str) -> Option<PairOrderLimits> {
        let inner = read_unpoisoned(&self.inner);
        let id = inner.symbol_to_id.get(symbol)?;
        inner.id_to_order_limits.get(id).cloned()
    }

    /// [`Self::pair_order_limits_for_symbol`] by Connect `symbol_id`.
    pub fn pair_order_limits_for_symbol_id(&self, id: u32) -> Option<PairOrderLimits> {
        read_unpoisoned(&self.inner)
            .id_to_order_limits
            .get(&id)
            .cloned()
    }

    /// `qty` rounded down onto the pair's quantity grid, as a base
    /// [`Quantity`] bound to the pair.
    ///
    /// The grid is the pair's `base_quantity_scale` and `step_size` from the
    /// loaded spot config: the result is the largest multiple of the step,
    /// in whole units of the scale, that is not larger than `qty`, so it is
    /// less than one step below it. Digits past the scale are dropped, never
    /// rounded up, with exact integer arithmetic; a value already on the
    /// grid comes back unchanged. A scale of 0 is valid.
    ///
    /// `qty` is a decimal string, a [`Decimal`](rust_decimal::Decimal) or a
    /// base `&Quantity` (an order's `cum_qty`, say; one without a scale is in
    /// the pair's units), see [`QuantityInput`]. The result carries the
    /// pair's scale, symbol and symbol ID, so an order's `quantity` takes it
    /// as it is and an order on another pair refuses it.
    ///
    /// Flooring is opt-in: the order calls never round, so a quantity with
    /// more decimals than the scale is still refused where it is built, and
    /// one off the step is sent for the server to refuse. This checks
    /// neither balance nor minimum order size or notional.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`], with no code and nothing sent, naming the field
    /// it refuses, when:
    ///
    /// - the spot config is not loaded (await
    ///   [`crate::Client::wait_for_catalogs`] first), or does not list
    ///   `symbol`;
    /// - the pair's `base_quantity_scale` or `step_size` is missing, or the
    ///   step is not a positive decimal or not a whole number of units of the
    ///   scale;
    /// - `qty` is negative, not a decimal, above the int64 range in units of
    ///   the scale, or a `Quantity` of another pair or a quote amount;
    /// - the result would be zero: `qty` is smaller than one step.
    ///
    /// # Example
    ///
    /// ```
    /// # fn main() -> polyester::errors::Result<()> {
    /// let catalogs = polyester::catalogs::Manager::new();
    /// catalogs.hydrate_spot_config_json(serde_json::json!({
    ///     "pairs": [{
    ///         "symbol": "DOGE-USDT",
    ///         "symbol_id": 7,
    ///         "base_quantity_scale": 8,
    ///         "step_size": "0.000001",
    ///     }]
    /// }))?;
    ///
    /// let qty = catalogs.floor_quantity_for_symbol("DOGE-USDT", "123.45678912")?;
    /// assert_eq!(qty.format(None)?, "123.456789");
    /// assert_eq!(qty.symbol(), Some("DOGE-USDT"));
    ///
    /// // Less than one step floors to zero, which is refused.
    /// assert!(catalogs.floor_quantity_for_symbol("DOGE-USDT", "0.0000009").is_err());
    /// # Ok(())
    /// # }
    /// ```
    pub fn floor_quantity_for_symbol<'a>(
        &self,
        symbol: &str,
        qty: impl Into<QuantityInput<'a>>,
    ) -> Result<Quantity> {
        let qty = qty.into();
        let (symbol, symbol_id, scale, step) = {
            let inner = read_unpoisoned(&self.inner);
            if inner.spot_config.is_none() {
                return Err(Error::validation(
                    "spot catalog is not loaded; await client.wait_for_catalogs() \
                     before flooring a quantity",
                ));
            }
            let Some(symbol) = Self::normalize_raw_symbol_filter(Some(symbol)) else {
                return Err(Error::validation("symbol must be non-empty"));
            };
            let Some(&symbol_id) = inner.symbol_to_id.get(&symbol) else {
                return Err(Error::validation(format!(
                    "symbol {symbol:?} is not in the loaded spot catalog"
                )));
            };
            let scale = inner
                .id_to_base_scale
                .get(&symbol_id)
                .copied()
                .ok_or_else(|| {
                    Error::validation(format!(
                        "catalog base_quantity_scale for {symbol:?} is missing"
                    ))
                })?;
            let step = inner.id_to_step_size.get(&symbol_id).cloned();
            (symbol, symbol_id, scale, step)
        };
        floor::floor_onto_grid(&symbol, symbol_id, scale, step.as_ref(), qty)
    }

    /// A ladder create's levels as the Triggers API would place them: each
    /// level's price and its whole number of the pair's steps, from the
    /// lowest price to the highest. Nothing is sent.
    ///
    /// `params` is a [`crate::models::CreateTriggerType::Ladder`] create:
    /// its `symbol`, `qty`, `ladder_distribution`, and either its
    /// `ladder_prices` or its `ladder_price_min`, `ladder_price_max` and
    /// `ladder_levels`. A range's level `i` is `floor(i * span / (levels -
    /// 1))` of the pair's ticks above the minimum. The quantity is split in
    /// whole steps with
    /// [`LadderSizeDistribution::split_lots`](crate::models::LadderSizeDistribution::split_lots),
    /// exactly as the contract rounds it: floor each level's share, then the
    /// largest remainders take one step each, the higher price first on a
    /// tie.
    ///
    /// The server still decides: it checks each level for admission too
    /// (balance, open-order limits, price bands), and a catalog older than
    /// the server's may differ.
    ///
    /// # Errors
    ///
    /// [`Error::Validation`], naming what it refuses, when:
    ///
    /// - the spot config is not loaded or does not list `symbol`, or the
    ///   pair's `base_quantity_scale`, `step_size` or `tick_size` is missing
    ///   or malformed.
    /// - `ladder_distribution` is `None` or one the contract refuses (see
    ///   [`LadderSizeDistribution::split_lots`](crate::models::LadderSizeDistribution::split_lots)).
    /// - a price is not positive, not on the pair's tick size, or the prices
    ///   do not increase strictly. A range has no levels or fewer ticks than
    ///   its levels need.
    /// - `qty` is not a positive whole number of the pair's `step_size` (an
    ///   off-step total).
    /// - a level gets no step, or its quantity is below the pair's
    ///   `min_qty_base`, or its quantity times its price is below the pair's
    ///   `min_notional_quote`. The message names the level, zero-based from
    ///   the lowest price, as the API's `level_index` does.
    ///
    /// # Example
    ///
    /// ```
    /// use polyester::models::{
    ///     CreateOrderType, CreateSide, CreateTriggerParams, CreateTriggerType,
    ///     LadderSizeDistribution,
    /// };
    /// use polyester::{Price, Quantity};
    ///
    /// # fn main() -> polyester::errors::Result<()> {
    /// let catalogs = polyester::catalogs::Manager::new();
    /// catalogs.hydrate_spot_config_json(serde_json::json!({
    ///     "pairs": [{
    ///         "symbol": "BTC-USDT",
    ///         "symbol_id": 1,
    ///         "base_quantity_scale": 8,
    ///         "step_size": "0.001",
    ///         "tick_size": "0.01",
    ///         "min_qty_base": "0.001",
    ///         "min_notional_quote": "10",
    ///     }]
    /// }))?;
    ///
    /// let qty = Quantity::from_decimal_str("0.008", 8, None, None)?;
    /// let mut params = CreateTriggerParams::new(
    ///     "BTC-USDT",
    ///     CreateTriggerType::Ladder,
    ///     CreateSide::Buy,
    ///     CreateOrderType::Limit,
    ///     qty,
    /// );
    /// params.ladder_price_min = Some(Price::from_decimal_str("59000", None)?);
    /// params.ladder_price_max = Some(Price::from_decimal_str("61000", None)?);
    /// params.ladder_levels = Some(3);
    /// params.ladder_distribution = Some(LadderSizeDistribution::Even);
    ///
    /// let levels = catalogs.preview_ladder(&params)?;
    /// let qtys: Vec<String> = levels
    ///     .iter()
    ///     .map(|level| level.qty.format(None))
    ///     .collect::<Result<_, _>>()?;
    /// assert_eq!(qtys, ["0.002", "0.003", "0.003"]);
    /// assert_eq!(levels[1].price.as_ticks(), 60_000_000_000_000);
    /// # Ok(())
    /// # }
    /// ```
    pub fn preview_ladder(
        &self,
        params: &crate::models::CreateTriggerParams,
    ) -> Result<Vec<crate::models::LadderLevel>> {
        let (symbol, symbol_id, scale, step, row) = {
            let inner = read_unpoisoned(&self.inner);
            if inner.spot_config.is_none() {
                return Err(Error::validation(
                    "spot catalog is not loaded; await client.wait_for_catalogs() \
                     before previewing a ladder",
                ));
            }
            let Some(symbol) = Self::normalize_raw_symbol_filter(Some(&params.symbol)) else {
                return Err(Error::validation("symbol must be non-empty"));
            };
            let Some(&symbol_id) = inner.symbol_to_id.get(&symbol) else {
                return Err(Error::validation(format!(
                    "symbol {symbol:?} is not in the loaded spot catalog"
                )));
            };
            let scale = inner
                .id_to_base_scale
                .get(&symbol_id)
                .copied()
                .ok_or_else(|| {
                    Error::validation(format!(
                        "catalog base_quantity_scale for {symbol:?} is missing"
                    ))
                })?;
            let step = inner.id_to_step_size.get(&symbol_id).cloned();
            let row = inner
                .id_to_pair_row
                .get(&symbol_id)
                .cloned()
                .unwrap_or(Value::Null);
            (symbol, symbol_id, scale, step, row)
        };
        ladder::preview(&row, &symbol, symbol_id, scale, step.as_ref(), params)
    }

    /// Default resting-order (GTC and GTD) limit for a typical account across
    /// all pairs: `Some(0)` when unpublished, `None` before the spot catalog
    /// is hydrated. An account may have a lower limit of its own.
    pub fn max_open_orders_total(&self) -> Option<u32> {
        let inner = read_unpoisoned(&self.inner);
        inner
            .spot_config
            .is_some()
            .then_some(inner.max_open_orders_total)
    }

    /// Pair scale for composite reference-candle prices. Primary prices use the fixed price scale 9.
    pub fn reference_price_scale_for_symbol_id(&self, id: u32) -> Option<u32> {
        read_unpoisoned(&self.inner)
            .id_to_reference_price_scale
            .get(&id)
            .copied()
    }

    pub fn quantity_scale_for_zipped_asset_id(&self, id: u32) -> Option<u32> {
        read_unpoisoned(&self.inner)
            .zipped_id_to_scale
            .get(&id)
            .copied()
    }

    pub fn orderbook_price_buckets_for_symbol(&self, symbol: &str) -> Vec<String> {
        read_unpoisoned(&self.inner)
            .orderbook_buckets
            .get(symbol)
            .cloned()
            .unwrap_or_default()
    }

    /// The asset's ledger ID from the funding (zipper) config.
    ///
    /// `None` means either that the funding config has not loaded (yet, or
    /// its load failed) or that it does not know the asset; this does not
    /// wait. Await [`crate::Client::wait_for_funding_catalog`] first to tell
    /// the two apart.
    pub fn ledger_id_for_asset(&self, symbol: &str) -> Option<u32> {
        read_unpoisoned(&self.inner)
            .asset_to_ledger_id
            .get(symbol)
            .copied()
    }

    /// Latest supply string for a zipped asset id, from the hydrated zipper
    /// config or a later realtime update: `Some` only while the route's
    /// supply status is available or stale. `None` when the supply is not
    /// known (missing, unspecified, a status this SDK version does not know,
    /// or a route the config does not name); it never means zero. Read
    /// [`Self::zipped_asset_supply`] for the status and observation time:
    /// size a withdrawal against the supply only while it is available.
    pub fn supply_for_zipped_asset_id(&self, id: u32) -> Option<String> {
        read_unpoisoned(&self.inner)
            .zipped_id_to_supply
            .get(&id)
            .and_then(|state| state.supply.clone())
    }

    /// The supply state of a zipped asset id, from the hydrated zipper config
    /// or a later realtime update: its supply status, its supply (`Some`
    /// only while available or stale) and when that supply was observed.
    /// `None` for a route neither names.
    pub fn zipped_asset_supply(&self, id: u32) -> Option<ZippedAssetSupplyUpdate> {
        read_unpoisoned(&self.inner)
            .zipped_id_to_supply
            .get(&id)
            .cloned()
    }

    /// Apply supply updates to the in-memory `zipped_asset_id -> supply` map.
    ///
    /// Returns `true` when at least one entry changed: its supply, status or
    /// observation time, so the one stale update that repeats a route's last
    /// value counts as a change. Unlike Go/Python, Rust catalogs do not store
    /// full enriched zipper chain rows with a `supply` field; this map, seeded
    /// from the hydrated config, is the live-supply source of truth.
    pub fn patch_zipper_supply(&self, updates: &[ZippedAssetSupplyUpdate]) -> bool {
        if updates.is_empty() {
            return false;
        }
        let mut inner = write_unpoisoned(&self.inner);
        let mut changed = false;
        for update in updates {
            if inner.zipped_id_to_supply.get(&update.zipped_asset_id) != Some(update) {
                inner
                    .zipped_id_to_supply
                    .insert(update.zipped_asset_id, update.clone());
                changed = true;
            }
        }
        changed
    }

    #[cfg(test)]
    fn poison_for_test(&self) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = self.inner.write().expect("catalog lock");
            panic!("poison catalog");
        }));
        assert!(result.is_err(), "poison panic must unwind");
        assert!(
            self.inner.read().is_err(),
            "catalog RwLock must be poisoned for this test"
        );
    }
}

fn apply_spot(inner: &mut Inner, snap: SpotSnapshot) {
    // Replace spot maps wholesale so a refresh cannot leave stale symbols.
    inner.symbol_to_id = snap.symbol_to_id;
    inner.id_to_symbol = snap.id_to_symbol;
    inner.id_to_base_scale = snap.id_to_base_scale;
    inner.symbol_to_base_scale = snap.symbol_to_base_scale;
    inner.id_to_quote_scale = snap.id_to_quote_scale;
    inner.symbol_to_quote_scale = snap.symbol_to_quote_scale;
    inner.id_to_market_data_volume_scale = snap.id_to_market_data_volume_scale;
    inner.id_to_reference_price_scale = snap.id_to_reference_price_scale;
    inner.id_to_order_limits = snap.id_to_order_limits;
    inner.id_to_step_size = snap.id_to_step_size;
    inner.id_to_pair_row = snap.id_to_pair_row;
    inner.max_open_orders_total = snap.max_open_orders_total;
    inner.orderbook_buckets = snap.orderbook_buckets;
    inner.spot_config = Some(snap.spot_config);
}

fn apply_zipper(inner: &mut Inner, snap: ZipperSnapshot) {
    inner.asset_to_ledger_id = snap.asset_to_ledger_id;
    inner.asset_to_qty_scale = snap.asset_to_qty_scale;
    inner.zipped_id_to_scale = snap.zipped_id_to_scale;
    inner.zipper_config = Some(snap.zipper_config);
    // The config's supply states replace those of the variants it names, a
    // missing supply included; live supply patches of other variants are
    // kept across replacement.
    inner.zipped_id_to_supply.extend(snap.zipped_id_to_supply);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catalog_exposes_pair_order_limits_and_open_order_total() {
        let m = Manager::new();
        assert_eq!(m.max_open_orders_total(), None);
        m.hydrate_spot_config_json(json!({
            "maxOpenOrdersTotal": 1000,
            "pairs": [
                {
                    "symbol": "BTC-USDT",
                    "symbolId": 1,
                    "baseQuantityScale": 8,
                    "maxLimitQtyBase": "100",
                    "maxMarketQtyBase": "25.5",
                    "maxOrderNotionalQuote": "5000000",
                    "maxMarketNotionalQuote": "250000",
                    "maxOpenOrdersPerPair": 200
                },
                {"symbol": "ETH-USDT", "symbol_id": 2, "base_quantity_scale": 8}
            ]
        }))
        .unwrap();
        assert_eq!(m.max_open_orders_total(), Some(1000));
        let btc = m.pair_order_limits_for_symbol("BTC-USDT").unwrap();
        assert_eq!(btc, m.pair_order_limits_for_symbol_id(1).unwrap());
        assert_eq!(btc.max_limit_qty_base.as_deref(), Some("100"));
        assert_eq!(btc.max_market_qty_base.as_deref(), Some("25.5"));
        assert_eq!(btc.max_order_notional_quote.as_deref(), Some("5000000"));
        assert_eq!(btc.max_market_notional_quote.as_deref(), Some("250000"));
        assert_eq!(btc.max_open_orders_per_pair, 200);
        assert_eq!(btc.price_band, None);
        let eth = m.pair_order_limits_for_symbol("ETH-USDT").unwrap();
        assert_eq!(
            eth,
            PairOrderLimits {
                symbol: "ETH-USDT".into(),
                symbol_id: 2,
                ..Default::default()
            }
        );
        assert_eq!(m.pair_order_limits_for_symbol("SOL-USDT"), None);
    }

    /// A pair's price band reads from either spelling; a field the JSON
    /// leaves out is zero, and a decimal string is read as proto-JSON allows.
    #[test]
    fn catalog_exposes_pair_price_band() {
        let m = Manager::new();
        m.hydrate_spot_config_json(json!({
            "pairs": [
                {"symbol": "BTC-USDT", "symbolId": 1, "baseQuantityScale": 8,
                 "priceBand": {"lowerBps": 500, "upperBps": 400, "referenceWindowMs": 60000}},
                {"symbol": "ETH-USDT", "symbol_id": 2, "base_quantity_scale": 8,
                 "price_band": {"lower_bps": "250", "upper_bps": 250}},
                {"symbol": "SOL-USDT", "symbol_id": 3, "base_quantity_scale": 8,
                 "priceBand": null}
            ]
        }))
        .unwrap();
        let band = |symbol: &str| m.pair_order_limits_for_symbol(symbol).unwrap().price_band;
        assert_eq!(
            band("BTC-USDT"),
            Some(PriceBand {
                lower_bps: 500,
                upper_bps: 400,
                reference_window_ms: 60_000,
            })
        );
        assert_eq!(
            band("ETH-USDT"),
            Some(PriceBand {
                lower_bps: 250,
                upper_bps: 250,
                reference_window_ms: 0,
            })
        );
        assert_eq!(band("SOL-USDT"), None);
    }

    #[test]
    fn catalog_rejects_malformed_order_limits_atomically() {
        let m = Manager::new();
        for pair in [
            json!({"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8,
                   "maxMarketNotionalQuote": "1e6"}),
            json!({"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8,
                   "maxLimitQtyBase": 100}),
            json!({"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8,
                   "maxOpenOrdersPerPair": -1}),
            json!({"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8,
                   "priceBand": 500}),
            json!({"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8,
                   "priceBand": {"lowerBps": -1}}),
            json!({"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8,
                   "price_band": {"upper_bps": 4294967296_u64}}),
        ] {
            assert!(
                m.hydrate_spot_config_json(json!({"pairs": [pair]}))
                    .is_err()
            );
            assert_eq!(m.pair_order_limits_for_symbol("BTC-USDT"), None);
        }
    }

    #[test]
    fn hydrate_spot_pairs_sets_symbol_scale_and_buckets() {
        let mgr = Manager::new();
        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "BTC-USDT",
                "symbol_id": 1,
                "base_quantity_scale": 8,
                "quote_quantity_scale": 6,
                "orderbook_price_buckets": [0.01, 0.1, 1.0]
            }]
        }))
        .expect("hydrate");
        assert_eq!(mgr.symbol_id_for_symbol("BTC-USDT"), Some(1));
        assert_eq!(mgr.symbol_for_symbol_id(1).as_deref(), Some("BTC-USDT"));
        assert_eq!(mgr.symbol_for_symbol_id(0), None);
        assert_eq!(mgr.display_symbol(1), "BTC-USDT");
        assert_eq!(mgr.display_symbol(99), "");
        assert_eq!(mgr.base_quantity_scale_for_symbol("BTC-USDT"), Some(8));
        assert_eq!(mgr.base_quantity_scale_for_symbol_id(1), Some(8));
        assert_eq!(mgr.quote_quantity_scale_for_symbol("BTC-USDT"), Some(6));
        assert_eq!(mgr.quote_quantity_scale_for_symbol_id(1), Some(6));
        assert_eq!(
            mgr.orderbook_price_buckets_for_symbol("BTC-USDT"),
            vec!["0.01".to_owned(), "0.1".to_owned(), "1".to_owned()]
        );
    }

    #[test]
    fn resolve_cancel_all_symbol_ids_is_mutually_exclusive() {
        let mgr = Manager::new();
        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "BTC-USDT",
                "symbol_id": 1,
                "base_quantity_scale": 8
            }]
        }))
        .expect("hydrate");
        assert_eq!(
            mgr.resolve_cancel_all_symbol_ids(Some("BTC-USDT"), None, None, "orders.cancel_all")
                .unwrap(),
            vec![1]
        );
        assert_eq!(
            mgr.resolve_cancel_all_symbol_ids(
                None,
                Some(&["BTC-USDT".into(), "BTC-USDT".into()]),
                None,
                "orders.cancel_all"
            )
            .unwrap(),
            vec![1]
        );
        assert_eq!(
            mgr.resolve_cancel_all_symbol_ids(None, None, Some(&[2, 2, 5]), "orders.cancel_all")
                .unwrap(),
            vec![2, 5]
        );
        assert!(
            mgr.resolve_cancel_all_symbol_ids(
                Some("BTC-USDT"),
                None,
                Some(&[2]),
                "orders.cancel_all"
            )
            .is_err()
        );
    }

    #[test]
    fn readiness_requires_usable_spot_and_zipper_snapshots() {
        let mgr = Manager::new();
        assert!(!mgr.is_ready());
        assert!(mgr.hydrate_spot_config_json(json!({"pairs": []})).is_err());
        assert!(
            mgr.hydrate_zipper_config_json(json!({"assets": []}))
                .is_err()
        );
        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "BTC-USDT",
                "symbol_id": 1,
                "base_quantity_scale": 8
            }]
        }))
        .expect("spot");
        assert!(!mgr.is_ready());
        mgr.hydrate_zipper_config_json(json!({
            "assets": [{
                "asset": "USDT",
                "ledger_id": 99,
                "quantity_scale": 6
            }]
        }))
        .expect("zipper");
        assert!(mgr.is_ready());
    }

    #[test]
    fn hydrate_rejects_oversized_scale_without_truncating() {
        let mgr = Manager::new();
        let err = mgr
            .hydrate_spot_config_json(json!({
                "pairs": [{
                    "symbol": "BTC-USDT",
                    "symbol_id": 1,
                    "base_quantity_scale": 65535
                }]
            }))
            .expect_err("scale 65535 must fail");
        assert!(err.to_string().contains("scale"));
        assert_eq!(mgr.base_quantity_scale_for_symbol("BTC-USDT"), None);
    }

    #[test]
    fn hydrate_spot_invalid_later_row_does_not_mutate_existing_catalog() {
        let mgr = Manager::new();
        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "BTC-USDT",
                "symbol_id": 1,
                "base_quantity_scale": 8
            }]
        }))
        .expect("seed");
        let err = mgr
            .hydrate_spot_config_json(json!({
                "pairs": [
                    {
                        "symbol": "ETH-USDT",
                        "symbol_id": 2,
                        "base_quantity_scale": 6
                    },
                    {
                        "symbol": "BAD-USDT",
                        "symbol_id": 3,
                        "base_quantity_scale": 65535
                    }
                ]
            }))
            .expect_err("later invalid row must fail");
        assert!(err.to_string().contains("scale"));
        // Prior catalog untouched; partial new rows must not install.
        assert_eq!(mgr.base_quantity_scale_for_symbol("BTC-USDT"), Some(8));
        assert_eq!(mgr.base_quantity_scale_for_symbol("ETH-USDT"), None);
        assert_eq!(mgr.symbol_id_for_symbol("ETH-USDT"), None);
    }

    #[test]
    fn hydrate_zipper_invalid_later_row_does_not_mutate_existing_catalog() {
        let mgr = Manager::new();
        mgr.hydrate_zipper_config_json(json!({
            "assets": [{
                "asset": "USDT",
                "ledger_id": 99,
                "quantity_scale": 6
            }]
        }))
        .expect("seed");
        let err = mgr
            .hydrate_zipper_config_json(json!({
                "assets": [
                    {
                        "asset": "BTC",
                        "ledger_id": 1,
                        "quantity_scale": 8
                    },
                    {
                        "asset": "BAD",
                        "ledger_id": 2,
                        "quantity_scale": 65535
                    }
                ]
            }))
            .expect_err("later invalid row must fail");
        assert!(err.to_string().contains("scale"));
        assert_eq!(mgr.ledger_id_for_asset("USDT"), Some(99));
        assert_eq!(mgr.ledger_id_for_asset("BTC"), None);
    }

    #[test]
    fn catalog_refresh_replaces_stale_entries() {
        let mgr = Manager::new();
        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "OLD-USDT",
                "symbol_id": 9,
                "base_quantity_scale": 8
            }]
        }))
        .expect("seed");
        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "BTC-USDT",
                "symbol_id": 1,
                "base_quantity_scale": 8
            }]
        }))
        .expect("refresh");
        assert_eq!(mgr.symbol_id_for_symbol("OLD-USDT"), None);
        assert_eq!(mgr.symbol_id_for_symbol("BTC-USDT"), Some(1));
    }

    #[test]
    fn hydrate_spot_and_zipper_commits_neither_on_zipper_failure() {
        let mgr = Manager::new();
        let err = mgr
            .hydrate_spot_and_zipper_json(
                json!({
                    "pairs": [{
                        "symbol": "BTC-USDT",
                        "symbol_id": 1,
                        "base_quantity_scale": 8
                    }]
                }),
                json!({
                    "assets": [{
                        "asset": "USDT",
                        "ledger_id": 99,
                        "quantity_scale": 65535
                    }]
                }),
            )
            .expect_err("zipper invalid must fail");
        assert!(err.to_string().contains("scale"));
        assert_eq!(mgr.base_quantity_scale_for_symbol("BTC-USDT"), None);
        assert_eq!(mgr.ledger_id_for_asset("USDT"), None);
    }

    #[test]
    fn hydrate_zipper_assets_sets_ledger_id() {
        let mgr = Manager::new();
        mgr.hydrate_zipper_config_json(json!({
            "assets": [{
                "asset": "USDT",
                "ledger_id": 99,
                "quantity_scale": 6,
                "variants": [{
                    "zipped_asset_id": 42
                }]
            }]
        }))
        .expect("hydrate");
        assert_eq!(mgr.ledger_id_for_asset("USDT"), Some(99));
        assert_eq!(mgr.quantity_scale_for_zipped_asset_id(42), Some(6));
        assert_eq!(mgr.quantity_scale_for_zipped_asset_id(99), None);
    }

    #[test]
    fn unknown_symbol_returns_none_not_default_scale() {
        let mgr = Manager::new();
        assert_eq!(mgr.base_quantity_scale_for_symbol("NOPE"), None);
        assert_eq!(mgr.base_quantity_scale_for_symbol("ETH-USDT"), None);
        assert_eq!(mgr.quote_quantity_scale_for_symbol("NOPE"), None);
        assert_eq!(mgr.quote_quantity_scale_for_symbol_id(999), None);
        assert_eq!(mgr.symbol_for_symbol_id(999), None);
    }

    #[test]
    fn raw_symbol_filters_trim_and_forward_unknown() {
        assert_eq!(Manager::normalize_raw_symbol_filter(None), None);
        assert_eq!(Manager::normalize_raw_symbol_filter(Some("  ")), None);
        assert_eq!(
            Manager::normalize_raw_symbol_filter(Some(" BTC-USDT ")),
            Some("BTC-USDT".into())
        );
        assert_eq!(
            Manager::normalize_raw_symbol_filter(Some("NOPE-USDT")),
            Some("NOPE-USDT".into())
        );
        assert_eq!(
            Manager::normalize_raw_symbol_filters(Some(&[
                "  ".into(),
                " ETH-USDT ".into(),
                "NOPE-USDT".into(),
            ])),
            vec!["ETH-USDT".to_owned(), "NOPE-USDT".to_owned()]
        );
    }

    #[test]
    fn optional_and_required_symbol_id_resolution_fails_closed() {
        let mgr = Manager::new();
        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "BTC-USDT",
                "symbol_id": 1,
                "base_quantity_scale": 8
            }]
        }))
        .unwrap();
        assert_eq!(mgr.optional_symbol_id(None, None).unwrap(), 0);
        assert_eq!(mgr.optional_symbol_id(Some(" BTC-USDT "), None).unwrap(), 1);
        assert_eq!(
            mgr.required_symbol_id(Some("BTC-USDT"), None, "create")
                .unwrap(),
            1
        );
        assert!(mgr.optional_symbol_id(Some("NOPE-USDT"), None).is_err());
        // A blank name is refused, never read as every market, also beside
        // a symbol ID; only an omitted one means every market.
        for blank in ["", "   ", " \t"] {
            for symbol_id in [None, Some(1)] {
                assert!(matches!(
                    mgr.optional_symbol_id(Some(blank), symbol_id),
                    Err(Error::Validation(_))
                ));
            }
        }
        assert!(mgr.required_symbol_id(None, None, "modify").is_err());
        assert!(mgr.resolve_symbol_ids(Some(&["NOPE-USDT".into()])).is_err());
        assert_eq!(
            mgr.resolve_symbol_ids(Some(&["BTC-USDT".into()])).unwrap(),
            vec![1]
        );
    }

    #[test]
    fn zero_optional_catalog_minima_do_not_block_hydration() {
        let mgr = Manager::new();
        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "BTC-USDT",
                "symbol_id": 1,
                "base_quantity_scale": 3,
                "quote_quantity_scale": 2,
                "tick_size": "0.01",
                "step_size": "0.01",
                "min_qty_base": "0",
                "min_notional_quote": "0"
            }]
        }))
        .unwrap();
        assert_eq!(mgr.symbol_id_for_symbol("BTC-USDT"), Some(1));
        assert_eq!(mgr.base_quantity_scale_for_symbol("BTC-USDT"), Some(3));
        assert_eq!(mgr.quote_quantity_scale_for_symbol("BTC-USDT"), Some(2));
    }

    #[test]
    fn malformed_quote_scale_rejects_catalog_atomically() {
        let mgr = Manager::new();
        let err = mgr
            .hydrate_spot_config_json(json!({
                "pairs": [{
                    "symbol": "BTC-USDT",
                    "symbol_id": 1,
                    "base_quantity_scale": 8,
                    "quote_quantity_scale": 65535
                }]
            }))
            .expect_err("invalid quote scale must fail");
        assert!(err.to_string().contains("scale"));
        assert_eq!(mgr.symbol_id_for_symbol("BTC-USDT"), None);
        assert_eq!(mgr.quote_quantity_scale_for_symbol("BTC-USDT"), None);
    }

    #[test]
    fn hydrated_eth_usdt_uses_scale_6() {
        let mgr = Manager::new();
        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "ETH-USDT",
                "symbol_id": 2,
                "base_quantity_scale": 6
            }]
        }))
        .expect("hydrate");
        assert_eq!(mgr.base_quantity_scale_for_symbol("ETH-USDT"), Some(6));
    }

    fn supply(id: u32, status: &str, supply: Option<&str>) -> ZippedAssetSupplyUpdate {
        ZippedAssetSupplyUpdate {
            zipped_asset_id: id,
            supply: supply.map(str::to_owned),
            status: status.to_owned(),
            observed_at: None,
        }
    }

    /// The hydrated config seeds each variant's supply state; a later config
    /// replaces the states of the variants it names, a missing supply
    /// included, and keeps live patches of the others. A supply is read only
    /// with an available or stale status.
    #[test]
    fn zipper_config_seeds_variant_supply() {
        let mgr = Manager::new();
        mgr.hydrate_zipper_config_json(json!({
            "assets": [{
                "asset": "BTC",
                "ledger_id": 1,
                "quantity_scale": 8,
                "variants": [
                    {"zipped_asset_id": 7, "supply": "97.08173223", "supply_status": "available",
                     "supply_observed_at": "2026-11-15T12:00:00.500Z"},
                    {"zipped_asset_id": 8, "supply": "0", "supplyStatus": "AVAILABLE",
                     "supplyObservedAt": "2026-11-15T12:00:00Z"},
                    {"zipped_asset_id": 9, "supply_status": "missing"},
                    {"zipped_asset_id": 10, "supply": "5"},
                    {"zipped_asset_id": 11, "supply": "6", "supply_status": "stale",
                     "supply_observed_at": "2026-11-15T11:00:00Z"}
                ]
            }]
        }))
        .expect("hydrate");
        assert_eq!(
            mgr.supply_for_zipped_asset_id(7).as_deref(),
            Some("97.08173223")
        );
        let seven = mgr.zipped_asset_supply(7).unwrap();
        assert!(seven.supply_is_current());
        assert_eq!(
            seven.observed_at.map(|t| (t.seconds, t.nanos)),
            Some((1_794_744_000, 500_000_000))
        );
        assert_eq!(mgr.supply_for_zipped_asset_id(8).as_deref(), Some("0"));
        assert_eq!(mgr.supply_for_zipped_asset_id(9), None);
        assert_eq!(mgr.zipped_asset_supply(9), Some(supply(9, "missing", None)));
        // A supply without a status is not known.
        assert_eq!(mgr.supply_for_zipped_asset_id(10), None);
        assert_eq!(mgr.supply_for_zipped_asset_id(11).as_deref(), Some("6"));
        assert!(!mgr.zipped_asset_supply(11).unwrap().supply_is_current());
        assert_eq!(mgr.zipped_asset_supply(12), None);

        assert!(mgr.patch_zipper_supply(&[
            supply(9, "available", Some("1.5")),
            supply(12, "available", Some("2")),
        ]));
        mgr.hydrate_zipper_config_json(json!({
            "assets": [{
                "asset": "BTC",
                "ledger_id": 1,
                "quantity_scale": 8,
                "variants": [
                    {"zipped_asset_id": 7, "supply_status": "missing"},
                    {"zipped_asset_id": 9, "supply": "98", "supply_status": "available",
                     "supply_observed_at": "2026-11-15T13:00:00Z"}
                ]
            }]
        }))
        .expect("replace");
        // The config names 7 as missing: its earlier supply is gone.
        assert_eq!(mgr.supply_for_zipped_asset_id(7), None);
        assert_eq!(mgr.supply_for_zipped_asset_id(9).as_deref(), Some("98"));
        assert_eq!(mgr.supply_for_zipped_asset_id(12).as_deref(), Some("2"));
    }

    /// A typed config seeds the same state as its JSON.
    #[test]
    fn typed_zipper_config_seeds_supply_status_and_time() {
        use crate::models::{
            DepositWithdrawConfig, ZipperAssetChainVariant, ZipperAssetConfig, ZipperTokenConfig,
        };
        use buffa_types::google::protobuf::Timestamp;

        let token = || ZipperTokenConfig {
            address: String::new(),
            decimals: 18,
        };
        let variant = |id, supply: Option<&str>, status: &str| ZipperAssetChainVariant {
            zipped_asset_id: id,
            chain_id: 1,
            is_native_asset: false,
            network_fee: String::new(),
            deposit_min_amount: String::new(),
            withdraw_min_amount: String::new(),
            group_id: String::new(),
            supply: supply.map(str::to_owned),
            supply_status: status.to_owned(),
            supply_observed_at: supply.map(|_| Timestamp {
                seconds: 1_763_208_000,
                ..Default::default()
            }),
            source_token: token(),
            z_token: token(),
            deposit_status: String::new(),
            withdrawal_status: String::new(),
        };
        let mgr = Manager::new();
        mgr.hydrate_zipper_config(&DepositWithdrawConfig {
            chains: Vec::new(),
            assets: vec![ZipperAssetConfig {
                asset: "USDT".into(),
                ledger_id: 2,
                name: String::new(),
                icon: String::new(),
                quantity_scale: 6,
                quantity_display_decimals: 2,
                u_asset_id: String::new(),
                variants: vec![
                    variant(3, Some("1250000.5"), "stale"),
                    variant(5, None, "missing"),
                ],
            }],
            contracts: Vec::new(),
            ts_ms: 0,
        })
        .expect("hydrate");
        let stale = mgr.zipped_asset_supply(3).unwrap();
        assert_eq!(
            (stale.supply.as_deref(), stale.status.as_str()),
            (Some("1250000.5"), "stale")
        );
        assert_eq!(stale.observed_at.map(|t| t.seconds), Some(1_763_208_000));
        assert_eq!(mgr.zipped_asset_supply(5), Some(supply(5, "missing", None)));
    }

    /// A hydrated variant whose supply is available or stale must carry its
    /// observation time: a config without it is refused and changes nothing.
    #[test]
    fn zipper_config_without_supply_observation_time_is_refused() {
        for status in ["available", "STALE"] {
            let mgr = Manager::new();
            let err = mgr
                .hydrate_zipper_config_json(json!({
                    "assets": [{
                        "asset": "BTC",
                        "ledger_id": 1,
                        "quantity_scale": 8,
                        "variants": [{"zipped_asset_id": 7, "supply": "1", "supply_status": status}]
                    }]
                }))
                .unwrap_err();
            assert!(
                matches!(err, Error::ResponseContract { .. }),
                "{status}: {err:?}"
            );
            assert_eq!(mgr.zipped_asset_supply(7), None, "{status}");
        }
    }

    #[test]
    fn patch_zipper_supply_updates_map() {
        let mgr = Manager::new();
        assert!(mgr.patch_zipper_supply(&[supply(42, "available", Some("100.5"))]));
        assert_eq!(mgr.supply_for_zipped_asset_id(42).as_deref(), Some("100.5"));
        assert!(!mgr.patch_zipper_supply(&[supply(42, "available", Some("100.5"))]));
        // The one stale update repeats the last value: the status changes.
        assert!(mgr.patch_zipper_supply(&[supply(42, "stale", Some("100.5"))]));
        assert!(!mgr.zipped_asset_supply(42).unwrap().supply_is_current());
        assert!(mgr.patch_zipper_supply(&[supply(42, "available", Some("200"))]));
        assert_eq!(mgr.supply_for_zipped_asset_id(42).as_deref(), Some("200"));
    }

    #[test]
    fn contradictory_spot_identities_fail_without_replacing_previous_catalog() {
        let mgr = Manager::new();
        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "BTC-USDT",
                "symbol_id": 1,
                "base_quantity_scale": 8
            }]
        }))
        .unwrap();

        for malformed in [
            json!({"pairs": [
                {"symbol": "ETH-USDT", "symbol_id": 2, "base_quantity_scale": 6},
                {"symbol": "SOL-USDT", "symbol_id": 2, "base_quantity_scale": 8}
            ]}),
            json!({"pairs": [
                {"symbol": "ETH-USDT", "symbol_id": 2, "base_quantity_scale": 6},
                {"symbol": "ETH-USDT", "symbol_id": 3, "base_quantity_scale": 8}
            ]}),
            json!({"pairs": [
                {"symbol": "", "symbol_id": 2, "base_quantity_scale": 6}
            ]}),
            json!({"pairs": [
                {"symbol": "ETH-USDT", "symbol_id": 2}
            ]}),
        ] {
            assert!(mgr.hydrate_spot_config_json(malformed).is_err());
            assert_eq!(mgr.symbol_id_for_symbol("BTC-USDT"), Some(1));
            assert_eq!(mgr.symbol_id_for_symbol("ETH-USDT"), None);
        }
    }

    #[test]
    fn contradictory_zipper_identities_fail_without_replacing_previous_catalog() {
        let mgr = Manager::new();
        mgr.hydrate_zipper_config_json(json!({
            "assets": [{
                "asset": "USDT",
                "ledger_id": 99,
                "quantity_scale": 6,
                "variants": [{"zipped_asset_id": 42}]
            }]
        }))
        .unwrap();

        for malformed in [
            json!({"assets": [
                {"asset": "BTC", "ledger_id": 1, "quantity_scale": 8},
                {"asset": "ETH", "ledger_id": 1, "quantity_scale": 6}
            ]}),
            json!({"assets": [
                {"asset": "BTC", "ledger_id": 1, "quantity_scale": 8},
                {"asset": "BTC", "ledger_id": 2, "quantity_scale": 6}
            ]}),
            json!({"assets": [
                {"asset": "", "ledger_id": 1, "quantity_scale": 8}
            ]}),
            json!({"assets": [
                {"asset": "BTC", "ledger_id": 1}
            ]}),
            json!({"assets": [
                {"asset": "BTC", "ledger_id": 1, "quantity_scale": 8,
                 "variants": [{"zipped_asset_id": 7}]},
                {"asset": "ETH", "ledger_id": 2, "quantity_scale": 6,
                 "variants": [{"zipped_asset_id": 7}]}
            ]}),
        ] {
            assert!(mgr.hydrate_zipper_config_json(malformed).is_err());
            assert_eq!(mgr.ledger_id_for_asset("USDT"), Some(99));
            assert_eq!(mgr.ledger_id_for_asset("BTC"), None);
            assert_eq!(mgr.quantity_scale_for_zipped_asset_id(42), Some(6));
        }
    }

    fn seed_ready_catalog(mgr: &Manager) {
        mgr.hydrate_spot_and_zipper_json(
            json!({
                "pairs": [{
                    "symbol": "BTC-USDT",
                    "symbol_id": 1,
                    "base_quantity_scale": 8,
                    "orderbook_price_buckets": [0.01, 0.1]
                }]
            }),
            json!({
                "assets": [{
                    "asset": "USDT",
                    "ledger_id": 99,
                    "quantity_scale": 6,
                    "variants": [{"zipped_asset_id": 42}]
                }]
            }),
        )
        .expect("hydrate");
        assert!(mgr.patch_zipper_supply(&[supply(42, "available", Some("100.5"))]));
    }

    #[test]
    fn poisoned_catalog_reads_still_return_hydrated_scale_data() {
        let mgr = Manager::new();
        seed_ready_catalog(&mgr);
        mgr.poison_for_test();

        // Poison must not masquerade as "symbol/asset not found" — that would
        // route around fail-closed scale lookups by reporting absence.
        assert!(mgr.is_ready());
        assert_eq!(mgr.symbol_id_for_symbol("BTC-USDT"), Some(1));
        assert_eq!(mgr.base_quantity_scale_for_symbol("BTC-USDT"), Some(8));
        assert_eq!(mgr.base_quantity_scale_for_symbol_id(1), Some(8));
        assert_eq!(mgr.quantity_scale_for_zipped_asset_id(42), Some(6));
        assert_eq!(mgr.ledger_id_for_asset("USDT"), Some(99));
        assert_eq!(
            mgr.orderbook_price_buckets_for_symbol("BTC-USDT"),
            vec!["0.01".to_owned(), "0.1".to_owned()]
        );
        assert_eq!(mgr.supply_for_zipped_asset_id(42).as_deref(), Some("100.5"));
        assert_eq!(mgr.base_quantity_scale_for_symbol("NOPE"), None);
    }

    #[test]
    fn poisoned_catalog_writes_still_hydrate_and_patch() {
        let mgr = Manager::new();
        seed_ready_catalog(&mgr);
        mgr.poison_for_test();

        mgr.hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "ETH-USDT",
                "symbol_id": 2,
                "base_quantity_scale": 6
            }]
        }))
        .expect("spot write after poison");
        assert_eq!(mgr.base_quantity_scale_for_symbol("ETH-USDT"), Some(6));
        assert_eq!(mgr.base_quantity_scale_for_symbol("BTC-USDT"), None);

        assert!(mgr.patch_zipper_supply(&[supply(42, "available", Some("200"))]));
        assert_eq!(mgr.supply_for_zipped_asset_id(42).as_deref(), Some("200"));

        mgr.hydrate_zipper_config_json(json!({
            "assets": [{
                "asset": "BTC",
                "ledger_id": 1,
                "quantity_scale": 8,
                "variants": [{"zipped_asset_id": 7}]
            }]
        }))
        .expect("zipper write after poison");
        assert_eq!(mgr.ledger_id_for_asset("BTC"), Some(1));
        assert_eq!(mgr.quantity_scale_for_zipped_asset_id(7), Some(8));
        // Live supply map is preserved across zipper replacement.
        assert_eq!(mgr.supply_for_zipped_asset_id(42).as_deref(), Some("200"));
    }
}
