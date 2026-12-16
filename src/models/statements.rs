//! Account statements (`ledger.read.v1.StatementExportService`).
//!
//! A statement file is RFC 4180 CSV text in UTF-8 with CRLF line endings
//! unless the export asked for XLSX or PDF ([`StatementExportFormat`]):
//! an account statement, a ledger, balances, an order history or a trade
//! history, by [`StatementExport::export_type`]. Read its columns by header name, with
//! [`crate::codecs::decode::parse_statement_csv`],
//! [`crate::codecs::decode::parse_ledger_csv`] or
//! [`crate::codecs::decode::parse_balances_csv`]: later releases may append
//! columns.

use buffa_types::google::protobuf::Timestamp;
use std::fmt;

/// The kind of file a statement export produces, which
/// [`crate::services::CreateStatementExportOptions::export_type`] requires.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatementExportType {
    /// Account statement: one row per entry, account bucket and asset, with
    /// the entry's net amount, the fees paid and the balance after it. Read
    /// it with [`crate::codecs::decode::parse_statement_csv`].
    AccountStatement,
    /// Ledger: one row per ledger movement, each transfer leg on its own,
    /// with its transfer reason, side, counterparty and the balance after
    /// it. Read it with [`crate::codecs::decode::parse_ledger_csv`].
    Ledger,
    /// Balances: one row per account bucket and asset, with its balance at
    /// the start and at the end of the period and the period's credits and
    /// debits. Read it with [`crate::codecs::decode::parse_balances_csv`].
    /// Its period must start inside the account history, or the create is
    /// refused ([`crate::Error::is_statement_history_unavailable`]).
    Balances,
    /// Order history: one row per terminal spot order, selected by terminal
    /// time, oldest first. It keeps one market with
    /// [`crate::services::CreateStatementExportOptions::symbol`] or
    /// [`crate::services::CreateStatementExportOptions::symbol_id`]. This SDK
    /// has no parser for it.
    OrderHistory,
    /// Trade history: one row per settled spot fill, selected by execution
    /// time, oldest first. It keeps one market with
    /// [`crate::services::CreateStatementExportOptions::symbol`] or
    /// [`crate::services::CreateStatementExportOptions::symbol_id`]. This SDK
    /// has no parser for it.
    TradeHistory,
}

impl StatementExportType {
    /// `"account_statement"`, `"ledger"`, `"balances"`, `"order_history"`
    /// or `"trade_history"`, as [`StatementExport::export_type`] reads it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AccountStatement => "account_statement",
            Self::Ledger => "ledger",
            Self::Balances => "balances",
            Self::OrderHistory => "order_history",
            Self::TradeHistory => "trade_history",
        }
    }
}

/// The file format of a statement export,
/// [`crate::services::CreateStatementExportOptions::format`]: CSV, the
/// default, or XLSX, for every type, or PDF, for an account statement only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StatementExportFormat {
    /// RFC 4180 CSV text; read it with the `parse_*_csv` functions.
    Csv,
    /// A PDF document, for [`StatementExportType::AccountStatement`] only. It
    /// holds at most 20,000 rows, and an export with more fails with
    /// `too_large`.
    Pdf,
    /// An Excel (XLSX) workbook, for every type: one worksheet with the CSV
    /// file's fields in the same order, of at most 1,048,575 data rows. An
    /// export with more fails with `too_large`. Amounts are numbers with up
    /// to 15 significant digits, times are UTC date-times truncated to
    /// milliseconds, and IDs are text. Use CSV for exact amounts and times.
    /// The `parse_*_csv` functions do not read it.
    Xlsx,
}

impl StatementExportFormat {
    /// `"csv"`, `"pdf"` or `"xlsx"`, as [`StatementExport::format`] reads it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Pdf => "pdf",
            Self::Xlsx => "xlsx",
        }
    }
}

/// One account statement row ([`StatementExportType::AccountStatement`]): the
/// effect of one ledger entry on one account bucket in one asset. Amounts are exact decimal strings in whole units of the
/// asset, with up to 18 fractional digits; never parse them as floats. For
/// consecutive rows of the same bucket and asset, `balance` equals the
/// previous `balance` plus `amount` minus `fee`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StatementRow {
    /// Entry time (the `time` column), in UTC to the microsecond.
    pub time: Timestamp,
    /// Entry identifier: the transfer ID of the entry's first leg on the
    /// account within the export's period, kept as the file writes it. A file
    /// written from devnet 0.94.2 on spells it as REST does, `xfr_` and the
    /// base58 of the 128-bit value (`xfr_26eXRnDcxksa`); an older file, as a
    /// decimal string. The transfer history
    /// ([`crate::models::LedgerTransfer::transfer_id`]) writes the `xfr_`
    /// form: compare an `xfr_` value as written, and turn a decimal one into
    /// it with [`crate::codecs::format_transfer_ref`]. It is the same
    /// whichever asset the export keeps. A period boundary can fall between
    /// the legs of one entry: each export then holds its own part of it,
    /// under the `transfer_id` of that part's first leg, so do not join rows
    /// of different periods on `entry_id` alone.
    pub entry_id: String,
    /// The `type` column: `trade` for a trade's settlement and its fees,
    /// otherwise the entry's transfer reason, such as `deposit`, `withdraw`,
    /// `internal_transfer`, `funding_to_trading` or `system_adjustment`.
    pub kind: String,
    /// Account bucket: `funding` or `trading`.
    pub account: String,
    /// Asset symbol.
    pub asset: String,
    /// Signed balance change of the entry, excluding `fee`; fees the account
    /// receives are included here.
    pub amount: String,
    /// Fees the account paid in the asset for the entry; `0` when none.
    pub fee: String,
    /// Bucket balance in the asset after the entry.
    pub balance: String,
    /// Correlation ID shared by related transfer legs (a trade's match ID);
    /// empty when unavailable.
    pub link_id: String,
    /// Public lifecycle flow ID of a deposit, withdrawal or internal
    /// transfer linked to the entry before the export was created; empty for
    /// other entries and in a statement without the column. A flow linked
    /// later, which the transfer history then shows, is not in the file: a
    /// new export shows it.
    pub flow_id: String,
    /// The export's reporting currency, such as `USD`, when it was created
    /// valued ([`crate::services::CreateStatementExportOptions::reporting_currency`]);
    /// empty for an unvalued file, which has none of the columns below.
    pub reporting_currency: String,
    /// The asset's price in the reporting currency at the row's time, an
    /// exact decimal: the latest available close of the asset's USD index
    /// price for a minute ending at or before that time and at most 24 hours
    /// before the start of the UTC minute containing it. A price made of two
    /// index prices, the asset's USDT price times USDT's USD price, is their
    /// product. `None` without a price in that window, or in an unvalued
    /// file; never read as zero.
    pub price: Option<String>,
    /// `amount` times `price`, rounded once to 18 fractional digits (down,
    /// or away from zero for a negative amount). `Some("0")` for a zero
    /// amount even without a price; otherwise `None` without a price.
    pub value: Option<String>,
    /// `fee` times `price`, rounded as `value` is. `None` without a price,
    /// except `Some("0")` for a zero fee.
    pub fee_value: Option<String>,
    /// The end of the priced minute, in UTC: an entry at 05:37:02
    /// reads 05:37:00 of that day at the latest, and 05:37:00 of the day
    /// before at the earliest. A price made of two index prices carries the
    /// older one's minute end. `None` without a price.
    pub price_time: Option<Timestamp>,
}

/// One ledger row ([`StatementExportType::Ledger`]): one ledger movement, one
/// transfer leg on the account, as the transfer history returns it. A
/// trade's settlement is several rows, such as its base and quote legs and
/// each fee. Amounts are exact decimal strings in whole units of the asset,
/// with up to 18 fractional digits; never parse them as floats. For
/// consecutive rows of the same bucket and asset, `balance` equals the
/// previous `balance` plus `amount`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LedgerRow {
    /// Transfer time (the `time` column), in UTC to the microsecond.
    pub time: Timestamp,
    /// Transfer identifier, kept as the file writes it: from devnet 0.94.2 on,
    /// `xfr_` and the base58 of the 128-bit value, as REST spells it; in an
    /// older file, a decimal string. The transfer history
    /// ([`crate::models::LedgerTransfer::transfer_id`]) writes the `xfr_`
    /// form: compare an `xfr_` value as written, and turn a decimal one into
    /// it with [`crate::codecs::format_transfer_ref`]. With `account` and
    /// `side` it identifies the row.
    pub transfer_id: String,
    /// Account bucket: `funding` or `trading`.
    pub account: String,
    /// Asset symbol.
    pub asset: String,
    /// The `type` column: the transfer reason, such as `trade_base`,
    /// `trade_quote`, `maker_fee`, `taker_fee`, `rebate`, `deposit`,
    /// `withdraw`, `internal_transfer` or `funding_to_trading`.
    pub kind: String,
    /// `debit` when the movement takes from the account bucket, `credit`
    /// when it adds to it.
    pub side: String,
    /// Signed balance change: negative for a debit, positive for a credit.
    pub amount: String,
    /// Kind of the transfer's other side: `funding_account`,
    /// `trading_account`, `external_address`, `private_counterparty`,
    /// `fee_account` or `system_account`; empty when unknown.
    pub counterparty: String,
    /// Bucket balance in the asset after the movement.
    pub balance: String,
    /// Correlation ID shared by related transfer legs (a trade's match ID);
    /// empty when unavailable.
    pub link_id: String,
    /// Public lifecycle flow ID of a transfer linked to a chain lifecycle
    /// flow before the export was created; empty otherwise, as for
    /// [`StatementRow::flow_id`].
    pub flow_id: String,
    /// The export's reporting currency, such as `USD`, when it was created
    /// valued ([`crate::services::CreateStatementExportOptions::reporting_currency`]);
    /// empty for an unvalued file, which has none of the columns below.
    pub reporting_currency: String,
    /// The asset's price in the reporting currency at the row's time, an
    /// exact decimal: the latest available close of the asset's USD index
    /// price for a minute ending at or before that time and at most 24 hours
    /// before the start of the UTC minute containing it. A price made of two
    /// index prices, the asset's USDT price times USDT's USD price, is their
    /// product. `None` without a price in that window, or in an unvalued
    /// file; never read as zero.
    pub price: Option<String>,
    /// `amount` times `price`, rounded once to 18 fractional digits (down,
    /// or away from zero for a negative amount). `Some("0")` for a zero
    /// amount even without a price; otherwise `None` without a price.
    pub value: Option<String>,
    /// The end of the priced minute, in UTC: a movement at 05:37:02
    /// reads 05:37:00 of that day at the latest, and 05:37:00 of the day
    /// before at the earliest. A price made of two index prices carries the
    /// older one's minute end. `None` without a price.
    pub price_time: Option<Timestamp>,
}

/// One balances row ([`StatementExportType::Balances`]): one account bucket
/// in one asset over the export's period. Amounts are exact decimal strings
/// in whole units of the asset, with up to 18 fractional digits; never parse
/// them as floats. Every row reconciles: `closing_balance` equals
/// `opening_balance` plus `credits` minus `debits`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BalancesRow {
    /// Account bucket: `funding` or `trading`.
    pub account: String,
    /// Asset symbol.
    pub asset: String,
    /// Bucket balance in the asset at the export's `start_time`.
    pub opening_balance: String,
    /// Total the period's movements added to the bucket, the sum of the
    /// ledger file's credit rows of that bucket and asset; `0` when none.
    pub credits: String,
    /// Total the period's movements took from the bucket, as a positive
    /// amount: the sum of the ledger file's debit rows of that bucket and
    /// asset; `0` when none.
    pub debits: String,
    /// Bucket balance in the asset at the export's `complete_through`.
    pub closing_balance: String,
    /// Number of the period's ledger movements on the bucket in the asset.
    pub movements: u64,
    /// The export's reporting currency, such as `USD`, when it was created
    /// valued ([`crate::services::CreateStatementExportOptions::reporting_currency`]);
    /// empty for an unvalued file, which has none of the columns below.
    pub reporting_currency: String,
    /// The asset's price at the period's start, an exact decimal: the
    /// latest available close of its USD index price for a minute ending at
    /// or before `start_time` and at most 24 hours before the start of the
    /// UTC minute containing it, as [`StatementRow::price`] is.
    /// `None` without a price in that window or in an unvalued file, never
    /// zero.
    pub opening_price: Option<String>,
    /// `opening_balance` valued at `opening_price`; `None` without a price
    /// (or in an unvalued file), except `Some("0")` for a zero balance.
    pub opening_value: Option<String>,
    /// The sum of the valued ledger file's `value` of this bucket and
    /// asset's credit rows; `None` when one of them has no value.
    pub credits_value: Option<String>,
    /// The same sum for its debit rows, as a positive amount.
    pub debits_value: Option<String>,
    /// The asset's price at the period's `complete_through`, as
    /// `opening_price` is at its start.
    pub closing_price: Option<String>,
    /// `closing_balance` valued at `closing_price`; `None` without a price
    /// (or in an unvalued file), except `Some("0")` for a zero balance.
    pub closing_value: Option<String>,
    /// The change in value from price moves over the period:
    /// `closing_value = opening_value + credits_value - debits_value +
    /// revaluation`. `None` when any of those has no value.
    pub revaluation: Option<String>,
    /// The end of `opening_price`'s priced minute, in UTC; a price made of
    /// two index prices carries the older one's minute end. `None` without
    /// a price.
    pub opening_price_time: Option<Timestamp>,
    /// The end of `closing_price`'s priced minute, in UTC, as
    /// `opening_price_time` is.
    pub closing_price_time: Option<Timestamp>,
}

/// A whole-period account statement, ledger or balances file produced in
/// the background, from
/// [`crate::services::StatementsService::create_export`],
/// [`crate::services::StatementsService::get_export`] or
/// [`crate::services::StatementsService::list_exports`].
///
/// A `ready` file holds the header row, then every row of the period up to
/// `complete_through` (oldest first for an account statement or a ledger, by
/// bucket and asset for balances); read it with
/// [`crate::codecs::decode::parse_statement_csv`],
/// [`crate::codecs::decode::parse_ledger_csv`] or
/// [`crate::codecs::decode::parse_balances_csv`], by `export_type`. It can be
/// downloaded for
/// 7 days, from the short-lived URL
/// [`crate::services::StatementsService::get_export_download_url`] returns,
/// which needs no credentials, or with an authenticated REST
/// `GET /v1/statements/exports/{export_id}/file` (`text/csv`,
/// `application/vnd.openxmlformats-officedocument.spreadsheetml.sheet` for
/// XLSX or `application/pdf`, with HTTP `Range` requests). This SDK does not
/// download it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StatementExport {
    /// Public ID of the export. Never empty.
    pub export_id: String,
    /// Public ID of the sub-account the statement covers; `None` for a main
    /// account.
    pub subaccount_id: Option<String>,
    /// Start of the period (UTC), inclusive.
    pub start_time: Option<Timestamp>,
    /// End of the requested period (UTC), exclusive.
    pub end_time: Option<Timestamp>,
    /// Numeric asset ID the statement is limited to; 0 for every asset.
    pub asset_id: u32,
    /// Idempotency key of the request that created the export.
    pub idempotency_key: String,
    /// The kind of file the export produces, as requested:
    /// `account_statement`, `ledger`, `balances`, `order_history` or
    /// `trade_history` ([`StatementExportType::as_str`]);
    /// `UNKNOWN(<n>)` for a type this SDK does not know, which never fails
    /// the read. Exports created before types existed are account
    /// statements.
    pub export_type: String,
    /// The reporting currency the file's rows are valued in, such as `USD`;
    /// empty for an unvalued file.
    pub reporting_currency: String,
    /// The file's format, as [`StatementExportFormat::as_str`] reads it:
    /// `csv`, `xlsx` or `pdf`; empty from a server that does not say, and
    /// `UNKNOWN(n)` for a format this SDK does not know.
    pub format: String,
    /// Where the export is: `queued`, `processing`, `ready`, `failed`,
    /// `expired` (create a new export) or `canceled` (stopped with
    /// [`crate::services::StatementsService::cancel_export`]; it has no
    /// file); `UNKNOWN(<n>)` for a status this SDK does not know.
    pub status: String,
    /// End of what the file covers (UTC), exclusive: the earlier of
    /// `end_time` and the time the export was created.
    pub complete_through: Option<Timestamp>,
    /// Ledger movements written so far; the file's total when `ready`.
    pub movements: u64,
    /// Bytes written so far; the file's size when `ready`.
    pub bytes: u64,
    /// When the export was created.
    pub created_at: Option<Timestamp>,
    /// When the file became `ready`; `None` before.
    pub ready_at: Option<Timestamp>,
    /// When a `ready` file expires, 7 days after `ready_at`; `None` before.
    pub expires_at: Option<Timestamp>,
    /// Why a `failed` export failed: `too_large` (the period holds more than
    /// 4,000,000 ledger movements of the account, counting every asset's even
    /// when the export keeps one. For an order or trade history the limit is
    /// 4,000,000 matching orders or fills. A PDF also fails so above 20,000
    /// rows, or more than a PDF can print, and an XLSX file above 1,048,575
    /// data rows. Split the period, or create a CSV export instead of a PDF)
    /// or `unavailable` (create
    /// a new export), or `history_unavailable` (a balances export whose
    /// period starts before the account history, which moved later after
    /// the export was created: create a new export from
    /// `history_available_from` on);
    /// `None` otherwise, `UNKNOWN(<n>)` for a reason this SDK does not know.
    pub failure_reason: Option<String>,
    /// The earliest instant whose balances the account history holds; set
    /// only when `failure_reason` is `history_unavailable`.
    pub history_available_from: Option<Timestamp>,
    /// The one market an order or trade history file keeps, as requested.
    /// It is 0 for every market, and for every other type.
    pub symbol_id: u32,
}

/// One page of an account's statement exports, newest first.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StatementExportsList {
    pub exports: Vec<StatementExport>,
    /// Cursor for the next page; empty on the last page.
    pub next_page_token: String,
    /// Exports `queued` or `processing` across the whole main account, its
    /// sub-accounts included, whichever account the list selects.
    pub in_progress_exports: u32,
    /// Most exports the main account may have `queued` or `processing` at a
    /// time. While `in_progress_exports` is at it, a create is refused with
    /// [`crate::errors::ledger_codes::STATEMENT_EXPORT_LIMIT_REACHED`].
    pub max_in_progress_exports: u32,
}

/// Where the balance history behind balances and PDF exports starts, from
/// [`crate::services::StatementsService::get_history`]. It is the same for
/// every account and sub-account.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StatementHistory {
    /// The earliest instant a balances export, or a PDF export, may start
    /// at: an earlier start is refused with
    /// [`crate::Error::is_statement_history_unavailable`] and this instant
    /// as [`crate::Error::statement_history_available_from`]. `None` while
    /// no balance history is available yet; such an export is then accepted
    /// and waits for it. Account statement and ledger CSV or XLSX exports may
    /// start earlier.
    ///
    /// It is the value at the time of the read: the create checks the period
    /// again, so if the start moved later since, the export is refused, or
    /// ends `failed` with `history_unavailable` and its own
    /// [`StatementExport::history_available_from`].
    pub history_available_from: Option<Timestamp>,
}

/// A short-lived URL of a `ready` export's file, from
/// [`crate::services::StatementsService::get_export_download_url`].
///
/// The URL carries its own authorization: anyone who holds it can download
/// the file until `expires_at`. [`Debug`] redacts `url`, so logging the
/// result cannot leak it; read the field explicitly to hand it to a
/// browser, and never log, store or share it.
#[derive(Clone, PartialEq)]
pub struct StatementExportDownloadUrl {
    /// URL of the file, valid until `expires_at`. Never empty.
    pub url: String,
    /// When the URL stops working: 60 seconds after it was signed for this
    /// call, or when the file expires if that is sooner. Request a new URL
    /// after it. Always set: a reply without it is an
    /// [`crate::Error::ResponseContract`].
    pub expires_at: Timestamp,
    /// Name the download saves the file as, by the export's type:
    /// `account-statement-<export_id>.csv`, `ledger-<export_id>.csv`,
    /// `balances-<export_id>.csv`, `order-history-<export_id>.csv` or
    /// `trade-history-<export_id>.csv`. An XLSX export's names end in
    /// `.xlsx`, and a PDF is `account-statement-<export_id>.pdf`. Never empty.
    pub filename: String,
}

impl fmt::Debug for StatementExportDownloadUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StatementExportDownloadUrl")
            .field("url", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .field("filename", &self.filename)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Debug` never prints the download URL, which is a bearer secret.
    #[test]
    fn download_url_debug_redacts_the_url() {
        let url = StatementExportDownloadUrl {
            url: "https://files.example/statement?signature=fake-signature-marker".into(),
            expires_at: Timestamp {
                seconds: 1_763_337_660,
                ..Default::default()
            },
            filename: "account-statement-7.csv".into(),
        };
        for rendered in [format!("{url:?}"), format!("{url:#?}")] {
            assert!(!rendered.contains("fake-signature-marker"), "{rendered}");
            assert!(!rendered.contains("files.example"), "{rendered}");
            assert!(rendered.contains("[REDACTED]"), "{rendered}");
            assert!(rendered.contains("account-statement-7.csv"), "{rendered}");
        }
    }
}
