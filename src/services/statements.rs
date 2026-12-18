//! Account statements (`ledger.read.v1.StatementExportService`): a
//! whole-period statement of one account, produced in the background as one
//! CSV, XLSX or PDF file: an account statement, a ledger or the account's
//! balances. It also exports the account's spot order history or trade
//! history, of every market or of one.

use super::changelog::timestamp_field;
use super::limits::{
    LIST_STATEMENT_EXPORTS_LIMIT_MAX, STATEMENT_EXPORT_IDEMPOTENCY_KEY_MAX_LEN,
    STATEMENT_EXPORT_PAGE_TOKEN_MAX_LEN, STATEMENT_EXPORT_PERIOD_MAX_SECS,
    STATEMENT_EXPORT_REPORTING_CURRENCIES, check_len, check_limit, check_page_token,
};
use super::{ServiceContext, scope, unary};
use crate::codecs::decode::{
    statement_export_download_url_from_proto, statement_export_from_cancel_response,
    statement_export_from_create_response, statement_export_from_get_response,
    statement_exports_list_from_proto, statement_history_from_proto,
};
use crate::connect::ledger::read::v1::StatementExportServiceClient;
use crate::errors::{Error, Result};
use crate::models::SubAccountScope;
use crate::models::{
    StatementExport, StatementExportDownloadUrl, StatementExportFormat, StatementExportType,
    StatementExportsList, StatementHistory,
};
use crate::proto::ledger::read::v1::{
    CancelStatementExportRequest, CreateStatementExportRequest,
    GetStatementExportDownloadUrlRequest, GetStatementExportRequest, GetStatementHistoryRequest,
    ListStatementExportsRequest, StatementExportFormat as ProtoStatementExportFormat,
    StatementExportType as ProtoStatementExportType,
};
use crate::public_id::{self as pid, fields::ledger_read_v1 as f};
use crate::transport::SharedTransport;
use std::time::SystemTime;

const CREATE_STATEMENT_EXPORT: &str =
    "/ledger.read.v1.StatementExportService/CreateStatementExport";
const GET_STATEMENT_EXPORT: &str = "/ledger.read.v1.StatementExportService/GetStatementExport";
const GET_STATEMENT_EXPORT_DOWNLOAD_URL: &str =
    "/ledger.read.v1.StatementExportService/GetStatementExportDownloadUrl";
const CANCEL_STATEMENT_EXPORT: &str =
    "/ledger.read.v1.StatementExportService/CancelStatementExport";
const LIST_STATEMENT_EXPORTS: &str = "/ledger.read.v1.StatementExportService/ListStatementExports";
const GET_STATEMENT_HISTORY: &str = "/ledger.read.v1.StatementExportService/GetStatementHistory";

/// What [`StatementsService::create_export`] asks for: a whole-period
/// statement, ledger or balances file of one account, optionally one asset,
/// or its order history or trade history, optionally one market.
#[derive(Debug, Clone, Default)]
pub struct CreateStatementExportOptions {
    /// The kind of file to produce. Required, with no default, since the
    /// server refuses a create without one: `None` is refused before
    /// sending. Every type has the same period, limits and lifecycle. Order
    /// and trade history take a market filter (`symbol` or `symbol_id`), and
    /// the other types take an asset filter (`asset_id`). A balances period must also start inside the account
    /// history, or the create is refused
    /// ([`crate::Error::is_statement_history_unavailable`],
    /// [`crate::Error::statement_history_available_from`]). Repeating an
    /// idempotency key with another type is refused
    /// (`ERROR_CODE_IDEMPOTENCY_KEY_REUSED`).
    pub export_type: Option<StatementExportType>,
    /// The account the statement covers (see [`SubAccountScope`]). With
    /// [`SubAccountScope::Default`] and no default configured, a key scoped
    /// to a sub-account reads that sub-account and other callers their main
    /// account. [`SubAccountScope::Id`] 0 is refused.
    pub subaccount_id: SubAccountScope,
    /// Start of the period (UTC), inclusive. Required.
    pub start_time: Option<SystemTime>,
    /// End of the period (UTC), exclusive. Required: after `start_time` and
    /// at most 366 days after it. A period still open when the export is
    /// created ends then; see [`StatementExport::complete_through`].
    pub end_time: Option<SystemTime>,
    /// Numeric asset ID. `None` or `Some(0)` covers every asset. An order or
    /// trade history export takes no asset, so a non-zero one with either
    /// type is refused with [`Error::Validation`] before sending.
    pub asset_id: Option<u32>,
    /// Required key, 1 to 64 letters, digits, `.`, `_`, `:` or `-`, unique per
    /// main account. Repeating a create with the same key returns the same
    /// export; the same key with other fields is refused
    /// (`ERROR_CODE_IDEMPOTENCY_KEY_REUSED`).
    pub idempotency_key: String,
    /// Value every row in this reporting currency: `USD`. `None` or empty
    /// sends none, and the file is unvalued, as before. It is sent as given:
    /// a currency the contract does not list (another code, another letter
    /// case, or padding) is refused with [`Error::Validation`] before
    /// sending. It is part of the request, so the same
    /// idempotency key with another currency is refused
    /// (`ERROR_CODE_IDEMPOTENCY_KEY_REUSED`). A valued export stays queued
    /// until the prices of its whole period are final. An order or trade
    /// history export takes no reporting currency, so a non-empty one with
    /// either type is refused with [`Error::Validation`] before sending.
    pub reporting_currency: Option<String>,
    /// The file's format: CSV or XLSX for every type, or PDF for an account
    /// statement only; another type with PDF is refused with
    /// [`Error::Validation`] before sending. `None` is CSV. An XLSX file holds
    /// at most 1,048,575 data rows and a PDF file at most 20,000 rows. An
    /// export with more fails with `too_large`. See [`StatementExportFormat`]
    /// for how XLSX stores amounts, times and IDs.
    pub format: Option<StatementExportFormat>,
    /// Only this market of an order or trade history export, such as
    /// `BTC-USDT`, resolved through the loaded catalogs and sent as
    /// `symbol_id`. Set at most one of `symbol` and `symbol_id`. Neither keeps
    /// every market. A blank name, or one the loaded catalogs don't list, is
    /// refused with [`Error::Validation`] before sending. The contract keeps
    /// the market filter to these two types, so a market with any other type
    /// is refused before sending too. It is part of the request, as `format`
    /// is.
    pub symbol: Option<String>,
    /// Only this market of an order or trade history export, by symbol ID,
    /// sent as given. Non-zero. The API refuses an unknown one.
    pub symbol_id: Option<u32>,
}

#[derive(Clone)]
pub struct StatementsService {
    ctx: ServiceContext,
}

impl StatementsService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    fn export_client(&self) -> StatementExportServiceClient<SharedTransport> {
        StatementExportServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        )
    }

    /// Create a whole-period statement, ledger, balances, order history or
    /// trade history file of one account, as
    /// `opts.export_type` says, produced in the background, or return the export already created under the same
    /// idempotency key. Poll [`Self::get_export`] until its status is
    /// `ready`, or ends `failed`, `expired` or `canceled`; then download the
    /// file (see [`StatementExport`] and [`Self::get_export_download_url`]).
    ///
    /// Signed: an API key's policy needs `READ_STATEMENTS` for
    /// [`StatementExportType::AccountStatement`],
    /// [`StatementExportType::Ledger`] and [`StatementExportType::Balances`]
    /// (`READ_BALANCES` does not grant it), and `READ_SPOT` with
    /// `EXPORT_ORDER_HISTORY` for [`StatementExportType::OrderHistory`] or with
    /// `EXPORT_TRADE_HISTORY` for [`StatementExportType::TradeHistory`].
    /// A main account has at most 5 exports `queued` or `processing`;
    /// another create is refused with `ERROR_CODE_STATEMENT_EXPORT_LIMIT_REACHED`
    /// (not retryable: wait for one to finish). Refused before sending: a
    /// missing type, a missing start or end, an end not after the start or more than 366
    /// days after it, and an idempotency key that is empty, over 64
    /// characters or holds a character other than letters, digits, `.`, `_`,
    /// `:` or `-`.
    pub async fn create_export(
        &self,
        opts: CreateStatementExportOptions,
    ) -> Result<StatementExport> {
        const OP: &str = "create_statement_export";
        let export_type = match opts.export_type {
            Some(StatementExportType::AccountStatement) => {
                ProtoStatementExportType::ACCOUNT_STATEMENT
            }
            Some(StatementExportType::Ledger) => ProtoStatementExportType::LEDGER,
            Some(StatementExportType::Balances) => ProtoStatementExportType::BALANCES,
            Some(StatementExportType::OrderHistory) => ProtoStatementExportType::ORDER_HISTORY,
            Some(StatementExportType::TradeHistory) => ProtoStatementExportType::TRADE_HISTORY,
            None => {
                return Err(Error::validation(format!(
                    "{OP} export_type is required: AccountStatement, Ledger, Balances, OrderHistory or TradeHistory"
                )));
            }
        };
        let start = opts
            .start_time
            .ok_or_else(|| Error::validation(format!("{OP} start_time is required")))?;
        let end = opts
            .end_time
            .ok_or_else(|| Error::validation(format!("{OP} end_time is required")))?;
        match end.duration_since(start) {
            Ok(period) if !period.is_zero() => {
                if period.as_secs() > STATEMENT_EXPORT_PERIOD_MAX_SECS
                    || (period.as_secs() == STATEMENT_EXPORT_PERIOD_MAX_SECS
                        && period.subsec_nanos() > 0)
                {
                    return Err(Error::validation(format!(
                        "{OP} end_time must be at most 366 days after start_time"
                    )));
                }
            }
            _ => {
                return Err(Error::validation(format!(
                    "{OP} end_time must be after start_time"
                )));
            }
        }
        check_len(
            OP,
            "idempotency_key",
            &opts.idempotency_key,
            STATEMENT_EXPORT_IDEMPOTENCY_KEY_MAX_LEN,
        )?;
        if !opts
            .idempotency_key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
        {
            return Err(Error::validation(format!(
                "{OP} idempotency_key may hold only letters, digits, '.', '_', ':' and '-'"
            )));
        }
        if let Some(currency) = opts.reporting_currency.as_deref()
            && !currency.is_empty()
            && !STATEMENT_EXPORT_REPORTING_CURRENCIES.contains(&currency)
        {
            return Err(Error::validation(format!(
                "{OP} reporting_currency must be {} or empty, not {currency:?}",
                STATEMENT_EXPORT_REPORTING_CURRENCIES.join(" or ")
            )));
        }
        let format = match opts.format {
            None => None,
            Some(StatementExportFormat::Csv) => Some(ProtoStatementExportFormat::CSV),
            Some(StatementExportFormat::Xlsx) => Some(ProtoStatementExportFormat::XLSX),
            Some(StatementExportFormat::Pdf) => {
                if opts.export_type != Some(StatementExportType::AccountStatement) {
                    return Err(Error::validation(format!(
                        "{OP} format Pdf is for export_type AccountStatement only"
                    )));
                }
                Some(ProtoStatementExportFormat::PDF)
            }
        };
        let symbol_id = self.history_symbol_id(OP, export_type, &opts).await?;
        let req = CreateStatementExportRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, opts.subaccount_id)?,
            start_time: timestamp_field(Some(start)),
            end_time: timestamp_field(Some(end)),
            asset_id: opts.asset_id.unwrap_or(0),
            idempotency_key: opts.idempotency_key,
            r#type: export_type.into(),
            reporting_currency: opts.reporting_currency.unwrap_or_default(),
            format: format.map(Into::into).unwrap_or_default(),
            symbol_id,
            ..Default::default()
        };
        let client = self.export_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            CREATE_STATEMENT_EXPORT,
            req,
            |req, opts| client.create_statement_export_with_options(req, opts),
        )
        .await?
        .into_owned();
        statement_export_from_create_response(&resp)
    }

    /// The market an order or trade history export keeps, 0 for every
    /// market. The contract's `create_statement_export.history_filters` rule
    /// keeps `symbol_id` to these two types, and `asset_id` and
    /// `reporting_currency` to the others, so a mix it refuses is refused
    /// here, before any catalog wait.
    async fn history_symbol_id(
        &self,
        op: &str,
        export_type: ProtoStatementExportType,
        opts: &CreateStatementExportOptions,
    ) -> Result<u32> {
        let history = matches!(
            export_type,
            ProtoStatementExportType::ORDER_HISTORY | ProtoStatementExportType::TRADE_HISTORY
        );
        if !history {
            if opts.symbol.is_some() || opts.symbol_id.is_some() {
                return Err(Error::validation(format!(
                    "{op} symbol and symbol_id are for export_type OrderHistory or TradeHistory only"
                )));
            }
            return Ok(0);
        }
        if opts.asset_id.unwrap_or(0) != 0
            || opts
                .reporting_currency
                .as_deref()
                .is_some_and(|c| !c.is_empty())
        {
            return Err(Error::validation(format!(
                "{op} export_type {} takes no asset_id or reporting_currency",
                opts.export_type
                    .map(StatementExportType::as_str)
                    .unwrap_or_default()
            )));
        }
        let symbol = opts.symbol.as_deref();
        crate::catalogs::Manager::check_optional_symbol(symbol)?;
        if symbol.is_some() {
            self.ctx.wait_for_catalogs().await?;
        }
        self.ctx.catalogs.optional_symbol_id(symbol, opts.symbol_id)
    }

    /// One statement export by its public ID: its status, progress and
    /// expiry. An API key needs the permissions of the export's type, as
    /// for [`Self::create_export`].
    pub async fn get_export(&self, export_id: &str) -> Result<StatementExport> {
        let req = GetStatementExportRequest {
            export_id: pid::parse_input(
                f::get_statement_export_request::EXPORT_ID,
                export_id,
                "export_id",
            )?,
            ..Default::default()
        };
        let client = self.export_client();
        let resp = unary::await_auth(&self.ctx.factory, GET_STATEMENT_EXPORT, req, |req, opts| {
            client.get_statement_export_with_options(req, opts)
        })
        .await?
        .into_owned();
        let export = statement_export_from_get_response(&resp)?;
        crate::codecs::decode::require_echoed_id(
            "GetStatementExport",
            "export_id",
            &export.export_id,
            export_id,
        )?;
        Ok(export)
    }

    /// A URL that downloads a `ready` export's file without credentials, for
    /// a browser to save it as `filename` (`account-statement-<export_id>.csv`,
    /// `ledger-<export_id>.csv`, `balances-<export_id>.csv`,
    /// `order-history-<export_id>.csv` or `trade-history-<export_id>.csv`, by
    /// type, with `.xlsx` for an XLSX file, and
    /// `account-statement-<export_id>.pdf` for a PDF). It
    /// works until `expires_at`, at most 60 seconds after the call; each call
    /// returns a new URL. Anyone holding it can download the file until
    /// then: never log, store or share it (the result's `Debug` redacts it).
    ///
    /// Refused by the API with `failed_precondition` and an
    /// [`crate::errors::ledger_codes`] code: `STATEMENT_EXPORT_NOT_READY`
    /// before the file is ready, `STATEMENT_EXPORT_FAILED` and
    /// `STATEMENT_EXPORT_CANCELED` for an export without a file, and
    /// `STATEMENT_EXPORT_EXPIRED` once the file expired or has less than 5
    /// seconds left. A reply without a URL is an
    /// [`Error::ResponseContract`]. An API key needs the permissions of the
    /// export's type, as for [`Self::create_export`].
    pub async fn get_export_download_url(
        &self,
        export_id: &str,
    ) -> Result<StatementExportDownloadUrl> {
        let req = GetStatementExportDownloadUrlRequest {
            export_id: pid::parse_input(
                f::get_statement_export_download_url_request::EXPORT_ID,
                export_id,
                "export_id",
            )?,
            ..Default::default()
        };
        let client = self.export_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            GET_STATEMENT_EXPORT_DOWNLOAD_URL,
            req,
            |req, opts| client.get_statement_export_download_url_with_options(req, opts),
        )
        .await?
        .into_owned();
        statement_export_download_url_from_proto(&resp)
    }

    /// Cancel a `queued` or `processing` export and return it, `canceled`.
    /// It stops at once: it no longer counts toward the main account's 5
    /// exports in progress, the account's next export can start, and any
    /// partial file is deleted. Canceling a `canceled` export returns it as
    /// it is; a finished one (`ready`, `failed` or `expired`) is refused with
    /// `failed_precondition` and
    /// [`crate::errors::ledger_codes::STATEMENT_EXPORT_NOT_CANCELABLE`]. An API
    /// key needs the permissions of the export's type, as for
    /// [`Self::create_export`].
    pub async fn cancel_export(&self, export_id: &str) -> Result<StatementExport> {
        let req = CancelStatementExportRequest {
            export_id: pid::parse_input(
                f::cancel_statement_export_request::EXPORT_ID,
                export_id,
                "export_id",
            )?,
            ..Default::default()
        };
        let client = self.export_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            CANCEL_STATEMENT_EXPORT,
            req,
            |req, opts| client.cancel_statement_export_with_options(req, opts),
        )
        .await?
        .into_owned();
        let export = statement_export_from_cancel_response(&resp)?;
        crate::codecs::decode::require_echoed_id(
            "CancelStatementExport",
            "export_id",
            &export.export_id,
            export_id,
        )?;
        Ok(export)
    }

    /// Where the balance history behind balances and PDF exports starts:
    /// the earliest start [`Self::create_export`] takes for them (see
    /// [`StatementHistory`]). It names no account, since the start is the
    /// same for every account. Signed: an API key needs `READ_STATEMENTS`.
    pub async fn get_history(&self) -> Result<StatementHistory> {
        let client = self.export_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            GET_STATEMENT_HISTORY,
            GetStatementHistoryRequest::default(),
            |req, opts| client.get_statement_history_with_options(req, opts),
        )
        .await?
        .into_owned();
        Ok(statement_history_from_proto(&resp))
    }

    /// One page of an account's statement exports, newest first, with the
    /// main account's exports in progress and its limit. `limit` 0 asks for
    /// the server's default (20); above 100 is refused. Pass the previous
    /// page's `next_page_token` to continue; it is bound to the account.
    pub async fn list_exports(
        &self,
        subaccount_id: SubAccountScope,
        limit: u32,
        page_token: Option<&str>,
    ) -> Result<StatementExportsList> {
        const OP: &str = "list_statement_exports";
        check_limit(OP, limit, LIST_STATEMENT_EXPORTS_LIMIT_MAX)?;
        let page_token = page_token.unwrap_or_default();
        check_page_token(OP, page_token, STATEMENT_EXPORT_PAGE_TOKEN_MAX_LEN)?;
        let req = ListStatementExportsRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            limit,
            page_token: page_token.to_owned(),
            ..Default::default()
        };
        let client = self.export_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            LIST_STATEMENT_EXPORTS,
            req,
            |req, opts| client.list_statement_exports_with_options(req, opts),
        )
        .await?
        .into_owned();
        statement_exports_list_from_proto(&resp)
    }
}
