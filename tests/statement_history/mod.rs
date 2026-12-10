//! `statements.get_history` through the public service against a local
//! server: where the balance history behind a balances or PDF export starts.

use super::hardening_support::{MockHttpServer, connect_proto_ok};
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use polyester::proto::ledger::read::v1::{GetStatementHistoryRequest, GetStatementHistoryResponse};
use polyester::{Client, Config, Error};
use std::sync::{Arc, Mutex};

const HISTORY: &str = "/ledger.read.v1.StatementExportService/GetStatementHistory";
const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const SIGNED_HEADER: &str = "X-API-KEY-ID";

/// Whether each request the server saw was signed.
type Seen = Arc<Mutex<Vec<bool>>>;

async fn history_server(from: Option<Timestamp>) -> (MockHttpServer, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let server = MockHttpServer::spawn(move |request| {
        assert_eq!(request.path, HISTORY);
        // The request names no account: it has no fields to send.
        let req = GetStatementHistoryRequest::decode_from_slice(&request.body).unwrap();
        assert_eq!(req, GetStatementHistoryRequest::default());
        log.lock().unwrap().push(request.has_header(SIGNED_HEADER));
        connect_proto_ok(&GetStatementHistoryResponse {
            history_available_from: from.clone().into(),
            ..Default::default()
        })
    })
    .await;
    (server, seen)
}

fn signed_client(server: &MockHttpServer) -> Client {
    Client::new(Config {
        api_url: Some(server.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .unwrap()
}

/// A signed read that returns the history's start at full precision.
#[tokio::test]
async fn statement_history_reads_its_start_signed() {
    let start = Timestamp {
        seconds: 1_763_337_600,
        nanos: 123_456_789,
        ..Default::default()
    };
    let (server, seen) = history_server(Some(start.clone())).await;
    let history = signed_client(&server)
        .statements
        .get_history()
        .await
        .unwrap();
    assert_eq!(history.history_available_from, Some(start));
    assert_eq!(*seen.lock().unwrap(), [true]);
}

/// While no balance history is available yet, the start is unset and reads
/// as `None`.
#[tokio::test]
async fn statement_history_without_a_start_reads_none() {
    let (server, seen) = history_server(None).await;
    let history = signed_client(&server)
        .statements
        .get_history()
        .await
        .unwrap();
    assert_eq!(history.history_available_from, None);
    assert_eq!(*seen.lock().unwrap(), [true]);
}

/// A call without an API key is refused before anything is sent.
#[tokio::test]
async fn statement_history_without_a_key_is_refused_before_sending() {
    let (server, seen) = history_server(None).await;
    let anonymous = Client::new(Config {
        api_url: Some(server.base_url()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .unwrap();
    let err = anonymous.statements.get_history().await.unwrap_err();
    assert!(matches!(err, Error::Auth { .. }), "{err:?}");
    assert!(seen.lock().unwrap().is_empty());
}
