//! Public IDs as REST and the app write them: the kind's prefix, `_`, and
//! the base58 of the ID, such as `ord_XpsZERAyJ1Z` for an order or
//! `acc_RAi47sggXAD` for an account.
//!
//! The prefix of each kind is the contract's: the `(polyester.api.id_prefix)`
//! of its [`IdKind`] value. Every ID the SDK writes as text carries it, and
//! every ID it takes as text must carry the prefix of the field's kind. The
//! ConnectRPC wire carries the number, and the SDK's `u64` ID fields and
//! parameters stay numbers: [`format_public_id`] writes one as text and
//! [`parse_public_id`] reads one back.
//!
//! Transfer and dust conversion IDs are unsigned 128-bit numbers
//! ([`format_wide_public_id`], [`parse_wide_public_id`]). The kinds the API
//! already writes as finished text (`flow_`, and the hexadecimal `ak_`, `dq_`,
//! `twb_` and `dcl_` handles) are passed through as the API writes them, and
//! have no number to format.
//!
//! ```
//! use polyester::public_id::{IdKind, format_public_id, parse_public_id};
//!
//! let id = parse_public_id(IdKind::Order, "ord_XpsZERAyJ1Z")?;
//! assert_eq!(id, 13_279_700_488_083_146_260);
//! assert_eq!(format_public_id(IdKind::Order, id)?, "ord_XpsZERAyJ1Z");
//! // Another kind's ID, or a bare one, is refused.
//! assert!(parse_public_id(IdKind::Order, "trg_XpsZERAyJ1Z").is_err());
//! assert!(parse_public_id(IdKind::Order, "XpsZERAyJ1Z").is_err());
//! # Ok::<(), polyester::Error>(())
//! ```

#[rustfmt::skip]
mod registry;

pub(crate) use registry::fields;

use crate::errors::{Error, Result};

/// The kind of resource a public ID names, as the contract declares it.
pub use crate::proto::polyester::api::IdKind;

/// How the contract's fields of a kind carry its IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    /// An unsigned 64-bit number (`fixed64` or `uint64`).
    U64,
    /// An unsigned 128-bit number, carried as decimal text.
    U128,
    /// Text the API already writes with its prefix.
    Text,
}

const BASE58_ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// The longest public ID: `setup_` and the 22 base58 digits of `u128::MAX`.
const MAX_PUBLIC_ID_BYTES: usize = 28;

/// The prefix of `kind`'s public IDs, without its `_`, such as `"ord"` for
/// [`IdKind::Order`]; `None` for [`IdKind::Unspecified`] and a kind this SDK
/// does not know.
pub fn id_prefix(kind: IdKind) -> Option<&'static str> {
    registry::entry(kind).map(|(prefix, _)| prefix)
}

/// `id` as a public ID of `kind`: `<prefix>_<base58>`, such as
/// `ord_XpsZERAyJ1Z`. Refused with [`Error::Validation`] for a kind that has
/// no number (the kinds the API writes as finished text, and
/// [`IdKind::Unspecified`]).
pub fn format_public_id(kind: IdKind, id: u64) -> Result<String> {
    format_wide_public_id(kind, u128::from(id))
}

/// [`format_public_id`] for a value up to `u128::MAX`, which only transfer
/// and dust conversion IDs reach: their ConnectRPC fields carry the decimal
/// text of the number. Above `u64::MAX`, any other kind is refused with
/// [`Error::Validation`].
pub fn format_wide_public_id(kind: IdKind, id: u128) -> Result<String> {
    let (prefix, form) = numeric(kind)?;
    if id > max_value(form) {
        return Err(Error::validation(format!(
            "{id} is out of range for a public ID with the {prefix}_ prefix"
        )));
    }
    Ok(prefixed(prefix, id))
}

/// The number a public ID of `kind` names, such as 13279700488083146260 for
/// `ord_XpsZERAyJ1Z`. Only the canonical form is taken: the prefix of `kind`,
/// `_`, and base58 digits without a leading `1` (`<prefix>_1` is 0) and
/// without whitespace. A bare ID, another kind's prefix, a character outside
/// the base58 alphabet or a value above `u64::MAX` is refused with
/// [`Error::Validation`] naming the expected prefix.
pub fn parse_public_id(kind: IdKind, text: &str) -> Result<u64> {
    let (prefix, _) = numeric(kind)?;
    decode(kind, text, u128::from(u64::MAX))
        .map(|value| value as u64)
        .map_err(|refusal| Error::validation(refusal.message("id", prefix)))
}

/// [`parse_public_id`] for a value up to `u128::MAX`, which only transfer and
/// dust conversion IDs reach. For any other kind it is [`parse_public_id`].
pub fn parse_wide_public_id(kind: IdKind, text: &str) -> Result<u128> {
    let (prefix, form) = numeric(kind)?;
    decode(kind, text, max_value(form))
        .map_err(|refusal| Error::validation(refusal.message("id", prefix)))
}

/// The kind and number of a public ID of any kind that has a number, such as
/// `(IdKind::Trigger, 1)` for `trg_2`. Refused with [`Error::Validation`]: a
/// bare ID, an unknown prefix, a kind the API writes as finished text, and
/// anything [`parse_wide_public_id`] refuses.
pub fn parse_any_public_id(text: &str) -> Result<(IdKind, u128)> {
    let refuse = |why: &str| Error::validation(format!("id {why}"));
    let (prefix, _) = split(text).map_err(|refusal| refuse(&refusal.reason()))?;
    let (kind, _, form) = registry::KINDS
        .iter()
        .copied()
        .find(|(_, p, _)| *p == prefix)
        .ok_or_else(|| refuse(&format!("has an unknown public ID prefix {prefix}_")))?;
    if form == Form::Text {
        return Err(refuse(&format!(
            "has the prefix {prefix}_ of IDs the API writes as text, not a number"
        )));
    }
    let value = decode(kind, text, max_value(form))
        .map_err(|refusal| Error::validation(refusal.message("id", prefix)))?;
    Ok((kind, value))
}

/// The prefix and form of `kind`, refused when it has no number.
fn numeric(kind: IdKind) -> Result<(&'static str, Form)> {
    match registry::entry(kind) {
        Some((prefix, form)) if form != Form::Text => Ok((prefix, form)),
        Some((prefix, _)) => Err(Error::validation(format!(
            "{prefix}_ IDs are written by the API as text, and have no number"
        ))),
        None => Err(Error::validation(format!(
            "{kind:?} has no public ID prefix"
        ))),
    }
}

fn max_value(form: Form) -> u128 {
    match form {
        Form::U128 => u128::MAX,
        _ => u128::from(u64::MAX),
    }
}

fn prefixed(prefix: &str, mut value: u128) -> String {
    let mut digits = [0u8; 22];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = BASE58_ALPHABET[(value % 58) as usize];
        value /= 58;
        if value == 0 {
            break;
        }
    }
    let mut out = String::with_capacity(prefix.len() + 1 + digits.len() - at);
    out.push_str(prefix);
    out.push('_');
    out.push_str(std::str::from_utf8(&digits[at..]).expect("the base58 alphabet is ASCII"));
    out
}

/// Why a text is not a public ID of the kind it was read as. The contract
/// names the same classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    Empty,
    /// No `_`: a bare ID, or another spelling.
    MissingKind,
    /// Not `<prefix>_<base58>` in canonical form.
    Malformed,
    UnknownKind(String),
    WrongKind(String),
    OutOfRange,
}

impl Refusal {
    fn reason(&self) -> String {
        match self {
            Refusal::Empty => "is empty".to_owned(),
            Refusal::MissingKind => "has no kind prefix".to_owned(),
            Refusal::Malformed => "is not a public ID in canonical form".to_owned(),
            Refusal::UnknownKind(got) => format!("has an unknown public ID prefix {got}_"),
            Refusal::WrongKind(got) => format!("has the prefix {got}_ of another kind"),
            Refusal::OutOfRange => "is out of range".to_owned(),
        }
    }

    /// The refusal of `label`, an ID that must carry `prefix`.
    pub(crate) fn message(&self, label: &str, prefix: &str) -> String {
        match self {
            Refusal::Empty => {
                format!("{label} must be a public ID with the {prefix}_ prefix, not empty")
            }
            Refusal::MissingKind => format!(
                "{label} must be a public ID with the {prefix}_ prefix, as REST writes it: {prefix}_ and the base58 ID"
            ),
            Refusal::Malformed => format!(
                "{label} must be a public ID in canonical form: {prefix}_ and base58 digits, without a leading 1 or whitespace"
            ),
            Refusal::UnknownKind(got) => format!(
                "{label} must be a public ID with the {prefix}_ prefix, not the unknown prefix {got}_"
            ),
            Refusal::WrongKind(got) => {
                format!("{label} must be a public ID with the {prefix}_ prefix, not {got}_")
            }
            Refusal::OutOfRange => {
                format!("{label} is out of range for a public ID with the {prefix}_ prefix")
            }
        }
    }
}

/// `text`'s prefix and digits, checked for shape only.
fn split(text: &str) -> std::result::Result<(&str, &str), Refusal> {
    if text.is_empty() {
        return Err(Refusal::Empty);
    }
    if text.len() > MAX_PUBLIC_ID_BYTES {
        return Err(Refusal::Malformed);
    }
    let (prefix, digits) = text.split_once('_').ok_or(Refusal::MissingKind)?;
    if !(2..=5).contains(&prefix.len()) || !prefix.bytes().all(|b| b.is_ascii_lowercase()) {
        return Err(Refusal::Malformed);
    }
    Ok((prefix, digits))
}

/// The number `text` names as a public ID of `kind`, at most `max`.
pub(crate) fn decode(kind: IdKind, text: &str, max: u128) -> std::result::Result<u128, Refusal> {
    let (prefix, digits) = split(text)?;
    let Some(expected) = id_prefix(kind) else {
        return Err(Refusal::WrongKind(prefix.to_owned()));
    };
    if prefix != expected {
        return Err(if registry::KINDS.iter().any(|(_, p, _)| *p == prefix) {
            Refusal::WrongKind(prefix.to_owned())
        } else {
            Refusal::UnknownKind(prefix.to_owned())
        });
    }
    if digits.is_empty() || (digits.len() > 1 && digits.starts_with('1')) {
        return Err(Refusal::Malformed);
    }
    // Every character is checked before the range, so an invalid one is
    // malformed however long the ID.
    let mut value: u128 = 0;
    let mut overflow = false;
    for byte in digits.bytes() {
        let digit = BASE58_ALPHABET
            .iter()
            .position(|&c| c == byte)
            .ok_or(Refusal::Malformed)?;
        if !overflow {
            match value
                .checked_mul(58)
                .and_then(|v| v.checked_add(digit as u128))
            {
                Some(v) if v <= max => value = v,
                _ => overflow = true,
            }
        }
    }
    if overflow {
        return Err(Refusal::OutOfRange);
    }
    Ok(value)
}

/// The text an ID field of `kind` carrying `id` is written as: empty for 0,
/// which the wire leaves for none.
pub(crate) fn text(kind: IdKind, id: u64) -> String {
    if id == 0 {
        return String::new();
    }
    match registry::entry(kind) {
        Some((prefix, Form::U64 | Form::U128)) => prefixed(prefix, u128::from(id)),
        // Only a kind with a number is carried as one.
        _ => crate::codecs::scalars::format_id(id),
    }
}

/// [`text`] of an ID the wire may leave out: `None` when it is out or 0.
pub(crate) fn optional_text(kind: IdKind, id: Option<u64>) -> Option<String> {
    id.filter(|id| *id != 0).map(|id| text(kind, id))
}

/// The text of a field of `kind` that carries an unsigned 128-bit ID as
/// decimal text: `<prefix>_<base58>`, empty for `""` and `"0"`. Text that is
/// no canonical decimal number is returned as the API wrote it.
pub(crate) fn decimal_text(kind: IdKind, decimal: &str) -> String {
    if decimal.is_empty() || decimal == "0" {
        return String::new();
    }
    let canonical = decimal.bytes().all(|b| b.is_ascii_digit()) && !decimal.starts_with('0');
    match (registry::entry(kind), canonical) {
        (Some((prefix, Form::U128)), true) => match decimal.parse::<u128>() {
            Ok(value) => prefixed(prefix, value),
            Err(_) => decimal.to_owned(),
        },
        _ => decimal.to_owned(),
    }
}

/// The text of a field of `kind` that carries a bare base58 ID: the prefix
/// before it; empty stays empty, and text that is no canonical base58 ID is
/// returned as the API wrote it.
pub(crate) fn bare_text(kind: IdKind, bare: &str) -> String {
    let Some((prefix, Form::U64)) = registry::entry(kind) else {
        return bare.to_owned();
    };
    if bare.is_empty() {
        return String::new();
    }
    let candidate = format!("{prefix}_{bare}");
    match decode(kind, &candidate, u128::from(u64::MAX)) {
        Ok(value) if value != 0 => candidate,
        _ => bare.to_owned(),
    }
}

/// An ID parameter of `kind`, named `label`, as REST writes it: refused with
/// [`Error::Validation`] naming `label` and the prefix unless it is the
/// canonical public ID of a non-zero `u64`.
pub(crate) fn parse_input(kind: IdKind, text: &str, label: &str) -> Result<u64> {
    parse_input_or(kind, text, label, Error::validation)
}

/// [`parse_input`], with an ID that names 0 (`<prefix>_1`) refused by
/// `zero`, given the message. Every other refusal is [`parse_input`]'s.
pub(crate) fn parse_input_or(
    kind: IdKind,
    text: &str,
    label: &str,
    zero: impl FnOnce(String) -> Error,
) -> Result<u64> {
    let prefix = id_prefix(kind).unwrap_or_default();
    match decode(kind, text, u128::from(u64::MAX)) {
        Ok(0) => Err(zero(format!(
            "{label} must be a non-zero ID, not {prefix}_1 (0)"
        ))),
        Ok(value) => Ok(value as u64),
        Err(refusal) => Err(Error::validation(refusal.message(label, prefix))),
    }
}

/// [`parse_input`] for a kind whose IDs are unsigned 128-bit numbers,
/// returned as the decimal text the ConnectRPC field carries.
pub(crate) fn parse_wide_input(kind: IdKind, text: &str, label: &str) -> Result<String> {
    let prefix = id_prefix(kind).unwrap_or_default();
    match decode(kind, text, u128::MAX) {
        Ok(0) => Err(Error::validation(format!(
            "{label} must be a non-zero ID, not {prefix}_1 (0)"
        ))),
        Ok(value) => Ok(value.to_string()),
        Err(refusal) => Err(Error::validation(refusal.message(label, prefix))),
    }
}

/// `id` as a public ID of `kind`, for the SDK's own tests.
#[cfg(test)]
pub(crate) fn test_id(kind: IdKind, id: u64) -> String {
    format_public_id(kind, id).expect("a kind with a number")
}

#[cfg(test)]
mod tests;
