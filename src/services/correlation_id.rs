//! Local fail-closed validation for client/request correlation identifiers.
//!
//! Matches the documented ASCII charset and length limits so invalid ids never
//! reach the wire as if they were accepted.

use super::violation_text;
use crate::errors::{Error, Result};

pub(crate) const CLIENT_ORDER_ID_MAX_LEN: usize = 36;
pub(crate) const REQUEST_ID_MAX_LEN: usize = 64;

fn is_allowed_correlation_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '/' | '-')
}

/// What is wrong with an identifier's length or characters, if anything.
fn correlation_id_problem(trimmed: &str, field: &str, max_len: usize) -> Option<String> {
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Some(format!("{field} must be 1 to {max_len} characters"));
    }
    if !trimmed.chars().all(is_allowed_correlation_char) {
        return Some(format!(
            "{field} contains invalid characters; allowed: A-Z a-z 0-9 . _ : / -"
        ));
    }
    None
}

fn validate_correlation_id(trimmed: &str, field: &str, max_len: usize) -> Result<()> {
    correlation_id_problem(trimmed, field, max_len)
        .map_or(Ok(()), |message| Err(Error::validation(message)))
}

/// An order call's client order ID: one too long or with a character outside
/// the rule is refused as [`Error::Api`] with [`INVALID_CLIENT_ORDER_ID`],
/// the contract's code for it. With `field_path`, a new order's ID, it
/// carries that field's violation (rule `format`).
fn check_order_client_order_id(trimmed: &str, field: &str, field_path: Option<&str>) -> Result<()> {
    let Some(message) = correlation_id_problem(trimmed, field, CLIENT_ORDER_ID_MAX_LEN) else {
        return Ok(());
    };
    let violations = field_path
        .map(|path| {
            vec![crate::models::OrderFieldViolation {
                field_path: path.to_owned(),
                rule_id: "format".to_owned(),
                message: message.clone(),
            }]
        })
        .unwrap_or_default();
    Err(Error::Api {
        message,
        code: INVALID_CLIENT_ORDER_ID.to_owned(),
        metadata: Vec::new(),
        violations,
        answer: None,
    })
}

/// The trimmed ID of an optional request ID, or `None` when it is absent or
/// blank.
fn trimmed_if_any(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|trimmed| !trimmed.is_empty())
}

/// An optional client order ID `field` as given, never trimmed: `None` when
/// absent; a blank one (empty or whitespace) is refused as an
/// [`Error::Validation`], so an order is never placed without the lookup key
/// its caller gave.
fn as_given_if_any<'a>(value: Option<&'a str>, field: &str) -> Result<Option<&'a str>> {
    match value {
        Some(id) if id.trim().is_empty() => Err(Error::validation(format!(
            "{field} must not be blank; leave it None for no client order ID"
        ))),
        other => Ok(other),
    }
}

/// Validate a request ID the caller supplied, exactly as given: it is never
/// trimmed, and a blank one is refused rather than replaced.
pub(crate) fn exact_request_id(value: &str) -> Result<String> {
    validate_correlation_id(value, "request_id", REQUEST_ID_MAX_LEN)?;
    Ok(value.to_owned())
}

/// Validate an order call's optional client order ID `field` as given, such
/// as a modify's `new_client_order_id`: never trimmed, and a blank one is
/// refused ([`as_given_if_any`]). One too long or with a character outside the rule is refused as
/// request validation answers it: [`INVALID_CLIENT_ORDER_ID`], a message
/// naming `field`, and the violation `field_path` under the contract's string
/// rule ([`string_violation`]: `string.max_len`, counted in characters, then
/// `string.pattern`) in request validation's words. The contract reserves no
/// prefix here: a modify or replacement may keep a trigger's order's own
/// `trg:` name, which only the API can tell.
pub(crate) fn optional_client_order_id(
    value: Option<&str>,
    field: &str,
    field_path: &str,
) -> Result<Option<String>> {
    let Some(id) = as_given_if_any(value, field)? else {
        return Ok(None);
    };
    if let Some(message) = correlation_id_problem(id, field, CLIENT_ORDER_ID_MAX_LEN) {
        let (rule_id, detail) =
            string_violation(id, CLIENT_ORDER_ID_MAX_LEN, violation_text::ID_PATTERN);
        return Err(violation_text::refusal(
            INVALID_CLIENT_ORDER_ID,
            field_path,
            rule_id,
            message,
            detail,
        ));
    }
    Ok(Some(id.to_owned()))
}

/// Refuse a whitespace-only client order ID given as a string, where empty
/// means no ID: one the trade session's batch create sends as given.
pub(crate) fn refuse_whitespace_only_client_order_id(value: &str) -> Result<()> {
    if value.is_empty() {
        return Ok(());
    }
    as_given_if_any(Some(value), "client_order_id").map(drop)
}

/// [`new_order_client_order_id_format`] without allocating, for the trade
/// session's create, whose ID is a string: empty is no ID, a whitespace-only
/// one is refused as an [`Error::Validation`], and any other is checked as
/// given, never trimmed, and refused as the Orders API's create refuses it.
pub(crate) fn client_order_id_if_any(value: &str) -> Result<Option<&str>> {
    if value.is_empty() {
        return Ok(None);
    }
    let id = as_given_if_any(Some(value), "client_order_id")?.unwrap_or(value);
    check_order_client_order_id(id, "client_order_id", Some("order.client_order_id"))?;
    Ok(Some(id))
}

/// The client order ID prefix the API reserves for the orders a trigger
/// places (`trg:<n>:<child_seq>`). Case-sensitive.
pub(crate) const TRIGGER_CLIENT_ORDER_ID_PREFIX: &str = "trg:";

/// The client order ID prefix the API reserves for the orders the exchange
/// places to liquidate an account. Case-sensitive.
pub(crate) const LIQUIDATION_CLIENT_ORDER_ID_PREFIX: &str = "liq:";

/// The code the Orders API answers for a client order ID it refuses, a new
/// order's `trg:` name included.
pub(crate) const INVALID_CLIENT_ORDER_ID: &str = "ERROR_CODE_INVALID_CLIENT_ORDER_ID";

/// A new order's optional client order ID: one too long or with a character
/// outside the rule is refused as [`Error::Api`] with
/// [`INVALID_CLIENT_ORDER_ID`], the API's code for it, and the violation
/// `order.client_order_id` (rule `format`);
/// one that starts with a reserved prefix with the same code and field (rule
/// `reserved_prefix`). Only a new order is checked for the prefix: a modify or
/// replace may keep a trigger's order's own name, and a lookup names that
/// order by it.
/// Orders check the two steps apart ([`new_order_client_order_id_format`],
/// [`refuse_reserved_prefix`]); the trading WebSocket's tests compare against
/// both together.
#[cfg(test)]
pub(crate) fn optional_new_order_client_order_id(value: Option<&str>) -> Result<Option<String>> {
    let id = new_order_client_order_id_format(value)?;
    if let Some(id) = id.as_deref() {
        refuse_reserved_prefix(id, Some("order.client_order_id"))?;
    }
    Ok(id)
}

/// A new order's client order ID: `optional_new_order_client_order_id`'s first check, the ID's length and
/// characters, alone: the server checks the reserved prefix after it.
pub(crate) fn new_order_client_order_id_format(value: Option<&str>) -> Result<Option<String>> {
    let Some(id) = as_given_if_any(value, "client_order_id")? else {
        return Ok(None);
    };
    check_order_client_order_id(id, "client_order_id", Some("order.client_order_id"))?;
    Ok(Some(id.to_owned()))
}

/// `optional_new_order_client_order_id`'s rule without allocating, for the
/// trade session's create: a bad ID and a `trg:` one are the same
/// [`Error::Api`] there, and a whitespace-only one an [`Error::Validation`].
pub(crate) fn new_order_client_order_id_if_any(value: &str) -> Result<Option<&str>> {
    let id = client_order_id_if_any(value)?;
    if let Some(id) = id {
        refuse_reserved_prefix(id, None)?;
    }
    Ok(id)
}

/// Refuse a new client order ID of a modify or batch replace that starts
/// with [`LIQUIDATION_CLIENT_ORDER_ID_PREFIX`]: no order takes that name by a
/// change, and an order already named so takes no change. The `trg:` prefix
/// is left to the server: an order a trigger placed may keep its own name.
pub(crate) fn refuse_liquidation_prefix(id: Option<String>) -> Result<Option<String>> {
    match id {
        Some(id) if id.starts_with(LIQUIDATION_CLIENT_ORDER_ID_PREFIX) => Err(Error::Api {
            message: format!(
                "new_client_order_id {id:?} starts with {LIQUIDATION_CLIENT_ORDER_ID_PREFIX:?}, which the API reserves for the orders the exchange places to liquidate an account"
            ),
            code: INVALID_CLIENT_ORDER_ID.to_owned(),
            metadata: Vec::new(),
            violations: Vec::new(),
            answer: None,
        }),
        id => Ok(id),
    }
}

/// Refuse a new order's client order ID that starts with
/// [`TRIGGER_CLIENT_ORDER_ID_PREFIX`] or
/// [`LIQUIDATION_CLIENT_ORDER_ID_PREFIX`]. When `field_path` is given, the
/// refusal carries the violation the API answers there (rule
/// `reserved_prefix`).
pub(crate) fn refuse_reserved_prefix(id: &str, field_path: Option<&str>) -> Result<()> {
    for (prefix, orders) in [
        (
            LIQUIDATION_CLIENT_ORDER_ID_PREFIX,
            "the exchange places to liquidate an account",
        ),
        (TRIGGER_CLIENT_ORDER_ID_PREFIX, "a trigger places"),
    ] {
        if !id.starts_with(prefix) {
            continue;
        }
        let message = format!(
            "client_order_id {id:?} starts with {prefix:?}, which the API reserves for the orders {orders}"
        );
        return Err(Error::Api {
            code: INVALID_CLIENT_ORDER_ID.to_owned(),
            metadata: Vec::new(),
            violations: field_path
                .map(|path| crate::models::OrderFieldViolation {
                    field_path: path.to_owned(),
                    rule_id: "reserved_prefix".to_owned(),
                    message: message.clone(),
                })
                .into_iter()
                .collect(),
            message,
            answer: None,
        });
    }
    Ok(())
}

/// The code the Triggers API answers for a client OCO ID that breaks its
/// rule, on `CreateOco` and the `ListTriggers` filter alike.
pub(crate) const CLIENT_LIST_ID_INVALID: &str = "ERROR_CODE_CLIENT_LIST_ID_INVALID";

/// Validate a client OCO ID (`OcoIntent.client_list_id` and the
/// `ListTriggersRequest.client_list_id` filter) as the contract does: the
/// client order ID rule, 1 to 36 ASCII letters, digits, `.`, `_`, `:`, `/` or
/// `-` (`^[A-Za-z0-9._:/-]{1,36}$`). One that breaks it is refused as
/// [`Error::Api`] with [`CLIENT_LIST_ID_INVALID`], the server's code for the
/// same mistake, and no violation. It is sent as given, never trimmed, so the
/// create and the recovery listing send the same ID; outer spaces are refused
/// like any other space.
pub(crate) fn require_client_list_id(value: &str, field: &str) -> Result<String> {
    match validate_correlation_id(value, field, CLIENT_ORDER_ID_MAX_LEN) {
        Ok(()) => Ok(value.to_owned()),
        Err(Error::Validation(message)) => Err(Error::Api {
            message,
            code: CLIENT_LIST_ID_INVALID.to_owned(),
            metadata: Vec::new(),
            violations: Vec::new(),
            answer: None,
        }),
        Err(other) => Err(other),
    }
}

/// Validate the client order ID `field` an order call names an order by, as
/// given, never trimmed. Empty or blank is refused as an [`Error::Validation`];
/// one too long or with a character outside the rule (a padded one included)
/// as [`Error::Api`] with [`INVALID_CLIENT_ORDER_ID`] and no violation.
pub(crate) fn require_client_style_id(value: &str, field: &str) -> Result<String> {
    if value.trim().is_empty() {
        return Err(Error::validation(format!(
            "{field} is required and must remain stable across retries"
        )));
    }
    check_order_client_order_id(value, field, None)?;
    Ok(value.to_owned())
}

/// [`require_client_style_id`] without allocating: the ID as given, never
/// trimmed. The trade session sends a client order ID with this rule, so one
/// ID gives one outcome on every transport.
pub(crate) fn client_style_id<'a>(value: &'a str, field: &str) -> Result<&'a str> {
    if value.trim().is_empty() {
        return Err(Error::validation(format!(
            "{field} is required and must remain stable across retries"
        )));
    }
    validate_correlation_id(value, field, CLIENT_ORDER_ID_MAX_LEN)?;
    Ok(value)
}

/// The rule an order or trigger write's request ID is refused under, as the
/// server names it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum RequestIdRule {
    /// The contract's string rules, which request validation answers:
    /// `string.min_len` or `string.max_len`, both counted in characters,
    /// then `string.pattern`.
    Contract,
    /// Batch create's own check of its request ID, which answers `format`.
    Format,
}

/// Validate an order or trigger write's request ID as given. One that breaks
/// its rule is refused as the server answers it: `ERROR_CODE_VALIDATION_ERROR`
/// and the violation `request_id` under `rule`, with the same message as
/// [`exact_request_id`].
fn check_write_request_id(value: &str, rule: RequestIdRule) -> Result<()> {
    let Some(message) = correlation_id_problem(value, "request_id", REQUEST_ID_MAX_LEN) else {
        return Ok(());
    };
    let (rule_id, detail) = match rule {
        // Batch create's handler check, in the SDK's words.
        RequestIdRule::Format => ("format", message.clone()),
        RequestIdRule::Contract => {
            string_violation(value, REQUEST_ID_MAX_LEN, violation_text::ID_PATTERN)
        }
    };
    Err(violation_text::rule_refusal(
        "request_id",
        rule_id,
        message,
        detail,
    ))
}

/// The contract's string rule an identifier that breaks its rule fails
/// first, as request validation checks it, and request validation's message
/// for it: `string.min_len`, then `string.max_len`, both counted in
/// characters, then `string.pattern`, here `pattern`.
fn string_violation(value: &str, max_len: usize, pattern: &str) -> (&'static str, String) {
    match value.chars().count() {
        0 => ("string.min_len", violation_text::min_len(1)),
        n if n > max_len => ("string.max_len", violation_text::max_len(max_len)),
        _ => ("string.pattern", violation_text::pattern(pattern)),
    }
}

/// The client order ID a modify, cancel, batch cancel or batch replace names
/// an order by, trimmed. One that is blank, too long or has a character
/// outside the rule names no order: it is refused as [`Error::Api`] with
/// [`INVALID_CLIENT_ORDER_ID`], the contract's code for it, and the violation
/// the server gives on that path, `field_path` under the contract's string
/// rule ([`string_violation`], the field's `pattern`). A blank one takes
/// `blank`'s field path and rule instead, the request's rule that a key is
/// set. The refusal's messages are [`require_client_style_id`]'s.
pub(crate) fn order_key_client_order_id(
    value: &str,
    field_path: &str,
    blank: Option<(&str, &str)>,
    pattern: &str,
) -> Result<String> {
    // As given, never trimmed: a padded ID breaks the rule. A blank one is
    // refused as an empty one is.
    let blank_key = value.trim().is_empty();
    let value = if blank_key { "" } else { value };
    let message = if blank_key {
        "client_order_id is required and must remain stable across retries".to_owned()
    } else {
        match correlation_id_problem(value, "client_order_id", CLIENT_ORDER_ID_MAX_LEN) {
            Some(message) => message,
            None => return Ok(value.to_owned()),
        }
    };
    let (path, rule_id, detail) = match blank {
        Some((path, rule_id)) if blank_key => {
            (path, rule_id, violation_text::KEY_REQUIRED.to_owned())
        }
        _ => {
            let (rule_id, detail) = string_violation(value, CLIENT_ORDER_ID_MAX_LEN, pattern);
            (field_path, rule_id, detail)
        }
    };
    Err(violation_text::refusal(
        INVALID_CLIENT_ORDER_ID,
        path,
        rule_id,
        message,
        detail,
    ))
}

/// [`exact_request_id`] for an order or trigger write: a request ID that
/// breaks its rule is refused with `ERROR_CODE_VALIDATION_ERROR` and the
/// violation the contract's rules give it.
pub(crate) fn exact_write_request_id(value: &str) -> Result<String> {
    check_write_request_id(value, RequestIdRule::Contract)?;
    Ok(value.to_owned())
}

/// Trim and validate an order or trigger write's optional request ID.
/// Blank/whitespace becomes `None`; one that breaks its rule is refused with
/// `ERROR_CODE_VALIDATION_ERROR` and the violation `request_id` under `rule`.
pub(crate) fn optional_write_request_id(
    value: Option<&str>,
    rule: RequestIdRule,
) -> Result<Option<String>> {
    let Some(trimmed) = trimmed_if_any(value) else {
        return Ok(None);
    };
    check_write_request_id(trimmed, rule)?;
    Ok(Some(trimmed.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A modify's `new_client_order_id`, as orders call it.
    fn optional_client_order_id_field(value: Option<&str>) -> Result<Option<String>> {
        optional_client_order_id(value, "new_client_order_id", "new_client_order_id")
    }

    #[test]
    fn optional_client_order_id_accepts_boundary_and_charset() {
        assert_eq!(
            optional_client_order_id(None, "client_order_id", "client_order_id").unwrap(),
            None
        );
        for blank in ["", "   "] {
            let err = optional_client_order_id_field(Some(blank)).unwrap_err();
            assert!(matches!(&err, Error::Validation(m) if m.contains("must not be blank")));
        }
        assert_eq!(
            optional_client_order_id_field(Some("A.B_c:1/2-3"))
                .unwrap()
                .as_deref(),
            Some("A.B_c:1/2-3")
        );
        // Never trimmed: a padded one breaks the rule.
        let err = optional_client_order_id_field(Some(" A.B_c:1/2-3 ")).unwrap_err();
        assert_eq!(err.auth_error_code(), Some(INVALID_CLIENT_ORDER_ID));
        let max = "a".repeat(CLIENT_ORDER_ID_MAX_LEN);
        assert_eq!(
            optional_client_order_id_field(Some(&max))
                .unwrap()
                .as_deref(),
            Some(max.as_str())
        );
    }

    #[test]
    fn optional_client_order_id_rejects_length_and_charset() {
        let too_long = "a".repeat(CLIENT_ORDER_ID_MAX_LEN + 1);
        // The message names the field it refuses.
        let err = optional_client_order_id_field(Some(&too_long)).unwrap_err();
        assert_eq!(
            err.to_string(),
            "new_client_order_id must be 1 to 36 characters"
        );
        assert_eq!(err.auth_error_code(), Some(INVALID_CLIENT_ORDER_ID));
        let violation = |err: &Error| {
            let [v] = err.violations() else {
                panic!("one violation: {err:?}");
            };
            (v.field_path.clone(), v.rule_id.clone(), v.message.clone())
        };
        assert_eq!(
            violation(&err),
            (
                "new_client_order_id".to_owned(),
                "string.max_len".to_owned(),
                "must be at most 36 characters".to_owned()
            )
        );
        for bad in ["bad id", "id!"] {
            let err = optional_client_order_id_field(Some(bad)).unwrap_err();
            assert_eq!(
                err.to_string(),
                "new_client_order_id contains invalid characters; allowed: A-Z a-z 0-9 . _ : / -"
            );
            assert_eq!(err.auth_error_code(), Some(INVALID_CLIENT_ORDER_ID));
            assert_eq!(
                violation(&err),
                (
                    "new_client_order_id".to_owned(),
                    "string.pattern".to_owned(),
                    "does not match regex pattern `^[A-Za-z0-9._:/-]+$`".to_owned()
                )
            );
        }
        // A batch replace item's is named under the item.
        let err = optional_client_order_id(
            Some("bad id"),
            "new_client_order_id",
            "items[3].new_client_order_id",
        )
        .unwrap_err();
        assert_eq!(violation(&err).0, "items[3].new_client_order_id");
    }

    #[test]
    fn optional_request_id_allows_up_to_64() {
        let max = "r".repeat(REQUEST_ID_MAX_LEN);
        for rule in [RequestIdRule::Contract, RequestIdRule::Format] {
            assert_eq!(
                optional_write_request_id(Some(&max), rule)
                    .unwrap()
                    .as_deref(),
                Some(max.as_str())
            );
            let too_long = "r".repeat(REQUEST_ID_MAX_LEN + 1);
            assert!(optional_write_request_id(Some(&too_long), rule).is_err());
        }
    }

    /// A client OCO ID follows the client order ID rule and keeps its error
    /// text; it is never trimmed.
    #[test]
    fn client_list_id_follows_the_client_order_id_rule() {
        for ok in ["tp-sl:btc/2026-11-15_1", "A.B_c:1/2-3", &"x".repeat(36)] {
            assert_eq!(require_client_list_id(ok, "client_list_id").unwrap(), ok);
        }
        for (bad, want) in [
            ("", "client_list_id must be 1 to 36 characters"),
            (
                &"x".repeat(37) as &str,
                "client_list_id must be 1 to 36 characters",
            ),
            (" oco-1 ", "client_list_id contains invalid characters"),
            ("oco 1", "client_list_id contains invalid characters"),
            ("oco!", "client_list_id contains invalid characters"),
            (
                "\u{e9}t\u{e9}",
                "client_list_id contains invalid characters",
            ),
        ] {
            let err = require_client_list_id(bad, "client_list_id").unwrap_err();
            assert_eq!(
                err.auth_error_code(),
                Some(CLIENT_LIST_ID_INVALID),
                "{bad:?}: {err:?}"
            );
            assert!(matches!(&err, Error::Api { violations, .. } if violations.is_empty()));
            assert!(err.to_string().contains(want), "{bad:?}: {err}");
        }
    }
}
