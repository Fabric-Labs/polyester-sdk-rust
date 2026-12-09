//! The field violations of a request validation refusal,
//! `buf.validate.Violations`, read from its protobuf wire form. The crate
//! does not compile the generated `buf.validate` module, which is large and
//! otherwise unused: only these fields are read.
//!
//! - `Violations.violations` = 1;
//! - `Violation.rule_id` = 2, `message` = 3, `field` = 5 (a `FieldPath`);
//! - `FieldPath.elements` = 1;
//! - `FieldPathElement.field_name` = 2, and its subscript: `index` = 6,
//!   `bool_key` = 7, `int_key` = 8, `uint_key` = 9, `string_key` = 10.

use crate::models::OrderFieldViolation;

/// A field's value on the wire.
enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    /// A fixed 32- or 64-bit value, which none of the fields read is.
    Fixed,
}

impl<'a> Value<'a> {
    fn bytes(&self) -> Option<&'a [u8]> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    fn text(&self) -> Option<&'a str> {
        std::str::from_utf8(self.bytes()?).ok()
    }

    fn varint(&self) -> Option<u64> {
        match self {
            Self::Varint(value) => Some(*value),
            _ => None,
        }
    }
}

fn varint(buf: &mut &[u8]) -> Option<u64> {
    let mut value = 0_u64;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = buf.split_first()?;
        *buf = rest;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn take<'a>(buf: &mut &'a [u8], len: usize) -> Option<&'a [u8]> {
    if len > buf.len() {
        return None;
    }
    let (value, rest) = buf.split_at(len);
    *buf = rest;
    Some(value)
}

/// Call `field` with each field of the message `buf`, in wire order; `None`
/// when the message does not decode or `field` refuses a value.
fn each_field<'a>(
    mut buf: &'a [u8],
    mut field: impl FnMut(u64, Value<'a>) -> Option<()>,
) -> Option<()> {
    while !buf.is_empty() {
        let key = varint(&mut buf)?;
        let value = match key & 7 {
            0 => Value::Varint(varint(&mut buf)?),
            1 => take(&mut buf, 8).map(|_| Value::Fixed)?,
            2 => {
                let len = usize::try_from(varint(&mut buf)?).ok()?;
                Value::Bytes(take(&mut buf, len)?)
            }
            5 => take(&mut buf, 4).map(|_| Value::Fixed)?,
            // Groups are not used by these messages.
            _ => return None,
        };
        field(key >> 3, value)?;
    }
    Some(())
}

/// The violations an encoded `buf.validate.Violations` lists; `None` when it
/// does not decode.
pub(super) fn decode(bytes: &[u8]) -> Option<Vec<OrderFieldViolation>> {
    let mut violations = Vec::new();
    each_field(bytes, |number, value| {
        if number == 1 {
            violations.push(violation(value.bytes()?)?);
        }
        Some(())
    })?;
    Some(violations)
}

fn violation(bytes: &[u8]) -> Option<OrderFieldViolation> {
    let (mut field_path_text, mut rule_id, mut message) = (String::new(), "", "");
    each_field(bytes, |number, value| {
        match number {
            2 => rule_id = value.text()?,
            3 => message = value.text()?,
            5 => field_path_text = field_path(value.bytes()?)?,
            _ => {}
        }
        Some(())
    })?;
    Some(OrderFieldViolation {
        field_path: field_path_text,
        rule_id: rule_id.to_owned(),
        message: message.to_owned(),
    })
}

/// A field path as the API's field violations write it: field names joined
/// by `.`, each with its subscript, such as `legs[1].asset_id` or
/// `labels["key"]`.
fn field_path(bytes: &[u8]) -> Option<String> {
    let mut path = String::new();
    each_field(bytes, |number, value| {
        if number == 1 {
            if !path.is_empty() {
                path.push('.');
            }
            path.push_str(&element(value.bytes()?)?);
        }
        Some(())
    })?;
    Some(path)
}

fn element(bytes: &[u8]) -> Option<String> {
    let mut name = "";
    let mut subscript = None;
    each_field(bytes, |number, value| {
        match number {
            2 => name = value.text()?,
            6 | 9 => subscript = Some(format!("[{}]", value.varint()?)),
            7 => subscript = Some(format!("[{}]", value.varint()? != 0)),
            // An int64 is its two's complement on the wire.
            8 => subscript = Some(format!("[{}]", value.varint()? as i64)),
            10 => subscript = Some(format!("[{:?}]", value.text()?)),
            _ => {}
        }
        Some(())
    })?;
    Some(format!("{name}{}", subscript.unwrap_or_default()))
}
