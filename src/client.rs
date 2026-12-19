//! Root Polyester SDK client.

use crate::auth::{self, Credentials};
use crate::catalog_startup::Target;
use crate::catalogs::Manager as CatalogManager;
use crate::environment::{
    ENV_NAME_ENV, POLYESTER_DEVNET_ENVIRONMENT, PolyesterEnvironment, environment_from_name,
    parse_polyester_environment,
};
use crate::errors::{Error, Result};
#[cfg(feature = "orders-write")]
use crate::models::{CancelAllOpts, StopAllTradingResult, StopAllTradingScope};
#[cfg(feature = "alerts")]
use crate::services::AlertsService;
#[cfg(feature = "analytics")]
use crate::services::ChainAnalyticsService;
#[cfg(feature = "changelog")]
use crate::services::ChangelogService;
#[cfg(feature = "claims")]
use crate::services::DailyClaimsService;
#[cfg(feature = "deposit")]
use crate::services::DepositService;
#[cfg(feature = "fees")]
use crate::services::FeeService;
#[cfg(feature = "guard")]
use crate::services::GuardSignerService;
#[cfg(feature = "lifecycle")]
use crate::services::LifecycleService;
#[cfg(feature = "marketoverview")]
use crate::services::MarketOverviewService;
#[cfg(feature = "orderbook")]
use crate::services::OrderbookService;
#[cfg(feature = "pnl")]
use crate::services::ProfitAndLossService;
#[cfg(feature = "triggers")]
use crate::services::TriggersService;
#[cfg(feature = "vip")]
use crate::services::VipService;
#[cfg(feature = "withdraw")]
use crate::services::WithdrawService;
#[cfg(feature = "zipper")]
use crate::services::ZipperService;
use crate::services::{
    AddressBookService, ApiKeysService, AuthService, PoliciesService, RateLimitService,
    ServiceContext, SocialVerificationService, SubAccountsService,
};
#[cfg(feature = "ledger-reads")]
use crate::services::{BalancesService, StatementsService, TransfersService};
#[cfg(feature = "transfers")]
use crate::services::{DustConversionService, InternalTransfersService};
#[cfg(feature = "marketdata")]
use crate::services::{HeatmapService, MarketDataService};
#[cfg(feature = "orders-write")]
use crate::services::{OrdersService, TradesService};
use crate::transport::{
    Config as TransportConfig, Factory, WireFormat, validate_http_url, validate_ws_url,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::OnceCell;

use crate::realtime::Client as RealtimeClient;

/// Client configuration.
#[derive(Clone)]
pub struct Config {
    pub environment: Option<PolyesterEnvironment>,
    pub api_key_id: Option<String>,
    pub api_private_key: Option<String>,
    /// REST base URL. `None`, the default, takes [`Self::environment`]'s
    /// `api_url` (devnet's when no environment is selected). `Some` overrides
    /// it, even when it names the devnet URL. [`Client::new`] refuses an empty
    /// or blank `Some` with [`crate::Error::Validation`]; [`Client::from_env`]
    /// reads an empty `POLYESTER_API_URL` as unset, so as `None`.
    pub api_url: Option<String>,
    /// Websocket base URL. `None`, the default, takes [`Self::environment`]'s
    /// `websocket_url` (devnet's when no environment is selected). `Some`
    /// overrides it, even when it names the devnet URL. [`Client::new`]
    /// refuses an empty or blank `Some` with [`crate::Error::Validation`];
    /// [`Client::from_env`] reads an empty `POLYESTER_WS_URL` as unset, so as
    /// `None`.
    pub ws_url: Option<String>,
    pub default_sub_account_id: Option<String>,
    pub default_account_id: Option<String>,
    pub timeout: Duration,
    pub wire_format: WireFormat,
    pub hydrate_catalogs: bool,
    /// Allow non-loopback `http://` / `ws://` endpoints.
    pub allow_insecure_http: bool,
    /// Receive window of every signed API request, in milliseconds, sent as
    /// the signed `X-API-RECV-WINDOW` header: the server processes a request
    /// only until its signing timestamp plus the window, and refuses it after
    /// that, having changed nothing, as the retryable
    /// [`crate::Error::TimestampSkew`], or
    /// [`crate::order_codes::REQUEST_DEADLINE_EXCEEDED`] once authenticated.
    /// It must be from 1 to 60000; [`Client::new`] refuses any other value
    /// with [`crate::Error::Validation`]. `None`, the default, sends no header,
    /// and the server applies 5000. Realtime token requests always use the
    /// default.
    pub recv_window_ms: Option<u32>,
    /// Deadline of the catalog loads [`Self::hydrate_catalogs`] starts: the
    /// spot config and the funding (deposit/withdraw) config each load on
    /// their own, and a read that times out or loses its connection is read
    /// again, at most 3 times in all, 250ms and then 500ms apart, each retry
    /// on a new connection, all within this long of [`Client::new`]. `None`,
    /// the default, means twice [`Self::timeout`]; [`Client::new`] refuses a
    /// zero duration with [`crate::Error::Validation`].
    pub catalog_timeout: Option<Duration>,
    /// Whether this client logs the update warning: when the server answers
    /// that a newer release of this SDK is available
    /// ([`crate::update_warning::LATEST_HEADER`]), the first such answer in
    /// the process logs one `tracing` warning naming it and how to update.
    /// `true`, the default; `false` turns it off for this client, and
    /// [`crate::update_warning::NO_UPDATE_WARNING_ENV`] for every client. It
    /// also holds for the market streams [`Client::market_stream`] opens; a
    /// standalone [`crate::tradews`] session follows the environment variable
    /// only, and a standalone [`crate::marketstream`] stream its own
    /// [`crate::marketstream::Config::update_warning`].
    pub update_warning: bool,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field(
                "environment",
                &self.environment.as_ref().map(|env| &env.name),
            )
            .field("api_key_id", &self.api_key_id)
            .field(
                "api_private_key",
                &self.api_private_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "api_url",
                &self
                    .api_url
                    .as_deref()
                    .map(crate::transport::url_without_userinfo),
            )
            .field(
                "ws_url",
                &self
                    .ws_url
                    .as_deref()
                    .map(crate::transport::url_without_userinfo),
            )
            .field("default_sub_account_id", &self.default_sub_account_id)
            .field("default_account_id", &self.default_account_id)
            .field("timeout", &self.timeout)
            .field("wire_format", &self.wire_format)
            .field("hydrate_catalogs", &self.hydrate_catalogs)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("recv_window_ms", &self.recv_window_ms)
            .field("catalog_timeout", &self.catalog_timeout)
            .field("update_warning", &self.update_warning)
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            environment: None,
            api_key_id: None,
            api_private_key: None,
            api_url: None,
            ws_url: None,
            default_sub_account_id: None,
            default_account_id: None,
            timeout: Duration::from_secs(10),
            wire_format: WireFormat::Binary,
            hydrate_catalogs: true,
            allow_insecure_http: false,
            recv_window_ms: None,
            catalog_timeout: None,
            update_warning: true,
        }
    }
}

/// Async Polyester SDK entrypoint.
pub struct Client {
    pub environment: PolyesterEnvironment,
    pub api_url: String,
    pub ws_url: String,
    pub default_sub_account_id: Option<String>,
    pub default_account_id: Option<String>,
    pub catalogs: Arc<CatalogManager>,
    pub realtime: RealtimeClient,

    pub auth: AuthService,
    #[cfg(feature = "marketdata")]
    #[cfg_attr(docsrs, doc(cfg(feature = "marketdata")))]
    pub market_data: MarketDataService,
    #[cfg(feature = "marketoverview")]
    #[cfg_attr(docsrs, doc(cfg(feature = "marketoverview")))]
    pub market_overview: MarketOverviewService,
    #[cfg(feature = "zipper")]
    #[cfg_attr(docsrs, doc(cfg(feature = "zipper")))]
    pub zipper: ZipperService,
    #[cfg(feature = "analytics")]
    #[cfg_attr(docsrs, doc(cfg(feature = "analytics")))]
    pub chain_analytics: ChainAnalyticsService,
    #[cfg(feature = "marketdata")]
    #[cfg_attr(docsrs, doc(cfg(feature = "marketdata")))]
    pub heatmap: HeatmapService,
    #[cfg(feature = "lifecycle")]
    #[cfg_attr(docsrs, doc(cfg(feature = "lifecycle")))]
    pub lifecycle: LifecycleService,
    #[cfg(feature = "ledger-reads")]
    #[cfg_attr(docsrs, doc(cfg(feature = "ledger-reads")))]
    pub balances: BalancesService,
    #[cfg(feature = "orderbook")]
    #[cfg_attr(docsrs, doc(cfg(feature = "orderbook")))]
    pub orderbook: OrderbookService,
    #[cfg(feature = "orders-write")]
    #[cfg_attr(docsrs, doc(cfg(feature = "orders-write")))]
    pub orders: OrdersService,
    #[cfg(feature = "orders-write")]
    #[cfg_attr(docsrs, doc(cfg(feature = "orders-write")))]
    pub trades: TradesService,
    #[cfg(feature = "triggers")]
    #[cfg_attr(docsrs, doc(cfg(feature = "triggers")))]
    pub triggers: TriggersService,
    #[cfg(feature = "ledger-reads")]
    #[cfg_attr(docsrs, doc(cfg(feature = "ledger-reads")))]
    pub transfers: TransfersService,
    #[cfg(feature = "transfers")]
    #[cfg_attr(docsrs, doc(cfg(feature = "transfers")))]
    pub internal_transfers: InternalTransfersService,
    #[cfg(feature = "transfers")]
    #[cfg_attr(docsrs, doc(cfg(feature = "transfers")))]
    /// Dust conversion: turn Trading balances too small to trade into one
    /// target asset. Signed; an API key needs `CONVERT_DUST` (quotes,
    /// conversions) and `READ_BALANCES` (balances) on its policy.
    pub dust: DustConversionService,
    #[cfg(feature = "deposit")]
    #[cfg_attr(docsrs, doc(cfg(feature = "deposit")))]
    pub deposit: DepositService,
    pub api_keys: ApiKeysService,
    pub policies: PoliciesService,
    pub sub_accounts: SubAccountsService,
    pub address_book: AddressBookService,
    pub social_verification: SocialVerificationService,
    #[cfg(feature = "guard")]
    #[cfg_attr(docsrs, doc(cfg(feature = "guard")))]
    pub guard_signer: GuardSignerService,
    #[cfg(feature = "vip")]
    #[cfg_attr(docsrs, doc(cfg(feature = "vip")))]
    pub vip: VipService,
    #[cfg(feature = "fees")]
    #[cfg_attr(docsrs, doc(cfg(feature = "fees")))]
    pub fees: FeeService,
    pub rate_limits: RateLimitService,
    #[cfg(feature = "changelog")]
    #[cfg_attr(docsrs, doc(cfg(feature = "changelog")))]
    /// Public product changelog; needs no credentials.
    pub changelog: ChangelogService,
    #[cfg(feature = "ledger-reads")]
    #[cfg_attr(docsrs, doc(cfg(feature = "ledger-reads")))]
    /// Account statement exports (CSV); signed like the other ledger reads.
    /// An API key's policy needs `READ_STATEMENTS` for an account statement,
    /// ledger or balances export, and `READ_SPOT` with `EXPORT_ORDER_HISTORY`
    /// for an order history export or with `EXPORT_TRADE_HISTORY` for a trade
    /// history export.
    pub statements: StatementsService,
    #[cfg(feature = "pnl")]
    #[cfg_attr(docsrs, doc(cfg(feature = "pnl")))]
    /// Profit and loss and trading statistics, in USD. Signed; an API key
    /// needs `READ_PNL` on its policy.
    pub pnl: ProfitAndLossService,
    #[cfg(feature = "withdraw")]
    #[cfg_attr(docsrs, doc(cfg(feature = "withdraw")))]
    pub withdraw: WithdrawService,
    #[cfg(feature = "alerts")]
    #[cfg_attr(docsrs, doc(cfg(feature = "alerts")))]
    /// Price alerts of the root account. An API key needs
    /// `READ_PRICE_ALERTS` to list and `MANAGE_PRICE_ALERTS` to create, update
    /// or cancel.
    pub alerts: AlertsService,
    #[cfg(feature = "claims")]
    #[cfg_attr(docsrs, doc(cfg(feature = "claims")))]
    /// Daily rewards of the main account: today's status and claim. Signed;
    /// an API key scoped to the main account needs `READ_DAILY_CLAIMS` to
    /// read the status and `CLAIM_DAILY_REWARD` to claim.
    pub daily_claims: DailyClaimsService,
    /// Outcome of the spot config's load.
    catalog_ready: Arc<OnceCell<Result<()>>>,
    catalog_hydrate_lock: Arc<tokio::sync::Mutex<()>>,
    catalog_last_error: Arc<std::sync::Mutex<Option<Error>>>,
    /// Outcome of the funding (deposit/withdraw) config's load.
    funding_ready: Arc<OnceCell<Result<()>>>,
    funding_hydrate_lock: Arc<tokio::sync::Mutex<()>>,
    funding_last_error: Arc<std::sync::Mutex<Option<Error>>>,
    hydrate_catalogs_enabled: bool,
    catalog_timeout: Duration,
    /// [`Config::update_warning`], for the market streams it opens.
    update_warning: bool,
    factory: Factory,
}

fn catalog_timeout(config: &Config) -> Result<Duration> {
    match config.catalog_timeout {
        None => Ok(config.timeout * 2),
        Some(timeout) if timeout.is_zero() => Err(Error::validation(
            "catalog_timeout must be a positive duration",
        )),
        Some(timeout) => Ok(timeout),
    }
}

/// The environment a client uses, the API and websocket URLs it connects to,
/// and whether those URLs may be plaintext on a remote host.
struct ResolvedEnvironment {
    environment: PolyesterEnvironment,
    api_url: String,
    ws_url: String,
    allow_insecure_http: bool,
}

fn resolve_environment(config: &Config) -> Result<ResolvedEnvironment> {
    let resolved = match &config.environment {
        Some(env) => parse_polyester_environment(env)?,
        None => POLYESTER_DEVNET_ENVIRONMENT.clone(),
    };
    // A blank URL is refused, not read as `None`: that would replace a value
    // the caller set with the environment's.
    for (label, url) in [("api_url", &config.api_url), ("ws_url", &config.ws_url)] {
        if url.as_deref().is_some_and(|url| url.trim().is_empty()) {
            return Err(Error::validation(format!(
                "{label} must not be empty; leave it None to use the environment's URL"
            )));
        }
    }
    let api_url = config
        .api_url
        .clone()
        .unwrap_or_else(|| resolved.api_url.clone());
    let ws_url = config
        .ws_url
        .clone()
        .unwrap_or_else(|| resolved.websocket_url.clone());
    // An environment created with the plaintext opt-in keeps it, and its own
    // URLs connect with it. A URL the config overrides gets only the config's
    // `allow_insecure_http`, checked here since the transport sees one flag.
    let allow_insecure_http = config.allow_insecure_http
        || (resolved.allow_insecure && {
            if api_url != resolved.api_url {
                validate_http_url(&api_url, false)?;
            }
            if ws_url != resolved.websocket_url {
                validate_ws_url(&ws_url, false)?;
            }
            true
        });
    Ok(ResolvedEnvironment {
        environment: resolved,
        api_url,
        ws_url,
        allow_insecure_http,
    })
}

impl Client {
    pub fn new(config: Config) -> Result<Self> {
        let hydrate_catalogs_enabled = config.hydrate_catalogs;
        let ResolvedEnvironment {
            environment,
            api_url,
            ws_url,
            allow_insecure_http,
        } = resolve_environment(&config)?;
        let credentials = Credentials::load(
            config.api_key_id.as_deref(),
            config.api_private_key.as_deref(),
            false,
        )?;

        let transport_cfg = TransportConfig {
            api_url: api_url.clone(),
            ws_url: ws_url.clone(),
            timeout: config.timeout,
            wire_format: config.wire_format,
            allow_insecure_http,
            recv_window_ms: config.recv_window_ms,
        };
        let factory = Factory::new(transport_cfg, credentials.clone())?
            .with_update_warning(config.update_warning);
        let catalogs = Arc::new(CatalogManager::new());

        let realtime = RealtimeClient::with_timeout(
            ws_url.clone(),
            api_url.clone(),
            credentials,
            None,
            config.timeout,
        )
        .allow_insecure_http(allow_insecure_http)
        .update_warning(config.update_warning);

        let catalog_ready = Arc::new(OnceCell::new());
        let catalog_hydrate_lock = Arc::new(tokio::sync::Mutex::new(()));
        let catalog_last_error = Arc::new(std::sync::Mutex::new(None));
        let funding_ready = Arc::new(OnceCell::new());
        let funding_hydrate_lock = Arc::new(tokio::sync::Mutex::new(()));
        let funding_last_error = Arc::new(std::sync::Mutex::new(None));
        let catalog_timeout = catalog_timeout(&config)?;
        let ctx = ServiceContext {
            factory,
            catalogs: catalogs.clone(),
            default_sub_account_id: config.default_sub_account_id.clone(),
            default_account_id: config.default_account_id.clone(),
            realtime: realtime.clone(),
            catalog_ready: catalog_ready.clone(),
            funding_ready: funding_ready.clone(),
            hydrate_catalogs_enabled,
        };

        let client = Self {
            environment,
            api_url,
            ws_url,
            default_sub_account_id: config.default_sub_account_id,
            default_account_id: config.default_account_id,
            catalogs,
            realtime,
            auth: AuthService::new(ctx.clone()),
            #[cfg(feature = "marketdata")]
            market_data: MarketDataService::new(ctx.clone()),
            #[cfg(feature = "marketoverview")]
            market_overview: MarketOverviewService::new(ctx.clone()),
            #[cfg(feature = "zipper")]
            zipper: ZipperService::new(ctx.clone()),
            #[cfg(feature = "analytics")]
            chain_analytics: ChainAnalyticsService::new(ctx.clone()),
            #[cfg(feature = "marketdata")]
            heatmap: HeatmapService::new(ctx.clone()),
            #[cfg(feature = "lifecycle")]
            lifecycle: LifecycleService::new(ctx.clone()),
            #[cfg(feature = "ledger-reads")]
            balances: BalancesService::new(ctx.clone()),
            #[cfg(feature = "orderbook")]
            orderbook: OrderbookService::new(ctx.clone()),
            #[cfg(feature = "orders-write")]
            orders: OrdersService::new(ctx.clone()),
            #[cfg(feature = "orders-write")]
            trades: TradesService::new(ctx.clone()),
            #[cfg(feature = "triggers")]
            triggers: TriggersService::new(ctx.clone()),
            #[cfg(feature = "ledger-reads")]
            transfers: TransfersService::new(ctx.clone()),
            #[cfg(feature = "transfers")]
            internal_transfers: InternalTransfersService::new(ctx.clone()),
            #[cfg(feature = "transfers")]
            dust: DustConversionService::new(ctx.clone()),
            #[cfg(feature = "deposit")]
            deposit: DepositService::new(ctx.clone()),
            api_keys: ApiKeysService::new(ctx.clone()),
            policies: PoliciesService::new(ctx.clone()),
            sub_accounts: SubAccountsService::new(ctx.clone()),
            address_book: AddressBookService::new(ctx.clone()),
            social_verification: SocialVerificationService::new(ctx.clone()),
            #[cfg(feature = "guard")]
            guard_signer: GuardSignerService::new(ctx.clone()),
            #[cfg(feature = "vip")]
            vip: VipService::new(ctx.clone()),
            #[cfg(feature = "fees")]
            fees: FeeService::new(ctx.clone()),
            rate_limits: RateLimitService::new(ctx.clone()),
            #[cfg(feature = "changelog")]
            changelog: ChangelogService::new(ctx.clone()),
            #[cfg(feature = "ledger-reads")]
            statements: StatementsService::new(ctx.clone()),
            #[cfg(feature = "pnl")]
            pnl: ProfitAndLossService::new(ctx.clone()),
            #[cfg(feature = "alerts")]
            alerts: AlertsService::new(ctx.clone()),
            #[cfg(feature = "claims")]
            daily_claims: DailyClaimsService::new(ctx.clone()),
            factory: ctx.factory.clone(),
            #[cfg(feature = "withdraw")]
            withdraw: WithdrawService::new(ctx),
            catalog_ready,
            catalog_hydrate_lock,
            catalog_last_error,
            funding_ready,
            funding_hydrate_lock,
            funding_last_error,
            hydrate_catalogs_enabled,
            catalog_timeout,
            update_warning: config.update_warning,
        };

        client.start_catalog_hydration();
        Ok(client)
    }

    /// Build from `POLYESTER_API_KEY_ID` / `POLYESTER_API_PRIVATE_KEY` / `POLYESTER_ACCOUNT_ID`.
    pub fn from_env() -> Result<Self> {
        let mut config = Config {
            api_key_id: std::env::var(auth::API_KEY_ID_ENV).ok(),
            api_private_key: std::env::var(auth::API_PRIVATE_KEY_ENV).ok(),
            default_account_id: auth::account_id_from_env(),
            ..Default::default()
        };
        if let Ok(name) = std::env::var(ENV_NAME_ENV)
            && !name.trim().is_empty()
        {
            config.environment = Some(environment_from_name(&name)?);
        }
        if let Ok(url) = std::env::var("POLYESTER_API_URL")
            && !url.trim().is_empty()
        {
            config.api_url = Some(url);
        }
        if let Ok(url) = std::env::var("POLYESTER_WS_URL")
            && !url.trim().is_empty()
        {
            config.ws_url = Some(url);
        }
        config.allow_insecure_http = crate::transport::env_allow_insecure_http();
        let ResolvedEnvironment {
            environment,
            api_url,
            ws_url,
            allow_insecure_http,
        } = resolve_environment(&config)?;
        // Force from_env credential loading
        let credentials = Credentials::load(None, None, true)?;
        let transport_cfg = TransportConfig {
            api_url: api_url.clone(),
            ws_url: ws_url.clone(),
            timeout: config.timeout,
            wire_format: config.wire_format,
            allow_insecure_http,
            recv_window_ms: config.recv_window_ms,
        };
        let factory = Factory::new(transport_cfg, credentials.clone())?
            .with_update_warning(config.update_warning);
        let catalogs = Arc::new(CatalogManager::new());
        let realtime = RealtimeClient::with_timeout(
            ws_url.clone(),
            api_url.clone(),
            credentials,
            None,
            config.timeout,
        )
        .allow_insecure_http(allow_insecure_http)
        .update_warning(config.update_warning);
        let catalog_ready = Arc::new(OnceCell::new());
        let catalog_hydrate_lock = Arc::new(tokio::sync::Mutex::new(()));
        let catalog_last_error = Arc::new(std::sync::Mutex::new(None));
        let funding_ready = Arc::new(OnceCell::new());
        let funding_hydrate_lock = Arc::new(tokio::sync::Mutex::new(()));
        let funding_last_error = Arc::new(std::sync::Mutex::new(None));
        let catalog_timeout = catalog_timeout(&config)?;
        let hydrate_catalogs_enabled = config.hydrate_catalogs;
        let ctx = ServiceContext {
            factory,
            catalogs: catalogs.clone(),
            default_sub_account_id: config.default_sub_account_id.clone(),
            default_account_id: config.default_account_id.clone(),
            realtime: realtime.clone(),
            catalog_ready: catalog_ready.clone(),
            funding_ready: funding_ready.clone(),
            hydrate_catalogs_enabled,
        };
        let client = Self {
            environment,
            api_url,
            ws_url,
            default_sub_account_id: config.default_sub_account_id,
            default_account_id: config.default_account_id,
            catalogs,
            realtime,
            auth: AuthService::new(ctx.clone()),
            #[cfg(feature = "marketdata")]
            market_data: MarketDataService::new(ctx.clone()),
            #[cfg(feature = "marketoverview")]
            market_overview: MarketOverviewService::new(ctx.clone()),
            #[cfg(feature = "zipper")]
            zipper: ZipperService::new(ctx.clone()),
            #[cfg(feature = "analytics")]
            chain_analytics: ChainAnalyticsService::new(ctx.clone()),
            #[cfg(feature = "marketdata")]
            heatmap: HeatmapService::new(ctx.clone()),
            #[cfg(feature = "lifecycle")]
            lifecycle: LifecycleService::new(ctx.clone()),
            #[cfg(feature = "ledger-reads")]
            balances: BalancesService::new(ctx.clone()),
            #[cfg(feature = "orderbook")]
            orderbook: OrderbookService::new(ctx.clone()),
            #[cfg(feature = "orders-write")]
            orders: OrdersService::new(ctx.clone()),
            #[cfg(feature = "orders-write")]
            trades: TradesService::new(ctx.clone()),
            #[cfg(feature = "triggers")]
            triggers: TriggersService::new(ctx.clone()),
            #[cfg(feature = "ledger-reads")]
            transfers: TransfersService::new(ctx.clone()),
            #[cfg(feature = "transfers")]
            internal_transfers: InternalTransfersService::new(ctx.clone()),
            #[cfg(feature = "transfers")]
            dust: DustConversionService::new(ctx.clone()),
            #[cfg(feature = "deposit")]
            deposit: DepositService::new(ctx.clone()),
            api_keys: ApiKeysService::new(ctx.clone()),
            policies: PoliciesService::new(ctx.clone()),
            sub_accounts: SubAccountsService::new(ctx.clone()),
            address_book: AddressBookService::new(ctx.clone()),
            social_verification: SocialVerificationService::new(ctx.clone()),
            #[cfg(feature = "guard")]
            guard_signer: GuardSignerService::new(ctx.clone()),
            #[cfg(feature = "vip")]
            vip: VipService::new(ctx.clone()),
            #[cfg(feature = "fees")]
            fees: FeeService::new(ctx.clone()),
            rate_limits: RateLimitService::new(ctx.clone()),
            #[cfg(feature = "changelog")]
            changelog: ChangelogService::new(ctx.clone()),
            #[cfg(feature = "ledger-reads")]
            statements: StatementsService::new(ctx.clone()),
            #[cfg(feature = "pnl")]
            pnl: ProfitAndLossService::new(ctx.clone()),
            #[cfg(feature = "alerts")]
            alerts: AlertsService::new(ctx.clone()),
            #[cfg(feature = "claims")]
            daily_claims: DailyClaimsService::new(ctx.clone()),
            factory: ctx.factory.clone(),
            #[cfg(feature = "withdraw")]
            withdraw: WithdrawService::new(ctx),
            catalog_ready,
            catalog_hydrate_lock,
            catalog_last_error,
            funding_ready,
            funding_hydrate_lock,
            funding_last_error,
            hydrate_catalogs_enabled,
            catalog_timeout,
            update_warning: config.update_warning,
        };
        client.start_catalog_hydration();
        Ok(client)
    }

    fn start_catalog_hydration(&self) {
        if !self.hydrate_catalogs_enabled {
            return;
        }
        if tokio::runtime::Handle::try_current().is_err() {
            let error = Error::validation(
                "catalog hydration was not started because Client was constructed outside a \
                 Tokio runtime; await client.wait_for_catalogs() before placing orders",
            );
            for (last_error, ready) in [
                (&self.catalog_last_error, &self.catalog_ready),
                (&self.funding_last_error, &self.funding_ready),
            ] {
                *crate::realtime::lock_unpoisoned(last_error) = Some(error.clone());
                let _ = ready.set(Err(error.clone()));
            }
            return;
        }
        // Both start now and load on their own, so spot trading never waits
        // for, or fails with, the funding config.
        let deadline = tokio::time::Instant::now() + self.catalog_timeout;
        for kind in [CatalogKind::Spot, CatalogKind::Funding] {
            let load = self.load_state(kind);
            let factory = self.factory.clone();
            // Held weakly: once nothing holds the client's catalogs any
            // more, they are dropped, and dropping them stops this load.
            // Nothing could wait for it.
            let catalogs = Arc::downgrade(&self.catalogs);
            let task = tokio::spawn(async move {
                load.ready
                    .get_or_init(|| async move {
                        let _guard = load.lock.lock().await;
                        let result = kind
                            .load(&factory, Target::Startup(&catalogs), deadline)
                            .await;
                        *crate::realtime::lock_unpoisoned(&load.last_error) = result.clone().err();
                        result
                    })
                    .await;
            });
            self.catalogs.stop_on_drop(task.abort_handle());
        }
    }

    fn load_state(&self, kind: CatalogKind) -> LoadState {
        match kind {
            CatalogKind::Spot => LoadState {
                ready: self.catalog_ready.clone(),
                lock: self.catalog_hydrate_lock.clone(),
                last_error: self.catalog_last_error.clone(),
            },
            CatalogKind::Funding => LoadState {
                ready: self.funding_ready.clone(),
                lock: self.funding_hydrate_lock.clone(),
                last_error: self.funding_last_error.clone(),
            },
        }
    }

    /// Load one catalog again now, within a new `catalog_timeout`.
    async fn reload(&self, kind: CatalogKind) -> Result<()> {
        let load = self.load_state(kind);
        let _guard = load.lock.lock().await;
        if kind.is_ready(&self.catalogs) {
            return Ok(());
        }
        let deadline = tokio::time::Instant::now() + self.catalog_timeout;
        let result = kind
            .load(&self.factory, Target::Held(&self.catalogs), deadline)
            .await;
        *crate::realtime::lock_unpoisoned(&load.last_error) = result.clone().err();
        let _ = load.ready.set(result.clone());
        result
    }

    /// Load the spot and the funding catalogs again. Returns the spot
    /// config's error when it failed, otherwise the funding config's.
    pub async fn hydrate_catalogs(&self) -> Result<()> {
        let (spot, funding) = tokio::join!(
            self.reload_unconditionally(CatalogKind::Spot),
            self.reload_unconditionally(CatalogKind::Funding)
        );
        spot.and(funding)
    }

    async fn reload_unconditionally(&self, kind: CatalogKind) -> Result<()> {
        let load = self.load_state(kind);
        let _guard = load.lock.lock().await;
        let deadline = tokio::time::Instant::now() + self.catalog_timeout;
        let result = kind
            .load(&self.factory, Target::Held(&self.catalogs), deadline)
            .await;
        *crate::realtime::lock_unpoisoned(&load.last_error) = result.clone().err();
        let _ = load.ready.set(result.clone());
        result
    }

    /// Wait until the spot config, which every spot trading call needs, is
    /// ready.
    ///
    /// Returns `Ok` once it has loaded and validated, without waiting for the
    /// funding config (see [`Self::wait_for_funding_catalog`]), so spot
    /// trading can start while that one is still loading or failed to load.
    /// Returns [`Error::CatalogLoad`] when the spot config could not be
    /// loaded, naming the operation, the kind of failure and the response
    /// reference; calls that name a market then fail closed. After a failed
    /// load, each call loads it again first. Concurrent waiters share one
    /// attempt.
    ///
    /// Returns immediately when hydration was disabled in [`Config`].
    pub async fn wait_for_catalogs(&self) -> Result<()> {
        self.wait_for(CatalogKind::Spot).await
    }

    #[cfg(feature = "marketdata")]
    #[cfg_attr(docsrs, doc(cfg(feature = "marketdata")))]
    /// Connects to the public binary market-data stream of the client's
    /// environment ([`crate::marketstream::connect`]). It waits for the spot
    /// catalogs, whose pair scales every price level and trade is decoded
    /// with, and backfills trade gaps from [`Self::market_data`]. The stream
    /// needs no credentials.
    pub async fn market_stream(&self) -> Result<crate::marketstream::MarketStream> {
        self.market_stream_with(|_| {}).await
    }

    #[cfg(feature = "marketdata")]
    #[cfg_attr(docsrs, doc(cfg(feature = "marketdata")))]
    /// [`Self::market_stream`] with its [`crate::marketstream::Config`]
    /// adjusted by `configure` before connecting.
    pub async fn market_stream_with(
        &self,
        configure: impl FnOnce(&mut crate::marketstream::Config),
    ) -> Result<crate::marketstream::MarketStream> {
        self.wait_for_catalogs().await?;
        let mut config = crate::marketstream::Config::new(
            crate::marketstream::url(&self.ws_url)?,
            self.catalogs.clone(),
        );
        // A client that hydrates its catalogs re-reads the spot config on
        // every connection; one configured without hydration keeps the
        // catalogs it was given.
        if self.hydrate_catalogs_enabled {
            config.reload = Some(Arc::new(SpotPairs {
                factory: self.factory.clone(),
                timeout: self.catalog_timeout,
                catalogs: self.catalogs.clone(),
            }));
        }
        config.history = Some(Arc::new(self.market_data.clone()));
        config.update_warning = self.update_warning;
        configure(&mut config);
        crate::marketstream::connect(config).await
    }

    /// Wait until the funding (deposit/withdraw) config is ready, as
    /// [`Self::wait_for_catalogs`] does for the spot config. Read the zipper
    /// catalog and [`CatalogManager::ledger_id_for_asset`] after it returns
    /// `Ok`. Returns [`Error::CatalogLoad`] naming the funding config when it
    /// could not be loaded.
    pub async fn wait_for_funding_catalog(&self) -> Result<()> {
        self.wait_for(CatalogKind::Funding).await
    }

    async fn wait_for(&self, kind: CatalogKind) -> Result<()> {
        if !self.hydrate_catalogs_enabled || kind.is_ready(&self.catalogs) {
            return Ok(());
        }
        let load = self.load_state(kind);
        if matches!(load.ready.get(), Some(Err(_))) {
            return self.reload(kind).await;
        }
        let factory = self.factory.clone();
        let catalogs = self.catalogs.clone();
        let deadline = tokio::time::Instant::now() + self.catalog_timeout;
        let LoadState {
            ready,
            lock,
            last_error,
        } = load;
        ready
            .get_or_init(|| async move {
                let _guard = lock.lock().await;
                let result = kind.load(&factory, Target::Held(&catalogs), deadline).await;
                *crate::realtime::lock_unpoisoned(&last_error) = result.clone().err();
                result
            })
            .await
            .clone()
    }

    /// The exact build the API host serves: its version, full source
    /// revision and environment, and the SDK versions the environment checks
    /// (`system.v1.SystemService/GetVersion`). Needs
    /// no API key and counts against the public per-IP read budget; the
    /// answer changes only when the environment deploys a new build. Compare
    /// [`crate::models::ServerVersion::release`] to tell which release a
    /// build follows.
    pub async fn get_version(&self) -> Result<crate::models::ServerVersion> {
        crate::services::system::get_version(&self.factory).await
    }

    /// The server time in milliseconds since the Unix epoch
    /// (`system.v1.SystemService/GetTime`): the clock that checks the
    /// timestamp of requests signed with an API key. Needs no API key, is
    /// never signed and never cached. A signed request is accepted only
    /// while its timestamp is at most 1000 ms ahead of this clock and at
    /// most its receive window behind it; estimate the local clock's offset
    /// as `server_time_ms - (sent + received) / 2`, with `sent` and
    /// `received` the local times around the call. A reply without the time
    /// is an [`Error::ResponseContract`].
    pub async fn get_time(&self) -> Result<crate::models::ServerTime> {
        crate::services::system::get_time(&self.factory).await
    }

    /// One page of the environment's scheduled maintenance and incidents,
    /// latest start first (`system.v1.SystemService/ListStatusEvents`).
    /// Needs no API key and is never signed; answers can be up to 10 seconds
    /// old. With no `states` the server returns current and upcoming events.
    /// To keep a banner current, poll at most every 10 seconds and compare
    /// both `updated_at` and `state` per `id`: `state` moving only with the
    /// clock, at `start_time` or `end_time`, does not move `updated_at`.
    pub async fn list_status_events(
        &self,
        opts: crate::services::ListStatusEventsOptions,
    ) -> Result<crate::models::StatusEventsPage> {
        crate::services::system::list_status_events(&self.factory, opts).await
    }

    /// Every status event matching `opts` from `opts.page_token` on,
    /// fetching pages as the stream is polled and sending the same `states`
    /// and `kinds` with each page token. States follow the clock, so an
    /// event that changes state between two pages can be missing from both
    /// or appear on both: match events by `id`.
    pub fn status_events(
        &self,
        opts: crate::services::ListStatusEventsOptions,
    ) -> impl futures_util::Stream<Item = Result<crate::models::StatusEvent>> + Send + 'static {
        crate::services::system::status_events(self.factory.clone(), opts)
    }

    /// Why the spot config failed to load, if it did: the
    /// [`Error::CatalogLoad`] that [`Self::wait_for_catalogs`] returns.
    pub fn catalogs_last_error(&self) -> Option<Error> {
        crate::realtime::lock_unpoisoned(&self.catalog_last_error).clone()
    }

    #[cfg(feature = "orders-write")]
    #[cfg_attr(docsrs, doc(cfg(feature = "orders-write")))]
    /// Stop all automated and resting trading of `scope`: one
    /// [`OrdersService::cancel_all_with`] with `include_triggers`.
    ///
    /// It stops every matching trigger created before the request is
    /// accepted, attached legs and both legs of an OCO included, and requests
    /// the cancellation of every matching open order, those triggers placed
    /// included. None of those triggers places an order after the answer.
    /// [`StopAllTradingResult::orders`] counts the stopped triggers in
    /// `matched_triggers` and the orders in `matched_orders`; it confirms
    /// admission, not completion. A blank `symbol` is refused before anything
    /// is sent.
    ///
    /// A matched order the server could not submit for cancellation is not
    /// canceled: when `failed_cancels` is above 0, or the answer is not
    /// `submitted`, it returns [`Error::StopAllTradingIncomplete`], which
    /// carries the result and says to call it again. Per the public contract,
    /// every matched trigger is still stopped whenever the request is
    /// accepted and is not a dry run, even when some order cancels fail:
    /// `failed_cancels` counts orders only.
    ///
    /// It lists no triggers first, so no listing can fail before the orders
    /// are canceled, and a trigger created while it runs is stopped too.
    ///
    /// Every call, a retry included, cancels every trigger and open order
    /// live when it runs: its cancel-all gets a fresh request id (see
    /// [`StopAllTradingScope`]). After a timeout or an unknown outcome, call
    /// it again.
    pub async fn stop_all_trading(
        &self,
        scope: StopAllTradingScope,
    ) -> Result<StopAllTradingResult> {
        // No request_id: the cancel-all generates a fresh one, so a retried
        // stop never replays an earlier cancel-all.
        let orders = self
            .orders
            .cancel_all_with(CancelAllOpts {
                symbol: scope.symbol,
                subaccount_id: scope.subaccount_id,
                include_triggers: true,
                ..Default::default()
            })
            .await?;
        let result = StopAllTradingResult { orders };
        if result.orders.status != "submitted" || result.orders.failed_cancels > 0 {
            return Err(Error::StopAllTradingIncomplete {
                result: Box::new(result),
            });
        }
        Ok(result)
    }
}

#[cfg(feature = "marketdata")]
/// One of the two catalogs the client loads when it is created.
/// Re-reads the spot config for the market-data stream on every connection.
/// A read is validated in a catalog of its own, an immutable snapshot that
/// the connection decodes with, live and in trade recovery, for its whole
/// life. Installing it, which the stream does only while its connection is
/// current, also refreshes the client's catalog for its other users; no
/// stream reads that shared catalog mid-connection.
struct SpotPairs {
    factory: Factory,
    timeout: Duration,
    catalogs: Arc<CatalogManager>,
}

#[cfg(feature = "marketdata")]
impl crate::marketstream::PairsSource for SpotPairs {
    fn load(
        &self,
    ) -> futures_util::future::BoxFuture<'_, Result<crate::marketstream::LoadedPairs>> {
        Box::pin(async move {
            let deadline = tokio::time::Instant::now() + self.timeout;
            let (snapshot, raw) =
                crate::catalog_startup::read_spot(&self.factory, deadline).await?;
            let catalogs = self.catalogs.clone();
            let snapshot: Arc<dyn crate::marketstream::Pairs> = Arc::new(snapshot);
            let decode = snapshot.clone();
            Ok(crate::marketstream::LoadedPairs::with_install(
                snapshot,
                move || {
                    // Fresh for the client's other users; the stream keeps
                    // decoding with its own snapshot, which nothing changes.
                    catalogs.hydrate_spot_config_json(raw)?;
                    Ok(decode)
                },
            ))
        })
    }
}

#[derive(Clone, Copy)]
enum CatalogKind {
    Spot,
    Funding,
}

impl CatalogKind {
    async fn load(
        self,
        factory: &Factory,
        catalogs: Target<'_>,
        deadline: tokio::time::Instant,
    ) -> Result<()> {
        match self {
            Self::Spot => crate::catalog_startup::load_spot(factory, catalogs, deadline).await,
            Self::Funding => {
                crate::catalog_startup::load_funding(factory, catalogs, deadline).await
            }
        }
    }

    fn is_ready(self, catalogs: &CatalogManager) -> bool {
        match self {
            Self::Spot => catalogs.is_spot_ready(),
            Self::Funding => catalogs.is_funding_ready(),
        }
    }
}

/// A catalog load's shared outcome, lock and last error.
struct LoadState {
    ready: Arc<OnceCell<Result<()>>>,
    lock: Arc<tokio::sync::Mutex<()>>,
    last_error: Arc<std::sync::Mutex<Option<Error>>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{DEFAULT_API_URL, DEFAULT_WS_URL};

    #[test]
    fn config_defaults_point_at_devnet() {
        let cfg = Config::default();
        assert!(cfg.api_url.is_none());
        assert!(cfg.ws_url.is_none());
        assert!(cfg.hydrate_catalogs);
        assert!(cfg.api_key_id.is_none());
        assert!(cfg.environment.is_none());
        let client = Client::new(Config {
            hydrate_catalogs: false,
            ..cfg
        })
        .expect("client");
        assert_eq!(client.environment, *crate::POLYESTER_DEVNET_ENVIRONMENT);
        assert_eq!(client.api_url, DEFAULT_API_URL);
        assert_eq!(
            client.ws_url,
            crate::POLYESTER_DEVNET_ENVIRONMENT.websocket_url
        );
    }

    #[test]
    fn client_uses_named_environment_urls() {
        let client = Client::new(Config {
            environment: Some(crate::POLYESTER_TESTNET_ENVIRONMENT.clone()),
            hydrate_catalogs: false,
            ..Default::default()
        })
        .expect("client");
        assert_eq!(client.api_url, crate::POLYESTER_TESTNET_ENVIRONMENT.api_url);
        assert_eq!(
            client.ws_url,
            crate::POLYESTER_TESTNET_ENVIRONMENT.websocket_url
        );
        assert_eq!(client.environment.chain_id, 888169);
    }

    #[test]
    fn blank_config_urls_are_refused() {
        for blank in ["", "  "] {
            for (api_url, ws_url) in [(Some(blank), None), (None, Some(blank))] {
                let result = Client::new(Config {
                    environment: Some(crate::POLYESTER_TESTNET_ENVIRONMENT.clone()),
                    api_url: api_url.map(Into::into),
                    ws_url: ws_url.map(Into::into),
                    hydrate_catalogs: false,
                    ..Default::default()
                });
                let label = if api_url.is_some() {
                    "api_url"
                } else {
                    "ws_url"
                };
                match result {
                    Err(Error::Validation(message)) => assert_eq!(
                        message,
                        format!(
                            "{label} must not be empty; leave it None to use the environment's URL"
                        )
                    ),
                    Err(other) => panic!("blank {label} {blank:?}: {other:?}"),
                    Ok(_) => panic!("blank {label} {blank:?} was accepted"),
                }
            }
        }
    }

    #[test]
    fn explicit_devnet_urls_override_the_testnet_preset() {
        let client = Client::new(Config {
            environment: Some(crate::POLYESTER_TESTNET_ENVIRONMENT.clone()),
            api_url: Some(DEFAULT_API_URL.into()),
            ws_url: Some(DEFAULT_WS_URL.into()),
            hydrate_catalogs: false,
            ..Default::default()
        })
        .expect("client");
        assert_eq!(client.environment, *crate::POLYESTER_TESTNET_ENVIRONMENT);
        assert_eq!(client.api_url, DEFAULT_API_URL);
        assert_eq!(client.ws_url, DEFAULT_WS_URL);
    }

    /// Runs [`Client::from_env`] in a child process, so the test sets the
    /// environment without changing this process's.
    #[test]
    fn from_env_keeps_an_explicit_devnet_api_url_with_the_testnet_preset() {
        const CHILD: &str = "POLYESTER_SDK_TEST_FROM_ENV_CHILD";
        const NAME: &str =
            "client::tests::from_env_keeps_an_explicit_devnet_api_url_with_the_testnet_preset";
        if std::env::var_os(CHILD).is_some() {
            let client = Client::from_env().expect("from_env");
            assert_eq!(client.environment, *crate::POLYESTER_TESTNET_ENVIRONMENT);
            assert_eq!(client.api_url, DEFAULT_API_URL);
            assert_eq!(
                client.ws_url,
                crate::POLYESTER_TESTNET_ENVIRONMENT.websocket_url
            );
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", NAME, "--test-threads=1"])
            .env(CHILD, "1")
            .env(ENV_NAME_ENV, "testnet")
            .env("POLYESTER_API_URL", DEFAULT_API_URL)
            .env_remove("POLYESTER_WS_URL")
            .env_remove(auth::API_KEY_ID_ENV)
            .env_remove(auth::API_PRIVATE_KEY_ENV)
            .env_remove(crate::transport::ALLOW_INSECURE_HTTP_ENV)
            .output()
            .expect("run the child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child test failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// `POLYESTER_ACCOUNT_ID` as the API writes it, `acc_` and the base58 ID
    /// (`auth.me()`'s `accountId` over REST), is the default account: the
    /// order stream subscribes with it as with the bare ID. The variable is
    /// kept as given. Runs [`Client::from_env`] in a child process.
    #[cfg(feature = "privatews")]
    #[test]
    fn from_env_takes_an_account_id_with_its_acc_prefix() {
        const CHILD: &str = "POLYESTER_SDK_TEST_FROM_ENV_CHILD";
        const NAME: &str = "client::tests::from_env_takes_an_account_id_with_its_acc_prefix";
        let account = format!("acc_{}", crate::codecs::scalars::format_id(60));
        if std::env::var_os(CHILD).is_some() {
            let client = Client::from_env().expect("from_env");
            assert_eq!(client.default_account_id.as_deref(), Some(account.as_str()));
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async {
                let subscription = client
                    .orders
                    .subscribe(client.default_account_id.as_deref())
                    .await
                    .expect("orders.subscribe with the default account");
                drop(subscription);
                drop(client.orders.subscribe(None).await.expect("default"));
            });
            return;
        }
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", NAME, "--test-threads=1"])
            .env(CHILD, "1")
            .env(auth::ACCOUNT_ID_ENV, &account)
            .env(auth::API_KEY_ID_ENV, "ak_test")
            .env(
                auth::API_PRIVATE_KEY_ENV,
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            )
            // Nothing listens there: the stream only starts connecting.
            .env("POLYESTER_API_URL", "http://127.0.0.1:9")
            .env("POLYESTER_WS_URL", "ws://127.0.0.1:9")
            .env_remove(ENV_NAME_ENV)
            .env_remove(crate::transport::ALLOW_INSECURE_HTTP_ENV)
            .output()
            .expect("run the child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child test failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn config_debug_redacts_private_key() {
        let config = Config {
            api_key_id: Some("ak_test".into()),
            api_private_key: Some("super-secret-private-key".into()),
            ..Default::default()
        };
        let rendered = format!("{config:?}");
        assert!(rendered.contains("ak_test"));
        assert!(rendered.contains("[REDACTED]"));
        assert!(!rendered.contains("super-secret-private-key"));
    }

    #[test]
    fn config_debug_redacts_url_userinfo() {
        let config = Config {
            api_url: Some("https://fake-user:fake-url-password-marker@api.example.test".into()),
            ws_url: Some("wss://fake-user:fake-url-password-marker@ws.example.test".into()),
            ..Default::default()
        };
        for rendered in [format!("{config:?}"), format!("{config:#?}")] {
            assert!(!rendered.contains("fake-url-password-marker"), "{rendered}");
            assert!(!rendered.contains("fake-user"), "{rendered}");
            assert!(rendered.contains("api.example.test"), "{rendered}");
            assert!(rendered.contains("ws.example.test"), "{rendered}");
        }
    }

    #[test]
    fn ed25519_keypair_debug_redacts_secret() {
        let keypair = crate::models::Ed25519Keypair {
            public_key_hex: "abcd".into(),
            secret_key_hex: "super-secret-seed-hex".into(),
            public_key: vec![1, 2, 3],
            secret_key: b"super-secret-seed-bytes".to_vec(),
        };
        let rendered = format!("{keypair:?}");
        assert!(rendered.contains("abcd"));
        assert!(rendered.contains("[REDACTED]"));
        assert!(!rendered.contains("super-secret-seed-hex"));
        assert!(!rendered.contains("super-secret-seed-bytes"));
    }

    #[test]
    fn catalog_error_state_recovers_from_a_poisoned_mutex() {
        let client = Client::new(Config {
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        let state = Arc::clone(&client.catalog_last_error);
        let _ = std::thread::spawn(move || {
            let _guard = state.lock().unwrap();
            panic!("poison catalog error state");
        })
        .join();

        assert!(client.catalogs_last_error().is_none());
        *crate::realtime::lock_unpoisoned(&client.catalog_last_error) =
            Some(Error::transport("recovered"));
        assert_eq!(
            client.catalogs_last_error().map(|error| error.to_string()),
            Some("recovered".to_owned())
        );
    }

    #[test]
    fn client_rejects_remote_plaintext_api_url() {
        let err = match Client::new(Config {
            api_url: Some("http://api.example.test".into()),
            hydrate_catalogs: false,
            ..Default::default()
        }) {
            Ok(_) => panic!("remote http"),
            Err(err) => err,
        };
        assert!(matches!(err, Error::Validation(_)), "{err}");

        Client::new(Config {
            api_url: Some("http://api.example.test".into()),
            ws_url: Some("ws://api.example.test".into()),
            allow_insecure_http: true,
            hydrate_catalogs: false,
            ..Default::default()
        })
        .expect("insecure opt-in");
    }

    /// Devnet with plaintext API and websocket URLs on a private, non-loopback
    /// host, as a VPC endpoint whose TLS terminates elsewhere has.
    fn plaintext_vpc_params(allow_insecure: bool) -> crate::CreatePolyesterEnvironmentParams {
        let d = crate::POLYESTER_DEVNET_ENVIRONMENT.clone();
        crate::CreatePolyesterEnvironmentParams {
            name: d.name,
            api_url: "http://10.0.0.5:8080".into(),
            websocket_url: "ws://10.0.0.5:8080".into(),
            rpc_url: d.rpc_url,
            chain_id: d.chain_id,
            chain_name: d.chain_name,
            explorer_url: d.explorer_url,
            account_abstraction: d.account_abstraction,
            contracts: d.contracts,
            allow_insecure,
        }
    }

    #[test]
    fn client_accepts_environment_created_with_allow_insecure() {
        let env = crate::create_polyester_environment(plaintext_vpc_params(true)).expect("env");
        assert!(env.allow_insecure, "the environment keeps the opt-in");
        let client = Client::new(Config {
            environment: Some(env.clone()),
            hydrate_catalogs: false,
            ..Default::default()
        })
        .expect("client for an environment created with allow_insecure");
        assert_eq!(client.api_url, "http://10.0.0.5:8080");
        assert_eq!(client.ws_url, "ws://10.0.0.5:8080");
        assert!(client.environment.allow_insecure);

        // A copy keeps the opt-in of the environment it copies.
        let moved = env
            .with_urls(
                Some("http://10.0.0.6:8080"),
                Some("ws://10.0.0.6:8080"),
                None,
            )
            .expect("with_urls on an opted-in environment");
        assert!(moved.allow_insecure);
        Client::new(Config {
            environment: Some(moved),
            hydrate_catalogs: false,
            ..Default::default()
        })
        .expect("client for the with_urls copy");
    }

    #[test]
    fn client_refuses_remote_plaintext_environment_without_opt_in() {
        let err = crate::create_polyester_environment(plaintext_vpc_params(false))
            .expect_err("remote plaintext without the opt-in");
        assert!(matches!(err, Error::Validation(_)), "{err}");
        assert!(
            crate::POLYESTER_DEVNET_ENVIRONMENT
                .with_urls(Some("http://10.0.0.5:8080"), None, None)
                .is_err()
        );

        // Built without the opt-in, by setting the URLs on the struct.
        let mut env = crate::POLYESTER_DEVNET_ENVIRONMENT.clone();
        env.api_url = "http://10.0.0.5:8080".into();
        env.websocket_url = "ws://10.0.0.5:8080".into();
        let err = match Client::new(Config {
            environment: Some(env),
            hydrate_catalogs: false,
            ..Default::default()
        }) {
            Ok(_) => panic!("remote plaintext environment without the opt-in"),
            Err(err) => err,
        };
        assert!(matches!(err, Error::Validation(_)), "{err}");
    }

    #[test]
    fn environment_opt_in_does_not_cover_config_url_overrides() {
        let env = crate::create_polyester_environment(plaintext_vpc_params(true)).expect("env");
        let err = match Client::new(Config {
            environment: Some(env.clone()),
            api_url: Some("http://api.example.test".into()),
            hydrate_catalogs: false,
            ..Default::default()
        }) {
            Ok(_) => panic!("plaintext api_url override without allow_insecure_http"),
            Err(err) => err,
        };
        assert!(matches!(err, Error::Validation(_)), "{err}");
        let err = match Client::new(Config {
            environment: Some(env),
            ws_url: Some("ws://api.example.test".into()),
            hydrate_catalogs: false,
            ..Default::default()
        }) {
            Ok(_) => panic!("plaintext ws_url override without allow_insecure_http"),
            Err(err) => err,
        };
        assert!(matches!(err, Error::Validation(_)), "{err}");
    }

    #[test]
    fn client_new_without_creds_exposes_service_tree() {
        let client = Client::new(Config::default()).expect("client");
        assert!(!client.api_url.is_empty());
        let catalog_start = client
            .catalog_ready
            .get()
            .expect("construction outside Tokio records catalog state")
            .as_ref()
            .expect_err("catalog hydration cannot start without a runtime");
        assert!(
            catalog_start
                .to_string()
                .contains("outside a Tokio runtime")
        );
        assert_eq!(
            client.catalogs.base_quantity_scale_for_symbol("BTC-USDT"),
            None
        );
        // Touch service handles so the surface stays wired.
        let _ = (
            &client.auth,
            &client.market_data,
            &client.market_overview,
            &client.orders,
            &client.trades,
            &client.triggers,
            &client.balances,
            &client.pnl,
            &client.orderbook,
            &client.zipper,
            &client.transfers,
            &client.api_keys,
            &client.policies,
            &client.sub_accounts,
            &client.deposit,
            &client.withdraw,
            &client.vip,
            &client.fees,
            &client.rate_limits,
            &client.changelog,
            &client.daily_claims,
        );
    }

    #[tokio::test]
    async fn wait_for_catalogs_errors_when_hydration_fails() {
        let client = Client::new(Config {
            api_url: Some("http://127.0.0.1:9".into()),
            timeout: Duration::from_millis(50),
            hydrate_catalogs: true,
            ..Default::default()
        })
        .expect("client");

        let err = client
            .wait_for_catalogs()
            .await
            .expect_err("unreachable API must fail closed");
        assert!(
            err.to_string().contains("catalog hydration failed"),
            "unexpected error: {err}"
        );
        assert!(client.catalogs_last_error().is_some());
        assert!(client.catalog_ready.get().is_some());
    }

    #[tokio::test]
    async fn wait_for_catalogs_returns_immediately_when_disabled() {
        let client = Client::new(Config {
            api_url: Some("http://127.0.0.1:9".into()),
            timeout: Duration::from_millis(50),
            hydrate_catalogs: false,
            ..Default::default()
        })
        .expect("client");

        client.wait_for_catalogs().await.expect("disabled");
        assert!(client.catalog_ready.get().is_none());
    }
}
