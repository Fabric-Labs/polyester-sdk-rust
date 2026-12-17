//! Profit and loss models (`pnl.v1.ProfitAndLossService`).
//!
//! Figures are in USD. Every amount and quantity is an exact base-10 decimal
//! string, signed where its field says so: parse it with a decimal type such
//! as `rust_decimal::Decimal`, never a float. An optional figure is `None`
//! when a price it needs is not available, which is distinct from `"0"`;
//! `notices` then says what the figures leave out.
//!
//! Notices are the contract's `ProfitAndLossNotice` values without their
//! prefix, in lower case: `price_unavailable`, `mark_unavailable`,
//! `unclassified_transfer`, `quantity_shortfall`, `equity_unavailable`,
//! `flow_unvalued`, `sharpe_insufficient_days`, `sharpe_zero_variance` (a
//! complete sample of at least 14 daily returns that were all equal, so the
//! Sharpe ratio is undefined), `closed_trade_coverage_unavailable` (order
//! history does not cover the
//! period, so the closed-sell figures are omitted) and
//! `closed_trades_pending_publication` (the closed-sell figures await their
//! first publication); a value newer than this SDK reads `unknown(<n>)`.
//! Products read `spot`.
//!
//! A dust conversion counts as a sale of the balances it converts. Its
//! proceeds, the asset received plus the fee charged, valued at the received
//! asset's USD price when the conversion completed, are shared among the
//! converted balances in proportion to their quoted values: each realizes its
//! share minus its average cost, and the fee is a realized expense in
//! `realized_pnl_usd` and `fees_usd`. The asset received has a known cost, its
//! USD value at completion. A converted balance whose cost is unknown leaves
//! the holding's `untracked_quantity` and realizes nothing, as a sell of such
//! coins does. Net flows do not change, and no market lists the conversion.
//!
//! The closed-sell figures (`closed_trade_count`, `win_rate_pct` and the
//! rest) count completed sells: a partially filled sell closes on the day it
//! finishes or is cancelled. They are present exactly when
//! `closed_trades_as_of` is, which is at or before `as_of`. Sells closing
//! between the two timestamps can show in realized PnL and not yet in the
//! closed figures, so show `closed_trades_as_of` beside the win rate. A
//! count of `Some(0)` with its timestamp means the account had no
//! qualifying close; `None` means the figure is not available.
//!
//! For daily figures, the timestamps are on each
//! [`DailyProfitAndLossPage`] and can differ between pages. The
//! [`crate::services::ProfitAndLossService::daily`] stream yields the days
//! only, without them: to show a day's win rate with its
//! `closed_trades_as_of`, page with
//! [`crate::services::ProfitAndLossService::list_daily`] and read the
//! timestamps of the page the day came from.

use buffa_types::google::protobuf::Timestamp;
use std::time::SystemTime;

/// The period a profit and loss read covers. Every window ends now and
/// starts at 00:00 UTC of a day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProfitAndLossWindow {
    /// Since 00:00 UTC today.
    Today,
    /// Today and the 6 days before it.
    Days7,
    /// Today and the 29 days before it.
    Days30,
    /// Since 00:00 UTC of the day of the account's (or the selected
    /// sub-account's) first trade or transfer.
    Lifetime,
}

/// The period [`crate::services::ProfitAndLossService::get_trading_statistics`]
/// reports: a fixed window, or explicit UTC days, for example one bot run on
/// a reused sub-account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TradingStatisticsPeriod {
    /// A window that ends now.
    Window(ProfitAndLossWindow),
    /// The UTC days from `start_time` up to `end_time`. Both bounds are
    /// 00:00 UTC of a day; any other is refused before sending.
    Range {
        /// The first day, inclusive. The API refuses a day after today.
        start_time: SystemTime,
        /// The first day to leave out, exclusive, after `start_time`. `None`
        /// includes the latest published day; the API caps a later end there.
        end_time: Option<SystemTime>,
    },
}

impl From<ProfitAndLossWindow> for TradingStatisticsPeriod {
    fn from(window: ProfitAndLossWindow) -> Self {
        Self::Window(window)
    }
}

/// A product a profit and loss read can be limited to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProfitAndLossProduct {
    Spot,
}

/// The account's profit and loss over a window
/// ([`crate::services::ProfitAndLossService::get`]).
#[derive(Debug, Clone, PartialEq)]
pub struct ProfitAndLoss {
    /// Start of the window (UTC), inclusive.
    pub window_start: Option<Timestamp>,
    /// When the figures were last published. Trades and transfers settled
    /// shortly before may not be included yet.
    pub as_of: Option<Timestamp>,
    /// Time of the prices that value the holdings now: the close of the
    /// latest complete minute.
    pub mark_time: Option<Timestamp>,
    /// `realized_pnl_usd` plus the change in unrealized PnL over the window,
    /// with deposits, withdrawals and transfers neutral. Signed.
    pub pnl_usd: Option<String>,
    /// Realized PnL of the window's trades, after their fees, and of the
    /// window's dust conversions (see the module docs). Signed.
    pub realized_pnl_usd: String,
    /// Change in unrealized PnL from the window's start to now, net of
    /// transfers in and out. Signed.
    pub unrealized_pnl_change_usd: Option<String>,
    /// Unrealized PnL of the holdings now. Signed.
    pub unrealized_pnl_usd: Option<String>,
    /// Fees paid net of rebates, dust conversion fees included; negative when
    /// rebates exceed fees.
    pub fees_usd: String,
    /// Traded volume, non-negative.
    pub volume_usd: String,
    /// PnL by product.
    pub products: Vec<ProductProfitAndLoss>,
    /// Realized PnL by market, ordered by symbol ID; never a dust conversion.
    /// Limited to one market when the read names one; the totals and holdings
    /// never are.
    pub markets: Vec<MarketProfitAndLoss>,
    /// Assets held now, ordered by asset ID.
    pub holdings: Vec<HoldingProfitAndLoss>,
    /// What the figures leave out, if anything (see the module docs).
    pub notices: Vec<String>,
}

/// The profit and loss of one product over the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductProfitAndLoss {
    /// `spot`; `unknown(<n>)` for a product newer than this SDK.
    pub product: String,
    /// Realized PnL after fees. Signed.
    pub realized_pnl_usd: String,
    /// Fees paid net of rebates. Signed.
    pub fees_usd: String,
    /// Traded volume, non-negative.
    pub volume_usd: String,
}

/// The realized side of one spot market over the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarketProfitAndLoss {
    pub symbol_id: u32,
    /// `spot`; `unknown(<n>)` for a product newer than this SDK.
    pub product: String,
    /// Realized PnL of the market's trades after their fees: each sale
    /// realizes its proceeds minus the average cost of what it sold, and
    /// each fee is a realized expense. Signed.
    pub realized_pnl_usd: String,
    /// Fees paid net of rebates. Signed.
    pub fees_usd: String,
    /// Traded volume, valued at execution time; non-negative.
    pub volume_usd: String,
    /// The account's fills in the market.
    pub trade_count: u64,
}

/// One asset the account holds now. Quantities are in whole units of the
/// asset, non-negative.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldingProfitAndLoss {
    pub asset_id: u32,
    /// Quantity held: the quantity with a known cost plus
    /// `untracked_quantity`.
    pub position_quantity: String,
    /// Quantity whose cost is unknown, such as deposited coins. It never
    /// counts toward PnL.
    pub untracked_quantity: String,
    /// Cost of the quantity with a known cost, fees in the asset included;
    /// non-negative. The asset a dust conversion pays adds its USD value when
    /// the conversion completed.
    pub cost_usd: String,
    /// Average entry price per unit; `None` when no quantity has a known
    /// cost.
    pub entry_price_usd: Option<String>,
    /// Current price per unit; `None` when not available. It is set whenever
    /// a price is available, also when no quantity has a known cost: value
    /// the holding as the whole `position_quantity` at this price.
    pub mark_price_usd: Option<String>,
    /// Unrealized PnL of the quantity with a known cost only: that quantity
    /// at `mark_price_usd`, minus `cost_usd`. Signed; `None` when no quantity
    /// has a known cost or `mark_price_usd` is `None`, and `Some("0")` is a
    /// calculated zero. Read it apart from `mark_price_usd`: either can be
    /// present without the other.
    pub unrealized_pnl_usd: Option<String>,
}

/// One UTC day of an account. A day's return is
/// `(end - start - flow) / (start + flow / 2)` of its `start_equity_usd`,
/// `end_equity_usd` and `net_flow_usd`. A day that starts with no equity
/// starts at its first deposit, with return `(end - flow) / flow`.
#[derive(Debug, Clone, PartialEq)]
pub struct DailyProfitAndLoss {
    /// The day, at 00:00 UTC.
    pub day: Option<Timestamp>,
    /// `realized_pnl_usd` plus the change in unrealized PnL from the previous
    /// day's close to this day's close, with transfers neutral. Signed.
    pub pnl_usd: Option<String>,
    /// Realized PnL of the day's trades, after fees. Signed.
    pub realized_pnl_usd: String,
    /// Unrealized PnL of the holdings at the day's close; `None` when a price
    /// it needs is not available, as for today before it closes.
    pub unrealized_pnl_at_close_usd: Option<String>,
    /// Fees paid net of rebates. Signed.
    pub fees_usd: String,
    /// Traded volume, non-negative.
    pub volume_usd: String,
    /// The account's fills in the day.
    pub trade_count: u64,
    /// What the day's figures leave out, if anything (see the module docs).
    pub notices: Vec<String>,
    /// Equity at the 00:00 UTC that starts the day: everything the account
    /// owns, funds reserved by open orders and pending withdrawals included,
    /// valued at that time's prices. It equals the previous day's
    /// `end_equity_usd`; non-negative. `None` with `equity_unavailable` when a
    /// price it needs is not available, or after a day with
    /// `unclassified_transfer` or `quantity_shortfall`.
    pub start_equity_usd: Option<String>,
    /// Equity at the 00:00 UTC that ends the day, valued as
    /// `start_equity_usd`; also `None` for today until the day closes.
    pub end_equity_usd: Option<String>,
    /// Deposits and transfers in minus withdrawals and transfers out, each
    /// valued when it settled. Transfers between the main account and its own
    /// sub-accounts count for a single sub-account and cancel out for the
    /// main account. A dust conversion is not a flow. Signed.
    pub net_flow_usd: Option<String>,
    /// Sells completed this day with a known cost and a USD value,
    /// break-even sells included (see the module docs on closed-sell
    /// figures).
    pub closed_trade_count: Option<u64>,
    /// Of `closed_trade_count`, those with a strictly positive profit after
    /// their share of fees.
    pub winning_trade_count: Option<u64>,
    /// Sells completed this day for which every unit had an unknown cost.
    pub untracked_closed_trade_count: Option<u64>,
    /// Sells completed this day whose earlier orders precede the available
    /// order history.
    pub pre_coverage_closed_trade_count: Option<u64>,
    /// Sells completed this day with a known cost but no USD price.
    pub unvalued_closed_trade_count: Option<u64>,
    /// `winning_trade_count` in percent of `closed_trade_count` (`"62.5"` is
    /// 62.5%); `None` when the count is zero or not available.
    pub win_rate_pct: Option<String>,
    /// Largest fall in percent of the flow-adjusted return from an earlier
    /// peak, from the first requested day through this day's close;
    /// non-negative. `None` before the day's final close, before funding, or
    /// when equity or net flow is not available in the period.
    pub max_drawdown_pct: Option<String>,
    /// Annualized Sharpe ratio at this day's final close, over the trailing
    /// 30 UTC days from the requested start on, as
    /// [`TradingStatistics::sharpe`]. Signed; `None` below 14 usable daily
    /// returns, when they are all equal (notice `sharpe_zero_variance`) or as
    /// there.
    pub sharpe: Option<String>,
    /// Usable daily returns in this close's Sharpe sample, 0 to 30.
    pub sharpe_days: u32,
}

/// One page of days ([`crate::services::ProfitAndLossService::list_daily`]),
/// oldest first. Every day of the range is listed, days without activity
/// included, through the current UTC day: days after the current UTC day are
/// not listed, and a range that starts after today returns no days and no
/// `next_page_token`, with `as_of` set. Read each row's `day` rather than
/// counting rows. `as_of` and `closed_trades_as_of` hold for this page's days
/// and can change on the next page;
/// [`crate::services::ProfitAndLossService::daily`] does not yield them.
#[derive(Debug, Clone, PartialEq)]
pub struct DailyProfitAndLossPage {
    pub days: Vec<DailyProfitAndLoss>,
    /// Continues the list with the same account and days; empty on the last
    /// page.
    pub next_page_token: String,
    /// Time through which the inputs of the latest publication were observed.
    pub as_of: Option<Timestamp>,
    /// Time through which the inputs of the closed-sell figures were
    /// observed; `None` exactly when those figures are absent.
    pub closed_trades_as_of: Option<Timestamp>,
}

/// The account's trading over a window or range
/// ([`crate::services::ProfitAndLossService::get_trading_statistics`]).
///
/// The trade count, volume, fees and realized PnL cover the period, today
/// included, and follow its market and product filters; a dust conversion
/// counts in the fees and realized PnL only without a market filter. The
/// return figures
/// cover closed UTC days only (the last 7 or 30 for `Days7` and `Days30`,
/// every closed day for `Lifetime`, none for `Today`, the range's closed
/// days for a range) and the whole account, whatever the filters select.
/// The closed-sell figures are described in the module docs.
#[derive(Debug, Clone, PartialEq)]
pub struct TradingStatistics {
    /// Start of the period (UTC), inclusive.
    pub window_start: Option<Timestamp>,
    /// Time through which the inputs of the latest publication were
    /// observed. A sell closing can advance it even when realized PnL is
    /// unchanged.
    pub as_of: Option<Timestamp>,
    /// The account's fills in the period.
    pub trade_count: u64,
    /// Traded volume, non-negative.
    pub volume_usd: String,
    /// Fees paid net of rebates. Signed.
    pub fees_usd: String,
    /// Realized PnL of the window's trades, after fees. Signed.
    pub realized_pnl_usd: String,
    /// What the figures leave out, if anything (see the module docs).
    pub notices: Vec<String>,
    /// Time-weighted return in percent (`"1.25"` is 1.25%), its daily returns
    /// compounded so deposits and withdrawals are not gains or losses.
    /// Signed. `None` when a day's equity or net flow is not available, or
    /// the window has no closed day.
    pub return_pct: Option<String>,
    /// Largest fall in percent of the compounded return from a previous peak,
    /// at day closes; non-negative. `None` as `return_pct` is.
    pub max_drawdown_pct: Option<String>,
    /// Annualized Sharpe ratio, a plain ratio: the mean daily return over
    /// its sample standard deviation, times the square root of 365, with no
    /// risk-free rate. Its sample is the trailing 30 UTC days ending at the
    /// last final close, whatever the period (a 7-day window can use 30
    /// returns); a range leaves out days before its start. Signed. `None`
    /// below 14 usable daily returns (notice `sharpe_insufficient_days`),
    /// when a complete sample's returns are all equal (notice
    /// `sharpe_zero_variance`, with `sharpe_days` the sample's size), for
    /// `Today`, or when equity or net flow
    /// is not available: show it as unavailable, never as 0.
    pub sharpe: Option<String>,
    /// The daily returns `return_pct` and `max_drawdown_pct` are based on:
    /// the period's closed days from the account's first deposit on.
    pub return_days: u32,
    /// Usable daily returns in the Sharpe sample, 0 to 30: show the ratio as
    /// based on this many days. A funded day with a zero return counts; days
    /// before the first funding do not.
    pub sharpe_days: u32,
    /// Sells completed in the period with a known cost and a USD value,
    /// break-even sells included.
    pub closed_trade_count: Option<u64>,
    /// Of `closed_trade_count`, those with a strictly positive profit after
    /// their share of fees.
    pub winning_trade_count: Option<u64>,
    /// Sells completed in the period for which every unit had an unknown
    /// cost.
    pub untracked_closed_trade_count: Option<u64>,
    /// Sells completed in the period whose earlier orders precede the
    /// available order history.
    pub pre_coverage_closed_trade_count: Option<u64>,
    /// Sells completed in the period with a known cost but no USD price.
    pub unvalued_closed_trade_count: Option<u64>,
    /// `winning_trade_count` in percent of `closed_trade_count` (`"62.5"` is
    /// 62.5%); `None` when the count is zero or not available.
    pub win_rate_pct: Option<String>,
    /// Highest realized profit after fees of a qualifying sell, in USD.
    /// Signed; `None` when there was none.
    pub best_closed_trade_pnl_usd: Option<String>,
    /// Lowest realized profit after fees of a qualifying sell, in USD.
    /// Signed; `None` when there was none.
    pub worst_closed_trade_pnl_usd: Option<String>,
    /// Time through which the inputs of the closed-sell figures were
    /// observed, at or before `as_of`; `None` exactly when those figures are
    /// absent.
    pub closed_trades_as_of: Option<Timestamp>,
    /// For a read of one market whose period starts before its order history
    /// does, the earliest covered time; `None` for a read of every market or
    /// when the start is unknown.
    pub coverage_start_time: Option<Timestamp>,
}
