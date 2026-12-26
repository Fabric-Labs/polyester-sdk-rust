//! Trigger SDK models (Go `models` parity).

use super::{CreateOrderType, CreateSide, CreateTimeInForce, FeeAsset, LadderSizeDistribution};
use crate::models::SubAccountScope;
use crate::types::{AssetAmount, Price, Quantity};
use buffa_types::google::protobuf::Timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateTriggerType {
    StopLoss,
    TakeProfit,
    TrailingStop,
    Twap,
    Ladder,
    /// Percent of volume: buys or sells `qty` by trading a share of the
    /// market's traded volume, never at a price worse than `limit_price`,
    /// until it is filled, canceled or its duration ends.
    Pov,
}

/// Typed create-trigger params.
///
/// Fields may be added in minor releases, so code outside this crate builds it
/// with a constructor and sets fields afterwards instead of a struct literal.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct CreateTriggerParams {
    pub symbol: String,
    pub trigger_type: CreateTriggerType,
    pub side: CreateSide,
    pub order_type: CreateOrderType,
    pub qty: Quantity,
    pub trigger_price: Option<Price>,
    /// Limit price of a limit child. For a [`CreateTriggerType::TrailingStop`]
    /// with side BUY it is required and is the maximum price: the most the
    /// child pays per unit, at least the activation price (or the last trade
    /// price when no activation price is set). Must be `None` for a SELL
    /// trailing stop. Fixed at create.
    pub limit_price: Option<Price>,
    /// Price a stop-loss, take-profit or trailing stop watches, with the
    /// labels trigger reads use: `last`, `index` or `mark`. `None` or empty
    /// watches the last trade price. Fixed at create. Rejected for TWAP,
    /// ladder and POV triggers.
    pub trigger_price_source: Option<String>,
    pub time_in_force: Option<CreateTimeInForce>,
    pub subaccount_id: SubAccountScope,
    /// Stable identity for this logical trigger. Persist and reuse it on retries.
    /// 1 to 36 bytes of UTF-8 without NUL (U+0000), sent exactly as given; an
    /// empty or longer ID, or one with NUL, is refused before sending with
    /// `ERROR_CODE_CLIENT_TRIGGER_ID_INVALID`.
    pub client_trigger_id: String,
    pub post_only: bool,
    pub activation_price: Option<Price>,
    /// Trailing distance as a price delta in 1e-9 quote-unit ticks, the scale
    /// of every price tick: on BTC-USDT, 50 USDT is `50_000_000_000` and
    /// 0.5 USDT is `500_000_000` (`Price::from_decimal_str("0.5", None)?.as_ticks()`).
    /// It is not a count of the pair's tick size.
    pub trailing_distance_ticks: Option<i64>,
    /// Trailing distance in basis points of the price: 1 to 9999 for a SELL
    /// trailing stop (100% would put its trigger price at zero), 1 to 10000
    /// for a BUY. Another value is refused before sending with
    /// `ERROR_CODE_TRAILING_DISTANCE_INVALID`.
    pub trailing_distance_bps: Option<i32>,
    /// Slippage cap (at most one of ticks or bps) for a trailing stop, a
    /// TWAP market slice, or a stop-loss / take-profit market child. Without
    /// one, a market child uses the pair's default market slippage. Rejected
    /// for a stop-loss / take-profit limit child.
    pub max_slippage_ticks: Option<i64>,
    pub max_slippage_bps: Option<i32>,
    /// Required for a TWAP: at least 1000.
    pub twap_duration_ms: Option<i64>,
    /// Required for a TWAP: at least 100, and no longer than the duration.
    pub twap_slice_interval_ms: Option<i64>,
    /// A TWAP only: `Some(true)` starts each slice at a random time within
    /// its own interval; slices still run in order, one per interval. Left
    /// out, slices start on the interval.
    pub twap_jitter_enabled: Option<bool>,
    /// A TWAP only: varies each slice's size around the even slice by up to
    /// this many basis points of it, in whole lots of the pair's step size,
    /// keeping the total quantity. 0 to 2000 (20%); another value is refused
    /// before sending with `ERROR_CODE_TWAP_SIZE_VARIANCE_INVALID`, after the
    /// duration and interval. Left out or 0, slices are even.
    pub twap_slice_size_variance_bps: Option<i32>,
    /// A ladder's lowest price, for a ladder priced by range: with
    /// `ladder_price_max` and `ladder_levels`, and without `ladder_prices`.
    /// Both bounds must be on the pair's tick size.
    pub ladder_price_min: Option<Price>,
    /// A ladder's highest price, for a ladder priced by range.
    pub ladder_price_max: Option<Price>,
    /// A range ladder's number of orders, both bounds included: 2 to 100.
    /// The range must hold at least `ladder_levels - 1` of the pair's ticks.
    pub ladder_levels: Option<i32>,
    /// A ladder's individual prices, one order each: 2 to 100 positive
    /// prices on the pair's tick size, increasing strictly. Set either this
    /// or the range (`ladder_price_min`, `ladder_price_max`,
    /// `ladder_levels`), not both.
    pub ladder_prices: Option<Vec<Price>>,
    /// Required for a ladder: how its quantity splits over its levels.
    /// Preview the split with
    /// [`crate::catalogs::Manager::preview_ladder`] before sending.
    pub ladder_distribution: Option<LadderSizeDistribution>,
    /// Required for a POV: the target share of the market's traded volume, in
    /// basis points, from 100 (1%) to 5000 (50%). Another value is refused
    /// before sending with `ERROR_CODE_POV_RATE_INVALID`.
    pub pov_participation_rate_bps: Option<i32>,
    /// Required for a POV: how long it trades, in milliseconds from its
    /// creation, from 60000 (1 minute) to 86400000 (24 hours). Another value
    /// is refused before sending with `ERROR_CODE_POV_DURATION_INVALID`.
    pub pov_duration_ms: Option<i64>,
    /// Fee asset. `base` is valid only for BUY child orders.
    pub fee_asset: Option<FeeAsset>,
    /// Self-trade prevention mode of the trigger's orders: `expire_taker`,
    /// `expire_maker`, `expire_both` or `decrement`, in any case; `None`
    /// uses the server default, `expire_maker`. Another label is refused
    /// before sending with `ERROR_CODE_INVALID_STP_MODE`
    /// ([`crate::Error::Api`]).
    pub self_trade_prevention_mode: Option<String>,
}

/// Typed modify-trigger params.
///
/// Omitted `activation_price` / `max_slippage_*` preserve the current values.
/// Send an explicit zero (`Price::from_ticks(0, None)` or `Some(0)`) to clear
/// an existing activation price or maximum-slippage cap.
impl CreateTriggerParams {
    /// Params with only the required fields set; assign the type's optional
    /// fields (`trigger_price`, `limit_price`, trailing distance, TWAP,
    /// ladder or POV settings, …) afterwards.
    pub fn new(
        symbol: impl Into<String>,
        trigger_type: CreateTriggerType,
        side: CreateSide,
        order_type: CreateOrderType,
        qty: Quantity,
    ) -> Self {
        Self {
            symbol: symbol.into(),
            trigger_type,
            side,
            order_type,
            qty,
            trigger_price: None,
            limit_price: None,
            trigger_price_source: None,
            time_in_force: None,
            subaccount_id: SubAccountScope::Default,
            client_trigger_id: String::new(),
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
}

#[derive(Debug, Clone)]
pub struct ModifyTriggerParams {
    pub trigger_id: String,
    pub subaccount_id: SubAccountScope,
    /// Display symbol; resolved to Connect `symbol_id`. Mutually exclusive with [`Self::symbol_id`].
    /// Optional: leave both out to target the trigger's own market. An API
    /// key restricted to some markets must name it.
    pub symbol: Option<String>,
    /// Connect `symbol_id`. Mutually exclusive with [`Self::symbol`].
    pub symbol_id: Option<u32>,
    pub trigger_price: Option<Price>,
    pub activation_price: Option<Price>,
    /// New trailing distance as a price delta in 1e-9 quote-unit ticks, as on
    /// [`CreateTriggerParams::trailing_distance_ticks`].
    pub trailing_distance_ticks: Option<i64>,
    /// New trailing distance in basis points of the price, 1 to 10000 here:
    /// the patch carries no side, so the SDK does not check it against the
    /// trigger's. A SELL trailing stop takes at most 9999, and the server
    /// refuses 10000 for one with `ERROR_CODE_TRAILING_DISTANCE_INVALID`.
    pub trailing_distance_bps: Option<i32>,
    /// Slippage cap of a trailing stop, or of a stop-loss or take-profit with
    /// a market child. `max_slippage_bps` is any value from 0 here, as the
    /// contract takes it; only a negative value is refused before sending.
    /// The patch names no side or type, so the server decides: a buy
    /// stop-loss or take-profit market child takes up to 10000, as at
    /// creation; a trailing stop and a sell one answer `MAX_SLIPPAGE_INVALID`
    /// for 10000; above 10000 a trailing stop answers `MAX_SLIPPAGE_INVALID`
    /// and a stop-loss or take-profit `SLIPPAGE_BPS_INVALID`. Zero clears the
    /// cap; a cleared cap on a market child falls back to the pair's default
    /// market slippage.
    pub max_slippage_ticks: Option<i64>,
    pub max_slippage_bps: Option<i32>,
}

/// Typed resume-trigger params. Connect requires `symbol_id`.
#[derive(Debug, Clone)]
pub struct ResumeTriggerParams {
    pub trigger_id: String,
    pub subaccount_id: SubAccountScope,
    /// Display symbol; resolved to Connect `symbol_id`. Mutually exclusive with [`Self::symbol_id`].
    /// Optional: leave both out to target the trigger's own market. An API
    /// key restricted to some markets must name it.
    pub symbol: Option<String>,
    /// Connect `symbol_id`. Mutually exclusive with [`Self::symbol`].
    pub symbol_id: Option<u32>,
}

/// One leg of an OCO: the price that triggers it and the order it then places
/// for the OCO's whole remaining quantity.
///
/// Fields may be added in minor releases, so code outside this crate builds it
/// with [`Self::market`] or [`Self::limit`] and sets fields afterwards instead
/// of a struct literal.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct OcoLegParams {
    /// Price that triggers the leg.
    pub trigger_price: Price,
    /// The order the leg places: [`CreateOrderType::Market`] places a market
    /// order (IOC), [`CreateOrderType::Limit`] a resting limit order (GTC) at
    /// [`Self::limit_price`].
    pub order_type: CreateOrderType,
    /// Limit price of a limit leg's order. Required for a limit leg; must be
    /// `None` for a market leg.
    pub limit_price: Option<Price>,
    /// Price the leg watches, with the labels trigger reads use: `last` or
    /// `index`, in any case. `None` or empty watches the last trade price. On
    /// a market without an index price, an `index` OCO is rejected on both
    /// legs by the server. The contract does not support `mark` on an OCO, so
    /// it is refused before sending with
    /// `ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED` ([`crate::Error::Api`]),
    /// as is any other label.
    pub trigger_price_source: Option<String>,
}

impl OcoLegParams {
    /// A leg that places a market order (IOC) when `trigger_price` is reached.
    pub fn market(trigger_price: Price) -> Self {
        Self {
            trigger_price,
            order_type: CreateOrderType::Market,
            limit_price: None,
            trigger_price_source: None,
        }
    }

    /// A leg that places a resting limit order (GTC) at `limit_price` when
    /// `trigger_price` is reached.
    pub fn limit(trigger_price: Price, limit_price: Price) -> Self {
        Self {
            trigger_price,
            order_type: CreateOrderType::Limit,
            limit_price: Some(limit_price),
            trigger_price_source: None,
        }
    }
}

/// The most orders one leg of an OCO places. When a leg's fourth order ends
/// with quantity still left, that leg ends FAILED with reason
/// `LEG_CHILD_LIMIT` instead of placing another, and the other leg keeps
/// protecting the rest. A fire the exchange refused placed no order and does
/// not count.
pub const OCO_LEG_MAX_ORDERS: u32 = 4;

/// Typed create-OCO params: a one-cancels-the-other pair of a take-profit and
/// a stop-loss over a quantity the account already holds.
///
/// Both legs trade `side` for `qty`, which is reserved once, when the OCO is
/// created, and shared by both legs. A SELL OCO protects a held base
/// position: its take-profit triggers above the last price and its stop-loss
/// below it. A BUY OCO buys with held quote: its take-profit triggers below
/// the last price and its stop-loss above it. The first leg to reach its
/// trigger price places its order for the OCO's remaining quantity; when the
/// whole quantity has traded, the other leg ends canceled. Cancelling either
/// leg, or the OCO with `triggers.cancel_oco_by_id`, cancels both.
///
/// Fields may be added in minor releases, so code outside this crate builds it
/// with [`Self::new`] and sets fields afterwards instead of a struct literal.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub struct CreateOcoParams {
    pub symbol: String,
    /// The side both legs trade.
    pub side: CreateSide,
    /// Quantity both legs trade; a multiple of the pair's quantity step.
    pub qty: Quantity,
    /// Stable identity for this logical OCO, unique per sub-account and pair
    /// among OCOs. Persist and reuse it on retries: while the OCO is active
    /// and for 90 seconds after both legs ended, a create with the identical
    /// params and the same ID returns the same OCO, and different params with
    /// the same ID are refused with `CONFLICT_DUPLICATE_CLIENT_TRIGGER_ID`.
    /// 1 to 36 ASCII letters, digits, `.`, `_`, `:`, `/` or `-`, the client
    /// order ID rule (`^[A-Za-z0-9._:/-]{1,36}$`), sent exactly as given
    /// (never trimmed), so [`ListTriggersOpts::client_list_id`] finds the
    /// OCO with the same string. Any other ID, including one with spaces or
    /// non-ASCII characters, is refused with [`crate::Error::Validation`]
    /// before sending.
    pub client_list_id: String,
    /// The take-profit leg. The server requires its trigger price to be above
    /// the stop-loss's for a SELL OCO and below it for a BUY OCO.
    pub take_profit: OcoLegParams,
    /// The stop-loss leg.
    pub stop_loss: OcoLegParams,
    pub subaccount_id: SubAccountScope,
    /// `expire_taker`, `expire_maker` or `expire_both`, in any case; `None`
    /// uses the server default, `expire_maker`. The contract does not support
    /// `decrement` on an OCO, so it is refused before sending with
    /// `ERROR_CODE_STP_MODE_NOT_ALLOWED`, and any other label with
    /// `ERROR_CODE_INVALID_STP_MODE` ([`crate::Error::Api`]).
    pub self_trade_prevention_mode: Option<String>,
}

impl CreateOcoParams {
    /// Params with only the required fields set; assign `client_list_id` and
    /// the optional fields afterwards.
    pub fn new(
        symbol: impl Into<String>,
        side: CreateSide,
        qty: Quantity,
        take_profit: OcoLegParams,
        stop_loss: OcoLegParams,
    ) -> Self {
        Self {
            symbol: symbol.into(),
            side,
            qty,
            client_list_id: String::new(),
            take_profit,
            stop_loss,
            subaccount_id: SubAccountScope::Default,
            self_trade_prevention_mode: None,
        }
    }
}

/// Valid trigger status filter / response labels, spelled as the contract
/// and trigger events spell them (`canceled`).
pub const TRIGGER_STATUS_VALUES: &[&str] = &[
    "created",
    "armed",
    "running",
    "completed",
    "canceled",
    "failed",
    "paused",
];

/// Typed list-triggers options.
#[derive(Debug, Clone, Default)]
pub struct ListTriggersOpts {
    pub symbol: Option<String>,
    pub symbol_id: Option<u32>,
    /// Status filter labels (`created`, `armed`, …). Unknown values are rejected.
    pub status: Vec<String>,
    /// Omitted or `Some(0)` uses the server default; at most 1000.
    pub limit: Option<u32>,
    pub page_token: Option<String>,
    pub subaccount_id: SubAccountScope,
    /// Only triggers of this type (the contract's `trigger_type` filter).
    /// `None` lists every type.
    pub trigger_type: Option<CreateTriggerType>,
    /// Only the triggers attached to this order (the contract's
    /// `parent_order_id` filter), as order reads and
    /// [`Trigger::parent_order_id`] spell it: `ord_` and the base58 ID. Any
    /// other spelling, or one that names order 0, is refused before sending.
    /// `None` lists standalone and attached triggers alike.
    pub parent_order_id: Option<String>,
    /// Only the take-profit and stop-loss of this OCO (the contract's
    /// `order_list_id` filter), as `CreateOcoResult::order_list_id` and
    /// [`Trigger::order_list_id`] spell it: `ol_` and the base58 ID. Any
    /// other spelling, or one that names 0, is refused before sending. `None` lists
    /// every trigger.
    pub order_list_id: Option<String>,
    /// Only the take-profit and stop-loss of the OCO created with this
    /// `client_list_id` (the contract's `client_list_id` filter), sent exactly
    /// as given, never trimmed: pass the key the create used. Use it to learn
    /// whether a create whose outcome is unknown made the OCO. It follows
    /// the rule of [`CreateOcoParams::client_list_id`]; any other ID is
    /// refused with [`crate::Error::Validation`] before sending. `None` lists
    /// every trigger.
    pub client_list_id: Option<String>,
    /// Only the triggers created with this `client_trigger_id` (the
    /// contract's `client_trigger_id` filter), running or ended, newest
    /// first, sent exactly as given, never trimmed: pass the ID the create
    /// used. Use it to find the trigger of a create that failed with
    /// `ERROR_CODE_TRIGGER_CREATE_OUTCOME_UNKNOWN`. An ID is unique per
    /// sub-account, pair and trigger type only while its trigger is active
    /// and for 90 seconds after it ends, so it can match several triggers:
    /// add `symbol` and `trigger_type` to keep one ID's scope. An empty
    /// result does not prove a create in flight failed. It follows the
    /// create's rule, 1 to 36 bytes of UTF-8 without NUL (U+0000); another ID
    /// is refused with `ERROR_CODE_CLIENT_TRIGGER_ID_INVALID` before sending.
    /// An OCO's legs have no client trigger ID: find them by
    /// `client_list_id`. `None` lists every trigger.
    pub client_trigger_id: Option<String>,
}

/// Typed options for [`crate::services::TriggersService::list_events_by_id`].
#[derive(Debug, Clone, Default)]
pub struct ListTriggerEventsOpts {
    /// The sub-account the trigger belongs to (see [`crate::models::SubAccountScope`]).
    pub subaccount_id: SubAccountScope,
    /// Omitted or `Some(0)` uses the server default; at most 1000.
    pub limit: Option<u32>,
    /// Only events of this type: `fired`, `canceled`, `updated`, `failed`,
    /// `activated`, `armed`, `fire_refused` or `exit_modified`. Another label
    /// is refused with [`crate::Error::Validation`] before sending. `None`
    /// lists every type.
    pub event_type: Option<String>,
    pub page_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerStopDetails {
    pub trigger_price: Option<Price>,
    pub trigger_price_source: String,
    pub trigger_direction: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerTrailingDetails {
    /// Trailing distance in quote units, decoded from 1e-9 quote-unit ticks
    /// like every price.
    pub trailing_distance: Option<Price>,
    pub trailing_distance_bps: i32,
    pub activation_price: Option<Price>,
    /// Highest price seen, for a SELL trailing stop.
    pub peak_price: Option<Price>,
    /// Lowest price seen, for a BUY trailing stop.
    pub trough_price: Option<Price>,
    /// Current trigger threshold. It moves with the peak or trough, and is
    /// `None` until the trailing stop is armed.
    pub trigger_price: Option<Price>,
    pub max_slippage: Option<Price>,
    pub max_slippage_bps: i32,
    pub trigger_price_source: String,
    pub trigger_direction: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerTwapDetails {
    pub twap_duration_ms: i64,
    pub twap_slice_interval_ms: i64,
    pub slice_idx: i32,
    pub slice_count: i32,
    pub executed_qty: Option<Quantity>,
    /// Whether each slice starts at a random time within its interval, from
    /// the TWAP's configuration (`Trigger.twap`).
    pub jitter_enabled: bool,
    /// How far each slice's size may vary around the even slice, in basis
    /// points of it (0 for even slices), from the TWAP's configuration.
    pub slice_size_variance_bps: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerLadderDetails {
    /// The lowest level's price.
    pub ladder_price_min: Option<Price>,
    /// The highest level's price.
    pub ladder_price_max: Option<Price>,
    /// Number of levels (orders) of the ladder.
    pub ladder_levels: i32,
    /// How the quantity splits over the levels: `even`, `linear_increasing`,
    /// `linear_decreasing`, `exponential` or `custom`, `UNKNOWN(<n>)` for a
    /// distribution this SDK does not name, empty when the read carries
    /// none. The ratio and weights are not read back: keep the create's
    /// [`CreateTriggerParams::ladder_distribution`] to know them.
    pub ladder_distribution: String,
    /// True for a ladder created with individual prices
    /// ([`CreateTriggerParams::ladder_prices`]). Read the child orders for
    /// each level's price and quantity.
    pub custom_prices: bool,
    pub executed_levels: i32,
    pub executed_qty: Option<Quantity>,
    /// Child orders the ladder requested, one per level.
    pub requested_levels: i32,
    /// Child orders placed on the book, open ones included.
    pub placed_levels: i32,
    /// Child orders rejected before they were placed.
    pub rejected_levels: i32,
    /// Placed child orders canceled or expired, partly filled or not; when
    /// the ladder ends, its open child orders count here. A placed child
    /// order rejected after a partial fill counts as neither rejected nor
    /// canceled.
    pub canceled_levels: i32,
    /// How placement went once the ladder has ended: `all_admitted`,
    /// `mixed_rejections` (some levels placed, the others rejected before
    /// any fill) or `all_children_rejected` (the ladder placed nothing);
    /// `UNKNOWN(<n>)` for an outcome this SDK does not name. `None` while the
    /// ladder runs, and for a ladder refused at its creation.
    pub outcome: Option<String>,
}

/// A POV's settings and its progress so far.
#[derive(Debug, Clone, PartialEq)]
pub struct TriggerPovDetails {
    /// Target share of the market's traded volume, in basis points (from the
    /// trigger's configuration; 0 when the read carries none).
    pub pov_participation_rate_bps: i32,
    /// Duration in milliseconds from the POV's creation (from the trigger's
    /// configuration; 0 when the read carries none).
    pub pov_duration_ms: i64,
    /// Base quantity its slices filled so far; `None` until one fills. Kept
    /// when the POV ends. A slice that would leave less than the market's
    /// smallest order takes the whole remainder, so this can pass the target
    /// share by less than one smallest order; a POV left with less than one
    /// smallest order completes with that remainder unfilled. Compare it with
    /// the trigger's quantity to see how much filled.
    pub executed_qty: Option<Quantity>,
    /// Exact traded volume the POV counted since its creation, an unsigned
    /// 128-bit integer as a decimal string (it can pass 64 bits), in base
    /// quantity scaled by the pair's `base_quantity_scale`, like
    /// [`Self::executed_qty`]'s scaled value. `"0"` when none was counted.
    pub eligible_volume_scaled: String,
    /// Number of slices the POV placed.
    pub slices_placed: i32,
    /// True while the market's last eligible price is beyond the limit:
    /// above it for a BUY, below it for a SELL. The POV places no slice and
    /// counts no volume meanwhile.
    pub beyond_limit: bool,
    /// When the POV's duration ends: its creation plus its duration. `None`
    /// when the read carries none.
    pub expires_at: Option<Timestamp>,
}

impl TriggerPovDetails {
    /// The POV's participation so far, `executed / (executed + eligible)`,
    /// from the exact scaled quantities: 0.1 is 10% of the volume. `None`
    /// while both are zero. It is not the target slice of the next fill.
    pub fn participation(&self) -> Option<f64> {
        let executed =
            u128::try_from(self.executed_qty.as_ref().map_or(0, Quantity::as_scaled)).ok()?;
        let eligible: u128 = self.eligible_volume_scaled.parse().ok()?;
        match executed.checked_add(eligible) {
            Some(0) => None,
            Some(total) => Some(executed as f64 / total as f64),
            // A sum past u128 is far beyond an f64's precision anyway.
            None => Some(executed as f64 / (executed as f64 + eligible as f64)),
        }
    }
}

/// A trigger's type-specific settings and progress.
///
/// It is not `Eq`: a POV's [`TriggerPovDetails::expires_at`] is a
/// [`Timestamp`], which is only `PartialEq`.
#[derive(Debug, Clone, PartialEq)]
pub enum TriggerDetails {
    Stop(TriggerStopDetails),
    Trailing(TriggerTrailingDetails),
    Twap(TriggerTwapDetails),
    Ladder(TriggerLadderDetails),
    Pov(TriggerPovDetails),
}

impl TriggerDetails {
    /// A POV's participation so far ([`TriggerPovDetails::participation`]);
    /// `None` for any other trigger type.
    pub fn participation(&self) -> Option<f64> {
        match self {
            Self::Pov(pov) => pov.participation(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Trigger {
    pub trigger_id: String,
    pub subaccount_id: String,
    pub symbol_id: u32,
    pub symbol: String,
    pub trigger_type: String,
    pub status: String,
    pub parent_order_id: Option<String>,
    /// Public ID of the OCO this take-profit or stop-loss belongs to: both
    /// triggers of an OCO created with `triggers.create_oco` carry it, and
    /// neither has a parent order. `None` for any other trigger.
    pub order_list_id: Option<String>,
    /// The `client_list_id` of the OCO this take-profit or stop-loss belongs
    /// to, as given to `triggers.create_oco`; both triggers of the OCO carry
    /// it. Empty for any other trigger.
    pub client_list_id: String,
    pub side: String,
    pub order_type: String,
    pub time_in_force: String,
    pub qty: Option<Quantity>,
    /// Child limit price; for a BUY trailing stop, its maximum price; for a
    /// POV, the price its slices never trade beyond.
    pub limit_price: Option<Price>,
    pub fee_asset: String,
    /// `expire_taker`, `expire_maker`, `expire_both` or `decrement`, empty
    /// when unset, or `UNKNOWN(<number>)` for a mode this SDK does not know.
    pub self_trade_prevention_mode: String,
    pub post_only: bool,
    /// Convenience: stop-trigger price when details are `Stop`.
    pub trigger_price: Option<Price>,
    /// Slippage cap configured on a stop-loss or take-profit market child,
    /// on a trailing stop, or on each slice of a market TWAP, in the variant
    /// it was set in (ticks or bps); `None` when none is set (a market child
    /// or TWAP slice then uses the pair's default market slippage).
    pub max_slippage: Option<super::MaxSlippage>,
    pub client_trigger_id: String,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub armed_at: Option<Timestamp>,
    pub completed_at: Option<Timestamp>,
    /// Proto `terminal_reason.cancel_reason`. Empty when unset or unspecified.
    pub cancel_reason: String,
    /// Proto `terminal_reason.failure_reason`. Empty when unset or unspecified.
    pub failure_reason: String,
    pub details: Option<TriggerDetails>,
    /// State version: 1 for the trigger's first state, higher for every later
    /// state change. Reads and realtime updates carry the same version for
    /// the same state; keep the copy with the highest version and ignore one
    /// whose version is not higher than the one you hold, but take `hold` from
    /// the latest read, whatever its version. `None` from a server that
    /// predates trigger versions.
    pub version: Option<u32>,
    /// What the trigger itself holds of the trading balance at the time of the
    /// read. `triggers.get` and `triggers.list` set it while the trigger is
    /// live. `None` once the trigger ended, in realtime trigger updates (there
    /// it means not reported, not zero), and from a server that predates it.
    pub hold: Option<TriggerHold>,
    /// Why the latest fire was refused while the trigger stays live, with the
    /// `failure_reason` labels: for example `exit_price_out_of_bounds` or
    /// `exit_margin_insufficient`, for which the trigger waits and tries again.
    /// A ladder shows its last refused level's reason while its other levels
    /// work. Empty after the next accepted fire and once the trigger ended:
    /// read `status` to know whether it ended.
    pub fire_refusal_reason: String,
}

/// The part of the account's reserved trading balance a trigger holds itself.
///
/// Triggers that protect one position share one hold: the two triggers of an
/// OCO (the same [`Trigger::order_list_id`]) and the triggers attached to one
/// order (the same [`Trigger::parent_order_id`]). Each shows the whole amount,
/// so count it once.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TriggerHold {
    /// The held asset: the pair's base asset for a sell trigger, its quote
    /// asset for a buy trigger.
    pub asset_id: u32,
    /// The amount held, exact at the 18-decimal ledger scale, fees included
    /// where the hold covers them. It leaves out what the orders the trigger
    /// placed hold. Zero for a TWAP, a ladder, and the sell triggers attached
    /// to a buy order until its first fill settles; it can be zero while an
    /// exit order the trigger or its pair placed is working.
    pub amount: AssetAmount,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TriggersList {
    pub triggers: Vec<Trigger>,
    pub total: usize,
    pub next_page_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerMutationResult {
    pub trigger_id: String,
    pub client_trigger_id: String,
    pub status: String,
    /// When a create's admission completed, in nanoseconds since the Unix
    /// epoch, as [`CreateOcoResult::accepted_ts_ns`]: the contract's
    /// `accepted_at_ts_ns`, or `accepted_at` when only that is sent; 0 when
    /// neither is, and for a cancel, pause, resume or modify.
    pub accepted_ts_ns: u64,
    /// The server time of a cancel, pause, resume or modify, in nanoseconds
    /// since the Unix epoch, as [`CancelAllTriggersResult::ts_ns`]: the
    /// contract's `ts_ns`, or `ts` when only that is sent; 0 when neither is,
    /// and for a create.
    pub ts_ns: u64,
    /// What the request would do, when it was sent with `dry_run`; `None`
    /// otherwise. A dry run changes nothing: its other outcome fields are
    /// then empty, and `status` reads `dry_run` where the call reports one.
    pub dry_run_result: Option<crate::models::DryRunResult>,
}

/// An OCO's creation: its quantity is reserved and both legs are created.
/// Read the legs' status and orders with the trigger reads and events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateOcoResult {
    /// Public ID of the OCO, which both legs carry.
    pub order_list_id: String,
    /// Echoed client OCO ID.
    pub client_list_id: String,
    /// Public trigger ID of the take-profit leg.
    pub take_profit_trigger_id: String,
    /// Public trigger ID of the stop-loss leg.
    pub stop_loss_trigger_id: String,
    /// When admission completed, in nanoseconds since the Unix epoch: the
    /// contract's `accepted_at_ts_ns`, or `accepted_at` when only that is
    /// sent; 0 when neither is.
    pub accepted_ts_ns: u64,
}

/// An OCO's cancellation: both legs end canceled and the OCO's reserved
/// quantity is released.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelOcoResult {
    /// Public ID of the canceled OCO.
    pub order_list_id: String,
    /// Both legs' status after the cancel, which is always `canceled`, or
    /// `dry_run` for a dry run.
    pub status: String,
    /// When the cancel was answered, in nanoseconds since the Unix epoch:
    /// `ts_ns`, or `ts` when only that is sent; 0 when neither is.
    pub ts_ns: u64,
    /// What the request would do, when it was sent with `dry_run`; `None`
    /// otherwise. A dry run changes nothing: its other outcome fields are
    /// then empty, and `status` reads `dry_run` where the call reports one.
    pub dry_run_result: Option<crate::models::DryRunResult>,
}

/// The outcome of one trigger of a batch cancel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCancelTriggersResultItem {
    /// `accepted`: the trigger's events report when it is canceled.
    /// `rejected`: `code` says why.
    pub status: String,
    /// The requested trigger's public ID.
    pub trigger_id: String,
    /// Rejection code, empty when accepted, named as [`crate::Error::Api`]'s
    /// `code` from `triggers.cancel` and every order path name it:
    /// `ERROR_CODE_TRIGGER_NOT_FOUND`: no trigger of the account has this ID.
    /// `ERROR_CODE_TRIGGER_STATUS_INVALID`: the trigger has already ended;
    /// treat it as done. `ERROR_CODE_RATE_LIMIT_EXCEEDED`,
    /// `ERROR_CODE_PAIR_BACKLOGGED` and `ERROR_CODE_TRIGGER_CONTROL_IN_PROGRESS`:
    /// retry the trigger in a new request with a new `request_id`. Other codes
    /// are those `triggers.cancel` returns, and `UNKNOWN_ERROR_CODE(<n>)` for a
    /// number this SDK does not know.
    pub code: String,
    /// Rate-limit guidance, when the item was rate limited.
    pub rate_limit: Option<super::RateLimitDetail>,
    /// Field violations a rejection names, in the order the server sent them;
    /// empty for an accepted item or a rejection that names no field.
    pub violations: Vec<super::OrderFieldViolation>,
}

/// Options for [`crate::services::TriggersService::cancel_all`]: which of the
/// account's triggers to cancel. Every filter left empty matches everything.
#[derive(Debug, Clone, Default)]
pub struct CancelAllTriggersOpts {
    /// The account whose triggers to cancel (see [`SubAccountScope`]).
    pub subaccount_id: SubAccountScope,
    /// Only the triggers of this market, such as `BTC-USDT`. Set at most one
    /// of `symbol`, `symbols` and `symbol_ids`; leave all three unset to
    /// match every market. A blank name is refused, never read as every
    /// market.
    pub symbol: Option<String>,
    /// Only the triggers of these markets; a blank entry is refused.
    pub symbols: Vec<String>,
    /// Only the triggers of these markets, by symbol ID; each positive.
    /// Duplicates are sent once; at most 100 markets.
    pub symbol_ids: Vec<u32>,
    /// Only the triggers whose orders trade on this side: a sell stop-loss
    /// matches `Sell`. `None` matches both sides.
    pub side: Option<CreateSide>,
    /// Only the triggers of these types, as [`Trigger`] reads report them.
    /// Duplicates are sent once. An order's attached
    /// take-profit, stop-loss and trailing legs end together, and so do an
    /// OCO's two legs: when one of them matches, all of them are canceled and
    /// counted.
    pub trigger_types: Vec<CreateTriggerType>,
    /// Return the number of matching triggers without canceling any.
    /// A dry run is always sent as JSON, whatever the client's
    /// [`crate::transport::WireFormat`].
    pub dry_run: bool,
    /// Idempotency key: 1 to 64 letters, digits, `.`, `_`, `:`, `/` or `-`.
    /// A supplied key is sent exactly as given, never trimmed or replaced;
    /// one that breaks the rule, a blank one included, is refused before
    /// sending. Generate it once per user action and keep it: a retry needs
    /// the same key and filters, and within two minutes returns the original
    /// count and cancels nothing again. When `None`, a key is generated, but
    /// it is not returned, so such a request cannot be retried safely: supply
    /// your own whenever a retry may follow. The same key with other filters
    /// is refused with `ERROR_CODE_CONFLICT_IDEMPOTENCY_KEY_REUSE`.
    pub request_id: Option<String>,
}

/// What a cancel-all of triggers matched.
///
/// It lists no trigger IDs: read the triggers again afterwards. Each
/// canceled trigger's final state arrives on the trigger events and reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelAllTriggersResult {
    /// `submitted`, or `dry_run` when nothing was canceled.
    pub status: String,
    /// The account's triggers that matched the filters when the request was
    /// first accepted, each canceled unless it was a dry run, linked legs
    /// included. A retry with the same `request_id` and filters returns the
    /// original count.
    pub matched_triggers: u32,
    /// When the server first accepted the request, in nanoseconds since the
    /// Unix epoch: `ts_ns`, or `ts` when only that is sent; 0 when neither
    /// is.
    pub ts_ns: u64,
}

/// Results of a batch trigger cancel, one per requested trigger, in request
/// order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCancelTriggersResult {
    pub results: Vec<BatchCancelTriggersResultItem>,
    pub accepted_count: u32,
    pub rejected_count: u32,
    /// The server time of the answer, in nanoseconds since the Unix epoch:
    /// `ts_ns`, or `ts` when only that is sent; 0 when neither is.
    pub ts_ns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerEvent {
    pub trigger_id: String,
    pub subaccount_id: String,
    pub symbol_id: u32,
    pub trigger_type: String,
    /// `fired`, `canceled`, `updated`, `failed`, `activated` (a trailing stop
    /// started tracking), `armed` (an attached take-profit, stop-loss or
    /// trailing stop started protecting its parent's filled quantity, once),
    /// `fire_refused` or `exit_modified` (the order a take-profit, stop-loss
    /// or trailing stop leg placed was amended or replaced and still works;
    /// `child_order_id` names the order working right after the change, and
    /// the leg keeps its status). A ladder has no event types of its own: read
    /// its status, `completed`, `canceled` or `failed`.
    pub event_type: String,
    pub ts_ns: String,
    /// The fire attempt the event names. A `fire_refused` event uses a
    /// `child_seq` of its own; the next attempt takes the next one. Two
    /// exceptions name an earlier attempt instead: with the
    /// `self_trade_prevented` reason, the child order self-trade prevention
    /// expired; on a ladder, a level the order book rejected when it arrived
    /// (for example `post_only_cross`), which follows that level's `fired`
    /// event with the same `child_seq` while the ladder keeps working its
    /// other levels. A ladder level whose `fired` is followed by a
    /// `fire_refused` of the same `child_seq` was not placed: do not count
    /// it.
    pub child_seq: i32,
    /// Child order the fire placed. Empty on a `fire_refused` event that
    /// placed no order.
    pub child_order_id: String,
    pub fire_price: Option<Price>,
    /// Proto `terminal_reason.cancel_reason`. Empty when unset or unspecified.
    pub cancel_reason: String,
    /// Proto `terminal_reason.failure_reason`. Empty when unset or unspecified.
    pub failure_reason: String,
    /// Why the fire attempt of a `fire_refused` event was refused while the
    /// trigger stayed live, as a failure reason label (`rate_limit_exceeded`,
    /// `account_repairing`, `market_halted`, `min_notional`, ...), or
    /// `UNKNOWN_TRIGGER_FAILURE_REASON(<n>)` for a reason this SDK does not
    /// know. Empty on every other event type.
    pub fire_refusal_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerEventsList {
    pub events: Vec<TriggerEvent>,
    pub next_page_token: String,
}
