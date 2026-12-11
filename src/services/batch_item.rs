//! Batch items whose mistake the API answers for that item alone.
//!
//! The API checks each batch create item on its own: an item with a mistake
//! is rejected alone, with the API's code and, when it names a field, the
//! violation, and the other items are admitted. Such an item is sent as
//! given, its mistake included, so the API names the mistake. A batch
//! replace item with a mark-price leg, or a trailing stop without a
//! distance or with a slippage cap of 10000 basis points, is likewise sent
//! as given: the API answers it on the item. An item the wire cannot carry
//! as given, or would carry as something else, is still refused before
//! sending.

use super::correlation_id::new_order_client_order_id_format;
use super::orders::timestamp_from_system_time;
use crate::catalogs::Market;
use crate::models::{
    AttachedRisk, CreateOrderParams, CreateOrderType, CreateSide, CreateTimeInForce, FeeAsset,
    MaxSlippage, OrderSelfTradePrevention, PegReference, RiskLeg, TrailingDistance, TrailingStop,
    TriggerPriceSourceKind,
};
use crate::proto::orders::v1::{
    FeeAsset as ProtoFeeAsset, LimitFok, LimitGtc, LimitGtd, LimitIoc, MarketIoc, OrderIntent,
    PegReference as ProtoPegReference, RiskExecution, RiskLimitGtc, RiskPolicy,
    SelfTradePreventionMode, Side, StaticPeg, StopLossPolicy, TakeProfitPolicy, TrailingStopPolicy,
    TriggerPriceSource, market_ioc, order_intent, risk_execution, risk_policy,
    trailing_stop_policy,
};
use crate::types::{Price, Quantity, QuantityDomain};

/// The wire's self-trade prevention mode for `mode`, expire maker when unset.
pub(super) fn stp_mode(
    mode: Option<OrderSelfTradePrevention>,
) -> buffa::EnumValue<SelfTradePreventionMode> {
    match mode.unwrap_or(OrderSelfTradePrevention::ExpireMaker) {
        OrderSelfTradePrevention::ExpireTaker => SelfTradePreventionMode::ExpireTaker,
        OrderSelfTradePrevention::ExpireMaker => SelfTradePreventionMode::ExpireMaker,
        OrderSelfTradePrevention::ExpireBoth => SelfTradePreventionMode::ExpireBoth,
        OrderSelfTradePrevention::Decrement => SelfTradePreventionMode::Decrement,
    }
    .into()
}

/// The [`OrderIntent`] of batch create item `params` as given, against
/// `pair`, the listed pair it names, if any: each value the wire can carry
/// is put on it unchecked, so the API answers the item's mistake for the
/// item alone. `None` when the wire cannot carry the item as given: a value
/// its execution has no field for, a value of 0 the field reads as unset,
/// two sizes, a stop loss beside a trailing stop, or a value that does not
/// fit `pair`. A symbol ID of 0 is sent only for an item that names no
/// symbol, with a base quantity given scaled: without a pair nothing checks
/// a scale.
pub(super) fn order_intent_as_given(
    params: &CreateOrderParams,
    pair: Option<&Market>,
) -> Option<OrderIntent> {
    if params.symbol_id == Some(0) && !params.symbol.trim().is_empty() {
        return None;
    }
    let symbol = pair.map(|pair| pair.symbol.as_str());
    let mut intent = OrderIntent {
        symbol_id: params.symbol_id.or(pair.map(|pair| pair.symbol_id))?,
        side: match params.side {
            CreateSide::Buy => Side::Buy.into(),
            CreateSide::Sell => Side::Sell.into(),
        },
        client_order_id: client_order_id_as_given(params.client_order_id.as_deref()),
        fee_asset: match params.fee_asset.unwrap_or(FeeAsset::Quote) {
            FeeAsset::Quote => ProtoFeeAsset::Quote.into(),
            FeeAsset::Base => ProtoFeeAsset::Base.into(),
        },
        self_trade_prevention_mode: stp_mode(params.self_trade_prevention),
        ..Default::default()
    };
    intent.sizing = match (
        &params.quantity,
        &params.max_quote_debit_scaled,
        &params.quote_proceeds_scaled,
    ) {
        (None, None, None) => None,
        (Some(qty), None, None) => Some(order_intent::Sizing::BaseQtyScaled(base_as_given(
            qty, pair,
        )?)),
        (None, Some(debit), None) => Some(order_intent::Sizing::MaxQuoteDebitScaled(
            quote_as_given(debit, pair)?,
        )),
        (None, None, Some(proceeds)) => Some(order_intent::Sizing::QuoteProceedsScaled(
            quote_as_given(proceeds, pair)?,
        )),
        _ => return None,
    };
    intent.execution = Some(execution_as_given(params, pair, symbol)?);
    if let Some(peg) = params.peg {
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
        *intent.attached_risk.get_or_insert_default() =
            risk_policy_as_given(risk, params.side, symbol)?;
    }
    Some(intent)
}

/// A new order's client order ID as the API reads it: trimmed when it keeps
/// the rule, empty when blank, and as given when it breaks the rule.
pub(crate) fn client_order_id_as_given(id: Option<&str>) -> String {
    match new_order_client_order_id_format(id) {
        Ok(id) => id.unwrap_or_default(),
        Err(_) => id.unwrap_or_default().to_owned(),
    }
}

/// A base quantity's scaled value: it must fit `pair`, the pair's scale,
/// symbol and ID, and an `i64`. Without a pair there is no scale to check a
/// quantity's own against, so only one without a scale, already in the
/// pair's units, is sent.
fn base_as_given(qty: &Quantity, pair: Option<&Market>) -> Option<i64> {
    match pair {
        Some(pair) => qty
            .compatible_with(
                QuantityDomain::OrderBase,
                Some(pair.base_quantity_scale),
                Some(&pair.symbol),
                Some(pair.symbol_id),
            )
            .ok()?,
        None if qty.scale().is_some() || qty.domain() != QuantityDomain::OrderBase => {
            return None;
        }
        None => {}
    }
    Some(qty.as_scaled())
}

/// A quote amount's scaled value: it must carry its scale and fit `pair`'s
/// quote scale, symbol and ID, and an `i64`. Without a pair nothing checks
/// its scale, so it is not sent.
fn quote_as_given(qty: &Quantity, pair: Option<&Market>) -> Option<i64> {
    let pair = pair?;
    qty.scale()?;
    qty.compatible_with(
        QuantityDomain::OrderQuote,
        Some(pair.quote_quantity_scale?),
        Some(&pair.symbol),
        Some(pair.symbol_id),
    )
    .ok()?;
    Some(qty.as_scaled())
}

/// A price's ticks: it must fit `symbol`.
fn price_as_given(price: &Price, symbol: Option<&str>) -> Option<i64> {
    price.compatible_with(symbol).ok()?;
    Some(price.as_ticks())
}

/// The execution `params` selects, with its values as given. `None` when
/// the execution has no field for a value set: a market order's time in
/// force other than IOC, expiry, post-only flag, price or display quantity;
/// a limit order's market settings; a limit IOC or FOK order's post-only
/// flag, expiry or display quantity; a GTC order's expiry; a market
/// reference price of 0, which the field reads as none.
fn execution_as_given(
    params: &CreateOrderParams,
    pair: Option<&Market>,
    symbol: Option<&str>,
) -> Option<order_intent::Execution> {
    let post_only = params.post_only.unwrap_or(false);
    Some(match params.order_type {
        CreateOrderType::Market => {
            if !matches!(params.time_in_force, None | Some(CreateTimeInForce::Ioc))
                || params.expire_at.is_some()
                || post_only
                || params.price.is_some()
                || params.display_quantity.is_some()
            {
                return None;
            }
            let mut market = MarketIoc::default();
            if let Some(reference) = params.market_client_ref_price.as_ref() {
                let ticks = price_as_given(reference, symbol)?;
                if ticks <= 0 {
                    return None;
                }
                market.client_ref_price_ticks = Some(ticks);
            }
            market.max_slippage = params.market_max_slippage.map(|slippage| match slippage {
                MaxSlippage::Ticks(v) => market_ioc::MaxSlippage::MaxSlippageTicks(v),
                MaxSlippage::Bps(v) => market_ioc::MaxSlippage::MaxSlippageBps(v),
            });
            order_intent::Execution::MarketIoc(Box::new(market))
        }
        CreateOrderType::Limit => {
            if params.market_max_slippage.is_some() || params.market_client_ref_price.is_some() {
                return None;
            }
            let price_ticks = match params.price.as_ref() {
                None => 0,
                Some(price) => price_as_given(price, symbol)?,
            };
            let display_qty_scaled = match params.display_quantity.as_ref() {
                None => 0,
                Some(display) if display.as_scaled() > 0 => base_as_given(display, pair)?,
                Some(_) => return None,
            };
            match params.time_in_force {
                Some(tif @ (CreateTimeInForce::Ioc | CreateTimeInForce::Fok)) => {
                    if post_only || params.expire_at.is_some() || params.display_quantity.is_some()
                    {
                        return None;
                    }
                    if tif == CreateTimeInForce::Ioc {
                        order_intent::Execution::LimitIoc(Box::new(LimitIoc {
                            price_ticks,
                            ..Default::default()
                        }))
                    } else {
                        order_intent::Execution::LimitFok(Box::new(LimitFok {
                            price_ticks,
                            ..Default::default()
                        }))
                    }
                }
                Some(CreateTimeInForce::Gtd) => {
                    let mut limit = LimitGtd {
                        price_ticks,
                        post_only,
                        display_qty_scaled,
                        ..Default::default()
                    };
                    if let Some(expire_at) = params.expire_at {
                        *limit.expire_at.get_or_insert_default() =
                            timestamp_from_system_time(expire_at).ok()?;
                    }
                    order_intent::Execution::LimitGtd(Box::new(limit))
                }
                Some(CreateTimeInForce::Gtc) | None => {
                    if params.expire_at.is_some() {
                        return None;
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
    })
}

/// `risk`, attached to an order of `side`, as a [`RiskPolicy`] as given.
/// `None` when the wire cannot carry it: no leg, a stop loss beside a
/// trailing stop, a market child with a limit price, a trailing stop's order
/// type, or a value of 0 the field reads as none that would change the
/// order: a trailing stop's activation price of 0, or its maximum price of 0
/// on a selling parent ([`trailing_as_given`]).
fn risk_policy_as_given(
    risk: &AttachedRisk,
    side: CreateSide,
    symbol: Option<&str>,
) -> Option<RiskPolicy> {
    if risk.stop_loss.is_some() && risk.trailing_stop.is_some() {
        return None;
    }
    if risk.take_profit.is_none() && risk.stop_loss.is_none() && risk.trailing_stop.is_none() {
        return None;
    }
    let mut policy = RiskPolicy {
        oco: risk.oco,
        ..Default::default()
    };
    if let Some(leg) = risk.take_profit.as_ref() {
        let mut tp = TakeProfitPolicy {
            trigger_price_ticks: trigger_as_given(leg, symbol)?,
            trigger_price_source: source_as_given(leg.trigger_price_source),
            ..Default::default()
        };
        *tp.child.get_or_insert_default() = child_as_given(leg, symbol)?;
        *policy.take_profit.get_or_insert_default() = tp;
    }
    if let Some(leg) = risk.stop_loss.as_ref() {
        let mut sl = StopLossPolicy {
            trigger_price_ticks: trigger_as_given(leg, symbol)?,
            trigger_price_source: source_as_given(leg.trigger_price_source),
            ..Default::default()
        };
        *sl.child.get_or_insert_default() = child_as_given(leg, symbol)?;
        policy.stop_leg = Some(risk_policy::StopLeg::StopLoss(Box::new(sl)));
    } else if let Some(stop) = risk.trailing_stop.as_ref() {
        policy.stop_leg = Some(risk_policy::StopLeg::TrailingStop(Box::new(
            trailing_as_given(stop, side, symbol)?,
        )));
    }
    Some(policy)
}

fn trigger_as_given(leg: &RiskLeg, symbol: Option<&str>) -> Option<i64> {
    match leg.trigger_price.as_ref() {
        None => Some(0),
        Some(price) => price_as_given(price, symbol),
    }
}

fn source_as_given(kind: Option<TriggerPriceSourceKind>) -> buffa::EnumValue<TriggerPriceSource> {
    match kind {
        None => TriggerPriceSource::TriggerPriceSourceUnspecified,
        Some(TriggerPriceSourceKind::LastPrice) => TriggerPriceSource::LastPrice,
        Some(TriggerPriceSourceKind::IndexPrice) => TriggerPriceSource::IndexPrice,
        Some(TriggerPriceSourceKind::MarkPrice) => TriggerPriceSource::MarkPrice,
    }
    .into()
}

fn child_as_given(leg: &RiskLeg, symbol: Option<&str>) -> Option<RiskExecution> {
    let execution = match (
        leg.order_type.unwrap_or(CreateOrderType::Market),
        leg.limit_price.as_ref(),
    ) {
        (CreateOrderType::Market, None) => risk_execution::Execution::MarketIoc(Box::default()),
        (CreateOrderType::Market, Some(_)) => return None,
        (CreateOrderType::Limit, price) => {
            risk_execution::Execution::LimitGtc(Box::new(RiskLimitGtc {
                price_ticks: match price {
                    None => 0,
                    Some(price) => price_as_given(price, symbol)?,
                },
                ..Default::default()
            }))
        }
    };
    Some(RiskExecution {
        execution: Some(execution),
        ..Default::default()
    })
}

/// `stop`, attached to an order of `side`, as a [`TrailingStopPolicy`] as
/// given. A maximum price of 0 reads as none on the wire: the trailing stop of
/// a buying parent sells and takes none, so it is sent as none, and the API
/// places it without one; the trailing stop of a selling parent buys back
/// and needs one, so it is not sent (`None`), and the API's rule that it
/// requires one is answered before sending.
#[allow(deprecated)]
fn trailing_as_given(
    stop: &TrailingStop,
    side: CreateSide,
    symbol: Option<&str>,
) -> Option<TrailingStopPolicy> {
    if stop.order_type.is_some() {
        return None;
    }
    let mut proto = TrailingStopPolicy {
        trigger_price_source: source_as_given(stop.trigger_price_source),
        ..Default::default()
    };
    if let Some(activation) = stop.activation_price.as_ref() {
        proto.activation_price_ticks = positive_price_as_given(activation, symbol)?;
    }
    if let Some(limit) = stop.limit_price.as_ref() {
        proto.limit_price_ticks = match price_as_given(limit, symbol)? {
            0 if side == CreateSide::Buy => 0,
            ticks if ticks > 0 => ticks,
            _ => return None,
        };
    }
    proto.trailing_distance = stop.distance.map(|distance| match distance {
        TrailingDistance::Ticks(v) => {
            trailing_stop_policy::TrailingDistance::TrailingDistanceTicks(v)
        }
        TrailingDistance::Bps(v) => trailing_stop_policy::TrailingDistance::TrailingDistanceBps(v),
    });
    proto.max_slippage = stop.max_slippage.map(|slippage| match slippage {
        MaxSlippage::Ticks(v) => trailing_stop_policy::MaxSlippage::MaxSlippageTicks(v),
        MaxSlippage::Bps(v) => trailing_stop_policy::MaxSlippage::MaxSlippageBps(v),
    });
    Some(proto)
}

/// A price whose field reads 0 as none: `None` unless it is positive.
fn positive_price_as_given(price: &Price, symbol: Option<&str>) -> Option<i64> {
    price_as_given(price, symbol).filter(|ticks| *ticks > 0)
}

/// The attached-leg values of a batch replace item the API answers on the
/// item: a mark-price trigger on any leg, which spot markets lack, and,
/// once the API knows the order's side, a trailing stop without a distance
/// or with a slippage cap of 10000 basis points, which request validation
/// takes.
#[derive(Debug, Default)]
pub(super) struct LegsAnsweredOnTheItem {
    take_profit_mark: bool,
    stop_loss_mark: bool,
    trailing_mark: bool,
    trailing_without_distance: bool,
    full_slippage_cap: bool,
}

/// A stand-in distance for a trailing stop sent without one, so the rest of
/// the policy is checked as usual; [`LegsAnsweredOnTheItem::restore`]
/// removes it.
const STAND_IN_DISTANCE: TrailingDistance = TrailingDistance::Ticks(1);
/// The largest slippage cap the SDK takes, standing in for 10000.
const STAND_IN_SLIPPAGE_BPS: i32 = 9_999;
const FULL_SLIPPAGE_BPS: i32 = 10_000;

impl LegsAnsweredOnTheItem {
    /// The values of `risk` the API answers on the item, and `risk` with
    /// each replaced by an accepted stand-in (the last price for a mark
    /// price), to check the rest of it as usual; `None` when it has none.
    pub(super) fn of(risk: &AttachedRisk) -> Option<(Self, AttachedRisk)> {
        let mark =
            |kind: Option<TriggerPriceSourceKind>| kind == Some(TriggerPriceSourceKind::MarkPrice);
        let mut legs = Self::default();
        let mut checked = risk.clone();
        if let Some(leg) = checked
            .take_profit
            .as_mut()
            .filter(|leg| mark(leg.trigger_price_source))
        {
            legs.take_profit_mark = true;
            leg.trigger_price_source = Some(TriggerPriceSourceKind::LastPrice);
        }
        if let Some(leg) = checked
            .stop_loss
            .as_mut()
            .filter(|leg| mark(leg.trigger_price_source))
        {
            legs.stop_loss_mark = true;
            leg.trigger_price_source = Some(TriggerPriceSourceKind::LastPrice);
        }
        if let Some(stop) = checked.trailing_stop.as_mut() {
            if mark(stop.trigger_price_source) {
                legs.trailing_mark = true;
                stop.trigger_price_source = Some(TriggerPriceSourceKind::LastPrice);
            }
            if stop.distance.is_none() {
                legs.trailing_without_distance = true;
                stop.distance = Some(STAND_IN_DISTANCE);
            }
            if stop.max_slippage == Some(MaxSlippage::Bps(FULL_SLIPPAGE_BPS)) {
                legs.full_slippage_cap = true;
                stop.max_slippage = Some(MaxSlippage::Bps(STAND_IN_SLIPPAGE_BPS));
            }
        }
        let any = legs.take_profit_mark
            || legs.stop_loss_mark
            || legs.trailing_mark
            || legs.trailing_without_distance
            || legs.full_slippage_cap;
        any.then_some((legs, checked))
    }

    /// Put the values the API answers on the item back on `policy`, the
    /// stand-ins' policy, as given.
    pub(super) fn restore(&self, policy: &mut RiskPolicy) {
        let mark = || TriggerPriceSource::MarkPrice.into();
        if self.take_profit_mark
            && let Some(tp) = policy.take_profit.as_option_mut()
        {
            tp.trigger_price_source = mark();
        }
        match policy.stop_leg.as_mut() {
            Some(risk_policy::StopLeg::StopLoss(sl)) if self.stop_loss_mark => {
                sl.trigger_price_source = mark();
            }
            Some(risk_policy::StopLeg::TrailingStop(stop)) => {
                if self.trailing_mark {
                    stop.trigger_price_source = mark();
                }
                if self.trailing_without_distance {
                    stop.trailing_distance = None;
                }
                if self.full_slippage_cap {
                    stop.max_slippage = Some(trailing_stop_policy::MaxSlippage::MaxSlippageBps(
                        FULL_SLIPPAGE_BPS,
                    ));
                }
            }
            _ => {}
        }
    }
}
