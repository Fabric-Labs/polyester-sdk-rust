//! Strict decimal ↔ scaled-integer codecs.

use crate::errors::{Error, Result};
use rust_decimal::Decimal;
use std::str::FromStr;

/// Fixed decimal scale of trading price ticks: one tick is 1e-9 quote units.
pub const PRICE_TICK_SCALE: u32 = 9;
pub const LEDGER_SCALE: u32 = 18;
/// Maximum accepted quantity/ledger scale for public formatters and catalog hydration.
///
/// Values above this are rejected with [`Error::Validation`] instead of allocating
/// pathological padding or panicking in `format!` width formatting (scale ≥ 65535).
pub const MAX_PROTOCOL_SCALE: u32 = 36;
pub const INT64_MAX: i128 = i64::MAX as i128;
pub const INT64_MIN: i128 = i64::MIN as i128;
pub const UINT64_MAX: u128 = u64::MAX as u128;
/// A response timestamp carried as wire `*_ts_ns`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TsNs(u64);

impl TsNs {
    /// Accept a wire `*_ts_ns` value.
    ///
    /// Zero remains the protobuf "not set" sentinel. Shape validation (for
    /// example millisecond vs nanosecond) is left to the producing service.
    pub fn from_wire(value: u64, _context: &str) -> Result<Self> {
        Ok(Self(value))
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub fn optional_string(self) -> String {
        if self.0 == 0 {
            String::new()
        } else {
            self.0.to_string()
        }
    }
}

/// Validate a caller/catalog scale before padding or allocation.
pub fn validate_protocol_scale(scale: u32) -> Result<()> {
    if scale > MAX_PROTOCOL_SCALE {
        return Err(Error::validation(format!(
            "scale {scale} exceeds maximum protocol scale {MAX_PROTOCOL_SCALE}"
        )));
    }
    Ok(())
}

/// Strict non-negative decimal: digits with optional fractional part.
fn decimal_string_from_input(raw: &str, field_name: &str) -> Result<String> {
    let text = raw.trim();
    if text.is_empty() || !is_strict_decimal(text) {
        return Err(Error::validation(format!(
            "{field_name} must be a valid decimal string"
        )));
    }
    Ok(text.to_owned())
}

fn decimal_string_from_decimal(raw: Decimal, field_name: &str) -> Result<String> {
    if raw.is_sign_negative() {
        return Err(Error::validation(format!(
            "{field_name} must be non-negative"
        )));
    }
    let text = format!("{raw}");
    // Normalize trailing zeros from Decimal display.
    let text = if let Some((h, t)) = text.split_once('.') {
        let t = t.trim_end_matches('0');
        if t.is_empty() {
            h.to_owned()
        } else {
            format!("{h}.{t}")
        }
    } else {
        text
    };
    decimal_string_from_input(&text, field_name)
}

/// Strict non-negative decimal form: `digits` or `digits.digits`.
///
/// Matches TypeScript/Go/Python (`^\d+(?:\.\d+)?$`): a trailing bare `.`
/// (e.g. `"65000."`) is rejected. Callers may trim surrounding whitespace
/// before invoking this (same as TS `value.trim()`).
fn is_strict_decimal(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_digit() {
        return false;
    }
    let mut saw_dot = false;
    let mut frac_digits = 0usize;
    for c in chars {
        if c == '.' {
            if saw_dot {
                return false;
            }
            saw_dot = true;
            continue;
        }
        if !c.is_ascii_digit() {
            return false;
        }
        if saw_dot {
            frac_digits += 1;
        }
    }
    !saw_dot || frac_digits > 0
}

fn trim_trailing_frac_zeros(raw: &str) -> String {
    match raw.split_once('.') {
        None => raw.to_owned(),
        Some((int_part, frac_part)) => {
            let frac_part = frac_part.trim_end_matches('0');
            if frac_part.is_empty() {
                if int_part.is_empty() {
                    "0".to_owned()
                } else {
                    int_part.to_owned()
                }
            } else {
                format!("{int_part}.{frac_part}")
            }
        }
    }
}

/// Strict decimal→scaled. Never rounds; excess fractional digits fail.
pub fn try_decimal_to_scaled(decimal: &str, scale: u32) -> std::result::Result<i128, &'static str> {
    if scale > MAX_PROTOCOL_SCALE {
        return Err("scale");
    }
    let raw = decimal.trim();
    if !is_strict_decimal(raw) {
        return Err("invalid");
    }
    let raw = trim_trailing_frac_zeros(raw);
    let (int_part, frac_part) = match raw.split_once('.') {
        Some((i, f)) => (i, f),
        None => (raw.as_str(), ""),
    };
    if frac_part.len() as u32 > scale {
        return Err("precision");
    }
    let mut digits = String::with_capacity(int_part.len() + scale as usize);
    digits.push_str(int_part);
    digits.push_str(frac_part);
    let pad = scale as usize - frac_part.len();
    digits.extend(std::iter::repeat_n('0', pad));
    if digits.is_empty() {
        digits.push('0');
    }
    digits.parse::<i128>().map_err(|_| "invalid")
}

pub fn decimal_to_scaled_str(raw: &str, scale: u32, field_name: &str) -> Result<i128> {
    validate_protocol_scale(scale)?;
    let text = decimal_string_from_input(raw, field_name)?;
    match try_decimal_to_scaled(&text, scale) {
        Ok(v) => Ok(v),
        Err("precision") => Err(Error::validation(format!(
            "{field_name} supports at most {scale} decimal places: {text}"
        ))),
        Err("scale") => Err(Error::validation(format!(
            "{field_name} scale {scale} exceeds maximum protocol scale {MAX_PROTOCOL_SCALE}"
        ))),
        Err(_) => Err(Error::validation(format!(
            "{field_name} must be a valid decimal string"
        ))),
    }
}

pub fn decimal_to_scaled(raw: Decimal, scale: u32, field_name: &str) -> Result<i128> {
    let text = decimal_string_from_decimal(raw, field_name)?;
    decimal_to_scaled_str(&text, scale, field_name)
}

pub fn parse_price_ticks_str(raw: &str, field_name: &str) -> Result<i64> {
    let scaled = decimal_to_scaled_str(raw, PRICE_TICK_SCALE, field_name)?;
    if scaled < 0 {
        return Err(Error::validation(format!(
            "{field_name} must be non-negative"
        )));
    }
    if scaled > INT64_MAX {
        return Err(Error::validation(format!(
            "{field_name} exceeds int64 range"
        )));
    }
    Ok(scaled as i64)
}

pub fn parse_price_ticks(raw: Decimal, field_name: &str) -> Result<i64> {
    let scaled = decimal_to_scaled(raw, PRICE_TICK_SCALE, field_name)?;
    if scaled > INT64_MAX {
        return Err(Error::validation(format!(
            "{field_name} exceeds int64 range"
        )));
    }
    Ok(scaled as i64)
}

pub fn format_price_ticks(ticks: i64) -> String {
    format_scaled(ticks as i128, PRICE_TICK_SCALE)
        .expect("PRICE_TICK_SCALE is within MAX_PROTOCOL_SCALE")
}

pub fn parse_qty_scaled_str(raw: &str, scale: u32, field_name: &str) -> Result<i64> {
    let scaled = decimal_to_scaled_str(raw, scale, field_name)?;
    if scaled <= 0 {
        return Err(Error::validation(format!("{field_name} must be positive")));
    }
    if scale != 18 && scaled > INT64_MAX {
        return Err(Error::validation(format!(
            "{field_name} exceeds int64 range"
        )));
    }
    if scaled > INT64_MAX {
        return Err(Error::validation(format!(
            "{field_name} exceeds int64 range"
        )));
    }
    Ok(scaled as i64)
}

pub fn parse_qty_scaled(raw: Decimal, scale: u32, field_name: &str) -> Result<i64> {
    let text = decimal_string_from_decimal(raw, field_name)?;
    parse_qty_scaled_str(&text, scale, field_name)
}

pub fn format_qty_scaled(qty_scaled: i64, scale: u32) -> Result<String> {
    format_scaled(qty_scaled as i128, scale)
}

/// Format a smaller ledger quantity integer by `10^scale`.
///
/// Scale 0 is a real scale (whole units). Pass [`LEDGER_SCALE`] for
/// 18-decimal balances.
pub fn format_ledger_u64(value: u64, scale: u32) -> Result<String> {
    format_scaled(value as i128, scale)
}

/// Format a full-width unsigned ledger integer string by `10^scale`.
///
/// Balance models expose protobuf `u128` values as decimal strings so no
/// precision is lost. This helper formats those strings without narrowing to
/// `u64` or a floating-point type. Scale 0 is a real scale (whole units); pass
/// [`LEDGER_SCALE`] for 18-decimal balances.
pub fn format_ledger_u128(value: &str, scale: u32) -> Result<String> {
    let digits = value.trim();
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::validation(
            "ledger value must be an unsigned decimal integer string",
        ));
    }
    let digits = digits.trim_start_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    const U128_MAX_DECIMAL: &str = "340282366920938463463374607431768211455";
    if digits.len() > U128_MAX_DECIMAL.len()
        || (digits.len() == U128_MAX_DECIMAL.len() && digits > U128_MAX_DECIMAL)
    {
        return Err(Error::validation("ledger value exceeds u128 range"));
    }
    validate_protocol_scale(scale)?;
    if scale == 0 {
        return Ok(digits.to_owned());
    }
    let width = (scale as usize)
        .checked_add(1)
        .ok_or_else(|| Error::validation("scale width overflow"))?;
    let padded = format!("{digits:0>width$}");
    let (head, tail) = padded.split_at(padded.len() - scale as usize);
    let head = head.trim_start_matches('0');
    let head = if head.is_empty() { "0" } else { head };
    let tail = tail.trim_end_matches('0');
    Ok(if tail.is_empty() {
        head.to_owned()
    } else {
        format!("{head}.{tail}")
    })
}

fn format_scaled(value: i128, scale: u32) -> Result<String> {
    validate_protocol_scale(scale)?;
    if scale == 0 {
        return Ok(value.to_string());
    }
    let neg = value < 0;
    let digits = value.abs().to_string();
    let width = (scale as usize)
        .checked_add(1)
        .ok_or_else(|| Error::validation("scale width overflow"))?;
    let padded = format!("{digits:0>width$}");
    let (head, tail) = padded.split_at(padded.len() - scale as usize);
    let head = head.trim_start_matches('0');
    let head = if head.is_empty() { "0" } else { head };
    let tail = tail.trim_end_matches('0');
    let raw = if tail.is_empty() {
        head.to_owned()
    } else {
        format!("{head}.{tail}")
    };
    Ok(if neg { format!("-{raw}") } else { raw })
}

/// The base58 alphabet of public IDs: no `0`, `O`, `I` or `l`.
const BASE58_ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// Parse a string public ID, refusing one that decodes to 0.
///
/// A string public ID is base58 and only base58, read byte by byte as the
/// server reads it. A digit-only string is base58 too: `"23"` is 60, and an
/// ID with a `0`, such as `"100"`, is refused, never read as decimal. Only
/// the canonical spelling, the one [`format_id`] writes, is accepted: a
/// leading `1` is a base58 zero, so `"123"` would be 60 as well, another
/// spelling of `"23"`, and is refused. Nothing is trimmed: an ID with
/// whitespace anywhere, or with any character outside the alphabet, is
/// refused with [`Error::Validation`] naming `label`. Build string IDs with
/// [`format_id`], or pass the `u64` where the API takes one.
///
/// On the wire 0 is unset and names nothing, so `"1"` (`format_id(0)`) or
/// `"11"` would send a request for an ID the caller did not mean.
pub fn id_to_u64(value: &str, label: &str) -> Result<u64> {
    id_to_u64_or(value, label, Error::validation)
}

/// [`id_to_u64`], with an ID that decodes to 0 refused by `zero`, given the
/// same message. Every other refusal is [`id_to_u64`]'s.
pub(crate) fn id_to_u64_or(
    value: &str,
    label: &str,
    zero: impl FnOnce(String) -> Error,
) -> Result<u64> {
    let id = parse_id(value, label)?;
    if id == 0 {
        return Err(zero(format!("{label} must be a non-zero ID, not 0")));
    }
    if format_id(id) != value {
        return Err(Error::validation(format!(
            "{label} must be a public ID in canonical form, as the SDK writes it (no leading 1)"
        )));
    }
    Ok(id)
}

fn parse_id(value: &str, label: &str) -> Result<u64> {
    if value.is_empty() {
        return Err(Error::validation(format!("{label} must be a base58 ID")));
    }
    if value.chars().any(char::is_whitespace) {
        return Err(Error::validation(format!(
            "{label} must be a base58 ID without whitespace"
        )));
    }
    let mut id: u64 = 0;
    for byte in value.bytes() {
        let digit = BASE58_ALPHABET
            .iter()
            .position(|&c| c == byte)
            .ok_or_else(|| {
                Error::validation(format!(
                    "{label} must be a base58 ID: a character is outside the base58 alphabet"
                ))
            })?;
        id = id
            .checked_mul(58)
            .and_then(|id| id.checked_add(digit as u64))
            .ok_or_else(|| Error::validation(format!("{label} exceeds uint64 range")))?;
    }
    Ok(id)
}

/// Parse an account or sub-account ID as [`id_to_u64`] does, which refuses 0.
///
/// On the wire 0 is unset: sub-account 0 is the main account, and account 0
/// names no account. So `"1"` (`format_id(0)`), `"0"` or `"00"` would address
/// another account than the one named. Omit a sub-account ID to address the
/// main account.
///
/// The ID is taken bare or as the API writes it (`auth.me()` over REST
/// returns `accountId` so): `acc_` and the base58 ID. Only that exact
/// lower-case prefix is taken, once; any other spelling is refused.
pub fn parse_account_id(value: &str, label: &str) -> Result<u64> {
    parse_account_id_or(value, label, Error::validation)
}

/// [`parse_account_id`], with an ID that decodes to 0 refused by `zero`, as
/// [`id_to_u64_or`] refuses it.
pub(crate) fn parse_account_id_or(
    value: &str,
    label: &str,
    zero: impl FnOnce(String) -> Error,
) -> Result<u64> {
    if value == ACCOUNT_REF_PREFIX {
        return Err(Error::validation(format!(
            "{label} must be a base58 ID: {ACCOUNT_REF_PREFIX} names no account without one"
        )));
    }
    id_to_u64_or(bare_account_id(value), label, zero)
}

/// An account or sub-account ID without the `acc_` prefix the API writes
/// before it, taken off once; a bare ID is returned as given.
pub(crate) fn bare_account_id(value: &str) -> &str {
    value.strip_prefix(ACCOUNT_REF_PREFIX).unwrap_or(value)
}

/// The prefix REST puts before an account or sub-account public ID: an
/// account is `acc_` and its base58 ID in REST bodies and in private realtime
/// channel names. [`parse_account_id`] takes an ID with or without it.
pub(crate) const ACCOUNT_REF_PREFIX: &str = "acc_";

/// The prefix REST puts before a transfer ID: `xfr_` and the base58 of its
/// unsigned 128-bit value.
const TRANSFER_REF_PREFIX: &str = "xfr_";

/// A ConnectRPC transfer ID, an unsigned 128-bit integer as a decimal string
/// (as [`crate::models::LedgerTransfer::transfer_id`] carries it), in its
/// REST spelling: `xfr_` and the base58 of the value, as statement and ledger
/// files written from devnet 0.94.2 on name it. `"0"` is `xfr_1`.
///
/// Refused with [`Error::Validation`]: anything but decimal digits, a leading
/// zero, and a value above `u128::MAX`.
pub fn format_transfer_ref(transfer_id: &str) -> Result<String> {
    let bytes = transfer_id.as_bytes();
    let canonical = !bytes.is_empty()
        && bytes.iter().all(u8::is_ascii_digit)
        && (bytes[0] != b'0' || bytes.len() == 1);
    if !canonical {
        return Err(Error::validation(format!(
            "transfer_id {transfer_id:?} must be decimal digits without a leading zero"
        )));
    }
    let mut value = transfer_id.parse::<u128>().map_err(|_| {
        Error::validation(format!(
            "transfer_id {transfer_id:?} is above the largest 128-bit transfer ID"
        ))
    })?;
    let mut digits = Vec::new();
    loop {
        digits.push(BASE58_ALPHABET[(value % 58) as usize]);
        value /= 58;
        if value == 0 {
            break;
        }
    }
    digits.reverse();
    Ok(format!(
        "{TRANSFER_REF_PREFIX}{}",
        String::from_utf8(digits).expect("the base58 alphabet is ASCII")
    ))
}

/// A transfer ID in its REST spelling (`xfr_` and base58, as statement and
/// ledger files written from devnet 0.94.2 on carry it) as the decimal string
/// ConnectRPC uses, for example to match a file's row with
/// [`crate::models::LedgerTransfer::transfer_id`]. `xfr_1` is `"0"`.
///
/// Refused with [`Error::Validation`]: another or no prefix (matched case
/// by case), no digits, a character outside the base58 alphabet, a leading
/// `1` before other digits, and a value above `u128::MAX`.
pub fn parse_transfer_ref(reference: &str) -> Result<String> {
    let refuse = |why: &str| {
        Error::validation(format!(
            "transfer reference {reference:?} {why}; expected xfr_ and a base58 ID"
        ))
    };
    let digits = reference
        .strip_prefix(TRANSFER_REF_PREFIX)
        .ok_or_else(|| refuse("does not start with xfr_"))?;
    if digits.is_empty() || (digits.starts_with('1') && digits.len() > 1) {
        return Err(refuse("is not canonical"));
    }
    let mut value: u128 = 0;
    for byte in digits.bytes() {
        let digit = BASE58_ALPHABET
            .iter()
            .position(|&c| c == byte)
            .ok_or_else(|| refuse("is not base58"))?;
        value = value
            .checked_mul(58)
            .and_then(|v| v.checked_add(digit as u128))
            .ok_or_else(|| refuse("is above the largest 128-bit transfer ID"))?;
    }
    Ok(value.to_string())
}

pub fn format_id(id: u64) -> String {
    if id == 0 {
        return bs58::encode([0u8]).into_string();
    }
    let bytes = id.to_be_bytes();
    let start = bytes.iter().position(|&b| b != 0).unwrap_or(7);
    bs58::encode(&bytes[start..]).into_string()
}

/// Format a uint64 id as base58, or `"0"` when zero (order/trade ids).
pub fn format_uint64_id(id: u64) -> String {
    if id == 0 {
        "0".to_owned()
    } else {
        format_id(id)
    }
}

/// Format a uint64 id the server may leave out as base58: zero is none, so it
/// stays empty instead of becoming `"0"`.
pub(crate) fn format_optional_uint64_id(id: u64) -> String {
    if id == 0 {
        String::new()
    } else {
        format_id(id)
    }
}

/// Format protobuf U128 hi/lo as a decimal string.
pub fn u128_to_str(hi: u64, lo: u64) -> String {
    let value = (u128::from(hi) << 64) | u128::from(lo);
    value.to_string()
}

/// Encode a non-negative scaled integer as protobuf `U128` (hi/lo).
pub fn i128_to_u128(n: i128) -> Result<crate::proto::polyester::r#type::v1::U128> {
    if n < 0 {
        return Err(Error::validation("u128 value must be non-negative"));
    }
    let value = n as u128;
    Ok(crate::proto::polyester::r#type::v1::U128 {
        hi: (value >> 64) as u64,
        lo: value as u64,
        ..Default::default()
    })
}

/// Encode a `u128` as protobuf `U128` (hi/lo).
pub fn u128_to_proto(value: u128) -> crate::proto::polyester::r#type::v1::U128 {
    crate::proto::polyester::r#type::v1::U128 {
        hi: (value >> 64) as u64,
        lo: value as u64,
        ..Default::default()
    }
}

pub fn parse_decimal_input(raw: &str) -> Result<Decimal> {
    Decimal::from_str(raw.trim()).map_err(|_| Error::validation("invalid decimal".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contract's `xfr` vectors (`descriptor/prefixed-public-ids.json`):
    /// a transfer ID's REST spelling is `xfr_` and the base58 of its 128-bit
    /// value, which ConnectRPC carries as a decimal string.
    #[test]
    fn transfer_refs_follow_the_contract_vectors() {
        for (decimal, reference) in [
            ("0", "xfr_1"),
            ("77001", "xfr_Ptc"),
            ("27419385013475392777", "xfr_26eXRnDcxksa"),
            ("18446744073709551616", "xfr_jpXCZedGfVR"),
            (
                "340282366920938463463374607431768211455",
                "xfr_YcVfxkQb6JRzqk5kF2tNLv",
            ),
        ] {
            assert_eq!(format_transfer_ref(decimal).unwrap(), reference);
            assert_eq!(parse_transfer_ref(reference).unwrap(), decimal);
        }
    }

    #[test]
    fn transfer_refs_refuse_what_the_contract_refuses() {
        for decimal in [
            "",
            "01",
            "-1",
            "+1",
            " 1",
            "1 ",
            "tb-transfer",
            "340282366920938463463374607431768211456",
            "xfr_1",
        ] {
            let err = format_transfer_ref(decimal).unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{decimal:?}: {err}");
        }
        for reference in [
            "",
            "xfr_",
            "1",
            "77001",
            "Ptc",
            "XFR_Ptc",
            "ord_Ptc",
            "acc_Ptc",
            " xfr_Ptc",
            "xfr_Ptc ",
            "xfr_11",
            "xfr_1Ptc",
            "xfr_0",
            "xfr_O",
            "xfr_I",
            "xfr_l",
            "xfr_Ptc_2",
            "xfr_YcVfxkQb6JRzqk5kF2tNLw",
            "xfr_22222222222222222222222",
            "xfr_\u{e9}",
        ] {
            let err = parse_transfer_ref(reference).unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{reference:?}: {err}");
        }
    }

    #[test]
    fn price_ticks_round_trip() {
        let ticks = parse_price_ticks_str("1.5", "price").unwrap();
        assert_eq!(ticks, 1_500_000_000);
        assert_eq!(format_price_ticks(ticks), "1.5");
    }

    #[test]
    fn price_ticks_follow_published_q9_tick() {
        // The public contract defines one price tick as 1e-9 quote units.
        assert_eq!(PRICE_TICK_SCALE, 9);
        assert_eq!(parse_price_ticks_str("0.000000001", "price").unwrap(), 1);
        assert_eq!(format_price_ticks(1), "0.000000001");
        assert_eq!(
            parse_price_ticks_str("65000.123456789", "price").unwrap(),
            65_000_123_456_789
        );
        assert_eq!(format_price_ticks(65_000_123_456_789), "65000.123456789");
    }

    #[test]
    fn reject_excess_precision() {
        let err = parse_price_ticks_str("1.1234567891", "price").unwrap_err();
        assert!(err.to_string().contains("at most 9"));
    }

    #[test]
    fn qty_positive() {
        assert!(parse_qty_scaled_str("0", 8, "qty").is_err());
        assert_eq!(parse_qty_scaled_str("0.00000001", 8, "qty").unwrap(), 1);
    }

    #[test]
    fn qty_rejects_excess_precision() {
        let err = parse_qty_scaled_str("1.123456789", 8, "qty").unwrap_err();
        assert!(err.to_string().contains("at most") || err.to_string().contains("precision"));
    }

    #[test]
    fn qty_accepts_trailing_zeros_beyond_scale() {
        // Extra zeros past scale are padding, not extra precision.
        let padded = parse_qty_scaled_str("1.500000000", 8, "qty").unwrap();
        let short = parse_qty_scaled_str("1.5", 8, "qty").unwrap();
        assert_eq!(padded, short);
        assert_eq!(padded, 150_000_000);
        assert!(parse_qty_scaled_str("1.500000001", 8, "qty").is_err());
    }

    #[test]
    fn price_rejects_negative_string() {
        assert!(parse_price_ticks_str("-1", "price").is_err());
    }

    #[test]
    fn price_rejects_trailing_dot_and_accepts_trimmed_whitespace() {
        // TS/Go/Python reject bare trailing dots via `^\d+(?:\.\d+)?$`.
        assert!(parse_price_ticks_str("65000.", "price").is_err());
        assert!(parse_price_ticks_str("65.", "price").is_err());
        // Leading/trailing whitespace is trimmed (TS `value.trim()` parity).
        assert_eq!(
            parse_price_ticks_str(" 65000", "price").unwrap(),
            65_000_000_000_000
        );
        assert_eq!(
            parse_price_ticks_str("65000 ", "price").unwrap(),
            65_000_000_000_000
        );
        assert_eq!(
            parse_price_ticks_str("65000.0", "price").unwrap(),
            65_000_000_000_000
        );
    }

    #[test]
    fn format_qty_scaled_round_trip() {
        assert_eq!(format_qty_scaled(1_000_000, 8).unwrap(), "0.01");
    }

    #[test]
    fn format_rejects_scale_above_max_protocol_scale() {
        assert!(format_qty_scaled(1, MAX_PROTOCOL_SCALE).is_ok());
        assert!(format_qty_scaled(1, MAX_PROTOCOL_SCALE + 1).is_err());
        assert!(format_qty_scaled(1, 65535).is_err());
        assert!(format_ledger_u64(1, 65535).is_err());
        assert!(format_ledger_u128("1", 65535).is_err());
    }

    #[test]
    fn format_full_width_ledger_integer_string() {
        assert_eq!(
            format_ledger_u128("1000000000000000001", 18).unwrap(),
            "1.000000000000000001"
        );
        assert_eq!(format_ledger_u128("000000", 18).unwrap(), "0");
        assert!(format_ledger_u128("-1", 18).is_err());
        assert!(format_ledger_u128("1.5", 18).is_err());
        assert!(format_ledger_u128("340282366920938463463374607431768211456", 18).is_err());
    }

    #[test]
    fn id_round_trip_reads_digit_only_ids_as_base58() {
        // format_id(4) == "5"; a decimal read would wrongly yield 5.
        assert_eq!(format_id(4), "5");
        assert_eq!(id_to_u64("5", "order_id").unwrap(), 4);
        // Zero has its own canonical base58 encoding and must not alias id 1.
        assert_eq!(format_id(0), "1");
        assert_eq!(format_id(1), "2");
        assert_ne!(format_id(0), format_id(1));
        // From 1: id_to_u64 refuses 0, whose encoding is "1".
        for id in 1u64..200 {
            let encoded = format_id(id);
            assert_eq!(
                id_to_u64(&encoded, "id").unwrap(),
                id,
                "round-trip failed for id={id} encoded={encoded}"
            );
        }
    }

    #[test]
    fn format_uint64_id_preserves_wire_zero_as_decimal_zero() {
        assert_eq!(format_uint64_id(0), "0");
        assert_eq!(format_uint64_id(1), "2");
    }

    /// An account or sub-account ID is taken bare or as the API writes it,
    /// `acc_` and the base58 ID, which reads as the same account. Only that
    /// exact prefix is taken, once; other public IDs take no prefix.
    #[test]
    fn parse_account_id_takes_the_acc_prefix_the_api_writes() {
        for id in [1, 60, 2_305_843_009_213_693_953, u64::MAX] {
            let bare = format_id(id);
            assert_eq!(parse_account_id(&bare, "account_id").unwrap(), id);
            assert_eq!(
                parse_account_id(&format!("acc_{bare}"), "account_id").unwrap(),
                id,
                "acc_{bare}"
            );
            // Other IDs take no prefix.
            assert!(id_to_u64(&format!("acc_{bare}"), "order_id").is_err());
        }
        let bare = format_id(60);
        for raw in [
            "acc_".to_owned(),
            format!("acc_acc_{bare}"),
            format!("ACC_{bare}"),
            format!("Acc_{bare}"),
            format!("acc-{bare}"),
            format!("_{bare}"),
            format!(" acc_{bare}"),
            format!("acc_{bare} "),
            format!("acc_ {bare}"),
            format!("acc_1{bare}"),
        ] {
            let err = parse_account_id(&raw, "account_id").unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{raw:?}: {err:?}");
            assert!(err.to_string().contains("account_id"), "{raw:?}: {err}");
        }
        // `acc_` and the base58 zero still names account 0.
        let err = parse_account_id("acc_1", "account_id").unwrap_err();
        assert!(err.to_string().contains("non-zero"), "{err}");
    }

    #[test]
    fn id_to_u64_refuses_decimal_ids() {
        // "10" and "100" are no base58 ID: `0` is outside the alphabet. They
        // are refused, never read as the decimal 10 or 100.
        assert_ne!(format_id(10), "10");
        for raw in ["10", "100"] {
            let err = id_to_u64(raw, "order_id").unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{raw:?}: {err:?}");
            assert!(
                err.to_string().contains("order_id must be a base58 ID"),
                "{raw:?}: {err}"
            );
        }
        assert_eq!(id_to_u64(&format_id(10), "order_id").unwrap(), 10);
        assert_eq!(id_to_u64(&format_id(100), "order_id").unwrap(), 100);
    }

    #[test]
    fn id_to_u64_refuses_ids_that_decode_to_zero() {
        // "1" is the base58 zero, and leading ones add nothing.
        for raw in ["1", "11", "111"] {
            let err = id_to_u64(raw, "trigger_id").unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{raw:?}: {err:?}");
            assert!(err.to_string().contains("trigger_id must be a non-zero ID"));
        }
        // A decimal zero is no base58 ID, and a padded one is not trimmed.
        for raw in ["0", "00", " 1 "] {
            let err = id_to_u64(raw, "trigger_id").unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{raw:?}: {err:?}");
            assert!(
                err.to_string().contains("trigger_id must be a base58 ID"),
                "{raw:?}: {err}"
            );
        }
        assert_eq!(id_to_u64("2", "trigger_id").unwrap(), 1);
        assert_eq!(
            id_to_u64(&format_id(1 << 63), "trigger_id").unwrap(),
            1 << 63
        );
    }

    /// Public IDs are ASCII base58. A digit of another script, or any other
    /// non-ASCII character, is refused, never read as the ASCII ID it looks
    /// like; Unicode spaces are refused, not trimmed.
    #[test]
    fn id_to_u64_refuses_non_ascii_input() {
        for raw in [
            "\u{0662}\u{0663}", // Arabic-Indic 23
            "\u{FF12}\u{FF13}", // full-width 23
            "\u{0E52}\u{0E53}", // Thai 23
            "\u{0665}",         // Arabic-Indic 5
            "\u{FF15}",         // full-width 5
            "2\u{0663}",
            "\u{00A0}23", // no-break space
            "23\u{3000}", // ideographic space
            "\u{2003}23\u{2003}",
            "\u{FEFF}23", // byte order mark
            "2\u{200B}3", // zero-width space
            "\u{0410}B",  // Cyrillic A
        ] {
            let err = id_to_u64(raw, "order_id").unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{raw:?}: {err:?}");
            assert!(err.to_string().contains("order_id"), "{raw:?}: {err}");
            assert!(parse_account_id(raw, "sub_account_id").is_err(), "{raw:?}");
        }
        assert_eq!(id_to_u64("23", "order_id").unwrap(), 60);
        assert!(id_to_u64(" 23\t", "order_id").is_err());
        assert_eq!(id_to_u64(&format_id(100), "order_id").unwrap(), 100);
        assert_eq!(id_to_u64(&format_id(1 << 40), "order_id").unwrap(), 1 << 40);
    }

    /// A string public ID is base58 and only base58, read byte by byte as
    /// the server reads it: a digit-only string is base58 too, so `"123"`
    /// and `"23"` are 60, and a `0` (outside the alphabet) is refused, never
    /// read as decimal. Nothing is trimmed: whitespace anywhere is refused,
    /// naming the field.
    #[test]
    fn id_strings_are_base58_only_and_never_trimmed() {
        for (raw, want) in [("23", 60), ("2", 1), ("z", 57)] {
            assert_eq!(id_to_u64(raw, "order_id").unwrap(), want, "{raw:?}");
        }
        assert_eq!(
            id_to_u64(&format_id(u64::MAX), "order_id").unwrap(),
            u64::MAX
        );
        for raw in [
            "100", "00023", "0", "10", "1000000", "2O", "2I", "2l", "+2", "-2", "2.0",
        ] {
            let err = id_to_u64(raw, "order_id").unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{raw:?}: {err:?}");
            assert!(err.to_string().contains("order_id"), "{raw:?}: {err}");
            assert!(err.to_string().contains("base58"), "{raw:?}: {err}");
        }
        for raw in [" 23", "23 ", "\t23", "23\n", "2 3", " ", "\r\n23"] {
            let err = id_to_u64(raw, "trigger_id").unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{raw:?}: {err:?}");
            let text = err.to_string();
            assert!(
                text.contains("trigger_id") && text.contains("whitespace"),
                "{raw:?}: {text}"
            );
            assert!(parse_account_id(raw, "subaccount_id").is_err(), "{raw:?}");
        }
        // One past u64::MAX in base58 overflows.
        let err = id_to_u64("jpXCZedGfVR", "order_id").unwrap_err();
        assert!(err.to_string().contains("uint64"), "{err}");
        // The formatter's output always parses back.
        for id in [23, 60, 100, 1 << 40] {
            assert_eq!(id_to_u64(&format_id(id), "order_id").unwrap(), id);
        }
    }

    /// A text ID is accepted only in canonical form, `format_id(id)`: a
    /// leading `1` (the base58 zero) adds nothing, so `"123"` would name the
    /// same ID as `"23"` under another spelling. It is refused, naming the
    /// field.
    #[test]
    fn id_to_u64_refuses_non_canonical_text() {
        assert_eq!(id_to_u64("23", "order_id").unwrap(), 60);
        for raw in ["123", "1123", "12", "111111111112", "1z"] {
            let err = id_to_u64(raw, "order_id").unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{raw:?}: {err:?}");
            let text = err.to_string();
            assert!(
                text.contains("order_id") && text.contains("canonical"),
                "{raw:?}: {text}"
            );
            assert!(parse_account_id(raw, "sub_account_id").is_err(), "{raw:?}");
        }
    }

    /// Every canonical ID parses back to its number, and the same ID with a
    /// leading `1` is refused.
    #[test]
    fn canonical_ids_round_trip() {
        let ids = (1u64..5000)
            .chain((0..64).map(|shift| 1u64 << shift))
            .chain((1..64).map(|shift| (1u64 << shift) - 1))
            .chain((1..=10).map(|power| 58u64.pow(power)))
            .chain([u64::MAX - 1, u64::MAX]);
        for id in ids {
            let text = format_id(id);
            assert_eq!(id_to_u64(&text, "order_id").unwrap(), id, "{text:?}");
            assert!(
                id_to_u64(&format!("1{text}"), "order_id").is_err(),
                "1{text}"
            );
        }
    }

    #[test]
    fn id_to_u64_rejects_invalid() {
        assert!(id_to_u64("", "id").is_err());
        assert!(id_to_u64("not a trigger id", "id").is_err());
    }

    #[test]
    fn ts_ns_accepts_millisecond_shaped_and_nanosecond_values() {
        assert_eq!(
            TsNs::from_wire(1_700_000_000_000, "trade")
                .unwrap()
                .optional_string(),
            "1700000000000"
        );
        assert_eq!(
            TsNs::from_wire(1_700_000_000_000_000_000, "trade")
                .unwrap()
                .get(),
            1_700_000_000_000_000_000
        );
        assert_eq!(TsNs::from_wire(0, "trade").unwrap().optional_string(), "");
    }

    #[test]
    fn order_quantity_at_scale_18_stays_within_int64() {
        assert_eq!(
            parse_qty_scaled_str("9.223372036854775807", 18, "qty").unwrap(),
            i64::MAX
        );
        for qty in ["10", "9.223372036854775808", "18.446744073709551615"] {
            let err = parse_qty_scaled_str(qty, 18, "qty").unwrap_err();
            assert!(err.to_string().contains("qty exceeds int64 range"), "{err}");
        }
        let ten = Decimal::from_str("10").unwrap();
        assert!(parse_qty_scaled(ten, 18, "qty").is_err());
        assert!(crate::types::Quantity::from_decimal(ten, 18, None, None).is_err());
        assert!(crate::types::Quantity::from_quote_decimal(ten, 18, None, None).is_err());
    }

    #[test]
    fn order_quantity_at_known_zero_scale_is_whole_units() {
        let qty = crate::types::Quantity::from_decimal_str("1000000", 0, None, Some(5)).unwrap();
        assert_eq!((qty.as_scaled(), qty.scale()), (1_000_000, Some(0)));
        assert_eq!(
            crate::types::resolve_qty_scaled(&qty, 0, None, Some(5)).unwrap(),
            1_000_000
        );
        assert_eq!(
            parse_qty_scaled_str("1000000.000", 0, "qty").unwrap(),
            1_000_000
        );
        let err = parse_qty_scaled_str("1000000.5", 0, "qty").unwrap_err();
        assert!(
            err.to_string()
                .contains("qty supports at most 0 decimal places: 1000000.5"),
            "{err}"
        );
    }

    #[test]
    fn formatters_keep_one_sign_at_min_int64() {
        for (value, scale, text) in [
            (i64::MIN, 0, "-9223372036854775808"),
            (i64::MIN, 9, "-9223372036.854775808"),
            (i64::MIN, 18, "-9.223372036854775808"),
            (i64::MIN, 36, "-0.000000000000000009223372036854775808"),
            (i64::MIN + 1, 9, "-9223372036.854775807"),
            (i64::MIN + 1, 18, "-9.223372036854775807"),
        ] {
            assert_eq!(format_qty_scaled(value, scale).unwrap(), text);
            if scale == PRICE_TICK_SCALE {
                assert_eq!(format_price_ticks(value), text);
            }
        }
    }

    #[test]
    fn decimal_quantity_size_is_bounded_by_the_type() {
        // A Decimal holds at most 28 fractional digits and a 96-bit mantissa,
        // so no Decimal input expands to more than a few dozen digits.
        assert!(Decimal::from_str("1e-1000000").is_err());
        assert!(Decimal::from_scientific("1e-1000000").is_err());
        assert!(Decimal::from_scientific("1e+1000000").is_err());
        let tiny = Decimal::from_scientific("1e-28").unwrap();
        let err = parse_qty_scaled(tiny, 8, "qty").unwrap_err().to_string();
        assert!(err.len() < 120, "{err}");
        let huge = Decimal::MAX;
        let err = parse_qty_scaled(huge, 8, "qty").unwrap_err().to_string();
        assert_eq!(err, "qty exceeds int64 range");
        // Exponent strings are not decimal strings.
        assert!(parse_qty_scaled_str("1e-1000000", 8, "qty").is_err());
    }
}
