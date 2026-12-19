//! Order lists (OTO and OTOCO) through the public `orders` service against a
//! local server, in binary and JSON: what create, cancel, get and list send
//! and return, the stream over every page, the refusals that send nothing,
//! and `ORDER_LIST_NOT_SUPPORTED` answered as a normal API error.

use super::hardening_support::{HttpScript, MockHttpServer, on_backoff_clock, pid};
use base64::Engine as _;
use buffa::Message as _;
use futures_util::TryStreamExt as _;
use polyester::models::{
    CreateOrderListParams, CreateOrderType, CreateSide, ListOrderListsOpts, OrderListKey,
    OrderListLimitParams, OrderListOcoParams, OrderSelfTradePrevention, RiskLeg, SubAccountScope,
    TriggerPriceSourceKind,
};
use polyester::proto::orders::v1::{
    CancelOrderListRequest, CancelOrderListResponse, CreateOrderListRequest,
    CreateOrderListResponse, ErrorCode, ErrorDetail, GetOrderListRequest, GetOrderListResponse,
    ListOrderListsRequest, ListOrderListsResponse, OrderList, OrderListLimit, OrderListOco,
    OrderListPhase, SelfTradePreventionMode, Side, StopLossPolicy, TakeProfitPolicy,
    TriggerPriceSource, create_order_list_request, get_order_list_request, order_list,
    risk_execution,
};
use polyester::public_id::IdKind;
use polyester::transport::WireFormat;
use polyester::{Client, Config, Error, Price, Quantity};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CREATE: &str = "/orders.v1.OrdersService/CreateOrderList";
const CANCEL: &str = "/orders.v1.OrdersService/CancelOrderList";
const GET: &str = "/orders.v1.OrdersReadService/GetOrderList";
const LIST: &str = "/orders.v1.OrdersReadService/ListOrderLists";
const WIRES: [WireFormat; 2] = [WireFormat::Binary, WireFormat::Json];

/// A Connect answer in the client's wire format.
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

/// A Connect request body in the client's wire format.
fn request<M: buffa::Message + serde::de::DeserializeOwned + Default>(
    wire: WireFormat,
    body: &[u8],
) -> M {
    match wire {
        WireFormat::Binary => M::decode_from_slice(body).expect("binary request"),
        WireFormat::Json => serde_json::from_slice(body).expect("JSON request"),
    }
}

/// A ConnectRPC error with an `orders.v1.ErrorDetail` carrying `code`.
fn connect_error(status: u16, connect_code: &str, code: Option<ErrorCode>) -> HttpScript {
    let mut body = json!({ "code": connect_code, "message": "refused" });
    if let Some(code) = code {
        let detail = ErrorDetail {
            code: code.into(),
            ..Default::default()
        };
        body["details"] = json!([{
            "type": "orders.v1.ErrorDetail",
            "value": base64::engine::general_purpose::STANDARD_NO_PAD
                .encode(detail.encode_to_vec()),
        }]);
    }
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

fn limit(side: Side, qty: i64, price: i64) -> OrderListLimit {
    OrderListLimit {
        side: side.into(),
        base_qty_scaled: qty,
        price_ticks: price,
        ..Default::default()
    }
}

/// An OTOCO list as the API reads it, its pending OCO submitted.
fn otoco_list(order_list_id: u64, client_list_id: &str) -> OrderList {
    let leg_child = |execution| {
        polyester::proto::orders::v1::RiskExecution {
            execution: Some(execution),
            ..Default::default()
        }
        .into()
    };
    OrderList {
        order_list_id,
        client_list_id: client_list_id.into(),
        symbol_id: 1,
        created_at_ts_ns: 1_700_000_000_000_000_001,
        updated_at_ts_ns: 1_700_000_000_000_000_002,
        revision: 3,
        phase: OrderListPhase::PENDING_SUBMITTED.into(),
        working: limit(Side::Buy, 200, 60_000_000_000_000).into(),
        pending: Some(order_list::Pending::PendingOco(Box::new(OrderListOco {
            side: Side::Sell.into(),
            base_qty_scaled: 150,
            take_profit: TakeProfitPolicy {
                trigger_price_ticks: 65_000_000_000_000,
                child: leg_child(risk_execution::Execution::MarketIoc(Box::default())),
                ..Default::default()
            }
            .into(),
            stop_loss: StopLossPolicy {
                trigger_price_ticks: 58_000_000_000_000,
                child: leg_child(risk_execution::Execution::MarketIoc(Box::default())),
                trigger_price_source: TriggerPriceSource::IndexPrice.into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }))),
        working_order_id: 71,
        take_profit_trigger_id: Some(72),
        stop_loss_trigger_id: Some(73),
        stp_mode: SelfTradePreventionMode::ExpireMaker.into(),
        funding_policy: polyester::proto::orders::v1::OrderListFundingPolicy::ON_ACTIVATION.into(),
        ..Default::default()
    }
}

#[derive(Default)]
struct Seen {
    creates: Vec<Vec<u8>>,
    cancels: Vec<CancelOrderListRequest>,
    gets: Vec<GetOrderListRequest>,
    lists: Vec<ListOrderListsRequest>,
}

struct Server {
    client: Client,
    _http: MockHttpServer,
    seen: Arc<Mutex<Seen>>,
    requests: Arc<AtomicUsize>,
}

/// A server that answers every order list call, or `refuse` for each.
async fn server(wire: WireFormat, refuse: Option<fn() -> HttpScript>) -> Server {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let requests = Arc::new(AtomicUsize::new(0));
    let (s, n) = (seen.clone(), requests.clone());
    let http = MockHttpServer::spawn(move |req| {
        n.fetch_add(1, Ordering::SeqCst);
        if let Some(refuse) = refuse {
            return refuse();
        }
        let mut seen = s.lock().unwrap();
        match req.path.as_str() {
            CREATE => {
                seen.creates.push(req.body.clone());
                let sent: CreateOrderListRequest = request(wire, &req.body);
                answer(
                    wire,
                    &CreateOrderListResponse {
                        order_list_id: 70,
                        client_list_id: sent.client_list_id,
                        symbol_id: sent.symbol_id,
                        working_order_id: 71,
                        accepted_at_ts_ns: 1_700_000_000_000_000_000,
                        ..Default::default()
                    },
                )
            }
            CANCEL => {
                let sent: CancelOrderListRequest = request(wire, &req.body);
                let order_list_id = sent.order_list_id;
                seen.cancels.push(sent);
                answer(
                    wire,
                    &CancelOrderListResponse {
                        order_list_id,
                        revision: 4,
                        phase: OrderListPhase::LIST_CANCELED.into(),
                        drained: true,
                        working_order_id: 71,
                        symbol_id: 1,
                        updated_at_ts_ns: 1_700_000_000_000_000_004,
                        client_list_id: "otoco-1".into(),
                        ..Default::default()
                    },
                )
            }
            GET => {
                let sent: GetOrderListRequest = request(wire, &req.body);
                let list = match sent.selector.clone() {
                    Some(get_order_list_request::Selector::OrderListId(id)) => {
                        otoco_list(id, "otoco-1")
                    }
                    Some(get_order_list_request::Selector::ClientListId(key)) => {
                        otoco_list(70, &key)
                    }
                    None => otoco_list(0, ""),
                };
                seen.gets.push(sent);
                answer(
                    wire,
                    &GetOrderListResponse {
                        order_list: list.into(),
                        ..Default::default()
                    },
                )
            }
            LIST => {
                let sent: ListOrderListsRequest = request(wire, &req.body);
                let (lists, next) = match sent.page_token.as_str() {
                    "" => (vec![otoco_list(80, "a"), otoco_list(79, "b")], "p2"),
                    "p2" => (vec![otoco_list(78, "c")], "p3"),
                    _ => (vec![otoco_list(77, "d")], ""),
                };
                seen.lists.push(sent);
                answer(
                    wire,
                    &ListOrderListsResponse {
                        order_lists: lists,
                        next_page_token: next.into(),
                        ..Default::default()
                    },
                )
            }
            _ => HttpScript::NotFound,
        }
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
    client
        .catalogs
        .hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "BTC-USDT",
                "symbol_id": 1,
                "base_quantity_scale": 5,
                "quote_quantity_scale": 6
            }]
        }))
        .expect("catalog");
    Server {
        client,
        _http: http,
        seen,
        requests,
    }
}

fn qty(decimal: &str) -> Quantity {
    Quantity::from_decimal_str(decimal, 5, Some("BTC-USDT".into()), Some(1)).unwrap()
}

fn price(decimal: &str) -> Price {
    Price::from_decimal_str(decimal, None).unwrap()
}

fn working() -> OrderListLimitParams {
    OrderListLimitParams::new(CreateSide::Buy, qty("0.002"), price("60000"))
}

/// Buy 0.002 BTC at 60000, then sell it at 61000 once the buy has settled.
fn oto() -> CreateOrderListParams {
    let mut pending = OrderListLimitParams::new(CreateSide::Sell, qty("0.002"), price("61000"));
    pending.post_only = true;
    CreateOrderListParams::oto("BTC-USDT", "oto-1", working(), pending)
}

/// Buy 0.002 BTC at 60000, then protect 0.0015 of it with a limit
/// take-profit at 65000 (limit 64990) and a market stop-loss at 58000
/// watching the index price.
fn otoco() -> CreateOrderListParams {
    let mut params = CreateOrderListParams::otoco(
        "BTC-USDT",
        "otoco-1",
        working(),
        OrderListOcoParams::new(
            CreateSide::Sell,
            qty("0.0015"),
            RiskLeg::limit(price("65000"), price("64990")),
            RiskLeg::market(price("58000"))
                .with_trigger_price_source(TriggerPriceSourceKind::IndexPrice),
        ),
    );
    params.self_trade_prevention = Some(OrderSelfTradePrevention::ExpireBoth);
    params
}

/// An OTO create sends both limit orders at the pair's scales and returns
/// the list's receipt, named with the pair's symbol.
#[tokio::test]
async fn an_oto_create_sends_both_limits_and_returns_the_receipt() {
    for wire in WIRES {
        let s = server(wire, None).await;
        let got = s
            .client
            .orders
            .create_order_list(oto())
            .await
            .expect("create");
        assert_eq!(got.order_list_id, pid(IdKind::OrderList, 70), "{wire:?}");
        assert_eq!(got.client_list_id, "oto-1", "{wire:?}");
        assert_eq!(got.symbol_id, 1, "{wire:?}");
        assert_eq!(got.symbol, "BTC-USDT", "{wire:?}");
        assert_eq!(got.working_order_id, pid(IdKind::Order, 71), "{wire:?}");
        assert_eq!(got.accepted_ts_ns, 1_700_000_000_000_000_000, "{wire:?}");

        let seen = s.seen.lock().unwrap();
        let sent: CreateOrderListRequest = request(wire, &seen.creates[0]);
        assert_eq!(sent.subaccount_id, None, "{wire:?}");
        assert_eq!(sent.symbol_id, 1, "{wire:?}");
        assert_eq!(sent.client_list_id, "oto-1", "{wire:?}");
        let working = sent.working.as_option().expect("working");
        assert_eq!(
            (working.side, working.base_qty_scaled, working.price_ticks),
            (Side::Buy.into(), 200, 60_000_000_000_000),
            "{wire:?}"
        );
        assert!(!working.post_only, "{wire:?}");
        match sent.pending.as_ref() {
            Some(create_order_list_request::Pending::PendingOrder(pending)) => {
                assert_eq!(
                    (pending.side, pending.base_qty_scaled, pending.price_ticks),
                    (Side::Sell.into(), 200, 61_000_000_000_000),
                    "{wire:?}"
                );
                assert!(pending.post_only, "{wire:?}");
            }
            other => panic!("{wire:?}: want a pending order, got {other:?}"),
        }
    }
}

/// An OTOCO create sends the OCO's side, quantity and both legs as an
/// order's attached take-profit and stop-loss, and the self-trade
/// prevention mode given. A retry sends the identical request.
#[tokio::test]
async fn an_otoco_create_sends_its_legs_and_a_retry_sends_the_same_request() {
    for wire in WIRES {
        let s = server(wire, None).await;
        let first = s.client.orders.create_order_list(otoco()).await.unwrap();
        let second = s.client.orders.create_order_list(otoco()).await.unwrap();
        assert_eq!(first, second, "{wire:?}");
        let seen = s.seen.lock().unwrap();
        assert_eq!(seen.creates[0], seen.creates[1], "{wire:?}");
        let sent: CreateOrderListRequest = request(wire, &seen.creates[0]);
        assert_eq!(sent.client_list_id, "otoco-1", "{wire:?}");
        assert_eq!(
            sent.stp_mode,
            SelfTradePreventionMode::ExpireBoth,
            "{wire:?}"
        );
        let oco = match sent.pending.as_ref() {
            Some(create_order_list_request::Pending::PendingOco(oco)) => oco,
            other => panic!("{wire:?}: want a pending OCO, got {other:?}"),
        };
        assert_eq!(oco.side, Side::Sell, "{wire:?}");
        assert_eq!(oco.base_qty_scaled, 150, "{wire:?}");
        let tp = oco.take_profit.as_option().expect("take_profit");
        assert_eq!(tp.trigger_price_ticks, 65_000_000_000_000, "{wire:?}");
        match tp.child.as_option().and_then(|c| c.execution.as_ref()) {
            Some(risk_execution::Execution::LimitGtc(limit)) => {
                assert_eq!(limit.price_ticks, 64_990_000_000_000, "{wire:?}")
            }
            other => panic!("{wire:?} take_profit child: {other:?}"),
        }
        let sl = oco.stop_loss.as_option().expect("stop_loss");
        assert_eq!(sl.trigger_price_ticks, 58_000_000_000_000, "{wire:?}");
        assert_eq!(
            sl.trigger_price_source,
            TriggerPriceSource::IndexPrice,
            "{wire:?}"
        );
        assert!(
            matches!(
                sl.child.as_option().and_then(|c| c.execution.as_ref()),
                Some(risk_execution::Execution::MarketIoc(_))
            ),
            "{wire:?}"
        );
    }
}

/// Cancel sends the list's ID and sub-account and returns the list's state.
#[tokio::test]
async fn cancel_sends_the_list_id_and_returns_the_state() {
    for wire in WIRES {
        let s = server(wire, None).await;
        let got = s
            .client
            .orders
            .cancel_order_list(&pid(IdKind::OrderList, 70), SubAccountScope::Id(5))
            .await
            .expect("cancel");
        assert_eq!(got.order_list_id, pid(IdKind::OrderList, 70), "{wire:?}");
        assert_eq!(got.revision, 4, "{wire:?}");
        assert_eq!(got.phase, "canceled", "{wire:?}");
        assert!(got.drained, "{wire:?}");
        assert_eq!(got.working_order_id, pid(IdKind::Order, 71), "{wire:?}");
        assert_eq!((got.symbol_id, got.symbol.as_str()), (1, "BTC-USDT"));
        assert_eq!(got.updated_ts_ns, 1_700_000_000_000_000_004, "{wire:?}");
        assert_eq!(got.client_list_id, "otoco-1", "{wire:?}");
        let seen = s.seen.lock().unwrap();
        assert_eq!(seen.cancels[0].order_list_id, 70, "{wire:?}");
        assert_eq!(seen.cancels[0].subaccount_id, Some(5), "{wire:?}");
    }
}

/// Get by ID and by client list ID sends that selector and returns the
/// list: quantities at the pair's scale, the legs, and the trigger IDs as
/// `trg_` public IDs.
#[tokio::test]
async fn get_by_id_and_by_client_list_id_returns_the_list() {
    for wire in WIRES {
        let s = server(wire, None).await;
        let by_id = s
            .client
            .orders
            .get_order_list(
                OrderListKey::OrderListId(pid(IdKind::OrderList, 70)),
                SubAccountScope::Default,
            )
            .await
            .expect("by id");
        let by_key = s
            .client
            .orders
            .get_order_list(
                OrderListKey::ClientListId("otoco-1".into()),
                SubAccountScope::Main,
            )
            .await
            .expect("by key");
        assert_eq!(by_id, by_key, "{wire:?}");
        {
            let seen = s.seen.lock().unwrap();
            assert_eq!(
                seen.gets[0].selector,
                Some(get_order_list_request::Selector::OrderListId(70)),
                "{wire:?}"
            );
            assert_eq!(
                seen.gets[1].selector,
                Some(get_order_list_request::Selector::ClientListId(
                    "otoco-1".into()
                )),
                "{wire:?}"
            );
        }
        let list = by_id;
        assert_eq!(list.order_list_id, pid(IdKind::OrderList, 70), "{wire:?}");
        assert_eq!(list.symbol, "BTC-USDT", "{wire:?}");
        assert_eq!(list.phase, "pending_submitted", "{wire:?}");
        // Read quantities take the pair's scale from the catalogs, as order
        // reads do.
        let scaled = |q: Option<&Quantity>| q.map(|q| (q.as_scaled(), q.scale()));
        assert_eq!(
            scaled(list.working.qty.as_ref()),
            Some((200, Some(5))),
            "{wire:?}"
        );
        let oco = list.pending_oco.as_ref().expect("pending_oco");
        assert_eq!(scaled(oco.qty.as_ref()), Some((150, Some(5))), "{wire:?}");
        let sl = oco.stop_loss.as_ref().expect("stop_loss");
        assert_eq!(sl.order_type, Some(CreateOrderType::Market), "{wire:?}");
        assert_eq!(
            sl.trigger_price_source,
            Some(TriggerPriceSourceKind::IndexPrice),
            "{wire:?}"
        );
        assert_eq!(
            list.take_profit_trigger_id,
            Some(pid(IdKind::Trigger, 72)),
            "{wire:?}"
        );
        assert_eq!(
            list.stop_loss_trigger_id,
            Some(pid(IdKind::Trigger, 73)),
            "{wire:?}"
        );
        assert_eq!(list.funding_policy, "on_activation", "{wire:?}");
    }
}

/// A get answered `unavailable` while history catches up is sent again,
/// unchanged, and returns the list.
#[tokio::test]
async fn get_retries_unavailable_with_the_same_request() {
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let seen = bodies.clone();
    let http = MockHttpServer::spawn(move |req| {
        let mut seen = seen.lock().unwrap();
        seen.push(req.body.clone());
        if seen.len() == 1 {
            return connect_error(503, "unavailable", None);
        }
        answer(
            WireFormat::Binary,
            &GetOrderListResponse {
                order_list: otoco_list(70, "otoco-1").into(),
                ..Default::default()
            },
        )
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
    let list = on_backoff_clock(client.orders.get_order_list(
        OrderListKey::OrderListId(pid(IdKind::OrderList, 70)),
        SubAccountScope::Default,
    ))
    .await
    .expect("get after a retry");
    assert_eq!(list.order_list_id, pid(IdKind::OrderList, 70));
    // Without catalogs the quantities keep no scale and the symbol is empty.
    assert_eq!(list.symbol, "");
    assert_eq!(list.working.qty.as_ref().map(|q| q.scale()), Some(None));
    let bodies = bodies.lock().unwrap();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0], bodies[1]);
}

/// A list sends its filters and returns one page, and the stream follows
/// `next_page_token` until it is empty, sending the same filters with each
/// token.
#[tokio::test]
async fn list_sends_its_filters_and_the_stream_follows_every_page() {
    for wire in WIRES {
        let s = server(wire, None).await;
        let opts = ListOrderListsOpts {
            symbol: Some("BTC-USDT".into()),
            phase: Some("pending_submitted".into()),
            open_only: true,
            limit: Some(2),
            ..Default::default()
        };
        let page = s
            .client
            .orders
            .list_order_lists(opts.clone())
            .await
            .expect("page");
        assert_eq!(page.order_lists.len(), 2, "{wire:?}");
        assert_eq!(page.next_page_token, "p2", "{wire:?}");
        assert_eq!(page.order_lists[0].symbol, "BTC-USDT", "{wire:?}");

        let all: Vec<_> = s
            .client
            .orders
            .order_lists(opts)
            .try_collect()
            .await
            .expect("stream");
        let ids: Vec<_> = all.iter().map(|l| l.order_list_id.clone()).collect();
        assert_eq!(
            ids,
            [80, 79, 78, 77].map(|id| pid(IdKind::OrderList, id)),
            "{wire:?}"
        );
        let seen = s.seen.lock().unwrap();
        let tokens: Vec<_> = seen.lists.iter().map(|r| r.page_token.as_str()).collect();
        assert_eq!(tokens, ["", "", "p2", "p3"], "{wire:?}");
        for sent in &seen.lists {
            assert_eq!(sent.symbol_id, 1, "{wire:?}");
            assert_eq!(sent.phase, OrderListPhase::PENDING_SUBMITTED, "{wire:?}");
            assert!(sent.open_only, "{wire:?}");
            assert_eq!(sent.limit, 2, "{wire:?}");
            assert_eq!(sent.subaccount_id, None, "{wire:?}");
        }
    }
}

/// Mistakes refused before sending: neither or both pending members,
/// DECREMENT, an order list ID that is 0 or malformed, a client list ID that
/// breaks its rule, a page size above 500 and an unknown phase.
#[tokio::test]
async fn local_refusals_send_nothing() {
    let s = server(WireFormat::Binary, None).await;
    let orders = &s.client.orders;
    let coded = |err: Error| match err {
        Error::Api { code, .. } => code,
        other => panic!("want Error::Api, got {other:?}"),
    };

    let mut neither = oto();
    neither.pending_order = None;
    assert_eq!(
        coded(orders.create_order_list(neither).await.unwrap_err()),
        "ERROR_CODE_VALIDATION_ERROR"
    );
    let mut both = otoco();
    both.pending_order = oto().pending_order;
    assert!(matches!(
        orders.create_order_list(both).await,
        Err(Error::Validation(_))
    ));
    let mut decrement = otoco();
    decrement.self_trade_prevention = Some(OrderSelfTradePrevention::Decrement);
    assert_eq!(
        coded(orders.create_order_list(decrement).await.unwrap_err()),
        "ERROR_CODE_STP_MODE_NOT_ALLOWED"
    );

    assert_eq!(
        coded(
            orders
                .cancel_order_list("ol_1", SubAccountScope::Default)
                .await
                .unwrap_err()
        ),
        "ERROR_CODE_VALIDATION_ERROR"
    );
    for bad in ["", "70", &pid(IdKind::Order, 70)] {
        assert!(
            matches!(
                orders
                    .cancel_order_list(bad, SubAccountScope::Default)
                    .await,
                Err(Error::Validation(_))
            ),
            "{bad:?}"
        );
        assert!(
            matches!(
                orders
                    .get_order_list(
                        OrderListKey::OrderListId(bad.to_owned()),
                        SubAccountScope::Default
                    )
                    .await,
                Err(Error::Validation(_))
            ),
            "{bad:?}"
        );
    }
    assert_eq!(
        coded(
            orders
                .get_order_list(
                    OrderListKey::ClientListId("bad key".into()),
                    SubAccountScope::Default
                )
                .await
                .unwrap_err()
        ),
        "ERROR_CODE_CLIENT_LIST_ID_INVALID"
    );
    for opts in [
        ListOrderListsOpts {
            limit: Some(501),
            ..Default::default()
        },
        ListOrderListsOpts {
            phase: Some("working".into()),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            orders.list_order_lists(opts.clone()).await,
            Err(Error::Validation(_))
        ));
        let first: Result<Vec<_>, _> = orders.order_lists(opts).try_collect().await;
        assert!(matches!(first, Err(Error::Validation(_))));
    }
    assert_eq!(
        s.requests.load(Ordering::SeqCst),
        0,
        "a refused call was sent"
    );
}

/// Until the feature opens, the API answers create and cancel with
/// `ERROR_CODE_ORDER_LIST_NOT_SUPPORTED`: a normal API error with that code.
#[tokio::test]
async fn order_list_not_supported_is_an_api_error_with_its_code() {
    fn not_supported() -> HttpScript {
        connect_error(
            400,
            "failed_precondition",
            Some(ErrorCode::ERROR_CODE_ORDER_LIST_NOT_SUPPORTED),
        )
    }
    for wire in WIRES {
        let s = server(wire, Some(not_supported)).await;
        let created = s.client.orders.create_order_list(otoco()).await;
        let canceled = s
            .client
            .orders
            .cancel_order_list(&pid(IdKind::OrderList, 70), SubAccountScope::Default)
            .await;
        for (call, got) in [
            ("create", created.map(drop)),
            ("cancel", canceled.map(drop)),
        ] {
            match got {
                Err(err @ Error::Api { .. }) => {
                    assert!(
                        matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_ORDER_LIST_NOT_SUPPORTED"),
                        "{wire:?} {call}: {err:?}"
                    );
                    assert!(!err.is_retryable(), "{wire:?} {call}: {err:?}");
                    assert!(!err.mutation_outcome_unknown(), "{wire:?} {call}: {err:?}");
                }
                other => panic!("{wire:?} {call}: want Error::Api, got {other:?}"),
            }
        }
        assert_eq!(s.requests.load(Ordering::SeqCst), 2, "{wire:?}");
    }
}
