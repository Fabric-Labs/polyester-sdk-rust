//! Proto → SDK model decoders (Go `codecs/decode` parity).

mod address_book;
mod admin;
#[cfg(feature = "alerts")]
mod alerts;
mod asset_info;
mod auth;
mod balances;
mod changelog;
mod common;
#[cfg(feature = "claims")]
mod daily_claims;
mod deposit_withdraw;
mod dust;
mod enums;
#[cfg(feature = "fees")]
mod fees;
#[cfg(feature = "guard")]
mod guard_signer;
#[cfg(feature = "lifecycle")]
mod lifecycle;
#[cfg(test)]
mod lifecycle_flow_fields_tests;
#[cfg(test)]
mod lifecycle_flow_steps_tests;
#[cfg(test)]
mod list_item_ids_tests;
mod market_data;
#[cfg(feature = "marketoverview")]
mod market_overview;
mod money;
mod order_lists;
#[cfg(feature = "orderbook")]
mod orderbook;
mod orders;
#[cfg(feature = "pnl")]
mod pnl;
mod policies;
mod ratelimit;
mod realtime;
#[cfg(all(test, feature = "full"))]
mod required_public_ids_tests;
#[cfg(test)]
mod required_read_ids_tests;
#[cfg(test)]
mod required_reply_ids_tests;
mod statements;
mod sub_accounts;
mod system;
mod trading_rate_limits;
#[cfg(feature = "triggers")]
mod triggers;
#[cfg(feature = "vip")]
mod vip;
mod zipper;

pub use address_book::*;
pub use admin::*;
#[cfg(feature = "alerts")]
#[cfg_attr(docsrs, doc(cfg(feature = "alerts")))]
pub use alerts::*;
pub use asset_info::*;
pub use auth::*;
pub use balances::*;
pub use changelog::*;
pub use common::*;
#[cfg(feature = "claims")]
#[cfg_attr(docsrs, doc(cfg(feature = "claims")))]
pub use daily_claims::*;
pub use deposit_withdraw::*;
pub use dust::*;
pub use enums::*;
#[cfg(feature = "fees")]
#[cfg_attr(docsrs, doc(cfg(feature = "fees")))]
pub use fees::*;
#[cfg(feature = "guard")]
#[cfg_attr(docsrs, doc(cfg(feature = "guard")))]
pub use guard_signer::*;
#[cfg(feature = "lifecycle")]
#[cfg_attr(docsrs, doc(cfg(feature = "lifecycle")))]
pub use lifecycle::*;
pub use market_data::*;
#[cfg(feature = "marketoverview")]
#[cfg_attr(docsrs, doc(cfg(feature = "marketoverview")))]
pub use market_overview::*;
pub use money::*;
pub use order_lists::*;
#[cfg(feature = "orderbook")]
#[cfg_attr(docsrs, doc(cfg(feature = "orderbook")))]
pub use orderbook::*;
pub use orders::*;
#[cfg(feature = "pnl")]
#[cfg_attr(docsrs, doc(cfg(feature = "pnl")))]
pub use pnl::*;
pub use policies::*;
pub use ratelimit::*;
pub use realtime::*;
pub use statements::*;
pub use sub_accounts::*;
pub use system::*;
pub use trading_rate_limits::*;
#[cfg(feature = "triggers")]
#[cfg_attr(docsrs, doc(cfg(feature = "triggers")))]
pub use triggers::*;
#[cfg(feature = "vip")]
#[cfg_attr(docsrs, doc(cfg(feature = "vip")))]
pub use vip::*;
pub use zipper::*;
