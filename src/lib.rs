//! Official Rust SDK for Polyester APIs.
//!
//! Built on [Connect for Rust](https://github.com/connectrpc/connect-rust) and
//! Polyester's published Protobuf contracts (Buffa + Connect codegen).
//!
//! # Quick start
//!
//! ```rust,no_run
//! use polyester::{Client, Config};
//! use polyester::types::{Price, Quantity};
//!
//! #[tokio::main]
//! async fn main() -> polyester::Result<()> {
//!     let client = Client::new(Config {
//!         environment: Some(polyester::POLYESTER_TESTNET_ENVIRONMENT.clone()),
//!         api_key_id: Some("ak_...".into()),
//!         api_private_key: Some("...".into()),
//!         default_account_id: Some("...".into()),
//!         ..Default::default()
//!     })?;
//!     let _ = client.auth.me().await?;
//!     Ok(())
//! }
//! ```
//!
//! # Qty / price
//!
//! Order write APIs take [`types::Price`] / [`types::Quantity`] only, built
//! from decimal text or from the integer units the protocol carries. Floats
//! and bare integers are rejected. Each constructor takes the market symbol
//! the value is bound to, or `None`.
//!
//! ```rust
//! use polyester::types::{Price, Quantity, QuantityDomain};
//!
//! # fn main() -> polyester::Result<()> {
//! // Humans: decimal text. A quantity names its scale (decimal places).
//! let price = Price::from_decimal_str("1.5", None)?;
//! let qty = Quantity::from_decimal_str("0.01", 8, None, None)?;
//!
//! // Bots: price ticks (1.5 at 1e-9 per tick) and scaled quantities.
//! assert_eq!(Price::from_ticks(1_500_000_000, None)?, price);
//! assert_eq!(
//!     Quantity::from_scaled(1_000_000, Some(8), QuantityDomain::OrderBase, None, None)?,
//!     qty,
//! );
//! # Ok(())
//! # }
//! ```

#![cfg_attr(docsrs, feature(doc_cfg))]
// Without every service feature, helpers that only the left-out services use
// stay compiled and unused; the full build keeps these lints.
#![cfg_attr(not(feature = "full"), allow(dead_code, unused_imports))]
#![allow(clippy::module_inception)]

/// Generated Buffa message types (`crate::proto` for Connect stubs).
pub mod proto;

/// Generated ConnectRPC service clients and server traits.
#[path = "connect_gen/mod.rs"]
pub mod connect;

#[cfg(test)]
mod answer_test_server;
pub mod auth;
mod catalog_startup;
pub mod catalogs;
pub mod client;
#[cfg(test)]
mod client_secret_release_tests;
pub mod codecs;
#[cfg(test)]
mod crypto_golden_tests;
pub mod environment;
pub mod errors;
pub mod marketoverview;
#[cfg(feature = "marketdata")]
#[cfg_attr(docsrs, doc(cfg(feature = "marketdata")))]
pub mod marketstream;
pub mod models;
pub mod orderbook;
pub mod reconnect;
#[cfg(test)]
mod reconnect_test_server;
#[cfg(test)]
mod reply_id_inventory_tests;
#[cfg(test)]
mod rpc_auth_routing_tests;
pub mod services;
#[cfg(test)]
mod signing_deadline_tests;
mod tls;
#[cfg(feature = "tradews")]
#[cfg_attr(docsrs, doc(cfg(feature = "tradews")))]
pub mod tradews;
pub mod transport;
pub mod types;
mod unpublished;
pub mod update_warning;
pub mod user_agent;

pub mod realtime;

/// On-chain Funding and smart-account helpers.
///
/// Calldata encoders, Safe CREATE2 prediction, and UserOperation submit.
pub mod chain;

pub use client::{Client, Config};
pub use environment::{
    AccountAbstractionEnvironment, ContractsEnvironment, CreatePolyesterEnvironmentParams,
    EntryPointConfig, POLYESTER_DEVNET_ENVIRONMENT, POLYESTER_TESTNET_ENVIRONMENT,
    PolyesterEnvironment, SafeDeploymentConfig, create_polyester_environment,
    environment_from_name,
};
pub use errors::{
    AnswerMeta, CatalogLoadFailure, DeadlineHorizon, Error, Result, SubscriptionEndReason,
    TimestampWindow, auth_codes, order_codes, problem_codes,
};
/// The `k256` crate this SDK links, for the secp256k1 keys its API takes
/// (`chain::sign_safe_user_operation` takes a `k256::ecdsa::SigningKey`).
/// Build keys through `polyester::k256` and they always match this SDK's
/// version, with no direct `k256` dependency to keep in step.
pub use k256;
pub use reconnect::ReconnectLimiter;
#[cfg(feature = "withdraw")]
#[cfg_attr(docsrs, doc(cfg(feature = "withdraw")))]
pub use services::{
    PreparedTradingWithdraw, new_trading_withdraw_idempotency_key, new_trading_withdraw_nonce,
};
pub use types::{
    AssetAmount, Price, PriceTicks, QtyScaled, Quantity, QuantityDomain,
    resolve_asset_amount_scaled, resolve_price_ticks, resolve_qty_scaled, resolve_quote_qty_scaled,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// For the SDK's own tests only, under the non-default `test-util` feature:
/// not a supported API, and it may change in any release.
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub mod test_util {
    use std::future::Future;

    /// Runs `fut` with the read retries it makes timed by their own backoff
    /// waits alone: each wait advances the retry budget's clock by itself,
    /// and the attempts take no time on it, however long the runner takes to
    /// answer them. The waits are still slept in real time, and every other
    /// timer keeps tokio's clock.
    pub async fn with_backoff_clock<F: Future>(fut: F) -> F::Output {
        crate::services::retry_clock::backoff::scope(Box::pin(fut)).await
    }

    /// The backoff waited so far inside [`with_backoff_clock`], summed;
    /// `None` outside it.
    pub fn backoff_waited() -> Option<std::time::Duration> {
        crate::services::retry_clock::backoff::now()
    }

    /// Runs `fut` with the wall clock an HTTP-date `Retry-After` is counted
    /// from fixed at `now`, so the delay such a date asks for is the same on
    /// every run. Only errors mapped inside `fut`'s own task read it.
    pub async fn with_wall_clock<F: Future>(now: std::time::SystemTime, fut: F) -> F::Output {
        crate::services::retry_clock::wall::scope(now, Box::pin(fut)).await
    }
}

pub mod problem;
pub mod public_id;

/// Compiles every Rust example in `README.md` as a doctest so README drift
/// fails `cargo test --doc`.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
