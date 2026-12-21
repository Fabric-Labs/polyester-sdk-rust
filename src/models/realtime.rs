//! Realtime publication models (Go `models/realtime.go` parity).

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceQtyPair {
    pub price_ticks: i64,
    pub qty_scaled: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderBookDeltaUpdate {
    pub symbol_id: u32,
    pub book_seq_start: u64,
    pub book_seq_end: u64,
    pub reset: bool,
    pub bids: Vec<PriceQtyPair>,
    pub asks: Vec<PriceQtyPair>,
    /// The server's best-effort time of this update; `None` when the server
    /// sent none, never the local receipt time. Its precision is the
    /// platform's `SystemTime`: the server's nanoseconds on Unix-like targets,
    /// truncated to 100 ns intervals on Windows.
    pub ts: Option<std::time::SystemTime>,
}

/// One delivery of an account's live order stream
/// ([`crate::services::OrdersService::subscribe`]).
#[derive(Debug, Clone)]
pub enum PrivateOrdersEvent {
    /// The server confirmed the subscription. Sent again after every
    /// reconnect or resubscribe that followed a [`Self::Disconnected`].
    Connected,
    /// The account's full live view, ascending by order ID. Replace local
    /// state with it: orders missing from it left the live view.
    Snapshot(Vec<crate::models::Order>),
    /// One change, applied whole.
    Unit(OrdersUnit),
    /// The stream reached the account's read boundary, sampled when the
    /// server received the subscription: from now on it reflects at least
    /// every acknowledgement and order read made before the subscription.
    /// Wait for it before relying on the stream. Sent once per server
    /// subscription, so again after a reconnect or resubscribe; a consumer
    /// that joins a ready stream gets it right after its catch-up snapshot.
    Ready,
    /// Some or all of the account's live view is temporarily not current, or
    /// all of it is current again. Sent once per change. A reconnect or
    /// resubscribe keeps the report: the view stays stale until the new
    /// subscription's [`Self::Ready`] with no new report before it, or until
    /// the server reports the view current. The stream recovers by itself.
    Stale(OrdersStale),
    /// The connection or subscription carrying the stream dropped. It resumes
    /// from the last applied position by itself unless an [`Self::Error`]
    /// ended the stream.
    Disconnected,
    /// A stream error. A terminal error is followed by
    /// [`Self::Disconnected`] and the end of the stream.
    Error(crate::errors::Error),
}

/// Freshness of an account's live order view.
///
/// A later stale report replaces the earlier reason and order IDs, also
/// across a reconnect. A report with `stale` false means the whole view is
/// current again, which a reconnect alone never implies. A quiet resume, a
/// Ready with no Unavailable before it, reports the view current, and an
/// Unavailable the server sends after that Ready makes it stale again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrdersStale {
    pub stale: bool,
    /// Why, in lowercase: `view_behind`, `not_ready`, `failover`,
    /// `boundary_unavailable`, `order_unavailable`, or `UNKNOWN(<number>)`.
    /// Empty when the server gives no reason and when `stale` is false.
    pub reason: String,
    /// For `order_unavailable`: public IDs of the orders whose current state
    /// is unknown, ascending. Their rows show an earlier state, or none yet;
    /// the rest of the view is current and units keep arriving. Empty for
    /// every other reason, which covers the whole view, even when the frame
    /// carries order IDs.
    pub order_ids: Vec<String>,
}

/// One change to an account's live order view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrdersUnit {
    /// Each changed order, complete. Replace the local copy by `order_id`. A
    /// higher `version` is always newer. The version does not cover
    /// `fee_total`, which stream orders leave unset, so a read with the same
    /// `version` can carry a fee total this copy lacks.
    pub orders: Vec<crate::models::Order>,
    /// Public IDs of orders that left the live view. A removal is not a
    /// cancellation: ended orders stay readable through the order reads.
    pub removed_order_ids: Vec<String>,
    /// What happened, in order and never coalesced.
    pub events: Vec<OrderUnitEvent>,
}

/// One event inside an [`OrdersUnit`].
///
/// Event kinds this SDK does not know yet are skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
// An order event outweighs an outcome, but boxing it would change how callers
// match it; units carry a handful of events.
#[allow(clippy::large_enum_variant)]
pub enum OrderUnitEvent {
    Order(OrderStreamEvent),
    Outcome(OrderCommandOutcome),
}

/// Something that happened to an order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderStreamEvent {
    pub order_id: String,
    pub version: u32,
    /// `accepted`, `filled`, `canceled`, `rejected`, `replaced`,
    /// `attached_risk`, or `UNKNOWN(<number>)` for a future kind.
    pub kind: String,
    /// For a `rejected` event, the order's
    /// [`reject_reason`](crate::models::Order::reject_reason): the order error
    /// code the Orders API returns for the same refusal as a short lowercase
    /// label (for example `post_only_cross`). `None` otherwise.
    pub reject_reason: Option<String>,
    /// For a `canceled` event, the order's
    /// [`cancel_reason`](crate::models::Order::cancel_reason) (for example
    /// `user_request`); also set on the `replaced` event of the order a
    /// replace ended (`replaced`). `None` otherwise,
    /// including the `replaced` event that installs the successor.
    pub cancel_reason: Option<String>,
    /// The successor's public ID for a `replaced` event.
    pub replacement_order_id: Option<String>,
    /// The execution for a `filled` event.
    pub fill: Option<OrderFill>,
    /// The order's original side, `buy` or `sell`, also on an auction fill;
    /// `""` when unset, or `UNKNOWN(<number>)`.
    pub side: String,
    /// The base quantity executed across the order's replace lineage after
    /// this event; `None` when the event does not carry it. Its scale is set
    /// as `fill`'s quantity's is.
    pub cumulative_qty: Option<crate::types::Quantity>,
}

/// One execution of an order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderFill {
    /// The user trade's `match_id`.
    pub match_id: String,
    pub ordinal: u32,
    /// `maker`, `taker`, `auction` (a call auction fill: neither order took
    /// liquidity), or `UNKNOWN(<number>)`.
    pub role: String,
    /// Filled base quantity. The wire does not carry its scale: with the
    /// catalogs loaded, `orders().subscribe` sets the pair's base quantity
    /// scale from the changed order in the same unit.
    pub qty: Option<crate::types::Quantity>,
    pub price: Option<crate::types::Price>,
}

/// The outcome of an order command that changed no order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderCommandOutcome {
    /// `amend_rejected`, `cancel_rejected`, `replace_rejected`, `rejected`,
    /// `cancel_all_done`, or `UNKNOWN(<number>)`.
    pub kind: String,
    pub order_id: Option<String>,
    pub new_order_id: Option<String>,
    pub client_order_id: String,
    /// The order error code the Orders API returns for the same refusal, as
    /// a short lowercase label without its `ERROR_CODE_` prefix (for example
    /// `order_unknown`), `UNKNOWN(<number>)` for a code this SDK does not
    /// know, or empty when none applies.
    pub reason: String,
}
