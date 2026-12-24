mod order_lists;

use super::ServiceContext;
use super::batch_item::{LegsAnsweredOnTheItem, order_intent_as_given, stp_mode};
use super::correlation_id::{
    RequestIdRule, exact_request_id, exact_write_request_id, new_order_client_order_id_format,
    optional_client_order_id, optional_write_request_id, order_key_client_order_id,
    refuse_liquidation_prefix, refuse_reserved_prefix, require_client_style_id,
};
use super::held_rule::{HeldRule, Place, Rank, Stage, is_coded_refusal};
use super::limits::{ORDER_READ_LIMIT_MAX, check_optional_limit};
use super::scope;
use super::unary;
use super::violation_text;
use crate::catalogs::Manager as CatalogManager;
use crate::catalogs::Market;
use crate::codecs::decode::{
    attach_order_scale, attach_trade_scale, batch_cancel_from_proto, batch_create_from_proto,
    batch_replace_from_proto, batch_replace_status_from_proto, cancel_all_after_from_proto,
    cancel_all_from_proto, get_order_from_proto, modify_order_from_proto,
    modify_order_result_status_from_proto, order_mutation_from_cancel, order_mutation_from_create,
    orders_list_from_history, orders_list_from_open, preview_order_from_proto, require_dry_run,
    require_echoed_id, require_result_count, user_trades_list_from_proto,
};
use crate::connect::orders::v1::{OrdersReadServiceClient, OrdersServiceClient};
use crate::errors::{Error, Result};
use crate::models::SubAccountScope;
use crate::models::{
    AttachedRisk, BatchCancelItem, BatchCancelOrdersResult, BatchCreateOrdersResult,
    BatchReplaceItem, BatchReplaceOrdersResult, BatchReplaceStatusResult, CancelAllAfterOpts,
    CancelAllAfterResult, CancelAllOpts, CancelAllOrdersResult, CancelOrderParams,
    CreateOrderParams, CreateOrderType, CreateSide, CreateTimeInForce, DryRunResult, FeeAsset,
    GetOrderOpts, GetOrderResult, ListOpenOrdersOpts, ListOrderHistoryOpts, ListUserTradesOpts,
    MaxSlippage, ModifyOrderParams, ModifyOrderResult, ModifyOrderResultStatus, Order, OrderKey,
    OrderMutationResult, OrdersList, PegReference, PreviewOrderParams, PreviewOrderResult, RiskLeg,
    TrailingDistance, TrailingStop, TriggerPriceSourceKind, UserTrade, UserTradesList,
};
use crate::proto::orders::v1::{
    BatchCancelItem as ProtoBatchCancelItem, BatchCancelOrdersRequest, BatchCreateOrdersRequest,
    BatchReplaceOrderItem as ProtoBatchReplaceOrderItem, BatchReplaceOrdersRequest,
    CancelAllAfterRequest, CancelAllOrdersRequest, CancelOrderRequest, CreateOrderRequest,
    FeeAsset as ProtoFeeAsset, GetBatchReplaceStatusRequest, GetModifyOrderResultRequest,
    GetOpenOrdersRequest, GetOrderHistoryRequest, GetOrderRequest, GetUserTradesRequest, LimitFok,
    LimitGtc, LimitGtd, LimitIoc, MarketIoc, ModifyBehavior, ModifyOrderRequest, OrderIntent,
    OrderStatus, PegReference as ProtoPegReference, PreviewOrderRequest, RiskExecution,
    RiskLimitGtc, RiskPolicy, Side, StaticPeg, StopLossPolicy, TrailingStopPolicy,
    TriggerPriceSource, batch_replace_order_item, cancel_order_request, get_order_request,
    get_user_trades_request, market_ioc, modify_order_request, order_intent, risk_execution,
    risk_policy, trailing_stop_policy,
};
use crate::public_id::{self as pid, IdKind, fields::orders_v1 as f};
use crate::types::{
    Price, Quantity, resolve_price_ticks, resolve_qty_scaled, resolve_quote_qty_scaled,
};
use buffa_types::google::protobuf::Timestamp;
use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const GTD_MIN_OFFSET: Duration = Duration::from_secs(1);
const GTD_MAX_OFFSET: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub(super) fn timestamp_from_system_time(when: SystemTime) -> Result<Timestamp> {
    let dur = when
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::validation("expire_at must be after the Unix epoch"))?;
    Ok(Timestamp {
        seconds: i64::try_from(dur.as_secs())
            .map_err(|_| Error::validation("expire_at is out of range"))?,
        nanos: i32::try_from(dur.subsec_nanos())
            .map_err(|_| Error::validation("expire_at is out of range"))?,
        ..Default::default()
    })
}

/// A GTD expiry outside 1 second to 30 days from now is refused with
/// `ERROR_CODE_INVALID_TIME_IN_FORCE` ("The time in force, or its expiry
/// time, is not accepted") and the violation
/// `order.limit_gtd.expire_at` (rule `range`).
fn validate_gtd_expire_at(when: SystemTime, now: SystemTime) -> Result<Timestamp> {
    let refused = || {
        order_field_refusal(
            leg_codes::INVALID_TIME_IN_FORCE,
            "order.limit_gtd.expire_at".to_owned(),
            "range",
            "expire_at must be between 1 second and 30 days after validation",
        )
    };
    let delta = when.duration_since(now).map_err(|_| refused())?;
    if delta < GTD_MIN_OFFSET || delta > GTD_MAX_OFFSET {
        return Err(refused());
    }
    timestamp_from_system_time(when)
}

const MAX_BPS: i32 = 10_000;
/// Slippage cap of a market order that sells and of every attached trailing
/// stop: a 100% cap would leave a sell no positive price to sell at.
const MAX_SELLING_SLIPPAGE_BPS: i32 = MAX_BPS - 1;

/// A market order's slippage cap in basis points: outside 1 to `max` is
/// refused with `ERROR_CODE_MAX_SLIPPAGE_INVALID` and the violation
/// `order.market_ioc.max_slippage_bps` (rule `range`).
fn validate_market_slippage_bps(value: i32, max: i32) -> Result<()> {
    if !(1..=max).contains(&value) {
        return Err(order_field_refusal(
            leg_codes::MAX_SLIPPAGE_INVALID,
            "order.market_ioc.max_slippage_bps".to_owned(),
            "range",
            &format!("market_max_slippage_bps must be between 1 and {max}"),
        ));
    }
    Ok(())
}

/// The contract's ordered time range (`orders_history_bin.ordered_time_range`,
/// `user_trades_bin.ordered_time_range`): when both bounds are set, the start
/// must not be after the end, except an explicit end of 0, which the server
/// answers with an empty page. Then the window of at most 31 days: bounds
/// further apart are refused with `ERROR_CODE_TIME_RANGE_TOO_LONG` naming
/// `start_ts_ns`, as the order read answers it.
fn validate_time_range(
    method: &str,
    start_ts_ns: Option<u64>,
    end_ts_ns: Option<u64>,
) -> Result<()> {
    if let (Some(start), Some(end)) = (start_ts_ns, end_ts_ns)
        && end != 0
        && start > end
    {
        return Err(Error::validation(format!(
            "{method} start_ts_ns ({start}) must be <= end_ts_ns ({end}) when both are set"
        )));
    }
    use super::limits::{HISTORY_RANGE_MAX_SECS, TIME_RANGE_TOO_LONG, range_too_long};
    // A bound past `i64::MAX` nanoseconds the API refuses first, with its own
    // code, before it resolves the range.
    let past_largest = |bound: Option<u64>| bound.is_some_and(|ns| ns > i64::MAX as u64);
    if !past_largest(start_ts_ns)
        && !past_largest(end_ts_ns)
        && range_too_long(
            start_ts_ns,
            end_ts_ns,
            HISTORY_RANGE_MAX_SECS * 1_000_000_000,
        )
    {
        let detail = "start_ts_ns is more than 31 days before end_ts_ns";
        return Err(crate::services::violation_text::refusal(
            TIME_RANGE_TOO_LONG,
            "start_ts_ns",
            "TIME_RANGE_TOO_LONG",
            format!("{method} {detail}; ask for at most 31 days per call"),
            detail,
        ));
    }
    Ok(())
}

/// A refusal the SDK raises before sending for a rule the order handler
/// checks, with the code, field path and rule ID the server answers for the
/// same mistake ([`Error::Api`] with one violation). The violation's message
/// is the SDK's `message`: the handler's wording is not part of the contract.
fn order_field_refusal(code: &str, field_path: String, rule_id: &str, message: &str) -> Error {
    violation_text::refusal(code, field_path, rule_id, message, message)
}

/// An order refused before sending, as [`Error::Api`] with the contract's
/// code for the same mistake and no violation: an attached leg's value
/// carries the code a standalone trigger's refusal carries.
fn order_code_refusal(code: &str, message: impl Into<String>) -> Error {
    Error::Api {
        message: message.into(),
        code: code.to_owned(),
        metadata: Vec::new(),
        violations: Vec::new(),
        answer: None,
    }
}

/// The rule IDs the server names an order's mistake with, when only a
/// validation rule of the contract covers it (`ERROR_CODE_VALIDATION_ERROR`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuleIds {
    /// An order: a create, a preview or a batch create item, which the API
    /// checks with its one order check, under its rule IDs (`required`,
    /// `buy_only`, `ioc_only`, `oco_legs`).
    Handler,
    /// A modify's or batch replace's new attached risk, which request
    /// validation checks first, under the contract's rule IDs (a CEL rule's
    /// ID).
    Contract,
}

/// Ranks of a batch's mistakes that only a validation rule names, in the
/// order the server names them: the request's own rule, then the request
/// ID, then an empty batch, then each item's in turn (`(2, item, rank in the
/// item)`).
const BATCH_MESSAGE_RULE_RANK: Rank = (0, 0, 0);

/// A cancel whose client order ID key is blank names no order: the
/// request's own `cancel_order.key_required` rule, which request validation
/// runs before the key's field.
const CANCEL_KEY_REQUIRED: Option<(&str, &str)> = Some(("", "cancel_order.key_required"));
const BATCH_REQUEST_ID_RANK: Rank = (0, 1, 0);
const BATCH_EMPTY_RANK: Rank = (1, 0, 0);

/// An order intent's market ID of 0, which names no market.
const SYMBOL_ID_ZERO: &str = "symbol_id must be non-zero when supplied";
/// An order intent with no size.
const SIZING_MISSING: &str =
    "set exactly one of quantity, max_quote_debit_scaled or quote_proceeds_scaled";
/// A quote proceeds order with attached risk.
const NO_ATTACHED_RISK: &str = "quote_proceeds_scaled cannot carry attached_risk";

/// The refusal of a batch replace whose items name the same order twice: the
/// contract's `batch_replace_orders.unique_targets` rule, which compares each
/// item's key as the server reads it from the wire (`o:` and the order ID, or
/// `c:` and the client order ID as sent, which is the empty one for an order
/// ID of 0). A key that cannot be put on the wire is left out.
fn batch_replace_repeated_target(items: &[BatchReplaceItem]) -> Option<Error> {
    let mut seen = HashSet::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let target = match &item.key {
            OrderKey::OrderId(raw) => {
                let mut zero = false;
                match pid::parse_input_or(
                    f::batch_replace_order_item::ORDER_ID,
                    raw,
                    "order_id",
                    |message| {
                        zero = true;
                        Error::validation(message)
                    },
                ) {
                    Ok(id) => format!("o:{id}"),
                    Err(_) if zero => "c:".to_owned(),
                    Err(_) => continue,
                }
            }
            // As sent: never trimmed, so a padded ID names no other item's
            // order. A blank one is refused as an empty one, so it reads as
            // the empty one here.
            OrderKey::ClientOrderId(cid) if cid.trim().is_empty() => "c:".to_owned(),
            OrderKey::ClientOrderId(cid) => format!("c:{cid}"),
        };
        if !seen.insert(target) {
            return Some(violation_text::rule_refusal(
                "",
                "batch_replace_orders.unique_targets",
                format!(
                    "batch_replace items must each name another order: item {index} names one an earlier item names"
                ),
                violation_text::UNIQUE_TARGETS,
            ));
        }
    }
    None
}

/// The rank of item `index`'s mistake at `rank` within the item.
fn batch_item_rank(index: usize, (_, _, within): Rank) -> Rank {
    (2, index, within)
}

/// The mistakes of an order intent that could reach the wire, each named
/// where the server checks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IntentRule {
    /// `symbol_id` 0.
    SymbolId,
    /// No size.
    SizingMissing,
    /// A size that is not positive.
    SizeNotPositive,
    /// A quote size on an order it does not fit; `ioc_only` when only the
    /// time in force is wrong.
    Eligibility { ioc_only: bool },
    /// A client order ID that breaks its rule.
    ClientOrderId,
    /// A client order ID with the prefix the API reserves.
    ReservedPrefix,
    /// A base fee on a SELL order.
    FeeAsset,
    /// A market order's reference price that is not positive.
    RefPrice,
    /// A market order's slippage cap; `in_range` when the contract's range
    /// takes it and only the side's maximum, the trading engine's, refuses
    /// it.
    Slippage { in_range: bool },
    /// A GTD expiry; `missing` when there is none.
    Expiry { missing: bool },
    /// A limit price that is missing or not positive.
    Price,
    /// A peg on an order it cannot go with.
    Peg,
    /// An attached OCO without a take-profit and exactly one stop leg.
    Oco,
    /// Attached risk on an order sized by its quote proceeds.
    NoAttachedRisk,
    /// A time in force, post-only flag or display quantity the execution
    /// sent cannot carry: off the wire, it ranks where the execution does.
    Execution,
    /// Another refusal of an attached leg.
    RiskLeg,
    /// An attached trailing stop's maximum price on the parent's side: the
    /// order check's last rule.
    TrailingSide,
    /// A leg's mistake the account's trading engine refuses, after the
    /// order check: a trailing stop's cap of 10000 or maximum below its
    /// activation price, a mark price source.
    RiskLater,
    /// A base quantity past the pair's step, which the API checks against
    /// the pair's grid after its order check.
    QtyStep,
}

/// The first rank of the order check's mistakes of the order's shape
/// (`ERROR_CODE_VALIDATION_ERROR`), which answer only when no mistake with a
/// precise code does.
const SHAPE_RANK: usize = 1_000;
/// The first rank of an order's mistakes the API refuses after its order
/// check, in the account's trading engine.
const LATER_RANK: usize = 2_000;
/// Under request validation, the first rank of a check it leaves to the
/// handler.
const HANDLER_AFTER_SCHEMA: usize = 10_000;

/// Where an attached risk's mistakes that do not answer at once are held:
/// its OCO shape, a trailing stop's side rule, and the leg checks the
/// trading engine makes after the order check.
#[derive(Clone, Copy)]
struct RiskPlaces {
    oco: Place,
    side: Place,
    later: Place,
}

impl RuleIds {
    /// Where `mistake` falls in the order the server answers an order's
    /// mistakes. The API's one order check, the same for a create, a preview
    /// and a batch create item, checks the ID, the size and its side, the
    /// client order ID and its reserved prefixes, the fee asset, the execution, the time in force a
    /// quote size needs, the limit price, the peg, the attached risk, then
    /// an attached trailing stop's side rule. A mistake with a precise code
    /// answers before one of the order's shape (`ERROR_CODE_VALIDATION_ERROR`:
    /// no size, a quote size's side, time in force or attached risk, an OCO
    /// without its legs), the first of which answers only when no precise
    /// one does; the trading engine's checks come after both.
    ///
    /// An order has no request validation step: every check of it is the
    /// order check's, after the sub-account.
    fn rank(self, mistake: IntentRule) -> Place {
        let handler = |mistake| match mistake {
            IntentRule::SymbolId => 0,
            IntentRule::SizeNotPositive => 20,
            IntentRule::ClientOrderId => 30,
            IntentRule::ReservedPrefix => 31,
            IntentRule::FeeAsset => 40,
            IntentRule::Execution | IntentRule::RefPrice | IntentRule::Expiry { .. } => 60,
            IntentRule::Slippage { in_range: false } => 61,
            IntentRule::Price => 80,
            IntentRule::Peg => 90,
            IntentRule::RiskLeg => 101,
            IntentRule::TrailingSide => 102,
            IntentRule::SizingMissing => SHAPE_RANK + 20,
            IntentRule::Eligibility { ioc_only: false } => SHAPE_RANK + 21,
            IntentRule::NoAttachedRisk => SHAPE_RANK + 22,
            IntentRule::Eligibility { ioc_only: true } => SHAPE_RANK + 70,
            IntentRule::Oco => SHAPE_RANK + 100,
            IntentRule::QtyStep => LATER_RANK,
            IntentRule::Slippage { in_range: true } => LATER_RANK + 61,
            IntentRule::RiskLater => LATER_RANK + 101,
        };
        let order = match self {
            Self::Handler => handler(mistake),
            Self::Contract => match mistake {
                IntentRule::Eligibility { .. } => 0,
                IntentRule::FeeAsset => 2,
                IntentRule::SizingMissing => 3,
                IntentRule::SymbolId => 4,
                IntentRule::SizeNotPositive => 5,
                IntentRule::Execution
                | IntentRule::Slippage { in_range: false }
                | IntentRule::Expiry { missing: false } => 80,
                IntentRule::RefPrice | IntentRule::Price => 81,
                IntentRule::Expiry { missing: true } => 82,
                IntentRule::ClientOrderId => 90,
                IntentRule::Oco => 120,
                IntentRule::RiskLeg => 121,
                // Checks request validation leaves to the handler.
                IntentRule::Slippage { in_range: true }
                | IntentRule::ReservedPrefix
                | IntentRule::Peg
                | IntentRule::NoAttachedRisk
                | IntentRule::TrailingSide
                | IntentRule::RiskLater
                | IntentRule::QtyStep => HANDLER_AFTER_SCHEMA + handler(mistake),
            },
        };
        let stage = match self {
            Self::Contract if order < HANDLER_AFTER_SCHEMA => Stage::Schema,
            _ => Stage::Handler,
        };
        (stage, (0, 0, order))
    }
}

/// `err`, the refusal of batch create item `index`, as a refusal of the
/// whole request: each violation's field, `order.` in a single create, is
/// named under the item, `items[i].`, as the contract's `FieldViolation`
/// names a batch item's field; a refusal that names no field names the item
/// before its message ([`at_batch_item`]). Its code is unchanged.
fn in_batch_item(mut err: Error, index: usize) -> Error {
    if let Error::Api { violations, .. } = &mut err {
        for violation in violations {
            let field = violation
                .field_path
                .strip_prefix("order.")
                .unwrap_or(&violation.field_path);
            violation.field_path = format!("items[{index}].{field}");
        }
    }
    at_batch_item(err, index)
}

/// `err`, a refusal of batch item `index` made before sending that names no
/// field, with the item before its message, `items[i]: `, so it says which
/// item it refuses. Its variant and code are unchanged, so it is held and
/// ranked as before. A refusal that names a field (under `items[i].`) and
/// any other error are returned as they are.
fn at_batch_item(err: Error, index: usize) -> Error {
    match err {
        Error::Validation(message) => Error::Validation(format!("items[{index}]: {message}")),
        Error::Api {
            answer,
            message,
            code,
            metadata,
            violations,
        } if violations.is_empty() => Error::Api {
            answer,
            message: format!("items[{index}]: {message}"),
            code,
            metadata,
            violations,
        },
        other => other,
    }
}

/// Codes of the order refusals raised before sending
/// ([`order_code_refusal`], [`order_field_refusal`]): the contract's code
/// for each mistake. None is retryable or an unknown outcome.
mod leg_codes {
    pub const BAD_PRICE: &str = "ERROR_CODE_BAD_PRICE";
    pub const QTY_STEP_SIZE: &str = "ERROR_CODE_QTY_STEP_SIZE";
    pub const ICEBERG_DISPLAY_INVALID: &str = "ERROR_CODE_ICEBERG_DISPLAY_INVALID";
    pub const BAD_QTY: &str = "ERROR_CODE_BAD_QTY";
    pub const BATCH_TOO_LARGE: &str = "ERROR_CODE_BATCH_TOO_LARGE";
    pub const SYMBOL_REQUIRED: &str = "ERROR_CODE_SYMBOL_REQUIRED";
    pub const CANCEL_ALL_AFTER_TIMEOUT_INVALID: &str =
        "ERROR_CODE_CANCEL_ALL_AFTER_TIMEOUT_INVALID";
    pub const FEE_ASSET_NOT_ALLOWED: &str = "ERROR_CODE_FEE_ASSET_NOT_ALLOWED";
    pub const ICEBERG_NOT_ALLOWED: &str = "ERROR_CODE_ICEBERG_NOT_ALLOWED";
    pub const INVALID_MODIFY_BEHAVIOR: &str = "ERROR_CODE_INVALID_MODIFY_BEHAVIOR";
    pub const INVALID_ORDER_ID: &str = "ERROR_CODE_INVALID_ORDER_ID";
    pub const INVALID_ORDER_FLAGS: &str = "ERROR_CODE_INVALID_ORDER_FLAGS";
    pub const INVALID_PEG: &str = "ERROR_CODE_INVALID_PEG";
    pub const INVALID_SIDE: &str = "ERROR_CODE_INVALID_SIDE";
    pub const INVALID_TIME_IN_FORCE: &str = "ERROR_CODE_INVALID_TIME_IN_FORCE";
    pub const MAX_SLIPPAGE_INVALID: &str = "ERROR_CODE_MAX_SLIPPAGE_INVALID";
    pub const POST_ONLY_LIMIT_ONLY: &str = "ERROR_CODE_POST_ONLY_LIMIT_ONLY";
    pub const SLIPPAGE_BPS_INVALID: &str = "ERROR_CODE_SLIPPAGE_BPS_INVALID";
    pub const SLIPPAGE_TICKS_INVALID: &str = "ERROR_CODE_SLIPPAGE_TICKS_INVALID";
    pub const TRAILING_DISTANCE_INVALID: &str = "ERROR_CODE_TRAILING_DISTANCE_INVALID";
    pub const TRAILING_LIMIT_PRICE_BUY_ONLY: &str = "ERROR_CODE_TRAILING_LIMIT_PRICE_BUY_ONLY";
    pub const TRIGGER_BUY_REQUIRES_LIMIT: &str = "ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT";
    pub const TRIGGER_PRICE_INVALID: &str = "ERROR_CODE_TRIGGER_PRICE_INVALID";
    pub const TRIGGER_PRICE_SOURCE_UNSUPPORTED: &str =
        "ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED";
}

/// When a batch's status window ends, as a local instant: `window` after
/// `accepted_ts_ns` (Unix nanoseconds), or `window` after `fallback` when the
/// admission time is unknown.
fn status_window_end(
    accepted_ts_ns: u64,
    window: Duration,
    fallback: tokio::time::Instant,
) -> tokio::time::Instant {
    if accepted_ts_ns == 0 {
        return fallback + window;
    }
    let ends = UNIX_EPOCH + Duration::from_nanos(accepted_ts_ns) + window;
    let left = ends
        .duration_since(SystemTime::now())
        .unwrap_or(Duration::ZERO);
    tokio::time::Instant::now() + left
}

/// A `GetBatchReplaceStatus` answer for `batch_request_id`, refused with
/// [`Error::ResponseContract`] when it names another batch.
fn batch_replace_status_of(
    resp: &crate::proto::orders::v1::GetBatchReplaceStatusResponse,
    batch_request_id: &str,
) -> Result<BatchReplaceStatusResult> {
    let status = batch_replace_status_from_proto(resp)?;
    require_echoed_id(
        "GetBatchReplaceStatus",
        "batch_request_id",
        &status.batch_request_id,
        batch_request_id,
    )?;
    Ok(status)
}

/// The most markets one order read filters by.
const MAX_READ_MARKETS: usize = 100;

/// An order read's distinct markets, in the order first given.
#[derive(Default)]
struct ReadMarkets {
    ids: Vec<u32>,
    seen: std::collections::HashSet<u32>,
}

impl ReadMarkets {
    /// Adds one market, dropping a repeat; a market of 0, or a 101st
    /// distinct one, is refused.
    fn add(&mut self, id: u32, label: &str) -> Result<()> {
        if id == 0 {
            return Err(Error::validation(format!(
                "{label} symbol_ids must be positive"
            )));
        }
        if self.seen.contains(&id) {
            return Ok(());
        }
        if self.ids.len() == MAX_READ_MARKETS {
            return Err(Error::validation(format!(
                "{label} accepts at most {MAX_READ_MARKETS} markets"
            )));
        }
        self.seen.insert(id);
        self.ids.push(id);
        Ok(())
    }
}

/// An order or fill read's side filter: `"buy"` or `"sell"` in any case;
/// `None` is no filter. Another value is refused with
/// `ERROR_CODE_INVALID_SIDE`.
fn side_filter(side: Option<&str>) -> Result<buffa::EnumValue<Side>> {
    Ok(match side {
        None => Side::SideUnspecified.into(),
        Some(side) => OrdersService::parse_side(side)?.into(),
    })
}

#[derive(Clone)]
pub struct OrdersService {
    ctx: ServiceContext,
}

/// A settlement leg's identity: `(tx_id, account_code, is_debit)`.
fn leg_key(leg: &crate::models::OrderTransfer) -> (String, i32, bool) {
    (leg.tx_id.clone(), leg.account_code, leg.is_debit)
}

impl OrdersService {
    // Items each batch operation accepts: the `max_items` validation rule the
    // public contract sets on the request's `items` field.
    const MAX_BATCH_CREATE_ITEMS: usize = 20;
    const MAX_BATCH_CANCEL_ITEMS: usize = 50;
    const MAX_BATCH_REPLACE_ITEMS: usize = 50;
    // Dead-man-switch timeouts the contract takes besides 0, which disarms
    // it (its `cancel_all_after.timeout_range` rule). A test pins them to the
    // generated field docs.
    const CANCEL_ALL_AFTER_MIN_TIMEOUT_SEC: u32 = 10;
    const CANCEL_ALL_AFTER_MAX_TIMEOUT_SEC: u32 = 120;

    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    fn write_client(&self) -> OrdersServiceClient<crate::transport::SharedTransport> {
        OrdersServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        )
    }

    /// [`Self::write_client`] for `req`, which has a `dry_run` field: a dry run
    /// is sent as JSON.
    fn write_client_for<M: serde::Serialize>(
        &self,
        req: &M,
    ) -> OrdersServiceClient<crate::transport::SharedTransport> {
        OrdersServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config_for(req),
        )
    }

    fn read_client(&self) -> OrdersReadServiceClient<crate::transport::SharedTransport> {
        OrdersReadServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        )
    }

    pub async fn list_open(&self, subaccount_id: SubAccountScope) -> Result<OrdersList> {
        self.list_open_with(ListOpenOrdersOpts {
            subaccount_id,
            ..Default::default()
        })
        .await
    }

    pub async fn list_open_with(&self, opts: ListOpenOrdersOpts) -> Result<OrdersList> {
        // Only None means no trigger filter: a supplied ID is parsed.
        let trigger_id = opts
            .trigger_id
            .as_deref()
            .map(|raw| pid::parse_input(f::get_open_orders_request::TRIGGER_ID, raw, "trigger_id"))
            .transpose()?;
        let limit = check_optional_limit("list_open_orders", opts.limit, ORDER_READ_LIMIT_MAX)?;
        let lineage_id = lineage_filter(
            f::get_open_orders_request::LINEAGE_ID,
            opts.lineage_id.as_deref(),
        )?;
        let side = side_filter(opts.side.as_deref())?;
        let symbol_id = self
            .read_markets(&opts.symbols, &opts.symbol_ids, "orders.list_open")
            .await?;
        let req = GetOpenOrdersRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, opts.subaccount_id)?,
            page_token: opts.page_token.unwrap_or_default(),
            limit,
            include_attached_risk: Some(opts.include_attached_risk),
            include_attached_risk_state: Some(opts.include_attached_risk_state),
            trigger_id,
            lineage_id,
            side,
            symbol_id,
            ..Default::default()
        };
        let client = self.read_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersReadService/GetOpenOrders",
            req,
            |req, opts| client.get_open_orders_with_options(req, opts),
        )
        .await?
        .into_owned();
        let list = orders_list_from_open(&resp)?;
        // Scaled from the spot config: a load in progress is awaited, and a
        // failed one leaves the quantities unscaled.
        self.ctx.settle_catalogs().await;
        Ok(scale_orders(&self.ctx, list))
    }

    /// The account's order history, the order that ended last first. See
    /// [`Self::list_history_with`].
    pub async fn list_history(
        &self,
        subaccount_id: SubAccountScope,
        limit: Option<u32>,
    ) -> Result<OrdersList> {
        self.list_history_with(ListOrderHistoryOpts {
            subaccount_id,
            limit,
            ..Default::default()
        })
        .await
    }

    /// Order history, the order that ended last first, however long it was open:
    /// by `terminal_ts_ns`, the time the window filters too, not by
    /// `created_ts_ns`. To stop paging at a date, compare `terminal_ts_ns`. A
    /// page can hold fewer orders than `limit`, or none, and not be the last:
    /// only an empty `next_page_token` ends the list. An order that ends while
    /// you page is not on the later pages; read the first page again to see it.
    /// An order that ended without a fill is kept for at least 90 days after it
    /// ended, and may be gone after.
    pub async fn list_history_with(&self, opts: ListOrderHistoryOpts) -> Result<OrdersList> {
        crate::catalogs::Manager::check_optional_symbol(opts.symbol.as_deref())?;
        validate_time_range("orders.list_history", opts.start_ts_ns, opts.end_ts_ns)?;
        let limit = check_optional_limit("orders.list_history", opts.limit, ORDER_READ_LIMIT_MAX)?;
        let lineage_id = lineage_filter(
            f::get_order_history_request::LINEAGE_ID,
            opts.lineage_id.as_deref(),
        )?;
        let side = side_filter(opts.side.as_deref())?;
        let status = match opts
            .status
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            None => OrderStatus::OrderStatusUnspecified,
            Some("filled") => OrderStatus::Filled,
            Some("canceled") => OrderStatus::Canceled,
            Some("rejected") => OrderStatus::Rejected,
            Some(_) => {
                return Err(Error::validation(
                    "status must be filled, canceled or rejected",
                ));
            }
        };
        if (opts.symbol.is_some() || opts.symbol_id.is_some())
            && !(opts.symbols.is_empty() && opts.symbol_ids.is_empty())
        {
            return Err(Error::validation(
                "orders.list_history accepts symbol or symbol_id, or symbols or symbol_ids, not both",
            ));
        }
        let mut symbol_ids = self
            .read_markets(&opts.symbols, &opts.symbol_ids, "orders.list_history")
            .await?;
        // A market name is resolved, or checked against the ID given with it,
        // through the catalog.
        if opts
            .symbol
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        {
            self.ctx.wait_for_catalogs().await?;
        }
        if let Some(sid) = opts.symbol_id {
            if sid == 0 {
                return Err(Error::validation(
                    "symbol_id must be non-zero when explicitly supplied",
                ));
            }
            self.ctx.catalogs.require_symbol_matches_id(
                opts.symbol.as_deref(),
                sid,
                "orders.list_history",
            )?;
            symbol_ids.push(sid);
        } else if let Some(symbol) =
            crate::catalogs::Manager::normalize_raw_symbol_filter(opts.symbol.as_deref())
        {
            let resolved = self
                .ctx
                .catalogs
                .symbol_id_for_symbol(&symbol)
                .ok_or_else(|| self.ctx.catalogs.unknown_order_symbol(&symbol))?;
            symbol_ids.push(resolved);
        }
        // Only None means no trigger filter: a supplied ID is parsed.
        let trigger_id = opts
            .trigger_id
            .as_deref()
            .map(|raw| {
                pid::parse_input(f::get_order_history_request::TRIGGER_ID, raw, "trigger_id")
            })
            .transpose()?;
        let req = GetOrderHistoryRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, opts.subaccount_id)?,
            symbol_id: symbol_ids,
            page_token: opts.page_token.unwrap_or_default(),
            // None omits the limit for the server's default.
            limit,
            include_attached_risk: Some(opts.include_attached_risk),
            include_attached_risk_state: Some(opts.include_attached_risk_state),
            trigger_id,
            start_ts_ns: opts.start_ts_ns,
            end_ts_ns: opts.end_ts_ns,
            lineage_id,
            side,
            status: status.into(),
            ..Default::default()
        };
        let client = self.read_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersReadService/GetOrderHistory",
            req,
            |req, opts| client.get_order_history_with_options(req, opts),
        )
        .await?
        .into_owned();
        let list = orders_list_from_history(&resp)?;
        self.ctx.settle_catalogs().await;
        Ok(scale_orders(&self.ctx, list))
    }

    /// An order read's markets, by name or by ID (not both), each read once:
    /// repeats are dropped, and reading stops at a blank name, a name the
    /// catalog does not list, a market of 0 or the 101st distinct market.
    /// The catalog is awaited at the first name: an empty list sends no
    /// filter and waits for nothing.
    async fn read_markets(
        &self,
        symbols: &[String],
        symbol_ids: &[u32],
        label: &str,
    ) -> Result<Vec<u32>> {
        if !symbols.is_empty() && !symbol_ids.is_empty() {
            return Err(Error::validation(format!(
                "{label} accepts symbols or symbol_ids, not both"
            )));
        }
        let mut markets = ReadMarkets::default();
        for id in symbol_ids {
            markets.add(*id, label)?;
        }
        for (index, name) in symbols.iter().enumerate() {
            let name = name.trim();
            if name.is_empty() {
                return Err(Error::validation(format!(
                    "{label} symbols[{index}] must not be blank; leave symbols out to match every market"
                )));
            }
            if index == 0 {
                self.ctx.wait_for_catalogs().await?;
            }
            markets.add(self.ctx.catalogs.require_order_symbol_id(name)?, label)?;
        }
        Ok(markets.ids)
    }

    /// One order by its key. An order that ended without a fill is found for at
    /// least 90 days after it ended, and may be not found after.
    pub async fn get(
        &self,
        key: OrderKey,
        subaccount_id: SubAccountScope,
    ) -> Result<GetOrderResult> {
        self.get_with(GetOrderOpts {
            key,
            subaccount_id,
            include_attached_risk: false,
            include_attached_risk_state: false,
            include_execution_history: None,
            limit: None,
            page_token: None,
        })
        .await
    }

    pub async fn get_with(&self, opts: GetOrderOpts) -> Result<GetOrderResult> {
        if opts.include_execution_history == Some(false)
            && (opts.limit.is_some()
                || opts
                    .page_token
                    .as_deref()
                    .is_some_and(|token| !token.is_empty()))
        {
            return Err(Error::validation(
                "orders.get limit and page_token require include_execution_history",
            ));
        }
        let limit = check_optional_limit("orders.get", opts.limit, ORDER_READ_LIMIT_MAX)?;
        let key = Self::encode_get_order_key(&opts.key)?;
        let req = GetOrderRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, opts.subaccount_id)?,
            key: Some(key.clone()),
            include_attached_risk: Some(opts.include_attached_risk),
            include_attached_risk_state: Some(opts.include_attached_risk_state),
            include_execution_history: opts.include_execution_history,
            limit,
            page_token: opts.page_token.unwrap_or_default(),
            ..Default::default()
        };
        let client = self.read_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersReadService/GetOrder",
            req,
            |req, opts| client.get_order_with_options(req, opts),
        )
        .await?
        .into_owned();
        let mut result = get_order_from_proto(&resp)?;
        // A read by key must answer the order it asked for.
        if let Some(order) = &result.order {
            match &key {
                get_order_request::Key::OrderId(id) => {
                    let requested = pid::text(f::get_order_request::ORDER_ID, *id);
                    require_echoed_id("GetOrder", "order_id", &order.order_id, &requested)?
                }
                get_order_request::Key::ClientOrderId(id) => {
                    require_echoed_id("GetOrder", "client_order_id", &order.client_order_id, id)?
                }
            }
        }
        self.ctx.settle_catalogs().await;
        if let Some(order) = result.order.as_mut() {
            scale_order(&self.ctx.catalogs, order);
        }
        for trade in &mut result.trades {
            scale_trade(&self.ctx.catalogs, trade);
        }
        Ok(result)
    }

    /// Poll [`Self::get`] until the order is terminal (`status` `filled`,
    /// `canceled` or `rejected`) and projected trade quantities sum to order
    /// `cum_qty`.
    ///
    /// GetOrder can report `cum_qty` before every fill is visible on the trades
    /// list. Prefer this helper after fills
    /// instead of treating a single get as final trade projection.
    /// `executions_complete` alone is not completion: it is also true for a
    /// working order whose fills so far are all recorded, for example after a
    /// partial fill, so such an order keeps the wait polling until it ends or
    /// the timeout passes. To check the trades recorded so far on a working
    /// order, read it with [`Self::get`] and compare its trades to `cum_qty`.
    ///
    /// Each poll reads every execution page; the result holds the last poll's
    /// order, trades and transfers with that read's `executions_complete`. A
    /// settlement leg a later page repeats (the same leg key
    /// `(tx_id, account_code, is_debit)`, as the contract repeats a match's
    /// legs on each page holding one of its fills) is kept once, where it
    /// first appeared. Legs that share a `tx_id` but differ in `account_code`
    /// or `is_debit` are different legs and are all kept.
    /// `timeout` (15 s when zero) bounds the whole wait, page reads included;
    /// a read that finishes after it is no success.
    /// A `next_page_token` that repeats a page token of the same poll returns
    /// [`Error::ResponseContract`].
    pub async fn wait_for_order_trades_complete(
        &self,
        key: OrderKey,
        timeout: Duration,
    ) -> Result<GetOrderResult> {
        wait_for_trades_complete(&key, timeout, || {
            self.get_order_execution_pages(key.clone())
        })
        .await
    }

    async fn get_order_execution_pages(&self, mut key: OrderKey) -> Result<GetOrderResult> {
        let mut page_token = None;
        let mut requested = std::collections::HashSet::new();
        let mut trades = Vec::new();
        let mut transfers: Vec<crate::models::OrderTransfer> = Vec::new();
        // The leg keys `(tx_id, account_code, is_debit)` of the legs earlier
        // pages carried. The contract repeats a match's settlement legs on
        // every page that holds one of its fills: a leg an earlier page carried
        // is the same leg and is kept once, where it first appeared. Legs that
        // share a `tx_id` but differ in `account_code` or `is_debit` are
        // different legs and are all kept. Legs within one page are all kept,
        // and a leg without a `tx_id` is never merged.
        let mut earlier_legs = std::collections::HashSet::new();
        let mut order = None;
        loop {
            let page = self
                .get_with(GetOrderOpts {
                    key: key.clone(),
                    subaccount_id: SubAccountScope::Default,
                    include_attached_risk: false,
                    include_attached_risk_state: false,
                    include_execution_history: Some(true),
                    limit: None,
                    page_token,
                })
                .await?;
            if let Some(ref item) = page.order {
                if !item.order_id.is_empty() {
                    key = OrderKey::OrderId(item.order_id.clone());
                }
                order = page.order;
            }
            trades.extend(page.trades);
            let first_new = transfers.len();
            transfers.extend(
                page.transfers
                    .into_iter()
                    .filter(|leg| leg.tx_id.is_empty() || !earlier_legs.contains(&leg_key(leg))),
            );
            earlier_legs.extend(
                transfers[first_new..]
                    .iter()
                    .filter(|leg| !leg.tx_id.is_empty())
                    .map(leg_key),
            );
            if page.next_page_token.is_empty() {
                return Ok(GetOrderResult {
                    order,
                    trades,
                    transfers,
                    next_page_token: String::new(),
                    executions_complete: page.executions_complete,
                });
            }
            if !requested.insert(page.next_page_token.clone()) {
                return Err(Error::response_contract(
                    "GetOrder",
                    "next_page_token repeats an earlier page token",
                ));
            }
            page_token = Some(page.next_page_token);
        }
    }

    fn encode_get_order_key(key: &OrderKey) -> Result<get_order_request::Key> {
        match key {
            OrderKey::OrderId(oid) => Ok(get_order_request::Key::OrderId(pid::parse_input(
                f::get_order_request::ORDER_ID,
                oid,
                "order_id",
            )?)),
            OrderKey::ClientOrderId(cid) => Ok(get_order_request::Key::ClientOrderId(
                require_client_style_id(cid, "client_order_id")?,
            )),
        }
    }

    /// A cancel's key, refused as [`order_key_order_id`] and
    /// [`order_key_client_order_id`] refuse it.
    fn encode_cancel_order_key(key: &OrderKey) -> Result<cancel_order_request::Key> {
        match key {
            OrderKey::OrderId(oid) => Ok(cancel_order_request::Key::OrderId(order_key_order_id(
                f::cancel_order_request::ORDER_ID,
                oid,
            )?)),
            OrderKey::ClientOrderId(cid) => Ok(cancel_order_request::Key::ClientOrderId(
                order_key_client_order_id(
                    cid,
                    "client_order_id",
                    CANCEL_KEY_REQUIRED,
                    violation_text::ID_PATTERN,
                )?,
            )),
        }
    }

    /// A modify's key, refused as [`Self::encode_cancel_order_key`] refuses
    /// it. A mistake that could reach the wire (a zero order ID, a client
    /// order ID that breaks its rule) is held in `held` at the key's place in
    /// the server's order, `KEY_RANK`.
    fn encode_modify_order_key(
        key: &OrderKey,
        held: &mut HeldRule,
    ) -> Result<modify_order_request::Key> {
        const KEY_RANK: Rank = (0, 0, 1);
        match key {
            OrderKey::OrderId(oid) => Ok(modify_order_request::Key::OrderId(
                held_order_key_order_id(f::modify_order_request::ORDER_ID, oid, held, KEY_RANK)?,
            )),
            OrderKey::ClientOrderId(cid) => Ok(modify_order_request::Key::ClientOrderId(
                held.note(
                    KEY_RANK,
                    order_key_client_order_id(
                        cid,
                        "client_order_id",
                        None,
                        violation_text::ID_PATTERN,
                    ),
                )?
                .unwrap_or_default(),
            )),
        }
    }

    /// Batch replace item `index`'s key, refused as
    /// [`Self::encode_modify_order_key`] refuses it, a client order ID's
    /// violation at `items[i].client_order_id`.
    fn encode_batch_replace_key(
        key: &OrderKey,
        index: usize,
        held: &mut HeldRule,
        rank: Rank,
    ) -> Result<batch_replace_order_item::Key> {
        match key {
            OrderKey::OrderId(oid) => Ok(batch_replace_order_item::Key::OrderId(
                held_batch_order_key_order_id(
                    f::batch_replace_order_item::ORDER_ID,
                    oid,
                    index,
                    held,
                    rank,
                )?,
            )),
            OrderKey::ClientOrderId(cid) => Ok(batch_replace_order_item::Key::ClientOrderId(
                held.note(
                    rank,
                    order_key_client_order_id(
                        cid,
                        &format!("items[{index}].client_order_id"),
                        None,
                        violation_text::ID_PATTERN,
                    ),
                )?
                .unwrap_or_default(),
            )),
        }
    }

    fn require_quote_quantity_scale(market: &Market) -> Result<u32> {
        market.quote_quantity_scale.ok_or_else(|| {
            Error::validation(format!(
                "quote quantity scale for {:?} is unavailable; await client.wait_for_catalogs() before sizing an order by a quote amount",
                market.symbol
            ))
        })
    }

    /// A batch's item count. Too many items is refused with
    /// `ERROR_CODE_BATCH_TOO_LARGE`. An empty batch is held in `held` (rank
    /// after the request ID, before the items) as `ERROR_CODE_VALIDATION_ERROR`
    /// with the violation `items` under `empty_rule`, the rule the server
    /// names: batch create's own `min_items`, the contract's
    /// `repeated.min_items` otherwise.
    fn validate_batch_size(
        operation: &str,
        len: usize,
        max_items: usize,
        empty_rule: &str,
        held: &mut HeldRule,
    ) -> Result<()> {
        if len > max_items {
            let message = format!("{operation} accepts at most {max_items} items; received {len}");
            // Batch create's handler names the items.
            if operation == "batch_create" {
                return Err(order_field_refusal(
                    leg_codes::BATCH_TOO_LARGE,
                    "items".to_owned(),
                    "max_items",
                    &message,
                ));
            }
            return Err(order_code_refusal(leg_codes::BATCH_TOO_LARGE, message));
        }
        if len == 0 {
            held.hold(
                BATCH_EMPTY_RANK,
                violation_text::rule_refusal(
                    "items",
                    empty_rule,
                    format!("{operation} requires at least one item"),
                    // Batch create's handler names the empty batch itself, in
                    // its own words; the contract's rule has a fixed text.
                    if empty_rule == "min_items" {
                        format!("{operation} requires at least one item")
                    } else {
                        violation_text::min_items(1)
                    },
                ),
            );
        }
        Ok(())
    }

    /// Build the transport-independent [`OrderIntent`] shared by single and batch
    /// create. The flat public params (`order_type`/`time_in_force`/`post_only`)
    /// are mapped onto the appropriate execution variant. The services resolve
    /// the market themselves and call [`Self::order_intent_for_market`].
    #[cfg(test)]
    fn order_intent_from_params(&self, params: &CreateOrderParams) -> Result<OrderIntent> {
        let mut held = HeldRule::default();
        let intent = self
            .intent_market(
                &params.symbol,
                params.symbol_id,
                RuleIds::Handler,
                &mut held,
            )
            .and_then(|market| {
                self.order_intent_for_market(params, &market, RuleIds::Handler, &mut held)
            });
        held.settle(intent)
    }

    /// The market an order intent names. `symbol_id` 0 names none: that is
    /// held in `held` as `ERROR_CODE_VALIDATION_ERROR` with the violation
    /// `order.symbol_id` the server gives under `rules` (`required` in
    /// create's handler, the contract's `uint32.gt` otherwise), and the rest
    /// of the order is checked against the market its name names, if any.
    fn intent_market(
        &self,
        symbol: &str,
        symbol_id: Option<u32>,
        rules: RuleIds,
        held: &mut HeldRule,
    ) -> Result<Market> {
        // No market at all: the order check's first rule.
        if symbol_id.is_none() && symbol.trim().is_empty() {
            return Err(order_field_refusal(
                leg_codes::SYMBOL_REQUIRED,
                "order.symbol_id".to_owned(),
                "required",
                "an order names its market by symbol or symbol_id",
            ));
        }
        if symbol_id == Some(0) {
            let (rule_id, detail) = match rules {
                RuleIds::Handler => ("required", SYMBOL_ID_ZERO.to_owned()),
                RuleIds::Contract => ("uint32.gt", violation_text::greater_than(0)),
            };
            let refusal =
                violation_text::rule_refusal("order.symbol_id", rule_id, SYMBOL_ID_ZERO, detail);
            held.hold_at(rules.rank(IntentRule::SymbolId), refusal.clone());
            if symbol.trim().is_empty() {
                return Err(refusal);
            }
            return self.ctx.catalogs.require_order_market(symbol, None);
        }
        self.ctx.catalogs.require_order_market(symbol, symbol_id)
    }

    /// The [`OrderIntent`] of `params` for a market already resolved: the ID
    /// sent, every scale and every symbol check come from `pair`. A mistake
    /// only a validation rule covers is held in `held`, named with `rules`'
    /// rule IDs, and the intent is checked on.
    fn order_intent_for_market(
        &self,
        params: &CreateOrderParams,
        pair: &Market,
        rules: RuleIds,
        held: &mut HeldRule,
    ) -> Result<OrderIntent> {
        let symbol = pair.symbol.as_str();
        let mut intent = OrderIntent {
            symbol_id: pair.symbol_id,
            side: match params.side {
                CreateSide::Buy => Side::Buy.into(),
                CreateSide::Sell => Side::Sell.into(),
            },
            ..Default::default()
        };
        // Each mistake that could reach the wire is held at its place in the
        // server's order, and the intent is checked on.
        let rank = |mistake| rules.rank(mistake);
        if let Some(client_order_id) = held
            .note_at(
                rank(IntentRule::ClientOrderId),
                new_order_client_order_id_format(params.client_order_id.as_deref()),
            )?
            .flatten()
        {
            held.note_at(
                rank(IntentRule::ReservedPrefix),
                refuse_reserved_prefix(&client_order_id, Some("order.client_order_id")),
            )?;
            intent.client_order_id = client_order_id;
        }
        // A market order is always IOC; a limit order only with IOC.
        let ioc = match params.order_type {
            CreateOrderType::Market => true,
            CreateOrderType::Limit => matches!(params.time_in_force, Some(CreateTimeInForce::Ioc)),
        };
        intent.sizing = match (
            &params.quantity,
            &params.max_quote_debit_scaled,
            &params.quote_proceeds_scaled,
        ) {
            (Some(quantity), None, None) => match past_the_step(quantity, pair, "qty") {
                // Held where the API checks the pair's grid, after its order
                // check; the order is never sent with the stand-in.
                Some(message) => {
                    held.hold_at(
                        rank(IntentRule::QtyStep),
                        order_field_refusal(
                            leg_codes::QTY_STEP_SIZE,
                            "order.base_qty_scaled".to_owned(),
                            "step_size",
                            &message,
                        ),
                    );
                    Some(order_intent::Sizing::BaseQtyScaled(STEP_STAND_IN))
                }
                None => held
                    .note_at(
                        rank(IntentRule::SizeNotPositive),
                        coded_size(
                            quantity,
                            crate::QuantityDomain::OrderBase,
                            pair.base_quantity_scale,
                            pair,
                            "order.base_qty_scaled",
                            "qty must be positive",
                        ),
                    )?
                    .map(order_intent::Sizing::BaseQtyScaled),
            },
            (None, Some(max_quote_debit), None) => {
                // A pair's scale is looked up after the sub-account.
                let quote_scale = match Self::require_quote_quantity_scale(pair) {
                    Ok(scale) => scale,
                    Err(err) => return Err(held.after_lookup(err)),
                };
                // The contract's `order_intent.max_quote_debit_eligibility`
                // rule: a BUY market IOC or BUY limit IOC only.
                let buy = matches!(params.side, CreateSide::Buy);
                if !buy || !ioc {
                    held.hold_at(
                            rank(IntentRule::Eligibility { ioc_only: buy }),
                            sizing_eligibility_refusal(
                                rules,
                                "order.max_quote_debit_scaled",
                                if buy { "ioc_only" } else { "buy_only" },
                                "order_intent.max_quote_debit_eligibility",
                                violation_text::MAX_QUOTE_DEBIT_ELIGIBILITY,
                                "max_quote_debit_scaled is valid only for BUY market IOC or BUY limit IOC orders",
                            ),
                        );
                }
                held.note_at(
                    rank(IntentRule::SizeNotPositive),
                    coded_size(
                        max_quote_debit,
                        crate::QuantityDomain::OrderQuote,
                        quote_scale,
                        pair,
                        "order.max_quote_debit_scaled",
                        "quote amount must be positive",
                    ),
                )?
                .map(order_intent::Sizing::MaxQuoteDebitScaled)
            }
            (None, None, Some(quote_proceeds)) => {
                // A pair's scale is looked up after the sub-account.
                let quote_scale = match Self::require_quote_quantity_scale(pair) {
                    Ok(scale) => scale,
                    Err(err) => return Err(held.after_lookup(err)),
                };
                // The contract's `order_intent.quote_proceeds_eligibility`
                // rule: a SELL market IOC or SELL limit IOC only.
                let sell = matches!(params.side, CreateSide::Sell);
                if !sell || !ioc {
                    held.hold_at(
                            rank(IntentRule::Eligibility { ioc_only: sell }),
                            sizing_eligibility_refusal(
                                rules,
                                "order.quote_proceeds_scaled",
                                if sell { "ioc_only" } else { "sell_only" },
                                "order_intent.quote_proceeds_eligibility",
                                violation_text::QUOTE_PROCEEDS_ELIGIBILITY,
                                "quote_proceeds_scaled is valid only for SELL market IOC or SELL limit IOC orders",
                            ),
                        );
                }
                // A quote proceeds order carries no attached risk: the order
                // check's rule, which request validation does not have.
                if rules == RuleIds::Handler && params.attached_risk.is_some() {
                    held.hold_at(
                        rank(IntentRule::NoAttachedRisk),
                        violation_text::rule_refusal(
                            "order.quote_proceeds_scaled",
                            "no_attached_risk",
                            NO_ATTACHED_RISK,
                            NO_ATTACHED_RISK,
                        ),
                    );
                }
                held.note_at(
                    rank(IntentRule::SizeNotPositive),
                    coded_size(
                        quote_proceeds,
                        crate::QuantityDomain::OrderQuote,
                        quote_scale,
                        pair,
                        "order.quote_proceeds_scaled",
                        "quote_proceeds_scaled must be positive",
                    ),
                )?
                .map(order_intent::Sizing::QuoteProceedsScaled)
            }
            (None, None, None) => {
                // The contract's required `sizing` oneof, which create's
                // handler names with the same field and rule.
                held.hold_at(
                    rank(IntentRule::SizingMissing),
                    violation_text::rule_refusal(
                        "order.sizing",
                        "required",
                        SIZING_MISSING,
                        match rules {
                            RuleIds::Handler => SIZING_MISSING,
                            RuleIds::Contract => violation_text::ONEOF_REQUIRED,
                        },
                    ),
                );
                None
            }
            // Two sizes, which the wire cannot carry.
            _ => {
                return Err(Error::validation(
                    "set exactly one of quantity, max_quote_debit_scaled or quote_proceeds_scaled",
                ));
            }
        };
        let display_qty_scaled = match params.display_quantity.as_ref() {
            None => 0,
            Some(display) => {
                if display.as_scaled() <= 0 {
                    return Err(Error::validation("display_quantity must be positive"));
                }
                // As the account cell answers it: its code alone.
                if let Some(message) = past_the_step(display, pair, "display_quantity") {
                    return Err(order_code_refusal(
                        leg_codes::ICEBERG_DISPLAY_INVALID,
                        message,
                    ));
                }
                resolve_qty_scaled(
                    display,
                    pair.base_quantity_scale,
                    Some(symbol),
                    Some(pair.symbol_id),
                )?
            }
        };
        let display_refused = || {
            order_code_refusal(
                leg_codes::ICEBERG_NOT_ALLOWED,
                "display_quantity is valid only for limit GTC or limit GTD orders",
            )
        };
        let tif_refused =
            |message: &str| order_code_refusal(leg_codes::INVALID_TIME_IN_FORCE, message);
        let peg_refused = |message: &str| {
            order_field_refusal(
                leg_codes::INVALID_PEG,
                "order.peg".to_owned(),
                "combination",
                message,
            )
        };
        intent.fee_asset = match params.fee_asset.unwrap_or(FeeAsset::Quote) {
            FeeAsset::Quote => ProtoFeeAsset::Quote.into(),
            FeeAsset::Base if matches!(params.side, CreateSide::Buy) => ProtoFeeAsset::Base.into(),
            FeeAsset::Base => {
                // The server's code, field and rule for the same refusal.
                held.hold_at(
                    rank(IntentRule::FeeAsset),
                    order_field_refusal(
                        leg_codes::FEE_ASSET_NOT_ALLOWED,
                        "order.fee_asset".to_owned(),
                        "sell_quote_only",
                        "fee_asset=base is only valid for BUY orders",
                    ),
                );
                ProtoFeeAsset::Base.into()
            }
        };
        intent.self_trade_prevention_mode = stp_mode(params.self_trade_prevention);
        let post_only = params.post_only.unwrap_or(false);
        intent.execution = Some(match params.order_type {
            CreateOrderType::Market => {
                // The contract's only market execution is `market_ioc`: market
                // orders always execute as immediate-or-cancel. Any other time
                // in force is refused, never sent as IOC; gtd just below.
                match params.time_in_force {
                    None | Some(CreateTimeInForce::Ioc | CreateTimeInForce::Gtd) => {}
                    Some(CreateTimeInForce::Gtc) => {
                        held.hold_at(
                            rank(IntentRule::Execution),
                            tif_refused("tif=gtc is only valid for limit orders"),
                        );
                    }
                    Some(CreateTimeInForce::Fok) => {
                        held.hold_at(
                            rank(IntentRule::Execution),
                            tif_refused("tif=fok is only valid for limit orders"),
                        );
                    }
                }
                if matches!(params.time_in_force, Some(CreateTimeInForce::Gtd))
                    || params.expire_at.is_some()
                {
                    held.hold_at(
                        rank(IntentRule::Execution),
                        tif_refused("tif=gtd / expire_at is only valid for limit orders"),
                    );
                }
                if post_only {
                    held.hold_at(
                        rank(IntentRule::Execution),
                        order_code_refusal(
                            leg_codes::POST_ONLY_LIMIT_ONLY,
                            "post_only is not supported for market orders",
                        ),
                    );
                }
                if params.price.is_some() {
                    return Err(Error::validation(
                        "price is not valid for market orders; use market_client_ref_price for a reservation reference",
                    ));
                }
                if params.display_quantity.is_some() {
                    held.hold_at(rank(IntentRule::Execution), display_refused());
                }
                if params.peg.is_some() {
                    held.hold_at(
                        rank(IntentRule::Peg),
                        peg_refused("peg is valid only for limit orders"),
                    );
                }
                let mut market = MarketIoc::default();
                if let Some(ref_price) = params.market_client_ref_price.as_ref() {
                    // An explicit value is sent as given, never omitted: one
                    // that is not positive is refused before sending, as the
                    // order check refuses it.
                    ref_price.compatible_with(Some(symbol))?;
                    let ticks = ref_price.as_ticks();
                    if ticks <= 0 {
                        held.hold_at(
                            rank(IntentRule::RefPrice),
                            order_field_refusal(
                                leg_codes::BAD_PRICE,
                                "order.market_ioc.client_ref_price_ticks".to_owned(),
                                "positive",
                                "market_client_ref_price must be positive",
                            ),
                        );
                    }
                    market.client_ref_price_ticks = Some(ticks);
                }
                market.max_slippage = match params.market_max_slippage {
                    Some(MaxSlippage::Ticks(value)) if value > 0 => {
                        Some(market_ioc::MaxSlippage::MaxSlippageTicks(value))
                    }
                    Some(MaxSlippage::Bps(value)) => {
                        let max = match params.side {
                            CreateSide::Buy => MAX_BPS,
                            CreateSide::Sell => MAX_SELLING_SLIPPAGE_BPS,
                        };
                        // The contract's range takes 10000; the side's maximum is the
                        // handler's.
                        let in_range = (1..=MAX_BPS).contains(&value);
                        held.note_at(
                            rank(IntentRule::Slippage { in_range }),
                            validate_market_slippage_bps(value, max),
                        )?;
                        Some(market_ioc::MaxSlippage::MaxSlippageBps(value))
                    }
                    Some(_) => {
                        held.hold_at(
                            rank(IntentRule::Slippage { in_range: false }),
                            order_field_refusal(
                                leg_codes::MAX_SLIPPAGE_INVALID,
                                "order.market_ioc.max_slippage_ticks".to_owned(),
                                "positive",
                                "market_max_slippage must be positive",
                            ),
                        );
                        None
                    }
                    None => None,
                };
                order_intent::Execution::MarketIoc(Box::new(market))
            }
            CreateOrderType::Limit => {
                if params.market_max_slippage.is_some() {
                    return Err(Error::validation(
                        "market_max_slippage is only valid for market orders",
                    ));
                }
                if params.market_client_ref_price.is_some() {
                    return Err(Error::validation(
                        "market_client_ref_price is only valid for market orders",
                    ));
                }
                // The contract's limit prices are positive: 0 is no price.
                // Either is refused with `ERROR_CODE_BAD_PRICE` and the
                // violation of the execution sent's `price_ticks`.
                let price_refused = |message: &str| {
                    let execution = match params.time_in_force {
                        Some(CreateTimeInForce::Ioc) => "limit_ioc",
                        Some(CreateTimeInForce::Fok) => "limit_fok",
                        Some(CreateTimeInForce::Gtd) => "limit_gtd",
                        Some(CreateTimeInForce::Gtc) | None => "limit_gtc",
                    };
                    order_field_refusal(
                        leg_codes::BAD_PRICE,
                        format!("order.{execution}.price_ticks"),
                        "positive",
                        message,
                    )
                };
                let price_ticks = match params.price.as_ref() {
                    None => {
                        held.hold_at(
                            rank(IntentRule::Price),
                            price_refused(
                                "price is required for limit orders (use Price::from_decimal or Price::from_ticks)",
                            ),
                        );
                        0
                    }
                    Some(price) => {
                        let ticks = resolve_price_ticks(price, Some(symbol))?;
                        if ticks <= 0 {
                            held.hold_at(
                                rank(IntentRule::Price),
                                price_refused("price must be positive for a limit order"),
                            );
                        }
                        ticks
                    }
                };
                match params.time_in_force {
                    Some(CreateTimeInForce::Ioc) => {
                        if post_only {
                            held.hold_at(
                                rank(IntentRule::Execution),
                                order_code_refusal(
                                    leg_codes::INVALID_ORDER_FLAGS,
                                    "post_only is not supported for ioc limit orders",
                                ),
                            );
                        }
                        if params.expire_at.is_some() {
                            held.hold_at(
                                rank(IntentRule::Execution),
                                tif_refused("expire_at is only valid for limit GTD orders"),
                            );
                        }
                        if params.display_quantity.is_some() {
                            held.hold_at(rank(IntentRule::Execution), display_refused());
                        }
                        order_intent::Execution::LimitIoc(Box::new(LimitIoc {
                            price_ticks,
                            ..Default::default()
                        }))
                    }
                    Some(CreateTimeInForce::Fok) => {
                        if post_only {
                            held.hold_at(
                                rank(IntentRule::Execution),
                                order_code_refusal(
                                    leg_codes::INVALID_ORDER_FLAGS,
                                    "post_only is not supported for fok limit orders",
                                ),
                            );
                        }
                        if params.expire_at.is_some() {
                            held.hold_at(
                                rank(IntentRule::Execution),
                                tif_refused("expire_at is only valid for limit GTD orders"),
                            );
                        }
                        if params.display_quantity.is_some() {
                            held.hold_at(rank(IntentRule::Execution), display_refused());
                        }
                        order_intent::Execution::LimitFok(Box::new(LimitFok {
                            price_ticks,
                            ..Default::default()
                        }))
                    }
                    Some(CreateTimeInForce::Gtd) => {
                        let mut limit = LimitGtd {
                            price_ticks,
                            post_only,
                            display_qty_scaled,
                            ..Default::default()
                        };
                        match params.expire_at {
                            None => held.hold_at(
                                rank(IntentRule::Expiry { missing: true }),
                                order_field_refusal(
                                    leg_codes::INVALID_TIME_IN_FORCE,
                                    "order.limit_gtd.expire_at".to_owned(),
                                    "timestamp",
                                    "tif=gtd requires expire_at",
                                ),
                            ),
                            Some(expire_at) => {
                                if let Some(expire_at) = held.note_at(
                                    rank(IntentRule::Expiry { missing: false }),
                                    validate_gtd_expire_at(expire_at, SystemTime::now()),
                                )? {
                                    *limit.expire_at.get_or_insert_default() = expire_at;
                                }
                            }
                        }
                        order_intent::Execution::LimitGtd(Box::new(limit))
                    }
                    // gtc or unspecified
                    _ => {
                        if params.expire_at.is_some() {
                            held.hold_at(
                                rank(IntentRule::Execution),
                                tif_refused("expire_at is only valid for limit GTD orders"),
                            );
                        }
                        order_intent::Execution::LimitGtc(Box::new(LimitGtc {
                            price_ticks,
                            post_only,
                            display_qty_scaled,
                            ..Default::default()
                        }))
                    }
                }
            }
        });
        if let Some(peg) = params.peg.as_ref() {
            // The contract never combines a peg with quote sizing or attached
            // risk; a market order was refused above.
            if params.max_quote_debit_scaled.is_some() || params.quote_proceeds_scaled.is_some() {
                held.hold_at(
                    rank(IntentRule::Peg),
                    peg_refused(
                        "peg needs base quantity sizing: it cannot be combined with max_quote_debit_scaled or quote_proceeds_scaled",
                    ),
                );
            } else if params.attached_risk.is_some() {
                held.hold_at(
                    rank(IntentRule::Peg),
                    peg_refused("peg cannot be combined with attached_risk"),
                );
            }
            *intent.peg.get_or_insert_default() = StaticPeg {
                reference: match peg.reference {
                    PegReference::BestBid => ProtoPegReference::BEST_BID.into(),
                    PegReference::BestAsk => ProtoPegReference::BEST_ASK.into(),
                },
                offset_increments: peg.offset_increments,
                ..Default::default()
            };
        }
        if let Some(risk) = params.attached_risk.as_ref() {
            let policy = self.encode_attached_risk(
                risk,
                Some(symbol),
                Some(params.side),
                "order.attached_risk",
                rules,
                (
                    held,
                    RiskPlaces {
                        oco: rank(IntentRule::Oco),
                        side: rank(IntentRule::TrailingSide),
                        later: rank(IntentRule::RiskLater),
                    },
                ),
            );
            if let Some(policy) = held.note_at(rank(IntentRule::RiskLeg), policy)? {
                *intent.attached_risk.get_or_insert_default() = policy;
            }
        }
        Ok(intent)
    }

    #[cfg(test)]
    fn encode_create_params(&self, params: &CreateOrderParams) -> Result<CreateOrderRequest> {
        self.encode_create_checked(params).map(|(req, _)| req)
    }

    /// The create request of `params` and the market it names, refused
    /// before sending as [`HeldRule`] orders its mistakes.
    fn encode_create_checked(
        &self,
        params: &CreateOrderParams,
    ) -> Result<(CreateOrderRequest, Market)> {
        let (subaccount_id, order, market) = self.checked_order(params)?;
        let mut req = CreateOrderRequest {
            subaccount_id,
            ..Default::default()
        };
        *req.order.get_or_insert_default() = order;
        Ok((req, market))
    }

    /// The sub-account, intent and market of an order to create or preview,
    /// refused before sending as the API refuses both: it authorizes the
    /// sub-account, then checks the order with its one order check, under
    /// its rule IDs ([`RuleIds::Handler`]) and in its order ([`HeldRule`]).
    fn checked_order(
        &self,
        params: &CreateOrderParams,
    ) -> Result<(Option<u64>, OrderIntent, Market)> {
        let subaccount_id = scope::resolve_subaccount(&self.ctx, params.subaccount_id)?;
        let mut held = HeldRule::default();
        let encoded = self
            .intent_market(
                &params.symbol,
                params.symbol_id,
                RuleIds::Handler,
                &mut held,
            )
            .and_then(|market| {
                let order =
                    self.order_intent_for_market(params, &market, RuleIds::Handler, &mut held)?;
                Ok((order, market))
            });
        held.settle(encoded)
            .map(|(order, market)| (subaccount_id, order, market))
    }

    /// Map the flat public [`RiskLeg`] (`order_type`/`limit_price`) onto a child
    /// [`RiskExecution`] variant. A limit child's price that is missing or
    /// not positive is refused with `ERROR_CODE_BAD_PRICE`; on an order
    /// (`leg_path`), naming the leg's `child.limit_gtc.price_ticks` (rule
    /// `positive`).
    fn encode_risk_child(
        &self,
        leg: &RiskLeg,
        symbol: Option<&str>,
        leg_name: &str,
        leg_path: Option<&str>,
    ) -> Result<RiskExecution> {
        const PRICE: &str = "child.limit_gtc.price_ticks";
        let child_ty = leg.order_type.unwrap_or(CreateOrderType::Market);
        let execution = match (child_ty, leg.limit_price.as_ref()) {
            (CreateOrderType::Market, None) => risk_execution::Execution::MarketIoc(Box::default()),
            (CreateOrderType::Market, Some(_)) => {
                return Err(Error::validation(
                    "attached_risk MARKET child must not set limit_price",
                ));
            }
            (CreateOrderType::Limit, Some(price)) => {
                risk_execution::Execution::LimitGtc(Box::new(RiskLimitGtc {
                    price_ticks: leg_price(
                        price,
                        symbol,
                        &format!("attached_risk {leg_name} limit_price"),
                        leg_codes::BAD_PRICE,
                        (leg_path, PRICE),
                    )?,
                    ..Default::default()
                }))
            }
            (CreateOrderType::Limit, None) => {
                return Err(leg_refusal(
                    leg_codes::BAD_PRICE,
                    "attached_risk LIMIT child requires limit_price",
                    (leg_path, PRICE),
                    "positive",
                ));
            }
        };
        Ok(RiskExecution {
            execution: Some(execution),
            ..Default::default()
        })
    }

    /// An attached take-profit's or stop-loss's trigger price, child and
    /// trigger price source, checked in the order the contract declares
    /// them, which is the order the API checks them in. A refused trigger
    /// price carries `ERROR_CODE_TRIGGER_PRICE_INVALID`; on an order
    /// (`leg_path`), naming the leg's `trigger_price_ticks` (rule
    /// `positive`). A mark price source, which the account's trading engine
    /// refuses after the order check, is held in `held` at `later`.
    fn encode_price_leg(
        &self,
        leg: &RiskLeg,
        symbol: Option<&str>,
        leg_name: &str,
        leg_path: Option<&str>,
        (held, later): (&mut HeldRule, Place),
    ) -> Result<(i64, RiskExecution, buffa::EnumValue<TriggerPriceSource>)> {
        const TRIGGER: &str = "trigger_price_ticks";
        let trigger_price_ticks = match leg.trigger_price.as_ref() {
            None => {
                return Err(leg_refusal(
                    leg_codes::TRIGGER_PRICE_INVALID,
                    format!("attached {leg_name} requires trigger_price"),
                    (leg_path, TRIGGER),
                    "positive",
                ));
            }
            Some(price) => leg_price(
                price,
                symbol,
                &format!("attached_risk {leg_name} trigger_price"),
                leg_codes::TRIGGER_PRICE_INVALID,
                (leg_path, TRIGGER),
            )?,
        };
        let child = self.encode_risk_child(leg, symbol, leg_name, leg_path)?;
        let source = held
            .note_at(later, risk_trigger_price_source(leg.trigger_price_source))?
            .unwrap_or_else(|| TriggerPriceSource::MarkPrice.into());
        Ok((trigger_price_ticks, child, source))
    }

    /// An attached trailing stop, its fields checked in the order the
    /// contract declares them, which is the order the API checks them in:
    /// its distance, slippage cap, activation price, trigger price source,
    /// then its maximum price. Refusals carry the codes a standalone trailing
    /// stop answers for the same mistake; on an order (`leg_path`), naming
    /// the field with the order check's rule ID. Held in `held` rather than
    /// answered at once: the side rule of the maximum, the order check's
    /// last, at `places.side` (only where the request carries the parent's
    /// side, `parent_side`); a cap of 10000, a maximum below the activation
    /// price and a mark price source, which the account's trading engine
    /// refuses after the order check, at `places.later`.
    #[allow(deprecated)]
    fn encode_trailing_stop(
        &self,
        stop: &TrailingStop,
        symbol: Option<&str>,
        parent_side: Option<CreateSide>,
        (risk_field, leg_path): (&str, Option<&str>),
        (held, places): (&mut HeldRule, RiskPlaces),
    ) -> Result<TrailingStopPolicy> {
        // `order_type` is not on the trailing-stop policy wire; the child
        // follows from the buy-back limit.
        if stop.order_type.is_some() {
            return Err(Error::validation(
                "attached trailing_stop takes no order_type: its child is a limit IOC at \
                 limit_price when the order sells, and a market order when it buys",
            ));
        }
        let trailing_distance = Some(match stop.distance.ok_or_else(|| {
            leg_refusal(
                leg_codes::TRAILING_DISTANCE_INVALID,
                "attached trailing_stop requires trailing_distance_ticks or trailing_distance_bps",
                (leg_path, "trailing_distance"),
                "required",
            )
        })? {
            TrailingDistance::Ticks(v) => {
                if v <= 0 {
                    return Err(leg_refusal(
                        leg_codes::TRAILING_DISTANCE_INVALID,
                        "trailing_distance_ticks must be positive",
                        (leg_path, "trailing_distance_ticks"),
                        "positive",
                    ));
                }
                trailing_stop_policy::TrailingDistance::TrailingDistanceTicks(v)
            }
            TrailingDistance::Bps(v) => {
                if !(1..=MAX_BPS).contains(&v) {
                    return Err(leg_refusal(
                        leg_codes::TRAILING_DISTANCE_INVALID,
                        format!("trailing_distance_bps must be between 1 and {MAX_BPS}"),
                        (leg_path, "trailing_distance_bps"),
                        "range",
                    ));
                }
                trailing_stop_policy::TrailingDistance::TrailingDistanceBps(v)
            }
        });
        let mut proto = TrailingStopPolicy {
            trailing_distance,
            ..Default::default()
        };
        if let Some(slip) = stop.max_slippage {
            proto.max_slippage = Some(match slip {
                MaxSlippage::Ticks(v) => {
                    if v <= 0 {
                        return Err(leg_refusal(
                            leg_codes::SLIPPAGE_TICKS_INVALID,
                            "max_slippage_ticks must be positive",
                            (leg_path, "max_slippage_ticks"),
                            "positive",
                        ));
                    }
                    trailing_stop_policy::MaxSlippage::MaxSlippageTicks(v)
                }
                MaxSlippage::Bps(v) => {
                    // The trailing stop's child can sell whichever side the
                    // parent order is on, so a 100% cap is refused too.
                    let message = format!(
                        "max_slippage_bps must be between 1 and {MAX_SELLING_SLIPPAGE_BPS}"
                    );
                    let bps = (leg_path, "max_slippage_bps");
                    if v <= 0 {
                        return Err(leg_refusal(
                            leg_codes::SLIPPAGE_BPS_INVALID,
                            message,
                            bps,
                            "range",
                        ));
                    }
                    if v > MAX_BPS {
                        return Err(leg_refusal(
                            leg_codes::MAX_SLIPPAGE_INVALID,
                            message,
                            bps,
                            "range",
                        ));
                    }
                    // The order check takes up to 10000: the account's
                    // trading engine refuses that one.
                    if v > MAX_SELLING_SLIPPAGE_BPS {
                        held.hold_at(
                            places.later,
                            order_code_refusal(leg_codes::MAX_SLIPPAGE_INVALID, message),
                        );
                    }
                    trailing_stop_policy::MaxSlippage::MaxSlippageBps(v)
                }
            });
        }
        if let Some(activation) = stop.activation_price.as_ref() {
            // The contract reads 0 as no activation price. Only `None` means
            // absent here, so an explicit zero is this SDK's own refusal,
            // not a server one: leave it `None` for none. A `Price` is
            // never negative, the case the server refuses.
            let ticks = resolve_price_ticks(activation, symbol)?;
            if ticks == 0 {
                return Err(Error::validation(
                    "attached_risk trailing_stop activation_price is zero: leave it None for no activation price",
                ));
            }
            proto.activation_price_ticks = ticks;
        }
        proto.trigger_price_source = held
            .note_at(
                places.later,
                risk_trigger_price_source(stop.trigger_price_source),
            )?
            .unwrap_or_else(|| TriggerPriceSource::MarkPrice.into());
        // The trailing stop of a sell order buys back and declares the most its
        // exit pays; the trailing stop of a buy order sells and declares none.
        // Refusals carry the server's codes, rule IDs and field path.
        let refuse = |code: &str, rule_id: &str, message: &str| {
            order_field_refusal(
                code,
                format!("{risk_field}.trailing_stop.limit_price_ticks"),
                rule_id,
                message,
            )
        };
        let limit_ticks = stop
            .limit_price
            .as_ref()
            .map(|limit| self.resolve_constraint_price(limit, symbol))
            .transpose()?;
        match (parent_side, limit_ticks) {
            // A buy order's trailing stop sells at market and takes no
            // maximum: `ERROR_CODE_TRAILING_LIMIT_PRICE_BUY_ONLY`.
            (Some(CreateSide::Buy), Some(ticks)) if ticks != 0 => {
                held.hold_at(
                    places.side,
                    refuse(
                        leg_codes::TRAILING_LIMIT_PRICE_BUY_ONLY,
                        "sell_unset",
                        "attached trailing_stop limit_price is only valid when the parent order sells (its buy-back maximum price)",
                    ),
                );
            }
            // A maximum of 0 is none on the wire.
            (Some(CreateSide::Buy), _) => {}
            (Some(CreateSide::Sell), None | Some(0)) => {
                held.hold_at(
                    places.side,
                    refuse(
                        leg_codes::TRIGGER_BUY_REQUIRES_LIMIT,
                        "buy_required",
                        "an attached trailing_stop of a sell order requires limit_price: the maximum price its buy-back pays",
                    ),
                );
            }
            (_, Some(ticks)) => {
                if ticks <= 0 {
                    return Err(Error::validation(
                        "attached trailing_stop limit_price must be positive",
                    ));
                }
                if ticks < proto.activation_price_ticks {
                    held.hold_at(
                        places.later,
                        refuse(
                            leg_codes::BAD_PRICE,
                            "buy_at_least_activation",
                            "attached trailing_stop limit_price must be at least its activation_price",
                        ),
                    );
                } else {
                    proto.limit_price_ticks = ticks;
                }
            }
            (None, None) => {}
        }
        Ok(proto)
    }

    /// `parent_side` is the parent order's side when the request carries it;
    /// a modify does not, and the server then checks the side rule.
    /// `risk_field` is the request's field path of the policy, which a
    /// refusal of the trailing stop's maximum names. An OCO without a
    /// take-profit and exactly one stop leg is refused with
    /// `ERROR_CODE_VALIDATION_ERROR` and the violation the server gives
    /// under `rules`: `{risk_field}.oco` (`oco_legs`) on an order,
    /// `risk_field` (`risk_policy.oco_requires_tp_and_one_stop`) otherwise.
    /// That refusal is held in `held` at `places.oco`, the legs are checked
    /// on, and a leg's first refusal with a precise code is returned; on an
    /// order it names the leg's field under the order check's rule ID.
    fn encode_attached_risk(
        &self,
        risk: &AttachedRisk,
        symbol: Option<&str>,
        parent_side: Option<CreateSide>,
        risk_field: &str,
        rules: RuleIds,
        (held, places): (&mut HeldRule, RiskPlaces),
    ) -> Result<RiskPolicy> {
        if risk.stop_loss.is_some() && risk.trailing_stop.is_some() {
            return Err(Error::validation(
                "attached_risk allows at most one of stop_loss or trailing_stop",
            ));
        }
        if risk.take_profit.is_none() && risk.stop_loss.is_none() && risk.trailing_stop.is_none() {
            return Err(Error::validation(
                "attached_risk requires take_profit and/or a stop leg",
            ));
        }
        if risk.oco
            && (risk.take_profit.is_none()
                || (risk.stop_loss.is_some() == risk.trailing_stop.is_some()))
        {
            let message = "attached_risk oco=true requires take_profit plus exactly one of stop_loss or trailing_stop";
            held.hold_at(
                places.oco,
                match rules {
                    RuleIds::Handler => violation_text::rule_refusal(
                        format!("{risk_field}.oco"),
                        "oco_legs",
                        message,
                        message,
                    ),
                    RuleIds::Contract => violation_text::rule_refusal(
                        risk_field,
                        "risk_policy.oco_requires_tp_and_one_stop",
                        message,
                        violation_text::OCO_REQUIRES_TP_AND_ONE_STOP,
                    ),
                },
            );
        }
        // An order's refusals name the leg's field; a modify's, none.
        let leg_path =
            |leg: &str| (rules == RuleIds::Handler).then(|| format!("{risk_field}.{leg}"));
        let mut proto = RiskPolicy {
            oco: risk.oco,
            ..Default::default()
        };
        if let Some(tp) = risk.take_profit.as_ref() {
            let path = leg_path("take_profit");
            let (trigger_price_ticks, child, trigger_price_source) = self.encode_price_leg(
                tp,
                symbol,
                "take_profit",
                path.as_deref(),
                (held, places.later),
            )?;
            let policy = proto.take_profit.get_or_insert_default();
            policy.trigger_price_ticks = trigger_price_ticks;
            policy.trigger_price_source = trigger_price_source;
            *policy.child.get_or_insert_default() = child;
        }
        if let Some(sl) = risk.stop_loss.as_ref() {
            let path = leg_path("stop_loss");
            let (trigger_price_ticks, child, trigger_price_source) = self.encode_price_leg(
                sl,
                symbol,
                "stop_loss",
                path.as_deref(),
                (held, places.later),
            )?;
            let mut policy = StopLossPolicy {
                trigger_price_ticks,
                trigger_price_source,
                ..Default::default()
            };
            *policy.child.get_or_insert_default() = child;
            proto.stop_leg = Some(risk_policy::StopLeg::StopLoss(Box::new(policy)));
        } else if let Some(ts) = risk.trailing_stop.as_ref() {
            let path = leg_path("trailing_stop");
            proto.stop_leg = Some(risk_policy::StopLeg::TrailingStop(Box::new(
                self.encode_trailing_stop(
                    ts,
                    symbol,
                    parent_side,
                    (risk_field, path.as_deref()),
                    (held, places),
                )?,
            )));
        }
        Ok(proto)
    }

    fn resolve_constraint_price(&self, price: &Price, symbol: Option<&str>) -> Result<i64> {
        resolve_price_ticks(price, symbol)
    }

    /// Generate a cryptographically random mutation request id (`prefix-<12 hex chars>`).
    ///
    /// Matches Go/Python (`cancel-all-<hex>`, `mod-<hex>`, …) and TypeScript (UUID when omitted):
    /// generate once per logical mutation. For retries after an ambiguous failure, provide and
    /// reuse a caller-owned stable `request_id` instead of calling this again — a blind retry
    /// that omits `request_id` mints a *new* id and is not an idempotent replay.
    fn new_mutation_request_id(prefix: &str) -> Result<String> {
        let mut random = [0_u8; 6];
        getrandom::fill(&mut random)
            .map_err(|err| Error::transport(format!("secure randomness unavailable: {err}")))?;
        Ok(format!("{prefix}-{}", hex::encode(random)))
    }

    /// Prefer a trimmed caller-provided request id; otherwise generate one (TS/Go/Python parity).
    /// A write's request ID: the caller's, trimmed, or a new one when it is
    /// absent or blank. One that breaks its rule is refused with
    /// `ERROR_CODE_VALIDATION_ERROR` and the contract's violation on
    /// `request_id`.
    pub(super) fn coalesce_request_id(value: Option<String>, prefix: &str) -> Result<String> {
        Self::coalesce_request_id_under(value, prefix, RequestIdRule::Contract)
    }

    /// [`Self::coalesce_request_id`], with a refused ID named under `rule`.
    fn coalesce_request_id_under(
        value: Option<String>,
        prefix: &str,
        rule: RequestIdRule,
    ) -> Result<String> {
        if let Some(id) = optional_write_request_id(value.as_deref(), rule)? {
            return Ok(id);
        }
        Self::new_mutation_request_id(prefix)
    }

    fn modify_behavior(label: &str) -> Result<ModifyBehavior> {
        match label.to_ascii_lowercase().as_str() {
            "amend_or_replace" => Ok(ModifyBehavior::AmendOrReplace),
            "amend_only" => Ok(ModifyBehavior::AmendOnly),
            "replace_only" => Ok(ModifyBehavior::ReplaceOnly),
            _ => Err(order_code_refusal(
                leg_codes::INVALID_MODIFY_BEHAVIOR,
                "behavior must be amend_or_replace, amend_only, or replace_only",
            )),
        }
    }

    /// The `new_attached_risk` of a modify or a batch replace item. With
    /// `clear` it is an empty [`RiskPolicy`], which removes the order's
    /// take-profit, stop-loss and trailing stop; `clear` with a new risk is
    /// refused. Otherwise `None` leaves the legs unchanged.
    fn encode_replacement_risk(
        &self,
        new_risk: Option<&AttachedRisk>,
        clear: bool,
        symbol: &str,
        risk_field: &str,
        (held, oco, handler): (&mut HeldRule, Place, Place),
    ) -> Result<Option<RiskPolicy>> {
        match (new_risk, clear) {
            (Some(_), true) => Err(Error::validation(format!(
                "set {risk_field} or clear_attached_risk, not both"
            ))),
            (None, true) => Ok(Some(RiskPolicy::default())),
            (Some(risk), false) => self
                .encode_attached_risk(
                    risk,
                    Some(symbol),
                    None,
                    risk_field,
                    RuleIds::Contract,
                    (
                        held,
                        RiskPlaces {
                            oco,
                            side: handler,
                            later: handler,
                        },
                    ),
                )
                .map(Some),
            (None, false) => Ok(None),
        }
    }

    /// A modify request. Its mistakes that only a validation rule names are
    /// held and answered in the order request validation names them: the
    /// request's `modify_order.patch_required` rule, then `request_id`,
    /// `new_price_ticks`, `new_qty_scaled` and `new_attached_risk`, after
    /// every mistake a specific code names.
    fn encode_modify_params(&self, params: ModifyOrderParams) -> Result<ModifyOrderRequest> {
        let mut held = HeldRule::default();
        let req = self.check_modify_params(params, &mut held);
        held.settle(req)
    }

    fn check_modify_params(
        &self,
        params: ModifyOrderParams,
        held: &mut HeldRule,
    ) -> Result<ModifyOrderRequest> {
        if params.new_price.is_none()
            && params.new_qty.is_none()
            && params.new_attached_risk.is_none()
            && !params.clear_attached_risk
        {
            held.hold(
                (0, 0, 0),
                violation_text::rule_refusal(
                    "",
                    "modify_order.patch_required",
                    "modify requires new_price, new_qty, new_attached_risk, and/or clear_attached_risk",
                    violation_text::MODIFY_PATCH_REQUIRED,
                ),
            );
        }
        let key = Self::encode_modify_order_key(&params.key, held)?;
        let request_id = held
            .note(
                (0, 0, 2),
                Self::coalesce_request_id(params.request_id, "mod"),
            )?
            .unwrap_or_default();
        // The sub-account is authorized after the request's schema, and the
        // pair looked up after it.
        let subaccount_id = scope::resolve_write_subaccount(&self.ctx, params.subaccount_id, held)?;
        let market = match self.ctx.catalogs.require_market(&params.symbol) {
            Ok(market) => market,
            Err(err) => return Err(held.after_lookup(err)),
        };
        let symbol = market.symbol.as_str();
        let mut req = ModifyOrderRequest {
            key: Some(key),
            request_id,
            symbol_id: market.symbol_id,
            ..Default::default()
        };
        if let Some(price) = params.new_price.as_ref() {
            req.new_price_ticks = held.note(
                (0, 0, 3),
                resolve_new_price_ticks(price, symbol, "new_price_ticks"),
            )?;
        }
        if let Some(qty) = params.new_qty.as_ref() {
            req.new_qty_scaled = match past_the_step(qty, &market, "new_qty") {
                // The handler checks the pair's grid after the request's
                // schema and the sub-account.
                Some(message) => {
                    held.hold_in(
                        Stage::Handler,
                        (0, 0, 4),
                        order_field_refusal(
                            leg_codes::QTY_STEP_SIZE,
                            "new_qty_scaled".to_owned(),
                            "step_size",
                            &message,
                        ),
                    );
                    Some(STEP_STAND_IN)
                }
                None => held.note(
                    (0, 0, 4),
                    resolve_new_qty_scaled(
                        qty,
                        market.base_quantity_scale,
                        symbol,
                        market.symbol_id,
                        "new_qty_scaled",
                    ),
                )?,
            };
        }
        let risk = self.encode_replacement_risk(
            params.new_attached_risk.as_ref(),
            params.clear_attached_risk,
            symbol,
            "new_attached_risk",
            (
                held,
                (Stage::Schema, (0, 0, 5)),
                (Stage::Handler, (0, 0, 6)),
            ),
        );
        if let Some(risk) = held.note((0, 0, 6), risk)?.flatten() {
            *req.new_attached_risk.get_or_insert_default() = risk;
        }
        // A label never reaches the wire: it is refused where it is found.
        if let Some(behavior) = params.behavior.as_deref() {
            // A label is off the wire: it ranks at `behavior`, field 8.
            if let Some(behavior) = held.note((0, 0, 7), Self::modify_behavior(behavior))? {
                req.behavior = behavior.into();
            }
        }
        let ncid = optional_client_order_id(
            params.new_client_order_id.as_deref(),
            "new_client_order_id",
            "new_client_order_id",
        )
        .and_then(refuse_liquidation_prefix);
        if let Some(ncid) = held.note((0, 0, 8), ncid)?.flatten() {
            req.new_client_order_id = ncid;
        }
        req.subaccount_id = subaccount_id;
        Ok(req)
    }

    /// Place an order. Quantity and price must be `Quantity` / `Price` wrappers.
    ///
    /// A disabled or halted pair answers `ERROR_CODE_PAIR_DISABLED` or
    /// `ERROR_CODE_MARKET_HALTED` before any quote is looked at, and a market
    /// order on a symbol the exchange does not list `ERROR_CODE_UNKNOWN_SYMBOL`,
    /// before any quote code such as `ERROR_CODE_MARKET_PRICE_UNAVAILABLE`. An
    /// order whose attached take-profit or stop-loss market exit has no
    /// positive protection price at its trigger price is refused at creation
    /// with `ERROR_CODE_MAX_SLIPPAGE_INVALID`. A market order, or a market
    /// exit, with no slippage cap of its own is protected by its pair's
    /// default for its side (`defaultMarketSlippageBpsBuy` or
    /// `defaultMarketSlippageBpsSell` of the pair in
    /// [`crate::services::MarketDataService::get_spot_config`]).
    pub async fn create(&self, params: CreateOrderParams) -> Result<OrderMutationResult> {
        self.ctx.wait_for_catalogs().await?;
        let (req, market) = self.encode_create_checked(&params)?;
        let client = self.write_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersService/CreateOrder",
            req,
            |req, opts| client.create_order_with_options(req, opts),
        )
        .await?
        .into_owned();
        let mut result = order_mutation_from_create(&resp)?;
        result.resolved_base_qty = crate::codecs::decode::decode_qty_scaled(
            resp.resolved_base_qty_scaled,
            Some(market.base_quantity_scale),
            Some(market.symbol),
            Some(market.symbol_id),
            "CreateOrderResponse.resolved_base_qty_scaled",
        )?;
        Ok(result)
    }

    /// Check whether an order intent is currently admissible without submitting
    /// it.
    ///
    /// Returns admission status, optional typed rejection detail, and any
    /// sizing / protected price-bound values resolved during evaluation. A
    /// preview is advisory; account, market, and policy inputs may change, and
    /// create always evaluates the intent again.
    ///
    /// A post-only limit order is checked against a recent best opposite
    /// price, as create checks it: one that would cross previews not
    /// admissible with `post_only_cross`. A pegged order is checked at the
    /// price its peg sets, never at its cap. The check is skipped when no
    /// recent price is available or a pegged order's price cannot be set from
    /// it, and the book can move, so create may still refuse the order with
    /// `POST_ONLY_CROSS`.
    pub async fn preview(&self, params: PreviewOrderParams) -> Result<PreviewOrderResult> {
        self.ctx.wait_for_catalogs().await?;
        let (req, market) = self.encode_preview_checked(&params)?;
        let client = self.write_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersService/PreviewOrder",
            req,
            |req, opts| client.preview_order_with_options(req, opts),
        )
        .await?
        .into_owned();
        // Base scale is only needed when the host resolved a base quantity.
        preview_order_from_proto(
            &resp,
            market.base_quantity_scale,
            &market.symbol,
            Some(market.symbol_id),
        )
    }

    #[cfg(test)]
    fn encode_preview_params(&self, params: &PreviewOrderParams) -> Result<PreviewOrderRequest> {
        self.encode_preview_checked(params).map(|(req, _)| req)
    }

    /// The preview request of `params` and the market it names, refused
    /// before sending exactly as a create of the same order is
    /// ([`Self::checked_order`]): the API checks a preview with a create's
    /// checks.
    fn encode_preview_checked(
        &self,
        params: &PreviewOrderParams,
    ) -> Result<(PreviewOrderRequest, Market)> {
        // Preview uses the same OrderIntent contract as CreateOrder. The host
        // runs an admissibility check only — no hold is placed and any
        // client_order_id is accepted but not claimed.
        let create = CreateOrderParams {
            symbol: params.symbol.clone(),
            symbol_id: params.symbol_id,
            side: params.side,
            order_type: params.order_type,
            quantity: params.quantity.clone(),
            display_quantity: params.display_quantity.clone(),
            max_quote_debit_scaled: params.max_quote_debit_scaled.clone(),
            quote_proceeds_scaled: params.quote_proceeds_scaled.clone(),
            price: params.price.clone(),
            peg: params.peg,
            time_in_force: params.time_in_force,
            client_order_id: params.client_order_id.clone(),
            subaccount_id: params.subaccount_id,
            post_only: params.post_only,
            market_client_ref_price: params.market_client_ref_price.clone(),
            fee_asset: params.fee_asset,
            self_trade_prevention: params.self_trade_prevention,
            market_max_slippage: params.market_max_slippage,
            attached_risk: params.attached_risk.clone(),
            expire_at: params.expire_at,
        };
        let (subaccount_id, order, market) = self.checked_order(&create)?;
        let mut req = PreviewOrderRequest {
            subaccount_id,
            ..Default::default()
        };
        *req.order.get_or_insert_default() = order;
        Ok((req, market))
    }

    /// Batch-create orders.
    ///
    /// A `request_id` is generated when omitted (TypeScript/Go/Python parity). Provide a stable
    /// non-empty value when retrying the same logical batch — omitting it on retry mints a new id.
    ///
    /// When the whole batch is refused with `ERROR_CODE_PAIR_BACKLOGGED`,
    /// `ERROR_CODE_CELL_BACKLOGGED` or `ERROR_CODE_SHARD_BACKLOGGED`, other
    /// items may be in effect: resend the same request ID and items within 90
    /// seconds of the first attempt, otherwise read the orders back.
    /// [`Error::mutation_outcome_unknown`] is true for it.
    ///
    /// The API admits or rejects each item on its own. An item's own mistake
    /// that the API answers on the item is sent: a symbol ID of 0 (for an
    /// item that names no symbol, with a quantity given scaled), no size, a
    /// quantity or price that is not positive, a quote amount on the wrong
    /// side or execution, a base fee asset on a sell, a GTD expiry missing or
    /// out of range, a peg the order cannot take, a slippage cap out of
    /// range, an attached risk the API refuses, a client order ID the API
    /// refuses (its format, its length, the reserved `trg:` or `liq:` prefix), or one
    /// an earlier item uses. Its result carries the API's code and, when it
    /// names a field, the violation (`order.<field>`).
    ///
    /// What cannot reach the API as an item refuses the whole batch before
    /// sending, with an error naming the item (`items[i]`): an item
    /// sub-account, two sizes, a stop loss beside a trailing stop, a field
    /// the item's execution has no slot for, a value of another pair or
    /// scale, a symbol the catalog does not list, a symbol ID of 0 beside a
    /// symbol or with a quantity at a scale, and a value of 0 the wire reads
    /// as none, which the API would take as unset: an attached risk with no
    /// leg, a trailing stop's activation price of 0, its maximum price of 0
    /// on a selling parent, a market reference price of 0 and a display
    /// quantity of 0. A buying parent's trailing stop takes no maximum, so
    /// its maximum of 0 is sent as none. So do the batch's own mistakes: its
    /// request ID, no items or more than 20.
    pub async fn batch_create(
        &self,
        items: Vec<CreateOrderParams>,
        subaccount_id: SubAccountScope,
        request_id: Option<String>,
    ) -> Result<BatchCreateOrdersResult> {
        let mut held = HeldRule::default();
        Self::validate_batch_size(
            "batch_create",
            items.len(),
            Self::MAX_BATCH_CREATE_ITEMS,
            "min_items",
            &mut held,
        )?;
        if let Some(index) = items
            .iter()
            .position(|item| item.subaccount_id != SubAccountScope::Default)
        {
            return Err(at_batch_item(
                Error::validation(
                    "batch_create item scope is unsupported; use the batch-level subaccount_id",
                ),
                index,
            ));
        }
        // A blank client order ID would place the order without its caller's
        // lookup key; the rest are sent as given.
        if let Some(index) = items.iter().position(|item| {
            item.client_order_id
                .as_deref()
                .is_some_and(|id| id.trim().is_empty())
        }) {
            return Err(at_batch_item(
                Error::validation(
                    "client_order_id must not be blank; leave it None for no client order ID",
                ),
                index,
            ));
        }
        // Batch create checks its own request ID, under `format`.
        let request_id = held.note(
            BATCH_REQUEST_ID_RANK,
            Self::coalesce_request_id_under(request_id, "batch-create", RequestIdRule::Format),
        )?;
        // The server checks the request ID and an empty batch, then
        // authorizes the sub-account, then checks each item.
        let subaccount_id = scope::resolve_write_subaccount(&self.ctx, subaccount_id, &mut held)?;
        if matches!(held.stage(), Some(Stage::Schema | Stage::Account))
            && let Some(err) = held.take_refusal()
        {
            return Err(err);
        }
        self.ctx.wait_for_catalogs().await?;
        let encoded = self.encode_batch_create_items(&items, subaccount_id, request_id, &mut held);
        let (req, markets) = held.settle(encoded)?;
        let client = self.write_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersService/BatchCreateOrders",
            req,
            |req, opts| client.batch_create_orders_with_options(req, opts),
        )
        .await?
        .into_owned();
        require_result_count("BatchCreateOrders", resp.results.len(), markets.len())?;
        let mut result = batch_create_from_proto(&resp)?;
        // Results come in request order: give each accepted item's resolved
        // quantity its own pair's base scale, as `create` does.
        for (item, market) in result.results.iter_mut().zip(markets) {
            if let (Some(qty), Some(market)) = (item.resolved_base_qty.as_ref(), market) {
                item.resolved_base_qty = crate::codecs::decode::decode_qty_scaled(
                    qty.as_scaled(),
                    Some(market.base_quantity_scale),
                    Some(market.symbol),
                    Some(market.symbol_id),
                    "BatchCreateResultItem.accepted.resolved_base_qty_scaled",
                )?;
            }
        }
        Ok(result)
    }

    /// The batch create request of `items`, and the listed pair each item
    /// names. The API answers an item's own mistake for that item alone,
    /// with its code and, when it names a field, the violation: such an item
    /// is sent as given, the mistake included, and the others go with it. An
    /// item the wire cannot carry as given, or with a mistake the API has no
    /// code for, is refused before sending as before: held in `held`, named
    /// under the item (`items[i].`), and the next items are checked on.
    fn encode_batch_create_items(
        &self,
        items: &[CreateOrderParams],
        subaccount_id: Option<u64>,
        request_id: Option<String>,
        held: &mut HeldRule,
    ) -> Result<(BatchCreateOrdersRequest, Vec<Option<Market>>)> {
        let mut encoded = Vec::with_capacity(items.len());
        let mut markets = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let mut item_held = HeldRule::default();
            let market = self.intent_market(
                &item.symbol,
                item.symbol_id,
                RuleIds::Handler,
                &mut item_held,
            );
            let checked = market.clone().and_then(|market| {
                self.order_intent_for_market(item, &market, RuleIds::Handler, &mut item_held)
            });
            let answered_alone = match &checked {
                Ok(_) => item_held.is_holding(),
                Err(err) => is_coded_refusal(err),
            };
            if answered_alone
                && let Some(intent) = order_intent_as_given(item, market.as_ref().ok())
            {
                encoded.push(intent);
                markets.push(market.ok());
                continue;
            }
            if let Some((stage, rank, err)) = item_held.into_inner() {
                held.hold_in(
                    stage,
                    batch_item_rank(index, rank),
                    in_batch_item(err, index),
                );
            }
            let intent = checked.map_err(|err| in_batch_item(err, index))?;
            encoded.push(intent);
            markets.push(market.ok());
        }
        let req = BatchCreateOrdersRequest {
            request_id: request_id.unwrap_or_default(),
            subaccount_id,
            items: encoded,
            ..Default::default()
        };
        Ok((req, markets))
    }

    /// Batch-cancel orders.
    ///
    /// A `request_id` is generated when omitted (TypeScript/Go/Python parity). Provide a stable
    /// non-empty value when retrying the same logical batch — omitting it on retry mints a new id.
    ///
    /// When the whole batch is refused with `ERROR_CODE_PAIR_BACKLOGGED`,
    /// `ERROR_CODE_CELL_BACKLOGGED` or `ERROR_CODE_SHARD_BACKLOGGED`, other
    /// items may be in effect: resend the same request ID and items within 90
    /// seconds of the first attempt, otherwise read the orders back.
    /// [`Error::mutation_outcome_unknown`] is true for it.
    pub async fn batch_cancel(
        &self,
        items: Vec<BatchCancelItem>,
        subaccount_id: SubAccountScope,
        request_id: Option<String>,
    ) -> Result<BatchCancelOrdersResult> {
        let mut held = HeldRule::default();
        Self::validate_batch_size(
            "batch_cancel",
            items.len(),
            Self::MAX_BATCH_CANCEL_ITEMS,
            "repeated.min_items",
            &mut held,
        )?;
        let encoded = self.encode_batch_cancel_items(items, subaccount_id, request_id, &mut held);
        let req = held.settle(encoded)?;
        let item_count = req.items.len();
        let client = self.write_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersService/BatchCancelOrders",
            req,
            |req, opts| client.batch_cancel_orders_with_options(req, opts),
        )
        .await?
        .into_owned();
        require_result_count("BatchCancelOrders", resp.results.len(), item_count)?;
        batch_cancel_from_proto(&resp)
    }

    /// The batch cancel request of `items`. Each item's key is refused with
    /// its code at once; the request ID's mistake is held in `held`.
    fn encode_batch_cancel_items(
        &self,
        items: Vec<BatchCancelItem>,
        subaccount_id: SubAccountScope,
        request_id: Option<String>,
        held: &mut HeldRule,
    ) -> Result<BatchCancelOrdersRequest> {
        let mut proto_items = Vec::with_capacity(items.len());
        for (index, item) in items.into_iter().enumerate() {
            let mut proto = ProtoBatchCancelItem::default();
            // The key is held at the item's place in the server's order.
            let rank = batch_item_rank(index, (0, 0, 0));
            match &item.key {
                OrderKey::OrderId(oid) => {
                    proto.order_id = held_batch_order_key_order_id(
                        f::batch_cancel_item::ORDER_ID,
                        oid,
                        index,
                        held,
                        rank,
                    )?;
                }
                OrderKey::ClientOrderId(cid) => {
                    // The item's ID has no length rule: a blank one breaks
                    // its `batch_cancel_item.key_required` rule.
                    let item_path = format!("items[{index}]");
                    let id = order_key_client_order_id(
                        cid,
                        &format!("{item_path}.client_order_id"),
                        Some((&item_path, "batch_cancel_item.key_required")),
                        violation_text::OPTIONAL_ID_PATTERN,
                    );
                    proto.client_order_id = held.note(rank, id)?.unwrap_or_default();
                }
            }
            if let Some(sid) = item.symbol_id {
                proto.symbol_id = sid;
            }
            proto_items.push(proto);
        }
        Ok(BatchCancelOrdersRequest {
            request_id: held
                .note(
                    BATCH_REQUEST_ID_RANK,
                    Self::coalesce_request_id(request_id, "batch-cancel"),
                )?
                .unwrap_or_default(),
            // The handler's check, after the request's own fields.
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            items: proto_items,
            ..Default::default()
        })
    }

    /// Modify multiple same-symbol orders and return their admission receipt.
    ///
    /// Each item amends its order in place, under the same order ID and with
    /// its queue priority kept, when it keeps the price, does not raise the
    /// total quantity and keeps the client order ID. A new price, a larger
    /// total quantity or a new client order ID replaces the order with a
    /// successor under a new order ID. A new total quantity at or below the
    /// filled quantity ends the order at its filled quantity, with no
    /// successor.
    ///
    /// The receipt answers admission only. An admitted item can still be
    /// refused when applied, for example a post-only price that would cross,
    /// so its planned `replacement_order_id` is not proof of an order. Wait
    /// with [`Self::wait_batch_replace`], or poll
    /// [`Self::get_batch_replace_status`], using the returned
    /// `batch_request_id`. An identical retry replays the admission for 90
    /// seconds from acceptance. Read the status within that window; after
    /// it, reconcile the individual orders and never send an accepted batch
    /// again.
    pub async fn batch_replace(
        &self,
        items: Vec<BatchReplaceItem>,
        symbol: &str,
        subaccount_id: SubAccountScope,
        request_id: Option<String>,
    ) -> Result<BatchReplaceOrdersResult> {
        let mut held = HeldRule::default();
        Self::validate_batch_size(
            "batch_replace",
            items.len(),
            Self::MAX_BATCH_REPLACE_ITEMS,
            "repeated.min_items",
            &mut held,
        )?;
        // The request's own rule, before any field: each item names another
        // order.
        if let Some(refused) = batch_replace_repeated_target(&items) {
            held.hold(BATCH_MESSAGE_RULE_RANK, refused);
        }
        // An empty batch is refused whatever else is checked: its market is
        // checked against the catalog as it stands, never waited for.
        if !items.is_empty() {
            self.ctx.wait_for_catalogs().await?;
        }
        let encoded =
            self.encode_batch_replace_items(&items, symbol, subaccount_id, request_id, &mut held);
        let req = held.settle(encoded)?;
        let item_count = req.items.len();
        let client = self.write_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersService/BatchReplaceOrders",
            req,
            |req, opts| client.batch_replace_orders_with_options(req, opts),
        )
        .await?
        .into_owned();
        require_result_count("BatchReplaceOrders", resp.results.len(), item_count)?;
        batch_replace_from_proto(&resp)
    }

    /// The batch replace request of `items` on `symbol`. A mistake a
    /// specific code names is refused at once; one only a validation rule
    /// names is held in `held`, ranked as request validation names an item's:
    /// its `batch_replace_item.patch_required` rule, then `new_price_ticks`,
    /// `new_qty_scaled` and `new_attached_risk`.
    fn encode_batch_replace_items(
        &self,
        items: &[BatchReplaceItem],
        symbol: &str,
        subaccount_id: SubAccountScope,
        request_id: Option<String>,
        held: &mut HeldRule,
    ) -> Result<BatchReplaceOrdersRequest> {
        let request_id = held
            .note(
                BATCH_REQUEST_ID_RANK,
                Self::coalesce_request_id(request_id, "batch-replace"),
            )?
            .unwrap_or_default();
        // The sub-account is authorized after the request's schema, and the
        // pair looked up after it.
        let subaccount_id = scope::resolve_write_subaccount(&self.ctx, subaccount_id, held)?;
        let lookup = self
            .ctx
            .catalogs
            .symbol_id_for_symbol(symbol)
            .ok_or_else(|| self.ctx.catalogs.unknown_order_symbol(symbol))
            .and_then(|symbol_id| {
                Ok((
                    symbol_id,
                    Self::resolve_batch_replace_scale(&self.ctx.catalogs, symbol)?,
                ))
            });
        let (symbol_id, scale) = match lookup {
            Ok(found) => found,
            Err(err) => return Err(held.after_lookup(err)),
        };
        let mut proto_items = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let rank = |within| batch_item_rank(index, (0, 0, within));
            if item.new_price.is_none()
                && item.new_qty.is_none()
                && item.new_attached_risk.is_none()
                && !item.clear_attached_risk
            {
                held.hold(
                    rank(0),
                    violation_text::rule_refusal(
                        format!("items[{index}]"),
                        "batch_replace_item.patch_required",
                        "each batch item requires new_price, new_qty, new_attached_risk, and/or clear_attached_risk",
                        violation_text::ITEM_PATCH_REQUIRED,
                    ),
                );
            }
            let mut proto = ProtoBatchReplaceOrderItem {
                key: Some(Self::encode_batch_replace_key(
                    &item.key,
                    index,
                    held,
                    rank(1),
                )?),
                ..Default::default()
            };
            if let Some(price) = item.new_price.as_ref() {
                proto.new_price_ticks = held.note(
                    rank(2),
                    resolve_new_price_ticks(
                        price,
                        symbol,
                        &format!("items[{index}].new_price_ticks"),
                    )
                    .map_err(|err| at_batch_item(err, index)),
                )?;
            }
            if let Some(qty) = item.new_qty.as_ref() {
                let pair = (scale, symbol, symbol_id);
                proto.new_qty_scaled = match past_the_step_at(qty, pair, "new_qty") {
                    // The handler checks every item's shape before any
                    // item's values against the pair's grid, and the items'
                    // grids in their order.
                    Some(message) => {
                        held.hold_in(
                            Stage::Handler,
                            (3, index, 0),
                            order_field_refusal(
                                leg_codes::QTY_STEP_SIZE,
                                format!("items[{index}].new_qty_scaled"),
                                "step_size",
                                &message,
                            ),
                        );
                        Some(STEP_STAND_IN)
                    }
                    None => held.note(
                        rank(3),
                        resolve_new_qty_scaled(
                            qty,
                            scale,
                            symbol,
                            symbol_id,
                            &format!("items[{index}].new_qty_scaled"),
                        )
                        .map_err(|err| at_batch_item(err, index)),
                    )?,
                };
            }
            let risk_field = format!("items[{index}].new_attached_risk");
            let risk = match self.replacement_risk_answered_on_the_item(item, symbol, &risk_field) {
                Some(policy) => Ok(Some(policy)),
                None => self.encode_replacement_risk(
                    item.new_attached_risk.as_ref(),
                    item.clear_attached_risk,
                    symbol,
                    &risk_field,
                    (held, (Stage::Schema, rank(4)), (Stage::Handler, rank(5))),
                ),
            };
            if let Some(risk) = held.note(rank(5), risk)?.flatten() {
                *proto.new_attached_risk.get_or_insert_default() = risk;
            }
            let ncid = optional_client_order_id(
                item.new_client_order_id.as_deref(),
                "new_client_order_id",
                &format!("items[{index}].new_client_order_id"),
            )
            .and_then(refuse_liquidation_prefix);
            if let Some(ncid) = held.note(rank(6), ncid)?.flatten() {
                proto.new_client_order_id = ncid;
            }
            proto_items.push(proto);
        }
        Ok(BatchReplaceOrdersRequest {
            symbol_id,
            request_id,
            subaccount_id,
            items: proto_items,
            ..Default::default()
        })
    }

    /// The new attached risk of batch replace `item` when its only mistakes
    /// are leg values the API answers on the item
    /// ([`LegsAnsweredOnTheItem`]): the policy with those values as
    /// given, so the item is sent and the API rejects it alone. `None`
    /// otherwise, when the risk is checked as usual.
    fn replacement_risk_answered_on_the_item(
        &self,
        item: &BatchReplaceItem,
        symbol: &str,
        risk_field: &str,
    ) -> Option<RiskPolicy> {
        if item.clear_attached_risk {
            return None;
        }
        let (legs, checked) = LegsAnsweredOnTheItem::of(item.new_attached_risk.as_ref()?)?;
        let mut scratch = HeldRule::default();
        let place = (Stage::Schema, (0, 0, 0));
        let mut policy = self
            .encode_replacement_risk(
                Some(&checked),
                false,
                symbol,
                risk_field,
                (&mut scratch, place, place),
            )
            .ok()
            .flatten()
            .filter(|_| !scratch.is_holding())?;
        legs.restore(&mut policy);
        Some(policy)
    }

    /// Get the execution status of one accepted batch replacement: its
    /// admission and each item's current phase.
    ///
    /// The status is retained for 90 seconds from the batch's acceptance and
    /// is readable as soon as [`Self::batch_replace`] returns; each item's
    /// phase then advances asynchronously. `batch_request_id` is the public
    /// `batch_request_id` that [`Self::batch_replace`] returned, passed back
    /// unchanged: an opaque ID that carries no meaning outside the account
    /// that submitted the batch, so compare it only with other
    /// `batch_request_id` values of that account. An
    /// item refused after admission reads `rejected` with its code in
    /// [`crate::models::BatchReplaceStatusItem::code`].
    ///
    /// - `unavailable` returns the retryable [`Error::AdmissionUnavailable`]
    ///   (`ERROR_CODE_UNAVAILABLE`): the status can't be established yet, so
    ///   send the same request again within the window.
    /// - `not_found` ([`Error::Api`] with code `NotFound`) means the account
    ///   has no retained batch with this ID: none was accepted for it, or the
    ///   window ended. It never proves that a replacement was rejected.
    ///
    /// Only a batch that admitted at least one item keeps its result, with
    /// its original `accepted_ts_ns`: one whose every item was rejected keeps
    /// none, so a repeat under its request ID is evaluated as a new request
    /// and this read answers `not_found` for it.
    ///
    /// After the window, reconcile the individual orders with [`Self::get`],
    /// by each item's old and replacement order IDs, and never send an
    /// accepted batch again because its status is not found: a batch sent
    /// after the window is admitted as a new one. An item's `updated_ts_ns`
    /// is an observation time that can be a later recovery time, so two reads
    /// may differ for the same refusal; don't use it to identify the refusal.
    pub async fn get_batch_replace_status(
        &self,
        batch_request_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<BatchReplaceStatusResult> {
        let req = GetBatchReplaceStatusRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            batch_request_id: pid::parse_input(
                f::get_batch_replace_status_request::BATCH_REQUEST_ID,
                batch_request_id,
                "batch_request_id",
            )?,
            ..Default::default()
        };
        let client = self.read_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersReadService/GetBatchReplaceStatus",
            req,
            |req, opts| client.get_batch_replace_status_with_options(req, opts),
        )
        .await?
        .into_owned();
        batch_replace_status_of(&resp, batch_request_id)
    }

    /// Read a modification's outcome back by the `request_id` its
    /// [`Self::modify`] used: in flight, or answered with the final answer.
    /// Use it to resolve a modify whose answer was lost, such as after a
    /// timeout. It is available as soon as `modify` returns and costs one
    /// unit of the account's trading read limit.
    ///
    /// `request_id` follows `modify`'s rule (1 to 64 characters from
    /// letters, digits, `.`, `_`, `:`, `/` and `-`); another is refused with
    /// [`Error::Validation`] before anything is sent. An answer for another
    /// request ID, or an answered phase without its result, is refused with
    /// [`Error::ResponseContract`].
    ///
    /// - In flight: read again shortly; the result is `None`.
    /// - `unavailable` returns the retryable [`Error::AdmissionUnavailable`]
    ///   (`ERROR_CODE_UNAVAILABLE`): send the same request again.
    /// - `not_found` ([`Error::Api`] with code `NotFound`) means no
    ///   modification is in flight and no result is kept under this ID: none
    ///   was accepted with it, `modify` itself returned the rejection, or the
    ///   5 minutes the result is kept ended. It never proves a rejection:
    ///   reconcile the order with [`Self::get`], and never send the
    ///   modification again because its result is not found.
    ///
    /// Use a fresh `request_id` for each distinct modification. One used again
    /// after its 90-second replay names the newest modification accepted
    /// under it; compare the result's `ts_ns` with when you sent it.
    pub async fn get_modify_result(
        &self,
        request_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<ModifyOrderResultStatus> {
        let req = GetModifyOrderResultRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            request_id: exact_request_id(request_id)?,
            ..Default::default()
        };
        let client = self.read_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersReadService/GetModifyOrderResult",
            req,
            |req, opts| client.get_modify_order_result_with_options(req, opts),
        )
        .await?
        .into_owned();
        let status = modify_order_result_status_from_proto(&resp)?;
        require_echoed_id(
            "GetModifyOrderResult",
            "request_id",
            &status.request_id,
            request_id,
        )?;
        Ok(status)
    }

    /// Poll [`Self::get_batch_replace_status`] until no item is `admitted`:
    /// each is `working`, `rejected` or `terminal`. Returns that status.
    ///
    /// A rejected item names its refusal in
    /// [`code`](crate::models::BatchReplaceStatusItem::code); its order keeps
    /// its previous price and quantity under `old_order_id`, and it has no
    /// successor.
    ///
    /// Polls with a short backoff (50 ms, doubling, at most 500 ms).
    /// `unavailable` is polled again, and so is `not_found`, because an older
    /// API could answer it for a few seconds after admission; it never means
    /// the batch was rejected. Stops when the
    /// 90-second status window since admission ends, or after `timeout` when
    /// that comes first, with an [`Error::Transport`]: then the status proves
    /// nothing, so reconcile through the orders themselves ([`Self::get`] with
    /// `old_order_id`). Other errors return at once.
    pub async fn wait_batch_replace(
        &self,
        batch_request_id: &str,
        subaccount_id: SubAccountScope,
        timeout: Option<Duration>,
    ) -> Result<BatchReplaceStatusResult> {
        const STATUS_WINDOW: Duration = Duration::from_secs(90);
        const FIRST_DELAY: Duration = Duration::from_millis(50);
        const MAX_DELAY: Duration = Duration::from_millis(500);

        let req = GetBatchReplaceStatusRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            batch_request_id: pid::parse_input(
                f::get_batch_replace_status_request::BATCH_REQUEST_ID,
                batch_request_id,
                "batch_request_id",
            )?,
            ..Default::default()
        };
        let start = tokio::time::Instant::now();
        let mut deadline = start + timeout.map_or(STATUS_WINDOW, |t| t.min(STATUS_WINDOW));
        let timed_out = || {
            Error::transport(format!(
                "batch replace {batch_request_id} did not settle within its status window; \
                 reconcile through the orders themselves"
            ))
        };
        let client = self.read_client();
        let mut delay = FIRST_DELAY;
        loop {
            let mut wait = delay;
            let attempt = tokio::time::timeout_at(
                deadline,
                unary::try_auth(
                    &self.ctx.factory,
                    "/orders.v1.OrdersReadService/GetBatchReplaceStatus",
                    req.clone(),
                    |req, opts| client.get_batch_replace_status_with_options(req, opts),
                ),
            )
            .await
            .map_err(|_| timed_out())??;
            match attempt {
                Ok(resp) => {
                    let status = batch_replace_status_of(&resp.into_owned(), batch_request_id)?;
                    if status.is_settled() {
                        return Ok(status);
                    }
                    deadline = deadline.min(status_window_end(
                        status.accepted_ts_ns,
                        STATUS_WINDOW,
                        start,
                    ));
                }
                // Not readable yet: the status appears shortly after admission.
                Err(err)
                    if matches!(
                        err.code,
                        connectrpc::ErrorCode::Unavailable
                            | connectrpc::ErrorCode::DeadlineExceeded
                            | connectrpc::ErrorCode::NotFound
                    ) =>
                {
                    // Never sooner than the Retry-After the answer asked for.
                    wait = super::unary::retry_wait(&err, delay);
                }
                Err(err) => return Err(crate::transport::Factory::map_error(err)),
            }
            let now = tokio::time::Instant::now();
            if now + wait >= deadline {
                return Err(timed_out());
            }
            tokio::time::sleep(wait).await;
            delay = (delay * 2).min(MAX_DELAY);
        }
    }

    /// Schedules cancel-all-after for the account scope.
    ///
    /// When it fires, the dead-man switch cancels matching orders as
    /// [`Self::cancel_all`] does, those triggers placed included. Without
    /// `include_triggers`, unfired stop-loss, take-profit and trailing stops
    /// stay armed and TWAPs and POVs can still place slices. A ladder ends
    /// once none of its levels is open. An attached leg whose working exit is
    /// canceled ends canceled, and with `oco` so do the parent's other legs.
    /// To stop every matching trigger on expiry too, arm it with
    /// [`CancelAllAfterOpts::include_triggers`] through
    /// [`Self::cancel_all_after_with`].
    ///
    /// Each API key has its own switch on an account: this call arms,
    /// refreshes or disarms the calling key's alone, and a switch another key
    /// armed can still fire. One that fires cancels the account's orders in
    /// its scope, whichever key placed them.
    ///
    /// `timeout_sec` is 10 to 120, or 0 to disarm the switch; any other value
    /// is refused before sending with
    /// `ERROR_CODE_CANCEL_ALL_AFTER_TIMEOUT_INVALID` ([`Error::Api`]).
    ///
    /// `None` arms the switch for every market; a blank `symbol` (empty or
    /// whitespace-only) is a validation error before sending, never read as
    /// every market.
    ///
    /// A `request_id` is generated when omitted (TypeScript/Go/Python parity). Provide a stable
    /// non-empty value when retrying the same logical cancel-all-after.
    pub async fn cancel_all_after(
        &self,
        timeout_sec: u32,
        symbol: Option<&str>,
        subaccount_id: SubAccountScope,
        request_id: Option<String>,
    ) -> Result<CancelAllAfterResult> {
        self.cancel_all_after_with(CancelAllAfterOpts {
            timeout_sec,
            symbol: symbol.map(str::to_owned),
            subaccount_id,
            side: None,
            include_triggers: false,
            request_id,
        })
        .await
    }

    /// Arms, refreshes or disarms the dead-man switch, as
    /// [`Self::cancel_all_after`] does, with every option of
    /// [`CancelAllAfterOpts`]. With `include_triggers` the expiry also stops
    /// the account's triggers in the switch's scope.
    ///
    /// `timeout_sec` is 10 to 120, or 0 to disarm the switch; any other value
    /// is refused before sending with
    /// `ERROR_CODE_CANCEL_ALL_AFTER_TIMEOUT_INVALID` ([`Error::Api`]).
    pub async fn cancel_all_after_with(
        &self,
        opts: CancelAllAfterOpts,
    ) -> Result<CancelAllAfterResult> {
        let timeout_sec = opts.timeout_sec;
        if timeout_sec != 0
            && !(Self::CANCEL_ALL_AFTER_MIN_TIMEOUT_SEC..=Self::CANCEL_ALL_AFTER_MAX_TIMEOUT_SEC)
                .contains(&timeout_sec)
        {
            // The request's own rule, which the server names at the field.
            return Err(violation_text::refusal(
                leg_codes::CANCEL_ALL_AFTER_TIMEOUT_INVALID,
                "timeout_sec",
                "cancel_all_after.timeout_range",
                format!(
                    "cancel_all_after timeout_sec must be 0 or between {} and {}; received {timeout_sec}",
                    Self::CANCEL_ALL_AFTER_MIN_TIMEOUT_SEC,
                    Self::CANCEL_ALL_AFTER_MAX_TIMEOUT_SEC,
                ),
                violation_text::timeout_range(
                    Self::CANCEL_ALL_AFTER_MIN_TIMEOUT_SEC,
                    Self::CANCEL_ALL_AFTER_MAX_TIMEOUT_SEC,
                ),
            ));
        }
        // A blank symbol would arm the switch for every market (and, with
        // include_triggers, stop every trigger on every market when it
        // fires): refused before any wait or request.
        crate::catalogs::Manager::check_optional_symbol(opts.symbol.as_deref())?;
        // The inputs that need no catalog are checked before the wait: a
        // failed or pending catalog load never hides their refusal.
        // A request ID that breaks its rule is held: a mistake a specific
        // code names answers first, the market name included, which is then
        // checked against the catalog as it stands, never waited for.
        // The sub-account is the handler's check, answered after the
        // request's own fields.
        let subaccount_id = scope::resolve_subaccount(&self.ctx, opts.subaccount_id);
        let mut held = HeldRule::default();
        // A side label is off the wire: it ranks at `side`, field 4, before
        // `request_id`, field 5.
        let side = held
            .note(
                (0, 0, 4),
                opts.side.as_deref().map(Self::parse_side).transpose(),
            )?
            .flatten();
        let request_id = held
            .note(
                (0, 0, 5),
                Self::coalesce_request_id(opts.request_id, "cancel-after"),
            )?
            .unwrap_or_default();
        if opts.symbol.is_some() && !held.is_holding() && subaccount_id.is_ok() {
            self.ctx.wait_for_catalogs().await?;
        }
        let checked = self
            .ctx
            .catalogs
            .optional_order_symbol_id(opts.symbol.as_deref(), None)
            .and_then(|symbol_id| Ok((symbol_id, subaccount_id?)));
        let (symbol_id, subaccount_id) = held.settle(checked)?;
        let mut req = CancelAllAfterRequest {
            subaccount_id,
            timeout_sec,
            symbol_id,
            include_triggers: opts.include_triggers,
            request_id,
            ..Default::default()
        };
        if let Some(side) = side {
            req.side = side.into();
        }
        let client = self.write_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersService/CancelAllAfter",
            req,
            |req, opts| client.cancel_all_after_with_options(req, opts),
        )
        .await?
        .into_owned();
        cancel_all_after_from_proto(&resp)
    }

    /// Cancel one order.
    ///
    /// A cancel of an order that has already ended, a repeat of the cancel
    /// that ended it included, is refused with
    /// `ERROR_CODE_ORDER_ALREADY_TERMINAL`
    /// ([`crate::Error::is_order_already_terminal`]): treat it as "already
    /// done" and read the order for how it ended. A repeat sent while the
    /// first cancel is still in progress answers `accepted` again.
    ///
    /// An ended order can also answer `ERROR_CODE_ORDER_UNKNOWN`
    /// ([`crate::Error::is_order_unknown`]): by client order ID once its
    /// window of at least 90 seconds after the order ended has passed, and by
    /// order ID after exchange maintenance that the order ended before. For
    /// an order you know ended, treat it as done; otherwise read the order
    /// with [`Self::get`]: an ended status means nothing is left to cancel.
    /// Do not retry by order ID to tell an ended order from an unknown one.
    /// Every cancel counts against the cancel rate limit, repeats included.
    ///
    /// An unset `subaccount_id` takes the configured default sub-account, as
    /// the typed helpers do; a sub-account set on `req` is sent unchanged. A
    /// client order ID key follows the typed helpers' rule: 1 to 36 of
    /// `A-Z a-z 0-9 . _ : / -`, as given and never trimmed, and refused
    /// before sending otherwise.
    ///
    /// With `req.dry_run` set, nothing is canceled: the answer's status reads
    /// `dry_run` and its `dry_run_result` says what the cancel would do, as
    /// [`Self::preview_cancel`] returns it.
    pub async fn cancel(&self, mut req: CancelOrderRequest) -> Result<OrderMutationResult> {
        if let Some(cancel_order_request::Key::ClientOrderId(cid)) = &mut req.key {
            *cid = order_key_client_order_id(
                cid,
                "client_order_id",
                CANCEL_KEY_REQUIRED,
                violation_text::ID_PATTERN,
            )?;
        }
        req.subaccount_id = scope::optional_subaccount(&self.ctx, req.subaccount_id)?;
        self.cancel_scoped(req).await
    }

    /// Sends `req` with its sub-account as given: the typed helpers resolve
    /// it from a [`SubAccountScope`] first, so [`SubAccountScope::Main`] stays the main
    /// account.
    async fn cancel_scoped(&self, req: CancelOrderRequest) -> Result<OrderMutationResult> {
        let client = self.write_client_for(&req);
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersService/CancelOrder",
            req,
            |req, opts| client.cancel_order_with_options(req, opts),
        )
        .await?
        .into_owned();
        order_mutation_from_cancel(&resp)
    }

    pub async fn cancel_with(&self, params: CancelOrderParams) -> Result<OrderMutationResult> {
        self.send_cancel_with(params, false).await
    }

    /// What [`Self::cancel_with`] with `params` would do now, without
    /// changing anything: the same cancel sent as a dry run (`dry_run`). The
    /// returned [`DryRunResult`] says whether a submit would be admitted (a
    /// refusal it would get, `ERROR_CODE_ORDER_ALREADY_TERMINAL` included, is
    /// in `rejection` with the same code), the orders it would end (the order
    /// and its replacement in flight) and the attached legs that would end
    /// with it, and what it would release. Nothing is canceled or released.
    /// It is charged to the account's trading read budget, not the cancel
    /// rate limit. Only a failure of the dry run itself is an error. To dry
    /// run a [`CancelOrderRequest`] as built, set its `dry_run` and send it
    /// with [`Self::cancel`]: the answer's `dry_run_result` carries it.
    pub async fn preview_cancel(&self, params: CancelOrderParams) -> Result<DryRunResult> {
        let result = self.send_cancel_with(params, true).await?;
        require_dry_run("CancelOrder", result.dry_run_result)
    }

    async fn send_cancel_with(
        &self,
        params: CancelOrderParams,
        dry_run: bool,
    ) -> Result<OrderMutationResult> {
        // The key is checked first, as the server checks it before the
        // market.
        let key = Self::encode_cancel_order_key(&params.key)?;
        // A targeted cancel without symbol metadata can route through the
        // order directory, so avoid waiting for catalogs in that case.
        // A blank symbol is refused before any wait, as for every market filter.
        crate::catalogs::Manager::check_optional_symbol(params.symbol.as_deref())?;
        if params.symbol_id.is_none() && params.symbol.is_some() {
            self.ctx.wait_for_catalogs().await?;
        }
        let symbol_id = self
            .ctx
            .catalogs
            .optional_order_symbol_id(params.symbol.as_deref(), params.symbol_id)?;
        let req = CancelOrderRequest {
            symbol_id,
            subaccount_id: scope::resolve_subaccount(&self.ctx, params.subaccount_id)?,
            key: Some(key),
            dry_run,
            ..Default::default()
        };
        self.cancel_scoped(req).await
    }

    pub async fn cancel_by_client_order_id(
        &self,
        client_order_id: &str,
        symbol: Option<&str>,
        subaccount_id: SubAccountScope,
    ) -> Result<OrderMutationResult> {
        self.cancel_with(CancelOrderParams {
            key: OrderKey::ClientOrderId(client_order_id.to_owned()),
            symbol: symbol.map(|s| s.to_owned()),
            symbol_id: None,
            subaccount_id,
        })
        .await
    }

    pub async fn cancel_by_order_id(
        &self,
        order_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<OrderMutationResult> {
        self.cancel_with(CancelOrderParams {
            key: OrderKey::OrderId(order_id.to_owned()),
            symbol: None,
            symbol_id: None,
            subaccount_id,
        })
        .await
    }

    /// Cancels all matching open orders for the account scope (optional symbol / dry-run).
    ///
    /// It cancels matching orders, those triggers placed included (a TWAP or
    /// POV slice, a ladder's levels, a fired stop's order, a working OCO or
    /// attached exit), and canceling them can end their strategies. Matching
    /// order lists that have not placed their pending member end too.
    /// `matched_orders` counts orders. Without `include_triggers`, an unfired
    /// stop-loss, take-profit or trailing stop stays armed, a running TWAP or
    /// POV can still place slices and a paused trigger stays paused. A ladder
    /// ends once none of its levels is open, and canceling a standalone OCO's
    /// working exit ends both legs. An attached leg whose working exit is
    /// canceled ends canceled, with the parent's other legs when `oco` is
    /// set. Attached legs without a working exit keep protecting the filled
    /// position. To stop every matching trigger in the same request, set
    /// [`CancelAllOpts::include_triggers`] through [`Self::cancel_all_with`];
    /// [`crate::Client::stop_all_trading`] also stops them.
    ///
    /// A `request_id` is generated when omitted (TypeScript/Go/Python parity). Provide a stable
    /// non-empty value via [`Self::cancel_all_with`] when retrying the same logical bulk cancellation.
    ///
    /// `None` cancels on every market; a blank `symbol` is refused, as for
    /// [`Self::cancel_all_with`].
    pub async fn cancel_all(
        &self,
        symbol: Option<&str>,
        dry_run: bool,
        subaccount_id: SubAccountScope,
    ) -> Result<CancelAllOrdersResult> {
        self.cancel_all_with(CancelAllOpts {
            symbol: symbol.map(|s| s.to_owned()),
            dry_run,
            subaccount_id,
            ..Default::default()
        })
        .await
    }

    /// Cancels all matching open orders with full options.
    ///
    /// With [`CancelAllOpts::include_triggers`] it also stops the account's
    /// triggers in the same scope that were created before the request was
    /// accepted, each ending canceled with cancel reason `cancel_all`;
    /// [`CancelAllOrdersResult::matched_triggers`] counts them.
    ///
    /// A `request_id` is generated when omitted. Provide a stable value when retrying the same
    /// logical bulk cancellation: a supplied one is sent exactly as given, never trimmed or
    /// replaced, so a blank or padded one is refused.
    ///
    /// Refused before sending, and before waiting for the catalogs: a blank
    /// `symbol` or `symbols` entry (leave them unset to match every market),
    /// more than one of `symbol`, `symbols` and `symbol_ids`/`symbol_id`, and
    /// an invalid `request_id`. An unknown symbol, a zero symbol ID and more
    /// than 100 markets are refused before sending too.
    pub async fn cancel_all_with(&self, opts: CancelAllOpts) -> Result<CancelAllOrdersResult> {
        Self::check_cancel_all(&opts)?;
        // The inputs that need no catalog are checked before the wait: a
        // failed or pending catalog load never hides their refusal.
        // The sub-account is the handler's check, answered after the
        // request's own fields.
        let subaccount_id = scope::resolve_subaccount(&self.ctx, opts.subaccount_id);
        // A side label is off the wire: it ranks at `side`, field 3, after
        // `symbol_ids` and before `request_id`.
        let mut held = HeldRule::default();
        let side = held
            .note(
                (0, 0, 1),
                opts.side.as_deref().map(Self::parse_side).transpose(),
            )?
            .flatten();
        // A caller's request ID is sent exactly as given, or refused: never
        // trimmed or replaced, so a retry replays the same key. One that
        // breaks its rule is held: the market scope answers first, as the
        // server names `symbol_ids` before `request_id`, its market names
        // checked against the catalog as it stands, never waited for.
        let request_id = held
            .note(
                (0, 0, 2),
                match opts.request_id.as_deref() {
                    Some(id) => exact_write_request_id(id),
                    None => Self::coalesce_request_id(None, "cancel-all"),
                },
            )?
            .unwrap_or_default();
        if (opts.symbol.is_some() || !opts.symbols.is_empty())
            && !held.is_holding()
            && subaccount_id.is_ok()
        {
            self.ctx.wait_for_catalogs().await?;
        }
        let mut ids = opts.symbol_ids.clone();
        if let Some(symbol_id) = opts.symbol_id {
            ids.insert(0, symbol_id);
        }
        let resolved = self.ctx.catalogs.resolve_cancel_all_symbol_ids(
            opts.symbol.as_deref(),
            Some(opts.symbols.as_slice()),
            Some(ids.as_slice()),
            "orders.cancel_all",
        );
        let symbol_ids = match held.note((0, 0, 0), resolved) {
            Ok(ids) => ids.unwrap_or_default(),
            Err(err) => return held.settle(Err(err)),
        };
        let subaccount_id = held.settle(subaccount_id)?;
        let mut req = CancelAllOrdersRequest {
            subaccount_id,
            symbol_ids,
            dry_run: opts.dry_run,
            include_triggers: opts.include_triggers,
            request_id,
            ..Default::default()
        };
        if let Some(side) = side {
            req.side = side.into();
        }
        let client = self.write_client_for(&req);
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersService/CancelAllOrders",
            req,
            |req, opts| client.cancel_all_orders_with_options(req, opts),
        )
        .await?
        .into_owned();
        cancel_all_from_proto(&resp)
    }

    /// Refuse a cancel-all whose market filter would not be sent as given: a
    /// blank symbol would resolve to no market and so match every market.
    pub(crate) fn check_cancel_all(opts: &CancelAllOpts) -> Result<()> {
        const OP: &str = "orders.cancel_all";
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
        // More than one selector is refused before the catalogs are awaited,
        // so a failed or pending catalog load never decides the answer.
        // `symbol_id` is an alias of `symbol_ids`, as the resolver reads it.
        let selected = usize::from(opts.symbol.is_some())
            + usize::from(!opts.symbols.is_empty())
            + usize::from(opts.symbol_id.is_some() || !opts.symbol_ids.is_empty());
        if selected > 1 {
            return Err(Error::validation(format!(
                "{OP} accepts only one of symbol, symbols, or symbol_ids"
            )));
        }
        Ok(())
    }

    fn parse_side(side: &str) -> Result<Side> {
        match side.to_ascii_lowercase().as_str() {
            "buy" => Ok(Side::Buy),
            "sell" => Ok(Side::Sell),
            _ => Err(order_code_refusal(
                leg_codes::INVALID_SIDE,
                "side must be buy or sell",
            )),
        }
    }

    /// Modify an order. `new_price` / `new_qty` must be `Price` / `Quantity` wrappers.
    ///
    /// A `request_id` is generated when omitted (TypeScript/Go/Python parity). Provide a stable
    /// non-empty value when retrying the same logical modification — omitting it on retry mints a
    /// new id and is not an idempotent replay.
    ///
    /// While a cancel of triggers ([`crate::services::TriggersService::cancel_all`], or
    /// [`Self::cancel_all_with`] with `include_triggers`) is ending the order's attached legs, a
    /// modify that adds or changes an attached take-profit, stop-loss or trailing leg is refused
    /// with the retryable `ERROR_CODE_ORDER_MODIFY_IN_PROGRESS`: retry it once the legs have
    /// ended.
    pub async fn modify(&self, params: ModifyOrderParams) -> Result<ModifyOrderResult> {
        self.send_modify(params, false).await
    }

    /// What [`Self::modify`] with `params` would do now, without changing
    /// anything: the same request sent as a dry run (`dry_run`). It runs the
    /// modify's checks and reports, in the returned [`DryRunResult`], whether
    /// a submit would be admitted (a refusal it would get is in `rejection`,
    /// with the same code), the action it would take, the orders and legs it
    /// would change and what it would reserve and release. Nothing is
    /// amended, replaced, reserved or released, and a `request_id` is not
    /// consumed. It is charged to the account's trading read budget, not its
    /// order budget, and needs only the key's spot read permission. Only a
    /// failure of the dry run itself is an error.
    pub async fn preview_modify(&self, params: ModifyOrderParams) -> Result<DryRunResult> {
        let result = self.send_modify(params, true).await?;
        require_dry_run("ModifyOrder", result.dry_run_result)
    }

    async fn send_modify(
        &self,
        params: ModifyOrderParams,
        dry_run: bool,
    ) -> Result<ModifyOrderResult> {
        self.ctx.wait_for_catalogs().await?;
        let mut req = self.encode_modify_params(params)?;
        req.dry_run = dry_run;
        let client = self.write_client_for(&req);
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersService/ModifyOrder",
            req,
            |req, opts| client.modify_order_with_options(req, opts),
        )
        .await?
        .into_owned();
        modify_order_from_proto(&resp)
    }

    pub fn create_params(
        symbol: impl Into<String>,
        side: CreateSide,
        order_type: CreateOrderType,
        quantity: Quantity,
        price: Option<Price>,
        client_order_id: Option<&str>,
    ) -> CreateOrderParams {
        let mut params = CreateOrderParams::new(symbol, side, order_type);
        params.quantity = Some(quantity);
        params.price = price;
        // As given: a blank one is refused when the order is created.
        params.client_order_id = client_order_id.map(str::to_owned);
        params
    }

    /// Resolve the catalog quantity scale for a same-symbol batch replace.
    pub(crate) fn resolve_batch_replace_scale(
        catalogs: &crate::catalogs::Manager,
        symbol: &str,
    ) -> Result<u32> {
        catalogs.base_quantity_scale_for_symbol(symbol).ok_or_else(|| {
            Error::validation(format!(
                "quantity scale for {symbol:?} is unavailable; await client.wait_for_catalogs() before placing orders"
            ))
        })
    }

    #[cfg(feature = "privatews")]
    #[cfg_attr(docsrs, doc(cfg(feature = "privatews")))]
    /// Streams the account's live orders over the private WebSocket.
    ///
    /// `account_id` defaults to the configured account. Events arrive as
    /// [`crate::models::PrivateOrdersEvent`]: `Connected`, a `Snapshot` of
    /// the live view, then one `Unit` per change, with `Stale`,
    /// `Disconnected` and `Error` along the way. Orders use the same
    /// [`crate::models::Order`] model as the order reads and, with the
    /// catalogs loaded, the same base quantity scale. The stream reconnects and resumes
    /// by itself and ends only on a terminal error.
    ///
    /// Reconnects wait a jittered backoff of 0.5 s doubling to 10 s, longer
    /// when the server is at capacity: an upgrade or connect token refused
    /// with `Retry-After` waits that delay (up to a day), and a connection
    /// closed with 1013 (Try Again Later) waits at least 1 s. The pacing
    /// outlives the subscriptions: after every consumer has left, the next
    /// subscribe still waits out the rest of the delay, and the backoff goes
    /// on from its step unless the connection was up for 10 s.
    pub async fn subscribe(
        &self,
        account_id: Option<&str>,
    ) -> Result<crate::realtime::PrivateOrdersSubscription> {
        let account = scope::resolve_account_id(&self.ctx, account_id)?;
        let subscription = self.ctx.realtime.subscribe_private_orders(&account).await?;
        Ok(subscription.with_catalogs(self.ctx.catalogs.clone()))
    }
}

#[derive(Clone)]
pub struct TradesService {
    ctx: ServiceContext,
}

impl TradesService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    pub async fn list(
        &self,
        subaccount_id: SubAccountScope,
        limit: Option<u32>,
    ) -> Result<UserTradesList> {
        self.list_with(ListUserTradesOpts {
            subaccount_id,
            limit,
            ..Default::default()
        })
        .await
    }

    pub async fn list_with(&self, opts: ListUserTradesOpts) -> Result<UserTradesList> {
        validate_time_range("trades.list", opts.start_ts_ns, opts.end_ts_ns)?;
        let limit = check_optional_limit("trades.list", opts.limit, ORDER_READ_LIMIT_MAX)?;
        if opts.order_id.is_some() && opts.lineage_id.is_some() {
            return Err(Error::validation(
                "trades.list order_id and lineage_id are mutually exclusive",
            ));
        }
        if opts.through_generation.is_some() && opts.lineage_id.is_none() {
            return Err(Error::validation(
                "trades.list through_generation requires lineage_id",
            ));
        }
        if opts.through_generation == Some(0) {
            return Err(Error::validation(
                "trades.list through_generation must be a positive integer",
            ));
        }
        // Checked before the catalog wait, so a failed load never hides it.
        let side = side_filter(opts.side.as_deref())?;
        if opts.symbol_id.is_none()
            && opts
                .symbol
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty())
        {
            self.ctx.wait_for_catalogs().await?;
        }
        let symbol_id = if opts.after_match_id.is_some() {
            self.ctx.catalogs.required_order_symbol_id(
                opts.symbol.as_deref(),
                opts.symbol_id,
                "after_match_id",
            )?
        } else {
            self.ctx
                .catalogs
                .optional_order_symbol_id(opts.symbol.as_deref(), opts.symbol_id)?
        };
        let execution_scope = match (opts.order_id, opts.lineage_id) {
            (Some(order_id), None) => Some(get_user_trades_request::ExecutionScope::OrderId(
                pid::parse_input(f::get_user_trades_request::ORDER_ID, &order_id, "order_id")?,
            )),
            (None, Some(lineage_id)) => Some(get_user_trades_request::ExecutionScope::LineageId(
                pid::parse_input(
                    f::get_user_trades_request::LINEAGE_ID,
                    &lineage_id,
                    "lineage_id",
                )?,
            )),
            _ => None,
        };
        let req = GetUserTradesRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, opts.subaccount_id)?,
            symbol_id,
            after_match_id: opts.after_match_id,
            // None omits the limit for the server's default.
            limit,
            page_token: opts.page_token.unwrap_or_default(),
            through_generation: opts.through_generation,
            include_transfers: opts.include_transfers,
            execution_scope,
            start_ts_ns: opts.start_ts_ns,
            end_ts_ns: opts.end_ts_ns,
            side,
            ..Default::default()
        };
        let client = OrdersReadServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/orders.v1.OrdersReadService/GetUserTrades",
            req,
            |req, opts| client.get_user_trades_with_options(req, opts),
        )
        .await?
        .into_owned();
        let mut list = user_trades_list_from_proto(&resp)?;
        self.ctx.settle_catalogs().await;
        for trade in &mut list.trades {
            scale_trade(&self.ctx.catalogs, trade);
        }
        Ok(list)
    }

    /// Subscribe to private user trade updates.
    ///
    /// Each publication batches fills; every fill arrives on its own, oldest
    /// first per symbol. A fill that fails to decode is reported through the
    /// subscription's error callback without dropping the rest of its batch.
    pub async fn subscribe(
        &self,
        account_id: Option<&str>,
    ) -> Result<crate::realtime::TypedSubscription<UserTrade>> {
        let account = scope::resolve_account_channel_id(&self.ctx, account_id)?;
        let channel = format!("private:spot:trades:{account}:proto");
        // Each fill takes its pair's base quantity scale from the catalogs
        // loaded when it arrives, as `list` does; a member that failed to
        // decode stays an error in its slot.
        let catalogs = self.ctx.catalogs.clone();
        self.ctx
            .realtime
            .subscribe_proto_batch(&channel, move |bytes: &[u8]| {
                let mut trades = crate::codecs::decode::user_trade_batch_from_bytes(bytes)?;
                for trade in trades.iter_mut().flatten() {
                    scale_trade(&catalogs, trade);
                }
                Ok(trades)
            })
            .await
    }
}

/// Gives a read order's quantities the pair's base quantity scale from the
/// loaded catalogs, as the order book does. Reads never wait for the
/// catalogs: without them, quantities keep no scale. An order without a pair,
/// a refused batch replacement, looks up none and keeps no scale.
pub(crate) fn scale_order(catalogs: &CatalogManager, order: &mut Order) {
    let base_scale = order
        .symbol_id
        .and_then(|symbol_id| catalogs.base_quantity_scale_for_symbol_id(symbol_id));
    attach_order_scale(order, base_scale);
}

fn scale_trade(catalogs: &CatalogManager, trade: &mut UserTrade) {
    attach_trade_scale(
        trade,
        catalogs.base_quantity_scale_for_symbol_id(trade.symbol_id),
    );
}

fn scale_orders(ctx: &ServiceContext, mut list: OrdersList) -> OrdersList {
    for order in &mut list.orders {
        scale_order(&ctx.catalogs, order);
    }
    list
}

/// `None` sends nothing: the server then watches the last trade price.
/// Mark price is refused, since spot markets have none, with
/// `ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED` and no violation: it is a
/// defined source, not one the leg's field rule refuses.
fn risk_trigger_price_source(
    kind: Option<TriggerPriceSourceKind>,
) -> Result<buffa::EnumValue<TriggerPriceSource>> {
    Ok(match kind {
        None => TriggerPriceSource::TriggerPriceSourceUnspecified,
        Some(TriggerPriceSourceKind::LastPrice) => TriggerPriceSource::LastPrice,
        Some(TriggerPriceSourceKind::IndexPrice) => TriggerPriceSource::IndexPrice,
        Some(TriggerPriceSourceKind::MarkPrice) => {
            return Err(order_code_refusal(
                leg_codes::TRIGGER_PRICE_SOURCE_UNSUPPORTED,
                "attached trigger_price_source MarkPrice is not supported: spot markets have no mark price",
            ));
        }
    }
    .into())
}

/// A new order's base or quote size in `domain`, resolved for `pair` at
/// `scale`. A value that does not fit the pair (another domain, scale,
/// symbol or symbol ID, or a quote amount without a scale) keeps its uncoded
/// refusal, checked first. A size that fits and is not positive is refused
/// with `ERROR_CODE_BAD_QTY`, `message` and the violation `field_path` (rule
/// `positive`).
/// A quote size on an order it does not fit: `ERROR_CODE_VALIDATION_ERROR`
/// with the violation the server gives under `rules`: create's handler's
/// `handler_rule` on `field_path`, in the SDK's words, or the contract's
/// `cel_rule` on `order`, in its message `cel_detail`.
fn sizing_eligibility_refusal(
    rules: RuleIds,
    field_path: &str,
    handler_rule: &str,
    cel_rule: &str,
    cel_detail: &str,
    message: &str,
) -> Error {
    match rules {
        RuleIds::Handler => {
            violation_text::rule_refusal(field_path, handler_rule, message, message)
        }
        RuleIds::Contract => violation_text::rule_refusal("order", cel_rule, message, cel_detail),
    }
}

/// The order ID a modify, cancel, batch cancel or batch replace names an
/// order by. One that is 0 or does not decode names no order: it is refused
/// with `ERROR_CODE_INVALID_ORDER_ID` ("The order identifier ... is not
/// valid"), the public ID refusal's message and no violation.
fn order_key_order_id(kind: IdKind, oid: &str) -> Result<u64> {
    pid::parse_input(kind, oid, "order_id").map_err(|err| match err {
        Error::Validation(message) => order_code_refusal(leg_codes::INVALID_ORDER_ID, message),
        other => other,
    })
}

/// [`order_key_order_id`] where the key has a place in the server's order:
/// its refusal is held in `held` at `rank`, the key's place, whether the ID
/// is 0 or does not decode, which keeps it off the wire.
fn held_order_key_order_id(
    kind: IdKind,
    oid: &str,
    held: &mut HeldRule,
    rank: Rank,
) -> Result<u64> {
    let id = order_key_order_id(kind, oid);
    Ok(held.note(rank, id)?.unwrap_or_default())
}

/// [`held_order_key_order_id`] of batch item `index`, whose refusal names
/// the item ([`at_batch_item`]).
fn held_batch_order_key_order_id(
    kind: IdKind,
    oid: &str,
    index: usize,
    held: &mut HeldRule,
    rank: Rank,
) -> Result<u64> {
    let id = order_key_order_id(kind, oid).map_err(|err| at_batch_item(err, index));
    Ok(held.note(rank, id)?.unwrap_or_default())
}

/// The scaled value an order carries in place of a quantity past the pair's
/// step while its other checks run on: positive, it lets no other check
/// refuse the quantity. The order is never sent with it: the held refusal
/// answers.
const STEP_STAND_IN: i64 = 1;

/// [`past_the_step_at`] for `pair`.
fn past_the_step(qty: &Quantity, pair: &Market, field: &str) -> Option<String> {
    past_the_step_at(
        qty,
        (pair.base_quantity_scale, &pair.symbol, pair.symbol_id),
        field,
    )
}

/// The refusal's message when `qty`, a base quantity for the pair of
/// `(scale, symbol, symbol_id)`, is off the pair's step: at a scale finer
/// than the pair's, with a digit past it. `None` for any other quantity: a
/// coarser scale, a finer one that divides evenly to the pair's, or one for
/// another domain, symbol or pair keeps its uncoded mismatch refusal, as a
/// value that is not positive keeps its own.
fn past_the_step_at(
    qty: &Quantity,
    (scale, symbol, symbol_id): (u32, &str, u32),
    field: &str,
) -> Option<String> {
    let own = qty.scale().filter(|own| *own > scale)?;
    if qty.as_scaled() <= 0 {
        return None;
    }
    qty.compatible_with(
        crate::QuantityDomain::OrderBase,
        Some(own),
        Some(symbol),
        Some(symbol_id),
    )
    .ok()?;
    // 10^(own - scale) past i64 is more than any scaled value: uneven.
    if let Some(step) = 10_i64.checked_pow(own - scale)
        && qty.as_scaled() % step == 0
    {
        return None;
    }
    let text = crate::codecs::scalars::format_qty_scaled(qty.as_scaled(), own).ok()?;
    Some(format!(
        "{field} supports at most {scale} decimal places: {text}"
    ))
}

fn coded_size(
    qty: &Quantity,
    domain: crate::QuantityDomain,
    scale: u32,
    pair: &Market,
    field_path: &str,
    message: &str,
) -> Result<i64> {
    let symbol = Some(pair.symbol.as_str());
    let resolve = || match domain {
        crate::QuantityDomain::OrderQuote => {
            resolve_quote_qty_scaled(qty, scale, symbol, Some(pair.symbol_id))
        }
        _ => resolve_qty_scaled(qty, scale, symbol, Some(pair.symbol_id)),
    };
    if qty.as_scaled() > 0 {
        return resolve();
    }
    // A quote amount must carry its scale: the resolver refuses one without.
    if domain == crate::QuantityDomain::OrderQuote && qty.scale().is_none() {
        return resolve();
    }
    qty.compatible_with(domain, Some(scale), symbol, Some(pair.symbol_id))?;
    Err(order_field_refusal(
        leg_codes::BAD_QTY,
        field_path.to_owned(),
        "positive",
        message,
    ))
}

/// The loop of [`OrdersService::wait_for_order_trades_complete`]: `poll`
/// reads the order with every execution page once.
async fn wait_for_trades_complete<F, Fut>(
    key: &OrderKey,
    timeout: Duration,
    mut poll: F,
) -> Result<GetOrderResult>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<GetOrderResult>>,
{
    let timeout = if timeout.is_zero() {
        Duration::from_secs(15)
    } else {
        timeout
    };
    let deadline = tokio::time::Instant::now() + timeout;
    let timed_out = || {
        Error::transport(format!(
            "timed out waiting for order trades to match cum_qty (key={key:?})"
        ))
    };
    loop {
        let last = tokio::time::timeout_at(deadline, poll())
            .await
            .map_err(|_| timed_out())??;
        // The timeout polls the read before its timer, so a read can finish
        // after the deadline (for example while it decodes): that is no
        // success.
        if tokio::time::Instant::now() >= deadline {
            return Err(timed_out());
        }
        if order_trades_projection_complete(&last) {
            return Ok(last);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(timed_out());
        }
        tokio::time::sleep_until(
            deadline.min(tokio::time::Instant::now() + Duration::from_millis(100)),
        )
        .await;
    }
}

fn order_trades_projection_complete(result: &GetOrderResult) -> bool {
    let Some(order) = result.order.as_ref() else {
        return false;
    };
    if !matches!(order.status.as_str(), "filled" | "canceled" | "rejected") {
        return false;
    }
    let Some(cum) = order.cum_qty.as_ref() else {
        return false;
    };
    let cum = cum.as_scaled();
    if cum == 0 {
        return true;
    }
    let mut trade_sum = 0_i64;
    for trade in &result.trades {
        let Some(qty) = trade.qty.as_ref() else {
            return false;
        };
        let Some(sum) = trade_sum.checked_add(qty.as_scaled()) else {
            return false;
        };
        trade_sum = sum;
    }
    trade_sum == cum
}

/// A refusal of an attached leg's field: [`Error::Api`] with `code` and
/// `message`; on an order (`leg_path` is the leg's path), the violation of
/// `{leg_path}.{field}` under `rule_id`, as the order check names it. A
/// modify's or batch replace's names none.
fn leg_refusal(
    code: &str,
    message: impl Into<String>,
    (leg_path, field): (Option<&str>, &str),
    rule_id: &str,
) -> Error {
    let message = message.into();
    match leg_path {
        Some(path) => order_field_refusal(code, format!("{path}.{field}"), rule_id, &message),
        None => order_code_refusal(code, message),
    }
}

/// An attached leg's price in ticks. One that does not fit `symbol` keeps
/// its uncoded refusal; one that is not positive is refused with `code`
/// and `{label} must be positive` ([`leg_refusal`], rule `positive`).
fn leg_price(
    price: &Price,
    symbol: Option<&str>,
    label: &str,
    code: &str,
    field: (Option<&str>, &str),
) -> Result<i64> {
    price.compatible_with(symbol)?;
    let ticks = price.as_ticks();
    if ticks <= 0 {
        return Err(leg_refusal(
            code,
            format!("{label} must be positive"),
            field,
            "positive",
        ));
    }
    Ok(ticks)
}

fn resolve_new_price_ticks(price: &Price, symbol: &str, field_path: &str) -> Result<i64> {
    let ticks = resolve_price_ticks(price, Some(symbol))?;
    if ticks <= 0 {
        return Err(violation_text::rule_refusal(
            field_path,
            "int64.gt",
            "new_price must be positive; leave it None to keep the order's price",
            violation_text::greater_than(0),
        ));
    }
    Ok(ticks)
}

/// A modify or batch replace quantity. As for the price, 0 would read as no
/// change: leave `new_qty` `None` to keep the quantity.
///
/// A zero quantity is refused with `ERROR_CODE_VALIDATION_ERROR` and the
/// contract's `int64.gt` violation at `field_path`, once it fits the market:
/// one at another scale, symbol or domain keeps its uncoded mismatch refusal.
fn resolve_new_qty_scaled(
    qty: &Quantity,
    scale: u32,
    symbol: &str,
    symbol_id: u32,
    field_path: &str,
) -> Result<i64> {
    if qty.as_scaled() <= 0 {
        qty.compatible_with(
            crate::QuantityDomain::OrderBase,
            Some(scale),
            Some(symbol),
            Some(symbol_id),
        )?;
        return Err(violation_text::rule_refusal(
            field_path,
            "int64.gt",
            "new_qty must be positive; leave it None to keep the order's quantity",
            violation_text::greater_than(0),
        ));
    }
    resolve_qty_scaled(qty, scale, Some(symbol), Some(symbol_id))
}

/// The `lineage_id` of an optional lineage filter: `None` when absent; an ID
/// that is not an order ID, or zero, is refused.
fn lineage_filter(kind: IdKind, lineage_id: Option<&str>) -> Result<Option<u64>> {
    lineage_id
        .map(|raw| pid::parse_input(kind, raw, "lineage_id"))
        .transpose()
}

#[cfg(test)]
mod tests {
    /// Markets are added one at a time and refused at the 101st distinct
    /// one, however many more there are; repeats are not counted.
    #[test]
    fn read_markets_stop_at_the_101st_distinct_market() {
        let mut markets = super::ReadMarkets::default();
        let mut read = 0;
        let err = (1u32..)
            .inspect(|_| read += 1)
            .flat_map(|id| [id, id])
            .try_for_each(|id| markets.add(id, "orders.list_history"))
            .unwrap_err();
        assert_eq!(read, 101);
        assert_eq!(markets.ids.len(), 100);
        assert!(
            err.to_string().contains("accepts at most 100 markets"),
            "{err}"
        );
    }

    use super::*;
    use crate::models::Order;
    use crate::models::OrderSelfTradePrevention;
    use crate::proto::orders::v1::SelfTradePreventionMode;
    use crate::proto::orders::v1::TakeProfitPolicy;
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
                    "base_quantity_scale": 8,
                    "quote_quantity_scale": 6
                }]
            }))
            .expect("hydrate");
        client
    }

    fn gtd_quantity_price() -> (Quantity, Price) {
        (
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        )
    }

    #[test]
    fn encode_limit_gtd() {
        let client = client();
        let (quantity, price) = gtd_quantity_price();
        let mut params = create_params(quantity, price);
        params.time_in_force = Some(CreateTimeInForce::Gtd);
        params.expire_at = Some(SystemTime::now() + Duration::from_secs(3600));
        let intent = client.orders.order_intent_from_params(&params).unwrap();
        match intent.execution {
            Some(order_intent::Execution::LimitGtd(gtd)) => {
                assert_eq!(gtd.price_ticks, 50_000_000_000);
                assert!(gtd.post_only);
                assert!(gtd.expire_at.is_set());
            }
            other => panic!("expected limit_gtd, got {other:?}"),
        }
    }

    #[test]
    fn encode_gtd_requires_expire_at() {
        let client = client();
        let (quantity, price) = gtd_quantity_price();
        let mut params = create_params(quantity, price);
        params.time_in_force = Some(CreateTimeInForce::Gtd);
        let err = client
            .orders
            .order_intent_from_params(&params)
            .expect_err("missing expire_at");
        assert!(err.to_string().contains("requires expire_at"));
    }

    #[test]
    fn encode_rejects_expire_at_outside_gtd() {
        let client = client();
        let (quantity, price) = gtd_quantity_price();
        let mut params = create_params(quantity, price);
        params.expire_at = Some(SystemTime::now() + Duration::from_secs(3600));
        let err = client
            .orders
            .order_intent_from_params(&params)
            .expect_err("expire_at on GTC");
        assert!(err.to_string().contains("only valid for limit GTD"));
    }

    /// An attached trailing distance in ticks is a price delta in 1e-9
    /// quote-unit ticks, sent as given: 0.5 USDT is 500_000_000.
    #[test]
    fn attached_trailing_distance_ticks_are_price_ticks() {
        use crate::proto::orders::v1::trailing_stop_policy;
        let client = client();
        for (distance, ticks) in [("50", 50_000_000_000_i64), ("0.5", 500_000_000)] {
            let converted = Price::from_decimal_str(distance, None).unwrap().as_ticks();
            let mut params = create_params(
                Quantity::from_scaled(
                    10_000_000,
                    Some(8),
                    crate::QuantityDomain::OrderBase,
                    Some("BTC-USDT".into()),
                    Some(7),
                )
                .unwrap(),
                Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
            );
            params.attached_risk = Some(AttachedRisk {
                trailing_stop: Some(TrailingStop::new(TrailingDistance::Ticks(converted))),
                ..Default::default()
            });
            let req = client.orders.encode_create_params(&params).unwrap();
            let risk = req
                .order
                .as_option()
                .and_then(|order| order.attached_risk.as_option())
                .expect("attached risk");
            let Some(risk_policy::StopLeg::TrailingStop(policy)) = risk.stop_leg.as_ref() else {
                panic!("expected a trailing stop leg, got {:?}", risk.stop_leg);
            };
            assert_eq!(
                policy.trailing_distance,
                Some(trailing_stop_policy::TrailingDistance::TrailingDistanceTicks(ticks)),
                "{distance}"
            );
        }
    }

    fn create_params(quantity: Quantity, price: Price) -> CreateOrderParams {
        CreateOrderParams {
            symbol: "BTC-USDT".into(),
            symbol_id: None,
            side: CreateSide::Buy,
            order_type: CreateOrderType::Limit,
            quantity: Some(quantity),
            display_quantity: None,
            max_quote_debit_scaled: None,
            quote_proceeds_scaled: None,
            price: Some(price),
            peg: None,
            time_in_force: None,
            client_order_id: Some("order-equivalence".into()),
            subaccount_id: SubAccountScope::Default,
            post_only: Some(true),
            market_client_ref_price: None,
            fee_asset: None,
            self_trade_prevention: None,
            market_max_slippage: None,
            attached_risk: None,
            expire_at: None,
        }
    }

    #[test]
    fn decimal_and_scaled_create_encode_identically() {
        let client = client();
        let decimal = create_params(
            Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7)).unwrap(),
            Price::from_decimal_str("50000", Some("BTC-USDT".into())).unwrap(),
        );
        let scaled = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );

        let decimal_wire = client.orders.encode_create_params(&decimal).unwrap();
        let scaled_wire = client.orders.encode_create_params(&scaled).unwrap();
        assert_eq!(decimal_wire.encode_to_vec(), scaled_wire.encode_to_vec());
    }

    fn modify_params(new_price: Option<Price>, new_qty: Option<Quantity>) -> ModifyOrderParams {
        ModifyOrderParams {
            symbol: "BTC-USDT".into(),
            key: OrderKey::OrderId("ord_2".into()),
            subaccount_id: SubAccountScope::Default,
            request_id: Some("modify-equivalence".into()),
            new_price,
            new_qty,
            new_attached_risk: None,
            clear_attached_risk: false,
            behavior: Some("amend_or_replace".into()),
            new_client_order_id: None,
        }
    }

    /// An attached trailing stop read from an order and sent back on a modify
    /// keeps the buy-back limit the server returned.
    #[test]
    fn trailing_stop_read_back_and_sent_to_modify_keeps_its_limit() {
        use crate::codecs::decode::order_from_proto;
        use crate::proto::orders::v1::{
            AttachedRisk as ProtoAttachedRisk, AttachedRiskTrailingStop, Order as ProtoOrder,
            TrailingStopPolicy, trailing_stop_policy,
        };

        let read = order_from_proto(&ProtoOrder {
            order_id: 7001,
            symbol_id: 7,
            attached_risk: ProtoAttachedRisk {
                trailing_stop: AttachedRiskTrailingStop {
                    policy: TrailingStopPolicy {
                        trailing_distance: Some(
                            trailing_stop_policy::TrailingDistance::TrailingDistanceBps(100),
                        ),
                        limit_price_ticks: 85_000_000_000_000,
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .unwrap();
        let mut modify = modify_params(None, None);
        modify.new_attached_risk = read.attached_risk;
        let wire = client().orders.encode_modify_params(modify).unwrap();
        let policy = wire
            .new_attached_risk
            .as_option()
            .expect("new_attached_risk");
        let Some(risk_policy::StopLeg::TrailingStop(trailing)) = policy.stop_leg.as_ref() else {
            panic!("trailing stop leg missing: {policy:?}");
        };
        assert_eq!(trailing.limit_price_ticks, 85_000_000_000_000);
    }

    #[test]
    fn decimal_and_scaled_modify_encode_identically() {
        let client = client();
        let decimal = modify_params(
            Some(Price::from_decimal_str("50001", Some("BTC-USDT".into())).unwrap()),
            Some(Quantity::from_decimal_str("0.2", 8, Some("BTC-USDT".into()), Some(7)).unwrap()),
        );
        let scaled = modify_params(
            Some(Price::from_ticks(50_001_000_000_000, Some("BTC-USDT".into())).unwrap()),
            Some(
                Quantity::from_scaled(
                    20_000_000,
                    Some(8),
                    crate::QuantityDomain::OrderBase,
                    Some("BTC-USDT".into()),
                    Some(7),
                )
                .unwrap(),
            ),
        );

        let decimal_wire = client.orders.encode_modify_params(decimal).unwrap();
        let scaled_wire = client.orders.encode_modify_params(scaled).unwrap();
        assert_eq!(decimal_wire.encode_to_vec(), scaled_wire.encode_to_vec());
    }

    #[test]
    fn batch_replace_requires_catalog_quantity_scale() {
        let catalogs = crate::catalogs::Manager::new();
        let err = OrdersService::resolve_batch_replace_scale(&catalogs, "BTC-USDT").unwrap_err();
        assert!(
            err.to_string().contains("quantity scale"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn batch_replace_uses_symbol_catalog_quantity_scale() {
        let client = client();
        assert_eq!(
            OrdersService::resolve_batch_replace_scale(&client.catalogs, "BTC-USDT").unwrap(),
            8
        );
    }

    #[test]
    fn modify_validates_key_and_patch() {
        let client = client();
        let empty_key = ModifyOrderParams {
            key: OrderKey::ClientOrderId(String::new()),
            ..modify_params(Some(Price::from_ticks(1, None).unwrap()), None)
        };
        assert!(client.orders.encode_modify_params(empty_key).is_err());

        let no_patch = modify_params(None, None);
        assert!(client.orders.encode_modify_params(no_patch).is_err());
    }

    fn stop_leg_source(policy: &RiskPolicy) -> buffa::EnumValue<TriggerPriceSource> {
        match policy.stop_leg.as_ref().expect("stop leg") {
            risk_policy::StopLeg::StopLoss(leg) => leg.trigger_price_source,
            risk_policy::StopLeg::TrailingStop(leg) => leg.trigger_price_source,
        }
    }

    /// A limit order's price and an attached leg's trigger, child limit and
    /// activation prices are positive (`gt: 0`, and an activation price is
    /// no price at 0): a zero one on create is refused before sending in
    /// every input form, naming the price, rather than encoded as an empty
    /// price or no activation.
    #[test]
    fn create_refuses_a_zero_price_in_every_form() {
        use crate::models::{AttachedRisk, RiskLeg, TrailingDistance, TrailingStop};

        let client = client();
        let qty = || {
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap()
        };
        let btc = |ticks: i64| Price::from_ticks(ticks, Some("BTC-USDT".into())).unwrap();
        let zeros = [
            (
                "decimal 0",
                Price::from_decimal_str("0", Some("BTC-USDT".into())).unwrap(),
            ),
            (
                "decimal 0.00",
                Price::from_decimal_str("0.00", Some("BTC-USDT".into())).unwrap(),
            ),
            ("0 ticks", btc(0)),
        ];
        let leg = |trigger: Price, order_type, limit: Option<Price>| RiskLeg {
            trigger_price: Some(trigger),
            trigger_price_source: None,
            order_type: Some(order_type),
            limit_price: limit,
            state: None,
        };
        for (form, zero) in zeros {
            let mut cases: Vec<(&str, CreateOrderParams, &str)> = Vec::new();
            for tif in [
                None,
                Some(CreateTimeInForce::Gtc),
                Some(CreateTimeInForce::Ioc),
                Some(CreateTimeInForce::Fok),
            ] {
                let mut p = create_params(qty(), zero.clone());
                p.post_only = None;
                p.time_in_force = tif;
                cases.push(("limit price", p, "price must be positive"));
            }
            let risk = |risk: AttachedRisk| {
                let mut p = create_params(qty(), btc(50_000_000_000_000));
                p.attached_risk = Some(risk);
                p
            };
            cases.push((
                "take_profit trigger",
                risk(AttachedRisk {
                    take_profit: Some(leg(zero.clone(), CreateOrderType::Market, None)),
                    ..Default::default()
                }),
                "take_profit trigger_price must be positive",
            ));
            cases.push((
                "stop_loss trigger",
                risk(AttachedRisk {
                    stop_loss: Some(leg(zero.clone(), CreateOrderType::Market, None)),
                    ..Default::default()
                }),
                "stop_loss trigger_price must be positive",
            ));
            cases.push((
                "take_profit child limit",
                risk(AttachedRisk {
                    take_profit: Some(leg(
                        btc(51_000_000_000_000),
                        CreateOrderType::Limit,
                        Some(zero.clone()),
                    )),
                    ..Default::default()
                }),
                "take_profit limit_price must be positive",
            ));
            cases.push((
                "stop_loss child limit",
                risk(AttachedRisk {
                    stop_loss: Some(leg(
                        btc(49_000_000_000_000),
                        CreateOrderType::Limit,
                        Some(zero.clone()),
                    )),
                    ..Default::default()
                }),
                "stop_loss limit_price must be positive",
            ));
            cases.push((
                "trailing activation",
                risk(AttachedRisk {
                    trailing_stop: Some(
                        TrailingStop::new(TrailingDistance::Bps(100))
                            .with_activation_price(zero.clone()),
                    ),
                    ..Default::default()
                }),
                "leave it None for no activation price",
            ));
            for (label, params, want) in cases {
                let err = client
                    .orders
                    .encode_create_params(&params)
                    .expect_err(&format!("{label} {form}"));
                // Each price carries the contract's code for it and the
                // violation of its `price_ticks` (an attached leg's under
                // `order.attached_risk.`), rule `positive`. An explicit zero
                // activation price is this SDK's own refusal.
                let code = match label {
                    "limit price" => Some("ERROR_CODE_BAD_PRICE"),
                    "take_profit trigger" | "stop_loss trigger" => {
                        Some("ERROR_CODE_TRIGGER_PRICE_INVALID")
                    }
                    "take_profit child limit" | "stop_loss child limit" => {
                        Some("ERROR_CODE_BAD_PRICE")
                    }
                    _ => None,
                };
                match code {
                    Some(code) => assert!(
                        matches!(&err, Error::Api { code: got, violations, .. }
                            if got == code
                                && violations.len() == 1
                                && violations[0].rule_id == "positive"
                                && violations[0].field_path.starts_with(
                                    if label == "limit price" {
                                        "order.limit_"
                                    } else {
                                        "order.attached_risk."
                                    },
                                )
                                && violations[0].field_path.ends_with("price_ticks")),
                        "{label} {form}: {err:?}"
                    ),
                    None => assert!(
                        matches!(err, Error::Validation(_)),
                        "{label} {form}: {err:?}"
                    ),
                }
                assert!(err.to_string().contains(want), "{label} {form}: {err}");
            }
        }
    }

    #[test]
    fn attached_risk_encodes_on_create_and_modify() {
        use crate::models::{AttachedRisk, RiskLeg, TriggerPriceSourceKind};

        let client = client();
        let risk = AttachedRisk {
            take_profit: Some(RiskLeg {
                trigger_price: Some(
                    Price::from_ticks(51_000_000_000, Some("BTC-USDT".into())).unwrap(),
                ),
                trigger_price_source: None,
                order_type: Some(CreateOrderType::Market),
                limit_price: None,
                state: None,
            }),
            stop_loss: Some(RiskLeg {
                trigger_price: Some(
                    Price::from_ticks(49_000_000_000, Some("BTC-USDT".into())).unwrap(),
                ),
                trigger_price_source: None,
                order_type: Some(CreateOrderType::Limit),
                limit_price: Some(
                    Price::from_ticks(48_900_000_000, Some("BTC-USDT".into())).unwrap(),
                ),
                state: None,
            }),
            trailing_stop: None,
            oco: true,
        };

        let mut create = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        create.attached_risk = Some(risk.clone());
        let create_wire = client.orders.encode_create_params(&create).unwrap();
        let order = create_wire.order.as_option().unwrap();
        assert!(order.attached_risk.is_set());
        assert!(order.attached_risk.as_option().unwrap().oco);

        let mut modify = modify_params(None, None);
        modify.new_attached_risk = Some(risk);
        let modify_wire = client.orders.encode_modify_params(modify).unwrap();
        assert!(modify_wire.new_attached_risk.is_set());

        // No source sends nothing: the server watches the last trade price.
        let policy = order.attached_risk.as_option().unwrap();
        assert_eq!(
            policy.take_profit.as_option().unwrap().trigger_price_source,
            TriggerPriceSource::TriggerPriceSourceUnspecified
        );

        let mut index = create;
        index
            .attached_risk
            .as_mut()
            .unwrap()
            .take_profit
            .as_mut()
            .unwrap()
            .trigger_price_source = Some(TriggerPriceSourceKind::IndexPrice);
        let wire = client.orders.encode_create_params(&index).unwrap();
        let policy = wire
            .order
            .as_option()
            .unwrap()
            .attached_risk
            .as_option()
            .unwrap();
        assert_eq!(
            policy.take_profit.as_option().unwrap().trigger_price_source,
            TriggerPriceSource::IndexPrice
        );
        assert_eq!(
            stop_leg_source(policy),
            TriggerPriceSource::TriggerPriceSourceUnspecified
        );
    }

    /// An order read with attached legs feeds create and modify unchanged,
    /// and each leg keeps the price it watches.
    #[test]
    fn attached_risk_read_round_trips_its_trigger_price_source() {
        use crate::codecs::decode::order_from_proto;
        use crate::models::TriggerPriceSourceKind;
        use crate::proto::orders::v1::{
            AttachedRisk as ProtoAttachedRisk, AttachedRiskStopLoss, AttachedRiskTakeProfit,
            AttachedRiskTrailingStop, Order as ProtoOrder,
        };

        let market_child = || RiskExecution {
            execution: Some(risk_execution::Execution::MarketIoc(Box::default())),
            ..Default::default()
        };
        let read = |stop_loss: bool| ProtoOrder {
            order_id: 1,
            symbol_id: 7,
            attached_risk: ProtoAttachedRisk {
                take_profit: AttachedRiskTakeProfit {
                    policy: TakeProfitPolicy {
                        trigger_price_ticks: 51_000_000_000,
                        child: market_child().into(),
                        trigger_price_source: TriggerPriceSource::IndexPrice.into(),
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                }
                .into(),
                stop_loss: if stop_loss {
                    AttachedRiskStopLoss {
                        policy: StopLossPolicy {
                            trigger_price_ticks: 49_000_000_000,
                            child: market_child().into(),
                            trigger_price_source: TriggerPriceSource::LastPrice.into(),
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    }
                    .into()
                } else {
                    Default::default()
                },
                trailing_stop: if stop_loss {
                    Default::default()
                } else {
                    AttachedRiskTrailingStop {
                        policy: TrailingStopPolicy {
                            trailing_distance: Some(
                                trailing_stop_policy::TrailingDistance::TrailingDistanceBps(25),
                            ),
                            trigger_price_source: TriggerPriceSource::IndexPrice.into(),
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    }
                    .into()
                },
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };

        let client = client();
        for stop_loss in [true, false] {
            let risk = order_from_proto(&read(stop_loss))
                .unwrap()
                .attached_risk
                .expect("attached_risk");
            assert_eq!(
                risk.take_profit.as_ref().unwrap().trigger_price_source,
                Some(TriggerPriceSourceKind::IndexPrice)
            );

            let mut create = create_params(
                Quantity::from_scaled(
                    10_000_000,
                    Some(8),
                    crate::QuantityDomain::OrderBase,
                    Some("BTC-USDT".into()),
                    Some(7),
                )
                .unwrap(),
                Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
            );
            create.attached_risk = Some(risk.clone());
            let create_wire = client.orders.encode_create_params(&create).unwrap();
            let mut modify = modify_params(None, None);
            modify.new_attached_risk = Some(risk);
            let modify_wire = client.orders.encode_modify_params(modify).unwrap();

            for policy in [
                create_wire
                    .order
                    .as_option()
                    .unwrap()
                    .attached_risk
                    .as_option()
                    .unwrap(),
                modify_wire.new_attached_risk.as_option().unwrap(),
            ] {
                assert_eq!(
                    policy.take_profit.as_option().unwrap().trigger_price_source,
                    TriggerPriceSource::IndexPrice
                );
                if stop_loss {
                    assert_eq!(stop_leg_source(policy), TriggerPriceSource::LastPrice);
                } else {
                    assert_eq!(stop_leg_source(policy), TriggerPriceSource::IndexPrice);
                }
            }
        }
    }

    #[test]
    #[allow(deprecated)]
    fn attached_trailing_stop_validates_positive_fields_and_rejects_silent_compat() {
        use crate::models::{
            AttachedRisk, MaxSlippage, TrailingDistance, TrailingStop, TriggerPriceSourceKind,
        };

        let client = client();
        let base = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );

        let mut zero_distance = base.clone();
        zero_distance.attached_risk = Some(AttachedRisk {
            trailing_stop: Some(TrailingStop {
                distance: Some(TrailingDistance::Ticks(0)),
                activation_price: None,
                limit_price: None,
                trigger_price_source: None,
                order_type: None,
                max_slippage: None,
                state: None,
            }),
            ..Default::default()
        });
        let err = client
            .orders
            .encode_create_params(&zero_distance)
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("trailing_distance_ticks must be positive")
        );

        let mut zero_slip = base.clone();
        zero_slip.attached_risk = Some(AttachedRisk {
            trailing_stop: Some(TrailingStop {
                distance: Some(TrailingDistance::Bps(25)),
                activation_price: None,
                limit_price: None,
                trigger_price_source: None,
                order_type: None,
                max_slippage: Some(MaxSlippage::Ticks(0)),
                state: None,
            }),
            ..Default::default()
        });
        let err = client.orders.encode_create_params(&zero_slip).unwrap_err();
        assert!(
            err.to_string()
                .contains("max_slippage_ticks must be positive")
        );

        let mut with_source = base.clone();
        with_source.attached_risk = Some(AttachedRisk {
            trailing_stop: Some(TrailingStop {
                distance: Some(TrailingDistance::Bps(25)),
                activation_price: None,
                limit_price: None,
                trigger_price_source: Some(TriggerPriceSourceKind::IndexPrice),
                order_type: None,
                max_slippage: None,
                state: None,
            }),
            ..Default::default()
        });
        let wire = client.orders.encode_create_params(&with_source).unwrap();
        let policy = wire
            .order
            .as_option()
            .unwrap()
            .attached_risk
            .as_option()
            .unwrap();
        assert_eq!(stop_leg_source(policy), TriggerPriceSource::IndexPrice);

        let mut with_order_type = base;
        with_order_type.attached_risk = Some(AttachedRisk {
            trailing_stop: Some(TrailingStop {
                distance: Some(TrailingDistance::Bps(25)),
                activation_price: None,
                limit_price: None,
                trigger_price_source: None,
                order_type: Some(CreateOrderType::Limit),
                max_slippage: None,
                state: None,
            }),
            ..Default::default()
        });
        let err = client
            .orders
            .encode_create_params(&with_order_type)
            .unwrap_err();
        assert!(err.to_string().contains("takes no order_type"));
    }

    #[allow(deprecated)]
    fn buy_back_trailing(activation: Option<i64>, limit: Option<i64>) -> AttachedRisk {
        use crate::models::{TrailingDistance, TrailingStop};
        AttachedRisk {
            trailing_stop: Some(TrailingStop {
                distance: Some(TrailingDistance::Bps(100)),
                activation_price: activation
                    .map(|ticks| Price::from_ticks(ticks, Some("BTC-USDT".into())).unwrap()),
                limit_price: limit
                    .map(|ticks| Price::from_ticks(ticks, Some("BTC-USDT".into())).unwrap()),
                trigger_price_source: None,
                order_type: None,
                max_slippage: None,
                state: None,
            }),
            ..Default::default()
        }
    }

    fn trailing_limit_ticks(risk: &RiskPolicy) -> i64 {
        match risk.stop_leg.as_ref() {
            Some(risk_policy::StopLeg::TrailingStop(trailing)) => trailing.limit_price_ticks,
            other => panic!("expected a trailing-stop leg, got {other:?}"),
        }
    }

    fn sell_order(risk: AttachedRisk) -> CreateOrderParams {
        let mut params = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        params.side = CreateSide::Sell;
        params.attached_risk = Some(risk);
        params
    }

    /// The code, field path and rule ID of a refusal the SDK raises.
    fn refusal(err: &Error) -> (&str, &str, &str) {
        let code = err.auth_error_code().unwrap_or_default();
        match err.violations() {
            [violation] => (code, &violation.field_path, &violation.rule_id),
            other => panic!("{err:?}: expected one violation, got {other:?}"),
        }
    }

    const ATTACHED_TRAILING_LIMIT: &str = "order.attached_risk.trailing_stop.limit_price_ticks";

    #[test]
    fn attached_trailing_stop_on_a_sell_order_sends_its_buy_back_limit_price() {
        let client = client();
        let params = sell_order(buy_back_trailing(
            Some(49_000_000_000_000),
            Some(51_000_000_000_000),
        ));
        let wire = client.orders.encode_create_params(&params).unwrap();
        let risk = wire
            .order
            .as_option()
            .unwrap()
            .attached_risk
            .as_option()
            .unwrap();
        assert_eq!(trailing_limit_ticks(risk), 51_000_000_000_000);

        // A limit equal to the activation price is the boundary that passes.
        let params = sell_order(buy_back_trailing(
            Some(51_000_000_000_000),
            Some(51_000_000_000_000),
        ));
        assert!(client.orders.encode_create_params(&params).is_ok());

        // Batch create items share the create path.
        let items = [sell_order(buy_back_trailing(None, None))];
        let err = client
            .orders
            .order_intent_from_params(&items[0])
            .unwrap_err();
        assert!(err.to_string().contains("requires limit_price"), "{err}");
        assert_eq!(
            refusal(&err),
            (
                "ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT",
                ATTACHED_TRAILING_LIMIT,
                "buy_required"
            )
        );
    }

    #[test]
    fn attached_trailing_stop_buy_back_limit_follows_the_parent_side() {
        let client = client();

        let err = client
            .orders
            .encode_create_params(&sell_order(buy_back_trailing(None, None)))
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("attached trailing_stop of a sell order requires limit_price"),
            "{err}"
        );
        // The server's code, field path and rule ID for the same mistake.
        assert_eq!(
            refusal(&err),
            (
                "ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT",
                ATTACHED_TRAILING_LIMIT,
                "buy_required"
            )
        );
        assert!(!err.is_retryable() && !err.mutation_outcome_unknown());

        let mut buy = sell_order(buy_back_trailing(None, Some(51_000_000_000_000)));
        buy.side = CreateSide::Buy;
        let err = client.orders.encode_create_params(&buy).unwrap_err();
        assert!(
            err.to_string()
                .contains("limit_price is only valid when the parent order sells"),
            "{err}"
        );
        // The order check's code: a trailing stop that sells takes no maximum.
        assert_eq!(
            refusal(&err),
            (
                "ERROR_CODE_TRAILING_LIMIT_PRICE_BUY_ONLY",
                ATTACHED_TRAILING_LIMIT,
                "sell_unset"
            )
        );

        let mut buy = sell_order(buy_back_trailing(None, None));
        buy.side = CreateSide::Buy;
        let wire = client.orders.encode_create_params(&buy).unwrap();
        let risk = wire
            .order
            .as_option()
            .unwrap()
            .attached_risk
            .as_option()
            .unwrap();
        assert_eq!(trailing_limit_ticks(risk), 0);
    }

    #[test]
    fn attached_trailing_stop_buy_back_limit_must_be_positive_and_cover_activation() {
        let client = client();

        // A zero maximum is no maximum.
        let err = client
            .orders
            .encode_create_params(&sell_order(buy_back_trailing(None, Some(0))))
            .unwrap_err();
        assert_eq!(
            refusal(&err),
            (
                "ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT",
                ATTACHED_TRAILING_LIMIT,
                "buy_required"
            )
        );

        let err = client
            .orders
            .encode_create_params(&sell_order(buy_back_trailing(
                Some(52_000_000_000_000),
                Some(51_000_000_000_000),
            )))
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("limit_price must be at least its activation_price"),
            "{err}"
        );
        assert_eq!(
            refusal(&err),
            (
                "ERROR_CODE_BAD_PRICE",
                ATTACHED_TRAILING_LIMIT,
                "buy_at_least_activation"
            )
        );
    }

    #[test]
    fn modify_sends_the_attached_trailing_stop_buy_back_limit_without_a_side() {
        let client = client();
        let mut params = modify_params(None, None);
        params.new_attached_risk = Some(buy_back_trailing(None, Some(51_000_000_000_000)));
        let wire = client.orders.encode_modify_params(params).unwrap();
        assert_eq!(
            trailing_limit_ticks(wire.new_attached_risk.as_option().unwrap()),
            51_000_000_000_000
        );

        // The side rule needs the order's side, which the server checks; the
        // price rules hold on every path.
        let mut params = modify_params(None, None);
        params.new_attached_risk = Some(buy_back_trailing(
            Some(52_000_000_000_000),
            Some(51_000_000_000_000),
        ));
        let err = client.orders.encode_modify_params(params).unwrap_err();
        assert!(
            err.to_string()
                .contains("limit_price must be at least its activation_price"),
            "{err}"
        );
        // A modify names its own request field.
        assert_eq!(
            refusal(&err),
            (
                "ERROR_CODE_BAD_PRICE",
                "new_attached_risk.trailing_stop.limit_price_ticks",
                "buy_at_least_activation"
            )
        );
    }

    #[test]
    #[allow(deprecated)]
    fn slippage_bps_boundaries_for_market_and_attached_trailing() {
        let client = client();
        let mut market = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        market.order_type = CreateOrderType::Market;
        market.price = None;
        market.post_only = None;

        // A buy accepts a 100% cap; a sell stops at 9999 bps.
        for (side, accepted, rejected) in [
            (CreateSide::Buy, [1, 10_000], [0, 10_001]),
            (CreateSide::Sell, [1, 9_999], [0, 10_000]),
        ] {
            market.side = side;
            for bps in accepted {
                market.market_max_slippage = Some(MaxSlippage::Bps(bps));
                assert!(
                    client.orders.encode_create_params(&market).is_ok(),
                    "{side:?} market max_slippage_bps={bps} must be accepted"
                );
            }
            for bps in rejected {
                market.market_max_slippage = Some(MaxSlippage::Bps(bps));
                let err = client
                    .orders
                    .encode_create_params(&market)
                    .expect_err("out-of-range cap");
                assert!(
                    matches!(&err, Error::Api { code, violations, .. }
                        if code == "ERROR_CODE_MAX_SLIPPAGE_INVALID"
                            && violations.len() == 1
                            && violations[0].field_path == "order.market_ioc.max_slippage_bps"
                            && violations[0].rule_id == "range"),
                    "{side:?} market max_slippage_bps={bps} must be rejected: {err:?}"
                );
            }
        }

        let mut attached = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        // An attached trailing stop takes at most 9999 bps on either side. A
        // sell order's trailing stop buys back and declares its maximum price.
        for side in [CreateSide::Buy, CreateSide::Sell] {
            attached.side = side;
            let limit_price = (side == CreateSide::Sell)
                .then(|| Price::from_ticks(51_000_000_000, Some("BTC-USDT".into())).unwrap());
            for bps in [1, 9_999] {
                attached.attached_risk = Some(AttachedRisk {
                    trailing_stop: Some(TrailingStop {
                        distance: Some(TrailingDistance::Bps(25)),
                        activation_price: None,
                        limit_price: limit_price.clone(),
                        trigger_price_source: None,
                        order_type: None,
                        max_slippage: Some(MaxSlippage::Bps(bps)),
                        state: None,
                    }),
                    ..Default::default()
                });
                assert!(
                    client.orders.encode_create_params(&attached).is_ok(),
                    "attached max_slippage_bps={bps} must be accepted"
                );
            }
            for bps in [0, 10_000] {
                attached.attached_risk = Some(AttachedRisk {
                    trailing_stop: Some(TrailingStop {
                        distance: Some(TrailingDistance::Bps(25)),
                        activation_price: None,
                        limit_price: limit_price.clone(),
                        trigger_price_source: None,
                        order_type: None,
                        max_slippage: Some(MaxSlippage::Bps(bps)),
                        state: None,
                    }),
                    ..Default::default()
                });
                assert!(
                    client.orders.encode_create_params(&attached).is_err(),
                    "attached max_slippage_bps={bps} must be rejected"
                );
            }
        }
    }

    #[test]
    #[allow(deprecated)]
    fn attached_legs_reject_the_mark_price_source() {
        let client = client();
        let mut params = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        for source in [
            TriggerPriceSourceKind::MarkPrice,
            TriggerPriceSourceKind::IndexPrice,
        ] {
            params.attached_risk = Some(AttachedRisk {
                trailing_stop: Some(TrailingStop {
                    distance: Some(TrailingDistance::Bps(25)),
                    activation_price: None,
                    limit_price: None,
                    trigger_price_source: Some(source),
                    order_type: None,
                    max_slippage: None,
                    state: None,
                }),
                ..Default::default()
            });
            let result = client.orders.encode_create_params(&params);
            if source == TriggerPriceSourceKind::MarkPrice {
                let err = result.unwrap_err();
                assert!(err.to_string().contains("no mark price"), "{err}");
            } else {
                result.unwrap();
            }
        }
    }

    /// An attached trailing stop's refused value carries the code a
    /// standalone trailing stop answers for it, on create and modify alike,
    /// so a pre-checked request and a server refusal read the same.
    #[test]
    fn attached_trailing_stop_refusals_carry_the_standalone_codes() {
        use crate::models::{AttachedRisk, MaxSlippage, TrailingDistance, TrailingStop};

        let client = client();
        let create = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        let stop = |distance, max_slippage| TrailingStop {
            distance,
            max_slippage,
            ..TrailingStop::new(TrailingDistance::Bps(100))
        };
        let cases = [
            (stop(None, None), "ERROR_CODE_TRAILING_DISTANCE_INVALID"),
            (
                stop(Some(TrailingDistance::Ticks(-1)), None),
                "ERROR_CODE_TRAILING_DISTANCE_INVALID",
            ),
            (
                stop(Some(TrailingDistance::Bps(10_001)), None),
                "ERROR_CODE_TRAILING_DISTANCE_INVALID",
            ),
            (
                stop(
                    Some(TrailingDistance::Bps(100)),
                    Some(MaxSlippage::Ticks(0)),
                ),
                "ERROR_CODE_SLIPPAGE_TICKS_INVALID",
            ),
            (
                stop(Some(TrailingDistance::Bps(100)), Some(MaxSlippage::Bps(0))),
                "ERROR_CODE_SLIPPAGE_BPS_INVALID",
            ),
            (
                stop(
                    Some(TrailingDistance::Bps(100)),
                    Some(MaxSlippage::Bps(10_000)),
                ),
                "ERROR_CODE_MAX_SLIPPAGE_INVALID",
            ),
            (
                stop(
                    Some(TrailingDistance::Bps(100)),
                    Some(MaxSlippage::Bps(10_001)),
                ),
                "ERROR_CODE_MAX_SLIPPAGE_INVALID",
            ),
        ];
        for (trailing, want) in cases {
            let risk = AttachedRisk {
                trailing_stop: Some(trailing.clone()),
                ..Default::default()
            };
            let mut params = create.clone();
            params.attached_risk = Some(risk.clone());
            let mut modify = modify_params(None, None);
            modify.new_attached_risk = Some(risk);
            // On an order each names its field, as the order check does, but
            // a cap of 10000, the trading engine's; a modify's names none.
            let cell = trailing.max_slippage == Some(MaxSlippage::Bps(10_000));
            for (err, named) in [
                (
                    client.orders.encode_create_params(&params).unwrap_err(),
                    !cell,
                ),
                (
                    client.orders.encode_modify_params(modify).unwrap_err(),
                    false,
                ),
            ] {
                assert!(
                    matches!(&err, Error::Api { code, violations, .. }
                        if code == want
                            && violations.len() == usize::from(named)
                            && violations.iter().all(|v| v
                                .field_path
                                .starts_with("order.attached_risk.trailing_stop."))),
                    "{trailing:?}: {err:?}"
                );
            }
        }
        // The contract reads an activation price of 0 as none; this SDK
        // refuses an explicit zero itself, since only None means absent. It
        // is no server refusal, so it carries no server code.
        let mut zero = create.clone();
        zero.attached_risk = Some(AttachedRisk {
            trailing_stop: Some(
                TrailingStop::new(TrailingDistance::Bps(100))
                    .with_activation_price(Price::from_ticks(0, Some("BTC-USDT".into())).unwrap()),
            ),
            ..Default::default()
        });
        let err = client.orders.encode_create_params(&zero).unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{err:?}");
        assert!(err.to_string().contains("leave it None"), "{err}");
        // The edges stay accepted.
        let mut params = create.clone();
        params.attached_risk = Some(AttachedRisk {
            trailing_stop: Some(stop(
                Some(TrailingDistance::Bps(10_000)),
                Some(MaxSlippage::Bps(9_999)),
            )),
            ..Default::default()
        });
        client.orders.encode_create_params(&params).unwrap();
    }

    #[test]
    #[allow(deprecated)]
    fn attached_trailing_distance_bps_boundaries() {
        let client = client();
        let mut params = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        for bps in [1, 10_000] {
            params.attached_risk = Some(AttachedRisk {
                trailing_stop: Some(TrailingStop {
                    distance: Some(TrailingDistance::Bps(bps)),
                    activation_price: None,
                    limit_price: None,
                    trigger_price_source: None,
                    order_type: None,
                    max_slippage: None,
                    state: None,
                }),
                ..Default::default()
            });
            assert!(
                client.orders.encode_create_params(&params).is_ok(),
                "attached trailing_distance_bps={bps} must be accepted"
            );
        }
        for bps in [0, 10_001] {
            params.attached_risk = Some(AttachedRisk {
                trailing_stop: Some(TrailingStop {
                    distance: Some(TrailingDistance::Bps(bps)),
                    activation_price: None,
                    limit_price: None,
                    trigger_price_source: None,
                    order_type: None,
                    max_slippage: None,
                    state: None,
                }),
                ..Default::default()
            });
            assert!(
                client.orders.encode_create_params(&params).is_err(),
                "attached trailing_distance_bps={bps} must be rejected"
            );
        }
    }

    #[tokio::test]
    async fn batch_create_sends_a_repeated_client_order_id_for_the_api_to_answer() {
        let client = client();
        client
            .catalogs
            .hydrate_zipper_config_json(json!({
                "assets": [{
                    "asset": "USDT",
                    "ledger_id": 99,
                    "quantity_scale": 6
                }]
            }))
            .expect("hydrate zipper");
        let item = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        // The API rejects the repeat alone, with
        // ERROR_CODE_CONFLICT_DUPLICATE_CLIENT_ORDER_ID: the batch reaches
        // the send, here refused for the client's missing credentials.
        let err = client
            .orders
            .batch_create(
                vec![item.clone(), item],
                SubAccountScope::Default,
                Some("batch-dup".into()),
            )
            .await
            .expect_err("missing credentials should be reached for a repeated id");
        assert!(matches!(err, Error::Auth { .. }), "unexpected error: {err}");

        let mut empty = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        empty.client_order_id = None;
        let err = client
            .orders
            .batch_create(
                vec![empty.clone(), empty.clone()],
                SubAccountScope::Default,
                Some("batch-empty".into()),
            )
            .await
            .expect_err("missing credentials should be reached for omitted ids");
        assert!(matches!(err, Error::Auth { .. }), "unexpected error: {err}");
        // A blank one is refused before sending, at its item.
        let mut blank = empty.clone();
        blank.client_order_id = Some(" ".into());
        let err = client
            .orders
            .batch_create(
                vec![empty, blank],
                SubAccountScope::Default,
                Some("batch-empty".into()),
            )
            .await
            .expect_err("a blank id is refused");
        assert!(
            matches!(&err, Error::Validation(m) if m.contains("must not be blank")),
            "unexpected error: {err}"
        );
    }

    #[test]
    #[allow(deprecated)]
    fn oco_requires_take_profit_and_exactly_one_stop_leg() {
        let client = client();
        let base = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        let tp = RiskLeg {
            trigger_price: Some(Price::from_ticks(51_000_000_000, None).unwrap()),
            trigger_price_source: None,
            order_type: Some(CreateOrderType::Market),
            limit_price: None,
            state: None,
        };
        let sl = RiskLeg {
            trigger_price: Some(Price::from_ticks(49_000_000_000, None).unwrap()),
            trigger_price_source: None,
            order_type: Some(CreateOrderType::Market),
            limit_price: None,
            state: None,
        };
        let trailing = TrailingStop {
            distance: Some(TrailingDistance::Bps(25)),
            activation_price: None,
            limit_price: None,
            trigger_price_source: None,
            order_type: None,
            max_slippage: None,
            state: None,
        };

        for risk in [
            AttachedRisk {
                take_profit: Some(tp.clone()),
                oco: true,
                ..Default::default()
            },
            AttachedRisk {
                stop_loss: Some(sl.clone()),
                oco: true,
                ..Default::default()
            },
            AttachedRisk {
                trailing_stop: Some(trailing.clone()),
                oco: true,
                ..Default::default()
            },
        ] {
            let mut params = base.clone();
            params.attached_risk = Some(risk);
            let err = client.orders.encode_create_params(&params).unwrap_err();
            assert!(err.to_string().contains("oco=true"), "{err}");
        }

        for risk in [
            AttachedRisk {
                take_profit: Some(tp.clone()),
                stop_loss: Some(sl),
                oco: true,
                ..Default::default()
            },
            AttachedRisk {
                take_profit: Some(tp),
                trailing_stop: Some(trailing),
                oco: true,
                ..Default::default()
            },
        ] {
            let mut params = base.clone();
            params.attached_risk = Some(risk);
            let wire = client.orders.encode_create_params(&params).unwrap();
            assert!(
                wire.order
                    .as_option()
                    .unwrap()
                    .attached_risk
                    .as_option()
                    .unwrap()
                    .oco
            );
        }
    }

    #[test]
    fn preview_encodes_full_order_intent() {
        let client = client();
        let create = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        let preview = PreviewOrderParams {
            symbol: create.symbol.clone(),
            symbol_id: None,
            side: create.side,
            order_type: create.order_type,
            quantity: create.quantity.clone(),
            display_quantity: None,
            max_quote_debit_scaled: None,
            quote_proceeds_scaled: None,
            price: create.price.clone(),
            peg: None,
            time_in_force: create.time_in_force,
            client_order_id: Some("preview-cid".into()),
            subaccount_id: SubAccountScope::Id(9),
            post_only: create.post_only,
            market_client_ref_price: None,
            fee_asset: Some(FeeAsset::Quote),
            self_trade_prevention: Some(OrderSelfTradePrevention::ExpireTaker),
            market_max_slippage: None,
            attached_risk: None,
            expire_at: None,
        };
        let wire = client.orders.encode_preview_params(&preview).unwrap();
        assert_eq!(wire.subaccount_id, Some(9));
        let intent = wire.order.as_option().expect("preview order intent");
        assert_eq!(intent.symbol_id, 7);
        assert_eq!(intent.side.as_known(), Some(Side::Buy));
        assert_eq!(intent.client_order_id, "preview-cid");
        assert!(matches!(
            intent.sizing,
            Some(order_intent::Sizing::BaseQtyScaled(10_000_000))
        ));
        assert!(matches!(
            intent.execution,
            Some(order_intent::Execution::LimitGtc(_))
        ));
        assert_eq!(
            intent.self_trade_prevention_mode.as_known(),
            Some(SelfTradePreventionMode::ExpireTaker)
        );
    }

    #[test]
    fn create_allows_omitted_client_order_id_and_encodes_market_maker_controls() {
        let client = client();
        let mut params = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        params.client_order_id = None;
        let omitted = client.orders.encode_create_params(&params).unwrap();
        assert!(
            omitted
                .order
                .as_option()
                .unwrap()
                .client_order_id
                .is_empty()
        );

        // A blank one is refused, never sent as none.
        for blank in ["", " "] {
            params.client_order_id = Some(blank.into());
            let err = client.orders.encode_create_params(&params).unwrap_err();
            assert!(matches!(&err, Error::Validation(m) if m.contains("must not be blank")));
        }

        params.client_order_id = Some("mm-create-1".into());
        params.order_type = CreateOrderType::Market;
        params.price = None;
        params.post_only = None;
        params.fee_asset = Some(FeeAsset::Base);
        params.self_trade_prevention = Some(OrderSelfTradePrevention::ExpireBoth);
        params.market_max_slippage = Some(MaxSlippage::Bps(25));
        let wire = client.orders.encode_create_params(&params).unwrap();
        let intent = wire.order.as_option().unwrap();
        assert_eq!(intent.fee_asset.as_known(), Some(ProtoFeeAsset::Base));
        assert_eq!(
            intent.self_trade_prevention_mode.as_known(),
            Some(SelfTradePreventionMode::ExpireBoth)
        );
        // A sell pays its fee in quote: base is refused with the server's
        // code, field and rule.
        let mut sell = params.clone();
        sell.side = CreateSide::Sell;
        match client.orders.encode_create_params(&sell) {
            Err(Error::Api {
                code, violations, ..
            }) => {
                assert_eq!(code, "ERROR_CODE_FEE_ASSET_NOT_ALLOWED");
                assert_eq!(violations.len(), 1);
                assert_eq!(violations[0].field_path, "order.fee_asset");
                assert_eq!(violations[0].rule_id, "sell_quote_only");
            }
            other => panic!("expected FEE_ASSET_NOT_ALLOWED, got {other:?}"),
        }
        let Some(order_intent::Execution::MarketIoc(market)) = intent.execution.as_ref() else {
            panic!("expected market execution");
        };
        assert!(matches!(
            market.max_slippage,
            Some(market_ioc::MaxSlippage::MaxSlippageBps(25))
        ));

        params.price = Some(Price::from_ticks(1, None).unwrap());
        let err = client.orders.encode_create_params(&params).unwrap_err();
        assert!(
            err.to_string().contains("price is not valid for market"),
            "unexpected error: {err}"
        );

        params.price = None;
        params.market_max_slippage = Some(MaxSlippage::Ticks(0));
        assert!(client.orders.encode_create_params(&params).is_err());

        // 5 quote units at Q9 exceeds the i32 range the field used to have.
        params.market_max_slippage = Some(MaxSlippage::Ticks(5_000_000_000));
        let wire = client.orders.encode_create_params(&params).unwrap();
        let intent = wire.order.as_option().unwrap();
        let Some(order_intent::Execution::MarketIoc(market)) = intent.execution.as_ref() else {
            panic!("expected market execution");
        };
        assert_eq!(
            market.max_slippage,
            Some(market_ioc::MaxSlippage::MaxSlippageTicks(5_000_000_000))
        );

        params.market_max_slippage = Some(MaxSlippage::Bps(25));
        params.order_type = CreateOrderType::Limit;
        params.price = Some(Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap());
        let err = client.orders.encode_create_params(&params).unwrap_err();
        assert!(
            err.to_string()
                .contains("market_max_slippage is only valid for market orders"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn create_encodes_quote_budget_sizing_and_rejects_ambiguous_sizing() {
        let client = client();
        let mut params = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );
        params.quantity = None;
        // A quote budget goes on a BUY IOC only (`order_intent.max_quote_debit_eligibility`).
        params.time_in_force = Some(CreateTimeInForce::Ioc);
        params.post_only = None;
        params.max_quote_debit_scaled = Some(
            Quantity::from_quote_scaled(5_000_000, 6, Some("BTC-USDT".into()), Some(7)).unwrap(),
        );
        let wire = client.orders.encode_create_params(&params).unwrap();
        let intent = wire.order.as_option().unwrap();
        assert!(matches!(
            intent.sizing,
            Some(order_intent::Sizing::MaxQuoteDebitScaled(5_000_000))
        ));

        params.quantity = Some(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
        );
        assert!(client.orders.encode_create_params(&params).is_err());

        params.quantity = None;
        params.max_quote_debit_scaled =
            Some(Quantity::from_quote_scaled(5_000_000, 8, None, None).unwrap());
        let err = client.orders.encode_create_params(&params).unwrap_err();
        assert!(err.to_string().contains("scale mismatch"));
    }

    /// The contract's `order_intent.max_quote_debit_eligibility` rule:
    /// "max_quote_debit_scaled is valid only for BUY market IOC or BUY limit
    /// IOC orders". Any other side or time in force is refused before sending.
    #[test]
    fn quote_budget_sizing_encodes_on_buy_ioc_only() {
        let client = client();
        let mut market =
            CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Market);
        market.max_quote_debit_scaled = quote_amount(100_000_000);
        market.market_max_slippage = Some(MaxSlippage::Bps(50));
        let intent = client.orders.order_intent_from_params(&market).unwrap();
        assert_eq!(
            intent.sizing,
            Some(order_intent::Sizing::MaxQuoteDebitScaled(100_000_000))
        );

        let mut limit_ioc = market.clone();
        limit_ioc.order_type = CreateOrderType::Limit;
        limit_ioc.time_in_force = Some(CreateTimeInForce::Ioc);
        limit_ioc.market_max_slippage = None;
        limit_ioc.price = Some(btc_price(60_000_000_000_000));
        let intent = client.orders.order_intent_from_params(&limit_ioc).unwrap();
        assert!(matches!(
            intent.sizing,
            Some(order_intent::Sizing::MaxQuoteDebitScaled(100_000_000))
        ));
        assert!(matches!(
            intent.execution,
            Some(order_intent::Execution::LimitIoc(_))
        ));

        let eligibility =
            "max_quote_debit_scaled is valid only for BUY market IOC or BUY limit IOC";
        let mut sell_market = market.clone();
        sell_market.side = CreateSide::Sell;
        let debit = "order.max_quote_debit_scaled";
        assert_rule_refused(&client, &sell_market, eligibility, debit, "buy_only");
        let mut sell_limit = limit_ioc.clone();
        sell_limit.side = CreateSide::Sell;
        for tif in [
            None,
            Some(CreateTimeInForce::Gtc),
            Some(CreateTimeInForce::Ioc),
        ] {
            sell_limit.time_in_force = tif;
            assert_rule_refused(&client, &sell_limit, eligibility, debit, "buy_only");
        }
        for tif in [
            None,
            Some(CreateTimeInForce::Gtc),
            Some(CreateTimeInForce::Fok),
            Some(CreateTimeInForce::Gtd),
        ] {
            let mut resting = limit_ioc.clone();
            resting.time_in_force = tif;
            // Only the size's mistake: a GTD order with its expiry.
            if tif == Some(CreateTimeInForce::Gtd) {
                resting.expire_at = Some(SystemTime::now() + Duration::from_secs(3600));
            }
            assert_rule_refused(&client, &resting, eligibility, debit, "ioc_only");
        }

        // Preview builds the same intent.
        let mut preview =
            PreviewOrderParams::new("BTC-USDT", CreateSide::Sell, CreateOrderType::Market);
        preview.max_quote_debit_scaled = quote_amount(100_000_000);
        let err = client.orders.encode_preview_params(&preview).unwrap_err();
        assert!(err.to_string().contains(eligibility), "{err}");
    }

    fn btc_qty(scaled: i64) -> Quantity {
        Quantity::from_scaled(
            scaled,
            Some(8),
            crate::QuantityDomain::OrderBase,
            Some("BTC-USDT".into()),
            Some(7),
        )
        .unwrap()
    }

    fn btc_price(ticks: i64) -> Price {
        Price::from_ticks(ticks, Some("BTC-USDT".into())).unwrap()
    }

    /// `params` refused for a mistake only a validation rule names:
    /// `ERROR_CODE_VALIDATION_ERROR` with create's violation `path` / `rule`.
    fn assert_rule_refused(
        client: &crate::Client,
        params: &CreateOrderParams,
        want: &str,
        path: &str,
        rule: &str,
    ) {
        let err = client.orders.encode_create_params(params).unwrap_err();
        assert!(
            matches!(&err, Error::Api { code, message, violations, answer: None, .. }
                if code == "ERROR_CODE_VALIDATION_ERROR"
                    && message.contains(want)
                    && violations.len() == 1
                    && violations[0].field_path == path
                    && violations[0].rule_id == rule),
            "want {want:?} at {path} ({rule}), got {err:?}"
        );
    }

    fn assert_refused(client: &crate::Client, params: &CreateOrderParams, want: &str) {
        let err = client.orders.encode_create_params(params).unwrap_err();
        assert!(
            matches!(&err, Error::Validation(message) if message.contains(want)),
            "want {want:?}, got {err:?}"
        );
    }

    /// A zero size that also names another market's scale is refused for the
    /// mismatch, uncoded, as before: only the size's own refusal is coded.
    #[test]
    fn a_zero_size_with_a_scale_mismatch_keeps_the_mismatch_refusal() {
        let client = client();
        let mut params = create_params(
            Quantity::from_scaled(
                0,
                Some(6),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            btc_price(50_000_000_000),
        );
        assert_refused(&client, &params, "quantity scale mismatch");
        params.quantity = Some(btc_qty(0));
        assert_coded(
            &client,
            &params,
            "ERROR_CODE_BAD_QTY",
            "qty must be positive",
        );
    }

    /// The refusal of `params` carries the contract's `code` for the
    /// mistake, a definite refusal, and a message containing `want`.
    fn assert_coded(client: &crate::Client, params: &CreateOrderParams, code: &str, want: &str) {
        let err = client.orders.encode_create_params(params).unwrap_err();
        assert!(
            matches!(&err, Error::Api { code: got, message, answer: None, .. }
                if got == code && message.contains(want)),
            "want {code} {want:?}, got {err:?}"
        );
        assert!(!err.is_retryable() && !err.mutation_outcome_unknown());
    }

    fn market_with_ref_price(ref_price: Option<Price>) -> CreateOrderParams {
        let mut params =
            CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Market);
        params.quantity = Some(btc_qty(10_000_000));
        params.market_client_ref_price = ref_price;
        params
    }

    fn preview_with_ref_price(ref_price: Option<Price>) -> PreviewOrderParams {
        let mut params =
            PreviewOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Market);
        params.quantity = Some(btc_qty(10_000_000));
        params.market_client_ref_price = ref_price;
        params
    }

    fn sent_ref_price_ticks(intent: &OrderIntent) -> Option<i64> {
        match &intent.execution {
            Some(order_intent::Execution::MarketIoc(market)) => market.client_ref_price_ticks,
            other => panic!("expected a market IOC execution, got {other:?}"),
        }
    }

    /// The order check's refusal: `ERROR_CODE_BAD_PRICE` with the violation
    /// of the market execution's `client_ref_price_ticks` (rule `positive`;
    /// a batch item's under `items[i].`); a definite refusal that is not
    /// retryable.
    fn assert_ref_price_refused(err: &Error) {
        assert_ref_price_refused_as(err, "market_client_ref_price must be positive");
    }

    /// [`assert_ref_price_refused`], with the message `message`: a batch
    /// item's names the item first.
    fn assert_ref_price_refused_as(err: &Error, message: &str) {
        assert!(
            matches!(
                err,
                Error::Api { code, violations, answer: None, .. }
                    if code == "ERROR_CODE_BAD_PRICE"
                        && violations.len() == 1
                        && violations[0].rule_id == "positive"
                        && violations[0]
                            .field_path
                            .ends_with("market_ioc.client_ref_price_ticks")
            ),
            "{err:?}"
        );
        assert_eq!(err.to_string(), message);
        assert!(!err.is_retryable(), "{err:?}");
        assert!(!err.mutation_outcome_unknown(), "{err:?}");
    }

    /// The wire's `client_ref_price_ticks` has no presence, so a 0 is dropped
    /// and the order would be priced as if no reference was sent. An
    /// explicit zero is refused before sending; `None` stays omitted.
    #[test]
    fn explicit_zero_market_client_ref_price_is_refused_on_create_and_preview() {
        let client = client();

        let symbol = Some("BTC-USDT".to_owned());
        let zeros = [
            btc_price(0),
            Price::from_decimal_str("0", symbol.clone()).unwrap(),
            Price::from_decimal_str("0.00", symbol.clone()).unwrap(),
            Price::from_decimal(rust_decimal::Decimal::ZERO, symbol.clone()).unwrap(),
        ];
        for zero in zeros {
            let create = market_with_ref_price(Some(zero.clone()));
            assert_ref_price_refused(&client.orders.encode_create_params(&create).unwrap_err());
            let preview = preview_with_ref_price(Some(zero));
            assert_ref_price_refused(&client.orders.encode_preview_params(&preview).unwrap_err());
        }
        // A `Price` holds no negative value, and its decimal text has no "-0":
        // building one is refused before any order is encoded.
        assert!(Price::from_ticks(-1, symbol.clone()).is_err());
        assert!(Price::from_decimal_str("-1", symbol.clone()).is_err());
        assert!(Price::from_decimal_str("-0", symbol.clone()).is_err());
        assert!(Price::from_decimal(-rust_decimal::Decimal::ZERO, symbol).is_err());

        let omitted = client
            .orders
            .order_intent_from_params(&market_with_ref_price(None))
            .unwrap();
        assert_eq!(sent_ref_price_ticks(&omitted), None);
        let preview = client
            .orders
            .encode_preview_params(&preview_with_ref_price(None))
            .unwrap();
        assert_eq!(
            sent_ref_price_ticks(preview.order.as_option().unwrap()),
            None
        );

        let one = btc_price(1);
        let sent = client
            .orders
            .order_intent_from_params(&market_with_ref_price(Some(one.clone())))
            .unwrap();
        assert_eq!(sent_ref_price_ticks(&sent), Some(1));
        let preview = client
            .orders
            .encode_preview_params(&preview_with_ref_price(Some(one)))
            .unwrap();
        assert_eq!(
            sent_ref_price_ticks(preview.order.as_option().unwrap()),
            Some(1)
        );
    }

    /// A batch item with an explicit zero reference price refuses the whole
    /// batch before sending; with it omitted the batch reaches the transport.
    #[tokio::test]
    async fn batch_create_refuses_an_explicit_zero_market_client_ref_price_before_sending() {
        let client = client();
        client
            .catalogs
            .hydrate_zipper_config_json(json!({
                "assets": [{
                    "asset": "USDT",
                    "ledger_id": 99,
                    "quantity_scale": 6
                }]
            }))
            .expect("hydrate zipper");
        let items = vec![
            market_with_ref_price(Some(btc_price(50_000_000_000))),
            market_with_ref_price(Some(btc_price(0))),
        ];
        let err = client
            .orders
            .batch_create(items, SubAccountScope::Default, Some("batch-ref".into()))
            .await
            .expect_err("an explicit zero reference price must fail before transport");
        // It names its field, under the item (`items[1].market_ioc.…`), so
        // its message keeps no item prefix.
        assert_ref_price_refused_as(&err, "market_client_ref_price must be positive");
        let Error::Api { violations, .. } = &err else {
            unreachable!()
        };
        assert_eq!(
            violations[0].field_path,
            "items[1].market_ioc.client_ref_price_ticks"
        );

        let items = vec![
            market_with_ref_price(Some(btc_price(50_000_000_000))),
            market_with_ref_price(None),
        ];
        let err = client
            .orders
            .batch_create(items, SubAccountScope::Default, Some("batch-ref".into()))
            .await
            .expect_err("missing credentials are reached when the reference is omitted");
        assert!(matches!(err, Error::Auth { .. }), "unexpected error: {err}");
    }

    /// An iceberg display goes on a limit GTC or GTD order, at the pair's
    /// base scale, in single creates, previews and batch items alike. Market,
    /// IOC and FOK orders have no display; a display that is not positive is
    /// refused. Display below qty, step and the 100-part rule are the API's.
    #[test]
    fn iceberg_display_encodes_on_gtc_and_gtd_only() {
        let client = client();
        let mut params = create_params(btc_qty(100_000_000), btc_price(61_000_000_000_000));
        params.post_only = None;
        params.display_quantity = Some(btc_qty(10_000_000));
        let wire = client.orders.encode_create_params(&params).unwrap();
        let Some(order_intent::Execution::LimitGtc(limit)) =
            wire.order.as_option().unwrap().execution.as_ref()
        else {
            panic!("expected limit GTC");
        };
        assert_eq!(limit.display_qty_scaled, 10_000_000);

        let decimal = Quantity::from_decimal_str("0.1", 8, Some("BTC-USDT".into()), Some(7));
        params.display_quantity = Some(decimal.unwrap());
        assert_eq!(client.orders.encode_create_params(&params).unwrap(), wire);

        // Not checked locally: a display at the order's quantity.
        params.display_quantity = Some(btc_qty(100_000_000));
        client.orders.encode_create_params(&params).unwrap();

        params.time_in_force = Some(CreateTimeInForce::Gtd);
        params.expire_at = Some(SystemTime::now() + Duration::from_secs(3600));
        params.display_quantity = Some(btc_qty(20_000_000));
        let intent = client.orders.order_intent_from_params(&params).unwrap();
        let Some(order_intent::Execution::LimitGtd(limit)) = intent.execution.as_ref() else {
            panic!("expected limit GTD");
        };
        assert_eq!(limit.display_qty_scaled, 20_000_000);
        params.expire_at = None;

        // Plain orders send zero.
        params.time_in_force = None;
        params.display_quantity = None;
        let intent = client.orders.order_intent_from_params(&params).unwrap();
        let Some(order_intent::Execution::LimitGtc(limit)) = intent.execution.as_ref() else {
            panic!("expected limit GTC");
        };
        assert_eq!(limit.display_qty_scaled, 0);

        for tif in [CreateTimeInForce::Ioc, CreateTimeInForce::Fok] {
            let mut p = params.clone();
            p.time_in_force = Some(tif);
            p.display_quantity = Some(btc_qty(10_000_000));
            assert_coded(
                &client,
                &p,
                "ERROR_CODE_ICEBERG_NOT_ALLOWED",
                "display_quantity is valid only for limit GTC",
            );
        }
        let mut market = params.clone();
        market.order_type = CreateOrderType::Market;
        market.price = None;
        market.display_quantity = Some(btc_qty(10_000_000));
        assert_coded(
            &client,
            &market,
            "ERROR_CODE_ICEBERG_NOT_ALLOWED",
            "display_quantity is valid only for limit GTC",
        );

        let mut zero = params.clone();
        zero.display_quantity = Some(btc_qty(0));
        assert_refused(&client, &zero, "display_quantity must be positive");

        // Another pair's scale is refused, as for the quantity.
        let mut other = params.clone();
        other.display_quantity =
            Some(Quantity::from_decimal_str("0.1", 6, Some("BTC-USDT".into()), Some(7)).unwrap());
        assert!(client.orders.encode_create_params(&other).is_err());

        // Preview takes the same display.
        let mut preview =
            PreviewOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
        preview.quantity = Some(btc_qty(100_000_000));
        preview.price = Some(btc_price(61_000_000_000_000));
        preview.display_quantity = Some(btc_qty(10_000_000));
        let wire = client.orders.encode_preview_params(&preview).unwrap();
        let Some(order_intent::Execution::LimitGtc(limit)) =
            wire.order.as_option().unwrap().execution.as_ref()
        else {
            panic!("expected limit GTC");
        };
        assert_eq!(limit.display_qty_scaled, 10_000_000);
    }

    /// A static peg rides on a limit order with base quantity; its offset is
    /// a count of the pair's price increments, sent as given in
    /// `offset_increments`. A market order, quote sizing and attached risk
    /// cannot carry one.
    #[test]
    fn static_peg_encodes_on_base_sized_limit_orders() {
        use crate::models::{OrderPeg, RiskLeg};
        use crate::proto::orders::v1::PegReference as WirePeg;

        let client = client();
        let mut params = create_params(btc_qty(1_000), btc_price(110_000_000_000));
        params.peg = Some(OrderPeg::new(PegReference::BestBid, 0));
        let wire = client.orders.encode_create_params(&params).unwrap();
        let intent = wire.order.as_option().unwrap();
        let peg = intent.peg.as_option().expect("peg");
        assert_eq!(peg.reference, WirePeg::BEST_BID);
        assert_eq!(peg.offset_increments, 0);
        assert!(matches!(
            intent.execution,
            Some(order_intent::Execution::LimitGtc(_))
        ));

        // Every limit time in force takes a peg; the offset is signed.
        for tif in [CreateTimeInForce::Ioc, CreateTimeInForce::Fok] {
            let mut p = params.clone();
            p.post_only = None;
            p.time_in_force = Some(tif);
            p.peg = Some(OrderPeg::new(PegReference::BestAsk, -2));
            assert_eq!(p.peg.unwrap().offset_increments, -2);
            let intent = client.orders.order_intent_from_params(&p).unwrap();
            let peg = intent.peg.as_option().expect("peg");
            assert_eq!(peg.reference, WirePeg::BEST_ASK);
            assert_eq!(peg.offset_increments, -2);
        }

        // Without a peg nothing is sent.
        params.peg = None;
        let intent = client.orders.order_intent_from_params(&params).unwrap();
        assert!(!intent.peg.is_set());
        params.peg = Some(OrderPeg::new(PegReference::BestBid, 3));

        // A pegged limit order still needs its cap or floor.
        let mut no_price = params.clone();
        no_price.price = None;
        assert_coded(
            &client,
            &no_price,
            "ERROR_CODE_BAD_PRICE",
            "price is required for limit orders",
        );

        let mut market = params.clone();
        market.order_type = CreateOrderType::Market;
        market.price = None;
        market.post_only = None;
        assert_coded(
            &client,
            &market,
            "ERROR_CODE_INVALID_PEG",
            "peg is valid only for limit orders",
        );

        let mut quote = params.clone();
        quote.post_only = None;
        quote.time_in_force = Some(CreateTimeInForce::Ioc);
        quote.quantity = None;
        quote.max_quote_debit_scaled = Some(
            Quantity::from_quote_scaled(5_000_000, 6, Some("BTC-USDT".into()), Some(7)).unwrap(),
        );
        assert_coded(
            &client,
            &quote,
            "ERROR_CODE_INVALID_PEG",
            "peg needs base quantity sizing",
        );
        quote.max_quote_debit_scaled = None;
        quote.side = CreateSide::Sell;
        quote.quote_proceeds_scaled = quote_amount(5_000_000);
        assert_coded(
            &client,
            &quote,
            "ERROR_CODE_INVALID_PEG",
            "peg needs base quantity sizing",
        );

        let mut risky = params.clone();
        risky.attached_risk = Some(AttachedRisk {
            take_profit: Some(RiskLeg::market(btc_price(120_000_000_000))),
            ..Default::default()
        });
        assert_coded(
            &client,
            &risky,
            "ERROR_CODE_INVALID_PEG",
            "peg cannot be combined with attached_risk",
        );

        // Batch items share the builder.
        let mut preview =
            PreviewOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
        preview.quantity = Some(btc_qty(1_000));
        preview.price = Some(btc_price(110_000_000_000));
        preview.peg = Some(OrderPeg::new(PegReference::BestAsk, 1));
        let wire = client.orders.encode_preview_params(&preview).unwrap();
        let peg = wire.order.as_option().unwrap().peg.as_option().unwrap();
        assert_eq!(
            (peg.reference, peg.offset_increments),
            (WirePeg::BEST_ASK.into(), 1)
        );

        // ConnectRPC JSON names the offset `offsetIncrements`, a signed int64
        // as a decimal string; `offsetTicks` is gone.
        preview.peg = Some(OrderPeg::new(PegReference::BestBid, -2));
        let wire = client.orders.encode_preview_params(&preview).unwrap();
        let json = serde_json::to_value(&wire).unwrap();
        assert_eq!(
            json["order"]["peg"],
            serde_json::json!({"reference": "BEST_BID", "offsetIncrements": "-2"})
        );
    }

    fn quote_amount(scaled: i64) -> Option<Quantity> {
        Some(Quantity::from_quote_scaled(scaled, 6, Some("BTC-USDT".into()), Some(7)).unwrap())
    }

    /// A SELL market or limit IOC can be sized by a quote proceeds target at
    /// the pair's quote scale, as a quote budget is. Exactly one sizing; any
    /// other side or time in force is refused before sending.
    #[test]
    fn quote_proceeds_sizing_encodes_on_sell_ioc_only() {
        let client = client();
        let mut params =
            CreateOrderParams::new("BTC-USDT", CreateSide::Sell, CreateOrderType::Market);
        params.quote_proceeds_scaled = quote_amount(100_000_000);
        params.market_max_slippage = Some(MaxSlippage::Bps(50));
        let intent = client.orders.order_intent_from_params(&params).unwrap();
        assert_eq!(
            intent.sizing,
            Some(order_intent::Sizing::QuoteProceedsScaled(100_000_000))
        );
        let decimal = Quantity::from_quote_decimal_str("100", 6, Some("BTC-USDT".into()), Some(7));
        let mut same = params.clone();
        same.quote_proceeds_scaled = Some(decimal.unwrap());
        assert_eq!(
            client.orders.order_intent_from_params(&same).unwrap(),
            intent
        );

        let mut limit_ioc = params.clone();
        limit_ioc.order_type = CreateOrderType::Limit;
        limit_ioc.time_in_force = Some(CreateTimeInForce::Ioc);
        limit_ioc.market_max_slippage = None;
        limit_ioc.price = Some(btc_price(60_000_000_000_000));
        let intent = client.orders.order_intent_from_params(&limit_ioc).unwrap();
        assert!(matches!(
            intent.sizing,
            Some(order_intent::Sizing::QuoteProceedsScaled(100_000_000))
        ));
        assert!(matches!(
            intent.execution,
            Some(order_intent::Execution::LimitIoc(_))
        ));

        let eligibility =
            "quote_proceeds_scaled is valid only for SELL market IOC or SELL limit IOC";
        let mut buy = params.clone();
        buy.side = CreateSide::Buy;
        let proceeds = "order.quote_proceeds_scaled";
        assert_rule_refused(&client, &buy, eligibility, proceeds, "sell_only");
        for tif in [
            None,
            Some(CreateTimeInForce::Gtc),
            Some(CreateTimeInForce::Fok),
            Some(CreateTimeInForce::Gtd),
        ] {
            let mut resting = limit_ioc.clone();
            resting.time_in_force = tif;
            // Only the size's mistake: a GTD order with its expiry.
            if tif == Some(CreateTimeInForce::Gtd) {
                resting.expire_at = Some(SystemTime::now() + Duration::from_secs(3600));
            }
            assert_rule_refused(&client, &resting, eligibility, proceeds, "ioc_only");
        }

        let sizing = "set exactly one of quantity, max_quote_debit_scaled or quote_proceeds_scaled";
        let mut both = params.clone();
        both.quantity = Some(btc_qty(1_000));
        assert_refused(&client, &both, sizing);
        let mut both = params.clone();
        both.max_quote_debit_scaled = quote_amount(1_000);
        assert_refused(&client, &both, sizing);
        let mut none = params.clone();
        none.quote_proceeds_scaled = None;
        assert_rule_refused(&client, &none, sizing, "order.sizing", "required");

        let mut zero = params.clone();
        zero.quote_proceeds_scaled = quote_amount(0);
        assert_coded(
            &client,
            &zero,
            "ERROR_CODE_BAD_QTY",
            "quote_proceeds_scaled must be positive",
        );

        // The quote scale, not the base scale.
        let mut base_scale = params.clone();
        base_scale.quote_proceeds_scaled =
            Some(Quantity::from_quote_scaled(100, 8, Some("BTC-USDT".into()), Some(7)).unwrap());
        assert!(client.orders.encode_create_params(&base_scale).is_err());

        // A quote proceeds order carries no attached risk: the order
        // check's rule `no_attached_risk`.
        let mut risky = params.clone();
        risky.attached_risk = Some(AttachedRisk {
            stop_loss: Some(RiskLeg::market(btc_price(50_000_000_000_000))),
            ..Default::default()
        });
        match client.orders.encode_create_params(&risky) {
            Err(Error::Api {
                code, violations, ..
            }) => {
                assert_eq!(code, "ERROR_CODE_VALIDATION_ERROR");
                assert_eq!(violations.len(), 1);
                assert_eq!(violations[0].field_path, "order.quote_proceeds_scaled");
                assert_eq!(violations[0].rule_id, "no_attached_risk");
            }
            other => panic!("expected no_attached_risk, got {other:?}"),
        }

        // Preview takes the same sizing.
        let mut preview =
            PreviewOrderParams::new("BTC-USDT", CreateSide::Sell, CreateOrderType::Market);
        preview.quote_proceeds_scaled = quote_amount(100_000_000);
        let wire = client.orders.encode_preview_params(&preview).unwrap();
        assert_eq!(
            wire.order.as_option().unwrap().sizing,
            Some(order_intent::Sizing::QuoteProceedsScaled(100_000_000))
        );
    }

    /// `Decrement` self-trade prevention is sent as DECREMENT, with attached
    /// risk too.
    #[test]
    fn decrement_self_trade_prevention_encodes() {
        let client = client();
        let mut params = create_params(btc_qty(300_000), btc_price(61_000_250_000_000));
        params.self_trade_prevention = Some(OrderSelfTradePrevention::Decrement);
        let intent = client.orders.order_intent_from_params(&params).unwrap();
        assert_eq!(
            intent.self_trade_prevention_mode,
            SelfTradePreventionMode::DECREMENT
        );
        params.attached_risk = Some(AttachedRisk {
            stop_loss: Some(RiskLeg::market(btc_price(50_000_000_000_000))),
            ..Default::default()
        });
        let intent = client.orders.order_intent_from_params(&params).unwrap();
        assert_eq!(
            intent.self_trade_prevention_mode,
            SelfTradePreventionMode::DECREMENT
        );
    }

    // A buy sized by a quote amount may carry attached exits; the server
    // checks the legs against the pair's minimums. Nothing refuses it before
    // sending.
    #[test]
    fn quote_budget_buy_sends_attached_risk() {
        use crate::models::{AttachedRisk, RiskLeg, TrailingDistance, TrailingStop};

        let client = client();
        let price = |ticks| Price::from_ticks(ticks, Some("BTC-USDT".into())).unwrap();
        let mut params =
            CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Market);
        params.max_quote_debit_scaled = Some(
            Quantity::from_quote_scaled(50_000_000, 6, Some("BTC-USDT".into()), Some(7)).unwrap(),
        );
        params.market_max_slippage = Some(MaxSlippage::Bps(200));
        params.attached_risk = Some(AttachedRisk {
            take_profit: Some(RiskLeg::market(price(80_000_000_000_000))),
            stop_loss: Some(RiskLeg::market(price(74_000_000_000_000))),
            trailing_stop: None,
            oco: true,
        });
        let wire = client.orders.encode_create_params(&params).unwrap();
        let intent = wire.order.as_option().unwrap();
        assert!(matches!(
            intent.sizing,
            Some(order_intent::Sizing::MaxQuoteDebitScaled(50_000_000))
        ));
        let risk = intent.attached_risk.as_option().unwrap();
        assert!(risk.oco && risk.take_profit.is_set());
        assert!(matches!(
            risk.stop_leg,
            Some(risk_policy::StopLeg::StopLoss(_))
        ));

        // A quote-sized limit IOC buy with a trailing stop, in a batch.
        params.order_type = CreateOrderType::Limit;
        params.time_in_force = Some(CreateTimeInForce::Ioc);
        params.market_max_slippage = None;
        params.price = Some(price(77_000_000_000_000));
        params.attached_risk = Some(AttachedRisk {
            take_profit: None,
            stop_loss: None,
            trailing_stop: Some(TrailingStop::new(TrailingDistance::Bps(100))),
            oco: false,
        });
        let intent = client.orders.order_intent_from_params(&params).unwrap();
        assert!(matches!(
            intent.attached_risk.as_option().unwrap().stop_leg,
            Some(risk_policy::StopLeg::TrailingStop(_))
        ));
    }

    /// The dead-man-switch range is the contract's: the generated
    /// `timeout_sec` docs state the same bounds, so a contract change that
    /// regenerates them breaks this.
    #[test]
    fn cancel_all_after_limits_match_the_generated_contract_docs() {
        let docs = include_str!("../gen/buffa/orders.v1.rs");
        let disarm =
            "/// - 0 disables the caller's own dead-man switch on this account. Switches\n";
        let arm = format!(
            "/// - {}..{} arms or refreshes the caller's own switch.\n",
            OrdersService::CANCEL_ALL_AFTER_MIN_TIMEOUT_SEC,
            OrdersService::CANCEL_ALL_AFTER_MAX_TIMEOUT_SEC,
        );
        assert!(docs.contains(disarm), "timeout_sec docs changed: {disarm}");
        assert!(docs.contains(&arm), "timeout_sec docs changed: {arm}");
        assert_eq!(
            (
                OrdersService::CANCEL_ALL_AFTER_MIN_TIMEOUT_SEC,
                OrdersService::CANCEL_ALL_AFTER_MAX_TIMEOUT_SEC
            ),
            (10, 120)
        );
    }

    #[test]
    fn batch_size_guard_follows_each_operation_limit() {
        let create = OrdersService::MAX_BATCH_CREATE_ITEMS;
        assert_eq!(create, 20);
        assert_eq!(OrdersService::MAX_BATCH_CANCEL_ITEMS, 50);
        assert_eq!(OrdersService::MAX_BATCH_REPLACE_ITEMS, 50);
        let size = |len: usize| {
            let mut held = HeldRule::default();
            OrdersService::validate_batch_size("batch_create", len, create, "min_items", &mut held)
                .and_then(|()| held.settle(Ok(())))
        };
        assert!(size(1).is_ok());
        assert!(size(20).is_ok());
        // An empty batch is held as the contract's rule on `items`.
        let err = size(0).unwrap_err();
        assert!(err.to_string().contains("at least one"), "{err}");
        assert!(
            matches!(&err, Error::Api { code, violations, .. }
                if code == "ERROR_CODE_VALIDATION_ERROR" && violations[0].rule_id == "min_items"),
            "{err:?}"
        );
        assert!(
            size(21)
                .unwrap_err()
                .to_string()
                .contains("batch_create accepts at most 20 items; received 21")
        );
    }

    #[test]
    fn create_rejects_invalid_client_order_id_before_wire() {
        let client = client();
        let mut params = create_params(
            Quantity::from_scaled(
                10_000_000,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap(),
            Price::from_ticks(50_000_000_000, Some("BTC-USDT".into())).unwrap(),
        );

        params.client_order_id = Some("bad id".into());
        let err = client.orders.encode_create_params(&params).unwrap_err();
        assert!(err.to_string().contains("invalid characters"));

        params.client_order_id = Some("a".repeat(37));
        let err = client.orders.encode_create_params(&params).unwrap_err();
        assert!(err.to_string().contains("1 to 36"));

        params.client_order_id = Some("ok-id_1.2:3/4".into());
        assert!(client.orders.encode_create_params(&params).is_ok());

        let err = OrdersService::coalesce_request_id(Some("bad id".into()), "mod").unwrap_err();
        assert!(err.to_string().contains("invalid characters"));
        let err = OrdersService::coalesce_request_id(Some("r".repeat(65)), "mod").unwrap_err();
        assert!(err.to_string().contains("1 to 64"));
    }

    #[tokio::test]
    async fn singular_order_methods_reject_invalid_client_order_id_before_transport() {
        let client = client();
        let err = client
            .orders
            .cancel_by_client_order_id("bad id!", None, SubAccountScope::Default)
            .await
            .unwrap_err();
        // A cancel names the field under the server's rule on that path; a
        // read names none.
        let coded = |err: &Error, violation: Option<(&str, &str)>| {
            matches!(err, Error::Api { code, violations, answer: None, .. }
                if code == "ERROR_CODE_INVALID_CLIENT_ORDER_ID"
                    && violations
                        .iter()
                        .map(|v| (v.field_path.as_str(), v.rule_id.as_str()))
                        .collect::<Vec<_>>()
                        == violation.into_iter().collect::<Vec<_>>())
                && !err.is_retryable()
                && !err.mutation_outcome_unknown()
        };
        assert!(
            coded(&err, Some(("client_order_id", "string.pattern"))),
            "{err:?}"
        );
        assert!(err.to_string().contains("invalid characters"));

        let err = client
            .orders
            .get(
                OrderKey::ClientOrderId("bad id!".into()),
                SubAccountScope::Default,
            )
            .await
            .unwrap_err();
        assert!(coded(&err, None), "{err:?}");
        assert!(err.to_string().contains("invalid characters"));
    }

    #[test]
    fn cancel_symbol_routing_distinguishes_omitted_and_invalid_inputs() {
        let client = client();
        assert_eq!(client.catalogs.optional_symbol_id(None, None).unwrap(), 0);
        assert_eq!(
            client
                .catalogs
                .optional_symbol_id(Some("BTC-USDT"), None)
                .unwrap(),
            7
        );

        for err in [
            client
                .catalogs
                .optional_symbol_id(Some("UNKNOWN-USDT"), None)
                .unwrap_err(),
            client
                .catalogs
                .optional_symbol_id(None, Some(0))
                .unwrap_err(),
            client
                .catalogs
                .optional_symbol_id(Some("BTC-USDT"), Some(7))
                .unwrap_err(),
        ] {
            assert!(matches!(err, Error::Validation(_)));
        }
    }

    #[tokio::test]
    async fn cancel_rejects_unknown_supplied_symbol_before_transport() {
        let client = client();
        let err = client
            .orders
            .cancel_with(CancelOrderParams {
                key: OrderKey::OrderId(crate::public_id::test_id(
                    crate::public_id::IdKind::Order,
                    9,
                )),
                symbol: Some("UNKNOWN-USDT".into()),
                symbol_id: None,
                subaccount_id: SubAccountScope::Default,
            })
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Api { code, violations, answer: None, .. }
                if code == "ERROR_CODE_UNKNOWN_SYMBOL" && violations.is_empty()),
            "{err:?}"
        );
        assert!(err.to_string().contains("unknown symbol"));
        assert!(!err.is_retryable() && !err.mutation_outcome_unknown());
    }

    #[test]
    fn mutation_request_ids_are_generated_when_omitted_like_go_python_typescript() {
        for prefix in [
            "cancel-all",
            "cancel-after",
            "mod",
            "batch-create",
            "batch-cancel",
            "batch-replace",
        ] {
            let generated = OrdersService::coalesce_request_id(None, prefix).unwrap();
            assert!(
                generated.starts_with(&format!("{prefix}-")),
                "unexpected generated id for {prefix}: {generated}"
            );
            assert_eq!(generated.len(), prefix.len() + 1 + 12);

            let blank = OrdersService::coalesce_request_id(Some("  ".into()), prefix).unwrap();
            assert!(blank.starts_with(&format!("{prefix}-")));
            assert_ne!(generated, blank);
        }

        assert_eq!(
            OrdersService::coalesce_request_id(Some(" retry-mod-1 ".into()), "mod").unwrap(),
            "retry-mod-1"
        );
        assert_eq!(
            OrdersService::coalesce_request_id(Some("same-retry".into()), "batch-create").unwrap(),
            "same-retry"
        );
    }

    fn complete_trades_read() -> GetOrderResult {
        use crate::proto::orders::v1::{
            GetOrderResponse, Order as ProtoOrder, OrderStatus, UserTrade as ProtoUserTrade,
        };
        crate::codecs::decode::get_order_from_proto(&GetOrderResponse {
            order: Some(ProtoOrder {
                order_id: 1,
                symbol_id: 1,
                status: OrderStatus::Filled.into(),
                cum_qty_scaled: 100,
                ..Default::default()
            })
            .into(),
            trades: vec![ProtoUserTrade {
                symbol_id: 1,
                order_id: 1,
                match_id: 1,
                qty_scaled: 100,
                ..Default::default()
            }],
            executions_complete: true,
            ..Default::default()
        })
        .unwrap()
    }

    /// A read that completes in the poll where the deadline has already
    /// passed (it decodes synchronously, so the timer cannot fire first) is
    /// no success: the wait times out.
    #[tokio::test]
    async fn wait_refuses_a_read_finished_after_its_timeout() {
        let timeout = Duration::from_millis(50);
        let key = OrderKey::OrderId("1".into());
        let result = wait_for_trades_complete(&key, timeout, || async move {
            std::thread::sleep(timeout + Duration::from_millis(30));
            Ok(complete_trades_read())
        })
        .await;
        match result {
            Ok(read) => panic!(
                "a read finished after the timeout was a success: {} trades",
                read.trades.len()
            ),
            Err(error) => assert!(
                error
                    .to_string()
                    .contains("timed out waiting for order trades"),
                "{error}"
            ),
        }
    }

    /// The same complete read within the timeout is a success.
    #[tokio::test]
    async fn wait_accepts_a_read_finished_within_its_timeout() {
        let key = OrderKey::OrderId("1".into());
        let read = wait_for_trades_complete(&key, Duration::from_secs(1), || async {
            Ok(complete_trades_read())
        })
        .await
        .expect("a read within the timeout");
        assert!(read.executions_complete);
        assert_eq!(read.trades.len(), 1);
    }

    #[test]
    fn wait_helper_detects_trade_projection_complete() {
        let incomplete = GetOrderResult {
            order: Some(Order {
                order_id: "1".into(),
                symbol_id: Some(7),
                client_order_id: "c".into(),
                side: Some("buy".into()),
                status: "filled".into(),
                order_type: Some("market".into()),
                tif: Some("ioc".into()),
                orig_qty: None,
                cum_qty: Some(
                    Quantity::from_scaled(
                        100,
                        Some(8),
                        crate::QuantityDomain::OrderBase,
                        None,
                        None,
                    )
                    .unwrap(),
                ),
                leaves_qty: None,
                display_qty: None,
                hidden_qty: None,
                inherited_cum_qty: None,
                stp_reduced_quantity: None,
                price: None,
                avg_px: None,
                avg_price_e18: "0".into(),
                cum_notional: "0".into(),
                fee_total: None,
                created_ts_ns: String::new(),
                terminal_ts_ns: String::new(),
                version: 1,
                post_only: false,
                fee_asset: Some("quote".into()),
                self_trade_prevention_mode: None,
                submitted_max_quote_debit_scaled: None,
                submitted_quote_proceeds_scaled: None,
                attached_risk: None,
                expire_at: None,
                batch_request_id: String::new(),
                reject_reason: None,
                cancel_reason: None,
                lineage: None,
                origin: None,
                order_list: None,
                market_client_ref_price: None,
                market_max_slippage: None,
                market_max_slippage_bps: 0,
            }),
            trades: vec![],
            transfers: vec![],
            next_page_token: String::new(),
            executions_complete: false,
        };
        assert!(!order_trades_projection_complete(&incomplete));

        let open_unfilled = GetOrderResult {
            order: Some(Order {
                status: "working".into(),
                cum_qty: Some(
                    Quantity::from_scaled(0, Some(8), crate::QuantityDomain::OrderBase, None, None)
                        .unwrap(),
                ),
                ..incomplete.order.clone().unwrap()
            }),
            trades: vec![],
            transfers: vec![],
            next_page_token: String::new(),
            executions_complete: false,
        };
        assert!(
            !order_trades_projection_complete(&open_unfilled),
            "an unfilled working order is not a stable projection"
        );

        let complete = GetOrderResult {
            order: Some(Order {
                status: "filled".into(),
                ..incomplete.order.clone().unwrap()
            }),
            trades: vec![UserTrade {
                symbol_id: 7,
                match_id: "m".into(),
                order_id: "1".into(),
                side: "buy".into(),
                liquidity: "taker".into(),
                price: None,
                qty: Some(
                    Quantity::from_scaled(
                        100,
                        Some(8),
                        crate::QuantityDomain::OrderBase,
                        None,
                        None,
                    )
                    .unwrap(),
                ),
                fee_amount_e18: "0".into(),
                fee_asset: "quote".into(),
                referral_share_amount_e18: "0".into(),
                ts_ns: String::new(),
                fee_is_rebate: false,
                lineage: None,
                integrator_id: None,
                integrator_fee_amount_e18: "0".into(),
            }],
            transfers: vec![],
            next_page_token: String::new(),
            executions_complete: false,
        };
        assert!(order_trades_projection_complete(&complete));
    }
}
