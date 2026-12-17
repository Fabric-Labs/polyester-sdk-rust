//! A ladder create's levels previewed against its pair, for
//! [`Manager::preview_ladder`](super::Manager::preview_ladder).
//!
//! The arithmetic is exact integer arithmetic, never floating point.

use super::floor::{Exact, parse_decimal_text, quantity_value, step_size};
use crate::errors::{Error, Result};
use crate::models::ladder::Natural;
use crate::models::{CreateTriggerParams, LadderLevel};
use crate::types::{Price, Quantity, QuantityDomain};
use serde_json::Value;

/// Price ticks per quote unit: every price is in quote units times 10^9.
const PRICE_SCALE: u32 = 9;

/// A pair row's field, by its snake_case or camelCase name. Null or an
/// empty string is absent.
fn row_field<'a>(row: &'a Value, snake: &str, camel: &str) -> Option<&'a Value> {
    let present = |v: &&Value| !v.is_null() && v.as_str() != Some("");
    row.get(snake)
        .filter(present)
        .or_else(|| row.get(camel).filter(present))
}

/// A non-negative decimal field of the pair row, `None` when absent.
fn row_decimal(row: &Value, snake: &str, camel: &str, symbol: &str) -> Result<Option<Exact>> {
    let text = match row_field(row, snake, camel) {
        None => return Ok(None),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(n)) if n.is_u64() => n.to_string(),
        Some(_) => {
            return Err(Error::validation(format!(
                "catalog {snake} for {symbol:?} must be a decimal string"
            )));
        }
    };
    match parse_decimal_text(&text) {
        Some((false, value)) => Ok(Some(value)),
        _ => Err(Error::validation(format!(
            "catalog {snake} for {symbol:?} must be a non-negative decimal string, not {text}"
        ))),
    }
}

/// The pair's tick size in price ticks.
fn tick_ticks(row: &Value, symbol: &str) -> Result<i64> {
    let tick = row_decimal(row, "tick_size", "tickSize", symbol)?
        .ok_or_else(|| Error::validation(format!("catalog tick_size for {symbol:?} is missing")))?;
    match tick.floor_units(PRICE_SCALE) {
        Some((units, false)) if units > 0 => i64::try_from(units).map_err(|_| {
            Error::validation(format!("catalog tick_size for {symbol:?} is too large"))
        }),
        _ => Err(Error::validation(format!(
            "catalog tick_size {} for {symbol:?} is not a positive whole number of price ticks",
            tick.shown()
        ))),
    }
}

/// A price's ticks: positive, on the pair, and on its tick size.
fn price_on_tick(price: &Price, symbol: &str, tick: i64, field: &str) -> Result<i64> {
    price.compatible_with(Some(symbol))?;
    let ticks = price.as_ticks();
    if ticks <= 0 {
        return Err(Error::validation(format!("{field} must be positive")));
    }
    if ticks % tick != 0 {
        return Err(Error::validation(format!(
            "{field} {ticks} is not on {symbol}'s tick size of {tick} price ticks"
        )));
    }
    Ok(ticks)
}

/// The create's level prices in ticks, from the lowest to the highest: its
/// custom prices, or its range's levels at `floor(i * span / (levels - 1))`
/// ticks of the pair above the minimum.
fn level_prices(params: &CreateTriggerParams, symbol: &str, tick: i64) -> Result<Vec<i64>> {
    if let Some(prices) = &params.ladder_prices {
        let mut out = Vec::with_capacity(prices.len());
        for (i, price) in prices.iter().enumerate() {
            let ticks = price_on_tick(price, symbol, tick, &format!("ladder_prices[{i}]"))?;
            if out.last().is_some_and(|last| *last >= ticks) {
                return Err(Error::validation(format!(
                    "ladder_prices[{i}] must be above the price before it: prices increase strictly"
                )));
            }
            out.push(ticks);
        }
        return Ok(out);
    }
    let (Some(min), Some(max), Some(levels)) = (
        params.ladder_price_min.as_ref(),
        params.ladder_price_max.as_ref(),
        params.ladder_levels,
    ) else {
        return Err(Error::validation(
            "a ladder needs ladder_prices, or ladder_price_min, ladder_price_max and ladder_levels",
        ));
    };
    let min = price_on_tick(min, symbol, tick, "ladder_price_min")?;
    let max = price_on_tick(max, symbol, tick, "ladder_price_max")?;
    if max <= min {
        return Err(Error::validation(
            "ladder_price_max must be above ladder_price_min",
        ));
    }
    let levels = usize::try_from(levels)
        .ok()
        .filter(|n| *n >= 2)
        .ok_or_else(|| Error::validation(format!("ladder_levels {levels} is below 2")))?;
    let span = i128::from((max - min) / tick);
    let steps = (levels - 1) as i128;
    if span < steps {
        return Err(Error::validation(format!(
            "the ladder range holds {span} ticks of {symbol}, fewer than the {steps} its {levels} levels need"
        )));
    }
    Ok((0..levels as i128)
        .map(|i| min + ((i * span / steps) as i64) * tick)
        .collect())
}

/// See [`Manager::preview_ladder`](super::Manager::preview_ladder).
pub(super) fn preview(
    row: &Value,
    symbol: &str,
    symbol_id: u32,
    scale: u32,
    step: Option<&Value>,
    params: &CreateTriggerParams,
) -> Result<Vec<LadderLevel>> {
    let distribution = params
        .ladder_distribution
        .as_ref()
        .ok_or_else(|| Error::validation("a ladder requires ladder_distribution"))?;
    let tick = tick_ticks(row, symbol)?;
    let prices = level_prices(params, symbol, tick)?;

    let step = step_size(step, symbol)?;
    let step_units = match step.floor_units(scale) {
        Some((units, false)) if units > 0 => units,
        _ => {
            return Err(Error::validation(format!(
                "catalog step_size {} for {symbol:?} is not a whole number of \
                 base_quantity_scale {scale} units",
                step.shown()
            )));
        }
    };
    let qty = quantity_value((&params.qty).into(), symbol, symbol_id, scale)?;
    let units = match qty.floor_units(scale) {
        Some((units, false)) => units,
        Some((_, true)) => {
            return Err(Error::validation(format!(
                "qty {} has more decimals than {symbol}'s base_quantity_scale {scale}",
                qty.shown()
            )));
        }
        None => return Err(Error::validation("qty exceeds int64 range")),
    };
    if units == 0 || units % step_units != 0 {
        return Err(Error::validation(format!(
            "qty {} is not a positive whole number of {symbol}'s step_size {}",
            qty.shown(),
            step.shown()
        )));
    }
    let lots = distribution.split_lots(units / step_units, prices.len())?;

    let min_qty = row_decimal(row, "min_qty_base", "minQtyBase", symbol)?;
    let min_notional = row_decimal(row, "min_notional_quote", "minNotionalQuote", symbol)?;
    let mut levels = Vec::with_capacity(prices.len());
    for (i, (lots, price)) in lots.into_iter().zip(prices).enumerate() {
        // At most `units`, so inside the int64 range.
        let level_units = lots * step_units;
        if level_units == 0 {
            return Err(Error::validation(format!(
                "ladder level {i} gets no lot of {symbol}'s step_size {}: raise qty or use fewer levels",
                step.shown()
            )));
        }
        // level_units / 10^scale >= digits / 10^exp, in integers.
        let held = Natural::from_u64(level_units);
        if let Some(min) = &min_qty
            && held.mul_pow10(min.exp) < Natural::from_digits(&min.digits).mul_pow10(scale as usize)
        {
            return Err(Error::validation(format!(
                "ladder level {i} quantity is below {symbol}'s min_qty_base {}",
                min.shown()
            )));
        }
        // level_units / 10^scale * price / 10^9 >= digits / 10^exp.
        if let Some(min) = &min_notional
            && held.mul_u64(price as u64).mul_pow10(min.exp)
                < Natural::from_digits(&min.digits).mul_pow10(scale as usize + PRICE_SCALE as usize)
        {
            return Err(Error::validation(format!(
                "ladder level {i} notional is below {symbol}'s min_notional_quote {}",
                min.shown()
            )));
        }
        levels.push(LadderLevel {
            price: Price::from_ticks(price, Some(symbol.to_owned()))?,
            qty: Quantity::from_scaled(
                level_units as i64,
                Some(scale),
                QuantityDomain::OrderBase,
                Some(symbol.to_owned()),
                Some(symbol_id),
            )?,
        });
    }
    Ok(levels)
}
