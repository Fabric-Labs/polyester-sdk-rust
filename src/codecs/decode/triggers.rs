//! Trigger response decoders.

use super::common::{paired_ts_ns, require_id};
use super::dust::e18_amount;
use super::enums::{enum_value_self_trade_prevention_mode, enum_value_side};
use super::money::{attach_qty_scale, decode_price_ticks, decode_qty_scaled};
use super::orders::u128_field;
use crate::codecs::scalars::TsNs;
use crate::models::{
    BatchCancelTriggersResult, BatchCancelTriggersResultItem, CancelAllTriggersResult,
    CancelOcoResult, CreateOcoResult, MaxSlippage, Trigger, TriggerDetails, TriggerEvent,
    TriggerEventsList, TriggerHold, TriggerLadderDetails, TriggerMutationResult, TriggerPovDetails,
    TriggerStopDetails, TriggerTrailingDetails, TriggerTwapDetails, TriggersList,
};
use crate::proto::orders::v1::{
    FeeAsset, Side as TrailingSide, TriggerDirection, TriggerPriceSource,
};
use crate::proto::triggers::v1::{
    BatchCancelTriggersResponse, CancelAllTriggersResponse, CancelOcoResponse,
    CancelTriggerResponse, ConditionalTrigger, CreateOcoResponse, CreateTriggerResponse,
    GetTriggerResponse, LadderDistribution, LadderOutcome, ListTriggerEventsResponse,
    ListTriggersResponse, ModifyTriggerResponse, PauseTriggerResponse, ResumeTriggerResponse,
    Trigger as ProtoTrigger, TriggerEvent as ProtoTriggerEvent, TriggerEventType,
    TriggerHold as ProtoTriggerHold, TriggerStatus, TriggerType, batch_cancel_triggers_result_item,
    cancel_all_triggers_response, conditional_child_execution, trailing_stop_trigger, trigger,
    trigger_event, trigger_market_ioc, twap_market_ioc, twap_trigger,
};
use crate::public_id::{self as pid, IdKind, fields::triggers_v1 as f};
use crate::types::Price;
use buffa::Enumeration;
use buffa_types::google::protobuf::Timestamp;

pub fn trigger_status_label(status: TriggerStatus) -> &'static str {
    match status {
        TriggerStatus::StatusCreated => "created",
        TriggerStatus::StatusArmed => "armed",
        TriggerStatus::StatusRunning => "running",
        TriggerStatus::StatusCompleted => "completed",
        TriggerStatus::StatusCanceled => "canceled",
        TriggerStatus::StatusFailed => "failed",
        TriggerStatus::StatusPaused => "paused",
        TriggerStatus::StatusUnspecified => "",
    }
}

/// Parse a trigger status filter label into a proto enum.
pub fn trigger_status_from_label(label: &str) -> Result<TriggerStatus, String> {
    match label.trim().to_ascii_lowercase().as_str() {
        "created" => Ok(TriggerStatus::StatusCreated),
        "armed" => Ok(TriggerStatus::StatusArmed),
        "running" => Ok(TriggerStatus::StatusRunning),
        "completed" => Ok(TriggerStatus::StatusCompleted),
        "canceled" => Ok(TriggerStatus::StatusCanceled),
        "failed" => Ok(TriggerStatus::StatusFailed),
        "paused" => Ok(TriggerStatus::StatusPaused),
        other => Err(format!(
            "invalid trigger status {other:?}; expected one of: created, armed, running, completed, canceled, failed, paused"
        )),
    }
}

fn enum_value_trigger_status(value: buffa::EnumValue<TriggerStatus>) -> String {
    value
        .as_known()
        .map(trigger_status_label)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("UNKNOWN({})", value.to_i32()))
}

fn trigger_price_source_label(value: buffa::EnumValue<TriggerPriceSource>) -> String {
    match value.as_known() {
        Some(TriggerPriceSource::LastPrice) => "last".to_owned(),
        Some(TriggerPriceSource::IndexPrice) => "index".to_owned(),
        Some(TriggerPriceSource::MarkPrice) => "mark".to_owned(),
        Some(_) => String::new(),
        None => format!("UNKNOWN({})", value.to_i32()),
    }
}

fn trigger_direction_label(value: buffa::EnumValue<TriggerDirection>) -> String {
    match value.as_known() {
        Some(TriggerDirection::Above) => "above".to_owned(),
        Some(TriggerDirection::Below) => "below".to_owned(),
        Some(_) => String::new(),
        None => format!("UNKNOWN({})", value.to_i32()),
    }
}

fn fee_asset_label(value: buffa::EnumValue<FeeAsset>) -> String {
    match value.as_known() {
        Some(FeeAsset::Quote) => "quote".to_owned(),
        Some(FeeAsset::Base) => "base".to_owned(),
        Some(_) => String::new(),
        None => format!("UNKNOWN({})", value.to_i32()),
    }
}

fn ladder_distribution_label(value: buffa::EnumValue<LadderDistribution>) -> String {
    match value.as_known() {
        Some(LadderDistribution::EVEN) => "even".to_owned(),
        Some(LadderDistribution::LINEAR_INCREASING) => "linear_increasing".to_owned(),
        Some(LadderDistribution::LINEAR_DECREASING) => "linear_decreasing".to_owned(),
        Some(LadderDistribution::EXPONENTIAL) => "exponential".to_owned(),
        Some(LadderDistribution::CUSTOM) => "custom".to_owned(),
        Some(LadderDistribution::LADDER_DISTRIBUTION_UNSPECIFIED) => String::new(),
        None => format!("UNKNOWN({})", value.to_i32()),
    }
}

/// An ended ladder's placement outcome; `None` while it runs
/// (`LADDER_OUTCOME_UNSPECIFIED`).
fn ladder_outcome_label(value: buffa::EnumValue<LadderOutcome>) -> Option<String> {
    match value.as_known() {
        Some(LadderOutcome::LADDER_OUTCOME_UNSPECIFIED) => None,
        Some(LadderOutcome::ALL_ADMITTED) => Some("all_admitted".to_owned()),
        Some(LadderOutcome::MIXED_REJECTIONS) => Some("mixed_rejections".to_owned()),
        Some(LadderOutcome::ALL_CHILDREN_REJECTED) => Some("all_children_rejected".to_owned()),
        None => Some(format!("UNKNOWN({})", value.to_i32())),
    }
}

fn clone_timestamp(ts: Option<&Timestamp>) -> Option<Timestamp> {
    ts.map(|t| Timestamp {
        seconds: t.seconds,
        nanos: t.nanos,
        ..Default::default()
    })
}

fn enum_label<T: Enumeration>(value: &buffa::EnumValue<T>, unknown_prefix: &str) -> String {
    match value.as_known() {
        Some(known) if known.to_i32() == 0 => String::new(),
        Some(known) => {
            let name = known.proto_name();
            for prefix in ["TRIGGER_CANCEL_REASON_", "TRIGGER_FAILURE_REASON_"] {
                if let Some(rest) = name.strip_prefix(prefix) {
                    return rest.to_ascii_lowercase();
                }
            }
            name.to_ascii_lowercase()
        }
        None => format!("{unknown_prefix}({})", value.to_i32()),
    }
}

fn trigger_terminal_reasons(reason: Option<&trigger::TerminalReason>) -> (String, String) {
    match reason {
        Some(trigger::TerminalReason::CancelReason(value)) => (
            enum_label(value, "UNKNOWN_TRIGGER_CANCEL_REASON"),
            String::new(),
        ),
        Some(trigger::TerminalReason::FailureReason(value)) => {
            (String::new(), trigger_failure_label(value))
        }
        None => (String::new(), String::new()),
    }
}

/// A trigger's failure or fire refusal reason label.
fn trigger_failure_label<T: Enumeration>(value: &buffa::EnumValue<T>) -> String {
    enum_label(value, "UNKNOWN_TRIGGER_FAILURE_REASON")
}

fn trigger_event_terminal_reasons(
    reason: Option<&trigger_event::TerminalReason>,
) -> (String, String) {
    match reason {
        Some(trigger_event::TerminalReason::CancelReason(value)) => (
            enum_label(value, "UNKNOWN_TRIGGER_CANCEL_REASON"),
            String::new(),
        ),
        Some(trigger_event::TerminalReason::FailureReason(value)) => {
            (String::new(), trigger_failure_label(value))
        }
        None => (String::new(), String::new()),
    }
}

fn trigger_details_from_proto(
    msg: &ProtoTrigger,
    symbol: Option<String>,
    symbol_id_opt: Option<u32>,
) -> crate::errors::Result<Option<TriggerDetails>> {
    Ok(match msg.runtime_details.as_ref() {
        Some(trigger::RuntimeDetails::Stop(stop)) => {
            Some(TriggerDetails::Stop(TriggerStopDetails {
                trigger_price: decode_price_ticks(stop.trigger_price_ticks, symbol.clone()),
                trigger_price_source: trigger_price_source_label(stop.trigger_price_source),
                trigger_direction: trigger_direction_label(stop.trigger_direction),
            }))
        }
        Some(trigger::RuntimeDetails::Trailing(trailing)) => {
            Some(TriggerDetails::Trailing(TriggerTrailingDetails {
                trailing_distance: if trailing.trailing_distance_ticks > 0 {
                    decode_price_ticks(trailing.trailing_distance_ticks, symbol.clone())
                } else {
                    None
                },
                trailing_distance_bps: trailing.trailing_distance_bps,
                activation_price: if trailing.activation_price_ticks > 0 {
                    decode_price_ticks(trailing.activation_price_ticks, symbol.clone())
                } else {
                    None
                },
                peak_price: if trailing.peak_price_ticks > 0 {
                    decode_price_ticks(trailing.peak_price_ticks, symbol.clone())
                } else {
                    None
                },
                trough_price: if trailing.trough_price_ticks > 0 {
                    decode_price_ticks(trailing.trough_price_ticks, symbol.clone())
                } else {
                    None
                },
                trigger_price: trailing
                    .trigger_price_ticks
                    .filter(|ticks| *ticks > 0)
                    .and_then(|ticks| decode_price_ticks(ticks, symbol.clone())),
                max_slippage: if trailing.max_slippage_ticks > 0 {
                    decode_price_ticks(trailing.max_slippage_ticks, symbol.clone())
                } else {
                    None
                },
                max_slippage_bps: trailing.max_slippage_bps,
                trigger_price_source: trigger_price_source_label(trailing.trigger_price_source),
                trigger_direction: trigger_direction_label(trailing.trigger_direction),
            }))
        }
        Some(trigger::RuntimeDetails::TwapState(twap)) => {
            Some(TriggerDetails::Twap(TriggerTwapDetails {
                twap_duration_ms: twap.twap_duration_ms,
                twap_slice_interval_ms: twap.twap_slice_interval_ms,
                slice_idx: twap.slice_idx,
                slice_count: twap.slice_count,
                executed_qty: decode_qty_scaled(
                    twap.executed_qty_scaled,
                    None,
                    symbol.clone(),
                    symbol_id_opt,
                    "Trigger.twap_state.executed_qty_scaled",
                )?,
                // twap_state carries neither: they are the configuration's.
                jitter_enabled: twap_configuration(msg).is_some_and(|c| c.jitter_enabled),
                slice_size_variance_bps: twap_configuration(msg)
                    .map_or(0, |c| c.slice_size_variance_bps),
            }))
        }
        Some(trigger::RuntimeDetails::PovState(pov)) => {
            Some(TriggerDetails::Pov(TriggerPovDetails {
                executed_qty: decode_qty_scaled(
                    pov.executed_qty_scaled,
                    None,
                    symbol.clone(),
                    symbol_id_opt,
                    "Trigger.pov_state.executed_qty_scaled",
                )?,
                eligible_volume_scaled: u128_field(pov.eligible_volume_scaled.as_option()),
                slices_placed: pov.slices_placed,
                beyond_limit: pov.beyond_limit,
                expires_at: clone_timestamp(pov.expires_at.as_option()),
                ..pov_config_details(msg)
            }))
        }
        Some(trigger::RuntimeDetails::LadderState(ladder)) => {
            Some(TriggerDetails::Ladder(TriggerLadderDetails {
                ladder_price_min: if ladder.ladder_price_min_ticks > 0 {
                    decode_price_ticks(ladder.ladder_price_min_ticks, symbol.clone())
                } else {
                    None
                },
                ladder_price_max: if ladder.ladder_price_max_ticks > 0 {
                    decode_price_ticks(ladder.ladder_price_max_ticks, symbol.clone())
                } else {
                    None
                },
                ladder_levels: ladder.ladder_levels,
                ladder_distribution: ladder_distribution_label(ladder.ladder_distribution),
                custom_prices: ladder.custom_prices,
                executed_levels: ladder.executed_levels,
                executed_qty: decode_qty_scaled(
                    ladder.executed_qty_scaled,
                    None,
                    symbol.clone(),
                    symbol_id_opt,
                    "Trigger.ladder_state.executed_qty_scaled",
                )?,
                requested_levels: ladder.requested_levels,
                placed_levels: ladder.placed_levels,
                rejected_levels: ladder.rejected_levels,
                canceled_levels: ladder.canceled_levels,
                outcome: ladder_outcome_label(ladder.outcome),
            }))
        }
        // A POV read without its progress still names its settings.
        None => match msg.configuration.as_ref() {
            Some(trigger::Configuration::Pov(_)) => {
                Some(TriggerDetails::Pov(pov_config_details(msg)))
            }
            _ => None,
        },
    })
}

/// A TWAP's configuration (`Trigger.twap`), when the trigger carries one.
fn twap_configuration(msg: &ProtoTrigger) -> Option<&crate::proto::triggers::v1::TwapTrigger> {
    match msg.configuration.as_ref() {
        Some(trigger::Configuration::Twap(twap)) => Some(twap),
        _ => None,
    }
}

/// A POV's details with the settings its configuration carries and no
/// progress; zero settings when the configuration is not a POV's.
fn pov_config_details(msg: &ProtoTrigger) -> TriggerPovDetails {
    let (rate, duration) = match msg.configuration.as_ref() {
        Some(trigger::Configuration::Pov(pov)) => (pov.participation_rate_bps, pov.duration_ms),
        _ => (0, 0),
    };
    TriggerPovDetails {
        pov_participation_rate_bps: rate,
        pov_duration_ms: duration,
        executed_qty: None,
        eligible_volume_scaled: "0".to_owned(),
        slices_placed: 0,
        beyond_limit: false,
        expires_at: None,
    }
}

fn trigger_price_from_details(details: &Option<TriggerDetails>) -> Option<Price> {
    match details {
        Some(TriggerDetails::Stop(stop)) => stop.trigger_price.clone(),
        _ => None,
    }
}

/// Flat public trigger fields derived from the immutable `Configuration` oneof.
#[derive(Default)]
struct TriggerConfigProjection {
    trigger_type: String,
    side: String,
    order_type: String,
    time_in_force: String,
    post_only: bool,
    limit_price: Option<Price>,
    trigger_price: Option<Price>,
    max_slippage: Option<MaxSlippage>,
}

/// Derive flat child fields (side/order_type/tif/post_only/limit_price) from a
/// stop-loss / take-profit `ConditionalTrigger` configuration.
fn conditional_child_projection(
    cond: &ConditionalTrigger,
    symbol: Option<String>,
) -> (
    String,
    String,
    String,
    bool,
    Option<Price>,
    Option<MaxSlippage>,
) {
    let side = enum_value_side(cond.side).to_owned();
    let mut max_slippage = None;
    let mut order_type = String::new();
    let mut time_in_force = String::new();
    let mut post_only = false;
    let mut limit_price = None;
    if let Some(child) = cond.child.as_option() {
        match child.execution.as_ref() {
            Some(conditional_child_execution::Execution::MarketIoc(market)) => {
                order_type = "market".to_owned();
                time_in_force = "ioc".to_owned();
                max_slippage = market.max_slippage.as_ref().map(|cap| match cap {
                    trigger_market_ioc::MaxSlippage::MaxSlippageTicks(ticks) => {
                        MaxSlippage::Ticks(*ticks)
                    }
                    trigger_market_ioc::MaxSlippage::MaxSlippageBps(bps) => MaxSlippage::Bps(*bps),
                });
            }
            Some(conditional_child_execution::Execution::LimitGtc(limit)) => {
                order_type = "limit".to_owned();
                time_in_force = "gtc".to_owned();
                post_only = limit.post_only;
                limit_price = decode_price_ticks(limit.price_ticks, symbol);
            }
            Some(conditional_child_execution::Execution::LimitIoc(limit)) => {
                order_type = "limit".to_owned();
                time_in_force = "ioc".to_owned();
                limit_price = decode_price_ticks(limit.price_ticks, symbol);
            }
            Some(conditional_child_execution::Execution::LimitFok(limit)) => {
                order_type = "limit".to_owned();
                time_in_force = "fok".to_owned();
                limit_price = decode_price_ticks(limit.price_ticks, symbol);
            }
            None => {}
        }
    }
    (
        side,
        order_type,
        time_in_force,
        post_only,
        limit_price,
        max_slippage,
    )
}

/// Derive the flat public trigger fields (type/side/order_type/tif/post_only/
/// limit_price/trigger_price) from the immutable `Configuration` oneof.
fn trigger_config_projection(
    msg: &ProtoTrigger,
    symbol: Option<String>,
) -> TriggerConfigProjection {
    let mut proj = TriggerConfigProjection::default();
    match msg.configuration.as_ref() {
        Some(trigger::Configuration::StopLoss(cond)) => {
            proj.trigger_type = "stop_loss".to_owned();
            let (side, order_type, tif, post_only, limit_price, max_slippage) =
                conditional_child_projection(cond, symbol.clone());
            proj.side = side;
            proj.order_type = order_type;
            proj.time_in_force = tif;
            proj.post_only = post_only;
            proj.limit_price = limit_price;
            proj.max_slippage = max_slippage;
            if cond.trigger_price_ticks != 0 {
                proj.trigger_price = decode_price_ticks(cond.trigger_price_ticks, symbol);
            }
        }
        Some(trigger::Configuration::TakeProfit(cond)) => {
            proj.trigger_type = "take_profit".to_owned();
            let (side, order_type, tif, post_only, limit_price, max_slippage) =
                conditional_child_projection(cond, symbol.clone());
            proj.side = side;
            proj.order_type = order_type;
            proj.time_in_force = tif;
            proj.post_only = post_only;
            proj.limit_price = limit_price;
            proj.max_slippage = max_slippage;
            if cond.trigger_price_ticks != 0 {
                proj.trigger_price = decode_price_ticks(cond.trigger_price_ticks, symbol);
            }
        }
        Some(trigger::Configuration::TrailingStop(trailing)) => {
            // A SELL trailing stop fires a market IOC child. A BUY one,
            // standalone or attached to an order that sells, fires an IOC
            // limit child at its maximum price (or at its slippage cap above
            // the fire price when that is lower).
            proj.trigger_type = "trailing_stop".to_owned();
            proj.side = enum_value_side(trailing.side).to_owned();
            if proj.side.is_empty() {
                proj.side = "sell".to_owned();
            }
            proj.time_in_force = "ioc".to_owned();
            let max_price = decode_price_ticks(trailing.limit_price_ticks, symbol);
            if trailing.side.as_known() == Some(TrailingSide::Buy) && max_price.is_some() {
                proj.order_type = "limit".to_owned();
                proj.limit_price = max_price;
            } else {
                proj.order_type = "market".to_owned();
            }
            proj.max_slippage = trailing.max_slippage.as_ref().map(|cap| match cap {
                trailing_stop_trigger::MaxSlippage::MaxSlippageTicks(ticks) => {
                    MaxSlippage::Ticks(*ticks)
                }
                trailing_stop_trigger::MaxSlippage::MaxSlippageBps(bps) => MaxSlippage::Bps(*bps),
            });
        }
        Some(trigger::Configuration::Twap(twap)) => {
            proj.trigger_type = "twap".to_owned();
            proj.side = enum_value_side(twap.side).to_owned();
            match twap.execution.as_ref() {
                Some(twap_trigger::Execution::LimitGtc(limit)) => {
                    proj.order_type = "limit".to_owned();
                    proj.time_in_force = "gtc".to_owned();
                    proj.limit_price = decode_price_ticks(limit.price_ticks, symbol);
                }
                Some(twap_trigger::Execution::MarketIoc(market)) => {
                    proj.order_type = "market".to_owned();
                    proj.time_in_force = "ioc".to_owned();
                    // Each slice's cap; `None` leaves the pair's default.
                    proj.max_slippage = market.max_slippage.as_ref().map(|cap| match cap {
                        twap_market_ioc::MaxSlippage::MaxSlippageTicks(ticks) => {
                            MaxSlippage::Ticks(*ticks)
                        }
                        twap_market_ioc::MaxSlippage::MaxSlippageBps(bps) => MaxSlippage::Bps(*bps),
                    });
                }
                None => {}
            }
        }
        Some(trigger::Configuration::Pov(pov)) => {
            // Every slice is an IOC limit order at the POV's limit price.
            proj.trigger_type = "pov".to_owned();
            proj.side = enum_value_side(pov.side).to_owned();
            proj.order_type = "limit".to_owned();
            proj.time_in_force = "ioc".to_owned();
            proj.limit_price = decode_price_ticks(pov.limit_price_ticks, symbol);
        }
        // A ladder carries no configuration: its summary is in
        // `ladder_state`.
        None => {
            if let Some(trigger::RuntimeDetails::LadderState(ladder)) = msg.runtime_details.as_ref()
            {
                proj.trigger_type = "ladder".to_owned();
                proj.side = enum_value_side(ladder.side).to_owned();
                proj.order_type = "limit".to_owned();
                proj.time_in_force = "gtc".to_owned();
                proj.post_only = ladder.post_only;
            }
        }
    }
    proj
}

/// A trailing stop's cap from its runtime details, for a trigger that carries
/// no configuration; the configuration's cap is read first.
fn trailing_details_cap(
    configuration: Option<&trigger::Configuration>,
    details: Option<&TriggerDetails>,
) -> Option<MaxSlippage> {
    let (None, Some(TriggerDetails::Trailing(trailing))) = (configuration, details) else {
        return None;
    };
    match (&trailing.max_slippage, trailing.max_slippage_bps) {
        (Some(ticks), _) => Some(MaxSlippage::Ticks(ticks.as_ticks())),
        (None, bps) if bps > 0 => Some(MaxSlippage::Bps(bps)),
        _ => None,
    }
}

/// # Errors
///
/// [`crate::Error::ResponseContract`] when a quantity is negative or the held
/// amount is past what an [`crate::AssetAmount`] holds.
pub fn trigger_from_proto(msg: &ProtoTrigger) -> crate::errors::Result<Trigger> {
    let symbol_id = msg.symbol_id;
    let symbol_id_opt = if symbol_id == 0 {
        None
    } else {
        Some(symbol_id)
    };
    let details = trigger_details_from_proto(msg, None, symbol_id_opt)?;
    let proj = trigger_config_projection(msg, None);
    // Fall back to stop runtime details for the trigger-price convenience field.
    let trigger_price = proj
        .trigger_price
        .clone()
        .or_else(|| trigger_price_from_details(&details));
    let (cancel_reason, failure_reason) = trigger_terminal_reasons(msg.terminal_reason.as_ref());
    Ok(Trigger {
        trigger_id: pid::text(f::trigger::TRIGGER_ID, msg.trigger_id),
        // Empty for the main account (0 on the wire).
        subaccount_id: pid::text(f::trigger::SUBACCOUNT_ID, msg.subaccount_id),
        symbol_id,
        symbol: String::new(),
        trigger_type: proj.trigger_type,
        status: enum_value_trigger_status(msg.status),
        parent_order_id: pid::optional_text(f::trigger::PARENT_ORDER_ID, msg.parent_order_id),
        // Zero is no OCO: it reads as `None`, never as an ID.
        order_list_id: pid::optional_text(f::trigger::ORDER_LIST_ID, msg.order_list_id),
        client_list_id: msg.client_list_id.clone(),
        side: proj.side,
        order_type: proj.order_type,
        time_in_force: proj.time_in_force,
        qty: decode_qty_scaled(
            msg.qty_scaled,
            None,
            None,
            symbol_id_opt,
            "Trigger.qty_scaled",
        )?,
        limit_price: proj.limit_price,
        fee_asset: fee_asset_label(msg.fee_asset),
        self_trade_prevention_mode: enum_value_self_trade_prevention_mode(
            msg.self_trade_prevention_mode,
        ),
        post_only: proj.post_only,
        trigger_price,
        max_slippage: proj
            .max_slippage
            .or_else(|| trailing_details_cap(msg.configuration.as_ref(), details.as_ref())),
        client_trigger_id: msg.client_trigger_id.clone(),
        created_at: clone_timestamp(msg.created_at.as_option()),
        updated_at: clone_timestamp(msg.updated_at.as_option()),
        armed_at: clone_timestamp(msg.armed_at.as_option()),
        completed_at: clone_timestamp(msg.completed_at.as_option()),
        cancel_reason,
        failure_reason,
        details,
        version: (msg.version != 0).then_some(msg.version),
        hold: msg.hold.as_option().map(trigger_hold).transpose()?,
        fire_refusal_reason: msg
            .fire_refusal_reason
            .as_ref()
            .map(trigger_failure_label)
            .unwrap_or_default(),
    })
}

/// What a trigger holds itself of the trading balance.
fn trigger_hold(msg: &ProtoTriggerHold) -> crate::errors::Result<TriggerHold> {
    Ok(TriggerHold {
        asset_id: msg.asset_id,
        amount: e18_amount(
            "GetTrigger",
            "hold.amount",
            msg.amount.as_option(),
            (msg.asset_id != 0).then_some(msg.asset_id),
        )?,
    })
}

/// Gives a read trigger's quantities (`qty` and a TWAP's, ladder's or POV's
/// `executed_qty`) the pair's base quantity scale (`base_scale`, from the
/// catalogs by `symbol_id`); the wire carries none.
pub(crate) fn attach_trigger_scale(trigger: &mut Trigger, base_scale: Option<u32>) {
    attach_qty_scale(&mut trigger.qty, base_scale);
    match trigger.details.as_mut() {
        Some(TriggerDetails::Twap(twap)) => attach_qty_scale(&mut twap.executed_qty, base_scale),
        Some(TriggerDetails::Ladder(ladder)) => {
            attach_qty_scale(&mut ladder.executed_qty, base_scale)
        }
        Some(TriggerDetails::Pov(pov)) => attach_qty_scale(&mut pov.executed_qty, base_scale),
        _ => {}
    }
}

/// A read trigger, refused with `Error::ResponseContract` without its ID.
pub(crate) fn required_trigger(
    operation: &str,
    msg: &ProtoTrigger,
) -> crate::errors::Result<Trigger> {
    require_id(operation, "trigger_id", msg.trigger_id)?;
    trigger_from_proto(msg)
}

pub fn triggers_list_from_proto(msg: &ListTriggersResponse) -> crate::errors::Result<TriggersList> {
    let triggers = msg
        .triggers
        .iter()
        .map(|trigger| required_trigger("ListTriggers", trigger))
        .collect::<crate::errors::Result<Vec<_>>>()?;
    let total = triggers.len();
    Ok(TriggersList {
        triggers,
        total,
        next_page_token: msg.next_page_token.clone(),
    })
}

/// Decode a `GetTrigger` answer. A reply without its trigger, or a trigger
/// without its ID, is refused with `Error::ResponseContract`: a trigger that
/// does not exist is refused by the API with its own error, never answered
/// with an empty success. The result is never `None`.
pub fn get_trigger_from_proto(msg: &GetTriggerResponse) -> crate::errors::Result<Option<Trigger>> {
    let trigger = msg
        .trigger
        .as_option()
        .ok_or_else(|| crate::Error::response_contract("GetTrigger", "missing trigger"))?;
    required_trigger("GetTrigger", trigger).map(Some)
}

/// A cancel, pause, resume or modify; its time is `ts_ns`, else its paired
/// `ts` ([`paired_ts_ns`]). A dry run's carries its result and status
/// `dry_run`, with no trigger status.
fn trigger_mutation(
    operation: &str,
    kind: IdKind,
    trigger_id: u64,
    status: buffa::EnumValue<TriggerStatus>,
    ts_ns: u64,
    ts: Option<&Timestamp>,
    dry_run: &buffa::MessageField<crate::proto::orders::v1::DryRunResult>,
) -> crate::errors::Result<TriggerMutationResult> {
    require_id(operation, "trigger_id", trigger_id)?;
    let dry_run_result = super::orders::optional_dry_run(operation, dry_run)?;
    let status = if dry_run_result.is_some() {
        "dry_run".to_owned()
    } else {
        enum_value_trigger_status(status)
    };
    if status.is_empty() {
        return Err(crate::Error::transport(
            "invalid trigger mutation response: missing status",
        ));
    }
    Ok(TriggerMutationResult {
        trigger_id: pid::text(kind, trigger_id),
        client_trigger_id: String::new(),
        status,
        accepted_ts_ns: 0,
        ts_ns: paired_ts_ns(ts_ns, ts),
        dry_run_result,
    })
}

/// `CreateTriggerResponse` acknowledges admission only and no longer carries a
/// status field; synthesize `"accepted"`.
pub fn trigger_mutation_from_create(
    msg: &CreateTriggerResponse,
) -> crate::errors::Result<TriggerMutationResult> {
    require_id("CreateTrigger", "trigger_id", msg.trigger_id)?;
    if msg.client_trigger_id.trim().is_empty() {
        return Err(crate::Error::transport(
            "invalid CreateTrigger response: missing client_trigger_id",
        ));
    }
    Ok(TriggerMutationResult {
        trigger_id: pid::text(f::create_trigger_response::TRIGGER_ID, msg.trigger_id),
        client_trigger_id: msg.client_trigger_id.clone(),
        status: "accepted".to_owned(),
        accepted_ts_ns: paired_ts_ns(msg.accepted_at_ts_ns, msg.accepted_at.as_option()),
        ts_ns: 0,
        dry_run_result: None,
    })
}

pub fn trigger_mutation_from_cancel(
    msg: &CancelTriggerResponse,
) -> crate::errors::Result<TriggerMutationResult> {
    trigger_mutation(
        "CancelTrigger",
        f::cancel_trigger_response::TRIGGER_ID,
        msg.trigger_id,
        msg.status,
        msg.ts_ns,
        msg.ts.as_option(),
        &msg.dry_run_result,
    )
}

pub fn trigger_mutation_from_pause(
    msg: &PauseTriggerResponse,
) -> crate::errors::Result<TriggerMutationResult> {
    trigger_mutation(
        "PauseTrigger",
        f::pause_trigger_response::TRIGGER_ID,
        msg.trigger_id,
        msg.status,
        msg.ts_ns,
        msg.ts.as_option(),
        &msg.dry_run_result,
    )
}

pub fn trigger_mutation_from_resume(
    msg: &ResumeTriggerResponse,
) -> crate::errors::Result<TriggerMutationResult> {
    trigger_mutation(
        "ResumeTrigger",
        f::resume_trigger_response::TRIGGER_ID,
        msg.trigger_id,
        msg.status,
        msg.ts_ns,
        msg.ts.as_option(),
        &msg.dry_run_result,
    )
}

pub fn trigger_mutation_from_modify(
    msg: &ModifyTriggerResponse,
) -> crate::errors::Result<TriggerMutationResult> {
    trigger_mutation(
        "ModifyTrigger",
        f::modify_trigger_response::TRIGGER_ID,
        msg.trigger_id,
        msg.status,
        msg.ts_ns,
        msg.ts.as_option(),
        &msg.dry_run_result,
    )
}

/// `CreateOcoResponse` acknowledges the OCO and both legs; an answer missing
/// any of their IDs or the echoed client OCO ID is refused.
pub fn create_oco_from_proto(msg: &CreateOcoResponse) -> crate::errors::Result<CreateOcoResult> {
    require_id("CreateOco", "order_list_id", msg.order_list_id)?;
    require_id(
        "CreateOco",
        "take_profit_trigger_id",
        msg.take_profit_trigger_id,
    )?;
    require_id(
        "CreateOco",
        "stop_loss_trigger_id",
        msg.stop_loss_trigger_id,
    )?;
    if msg.client_list_id.is_empty() {
        return Err(crate::Error::transport(
            "invalid CreateOco response: missing client_list_id",
        ));
    }
    Ok(CreateOcoResult {
        order_list_id: pid::text(f::create_oco_response::ORDER_LIST_ID, msg.order_list_id),
        client_list_id: msg.client_list_id.clone(),
        take_profit_trigger_id: pid::text(
            f::create_oco_response::TAKE_PROFIT_TRIGGER_ID,
            msg.take_profit_trigger_id,
        ),
        stop_loss_trigger_id: pid::text(
            f::create_oco_response::STOP_LOSS_TRIGGER_ID,
            msg.stop_loss_trigger_id,
        ),
        accepted_ts_ns: paired_ts_ns(msg.accepted_at_ts_ns, msg.accepted_at.as_option()),
    })
}

pub fn cancel_oco_from_proto(msg: &CancelOcoResponse) -> crate::errors::Result<CancelOcoResult> {
    require_id("CancelOco", "order_list_id", msg.order_list_id)?;
    let dry_run_result = super::orders::optional_dry_run("CancelOco", &msg.dry_run_result)?;
    let status = if dry_run_result.is_some() {
        "dry_run".to_owned()
    } else {
        enum_value_trigger_status(msg.status)
    };
    if status.is_empty() {
        return Err(crate::Error::transport(
            "invalid CancelOco response: missing status",
        ));
    }
    Ok(CancelOcoResult {
        order_list_id: pid::text(f::cancel_oco_response::ORDER_LIST_ID, msg.order_list_id),
        status,
        ts_ns: paired_ts_ns(msg.ts_ns, msg.ts.as_option()),
        dry_run_result,
    })
}

fn batch_cancel_triggers_item_status_name(
    status: &buffa::EnumValue<batch_cancel_triggers_result_item::Status>,
) -> Option<&'static str> {
    match status.as_known()? {
        batch_cancel_triggers_result_item::Status::Accepted => Some("accepted"),
        batch_cancel_triggers_result_item::Status::Rejected => Some("rejected"),
        batch_cancel_triggers_result_item::Status::StatusUnspecified => None,
    }
}

/// Per-trigger results of a batch cancel, as `batch_cancel_from_proto` reads
/// a batch order cancel: an item with an unknown status, or counts that do not
/// add up to the items, are refused.
pub fn batch_cancel_triggers_from_proto(
    msg: &BatchCancelTriggersResponse,
) -> crate::errors::Result<BatchCancelTriggersResult> {
    let mut accepted = 0u32;
    let mut rejected = 0u32;
    let mut results = Vec::with_capacity(msg.results.len());
    for item in &msg.results {
        let status = batch_cancel_triggers_item_status_name(&item.status).ok_or_else(|| {
            crate::Error::response_contract(
                "BatchCancelTriggers",
                format!("unknown item status {}", item.status.to_i32()),
            )
        })?;
        match status {
            "accepted" => accepted += 1,
            "rejected" => rejected += 1,
            _ => unreachable!("known batch cancel status"),
        }
        // Each item echoes the trigger ID it was asked to cancel.
        require_id("BatchCancelTriggers", "trigger_id", item.trigger_id)?;
        results.push(BatchCancelTriggersResultItem {
            status: status.to_owned(),
            trigger_id: pid::text(
                f::batch_cancel_triggers_result_item::TRIGGER_ID,
                item.trigger_id,
            ),
            code: crate::errors::order_refusal_code(item.error.as_option(), &item.code),
            rate_limit: item.error.as_option().and_then(|err| {
                err.rate_limit
                    .as_option()
                    .map(super::rate_limit_detail_from_proto)
            }),
            violations: super::orders::field_violations_from_proto(item.error.as_option()),
        });
    }
    if accepted != msg.accepted_count
        || rejected != msg.rejected_count
        || usize::try_from(accepted + rejected).ok() != Some(results.len())
    {
        return Err(crate::Error::response_contract(
            "BatchCancelTriggers",
            format!(
                "response counts mismatch: decoded {accepted} accepted/{rejected} rejected for {} results, server reported {}/{}",
                results.len(),
                msg.accepted_count,
                msg.rejected_count
            ),
        ));
    }
    Ok(BatchCancelTriggersResult {
        results,
        accepted_count: msg.accepted_count,
        rejected_count: msg.rejected_count,
        ts_ns: paired_ts_ns(msg.ts_ns, msg.ts.as_option()),
    })
}

/// Decode a `CancelAllTriggers` answer, refused with
/// `Error::ResponseContract` when its status is unset or unknown.
pub fn cancel_all_triggers_from_proto(
    msg: &CancelAllTriggersResponse,
) -> crate::errors::Result<CancelAllTriggersResult> {
    use cancel_all_triggers_response::Status;
    let status = match msg.status.as_known() {
        Some(Status::SUBMITTED) => "submitted",
        Some(Status::DRY_RUN) => "dry_run",
        _ => {
            return Err(crate::Error::response_contract(
                "CancelAllTriggers",
                format!("unknown status {}", msg.status.to_i32()),
            ));
        }
    };
    Ok(CancelAllTriggersResult {
        status: status.to_owned(),
        matched_triggers: msg.matched_triggers,
        ts_ns: paired_ts_ns(msg.ts_ns, msg.ts.as_option()),
    })
}

fn trigger_event_type_label(value: buffa::EnumValue<TriggerEventType>) -> String {
    match value.as_known() {
        Some(TriggerEventType::EventFired) => "fired".to_owned(),
        Some(TriggerEventType::EventCanceled) => "canceled".to_owned(),
        Some(TriggerEventType::EventUpdated) => "updated".to_owned(),
        Some(TriggerEventType::EventFailed) => "failed".to_owned(),
        Some(TriggerEventType::EventActivated) => "activated".to_owned(),
        Some(TriggerEventType::EventArmed) => "armed".to_owned(),
        Some(TriggerEventType::EventFireRefused) => "fire_refused".to_owned(),
        Some(TriggerEventType::EventExitModified) => "exit_modified".to_owned(),
        Some(TriggerEventType::EventUnspecified) => String::new(),
        None => format!("UNKNOWN({})", value.to_i32()),
    }
}

fn trigger_type_label(value: buffa::EnumValue<TriggerType>) -> String {
    match value.as_known() {
        Some(TriggerType::TriggerTypeUnspecified) => String::new(),
        Some(known) => known
            .proto_name()
            .trim_start_matches("TRIGGER_TYPE_")
            .to_ascii_lowercase(),
        None => format!("UNKNOWN({})", value.to_i32()),
    }
}

/// Parse a trigger event type filter label into a proto enum.
pub fn trigger_event_type_from_label(label: &str) -> Result<TriggerEventType, String> {
    match label.trim().to_ascii_lowercase().as_str() {
        "fired" => Ok(TriggerEventType::EventFired),
        "canceled" => Ok(TriggerEventType::EventCanceled),
        "updated" => Ok(TriggerEventType::EventUpdated),
        "failed" => Ok(TriggerEventType::EventFailed),
        "activated" => Ok(TriggerEventType::EventActivated),
        "armed" => Ok(TriggerEventType::EventArmed),
        "fire_refused" => Ok(TriggerEventType::EventFireRefused),
        "exit_modified" => Ok(TriggerEventType::EventExitModified),
        other => Err(format!(
            "invalid trigger event type {other:?}; expected one of: fired, canceled, updated, failed, activated, armed, fire_refused, exit_modified"
        )),
    }
}

pub fn trigger_event_from_proto(msg: &ProtoTriggerEvent) -> crate::errors::Result<TriggerEvent> {
    let (cancel_reason, failure_reason) =
        trigger_event_terminal_reasons(msg.terminal_reason.as_ref());
    Ok(TriggerEvent {
        trigger_id: pid::text(f::trigger_event::TRIGGER_ID, msg.trigger_id),
        subaccount_id: pid::text(f::trigger_event::SUBACCOUNT_ID, msg.subaccount_id),
        symbol_id: msg.symbol_id,
        trigger_type: trigger_type_label(msg.trigger_type),
        event_type: trigger_event_type_label(msg.event_type),
        ts_ns: TsNs::from_wire(msg.ts_ns, "TriggerEvent.ts_ns")?.optional_string(),
        child_seq: msg.child_seq,
        child_order_id: pid::text(f::trigger_event::CHILD_ORDER_ID, msg.child_order_id),
        fire_price: msg
            .fire_price_ticks
            .and_then(|ticks| decode_price_ticks(ticks, None)),
        cancel_reason,
        failure_reason,
        fire_refusal_reason: msg
            .fire_refusal_reason
            .as_ref()
            .map(trigger_failure_label)
            .unwrap_or_default(),
    })
}

pub fn trigger_events_list_from_proto(
    msg: &ListTriggerEventsResponse,
) -> crate::errors::Result<TriggerEventsList> {
    Ok(TriggerEventsList {
        events: msg
            .events
            .iter()
            .map(|event| {
                require_id("ListTriggerEvents", "trigger_id", event.trigger_id)?;
                trigger_event_from_proto(event)
            })
            .collect::<crate::errors::Result<Vec<_>>>()?,
        next_page_token: msg.next_page_token.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::orders::v1::Side;
    use crate::proto::polyester::r#type::v1::U128;
    use crate::proto::triggers::v1::{
        ConditionalChildExecution, ConditionalTrigger, GetTriggerResponse,
        ListTriggerEventsResponse, ListTriggersResponse, PovDetails, StopDetails,
        TriggerCancelReason, TriggerEventType, TriggerFailureReason, TriggerLimitGtc, TriggerType,
    };
    use crate::public_id::{IdKind, test_id as pid};

    #[test]
    fn trigger_from_proto_refuses_a_negative_quantity() {
        use crate::proto::triggers::v1::TwapDetails;

        let contract = |msg: &ProtoTrigger| match trigger_from_proto(msg) {
            Err(crate::Error::ResponseContract { context, message }) => (context, message),
            other => panic!("want Error::ResponseContract, got {other:?}"),
        };
        let negative_qty = ProtoTrigger {
            trigger_id: 1,
            symbol_id: 3,
            qty_scaled: -1,
            ..Default::default()
        };
        assert_eq!(
            contract(&negative_qty),
            (
                "Trigger.qty_scaled".to_owned(),
                "negative quantity -1".to_owned()
            )
        );
        let negative_executed = ProtoTrigger {
            qty_scaled: 100,
            runtime_details: Some(trigger::RuntimeDetails::TwapState(Box::new(TwapDetails {
                executed_qty_scaled: -2,
                ..Default::default()
            }))),
            ..negative_qty
        };
        assert_eq!(
            contract(&negative_executed),
            (
                "Trigger.twap_state.executed_qty_scaled".to_owned(),
                "negative quantity -2".to_owned()
            )
        );
    }

    #[test]
    fn trigger_from_proto_projects_attached_trailing_stop_side_and_parent() {
        use crate::proto::triggers::v1::TrailingStopTrigger;

        let msg = ProtoTrigger {
            trigger_id: 77,
            subaccount_id: 9,
            symbol_id: 3,
            status: TriggerStatus::StatusArmed.into(),
            parent_order_id: Some(9001),
            qty_scaled: 100,
            client_trigger_id: "trail-attached".into(),
            configuration: Some(trigger::Configuration::TrailingStop(Box::new(
                TrailingStopTrigger {
                    side: Side::Buy.into(),
                    trailing_distance: Some(
                        crate::proto::triggers::v1::trailing_stop_trigger::TrailingDistance::TrailingDistanceBps(
                            50,
                        ),
                    ),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        let t = trigger_from_proto(&msg).unwrap();
        assert_eq!(t.trigger_type, "trailing_stop");
        assert_eq!(t.side, "buy");
        assert_eq!(t.order_type, "market");
        assert_eq!(t.time_in_force, "ioc");
        assert_eq!(t.parent_order_id, Some(pid(IdKind::Order, 9001)));
    }

    #[test]
    fn trigger_from_proto_maps_version() {
        let versioned = |version: u32| {
            trigger_from_proto(&ProtoTrigger {
                trigger_id: 1,
                version,
                ..Default::default()
            })
            .unwrap()
            .version
        };
        assert_eq!(versioned(1), Some(1));
        assert_eq!(versioned(42), Some(42));
        // Servers before trigger versions omit the field.
        assert_eq!(versioned(0), None);
        let listed = triggers_list_from_proto(&ListTriggersResponse {
            triggers: vec![ProtoTrigger {
                trigger_id: 1,
                version: 3,
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(listed.triggers[0].version, Some(3));
    }

    #[test]
    fn trigger_from_proto_maps_status_and_stop_price() {
        let msg = ProtoTrigger {
            trigger_id: 42,
            subaccount_id: 9,
            symbol_id: 3,
            status: TriggerStatus::StatusArmed.into(),
            qty_scaled: 100,
            client_trigger_id: "cid".into(),
            configuration: Some(trigger::Configuration::StopLoss(Box::new(
                ConditionalTrigger {
                    trigger_price_ticks: 5000,
                    side: Side::Buy.into(),
                    child: ConditionalChildExecution {
                        execution: Some(conditional_child_execution::Execution::LimitGtc(
                            Box::new(TriggerLimitGtc {
                                price_ticks: 4990,
                                post_only: true,
                                ..Default::default()
                            }),
                        )),
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                },
            ))),
            runtime_details: Some(trigger::RuntimeDetails::Stop(Box::new(StopDetails {
                trigger_price_ticks: 5000,
                ..Default::default()
            }))),
            ..Default::default()
        };
        let t = trigger_from_proto(&msg).unwrap();
        assert_eq!(t.trigger_id, pid(IdKind::Trigger, 42));
        assert_eq!(t.subaccount_id, pid(IdKind::Account, 9));
        assert_eq!(t.symbol, "");
        assert_eq!(t.symbol_id, 3);
        assert_eq!(t.trigger_type, "stop_loss");
        assert_eq!(t.status, "armed");
        assert_eq!(t.side, "buy");
        assert_eq!(t.order_type, "limit");
        assert_eq!(t.time_in_force, "gtc");
        assert!(t.post_only);
        assert_eq!(t.limit_price.as_ref().unwrap().as_ticks(), 4990);
        assert_eq!(t.qty.as_ref().unwrap().as_scaled(), 100);
        assert_eq!(t.trigger_price.as_ref().unwrap().as_ticks(), 5000);
        assert_eq!(t.client_trigger_id, "cid");
        assert!(matches!(t.details, Some(TriggerDetails::Stop(_))));
    }

    #[test]
    fn trigger_from_proto_reads_a_market_child_slippage_cap() {
        use crate::proto::triggers::v1::{ConditionalChildExecution, TriggerMarketIoc};

        let market = |cap: Option<trigger_market_ioc::MaxSlippage>| ProtoTrigger {
            trigger_id: 13,
            symbol_id: 1,
            configuration: Some(trigger::Configuration::StopLoss(Box::new(
                ConditionalTrigger {
                    side: Side::Buy.into(),
                    trigger_price_ticks: 85_000_000_000_000,
                    child: buffa::MessageField::some(ConditionalChildExecution {
                        execution: Some(conditional_child_execution::Execution::MarketIoc(
                            Box::new(TriggerMarketIoc {
                                max_slippage: cap,
                                ..Default::default()
                            }),
                        )),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        let t = trigger_from_proto(&market(Some(
            trigger_market_ioc::MaxSlippage::MaxSlippageTicks(25_000_000_000),
        )))
        .unwrap();
        assert_eq!(t.side, "buy");
        assert_eq!(t.order_type, "market");
        assert_eq!(t.trigger_price.as_ref().unwrap().format(), "85000");
        assert_eq!(t.max_slippage, Some(MaxSlippage::Ticks(25_000_000_000)));
        assert_eq!(
            trigger_from_proto(&market(None)).unwrap().max_slippage,
            None
        );

        // Two triggers that differ only in their cap must not decode alike.
        let ten = trigger_from_proto(&market(Some(
            trigger_market_ioc::MaxSlippage::MaxSlippageBps(10),
        )))
        .unwrap();
        let fifty = trigger_from_proto(&market(Some(
            trigger_market_ioc::MaxSlippage::MaxSlippageBps(50),
        )))
        .unwrap();
        assert_eq!(ten.max_slippage, Some(MaxSlippage::Bps(10)));
        assert_eq!(fifty.max_slippage, Some(MaxSlippage::Bps(50)));
        assert_ne!(ten, fifty);

        // The stream decoder and the list and get decoders use the same projection.
        let bytes = buffa::Message::encode_to_vec(&market(Some(
            trigger_market_ioc::MaxSlippage::MaxSlippageBps(10),
        )));
        let streamed = crate::codecs::decode::trigger_from_bytes(&bytes).unwrap();
        assert_eq!(streamed.max_slippage, Some(MaxSlippage::Bps(10)));
        let listed = triggers_list_from_proto(&ListTriggersResponse {
            triggers: vec![market(Some(
                trigger_market_ioc::MaxSlippage::MaxSlippageBps(50),
            ))],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(listed.triggers[0].max_slippage, Some(MaxSlippage::Bps(50)));
        let got = get_trigger_from_proto(&GetTriggerResponse {
            trigger: buffa::MessageField::some(market(Some(
                trigger_market_ioc::MaxSlippage::MaxSlippageBps(10),
            ))),
            ..Default::default()
        })
        .unwrap()
        .unwrap();
        assert_eq!(got.max_slippage, Some(MaxSlippage::Bps(10)));
    }

    /// A market TWAP's per-slice cap (`twap.market_ioc.max_slippage`) reads
    /// back as `max_slippage`, in its own variant, through every decoder; no
    /// cap reads `None` (each slice uses the pair's default slippage).
    #[test]
    fn trigger_reads_a_market_twap_slice_cap() {
        use crate::proto::triggers::v1::{TwapMarketIoc, TwapTrigger, twap_market_ioc};

        let twap = |cap: Option<twap_market_ioc::MaxSlippage>| ProtoTrigger {
            trigger_id: 21,
            symbol_id: 1,
            qty_scaled: 100_000,
            configuration: Some(trigger::Configuration::Twap(Box::new(TwapTrigger {
                side: Side::Sell.into(),
                duration_ms: 60_000,
                slice_interval_ms: 5_000,
                execution: Some(twap_trigger::Execution::MarketIoc(Box::new(
                    TwapMarketIoc {
                        max_slippage: cap,
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            }))),
            ..Default::default()
        };
        let cases = [
            (
                Some(twap_market_ioc::MaxSlippage::MaxSlippageBps(10)),
                Some(MaxSlippage::Bps(10)),
            ),
            (
                Some(twap_market_ioc::MaxSlippage::MaxSlippageBps(50)),
                Some(MaxSlippage::Bps(50)),
            ),
            (
                Some(twap_market_ioc::MaxSlippage::MaxSlippageTicks(
                    25_000_000_000,
                )),
                Some(MaxSlippage::Ticks(25_000_000_000)),
            ),
            (None, None),
        ];
        let mut failures = Vec::new();
        for (cap, want) in cases {
            let msg = twap(cap);
            // The generated wire keeps the cap; the typed read must too.
            let bytes = buffa::Message::encode_to_vec(&msg);
            let json = serde_json::to_vec(&msg).unwrap();
            let from_json: ProtoTrigger = serde_json::from_slice(&json).unwrap();
            assert_eq!(from_json, msg, "proto JSON round trip");
            let reads = [
                ("from_proto", trigger_from_proto(&msg).unwrap()),
                ("from_json", trigger_from_proto(&from_json).unwrap()),
                (
                    "from_bytes",
                    crate::codecs::decode::trigger_from_bytes(&bytes).unwrap(),
                ),
                (
                    "list",
                    triggers_list_from_proto(&ListTriggersResponse {
                        triggers: vec![msg.clone()],
                        ..Default::default()
                    })
                    .unwrap()
                    .triggers
                    .remove(0),
                ),
                (
                    "get",
                    get_trigger_from_proto(&GetTriggerResponse {
                        trigger: buffa::MessageField::some(msg.clone()),
                        ..Default::default()
                    })
                    .unwrap()
                    .unwrap(),
                ),
            ];
            for (path, read) in reads {
                assert_eq!(read.trigger_type, "twap", "{path}");
                assert_eq!(read.order_type, "market", "{path}");
                if read.max_slippage != want {
                    failures.push(format!(
                        "{path}: got {:?}, want {want:?}",
                        read.max_slippage
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "TWAP slice cap lost: {failures:#?}");
    }

    /// A trailing stop's cap reads at the top level, from its configuration,
    /// or from its runtime details when it has none; the details keep their
    /// own copy.
    #[test]
    fn trailing_stop_cap_reads_at_the_top_level() {
        use crate::proto::triggers::v1::{TrailingDetails, TrailingStopTrigger};

        let configured = |cap| ProtoTrigger {
            trigger_id: 31,
            symbol_id: 1,
            configuration: Some(trigger::Configuration::TrailingStop(Box::new(
                TrailingStopTrigger {
                    side: Side::Sell.into(),
                    max_slippage: cap,
                    ..Default::default()
                },
            ))),
            runtime_details: Some(trigger::RuntimeDetails::Trailing(Box::new(
                TrailingDetails {
                    max_slippage_bps: 100,
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        let t = trigger_from_proto(&configured(Some(
            trailing_stop_trigger::MaxSlippage::MaxSlippageBps(100),
        )))
        .unwrap();
        assert_eq!(t.max_slippage, Some(MaxSlippage::Bps(100)));
        let Some(TriggerDetails::Trailing(details)) = t.details.as_ref() else {
            panic!("expected trailing details");
        };
        assert_eq!(details.max_slippage_bps, 100);
        let t = trigger_from_proto(&configured(Some(
            trailing_stop_trigger::MaxSlippage::MaxSlippageTicks(7_000_000_000),
        )))
        .unwrap();
        assert_eq!(t.max_slippage, Some(MaxSlippage::Ticks(7_000_000_000)));

        for (details, want) in [
            (
                TrailingDetails {
                    max_slippage_bps: 100,
                    ..Default::default()
                },
                Some(MaxSlippage::Bps(100)),
            ),
            (
                TrailingDetails {
                    max_slippage_ticks: 7_000_000_000,
                    ..Default::default()
                },
                Some(MaxSlippage::Ticks(7_000_000_000)),
            ),
            (TrailingDetails::default(), None),
        ] {
            let msg = ProtoTrigger {
                trigger_id: 32,
                symbol_id: 1,
                runtime_details: Some(trigger::RuntimeDetails::Trailing(Box::new(details))),
                ..Default::default()
            };
            assert_eq!(trigger_from_proto(&msg).unwrap().max_slippage, want);
        }
    }

    #[test]
    fn trigger_from_proto_reads_buy_trailing_stop_maximum_and_trough() {
        use crate::proto::triggers::v1::{
            TrailingDetails, TrailingStopTrigger, trailing_stop_trigger,
        };

        let msg = ProtoTrigger {
            trigger_id: 12,
            symbol_id: 1,
            status: TriggerStatus::StatusArmed.into(),
            qty_scaled: 1_000_000,
            configuration: Some(trigger::Configuration::TrailingStop(Box::new(
                TrailingStopTrigger {
                    side: Side::Buy.into(),
                    activation_price_ticks: 80_000_000_000_000,
                    // Maximum price 85000.25.
                    limit_price_ticks: 85_000_250_000_000,
                    trailing_distance: Some(
                        trailing_stop_trigger::TrailingDistance::TrailingDistanceBps(100),
                    ),
                    max_slippage: Some(trailing_stop_trigger::MaxSlippage::MaxSlippageBps(50)),
                    ..Default::default()
                },
            ))),
            runtime_details: Some(trigger::RuntimeDetails::Trailing(Box::new(
                TrailingDetails {
                    trailing_distance_bps: 100,
                    activation_price_ticks: 80_000_000_000_000,
                    // Lowest price seen 79500.5; the trigger is 1% above it.
                    trough_price_ticks: 79_500_500_000_000,
                    trigger_price_ticks: Some(80_295_505_000_000),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        let t = trigger_from_proto(&msg).unwrap();
        assert_eq!(t.trigger_type, "trailing_stop");
        assert_eq!(t.side, "buy");
        // A BUY trailing child is an IOC limit order at the maximum price.
        assert_eq!(t.order_type, "limit");
        assert_eq!(t.time_in_force, "ioc");
        assert_eq!(t.limit_price.as_ref().unwrap().format(), "85000.25");
        assert_eq!(t.max_slippage, Some(MaxSlippage::Bps(50)));
        let Some(TriggerDetails::Trailing(trailing)) = t.details.as_ref() else {
            panic!("expected trailing details, got {:?}", t.details);
        };
        assert_eq!(trailing.trough_price.as_ref().unwrap().format(), "79500.5");
        assert!(trailing.peak_price.is_none());
        assert_eq!(
            trailing.activation_price.as_ref().unwrap().format(),
            "80000"
        );
        assert_eq!(
            trailing.trigger_price.as_ref().unwrap().format(),
            "80295.505"
        );

        // Before it is armed, a trailing stop has no threshold yet.
        let mut unarmed = msg.clone();
        if let Some(trigger::RuntimeDetails::Trailing(details)) = unarmed.runtime_details.as_mut() {
            details.trigger_price_ticks = None;
        }
        let Some(TriggerDetails::Trailing(trailing)) =
            trigger_from_proto(&unarmed).unwrap().details
        else {
            panic!("expected trailing details");
        };
        assert!(trailing.trigger_price.is_none());

        // A SELL trailing stop has no maximum price.
        let mut sell = msg.clone();
        if let Some(trigger::Configuration::TrailingStop(config)) = sell.configuration.as_mut() {
            config.side = Side::Sell.into();
            config.limit_price_ticks = 0;
        }
        let t = trigger_from_proto(&sell).unwrap();
        assert_eq!(t.side, "sell");
        // A SELL trailing child is a market IOC order; its cap stays in max_slippage.
        assert_eq!(t.order_type, "market");
        assert_eq!(t.time_in_force, "ioc");
        assert!(t.limit_price.is_none());
        assert_eq!(t.max_slippage, Some(MaxSlippage::Bps(50)));
    }

    #[test]
    fn trigger_from_proto_projects_twap_executed_qty() {
        use crate::proto::triggers::v1::{TwapDetails, TwapTrigger};

        let msg = ProtoTrigger {
            trigger_id: 11,
            symbol_id: 1,
            status: TriggerStatus::StatusRunning.into(),
            qty_scaled: 100_000_000,
            client_trigger_id: "twap-1".into(),
            configuration: Some(trigger::Configuration::Twap(Box::new(TwapTrigger {
                side: Side::Buy.into(),
                duration_ms: 60_000,
                slice_interval_ms: 5_000,
                execution: Some(twap_trigger::Execution::MarketIoc(Box::default())),
                ..Default::default()
            }))),
            runtime_details: Some(trigger::RuntimeDetails::TwapState(Box::new(TwapDetails {
                twap_duration_ms: 60_000,
                twap_slice_interval_ms: 5_000,
                slice_idx: 2,
                slice_count: 12,
                executed_qty_scaled: 25_000_000,
                ..Default::default()
            }))),
            ..Default::default()
        };
        let t = trigger_from_proto(&msg).unwrap();
        assert_eq!(t.trigger_type, "twap");
        assert_eq!(t.side, "buy");
        assert_eq!(t.order_type, "market");
        let Some(TriggerDetails::Twap(twap)) = t.details.as_ref() else {
            panic!("expected twap details");
        };
        assert_eq!(twap.slice_idx, 2);
        assert_eq!(twap.slice_count, 12);
        assert_eq!(twap.executed_qty.as_ref().unwrap().as_scaled(), 25_000_000);
        // Left out of the configuration, no jitter and even slices.
        assert!(!twap.jitter_enabled);
        assert_eq!(twap.slice_size_variance_bps, 0);
    }

    /// A TWAP's jitter and slice size variance read back from its
    /// configuration, since `twap_state` carries neither; a TWAP that failed
    /// for its variance reads that reason.
    #[test]
    fn trigger_from_proto_reads_twap_jitter_and_variance() {
        use crate::proto::triggers::v1::{TriggerFailureReason, TwapDetails, TwapTrigger};

        for (jitter, variance) in [(true, 2_000), (true, 0), (false, 750)] {
            let msg = ProtoTrigger {
                trigger_id: 12,
                symbol_id: 1,
                configuration: Some(trigger::Configuration::Twap(Box::new(TwapTrigger {
                    side: Side::Sell.into(),
                    duration_ms: 60_000,
                    slice_interval_ms: 10_000,
                    execution: Some(twap_trigger::Execution::MarketIoc(Box::default())),
                    jitter_enabled: jitter,
                    slice_size_variance_bps: variance,
                    ..Default::default()
                }))),
                runtime_details: Some(trigger::RuntimeDetails::TwapState(Box::new(TwapDetails {
                    twap_duration_ms: 60_000,
                    twap_slice_interval_ms: 10_000,
                    slice_count: 6,
                    ..Default::default()
                }))),
                terminal_reason: Some(trigger::TerminalReason::FailureReason(
                    TriggerFailureReason::TRIGGER_FAILURE_REASON_TWAP_SIZE_VARIANCE_INVALID.into(),
                )),
                ..Default::default()
            };
            let t = trigger_from_proto(&msg).unwrap();
            let Some(TriggerDetails::Twap(twap)) = t.details.as_ref() else {
                panic!("expected twap details");
            };
            assert_eq!(
                (twap.jitter_enabled, twap.slice_size_variance_bps),
                (jitter, variance)
            );
            assert_eq!(t.failure_reason, "twap_size_variance_invalid");
        }
        assert_eq!(
            TriggerFailureReason::TRIGGER_FAILURE_REASON_TWAP_SIZE_VARIANCE_INVALID.to_i32(),
            343
        );
    }

    /// A POV with 1.5 BTC done of 2^64 + 5 scaled units of eligible volume:
    /// more than 64 bits, kept exact.
    fn pov_read(runtime: Option<PovDetails>) -> ProtoTrigger {
        use crate::proto::triggers::v1::PovTrigger;
        ProtoTrigger {
            trigger_id: 21,
            symbol_id: 1,
            status: TriggerStatus::StatusRunning.into(),
            qty_scaled: 200_000_000,
            client_trigger_id: "pov-1".into(),
            configuration: Some(trigger::Configuration::Pov(Box::new(PovTrigger {
                side: Side::Sell.into(),
                limit_price_ticks: 65_000_000_000_000,
                participation_rate_bps: 1_000,
                duration_ms: 3_600_000,
                ..Default::default()
            }))),
            runtime_details: runtime.map(|pov| trigger::RuntimeDetails::PovState(Box::new(pov))),
            ..Default::default()
        }
    }

    fn pov_progress(executed: i64, hi: u64, lo: u64) -> PovDetails {
        PovDetails {
            executed_qty_scaled: executed,
            eligible_volume_scaled: U128 {
                hi,
                lo,
                ..Default::default()
            }
            .into(),
            slices_placed: 7,
            beyond_limit: true,
            expires_at: Timestamp {
                seconds: 1_796_000_000,
                nanos: 5,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    }

    /// A POV reads flat as a limit IOC child at its limit price, with its
    /// settings and progress under `details`, as a TWAP's do. Its eligible
    /// volume stays exact past 64 bits.
    #[test]
    fn trigger_from_proto_projects_a_pov() {
        let mut t = trigger_from_proto(&pov_read(Some(pov_progress(150_000_000, 1, 5)))).unwrap();
        assert_eq!(t.trigger_type, "pov");
        assert_eq!(t.side, "sell");
        assert_eq!(t.order_type, "limit");
        assert_eq!(t.time_in_force, "ioc");
        assert!(!t.post_only);
        assert_eq!(
            t.limit_price.as_ref().unwrap().as_ticks(),
            65_000_000_000_000
        );
        assert!(t.trigger_price.is_none());
        assert!(t.max_slippage.is_none());
        attach_trigger_scale(&mut t, Some(8));
        let Some(TriggerDetails::Pov(pov)) = t.details.as_ref() else {
            panic!("expected pov details, got {:?}", t.details);
        };
        assert_eq!(pov.pov_participation_rate_bps, 1_000);
        assert_eq!(pov.pov_duration_ms, 3_600_000);
        assert_eq!(
            pov.executed_qty.as_ref().unwrap().format(None).unwrap(),
            "1.5"
        );
        assert_eq!(pov.eligible_volume_scaled, "18446744073709551621");
        assert_eq!(pov.slices_placed, 7);
        assert!(pov.beyond_limit);
        let expires = pov.expires_at.as_ref().unwrap();
        assert_eq!((expires.seconds, expires.nanos), (1_796_000_000, 5));
    }

    /// A POV read without its progress still names its settings, with no
    /// progress; an eligible volume or expiry left out reads as zero and
    /// `None`.
    #[test]
    fn a_pov_without_progress_reads_its_settings() {
        for (label, runtime) in [
            ("no pov_state", None),
            ("empty pov_state", Some(PovDetails::default())),
        ] {
            let t = trigger_from_proto(&pov_read(runtime)).unwrap();
            assert_eq!(
                t.details,
                Some(TriggerDetails::Pov(TriggerPovDetails {
                    pov_participation_rate_bps: 1_000,
                    pov_duration_ms: 3_600_000,
                    executed_qty: None,
                    eligible_volume_scaled: "0".to_owned(),
                    slices_placed: 0,
                    beyond_limit: false,
                    expires_at: None,
                })),
                "{label}"
            );
            assert_eq!(t.details.as_ref().unwrap().participation(), None, "{label}");
        }
        // Progress without the configuration: zero settings.
        let mut msg = pov_read(Some(pov_progress(1, 0, 3)));
        msg.configuration = None;
        let Some(TriggerDetails::Pov(pov)) = trigger_from_proto(&msg).unwrap().details else {
            panic!("expected pov details");
        };
        assert_eq!(
            (pov.pov_participation_rate_bps, pov.pov_duration_ms),
            (0, 0)
        );
        assert_eq!(pov.eligible_volume_scaled, "3");
    }

    /// A negative executed quantity breaks the contract, as a TWAP's does.
    #[test]
    fn a_pov_with_a_negative_executed_qty_is_refused() {
        match trigger_from_proto(&pov_read(Some(pov_progress(-3, 0, 1)))) {
            Err(crate::Error::ResponseContract { context, message }) => {
                assert_eq!(context, "Trigger.pov_state.executed_qty_scaled");
                assert_eq!(message, "negative quantity -3");
            }
            other => panic!("want Error::ResponseContract, got {other:?}"),
        }
    }

    /// Participation is executed / (executed + eligible), computed from the
    /// exact integers; none while both are zero or for another trigger type.
    #[test]
    fn pov_participation_is_executed_over_executed_and_eligible() {
        let participation = |executed: i64, hi: u64, lo: u64| {
            trigger_from_proto(&pov_read(Some(pov_progress(executed, hi, lo))))
                .unwrap()
                .details
                .unwrap()
                .participation()
        };
        assert_eq!(participation(25, 0, 75), Some(0.25));
        assert_eq!(participation(10, 0, 0), Some(1.0));
        assert_eq!(participation(0, 0, 40), Some(0.0));
        assert_eq!(participation(0, 0, 0), None);
        // Past 64 bits: 2^62 executed next to 2^64 eligible is 1/5.
        assert_eq!(participation(1 << 62, 1, 0), Some(0.2));
        // u128::MAX eligible: the sum passes u128 and still reads.
        let huge = participation(1, u64::MAX, u64::MAX).unwrap();
        assert!(huge > 0.0 && huge < 1e-30, "{huge}");
        // The details' own helper agrees.
        let Some(TriggerDetails::Pov(pov)) =
            trigger_from_proto(&pov_read(Some(pov_progress(25, 0, 75))))
                .unwrap()
                .details
        else {
            panic!("expected pov details");
        };
        assert_eq!(pov.participation(), Some(0.25));
        // Not a POV: no participation.
        let twap = TriggerDetails::Twap(crate::models::TriggerTwapDetails {
            twap_duration_ms: 60_000,
            twap_slice_interval_ms: 5_000,
            slice_idx: 1,
            slice_count: 12,
            executed_qty: None,
            jitter_enabled: false,
            slice_size_variance_bps: 0,
        });
        assert_eq!(twap.participation(), None);
    }

    /// A POV's events name it `pov`, as its reads do.
    #[test]
    fn pov_events_name_their_type() {
        let event = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 21,
            trigger_type: TriggerType::Pov.into(),
            event_type: TriggerEventType::EventFired.into(),
            child_seq: 2,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(event.trigger_type, "pov");
    }

    #[test]
    fn trigger_from_proto_projects_ladder_executed_fields() {
        use crate::proto::triggers::v1::LadderDetails;

        // A ladder carries no configuration: its side, post-only flag and
        // summary are read from `ladder_state`.
        let msg = ProtoTrigger {
            trigger_id: 9,
            symbol_id: 1,
            status: TriggerStatus::StatusRunning.into(),
            qty_scaled: 100_000_000,
            runtime_details: Some(trigger::RuntimeDetails::LadderState(Box::new(
                LadderDetails {
                    ladder_price_min_ticks: 1,
                    ladder_price_max_ticks: 2,
                    ladder_levels: 4,
                    ladder_distribution: LadderDistribution::EXPONENTIAL.into(),
                    custom_prices: true,
                    post_only: true,
                    side: Side::Buy.into(),
                    executed_qty_scaled: 25_000_000,
                    executed_levels: 2,
                    requested_levels: 4,
                    placed_levels: 3,
                    rejected_levels: 1,
                    canceled_levels: 1,
                    outcome: LadderOutcome::MIXED_REJECTIONS.into(),
                    ..Default::default()
                },
            ))),
            ..Default::default()
        };
        let t = trigger_from_proto(&msg).unwrap();
        assert_eq!(
            (
                t.trigger_type.as_str(),
                t.side.as_str(),
                t.order_type.as_str(),
                t.time_in_force.as_str(),
                t.post_only
            ),
            ("ladder", "buy", "limit", "gtc", true)
        );
        let Some(TriggerDetails::Ladder(ladder)) = t.details.as_ref() else {
            panic!("expected ladder details");
        };
        assert_eq!(ladder.ladder_distribution, "exponential");
        assert!(ladder.custom_prices);
        assert_eq!(ladder.executed_levels, 2);
        assert_eq!(
            ladder.executed_qty.as_ref().unwrap().as_scaled(),
            25_000_000
        );
        assert_eq!(
            (
                ladder.requested_levels,
                ladder.placed_levels,
                ladder.rejected_levels,
                ladder.canceled_levels
            ),
            (4, 3, 1, 1)
        );
        assert_eq!(ladder.outcome.as_deref(), Some("mixed_rejections"));
        assert_eq!(
            ladder_outcome_label(LadderOutcome::LADDER_OUTCOME_UNSPECIFIED.into()),
            None
        );
        assert_eq!(
            ladder_outcome_label(buffa::EnumValue::from(9)).as_deref(),
            Some("UNKNOWN(9)")
        );
    }

    /// Each distribution of the contract has its own label. The removed
    /// values 1 to 3 read as unknown, never as a current distribution.
    #[test]
    fn ladder_distribution_labels_name_every_contract_value() {
        let label = |v: i32| ladder_distribution_label(buffa::EnumValue::from(v));
        assert_eq!(label(0), "");
        for (value, name) in [
            (4, "even"),
            (5, "linear_increasing"),
            (6, "linear_decreasing"),
            (7, "exponential"),
            (8, "custom"),
        ] {
            assert_eq!(label(value), name);
        }
        for removed in [1, 2, 3, 9] {
            assert_eq!(label(removed), format!("UNKNOWN({removed})"));
        }
    }

    /// A TWAP or ladder that has executed nothing reads `executed_qty: None`
    /// (there is no quantity to format); once it has executed, the quantity
    /// formats at the pair's base scale, as `qty` does.
    #[test]
    fn executed_qty_is_none_until_executed_and_formats_at_the_pair_scale() {
        use crate::proto::triggers::v1::{LadderDetails, TwapDetails};

        let read = |details: trigger::RuntimeDetails| {
            let mut t = trigger_from_proto(&ProtoTrigger {
                trigger_id: 12,
                symbol_id: 1,
                status: TriggerStatus::StatusRunning.into(),
                qty_scaled: 60_000,
                runtime_details: Some(details),
                ..Default::default()
            })
            .unwrap();
            attach_trigger_scale(&mut t, Some(8));
            let executed = match t.details.as_ref() {
                Some(TriggerDetails::Twap(twap)) => twap.executed_qty.clone(),
                Some(TriggerDetails::Ladder(ladder)) => ladder.executed_qty.clone(),
                other => panic!("unexpected details {other:?}"),
            };
            (
                t.qty.as_ref().map(|q| q.format(None).unwrap()),
                executed.map(|q| q.format(None).unwrap()),
            )
        };
        let twap = |executed: i64| {
            trigger::RuntimeDetails::TwapState(Box::new(TwapDetails {
                slice_idx: 1,
                executed_qty_scaled: executed,
                ..Default::default()
            }))
        };
        let ladder = |executed: i64| {
            trigger::RuntimeDetails::LadderState(Box::new(LadderDetails {
                ladder_levels: 3,
                executed_qty_scaled: executed,
                ..Default::default()
            }))
        };
        let qty = Some("0.0006".to_owned());
        assert_eq!(read(twap(0)), (qty.clone(), None));
        assert_eq!(read(ladder(0)), (qty.clone(), None));
        assert_eq!(read(twap(20_000)), (qty.clone(), Some("0.0002".to_owned())));
        assert_eq!(read(ladder(40_000)), (qty, Some("0.0004".to_owned())));
    }

    #[test]
    fn trigger_status_from_label_validates() {
        assert_eq!(
            trigger_status_from_label("armed").unwrap(),
            TriggerStatus::StatusArmed
        );
        assert_eq!(
            trigger_status_from_label("canceled").unwrap(),
            TriggerStatus::StatusCanceled
        );
        assert!(trigger_status_from_label("nope").is_err());
    }

    /// A canceled trigger reads `canceled`, the contract's spelling, as its
    /// events and the order statuses do. The British `cancelled` is neither
    /// returned nor accepted as a filter.
    #[test]
    fn canceled_trigger_reads_and_filters_as_canceled() {
        let read = trigger_from_proto(&ProtoTrigger {
            trigger_id: 5,
            status: TriggerStatus::StatusCanceled.into(),
            ..Default::default()
        })
        .unwrap();
        let canceled = trigger_mutation_from_cancel(&CancelTriggerResponse {
            trigger_id: 5,
            status: TriggerStatus::StatusCanceled.into(),
            ..Default::default()
        })
        .unwrap();
        let labels = [
            (
                "trigger_status_label",
                trigger_status_label(TriggerStatus::StatusCanceled).to_owned(),
            ),
            ("trigger read", read.status),
            ("cancel result", canceled.status),
        ];
        for (from, label) in labels {
            assert_eq!(label, "canceled", "{from}");
        }
        assert!(crate::models::TRIGGER_STATUS_VALUES.contains(&"canceled"));
        assert!(!crate::models::TRIGGER_STATUS_VALUES.contains(&"cancelled"));
        let status = trigger_status_from_label("cancelled").expect_err("status alias");
        assert!(status.contains("canceled, failed"), "{status}");
        let event = trigger_event_type_from_label("cancelled").expect_err("event type alias");
        assert!(event.contains("canceled"), "{event}");
    }

    #[test]
    fn singular_trigger_mutations_reject_empty_success_responses() {
        assert!(trigger_mutation_from_create(&CreateTriggerResponse::default()).is_err());
        assert!(trigger_mutation_from_cancel(&CancelTriggerResponse::default()).is_err());
        assert!(trigger_mutation_from_pause(&PauseTriggerResponse::default()).is_err());
        assert!(trigger_mutation_from_resume(&ResumeTriggerResponse::default()).is_err());
        assert!(trigger_mutation_from_modify(&ModifyTriggerResponse::default()).is_err());

        let created = trigger_mutation_from_create(&CreateTriggerResponse {
            trigger_id: 7,
            client_trigger_id: "stable-trigger".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(created.client_trigger_id, "stable-trigger");
    }

    #[test]
    fn trigger_reads_name_the_oco_of_a_leg() {
        let leg = ProtoTrigger {
            trigger_id: 71,
            order_list_id: Some(70),
            client_list_id: "oco-1".into(),
            ..Default::default()
        };
        for read in [
            trigger_from_proto(&leg).unwrap(),
            crate::codecs::decode::trigger_from_bytes(&buffa::Message::encode_to_vec(&leg))
                .unwrap(),
        ] {
            assert_eq!(read.order_list_id, Some(pid(IdKind::OrderList, 70)));
            assert_eq!(read.client_list_id, "oco-1");
            assert_eq!(read.parent_order_id, None);
        }
        // Unset, or zero on the wire, is no OCO.
        for order_list_id in [None, Some(0)] {
            let read = trigger_from_proto(&ProtoTrigger {
                trigger_id: 73,
                order_list_id,
                ..Default::default()
            })
            .unwrap();
            assert_eq!(read.order_list_id, None, "{order_list_id:?}");
            assert_eq!(read.client_list_id, "", "{order_list_id:?}");
        }
    }

    #[test]
    fn oco_answers_name_the_oco_and_its_legs() {
        let created = create_oco_from_proto(&CreateOcoResponse {
            order_list_id: 70,
            client_list_id: "oco-1".into(),
            take_profit_trigger_id: 71,
            stop_loss_trigger_id: 72,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            created,
            CreateOcoResult {
                order_list_id: pid(IdKind::OrderList, 70),
                client_list_id: "oco-1".into(),
                take_profit_trigger_id: pid(IdKind::Trigger, 71),
                stop_loss_trigger_id: pid(IdKind::Trigger, 72),
                accepted_ts_ns: 0,
            }
        );
        for broken in [
            CreateOcoResponse::default(),
            CreateOcoResponse {
                order_list_id: 0,
                ..created_oco()
            },
            CreateOcoResponse {
                client_list_id: String::new(),
                ..created_oco()
            },
            CreateOcoResponse {
                take_profit_trigger_id: 0,
                ..created_oco()
            },
            CreateOcoResponse {
                stop_loss_trigger_id: 0,
                ..created_oco()
            },
        ] {
            let err = create_oco_from_proto(&broken).unwrap_err();
            assert!(err.mutation_outcome_unknown(), "{err:?}");
        }

        // A client OCO ID of only whitespace is legal and echoed as sent.
        let spaced = create_oco_from_proto(&CreateOcoResponse {
            client_list_id: " ".into(),
            ..created_oco()
        })
        .expect("a single-space client_list_id is a legal echo");
        assert_eq!(spaced.client_list_id, " ");

        let canceled = cancel_oco_from_proto(&CancelOcoResponse {
            order_list_id: 70,
            status: TriggerStatus::StatusCanceled.into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(canceled.order_list_id, pid(IdKind::OrderList, 70));
        assert_eq!(canceled.status, "canceled");
        assert!(cancel_oco_from_proto(&CancelOcoResponse::default()).is_err());
        assert!(
            cancel_oco_from_proto(&CancelOcoResponse {
                status: TriggerStatus::StatusCanceled.into(),
                ..Default::default()
            })
            .is_err()
        );
    }

    /// A cancel, pause, resume or modify keeps the server's time to the
    /// nanosecond, as a batch cancel and an OCO cancel do: `ts_ns` when sent,
    /// else its paired `ts`, else 0. Its `accepted_ts_ns` stays 0.
    #[test]
    fn trigger_mutations_keep_their_server_time() {
        use buffa_types::google::protobuf::Timestamp;
        const EXACT: u64 = 1_762_560_000_123_456_789;
        const FROM_STAMP: u64 = 1_762_560_000_987_654_321;
        let stamp = || Timestamp {
            seconds: 1_762_560_000,
            nanos: 987_654_321,
            ..Default::default()
        };
        type Decode = fn(u64, Option<Timestamp>) -> crate::errors::Result<TriggerMutationResult>;
        let decoders: [(&str, Decode); 4] = [
            ("cancel", |ts_ns, ts| {
                let mut msg = CancelTriggerResponse {
                    trigger_id: 7,
                    status: TriggerStatus::StatusCanceled.into(),
                    ts_ns,
                    ..Default::default()
                };
                if let Some(ts) = ts {
                    *msg.ts.get_or_insert_default() = ts;
                }
                trigger_mutation_from_cancel(&msg)
            }),
            ("pause", |ts_ns, ts| {
                let mut msg = PauseTriggerResponse {
                    trigger_id: 7,
                    status: TriggerStatus::StatusCanceled.into(),
                    ts_ns,
                    ..Default::default()
                };
                if let Some(ts) = ts {
                    *msg.ts.get_or_insert_default() = ts;
                }
                trigger_mutation_from_pause(&msg)
            }),
            ("resume", |ts_ns, ts| {
                let mut msg = ResumeTriggerResponse {
                    trigger_id: 7,
                    status: TriggerStatus::StatusCanceled.into(),
                    ts_ns,
                    ..Default::default()
                };
                if let Some(ts) = ts {
                    *msg.ts.get_or_insert_default() = ts;
                }
                trigger_mutation_from_resume(&msg)
            }),
            ("modify", |ts_ns, ts| {
                let mut msg = ModifyTriggerResponse {
                    trigger_id: 7,
                    status: TriggerStatus::StatusCanceled.into(),
                    ts_ns,
                    ..Default::default()
                };
                if let Some(ts) = ts {
                    *msg.ts.get_or_insert_default() = ts;
                }
                trigger_mutation_from_modify(&msg)
            }),
        ];
        for (name, decode) in decoders {
            for (shape, ts_ns, ts, want) in [
                ("both", EXACT, Some(stamp()), EXACT),
                ("ts only", 0, Some(stamp()), FROM_STAMP),
                ("neither", 0, None, 0),
            ] {
                let got = decode(ts_ns, ts).unwrap();
                assert_eq!((got.ts_ns, got.accepted_ts_ns), (want, 0), "{name} {shape}");
            }
        }
        let created = trigger_mutation_from_create(&CreateTriggerResponse {
            trigger_id: 7,
            client_trigger_id: "c-1".into(),
            accepted_at_ts_ns: EXACT,
            ..Default::default()
        })
        .unwrap();
        assert_eq!((created.accepted_ts_ns, created.ts_ns), (EXACT, 0));
    }

    /// A standalone trigger create keeps its admission time as an OCO create
    /// does: `accepted_at_ts_ns` when sent, else its paired `accepted_at`,
    /// else 0.
    #[test]
    fn trigger_create_keeps_its_admission_time() {
        use buffa_types::google::protobuf::Timestamp;
        const EXACT: u64 = 1_762_560_000_123_456_789;
        const FROM_STAMP: u64 = 1_762_560_000_987_654_321;
        let created = |ts_ns: u64, stamped: bool| {
            let mut msg = CreateTriggerResponse {
                trigger_id: 7,
                client_trigger_id: "c-1".into(),
                accepted_at_ts_ns: ts_ns,
                ..Default::default()
            };
            if stamped {
                *msg.accepted_at.get_or_insert_default() = Timestamp {
                    seconds: 1_762_560_000,
                    nanos: 987_654_321,
                    ..Default::default()
                };
            }
            trigger_mutation_from_create(&msg).unwrap().accepted_ts_ns
        };
        assert_eq!(created(EXACT, true), EXACT);
        assert_eq!(created(0, true), FROM_STAMP);
        assert_eq!(created(0, false), 0);
    }

    /// The OCO create and cancel and the batch trigger cancel keep the
    /// server's time to the nanosecond: the `*_ts_ns` field when sent, else
    /// its paired `Timestamp`, else 0.
    #[test]
    fn oco_and_batch_cancel_answers_keep_server_times() {
        use buffa_types::google::protobuf::Timestamp;
        const EXACT: u64 = 1_762_560_000_123_456_789;
        const FROM_STAMP: u64 = 1_762_560_000_987_654_321;
        let stamp = || Timestamp {
            seconds: 1_762_560_000,
            nanos: 987_654_321,
            ..Default::default()
        };

        let created = |ts_ns: u64, ts: Option<Timestamp>| {
            let mut msg = CreateOcoResponse {
                accepted_at_ts_ns: ts_ns,
                ..created_oco()
            };
            if let Some(ts) = ts {
                *msg.accepted_at.get_or_insert_default() = ts;
            }
            create_oco_from_proto(&msg).unwrap().accepted_ts_ns
        };
        assert_eq!(created(EXACT, Some(stamp())), EXACT);
        assert_eq!(created(0, Some(stamp())), FROM_STAMP);
        assert_eq!(created(0, None), 0);

        let canceled = |ts_ns: u64, ts: Option<Timestamp>| {
            let mut msg = CancelOcoResponse {
                order_list_id: 70,
                status: TriggerStatus::StatusCanceled.into(),
                ts_ns,
                ..Default::default()
            };
            if let Some(ts) = ts {
                *msg.ts.get_or_insert_default() = ts;
            }
            cancel_oco_from_proto(&msg).unwrap().ts_ns
        };
        assert_eq!(canceled(EXACT, Some(stamp())), EXACT);
        assert_eq!(canceled(0, Some(stamp())), FROM_STAMP);
        assert_eq!(canceled(0, None), 0);

        let batch = |ts_ns: u64, ts: Option<Timestamp>| {
            let mut msg = BatchCancelTriggersResponse {
                ts_ns,
                ..Default::default()
            };
            if let Some(ts) = ts {
                *msg.ts.get_or_insert_default() = ts;
            }
            batch_cancel_triggers_from_proto(&msg).unwrap().ts_ns
        };
        assert_eq!(batch(EXACT, Some(stamp())), EXACT);
        assert_eq!(batch(0, Some(stamp())), FROM_STAMP);
        assert_eq!(batch(0, None), 0);
    }

    fn created_oco() -> CreateOcoResponse {
        CreateOcoResponse {
            order_list_id: 70,
            client_list_id: "oco-1".into(),
            take_profit_trigger_id: 71,
            stop_loss_trigger_id: 72,
            ..Default::default()
        }
    }

    #[test]
    fn batch_cancel_triggers_fails_closed_on_unknown_status_or_counts() {
        use crate::proto::triggers::v1::BatchCancelTriggersResultItem as Item;
        let item = |status: batch_cancel_triggers_result_item::Status, id: u64| Item {
            status: status.into(),
            trigger_id: id,
            ..Default::default()
        };
        let ok = batch_cancel_triggers_from_proto(&BatchCancelTriggersResponse {
            results: vec![
                item(batch_cancel_triggers_result_item::Status::Accepted, 42),
                Item {
                    code: "TRIGGER_NOT_FOUND".into(),
                    ..item(batch_cancel_triggers_result_item::Status::Rejected, 43)
                },
            ],
            accepted_count: 1,
            rejected_count: 1,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(ok.results[0].status, "accepted");
        assert_eq!(ok.results[0].trigger_id, pid(IdKind::Trigger, 42));
        assert_eq!(ok.results[0].code, "");
        assert_eq!(ok.results[1].status, "rejected");
        assert_eq!(ok.results[1].trigger_id, pid(IdKind::Trigger, 43));
        assert_eq!(ok.results[1].code, "ERROR_CODE_TRIGGER_NOT_FOUND");
        assert_eq!((ok.accepted_count, ok.rejected_count), (1, 1));

        let mismatch = BatchCancelTriggersResponse {
            results: vec![item(
                batch_cancel_triggers_result_item::Status::Accepted,
                42,
            )],
            accepted_count: 2,
            ..Default::default()
        };
        let err = batch_cancel_triggers_from_proto(&mismatch).unwrap_err();
        assert!(err.to_string().contains("counts mismatch"), "{err}");

        let unknown = BatchCancelTriggersResponse {
            results: vec![item(
                batch_cancel_triggers_result_item::Status::StatusUnspecified,
                42,
            )],
            ..Default::default()
        };
        let err = batch_cancel_triggers_from_proto(&unknown).unwrap_err();
        assert!(err.to_string().contains("unknown item status"), "{err}");
    }

    #[test]
    fn triggers_list_and_get() {
        let listed = triggers_list_from_proto(&ListTriggersResponse {
            triggers: vec![ProtoTrigger {
                trigger_id: 1,
                symbol_id: 1,
                ..Default::default()
            }],
            next_page_token: "trig-page-2".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(listed.triggers.len(), 1);
        assert_eq!(listed.total, 1);
        assert_eq!(listed.next_page_token, "trig-page-2");

        let got = get_trigger_from_proto(&GetTriggerResponse {
            trigger: ProtoTrigger {
                trigger_id: 3,
                symbol_id: 1,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(got.unwrap().trigger_id, pid(IdKind::Trigger, 3));
    }

    #[test]
    fn trigger_events_list_keeps_next_page_token() {
        let listed = trigger_events_list_from_proto(&ListTriggerEventsResponse {
            events: vec![ProtoTriggerEvent {
                trigger_id: 1,
                subaccount_id: 9,
                symbol_id: 2,
                trigger_type: TriggerType::TakeProfit.into(),
                event_type: TriggerEventType::EventFired.into(),
                ts_ns: 123,
                child_seq: 3,
                child_order_id: 77,
                fire_price_ticks: Some(100),
                terminal_reason: Some(trigger_event::TerminalReason::CancelReason(
                    TriggerCancelReason::TRIGGER_CANCEL_REASON_USER_REQUEST.into(),
                )),
                ..Default::default()
            }],
            next_page_token: "evt-page-2".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(listed.events.len(), 1);
        assert_eq!(listed.next_page_token, "evt-page-2");
        let event = &listed.events[0];
        assert_eq!(event.event_type, "fired");
        let failed = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 2,
            event_type: TriggerEventType::EventFailed.into(),
            terminal_reason: Some(trigger_event::TerminalReason::FailureReason(
                TriggerFailureReason::TRIGGER_FAILURE_REASON_INSUFFICIENT_FUNDS.into(),
            )),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(failed.event_type, "failed");
        assert_eq!(failed.failure_reason, "insufficient_funds");
        assert!(failed.cancel_reason.is_empty());
        assert_eq!(event.trigger_type, "take_profit");
        assert_eq!(event.subaccount_id, pid(IdKind::Account, 9));
        assert_eq!(event.child_seq, 3);
        assert_eq!(event.child_order_id, pid(IdKind::Order, 77));
        assert_eq!(event.fire_price.as_ref().unwrap().as_ticks(), 100);
        assert_eq!(event.cancel_reason, "user_request");
        assert!(event.failure_reason.is_empty());
    }

    #[test]
    fn newer_trigger_terminal_reasons_are_named() {
        let cancels = [
            (
                TriggerCancelReason::TRIGGER_CANCEL_REASON_ACCOUNT_REPAIR,
                "account_repair",
            ),
            (
                TriggerCancelReason::TRIGGER_CANCEL_REASON_PAIR_DRAIN_TRIGGER,
                "pair_drain_trigger",
            ),
            (
                TriggerCancelReason::TRIGGER_CANCEL_REASON_PAIR_DRAIN_TWAP,
                "pair_drain_twap",
            ),
            (
                TriggerCancelReason::TRIGGER_CANCEL_REASON_PAIR_DRAIN_LADDER,
                "pair_drain_ladder",
            ),
            (
                TriggerCancelReason::TRIGGER_CANCEL_REASON_PAIR_DRAIN_ATTACHED_LEG,
                "pair_drain_attached_leg",
            ),
            (
                TriggerCancelReason::TRIGGER_CANCEL_REASON_MARKET_HALTED,
                "market_halted",
            ),
            // A POV whose duration ended (14), and one ended because its
            // market was disabled (15).
            (
                TriggerCancelReason::TRIGGER_CANCEL_REASON_EXPIRED,
                "expired",
            ),
            (
                TriggerCancelReason::TRIGGER_CANCEL_REASON_PAIR_DRAIN_POV,
                "pair_drain_pov",
            ),
        ];
        assert_eq!(
            (
                TriggerCancelReason::TRIGGER_CANCEL_REASON_EXPIRED.to_i32(),
                TriggerCancelReason::TRIGGER_CANCEL_REASON_PAIR_DRAIN_POV.to_i32()
            ),
            (14, 15)
        );
        for (reason, want) in cancels {
            let trigger = trigger_from_proto(&ProtoTrigger {
                trigger_id: 1,
                terminal_reason: Some(trigger::TerminalReason::CancelReason(reason.into())),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(trigger.cancel_reason, want);
            let event = trigger_event_from_proto(&ProtoTriggerEvent {
                trigger_id: 1,
                terminal_reason: Some(trigger_event::TerminalReason::CancelReason(reason.into())),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(event.cancel_reason, want);
        }

        let failures = [
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_INDEX_PRICE_UNAVAILABLE,
                "index_price_unavailable",
            ),
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_TRIGGER_WOULD_TRIGGER_IMMEDIATELY,
                "trigger_would_trigger_immediately",
            ),
            // A trigger a halted market refuses ends `failed` with the named
            // reason 8, on the trigger and on its `failed` event.
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_MARKET_HALTED,
                "market_halted",
            ),
            // A standalone trigger whose order the price band refuses (60),
            // and a quote amount, a BUY's budget or a SELL's proceeds
            // target, too small for one step (68, renamed from
            // MAX_QUOTE_DEBIT_TOO_SMALL).
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_PRICE_BAND_VIOLATION,
                "price_band_violation",
            ),
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_QUOTE_SIZE_TOO_SMALL,
                "quote_size_too_small",
            ),
            // A POV refused at creation for its rate (316) or duration (317).
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_POV_RATE_INVALID,
                "pov_rate_invalid",
            ),
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_POV_DURATION_INVALID,
                "pov_duration_invalid",
            ),
            // An OCO leg that placed its fourth order with quantity left.
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_LEG_CHILD_LIMIT,
                "leg_child_limit",
            ),
        ];
        assert_eq!(
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_POV_RATE_INVALID.to_i32(),
                TriggerFailureReason::TRIGGER_FAILURE_REASON_POV_DURATION_INVALID.to_i32()
            ),
            (316, 317)
        );
        assert_eq!(
            TriggerFailureReason::TRIGGER_FAILURE_REASON_PRICE_BAND_VIOLATION.to_i32(),
            60
        );
        assert_eq!(
            TriggerFailureReason::TRIGGER_FAILURE_REASON_QUOTE_SIZE_TOO_SMALL.to_i32(),
            68
        );
        for (reason, want) in failures {
            let trigger = trigger_from_proto(&ProtoTrigger {
                trigger_id: 1,
                terminal_reason: Some(trigger::TerminalReason::FailureReason(reason.into())),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(trigger.failure_reason, want);
            let event = trigger_event_from_proto(&ProtoTriggerEvent {
                trigger_id: 1,
                terminal_reason: Some(trigger_event::TerminalReason::FailureReason(reason.into())),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(event.failure_reason, want);
        }
    }

    #[test]
    fn trigger_stops_from_cancel_all_carry_their_reasons() {
        let canceled = trigger_from_proto(&ProtoTrigger {
            trigger_id: 5,
            terminal_reason: Some(trigger::TerminalReason::CancelReason(
                TriggerCancelReason::TRIGGER_CANCEL_REASON_CANCEL_ALL.into(),
            )),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(canceled.cancel_reason, "cancel_all");
        // A fire refused while the trigger was being stopped placed nothing;
        // the trigger then ends canceled `cancel_all`.
        let refused = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 6,
            trigger_type: TriggerType::StopLoss.into(),
            event_type: TriggerEventType::EventFireRefused.into(),
            fire_refusal_reason: Some(
                TriggerFailureReason::TRIGGER_FAILURE_REASON_TRIGGER_STOPPING.into(),
            ),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(refused.fire_refusal_reason, "trigger_stopping");
        assert!(refused.cancel_reason.is_empty() && refused.failure_reason.is_empty());
    }

    /// A live trigger's read says what it holds, exactly, and why its latest
    /// fire waits; a read without a hold reports none, not a zero one.
    #[test]
    fn a_trigger_reads_its_hold_and_why_its_latest_fire_was_refused() {
        use crate::proto::polyester::r#type::v1::U128;
        let read = |hold: Option<ProtoTriggerHold>, reason: Option<TriggerFailureReason>| {
            trigger_from_proto(&ProtoTrigger {
                trigger_id: 5,
                status: TriggerStatus::StatusArmed.into(),
                hold: hold.into(),
                fire_refusal_reason: reason.map(Into::into),
                ..Default::default()
            })
        };
        let hold = |hi, lo| ProtoTriggerHold {
            asset_id: 7,
            amount: U128 {
                hi,
                lo,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let held = read(Some(hold(9, 12_390_706_187_967_438_848)), None)
            .unwrap()
            .hold
            .expect("a hold");
        assert_eq!((held.asset_id, held.amount.asset_id()), (7, Some(7)));
        assert_eq!(held.amount.as_scaled(), 178_411_402_851_353_403_392);
        let zero = read(Some(hold(0, 0)), None).unwrap().hold.expect("a hold");
        assert_eq!(zero.amount.as_scaled(), 0);
        let none = read(None, None).unwrap();
        assert_eq!((none.hold, none.fire_refusal_reason.as_str()), (None, ""));
        assert!(matches!(
            read(Some(hold(u64::MAX, 0)), None),
            Err(crate::Error::ResponseContract { .. })
        ));
        for (reason, want) in [
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_EXIT_PRICE_OUT_OF_BOUNDS,
                "exit_price_out_of_bounds",
            ),
            (
                TriggerFailureReason::TRIGGER_FAILURE_REASON_EXIT_MARGIN_INSUFFICIENT,
                "exit_margin_insufficient",
            ),
        ] {
            let waiting = read(None, Some(reason)).unwrap();
            assert_eq!(waiting.fire_refusal_reason, want);
            assert_eq!(waiting.status, "armed");
            assert!(waiting.failure_reason.is_empty());
        }
    }

    /// A trigger failure reason's number is the orders error code of the same
    /// number, with the same name after the prefix, as the contract states.
    #[test]
    fn a_trigger_failure_reason_is_the_order_code_of_its_number() {
        use crate::proto::orders::v1::ErrorCode;
        for reason in TriggerFailureReason::values() {
            let name = reason.proto_name();
            if *reason == TriggerFailureReason::TRIGGER_FAILURE_REASON_UNSPECIFIED {
                continue;
            }
            let code = ErrorCode::from_i32(reason.to_i32())
                .unwrap_or_else(|| panic!("{name} ({}) names no order code", reason.to_i32()));
            assert_eq!(
                name.trim_start_matches("TRIGGER_FAILURE_REASON_"),
                code.proto_name().trim_start_matches("ERROR_CODE_"),
                "{}",
                reason.to_i32()
            );
        }
    }

    /// `TRIGGER_FAILURE_REASON_CELL_BOOK_FULL` (338), as read from the wire.
    #[test]
    fn a_cell_book_full_fire_refusal_is_labelled() {
        let refused = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 5,
            fire_refusal_reason: Some(buffa::EnumValue::from(338)),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(refused.fire_refusal_reason, "cell_book_full");
    }

    /// `TRIGGER_FAILURE_REASON_CELL_BOOK_FULL` (338), as read from the wire,
    /// and a number this SDK does not know.
    #[test]
    fn a_cell_book_full_failure_reason_is_labelled() {
        let failed = trigger_from_proto(&ProtoTrigger {
            trigger_id: 5,
            terminal_reason: Some(trigger::TerminalReason::FailureReason(
                buffa::EnumValue::from(338),
            )),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(failed.failure_reason, "cell_book_full");
        let event = trigger_event_from_proto(&ProtoTriggerEvent {
            terminal_reason: Some(trigger_event::TerminalReason::FailureReason(
                buffa::EnumValue::from(338),
            )),
            ..Default::default()
        });
        assert_eq!(event.unwrap().failure_reason, "cell_book_full");
        let other = trigger_from_proto(&ProtoTrigger {
            trigger_id: 5,
            terminal_reason: Some(trigger::TerminalReason::FailureReason(
                buffa::EnumValue::Unknown(9_999),
            )),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(other.failure_reason, "UNKNOWN_TRIGGER_FAILURE_REASON(9999)");
    }

    #[test]
    fn trigger_terminal_reasons_map_oneof_and_unspecified_is_empty() {
        let canceled = trigger_from_proto(&ProtoTrigger {
            trigger_id: 5,
            terminal_reason: Some(trigger::TerminalReason::CancelReason(
                TriggerCancelReason::TRIGGER_CANCEL_REASON_OCO.into(),
            )),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(canceled.cancel_reason, "oco");
        assert!(canceled.failure_reason.is_empty());

        let unspecified = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 6,
            terminal_reason: Some(trigger_event::TerminalReason::CancelReason(
                TriggerCancelReason::TRIGGER_CANCEL_REASON_UNSPECIFIED.into(),
            )),
            ..Default::default()
        })
        .unwrap();
        assert!(unspecified.cancel_reason.is_empty());
        assert!(unspecified.failure_reason.is_empty());

        let unknown = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 7,
            terminal_reason: Some(trigger_event::TerminalReason::FailureReason(
                buffa::EnumValue::Unknown(321),
            )),
            ..Default::default()
        })
        .unwrap();
        assert!(unknown.cancel_reason.is_empty());
        assert_eq!(
            unknown.failure_reason,
            "UNKNOWN_TRIGGER_FAILURE_REASON(321)"
        );

        // Unknown reasons still decode with their number.
        let unknown = trigger_from_proto(&ProtoTrigger {
            trigger_id: 8,
            terminal_reason: Some(trigger::TerminalReason::FailureReason(
                buffa::EnumValue::Unknown(321),
            )),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            unknown.failure_reason,
            "UNKNOWN_TRIGGER_FAILURE_REASON(321)"
        );
        let unknown_event = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 8,
            terminal_reason: Some(trigger_event::TerminalReason::FailureReason(
                buffa::EnumValue::Unknown(321),
            )),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(
            unknown_event.failure_reason,
            "UNKNOWN_TRIGGER_FAILURE_REASON(321)"
        );
    }

    #[test]
    fn trigger_event_absent_fire_price_is_none() {
        let event = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 1,
            trigger_type: TriggerType::Twap.into(),
            event_type: TriggerEventType::EventFired.into(),
            child_seq: 1,
            fire_price_ticks: None,
            ..Default::default()
        })
        .unwrap();
        assert!(event.fire_price.is_none());
    }

    #[test]
    fn trigger_event_preserves_unknown_event_type_number() {
        let event = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 1,
            event_type: buffa::EnumValue::Unknown(321),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(event.event_type, "UNKNOWN(321)");
    }

    #[test]
    fn trigger_event_type_from_label_validates() {
        assert_eq!(
            trigger_event_type_from_label("fired").unwrap(),
            TriggerEventType::EventFired
        );
        assert_eq!(
            trigger_event_type_from_label("canceled").unwrap(),
            TriggerEventType::EventCanceled
        );
        assert_eq!(
            trigger_event_type_from_label("failed").unwrap(),
            TriggerEventType::EventFailed
        );
        assert_eq!(
            trigger_event_type_from_label("activated").unwrap(),
            TriggerEventType::EventActivated
        );
        assert_eq!(
            trigger_event_type_from_label("armed").unwrap(),
            TriggerEventType::EventArmed
        );
        assert_eq!(
            trigger_event_type_from_label("fire_refused").unwrap(),
            TriggerEventType::EventFireRefused
        );
        assert_eq!(
            trigger_event_type_from_label("exit_modified").unwrap(),
            TriggerEventType::EventExitModified
        );
        assert!(trigger_event_type_from_label("nope").is_err());
    }

    /// A leg whose placed order was amended or replaced names the order
    /// working after the change, with the fire's `child_seq`; it is not
    /// terminal.
    #[test]
    fn trigger_event_decodes_a_modified_exit_leg() {
        let event = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 6,
            trigger_type: TriggerType::StopLoss.into(),
            event_type: TriggerEventType::EventExitModified.into(),
            child_seq: 1,
            child_order_id: 92,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(event.event_type, "exit_modified");
        assert_eq!(event.child_seq, 1);
        assert_eq!(event.child_order_id, pid(IdKind::Order, 92));
        assert!(event.cancel_reason.is_empty() && event.failure_reason.is_empty());
        assert!(event.fire_refusal_reason.is_empty());
    }

    #[test]
    fn trigger_event_decodes_a_refused_fire_and_its_reason() {
        let event = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 6,
            trigger_type: TriggerType::TakeProfit.into(),
            event_type: TriggerEventType::EventFireRefused.into(),
            child_seq: 1,
            fire_price_ticks: Some(104_000_000_000),
            fire_refusal_reason: Some(TriggerFailureReason::RateLimitExceeded.into()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(event.event_type, "fire_refused");
        assert_eq!(event.fire_refusal_reason, "rate_limit_exceeded");
        assert_eq!(event.child_seq, 1);
        assert!(event.child_order_id.is_empty());
        assert_eq!(event.fire_price.unwrap().format(), "104");
        // A refused fire is not terminal: no terminal reason is set.
        assert!(event.cancel_reason.is_empty() && event.failure_reason.is_empty());

        for (reason, want) in [
            (
                TriggerFailureReason::AccountRepairing.into(),
                "account_repairing".to_owned(),
            ),
            (
                TriggerFailureReason::MarketHalted.into(),
                "market_halted".to_owned(),
            ),
            (
                TriggerFailureReason::MinNotional.into(),
                "min_notional".to_owned(),
            ),
            (
                TriggerFailureReason::SelfTradePrevented.into(),
                "self_trade_prevented".to_owned(),
            ),
            (
                buffa::EnumValue::Unknown(321),
                "UNKNOWN_TRIGGER_FAILURE_REASON(321)".to_owned(),
            ),
        ] {
            let event = trigger_event_from_proto(&ProtoTriggerEvent {
                trigger_id: 6,
                event_type: TriggerEventType::EventFireRefused.into(),
                fire_refusal_reason: Some(reason),
                ..Default::default()
            })
            .unwrap();
            assert_eq!(event.fire_refusal_reason, want);
        }

        // Only a refused fire carries a refusal reason.
        let fired = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 6,
            event_type: TriggerEventType::EventFired.into(),
            ..Default::default()
        })
        .unwrap();
        assert!(fired.fire_refusal_reason.is_empty());
    }

    /// A ladder level the order book rejects when it arrives is reported
    /// after its `fired` event as `fire_refused` with the same `child_seq`,
    /// its reason and the level's price, while the ladder keeps working: that
    /// level was not placed.
    #[test]
    fn ladder_level_the_book_rejects_is_a_refused_fire_of_its_child_seq() {
        let fired = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 8,
            trigger_type: TriggerType::Ladder.into(),
            event_type: TriggerEventType::EventFired.into(),
            child_seq: 3,
            child_order_id: 91,
            fire_price_ticks: Some(61_000_000_000_000),
            ..Default::default()
        })
        .unwrap();
        let refused = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 8,
            trigger_type: TriggerType::Ladder.into(),
            event_type: TriggerEventType::EventFireRefused.into(),
            child_seq: 3,
            fire_price_ticks: Some(61_000_000_000_000),
            fire_refusal_reason: Some(
                TriggerFailureReason::TRIGGER_FAILURE_REASON_POST_ONLY_CROSS.into(),
            ),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(fired.trigger_type, "ladder");
        assert_eq!(
            (fired.event_type.as_str(), refused.event_type.as_str()),
            ("fired", "fire_refused")
        );
        assert_eq!(fired.child_seq, refused.child_seq);
        assert_eq!(fired.child_order_id, pid(IdKind::Order, 91));
        assert_eq!(refused.fire_refusal_reason, "post_only_cross");
        assert_eq!(refused.fire_price, fired.fire_price);
        assert!(refused.failure_reason.is_empty() && refused.cancel_reason.is_empty());
    }

    #[test]
    fn account_repairing_is_a_named_trigger_failure_reason() {
        let failed = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 7,
            event_type: TriggerEventType::EventFailed.into(),
            terminal_reason: Some(trigger_event::TerminalReason::FailureReason(
                TriggerFailureReason::AccountRepairing.into(),
            )),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(failed.failure_reason, "account_repairing");
    }

    #[test]
    fn self_trade_prevented_is_a_refused_fire_that_names_its_child_order() {
        // Self-trade prevention expired the attached exit's order: the leg
        // stays live, and `child_seq` names the order that was placed and
        // expired. It is no terminal reason.
        let event = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 6,
            trigger_type: TriggerType::StopLoss.into(),
            event_type: TriggerEventType::EventFireRefused.into(),
            child_seq: 2,
            child_order_id: 77,
            fire_price_ticks: Some(104_000_000_000),
            fire_refusal_reason: Some(
                TriggerFailureReason::TRIGGER_FAILURE_REASON_SELF_TRADE_PREVENTED.into(),
            ),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(event.event_type, "fire_refused");
        assert_eq!(event.fire_refusal_reason, "self_trade_prevented");
        assert_eq!(event.child_seq, 2);
        assert_eq!(event.child_order_id, pid(IdKind::Order, 77));
        assert!(event.cancel_reason.is_empty() && event.failure_reason.is_empty());
    }

    #[test]
    fn trigger_event_decodes_trailing_activation() {
        let event = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 4,
            trigger_type: TriggerType::TrailingStop.into(),
            event_type: TriggerEventType::EventActivated.into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(event.event_type, "activated");
    }

    #[test]
    fn trigger_event_decodes_attached_leg_armed() {
        let event = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 5,
            trigger_type: TriggerType::TakeProfit.into(),
            event_type: TriggerEventType::EventArmed.into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(event.event_type, "armed");
    }

    #[test]
    fn trigger_event_accepts_millisecond_shaped_ts_ns() {
        let event = trigger_event_from_proto(&ProtoTriggerEvent {
            trigger_id: 1,
            ts_ns: 1_700_000_000_000,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(event.ts_ns, "1700000000000");
    }

    #[test]
    fn cancel_all_triggers_decodes_status_count_and_time() {
        use crate::proto::triggers::v1::{CancelAllTriggersResponse, cancel_all_triggers_response};
        let submitted = cancel_all_triggers_from_proto(&CancelAllTriggersResponse {
            status: cancel_all_triggers_response::Status::SUBMITTED.into(),
            matched_triggers: u32::MAX,
            ts_ns: 1_767_225_600_123_456_789,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(submitted.status, "submitted");
        assert_eq!(submitted.matched_triggers, u32::MAX);
        assert_eq!(submitted.ts_ns, 1_767_225_600_123_456_789);

        // A dry run with only `ts` reads its time from it.
        let dry_run = cancel_all_triggers_from_proto(&CancelAllTriggersResponse {
            status: cancel_all_triggers_response::Status::DRY_RUN.into(),
            matched_triggers: 3,
            ts: Timestamp {
                seconds: 2,
                nanos: 5,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(dry_run.status, "dry_run");
        assert_eq!(dry_run.matched_triggers, 3);
        assert_eq!(dry_run.ts_ns, 2_000_000_005);

        for status in [0, 9] {
            let err = cancel_all_triggers_from_proto(&CancelAllTriggersResponse {
                status: buffa::EnumValue::from(status),
                ..Default::default()
            })
            .unwrap_err();
            assert!(
                matches!(err, crate::Error::ResponseContract { .. }),
                "{status}: {err:?}"
            );
        }
    }
}
