use super::ServiceContext;
use super::correlation_id::require_client_list_id;
use super::held_rule::{HeldRule, Rank, Stage};
use super::limits::{TRIGGER_LIST_LIMIT_MAX, check_limit};
use super::scope;
use super::unary;
use super::violation_text;
use crate::codecs::decode::{
    attach_trigger_scale, batch_cancel_triggers_from_proto, cancel_all_triggers_from_proto,
    cancel_oco_from_proto, create_oco_from_proto, get_trigger_from_proto, require_dry_run,
    require_result_count, trigger_events_list_from_proto, trigger_mutation_from_cancel,
    trigger_mutation_from_create, trigger_mutation_from_modify, trigger_mutation_from_pause,
    trigger_mutation_from_resume, triggers_list_from_proto,
};
use crate::connect::triggers::v1::TriggersServiceClient;
use crate::errors::{Error, Result};
use crate::models::SubAccountScope;
use crate::models::{
    BatchCancelTriggersResult, CancelAllTriggersOpts, CancelAllTriggersResult, CancelOcoResult,
    CreateOcoParams, CreateOcoResult, CreateOrderType, CreateSide, CreateTimeInForce,
    CreateTriggerParams, CreateTriggerType, DryRunResult, FeeAsset, LadderSizeDistribution,
    ListTriggerEventsOpts, ListTriggersOpts, ModifyTriggerParams, OcoLegParams,
    ResumeTriggerParams, Trigger, TriggerEvent, TriggerEventsList, TriggerMutationResult,
    TriggersList,
};
use crate::proto::orders::v1::{
    FeeAsset as ProtoFeeAsset, RiskExecution, RiskLimitGtc, SelfTradePreventionMode, Side,
    TriggerPriceSource, risk_execution,
};
use crate::proto::triggers::v1::{
    BatchCancelTriggersRequest, CancelAllTriggersRequest, CancelOcoRequest, CancelTriggerRequest,
    ConditionalChildExecution, ConditionalTrigger, CreateOcoRequest, CreateTriggerRequest,
    GetTriggerRequest, LadderDistribution, LadderPrices, LadderRange, LadderTrigger,
    ListTriggerEventsRequest, ListTriggersRequest, ModifyTriggerRequest, OcoIntent, OcoLeg,
    PauseTriggerRequest, PovTrigger, ResumeTriggerRequest, TrailingStopTrigger, TriggerIntent,
    TriggerLimitFok, TriggerLimitGtc, TriggerLimitIoc, TriggerMarketIoc, TriggerType, TwapLimitGtc,
    TwapMarketIoc, TwapTrigger, conditional_child_execution, ladder_trigger,
    modify_trigger_request, trailing_stop_trigger, trigger_intent, trigger_market_ioc,
    twap_market_ioc, twap_trigger,
};
use crate::public_id::{self as pid, IdKind, fields::triggers_v1 as f};
use crate::types::resolve_qty_scaled;

const MAX_BPS: i32 = 10_000;
/// Most triggers one batch cancel takes.
const MAX_BATCH_CANCEL_TRIGGERS: usize = 50;
/// Slippage cap shared by every trailing stop and every child that sells: a
/// 100% cap would leave a sell no positive price to sell at. A modify does
/// not say which trigger it changes, so it takes up to [`MAX_BPS`], as the
/// contract does, and the server refuses 10000 where it does not apply.
const MAX_SELLING_SLIPPAGE_BPS: i32 = MAX_BPS - 1;
/// Largest trailing distance of a standalone SELL trailing stop: 100% would
/// put its trigger price at zero. A BUY takes up to [`MAX_BPS`]. A modify does
/// not say which side it changes, so it takes up to [`MAX_BPS`] and the
/// server refuses 10000 for a SELL with `TRAILING_DISTANCE_INVALID`.
const MAX_SELL_TRAILING_DISTANCE_BPS: i32 = MAX_BPS - 1;
/// Shortest TWAP the contract takes, in milliseconds: the `int64.gte` rule on
/// `TwapTrigger.duration_ms`. A test pins it to the generated field docs.
const TWAP_DURATION_MS_MIN: i64 = 1_000;
/// Shortest TWAP slice interval the contract takes, in milliseconds: the
/// `int64.gte` rule on `TwapTrigger.slice_interval_ms` (whose CEL rule also
/// caps it at the duration). A test pins it to the generated field docs.
const TWAP_SLICE_INTERVAL_MS_MIN: i64 = 100;
/// TWAP slice size variances the contract takes, in basis points of the even
/// slice: the `int32.gte`/`lte` rule on `TwapTrigger.slice_size_variance_bps`.
/// A test pins them to the generated field docs.
const TWAP_SLICE_SIZE_VARIANCE_BPS_MIN: i32 = 0;
const TWAP_SLICE_SIZE_VARIANCE_BPS_MAX: i32 = 2_000;
/// Most slices a TWAP may plan: its duration divided by its slice interval,
/// rounded up, as `TwapTrigger.slice_interval_ms` states. A test pins it to
/// the generated field docs.
const TWAP_SLICES_MAX: i64 = 1_000_000;
/// Ladder level counts the contract takes: `LadderTrigger` creates 2 to 100
/// orders, a range's `levels` or its custom prices. A test pins them to the
/// generated message docs.
const LADDER_LEVELS_MIN: i32 = 2;
const LADDER_LEVELS_MAX: i32 = 100;
/// POV participation rates the contract takes, in basis points: the
/// `int32.gte`/`lte` rule on `PovTrigger.participation_rate_bps`. A test pins
/// them to the generated field docs.
const POV_RATE_BPS_MIN: i32 = 100;
const POV_RATE_BPS_MAX: i32 = 5_000;
/// POV durations the contract takes, in milliseconds: the `int64.gte`/`lte`
/// rule on `PovTrigger.duration_ms`. A test pins them to the generated field
/// docs.
const POV_DURATION_MS_MIN: i64 = 60_000;
const POV_DURATION_MS_MAX: i64 = 86_400_000;
/// Longest client trigger ID the contract takes, in UTF-8 bytes: the
/// `string.max_bytes` rule on `TriggerIntent.client_trigger_id`, whose
/// `min_len` is 1 and whose pattern refuses only NUL (U+0000). A test pins it
/// to the generated field docs.
const CLIENT_TRIGGER_ID_MAX_BYTES: usize = 36;

/// A client trigger ID filter, as the create takes it: 1 to
/// [`CLIENT_TRIGGER_ID_MAX_BYTES`] bytes of UTF-8 without NUL, sent exactly
/// as given. Another is refused with the code the server answers.
fn require_client_trigger_id(key: &str) -> Result<String> {
    if key.is_empty() || key.len() > CLIENT_TRIGGER_ID_MAX_BYTES {
        return Err(field_refusal(
            codes::CLIENT_TRIGGER_ID_INVALID,
            format!("client_trigger_id must be 1 to {CLIENT_TRIGGER_ID_MAX_BYTES} bytes of UTF-8"),
        ));
    }
    check_client_trigger_id_nul(key)?;
    Ok(key.to_owned())
}

/// A client trigger ID with NUL (U+0000), which the contract's pattern
/// refuses, refused with the code its length check raises. Every other
/// character is sent as given.
fn check_client_trigger_id_nul(id: &str) -> Result<()> {
    if id.contains('\0') {
        return Err(field_refusal(
            codes::CLIENT_TRIGGER_ID_INVALID,
            "client_trigger_id must not contain NUL (U+0000)",
        ));
    }
    Ok(())
}

/// Codes of the Triggers API's field refusals: a trigger or OCO field the SDK
/// refuses before sending carries the code the server answers for the same
/// mistake, so a pre-checked request and a server refusal read alike.
mod refusal_codes {
    pub const BAD_PRICE: &str = "ERROR_CODE_BAD_PRICE";
    pub const BATCH_TOO_LARGE: &str = "ERROR_CODE_BATCH_TOO_LARGE";
    pub const CLIENT_TRIGGER_ID_INVALID: &str = "ERROR_CODE_CLIENT_TRIGGER_ID_INVALID";
    pub const FEE_ASSET_NOT_ALLOWED: &str = "ERROR_CODE_FEE_ASSET_NOT_ALLOWED";
    pub const INVALID_ARGUMENT: &str = "ERROR_CODE_INVALID_ARGUMENT";
    pub const INVALID_ORDER_FLAGS: &str = "ERROR_CODE_INVALID_ORDER_FLAGS";
    pub const INVALID_STP_MODE: &str = "ERROR_CODE_INVALID_STP_MODE";
    pub const INVALID_TIME_IN_FORCE: &str = "ERROR_CODE_INVALID_TIME_IN_FORCE";
    pub const LADDER_LEVELS_INVALID: &str = "ERROR_CODE_LADDER_LEVELS_INVALID";
    pub const LIMIT_CHILD_SLIPPAGE_SET: &str = "ERROR_CODE_LIMIT_CHILD_SLIPPAGE_SET";
    pub const MAX_SLIPPAGE_INVALID: &str = "ERROR_CODE_MAX_SLIPPAGE_INVALID";
    pub const POV_DURATION_INVALID: &str = "ERROR_CODE_POV_DURATION_INVALID";
    pub const POV_LIMIT_PRICE_REQUIRED: &str = "ERROR_CODE_POV_LIMIT_PRICE_REQUIRED";
    pub const POV_RATE_INVALID: &str = "ERROR_CODE_POV_RATE_INVALID";
    pub const SLIPPAGE_BOUNDS_CONFLICT: &str = "ERROR_CODE_SLIPPAGE_BOUNDS_CONFLICT";
    pub const SLIPPAGE_BPS_INVALID: &str = "ERROR_CODE_SLIPPAGE_BPS_INVALID";
    pub const SLIPPAGE_TICKS_INVALID: &str = "ERROR_CODE_SLIPPAGE_TICKS_INVALID";
    pub const STP_MODE_NOT_ALLOWED: &str = "ERROR_CODE_STP_MODE_NOT_ALLOWED";
    pub const TRAILING_CHILD_NOT_MARKET: &str = "ERROR_CODE_TRAILING_CHILD_NOT_MARKET";
    pub const TRAILING_DISTANCE_INVALID: &str = "ERROR_CODE_TRAILING_DISTANCE_INVALID";
    pub const TRAILING_LIMIT_PRICE_BUY_ONLY: &str = "ERROR_CODE_TRAILING_LIMIT_PRICE_BUY_ONLY";
    pub const TRIGGER_ACTIVATION_PRICE_INVALID: &str =
        "ERROR_CODE_TRIGGER_ACTIVATION_PRICE_INVALID";
    pub const TRIGGER_BUY_REQUIRES_LIMIT: &str = "ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT";
    pub const TRIGGER_PRICE_INVALID: &str = "ERROR_CODE_TRIGGER_PRICE_INVALID";
    pub const TRIGGER_PRICE_SOURCE_UNSUPPORTED: &str =
        "ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED";
    pub const TRIGGER_PATCH_EMPTY: &str = "ERROR_CODE_TRIGGER_PATCH_EMPTY";
    pub const TRIGGER_QTY_INVALID: &str = "ERROR_CODE_TRIGGER_QTY_INVALID";
    pub const TWAP_DURATION_INVALID: &str = "ERROR_CODE_TWAP_DURATION_INVALID";
    pub const TWAP_INTERVAL_INVALID: &str = "ERROR_CODE_TWAP_INTERVAL_INVALID";
    pub const TWAP_SIZE_VARIANCE_INVALID: &str = "ERROR_CODE_TWAP_SIZE_VARIANCE_INVALID";
}
use refusal_codes as codes;

/// A trigger or OCO field refused before sending, as [`Error::Api`] with the
/// contract's code for the same mistake and no violation. It is never
/// retryable and never an unknown outcome.
fn field_refusal(code: &str, message: impl Into<String>) -> Error {
    Error::Api {
        message: message.into(),
        code: code.to_owned(),
        metadata: Vec::new(),
        violations: Vec::new(),
        answer: None,
    }
}

/// A trigger or OCO field refused before sending, as [`Error::Api`] with the
/// contract's code and the one violation the server gives the same mistake:
/// its field path and rule ID. The rules are the trigger handler's, so the
/// violation's message is the SDK's `message`.
fn field_rule_refusal(code: &str, field_path: &str, rule_id: &str, message: &str) -> Error {
    violation_text::refusal(code, field_path, rule_id, message, message)
}

/// `err`, a refusal with `code` and no violation of a field that breaks the
/// contract's rule `rule_id` at `field_path`, with the violation the API's
/// request validation reports for it: `detail` is that rule's message. Any
/// other error is returned as it is.
fn with_rule(err: Error, code: &str, field_path: &str, rule_id: &str, detail: &str) -> Error {
    match err {
        Error::Api {
            message,
            code: got,
            violations,
            ..
        } if got == code && violations.is_empty() => {
            violation_text::refusal(code, field_path, rule_id, message, detail)
        }
        other => other,
    }
}

/// Request validation's message for an `int64.gte` or `int32.gte` rule of 0.
const AT_LEAST_ZERO: &str = "must be greater than or equal to 0";

/// The most trigger types a cancel-all of triggers names: the contract's
/// `repeated.max_items` on `CancelAllTriggersRequest.trigger_types`.
const MAX_CANCEL_ALL_TRIGGER_TYPES: usize = 5;

/// Where request validation checks the `self_trade_prevention_mode` of a
/// trigger's or an OCO's intent: its field 4, after the quantity and before
/// the client ID.
const STP_RANK: Rank = (0, 4, 0);

/// Where request validation checks a trigger create's strategy: its field
/// (10 for a stop-loss, 11 a take-profit, 12 a trailing stop, 13 a TWAP, 14 a
/// ladder, 15 a POV of the intent).
fn strategy_field(trigger_type: CreateTriggerType) -> usize {
    match trigger_type {
        CreateTriggerType::StopLoss => 10,
        CreateTriggerType::TakeProfit => 11,
        CreateTriggerType::TrailingStop => 12,
        CreateTriggerType::Twap => 13,
        CreateTriggerType::Ladder => 14,
        CreateTriggerType::Pov => 15,
    }
}

/// Where request validation checks a trigger create's `trigger_price_source`:
/// field 4 of a stop-loss's or take-profit's strategy, field 8 of a trailing
/// stop's. A TWAP, ladder or POV carries none: `None`, its label refused
/// where its strategy is checked.
fn trigger_source_rank(trigger_type: CreateTriggerType) -> Option<Rank> {
    let field = match trigger_type {
        CreateTriggerType::StopLoss | CreateTriggerType::TakeProfit => 4,
        CreateTriggerType::TrailingStop => 8,
        _ => return None,
    };
    Some((0, strategy_field(trigger_type), field))
}

/// Where request validation checks an OCO leg's `trigger_price_source`: its
/// field 3, in the take-profit (field 6) or the stop-loss (field 7).
fn oco_source_rank(field: &str) -> Rank {
    (0, if field == "take_profit" { 6 } else { 7 }, 3)
}

/// An OCO leg's trigger price source, with the labels trigger reads use;
/// none or empty sends nothing (last trade price). A label the contract's
/// enum does not define is refused; `mark`, which it defines, is read and
/// refused by [`TriggersService`]'s leg check after the sub-account.
fn oco_leg_source(leg: &OcoLegParams, field: &str) -> Result<TriggerPriceSource> {
    match leg
        .trigger_price_source
        .as_deref()
        .map(|label| label.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("") => Ok(TriggerPriceSource::TriggerPriceSourceUnspecified),
        Some("last") => Ok(TriggerPriceSource::LastPrice),
        Some("index") => Ok(TriggerPriceSource::IndexPrice),
        Some("mark") => Ok(TriggerPriceSource::MarkPrice),
        Some(_) => Err(field_refusal(
            codes::TRIGGER_PRICE_SOURCE_UNSUPPORTED,
            format!("{field} trigger_price_source must be last or index"),
        )),
    }
}

/// A trigger's client ID as the contract takes it: 1 to 36 bytes of UTF-8
/// without NUL, sent exactly as given.
fn check_client_trigger_id(id: &str) -> Result<()> {
    if id.is_empty() {
        return Err(field_refusal(
            codes::CLIENT_TRIGGER_ID_INVALID,
            "client_trigger_id is required and must remain stable across retries",
        ));
    }
    if id.len() > CLIENT_TRIGGER_ID_MAX_BYTES {
        return Err(field_refusal(
            codes::CLIENT_TRIGGER_ID_INVALID,
            format!("client_trigger_id must be 1 to {CLIENT_TRIGGER_ID_MAX_BYTES} bytes of UTF-8"),
        ));
    }
    check_client_trigger_id_nul(id)
}

/// The refusal of a standalone trigger watching the mark price, a source
/// the schema allows and the SDK refuses: spot markets have none.
fn mark_source_refusal() -> Error {
    field_refusal(
        codes::TRIGGER_PRICE_SOURCE_UNSUPPORTED,
        "trigger_price_source mark is not supported: spot markets have no mark price",
    )
}

/// A TWAP's duration and slice interval, refused as the server's shape
/// check refuses them, the duration first: a missing or short duration with
/// `ERROR_CODE_TWAP_DURATION_INVALID`, a missing, short or overlong interval
/// with `ERROR_CODE_TWAP_INTERVAL_INVALID`, then a slice size variance
/// outside 0 to 2000 with `ERROR_CODE_TWAP_SIZE_VARIANCE_INVALID`, and last
/// a TWAP that would plan more than 1,000,000 slices with
/// `ERROR_CODE_TWAP_INTERVAL_INVALID`, as the exchange refuses it after the
/// shape check.
fn twap_window(params: &CreateTriggerParams) -> Result<(i64, i64)> {
    let duration_ms = params.twap_duration_ms.ok_or_else(|| {
        field_refusal(
            codes::TWAP_DURATION_INVALID,
            "twap_duration_ms is required for a twap",
        )
    })?;
    if duration_ms < TWAP_DURATION_MS_MIN {
        return Err(field_rule_refusal(
            codes::TWAP_DURATION_INVALID,
            "trigger.twap.duration_ms",
            "range",
            &format!("twap_duration_ms {duration_ms} is below the minimum {TWAP_DURATION_MS_MIN}"),
        ));
    }
    let slice_interval_ms = params.twap_slice_interval_ms.ok_or_else(|| {
        field_refusal(
            codes::TWAP_INTERVAL_INVALID,
            "twap_slice_interval_ms is required for a twap",
        )
    })?;
    if slice_interval_ms < TWAP_SLICE_INTERVAL_MS_MIN {
        return Err(field_rule_refusal(
            codes::TWAP_INTERVAL_INVALID,
            "trigger.twap.slice_interval_ms",
            "range",
            &format!(
                "twap_slice_interval_ms {slice_interval_ms} is below the minimum \
                 {TWAP_SLICE_INTERVAL_MS_MIN}"
            ),
        ));
    }
    // The contract's window rule, which the API names at the interval.
    if slice_interval_ms > duration_ms {
        return Err(field_rule_refusal(
            codes::TWAP_INTERVAL_INVALID,
            "trigger.twap.slice_interval_ms",
            "range",
            "twap_slice_interval_ms must not exceed twap_duration_ms",
        ));
    }
    if let Some(variance) = params.twap_slice_size_variance_bps
        && !(TWAP_SLICE_SIZE_VARIANCE_BPS_MIN..=TWAP_SLICE_SIZE_VARIANCE_BPS_MAX)
            .contains(&variance)
    {
        return Err(field_refusal(
            codes::TWAP_SIZE_VARIANCE_INVALID,
            format!(
                "twap_slice_size_variance_bps {variance} is outside \
                 {TWAP_SLICE_SIZE_VARIANCE_BPS_MIN}..{TWAP_SLICE_SIZE_VARIANCE_BPS_MAX}"
            ),
        ));
    }
    // Both are positive here; (d - 1) / i + 1 is d / i rounded up, without
    // overflow.
    let slices = (duration_ms - 1) / slice_interval_ms + 1;
    if slices > TWAP_SLICES_MAX {
        return Err(field_refusal(
            codes::TWAP_INTERVAL_INVALID,
            format!(
                "twap_slice_interval_ms {slice_interval_ms} plans {slices} slices over \
                 twap_duration_ms {duration_ms}; a TWAP plans at most 1,000,000 slices"
            ),
        ));
    }
    Ok((duration_ms, slice_interval_ms))
}

/// Hold `err`, a mistake the request's schema allows, in `held` as one the
/// server's handler refuses: after the schema and the sub-account.
fn hold_handler(held: &mut HeldRule, err: Error) {
    held.hold_in(Stage::Handler, (0, 0, 0), err);
}

/// `checked`, a basis-point cap or distance refused by [`validate_bps_at_most`]
/// or its like: within the contract's 1 to 10000, which the schema allows, a
/// refusal is the handler's and is held in `held`; outside it, the schema's,
/// and is returned.
fn handler_within_range(held: &mut HeldRule, bps: i32, checked: Result<()>) -> Result<()> {
    match checked {
        Err(err) if (1..=MAX_BPS).contains(&bps) => {
            hold_handler(held, err);
            Ok(())
        }
        other => other,
    }
}

/// The ID a trigger write names, at `field_path` of its request: one that
/// decodes to 0 breaks the contract's `fixed64.gt` rule there and is refused
/// with `ERROR_CODE_VALIDATION_ERROR` and that violation.
fn write_trigger_id(kind: IdKind, raw: &str, label: &str, field_path: &str) -> Result<u64> {
    pid::parse_input_or(kind, raw, label, |message| {
        violation_text::rule_refusal(
            field_path,
            "fixed64.gt",
            message,
            violation_text::greater_than(0),
        )
    })
}

/// A basis-point cap or distance: outside 1 to 10000 (0 clears when
/// `allow_clear`) is `range_code`; within it but above `max`, a slippage cap
/// that would leave a sell no positive price, is `MAX_SLIPPAGE_INVALID`.
fn validate_bps(field: &str, bps: i32, allow_clear: bool, range_code: &str) -> Result<()> {
    validate_bps_at_most(field, bps, allow_clear, MAX_BPS, range_code)
}

fn validate_bps_at_most(
    field: &str,
    bps: i32,
    allow_clear: bool,
    max: i32,
    range_code: &str,
) -> Result<()> {
    if allow_clear && bps == 0 {
        return Ok(());
    }
    if !(1..=MAX_BPS).contains(&bps) {
        return Err(field_refusal(
            range_code,
            format!("{field} must be between 1 and {max}"),
        ));
    }
    if bps > max {
        return Err(field_refusal(
            codes::MAX_SLIPPAGE_INVALID,
            format!("{field} must be between 1 and {max}"),
        ));
    }
    Ok(())
}

/// A price for `symbol` (or any market when `None`) in ticks. A negative price,
/// and 0 unless `allow_zero`, is refused with `code`.
fn coded_price_ticks(
    price: &crate::Price,
    symbol: Option<&str>,
    field: &str,
    allow_zero: bool,
    code: &str,
) -> Result<i64> {
    price.compatible_with(symbol)?;
    let ticks = price.as_ticks();
    if ticks < 0 || (ticks == 0 && !allow_zero) {
        return Err(field_refusal(
            code,
            if allow_zero {
                format!("{field} must not be negative")
            } else {
                format!("{field} must be positive")
            },
        ));
    }
    Ok(ticks)
}

/// A trigger or OCO quantity. One that does not fit the market (another
/// domain, scale, symbol or symbol ID) keeps its uncoded refusal, checked
/// first; one that fits and is not positive is refused with `code`.
fn coded_qty_scaled(
    qty: &crate::Quantity,
    market: &crate::catalogs::Market,
    code: &str,
) -> Result<i64> {
    let (scale, symbol, symbol_id) = (
        market.base_quantity_scale,
        Some(market.symbol.as_str()),
        Some(market.symbol_id),
    );
    if qty.as_scaled() <= 0 {
        qty.compatible_with(
            crate::QuantityDomain::OrderBase,
            Some(scale),
            symbol,
            symbol_id,
        )?;
        return Err(field_refusal(code, "qty must be positive"));
    }
    resolve_qty_scaled(qty, scale, symbol, symbol_id)
}

// The flat public helper must not silently discard fields when it selects a
// different strategy or one of the contract's fixed child executions.
fn validate_create_option_applicability(p: &CreateTriggerParams) -> Result<()> {
    use CreateTriggerType::{Ladder, Pov, StopLoss, TakeProfit, TrailingStop, Twap};
    for (present, option, supported, label) in [
        (
            p.trailing_distance_ticks.is_some(),
            "trailing_distance_ticks",
            TrailingStop,
            "trailing_stop",
        ),
        (
            p.trailing_distance_bps.is_some(),
            "trailing_distance_bps",
            TrailingStop,
            "trailing_stop",
        ),
        (
            p.activation_price.is_some(),
            "activation_price",
            TrailingStop,
            "trailing_stop",
        ),
        (
            p.twap_duration_ms.is_some(),
            "twap_duration_ms",
            Twap,
            "twap",
        ),
        (
            p.twap_slice_interval_ms.is_some(),
            "twap_slice_interval_ms",
            Twap,
            "twap",
        ),
        (
            p.twap_jitter_enabled.is_some(),
            "twap_jitter_enabled",
            Twap,
            "twap",
        ),
        (
            p.twap_slice_size_variance_bps.is_some(),
            "twap_slice_size_variance_bps",
            Twap,
            "twap",
        ),
        (
            p.ladder_price_min.is_some(),
            "ladder_price_min",
            Ladder,
            "ladder",
        ),
        (
            p.ladder_price_max.is_some(),
            "ladder_price_max",
            Ladder,
            "ladder",
        ),
        (p.ladder_levels.is_some(), "ladder_levels", Ladder, "ladder"),
        (p.ladder_prices.is_some(), "ladder_prices", Ladder, "ladder"),
        (
            p.ladder_distribution.is_some(),
            "ladder_distribution",
            Ladder,
            "ladder",
        ),
        (
            p.pov_participation_rate_bps.is_some(),
            "pov_participation_rate_bps",
            Pov,
            "pov",
        ),
        (p.pov_duration_ms.is_some(), "pov_duration_ms", Pov, "pov"),
    ] {
        if present && p.trigger_type != supported {
            return Err(Error::validation(format!(
                "{option} applies only to {label}"
            )));
        }
    }
    // The contract's ladder places limit GTC orders only: a market order
    // type is refused, never sent as resting limit orders.
    if p.trigger_type == Ladder && p.order_type == CreateOrderType::Market {
        return Err(Error::validation(
            "order_type=market does not apply to a ladder: a ladder places limit GTC orders only",
        ));
    }
    // Every POV slice is an IOC limit order at the POV's limit price.
    if p.trigger_type == Pov && p.order_type == CreateOrderType::Market {
        return Err(Error::validation(
            "order_type=market does not apply to a pov: a pov places limit IOC orders only",
        ));
    }
    if p.trigger_price.is_some() && !matches!(p.trigger_type, StopLoss | TakeProfit) {
        return Err(Error::validation(
            "trigger_price applies only to stop_loss or take_profit",
        ));
    }
    if p.post_only && matches!(p.trigger_type, TrailingStop | Twap | Pov) {
        return Err(field_refusal(
            codes::INVALID_ORDER_FLAGS,
            "post_only applies only to limit GTC stops or ladder",
        ));
    }
    if p.limit_price.is_some()
        && (p.trigger_type == Ladder
            || (p.trigger_type != TrailingStop && p.order_type == CreateOrderType::Market))
    {
        return Err(Error::validation(
            "limit_price applies only to limit children or a buy trailing_stop",
        ));
    }
    if (matches!(p.trigger_type, Ladder | Pov)
        || (p.trigger_type == Twap && p.order_type == CreateOrderType::Limit))
        && (p.max_slippage_ticks.is_some() || p.max_slippage_bps.is_some())
    {
        let message = "max_slippage_ticks and max_slippage_bps apply only to market children or trailing_stop";
        // A TWAP's limit slices take no slippage bound; a ladder or POV has
        // no field for one at all.
        if p.trigger_type == Twap {
            return Err(field_refusal(codes::LIMIT_CHILD_SLIPPAGE_SET, message));
        }
        return Err(Error::validation(message));
    }
    // No trigger child has a GTD execution: refuse it for every strategy
    // rather than send a child with a lifetime the caller did not choose.
    if p.time_in_force == Some(CreateTimeInForce::Gtd) {
        return Err(field_refusal(
            codes::INVALID_TIME_IN_FORCE,
            "time_in_force=Gtd is not valid for trigger child orders",
        ));
    }
    // None leaves execution unspecified. Ladder and twap limit slices are GTC.
    // A market child, a trailing stop and a POV slice always execute IOC, so
    // they accept only None or Ioc: another time in force is refused, never
    // sent as IOC.
    if p.trigger_type == Pov {
        if matches!(
            p.time_in_force,
            Some(CreateTimeInForce::Gtc | CreateTimeInForce::Fok)
        ) {
            return Err(field_refusal(
                codes::INVALID_TIME_IN_FORCE,
                "time_in_force must be Ioc for pov slices",
            ));
        }
    } else if p.trigger_type == Ladder
        || (p.trigger_type == Twap && p.order_type == CreateOrderType::Limit)
    {
        if matches!(
            p.time_in_force,
            Some(CreateTimeInForce::Ioc | CreateTimeInForce::Fok)
        ) {
            return Err(field_refusal(
                codes::INVALID_TIME_IN_FORCE,
                "time_in_force must be Gtc for ladder or twap limit slices",
            ));
        }
    } else if p.trigger_type == TrailingStop || p.order_type == CreateOrderType::Market {
        match p.time_in_force {
            Some(CreateTimeInForce::Fok) => {
                return Err(field_refusal(
                    codes::INVALID_TIME_IN_FORCE,
                    "time_in_force=Fok applies only to stop_loss or take_profit limit children",
                ));
            }
            Some(CreateTimeInForce::Gtc) => {
                return Err(field_refusal(
                    codes::INVALID_TIME_IN_FORCE,
                    "time_in_force=Gtc applies only to limit children; a market or trailing_stop child executes IOC",
                ));
            }
            _ => {}
        }
    }
    if p.trigger_type == TrailingStop
        && p.side == CreateSide::Sell
        && p.order_type == CreateOrderType::Limit
    {
        // "A trailing stop that sells must have a MARKET child order."
        return Err(field_refusal(
            codes::TRAILING_CHILD_NOT_MARKET,
            "order_type=limit applies only to buy trailing_stop children",
        ));
    }
    Ok(())
}

/// Refuse a blank market filter of a cancel-all of triggers: it would resolve
/// to no market and so match every market.
fn check_cancel_all_symbols(opts: &CancelAllTriggersOpts) -> Result<()> {
    const OP: &str = "triggers.cancel_all";
    if opts
        .symbol
        .as_deref()
        .is_some_and(|symbol| symbol.trim().is_empty())
    {
        return Err(Error::validation(format!(
            "{OP} symbol must not be blank; leave it None to match every market"
        )));
    }
    if let Some(i) = opts.symbols.iter().position(|s| s.trim().is_empty()) {
        return Err(Error::validation(format!(
            "{OP} symbols[{i}] must not be blank; leave symbols empty to match every market"
        )));
    }
    Ok(())
}

fn trigger_type_to_proto(trigger_type: CreateTriggerType) -> TriggerType {
    match trigger_type {
        CreateTriggerType::StopLoss => TriggerType::STOP_LOSS,
        CreateTriggerType::TakeProfit => TriggerType::TAKE_PROFIT,
        CreateTriggerType::TrailingStop => TriggerType::TRAILING_STOP,
        CreateTriggerType::Twap => TriggerType::TWAP,
        CreateTriggerType::Ladder => TriggerType::LADDER,
        CreateTriggerType::Pov => TriggerType::POV,
    }
}

#[derive(Clone)]
pub struct TriggersService {
    ctx: ServiceContext,
}

impl TriggersService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    fn client(&self) -> TriggersServiceClient<crate::transport::SharedTransport> {
        TriggersServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        )
    }

    /// [`Self::client`] for `req`, which has a `dry_run` field: a dry run is
    /// sent as JSON.
    fn client_for<M: serde::Serialize>(
        &self,
        req: &M,
    ) -> TriggersServiceClient<crate::transport::SharedTransport> {
        TriggersServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config_for(req),
        )
    }

    /// List triggers. `limit` is 1 to 1000, and 0 takes the default of 100;
    /// above 1000 is refused before sending.
    ///
    /// Retries `unavailable` (HTTP 503) with the same request: right after a
    /// trigger change the server answers it until the change is readable,
    /// rather than return the trigger's previous state. The retry starts at
    /// 25 ms, doubles up to 500 ms and gives up after about 2 s, returning
    /// the last error.
    pub async fn list(&self, mut req: ListTriggersRequest) -> Result<TriggersList> {
        req.subaccount_id = scope::optional_subaccount(&self.ctx, req.subaccount_id)?;
        self.list_scoped(req).await
    }

    /// Sends `req` with its sub-account as given: the typed helpers resolve
    /// it from a [`SubAccountScope`] first, so [`SubAccountScope::Main`] stays the main
    /// account.
    async fn list_scoped(&self, req: ListTriggersRequest) -> Result<TriggersList> {
        check_limit("triggers.list", req.limit, TRIGGER_LIST_LIMIT_MAX)?;
        // Triggers are labelled with their symbol from the catalogs.
        self.ctx.settle_catalogs().await;
        let client = self.client();
        let resp = unary::await_auth_retrying_unavailable(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/ListTriggers",
            req,
            unary::TRIGGER_READ_RETRY,
            |req, opts| client.list_triggers_with_options(req, opts),
        )
        .await?
        .into_owned();
        let mut list = triggers_list_from_proto(&resp)?;
        for trigger in &mut list.triggers {
            self.label_from_catalogs(trigger);
        }
        Ok(list)
    }

    /// List triggers with typed filters: symbol, status, trigger type and
    /// parent order (see [`ListTriggersOpts`]). A filter that does not parse
    /// is refused with `Error::Validation` before anything is sent.
    pub async fn list_with(&self, opts: ListTriggersOpts) -> Result<TriggersList> {
        use crate::codecs::decode::trigger_status_from_label;
        let mut req = ListTriggersRequest {
            // Proto u32: 0 means omit / server default.
            limit: opts.limit.unwrap_or(0),
            ..Default::default()
        };
        // A blank symbol would list every market: refused before any wait.
        crate::catalogs::Manager::check_optional_symbol(opts.symbol.as_deref())?;
        if opts.symbol.is_some() || opts.symbol_id.is_some() {
            self.ctx.wait_for_catalogs().await?;
        }
        req.symbol_id = self
            .ctx
            .catalogs
            .optional_order_symbol_id(opts.symbol.as_deref(), opts.symbol_id)?;
        if let Some(token) = opts.page_token {
            req.page_token = token;
        }
        req.subaccount_id = scope::resolve_subaccount(&self.ctx, opts.subaccount_id)?;
        for label in &opts.status {
            let status = trigger_status_from_label(label).map_err(Error::validation)?;
            req.status.push(status.into());
        }
        if let Some(trigger_type) = opts.trigger_type {
            req.trigger_type = trigger_type_to_proto(trigger_type).into();
        }
        if let Some(parent) = opts.parent_order_id.as_deref() {
            req.parent_order_id = Some(pid::parse_input(
                f::list_triggers_request::PARENT_ORDER_ID,
                parent,
                "parent_order_id",
            )?);
        }
        if let Some(oco) = opts.order_list_id.as_deref() {
            req.order_list_id = Some(pid::parse_input(
                f::list_triggers_request::ORDER_LIST_ID,
                oco,
                "order_list_id",
            )?);
        }
        if let Some(key) = opts.client_list_id.as_deref() {
            req.client_list_id = Some(require_client_list_id(key, "client_list_id")?);
        }
        if let Some(key) = opts.client_trigger_id.as_deref() {
            req.client_trigger_id = Some(require_client_trigger_id(key)?);
        }
        self.list_scoped(req).await
    }

    /// Read one trigger.
    ///
    /// Once a create, modify, pause or resume has answered, this returns the
    /// trigger as changed: it retries `unavailable` (HTTP 503) with the same
    /// request, as [`Self::list`] does, and never falls back to a cached copy.
    /// A trigger that has ended stays readable with no expiry.
    pub async fn get(&self, mut req: GetTriggerRequest) -> Result<Option<Trigger>> {
        req.subaccount_id = scope::optional_subaccount(&self.ctx, req.subaccount_id)?;
        self.get_scoped(req).await
    }

    /// Sends `req` with its sub-account as given: the typed helpers resolve
    /// it from a [`SubAccountScope`] first, so [`SubAccountScope::Main`] stays the main
    /// account.
    async fn get_scoped(&self, req: GetTriggerRequest) -> Result<Option<Trigger>> {
        let requested = pid::text(f::get_trigger_request::TRIGGER_ID, req.trigger_id);
        // The trigger is labelled with its symbol from the catalogs.
        self.ctx.settle_catalogs().await;
        let client = self.client();
        let resp = unary::await_auth_retrying_unavailable(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/GetTrigger",
            req,
            unary::TRIGGER_READ_RETRY,
            |req, opts| client.get_trigger_with_options(req, opts),
        )
        .await?
        .into_owned();
        let trigger = get_trigger_from_proto(&resp)?;
        // A read by ID must answer the trigger it asked for.
        if let Some(trigger) = &trigger {
            crate::codecs::decode::require_echoed_id(
                "GetTrigger",
                "trigger_id",
                &trigger.trigger_id,
                &requested,
            )?;
        }
        Ok(trigger.map(|mut trigger| {
            self.label_from_catalogs(&mut trigger);
            trigger
        }))
    }

    /// Names a read trigger's symbol and gives its quantities the pair's base
    /// quantity scale, both from the loaded catalogs. Without them the trigger
    /// keeps an empty symbol and unscaled quantities.
    fn label_from_catalogs(&self, trigger: &mut Trigger) {
        if trigger.symbol.is_empty() {
            trigger.symbol = self.ctx.catalogs.display_symbol(trigger.symbol_id);
        }
        attach_trigger_scale(
            trigger,
            self.ctx
                .catalogs
                .base_quantity_scale_for_symbol_id(trigger.symbol_id),
        );
    }

    /// Retrieve a trigger using the public string ID returned by create and list calls.
    pub async fn get_by_id(
        &self,
        trigger_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<Option<Trigger>> {
        self.get_scoped(GetTriggerRequest {
            trigger_id: pid::parse_input(
                f::get_trigger_request::TRIGGER_ID,
                trigger_id,
                "trigger_id",
            )?,
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            ..Default::default()
        })
        .await
    }

    /// A trigger create. The server checks its shape, then its schema, then
    /// authorizes the sub-account, then makes its handler's checks: a
    /// sub-account of 0 is held after the schema's mistakes and before the
    /// handler's, and before the pair lookup. Among the schema's mistakes, one
    /// with a precise code answers before one coded
    /// `ERROR_CODE_VALIDATION_ERROR` ([`HeldRule::precise_first`]).
    fn encode_create_params(&self, params: &CreateTriggerParams) -> Result<CreateTriggerRequest> {
        let mut held = HeldRule::precise_first();
        let req = self.check_create_params(params, &mut held);
        held.settle(req)
    }

    fn check_create_params(
        &self,
        params: &CreateTriggerParams,
        held: &mut HeldRule,
    ) -> Result<CreateTriggerRequest> {
        validate_create_option_applicability(params)?;
        // The server checks a trigger's shape before its schema, its
        // sub-account and its market: a TWAP's window, a POV's fee asset and
        // STP mode. None needs the market.
        match params.trigger_type {
            CreateTriggerType::Twap => {
                twap_window(params)?;
            }
            CreateTriggerType::Pov => {
                if let Some(asset) = params.fee_asset {
                    Self::fee_asset(asset, params.side)?;
                }
                if let Some(mode) = params.self_trade_prevention_mode.as_deref() {
                    Self::stp_mode(mode, "trigger.self_trade_prevention_mode")?;
                }
            }
            _ => {}
        }
        // A label the schema checks as a defined enum needs no market: it is
        // read now and its refusal held at its field's place, before the
        // sub-account and the pair lookup; with the market known, it is
        // refused at that place among the schema's checks below.
        let stp = params
            .self_trade_prevention_mode
            .as_deref()
            .map(|mode| Self::stp_mode(mode, "trigger.self_trade_prevention_mode"))
            .transpose();
        if let Err(err) = &stp {
            held.hold(STP_RANK, err.clone());
        }
        let source = params
            .trigger_price_source
            .as_deref()
            .map(Self::trigger_price_source)
            .transpose();
        if let (Err(err), Some(rank)) = (&source, trigger_source_rank(params.trigger_type)) {
            held.hold(rank, err.clone());
        }
        let subaccount_id = scope::resolve_write_subaccount(&self.ctx, params.subaccount_id, held)?;
        // Resolve the market once: the ID sent, the quantity scale and every
        // symbol check below use the catalog's market, not the caller's text.
        // A pair the catalog does not list answers after every mistake of the
        // schema that needs no pair, which the server checks before it.
        let market = match self.ctx.catalogs.require_market(&params.symbol) {
            Ok(market) => market,
            Err(err) => {
                self.pair_free_create_mistakes(params, held);
                return Err(held.after_lookup(err));
            }
        };
        let canonical;
        let params = if params.symbol == market.symbol {
            params
        } else {
            canonical = CreateTriggerParams {
                symbol: market.symbol.clone(),
                ..params.clone()
            };
            &canonical
        };
        let qty = coded_qty_scaled(&params.qty, &market, codes::TRIGGER_QTY_INVALID)?;
        let mut intent = TriggerIntent {
            symbol_id: market.symbol_id,
            qty_scaled: qty,
            ..Default::default()
        };
        if let Some(asset) = params.fee_asset {
            intent.fee_asset = match Self::fee_asset(asset, params.side) {
                Ok(asset) => asset.into(),
                // A POV's fee asset is checked with its shape, before the
                // schema; any other trigger's by the handler.
                Err(err) if params.trigger_type != CreateTriggerType::Pov => {
                    hold_handler(held, err);
                    ProtoFeeAsset::Base.into()
                }
                Err(err) => return Err(err),
            };
        }
        // Field 4, `self_trade_prevention_mode`, then field 5, the client
        // trigger ID.
        if let Some(mode) = stp? {
            intent.self_trade_prevention_mode = mode.into();
        }
        check_client_trigger_id(&params.client_trigger_id)?;
        intent.client_trigger_id = params.client_trigger_id.clone();
        // A TWAP, ladder or POV watches no price: any source it is given is
        // refused at its strategy.
        if matches!(
            params.trigger_type,
            CreateTriggerType::Twap | CreateTriggerType::Ladder | CreateTriggerType::Pov
        ) {
            match &source {
                Err(err) => return Err(err.clone()),
                Ok(Some(TriggerPriceSource::MarkPrice)) => return Err(mark_source_refusal()),
                Ok(Some(source))
                    if *source != TriggerPriceSource::TriggerPriceSourceUnspecified =>
                {
                    return Err(Error::validation(
                        "trigger_price_source applies only to stop_loss, take_profit and trailing_stop triggers",
                    ));
                }
                Ok(_) => {}
            }
        }

        let side = match params.side {
            CreateSide::Buy => Side::Buy,
            CreateSide::Sell => Side::Sell,
        };

        intent.strategy = Some(match params.trigger_type {
            CreateTriggerType::StopLoss | CreateTriggerType::TakeProfit => {
                let cond = self.encode_stop_strategy(params, side, source, held)?;
                if matches!(params.trigger_type, CreateTriggerType::StopLoss) {
                    trigger_intent::Strategy::StopLoss(Box::new(cond))
                } else {
                    trigger_intent::Strategy::TakeProfit(Box::new(cond))
                }
            }
            CreateTriggerType::TrailingStop => trigger_intent::Strategy::TrailingStop(Box::new(
                self.encode_trailing_strategy(params, side, source, held)?,
            )),
            CreateTriggerType::Twap => trigger_intent::Strategy::Twap(Box::new(
                self.encode_twap_strategy(params, side, held)?,
            )),
            CreateTriggerType::Ladder => trigger_intent::Strategy::Ladder(Box::new(
                Self::encode_ladder_strategy(params, side)?,
            )),
            CreateTriggerType::Pov => {
                trigger_intent::Strategy::Pov(Box::new(Self::encode_pov_strategy(params, side)?))
            }
        });
        let mut req = CreateTriggerRequest {
            subaccount_id,
            ..Default::default()
        };
        *req.trigger.get_or_insert_default() = intent;
        Ok(req)
    }

    /// A TWAP's strategy, its window checked with its shape: its execution
    /// (a market slice's cap, a limit slice's price).
    fn encode_twap_strategy(
        &self,
        params: &CreateTriggerParams,
        side: Side,
        held: &mut HeldRule,
    ) -> Result<TwapTrigger> {
        let (duration_ms, slice_interval_ms) = twap_window(params)?;
        let mut twap = TwapTrigger {
            side: side.into(),
            duration_ms,
            slice_interval_ms,
            jitter_enabled: params.twap_jitter_enabled.unwrap_or(false),
            slice_size_variance_bps: params.twap_slice_size_variance_bps.unwrap_or(0),
            ..Default::default()
        };
        twap.execution = Some(match params.order_type {
            CreateOrderType::Market => {
                let mut ioc = TwapMarketIoc::default();
                match (params.max_slippage_ticks, params.max_slippage_bps) {
                    (Some(_), Some(_)) => {
                        return Err(field_refusal(
                            codes::SLIPPAGE_BOUNDS_CONFLICT,
                            "twap market_ioc allows at most one of max_slippage_ticks or max_slippage_bps",
                        ));
                    }
                    (Some(ticks), None) => {
                        if ticks <= 0 {
                            return Err(field_refusal(
                                codes::SLIPPAGE_TICKS_INVALID,
                                "max_slippage_ticks must be positive",
                            ));
                        }
                        ioc.max_slippage =
                            Some(twap_market_ioc::MaxSlippage::MaxSlippageTicks(ticks));
                    }
                    (None, Some(bps)) => {
                        // A slice that sells takes no 100% cap: it
                        // would leave no positive price to sell at.
                        let max = match params.side {
                            CreateSide::Sell => MAX_SELLING_SLIPPAGE_BPS,
                            CreateSide::Buy => MAX_BPS,
                        };
                        let checked = validate_bps_at_most(
                            "max_slippage_bps",
                            bps,
                            false,
                            max,
                            codes::SLIPPAGE_BPS_INVALID,
                        );
                        handler_within_range(held, bps, checked)?;
                        ioc.max_slippage = Some(twap_market_ioc::MaxSlippage::MaxSlippageBps(bps));
                    }
                    (None, None) => {}
                }
                twap_trigger::Execution::MarketIoc(Box::new(ioc))
            }
            CreateOrderType::Limit => {
                let price = params.limit_price.as_ref().ok_or_else(|| {
                    field_refusal(codes::BAD_PRICE, "twap limit slices require limit_price")
                })?;
                twap_trigger::Execution::LimitGtc(Box::new(TwapLimitGtc {
                    price_ticks: coded_price_ticks(
                        price,
                        Some(&params.symbol),
                        "limit_price",
                        false,
                        codes::BAD_PRICE,
                    )?,
                    ..Default::default()
                }))
            }
        });
        Ok(twap)
    }

    /// A ladder's strategy, checked in the server's order: its prices (a
    /// range's bounds and levels, or its individual prices), then its size
    /// distribution with the ratio or weights it takes.
    fn encode_ladder_strategy(params: &CreateTriggerParams, side: Side) -> Result<LadderTrigger> {
        let ladder_price = |price: &crate::Price, field: &str| {
            coded_price_ticks(
                price,
                Some(&params.symbol),
                field,
                false,
                codes::TRIGGER_PRICE_INVALID,
            )
        };
        let has_range = params.ladder_price_min.is_some()
            || params.ladder_price_max.is_some()
            || params.ladder_levels.is_some();
        let (prices, levels) = match &params.ladder_prices {
            Some(_) if has_range => {
                return Err(Error::validation(
                    "a ladder takes either ladder_prices or a range (ladder_price_min, \
                     ladder_price_max and ladder_levels), not both",
                ));
            }
            Some(prices) => {
                let count = i32::try_from(prices.len()).unwrap_or(i32::MAX);
                if !(LADDER_LEVELS_MIN..=LADDER_LEVELS_MAX).contains(&count) {
                    return Err(field_refusal(
                        codes::LADDER_LEVELS_INVALID,
                        format!(
                            "ladder_prices has {} prices, outside {LADDER_LEVELS_MIN}..={LADDER_LEVELS_MAX}",
                            prices.len()
                        ),
                    ));
                }
                let mut price_ticks = Vec::with_capacity(prices.len());
                for (i, price) in prices.iter().enumerate() {
                    let field = format!("ladder_prices[{i}]");
                    let ticks = ladder_price(price, &field)?;
                    if price_ticks.last().is_some_and(|last| *last >= ticks) {
                        return Err(field_refusal(
                            codes::TRIGGER_PRICE_INVALID,
                            format!(
                                "{field} must be above the price before it: prices increase strictly"
                            ),
                        ));
                    }
                    price_ticks.push(ticks);
                }
                let levels = price_ticks.len();
                let prices = ladder_trigger::Prices::CustomPrices(Box::new(LadderPrices {
                    price_ticks,
                    ..Default::default()
                }));
                (prices, levels)
            }
            None => {
                let range_price = |price: Option<&crate::Price>, field: &str| {
                    let price = price.ok_or_else(|| {
                        field_refusal(
                            codes::TRIGGER_PRICE_INVALID,
                            format!("ladder requires {field}"),
                        )
                    })?;
                    ladder_price(price, field)
                };
                let price_min_ticks =
                    range_price(params.ladder_price_min.as_ref(), "ladder_price_min")?;
                let price_max_ticks =
                    range_price(params.ladder_price_max.as_ref(), "ladder_price_max")?;
                let levels = params.ladder_levels.ok_or_else(|| {
                    field_refusal(
                        codes::LADDER_LEVELS_INVALID,
                        "ladder_levels is required for a ladder",
                    )
                })?;
                if !(LADDER_LEVELS_MIN..=LADDER_LEVELS_MAX).contains(&levels) {
                    return Err(field_refusal(
                        codes::LADDER_LEVELS_INVALID,
                        format!(
                            "ladder_levels {levels} is outside {LADDER_LEVELS_MIN}..={LADDER_LEVELS_MAX}"
                        ),
                    ));
                }
                if price_min_ticks <= 0 || price_max_ticks <= price_min_ticks {
                    return Err(field_refusal(
                        codes::TRIGGER_PRICE_INVALID,
                        "ladder prices must be positive and max must exceed min",
                    ));
                }
                let prices = ladder_trigger::Prices::Range(Box::new(LadderRange {
                    price_min_ticks,
                    price_max_ticks,
                    levels,
                    ..Default::default()
                }));
                (prices, levels as usize)
            }
        };
        let distribution = params
            .ladder_distribution
            .as_ref()
            .ok_or_else(|| Error::validation("a ladder requires ladder_distribution"))?;
        let mut ladder = LadderTrigger {
            side: side.into(),
            post_only: params.post_only,
            prices: Some(prices),
            ..Default::default()
        };
        ladder.size_distribution = match distribution {
            LadderSizeDistribution::Even => LadderDistribution::EVEN,
            LadderSizeDistribution::LinearIncreasing => LadderDistribution::LINEAR_INCREASING,
            LadderSizeDistribution::LinearDecreasing => LadderDistribution::LINEAR_DECREASING,
            LadderSizeDistribution::Exponential { ratio_bps } => {
                crate::models::ladder::check_ratio_bps(*ratio_bps)?;
                ladder.ratio_bps = Some(*ratio_bps);
                LadderDistribution::EXPONENTIAL
            }
            LadderSizeDistribution::Custom { weights_bps } => {
                crate::models::ladder::check_weights_bps(weights_bps, levels)?;
                ladder.weights_bps = weights_bps.clone();
                LadderDistribution::CUSTOM
            }
        }
        .into();
        Ok(ladder)
    }

    /// A POV's strategy, its side, fee asset and STP mode checked with its
    /// shape: its limit price, participation rate and duration.
    fn encode_pov_strategy(params: &CreateTriggerParams, side: Side) -> Result<PovTrigger> {
        let limit_price_ticks = params
            .limit_price
            .as_ref()
            .ok_or_else(|| {
                field_refusal(
                    codes::POV_LIMIT_PRICE_REQUIRED,
                    "a pov requires limit_price: the price its slices never trade beyond",
                )
            })
            .and_then(|price| {
                coded_price_ticks(
                    price,
                    Some(&params.symbol),
                    "limit_price",
                    false,
                    codes::POV_LIMIT_PRICE_REQUIRED,
                )
            })?;
        let rate = params.pov_participation_rate_bps.ok_or_else(|| {
            field_refusal(
                codes::POV_RATE_INVALID,
                "pov_participation_rate_bps is required for a pov",
            )
        })?;
        if !(POV_RATE_BPS_MIN..=POV_RATE_BPS_MAX).contains(&rate) {
            return Err(field_refusal(
                codes::POV_RATE_INVALID,
                format!(
                    "pov_participation_rate_bps {rate} is outside {POV_RATE_BPS_MIN}..={POV_RATE_BPS_MAX}"
                ),
            ));
        }
        let duration_ms = params.pov_duration_ms.ok_or_else(|| {
            field_refusal(
                codes::POV_DURATION_INVALID,
                "pov_duration_ms is required for a pov",
            )
        })?;
        if !(POV_DURATION_MS_MIN..=POV_DURATION_MS_MAX).contains(&duration_ms) {
            return Err(field_refusal(
                codes::POV_DURATION_INVALID,
                format!(
                    "pov_duration_ms {duration_ms} is outside {POV_DURATION_MS_MIN}..={POV_DURATION_MS_MAX}"
                ),
            ));
        }
        Ok(PovTrigger {
            side: side.into(),
            limit_price_ticks,
            participation_rate_bps: rate,
            duration_ms,
            ..Default::default()
        })
    }

    /// Hold in `held`, at its field's place, the first mistake of a trigger
    /// create's schema that needs no pair and is not a label (those are held
    /// already): a quantity that is not positive (field 2), the client
    /// trigger ID (5), then its strategy: a stop-loss's, take-profit's or
    /// trailing stop's before its trigger price source (its trigger price and
    /// child; its distance, activation price, cap and maximum price), a
    /// TWAP's execution, a ladder's bounds and levels, a POV's limit price,
    /// rate and duration. Only
    /// a pair the catalog does not list needs this: with the pair, each is
    /// checked in its place. A mistake only the handler refuses is not one;
    /// the server refuses it after the pair lookup.
    fn pair_free_create_mistakes(&self, params: &CreateTriggerParams, held: &mut HeldRule) {
        if params.qty.as_scaled() <= 0 {
            held.hold(
                (0, 2, 0),
                field_refusal(codes::TRIGGER_QTY_INVALID, "qty must be positive"),
            );
        }
        let _ = held.note(
            (0, 5, 0),
            check_client_trigger_id(&params.client_trigger_id),
        );
        let side = match params.side {
            CreateSide::Buy => Side::Buy,
            CreateSide::Sell => Side::Sell,
        };
        // The handler's mistakes found on the way are dropped.
        let mut handler = HeldRule::default();
        let strategy = match params.trigger_type {
            CreateTriggerType::StopLoss | CreateTriggerType::TakeProfit => self
                .encode_stop_strategy(params, side, Ok(None), &mut handler)
                .map(drop),
            CreateTriggerType::TrailingStop => self
                .encode_trailing_strategy(params, side, Ok(None), &mut handler)
                .map(drop),
            CreateTriggerType::Twap => self
                .encode_twap_strategy(params, side, &mut handler)
                .map(drop),
            CreateTriggerType::Ladder => Self::encode_ladder_strategy(params, side).map(drop),
            CreateTriggerType::Pov => Self::encode_pov_strategy(params, side).map(drop),
        };
        let _ = held.note((0, strategy_field(params.trigger_type), 1), strategy);
    }

    /// Hold in `held`, at its field's place, the first mistake of an OCO
    /// create's schema that needs no pair and is not a label: a quantity
    /// that is not positive (field 3), the client list ID (5), then each
    /// leg's trigger price and child (the take-profit, 6; the stop-loss, 7).
    /// As for a trigger, only a pair the catalog does not list needs this.
    fn pair_free_oco_mistakes(&self, params: &CreateOcoParams, held: &mut HeldRule) {
        if params.qty.as_scaled() <= 0 {
            held.hold(
                (0, 3, 0),
                field_refusal(codes::TRIGGER_QTY_INVALID, "qty must be positive"),
            );
        }
        let _ = held.note(
            (0, 5, 0),
            require_client_list_id(&params.client_list_id, "client_list_id"),
        );
        let mut handler = HeldRule::default();
        for (leg, field, place) in [
            (&params.take_profit, "take_profit", 6),
            (&params.stop_loss, "stop_loss", 7),
        ] {
            let leg = self.encode_oco_leg(
                leg,
                field,
                Ok(TriggerPriceSource::TriggerPriceSourceUnspecified),
                &params.symbol,
                &mut handler,
            );
            let _ = held.note((0, place, 1), leg);
        }
    }

    /// A stop-loss's or take-profit's strategy, in its fields' order: its
    /// trigger price (1), its side (2), its child (3) and its trigger price
    /// source (4), `source` as [`Self::trigger_price_source`] read it.
    fn encode_stop_strategy(
        &self,
        params: &CreateTriggerParams,
        side: Side,
        source: Result<Option<TriggerPriceSource>>,
        held: &mut HeldRule,
    ) -> Result<ConditionalTrigger> {
        let trigger_price_ticks = params
            .trigger_price
            .as_ref()
            .ok_or_else(|| {
                field_refusal(
                    codes::TRIGGER_PRICE_INVALID,
                    "stop/take-profit requires trigger_price",
                )
            })
            .and_then(|price| {
                coded_price_ticks(
                    price,
                    Some(&params.symbol),
                    "trigger_price",
                    false,
                    codes::TRIGGER_PRICE_INVALID,
                )
            })?;
        let mut cond = ConditionalTrigger {
            trigger_price_ticks,
            side: side.into(),
            ..Default::default()
        };
        *cond.child.get_or_insert_default() = self.encode_conditional_child(params, held)?;
        // Field 4, after the trigger price and the child.
        cond.trigger_price_source = Self::strategy_trigger_price_source(source, held)?.into();
        Ok(cond)
    }

    /// A trailing stop's strategy, refused in its fields' order (see
    /// [`Self::check_create_params`]), its trigger price source (8) last.
    fn encode_trailing_strategy(
        &self,
        params: &CreateTriggerParams,
        side: Side,
        source: Result<Option<TriggerPriceSource>>,
        held: &mut HeldRule,
    ) -> Result<TrailingStopTrigger> {
        // A BUY trailing stop carries its maximum price as
        // `limit_price_ticks` and fires a limit IOC child at it; a SELL
        // one has none and fires a market IOC child.
        let mut trailing = TrailingStopTrigger {
            side: side.into(),
            ..Default::default()
        };
        // A refused maximum names its field, under the server's rule
        // for the side.
        // The request's field path, which names no oneof.
        const LIMIT_PATH: &str = "trigger.trailing_stop.limit_price_ticks";
        match (params.side, params.limit_price.as_ref()) {
            (CreateSide::Buy, Some(max_price)) => {
                max_price.compatible_with(Some(&params.symbol))?;
                let ticks = max_price.as_ticks();
                // The wire reads 0 as no maximum price, which a buy
                // requires.
                let message =
                    "a buy trailing_stop limit_price (its maximum price) must be positive";
                if ticks < 0 {
                    return Err(field_refusal(codes::BAD_PRICE, message));
                }
                // 0 is no maximum on the wire: the handler's side rule.
                if ticks == 0 {
                    hold_handler(
                        held,
                        field_rule_refusal(
                            codes::TRIGGER_BUY_REQUIRES_LIMIT,
                            LIMIT_PATH,
                            "buy_required",
                            message,
                        ),
                    );
                }
                trailing.limit_price_ticks = ticks;
            }
            // The side rules are the handler's.
            (CreateSide::Buy, None) => {
                hold_handler(
                    held,
                    field_rule_refusal(
                        codes::TRIGGER_BUY_REQUIRES_LIMIT,
                        LIMIT_PATH,
                        "buy_required",
                        "a buy trailing_stop requires limit_price: the maximum price its child pays",
                    ),
                );
            }
            // Only a trailing stop that buys takes a maximum price; 0 is
            // none on the wire.
            (CreateSide::Sell, Some(max_price)) if max_price.as_ticks() != 0 => {
                hold_handler(
                    held,
                    field_rule_refusal(
                        codes::TRAILING_LIMIT_PRICE_BUY_ONLY,
                        LIMIT_PATH,
                        "sell_unset",
                        "limit_price is only valid for a buy trailing_stop (its maximum price)",
                    ),
                );
            }
            (CreateSide::Sell, _) => {}
        }
        if params.trailing_distance_ticks.is_none() && params.trailing_distance_bps.is_none() {
            return Err(field_refusal(
                codes::TRAILING_DISTANCE_INVALID,
                "trailing_stop requires exactly one of trailing_distance_ticks or trailing_distance_bps",
            ));
        }
        if params.trailing_distance_ticks.is_some() && params.trailing_distance_bps.is_some() {
            return Err(Error::validation(
                "trailing_stop requires exactly one of trailing_distance_ticks or trailing_distance_bps",
            ));
        }
        if params.max_slippage_ticks.is_some() && params.max_slippage_bps.is_some() {
            return Err(field_refusal(
                codes::SLIPPAGE_BOUNDS_CONFLICT,
                "trailing_stop allows at most one of max_slippage_ticks or max_slippage_bps",
            ));
        }
        if let Some(ticks) = params.trailing_distance_ticks {
            if ticks <= 0 {
                return Err(field_refusal(
                    codes::TRAILING_DISTANCE_INVALID,
                    "trailing_distance_ticks must be positive",
                ));
            }
            trailing.trailing_distance =
                Some(trailing_stop_trigger::TrailingDistance::TrailingDistanceTicks(ticks));
        } else if let Some(bps) = params.trailing_distance_bps {
            // A SELL's distance of 100% would put its trigger price at
            // zero, so a SELL takes at most 9999.
            let max = match params.side {
                CreateSide::Sell => MAX_SELL_TRAILING_DISTANCE_BPS,
                CreateSide::Buy => MAX_BPS,
            };
            if !(1..=max).contains(&bps) {
                let message = format!("trailing_distance_bps must be between 1 and {max}");
                // A sell's 10000, which the schema allows, is the handler's,
                // which names the field.
                let refused = if bps == MAX_BPS {
                    field_rule_refusal(
                        codes::TRAILING_DISTANCE_INVALID,
                        "trigger.trailing_stop.trailing_distance_bps",
                        "range",
                        &message,
                    )
                } else {
                    field_refusal(codes::TRAILING_DISTANCE_INVALID, message)
                };
                handler_within_range(held, bps, Err(refused))?;
            }
            trailing.trailing_distance =
                Some(trailing_stop_trigger::TrailingDistance::TrailingDistanceBps(bps));
        } else {
            return Err(field_refusal(
                codes::TRAILING_DISTANCE_INVALID,
                "trailing_stop requires trailing_distance_ticks or trailing_distance_bps",
            ));
        }
        if let Some(price) = params.activation_price.as_ref() {
            trailing.activation_price_ticks = coded_price_ticks(
                price,
                Some(&params.symbol),
                "activation_price",
                false,
                codes::TRIGGER_ACTIVATION_PRICE_INVALID,
            )?;
        }
        // A buy that arms at the activation price must be allowed to
        // pay at least that much.
        if matches!(params.side, CreateSide::Buy)
            && trailing.activation_price_ticks > 0
            && trailing.limit_price_ticks > 0
            && trailing.limit_price_ticks < trailing.activation_price_ticks
        {
            hold_handler(
                held,
                field_rule_refusal(
                    codes::BAD_PRICE,
                    LIMIT_PATH,
                    "buy_at_least_activation",
                    "a buy trailing_stop limit_price (its maximum price) must be at least its activation_price",
                ),
            );
        }
        if let Some(ticks) = params.max_slippage_ticks {
            if ticks <= 0 {
                return Err(field_refusal(
                    codes::SLIPPAGE_TICKS_INVALID,
                    "max_slippage_ticks must be positive",
                ));
            }
            trailing.max_slippage =
                Some(trailing_stop_trigger::MaxSlippage::MaxSlippageTicks(ticks));
        } else if let Some(bps) = params.max_slippage_bps {
            // A cap of 0 or less is no valid bound; above 9999 it is
            // one MAX_SLIPPAGE_INVALID names for a trailing stop.
            let message =
                format!("max_slippage_bps must be between 1 and {MAX_SELLING_SLIPPAGE_BPS}");
            if bps <= 0 {
                return Err(field_refusal(codes::SLIPPAGE_BPS_INVALID, message));
            }
            if bps == MAX_BPS {
                // The one cap the schema allows and the handler refuses, with
                // its words and rule for the side.
                let (side, rule) = match params.side {
                    CreateSide::Sell => ("SELL", "sell_below_10000"),
                    CreateSide::Buy => ("BUY", "buy_below_10000"),
                };
                hold_handler(
                    held,
                    field_rule_refusal(
                        codes::MAX_SLIPPAGE_INVALID,
                        "trigger.trailing_stop.max_slippage_bps",
                        rule,
                        &format!("max_slippage_bps must be below 10000 for a {side} trailing stop"),
                    ),
                );
            } else if bps > MAX_SELLING_SLIPPAGE_BPS {
                handler_within_range(
                    held,
                    bps,
                    Err(field_refusal(codes::MAX_SLIPPAGE_INVALID, message)),
                )?;
            }
            trailing.max_slippage = Some(trailing_stop_trigger::MaxSlippage::MaxSlippageBps(bps));
        }
        // Field 8, the trailing stop's last.
        trailing.trigger_price_source = Self::strategy_trigger_price_source(source, held)?.into();
        Ok(trailing)
    }

    /// Map flat (`order_type`, `time_in_force`, `limit_price`, `post_only`) params
    /// onto a stop-loss / take-profit child execution variant.
    fn encode_conditional_child(
        &self,
        params: &CreateTriggerParams,
        held: &mut HeldRule,
    ) -> Result<ConditionalChildExecution> {
        let execution = match params.order_type {
            CreateOrderType::Market => {
                if params.post_only {
                    return Err(field_refusal(
                        codes::INVALID_ORDER_FLAGS,
                        "post_only is only valid for limit GTC executions",
                    ));
                }
                let max_slippage = match (params.max_slippage_ticks, params.max_slippage_bps) {
                    (Some(_), Some(_)) => {
                        return Err(field_refusal(
                            codes::SLIPPAGE_BOUNDS_CONFLICT,
                            "a market child allows at most one of max_slippage_ticks or max_slippage_bps",
                        ));
                    }
                    (Some(ticks), None) => {
                        if ticks <= 0 {
                            return Err(field_refusal(
                                codes::SLIPPAGE_TICKS_INVALID,
                                "max_slippage_ticks must be positive",
                            ));
                        }
                        Some(trigger_market_ioc::MaxSlippage::MaxSlippageTicks(ticks))
                    }
                    (None, Some(bps)) => {
                        validate_bps("max_slippage_bps", bps, false, codes::SLIPPAGE_BPS_INVALID)?;
                        // A 100% cap would leave a sell no positive price to sell
                        // at: the handler refuses it.
                        if bps == MAX_BPS && matches!(params.side, CreateSide::Sell) {
                            let strategy = match params.trigger_type {
                                CreateTriggerType::TakeProfit => "take_profit",
                                _ => "stop_loss",
                            };
                            hold_handler(
                                held,
                                field_rule_refusal(
                                    codes::MAX_SLIPPAGE_INVALID,
                                    &format!(
                                        "trigger.{strategy}.child.market_ioc.max_slippage_bps"
                                    ),
                                    "sell_below_10000",
                                    "max_slippage_bps of a sell market child must be below 10000",
                                ),
                            );
                        }
                        Some(trigger_market_ioc::MaxSlippage::MaxSlippageBps(bps))
                    }
                    (None, None) => None,
                };
                conditional_child_execution::Execution::MarketIoc(Box::new(TriggerMarketIoc {
                    max_slippage,
                    ..Default::default()
                }))
            }
            CreateOrderType::Limit => {
                if params.max_slippage_ticks.is_some() || params.max_slippage_bps.is_some() {
                    return Err(Error::validation(
                        "max_slippage_ticks and max_slippage_bps are only valid for a market child; a limit child is bounded by its limit_price",
                    ));
                }
                let price = params.limit_price.as_ref().ok_or_else(|| {
                    field_refusal(codes::BAD_PRICE, "limit trigger requires limit_price")
                })?;
                let price_ticks = coded_price_ticks(
                    price,
                    Some(&params.symbol),
                    "limit_price",
                    false,
                    codes::BAD_PRICE,
                )?;
                match params.time_in_force {
                    Some(CreateTimeInForce::Ioc) => {
                        if params.post_only {
                            return Err(field_refusal(
                                codes::INVALID_ORDER_FLAGS,
                                "post_only is only valid for limit GTC executions",
                            ));
                        }
                        conditional_child_execution::Execution::LimitIoc(Box::new(
                            TriggerLimitIoc {
                                price_ticks,
                                ..Default::default()
                            },
                        ))
                    }
                    Some(CreateTimeInForce::Fok) => {
                        if params.post_only {
                            return Err(field_refusal(
                                codes::INVALID_ORDER_FLAGS,
                                "post_only is only valid for limit GTC executions",
                            ));
                        }
                        conditional_child_execution::Execution::LimitFok(Box::new(
                            TriggerLimitFok {
                                price_ticks,
                                ..Default::default()
                            },
                        ))
                    }
                    // gtc or unspecified; validate_create_option_applicability
                    // has already refused gtd
                    _ => conditional_child_execution::Execution::LimitGtc(Box::new(
                        TriggerLimitGtc {
                            price_ticks,
                            post_only: params.post_only,
                            ..Default::default()
                        },
                    )),
                }
            }
        };
        Ok(ConditionalChildExecution {
            execution: Some(execution),
            ..Default::default()
        })
    }

    /// An OCO create. A sub-account of 0 is held after the schema's mistakes
    /// and before the handler's, and before the pair lookup; a schema mistake
    /// with a precise code before one coded `ERROR_CODE_VALIDATION_ERROR`.
    fn encode_create_oco_params(&self, params: &CreateOcoParams) -> Result<CreateOcoRequest> {
        let mut held = HeldRule::precise_first();
        let req = self.check_create_oco_params(params, &mut held);
        held.settle(req)
    }

    fn check_create_oco_params(
        &self,
        params: &CreateOcoParams,
        held: &mut HeldRule,
    ) -> Result<CreateOcoRequest> {
        // A label the schema checks as a defined enum needs no market: it is
        // read now and its refusal held at its field's place, before the
        // sub-account and the pair lookup; with the market known, it is
        // refused at that place among the schema's checks below.
        let stp = params
            .self_trade_prevention_mode
            .as_deref()
            .map(|mode| Self::stp_mode(mode, "oco.self_trade_prevention_mode"))
            .transpose();
        if let Err(err) = &stp {
            held.hold(STP_RANK, err.clone());
        }
        let take_profit_source = oco_leg_source(&params.take_profit, "take_profit");
        let stop_loss_source = oco_leg_source(&params.stop_loss, "stop_loss");
        for (field, source) in [
            ("take_profit", &take_profit_source),
            ("stop_loss", &stop_loss_source),
        ] {
            if let Err(err) = source {
                held.hold(oco_source_rank(field), err.clone());
            }
        }
        let subaccount_id = scope::resolve_write_subaccount(&self.ctx, params.subaccount_id, held)?;
        // Resolve the market once: the ID sent, the quantity scale and the
        // legs' price checks use the catalog's market, not the caller's text.
        // A pair the catalog does not list answers after every mistake of the
        // schema that needs no pair, which the server checks before it.
        let market = match self.ctx.catalogs.require_market(&params.symbol) {
            Ok(market) => market,
            Err(err) => {
                self.pair_free_oco_mistakes(params, held);
                return Err(held.after_lookup(err));
            }
        };
        // Request validation's order: the quantity (field 3), the STP mode
        // (4), the client list ID (5), then the take-profit (6) and the
        // stop-loss (7).
        let qty =
            coded_qty_scaled(&params.qty, &market, codes::TRIGGER_QTY_INVALID).map_err(|err| {
                let gt0 = violation_text::greater_than(0);
                with_rule(
                    err,
                    codes::TRIGGER_QTY_INVALID,
                    "oco.qty_scaled",
                    "int64.gt",
                    &gt0,
                )
            })?;
        // Which way round the legs must be for the side is the server's to
        // refuse.
        let side = match params.side {
            CreateSide::Sell => Side::Sell,
            CreateSide::Buy => Side::Buy,
        };
        let mut oco = OcoIntent {
            symbol_id: market.symbol_id,
            side: side.into(),
            qty_scaled: qty,
            ..Default::default()
        };
        if let Some(mode) = stp? {
            // The contract does not support DECREMENT on an OCO.
            // The handler's check.
            if mode == SelfTradePreventionMode::Decrement {
                hold_handler(
                    held,
                    field_refusal(
                        codes::STP_MODE_NOT_ALLOWED,
                        "self_trade_prevention_mode of an OCO must be expire_taker, expire_maker or expire_both; decrement is not supported on an OCO",
                    ),
                );
            }
            oco.self_trade_prevention_mode = mode.into();
        }
        oco.client_list_id = require_client_list_id(&params.client_list_id, "client_list_id")
            .map_err(|err| {
                use crate::services::correlation_id::{
                    CLIENT_LIST_ID_INVALID, CLIENT_ORDER_ID_MAX_LEN,
                };
                let id = &params.client_list_id;
                let (rule, detail) = if id.is_empty() {
                    ("string.min_len", violation_text::min_len(1))
                } else if id.chars().count() > CLIENT_ORDER_ID_MAX_LEN {
                    (
                        "string.max_len",
                        violation_text::max_len(CLIENT_ORDER_ID_MAX_LEN),
                    )
                } else {
                    (
                        "string.pattern",
                        violation_text::pattern("^[A-Za-z0-9._:/-]+$"),
                    )
                };
                with_rule(
                    err,
                    CLIENT_LIST_ID_INVALID,
                    "oco.client_list_id",
                    rule,
                    &detail,
                )
            })?;
        let take_profit = self.encode_oco_leg(
            &params.take_profit,
            "take_profit",
            take_profit_source,
            &market.symbol,
            held,
        )?;
        let stop_loss = self.encode_oco_leg(
            &params.stop_loss,
            "stop_loss",
            stop_loss_source,
            &market.symbol,
            held,
        )?;
        *oco.take_profit.get_or_insert_default() = take_profit;
        *oco.stop_loss.get_or_insert_default() = stop_loss;
        let mut req = CreateOcoRequest {
            subaccount_id,
            ..Default::default()
        };
        *req.oco.get_or_insert_default() = oco;
        Ok(req)
    }

    /// Map one flat [`OcoLegParams`] onto the leg's trigger price, child
    /// [`RiskExecution`] (a market IOC or a limit GTC order) and `source`,
    /// its trigger price source as [`oco_leg_source`] reads it.
    fn encode_oco_leg(
        &self,
        leg: &OcoLegParams,
        field: &str,
        source: Result<TriggerPriceSource>,
        symbol: &str,
        held: &mut HeldRule,
    ) -> Result<OcoLeg> {
        let trigger_price_ticks = coded_price_ticks(
            &leg.trigger_price,
            Some(symbol),
            &format!("{field} trigger_price"),
            false,
            codes::TRIGGER_PRICE_INVALID,
        )
        .map_err(|err| {
            let path = format!("oco.{field}.trigger_price_ticks");
            let gt0 = violation_text::greater_than(0);
            with_rule(err, codes::TRIGGER_PRICE_INVALID, &path, "int64.gt", &gt0)
        })?;
        let execution = match (leg.order_type, leg.limit_price.as_ref()) {
            (CreateOrderType::Market, None) => risk_execution::Execution::MarketIoc(Box::default()),
            (CreateOrderType::Market, Some(_)) => {
                return Err(Error::validation(format!(
                    "{field} market leg must not set limit_price"
                )));
            }
            (CreateOrderType::Limit, Some(price)) => {
                risk_execution::Execution::LimitGtc(Box::new(RiskLimitGtc {
                    price_ticks: coded_price_ticks(
                        price,
                        Some(symbol),
                        &format!("{field} limit_price"),
                        false,
                        codes::BAD_PRICE,
                    )
                    .map_err(|err| {
                        let path = format!("oco.{field}.child.limit_gtc.price_ticks");
                        let gt0 = violation_text::greater_than(0);
                        with_rule(err, codes::BAD_PRICE, &path, "int64.gt", &gt0)
                    })?,
                    ..Default::default()
                }))
            }
            (CreateOrderType::Limit, None) => {
                // Sent without one, the leg's limit price is 0, which the
                // contract's int64.gt refuses there.
                return Err(violation_text::refusal(
                    codes::BAD_PRICE,
                    format!("oco.{field}.child.limit_gtc.price_ticks"),
                    "int64.gt",
                    format!("{field} limit leg requires limit_price"),
                    violation_text::greater_than(0),
                ));
            }
        };
        // Field 3, after the trigger price and the child. The contract does
        // not support MARK_PRICE on an OCO leg, a defined source the schema
        // allows: the handler refuses it.
        let trigger_price_source = source?;
        if trigger_price_source == TriggerPriceSource::MarkPrice {
            hold_handler(
                held,
                field_refusal(
                    codes::TRIGGER_PRICE_SOURCE_UNSUPPORTED,
                    format!(
                        "{field} trigger_price_source mark is not supported on an OCO: spot markets have no mark price; use last or index"
                    ),
                ),
            );
        }
        let mut out = OcoLeg {
            trigger_price_ticks,
            trigger_price_source: trigger_price_source.into(),
            ..Default::default()
        };
        *out.child.get_or_insert_default() = RiskExecution {
            execution: Some(execution),
            ..Default::default()
        };
        Ok(out)
    }

    /// A batch cancel of triggers. A mistake a specific code names is
    /// refused first; then one only a validation rule names, in the order
    /// request validation names them: `request_id`, then the `trigger_ids`
    /// list (empty or repeated), then each ID.
    fn encode_batch_cancel(
        &self,
        trigger_ids: &[String],
        subaccount_id: SubAccountScope,
        request_id: Option<String>,
    ) -> Result<BatchCancelTriggersRequest> {
        let mut held = HeldRule::precise_first();
        let req = self.check_batch_cancel(trigger_ids, subaccount_id, request_id, &mut held);
        held.settle(req)
    }

    fn check_batch_cancel(
        &self,
        trigger_ids: &[String],
        subaccount_id: SubAccountScope,
        request_id: Option<String>,
        held: &mut HeldRule,
    ) -> Result<BatchCancelTriggersRequest> {
        if trigger_ids.is_empty() {
            held.hold(
                (1, 0, 0),
                violation_text::rule_refusal(
                    "trigger_ids",
                    "repeated.min_items",
                    "batch_cancel requires at least one trigger_id",
                    violation_text::min_items(1),
                ),
            );
        }
        if trigger_ids.len() > MAX_BATCH_CANCEL_TRIGGERS {
            return Err(field_refusal(
                codes::BATCH_TOO_LARGE,
                format!(
                    "batch_cancel accepts at most {MAX_BATCH_CANCEL_TRIGGERS} trigger_ids; received {}",
                    trigger_ids.len()
                ),
            ));
        }
        let mut ids = Vec::with_capacity(trigger_ids.len());
        for (index, raw) in trigger_ids.iter().enumerate() {
            let id = held
                .note(
                    (2, index, 0),
                    write_trigger_id(
                        f::batch_cancel_triggers_request::TRIGGER_IDS,
                        raw,
                        "trigger_id",
                        &format!("trigger_ids[{index}]"),
                    ),
                )?
                .unwrap_or_default();
            if ids.contains(&id) {
                held.hold(
                    (1, 0, 1),
                    violation_text::rule_refusal(
                        "trigger_ids",
                        "repeated.unique",
                        format!("duplicate trigger_id {raw:?} in batch_cancel"),
                        violation_text::UNIQUE_ITEMS,
                    ),
                );
            }
            ids.push(id);
        }
        let request_id = held
            .note(
                (0, 0, 0),
                super::orders::OrdersService::coalesce_request_id(
                    request_id,
                    "batch-cancel-triggers",
                ),
            )?
            .unwrap_or_default();
        // "An explicit zero is rejected with ERROR_CODE_INVALID_ARGUMENT": by
        // the handler, after request validation.
        let subaccount_id = match (
            subaccount_id,
            scope::resolve_subaccount(&self.ctx, subaccount_id),
        ) {
            (_, Ok(id)) => id,
            (SubAccountScope::Id(0), Err(Error::Validation(message))) => {
                hold_handler(held, field_refusal(codes::INVALID_ARGUMENT, message));
                None
            }
            (_, Err(err)) => return Err(err),
        };
        Ok(BatchCancelTriggersRequest {
            subaccount_id,
            request_id,
            trigger_ids: ids,
            ..Default::default()
        })
    }

    fn encode_cancel_all(&self, opts: CancelAllTriggersOpts) -> Result<CancelAllTriggersRequest> {
        const OP: &str = "triggers.cancel_all";
        check_cancel_all_symbols(&opts)?;
        let mut trigger_types = Vec::with_capacity(opts.trigger_types.len());
        for trigger_type in &opts.trigger_types {
            let trigger_type = trigger_type_to_proto(*trigger_type);
            if !trigger_types.contains(&trigger_type) {
                trigger_types.push(trigger_type);
            }
        }
        let symbol_ids = self.ctx.catalogs.resolve_cancel_all_symbol_ids(
            opts.symbol.as_deref(),
            Some(opts.symbols.as_slice()),
            Some(opts.symbol_ids.as_slice()),
            OP,
        )?;
        // A caller's request ID is sent exactly as given, or refused: never
        // trimmed or replaced, so a retry replays the same key.
        let request_id = match opts.request_id {
            Some(id) => super::correlation_id::exact_write_request_id(&id)?,
            None => super::orders::OrdersService::coalesce_request_id(None, "cancel-all-triggers")?,
        };
        // The contract's `repeated.max_items` rule on `trigger_types`, field
        // 6, after `request_id`, field 5: each type is sent once.
        if trigger_types.len() > MAX_CANCEL_ALL_TRIGGER_TYPES {
            return Err(violation_text::rule_refusal(
                "trigger_types",
                "repeated.max_items",
                format!(
                    "{OP} accepts at most {MAX_CANCEL_ALL_TRIGGER_TYPES} trigger_types; received {}",
                    trigger_types.len()
                ),
                violation_text::max_items(MAX_CANCEL_ALL_TRIGGER_TYPES),
            ));
        }
        let mut req = CancelAllTriggersRequest {
            symbol_ids,
            dry_run: opts.dry_run,
            request_id,
            // The handler's check, after the request's own fields.
            subaccount_id: scope::resolve_subaccount(&self.ctx, opts.subaccount_id)?,
            trigger_types: trigger_types.into_iter().map(Into::into).collect(),
            ..Default::default()
        };
        if let Some(side) = opts.side {
            req.side = match side {
                CreateSide::Buy => Side::Buy,
                CreateSide::Sell => Side::Sell,
            }
            .into();
        }
        Ok(req)
    }

    /// A trigger modify, refused for its first mistake in the server's order:
    /// request validation's fields, a precise code before
    /// `ERROR_CODE_VALIDATION_ERROR` ([`HeldRule::precise_first`]), then the
    /// sub-account, then the handler's checks (the pair lookup, a patch with
    /// nothing to change).
    fn encode_modify_params(&self, params: &ModifyTriggerParams) -> Result<ModifyTriggerRequest> {
        let mut held = HeldRule::precise_first();
        let req = self.check_modify_params(params, &mut held);
        held.settle(req)
    }

    fn check_modify_params(
        &self,
        params: &ModifyTriggerParams,
        held: &mut HeldRule,
    ) -> Result<ModifyTriggerRequest> {
        if params.trigger_price.is_none()
            && params.activation_price.is_none()
            && params.trailing_distance_ticks.is_none()
            && params.trailing_distance_bps.is_none()
            && params.max_slippage_ticks.is_none()
            && params.max_slippage_bps.is_none()
        {
            // The handler's check, after request validation and the
            // sub-account.
            hold_handler(
                held,
                field_rule_refusal(
                    codes::TRIGGER_PATCH_EMPTY,
                    "",
                    "patch_empty",
                    "modify requires at least one of trigger_price, trailing_distance_ticks, trailing_distance_bps, activation_price, max_slippage_ticks, or max_slippage_bps",
                ),
            );
        }
        // Request validation's order: each field in declaration order.
        let trigger_id = held
            .note(
                (0, 0, 1),
                write_trigger_id(
                    f::modify_trigger_request::TRIGGER_ID,
                    &params.trigger_id,
                    "trigger_id",
                    "trigger_id",
                ),
            )?
            .unwrap_or_default();
        let subaccount_id = scope::resolve_write_subaccount(&self.ctx, params.subaccount_id, held)?;
        // The pair is looked up after the sub-account: a name the catalog
        // does not list is held there, and a lookup that cannot tell answers
        // the first mistake held.
        let lookup = self
            .ctx
            .catalogs
            .optional_order_symbol_id(params.symbol.as_deref(), params.symbol_id);
        let symbol_id = match held.note_in(Stage::Handler, (0, 0, 0), lookup) {
            Ok(symbol_id) => symbol_id.unwrap_or_default(),
            Err(err) => return Err(held.after_lookup(err)),
        };
        let mut req = ModifyTriggerRequest {
            trigger_id,
            subaccount_id,
            symbol_id,
            ..Default::default()
        };
        // Zero targets the trigger's own market, which is not known here; a
        // known market refuses a price bound to another one.
        let market = self.ctx.catalogs.symbol_for_symbol_id(req.symbol_id);
        // A market that can't be named can't be checked against a bound
        // price, so the price is refused rather than sent unchecked.
        let bound = [&params.trigger_price, &params.activation_price]
            .into_iter()
            .flatten()
            .find_map(|price| price.symbol());
        if let (Some(bound), None, true) = (bound, market.as_ref(), req.symbol_id != 0) {
            return Err(Error::validation(format!(
                "triggers.modify cannot check a price bound to {bound} against symbol_id {}: the market is not in the catalogs; hydrate catalogs or pass an unbound price",
                req.symbol_id
            )));
        }
        if let Some(price) = params.trigger_price.as_ref() {
            let ticks = coded_price_ticks(
                price,
                market.as_deref(),
                "trigger_price",
                false,
                codes::TRIGGER_PRICE_INVALID,
            )
            .map_err(|err| {
                let gt0 = violation_text::greater_than(0);
                with_rule(
                    err,
                    codes::TRIGGER_PRICE_INVALID,
                    "trigger_price_ticks",
                    "int64.gt",
                    &gt0,
                )
            });
            req.trigger_price_ticks = held.note((0, 0, 10), ticks)?;
        }
        if let Some(price) = params.activation_price.as_ref() {
            let ticks = coded_price_ticks(
                price,
                market.as_deref(),
                "activation_price",
                true,
                codes::TRIGGER_ACTIVATION_PRICE_INVALID,
            );
            req.activation_price_ticks = held.note((0, 0, 14), ticks)?;
        }
        if params.trailing_distance_ticks.is_some() && params.trailing_distance_bps.is_some() {
            return Err(Error::validation(
                "modify allows at most one trailing distance representation",
            ));
        }
        // Off the wire, a cap in both forms ranks where the cap does.
        if params.max_slippage_ticks.is_some() && params.max_slippage_bps.is_some() {
            held.hold(
                (0, 0, 15),
                field_refusal(
                    codes::SLIPPAGE_BOUNDS_CONFLICT,
                    "modify allows at most one max slippage representation",
                ),
            );
        }
        if let Some(ticks) = params.trailing_distance_ticks {
            if ticks <= 0 {
                held.hold(
                    (0, 0, 12),
                    violation_text::refusal(
                        codes::TRAILING_DISTANCE_INVALID,
                        "trailing_distance_ticks",
                        "int64.gt",
                        "trailing_distance_ticks must be positive",
                        violation_text::greater_than(0),
                    ),
                );
            }
            req.trailing_distance =
                Some(modify_trigger_request::TrailingDistance::TrailingDistanceTicks(ticks));
        } else if let Some(bps) = params.trailing_distance_bps {
            let valid = validate_bps(
                "trailing_distance_bps",
                bps,
                false,
                codes::TRAILING_DISTANCE_INVALID,
            )
            .map_err(|err| {
                with_rule(
                    err,
                    codes::TRAILING_DISTANCE_INVALID,
                    "trailing_distance_bps",
                    "int32.gte_lte",
                    "must be greater than or equal to 1 and less than or equal to 10000",
                )
            });
            held.note((0, 0, 12), valid)?;
            req.trailing_distance =
                Some(modify_trigger_request::TrailingDistance::TrailingDistanceBps(bps));
        }
        if let Some(ticks) = params.max_slippage_ticks {
            if ticks < 0 {
                held.hold(
                    (0, 0, 15),
                    violation_text::refusal(
                        codes::SLIPPAGE_TICKS_INVALID,
                        "max_slippage_ticks",
                        "int64.gte",
                        "max_slippage_ticks must be non-negative",
                        AT_LEAST_ZERO,
                    ),
                );
            }
            req.max_slippage = Some(modify_trigger_request::MaxSlippage::MaxSlippageTicks(ticks));
        } else if let Some(bps) = params.max_slippage_bps {
            // Any value from 0, as the contract takes it; 0 clears. The patch
            // names no side or type, so the server decides from 10000: a buy
            // stop-loss or take-profit market child takes 10000, a trailing
            // stop or a sell one answers MAX_SLIPPAGE_INVALID for it, and
            // above 10000 a trailing stop answers MAX_SLIPPAGE_INVALID and a
            // stop-loss or take-profit SLIPPAGE_BPS_INVALID.
            if bps < 0 {
                held.hold(
                    (0, 0, 15),
                    violation_text::refusal(
                        codes::SLIPPAGE_BPS_INVALID,
                        "max_slippage_bps",
                        "int32.gte",
                        "max_slippage_bps must be non-negative",
                        AT_LEAST_ZERO,
                    ),
                );
            }
            req.max_slippage = Some(modify_trigger_request::MaxSlippage::MaxSlippageBps(bps));
        }
        Ok(req)
    }

    fn fee_asset(asset: FeeAsset, side: CreateSide) -> Result<ProtoFeeAsset> {
        match (asset, side) {
            (FeeAsset::Quote, _) => Ok(ProtoFeeAsset::Quote),
            (FeeAsset::Base, CreateSide::Buy) => Ok(ProtoFeeAsset::Base),
            (FeeAsset::Base, CreateSide::Sell) => Err(field_rule_refusal(
                codes::FEE_ASSET_NOT_ALLOWED,
                "trigger.fee_asset",
                "sell_quote_only",
                "fee_asset=base is only valid for BUY triggers",
            )),
        }
    }

    /// Same labels as trigger reads; empty sends nothing (last trade price).
    /// A label the contract's enum does not define is refused; `mark`, which
    /// it defines, is read here and refused where the handler would refuse
    /// it ([`Self::strategy_trigger_price_source`]).
    fn trigger_price_source(label: &str) -> Result<TriggerPriceSource> {
        match label.trim().to_ascii_lowercase().as_str() {
            "" => Ok(TriggerPriceSource::TriggerPriceSourceUnspecified),
            "last" => Ok(TriggerPriceSource::LastPrice),
            "index" => Ok(TriggerPriceSource::IndexPrice),
            "mark" => Ok(TriggerPriceSource::MarkPrice),
            _ => Err(field_refusal(
                codes::TRIGGER_PRICE_SOURCE_UNSUPPORTED,
                "trigger_price_source must be last or index",
            )),
        }
    }

    /// A stop's, take-profit's or trailing stop's trigger price source, read
    /// by [`Self::trigger_price_source`]: its label's refusal answers here,
    /// at the field; `mark`, which the schema allows, is held as the
    /// handler's refusal ([`mark_source_refusal`]).
    fn strategy_trigger_price_source(
        source: Result<Option<TriggerPriceSource>>,
        held: &mut HeldRule,
    ) -> Result<TriggerPriceSource> {
        let source = source?.unwrap_or(TriggerPriceSource::TriggerPriceSourceUnspecified);
        if source == TriggerPriceSource::MarkPrice {
            hold_handler(held, mark_source_refusal());
        }
        Ok(source)
    }

    /// A trigger create's self-trade prevention mode label, as order reads
    /// spell it, in any case.
    /// A refused label names `path`, the request's field.
    fn stp_mode(label: &str, path: &str) -> Result<SelfTradePreventionMode> {
        match label.to_ascii_lowercase().as_str() {
            "expire_taker" => Ok(SelfTradePreventionMode::ExpireTaker),
            "expire_maker" => Ok(SelfTradePreventionMode::ExpireMaker),
            "expire_both" => Ok(SelfTradePreventionMode::ExpireBoth),
            "decrement" => Ok(SelfTradePreventionMode::Decrement),
            // Request validation's enum rule, with its text.
            _ => Err(violation_text::refusal(
                codes::INVALID_STP_MODE,
                path,
                "enum.defined_only",
                "self_trade_prevention_mode must be expire_taker, expire_maker, expire_both, or decrement",
                violation_text::DEFINED_ONLY,
            )),
        }
    }

    /// Create a trigger. Prices/qty must be `Price` / `Quantity` wrappers.
    ///
    /// A stop-loss or take-profit with a market child whose protection price at
    /// its trigger price is not a positive price, such as a sell whose
    /// `max_slippage_ticks` is at or above its trigger price, is refused at
    /// creation with `ERROR_CODE_MAX_SLIPPAGE_INVALID`, for a sell as for a
    /// buy; it is never accepted only to fail when it fires. A market child
    /// with no slippage cap of its own is protected by its pair's default for
    /// its side (`defaultMarketSlippageBpsBuy` or
    /// `defaultMarketSlippageBpsSell` of the pair in
    /// [`crate::services::MarketDataService::get_spot_config`]).
    pub async fn create(&self, params: CreateTriggerParams) -> Result<TriggerMutationResult> {
        self.ctx.wait_for_catalogs().await?;
        let req = self.encode_create_params(&params)?;
        let client = self.client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/CreateTrigger",
            req,
            |req, opts| client.create_trigger_with_options(req, opts),
        )
        .await?
        .into_owned();
        trigger_mutation_from_create(&resp)
    }

    /// An unset `subaccount_id` takes the configured default sub-account, as
    /// the typed helpers do; a sub-account set on `req` is sent unchanged.
    /// A trigger that has already ended is refused as for [`Self::cancel_by_id`].
    pub async fn cancel(&self, mut req: CancelTriggerRequest) -> Result<TriggerMutationResult> {
        req.subaccount_id = scope::optional_subaccount(&self.ctx, req.subaccount_id)?;
        self.cancel_scoped(req).await
    }

    /// Sends `req` with its sub-account as given: the typed helpers resolve
    /// it from a [`SubAccountScope`] first, so [`SubAccountScope::Main`] stays the main
    /// account.
    async fn cancel_scoped(&self, req: CancelTriggerRequest) -> Result<TriggerMutationResult> {
        let client = self.client_for(&req);
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/CancelTrigger",
            req,
            |req, opts| client.cancel_trigger_with_options(req, opts),
        )
        .await?
        .into_owned();
        trigger_mutation_from_cancel(&resp)
    }

    /// Cancel a trigger using the public string ID returned by create and list calls.
    ///
    /// A trigger that has already ended (completed, canceled or failed) is
    /// refused with `ERROR_CODE_TRIGGER_STATUS_INVALID` (HTTP 400) for at
    /// least 90 seconds after it ended, a repeat of a cancel that succeeded
    /// included ([`Error::is_trigger_already_ended`] is true); after that it
    /// may be refused with `ERROR_CODE_TRIGGER_NOT_FOUND`. Both mean "already
    /// ended, nothing to do" for a trigger you know you created; read it with
    /// [`Self::get_by_id`] for how it ended. `TRIGGER_NOT_FOUND` also names an
    /// ID that is none of the account's triggers.
    pub async fn cancel_by_id(
        &self,
        trigger_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<TriggerMutationResult> {
        self.cancel_by_id_as(trigger_id, subaccount_id, false).await
    }

    /// What [`Self::cancel_by_id`] would do now, without changing anything:
    /// the same cancel sent as a dry run (`dry_run`). The returned
    /// [`DryRunResult`] says whether a submit would be admitted (a refusal it
    /// would get is in `rejection`, with the same code), the trigger and the
    /// orders it would end (up to 100, a ladder's levels) and what it would
    /// release. Nothing is canceled or released. It is charged to the account's trading read budget, not its order budget,
    /// and needs only the key's spot read permission. Only a failure of the
    /// dry run itself is an error.
    /// To dry run a [`CancelTriggerRequest`] as built, set its `dry_run` and
    /// send it with [`Self::cancel`].
    pub async fn preview_cancel_by_id(
        &self,
        trigger_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<DryRunResult> {
        let result = self
            .cancel_by_id_as(trigger_id, subaccount_id, true)
            .await?;
        require_dry_run("CancelTrigger", result.dry_run_result)
    }

    async fn cancel_by_id_as(
        &self,
        trigger_id: &str,
        subaccount_id: SubAccountScope,
        dry_run: bool,
    ) -> Result<TriggerMutationResult> {
        self.cancel_scoped(CancelTriggerRequest {
            trigger_id: write_trigger_id(
                f::cancel_trigger_request::TRIGGER_ID,
                trigger_id,
                "trigger_id",
                "trigger_id",
            )?,
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            dry_run,
            ..Default::default()
        })
        .await
    }

    /// Create an OCO: a take-profit and a stop-loss over a quantity the
    /// account already holds, where the first leg to trade cancels the other
    /// once the whole quantity has traded (see [`CreateOcoParams`]). Prices
    /// and quantity must be `Price` / `Quantity` wrappers.
    ///
    /// Reuse `client_list_id` to retry: the identical params with the same ID
    /// return the same OCO. A create sent but not confirmed in time fails
    /// with `TRIGGER_CREATE_OUTCOME_UNKNOWN`
    /// ([`Error::mutation_outcome_unknown`] is true): the OCO may exist, so
    /// list the triggers with its `client_list_id`
    /// ([`ListTriggersOpts::client_list_id`]) before retrying. An OCO whose
    /// trigger price the last price has already reached is rejected on both
    /// legs after the create answers; read the legs for their status.
    pub async fn create_oco(&self, params: CreateOcoParams) -> Result<CreateOcoResult> {
        self.ctx.wait_for_catalogs().await?;
        let req = self.encode_create_oco_params(&params)?;
        let client = self.client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/CreateOco",
            req,
            |req, opts| client.create_oco_with_options(req, opts),
        )
        .await?
        .into_owned();
        create_oco_from_proto(&resp)
    }

    /// An unset `subaccount_id` takes the configured default sub-account, as
    /// the typed helpers do; a sub-account set on `req` is sent unchanged.
    pub async fn cancel_oco(&self, mut req: CancelOcoRequest) -> Result<CancelOcoResult> {
        req.subaccount_id = scope::optional_subaccount(&self.ctx, req.subaccount_id)?;
        self.cancel_oco_scoped(req).await
    }

    /// Sends `req` with its sub-account as given: the typed helpers resolve
    /// it from a [`SubAccountScope`] first, so [`SubAccountScope::Main`] stays the main
    /// account.
    async fn cancel_oco_scoped(&self, req: CancelOcoRequest) -> Result<CancelOcoResult> {
        let client = self.client_for(&req);
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/CancelOco",
            req,
            |req, opts| client.cancel_oco_with_options(req, opts),
        )
        .await?
        .into_owned();
        cancel_oco_from_proto(&resp)
    }

    /// Cancel both legs of an OCO using the public `order_list_id` returned by
    /// [`Self::create_oco`]. An ID that is not an OCO of the account, such as
    /// a leg's trigger ID, is refused with `TRIGGER_NOT_FOUND` and nothing is
    /// canceled; cancel a single leg with [`Self::cancel_by_id`], which
    /// cancels both.
    pub async fn cancel_oco_by_id(
        &self,
        order_list_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<CancelOcoResult> {
        self.cancel_oco_by_id_as(order_list_id, subaccount_id, false)
            .await
    }

    /// What [`Self::cancel_oco_by_id`] would do now, without changing
    /// anything: the same cancel sent as a dry run (`dry_run`). The returned
    /// [`DryRunResult`] says whether a submit would be admitted (a refusal it
    /// would get is in `rejection`, with the same code), the legs and orders
    /// it would end and what it would release. Nothing is canceled or
    /// released. It is charged to the account's trading read budget, not its order budget,
    /// and needs only the key's spot read permission. Only a failure of the
    /// dry run itself is an error.
    pub async fn preview_cancel_oco_by_id(
        &self,
        order_list_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<DryRunResult> {
        let result = self
            .cancel_oco_by_id_as(order_list_id, subaccount_id, true)
            .await?;
        require_dry_run("CancelOco", result.dry_run_result)
    }

    async fn cancel_oco_by_id_as(
        &self,
        order_list_id: &str,
        subaccount_id: SubAccountScope,
        dry_run: bool,
    ) -> Result<CancelOcoResult> {
        let order_list_id = write_trigger_id(
            f::cancel_oco_request::ORDER_LIST_ID,
            order_list_id,
            "order_list_id",
            "order_list_id",
        )?;
        self.cancel_oco_scoped(CancelOcoRequest {
            order_list_id,
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            dry_run,
            ..Default::default()
        })
        .await
    }

    /// Batch-cancel up to 50 distinct triggers by their public IDs. Each is
    /// canceled as [`Self::cancel_by_id`] cancels it and answered on its own,
    /// in request order; one rejection does not stop the others.
    ///
    /// A `request_id` is generated when omitted. Provide a stable non-empty
    /// value when retrying the same logical batch: within 90 seconds of the
    /// first attempt, the same `request_id` with the same trigger IDs returns
    /// the original results and cancels nothing again, so a timed-out batch
    /// may be sent again unchanged; after that a repeat is a new request.
    /// Omitting it on retry mints a new id. The same `request_id`
    /// with other trigger IDs rejects every item with
    /// `ERROR_CODE_CONFLICT_IDEMPOTENCY_KEY_REUSE`.
    pub async fn batch_cancel(
        &self,
        trigger_ids: Vec<String>,
        subaccount_id: SubAccountScope,
        request_id: Option<String>,
    ) -> Result<BatchCancelTriggersResult> {
        let req = self.encode_batch_cancel(&trigger_ids, subaccount_id, request_id)?;
        let item_count = req.trigger_ids.len();
        let client = self.client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/BatchCancelTriggers",
            req,
            |req, opts| client.batch_cancel_triggers_with_options(req, opts),
        )
        .await?
        .into_owned();
        require_result_count("BatchCancelTriggers", resp.results.len(), item_count)?;
        batch_cancel_triggers_from_proto(&resp)
    }

    /// Cancel, in one request, every trigger of the account that matches
    /// the filters of `opts` (markets, side, trigger types), and no order.
    ///
    /// What it cancels is fixed when its `request_id` is first accepted:
    /// triggers created later keep running. Each matching trigger ends
    /// canceled with cancel reason `cancel_all` and releases its reserved
    /// funds, and none places an order after the answer. A TWAP's or POV's
    /// working slice, a ladder's open levels and an attached leg's working exit are
    /// canceled with their trigger; an order a stop already placed stays
    /// open. With [`CancelAllTriggersOpts::dry_run`] it only counts them. The
    /// answer lists no trigger IDs: read the triggers again afterwards.
    ///
    /// Generate [`CancelAllTriggersOpts::request_id`] once per user action
    /// and keep it: a retry needs the same key and filters. Within two
    /// minutes such a retry returns the original count and cancels nothing
    /// again; after an ambiguous failure, including
    /// `ERROR_CODE_ORDER_CANCEL_OUTCOME_UNKNOWN`, retry with it. When it is
    /// omitted a key is generated, but the result does not return it, so
    /// that request cannot be retried safely: supply your own whenever a
    /// retry may follow. Request IDs are a separate key space from
    /// [`crate::services::OrdersService::cancel_all_with`]. Every request
    /// costs 10 units of the cancel rate limit, a dry run and a retry
    /// included.
    ///
    /// While it ends an order's attached legs, a modify of that order that
    /// adds or changes an attached take-profit, stop-loss or trailing leg is
    /// refused with the retryable `ERROR_CODE_ORDER_MODIFY_IN_PROGRESS`.
    ///
    /// Refused before sending: a blank `symbol` or `symbols` entry (leave
    /// them unset to match every market), more than one of `symbol`,
    /// `symbols` and `symbol_ids`, an unknown symbol, a zero symbol ID, more
    /// than 100 markets, and an invalid `request_id`.
    pub async fn cancel_all(&self, opts: CancelAllTriggersOpts) -> Result<CancelAllTriggersResult> {
        check_cancel_all_symbols(&opts)?;
        if opts.symbol.is_some() || !opts.symbols.is_empty() {
            self.ctx.wait_for_catalogs().await?;
        }
        let req = self.encode_cancel_all(opts)?;
        let client = self.client_for(&req);
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/CancelAllTriggers",
            req,
            |req, opts| client.cancel_all_triggers_with_options(req, opts),
        )
        .await?
        .into_owned();
        cancel_all_triggers_from_proto(&resp)
    }

    /// An unset `subaccount_id` takes the configured default sub-account, as
    /// the typed helpers do; a sub-account set on `req` is sent unchanged.
    /// A trigger that has already ended is refused as for [`Self::pause_by_id`].
    pub async fn pause(&self, mut req: PauseTriggerRequest) -> Result<TriggerMutationResult> {
        req.subaccount_id = scope::optional_subaccount(&self.ctx, req.subaccount_id)?;
        self.pause_scoped(req).await
    }

    /// Sends `req` with its sub-account as given: the typed helpers resolve
    /// it from a [`SubAccountScope`] first, so [`SubAccountScope::Main`] stays the main
    /// account.
    async fn pause_scoped(&self, req: PauseTriggerRequest) -> Result<TriggerMutationResult> {
        let client = self.client_for(&req);
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/PauseTrigger",
            req,
            |req, opts| client.pause_trigger_with_options(req, opts),
        )
        .await?
        .into_owned();
        trigger_mutation_from_pause(&resp)
    }

    /// Pause a trigger using the public string ID returned by create and list calls.
    ///
    /// A trigger that has already ended (completed, canceled or failed) is
    /// refused with `ERROR_CODE_TRIGGER_STATUS_INVALID` (HTTP 400) for at
    /// least 90 seconds after it ended, a repeat of a cancel that succeeded
    /// included ([`Error::is_trigger_already_ended`] is true); after that it
    /// may be refused with `ERROR_CODE_TRIGGER_NOT_FOUND`. Both mean "already
    /// ended, nothing to do" for a trigger you know you created; read it with
    /// [`Self::get_by_id`] for how it ended. `TRIGGER_NOT_FOUND` also names an
    /// ID that is none of the account's triggers.
    pub async fn pause_by_id(
        &self,
        trigger_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<TriggerMutationResult> {
        self.pause_by_id_as(trigger_id, subaccount_id, false).await
    }

    /// What [`Self::pause_by_id`] would do now, without changing anything:
    /// the same pause sent as a dry run (`dry_run`). The returned
    /// [`DryRunResult`] says whether a submit would be admitted (a refusal it
    /// would get is in `rejection`, with the same code) and the triggers it
    /// would pause. Nothing is paused. It is charged to the account's trading read budget, not its order budget,
    /// and needs only the key's spot read permission. Only a failure of the
    /// dry run itself is an error.
    /// To dry run a [`PauseTriggerRequest`] as built, set its `dry_run` and
    /// send it with [`Self::pause`].
    pub async fn preview_pause_by_id(
        &self,
        trigger_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<DryRunResult> {
        let result = self.pause_by_id_as(trigger_id, subaccount_id, true).await?;
        require_dry_run("PauseTrigger", result.dry_run_result)
    }

    async fn pause_by_id_as(
        &self,
        trigger_id: &str,
        subaccount_id: SubAccountScope,
        dry_run: bool,
    ) -> Result<TriggerMutationResult> {
        self.pause_scoped(PauseTriggerRequest {
            trigger_id: write_trigger_id(
                f::pause_trigger_request::TRIGGER_ID,
                trigger_id,
                "trigger_id",
                "trigger_id",
            )?,
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            dry_run,
            ..Default::default()
        })
        .await
    }

    /// An unset `subaccount_id` takes the configured default sub-account, as
    /// the typed helpers do; a sub-account set on `req` is sent unchanged.
    /// A trigger that has already ended is refused as for [`Self::resume_by_id`].
    pub async fn resume(&self, mut req: ResumeTriggerRequest) -> Result<TriggerMutationResult> {
        req.subaccount_id = scope::optional_subaccount(&self.ctx, req.subaccount_id)?;
        self.resume_scoped(req).await
    }

    /// Sends `req` with its sub-account as given: the typed helpers resolve
    /// it from a [`SubAccountScope`] first, so [`SubAccountScope::Main`] stays the main
    /// account.
    async fn resume_scoped(&self, req: ResumeTriggerRequest) -> Result<TriggerMutationResult> {
        let client = self.client_for(&req);
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/ResumeTrigger",
            req,
            |req, opts| client.resume_trigger_with_options(req, opts),
        )
        .await?
        .into_owned();
        trigger_mutation_from_resume(&resp)
    }

    /// Resume a trigger using the public string ID returned by create and list calls.
    ///
    /// A trigger that has already ended (completed, canceled or failed) is
    /// refused with `ERROR_CODE_TRIGGER_STATUS_INVALID` (HTTP 400) for at
    /// least 90 seconds after it ended, a repeat of a cancel that succeeded
    /// included ([`Error::is_trigger_already_ended`] is true); after that it
    /// may be refused with `ERROR_CODE_TRIGGER_NOT_FOUND`. Both mean "already
    /// ended, nothing to do" for a trigger you know you created; read it with
    /// [`Self::get_by_id`] for how it ended. `TRIGGER_NOT_FOUND` also names an
    /// ID that is none of the account's triggers.
    ///
    /// Read the status a resume leaves from the result rather than assume
    /// `armed`: a standalone stop-loss or take-profit resumes `armed`; a
    /// trailing stop `armed`, or `created` while its activation price has not
    /// activated it; an attached leg `running` once its parent order has a
    /// settled fill, else `created`; an OCO leg `running`. A TWAP, ladder or
    /// POV cannot be paused or resumed.
    ///
    /// The trigger is checked at once: when the latest price has already
    /// passed its trigger price, it places its order immediately. A
    /// standalone stop-loss, take-profit or trailing stop is refused on a
    /// market that would refuse creating it now, with the code a create gets
    /// there, such as `ERROR_CODE_MARKET_HALTED`, and stays paused. When the
    /// answer to a resume is lost and it is sent again,
    /// `ERROR_CODE_TRIGGER_STATUS_INVALID` can mean the trigger has already
    /// placed its order: read the trigger before acting on it.
    ///
    /// The trigger's own market is used: an API key limited to some markets
    /// is judged on that pair, and is refused `ERROR_CODE_API_KEY_MARKET_DENY`
    /// when it is outside the key's markets.
    pub async fn resume_by_id(
        &self,
        trigger_id: &str,
        symbol: Option<&str>,
        subaccount_id: SubAccountScope,
    ) -> Result<TriggerMutationResult> {
        self.resume_with(ResumeTriggerParams {
            trigger_id: trigger_id.to_owned(),
            symbol: symbol.map(str::to_owned),
            symbol_id: None,
            subaccount_id,
        })
        .await
    }

    /// Resume a trigger. `symbol` / `symbol_id` are optional: leave both out
    /// to target the trigger's own market. An API key restricted to some
    /// markets must name the market.
    /// A trigger that has already ended is refused as for
    /// [`Self::resume_by_id`].
    pub async fn resume_with(&self, params: ResumeTriggerParams) -> Result<TriggerMutationResult> {
        self.send_resume_with(params, false).await
    }

    /// What [`Self::resume_with`] with `params` would do now, without
    /// changing anything: the same resume sent as a dry run (`dry_run`). The
    /// returned [`DryRunResult`] says whether a submit would be admitted (a
    /// refusal it would get is in `rejection`, with the same code) and the
    /// triggers it would resume. Nothing is resumed. It is charged to the account's trading read budget, not its order budget,
    /// and needs only the key's spot read permission. Only a failure of the
    /// dry run itself is an error.
    /// To dry run a [`ResumeTriggerRequest`] as built, set its `dry_run` and
    /// send it with [`Self::resume`].
    pub async fn preview_resume_with(&self, params: ResumeTriggerParams) -> Result<DryRunResult> {
        let result = self.send_resume_with(params, true).await?;
        require_dry_run("ResumeTrigger", result.dry_run_result)
    }

    async fn send_resume_with(
        &self,
        params: ResumeTriggerParams,
        dry_run: bool,
    ) -> Result<TriggerMutationResult> {
        // A blank symbol is refused before any wait, as for every market filter.
        crate::catalogs::Manager::check_optional_symbol(params.symbol.as_deref())?;
        if params.symbol.is_some() {
            self.ctx.wait_for_catalogs().await?;
        }
        // The trigger ID, the request's first field, answers before the
        // market, its third.
        let mut held = HeldRule::default();
        let req = (|| {
            let trigger_id = held
                .note(
                    (0, 0, 0),
                    write_trigger_id(
                        f::resume_trigger_request::TRIGGER_ID,
                        &params.trigger_id,
                        "trigger_id",
                        "trigger_id",
                    ),
                )?
                .unwrap_or_default();
            Ok(ResumeTriggerRequest {
                trigger_id,
                // The market is the request's third field.
                symbol_id: held
                    .note(
                        (0, 0, 3),
                        self.ctx
                            .catalogs
                            .optional_order_symbol_id(params.symbol.as_deref(), params.symbol_id),
                    )?
                    .unwrap_or_default(),
                // The handler's check, after the request's own fields.
                subaccount_id: scope::resolve_subaccount(&self.ctx, params.subaccount_id)?,
                dry_run,
                ..Default::default()
            })
        })();
        self.resume_scoped(held.settle(req)?).await
    }

    /// Modify a trigger. Price fields must be `Price` wrappers. When `symbol`
    /// or `symbol_id` is given, a price bound to another market is refused.
    /// A running ladder, TWAP or POV is refused with
    /// `ERROR_CODE_TRIGGER_NOT_MODIFIABLE`; it supports only cancel.
    ///
    /// A trigger that has already ended (completed, canceled or failed) is
    /// refused with `ERROR_CODE_TRIGGER_STATUS_INVALID` (HTTP 400) for at
    /// least 90 seconds after it ended, a repeat of a cancel that succeeded
    /// included ([`Error::is_trigger_already_ended`] is true); after that it
    /// may be refused with `ERROR_CODE_TRIGGER_NOT_FOUND`. Both mean "already
    /// ended, nothing to do" for a trigger you know you created; read it with
    /// [`Self::get_by_id`] for how it ended. `TRIGGER_NOT_FOUND` also names an
    /// ID that is none of the account's triggers.
    pub async fn modify(&self, params: ModifyTriggerParams) -> Result<TriggerMutationResult> {
        self.send_modify(params, false).await
    }

    /// What [`Self::modify`] with `params` would do now, without changing
    /// anything: the same modification sent as a dry run (`dry_run`). The
    /// returned [`DryRunResult`] says whether a submit would be admitted (a
    /// refusal it would get is in `rejection`, with the same code), the
    /// triggers and orders it would change and what it would reserve and
    /// release. Nothing changes. It is charged to the account's trading read budget, not its order budget,
    /// and needs only the key's spot read permission. Only a failure of the
    /// dry run itself is an error.
    pub async fn preview_modify(&self, params: ModifyTriggerParams) -> Result<DryRunResult> {
        let result = self.send_modify(params, true).await?;
        require_dry_run("ModifyTrigger", result.dry_run_result)
    }

    async fn send_modify(
        &self,
        params: ModifyTriggerParams,
        dry_run: bool,
    ) -> Result<TriggerMutationResult> {
        // A symbol is resolved through the catalogs; a symbol ID needs them to
        // check a price bound to a market.
        let bound_price = [&params.trigger_price, &params.activation_price]
            .into_iter()
            .flatten()
            .any(|price| price.symbol().is_some());
        // A blank symbol is refused before any wait, as for every market filter.
        crate::catalogs::Manager::check_optional_symbol(params.symbol.as_deref())?;
        // The API authorizes the sub-account before it looks up the pair: a
        // configured default that is no public ID is refused before the wait,
        // and a sub-account of 0 answers before a catalog load that failed.
        let mut account = HeldRule::default();
        scope::resolve_write_subaccount(&self.ctx, params.subaccount_id, &mut account)?;
        if (params.symbol.is_some() || (params.symbol_id.is_some() && bound_price))
            && let Err(err) = self.ctx.wait_for_catalogs().await
        {
            return Err(account.take_refusal().unwrap_or(err));
        }
        let mut req = self.encode_modify_params(&params)?;
        req.dry_run = dry_run;
        let client = self.client_for(&req);
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/ModifyTrigger",
            req,
            |req, opts| client.modify_trigger_with_options(req, opts),
        )
        .await?
        .into_owned();
        trigger_mutation_from_modify(&resp)
    }

    /// List trigger events. `limit` is 1 to 1000, and 0 takes the default of
    /// 100; above 1000 is refused before sending.
    pub async fn list_events(
        &self,
        mut req: ListTriggerEventsRequest,
    ) -> Result<TriggerEventsList> {
        req.subaccount_id = scope::optional_subaccount(&self.ctx, req.subaccount_id)?;
        self.list_events_scoped(req).await
    }

    /// Sends `req` with its sub-account as given: the typed helpers resolve
    /// it from a [`SubAccountScope`] first, so [`SubAccountScope::Main`] stays the main
    /// account.
    async fn list_events_scoped(&self, req: ListTriggerEventsRequest) -> Result<TriggerEventsList> {
        check_limit("triggers.list_events", req.limit, TRIGGER_LIST_LIMIT_MAX)?;
        let client = self.client();
        let resp = unary::await_auth_retrying_unavailable(
            &self.ctx.factory,
            "/triggers.v1.TriggersService/ListTriggerEvents",
            req,
            unary::TRIGGER_READ_RETRY,
            |req, opts| client.list_trigger_events_with_options(req, opts),
        )
        .await?
        .into_owned();
        trigger_events_list_from_proto(&resp)
    }

    /// List a trigger's events by the public trigger ID that create and list
    /// calls return (`trg_` and the base58 ID), with the filters of
    /// [`ListTriggerEventsOpts`]. The configured default sub-account applies
    /// when `opts.subaccount_id` is `None`. An ID that does not parse, or an
    /// unknown event type, is refused with `Error::Validation` before sending.
    pub async fn list_events_by_id(
        &self,
        trigger_id: &str,
        opts: ListTriggerEventsOpts,
    ) -> Result<TriggerEventsList> {
        use crate::codecs::decode::trigger_event_type_from_label;
        let mut req = ListTriggerEventsRequest {
            trigger_id: pid::parse_input(
                f::list_trigger_events_request::TRIGGER_ID,
                trigger_id,
                "trigger_id",
            )?,
            subaccount_id: scope::resolve_subaccount(&self.ctx, opts.subaccount_id)?,
            // Proto u32: 0 means omit / server default.
            limit: opts.limit.unwrap_or(0),
            page_token: opts.page_token.unwrap_or_default(),
            ..Default::default()
        };
        if let Some(label) = opts.event_type.as_deref() {
            req.event_type = trigger_event_type_from_label(label)
                .map_err(Error::validation)?
                .into();
        }
        self.list_events_scoped(req).await
    }

    /// Subscribe to private trigger updates.
    pub async fn subscribe(
        &self,
        account_id: Option<&str>,
    ) -> Result<crate::realtime::TypedSubscription<Trigger>> {
        let account = scope::resolve_account_channel_id(&self.ctx, account_id)?;
        let channel = format!("private:spot:triggers:{account}:proto");
        // Each trigger takes its pair's symbol and base quantity scale from
        // the catalogs loaded when it arrives, as `get` and `list` do.
        let catalogs = self.ctx.catalogs.clone();
        self.ctx
            .realtime
            .subscribe_proto(&channel, move |bytes: &[u8]| {
                let mut trigger = crate::codecs::decode::trigger_from_bytes(bytes)?;
                trigger.symbol = catalogs.display_symbol(trigger.symbol_id);
                let scale = catalogs.base_quantity_scale_for_symbol_id(trigger.symbol_id);
                attach_trigger_scale(&mut trigger, scale);
                Ok(trigger)
            })
            .await
    }

    /// Subscribe to private trigger events.
    ///
    /// Each publication batches events; every event arrives on its own,
    /// oldest first per symbol. An event that fails to decode is reported
    /// through the subscription's error callback without dropping the rest
    /// of its batch.
    pub async fn subscribe_events(
        &self,
        account_id: Option<&str>,
    ) -> Result<crate::realtime::TypedSubscription<TriggerEvent>> {
        let account = scope::resolve_account_channel_id(&self.ctx, account_id)?;
        let channel = format!("private:spot:triggers:events:{account}:proto");
        self.ctx
            .realtime
            .subscribe_proto_batch(
                &channel,
                crate::codecs::decode::trigger_event_batch_from_bytes,
            )
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A trigger's public ID, as REST writes it.
    fn format_id(id: u64) -> String {
        crate::public_id::test_id(crate::public_id::IdKind::Trigger, id)
    }
    use buffa::Message;
    use serde_json::json;

    fn client() -> crate::Client {
        let client = crate::Client::new(crate::Config {
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        client
            .catalogs
            .hydrate_spot_config_json(json!({
                "pairs": [{
                    "symbol": "BTC-USDT",
                    "symbol_id": 7,
                    "base_quantity_scale": 8
                }]
            }))
            .expect("hydrate");
        client
    }

    fn create_params(
        qty: crate::Quantity,
        trigger_price: crate::Price,
        limit_price: crate::Price,
    ) -> CreateTriggerParams {
        CreateTriggerParams {
            symbol: "BTC-USDT".into(),
            trigger_type: CreateTriggerType::StopLoss,
            side: CreateSide::Sell,
            order_type: CreateOrderType::Limit,
            qty,
            trigger_price: Some(trigger_price),
            limit_price: Some(limit_price),
            trigger_price_source: None,
            time_in_force: None,
            subaccount_id: SubAccountScope::Default,
            client_trigger_id: "trigger-equivalence".into(),
            post_only: false,
            activation_price: None,
            trailing_distance_ticks: None,
            trailing_distance_bps: None,
            max_slippage_ticks: None,
            max_slippage_bps: None,
            twap_duration_ms: None,
            twap_slice_interval_ms: None,
            twap_jitter_enabled: None,
            twap_slice_size_variance_bps: None,
            ladder_price_min: None,
            ladder_price_max: None,
            ladder_levels: None,
            ladder_prices: None,
            ladder_distribution: None,
            pov_participation_rate_bps: None,
            pov_duration_ms: None,
            fee_asset: None,
            self_trade_prevention_mode: None,
        }
    }

    /// `decrement` self-trade prevention is valid on trigger creates, in any
    /// case; another label is refused before sending with a message that
    /// lists the modes. An OCO refuses it (see
    /// `oco_create_refuses_mark_and_decrement_before_sending`).
    #[test]
    fn trigger_creates_send_decrement_self_trade_prevention() {
        let client = client();
        let mut params = create_params(
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        for label in ["decrement", "DECREMENT"] {
            params.self_trade_prevention_mode = Some(label.into());
            let wire = client.triggers.encode_create_params(&params).unwrap();
            assert_eq!(
                wire.trigger.as_option().unwrap().self_trade_prevention_mode,
                SelfTradePreventionMode::Decrement,
                "{label}"
            );
        }
        params.self_trade_prevention_mode = Some("decrease".into());
        let err = client.triggers.encode_create_params(&params).unwrap_err();
        assert!(
            is_coded_at(
                &err,
                "ERROR_CODE_INVALID_STP_MODE",
                "trigger.self_trade_prevention_mode",
                "enum.defined_only"
            ),
            "{err:?}"
        );
        assert!(
            err.to_string().contains("expire_both, or decrement"),
            "{err:?}"
        );
    }

    #[test]
    fn decimal_and_scaled_trigger_encode_identically() {
        let client = client();
        let decimal = create_params(
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        let scaled = create_params(
            crate::Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            crate::Price::from_ticks(49_000_000_000_000, Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_ticks(48_950_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );

        let decimal_wire = client.triggers.encode_create_params(&decimal).unwrap();
        let scaled_wire = client.triggers.encode_create_params(&scaled).unwrap();
        assert_eq!(decimal_wire.encode_to_vec(), scaled_wire.encode_to_vec());
    }

    #[test]
    fn conditional_trigger_rejects_post_only_outside_limit_gtc() {
        let client = client();
        let qty =
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap();
        let trigger_price =
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap();
        let limit_price = crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap();
        let base = create_params(qty, trigger_price, limit_price.clone());

        for (order_type, time_in_force, child_limit_price) in [
            (CreateOrderType::Market, None, None),
            (
                CreateOrderType::Limit,
                Some(CreateTimeInForce::Ioc),
                Some(limit_price.clone()),
            ),
            (
                CreateOrderType::Limit,
                Some(CreateTimeInForce::Fok),
                Some(limit_price.clone()),
            ),
        ] {
            let params = CreateTriggerParams {
                post_only: true,
                order_type,
                time_in_force,
                limit_price: child_limit_price,
                ..base.clone()
            };
            let err = client.triggers.encode_create_params(&params).unwrap_err();
            assert!(err.to_string().contains("limit GTC"), "{err}");
        }
    }

    fn market_stop(side: CreateSide) -> CreateTriggerParams {
        let mut params = create_params(
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        params.side = side;
        params.order_type = CreateOrderType::Market;
        params.time_in_force = None;
        params.limit_price = None;
        params
    }

    fn market_child_slippage(
        wire: &CreateTriggerRequest,
    ) -> Option<crate::proto::triggers::v1::trigger_market_ioc::MaxSlippage> {
        use crate::proto::triggers::v1::trigger_intent::Strategy;
        let intent = wire.trigger.as_option().expect("trigger intent");
        let (Some(Strategy::StopLoss(cond)) | Some(Strategy::TakeProfit(cond))) =
            intent.strategy.as_ref()
        else {
            panic!("expected a conditional strategy, got {:?}", intent.strategy);
        };
        match cond
            .child
            .as_option()
            .and_then(|child| child.execution.as_ref())
        {
            Some(conditional_child_execution::Execution::MarketIoc(market)) => {
                market.max_slippage.clone()
            }
            other => panic!("expected a market child, got {other:?}"),
        }
    }

    #[test]
    fn market_stop_and_take_profit_send_their_slippage_cap() {
        use crate::proto::triggers::v1::trigger_market_ioc::MaxSlippage;

        let client = client();
        let mut stop = market_stop(CreateSide::Sell);
        stop.max_slippage_bps = Some(150);
        let wire = client.triggers.encode_create_params(&stop).unwrap();
        assert_eq!(
            market_child_slippage(&wire),
            Some(MaxSlippage::MaxSlippageBps(150))
        );

        // A BUY stop with a market child is accepted; its cap is absolute ticks here.
        let mut buy_take_profit = market_stop(CreateSide::Buy);
        buy_take_profit.trigger_type = CreateTriggerType::TakeProfit;
        buy_take_profit.max_slippage_ticks = Some(25_000_000_000);
        let wire = client
            .triggers
            .encode_create_params(&buy_take_profit)
            .unwrap();
        assert_eq!(
            market_child_slippage(&wire),
            Some(MaxSlippage::MaxSlippageTicks(25_000_000_000))
        );

        // Without a cap the pair default applies: nothing on the wire.
        let wire = client
            .triggers
            .encode_create_params(&market_stop(CreateSide::Sell))
            .unwrap();
        assert_eq!(market_child_slippage(&wire), None);
    }

    #[test]
    fn conditional_slippage_cap_is_validated_and_limit_children_reject_it() {
        let client = client();
        let mut both = market_stop(CreateSide::Sell);
        both.max_slippage_ticks = Some(1);
        both.max_slippage_bps = Some(1);
        let err = client.triggers.encode_create_params(&both).unwrap_err();
        assert!(err.to_string().contains("at most one"), "{err}");

        let mut zero_ticks = market_stop(CreateSide::Sell);
        zero_ticks.max_slippage_ticks = Some(0);
        assert!(client.triggers.encode_create_params(&zero_ticks).is_err());

        let mut too_many_bps = market_stop(CreateSide::Buy);
        too_many_bps.max_slippage_bps = Some(10_001);
        assert!(client.triggers.encode_create_params(&too_many_bps).is_err());
        // A buy accepts a 100% cap; a sell does not.
        too_many_bps.max_slippage_bps = Some(10_000);
        assert!(client.triggers.encode_create_params(&too_many_bps).is_ok());
        let mut sell_full = market_stop(CreateSide::Sell);
        sell_full.max_slippage_bps = Some(10_000);
        let err = client
            .triggers
            .encode_create_params(&sell_full)
            .unwrap_err();
        assert!(err.to_string().contains("below 10000"), "{err}");

        let mut limit = create_params(
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        limit.max_slippage_bps = Some(50);
        let err = client.triggers.encode_create_params(&limit).unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{err:?}");
        assert!(err.to_string().contains("market child"), "{err}");
    }

    /// A trigger read's price-source label feeds create unchanged.
    #[test]
    fn trigger_read_round_trips_its_trigger_price_source() {
        use crate::codecs::decode::trigger_from_proto;
        use crate::models::TriggerDetails;
        use crate::proto::triggers::v1::{
            StopDetails, TrailingDetails, Trigger as ProtoTrigger, trigger,
            trigger_intent::Strategy,
        };

        let stop_read = trigger_from_proto(&ProtoTrigger {
            trigger_id: 1,
            symbol_id: 7,
            runtime_details: Some(trigger::RuntimeDetails::Stop(Box::new(StopDetails {
                trigger_price_ticks: 49_000_000_000_000,
                trigger_price_source: TriggerPriceSource::IndexPrice.into(),
                ..Default::default()
            }))),
            ..Default::default()
        })
        .unwrap();
        let Some(TriggerDetails::Stop(stop)) = stop_read.details else {
            panic!("expected stop details");
        };
        let trailing_read = trigger_from_proto(&ProtoTrigger {
            trigger_id: 2,
            symbol_id: 7,
            runtime_details: Some(trigger::RuntimeDetails::Trailing(Box::new(
                TrailingDetails {
                    trailing_distance_bps: 25,
                    trigger_price_source: TriggerPriceSource::IndexPrice.into(),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        })
        .unwrap();
        let Some(TriggerDetails::Trailing(trailing_details)) = trailing_read.details else {
            panic!("expected trailing details");
        };

        let client = client();
        let mut params = create_params(
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        for (label, want) in [
            (
                stop.trigger_price_source.clone(),
                TriggerPriceSource::IndexPrice,
            ),
            ("last".to_owned(), TriggerPriceSource::LastPrice),
            (
                String::new(),
                TriggerPriceSource::TriggerPriceSourceUnspecified,
            ),
        ] {
            for trigger_type in [CreateTriggerType::StopLoss, CreateTriggerType::TakeProfit] {
                params.trigger_type = trigger_type;
                params.trigger_price_source = Some(label.clone());
                let intent = client
                    .triggers
                    .encode_create_params(&params)
                    .unwrap()
                    .trigger
                    .expect("trigger intent");
                let (Some(Strategy::StopLoss(cond)) | Some(Strategy::TakeProfit(cond))) =
                    intent.strategy.as_ref()
                else {
                    panic!("expected a conditional strategy, got {:?}", intent.strategy);
                };
                assert_eq!(cond.trigger_price_source, want, "{label:?}");
            }
        }
        params.trigger_price_source = None;
        let intent = client
            .triggers
            .encode_create_params(&params)
            .unwrap()
            .trigger
            .expect("trigger intent");
        let Some(Strategy::TakeProfit(cond)) = intent.strategy.as_ref() else {
            panic!("expected TakeProfit strategy, got {:?}", intent.strategy);
        };
        assert_eq!(
            cond.trigger_price_source,
            TriggerPriceSource::TriggerPriceSourceUnspecified
        );

        let mut trailing = trailing_create(None);
        trailing.trigger_price_source = Some(trailing_details.trigger_price_source.clone());
        let intent = client
            .triggers
            .encode_create_params(&trailing)
            .unwrap()
            .trigger
            .expect("trigger intent");
        let Some(Strategy::TrailingStop(wire)) = intent.strategy.as_ref() else {
            panic!("expected TrailingStop strategy, got {:?}", intent.strategy);
        };
        assert_eq!(wire.trigger_price_source, TriggerPriceSource::IndexPrice);

        // TWAP and ladder triggers have no watched price. The TWAP's window
        // is valid: its shape is checked first.
        let mut twap = params.clone();
        twap.trigger_type = CreateTriggerType::Twap;
        twap.trigger_price = None;
        twap.trigger_price_source = Some("index".into());
        twap.twap_duration_ms = Some(60_000);
        twap.twap_slice_interval_ms = Some(1_000);
        let err = client.triggers.encode_create_params(&twap).unwrap_err();
        assert!(err.to_string().contains("trigger_price_source"), "{err}");
        let mut ladder = twap;
        ladder.trigger_type = CreateTriggerType::Ladder;
        ladder.limit_price = None;
        ladder.twap_duration_ms = None;
        ladder.twap_slice_interval_ms = None;
        let err = client.triggers.encode_create_params(&ladder).unwrap_err();
        assert!(err.to_string().contains("trigger_price_source"), "{err}");
    }

    #[test]
    fn buy_trailing_stop_sends_its_maximum_price() {
        use crate::proto::triggers::v1::trigger_intent::Strategy;

        let client = client();
        let mut params = trailing_create(None);
        params.side = CreateSide::Buy;
        params.activation_price =
            Some(crate::Price::from_decimal_str("80000", Some("BTC-USDT".into())).unwrap());
        params.limit_price =
            Some(crate::Price::from_decimal_str("85000.25", Some("BTC-USDT".into())).unwrap());
        let wire = client.triggers.encode_create_params(&params).unwrap();
        let intent = wire.trigger.expect("trigger intent");
        let Some(Strategy::TrailingStop(trailing)) = intent.strategy.as_ref() else {
            panic!("expected TrailingStop strategy, got {:?}", intent.strategy);
        };
        assert_eq!(
            trailing.side.as_known(),
            Some(crate::proto::orders::v1::Side::Buy)
        );
        assert_eq!(trailing.limit_price_ticks, 85_000_250_000_000);
        assert_eq!(trailing.activation_price_ticks, 80_000_000_000_000);
        assert_eq!(intent.qty_scaled, 10_000_000);
    }

    #[test]
    fn buy_trailing_stop_requires_a_maximum_price() {
        let client = client();
        let mut params = trailing_create(None);
        params.side = CreateSide::Buy;
        let err = client.triggers.encode_create_params(&params).unwrap_err();
        assert!(
            is_coded_at(
                &err,
                "ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT",
                TRAILING_LIMIT,
                "buy_required"
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains("requires limit_price"), "{err}");

        // The wire reads a maximum of 0 as none.
        params.limit_price = Some(crate::Price::from_ticks(0, None).unwrap());
        let err = client.triggers.encode_create_params(&params).unwrap_err();
        assert!(
            is_coded_at(
                &err,
                "ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT",
                TRAILING_LIMIT,
                "buy_required"
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains("must be positive"), "{err}");
    }

    #[test]
    fn sell_trailing_stop_rejects_a_maximum_price() {
        let client = client();
        let mut params = trailing_create(None);
        params.limit_price =
            Some(crate::Price::from_decimal_str("85000.25", Some("BTC-USDT".into())).unwrap());
        let err = client.triggers.encode_create_params(&params).unwrap_err();
        // Only a trailing stop that buys takes a maximum price.
        assert!(
            is_coded_at(
                &err,
                "ERROR_CODE_TRAILING_LIMIT_PRICE_BUY_ONLY",
                TRAILING_LIMIT,
                "sell_unset"
            ),
            "{err:?}"
        );
        assert!(
            err.to_string()
                .contains("only valid for a buy trailing_stop"),
            "{err}"
        );
    }

    #[test]
    fn trailing_stop_sell_encodes_trailing_strategy() {
        use crate::proto::triggers::v1::trigger_intent::Strategy;

        let client = client();
        let mut params = create_params(
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        params.trigger_type = CreateTriggerType::TrailingStop;
        params.order_type = CreateOrderType::Market;
        params.side = CreateSide::Sell;
        params.trailing_distance_bps = Some(100);
        params.trigger_price = None;
        params.limit_price = None;
        let wire = client.triggers.encode_create_params(&params).unwrap();
        let intent = wire.trigger.expect("trigger intent");
        assert_eq!(intent.symbol_id, 7);
        let Some(Strategy::TrailingStop(trailing)) = intent.strategy.as_ref() else {
            panic!("expected TrailingStop strategy, got {:?}", intent.strategy);
        };
        assert_eq!(
            trailing.side.as_known(),
            Some(crate::proto::orders::v1::Side::Sell)
        );
        assert_eq!(trailing.limit_price_ticks, 0);
        assert!(matches!(
            trailing.trailing_distance,
            Some(
                crate::proto::triggers::v1::trailing_stop_trigger::TrailingDistance::TrailingDistanceBps(
                    100
                )
            )
        ));
    }

    #[test]
    fn trigger_create_rejects_missing_ids_fields_and_ambiguous_oneofs() {
        let client = client();
        let base = create_params(
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );

        let mut missing_id = base.clone();
        missing_id.client_trigger_id = String::new();
        assert!(client.triggers.encode_create_params(&missing_id).is_err());

        let mut missing_trigger_price = base.clone();
        missing_trigger_price.trigger_price = None;
        assert!(
            client
                .triggers
                .encode_create_params(&missing_trigger_price)
                .is_err()
        );

        let mut unknown_source = base.clone();
        unknown_source.trigger_price_source = Some("oracle".into());
        let err = client
            .triggers
            .encode_create_params(&unknown_source)
            .unwrap_err();
        assert!(
            is_coded(&err, "ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED"),
            "{err:?}"
        );

        let mut trailing = base.clone();
        trailing.trigger_type = CreateTriggerType::TrailingStop;
        trailing.order_type = CreateOrderType::Market;
        trailing.trigger_price = None;
        trailing.limit_price = None;
        trailing.trailing_distance_ticks = Some(10);
        trailing.trailing_distance_bps = Some(10);
        assert!(client.triggers.encode_create_params(&trailing).is_err());

        let mut twap = base.clone();
        twap.trigger_type = CreateTriggerType::Twap;
        assert!(client.triggers.encode_create_params(&twap).is_err());

        let mut ladder = base;
        ladder.trigger_type = CreateTriggerType::Ladder;
        assert!(client.triggers.encode_create_params(&ladder).is_err());
    }

    #[test]
    fn lifecycle_helpers_accept_base58_trigger_ids() {
        let client = client();
        let encoded = format_id(42);
        let params = ModifyTriggerParams {
            trigger_id: encoded,
            symbol: Some("BTC-USDT".into()),
            trailing_distance_bps: Some(50),
            ..modify_params(None, None)
        };
        let wire = client.triggers.encode_modify_params(&params).unwrap();
        assert_eq!(wire.trigger_id, 42);
    }

    #[test]
    fn trigger_modify_requires_a_patch() {
        let client = client();
        let params = ModifyTriggerParams {
            trigger_id: "trg_2".into(),
            subaccount_id: SubAccountScope::Default,
            symbol: Some("BTC-USDT".into()),
            symbol_id: None,
            trigger_price: None,
            activation_price: None,
            trailing_distance_ticks: None,
            trailing_distance_bps: None,
            max_slippage_ticks: None,
            max_slippage_bps: None,
        };
        // A modify that names no field to change carries the code and the
        // request-level violation the Triggers API answers for it.
        let err = client.triggers.encode_modify_params(&params).unwrap_err();
        assert!(
            matches!(&err, Error::Api { code, violations, .. }
                if code == "ERROR_CODE_TRIGGER_PATCH_EMPTY"
                    && violations.len() == 1
                    && violations[0].field_path.is_empty()
                    && violations[0].rule_id == "patch_empty"),
            "{err:?}"
        );

        let nonpositive = ModifyTriggerParams {
            trailing_distance_bps: Some(0),
            ..params.clone()
        };
        assert!(client.triggers.encode_modify_params(&nonpositive).is_err());

        let clear_slippage = ModifyTriggerParams {
            max_slippage_bps: Some(0),
            ..params.clone()
        };
        let cleared = client
            .triggers
            .encode_modify_params(&clear_slippage)
            .unwrap();
        assert_eq!(
            cleared.max_slippage,
            Some(modify_trigger_request::MaxSlippage::MaxSlippageBps(0))
        );

        let preserve = ModifyTriggerParams {
            trailing_distance_bps: Some(50),
            ..params
        };
        let preserved = client.triggers.encode_modify_params(&preserve).unwrap();
        assert!(preserved.activation_price_ticks.is_none());
        assert!(preserved.max_slippage.is_none());
    }

    fn trailing_create(max_slippage_bps: Option<i32>) -> CreateTriggerParams {
        let mut params = create_params(
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        params.trigger_type = CreateTriggerType::TrailingStop;
        params.order_type = CreateOrderType::Market;
        params.side = CreateSide::Sell;
        params.trailing_distance_bps = Some(100);
        params.trigger_price = None;
        params.limit_price = None;
        params.max_slippage_bps = max_slippage_bps;
        params
    }

    /// A trailing distance in ticks is a price delta in 1e-9 quote-unit
    /// ticks, the scale of every price tick, sent as given.
    #[test]
    fn trailing_distance_ticks_are_price_ticks() {
        use crate::codecs::decode::trigger_from_proto;
        use crate::models::TriggerDetails;
        use crate::proto::triggers::v1::{
            TrailingDetails, Trigger, modify_trigger_request, trailing_stop_trigger, trigger,
            trigger_intent::Strategy,
        };
        let client = client();
        for (distance, ticks) in [
            ("50", 50_000_000_000_i64),
            ("0.5", 500_000_000),
            ("0.000000001", 1),
        ] {
            // The README's conversion.
            let converted = crate::Price::from_decimal_str(distance, None)
                .unwrap()
                .as_ticks();
            assert_eq!(converted, ticks, "{distance}");

            let mut create = trailing_create(None);
            create.trailing_distance_bps = None;
            create.trailing_distance_ticks = Some(converted);
            let intent = client
                .triggers
                .encode_create_params(&create)
                .unwrap()
                .trigger
                .expect("trigger intent");
            let Some(Strategy::TrailingStop(wire)) = intent.strategy.as_ref() else {
                panic!("expected TrailingStop strategy, got {:?}", intent.strategy);
            };
            assert_eq!(
                wire.trailing_distance,
                Some(trailing_stop_trigger::TrailingDistance::TrailingDistanceTicks(ticks)),
                "create {distance}"
            );

            let modify = ModifyTriggerParams {
                trailing_distance_ticks: Some(converted),
                ..modify_params(None, None)
            };
            let wire = client.triggers.encode_modify_params(&modify).unwrap();
            assert_eq!(
                wire.trailing_distance,
                Some(modify_trigger_request::TrailingDistance::TrailingDistanceTicks(ticks)),
                "modify {distance}"
            );

            let read = trigger_from_proto(&Trigger {
                runtime_details: Some(trigger::RuntimeDetails::Trailing(Box::new(
                    TrailingDetails {
                        trailing_distance_ticks: ticks,
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            })
            .unwrap();
            let Some(TriggerDetails::Trailing(details)) = read.details else {
                panic!("expected trailing details, got {:?}", read.details);
            };
            assert_eq!(
                details.trailing_distance.map(|price| price.as_ticks()),
                Some(ticks),
                "read {distance}"
            );
        }
    }

    #[test]
    fn trigger_slippage_bps_cap() {
        let client = client();
        client
            .triggers
            .encode_create_params(&trailing_create(Some(9_999)))
            .unwrap();
        assert!(
            client
                .triggers
                .encode_create_params(&trailing_create(Some(10_000)))
                .is_err()
        );

        // A modify takes 10000 (a buy stop-loss or take-profit
        // market child's cap) and leaves the side check to the server.
        let modify_full = ModifyTriggerParams {
            trigger_id: "trg_2".into(),
            symbol: Some("BTC-USDT".into()),
            max_slippage_bps: Some(10_000),
            ..modify_params(None, None)
        };
        client
            .triggers
            .encode_modify_params(&modify_full)
            .expect("modify takes 10000 bps");
        // Above 10000 is sent: the server answers by the trigger's type,
        // MAX_SLIPPAGE_INVALID for a trailing stop.
        let modify_above = ModifyTriggerParams {
            max_slippage_bps: Some(10_001),
            ..modify_full.clone()
        };
        let req = client
            .triggers
            .encode_modify_params(&modify_above)
            .expect("modify sends 10001 bps");
        assert_eq!(
            req.max_slippage,
            Some(modify_trigger_request::MaxSlippage::MaxSlippageBps(10_001))
        );
        let modify_negative = ModifyTriggerParams {
            max_slippage_bps: Some(-1),
            ..modify_full
        };
        let err = client
            .triggers
            .encode_modify_params(&modify_negative)
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("max_slippage_bps must be non-negative"),
            "{err}"
        );
    }

    #[test]
    fn twap_market_ioc_encodes_optional_slippage() {
        let client = client();
        let mut params = create_params(
            crate::Quantity::from_decimal_str("1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        params.trigger_type = CreateTriggerType::Twap;
        params.side = CreateSide::Buy;
        params.order_type = CreateOrderType::Market;
        params.trigger_price = None;
        params.limit_price = None;
        params.twap_duration_ms = Some(60_000);
        params.twap_slice_interval_ms = Some(5_000);
        params.max_slippage_bps = Some(25);
        let req = client.triggers.encode_create_params(&params).unwrap();
        let intent = req.trigger.expect("trigger intent");
        let Some(trigger_intent::Strategy::Twap(twap)) = intent.strategy.as_ref() else {
            panic!("expected twap strategy");
        };
        let Some(twap_trigger::Execution::MarketIoc(ioc)) = twap.execution.as_ref() else {
            panic!("expected market_ioc");
        };
        assert_eq!(
            ioc.max_slippage,
            Some(twap_market_ioc::MaxSlippage::MaxSlippageBps(25))
        );

        params.max_slippage_bps = Some(10_001);
        assert!(client.triggers.encode_create_params(&params).is_err());

        // 5 quote units at Q9 exceeds the i32 range the field used to have.
        params.max_slippage_bps = None;
        params.max_slippage_ticks = Some(5_000_000_000);
        let req = client.triggers.encode_create_params(&params).unwrap();
        let intent = req.trigger.expect("trigger intent");
        let Some(trigger_intent::Strategy::Twap(twap)) = intent.strategy.as_ref() else {
            panic!("expected twap strategy");
        };
        let Some(twap_trigger::Execution::MarketIoc(ioc)) = twap.execution.as_ref() else {
            panic!("expected market_ioc");
        };
        assert_eq!(
            ioc.max_slippage,
            Some(twap_market_ioc::MaxSlippage::MaxSlippageTicks(
                5_000_000_000
            ))
        );
    }

    #[test]
    fn standalone_trailing_slippage_bps_boundaries_preexisting() {
        let client = client();
        // Every trailing stop takes at most 9999 bps, whatever its side.
        for side in [CreateSide::Buy, CreateSide::Sell] {
            let trailing = |bps| {
                let mut params = trailing_create(Some(bps));
                params.side = side;
                if matches!(side, CreateSide::Buy) {
                    params.limit_price = Some(
                        crate::Price::from_decimal_str("51000", Some("BTC-USDT".into())).unwrap(),
                    );
                }
                params
            };
            for bps in [1, 9_999] {
                client
                    .triggers
                    .encode_create_params(&trailing(bps))
                    .unwrap_or_else(|e| panic!("{side:?} max_slippage_bps={bps}: {e}"));
            }
            for bps in [0, 10_000] {
                assert!(
                    client
                        .triggers
                        .encode_create_params(&trailing(bps))
                        .is_err(),
                    "{side:?} standalone max_slippage_bps={bps} must be rejected"
                );
            }
        }

        let base = ModifyTriggerParams {
            trigger_id: "trg_2".into(),
            symbol: Some("BTC-USDT".into()),
            ..modify_params(None, None)
        };
        // A modify does not say which trigger it changes: it takes any bps
        // from 0 as the contract does, and the server refuses 10000 for a
        // trailing stop and decides above it by the trigger's type.
        for bps in [1, 9_999, 10_000, 10_001, i32::MAX] {
            client
                .triggers
                .encode_modify_params(&ModifyTriggerParams {
                    max_slippage_bps: Some(bps),
                    ..base.clone()
                })
                .unwrap();
        }
        client
            .triggers
            .encode_modify_params(&ModifyTriggerParams {
                max_slippage_bps: Some(0),
                ..base.clone()
            })
            .expect("modify zero is the explicit clear sentinel");
        let err = client
            .triggers
            .encode_modify_params(&ModifyTriggerParams {
                max_slippage_bps: Some(-1),
                ..base
            })
            .unwrap_err();
        assert!(err.to_string().contains("must be non-negative"), "{err}");
    }

    #[test]
    fn standalone_trailing_distance_bps_boundaries() {
        let client = client();
        // A SELL takes 1 to 9999: 10000 would put its trigger price at zero.
        // A BUY keeps 1 to 10000.
        let buy = || {
            let mut params = trailing_create(None);
            params.side = CreateSide::Buy;
            params.order_type = CreateOrderType::Limit;
            params.limit_price =
                Some(crate::Price::from_decimal_str("51000", Some("BTC-USDT".into())).unwrap());
            params
        };
        for (side, params, accepted, refused) in [
            (
                "sell",
                trailing_create(None),
                [1, 9_999],
                [0, 10_000, 10_001],
            ),
            ("buy", buy(), [1, 10_000], [0, 10_001, i32::MAX]),
        ] {
            for bps in accepted {
                let mut params = params.clone();
                params.trailing_distance_bps = Some(bps);
                let req = client
                    .triggers
                    .encode_create_params(&params)
                    .unwrap_or_else(|err| panic!("{side} {bps}: {err}"));
                let Some(trigger_intent::Strategy::TrailingStop(trailing)) =
                    req.trigger.as_option().and_then(|t| t.strategy.as_ref())
                else {
                    panic!("{side} {bps}: expected a trailing stop");
                };
                assert_eq!(
                    trailing.trailing_distance,
                    Some(trailing_stop_trigger::TrailingDistance::TrailingDistanceBps(bps)),
                    "{side} {bps}"
                );
            }
            for bps in refused {
                let mut params = params.clone();
                params.trailing_distance_bps = Some(bps);
                expect_refusal(
                    &client,
                    &params,
                    "ERROR_CODE_TRAILING_DISTANCE_INVALID",
                    "trailing_distance_bps",
                    &format!("{side} {bps}"),
                );
            }
        }

        // A modify carries no side: it takes 1 to 10000, and the server
        // refuses 10000 for a SELL.
        let base = ModifyTriggerParams {
            trigger_id: "trg_2".into(),
            symbol: Some("BTC-USDT".into()),
            ..modify_params(None, None)
        };
        for bps in [1, 10_000] {
            client
                .triggers
                .encode_modify_params(&ModifyTriggerParams {
                    trailing_distance_bps: Some(bps),
                    ..base.clone()
                })
                .unwrap();
        }
        for bps in [0, 10_001] {
            assert!(
                client
                    .triggers
                    .encode_modify_params(&ModifyTriggerParams {
                        trailing_distance_bps: Some(bps),
                        ..base.clone()
                    })
                    .is_err(),
                "modify trailing_distance_bps={bps} must be rejected"
            );
        }
    }

    #[test]
    fn public_trigger_ids_convert_for_lifecycle_helpers() {
        let encoded = format_id(42);
        assert_eq!(encoded, "trg_j");
        let kind = crate::public_id::IdKind::Trigger;
        assert_eq!(pid::parse_input(kind, &encoded, "trigger_id").unwrap(), 42);
        assert!(pid::parse_input(kind, "not a trigger id", "trigger_id").is_err());
    }

    fn modify_params(
        trigger_price: Option<crate::Price>,
        activation_price: Option<crate::Price>,
    ) -> ModifyTriggerParams {
        ModifyTriggerParams {
            trigger_id: "trg_2".into(),
            subaccount_id: SubAccountScope::Default,
            symbol: Some("BTC-USDT".into()),
            symbol_id: None,
            trigger_price,
            activation_price,
            trailing_distance_ticks: None,
            trailing_distance_bps: None,
            max_slippage_ticks: None,
            max_slippage_bps: None,
        }
    }

    #[test]
    fn spot_triggers_reject_the_mark_price_source() {
        let client = client();
        let mut params = trailing_create(None);
        params.trigger_price_source = Some("mark".into());
        let err = client.triggers.encode_create_params(&params).unwrap_err();
        assert!(err.to_string().contains("no mark price"), "{err}");
        params.trigger_price_source = Some("index".into());
        client.triggers.encode_create_params(&params).unwrap();
    }

    #[test]
    fn buy_trailing_stop_limit_price_must_cover_its_activation_price() {
        let client = client();
        let price = |p: &str| crate::Price::from_decimal_str(p, Some("BTC-USDT".into())).unwrap();
        let mut params = trailing_create(None);
        params.side = CreateSide::Buy;
        params.activation_price = Some(price("50000"));
        params.limit_price = Some(price("49999.99"));
        let err = client.triggers.encode_create_params(&params).unwrap_err();
        assert!(
            err.to_string().contains("at least its activation_price"),
            "{err}"
        );
        params.limit_price = Some(price("50000"));
        client.triggers.encode_create_params(&params).unwrap();
        // Without an activation price there is nothing to compare.
        params.activation_price = None;
        params.limit_price = Some(price("1"));
        client.triggers.encode_create_params(&params).unwrap();
    }

    #[test]
    fn trigger_modify_without_a_symbol_targets_the_triggers_own_market() {
        let client = client();
        let req = client
            .triggers
            .encode_modify_params(&ModifyTriggerParams {
                symbol: None,
                max_slippage_bps: Some(50),
                ..modify_params(None, None)
            })
            .expect("symbol is optional");
        assert_eq!(req.symbol_id, 0);
        let req = client
            .triggers
            .encode_modify_params(&ModifyTriggerParams {
                max_slippage_bps: Some(50),
                ..modify_params(None, None)
            })
            .unwrap();
        assert_eq!(req.symbol_id, 7, "a named market is still resolved");
    }

    #[test]
    fn decimal_and_scaled_trigger_modify_encode_identically() {
        let client = client();
        let decimal = modify_params(
            Some(crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap()),
            Some(crate::Price::from_decimal_str("49500", Some("BTC-USDT".into())).unwrap()),
        );
        let scaled = modify_params(
            Some(crate::Price::from_ticks(49_000_000_000_000, Some("BTC-USDT".into())).unwrap()),
            Some(crate::Price::from_ticks(49_500_000_000_000, Some("BTC-USDT".into())).unwrap()),
        );
        let decimal_wire = client.triggers.encode_modify_params(&decimal).unwrap();
        let scaled_wire = client.triggers.encode_modify_params(&scaled).unwrap();
        assert_eq!(decimal_wire.encode_to_vec(), scaled_wire.encode_to_vec());
    }

    // A price bound to another market is refused when the trigger's market is
    // given, as trigger creation and order writes do.
    #[test]
    fn modify_refuses_a_price_for_another_market() {
        let client = client();
        let sol = || crate::Price::from_ticks(46_000_000_000_000, Some("SOL-USDT".into())).unwrap();
        for (symbol, symbol_id) in [(Some("BTC-USDT".to_owned()), None), (None, Some(7))] {
            for params in [
                modify_params(Some(sol()), None),
                modify_params(None, Some(sol())),
            ] {
                let params = ModifyTriggerParams {
                    symbol: symbol.clone(),
                    symbol_id,
                    ..params
                };
                let err = client
                    .triggers
                    .encode_modify_params(&params)
                    .expect_err("a SOL-USDT price must not modify a BTC-USDT trigger");
                assert!(
                    err.to_string().contains(
                        "price symbol mismatch: value is for SOL-USDT, destination is BTC-USDT"
                    ),
                    "{err}"
                );
            }
        }
    }

    // An explicit symbol ID the catalogs don't know can't be checked against
    // a bound price, so the price is refused; an unbound one is still sent.
    #[test]
    fn modify_refuses_a_bound_price_it_cannot_check() {
        let client = client();
        for bound_to in ["BTC-USDT", "SOL-USDT"] {
            let price =
                || crate::Price::from_ticks(47_000_000_000_000, Some(bound_to.into())).unwrap();
            for params in [
                modify_params(Some(price()), None),
                modify_params(None, Some(price())),
            ] {
                let params = ModifyTriggerParams {
                    symbol: None,
                    symbol_id: Some(8),
                    ..params
                };
                let err = client
                    .triggers
                    .encode_modify_params(&params)
                    .expect_err("an unknown market can't be checked");
                assert!(
                    err.to_string().contains(&format!(
                        "cannot check a price bound to {bound_to} against symbol_id 8"
                    )),
                    "{err}"
                );
            }
        }
        let unbound = crate::Price::from_ticks(46_000_000_000_000, None).unwrap();
        let params = ModifyTriggerParams {
            symbol: None,
            symbol_id: Some(8),
            ..modify_params(Some(unbound.clone()), Some(unbound))
        };
        let wire = client.triggers.encode_modify_params(&params).unwrap();
        assert_eq!(wire.symbol_id, 8);
        assert_eq!(wire.trigger_price_ticks, Some(46_000_000_000_000));
        assert_eq!(wire.activation_price_ticks, Some(46_000_000_000_000));
        // A known symbol ID still checks against its market.
        let btc = crate::Price::from_ticks(47_000_000_000_000, Some("BTC-USDT".into())).unwrap();
        let params = ModifyTriggerParams {
            symbol: None,
            symbol_id: Some(7),
            ..modify_params(None, Some(btc))
        };
        assert_eq!(
            client
                .triggers
                .encode_modify_params(&params)
                .unwrap()
                .activation_price_ticks,
            Some(47_000_000_000_000)
        );
    }

    #[test]
    fn modify_sends_a_price_for_its_market_or_an_unknown_one() {
        let client = client();
        let btc = crate::Price::from_ticks(47_000_000_000_000, Some("BTC-USDT".into())).unwrap();
        let wire = client
            .triggers
            .encode_modify_params(&modify_params(Some(btc), None))
            .unwrap();
        assert_eq!(wire.trigger_price_ticks, Some(47_000_000_000_000));
        assert_eq!(wire.symbol_id, 7);
        // Without a symbol or symbol ID the trigger's market is not known.
        let sol = crate::Price::from_ticks(46_000_000_000_000, Some("SOL-USDT".into())).unwrap();
        let unknown = ModifyTriggerParams {
            symbol: None,
            ..modify_params(Some(sol), None)
        };
        let wire = client.triggers.encode_modify_params(&unknown).unwrap();
        assert_eq!(wire.trigger_price_ticks, Some(46_000_000_000_000));
        assert_eq!(wire.symbol_id, 0);
    }

    fn twap_create(order_type: CreateOrderType) -> CreateTriggerParams {
        let mut params = create_params(
            crate::Quantity::from_decimal_str("0.01", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        params.trigger_type = CreateTriggerType::Twap;
        params.side = CreateSide::Sell;
        params.order_type = order_type;
        params.trigger_price = None;
        params.time_in_force = None;
        params.twap_duration_ms = Some(60_000);
        params.twap_slice_interval_ms = Some(10_000);
        if order_type == CreateOrderType::Market {
            params.limit_price = None;
        }
        params
    }

    fn ladder_create() -> CreateTriggerParams {
        let mut params = create_params(
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        params.trigger_type = CreateTriggerType::Ladder;
        params.trigger_price = None;
        params.limit_price = None;
        params.time_in_force = None;
        params.ladder_price_min =
            Some(crate::Price::from_decimal_str("48000", Some("BTC-USDT".into())).unwrap());
        params.ladder_price_max =
            Some(crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap());
        params.ladder_levels = Some(4);
        params.ladder_distribution = Some(LadderSizeDistribution::Even);
        params
    }

    /// A BUY POV of 0.5 BTC at most 65000, trading 10% of the volume for an
    /// hour.
    fn pov_create() -> CreateTriggerParams {
        let mut params = create_params(
            crate::Quantity::from_decimal_str("0.5", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("65000", Some("BTC-USDT".into())).unwrap(),
        );
        params.trigger_type = CreateTriggerType::Pov;
        params.side = CreateSide::Buy;
        params.order_type = CreateOrderType::Limit;
        params.trigger_price = None;
        params.time_in_force = None;
        params.client_trigger_id = "pov-1".into();
        params.pov_participation_rate_bps = Some(1_000);
        params.pov_duration_ms = Some(3_600_000);
        params
    }

    fn pov_strategy(req: &CreateTriggerRequest) -> &PovTrigger {
        match req.trigger.as_option().and_then(|t| t.strategy.as_ref()) {
            Some(trigger_intent::Strategy::Pov(pov)) => pov,
            other => panic!("expected a pov strategy, got {other:?}"),
        }
    }

    /// A create refused before sending with the server's `code` for the same
    /// mistake, as [`Error::Api`] without violations.
    fn expect_refusal(
        client: &crate::Client,
        params: &CreateTriggerParams,
        code: &str,
        mention: &str,
        label: &str,
    ) {
        match client.triggers.encode_create_params(params) {
            Err(Error::Api {
                code: got,
                message,
                violations,
                ..
            }) => {
                assert_eq!(got, code, "{label}: {message}");
                assert!(message.contains(mention), "{label}: {message}");
                // The fields the API names for these refusals: a trailing
                // stop's maximum, distance and cap of 10000, a TWAP's
                // window, a sell's base fee, a self-trade prevention label
                // and a sell market child's cap of 10000.
                const NAMED: &[&str] = &[
                    TRAILING_LIMIT,
                    "trigger.trailing_stop.max_slippage_bps",
                    "trigger.trailing_stop.trailing_distance_bps",
                    "trigger.twap.duration_ms",
                    "trigger.twap.slice_interval_ms",
                    "trigger.fee_asset",
                    "trigger.self_trade_prevention_mode",
                    "trigger.stop_loss.child.market_ioc.max_slippage_bps",
                    "trigger.take_profit.child.market_ioc.max_slippage_bps",
                ];
                assert!(
                    violations
                        .iter()
                        .all(|v| NAMED.contains(&v.field_path.as_str())),
                    "{label}: {violations:?}"
                );
            }
            other => panic!("{label}: expected {code}, got {other:?}"),
        }
    }

    /// `err` is a refusal raised before sending with the contract's `code`,
    /// no violation and no answer: never retryable, never an unknown outcome.
    fn is_coded(err: &Error, code: &str) -> bool {
        matches!(err, Error::Api { code: got, violations, answer: None, .. }
            if got == code && violations.is_empty())
            && !err.is_retryable()
            && !err.mutation_outcome_unknown()
    }

    /// [`is_coded`], with the one violation `path` / `rule`.
    fn is_coded_at(err: &Error, code: &str, path: &str, rule: &str) -> bool {
        matches!(err, Error::Api { code: got, violations, answer: None, .. }
            if got == code
                && violations.len() == 1
                && violations[0].field_path == path
                && violations[0].rule_id == rule)
            && !err.is_retryable()
            && !err.mutation_outcome_unknown()
    }

    const TRAILING_LIMIT: &str = "trigger.trailing_stop.limit_price_ticks";

    /// The TWAP limits are the contract's: the generated field docs state the
    /// same bounds, so a contract change that regenerates them breaks this.
    #[test]
    fn twap_limits_match_the_generated_contract_docs() {
        let docs = include_str!("../gen/buffa/triggers.v1.rs");
        let duration = format!(
            "/// Total execution duration in milliseconds, at least {TWAP_DURATION_MS_MIN}.\n"
        );
        assert!(
            docs.contains(&duration),
            "duration docs changed: {duration}"
        );
        let interval = format!(
            "/// Interval between slices in milliseconds, at least {TWAP_SLICE_INTERVAL_MS_MIN} \
             and at most\n    /// duration_ms. duration_ms divided by it, rounded up, must be at most\n    \
             /// 1,000,000 slices.\n"
        );
        assert_eq!(TWAP_SLICES_MAX, 1_000_000);
        assert!(
            docs.contains(&interval),
            "slice interval docs changed: {interval}"
        );
        let variance = format!(
            "/// too small to move by a whole lot places even slices. {TWAP_SLICE_SIZE_VARIANCE_BPS_MIN}, the default,\n    \
             /// places even slices. At most {TWAP_SLICE_SIZE_VARIANCE_BPS_MAX} (20 %).\n"
        );
        assert!(
            docs.contains(&variance),
            "slice size variance docs changed: {variance}"
        );
        assert_eq!(
            (TWAP_DURATION_MS_MIN, TWAP_SLICE_INTERVAL_MS_MIN),
            (1_000, 100)
        );
        assert_eq!(
            (
                TWAP_SLICE_SIZE_VARIANCE_BPS_MIN,
                TWAP_SLICE_SIZE_VARIANCE_BPS_MAX
            ),
            (0, 2_000)
        );
    }

    /// The POV limits are the contract's: the generated field docs state the
    /// same bounds, so a contract change that regenerates them breaks this.
    #[test]
    fn pov_limits_match_the_generated_contract_docs() {
        let docs = include_str!("../gen/buffa/triggers.v1.rs");
        let rate = format!(
            "/// Target participation rate in basis points (1 bp = 0.01%), from {POV_RATE_BPS_MIN}\n    \
             /// (1%) to {POV_RATE_BPS_MAX} (50%). Other values are rejected with\n"
        );
        assert!(docs.contains(&rate), "rate docs changed: {rate}");
        let duration = format!(
            "/// Duration in milliseconds from the POV's creation, from {POV_DURATION_MS_MIN} (1 minute)\n    \
             /// to {POV_DURATION_MS_MAX} (24 hours). Other values are rejected with\n"
        );
        assert!(
            docs.contains(&duration),
            "duration docs changed: {duration}"
        );
        assert_eq!(
            (
                POV_RATE_BPS_MIN,
                POV_RATE_BPS_MAX,
                POV_DURATION_MS_MIN,
                POV_DURATION_MS_MAX
            ),
            (100, 5_000, 60_000, 86_400_000)
        );
    }

    /// A POV is sent as `TriggerIntent.pov`: its side, limit price, rate and
    /// duration, with the intent's quantity, client trigger ID, fee asset
    /// and self-trade prevention like any trigger. It has no execution of
    /// its own: every slice is an IOC limit order at the limit price.
    #[test]
    fn pov_create_encodes_the_intent() {
        let client = client();
        let mut params = pov_create();
        params.fee_asset = Some(FeeAsset::Base);
        params.self_trade_prevention_mode = Some("expire_both".into());
        let req = client.triggers.encode_create_params(&params).unwrap();
        let intent = req.trigger.as_option().unwrap();
        assert_eq!(intent.symbol_id, 7);
        assert_eq!(intent.qty_scaled, 50_000_000);
        assert_eq!(intent.client_trigger_id, "pov-1");
        assert_eq!(intent.fee_asset, ProtoFeeAsset::Base);
        assert_eq!(
            intent.self_trade_prevention_mode,
            SelfTradePreventionMode::ExpireBoth
        );
        let pov = pov_strategy(&req);
        assert_eq!(pov.side, Side::Buy);
        assert_eq!(pov.limit_price_ticks, 65_000_000_000_000);
        assert_eq!(pov.participation_rate_bps, 1_000);
        assert_eq!(pov.duration_ms, 3_600_000);

        // An explicit IOC is the POV's own time in force.
        params.time_in_force = Some(CreateTimeInForce::Ioc);
        params.side = CreateSide::Sell;
        params.fee_asset = None;
        let req = client.triggers.encode_create_params(&params).unwrap();
        assert_eq!(pov_strategy(&req).side, Side::Sell);
        // The pov filters and the list filter send the contract's POV type.
        assert_eq!(
            trigger_type_to_proto(CreateTriggerType::Pov),
            TriggerType::POV
        );
    }

    /// The POV checks run in the contract's order: the limit price, then the
    /// rate, then the duration, each refused with the code the server
    /// answers. The bounds themselves are sent.
    #[test]
    fn pov_refuses_values_outside_the_contract() {
        let client = client();
        const LIMIT: &str = "ERROR_CODE_POV_LIMIT_PRICE_REQUIRED";
        const RATE: &str = "ERROR_CODE_POV_RATE_INVALID";
        const DURATION: &str = "ERROR_CODE_POV_DURATION_INVALID";
        let zero = crate::Price::from_ticks(0, Some("BTC-USDT".into())).unwrap();

        let mut params = pov_create();
        params.limit_price = None;
        // Missing everything: the limit price is named first.
        params.pov_participation_rate_bps = None;
        params.pov_duration_ms = None;
        expect_refusal(&client, &params, LIMIT, "limit_price", "no limit price");
        params.limit_price = Some(zero);
        expect_refusal(&client, &params, LIMIT, "limit_price", "zero limit price");
        // Then the rate, before the duration.
        params.limit_price = pov_create().limit_price;
        expect_refusal(&client, &params, RATE, "required", "no rate");
        for rate in [i32::MIN, -1, 0, 99, 5_001, i32::MAX] {
            params.pov_participation_rate_bps = Some(rate);
            expect_refusal(
                &client,
                &params,
                RATE,
                "pov_participation_rate_bps",
                &format!("rate {rate}"),
            );
        }
        params.pov_participation_rate_bps = Some(1_000);
        expect_refusal(&client, &params, DURATION, "required", "no duration");
        for duration in [i64::MIN, 0, 59_999, 86_400_001, i64::MAX] {
            params.pov_duration_ms = Some(duration);
            expect_refusal(
                &client,
                &params,
                DURATION,
                "pov_duration_ms",
                &format!("duration {duration}"),
            );
        }
        for (rate, duration) in [
            (100, 60_000),
            (5_000, 86_400_000),
            (100, 86_400_000),
            (5_000, 60_000),
        ] {
            params.pov_participation_rate_bps = Some(rate);
            params.pov_duration_ms = Some(duration);
            let req = client.triggers.encode_create_params(&params).unwrap();
            let pov = pov_strategy(&req);
            assert_eq!(
                (pov.participation_rate_bps, pov.duration_ms),
                (rate, duration)
            );
        }
        // A negative limit price never reaches the create: a `Price` cannot be
        // negative, so building one fails with the usual price error, as a
        // price that does not parse does.
        for text in [
            "-1",
            " -65000.5 ",
            "--1",
            "-1.0000000001",
            "abc",
            "- 1",
            "-\t1",
            "-",
        ] {
            assert!(
                matches!(
                    crate::Price::from_decimal_str(text, Some("BTC-USDT".into())),
                    Err(Error::Validation(_))
                ),
                "{text:?}"
            );
        }
        assert!(matches!(
            crate::Price::from_ticks(-1, Some("BTC-USDT".into())),
            Err(Error::Validation(_))
        ));
        // A price for another market keeps its own refusal.
        params.limit_price =
            Some(crate::Price::from_decimal_str("65000", Some("ETH-USDT".into())).unwrap());
        assert!(
            matches!(
                client.triggers.encode_create_params(&params),
                Err(Error::Validation(message)) if message.contains("ETH-USDT")
            ),
            "a price bound to another market"
        );
    }

    /// Options a POV does not take are refused before sending, never
    /// dropped: a POV places limit IOC slices at its limit price, so a
    /// market order type, another time in force, post-only and a slippage
    /// cap are refused, as are a trigger price and its source. The POV
    /// settings apply to a POV only.
    #[test]
    fn pov_refuses_options_it_does_not_take() {
        let client = client();
        let btc = || crate::Price::from_decimal_str("64000", Some("BTC-USDT".into())).unwrap();
        type Edit = fn(&mut CreateTriggerParams);
        // The contract's code where it names the mistake; an option a POV
        // has no field for stays a validation error.
        const TIF: Option<&str> = Some("ERROR_CODE_INVALID_TIME_IN_FORCE");
        let cases: [(&str, Option<&str>, Edit); 11] = [
            ("order_type=market", None, |p| {
                p.order_type = CreateOrderType::Market
            }),
            ("time_in_force", TIF, |p| {
                p.time_in_force = Some(CreateTimeInForce::Gtc)
            }),
            ("time_in_force", TIF, |p| {
                p.time_in_force = Some(CreateTimeInForce::Fok)
            }),
            ("time_in_force", TIF, |p| {
                p.time_in_force = Some(CreateTimeInForce::Gtd)
            }),
            ("post_only", Some("ERROR_CODE_INVALID_ORDER_FLAGS"), |p| {
                p.post_only = true
            }),
            ("max_slippage_ticks", None, |p| {
                p.max_slippage_ticks = Some(5)
            }),
            ("max_slippage_bps", None, |p| p.max_slippage_bps = Some(5)),
            ("trigger_price_source", None, |p| {
                p.trigger_price_source = Some("last".into())
            }),
            ("twap_duration_ms", None, |p| {
                p.twap_duration_ms = Some(60_000)
            }),
            ("twap_jitter_enabled", None, |p| {
                p.twap_jitter_enabled = Some(false)
            }),
            ("twap_slice_size_variance_bps", None, |p| {
                p.twap_slice_size_variance_bps = Some(0)
            }),
        ];
        for (mention, code, edit) in cases {
            let mut params = pov_create();
            edit(&mut params);
            let err = client.triggers.encode_create_params(&params).unwrap_err();
            match code {
                Some(code) => assert!(is_coded(&err, code), "{mention}: {err:?}"),
                None => assert!(matches!(err, Error::Validation(_)), "{mention}: {err:?}"),
            }
            assert!(err.to_string().contains(mention), "{mention}: {err}");
        }
        let mut params = pov_create();
        params.trigger_price = Some(btc());
        assert!(matches!(
            client.triggers.encode_create_params(&params),
            Err(Error::Validation(message)) if message.contains("trigger_price")
        ));
        for (kind, mut params) in [
            ("twap", twap_create(CreateOrderType::Market)),
            ("ladder", ladder_create()),
            ("stop", market_stop(CreateSide::Sell)),
        ] {
            params.pov_participation_rate_bps = Some(1_000);
            assert!(
                matches!(
                    client.triggers.encode_create_params(&params),
                    Err(Error::Validation(message))
                        if message == "pov_participation_rate_bps applies only to pov"
                ),
                "{kind}"
            );
            params.pov_participation_rate_bps = None;
            params.pov_duration_ms = Some(3_600_000);
            assert!(
                matches!(
                    client.triggers.encode_create_params(&params),
                    Err(Error::Validation(message))
                        if message == "pov_duration_ms applies only to pov"
                ),
                "{kind}"
            );
        }
    }

    /// A client trigger ID is 1 to 36 bytes of UTF-8 without NUL: the
    /// contract's rule, which the generated field docs state. It is sent
    /// exactly as given, never trimmed.
    #[test]
    fn client_trigger_id_follows_the_contract_rule_and_is_sent_as_given() {
        let docs = include_str!("../gen/buffa/triggers.v1.rs");
        let rule = format!(
            "/// Use 1 to {CLIENT_TRIGGER_ID_MAX_BYTES} bytes of UTF-8 without NUL (U+0000). Empty IDs, longer IDs\n"
        );
        assert!(
            docs.contains(&rule),
            "client_trigger_id docs changed: {rule}"
        );
        let client = client();
        for id in [
            "x".repeat(36),
            " padded ".to_owned(),
            " ".to_owned(),
            "tp #1 \u{e9}t\u{e9}".to_owned(),
            "\u{6b62}".repeat(12),
            "tab\there\u{1}\u{7f}".to_owned(),
            "\u{fffd}".to_owned(),
        ] {
            let mut params = market_stop(CreateSide::Sell);
            params.client_trigger_id = id.clone();
            let wire = client
                .triggers
                .encode_create_params(&params)
                .unwrap_or_else(|err| panic!("{id:?}: {err}"));
            assert_eq!(wire.trigger.as_option().unwrap().client_trigger_id, id);
        }
        // NUL is refused with the code the length check raises.
        for id in ["\0", "tp\0", "\0tp-1", &format!("{}\0", "x".repeat(35))] {
            let mut params = market_stop(CreateSide::Sell);
            params.client_trigger_id = id.to_owned();
            let err = client
                .triggers
                .encode_create_params(&params)
                .expect_err("a client trigger ID with NUL");
            assert!(
                matches!(&err, Error::Api { code, message, .. }
                    if code == codes::CLIENT_TRIGGER_ID_INVALID
                        && message == "client_trigger_id must not contain NUL (U+0000)"),
                "{id:?}: {err:?}"
            );
        }
    }

    /// The contract's `LadderTrigger` creates 2 to 100 orders, which its
    /// generated message docs state: a contract change that regenerates them
    /// breaks this.
    #[test]
    fn ladder_levels_limits_match_the_generated_contract_docs() {
        let docs = include_str!("../gen/buffa/triggers.v1.rs");
        let levels = format!(
            "/// LadderTrigger creates {LADDER_LEVELS_MIN} to {LADDER_LEVELS_MAX} limit GTC \
             orders together."
        );
        assert!(
            docs.contains(&levels),
            "ladder levels docs changed: {levels}"
        );
        assert_eq!((LADDER_LEVELS_MIN, LADDER_LEVELS_MAX), (2, 100));
    }

    /// A TWAP's jitter and slice size variance are sent as given; a variance
    /// outside 0 to 2000 is refused before sending with
    /// `ERROR_CODE_TWAP_SIZE_VARIANCE_INVALID`, after the duration and
    /// interval, as the server's shape check orders them.
    #[test]
    fn twap_jitter_and_slice_size_variance() {
        let client = client();
        let encoded = |params: &CreateTriggerParams| {
            let req = client.triggers.encode_create_params(params).unwrap();
            let Some(trigger_intent::Strategy::Twap(twap)) =
                req.trigger.as_option().and_then(|t| t.strategy.as_ref())
            else {
                panic!("expected twap strategy");
            };
            (twap.jitter_enabled, twap.slice_size_variance_bps)
        };
        let params = twap_create(CreateOrderType::Market);
        assert_eq!(encoded(&params), (false, 0), "left out");
        for (jitter, variance) in [(true, 0), (true, 1), (false, 1_999), (true, 2_000)] {
            let mut params = twap_create(CreateOrderType::Limit);
            params.twap_jitter_enabled = Some(jitter);
            params.twap_slice_size_variance_bps = Some(variance);
            assert_eq!(encoded(&params), (jitter, variance), "{jitter}/{variance}");
        }
        const VARIANCE: &str = "ERROR_CODE_TWAP_SIZE_VARIANCE_INVALID";
        for variance in [2_001, -1, i32::MIN, i32::MAX] {
            let mut params = twap_create(CreateOrderType::Market);
            params.twap_slice_size_variance_bps = Some(variance);
            expect_refusal(
                &client,
                &params,
                VARIANCE,
                "twap_slice_size_variance_bps",
                &format!("variance {variance}"),
            );
        }
        // The window is refused first, as the server checks it first.
        let mut params = twap_create(CreateOrderType::Market);
        params.twap_slice_size_variance_bps = Some(2_001);
        params.twap_duration_ms = Some(999);
        expect_refusal(
            &client,
            &params,
            "ERROR_CODE_TWAP_DURATION_INVALID",
            "twap_duration_ms",
            "duration first",
        );
        params.twap_duration_ms = Some(60_000);
        params.twap_slice_interval_ms = Some(99);
        expect_refusal(
            &client,
            &params,
            "ERROR_CODE_TWAP_INTERVAL_INVALID",
            "twap_slice_interval_ms",
            "interval first",
        );
    }

    /// A TWAP that would plan more than 1,000,000 slices (its duration
    /// divided by its interval, rounded up) is refused before sending with
    /// `ERROR_CODE_TWAP_INTERVAL_INVALID`, as the exchange refuses it; one of
    /// exactly 1,000,000 is sent. The variance is checked first, as the
    /// server's shape check comes first.
    #[test]
    fn twap_refuses_more_than_a_million_slices() {
        let client = client();
        for (duration, interval) in [(100_000_000, 100), (999_999_999, 1_000)] {
            let mut params = twap_create(CreateOrderType::Market);
            params.twap_duration_ms = Some(duration);
            params.twap_slice_interval_ms = Some(interval);
            assert!(
                client.triggers.encode_create_params(&params).is_ok(),
                "{duration}/{interval} plans at most 1,000,000 slices"
            );
        }
        for (duration, interval) in [(100_000_001, 100), (1_000_000_001, 1_000), (i64::MAX, 100)] {
            let mut params = twap_create(CreateOrderType::Market);
            params.twap_duration_ms = Some(duration);
            params.twap_slice_interval_ms = Some(interval);
            expect_refusal(
                &client,
                &params,
                "ERROR_CODE_TWAP_INTERVAL_INVALID",
                "1,000,000 slices",
                &format!("{duration}/{interval}"),
            );
        }
        let mut params = twap_create(CreateOrderType::Market);
        params.twap_duration_ms = Some(100_000_001);
        params.twap_slice_interval_ms = Some(100);
        params.twap_slice_size_variance_bps = Some(2_001);
        expect_refusal(
            &client,
            &params,
            "ERROR_CODE_TWAP_SIZE_VARIANCE_INVALID",
            "twap_slice_size_variance_bps",
            "variance first",
        );
    }

    /// A TWAP duration or slice interval the contract refuses is refused
    /// before sending: duration at least 1000, slice interval at least 100
    /// and no longer than the duration.
    #[test]
    fn twap_refuses_values_outside_the_contract() {
        let client = client();
        const DURATION: &str = "ERROR_CODE_TWAP_DURATION_INVALID";
        const INTERVAL: &str = "ERROR_CODE_TWAP_INTERVAL_INVALID";
        for (duration, interval, code, mention) in [
            (500, 100, DURATION, "twap_duration_ms"),
            (0, 100, DURATION, "twap_duration_ms"),
            (-1000, 100, DURATION, "twap_duration_ms"),
            (999, 100, DURATION, "twap_duration_ms"),
            (60_000, 0, INTERVAL, "twap_slice_interval_ms"),
            (60_000, -5, INTERVAL, "twap_slice_interval_ms"),
            (60_000, 99, INTERVAL, "twap_slice_interval_ms"),
            (1_000, 1_001, INTERVAL, "must not exceed"),
        ] {
            let mut params = twap_create(CreateOrderType::Market);
            params.twap_duration_ms = Some(duration);
            params.twap_slice_interval_ms = Some(interval);
            expect_refusal(
                &client,
                &params,
                code,
                mention,
                &format!("{duration}/{interval}"),
            );
        }
        let mut params = twap_create(CreateOrderType::Market);
        params.twap_duration_ms = None;
        expect_refusal(&client, &params, DURATION, "required", "no duration");
        let mut params = twap_create(CreateOrderType::Market);
        params.twap_slice_interval_ms = None;
        expect_refusal(&client, &params, INTERVAL, "required", "no interval");
        for (duration, interval) in [
            (60_000, 1_000),
            (1_000, 100),
            (1_000, 1_000),
            (100_000_000, 100),
            (i64::MAX, i64::MAX / 1_000_000 + 1),
            (i64::MAX, i64::MAX),
        ] {
            let mut params = twap_create(CreateOrderType::Market);
            params.twap_duration_ms = Some(duration);
            params.twap_slice_interval_ms = Some(interval);
            let req = client.triggers.encode_create_params(&params).unwrap();
            let Some(trigger_intent::Strategy::Twap(twap)) =
                req.trigger.as_option().and_then(|t| t.strategy.as_ref())
            else {
                panic!("expected twap strategy");
            };
            assert_eq!(
                (twap.duration_ms, twap.slice_interval_ms),
                (duration, interval)
            );
        }
    }

    /// A trigger field refused before sending carries the contract's code for
    /// the same mistake, without a violation. Shape refusals no code names stay
    /// validation errors.
    #[test]
    fn trigger_field_refusals_carry_the_server_codes() {
        let client = client();
        let btc =
            |text: &str| crate::Price::from_decimal_str(text, Some("BTC-USDT".into())).unwrap();
        let zero_price = || crate::Price::from_ticks(0, Some("BTC-USDT".into())).unwrap();
        let mut cases: Vec<(&str, CreateTriggerParams, &str)> = Vec::new();

        let mut p = market_stop(CreateSide::Sell);
        p.client_trigger_id = String::new();
        cases.push((
            "empty client_trigger_id",
            p,
            "ERROR_CODE_CLIENT_TRIGGER_ID_INVALID",
        ));
        let mut p = market_stop(CreateSide::Sell);
        p.client_trigger_id = "x".repeat(37);
        cases.push((
            "long client_trigger_id",
            p,
            "ERROR_CODE_CLIENT_TRIGGER_ID_INVALID",
        ));
        let mut p = market_stop(CreateSide::Sell);
        // 13 three-byte characters: 39 bytes.
        p.client_trigger_id = "\u{6b62}".repeat(13);
        cases.push((
            "39-byte client_trigger_id",
            p,
            "ERROR_CODE_CLIENT_TRIGGER_ID_INVALID",
        ));
        let mut p = market_stop(CreateSide::Sell);
        p.qty = crate::Quantity::from_scaled(
            0,
            Some(8),
            crate::types::QuantityDomain::OrderBase,
            Some("BTC-USDT".into()),
            Some(7),
        )
        .unwrap();
        cases.push(("zero qty", p, "ERROR_CODE_TRIGGER_QTY_INVALID"));
        let mut p = market_stop(CreateSide::Sell);
        p.fee_asset = Some(FeeAsset::Base);
        cases.push(("sell with base fee", p, "ERROR_CODE_FEE_ASSET_NOT_ALLOWED"));
        let mut p = trailing_create(None);
        p.fee_asset = Some(FeeAsset::Base);
        cases.push((
            "sell trailing with base fee",
            p,
            "ERROR_CODE_FEE_ASSET_NOT_ALLOWED",
        ));
        let mut p = twap_create(CreateOrderType::Market);
        p.fee_asset = Some(FeeAsset::Base);
        cases.push((
            "sell twap with base fee",
            p,
            "ERROR_CODE_FEE_ASSET_NOT_ALLOWED",
        ));
        let mut p = market_stop(CreateSide::Sell);
        p.trigger_price = None;
        cases.push(("no trigger price", p, "ERROR_CODE_TRIGGER_PRICE_INVALID"));
        let mut p = market_stop(CreateSide::Sell);
        p.trigger_price = Some(zero_price());
        cases.push(("zero trigger price", p, "ERROR_CODE_TRIGGER_PRICE_INVALID"));
        let mut p = market_stop(CreateSide::Sell);
        p.order_type = CreateOrderType::Limit;
        cases.push(("limit child without price", p, "ERROR_CODE_BAD_PRICE"));
        let mut p = market_stop(CreateSide::Sell);
        p.max_slippage_ticks = Some(0);
        cases.push((
            "zero child tick cap",
            p,
            "ERROR_CODE_SLIPPAGE_TICKS_INVALID",
        ));
        let mut p = market_stop(CreateSide::Buy);
        p.max_slippage_bps = Some(10_001);
        cases.push((
            "child bps above 10000",
            p,
            "ERROR_CODE_SLIPPAGE_BPS_INVALID",
        ));
        let mut p = market_stop(CreateSide::Buy);
        p.max_slippage_bps = Some(0);
        cases.push(("zero child bps", p, "ERROR_CODE_SLIPPAGE_BPS_INVALID"));
        let mut p = market_stop(CreateSide::Sell);
        p.max_slippage_bps = Some(10_000);
        cases.push(("sell child bps 10000", p, "ERROR_CODE_MAX_SLIPPAGE_INVALID"));
        let mut p = trailing_create(None);
        p.trailing_distance_bps = None;
        cases.push((
            "no trailing distance",
            p,
            "ERROR_CODE_TRAILING_DISTANCE_INVALID",
        ));
        let mut p = trailing_create(None);
        p.trailing_distance_bps = Some(10_001);
        cases.push((
            "trailing bps above 10000",
            p,
            "ERROR_CODE_TRAILING_DISTANCE_INVALID",
        ));
        let mut p = trailing_create(None);
        p.trailing_distance_bps = None;
        p.trailing_distance_ticks = Some(0);
        cases.push((
            "zero trailing ticks",
            p,
            "ERROR_CODE_TRAILING_DISTANCE_INVALID",
        ));
        cases.push((
            "trailing bps cap 10000",
            trailing_create(Some(10_000)),
            "ERROR_CODE_MAX_SLIPPAGE_INVALID",
        ));
        cases.push((
            "trailing bps cap 10001",
            trailing_create(Some(10_001)),
            "ERROR_CODE_MAX_SLIPPAGE_INVALID",
        ));
        let mut p = trailing_create(None);
        p.max_slippage_ticks = Some(-1);
        cases.push((
            "negative trailing tick cap",
            p,
            "ERROR_CODE_SLIPPAGE_TICKS_INVALID",
        ));
        let mut p = trailing_create(None);
        p.side = CreateSide::Buy;
        p.limit_price = Some(zero_price());
        // The wire reads a maximum of 0 as none, which a buy requires.
        cases.push((
            "zero buy trailing maximum",
            p,
            "ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT",
        ));
        let mut p = twap_create(CreateOrderType::Market);
        p.max_slippage_bps = Some(10_000);
        cases.push((
            "selling twap bps 10000",
            p,
            "ERROR_CODE_MAX_SLIPPAGE_INVALID",
        ));
        let mut p = twap_create(CreateOrderType::Limit);
        p.limit_price = None;
        cases.push(("twap limit slice without price", p, "ERROR_CODE_BAD_PRICE"));
        let mut p = ladder_create();
        p.ladder_price_max = Some(btc("48000"));
        cases.push((
            "ladder max not above min",
            p,
            "ERROR_CODE_TRIGGER_PRICE_INVALID",
        ));
        let mut p = ladder_create();
        p.ladder_price_min = None;
        cases.push(("ladder without min", p, "ERROR_CODE_TRIGGER_PRICE_INVALID"));
        let mut p = ladder_create();
        p.ladder_price_min = Some(zero_price());
        cases.push(("ladder zero min", p, "ERROR_CODE_TRIGGER_PRICE_INVALID"));
        let mut p = ladder_create();
        p.ladder_levels = None;
        cases.push((
            "ladder without levels",
            p,
            "ERROR_CODE_LADDER_LEVELS_INVALID",
        ));
        for (label, params, code) in cases {
            expect_refusal(&client, &params, code, "", label);
        }

        // A buy's missing maximum, and a sell's maximum, carry the
        // contract's codes for them.
        let mut buy_without_maximum = trailing_create(None);
        buy_without_maximum.side = CreateSide::Buy;
        expect_refusal(
            &client,
            &buy_without_maximum,
            "ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT",
            "requires limit_price",
            "buy trailing without maximum",
        );
        let mut sell_with_maximum = trailing_create(None);
        sell_with_maximum.limit_price = Some(btc("50000"));
        expect_refusal(
            &client,
            &sell_with_maximum,
            "ERROR_CODE_TRAILING_LIMIT_PRICE_BUY_ONLY",
            "only valid for a buy trailing_stop",
            "sell trailing with maximum",
        );

        // Both members of a oneof the wire cannot carry: a shape refusal no
        // code names keeps Error::Validation.
        let mut both = trailing_create(None);
        both.trailing_distance_ticks = Some(5);
        both.trailing_distance_bps = Some(5);
        let err = client.triggers.encode_create_params(&both).unwrap_err();
        assert!(
            matches!(err, Error::Validation(_)),
            "both trailing distances: {err:?}"
        );

        // A buy may select the base fee asset; the pair's
        // allow_buy_fee_from_base is the server's to check.
        let mut buy = market_stop(CreateSide::Buy);
        buy.fee_asset = Some(FeeAsset::Base);
        client.triggers.encode_create_params(&buy).unwrap();
    }

    /// A modify refuses the same fields with the same codes; its caps may be
    /// 0, which clears them.
    #[test]
    fn trigger_modify_refusals_carry_the_server_codes() {
        let client = client();
        let base = ModifyTriggerParams {
            trigger_id: "trg_2".into(),
            subaccount_id: SubAccountScope::Default,
            symbol: Some("BTC-USDT".into()),
            symbol_id: None,
            trigger_price: None,
            activation_price: None,
            trailing_distance_ticks: None,
            trailing_distance_bps: None,
            max_slippage_ticks: None,
            max_slippage_bps: None,
        };
        for (label, params, code) in [
            (
                "zero trailing ticks",
                ModifyTriggerParams {
                    trailing_distance_ticks: Some(0),
                    ..base.clone()
                },
                "ERROR_CODE_TRAILING_DISTANCE_INVALID",
            ),
            (
                "zero trailing bps",
                ModifyTriggerParams {
                    trailing_distance_bps: Some(0),
                    ..base.clone()
                },
                "ERROR_CODE_TRAILING_DISTANCE_INVALID",
            ),
            (
                "negative tick cap",
                ModifyTriggerParams {
                    max_slippage_ticks: Some(-1),
                    ..base.clone()
                },
                "ERROR_CODE_SLIPPAGE_TICKS_INVALID",
            ),
            (
                "negative bps cap",
                ModifyTriggerParams {
                    max_slippage_bps: Some(-1),
                    ..base.clone()
                },
                "ERROR_CODE_SLIPPAGE_BPS_INVALID",
            ),
        ] {
            match client.triggers.encode_modify_params(&params) {
                Err(Error::Api {
                    code: got,
                    violations,
                    ..
                }) => {
                    assert_eq!(got, code, "{label}");
                    // The field's violation; see
                    // modify_and_oco_refusals_carry_the_fields_violation.
                    assert_eq!(violations.len(), 1, "{label}");
                }
                other => panic!("{label}: expected {code}, got {other:?}"),
            }
        }
        let cleared = ModifyTriggerParams {
            max_slippage_ticks: Some(0),
            ..base
        };
        client.triggers.encode_modify_params(&cleared).unwrap();
    }

    /// Every way of writing a zero price: decimal `"0"` and `"0.00"`, and 0
    /// ticks.
    fn zero_prices() -> Vec<(&'static str, crate::Price)> {
        vec![
            ("decimal 0", btc_price("0")),
            ("decimal 0.00", btc_price("0.00")),
            (
                "0 ticks",
                crate::Price::from_ticks(0, Some("BTC-USDT".into())).unwrap(),
            ),
        ]
    }

    /// The contract's trigger, child limit, activation and ladder prices are
    /// positive (`gt: 0`): a zero one on create is refused before sending
    /// with the field's server code and a message naming it, in every input
    /// form. It was encoded as an unset price (a trailing stop with no
    /// activation, a limit child with no price).
    #[test]
    fn create_refuses_a_zero_price_in_every_form() {
        let client = client();
        for (form, zero) in zero_prices() {
            let mut cases: Vec<(&str, CreateTriggerParams, &str, &str)> = Vec::new();
            for tif in [
                None,
                Some(CreateTimeInForce::Gtc),
                Some(CreateTimeInForce::Ioc),
                Some(CreateTimeInForce::Fok),
            ] {
                let mut p = create_params(
                    crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7))
                        .unwrap(),
                    btc_price("49000"),
                    zero.clone(),
                );
                p.time_in_force = tif;
                cases.push(("stop limit child", p, "ERROR_CODE_BAD_PRICE", "limit_price"));
            }
            let mut p = market_stop(CreateSide::Sell);
            p.trigger_price = Some(zero.clone());
            cases.push((
                "stop trigger",
                p,
                "ERROR_CODE_TRIGGER_PRICE_INVALID",
                "trigger_price",
            ));
            let mut p = market_stop(CreateSide::Sell);
            p.trigger_type = CreateTriggerType::TakeProfit;
            p.trigger_price = Some(zero.clone());
            cases.push((
                "take-profit trigger",
                p,
                "ERROR_CODE_TRIGGER_PRICE_INVALID",
                "trigger_price",
            ));
            let mut p = twap_create(CreateOrderType::Limit);
            p.limit_price = Some(zero.clone());
            cases.push(("twap limit", p, "ERROR_CODE_BAD_PRICE", "limit_price"));
            let mut p = trailing_create(None);
            p.activation_price = Some(zero.clone());
            cases.push((
                "trailing activation",
                p,
                "ERROR_CODE_TRIGGER_ACTIVATION_PRICE_INVALID",
                "activation_price",
            ));
            let mut p = trailing_create(None);
            p.side = CreateSide::Buy;
            p.limit_price = Some(zero.clone());
            // The wire reads a maximum of 0 as none, which a buy requires.
            cases.push((
                "buy trailing maximum",
                p,
                "ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT",
                "limit_price",
            ));
            let mut p = ladder_create();
            p.ladder_price_min = Some(zero.clone());
            cases.push((
                "ladder min",
                p,
                "ERROR_CODE_TRIGGER_PRICE_INVALID",
                "ladder_price_min",
            ));
            let mut p = ladder_create();
            p.ladder_price_max = Some(zero.clone());
            cases.push((
                "ladder max",
                p,
                "ERROR_CODE_TRIGGER_PRICE_INVALID",
                "ladder_price_max",
            ));
            for (label, params, code, field) in cases {
                expect_refusal(&client, &params, code, field, &format!("{label} {form}"));
            }

            for (leg, mut p) in [("take_profit", sell_oco()), ("stop_loss", sell_oco())] {
                if leg == "take_profit" {
                    p.take_profit.limit_price = Some(zero.clone());
                } else {
                    p.stop_loss = OcoLegParams::limit(btc_price("49000"), zero.clone());
                }
                match client.triggers.encode_create_oco_params(&p) {
                    Err(Error::Api { code, message, .. }) => {
                        assert_eq!(code, "ERROR_CODE_BAD_PRICE", "{leg} {form}: {message}");
                        assert!(
                            message.contains(&format!("{leg} limit_price must be positive")),
                            "{leg} {form}: {message}"
                        );
                    }
                    other => panic!("OCO {leg} limit {form}: expected a refusal, got {other:?}"),
                }
            }
        }
        // A positive price still encodes.
        let mut p = trailing_create(None);
        p.activation_price = Some(btc_price("50000"));
        let wire = client.triggers.encode_create_params(&p).unwrap();
        match wire.trigger.as_option().unwrap().strategy.as_ref() {
            Some(trigger_intent::Strategy::TrailingStop(t)) => {
                assert_eq!(t.activation_price_ticks, 50_000_000_000_000)
            }
            other => panic!("expected a trailing stop, got {other:?}"),
        }
    }

    /// A modify's trigger price is positive (`gt: 0`) and its trailing
    /// distance in ticks too, as at create; its activation price takes 0,
    /// which clears it.
    #[test]
    fn modify_refuses_a_zero_trigger_price_and_distance_but_clears_activation_with_zero() {
        let client = client();
        for (form, zero) in zero_prices() {
            let params = ModifyTriggerParams {
                trigger_price: Some(zero.clone()),
                ..modify_params(None, None)
            };
            match client.triggers.encode_modify_params(&params) {
                Err(Error::Api { code, message, .. }) => {
                    assert_eq!(code, "ERROR_CODE_TRIGGER_PRICE_INVALID", "{form}");
                    assert!(message.contains("trigger_price"), "{form}: {message}");
                }
                other => panic!("modify trigger_price {form}: expected a refusal, got {other:?}"),
            }
            let cleared = client
                .triggers
                .encode_modify_params(&modify_params(None, Some(zero.clone())))
                .unwrap_or_else(|err| panic!("activation {form}: {err}"));
            assert_eq!(cleared.activation_price_ticks, Some(0), "{form}");
        }
        for ticks in [0, -5, i64::MIN] {
            let params = ModifyTriggerParams {
                trailing_distance_ticks: Some(ticks),
                ..modify_params(None, None)
            };
            match client.triggers.encode_modify_params(&params) {
                Err(Error::Api { code, .. }) => {
                    assert_eq!(code, "ERROR_CODE_TRAILING_DISTANCE_INVALID", "{ticks}")
                }
                other => {
                    panic!("trailing_distance_ticks {ticks}: expected a refusal, got {other:?}")
                }
            }
        }
        let sent = client
            .triggers
            .encode_modify_params(&ModifyTriggerParams {
                trailing_distance_ticks: Some(1),
                trigger_price: Some(btc_price("48000")),
                ..modify_params(None, None)
            })
            .unwrap();
        assert_eq!(
            sent.trailing_distance,
            Some(modify_trigger_request::TrailingDistance::TrailingDistanceTicks(1))
        );
        assert_eq!(sent.trigger_price_ticks, Some(48_000_000_000_000));
    }

    /// Ladder levels the contract refuses (outside 2..=100) are refused
    /// before sending.
    #[test]
    fn ladder_refuses_levels_outside_the_contract() {
        let client = client();
        for levels in [1, 0, 101, -3, i32::MAX] {
            let mut params = ladder_create();
            params.ladder_levels = Some(levels);
            expect_refusal(
                &client,
                &params,
                "ERROR_CODE_LADDER_LEVELS_INVALID",
                "ladder_levels",
                &levels.to_string(),
            );
        }
        for levels in [2, 3, 99, 100] {
            let mut params = ladder_create();
            params.ladder_levels = Some(levels);
            let req = client.triggers.encode_create_params(&params).unwrap();
            let Some(trigger_intent::Strategy::Ladder(ladder)) =
                req.trigger.as_option().and_then(|t| t.strategy.as_ref())
            else {
                panic!("expected ladder strategy");
            };
            let Some(ladder_trigger::Prices::Range(range)) = &ladder.prices else {
                panic!("expected a ladder range");
            };
            assert_eq!(range.levels, levels);
        }
    }

    fn ladder_strategy(client: &crate::Client, params: &CreateTriggerParams) -> LadderTrigger {
        let req = client.triggers.encode_create_params(params).unwrap();
        match req.trigger.as_option().and_then(|t| t.strategy.as_ref()) {
            Some(trigger_intent::Strategy::Ladder(ladder)) => (**ladder).clone(),
            other => panic!("expected ladder strategy, got {other:?}"),
        }
    }

    /// A range ladder sends its bounds and levels in `range`, and each size
    /// distribution its own value, with the ratio or weights only it takes.
    #[test]
    fn ladder_sends_its_range_and_its_distribution() {
        let client = client();
        let params = ladder_create();
        let ladder = ladder_strategy(&client, &params);
        let Some(ladder_trigger::Prices::Range(range)) = &ladder.prices else {
            panic!("expected a ladder range");
        };
        assert_eq!(
            (range.price_min_ticks, range.price_max_ticks, range.levels),
            (48_000_000_000_000, 49_000_000_000_000, 4)
        );
        assert_eq!(ladder.side, Side::Sell);
        for (distribution, wire, ratio, weights) in [
            (
                LadderSizeDistribution::Even,
                LadderDistribution::EVEN,
                None,
                vec![],
            ),
            (
                LadderSizeDistribution::LinearIncreasing,
                LadderDistribution::LINEAR_INCREASING,
                None,
                vec![],
            ),
            (
                LadderSizeDistribution::LinearDecreasing,
                LadderDistribution::LINEAR_DECREASING,
                None,
                vec![],
            ),
            (
                LadderSizeDistribution::Exponential { ratio_bps: 5_000 },
                LadderDistribution::EXPONENTIAL,
                Some(5_000),
                vec![],
            ),
            (
                LadderSizeDistribution::Custom {
                    weights_bps: vec![1_000, 2_000, 3_000, 4_000],
                },
                LadderDistribution::CUSTOM,
                None,
                vec![1_000, 2_000, 3_000, 4_000],
            ),
        ] {
            let mut params = ladder_create();
            params.ladder_distribution = Some(distribution);
            let ladder = ladder_strategy(&client, &params);
            assert_eq!(ladder.size_distribution, wire);
            assert_eq!((ladder.ratio_bps, ladder.weights_bps), (ratio, weights));
        }
    }

    /// A ladder with individual prices sends them in `custom_prices`. It
    /// takes 2 to 100 positive prices increasing strictly, as the server
    /// does, with its codes, and never a range beside them.
    #[test]
    fn ladder_sends_custom_prices_and_refuses_what_the_server_refuses() {
        let client = client();
        let px = |p: &str| crate::Price::from_decimal_str(p, Some("BTC-USDT".into())).unwrap();
        let custom = |prices: &[&str]| {
            let mut params = ladder_create();
            params.ladder_price_min = None;
            params.ladder_price_max = None;
            params.ladder_levels = None;
            params.ladder_prices = Some(prices.iter().map(|p| px(p)).collect());
            params
        };
        let mut params = custom(&["48000", "48500", "49100"]);
        params.ladder_distribution = Some(LadderSizeDistribution::Custom {
            weights_bps: vec![5_000, 3_000, 2_000],
        });
        let ladder = ladder_strategy(&client, &params);
        let Some(ladder_trigger::Prices::CustomPrices(prices)) = &ladder.prices else {
            panic!("expected custom prices");
        };
        assert_eq!(
            prices.price_ticks,
            vec![48_000_000_000_000, 48_500_000_000_000, 49_100_000_000_000]
        );
        assert_eq!(ladder.weights_bps, vec![5_000, 3_000, 2_000]);

        expect_refusal(
            &client,
            &custom(&["48000"]),
            "ERROR_CODE_LADDER_LEVELS_INVALID",
            "ladder_prices has 1 prices",
            "one price",
        );
        let many: Vec<String> = (1..=101).map(|i| format!("{}", 48_000 + i)).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        expect_refusal(
            &client,
            &custom(&many),
            "ERROR_CODE_LADDER_LEVELS_INVALID",
            "ladder_prices has 101 prices",
            "101 prices",
        );
        expect_refusal(
            &client,
            &custom(&["48000", "48000"]),
            "ERROR_CODE_TRIGGER_PRICE_INVALID",
            "ladder_prices[1] must be above",
            "repeated price",
        );
        expect_refusal(
            &client,
            &custom(&["0", "48000"]),
            "ERROR_CODE_TRIGGER_PRICE_INVALID",
            "ladder_prices[0] must be positive",
            "zero price",
        );
        // Custom weights count one per price.
        let mut params = custom(&["48000", "49000"]);
        params.ladder_distribution = Some(LadderSizeDistribution::Custom {
            weights_bps: vec![10_000],
        });
        assert!(matches!(
            client.triggers.encode_create_params(&params),
            Err(Error::Validation(message)) if message.starts_with("ladder weights_bps ")
        ));
        // Both pricing forms, or no distribution, are refused uncoded.
        let mut both = custom(&["48000", "49000"]);
        both.ladder_levels = Some(2);
        assert!(matches!(
            client.triggers.encode_create_params(&both),
            Err(Error::Validation(message)) if message.contains("not both")
        ));
        let mut none = ladder_create();
        none.ladder_distribution = None;
        assert!(matches!(
            client.triggers.encode_create_params(&none),
            Err(Error::Validation(message)) if message.contains("ladder_distribution")
        ));
    }

    /// No trigger child has a GTD execution, so a selected Gtd is refused for
    /// every strategy instead of being sent as IOC or GTC.
    #[test]
    fn gtd_is_refused_for_every_trigger_strategy() {
        let client = client();
        let limit_stop = create_params(
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            crate::Price::from_decimal_str("49000", Some("BTC-USDT".into())).unwrap(),
            crate::Price::from_decimal_str("48950", Some("BTC-USDT".into())).unwrap(),
        );
        let cases = [
            ("market stop", market_stop(CreateSide::Sell)),
            ("limit stop", limit_stop),
            ("twap market", twap_create(CreateOrderType::Market)),
            ("twap limit", twap_create(CreateOrderType::Limit)),
            ("trailing stop", trailing_create(None)),
            ("ladder", ladder_create()),
        ];
        for (label, params) in cases {
            // Control: the strategy encodes without a time in force.
            client
                .triggers
                .encode_create_params(&params)
                .unwrap_or_else(|e| panic!("{label} without time_in_force: {e}"));
            let gtd = CreateTriggerParams {
                time_in_force: Some(CreateTimeInForce::Gtd),
                ..params
            };
            let err = client.triggers.encode_create_params(&gtd).unwrap_err();
            assert!(
                is_coded(&err, "ERROR_CODE_INVALID_TIME_IN_FORCE"),
                "{label} with Gtd: {err:?}"
            );
            assert!(err.to_string().contains("Gtd"), "{label}: {err}");
        }

        // The selections each strategy supports still encode.
        for (label, params, tif) in [
            (
                "market stop ioc",
                market_stop(CreateSide::Sell),
                CreateTimeInForce::Ioc,
            ),
            (
                "twap limit gtc",
                twap_create(CreateOrderType::Limit),
                CreateTimeInForce::Gtc,
            ),
            ("ladder gtc", ladder_create(), CreateTimeInForce::Gtc),
        ] {
            let params = CreateTriggerParams {
                time_in_force: Some(tif),
                ..params
            };
            client
                .triggers
                .encode_create_params(&params)
                .unwrap_or_else(|e| panic!("{label}: {e}"));
        }
    }

    /// A TWAP market child's tick cap is positive, as every other create-time
    /// tick cap is.
    #[test]
    fn twap_market_refuses_nonpositive_slippage_ticks() {
        let client = client();
        for ticks in [-5, 0] {
            let mut params = twap_create(CreateOrderType::Market);
            params.max_slippage_ticks = Some(ticks);
            expect_refusal(
                &client,
                &params,
                "ERROR_CODE_SLIPPAGE_TICKS_INVALID",
                "max_slippage_ticks",
                &format!("max_slippage_ticks={ticks}"),
            );
        }

        let mut params = twap_create(CreateOrderType::Market);
        params.max_slippage_ticks = Some(1);
        let req = client.triggers.encode_create_params(&params).unwrap();
        let Some(trigger_intent::Strategy::Twap(twap)) =
            req.trigger.as_option().and_then(|t| t.strategy.as_ref())
        else {
            panic!("expected twap strategy");
        };
        let Some(twap_trigger::Execution::MarketIoc(ioc)) = twap.execution.as_ref() else {
            panic!("expected market_ioc");
        };
        assert_eq!(
            ioc.max_slippage,
            Some(twap_market_ioc::MaxSlippage::MaxSlippageTicks(1))
        );

        // Controls: no cap sends none, and two caps are still refused.
        let params = twap_create(CreateOrderType::Market);
        client.triggers.encode_create_params(&params).unwrap();
        let mut both = twap_create(CreateOrderType::Market);
        both.max_slippage_ticks = Some(1);
        both.max_slippage_bps = Some(1);
        assert!(client.triggers.encode_create_params(&both).is_err());
    }

    fn btc_price(decimal: &str) -> crate::Price {
        crate::Price::from_decimal_str(decimal, Some("BTC-USDT".into())).unwrap()
    }

    /// A sell OCO over 0.1 BTC: a limit take-profit at 51000 (limit 50990)
    /// and a market stop-loss at 49000.
    fn sell_oco() -> CreateOcoParams {
        let mut params = CreateOcoParams::new(
            "BTC-USDT",
            CreateSide::Sell,
            crate::Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            OcoLegParams::limit(btc_price("51000"), btc_price("50990")),
            OcoLegParams::market(btc_price("49000")),
        );
        params.client_list_id = "oco-1".into();
        params
    }

    fn leg_execution(leg: &OcoLeg) -> Option<&risk_execution::Execution> {
        leg.child
            .as_option()
            .and_then(|child| child.execution.as_ref())
    }

    /// The contract does not support a mark price source on an OCO leg or
    /// decrement self-trade prevention on an OCO: both are refused before
    /// sending with the contract's code
    /// (`ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED`,
    /// `ERROR_CODE_STP_MODE_NOT_ALLOWED`), as a single trigger create refuses
    /// `mark`. `last`, `index` and the expire modes are sent.
    #[test]
    fn oco_create_refuses_mark_and_decrement_before_sending() {
        let client = client();
        for label in ["mark", "MARK"] {
            let mut tp = sell_oco();
            tp.take_profit.trigger_price_source = Some(label.into());
            let mut sl = sell_oco();
            sl.stop_loss.trigger_price_source = Some(label.into());
            for params in [tp, sl] {
                let err = client
                    .triggers
                    .encode_create_oco_params(&params)
                    .unwrap_err();
                assert!(
                    is_coded(&err, "ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED")
                        && err.to_string().contains("mark is not supported"),
                    "{label}: {err:?}"
                );
            }
        }
        for label in ["decrement", "Decrement"] {
            let mut params = sell_oco();
            params.self_trade_prevention_mode = Some(label.into());
            let err = client
                .triggers
                .encode_create_oco_params(&params)
                .unwrap_err();
            assert!(
                is_coded(&err, "ERROR_CODE_STP_MODE_NOT_ALLOWED")
                    && err
                        .to_string()
                        .contains("decrement is not supported on an OCO"),
                "{label}: {err:?}"
            );
        }
        for (label, source) in [
            ("last", TriggerPriceSource::LastPrice),
            ("index", TriggerPriceSource::IndexPrice),
        ] {
            let mut params = sell_oco();
            params.take_profit.trigger_price_source = Some(label.into());
            let wire = client.triggers.encode_create_oco_params(&params).unwrap();
            let oco = wire.oco.as_option().unwrap();
            assert_eq!(
                oco.take_profit.as_option().unwrap().trigger_price_source,
                source
            );
        }
        for (label, mode) in [
            ("expire_taker", SelfTradePreventionMode::ExpireTaker),
            ("expire_maker", SelfTradePreventionMode::ExpireMaker),
            ("expire_both", SelfTradePreventionMode::ExpireBoth),
        ] {
            let mut params = sell_oco();
            params.self_trade_prevention_mode = Some(label.into());
            let wire = client.triggers.encode_create_oco_params(&params).unwrap();
            assert_eq!(
                wire.oco.as_option().unwrap().self_trade_prevention_mode,
                mode
            );
        }
    }

    #[test]
    fn oco_create_encodes_the_intent_and_both_legs() {
        let client = client();
        let mut params = sell_oco();
        params.client_list_id = "tp-sl:btc/2026-11-15_1".into();
        params.stop_loss.trigger_price_source = Some("index".into());
        params.self_trade_prevention_mode = Some("expire_taker".into());
        params.subaccount_id = SubAccountScope::Id(12);
        let wire = client.triggers.encode_create_oco_params(&params).unwrap();
        assert_eq!(wire.subaccount_id, Some(12));
        let oco = wire.oco.as_option().expect("oco intent");
        assert_eq!(oco.symbol_id, 7);
        assert_eq!(oco.side, Side::Sell);
        assert_eq!(oco.qty_scaled, 10_000_000);
        // The server matches the key exactly: it is sent as given.
        assert_eq!(oco.client_list_id, "tp-sl:btc/2026-11-15_1");
        assert_eq!(
            oco.self_trade_prevention_mode,
            SelfTradePreventionMode::ExpireTaker
        );

        let tp = oco.take_profit.as_option().expect("take_profit");
        assert_eq!(tp.trigger_price_ticks, 51_000_000_000_000);
        assert_eq!(
            tp.trigger_price_source,
            TriggerPriceSource::TriggerPriceSourceUnspecified
        );
        match leg_execution(tp) {
            Some(risk_execution::Execution::LimitGtc(limit)) => {
                assert_eq!(limit.price_ticks, 50_990_000_000_000);
            }
            other => panic!("take_profit: expected a limit GTC child, got {other:?}"),
        }

        let sl = oco.stop_loss.as_option().expect("stop_loss");
        assert_eq!(sl.trigger_price_ticks, 49_000_000_000_000);
        assert_eq!(sl.trigger_price_source, TriggerPriceSource::IndexPrice);
        assert!(
            matches!(
                leg_execution(sl),
                Some(risk_execution::Execution::MarketIoc(_))
            ),
            "stop_loss: expected a market IOC child, got {:?}",
            leg_execution(sl)
        );

        // Unset options send nothing: the server defaults apply.
        let wire = client
            .triggers
            .encode_create_oco_params(&sell_oco())
            .unwrap();
        let oco = wire.oco.as_option().unwrap();
        assert_eq!(wire.subaccount_id, None);
        assert_eq!(
            oco.self_trade_prevention_mode,
            SelfTradePreventionMode::default()
        );
    }

    #[test]
    fn decimal_and_scaled_oco_encode_identically() {
        let client = client();
        let decimal = sell_oco();
        let mut scaled = CreateOcoParams::new(
            "BTC-USDT",
            CreateSide::Sell,
            crate::Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            OcoLegParams::limit(
                crate::Price::from_ticks(51_000_000_000_000, Some("BTC-USDT".into())).unwrap(),
                crate::Price::from_ticks(50_990_000_000_000, Some("BTC-USDT".into())).unwrap(),
            ),
            OcoLegParams::market(
                crate::Price::from_ticks(49_000_000_000_000, Some("BTC-USDT".into())).unwrap(),
            ),
        );
        scaled.client_list_id = "oco-1".into();
        assert_eq!(
            client
                .triggers
                .encode_create_oco_params(&decimal)
                .unwrap()
                .encode_to_vec(),
            client
                .triggers
                .encode_create_oco_params(&scaled)
                .unwrap()
                .encode_to_vec()
        );
    }

    #[test]
    fn buy_oco_takes_profit_below_its_stop_loss() {
        let client = client();
        let mut buy = sell_oco();
        buy.side = CreateSide::Buy;
        buy.take_profit = OcoLegParams::market(btc_price("49000"));
        buy.stop_loss = OcoLegParams::limit(btc_price("51000"), btc_price("51010"));
        let wire = client.triggers.encode_create_oco_params(&buy).unwrap();
        let oco = wire.oco.as_option().unwrap();
        assert_eq!(oco.side, Side::Buy);
    }

    /// Which way round the legs must be for the side, and whether a market
    /// has an index price, are the server's to refuse: the SDK sends them.
    /// `mark` is refused before sending (see
    /// `oco_create_refuses_mark_and_decrement_before_sending`).
    #[test]
    fn oco_create_leaves_leg_order_and_supported_sources_to_the_server() {
        let client = client();
        // The sell OCO's legs, kept for a buy, and equal trigger prices.
        let mut swapped = sell_oco();
        swapped.side = CreateSide::Buy;
        let mut equal = sell_oco();
        equal.stop_loss = OcoLegParams::market(btc_price("51000"));
        for (params, side, sl_ticks) in [
            (swapped, Side::Buy, 49_000_000_000_000),
            (equal, Side::Sell, 51_000_000_000_000),
        ] {
            let wire = client.triggers.encode_create_oco_params(&params).unwrap();
            let oco = wire.oco.as_option().unwrap();
            assert_eq!(oco.side, side);
            assert_eq!(
                oco.take_profit.as_option().unwrap().trigger_price_ticks,
                51_000_000_000_000
            );
            assert_eq!(
                oco.stop_loss.as_option().unwrap().trigger_price_ticks,
                sl_ticks
            );
        }

        for (label, want) in [
            ("last", TriggerPriceSource::LastPrice),
            ("index", TriggerPriceSource::IndexPrice),
            (" INDEX ", TriggerPriceSource::IndexPrice),
            ("", TriggerPriceSource::TriggerPriceSourceUnspecified),
        ] {
            let mut params = sell_oco();
            params.take_profit.trigger_price_source = Some(label.into());
            params.stop_loss.trigger_price_source = Some(label.into());
            let wire = client.triggers.encode_create_oco_params(&params).unwrap();
            let oco = wire.oco.as_option().unwrap();
            assert_eq!(
                oco.take_profit.as_option().unwrap().trigger_price_source,
                want,
                "{label:?}"
            );
            assert_eq!(
                oco.stop_loss.as_option().unwrap().trigger_price_source,
                want,
                "{label:?}"
            );
        }
    }

    /// A client OCO ID follows the client order ID rule
    /// (`^[A-Za-z0-9._:/-]{1,36}$`) and is sent unchanged; spaces, other
    /// punctuation and non-ASCII characters are refused before sending.
    #[test]
    fn oco_client_list_id_follows_the_client_order_id_rule() {
        let client = client();
        for key in [
            "tp-sl:btc/2026-11-15_1".to_owned(),
            "x".repeat(36),
            "A.b_C:1/2-3".to_owned(),
        ] {
            let mut params = sell_oco();
            params.client_list_id = key.clone();
            let wire = client
                .triggers
                .encode_create_oco_params(&params)
                .unwrap_or_else(|err| panic!("{key:?}: {err}"));
            let oco = wire.oco.as_option().expect("oco intent");
            assert_eq!(oco.client_list_id, key, "{key:?}");
        }
        for key in [
            " oco-1 ".to_owned(),
            " ".to_owned(),
            "\u{6b62}\u{640d}-\u{00e9}t\u{00e9}".to_owned(),
            "tab\tand/slash".to_owned(),
            "oco#1".to_owned(),
        ] {
            let mut params = sell_oco();
            params.client_list_id = key.clone();
            let err = client
                .triggers
                .encode_create_oco_params(&params)
                .unwrap_err();
            assert!(
                err.to_string()
                    .contains("client_list_id contains invalid characters"),
                "{key:?}: {err}"
            );
        }
    }

    #[test]
    fn oco_create_refuses_invalid_params_before_sending() {
        let client = client();
        let refused = |params: CreateOcoParams, want: &str| {
            let err = client
                .triggers
                .encode_create_oco_params(&params)
                .unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{want}: {err:?}");
            assert!(err.to_string().contains(want), "{want}: {err}");
        };
        // A field the server refuses with its own code carries that code.
        let coded = |params: CreateOcoParams, code: &str, want: &str| {
            let err = client
                .triggers
                .encode_create_oco_params(&params)
                .unwrap_err();
            // A contract rule's refusal carries the field's violation; see
            // modify_and_oco_refusals_carry_the_fields_violation.
            assert!(
                matches!(&err, Error::Api { code: got, violations, .. }
                    if got == code && violations.len() <= 1),
                "{want}: {err:?}"
            );
            assert!(err.to_string().contains(want), "{want}: {err}");
        };

        let mut p = sell_oco();
        p.client_list_id = String::new();
        coded(
            p,
            crate::services::correlation_id::CLIENT_LIST_ID_INVALID,
            "client_list_id must be 1 to 36 characters",
        );
        let mut p = sell_oco();
        p.client_list_id = "x".repeat(37);
        coded(
            p,
            crate::services::correlation_id::CLIENT_LIST_ID_INVALID,
            "client_list_id must be 1 to 36 characters",
        );
        let mut p = sell_oco();
        p.client_list_id = "\u{30b9}".repeat(12);
        coded(
            p,
            crate::services::correlation_id::CLIENT_LIST_ID_INVALID,
            "client_list_id contains invalid characters",
        );

        let mut p = sell_oco();
        p.take_profit.limit_price = None;
        coded(
            p,
            "ERROR_CODE_BAD_PRICE",
            "take_profit limit leg requires limit_price",
        );
        let mut p = sell_oco();
        p.qty = crate::Quantity::from_scaled(
            0,
            Some(8),
            crate::types::QuantityDomain::OrderBase,
            Some("BTC-USDT".into()),
            Some(7),
        )
        .unwrap();
        coded(p, "ERROR_CODE_TRIGGER_QTY_INVALID", "qty must be positive");
        let mut p = sell_oco();
        p.stop_loss.limit_price = Some(btc_price("48990"));
        refused(p, "stop_loss market leg must not set limit_price");
        let mut p = sell_oco();
        p.stop_loss.trigger_price = crate::Price::from_ticks(0, None).unwrap();
        coded(
            p,
            "ERROR_CODE_TRIGGER_PRICE_INVALID",
            "stop_loss trigger_price must be positive",
        );

        let mut p = sell_oco();
        p.take_profit.trigger_price_source = Some("oracle".into());
        coded(
            p,
            "ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED",
            "take_profit trigger_price_source must be last or index",
        );
        let mut p = sell_oco();
        p.self_trade_prevention_mode = Some("decrease".into());
        coded(
            p,
            "ERROR_CODE_INVALID_STP_MODE",
            "self_trade_prevention_mode",
        );

        let mut p = sell_oco();
        p.take_profit.trigger_price =
            crate::Price::from_decimal_str("51000", Some("ETH-USDT".into())).unwrap();
        let err = client.triggers.encode_create_oco_params(&p).unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{err:?}");

        let mut p = sell_oco();
        p.symbol = "DOGE-USDT".into();
        assert!(client.triggers.encode_create_oco_params(&p).is_err());
    }

    #[test]
    fn batch_cancel_sends_each_trigger_id_once_with_a_request_id() {
        let client = client();
        let base58 = format_id(42);
        let wire = client
            .triggers
            .encode_batch_cancel(
                &[base58.clone(), format_id(40)],
                SubAccountScope::Id(5),
                Some(" retry-1 ".into()),
            )
            .unwrap();
        assert_eq!(wire.trigger_ids, vec![42, 40]);
        assert_eq!(wire.subaccount_id, Some(5));
        assert_eq!(wire.request_id, "retry-1");

        let generated = client
            .triggers
            .encode_batch_cancel(&[format_id(43)], SubAccountScope::Default, None)
            .unwrap();
        assert!(
            generated.request_id.starts_with("batch-cancel-triggers-"),
            "{}",
            generated.request_id
        );
        assert_eq!(generated.subaccount_id, None);

        let fifty: Vec<String> = (1..=50).map(|n| format_id(n * 1000)).collect();
        assert_eq!(
            client
                .triggers
                .encode_batch_cancel(&fifty, SubAccountScope::Default, None)
                .unwrap()
                .trigger_ids
                .len(),
            50
        );
    }

    #[test]
    fn batch_cancel_refuses_invalid_requests_before_sending() {
        let client = client();
        let refused = |ids: Vec<String>, request_id: Option<&str>, want: &str| {
            let err = client
                .triggers
                .encode_batch_cancel(
                    &ids,
                    SubAccountScope::Default,
                    request_id.map(str::to_owned),
                )
                .unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{want}: {err:?}");
            assert!(err.to_string().contains(want), "{want}: {err}");
        };
        // A mistake only a validation rule names: VALIDATION_ERROR with the
        // server's violation.
        let ruled =
            |ids: Vec<String>, request_id: Option<&str>, want: &str, path: &str, rule: &str| {
                let err = client
                    .triggers
                    .encode_batch_cancel(
                        &ids,
                        SubAccountScope::Default,
                        request_id.map(str::to_owned),
                    )
                    .unwrap_err();
                assert!(
                    is_coded_at(&err, "ERROR_CODE_VALIDATION_ERROR", path, rule),
                    "{want}: {err:?}"
                );
                assert!(err.to_string().contains(want), "{want}: {err}");
            };
        ruled(
            Vec::new(),
            None,
            "at least one trigger_id",
            "trigger_ids",
            "repeated.min_items",
        );
        let fifty_one: Vec<String> = (1..=51).map(|n| format_id(n * 1000)).collect();
        let err = client
            .triggers
            .encode_batch_cancel(&fifty_one, SubAccountScope::Default, None)
            .unwrap_err();
        assert!(is_coded(&err, "ERROR_CODE_BATCH_TOO_LARGE"), "{err:?}");
        assert!(
            err.to_string()
                .contains("at most 50 trigger_ids; received 51"),
            "{err}"
        );
        // "An explicit zero is rejected with ERROR_CODE_INVALID_ARGUMENT."
        let err = client
            .triggers
            .encode_batch_cancel(&[format_id(42)], SubAccountScope::Id(0), None)
            .unwrap_err();
        assert!(is_coded(&err, "ERROR_CODE_INVALID_ARGUMENT"), "{err:?}");
        assert!(err.to_string().contains("non-zero ID, not 0"), "{err}");
        // The same trigger twice.
        ruled(
            vec![format_id(40), format_id(40)],
            None,
            "duplicate trigger_id",
            "trigger_ids",
            "repeated.unique",
        );
        // Another spelling of a trigger: a leading `1` is a base58 zero.
        refused(
            vec![format!("trg_1{}", crate::codecs::scalars::format_id(40))],
            None,
            "canonical form",
        );
        ruled(
            vec![format_id(40), "trg_1".into()],
            None,
            "non-zero ID",
            "trigger_ids[1]",
            "fixed64.gt",
        );
        // A bare ID, or a decimal-looking one, has no trg_ prefix.
        refused(
            vec![crate::codecs::scalars::format_id(40), "0".into()],
            None,
            "with the trg_ prefix",
        );
        refused(vec!["40".into()], None, "with the trg_ prefix");
        refused(vec!["not an id".into()], None, "trigger_id");
        ruled(
            vec![format_id(42)],
            Some("has space"),
            "request_id",
            "request_id",
            "string.pattern",
        );
        ruled(
            vec![format_id(42)],
            Some("r".repeat(65).as_str()),
            "request_id",
            "request_id",
            "string.max_len",
        );
    }

    #[test]
    fn cancel_all_sends_its_filters_once_each_with_a_request_id() {
        let client = client();
        let wire = client
            .triggers
            .encode_cancel_all(CancelAllTriggersOpts {
                subaccount_id: SubAccountScope::Id(5),
                symbols: vec!["BTC-USDT".into(), "BTC-USDT".into()],
                side: Some(CreateSide::Sell),
                trigger_types: vec![
                    CreateTriggerType::StopLoss,
                    CreateTriggerType::TakeProfit,
                    CreateTriggerType::StopLoss,
                ],
                dry_run: true,
                request_id: Some("ui/tpsl:cancel-all.7f3a".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(wire.subaccount_id, Some(5));
        assert_eq!(wire.symbol_ids, vec![7]);
        assert_eq!(wire.side, Side::Sell);
        assert_eq!(
            wire.trigger_types,
            vec![
                buffa::EnumValue::from(TriggerType::STOP_LOSS),
                buffa::EnumValue::from(TriggerType::TAKE_PROFIT)
            ]
        );
        assert!(wire.dry_run);
        assert_eq!(wire.request_id, "ui/tpsl:cancel-all.7f3a");

        // Every filter empty matches every trigger of the account; a request
        // ID is generated.
        let all = client
            .triggers
            .encode_cancel_all(CancelAllTriggersOpts::default())
            .unwrap();
        assert_eq!(all.subaccount_id, None);
        assert!(all.symbol_ids.is_empty() && all.trigger_types.is_empty());
        assert_eq!(all.side, Side::SIDE_UNSPECIFIED);
        assert!(!all.dry_run);
        assert!(
            all.request_id.starts_with("cancel-all-triggers-"),
            "{}",
            all.request_id
        );

        let by_id = client
            .triggers
            .encode_cancel_all(CancelAllTriggersOpts {
                symbol_ids: vec![9, 9, 3],
                trigger_types: vec![
                    CreateTriggerType::StopLoss,
                    CreateTriggerType::TakeProfit,
                    CreateTriggerType::TrailingStop,
                    CreateTriggerType::Twap,
                    CreateTriggerType::Ladder,
                ],
                ..Default::default()
            })
            .unwrap();
        assert_eq!(by_id.symbol_ids, vec![9, 3]);
        assert_eq!(by_id.trigger_types.len(), 5);
    }

    #[test]
    fn cancel_all_refuses_invalid_filters_before_sending() {
        let client = client();
        let refused = |opts: CancelAllTriggersOpts, want: &str| {
            let err = client.triggers.encode_cancel_all(opts).unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{want}: {err:?}");
            assert!(err.to_string().contains(want), "{want}: {err}");
        };
        refused(
            CancelAllTriggersOpts {
                symbol: Some("BTC-USDT".into()),
                symbol_ids: vec![7],
                ..Default::default()
            },
            "only one of symbol, symbols, or symbol_ids",
        );
        refused(
            CancelAllTriggersOpts {
                symbol: Some("  ".into()),
                ..Default::default()
            },
            "symbol must not be blank",
        );
        refused(
            CancelAllTriggersOpts {
                symbols: vec!["BTC-USDT".into(), "".into()],
                ..Default::default()
            },
            "symbols[1] must not be blank",
        );
        let ruled = |opts: CancelAllTriggersOpts, want: &str, path: &str, rule: &str| {
            let err = client.triggers.encode_cancel_all(opts).unwrap_err();
            assert!(
                is_coded_at(&err, "ERROR_CODE_VALIDATION_ERROR", path, rule),
                "{want}: {err:?}"
            );
            assert!(err.to_string().contains(want), "{want}: {err}");
        };
        ruled(
            CancelAllTriggersOpts {
                symbol_ids: vec![0],
                ..Default::default()
            },
            "symbol_ids must be positive",
            "symbol_ids[0]",
            "uint32.gt",
        );
        let coded = |opts: CancelAllTriggersOpts, code: &str, want: &str| {
            let err = client.triggers.encode_cancel_all(opts).unwrap_err();
            assert!(is_coded(&err, code), "{want}: {err:?}");
            assert!(err.to_string().contains(want), "{want}: {err}");
        };
        let err = client
            .triggers
            .encode_cancel_all(CancelAllTriggersOpts {
                symbol_ids: (1..=101).collect(),
                ..Default::default()
            })
            .unwrap_err();
        assert!(
            is_coded_at(
                &err,
                "ERROR_CODE_CANCEL_SCOPE_TOO_LARGE",
                "symbol_ids",
                "repeated.max_items"
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains("at most 100 symbol_ids"), "{err}");
        // Six trigger types, each sent once, are more than the contract's
        // five.
        ruled(
            CancelAllTriggersOpts {
                trigger_types: vec![
                    CreateTriggerType::StopLoss,
                    CreateTriggerType::TakeProfit,
                    CreateTriggerType::TrailingStop,
                    CreateTriggerType::Twap,
                    CreateTriggerType::Ladder,
                    CreateTriggerType::Pov,
                    CreateTriggerType::Pov,
                ],
                ..Default::default()
            },
            "at most 5 trigger_types; received 6",
            "trigger_types",
            "repeated.max_items",
        );
        coded(
            CancelAllTriggersOpts {
                symbol: Some("DOGE-USDT".into()),
                ..Default::default()
            },
            "ERROR_CODE_UNKNOWN_SYMBOL",
            "DOGE-USDT",
        );
        // A supplied request ID is never trimmed or replaced: a blank or
        // padded one is refused.
        for (id, rule) in [
            ("", "string.min_len"),
            ("   ", "string.pattern"),
            (" retry-1 ", "string.pattern"),
            ("has space", "string.pattern"),
        ] {
            ruled(
                CancelAllTriggersOpts {
                    request_id: Some(id.into()),
                    ..Default::default()
                },
                "request_id",
                "request_id",
                rule,
            );
        }
        ruled(
            CancelAllTriggersOpts {
                request_id: Some("r".repeat(65)),
                ..Default::default()
            },
            "request_id",
            "request_id",
            "string.max_len",
        );
    }

    /// A trigger modify's or create-OCO's precise refusal carries the field's
    /// violation as the API's request validation reports it: its path in the
    /// request, rule ID and message. Request validation answers the first
    /// precise code of the fields it checks, so a trigger ID of 0 beside such
    /// a field answers that field's refusal.
    #[test]
    fn modify_and_oco_refusals_carry_the_fields_violation() {
        let client = client();
        let price = |ticks| crate::Price::from_ticks(ticks, Some("BTC-USDT".into())).unwrap();
        let gt0 = "must be greater than 0";
        let gte0 = "must be greater than or equal to 0";
        let base = ModifyTriggerParams {
            trigger_id: "trg_2".into(),
            symbol: Some("BTC-USDT".into()),
            ..modify_params(None, None)
        };
        let modify: Vec<(ModifyTriggerParams, &str, &str, &str, &str)> = vec![
            (
                ModifyTriggerParams {
                    trigger_price: Some(price(0)),
                    ..base.clone()
                },
                "ERROR_CODE_TRIGGER_PRICE_INVALID",
                "trigger_price_ticks",
                "int64.gt",
                gt0,
            ),
            (
                ModifyTriggerParams {
                    trailing_distance_ticks: Some(0),
                    ..base.clone()
                },
                "ERROR_CODE_TRAILING_DISTANCE_INVALID",
                "trailing_distance_ticks",
                "int64.gt",
                gt0,
            ),
            (
                ModifyTriggerParams {
                    trailing_distance_bps: Some(0),
                    ..base.clone()
                },
                "ERROR_CODE_TRAILING_DISTANCE_INVALID",
                "trailing_distance_bps",
                "int32.gte_lte",
                "must be greater than or equal to 1 and less than or equal to 10000",
            ),
            (
                ModifyTriggerParams {
                    max_slippage_ticks: Some(-1),
                    ..base.clone()
                },
                "ERROR_CODE_SLIPPAGE_TICKS_INVALID",
                "max_slippage_ticks",
                "int64.gte",
                gte0,
            ),
            (
                ModifyTriggerParams {
                    max_slippage_bps: Some(-1),
                    ..base.clone()
                },
                "ERROR_CODE_SLIPPAGE_BPS_INVALID",
                "max_slippage_bps",
                "int32.gte",
                gte0,
            ),
        ];
        for trigger_id in ["trg_2", "trg_1"] {
            for (params, code, path, rule, detail) in &modify {
                let params = ModifyTriggerParams {
                    trigger_id: trigger_id.into(),
                    ..params.clone()
                };
                let err = client.triggers.encode_modify_params(&params).unwrap_err();
                assert!(
                    matches!(&err, Error::Api { code: got, violations, .. }
                        if got == code && violations.first().is_some_and(|v|
                            v.field_path == *path && v.rule_id == *rule && v.message == *detail)),
                    "{trigger_id} {path}: {err:?}"
                );
            }
        }
        let zero_qty = || {
            crate::Quantity::from_scaled(
                0,
                Some(8),
                crate::types::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap()
        };
        type Edit = Box<dyn Fn(&mut CreateOcoParams)>;
        let oco: Vec<(Edit, &str, &str, &str, &str)> = vec![
            (
                Box::new(move |p| p.qty = zero_qty()),
                "ERROR_CODE_TRIGGER_QTY_INVALID",
                "oco.qty_scaled",
                "int64.gt",
                gt0,
            ),
            (
                Box::new(move |p| p.stop_loss.trigger_price = price(0)),
                "ERROR_CODE_TRIGGER_PRICE_INVALID",
                "oco.stop_loss.trigger_price_ticks",
                "int64.gt",
                gt0,
            ),
            (
                Box::new(move |p| p.take_profit.limit_price = Some(price(0))),
                "ERROR_CODE_BAD_PRICE",
                "oco.take_profit.child.limit_gtc.price_ticks",
                "int64.gt",
                gt0,
            ),
            (
                Box::new(|p| p.take_profit.limit_price = None),
                "ERROR_CODE_BAD_PRICE",
                "oco.take_profit.child.limit_gtc.price_ticks",
                "int64.gt",
                gt0,
            ),
            (
                Box::new(|p| p.client_list_id = String::new()),
                "ERROR_CODE_CLIENT_LIST_ID_INVALID",
                "oco.client_list_id",
                "string.min_len",
                "must be at least 1 characters",
            ),
            (
                Box::new(|p| p.client_list_id = "bad id".into()),
                "ERROR_CODE_CLIENT_LIST_ID_INVALID",
                "oco.client_list_id",
                "string.pattern",
                "does not match regex pattern `^[A-Za-z0-9._:/-]+$`",
            ),
        ];
        for (edit, code, path, rule, detail) in oco {
            let mut params = sell_oco();
            edit(&mut params);
            let err = client
                .triggers
                .encode_create_oco_params(&params)
                .unwrap_err();
            assert!(
                matches!(&err, Error::Api { code: got, violations, .. }
                    if got == code && violations.first().is_some_and(|v|
                        v.field_path == path && v.rule_id == rule && v.message == detail)),
                "{path}: {err:?}"
            );
        }
    }
}
