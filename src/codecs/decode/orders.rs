//! Orders read/mutation decoders.

use super::common::{paired_ts_ns, require_id, require_str_id};
use super::enums::{
    enum_value_fee_asset, enum_value_order_status, enum_value_order_type,
    enum_value_self_trade_prevention_mode, enum_value_side, enum_value_time_in_force,
    order_cancel_reason, order_reject_reason,
};
use super::money::{
    attach_qty_scale, decode_price_ticks, decode_price_ticks_allow_zero, decode_qty_scaled,
    decode_qty_scaled_allow_zero,
};
use crate::codecs::scalars::{TsNs, u128_to_str};
use crate::errors::{Error, Result, order_codes, order_error_code, order_refusal_code};
use crate::models::{
    AttachedRisk, AttachedRiskLegState, BatchCancelOrdersResult, BatchCancelResultItem,
    BatchCreateOrdersResult, BatchCreateResultItem, BatchReplaceAdmissionItem,
    BatchReplaceOrdersResult, BatchReplaceStatusItem, BatchReplaceStatusResult,
    CancelAllAfterResult, CancelAllOrdersResult, CancelledOrder, CreateOrderType,
    DeadManSwitchScope, DryRunHold, DryRunOrderEffect, DryRunResult, DryRunTriggerEffect,
    DryRunUnplacedLeg, GetOrderResult, MarketCheck, MaxSlippage, ModifyOrderResult,
    ModifyOrderResultPhase, ModifyOrderResultStatus, Order, OrderErrorDetail, OrderFeeTotal,
    OrderFieldViolation, OrderLineage, OrderListMembership, OrderMutationResult, OrderOrigin,
    OrderTransfer, OrdersList, PreviewOrderResult, RiskLeg, TrailingDistance, TrailingStop,
    TriggerPriceSourceKind, UserTrade, UserTradesList,
};
use crate::proto::orders::v1::{
    AttachedRisk as ProtoAttachedRisk, AttachedRiskLegState as ProtoAttachedRiskLegState,
    BatchCancelOrdersResponse, BatchCreateOrdersResponse, BatchReplaceAdmissionStatus,
    BatchReplaceItemAdmissionStatus, BatchReplaceOrdersResponse, BatchReplacePhase,
    CancelAllAfterResponse, CancelAllOrdersResponse, CancelOrderResponse, CreateOrderResponse,
    DryRunResult as ProtoDryRunResult, ErrorDetail, GetBatchReplaceStatusResponse,
    GetOpenOrdersResponse, GetOrderHistoryResponse, GetOrderResponse, GetUserTradesResponse,
    ModifyOrderResponse, Order as ProtoOrder, OrderLineage as ProtoOrderLineage,
    OrderListMembership as ProtoOrderListMembership, OrderOrigin as ProtoOrderOrigin,
    OrderTransfer as ProtoOrderTransfer, PreviewOrderResponse, RiskExecution, TrailingStopPolicy,
    TriggerPriceSource, UserTrade as ProtoUserTrade, batch_cancel_result_item,
    batch_create_result_item, cancel_all_after_response, cancel_all_orders_response,
    cancel_order_response, fill::Role as FillRole, risk_execution, trailing_stop_policy,
};
use crate::proto::polyester::r#type::v1::U128;
use crate::public_id::{self as pid, IdKind, fields::orders_v1 as f};
use buffa::Enumeration;

/// A read order. A refused batch replacement, which `GetOrder` answers for
/// 90 seconds without order terms, decodes with no pair, side, order type,
/// time in force, self-trade prevention mode or fee asset, and with 0
/// quantities that name no pair.
pub fn order_from_proto(msg: &ProtoOrder) -> Result<Order> {
    // Quantities name the order's pair, so the catalogs can scale them; an
    // order without one leaves them unnamed rather than naming pair 0.
    let symbol_id_opt = (msg.symbol_id != 0).then_some(msg.symbol_id);
    // Every order quantity is a plain proto3 scalar: an omitted value is 0,
    // and 0 is a quantity, not an absent one.
    let order_qty =
        |scaled, field| decode_qty_scaled_allow_zero(scaled, None, None, symbol_id_opt, field);
    Ok(Order {
        order_id: pid::text(f::order::ORDER_ID, msg.order_id),
        symbol_id: symbol_id_opt,
        client_order_id: msg.client_order_id.clone(),
        side: reported_term(enum_value_side(msg.side)),
        status: enum_value_order_status(msg.status).to_owned(),
        order_type: reported_term(enum_value_order_type(msg.order_type)),
        tif: reported_term(enum_value_time_in_force(msg.time_in_force)),
        orig_qty: Some(order_qty(msg.orig_qty_scaled, "Order.orig_qty_scaled")?),
        cum_qty: Some(order_qty(msg.cum_qty_scaled, "Order.cum_qty_scaled")?),
        leaves_qty: Some(order_qty(msg.leaves_qty_scaled, "Order.leaves_qty_scaled")?),
        display_qty: Some(order_qty(
            msg.display_qty_scaled,
            "Order.display_qty_scaled",
        )?),
        hidden_qty: Some(order_qty(msg.hidden_qty_scaled, "Order.hidden_qty_scaled")?),
        inherited_cum_qty: Some(order_qty(
            msg.inherited_cum_qty_scaled,
            "Order.inherited_cum_qty_scaled",
        )?),
        stp_reduced_quantity: msg
            .stp_reduced_quantity
            .map(|scaled| order_qty(scaled, "Order.stp_reduced_quantity"))
            .transpose()?,
        price: decode_price_ticks(msg.price_ticks, None),
        avg_px: decode_price_ticks(msg.avg_price_ticks, None),
        avg_price_e18: u128_field(msg.avg_price_e18.as_option()),
        cum_notional: u128_field(msg.cum_notional.as_option()),
        fee_total: msg
            .fee_total
            .as_option()
            .map(|fee| {
                Ok::<_, Error>(OrderFeeTotal {
                    amount_e18: u128_field(fee.amount_e18.as_option()),
                    is_rebate: fee.is_rebate,
                    qty: Some(order_qty(fee.qty_scaled, "OrderFeeTotal.qty_scaled")?),
                })
            })
            .transpose()?,
        created_ts_ns: TsNs::from_wire(msg.created_ts_ns, "Order.created_ts_ns")?.optional_string(),
        terminal_ts_ns: TsNs::from_wire(msg.terminal_ts_ns, "Order.terminal_ts_ns")?
            .optional_string(),
        version: msg.version,
        post_only: msg.post_only,
        fee_asset: reported_term(enum_value_fee_asset(msg.fee_asset)),
        self_trade_prevention_mode: reported_term(enum_value_self_trade_prevention_mode(
            msg.self_trade_prevention_mode,
        )),
        submitted_max_quote_debit_scaled: msg.submitted_max_quote_debit_scaled,
        submitted_quote_proceeds_scaled: msg.submitted_quote_proceeds_scaled,
        attached_risk: msg
            .attached_risk
            .as_option()
            .map(attached_risk_from_proto)
            .transpose()?
            .flatten(),
        lineage: order_lineage_from_proto(msg.lineage.as_option()),
        origin: msg.origin.as_option().and_then(order_origin_from_proto),
        order_list: msg
            .order_list
            .as_option()
            .map(order_list_membership_from_proto),
        market_client_ref_price: positive_price_ticks(msg.market_client_ref_price_ticks),
        market_max_slippage: positive_price_ticks(msg.market_max_slippage_ticks),
        market_max_slippage_bps: msg.market_max_slippage_bps,
        expire_at: expire_at_rfc3339(msg.expire_at.as_option()),
        batch_request_id: pid::text(f::order::BATCH_REQUEST_ID, msg.batch_request_id),
        reject_reason: order_reject_reason(msg.reject_reason),
        cancel_reason: order_cancel_reason(msg.cancel_reason),
    })
}

/// An order term's label, `None` when the server did not report it (its
/// enum is unset).
fn reported_term(label: String) -> Option<String> {
    (!label.is_empty()).then_some(label)
}

/// Gives a read order's quantities the pair's base quantity scale
/// (`base_scale`, from the catalogs by `symbol_id`); the wire carries none.
pub(crate) fn attach_order_scale(order: &mut Order, base_scale: Option<u32>) {
    attach_qty_scale(&mut order.orig_qty, base_scale);
    attach_qty_scale(&mut order.cum_qty, base_scale);
    attach_qty_scale(&mut order.leaves_qty, base_scale);
    attach_qty_scale(&mut order.display_qty, base_scale);
    attach_qty_scale(&mut order.hidden_qty, base_scale);
    attach_qty_scale(&mut order.inherited_cum_qty, base_scale);
    attach_qty_scale(&mut order.stp_reduced_quantity, base_scale);
    if let Some(fee) = order.fee_total.as_mut() {
        attach_qty_scale(&mut fee.qty, base_scale);
    }
}

/// [`attach_order_scale`] for a user trade.
pub(crate) fn attach_trade_scale(trade: &mut UserTrade, base_scale: Option<u32>) {
    attach_qty_scale(&mut trade.qty, base_scale);
}

/// A price that zero (or less) leaves unset.
fn positive_price_ticks(ticks: i64) -> Option<crate::types::Price> {
    (ticks > 0)
        .then(|| decode_price_ticks(ticks, None))
        .flatten()
}

/// An origin enum as a lowercase label: empty when unset, and
/// `UNKNOWN(<number>)` for a value newer than this SDK.
fn origin_label<T: Enumeration>(value: buffa::EnumValue<T>) -> String {
    if value.to_i32() == 0 {
        return String::new();
    }
    value
        .as_known()
        .map(|known| known.proto_name().to_ascii_lowercase())
        .unwrap_or_else(|| format!("UNKNOWN({})", value.to_i32()))
}

/// The order list that placed an order; its role is the role's name without
/// `LIST_`.
fn order_list_membership_from_proto(msg: &ProtoOrderListMembership) -> OrderListMembership {
    let role = origin_label(msg.role);
    OrderListMembership {
        order_list_id: pid::text(f::order_list_membership::ORDER_LIST_ID, msg.order_list_id),
        role: role.strip_prefix("list_").unwrap_or(&role).to_owned(),
    }
}

fn order_origin_from_proto(msg: &ProtoOrderOrigin) -> Option<OrderOrigin> {
    let origin = OrderOrigin {
        scope: origin_label(msg.scope),
        trigger_type: origin_label(msg.trigger_type),
        trigger_id: pid::optional_text(f::order_origin::TRIGGER_ID, msg.trigger_id)
            .unwrap_or_default(),
        parent_order_id: pid::optional_text(f::order_origin::PARENT_ORDER_ID, msg.parent_order_id)
            .unwrap_or_default(),
        child_seq: msg.child_seq,
        swap_id: pid::optional_text(f::order_origin::SWAP_ID, msg.swap_id).unwrap_or_default(),
    };
    (origin != OrderOrigin::default()).then_some(origin)
}

fn expire_at_rfc3339(ts: Option<&buffa_types::google::protobuf::Timestamp>) -> Option<String> {
    let ts = ts?;
    if ts.seconds == 0 && ts.nanos == 0 {
        return None;
    }
    Some(format_rfc3339_utc(ts.seconds, ts.nanos))
}

fn format_rfc3339_utc(seconds: i64, nanos: i32) -> String {
    let secs = seconds.max(0) as u64;
    let days = secs / 86_400;
    let tod = secs % 86_400;
    let hour = tod / 3600;
    let min = (tod % 3600) / 60;
    let sec = tod % 60;
    let (y, m, d) = civil_from_days(days as i64);
    let nanos = nanos.max(0) as u32;
    if nanos == 0 {
        format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
    } else {
        format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{nanos:09}Z")
    }
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

fn order_lineage_from_proto(msg: Option<&ProtoOrderLineage>) -> Option<OrderLineage> {
    let msg = msg?;
    if msg.id == 0 && msg.generation == 0 {
        return None;
    }
    Some(OrderLineage {
        id: pid::text(f::order_lineage::ID, msg.id),
        generation: msg.generation,
    })
}

/// A settlement leg, refused with `Error::ResponseContract` without its
/// `tx_id`: it equals the ledger transfer row's ID, which every leg has. The
/// decimal `"0"` is written as nothing, and is none either.
fn order_transfer_from_proto(operation: &str, msg: &ProtoOrderTransfer) -> Result<OrderTransfer> {
    let tx_id = pid::decimal_text(f::order_transfer::TX_ID, &msg.tx_id);
    require_str_id(operation, "transfers.tx_id", &tx_id)?;
    Ok(OrderTransfer {
        match_id: if msg.match_id == 0 {
            String::new()
        } else {
            msg.match_id.to_string()
        },
        symbol_id: msg.symbol_id,
        asset_id: msg.asset_id,
        amount_e18: u128_field(msg.amount_e18.as_option()),
        is_debit: msg.is_debit,
        transfer_code: msg.transfer_code.to_i32(),
        account_code: msg.account_code.to_i32(),
        ts_ns: TsNs::from_wire(msg.ts_ns, "OrderTransfer.ts_ns")?.optional_string(),
        tx_id,
    })
}

/// The watched price of an attached-risk leg. Unspecified is `None` (last
/// trade); a source this SDK version does not know is also `None`.
fn risk_trigger_price_source(
    value: buffa::EnumValue<TriggerPriceSource>,
) -> Option<TriggerPriceSourceKind> {
    match value.as_known()? {
        TriggerPriceSource::LastPrice => Some(TriggerPriceSourceKind::LastPrice),
        TriggerPriceSource::IndexPrice => Some(TriggerPriceSourceKind::IndexPrice),
        TriggerPriceSource::MarkPrice => Some(TriggerPriceSourceKind::MarkPrice),
        TriggerPriceSource::TriggerPriceSourceUnspecified => None,
    }
}

/// Project an attached take-profit/stop-loss policy onto the flat public
/// [`RiskLeg`]. The child execution determines `order_type`/`limit_price`.
pub(super) fn decode_risk_leg(
    policy: Option<(
        i64,
        Option<&RiskExecution>,
        buffa::EnumValue<TriggerPriceSource>,
    )>,
    state: Option<&ProtoAttachedRiskLegState>,
) -> Result<Option<RiskLeg>> {
    let policy = policy.filter(|(trigger_price_ticks, _, _)| *trigger_price_ticks > 0);
    let state = state.filter(|state| attached_risk_state_is_meaningful(state));
    if policy.is_none() && state.is_none() {
        return Ok(None);
    }
    let mut order_type = None;
    let mut limit_price = None;
    if let Some(child) = policy.and_then(|(_, child, _)| child) {
        match child.execution.as_ref() {
            Some(risk_execution::Execution::MarketIoc(_)) => {
                order_type = Some(CreateOrderType::Market);
            }
            Some(risk_execution::Execution::LimitGtc(limit)) => {
                order_type = Some(CreateOrderType::Limit);
                limit_price = decode_price_ticks(limit.price_ticks, None);
            }
            None => {}
        }
    }
    Ok(Some(RiskLeg {
        trigger_price: policy.and_then(|(ticks, _, _)| decode_price_ticks(ticks, None)),
        trigger_price_source: policy.and_then(|(_, _, source)| risk_trigger_price_source(source)),
        order_type,
        limit_price,
        state: state.map(attached_risk_leg_state_from_proto).transpose()?,
    }))
}

#[allow(deprecated)]
fn decode_trailing_stop(
    policy: Option<&TrailingStopPolicy>,
    state: Option<&ProtoAttachedRiskLegState>,
) -> Result<Option<TrailingStop>> {
    let distance = match policy.and_then(|policy| policy.trailing_distance.as_ref()) {
        Some(trailing_stop_policy::TrailingDistance::TrailingDistanceTicks(v)) if *v > 0 => {
            Some(TrailingDistance::Ticks(*v))
        }
        Some(trailing_stop_policy::TrailingDistance::TrailingDistanceBps(v)) if *v > 0 => {
            Some(TrailingDistance::Bps(*v))
        }
        // Missing/non-positive policy data remains absent. The wrapper and its
        // runtime state are still representable.
        _ => None,
    };
    let policy = policy.filter(|_| distance.is_some());
    let state = state.filter(|state| attached_risk_state_is_meaningful(state));
    if policy.is_none() && state.is_none() {
        return Ok(None);
    }
    let max_slippage = match policy.and_then(|policy| policy.max_slippage.as_ref()) {
        Some(trailing_stop_policy::MaxSlippage::MaxSlippageTicks(v)) if *v > 0 => {
            Some(MaxSlippage::Ticks(*v))
        }
        Some(trailing_stop_policy::MaxSlippage::MaxSlippageBps(v)) if *v > 0 => {
            Some(MaxSlippage::Bps(*v))
        }
        _ => None,
    };
    Ok(Some(TrailingStop {
        distance,
        activation_price: policy
            .filter(|policy| policy.activation_price_ticks > 0)
            .and_then(|policy| decode_price_ticks(policy.activation_price_ticks, None)),
        limit_price: policy
            .filter(|policy| policy.limit_price_ticks > 0)
            .and_then(|policy| decode_price_ticks(policy.limit_price_ticks, None)),
        trigger_price_source: policy
            .and_then(|policy| risk_trigger_price_source(policy.trigger_price_source)),
        // `order_type` is not on the trailing-stop policy wire. A buy-back
        // limit makes the child a limit IOC at that price; without one it is
        // a market execution.
        order_type: None,
        max_slippage,
        state: state.map(attached_risk_leg_state_from_proto).transpose()?,
    }))
}

/// NOT_CONFIGURED is the server's state for a leg the parent order does not have.
fn attached_risk_state_is_meaningful(msg: &ProtoAttachedRiskLegState) -> bool {
    use crate::proto::orders::v1::attached_risk_leg_state::Status;

    if msg.status.as_known() == Some(Status::NotConfigured) {
        return false;
    }
    msg.status.to_i32() != 0
        || msg.armed_ts_ns != 0
        || msg.terminal_ts_ns != 0
        || msg.trigger_id.is_some()
        || msg.child_order_id.is_some()
}

fn attached_risk_leg_state_from_proto(
    msg: &ProtoAttachedRiskLegState,
) -> Result<AttachedRiskLegState> {
    use crate::proto::orders::v1::attached_risk_leg_state::Status;

    let status = match msg.status.as_known() {
        Some(Status::StatusUnspecified) => String::new(),
        Some(status) => status.proto_name().to_ascii_lowercase(),
        None => format!("UNKNOWN({})", msg.status.to_i32()),
    };
    Ok(AttachedRiskLegState {
        status,
        armed_ts_ns: TsNs::from_wire(msg.armed_ts_ns, "AttachedRiskLegState.armed_ts_ns")?
            .optional_string(),
        terminal_ts_ns: TsNs::from_wire(msg.terminal_ts_ns, "AttachedRiskLegState.terminal_ts_ns")?
            .optional_string(),
        trigger_id: pid::optional_text(f::attached_risk_leg_state::TRIGGER_ID, msg.trigger_id),
        child_order_id: pid::optional_text(
            f::attached_risk_leg_state::CHILD_ORDER_ID,
            msg.child_order_id,
        ),
    })
}

fn attached_risk_from_proto(msg: &ProtoAttachedRisk) -> Result<Option<AttachedRisk>> {
    let take_profit = msg
        .take_profit
        .as_option()
        .map(|leg| {
            decode_risk_leg(
                leg.policy.as_option().map(|policy| {
                    (
                        policy.trigger_price_ticks,
                        policy.child.as_option(),
                        policy.trigger_price_source,
                    )
                }),
                leg.state.as_option(),
            )
        })
        .transpose()?
        .flatten();
    let stop_loss = msg
        .stop_loss
        .as_option()
        .map(|leg| {
            decode_risk_leg(
                leg.policy.as_option().map(|policy| {
                    (
                        policy.trigger_price_ticks,
                        policy.child.as_option(),
                        policy.trigger_price_source,
                    )
                }),
                leg.state.as_option(),
            )
        })
        .transpose()?
        .flatten();
    let trailing_stop = msg
        .trailing_stop
        .as_option()
        .map(|leg| decode_trailing_stop(leg.policy.as_option(), leg.state.as_option()))
        .transpose()?
        .flatten();
    if take_profit.is_none() && stop_loss.is_none() && trailing_stop.is_none() {
        return Ok(None);
    }
    Ok(Some(AttachedRisk {
        take_profit,
        stop_loss,
        trailing_stop,
        oco: msg.oco,
    }))
}

/// A read order or trade's lineage, when present, must carry its ID.
fn require_lineage(operation: &str, lineage: Option<&ProtoOrderLineage>) -> Result<()> {
    lineage.map_or(Ok(()), |lineage| {
        require_id(operation, "lineage.id", lineage.id)
    })
}

/// A read order, refused with `Error::ResponseContract` without its order ID
/// or with a lineage without its ID.
fn required_order(operation: &str, msg: &ProtoOrder) -> Result<Order> {
    require_id(operation, "order_id", msg.order_id)?;
    require_lineage(operation, msg.lineage.as_option())?;
    order_from_proto(msg)
}

/// A read trade, refused with `Error::ResponseContract` without its match ID,
/// order ID or market, or with a lineage without its ID.
pub(crate) fn required_trade(operation: &str, msg: &ProtoUserTrade) -> Result<UserTrade> {
    require_id(operation, "match_id", msg.match_id)?;
    require_id(operation, "order_id", msg.order_id)?;
    require_id(operation, "symbol_id", u64::from(msg.symbol_id))?;
    require_lineage(operation, msg.lineage.as_option())?;
    user_trade_from_proto(msg)
}

pub fn orders_list_from_open(msg: &GetOpenOrdersResponse) -> Result<OrdersList> {
    orders_list("GetOpenOrders", &msg.orders, &msg.next_page_token)
}

pub fn orders_list_from_history(msg: &GetOrderHistoryResponse) -> Result<OrdersList> {
    orders_list("GetOrderHistory", &msg.orders, &msg.next_page_token)
}

fn orders_list(
    operation: &str,
    orders: &[ProtoOrder],
    next_page_token: &str,
) -> Result<OrdersList> {
    Ok(OrdersList {
        orders: orders
            .iter()
            .map(|order| required_order(operation, order))
            .collect::<Result<Vec<_>>>()?,
        next_page_token: next_page_token.to_owned(),
    })
}

pub fn user_trade_from_proto(msg: &ProtoUserTrade) -> Result<UserTrade> {
    let symbol_id = msg.symbol_id;
    let symbol_id_opt = if symbol_id == 0 {
        None
    } else {
        Some(symbol_id)
    };
    Ok(UserTrade {
        symbol_id,
        match_id: if msg.match_id == 0 {
            String::new()
        } else {
            msg.match_id.to_string()
        },
        order_id: pid::text(f::user_trade::ORDER_ID, msg.order_id),
        side: enum_value_side(msg.side).to_owned(),
        liquidity: match msg.liquidity.as_known() {
            Some(FillRole::ROLE_UNSPECIFIED) => String::new(),
            Some(FillRole::MAKER) => "maker".to_owned(),
            Some(FillRole::TAKER) => "taker".to_owned(),
            Some(FillRole::AUCTION) => "auction".to_owned(),
            None => format!("UNKNOWN({})", msg.liquidity.to_i32()),
        },
        price: decode_price_ticks(msg.price_ticks, None),
        qty: decode_qty_scaled(
            msg.qty_scaled,
            None,
            None,
            symbol_id_opt,
            "UserTrade.qty_scaled",
        )?,
        fee_amount_e18: u128_field(msg.fee_amount_e18.as_option()),
        fee_asset: enum_value_fee_asset(msg.fee_asset),
        referral_share_amount_e18: u128_field(msg.referral_share_amount_e18.as_option()),
        ts_ns: TsNs::from_wire(msg.ts_ns, "UserTrade.ts_ns")?.optional_string(),
        fee_is_rebate: msg.fee_is_rebate,
        lineage: order_lineage_from_proto(msg.lineage.as_option()),
        integrator_id: pid::optional_text(f::user_trade::INTEGRATOR_ID, msg.integrator_id),
        integrator_fee_amount_e18: u128_field(msg.integrator_fee_amount_e18.as_option()),
    })
}

pub(super) fn u128_field(msg: Option<&U128>) -> String {
    match msg {
        Some(u) => u128_to_str(u.hi, u.lo),
        None => "0".to_owned(),
    }
}

pub fn user_trades_list_from_proto(msg: &GetUserTradesResponse) -> Result<UserTradesList> {
    Ok(UserTradesList {
        trades: msg
            .trades
            .iter()
            .map(|trade| required_trade("GetUserTrades", trade))
            .collect::<Result<Vec<_>>>()?,
        transfers: msg
            .transfers
            .iter()
            .map(|leg| order_transfer_from_proto("GetUserTrades", leg))
            .collect::<Result<Vec<_>>>()?,
        next_page_token: msg.next_page_token.clone(),
    })
}

pub fn get_order_from_proto(msg: &GetOrderResponse) -> Result<GetOrderResult> {
    // An order that does not exist is refused by the API with its own error,
    // never answered with an empty success.
    let order = Some(required_order(
        "GetOrder",
        msg.order
            .as_option()
            .ok_or_else(|| Error::response_contract("GetOrder", "missing order"))?,
    )?);
    let trades = msg
        .trades
        .iter()
        .map(|trade| required_trade("GetOrder", trade))
        .collect::<Result<Vec<_>>>()?;
    let transfers = msg
        .transfers
        .iter()
        .map(|leg| order_transfer_from_proto("GetOrder", leg))
        .collect::<Result<Vec<_>>>()?;
    Ok(GetOrderResult {
        order,
        trades,
        transfers,
        next_page_token: msg.next_page_token.clone(),
        executions_complete: msg.executions_complete,
    })
}

/// `CreateOrderResponse` acknowledges admission only and no longer carries a
/// status field; synthesize `"accepted"`.
pub fn order_mutation_from_create(msg: &CreateOrderResponse) -> Result<OrderMutationResult> {
    // client_order_id is API-optional on create; an omitted request id may echo empty.
    if msg.order_id == 0 {
        return Err(Error::response_contract("CreateOrder", "missing order_id"));
    }
    let mut result = order_mutation(
        "accepted",
        f::create_order_response::ORDER_ID,
        msg.order_id,
        &msg.client_order_id,
    );
    result.accepted_ts_ns = paired_ts_ns(msg.accepted_at_ts_ns, msg.accepted_at.as_option());
    result.resolved_base_qty = decode_qty_scaled(
        msg.resolved_base_qty_scaled,
        None,
        None,
        None,
        "CreateOrderResponse.resolved_base_qty_scaled",
    )?;
    result.submitted_max_quote_debit_scaled = msg.submitted_max_quote_debit_scaled;
    result.submitted_quote_proceeds_scaled = msg.submitted_quote_proceeds_scaled;
    use f::create_order_response as leg;
    result.take_profit_trigger_id =
        pid::optional_text(leg::TAKE_PROFIT_TRIGGER_ID, msg.take_profit_trigger_id);
    result.stop_loss_trigger_id =
        pid::optional_text(leg::STOP_LOSS_TRIGGER_ID, msg.stop_loss_trigger_id);
    result.trailing_stop_trigger_id =
        pid::optional_text(leg::TRAILING_STOP_TRIGGER_ID, msg.trailing_stop_trigger_id);
    Ok(result)
}

/// A cancel's answer. A dry run's carries its [`DryRunResult`] and status
/// `dry_run`, with no submission status.
pub fn order_mutation_from_cancel(msg: &CancelOrderResponse) -> Result<OrderMutationResult> {
    if let Some(dry_run) = optional_dry_run("CancelOrder", &msg.dry_run_result)? {
        let mut result = order_mutation(
            "dry_run",
            f::cancel_order_response::ORDER_ID,
            msg.order_id,
            "",
        );
        result.dry_run_result = Some(dry_run);
        return Ok(result);
    }
    let status = cancel_order_status_name(&msg.status)
        .ok_or_else(|| Error::response_contract("CancelOrder", "missing order_id or status"))?;
    if msg.order_id == 0 {
        return Err(Error::response_contract(
            "CancelOrder",
            "missing order_id or status",
        ));
    }
    Ok(order_mutation(
        status,
        f::cancel_order_response::ORDER_ID,
        msg.order_id,
        "",
    ))
}

fn cancel_order_status_name(
    status: &buffa::EnumValue<cancel_order_response::Status>,
) -> Option<&'static str> {
    match status.as_known()? {
        cancel_order_response::Status::Accepted => Some("accepted"),
        cancel_order_response::Status::StatusUnspecified => None,
    }
}

fn order_mutation(
    status: &str,
    kind: IdKind,
    order_id: u64,
    client_order_id: &str,
) -> OrderMutationResult {
    OrderMutationResult {
        status: status.to_owned(),
        order_id: pid::text(kind, order_id),
        client_order_id: client_order_id.to_owned(),
        accepted_ts_ns: 0,
        resolved_base_qty: None,
        submitted_max_quote_debit_scaled: None,
        submitted_quote_proceeds_scaled: None,
        take_profit_trigger_id: None,
        stop_loss_trigger_id: None,
        trailing_stop_trigger_id: None,
        dry_run_result: None,
    }
}

fn timestamp_ms(ts: &buffa_types::google::protobuf::Timestamp) -> i64 {
    ts.seconds.saturating_mul(1000) + (ts.nanos as i64) / 1_000_000
}

/// The field violations of an order error detail, in the order sent; empty
/// when there is no detail.
pub(super) fn field_violations_from_proto(msg: Option<&ErrorDetail>) -> Vec<OrderFieldViolation> {
    msg.map_or_else(Vec::new, |msg| {
        msg.violations
            .iter()
            .map(|v| OrderFieldViolation {
                field_path: v.field_path.clone(),
                rule_id: v.rule_id.clone(),
                message: v.message.clone(),
            })
            .collect()
    })
}

fn order_error_detail_from_proto(msg: &ErrorDetail, symbol: Option<String>) -> OrderErrorDetail {
    OrderErrorDetail {
        code: order_error_code(msg.code),
        violations: field_violations_from_proto(Some(msg)),
        rate_limit: msg
            .rate_limit
            .as_option()
            .map(crate::codecs::decode::rate_limit_detail_from_proto),
        price_band_limit: msg
            .price_band_limit_ticks
            .and_then(|ticks| decode_price_ticks_allow_zero(ticks, symbol)),
    }
}

/// A dry run's answer ([`DryRunResult`]), for `operation`: an enum value
/// reads as its name in lowercase, `""` when unset, and
/// `UNKNOWN(<number>)` for one this SDK does not know. An answer without
/// its evaluation time is refused with [`Error::ResponseContract`].
pub fn dry_run_result_from_proto(operation: &str, msg: &ProtoDryRunResult) -> Result<DryRunResult> {
    let evaluated_at = msg.evaluated_at.as_option().ok_or_else(|| {
        Error::response_contract(operation, "dry run result is missing evaluated_at")
    })?;
    Ok(DryRunResult {
        admissible: msg.admissible,
        rejection: msg
            .rejection
            .as_option()
            .map(|detail| order_error_detail_from_proto(detail, None)),
        evaluated_at_ms: timestamp_ms(evaluated_at),
        holds: msg
            .holds
            .iter()
            .map(|hold| DryRunHold {
                asset_id: hold.asset_id,
                reserve: hold.reserve.clone(),
                fee_reserve: hold.fee_reserve.clone(),
                release: hold.release.clone(),
                fee_release: hold.fee_release.clone(),
            })
            .collect(),
        orders: msg
            .orders
            .iter()
            .map(|order| DryRunOrderEffect {
                order_id: pid::text(f::dry_run_order_effect::ORDER_ID, order.order_id),
                effect: dry_run_label(order.effect),
            })
            .collect(),
        triggers: msg
            .triggers
            .iter()
            .map(|trigger| DryRunTriggerEffect {
                trigger_id: pid::text(f::dry_run_trigger_effect::TRIGGER_ID, trigger.trigger_id),
                effect: dry_run_label(trigger.effect),
                leg: dry_run_label(trigger.leg),
                if_unfilled: trigger.if_unfilled,
                pause_kept: trigger.pause_kept,
                replaces_trigger_id: pid::text(
                    f::dry_run_trigger_effect::REPLACES_TRIGGER_ID,
                    trigger.replaces_trigger_id,
                ),
                trigger_price: trigger
                    .trigger_price_ticks
                    .and_then(|ticks| decode_price_ticks_allow_zero(ticks, None)),
                self_trade_prevention_mode: dry_run_label(trigger.self_trade_prevention_mode),
            })
            .collect(),
        ended_order_list_ids: msg
            .ended_order_list_ids
            .iter()
            .map(|id| pid::text(f::dry_run_result::ENDED_ORDER_LIST_IDS, *id))
            .collect(),
        unplaced_legs: msg
            .unplaced_legs
            .iter()
            .map(|leg| DryRunUnplacedLeg {
                leg: dry_run_label(leg.leg),
                code: order_error_code(leg.code),
            })
            .collect(),
        market_checks: msg
            .market_checks
            .iter()
            .map(|check| MarketCheck {
                kind: dry_run_label(check.kind),
                result: dry_run_label(check.result),
                price: check
                    .price_ticks
                    .and_then(|ticks| decode_price_ticks_allow_zero(ticks, None)),
                observed_at_ms: check.observed_at.as_option().map(timestamp_ms),
            })
            .collect(),
        replays_earlier_request: msg.replays_earlier_request,
        modify_action: modify_action_name(msg.modify_action),
    })
}

/// A dry run's enum value: its name in lowercase, `""` when unset (0), and
/// `UNKNOWN(<number>)` for one this SDK does not know.
fn dry_run_label<E: Enumeration>(value: buffa::EnumValue<E>) -> String {
    if value.to_i32() == 0 {
        return String::new();
    }
    value
        .as_known()
        .map(|known| known.proto_name().to_ascii_lowercase())
        .unwrap_or_else(|| format!("UNKNOWN({})", value.to_i32()))
}

/// The dry run's answer of a request sent with `dry_run`, refused with
/// [`Error::ResponseContract`] when the server answered without it.
pub(crate) fn require_dry_run(
    operation: &str,
    result: Option<DryRunResult>,
) -> Result<DryRunResult> {
    result.ok_or_else(|| {
        Error::response_contract(operation, "a dry run was answered without its result")
    })
}

/// The dry run an answer carries, decoded for `operation`; `None` without one.
pub(crate) fn optional_dry_run(
    operation: &str,
    msg: &buffa::MessageField<ProtoDryRunResult>,
) -> Result<Option<DryRunResult>> {
    msg.as_option()
        .map(|result| dry_run_result_from_proto(operation, result))
        .transpose()
}

/// Decode an admission-oriented preview response.
///
/// Quote/fee scales are no longer required. `base_scale` is used only when
/// `resolved_base_qty_scaled` is present so the public [`crate::Quantity`] carries the
/// pair's catalog base scale.
pub fn preview_order_from_proto(
    msg: &PreviewOrderResponse,
    base_scale: u32,
    symbol: &str,
    symbol_id: Option<u32>,
) -> Result<PreviewOrderResult> {
    let symbol = Some(symbol.to_owned());
    let evaluated_at = msg.evaluated_at.as_option().ok_or_else(|| {
        Error::response_contract(
            "PreviewOrder",
            "successful response is missing evaluated_at",
        )
    })?;
    Ok(PreviewOrderResult {
        admissible: msg.admissible,
        rejection: msg
            .rejection
            .as_option()
            .map(|detail| order_error_detail_from_proto(detail, symbol.clone())),
        resolved_base_qty: msg
            .resolved_base_qty_scaled
            .map(|scaled| {
                decode_qty_scaled_allow_zero(
                    scaled,
                    Some(base_scale),
                    symbol.clone(),
                    symbol_id,
                    "PreviewOrderResponse.resolved_base_qty_scaled",
                )
            })
            .transpose()?,
        protected_price_bound: msg
            .protected_price_bound_ticks
            .and_then(|ticks| decode_price_ticks_allow_zero(ticks, symbol.clone())),
        evaluated_at_ms: timestamp_ms(evaluated_at),
    })
}

/// A modify's answer. A dry run's carries its [`DryRunResult`], and its
/// other outcome fields are empty.
pub fn modify_order_from_proto(msg: &ModifyOrderResponse) -> Result<ModifyOrderResult> {
    if let Some(dry_run) = optional_dry_run("ModifyOrder", &msg.dry_run_result)? {
        let mut result = modify_order_answer_as_sent(msg);
        result.dry_run_result = Some(dry_run);
        return Ok(result);
    }
    let action_taken = modify_action_name(msg.action_taken);
    if action_taken.is_empty() || msg.old_order_id == 0 || msg.final_order_id == 0 {
        return Err(Error::response_contract(
            "ModifyOrder",
            "missing action_taken, old_order_id, or final_order_id",
        ));
    }
    Ok(ModifyOrderResult {
        action_taken,
        old_order_id: pid::text(f::modify_order_response::OLD_ORDER_ID, msg.old_order_id),
        final_order_id: pid::text(f::modify_order_response::FINAL_ORDER_ID, msg.final_order_id),
        code: modify_refusal_code(&msg.code),
        take_profit_trigger_id: pid::optional_text(
            f::modify_order_response::TAKE_PROFIT_TRIGGER_ID,
            msg.take_profit_trigger_id,
        ),
        stop_loss_trigger_id: pid::optional_text(
            f::modify_order_response::STOP_LOSS_TRIGGER_ID,
            msg.stop_loss_trigger_id,
        ),
        trailing_stop_trigger_id: pid::optional_text(
            f::modify_order_response::TRAILING_STOP_TRIGGER_ID,
            msg.trailing_stop_trigger_id,
        ),
        ts_ns: paired_ts_ns(msg.ts_ns, msg.ts.as_option()),
        dry_run_result: None,
    })
}

/// A modification's refusal as every order path names it: the full
/// `orders.v1.ErrorCode` name (`ERROR_CODE_MIN_QTY`); a name this SDK does
/// not know is kept as sent. Empty for no refusal.
fn modify_refusal_code(code: &str) -> String {
    order_codes::from_status_code(code).unwrap_or_default()
}

/// A `GetModifyOrderResult` answer, failing closed:
/// - in flight carries no result;
/// - answered carries its final answer, which is exactly one of an applied
///   modification (its action and both order IDs) or a rejected one (no
///   action and its refusal code).
///
/// Anything else is refused with [`Error::ResponseContract`]. A phase this
/// SDK does not know is kept with its result as sent.
pub fn modify_order_result_status_from_proto(
    msg: &crate::proto::orders::v1::GetModifyOrderResultResponse,
) -> Result<ModifyOrderResultStatus> {
    use crate::proto::orders::v1::ModifyOrderResultPhase as P;
    const OP: &str = "GetModifyOrderResult";
    let phase = match msg.phase.as_known() {
        Some(P::MODIFY_ORDER_RESULT_PHASE_IN_FLIGHT) => ModifyOrderResultPhase::InFlight,
        Some(P::MODIFY_ORDER_RESULT_PHASE_ANSWERED) => ModifyOrderResultPhase::Answered,
        Some(P::MODIFY_ORDER_RESULT_PHASE_UNSPECIFIED) | None => {
            ModifyOrderResultPhase::Unknown(msg.phase.to_i32())
        }
    };
    let result = match (&phase, msg.result.as_option()) {
        (ModifyOrderResultPhase::InFlight, Some(_)) => {
            return Err(Error::response_contract(
                OP,
                "an in-flight modification with a result",
            ));
        }
        (ModifyOrderResultPhase::InFlight, None) => None,
        (ModifyOrderResultPhase::Answered, None) => {
            return Err(Error::response_contract(
                OP,
                "an answered modification without its result",
            ));
        }
        (ModifyOrderResultPhase::Answered, Some(answer)) => {
            Some(modify_order_answer_from_proto(answer)?)
        }
        (ModifyOrderResultPhase::Unknown(_), answer) => answer.map(modify_order_answer_as_sent),
    };
    Ok(ModifyOrderResultStatus {
        request_id: msg.request_id.clone(),
        phase,
        result,
    })
}

/// A modification's final answer as `GetModifyOrderResult` returns it:
/// exactly one of an applied modification, decoded as
/// [`modify_order_from_proto`] decodes `orders.modify`'s, or a rejected one,
/// with no action and its refusal code.
fn modify_order_answer_from_proto(msg: &ModifyOrderResponse) -> Result<ModifyOrderResult> {
    const OP: &str = "GetModifyOrderResult";
    let applied = msg.action_taken.to_i32() != 0;
    match (applied, msg.code.is_empty()) {
        (true, false) => Err(Error::response_contract(
            OP,
            "an answered modification with both an action and a refusal code",
        )),
        (false, true) => Err(Error::response_contract(
            OP,
            "an answered modification with neither an action nor a refusal code",
        )),
        (true, true) => modify_order_from_proto(msg).map_err(|_| {
            Error::response_contract(
                OP,
                "an applied modification without its action, old_order_id or final_order_id",
            )
        }),
        (false, false) => Ok(modify_order_answer_as_sent(msg)),
    }
}

/// A modification's answer field by field, its refusal code named as every
/// order path names one: a rejected answer, or one under a phase this SDK
/// does not know.
fn modify_order_answer_as_sent(msg: &ModifyOrderResponse) -> ModifyOrderResult {
    ModifyOrderResult {
        action_taken: modify_action_name(msg.action_taken),
        old_order_id: pid::text(f::modify_order_response::OLD_ORDER_ID, msg.old_order_id),
        final_order_id: pid::text(f::modify_order_response::FINAL_ORDER_ID, msg.final_order_id),
        code: modify_refusal_code(&msg.code),
        take_profit_trigger_id: pid::optional_text(
            f::modify_order_response::TAKE_PROFIT_TRIGGER_ID,
            msg.take_profit_trigger_id,
        ),
        stop_loss_trigger_id: pid::optional_text(
            f::modify_order_response::STOP_LOSS_TRIGGER_ID,
            msg.stop_loss_trigger_id,
        ),
        trailing_stop_trigger_id: pid::optional_text(
            f::modify_order_response::TRAILING_STOP_TRIGGER_ID,
            msg.trailing_stop_trigger_id,
        ),
        ts_ns: paired_ts_ns(msg.ts_ns, msg.ts.as_option()),
        dry_run_result: None,
    }
}

fn modify_action_name(
    action: buffa::EnumValue<crate::proto::orders::v1::ModifyActionTaken>,
) -> String {
    use crate::proto::orders::v1::ModifyActionTaken;
    match action.as_known() {
        Some(ModifyActionTaken::Amended) => "amended".to_owned(),
        Some(ModifyActionTaken::Replaced) => "replaced".to_owned(),
        Some(_) => String::new(),
        None => format!("UNKNOWN({})", action.to_i32()),
    }
}

pub fn cancel_all_from_proto(msg: &CancelAllOrdersResponse) -> Result<CancelAllOrdersResult> {
    let status = cancel_all_status_name(&msg.status).ok_or_else(|| {
        Error::response_contract(
            "CancelAllOrders",
            format!("unknown status {}", msg.status.to_i32()),
        )
    })?;
    if status == "submitted"
        && msg
            .submitted_cancels
            .checked_add(msg.failed_cancels)
            .filter(|total| *total == msg.matched_orders)
            .is_none()
    {
        return Err(Error::response_contract(
            "CancelAllOrders",
            format!(
                "response counts mismatch: matched {}, submitted {}, failed {}",
                msg.matched_orders, msg.submitted_cancels, msg.failed_cancels
            ),
        ));
    }
    if status == "dry_run" && (msg.submitted_cancels != 0 || msg.failed_cancels != 0) {
        return Err(Error::response_contract(
            "CancelAllOrders",
            format!(
                "dry_run reported submitted or failed cancels: submitted {}, failed {}",
                msg.submitted_cancels, msg.failed_cancels
            ),
        ));
    }
    Ok(CancelAllOrdersResult {
        status: status.to_owned(),
        matched_orders: msg.matched_orders,
        submitted_cancels: msg.submitted_cancels,
        failed_cancels: msg.failed_cancels,
        matched_triggers: msg.matched_triggers,
        ts_ns: paired_ts_ns(msg.ts_ns, msg.ts.as_option()),
        cancelled_orders: msg
            .cancelled_orders
            .iter()
            .map(|order| {
                require_id("CancelAllOrders", "order_id", order.order_id)?;
                Ok(CancelledOrder {
                    order_id: pid::text(f::cancelled_order::ORDER_ID, order.order_id),
                    client_order_id: order.client_order_id.clone(),
                })
            })
            .collect::<Result<_>>()?,
        total_cancelled: msg.total_cancelled,
        truncated: msg.truncated,
        listing_status: cancel_all_listing_status_name(&msg.listing_status),
    })
}

fn cancel_all_listing_status_name(
    status: &buffa::EnumValue<cancel_all_orders_response::ListingStatus>,
) -> String {
    use cancel_all_orders_response::ListingStatus;
    match status.as_known() {
        Some(ListingStatus::Included) => "included".to_owned(),
        Some(ListingStatus::NotRetainedReadOpenOrders) => {
            "not_retained_read_open_orders".to_owned()
        }
        Some(ListingStatus::ListingUnspecified) => String::new(),
        None => format!("UNKNOWN({})", status.to_i32()),
    }
}

fn cancel_all_status_name(
    status: &buffa::EnumValue<cancel_all_orders_response::Status>,
) -> Option<&'static str> {
    match status.as_known()? {
        cancel_all_orders_response::Status::Submitted => Some("submitted"),
        cancel_all_orders_response::Status::DryRun => Some("dry_run"),
        cancel_all_orders_response::Status::StatusUnspecified => None,
    }
}

pub fn batch_create_from_proto(msg: &BatchCreateOrdersResponse) -> Result<BatchCreateOrdersResult> {
    let mut accepted = 0usize;
    let mut rejected = 0usize;
    let results = msg
        .results
        .iter()
        .map(|item| {
            let mut out = BatchCreateResultItem {
                status: String::new(),
                order_id: String::new(),
                client_order_id: item.client_order_id.clone(),
                code: String::new(),
                rate_limit: None,
                existing_order_id: None,
                resolved_base_qty: None,
                submitted_max_quote_debit_scaled: None,
                submitted_quote_proceeds_scaled: None,
                take_profit_trigger_id: None,
                stop_loss_trigger_id: None,
                trailing_stop_trigger_id: None,
                violations: Vec::new(),
            };
            match item.outcome.as_ref() {
                Some(batch_create_result_item::Outcome::Accepted(value)) => {
                    accepted += 1;
                    require_id("BatchCreateOrders", "order_id", value.order_id)?;
                    out.status = "accepted".to_owned();
                    out.order_id = pid::text(f::batch_create_accepted::ORDER_ID, value.order_id);
                    // Unscaled: the service attaches the item's pair scale.
                    out.resolved_base_qty = decode_qty_scaled(
                        value.resolved_base_qty_scaled,
                        None,
                        None,
                        None,
                        "BatchCreateResultItem.accepted.resolved_base_qty_scaled",
                    )?;
                    out.submitted_max_quote_debit_scaled = value.submitted_max_quote_debit_scaled;
                    out.submitted_quote_proceeds_scaled = value.submitted_quote_proceeds_scaled;
                    use f::batch_create_accepted as leg;
                    out.take_profit_trigger_id = pid::optional_text(
                        leg::TAKE_PROFIT_TRIGGER_ID,
                        value.take_profit_trigger_id,
                    );
                    out.stop_loss_trigger_id =
                        pid::optional_text(leg::STOP_LOSS_TRIGGER_ID, value.stop_loss_trigger_id);
                    out.trailing_stop_trigger_id = pid::optional_text(
                        leg::TRAILING_STOP_TRIGGER_ID,
                        value.trailing_stop_trigger_id,
                    );
                }
                Some(batch_create_result_item::Outcome::Rejected(value)) => {
                    rejected += 1;
                    out.status = "rejected".to_owned();
                    out.code = value.error.as_option().map_or_else(
                        || {
                            order_error_code(buffa::EnumValue::Known(
                                crate::proto::orders::v1::ErrorCode::ERROR_CODE_UNSPECIFIED,
                            ))
                        },
                        |err| order_error_code(err.code),
                    );
                    out.rate_limit = value.error.as_option().and_then(|err| {
                        err.rate_limit
                            .as_option()
                            .map(crate::codecs::decode::rate_limit_detail_from_proto)
                    });
                    out.existing_order_id = value.error.as_option().and_then(|err| {
                        pid::optional_text(
                            f::error_detail::EXISTING_ORDER_ID,
                            err.existing_order_id,
                        )
                    });
                    out.violations = field_violations_from_proto(value.error.as_option());
                }
                None => {
                    return Err(Error::response_contract(
                        "BatchCreateOrders",
                        format!(
                            "item {:?} has neither accepted nor rejected outcome",
                            item.client_order_id
                        ),
                    ));
                }
            }
            Ok(out)
        })
        .collect::<Result<Vec<_>>>()?;

    if accepted != msg.accepted_count as usize
        || rejected != msg.rejected_count as usize
        || accepted + rejected != results.len()
    {
        return Err(Error::response_contract(
            "BatchCreateOrders",
            format!(
                "response counts mismatch: decoded {accepted} accepted/{rejected} rejected for {} results, server reported {}/{}",
                results.len(),
                msg.accepted_count,
                msg.rejected_count
            ),
        ));
    }

    Ok(BatchCreateOrdersResult {
        results,
        accepted_count: msg.accepted_count,
        rejected_count: msg.rejected_count,
        ts_ns: paired_ts_ns(msg.ts_ns, msg.ts.as_option()),
    })
}

pub fn batch_cancel_from_proto(msg: &BatchCancelOrdersResponse) -> Result<BatchCancelOrdersResult> {
    let mut accepted = 0u32;
    let mut rejected = 0u32;
    let mut results = Vec::with_capacity(msg.results.len());
    for item in &msg.results {
        let status = batch_cancel_item_status_name(&item.status).ok_or_else(|| {
            Error::response_contract(
                "BatchCancelOrders",
                format!("unknown item status {}", item.status.to_i32()),
            )
        })?;
        match status {
            "accepted" => accepted += 1,
            "rejected" => rejected += 1,
            _ => unreachable!("known batch cancel status"),
        }
        // An accepted cancel names the order it canceled; only a rejection
        // the server could not resolve to an order has none.
        if status == "accepted" {
            require_id("BatchCancelOrders", "order_id", item.order_id)?;
        }
        results.push(BatchCancelResultItem {
            status: status.to_owned(),
            // Zero is no order: an unresolved item stays empty.
            order_id: pid::text(f::batch_cancel_result_item::ORDER_ID, item.order_id),
            client_order_id: item.client_order_id.clone(),
            code: order_refusal_code(item.error.as_option(), &item.code),
            rate_limit: item.error.as_option().and_then(|err| {
                err.rate_limit
                    .as_option()
                    .map(crate::codecs::decode::rate_limit_detail_from_proto)
            }),
            violations: field_violations_from_proto(item.error.as_option()),
        });
    }
    if accepted != msg.accepted_count
        || rejected != msg.rejected_count
        || usize::try_from(accepted + rejected).ok() != Some(results.len())
    {
        return Err(Error::response_contract(
            "BatchCancelOrders",
            format!(
                "response counts mismatch: decoded {accepted} accepted/{rejected} rejected for {} results, server reported {}/{}",
                results.len(),
                msg.accepted_count,
                msg.rejected_count
            ),
        ));
    }
    Ok(BatchCancelOrdersResult {
        results,
        accepted_count: msg.accepted_count,
        rejected_count: msg.rejected_count,
        ts_ns: paired_ts_ns(msg.ts_ns, msg.ts.as_option()),
    })
}

pub fn batch_replace_from_proto(
    msg: &BatchReplaceOrdersResponse,
) -> Result<BatchReplaceOrdersResult> {
    if msg.batch_request_id == 0 {
        return Err(Error::response_contract(
            "BatchReplaceOrders",
            "missing batch_request_id",
        ));
    }
    let status = batch_replace_admission_status_name(msg.status).ok_or_else(|| {
        Error::response_contract(
            "BatchReplaceOrders",
            format!("unknown admission status {}", msg.status.to_i32()),
        )
    })?;
    let mut accepted = 0u32;
    let mut rejected = 0u32;
    let mut results = Vec::with_capacity(msg.results.len());
    for item in &msg.results {
        let item_status =
            batch_replace_item_admission_status_name(item.status).ok_or_else(|| {
                Error::response_contract(
                    "BatchReplaceOrders",
                    format!("unknown item status {}", item.status.to_i32()),
                )
            })?;
        match item_status {
            "admitted" => accepted += 1,
            "rejected" => rejected += 1,
            _ => unreachable!("known item admission status"),
        }
        if item_status == "admitted" {
            // An admitted item names the order it modifies.
            require_id("BatchReplaceOrders", "old_order_id", item.old_order_id)?;
            require_successor(
                "BatchReplaceOrders",
                item.action_taken,
                item.replacement_order_id,
            )?;
        }
        results.push(BatchReplaceAdmissionItem {
            item_index: item.item_index,
            status: item_status.to_owned(),
            // Zero is no order: an absent ID stays empty.
            old_order_id: pid::text(
                f::batch_replace_admission_item::OLD_ORDER_ID,
                item.old_order_id,
            ),
            replacement_order_id: pid::text(
                f::batch_replace_admission_item::REPLACEMENT_ORDER_ID,
                item.replacement_order_id,
            ),
            client_order_id: item.client_order_id.clone(),
            action_taken: modify_action_name(item.action_taken),
            code: order_refusal_code(item.error.as_option(), &item.code),
            rate_limit: item.error.as_option().and_then(|err| {
                err.rate_limit
                    .as_option()
                    .map(crate::codecs::decode::rate_limit_detail_from_proto)
            }),
            existing_order_id: item.error.as_option().and_then(|err| {
                pid::optional_text(f::error_detail::EXISTING_ORDER_ID, err.existing_order_id)
            }),
            violations: field_violations_from_proto(item.error.as_option()),
        });
    }
    if accepted != msg.accepted_count
        || rejected != msg.rejected_count
        || accepted
            .checked_add(rejected)
            .and_then(|count| usize::try_from(count).ok())
            != Some(results.len())
    {
        return Err(Error::response_contract(
            "BatchReplaceOrders",
            format!(
                "response counts mismatch: decoded {accepted} accepted/{rejected} rejected for {} results, server reported {}/{}",
                results.len(),
                msg.accepted_count,
                msg.rejected_count
            ),
        ));
    }
    let accepted_ts_ns = paired_ts_ns(
        TsNs::from_wire(msg.accepted_ts_ns, "BatchReplaceOrders.accepted_ts_ns")?.get(),
        msg.accepted_ts.as_option(),
    );
    Ok(BatchReplaceOrdersResult {
        batch_request_id: pid::text(
            f::batch_replace_orders_response::BATCH_REQUEST_ID,
            msg.batch_request_id,
        ),
        status: status.to_owned(),
        results,
        accepted_count: msg.accepted_count,
        rejected_count: msg.rejected_count,
        accepted_ts_ns,
    })
}

pub fn batch_replace_status_from_proto(
    msg: &GetBatchReplaceStatusResponse,
) -> Result<BatchReplaceStatusResult> {
    if msg.batch_request_id == 0 {
        return Err(Error::response_contract(
            "GetBatchReplaceStatus",
            "missing batch_request_id",
        ));
    }
    let admission_status =
        batch_replace_admission_status_name(msg.admission_status).ok_or_else(|| {
            Error::response_contract(
                "GetBatchReplaceStatus",
                format!("unknown admission status {}", msg.admission_status.to_i32()),
            )
        })?;
    let mut admitted = 0u32;
    let mut rejected = 0u32;
    let mut items = Vec::with_capacity(msg.items.len());
    for item in &msg.items {
        let phase = batch_replace_phase_name(item.phase).ok_or_else(|| {
            Error::response_contract(
                "GetBatchReplaceStatus",
                format!("unknown batch replace phase {}", item.phase.to_i32()),
            )
        })?;
        match phase {
            "rejected" => rejected += 1,
            // Working and terminal entries were admitted successfully before
            // their post-admission state transition.
            "admitted" | "working" | "terminal" => admitted += 1,
            _ => unreachable!("known batch replace phase"),
        }
        // Past admission an item names the order it modifies, and a replaced
        // one its successor until and after it ends.
        if matches!(phase, "admitted" | "working" | "terminal") {
            require_id("GetBatchReplaceStatus", "old_order_id", item.old_order_id)?;
            require_successor(
                "GetBatchReplaceStatus",
                item.action_taken,
                item.replacement_order_id,
            )?;
        }
        let updated_ts_ns =
            TsNs::from_wire(item.updated_ts_ns, "BatchReplaceStatusItem.updated_ts_ns")?.get();
        // A rejected item has no successor; 0 means none.
        let replacement_order_id = if phase == "rejected" || item.replacement_order_id == 0 {
            String::new()
        } else {
            pid::text(
                f::batch_replace_status_item::REPLACEMENT_ORDER_ID,
                item.replacement_order_id,
            )
        };
        items.push(BatchReplaceStatusItem {
            item_index: item.item_index,
            phase: phase.to_owned(),
            old_order_id: pid::text(
                f::batch_replace_status_item::OLD_ORDER_ID,
                item.old_order_id,
            ),
            replacement_order_id,
            action_taken: modify_action_name(item.action_taken),
            order_status: enum_value_order_status(item.order_status).to_owned(),
            code: order_codes::from_status_code(&item.code).unwrap_or_default(),
            updated_ts_ns,
        });
    }
    // The counts describe admission. An item admitted and then refused when
    // applied reads rejected but still counts as accepted, so every item
    // rejected at admission reads rejected, and more items may.
    if rejected < msg.rejected_count
        || msg
            .accepted_count
            .checked_add(msg.rejected_count)
            .and_then(|count| usize::try_from(count).ok())
            != Some(items.len())
    {
        return Err(Error::response_contract(
            "GetBatchReplaceStatus",
            format!(
                "response counts mismatch: decoded {admitted} admitted/{rejected} rejected for {} items, server reported {}/{}",
                items.len(),
                msg.accepted_count,
                msg.rejected_count
            ),
        ));
    }
    let accepted_ts_ns =
        TsNs::from_wire(msg.accepted_ts_ns, "BatchReplaceStatus.accepted_ts_ns")?.get();
    let updated_ts_ns =
        TsNs::from_wire(msg.updated_ts_ns, "BatchReplaceStatus.updated_ts_ns")?.get();
    Ok(BatchReplaceStatusResult {
        batch_request_id: pid::text(
            f::get_batch_replace_status_response::BATCH_REQUEST_ID,
            msg.batch_request_id,
        ),
        admission_status: admission_status.to_owned(),
        items,
        accepted_count: msg.accepted_count,
        rejected_count: msg.rejected_count,
        accepted_ts_ns,
        updated_ts_ns,
    })
}

/// A replacement that replaced its order names the successor; an amended
/// order keeps its own ID and has none.
fn require_successor(
    operation: &str,
    action: buffa::EnumValue<crate::proto::orders::v1::ModifyActionTaken>,
    replacement_order_id: u64,
) -> Result<()> {
    if action.as_known() == Some(crate::proto::orders::v1::ModifyActionTaken::Replaced) {
        require_id(operation, "replacement_order_id", replacement_order_id)?;
    }
    Ok(())
}

fn batch_replace_admission_status_name(
    status: buffa::EnumValue<BatchReplaceAdmissionStatus>,
) -> Option<&'static str> {
    match status.as_known() {
        Some(BatchReplaceAdmissionStatus::Admitted) => Some("admitted"),
        Some(BatchReplaceAdmissionStatus::PartiallyAdmitted) => Some("partially_admitted"),
        Some(BatchReplaceAdmissionStatus::Rejected) => Some("rejected"),
        _ => None,
    }
}

fn batch_replace_item_admission_status_name(
    status: buffa::EnumValue<BatchReplaceItemAdmissionStatus>,
) -> Option<&'static str> {
    match status.as_known() {
        Some(BatchReplaceItemAdmissionStatus::Admitted) => Some("admitted"),
        Some(BatchReplaceItemAdmissionStatus::Rejected) => Some("rejected"),
        _ => None,
    }
}

fn batch_replace_phase_name(phase: buffa::EnumValue<BatchReplacePhase>) -> Option<&'static str> {
    match phase.as_known() {
        Some(BatchReplacePhase::Admitted) => Some("admitted"),
        Some(BatchReplacePhase::Working) => Some("working"),
        Some(BatchReplacePhase::Rejected) => Some("rejected"),
        Some(BatchReplacePhase::Terminal) => Some("terminal"),
        _ => None,
    }
}

fn batch_cancel_item_status_name(
    status: &buffa::EnumValue<batch_cancel_result_item::Status>,
) -> Option<&'static str> {
    match status.as_known()? {
        batch_cancel_result_item::Status::Accepted => Some("accepted"),
        batch_cancel_result_item::Status::Rejected => Some("rejected"),
        batch_cancel_result_item::Status::StatusUnspecified => None,
    }
}

fn cancel_all_after_status_name(
    status: &buffa::EnumValue<cancel_all_after_response::Status>,
) -> Option<&'static str> {
    match status.as_known()? {
        cancel_all_after_response::Status::Armed => Some("armed"),
        cancel_all_after_response::Status::Disabled => Some("disabled"),
        cancel_all_after_response::Status::StatusUnspecified => None,
    }
}

pub fn cancel_all_after_from_proto(msg: &CancelAllAfterResponse) -> Result<CancelAllAfterResult> {
    let status = cancel_all_after_status_name(&msg.status).ok_or_else(|| {
        Error::response_contract(
            "CancelAllAfter",
            format!("unknown status {}", msg.status.to_i32()),
        )
    })?;
    Ok(CancelAllAfterResult {
        status: status.to_owned(),
        effective_timeout_sec: msg.effective_timeout_sec,
        expires_at_ts_ns: TsNs::from_wire(msg.expires_at_ts_ns, "CancelAllAfter.expires_at_ts_ns")?
            .optional_string(),
        effective_scope: msg
            .effective_scope
            .as_option()
            .map(|scope| DeadManSwitchScope {
                account_id: pid::text(f::dead_man_switch_scope::ACCOUNT_ID, scope.account_id),
                symbol_id: scope.symbol_id,
                side: enum_value_side(scope.side),
            }),
        ts_ns: paired_ts_ns(msg.ts_ns, msg.ts.as_option()),
    })
}

#[cfg(test)]
mod tests {
    /// A user trade's liquidity has three values, auction included, and no
    /// maker flag: an auction fill is neither maker nor taker.
    #[test]
    fn a_user_trade_reads_its_liquidity() {
        use crate::proto::orders::v1::{UserTrade as ProtoUserTrade, fill::Role};
        for (role, want) in [
            (Role::MAKER.into(), "maker".to_owned()),
            (Role::TAKER.into(), "taker".to_owned()),
            (Role::AUCTION.into(), "auction".to_owned()),
            (Role::ROLE_UNSPECIFIED.into(), String::new()),
            (buffa::EnumValue::Unknown(9), "UNKNOWN(9)".to_owned()),
        ] {
            let trade = super::user_trade_from_proto(&ProtoUserTrade {
                symbol_id: 1,
                match_id: 5,
                liquidity: role,
                ..Default::default()
            })
            .unwrap();
            assert_eq!(trade.liquidity, want);
        }
    }

    use super::*;
    use crate::proto::orders::v1::{
        GetOpenOrdersResponse, GetOrderHistoryResponse, GetOrderResponse, OrderStatus, OrderType,
        Side, TimeInForce,
    };
    use crate::public_id::{IdKind, test_id as pid};

    #[test]
    fn order_from_proto_maps_enums_and_ids() {
        let msg = ProtoOrder {
            order_id: 42,
            symbol_id: 3,
            client_order_id: "coid-1".into(),
            side: Side::Buy.into(),
            status: OrderStatus::Working.into(),
            order_type: OrderType::Limit.into(),
            time_in_force: TimeInForce::Gtc.into(),
            orig_qty_scaled: 100,
            cum_qty_scaled: 10,
            leaves_qty_scaled: 90,
            price_ticks: 5000,
            avg_price_ticks: 4990,
            created_ts_ns: 1_700_000_000_000_000_000,
            post_only: true,
            ..Default::default()
        };
        let order = order_from_proto(&msg).unwrap();
        assert_eq!(order.order_id, pid(IdKind::Order, 42));
        assert_eq!(order.side.as_deref(), Some("buy"));
        assert_eq!(order.status, "working");
        assert_eq!(order.order_type.as_deref(), Some("limit"));
        assert_eq!(order.tif.as_deref(), Some("gtc"));
        assert!(order.expire_at.is_none());
        assert!(order.post_only);
        assert!(order.attached_risk.is_none());
        assert_eq!(order.orig_qty.as_ref().unwrap().as_scaled(), 100);
        let mut msg2 = msg;
        msg2.version = 7;
        let order2 = order_from_proto(&msg2).unwrap();
        assert_eq!(order2.version, 7);
    }

    /// A base-quantity order canceled with no fill, whose total the server
    /// took down to its filled quantity, 0. A self-trade prevention
    /// decrement and a modify to at or below the filled quantity reduce
    /// only an order sized in base quantity.
    fn canceled_unfilled(reason: crate::proto::orders::v1::CancelReason) -> ProtoOrder {
        ProtoOrder {
            order_id: 51,
            symbol_id: 3,
            side: Side::Buy.into(),
            status: OrderStatus::Canceled.into(),
            order_type: OrderType::Limit.into(),
            time_in_force: TimeInForce::Gtc.into(),
            orig_qty_scaled: 0,
            cum_qty_scaled: 0,
            leaves_qty_scaled: 0,
            price_ticks: 5000,
            created_ts_ns: 1_700_000_000_000_000_000,
            terminal_ts_ns: 1_700_000_000_000_000_500,
            version: 2,
            cancel_reason: reason.into(),
            ..Default::default()
        }
    }

    fn assert_zero_qty(qty: Option<&crate::Quantity>, symbol_id: Option<u32>) {
        let qty = qty.expect("a wire 0 decodes as a zero quantity, not as absent");
        assert_eq!(qty.as_scaled(), 0);
        assert_eq!(qty.symbol_id(), symbol_id);
    }

    #[test]
    fn order_from_proto_reads_zero_orig_qty_after_stp_decrement() {
        use crate::proto::orders::v1::CancelReason;

        let msg = canceled_unfilled(CancelReason::StpDecrement);
        assert_eq!(
            msg.submitted_max_quote_debit_scaled, None,
            "base-quantity order"
        );
        let order = order_from_proto(&msg).unwrap();
        assert_eq!(order.status, "canceled");
        assert_eq!(order.cancel_reason.as_deref(), Some("stp_decrement"));
        assert_zero_qty(order.orig_qty.as_ref(), Some(3));
        assert_zero_qty(order.cum_qty.as_ref(), Some(3));
        assert_zero_qty(order.leaves_qty.as_ref(), Some(3));
    }

    #[test]
    fn order_from_proto_keeps_positive_orig_qty_of_quote_sized_buy_after_stp_decrement() {
        use crate::proto::orders::v1::CancelReason;

        // Self-trade prevention does not reduce a BUY sized in quote: its
        // original quantity stays above 0 with no fill.
        let order = order_from_proto(&ProtoOrder {
            order_type: OrderType::Market.into(),
            time_in_force: TimeInForce::Ioc.into(),
            orig_qty_scaled: 2940,
            submitted_max_quote_debit_scaled: Some(6_000_000_000),
            ..canceled_unfilled(CancelReason::StpDecrement)
        })
        .unwrap();
        assert_eq!(order.cancel_reason.as_deref(), Some("stp_decrement"));
        assert_eq!(
            order.orig_qty.as_ref().map(crate::Quantity::as_scaled),
            Some(2940)
        );
        assert_zero_qty(order.cum_qty.as_ref(), Some(3));
    }

    #[test]
    fn order_from_proto_reads_zero_orig_qty_after_modify_to_filled() {
        use crate::proto::orders::v1::CancelReason;

        let order = order_from_proto(&canceled_unfilled(CancelReason::QtyAtOrBelowFilled)).unwrap();
        assert_eq!(order.status, "canceled");
        assert_eq!(
            order.cancel_reason.as_deref(),
            Some("qty_at_or_below_filled")
        );
        assert_zero_qty(order.orig_qty.as_ref(), Some(3));
        assert_zero_qty(order.cum_qty.as_ref(), Some(3));
    }

    /// ConnectRPC JSON omits a quantity of 0, which proto3 reads as 0: an
    /// omitted `origQtyScaled` decodes as a zero quantity, as the binary
    /// encoding does.
    #[test]
    fn order_from_proto_reads_omitted_json_orig_qty_as_zero() {
        let json = r#"{
            "orderId": "51",
            "symbolId": 3,
            "side": "BUY",
            "status": "CANCELED",
            "orderType": "LIMIT",
            "timeInForce": "GTC",
            "priceTicks": "5000",
            "createdTsNs": "1700000000000000000",
            "terminalTsNs": "1700000000000000500",
            "version": "2",
            "cancelReason": "CANCEL_REASON_STP_DECREMENT"
        }"#;
        let msg: ProtoOrder = serde_json::from_str(json).unwrap();
        assert_eq!(
            msg,
            canceled_unfilled(crate::proto::orders::v1::CancelReason::StpDecrement)
        );
        let order = order_from_proto(&msg).unwrap();
        assert_zero_qty(order.orig_qty.as_ref(), Some(3));
        assert_zero_qty(order.cum_qty.as_ref(), Some(3));
        assert_zero_qty(order.leaves_qty.as_ref(), Some(3));
        let from_bytes = order_from_proto(
            &<ProtoOrder as buffa::Message>::decode_from_slice(&buffa::Message::encode_to_vec(
                &msg,
            ))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(from_bytes, order);
    }

    #[test]
    fn order_from_proto_refuses_a_negative_quantity() {
        for (field, msg) in [
            (
                "Order.orig_qty_scaled",
                ProtoOrder {
                    orig_qty_scaled: -1,
                    ..order_with_id()
                },
            ),
            (
                "Order.cum_qty_scaled",
                ProtoOrder {
                    cum_qty_scaled: -1,
                    ..order_with_id()
                },
            ),
            (
                "Order.leaves_qty_scaled",
                ProtoOrder {
                    leaves_qty_scaled: -1,
                    ..order_with_id()
                },
            ),
        ] {
            match order_from_proto(&msg) {
                Err(Error::ResponseContract { context, message }) => {
                    assert_eq!(
                        (context.as_str(), message.as_str()),
                        (field, "negative quantity -1")
                    );
                }
                other => panic!("{field}: want Error::ResponseContract, got {other:?}"),
            }
        }
    }

    /// Each reply's own negative quantity path, inside an otherwise valid
    /// reply: a user trade, a create, a preview and a batch create item.
    #[test]
    fn replies_refuse_a_negative_quantity_naming_the_field() {
        use crate::proto::orders::v1::{
            BatchCreateAccepted, BatchCreateResultItem as ProtoItem, CreateOrderResponse,
            batch_create_result_item,
        };
        use buffa_types::google::protobuf::Timestamp;

        fn contract<T: std::fmt::Debug>(result: Result<T>) -> (String, String) {
            match result {
                Err(Error::ResponseContract { context, message }) => (context, message),
                other => panic!("want Error::ResponseContract, got {other:?}"),
            }
        }
        let want =
            |field: &str, scaled: i64| (field.to_owned(), format!("negative quantity {scaled}"));

        let trade = ProtoUserTrade {
            order_id: 1,
            match_id: 2,
            symbol_id: 3,
            price_ticks: 5000,
            qty_scaled: 4,
            ..Default::default()
        };
        user_trade_from_proto(&trade).unwrap();
        assert_eq!(
            contract(user_trade_from_proto(&ProtoUserTrade {
                qty_scaled: -5,
                ..trade
            })),
            want("UserTrade.qty_scaled", -5)
        );

        let create = |qty| CreateOrderResponse {
            order_id: 42,
            resolved_base_qty_scaled: qty,
            ..Default::default()
        };
        order_mutation_from_create(&create(6)).unwrap();
        assert_eq!(
            contract(order_mutation_from_create(&create(-6))),
            want("CreateOrderResponse.resolved_base_qty_scaled", -6)
        );

        let preview = |qty| PreviewOrderResponse {
            admissible: Some(true),
            resolved_base_qty_scaled: Some(qty),
            evaluated_at: Timestamp {
                seconds: 1,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let zero = preview_order_from_proto(&preview(0), 8, "BTC-USDT", Some(3)).unwrap();
        assert_eq!(zero.resolved_base_qty.map(|q| q.as_scaled()), Some(0));
        assert_eq!(
            contract(preview_order_from_proto(
                &preview(-8),
                8,
                "BTC-USDT",
                Some(3)
            )),
            want("PreviewOrderResponse.resolved_base_qty_scaled", -8)
        );

        let batch = |qty| BatchCreateOrdersResponse {
            results: vec![ProtoItem {
                client_order_id: "a".into(),
                outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
                    BatchCreateAccepted {
                        order_id: 9,
                        resolved_base_qty_scaled: qty,
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            }],
            accepted_count: 1,
            ..Default::default()
        };
        batch_create_from_proto(&batch(5)).unwrap();
        assert_eq!(
            contract(batch_create_from_proto(&batch(-9))),
            want(
                "BatchCreateResultItem.accepted.resolved_base_qty_scaled",
                -9
            )
        );
    }

    fn order_with_id() -> ProtoOrder {
        ProtoOrder {
            order_id: 1,
            symbol_id: 3,
            ..Default::default()
        }
    }

    #[test]
    fn order_from_proto_reads_zero_orig_qty_of_refused_batch_replacement() {
        use crate::proto::orders::v1::ErrorCode;

        // `GetOrder` of a batch replacement refused as it applied: no order
        // terms, 0 placeholders for its quantities and prices.
        let order = order_from_proto(&ProtoOrder {
            order_id: 52,
            status: OrderStatus::Rejected.into(),
            reject_reason: ErrorCode::ModifyApplyExpired.into(),
            batch_request_id: 77,
            version: 1,
            created_ts_ns: 1_700_000_000_000_000_000,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(order.status, "rejected");
        assert_eq!(order.symbol_id, None);
        assert_zero_qty(order.orig_qty.as_ref(), None);
        assert_zero_qty(order.cum_qty.as_ref(), None);
        assert_eq!(order.price, None);
    }

    #[test]
    fn order_from_proto_reads_exact_execution_totals() {
        use crate::proto::orders::v1::{FeeAsset as ProtoFeeAsset, OrderFeeTotal as ProtoFeeTotal};
        use rust_decimal::Decimal;
        use std::str::FromStr;

        let dec = |s: &str| Decimal::from_str(s).unwrap();
        // The quote-amount buy of the contract note: 0.04148504 bought for
        // 3215.5809531728 quote plus a 0.96467428595184 quote fee.
        let proto = ProtoOrder {
            order_id: 9,
            symbol_id: 7,
            side: Side::Buy.into(),
            cum_qty_scaled: 4_148_504,
            fee_asset: ProtoFeeAsset::QUOTE.into(),
            submitted_max_quote_debit_scaled: Some(6_000_000_000),
            avg_price_e18: U128 {
                hi: 0,
                lo: 2_908_714_285_714,
                ..Default::default()
            }
            .into(),
            cum_notional: U128 {
                hi: 17,
                lo: 7_963_446_064_217_622_528,
                ..Default::default()
            }
            .into(),
            fee_total: ProtoFeeTotal {
                amount_e18: U128 {
                    hi: 0,
                    lo: 964_674_285_951_840_000,
                    ..Default::default()
                }
                .into(),
                is_rebate: false,
                qty_scaled: 4_148_504,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let order = order_from_proto(&proto).unwrap();
        assert_eq!(order.avg_price_e18, "2908714285714");
        assert_eq!(order.avg_price(), Some(dec("0.000002908714285714")));
        assert_eq!(order.cum_notional, "321558095317280000000");
        assert_eq!(order.cum_quote(8), Some(dec("3215.5809531728")));
        let fee = order.fee_total.as_ref().expect("fee total");
        assert_eq!(fee.amount(), Some(dec("0.96467428595184")));
        assert!(!fee.is_rebate);
        assert_eq!(
            fee.qty.as_ref().map(crate::Quantity::as_scaled),
            Some(4_148_504)
        );
        assert_eq!(order.quote_used(8), Some(dec("3216.54562745875184")));
        assert_eq!(order.quote_unspent(8, 6), Some(dec("2783.45437254124816")));

        // A rebate is credited; a base fee comes out of the base received.
        let mut rebate = order.clone();
        rebate.fee_total.as_mut().unwrap().is_rebate = true;
        assert_eq!(rebate.quote_used(8), Some(dec("3214.61627888684816")));
        let mut base_fee = order.clone();
        base_fee.fee_asset = Some("base".into());
        assert_eq!(base_fee.quote_used(8), Some(dec("3215.5809531728")));
        let mut unknown_fee = order.clone();
        unknown_fee.fee_asset = Some("UNKNOWN(9)".into());
        assert_eq!(unknown_fee.quote_used(8), None);

        // Until the fee of every fill is recorded the total trails cum_qty.
        let mut trailing = proto.clone();
        trailing.fee_total.get_or_insert_default().qty_scaled = 4_000_000;
        let trailing = order_from_proto(&trailing).unwrap();
        assert_eq!(trailing.quote_used(8), None);
        assert_eq!(trailing.quote_unspent(8, 6), None);
        // Open-order reads and stream updates carry no fee total.
        let mut open = proto.clone();
        open.fee_total = Default::default();
        let open = order_from_proto(&open).unwrap();
        assert!(open.fee_total.is_none());
        assert_eq!(open.quote_used(8), None);
        assert_eq!(open.cum_quote(8), Some(dec("3215.5809531728")));

        // No fills: every total reads zero.
        let unfilled = order_from_proto(&ProtoOrder {
            order_id: 10,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            (
                unfilled.avg_price_e18.as_str(),
                unfilled.cum_notional.as_str()
            ),
            ("0", "0")
        );
        assert_eq!(unfilled.avg_price(), Some(Decimal::ZERO));
        assert_eq!(unfilled.cum_quote(8), Some(Decimal::ZERO));
        // A base-sized order has no quote amount to leave unspent.
        assert_eq!(unfilled.quote_unspent(8, 6), None);
    }

    #[test]
    fn quote_totals_are_exact_or_none_never_rounded() {
        use rust_decimal::Decimal;
        use std::str::FromStr;

        let order = |cum_notional: &str, fee_e18: &str, submitted: Option<i64>| Order {
            fee_asset: Some("quote".into()),
            cum_notional: cum_notional.into(),
            submitted_max_quote_debit_scaled: submitted,
            fee_total: Some(OrderFeeTotal {
                amount_e18: fee_e18.into(),
                is_rebate: false,
                qty: Some(decode_qty_scaled_allow_zero(5, None, None, None, "test").unwrap()),
            }),
            cum_qty: Some(decode_qty_scaled_allow_zero(5, None, None, None, "test").unwrap()),
            ..order_from_proto(&ProtoOrder {
                order_id: 1,
                ..Default::default()
            })
            .unwrap()
        };
        // At base scale 18, 70.000000000000000000000000001 + 10 needs 29
        // digits, more than a Decimal holds: no total rather than a rounded one.
        let wide = order(
            "70000000000000000000000000001",
            "10000000000000000000",
            Some(100_000_000),
        );
        assert_eq!(
            wide.cum_quote(18),
            Some(Decimal::from_str("70.000000000000000000000000001").unwrap())
        );
        assert_eq!(wide.quote_used(18), None);
        // What is left of 100 still fits, so it is exact.
        assert_eq!(
            wide.quote_unspent(18, 6),
            Some(Decimal::from_str("19.999999999999999999999999999").unwrap())
        );
        // When neither fits, no unspent amount either.
        let wider = order(
            "70000000000000000000000000001",
            "10000000000000000000",
            Some(i64::MAX),
        );
        assert_eq!(wider.quote_unspent(18, 6), None);

        // Every digit kept when the exact result fits.
        let exact = order(
            "1234567890123456789012345678",
            "1",
            Some(200_000_000_000_000),
        );
        assert_eq!(
            exact.quote_used(10),
            Some(Decimal::from_str("123456789.0123456789012345688").unwrap())
        );
        assert_eq!(
            exact.quote_unspent(10, 6),
            Some(Decimal::from_str("76543210.9876543210987654312").unwrap())
        );
        // A rebate is subtracted exactly too, even from a notional that alone
        // needs more digits than a Decimal holds.
        let mut rebate = order(
            "100000000000000000000000000001",
            "30000000000000000000",
            Some(100_000_000),
        );
        rebate.fee_total.as_mut().unwrap().is_rebate = true;
        assert_eq!(rebate.cum_quote(18), None);
        assert_eq!(
            rebate.quote_used(18),
            Some(Decimal::from_str("70.000000000000000000000000001").unwrap())
        );
        assert_eq!(
            rebate.quote_unspent(18, 6),
            Some(Decimal::from_str("29.999999999999999999999999999").unwrap())
        );
        // Trailing zeros do not count against the precision.
        let zeros = order("10000000000000000000000000000000000", "0", None);
        assert_eq!(
            zeros.cum_quote(22),
            Some(Decimal::from_str("1000").unwrap())
        );
        assert_eq!(
            zeros.quote_used(22),
            Some(Decimal::from_str("1000").unwrap())
        );
    }

    #[test]
    fn order_from_proto_maps_reject_and_cancel_reasons() {
        use crate::proto::orders::v1::{CancelReason, ErrorCode};

        let order = |status: OrderStatus, edit: fn(&mut ProtoOrder)| {
            let mut msg = ProtoOrder {
                order_id: 1,
                status: status.into(),
                ..Default::default()
            };
            edit(&mut msg);
            let order = order_from_proto(&msg).unwrap();
            (order.reject_reason, order.cancel_reason)
        };
        let some = |value: &str| Some(value.to_owned());

        assert_eq!(
            order(OrderStatus::Rejected, |o| {
                o.reject_reason = ErrorCode::ERROR_CODE_POST_ONLY_CROSS.into();
            }),
            (some("post_only_cross"), None)
        );
        assert_eq!(
            order(OrderStatus::Rejected, |o| {
                o.reject_reason = ErrorCode::ERROR_CODE_ATTACHED_LEGS_EXCEEDED.into();
            }),
            (some("attached_legs_exceeded"), None)
        );
        assert_eq!(
            order(OrderStatus::Canceled, |o| {
                o.cancel_reason = CancelReason::CANCEL_REASON_STP_EXPIRE_MAKER.into();
            }),
            (None, some("stp_expire_maker"))
        );
        assert_eq!(
            order(OrderStatus::Canceled, |o| {
                o.cancel_reason = CancelReason::CANCEL_REASON_SYSTEM.into();
            }),
            (None, some("system"))
        );
        // A market halt cancels every open order of the market (17), and
        // refuses after admission an order that reaches it (reject 56).
        assert_eq!(
            order(OrderStatus::Canceled, |o| {
                o.cancel_reason = CancelReason::CANCEL_REASON_MARKET_HALTED.into();
            }),
            (None, some("market_halted"))
        );
        assert_eq!(
            order(OrderStatus::Rejected, |o| {
                o.reject_reason = ErrorCode::ERROR_CODE_MARKET_HALTED.into();
            }),
            (some("market_halted"), None)
        );
        // An attached exit that fires while its order still rests cancels the
        // order's unfilled rest first (18). 307 names a self-trade prevention
        // block of an attached exit; no request is answered with it.
        assert_eq!(
            order(OrderStatus::Canceled, |o| {
                o.cancel_reason = CancelReason::CANCEL_REASON_ATTACHED_EXIT_FIRED.into();
            }),
            (None, some("attached_exit_fired"))
        );
        assert_eq!(
            order(OrderStatus::Rejected, |o| {
                o.reject_reason = ErrorCode::ERROR_CODE_SELF_TRADE_PREVENTED.into();
            }),
            (some("self_trade_prevented"), None)
        );
        // Every SDK spells a reason the same way: the short lowercase label.
        assert_eq!(
            order(OrderStatus::Canceled, |o| {
                o.cancel_reason = CancelReason::CANCEL_REASON_STP_DECREMENT.into();
            }),
            (None, some("stp_decrement"))
        );
        assert_eq!(
            order(OrderStatus::Canceled, |o| {
                o.cancel_reason = CancelReason::CANCEL_REASON_USER_REQUEST.into();
            }),
            (None, some("user_request"))
        );
        assert_eq!(
            order(OrderStatus::Rejected, |o| {
                o.reject_reason = ErrorCode::ERROR_CODE_PEG_LIMIT_VIOLATION.into();
            }),
            (some("peg_limit_violation"), None)
        );
        // Unknown values keep their number, as before.
        assert_eq!(
            order(OrderStatus::Rejected, |o| {
                o.reject_reason = buffa::EnumValue::from(999);
            }),
            (some("UNKNOWN_ERROR_CODE(999)"), None)
        );
        assert_eq!(
            order(OrderStatus::Canceled, |o| {
                o.cancel_reason = buffa::EnumValue::from(998);
            }),
            (None, some("UNKNOWN(998)"))
        );
        // Unset (and so every status before this contract) is `None`.
        assert_eq!(order(OrderStatus::Working, |_| {}), (None, None));
        assert_eq!(order(OrderStatus::Canceled, |_| {}), (None, None));
    }

    #[test]
    fn order_from_proto_maps_self_trade_prevention_mode() {
        use crate::proto::orders::v1::SelfTradePreventionMode;

        let mode = |value: buffa::EnumValue<SelfTradePreventionMode>| {
            order_from_proto(&ProtoOrder {
                order_id: 1,
                self_trade_prevention_mode: value,
                ..Default::default()
            })
            .unwrap()
            .self_trade_prevention_mode
            .unwrap_or_default()
        };
        assert_eq!(
            mode(SelfTradePreventionMode::ExpireTaker.into()),
            "expire_taker"
        );
        assert_eq!(
            mode(SelfTradePreventionMode::ExpireMaker.into()),
            "expire_maker"
        );
        assert_eq!(
            mode(SelfTradePreventionMode::ExpireBoth.into()),
            "expire_both"
        );
        assert_eq!(
            mode(SelfTradePreventionMode::SelfTradePreventionModeUnspecified.into()),
            ""
        );
        // A mode newer than this SDK keeps its number instead of failing.
        assert_eq!(mode(buffa::EnumValue::from(212)), "UNKNOWN(212)");
    }

    #[test]
    fn order_from_proto_maps_gtd_expire_at() {
        let msg = ProtoOrder {
            order_id: 42,
            symbol_id: 3,
            time_in_force: TimeInForce::Gtd.into(),
            expire_at: buffa_types::google::protobuf::Timestamp {
                seconds: 1_700_000_000,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let order = order_from_proto(&msg).unwrap();
        assert_eq!(order.tif.as_deref(), Some("gtd"));
        assert_eq!(order.expire_at.as_deref(), Some("2023-11-14T22:13:20Z"));
    }

    // The expiry is the exact second and nanoseconds sent, also in the last
    // nanoseconds of a second, where a float conversion rounds up a second.
    #[test]
    fn order_expire_at_keeps_the_last_nanoseconds_of_a_second() {
        for (nanos, want) in [
            (999_999_999, "2026-11-13T18:00:00.999999999Z"),
            (999_999_404, "2026-11-13T18:00:00.999999404Z"),
            (999_999_403, "2026-11-13T18:00:00.999999403Z"),
            (123_456_789, "2026-11-13T18:00:00.123456789Z"),
            (0, "2026-11-13T18:00:00Z"),
        ] {
            let msg = ProtoOrder {
                order_id: 42,
                symbol_id: 1,
                time_in_force: TimeInForce::Gtd.into(),
                expire_at: buffa_types::google::protobuf::Timestamp {
                    seconds: 1_794_592_800,
                    nanos,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            };
            let decoded = <ProtoOrder as buffa::Message>::decode_from_slice(
                &buffa::Message::encode_to_vec(&msg),
            )
            .unwrap();
            let order = order_from_proto(&decoded).unwrap();
            assert_eq!(order.expire_at.as_deref(), Some(want), "nanos {nanos}");
        }
    }

    #[test]
    fn order_orig_qty_is_current_accepted_total() {
        let before = order_from_proto(&ProtoOrder {
            orig_qty_scaled: 100,
            leaves_qty_scaled: 100,
            ..Default::default()
        })
        .unwrap();
        let after = order_from_proto(&ProtoOrder {
            orig_qty_scaled: 150,
            leaves_qty_scaled: 150,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(before.orig_qty.as_ref().unwrap().as_scaled(), 100);
        assert_eq!(after.orig_qty.as_ref().unwrap().as_scaled(), 150);
    }

    #[test]
    fn order_and_trade_decoders_accept_millisecond_shaped_ts_ns() {
        let order = order_from_proto(&ProtoOrder {
            created_ts_ns: 1_700_000_000_000,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(order.created_ts_ns, "1700000000000");

        let trade = user_trade_from_proto(&ProtoUserTrade {
            ts_ns: 1_700_000_000_000,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(trade.ts_ns, "1700000000000");
    }

    /// A fill of an order placed for an integrator names the integrator's
    /// main account and its fee, exactly, in 18-decimal units of `fee_asset`,
    /// beside the trading fee; a fill without one reads `None` and "0".
    #[test]
    fn user_trade_reads_the_integrator_and_its_fee() {
        let trade = user_trade_from_proto(&ProtoUserTrade {
            fee_amount_e18: U128 {
                hi: 0,
                lo: 2_500_000_000_000_000,
                ..Default::default()
            }
            .into(),
            integrator_id: Some(77),
            integrator_fee_amount_e18: U128 {
                hi: 1,
                lo: 5,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(trade.integrator_id, Some(pid(IdKind::Account, 77)));
        assert_eq!(trade.integrator_fee_amount_e18, "18446744073709551621");
        assert_eq!(trade.fee_amount_e18, "2500000000000000");

        let plain = user_trade_from_proto(&ProtoUserTrade::default()).unwrap();
        assert_eq!(plain.integrator_id, None);
        assert_eq!(plain.integrator_fee_amount_e18, "0");
    }

    #[test]
    #[allow(deprecated)]
    fn order_from_proto_maps_attached_risk_policy() {
        use crate::models::{CreateOrderType, TrailingDistance};
        use crate::proto::orders::v1::{
            AttachedRisk as ProtoAttachedRisk, AttachedRiskTakeProfit, AttachedRiskTrailingStop,
            RiskExecution, RiskLimitGtc, TakeProfitPolicy, TrailingStopPolicy, risk_execution,
            trailing_stop_policy,
        };

        let msg = ProtoOrder {
            order_id: 1,
            symbol_id: 1,
            post_only: false,
            attached_risk: ProtoAttachedRisk {
                take_profit: AttachedRiskTakeProfit {
                    policy: TakeProfitPolicy {
                        trigger_price_ticks: 6000,
                        child: RiskExecution {
                            execution: Some(risk_execution::Execution::MarketIoc(Box::default())),
                            ..Default::default()
                        }
                        .into(),
                        trigger_price_source: TriggerPriceSource::IndexPrice.into(),
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                }
                .into(),
                trailing_stop: AttachedRiskTrailingStop {
                    policy: TrailingStopPolicy {
                        activation_price_ticks: 5500,
                        trailing_distance: Some(
                            trailing_stop_policy::TrailingDistance::TrailingDistanceBps(25),
                        ),
                        max_slippage: Some(trailing_stop_policy::MaxSlippage::MaxSlippageTicks(10)),
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                }
                .into(),
                oco: true,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let order = order_from_proto(&msg).unwrap();
        let risk = order.attached_risk.expect("attached_risk");
        assert!(risk.oco);
        let tp = risk.take_profit.expect("take_profit");
        assert_eq!(tp.trigger_price.as_ref().unwrap().as_ticks(), 6000);
        assert_eq!(
            tp.trigger_price_source,
            Some(TriggerPriceSourceKind::IndexPrice)
        );
        assert_eq!(tp.order_type, Some(CreateOrderType::Market));
        assert!(tp.limit_price.is_none());
        assert!(risk.stop_loss.is_none());
        let trailing = risk.trailing_stop.expect("trailing_stop");
        assert_eq!(trailing.distance, Some(TrailingDistance::Bps(25)));
        assert_eq!(
            trailing.max_slippage,
            Some(crate::models::MaxSlippage::Ticks(10))
        );
        assert_eq!(trailing.activation_price.as_ref().unwrap().as_ticks(), 5500);
        // Unspecified watches the last trade price.
        assert!(trailing.trigger_price_source.is_none());
        assert!(trailing.order_type.is_none());

        // A policy-only trailing wrapper with no usable distance is omitted.
        let missing_distance = ProtoOrder {
            order_id: 3,
            symbol_id: 1,
            attached_risk: ProtoAttachedRisk {
                trailing_stop: AttachedRiskTrailingStop {
                    policy: TrailingStopPolicy {
                        activation_price_ticks: 5500,
                        trailing_distance: None,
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
        };
        assert!(
            order_from_proto(&missing_distance)
                .unwrap()
                .attached_risk
                .is_none()
        );

        // A LIMIT stop-loss child projects order_type=limit with its limit price.
        let sl_msg = ProtoOrder {
            order_id: 2,
            symbol_id: 1,
            attached_risk: ProtoAttachedRisk {
                stop_loss: crate::proto::orders::v1::AttachedRiskStopLoss {
                    policy: crate::proto::orders::v1::StopLossPolicy {
                        trigger_price_ticks: 4900,
                        child: RiskExecution {
                            execution: Some(risk_execution::Execution::LimitGtc(Box::new(
                                RiskLimitGtc {
                                    price_ticks: 4890,
                                    ..Default::default()
                                },
                            ))),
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
            }
            .into(),
            ..Default::default()
        };
        let sl = order_from_proto(&sl_msg)
            .unwrap()
            .attached_risk
            .expect("attached_risk")
            .stop_loss
            .expect("stop_loss");
        assert_eq!(sl.trigger_price.as_ref().unwrap().as_ticks(), 4900);
        assert_eq!(sl.order_type, Some(CreateOrderType::Limit));
        assert_eq!(sl.limit_price.as_ref().unwrap().as_ticks(), 4890);
    }

    #[test]
    fn unusable_policy_only_take_profit_is_omitted() {
        use crate::proto::orders::v1::{AttachedRiskTakeProfit, TakeProfitPolicy};

        let order = order_from_proto(&ProtoOrder {
            order_id: 1,
            attached_risk: ProtoAttachedRisk {
                take_profit: AttachedRiskTakeProfit {
                    policy: TakeProfitPolicy {
                        trigger_price_ticks: 0,
                        ..Default::default()
                    }
                    .into(),
                    state: ProtoAttachedRiskLegState::default().into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .unwrap();
        assert!(
            order.attached_risk.is_none(),
            "zero-price policy without state must not create attached_risk"
        );
    }

    #[test]
    fn unusable_policy_only_stop_loss_is_omitted() {
        use crate::proto::orders::v1::{AttachedRiskStopLoss, StopLossPolicy};

        let order = order_from_proto(&ProtoOrder {
            order_id: 1,
            attached_risk: ProtoAttachedRisk {
                stop_loss: AttachedRiskStopLoss {
                    policy: StopLossPolicy {
                        trigger_price_ticks: 0,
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
        assert!(
            order.attached_risk.is_none(),
            "zero-price policy without state must not create attached_risk"
        );
    }

    #[test]
    fn unusable_policy_only_trailing_distance_is_omitted() {
        use crate::proto::orders::v1::{AttachedRiskTrailingStop, TrailingStopPolicy};

        for distance in [
            None,
            Some(trailing_stop_policy::TrailingDistance::TrailingDistanceTicks(0)),
            Some(trailing_stop_policy::TrailingDistance::TrailingDistanceTicks(-1)),
            Some(trailing_stop_policy::TrailingDistance::TrailingDistanceBps(
                0,
            )),
            Some(trailing_stop_policy::TrailingDistance::TrailingDistanceBps(
                -1,
            )),
        ] {
            let order = order_from_proto(&ProtoOrder {
                order_id: 1,
                attached_risk: ProtoAttachedRisk {
                    trailing_stop: AttachedRiskTrailingStop {
                        policy: TrailingStopPolicy {
                            trailing_distance: distance,
                            ..Default::default()
                        }
                        .into(),
                        state: ProtoAttachedRiskLegState::default().into(),
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            })
            .unwrap();
            assert!(
                order.attached_risk.is_none(),
                "missing/nonpositive distance without state must not create attached_risk"
            );
        }
    }

    #[test]
    fn attached_risk_preserves_each_leg_runtime_state_and_legacy_stop() {
        use crate::proto::orders::v1::attached_risk_leg_state::Status;
        use crate::proto::orders::v1::{
            AttachedRiskLegState, AttachedRiskStopLoss, AttachedRiskTakeProfit,
            AttachedRiskTrailingStop, RiskExecution, StopLossPolicy, TakeProfitPolicy,
            TrailingStopPolicy, risk_execution, trailing_stop_policy,
        };

        let state = |status, armed_ts_ns, terminal_ts_ns, trigger_id, child_order_id| {
            AttachedRiskLegState {
                status,
                armed_ts_ns,
                terminal_ts_ns,
                trigger_id: Some(trigger_id),
                child_order_id: Some(child_order_id),
                ..Default::default()
            }
        };
        let msg = ProtoOrder {
            order_id: 1,
            symbol_id: 1,
            attached_risk: ProtoAttachedRisk {
                take_profit: AttachedRiskTakeProfit {
                    policy: TakeProfitPolicy {
                        trigger_price_ticks: 6_000,
                        child: RiskExecution {
                            execution: Some(risk_execution::Execution::MarketIoc(Box::default())),
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    }
                    .into(),
                    state: state(Status::Completed.into(), 101, 201, 41, 51).into(),
                    ..Default::default()
                }
                .into(),
                stop_loss: AttachedRiskStopLoss {
                    policy: StopLossPolicy {
                        trigger_price_ticks: 4_900,
                        child: RiskExecution {
                            execution: Some(risk_execution::Execution::MarketIoc(Box::default())),
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    }
                    .into(),
                    state: state(Status::Armed.into(), 102, 0, 42, 52).into(),
                    ..Default::default()
                }
                .into(),
                // Legacy/malformed responses can contain both stop variants.
                trailing_stop: AttachedRiskTrailingStop {
                    policy: TrailingStopPolicy {
                        trailing_distance: Some(
                            trailing_stop_policy::TrailingDistance::TrailingDistanceBps(25),
                        ),
                        ..Default::default()
                    }
                    .into(),
                    state: state(Status::Failed.into(), 103, 203, 43, 53).into(),
                    ..Default::default()
                }
                .into(),
                oco: true,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };

        let risk = order_from_proto(&msg)
            .unwrap()
            .attached_risk
            .expect("attached risk");
        assert!(
            risk.stop_loss.is_some(),
            "a legacy stop-loss must not be hidden when trailing is also present"
        );
        assert!(risk.trailing_stop.is_some());
        let rendered = format!("{risk:?}");
        for expected in [
            "status: \"completed\"",
            "armed_ts_ns: \"101\"",
            "terminal_ts_ns: \"201\"",
            &format!("trigger_id: Some(\"{}\")", pid(IdKind::Trigger, 41)),
            &format!("child_order_id: Some(\"{}\")", pid(IdKind::Order, 51)),
            "status: \"armed\"",
            "armed_ts_ns: \"102\"",
            "status: \"failed\"",
            "terminal_ts_ns: \"203\"",
        ] {
            assert!(
                rendered.contains(expected),
                "decoded attached-risk state missing {expected:?}: {rendered}"
            );
        }
    }

    fn state_only_fixture(
        status: crate::proto::orders::v1::attached_risk_leg_state::Status,
        trigger_id: u64,
        child_order_id: u64,
    ) -> crate::proto::orders::v1::AttachedRiskLegState {
        crate::proto::orders::v1::AttachedRiskLegState {
            status: status.into(),
            armed_ts_ns: 1_700_000_000_000_000_101,
            terminal_ts_ns: 1_700_000_000_000_000_202,
            trigger_id: Some(trigger_id),
            child_order_id: Some(child_order_id),
            ..Default::default()
        }
    }

    fn assert_state_only_fields(
        state: &AttachedRiskLegState,
        status: &str,
        trigger_id: u64,
        child_order_id: u64,
    ) {
        assert_eq!(state.status, status);
        assert_eq!(state.armed_ts_ns, "1700000000000000101");
        assert_eq!(state.terminal_ts_ns, "1700000000000000202");
        assert_eq!(
            state.trigger_id.as_deref(),
            Some(pid(IdKind::Trigger, trigger_id).as_str())
        );
        assert_eq!(
            state.child_order_id.as_deref(),
            Some(pid(IdKind::Order, child_order_id).as_str())
        );
    }

    #[test]
    fn state_only_attached_risk_take_profit_remains_representable() {
        use crate::proto::orders::v1::attached_risk_leg_state::Status;
        use crate::proto::orders::v1::{AttachedRisk as ProtoRisk, AttachedRiskTakeProfit};

        let order = order_from_proto(&ProtoOrder {
            order_id: 1,
            attached_risk: ProtoRisk {
                take_profit: AttachedRiskTakeProfit {
                    state: state_only_fixture(Status::Completed, 61, 71).into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .unwrap();
        let risk = order
            .attached_risk
            .expect("state-only response must preserve attached_risk");
        let leg = risk
            .take_profit
            .expect("state-only take-profit wrapper must remain visible");
        assert!(leg.trigger_price.is_none());
        assert!(leg.order_type.is_none());
        assert!(leg.limit_price.is_none());
        assert_state_only_fields(
            leg.state.as_ref().expect("take-profit state"),
            "completed",
            61,
            71,
        );
    }

    #[test]
    fn state_only_attached_risk_stop_loss_remains_representable() {
        use crate::proto::orders::v1::attached_risk_leg_state::Status;
        use crate::proto::orders::v1::{AttachedRisk as ProtoRisk, AttachedRiskStopLoss};

        let order = order_from_proto(&ProtoOrder {
            order_id: 1,
            attached_risk: ProtoRisk {
                stop_loss: AttachedRiskStopLoss {
                    state: state_only_fixture(Status::Armed, 62, 72).into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .unwrap();
        let risk = order
            .attached_risk
            .expect("state-only response must preserve attached_risk");
        let leg = risk
            .stop_loss
            .expect("state-only stop-loss wrapper must remain visible");
        assert!(leg.trigger_price.is_none());
        assert!(leg.order_type.is_none());
        assert!(leg.limit_price.is_none());
        assert_state_only_fields(
            leg.state.as_ref().expect("stop-loss state"),
            "armed",
            62,
            72,
        );
    }

    #[test]
    fn state_only_attached_risk_trailing_remains_representable() {
        use crate::proto::orders::v1::attached_risk_leg_state::Status;
        use crate::proto::orders::v1::{AttachedRisk as ProtoRisk, AttachedRiskTrailingStop};

        let order = order_from_proto(&ProtoOrder {
            order_id: 1,
            attached_risk: ProtoRisk {
                trailing_stop: AttachedRiskTrailingStop {
                    state: state_only_fixture(Status::Failed, 63, 73).into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .unwrap();
        let risk = order
            .attached_risk
            .expect("state-only response must preserve attached_risk");
        let leg = risk
            .trailing_stop
            .expect("state-only trailing wrapper must remain visible");
        assert!(leg.distance.is_none());
        assert!(leg.activation_price.is_none());
        assert!(leg.max_slippage.is_none());
        assert_state_only_fields(
            leg.state.as_ref().expect("trailing state"),
            "failed",
            63,
            73,
        );
    }

    #[test]
    fn not_configured_attached_risk_legs_are_omitted() {
        use crate::proto::orders::v1::attached_risk_leg_state::Status;
        use crate::proto::orders::v1::{
            AttachedRisk as ProtoRisk, AttachedRiskLegState as ProtoState, AttachedRiskStopLoss,
            AttachedRiskTakeProfit, AttachedRiskTrailingStop, RiskExecution, TakeProfitPolicy,
        };

        let not_configured = || ProtoState {
            status: Status::NotConfigured.into(),
            ..Default::default()
        };
        let order = order_from_proto(&ProtoOrder {
            order_id: 1,
            attached_risk: ProtoRisk {
                take_profit: AttachedRiskTakeProfit {
                    policy: TakeProfitPolicy {
                        trigger_price_ticks: 2_000_000_000_000,
                        child: RiskExecution {
                            execution: Some(
                                crate::proto::orders::v1::risk_execution::Execution::MarketIoc(
                                    Box::default(),
                                ),
                            ),
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    }
                    .into(),
                    state: ProtoState {
                        status: Status::Created.into(),
                        trigger_id: Some(5_584_097_434_927_106),
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                }
                .into(),
                stop_loss: AttachedRiskStopLoss {
                    state: not_configured().into(),
                    ..Default::default()
                }
                .into(),
                trailing_stop: AttachedRiskTrailingStop {
                    state: not_configured().into(),
                    ..Default::default()
                }
                .into(),
                oco: true,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .unwrap();
        let risk = order.attached_risk.expect("configured take-profit");
        assert!(risk.take_profit.is_some());
        assert!(risk.stop_loss.is_none(), "stop_loss: {:?}", risk.stop_loss);
        assert!(
            risk.trailing_stop.is_none(),
            "trailing_stop: {:?}",
            risk.trailing_stop
        );

        let only_unconfigured = order_from_proto(&ProtoOrder {
            order_id: 2,
            attached_risk: ProtoRisk {
                trailing_stop: AttachedRiskTrailingStop {
                    state: not_configured().into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .unwrap();
        assert!(only_unconfigured.attached_risk.is_none());
    }

    #[test]
    fn filled_order_preserves_zero_leaves_and_cum_qty() {
        let msg = ProtoOrder {
            order_id: 1,
            symbol_id: 1,
            orig_qty_scaled: 100,
            cum_qty_scaled: 100,
            leaves_qty_scaled: 0,
            ..Default::default()
        };
        let order = order_from_proto(&msg).unwrap();
        assert_eq!(order.cum_qty.as_ref().map(|q| q.as_scaled()), Some(100));
        assert_eq!(order.leaves_qty.as_ref().map(|q| q.as_scaled()), Some(0));
    }

    #[test]
    fn orders_list_from_open_proto() {
        let msg = GetOpenOrdersResponse {
            orders: vec![ProtoOrder {
                order_id: 1,
                symbol_id: 1,
                side: Side::Sell.into(),
                ..Default::default()
            }],
            next_page_token: "tok".into(),
            ..Default::default()
        };
        let result = orders_list_from_open(&msg).unwrap();
        assert_eq!(result.orders.len(), 1);
        assert_eq!(result.next_page_token, "tok");
        assert_eq!(result.orders[0].side.as_deref(), Some("sell"));
    }

    #[test]
    fn get_order_includes_trades() {
        let msg = GetOrderResponse {
            order: ProtoOrder {
                order_id: 7,
                symbol_id: 2,
                ..Default::default()
            }
            .into(),
            trades: vec![ProtoUserTrade {
                symbol_id: 2,
                match_id: 99,
                order_id: 7,
                side: Side::Buy.into(),
                fee_amount_e18: crate::proto::polyester::r#type::v1::U128 {
                    hi: 0,
                    lo: 5,
                    ..Default::default()
                }
                .into(),
                fee_asset: crate::proto::orders::v1::FeeAsset::Base.into(),
                referral_share_amount_e18: crate::proto::polyester::r#type::v1::U128 {
                    hi: 0,
                    lo: 2,
                    ..Default::default()
                }
                .into(),
                fee_is_rebate: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let result = get_order_from_proto(&msg).unwrap();
        assert_eq!(
            result.order.as_ref().unwrap().order_id,
            pid(IdKind::Order, 7)
        );
        assert_eq!(result.trades.len(), 1);
        assert_eq!(result.trades[0].match_id, "99");
        assert_eq!(result.trades[0].fee_amount_e18, "5");
        assert_eq!(result.trades[0].fee_asset, "base");
        assert_eq!(result.trades[0].referral_share_amount_e18, "2");
        assert!(result.trades[0].fee_is_rebate);
    }

    #[test]
    fn attached_risk_trigger_price_source_labels() {
        let cases = [
            (
                TriggerPriceSource::TriggerPriceSourceUnspecified.into(),
                None,
            ),
            (
                TriggerPriceSource::LastPrice.into(),
                Some(TriggerPriceSourceKind::LastPrice),
            ),
            (
                TriggerPriceSource::IndexPrice.into(),
                Some(TriggerPriceSourceKind::IndexPrice),
            ),
            (
                TriggerPriceSource::MarkPrice.into(),
                Some(TriggerPriceSourceKind::MarkPrice),
            ),
            (buffa::EnumValue::from(42), None),
        ];
        for (wire, want) in cases {
            assert_eq!(risk_trigger_price_source(wire), want);
        }
    }

    /// Every typed order read (GetOrder, open orders, history and the order
    /// stream) decodes through `order_from_proto`.
    fn order_read_paths(msg: ProtoOrder) -> Vec<(&'static str, Order)> {
        let get = get_order_from_proto(&GetOrderResponse {
            order: Some(msg.clone()).into(),
            ..Default::default()
        })
        .unwrap()
        .order
        .unwrap();
        let open = orders_list_from_open(&GetOpenOrdersResponse {
            orders: vec![msg.clone()],
            ..Default::default()
        })
        .unwrap()
        .orders
        .remove(0);
        let history = orders_list_from_history(&GetOrderHistoryResponse {
            orders: vec![msg.clone()],
            ..Default::default()
        })
        .unwrap()
        .orders
        .remove(0);
        let stream = order_from_proto(&msg).unwrap();
        vec![
            ("get", get),
            ("open orders", open),
            ("history", history),
            ("order stream", stream),
        ]
    }

    /// The scaled value and pair of a decoded `stp_reduced_quantity`.
    fn stp_total(order: &Order) -> Option<(i64, Option<u32>)> {
        order
            .stp_reduced_quantity
            .as_ref()
            .map(|qty| (qty.as_scaled(), qty.symbol_id()))
    }

    /// `stp_reduced_quantity` is a base quantity of the order's pair that
    /// keeps its absence on every read: set, 0 and absent read `Some(n)`,
    /// `Some(0)` and `None`, never 0 for absent, in the binary and
    /// ConnectRPC JSON encodings alike.
    #[test]
    fn order_reads_keep_the_stp_reduced_quantity_and_its_absence() {
        use crate::proto::orders::v1::CancelReason;
        for (wire, want) in [
            (Some(4), Some((4, Some(3)))),
            (Some(0), Some((0, Some(3)))),
            (None, None),
        ] {
            let msg = ProtoOrder {
                stp_reduced_quantity: wire,
                ..canceled_unfilled(CancelReason::StpDecrement)
            };
            for (path, order) in order_read_paths(msg.clone()) {
                assert_eq!(stp_total(&order), want, "{path} {wire:?}");
            }
            let bytes = buffa::Message::encode_to_vec(&msg);
            let back = <ProtoOrder as buffa::Message>::decode_from_slice(&bytes).unwrap();
            assert_eq!(back.stp_reduced_quantity, wire);
            assert_eq!(stp_total(&order_from_proto(&back).unwrap()), want);
        }
        // The pair's base scale reaches it as it reaches `cum_qty`: a BTC
        // order reduced by 0.0025 at scale 8 reads 250_000 at scale 8, the
        // quantity the trading WebSocket's `stp_reduced_qty` names.
        let mut order = order_from_proto(&ProtoOrder {
            stp_reduced_quantity: Some(250_000),
            ..canceled_unfilled(CancelReason::StpDecrement)
        })
        .unwrap();
        attach_order_scale(&mut order, Some(8));
        let total = order.stp_reduced_quantity.as_ref().unwrap();
        assert_eq!(
            (total.as_scaled(), total.scale(), total.domain()),
            (250_000, Some(8), crate::QuantityDomain::OrderBase)
        );
        assert_eq!(total.format(None).unwrap(), "0.0025");
        let mut unknown = order_from_proto(&canceled_unfilled(CancelReason::StpDecrement)).unwrap();
        attach_order_scale(&mut unknown, Some(8));
        assert_eq!(unknown.stp_reduced_quantity, None);
        // ConnectRPC JSON carries the int64 as a string; a present 0 is
        // written, and history recorded before the total leaves the key out.
        for (field, want) in [
            (r#", "stpReducedQuantity": "4""#, Some((4, Some(3)))),
            (r#", "stpReducedQuantity": "0""#, Some((0, Some(3)))),
            ("", None),
        ] {
            let json = format!(r#"{{"orderId": "51", "symbolId": 3, "version": "2"{field}}}"#);
            let msg: ProtoOrder = serde_json::from_str(&json).unwrap();
            assert_eq!(stp_total(&order_from_proto(&msg).unwrap()), want, "{json}");
        }
        // A negative total is refused, as a negative order quantity is.
        let msg = ProtoOrder {
            stp_reduced_quantity: Some(-1),
            ..canceled_unfilled(CancelReason::StpDecrement)
        };
        match order_from_proto(&msg) {
            Err(Error::ResponseContract { context, message }) => assert_eq!(
                (context.as_str(), message.as_str()),
                ("Order.stp_reduced_quantity", "negative quantity -1")
            ),
            other => panic!("want Error::ResponseContract, got {other:?}"),
        }
    }

    type ReadFields = (String, Option<OrderOrigin>, Option<i64>, Option<i64>, i32);

    fn read_fields(order: &Order) -> ReadFields {
        (
            order.terminal_ts_ns.clone(),
            order.origin.clone(),
            order.market_client_ref_price.as_ref().map(|p| p.as_ticks()),
            order.market_max_slippage.as_ref().map(|p| p.as_ticks()),
            order.market_max_slippage_bps,
        )
    }

    #[test]
    fn order_reads_keep_terminal_time_origin_and_market_slippage() {
        use crate::proto::orders::v1::{
            OrderOrigin as ProtoOrigin, OrderOriginScope, OrderTriggerType,
        };
        let cases: Vec<(&str, ProtoOrder, ReadFields)> = vec![
            (
                "filled TWAP child with bps slippage",
                ProtoOrder {
                    order_id: 11,
                    symbol_id: 1,
                    status: OrderStatus::Filled.into(),
                    terminal_ts_ns: 1_700_000_000_250_000_000,
                    origin: Some(ProtoOrigin {
                        scope: OrderOriginScope::StandaloneTrigger.into(),
                        trigger_type: OrderTriggerType::Twap.into(),
                        trigger_id: Some(77),
                        child_seq: 3,
                        ..Default::default()
                    })
                    .into(),
                    market_max_slippage_bps: 100,
                    ..Default::default()
                },
                (
                    "1700000000250000000".into(),
                    Some(OrderOrigin {
                        scope: "standalone_trigger".into(),
                        trigger_type: "twap".into(),
                        trigger_id: pid(IdKind::Trigger, 77),
                        parent_order_id: String::new(),
                        child_seq: 3,
                        swap_id: String::new(),
                    }),
                    None,
                    None,
                    100,
                ),
            ),
            (
                "canceled POV slice",
                ProtoOrder {
                    order_id: 14,
                    symbol_id: 1,
                    status: OrderStatus::Canceled.into(),
                    terminal_ts_ns: 1_700_000_000_500_000_000,
                    origin: Some(ProtoOrigin {
                        scope: OrderOriginScope::StandaloneTrigger.into(),
                        trigger_type: OrderTriggerType::Pov.into(),
                        trigger_id: Some(79),
                        child_seq: 4,
                        ..Default::default()
                    })
                    .into(),
                    ..Default::default()
                },
                (
                    "1700000000500000000".into(),
                    Some(OrderOrigin {
                        scope: "standalone_trigger".into(),
                        trigger_type: "pov".into(),
                        trigger_id: pid(IdKind::Trigger, 79),
                        parent_order_id: String::new(),
                        child_seq: 4,
                        swap_id: String::new(),
                    }),
                    None,
                    None,
                    0,
                ),
            ),
            (
                "attached-risk market child with a tick cap",
                ProtoOrder {
                    order_id: 12,
                    symbol_id: 1,
                    status: OrderStatus::Canceled.into(),
                    terminal_ts_ns: 1_700_000_001_000_000_000,
                    origin: Some(ProtoOrigin {
                        scope: OrderOriginScope::AttachedRisk.into(),
                        trigger_type: OrderTriggerType::StopLoss.into(),
                        trigger_id: Some(78),
                        parent_order_id: Some(10),
                        ..Default::default()
                    })
                    .into(),
                    market_client_ref_price_ticks: 50_000_000_000,
                    market_max_slippage_ticks: 2_500_000,
                    ..Default::default()
                },
                (
                    "1700000001000000000".into(),
                    Some(OrderOrigin {
                        scope: "attached_risk".into(),
                        trigger_type: "stop_loss".into(),
                        trigger_id: pid(IdKind::Trigger, 78),
                        parent_order_id: pid(IdKind::Order, 10),
                        child_seq: 0,
                        swap_id: String::new(),
                    }),
                    Some(50_000_000_000),
                    Some(2_500_000),
                    0,
                ),
            ),
            (
                "direct order",
                ProtoOrder {
                    order_id: 13,
                    symbol_id: 1,
                    status: OrderStatus::Filled.into(),
                    terminal_ts_ns: 1_700_000_002_000_000_000,
                    origin: Some(ProtoOrigin {
                        scope: OrderOriginScope::Direct.into(),
                        ..Default::default()
                    })
                    .into(),
                    ..Default::default()
                },
                (
                    "1700000002000000000".into(),
                    Some(OrderOrigin {
                        scope: "direct".into(),
                        ..Default::default()
                    }),
                    None,
                    None,
                    0,
                ),
            ),
            (
                "slice of a Swap",
                ProtoOrder {
                    order_id: 15,
                    symbol_id: 1,
                    status: OrderStatus::Filled.into(),
                    terminal_ts_ns: 1_700_000_003_000_000_000,
                    origin: Some(ProtoOrigin {
                        scope: OrderOriginScope::SWAP.into(),
                        swap_id: Some(0x7fff_ffff_ffff_fff1),
                        ..Default::default()
                    })
                    .into(),
                    ..Default::default()
                },
                (
                    "1700000003000000000".into(),
                    Some(OrderOrigin {
                        scope: "swap".into(),
                        // base58 of 0x7fff_ffff_ffff_fff1
                        swap_id: "swp_NQm6nKp8qEx".into(),
                        ..Default::default()
                    }),
                    None,
                    None,
                    0,
                ),
            ),
            (
                "open order without any of them",
                ProtoOrder {
                    order_id: 14,
                    symbol_id: 1,
                    status: OrderStatus::Working.into(),
                    ..Default::default()
                },
                (String::new(), None, None, None, 0),
            ),
        ];
        for (name, msg, want) in cases {
            for (path, order) in order_read_paths(msg.clone()) {
                assert_eq!(read_fields(&order), want, "{name} via {path}");
            }
        }
    }

    /// A Swap's order names its Swap, with no trigger, parent order or child
    /// sequence, on every read; a scope newer than this SDK keeps its number
    /// and names no Swap.
    #[test]
    fn order_origin_names_its_swap() {
        use crate::proto::orders::v1::{OrderOrigin as ProtoOrigin, OrderOriginScope};
        let swap = ProtoOrder {
            order_id: 21,
            symbol_id: 1,
            origin: Some(ProtoOrigin {
                scope: OrderOriginScope::SWAP.into(),
                swap_id: Some(42),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        for (path, order) in order_read_paths(swap) {
            assert_eq!(
                order.origin,
                Some(OrderOrigin {
                    scope: "swap".into(),
                    swap_id: "swp_j".into(), // base58 of 42
                    ..Default::default()
                }),
                "{path}"
            );
        }
        let newer = ProtoOrder {
            order_id: 22,
            symbol_id: 1,
            origin: Some(ProtoOrigin {
                scope: buffa::EnumValue::from(9),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        for (path, order) in order_read_paths(newer) {
            assert_eq!(
                order.origin,
                Some(OrderOrigin {
                    scope: "UNKNOWN(9)".into(),
                    ..Default::default()
                }),
                "{path}"
            );
        }
    }

    #[test]
    fn get_order_reports_whether_executions_are_complete() {
        let order = || -> buffa::MessageField<ProtoOrder> {
            ProtoOrder {
                order_id: 7,
                ..Default::default()
            }
            .into()
        };
        let recording = get_order_from_proto(&GetOrderResponse {
            order: order(),
            ..Default::default()
        })
        .unwrap();
        assert!(!recording.executions_complete);
        let complete = get_order_from_proto(&GetOrderResponse {
            order: order(),
            executions_complete: true,
            ..Default::default()
        })
        .unwrap();
        assert!(complete.executions_complete);
    }

    #[test]
    fn get_order_includes_lineage_transfers_and_page_token() {
        let msg = GetOrderResponse {
            order: ProtoOrder {
                order_id: 11,
                symbol_id: 2,
                lineage: crate::proto::orders::v1::OrderLineage {
                    id: 7,
                    generation: 2,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into(),
            trades: vec![ProtoUserTrade {
                symbol_id: 2,
                match_id: 99,
                order_id: 7,
                lineage: crate::proto::orders::v1::OrderLineage {
                    id: 7,
                    generation: 1,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }],
            transfers: vec![crate::proto::orders::v1::OrderTransfer {
                match_id: 99,
                symbol_id: 2,
                asset_id: 1,
                amount_e18: crate::proto::polyester::r#type::v1::U128 {
                    hi: 0,
                    lo: 8,
                    ..Default::default()
                }
                .into(),
                is_debit: true,
                tx_id: "tx-1".into(),
                ..Default::default()
            }],
            next_page_token: "page-2".into(),
            ..Default::default()
        };
        let result = get_order_from_proto(&msg).unwrap();
        let order = result.order.as_ref().unwrap();
        let lineage = order.lineage.as_ref().unwrap();
        assert_eq!(lineage.id, pid(IdKind::Order, 7));
        assert_eq!(lineage.generation, 2);
        assert_eq!(result.trades[0].lineage.as_ref().unwrap().generation, 1);
        assert_eq!(result.transfers[0].tx_id, "tx-1");
        assert_eq!(result.transfers[0].amount_e18, "8");
        assert_eq!(result.next_page_token, "page-2");
    }

    #[test]
    fn modify_and_mutation_results() {
        use crate::proto::orders::v1::{
            CancelOrderResponse, CreateOrderResponse, ModifyActionTaken, ModifyOrderResponse,
        };
        let modified = modify_order_from_proto(&ModifyOrderResponse {
            action_taken: ModifyActionTaken::Amended.into(),
            old_order_id: 10,
            final_order_id: 11,
            code: "ok".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(modified.action_taken, "amended");
        assert_eq!(modified.old_order_id, pid(IdKind::Order, 10));
        assert_eq!(modified.final_order_id, pid(IdKind::Order, 11));

        let created = order_mutation_from_create(&CreateOrderResponse {
            order_id: 42,
            client_order_id: "coid-1".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(created.status, "accepted");
        assert_eq!(created.order_id, pid(IdKind::Order, 42));
        assert_eq!(created.client_order_id, "coid-1");

        let created_without_client_id = order_mutation_from_create(&CreateOrderResponse {
            order_id: 43,
            client_order_id: String::new(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(created_without_client_id.order_id, pid(IdKind::Order, 43));
        assert!(created_without_client_id.client_order_id.is_empty());

        let cancelled = order_mutation_from_cancel(&CancelOrderResponse {
            status: cancel_order_response::Status::Accepted.into(),
            order_id: 42,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(cancelled.status, "accepted");
        assert_eq!(cancelled.order_id, pid(IdKind::Order, 42));
        assert!(cancelled.client_order_id.is_empty());
    }

    #[test]
    fn mutation_results_carry_configured_leg_trigger_ids_only() {
        use crate::proto::orders::v1::{
            BatchCreateAccepted, BatchCreateResultItem as ProtoItem, CreateOrderResponse,
            ModifyActionTaken, ModifyOrderResponse, batch_create_result_item,
        };

        // Take-profit and stop-loss configured; no trailing stop (absent), and a
        // zero ID is treated as no leg.
        let created = order_mutation_from_create(&CreateOrderResponse {
            order_id: 42,
            take_profit_trigger_id: Some(501),
            stop_loss_trigger_id: Some(502),
            trailing_stop_trigger_id: None,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            created.take_profit_trigger_id,
            Some(pid(IdKind::Trigger, 501))
        );
        assert_eq!(
            created.stop_loss_trigger_id,
            Some(pid(IdKind::Trigger, 502))
        );
        assert_eq!(created.trailing_stop_trigger_id, None);

        let plain = order_mutation_from_create(&CreateOrderResponse {
            order_id: 43,
            take_profit_trigger_id: Some(0),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(plain.take_profit_trigger_id, None);
        assert_eq!(plain.stop_loss_trigger_id, None);
        assert_eq!(plain.trailing_stop_trigger_id, None);

        let modified = modify_order_from_proto(&ModifyOrderResponse {
            action_taken: ModifyActionTaken::Replaced.into(),
            old_order_id: 10,
            final_order_id: 11,
            trailing_stop_trigger_id: Some(777),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(modified.take_profit_trigger_id, None);
        assert_eq!(modified.stop_loss_trigger_id, None);
        assert_eq!(
            modified.trailing_stop_trigger_id,
            Some(pid(IdKind::Trigger, 777))
        );

        let batch = batch_create_from_proto(&BatchCreateOrdersResponse {
            results: vec![
                ProtoItem {
                    client_order_id: "risk".into(),
                    outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
                        BatchCreateAccepted {
                            order_id: 9,
                            take_profit_trigger_id: Some(601),
                            stop_loss_trigger_id: Some(602),
                            ..Default::default()
                        },
                    ))),
                    ..Default::default()
                },
                ProtoItem {
                    client_order_id: "plain".into(),
                    outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
                        BatchCreateAccepted {
                            order_id: 10,
                            ..Default::default()
                        },
                    ))),
                    ..Default::default()
                },
            ],
            accepted_count: 2,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            batch.results[0].take_profit_trigger_id,
            Some(pid(IdKind::Trigger, 601))
        );
        assert_eq!(
            batch.results[0].stop_loss_trigger_id,
            Some(pid(IdKind::Trigger, 602))
        );
        assert_eq!(batch.results[0].trailing_stop_trigger_id, None);
        assert_eq!(batch.results[1].take_profit_trigger_id, None);
        assert_eq!(batch.results[1].stop_loss_trigger_id, None);
        assert_eq!(batch.results[1].trailing_stop_trigger_id, None);
    }

    #[test]
    fn singular_order_mutations_reject_empty_success_responses() {
        use crate::proto::orders::v1::{
            CancelOrderResponse, CreateOrderResponse, ModifyOrderResponse,
        };
        assert!(order_mutation_from_create(&CreateOrderResponse::default()).is_err());
        assert!(order_mutation_from_cancel(&CancelOrderResponse::default()).is_err());
        assert!(modify_order_from_proto(&ModifyOrderResponse::default()).is_err());
    }

    #[test]
    fn preview_order_surfaces_admission_sizing_and_protection() {
        use crate::proto::orders::v1::{
            ErrorCode, ErrorDetail, FieldViolation, PreviewOrderResponse,
        };
        use buffa_types::google::protobuf::Timestamp;

        let preview = preview_order_from_proto(
            &PreviewOrderResponse {
                admissible: Some(false),
                rejection: ErrorDetail {
                    code: ErrorCode::BadQty.into(),
                    violations: vec![FieldViolation {
                        field_path: "order.base_qty_scaled".into(),
                        rule_id: "qty.min".into(),
                        message: "quantity below minimum".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                }
                .into(),
                resolved_base_qty_scaled: Some(100),
                protected_price_bound_ticks: Some(5_000),
                evaluated_at: Timestamp {
                    seconds: 1,
                    nanos: 250_000_000,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            },
            8,
            "BTC-USDT",
            Some(1),
        )
        .unwrap();
        assert_eq!(preview.admissible, Some(false));
        let rejection = preview.rejection.expect("rejection");
        assert_eq!(rejection.code, "ERROR_CODE_BAD_QTY");
        assert!(rejection.rate_limit.is_none());
        assert_eq!(rejection.violations.len(), 1);
        assert_eq!(rejection.violations[0].field_path, "order.base_qty_scaled");
        assert_eq!(
            preview
                .resolved_base_qty
                .as_ref()
                .map(|qty| qty.as_scaled()),
            Some(100)
        );
        assert_eq!(
            preview
                .protected_price_bound
                .as_ref()
                .map(|price| price.as_ticks()),
            Some(5_000)
        );
        assert_eq!(preview.evaluated_at_ms, 1_250);
        assert!(rejection.price_band_limit.is_none());
    }

    #[test]
    fn preview_past_the_price_band_names_the_band_limit() {
        use crate::proto::orders::v1::{ErrorCode, ErrorDetail, PreviewOrderResponse};
        use buffa_types::google::protobuf::Timestamp;

        let preview = preview_order_from_proto(
            &PreviewOrderResponse {
                admissible: Some(false),
                rejection: ErrorDetail {
                    code: ErrorCode::ERROR_CODE_PRICE_BAND_VIOLATION.into(),
                    price_band_limit_ticks: Some(1_837_500_000_000),
                    ..Default::default()
                }
                .into(),
                evaluated_at: Timestamp {
                    seconds: 1,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            },
            8,
            "ETH-USDT",
            Some(2),
        )
        .unwrap();
        let rejection = preview.rejection.expect("rejection");
        assert_eq!(rejection.code, "ERROR_CODE_PRICE_BAND_VIOLATION");
        let limit = rejection.price_band_limit.expect("band limit");
        assert_eq!(limit.as_ticks(), 1_837_500_000_000);
        assert_eq!(limit.symbol(), Some("ETH-USDT"));
    }

    #[test]
    fn preview_order_preserves_unknown_rejection_code() {
        use crate::proto::orders::v1::{ErrorDetail, PreviewOrderResponse};
        use buffa_types::google::protobuf::Timestamp;

        let preview = preview_order_from_proto(
            &PreviewOrderResponse {
                admissible: Some(false),
                rejection: ErrorDetail {
                    code: buffa::EnumValue::from(999),
                    ..Default::default()
                }
                .into(),
                resolved_base_qty_scaled: Some(0),
                protected_price_bound_ticks: Some(0),
                evaluated_at: Timestamp {
                    seconds: 1,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            },
            8,
            "BTC-USDT",
            Some(1),
        )
        .unwrap();
        assert_eq!(
            preview.rejection.as_ref().map(|r| r.code.as_str()),
            Some("UNKNOWN_ERROR_CODE(999)")
        );
        assert_eq!(
            preview
                .resolved_base_qty
                .as_ref()
                .map(|qty| qty.as_scaled()),
            Some(0)
        );
        assert_eq!(
            preview
                .protected_price_bound
                .as_ref()
                .map(|price| price.as_ticks()),
            Some(0)
        );
        assert_eq!(preview.evaluated_at_ms, 1_000);
    }

    #[test]
    fn preview_order_rejects_missing_evaluated_at() {
        use crate::proto::orders::v1::PreviewOrderResponse;

        let err =
            preview_order_from_proto(&PreviewOrderResponse::default(), 8, "BTC-USDT", Some(1))
                .expect_err("missing evaluated_at must fail");
        assert!(err.to_string().contains("missing evaluated_at"));
    }

    #[test]
    fn batch_create_from_proto_maps_counts() {
        use crate::proto::orders::v1::{
            BatchCreateAccepted, BatchCreateResultItem as ProtoItem, batch_create_result_item,
        };
        let msg = BatchCreateOrdersResponse {
            results: vec![ProtoItem {
                client_order_id: "c1".into(),
                outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
                    BatchCreateAccepted {
                        order_id: 9,
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            }],
            accepted_count: 1,
            rejected_count: 0,
            ..Default::default()
        };
        let result = batch_create_from_proto(&msg).expect("valid batch response");
        assert_eq!(result.accepted_count, 1);
        assert_eq!(result.results[0].status, "accepted");
        assert_eq!(result.results[0].order_id, pid(IdKind::Order, 9));
        assert_eq!(result.results[0].client_order_id, "c1");
    }

    #[test]
    fn batch_rejections_keep_field_violations_in_order() {
        use crate::proto::orders::v1::{
            BatchCancelResultItem as CancelItem, BatchCreateRejected,
            BatchCreateResultItem as CreateItem, BatchReplaceAdmissionItem as ReplaceItem,
            BatchReplaceAdmissionStatus, BatchReplaceItemAdmissionStatus, ErrorCode,
            FieldViolation, batch_cancel_result_item, batch_create_result_item,
        };
        let proto_violations = || {
            vec![
                FieldViolation {
                    field_path: "order.base_qty_scaled".into(),
                    rule_id: "minimum".into(),
                    message: "below minimum".into(),
                    ..Default::default()
                },
                FieldViolation {
                    field_path: "order.price_ticks".into(),
                    rule_id: "tick_size".into(),
                    message: "off tick".into(),
                    ..Default::default()
                },
            ]
        };
        let detail = || ErrorDetail {
            code: ErrorCode::ERROR_CODE_MIN_QTY.into(),
            violations: proto_violations(),
            ..Default::default()
        };
        let want = vec![
            OrderFieldViolation {
                field_path: "order.base_qty_scaled".into(),
                rule_id: "minimum".into(),
                message: "below minimum".into(),
            },
            OrderFieldViolation {
                field_path: "order.price_ticks".into(),
                rule_id: "tick_size".into(),
                message: "off tick".into(),
            },
        ];

        let created = batch_create_from_proto(&BatchCreateOrdersResponse {
            results: vec![CreateItem {
                outcome: Some(batch_create_result_item::Outcome::Rejected(Box::new(
                    BatchCreateRejected {
                        error: detail().into(),
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            }],
            rejected_count: 1,
            ..Default::default()
        })
        .expect("batch create");
        assert_eq!(created.results[0].violations, want);

        let canceled = batch_cancel_from_proto(&BatchCancelOrdersResponse {
            results: vec![
                CancelItem {
                    status: batch_cancel_result_item::Status::Rejected.into(),
                    client_order_id: "missing".into(),
                    error: detail().into(),
                    ..Default::default()
                },
                CancelItem {
                    status: batch_cancel_result_item::Status::Rejected.into(),
                    order_id: 7,
                    ..Default::default()
                },
            ],
            rejected_count: 2,
            ..Default::default()
        })
        .expect("batch cancel");
        assert_eq!(canceled.results[0].violations, want);
        assert_eq!(canceled.results[0].order_id, "");
        assert!(canceled.results[1].violations.is_empty());
        assert_eq!(canceled.results[1].order_id, pid(IdKind::Order, 7));

        let replaced = batch_replace_from_proto(&BatchReplaceOrdersResponse {
            batch_request_id: 1,
            status: BatchReplaceAdmissionStatus::BATCH_REPLACE_ADMISSION_STATUS_REJECTED.into(),
            results: vec![ReplaceItem {
                status:
                    BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_REJECTED
                        .into(),
                old_order_id: 3,
                error: detail().into(),
                ..Default::default()
            }],
            rejected_count: 1,
            ..Default::default()
        })
        .expect("batch replace");
        assert_eq!(replaced.results[0].violations, want);
    }

    /// An iceberg order reads its display and hidden quantities at the
    /// pair's base scale, as `leaves_qty`; both are zero on a plain order. A
    /// SELL sized by quote proceeds reads its target; others read `None`.
    #[test]
    fn order_reads_iceberg_quantities_and_quote_proceeds_target() {
        let mut order = order_from_proto(&ProtoOrder {
            order_id: 1,
            symbol_id: 7,
            side: Side::Sell.into(),
            orig_qty_scaled: 100_000_000,
            leaves_qty_scaled: 90_000_000,
            display_qty_scaled: 10_000_000,
            hidden_qty_scaled: 80_000_000,
            submitted_quote_proceeds_scaled: Some(100_000_000),
            ..Default::default()
        })
        .unwrap();
        attach_order_scale(&mut order, Some(8));
        let scaled = |qty: &Option<crate::Quantity>| {
            let qty = qty.as_ref().expect("quantity");
            (qty.as_scaled(), qty.scale())
        };
        assert_eq!(scaled(&order.display_qty), (10_000_000, Some(8)));
        assert_eq!(scaled(&order.hidden_qty), (80_000_000, Some(8)));
        assert_eq!(scaled(&order.leaves_qty), (90_000_000, Some(8)));
        assert_eq!(
            order.display_qty.as_ref().unwrap().format(None).unwrap(),
            "0.1"
        );
        assert_eq!(order.submitted_quote_proceeds_scaled, Some(100_000_000));
        assert_eq!(order.submitted_max_quote_debit_scaled, None);

        let plain = order_from_proto(&ProtoOrder {
            order_id: 2,
            symbol_id: 7,
            leaves_qty_scaled: 5,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(plain.display_qty.as_ref().map(|q| q.as_scaled()), Some(0));
        assert_eq!(plain.hidden_qty.as_ref().map(|q| q.as_scaled()), Some(0));
        assert_eq!(plain.submitted_quote_proceeds_scaled, None);
    }

    /// The create and batch-create answers echo the quote sizing that was
    /// submitted: a BUY's quote budget or a SELL's quote proceeds target.
    #[test]
    fn create_and_batch_create_echo_submitted_quote_sizing() {
        use crate::proto::orders::v1::{
            BatchCreateAccepted, BatchCreateResultItem as ProtoItem, CreateOrderResponse,
            batch_create_result_item,
        };
        let created = order_mutation_from_create(&CreateOrderResponse {
            order_id: 5,
            resolved_base_qty_scaled: 1_000,
            submitted_quote_proceeds_scaled: Some(100_000_000),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(created.submitted_quote_proceeds_scaled, Some(100_000_000));
        assert_eq!(created.submitted_max_quote_debit_scaled, None);

        let accepted = |item: BatchCreateAccepted| ProtoItem {
            outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(item))),
            ..Default::default()
        };
        let batch = batch_create_from_proto(&BatchCreateOrdersResponse {
            results: vec![
                accepted(BatchCreateAccepted {
                    order_id: 6,
                    submitted_quote_proceeds_scaled: Some(7_000_000),
                    ..Default::default()
                }),
                accepted(BatchCreateAccepted {
                    order_id: 7,
                    submitted_max_quote_debit_scaled: Some(8_000_000),
                    ..Default::default()
                }),
                accepted(BatchCreateAccepted {
                    order_id: 8,
                    ..Default::default()
                }),
            ],
            accepted_count: 3,
            ..Default::default()
        })
        .unwrap();
        let echoes: Vec<_> = batch
            .results
            .iter()
            .map(|item| {
                (
                    item.submitted_max_quote_debit_scaled,
                    item.submitted_quote_proceeds_scaled,
                )
            })
            .collect();
        assert_eq!(
            echoes,
            [
                (None, Some(7_000_000)),
                (Some(8_000_000), None),
                (None, None)
            ]
        );
    }

    /// Cancel reasons of this contract read by name, never as unknown: the
    /// decrement self-trade prevention cut (19), the price band (20) and
    /// cancel-on-disconnect (21). The decrement mode reads `decrement`.
    #[test]
    fn order_reads_decrement_price_band_and_disconnect_cancels() {
        use crate::proto::orders::v1::{CancelReason, SelfTradePreventionMode};
        for (reason, number, want) in [
            (
                CancelReason::CANCEL_REASON_STP_DECREMENT,
                19,
                "stp_decrement",
            ),
            (CancelReason::CANCEL_REASON_PRICE_BAND, 20, "price_band"),
            (
                CancelReason::CANCEL_REASON_CANCEL_ON_DISCONNECT,
                21,
                "cancel_on_disconnect",
            ),
        ] {
            for value in [reason.into(), buffa::EnumValue::from(number)] {
                let order = order_from_proto(&ProtoOrder {
                    order_id: 1,
                    status: OrderStatus::Canceled.into(),
                    cancel_reason: value,
                    self_trade_prevention_mode: SelfTradePreventionMode::DECREMENT.into(),
                    ..Default::default()
                })
                .unwrap();
                assert_eq!(order.cancel_reason.as_deref(), Some(want));
                assert_eq!(
                    order.self_trade_prevention_mode.as_deref(),
                    Some("decrement")
                );
            }
        }
    }

    /// An attached leg whose exit could never meet the pair's minimums is
    /// named by a violation on its attached-risk field, in a batch create
    /// item, and a batch replace item refused for its value is rejected
    /// alone, with its code and an indexed violation.
    #[test]
    fn leg_and_batch_replace_item_violations_are_kept() {
        use crate::proto::orders::v1::{
            BatchCreateRejected, BatchCreateResultItem as CreateItem,
            BatchReplaceAdmissionItem as ReplaceItem, BatchReplaceAdmissionStatus,
            BatchReplaceItemAdmissionStatus, ErrorCode, FieldViolation, batch_create_result_item,
        };
        let created = batch_create_from_proto(&BatchCreateOrdersResponse {
            results: vec![CreateItem {
                outcome: Some(batch_create_result_item::Outcome::Rejected(Box::new(
                    BatchCreateRejected {
                        error: ErrorDetail {
                            code: ErrorCode::ERROR_CODE_MIN_NOTIONAL.into(),
                            violations: vec![FieldViolation {
                                field_path: "order.attached_risk.stop_loss".into(),
                                rule_id: "MIN_NOTIONAL".into(),
                                message: "Its stop-loss can't be placed".into(),
                                ..Default::default()
                            }],
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            }],
            rejected_count: 1,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(created.results[0].code, "ERROR_CODE_MIN_NOTIONAL");
        assert_eq!(
            created.results[0].violations,
            [OrderFieldViolation {
                field_path: "order.attached_risk.stop_loss".into(),
                rule_id: "MIN_NOTIONAL".into(),
                message: "Its stop-loss can't be placed".into(),
            }]
        );

        let item = |index: u32, status: BatchReplaceItemAdmissionStatus| ReplaceItem {
            item_index: index,
            status: status.into(),
            old_order_id: 10 + u64::from(index),
            ..Default::default()
        };
        let mut refused = item(
            1,
            BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_REJECTED,
        );
        refused.code = "PRICE_TICK_SIZE".into();
        refused.error = ErrorDetail {
            code: ErrorCode::ERROR_CODE_PRICE_TICK_SIZE.into(),
            violations: vec![FieldViolation {
                field_path: "new_attached_risk.take_profit.trigger_price_ticks".into(),
                rule_id: "PRICE_TICK_SIZE".into(),
                ..Default::default()
            }],
            ..Default::default()
        }
        .into();
        let replaced = batch_replace_from_proto(&BatchReplaceOrdersResponse {
            batch_request_id: 4,
            status: BatchReplaceAdmissionStatus::BATCH_REPLACE_ADMISSION_STATUS_PARTIALLY_ADMITTED
                .into(),
            results: vec![
                item(
                    0,
                    BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_ADMITTED,
                ),
                refused,
            ],
            accepted_count: 1,
            rejected_count: 1,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(replaced.results[0].status, "admitted");
        let rejected = &replaced.results[1];
        assert_eq!(
            (
                rejected.item_index,
                rejected.status.as_str(),
                rejected.code.as_str()
            ),
            (1, "rejected", "ERROR_CODE_PRICE_TICK_SIZE")
        );
        assert_eq!(
            rejected.violations[0].field_path,
            "new_attached_risk.take_profit.trigger_price_ticks"
        );
    }

    #[test]
    fn batch_create_rejects_missing_outcome() {
        use crate::proto::orders::v1::BatchCreateResultItem as ProtoItem;

        let msg = BatchCreateOrdersResponse {
            results: vec![ProtoItem {
                client_order_id: "ambiguous".into(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let err = batch_create_from_proto(&msg).expect_err("missing outcome must fail closed");
        assert!(matches!(&err, Error::ResponseContract { .. }));
        assert!(!err.is_retryable());
        assert!(err.mutation_outcome_unknown());
        assert!(err.to_string().contains("neither accepted nor rejected"));
    }

    #[test]
    fn batch_create_preserves_unknown_rejection_code() {
        use crate::proto::orders::v1::{
            BatchCreateRejected, BatchCreateResultItem as ProtoItem, ErrorDetail,
            batch_create_result_item,
        };

        let msg = BatchCreateOrdersResponse {
            results: vec![ProtoItem {
                client_order_id: "unknown-code".into(),
                outcome: Some(batch_create_result_item::Outcome::Rejected(Box::new(
                    BatchCreateRejected {
                        error: ErrorDetail {
                            code: buffa::EnumValue::from(999),
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            }],
            accepted_count: 0,
            rejected_count: 1,
            ..Default::default()
        };

        let result = batch_create_from_proto(&msg).expect("unknown code stays observable");
        assert_eq!(result.results[0].code, "UNKNOWN_ERROR_CODE(999)");
    }

    #[test]
    fn replacement_orders_expose_inherited_cum_qty() {
        let replacement = order_from_proto(&ProtoOrder {
            order_id: 2,
            symbol_id: 1,
            cum_qty_scaled: 70,
            inherited_cum_qty_scaled: 40,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            replacement
                .inherited_cum_qty
                .as_ref()
                .map(|q| q.as_scaled()),
            Some(40)
        );
        let original = order_from_proto(&ProtoOrder {
            order_id: 1,
            symbol_id: 1,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            original.inherited_cum_qty.as_ref().map(|q| q.as_scaled()),
            Some(0)
        );
    }

    #[test]
    fn batch_replace_items_expose_action_taken() {
        use crate::proto::orders::v1::{
            BatchReplaceAdmissionItem as ProtoAdmission, BatchReplaceStatusItem as ProtoStatus,
            ModifyActionTaken,
        };

        let msg = BatchReplaceOrdersResponse {
            batch_request_id: 9,
            status: BatchReplaceAdmissionStatus::PartiallyAdmitted.into(),
            results: vec![
                ProtoAdmission {
                    item_index: 0,
                    status: BatchReplaceItemAdmissionStatus::Admitted.into(),
                    old_order_id: 1,
                    replacement_order_id: 2,
                    action_taken: ModifyActionTaken::Replaced.into(),
                    ..Default::default()
                },
                ProtoAdmission {
                    item_index: 1,
                    status: BatchReplaceItemAdmissionStatus::Admitted.into(),
                    old_order_id: 3,
                    action_taken: ModifyActionTaken::Amended.into(),
                    ..Default::default()
                },
                ProtoAdmission {
                    item_index: 2,
                    status: BatchReplaceItemAdmissionStatus::Rejected.into(),
                    old_order_id: 4,
                    ..Default::default()
                },
            ],
            accepted_count: 2,
            rejected_count: 1,
            ..Default::default()
        };
        let result = batch_replace_from_proto(&msg).unwrap();
        let actions: Vec<&str> = result
            .results
            .iter()
            .map(|item| item.action_taken.as_str())
            .collect();
        assert_eq!(actions, ["replaced", "amended", ""]);

        let msg = GetBatchReplaceStatusResponse {
            batch_request_id: 9,
            admission_status: BatchReplaceAdmissionStatus::Admitted.into(),
            items: vec![ProtoStatus {
                item_index: 0,
                phase: BatchReplacePhase::Terminal.into(),
                old_order_id: 3,
                action_taken: ModifyActionTaken::Amended.into(),
                ..Default::default()
            }],
            accepted_count: 1,
            ..Default::default()
        };
        let status = batch_replace_status_from_proto(&msg).unwrap();
        assert_eq!(status.items[0].action_taken, "amended");
    }

    #[test]
    fn batch_create_duplicate_rejection_exposes_existing_order_id() {
        use crate::proto::orders::v1::{
            BatchCreateRejected, BatchCreateResultItem as ProtoItem, ErrorCode, ErrorDetail,
            batch_create_result_item,
        };

        let rejected = |client_order_id: &str, existing_order_id: Option<u64>| ProtoItem {
            client_order_id: client_order_id.into(),
            outcome: Some(batch_create_result_item::Outcome::Rejected(Box::new(
                BatchCreateRejected {
                    error: ErrorDetail {
                        code: ErrorCode::ERROR_CODE_CONFLICT_DUPLICATE_CLIENT_ORDER_ID.into(),
                        existing_order_id,
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        let msg = BatchCreateOrdersResponse {
            results: vec![rejected("held", Some(77)), rejected("same-batch", None)],
            rejected_count: 2,
            ..Default::default()
        };
        let result = batch_create_from_proto(&msg).unwrap();
        assert_eq!(
            result.results[0].existing_order_id,
            Some(pid(IdKind::Order, 77))
        );
        assert_eq!(result.results[1].existing_order_id, None);
    }

    #[test]
    fn batch_create_rejects_count_mismatch() {
        use crate::proto::orders::v1::{
            BatchCreateAccepted, BatchCreateResultItem as ProtoItem, batch_create_result_item,
        };

        let msg = BatchCreateOrdersResponse {
            results: vec![ProtoItem {
                client_order_id: "accepted".into(),
                outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
                    BatchCreateAccepted {
                        order_id: 9,
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            }],
            accepted_count: 0,
            rejected_count: 1,
            ..Default::default()
        };

        let err = batch_create_from_proto(&msg).expect_err("count mismatch must fail closed");
        assert!(matches!(&err, Error::ResponseContract { .. }));
        assert!(!err.is_retryable());
        assert!(err.mutation_outcome_unknown());
        assert!(err.to_string().contains("response counts"));
    }

    #[test]
    fn batch_cancel_rejects_count_mismatch_and_unknown_status() {
        use crate::proto::orders::v1::BatchCancelResultItem as ProtoItem;

        let mismatch = BatchCancelOrdersResponse {
            results: vec![ProtoItem {
                status: batch_cancel_result_item::Status::Accepted.into(),
                order_id: 9,
                ..Default::default()
            }],
            accepted_count: 0,
            rejected_count: 1,
            ..Default::default()
        };
        let err = batch_cancel_from_proto(&mismatch).expect_err("count mismatch must fail closed");
        assert!(matches!(&err, Error::ResponseContract { .. }));
        assert!(!err.is_retryable());
        assert!(err.mutation_outcome_unknown());
        assert!(err.to_string().contains("response counts"));

        let unknown = BatchCancelOrdersResponse {
            results: vec![ProtoItem {
                status: buffa::EnumValue::from(99),
                ..Default::default()
            }],
            accepted_count: 1,
            ..Default::default()
        };
        let err = batch_cancel_from_proto(&unknown).expect_err("unknown status must fail closed");
        assert!(err.to_string().contains("unknown item status"));
    }

    #[test]
    fn batch_replace_reconciles_admission_counts_and_decodes_status() {
        use crate::proto::orders::v1::{
            BatchReplaceAdmissionItem as ProtoAdmissionItem, BatchReplaceAdmissionStatus,
            BatchReplaceItemAdmissionStatus, BatchReplaceOrdersResponse, BatchReplacePhase,
            BatchReplaceStatusItem as ProtoStatusItem, GetBatchReplaceStatusResponse, OrderStatus,
        };

        let valid = BatchReplaceOrdersResponse {
            batch_request_id: 9,
            status: BatchReplaceAdmissionStatus::PartiallyAdmitted.into(),
            results: vec![
                ProtoAdmissionItem {
                    item_index: 0,
                    status: BatchReplaceItemAdmissionStatus::Admitted.into(),
                    old_order_id: 1,
                    replacement_order_id: 2,
                    ..Default::default()
                },
                ProtoAdmissionItem {
                    item_index: 1,
                    status: BatchReplaceItemAdmissionStatus::Rejected.into(),
                    old_order_id: 3,
                    code: "REJECTED".into(),
                    ..Default::default()
                },
            ],
            accepted_count: 1,
            rejected_count: 1,
            ..Default::default()
        };
        let decoded = batch_replace_from_proto(&valid).expect("consistent response");
        assert_eq!(decoded.batch_request_id, pid(IdKind::BatchRequest, 9));
        assert_eq!(decoded.status, "partially_admitted");
        assert_eq!(decoded.accepted_count, 1);
        assert_eq!(decoded.rejected_count, 1);
        assert_eq!(decoded.results[0].status, "admitted");

        let mismatch = BatchReplaceOrdersResponse {
            accepted_count: 2,
            ..valid.clone()
        };
        let err = batch_replace_from_proto(&mismatch).expect_err("count mismatch must fail closed");
        assert!(matches!(&err, Error::ResponseContract { .. }));
        assert!(!err.is_retryable());
        assert!(err.mutation_outcome_unknown());
        assert!(err.to_string().contains("response counts"));

        let status = batch_replace_status_from_proto(&GetBatchReplaceStatusResponse {
            batch_request_id: 9,
            admission_status: BatchReplaceAdmissionStatus::Admitted.into(),
            items: vec![
                ProtoStatusItem {
                    item_index: 0,
                    phase: BatchReplacePhase::Working.into(),
                    old_order_id: 1,
                    replacement_order_id: 2,
                    order_status: OrderStatus::Working.into(),
                    ..Default::default()
                },
                ProtoStatusItem {
                    item_index: 1,
                    phase: BatchReplacePhase::Terminal.into(),
                    old_order_id: 3,
                    replacement_order_id: 4,
                    order_status: OrderStatus::Filled.into(),
                    ..Default::default()
                },
            ],
            accepted_count: 2,
            rejected_count: 0,
            ..Default::default()
        })
        .expect("known phases decode");
        assert_eq!(status.admission_status, "admitted");
        assert_eq!(status.items[0].phase, "working");
        assert_eq!(status.items[1].phase, "terminal");
        assert!(status.is_settled());

        let mismatch = GetBatchReplaceStatusResponse {
            batch_request_id: 9,
            admission_status: BatchReplaceAdmissionStatus::PartiallyAdmitted.into(),
            items: vec![
                ProtoStatusItem {
                    item_index: 0,
                    phase: BatchReplacePhase::Admitted.into(),
                    old_order_id: 1,
                    ..Default::default()
                },
                ProtoStatusItem {
                    item_index: 1,
                    phase: BatchReplacePhase::Rejected.into(),
                    ..Default::default()
                },
            ],
            accepted_count: 3,
            rejected_count: 0,
            ..Default::default()
        };
        let err =
            batch_replace_status_from_proto(&mismatch).expect_err("status counts must reconcile");
        assert!(matches!(err, Error::ResponseContract { .. }));
        assert!(err.mutation_outcome_unknown());
        assert!(err.to_string().contains("response counts"));
    }

    #[test]
    fn batch_replace_status_decodes_a_refusal_after_admission() {
        use crate::proto::orders::v1::{
            BatchReplaceAdmissionStatus, BatchReplacePhase,
            BatchReplaceStatusItem as ProtoStatusItem, GetBatchReplaceStatusResponse,
        };

        // Admitted, then refused when applied: the item reads REJECTED with
        // the refusal's code, while the admission counts still count it as
        // accepted.
        let status = batch_replace_status_from_proto(&GetBatchReplaceStatusResponse {
            batch_request_id: 9,
            admission_status: BatchReplaceAdmissionStatus::Admitted.into(),
            items: vec![ProtoStatusItem {
                item_index: 0,
                phase: BatchReplacePhase::Rejected.into(),
                old_order_id: 1,
                code: "POST_ONLY_CROSS".into(),
                updated_ts_ns: 1_793_594_333_241_957_468,
                ..Default::default()
            }],
            accepted_count: 1,
            rejected_count: 0,
            ..Default::default()
        })
        .expect("a refusal after admission is a valid status");
        let item = &status.items[0];
        assert_eq!(item.phase, "rejected");
        // One field, named as a single modify's error names it.
        assert_eq!(item.code, "ERROR_CODE_POST_ONLY_CROSS");
        // The planned successor never became an order.
        assert_eq!(item.replacement_order_id, "");
        assert_eq!(item.old_order_id, pid(IdKind::Order, 1));
        assert!(status.is_settled());

        // An item rejected at admission must still read rejected.
        let missing_rejection = GetBatchReplaceStatusResponse {
            batch_request_id: 9,
            admission_status: BatchReplaceAdmissionStatus::Rejected.into(),
            items: vec![ProtoStatusItem {
                item_index: 0,
                phase: BatchReplacePhase::Working.into(),
                ..Default::default()
            }],
            accepted_count: 0,
            rejected_count: 1,
            ..Default::default()
        };
        let err = batch_replace_status_from_proto(&missing_rejection)
            .expect_err("an admission rejection cannot read working");
        assert!(matches!(err, Error::ResponseContract { .. }));
    }

    #[test]
    fn cancel_all_lists_the_cancelled_orders_oldest_first() {
        use crate::proto::orders::v1::CancelledOrder as ProtoCancelledOrder;

        let msg = CancelAllOrdersResponse {
            status: cancel_all_orders_response::Status::Submitted.into(),
            matched_orders: 203,
            submitted_cancels: 203,
            cancelled_orders: (1..=200_u64)
                .map(|id| ProtoCancelledOrder {
                    order_id: id,
                    client_order_id: if id == 1 {
                        "first".into()
                    } else {
                        String::new()
                    },
                    ..Default::default()
                })
                .collect(),
            total_cancelled: 203,
            truncated: true,
            ..Default::default()
        };
        let decoded = cancel_all_from_proto(&msg).unwrap();
        assert_eq!(decoded.cancelled_orders.len(), 200);
        assert_eq!(
            decoded.cancelled_orders[0],
            CancelledOrder {
                order_id: pid(IdKind::Order, 1),
                client_order_id: "first".into(),
            }
        );
        assert_eq!(
            decoded.cancelled_orders[199].order_id,
            pid(IdKind::Order, 200)
        );
        assert!(decoded.cancelled_orders[199].client_order_id.is_empty());
        assert_eq!(decoded.total_cancelled, 203);
        assert!(decoded.truncated);
    }

    #[test]
    fn cancel_all_reports_listing_status() {
        use cancel_all_orders_response::ListingStatus;

        let cases = [
            (ListingStatus::ListingUnspecified.into(), ""),
            (ListingStatus::Included.into(), "included"),
            (
                ListingStatus::NotRetainedReadOpenOrders.into(),
                "not_retained_read_open_orders",
            ),
            (buffa::EnumValue::from(9), "UNKNOWN(9)"),
        ];
        for (listing_status, want) in cases {
            // A retry keeps the original counts but not the listing.
            let msg = CancelAllOrdersResponse {
                status: cancel_all_orders_response::Status::Submitted.into(),
                matched_orders: 4,
                submitted_cancels: 4,
                total_cancelled: 4,
                listing_status,
                ..Default::default()
            };
            let decoded = cancel_all_from_proto(&msg).unwrap();
            assert_eq!(decoded.listing_status, want);
            assert_eq!(decoded.total_cancelled, 4);
            assert!(decoded.cancelled_orders.is_empty());
        }
    }

    #[test]
    fn cancel_all_after_reports_the_armed_scope() {
        use crate::proto::orders::v1::DeadManSwitchScope as ProtoDeadManSwitchScope;

        let armed = CancelAllAfterResponse {
            status: cancel_all_after_response::Status::Armed.into(),
            effective_timeout_sec: 30,
            effective_scope: ProtoDeadManSwitchScope {
                account_id: 77,
                symbol_id: 3,
                side: Side::Sell.into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        assert_eq!(
            cancel_all_after_from_proto(&armed).unwrap().effective_scope,
            Some(DeadManSwitchScope {
                account_id: pid(IdKind::Account, 77),
                symbol_id: 3,
                side: "sell".into(),
            })
        );

        let every_symbol_both_sides = CancelAllAfterResponse {
            status: cancel_all_after_response::Status::Armed.into(),
            effective_scope: ProtoDeadManSwitchScope {
                account_id: 77,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let scope = cancel_all_after_from_proto(&every_symbol_both_sides)
            .unwrap()
            .effective_scope
            .expect("scope");
        assert_eq!(scope.symbol_id, 0);
        assert!(scope.side.is_empty());

        let disabled = CancelAllAfterResponse {
            status: cancel_all_after_response::Status::Disabled.into(),
            ..Default::default()
        };
        assert!(
            cancel_all_after_from_proto(&disabled)
                .unwrap()
                .effective_scope
                .is_none()
        );
    }

    #[test]
    fn cancel_all_requires_known_status() {
        let valid = CancelAllOrdersResponse {
            status: cancel_all_orders_response::Status::Submitted.into(),
            matched_orders: 2,
            submitted_cancels: 2,
            failed_cancels: 0,
            ..Default::default()
        };
        let decoded = cancel_all_from_proto(&valid).expect("submitted is valid");
        assert_eq!(decoded.status, "submitted");
        assert_eq!(decoded.matched_orders, 2);
        assert!(decoded.cancelled_orders.is_empty());
        assert_eq!(decoded.total_cancelled, 0);
        assert!(!decoded.truncated);

        let dry_run = CancelAllOrdersResponse {
            status: cancel_all_orders_response::Status::DryRun.into(),
            matched_orders: 3,
            ..Default::default()
        };
        assert!(cancel_all_from_proto(&dry_run).is_ok());

        let mismatched = CancelAllOrdersResponse {
            status: cancel_all_orders_response::Status::Submitted.into(),
            matched_orders: 3,
            submitted_cancels: 1,
            failed_cancels: 1,
            ..Default::default()
        };
        let err = cancel_all_from_proto(&mismatched).expect_err("cancel-all counts must reconcile");
        assert!(matches!(&err, Error::ResponseContract { .. }));
        assert!(!err.is_retryable());
        assert!(err.mutation_outcome_unknown());
        assert!(err.to_string().contains("response counts"));

        for status in [
            cancel_all_orders_response::Status::StatusUnspecified.into(),
            buffa::EnumValue::from(99),
        ] {
            let bad = CancelAllOrdersResponse {
                status,
                matched_orders: 1,
                ..Default::default()
            };
            let err = cancel_all_from_proto(&bad).expect_err("unknown cancel-all status");
            assert!(matches!(&err, Error::ResponseContract { .. }));
            assert!(!err.is_retryable());
            assert!(err.mutation_outcome_unknown());
            assert!(err.to_string().contains("unknown status"));
        }
    }

    #[test]
    fn cancel_all_after_requires_known_status() {
        let armed = CancelAllAfterResponse {
            status: cancel_all_after_response::Status::Armed.into(),
            effective_timeout_sec: 30,
            expires_at_ts_ns: 99,
            ..Default::default()
        };
        let decoded = cancel_all_after_from_proto(&armed).expect("armed is valid");
        assert_eq!(decoded.status, "armed");
        assert_eq!(decoded.effective_timeout_sec, 30);
        assert_eq!(decoded.expires_at_ts_ns, "99");

        let disabled = CancelAllAfterResponse {
            status: cancel_all_after_response::Status::Disabled.into(),
            ..Default::default()
        };
        assert!(cancel_all_after_from_proto(&disabled).is_ok());

        for status in [
            cancel_all_after_response::Status::StatusUnspecified.into(),
            buffa::EnumValue::from(99),
        ] {
            let bad = CancelAllAfterResponse {
                status,
                effective_timeout_sec: 10,
                ..Default::default()
            };
            let err =
                cancel_all_after_from_proto(&bad).expect_err("unknown cancel-all-after status");
            assert!(err.to_string().contains("unknown status"));
        }
    }

    // An admission item the server sent without a successor or predecessor
    // ID keeps it absent (empty), as status reads and the Python SDK do.
    #[test]
    fn batch_replace_admission_keeps_absent_ids_absent() {
        use crate::proto::orders::v1::{
            BatchReplaceAdmissionItem as ProtoAdmission, ModifyActionTaken,
        };

        let msg = BatchReplaceOrdersResponse {
            batch_request_id: 42,
            status: BatchReplaceAdmissionStatus::PartiallyAdmitted.into(),
            results: vec![
                ProtoAdmission {
                    item_index: 0,
                    status: BatchReplaceItemAdmissionStatus::Admitted.into(),
                    old_order_id: 11,
                    action_taken: ModifyActionTaken::Amended.into(),
                    ..Default::default()
                },
                ProtoAdmission {
                    item_index: 1,
                    status: BatchReplaceItemAdmissionStatus::Admitted.into(),
                    old_order_id: 12,
                    replacement_order_id: 99,
                    action_taken: ModifyActionTaken::Replaced.into(),
                    ..Default::default()
                },
                ProtoAdmission {
                    item_index: 2,
                    status: BatchReplaceItemAdmissionStatus::Rejected.into(),
                    old_order_id: 13,
                    code: "ERROR_CODE_ORDER_ALREADY_TERMINAL".into(),
                    ..Default::default()
                },
                ProtoAdmission {
                    item_index: 3,
                    status: BatchReplaceItemAdmissionStatus::Rejected.into(),
                    client_order_id: "missing".into(),
                    code: "ERROR_CODE_ORDER_UNKNOWN".into(),
                    ..Default::default()
                },
            ],
            accepted_count: 2,
            rejected_count: 2,
            ..Default::default()
        };
        let result = batch_replace_from_proto(&msg).unwrap();
        let ids: Vec<(&str, &str)> = result
            .results
            .iter()
            .map(|item| {
                (
                    item.old_order_id.as_str(),
                    item.replacement_order_id.as_str(),
                )
            })
            .collect();
        let (c11, c12, c13, c99) = (
            pid(IdKind::Order, 11),
            pid(IdKind::Order, 12),
            pid(IdKind::Order, 13),
            pid(IdKind::Order, 99),
        );
        assert_eq!(
            ids,
            [
                (c11.as_str(), ""),
                (c12.as_str(), c99.as_str()),
                (c13.as_str(), ""),
                ("", ""),
            ]
        );
    }

    /// A selling order's attached trailing stop buys back at most 85000 and a
    /// buying order's sells with no limit, as the order reads return them.
    fn trailing_limit_order(order_id: u64, side: Side, limit_price_ticks: i64) -> ProtoOrder {
        use crate::proto::orders::v1::{
            AttachedRisk as ProtoAttachedRisk, AttachedRiskTrailingStop, TrailingStopPolicy,
            attached_risk_leg_state::Status, trailing_stop_policy,
        };
        ProtoOrder {
            order_id,
            symbol_id: 1,
            side: side.into(),
            status: OrderStatus::Working.into(),
            attached_risk: ProtoAttachedRisk {
                trailing_stop: AttachedRiskTrailingStop {
                    policy: TrailingStopPolicy {
                        trailing_distance: Some(
                            trailing_stop_policy::TrailingDistance::TrailingDistanceBps(100),
                        ),
                        trigger_price_source: TriggerPriceSource::LastPrice.into(),
                        limit_price_ticks,
                        ..Default::default()
                    }
                    .into(),
                    state: ProtoAttachedRiskLegState {
                        status: Status::Created.into(),
                        trigger_id: Some(order_id + 100),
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
        }
    }

    /// Every order read and the order stream expose the buy-back limit that
    /// GetOrder returns on an attached trailing stop, exactly, and leave it
    /// unset when the server sends none.
    #[test]
    fn order_reads_expose_attached_trailing_stop_limit_price() {
        use crate::codecs::decode::orders_unit_from_proto;
        use crate::models::{AttachedRiskLegState, TrailingDistance};
        use crate::proto::privatews::v1::Unit as ProtoUnit;

        const LIMIT_TICKS: i64 = 85_000_000_000_000;
        let orders = vec![
            trailing_limit_order(7001, Side::Sell, LIMIT_TICKS),
            trailing_limit_order(7002, Side::Buy, 0),
        ];
        let reads: Vec<(&str, Vec<Order>)> = vec![
            (
                "get",
                orders
                    .iter()
                    .map(|order| {
                        get_order_from_proto(&GetOrderResponse {
                            order: order.clone().into(),
                            ..Default::default()
                        })
                        .unwrap()
                        .order
                        .expect("order")
                    })
                    .collect(),
            ),
            (
                "open orders",
                orders_list_from_open(&GetOpenOrdersResponse {
                    orders: orders.clone(),
                    ..Default::default()
                })
                .unwrap()
                .orders,
            ),
            (
                "history",
                orders_list_from_history(&GetOrderHistoryResponse {
                    orders: orders.clone(),
                    ..Default::default()
                })
                .unwrap()
                .orders,
            ),
            (
                "order stream",
                orders_unit_from_proto(&ProtoUnit {
                    orders: orders.clone(),
                    ..Default::default()
                })
                .unwrap()
                .orders,
            ),
        ];
        for (path, orders) in reads {
            let trailing: Vec<_> = orders
                .into_iter()
                .map(|order| {
                    order
                        .attached_risk
                        .and_then(|risk| risk.trailing_stop)
                        .unwrap_or_else(|| panic!("{path}: trailing stop missing"))
                })
                .collect();
            let [sell, buy] = trailing.as_slice() else {
                panic!("{path}: want two orders");
            };
            let limit = sell
                .limit_price
                .as_ref()
                .unwrap_or_else(|| panic!("{path}: sell trailing stop lost its buy-back limit"));
            assert_eq!(limit.as_ticks(), LIMIT_TICKS, "{path}");
            assert_eq!(limit.format(), "85000", "{path}");
            assert!(
                buy.limit_price.is_none(),
                "{path}: buy trailing stop reads a limit"
            );
            for (stop, id) in [(sell, 7001u64), (buy, 7002)] {
                assert_eq!(stop.distance, Some(TrailingDistance::Bps(100)), "{path}");
                assert!(stop.activation_price.is_none(), "{path}");
                assert!(stop.max_slippage.is_none(), "{path}");
                assert_eq!(
                    stop.trigger_price_source,
                    Some(TriggerPriceSourceKind::LastPrice),
                    "{path}"
                );
                let state: &AttachedRiskLegState = stop.state.as_ref().expect("state");
                assert_eq!(state.status, "created", "{path}");
                assert_eq!(
                    state.trigger_id.as_deref(),
                    Some(pid(IdKind::Trigger, id + 100).as_str()),
                    "{path}"
                );
            }
        }
    }

    /// The response times of an order write: the exact `*_ts_ns` field, the
    /// paired `Timestamp` when only it is sent, and 0 when neither is.
    #[test]
    fn order_write_results_carry_their_response_times() {
        use crate::proto::orders::v1::{
            BatchCreateAccepted, BatchCreateResultItem as ProtoBatchCreateItem,
            BatchReplaceAdmissionItem as ProtoAdmission, ModifyActionTaken,
        };
        use buffa_types::google::protobuf::Timestamp;

        const EXACT: u64 = 1_763_164_800_123_456_789;
        let stamp = || Timestamp {
            seconds: 1_763_164_800,
            nanos: 123_456_000,
            ..Default::default()
        };
        const FROM_STAMP: u64 = 1_763_164_800_123_456_000;
        // (ts_ns, Timestamp, expected)
        let cases: [(u64, Option<Timestamp>, u64); 4] = [
            (EXACT, None, EXACT),
            (EXACT, Some(stamp()), EXACT),
            (0, Some(stamp()), FROM_STAMP),
            (0, None, 0),
        ];
        for (ts_ns, ts, want) in cases {
            let create = order_mutation_from_create(&CreateOrderResponse {
                order_id: 7,
                accepted_at_ts_ns: ts_ns,
                accepted_at: ts.clone().into(),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(create.accepted_ts_ns, want, "create {ts_ns} {ts:?}");

            let batch = batch_create_from_proto(&BatchCreateOrdersResponse {
                results: vec![ProtoBatchCreateItem {
                    outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
                        BatchCreateAccepted {
                            order_id: 8,
                            ..Default::default()
                        },
                    ))),
                    ..Default::default()
                }],
                accepted_count: 1,
                ts_ns,
                ts: ts.clone().into(),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(batch.ts_ns, want, "batch create {ts_ns} {ts:?}");

            let modify = modify_order_from_proto(&ModifyOrderResponse {
                action_taken: ModifyActionTaken::Amended.into(),
                old_order_id: 9,
                final_order_id: 9,
                ts_ns,
                ts: ts.clone().into(),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(modify.ts_ns, want, "modify {ts_ns} {ts:?}");

            let replace = batch_replace_from_proto(&BatchReplaceOrdersResponse {
                batch_request_id: 10,
                status: BatchReplaceAdmissionStatus::Admitted.into(),
                results: vec![ProtoAdmission {
                    status: BatchReplaceItemAdmissionStatus::Admitted.into(),
                    old_order_id: 11,
                    action_taken: ModifyActionTaken::Amended.into(),
                    ..Default::default()
                }],
                accepted_count: 1,
                accepted_ts_ns: ts_ns,
                accepted_ts: ts.clone().into(),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(replace.accepted_ts_ns, want, "batch replace {ts_ns} {ts:?}");
        }
        // A time before the epoch reads as unset.
        let before_epoch = order_mutation_from_create(&CreateOrderResponse {
            order_id: 7,
            accepted_at: Some(Timestamp {
                seconds: -5,
                ..Default::default()
            })
            .into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(before_epoch.accepted_ts_ns, 0);
        // A cancel carries no acceptance time.
        let cancel = order_mutation_from_cancel(&CancelOrderResponse {
            order_id: 7,
            status: cancel_order_response::Status::Accepted.into(),
            ts_ns: EXACT,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(cancel.accepted_ts_ns, 0);
    }

    /// An accepted batch item carries the base quantity the server resolved,
    /// as a single create does; a rejected one carries none.
    #[test]
    fn batch_create_accepted_items_carry_the_resolved_base_quantity() {
        use crate::proto::orders::v1::{
            BatchCreateAccepted, BatchCreateRejected,
            BatchCreateResultItem as ProtoBatchCreateItem, ErrorCode,
        };

        let accepted = |order_id: u64, resolved: i64| ProtoBatchCreateItem {
            outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
                BatchCreateAccepted {
                    order_id,
                    resolved_base_qty_scaled: resolved,
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        let result = batch_create_from_proto(&BatchCreateOrdersResponse {
            results: vec![
                accepted(1, 1_000_000),
                accepted(2, 776_079),
                accepted(3, 0),
                ProtoBatchCreateItem {
                    outcome: Some(batch_create_result_item::Outcome::Rejected(Box::new(
                        BatchCreateRejected {
                            error: ErrorDetail {
                                code: ErrorCode::ERROR_CODE_MIN_QTY.into(),
                                ..Default::default()
                            }
                            .into(),
                            ..Default::default()
                        },
                    ))),
                    ..Default::default()
                },
            ],
            accepted_count: 3,
            rejected_count: 1,
            ..Default::default()
        })
        .unwrap();
        let resolved: Vec<Option<i64>> = result
            .results
            .iter()
            .map(|item| item.resolved_base_qty.as_ref().map(|qty| qty.as_scaled()))
            .collect();
        assert_eq!(resolved, [Some(1_000_000), Some(776_079), None, None]);
        // The decoder has no catalog: the service attaches the pair's scale.
        assert!(
            result.results[0]
                .resolved_base_qty
                .as_ref()
                .unwrap()
                .scale()
                .is_none()
        );
    }

    /// A rejected batch replace item names the order already holding its new
    /// client order ID, as a rejected batch create item does.
    #[test]
    fn batch_replace_rejection_exposes_existing_order_id() {
        use crate::proto::orders::v1::{BatchReplaceAdmissionItem as ProtoAdmission, ErrorCode};

        let result = batch_replace_from_proto(&BatchReplaceOrdersResponse {
            batch_request_id: 10,
            status: BatchReplaceAdmissionStatus::Rejected.into(),
            results: vec![
                ProtoAdmission {
                    status: BatchReplaceItemAdmissionStatus::Rejected.into(),
                    old_order_id: 11,
                    code: "CONFLICT_DUPLICATE_CLIENT_ORDER_ID".into(),
                    error: ErrorDetail {
                        code: ErrorCode::ERROR_CODE_CONFLICT_DUPLICATE_CLIENT_ORDER_ID.into(),
                        existing_order_id: Some(77),
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                },
                ProtoAdmission {
                    item_index: 1,
                    status: BatchReplaceItemAdmissionStatus::Rejected.into(),
                    old_order_id: 12,
                    code: "BAD_PRICE".into(),
                    ..Default::default()
                },
            ],
            rejected_count: 2,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            result.results[0].existing_order_id.as_deref(),
            Some(pid(IdKind::Order, 77).as_str())
        );
        assert_eq!(result.results[1].existing_order_id, None);
    }
    /// The cancel-all, cancel-all-after and batch-cancel results carry the
    /// server's response time as `ModifyOrderResult` does: `ts_ns`, or `ts`
    /// when only that is sent, and 0 when the server sent neither. A cancel-all
    /// retry's original time is passed through as the server sent it.
    #[test]
    fn cancel_results_read_the_server_timestamp() {
        use buffa_types::google::protobuf::Timestamp;
        const TS_NS: u64 = 1_700_000_000_123_456_789;
        let ts = || {
            buffa::MessageField::some(Timestamp {
                seconds: 1_700_000_000,
                nanos: 5,
                ..Default::default()
            })
        };
        use cancel_all_orders_response::ListingStatus;
        let cases = [
            (
                "ts_ns",
                TS_NS,
                buffa::MessageField::none(),
                ListingStatus::Included,
                TS_NS,
            ),
            ("ts_ns and ts", TS_NS, ts(), ListingStatus::Included, TS_NS),
            (
                "ts only",
                0,
                ts(),
                ListingStatus::Included,
                1_700_000_000_000_000_005,
            ),
            (
                "retry",
                TS_NS,
                ts(),
                ListingStatus::NotRetainedReadOpenOrders,
                TS_NS,
            ),
            (
                "absent",
                0,
                buffa::MessageField::none(),
                ListingStatus::Included,
                0,
            ),
        ];
        for (name, ts_ns, ts, listing, want) in cases {
            let cancel_all = cancel_all_from_proto(&CancelAllOrdersResponse {
                status: cancel_all_orders_response::Status::Submitted.into(),
                matched_orders: 1,
                submitted_cancels: 1,
                listing_status: listing.into(),
                ts_ns,
                ts: ts.clone(),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(cancel_all.ts_ns, want, "{name}");
            let after = cancel_all_after_from_proto(&CancelAllAfterResponse {
                status: cancel_all_after_response::Status::Armed.into(),
                effective_timeout_sec: 30,
                expires_at_ts_ns: 42,
                ts_ns,
                ts: ts.clone(),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(after.ts_ns, want, "{name}");
            assert_eq!(after.expires_at_ts_ns, "42", "{name}");
            let batch = batch_cancel_from_proto(&BatchCancelOrdersResponse {
                ts_ns,
                ts,
                ..Default::default()
            })
            .unwrap();
            assert_eq!(batch.ts_ns, want, "{name}");
        }
    }

    /// An order an order list placed names its list and its role in it on
    /// every order read; an order no list placed has none.
    #[test]
    fn order_reads_name_their_order_list() {
        use crate::proto::orders::v1::{OrderListMembership as ProtoMembership, OrderListRole};
        let list_id = u64::MAX - 4;
        for (role, want) in [
            (OrderListRole::LIST_WORKING.into(), "working"),
            (OrderListRole::LIST_PENDING.into(), "pending"),
            // A role newer than this SDK.
            (buffa::EnumValue::from(7), "UNKNOWN(7)"),
        ] {
            let msg = ProtoOrder {
                order_id: 11,
                symbol_id: 1,
                status: OrderStatus::Canceled.into(),
                order_list: Some(ProtoMembership {
                    order_list_id: list_id,
                    role,
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            };
            for (path, order) in order_read_paths(msg) {
                assert_eq!(
                    order.order_list,
                    Some(OrderListMembership {
                        order_list_id: pid(IdKind::OrderList, list_id),
                        role: want.into(),
                    }),
                    "{path}"
                );
            }
        }
        let plain = ProtoOrder {
            order_id: 12,
            symbol_id: 1,
            status: OrderStatus::Pending.into(),
            ..Default::default()
        };
        for (path, order) in order_read_paths(plain) {
            assert_eq!(order.order_list, None, "{path}");
        }
    }
}
