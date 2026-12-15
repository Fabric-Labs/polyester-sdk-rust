//! `orders.get_modify_result` reads a modification's outcome back by its
//! request ID: in flight with no result yet, or answered with the final
//! answer, applied or rejected. UNAVAILABLE is retryable; NOT_FOUND is a
//! not-found error and never proves a rejection. A malformed request ID is
//! refused before anything is sent.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use base64::Engine as _;
use buffa::Message as _;
use polyester::models::{ModifyOrderResultPhase, SubAccountScope};
use polyester::proto::orders::v1::{
    ErrorCode, ErrorDetail, GetModifyOrderResultRequest, GetModifyOrderResultResponse,
    ModifyActionTaken, ModifyOrderResponse, ModifyOrderResultPhase as ProtoPhase,
};
use polyester::{Client, Config, Error};
use serde_json::json;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";

fn api_key_client(http: &MockHttpServer) -> Client {
    Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client")
}

fn connect_error(status: u16, body: serde_json::Value) -> HttpScript {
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

type Seen = Arc<Mutex<Vec<GetModifyOrderResultRequest>>>;

async fn answering(response: GetModifyOrderResultResponse) -> (MockHttpServer, Seen) {
    let seen: Seen = Arc::default();
    let seen_handler = seen.clone();
    let http = MockHttpServer::spawn(move |request| {
        let req = GetModifyOrderResultRequest::decode_from_slice(&request.body).unwrap();
        seen_handler.lock().unwrap().push(req);
        connect_proto_ok(&response)
    })
    .await;
    (http, seen)
}

#[tokio::test]
async fn an_in_flight_modification_has_no_result_yet() {
    let (http, seen) = answering(GetModifyOrderResultResponse {
        request_id: "mm-quote-7:refresh/42".into(),
        phase: ProtoPhase::MODIFY_ORDER_RESULT_PHASE_IN_FLIGHT.into(),
        ..Default::default()
    })
    .await;
    let status = api_key_client(&http)
        .orders
        .get_modify_result("mm-quote-7:refresh/42", SubAccountScope::Default)
        .await
        .unwrap();
    assert_eq!(status.request_id, "mm-quote-7:refresh/42");
    assert_eq!(status.phase, ModifyOrderResultPhase::InFlight);
    assert_eq!(status.phase.as_str(), "in_flight");
    assert!(status.result.is_none());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].request_id, "mm-quote-7:refresh/42");
    assert_eq!(seen[0].subaccount_id, None);
}

#[tokio::test]
async fn an_answered_modification_carries_its_final_answer() {
    let (http, _) = answering(GetModifyOrderResultResponse {
        request_id: "r-1".into(),
        phase: ProtoPhase::MODIFY_ORDER_RESULT_PHASE_ANSWERED.into(),
        result: ModifyOrderResponse {
            action_taken: ModifyActionTaken::Replaced.into(),
            old_order_id: u64::MAX,
            final_order_id: 7,
            take_profit_trigger_id: Some(9),
            ts_ns: 1_700_000_000_000_000_001,
            ..Default::default()
        }
        .into(),
        ..Default::default()
    })
    .await;
    let status = api_key_client(&http)
        .orders
        .get_modify_result("r-1", SubAccountScope::Id(5))
        .await
        .unwrap();
    assert_eq!(status.phase, ModifyOrderResultPhase::Answered);
    let result = status.result.expect("answered result");
    assert_eq!(result.action_taken, "replaced");
    let id = |kind, id| polyester::public_id::format_public_id(kind, id).unwrap();
    use polyester::public_id::IdKind;
    assert_eq!(result.old_order_id, id(IdKind::Order, u64::MAX));
    assert_eq!(result.final_order_id, id(IdKind::Order, 7));
    assert_eq!(result.take_profit_trigger_id, Some(id(IdKind::Trigger, 9)));
    assert_eq!(result.code, "");
    assert_eq!(result.ts_ns, 1_700_000_000_000_000_001);
}

#[tokio::test]
async fn a_rejected_modification_has_no_action_and_its_code() {
    let (http, _) = answering(GetModifyOrderResultResponse {
        request_id: "r-2".into(),
        phase: ProtoPhase::MODIFY_ORDER_RESULT_PHASE_ANSWERED.into(),
        result: ModifyOrderResponse {
            code: "MIN_QTY".into(),
            ts_ns: 5,
            ..Default::default()
        }
        .into(),
        ..Default::default()
    })
    .await;
    let result = api_key_client(&http)
        .orders
        .get_modify_result("r-2", SubAccountScope::Default)
        .await
        .unwrap()
        .result
        .expect("answered result");
    assert_eq!(result.action_taken, "");
    // Named as every order path names a refusal: the full ErrorCode name.
    assert_eq!(result.code, "ERROR_CODE_MIN_QTY");
    assert_eq!(result.old_order_id, "");
    assert_eq!(result.final_order_id, "");
}

#[tokio::test]
async fn a_recovered_refusal_is_named_as_every_order_path_names_it() {
    for (sent, named) in [
        ("ERROR_CODE_POST_ONLY_CROSS", "ERROR_CODE_POST_ONLY_CROSS"),
        ("SOME_FUTURE_CODE", "SOME_FUTURE_CODE"),
    ] {
        let (http, _) = answering(GetModifyOrderResultResponse {
            request_id: "r-2".into(),
            phase: ProtoPhase::MODIFY_ORDER_RESULT_PHASE_ANSWERED.into(),
            result: ModifyOrderResponse {
                code: sent.into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        })
        .await;
        let result = api_key_client(&http)
            .orders
            .get_modify_result("r-2", SubAccountScope::Default)
            .await
            .unwrap()
            .result
            .expect("answered result");
        assert_eq!(result.code, named, "{sent}");
    }
}

#[tokio::test]
async fn an_answer_for_another_request_or_without_its_result_is_refused() {
    for response in [
        GetModifyOrderResultResponse {
            request_id: "other".into(),
            phase: ProtoPhase::MODIFY_ORDER_RESULT_PHASE_IN_FLIGHT.into(),
            ..Default::default()
        },
        GetModifyOrderResultResponse {
            request_id: "r-3".into(),
            phase: ProtoPhase::MODIFY_ORDER_RESULT_PHASE_ANSWERED.into(),
            ..Default::default()
        },
        // Answered with neither an action nor a refusal code.
        GetModifyOrderResultResponse {
            request_id: "r-3".into(),
            phase: ProtoPhase::MODIFY_ORDER_RESULT_PHASE_ANSWERED.into(),
            result: ModifyOrderResponse {
                ts_ns: 5,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        },
        // Answered with both an action and a refusal code.
        GetModifyOrderResultResponse {
            request_id: "r-3".into(),
            phase: ProtoPhase::MODIFY_ORDER_RESULT_PHASE_ANSWERED.into(),
            result: ModifyOrderResponse {
                action_taken: ModifyActionTaken::Replaced.into(),
                old_order_id: 6,
                final_order_id: 7,
                code: "MIN_QTY".into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        },
        // Applied, but without the orders it names.
        GetModifyOrderResultResponse {
            request_id: "r-3".into(),
            phase: ProtoPhase::MODIFY_ORDER_RESULT_PHASE_ANSWERED.into(),
            result: ModifyOrderResponse {
                action_taken: ModifyActionTaken::Amended.into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        },
        // In flight, yet carrying a result.
        GetModifyOrderResultResponse {
            request_id: "r-3".into(),
            phase: ProtoPhase::MODIFY_ORDER_RESULT_PHASE_IN_FLIGHT.into(),
            result: ModifyOrderResponse {
                code: "MIN_QTY".into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        },
    ] {
        let (http, _) = answering(response).await;
        let err = api_key_client(&http)
            .orders
            .get_modify_result("r-3", SubAccountScope::Default)
            .await
            .expect_err("contract");
        assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
    }
}

#[tokio::test]
async fn a_malformed_request_id_is_refused_before_sending() {
    let (http, seen) = answering(GetModifyOrderResultResponse::default()).await;
    let client = api_key_client(&http);
    for request_id in ["", "has space", "ünïcode", &"a".repeat(65)] {
        let err = client
            .orders
            .get_modify_result(request_id, SubAccountScope::Default)
            .await
            .expect_err("validation");
        assert!(
            matches!(err, Error::Validation(_)),
            "{request_id:?}: {err:?}"
        );
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unavailable_reads_as_unknown_and_not_found_proves_nothing() {
    let detail = ErrorDetail {
        code: ErrorCode::ERROR_CODE_UNAVAILABLE.into(),
        ..Default::default()
    };
    let unavailable = json!({
        "code": "unavailable",
        "message": "The modify result is temporarily unavailable; retry the request.",
        "details": [{
            "type": "orders.v1.ErrorDetail",
            "value": base64::engine::general_purpose::STANDARD_NO_PAD.encode(detail.encode_to_vec()),
        }],
    });
    let http = MockHttpServer::spawn(move |_| connect_error(503, unavailable.clone())).await;
    let err = api_key_client(&http)
        .orders
        .get_modify_result("r-4", SubAccountScope::Default)
        .await
        .expect_err("unavailable");
    // The generic orders UNAVAILABLE can follow a write already sent on, so
    // it reads as an unknown outcome on every call; this read wrote nothing
    // and may be sent again.
    assert!(
        matches!(&err, Error::Server { code: Some(code), .. } if code == "ERROR_CODE_UNAVAILABLE"),
        "{err:?}"
    );
    assert!(!err.is_retryable(), "{err:?}");
    assert!(err.mutation_outcome_unknown(), "{err:?}");

    let http = MockHttpServer::spawn(|_| {
        connect_error(
            404,
            json!({"code": "not_found", "message": "no modify result"}),
        )
    })
    .await;
    let err = api_key_client(&http)
        .orders
        .get_modify_result("r-4", SubAccountScope::Default)
        .await
        .expect_err("not found");
    assert!(
        matches!(&err, Error::Api { code, .. } if code == "NotFound"),
        "{err:?}"
    );
    assert!(!err.is_retryable());
}
