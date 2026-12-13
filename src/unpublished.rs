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

/// A ProtoJSON body with every name of these tables, in a field that carries
/// its enum, as the number; `None` when it names none of them, or is no
/// JSON, so the body is read as sent.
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
    let mut value: serde_json::Value = serde_json::from_slice(body).ok()?;
    replace(&mut value);
    serde_json::to_vec(&value).ok()
}

fn replace(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            for (key, field) in fields.iter_mut() {
                if let serde_json::Value::String(name) = field
                    && let Some(number) = JSON_FIELDS
                        .iter()
                        .filter(|(keys, _)| keys.contains(&key.as_str()))
                        .flat_map(|(_, table)| table.iter())
                        .find(|(_, known)| known == name)
                        .map(|(number, _)| *number)
                {
                    *field = number.into();
                } else {
                    replace(field);
                }
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(replace),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_enum_fields_become_numbers() {
        let body = br#"{"order":{"rejectReason":"ERROR_CODE_CELL_BOOK_FULL","clientOrderId":"ERROR_CODE_CELL_BOOK_FULL"},"events":[{"failureReason":"TRIGGER_FAILURE_REASON_CELL_BOOK_FULL","fireRefusalReason":"TRIGGER_FAILURE_REASON_CELL_BOOK_FULL","rejectReason":"ERROR_CODE_MIN_QTY"}]}"#;
        let rewritten: serde_json::Value =
            serde_json::from_slice(&json_with_enum_numbers(body).unwrap()).unwrap();
        assert_eq!(
            rewritten,
            serde_json::json!({
                "order": {"rejectReason": 338, "clientOrderId": "ERROR_CODE_CELL_BOOK_FULL"},
                "events": [{"failureReason": 322, "fireRefusalReason": 322, "rejectReason": "ERROR_CODE_MIN_QTY"}],
            })
        );
        // A name in another enum's field is left alone.
        let other = br#"{"rejectReason":"TRIGGER_FAILURE_REASON_CELL_BOOK_FULL"}"#;
        let kept: serde_json::Value =
            serde_json::from_slice(&json_with_enum_numbers(other).unwrap()).unwrap();
        assert_eq!(
            kept,
            serde_json::json!({"rejectReason": "TRIGGER_FAILURE_REASON_CELL_BOOK_FULL"})
        );
        assert_eq!(
            json_with_enum_numbers(br#"{"rejectReason":"ERROR_CODE_MIN_QTY"}"#),
            None
        );
    }
}
