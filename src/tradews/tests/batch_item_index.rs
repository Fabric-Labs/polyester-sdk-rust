//! A trading WebSocket batch refused before sending for one of its items
//! names that item before its message, `items[i]: `, as the Orders API's
//! batch calls name an item a refusal names no field of. The refusal is the
//! one the single command gives the same mistake, with the same kind and
//! code. A refusal of the batch itself (its correlation ID, its size, a batch
//! replace's pair) names no item. The first item refused is named.

use std::time::{Duration, UNIX_EPOCH};

use crate::errors::{Error, Result};
use crate::tradews::codec;
use crate::tradews::{
    BatchCancelOrders, BatchCreateOrders, BatchReplaceOrders, CancelItem, Deadline,
    MAX_BATCH_CANCEL, MAX_BATCH_CREATE, ModifyOrder, OrderRef, PostOnlyOrder, ReplaceItem, Side,
};
use crate::types::{Price, Quantity, QuantityDomain};

const PAIR: u32 = 7;
/// A pair the catalog does not list.
const UNLISTED: u32 = 8;

fn deadline() -> Deadline {
    Deadline::new(
        UNIX_EPOCH + Duration::from_millis(1_790_000_000_123),
        Duration::from_millis(500),
    )
    .unwrap()
}

fn price(ticks: i64) -> Price {
    Price::from_ticks(ticks, None).unwrap()
}

fn qty(scaled: i64, symbol_id: Option<u32>) -> Quantity {
    Quantity::from_scaled(scaled, None, QuantityDomain::OrderBase, None, symbol_id).unwrap()
}

fn order(client: &str) -> PostOnlyOrder {
    PostOnlyOrder {
        symbol_id: PAIR,
        side: Side::Buy,
        price: price(95_000_000_000_000),
        qty: qty(1_000_000, Some(PAIR)),
        client_order_id: client.into(),
        allow_borrow: false,
    }
}

/// How `batch`, refused for item `index`, differs from the refusal `single`
/// gives the same mistake with the item named before its message.
fn mismatch(single: Result<Vec<u8>>, batch: Result<Vec<u8>>, index: usize) -> Option<String> {
    let single = match single {
        Ok(_) => return Some("the single command was not refused".into()),
        Err(err) => err,
    };
    let batch = match batch {
        Ok(_) => return Some("the batch was sent".into()),
        Err(err) => err,
    };
    let named = |message: &str| format!("items[{index}]: {message}");
    match (&single, &batch) {
        (Error::Validation(want), Error::Validation(got)) if *got == named(want) => None,
        (
            Error::Api {
                code: want_code,
                message: want,
                violations: want_violations,
                ..
            },
            Error::Api {
                code,
                message,
                violations,
                answer: None,
                ..
            },
        ) if code == want_code
            && *message == named(want)
            && violations.is_empty()
            && want_violations.is_empty() =>
        {
            None
        }
        _ => Some(format!("single {single:?}; batch {batch:?}")),
    }
}

/// The batch's own refusal, which names no item: `got` is refused as `want`
/// is, with the same message.
fn unnamed(want: &str, got: Result<Vec<u8>>) -> Option<String> {
    match got {
        Err(Error::Validation(message)) if message == want => None,
        other => Some(format!(
            "{:?}; want Validation({want:?})",
            other.map(|_| "sent")
        )),
    }
}

fn report(failures: Vec<String>) {
    assert!(
        failures.is_empty(),
        "{} case(s) differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Each mistake of a batch create order the batch cannot put on the wire as
/// given, and so refuses before sending: the order it is on. An order's own
/// mistakes the server answers for that order alone are sent.
fn create_mistakes() -> Vec<(&'static str, PostOnlyOrder)> {
    vec![
        (
            "an unlisted pair",
            PostOnlyOrder {
                symbol_id: UNLISTED,
                qty: qty(1_000_000, Some(UNLISTED)),
                ..order("b")
            },
        ),
        (
            "a quote quantity",
            PostOnlyOrder {
                qty: Quantity::from_quote_scaled(1, 6, None, None).unwrap(),
                ..order("b")
            },
        ),
        (
            "a quantity for another pair",
            PostOnlyOrder {
                qty: qty(1_000_000, Some(UNLISTED)),
                ..order("b")
            },
        ),
    ]
}

#[test]
fn a_batch_create_names_the_refused_order() {
    let (pairs, d) = (&*super::pairs(), deadline());
    let mut failures = Vec::new();
    for (name, bad) in create_mistakes() {
        for index in [0, 1] {
            let mut orders = vec![order("a"), order("c")];
            orders[index] = bad.clone();
            let single = codec::encode_create(&bad, 2, &d, pairs);
            let batch = codec::encode_batch_create(&BatchCreateOrders::new(orders), &d, pairs);
            if let Some(why) = mismatch(single, batch, index) {
                failures.push(format!("item {index} {name}: {why}"));
            }
        }
    }
    // A symbol ID of 0 with a quantity that carries a scale: no pair's scale
    // checks it. The single create refuses the symbol ID instead.
    let scaled_without_pair = PostOnlyOrder {
        symbol_id: 0,
        qty: Quantity::from_decimal_str("1.5", 6, None, None).unwrap(),
        ..order("b")
    };
    let batch = codec::encode_batch_create(
        &BatchCreateOrders::new(vec![order("a"), scaled_without_pair]),
        &d,
        pairs,
    );
    let want = "items[1]: tradews quantity of an order without a pair must carry no scale: no pair's scale checks it";
    match batch {
        Err(Error::Validation(message)) if message == want => {}
        other => failures.push(format!(
            "symbol_id 0 with a scaled quantity: {:?}",
            other.map(|_| "sent")
        )),
    }
    report(failures);
}

/// Each mistake of a batch replace item: its order key, quantity and price.
fn replace_mistakes() -> Vec<(&'static str, ReplaceItem)> {
    let item = |order: OrderRef, qty: Option<Quantity>, price: Option<Price>| ReplaceItem {
        order,
        qty,
        price,
    };
    let new_price = || Some(price(95_100_000_000_000));
    vec![
        ("order ID 0", item(OrderRef::Id(0), None, new_price())),
        (
            "a client order ID outside the rule",
            item(OrderRef::Client("bad!".into()), None, new_price()),
        ),
        (
            "a blank client order ID",
            item(OrderRef::Client("  ".into()), None, new_price()),
        ),
        ("nothing to change", item(OrderRef::Id(11), None, None)),
        ("a price of 0", item(OrderRef::Id(11), None, Some(price(0)))),
        (
            "a quantity of 0",
            item(OrderRef::Id(11), Some(qty(0, Some(PAIR))), None),
        ),
        (
            "a quantity for another pair",
            item(OrderRef::Id(11), Some(qty(5, Some(UNLISTED))), None),
        ),
    ]
}

#[test]
fn a_batch_replace_names_the_refused_item() {
    let (pairs, d) = (&*super::pairs(), deadline());
    let good = || ReplaceItem {
        order: OrderRef::Id(10),
        qty: None,
        price: Some(price(95_050_000_000_000)),
    };
    let mut failures = Vec::new();
    for (name, bad) in replace_mistakes() {
        for index in [0, 1] {
            let mut items = vec![good(), good()];
            items[index] = bad.clone();
            let mut modify = ModifyOrder::new(PAIR, bad.order.clone());
            modify.qty = bad.qty.clone();
            modify.price = bad.price.clone();
            let single = codec::encode_modify(&modify, &d, pairs);
            let batch =
                codec::encode_batch_replace(&BatchReplaceOrders::new(PAIR, items), &d, pairs);
            if let Some(why) = mismatch(single, batch, index) {
                failures.push(format!("item {index} {name}: {why}"));
            }
        }
    }
    // The pair is the batch's own: its refusal names no item.
    let unlisted =
        codec::encode_batch_replace(&BatchReplaceOrders::new(UNLISTED, vec![good()]), &d, pairs);
    if let Some(why) = unnamed(
        "quantity scale for pair 8 is unavailable; await client.wait_for_catalogs() before placing orders",
        unlisted,
    ) {
        failures.push(format!("an unlisted pair: {why}"));
    }
    report(failures);
}

#[test]
fn a_batch_cancel_names_the_refused_item() {
    let d = deadline();
    let good = || CancelItem {
        symbol_id: PAIR,
        order: OrderRef::Id(10),
    };
    let mut failures = Vec::new();
    for (name, bad) in [
        (
            "symbol_id 0",
            CancelItem {
                symbol_id: 0,
                order: OrderRef::Id(11),
            },
        ),
        (
            "order ID 0",
            CancelItem {
                symbol_id: PAIR,
                order: OrderRef::Id(0),
            },
        ),
        (
            "a client order ID outside the rule",
            CancelItem {
                symbol_id: PAIR,
                order: OrderRef::Client("bad!".into()),
            },
        ),
        (
            "a blank client order ID",
            CancelItem {
                symbol_id: PAIR,
                order: OrderRef::Client(" ".into()),
            },
        ),
    ] {
        for index in [0, 1] {
            let mut items = vec![good(), good()];
            items[index] = bad.clone();
            let single = codec::encode_cancel(bad.symbol_id, &bad.order, 6, &d);
            let batch = codec::encode_batch_cancel(&BatchCancelOrders::new(items), &d);
            if let Some(why) = mismatch(single, batch, index) {
                failures.push(format!("item {index} {name}: {why}"));
            }
        }
    }
    report(failures);
}

/// Two refused items: the first is named.
#[test]
fn the_first_refused_item_is_named() {
    let (pairs, d) = (&*super::pairs(), deadline());
    let unlisted = PostOnlyOrder {
        symbol_id: UNLISTED,
        qty: qty(1_000_000, Some(UNLISTED)),
        ..order("b")
    };
    let other_pair = PostOnlyOrder {
        qty: qty(1_000_000, Some(UNLISTED)),
        ..order("c")
    };
    let batch = codec::encode_batch_create(
        &BatchCreateOrders::new(vec![order("a"), unlisted.clone(), other_pair]),
        &d,
        pairs,
    );
    let single = codec::encode_create(&unlisted, 2, &d, pairs);
    report(mismatch(single, batch, 1).into_iter().collect());
}

/// The batch's own refusals name no item.
#[test]
fn a_refusal_of_the_batch_itself_names_no_item() {
    let (pairs, d) = (&*super::pairs(), deadline());
    let mut failures = Vec::new();
    let mut zero = BatchCreateOrders::new(vec![order("a")]);
    zero.correlation_id = 0;
    let create_size = format!("tradews batch create carries 1 to {MAX_BATCH_CREATE} orders");
    let cancel_size = format!("tradews batch cancel carries 1 to {MAX_BATCH_CANCEL} items");
    for (name, want, got) in [
        (
            "an empty batch create",
            create_size.as_str(),
            codec::encode_batch_create(&BatchCreateOrders::new(vec![]), &d, pairs),
        ),
        (
            "a correlation ID of 0",
            "tradews correlation_id must be nonzero",
            codec::encode_batch_create(&zero, &d, pairs),
        ),
        (
            "an empty batch cancel",
            cancel_size.as_str(),
            codec::encode_batch_cancel(&BatchCancelOrders::new(vec![]), &d),
        ),
        (
            "a batch replace for symbol_id 0",
            "tradews symbol_id must be positive",
            codec::encode_batch_replace(
                &BatchReplaceOrders::new(
                    0,
                    vec![ReplaceItem {
                        order: OrderRef::Id(10),
                        qty: None,
                        price: Some(price(1)),
                    }],
                ),
                &d,
                pairs,
            ),
        ),
    ] {
        if let Some(why) = unnamed(want, got) {
            failures.push(format!("{name}: {why}"));
        }
    }
    report(failures);
}
