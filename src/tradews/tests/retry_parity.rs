//! A refusal reads the same on the trading WebSocket as on the Orders API:
//! every code both name, in the published code table.

use std::collections::BTreeMap;
use std::time::SystemTime;

use buffa::Enumeration as _;
use connectrpc::{ConnectError, ErrorCode, ErrorDetail};

use super::super::{Command, Reject, RejectCode, TradeError};
use crate::Error;
use crate::errors::map_connect_error;
use crate::proto::orders::v1::{ErrorCode as OrderErrorCode, ErrorDetail as OrderErrorDetail};

/// The command's refusal with `code`.
fn refused(command: Command, code: RejectCode) -> Error {
    Error::TradeSession(TradeError::Rejected(Box::new(Reject {
        command,
        correlation_id: 1,
        code,
        detail: String::new(),
        retry_after: None,
        existing_order_id: None,
        rejected_at: SystemTime::UNIX_EPOCH,
    })))
}

/// The orders codes of the published code table that the WebSocket's schema
/// names too, by name, with the ConnectRPC code each is answered with.
fn shared_codes() -> BTreeMap<String, (RejectCode, ErrorCode)> {
    let table: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/rest_error_codes.json"
    ))
    .unwrap();
    let by_name: BTreeMap<String, RejectCode> = (1..u16::MAX)
        .map(RejectCode::from_raw)
        .filter_map(|code| Some((code.name()?, code)))
        .collect();
    table["codes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| {
            row["catalogs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|catalog| catalog == "orders-api-write:ordererrors")
        })
        .filter_map(|row| {
            let name = row["code"].as_str().unwrap();
            let connect = serde_json::from_value(row["connect"].clone()).unwrap();
            Some((name.to_owned(), (*by_name.get(name)?, connect)))
        })
        .collect()
}

/// The Orders API's answer with `name`, over ConnectRPC.
fn orders_answer(name: &str, connect: ErrorCode) -> Error {
    let detail = OrderErrorDetail {
        code: OrderErrorCode::from_proto_name(&format!("ERROR_CODE_{name}"))
            .unwrap()
            .into(),
        ..Default::default()
    };
    map_connect_error(
        ConnectError::new(connect, "refused")
            .with_detail(ErrorDetail::from_message("orders.v1.ErrorDetail", &detail)),
    )
}

/// `UNAVAILABLE` is the one difference: it refuses a single command outright
/// on the WebSocket, and leaves an Orders API write unknown.
#[test]
fn a_single_command_is_retryable_where_the_orders_api_is() {
    let codes = shared_codes();
    assert!(codes.len() > 200, "only {} codes compared", codes.len());
    let mut differ = Vec::new();
    for (name, (code, connect)) in &codes {
        let api = orders_answer(name, *connect).is_retryable();
        for command in [Command::CreateOrder, Command::CancelOrder] {
            if refused(command, *code).is_retryable() != api {
                differ.push((name.as_str(), command, api));
            }
        }
    }
    assert_eq!(
        differ,
        [
            ("UNAVAILABLE", Command::CreateOrder, false),
            ("UNAVAILABLE", Command::CancelOrder, false),
        ]
    );
}

/// The limits that free up, and Quick Swap's broker setup still loading:
/// nothing changed, so a single command and a whole batch may be sent again.
#[test]
fn a_limit_that_frees_up_is_retryable() {
    let codes = shared_codes();
    for name in [
        "CLIENT_ORDER_IDS_EXHAUSTED",
        "CLIENT_ORDER_ID_CAPACITY_REACHED",
        "MARKET_LADDER_LIMIT_EXCEEDED",
        "MARKET_TRIGGER_LIMIT_EXCEEDED",
        "MARKET_TWAP_LIMIT_EXCEEDED",
        "NEW_ACCOUNT_CAPACITY_REACHED",
        "PRICE_LEVELS_EXHAUSTED",
        "QUICKSWAP_BROKER_ACCOUNT_UNAVAILABLE",
        "QUICKSWAP_BROKER_FEE_TERMS_UNAVAILABLE",
        "REQUEST_RECEIPTS_EXHAUSTED",
        "RESERVATION_CAPACITY_REACHED",
        "TRIGGER_CAPACITY_REACHED",
        "TRIGGER_CONTROL_SHARE_EXHAUSTED",
        "TWAP_CAPACITY_REACHED",
    ] {
        for command in [
            Command::CreateOrder,
            Command::CancelOrder,
            Command::BatchCreateOrders,
        ] {
            let err = refused(command, codes[name].0);
            assert!(
                err.is_retryable() && !err.mutation_outcome_unknown(),
                "{name} on {command}"
            );
        }
    }
}

/// A limit the contract marks final stays final.
#[test]
fn a_final_limit_is_not_retryable() {
    let codes = shared_codes();
    for name in [
        "ACCOUNT_RESERVATION_LIMIT_REACHED",
        "ACCOUNT_ROUTING_INVALID",
        "CANCEL_ALL_AFTER_KEY_LIMIT_REACHED",
        "ORDER_SEQUENCE_EXHAUSTED",
        "QUICKSWAP_CAPACITY_REACHED",
        "TRIGGER_FIRE_LIMIT_REACHED",
        "TRIGGER_LIMIT_EXCEEDED",
    ] {
        let err = refused(Command::CreateOrder, codes[name].0);
        assert!(
            !err.is_retryable() && !err.mutation_outcome_unknown(),
            "{name}"
        );
    }
}

/// A whole batch refused after some of its items may be in effect keeps an
/// unknown outcome, whatever the code says of a single command.
#[test]
fn a_whole_batch_keeps_its_unknown_outcome() {
    for (command, codes) in [
        (
            Command::BatchCreateOrders,
            &[
                "UNAVAILABLE",
                "PAIR_BACKLOGGED",
                "CELL_BACKLOGGED",
                "SHARD_BACKLOGGED",
            ][..],
        ),
        (
            Command::BatchCancelOrders,
            &[
                "UNAVAILABLE",
                "PAIR_BACKLOGGED",
                "CELL_BACKLOGGED",
                "SHARD_BACKLOGGED",
            ][..],
        ),
        (Command::BatchReplaceOrders, &["UNAVAILABLE"][..]),
    ] {
        for name in codes {
            let code = (1..u16::MAX)
                .map(RejectCode::from_raw)
                .find(|code| code.name().as_deref() == Some(*name))
                .unwrap();
            let err = refused(command, code);
            assert!(
                err.mutation_outcome_unknown() && !err.is_retryable(),
                "{name} on {command}"
            );
        }
    }
}

/// The refusals only an order that sets `allow_borrow` meets: nothing was
/// placed, and only `BORROW_CAPACITY_UNAVAILABLE` passes on a later retry, of
/// a whole batch too.
#[test]
fn margin_refusals_are_final_except_for_borrow_capacity() {
    for (code, retryable) in [
        (RejectCode::ROLE_MARGIN_TRADE_DENY, false),
        (RejectCode::API_KEY_MARGIN_TRADE_DENY, false),
        (RejectCode::POLICY_MARGIN_TRADE_DENY, false),
        (RejectCode::ASSET_NOT_BORROWABLE, false),
        (RejectCode::BORROW_CAPACITY_UNAVAILABLE, true),
        (RejectCode::ACCOUNT_MARGIN_NOT_ENABLED, false),
        (RejectCode::ACCOUNT_DEBT_LIMIT_REACHED, false),
    ] {
        for command in [Command::CreateOrder, Command::BatchCreateOrders] {
            let err = refused(command, code);
            assert_eq!(
                (err.is_retryable(), err.mutation_outcome_unknown()),
                (retryable, false),
                "{code} on {command}"
            );
        }
    }
}
