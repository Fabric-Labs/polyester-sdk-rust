//! Order list models: a working GTC limit order and a pending limit order or
//! take-profit and stop-loss OCO, placed once the working order has fully
//! executed and settled (OTO and OTOCO).

use super::{CreateSide, FeeAsset, OrderSelfTradePrevention, RiskLeg};
use crate::models::SubAccountScope;
use crate::types::{Price, Quantity};
use std::time::SystemTime;

/// Every phase label of an order list, as [`OrderList::phase`] reads it and
/// [`ListOrderListsOpts::phase`] takes it.
pub const ORDER_LIST_PHASE_VALUES: &[&str] = &[
    "waiting_working",
    "waiting_settlement",
    "pending_submitted",
    "failed",
    "canceled",
    "ended",
];

/// One good-till-canceled limit order of an order list: its working order or
/// its pending limit order.
///
/// Fields may be added in minor releases, so code outside this crate builds it
/// with [`Self::new`] and sets fields afterwards instead of a struct literal.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct OrderListLimitParams {
    /// Buy or sell, independently of the other member.
    pub side: CreateSide,
    /// Base quantity, at the pair's base quantity scale.
    pub qty: Quantity,
    /// Limit price.
    pub price: Price,
    /// Refuse the order if it would immediately take liquidity.
    pub post_only: bool,
    /// Asset the fee is paid in. `None` uses the API's default, the quote
    /// asset. `Base` is available only for eligible buys. When the pending
    /// member is an OCO, the working order pays its fee in the quote asset.
    pub fee_asset: Option<FeeAsset>,
}

impl OrderListLimitParams {
    /// A limit order of `qty` at `price`, not post-only, paying its fee in
    /// the API's default asset.
    pub fn new(side: CreateSide, qty: Quantity, price: Price) -> Self {
        Self {
            side,
            qty,
            price,
            post_only: false,
            fee_asset: None,
        }
    }
}

/// The take-profit and stop-loss OCO an OTOCO order list places once its
/// working order has fully executed and settled.
///
/// Both legs then behave as an OCO created with `triggers.create_oco`: the
/// first leg to reach its trigger price places its order for the remaining
/// quantity, and if that order fills only partly the other leg keeps
/// protecting the rest. When the whole quantity has traded, the leg whose
/// order traded last ends completed and the other ends canceled. Cancelling
/// either leg, the OCO, or the list cancels both. Both pay their fee in the
/// quote asset.
///
/// Each leg is a [`RiskLeg`], as an order's attached take-profit and
/// stop-loss: [`RiskLeg::market`] places a market order (IOC) and
/// [`RiskLeg::limit`] a resting limit order (GTC) when its trigger price is
/// reached, watching the last trade price, or the index price with
/// [`RiskLeg::with_trigger_price_source`]. The mark price is not supported
/// on spot. A leg's `state` is ignored.
///
/// Fields may be added in minor releases, so code outside this crate builds it
/// with [`Self::new`] and sets fields afterwards instead of a struct literal.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct OrderListOcoParams {
    /// The side both exits trade: a SELL sells base, a BUY buys it back.
    pub side: CreateSide,
    /// Base quantity both legs trade, at most the working order's quantity.
    pub qty: Quantity,
    /// The take-profit leg. For a SELL its trigger price is above the
    /// stop-loss's, for a BUY below it.
    pub take_profit: RiskLeg,
    /// The stop-loss leg.
    pub stop_loss: RiskLeg,
}

impl OrderListOcoParams {
    /// An OCO of `qty` with its two legs.
    pub fn new(side: CreateSide, qty: Quantity, take_profit: RiskLeg, stop_loss: RiskLeg) -> Self {
        Self {
            side,
            qty,
            take_profit,
            stop_loss,
        }
    }
}

/// Typed create-order-list params: a working GTC limit order, placed and
/// funded now, and exactly one pending member, a second GTC limit order
/// ([`Self::pending_order`], OTO) or a take-profit and stop-loss OCO
/// ([`Self::pending_oco`], OTOCO), on the same pair.
///
/// The pending member is submitted and funded only after the working order
/// fully executes and settles. A partial fill alone never submits it. Members
/// cannot be modified: cancel the list and create it again.
///
/// Fields may be added in minor releases, so code outside this crate builds it
/// with [`Self::oto`] or [`Self::otoco`] and sets fields afterwards instead
/// of a struct literal.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct CreateOrderListParams {
    /// Display symbol, such as `BTC-USDT`. Leave it empty and set
    /// [`symbol_id`](Self::symbol_id) to name the market by its ID instead.
    pub symbol: String,
    /// Connect market ID. With an empty `symbol` it names the market, and
    /// with both set they must name the same market. The ID must be in the
    /// hydrated catalog.
    pub symbol_id: Option<u32>,
    /// The idempotency key: unique for the account until 90 seconds after
    /// all of the list's obligations close. A create with identical terms
    /// under the same key recovers the original receipt during that window.
    /// 1 to 36 ASCII letters, digits, `.`, `_`, `:`, `/` or `-`
    /// (`^[A-Za-z0-9._:/-]{1,36}$`), sent exactly as given, never trimmed or
    /// generated. Any other ID is refused before sending with
    /// `ERROR_CODE_CLIENT_LIST_ID_INVALID` ([`crate::Error::Api`]), as
    /// `triggers.create_oco` refuses its `client_list_id`.
    pub client_list_id: String,
    /// The working limit order, placed and funded now.
    pub working: OrderListLimitParams,
    /// The pending limit order (OTO). Set exactly one of this and
    /// [`Self::pending_oco`].
    pub pending_order: Option<OrderListLimitParams>,
    /// The pending take-profit and stop-loss OCO (OTOCO). Set exactly one of
    /// this and [`Self::pending_order`].
    pub pending_oco: Option<OrderListOcoParams>,
    pub subaccount_id: SubAccountScope,
    /// Self-trade prevention mode of both members. `None` sends
    /// `expire_maker`, the API's default. `Decrement` is not available for an order
    /// list: it is refused before sending with `ERROR_CODE_VALIDATION_ERROR`
    /// and the violation `stp_mode` (rule `enum.not_in`).
    pub self_trade_prevention: Option<OrderSelfTradePrevention>,
}

impl CreateOrderListParams {
    /// An OTO list: `working`, then the limit order `pending_order` once
    /// `working` has fully executed and settled.
    pub fn oto(
        symbol: impl Into<String>,
        client_list_id: impl Into<String>,
        working: OrderListLimitParams,
        pending_order: OrderListLimitParams,
    ) -> Self {
        Self {
            symbol: symbol.into(),
            symbol_id: None,
            client_list_id: client_list_id.into(),
            working,
            pending_order: Some(pending_order),
            pending_oco: None,
            subaccount_id: SubAccountScope::Default,
            self_trade_prevention: None,
        }
    }

    /// An OTOCO list: `working`, then the take-profit and stop-loss OCO
    /// `pending_oco` once `working` has fully executed and settled.
    pub fn otoco(
        symbol: impl Into<String>,
        client_list_id: impl Into<String>,
        working: OrderListLimitParams,
        pending_oco: OrderListOcoParams,
    ) -> Self {
        Self {
            symbol: symbol.into(),
            symbol_id: None,
            client_list_id: client_list_id.into(),
            working,
            pending_order: None,
            pending_oco: Some(pending_oco),
            subaccount_id: SubAccountScope::Default,
            self_trade_prevention: None,
        }
    }
}

/// Selects one order list: by its permanent ID, readable after the list
/// ends, or by the latest list created under a client list ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderListKey {
    /// The list's public ID (`ol_`), from the creation receipt.
    OrderListId(String),
    /// The `client_list_id` of the account's most recent list created under
    /// it.
    ClientListId(String),
}

/// Options for [`crate::services::OrdersService::list_order_lists`] and
/// [`crate::services::OrdersService::order_lists`].
#[derive(Debug, Clone, Default)]
pub struct ListOrderListsOpts {
    pub subaccount_id: SubAccountScope,
    /// Only lists on this market, by name. Set at most one of this and
    /// [`Self::symbol_id`]. `None` for both lists every pair.
    pub symbol: Option<String>,
    /// Only lists on this market, by ID.
    pub symbol_id: Option<u32>,
    /// Only lists in this phase, one of [`ORDER_LIST_PHASE_VALUES`] in any
    /// case. Another label is refused with [`crate::Error::Validation`]
    /// before sending. `None` lists every phase.
    pub phase: Option<String>,
    /// Only lists whose obligations have not closed.
    pub open_only: bool,
    /// Inclusive creation lower bound. Without it the pages cover every list
    /// up to the end, newest first. With it the range up to the end is at
    /// most 31 days, and a longer one is refused with
    /// `ERROR_CODE_TIME_RANGE_TOO_LONG`.
    pub start_time: Option<SystemTime>,
    /// Exclusive creation upper bound. `None` takes the server's current
    /// time, which the first page fixes for its page tokens.
    pub end_time: Option<SystemTime>,
    /// Page size, at most 500. `None` or `Some(0)` takes the server's default
    /// of 100. Above 500 is refused with [`crate::Error::Validation`] before
    /// sending.
    pub limit: Option<u32>,
    /// `next_page_token` of the previous page, sent with the same account,
    /// filters and time bounds.
    pub page_token: Option<String>,
}

/// One limit order of a read order list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderListLimit {
    /// `buy`, `sell`, or `UNKNOWN(<number>)` for a side this SDK does not
    /// know.
    pub side: String,
    /// Base quantity, at the pair's base quantity scale once the catalogs are
    /// loaded (scaled units without them). `None` when the server sent none.
    pub qty: Option<Quantity>,
    /// Limit price. `None` when the server sent none.
    pub price: Option<Price>,
    pub post_only: bool,
    /// `quote`, `base`, empty when unset (the quote asset), or
    /// `UNKNOWN(<number>)`.
    pub fee_asset: String,
}

/// The take-profit and stop-loss OCO of a read OTOCO order list, as created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderListOco {
    /// The side both exits trade: `buy`, `sell`, or `UNKNOWN(<number>)`.
    pub side: String,
    /// Base quantity both legs trade, scaled as [`OrderListLimit::qty`].
    pub qty: Option<Quantity>,
    /// The take-profit leg: its trigger price, its order (`order_type`
    /// market, or limit with `limit_price`) and the price it watches (`None`
    /// for the last trade price). Its `state` is always `None`: read the leg
    /// with the trigger read, by [`OrderList::take_profit_trigger_id`].
    pub take_profit: Option<RiskLeg>,
    /// The stop-loss leg, as [`Self::take_profit`].
    pub stop_loss: Option<RiskLeg>,
}

/// An order list's most recent committed revision. Its members' executions
/// have their own revisions: read their fills with the order read, by
/// [`Self::working_order_id`] and [`Self::pending_order_id`], and an OTOCO's
/// legs with the trigger read, by [`Self::take_profit_trigger_id`] and
/// [`Self::stop_loss_trigger_id`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderList {
    /// Permanent public ID (`ol_`).
    pub order_list_id: String,
    /// The caller's original idempotency key.
    pub client_list_id: String,
    pub symbol_id: u32,
    /// The pair's display symbol from the loaded catalogs, empty without
    /// them.
    pub symbol: String,
    /// Admission time, in nanoseconds since the Unix epoch.
    pub created_ts_ns: u64,
    /// Time of the latest list revision, in nanoseconds since the Unix epoch.
    pub updated_ts_ns: u64,
    /// Increases on each state change, starting at 1.
    pub revision: u32,
    /// The list's overall state, independent of each order's status:
    /// `waiting_working`, `waiting_settlement`, `pending_submitted`, `failed`,
    /// `canceled` or `ended`, empty when unset, or `UNKNOWN(<number>)` for a
    /// phase this SDK does not know.
    pub phase: String,
    /// True once all obligations have closed.
    pub drained: bool,
    /// The working limit order's terms.
    pub working: OrderListLimit,
    /// The pending limit order's terms, as created (OTO). `None` when the
    /// pending member is an OCO. Funds are reserved at activation only.
    pub pending_order: Option<OrderListLimit>,
    /// The pending OCO's terms, as created (OTOCO). `None` when the pending
    /// member is a limit order.
    pub pending_oco: Option<OrderListOco>,
    /// Public order ID (`ord_`) of the working order, assigned at admission.
    pub working_order_id: String,
    /// Public order ID (`ord_`) of the pending limit order, assigned only
    /// once it is submitted.
    pub pending_order_id: Option<String>,
    /// Public trigger ID (`trg_`) of the pending OCO's take-profit, assigned
    /// only once the OCO is submitted. Read the leg with the trigger read.
    pub take_profit_trigger_id: Option<String>,
    /// Public trigger ID (`trg_`) of the pending OCO's stop-loss, assigned
    /// with [`Self::take_profit_trigger_id`].
    pub stop_loss_trigger_id: Option<String>,
    /// Self-trade prevention mode of both members: `expire_taker`,
    /// `expire_maker`, `expire_both`, empty when unset, or
    /// `UNKNOWN(<number>)`.
    pub self_trade_prevention_mode: String,
    /// The refusal of the working member, of the activation or of the
    /// submitted pending member: the order error code without its
    /// `ERROR_CODE_` prefix, lowercase (for example `insufficient_funds`), as
    /// `Order::reject_reason` names it. `None` without a refusal.
    pub failure: Option<String>,
    /// True when a bulk cancellation ended this list.
    pub canceled_by_cancel_all: bool,
    /// When funds are checked and locked for the pending member:
    /// `on_activation`, empty when unset, or `UNKNOWN(<number>)`.
    pub funding_policy: String,
    /// Which step failed: `working_refused`, `activation_refused` or
    /// `pending_refused`, or `UNKNOWN(<number>)`. `None` without a refusal.
    pub failure_stage: Option<String>,
}

/// A page of order lists, newest creation first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderListsPage {
    pub order_lists: Vec<OrderList>,
    /// Pass it as [`ListOrderListsOpts::page_token`] for the next page.
    /// Empty when no more lists exist.
    pub next_page_token: String,
}

/// An order list's admission. Read its state with
/// [`crate::services::OrdersService::get_order_list`] and the working
/// order's execution with the order read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateOrderListResult {
    /// Public ID of the list (`ol_`).
    pub order_list_id: String,
    /// The caller's original idempotency key.
    pub client_list_id: String,
    pub symbol_id: u32,
    /// The pair's display symbol.
    pub symbol: String,
    /// Public order ID (`ord_`) of the working order.
    pub working_order_id: String,
    /// Original admission time, in nanoseconds since the Unix epoch. A
    /// recovered receipt returns the first one.
    pub accepted_ts_ns: u64,
}

/// An order list's state after a cancel, also on a repeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelOrderListResult {
    /// Public ID of the list (`ol_`).
    pub order_list_id: String,
    /// Latest committed list revision.
    pub revision: u32,
    /// Phase after processing the cancellation, labelled as
    /// [`OrderList::phase`].
    pub phase: String,
    /// True once all obligations have closed.
    pub drained: bool,
    /// Public order ID (`ord_`) of the working order.
    pub working_order_id: String,
    pub symbol_id: u32,
    /// The pair's display symbol from the loaded catalogs, empty without
    /// them.
    pub symbol: String,
    /// Last update time, in nanoseconds since the Unix epoch.
    pub updated_ts_ns: u64,
    /// The caller's original idempotency key.
    pub client_list_id: String,
    /// What the cancel would do, when it was sent as a dry run; `None`
    /// otherwise. A dry run changes nothing, and the fields but
    /// `order_list_id` are then empty.
    pub dry_run_result: Option<crate::models::DryRunResult>,
}
