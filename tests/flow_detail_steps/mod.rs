//! `lifecycle.get_flow` and `lifecycle.get_account_flow` return the flow's
//! observed steps and their activities next to its summary, on the binary
//! and JSON wires, through the public service against a local server.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::SubAccountScope;
use polyester::proto::chain::lifecycle::v1::{
    FlowDetailView, FlowStepActivityView, FlowStepView, FlowSummaryView, GetAccountFlowResponse,
    GetFlowResponse,
};
use polyester::proto::polyester::r#type::v1::U128;
use polyester::transport::WireFormat;
use polyester::{Client, Config};

const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const FLOW_ID: &str = "flow_steps";
const TRANSFER_ID: &str = "333030704870562447072956002232205656728";
/// [`TRANSFER_ID`] as the SDK writes it.
const TRANSFER_REF: &str = "xfr_XwRS7HYfy6VS34of8ZWKp3";

fn detail() -> FlowDetailView {
    let tx = |n: u8| format!("0x{n:064x}");
    FlowDetailView {
        summary: FlowSummaryView {
            flow_id: FLOW_ID.into(),
            ..Default::default()
        }
        .into(),
        observed_steps: vec![
            FlowStepView {
                sequence: 1,
                milestone_tx_ref: tx(1),
                activities: vec![
                    FlowStepActivityView {
                        sequence: 1,
                        tx_ref: tx(2),
                        ..Default::default()
                    },
                    FlowStepActivityView {
                        sequence: 2,
                        tx_ref: tx(1),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            FlowStepView {
                sequence: 2,
                milestone_tx_ref: TRANSFER_ID.into(),
                amount_e18: U128 {
                    lo: 2_200_000_000_000_001,
                    ..Default::default()
                }
                .into(),
                refund_address: "0x00000000000000000000000000000000000000a4".into(),
                activities: vec![FlowStepActivityView {
                    sequence: 1,
                    tx_ref: TRANSFER_ID.into(),
                    ledger_transfer_id: TRANSFER_ID.into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ],
        ..Default::default()
    }
}

fn answer<M: buffa::Message + serde::Serialize>(wire: WireFormat, msg: &M) -> HttpScript {
    let (content_type, body) = match wire {
        WireFormat::Binary => ("application/proto", msg.encode_to_vec()),
        WireFormat::Json => ("application/json", serde_json::to_vec(msg).unwrap()),
    };
    HttpScript::Raw {
        status: 200,
        headers: vec![("Content-Type".into(), content_type.into())],
        body,
    }
}

async fn server(wire: WireFormat) -> (Client, MockHttpServer) {
    let http = MockHttpServer::spawn(move |req| match req.path.as_str() {
        "/chain.lifecycle.v1.LifecycleReadService/GetFlowById" => answer(
            wire,
            &GetFlowResponse {
                flow: detail().into(),
                ..Default::default()
            },
        ),
        "/chain.lifecycle.v1.LifecycleReadService/GetAccountFlow" => answer(
            wire,
            &GetAccountFlowResponse {
                flow: detail().into(),
                ..Default::default()
            },
        ),
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        wire_format: wire,
        ..Default::default()
    })
    .expect("client");
    (client, http)
}

#[tokio::test]
async fn flow_detail_reads_return_the_observed_steps() {
    for wire in [WireFormat::Binary, WireFormat::Json] {
        let (client, _http) = server(wire).await;
        let reads = [
            (
                "get_flow",
                client.lifecycle.get_flow(FLOW_ID).await.unwrap(),
            ),
            (
                "get_account_flow",
                client
                    .lifecycle
                    .get_account_flow(FLOW_ID, SubAccountScope::Default)
                    .await
                    .unwrap(),
            ),
        ];
        for (read, flow) in reads {
            let label = format!("{read} over {wire:?}");
            assert_eq!(flow.summary.intent_id, FLOW_ID, "{label}");
            let steps = &flow.observed_steps;
            assert_eq!(steps.len(), 2, "{label}");
            assert_eq!(steps[0].milestone_tx_ref, format!("0x{:064x}", 1));
            let refs: Vec<&str> = steps
                .iter()
                .flat_map(|s| &s.activities)
                .map(|a| a.tx_ref.as_str())
                .collect();
            assert_eq!(
                refs,
                [
                    format!("0x{:064x}", 2).as_str(),
                    format!("0x{:064x}", 1).as_str(),
                    TRANSFER_ID
                ],
                "{label}"
            );
            let refunded = &steps[1];
            assert_eq!(
                refunded.amount.as_ref().map(|a| a.as_scaled()),
                Some(2_200_000_000_000_001),
                "{label}"
            );
            assert_eq!(
                refunded.refund_address, "0x00000000000000000000000000000000000000a4",
                "{label}"
            );
            assert_eq!(
                refunded.activities[0].ledger_transfer_id, TRANSFER_REF,
                "{label}"
            );
        }
    }
}
