//! The time range of `lifecycle.list_flows` and `lifecycle.list_account_flows`
//! (`start_ms`, `end_ms`): at most 31 days, refused before sending when both
//! ends are given and further apart; the server resolves an omitted end
//! against its own clock, so a range with one end is sent as given.

use super::hardening_support::{MockHttpServer, connect_proto_ok};
use buffa::Message as _;
use polyester::proto::chain::lifecycle::v1::{
    ListAccountFlowsRequest, ListAccountFlowsResponse, ListFlowsRequest, ListFlowsResponse,
};
use polyester::{Client, Config, Error};
use std::sync::{Arc, Mutex};

const LIST_FLOWS: &str = "/chain.lifecycle.v1.LifecycleReadService/ListFlows";
const LIST_ACCOUNT_FLOWS: &str = "/chain.lifecycle.v1.LifecycleReadService/ListAccountFlows";
const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// 2026-11-01T00:00:00Z.
const END_MS: u64 = 1_793_491_200_000;

/// Each request the server saw: its path and body.
type Seen = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

async fn flows_server() -> (MockHttpServer, Client, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let server = MockHttpServer::spawn(move |request| {
        log.lock()
            .unwrap()
            .push((request.path.clone(), request.body.clone()));
        match request.path.as_str() {
            LIST_FLOWS => connect_proto_ok(&ListFlowsResponse::default()),
            LIST_ACCOUNT_FLOWS => connect_proto_ok(&ListAccountFlowsResponse::default()),
            other => panic!("unexpected request {other}"),
        }
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(server.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .unwrap();
    (server, client, seen)
}

fn sent(seen: &Seen) -> Vec<(String, Vec<u8>)> {
    std::mem::take(&mut *seen.lock().unwrap())
}

/// Both lists send a range of exactly 31 days, and a range with an omitted
/// (or 0) end or start, as given.
#[tokio::test]
async fn flow_lists_send_a_range_of_at_most_31_days_as_given() {
    let (_server, client, seen) = flows_server().await;
    let ranges = [
        (Some(END_MS - 31 * DAY_MS), Some(END_MS)),
        (Some(END_MS), Some(END_MS)),
        // One end: the server resolves the other against its clock.
        (Some(1), None),
        (Some(1), Some(0)),
        (None, Some(END_MS)),
        (Some(0), Some(END_MS)),
        (None, None),
    ];
    for (start_ms, end_ms) in ranges {
        client
            .lifecycle
            .list_flows(ListFlowsRequest {
                start_ms,
                end_ms,
                ..Default::default()
            })
            .await
            .unwrap();
        client
            .lifecycle
            .list_account_flows(ListAccountFlowsRequest {
                start_ms,
                end_ms,
                ..Default::default()
            })
            .await
            .unwrap();
        let requests = sent(&seen);
        assert_eq!(requests.len(), 2, "{start_ms:?}..{end_ms:?}");
        assert_eq!(requests[0].0, LIST_FLOWS);
        let flows = ListFlowsRequest::decode_from_slice(&requests[0].1).unwrap();
        assert_eq!((flows.start_ms, flows.end_ms), (start_ms, end_ms));
        assert_eq!(requests[1].0, LIST_ACCOUNT_FLOWS);
        let account = ListAccountFlowsRequest::decode_from_slice(&requests[1].1).unwrap();
        assert_eq!((account.start_ms, account.end_ms), (start_ms, end_ms));
    }
}

/// A start and an end more than 31 days apart, by a millisecond or more, are
/// refused with the contract's `ERROR_CODE_TIME_RANGE_TOO_LONG` before
/// anything is sent.
#[tokio::test]
async fn flow_lists_refuse_a_range_over_31_days_before_sending() {
    let (_server, client, seen) = flows_server().await;
    for start_ms in [END_MS - 31 * DAY_MS - 1, 1] {
        let err = client
            .lifecycle
            .list_flows(ListFlowsRequest {
                start_ms: Some(start_ms),
                end_ms: Some(END_MS),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_TIME_RANGE_TOO_LONG"),
            "{err:?}"
        );
        assert!(
            err.to_string()
                .contains("lifecycle.list_flows start_ms is more than 31 days before end_ms"),
            "{err}"
        );
        let err = client
            .lifecycle
            .list_account_flows(ListAccountFlowsRequest {
                start_ms: Some(start_ms),
                end_ms: Some(END_MS),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_TIME_RANGE_TOO_LONG"),
            "{err:?}"
        );
        assert!(
            err.to_string()
                .contains("list_account_flows start_ms is more than 31 days before end_ms"),
            "{err}"
        );
    }
    assert!(sent(&seen).is_empty(), "a refused range was sent");
}
