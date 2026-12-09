//! The message the API gives a violation of a rule the SDK checks before
//! sending, so that a refusal raised locally carries the same violation
//! (field path, rule ID and message) as the API's answer for that mistake,
//! and the two compare equal:
//!
//! - the contract's standard rules (`string.max_len`, `uint32.gt`,
//!   `repeated.min_items`, a required oneof, ...), in the wording of the
//!   API's request validation: the native rules of protovalidate
//!   (`buf.build/go/protovalidate` v1.3.0);
//! - the contract's own CEL rules, in each rule's `message`;
//! - the checks order create, batch create and preview run on an order
//!   intent, under the rule IDs they name.
//!
//! The refusal's own message stays the SDK's sentence.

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

/// `repeated.unique`.
pub(crate) const UNIQUE_ITEMS: &str = "repeated value must contain unique items";

/// A required oneof with no field set (rule `required`).
pub(crate) const ONEOF_REQUIRED: &str = "exactly one field is required in oneof";

/// The contract's pattern of a client order ID or request ID.
pub(crate) const ID_PATTERN: &str = "^[A-Za-z0-9._:/-]+$";

/// The contract's pattern of a batch cancel item's client order ID, which
/// may be empty.
pub(crate) const OPTIONAL_ID_PATTERN: &str = "^[A-Za-z0-9._:/-]*$";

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

// The order intent checks of create, batch create and preview.

/// `required` at `order.symbol_id`.
pub(crate) const SYMBOL_ID_REQUIRED: &str = "symbol ID is required";
/// `required` at `order.sizing`.
pub(crate) const SIZING_REQUIRED: &str = "order sizing is required";
/// `buy_only` at `order.max_quote_debit_scaled`.
pub(crate) const MAX_QUOTE_DEBIT_BUY_ONLY: &str =
    "max quote debit sizing is only valid for BUY orders";
/// `ioc_only` at `order.max_quote_debit_scaled`.
pub(crate) const MAX_QUOTE_DEBIT_IOC_ONLY: &str =
    "max quote debit sizing is only valid for market IOC or limit IOC orders";
/// `sell_only` at `order.quote_proceeds_scaled`.
pub(crate) const QUOTE_PROCEEDS_SELL_ONLY: &str =
    "quote proceeds sizing is only valid for SELL orders";
/// `ioc_only` at `order.quote_proceeds_scaled`.
pub(crate) const QUOTE_PROCEEDS_IOC_ONLY: &str =
    "quote proceeds sizing is only valid for market IOC or limit IOC orders";
/// `positive` at `order.base_qty_scaled`.
pub(crate) const BASE_QTY_POSITIVE: &str = "base quantity must be positive";
/// `positive` at `order.max_quote_debit_scaled`.
pub(crate) const MAX_QUOTE_DEBIT_POSITIVE: &str = "max quote debit must be positive";
/// `positive` at `order.quote_proceeds_scaled`.
pub(crate) const QUOTE_PROCEEDS_POSITIVE: &str = "quote proceeds must be positive";
/// `positive` at a limit execution's `price_ticks`.
pub(crate) const LIMIT_PRICE_POSITIVE: &str = "limit price must be positive";
/// `positive` at `order.market_ioc.max_slippage_ticks`.
pub(crate) const SLIPPAGE_TICKS_POSITIVE: &str = "max slippage ticks must be positive";
/// `range` at `order.market_ioc.max_slippage_bps`.
pub(crate) const SLIPPAGE_BPS_RANGE: &str = "max slippage basis points must be between 1 and 10000";
/// `timestamp` at `order.limit_gtd.expire_at`.
pub(crate) const EXPIRY_TIMESTAMP: &str = "expiry must be a representable protobuf timestamp";
/// `range` at `order.limit_gtd.expire_at`.
pub(crate) const EXPIRY_RANGE: &str =
    "expiry must be between 1 second and 30 days after admission time";
/// `combination` at `order.peg`.
pub(crate) const PEG_COMBINATION: &str =
    "peg requires a book reference and base-quantity limit execution without attached risk";
/// `format` at `order.client_order_id`.
pub(crate) const CLIENT_ORDER_ID_FORMAT: &str = "client order ID has an invalid format";
/// `format` at a batch create's `request_id`.
pub(crate) const REQUEST_ID_FORMAT: &str = "request_id must match the allowed format";
/// `min_items` at a batch create's `items`.
pub(crate) const BATCH_ITEMS_REQUIRED: &str = "at least one item is required";
/// `oco_legs` at an attached risk's `oco`.
pub(crate) const OCO_LEGS: &str = "OCO requires take profit and exactly one stop leg";
/// `buy_required` at an attached trailing stop's `limit_price_ticks`.
pub(crate) const ATTACHED_LIMIT_REQUIRED: &str =
    "limit_price_ticks is required when the parent order sells";
/// `sell_unset` at an attached trailing stop's `limit_price_ticks`.
pub(crate) const ATTACHED_LIMIT_UNSET: &str =
    "limit_price_ticks must be unset when the parent order buys";
/// `buy_at_least_activation` at an attached trailing stop's
/// `limit_price_ticks`.
pub(crate) const LIMIT_AT_LEAST_ACTIVATION: &str =
    "limit_price_ticks must be at least activation_price_ticks";

// The Triggers API's checks.

/// `buy_required` at a trailing stop trigger's `limit_price_ticks`.
pub(crate) const TRIGGER_LIMIT_REQUIRED: &str =
    "limit_price_ticks is required for a BUY trailing stop";
/// `sell_unset` at a trailing stop trigger's `limit_price_ticks`.
pub(crate) const TRIGGER_LIMIT_UNSET: &str =
    "limit_price_ticks must be unset for a SELL trailing stop";

/// A refusal raised before sending: [`Error::Api`] with `code`, the SDK's
/// `message`, and the one violation the API gives the same mistake, its
/// `field_path` (empty when the rule is the request's own), `rule_id` and
/// `detail`, the API's message for it. It has no answer, and is never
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
    /// write it (`native_string.go`, `native_numeric.go`,
    /// `native_repeated.go`, `oneof.go`).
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
