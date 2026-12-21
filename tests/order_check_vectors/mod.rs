//! The API's published order-check vectors, run against this SDK's own
//! refusals.
//!
//! `testdata/order_check_vectors.json` is a copy of polyester-proto's
//! `descriptor/order-check-vectors.json` (its `source` names the commit). Each
//! vector is a wire request and the code, field path and rule ID the API
//! answers for it. This test builds the same request through the SDK's typed
//! calls (`orders.create`, `orders.preview`, `orders.batch_create`,
//! `triggers.create` and `triggers.create_oco`) against a server that answers
//! nothing, and compares code, field path and rule ID only: messages are the
//! SDK's own.
//!
//! Every vector has one outcome:
//! - match: the SDK refuses it before sending with the API's code, field path
//!   and rule ID;
//! - sent: the SDK sends it for the API to answer, as a batch create item's
//!   own mistake is (listed in [`SENT`]);
//! - not expressible: the SDK's typed inputs cannot state the request, such as
//!   an enum value the API does not define or a negative price (listed in
//!   [`NOT_EXPRESSIBLE`]);
//! - mismatch: the SDK refuses it differently (listed in [`EXPECTED_MISMATCH`]).
//!
//! A vector whose outcome is not the one its list gives, a new vector not yet
//! triaged, and a list entry that names no vector all fail. Each entry is the
//! vector's `method:name` and a short reason.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{
    AttachedRisk, CreateOcoParams, CreateOrderParams, CreateOrderType, CreateSide,
    CreateTimeInForce, CreateTriggerParams, CreateTriggerType, FeeAsset, MaxSlippage, OcoLegParams,
    OrderPeg, OrderSelfTradePrevention, PegReference, PreviewOrderParams, RiskLeg, SubAccountScope,
    TrailingDistance, TrailingStop,
};
use polyester::{Client, Config, Error, Price, Quantity, QuantityDomain};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const VECTORS: &str = include_str!("../../testdata/order_check_vectors.json");
const PAIR: &str = "BTC-USDT";
const PAIR_ID: u32 = 1;
const BASE_SCALE: u32 = 8;
const QUOTE_SCALE: u32 = 6;

const ITEM: &str = "an item's own mistake, sent for the API to reject that item";

/// Vectors the SDK sends for the API to answer: method:name and why.
const SENT: &[(&str, &str)] = &[
    ("BatchCreateOrders:base_quantity_zero", ITEM),
    ("BatchCreateOrders:quote_debit_zero", ITEM),
    ("BatchCreateOrders:quote_proceeds_zero", ITEM),
    ("BatchCreateOrders:client_order_id_format", ITEM),
    ("BatchCreateOrders:sell_fee_in_base", ITEM),
    ("BatchCreateOrders:market_slippage_ticks_zero", ITEM),
    ("BatchCreateOrders:market_slippage_bps_above_range", ITEM),
    ("BatchCreateOrders:gtd_expiry_past", ITEM),
    ("BatchCreateOrders:gtd_expiry_missing", ITEM),
    ("BatchCreateOrders:limit_price_zero", ITEM),
    ("BatchCreateOrders:take_profit_trigger_zero", ITEM),
    ("BatchCreateOrders:take_profit_child_zero", ITEM),
    ("BatchCreateOrders:stop_loss_trigger_zero", ITEM),
    ("BatchCreateOrders:stop_loss_child_zero", ITEM),
    ("BatchCreateOrders:trailing_distance_zero", ITEM),
    ("BatchCreateOrders:trailing_distance_missing", ITEM),
    ("BatchCreateOrders:trailing_slippage_ticks_zero", ITEM),
    ("BatchCreateOrders:trailing_slippage_bps_zero", ITEM),
    ("BatchCreateOrders:trailing_slippage_bps_above_range", ITEM),
    ("BatchCreateOrders:sell_trailing_with_maximum", ITEM),
    ("BatchCreateOrders:buy_trailing_without_maximum", ITEM),
    ("BatchCreateOrders:quantity_before_sell_base_fee", ITEM),
    ("BatchCreateOrders:precise_fee_beside_generic_sizing", ITEM),
    ("BatchCreateOrders:leg_trigger_before_oco_shape", ITEM),
    ("BatchCreateOrders:order_field_before_leg", ITEM),
    ("BatchCreateOrders:quote_debit_on_sell", ITEM),
    ("BatchCreateOrders:oco_without_stop", ITEM),
    ("BatchCreateOrders:quote_proceeds_on_buy", ITEM),
    ("BatchCreateOrders:quote_proceeds_with_attached_risk", ITEM),
    ("BatchCreateOrders:sizing_missing", ITEM),
    ("BatchCreateOrders:trailing_distance_bps_zero", ITEM),
    ("BatchCreateOrders:trailing_distance_bps_above_range", ITEM),
    ("BatchCreateOrders:oco_without_take_profit", ITEM),
    (
        "CreateOco:oco_legs_crossed",
        "the SDK does not check an OCO's leg prices against each other",
    ),
];

/// Vectors the SDK's typed inputs cannot state: method:name and why.
const NOT_EXPRESSIBLE: &[(&str, &str)] = &[
    ("CreateOrder:side_unknown", "side 99 is no CreateSide"),
    ("PreviewOrder:side_unknown", "side 99 is no CreateSide"),
    ("BatchCreateOrders:side_unknown", "side 99 is no CreateSide"),
    ("CreateOrder:side_missing", "a CreateSide is required"),
    ("PreviewOrder:side_missing", "a CreateSide is required"),
    ("BatchCreateOrders:side_missing", "a CreateSide is required"),
    (
        "CreateOrder:fee_asset_unknown",
        "fee asset 99 is no FeeAsset",
    ),
    (
        "PreviewOrder:fee_asset_unknown",
        "fee asset 99 is no FeeAsset",
    ),
    (
        "BatchCreateOrders:fee_asset_unknown",
        "fee asset 99 is no FeeAsset",
    ),
    (
        "CreateOrder:stp_unknown",
        "self-trade prevention 99 is no OrderSelfTradePrevention",
    ),
    (
        "PreviewOrder:stp_unknown",
        "self-trade prevention 99 is no OrderSelfTradePrevention",
    ),
    (
        "BatchCreateOrders:stp_unknown",
        "self-trade prevention 99 is no OrderSelfTradePrevention",
    ),
    (
        "CreateOrder:peg_reference_unknown",
        "peg reference 99 is no PegReference",
    ),
    (
        "PreviewOrder:peg_reference_unknown",
        "peg reference 99 is no PegReference",
    ),
    (
        "BatchCreateOrders:peg_reference_unknown",
        "peg reference 99 is no PegReference",
    ),
    (
        "CreateOrder:take_profit_source_unknown",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "PreviewOrder:take_profit_source_unknown",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "BatchCreateOrders:take_profit_source_unknown",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "CreateOrder:trailing_activation_negative",
        "a Price cannot be negative (-1 ticks)",
    ),
    (
        "PreviewOrder:trailing_activation_negative",
        "a Price cannot be negative (-1 ticks)",
    ),
    (
        "BatchCreateOrders:trailing_activation_negative",
        "a Price cannot be negative (-1 ticks)",
    ),
    (
        "CreateOrder:trailing_source_unknown",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "PreviewOrder:trailing_source_unknown",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "BatchCreateOrders:trailing_source_unknown",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "CreateOrder:trailing_limit_negative",
        "a Price cannot be negative (-1 ticks)",
    ),
    (
        "PreviewOrder:trailing_limit_negative",
        "a Price cannot be negative (-1 ticks)",
    ),
    (
        "BatchCreateOrders:trailing_limit_negative",
        "a Price cannot be negative (-1 ticks)",
    ),
    (
        "CreateOrder:side_before_quantity",
        "side 99 is no CreateSide",
    ),
    (
        "PreviewOrder:side_before_quantity",
        "side 99 is no CreateSide",
    ),
    (
        "BatchCreateOrders:side_before_quantity",
        "side 99 is no CreateSide",
    ),
    (
        "CreateOrder:quantity_before_unknown_fee",
        "fee asset 99 is no FeeAsset",
    ),
    (
        "PreviewOrder:quantity_before_unknown_fee",
        "fee asset 99 is no FeeAsset",
    ),
    (
        "BatchCreateOrders:quantity_before_unknown_fee",
        "fee asset 99 is no FeeAsset",
    ),
    (
        "CreateOrder:client_order_id_before_stp",
        "self-trade prevention 99 is no OrderSelfTradePrevention",
    ),
    (
        "PreviewOrder:client_order_id_before_stp",
        "self-trade prevention 99 is no OrderSelfTradePrevention",
    ),
    (
        "BatchCreateOrders:client_order_id_before_stp",
        "self-trade prevention 99 is no OrderSelfTradePrevention",
    ),
    (
        "CreateOrder:fee_before_market_reference",
        "fee asset 99 is no FeeAsset",
    ),
    (
        "PreviewOrder:fee_before_market_reference",
        "fee asset 99 is no FeeAsset",
    ),
    (
        "BatchCreateOrders:fee_before_market_reference",
        "fee asset 99 is no FeeAsset",
    ),
    (
        "CreateOrder:precise_stp_beside_generic_sizing",
        "self-trade prevention 99 is no OrderSelfTradePrevention",
    ),
    (
        "PreviewOrder:precise_stp_beside_generic_sizing",
        "self-trade prevention 99 is no OrderSelfTradePrevention",
    ),
    (
        "BatchCreateOrders:precise_stp_beside_generic_sizing",
        "self-trade prevention 99 is no OrderSelfTradePrevention",
    ),
    (
        "CreateOrder:precise_price_beside_negative_display",
        "a Quantity cannot be negative (-1)",
    ),
    (
        "PreviewOrder:precise_price_beside_negative_display",
        "a Quantity cannot be negative (-1)",
    ),
    (
        "BatchCreateOrders:precise_price_beside_negative_display",
        "a Quantity cannot be negative (-1)",
    ),
    (
        "CreateOrder:leg_child_before_source",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "PreviewOrder:leg_child_before_source",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "BatchCreateOrders:leg_child_before_source",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "CreateOrder:trailing_distance_before_source",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "PreviewOrder:trailing_distance_before_source",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "BatchCreateOrders:trailing_distance_before_source",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "CreateOrder:negative_display",
        "a Quantity cannot be negative (-1)",
    ),
    (
        "PreviewOrder:negative_display",
        "a Quantity cannot be negative (-1)",
    ),
    (
        "BatchCreateOrders:negative_display",
        "a Quantity cannot be negative (-1)",
    ),
    (
        "CreateOrder:execution_missing",
        "a CreateOrderType is required",
    ),
    (
        "PreviewOrder:execution_missing",
        "a CreateOrderType is required",
    ),
    (
        "BatchCreateOrders:execution_missing",
        "a CreateOrderType is required",
    ),
    (
        "CreateOrder:take_profit_child_missing",
        "a leg without a child is the SDK's market child",
    ),
    (
        "PreviewOrder:take_profit_child_missing",
        "a leg without a child is the SDK's market child",
    ),
    (
        "BatchCreateOrders:take_profit_child_missing",
        "a leg without a child is the SDK's market child",
    ),
    (
        "CreateOrder:stop_loss_child_missing",
        "a child with no one execution is none of the SDK's",
    ),
    (
        "PreviewOrder:stop_loss_child_missing",
        "a child with no one execution is none of the SDK's",
    ),
    (
        "BatchCreateOrders:stop_loss_child_missing",
        "a child with no one execution is none of the SDK's",
    ),
    (
        "CreateOrder:stop_loss_source_unknown",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "PreviewOrder:stop_loss_source_unknown",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    (
        "BatchCreateOrders:stop_loss_source_unknown",
        "trigger price source 99 is no TriggerPriceSourceKind",
    ),
    ("CreateOrder:symbol_before_side", "side 99 is no CreateSide"),
    (
        "PreviewOrder:symbol_before_side",
        "side 99 is no CreateSide",
    ),
    (
        "BatchCreateOrders:symbol_before_side",
        "side 99 is no CreateSide",
    ),
    (
        "CreateOrder:quantity_before_peg_offset",
        "an OrderPeg requires a PegReference",
    ),
    (
        "PreviewOrder:quantity_before_peg_offset",
        "an OrderPeg requires a PegReference",
    ),
    (
        "BatchCreateOrders:quantity_before_peg_offset",
        "an OrderPeg requires a PegReference",
    ),
    (
        "CreateOrder:peg_offset_without_reference",
        "an OrderPeg requires a PegReference",
    ),
    (
        "PreviewOrder:peg_offset_without_reference",
        "an OrderPeg requires a PegReference",
    ),
    (
        "BatchCreateOrders:peg_offset_without_reference",
        "an OrderPeg requires a PegReference",
    ),
    (
        "BatchCreateOrders:batch_request_id_missing",
        "the SDK generates a request ID for an empty one",
    ),
    (
        "CreateTrigger:trigger_pov_side_unknown",
        "side 99 is no CreateSide",
    ),
    (
        "CreateTrigger:trigger_pov_side_missing",
        "a CreateSide is required",
    ),
    (
        "CreateTrigger:trigger_pov_fee_asset_unknown",
        "fee asset 99 is no FeeAsset",
    ),
];

/// Vectors the SDK refuses differently today: method:name and what it answers.
const EXPECTED_MISMATCH: &[(&str, &str)] = &[
    ("CreateOrder:symbol_missing", "SDK refuses it with no code"),
    ("PreviewOrder:symbol_missing", "SDK refuses it with no code"),
    (
        "BatchCreateOrders:symbol_missing",
        "SDK refuses it with no code",
    ),
    (
        "CreateOrder:symbol_before_quantity",
        "SDK refuses it with no code",
    ),
    (
        "PreviewOrder:symbol_before_quantity",
        "SDK refuses it with no code",
    ),
    (
        "BatchCreateOrders:symbol_before_quantity",
        "SDK refuses it with no code",
    ),
    (
        "BatchCreateOrders:batch_too_large",
        "SDK answers BATCH_TOO_LARGE, no violation",
    ),
    (
        "CreateTrigger:trigger_stop_sell_market_full_slippage",
        "SDK answers MAX_SLIPPAGE_INVALID, no violation",
    ),
    (
        "CreateTrigger:trigger_sell_fee_in_base",
        "SDK answers FEE_ASSET_NOT_ALLOWED, no violation",
    ),
    (
        "CreateTrigger:trigger_trailing_sell_distance_full",
        "SDK answers TRAILING_DISTANCE_INVALID, no violation",
    ),
    (
        "CreateTrigger:trigger_twap_duration_short",
        "SDK answers TWAP_DURATION_INVALID, no violation",
    ),
    (
        "CreateTrigger:trigger_twap_interval_above_duration",
        "SDK answers TWAP_INTERVAL_INVALID, no violation",
    ),
    (
        "CreateTrigger:trigger_pov_sell_fee_in_base",
        "SDK answers FEE_ASSET_NOT_ALLOWED, no violation",
    ),
    (
        "CreateTrigger:trigger_pov_stp_unknown",
        "SDK answers INVALID_STP_MODE, no violation",
    ),
];

struct Vector {
    key: String,
    method: String,
    request: Value,
    code: String,
    field_path: String,
    rule_id: String,
}

fn vectors() -> Vec<Vector> {
    let file: Value = serde_json::from_str(VECTORS).expect("vectors");
    assert!(
        file["source"].as_str().is_some_and(|s| !s.is_empty()),
        "the vendored vectors name no source"
    );
    file["vectors"]
        .as_array()
        .expect("vectors")
        .iter()
        .map(|v| {
            let text = |name: &str| v[name].as_str().expect(name).to_owned();
            let method = text("method");
            let short = method.rsplit('/').next().unwrap_or_default().to_owned();
            Vector {
                key: format!("{short}:{}", text("name")),
                method: short,
                request: v["request"].clone(),
                code: text("code"),
                field_path: text("field_path"),
                rule_id: text("rule_id"),
            }
        })
        .collect()
}

/// A request the SDK's typed inputs cannot state, and why.
type Adapted<T> = Result<T, String>;

fn int(value: &Value) -> i64 {
    match value {
        Value::Number(n) => n.as_i64().expect("an integer"),
        Value::String(s) => s.parse().expect("an integer"),
        other => panic!("not an integer: {other}"),
    }
}

fn price(value: &Value) -> Adapted<Price> {
    let ticks = int(value);
    Price::from_ticks(ticks, Some(PAIR.into()))
        .map_err(|_| format!("a Price cannot be negative ({ticks} ticks)"))
}

fn base_qty(value: &Value) -> Adapted<Quantity> {
    let scaled = int(value);
    Quantity::from_scaled(
        scaled,
        Some(BASE_SCALE),
        QuantityDomain::OrderBase,
        Some(PAIR.into()),
        Some(PAIR_ID),
    )
    .map_err(|_| format!("a Quantity cannot be negative ({scaled})"))
}

fn quote_qty(value: &Value) -> Adapted<Quantity> {
    let scaled = int(value);
    Quantity::from_quote_scaled(scaled, QUOTE_SCALE, Some(PAIR.into()), Some(PAIR_ID))
        .map_err(|_| format!("a Quantity cannot be negative ({scaled})"))
}

fn side(fields: &Map<String, Value>) -> Adapted<CreateSide> {
    match fields.get("side") {
        Some(Value::String(s)) if s == "BUY" => Ok(CreateSide::Buy),
        Some(Value::String(s)) if s == "SELL" => Ok(CreateSide::Sell),
        Some(other) => Err(format!("side {other} is no CreateSide")),
        None => Err("a CreateSide is required".into()),
    }
}

fn fee_asset(value: &Value) -> Adapted<FeeAsset> {
    match value.as_str() {
        Some("BASE") => Ok(FeeAsset::Base),
        Some("QUOTE") => Ok(FeeAsset::Quote),
        _ => Err(format!("fee asset {value} is no FeeAsset")),
    }
}

fn unknown(fields: &Map<String, Value>, known: &[&str]) -> Adapted<()> {
    let extra: Vec<_> = fields
        .keys()
        .filter(|k| !known.contains(&k.as_str()))
        .collect();
    if extra.is_empty() {
        Ok(())
    } else {
        Err(format!("no input for {extra:?}"))
    }
}

fn source(value: &Value) -> Adapted<polyester::models::TriggerPriceSourceKind> {
    Err(format!(
        "trigger price source {value} is no TriggerPriceSourceKind"
    ))
}

fn slippage(fields: &Map<String, Value>) -> Adapted<Option<MaxSlippage>> {
    match (fields.get("maxSlippageTicks"), fields.get("maxSlippageBps")) {
        (Some(_), Some(_)) => Err("a MaxSlippage is ticks or bps, not both".into()),
        (Some(t), None) => Ok(Some(MaxSlippage::Ticks(int(t)))),
        (None, Some(b)) => Ok(Some(MaxSlippage::Bps(int(b) as i32))),
        (None, None) => Ok(None),
    }
}

/// An attached or OCO leg's price and child: a limit child's price, or none
/// for a market child. A leg without one execution in its child is none of
/// the SDK's.
fn leg_child(leg: &Map<String, Value>) -> Adapted<Option<Price>> {
    let Some(child) = leg.get("child").and_then(Value::as_object) else {
        return Err("a leg without a child is the SDK's market child".into());
    };
    unknown(child, &["marketIoc", "limitGtc"])?;
    match (child.get("marketIoc"), child.get("limitGtc")) {
        (Some(market), None) if market.as_object().is_some_and(Map::is_empty) => Ok(None),
        (None, Some(limit)) => {
            let limit = limit.as_object().expect("a limit child");
            unknown(limit, &["priceTicks"])?;
            limit
                .get("priceTicks")
                .map(price)
                .transpose()?
                .ok_or_else(|| "a limit child without a price".to_owned())
                .map(Some)
        }
        _ => Err("a child with no one execution is none of the SDK's".into()),
    }
}

fn risk_leg(leg: &Value) -> Adapted<RiskLeg> {
    let leg = leg.as_object().expect("a leg");
    unknown(leg, &["triggerPriceTicks", "triggerPriceSource", "child"])?;
    let mut out = RiskLeg::market(Price::from_ticks(1, Some(PAIR.into())).unwrap());
    out.trigger_price = leg.get("triggerPriceTicks").map(price).transpose()?;
    if let Some(value) = leg.get("triggerPriceSource") {
        out = out.with_trigger_price_source(source(value)?);
    }
    match leg_child(leg)? {
        Some(limit) => {
            out.order_type = Some(CreateOrderType::Limit);
            out.limit_price = Some(limit);
        }
        None => out.order_type = Some(CreateOrderType::Market),
    }
    Ok(out)
}

fn trailing(value: &Value) -> Adapted<TrailingStop> {
    let fields = value.as_object().expect("a trailing stop");
    unknown(
        fields,
        &[
            "trailingDistanceTicks",
            "trailingDistanceBps",
            "maxSlippageTicks",
            "maxSlippageBps",
            "activationPriceTicks",
            "limitPriceTicks",
            "triggerPriceSource",
        ],
    )?;
    let distance = match (
        fields.get("trailingDistanceTicks"),
        fields.get("trailingDistanceBps"),
    ) {
        (Some(_), Some(_)) => return Err("a TrailingDistance is ticks or bps, not both".into()),
        (Some(t), None) => Some(TrailingDistance::Ticks(int(t))),
        (None, Some(b)) => Some(TrailingDistance::Bps(int(b) as i32)),
        (None, None) => None,
    };
    let mut out = TrailingStop::new(TrailingDistance::Bps(100));
    out.distance = distance;
    out.max_slippage = slippage(fields)?;
    out.activation_price = fields.get("activationPriceTicks").map(price).transpose()?;
    out.limit_price = fields.get("limitPriceTicks").map(price).transpose()?;
    if let Some(value) = fields.get("triggerPriceSource") {
        out = out.with_trigger_price_source(source(value)?);
    }
    Ok(out)
}

/// 2026-01-01T00:00:00Z as a [`SystemTime`].
fn timestamp(value: &Value) -> Adapted<SystemTime> {
    let text = value.as_str().expect("a timestamp");
    let (date, time) = text
        .strip_suffix('Z')
        .and_then(|t| t.split_once('T'))
        .ok_or_else(|| format!("timestamp {text} is not UTC"))?;
    let d: Vec<i64> = date.split('-').map(|p| p.parse().unwrap()).collect();
    let t: Vec<u64> = time.split(':').map(|p| p.parse().unwrap()).collect();
    // Days from 1970-01-01 to the civil date (Howard Hinnant's algorithm).
    let (y, m) = if d[1] <= 2 {
        (d[0] - 1, d[1] + 9)
    } else {
        (d[0], d[1] - 3)
    };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d[2] - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = (era * 146_097 + doe - 719_468) as u64;
    Ok(UNIX_EPOCH + Duration::from_secs(days * 86_400 + t[0] * 3_600 + t[1] * 60 + t[2]))
}

/// An `OrderIntent` as the SDK's create params.
fn order(intent: &Value) -> Adapted<CreateOrderParams> {
    let fields = intent.as_object().expect("an order");
    unknown(
        fields,
        &[
            "symbolId",
            "side",
            "baseQtyScaled",
            "maxQuoteDebitScaled",
            "quoteProceedsScaled",
            "clientOrderId",
            "feeAsset",
            "selfTradePreventionMode",
            "attachedRisk",
            "peg",
            "marketIoc",
            "limitGtc",
            "limitIoc",
            "limitFok",
            "limitGtd",
        ],
    )?;
    let executions: Vec<_> = ["marketIoc", "limitGtc", "limitIoc", "limitFok", "limitGtd"]
        .into_iter()
        .filter(|name| fields.contains_key(*name))
        .collect();
    let (order_type, tif, execution) = match executions.as_slice() {
        [] => return Err("a CreateOrderType is required".into()),
        [name] => {
            let tif = match *name {
                "marketIoc" => None,
                "limitGtc" => Some(CreateTimeInForce::Gtc),
                "limitIoc" => Some(CreateTimeInForce::Ioc),
                "limitFok" => Some(CreateTimeInForce::Fok),
                _ => Some(CreateTimeInForce::Gtd),
            };
            let order_type = if *name == "marketIoc" {
                CreateOrderType::Market
            } else {
                CreateOrderType::Limit
            };
            (
                order_type,
                tif,
                fields[*name].as_object().expect("an execution"),
            )
        }
        _ => return Err("two executions".into()),
    };
    let symbol_id = fields.get("symbolId").map(|v| int(v) as u32);
    let symbol = if symbol_id == Some(PAIR_ID) { PAIR } else { "" };
    let mut p = CreateOrderParams::new(symbol, side(fields)?, order_type);
    p.symbol_id = symbol_id;
    p.time_in_force = tif;
    p.quantity = fields.get("baseQtyScaled").map(base_qty).transpose()?;
    p.max_quote_debit_scaled = fields
        .get("maxQuoteDebitScaled")
        .map(quote_qty)
        .transpose()?;
    p.quote_proceeds_scaled = fields
        .get("quoteProceedsScaled")
        .map(quote_qty)
        .transpose()?;
    p.client_order_id = fields
        .get("clientOrderId")
        .map(|v| v.as_str().expect("an ID").to_owned());
    p.fee_asset = fields.get("feeAsset").map(fee_asset).transpose()?;
    if let Some(value) = fields.get("selfTradePreventionMode") {
        let name = value.as_str().unwrap_or_default();
        p.self_trade_prevention = Some(match name {
            _ if name.ends_with("EXPIRE_TAKER") => OrderSelfTradePrevention::ExpireTaker,
            _ if name.ends_with("EXPIRE_MAKER") => OrderSelfTradePrevention::ExpireMaker,
            _ if name.ends_with("EXPIRE_BOTH") => OrderSelfTradePrevention::ExpireBoth,
            _ if name.ends_with("DECREMENT") => OrderSelfTradePrevention::Decrement,
            _ => {
                return Err(format!(
                    "self-trade prevention {value} is no OrderSelfTradePrevention"
                ));
            }
        });
    }
    if let Some(peg) = fields.get("peg").and_then(Value::as_object) {
        let reference = match peg.get("reference").and_then(Value::as_str) {
            Some("BEST_BID") => PegReference::BestBid,
            Some("BEST_ASK") => PegReference::BestAsk,
            Some(other) => return Err(format!("peg reference {other} is no PegReference")),
            None => match peg.get("reference") {
                Some(other) => return Err(format!("peg reference {other} is no PegReference")),
                None => return Err("an OrderPeg requires a PegReference".into()),
            },
        };
        let offset = peg.get("offsetIncrements").map(int).unwrap_or(0);
        p.peg = Some(OrderPeg::new(reference, offset));
    }
    if let Some(risk) = fields.get("attachedRisk").and_then(Value::as_object) {
        unknown(risk, &["takeProfit", "stopLoss", "trailingStop", "oco"])?;
        p.attached_risk = Some(AttachedRisk {
            take_profit: risk.get("takeProfit").map(risk_leg).transpose()?,
            stop_loss: risk.get("stopLoss").map(risk_leg).transpose()?,
            trailing_stop: risk.get("trailingStop").map(trailing).transpose()?,
            oco: risk.get("oco").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    unknown(
        execution,
        &[
            "priceTicks",
            "postOnly",
            "displayQtyScaled",
            "expireAt",
            "clientRefPriceTicks",
            "maxSlippageTicks",
            "maxSlippageBps",
        ],
    )?;
    p.price = execution.get("priceTicks").map(price).transpose()?;
    p.post_only = execution.get("postOnly").and_then(Value::as_bool);
    p.display_quantity = execution
        .get("displayQtyScaled")
        .map(base_qty)
        .transpose()?;
    p.expire_at = execution.get("expireAt").map(timestamp).transpose()?;
    p.market_client_ref_price = execution
        .get("clientRefPriceTicks")
        .map(price)
        .transpose()?;
    p.market_max_slippage = slippage(execution)?;
    Ok(p)
}

fn preview(p: &CreateOrderParams) -> PreviewOrderParams {
    let mut v = PreviewOrderParams::new(&p.symbol, p.side, p.order_type);
    v.symbol_id = p.symbol_id;
    v.quantity = p.quantity.clone();
    v.display_quantity = p.display_quantity.clone();
    v.max_quote_debit_scaled = p.max_quote_debit_scaled.clone();
    v.quote_proceeds_scaled = p.quote_proceeds_scaled.clone();
    v.price = p.price.clone();
    v.peg = p.peg;
    v.time_in_force = p.time_in_force;
    v.client_order_id = p.client_order_id.clone();
    v.post_only = p.post_only;
    v.market_client_ref_price = p.market_client_ref_price.clone();
    v.fee_asset = p.fee_asset;
    v.self_trade_prevention = p.self_trade_prevention;
    v.market_max_slippage = p.market_max_slippage;
    v.attached_risk = p.attached_risk.clone();
    v.expire_at = p.expire_at;
    v
}

/// A `TriggerIntent` as the SDK's trigger create params.
fn trigger(intent: &Value) -> Adapted<CreateTriggerParams> {
    let fields = intent.as_object().expect("a trigger");
    unknown(
        fields,
        &[
            "symbolId",
            "qtyScaled",
            "clientTriggerId",
            "feeAsset",
            "selfTradePreventionMode",
            "stopLoss",
            "takeProfit",
            "trailingStop",
            "twap",
            "pov",
        ],
    )?;
    let strategies: Vec<_> = [
        ("stopLoss", CreateTriggerType::StopLoss),
        ("takeProfit", CreateTriggerType::TakeProfit),
        ("trailingStop", CreateTriggerType::TrailingStop),
        ("twap", CreateTriggerType::Twap),
        ("pov", CreateTriggerType::Pov),
    ]
    .into_iter()
    .filter(|(name, _)| fields.contains_key(*name))
    .collect();
    let [(name, trigger_type)] = strategies.as_slice() else {
        return Err("not one strategy".into());
    };
    let strategy = fields[*name].as_object().expect("a strategy");
    // A stop-loss's or take-profit's child, or a TWAP's slices.
    let child = strategy
        .get("child")
        .and_then(Value::as_object)
        .unwrap_or(strategy);
    // A trailing stop's maximum is its own field, and a POV places limit
    // slices at its limit price.
    let (order_type, child_limit) = match (child.get("marketIoc"), child.get("limitGtc")) {
        (Some(_), None) => (CreateOrderType::Market, None),
        (None, Some(limit)) => (CreateOrderType::Limit, limit.get("priceTicks")),
        _ if *trigger_type == CreateTriggerType::Pov => (CreateOrderType::Limit, None),
        _ => (CreateOrderType::Market, None),
    };
    let mut p = CreateTriggerParams::new(
        PAIR,
        *trigger_type,
        side(strategy)?,
        order_type,
        base_qty(&fields["qtyScaled"])?,
    );
    p.client_trigger_id = fields
        .get("clientTriggerId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    p.fee_asset = fields.get("feeAsset").map(fee_asset).transpose()?;
    p.self_trade_prevention_mode = fields
        .get("selfTradePreventionMode")
        .map(|v| v.to_string().trim_matches('"').to_lowercase());
    p.trigger_price = strategy.get("triggerPriceTicks").map(price).transpose()?;
    p.limit_price = strategy
        .get("limitPriceTicks")
        .or(child_limit)
        .map(price)
        .transpose()?;
    p.activation_price = strategy
        .get("activationPriceTicks")
        .map(price)
        .transpose()?;
    p.trigger_price_source = strategy
        .get("triggerPriceSource")
        .map(|v| v.to_string().trim_matches('"').to_lowercase());
    p.trailing_distance_ticks = strategy.get("trailingDistanceTicks").map(int);
    p.trailing_distance_bps = strategy.get("trailingDistanceBps").map(|v| int(v) as i32);
    let slip = match child.get("marketIoc").and_then(Value::as_object) {
        Some(market) if child != strategy => slippage(strategy)?.or(slippage(market)?),
        _ => slippage(strategy)?,
    };
    match slip {
        Some(MaxSlippage::Ticks(t)) => p.max_slippage_ticks = Some(t),
        Some(MaxSlippage::Bps(b)) => p.max_slippage_bps = Some(b),
        _ => {}
    }
    if let Some(duration) = strategy.get("durationMs") {
        if *trigger_type == CreateTriggerType::Twap {
            p.twap_duration_ms = Some(int(duration));
        } else {
            p.pov_duration_ms = Some(int(duration));
        }
    }
    p.twap_slice_interval_ms = strategy.get("sliceIntervalMs").map(int);
    p.pov_participation_rate_bps = strategy.get("participationRateBps").map(|v| int(v) as i32);
    Ok(p)
}

fn oco_leg(leg: &Value) -> Adapted<OcoLegParams> {
    let leg = leg.as_object().expect("a leg");
    unknown(leg, &["triggerPriceTicks", "triggerPriceSource", "child"])?;
    let trigger = leg
        .get("triggerPriceTicks")
        .map(price)
        .transpose()?
        .ok_or_else(|| "an OcoLegParams requires a trigger price".to_owned())?;
    let mut out = match leg_child(leg)? {
        Some(limit) => OcoLegParams::limit(trigger, limit),
        None => OcoLegParams::market(trigger),
    };
    out.trigger_price_source = leg
        .get("triggerPriceSource")
        .map(|v| v.to_string().trim_matches('"').to_lowercase());
    Ok(out)
}

fn oco(intent: &Value) -> Adapted<CreateOcoParams> {
    let fields = intent.as_object().expect("an OCO");
    unknown(
        fields,
        &[
            "symbolId",
            "qtyScaled",
            "clientListId",
            "side",
            "takeProfit",
            "stopLoss",
            "selfTradePreventionMode",
        ],
    )?;
    let mut p = CreateOcoParams::new(
        PAIR,
        side(fields)?,
        base_qty(&fields["qtyScaled"])?,
        oco_leg(&fields["takeProfit"])?,
        oco_leg(&fields["stopLoss"])?,
    );
    p.client_list_id = fields
        .get("clientListId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok(p)
}

/// A client whose server records every request and answers none, with a
/// spot catalog that lists the vectors' pair.
async fn client() -> (Client, Arc<Mutex<Vec<String>>>, MockHttpServer) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_server = seen.clone();
    let http = MockHttpServer::spawn(move |req| {
        seen_server.lock().unwrap().push(req.path.clone());
        HttpScript::NotFound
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
            "pairs": [{
                "symbol": PAIR,
                "symbol_id": PAIR_ID,
                "base_quantity_scale": BASE_SCALE,
                "quote_quantity_scale": QUOTE_SCALE
            }]
        }))
        .expect("catalog");
    (client, seen, http)
}

/// `v`'s outcome, `sent`, `not expressible`, `mismatch` or `match`, and what
/// the SDK did.
async fn outcome(client: &Client, seen: &Mutex<Vec<String>>, v: &Vector) -> (String, String) {
    let before = seen.lock().unwrap().len();
    let call = async {
        match v.method.as_str() {
            "CreateOrder" => Ok(client
                .orders
                .create(order(&v.request["order"])?)
                .await
                .map(drop)),
            "PreviewOrder" => Ok(client
                .orders
                .preview(preview(&order(&v.request["order"])?))
                .await
                .map(drop)),
            "BatchCreateOrders" => {
                let items = v.request["items"]
                    .as_array()
                    .expect("items")
                    .iter()
                    .map(order)
                    .collect::<Adapted<Vec<_>>>()?;
                // A request ID left out is empty on the wire, and the SDK
                // generates one in place of an empty one.
                let Some(request_id) = v.request["requestId"].as_str() else {
                    return Err("the SDK generates a request ID for an empty one".into());
                };
                let request_id = request_id.to_owned();
                Ok(client
                    .orders
                    .batch_create(items, SubAccountScope::Default, Some(request_id))
                    .await
                    .map(drop))
            }
            "CreateTrigger" => Ok(client
                .triggers
                .create(trigger(&v.request["trigger"])?)
                .await
                .map(drop)),
            "CreateOco" => Ok(client
                .triggers
                .create_oco(oco(&v.request["oco"])?)
                .await
                .map(drop)),
            other => Err(format!("no SDK call for {other}")),
        }
    };
    let result = match call.await {
        Err(reason) => return ("not expressible".into(), reason),
        Ok(result) => result,
    };
    if seen.lock().unwrap().len() > before {
        return ("sent".into(), "sent".into());
    }
    match result {
        Err(Error::Api {
            code,
            violations,
            answer: None,
            ..
        }) => {
            let code = code.trim_start_matches("ERROR_CODE_").to_owned();
            let (path, rule) = violations
                .first()
                .map(|v| (v.field_path.clone(), v.rule_id.clone()))
                .unwrap_or_default();
            if code == v.code && path == v.field_path && rule == v.rule_id {
                ("match".into(), String::new())
            } else if path.is_empty() && rule.is_empty() {
                (
                    "mismatch".into(),
                    format!("SDK answers {code}, no violation"),
                )
            } else {
                (
                    "mismatch".into(),
                    format!("SDK answers {code} {path} / {rule}"),
                )
            }
        }
        Err(Error::Validation(_)) => ("mismatch".into(), "SDK refuses it with no code".into()),
        other => ("mismatch".into(), format!("SDK answers {other:?}")),
    }
}

fn lists() -> [(&'static str, &'static [(&'static str, &'static str)]); 3] {
    [
        ("sent", SENT),
        ("not expressible", NOT_EXPRESSIBLE),
        ("mismatch", EXPECTED_MISMATCH),
    ]
}

#[test]
fn every_list_entry_names_a_vector_and_no_vector_is_listed_twice() {
    let names: BTreeSet<_> = vectors().into_iter().map(|v| v.key).collect();
    let mut listed = BTreeMap::new();
    let mut failures = Vec::new();
    for (kind, entries) in lists() {
        for (key, reason) in entries {
            if !names.contains(*key) {
                failures.push(format!("{key} ({kind}): names no vector"));
            }
            if reason.trim().is_empty() {
                failures.push(format!("{key}: no reason"));
            }
            if let Some(other) = listed.insert(*key, kind) {
                failures.push(format!("{key}: listed as {other} and {kind}"));
            }
        }
    }
    assert_eq!(
        names.len(),
        vectors().len(),
        "two vectors share a method and name"
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn each_vector_answers_as_its_triage_says() {
    let (client, seen, _http) = client().await;
    let mut failures = Vec::new();
    for v in vectors() {
        let (got, detail) = outcome(&client, &seen, &v).await;
        let listed = lists()
            .into_iter()
            .find(|(_, entries)| entries.iter().any(|(key, _)| *key == v.key))
            .map_or("match", |(kind, _)| kind);
        if got != listed {
            failures.push(format!("{}: {got} ({detail}), triaged as {listed}", v.key));
        }
    }
    assert!(
        failures.is_empty(),
        "{} vector(s) differ from their triage:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
