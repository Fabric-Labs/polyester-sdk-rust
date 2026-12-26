//! Realtime protobuf publication decoders (Go `codecs/decode/realtime.go` parity).

use buffa::{Enumeration, Message};

#[cfg(feature = "privatews")]
use super::enums::order_error_code_label;
#[cfg(feature = "lifecycle")]
use super::flow_summary_message_from_proto;
#[cfg(feature = "marketoverview")]
use super::market_overview_batch_from_proto;
#[cfg(feature = "triggers")]
use super::trigger_event_from_proto;
use super::{
    account_identity_from_proto, address_book_invalidation_from_proto, api_key_from_proto,
    balance_update_from_proto, candle_point_from_proto, market_trade_from_proto, order_from_proto,
    zipped_asset_supply_batch_from_proto,
};
#[cfg(feature = "privatews")]
use super::{decode_price_ticks, decode_qty_scaled, order_cancel_reason, order_reject_reason};
use crate::errors::{Error, Result};
use crate::models::{
    AccountIdentity, AddressBookViewInvalidation, ApiData, ApiKeySummary, ApiPolicy, BalanceUpdate,
    Candle, LedgerTransfer, LifecycleFlowDetail, LifecycleFlowSummary, LivePriceBand,
    MarketOverviewList, MarketTrade, OrderBookDeltaUpdate, PriceQtyPair, SubAccount,
    SubaccountPolicy, Trigger, TriggerEvent, UserTrade, ZippedAssetSupplyBatch,
};
#[cfg(feature = "privatews")]
use crate::models::{
    OrderCommandOutcome, OrderFill, OrderStreamEvent, OrderUnitEvent, OrdersStale, OrdersUnit,
};
use crate::proto::auth::v1::{
    AccountIdentity as ProtoAccountIdentity, AddressBookViewInvalidated, ApiKey as ProtoApiKey,
    ApiPolicyView, Subaccount, SubaccountPolicyView,
};
#[cfg(feature = "lifecycle")]
use crate::proto::chain::lifecycle::v1::{FlowDetailView, FlowSummaryView};
use crate::proto::chain::zipper::v1::ZippedAssetSupplyBatch as ProtoZippedAssetSupplyBatch;
use crate::proto::ledger::read::v1::{BalanceUpdate as ProtoBalanceUpdate, TransferRowBatch};
use crate::proto::marketdata::v1::{
    CandlePoint, GetPriceBandResponse, HeatmapLiveBucket, MarketTradeBatch,
};
#[cfg(feature = "marketoverview")]
use crate::proto::marketoverview::v1::MarketOverviewBatch;
#[cfg(feature = "orderbook")]
use crate::proto::orderbook::v1::OrderBookDelta;
use crate::proto::orders::v1::{ErrorCode as OrderErrorCode, UserTradeBatch};
#[cfg(feature = "privatews")]
use crate::proto::privatews::v1::{
    Unavailable as ProtoUnavailable, UnavailableReason, Unit as ProtoUnit, unit_event,
};
#[cfg(feature = "triggers")]
use crate::proto::triggers::v1::{Trigger as ProtoTrigger, TriggerEventBatch};
#[cfg(feature = "privatews")]
use crate::public_id::{self as pid, IdKind, fields::privatews_v1 as f};

fn decode_proto<M: Message + Default>(payload: &[u8]) -> Result<M> {
    if payload.is_empty() {
        return Err(Error::realtime(
            "proto decode: empty publication payload".to_owned(),
        ));
    }
    if payload.len() > crate::realtime::MAX_REALTIME_MESSAGE_BYTES {
        return Err(Error::realtime(format!(
            "proto decode: publication exceeds {} bytes",
            crate::realtime::MAX_REALTIME_MESSAGE_BYTES
        )));
    }
    M::decode_from_slice(payload).map_err(|e| Error::realtime(format!("proto decode: {e}")))
}

/// Decode a `UserTradeBatch` publication: every fill in order. A fill that
/// fails to convert is an `Err` member; the others are still returned.
pub fn user_trade_batch_from_bytes(payload: &[u8]) -> Result<Vec<Result<UserTrade>>> {
    let msg = decode_proto::<UserTradeBatch>(payload)?;
    Ok(msg
        .events
        .iter()
        .map(|trade| super::orders::required_trade("UserTradeBatch", trade))
        .collect())
}

/// Decode a balance stream publication, a `ledger.read.v1.BalanceUpdate`,
/// as it is: no buffering, ordering or merging (see
/// [`crate::services::BalancesService::subscribe`]).
pub fn balance_update_from_bytes(payload: &[u8]) -> Result<BalanceUpdate> {
    let msg = decode_proto::<ProtoBalanceUpdate>(payload)?;
    let update = balance_update_from_proto(&msg);
    // Each transfer names its transfer: the decimal "0" is written as
    // nothing, and is none either.
    for transfer in &update.transfers {
        super::common::require_str_id(
            "BalanceUpdate",
            "transfers.transfer_id",
            &transfer.transfer_id,
        )?;
    }
    Ok(update)
}

/// Decode a `TransferRowBatch` publication: every transfer leg in order. A
/// later leg with the same `(transfer_id, account_code, is_debit)` replaces the
/// earlier one.
pub fn ledger_transfer_batch_from_bytes(payload: &[u8]) -> Result<Vec<Result<LedgerTransfer>>> {
    let msg = decode_proto::<TransferRowBatch>(payload)?;
    Ok(msg
        .events
        .iter()
        .map(|row| super::balances::required_transfer_row("TransferRowBatch", row))
        .collect())
}

#[cfg(feature = "triggers")]
#[cfg_attr(docsrs, doc(cfg(feature = "triggers")))]
pub fn trigger_from_bytes(payload: &[u8]) -> Result<Trigger> {
    let msg = decode_proto::<ProtoTrigger>(payload)?;
    super::triggers::required_trigger("Trigger", &msg)
}

#[cfg(feature = "triggers")]
#[cfg_attr(docsrs, doc(cfg(feature = "triggers")))]
/// Decode a `TriggerEventBatch` publication: every event in order. An event
/// that fails to convert is an `Err` member; the others are still returned.
pub fn trigger_event_batch_from_bytes(payload: &[u8]) -> Result<Vec<Result<TriggerEvent>>> {
    let msg = decode_proto::<TriggerEventBatch>(payload)?;
    Ok(msg
        .events
        .iter()
        .map(|event| {
            super::common::require_id("TriggerEventBatch", "trigger_id", event.trigger_id)?;
            trigger_event_from_proto(event)
        })
        .collect())
}

/// Decoder for a `MarketTradeBatch` publication: every trade in execution
/// order. A trade that fails to convert is an `Err` member; the others are
/// still returned.
pub fn market_trade_batch_from_bytes(
    quantity_scale: u32,
) -> impl Fn(&[u8]) -> Result<Vec<Result<MarketTrade>>> + Send + Sync + 'static {
    move |payload: &[u8]| {
        let msg = decode_proto::<MarketTradeBatch>(payload)?;
        Ok(msg
            .events
            .iter()
            .map(|trade| market_trade_from_proto(trade, quantity_scale))
            .collect())
    }
}

/// Decoder for a price band publication of the pair `symbol_id`, a
/// `GetPriceBandResponse`. One without a band, or with another pair's, is
/// refused.
pub fn price_band_from_bytes(
    symbol_id: u32,
) -> impl Fn(&[u8]) -> Result<LivePriceBand> + Send + Sync + 'static {
    move |payload: &[u8]| {
        let msg = decode_proto::<GetPriceBandResponse>(payload)?;
        super::price_band_from_response(&msg, symbol_id)
    }
}

#[cfg(feature = "orderbook")]
#[cfg_attr(docsrs, doc(cfg(feature = "orderbook")))]
/// Decode an `OrderBookDelta` publication. Its `ts` is the update's time,
/// `None` when the publication has none.
pub fn orderbook_delta_from_bytes(payload: &[u8]) -> Result<OrderBookDeltaUpdate> {
    let msg = decode_proto::<OrderBookDelta>(payload)?;
    Ok(OrderBookDeltaUpdate {
        symbol_id: msg.symbol_id,
        book_seq_start: msg.book_seq_start,
        book_seq_end: msg.book_seq_end,
        reset: msg.reset,
        bids: msg
            .bids
            .iter()
            .map(|l| PriceQtyPair {
                price_ticks: l.price_ticks,
                qty_scaled: l.qty_scaled,
            })
            .collect(),
        asks: msg
            .asks
            .iter()
            .map(|l| PriceQtyPair {
                price_ticks: l.price_ticks,
                qty_scaled: l.qty_scaled,
            })
            .collect(),
        ts: super::orderbook::book_time(&msg.ts),
    })
}

#[cfg(feature = "lifecycle")]
#[cfg_attr(docsrs, doc(cfg(feature = "lifecycle")))]
pub fn flow_summary_from_bytes(payload: &[u8]) -> Result<LifecycleFlowSummary> {
    let msg = decode_proto::<FlowSummaryView>(payload)?;
    flow_summary_message_from_proto(&msg)
}

#[cfg(feature = "lifecycle")]
#[cfg_attr(docsrs, doc(cfg(feature = "lifecycle")))]
/// A flow detail update: the flow's summary and the steps observed so far.
/// An update without its summary is an `Error::Realtime`; an amount or fee
/// past what [`crate::types::AssetAmount`] holds is an
/// `Error::ResponseContract`.
pub fn flow_detail_from_bytes(payload: &[u8]) -> Result<LifecycleFlowDetail> {
    let msg = decode_proto::<FlowDetailView>(payload)?;
    let summary = msg.summary.as_option().ok_or_else(|| {
        Error::realtime("proto decode: flow detail is missing summary".to_owned())
    })?;
    Ok(LifecycleFlowDetail {
        summary: flow_summary_message_from_proto(summary)?,
        observed_steps: super::lifecycle::observed_steps_from_proto("FlowDetail", &msg)?,
    })
}

pub fn account_identity_from_bytes(payload: &[u8]) -> Result<AccountIdentity> {
    let msg = decode_proto::<ProtoAccountIdentity>(payload)?;
    super::common::require_id("AccountIdentity", "account_id", msg.account_id)?;
    Ok(account_identity_from_proto(&msg))
}

pub fn candle_point_from_bytes(
    symbol_id: u32,
    timeframe: String,
    volume_scale: u32,
) -> impl Fn(&[u8]) -> Result<Candle> + Send + Sync + 'static {
    move |payload: &[u8]| {
        let point = decode_proto::<CandlePoint>(payload)?;
        candle_point_from_proto(&point, volume_scale, symbol_id, &timeframe)
    }
}

pub fn heatmap_live_bucket_from_bytes(payload: &[u8]) -> Result<ApiData> {
    let msg = decode_proto::<HeatmapLiveBucket>(payload)?;
    Ok(super::api_data_from_proto(&msg))
}

#[cfg(feature = "marketoverview")]
#[cfg_attr(docsrs, doc(cfg(feature = "marketoverview")))]
pub fn market_overview_batch_from_bytes(payload: &[u8]) -> Result<MarketOverviewList> {
    let msg = decode_proto::<MarketOverviewBatch>(payload)?;
    market_overview_batch_from_proto(&msg)
}

pub fn zipped_asset_supply_batch_from_bytes(
    payload: &[u8],
    scale_fn: impl Fn(u32) -> Option<u32>,
) -> Result<ZippedAssetSupplyBatch> {
    let msg = decode_proto::<ProtoZippedAssetSupplyBatch>(payload)?;
    zipped_asset_supply_batch_from_proto(&msg, scale_fn)
}

pub fn api_key_from_bytes(payload: &[u8]) -> Result<ApiKeySummary> {
    let msg = decode_proto::<ProtoApiKey>(payload)?;
    Ok(api_key_from_proto(&msg))
}

pub fn subaccount_from_bytes(payload: &[u8]) -> Result<SubAccount> {
    let msg = decode_proto::<Subaccount>(payload)?;
    super::sub_accounts::required_subaccount("Subaccount", &msg)
}

pub fn subaccount_policy_from_bytes(payload: &[u8]) -> Result<SubaccountPolicy> {
    let msg = decode_proto::<SubaccountPolicyView>(payload)?;
    super::policies::required_subaccount_policy("SubaccountPolicyView", Some(&msg))
}

pub fn api_policy_from_bytes(payload: &[u8]) -> Result<ApiPolicy> {
    let msg = decode_proto::<ApiPolicyView>(payload)?;
    super::policies::required_api_policy("ApiPolicyView", Some(&msg))
}

pub fn address_book_invalidation_from_bytes(payload: &[u8]) -> Result<AddressBookViewInvalidation> {
    let msg = decode_proto::<AddressBookViewInvalidated>(payload)?;
    Ok(address_book_invalidation_from_proto(&msg))
}

#[cfg(feature = "privatews")]
#[cfg_attr(docsrs, doc(cfg(feature = "privatews")))]
/// Decode one private order stream unit with the same order decoder the
/// order reads use.
pub fn orders_unit_from_proto(msg: &ProtoUnit) -> Result<OrdersUnit> {
    Ok(OrdersUnit {
        orders: msg
            .orders
            .iter()
            .map(order_from_proto)
            .collect::<Result<Vec<_>>>()?,
        removed_order_ids: msg
            .removed_order_ids
            .iter()
            .map(|id| pid::text(f::unit::REMOVED_ORDER_IDS, *id))
            .collect(),
        events: msg
            .events
            .iter()
            .filter_map(|event| event.kind.as_ref())
            .map(order_unit_event_from_proto)
            .collect::<Result<Vec<_>>>()?,
    })
}

#[cfg(feature = "privatews")]
#[cfg_attr(docsrs, doc(cfg(feature = "privatews")))]
/// Decode a private order stream `Unavailable` frame.
///
/// Only an `ORDER_UNAVAILABLE` report names orders. Every other reason,
/// including one this SDK does not know, covers the whole view, so its
/// `order_ids` are empty whatever IDs the frame carries.
pub fn orders_stale_from_proto(msg: &ProtoUnavailable) -> OrdersStale {
    let reason = msg.reason.as_known();
    OrdersStale {
        stale: true,
        reason: match reason {
            Some(UnavailableReason::UNAVAILABLE_REASON_UNSPECIFIED) => String::new(),
            _ => lowercase_enum_label(msg.reason),
        },
        order_ids: if reason == Some(UnavailableReason::ORDER_UNAVAILABLE) {
            msg.order_ids
                .iter()
                .map(|id| pid::text(f::unavailable::ORDER_IDS, *id))
                .collect()
        } else {
            Vec::new()
        },
    }
}

#[cfg(feature = "privatews")]
fn order_unit_event_from_proto(kind: &unit_event::Kind) -> Result<OrderUnitEvent> {
    Ok(match kind {
        unit_event::Kind::Order(event) => OrderUnitEvent::Order(OrderStreamEvent {
            order_id: pid::text(f::order_event::ORDER_ID, event.order_id),
            version: event.version,
            kind: lowercase_enum_label(event.kind),
            reject_reason: order_reject_reason(event.reject_reason),
            cancel_reason: order_cancel_reason(event.cancel_reason),
            replacement_order_id: optional_public_id(
                f::order_event::REPLACEMENT_ORDER_ID,
                event.replacement_order_id,
            ),
            fill: event
                .fill
                .as_option()
                .map(|fill| {
                    Ok::<_, crate::errors::Error>(OrderFill {
                        match_id: if fill.match_id == 0 {
                            String::new()
                        } else {
                            fill.match_id.to_string()
                        },
                        ordinal: fill.ordinal,
                        role: lowercase_enum_label(fill.role),
                        qty: decode_qty_scaled(
                            fill.qty_scaled,
                            None,
                            None,
                            None,
                            "OrderEvent.fill.qty_scaled",
                        )?,
                        price: decode_price_ticks(fill.price_ticks, None),
                    })
                })
                .transpose()?,
            side: match event.side.as_known() {
                Some(crate::proto::orders::v1::Side::SIDE_UNSPECIFIED) => String::new(),
                _ => lowercase_enum_label(event.side),
            },
            cumulative_qty: if event.cumulative_qty_scaled == 0 {
                None
            } else {
                decode_qty_scaled(
                    event.cumulative_qty_scaled,
                    None,
                    None,
                    None,
                    "OrderEvent.cumulative_qty_scaled",
                )?
            },
        }),
        unit_event::Kind::Outcome(outcome) => OrderUnitEvent::Outcome(OrderCommandOutcome {
            kind: lowercase_enum_label(outcome.kind),
            order_id: optional_public_id(f::command_outcome::ORDER_ID, outcome.order_id),
            new_order_id: optional_public_id(
                f::command_outcome::NEW_ORDER_ID,
                outcome.new_order_id,
            ),
            client_order_id: outcome.client_order_id.clone(),
            reason: match outcome.reason.as_known() {
                Some(OrderErrorCode::ERROR_CODE_UNSPECIFIED) => String::new(),
                Some(code) => order_error_code_label(code),
                None => format!("UNKNOWN({})", outcome.reason.to_i32()),
            },
        }),
    })
}

#[cfg(feature = "privatews")]
fn optional_public_id(kind: IdKind, id: u64) -> Option<String> {
    pid::optional_text(kind, Some(id))
}

#[cfg(feature = "privatews")]
fn lowercase_enum_label<E: Enumeration>(value: buffa::EnumValue<E>) -> String {
    value
        .as_known()
        .map(|known| known.proto_name().to_ascii_lowercase())
        .unwrap_or_else(|| format!("UNKNOWN({})", value.to_i32()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::public_id::{IdKind, test_id as pid};

    #[test]
    fn orders_unit_refuses_a_negative_fill_quantity() {
        use crate::proto::orders::v1::Fill;
        use crate::proto::privatews::v1::{OrderEvent, UnitEvent, order_event};

        let unit = ProtoUnit {
            events: vec![UnitEvent {
                kind: Some(
                    OrderEvent {
                        order_id: 42,
                        kind: order_event::Kind::FILLED.into(),
                        fill: buffa::MessageField::some(Fill {
                            match_id: 900,
                            qty_scaled: -5,
                            price_ticks: 2_420_000_000_000,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }
                    .into(),
                ),
                ..Default::default()
            }],
            ..Default::default()
        };
        match orders_unit_from_proto(&unit) {
            Err(crate::Error::ResponseContract { context, message }) => assert_eq!(
                (context.as_str(), message.as_str()),
                ("OrderEvent.fill.qty_scaled", "negative quantity -5")
            ),
            other => panic!("want Error::ResponseContract, got {other:?}"),
        }
    }

    /// A fill's role reads as the contract names it, `auction` included: an
    /// auction fill is neither a maker's nor a taker's.
    #[test]
    fn an_order_events_fill_reads_its_role() {
        use crate::proto::orders::v1::{Fill, fill};
        use crate::proto::privatews::v1::{OrderEvent, UnitEvent, order_event};

        for (role, label) in [
            (fill::Role::MAKER, "maker"),
            (fill::Role::TAKER, "taker"),
            (fill::Role::AUCTION, "auction"),
        ] {
            let unit = ProtoUnit {
                events: vec![UnitEvent {
                    kind: Some(
                        OrderEvent {
                            order_id: 42,
                            kind: order_event::Kind::FILLED.into(),
                            fill: buffa::MessageField::some(Fill {
                                match_id: 900,
                                role: role.into(),
                                qty_scaled: 5,
                                price_ticks: 2_420_000_000_000,
                                ..Default::default()
                            }),
                            ..Default::default()
                        }
                        .into(),
                    ),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let decoded = orders_unit_from_proto(&unit).expect("decode");
            match decoded.events.as_slice() {
                [OrderUnitEvent::Order(event)] => {
                    assert_eq!(event.fill.as_ref().map(|f| f.role.as_str()), Some(label));
                }
                other => panic!("want one order event, got {other:?}"),
            }
        }
    }

    /// An update's timestamp is kept to the precision `SystemTime` holds when
    /// sent, and is `None` when the server sends none.
    #[test]
    fn orderbook_delta_maps_the_update_timestamp_or_none() {
        use buffa::Message as _;
        use buffa_types::google::protobuf::Timestamp;
        use std::time::{Duration, UNIX_EPOCH};
        let read = |ts: buffa::MessageField<Timestamp>| {
            let payload = OrderBookDelta {
                symbol_id: 1,
                book_seq_start: 7,
                book_seq_end: 8,
                ts,
                ..Default::default()
            }
            .encode_to_vec();
            orderbook_delta_from_bytes(&payload).unwrap().ts
        };
        assert_eq!(
            read(buffa::MessageField::some(Timestamp {
                seconds: 1_795_113_634,
                nanos: 123_456_789,
                ..Default::default()
            })),
            Some(UNIX_EPOCH + Duration::new(1_795_113_634, 123_456_789))
        );
        assert_eq!(read(buffa::MessageField::none()), None);
    }
    use crate::proto::orders::v1::Order as ProtoOrder;
    use crate::proto::orders::v1::{OrderStatus, OrderType, Side, TimeInForce};

    #[test]
    fn orders_stale_keeps_reason_and_order_ids() {
        let cases = [
            (
                UnavailableReason::UNAVAILABLE_REASON_UNSPECIFIED.into(),
                vec![],
                "",
                vec![],
            ),
            (
                UnavailableReason::VIEW_BEHIND.into(),
                vec![],
                "view_behind",
                vec![],
            ),
            (
                UnavailableReason::ORDER_UNAVAILABLE.into(),
                vec![5, 9],
                "order_unavailable",
                vec![pid(IdKind::Order, 5), pid(IdKind::Order, 9)],
            ),
            (buffa::EnumValue::from(77), vec![], "UNKNOWN(77)", vec![]),
        ];
        for (reason, ids, want_reason, want_ids) in cases {
            let stale = orders_stale_from_proto(&ProtoUnavailable {
                reason,
                order_ids: ids,
                ..Default::default()
            });
            assert_eq!(
                stale,
                OrdersStale {
                    stale: true,
                    reason: want_reason.into(),
                    order_ids: want_ids,
                }
            );
        }
    }

    #[test]
    fn orders_stale_names_orders_only_for_order_unavailable() {
        // Every other reason covers the whole view, whatever IDs the frame carries.
        let whole_view = [
            (UnavailableReason::UNAVAILABLE_REASON_UNSPECIFIED.into(), ""),
            (UnavailableReason::VIEW_BEHIND.into(), "view_behind"),
            (UnavailableReason::NOT_READY.into(), "not_ready"),
            (UnavailableReason::FAILOVER.into(), "failover"),
            (
                UnavailableReason::BOUNDARY_UNAVAILABLE.into(),
                "boundary_unavailable",
            ),
            (buffa::EnumValue::from(999_999), "UNKNOWN(999999)"),
        ];
        for (reason, want_reason) in whole_view {
            let stale = orders_stale_from_proto(&ProtoUnavailable {
                reason,
                order_ids: vec![5, 9],
                ..Default::default()
            });
            assert_eq!(
                stale,
                OrdersStale {
                    stale: true,
                    reason: want_reason.into(),
                    order_ids: Vec::new(),
                },
                "{want_reason:?}"
            );
        }
    }

    #[test]
    fn orders_unit_decodes_orders_removals_and_events() {
        use crate::proto::orders::v1::ErrorCode;
        use crate::proto::orders::v1::{Fill, fill};
        use crate::proto::privatews::v1::{
            CommandOutcome, OrderEvent, UnitEvent, command_outcome, order_event,
        };

        let unit = ProtoUnit {
            next_cursor: "c2".into(),
            orders: vec![ProtoOrder {
                order_id: 42,
                symbol_id: 3,
                client_order_id: "coid".into(),
                side: Side::Buy.into(),
                status: OrderStatus::Working.into(),
                order_type: OrderType::Limit.into(),
                time_in_force: TimeInForce::Gtc.into(),
                price_ticks: 2_420_000_000_000,
                version: 2,
                ..Default::default()
            }],
            removed_order_ids: vec![7],
            events: vec![
                UnitEvent {
                    kind: Some(
                        OrderEvent {
                            order_id: 42,
                            version: 2,
                            kind: order_event::Kind::FILLED.into(),
                            fill: buffa::MessageField::some(Fill {
                                match_id: 900,
                                ordinal: 1,
                                role: fill::Role::MAKER.into(),
                                qty_scaled: 231_500,
                                price_ticks: 2_420_000_000_000,
                                ..Default::default()
                            }),
                            side: crate::proto::orders::v1::Side::SELL.into(),
                            cumulative_qty_scaled: 500_000,
                            ..Default::default()
                        }
                        .into(),
                    ),
                    ..Default::default()
                },
                UnitEvent {
                    kind: Some(
                        CommandOutcome {
                            kind: command_outcome::Kind::CANCEL_REJECTED.into(),
                            order_id: 8,
                            client_order_id: "late".into(),
                            reason: ErrorCode::ERROR_CODE_ORDER_UNKNOWN.into(),
                            ..Default::default()
                        }
                        .into(),
                    ),
                    ..Default::default()
                },
                // A future event kind is skipped.
                UnitEvent::default(),
            ],
            ..Default::default()
        };
        let decoded = orders_unit_from_proto(&unit).expect("decode");
        assert_eq!(decoded.orders.len(), 1);
        let order = &decoded.orders[0];
        assert_eq!(order, &order_from_proto(&unit.orders[0]).unwrap());
        assert_eq!(order.order_id, pid(IdKind::Order, 42));
        assert_eq!(order.side.as_deref(), Some("buy"));
        assert_eq!(order.status, "working");
        assert_eq!(order.price.as_ref().unwrap().format(), "2420");
        assert_eq!(decoded.removed_order_ids, vec![pid(IdKind::Order, 7)]);
        assert_eq!(
            decoded.events,
            vec![
                OrderUnitEvent::Order(OrderStreamEvent {
                    order_id: pid(IdKind::Order, 42),
                    version: 2,
                    kind: "filled".into(),
                    reject_reason: None,
                    cancel_reason: None,
                    replacement_order_id: None,
                    fill: Some(OrderFill {
                        match_id: "900".into(),
                        ordinal: 1,
                        role: "maker".into(),
                        qty: decode_qty_scaled(231_500, None, None, None, "test").unwrap(),
                        price: decode_price_ticks(2_420_000_000_000, None),
                    }),
                    side: "sell".into(),
                    cumulative_qty: decode_qty_scaled(500_000, None, None, None, "test").unwrap(),
                }),
                OrderUnitEvent::Outcome(OrderCommandOutcome {
                    kind: "cancel_rejected".into(),
                    order_id: Some(pid(IdKind::Order, 8)),
                    new_order_id: None,
                    client_order_id: "late".into(),
                    reason: "order_unknown".into(),
                }),
            ]
        );
    }

    #[test]
    fn api_policy_from_bytes_round_trip() {
        use crate::proto::auth::v1::ApiPolicyView;

        let msg = ApiPolicyView {
            id: 9,
            name: "bots".into(),
            description: "api key policy".into(),
            revision: 4,
            ..Default::default()
        };
        let bytes = msg.encode_to_vec();
        let policy = api_policy_from_bytes(&bytes).expect("decode");
        assert_eq!(policy.policy_id, pid(IdKind::Policy, 9));
        assert_eq!(policy.name, "bots");
        assert_eq!(policy.revision, 4);
    }

    #[test]
    fn subaccount_policy_from_bytes_round_trip() {
        use crate::proto::auth::v1::SubaccountPolicyView;

        let msg = SubaccountPolicyView {
            id: 7,
            name: "trader".into(),
            revision: 3,
            ..Default::default()
        };
        let bytes = msg.encode_to_vec();
        let policy = subaccount_policy_from_bytes(&bytes).expect("decode");
        assert_eq!(policy.policy_id, pid(IdKind::Policy, 7));
        assert_eq!(policy.name, "trader");
        assert_eq!(policy.revision, 3);
    }

    /// Both policy streams keep a template's flag and a copy's lineage, the
    /// template and its revision; one without the other breaks the contract.
    #[test]
    fn policy_streams_keep_and_check_template_lineage() {
        use crate::models::PolicyTemplateSource;
        use crate::proto::auth::v1::{ApiPolicyView, SubaccountPolicyView};

        let copy = PolicyTemplateSource {
            template_id: pid(IdKind::Policy, 60),
            template_revision: 3,
        };
        let api = |is_template, source_template_id, source_template_revision| {
            api_policy_from_bytes(
                &ApiPolicyView {
                    id: 9,
                    is_template,
                    source_template_id,
                    source_template_revision,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
        };
        let sub = |is_template, source_template_id, source_template_revision| {
            subaccount_policy_from_bytes(
                &SubaccountPolicyView {
                    id: 7,
                    is_template,
                    source_template_id,
                    source_template_revision,
                    ..Default::default()
                }
                .encode_to_vec(),
            )
        };

        let api_copy = api(false, 60, 3).unwrap();
        assert_eq!(api_copy.source_template, Some(copy.clone()));
        assert!(!api_copy.is_template);
        let api_template = api(true, 0, 0).unwrap();
        assert!(api_template.is_template);
        assert_eq!(api_template.source_template, None);
        let sub_copy = sub(false, 60, 3).unwrap();
        assert_eq!(sub_copy.source_template, Some(copy));
        assert!(sub(true, 0, 0).unwrap().is_template);
        assert_eq!(sub(false, 0, 0).unwrap().source_template, None);

        for (id, revision) in [(60, 0), (0, 3)] {
            assert!(
                matches!(
                    api(false, id, revision),
                    Err(Error::ResponseContract { .. })
                ),
                "api {id}/{revision}"
            );
            assert!(
                matches!(
                    sub(false, id, revision),
                    Err(Error::ResponseContract { .. })
                ),
                "sub {id}/{revision}"
            );
        }
    }

    #[test]
    fn order_events_carry_reject_and_cancel_reasons() {
        use crate::proto::orders::v1::{CancelReason, ErrorCode};
        use crate::proto::privatews::v1::{OrderEvent, UnitEvent, order_event};

        let event = |order_id: u64, kind: order_event::Kind, edit: fn(&mut OrderEvent)| {
            let mut event = OrderEvent {
                order_id,
                kind: kind.into(),
                ..Default::default()
            };
            edit(&mut event);
            UnitEvent {
                kind: Some(event.into()),
                ..Default::default()
            }
        };
        let unit = ProtoUnit {
            events: vec![
                event(1, order_event::Kind::REJECTED, |e| {
                    e.reject_reason = ErrorCode::ERROR_CODE_POST_ONLY_CROSS.into();
                }),
                event(7, order_event::Kind::REJECTED, |e| {
                    e.reject_reason = buffa::EnumValue::from(997);
                }),
                event(2, order_event::Kind::CANCELED, |e| {
                    e.cancel_reason = CancelReason::CANCEL_REASON_USER_REQUEST.into();
                }),
                // The order a replace ended, then the successor it installed.
                event(3, order_event::Kind::REPLACED, |e| {
                    e.cancel_reason = CancelReason::CANCEL_REASON_REPLACED.into();
                    e.replacement_order_id = 4;
                }),
                event(4, order_event::Kind::REPLACED, |_| {}),
                event(5, order_event::Kind::ACCEPTED, |_| {}),
                event(6, order_event::Kind::CANCELED, |e| {
                    e.cancel_reason = buffa::EnumValue::from(999);
                }),
                event(8, order_event::Kind::CANCELED, |e| {
                    e.cancel_reason = CancelReason::CANCEL_REASON_MARKET_HALTED.into();
                }),
                event(9, order_event::Kind::CANCELED, |e| {
                    e.cancel_reason = CancelReason::CANCEL_REASON_ATTACHED_EXIT_FIRED.into();
                }),
            ],
            ..Default::default()
        };
        let decoded = orders_unit_from_proto(&unit).expect("decode");
        let reasons: Vec<(String, Option<String>, Option<String>)> = decoded
            .events
            .iter()
            .map(|event| match event {
                OrderUnitEvent::Order(order) => (
                    order.kind.clone(),
                    order.reject_reason.clone(),
                    order.cancel_reason.clone(),
                ),
                OrderUnitEvent::Outcome(_) => panic!("unexpected outcome"),
            })
            .collect();
        let some = |value: &str| Some(value.to_owned());
        let want = vec![
            ("rejected".to_owned(), some("post_only_cross"), None),
            ("rejected".to_owned(), some("UNKNOWN_ERROR_CODE(997)"), None),
            ("canceled".to_owned(), None, some("user_request")),
            ("replaced".to_owned(), None, some("replaced")),
            ("replaced".to_owned(), None, None),
            ("accepted".to_owned(), None, None),
            ("canceled".to_owned(), None, some("UNKNOWN(999)")),
            ("canceled".to_owned(), None, some("market_halted")),
            ("canceled".to_owned(), None, some("attached_exit_fired")),
        ];
        assert_eq!(reasons, want);
    }

    #[test]
    fn market_trade_batch_from_bytes_maps_side() {
        let msg = MarketTradeBatch {
            events: vec![crate::proto::marketdata::v1::MarketTrade {
                symbol_id: 1,
                first_trade_id: 99,
                last_trade_id: 99,
                aggressor_side: crate::proto::marketdata::v1::market_trade::AggressorSide::BUY
                    .into(),
                trade_type: crate::proto::marketdata::v1::market_trade::TradeType::CONTINUOUS
                    .into(),
                price_ticks: 100,
                qty_scaled: 5,
                ts_ns: 123,
                ..Default::default()
            }],
            ..Default::default()
        };
        let bytes = msg.encode_to_vec();
        let trades = market_trade_batch_from_bytes(6)(&bytes).expect("decode");
        let trade = trades[0].as_ref().expect("trade");
        assert_eq!(trade.last_trade_id, 99);
        assert_eq!(trade.aggressor_side, "buy");
        assert_eq!(
            trade.qty.as_ref().unwrap().format(None).unwrap(),
            "0.000005"
        );
    }

    // A live candle update is `false` while its bucket is open and `true` on
    // the bucket's terminal update.
    #[test]
    fn live_candle_keeps_whether_its_bucket_is_closed() {
        let decode = candle_point_from_bytes(1, "1m".into(), 8);
        for is_closed in [false, true] {
            let point = CandlePoint {
                ts_sec: 60,
                close: 1_000_000_000,
                volume: 100_000_000,
                is_closed,
                ..Default::default()
            };
            let candle = decode(&point.encode_to_vec()).expect("decode");
            assert_eq!(candle.is_closed, is_closed);
            assert_eq!((candle.ts_sec, candle.close.as_str()), (60, "1"));
        }
    }

    #[test]
    fn flow_detail_without_required_summary_fails_closed() {
        let msg = FlowDetailView {
            from_live_state: true,
            ..Default::default()
        };
        let error = flow_detail_from_bytes(&msg.encode_to_vec())
            .expect_err("missing flow summary must not become an empty success");
        assert!(error.to_string().contains("missing summary"));
    }
}
