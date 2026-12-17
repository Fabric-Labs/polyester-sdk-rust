//! Flooring a quantity onto a pair's grid, for
//! [`Manager::floor_quantity_for_symbol`](super::Manager::floor_quantity_for_symbol).
//!
//! Every value is read as its decimal digits and an exponent, so the
//! arithmetic is exact integer arithmetic, never floating point.

use crate::errors::{Error, Result};
use crate::types::{Quantity, QuantityDomain};
use rust_decimal::Decimal;
use serde_json::Value;

/// A quantity [`Manager::floor_quantity_for_symbol`](super::Manager::floor_quantity_for_symbol)
/// reads: what an order's quantity is built from.
///
/// Each converts with `From`, so the call takes a `&str`, a `&String`, a
/// [`Decimal`] (or `&Decimal`) or a `&`[`Quantity`] as it is. The variants
/// are not named after those types, so the compiler's messages keep naming
/// the types themselves as `Quantity` and `Decimal`.
///
/// It is non-exhaustive, so a later input type is not a breaking change: a
/// `match` on it needs a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum QuantityInput<'a> {
    /// A non-negative decimal string, such as `"123.45678912"`: digits with
    /// an optional `.` and fraction, surrounded by optional ASCII whitespace.
    Text(&'a str),
    /// A non-negative decimal.
    Exact(Decimal),
    /// A base quantity, such as an order's `cum_qty`: read at its own scale,
    /// or at the pair's when it has none. One bound to another pair, or a
    /// quote amount, is refused.
    Base(&'a Quantity),
}

impl<'a> From<&'a str> for QuantityInput<'a> {
    fn from(value: &'a str) -> Self {
        Self::Text(value)
    }
}

impl<'a> From<&'a String> for QuantityInput<'a> {
    fn from(value: &'a String) -> Self {
        Self::Text(value)
    }
}

impl From<Decimal> for QuantityInput<'_> {
    fn from(value: Decimal) -> Self {
        Self::Exact(value)
    }
}

impl From<&Decimal> for QuantityInput<'_> {
    fn from(value: &Decimal) -> Self {
        Self::Exact(*value)
    }
}

impl<'a> From<&'a Quantity> for QuantityInput<'a> {
    fn from(value: &'a Quantity) -> Self {
        Self::Base(value)
    }
}

/// Digits of 10^19, the first unit count above the int64 range.
const INT64_DIGITS: usize = 19;
/// The longest value a message shows in full.
const MAX_SHOWN: usize = 64;

/// A non-negative decimal, exactly: `digits / 10^exp`. `digits` are ASCII
/// digits, leading zeros allowed.
pub(super) struct Exact {
    pub(super) digits: String,
    pub(super) exp: usize,
}

impl Exact {
    pub(super) fn is_zero(&self) -> bool {
        self.digits.bytes().all(|b| b == b'0')
    }

    /// `floor(self * 10^scale)`, and whether a nonzero digit was dropped.
    /// `None` when it is 10^19 or more, past the int64 range, so no integer
    /// built here overflows, however many digits the value has.
    pub(super) fn floor_units(&self, scale: u32) -> Option<(u64, bool)> {
        let scale = scale as usize;
        let (kept, dropped, zeros) = if self.exp <= scale {
            (self.digits.as_str(), false, scale - self.exp)
        } else {
            let keep = self.digits.len().saturating_sub(self.exp - scale);
            let (kept, rest) = self.digits.split_at(keep);
            (kept, rest.bytes().any(|b| b != b'0'), 0)
        };
        let kept = kept.trim_start_matches('0');
        if kept.is_empty() {
            return Some((0, dropped));
        }
        if kept.len() + zeros > INT64_DIGITS {
            return None;
        }
        // At most 19 digits: below 10^19, inside u64.
        let units = kept.parse::<u64>().ok()? * 10u64.pow(zeros as u32);
        Some((units, dropped))
    }

    /// The value in plain notation for a message, cut short when long.
    pub(super) fn shown(&self) -> String {
        if self.is_zero() {
            return "0".to_owned();
        }
        // Padded by hand: a format width above 65,535 panics.
        let zeros = (self.exp + 1).saturating_sub(self.digits.len());
        let digits = "0".repeat(zeros) + &self.digits;
        let (whole, fraction) = digits.split_at(digits.len() - self.exp);
        let whole = whole.trim_start_matches('0');
        let whole = if whole.is_empty() { "0" } else { whole };
        let text = if fraction.is_empty() {
            whole.to_owned()
        } else {
            format!("{whole}.{fraction}")
        };
        if text.len() <= MAX_SHOWN {
            text
        } else {
            format!("{}... ({} characters)", &text[..MAX_SHOWN], text.len())
        }
    }
}

/// `text` as an optional `-` and `digits[.digits]`: whether it is negative,
/// and its value. `None` when it is not such a string.
pub(super) fn parse_decimal_text(text: &str) -> Option<(bool, Exact)> {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let (whole, fraction) = match unsigned.split_once('.') {
        Some((whole, fraction)) if digits(fraction) => (whole, fraction),
        Some(_) => return None,
        None => (unsigned, ""),
    };
    if !digits(whole) {
        return None;
    }
    let exact = Exact {
        digits: format!("{whole}{fraction}"),
        exp: fraction.len(),
    };
    Some((negative, exact))
}

/// The pair's `step_size` from the spot config, as a positive decimal.
pub(super) fn step_size(raw: Option<&Value>, symbol: &str) -> Result<Exact> {
    let text = match raw {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if text.is_empty() => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Number(n)) if n.is_u64() || n.is_i64() => Some(n.to_string()),
        Some(_) => {
            return Err(Error::validation(format!(
                "catalog step_size for {symbol:?} must be a positive decimal string"
            )));
        }
    };
    let Some(text) = text else {
        return Err(Error::validation(format!(
            "catalog step_size for {symbol:?} is missing"
        )));
    };
    let Some((negative, step)) = parse_decimal_text(&text) else {
        return Err(Error::validation(format!(
            "catalog step_size for {symbol:?} must be a positive decimal string"
        )));
    };
    if negative || step.is_zero() {
        return Err(Error::validation(format!(
            "catalog step_size for {symbol:?} must be positive, not {text}"
        )));
    }
    Ok(step)
}

/// `qty` as a non-negative decimal, read exactly. A [`Quantity`] must be a
/// base quantity that fits the pair; one without a scale is at `scale`.
pub(super) fn quantity_value(
    qty: QuantityInput<'_>,
    symbol: &str,
    symbol_id: u32,
    scale: u32,
) -> Result<Exact> {
    let non_negative = || Error::validation("qty must be non-negative");
    match qty {
        QuantityInput::Text(raw) => {
            let text = raw.trim_matches(|c: char| c.is_ascii_whitespace());
            let (negative, value) = parse_decimal_text(text)
                .ok_or_else(|| Error::validation("qty must be a valid decimal string"))?;
            if negative && !value.is_zero() {
                return Err(non_negative());
            }
            Ok(value)
        }
        QuantityInput::Exact(value) => {
            if value.is_sign_negative() && !value.is_zero() {
                return Err(non_negative());
            }
            Ok(Exact {
                digits: value.mantissa().unsigned_abs().to_string(),
                exp: value.scale() as usize,
            })
        }
        QuantityInput::Base(value) => {
            value.compatible_with(
                QuantityDomain::OrderBase,
                None,
                Some(symbol),
                Some(symbol_id),
            )?;
            let scaled = u64::try_from(value.as_scaled()).map_err(|_| non_negative())?;
            Ok(Exact {
                digits: scaled.to_string(),
                exp: value.scale().unwrap_or(scale) as usize,
            })
        }
    }
}

/// `qty` floored onto the grid of the pair `symbol` (`symbol_id`): the
/// largest multiple of `step` in whole units of `scale` that is not larger
/// than `qty`, as a base [`Quantity`] bound to the pair.
pub(super) fn floor_onto_grid(
    symbol: &str,
    symbol_id: u32,
    scale: u32,
    step: Option<&Value>,
    qty: QuantityInput<'_>,
) -> Result<Quantity> {
    let step = step_size(step, symbol)?;
    let step_units = match step.floor_units(scale) {
        Some((0, _)) | Some((_, true)) => {
            return Err(Error::validation(format!(
                "catalog step_size {} for {symbol:?} is not a whole number of \
                 base_quantity_scale {scale} units",
                step.shown()
            )));
        }
        // `None`: a step of 10^19 units or more, larger than any quantity.
        units => units.map(|(units, _)| units),
    };
    let value = quantity_value(qty, symbol, symbol_id, scale)?;
    let units = value
        .floor_units(scale)
        .map(|(units, _)| units)
        .filter(|units| i64::try_from(*units).is_ok())
        .ok_or_else(|| Error::validation("qty exceeds int64 range"))?;
    let floored = step_units.map_or(0, |step| units - units % step);
    // At most `units`, so inside the int64 range.
    let floored =
        i64::try_from(floored).map_err(|_| Error::validation("qty exceeds int64 range"))?;
    if floored == 0 {
        return Err(Error::validation(format!(
            "qty {} floors to zero on {symbol}'s step_size {}",
            value.shown(),
            step.shown()
        )));
    }
    Quantity::from_scaled(
        floored,
        Some(scale),
        QuantityDomain::OrderBase,
        Some(symbol.to_owned()),
        Some(symbol_id),
    )
}
