//! Frames both ways.
//!
//! - `server.frames` is derived from the server's own SBE encoder output, with
//!   every ID and time rewritten: each frame decodes to the values it holds.
//! - `client.frames` is what this encoder writes for a fixed set of commands,
//!   byte for byte; re-record it with `TRADEWS_RECORD_CLIENT_FRAMES=1`.

use std::fmt::Write as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::errors::Error;
use crate::tradews::codec::{self, Answer, HEADER, Msg};
use crate::tradews::sbe::{
    self, WriteBuf, batch_create_ack_codec, batch_item_status, batch_replace_ack_codec,
    batch_replace_item_reject_codec, cancel_all_after_codec, cancel_all_listing_status,
    cancel_all_orders_codec, command_ack_codec, command_reject_codec, command_type,
    execution_event_codec, fee_asset, market_resync_codec, market_resync_reason, oco_ack_codec,
    order_event_codec, order_status, reject_code, replace_action, side, working_reason,
};
use crate::tradews::{
    BatchCancelOrders, BatchCreateOrders, BatchReplaceOrders, BatchStatus, CancelAllAfterOptions,
    CancelAllListing, CancelAllOrders, CancelItem, CancelReason, CancelledOrder, Deadline,
    FeeAsset, Liquidity, ModifyBehavior, ModifyOrder, OcoAck, OcoCommand, OrderRef, OrderStatus,
    PostOnlyOrder, RejectCode, ReplaceAction, ReplaceItem, ResyncReason, Side, TradeError,
    WorkingReason,
};
use crate::types::{Price, Quantity, QuantityDomain};

pub(super) const ORDER: u64 = 5_764_607_523_034_234_881;
const OTHER: u64 = 9_223_372_036_854_775_837;
const ACK_NS: u64 = 1_801_234_567_890_123_456;
const GATEWAY_NS: u64 = 1_801_234_567_000_000_000;
const CLIENT: &str = "c0ffee00-1234-4abc-8def-0123456789ab";
const PAIR: u32 = 7;

fn unhex(s: &str) -> Vec<u8> {
    hex::decode(s).expect("hex frame")
}

/// The frames of one section of a fixture: one hex frame per line, `#`
/// comments, and `## name` lines that start a section.
pub(super) fn frames(text: &str, section: &str) -> Vec<Vec<u8>> {
    let mut current = "";
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("## ") {
            current = name.trim();
            continue;
        }
        let data = line.split('#').next().unwrap_or("").trim();
        if !data.is_empty() && current == section {
            out.push(unhex(data));
        }
    }
    out
}

fn server() -> Vec<Vec<u8>> {
    frames(include_str!("server.frames"), "server")
}

fn decoded(i: usize) -> Msg {
    codec::decode(&server()[i]).expect("decodes")
}

fn at(ns: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_nanos(ns)
}

fn qty(scaled: i64) -> Quantity {
    Quantity::from_scaled(scaled, None, QuantityDomain::OrderBase, None, Some(PAIR)).unwrap()
}

fn price(ticks: i64) -> Price {
    Price::from_ticks(ticks, None).unwrap()
}

fn answer(msg: Msg) -> (u64, Answer) {
    match msg {
        Msg::Answer { seq, answer } => (seq, answer),
        other => panic!("not an answer: {other:?}"),
    }
}

#[test]
fn acks_rejects_pongs_and_subscription_acks_decode() {
    let (seq, a) = answer(decoded(0));
    assert_eq!(seq, 1);
    let Answer::Order { command_type, ack } = a else {
        panic!("not an order ack: {a:?}")
    };
    assert_eq!(
        command_type,
        u8::from(command_type::CommandType::CREATE_ORDER)
    );
    assert_eq!(
        (
            ack.correlation_id,
            ack.order_id,
            ack.symbol_id,
            ack.acked_at
        ),
        (9001, Some(ORDER), Some(PAIR), at(ACK_NS))
    );

    let (seq, a) = answer(decoded(1));
    let Answer::Reject(r) = a else {
        panic!("not a reject")
    };
    assert_eq!((seq, r.correlation_id, r.ts_ns), (2, 9002, ACK_NS));
    assert_eq!(r.code, RejectCode::POST_ONLY_CROSS);
    assert_eq!(r.code.to_string(), "POST_ONLY_CROSS");
    assert_eq!((r.retry_after, r.existing_order_id), (None, None));
    assert_eq!(r.detail, "would cross");

    assert_eq!(decoded(2), Msg::Pong { seq: 3 });
    assert_eq!(
        decoded(3),
        Msg::SubscriptionAck {
            seq: 4,
            channels: 0b111
        }
    );
}

/// A version 53 CommandAck, as the server's encoder writes it.
#[allow(clippy::too_many_arguments)]
fn order_ack_frame(
    kind: command_type::CommandType,
    order_id: u64,
    action: Option<replace_action::ReplaceAction>,
    old_order_id: u64,
    take_profit: u64,
    stop_loss: u64,
    trailing_stop: u64,
) -> Vec<u8> {
    let mut buf = vec![0u8; HEADER + command_ack_codec::SBE_BLOCK_LENGTH as usize + 4];
    let mut e = command_ack_codec::CommandAckEncoder::default()
        .wrap(WriteBuf::new(&mut buf), HEADER)
        .header(0)
        .parent()
        .unwrap();
    e.seq(1);
    e.correlation_id(9001);
    e.command_type(kind);
    e.order_id(order_id);
    e.symbol_id(PAIR);
    e.ts_ns(ACK_NS);
    if let Some(action) = action {
        e.modify_action(action);
    }
    e.old_order_id(old_order_id);
    e.take_profit_trigger_id(take_profit);
    e.stop_loss_trigger_id(stop_loss);
    e.trailing_stop_trigger_id(trailing_stop);
    e.cancelled_orders_encoder(0, Default::default());
    buf
}

fn order_ack(frame: &[u8]) -> crate::tradews::OrderAck {
    match answer(codec::decode(frame).expect("decodes")) {
        (_, Answer::Order { ack, .. }) => ack,
        (_, other) => panic!("not an order ack: {other:?}"),
    }
}

/// Version 53's CommandAck says what a modify did and which order it
/// targeted, and names the order's attached triggers after a create or a
/// modify. Zero, the null, reads as none.
#[test]
fn order_acks_name_the_modify_action_the_old_order_and_the_attached_triggers() {
    use command_type::CommandType as Kind;
    use replace_action::ReplaceAction as Wire;
    let ack = |a: &crate::tradews::OrderAck| {
        (
            a.order_id,
            a.modify_action,
            a.old_order_id,
            a.take_profit_trigger_id,
            a.stop_loss_trigger_id,
            a.trailing_stop_trigger_id,
        )
    };
    // An amend keeps the order: order_id repeats old_order_id.
    let amended = order_ack(&order_ack_frame(
        Kind::MODIFY_ORDER,
        ORDER,
        Some(Wire::AMENDED),
        ORDER,
        11,
        0,
        13,
    ));
    assert_eq!(
        ack(&amended),
        (
            Some(ORDER),
            Some(ReplaceAction::Amended),
            Some(ORDER),
            Some(11),
            None,
            Some(13)
        )
    );
    assert_eq!(
        (amended.correlation_id, amended.symbol_id, amended.acked_at),
        (9001, Some(PAIR), at(ACK_NS))
    );
    // A replace ends old_order_id: order_id names its successor.
    let replaced = order_ack(&order_ack_frame(
        Kind::MODIFY_ORDER,
        OTHER,
        Some(Wire::REPLACED),
        ORDER,
        21,
        22,
        0,
    ));
    assert_eq!(
        ack(&replaced),
        (
            Some(OTHER),
            Some(ReplaceAction::Replaced),
            Some(ORDER),
            Some(21),
            Some(22),
            None
        )
    );
    // A create names no action and no old order, and its attached triggers.
    let created = order_ack(&order_ack_frame(
        Kind::CREATE_ORDER,
        ORDER,
        None,
        0,
        31,
        32,
        33,
    ));
    assert_eq!(
        ack(&created),
        (Some(ORDER), None, None, Some(31), Some(32), Some(33))
    );
    // Without triggers, and for a cancel, every new field is none.
    let plain = order_ack(&order_ack_frame(
        Kind::CREATE_ORDER,
        ORDER,
        None,
        0,
        0,
        0,
        0,
    ));
    assert_eq!(ack(&plain), (Some(ORDER), None, None, None, None, None));
    let cancel = order_ack(&order_ack_frame(
        Kind::CANCEL_ORDER,
        ORDER,
        None,
        0,
        0,
        0,
        0,
    ));
    assert_eq!(ack(&cancel), (Some(ORDER), None, None, None, None, None));
    // The recorded CREATE_ORDER ack carries the nulls.
    let (_, recorded) = answer(decoded(0));
    let Answer::Order { ack: recorded, .. } = recorded else {
        panic!("not an order ack")
    };
    assert_eq!(ack(&recorded), (Some(ORDER), None, None, None, None, None));
    // An action this client does not name keeps its number.
    let mut frame = order_ack_frame(Kind::MODIFY_ORDER, ORDER, None, ORDER, 0, 0, 0);
    frame[HEADER + codec::ACK_MODIFY_ACTION] = 9;
    assert_eq!(
        order_ack(&frame).modify_action,
        Some(ReplaceAction::Unknown(9))
    );
    // A version 52 server's shorter block under this version's header is
    // refused, never read as nulls.
    let mut short_block = v52_command_ack();
    short_block[6..8].copy_from_slice(&codec::SCHEMA_VERSION.to_le_bytes());
    assert!(frame_error(codec::decode(&short_block)));
}

/// Semantic version 5.4.0 adds the AUCTION liquidity role: an auction fill,
/// neither maker nor taker, unsettled and settled alike.
#[test]
fn an_auction_fill_reads_as_auction() {
    let Msg::Execution(e) = decoded(4) else {
        panic!("not an execution")
    };
    assert_eq!(e.liquidity, Liquidity::Maker);
    for (role, liquidity) in [
        (2u8, Liquidity::Taker),
        (3, Liquidity::Auction),
        (9, Liquidity::Unknown(9)),
    ] {
        let mut frame = server()[4].clone();
        frame[8 + 29] = role;
        let Ok(Msg::Execution(e)) = codec::decode(&frame) else {
            panic!("not an execution")
        };
        assert_eq!(e.liquidity, liquidity, "role {role}");
    }
}

#[test]
fn executions_and_order_events_decode_with_their_reasons() {
    let Msg::Execution(e) = decoded(4) else {
        panic!("not an execution")
    };
    assert_eq!(
        (e.symbol_id, e.match_id, e.match_seq, e.order_id),
        (PAIR, 31337, 1, ORDER)
    );
    assert_eq!(
        (e.side, e.liquidity, e.fee_asset, e.settled),
        (Some(Side::Sell), Liquidity::Maker, FeeAsset::Quote, false)
    );
    // Unsettled: its fees are null.
    assert_eq!(
        (e.fee, e.integrator_fee, e.fee_is_rebate),
        (None, None, None)
    );
    assert_eq!(
        (e.qty, e.price, e.remaining_qty),
        (qty(400_000), price(95_123_450_000_000), Some(qty(600_000)))
    );
    assert_eq!((e.match_time, e.gateway_time), (at(ACK_NS), at(GATEWAY_NS)));

    let Msg::Order(o) = decoded(5) else {
        panic!("not an order event")
    };
    assert_eq!(
        (o.symbol_id, o.order_id, o.version, o.status),
        (PAIR, ORDER, 3, OrderStatus::Canceled)
    );
    assert_eq!((o.remaining_qty, o.cumulative_qty), (qty(0), qty(400_000)));
    assert_eq!((o.event_time, o.gateway_time), (at(ACK_NS), at(GATEWAY_NS)));
    assert_eq!(
        (o.cancel_reason, o.reject_reason),
        (Some(CancelReason::CancelAllAfter), None)
    );
    assert_eq!((o.stp_reduced_qty, o.working_reason), (Some(qty(0)), None));
    assert!(o.status.is_terminal());

    let Msg::Order(o) = decoded(6) else {
        panic!("not an order event")
    };
    assert_eq!(
        (o.version, o.status, o.cancel_reason),
        (2, OrderStatus::Rejected, None)
    );
    assert_eq!(o.reject_reason, Some(RejectCode::POST_ONLY_CROSS));
    assert_eq!((o.stp_reduced_qty, o.working_reason), (Some(qty(0)), None));
}

/// An `OrderEvent` of version 4 of `ORDER` as the generated encoder writes
/// it, 1,000,000 ordered: `stp_reduced` is its `stpReducedQtyScaled`
/// (`None` writes the null); `cancel` and `working` are its `cancelReason`
/// and `workingReason`, written raw so a number this client does not name
/// can be sent. No reject reason.
fn order_event(
    status: order_status::OrderStatus,
    cancel: u8,
    remaining: i64,
    stp_reduced: Option<i64>,
    working: u8,
) -> Vec<u8> {
    let mut buf = vec![0u8; HEADER + order_event_codec::SBE_BLOCK_LENGTH as usize];
    let mut e = order_event_codec::OrderEventEncoder::default()
        .wrap(WriteBuf::new(&mut buf), HEADER)
        .header(0)
        .parent()
        .unwrap();
    e.symbol_id(PAIR);
    e.order_id(ORDER);
    e.version(4);
    e.status(status);
    e.remaining_qty_scaled(remaining);
    e.cumulative_qty_scaled(0);
    e.event_ts_ns(ACK_NS);
    e.gateway_ts_ns(GATEWAY_NS);
    e.stp_reduced_qty_scaled(stp_reduced.unwrap_or(i64::MIN));
    e.working_reason(working_reason::WorkingReason::NONE);
    buf[HEADER + codec::ORDER_CANCEL_REASON] = cancel;
    buf[HEADER + codec::ORDER_WORKING_REASON] = working;
    buf
}

#[test]
fn stp_decrement_reductions_decode_with_the_reduced_quantity() {
    use order_status::OrderStatus as Wire;
    let order = |frame: Vec<u8>| match codec::decode(&frame).unwrap() {
        Msg::Order(o) => o,
        other => panic!("not an order event: {other:?}"),
    };
    // A DECREMENT reduction that left the order working: 250,000 removed,
    // nothing executed, told apart from an amend by its working reason.
    let o = order(order_event(Wire::WORKING, 0, 750_000, Some(250_000), 19));
    assert_eq!(
        (o.order_id, o.version, o.status),
        (ORDER, 4, OrderStatus::Working)
    );
    assert_eq!(
        (o.remaining_qty, o.cumulative_qty, o.stp_reduced_qty),
        (qty(750_000), qty(0), Some(qty(250_000)))
    );
    assert_eq!(
        (o.working_reason, o.cancel_reason, o.reject_reason),
        (Some(WorkingReason::StpDecrement), None, None)
    );
    // The reduction that ends the order is a CANCELED event whose working
    // reason is NONE; its total includes that final reduction.
    let o = order(order_event(Wire::CANCELED, 19, 0, Some(1_000_000), 0));
    assert_eq!(
        (o.status, o.cancel_reason, o.working_reason),
        (
            OrderStatus::Canceled,
            Some(CancelReason::StpDecrement),
            None
        )
    );
    assert_eq!(o.stp_reduced_qty, Some(qty(1_000_000)));
    // An amend of the account's own: zero reduced, no working reason.
    let o = order(order_event(Wire::WORKING, 0, 900_000, Some(0), 0));
    assert_eq!((o.stp_reduced_qty, o.working_reason), (Some(qty(0)), None));
    // The null: the total is unavailable, which is not zero.
    let o = order(order_event(Wire::WORKING, 0, 900_000, None, 0));
    assert_eq!(o.stp_reduced_qty, None);
    // A working reason this client does not name keeps its number.
    let o = order(order_event(Wire::WORKING, 0, 900_000, Some(0), 42));
    assert_eq!(o.working_reason, Some(WorkingReason::Unknown(42)));
    assert_eq!(WorkingReason::Unknown(42).name(), "UNKNOWN(42)");
    // A negative total is refused, as a negative remaining quantity is.
    let negative = order_event(Wire::WORKING, 0, 900_000, Some(-1), 0);
    assert!(frame_error(codec::decode(&negative)));
    // What the handwritten layer reads is what the generated decoder reads.
    let frame = order_event(Wire::WORKING, 0, 750_000, Some(250_000), 19);
    let d = order_event_codec::OrderEventDecoder::default().header(
        sbe::message_header_codec::MessageHeaderDecoder::default()
            .wrap(sbe::ReadBuf::new(&frame), 0),
        0,
    );
    assert_eq!(
        (d.stp_reduced_qty_scaled(), d.working_reason()),
        (Some(250_000), working_reason::WorkingReason::STP_DECREMENT)
    );
    // This version's header over version 50's shorter block is refused.
    let mut short_block = frame.clone();
    short_block[..2].copy_from_slice(&77u16.to_le_bytes());
    short_block.truncate(HEADER + 77);
    assert!(frame_error(codec::decode(&short_block)));
}

#[test]
fn version_52_frames_are_refused_with_the_version_error() {
    let v52 = |mut frame: Vec<u8>| {
        frame[6..8].copy_from_slice(&52u16.to_le_bytes());
        frame
    };
    // Every server frame under a version 52 header: the version is checked
    // before the layout, so a version 52 server's shorter CommandAck is
    // refused for its version too.
    let mut frames = server();
    frames.push(unknown(33));
    frames.push(v52_command_ack());
    for frame in frames {
        let got = codec::decode(&v52(frame));
        assert!(
            matches!(
                got,
                Err(Error::TradeSession(TradeError::Schema {
                    schema_id: 7,
                    version: 52
                }))
            ),
            "{got:?}"
        );
    }
    assert_eq!(codec::SCHEMA_VERSION, 54);
}

/// The first recorded CommandAck as a version 52 server sent it: its fixed
/// block ends before version 53's five fields.
fn v52_command_ack() -> Vec<u8> {
    let mut frame = server()[0].clone();
    frame.drain(HEADER + 71..HEADER + 104);
    frame[..2].copy_from_slice(&71u16.to_le_bytes());
    frame
}

#[test]
fn batch_acks_keep_each_items_outcome_in_order() {
    let (seq, a) = answer(decoded(7));
    let Answer::BatchCreate(ack) = a else {
        panic!("not a batch create ack")
    };
    assert_eq!(
        (seq, ack.correlation_id, ack.acked_at),
        (5, 9005, at(ACK_NS))
    );
    assert_eq!(ack.retry_after, None);
    assert_eq!(
        ack.items
            .iter()
            .map(|i| (i.accepted, i.order_id, i.code.map(|c| c.to_string())))
            .collect::<Vec<_>>(),
        [
            (true, Some(880_001), None),
            (false, None, Some("INSUFFICIENT_FUNDS".to_owned()))
        ]
    );
    assert!(!ack.items[1].outcome_unknown());

    let (_, a) = answer(decoded(8));
    let Answer::BatchReplace(ack) = a else {
        panic!("not a batch replace ack")
    };
    assert_eq!(
        (ack.correlation_id, ack.batch_request_id, ack.status),
        (9006, 0x5eed, BatchStatus::PartiallyAdmitted)
    );
    assert_eq!(
        ack.items
            .iter()
            .map(|i| (
                i.accepted,
                i.order_id,
                i.replacement_order_id,
                i.action,
                i.code.map(|c| c.to_string())
            ))
            .collect::<Vec<_>>(),
        [
            (
                true,
                Some(880_011),
                Some(880_012),
                Some(ReplaceAction::Replaced),
                None
            ),
            (
                true,
                Some(880_013),
                None,
                Some(ReplaceAction::Amended),
                None
            ),
            (
                false,
                Some(880_014),
                None,
                None,
                Some("ORDER_UNKNOWN".to_owned())
            )
        ]
    );

    let (_, a) = answer(decoded(9));
    let Answer::BatchCancel(ack) = a else {
        panic!("not a batch cancel ack")
    };
    assert_eq!(ack.correlation_id, 9007);
    assert_eq!(
        ack.items
            .iter()
            .map(|i| (i.accepted, i.order_id, i.code))
            .collect::<Vec<_>>(),
        [
            (true, Some(880_021), None),
            (false, Some(880_022), Some(RejectCode::UNAVAILABLE))
        ]
    );
}

#[test]
fn resyncs_timer_acks_and_cancel_all_listings_decode() {
    let Msg::MarketResync(r) = decoded(10) else {
        panic!("not a resync")
    };
    assert_eq!(
        (r.symbol_id, r.reason, r.gateway_time),
        (PAIR, ResyncReason::Discontinuity, at(GATEWAY_NS))
    );

    let (seq, a) = answer(decoded(11));
    let Answer::Timer(t) = a else {
        panic!("not a timer ack")
    };
    assert_eq!((seq, t.correlation_id, t.armed), (8, 9008, true));
    assert_eq!(t.timeout, Duration::from_secs(10));
    assert_eq!(t.expires_at, Some(at(ACK_NS + 10_000_000_000)));
    assert_eq!(t.acked_at, at(ACK_NS));

    let (seq, a) = answer(decoded(12));
    let Answer::CancelAll(c) = a else {
        panic!("not a cancel-all ack")
    };
    assert_eq!((seq, c.correlation_id), (9, 9009));
    assert_eq!(
        (
            c.matched_orders,
            c.matched_triggers,
            c.submitted_cancels,
            c.failed_cancels,
            c.truncated
        ),
        (2, 3, 2, 0, false)
    );
    assert_eq!(c.listing, CancelAllListing::Unspecified);
    assert_eq!(
        c.cancelled,
        [
            CancelledOrder {
                order_id: ORDER,
                client_order_id: Some(CLIENT.into())
            },
            CancelledOrder {
                order_id: OTHER,
                client_order_id: None
            }
        ]
    );
}

fn frame_error(result: crate::errors::Result<Msg>) -> bool {
    matches!(result, Err(Error::TradeSession(TradeError::Frame { .. })))
}

#[test]
fn every_short_long_or_foreign_frame_is_refused_before_a_read() {
    for frame in server() {
        for len in 0..frame.len() {
            let got = codec::decode(&frame[..len]);
            assert!(
                frame_error(got.clone()),
                "{len} of {}: {got:?}",
                frame.len()
            );
        }
        let mut longer = frame.clone();
        longer.push(0);
        assert!(frame_error(codec::decode(&longer)), "a trailing byte");
    }
    let mut other_version = server()[0].clone();
    other_version[6] += 1;
    assert!(matches!(
        codec::decode(&other_version),
        Err(Error::TradeSession(TradeError::Schema {
            schema_id: 7,
            version
        })) if version == codec::SCHEMA_VERSION + 1
    ));
    let mut other_schema = server()[0].clone();
    other_schema[4] = 20;
    assert!(matches!(
        codec::decode(&other_schema),
        Err(Error::TradeSession(TradeError::Schema {
            schema_id: 20,
            ..
        }))
    ));
    // A template this client does not know is skipped, not refused:
    // `unknown_templates_are_skipped_whole`.
    // A batch result count past the frame's end.
    let mut overlong = server()[7].clone();
    overlong[HEADER + batch_create_ack_codec::SBE_BLOCK_LENGTH as usize + 2] = 9;
    assert!(frame_error(codec::decode(&overlong)));
    // A block shorter than this version's.
    let mut short_block = server()[2].clone();
    short_block[0] -= 1;
    assert!(frame_error(codec::decode(&short_block)));
}

/// A message of a template this client does not know, of this schema and
/// version: a 12-byte block, then a group of two 3-byte entries and a 5-byte
/// data field, whose layout only that template's schema would tell.
pub(super) fn unknown(template_id: u16) -> Vec<u8> {
    let mut f = Vec::new();
    for v in [12, template_id, codec::SCHEMA_ID, codec::SCHEMA_VERSION] {
        f.extend(u16::to_le_bytes(v));
    }
    f.extend([0xab; 12]);
    f.extend(3u16.to_le_bytes());
    f.extend(2u16.to_le_bytes());
    f.extend([1u8; 6]);
    f.extend(5u32.to_le_bytes());
    f.extend(b"hello");
    f
}

#[test]
fn unknown_templates_are_skipped_whole() {
    // A template this client does not read, such as 33 (OrderListAck), and
    // any other.
    for template_id in [33, 99, u16::MAX] {
        assert_eq!(
            codec::decode(&unknown(template_id)).unwrap(),
            Msg::Unknown { template_id }
        );
    }
    // A header alone, declaring an empty block.
    let mut bare = unknown(33)[..HEADER].to_vec();
    bare[..2].copy_from_slice(&0u16.to_le_bytes());
    assert_eq!(
        codec::decode(&bare).unwrap(),
        Msg::Unknown { template_id: 33 }
    );
    // Each WebSocket message is one SBE message: the known frames around an
    // unknown one decode as they do alone.
    let stream = [server()[0].clone(), unknown(33), server()[1].clone()];
    let got: Vec<Msg> = stream.iter().map(|f| codec::decode(f).unwrap()).collect();
    assert_eq!(
        got,
        [decoded(0), Msg::Unknown { template_id: 33 }, decoded(1)]
    );
    // Shorter than its header and the block the header declares: refused.
    let frame = unknown(33);
    for len in 0..HEADER + 12 {
        let got = codec::decode(&frame[..len]);
        assert!(frame_error(got.clone()), "{len}: {got:?}");
    }
    // Another schema or version is refused whatever the template.
    let mut newer = unknown(33);
    newer[6..8].copy_from_slice(&(codec::SCHEMA_VERSION + 1).to_le_bytes());
    assert!(matches!(
        codec::decode(&newer),
        Err(Error::TradeSession(TradeError::Schema { .. }))
    ));
    let mut other = unknown(33);
    other[4..6].copy_from_slice(&20u16.to_le_bytes());
    assert!(matches!(
        codec::decode(&other),
        Err(Error::TradeSession(TradeError::Schema {
            schema_id: 20,
            ..
        }))
    ));
}

/// A `BatchReplaceItemReject` as the generated encoder writes it, its code
/// written raw so a number this client does not name can be sent; `None`
/// writes the field's null.
pub(super) fn item_reject(version: Option<u32>, replacement: Option<u64>, code: u16) -> Vec<u8> {
    let mut buf = vec![0u8; HEADER + batch_replace_item_reject_codec::SBE_BLOCK_LENGTH as usize];
    let mut e = batch_replace_item_reject_codec::BatchReplaceItemRejectEncoder::default()
        .wrap(WriteBuf::new(&mut buf), HEADER)
        .header(0)
        .parent()
        .unwrap();
    e.symbol_id(PAIR);
    e.order_id(ORDER);
    e.version(version.unwrap_or(u32::MAX));
    e.batch_request_id(OTHER);
    e.replacement_order_id(replacement.unwrap_or(u64::MAX));
    e.event_ts_ns(ACK_NS);
    e.gateway_ts_ns(GATEWAY_NS);
    buf[HEADER + codec::ITEM_REJECT_CODE..][..2].copy_from_slice(&code.to_le_bytes());
    buf
}

#[test]
fn batch_replace_item_rejects_decode_with_their_nulls_and_codes() {
    use crate::tradews::BatchReplaceItemReject;
    let reject = |version, replacement_order_id, code| {
        Msg::BatchReplaceItemReject(BatchReplaceItemReject {
            symbol_id: PAIR,
            order_id: ORDER,
            version,
            batch_request_id: OTHER,
            replacement_order_id,
            code,
            event_time: at(ACK_NS),
            gateway_time: at(GATEWAY_NS),
        })
    };
    // A replacement refused when it applied, at the order's version 3.
    assert_eq!(
        codec::decode(&item_reject(Some(3), Some(ORDER + 1), 319)).unwrap(),
        reject(Some(3), Some(ORDER + 1), RejectCode::MODIFY_APPLY_EXPIRED)
    );
    assert_eq!(
        RejectCode::MODIFY_APPLY_EXPIRED.name().as_deref(),
        Some("MODIFY_APPLY_EXPIRED")
    );
    // An amend of an order that had already ended: both nulls are `None`.
    assert_eq!(
        codec::decode(&item_reject(None, None, 58)).unwrap(),
        reject(None, None, RejectCode::POST_ONLY_CROSS)
    );
    // Zero is a version and an ID like any other, not a null.
    assert_eq!(
        codec::decode(&item_reject(Some(0), Some(0), 58)).unwrap(),
        reject(Some(0), Some(0), RejectCode::POST_ONLY_CROSS)
    );
    // A code this client does not name keeps its number.
    let Msg::BatchReplaceItemReject(unnamed) =
        codec::decode(&item_reject(None, None, 4242)).unwrap()
    else {
        panic!("not an item reject");
    };
    assert_eq!(unnamed.code.raw(), 4242);
    assert_eq!(unnamed.code.to_string(), "UNKNOWN(4242)");
    // A frame shorter or longer than its block is refused, a block shorter
    // than this version's too.
    let frame = item_reject(Some(3), None, 319);
    for len in 0..frame.len() {
        assert!(frame_error(codec::decode(&frame[..len])), "{len}");
    }
    let mut long = frame.clone();
    long.push(0);
    assert!(frame_error(codec::decode(&long)));
    let mut short_block = frame.clone();
    short_block[0] -= 1;
    short_block.pop();
    assert!(frame_error(codec::decode(&short_block)));
}

/// An `OcoAck` as the generated encoder writes it; a create names both legs.
pub(super) fn oco_ack(
    seq: u64,
    correlation_id: u64,
    command: command_type::CommandType,
    client_list_id: &[u8],
) -> Vec<u8> {
    let mut buf =
        vec![0u8; HEADER + oco_ack_codec::SBE_BLOCK_LENGTH as usize + 4 + client_list_id.len()];
    let mut e = oco_ack_codec::OcoAckEncoder::default()
        .wrap(WriteBuf::new(&mut buf), HEADER)
        .header(0)
        .parent()
        .unwrap();
    e.seq(seq);
    e.correlation_id(correlation_id);
    e.command_type(command);
    e.order_list_id(ORDER);
    if command == command_type::CommandType::CREATE_OCO {
        e.take_profit_trigger_id(OTHER);
        e.stop_loss_trigger_id(OTHER + 1);
    }
    e.ts_ns(ACK_NS);
    e.client_list_id(client_list_id);
    buf
}

#[test]
fn oco_acks_decode_for_a_create_and_a_cancel() {
    use command_type::CommandType as T;
    assert_eq!(
        codec::decode(&oco_ack(3, 9003, T::CREATE_OCO, b"oco-1")).unwrap(),
        Msg::OcoAck {
            seq: 3,
            ack: OcoAck {
                correlation_id: 9003,
                command: OcoCommand::Create,
                order_list_id: ORDER,
                take_profit_trigger_id: Some(OTHER),
                stop_loss_trigger_id: Some(OTHER + 1),
                client_list_id: Some("oco-1".into()),
                acked_at: at(ACK_NS),
            },
        }
    );
    assert_eq!(
        codec::decode(&oco_ack(4, 9004, T::CANCEL_OCO, b"")).unwrap(),
        Msg::OcoAck {
            seq: 4,
            ack: OcoAck {
                correlation_id: 9004,
                command: OcoCommand::Cancel,
                order_list_id: ORDER,
                take_profit_trigger_id: None,
                stop_loss_trigger_id: None,
                client_list_id: None,
                acked_at: at(ACK_NS),
            },
        }
    );
    // A command type this client does not name keeps its number.
    let mut other = oco_ack(5, 9005, T::CANCEL_OCO, b"");
    other[HEADER + codec::OCO_ACK_COMMAND] = 40;
    assert!(matches!(
        codec::decode(&other).unwrap(),
        Msg::OcoAck { ack, .. } if ack.command == OcoCommand::Unknown(40)
    ));
    // Every short frame, a trailing byte and an ID that is not UTF-8 are
    // refused.
    let frame = oco_ack(3, 9003, T::CREATE_OCO, b"oco-1");
    for len in 0..frame.len() {
        let got = codec::decode(&frame[..len]);
        assert!(frame_error(got.clone()), "{len}: {got:?}");
    }
    let mut longer = frame.clone();
    longer.push(0);
    assert!(frame_error(codec::decode(&longer)));
    assert!(frame_error(codec::decode(&oco_ack(
        3,
        9003,
        T::CREATE_OCO,
        &[0xff, 0xfe]
    ))));
}

/// A deadline in the past, so the fixture does not depend on today's date.
fn deadline(window_ms: u64) -> Deadline {
    Deadline::new(
        UNIX_EPOCH + Duration::from_millis(1_790_000_000_123),
        Duration::from_millis(window_ms),
    )
    .unwrap()
}

fn order(side: Side, ticks: i64, client: &str) -> PostOnlyOrder {
    PostOnlyOrder {
        symbol_id: PAIR,
        side,
        price: price(ticks),
        qty: qty(1_000_000),
        client_order_id: client.into(),
        allow_borrow: false,
    }
}

/// The commands of `client.frames`, in order, with `seq` and correlation ID
/// 1 to 10 (0 for the subscription and the ping, which carry none).
fn client_frames() -> Vec<(&'static str, Vec<u8>)> {
    let mut modify = ModifyOrder::new(PAIR, OrderRef::Client(CLIENT.into()));
    modify.correlation_id = 4;
    modify.price = Some(price(95_100_000_000_000));
    let mut cancel_all = CancelAllOrders::new(vec![]);
    cancel_all.correlation_id = 8;
    let mut batch_create = BatchCreateOrders::new(vec![
        order(Side::Buy, 95_000_000_000_000, "q-b1"),
        order(Side::Sell, 95_200_000_000_000, "q-a1"),
    ]);
    batch_create.correlation_id = 3;
    let mut batch_replace = BatchReplaceOrders::new(
        PAIR,
        vec![
            ReplaceItem {
                order: OrderRef::Id(ORDER),
                qty: Some(qty(2_000_000)),
                price: Some(price(95_050_000_000_000)),
            },
            ReplaceItem {
                order: OrderRef::Client("q-a1".into()),
                qty: Some(qty(500_000)),
                price: None,
            },
        ],
    );
    batch_replace.correlation_id = 5;
    let mut batch_cancel = BatchCancelOrders::new(vec![
        CancelItem {
            symbol_id: PAIR,
            order: OrderRef::Id(ORDER),
        },
        CancelItem {
            symbol_id: PAIR,
            order: OrderRef::Client("q-b1".into()),
        },
    ]);
    batch_cancel.correlation_id = 7;
    let frames = vec![
        (
            "Subscribe executions|orders|marketResync",
            codec::encode_subscribe(0),
        ),
        (
            "CreateOrder pair 7 BUY 1000000 @ 95123450000000 post-only, 500 ms window",
            codec::encode_create(
                &order(Side::Buy, 95_123_450_000_000, CLIENT),
                2,
                &deadline(500),
                &*super::pairs(),
            )
            .unwrap(),
        ),
        (
            "BatchCreateOrders: BUY @ 95000000000000, SELL @ 95200000000000, 500 ms window",
            codec::encode_batch_create(&batch_create, &deadline(500), &*super::pairs()).unwrap(),
        ),
        (
            "ModifyOrder by client ID: price 95100000000000, AMEND_OR_REPLACE, 500 ms window",
            codec::encode_modify(&modify, &deadline(500), &*super::pairs()).unwrap(),
        ),
        (
            "BatchReplaceOrders pair 7: by order ID 2000000 @ 95050000000000, by client ID qty 500000",
            codec::encode_batch_replace(&batch_replace, &deadline(500), &*super::pairs()).unwrap(),
        ),
        (
            "CancelOrder by client ID, 500 ms window",
            codec::encode_cancel(PAIR, &OrderRef::Client(CLIENT.into()), 6, &deadline(500))
                .unwrap(),
        ),
        (
            "BatchCancelOrders: by order ID, by client ID, 500 ms window",
            codec::encode_batch_cancel(&batch_cancel, &deadline(500)).unwrap(),
        ),
        (
            "CancelAllOrders: every pair, both sides, 500 ms window",
            codec::encode_cancel_all(&cancel_all, &deadline(500)).unwrap(),
        ),
        (
            "CancelAllAfter 10 s, every pair, 1000 ms window",
            codec::encode_cancel_all_after(
                Duration::from_secs(10),
                9,
                Default::default(),
                &deadline(1_000),
            )
            .unwrap(),
        ),
        ("Ping", codec::encode_ping(0)),
    ];
    frames
        .into_iter()
        .enumerate()
        .map(|(i, (comment, mut frame))| {
            codec::set_seq(&mut frame, i as u64 + 1);
            (comment, frame)
        })
        .collect()
}

fn client_fixture() -> String {
    let mut out = String::from(
        "# Client frames, one hex frame per line, seq 1 to 10, written by this encoder.\n\
         # Re-record with TRADEWS_RECORD_CLIENT_FRAMES=1, never by hand.\n\
         ## client\n",
    );
    for (comment, frame) in client_frames() {
        let _ = writeln!(out, "{}  # {comment}", hex::encode(frame));
    }
    out
}

#[test]
fn the_client_fixture_is_what_the_encoder_writes() {
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tradews/tests/client.frames");
    let fresh = client_fixture();
    if std::env::var_os("TRADEWS_RECORD_CLIENT_FRAMES").is_some() {
        std::fs::write(&path, &fresh).unwrap();
        return;
    }
    let recorded = std::fs::read_to_string(&path).unwrap();
    assert!(
        recorded == fresh,
        "{} differs from the encoder; re-record with TRADEWS_RECORD_CLIENT_FRAMES=1",
        path.display()
    );
}

#[test]
fn client_frames_carry_the_schema_and_the_set_seq() {
    for (i, (_, frame)) in client_frames().into_iter().enumerate() {
        let header = sbe::message_header_codec::MessageHeaderDecoder::default()
            .wrap(sbe::ReadBuf::new(&frame), 0);
        assert_eq!(
            (header.schema_id(), header.version()),
            (codec::SCHEMA_ID, codec::SCHEMA_VERSION)
        );
        assert_eq!(
            u64::from_le_bytes(frame[HEADER..HEADER + 8].try_into().unwrap()),
            i as u64 + 1
        );
    }
}

/// Cancel-all and the dead-man switch send includeTriggers: 0 unless the
/// caller asks to stop triggers too, so today's behaviour is the default.
#[test]
fn cancel_all_and_the_switch_send_include_triggers() {
    for include in [false, true] {
        let mut cancel = CancelAllOrders::new(vec![PAIR]);
        cancel.include_triggers = include;
        let frame = codec::encode_cancel_all(&cancel, &deadline(500)).unwrap();
        let header = sbe::message_header_codec::MessageHeaderDecoder::default()
            .wrap(sbe::ReadBuf::new(&frame), 0);
        let d = sbe::cancel_all_orders_codec::CancelAllOrdersDecoder::default().header(header, 0);
        assert_eq!(
            d.include_triggers(),
            u8::from(include),
            "cancel-all {include}"
        );

        let options = if include {
            CancelAllAfterOptions::with_triggers()
        } else {
            CancelAllAfterOptions::default()
        };
        let frame =
            codec::encode_cancel_all_after(Duration::from_secs(30), 7, options, &deadline(500))
                .unwrap();
        let header = sbe::message_header_codec::MessageHeaderDecoder::default()
            .wrap(sbe::ReadBuf::new(&frame), 0);
        let d = sbe::cancel_all_after_codec::CancelAllAfterDecoder::default().header(header, 0);
        assert_eq!(d.include_triggers(), u8::from(include), "switch {include}");
    }
    assert!(!CancelAllOrders::new(vec![]).include_triggers);
    assert!(
        CancelAllOrders::new(vec![])
            .with_triggers()
            .include_triggers
    );
}

#[test]
fn every_order_is_post_only_gtc_limit_with_its_deadline() {
    let frame = &client_frames()[1].1;
    let header = sbe::message_header_codec::MessageHeaderDecoder::default()
        .wrap(sbe::ReadBuf::new(frame), 0);
    let mut d = sbe::create_order_codec::CreateOrderDecoder::default().header(header, 0);
    assert_eq!(d.order_type(), sbe::order_type::OrderType::LIMIT);
    assert_eq!(d.time_in_force(), sbe::time_in_force::TimeInForce::GTC);
    assert!(d.flags().get_post_only());
    assert_eq!(d.stp_mode(), sbe::stp_mode::STPMode::EXPIRE_MAKER);
    assert_eq!(
        (d.timestamp_ms(), d.recv_window_ms()),
        (Some(1_790_000_000_123), Some(500))
    );
    let coordinates = d.client_order_id_decoder();
    assert_eq!(d.client_order_id_slice(coordinates), CLIENT.as_bytes());
    let modify = &client_frames()[3].1;
    let header = sbe::message_header_codec::MessageHeaderDecoder::default()
        .wrap(sbe::ReadBuf::new(modify), 0);
    let d = sbe::modify_order_codec::ModifyOrderDecoder::default().header(header, 0);
    assert_eq!(
        d.behavior(),
        sbe::modify_behavior::ModifyBehavior::AMEND_OR_REPLACE
    );
    assert_eq!(d.new_qty_scaled(), None);
}

/// Encodes one message with a generated encoder into a zeroed frame of its
/// block length.
macro_rules! generated {
    ($codec:ident :: $encoder:ident, |$e:ident| $body:block) => {{
        let mut buf = vec![0u8; HEADER + $codec::SBE_BLOCK_LENGTH as usize];
        // A body may consume the encoder, as a composite field's encoder does.
        #[allow(unused_mut)]
        let mut $e = $codec::$encoder::default()
            .wrap(WriteBuf::new(&mut buf), HEADER)
            .header(0)
            .parent()
            .unwrap();
        $body
        buf
    }};
}

#[test]
fn raw_offsets_are_the_generated_codecs() {
    let f = generated!(cancel_all_orders_codec::CancelAllOrdersEncoder, |e| {
        e.side(side::Side::SELL);
    });
    assert_eq!(f[HEADER + codec::CANCEL_ALL_SIDE], 2);
    let f = generated!(cancel_all_after_codec::CancelAllAfterEncoder, |e| {
        e.side(side::Side::SELL);
    });
    assert_eq!(f[HEADER + codec::CANCEL_ALL_AFTER_SIDE], 2);
    let f = generated!(command_reject_codec::CommandRejectEncoder, |e| {
        e.code(reject_code::RejectCode::SEQUENCE_OUT_OF_ORDER);
    });
    assert_eq!(
        u16::from_le_bytes([
            f[HEADER + codec::REJECT_CODE],
            f[HEADER + codec::REJECT_CODE + 1]
        ]),
        1001
    );
    let f = generated!(command_ack_codec::CommandAckEncoder, |e| {
        e.listing_status(
            cancel_all_listing_status::CancelAllListingStatus::NOT_RETAINED_READ_OPEN_ORDERS,
        );
    });
    assert_eq!(f[HEADER + codec::ACK_LISTING], 2);
    let f = generated!(command_ack_codec::CommandAckEncoder, |e| {
        e.modify_action(replace_action::ReplaceAction::REPLACED);
    });
    assert_eq!(f[HEADER + codec::ACK_MODIFY_ACTION], 2);
    let f = generated!(order_event_codec::OrderEventEncoder, |e| {
        e.status(order_status::OrderStatus::FILLED);
        e.reject_reason(reject_code::RejectCode::REQUEST_DEADLINE_EXCEEDED);
        e.cancel_reason(sbe::cancel_reason::CancelReason::CANCEL_ON_DISCONNECT);
    });
    assert_eq!(f[HEADER + codec::ORDER_STATUS], 5);
    assert_eq!(
        u16::from_le_bytes([
            f[HEADER + codec::ORDER_REJECT_REASON],
            f[HEADER + codec::ORDER_REJECT_REASON + 1]
        ]),
        308
    );
    assert_eq!(f[HEADER + codec::ORDER_CANCEL_REASON], 21);
    let f = generated!(order_event_codec::OrderEventEncoder, |e| {
        e.working_reason(working_reason::WorkingReason::STP_DECREMENT);
    });
    assert_eq!(f[HEADER + codec::ORDER_WORKING_REASON], 19);
    let f = generated!(execution_event_codec::ExecutionEventEncoder, |e| {
        e.fee_asset(fee_asset::FeeAsset::BASE);
        e.fee_is_rebate(1);
    });
    assert_eq!(f[HEADER + codec::EXECUTION_FEE_ASSET], 2);
    assert_eq!(f[HEADER + codec::EXECUTION_FEE_IS_REBATE], 1);
    let f = generated!(execution_event_codec::ExecutionEventEncoder, |e| {
        let mut fee = e.fee_amount_e18_encoder();
        fee.hi(1);
        fee.lo(2);
        let mut integrator = fee.parent().unwrap().integrator_fee_amount_e18_encoder();
        integrator.hi(3);
        integrator.lo(4);
    });
    let u64_at =
        |at: usize| u64::from_le_bytes(f[HEADER + at..HEADER + at + 8].try_into().unwrap());
    assert_eq!(
        [
            u64_at(codec::EXECUTION_FEE_AMOUNT),
            u64_at(codec::EXECUTION_FEE_AMOUNT + 8),
            u64_at(codec::EXECUTION_INTEGRATOR_FEE_AMOUNT),
            u64_at(codec::EXECUTION_INTEGRATOR_FEE_AMOUNT + 8),
        ],
        [1, 2, 3, 4]
    );
    let f = generated!(market_resync_codec::MarketResyncEncoder, |e| {
        e.reason(market_resync_reason::MarketResyncReason::DISCONTINUITY);
    });
    assert_eq!(f[HEADER + codec::RESYNC_REASON], 2);
    let f = generated!(batch_replace_ack_codec::BatchReplaceAckEncoder, |e| {
        e.status(sbe::batch_status::BatchStatus::REJECTED);
    });
    assert_eq!(f[HEADER + codec::REPLACE_ACK_STATUS], 3);
    let f = generated!(
        batch_replace_item_reject_codec::BatchReplaceItemRejectEncoder,
        |e| {
            e.code(reject_code::RejectCode::MODIFY_APPLY_EXPIRED);
        }
    );
    assert_eq!(
        u16::from_le_bytes([
            f[HEADER + codec::ITEM_REJECT_CODE],
            f[HEADER + codec::ITEM_REJECT_CODE + 1]
        ]),
        319
    );
    let f = generated!(oco_ack_codec::OcoAckEncoder, |e| {
        e.command_type(command_type::CommandType::CANCEL_OCO);
    });
    assert_eq!(f[HEADER + codec::OCO_ACK_COMMAND], 12);
    assert_eq!(u8::from(command_type::CommandType::CREATE_OCO), 11);

    // Group entries: one entry each, after the block and the group header.
    let mut buf = vec![0u8; HEADER + 64 + 4 + 35];
    let e = batch_create_ack_codec::BatchCreateAckEncoder::default()
        .wrap(WriteBuf::new(&mut buf), HEADER)
        .header(0)
        .parent()
        .unwrap();
    let mut g = e.results_encoder(1, Default::default());
    g.advance().unwrap();
    g.status(batch_item_status::BatchItemStatus::REJECTED);
    g.code(reject_code::RejectCode::ORDER_CREATE_OUTCOME_UNKNOWN);
    let entry = HEADER + 64 + 4;
    assert_eq!(
        u16::from_le_bytes([
            buf[entry + codec::ITEM_CODE],
            buf[entry + codec::ITEM_CODE + 1]
        ]),
        303
    );
    let mut buf = vec![0u8; HEADER + 73 + 4 + 20];
    let e = batch_replace_ack_codec::BatchReplaceAckEncoder::default()
        .wrap(WriteBuf::new(&mut buf), HEADER)
        .header(0)
        .parent()
        .unwrap();
    let mut g = e.results_encoder(1, Default::default());
    g.advance().unwrap();
    g.action(replace_action::ReplaceAction::REPLACED);
    assert_eq!(buf[HEADER + 73 + 4 + codec::REPLACE_ITEM_ACTION], 2);
}

#[test]
fn an_absent_side_is_the_schemas_null_not_the_generated_one() {
    // The generated Rust enums spell a ZeroNullUint8 enum's null as 0xff;
    // the schema's null is 0.
    assert_eq!(u8::from(side::Side::NullVal), 0xff);
    let all = &client_frames()[7].1;
    assert_eq!(all[HEADER + codec::CANCEL_ALL_SIDE], 0);
    let timer = &client_frames()[8].1;
    assert_eq!(timer[HEADER + codec::CANCEL_ALL_AFTER_SIDE], 0);
    let mut sell = CancelAllOrders::new(vec![PAIR]);
    sell.side = Some(Side::Sell);
    let frame = codec::encode_cancel_all(&sell, &deadline(500)).unwrap();
    assert_eq!(frame[HEADER + codec::CANCEL_ALL_SIDE], 2);
}

/// 321 names a conditional trigger change refused because the trigger's
/// live write version differs from the one supplied: a definite refusal that
/// changed nothing, named rather than read as an unknown code.
#[test]
fn trigger_write_version_mismatch_is_named() {
    let reject = RejectCode::from_raw(321);
    assert_eq!(
        reject.name().as_deref(),
        Some("TRIGGER_WRITE_VERSION_MISMATCH")
    );
    assert_eq!(reject.to_string(), "TRIGGER_WRITE_VERSION_MISMATCH");
    assert!(!reject.outcome_unknown());
    assert_eq!(u16::from(reject_code::RejectCode::from(321)), 321);
}

/// A POV refusal over the trade WebSocket has the number and name of the
/// orders error code ConnectRPC and REST answer, as a TWAP refusal does.
#[test]
fn pov_reject_codes_are_the_order_error_codes() {
    use crate::proto::orders::v1::ErrorCode;
    use buffa::Enumeration as _;
    for (raw, code) in [
        (316, ErrorCode::ERROR_CODE_POV_RATE_INVALID),
        (317, ErrorCode::ERROR_CODE_POV_DURATION_INVALID),
        (320, ErrorCode::ERROR_CODE_POV_LIMIT_PRICE_REQUIRED),
        (266, ErrorCode::ERROR_CODE_TWAP_DURATION_INVALID),
        (343, ErrorCode::ERROR_CODE_TWAP_SIZE_VARIANCE_INVALID),
    ] {
        let reject = RejectCode::from_raw(raw);
        let name = code.proto_name().trim_start_matches("ERROR_CODE_");
        assert_eq!(code.to_i32(), i32::from(raw), "{name}");
        assert_eq!(reject.name().as_deref(), Some(name), "{raw}");
        assert_eq!(reject.to_string(), name);
        assert!(!reject.outcome_unknown(), "{name}");
        assert_eq!(
            u16::from(reject_code::RejectCode::from(raw)),
            raw,
            "{name} round trips"
        );
    }
}

#[test]
fn named_codes_and_reasons_are_the_schemas() {
    for (code, name) in [
        (RejectCode::BAD_REQUEST, "BAD_REQUEST"),
        (
            RejectCode::CONFLICT_DUPLICATE_CLIENT_ORDER_ID,
            "CONFLICT_DUPLICATE_CLIENT_ORDER_ID",
        ),
        (RejectCode::UNAVAILABLE, "UNAVAILABLE"),
        (RejectCode::ORDER_UNKNOWN, "ORDER_UNKNOWN"),
        (
            RejectCode::CONFLICT_IDEMPOTENCY_KEY_REUSE,
            "CONFLICT_IDEMPOTENCY_KEY_REUSE",
        ),
        (RejectCode::POST_ONLY_CROSS, "POST_ONLY_CROSS"),
        (RejectCode::ORDER_ALREADY_TERMINAL, "ORDER_ALREADY_TERMINAL"),
        (RejectCode::OVERLOADED, "OVERLOADED"),
        (RejectCode::RATE_LIMIT_EXCEEDED, "RATE_LIMIT_EXCEEDED"),
        (RejectCode::SYSTEM_RATE_LIMITED, "SYSTEM_RATE_LIMITED"),
        (
            RejectCode::ORDER_CANCEL_OUTCOME_UNKNOWN,
            "ORDER_CANCEL_OUTCOME_UNKNOWN",
        ),
        (
            RejectCode::ORDER_MODIFY_OUTCOME_UNKNOWN,
            "ORDER_MODIFY_OUTCOME_UNKNOWN",
        ),
        (RejectCode::ACCOUNT_REPAIRING, "ACCOUNT_REPAIRING"),
        (
            RejectCode::ORDER_CREATE_OUTCOME_UNKNOWN,
            "ORDER_CREATE_OUTCOME_UNKNOWN",
        ),
        (
            RejectCode::REQUEST_DEADLINE_EXCEEDED,
            "REQUEST_DEADLINE_EXCEEDED",
        ),
        (RejectCode::SEQUENCE_OUT_OF_ORDER, "SEQUENCE_OUT_OF_ORDER"),
    ] {
        assert_eq!(code.name().as_deref(), Some(name));
    }
    assert!(RejectCode::ORDER_CREATE_OUTCOME_UNKNOWN.outcome_unknown());
    assert!(!RejectCode::POST_ONLY_CROSS.outcome_unknown());
    assert_eq!(RejectCode::from_raw(9999).to_string(), "UNKNOWN(9999)");
    assert_eq!(RejectCode::from_raw(9999).name(), None);

    assert_eq!(CancelReason::from_raw(0), None);
    for raw in 1..=21u8 {
        let reason = CancelReason::from_raw(raw).unwrap();
        assert!(!matches!(reason, CancelReason::Unknown(_)), "{raw}");
        assert_eq!(reason.raw(), raw);
        assert_eq!(
            reason.name(),
            sbe::cancel_reason::CancelReason::from(raw).to_string()
        );
    }
    assert_eq!(
        CancelReason::from_raw(12),
        Some(CancelReason::CancelAllAfter)
    );
    assert_eq!(
        CancelReason::from_raw(21),
        Some(CancelReason::CancelOnDisconnect)
    );
    assert_eq!(
        CancelReason::CancelOnDisconnect.name(),
        "CANCEL_ON_DISCONNECT"
    );
    assert_eq!(CancelReason::from_raw(22), Some(CancelReason::Unknown(22)));

    assert_eq!(WorkingReason::from_raw(0), None);
    assert_eq!(
        WorkingReason::from_raw(19),
        Some(WorkingReason::StpDecrement)
    );
    assert_eq!(WorkingReason::StpDecrement.raw(), 19);
    assert_eq!(
        WorkingReason::StpDecrement.name(),
        sbe::working_reason::WorkingReason::from(19).to_string()
    );
    assert_eq!(WorkingReason::StpDecrement.name(), "STP_DECREMENT");
    assert_eq!(
        WorkingReason::from_raw(20),
        Some(WorkingReason::Unknown(20))
    );
    assert_eq!(WorkingReason::Unknown(20).raw(), 20);
}

/// `frame`'s message header, for a generated decoder.
fn header(frame: &[u8]) -> sbe::message_header_codec::MessageHeaderDecoder<sbe::ReadBuf<'_>> {
    sbe::message_header_codec::MessageHeaderDecoder::default().wrap(sbe::ReadBuf::new(frame), 0)
}

/// A create and each batch create item set `allowBorrow` beside `postOnly`
/// only when the order asks for it. An order that does not is the frame it was
/// before the option: the recorded client frames.
#[test]
fn a_new_order_sets_allow_borrow_only_when_asked() {
    let d = deadline(500);
    let pairs = &*super::pairs();
    let ask = |allow_borrow, client: &str| PostOnlyOrder {
        allow_borrow,
        ..order(Side::Buy, 95_000_000_000_000, client)
    };
    for allow_borrow in [false, true] {
        let frame = codec::encode_create(&ask(allow_borrow, "b-1"), 1, &d, pairs).unwrap();
        let flags = sbe::create_order_codec::CreateOrderDecoder::default()
            .header(header(&frame), 0)
            .flags();
        assert_eq!(flags.0, if allow_borrow { 0b11 } else { 0b01 });
    }
    let batch =
        BatchCreateOrders::new(vec![ask(false, "b-1"), ask(true, "b-2"), ask(false, "b-3")]);
    let frame = codec::encode_batch_create(&batch, &d, pairs).unwrap();
    let mut items = sbe::batch_create_orders_codec::BatchCreateOrdersDecoder::default()
        .header(header(&frame), 0)
        .items_decoder();
    let mut flags = Vec::new();
    while items.advance().expect("an item").is_some() {
        flags.push(items.flags().0);
        // The decoder steps to the next item from the end of this one's ID.
        items.client_order_id_decoder();
    }
    assert_eq!(flags, [0b01, 0b11, 0b01]);
}

fn validation(result: crate::errors::Result<Vec<u8>>) -> bool {
    matches!(result, Err(Error::Validation(_)))
}

/// The symbol ID, scaled quantity, price ticks and client order ID of each
/// order of a batch create frame.
fn batch_items(frame: &[u8]) -> Vec<(u32, i64, i64, String)> {
    let header = sbe::message_header_codec::MessageHeaderDecoder::default()
        .wrap(sbe::ReadBuf::new(frame), 0);
    let mut items = sbe::batch_create_orders_codec::BatchCreateOrdersDecoder::default()
        .header(header, 0)
        .items_decoder();
    let mut out = Vec::new();
    while items.advance().expect("an item").is_some() {
        let (symbol_id, qty, price) = (
            items.symbol_id(),
            items.base_qty_scaled().expect("a quantity"),
            items.price_ticks().expect("a price"),
        );
        let coordinates = items.client_order_id_decoder();
        let id = String::from_utf8(items.client_order_id_slice(coordinates).to_vec()).unwrap();
        out.push((symbol_id, qty, price, id));
    }
    out
}

/// A batch create order's own mistake the server answers for that order
/// alone is sent as given, beside a valid order: the batch's ack carries its
/// code. An order the frame cannot carry as given still refuses the batch.
#[test]
fn a_batch_create_sends_an_order_the_server_answers_on_its_own() {
    let d = deadline(500);
    let pairs = &*super::pairs();
    let unscaled = |scaled| {
        Quantity::from_scaled(scaled, None, QuantityDomain::OrderBase, None, None).unwrap()
    };
    let sent = [
        // The client order ID of the order beside it: the server rejects
        // this one alone with CONFLICT_DUPLICATE_CLIENT_ORDER_ID.
        (order(Side::Buy, 2, "ok"), (PAIR, 1_000_000, 2, "ok".into())),
        (
            order(Side::Buy, 1, &"x".repeat(37)),
            (PAIR, 1_000_000, 1, "x".repeat(37)),
        ),
        (
            order(Side::Buy, 1, "has space"),
            (PAIR, 1_000_000, 1, "has space".into()),
        ),
        (
            order(Side::Buy, 1, "trg:1"),
            (PAIR, 1_000_000, 1, "trg:1".into()),
        ),
        (
            order(Side::Buy, 0, "zero-price"),
            (PAIR, 1_000_000, 0, "zero-price".into()),
        ),
        (
            PostOnlyOrder {
                qty: unscaled(0),
                ..order(Side::Buy, 1, "zero-qty")
            },
            (PAIR, 0, 1, "zero-qty".into()),
        ),
        (
            PostOnlyOrder {
                symbol_id: 0,
                qty: unscaled(5),
                ..order(Side::Buy, 1, "no-pair")
            },
            (0, 5, 1, "no-pair".into()),
        ),
    ];
    for (bad, want) in sent {
        let batch = BatchCreateOrders::new(vec![order(Side::Buy, 1, "ok"), bad.clone()]);
        let frame = codec::encode_batch_create(&batch, &d, pairs)
            .unwrap_or_else(|err| panic!("{bad:?}: {err}"));
        assert_eq!(
            batch_items(&frame),
            vec![(PAIR, 1_000_000, 1, "ok".into()), want],
            "{bad:?}"
        );
    }

    let refused = [
        PostOnlyOrder {
            symbol_id: 0,
            qty: Quantity::from_scaled(1_000_000, Some(6), QuantityDomain::OrderBase, None, None)
                .unwrap(),
            ..order(Side::Buy, 1, "no-pair-at-a-scale")
        },
        PostOnlyOrder {
            symbol_id: 9,
            ..order(Side::Buy, 1, "unlisted")
        },
        PostOnlyOrder {
            qty: Quantity::from_scaled(1, None, QuantityDomain::OrderBase, None, Some(8)).unwrap(),
            ..order(Side::Buy, 1, "other-pair")
        },
        PostOnlyOrder {
            qty: Quantity::from_quote_scaled(1, 6, None, None).unwrap(),
            ..order(Side::Buy, 1, "quote-qty")
        },
    ];
    for bad in refused {
        let batch = BatchCreateOrders::new(vec![order(Side::Buy, 1, "ok"), bad.clone()]);
        assert!(
            codec::encode_batch_create(&batch, &d, pairs).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn commands_the_server_would_refuse_are_refused_here() {
    let ms = Duration::from_millis;
    assert!(Deadline::within(Duration::ZERO).is_err(), "no deadline");
    assert!(Deadline::within(ms(60_001)).is_err());
    assert!(Deadline::within(Duration::from_micros(1_500)).is_err());
    assert!(Deadline::within(ms(60_000)).is_ok());
    assert!(Deadline::new(UNIX_EPOCH, ms(500)).is_err());
    assert!(
        Deadline::new(SystemTime::now() + Duration::from_secs(2), ms(500)).is_err(),
        "the server refuses a timestamp ahead of its clock without taking the seq"
    );
    let d = deadline(500);
    assert_eq!(d.expires_at(), UNIX_EPOCH + ms(1_790_000_000_623));
    let pairs = &*super::pairs();

    // An empty client order ID is no ID, as the Orders API's create takes it
    // (see client_order_id.rs); a bad one is refused as that create refuses
    // it, with its code.
    for id in ["x".repeat(37), "has space".to_owned()] {
        assert!(
            matches!(
                codec::encode_create(&order(Side::Buy, 1, &id), 1, &d, pairs),
                Err(Error::Api { code, .. }) if code == "ERROR_CODE_INVALID_CLIENT_ORDER_ID"
            ),
            "{id:?}"
        );
    }
    let bad_orders = [
        order(Side::Buy, 0, "zero-price"),
        PostOnlyOrder {
            symbol_id: 0,
            ..order(Side::Buy, 1, "no-pair")
        },
        PostOnlyOrder {
            qty: Quantity::from_scaled(1, None, QuantityDomain::OrderBase, None, Some(8)).unwrap(),
            ..order(Side::Buy, 1, "other-pair")
        },
        PostOnlyOrder {
            qty: Quantity::from_scaled(0, None, QuantityDomain::OrderBase, None, None).unwrap(),
            ..order(Side::Buy, 1, "zero-qty")
        },
        PostOnlyOrder {
            qty: Quantity::from_quote_scaled(1, 6, None, None).unwrap(),
            ..order(Side::Buy, 1, "quote-qty")
        },
    ];
    for o in &bad_orders {
        assert!(validation(codec::encode_create(o, 1, &d, pairs)), "{o:?}");
    }
    assert!(validation(codec::encode_batch_create(
        &BatchCreateOrders::new(
            (0..21)
                .map(|i| order(Side::Buy, 1, &format!("o{i}")))
                .collect()
        ),
        &d,
        pairs
    )));
    assert!(validation(codec::encode_batch_create(
        &BatchCreateOrders::new(vec![]),
        &d,
        pairs
    )));
    let mut zero = BatchCreateOrders::new(vec![order(Side::Buy, 1, "a")]);
    zero.correlation_id = 0;
    assert!(validation(codec::encode_batch_create(&zero, &d, pairs)));
    assert!(validation(codec::encode_cancel(
        PAIR,
        &OrderRef::Id(0),
        1,
        &d
    )));
    assert!(validation(codec::encode_cancel(0, &OrderRef::Id(1), 1, &d)));
    assert!(validation(codec::encode_cancel_all(
        &CancelAllOrders::new((1..=101).collect()),
        &d
    )));
    assert!(validation(codec::encode_cancel_all(
        &CancelAllOrders::new(vec![0]),
        &d
    )));
    for timeout in [
        Duration::from_secs(9),
        Duration::from_secs(121),
        Duration::from_millis(10_500),
    ] {
        assert!(validation(codec::encode_cancel_all_after(
            timeout,
            1,
            Default::default(),
            &d
        )));
    }
    assert!(codec::encode_cancel_all_after(Duration::ZERO, 1, Default::default(), &d).is_ok());
    let unchanged = ModifyOrder::new(PAIR, OrderRef::Id(ORDER));
    assert!(validation(codec::encode_modify(&unchanged, &d, pairs)));
    let mut zero_price = ModifyOrder::new(PAIR, OrderRef::Id(ORDER));
    zero_price.price = Some(price(0));
    assert!(validation(codec::encode_modify(&zero_price, &d, pairs)));
    let mut replace_only = ModifyOrder::new(PAIR, OrderRef::Id(ORDER));
    replace_only.behavior = ModifyBehavior::ReplaceOnly;
    replace_only.qty = Some(qty(5));
    assert!(codec::encode_modify(&replace_only, &d, pairs).is_ok());
    assert!(validation(codec::encode_batch_replace(
        &BatchReplaceOrders::new(
            PAIR,
            vec![ReplaceItem {
                order: OrderRef::Id(1),
                qty: None,
                price: None
            }]
        ),
        &d,
        pairs
    )));
    assert!(validation(codec::encode_batch_cancel(
        &BatchCancelOrders::new(
            (0..51)
                .map(|i| CancelItem {
                    symbol_id: PAIR,
                    order: OrderRef::Id(i + 1)
                })
                .collect()
        ),
        &d
    )));
}

#[test]
fn correlation_ids_are_fresh_and_nonzero() {
    let ids: std::collections::HashSet<u64> = (0..10_000)
        .map(|_| crate::tradews::new_correlation_id())
        .collect();
    assert_eq!(ids.len(), 10_000);
    assert!(!ids.contains(&0));
}

/// Version 54, as versions 53 and 52 did, ends a CreateOrder's fixed block, and each
/// BatchCreateOrders item's, with integratorId (uint64) and
/// integratorFeeRateTenthBps (uint16). The SDK names no integrator: both are
/// 0, their null, and the client order ID follows them.
#[test]
fn order_entry_names_no_integrator_at_version_54s_offsets() {
    let u16_at = |f: &[u8], at: usize| u16::from_le_bytes([f[at], f[at + 1]]);
    let u32_at = |f: &[u8], at: usize| u32::from_le_bytes(f[at..at + 4].try_into().unwrap());

    let create = codec::encode_create(
        &order(Side::Buy, 95_123_450_000_000, CLIENT),
        2,
        &deadline(500),
        &*super::pairs(),
    )
    .unwrap();
    assert_eq!(u16_at(&create, 6), 54, "header version");
    assert_eq!(u16_at(&create, 0), 121, "CreateOrder block length");
    // pegOffsetTicks, version 47's last field, still ends at 111.
    assert_eq!(&create[HEADER + 103..HEADER + 111], &0i64.to_le_bytes());
    assert_eq!(&create[HEADER + 111..HEADER + 119], &[0; 8], "integratorId");
    assert_eq!(
        &create[HEADER + 119..HEADER + 121],
        &[0; 2],
        "integratorFeeRateTenthBps"
    );
    assert_eq!(u32_at(&create, HEADER + 121) as usize, CLIENT.len());
    assert_eq!(&create[HEADER + 125..], CLIENT.as_bytes());

    let mut batch = BatchCreateOrders::new(vec![
        order(Side::Buy, 95_000_000_000_000, "q-b1"),
        order(Side::Sell, 95_200_000_000_000, "q-a1"),
    ]);
    batch.correlation_id = 3;
    let frame = codec::encode_batch_create(&batch, &deadline(500), &*super::pairs()).unwrap();
    assert_eq!(u16_at(&frame, 6), 54, "header version");
    let group = HEADER + usize::from(u16_at(&frame, 0));
    assert_eq!(u16_at(&frame, group), 93, "item block length");
    assert_eq!(u16_at(&frame, group + 2), 2, "items");
    let mut item = group + 4;
    for client in ["q-b1", "q-a1"] {
        assert_eq!(&frame[item + 83..item + 91], &[0; 8], "integratorId");
        assert_eq!(
            &frame[item + 91..item + 93],
            &[0; 2],
            "integratorFeeRateTenthBps"
        );
        assert_eq!(u32_at(&frame, item + 93) as usize, client.len());
        assert_eq!(
            &frame[item + 97..item + 97 + client.len()],
            client.as_bytes()
        );
        item += 97 + client.len();
    }
    assert_eq!(item, frame.len());
}

/// Version 52 names the integrator fee refusals 322 to 328: each a definite
/// refusal that changed nothing.
#[test]
fn integrator_fee_refusals_are_named() {
    for (raw, name) in [
        (322, "INTEGRATOR_DISABLED"),
        (323, "INTEGRATOR_FEE_RECIPIENT_IS_PAYER"),
        (324, "INTEGRATOR_FEE_NOT_APPROVED"),
        (325, "INTEGRATOR_FEE_TOO_HIGH"),
        (326, "INTEGRATOR_FEE_TOTAL_TOO_HIGH"),
        (327, "INTEGRATOR_FEE_INVALID"),
        (328, "INTEGRATOR_ATTACHED_RISK_NOT_ALLOWED"),
    ] {
        let reject = RejectCode::from_raw(raw);
        assert_eq!(reject.name().as_deref(), Some(name));
        assert_eq!(reject.to_string(), name);
        assert!(!reject.outcome_unknown(), "{name}");
    }
    assert_eq!(RejectCode::from_raw(999).to_string(), "UNKNOWN(999)");
}

/// Semantic version 3.3.0 names 329, a maximum price on a trailing stop
/// that sells: a definite refusal, numbered as the orders error code. Later
/// versions keep it.
#[test]
fn trailing_limit_price_buy_only_is_named() {
    let reject = RejectCode::from_raw(329);
    assert_eq!(
        reject.name().as_deref(),
        Some("TRAILING_LIMIT_PRICE_BUY_ONLY")
    );
    assert!(!reject.outcome_unknown());
    assert_eq!(
        crate::proto::orders::v1::ErrorCode::ERROR_CODE_TRAILING_LIMIT_PRICE_BUY_ONLY as i32,
        329
    );
}

/// Semantic version 3.4.0 names 330, a command stamped too far ahead: it
/// executed nothing and took its `seq`, a definite refusal numbered as the
/// orders error code.
#[test]
fn request_timestamp_ahead_is_named() {
    let reject = RejectCode::from_raw(330);
    assert_eq!(reject, RejectCode::REQUEST_TIMESTAMP_AHEAD);
    assert_eq!(reject.name().as_deref(), Some("REQUEST_TIMESTAMP_AHEAD"));
    assert!(!reject.outcome_unknown());
    assert_eq!(
        crate::proto::orders::v1::ErrorCode::ERROR_CODE_REQUEST_TIMESTAMP_AHEAD as i32,
        330
    );
}

/// Semantic version 3.5.0 names 338, an order that cannot rest because the
/// market's book holds its maximum number of resting orders: nothing
/// changed, a definite refusal to retry with backoff, numbered as the orders
/// error code. Later versions keep it.
#[test]
fn cell_book_full_is_named() {
    let reject = RejectCode::from_raw(338);
    assert_eq!(reject, RejectCode::CELL_BOOK_FULL);
    assert_eq!(reject.name().as_deref(), Some("CELL_BOOK_FULL"));
    assert_eq!(reject.to_string(), "CELL_BOOK_FULL");
    assert!(!reject.outcome_unknown());
}

/// Semantic version 5.0.0 names the order list refusals 340 and 341. This
/// client sends no order list, so it only reads their names.
#[test]
fn order_list_refusals_are_named() {
    for (raw, name) in [
        (340, "ORDER_LIST_MEMBER_NOT_MODIFIABLE"),
        (341, "ORDER_LIST_NOT_SUPPORTED"),
    ] {
        let reject = RejectCode::from_raw(raw);
        assert_eq!(reject.name().as_deref(), Some(name));
        assert_eq!(reject.to_string(), name);
        assert!(!reject.outcome_unknown(), "{name}");
    }
}

/// Semantic version 3.8.0 names 332 and 333, a request not admitted because
/// the engine is busy with earlier requests from accounts served with the
/// caller's, and 335, a market listed but not open for trading. Each is a
/// definite refusal that changed nothing. Later versions keep them.
#[test]
fn backlog_and_not_in_service_refusals_are_named() {
    for (raw, code, name) in [
        (332, RejectCode::CELL_BACKLOGGED, "CELL_BACKLOGGED"),
        (333, RejectCode::SHARD_BACKLOGGED, "SHARD_BACKLOGGED"),
        (335, RejectCode::PAIR_NOT_IN_SERVICE, "PAIR_NOT_IN_SERVICE"),
    ] {
        let reject = RejectCode::from_raw(raw);
        assert_eq!(reject, code);
        assert_eq!(reject.raw(), raw);
        assert_eq!(reject.name().as_deref(), Some(name));
        assert_eq!(reject.to_string(), name);
        assert!(!reject.outcome_unknown(), "{name}");
    }
    assert_eq!(RejectCode::from_raw(334).name(), None);
}

/// Semantic version 5.10.0 names the margin and liquidation refusals: 347 to
/// 353, answered only for an order that sets `allowBorrow`, and 355 to 360.
/// Each is a definite refusal that changed nothing.
#[test]
fn margin_and_liquidation_refusals_are_named() {
    for (raw, name) in [
        (347, "ROLE_MARGIN_TRADE_DENY"),
        (348, "API_KEY_MARGIN_TRADE_DENY"),
        (349, "POLICY_MARGIN_TRADE_DENY"),
        (350, "ASSET_NOT_BORROWABLE"),
        (351, "BORROW_CAPACITY_UNAVAILABLE"),
        (352, "ACCOUNT_MARGIN_NOT_ENABLED"),
        (353, "ACCOUNT_DEBT_LIMIT_REACHED"),
        (355, "INSUFFICIENT_MARGIN"),
        (356, "INDEX_PRICE_STALE"),
        (357, "LENDING_POOL_UNAVAILABLE"),
        (359, "ACCOUNT_LIQUIDATING"),
        (360, "CAPITAL_VIEW_UNAVAILABLE"),
    ] {
        let reject = RejectCode::from_raw(raw);
        assert_eq!(reject.name().as_deref(), Some(name));
        assert_eq!(reject.to_string(), name);
        assert!(!reject.outcome_unknown(), "{name}");
    }
    // Each has a constant of its name, so a match can name it.
    for (code, raw, name) in [
        (
            RejectCode::ROLE_MARGIN_TRADE_DENY,
            347,
            "ROLE_MARGIN_TRADE_DENY",
        ),
        (
            RejectCode::API_KEY_MARGIN_TRADE_DENY,
            348,
            "API_KEY_MARGIN_TRADE_DENY",
        ),
        (
            RejectCode::POLICY_MARGIN_TRADE_DENY,
            349,
            "POLICY_MARGIN_TRADE_DENY",
        ),
        (
            RejectCode::ASSET_NOT_BORROWABLE,
            350,
            "ASSET_NOT_BORROWABLE",
        ),
        (
            RejectCode::BORROW_CAPACITY_UNAVAILABLE,
            351,
            "BORROW_CAPACITY_UNAVAILABLE",
        ),
        (
            RejectCode::ACCOUNT_MARGIN_NOT_ENABLED,
            352,
            "ACCOUNT_MARGIN_NOT_ENABLED",
        ),
        (
            RejectCode::ACCOUNT_DEBT_LIMIT_REACHED,
            353,
            "ACCOUNT_DEBT_LIMIT_REACHED",
        ),
        (RejectCode::INSUFFICIENT_MARGIN, 355, "INSUFFICIENT_MARGIN"),
        (RejectCode::INDEX_PRICE_STALE, 356, "INDEX_PRICE_STALE"),
        (
            RejectCode::LENDING_POOL_UNAVAILABLE,
            357,
            "LENDING_POOL_UNAVAILABLE",
        ),
        (RejectCode::ACCOUNT_LIQUIDATING, 359, "ACCOUNT_LIQUIDATING"),
        (
            RejectCode::CAPITAL_VIEW_UNAVAILABLE,
            360,
            "CAPITAL_VIEW_UNAVAILABLE",
        ),
    ] {
        assert_eq!(code.raw(), raw, "{name}");
        assert_eq!(code.name().as_deref(), Some(name));
    }
    assert_eq!(RejectCode::from_raw(354).name(), None);
    assert_eq!(RejectCode::from_raw(358).name(), None);
}

/// Semantic version 3.9.0 names 337, an OCO whose leg placed an exit order
/// that is still working: neither leg can be edited, paused or resumed
/// until it completes. A definite refusal that changed nothing. Later
/// versions keep it.
#[test]
fn oco_exit_working_is_named() {
    let reject = RejectCode::from_raw(337);
    assert_eq!(reject, RejectCode::OCO_EXIT_WORKING);
    assert_eq!(reject.raw(), 337);
    assert_eq!(reject.name().as_deref(), Some("OCO_EXIT_WORKING"));
    assert_eq!(reject.to_string(), "OCO_EXIT_WORKING");
    assert!(!reject.outcome_unknown());
    assert_eq!(
        u16::from(reject_code::RejectCode::from(337)),
        337,
        "the generated code round-trips"
    );
}

/// Version 54, semantic version 5.10.0: a breaking version, since the server
/// reads exactly one. Up to 5.10.0 the semantic versions only add templates,
/// enum values and set choices, and keep every layout.
#[test]
fn the_schema_is_version_54() {
    assert_eq!(crate::tradews::sbe::SBE_SEMANTIC_VERSION, "5.10.0");
    assert_eq!(crate::tradews::sbe::SBE_SCHEMA_VERSION, 54);
    assert_eq!(codec::SCHEMA_VERSION, 54);
}

/// Semantic version 3.2.0 names 331, an OCO leg that placed its fourth order
/// with quantity left and ended there: a trigger's failure reason, a
/// definite outcome, numbered as the orders error code. Later versions keep
/// it.
#[test]
fn leg_child_limit_is_named() {
    let reject = RejectCode::from_raw(331);
    assert_eq!(reject.name().as_deref(), Some("LEG_CHILD_LIMIT"));
    assert_eq!(reject.to_string(), "LEG_CHILD_LIMIT");
    assert!(!reject.outcome_unknown());
    assert_eq!(
        crate::proto::orders::v1::ErrorCode::ERROR_CODE_LEG_CHILD_LIMIT as i32,
        331
    );
}
