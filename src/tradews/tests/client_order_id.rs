//! One client order ID gives one outcome on every transport: the trade
//! session checks a client order ID with the Orders API rule, so an ID the
//! REST path trims and sends is trimmed and sent here, and one it refuses is
//! refused here, on every command that carries one.

use std::time::{Duration, UNIX_EPOCH};

use crate::errors::{Error, Result};
use crate::services::correlation_id::require_client_style_id;
use crate::tradews::codec;
use crate::tradews::{
    BatchCancelOrders, BatchCreateOrders, BatchReplaceOrders, CancelItem, Deadline, ModifyOrder,
    OrderRef, PostOnlyOrder, ReplaceItem, Side,
};
use crate::types::{Price, Quantity, QuantityDomain};

const PAIR: u32 = 7;

fn deadline() -> Deadline {
    Deadline::new(
        UNIX_EPOCH + Duration::from_millis(1_790_000_000_123),
        Duration::from_millis(500),
    )
    .unwrap()
}

fn order(client: &str) -> PostOnlyOrder {
    PostOnlyOrder {
        symbol_id: PAIR,
        side: Side::Buy,
        price: Price::from_ticks(95_000_000_000_000, None).unwrap(),
        qty: Quantity::from_scaled(1_000_000, None, QuantityDomain::OrderBase, None, Some(PAIR))
            .unwrap(),
        client_order_id: client.into(),
    }
}

/// Every command that carries a client order ID, encoded with `id`. The
/// correlation IDs are fixed, so the same ID gives the same bytes.
fn encodings(id: &str) -> Vec<(&'static str, Result<Vec<u8>>)> {
    let pairs = &*super::pairs();
    let d = deadline();
    let client = || OrderRef::Client(id.into());
    let mut modify = ModifyOrder::new(PAIR, client());
    modify.correlation_id = 4;
    modify.price = Some(Price::from_ticks(95_100_000_000_000, None).unwrap());
    let mut batch_create = BatchCreateOrders::new(vec![order(id)]);
    batch_create.correlation_id = 3;
    let mut batch_replace = BatchReplaceOrders::new(
        PAIR,
        vec![ReplaceItem {
            order: client(),
            qty: None,
            price: Some(Price::from_ticks(95_050_000_000_000, None).unwrap()),
        }],
    );
    batch_replace.correlation_id = 5;
    let mut batch_cancel = BatchCancelOrders::new(vec![CancelItem {
        symbol_id: PAIR,
        order: client(),
    }]);
    batch_cancel.correlation_id = 7;
    vec![
        ("create", codec::encode_create(&order(id), 2, &d, pairs)),
        (
            "batch create",
            codec::encode_batch_create(&batch_create, &d, pairs),
        ),
        ("modify", codec::encode_modify(&modify, &d, pairs)),
        (
            "batch replace",
            codec::encode_batch_replace(&batch_replace, &d, pairs),
        ),
        ("cancel", codec::encode_cancel(PAIR, &client(), 6, &d)),
        (
            "batch cancel",
            codec::encode_batch_cancel(&batch_cancel, &d),
        ),
    ]
}

#[test]
fn client_order_ids_follow_the_orders_api_rule() {
    for id in [
        "q-a1",
        " q-a1",
        "q-a1 ",
        "\tq-a1\n",
        "\u{00A0}q-a1",
        "",
        " ",
        "has space",
        "bad!",
        &"x".repeat(36),
        &format!(" {} ", "x".repeat(36)),
        &"x".repeat(37),
    ] {
        let rest = require_client_style_id(id, "client_order_id");
        let sent = rest.as_deref().ok().map(encodings);
        for (command, encoded) in encodings(id) {
            match (&rest, encoded) {
                (Ok(_), Ok(bytes)) => {
                    let want = sent.as_ref().unwrap().iter().find(|(c, _)| *c == command);
                    let want = want.unwrap().1.as_ref().unwrap();
                    assert_eq!(&bytes, want, "{command} {id:?}: want the REST value sent");
                }
                (Err(_), Err(Error::Validation(_))) => {}
                (rest, encoded) => panic!(
                    "{command} {id:?}: the REST rule gives {:?}, the trade session {:?}",
                    rest.as_ref().map(String::as_str),
                    encoded.map(|_| "sent")
                ),
            }
        }
    }
}
