//! One client order ID gives one outcome on every transport: the trade
//! session checks a client order ID with the Orders API's rule for the same
//! command, so an ID the REST path trims and sends is trimmed and sent here,
//! one it leaves out is left out here, and one it refuses is refused here.
//!
//! A create takes an optional ID, as REST create does
//! (`optional_new_order_client_order_id`): empty or blank is no ID, sent as
//! the schema's empty `clientOrderId`, and a `trg:` name is refused. A batch
//! create item's ID is sent as REST batch create sends it: trimmed when it
//! keeps the rule, and otherwise as given, for the server to reject that
//! item alone. A modify, batch replace, cancel or batch cancel names an order by
//! it, as the REST key does (`require_client_style_id`): empty or blank is
//! refused.

use std::time::{Duration, UNIX_EPOCH};

use crate::errors::{Error, Result};
use crate::services::batch_item::client_order_id_as_given;
use crate::services::correlation_id::{
    optional_new_order_client_order_id, require_client_style_id,
};
use crate::tradews::codec;
use crate::tradews::sbe;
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

/// What the REST path does with `id` for `command`: the ID it sends (empty
/// for none), or a refusal.
fn rest(command: &str, id: &str) -> Result<String> {
    match command {
        "create" => optional_new_order_client_order_id(Some(id)).map(Option::unwrap_or_default),
        // The API answers a batch create item's client order ID for that
        // item alone: one that keeps the rule is trimmed, another is sent
        // as given.
        "batch create" => Ok(client_order_id_as_given(Some(id))),
        _ => require_client_style_id(id, "client_order_id"),
    }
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
        "\t",
        "has space",
        "bad!",
        &"x".repeat(36),
        &format!(" {} ", "x".repeat(36)),
        &"x".repeat(37),
    ] {
        for (command, encoded) in encodings(id) {
            match (rest(command, id), encoded) {
                (Ok(sent), Ok(bytes)) => {
                    let want = encodings(&sent).into_iter().find(|(c, _)| *c == command);
                    let want = want.unwrap().1.expect("the REST value encodes");
                    assert_eq!(
                        bytes, want,
                        "{command} {id:?}: want {sent:?} sent, as REST sends"
                    );
                }
                (Err(_), Err(Error::Validation(_))) => {}
                (rest, encoded) => panic!(
                    "{command} {id:?}: REST gives {:?}, the trade session {:?}",
                    rest.map_err(|e| e.to_string()),
                    encoded.map(|_| "sent").map_err(|e| e.to_string())
                ),
            }
        }
    }
}

/// A create without a client order ID sends the schema's empty
/// `clientOrderId`, its "omitted".
#[test]
fn a_create_without_a_client_order_id_sends_it_empty() {
    for id in ["", " ", "\t\n"] {
        let frame =
            codec::encode_create(&order(id), 2, &deadline(), &*super::pairs()).expect("sent");
        let header = sbe::message_header_codec::MessageHeaderDecoder::default()
            .wrap(sbe::ReadBuf::new(&frame), 0);
        let mut d = sbe::create_order_codec::CreateOrderDecoder::default().header(header, 0);
        let coordinates = d.client_order_id_decoder();
        assert_eq!(d.client_order_id_slice(coordinates), b"", "{id:?}");
    }
}

/// A new order whose client order ID starts with `trg:`, the prefix the API
/// reserves for the orders a trigger places, is refused before sending with
/// the API's code, as the REST create refuses it; a batch create item's is
/// sent, as REST batch create sends it, for the server to reject that item
/// alone. Commands that name an existing order by its client order ID send a
/// trigger's name: that is how a trigger's order is modified, replaced and
/// canceled.
#[test]
fn a_new_order_cannot_take_the_trigger_prefix() {
    for id in ["trg:1", "trg:40:1", " trg:40:1 "] {
        for (command, encoded) in encodings(id) {
            match (command, encoded) {
                ("create", Err(Error::Api { code, message, .. })) => {
                    assert_eq!(
                        code, "ERROR_CODE_INVALID_CLIENT_ORDER_ID",
                        "{command} {id:?}"
                    );
                    assert!(message.contains("trg:"), "{command} {id:?}: {message}");
                }
                ("create", other) => panic!(
                    "{command} {id:?}: want a refusal, got {:?}",
                    other.map(|_| "sent")
                ),
                (_, encoded) => {
                    encoded.unwrap_or_else(|err| panic!("{command} {id:?}: {err}"));
                }
            }
        }
    }
    for id in ["TRG:1", "xtrg:1", "trg-1"] {
        for (command, encoded) in encodings(id) {
            encoded.unwrap_or_else(|err| panic!("{command} {id:?}: {err}"));
        }
    }
}
