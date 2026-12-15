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
    // An empty reply is the transport's (a default answer); the decimal "0"
    // is an ID the contract does not allow.
    match internal_transfer_from_proto(&reply("")) {
        Err(err @ Error::Transport { .. }) => {
            assert!(err.to_string().contains("transfer_id"), "{err}")
        }
        other => panic!("\"\": want Error::Transport, got {other:?}"),
    }
    assert_missing(
        "\"0\"",
        "transfer_id",
        internal_transfer_from_proto(&reply("0")),
    );
    assert_eq!(
        internal_transfer_from_proto(&reply("77001"))
            .unwrap()
            .transfer_id,
        "xfr_Ptc"
    );
}

#[test]
fn an_accepted_batch_cancel_item_names_its_order() {
    use crate::proto::orders::v1::{
        BatchCancelOrdersResponse, BatchCancelResultItem, batch_cancel_result_item::Status,
    };
    let reply = |status: Status, order_id| BatchCancelOrdersResponse {
        results: vec![BatchCancelResultItem {
            status: status.into(),
            order_id,
            client_order_id: "c1".into(),
            ..Default::default()
        }],
        accepted_count: u32::from(status == Status::Accepted),
        rejected_count: u32::from(status == Status::Rejected),
        ..Default::default()
    };
    assert_missing(
        "accepted order 0",
        "order_id",
        batch_cancel_from_proto(&reply(Status::Accepted, 0)),
    );
    // A rejection the server could not resolve to an order stays empty.
    let rejected = batch_cancel_from_proto(&reply(Status::Rejected, 0)).unwrap();
    assert_eq!(rejected.results[0].order_id, "");
    let accepted = batch_cancel_from_proto(&reply(Status::Accepted, 9)).unwrap();
    assert_eq!(accepted.results[0].order_id, "ord_A");
}

#[test]
fn a_replaced_batch_replace_item_names_its_successor() {
    use crate::proto::orders::v1::{
        BatchReplaceAdmissionItem, BatchReplaceAdmissionStatus, BatchReplaceItemAdmissionStatus,
        BatchReplaceOrdersResponse, BatchReplacePhase, BatchReplaceStatusItem,
        GetBatchReplaceStatusResponse, ModifyActionTaken,
    };
    let admission = |action: ModifyActionTaken, replacement| BatchReplaceOrdersResponse {
        batch_request_id: 4,
        status: BatchReplaceAdmissionStatus::BATCH_REPLACE_ADMISSION_STATUS_ADMITTED.into(),
        results: vec![BatchReplaceAdmissionItem {
            status: BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_ADMITTED
                .into(),
            old_order_id: 7,
            replacement_order_id: replacement,
            action_taken: action.into(),
            ..Default::default()
        }],
        accepted_count: 1,
        ..Default::default()
    };
    assert_missing(
        "admitted replaced without successor",
        "replacement_order_id",
        batch_replace_from_proto(&admission(ModifyActionTaken::REPLACED, 0)),
    );
    // An amended order keeps its ID: it has no successor.
    let amended = batch_replace_from_proto(&admission(ModifyActionTaken::AMENDED, 0)).unwrap();
    assert_eq!(amended.results[0].replacement_order_id, "");
    let replaced = batch_replace_from_proto(&admission(ModifyActionTaken::REPLACED, 9)).unwrap();
    assert_eq!(replaced.results[0].replacement_order_id, "ord_A");

    let status = |phase: BatchReplacePhase, action: ModifyActionTaken, replacement| {
        GetBatchReplaceStatusResponse {
            batch_request_id: 4,
            admission_status: BatchReplaceAdmissionStatus::BATCH_REPLACE_ADMISSION_STATUS_ADMITTED
                .into(),
            items: vec![BatchReplaceStatusItem {
                phase: phase.into(),
                old_order_id: 7,
                replacement_order_id: replacement,
                action_taken: action.into(),
                ..Default::default()
            }],
            accepted_count: 1,
            ..Default::default()
        }
    };
    for phase in [
        BatchReplacePhase::BATCH_REPLACE_PHASE_ADMITTED,
        BatchReplacePhase::BATCH_REPLACE_PHASE_WORKING,
    ] {
        assert_missing(
            &format!("{phase:?} replaced without successor"),
            "replacement_order_id",
            batch_replace_status_from_proto(&status(phase, ModifyActionTaken::REPLACED, 0)),
        );
        let amended =
            batch_replace_status_from_proto(&status(phase, ModifyActionTaken::AMENDED, 0)).unwrap();
        assert_eq!(amended.items[0].replacement_order_id, "", "{phase:?}");
    }
}

#[test]
fn a_publication_without_its_id_is_refused_as_a_read_is() {
    use crate::proto::auth::v1::{
        AccountIdentity, ApiPolicyView, Subaccount, SubaccountPolicyView,
    };
    use crate::proto::orders::v1::{OrderLineage, UserTrade, UserTradeBatch};
    use crate::proto::triggers::v1::Trigger;

    assert_missing(
        "trigger 0",
        "trigger_id",
        trigger_from_bytes(
            &Trigger {
                symbol_id: 1,
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    );
    assert_missing(
        "sub-account 0",
        "id",
        subaccount_from_bytes(
            &Subaccount {
                label: "desk".into(),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    );
    assert_missing(
        "identity of account 0",
        "account_id",
        account_identity_from_bytes(
            &AccountIdentity {
                username: "alice".into(),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    );
    assert_missing(
        "sub-account policy 0",
        "policy id",
        subaccount_policy_from_bytes(
            &SubaccountPolicyView {
                name: "p".into(),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    );
    assert_missing(
        "API policy 0",
        "policy id",
        api_policy_from_bytes(
            &ApiPolicyView {
                name: "p".into(),
                ..Default::default()
            }
            .encode_to_vec(),
        ),
    );
    let trades = UserTradeBatch {
        events: vec![UserTrade {
            match_id: 1,
            order_id: 9,
            symbol_id: 1,
            lineage: Some(OrderLineage::default()).into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let got = user_trade_batch_from_bytes(&trades.encode_to_vec()).unwrap();
    assert_missing(
        "trade lineage 0",
        "lineage.id",
        got.into_iter().next().unwrap(),
    );
}

#[test]
fn a_balance_update_transfer_without_its_id_is_refused() {
    use crate::proto::ledger::read::v1::{BalanceUpdate, TransferRow};
    let update = |transfer_id: &str| BalanceUpdate {
        transfers: vec![TransferRow {
            asset_id: 2,
            transfer_id: transfer_id.into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    for id in ["", "0"] {
        assert_missing(
            id,
            "transfer_id",
            balance_update_from_bytes(&update(id).encode_to_vec()),
        );
    }
    let got = balance_update_from_bytes(&update("77001").encode_to_vec()).unwrap();
    assert_eq!(got.transfers[0].transfer_id, "xfr_Ptc");
}

#[test]
fn a_claimed_reward_transfer_names_its_transfer() {
    use crate::proto::claims::v1::{ClaimCampaign, ClaimDailyRewardResponse, DailyClaimTransfer};
    let claim = |transfer_id: &str| ClaimDailyRewardResponse {
        claim_id: "dcl_1".into(),
        campaign: ClaimCampaign {
            campaign_id: "campaign-1".into(),
            ..Default::default()
        }
        .into(),
        transfers: vec![DailyClaimTransfer {
            asset_id: 1,
            transfer_id: transfer_id.into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    for id in ["", "0"] {
        assert_missing(id, "transfer_id", daily_claim_from_proto(&claim(id)));
    }
    let got = daily_claim_from_proto(&claim("77001")).unwrap();
    assert_eq!(got.transfers[0].transfer_id, "xfr_Ptc");
}

/// An order's settlement leg names its ledger transfer: `tx_id` equals the
/// transfer row's ID, so an empty one, or the decimal `"0"`, is missing.
#[test]
fn an_order_settlement_leg_names_its_transfer() {
    use crate::proto::orders::v1::{
        GetOrderResponse, GetUserTradesResponse, Order as ProtoOrder, OrderTransfer,
    };
    let leg = |tx_id: &str| OrderTransfer {
        asset_id: 2,
        tx_id: tx_id.into(),
        ..Default::default()
    };
    let order = |tx_id: &str| GetOrderResponse {
        order: Some(ProtoOrder {
            order_id: 9,
            symbol_id: 1,
            ..Default::default()
        })
        .into(),
        transfers: vec![leg(tx_id)],
        ..Default::default()
    };
    let trades = |tx_id: &str| GetUserTradesResponse {
        transfers: vec![leg(tx_id)],
        ..Default::default()
    };
    for id in ["", "0"] {
        assert_missing(id, "tx_id", get_order_from_proto(&order(id)));
        assert_missing(id, "tx_id", user_trades_list_from_proto(&trades(id)));
    }
    let got = get_order_from_proto(&order("77001")).unwrap();
    assert_eq!(got.transfers[0].tx_id, "xfr_Ptc");
    let got = user_trades_list_from_proto(&trades("77001")).unwrap();
    assert_eq!(got.transfers[0].tx_id, "xfr_Ptc");
}

/// An admitted batch replace item names the order it modifies in every
/// phase after admission, and a replaced one its successor, a terminal one
/// included: only a rejected item, or an amended order's successor, has
/// none.
#[test]
fn an_admitted_batch_replace_item_names_its_orders_in_every_phase() {
    use crate::proto::orders::v1::{
        BatchReplaceAdmissionItem, BatchReplaceAdmissionStatus, BatchReplaceItemAdmissionStatus,
        BatchReplaceOrdersResponse, BatchReplacePhase, BatchReplaceStatusItem,
        GetBatchReplaceStatusResponse, ModifyActionTaken,
    };
    use ModifyActionTaken::{AMENDED, REPLACED};
    let status = |phase: BatchReplacePhase, action: ModifyActionTaken, old, replacement| {
        let rejected = phase == BatchReplacePhase::BATCH_REPLACE_PHASE_REJECTED;
        GetBatchReplaceStatusResponse {
            batch_request_id: 4,
            admission_status: BatchReplaceAdmissionStatus::BATCH_REPLACE_ADMISSION_STATUS_ADMITTED
                .into(),
            items: vec![BatchReplaceStatusItem {
                phase: phase.into(),
                old_order_id: old,
                replacement_order_id: replacement,
                action_taken: action.into(),
                ..Default::default()
            }],
            accepted_count: u32::from(!rejected),
            rejected_count: u32::from(rejected),
            ..Default::default()
        }
    };
    for phase in [
        BatchReplacePhase::BATCH_REPLACE_PHASE_ADMITTED,
        BatchReplacePhase::BATCH_REPLACE_PHASE_WORKING,
        BatchReplacePhase::BATCH_REPLACE_PHASE_TERMINAL,
    ] {
        assert_missing(
            &format!("{phase:?} replaced without successor"),
            "replacement_order_id",
            batch_replace_status_from_proto(&status(phase, REPLACED, 7, 0)),
        );
        for (action, replacement) in [(AMENDED, 0), (REPLACED, 9)] {
            assert_missing(
                &format!("{phase:?} {action:?} without its order"),
                "old_order_id",
                batch_replace_status_from_proto(&status(phase, action, 0, replacement)),
            );
        }
    }
    // The reviewed controls: a terminal amendment keeps its order, and a
    // terminal replacement names its successor.
    let amended = batch_replace_status_from_proto(&status(
        BatchReplacePhase::BATCH_REPLACE_PHASE_TERMINAL,
        AMENDED,
        7,
        0,
    ))
    .unwrap();
    assert_eq!(
        (
            amended.items[0].old_order_id.as_str(),
            amended.items[0].replacement_order_id.as_str()
        ),
        ("ord_8", "")
    );
    let replaced = batch_replace_status_from_proto(&status(
        BatchReplacePhase::BATCH_REPLACE_PHASE_TERMINAL,
        REPLACED,
        7,
        9,
    ))
    .unwrap();
    assert_eq!(
        (
            replaced.items[0].old_order_id.as_str(),
            replaced.items[0].replacement_order_id.as_str()
        ),
        ("ord_8", "ord_A")
    );
    // A rejected item may name neither.
    let rejected = batch_replace_status_from_proto(&status(
        BatchReplacePhase::BATCH_REPLACE_PHASE_REJECTED,
        ModifyActionTaken::MODIFY_ACTION_UNSPECIFIED,
        0,
        0,
    ))
    .unwrap();
    assert_eq!(rejected.items[0].old_order_id, "");

    let admission = |item_status: BatchReplaceItemAdmissionStatus, old| {
        let rejected = item_status
            == BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_REJECTED;
        BatchReplaceOrdersResponse {
            batch_request_id: 4,
            status: BatchReplaceAdmissionStatus::BATCH_REPLACE_ADMISSION_STATUS_ADMITTED.into(),
            results: vec![BatchReplaceAdmissionItem {
                status: item_status.into(),
                old_order_id: old,
                action_taken: AMENDED.into(),
                ..Default::default()
            }],
            accepted_count: u32::from(!rejected),
            rejected_count: u32::from(rejected),
            ..Default::default()
        }
    };
    assert_missing(
        "admitted without its order",
        "old_order_id",
        batch_replace_from_proto(&admission(
            BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_ADMITTED,
            0,
        )),
    );
    let rejected = batch_replace_from_proto(&admission(
        BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_REJECTED,
        0,
    ))
    .unwrap();
    assert_eq!(rejected.results[0].old_order_id, "");
}
