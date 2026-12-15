//! Helpers for live and offline integration tests (Go/Python parity).

mod call;
mod client;
mod env;
mod trade;
#[cfg(test)]
mod trade_symbol_test;
mod wait;

pub use call::*;
pub use client::*;
pub use env::*;
pub use trade::*;
pub use wait::*;

/// `id` as a public ID of `kind`, as REST writes it (`ord_XpsZERAyJ1Z`).
pub fn pid(kind: polyester::public_id::IdKind, id: u64) -> String {
    polyester::public_id::format_public_id(kind, id).expect("a kind with a number")
}
