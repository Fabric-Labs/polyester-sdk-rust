//! Enum values the contract defines that this SDK's generated protos do not
//! name yet, because they are generated from the published protos at
//! release. The SDK reads them by these tables until the next generation
//! names them; then the tables, and this module, go.

/// `orders.v1.ErrorCode` values, by number and full name.
pub(crate) const ORDER_CODES: [(i32, &str); 1] = [(338, "ERROR_CODE_CELL_BOOK_FULL")];

/// `triggers.v1.TriggerFailureReason` values, by number and full name.
pub(crate) const TRIGGER_FAILURE_REASONS: [(i32, &str); 1] =
    [(322, "TRIGGER_FAILURE_REASON_CELL_BOOK_FULL")];

/// One table: enum values by number and full name.
type Table = [(i32, &'static str)];

/// The ProtoJSON field names that carry one table's enum, and the table.
type JsonFields = (&'static [&'static str], &'static Table);

/// The ProtoJSON fields that carry each table's enum: the generated JSON
/// parse does not know these names and would drop them, so they are sent on
/// to it as numbers, which ProtoJSON reads for any enum value.
const JSON_FIELDS: [JsonFields; 2] = [
    (&["rejectReason", "reject_reason"], &ORDER_CODES),
    (
        &[
            "failureReason",
            "failure_reason",
            "fireRefusalReason",
            "fire_refusal_reason",
        ],
        &TRIGGER_FAILURE_REASONS,
    ),
];

/// A ProtoJSON body with every name of these tables, as the string value of
/// a field that carries its enum, replaced by the number; every other byte is
/// the body's own. `None` when it names none of them, or can't be walked, so
/// the body is parsed as sent and the parse's own errors (trailing data, a
/// repeated field, bad syntax) surface exactly as they would without these
/// tables.
pub(crate) fn json_with_enum_numbers(body: &[u8]) -> Option<Vec<u8>> {
    let named = JSON_FIELDS
        .iter()
        .flat_map(|(_, table)| table.iter())
        .any(|(_, name)| {
            body.windows(name.len())
                .any(|window| window == name.as_bytes())
        });
    if !named {
        return None;
    }
    let spans = enum_name_spans(body)?;
    if spans.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(body.len());
    let mut last = 0;
    for (start, end, number) in spans {
        out.extend_from_slice(&body[last..start]);
        out.extend_from_slice(number.to_string().as_bytes());
        last = end;
    }
    out.extend_from_slice(&body[last..]);
    Some(out)
}

/// One open object or array of the walk.
struct Frame {
    object: bool,
    want_key: bool,
    key: String,
}

/// The spans, quotes included, of the string values that name a table's
/// value in a field that carries its enum, in order; `None` for a body that
/// is not one closed JSON value or sequence of them.
fn enum_name_spans(body: &[u8]) -> Option<Vec<(usize, usize, i32)>> {
    let mut stack: Vec<Frame> = Vec::new();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < body.len() {
        match body[i] {
            open @ (b'{' | b'[') => {
                if let Some(top) = stack.last_mut().filter(|top| top.object) {
                    top.want_key = true;
                }
                stack.push(Frame {
                    object: open == b'{',
                    want_key: open == b'{',
                    key: String::new(),
                });
                i += 1;
            }
            close @ (b'}' | b']') => {
                if stack.pop()?.object != (close == b'}') {
                    return None;
                }
                i += 1;
            }
            b',' | b':' | b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'"' => {
                let end = string_end(body, i)?;
                let value: String = serde_json::from_slice(&body[i..end]).ok()?;
                match stack.last_mut() {
                    Some(top) if top.object && top.want_key => {
                        top.key = value;
                        top.want_key = false;
                    }
                    Some(top) if top.object => {
                        if let Some(number) = enum_number(&top.key, &value) {
                            spans.push((i, end, number));
                        }
                        top.want_key = true;
                    }
                    _ => {}
                }
                i = end;
            }
            _ => {
                while i < body.len() && !b",}] \t\n\r".contains(&body[i]) {
                    i += 1;
                }
                if let Some(top) = stack.last_mut().filter(|top| top.object) {
                    top.want_key = true;
                }
            }
        }
    }
    stack.is_empty().then_some(spans)
}

/// The end, past its closing quote, of the string token that starts at
/// `start`.
fn string_end(body: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < body.len() {
        match body[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

fn enum_number(key: &str, name: &str) -> Option<i32> {
    JSON_FIELDS
        .iter()
        .filter(|(keys, _)| keys.contains(&key))
        .flat_map(|(_, table)| table.iter())
        .find(|(_, known)| *known == name)
        .map(|(number, _)| *number)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spliced(body: &str) -> Option<String> {
        json_with_enum_numbers(body.as_bytes()).map(|out| String::from_utf8(out).unwrap())
    }

    #[test]
    fn names_in_enum_fields_are_spliced_as_numbers() {
        let body = concat!(
            r#"{ "order" : {"rejectReason":"ERROR_CODE_CELL_BOOK_FULL", "clientOrderId":"#,
            r#""ERROR_CODE_CELL_BOOK_FULL","big":12345678901234567890,"note":"caf\u00e9 \"q\""},"#,
            r#""events":[{"failureReason" :"TRIGGER_FAILURE_REASON_CELL_BOOK_FULL","#,
            r#""fireRefusalReason":"TRIGGER_FAILURE_REASON_CELL_BOOK_FULL","rejectReason":"#,
            r#""ERROR_CODE_MIN_QTY","nested":{"reject_reason":"ERROR_CODE_CELL_BOOK_FULL"}}]}"#,
        );
        let want = concat!(
            r#"{ "order" : {"rejectReason":338, "clientOrderId":"#,
            r#""ERROR_CODE_CELL_BOOK_FULL","big":12345678901234567890,"note":"caf\u00e9 \"q\""},"#,
            r#""events":[{"failureReason" :322,"#,
            r#""fireRefusalReason":322,"rejectReason":"#,
            r#""ERROR_CODE_MIN_QTY","nested":{"reject_reason":338}}]}"#,
        );
        assert_eq!(spliced(body).as_deref(), Some(want));
        // Every other byte is the body's own: trailing data and a repeated
        // field stay for the parse to refuse.
        assert_eq!(
            spliced(r#"{"order":{"rejectReason":"ERROR_CODE_CELL_BOOK_FULL"}}{}"#).as_deref(),
            Some(r#"{"order":{"rejectReason":338}}{}"#)
        );
        assert_eq!(
            spliced(r#"{"order":{"orderId":"41","orderId":"42","rejectReason":"ERROR_CODE_CELL_BOOK_FULL"}}"#)
                .as_deref(),
            Some(r#"{"order":{"orderId":"41","orderId":"42","rejectReason":338}}"#)
        );
        for unchanged in [
            // A name in another enum's field, or a key, is left alone.
            r#"{"rejectReason":"TRIGGER_FAILURE_REASON_CELL_BOOK_FULL"}"#,
            r#"{"ERROR_CODE_CELL_BOOK_FULL":"x"}"#,
            r#"{"rejectReason":"ERROR_CODE_MIN_QTY"}"#,
            // A body the walk can't read is parsed as sent.
            r#"{"rejectReason":"ERROR_CODE_CELL_BOOK_FULL""#,
            r#"{"rejectReason":"ERROR_CODE_CELL_BOOK_FULL"]"#,
            r#"{"rejectReason":"ERROR_CODE_CELL_BOOK_FULL"#,
        ] {
            assert_eq!(spliced(unchanged), None, "{unchanged}");
        }
    }
}
