//! Every flow detail read keeps the observed steps of the contract's
//! `chain.lifecycle.v1.FlowDetailView` next to its summary: each step's
//! asset, amount, fee, transaction, source, reason, votes and time, and the
//! activities behind it.

use super::*;
use crate::errors::Error;
use crate::models::{
    LifecycleFlowDetail, LifecycleFlowStep, LifecycleFlowStepActivity, ZipperReasonDetails,
};
use crate::proto::chain::lifecycle::v1::{
    FlowDetailView, FlowStepActivityView, FlowStepView, FlowSummaryView, GetAccountFlowResponse,
    GetFlowResponse, RequestFee,
};
use crate::proto::polyester::r#type::v1::U128;
use crate::types::{AssetAmount, QuantityDomain};
use buffa::Message;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A completed deposit's detail in the shape the API's JSON answer has: the
/// source, a validation step with its votes, the transfer that credited
/// Funding with the request fee, and the ledger settlement.
const DEPOSIT_JSON: &str = r#"{
 "summary": {"flowId": "flow_deposit", "flowKind": "KIND_DEPOSIT", "currentStep": "FLOW_STEP_SETTLEMENT", "isTerminal": true},
 "observedSteps": [
  {
   "sequence": 1,
   "step": "FLOW_STEP_SOURCE",
   "assetIds": {"zippedAssetId": 3, "unifiedAssetId": 1},
   "polyesterChainId": 2,
   "amountE18": {"lo": "5400000000000000000"},
   "milestoneTxRef": "0x00000000000000000000000000000000000000000000000000000000000000a1",
   "milestoneTxChainId": 2,
   "lifecycleSource": "SOURCE_RELAYER",
   "currentConfirmations": 1,
   "requiredConfirmations": 12,
   "occurredAtUnixMs": "1797188190157",
   "blockTimeMovingAverageMs": "12000"
  },
  {
   "sequence": 2,
   "step": "FLOW_STEP_VALIDATION",
   "assetIds": {"zippedAssetId": 3, "unifiedAssetId": 1},
   "polyesterChainId": 2,
   "amountE18": {"lo": "5400000000000000000"},
   "milestoneTxRef": "0x00000000000000000000000000000000000000000000000000000000000000b2",
   "milestoneTxChainId": 888168,
   "lifecycleSource": "SOURCE_POLYESTER_CHAIN",
   "approveCount": 3,
   "rejectCount": 1,
   "validatorCount": 4,
   "requiredApprovals": 3,
   "requiredRejections": 2,
   "occurredAtUnixMs": "1797188195000",
   "activities": [
    {
     "sequence": 1,
     "txRef": "0x00000000000000000000000000000000000000000000000000000000000000b1",
     "txChainId": 888168,
     "occurredAtUnixMs": "1797188192000",
     "lifecycleSource": "SOURCE_POLYESTER_CHAIN",
     "validatorCount": 4,
     "requiredApprovals": 3,
     "requiredRejections": 2,
     "amountE18": {"lo": "5400000000000000000"}
    },
    {
     "sequence": 2,
     "txRef": "0x00000000000000000000000000000000000000000000000000000000000000b2",
     "txChainId": 888168,
     "occurredAtUnixMs": "1797188195000",
     "lifecycleSource": "SOURCE_POLYESTER_CHAIN",
     "currentConfirmations": 2,
     "requiredConfirmations": 5,
     "approveCount": 3,
     "rejectCount": 1,
     "validatorCount": 4,
     "requiredApprovals": 3,
     "requiredRejections": 2,
     "amountE18": {"lo": "5400000000000000000"}
    }
   ]
  },
  {
   "sequence": 3,
   "step": "FLOW_STEP_TRANSFER",
   "assetIds": {"zippedAssetId": 3, "unifiedAssetId": 1},
   "polyesterChainId": 2,
   "amountE18": {"lo": "4680000000000000000"},
   "requestFee": {
    "assetIds": {"zippedAssetId": 3, "unifiedAssetId": 1},
    "amountE18": {"lo": "720000000000000000"},
    "recipientAddress": "0x00000000000000000000000000000000000000f1",
    "status": "REQUEST_FEE_STATUS_SETTLED"
   },
   "milestoneTxRef": "0x00000000000000000000000000000000000000000000000000000000000000c1",
   "milestoneTxChainId": 888168,
   "lifecycleSource": "SOURCE_POLYESTER_CHAIN",
   "occurredAtUnixMs": "1797188199000",
   "activities": [
    {
     "sequence": 1,
     "txRef": "0x00000000000000000000000000000000000000000000000000000000000000c1",
     "txChainId": 888168,
     "occurredAtUnixMs": "1797188199000",
     "lifecycleSource": "SOURCE_POLYESTER_CHAIN",
     "kind": "ACTIVITY_FUNDING",
     "amountE18": {"lo": "4680000000000000000"}
    }
   ]
  },
  {
   "sequence": 4,
   "step": "FLOW_STEP_SETTLEMENT",
   "assetIds": {"unifiedAssetId": 1},
   "polyesterChainId": 2,
   "amountE18": {"lo": "4680000000000000000"},
   "milestoneTxRef": "340282366920938463463374607431768211455",
   "lifecycleSource": "SOURCE_LEDGER",
   "occurredAtUnixMs": "1797188201165",
   "activities": [
    {
     "sequence": 1,
     "txRef": "340282366920938463463374607431768211455",
     "occurredAtUnixMs": "1797188201165",
     "lifecycleSource": "SOURCE_LEDGER",
     "ledgerTransferId": "340282366920938463463374607431768211455"
    }
   ]
  }
 ]
}"#;

/// A withdrawal Zipper rejected and returned, net of the fee it kept, to the
/// smart account that sent it.
const REFUNDED_JSON: &str = r#"{
 "summary": {"flowId": "flow_refunded", "flowKind": "KIND_WITHDRAW", "currentStep": "FLOW_STEP_REFUNDED", "isTerminal": true},
 "observedSteps": [
  {
   "sequence": 1,
   "step": "FLOW_STEP_REQUEST",
   "assetIds": {},
   "polyesterChainId": 3,
   "amountE18": {"lo": "2500000000000001"},
   "milestoneTxRef": "0x00000000000000000000000000000000000000000000000000000000000000d1",
   "milestoneTxChainId": 888168,
   "lifecycleSource": "SOURCE_POLYESTER_CHAIN",
   "occurredAtUnixMs": "1797132016000"
  },
  {
   "sequence": 2,
   "step": "FLOW_STEP_REFUNDED",
   "assetIds": {"zippedAssetId": 4, "unifiedAssetId": 4},
   "polyesterChainId": 3,
   "amountE18": {"lo": "2200000000000001"},
   "requestFee": {
    "assetIds": {"zippedAssetId": 4, "unifiedAssetId": 4},
    "amountE18": {"lo": "300000000000000"},
    "recipientAddress": "0x00000000000000000000000000000000000000f1",
    "status": "REQUEST_FEE_STATUS_KEPT"
   },
   "milestoneTxRef": "0x00000000000000000000000000000000000000000000000000000000000000d2",
   "milestoneTxChainId": 888168,
   "lifecycleSource": "SOURCE_POLYESTER_CHAIN",
   "lifecycleReason": "ZIPPER_VALIDATION_REJECTED",
   "zipperReason": {
    "code": "WITHDRAWAL_AMOUNT_INVALID",
    "reasonId": "reject.withdrawal.amount_invalid",
    "message": "Withdrawal amount in the request is invalid."
   },
   "occurredAtUnixMs": "1797132022000",
   "refundAddress": "0x00000000000000000000000000000000000000a4"
  }
 ]
}"#;

fn view(json: &str) -> FlowDetailView {
    serde_json::from_str(json).expect("flow detail JSON")
}

/// The time `ms` milliseconds after the Unix epoch.
fn at(ms: u64) -> Option<SystemTime> {
    Some(UNIX_EPOCH + Duration::from_millis(ms))
}

fn assert_amount(name: &str, got: Option<&AssetAmount>, want: i128, asset_id: Option<u32>) {
    let got = got.unwrap_or_else(|| panic!("{name} is None"));
    assert_eq!(got.as_scaled(), want, "{name}");
    assert_eq!(got.scale(), Some(18), "{name} scale");
    assert_eq!(got.domain(), QuantityDomain::LedgerE18, "{name} domain");
    assert_eq!(got.asset_id(), asset_id, "{name} asset");
}

/// Every detail read of one `FlowDetailView`: `GetFlowById`,
/// `GetAccountFlow` and the flow detail stream.
fn every_detail_read(detail: &FlowDetailView) -> Vec<(&'static str, LifecycleFlowDetail)> {
    vec![
        (
            "GetFlowById",
            flow_from_get_response(&GetFlowResponse {
                flow: detail.clone().into(),
                ..Default::default()
            })
            .unwrap(),
        ),
        (
            "GetAccountFlow",
            account_flow_from_get_response(&GetAccountFlowResponse {
                flow: detail.clone().into(),
                ..Default::default()
            })
            .unwrap(),
        ),
        (
            "flow detail update",
            flow_detail_from_bytes(&detail.encode_to_vec()).unwrap(),
        ),
    ]
}

fn assert_deposit_steps(read: &str, flow: &LifecycleFlowDetail) {
    assert_eq!(flow.summary.intent_id, "flow_deposit", "{read}");
    assert_eq!(flow.summary.latest_step, "settlement", "{read}");
    let steps = &flow.observed_steps;
    assert_eq!(
        steps.iter().map(|s| s.sequence).collect::<Vec<_>>(),
        [1, 2, 3, 4],
        "{read}"
    );
    assert_eq!(
        steps.iter().map(|s| s.step.as_str()).collect::<Vec<_>>(),
        ["source", "validation", "transfer", "settlement"],
        "{read}"
    );

    let source = &steps[0];
    assert_eq!(
        (
            source.zipped_asset_id,
            source.unified_asset_id,
            source.polyester_chain_id
        ),
        (3, 1, 2),
        "{read}"
    );
    assert_amount(
        read,
        source.amount.as_ref(),
        5_400_000_000_000_000_000,
        Some(1),
    );
    assert_eq!(
        source.milestone_tx_ref,
        "0x00000000000000000000000000000000000000000000000000000000000000a1"
    );
    assert_eq!(source.milestone_tx_chain_id, 2, "{read}");
    assert_eq!(source.lifecycle_source, "relayer", "{read}");
    assert_eq!(source.lifecycle_reason, "unspecified", "{read}");
    assert_eq!(
        (source.current_confirmations, source.required_confirmations),
        (1, 12),
        "{read}"
    );
    assert_eq!(source.occurred_at, at(1_797_188_190_157), "{read}");
    assert_eq!(source.block_time_moving_average_ms, 12_000, "{read}");
    assert!(source.request_fee.is_none(), "{read}");
    assert!(source.zipper_reason.is_none(), "{read}");
    assert!(source.activities.is_empty(), "{read}");
    assert_eq!(source.refund_address, "", "{read}");

    let validation = &steps[1];
    assert_eq!(validation.lifecycle_source, "polyester_chain", "{read}");
    assert_eq!(
        (
            validation.approve_count,
            validation.reject_count,
            validation.validator_count,
            validation.required_approvals,
            validation.required_rejections,
        ),
        (3, 1, 4, 3, 2),
        "{read}"
    );
    assert_eq!(
        validation
            .activities
            .iter()
            .map(|a| a.tx_ref.as_str())
            .collect::<Vec<_>>(),
        [
            "0x00000000000000000000000000000000000000000000000000000000000000b1",
            "0x00000000000000000000000000000000000000000000000000000000000000b2",
        ],
        "{read}"
    );
    let vote = &validation.activities[1];
    assert_eq!(
        LifecycleFlowStepActivity {
            amount: None,
            ..vote.clone()
        },
        LifecycleFlowStepActivity {
            sequence: 2,
            tx_ref: "0x00000000000000000000000000000000000000000000000000000000000000b2".into(),
            tx_chain_id: 888_168,
            occurred_at: at(1_797_188_195_000),
            lifecycle_source: "polyester_chain".into(),
            lifecycle_reason: "unspecified".into(),
            zipper_reason: None,
            current_confirmations: 2,
            required_confirmations: 5,
            approve_count: 3,
            reject_count: 1,
            validator_count: 4,
            kind: "unspecified".into(),
            required_approvals: 3,
            required_rejections: 2,
            amount: None,
            ledger_transfer_id: String::new(),
        },
        "{read}"
    );
    // An activity's amount is in units of its step's unified asset.
    assert_amount(
        read,
        vote.amount.as_ref(),
        5_400_000_000_000_000_000,
        Some(1),
    );

    let transfer = &steps[2];
    assert_amount(
        read,
        transfer.amount.as_ref(),
        4_680_000_000_000_000_000,
        Some(1),
    );
    let fee = transfer.request_fee.as_ref().expect("request fee");
    assert_eq!(
        (
            fee.zipped_asset_id,
            fee.unified_asset_id,
            fee.recipient_address.as_str(),
            fee.status.as_str()
        ),
        (
            3,
            1,
            "0x00000000000000000000000000000000000000f1",
            "settled"
        ),
        "{read}"
    );
    assert_amount(read, fee.amount.as_ref(), 720_000_000_000_000_000, Some(1));
    assert_eq!(transfer.activities.len(), 1, "{read}");
    assert_eq!(transfer.activities[0].kind, "funding", "{read}");

    let settlement = &steps[3];
    assert_eq!(
        (settlement.zipped_asset_id, settlement.unified_asset_id),
        (0, 1)
    );
    assert_eq!(settlement.lifecycle_source, "ledger", "{read}");
    assert_eq!(
        settlement.milestone_tx_ref, "340282366920938463463374607431768211455",
        "{read}"
    );
    assert_eq!(settlement.milestone_tx_chain_id, 0, "{read}");
    let ledger = &settlement.activities[0];
    // The ledger transfer ID is written as `LedgerTransfer::transfer_id`
    // writes it: `xfr_` and the base58 of the wire's decimal.
    assert_eq!(
        ledger.ledger_transfer_id, "xfr_YcVfxkQb6JRzqk5kF2tNLv",
        "{read}"
    );
    assert_eq!(ledger.lifecycle_source, "ledger", "{read}");
    assert_eq!(ledger.tx_chain_id, 0, "{read}");
    assert!(ledger.amount.is_none(), "{read}");
}

#[test]
fn every_flow_detail_read_keeps_the_observed_steps() {
    let detail = view(DEPOSIT_JSON);
    for (read, flow) in every_detail_read(&detail) {
        assert_deposit_steps(read, &flow);
    }
}

#[test]
fn a_refunded_withdrawal_keeps_its_refund_step() {
    for (read, flow) in every_detail_read(&view(REFUNDED_JSON)) {
        let request = &flow.observed_steps[0];
        // An empty asset pair names no asset: the amount has none.
        assert_eq!(
            (request.zipped_asset_id, request.unified_asset_id),
            (0, 0),
            "{read}"
        );
        assert_amount(read, request.amount.as_ref(), 2_500_000_000_000_001, None);

        let refunded = &flow.observed_steps[1];
        assert_eq!(refunded.step, "refunded", "{read}");
        assert_amount(
            read,
            refunded.amount.as_ref(),
            2_200_000_000_000_001,
            Some(4),
        );
        assert_eq!(
            refunded.refund_address, "0x00000000000000000000000000000000000000a4",
            "{read}"
        );
        assert_eq!(
            refunded.milestone_tx_ref,
            "0x00000000000000000000000000000000000000000000000000000000000000d2"
        );
        assert_eq!(
            refunded.lifecycle_reason, "zipper_validation_rejected",
            "{read}"
        );
        let zipper = refunded.zipper_reason.as_ref().expect("zipper reason");
        assert_eq!(
            (zipper.reason_id.as_str(), zipper.message.as_str()),
            (
                "reject.withdrawal.amount_invalid",
                "Withdrawal amount in the request is invalid."
            ),
            "{read}"
        );
        assert_ne!(zipper.code, 0, "{read}");
        let fee = refunded.request_fee.as_ref().expect("request fee");
        assert_eq!(fee.status, "kept", "{read}");
        assert_amount(read, fee.amount.as_ref(), 300_000_000_000_000, Some(4));
        assert_eq!(refunded.occurred_at, at(1_797_132_022_000), "{read}");
    }
}

/// A detail without steps reads none, and every unset step field reads the
/// SDK's empty value: no amount, fee, reason or time.
#[test]
fn unset_step_fields_read_empty() {
    let detail = FlowDetailView {
        summary: FlowSummaryView {
            flow_id: "flow_bare".into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    for (read, flow) in every_detail_read(&detail) {
        assert!(flow.observed_steps.is_empty(), "{read}");
    }
    let detail = FlowDetailView {
        observed_steps: vec![FlowStepView {
            activities: vec![FlowStepActivityView::default()],
            ..Default::default()
        }],
        ..detail
    };
    for (read, flow) in every_detail_read(&detail) {
        let step = &flow.observed_steps[0];
        assert_eq!(
            step,
            &LifecycleFlowStep {
                step: "unspecified".into(),
                lifecycle_source: "unspecified".into(),
                lifecycle_reason: "unspecified".into(),
                activities: vec![LifecycleFlowStepActivity {
                    lifecycle_source: "unspecified".into(),
                    lifecycle_reason: "unspecified".into(),
                    kind: "unspecified".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            "{read}"
        );
    }
}

/// A source, activity kind or reason newer than this SDK keeps its number.
#[test]
fn step_enums_newer_than_the_sdk_keep_their_number() {
    let detail = FlowDetailView {
        summary: FlowSummaryView {
            flow_id: "flow_new".into(),
            ..Default::default()
        }
        .into(),
        observed_steps: vec![FlowStepView {
            lifecycle_source: buffa::EnumValue::from(99),
            lifecycle_reason: buffa::EnumValue::from(2001),
            activities: vec![FlowStepActivityView {
                lifecycle_source: buffa::EnumValue::from(98),
                lifecycle_reason: buffa::EnumValue::from(2002),
                kind: buffa::EnumValue::from(97),
                zipper_reason: crate::proto::chain::zipper::v1::ZipperReasonDetails {
                    reason_id: "example.reason".into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    for (read, flow) in every_detail_read(&detail) {
        let step = &flow.observed_steps[0];
        assert_eq!(step.lifecycle_source, "unknown_source_99", "{read}");
        assert_eq!(step.lifecycle_reason, "unknown_reason_2001", "{read}");
        let activity = &step.activities[0];
        assert_eq!(activity.lifecycle_source, "unknown_source_98", "{read}");
        assert_eq!(activity.lifecycle_reason, "unknown_reason_2002", "{read}");
        assert_eq!(activity.kind, "unknown_activity_kind_97", "{read}");
        assert_eq!(
            activity.zipper_reason,
            Some(ZipperReasonDetails {
                reason_id: "example.reason".into(),
                ..Default::default()
            }),
            "{read}"
        );
    }
}

/// A step amount, step fee or activity amount past what [`AssetAmount`]
/// holds breaks the response contract on every detail read, named by its
/// step.
#[test]
fn a_step_amount_past_what_the_sdk_holds_is_refused() {
    let huge = || -> buffa::MessageField<U128> {
        U128 {
            hi: u64::MAX,
            lo: u64::MAX,
            ..Default::default()
        }
        .into()
    };
    let steps = [
        (
            FlowStepView {
                amount_e18: huge(),
                ..Default::default()
            },
            "observed_steps[1].amount_e18",
        ),
        (
            FlowStepView {
                request_fee: RequestFee {
                    amount_e18: huge(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            },
            "observed_steps[1].request_fee.amount_e18",
        ),
        (
            FlowStepView {
                activities: vec![
                    FlowStepActivityView::default(),
                    FlowStepActivityView {
                        amount_e18: huge(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            "observed_steps[1].activities[1].amount_e18",
        ),
    ];
    for (bad, field) in steps {
        let detail = FlowDetailView {
            summary: FlowSummaryView {
                flow_id: "flow_huge".into(),
                ..Default::default()
            }
            .into(),
            observed_steps: vec![FlowStepView::default(), bad],
            ..Default::default()
        };
        let results = [
            flow_from_get_response(&GetFlowResponse {
                flow: detail.clone().into(),
                ..Default::default()
            }),
            account_flow_from_get_response(&GetAccountFlowResponse {
                flow: detail.clone().into(),
                ..Default::default()
            }),
            flow_detail_from_bytes(&detail.encode_to_vec()),
        ];
        for result in results {
            let err = result.expect_err(field);
            assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
            assert!(err.to_string().contains(field), "{field}: {err}");
        }
    }
}

/// The detail models stay `Eq`, as the summary is.
#[test]
fn flow_detail_models_stay_eq() {
    fn eq<T: Eq>() {}
    eq::<LifecycleFlowDetail>();
    eq::<LifecycleFlowStep>();
    eq::<LifecycleFlowStepActivity>();
}
