//! A required ID the wire leaves unset is missing however the SDK writes it:
//! a 128-bit ID sent as the decimal `"0"`, written as nothing, is refused
//! with `Error::ResponseContract` like an empty one, and so is an order,
//! trade or trigger event a stream names by ID 0.

use super::*;
use crate::errors::{Error, Result};
use buffa::Message as _;

fn assert_missing<T: std::fmt::Debug>(name: &str, field: &str, result: Result<T>) {
    match result {
        Err(Error::ResponseContract { message, .. }) => {
            assert!(message.contains(field), "{name}: {message}")
        }
        other => panic!("{name}: want Error::ResponseContract, got {other:?}"),
    }
}

#[test]
fn a_listed_transfer_without_its_id_is_refused() {
    use crate::proto::ledger::read::v1::{ListTransfersResponse, TransferRow};
    let list = |transfer_id: &str| ListTransfersResponse {
        transfers: vec![TransferRow {
            asset_id: 2,
            transfer_id: transfer_id.into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    for id in ["", "0"] {
        assert_missing(id, "transfer_id", transfers_list_from_proto(&list(id)));
    }
    let listed = transfers_list_from_proto(&list("77001")).unwrap();
    assert_eq!(listed.transfers[0].transfer_id, "xfr_Ptc");
}

#[test]
fn a_streamed_transfer_trade_or_trigger_event_without_its_id_is_refused() {
    use crate::proto::ledger::read::v1::{TransferRow, TransferRowBatch};
    use crate::proto::orders::v1::{UserTrade, UserTradeBatch};
    use crate::proto::triggers::v1::{TriggerEvent, TriggerEventBatch};

    let transfers = TransferRowBatch {
        events: ["", "0", "77001"]
            .into_iter()
            .map(|id| TransferRow {
                asset_id: 2,
                transfer_id: id.into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let got = ledger_transfer_batch_from_bytes(&transfers.encode_to_vec()).unwrap();
    let mut got = got.into_iter();
    assert_missing("transfer \"\"", "transfer_id", got.next().unwrap());
    assert_missing("transfer \"0\"", "transfer_id", got.next().unwrap());
    assert_eq!(got.next().unwrap().unwrap().transfer_id, "xfr_Ptc");

    let trades = UserTradeBatch {
        events: [0, 9]
            .into_iter()
            .map(|order_id| UserTrade {
                match_id: 1,
                order_id,
                symbol_id: 1,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let got = user_trade_batch_from_bytes(&trades.encode_to_vec()).unwrap();
    let mut got = got.into_iter();
    assert_missing("trade of order 0", "order_id", got.next().unwrap());
    assert_eq!(got.next().unwrap().unwrap().order_id, "ord_A");

    let events = TriggerEventBatch {
        events: [0, 9]
            .into_iter()
            .map(|trigger_id| TriggerEvent {
                trigger_id,
                symbol_id: 1,
                ts_ns: 1,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    let got = trigger_event_batch_from_bytes(&events.encode_to_vec()).unwrap();
    let mut got = got.into_iter();
    assert_missing("event of trigger 0", "trigger_id", got.next().unwrap());
    assert_eq!(got.next().unwrap().unwrap().trigger_id, "trg_A");
}

#[test]
fn an_internal_transfer_without_its_id_is_refused() {
    use crate::proto::transfer::v1::CreateInternalTransferResponse;
    let reply = |transfer_id: &str| CreateInternalTransferResponse {
        request_id: "req-1".into(),
        transfer_id: transfer_id.into(),
        asset_id: 2,
        ..Default::default()
    };
    for id in ["", "0"] {
        match internal_transfer_from_proto(&reply(id)) {
            Err(err) => assert!(err.to_string().contains("transfer_id"), "{id:?}: {err}"),
            Ok(got) => panic!("{id:?}: decoded {got:?}"),
        }
    }
    assert_eq!(
        internal_transfer_from_proto(&reply("77001"))
            .unwrap()
            .transfer_id,
        "xfr_Ptc"
    );
}
