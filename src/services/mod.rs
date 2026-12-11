//! Service wrappers over generated Connect clients.

#[cfg(feature = "alerts")]
mod alerts;
mod api_keys;
mod auth;
#[cfg(feature = "ledger-reads")]
mod balances;
#[cfg(feature = "orders-write")]
pub(crate) mod batch_item;
mod changelog;
pub(crate) mod correlation_id;
#[cfg(feature = "claims")]
mod daily_claims;
mod deposit_withdraw;
#[cfg(feature = "transfers")]
mod dust;
mod held_rule;
mod limits;
mod market_data;
#[cfg(feature = "orders-write")]
mod orders;
#[cfg(feature = "pnl")]
mod pnl;
mod policies;
mod profile;
pub(crate) mod retry_clock;
mod scope;
#[cfg(feature = "ledger-reads")]
mod statements;
pub(crate) mod system;
mod thin;
#[cfg(feature = "triggers")]
mod triggers;
pub(crate) mod unary;
pub(crate) mod violation_text;

#[cfg(feature = "alerts")]
#[cfg_attr(docsrs, doc(cfg(feature = "alerts")))]
pub use alerts::AlertsService;
pub use api_keys::ApiKeysService;
pub use auth::AuthService;
#[cfg(feature = "ledger-reads")]
#[cfg_attr(docsrs, doc(cfg(feature = "ledger-reads")))]
pub use balances::BalancesService;
#[cfg(feature = "changelog")]
#[cfg_attr(docsrs, doc(cfg(feature = "changelog")))]
pub use changelog::{
    ChangelogService, ListChangelogChangesOptions, ListChangelogDeploymentGroupsOptions,
    ListChangelogPostsOptions,
};
#[cfg(feature = "claims")]
#[cfg_attr(docsrs, doc(cfg(feature = "claims")))]
pub use daily_claims::DailyClaimsService;
#[cfg(feature = "deposit")]
#[cfg_attr(docsrs, doc(cfg(feature = "deposit")))]
pub use deposit_withdraw::DepositService;
#[cfg(feature = "zipper")]
#[cfg_attr(docsrs, doc(cfg(feature = "zipper")))]
pub use deposit_withdraw::ZipperService;
#[cfg(feature = "withdraw")]
#[cfg_attr(docsrs, doc(cfg(feature = "withdraw")))]
pub use deposit_withdraw::{
    PreparedTradingWithdraw, WithdrawService, new_trading_withdraw_idempotency_key,
    new_trading_withdraw_nonce,
};
#[cfg(feature = "transfers")]
#[cfg_attr(docsrs, doc(cfg(feature = "transfers")))]
pub use dust::DustConversionService;
#[cfg(feature = "marketdata")]
#[cfg_attr(docsrs, doc(cfg(feature = "marketdata")))]
pub use market_data::MarketDataService;
#[cfg(feature = "orderbook")]
#[cfg_attr(docsrs, doc(cfg(feature = "orderbook")))]
pub use market_data::{CreateSubscriptionOptions, OrderbookService};
#[cfg(feature = "marketoverview")]
#[cfg_attr(docsrs, doc(cfg(feature = "marketoverview")))]
pub use market_data::{
    ListMarketOverviewOptions, MarketOverviewCreateSubscriptionOptions, MarketOverviewService,
};
#[cfg(feature = "orders-write")]
pub(crate) use orders::scale_order;
#[cfg(feature = "orders-write")]
#[cfg_attr(docsrs, doc(cfg(feature = "orders-write")))]
pub use orders::{OrdersService, TradesService};
#[cfg(feature = "pnl")]
#[cfg_attr(docsrs, doc(cfg(feature = "pnl")))]
pub use pnl::{
    ListDailyProfitAndLossOptions, ProfitAndLossOptions, ProfitAndLossService,
    TradingStatisticsOptions,
};
pub use policies::PoliciesService;
pub use profile::ProfileService;
#[cfg(feature = "ledger-reads")]
#[cfg_attr(docsrs, doc(cfg(feature = "ledger-reads")))]
pub use statements::{CreateStatementExportOptions, StatementsService};
pub use system::ListStatusEventsOptions;
pub use thin::*;
#[cfg(feature = "triggers")]
#[cfg_attr(docsrs, doc(cfg(feature = "triggers")))]
pub use triggers::TriggersService;

use crate::catalogs::Manager as CatalogManager;
use crate::errors::{Error, Result};
use crate::transport::Factory;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::OnceCell;

use crate::realtime::Client as RealtimeClient;

/// Shared dependencies for service constructors.
#[derive(Clone)]
pub struct ServiceContext {
    pub factory: Factory,
    pub catalogs: Arc<CatalogManager>,
    pub default_sub_account_id: Option<String>,
    pub default_account_id: Option<String>,
    pub realtime: RealtimeClient,
    /// Outcome of the spot config's load.
    pub catalog_ready: Arc<OnceCell<Result<()>>>,
    /// Outcome of the funding (deposit/withdraw) config's load.
    pub funding_ready: Arc<OnceCell<Result<()>>>,
    pub hydrate_catalogs_enabled: bool,
}

impl ServiceContext {
    /// Wait for construction-time catalog hydration when enabled, before a
    /// call resolves a display symbol or reads a pair's scales.
    ///
    /// A failed hydration is returned as [`Error::CatalogHydration`], so a
    /// call names why the catalogs are missing instead of refusing the symbol.
    pub async fn wait_for_catalogs(&self) -> Result<()> {
        self.hydration_outcome()
            .await
            .map_err(Error::catalog_hydration)
    }

    /// Wait for the funding (deposit/withdraw) config the client began
    /// loading when it was created, for a call that decodes with it. A failed
    /// load is returned as [`Error::CatalogHydration`] naming it.
    pub async fn wait_for_funding_catalog(&self) -> Result<()> {
        self.outcome_of(&self.funding_ready, || self.catalogs.is_funding_ready())
            .await
            .map_err(Error::catalog_hydration)
    }

    /// Wait for construction-time catalog hydration, whatever its outcome, for
    /// a call that only labels or scales its results from the catalogs and
    /// works without them.
    pub(crate) async fn settle_catalogs(&self) {
        let _ = self.hydration_outcome().await;
    }

    async fn hydration_outcome(&self) -> Result<()> {
        self.outcome_of(&self.catalog_ready, || self.catalogs.is_spot_ready())
            .await
    }

    /// The outcome of one catalog's load: `Ok` once `is_ready`, otherwise
    /// what the load ended with.
    async fn outcome_of(
        &self,
        load: &OnceCell<Result<()>>,
        is_ready: impl Fn() -> bool,
    ) -> Result<()> {
        if !self.hydrate_catalogs_enabled {
            return Ok(());
        }
        if is_ready() {
            return Ok(());
        }
        if let Some(result) = load.get() {
            return result.clone();
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while load.get().is_none() {
            if is_ready() {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(Error::validation(
                    "catalogs are not ready; await client.wait_for_catalogs() before placing orders",
                ));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if is_ready() {
            return Ok(());
        }
        load.get().cloned().unwrap_or_else(|| {
            Err(Error::validation(
                "catalogs are not ready; await client.wait_for_catalogs() before placing orders",
            ))
        })
    }
}
