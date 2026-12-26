//! Client for the trading WebSocket with Simple Binary Encoding (SBE): post-only
//! limit orders, cancels, modifications, batches and the cancel-all-after
//! dead-man switch, with the account's private order and execution events.
//!
//! [`connect`] opens a [`TradeSession`]. The upgrade request is signed with the
//! API key's Ed25519 key and, unless [`Config::cancel_on_disconnect`] is
//! `None`, opts into cancel-on-disconnect for the whole account
//! (`X-Cancel-On-Disconnect: ACCOUNT`), on every reconnect too until
//! [`TradeSender::disable_cancel_on_disconnect`] turns it off for every later
//! upgrade. The session subscribes to the
//! `executions`, `orders` and `marketResync` channels and sends no command
//! before the server confirms that subscription ([`TradeSession::ready`]). It
//! pings the server, and a ping or command left unanswered ends the
//! connection. It reconnects on its own; a new connection starts again at
//! `seq` 1, unarmed, with nothing in flight.
//!
//! [`TradeSession::split`] divides the session into a [`TradeSender`], which
//! any number of tasks clone to keep commands in flight, and the
//! [`TradeEvents`] one task drains; dropping the events half closes the
//! session. [`TradeSender::on`] pins commands to one connection, by the
//! number [`TradeSender::ready`] returns and the events carry: a
//! [`PinnedTradeSender`] writes them on that connection or refuses them as
//! [`NotSent::Stale`], never on a reconnect's replacement.
//!
//! Every write is answered by exactly one of:
//!
//! - its acknowledgement, the method's `Ok` value;
//! - [`TradeError::Rejected`]: the server refused it. A refusal whose code ends
//!   in `_OUTCOME_UNKNOWN`, a batch refused with `UNAVAILABLE`, or a batch
//!   create or batch cancel refused with `PAIR_BACKLOGGED`, `CELL_BACKLOGGED`
//!   or `SHARD_BACKLOGGED`, may have applied in part
//!   ([`Reject::outcome_unknown`]);
//! - [`TradeError::NotSent`]: refused locally, nothing reached the server;
//! - [`TradeError::OutcomeUnknown`]: it was sent, and its answer was lost
//!   because the connection ended or no answer came within
//!   [`Config::answer_timeout`]. It may have applied.
//!
//! [`crate::Error::mutation_outcome_unknown`] is true for the unknown outcomes:
//! read the orders back before acting on them, and resend a batch, modify or
//! cancel-all with the same `correlation_id`, which the server keeps as the
//! request's idempotency identity.
//!
//! Prices are exact integer ticks ([`Price`], quote units times 1e9) and
//! quantities exact integers scaled by the pair's `base_quantity_scale` from
//! the spot config ([`Quantity`]). Every order and modification is checked
//! against the pair in [`Config::pairs`], usually the client's catalogs, as
//! the Orders API checks it: a quantity whose scale, symbol or pair differs
//! from the pair's, a price whose symbol differs, or a pair the catalog does
//! not have is refused before sending ([`crate::Error::Validation`]). A
//! quantity without a scale is taken as already at the pair's scale, and a
//! price without a symbol as the pair's.
//!
//! The codecs are generated from the published schema with Real Logic's
//! sbe-tool; a message of another schema or version is refused
//! ([`TradeError::Schema`]), never misread. The schema adds messages
//! without changing its version, so a message of a template this client does
//! not know is skipped: it is logged at debug level, never queued as an event,
//! and the connection and its commands in flight carry on.

mod codec;
#[allow(dead_code, unused_imports, unused_mut, clippy::all)]
pub(crate) mod sbe;
mod session;
#[cfg(test)]
mod tests;
mod upgrade;

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::errors::{Error, Result};
use crate::marketstream::Pairs;
use crate::types::{AssetAmount, Price, Quantity, QuantityDomain};

pub use codec::{SCHEMA_ID, SCHEMA_VERSION};
pub use session::{
    Config, PinnedTradeSender, TimerGate, TradeEvents, TradeSender, TradeSession, connect, url,
};

/// The trading WebSocket's SBE path on the API's WebSocket host.
pub const PATH: &str = "/ws/trade.sbe";

/// The most orders a [`BatchCreateOrders`] carries.
pub const MAX_BATCH_CREATE: usize = 20;
/// The most items a [`BatchReplaceOrders`] carries.
pub const MAX_BATCH_REPLACE: usize = 50;
/// The most items a [`BatchCancelOrders`] carries.
pub const MAX_BATCH_CANCEL: usize = 50;
/// The most pairs a [`CancelAllOrders`] names.
pub const MAX_CANCEL_ALL_SYMBOLS: usize = 100;
/// The longest client order ID, in ASCII characters.
pub const MAX_CLIENT_ORDER_ID_LEN: usize = 36;
/// The longest request receive window.
pub const MAX_RECV_WINDOW: Duration = Duration::from_secs(60);
/// The shortest and longest cancel-all-after timeout; zero disarms.
pub const MIN_CANCEL_ALL_AFTER: Duration = Duration::from_secs(10);
pub const MAX_CANCEL_ALL_AFTER: Duration = Duration::from_secs(120);
/// The shortest and longest cancel-on-disconnect grace period.
pub const MIN_CANCEL_ON_DISCONNECT_GRACE: Duration = Duration::from_secs(10);
pub const MAX_CANCEL_ON_DISCONNECT_GRACE: Duration = Duration::from_secs(120);

/// How far ahead of the local clock a [`Deadline`] may start. The server
/// refuses a command timestamped more than a second ahead of its own clock
/// with [`RejectCode::REQUEST_TIMESTAMP_AHEAD`].
const MAX_DEADLINE_LEAD_MS: u64 = crate::auth::MAX_SIGNING_FUTURE_SKEW_MS;

/// A fresh nonzero correlation ID: the Unix time in milliseconds shifted left
/// by 20 bits, plus a process counter, so IDs do not repeat across restarts
/// unless more than a million are made in one millisecond.
pub fn new_correlation_id() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| {
        u64::try_from(d.as_millis()).unwrap_or(u64::MAX >> 20)
    });
    let n = COUNTER.fetch_add(1, Ordering::Relaxed) & 0xF_FFFF;
    ((ms << 20) | n).max(1)
}

pub(crate) fn unix_ms(at: SystemTime) -> Option<u64> {
    at.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
}

pub(crate) fn from_unix_ns(ns: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(ns)
}

/// A write's request deadline: the server processes it only until
/// [`Self::expires_at`] on its own clock, and refuses it after that with
/// `REQUEST_DEADLINE_EXCEEDED`, changing nothing. The session refuses to send
/// a command whose deadline has passed ([`NotSent::Expired`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Deadline {
    timestamp_ms: u64,
    window_ms: u32,
}

impl Deadline {
    /// A deadline `window` from now.
    pub fn within(window: Duration) -> Result<Self> {
        Self::new(SystemTime::now(), window)
    }

    /// A deadline `window` after `sent_at`, which counts to the millisecond.
    /// The window is whole milliseconds from 1 ms to [`MAX_RECV_WINDOW`];
    /// `sent_at` may not be ahead of the local clock by more than half a
    /// second.
    pub fn new(sent_at: SystemTime, window: Duration) -> Result<Self> {
        let timestamp_ms = unix_ms(sent_at)
            .filter(|ms| *ms > 0)
            .ok_or_else(|| Error::validation("tradews deadline: sent_at must be after 1970"))?;
        let now_ms = unix_ms(SystemTime::now()).unwrap_or(0);
        if timestamp_ms > now_ms.saturating_add(MAX_DEADLINE_LEAD_MS) {
            return Err(Error::validation(
                "tradews deadline: sent_at is ahead of the local clock",
            ));
        }
        if !window.subsec_nanos().is_multiple_of(1_000_000)
            || window < Duration::from_millis(1)
            || window > MAX_RECV_WINDOW
        {
            return Err(Error::validation(
                "tradews deadline: the window must be whole milliseconds from 1 ms to 60 s",
            ));
        }
        Ok(Self {
            timestamp_ms,
            window_ms: window.as_millis() as u32,
        })
    }

    /// When the command was made, to the millisecond.
    pub fn sent_at(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(self.timestamp_ms)
    }

    pub fn window(&self) -> Duration {
        Duration::from_millis(u64::from(self.window_ms))
    }

    /// The last instant the server may process the command.
    pub fn expires_at(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_millis(self.expires_at_ms())
    }

    pub(crate) fn expires_at_ms(&self) -> u64 {
        self.timestamp_ms + u64::from(self.window_ms)
    }
}

/// An order side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    Buy,
    Sell,
}

/// An order named by its order ID or its client order ID. A client order ID
/// is checked as [`PostOnlyOrder::client_order_id`] is, and sent as given:
/// an empty or blank one is refused.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum OrderRef {
    Id(u64),
    Client(String),
}

/// One post-only, good-till-cancelled limit order. It rests on the book or is
/// refused with `POST_ONLY_CROSS`; it never takes liquidity. Self-trade
/// prevention is `EXPIRE_MAKER` and fees are paid in the quote asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostOnlyOrder {
    pub symbol_id: u32,
    pub side: Side,
    /// The limit price; positive.
    pub price: Price,
    /// The base quantity at the pair's base quantity scale; positive. A
    /// quantity that carries a scale, symbol or pair must carry the pair's;
    /// one without a scale is already in the pair's units.
    pub qty: Quantity,
    /// 1 to 36 of `A-Z a-z 0-9 . _ : / -`, unique in the account while the
    /// server retains it. It is how an order of an unknown outcome is found.
    /// It is sent exactly as given, never trimmed, so one with surrounding
    /// whitespace breaks the rule. An empty one sends the order without a
    /// client order ID; such an order cannot be found by one after an
    /// unknown outcome. A whitespace-only one is refused before sending.
    pub client_order_id: String,
}

/// How a modification changes an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum ModifyBehavior {
    /// Amend in place, keeping the order ID and queue priority, when the price
    /// stays and the quantity does not rise; otherwise replace the order with
    /// a successor under a new order ID, at the back of the queue.
    #[default]
    AmendOrReplace,
    /// Amend in place, or refuse with `MODIFICATION_REQUIRES_REPLACE`.
    AmendOnly,
    /// Always replace with a successor under a new order ID.
    ReplaceOnly,
}

/// Modifies one order's price, quantity or both.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModifyOrder {
    /// The modification's account-wide idempotency identity: resend the same
    /// value with the same fields to retry, and use a fresh one, as
    /// [`Self::new`] does, for each new modification.
    pub correlation_id: u64,
    pub symbol_id: u32,
    pub order: OrderRef,
    /// The new total quantity, or `None` to keep it.
    pub qty: Option<Quantity>,
    /// The new limit price, or `None` to keep it.
    pub price: Option<Price>,
    pub behavior: ModifyBehavior,
}

impl ModifyOrder {
    /// A modification of `order` with a fresh correlation ID, changing
    /// nothing yet, by [`ModifyBehavior::AmendOrReplace`].
    pub fn new(symbol_id: u32, order: OrderRef) -> Self {
        Self {
            correlation_id: new_correlation_id(),
            symbol_id,
            order,
            qty: None,
            price: None,
            behavior: ModifyBehavior::AmendOrReplace,
        }
    }
}

/// Cancels every open order of the account, in the named pairs (every pair
/// when none) and on one side (both when `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelAllOrders {
    /// The cancellation's idempotency identity: a retry with the same value
    /// and criteria within two minutes requests no new cancellations.
    pub correlation_id: u64,
    pub symbol_ids: Vec<u32>,
    pub side: Option<Side>,
    /// Also stop the account's waiting triggers in that scope (stop-loss,
    /// take-profit, trailing stop, TWAP, ladder, POV and attached legs
    /// created before the request was accepted): each ends canceled with reason
    /// `cancel_all` and places no order after the answer. `false`, the
    /// default, leaves triggers as `orders.cancel_all` describes: unfired
    /// stops stay armed and TWAPs and POVs keep running, though canceling the
    /// orders triggers placed can end ladders, OCOs and attached legs. It is
    /// part of the request's criteria:
    /// a retry under the same `correlation_id` must keep it.
    pub include_triggers: bool,
}

impl CancelAllOrders {
    pub fn new(symbol_ids: Vec<u32>) -> Self {
        Self {
            correlation_id: new_correlation_id(),
            symbol_ids,
            side: None,
            include_triggers: false,
        }
    }

    /// Also stops the account's waiting triggers in the request's scope; see
    /// [`Self::include_triggers`].
    pub fn with_triggers(mut self) -> Self {
        self.include_triggers = true;
        self
    }
}

/// Options of [`TradeSender::cancel_all_after_with`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CancelAllAfterOptions {
    /// When the timer expires, also stop the account's waiting triggers
    /// created before its expiry time, as [`CancelAllOrders::include_triggers`]
    /// does; `false`, the default, leaves triggers as a cancel-all without it
    /// does. Set it on every arm and refresh: each one replaces the timer's
    /// scope. A disarm ignores it.
    pub include_triggers: bool,
}

impl CancelAllAfterOptions {
    /// Options that also stop triggers when the timer expires.
    pub fn with_triggers() -> Self {
        Self {
            include_triggers: true,
        }
    }
}

/// Up to [`MAX_BATCH_CREATE`] post-only orders, each admitted or refused on
/// its own. An order's own mistake is not refused before sending: the server
/// rejects only that order, with its code in the acknowledgement, and admits
/// the others. That covers a symbol ID of 0, a price or quantity that is not
/// positive, a client order ID that breaks its rule or starts with `trg:` or
/// `liq:`, and a client order ID repeated within the batch or still retained
/// by the account ([`RejectCode::CONFLICT_DUPLICATE_CLIENT_ORDER_ID`]), as the
/// Orders API's `orders.batch_create` sends them. The batch is refused
/// before sending only for its own rules (a correlation ID of 0, no orders
/// or more than [`MAX_BATCH_CREATE`]) or an order it cannot put on the wire
/// as given: a pair the catalog does not list, a quantity of another pair,
/// domain or scale, or, with a symbol ID of 0, a quantity that carries a
/// scale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCreateOrders {
    /// The batch's idempotency identity for 90 seconds from the first
    /// attempt: resending the same value and orders replays the original
    /// results. After that it is free, and a resend is a new batch.
    pub correlation_id: u64,
    pub orders: Vec<PostOnlyOrder>,
}

impl BatchCreateOrders {
    pub fn new(orders: Vec<PostOnlyOrder>) -> Self {
        Self {
            correlation_id: new_correlation_id(),
            orders,
        }
    }
}

/// One [`BatchReplaceOrders`] item: a new price, a new total quantity or both.
/// It amends the order when the price stays and the quantity does not rise,
/// and replaces it with a successor otherwise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceItem {
    pub order: OrderRef,
    pub qty: Option<Quantity>,
    pub price: Option<Price>,
}

/// Up to [`MAX_BATCH_REPLACE`] modifications of orders of one pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReplaceOrders {
    /// The batch's idempotency identity, as for [`BatchCreateOrders`].
    pub correlation_id: u64,
    pub symbol_id: u32,
    pub items: Vec<ReplaceItem>,
}

impl BatchReplaceOrders {
    pub fn new(symbol_id: u32, items: Vec<ReplaceItem>) -> Self {
        Self {
            correlation_id: new_correlation_id(),
            symbol_id,
            items,
        }
    }
}

/// One [`BatchCancelOrders`] item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelItem {
    pub symbol_id: u32,
    pub order: OrderRef,
}

/// Up to [`MAX_BATCH_CANCEL`] cancellations, each accepted or refused on its
/// own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCancelOrders {
    /// The batch's idempotency identity: a cancellation never takes effect
    /// twice.
    pub correlation_id: u64,
    pub items: Vec<CancelItem>,
}

impl BatchCancelOrders {
    pub fn new(items: Vec<CancelItem>) -> Self {
        Self {
            correlation_id: new_correlation_id(),
            items,
        }
    }
}

/// A trading command, as errors name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Command {
    CreateOrder,
    CancelOrder,
    ModifyOrder,
    CancelAllOrders,
    BatchCreateOrders,
    BatchReplaceOrders,
    BatchCancelOrders,
    CancelAllAfter,
}

impl Command {
    /// Whether it adds or changes resting orders, which the timer gate
    /// ([`TimerGate`]) holds back unless the cancel-all-after timer is armed.
    pub(crate) fn places(self) -> bool {
        matches!(
            self,
            Command::CreateOrder
                | Command::ModifyOrder
                | Command::BatchCreateOrders
                | Command::BatchReplaceOrders
        )
    }

    pub(crate) fn is_batch(self) -> bool {
        matches!(
            self,
            Command::BatchCreateOrders | Command::BatchReplaceOrders | Command::BatchCancelOrders
        )
    }
}

impl fmt::Display for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Command::CreateOrder => "CreateOrder",
            Command::CancelOrder => "CancelOrder",
            Command::ModifyOrder => "ModifyOrder",
            Command::CancelAllOrders => "CancelAllOrders",
            Command::BatchCreateOrders => "BatchCreateOrders",
            Command::BatchReplaceOrders => "BatchReplaceOrders",
            Command::BatchCancelOrders => "BatchCancelOrders",
            Command::CancelAllAfter => "CancelAllAfter",
        })
    }
}

/// A trading refusal code (`RejectCode`). Codes this client does not name keep
/// their number.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct RejectCode(u16);

impl RejectCode {
    pub const BAD_REQUEST: Self = Self(1);
    pub const CONFLICT_DUPLICATE_CLIENT_ORDER_ID: Self = Self(9);
    pub const UNAVAILABLE: Self = Self(10);
    /// The order is not one the exchange can confirm. It does not prove the
    /// order never existed: an ended order answers it too, by client order ID
    /// once that ID's window has passed and by order ID after exchange
    /// maintenance. For an order you know ended, a cancel answered with it is
    /// done; otherwise read the order. See [`crate::Error::is_order_unknown`].
    pub const ORDER_UNKNOWN: Self = Self(17);
    pub const CONFLICT_IDEMPOTENCY_KEY_REUSE: Self = Self(36);
    pub const POST_ONLY_CROSS: Self = Self(58);
    pub const ORDER_ALREADY_TERMINAL: Self = Self(64);
    pub const OVERLOADED: Self = Self(67);
    pub const RATE_LIMIT_EXCEEDED: Self = Self(69);
    pub const SYSTEM_RATE_LIMITED: Self = Self(225);
    pub const ORDER_CANCEL_OUTCOME_UNKNOWN: Self = Self(297);
    pub const ORDER_MODIFY_OUTCOME_UNKNOWN: Self = Self(298);
    pub const ACCOUNT_REPAIRING: Self = Self(300);
    pub const ORDER_CREATE_OUTCOME_UNKNOWN: Self = Self(303);
    pub const REQUEST_DEADLINE_EXCEEDED: Self = Self(308);
    /// The command was stamped too far ahead: its `timestamp_ms` more than
    /// 1000 ms ahead of the server clock at arrival, or its deadline more
    /// than 61001 ms ahead of the exchange clock when recorded. Nothing was
    /// executed, and the command took its `seq`. [`Reject::rejected_at`] is
    /// the reading of the clock that decided; the same command passes that
    /// check once it reads `timestamp_ms - 1000` or later.
    pub const REQUEST_TIMESTAMP_AHEAD: Self = Self(330);
    /// Markets on the same trading engine as this one are busy with earlier
    /// requests from accounts served with yours, so the command was not
    /// admitted (semantic version 3.8.0). Nothing was reserved and nothing
    /// changed: a definite refusal, retryable. Retry shortly, with backoff.
    /// A whole batch create or batch cancel refused with it has an unknown
    /// outcome instead ([`Reject::outcome_unknown`]).
    pub const CELL_BACKLOGGED: Self = Self(332);
    /// The exchange is busy with earlier requests from accounts served with
    /// yours, so the command was not admitted (semantic version 3.8.0).
    /// Nothing was reserved and nothing changed: a definite refusal,
    /// retryable. Retry shortly, with backoff. A whole batch create or batch
    /// cancel refused with it has an unknown outcome instead
    /// ([`Reject::outcome_unknown`]).
    pub const SHARD_BACKLOGGED: Self = Self(333);
    /// The market is listed but not open for trading (semantic version
    /// 3.8.0). The command was not processed: nothing was placed and nothing
    /// changed. A definite refusal, not retryable: the same command answers
    /// the same until the market's public configuration shows it open.
    pub const PAIR_NOT_IN_SERVICE: Self = Self(335);
    /// An exit order placed by one of an OCO's legs is still working, so
    /// neither leg, the one that placed it included, can be edited, paused
    /// or resumed now; canceling the OCO is still accepted (semantic version
    /// 3.9.0). Nothing changed. A definite refusal, not retryable: the same
    /// command answers the same until that order completes. Retry after it
    /// completes, or cancel the OCO.
    pub const OCO_EXIT_WORKING: Self = Self(337);
    /// The market's order book holds its maximum number of resting orders,
    /// so the order cannot rest (semantic version 3.5.0). Nothing changed.
    /// Retry with backoff once orders have left the book, not in a tight
    /// loop; an order that never rests is not refused for it. An admitted
    /// order ends rejected with it in its order event.
    pub const CELL_BOOK_FULL: Self = Self(338);
    /// An admitted [`BatchReplaceOrders`] item had not applied 2 seconds
    /// after its admission, so it was refused when it applied
    /// ([`BatchReplaceItemReject`]). Nothing changed: send a new batch with
    /// the current quote.
    pub const MODIFY_APPLY_EXPIRED: Self = Self(319);
    /// The role on the account does not hold the margin trading permission,
    /// so the order, which sets `allowBorrow`, was not placed, even if the
    /// balance covers it. A definite refusal, not retryable: the same order
    /// answers the same until the role is granted the permission.
    pub const ROLE_MARGIN_TRADE_DENY: Self = Self(347);
    /// The API key's policy does not hold the margin trading permission,
    /// which the role does, so the order, which sets `allowBorrow`, was not
    /// placed. A definite refusal, not retryable: the same order answers the
    /// same until the key's policy holds the permission.
    pub const API_KEY_MARGIN_TRADE_DENY: Self = Self(348);
    /// The sub-account's policy does not hold the margin trading permission,
    /// which the role and the API key's policy do, so the order, which sets
    /// `allowBorrow`, was not placed. A definite refusal, not retryable: the
    /// same order answers the same until the sub-account's policy holds the
    /// permission.
    pub const POLICY_MARGIN_TRADE_DENY: Self = Self(349);
    /// The asset the order would pay with is not offered for borrowing, and
    /// the free balance does not cover the order. The order was not placed,
    /// and it is never placed as a cash order instead. A definite refusal,
    /// not retryable: the same order answers the same until the asset is
    /// offered for borrowing. Answered only for an order that sets
    /// `allowBorrow`.
    pub const ASSET_NOT_BORROWABLE: Self = Self(350);
    /// No borrow capacity is free for the order right now: the asset's
    /// lending pool has none to lend, or lending from it is paused
    /// (semantic version 5.10.0). Answered only for an order that sets
    /// `allowBorrow` and that the free balance does not cover. Nothing was
    /// placed: a definite refusal, retryable. A later retry can pass.
    pub const BORROW_CAPACITY_UNAVAILABLE: Self = Self(351);
    /// Margin is not enabled for the account, and the free balance does not
    /// cover the order. The order was not placed. A definite refusal, not
    /// retryable: the same order answers the same until margin is enabled
    /// for the account. Answered only for an order that sets `allowBorrow`.
    pub const ACCOUNT_MARGIN_NOT_ENABLED: Self = Self(352);
    /// The order would take the account's debt past its limit, counting what
    /// it already owes and what its open orders may still borrow. The order
    /// was not placed. A definite refusal, not retryable: the same order
    /// answers the same until the account repays, its open orders that may
    /// borrow end, or the order is made smaller. Answered only for an order
    /// that sets `allowBorrow`.
    pub const ACCOUNT_DEBT_LIMIT_REACHED: Self = Self(353);
    /// The account has borrowed, has credit reserved for an order, or this
    /// order would borrow, and the order, which adds risk, would leave its
    /// collateral below the initial margin its debt needs. The order was
    /// not placed and nothing changed. A definite refusal, not retryable: a
    /// smaller order, a repayment, more collateral or a price move lets a
    /// later order pass.
    pub const INSUFFICIENT_MARGIN: Self = Self(355);
    /// The account has borrowed, has credit reserved for an order, or this
    /// order would borrow, and a price needed to check its margin is not
    /// available or not current right now (semantic version 5.10.0).
    /// Nothing was placed and nothing changed: a definite refusal,
    /// retryable. Retry shortly.
    pub const INDEX_PRICE_STALE: Self = Self(356);
    /// The account has borrowed or lends in a lending pool whose state
    /// cannot be read right now, so its margin cannot be checked (semantic
    /// version 5.10.0). Nothing was placed and nothing changed: a definite
    /// refusal, retryable. Retry shortly.
    pub const LENDING_POOL_UNAVAILABLE: Self = Self(357);
    /// The order is funded by borrowing, and such an order cannot be modified
    /// or replaced (semantic version 5.12.0). Nothing was changed: the order
    /// rests as it was. A definite refusal, not retryable: retrying answers
    /// the same. Cancel the order and place another.
    pub const CREDIT_ORDER_NOT_MODIFIABLE: Self = Self(358);
    /// The account is being liquidated, so it takes no new order and no
    /// change to an order until the liquidation has ended, whichever side
    /// the order is on (semantic version 5.10.0). Nothing was placed and
    /// nothing changed; cancels still work. A definite refusal, not
    /// retryable: the same command answers the same while the liquidation
    /// runs.
    pub const ACCOUNT_LIQUIDATING: Self = Self(359);
    /// The account has borrowed, has credit reserved for an order, or this
    /// order would borrow, and the order adds risk, but the account's balance
    /// or the lending pool's figures cannot be confirmed right now, so its
    /// margin cannot be checked (semantic version 5.10.0). Nothing was placed and nothing
    /// changed: a definite refusal, retryable. Retry shortly.
    pub const CAPITAL_VIEW_UNAVAILABLE: Self = Self(360);
    /// The estimated borrow APR of the asset is above the highest the account's
    /// lending settings accept (semantic version 5.13.0). The order was not
    /// placed. A definite refusal, not retryable at once: raise the limit, or
    /// place a new order once the APR is lower. The limit is checked only when
    /// an order is placed. Answered only for an order that sets `allowBorrow`.
    pub const BORROW_APR_ABOVE_LIMIT: Self = Self(361);
    /// A trigger's fire waits because the market price is too far from the
    /// index price (semantic version 5.13.0). The trigger stays active and
    /// tries again. Never the answer to an order.
    pub const EXIT_PRICE_OUT_OF_BOUNDS: Self = Self(339);
    /// A trigger's fire waits because there is not enough margin for it now
    /// (semantic version 5.13.0). The trigger stays active and tries again.
    /// Never the answer to an order.
    pub const EXIT_MARGIN_INSUFFICIENT: Self = Self(362);
    pub const SEQUENCE_OUT_OF_ORDER: Self = Self(1001);

    pub const fn from_raw(raw: u16) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u16 {
        self.0
    }

    /// The code's name, such as `POST_ONLY_CROSS`; `None` for a code this
    /// client does not know.
    pub fn name(self) -> Option<String> {
        match sbe::reject_code::RejectCode::from(self.0) {
            sbe::reject_code::RejectCode::NullVal => None,
            known => Some(known.to_string()),
        }
    }

    /// Whether the command may have applied: the code ends in
    /// `_OUTCOME_UNKNOWN`.
    pub fn outcome_unknown(self) -> bool {
        self.name()
            .is_some_and(|name| name.ends_with("_OUTCOME_UNKNOWN"))
    }
}

impl fmt::Display for RejectCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(name) => f.write_str(&name),
            None => write!(f, "UNKNOWN({})", self.0),
        }
    }
}

impl fmt::Debug for RejectCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RejectCode({self})")
    }
}

/// Why an order was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CancelReason {
    UserRequest,
    IocRemainder,
    MarketRemainder,
    StpExpireMaker,
    StpExpireTaker,
    StpExpireBoth,
    /// A modification replaced the order with a successor.
    Replaced,
    GtdExpired,
    QtyAtOrBelowFilled,
    PairDrain,
    AttachedRiskRefused,
    /// A cancel-all-after timer on the account expired. Each API key arms its
    /// own timer, which cancels the account's orders in its scope, whichever
    /// API key placed them.
    CancelAllAfter,
    AccountRepair,
    TwapRollover,
    StrategyCancel,
    System,
    MarketHalted,
    AttachedExitFired,
    StpDecrement,
    PriceBand,
    /// The connections one API key opened with cancel-on-disconnect all
    /// ended, and that key opened no new one with it before each one's grace
    /// period passed. Each API key's connections count on their own, and the
    /// account's orders end whichever API key placed them.
    CancelOnDisconnect,
    /// The account was being liquidated: the exchange cancels its open orders
    /// before it sells any collateral. Fills before the cancel stand.
    Liquidation,
    /// The account's margin may not cover the order: if its open orders
    /// filled, the account could fall below its maintenance level. The
    /// exchange cancels a borrowing account's open orders that add risk before
    /// any liquidation. Fills before the cancel stand. Do not place the same
    /// order again: it is refused while the account stays below that level.
    MarginGuard,
    /// Borrowing for the order's asset was paused. Once borrowing resumes, a
    /// new order may be sent for the remaining quantity.
    BorrowPaused,
    /// A reason this client does not know, by number.
    Unknown(u8),
}

impl CancelReason {
    /// The reason of a raw value; `None` for 0, no reason.
    pub fn from_raw(raw: u8) -> Option<Self> {
        Some(match raw {
            0 => return None,
            1 => Self::UserRequest,
            2 => Self::IocRemainder,
            3 => Self::MarketRemainder,
            4 => Self::StpExpireMaker,
            5 => Self::StpExpireTaker,
            6 => Self::StpExpireBoth,
            7 => Self::Replaced,
            8 => Self::GtdExpired,
            9 => Self::QtyAtOrBelowFilled,
            10 => Self::PairDrain,
            11 => Self::AttachedRiskRefused,
            12 => Self::CancelAllAfter,
            13 => Self::AccountRepair,
            14 => Self::TwapRollover,
            15 => Self::StrategyCancel,
            16 => Self::System,
            17 => Self::MarketHalted,
            18 => Self::AttachedExitFired,
            19 => Self::StpDecrement,
            20 => Self::PriceBand,
            21 => Self::CancelOnDisconnect,
            22 => Self::Liquidation,
            23 => Self::MarginGuard,
            24 => Self::BorrowPaused,
            other => Self::Unknown(other),
        })
    }

    /// The schema's name of the reason, such as `CANCEL_ON_DISCONNECT`.
    pub fn name(self) -> String {
        match self {
            Self::Unknown(raw) => format!("UNKNOWN({raw})"),
            known => {
                let raw = known.raw();
                sbe::cancel_reason::CancelReason::from(raw).to_string()
            }
        }
    }

    pub fn raw(self) -> u8 {
        match self {
            Self::UserRequest => 1,
            Self::IocRemainder => 2,
            Self::MarketRemainder => 3,
            Self::StpExpireMaker => 4,
            Self::StpExpireTaker => 5,
            Self::StpExpireBoth => 6,
            Self::Replaced => 7,
            Self::GtdExpired => 8,
            Self::QtyAtOrBelowFilled => 9,
            Self::PairDrain => 10,
            Self::AttachedRiskRefused => 11,
            Self::CancelAllAfter => 12,
            Self::AccountRepair => 13,
            Self::TwapRollover => 14,
            Self::StrategyCancel => 15,
            Self::System => 16,
            Self::MarketHalted => 17,
            Self::AttachedExitFired => 18,
            Self::StpDecrement => 19,
            Self::PriceBand => 20,
            Self::CancelOnDisconnect => 21,
            Self::Liquidation => 22,
            Self::MarginGuard => 23,
            Self::BorrowPaused => 24,
            Self::Unknown(raw) => raw,
        }
    }
}

/// Why a `Working` order event changed the order without the account's own
/// request or an execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum WorkingReason {
    /// Self-trade prevention mode DECREMENT reduced the order and left it
    /// working: the incoming order met a resting order of the same root
    /// account, including its subaccounts, and both were reduced by the
    /// quantity that would have traded, with no trade. `remaining_qty` fell
    /// by the reduction, `cumulative_qty` is unchanged and `stp_reduced_qty`
    /// includes it. A resting order keeps its place in the queue.
    StpDecrement,
    /// A reason this client does not know, by number.
    Unknown(u8),
}

impl WorkingReason {
    /// The reason of a raw value; `None` for 0, no reason.
    pub fn from_raw(raw: u8) -> Option<Self> {
        Some(match raw {
            0 => return None,
            19 => Self::StpDecrement,
            other => Self::Unknown(other),
        })
    }

    /// The schema's name of the reason, such as `STP_DECREMENT`.
    pub fn name(self) -> String {
        match self {
            Self::Unknown(raw) => format!("UNKNOWN({raw})"),
            known => sbe::working_reason::WorkingReason::from(known.raw()).to_string(),
        }
    }

    pub fn raw(self) -> u8 {
        match self {
            Self::StpDecrement => 19,
            Self::Unknown(raw) => raw,
        }
    }
}

/// An order's lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OrderStatus {
    Pending,
    PendingCancel,
    /// Not active liquidity.
    PendingReplace,
    Working,
    Filled,
    Canceled,
    Rejected,
    Unknown(u8),
}

impl OrderStatus {
    pub(crate) fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::Pending,
            2 => Self::PendingCancel,
            3 => Self::PendingReplace,
            4 => Self::Working,
            5 => Self::Filled,
            6 => Self::Canceled,
            7 => Self::Rejected,
            other => Self::Unknown(other),
        }
    }

    /// Whether the order has ended.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Filled | Self::Canceled | Self::Rejected)
    }
}

/// One transition of one of the account's orders. Keep the highest `version`
/// per order and ignore older or repeated ones; after a gap, read the order's
/// state from the Orders API.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OrderUpdate {
    pub symbol_id: u32,
    pub order_id: u64,
    pub version: u32,
    pub status: OrderStatus,
    /// Unexecuted quantity after the transition; zero once terminal.
    pub remaining_qty: Quantity,
    pub cumulative_qty: Quantity,
    pub event_time: SystemTime,
    /// When the server sent it.
    pub gateway_time: SystemTime,
    /// Why a `Rejected` order was refused.
    pub reject_reason: Option<RejectCode>,
    /// Why a `Canceled` order was cancelled.
    pub cancel_reason: Option<CancelReason>,
    /// The base quantity self-trade prevention mode DECREMENT has removed
    /// from the order so far, through this transition: zero from the
    /// order's first event and never decreasing, including the final
    /// reduction of an order a reduction ends (`Canceled` with
    /// [`CancelReason::StpDecrement`]). A replacement starts again at zero
    /// under its new order ID; an amend keeps it. Executions, amends,
    /// cancels and the other self-trade prevention modes add nothing. The
    /// Orders API reads it as [`crate::models::Order::stp_reduced_quantity`]
    /// at the same version; compare the two with [`Quantity::as_scaled`].
    /// `None` when the server could not give the total.
    pub stp_reduced_qty: Option<Quantity>,
    /// [`WorkingReason::StpDecrement`] on the `Working` event of a
    /// self-trade prevention reduction that left the order working, so it
    /// can be told apart from the account's own amend; `None` on every other
    /// event. After missed events, read the order's reduced quantity from
    /// the Orders API at its highest version instead.
    pub working_reason: Option<WorkingReason>,
}

/// The asset an execution's fee is charged in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FeeAsset {
    Quote,
    Base,
    Unknown(u8),
}

/// How an execution's order took part in the match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Liquidity {
    /// The order rested on the book and provided liquidity.
    Maker,
    /// The order took liquidity.
    Taker,
    /// An auction fill: every match of the uncross executed at one price, and
    /// the order was neither maker nor taker. Both sides pay their maker rate,
    /// with no rebate.
    Auction,
    /// A role this client does not know.
    Unknown(u8),
}

/// One execution of one of the account's orders. The same execution may
/// arrive first unsettled and later settled: identify it by `symbol_id`,
/// `match_id` and `order_id`, and keep its settled copy even when an
/// unsettled one arrives later. Only a settled copy carries the fees.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Execution {
    pub symbol_id: u32,
    pub match_id: u64,
    pub match_seq: u64,
    pub order_id: u64,
    pub side: Option<Side>,
    /// How the order took part in the match: maker, taker or auction. An
    /// auction fill is neither maker nor taker.
    pub liquidity: Liquidity,
    /// The asset `fee` and `integrator_fee` are in.
    pub fee_asset: FeeAsset,
    pub settled: bool,
    /// The fill's trading fee or rebate, without the integrator fee: an exact
    /// magnitude in `fee_asset` at the 18-decimal ledger scale
    /// ([`AssetAmount::as_scaled`] is the amount times 10^18).
    /// `fee_is_rebate` says whether it was charged or credited. `None` while
    /// unsettled, and a settled zero means no trading fee or rebate.
    pub fee: Option<AssetAmount>,
    /// The fill's integrator fee, charged on top of `fee` and never part of
    /// it: an exact magnitude in `fee_asset` at the 18-decimal ledger scale.
    /// `None` while unsettled, and a settled zero means no integrator fee.
    pub integrator_fee: Option<AssetAmount>,
    /// `true` when `fee` is a rebate credited to the account, `false` when it
    /// is a charge or zero. `None` while unsettled.
    pub fee_is_rebate: Option<bool>,
    pub qty: Quantity,
    pub price: Price,
    /// The order's quantity left after this execution; `None` on settled
    /// notifications.
    pub remaining_qty: Option<Quantity>,
    pub match_time: SystemTime,
    pub gateway_time: SystemTime,
}

/// Why a [`MarketResync`] was sent; the recovery is the same for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ResyncReason {
    Interrupted,
    Discontinuity,
    Unknown(u8),
}

/// The connection may have missed order and execution events of one pair:
/// read the pair's orders and executions from the Orders API, then apply the
/// later events, which may repeat state the read returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct MarketResync {
    pub symbol_id: u32,
    pub reason: ResyncReason,
    pub gateway_time: SystemTime,
}

/// An item of a [`BatchReplaceOrders`], admitted in its [`BatchReplaceAck`],
/// that was refused when it applied (`BatchReplaceItemReject`, template 32).
///
/// The item changed nothing: the order is as it was, at its old price,
/// quantity and client order ID unless it had ended, and a refused
/// replacement's successor (`replacement_order_id`) never exists as an
/// order. It is sent once per refused item to every connection of the
/// account: on the connection that sent the batch it follows the batch's
/// acknowledgement, and on the account's other connections it can arrive
/// before that acknowledgement does. A refusal at admission is reported in
/// the [`BatchReplaceAck`] alone, so this always means the item was admitted,
/// then refused. `batch_request_id` and `order_id` together name the item.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchReplaceItemReject {
    /// The batch's pair.
    pub symbol_id: u32,
    /// The order the item targeted, the item's `old_order_id` in the
    /// [`BatchReplaceAck`]; the item changed nothing of it.
    pub order_id: u64,
    /// The order's version when the item was refused, the counter of
    /// [`OrderUpdate::version`]: the refusal changed nothing, so the order's
    /// state at this version still holds. `None` when the order had already
    /// ended: its terminal order event is the newer state.
    pub version: Option<u32>,
    /// The batch, as its [`BatchReplaceAck::batch_request_id`] names it.
    pub batch_request_id: u64,
    /// For an item that would have replaced the order, the successor the
    /// [`BatchReplaceAck`] named, which never exists as an order; `None` for
    /// an item that would have amended the order in place.
    pub replacement_order_id: Option<u64>,
    /// Why the item was refused when it applied, for example
    /// [`RejectCode::MODIFY_APPLY_EXPIRED`]: the code the same cause has in
    /// every other answer.
    pub code: RejectCode,
    /// When the item was refused.
    pub event_time: SystemTime,
    /// When the server sent it.
    pub gateway_time: SystemTime,
}

/// What [`TradeSession::recv`] delivers, in order.
///
/// The server adds messages without changing the schema's version, and this
/// enum grows with them: match it with a `_ =>` arm.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Event {
    /// A connection is open and its subscription requested; commands wait
    /// for [`Event::Ready`].
    ///
    /// `connection` is the connection's number, as in every event that
    /// carries one: the session's first connection is 1, each reconnect's is
    /// one more, and none is reused. [`TradeSender::ready`] returns it, and
    /// [`TradeSender::on`] pins commands to it.
    Connected {
        connection: u64,
    },
    /// The server confirmed the executions, orders and marketResync
    /// subscription: commands may be sent on this connection. It starts with
    /// the cancel-all-after gate closed ([`TimerGate`]).
    Ready {
        connection: u64,
    },
    /// The connection ended, or a reconnect failed with `error`; the session
    /// tries again after `delay`. When `error` comes from an answer, such as
    /// a refused upgrade ([`TradeError::Upgrade`]), [`crate::Error::answer`]
    /// holds its status and the delay it asked for with `Retry-After`, and
    /// `delay` is at least that delay: a server's `Retry-After` is waited in
    /// full, up to a day, and the backoff's 30-second ceiling applies to the
    /// backoff alone. With a [`Config::reconnect_limiter`], the upgrade then
    /// waits for a slot too, which adds to `delay` and never shortens it. A
    /// caller that will not wait that long can close the session.
    /// `connection` is the last connection's number. `unanswered` holds the
    /// correlation ID of every command sent on it without an answer: each
    /// outcome is unknown, and each caller got [`TradeError::OutcomeUnknown`].
    Disconnected {
        connection: u64,
        error: Error,
        delay: Duration,
        unanswered: Vec<u64>,
    },
    Order(OrderUpdate),
    Execution(Execution),
    MarketResync(MarketResync),
    /// The server answered the session's ping.
    Pong {
        round_trip: Duration,
    },
    /// An `OcoAck`, the server's answer to a CreateOco or CancelOco. This
    /// client sends neither on the trading WebSocket (create and cancel OCOs
    /// through the Triggers API), so an `OcoAck` answers no command of this
    /// session and is reported as it arrives. One that names a command this
    /// connection has in flight is a wrong answer and ends the connection.
    OcoAck(OcoAck),
    /// An admitted [`BatchReplaceOrders`] item refused when it applied: it
    /// changed nothing, and a replacement's successor never exists. Settle
    /// the item by `batch_request_id` and `order_id`.
    BatchReplaceItemReject(BatchReplaceItemReject),
}

/// A single-order acknowledgement: the server accepted the command, and order
/// events report what follows.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OrderAck {
    pub correlation_id: u64,
    /// The order the command created, cancelled or modified. For a
    /// [`ModifyOrder`], the order that is current after the modification:
    /// the successor when [`Self::modify_action`] is
    /// [`ReplaceAction::Replaced`], the order [`Self::old_order_id`] names
    /// when it is [`ReplaceAction::Amended`].
    pub order_id: Option<u64>,
    pub symbol_id: Option<u32>,
    pub acked_at: SystemTime,
    /// For a [`ModifyOrder`], what the modification did:
    /// [`ReplaceAction::Amended`] kept the order under
    /// [`Self::old_order_id`], which [`Self::order_id`] repeats;
    /// [`ReplaceAction::Replaced`] ended it, and [`Self::order_id`] names its
    /// successor. `None` for other commands.
    pub modify_action: Option<ReplaceAction>,
    /// For a [`ModifyOrder`], the order the modification targeted: the order
    /// ID sent, or the order its client order ID names. `None` for other
    /// commands.
    pub old_order_id: Option<u64>,
    /// For a create or a [`ModifyOrder`], the order's attached take-profit
    /// trigger after the command. `None` when the order has none, and for
    /// other commands.
    pub take_profit_trigger_id: Option<u64>,
    /// For a create or a [`ModifyOrder`], the order's attached stop-loss
    /// trigger after the command. `None` when the order has none, and for
    /// other commands.
    pub stop_loss_trigger_id: Option<u64>,
    /// For a create or a [`ModifyOrder`], the order's attached trailing-stop
    /// trigger after the command. `None` when the order has none, and for
    /// other commands.
    pub trailing_stop_trigger_id: Option<u64>,
}

/// Whether a [`CancelAllAck`] lists the orders it cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CancelAllListing {
    /// The server did not say.
    Unspecified,
    /// The first answer, with its listing.
    Included,
    /// A retry's answer: the original counts without the listing. Read the
    /// open orders for the current state.
    NotRetained,
    Unknown(u8),
}

/// An order whose cancellation a cancel-all requested.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CancelledOrder {
    pub order_id: u64,
    pub client_order_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CancelAllAck {
    pub correlation_id: u64,
    /// Open orders that matched.
    pub matched_orders: u32,
    /// The matching order lists whose working order already filled and, with
    /// [`CancelAllOrders::include_triggers`], also the matching triggers and
    /// the lists still waiting on their working order, each stopped unless it
    /// is a dry run.
    pub matched_triggers: u32,
    pub submitted_cancels: u32,
    pub failed_cancels: u32,
    /// The orders whose cancellation was requested, oldest first, at most
    /// 200; `truncated` when more were.
    pub cancelled: Vec<CancelledOrder>,
    pub truncated: bool,
    pub listing: CancelAllListing,
    pub acked_at: SystemTime,
}

/// The calling API key's cancel-all-after timer after a
/// [`TradeSession::cancel_all_after`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TimerAck {
    pub correlation_id: u64,
    pub armed: bool,
    /// The armed timer's timeout; zero when disarmed.
    pub timeout: Duration,
    /// When the armed timer expires unless refreshed; `None` when disarmed.
    pub expires_at: Option<SystemTime>,
    pub acked_at: SystemTime,
}

/// One batch create or batch cancel item's result, in request order.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchItem {
    pub accepted: bool,
    /// The refusal of an item not accepted.
    pub code: Option<RejectCode>,
    /// Create: the admitted order. Cancel: the order resolved, else the
    /// order ID sent.
    pub order_id: Option<u64>,
    /// Create: the order holding the client order ID of an item refused as a
    /// duplicate, when known.
    pub existing_order_id: Option<u64>,
}

impl BatchItem {
    /// Whether the item may have applied though not accepted: resend the
    /// batch with the same correlation ID and items to learn its result.
    pub fn outcome_unknown(&self) -> bool {
        self.code.is_some_and(RejectCode::outcome_unknown)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchCreateAck {
    pub correlation_id: u64,
    pub items: Vec<BatchItem>,
    /// The wait before retrying rate-limited items.
    pub retry_after: Option<Duration>,
    pub acked_at: SystemTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchCancelAck {
    pub correlation_id: u64,
    pub items: Vec<BatchItem>,
    pub retry_after: Option<Duration>,
    pub acked_at: SystemTime,
}

/// What an admitted modification did to its order: a [`BatchReplaceOrders`]
/// item ([`ReplaceItemResult::action`]) or a [`ModifyOrder`]
/// ([`OrderAck::modify_action`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReplaceAction {
    /// Changed in place, under the same order ID.
    Amended,
    /// The order ended and a successor took its place, with its queue
    /// priority reset: [`ReplaceItemResult::replacement_order_id`] of a batch
    /// replace item, [`OrderAck::order_id`] of a modify.
    Replaced,
    Unknown(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ReplaceItemResult {
    pub accepted: bool,
    pub code: Option<RejectCode>,
    pub action: Option<ReplaceAction>,
    /// The order the item named.
    pub order_id: Option<u64>,
    /// Its successor, when replaced. If an
    /// [`Event::BatchReplaceItemReject`] reports the item, this successor
    /// never exists as an order.
    pub replacement_order_id: Option<u64>,
}

impl ReplaceItemResult {
    pub fn outcome_unknown(&self) -> bool {
        self.code.is_some_and(RejectCode::outcome_unknown)
    }
}

/// A batch replace's aggregate outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BatchStatus {
    Admitted,
    PartiallyAdmitted,
    Rejected,
    Unknown(u8),
}

/// A [`BatchReplaceOrders`]'s admission receipt, one result per item in
/// request order. An accepted item was admitted, not yet applied: order
/// events report what applied, and an [`Event::BatchReplaceItemReject`]
/// reports each admitted item refused when it applied.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchReplaceAck {
    pub correlation_id: u64,
    pub batch_request_id: u64,
    pub status: BatchStatus,
    pub items: Vec<ReplaceItemResult>,
    pub retry_after: Option<Duration>,
    pub acked_at: SystemTime,
}

/// Which command an [`OcoAck`] answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OcoCommand {
    /// A CreateOco: the OCO's quantity is reserved and both legs created.
    Create,
    /// A CancelOco: both legs ended canceled and the quantity is released.
    Cancel,
    Unknown(u8),
}

/// An `OcoAck`: the server accepted a CreateOco or a CancelOco. The legs'
/// state and orders follow through the trigger reads and events.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct OcoAck {
    pub correlation_id: u64,
    pub command: OcoCommand,
    /// The OCO, which both legs carry as their order list ID.
    pub order_list_id: u64,
    /// Create: the take-profit leg's trigger; `None` for a cancel.
    pub take_profit_trigger_id: Option<u64>,
    /// Create: the stop-loss leg's trigger; `None` for a cancel.
    pub stop_loss_trigger_id: Option<u64>,
    /// Create: the client OCO ID sent; `None` for a cancel.
    pub client_list_id: Option<String>,
    pub acked_at: SystemTime,
}

/// Why a command was not sent. Nothing of it reached the server, so sending it
/// again is safe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NotSent {
    /// No connection's subscription is confirmed yet.
    NotReady,
    /// Its connection ended before it could be written; it is not carried to
    /// the next one. A command of a [`PinnedTradeSender`] is also refused so
    /// when it is made while its connection is not the session's current
    /// one.
    Stale,
    /// Its deadline passed while it waited to be written.
    Expired,
    /// It adds or changes an order, and its deadline, plus the gate's clock
    /// margin, could end after the cancel-all-after timer's expiry minus the
    /// guard, or no timer was armed on this connection (`expires_at` `None`).
    NotArmed { expires_at: Option<SystemTime> },
    /// The most commands that may wait for an answer are in flight.
    InFlightFull,
    /// The most commands that may wait to be written are queued.
    QueueFull,
    /// The session is closed.
    Closed,
}

impl fmt::Display for NotSent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NotSent::NotReady => "no connection is ready",
            NotSent::Stale => "its connection ended before it was written",
            NotSent::Expired => "its deadline passed before it was written",
            NotSent::NotArmed { .. } => {
                "its deadline is not inside an armed cancel-all-after timer"
            }
            NotSent::InFlightFull => "too many commands await an answer",
            NotSent::QueueFull => "too many commands await sending",
            NotSent::Closed => "the session is closed",
        })
    }
}

/// The server's refusal of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Reject {
    pub command: Command,
    pub correlation_id: u64,
    pub code: RejectCode,
    /// Display text; branch on `code`.
    pub detail: String,
    /// The wait before retrying a rate-limited command.
    pub retry_after: Option<Duration>,
    /// The order holding the client order ID of a create refused as a
    /// duplicate, when known.
    pub existing_order_id: Option<u64>,
    /// When the server refused the command (`CommandReject.tsNs`, `ts_ns` in
    /// the protobuf encoding): for [`RejectCode::REQUEST_TIMESTAMP_AHEAD`],
    /// the reading of the clock that decided. Never correct a clock with it.
    pub rejected_at: SystemTime,
}

impl Reject {
    /// Whether the command may have applied though refused: a code ending in
    /// `_OUTCOME_UNKNOWN`, or a batch refused with `UNAVAILABLE`, which may
    /// follow the admission of some items. So may a whole batch create or
    /// batch cancel refused with `PAIR_BACKLOGGED`, `CELL_BACKLOGGED` or
    /// `SHARD_BACKLOGGED`.
    pub fn outcome_unknown(&self) -> bool {
        self.code.outcome_unknown()
            || (self.command.is_batch() && self.code == RejectCode::UNAVAILABLE)
            || self.batch_backlogged()
    }

    /// A whole batch create or batch cancel refused as busy: other items may
    /// be in effect. The same code refuses any other command outright.
    fn batch_backlogged(&self) -> bool {
        matches!(
            self.command,
            Command::BatchCreateOrders | Command::BatchCancelOrders
        ) && matches!(
            self.code.name().as_deref(),
            Some("PAIR_BACKLOGGED" | "CELL_BACKLOGGED" | "SHARD_BACKLOGGED")
        )
    }
}

impl fmt::Display for Reject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "tradews refused {} (correlation {}): {}",
            self.command, self.correlation_id, self.code
        )?;
        if !self.detail.is_empty() {
            write!(f, ": {}", self.detail)?;
        }
        Ok(())
    }
}

/// A trading WebSocket failure.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum TradeError {
    /// Refused locally; nothing reached the server.
    #[error("tradews {command} was not sent: {reason}")]
    NotSent { command: Command, reason: NotSent },
    /// The server refused the command.
    #[error("{0}")]
    Rejected(Box<Reject>),
    /// The command was sent and its answer lost: it may have applied.
    #[error("tradews {command} (correlation {correlation_id}) outcome unknown: {reason}")]
    OutcomeUnknown {
        command: Command,
        correlation_id: u64,
        reason: String,
    },
    /// The server refused the WebSocket upgrade with `status` and the body
    /// code `code`. `504` with `ORDER_CANCEL_OUTCOME_UNKNOWN` means the
    /// cancel-on-disconnect opt-in may have armed the account's timer: the
    /// session reconnects with the same opt-in.
    #[error("tradews upgrade refused (HTTP {status}, code {code})")]
    Upgrade {
        status: u16,
        code: String,
        /// The refused upgrade's answer: its status and the delay it asked
        /// for with `Retry-After`, which the next connection waits at least,
        /// up to a day.
        /// See [`crate::Error::answer`] and [`crate::Error::retry_after`].
        answer: Option<Box<crate::errors::AnswerMeta>>,
    },
    /// The server accepted the upgrade without echoing the cancel-on-disconnect
    /// opt-in, so the session would not be protected; it is closed.
    #[error("tradews accepted the connection without confirming cancel-on-disconnect")]
    NotProtected,
    /// A message whose bytes do not match its layout or whose values break
    /// the protocol; the connection ends.
    #[error("invalid tradews message (template {template_id}): {message}")]
    Frame { template_id: u16, message: String },
    /// A message of another schema or version; the session stops.
    #[error(
        "tradews message of schema {schema_id} version {version}; this client speaks schema {} version {}",
        SCHEMA_ID,
        SCHEMA_VERSION
    )]
    Schema { schema_id: u16, version: u16 },
}

impl TradeError {
    pub(crate) fn frame(template_id: u16, message: impl Into<String>) -> Error {
        Error::TradeSession(TradeError::Frame {
            template_id,
            message: message.into(),
        })
    }

    /// This error with the server's and transport's text redacted as
    /// [`crate::transport::redact_text`] does.
    pub(crate) fn redacted(self) -> Self {
        let text = |value: String| crate::transport::redact_text(&value);
        match self {
            TradeError::Rejected(mut reject) => {
                reject.detail = text(std::mem::take(&mut reject.detail));
                TradeError::Rejected(reject)
            }
            TradeError::OutcomeUnknown {
                command,
                correlation_id,
                reason,
            } => TradeError::OutcomeUnknown {
                command,
                correlation_id,
                reason: text(reason),
            },
            TradeError::Upgrade {
                status,
                code,
                answer,
            } => TradeError::Upgrade {
                status,
                code: text(code),
                answer,
            },
            TradeError::Frame {
                template_id,
                message,
            } => TradeError::Frame {
                template_id,
                message: text(message),
            },
            other => other,
        }
    }

    pub(crate) fn mutation_outcome_unknown(&self) -> bool {
        match self {
            TradeError::OutcomeUnknown { .. } => true,
            TradeError::Rejected(reject) => reject.outcome_unknown(),
            TradeError::Upgrade { status, code, .. } => {
                *status == 504 && code == "ORDER_CANCEL_OUTCOME_UNKNOWN"
            }
            _ => false,
        }
    }

    pub(crate) fn is_retryable(&self) -> bool {
        match self {
            TradeError::NotSent { reason, .. } => *reason != NotSent::Closed,
            TradeError::Rejected(reject) => {
                // Beside `UNAVAILABLE`, which refuses a single command
                // outright here, the codes to retry later are the Orders
                // API's own.
                !reject.outcome_unknown()
                    && (reject.code == RejectCode::UNAVAILABLE
                        || reject
                            .code
                            .name()
                            .is_some_and(|name| crate::errors::retryable_order_refusal(&name)))
            }
            TradeError::Upgrade { status, .. } => *status == 429 || *status == 503,
            _ => false,
        }
    }

    pub(crate) fn retry_after(&self) -> Option<Duration> {
        match self {
            TradeError::Rejected(reject) => reject.retry_after,
            _ => None,
        }
    }
}

fn not_sent(command: Command, reason: NotSent) -> Error {
    Error::TradeSession(TradeError::NotSent { command, reason })
}

/// A client order ID naming an order, as the Orders API takes a client order
/// ID key: 1 to 36 of `A-Z a-z 0-9 . _ : / -`, as given, never trimmed;
/// empty or blank is refused.
pub(crate) fn client_order_id(id: &str) -> Result<&str> {
    crate::services::correlation_id::client_style_id(id, "client_order_id")
}

/// A new order's optional client order ID, as the Orders API's create takes
/// it: 1 to 36 of `A-Z a-z 0-9 . _ : / -`, as given, never trimmed; empty is
/// no ID, sent as the schema's empty `clientOrderId`, and a whitespace-only
/// one is refused as an [`crate::Error::Validation`]. One that breaks the rule, a
/// padded one included, or starts with `trg:` or `liq:`, reserved for the
/// orders a trigger places and those the exchange places to liquidate an
/// account, is refused as the Orders API's create refuses it, with
/// `ERROR_CODE_INVALID_CLIENT_ORDER_ID`.
pub(crate) fn new_client_order_id(id: &str) -> Result<&str> {
    Ok(crate::services::correlation_id::new_order_client_order_id_if_any(id)?.unwrap_or_default())
}

fn check_symbol(symbol_id: u32) -> Result<()> {
    if symbol_id == 0 {
        return Err(Error::validation("tradews symbol_id must be positive"));
    }
    Ok(())
}

fn check_correlation(correlation_id: u64) -> Result<()> {
    if correlation_id == 0 {
        return Err(Error::validation("tradews correlation_id must be nonzero"));
    }
    Ok(())
}

/// `err`, the refusal of batch item `index`, with the item named before its
/// message, `items[i]: `, as the Orders API's batch calls name an item a
/// refusal names no field of. Its kind and code are unchanged. Every item
/// refusal here names no field; one that did would keep its message.
fn at_item(index: usize, err: Error) -> Error {
    match err {
        Error::Validation(message) => Error::Validation(format!("items[{index}]: {message}")),
        Error::Api {
            message,
            code,
            metadata,
            violations,
            answer,
        } if violations.is_empty() => Error::Api {
            message: format!("items[{index}]: {message}"),
            code,
            metadata,
            violations,
            answer,
        },
        other => other,
    }
}

fn check_ref(order: &OrderRef) -> Result<()> {
    match order {
        OrderRef::Id(0) => Err(Error::validation("tradews order ID must be nonzero")),
        OrderRef::Id(_) => Ok(()),
        OrderRef::Client(id) => client_order_id(id).map(drop),
    }
}

/// The pair an order or modification names, as the catalog has it: what its
/// quantity and price are checked against.
struct Pair {
    symbol_id: u32,
    symbol: Option<String>,
    base_quantity_scale: u32,
}

impl Pair {
    /// The pair `symbol_id` of `pairs`, its scale and symbol read together
    /// so a reload cannot mix two versions of its row. Refused when its base
    /// quantity scale is unknown, as the Orders API refuses a pair missing
    /// from the catalog.
    fn of(pairs: &dyn Pairs, symbol_id: u32) -> Result<Self> {
        let (base_quantity_scale, symbol) = pairs
            .base_quantity_scale_and_symbol(symbol_id)
            .ok_or_else(|| {
                Error::validation(format!(
                    "quantity scale for pair {symbol_id} is unavailable; await client.wait_for_catalogs() before placing orders"
                ))
            })?;
        Ok(Self {
            symbol_id,
            symbol,
            base_quantity_scale,
        })
    }

    /// The pair's symbol to check a value tagged `tagged` against. A value
    /// tagged with a symbol is refused when the pair's symbol is unknown,
    /// since the tag cannot be checked; an untagged value needs none.
    fn symbol_for(&self, what: &str, tagged: Option<&str>) -> Result<Option<&str>> {
        match (tagged, self.symbol.as_deref()) {
            (Some(tag), None) => Err(Error::validation(format!(
                "{what} symbol {tag} cannot be checked: the symbol of pair {} is unavailable",
                self.symbol_id
            ))),
            (_, symbol) => Ok(symbol),
        }
    }

    /// The scaled value of a positive base quantity of this pair: see
    /// [`Self::qty_as_given`].
    fn qty_scaled(&self, qty: &Quantity) -> Result<i64> {
        let scaled = self.qty_as_given(qty)?;
        if scaled <= 0 {
            return Err(Error::validation("tradews quantity must be positive"));
        }
        Ok(scaled)
    }

    /// The scaled value of a base quantity of this pair, positive or not. As
    /// on the Orders API, a scale, symbol or pair the quantity carries must
    /// be the pair's, and one without a scale is already in the pair's units.
    fn qty_as_given(&self, qty: &Quantity) -> Result<i64> {
        if qty.domain() != QuantityDomain::OrderBase {
            return Err(Error::validation(
                "tradews quantity must be a base quantity",
            ));
        }
        if qty.symbol_id().is_some_and(|id| id != self.symbol_id) {
            return Err(Error::validation(format!(
                "tradews quantity is for pair {}, the order for pair {}",
                qty.symbol_id().unwrap_or_default(),
                self.symbol_id
            )));
        }
        qty.compatible_with(
            QuantityDomain::OrderBase,
            Some(self.base_quantity_scale),
            self.symbol_for("quantity", qty.symbol())?,
            Some(self.symbol_id),
        )?;
        Ok(qty.as_scaled())
    }

    /// The ticks of a positive price of this pair: see
    /// [`Self::price_as_given`].
    fn price_ticks(&self, price: &Price) -> Result<i64> {
        let ticks = self.price_as_given(price)?;
        if ticks <= 0 {
            return Err(Error::validation("tradews price must be positive"));
        }
        Ok(ticks)
    }

    /// The ticks of a price of this pair, positive or not. Ticks have the
    /// fixed scale of 1e9 for every pair, so a price has no scale to
    /// mismatch; as on the Orders API, a symbol it carries must be the
    /// pair's, and the venue checks the pair's tick size.
    fn price_as_given(&self, price: &Price) -> Result<i64> {
        price.compatible_with(self.symbol_for("price", price.symbol())?)?;
        Ok(price.as_ticks())
    }

    fn check_replace(&self, qty: Option<&Quantity>, price: Option<&Price>) -> Result<()> {
        if qty.is_none() && price.is_none() {
            return Err(Error::validation(
                "tradews modification changes the price, the quantity or both",
            ));
        }
        if let Some(qty) = qty {
            self.qty_scaled(qty)?;
        }
        if let Some(price) = price {
            self.price_ticks(price)?;
        }
        Ok(())
    }
}

impl PostOnlyOrder {
    pub(crate) fn check(&self, pairs: &dyn Pairs) -> Result<(i64, i64)> {
        check_symbol(self.symbol_id)?;
        new_client_order_id(&self.client_order_id)?;
        let pair = Pair::of(pairs, self.symbol_id)?;
        Ok((pair.price_ticks(&self.price)?, pair.qty_scaled(&self.qty)?))
    }

    /// The order as a [`BatchCreateOrders`] item sends it: its price ticks,
    /// its scaled quantity and its client order ID. The server answers a
    /// symbol ID of 0, a price or quantity that is not positive and a client
    /// order ID that breaks its rule for that item alone, so each is sent as
    /// given. A pair the catalog does not list, and a quantity of another
    /// pair, domain or scale, are refused before sending; with a symbol ID
    /// of 0 nothing checks a quantity's scale, so only one without a scale
    /// is sent.
    pub(crate) fn batch_item(&self, pairs: &dyn Pairs) -> Result<(i64, i64, String)> {
        crate::services::correlation_id::refuse_whitespace_only_client_order_id(
            &self.client_order_id,
        )?;
        let client_order_id =
            crate::services::batch_item::client_order_id_as_given(Some(&self.client_order_id));
        if self.symbol_id == 0 {
            if self.qty.domain() != QuantityDomain::OrderBase || self.qty.scale().is_some() {
                return Err(Error::validation(
                    "tradews quantity of an order without a pair must carry no scale: \
                     no pair's scale checks it",
                ));
            }
            return Ok((self.price.as_ticks(), self.qty.as_scaled(), client_order_id));
        }
        let pair = Pair::of(pairs, self.symbol_id)?;
        Ok((
            pair.price_as_given(&self.price)?,
            pair.qty_as_given(&self.qty)?,
            client_order_id,
        ))
    }
}

impl ModifyOrder {
    pub(crate) fn check(&self, pairs: &dyn Pairs) -> Result<()> {
        check_correlation(self.correlation_id)?;
        check_symbol(self.symbol_id)?;
        check_ref(&self.order)?;
        Pair::of(pairs, self.symbol_id)?.check_replace(self.qty.as_ref(), self.price.as_ref())
    }
}

impl CancelAllOrders {
    pub(crate) fn check(&self) -> Result<()> {
        check_correlation(self.correlation_id)?;
        if self.symbol_ids.len() > MAX_CANCEL_ALL_SYMBOLS {
            return Err(Error::validation(format!(
                "tradews cancel-all names at most {MAX_CANCEL_ALL_SYMBOLS} pairs"
            )));
        }
        self.symbol_ids.iter().try_for_each(|id| check_symbol(*id))
    }
}

impl BatchCreateOrders {
    /// The batch's own rules. Each order's mistakes the server answers for
    /// that order alone are sent ([`PostOnlyOrder::batch_item`]).
    pub(crate) fn check(&self) -> Result<()> {
        check_correlation(self.correlation_id)?;
        if self.orders.is_empty() || self.orders.len() > MAX_BATCH_CREATE {
            return Err(Error::validation(format!(
                "tradews batch create carries 1 to {MAX_BATCH_CREATE} orders"
            )));
        }
        Ok(())
    }
}

impl BatchReplaceOrders {
    pub(crate) fn check(&self, pairs: &dyn Pairs) -> Result<()> {
        check_correlation(self.correlation_id)?;
        check_symbol(self.symbol_id)?;
        if self.items.is_empty() || self.items.len() > MAX_BATCH_REPLACE {
            return Err(Error::validation(format!(
                "tradews batch replace carries 1 to {MAX_BATCH_REPLACE} items"
            )));
        }
        // The pair is the batch's own: its refusal names no item.
        let pair = Pair::of(pairs, self.symbol_id)?;
        self.items.iter().enumerate().try_for_each(|(index, item)| {
            check_ref(&item.order)
                .and_then(|()| pair.check_replace(item.qty.as_ref(), item.price.as_ref()))
                .map_err(|err| at_item(index, err))
        })
    }
}

impl BatchCancelOrders {
    pub(crate) fn check(&self) -> Result<()> {
        check_correlation(self.correlation_id)?;
        if self.items.is_empty() || self.items.len() > MAX_BATCH_CANCEL {
            return Err(Error::validation(format!(
                "tradews batch cancel carries 1 to {MAX_BATCH_CANCEL} items"
            )));
        }
        self.items.iter().enumerate().try_for_each(|(index, item)| {
            check_symbol(item.symbol_id)
                .and_then(|()| check_ref(&item.order))
                .map_err(|err| at_item(index, err))
        })
    }
}

/// The whole seconds of a cancel-all-after timeout: zero, or 10 to 120.
fn timer_seconds(timeout: Duration) -> Result<u32> {
    if timeout.is_zero() {
        return Ok(0);
    }
    if timeout.subsec_nanos() != 0
        || timeout < MIN_CANCEL_ALL_AFTER
        || timeout > MAX_CANCEL_ALL_AFTER
    {
        return Err(Error::validation(
            "tradews cancel-all-after timeout must be zero or whole seconds from 10 to 120",
        ));
    }
    Ok(timeout.as_secs() as u32)
}
