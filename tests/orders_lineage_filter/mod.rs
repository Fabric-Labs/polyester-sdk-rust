//! The contract's `lineage_id` filter on `orders.list_open_with` and
//! `orders.list_history_with`, against a local server in binary and JSON: a
//! lineage ID reaches the request as given, none sends none, and an ID that
//! is not an order ID, or zero, is refused before sending.

use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{ListOpenOrdersOpts, ListOrderHistoryOpts};
use polyester::proto::orders::v1::{
    GetOpenOrdersRequest, GetOpenOrdersResponse, GetOrderHistoryRequest, GetOrderHistoryResponse,
};
use polyester::public_id::IdKind;
use polyester::transport::WireFormat;
use polyester::{Client, Config, Error};
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OPEN: &str = "/orders.v1.OrdersReadService/GetOpenOrders";
const HISTORY: &str = "/orders.v1.OrdersReadService/GetOrderHistory";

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

fn request<M: buffa::Message + serde::de::DeserializeOwned + Default>(
    wire: WireFormat,
    body: &[u8],
) -> M {
    match wire {
        WireFormat::Binary => M::decode_from_slice(body).expect("binary request"),
        WireFormat::Json => serde_json::from_slice(body).expect("JSON request"),
    }
}

type Sent<M> = Arc<Mutex<Vec<M>>>;

async fn server(
    wire: WireFormat,
) -> (
    Client,
    MockHttpServer,
    Sent<GetOpenOrdersRequest>,
    Sent<GetOrderHistoryRequest>,
) {
    let open: Sent<GetOpenOrdersRequest> = Arc::default();
    let history: Sent<GetOrderHistoryRequest> = Arc::default();
    let (o, h) = (open.clone(), history.clone());
    let http = MockHttpServer::spawn(move |req| match req.path.as_str() {
        OPEN => {
            o.lock().unwrap().push(request(wire, &req.body));
            answer(wire, &GetOpenOrdersResponse::default())
        }
        HISTORY => {
            h.lock().unwrap().push(request(wire, &req.body));
            answer(wire, &GetOrderHistoryResponse::default())
        }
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
    (client, http, open, history)
}

#[tokio::test]
async fn order_lists_send_the_lineage_filter_as_given() {
    for wire in [WireFormat::Binary, WireFormat::Json] {
        let (client, _http, open, history) = server(wire).await;
        let lineage = Some(pid(IdKind::Order, 1234567890123456789));
        client
            .orders
            .list_open_with(ListOpenOrdersOpts {
                lineage_id: lineage.clone(),
                ..Default::default()
            })
            .await
            .unwrap();
        client
            .orders
            .list_history_with(ListOrderHistoryOpts {
                lineage_id: lineage,
                ..Default::default()
            })
            .await
            .unwrap();
        client
            .orders
            .list_open_with(ListOpenOrdersOpts::default())
            .await
            .unwrap();
        client
            .orders
            .list_history_with(ListOrderHistoryOpts::default())
            .await
            .unwrap();
        let open = open.lock().unwrap().clone();
        let history = history.lock().unwrap().clone();
        assert_eq!(open[0].lineage_id, Some(1234567890123456789), "{wire:?}");
        assert_eq!(history[0].lineage_id, Some(1234567890123456789), "{wire:?}");
        assert_eq!(open[1].lineage_id, None, "{wire:?}");
        assert_eq!(history[1].lineage_id, None, "{wire:?}");
    }
}

#[tokio::test]
async fn order_lists_refuse_a_bad_lineage_filter_before_sending() {
    let (client, _http, open, history) = server(WireFormat::Binary).await;
    let zero = polyester::codecs::format_id(0);
    for id in ["", zero.as_str(), "not-an-id!"] {
        let open_err = client
            .orders
            .list_open_with(ListOpenOrdersOpts {
                lineage_id: Some(id.into()),
                ..Default::default()
            })
            .await
            .unwrap_err();
        let history_err = client
            .orders
            .list_history_with(ListOrderHistoryOpts {
                lineage_id: Some(id.into()),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(
            matches!(open_err, Error::Validation { .. }),
            "{id:?}: {open_err:?}"
        );
        assert!(
            matches!(history_err, Error::Validation { .. }),
            "{id:?}: {history_err:?}"
        );
    }
    assert!(open.lock().unwrap().is_empty() && history.lock().unwrap().is_empty());
}
