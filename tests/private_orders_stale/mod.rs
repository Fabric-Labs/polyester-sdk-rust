//! The private order stream's stale report across a resume, through
//! `orders.subscribe` against a local private WebSocket over real TCP.
//!
//! A resumed subscription keeps the earlier stale report: its `Subscribed`
//! says nothing about freshness. The new subscription re-sends an Unavailable
//! that still holds before its Ready, so the report clears only with an
//! Available, or with a Ready that no Unavailable preceded.

use super::hardening_support::pid;
use buffa::Message as _;
use futures_util::{SinkExt, StreamExt};
use polyester::models::{OrdersStale, PrivateOrdersEvent};
use polyester::proto::orders::v1::Order as ProtoOrder;
use polyester::proto::privatews::v1::{
    Available, ClientMessage, Ready, ServerMessage, SnapshotBegin, SnapshotEnd, SnapshotPage,
    Subscribe, Subscribed, Unavailable, UnavailableReason, client_message, server_message::Frame,
};
use polyester::public_id::IdKind;
use polyester::realtime::PrivateOrdersSubscription;
use polyester::{Client, Config};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::http::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const ACCOUNT: u64 = 8_215_573_541_720_371;
const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const WAIT: Duration = Duration::from_secs(10);
/// Shorter than the client's 3-second heartbeat timeout.
const QUIET: Duration = Duration::from_millis(300);

/// A local API host: answers realtime token requests and hands each private
/// WebSocket to the test.
struct PrivateWs {
    addr: std::net::SocketAddr,
    sockets: mpsc::UnboundedReceiver<Socket>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for PrivateWs {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl PrivateWs {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, sockets) = mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Some(socket) = serve(stream).await {
                        let _ = tx.send(socket);
                    }
                });
            }
        });
        Self {
            addr,
            sockets,
            server,
        }
    }

    fn client(&self) -> Client {
        Client::new(Config {
            api_url: Some(format!("http://{}", self.addr)),
            api_key_id: Some("orders-stream".into()),
            api_private_key: Some(KEY.into()),
            default_account_id: Some(pid(IdKind::Account, ACCOUNT)),
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap()
    }

    /// The next private WebSocket, after its auth, with its subscribe request.
    async fn accept(&mut self) -> (Socket, Subscribe) {
        let mut socket = tokio::time::timeout(WAIT, self.sockets.recv())
            .await
            .expect("private WebSocket in time")
            .expect("server running");
        match socket.recv().await {
            client_message::Op::Auth(_) => {}
            other => panic!("expected auth, got {other:?}"),
        }
        let subscribe = match socket.recv().await {
            client_message::Op::Subscribe(subscribe) => *subscribe,
            other => panic!("expected subscribe, got {other:?}"),
        };
        (socket, subscribe)
    }
}

/// Answers a token request, or upgrades the private WebSocket and returns it.
async fn serve(mut stream: TcpStream) -> Option<Socket> {
    let mut head = [0u8; 32];
    let n = stream.peek(&mut head).await.ok()?;
    if n == 0 || head.starts_with(b"HEAD / ") {
        return None;
    }
    if !head[..n].starts_with(b"GET /v1/ws/private") {
        let mut request = Vec::new();
        let mut buf = [0u8; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            request.extend_from_slice(&buf[..n]);
        }
        let body = r#"{"token":"token"}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.ok()?;
        return None;
    }
    #[allow(clippy::result_large_err)]
    let select = |_: &Request<()>, mut response: Response<()>| {
        response.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            "polyester.v1.proto".parse().unwrap(),
        );
        Ok(response)
    };
    let ws = tokio_tungstenite::accept_hdr_async(stream, select)
        .await
        .ok()?;
    Some(Socket { ws })
}

struct Socket {
    ws: WebSocketStream<TcpStream>,
}

impl Socket {
    async fn recv(&mut self) -> client_message::Op {
        loop {
            let frame = tokio::time::timeout(WAIT, self.ws.next())
                .await
                .expect("client frame in time")
                .expect("socket open")
                .expect("readable frame");
            if let Message::Binary(bytes) = frame {
                return ClientMessage::decode_from_slice(&bytes)
                    .unwrap()
                    .op
                    .expect("an operation");
            }
        }
    }

    async fn send(&mut self, sub: &str, seq: u64, frame: impl Into<Frame>) {
        let msg = ServerMessage {
            sub: sub.into(),
            seq,
            frame: Some(frame.into()),
            ..Default::default()
        };
        self.ws
            .send(Message::Binary(msg.encode_to_vec().into()))
            .await
            .unwrap();
    }

    async fn confirm(&mut self, request: &Subscribe, sub: &str) {
        let subscribed = Subscribed {
            id: request.id.clone(),
            account: request.account,
            ..Default::default()
        };
        self.send(sub, 0, subscribed).await;
    }

    /// A one-page snapshot as seq 1..=3, ending at `cursor`; returns the next seq.
    async fn snapshot(&mut self, sub: &str, cursor: &str, ids: &[u64]) -> u64 {
        self.snapshot_at(sub, 1, cursor, ids).await
    }

    /// A one-page snapshot from seq `first`, ending at `cursor`; returns the
    /// next seq.
    async fn snapshot_at(&mut self, sub: &str, first: u64, cursor: &str, ids: &[u64]) -> u64 {
        self.send(sub, first, SnapshotBegin::default()).await;
        let page = SnapshotPage {
            orders: ids
                .iter()
                .map(|&order_id| ProtoOrder {
                    order_id,
                    symbol_id: 2,
                    version: 1,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        self.send(sub, first + 1, page).await;
        let end = SnapshotEnd {
            cursor: cursor.into(),
            count: ids.len() as u32,
            ..Default::default()
        };
        self.send(sub, first + 2, end).await;
        first + 3
    }

    async fn close(&mut self, code: u16) {
        let frame = CloseFrame {
            code: CloseCode::from(code),
            reason: "".into(),
        };
        self.ws.close(Some(frame)).await.unwrap();
    }
}

fn order_unavailable(ids: &[u64]) -> Unavailable {
    Unavailable {
        reason: UnavailableReason::ORDER_UNAVAILABLE.into(),
        order_ids: ids.to_vec(),
        ..Default::default()
    }
}

fn stale(ids: &[u64]) -> OrdersStale {
    OrdersStale {
        stale: true,
        reason: "order_unavailable".into(),
        order_ids: ids.iter().map(|&id| pid(IdKind::Order, id)).collect(),
    }
}

async fn next(orders: &mut PrivateOrdersSubscription) -> PrivateOrdersEvent {
    tokio::time::timeout(WAIT, orders.recv())
        .await
        .expect("event in time")
        .expect("stream open")
}

async fn expect_connected(orders: &mut PrivateOrdersSubscription) {
    let event = next(orders).await;
    assert!(matches!(event, PrivateOrdersEvent::Connected), "{event:?}");
}

async fn expect_disconnected(orders: &mut PrivateOrdersSubscription) {
    let event = next(orders).await;
    assert!(
        matches!(event, PrivateOrdersEvent::Disconnected),
        "{event:?}"
    );
}

async fn expect_ready(orders: &mut PrivateOrdersSubscription) {
    let event = next(orders).await;
    assert!(matches!(event, PrivateOrdersEvent::Ready), "{event:?}");
}

async fn expect_snapshot(orders: &mut PrivateOrdersSubscription) -> Vec<String> {
    match next(orders).await {
        PrivateOrdersEvent::Snapshot(snapshot) => {
            snapshot.into_iter().map(|order| order.order_id).collect()
        }
        other => panic!("expected a snapshot, got {other:?}"),
    }
}

async fn expect_stale(orders: &mut PrivateOrdersSubscription) -> OrdersStale {
    match next(orders).await {
        PrivateOrdersEvent::Stale(stale) => stale,
        other => panic!("expected Stale, got {other:?}"),
    }
}

async fn expect_quiet(orders: &mut PrivateOrdersSubscription) {
    if let Ok(event) = tokio::time::timeout(QUIET, orders.recv()).await {
        panic!("expected no event, got {event:?}");
    }
}

fn view_behind() -> Unavailable {
    Unavailable {
        reason: UnavailableReason::VIEW_BEHIND.into(),
        ..Default::default()
    }
}

/// The report of a `view_behind`: the whole view, naming no orders.
fn stale_view() -> OrdersStale {
    OrdersStale {
        stale: true,
        reason: "view_behind".into(),
        order_ids: Vec::new(),
    }
}

/// A stream whose view has the orders `ids` with `stale_ids` unavailable,
/// resumed over a new socket after a 1001 close: the new subscription is
/// confirmed and sends nothing yet. Returns the stream and the new socket.
async fn resumed_with_stale_orders(
    ws: &mut PrivateWs,
    client: &Client,
    ids: &[u64],
    stale_ids: &[u64],
) -> (PrivateOrdersSubscription, Socket, Subscribe) {
    resumed_with(
        ws,
        client,
        ids,
        order_unavailable(stale_ids),
        stale(stale_ids),
    )
    .await
}

/// A stream whose view has the orders `ids` and was reported stale by
/// `unavailable` (as `report`), resumed over a new socket after a 1001
/// close, as [`resumed_with_stale_orders`].
async fn resumed_with(
    ws: &mut PrivateWs,
    client: &Client,
    ids: &[u64],
    unavailable: Unavailable,
    report: OrdersStale,
) -> (PrivateOrdersSubscription, Socket, Subscribe) {
    let mut orders = client.orders.subscribe(None).await.unwrap();
    let (mut socket, request) = ws.accept().await;
    assert_eq!(request.cursor, "");
    socket.confirm(&request, "s1").await;
    let seq = socket.snapshot("s1", "c1", ids).await;
    socket.send("s1", seq, unavailable).await;
    socket.send("s1", seq + 1, Ready::default()).await;
    expect_connected(&mut orders).await;
    expect_snapshot(&mut orders).await;
    assert_eq!(expect_stale(&mut orders).await, report);
    expect_ready(&mut orders).await;

    socket.close(1001).await;
    expect_disconnected(&mut orders).await;
    let (mut socket, request) = ws.accept().await;
    assert_eq!(request.cursor, "c1");
    socket.confirm(&request, "s2").await;
    expect_connected(&mut orders).await;
    (orders, socket, request)
}

/// A resume keeps the stale report: `Subscribed` clears nothing, a consumer
/// that joins meanwhile is told the view is stale, the re-sent Unavailable
/// changes nothing, and only Available clears it.
#[tokio::test]
async fn a_resume_keeps_the_stale_report_until_available() {
    let mut ws = PrivateWs::start().await;
    let client = ws.client();
    let (mut orders, mut socket, _) = resumed_with_stale_orders(&mut ws, &client, &[9], &[9]).await;
    expect_quiet(&mut orders).await;

    let mut late = client.orders.subscribe(None).await.unwrap();
    expect_connected(&mut late).await;
    assert_eq!(
        expect_snapshot(&mut late).await,
        vec![pid(IdKind::Order, 9)]
    );
    assert_eq!(expect_stale(&mut late).await, stale(&[9]));
    expect_quiet(&mut late).await;

    socket.send("s2", 1, order_unavailable(&[9])).await;
    socket.send("s2", 2, Ready::default()).await;
    expect_ready(&mut orders).await;
    expect_ready(&mut late).await;
    expect_quiet(&mut orders).await;
    expect_quiet(&mut late).await;

    socket.send("s2", 3, Available::default()).await;
    assert_eq!(expect_stale(&mut orders).await, OrdersStale::default());
    assert_eq!(expect_stale(&mut late).await, OrdersStale::default());
    expect_quiet(&mut orders).await;
}

/// A quiet resume, `Subscribed` then `Ready`, clears the report at Ready. An
/// Unavailable after that Ready makes the view stale again.
#[tokio::test]
async fn a_quiet_resume_clears_the_stale_report_at_ready() {
    let mut ws = PrivateWs::start().await;
    let client = ws.client();
    let (mut orders, mut socket, _) = resumed_with_stale_orders(&mut ws, &client, &[9], &[9]).await;
    expect_quiet(&mut orders).await;

    socket.send("s2", 1, Ready::default()).await;
    expect_ready(&mut orders).await;
    assert_eq!(expect_stale(&mut orders).await, OrdersStale::default());
    expect_quiet(&mut orders).await;

    socket.send("s2", 2, order_unavailable(&[9])).await;
    assert_eq!(expect_stale(&mut orders).await, stale(&[9]));
    expect_quiet(&mut orders).await;
}

/// A resume that cannot continue from the cursor starts with a fresh
/// snapshot. The snapshot clears nothing: the earlier report holds until the
/// Ready, and an Unavailable sent between the snapshot and the Ready replaces
/// it and keeps the view stale at that Ready.
#[tokio::test]
async fn a_snapshot_then_unavailable_on_a_resume_keeps_its_orders_stale() {
    let mut ws = PrivateWs::start().await;
    let client = ws.client();
    let (mut orders, mut socket, _) =
        resumed_with_stale_orders(&mut ws, &client, &[7, 9], &[9]).await;
    expect_quiet(&mut orders).await;

    let seq = socket.snapshot("s2", "c2", &[7, 8]).await;
    assert_eq!(
        expect_snapshot(&mut orders).await,
        vec![pid(IdKind::Order, 7), pid(IdKind::Order, 8)]
    );
    expect_quiet(&mut orders).await;
    socket.send("s2", seq, order_unavailable(&[8])).await;
    socket.send("s2", seq + 1, Ready::default()).await;
    assert_eq!(expect_stale(&mut orders).await, stale(&[8]));
    expect_ready(&mut orders).await;
    expect_quiet(&mut orders).await;
}

/// A fresh snapshot then Ready, with no Unavailable, is a quiet resume too:
/// the report clears at the Ready, not at the snapshot.
#[tokio::test]
async fn a_snapshot_then_ready_on_a_resume_clears_the_stale_report_at_ready() {
    let mut ws = PrivateWs::start().await;
    let client = ws.client();
    let (mut orders, mut socket, _) = resumed_with_stale_orders(&mut ws, &client, &[9], &[9]).await;
    expect_quiet(&mut orders).await;

    let seq = socket.snapshot("s2", "c2", &[9]).await;
    assert_eq!(
        expect_snapshot(&mut orders).await,
        vec![pid(IdKind::Order, 9)]
    );
    expect_quiet(&mut orders).await;
    socket.send("s2", seq, Ready::default()).await;
    expect_ready(&mut orders).await;
    assert_eq!(expect_stale(&mut orders).await, OrdersStale::default());
    expect_quiet(&mut orders).await;
}

/// A whole-view report (`view_behind`) is carried across a resume as an
/// order report is: a consumer that joins meanwhile is told, the re-sent
/// Unavailable changes nothing, the Ready after it leaves the view stale, and
/// only Available clears it.
#[tokio::test]
async fn a_resume_keeps_a_view_behind_report_until_available() {
    let mut ws = PrivateWs::start().await;
    let client = ws.client();
    let (mut orders, mut socket, _) =
        resumed_with(&mut ws, &client, &[9], view_behind(), stale_view()).await;
    expect_quiet(&mut orders).await;

    let mut late = client.orders.subscribe(None).await.unwrap();
    expect_connected(&mut late).await;
    assert_eq!(
        expect_snapshot(&mut late).await,
        vec![pid(IdKind::Order, 9)]
    );
    assert_eq!(expect_stale(&mut late).await, stale_view());
    expect_quiet(&mut late).await;

    socket.send("s2", 1, view_behind()).await;
    socket.send("s2", 2, Ready::default()).await;
    expect_ready(&mut orders).await;
    expect_ready(&mut late).await;
    expect_quiet(&mut orders).await;
    expect_quiet(&mut late).await;

    socket.send("s2", 3, Available::default()).await;
    assert_eq!(expect_stale(&mut orders).await, OrdersStale::default());
    assert_eq!(expect_stale(&mut late).await, OrdersStale::default());
    expect_quiet(&mut orders).await;
}

/// The new subscription's Unavailable replaces the earlier report, and the
/// Ready after it leaves the view stale.
#[tokio::test]
async fn an_unavailable_before_ready_on_a_resume_keeps_its_orders_stale() {
    let mut ws = PrivateWs::start().await;
    let client = ws.client();
    let (mut orders, mut socket, _) =
        resumed_with_stale_orders(&mut ws, &client, &[7, 9], &[9]).await;
    expect_quiet(&mut orders).await;

    socket.send("s2", 1, order_unavailable(&[7])).await;
    socket.send("s2", 2, Ready::default()).await;
    assert_eq!(expect_stale(&mut orders).await, stale(&[7]));
    expect_ready(&mut orders).await;
    expect_quiet(&mut orders).await;

    let mut late = client.orders.subscribe(None).await.unwrap();
    expect_connected(&mut late).await;
    expect_snapshot(&mut late).await;
    expect_ready(&mut late).await;
    assert_eq!(expect_stale(&mut late).await, stale(&[7]));
}

/// A later Unavailable replaces the earlier one's orders.
#[tokio::test]
async fn a_later_unavailable_replaces_the_stale_orders() {
    let mut ws = PrivateWs::start().await;
    let client = ws.client();
    let mut orders = client.orders.subscribe(None).await.unwrap();
    let (mut socket, request) = ws.accept().await;
    socket.confirm(&request, "s1").await;
    let seq = socket.snapshot("s1", "c1", &[7, 9]).await;
    socket.send("s1", seq, order_unavailable(&[7, 9])).await;
    socket.send("s1", seq + 1, order_unavailable(&[9])).await;
    expect_connected(&mut orders).await;
    expect_snapshot(&mut orders).await;
    assert_eq!(expect_stale(&mut orders).await, stale(&[7, 9]));
    assert_eq!(expect_stale(&mut orders).await, stale(&[9]));

    let mut late = client.orders.subscribe(None).await.unwrap();
    expect_connected(&mut late).await;
    expect_snapshot(&mut late).await;
    assert_eq!(expect_stale(&mut late).await, stale(&[9]));
}

/// Without a reconnect, Unavailable then Available reports stale, then
/// current, once: an Available while the view is current reports nothing.
#[tokio::test]
async fn unavailable_then_available_without_a_reconnect() {
    let mut ws = PrivateWs::start().await;
    let client = ws.client();
    let mut orders = client.orders.subscribe(None).await.unwrap();
    let (mut socket, request) = ws.accept().await;
    socket.confirm(&request, "s1").await;
    let seq = socket.snapshot("s1", "c1", &[9]).await;
    socket.send("s1", seq, order_unavailable(&[9])).await;
    socket.send("s1", seq + 1, Ready::default()).await;
    socket.send("s1", seq + 2, Available::default()).await;
    expect_connected(&mut orders).await;
    expect_snapshot(&mut orders).await;
    assert_eq!(expect_stale(&mut orders).await, stale(&[9]));
    expect_ready(&mut orders).await;
    assert_eq!(expect_stale(&mut orders).await, OrdersStale::default());
    expect_quiet(&mut orders).await;

    socket.send("s1", seq + 3, Available::default()).await;
    expect_quiet(&mut orders).await;
}

/// Every Unavailable that applies when the server sends Ready arrives before
/// it, wherever it falls: here before the snapshot of a fresh subscribe. The
/// view is still stale at Ready, Ready clears nothing, and a consumer that
/// joins later is told so.
#[tokio::test]
async fn an_unavailable_ahead_of_the_snapshot_keeps_the_view_stale_at_ready() {
    let mut ws = PrivateWs::start().await;
    let client = ws.client();
    let mut orders = client.orders.subscribe(None).await.unwrap();
    let (mut socket, request) = ws.accept().await;
    socket.confirm(&request, "s1").await;
    socket.send("s1", 1, order_unavailable(&[9])).await;
    let seq = socket.snapshot_at("s1", 2, "c1", &[7, 9]).await;
    socket.send("s1", seq, Ready::default()).await;
    expect_connected(&mut orders).await;
    let mut stale_reports = Vec::new();
    loop {
        match next(&mut orders).await {
            PrivateOrdersEvent::Stale(report) => stale_reports.push(report),
            PrivateOrdersEvent::Snapshot(snapshot) => assert_eq!(snapshot.len(), 2),
            PrivateOrdersEvent::Ready => break,
            other => panic!("expected the snapshot, Stale or Ready, got {other:?}"),
        }
    }
    assert_eq!(stale_reports, vec![stale(&[9])]);
    expect_quiet(&mut orders).await;

    let mut late = client.orders.subscribe(None).await.unwrap();
    expect_connected(&mut late).await;
    expect_snapshot(&mut late).await;
    expect_ready(&mut late).await;
    assert_eq!(expect_stale(&mut late).await, stale(&[9]));
}

/// A temporary failure before Ready on a resume, Unavailable then Available:
/// the Available ends the outage, so the view is current at the Ready that
/// follows, and nothing turns it stale again.
#[tokio::test]
async fn an_outage_that_ends_before_ready_leaves_the_view_current() {
    let mut ws = PrivateWs::start().await;
    let client = ws.client();
    let (mut orders, mut socket, _) = resumed_with_stale_orders(&mut ws, &client, &[9], &[9]).await;
    expect_quiet(&mut orders).await;

    socket.send("s2", 1, order_unavailable(&[7])).await;
    assert_eq!(expect_stale(&mut orders).await, stale(&[7]));
    socket.send("s2", 2, Available::default()).await;
    assert_eq!(expect_stale(&mut orders).await, OrdersStale::default());
    socket.send("s2", 3, Ready::default()).await;
    expect_ready(&mut orders).await;
    expect_quiet(&mut orders).await;
}
