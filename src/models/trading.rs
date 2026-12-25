//! Trading read/write models (Go `models/trading.go` parity).

use crate::models::SubAccountScope;
use crate::types::{AssetAmount, Price, Quantity};
use buffa_types::google::protobuf::Timestamp;
use rust_decimal::Decimal;

/// A normalized open or historical order.
///
/// A refused batch replacement carries no order terms. When a
/// [`crate::services::OrdersService::batch_replace`] item is
/// admitted and then refused as it applies, the successor order it would
/// have created never exists, but for 90 seconds from the batch's
/// acceptance `orders.get` of that successor's ID answers it: `status`
/// `rejected` with the refusal in `reject_reason` (for example
/// `modify_apply_expired`, an admitted item not applied within 2 seconds),
/// `batch_request_id` set, `version` 1, `created_ts_ns` the batch's
/// admission, no `terminal_ts_ns`, and its own `lineage` at generation 1.
/// Its `symbol_id`, `side`, `order_type`, `tif`, `self_trade_prevention_mode`
/// and `fee_asset` are `None`. On the wire its quantities and prices are 0
/// placeholders (`"0"` in JSON, or omitted); decoded, `price` and `avg_px`
/// are `None`, as for any order whose wire value is 0, while `orig_qty`,
/// `cum_qty`, `leaves_qty`, `inherited_cum_qty`, `display_qty` and
/// `hidden_qty` are zero quantities that name no pair and carry no scale,
/// `avg_price_e18` and `cum_notional` are `"0"` and `fee_total` is `None`.
/// Take its terms from the batch you sent. After the 90 seconds it is not found. Open
/// orders, order history and the order streams always carry the terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    pub order_id: String,
    /// The order's pair. `None` only for a refused batch replacement read
    /// through `orders.get` (see [`Order`]).
    pub symbol_id: Option<u32>,
    pub client_order_id: String,
    /// `buy`, `sell`, or `UNKNOWN(<number>)` for a side this SDK does not
    /// know. `side`, `order_type`, `tif`, `self_trade_prevention_mode` and
    /// `fee_asset` are `None` when the server does not report them, as for a
    /// refused batch replacement read through `orders.get` (see [`Order`]).
    pub side: Option<String>,
    pub status: String,
    /// `limit`, `market`, or `UNKNOWN(<number>)`; `None` when not reported.
    pub order_type: Option<String>,
    /// `gtc`, `ioc`, `fok`, `gtd`, or `UNKNOWN(<number>)`; `None` when not
    /// reported.
    pub tif: Option<String>,
    /// Current accepted total quantity. A successful modify updates this to
    /// the amended total; retain the first submitted quantity separately if
    /// needed. `cum_qty` and `avg_px` are cumulative execution values across
    /// the lineage through the returned generation, not values limited to one
    /// physical order. `leaves_qty` is remaining working quantity.
    ///
    /// Above zero on a working order. Zero on a base-quantity order canceled
    /// with `cancel_reason` `stp_decrement` or `qty_at_or_below_filled`
    /// before any fill: the server sets the total to the filled quantity.
    /// Zero, too, on a refused batch replacement (see [`Order`]). A decoded
    /// order always has `orig_qty`, `cum_qty`, `leaves_qty`, `display_qty`,
    /// `hidden_qty` and `inherited_cum_qty`; a negative wire value fails the
    /// read with [`crate::Error::ResponseContract`].
    pub orig_qty: Option<Quantity>,
    pub cum_qty: Option<Quantity>,
    pub leaves_qty: Option<Quantity>,
    /// Iceberg display quantity the order was placed with, at the pair's base
    /// quantity scale: the most of the order the order book shows at once.
    /// Zero for a plain order. A replace keeps it while the new quantity is
    /// above it; a replace to the display or below it is a plain order, zero
    /// here.
    pub display_qty: Option<Quantity>,
    /// Part of `leaves_qty` an iceberg order keeps hidden from the order
    /// book, at the pair's base quantity scale: the book shows `leaves_qty`
    /// minus this. Zero for a plain order and once the order has ended.
    pub hidden_qty: Option<Quantity>,
    /// Filled base quantity this replacement inherited from its predecessors
    /// when it was accepted; zero for an original order. `cum_qty` minus
    /// this is what this generation executed itself.
    pub inherited_cum_qty: Option<Quantity>,
    /// Base quantity self-trade prevention in `decrement` mode has removed
    /// from this order, in total, at the pair's base quantity scale, as
    /// `cum_qty` is. A zero quantity when nothing was removed. A replacement
    /// starts again at 0 under its new order ID; an amend keeps it. It
    /// includes the final reduction of an order a reduction ended
    /// (`cancel_reason` `stp_decrement`). `None` means unknown, never 0: the
    /// server leaves it out on order history recorded before it reported the
    /// total, and never fills it in later. The trading WebSocket reports the
    /// same total as [`crate::tradews::OrderUpdate::stp_reduced_qty`]; compare
    /// the two with [`Quantity::as_scaled`], since a read carries the pair's
    /// scale only once the catalogs are loaded. A negative wire value fails
    /// the read with [`crate::Error::ResponseContract`].
    pub stp_reduced_quantity: Option<Quantity>,
    /// For a LIMIT order, its limit price. For a MARKET order, its protection
    /// price: the worst price it may fill at, whatever placed it (a direct
    /// market order, or the market order of a stop-loss, take-profit, attached
    /// risk leg, TWAP or trailing stop). A BUY fills at or below it and a SELL
    /// at or above it. It is the order's reference price moved by its maximum
    /// slippage (`market_max_slippage_bps` or `market_max_slippage`), or
    /// by the pair's default market slippage for its side
    /// (`defaultMarketSlippageBpsBuy` or `defaultMarketSlippageBpsSell` of
    /// the pair in the spot config, which every pair carries), then put on the
    /// pair's tick grid toward the reference (a BUY's rounded down, a SELL's
    /// up), so it never allows more than the slippage and can be up to one
    /// tick tighter; a triggered market order takes the price that fired it
    /// as its reference. `None` when the server sent no price. Tell a market order
    /// from a limit order by `order_type`, never by its price.
    pub price: Option<Price>,
    /// Average execution price in 1e9 price ticks, rounded down. Prefer
    /// [`Order::avg_price`], which is exact.
    pub avg_px: Option<Price>,
    /// Exact average execution price across the lineage through this
    /// generation, in quote units scaled by 1e18 (integer string): the exact
    /// executed quote amount divided by `cum_qty`, rounded half to even at
    /// the 18th decimal. `"0"` while the order has no fills. Read it as a
    /// decimal with [`Order::avg_price`].
    pub avg_price_e18: String,
    /// Exact quote amount of the fills across the lineage through this
    /// generation, before fees (integer string), in quote units scaled by
    /// 10^(9 + the pair's `base_quantity_scale`). `"0"` while the order has
    /// no fills. Read it as a decimal with [`Order::cum_quote`].
    ///
    /// Each fill settles its quote rounded down to 18 decimal places, so this
    /// is exactly the quote the fills settled when the pair's
    /// `base_quantity_scale` is at most 9. Above that it can exceed the
    /// settled quote by less than 1e-18 per fill.
    pub cum_notional: String,
    /// Total fee of the fills recorded so far, net of rebates, in
    /// `fee_asset`. Order history reads and single-order reads with execution
    /// history (the default) carry it; open-order reads, single-order reads
    /// without execution history and private stream updates leave it `None`,
    /// an ended order's update included. A fill's fee is recorded once the
    /// fill settles, which can be seconds after the order ended: the total is
    /// the order's whole fee once its quantity equals `cum_qty`. It is not
    /// covered by `version`: two reads at one version can show different
    /// totals.
    pub fee_total: Option<OrderFeeTotal>,
    pub created_ts_ns: String,
    /// When the order became terminal, in Unix nanoseconds (UTC) as a decimal
    /// string. Empty while the order is open.
    pub terminal_ts_ns: String,
    /// The order's change counter, the same one its events carry on the
    /// private and trading WebSockets: 0 while it is `PENDING`, 1 from its
    /// first book state, and higher on every later change of its state (an
    /// amend in place, a fill, a change of its attached risk, a cancel or a
    /// replace). A replace that gives the order a new ID starts that order's
    /// own counter. A read can lag behind events already applied: keep one
    /// high-water mark per order ID across reads and both streams, and do
    /// not let a read with a lower version undo a newer state. A read at the
    /// version already applied can still carry a newer `fee_total`.
    pub version: u32,
    pub post_only: bool,
    /// Asset selected to pay fees: `quote`, `base`, or an
    /// `UNKNOWN(<number>)` forward-compatible enum value; `None` when the
    /// server does not report it, as for a refused batch replacement (see
    /// [`Order`]).
    pub fee_asset: Option<String>,
    /// The order's self-trade prevention mode: `expire_taker`,
    /// `expire_maker`, `expire_both` or `decrement`, `None` when the read
    /// does not carry it, as for a refused batch replacement (see
    /// [`Order`]), or `UNKNOWN(<number>)` for a mode this SDK does not
    /// know. Its attached take-profit, stop-loss and trailing-stop exits use
    /// the same mode. A `decrement` order that self-trade prevention reduced
    /// reads its lowered quantity; one it reduced to nothing ends `canceled`
    /// with `cancel_reason` `stp_decrement`.
    pub self_trade_prevention_mode: Option<String>,
    /// Hard all-in quote debit submitted with quote-budget sizing, when used.
    pub submitted_max_quote_debit_scaled: Option<i64>,
    /// Quote proceeds target a SELL was sized by
    /// ([`CreateOrderParams::quote_proceeds_scaled`]), at the pair's quote
    /// quantity scale; `None` for an order sized otherwise. On such a SELL,
    /// `cum_notional` ([`Order::cum_quote`]) is the proceeds it received before
    /// fees, never above the target.
    pub submitted_quote_proceeds_scaled: Option<i64>,
    /// Attached risk policy when requested via `include_attached_risk`.
    pub attached_risk: Option<AttachedRisk>,
    pub lineage: Option<OrderLineage>,
    /// How the order was created; `None` when the read does not say.
    pub origin: Option<OrderOrigin>,
    /// The order list that placed the order and its role in it; `None` for an
    /// order no list placed. Order history keeps it once the order ends.
    pub order_list: Option<OrderListMembership>,
    /// Reference price a MARKET order's slippage protection was measured
    /// from; `None` when none was supplied.
    pub market_client_ref_price: Option<Price>,
    /// A MARKET order's maximum slippage as an absolute price distance, as
    /// given (it need not be on the pair's tick); `None` when it has no cap of
    /// that form.
    pub market_max_slippage: Option<Price>,
    /// A MARKET order's maximum slippage in basis points; 0 when it has no cap
    /// of that form.
    pub market_max_slippage_bps: i32,
    /// RFC3339 UTC expiry for GTD orders. `None` for every other TIF.
    pub expire_at: Option<String>,
    /// Public ID of the batch replace that admitted the order, as
    /// [`BatchReplaceOrdersResult::batch_request_id`]; empty for every other
    /// origin. It is kept after the order ends, filled or canceled, also for
    /// a batch-replaced order a trigger placed, and a later batch that
    /// replaces this order does not change it. An opaque ID: compare it only
    /// with other `batch_request_id` values of the same account. Orders that
    /// ended before the server retained it may read empty.
    pub batch_request_id: String,
    /// Why a `rejected` order was refused: the order error code the Orders
    /// API returns for the same refusal, as a short lowercase label without
    /// its `ERROR_CODE_` prefix (for example `post_only_cross` where
    /// [`crate::Error::Api`]'s `code` reads `ERROR_CODE_POST_ONLY_CROSS`), or
    /// `UNKNOWN_ERROR_CODE(<number>)` for a code this SDK does not know.
    /// `None` for every other status.
    pub reject_reason: Option<String>,
    /// Why a `canceled` order ended: an `orders.v1.CancelReason` as a short
    /// lowercase label without its `CANCEL_REASON_` prefix (for example
    /// `user_request`, `replaced`, `gtd_expired`, `stp_decrement` for an
    /// order `decrement` self-trade prevention reduced to nothing,
    /// `price_band` for the remainder of a market order the pair's price band
    /// stopped, or `cancel_on_disconnect`), or `UNKNOWN(<number>)` for a
    /// reason this SDK does not know. `None` for every other status.
    pub cancel_reason: Option<String>,
}

/// Total fee of an order's fills, net of rebates, in the order's fee asset.
///
/// A fill's fee is recorded shortly after the fill executes, so the total
/// can trail the order's fills: it covers them all once `qty` equals the
/// order's `cum_qty`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderFeeTotal {
    /// Net fee magnitude in fixed 18-decimal units of the order's fee asset
    /// (integer string): the fees of the covered fills less their rebates.
    pub amount_e18: String,
    /// True when rebates exceed fees, so the amount was credited.
    pub is_rebate: bool,
    /// Executed base quantity of the fills the total covers, scaled as the
    /// order's `cum_qty`.
    pub qty: Option<Quantity>,
}

impl OrderFeeTotal {
    /// The net fee as an exact decimal in units of the order's fee asset.
    /// `None` only when the amount needs more digits than a [`Decimal`] holds.
    pub fn amount(&self) -> Option<Decimal> {
        scaled_decimal(&self.amount_e18, 18)
    }
}

/// `value / 10^scale` for an unsigned integer string, exactly; `None` when it
/// does not fit a [`Decimal`].
fn scaled_decimal(value: &str, scale: u32) -> Option<Decimal> {
    exact_decimal(value.parse::<i128>().ok()?, scale)
}

/// `value / 10^scale` as a [`Decimal`] with every digit, trailing zeros
/// dropped; `None` when it needs more digits than a `Decimal` holds. Never
/// rounded.
fn exact_decimal(value: i128, scale: u32) -> Option<Decimal> {
    let (value, scale) = trim_scale(value, scale);
    Decimal::try_from_i128_with_scale(value, scale).ok()
}

/// `value / 10^scale` at the smallest scale that keeps every digit, so that
/// rescaling to a common scale overflows only when the digits need it.
fn trim_scale(mut value: i128, mut scale: u32) -> (i128, u32) {
    while scale > 0 && value % 10 == 0 {
        value /= 10;
        scale -= 1;
    }
    (value, scale)
}

/// `value`, scaled by `10^from`, rescaled to `10^to` (`to >= from`).
fn rescale(value: i128, from: u32, to: u32) -> Option<i128> {
    value.checked_mul(10_i128.checked_pow(to.checked_sub(from)?)?)
}

impl Order {
    /// Exact average execution price in quote units per base unit, from
    /// `avg_price_e18`; zero while the order has no fills. `None` only when
    /// the value needs more digits than a [`Decimal`] holds; never rounded.
    pub fn avg_price(&self) -> Option<Decimal> {
        scaled_decimal(&self.avg_price_e18, 18)
    }

    /// Exact quote amount of the fills, before fees, in quote units: the
    /// REST `cumQuote`. `base_quantity_scale` is the pair's (from
    /// `GetSpotConfig`); zero while the order has no fills. `None` only when
    /// the value needs more digits than a [`Decimal`] holds; never rounded.
    ///
    /// It equals the quote the fills settled when `base_quantity_scale` is
    /// at most 9; above that it can exceed it by less than 1e-18 per fill
    /// (see [`Order::cum_notional`](Self::cum_notional)).
    pub fn cum_quote(&self, base_quantity_scale: u32) -> Option<Decimal> {
        scaled_decimal(&self.cum_notional, 9 + base_quantity_scale)
    }

    /// Quote the fills used, in quote units: [`Self::cum_quote`] plus the
    /// fee total when the fee is paid in quote (less it when `is_rebate`), or
    /// `cum_quote` alone when the fee is taken from the base received.
    ///
    /// `None` until the fee total covers every fill (`fee_total.qty` equals
    /// `cum_qty`), when the read carries no fee total, and for a fee asset
    /// this SDK does not know.
    ///
    /// Reconciling against the balance: this is exactly the settled quote
    /// debit when the pair's `base_quantity_scale` is at most 9. Above that it
    /// can exceed the settled debit by less than 1e-18 per fill, and
    /// [`Self::quote_unspent`] can fall short of the actual remainder by as much.
    pub fn quote_used(&self, base_quantity_scale: u32) -> Option<Decimal> {
        let (used, scale) = self.quote_used_scaled(base_quantity_scale)?;
        exact_decimal(used, scale)
    }

    /// [`Self::quote_used`] as an integer and its decimal scale, computed
    /// exactly: the notional and the fee at their common scale.
    fn quote_used_scaled(&self, base_quantity_scale: u32) -> Option<(i128, u32)> {
        const FEE_SCALE: u32 = 18;
        let fee = self.fee_total.as_ref()?;
        let covered = fee.qty.as_ref().map(Quantity::as_scaled);
        if covered != Some(self.cum_qty.as_ref().map_or(0, Quantity::as_scaled)) {
            return None;
        }
        let (notional, notional_scale) = trim_scale(
            self.cum_notional.parse().ok()?,
            9_u32.checked_add(base_quantity_scale)?,
        );
        let (amount, fee_scale) = trim_scale(fee.amount_e18.parse().ok()?, FEE_SCALE);
        let scale = notional_scale.max(fee_scale);
        let notional = rescale(notional, notional_scale, scale)?;
        let amount = rescale(amount, fee_scale, scale)?;
        let used = match self.fee_asset.as_deref() {
            Some("base") => notional,
            Some("quote") if fee.is_rebate => notional.checked_sub(amount)?,
            Some("quote") => notional.checked_add(amount)?,
            _ => return None,
        };
        Some((used, scale))
    }

    /// What a buy sized by a quote amount did not use, in quote units:
    /// `submitted_max_quote_debit_scaled` (at the pair's
    /// `quote_quantity_scale`) less [`Self::quote_used`]. `None` for an order
    /// not sized by a quote amount and whenever `quote_used` is `None`.
    ///
    /// Like `quote_used` and `cum_quote`, the result is exact: `None` when it
    /// needs more digits than a [`Decimal`] holds, never a rounded value.
    pub fn quote_unspent(
        &self,
        base_quantity_scale: u32,
        quote_quantity_scale: u32,
    ) -> Option<Decimal> {
        let (submitted, submitted_scale) = trim_scale(
            i128::from(self.submitted_max_quote_debit_scaled?),
            quote_quantity_scale,
        );
        let (used, used_scale) = self.quote_used_scaled(base_quantity_scale)?;
        let scale = used_scale.max(submitted_scale);
        let unspent = rescale(submitted, submitted_scale, scale)?
            .checked_sub(rescale(used, used_scale, scale)?)?;
        exact_decimal(unspent, scale)
    }
}

/// How an order was created.
///
/// `scope` is `direct`, `attached_risk`, `standalone_trigger`, `system` or
/// `swap` (`UNKNOWN(<number>)` for a scope newer than this SDK: treat it as an
/// order the user did not place by hand). `trigger_type` names the trigger
/// strategy that placed the order (`stop_loss`, `take_profit`,
/// `trailing_stop`, `twap`, `ladder` or `pov`) and is empty for a direct
/// order. `trigger_id` is that trigger, `parent_order_id` the parent order of
/// an attached-risk child, and `child_seq` the child's sequence number in a
/// multi-child strategy such as a TWAP or POV; each is empty or 0 when it
/// does not apply.
///
/// `swap_id` is the user's Swap the order was placed for, set exactly when
/// `scope` is `swap`: every leg of a routed Swap and every scheduled slice of
/// a TWAP Swap, from the order's first, pending version. It is the Swap's
/// public ID as REST writes it, `swp_` and the base58 ID; the Swap API
/// (`swap.v1.SwapService.GetSwap`) takes its number. Such an order has no
/// trigger type, trigger, parent order or child sequence. Orders placed
/// before devnet 0.94.3 keep their earlier origin; the scope is never derived
/// from the client order ID.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OrderOrigin {
    pub scope: String,
    pub trigger_type: String,
    pub trigger_id: String,
    pub parent_order_id: String,
    pub child_seq: u32,
    pub swap_id: String,
}

/// The order list that placed an order. `order_list_id` is the list's public
/// ID, as [`crate::services::OrdersService::get_order_list`] takes it.
/// `role` is `working` for the list's working limit or `pending` for its second
/// limit, placed once the working one settles, and `UNKNOWN(<number>)` for a
/// role newer than this SDK.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OrderListMembership {
    pub order_list_id: String,
    pub role: String,
}

/// Stable replacement-chain identity. `id` is the first generation's public
/// order ID. `generation` is one-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderLineage {
    pub id: String,
    pub generation: u32,
}

/// Settlement leg linked to a match. Identify a match by `(symbol_id, match_id)`.
/// `tx_id` is the ledger `transfer_id`: join a leg to `balances.list_transfers`
/// and the transfer stream on `OrderTransfer::tx_id` =
/// `LedgerTransfer::transfer_id`. A leg is identified by
/// `(tx_id, account_code, is_debit)`: deduplicate legs that several pages
/// repeat by that key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderTransfer {
    pub match_id: String,
    pub symbol_id: u32,
    pub asset_id: u32,
    pub amount_e18: String,
    pub is_debit: bool,
    pub transfer_code: i32,
    pub account_code: i32,
    pub ts_ns: String,
    pub tx_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrdersList {
    pub orders: Vec<Order>,
    pub next_page_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderMutationResult {
    pub status: String,
    pub order_id: String,
    pub client_order_id: String,
    /// When the create's admission completed, in nanoseconds since the Unix
    /// epoch: the contract's `accepted_at_ts_ns`, or `accepted_at` when only
    /// that is sent; 0 when neither is, and for a cancel.
    pub accepted_ts_ns: u64,
    /// Gross base quantity resolved by the admission service.
    pub resolved_base_qty: Option<Quantity>,
    /// Hard all-in quote debit submitted with quote-budget sizing, when used.
    pub submitted_max_quote_debit_scaled: Option<i64>,
    /// Quote proceeds target submitted with quote-proceeds sizing, at the
    /// pair's quote quantity scale, when used.
    pub submitted_quote_proceeds_scaled: Option<i64>,
    /// Public ID of the attached take-profit trigger, when the order has one.
    pub take_profit_trigger_id: Option<String>,
    /// Public ID of the attached stop-loss trigger, when the order has one.
    pub stop_loss_trigger_id: Option<String>,
    /// Public ID of the attached trailing-stop trigger, when the order has one.
    pub trailing_stop_trigger_id: Option<String>,
    /// What the request would do, when it was sent with `dry_run`; `None`
    /// otherwise. A dry run changes nothing: its other outcome fields are
    /// then empty, and `status` reads `dry_run` where the call reports one.
    pub dry_run_result: Option<DryRunResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetOrderResult {
    pub order: Option<Order>,
    pub trades: Vec<UserTrade>,
    pub transfers: Vec<OrderTransfer>,
    pub next_page_token: String,
    /// True when the order's trades across every page add up to its filled
    /// quantity. False while a recent execution is still being recorded:
    /// `trades` then lists the executions recorded so far, and a later read
    /// returns the rest. Always false when execution history is not included.
    pub executions_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserTrade {
    pub symbol_id: u32,
    pub match_id: String,
    pub order_id: String,
    pub side: String,
    /// How the order took part: `maker` (it rested), `taker` (it took
    /// resting liquidity), `auction` (both orders rested in a call auction,
    /// and each pays its maker rate with no rebate), `""` when unset, or
    /// `UNKNOWN(<number>)`.
    pub liquidity: String,
    pub price: Option<Price>,
    pub qty: Option<Quantity>,
    /// Exact fee magnitude in fixed 18-decimal units of `fee_asset`.
    pub fee_amount_e18: String,
    /// Asset used to pay/credit the fee: `quote`, `base`, or an
    /// `UNKNOWN(<number>)` forward-compatible enum value.
    pub fee_asset: String,
    /// Exact referral share magnitude in fixed 18-decimal units of `fee_asset`.
    pub referral_share_amount_e18: String,
    pub ts_ns: String,
    /// True when `fee_amount_e18` is a rebate credit instead of a fee debit.
    /// Proto3 omits false, so sparse wire encoding only sets this for rebates.
    pub fee_is_rebate: bool,
    pub lineage: Option<OrderLineage>,
    /// Public account ID of the main account of the integrator the order was
    /// placed for; `None` when the order names no integrator.
    pub integrator_id: Option<String>,
    /// Exact integrator fee magnitude in fixed 18-decimal units of
    /// `fee_asset`, charged on top of `fee_amount_e18` and never part of it;
    /// `"0"` when the order names no integrator.
    pub integrator_fee_amount_e18: String,
}

impl UserTrade {
    /// The fill's trading fee in units of `fee_asset`, as an exact decimal
    /// string: every bit and all 18 decimals of `fee_amount_e18`, positive
    /// for a charge and negative for a rebate (`fee_is_rebate`), `"0"` when
    /// the fill paid no fee and earned no rebate. The integrator fee is never
    /// part of it: see [`UserTrade::integrator_fee`]. `None` when
    /// `fee_amount_e18` is not an unsigned decimal integer, as on a
    /// `UserTrade` not read from the API. A read fill is a recorded fill, so
    /// its fee is a value, zero included.
    pub fn signed_fee(&self) -> Option<String> {
        let magnitude = crate::codecs::scalars::format_ledger_u128(
            &self.fee_amount_e18,
            crate::codecs::scalars::LEDGER_SCALE,
        )
        .ok()?;
        Some(if self.fee_is_rebate && magnitude != "0" {
            format!("-{magnitude}")
        } else {
            magnitude
        })
    }

    /// The fill's integrator fee in units of `fee_asset`, as an exact decimal
    /// string, never negative: `integrator_fee_amount_e18`, charged on top of
    /// [`UserTrade::signed_fee`], `"0"` when the order names no integrator.
    /// `None` when `integrator_fee_amount_e18` is not an unsigned decimal
    /// integer.
    pub fn integrator_fee(&self) -> Option<String> {
        crate::codecs::scalars::format_ledger_u128(
            &self.integrator_fee_amount_e18,
            crate::codecs::scalars::LEDGER_SCALE,
        )
        .ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserTradesList {
    pub trades: Vec<UserTrade>,
    pub transfers: Vec<OrderTransfer>,
    pub next_page_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModifyOrderResult {
    pub action_taken: String,
    pub old_order_id: String,
    pub final_order_id: String,
    /// A rejected modification's refusal as every order path names it: the
    /// full `orders.v1.ErrorCode` name (`ERROR_CODE_MIN_QTY`); a name this SDK
    /// does not know is kept as sent. Empty when it was applied.
    pub code: String,
    /// Public ID of the attached take-profit trigger, when the final order has one.
    pub take_profit_trigger_id: Option<String>,
    /// Public ID of the attached stop-loss trigger, when the final order has one.
    pub stop_loss_trigger_id: Option<String>,
    /// Public ID of the attached trailing-stop trigger, when the final order has one.
    pub trailing_stop_trigger_id: Option<String>,
    /// When the server answered the modify, in nanoseconds since the Unix
    /// epoch: the contract's `ts_ns`, or `ts` when only that is sent; 0 when
    /// neither is.
    pub ts_ns: u64,
    /// What the request would do, when it was sent with `dry_run`; `None`
    /// otherwise. A dry run changes nothing: its other outcome fields are
    /// then empty, and `status` reads `dry_run` where the call reports one.
    pub dry_run_result: Option<DryRunResult>,
}

/// Where a modification read back by its request ID stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ModifyOrderResultPhase {
    /// Accepted with no final answer yet; read again shortly.
    InFlight,
    /// The final answer is in [`ModifyOrderResultStatus::result`].
    Answered,
    /// A phase this SDK does not know, kept as its number.
    Unknown(i32),
}

impl ModifyOrderResultPhase {
    /// `in_flight`, `answered`, or `unknown`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InFlight => "in_flight",
            Self::Answered => "answered",
            Self::Unknown(_) => "unknown",
        }
    }
}

/// A modification read back by its request ID
/// ([`crate::services::OrdersService::get_modify_result`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModifyOrderResultStatus {
    /// The request ID read, as the server echoes it.
    pub request_id: String,
    pub phase: ModifyOrderResultPhase,
    /// The final answer once the phase is [`ModifyOrderResultPhase::Answered`];
    /// `None` while it is in flight. An applied modification has
    /// `action_taken`, `old_order_id`, `final_order_id` and any attached
    /// trigger IDs; a rejected one has an empty `action_taken`, empty order
    /// IDs and its `code`, such as `MIN_QTY`.
    pub result: Option<ModifyOrderResult>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelAllOrdersResult {
    pub status: String,
    pub matched_orders: u32,
    pub submitted_cancels: u32,
    pub failed_cancels: u32,
    /// Orders whose cancellation was requested, oldest first, at most 200.
    /// Empty for a dry run. Each order's final state arrives on the order
    /// stream and the order reads.
    pub cancelled_orders: Vec<CancelledOrder>,
    /// Number of orders whose cancellation was requested, including those not
    /// listed in `cancelled_orders`. Zero for a dry run.
    pub total_cancelled: u32,
    /// True when more orders were canceled than `cancelled_orders` lists.
    pub truncated: bool,
    /// The number of matching order lists whose working order already filled
    /// and, with [`CancelAllOpts::include_triggers`], also of matching
    /// triggers and of lists still waiting on their working order, as they
    /// were when the request was accepted. Each is stopped unless it was a dry
    /// run. A list whose working order this request cancels shows as that
    /// order in `cancelled_orders`.
    pub matched_triggers: u32,
    /// Whether `cancelled_orders` is available: `included` on the first
    /// response, `not_retained_read_open_orders` when a retry with the same
    /// `request_id` returns the original counts without the listing, empty
    /// when not provided, or `UNKNOWN(<number>)`. An empty listing on a retry
    /// does not mean nothing was canceled: read open orders for current state.
    pub listing_status: String,
    /// When the server answered, in nanoseconds since the Unix epoch: the
    /// contract's `ts_ns`, or `ts` when only that is sent; 0 when neither is.
    /// A retry with the same `request_id` returns the original cancel-all's
    /// time.
    pub ts_ns: u64,
}

/// One order whose cancellation a cancel-all requested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelledOrder {
    pub order_id: String,
    /// Empty when the order has no client order ID.
    pub client_order_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCreateResultItem {
    pub status: String,
    pub order_id: String,
    pub client_order_id: String,
    /// A rejected item's refusal as [`crate::Error::Api`]'s `code` and every
    /// other order path name it (`ERROR_CODE_MIN_QTY`), or
    /// `UNKNOWN_ERROR_CODE(<n>)` for a number this SDK does not know.
    pub code: String,
    pub rate_limit: Option<super::RateLimitDetail>,
    /// Public ID of the order that already holds this client order ID, when
    /// the item is rejected with `ERROR_CODE_CONFLICT_DUPLICATE_CLIENT_ORDER_ID`
    /// and the server knows the holder. Absent for a duplicate within the
    /// same batch.
    pub existing_order_id: Option<String>,
    /// Gross base quantity the server resolved for an accepted item, at the
    /// pair's base quantity scale, as [`OrderMutationResult::resolved_base_qty`]
    /// for a single create; `None` for a rejected item.
    pub resolved_base_qty: Option<Quantity>,
    /// Hard all-in quote debit an accepted item was sized by, at the pair's
    /// quote quantity scale; `None` when it was sized otherwise or rejected.
    pub submitted_max_quote_debit_scaled: Option<i64>,
    /// Quote proceeds target an accepted item was sized by, at the pair's
    /// quote quantity scale; `None` when it was sized otherwise or rejected.
    pub submitted_quote_proceeds_scaled: Option<i64>,
    /// Public ID of the attached take-profit trigger, when an accepted order has one.
    pub take_profit_trigger_id: Option<String>,
    /// Public ID of the attached stop-loss trigger, when an accepted order has one.
    pub stop_loss_trigger_id: Option<String>,
    /// Public ID of the attached trailing-stop trigger, when an accepted order has one.
    pub trailing_stop_trigger_id: Option<String>,
    /// Field violations a rejection names, in the order the server sent them,
    /// under the item's index in the request (for example
    /// `items[1].limit_gtc.price_ticks`; REST: `items[1].limitGtc.price`):
    /// the index is this result's position in `results`. Empty for an
    /// accepted item or a rejection that names no field.
    pub violations: Vec<OrderFieldViolation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCreateOrdersResult {
    /// One result per requested order, in request order.
    pub results: Vec<BatchCreateResultItem>,
    pub accepted_count: u32,
    pub rejected_count: u32,
    /// When the server answered the batch, in nanoseconds since the Unix
    /// epoch: the contract's `ts_ns`, or `ts` when only that is sent; 0 when
    /// neither is.
    pub ts_ns: u64,
}

/// Identifies an order by exactly one of exchange order id or client order id.
///
/// Matches TypeScript/Go oneOf semantics for get/cancel/modify and batch items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrderKey {
    OrderId(String),
    ClientOrderId(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCancelItem {
    pub key: OrderKey,
    pub symbol_id: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCancelResultItem {
    pub status: String,
    /// The order the item resolved to, empty when the server resolved none
    /// (an `ERROR_CODE_ORDER_UNKNOWN` rejection by client order ID).
    pub order_id: String,
    pub client_order_id: String,
    /// A rejected item's refusal as [`crate::Error::Api`]'s `code` and every
    /// other order path name it (`ERROR_CODE_ORDER_UNKNOWN`), or
    /// `UNKNOWN_ERROR_CODE(<n>)` for a number this SDK does not know. Empty
    /// for an accepted item.
    pub code: String,
    pub rate_limit: Option<super::RateLimitDetail>,
    /// Field violations a rejection names, in the order the server sent them;
    /// empty for an accepted item or a rejection that names no field.
    pub violations: Vec<OrderFieldViolation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCancelOrdersResult {
    pub results: Vec<BatchCancelResultItem>,
    pub accepted_count: u32,
    pub rejected_count: u32,
    /// When the server answered the batch cancel, in nanoseconds since the
    /// Unix epoch: the contract's `ts_ns`, or `ts` when only that is sent; 0
    /// when neither is.
    pub ts_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReplaceItem {
    pub key: OrderKey,
    pub new_price: Option<Price>,
    pub new_qty: Option<Quantity>,
    /// Replacement attached risk. A trailing stop's `limit_price` is sent as
    /// given: the request does not carry the order's side, so the server
    /// applies the side rule (a maximum only when the order sells) and
    /// answers `ERROR_CODE_BAD_PRICE` with no violation when it is broken.
    /// `None` leaves the order's legs unchanged; an empty `AttachedRisk` is
    /// refused.
    pub new_attached_risk: Option<AttachedRisk>,
    /// Remove the order's attached take-profit, stop-loss and trailing stop,
    /// alone or with a new price or quantity: sends an empty risk policy.
    /// Refused with [`crate::Error::Validation`] with `new_attached_risk`.
    pub clear_attached_risk: bool,
    pub new_client_order_id: Option<String>,
}

/// Typed single-order modify params.
#[derive(Debug, Clone)]
pub struct ModifyOrderParams {
    pub symbol: String,
    pub key: OrderKey,
    pub subaccount_id: SubAccountScope,
    /// Optional mutation request id (API-required on the wire).
    ///
    /// When omitted or blank, the SDK generates a unique id (TypeScript/Go/Python parity).
    /// Set a stable non-empty value when you may retry the same logical modification after an
    /// ambiguous failure, and reuse that same value on retry. A blind retry that omits
    /// `request_id` mints a *new* id and is not an idempotent replay.
    pub request_id: Option<String>,
    pub new_price: Option<Price>,
    pub new_qty: Option<Quantity>,
    /// Replacement attached risk. A trailing stop's `limit_price` is sent as
    /// given: the request does not carry the order's side, so the server
    /// applies the side rule (a maximum only when the order sells) and
    /// answers `ERROR_CODE_BAD_PRICE` with no violation when it is broken.
    /// `None` leaves the order's legs unchanged; an empty `AttachedRisk` is
    /// refused.
    pub new_attached_risk: Option<AttachedRisk>,
    /// Remove the order's attached take-profit, stop-loss and trailing stop,
    /// alone or with a new price or quantity: sends an empty risk policy.
    /// Refused with [`crate::Error::Validation`] with `new_attached_risk`.
    pub clear_attached_risk: bool,
    pub behavior: Option<String>,
    pub new_client_order_id: Option<String>,
}

/// Price an attached-risk leg watches. `None` on a leg watches the last
/// trade price. `IndexPrice` watches the market's index price; the server
/// rejects it on a market without one. `MarkPrice` is not supported on spot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerPriceSourceKind {
    LastPrice,
    IndexPrice,
    MarkPrice,
}

/// Take-profit or stop-loss leg (trigger + optional LIMIT child).
///
/// Fields may be added in minor releases, so code outside this crate builds it
/// with a constructor and sets fields afterwards instead of a struct literal.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskLeg {
    /// Trigger price when policy data was requested and supplied. State-only
    /// order reads leave this absent rather than fabricating a zero price.
    pub trigger_price: Option<Price>,
    /// Price the leg watches; `None` watches the last trade price.
    pub trigger_price_source: Option<TriggerPriceSourceKind>,
    pub order_type: Option<CreateOrderType>,
    pub limit_price: Option<Price>,
    /// Runtime linkage/state returned when attached-risk state is requested.
    /// This field is ignored when the leg is used in an order write.
    pub state: Option<AttachedRiskLegState>,
}

/// Trailing-stop distance (exactly one of ticks or bps).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrailingDistance {
    /// A price delta in 1e-9 quote-unit ticks, the scale of every price tick,
    /// sent as given. It is not a count of the pair's tick size: on BTC-USDT,
    /// 50 USDT is `50_000_000_000` and 0.5 USDT is `500_000_000`
    /// (`Price::from_decimal_str("0.5", None)?.as_ticks()`).
    Ticks(i64),
    /// Basis points of the price (1 bp = 0.01%), from 1 to 10000.
    Bps(i32),
}

/// Optional max slippage for a trailing stop's child.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaxSlippage {
    /// An absolute price distance in 1e-9 quote units (proto field is
    /// int64), not a count of the pair's tick size: 1.5 USDT is
    /// 1_500_000_000. It need not be a multiple of the pair's tick.
    Ticks(i64),
    Bps(i32),
}

/// Trailing-stop attached-risk leg.
///
/// Distance and optional max slippage must be positive. When a trailing stop
/// with a [`limit_price`](Self::limit_price) fires, its child is a limit IOC
/// order at that price (lower when [`max_slippage`](Self::max_slippage) caps it
/// below): it fills what it can at or below the limit and the rest is
/// canceled, not left resting. Without one the child is a market order.
/// Supplying [`order_type`](Self::order_type) is rejected.
///
/// Fields may be added in minor releases, so code outside this crate builds it
/// with a constructor and sets fields afterwards instead of a struct literal.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrailingStop {
    /// Trailing distance when policy data was requested and supplied.
    /// State-only order reads leave this absent.
    pub distance: Option<TrailingDistance>,
    pub activation_price: Option<Price>,
    /// Maximum price of a trailing stop that buys back, the most its exit pays
    /// per unit. Required when the parent order sells, so the trailing stop
    /// buys, and must be at least `activation_price` when that is set; must be
    /// `None` when the parent order buys. Order reads return it as the server
    /// sends it, and `None` when it sends none, as for a parent order that buys.
    pub limit_price: Option<Price>,
    /// Price the trailing stop watches (activation, peak or trough, and
    /// fire); `None` watches the last trade price.
    pub trigger_price_source: Option<TriggerPriceSourceKind>,
    /// Deprecated for attached trailing: any supplied value is rejected because
    /// the child follows from `limit_price` (a limit IOC at that price, or a
    /// market order without one).
    #[deprecated(
        note = "an attached trailing stop takes no order_type; supplying one is rejected"
    )]
    pub order_type: Option<CreateOrderType>,
    pub max_slippage: Option<MaxSlippage>,
    /// Runtime linkage/state returned when attached-risk state is requested.
    /// This field is ignored when the leg is used in an order write.
    pub state: Option<AttachedRiskLegState>,
}

impl RiskLeg {
    /// A leg whose child is a market IOC order once `trigger_price` is crossed.
    pub fn market(trigger_price: Price) -> Self {
        Self {
            trigger_price: Some(trigger_price),
            trigger_price_source: None,
            order_type: Some(CreateOrderType::Market),
            limit_price: None,
            state: None,
        }
    }

    /// A leg whose child is a GTC limit order at `limit_price` once
    /// `trigger_price` is crossed.
    pub fn limit(trigger_price: Price, limit_price: Price) -> Self {
        Self {
            trigger_price: Some(trigger_price),
            trigger_price_source: None,
            order_type: Some(CreateOrderType::Limit),
            limit_price: Some(limit_price),
            state: None,
        }
    }

    /// Watch `source` instead of the last trade price.
    pub fn with_trigger_price_source(mut self, source: TriggerPriceSourceKind) -> Self {
        self.trigger_price_source = Some(source);
        self
    }
}

impl TrailingStop {
    /// A trailing stop `distance` behind the peak (or trough) price.
    #[allow(deprecated)]
    pub fn new(distance: TrailingDistance) -> Self {
        Self {
            distance: Some(distance),
            activation_price: None,
            limit_price: None,
            trigger_price_source: None,
            order_type: None,
            max_slippage: None,
            state: None,
        }
    }

    /// Start trailing only once `price` is reached.
    pub fn with_activation_price(mut self, price: Price) -> Self {
        self.activation_price = Some(price);
        self
    }

    /// The most a buy-back pays per unit; required when the parent order sells.
    pub fn with_limit_price(mut self, price: Price) -> Self {
        self.limit_price = Some(price);
        self
    }

    /// Watch and trail `source` instead of the last trade price.
    pub fn with_trigger_price_source(mut self, source: TriggerPriceSourceKind) -> Self {
        self.trigger_price_source = Some(source);
        self
    }

    /// Cap the market child's slippage.
    pub fn with_max_slippage(mut self, slippage: MaxSlippage) -> Self {
        self.max_slippage = Some(slippage);
        self
    }
}

/// Runtime lifecycle and child linkage for one attached-risk leg.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedRiskLegState {
    /// Lowercase lifecycle label, or `UNKNOWN(<number>)` for a future enum.
    /// `created` while the parent order has no executable settled exposure,
    /// and `running` once settled fills move it there, even if no full
    /// quantity step remains; the leg can fire only while a full quantity
    /// step is available, and stays `running` when it fires, with its child
    /// order. An attached leg never shows `armed`.
    pub status: String,
    /// Nanoseconds since epoch as a decimal string; empty when not armed.
    pub armed_ts_ns: String,
    /// Nanoseconds since epoch as a decimal string; empty when not terminal.
    pub terminal_ts_ns: String,
    /// Public trigger ID (`trg_`) when supplied by the host.
    pub trigger_id: Option<String>,
    /// Public child order ID (`ord_`) when supplied by the host.
    pub child_order_id: Option<String>,
}

/// Typed attached risk policy for order create/modify (TP/SL/trailing).
///
/// Prefer this over raw proto/`map` escape hatches: trigger/limit prices use [`Price`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachedRisk {
    pub take_profit: Option<RiskLeg>,
    pub stop_loss: Option<RiskLeg>,
    pub trailing_stop: Option<TrailingStop>,
    /// When true, take-profit and the stop leg form an OCO pair.
    pub oco: bool,
}

/// Typed internal-transfer create params.
#[derive(Debug, Clone)]
pub struct CreateInternalTransferParams {
    pub asset_id: u32,
    pub quantity: AssetAmount,
    pub idempotency_key: String,
    pub subaccount_id: SubAccountScope,
    pub destination_account_id: Option<String>,
    pub destination_subaccount_id: Option<String>,
    pub destination_smart_account_address: Option<String>,
    /// Input quantity scale when `quantity` does not carry one. Wire
    /// `amount_e18` is always rescaled exactly to 18 decimals.
    pub quantity_scale: Option<u32>,
}

/// One transfer of a [`BatchCreateInternalTransfersParams`]: the fields of
/// [`CreateInternalTransferParams`] without the idempotency key, which the
/// batch carries for every leg.
#[derive(Debug, Clone)]
pub struct InternalTransferBatchLeg {
    /// Numeric asset ID; required (not 0).
    pub asset_id: u32,
    /// The amount, rescaled exactly to 18 decimals as for a single transfer.
    pub quantity: AssetAmount,
    /// Input quantity scale when `quantity` does not carry one.
    pub quantity_scale: Option<u32>,
    /// The source account of this leg (see [`SubAccountScope`]): legs of one
    /// batch may debit different accounts of the caller.
    pub subaccount_id: SubAccountScope,
    /// Exactly one destination, as for a single transfer.
    pub destination_account_id: Option<String>,
    pub destination_subaccount_id: Option<String>,
    pub destination_smart_account_address: Option<String>,
}

/// Typed batch internal-transfer params: 1 to 500 Trading to Trading
/// transfers that move together or not at all, under one idempotency key and
/// one MFA check.
#[derive(Debug, Clone)]
pub struct BatchCreateInternalTransfersParams {
    /// The transfers, in order: 1 to 500 legs, debiting at most 50 distinct
    /// source account and asset pairs from at most 10 distinct source
    /// accounts. A source, destination and asset combination appears at most
    /// once; legs may otherwise repeat an asset, a source or a destination.
    pub legs: Vec<InternalTransferBatchLeg>,
    /// Stable key for the whole batch, 1 to 128 characters, scoped to the
    /// caller. Persist it: a retry with the same key and the same legs in
    /// the same order returns the batch's current state. Different legs
    /// under the key are refused with `ERROR_CODE_IDEMPOTENCY_CONFLICT`. A
    /// `refused` batch is final for its key: submit again under a new key.
    pub idempotency_key: String,
}

/// Typed trading-withdraw create params.
#[derive(Debug, Clone)]
pub struct CreateTradingWithdrawParams {
    pub asset_id: u32,
    pub amount: AssetAmount,
    pub payload_signature: Vec<u8>,
    pub destination_address: String,
    /// Stable key for this logical withdrawal. Persist it and reuse it for
    /// every retry; generating a new key per attempt defeats deduplication.
    pub idempotency_key: String,
    /// Input amount scale when `amount` does not carry one. Wire `amount_e18`
    /// is always rescaled exactly to 18 decimals.
    pub amount_scale: Option<u32>,
    /// Exact deadline covered by `payload_signature`. Required for this
    /// precomputed-signature path.
    pub deadline_ts_sec: Option<u64>,
    /// Non-zero nonce included in the signed withdrawal payload.
    pub nonce: u128,
}

/// API-key trading-withdraw params for SDK-owned payload construction/signing.
#[derive(Debug, Clone)]
pub struct CreateApiKeyTradingWithdrawParams {
    pub asset_id: u32,
    pub amount: AssetAmount,
    pub destination_address: String,
    /// Stable key for this logical withdrawal.
    pub idempotency_key: String,
    /// Input amount scale when `amount` does not carry one. Wire `amount_e18`
    /// is always rescaled exactly to 18 decimals.
    pub amount_scale: Option<u32>,
    /// Optional explicit deadline. The SDK uses now + five minutes when absent.
    pub deadline_ts_sec: Option<u64>,
    /// Optional explicit nonce. The SDK generates a secure non-zero nonce when absent.
    pub nonce: Option<u128>,
}

/// Typed wallet trading-withdraw create params.
#[derive(Debug, Clone)]
pub struct CreateWalletTradingWithdrawParams {
    pub action: String,
    pub asset_id: u32,
    pub amount: AssetAmount,
    pub idempotency_key: String,
    pub payload_signature: Vec<u8>,
    pub signer_wallet: String,
    pub destination_chain_id: u64,
    pub destination_address: String,
    pub subaccount_id: SubAccountScope,
    /// Input amount scale when `amount` does not carry one. Wire `amount_e18`
    /// is always rescaled exactly to 18 decimals.
    pub amount_scale: Option<u32>,
    /// Exact deadline covered by `payload_signature`. Required for this
    /// precomputed-signature path.
    pub deadline_ts_sec: Option<u64>,
    /// Non-zero nonce included in the signed withdrawal payload.
    pub nonce: u128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReplaceAdmissionItem {
    pub item_index: u32,
    pub status: String,
    /// The targeted order, empty when the server named none (an item refused
    /// by client order ID can name no order).
    pub old_order_id: String,
    pub client_order_id: String,
    /// The successor's planned order ID, empty when there is none (an
    /// amended or rejected item). It is not proof of an order: the item can
    /// still be refused when applied, and then this ID never becomes an
    /// order. Only [`BatchReplaceStatusItem`] or order reads confirm a
    /// successor.
    pub replacement_order_id: String,
    /// `replaced` when a successor order takes over under
    /// `replacement_order_id`, with its queue priority reset. `amended` when
    /// the order keeps `old_order_id`: amended in place with its queue
    /// priority kept, or ended at its filled quantity when the new total
    /// quantity is at or below it. Keep tracking `old_order_id`. Empty for a
    /// rejected item.
    pub action_taken: String,
    /// A rejected item's refusal as [`crate::Error::Api`]'s `code` and every
    /// other order path name it (`ERROR_CODE_MIN_QTY`), or
    /// `UNKNOWN_ERROR_CODE(<n>)` for a number this SDK does not know. Empty for
    /// an admitted item.
    pub code: String,
    pub rate_limit: Option<super::RateLimitDetail>,
    /// Public ID of the order that already holds the item's new client order
    /// ID, when the item is rejected with
    /// `ERROR_CODE_CONFLICT_DUPLICATE_CLIENT_ORDER_ID` and the server knows
    /// the holder; `None` otherwise.
    pub existing_order_id: Option<String>,
    /// Field violations a rejection names, in the order the server sent them,
    /// under the item's index in the request (for example
    /// `items[1].new_price_ticks` or `items[1].new_attached_risk.stop_loss`;
    /// REST: `items[1].newPrice`): the index is `item_index`. Empty for an
    /// accepted item or a rejection that names no field.
    pub violations: Vec<OrderFieldViolation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReplaceOrdersResult {
    pub batch_request_id: String,
    pub status: String,
    pub results: Vec<BatchReplaceAdmissionItem>,
    pub accepted_count: u32,
    pub rejected_count: u32,
    /// When the account's trading engine admitted the batch, in nanoseconds
    /// since the Unix epoch. A replay of the batch under the same request ID
    /// returns the same value.
    pub accepted_ts_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReplaceStatusItem {
    pub item_index: u32,
    /// `admitted`, `working`, `rejected` or `terminal`. An item admitted and
    /// then refused when applied, such as a post-only price that would
    /// cross, reads `rejected` with its `code`: the order keeps its previous
    /// price and quantity under `old_order_id`.
    pub phase: String,
    pub old_order_id: String,
    /// The successor order, or empty when there is none: always empty for a
    /// rejected item.
    pub replacement_order_id: String,
    /// `replaced` or `amended`, as on [`BatchReplaceAdmissionItem`]; empty
    /// until known and for a rejected item.
    pub action_taken: String,
    pub order_status: String,
    /// The refusal as [`crate::Error::Api`]'s `code` from a single modify and
    /// every other order path name it, such as `ERROR_CODE_POST_ONLY_CROSS`.
    /// The server sends only the name, so a name this SDK does not know is
    /// kept as sent.
    pub code: String,
    pub updated_ts_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReplaceStatusResult {
    pub batch_request_id: String,
    pub admission_status: String,
    pub items: Vec<BatchReplaceStatusItem>,
    pub accepted_count: u32,
    pub rejected_count: u32,
    pub accepted_ts_ns: u64,
    pub updated_ts_ns: u64,
}

impl BatchReplaceStatusResult {
    /// Returns true once every item has left admission processing.
    ///
    /// `working` means the replacement is live, not that it has reached an
    /// execution terminal state. Continue polling/reconciling order state when
    /// execution finality is required.
    pub fn is_settled(&self) -> bool {
        is_batch_replace_settled(self)
    }
}

/// Returns true once every batch-replace item is `working`, `rejected`, or
/// `terminal`. An empty status is not considered settled.
pub fn is_batch_replace_settled(status: &BatchReplaceStatusResult) -> bool {
    !status.items.is_empty()
        && status
            .items
            .iter()
            .all(|item| matches!(item.phase.as_str(), "working" | "rejected" | "terminal"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelAllAfterResult {
    pub status: String,
    pub effective_timeout_sec: u32,
    pub expires_at_ts_ns: String,
    /// The orders the armed switch cancels when it expires. `None` when the
    /// switch is disabled.
    pub effective_scope: Option<DeadManSwitchScope>,
    /// When the server answered, in nanoseconds since the Unix epoch: the
    /// contract's `ts_ns`, or `ts` when only that is sent; 0 when neither is.
    /// Not the switch's expiry, which is `expires_at_ts_ns`.
    pub ts_ns: u64,
}

/// The recorded scope of an armed dead-man switch. Expiry cancels working
/// orders in this scope, including working child orders; waiting triggers
/// stay active and may create further orders unless the switch was armed with
/// [`CancelAllAfterOpts::include_triggers`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeadManSwitchScope {
    /// Public ID of the account or sub-account whose orders are canceled.
    pub account_id: String,
    /// Zero means all symbols.
    pub symbol_id: u32,
    /// `buy`, `sell`, empty for both sides, or `UNKNOWN(<number>)`.
    pub side: String,
}

/// Options for [`crate::services::OrdersService::cancel_all_after_with`].
#[derive(Debug, Clone, Default)]
pub struct CancelAllAfterOpts {
    /// 10 to 120 seconds, or 0 to disarm the switch.
    pub timeout_sec: u32,
    /// Market whose orders the switch cancels; `None` covers every market.
    pub symbol: Option<String>,
    pub subaccount_id: SubAccountScope,
    /// `buy` or `sell` to cancel one side only on expiry; `None` covers
    /// both.
    pub side: Option<String>,
    /// When the switch expires, also stop the account's triggers in its
    /// scope, as [`CancelAllOpts::include_triggers`] does: those created
    /// before the expiry time, even when the expiry is processed later, and
    /// none of them places an order once it is processed. A trigger created
    /// at or after the expiry time is not stopped. `false` (the default)
    /// leaves triggers as a cancel-all without it does. Every arm or refresh
    /// sets it again; a disarm ignores it.
    pub include_triggers: bool,
    /// Generated when omitted. Reuse a stable non-empty value when retrying
    /// the same arm, refresh or disarm.
    pub request_id: Option<String>,
}

/// Options for [`crate::services::OrdersService::list_open_with`].
#[derive(Debug, Clone, Default)]
pub struct ListOpenOrdersOpts {
    pub subaccount_id: SubAccountScope,
    pub page_token: Option<String>,
    /// Page size, 1 to 1000; `None` uses the server default of 100. `Some(0)`
    /// is refused.
    pub limit: Option<u32>,
    pub include_attached_risk: bool,
    pub include_attached_risk_state: bool,
    /// When set, only child orders created by this trigger are returned.
    pub trigger_id: Option<String>,
    /// When set, only the open generation of this logical order: its
    /// `Order::lineage` ID, the order ID of its first generation. One
    /// generation is open at a time: while a replace is processed it is the
    /// order being replaced, and its replacement once it was accepted. A later
    /// generation's order ID matches nothing. An ID that is not an order ID,
    /// or zero, is refused before sending.
    pub lineage_id: Option<String>,
    /// Only the orders on this side, `"buy"` or `"sell"` in any case; `None`
    /// keeps both. Another value is refused before sending with
    /// `ERROR_CODE_INVALID_SIDE`.
    pub side: Option<String>,
    /// Only the orders of these markets, by name or by ID (not both): at most
    /// 100, repeats dropped; empty keeps every market. A blank name, a name
    /// the catalog does not list, a market of 0 and a 101st market are
    /// refused before sending. A page token is bound to the filters: send the
    /// same ones with it.
    pub symbols: Vec<String>,
    pub symbol_ids: Vec<u32>,
}

/// Options for [`crate::services::OrdersService::list_history_with`].
#[derive(Debug, Clone, Default)]
pub struct ListOrderHistoryOpts {
    pub subaccount_id: SubAccountScope,
    pub symbol: Option<String>,
    pub symbol_id: Option<u32>,
    pub page_token: Option<String>,
    /// Page size, 1 to 1000; `None` uses the server default of 100. `Some(0)`
    /// is refused.
    pub limit: Option<u32>,
    pub include_attached_risk: bool,
    pub include_attached_risk_state: bool,
    /// When set, only child orders created by this trigger are returned.
    pub trigger_id: Option<String>,
    /// Inclusive start of the time range, in nanoseconds since the Unix epoch
    /// (UTC). `None` (or 0) sets no lower bound: the list covers the whole
    /// order history up to the end, and the page tokens lead through all of
    /// it. A set start limits the range to at most 31 days. Every filter reads
    /// within the range, and a page token keeps its first page's range: send
    /// the same bounds with it.
    pub start_ts_ns: Option<u64>,
    /// Inclusive end of the time range, in nanoseconds since the Unix epoch
    /// (UTC). `None` ends it at the server's clock (or at `start_ts_ns`, when
    /// that is later); `Some(0)` is sent and the server answers an empty page.
    /// Any other end earlier than `start_ts_ns` is refused with
    /// [`crate::Error::Validation`] before sending, and one more than 31 days
    /// after it with `ERROR_CODE_TIME_RANGE_TOO_LONG` (an [`crate::Error::Api`]
    /// naming `start_ts_ns`), as is, by the server, a start alone more than 31
    /// days back.
    pub end_ts_ns: Option<u64>,
    /// When set, only the ended generations of this logical order, newest
    /// (highest lineage generation) first: its `Order::lineage` ID. A later
    /// generation's order ID matches nothing. A page token is bound to it:
    /// send the same `lineage_id` with it. The open generation is listed by
    /// [`crate::services::OrdersService::list_open_with`]. An ID that is not
    /// an order ID, or zero, is refused before sending.
    pub lineage_id: Option<String>,
    /// Only the orders on this side, `"buy"` or `"sell"` in any case; `None`
    /// keeps both. Another value is refused before sending with
    /// `ERROR_CODE_INVALID_SIDE`.
    pub side: Option<String>,
    /// Only the orders of these markets, by name or by ID (not both, and neither with `symbol` or `symbol_id`): at most
    /// 100, repeats dropped; empty keeps every market. A blank name, a name
    /// the catalog does not list, a market of 0 and a 101st market are
    /// refused before sending. A page token is bound to the filters: send the
    /// same ones with it.
    pub symbols: Vec<String>,
    pub symbol_ids: Vec<u32>,
    /// Only the orders that ended so: `"filled"`, `"canceled"` or
    /// `"rejected"`, in any case; `None` keeps every one. Another value is
    /// refused before sending.
    pub status: Option<String>,
}

/// Options for [`crate::services::TradesService::list_with`].
///
/// When [`Self::after_match_id`] is set, a resolved non-zero `symbol_id` is
/// required (display `symbol` or numeric id). Without `after_match_id`, the
/// symbol filter stays optional.
#[derive(Debug, Clone, Default)]
pub struct ListUserTradesOpts {
    pub subaccount_id: SubAccountScope,
    pub symbol: Option<String>,
    pub symbol_id: Option<u32>,
    pub after_match_id: Option<u64>,
    pub order_id: Option<String>,
    pub lineage_id: Option<String>,
    pub through_generation: Option<u32>,
    pub include_transfers: bool,
    /// Page size, 1 to 1000; `None` uses the server default of 100. `Some(0)`
    /// is refused.
    pub limit: Option<u32>,
    pub page_token: Option<String>,
    /// Inclusive start of the time range, in nanoseconds since the Unix epoch
    /// (UTC). `None` (or 0) sets no lower bound: the list covers the whole
    /// trade history up to the end, and the page tokens lead through all of
    /// it. A set start limits the range to at most 31 days. Every filter reads
    /// within the range, and a page token keeps its first page's range: send
    /// the same bounds with it.
    pub start_ts_ns: Option<u64>,
    /// Inclusive end of the time range, in nanoseconds since the Unix epoch
    /// (UTC). `None` ends it at the server's clock (or at `start_ts_ns`, when
    /// that is later); `Some(0)` is sent and the server answers an empty page.
    /// Any other end earlier than `start_ts_ns` is refused with
    /// [`crate::Error::Validation`] before sending, and one more than 31 days
    /// after it with `ERROR_CODE_TIME_RANGE_TOO_LONG` (an [`crate::Error::Api`]
    /// naming `start_ts_ns`), as is, by the server, a start alone more than 31
    /// days back.
    pub end_ts_ns: Option<u64>,
    /// Only the fills on this side, `"buy"` or `"sell"` in any case; `None`
    /// keeps both. Another value is refused before sending with
    /// `ERROR_CODE_INVALID_SIDE`.
    pub side: Option<String>,
}

/// Options for [`crate::services::OrdersService::get_with`].
#[derive(Debug, Clone)]
pub struct GetOrderOpts {
    pub key: OrderKey,
    pub subaccount_id: SubAccountScope,
    pub include_attached_risk: bool,
    pub include_attached_risk_state: bool,
    /// `None` omits the field so the server default (enabled) applies.
    pub include_execution_history: Option<bool>,
    /// Executions per page, 1 to 1000; `None` uses the server default of
    /// 100. `Some(0)` is refused.
    pub limit: Option<u32>,
    pub page_token: Option<String>,
}

/// Params for [`crate::services::OrdersService::cancel_with`].
#[derive(Debug, Clone)]
pub struct CancelOrderParams {
    pub key: OrderKey,
    pub symbol: Option<String>,
    pub symbol_id: Option<u32>,
    pub subaccount_id: SubAccountScope,
}

/// Options for [`crate::services::OrdersService::cancel_all_with`].
#[derive(Debug, Clone, Default)]
pub struct CancelAllOpts {
    /// `symbol`, `symbols` or `symbol_ids`/`symbol_id` (at most one of them)
    /// select the markets; none matches every market. A supplied symbol must
    /// name a market: a blank `symbol`, or a blank entry in `symbols`, is
    /// refused rather than read as every market. Leave `symbol` `None` and
    /// `symbols` empty to cancel on every market.
    pub symbol: Option<String>,
    pub symbols: Vec<String>,
    pub symbol_id: Option<u32>,
    pub symbol_ids: Vec<u32>,
    /// Return the number of matching orders without canceling any.
    /// A dry run is always sent as JSON, whatever the client's
    /// [`crate::transport::WireFormat`].
    pub dry_run: bool,
    pub subaccount_id: SubAccountScope,
    pub side: Option<String>,
    /// Also stop the account's triggers in the same scope: every stop-loss,
    /// take-profit, trailing stop, TWAP, ladder, POV and attached leg on the
    /// matched symbols whose orders trade on the side filter, created before
    /// the request was accepted. Each ends canceled with cancel reason
    /// `cancel_all` and releases its reserved funds, and none places an order
    /// after the response. `false` (the default) leaves triggers as
    /// `orders.cancel_all` describes. Keep it unchanged when retrying with the
    /// same `request_id`.
    pub include_triggers: bool,
    /// Optional mutation request id (API-required on the wire).
    ///
    /// When omitted, the SDK generates a unique id (TypeScript/Go/Python parity). A supplied
    /// one is sent exactly as given: a blank or padded one is refused, never trimmed or
    /// replaced. Set a stable value when you may retry the same logical cancel-all after an
    /// ambiguous failure, and reuse that same value on retry. A blind retry that omits
    /// `request_id` mints a *new* id and is not an idempotent replay.
    pub request_id: Option<String>,
}

/// Scope of [`crate::Client::stop_all_trading`]: one account (or sub-account)
/// and optionally one market.
///
/// It takes no request id: every `stop_all_trading` call, a retry included,
/// cancels fresh, with a request id generated for that call alone. A reused
/// cancel-all request id would replay the first answer and leave working
/// every order admitted since.
#[derive(Debug, Clone, Default)]
pub struct StopAllTradingScope {
    /// Sub-account to stop (see [`SubAccountScope`]).
    pub subaccount_id: SubAccountScope,
    /// Market to stop, such as `BTC-USDT`; `None` stops every market. A
    /// blank one is refused before anything is canceled.
    pub symbol: Option<String>,
}

/// What [`crate::Client::stop_all_trading`] stopped: its one cancel-all, sent
/// with `include_triggers`.
#[derive(Debug, Clone)]
pub struct StopAllTradingResult {
    /// The cancel-all: `matched_triggers` counts the triggers it stopped and
    /// `matched_orders` the open orders it covered, those triggers placed
    /// included.
    pub orders: CancelAllOrdersResult,
}

/// Order inputs accepted by [`crate::services::OrdersService::create`].
///
/// Fields may be added in minor releases, so code outside this crate builds it
/// with a constructor and sets fields afterwards instead of a struct literal.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct CreateOrderParams {
    /// Display symbol, such as `BTC-USDT`. Leave it empty and set
    /// [`symbol_id`](Self::symbol_id) to name the market by its ID instead.
    pub symbol: String,
    /// Connect market ID, such as a `symbol_id` from a market-data stream.
    /// With an empty `symbol` it names the market; with both set they must
    /// name the same market. The ID must be in the hydrated catalog.
    pub symbol_id: Option<u32>,
    pub side: CreateSide,
    pub order_type: CreateOrderType,
    /// Base quantity. Set exactly one of this, `max_quote_debit_scaled` and
    /// `quote_proceeds_scaled`.
    pub quantity: Option<Quantity>,
    /// Iceberg display quantity: the most of the order the order book shows
    /// at once. Once that shown part is fully executed, the next part is
    /// shown at the same price, behind the orders already resting there.
    /// Base quantity at the pair's base quantity scale, as `quantity`.
    ///
    /// Only a limit GTC or GTD order takes one: on a market, limit IOC or
    /// limit FOK order it is refused before sending with
    /// `ERROR_CODE_ICEBERG_NOT_ALLOWED` ([`crate::Error::Api`]), and when it
    /// is not positive with [`crate::Error::Validation`]. `None` places a plain
    /// order. The API checks the rest: below `quantity`, a multiple of the
    /// pair's quantity step and at least its minimum quantity
    /// (`ICEBERG_DISPLAY_INVALID`, `ICEBERG_DISPLAY_TOO_SMALL`), at least
    /// `quantity` / 100 rounded up, so at most 100 parts
    /// (`ICEBERG_DISPLAY_TOO_SMALL`), and no attached risk
    /// (`ICEBERG_NOT_ALLOWED`). The display cannot be modified. Lowering the
    /// order's quantity in place to the display or below keeps its queue
    /// priority and shows all of its remaining quantity. A replace keeps the
    /// display while the new quantity is above it; otherwise the new order is
    /// a plain, fully visible order with no display, and stays plain.
    pub display_quantity: Option<Quantity>,
    /// Hard all-in quote debit limit of a BUY. The [`Quantity`] must use
    /// [`crate::types::QuantityDomain::OrderQuote`] and carry the pair's
    /// catalog quote scale. Set exactly one of this, `quantity` and
    /// `quote_proceeds_scaled`.
    pub max_quote_debit_scaled: Option<Quantity>,
    /// Quote proceeds target of a SELL: "sell 100 USDT worth". The order
    /// sells whole quantity steps until its proceeds before fees reach the
    /// target, and never receives more; the fee is charged in quote on those
    /// proceeds. The [`Quantity`] must use
    /// [`crate::types::QuantityDomain::OrderQuote`] and carry the pair's
    /// catalog quote scale, as `max_quote_debit_scaled`. Set exactly one of
    /// this, `quantity` and `max_quote_debit_scaled`.
    ///
    /// Only a SELL market order or SELL limit IOC order takes one; any other
    /// order is refused with [`crate::Error::Validation`] before sending, and
    /// a target that is not positive with `ERROR_CODE_BAD_QTY`
    /// ([`crate::Error::Api`], violation `order.quote_proceeds_scaled`, rule
    /// `positive`). The API refuses one with
    /// attached risk (`VALIDATION_ERROR`, rule `no_attached_risk`) and a
    /// target too small for one step (`QUOTE_SIZE_TOO_SMALL`). The order
    /// holds the base its target sells at its limit price, or a market
    /// order's maximum slippage price (`INSUFFICIENT_FUNDS` when that base
    /// is not free).
    pub quote_proceeds_scaled: Option<Quantity>,
    pub price: Option<Price>,
    /// Static entry peg: the order's price is taken once, at entry, from the
    /// best bid or best ask plus a signed number of the pair's price
    /// increments, and never follows the book afterwards. `price` is still
    /// required, as the BUY's highest or the SELL's lowest acceptable price
    /// (`PEG_LIMIT_VIOLATION` when the pegged price is beyond it).
    ///
    /// A peg on a market order, together with `max_quote_debit_scaled` or
    /// `quote_proceeds_scaled`, or together with `attached_risk` is refused
    /// before sending with `ERROR_CODE_INVALID_PEG` ([`crate::Error::Api`],
    /// violation `order.peg`, rule `combination`). An empty reference
    /// side is refused `PEG_REFERENCE_UNAVAILABLE`, other unsupported terms
    /// `INVALID_PEG`. Read the order for the price it took.
    pub peg: Option<OrderPeg>,
    pub time_in_force: Option<CreateTimeInForce>,
    /// Optional client order id (API-optional).
    ///
    /// Set a stable non-empty value so you can reconcile after an ambiguous
    /// failure (`Error::mutation_outcome_unknown`). Look up that id before
    /// creating again; a second create with the same id is a conflict if the
    /// first attempt admitted. Omit (`None`) for one-shot creates.
    pub client_order_id: Option<String>,
    pub subaccount_id: SubAccountScope,
    pub post_only: Option<bool>,
    /// Client reference price for MARKET order reservation (price ticks domain).
    /// Rejected on limit orders. `None` sends no reference; a value must be
    /// positive, and a zero is refused before sending with
    /// `ERROR_CODE_BAD_PRICE`, never sent as no reference.
    pub market_client_ref_price: Option<Price>,
    /// Fee asset. `Base` is valid only for BUY orders; SELL orders use `Quote`.
    pub fee_asset: Option<FeeAsset>,
    /// Self-trade prevention policy for this order; `None` sends
    /// `expire_maker`, the API's default.
    pub self_trade_prevention: Option<OrderSelfTradePrevention>,
    /// Optional market-order slippage guard.
    pub market_max_slippage: Option<MaxSlippage>,
    /// Optional TP/SL/trailing controls that arm after the parent fills.
    pub attached_risk: Option<AttachedRisk>,
    /// Required when `time_in_force` is [`CreateTimeInForce::Gtd`].
    pub expire_at: Option<std::time::SystemTime>,
    /// `Some(true)` lets the order be funded by borrowing when the free
    /// balance and the account's own lent funds do not cover it. `None` and
    /// `Some(false)`, the default, never borrow. An order the balance covers
    /// is a cash order whatever this says.
    ///
    /// It needs the `TRADE_MARGIN` permission whenever it is true, even when
    /// the balance covers the order: without it the order is refused with
    /// `ERROR_CODE_ROLE_MARGIN_TRADE_DENY`,
    /// `ERROR_CODE_API_KEY_MARGIN_TRADE_DENY` or
    /// `ERROR_CODE_POLICY_MARGIN_TRADE_DENY`, never placed as a cash order.
    /// An order the balance does not cover also needs margin enabled for the
    /// account (`ERROR_CODE_ACCOUNT_MARGIN_NOT_ENABLED`), an asset open for
    /// borrowing (`ERROR_CODE_ASSET_NOT_BORROWABLE`) and room under the
    /// account's debt limit (`ERROR_CODE_ACCOUNT_DEBT_LIMIT_REACHED`). Each of
    /// these is final until something changes;
    /// `ERROR_CODE_BORROW_CAPACITY_UNAVAILABLE`, no borrow capacity free right
    /// now, is retryable.
    ///
    /// Not allowed with `attached_risk`: refused before sending with
    /// `ERROR_CODE_VALIDATION_ERROR` ([`crate::Error::Api`], violation
    /// `order.allow_borrow`, rule `no_attached_risk`). An
    /// [`orders.batch_create`](crate::services::OrdersService::batch_create)
    /// item is sent, and the API refuses that item alone. An order funded by
    /// borrowing cannot be modified or replaced
    /// (`ERROR_CODE_CREDIT_ORDER_NOT_MODIFIABLE`): cancel it and place another.
    pub allow_borrow: Option<bool>,
}

impl CreateOrderParams {
    /// Params with only the required fields set; assign the optional fields
    /// (`quantity`, `max_quote_debit_scaled` or `quote_proceeds_scaled`,
    /// `price`, `time_in_force`, …) afterwards.
    pub fn new(symbol: impl Into<String>, side: CreateSide, order_type: CreateOrderType) -> Self {
        Self {
            symbol: symbol.into(),
            symbol_id: None,
            side,
            order_type,
            quantity: None,
            display_quantity: None,
            max_quote_debit_scaled: None,
            quote_proceeds_scaled: None,
            price: None,
            peg: None,
            time_in_force: None,
            client_order_id: None,
            subaccount_id: SubAccountScope::Default,
            post_only: None,
            market_client_ref_price: None,
            fee_asset: None,
            self_trade_prevention: None,
            market_max_slippage: None,
            attached_risk: None,
            expire_at: None,
            allow_borrow: None,
        }
    }

    /// [`Self::new`] for the market with Connect ID `symbol_id`, the symbol
    /// left empty.
    pub fn for_symbol_id(symbol_id: u32, side: CreateSide, order_type: CreateOrderType) -> Self {
        let mut params = Self::new(String::new(), side, order_type);
        params.symbol_id = Some(symbol_id);
        params
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeeAsset {
    Quote,
    Base,
}

/// Legacy name for [`FeeAsset`].
///
/// `Received` was removed by the API contract; use `FeeAsset::Base` for a
/// BUY fee deducted from received base quantity.
#[deprecated(note = "renamed to FeeAsset; use FeeAsset::Base instead of the removed Received")]
pub type OrderFeeSource = FeeAsset;

/// Order inputs accepted by [`crate::services::OrdersService::preview`].
///
/// Preview uses the same [`OrderIntent`](crate::proto::orders::v1::OrderIntent)
/// contract as create. The host performs an admissibility check only: no hold is
/// placed, and `client_order_id` is accepted but not claimed.
///
/// Fields may be added in minor releases, so code outside this crate builds it
/// with a constructor and sets fields afterwards instead of a struct literal.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct PreviewOrderParams {
    /// Display symbol, such as `BTC-USDT`. Leave it empty and set
    /// [`symbol_id`](Self::symbol_id) to name the market by its ID instead.
    pub symbol: String,
    /// Connect market ID, such as a `symbol_id` from a market-data stream.
    /// With an empty `symbol` it names the market; with both set they must
    /// name the same market. The ID must be in the hydrated catalog.
    pub symbol_id: Option<u32>,
    pub side: CreateSide,
    pub order_type: CreateOrderType,
    /// Base quantity. Set exactly one of this, `max_quote_debit_scaled` and
    /// `quote_proceeds_scaled`.
    pub quantity: Option<Quantity>,
    /// Iceberg display quantity: the most of the order the order book shows
    /// at once. Once that shown part is fully executed, the next part is
    /// shown at the same price, behind the orders already resting there.
    /// Base quantity at the pair's base quantity scale, as `quantity`.
    ///
    /// Only a limit GTC or GTD order takes one: on a market, limit IOC or
    /// limit FOK order it is refused before sending with
    /// `ERROR_CODE_ICEBERG_NOT_ALLOWED` ([`crate::Error::Api`]), and when it
    /// is not positive with [`crate::Error::Validation`]. `None` places a plain
    /// order. The API checks the rest: below `quantity`, a multiple of the
    /// pair's quantity step and at least its minimum quantity
    /// (`ICEBERG_DISPLAY_INVALID`, `ICEBERG_DISPLAY_TOO_SMALL`), at least
    /// `quantity` / 100 rounded up, so at most 100 parts
    /// (`ICEBERG_DISPLAY_TOO_SMALL`), and no attached risk
    /// (`ICEBERG_NOT_ALLOWED`). The display cannot be modified. Lowering the
    /// order's quantity in place to the display or below keeps its queue
    /// priority and shows all of its remaining quantity. A replace keeps the
    /// display while the new quantity is above it; otherwise the new order is
    /// a plain, fully visible order with no display, and stays plain.
    pub display_quantity: Option<Quantity>,
    /// Hard all-in quote debit limit of a BUY. The [`Quantity`] must use
    /// [`crate::types::QuantityDomain::OrderQuote`] and carry the pair's
    /// catalog quote scale. Set exactly one of this, `quantity` and
    /// `quote_proceeds_scaled`.
    pub max_quote_debit_scaled: Option<Quantity>,
    /// Quote proceeds target of a SELL: "sell 100 USDT worth". The order
    /// sells whole quantity steps until its proceeds before fees reach the
    /// target, and never receives more; the fee is charged in quote on those
    /// proceeds. The [`Quantity`] must use
    /// [`crate::types::QuantityDomain::OrderQuote`] and carry the pair's
    /// catalog quote scale, as `max_quote_debit_scaled`. Set exactly one of
    /// this, `quantity` and `max_quote_debit_scaled`.
    ///
    /// Only a SELL market order or SELL limit IOC order takes one; any other
    /// order is refused with [`crate::Error::Validation`] before sending, and
    /// a target that is not positive with `ERROR_CODE_BAD_QTY`
    /// ([`crate::Error::Api`], violation `order.quote_proceeds_scaled`, rule
    /// `positive`). The API refuses one with
    /// attached risk (`VALIDATION_ERROR`, rule `no_attached_risk`) and a
    /// target too small for one step (`QUOTE_SIZE_TOO_SMALL`). The order
    /// holds the base its target sells at its limit price, or a market
    /// order's maximum slippage price (`INSUFFICIENT_FUNDS` when that base
    /// is not free).
    pub quote_proceeds_scaled: Option<Quantity>,
    pub price: Option<Price>,
    /// Static entry peg: the order's price is taken once, at entry, from the
    /// best bid or best ask plus a signed number of the pair's price
    /// increments, and never follows the book afterwards. `price` is still
    /// required, as the BUY's highest or the SELL's lowest acceptable price
    /// (`PEG_LIMIT_VIOLATION` when the pegged price is beyond it).
    ///
    /// A peg on a market order, together with `max_quote_debit_scaled` or
    /// `quote_proceeds_scaled`, or together with `attached_risk` is refused
    /// before sending with `ERROR_CODE_INVALID_PEG` ([`crate::Error::Api`],
    /// violation `order.peg`, rule `combination`). An empty reference
    /// side is refused `PEG_REFERENCE_UNAVAILABLE`, other unsupported terms
    /// `INVALID_PEG`. Read the order for the price it took.
    pub peg: Option<OrderPeg>,
    pub time_in_force: Option<CreateTimeInForce>,
    /// Optional client order id. Accepted for shape parity with create; preview
    /// does not claim it.
    pub client_order_id: Option<String>,
    pub subaccount_id: SubAccountScope,
    pub post_only: Option<bool>,
    /// As [`CreateOrderParams::market_client_ref_price`]: a zero is refused
    /// before sending with `ERROR_CODE_BAD_PRICE`.
    pub market_client_ref_price: Option<Price>,
    pub fee_asset: Option<FeeAsset>,
    pub self_trade_prevention: Option<OrderSelfTradePrevention>,
    pub market_max_slippage: Option<MaxSlippage>,
    /// Optional TP/SL/trailing controls. Preview validates the full intent;
    /// nothing is armed until a subsequent create.
    pub attached_risk: Option<AttachedRisk>,
    /// Required when `time_in_force` is [`CreateTimeInForce::Gtd`].
    pub expire_at: Option<std::time::SystemTime>,
    /// As [`CreateOrderParams::allow_borrow`]: whether the order may be funded
    /// by borrowing. A preview borrows nothing.
    pub allow_borrow: Option<bool>,
}

/// One actionable field-level validation failure from preview/create rejection.
impl PreviewOrderParams {
    /// Params with only the required fields set; assign the optional fields
    /// (`quantity`, `max_quote_debit_scaled` or `quote_proceeds_scaled`,
    /// `price`, `time_in_force`, …) afterwards.
    pub fn new(symbol: impl Into<String>, side: CreateSide, order_type: CreateOrderType) -> Self {
        Self {
            symbol: symbol.into(),
            symbol_id: None,
            side,
            order_type,
            quantity: None,
            display_quantity: None,
            max_quote_debit_scaled: None,
            quote_proceeds_scaled: None,
            price: None,
            peg: None,
            time_in_force: None,
            client_order_id: None,
            subaccount_id: SubAccountScope::Default,
            post_only: None,
            market_client_ref_price: None,
            fee_asset: None,
            self_trade_prevention: None,
            market_max_slippage: None,
            attached_risk: None,
            expire_at: None,
            allow_borrow: None,
        }
    }

    /// [`Self::new`] for the market with Connect ID `symbol_id`, the symbol
    /// left empty.
    pub fn for_symbol_id(symbol_id: u32, side: CreateSide, order_type: CreateOrderType) -> Self {
        let mut params = Self::new(String::new(), side, order_type);
        params.symbol_id = Some(symbol_id);
        params
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderFieldViolation {
    pub field_path: String,
    pub rule_id: String,
    /// For humans only: branch on the refusal's code, then `field_path` and
    /// `rule_id`. A refusal raised before sending gives a contract rule the
    /// API's own text (protovalidate's for a standard rule, the `.proto`'s for
    /// a CEL rule), and a rule the order or trigger handler checks the SDK's
    /// sentence, as the handler's wording is not part of the contract.
    pub message: String,
}

/// Typed rejection detail when a preview (or related) admission check fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderErrorDetail {
    /// The refusal as [`crate::Error::Api`]'s `code` and every other order
    /// path name it: the full `orders.v1.ErrorCode` name (for example
    /// `ERROR_CODE_BAD_QTY`), or `UNKNOWN_ERROR_CODE(<n>)` for a number this
    /// SDK does not know.
    pub code: String,
    pub violations: Vec<OrderFieldViolation>,
    /// Structured quota rejection when `ErrorDetail.rate_limit` is present.
    pub rate_limit: Option<super::RateLimitDetail>,
    /// With `ERROR_CODE_PRICE_BAND_VIOLATION` on a preview, the band limit the order's
    /// limit price is past, as the market last published its band: the
    /// highest admitted price for a buy, the lowest for a sell, both edges
    /// admitted. `None` for every other rejection. A preview with no current
    /// band skips the check, and `create` checks the band again.
    pub price_band_limit: Option<crate::Price>,
}

/// Advisory admission result for [`crate::services::OrdersService::preview`].
///
/// Preview no longer returns fee/quote estimates. It reports whether the intent
/// is currently admissible, any typed rejection, and any sizing / price-
/// protection values resolved during evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewOrderResult {
    pub admissible: Option<bool>,
    pub rejection: Option<OrderErrorDetail>,
    pub resolved_base_qty: Option<Quantity>,
    /// Protective execution boundary (renamed from `price_bound`).
    pub protected_price_bound: Option<Price>,
    /// Evaluation completion time as epoch milliseconds.
    pub evaluated_at_ms: i64,
}

/// What a request sent with `dry_run` would do if it were submitted at
/// `evaluated_at_ms`: the answer of a dry run of an order modify or cancel,
/// an order list cancel, or a trigger modify, pause, resume or cancel, or an
/// OCO cancel. A dry run runs the same request's checks and changes nothing:
/// nothing is placed, amended, canceled, reserved or released. It is
/// charged to the account's trading read budget, not its order budget. A
/// refusal the submit would get is reported here, in `rejection`, with the
/// same code; only a failure of the dry run itself is an error.
///
/// A dry run is always sent and answered as JSON, whatever the client's
/// [`crate::transport::WireFormat`], because a server older than the request's
/// `dry_run` field would drop it from a binary request and make the change.
/// Such a server refuses the JSON request: a [`crate::Error::Api`] whose
/// message says that nothing was applied, not retryable. As in any JSON
/// answer, an enum value this SDK does not know reads as unset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryRunResult {
    /// Whether a submit at `evaluated_at_ms` would pass every check this
    /// answer reports. A market check that reads `not_checked` or `at_risk`
    /// does not make it false.
    pub admissible: bool,
    /// The refusal a submit would receive, with the same code; `None` when
    /// `admissible` is true. A code this SDK does not know reads as
    /// `ERROR_CODE_UNSPECIFIED`.
    pub rejection: Option<OrderErrorDetail>,
    /// When the evaluation ran, as epoch milliseconds.
    pub evaluated_at_ms: i64,
    /// Per asset, what a submit would take from and give back to the free
    /// balance; every asset the order or trigger and its legs hold is listed,
    /// with zero amounts when the submit leaves it unchanged. Empty when
    /// `admissible` is false.
    pub holds: Vec<DryRunHold>,
    /// Orders a submit would amend, replace or end: at most the order and
    /// its replacement in flight for an order cancel.
    pub orders: Vec<DryRunOrderEffect>,
    /// Triggers, attached take-profit, stop-loss and trailing-stop legs
    /// included, a submit would end, move, replace, keep, change, pause,
    /// resume or install.
    pub triggers: Vec<DryRunTriggerEffect>,
    /// Public IDs (`ol_`) of the order lists a submit would end.
    pub ended_order_list_ids: Vec<String>,
    /// Attached legs the request declares that a submit would never place.
    pub unplaced_legs: Vec<DryRunUnplacedLeg>,
    /// Checks against recently published market prices, and of a trigger's
    /// state, in the order a submit meets them. The exchange decides again
    /// when a submit arrives.
    pub market_checks: Vec<MarketCheck>,
    /// The request's `request_id` names an earlier request: a submit would
    /// return that request's result and change nothing.
    pub replays_earlier_request: bool,
    /// For an order modify, the action the modification would take:
    /// `amended`, `replaced`, or `""` when not admissible or for an action
    /// this SDK does not know.
    pub modify_action: String,
}

/// What a submit would take from and give back to the free balance of one
/// asset. Amounts are exact decimal strings in asset units, as sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryRunHold {
    /// The asset's ID from the spot config.
    pub asset_id: u32,
    /// Taken from the free balance: when the submit is accepted, and when
    /// the change applies if it then takes more than it gives back.
    pub reserve: String,
    /// The part of `reserve` held for the most fee the order can pay.
    pub fee_reserve: String,
    /// Given back to the free balance when the change applies, net of what
    /// it then takes.
    pub release: String,
    /// The part of `release` that was held for fees.
    pub fee_release: String,
}

/// An order a submit would amend, replace or end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryRunOrderEffect {
    /// The order's public ID (`ord_`).
    pub order_id: String,
    /// `amended`, `replaced`, `canceled`, `ends_at_filled_quantity`, or `""`
    /// when unset or for an effect this SDK does not know.
    pub effect: String,
}

/// A trigger, or an order's attached leg, a submit would change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryRunTriggerEffect {
    /// The trigger's public ID (`trg_`); empty for an `installed` leg,
    /// which does not exist yet.
    pub trigger_id: String,
    /// `ends`, `moves_to_replacement`, `replaced`, `kept`, `changed`,
    /// `paused`, `resumed`, `installed`, or `""` when unset or for an effect
    /// this SDK does not know.
    pub effect: String,
    /// The attached leg's kind: `take_profit`, `stop_loss` or
    /// `trailing_stop`; `""` for a standalone trigger or a kind this SDK does
    /// not know.
    pub leg: String,
    /// The effect happens only if the order is still unfilled when the
    /// submit applies.
    pub if_unfilled: bool,
    /// The leg keeps its pause state, paused or not; false when `effect` is
    /// `replaced`, whose new leg is never paused.
    pub pause_kept: bool,
    /// For an `installed` leg, the public ID of the leg it replaces; empty
    /// otherwise.
    pub replaces_trigger_id: String,
}

/// An attached leg the request declares that a submit would never place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DryRunUnplacedLeg {
    /// `take_profit`, `stop_loss`, `trailing_stop`, or `""` when unset or for
    /// a leg this SDK does not know.
    pub leg: String,
    /// Why a submit would never place it: the code a submit refusing it
    /// returns, as every order path names one (`ERROR_CODE_MIN_QTY`). A code
    /// this SDK does not know reads as `ERROR_CODE_UNSPECIFIED`.
    pub code: String,
}

/// A check of a dry run against a recently published market price, or of a
/// trigger's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketCheck {
    /// What is checked: `price_band`, `post_only_cross`,
    /// `fok_visible_liquidity`, `peg_price`, `trailing_exit_bid`,
    /// `trigger_state`, or `""` when unset or for a check this SDK does not
    /// know.
    pub kind: String,
    /// `passed`, `at_risk`, `refused`, `not_checked`, or `""` when unset or
    /// for a result this SDK does not know.
    pub result: String,
    /// The price the check used: the band limit or the best opposite price.
    /// `None` when `result` is `not_checked`.
    pub price: Option<Price>,
    /// When that price was published, as epoch milliseconds; `None` when
    /// `result` is `not_checked`.
    pub observed_at_ms: Option<i64>,
}

/// What happens when an order would trade against another order of the same
/// root account, including another sub-account of that root. The incoming
/// order's mode decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderSelfTradePrevention {
    /// Cancel the incoming (taker) order.
    ExpireTaker,
    /// Cancel the resting (maker) order. The API's default.
    ExpireMaker,
    /// Cancel both orders.
    ExpireBoth,
    /// Reduce both orders by the quantity that would have traded, with no
    /// trade. The order left with no quantity is canceled with
    /// `cancel_reason` `stp_decrement` (both, when their quantities are equal);
    /// a resting order that keeps a quantity keeps its place in the queue,
    /// and an incoming one goes on matching and may rest. A fill-or-kill
    /// order that would meet such an order before it is completely filled is
    /// rejected `FOK_INSUFFICIENT_LIQUIDITY` instead. Valid with attached
    /// risk and on trigger creates.
    Decrement,
}

/// The book side a static entry peg ([`OrderPeg`]) takes its price from.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PegReference {
    /// The highest live bid when the order enters.
    BestBid,
    /// The lowest live ask when the order enters.
    BestAsk,
}

/// Static entry peg of a limit order ([`CreateOrderParams::peg`]): its price
/// is `reference` plus `offset_increments` price increments, taken once when
/// the order enters.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OrderPeg {
    /// The book side the price is taken from.
    pub reference: PegReference,
    /// Signed number of the pair's configured price increments (its tick
    /// size) added to the reference, sent as given in the contract's
    /// `StaticPeg.offset_increments`: for a pair with a price increment of
    /// 0.01, `-2` prices the order 0.02 below the reference. It counts price
    /// increments, not the 1e-9 quote units of price deltas such as
    /// `trailing_distance_ticks`, and does not select occupied price levels.
    /// Zero takes the reference price itself.
    pub offset_increments: i64,
}

impl OrderPeg {
    /// A peg `offset_increments` price increments from `reference`.
    pub fn new(reference: PegReference, offset_increments: i64) -> Self {
        Self {
            reference,
            offset_increments,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateSide {
    Buy,
    Sell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateOrderType {
    Limit,
    Market,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateTimeInForce {
    Gtc,
    Ioc,
    Fok,
    Gtd,
}

/// The receipt of an internal transfer request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternalTransferResult {
    pub request_id: String,
    pub transfer_id: String,
    pub asset_id: u32,
    pub asset_code: String,
    pub quantity: Option<AssetAmount>,
    /// How the service answered the request: `"accepted"`, `"rejected"` or
    /// `"failed"`; empty when the response names none, and `"UNKNOWN(n)"` for
    /// a status this SDK version does not know. `"accepted"` means the
    /// transfer has a durable transfer ID, not that it has settled.
    pub status: String,
    /// Lifecycle flow ID of the transfer, for
    /// `LifecycleService::get_flow`; its ledger settlement step names
    /// `transfer_id`. Empty when the server sent none.
    pub flow_id: String,
}

/// The outcome of a batch of internal transfers, from
/// [`crate::services::InternalTransfersService::batch_create`],
/// [`crate::services::InternalTransfersService::get_batch`] or
/// [`crate::services::InternalTransfersService::abandon_batch`].
///
/// A batch is all or nothing: every leg is credited, or no leg moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternalTransferBatchResult {
    /// Stable ID of the batch, for
    /// [`crate::services::InternalTransfersService::get_batch`]: a decimal
    /// string. Never empty for an `accepted` or `processing` batch, nor on a
    /// read; empty when the batch was refused before it was accepted for
    /// processing, and when its key was abandoned.
    pub request_id: String,
    /// `accepted` (every leg is `credited`), `processing` (the outcome is
    /// not known yet: the batch completes on its own, ending `accepted` or
    /// `refused`; follow it with `get_batch` or retry it with the same key
    /// and legs) or `refused` (nothing moved, and nothing will under this
    /// idempotency key; the legs that caused it carry `error_code`). A
    /// refusal is final for its key in every case: a retry with the same
    /// key and legs answers `refused` again, even once the leg would pass,
    /// and one with other legs is refused `IDEMPOTENCY_CONFLICT`. Fix the
    /// cause and submit under a new key. `abandoned`, which only
    /// `abandon_batch` and `get_batch_by_key` answer, means no batch was ever submitted under the
    /// idempotency key and none ever will be: nothing moved, `request_id` is
    /// empty and `legs` is empty.
    pub status: String,
    /// One result per leg, in request order.
    pub legs: Vec<InternalTransferBatchLegResult>,
    /// The 32-byte fingerprint of the create request stored with the batch
    /// ([`crate::codecs::internal_transfer_batch_request_hash`] of its legs).
    /// Only [`crate::services::InternalTransfersService::get_batch_by_key`]
    /// sets it, and not for an abandoned key; `None` otherwise.
    pub request_hash: Option<Vec<u8>>,
}

/// The destination the server resolved for a transfer leg
/// (`transfer.v1.ResolvedDestination`). Each field is empty when the server
/// sent none.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResolvedDestination {
    /// Public ID of the destination's main account.
    pub root_account_public_id: String,
    /// Public ID of the destination sub-account, when the destination is one.
    pub subaccount_public_id: String,
    /// The destination's smart account address.
    pub smart_account_address: String,
}

/// The state of one leg of a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternalTransferBatchLegResult {
    /// Zero-based position of the leg in the request.
    pub leg_index: u32,
    /// `credited` (the leg is credited to its destination; its batch is
    /// `accepted`), `processing` (the leg's outcome is its batch's, not known
    /// yet) or `not_moved` (the leg moved nothing: its batch was refused;
    /// `error_code` is set on the legs that caused the refusal).
    /// `UNKNOWN(<n>)` for a status this SDK does not know: treat it as not
    /// known yet.
    pub status: String,
    /// Stable transfer ID of the leg, `xfr_` and the base58 of the unsigned
    /// 128-bit ID. Never empty for a
    /// `credited` or `processing` leg; it names the leg in the transfer
    /// history.
    pub transfer_id: String,
    /// Lifecycle flow ID of the leg, readable by its sender and its
    /// recipient with `LifecycleService::get_account_flow`. Never empty for
    /// a `credited` leg; empty otherwise.
    pub flow_id: String,
    /// Credit time in nanoseconds since the Unix epoch (server time). Never
    /// 0 for a `credited` leg, which also always carries its asset code and
    /// destination; 0 otherwise.
    pub credited_at_ts_ns: u64,
    /// The leg's asset, echoed.
    pub asset_id: u32,
    /// Resolved asset code, set once the leg passed its checks.
    pub asset_code: String,
    /// The leg's amount, echoed, exact at 18 decimals; `None` when the
    /// server sent none.
    pub quantity: Option<AssetAmount>,
    /// The destination the server resolved for the leg, set once the leg
    /// passed its checks; `None` when the server sent none.
    pub destination: Option<ResolvedDestination>,
    /// Why the leg caused its batch's refusal: the `transfer.v1.ErrorCode`
    /// as a lowercase label without its `ERROR_CODE_` prefix, such as
    /// `insufficient_funds`; `UNKNOWN_ERROR_CODE(<n>)` for a code this SDK
    /// does not know. `None` for every other leg.
    pub error_code: Option<String>,
    /// Human-readable description of `error_code`.
    pub error_message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepositAddress {
    pub chain_id: u32,
    pub deposit_address: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepositAddressesList {
    pub addresses: Vec<DepositAddress>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithdrawIntentResult {
    pub intent_id: String,
    pub status: String,
    pub flow_id: String,
}

/// User-safe outcome of [`crate::services::WithdrawService::validate_destination`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WithdrawDestinationValidation {
    pub valid: bool,
    pub code: String,
    pub message: String,
    pub canonical_destination_address: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApiKeySummary {
    pub key_id: String,
    pub label: String,
    /// User-chosen icon or emoji for display, as sent (at most 32
    /// characters); empty when unset.
    pub icon: String,
    /// User-chosen color token for display, as sent (at most 32
    /// characters); empty when unset.
    pub color: String,
    /// Read-only label of who created the key, such as a username or
    /// account label; empty when the server sends none.
    pub created_by_actor: String,
    pub status: String,
    pub public_key_ed25519: String,
    /// Public ID of the sub-account the key is scoped to; empty for a key of
    /// the main account.
    pub subaccount_id: String,
    /// Public ID of the API policy attached to the key, as
    /// [`crate::models::ApiPolicy::policy_id`]; empty when none is attached,
    /// and then the key has no permissions.
    pub policy_id: String,
    /// CIDR allowlist of the addresses the key may be used from, as sent;
    /// empty means no IP restriction.
    pub ip_whitelist: Vec<String>,
    pub created_at: Option<Timestamp>,
    pub last_used_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    /// Exact UTC time after which the key cannot authenticate, whatever its
    /// status; `None` when it does not expire.
    pub expires_at: Option<Timestamp>,
    /// Monotonic resource revision for conditional updates.
    pub revision: u64,
    /// What the key is for: `"STANDARD"` for a key the user created,
    /// `"ASSISTANT"` for a key the user set up for the Polyester assistant
    /// (listed and revoked like any key), `"ADMIN_KEY"` for an elevated
    /// key that manages the account's other keys and its sub-accounts'
    /// policies (show it as elevated) and `"STRATEGY_BOT"` for the key a
    /// strategy bot trades with on its own sub-account; empty when the server
    /// names none, and `"UNKNOWN(n)"` for a purpose this SDK version does not
    /// know. Existing keys read `"STANDARD"`. A strategy bot manages its key
    /// until its access ends: changing, deleting or re-binding the key, or
    /// its policy, is refused with
    /// [`crate::errors::auth_codes::STRATEGY_BOT_MANAGED`], so offer no edit
    /// for it.
    pub purpose: String,
    /// Public ID of the strategy bot a `"STRATEGY_BOT"` key trades for; empty
    /// for every other key.
    pub strategy_bot_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApiKeysList {
    pub keys: Vec<ApiKeySummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAccount {
    pub account_id: String,
    pub username: String,
    pub smart_account_address: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAccountsList {
    pub accounts: Vec<ResolvedAccount>,
}

#[cfg(test)]
mod tests {

    /// A fill's fees as exact decimals in `fee_asset`: the trading fee
    /// signed, positive for a charge and negative for a rebate, and the
    /// integrator fee apart, never negative. Every one of the 128 magnitude
    /// bits is kept, so no read fill is refused for its fee.
    #[test]
    fn user_trade_fees_are_signed_exact_and_never_fail_a_read() {
        let max = u128::MAX.to_string();
        let trade = |fee: &str, rebate: bool, integrator: &str| super::UserTrade {
            symbol_id: 1,
            match_id: "1".into(),
            order_id: "ord_1".into(),
            side: "buy".into(),
            liquidity: String::new(),
            price: None,
            qty: None,
            fee_amount_e18: fee.into(),
            fee_asset: "quote".into(),
            referral_share_amount_e18: "0".into(),
            ts_ns: String::new(),
            fee_is_rebate: rebate,
            lineage: None,
            integrator_id: None,
            integrator_fee_amount_e18: integrator.into(),
        };
        let fees = |t: super::UserTrade| (t.signed_fee(), t.integrator_fee());
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(
            fees(trade("95123450000000000", false, "1000000000000000")),
            (some("0.09512345"), some("0.001"))
        );
        assert_eq!(
            fees(trade("95123450000000000", true, "0")),
            (some("-0.09512345"), some("0"))
        );
        // A zero rebate is a plain zero.
        assert_eq!(fees(trade("0", true, "0")), (some("0"), some("0")));
        // Past 2^127: the whole magnitude, never an error.
        assert_eq!(
            fees(trade(&max, true, &max)),
            (
                some("-340282366920938463463.374607431768211455"),
                some("340282366920938463463.374607431768211455")
            )
        );
        // Not an unsigned integer, as on a UserTrade not read from the API.
        assert_eq!(fees(trade("", false, "-1")), (None, None));
    }
    use crate::codecs::decode::{decode_qty_scaled_allow_zero, order_from_proto};
    use crate::proto::orders::v1::Order as ProtoOrder;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    /// A quote-sized buy with notional 3e-21 quote at `base_scale`, a
    /// 0.000001 quote fee, and a budget of 1 at quote scale 6.
    fn quote_buy(base_scale: u32) -> super::Order {
        super::Order {
            fee_asset: Some("quote".into()),
            cum_notional: format!("3{}", "0".repeat(base_scale as usize + 9 - 21)),
            submitted_max_quote_debit_scaled: Some(1_000_000),
            fee_total: Some(super::OrderFeeTotal {
                amount_e18: "1000000000000".into(),
                is_rebate: false,
                qty: Some(decode_qty_scaled_allow_zero(1500, None, None, None, "test").unwrap()),
            }),
            cum_qty: Some(decode_qty_scaled_allow_zero(1500, None, None, None, "test").unwrap()),
            ..order_from_proto(&ProtoOrder {
                order_id: 1,
                ..Default::default()
            })
            .unwrap()
        }
    }

    #[test]
    fn execution_totals_at_every_catalog_base_scale() {
        let dec = |s: &str| Decimal::from_str(s).unwrap();
        for scale in [12, 27, 28, 30, 36] {
            let order = quote_buy(scale);
            assert_eq!(
                order.cum_quote(scale),
                Some(dec("0.000000000000000000003")),
                "{scale}"
            );
            assert_eq!(
                order.quote_used(scale),
                Some(dec("0.000001000000000000003")),
                "{scale}"
            );
            assert_eq!(
                order.quote_unspent(scale, 6),
                Some(dec("0.999998999999999999997")),
                "{scale}"
            );
        }
    }
}
