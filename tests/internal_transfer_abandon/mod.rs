//! Abandoning an internal transfer batch's idempotency key
//! (`AbandonInternalTransferBatch`) and the refusal of a batch under an
//! abandoned key, through the public services against a local server.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use base64::Engine as _;
use buffa::Message as _;
use polyester::models::{
    BatchCreateInternalTransfersParams, InternalTransferBatchLeg, SubAccountScope,
};
use polyester::proto::transfer::v1::{
    AbandonInternalTransferBatchRequest, AbandonInternalTransferBatchResponse,
    BatchCreateInternalTransfersResponse, ErrorCode, ErrorDetail, GetInternalTransferBatchRequest,
    GetInternalTransferBatchResponse, InternalTransferBatchLegResult,
    InternalTransferBatchLegStatus, InternalTransferBatchStatus,
};
use polyester::{AssetAmount, Client, Config, Error, QuantityDomain};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const ABANDON: &str = "/transfer.v1.InternalTransferService/AbandonInternalTransferBatch";

/// Each request a server saw: its path, whether it was signed, and its body.
type Seen = Arc<Mutex<Vec<(String, bool, Vec<u8>)>>>;

/// A client against a server that answers each request with the next of
/// `scripts`, and not found once they are spent.
async fn server(scripts: Vec<HttpScript>) -> (Client, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let scripts = Arc::new(Mutex::new(VecDeque::from(scripts)));
    let http = MockHttpServer::spawn(move |request| {
        log.lock().unwrap().push((
            request.path.clone(),
            request.has_header("X-API-KEY-ID"),
            request.body.clone(),
        ));
        scripts
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(HttpScript::NotFound)
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .unwrap();
    // The server lives as long as the test: leak it with the client.
    std::mem::forget(http);
    (client, seen)
}

fn transfer_error(connect: &str, status: u16, code: ErrorCode) -> HttpScript {
    let detail = ErrorDetail {
        code: code.into(),
        ..Default::default()
    };
    json_body(
        status,
        "application/json",
        json!({"code": connect, "message": "refused", "details": [{
            "type": "transfer.v1.ErrorDetail",
            "value": base64::engine::general_purpose::STANDARD.encode(detail.encode_to_vec()),
        }]}),
    )
}

fn json_body(status: u16, content_type: &str, body: serde_json::Value) -> HttpScript {
    let body = body.to_string();
    HttpScript::Raw {
        status,
        headers: vec![
            ("Content-Type".into(), content_type.into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.into_bytes(),
    }
}

fn abandoned() -> AbandonInternalTransferBatchResponse {
    AbandonInternalTransferBatchResponse {
        status: InternalTransferBatchStatus::BATCH_ABANDONED.into(),
        ..Default::default()
    }
}

fn not_moved() -> InternalTransferBatchLegResult {
    InternalTransferBatchLegResult {
        leg_index: 0,
        status: InternalTransferBatchLegStatus::LEG_NOT_MOVED.into(),
        ..Default::default()
    }
}

fn batch_params(key: &str) -> BatchCreateInternalTransfersParams {
    BatchCreateInternalTransfersParams {
        legs: vec![InternalTransferBatchLeg {
            asset_id: 1,
            quantity: AssetAmount::from_decimal_str("1", 18, QuantityDomain::LedgerE18, Some(1))
                .unwrap(),
            quantity_scale: None,
            subaccount_id: SubAccountScope::Main,
            destination_account_id: None,
            destination_subaccount_id: None,
            destination_smart_account_address: Some(
                "0x2222222222222222222222222222222222222222".into(),
            ),
        }],
        idempotency_key: key.into(),
    }
}

/// Abandoning a key no batch was submitted under answers `abandoned`, with
/// no request ID and no legs, from one signed request naming the key.
#[tokio::test]
async fn abandon_batch_of_an_unused_key_answers_abandoned() {
    let (client, seen) = server(vec![connect_proto_ok(&abandoned())]).await;
    let result = client
        .internal_transfers
        .abandon_batch("rebalance-1")
        .await
        .unwrap();
    assert_eq!(
        (result.status.as_str(), result.request_id.as_str()),
        ("abandoned", "")
    );
    assert!(result.legs.is_empty());
    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let (path, signed, body) = &sent[0];
    assert_eq!(path, ABANDON);
    assert!(signed);
    let request = AbandonInternalTransferBatchRequest::decode_from_slice(body).unwrap();
    assert_eq!(request.idempotency_key, "rebalance-1");
}

/// Abandoning a key a batch was submitted under answers that batch, checked
/// as a read is; a batch refused before processing may have no request ID.
#[tokio::test]
async fn abandon_batch_answers_the_batch_submitted_under_the_key() {
    let refused = AbandonInternalTransferBatchResponse {
        status: InternalTransferBatchStatus::BATCH_REFUSED.into(),
        legs: vec![InternalTransferBatchLegResult {
            error_code: ErrorCode::ERROR_CODE_INSUFFICIENT_FUNDS.into(),
            ..not_moved()
        }],
        ..Default::default()
    };
    let (client, _) = server(vec![connect_proto_ok(&refused)]).await;
    let result = client.internal_transfers.abandon_batch("k").await.unwrap();
    assert_eq!(result.status, "refused");
    assert_eq!(result.legs.len(), 1);
    assert_eq!(result.legs[0].status, "not_moved");

    let processing = AbandonInternalTransferBatchResponse {
        request_id: "1234".into(),
        status: InternalTransferBatchStatus::BATCH_PROCESSING.into(),
        legs: vec![InternalTransferBatchLegResult {
            leg_index: 0,
            status: InternalTransferBatchLegStatus::LEG_PROCESSING.into(),
            transfer_id: "t0".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let (client, _) = server(vec![connect_proto_ok(&processing)]).await;
    let result = client.internal_transfers.abandon_batch("k").await.unwrap();
    assert_eq!(
        (result.request_id.as_str(), result.status.as_str()),
        ("1234", "processing")
    );
}

/// An idempotency key that is empty or over 128 characters is refused
/// before sending, as the API's schema refuses it
/// (`ERROR_CODE_INVALID_REQUEST`); one of 128 characters is sent.
#[tokio::test]
async fn abandon_batch_refuses_an_out_of_contract_key_before_sending() {
    let (client, seen) = server(vec![connect_proto_ok(&abandoned())]).await;
    for key in [String::new(), "k".repeat(129)] {
        let err = client
            .internal_transfers
            .abandon_batch(&key)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Api { code, answer: None, .. } if code == INVALID_REQUEST),
            "{} chars: {err:?}",
            key.len()
        );
    }
    assert!(seen.lock().unwrap().is_empty());
    client
        .internal_transfers
        .abandon_batch(&"k".repeat(128))
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// An abandoned answer with a request ID or legs, an unknown or unset
/// status, or a batch without legs breaks the contract.
#[tokio::test]
async fn abandon_batch_refuses_an_answer_that_breaks_the_contract() {
    let cases = [
        (
            "abandoned with request ID",
            AbandonInternalTransferBatchResponse {
                request_id: "1".into(),
                ..abandoned()
            },
        ),
        (
            "abandoned with legs",
            AbandonInternalTransferBatchResponse {
                legs: vec![not_moved()],
                ..abandoned()
            },
        ),
        (
            "unknown status",
            AbandonInternalTransferBatchResponse {
                request_id: "1".into(),
                status: buffa::EnumValue::from(99),
                legs: vec![not_moved()],
                ..Default::default()
            },
        ),
        (
            "unset status",
            AbandonInternalTransferBatchResponse::default(),
        ),
        (
            "accepted without legs",
            AbandonInternalTransferBatchResponse {
                request_id: "1".into(),
                status: InternalTransferBatchStatus::BATCH_ACCEPTED.into(),
                ..Default::default()
            },
        ),
    ];
    for (name, reply) in cases {
        let (client, _) = server(vec![connect_proto_ok(&reply)]).await;
        let err = client
            .internal_transfers
            .abandon_batch("k")
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::ResponseContract { .. }),
            "{name}: {err:?}"
        );
    }
}

/// An unavailable answer leaves the abandon's outcome unknown, as for any
/// write; abandoning again with the same key resolves it.
#[tokio::test]
async fn abandon_batch_unknown_outcome_is_resolved_by_abandoning_again() {
    let (client, seen) = server(vec![
        transfer_error(
            "unavailable",
            503,
            ErrorCode::ERROR_CODE_SERVICE_UNAVAILABLE,
        ),
        connect_proto_ok(&abandoned()),
    ])
    .await;
    let err = client
        .internal_transfers
        .abandon_batch("k")
        .await
        .unwrap_err();
    assert!(err.mutation_outcome_unknown(), "{err:?}");
    assert!(!err.is_idempotency_key_abandoned());
    let result = client.internal_transfers.abandon_batch("k").await.unwrap();
    assert_eq!(result.status, "abandoned");
    assert_eq!(seen.lock().unwrap().len(), 2);
}

/// Only abandoning answers an abandoned key: a create or a read by request
/// ID that answers `BATCH_ABANDONED` breaks the contract.
#[tokio::test]
async fn only_abandon_batch_answers_an_abandoned_key() {
    let (client, _) = server(vec![connect_proto_ok(
        &BatchCreateInternalTransfersResponse {
            status: InternalTransferBatchStatus::BATCH_ABANDONED.into(),
            legs: vec![not_moved()],
            ..Default::default()
        },
    )])
    .await;
    let err = client
        .internal_transfers
        .batch_create(batch_params("k"))
        .await
        .unwrap_err();
    assert!(err.mutation_outcome_unknown(), "{err:?}");
    assert!(!err.is_idempotency_key_abandoned());

    let (client, _) = server(vec![connect_proto_ok(&GetInternalTransferBatchResponse {
        status: InternalTransferBatchStatus::BATCH_ABANDONED.into(),
        legs: vec![not_moved()],
        ..Default::default()
    })])
    .await;
    let err = client.internal_transfers.get_batch("1").await.unwrap_err();
    assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
}

/// A batch under an abandoned key is refused for good, over ConnectRPC and
/// REST: the one batch create failure that is final, not retryable and not
/// an unknown outcome, sent once.
#[tokio::test]
async fn batch_under_an_abandoned_key_is_final() {
    let rest = json_body(
        400,
        "application/problem+json",
        json!({"code": "IDEMPOTENCY_KEY_ABANDONED", "status": 400, "detail": "abandoned"}),
    );
    let connect = transfer_error(
        "failed_precondition",
        400,
        ErrorCode::ERROR_CODE_IDEMPOTENCY_KEY_ABANDONED,
    );
    for (shape, script) in [("connect", connect), ("rest", rest)] {
        let (client, seen) = server(vec![script]).await;
        let err = client
            .internal_transfers
            .batch_create(batch_params("abandoned-key"))
            .await
            .unwrap_err();
        assert!(err.is_idempotency_key_abandoned(), "{shape}: {err:?}");
        assert!(
            matches!(&err, Error::Api { code, .. } if code == polyester::errors::transfer_codes::IDEMPOTENCY_KEY_ABANDONED),
            "{shape}: {err:?}"
        );
        assert!(!err.is_retryable(), "{shape}: {err:?}");
        assert!(!err.mutation_outcome_unknown(), "{shape}: {err:?}");
        assert_eq!(seen.lock().unwrap().len(), 1, "{shape}");
    }

    // Any other refusal of a batch create stays an unknown outcome.
    let (client, _) = server(vec![transfer_error(
        "already_exists",
        409,
        ErrorCode::ERROR_CODE_IDEMPOTENCY_CONFLICT,
    )])
    .await;
    let err = client
        .internal_transfers
        .batch_create(batch_params("used-key"))
        .await
        .unwrap_err();
    assert!(!err.is_idempotency_key_abandoned(), "{err:?}");
    assert!(err.mutation_outcome_unknown(), "{err:?}");
}

/// A read by request ID must answer the batch it asked for: a reply naming
/// another batch breaks the contract, however well formed it is.
#[tokio::test]
async fn get_batch_refuses_a_reply_for_another_batch() {
    let reply = |request_id: &str| GetInternalTransferBatchResponse {
        request_id: request_id.into(),
        status: InternalTransferBatchStatus::BATCH_PROCESSING.into(),
        legs: vec![InternalTransferBatchLegResult {
            leg_index: 0,
            status: InternalTransferBatchLegStatus::LEG_PROCESSING.into(),
            transfer_id: "t0".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let (client, _) = server(vec![connect_proto_ok(&reply("456"))]).await;
    let err = client
        .internal_transfers
        .get_batch("123")
        .await
        .unwrap_err();
    assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");

    let (client, _) = server(vec![connect_proto_ok(&reply("123"))]).await;
    let read = client.internal_transfers.get_batch("123").await.unwrap();
    assert_eq!(
        (read.request_id.as_str(), read.status.as_str()),
        ("123", "processing")
    );
}

/// `abandon_batch_matching` sends the key and the fingerprint of the legs
/// `batch_create` sends for the same params; `abandon_batch` sends none.
#[tokio::test]
async fn abandon_batch_matching_sends_the_creates_fingerprint() {
    let (client, seen) = server(vec![
        HttpScript::NotFound,
        connect_proto_ok(&abandoned()),
        connect_proto_ok(&abandoned()),
    ])
    .await;
    let mut params = batch_params("rebalance-1");
    params.legs[0].destination_smart_account_address =
        Some(" 0x2222222222222222222222222222222222222222 ".into());
    let _ = client.internal_transfers.batch_create(params.clone()).await;
    let result = client
        .internal_transfers
        .abandon_batch_matching(params)
        .await
        .unwrap();
    assert_eq!(result.status, "abandoned");
    client
        .internal_transfers
        .abandon_batch("rebalance-1")
        .await
        .unwrap();

    let sent = seen.lock().unwrap().clone();
    assert_eq!(sent.len(), 3);
    let created =
        polyester::proto::transfer::v1::BatchCreateInternalTransfersRequest::decode_from_slice(
            &sent[0].2,
        )
        .unwrap();
    let want = polyester::codecs::internal_transfer_batch_request_hash(&created.legs);
    let (path, signed, body) = &sent[1];
    assert_eq!(path, ABANDON);
    assert!(signed);
    let matching = AbandonInternalTransferBatchRequest::decode_from_slice(body).unwrap();
    assert_eq!(matching.idempotency_key, "rebalance-1");
    assert_eq!(matching.expected_request_hash.as_deref(), Some(&want[..]));
    let plain = AbandonInternalTransferBatchRequest::decode_from_slice(&sent[2].2).unwrap();
    assert_eq!(plain.expected_request_hash, None);
}

/// A stored batch from another request is refused with
/// `ERROR_CODE_BATCH_REQUEST_HASH_MISMATCH`, final and not retryable; legs
/// `batch_create` would refuse are refused before sending.
#[tokio::test]
async fn abandon_batch_matching_refusals() {
    let (client, seen) = server(vec![transfer_error(
        "failed_precondition",
        400,
        ErrorCode::ERROR_CODE_BATCH_REQUEST_HASH_MISMATCH,
    )])
    .await;
    let err = client
        .internal_transfers
        .abandon_batch_matching(batch_params("k"))
        .await
        .unwrap_err();
    assert!(err.is_batch_request_hash_mismatch(), "{err:?}");
    assert!(
        !err.is_retryable() && !err.mutation_outcome_unknown(),
        "{err:?}"
    );
    assert!(!err.is_idempotency_key_abandoned());
    assert_eq!(
        polyester::errors::transfer_codes::BATCH_REQUEST_HASH_MISMATCH,
        "ERROR_CODE_BATCH_REQUEST_HASH_MISMATCH"
    );

    let mut no_asset = batch_params("k");
    no_asset.legs[0].asset_id = 0;
    let mut no_legs = batch_params("k");
    no_legs.legs.clear();
    // The legs only make the fingerprint: their refusals carry no code. The
    // key's carries the API's.
    for params in [no_asset, no_legs] {
        let err = client
            .internal_transfers
            .abandon_batch_matching(params)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Validation { .. }), "{err:?}");
    }
    let err = client
        .internal_transfers
        .abandon_batch_matching(batch_params(""))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Api { code, answer: None, .. } if code == INVALID_REQUEST),
        "{err:?}"
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
}

// --- reading a batch by its idempotency key ---------------------------------

const GET: &str = "/transfer.v1.InternalTransferService/GetInternalTransferBatch";
const INVALID_REQUEST: &str = "ERROR_CODE_INVALID_REQUEST";

fn processing_read(request_hash: Vec<u8>) -> GetInternalTransferBatchResponse {
    GetInternalTransferBatchResponse {
        request_id: "1234".into(),
        status: InternalTransferBatchStatus::BATCH_PROCESSING.into(),
        legs: vec![InternalTransferBatchLegResult {
            leg_index: 0,
            status: InternalTransferBatchLegStatus::LEG_PROCESSING.into(),
            transfer_id: "t0".into(),
            ..Default::default()
        }],
        request_hash,
        ..Default::default()
    }
}

/// `get_batch_by_key` sends the key and the fingerprint of the legs
/// `batch_create` sends, returns the stored fingerprint, and writes nothing;
/// without legs it reads unchecked.
#[tokio::test]
async fn get_batch_by_key_reads_the_stored_batch_and_its_fingerprint() {
    let params = batch_params("rebalance-1");
    let (probe, probe_seen) = server(vec![HttpScript::NotFound]).await;
    let _ = probe.internal_transfers.batch_create(params.clone()).await;
    let created =
        polyester::proto::transfer::v1::BatchCreateInternalTransfersRequest::decode_from_slice(
            &probe_seen.lock().unwrap()[0].2,
        )
        .unwrap();
    let want = polyester::codecs::internal_transfer_batch_request_hash(&created.legs).to_vec();

    let (client, seen) = server(vec![
        connect_proto_ok(&processing_read(want.clone())),
        connect_proto_ok(&processing_read(want.clone())),
    ])
    .await;
    let batch = client
        .internal_transfers
        .get_batch_by_key("rebalance-1", Some(params.legs))
        .await
        .unwrap();
    let unchecked = client
        .internal_transfers
        .get_batch_by_key("rebalance-1", None)
        .await
        .unwrap();
    assert_eq!(
        (batch.status.as_str(), batch.request_hash.as_deref()),
        ("processing", Some(&want[..]))
    );
    assert_eq!(unchecked.request_hash.as_deref(), Some(&want[..]));
    let sent = seen.lock().unwrap().clone();
    assert!(sent.iter().all(|(path, signed, _)| path == GET && *signed));
    let checked = GetInternalTransferBatchRequest::decode_from_slice(&sent[0].2).unwrap();
    assert_eq!(
        (
            checked.idempotency_key.as_str(),
            checked.request_id.as_str()
        ),
        ("rebalance-1", "")
    );
    assert_eq!(checked.expected_request_hash.as_deref(), Some(&want[..]));
    let plain = GetInternalTransferBatchRequest::decode_from_slice(&sent[1].2).unwrap();
    assert_eq!(plain.expected_request_hash, None);
}

/// Another request's batch is refused with
/// `ERROR_CODE_BATCH_REQUEST_HASH_MISMATCH`; a key no batch was submitted
/// under answers `ERROR_CODE_NOT_FOUND`; an abandoned key reads `abandoned`
/// with no fingerprint. None is retryable.
#[tokio::test]
async fn get_batch_by_key_refusals_and_an_abandoned_key() {
    let (client, _) = server(vec![
        transfer_error(
            "failed_precondition",
            400,
            ErrorCode::ERROR_CODE_BATCH_REQUEST_HASH_MISMATCH,
        ),
        transfer_error("not_found", 404, ErrorCode::ERROR_CODE_NOT_FOUND),
        connect_proto_ok(&GetInternalTransferBatchResponse {
            status: InternalTransferBatchStatus::BATCH_ABANDONED.into(),
            ..Default::default()
        }),
    ])
    .await;
    let mismatch = client
        .internal_transfers
        .get_batch_by_key("k", Some(batch_params("k").legs))
        .await
        .unwrap_err();
    assert!(mismatch.is_batch_request_hash_mismatch(), "{mismatch:?}");
    assert!(!mismatch.is_retryable(), "{mismatch:?}");
    let missing = client
        .internal_transfers
        .get_batch_by_key("unused", None)
        .await
        .unwrap_err();
    assert!(
        matches!(&missing, Error::Api { code, .. } if code == "ERROR_CODE_NOT_FOUND"),
        "{missing:?}"
    );
    assert!(!missing.is_retryable() && !missing.is_batch_request_hash_mismatch());
    let abandoned = client
        .internal_transfers
        .get_batch_by_key("abandoned-1", Some(batch_params("k").legs))
        .await
        .unwrap();
    assert_eq!(
        (
            abandoned.status.as_str(),
            abandoned.request_id.as_str(),
            abandoned.legs.len(),
            abandoned.request_hash
        ),
        ("abandoned", "", 0, None)
    );
}

/// A reply by key without a 32-byte fingerprint, or an abandoned one with a
/// fingerprint or a request ID, breaks the contract; a bad key or bad legs are
/// refused before sending.
#[tokio::test]
async fn get_batch_by_key_checks_the_reply_and_the_input() {
    let replies = [
        processing_read(Vec::new()),
        processing_read(vec![0; 31]),
        GetInternalTransferBatchResponse {
            status: InternalTransferBatchStatus::BATCH_ABANDONED.into(),
            request_hash: vec![0; 32],
            ..Default::default()
        },
        GetInternalTransferBatchResponse {
            status: InternalTransferBatchStatus::BATCH_ABANDONED.into(),
            request_id: "1".into(),
            ..Default::default()
        },
    ];
    for reply in replies {
        let (client, _) = server(vec![connect_proto_ok(&reply)]).await;
        let err = client
            .internal_transfers
            .get_batch_by_key("k", None)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
    }
    let (client, seen) = server(Vec::new()).await;
    let mut no_asset = batch_params("k").legs;
    no_asset[0].asset_id = 0;
    // A key the API's schema refuses carries its code; legs, which only make
    // the fingerprint, carry none.
    for (key, legs, coded) in [
        ("", None, true),
        ("k", Some(Vec::new()), false),
        ("k", Some(no_asset), false),
        (&*"k".repeat(129), None, true),
    ] {
        let err = client
            .internal_transfers
            .get_batch_by_key(key, legs)
            .await
            .unwrap_err();
        if coded {
            assert!(
                matches!(&err, Error::Api { code, answer: None, .. } if code == INVALID_REQUEST),
                "{err:?}"
            );
        } else {
            assert!(matches!(err, Error::Validation { .. }), "{err:?}");
        }
    }
    assert!(seen.lock().unwrap().is_empty());
}

/// A checked read whose reply carries another 32-byte `request_hash` breaks
/// the contract: it never answers another batch's outcome. An unchecked read
/// returns the stored hash as sent.
#[tokio::test]
async fn a_checked_read_refuses_another_requests_fingerprint() {
    let other = vec![0xab; 32];
    let (client, _) = server(vec![
        connect_proto_ok(&processing_read(other.clone())),
        connect_proto_ok(&processing_read(other.clone())),
    ])
    .await;
    let err = client
        .internal_transfers
        .get_batch_by_key("rebalance-1", Some(batch_params("rebalance-1").legs))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
    assert!(!err.is_batch_request_hash_mismatch());
    let unchecked = client
        .internal_transfers
        .get_batch_by_key("rebalance-1", None)
        .await
        .unwrap();
    assert_eq!(unchecked.request_hash, Some(other));
}
