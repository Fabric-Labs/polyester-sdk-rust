//! Public contract 1945423c (exchange release 0.93.3), through the public
//! services against a local server: account flows, batch internal transfers,
//! dust conversion, statement export files, exact balance history and the
//! new refusals.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok, pid};
use base64::Engine as _;
use buffa::Message as _;
use polyester::models::{
    BatchCreateInternalTransfersParams, InternalTransferBatchLeg, SubAccountScope,
};
use polyester::proto::chain::lifecycle::v1::{
    FlowDetailView, FlowParticipation, FlowSummaryView, GetAccountFlowRequest,
    GetAccountFlowResponse, ListAccountFlowsRequest, ListAccountFlowsResponse,
};
use polyester::proto::ledger::read::v1::{
    BalanceSeries, CreateStatementExportRequest, CreateStatementExportResponse,
    GetBalanceHistoryRequest, GetBalanceHistoryResponse, ListStatementExportsRequest,
    ListStatementExportsResponse, StatementExport, StatementExportStatus,
    StatementExportType as ProtoStatementExportType,
};
use polyester::proto::polyester::r#type::v1::U128;
use polyester::proto::transfer::v1::{
    BatchCreateInternalTransfersRequest, BatchCreateInternalTransfersResponse,
    CreateDustConversionRequest, CreateDustConversionResponse, DustConversion, DustConversionState,
    GetInternalTransferBatchRequest, GetInternalTransferBatchResponse,
    InternalTransferBatchLegResult, InternalTransferBatchLegStatus, InternalTransferBatchStatus,
    ListDustConversionsRequest, ListDustConversionsResponse, QuoteDustConversionRequest,
    QuoteDustConversionResponse, ResolvedDestination, internal_transfer_batch_leg,
};
use polyester::public_id::IdKind;
use polyester::services::CreateStatementExportOptions;
use polyester::{AssetAmount, Client, Config, Error, QuantityDomain};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const SIGNED_HEADER: &str = "X-API-KEY-ID";
const DEFAULT_SUB: &str = "acc_Bht3tfQZv8E";

/// Each request a server saw: its path, whether it was signed, and its body.
type Seen = Arc<Mutex<Vec<(String, bool, Vec<u8>)>>>;

async fn server(reply: impl Fn(&str) -> HttpScript + Send + Sync + 'static) -> (Client, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let http = MockHttpServer::spawn(move |request| {
        log.lock().unwrap().push((
            request.path.clone(),
            request.has_header(SIGNED_HEADER),
            request.body.clone(),
        ));
        reply(&request.path)
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        default_sub_account_id: Some(DEFAULT_SUB.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .unwrap();
    // The server lives as long as the test: leak it with the client.
    std::mem::forget(http);
    (client, seen)
}

fn default_sub() -> u64 {
    polyester::codecs::scalars::parse_account_id(DEFAULT_SUB, "s").unwrap()
}

fn requests(seen: &Seen) -> Vec<(String, bool, Vec<u8>)> {
    std::mem::take(&mut *seen.lock().unwrap())
}

fn u128(value: u128) -> U128 {
    U128 {
        hi: (value >> 64) as u64,
        lo: value as u64,
        ..Default::default()
    }
}

fn json_body(status: u16, body: serde_json::Value) -> HttpScript {
    let body = body.to_string();
    HttpScript::Raw {
        status,
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.into_bytes(),
    }
}

fn connect_error(code: &str, detail_type: &str, detail: Vec<u8>) -> HttpScript {
    let status = match code {
        "resource_exhausted" => 429,
        "invalid_argument" | "failed_precondition" => 400,
        _ => 500,
    };
    json_body(
        status,
        json!({"code": code, "message": "refused", "details": [{
            "type": detail_type,
            "value": base64::engine::general_purpose::STANDARD.encode(detail),
        }]}),
    )
}

/// The account flow reads are signed, take the default sub-account, send the
/// request's filters, and refuse a page size above the contract's 500 before
/// sending.
#[tokio::test]
async fn account_flow_reads_are_signed_and_scoped() {
    let (client, seen) = server(|path| match path {
        "/chain.lifecycle.v1.LifecycleReadService/ListAccountFlows" => {
            connect_proto_ok(&ListAccountFlowsResponse {
                flows: vec![FlowSummaryView {
                    flow_id: "flow_a".into(),
                    participation: FlowParticipation::PARTICIPATION_RECIPIENT.into(),
                    ..Default::default()
                }],
                next_page_token: "next".into(),
                ..Default::default()
            })
        }
        _ => connect_proto_ok(&GetAccountFlowResponse {
            flow: FlowDetailView {
                summary: FlowSummaryView {
                    flow_id: "flow_a".into(),
                    participation: FlowParticipation::PARTICIPATION_OWNER.into(),
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }),
    })
    .await;

    let page = client
        .lifecycle
        .list_account_flows(ListAccountFlowsRequest {
            limit: 500,
            participation: FlowParticipation::PARTICIPATION_RECIPIENT.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(page.flows[0].participation, "recipient");
    assert_eq!(page.next_page_token, "next");
    let flow = client
        .lifecycle
        .get_account_flow("flow_a", SubAccountScope::Id(77))
        .await
        .unwrap();
    assert_eq!(flow.summary.participation, "owner");

    let sent = requests(&seen);
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|(_, signed, _)| *signed));
    let list = ListAccountFlowsRequest::decode_from_slice(&sent[0].2).unwrap();
    assert_eq!(list.subaccount_id, Some(default_sub()));
    assert_eq!(list.limit, 500);
    assert_eq!(
        list.participation,
        FlowParticipation::PARTICIPATION_RECIPIENT
    );
    let get = GetAccountFlowRequest::decode_from_slice(&sent[1].2).unwrap();
    assert_eq!(
        (get.subaccount_id, get.flow_id.as_str()),
        (Some(77), "flow_a")
    );

    let too_many = client
        .lifecycle
        .list_account_flows(ListAccountFlowsRequest {
            limit: 501,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(too_many, Error::Validation(_)), "{too_many:?}");
    assert!(matches!(
        client
            .lifecycle
            .get_account_flow(" ", SubAccountScope::Default)
            .await,
        Err(Error::Validation(_))
    ));
    assert!(requests(&seen).is_empty(), "refused calls were sent");
}

/// Each ID filter of `list_account_flows` follows its contract rule (at most
/// 100 unique, positive IDs): a breaking filter is refused before anything
/// is sent, and exactly 100 distinct IDs are sent as given.
#[tokio::test]
async fn account_flow_id_filters_follow_the_contract_rule() {
    let (client, seen) = server(|_| connect_proto_ok(&ListAccountFlowsResponse::default())).await;
    type Setter = fn(&mut ListAccountFlowsRequest, Vec<u32>);
    let filters: [(&str, Setter); 3] = [
        ("polyester_chain_ids", |r, ids| r.polyester_chain_ids = ids),
        ("zipped_asset_ids", |r, ids| r.zipped_asset_ids = ids),
        ("unified_asset_ids", |r, ids| r.unified_asset_ids = ids),
    ];
    for (field, set) in filters {
        for (ids, want) in [
            (
                (1..=101).collect::<Vec<u32>>(),
                format!("{field} holds at most 100 IDs, not 101"),
            ),
            (vec![3, 0], format!("{field} IDs must be positive")),
            (vec![5, 7, 5], format!("{field} repeats 5")),
        ] {
            let mut req = ListAccountFlowsRequest::default();
            set(&mut req, ids);
            let err = client.lifecycle.list_account_flows(req).await.unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{field}: {err:?}");
            assert!(err.to_string().contains(&want), "{field}: {err}");
        }
        assert!(
            requests(&seen).is_empty(),
            "{field}: a refused filter was sent"
        );
        let mut req = ListAccountFlowsRequest::default();
        set(&mut req, (1..=100).collect());
        client.lifecycle.list_account_flows(req).await.unwrap();
        let sent = requests(&seen);
        assert_eq!(sent.len(), 1, "{field}");
        let got = ListAccountFlowsRequest::decode_from_slice(&sent[0].2).unwrap();
        let ids = match field {
            "polyester_chain_ids" => got.polyester_chain_ids,
            "zipped_asset_ids" => got.zipped_asset_ids,
            _ => got.unified_asset_ids,
        };
        assert_eq!(ids, (1..=100).collect::<Vec<u32>>(), "{field}");
    }
}

fn leg(asset_id: u32, amount: &str) -> InternalTransferBatchLeg {
    InternalTransferBatchLeg {
        asset_id,
        quantity: AssetAmount::from_decimal_str(
            amount,
            18,
            QuantityDomain::LedgerE18,
            Some(asset_id),
        )
        .unwrap(),
        quantity_scale: None,
        subaccount_id: SubAccountScope::Default,
        destination_account_id: None,
        destination_subaccount_id: None,
        destination_smart_account_address: Some(
            "0x2222222222222222222222222222222222222222".into(),
        ),
    }
}

const BATCH_ID: &str = "92640625967207661803151833376978068587";

/// A batch sends every leg exactly, in order, with the source sub-account of
/// each leg and one idempotency key; the reply reads leg by leg, and the
/// batch reads back by its request ID.
/// Every failure of a batch create is an unknown outcome this SDK does not
/// retry, whatever the answer: a 503 `unavailable` with a typed pre-admission
/// code included, as well as a 502 or 504, rate limits, typed refusals and
/// REST problems. Each keeps the answer's status and Retry-After, and is sent
/// once: the caller retries under the same idempotency key and legs.
#[tokio::test]
async fn batch_transfer_failures_are_unknown_outcomes() {
    use polyester::proto::chain::withdraw::v1::{
        ErrorCode as WithdrawCode, ErrorDetail as WithdrawDetail,
    };
    use polyester::proto::transfer::v1::{ErrorCode as TransferCode, ErrorDetail};
    let b64 = |bytes: Vec<u8>| base64::engine::general_purpose::STANDARD_NO_PAD.encode(bytes);
    let typed = |connect: &str, code: TransferCode| {
        json!({
            "code": connect,
            "message": "refused",
            "details": [{
                "type": "transfer.v1.ErrorDetail",
                "value": b64(ErrorDetail { code: code.into(), ..Default::default() }.encode_to_vec()),
            }],
        })
        .to_string()
    };
    let problem = r#"{"type":"https://polyester.dev/problems/service-unavailable","title":"Service Unavailable","status":503,"code":"SERVICE_UNAVAILABLE"}"#;
    let transfer = |code: TransferCode| {
        json!({
            "code": "unavailable",
            "message": "try again",
            "details": [{
                "type": "transfer.v1.ErrorDetail",
                "value": b64(ErrorDetail { code: code.into(), ..Default::default() }.encode_to_vec()),
            }],
        })
        .to_string()
    };
    let withdraw = json!({
        "code": "unavailable",
        "message": "try again",
        "details": [{
            "type": "chain.withdraw.v1.ErrorDetail",
            "value": b64(WithdrawDetail {
                code: WithdrawCode::ERROR_CODE_SERVICE_UNAVAILABLE.into(),
                ..Default::default()
            }
            .encode_to_vec()),
        }],
    })
    .to_string();
    let json = "application/json";
    let detail_json = |code: TransferCode| {
        json!({
            "type": "transfer.v1.ErrorDetail",
            "value": b64(ErrorDetail { code: code.into(), ..Default::default() }.encode_to_vec()),
        })
    };
    let service = detail_json(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE);
    let no_code = json!({"message": "try again", "details": [service.clone()]}).to_string();
    let unknown_code =
        json!({"code": "not_a_code", "message": "try again", "details": [service.clone()]})
            .to_string();
    let capitals =
        json!({"code": "UNAVAILABLE", "message": "try again", "details": [service.clone()]})
            .to_string();
    let conflicting = json!({
        "code": "unavailable",
        "message": "try again",
        "details": [service.clone(), detail_json(TransferCode::ERROR_CODE_CAPITAL_VIEW_UNAVAILABLE)],
    })
    .to_string();
    let twice = json!({
        "code": "unavailable",
        "message": "try again",
        "details": [service.clone(), service.clone()],
    })
    .to_string();
    let service_detail = service.to_string();
    let with_entry = |entry: &str| {
        format!(
            r#"{{"code":"unavailable","message":"try again","details":[{service_detail},{entry}]}}"#
        )
    };
    let type_only = with_entry(r#"{"type":"transfer.v1.ErrorDetail"}"#);
    let null_value = with_entry(r#"{"type":"transfer.v1.ErrorDetail","value":null}"#);
    let no_type = with_entry(r#"{"value":"CBc"}"#);
    let dup_last = format!(
        r#"{{"code":"internal","code":"unavailable","message":"try again","details":[{service_detail}]}}"#
    );
    let dup_same = format!(
        r#"{{"code":"unavailable","code":"unavailable","message":"try again","details":[{service_detail}]}}"#
    );
    let with_foreign = json!({
        "code": "unavailable",
        "message": "try again",
        "details": [service, {
            "type": "chain.withdraw.v1.ErrorDetail",
            "value": b64(WithdrawDetail {
                code: WithdrawCode::ERROR_CODE_SERVICE_UNAVAILABLE.into(),
                ..Default::default()
            }
            .encode_to_vec()),
        }],
    })
    .to_string();
    let cases: Vec<(&str, u16, &str, String, bool)> = vec![
        (
            "typed service",
            503,
            json,
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        (
            "typed shard",
            503,
            json,
            transfer(TransferCode::ERROR_CODE_ACCOUNT_SHARD_UNAVAILABLE),
            false,
        ),
        (
            "typed funds lock conflict",
            409,
            json,
            typed("aborted", TransferCode::ERROR_CODE_FUNDS_LOCK_CONFLICT),
            false,
        ),
        (
            "other transfer code",
            503,
            json,
            transfer(TransferCode::ERROR_CODE_CAPITAL_VIEW_UNAVAILABLE),
            false,
        ),
        (
            "504",
            504,
            json,
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        (
            "502",
            502,
            json,
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        ("foreign detail type", 503, json, withdraw, false),
        (
            "generic JSON",
            503,
            json,
            r#"{"error":"ERROR_CODE_SERVICE_UNAVAILABLE"}"#.to_owned(),
            false,
        ),
        (
            "code in the message only",
            503,
            json,
            r#"{"code":"unavailable","message":"ERROR_CODE_SERVICE_UNAVAILABLE"}"#.to_owned(),
            false,
        ),
        // The typed ConnectRPC refusal is read from its body alone: the
        // answer's Content-Type plays no part.
        (
            "typed, json with charset",
            503,
            "application/json; charset=utf-8",
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        (
            "typed, JSON in capitals",
            503,
            "Application/JSON",
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        (
            "typed, problem+json",
            503,
            "application/problem+json",
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        (
            "typed, jsonx",
            503,
            "application/jsonx",
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        (
            "typed, text/plain",
            503,
            "text/plain",
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        (
            "typed, vendor JSON",
            503,
            "application/vnd.polyester+json",
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        (
            "typed, proto",
            503,
            "application/proto",
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        (
            "typed, combined Content-Type",
            503,
            "application/json, application/problem+json",
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        // The ConnectRPC code must be on the wire, exactly `unavailable`:
        // never inferred from the HTTP status.
        ("no wire code", 503, json, no_code.clone(), false),
        (
            "no wire code, text/plain",
            503,
            "text/plain",
            no_code.clone(),
            false,
        ),
        ("unknown wire code", 503, json, unknown_code.clone(), false),
        (
            "unknown wire code, text/plain",
            503,
            "text/plain",
            unknown_code.clone(),
            false,
        ),
        (
            "unknown wire code, no Content-Type",
            503,
            "",
            unknown_code,
            false,
        ),
        (
            "no wire code, no Content-Type",
            503,
            "",
            no_code.clone(),
            false,
        ),
        ("wire code in capitals", 503, json, capitals, false),
        // The answer cannot forge the SDK's record of the wire code.
        (
            "forged wire-code header",
            503,
            "spoof",
            no_code.clone(),
            false,
        ),
        (
            "forged wire-code trailer",
            503,
            "spoof-trailer",
            no_code.clone(),
            false,
        ),
        // Nor its record of the answer's status.
        (
            "forged status on a 502",
            502,
            "spoof-status",
            transfer(TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE),
            false,
        ),
        // Exactly one typed detail, with an admission code.
        ("conflicting typed details", 503, json, conflicting, false),
        ("the typed detail twice", 503, json, twice, false),
        (
            "typed detail with a foreign one",
            503,
            json,
            with_foreign,
            false,
        ),
        // Every raw entry counts, decodable or not.
        (
            "a second entry with only a type",
            503,
            json,
            type_only,
            false,
        ),
        (
            "a second entry with a null value",
            503,
            json,
            null_value,
            false,
        ),
        ("a second entry without a type", 503, json, no_type, false),
        // A duplicated wire code is ambiguous, whichever value comes last.
        (
            "duplicate code, unavailable last",
            503,
            json,
            dup_last,
            false,
        ),
        (
            "duplicate code, unavailable twice",
            503,
            json,
            dup_same,
            false,
        ),
        // Every other failure is an unknown outcome, whatever it maps to.
        (
            "rate limit",
            429,
            json,
            typed(
                "resource_exhausted",
                TransferCode::ERROR_CODE_RATE_LIMIT_EXCEEDED,
            ),
            false,
        ),
        (
            "typed refusal",
            400,
            json,
            typed("invalid_argument", TransferCode::ERROR_CODE_INVALID_REQUEST),
            false,
        ),
        (
            "idempotency conflict",
            409,
            json,
            typed(
                "already_exists",
                TransferCode::ERROR_CODE_IDEMPOTENCY_CONFLICT,
            ),
            false,
        ),
        // A REST problem never counts as the pre-admission refusal, whatever
        // its media type.
        (
            "problem+json",
            503,
            "application/problem+json",
            problem.to_owned(),
            false,
        ),
        (
            "problem+json with parameters",
            503,
            "Application/Problem+JSON; charset=utf-8",
            problem.to_owned(),
            false,
        ),
        (
            "problem+json-gateway",
            503,
            "application/problem+json-gateway",
            problem.to_owned(),
            false,
        ),
        ("plain JSON problem", 503, json, problem.to_owned(), false),
        (
            "vendor JSON",
            503,
            "application/vnd.polyester+json",
            problem.to_owned(),
            false,
        ),
    ];
    for (case, status, content_type, body, retryable) in cases {
        let content_type = content_type.to_owned();
        let (client, seen) = server(move |_| {
            let mut headers = vec![
                ("Content-Length".into(), body.len().to_string()),
                ("Retry-After".into(), "2".into()),
            ];
            if let Some(forged) = content_type.strip_prefix("spoof") {
                headers.push(("Content-Type".into(), "application/json".into()));
                let forged: &[(&str, &str)] = match forged {
                    "" => &[("polyester-sdk-wire-code", "unavailable")],
                    "-trailer" => &[("Trailer-polyester-sdk-wire-code", "unavailable")],
                    _ => &[
                        ("polyester-sdk-answer-status", "503"),
                        ("Trailer-polyester-sdk-answer-status", "503"),
                    ],
                };
                headers.extend(forged.iter().map(|(k, v)| ((*k).into(), (*v).into())));
            } else if !content_type.is_empty() {
                headers.push(("Content-Type".into(), content_type.clone()));
            }
            HttpScript::Raw {
                status,
                headers,
                body: body.as_bytes().to_vec(),
            }
        })
        .await;
        let err = client
            .internal_transfers
            .batch_create(BatchCreateInternalTransfersParams {
                legs: vec![leg(1, "0.5")],
                idempotency_key: "rebalance-2".into(),
            })
            .await
            .unwrap_err();
        assert!(!retryable, "{case}");
        assert!(!err.is_retryable(), "{case}: {err:?}");
        assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
        assert!(
            !matches!(
                &err,
                Error::AdmissionUnavailable { .. } | Error::RateLimit { .. } | Error::Api { .. }
            ),
            "{case}: {err:?}"
        );
        assert_eq!(
            err.answer().map(|a| a.status),
            Some(status),
            "{case}: {err:?}"
        );
        assert_eq!(err.retry_after(), Some(2.0), "{case}: {err:?}");
        assert_eq!(seen.lock().unwrap().len(), 1, "{case}: sent once");
    }
}

/// A batch create's unknown outcome keeps the failure's structured code as
/// mapped, and the answer's real status and Retry-After, also when the
/// answer itself breaks the contract.
#[tokio::test]
async fn batch_transfer_failures_keep_their_code_and_answer() {
    use polyester::proto::polyester::api::v1::{RequestErrorCode, RequestErrorDetail};
    use polyester::proto::transfer::v1::{ErrorCode as TransferCode, ErrorDetail};
    let b64 = |bytes: Vec<u8>| base64::engine::general_purpose::STANDARD_NO_PAD.encode(bytes);
    let cases: Vec<(&str, u16, &str, String, Option<&str>)> = vec![
        (
            "REST MFA elevation",
            403,
            "application/problem+json",
            json!({
                "type": "https://polyester.dev/problems/auth-mfa-elevation-required",
                "title": "MFA Elevation Required",
                "status": 403,
                "code": "AUTH_MFA_ELEVATION_REQUIRED",
                "detail": "complete an MFA challenge",
            })
            .to_string(),
            Some("AUTH_MFA_ELEVATION_REQUIRED"),
        ),
        (
            "typed transfer permission",
            403,
            "application/json",
            json!({
                "code": "permission_denied",
                "message": "denied",
                "details": [{
                    "type": "transfer.v1.ErrorDetail",
                    "value": b64(ErrorDetail {
                        code: TransferCode::ERROR_CODE_PERMISSION_DENIED.into(),
                        ..Default::default()
                    }
                    .encode_to_vec()),
                }],
            })
            .to_string(),
            Some("ERROR_CODE_PERMISSION_DENIED"),
        ),
        (
            "rate-limit problem on a 500",
            500,
            "application/problem+json",
            json!({
                "type": "https://polyester.dev/problems/rate-limit-exceeded",
                "title": "Too Many Requests",
                "status": 500,
                "code": "RATE_LIMIT_EXCEEDED",
                "rateLimit": {"reason": "QUOTA_EXCEEDED", "retryAfterMs": "2000"},
            })
            .to_string(),
            // As the SDK maps the REST rate-limit code.
            Some("ERROR_CODE_RATE_LIMIT_EXCEEDED"),
        ),
        (
            "genuine 429",
            429,
            "application/json",
            json!({
                "code": "resource_exhausted",
                "message": "slow down",
                "details": [{
                    "type": "transfer.v1.ErrorDetail",
                    "value": b64(ErrorDetail {
                        code: TransferCode::ERROR_CODE_RATE_LIMIT_EXCEEDED.into(),
                        ..Default::default()
                    }
                    .encode_to_vec()),
                }],
            })
            .to_string(),
            Some("ERROR_CODE_RATE_LIMIT_EXCEEDED"),
        ),
        (
            "typed reason on a 504 deadline_exceeded",
            504,
            "application/json",
            json!({
                "code": "deadline_exceeded",
                "message": "try again",
                "details": [{
                    "type": "transfer.v1.ErrorDetail",
                    "value": b64(ErrorDetail {
                        code: TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE.into(),
                        ..Default::default()
                    }
                    .encode_to_vec()),
                }],
            })
            .to_string(),
            Some("ERROR_CODE_SERVICE_UNAVAILABLE"),
        ),
        (
            "typed reason on a 504",
            504,
            "application/json",
            json!({
                "code": "unavailable",
                "message": "try again",
                "details": [{
                    "type": "transfer.v1.ErrorDetail",
                    "value": b64(ErrorDetail {
                        code: TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE.into(),
                        ..Default::default()
                    }
                    .encode_to_vec()),
                }],
            })
            .to_string(),
            Some("ERROR_CODE_SERVICE_UNAVAILABLE"),
        ),
        (
            "size refusal without its limit",
            429,
            "application/json",
            json!({
                "code": "resource_exhausted",
                "message": "request too large",
                "details": [{
                    "type": "polyester.api.v1.RequestErrorDetail",
                    "value": b64(RequestErrorDetail {
                        code: RequestErrorCode::REQUEST_TOO_LARGE.into(),
                        ..Default::default()
                    }
                    .encode_to_vec()),
                }],
            })
            .to_string(),
            // Kept as a diagnostic code, never as a final size refusal.
            Some("REQUEST_TOO_LARGE"),
        ),
    ];
    for (case, status, content_type, body, code) in cases {
        let content_type = content_type.to_owned();
        let (client, _) = server(move |_| HttpScript::Raw {
            status,
            headers: vec![
                ("Content-Type".into(), content_type.clone()),
                ("Content-Length".into(), body.len().to_string()),
                ("Retry-After".into(), "2".into()),
            ],
            body: body.as_bytes().to_vec(),
        })
        .await;
        let err = client
            .internal_transfers
            .batch_create(BatchCreateInternalTransfersParams {
                legs: vec![leg(1, "0.5")],
                idempotency_key: "rebalance-3".into(),
            })
            .await
            .unwrap_err();
        assert!(err.mutation_outcome_unknown(), "{case}: {err:?}");
        assert!(!err.is_retryable(), "{case}: {err:?}");
        assert_eq!(
            err.answer().map(|a| a.status),
            Some(status),
            "{case}: {err:?}"
        );
        assert_eq!(err.retry_after(), Some(2.0), "{case}: {err:?}");
        if let Some(code) = code {
            assert!(
                matches!(&err, Error::Server { code: Some(c), .. } if c == code),
                "{case}: {err:?}"
            );
        }
        assert!(!err.is_request_too_large(), "{case}: {err:?}");
    }
}

/// A decoded batch reply that breaks the contract (here, without its leg
/// results) is an unknown outcome that keeps the answer's status and
/// Retry-After, like every other failure of the call.
#[tokio::test]
async fn batch_transfer_contract_breaking_reply_keeps_its_answer() {
    let body = BatchCreateInternalTransfersResponse {
        request_id: BATCH_ID.into(),
        status: InternalTransferBatchStatus::BATCH_ACCEPTED.into(),
        ..Default::default()
    }
    .encode_to_vec();
    let (client, _) = server(move |_| HttpScript::Raw {
        status: 200,
        headers: vec![
            ("Content-Type".into(), "application/proto".into()),
            ("Content-Length".into(), body.len().to_string()),
            ("Retry-After".into(), "2".into()),
        ],
        body: body.clone(),
    })
    .await;
    let err = client
        .internal_transfers
        .batch_create(BatchCreateInternalTransfersParams {
            legs: vec![leg(1, "0.5")],
            idempotency_key: "rebalance-4".into(),
        })
        .await
        .unwrap_err();
    assert!(err.mutation_outcome_unknown(), "{err:?}");
    assert!(!err.is_retryable(), "{err:?}");
    assert_eq!(err.answer().map(|a| a.status), Some(200), "{err:?}");
    assert_eq!(err.retry_after(), Some(2.0), "{err:?}");
}

#[tokio::test]
async fn batch_transfer_sends_exact_legs_and_reads_each_outcome() {
    let leg_result = |index: u32, status: InternalTransferBatchLegStatus, flow: &str| {
        InternalTransferBatchLegResult {
            leg_index: index,
            status: status.into(),
            transfer_id: format!("9264062596720766180315183337697806858{index}"),
            flow_id: flow.into(),
            asset_id: 1,
            amount_e18: u128(500_000_000_000_000_000).into(),
            ..Default::default()
        }
    };
    let (client, seen) = server(move |path| match path {
        "/transfer.v1.InternalTransferService/BatchCreateInternalTransfers" => {
            connect_proto_ok(&BatchCreateInternalTransfersResponse {
                request_id: BATCH_ID.into(),
                status: InternalTransferBatchStatus::BATCH_PROCESSING.into(),
                legs: vec![
                    leg_result(0, InternalTransferBatchLegStatus::LEG_PROCESSING, ""),
                    leg_result(1, InternalTransferBatchLegStatus::LEG_PROCESSING, ""),
                ],
                ..Default::default()
            })
        }
        _ => connect_proto_ok(&GetInternalTransferBatchResponse {
            request_id: BATCH_ID.into(),
            status: InternalTransferBatchStatus::BATCH_ACCEPTED.into(),
            legs: vec![
                InternalTransferBatchLegResult {
                    credited_at_ts_ns: 1_763_330_000_000_000_000,
                    asset_code: "BTC".into(),
                    destination: ResolvedDestination {
                        root_account_id: 4940726176876722577,
                        account_id: 4940726176876722577,
                        smart_account_address: "0x2222222222222222222222222222222222222222".into(),
                        ..Default::default()
                    }
                    .into(),
                    ..leg_result(0, InternalTransferBatchLegStatus::LEG_CREDITED, "flow_t0")
                },
                InternalTransferBatchLegResult {
                    credited_at_ts_ns: 1_763_330_000_000_000_001,
                    asset_code: "BTC".into(),
                    destination: ResolvedDestination {
                        root_account_id: 4940726176876722577,
                        account_id: 4940726176876722577,
                        smart_account_address: "0x2222222222222222222222222222222222222222".into(),
                        ..Default::default()
                    }
                    .into(),
                    ..leg_result(1, InternalTransferBatchLegStatus::LEG_CREDITED, "flow_t1")
                },
            ],
            ..Default::default()
        }),
    })
    .await;
    let mut second = leg(3, "0.000000000000000001");
    second.subaccount_id = SubAccountScope::Main;
    second.destination_smart_account_address = None;
    second.destination_subaccount_id = Some("acc_Bht3tfQZv8E".into());
    let result = client
        .internal_transfers
        .batch_create(BatchCreateInternalTransfersParams {
            legs: vec![leg(1, "0.5"), second],
            idempotency_key: "rebalance-1".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        (result.request_id.as_str(), result.status.as_str()),
        (BATCH_ID, "processing")
    );
    assert_eq!(result.legs[0].status, "processing");
    assert_eq!(result.legs[1].flow_id, "");
    assert_eq!(
        result.legs[0].quantity.as_ref().map(AssetAmount::as_scaled),
        Some(500_000_000_000_000_000)
    );

    let read = client
        .internal_transfers
        .get_batch(&result.request_id)
        .await
        .unwrap();
    assert_eq!(read.status, "accepted");
    let legs: Vec<_> = read
        .legs
        .iter()
        .map(|l| (l.status.as_str(), l.flow_id.as_str(), l.credited_at_ts_ns))
        .collect();
    assert_eq!(
        legs,
        [
            ("credited", "flow_t0", 1_763_330_000_000_000_000),
            ("credited", "flow_t1", 1_763_330_000_000_000_001)
        ]
    );

    let sent = requests(&seen);
    assert_eq!(sent.len(), 2);
    let (path, signed, body) = &sent[0];
    assert_eq!(
        path,
        "/transfer.v1.InternalTransferService/BatchCreateInternalTransfers"
    );
    assert!(signed);
    let req = BatchCreateInternalTransfersRequest::decode_from_slice(body).unwrap();
    assert_eq!(req.idempotency_key, "rebalance-1");
    assert_eq!(req.legs.len(), 2);
    let amount = |i: usize| {
        let a = req.legs[i].amount_e18.as_option().unwrap();
        (u128::from(a.hi) << 64) | u128::from(a.lo)
    };
    assert_eq!(amount(0), 500_000_000_000_000_000);
    assert_eq!(amount(1), 1);
    assert_eq!(req.legs[0].subaccount_id, default_sub());
    assert_eq!(req.legs[1].subaccount_id, 0);
    assert!(matches!(
        req.legs[1].destination,
        Some(internal_transfer_batch_leg::Destination::DestinationSubaccountId(id)) if id == default_sub()
    ));
    let (path, signed, body) = &sent[1];
    assert_eq!(
        path,
        "/transfer.v1.InternalTransferService/GetInternalTransferBatch"
    );
    assert!(signed);
    let req = GetInternalTransferBatchRequest::decode_from_slice(body).unwrap();
    assert_eq!(req.request_id, BATCH_ID);
}

/// A batch the contract refuses is refused before sending: no legs, more than
/// 500, a bad idempotency key, a leg without an asset or with other than one
/// destination, and an amount finer than 18 decimals. A batch read refuses a
/// request ID that breaks the contract's `^[1-9][0-9]*$` (1 to 39 digits).
#[tokio::test]
async fn batch_transfer_refuses_out_of_contract_input_before_sending() {
    let (client, seen) = server(|_| HttpScript::NotFound).await;
    let params =
        |legs: Vec<InternalTransferBatchLeg>, key: &str| BatchCreateInternalTransfersParams {
            legs,
            idempotency_key: key.into(),
        };
    let mut no_asset = leg(1, "1");
    no_asset.asset_id = 0;
    let mut two_destinations = leg(1, "1");
    two_destinations.destination_account_id = Some("Bht3tfQZv8E".into());
    let mut none = leg(1, "1");
    none.destination_smart_account_address = None;
    let mut fine = leg(1, "1");
    fine.quantity =
        AssetAmount::from_scaled(1, Some(19), QuantityDomain::LedgerE18, Some(1)).unwrap();
    // The API's own mistakes carry its code, before sending; the others,
    // which it never sees, are `Error::Validation`.
    const INVALID_REQUEST: Option<&str> = Some("ERROR_CODE_INVALID_REQUEST");
    let cases = vec![
        ("no legs", params(vec![], "k"), INVALID_REQUEST),
        (
            "501 legs",
            params(vec![leg(1, "1"); 501], "k"),
            INVALID_REQUEST,
        ),
        ("empty key", params(vec![leg(1, "1")], ""), INVALID_REQUEST),
        (
            "long key",
            params(vec![leg(1, "1")], &"k".repeat(129)),
            INVALID_REQUEST,
        ),
        ("no asset", params(vec![no_asset], "k"), INVALID_REQUEST),
        (
            "two destinations",
            params(vec![two_destinations], "k"),
            None,
        ),
        ("no destination", params(vec![none], "k"), INVALID_REQUEST),
        ("19 decimals", params(vec![fine], "k"), None),
    ];
    for (label, params, code) in cases {
        let err = client
            .internal_transfers
            .batch_create(params)
            .await
            .unwrap_err();
        match code {
            None => assert!(matches!(err, Error::Validation(_)), "{label}: {err:?}"),
            Some(code) => assert!(
                matches!(&err, Error::Api { code: got, answer: None, .. } if got == code),
                "{label}: {err:?}"
            ),
        }
    }
    let forty_digits = "1".repeat(40);
    for request_id in [
        "",
        "0",
        "01",
        " 1",
        "1 ",
        "12a",
        "-1",
        "١",
        forty_digits.as_str(),
    ] {
        let err = client
            .internal_transfers
            .get_batch(request_id)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::Api { code, answer: None, .. } if code == "ERROR_CODE_INVALID_REQUEST"),
            "{request_id:?}: {err:?}"
        );
    }
    assert!(requests(&seen).is_empty(), "refused calls were sent");

    // 500 legs and a 128-character key reach the wire (the server 404s), and
    // so does a 39-digit request ID.
    let most = params(vec![leg(1, "1"); 500], &"k".repeat(128));
    assert!(client.internal_transfers.batch_create(most).await.is_err());
    assert!(
        client
            .internal_transfers
            .get_batch(&"9".repeat(39))
            .await
            .is_err()
    );
    assert_eq!(requests(&seen).len(), 2);
}

/// Quote, convert and list dust: signed, scoped, and refused before sending
/// where the contract refuses.
#[tokio::test]
async fn dust_conversion_round_trip() {
    let (client, seen) = server(|path| match path {
        "/transfer.v1.DustConversionService/QuoteDustConversion" => {
            connect_proto_ok(&QuoteDustConversionResponse {
                quote_id: Some("dq_1".into()),
                target_asset_id: 3,
                payout_e18: u128(5_390_000_000_000_000_000).into(),
                ..Default::default()
            })
        }
        "/transfer.v1.DustConversionService/CreateDustConversion" => {
            connect_proto_ok(&CreateDustConversionResponse {
                conversion: DustConversion {
                    conversion_id: "42".into(),
                    quote_id: "dq_1".into(),
                    state: DustConversionState::DUST_CONVERSION_STATE_PROCESSING.into(),
                    target_asset_id: 3,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            })
        }
        _ => connect_proto_ok(&ListDustConversionsResponse::default()),
    })
    .await;
    let quote = client
        .dust
        .quote(3, SubAccountScope::Default)
        .await
        .unwrap();
    assert_eq!(quote.quote_id.as_deref(), Some("dq_1"));
    assert_eq!(quote.payout.as_scaled(), 5_390_000_000_000_000_000);
    let conversion = client
        .dust
        .convert("dq_1", "dust-1", SubAccountScope::Id(5))
        .await
        .unwrap();
    assert_eq!(
        (conversion.conversion_id.as_str(), conversion.state.as_str()),
        ("cnv_j", "processing")
    );
    client
        .dust
        .list_conversions(100, Some("p"), SubAccountScope::Main)
        .await
        .unwrap();

    let sent = requests(&seen);
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|(_, signed, _)| *signed));
    let q = QuoteDustConversionRequest::decode_from_slice(&sent[0].2).unwrap();
    assert_eq!((q.subaccount_id, q.target_asset_id), (default_sub(), 3));
    let c = CreateDustConversionRequest::decode_from_slice(&sent[1].2).unwrap();
    assert_eq!(
        (
            c.subaccount_id,
            c.quote_id.as_str(),
            c.idempotency_key.as_str()
        ),
        (5, "dq_1", "dust-1")
    );
    let l = ListDustConversionsRequest::decode_from_slice(&sent[2].2).unwrap();
    assert_eq!(
        (l.subaccount_id, l.limit, l.page_token.as_str()),
        (0, 100, "p")
    );

    for err in [
        client
            .dust
            .quote(0, SubAccountScope::Default)
            .await
            .map(|_| ()),
        client
            .dust
            .convert("", "k", SubAccountScope::Default)
            .await
            .map(|_| ()),
        client
            .dust
            .convert(&"q".repeat(65), "k", SubAccountScope::Default)
            .await
            .map(|_| ()),
        client
            .dust
            .convert("dq", &"k".repeat(129), SubAccountScope::Default)
            .await
            .map(|_| ()),
        client
            .dust
            .get_conversion("042", SubAccountScope::Default)
            .await
            .map(|_| ()),
        client
            .dust
            .get_conversion("4x", SubAccountScope::Default)
            .await
            .map(|_| ()),
        client
            .dust
            .get_conversion(&"9".repeat(40), SubAccountScope::Default)
            .await
            .map(|_| ()),
        client
            .dust
            .list_conversions(101, None, SubAccountScope::Default)
            .await
            .map(|_| ()),
        client
            .dust
            .list_conversions(0, Some(&"p".repeat(257)), SubAccountScope::Default)
            .await
            .map(|_| ()),
        client
            .dust
            .list_balances(0, SubAccountScope::Id(0))
            .await
            .map(|_| ()),
    ] {
        assert!(matches!(err, Err(Error::Validation(_))), "{err:?}");
    }
    assert!(requests(&seen).is_empty(), "refused calls were sent");
}

fn export(id: u64) -> StatementExport {
    StatementExport {
        export_id: id,
        status: StatementExportStatus::STATEMENT_EXPORT_STATUS_QUEUED.into(),
        idempotency_key: "statement-2026".into(),
        r#type: ProtoStatementExportType::LEDGER.into(),
        ..Default::default()
    }
}

/// A statement export is created and listed with signed requests; its period
/// and idempotency key are refused before sending where the contract refuses.
#[tokio::test]
async fn statement_export_files_are_created_and_listed() {
    let (client, seen) = server(|path| match path {
        "/ledger.read.v1.StatementExportService/CreateStatementExport" => {
            connect_proto_ok(&CreateStatementExportResponse {
                export: export(7).into(),
                ..Default::default()
            })
        }
        _ => connect_proto_ok(&ListStatementExportsResponse {
            exports: vec![export(7)],
            in_progress_exports: 1,
            max_in_progress_exports: 5,
            ..Default::default()
        }),
    })
    .await;
    let start = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
    let opts = |end_secs: u64, end_nanos: u32, key: &str| CreateStatementExportOptions {
        export_type: Some(polyester::models::StatementExportType::Ledger),
        start_time: Some(start),
        end_time: Some(start + Duration::new(end_secs, end_nanos)),
        idempotency_key: key.into(),
        ..Default::default()
    };
    let max = 366 * 86_400;
    let created = client
        .statements
        .create_export(opts(max, 0, "statement-2026:a_b.c"))
        .await
        .unwrap();
    assert_eq!(
        (
            created.status.as_str(),
            created.export_id.is_empty(),
            created.export_type.as_str()
        ),
        ("queued", false, "ledger")
    );
    let list = client
        .statements
        .list_exports(SubAccountScope::Main, 100, None)
        .await
        .unwrap();
    assert_eq!(list.exports.len(), 1);
    assert_eq!(
        (list.in_progress_exports, list.max_in_progress_exports),
        (1, 5)
    );
    let sent = requests(&seen);
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|(_, signed, _)| *signed));
    let c = CreateStatementExportRequest::decode_from_slice(&sent[0].2).unwrap();
    assert_eq!(c.subaccount_id, Some(default_sub()));
    assert_eq!(c.idempotency_key, "statement-2026:a_b.c");
    assert_eq!(c.r#type.as_known(), Some(ProtoStatementExportType::LEDGER));
    let end = c.end_time.as_option().unwrap();
    assert_eq!(end.seconds, 1_767_225_600 + max as i64);
    let l = ListStatementExportsRequest::decode_from_slice(&sent[1].2).unwrap();
    assert_eq!((l.subaccount_id, l.limit), (None, 100));

    for (label, opts) in [
        ("longer than 366 days", opts(max, 1, "k")),
        ("empty period", opts(0, 0, "k")),
        ("empty key", opts(60, 0, "")),
        ("long key", opts(60, 0, &"k".repeat(65))),
        ("slash in key", opts(60, 0, "a/b")),
        ("space in key", opts(60, 0, "a b")),
        (
            "no start",
            CreateStatementExportOptions {
                start_time: None,
                ..opts(60, 0, "k")
            },
        ),
        (
            "no type",
            CreateStatementExportOptions {
                export_type: None,
                ..opts(60, 0, "k")
            },
        ),
    ] {
        let err = client.statements.create_export(opts).await.unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{label}: {err:?}");
    }
    for err in [
        client
            .statements
            .list_exports(SubAccountScope::Default, 101, None)
            .await
            .map(|_| ()),
        client
            .statements
            .list_exports(SubAccountScope::Default, 0, Some(&"p".repeat(513)))
            .await
            .map(|_| ()),
        client.statements.get_export("exp_1").await.map(|_| ()),
    ] {
        assert!(matches!(err, Err(Error::Validation(_))), "{err:?}");
    }
    assert!(requests(&seen).is_empty(), "refused calls were sent");
}

/// Each statement export type is sent as the contract's type.
#[tokio::test]
async fn statement_export_types_are_sent_as_the_contract_names_them() {
    use polyester::models::StatementExportType;

    let (client, seen) = server(|_path| {
        connect_proto_ok(&CreateStatementExportResponse {
            export: export(7).into(),
            ..Default::default()
        })
    })
    .await;
    let start = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
    for (export_type, want) in [
        (
            StatementExportType::AccountStatement,
            ProtoStatementExportType::ACCOUNT_STATEMENT,
        ),
        (
            StatementExportType::Ledger,
            ProtoStatementExportType::LEDGER,
        ),
        (
            StatementExportType::Balances,
            ProtoStatementExportType::BALANCES,
        ),
    ] {
        client
            .statements
            .create_export(CreateStatementExportOptions {
                export_type: Some(export_type),
                start_time: Some(start),
                end_time: Some(start + Duration::from_secs(86_400)),
                idempotency_key: export_type.as_str().into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let sent = requests(&seen);
        let c = CreateStatementExportRequest::decode_from_slice(&sent.last().unwrap().2).unwrap();
        assert_eq!(c.r#type.as_known(), Some(want), "{export_type:?}");
    }
}

/// The REST answer to a balances export that starts before the account
/// history, in the contract's published problem shape, reads as the
/// ConnectRPC refusal does: the typed code with the instant to start from,
/// to the nanosecond. A problem without a readable instant keeps the code.
#[tokio::test]
async fn statement_history_problem_carries_history_available_from() {
    use polyester::models::StatementExportType;

    let problem = |member: &str| {
        format!(
            r#"{{"type": "https://polyester.dev/problems/statement-history-unavailable", "title": "Conflict", "status": 409,
 "detail": "statement_history_unavailable: the period starts before the account history", "code": "STATEMENT_HISTORY_UNAVAILABLE"{member}}}"#
        )
        .into_bytes()
    };
    let start = UNIX_EPOCH + Duration::from_secs(1_793_491_200);
    let opts = || CreateStatementExportOptions {
        export_type: Some(StatementExportType::Balances),
        start_time: Some(start),
        end_time: Some(start + Duration::from_secs(30 * 86_400)),
        idempotency_key: "balances-2026-11".into(),
        ..Default::default()
    };
    for (member, want) in [
        (
            r#", "historyAvailableFrom": "2026-11-25T14:55:02.123456789Z""#,
            Some(UNIX_EPOCH + Duration::new(1_795_618_502, 123_456_789)),
        ),
        (
            r#", "historyAvailableFrom": "2026-11-25T16:55:02+02:00""#,
            Some(UNIX_EPOCH + Duration::from_secs(1_795_618_502)),
        ),
        (r#", "historyAvailableFrom": "yesterday""#, None),
        ("", None),
    ] {
        let body = problem(member);
        let (client, _seen) = server(move |_path| HttpScript::Raw {
            status: 409,
            headers: vec![("content-type".into(), "application/problem+json".into())],
            body: body.clone(),
        })
        .await;
        let err = client.statements.create_export(opts()).await.unwrap_err();
        assert!(err.is_statement_history_unavailable(), "{member}: {err:?}");
        assert_eq!(err.statement_history_available_from(), want, "{member}");
        assert!(!err.is_retryable(), "{member}");
    }
}

/// `historyAvailableFrom` is an optional problem extension: a member of any
/// other JSON type never breaks the code mapping, for the history code or any
/// other, and only a valid RFC 3339 string names an instant.
#[tokio::test]
async fn statement_problem_with_a_non_string_history_member_keeps_its_code() {
    use polyester::models::StatementExportType;

    let start = UNIX_EPOCH + Duration::from_secs(1_793_491_200);
    for member in [
        "1795618502",
        r#"{"seconds": 1795618502}"#,
        "null",
        r#"["2026-11-25T14:55:02Z"]"#,
        "true",
    ] {
        for code in ["STATEMENT_HISTORY_UNAVAILABLE", "IDEMPOTENCY_KEY_REUSED"] {
            let body = format!(
                r#"{{"type": "https://polyester.dev/problems/x", "title": "Conflict", "status": 409,
 "detail": "refused", "code": "{code}", "historyAvailableFrom": {member}}}"#
            )
            .into_bytes();
            let (client, _seen) = server(move |_path| HttpScript::Raw {
                status: 409,
                headers: vec![("content-type".into(), "application/problem+json".into())],
                body: body.clone(),
            })
            .await;
            let err = client
                .statements
                .create_export(CreateStatementExportOptions {
                    export_type: Some(StatementExportType::Balances),
                    start_time: Some(start),
                    end_time: Some(start + Duration::from_secs(86_400)),
                    idempotency_key: "k".into(),
                    ..Default::default()
                })
                .await
                .unwrap_err();
            let want = format!("ERROR_CODE_{code}");
            assert!(
                matches!(&err, Error::Api { code, .. } if *code == want),
                "{code} with {member}: {err:?}"
            );
            assert_eq!(
                err.is_statement_history_unavailable(),
                code == "STATEMENT_HISTORY_UNAVAILABLE",
                "{code} with {member}"
            );
            assert_eq!(
                err.statement_history_available_from(),
                None,
                "{code} with {member}"
            );
        }
    }
}

/// Balance history reads each point's exact 18-decimal balance, and a server
/// that still sends the removed 7-decimal field (an empty `balance`) is
/// refused instead of read as no balances.
#[tokio::test]
async fn balance_history_is_exact_and_refuses_the_previous_contract() {
    for (balance, ok) in [
        (
            vec![u128(1_844_674_407_370_955_161_549_999_999_999_999)],
            true,
        ),
        (vec![], false),
    ] {
        let reply = GetBalanceHistoryResponse {
            points: 1,
            series: vec![BalanceSeries {
                asset_id: 2,
                balance,
                ..Default::default()
            }],
            ..Default::default()
        };
        let (client, _seen) = server(move |_| connect_proto_ok(&reply)).await;
        let result = client
            .balances
            .get_balance_history(GetBalanceHistoryRequest::default())
            .await;
        if ok {
            let history = result.unwrap();
            let value = &history.series[0].balance[0];
            assert_eq!(
                value.as_scaled(),
                1_844_674_407_370_955_161_549_999_999_999_999
            );
            assert_eq!(value.scale(), Some(18));
        } else {
            assert!(
                matches!(result, Err(Error::ResponseContract { .. })),
                "{result:?}"
            );
        }
    }
}

/// `ROUTE_SUSPENDED` is a final refusal over ConnectRPC and REST: not
/// retryable and not an unknown outcome.
#[tokio::test]
async fn route_suspended_withdrawal_is_final() {
    use polyester::proto::chain::withdraw::v1::{ErrorCode, ErrorDetail};
    let connect = connect_error(
        "failed_precondition",
        "chain.withdraw.v1.ErrorDetail",
        ErrorDetail {
            code: ErrorCode::ERROR_CODE_ROUTE_SUSPENDED.into(),
            ..Default::default()
        }
        .encode_to_vec(),
    );
    let rest = || {
        let body =
            json!({"code": "ROUTE_SUSPENDED", "status": 400, "detail": "suspended"}).to_string();
        HttpScript::Raw {
            status: 400,
            headers: vec![
                ("Content-Type".into(), "application/problem+json".into()),
                ("Content-Length".into(), body.len().to_string()),
            ],
            body: body.into_bytes(),
        }
    };
    let connect = Arc::new(Mutex::new(Some(connect)));
    for shape in ["connect", "rest"] {
        let script = if shape == "connect" {
            connect.lock().unwrap().take().unwrap()
        } else {
            rest()
        };
        let script = Arc::new(Mutex::new(Some(script)));
        let (client, _) = server(move |_| {
            script
                .lock()
                .unwrap()
                .take()
                .unwrap_or(HttpScript::NotFound)
        })
        .await;
        let err = client
            .withdraw
            .validate_destination(6, "0xabc")
            .await
            .unwrap_err();
        assert!(err.is_withdraw_route_suspended(), "{shape}: {err:?}");
        assert!(!err.is_retryable(), "{shape}: {err:?}");
        assert!(!err.mutation_outcome_unknown(), "{shape}: {err:?}");
        assert!(!err.is_withdraw_destination_cooling_down());
    }
}

/// `DESTINATION_SWAP_DEPOSIT_ADDRESS` is a final refusal over ConnectRPC and
/// REST: not retryable and not an unknown outcome.
#[tokio::test]
async fn swap_deposit_address_destination_is_final() {
    use polyester::proto::chain::withdraw::v1::{ErrorCode, ErrorDetail};
    let connect = connect_error(
        "invalid_argument",
        "chain.withdraw.v1.ErrorDetail",
        ErrorDetail {
            code: ErrorCode::ERROR_CODE_DESTINATION_SWAP_DEPOSIT_ADDRESS.into(),
            ..Default::default()
        }
        .encode_to_vec(),
    );
    let rest = || {
        let body = json!({"code": "DESTINATION_SWAP_DEPOSIT_ADDRESS", "status": 400, "detail": "swap deposit address"})
            .to_string();
        HttpScript::Raw {
            status: 400,
            headers: vec![
                ("Content-Type".into(), "application/problem+json".into()),
                ("Content-Length".into(), body.len().to_string()),
            ],
            body: body.into_bytes(),
        }
    };
    let connect = Arc::new(Mutex::new(Some(connect)));
    for shape in ["connect", "rest"] {
        let script = if shape == "connect" {
            connect.lock().unwrap().take().unwrap()
        } else {
            rest()
        };
        let script = Arc::new(Mutex::new(Some(script)));
        let (client, _) = server(move |_| {
            script
                .lock()
                .unwrap()
                .take()
                .unwrap_or(HttpScript::NotFound)
        })
        .await;
        let err = client
            .withdraw
            .validate_destination(6, "0xabc")
            .await
            .unwrap_err();
        assert!(
            err.is_withdraw_destination_swap_deposit_address(),
            "{shape}: {err:?}"
        );
        assert!(!err.is_retryable(), "{shape}: {err:?}");
        assert!(!err.mutation_outcome_unknown(), "{shape}: {err:?}");
        assert!(!err.is_withdraw_route_suspended());
    }
}

/// Dust and statement export refusals are classified by their retry rule:
/// only `DUST_BUSY` is retried; the window, daily and export limits are
/// final although they are `resource_exhausted`.
#[tokio::test]
async fn dust_and_export_refusals_follow_their_retry_rule() {
    use polyester::proto::ledger::read::v1::{
        ErrorCode as LedgerCode, ErrorDetail as LedgerDetail,
    };
    use polyester::proto::transfer::v1::{ErrorCode, ErrorDetail};
    let transfer = |code: ErrorCode| {
        ErrorDetail {
            code: code.into(),
            ..Default::default()
        }
        .encode_to_vec()
    };
    let cases: Vec<(&str, &str, Vec<u8>, &str, bool)> = vec![
        (
            "resource_exhausted",
            "transfer.v1.ErrorDetail",
            transfer(ErrorCode::ERROR_CODE_DUST_BUSY),
            "ERROR_CODE_DUST_BUSY",
            true,
        ),
        (
            "resource_exhausted",
            "transfer.v1.ErrorDetail",
            transfer(ErrorCode::ERROR_CODE_DUST_WINDOW_ACTIVE),
            "ERROR_CODE_DUST_WINDOW_ACTIVE",
            false,
        ),
        (
            "resource_exhausted",
            "transfer.v1.ErrorDetail",
            transfer(ErrorCode::ERROR_CODE_DUST_DAILY_LIMIT),
            "ERROR_CODE_DUST_DAILY_LIMIT",
            false,
        ),
        (
            "failed_precondition",
            "transfer.v1.ErrorDetail",
            transfer(ErrorCode::ERROR_CODE_DUST_QUOTE_EXPIRED),
            "ERROR_CODE_DUST_QUOTE_EXPIRED",
            false,
        ),
        (
            "failed_precondition",
            "transfer.v1.ErrorDetail",
            transfer(ErrorCode::ERROR_CODE_DUST_PRICE_MOVED),
            "ERROR_CODE_DUST_PRICE_MOVED",
            false,
        ),
        (
            "failed_precondition",
            "transfer.v1.ErrorDetail",
            transfer(ErrorCode::ERROR_CODE_DUST_BALANCE_CHANGED),
            "ERROR_CODE_DUST_BALANCE_CHANGED",
            false,
        ),
        (
            "failed_precondition",
            "transfer.v1.ErrorDetail",
            transfer(ErrorCode::ERROR_CODE_DUST_NOT_ELIGIBLE),
            "ERROR_CODE_DUST_NOT_ELIGIBLE",
            false,
        ),
        (
            "failed_precondition",
            "transfer.v1.ErrorDetail",
            transfer(ErrorCode::ERROR_CODE_DUST_CONVERSION_FAILED),
            "ERROR_CODE_DUST_CONVERSION_FAILED",
            false,
        ),
        (
            "failed_precondition",
            "transfer.v1.ErrorDetail",
            transfer(ErrorCode::ERROR_CODE_DUST_TARGET_UNAVAILABLE),
            "ERROR_CODE_DUST_TARGET_UNAVAILABLE",
            false,
        ),
        (
            "resource_exhausted",
            "ledger.read.v1.ErrorDetail",
            LedgerDetail {
                code: LedgerCode::ERROR_CODE_STATEMENT_EXPORT_LIMIT_REACHED.into(),
                ..Default::default()
            }
            .encode_to_vec(),
            "ERROR_CODE_STATEMENT_EXPORT_LIMIT_REACHED",
            false,
        ),
        (
            "failed_precondition",
            "ledger.read.v1.ErrorDetail",
            LedgerDetail {
                code: LedgerCode::ERROR_CODE_IDEMPOTENCY_KEY_REUSED.into(),
                ..Default::default()
            }
            .encode_to_vec(),
            "ERROR_CODE_IDEMPOTENCY_KEY_REUSED",
            false,
        ),
    ];
    for (code, detail_type, detail, want, retryable) in cases {
        let script = Arc::new(Mutex::new(Some(connect_error(code, detail_type, detail))));
        let (client, _) = server(move |_| {
            script
                .lock()
                .unwrap()
                .take()
                .unwrap_or(HttpScript::NotFound)
        })
        .await;
        // A detail reads so only as the answer to a call of its own service.
        let err = if detail_type.starts_with("ledger") {
            let export = pid(IdKind::StatementExport, 7);
            client.statements.get_export(&export).await.err()
        } else {
            client.internal_transfers.get_batch("7").await.err()
        }
        .expect("refused");
        assert!(
            matches!(&err, Error::Api { code, .. } if code == want),
            "{want}: {err:?}"
        );
        assert_eq!(err.is_retryable(), retryable, "{want}: {err:?}");
        assert!(!err.mutation_outcome_unknown(), "{want}: {err:?}");
    }
    // The same codes as REST problems, answered for an internal transfer
    // service: a REST code belongs to the service the request went to.
    for (status, code, want, retryable) in [
        (429, "DUST_BUSY", "ERROR_CODE_DUST_BUSY", true),
        (
            429,
            "DUST_WINDOW_ACTIVE",
            "ERROR_CODE_DUST_WINDOW_ACTIVE",
            false,
        ),
        (
            429,
            "DUST_DAILY_LIMIT",
            "ERROR_CODE_DUST_DAILY_LIMIT",
            false,
        ),
        (
            429,
            "STATEMENT_EXPORT_LIMIT_REACHED",
            "ERROR_CODE_STATEMENT_EXPORT_LIMIT_REACHED",
            false,
        ),
    ] {
        let body = json!({"code": code, "status": status, "detail": "refused"}).to_string();
        let script = Arc::new(Mutex::new(Some(HttpScript::Raw {
            status,
            headers: vec![
                ("Content-Type".into(), "application/problem+json".into()),
                ("Content-Length".into(), body.len().to_string()),
            ],
            body: body.into_bytes(),
        })));
        let (client, _) = server(move |_| {
            script
                .lock()
                .unwrap()
                .take()
                .unwrap_or(HttpScript::NotFound)
        })
        .await;
        let err = client.internal_transfers.get_batch("1").await.unwrap_err();
        assert!(
            matches!(&err, Error::Api { code, .. } if code == want),
            "{code}: {err:?}"
        );
        assert_eq!(err.is_retryable(), retryable, "{code}: {err:?}");
        assert!(!err.mutation_outcome_unknown(), "{code}: {err:?}");
    }
}

/// A ladder order refused for the account's rate limit is a rate-limit
/// error that still names the refused order's cause and zero-based index;
/// index 0 is kept as `Some(0)`.
#[tokio::test]
async fn rate_limited_ladder_keeps_cause_and_level() {
    use polyester::proto::orders::v1::{ErrorCode, ErrorDetail};
    use polyester::proto::polyester::ratelimit::v1::RateLimitDetail;
    for index in [2u32, 0] {
        let detail = ErrorDetail {
            code: ErrorCode::ERROR_CODE_LADDER_LEVEL_REJECTED.into(),
            cause_code: ErrorCode::ERROR_CODE_RATE_LIMIT_EXCEEDED.into(),
            level_index: Some(index),
            rate_limit: RateLimitDetail {
                retry_after_ms: Some(1_500),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
        .encode_to_vec();
        let script = Arc::new(Mutex::new(Some(connect_error(
            "resource_exhausted",
            "orders.v1.ErrorDetail",
            detail,
        ))));
        let (client, _) = server(move |_| {
            script
                .lock()
                .unwrap()
                .take()
                .unwrap_or(HttpScript::NotFound)
        })
        .await;
        let err = client
            .triggers
            .get_by_id(&pid(IdKind::Trigger, 9), SubAccountScope::Default)
            .await
            .unwrap_err();
        assert!(
            matches!(&err, Error::RateLimit { code: Some(code), .. } if code == "ERROR_CODE_LADDER_LEVEL_REJECTED"),
            "{err:?}"
        );
        assert_eq!(err.retry_after(), Some(1.5), "{err:?}");
        assert!(err.is_retryable(), "{err:?}");
        assert_eq!(
            err.cause_code(),
            Some("ERROR_CODE_RATE_LIMIT_EXCEEDED"),
            "{err:?}"
        );
        assert_eq!(err.level_index(), Some(index), "{err:?}");
    }
}

/// A ladder refused for one of its orders names that order's own code and
/// its zero-based index; 0 is a real index. Other refusals carry neither.
#[tokio::test]
async fn ladder_refusal_names_the_cause_and_level() {
    use polyester::proto::orders::v1::{ErrorCode, ErrorDetail};
    for (cause, index) in [
        (
            Some(ErrorCode::ERROR_CODE_MAX_OPEN_ORDERS_PER_PAIR),
            Some(0),
        ),
        (Some(ErrorCode::ERROR_CODE_PRICE_BAND_VIOLATION), Some(3)),
        (None, None),
    ] {
        let detail = ErrorDetail {
            code: if cause.is_some() {
                ErrorCode::ERROR_CODE_LADDER_LEVEL_REJECTED.into()
            } else {
                ErrorCode::ERROR_CODE_INVALID_SIDE.into()
            },
            cause_code: cause.map(Into::into).unwrap_or_default(),
            level_index: index,
            ..Default::default()
        }
        .encode_to_vec();
        let script = Arc::new(Mutex::new(Some(connect_error(
            "invalid_argument",
            "orders.v1.ErrorDetail",
            detail,
        ))));
        let (client, _) = server(move |_| {
            script
                .lock()
                .unwrap()
                .take()
                .unwrap_or(HttpScript::NotFound)
        })
        .await;
        let err = client
            .orders
            .list_open(polyester::models::SubAccountScope::Default)
            .await
            .unwrap_err();
        assert_eq!(
            err.cause_code(),
            cause.map(|c| buffa::Enumeration::proto_name(&c)),
            "{err:?}"
        );
        assert_eq!(err.level_index(), index, "{err:?}");
    }
}

/// A social link refusal says when the same request may succeed.
#[tokio::test]
async fn social_cooldown_carries_retry_at() {
    use polyester::proto::auth::v1::{AuthErrorCode, AuthErrorDetail};
    for code in [
        AuthErrorCode::AUTH_SOCIAL_ACCOUNT_COOLDOWN,
        AuthErrorCode::AUTH_SOCIAL_CHANGE_LIMIT_REACHED,
    ] {
        let detail = AuthErrorDetail {
            code: code.into(),
            retry_after: buffa_types::google::protobuf::Timestamp {
                seconds: 1_795_000_000,
                nanos: 250,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
        .encode_to_vec();
        let script = Arc::new(Mutex::new(Some(connect_error(
            "failed_precondition",
            "auth.v1.AuthErrorDetail",
            detail,
        ))));
        let (client, _) = server(move |_| {
            script
                .lock()
                .unwrap()
                .take()
                .unwrap_or(HttpScript::NotFound)
        })
        .await;
        let err = client.auth.me().await.unwrap_err();
        assert_eq!(
            err.auth_error_code(),
            Some(buffa::Enumeration::proto_name(&code))
        );
        assert_eq!(
            err.retry_at(),
            Some(UNIX_EPOCH + Duration::new(1_795_000_000, 250)),
            "{err:?}"
        );
        assert!(!err.is_retryable());
    }
}

/// A statement export can value its rows in a reporting currency and an
/// account statement can be a PDF: both are sent as the contract names them
/// and echoed on the export. A PDF of another type is refused before sending.
#[tokio::test]
async fn statement_export_reporting_currency_and_format_are_sent_and_echoed() {
    use polyester::models::{StatementExportFormat, StatementExportType};
    use polyester::proto::ledger::read::v1::StatementExportFormat as ProtoFormat;

    let (client, seen) = server(|_path| {
        let mut echoed = export(7);
        echoed.reporting_currency = "USD".into();
        echoed.format = ProtoFormat::PDF.into();
        echoed.r#type = ProtoStatementExportType::ACCOUNT_STATEMENT.into();
        connect_proto_ok(&CreateStatementExportResponse {
            export: echoed.into(),
            ..Default::default()
        })
    })
    .await;
    let start = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
    let opts = |export_type, format, currency: Option<&str>| CreateStatementExportOptions {
        export_type: Some(export_type),
        start_time: Some(start),
        end_time: Some(start + Duration::from_secs(86_400)),
        idempotency_key: "valued".into(),
        reporting_currency: currency.map(str::to_owned),
        format,
        ..Default::default()
    };
    let created = client
        .statements
        .create_export(opts(
            StatementExportType::AccountStatement,
            Some(StatementExportFormat::Pdf),
            Some("USD"),
        ))
        .await
        .unwrap();
    assert_eq!(
        (created.reporting_currency.as_str(), created.format.as_str()),
        ("USD", "pdf")
    );
    let sent = requests(&seen);
    let c = CreateStatementExportRequest::decode_from_slice(&sent[0].2).unwrap();
    assert_eq!(c.reporting_currency, "USD");
    assert_eq!(c.format.as_known(), Some(ProtoFormat::PDF));

    // Unset sends neither: an unvalued CSV file, as before.
    client
        .statements
        .create_export(opts(StatementExportType::Balances, None, None))
        .await
        .unwrap();
    let sent = requests(&seen);
    let c = CreateStatementExportRequest::decode_from_slice(&sent[0].2).unwrap();
    assert_eq!(c.reporting_currency, "");
    assert_eq!(c.format.to_i32(), 0);
    client
        .statements
        .create_export(opts(
            StatementExportType::Ledger,
            Some(StatementExportFormat::Csv),
            Some("USD"),
        ))
        .await
        .unwrap();
    let c = CreateStatementExportRequest::decode_from_slice(&requests(&seen)[0].2).unwrap();
    assert_eq!(c.format.as_known(), Some(ProtoFormat::CSV));

    for export_type in [StatementExportType::Ledger, StatementExportType::Balances] {
        let err = client
            .statements
            .create_export(opts(export_type, Some(StatementExportFormat::Pdf), None))
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::Validation(_)),
            "{export_type:?}: {err:?}"
        );
    }
    assert!(requests(&seen).is_empty(), "a refused PDF was sent");
    // The contract lists only `USD`, spelled so: another code, letter case or
    // padding is refused before sending.
    for currency in ["EUR", "usd", "Usd", " USD", "USD "] {
        let err = client
            .statements
            .create_export(opts(StatementExportType::Ledger, None, Some(currency)))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{currency:?}: {err:?}");
    }
    assert!(requests(&seen).is_empty(), "a refused currency was sent");
    assert_eq!(StatementExportFormat::Pdf.as_str(), "pdf");
    assert_eq!(StatementExportFormat::Csv.as_str(), "csv");
}

/// A valued file's rows carry their reporting currency, prices, values and
/// price times; an empty price or value is no price, never zero. An unvalued
/// file reads as before, with no reporting currency and no prices.
#[test]
fn statement_files_read_their_valued_columns() {
    use polyester::codecs::decode::{parse_balances_csv, parse_ledger_csv, parse_statement_csv};

    let statement = parse_statement_csv(concat!(
        "time,entry_id,type,account,asset,amount,fee,balance,link_id,flow_id,",
        "reporting_currency,price,value,fee_value,price_time\r\n",
        "2026-11-01T00:00:01Z,e1,deposit,funding,BTC,0.5,0.001,0.499,,,USD,",
        "90000.5,45000.25,90.0005,2026-11-01T00:01:00Z\r\n",
        "2026-11-01T00:00:02Z,e2,deposit,funding,XYZ,3,0,3,,,USD,,,,\r\n",
    ))
    .unwrap();
    assert_eq!(statement[0].reporting_currency, "USD");
    assert_eq!(statement[0].price.as_deref(), Some("90000.5"));
    assert_eq!(statement[0].value.as_deref(), Some("45000.25"));
    assert_eq!(statement[0].fee_value.as_deref(), Some("90.0005"));
    assert_eq!(
        statement[0].price_time.as_ref().map(|t| t.seconds),
        Some(1_793_491_260)
    );
    assert_eq!(
        (
            &statement[1].price,
            &statement[1].value,
            &statement[1].fee_value,
            &statement[1].price_time
        ),
        (&None, &None, &None, &None)
    );

    let ledger = parse_ledger_csv(concat!(
        "time,transfer_id,account,asset,type,side,amount,counterparty,balance,link_id,flow_id,",
        "reporting_currency,price,value,price_time\r\n",
        "2026-11-01T00:00:01Z,t1,funding,BTC,deposit,credit,0.5,,0.5,,,USD,90000.5,",
        "45000.25,2026-11-01T00:01:00Z\r\n",
        "2026-11-01T00:00:02Z,t2,funding,XYZ,deposit,credit,0,,0,,,USD,,0,\r\n",
    ))
    .unwrap();
    assert_eq!(ledger[0].reporting_currency, "USD");
    assert_eq!(ledger[0].value.as_deref(), Some("45000.25"));
    // A zero amount values at 0 even without a price.
    assert_eq!(
        (ledger[1].price.as_deref(), ledger[1].value.as_deref()),
        (None, Some("0"))
    );
    assert!(ledger[1].price_time.is_none());

    let balances = parse_balances_csv(concat!(
        "account,asset,opening_balance,credits,debits,closing_balance,movements,",
        "reporting_currency,opening_price,opening_value,credits_value,debits_value,",
        "closing_price,closing_value,revaluation,opening_price_time,closing_price_time\r\n",
        "funding,BTC,1,0.5,0,1.5,1,USD,80000,80000,45000.25,0,90000.5,135000.75,10000.5,",
        "2026-11-01T00:00:00Z,2026-12-01T00:00:00Z\r\n",
        "funding,XYZ,0,3,0,3,1,USD,,0,,0,,,,,\r\n",
    ))
    .unwrap();
    let b = &balances[0];
    assert_eq!(b.reporting_currency, "USD");
    assert_eq!(
        (
            b.opening_price.as_deref(),
            b.opening_value.as_deref(),
            b.credits_value.as_deref(),
            b.debits_value.as_deref(),
            b.closing_price.as_deref(),
            b.closing_value.as_deref(),
            b.revaluation.as_deref(),
        ),
        (
            Some("80000"),
            Some("80000"),
            Some("45000.25"),
            Some("0"),
            Some("90000.5"),
            Some("135000.75"),
            Some("10000.5")
        )
    );
    assert!(b.opening_price_time.is_some() && b.closing_price_time.is_some());
    let x = &balances[1];
    // A zero opening balance values at 0 even without a price.
    assert_eq!(
        (
            x.opening_price.as_deref(),
            x.opening_value.as_deref(),
            x.debits_value.as_deref(),
            x.closing_value.as_deref(),
            x.revaluation.as_deref()
        ),
        (None, Some("0"), Some("0"), None, None)
    );

    let unvalued = parse_ledger_csv(concat!(
        "time,transfer_id,account,asset,type,side,amount,counterparty,balance,link_id,flow_id\r\n",
        "2026-11-01T00:00:01Z,t1,funding,BTC,deposit,credit,0.5,,0.5,,\r\n",
    ))
    .unwrap();
    assert_eq!(unvalued[0].reporting_currency, "");
    assert!(unvalued[0].price.is_none() && unvalued[0].value.is_none());

    // A price time that is not RFC 3339 is refused, as a row time is.
    assert!(
        parse_ledger_csv(concat!(
            "time,transfer_id,account,asset,type,side,amount,counterparty,balance,link_id,flow_id,",
            "reporting_currency,price,value,price_time\r\n",
            "2026-11-01T00:00:01Z,t1,funding,BTC,deposit,credit,0.5,,0.5,,,USD,1,0.5,yesterday\r\n",
        ))
        .is_err()
    );
}
