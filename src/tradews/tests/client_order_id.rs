//! One client order ID gives one outcome on every transport: the trade
//! session checks a client order ID with the Orders API's rule for the same
//! command, so an ID the REST path sends is sent here, as given and never
//! trimmed, one it leaves out is left out here, and one it refuses is refused
//! here.
//!
//! A create takes an optional ID as a string, where empty is REST's `None`:
//! no ID, sent as the schema's empty `clientOrderId`. A whitespace-only one is
//! refused, as REST refuses a blank one, and so is a `trg:` name
//! (`optional_new_order_client_order_id`). A batch create item's ID is sent
//! as REST batch create sends it: as given, for the server to reject that
//! item alone when it breaks the rule, and a whitespace-only one refused. A
//! modify, batch replace, cancel or batch cancel names an order by it, as the
//! REST key does (`require_client_style_id`): empty or blank is refused.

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
        allow_borrow: false,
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
    // The trade session's empty string is REST's `None`.
    let given = (!id.is_empty()).then_some(id);
    match command {
        "create" => optional_new_order_client_order_id(given).map(Option::unwrap_or_default),
        // The API answers a batch create item's client order ID for that
        // item alone, so it is sent as given; REST batch create refuses a
        // blank one first.
        "batch create" if id.trim().is_empty() && !id.is_empty() => {
            Err(Error::validation("client_order_id must not be blank"))
        }
        "batch create" => Ok(client_order_id_as_given(given)),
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
                // The create refuses as REST create does, with its code.
                (Err(Error::Api { code: want, .. }), Err(Error::Api { code, .. }))
                    if command == "create" && code == want => {}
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
/// `clientOrderId`, its "omitted". A whitespace-only one is refused, never
/// sent as none, on create and batch create alike.
#[test]
fn a_create_without_a_client_order_id_sends_it_empty() {
    let frame = codec::encode_create(&order(""), 2, &deadline(), &*super::pairs()).expect("sent");
    let header = sbe::message_header_codec::MessageHeaderDecoder::default()
        .wrap(sbe::ReadBuf::new(&frame), 0);
    let mut d = sbe::create_order_codec::CreateOrderDecoder::default().header(header, 0);
    let coordinates = d.client_order_id_decoder();
    assert_eq!(d.client_order_id_slice(coordinates), b"");
    for id in [" ", "\t\n"] {
        for (command, encoded) in encodings(id) {
            assert!(
                matches!(&encoded, Err(Error::Validation(m)) if m.contains("blank")
                    || m.contains("required")),
                "{command} {id:?}: {:?}",
                encoded.map(|_| "sent")
            );
        }
    }
}

/// A padded client order ID on the trade session's create is refused as the
/// REST create refuses it: `ERROR_CODE_INVALID_CLIENT_ORDER_ID`, naming
/// `order.client_order_id`. A whitespace-only one stays an uncoded
/// validation error.
#[test]
fn a_padded_client_order_id_on_create_carries_the_api_code() {
    for id in [" known-id ", "known-id ", "bad!", &"x".repeat(37)] {
        let session = codec::encode_create(&order(id), 2, &deadline(), &*super::pairs())
            .expect_err("a bad ID");
        let rest = optional_new_order_client_order_id(Some(id)).expect_err("a bad ID");
        let coded = |err: &Error| match err {
            Error::Api { code, .. } => {
                let paths: Vec<_> = err
                    .violations()
                    .iter()
                    .map(|v| (v.field_path.clone(), v.rule_id.clone()))
                    .collect();
                (code.clone(), err.to_string(), paths)
            }
            other => panic!("{id:?}: want Error::Api, got {other:?}"),
        };
        assert_eq!(coded(&session), coded(&rest), "{id:?}");
        assert_eq!(coded(&session).0, "ERROR_CODE_INVALID_CLIENT_ORDER_ID");
    }
    for id in [" ", "\t\n"] {
        let err = codec::encode_create(&order(id), 2, &deadline(), &*super::pairs())
            .expect_err("a blank ID");
        assert!(matches!(&err, Error::Validation(_)), "{id:?}: {err:?}");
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
    for id in ["trg:1", "trg:40:1"] {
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
