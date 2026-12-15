//! Over the JSON wire format the server names `ERROR_CODE_CELL_BOOK_FULL`
//! and `TRIGGER_FAILURE_REASON_CELL_BOOK_FULL`, which the generated enums do
//! not name yet: an order's reject reason and a trigger event's failure and
//! fire refusal reasons still read `cell_book_full`, as over binary.

use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{GetOrderOpts, OrderKey, SubAccountScope};
use polyester::proto::orders::v1::{GetOrderResponse, Order, OrderStatus};
use polyester::proto::triggers::v1::{
    ListTriggerEventsRequest, ListTriggerEventsResponse, TriggerEvent, TriggerEventType,
};
use polyester::public_id::IdKind;
use polyester::transport::WireFormat;
use polyester::{Client, Config};
use serde_json::{Value, json};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// `msg` as ProtoJSON, with `edit` applied.
fn body<M: serde::Serialize>(msg: &M, edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut value = serde_json::to_value(msg).unwrap();
    edit(&mut value);
    serde_json::to_vec(&value).unwrap()
}

/// A client over JSON whose server answers every call with `body`.
async fn json_client(body: Vec<u8>) -> (Client, MockHttpServer) {
    let http = MockHttpServer::spawn(move |_| HttpScript::Raw {
        status: 200,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.clone(),
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        wire_format: WireFormat::Json,
        ..Default::default()
    })
    .expect("client");
    (client, http)
}

#[tokio::test]
async fn a_json_order_keeps_the_cell_book_full_reject_reason() {
    let reply = GetOrderResponse {
        order: Order {
            order_id: 42,
            status: OrderStatus::Rejected.into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let (client, _http) = json_client(body(&reply, |value| {
        value["order"]["rejectReason"] = json!("ERROR_CODE_CELL_BOOK_FULL");
    }))
    .await;
    let read = client
        .orders
        .get_with(GetOrderOpts {
            key: OrderKey::OrderId(pid(IdKind::Order, 42)),
            subaccount_id: SubAccountScope::Default,
            include_attached_risk: false,
            include_attached_risk_state: false,
            include_execution_history: None,
            limit: None,
            page_token: None,
        })
        .await
        .expect("order");
    assert_eq!(
        read.order.unwrap().reject_reason.as_deref(),
        Some("cell_book_full")
    );
}

#[tokio::test]
async fn json_trigger_events_keep_the_cell_book_full_reasons() {
    let reply = ListTriggerEventsResponse {
        events: vec![
            TriggerEvent {
                trigger_id: 7,
                event_type: TriggerEventType::EVENT_FAILED.into(),
                ..Default::default()
            },
            TriggerEvent {
                trigger_id: 7,
                event_type: TriggerEventType::EVENT_FIRE_REFUSED.into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let (client, _http) = json_client(body(&reply, |value| {
        value["events"][0]["failureReason"] = json!("TRIGGER_FAILURE_REASON_CELL_BOOK_FULL");
        value["events"][1]["fireRefusalReason"] = json!("TRIGGER_FAILURE_REASON_CELL_BOOK_FULL");
    }))
    .await;
    let events = client
        .triggers
        .list_events(ListTriggerEventsRequest::default())
        .await
        .expect("events")
        .events;
    assert_eq!(events[0].failure_reason, "cell_book_full");
    assert_eq!(events[1].fire_refusal_reason, "cell_book_full");
}

/// Reading the names keeps the JSON parse as strict as it is: an answer with
/// a repeated field or trailing data is refused, named or not.
#[tokio::test]
async fn json_answers_naming_cell_book_full_stay_strict() {
    for body in [
        r#"{"order":{"orderId":"41","orderId":"42","status":"ORDER_STATUS_REJECTED","rejectReason":"ERROR_CODE_CELL_BOOK_FULL"}}"#,
        r#"{"order":{"orderId":"42","status":"ORDER_STATUS_REJECTED","rejectReason":"ERROR_CODE_CELL_BOOK_FULL"}}{}"#,
    ] {
        let (client, _http) = json_client(body.as_bytes().to_vec()).await;
        let read = client
            .orders
            .get_with(GetOrderOpts {
                key: OrderKey::OrderId(pid(IdKind::Order, 42)),
                subaccount_id: SubAccountScope::Default,
                include_attached_risk: false,
                include_attached_risk_state: false,
                include_execution_history: None,
                limit: None,
                page_token: None,
            })
            .await;
        assert!(read.is_err(), "{body}: {read:?}");
    }
}
