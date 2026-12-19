//! The message the API gives a violation of a contract rule the SDK checks
//! before sending, so that a refusal raised locally carries the same
//! violation (field path, rule ID and message) as the API's answer for that
//! mistake, and the two compare equal:
//!
//! - the contract's standard rules (`string.max_len`, `uint32.gt`,
//!   `repeated.min_items`, a required oneof, ...), in the wording of the
//!   API's request validation: the native rules of protovalidate
//!   (`buf.build/go/protovalidate` v1.3.0);
//! - the contract's own CEL rules, in each rule's `message`.
//!
//! A rule the order or trigger handler checks itself (`positive`, `format`,
//! `range`, `oco_legs`, ...) is matched by code, field path and rule ID only:
//! its wording is not part of the contract, so its violation carries the
//! SDK's sentence. The refusal's own message is always the SDK's sentence.

use crate::errors::Error;
use crate::models::OrderFieldViolation;
use std::fmt::Display;

/// The code of a mistake only a validation rule names.
const VALIDATION_ERROR: &str = "ERROR_CODE_VALIDATION_ERROR";

// The contract's standard rules.

/// `<type>.gt`: a number not greater than `bound`.
pub(crate) fn greater_than(bound: impl Display) -> String {
    format!("must be greater than {bound}")
}

/// `string.min_len`, counted in characters.
pub(crate) fn min_len(len: usize) -> String {
    format!("must be at least {len} characters")
}

/// `string.max_len`, counted in characters.
pub(crate) fn max_len(len: usize) -> String {
    format!("must be at most {len} characters")
}

/// `string.pattern`.
pub(crate) fn pattern(regex: &str) -> String {
    format!("does not match regex pattern `{regex}`")
}

/// `repeated.min_items`.
pub(crate) fn min_items(count: usize) -> String {
    format!("must contain at least {count} item(s)")
}

/// `repeated.max_items`.
pub(crate) fn max_items(count: usize) -> String {
    format!("must contain no more than {count} item(s)")
}

/// `bytes.min_len`.
pub(crate) fn min_bytes(len: usize) -> String {
    format!("must be at least {len} bytes")
}

/// `repeated.unique`.
pub(crate) const UNIQUE_ITEMS: &str = "repeated value must contain unique items";

/// `required` on a field: a message, enum or scalar left unset.
pub(crate) const VALUE_REQUIRED: &str = "value is required";

/// `enum.defined_only`.
pub(crate) const DEFINED_ONLY: &str = "value must be one of the defined enum values";

/// `<type>.not_in`: a value among `values`.
pub(crate) fn not_in(values: &[i32]) -> String {
    let values: Vec<String> = values.iter().map(i32::to_string).collect();
    format!("must not be in list [{}]", values.join(", "))
}

/// `message.oneof` with none of `fields` set.
pub(crate) fn message_oneof(fields: &[&str]) -> String {
    format!("one of {} must be set", fields.join(", "))
}

/// A required oneof with no field set (rule `required`).
pub(crate) const ONEOF_REQUIRED: &str = "exactly one field is required in oneof";

/// The contract's pattern of a client order ID or request ID.
pub(crate) const ID_PATTERN: &str = "^[A-Za-z0-9._:/-]+$";

/// The contract's pattern of a batch cancel item's client order ID, which
/// may be empty.
pub(crate) const OPTIONAL_ID_PATTERN: &str = "^[A-Za-z0-9._:/-]*$";

/// The contract's pattern of a wallet withdraw's `signer_wallet`.
pub(crate) const WALLET_PATTERN: &str = "^0x[0-9a-fA-F]{40}$";

/// The contract's pattern of an internal transfer batch's request ID.
pub(crate) const BATCH_REQUEST_ID_PATTERN: &str = "^[1-9][0-9]*$";

// The contract's CEL rules.

/// `cancel_order.key_required` and `batch_cancel_item.key_required`.
pub(crate) const KEY_REQUIRED: &str = "exactly one of order_id or client_order_id must be set";

/// `modify_order.patch_required`.
pub(crate) const MODIFY_PATCH_REQUIRED: &str =
    "at least one of new_price_ticks, new_qty_scaled, or new_attached_risk must be set";

/// `batch_replace_item.patch_required`.
pub(crate) const ITEM_PATCH_REQUIRED: &str = "at least one patch field must be set";

/// `batch_replace_orders.unique_targets`.
pub(crate) const UNIQUE_TARGETS: &str = "each item target must be unique within a batch";

/// `risk_policy.oco_requires_tp_and_one_stop`.
pub(crate) const OCO_REQUIRES_TP_AND_ONE_STOP: &str =
    "oco requires take_profit and exactly one stop leg (stop_loss or trailing_stop)";

/// `order_intent.max_quote_debit_eligibility`.
pub(crate) const MAX_QUOTE_DEBIT_ELIGIBILITY: &str =
    "max_quote_debit_scaled is valid only for BUY market IOC or BUY limit IOC orders";

/// `order_intent.quote_proceeds_eligibility`.
pub(crate) const QUOTE_PROCEEDS_ELIGIBILITY: &str =
    "quote_proceeds_scaled is valid only for SELL market IOC or SELL limit IOC orders";

/// `cancel_all_after.timeout_range`, from `min` to `max` seconds.
pub(crate) fn timeout_range(min: impl Display, max: impl Display) -> String {
    format!("timeout_sec must be 0 or between {min} and {max}")
}

/// A refusal raised before sending: [`Error::Api`] with `code`, the SDK's
/// `message`, and the one violation the API gives the same mistake, its
/// `field_path` (empty when the rule is the request's own), `rule_id` and
/// `detail`: the API's message for a contract rule, or `message` for a rule
/// the handler checks. It has no answer, and is never
/// retryable and never an unknown outcome.
pub(crate) fn refusal(
    code: &str,
    field_path: impl Into<String>,
    rule_id: &str,
    message: impl Into<String>,
    detail: impl Into<String>,
) -> Error {
    Error::Api {
        message: message.into(),
        code: code.to_owned(),
        metadata: Vec::new(),
        violations: vec![OrderFieldViolation {
            field_path: field_path.into(),
            rule_id: rule_id.to_owned(),
            message: detail.into(),
        }],
        answer: None,
    }
}

/// [`refusal`] for a mistake only a validation rule names:
/// `ERROR_CODE_VALIDATION_ERROR`, the code the API answers for it.
pub(crate) fn rule_refusal(
    field_path: impl Into<String>,
    rule_id: &str,
    message: impl Into<String>,
    detail: impl Into<String>,
) -> Error {
    refusal(VALIDATION_ERROR, field_path, rule_id, message, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each standard rule's wording, as protovalidate v1.3.0's native rules
    /// write it (`native_string.go`, `native_bytes.go`, `native_numeric.go`,
    /// `native_enum.go`, `native_repeated.go`, `field.go`, `enum.go`,
    /// `oneof.go`, `message_oneof.go`).
    #[test]
    fn standard_rules_read_as_request_validation_writes_them() {
        for (got, want) in [
            (greater_than(0), "must be greater than 0"),
            (min_len(1), "must be at least 1 characters"),
            (max_len(36), "must be at most 36 characters"),
            (
                pattern(ID_PATTERN),
                "does not match regex pattern `^[A-Za-z0-9._:/-]+$`",
            ),
            (min_bytes(1), "must be at least 1 bytes"),
            (VALUE_REQUIRED.to_owned(), "value is required"),
            (
                DEFINED_ONLY.to_owned(),
                "value must be one of the defined enum values",
            ),
            (not_in(&[4]), "must not be in list [4]"),
            (not_in(&[1, 2]), "must not be in list [1, 2]"),
            (
                message_oneof(&["request_id", "idempotency_key"]),
                "one of request_id, idempotency_key must be set",
            ),
            (
                pattern(WALLET_PATTERN),
                "does not match regex pattern `^0x[0-9a-fA-F]{40}$`",
            ),
            (
                pattern(BATCH_REQUEST_ID_PATTERN),
                "does not match regex pattern `^[1-9][0-9]*$`",
            ),
            (min_items(1), "must contain at least 1 item(s)"),
            (max_items(100), "must contain no more than 100 item(s)"),
            (
                UNIQUE_ITEMS.to_owned(),
                "repeated value must contain unique items",
            ),
            (
                ONEOF_REQUIRED.to_owned(),
                "exactly one field is required in oneof",
            ),
            (
                timeout_range(10, 120),
                "timeout_sec must be 0 or between 10 and 120",
            ),
        ] {
            assert_eq!(got, want);
        }
    }

    #[test]
    fn a_refusal_keeps_the_sdk_sentence_and_carries_the_api_violation() {
        let err = rule_refusal(
            "request_id",
            "string.max_len",
            "request_id must be 1 to 64 characters",
            max_len(64),
        );
        let Error::Api {
            message,
            code,
            violations,
            answer,
            metadata,
        } = err
        else {
            panic!("not Error::Api");
        };
        assert_eq!(message, "request_id must be 1 to 64 characters");
        assert_eq!(code, "ERROR_CODE_VALIDATION_ERROR");
        assert!(answer.is_none() && metadata.is_empty());
        assert_eq!(
            violations,
            [OrderFieldViolation {
                field_path: "request_id".into(),
                rule_id: "string.max_len".into(),
                message: "must be at most 64 characters".into(),
            }]
        );
    }
}
