//! The order stream against a local fake private WebSocket server.
//!
//! Each socket is a real WebSocket over an in-process duplex pipe, and time is
//! paused: Tokio advances the clock only once every task waits, so heartbeat,
//! backoff and token timing are deterministic and the tests take no wall time.

use super::*;
use crate::codecs::decode::order_from_proto;
use crate::codecs::scalars::format_id;
use crate::models::{OrderStreamEvent, OrderUnitEvent};
use crate::proto::orders::v1::{Order as ProtoOrder, OrderStatus};
use crate::proto::privatews::v1::{
    Available, Ready, RequestError, ResyncRequired, SnapshotBegin, SnapshotEnd, SnapshotPage,
    SubscribeExpiring, SubscribeRefreshed, Subscribed, TokenExpiring, Unavailable,
    UnavailableReason, Unit, UnitEvent, order_event, resync_required, server_message::Frame,
};
use futures_util::Sink;
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite;

const ACCOUNT: u64 = 42;
const WAIT: Duration = Duration::from_secs(60);

struct FakeState {
    servers: mpsc::UnboundedSender<FakeServer>,
    connect_tokens: AtomicUsize,
    subscribe_tokens: AtomicUsize,
    subscribe_channels: Mutex<Vec<String>>,
    subscribe_error: Mutex<Option<Error>>,
    /// How the client's outgoing writes on the current socket behave.
    writes: Arc<Mutex<Writes>>,
    /// HTTP answers that refuse the next upgrades, in order.
    refusals: Mutex<VecDeque<String>>,
    /// The wall clock an HTTP-date `Retry-After` of a refusal is read at.
    #[cfg(feature = "test-util")]
    wall_now: Mutex<Option<std::time::SystemTime>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Writes {
    Pass,
    /// Every write waits forever, as on a peer that stopped reading.
    Block,
    /// Every write fails, as on a reset connection.
    Fail,
}

/// The client's sink, with writes that can be made to block or fail.
struct ControlledSink {
    inner: WsSink,
    writes: Arc<Mutex<Writes>>,
}

impl Sink<Message> for ControlledSink {
    type Error = tungstenite::Error;

    fn poll_ready(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
        let writes = *self.writes.lock().unwrap();
        match writes {
            Writes::Pass => self.inner.as_mut().poll_ready(cx),
            Writes::Block => std::task::Poll::Pending,
            Writes::Fail => std::task::Poll::Ready(Err(tungstenite::Error::ConnectionClosed)),
        }
    }

    fn start_send(mut self: Pin<&mut Self>, item: Message) -> std::result::Result<(), Self::Error> {
        self.inner.as_mut().start_send(item)
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
        self.inner.as_mut().poll_flush(cx)
    }

    fn poll_close(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
        self.inner.as_mut().poll_close(cx)
    }
}

#[derive(Clone)]
struct FakeTransport(Arc<FakeState>);

impl Transport for FakeTransport {
    fn connect_token(&self) -> BoxFuture<Result<String>> {
        let n = self.0.connect_tokens.fetch_add(1, Ordering::SeqCst) + 1;
        Box::pin(async move { Ok(format!("connect-{n}")) })
    }

    fn subscribe_token(&self, channel: String) -> BoxFuture<Result<String>> {
        self.0.subscribe_channels.lock().unwrap().push(channel);
        let n = self.0.subscribe_tokens.fetch_add(1, Ordering::SeqCst) + 1;
        let error = self.0.subscribe_error.lock().unwrap().take();
        Box::pin(async move {
            match error {
                Some(error) => Err(error),
                None => Ok(format!("sub-{n}")),
            }
        })
    }

    fn list_subaccounts(&self) -> BoxFuture<Result<bytes::Bytes>> {
        // The order stream never resumes a subscription by the list.
        Box::pin(async { Err(Error::realtime("list sub-accounts: not served here")) })
    }

    fn open(&self) -> BoxFuture<Result<(WsSink, WsStream)>> {
        let servers = self.0.servers.clone();
        let writes = self.0.writes.clone();
        *writes.lock().unwrap() = Writes::Pass;
        let refusal = self.0.refusals.lock().unwrap().pop_front();
        let open = async move {
            let (client_io, mut server_io) = tokio::io::duplex(1 << 20);
            tokio::spawn(async move {
                if let Some(answer) = refusal {
                    // Read the upgrade request, then refuse it.
                    let mut request = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = server_io.read(&mut buf).await.expect("upgrade request");
                        assert!(n > 0, "the client hung up before its request ended");
                        request.extend_from_slice(&buf[..n]);
                    }
                    server_io.write_all(answer.as_bytes()).await.unwrap();
                    return;
                }
                let ws = tokio_tungstenite::accept_async(server_io)
                    .await
                    .expect("server handshake");
                let _ = servers.send(FakeServer { ws });
            });
            // The live transport's mapping of a failed upgrade.
            let (ws, _) = tokio_tungstenite::client_async("ws://fake/v1/ws/private", client_io)
                .await
                .map_err(|e| {
                    crate::realtime::upgrade_error(format!("private WebSocket connect: {e}"), &e)
                })?;
            let (sink, stream) = ws.split();
            let sink = ControlledSink {
                inner: Box::pin(sink),
                writes,
            };
            Ok((Box::pin(sink) as WsSink, Box::pin(stream) as WsStream))
        };
        #[cfg(feature = "test-util")]
        if let Some(now) = *self.0.wall_now.lock().unwrap() {
            return Box::pin(crate::services::retry_clock::wall::scope(now, open));
        }
        Box::pin(open)
    }
}

struct FakeServer {
    ws: WebSocketStream<DuplexStream>,
}

impl FakeServer {
    /// The next client operation.
    async fn recv(&mut self) -> client_message::Op {
        loop {
            let frame = tokio::time::timeout(WAIT, self.ws.next())
                .await
                .expect("client frame in time")
                .expect("socket open")
                .expect("readable frame");
            match frame {
                Message::Binary(bytes) => {
                    return ClientMessage::decode_from_slice(&bytes)
                        .unwrap()
                        .op
                        .expect("an operation");
                }
                Message::Close(frame) => panic!("client closed the socket: {frame:?}"),
                _ => {}
            }
        }
    }

    /// The close code the client sends next, skipping other frames.
    async fn closed(&mut self) -> u16 {
        loop {
            match tokio::time::timeout(WAIT, self.ws.next())
                .await
                .expect("close in time")
            {
                Some(Ok(Message::Close(frame))) => {
                    return frame.map_or(1005, |frame| u16::from(frame.code));
                }
                Some(Ok(_)) => {}
                other => panic!("socket ended without a close frame: {other:?}"),
            }
        }
    }

    async fn auth(&mut self) -> String {
        match self.recv().await {
            client_message::Op::Auth(auth) => auth.token,
            other => panic!("expected auth, got {other:?}"),
        }
    }

    async fn subscribe(&mut self) -> Subscribe {
        match self.recv().await {
            client_message::Op::Subscribe(subscribe) => *subscribe,
            other => panic!("expected subscribe, got {other:?}"),
        }
    }

    async fn send(&mut self, sub: &str, seq: u64, frame: impl Into<Frame>) {
        let msg = ServerMessage {
            sub: sub.into(),
            seq,
            frame: Some(frame.into()),
            ..Default::default()
        };
        self.send_raw(msg.encode_to_vec()).await;
    }

    async fn send_raw(&mut self, bytes: Vec<u8>) {
        self.ws.send(Message::Binary(bytes.into())).await.unwrap();
    }

    /// Sends a heartbeat, as a server does until it sees the socket closed.
    /// Returns false once the client has dropped the socket.
    async fn heartbeat(&mut self) -> bool {
        let msg = ServerMessage {
            frame: Some(crate::proto::privatews::v1::Heartbeat::default().into()),
            ..Default::default()
        };
        self.ws
            .send(Message::Binary(msg.encode_to_vec().into()))
            .await
            .is_ok()
    }

    async fn close(&mut self, code: u16) {
        self.ws
            .close(Some(CloseFrame {
                code: CloseCode::from(code),
                reason: "".into(),
            }))
            .await
            .unwrap();
    }

    /// Confirms a subscribe request as `sub`.
    async fn confirm(&mut self, request: &Subscribe, sub: &str) {
        self.send(
            sub,
            0,
            Subscribed {
                id: request.id.clone(),
                account: request.account,
                expires_ts_sec: 1_761_123_456,
                ..Default::default()
            },
        )
        .await;
    }

    /// Sends a one-page snapshot as seq `first..first+3` and returns the next seq.
    async fn snapshot(&mut self, sub: &str, first: u64, cursor: &str, ids: &[u64]) -> u64 {
        self.send(sub, first, SnapshotBegin::default()).await;
        self.send(
            sub,
            first + 1,
            SnapshotPage {
                orders: ids.iter().map(|id| proto_order(*id, 1)).collect(),
                ..Default::default()
            },
        )
        .await;
        self.send(
            sub,
            first + 2,
            SnapshotEnd {
                cursor: cursor.into(),
                count: ids.len() as u32,
                ..Default::default()
            },
        )
        .await;
        first + 3
    }
}

struct Harness {
    streams: PrivateOrderStreams,
    transport: FakeTransport,
    servers: mpsc::UnboundedReceiver<FakeServer>,
}

impl Harness {
    fn new() -> Self {
        Self::with_queue(64)
    }

    fn with_queue(max_queue: usize) -> Self {
        let (servers_tx, servers) = mpsc::unbounded_channel();
        let transport = FakeTransport(Arc::new(FakeState {
            servers: servers_tx,
            connect_tokens: AtomicUsize::new(0),
            subscribe_tokens: AtomicUsize::new(0),
            subscribe_channels: Mutex::new(Vec::new()),
            subscribe_error: Mutex::new(None),
            writes: Arc::new(Mutex::new(Writes::Pass)),
            refusals: Mutex::new(VecDeque::new()),
            #[cfg(feature = "test-util")]
            wall_now: Mutex::new(None),
        }));
        Self {
            streams: PrivateOrderStreams::new(max_queue),
            transport,
            servers,
        }
    }

    fn connect(&self, account: u64) -> PrivateOrdersSubscription {
        let transport = self.transport.clone();
        self.streams
            .connect(account, move || Arc::new(transport) as Arc<dyn Transport>)
    }

    async fn server(&mut self) -> FakeServer {
        tokio::time::timeout(WAIT, self.servers.recv())
            .await
            .expect("a socket in time")
            .expect("transport alive")
    }

    /// Accepts the next socket, checks auth, and confirms its subscribe request as `sub`.
    async fn accept(&mut self, sub: &str) -> (FakeServer, Subscribe) {
        let mut server = self.server().await;
        assert!(server.auth().await.starts_with("connect-"));
        let request = server.subscribe().await;
        server.confirm(&request, sub).await;
        (server, request)
    }

    fn connect_tokens(&self) -> usize {
        self.transport.0.connect_tokens.load(Ordering::SeqCst)
    }

    /// Refuses the next upgrade as a server at capacity does: HTTP 503 with
    /// `Retry-After: retry_after`.
    fn refuse_next_upgrade(&self, retry_after: &str) {
        self.transport.0.refusals.lock().unwrap().push_back(format!(
            "HTTP/1.1 503 Service Unavailable\r\nRetry-After: {retry_after}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        ));
    }

    /// Refuses the next upgrade with HTTP 503 and no `Retry-After`.
    fn refuse_next_upgrade_without_retry_after(&self) {
        self.transport.0.refusals.lock().unwrap().push_back(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .into(),
        );
    }

    fn subscribe_channels(&self) -> Vec<String> {
        self.transport.0.subscribe_channels.lock().unwrap().clone()
    }
}

fn proto_order(id: u64, version: u32) -> ProtoOrder {
    ProtoOrder {
        order_id: id,
        symbol_id: 1,
        status: OrderStatus::Working.into(),
        price_ticks: 2_420_000_000_000,
        version,
        ..Default::default()
    }
}

fn order(id: u64, version: u32) -> Order {
    order_from_proto(&proto_order(id, version)).unwrap()
}

async fn next(consumer: &mut PrivateOrdersSubscription) -> PrivateOrdersEvent {
    tokio::time::timeout(WAIT, consumer.recv())
        .await
        .expect("an event in time")
        .expect("stream open")
}

async fn expect_connected(consumer: &mut PrivateOrdersSubscription) {
    match next(consumer).await {
        PrivateOrdersEvent::Connected => {}
        other => panic!("expected Connected, got {other:?}"),
    }
}

async fn expect_disconnected(consumer: &mut PrivateOrdersSubscription) {
    match next(consumer).await {
        PrivateOrdersEvent::Disconnected => {}
        other => panic!("expected Disconnected, got {other:?}"),
    }
}

async fn expect_snapshot(consumer: &mut PrivateOrdersSubscription) -> Vec<Order> {
    match next(consumer).await {
        PrivateOrdersEvent::Snapshot(orders) => orders,
        other => panic!("expected Snapshot, got {other:?}"),
    }
}

async fn expect_unit(consumer: &mut PrivateOrdersSubscription) -> OrdersUnit {
    match next(consumer).await {
        PrivateOrdersEvent::Unit(unit) => unit,
        other => panic!("expected Unit, got {other:?}"),
    }
}

async fn expect_ready(consumer: &mut PrivateOrdersSubscription) {
    match next(consumer).await {
        PrivateOrdersEvent::Ready => {}
        other => panic!("expected Ready, got {other:?}"),
    }
}

async fn expect_stale(consumer: &mut PrivateOrdersSubscription) -> OrdersStale {
    match next(consumer).await {
        PrivateOrdersEvent::Stale(stale) => stale,
        other => panic!("expected Stale, got {other:?}"),
    }
}

async fn expect_error(consumer: &mut PrivateOrdersSubscription) -> Error {
    match next(consumer).await {
        PrivateOrdersEvent::Error(error) => error,
        other => panic!("expected Error, got {other:?}"),
    }
}

async fn expect_end(consumer: &mut PrivateOrdersSubscription) {
    let end = tokio::time::timeout(WAIT, consumer.recv())
        .await
        .expect("the stream ends in time");
    assert!(end.is_none(), "expected the end of the stream, got {end:?}");
}

/// No event arrives while the stream sits idle for `idle`.
async fn expect_quiet(consumer: &mut PrivateOrdersSubscription, idle: Duration) {
    if let Ok(event) = tokio::time::timeout(idle, consumer.recv()).await {
        panic!("expected no event, got {event:?}");
    }
}

fn unit(prev: &str, next_cursor: &str, ids: &[u64]) -> Unit {
    Unit {
        prev_cursor: prev.into(),
        next_cursor: next_cursor.into(),
        orders: ids.iter().map(|id| proto_order(*id, 2)).collect(),
        ..Default::default()
    }
}

#[tokio::test(start_paused = true)]
async fn authenticates_first_then_subscribes_with_the_base_channel_token() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let mut server = harness.server().await;

    assert_eq!(server.auth().await, "connect-1");
    let request = server.subscribe().await;
    assert_eq!(request.channel.as_known(), Some(Channel::ORDERS));
    assert_eq!(request.account, ACCOUNT);
    assert_eq!(request.token, "sub-1");
    assert_eq!(request.cursor, "");
    // The subscribe token is for the base channel, naming the account as REST
    // does (`acc_`): no retired `:proto` suffix.
    assert_eq!(
        harness.subscribe_channels(),
        vec![format!("private:spot:orders:acc_{}", format_id(ACCOUNT))]
    );

    server.confirm(&request, "s1").await;
    expect_connected(&mut consumer).await;
}

#[tokio::test(start_paused = true)]
async fn installs_a_paged_snapshot_only_at_snapshot_end() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;

    server
        .send(
            "s1",
            1,
            SnapshotBegin {
                epoch: 3,
                ..Default::default()
            },
        )
        .await;
    for (seq, id) in [(2, 1), (3, 2)] {
        server
            .send(
                "s1",
                seq,
                SnapshotPage {
                    orders: vec![proto_order(id, 1)],
                    ..Default::default()
                },
            )
            .await;
    }
    // Nothing is delivered while the snapshot is staged.
    expect_quiet(&mut consumer, Duration::from_millis(500)).await;
    server
        .send(
            "s1",
            4,
            SnapshotEnd {
                cursor: "c1".into(),
                count: 2,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        expect_snapshot(&mut consumer).await,
        vec![order(1, 1), order(2, 1)]
    );
}

#[tokio::test(start_paused = true)]
async fn delivers_units_with_orders_removals_and_events() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s1", 1, "c1", &[1, 2]).await;
    expect_snapshot(&mut consumer).await;

    let mut change = unit("c1", "c2", &[1]);
    change.removed_order_ids = vec![2];
    change.events = vec![UnitEvent {
        kind: Some(
            crate::proto::privatews::v1::OrderEvent {
                order_id: 1,
                version: 2,
                kind: order_event::Kind::CANCELED.into(),
                cancel_reason: crate::proto::orders::v1::CancelReason::CANCEL_REASON_USER_REQUEST
                    .into(),
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    }];
    server.send("s1", seq, change).await;

    let delivered = expect_unit(&mut consumer).await;
    assert_eq!(delivered.orders, vec![order(1, 2)]);
    assert_eq!(delivered.removed_order_ids, vec![format_uint64(2)]);
    assert_eq!(
        delivered.events,
        vec![OrderUnitEvent::Order(OrderStreamEvent {
            order_id: format_uint64(1),
            version: 2,
            kind: "canceled".into(),
            reject_reason: None,
            cancel_reason: Some("user_request".into()),
            replacement_order_id: None,
            fill: None,
            side: String::new(),
            cumulative_qty: None,
        })]
    );

    // A consumer that joins now catches up on the applied view: order 1 at
    // version 2, order 2 removed.
    let mut late = harness.connect(ACCOUNT);
    expect_connected(&mut late).await;
    assert_eq!(expect_snapshot(&mut late).await, vec![order(1, 2)]);
}

/// The self-trade prevention total of each order, by order ID.
fn stp_totals(orders: &[Order]) -> Vec<(String, Option<i64>)> {
    let mut totals: Vec<_> = orders
        .iter()
        .map(|o| {
            let total = o.stp_reduced_quantity.as_ref().map(|q| q.as_scaled());
            (o.order_id.clone(), total)
        })
        .collect();
    totals.sort();
    totals
}

#[tokio::test(start_paused = true)]
async fn the_stream_and_its_cached_view_keep_the_stp_reduced_quantity() {
    let reduced = |id, version, total| ProtoOrder {
        stp_reduced_quantity: total,
        ..proto_order(id, version)
    };
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;

    // A snapshot of an order reduced by 4 and one recorded before the total.
    server.send("s1", 1, SnapshotBegin::default()).await;
    server
        .send(
            "s1",
            2,
            SnapshotPage {
                orders: vec![reduced(1, 1, Some(4)), reduced(2, 1, None)],
                ..Default::default()
            },
        )
        .await;
    server
        .send(
            "s1",
            3,
            SnapshotEnd {
                cursor: "c1".into(),
                count: 2,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(
        stp_totals(&expect_snapshot(&mut consumer).await),
        vec![(format_uint64(1), Some(4)), (format_uint64(2), None)]
    );

    // A unit: order 1 reduced again, to 5 in total, and a new order with
    // nothing removed.
    let mut change = unit("c1", "c2", &[]);
    change.orders = vec![reduced(1, 2, Some(5)), reduced(3, 1, Some(0))];
    server.send("s1", 4, change).await;
    assert_eq!(
        stp_totals(&expect_unit(&mut consumer).await.orders),
        vec![(format_uint64(1), Some(5)), (format_uint64(3), Some(0))]
    );

    // A consumer that joins now catches up on the cached view: absence stays
    // unknown, never 0.
    let mut late = harness.connect(ACCOUNT);
    expect_connected(&mut late).await;
    assert_eq!(
        stp_totals(&expect_snapshot(&mut late).await),
        vec![
            (format_uint64(1), Some(5)),
            (format_uint64(2), None),
            (format_uint64(3), Some(0)),
        ]
    );
}

fn format_uint64(id: u64) -> String {
    crate::public_id::test_id(crate::public_id::IdKind::Order, id)
}

#[tokio::test(start_paused = true)]
async fn a_sequence_gap_resubscribes_from_the_last_applied_cursor() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut consumer).await;

    // seq 5 skips seq 4.
    server.send("s1", seq + 1, unit("c1", "c9", &[1])).await;
    match server.recv().await {
        client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "s1"),
        other => panic!("expected unsubscribe, got {other:?}"),
    }
    let request = server.subscribe().await;
    assert_eq!(request.cursor, "c1");
    expect_disconnected(&mut consumer).await;

    // Frames for the dropped subscription are ignored.
    server.send("s1", seq + 2, unit("c9", "c10", &[1])).await;
    server.confirm(&request, "s2").await;
    expect_connected(&mut consumer).await;
    server.send("s2", 1, unit("c1", "c2", &[1])).await;
    assert_eq!(expect_unit(&mut consumer).await.orders, vec![order(1, 2)]);
}

/// A unit that breaks the contract (an order with a negative quantity) is
/// its own account's error alone: another account on the same socket sees
/// nothing of it. The affected account gets nothing of the unit and
/// subscribes again from its last applied cursor.
#[tokio::test(start_paused = true)]
async fn a_unit_that_breaks_the_contract_is_reported_only_to_its_account() {
    const OTHER: u64 = 43;
    let mut harness = Harness::new();
    let mut first = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut first).await;
    let seq = server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut first).await;

    let mut second = harness.connect(OTHER);
    let request = server.subscribe().await;
    assert_eq!(request.account, OTHER);
    server.confirm(&request, "s2").await;
    expect_connected(&mut second).await;
    let other_seq = server.snapshot("s2", 1, "d1", &[2]).await;
    expect_snapshot(&mut second).await;

    let mut corrupt = unit("c1", "c2", &[1]);
    corrupt.orders[0].orig_qty_scaled = -1;
    server.send("s1", seq, corrupt).await;
    match expect_error(&mut first).await {
        Error::ResponseContract { context, message } => assert_eq!(
            (context.as_str(), message.as_str()),
            ("Order.orig_qty_scaled", "negative quantity -1")
        ),
        other => panic!("expected a response contract error, got {other:?}"),
    }
    match server.recv().await {
        client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "s1"),
        other => panic!("expected unsubscribe, got {other:?}"),
    }
    let resubscribe = server.subscribe().await;
    assert_eq!(
        (resubscribe.account, resubscribe.cursor.as_str()),
        (ACCOUNT, "c1")
    );
    expect_disconnected(&mut first).await;
    expect_quiet(&mut second, Duration::from_millis(100)).await;

    // The other account keeps its stream; the affected one resumes.
    server.send("s2", other_seq, unit("d1", "d2", &[2])).await;
    assert_eq!(expect_unit(&mut second).await.orders, vec![order(2, 2)]);
    server.confirm(&resubscribe, "s3").await;
    expect_connected(&mut first).await;
    server.send("s3", 1, unit("c1", "c2", &[1])).await;
    assert_eq!(expect_unit(&mut first).await.orders, vec![order(1, 2)]);
    expect_quiet(&mut second, Duration::from_millis(100)).await;
}

#[tokio::test(start_paused = true)]
async fn an_unknown_frame_kind_is_skipped_but_counted() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut consumer).await;

    // A frame kind from a newer contract: field 999, which this client does not know.
    let mut bytes = ServerMessage {
        sub: "s1".into(),
        seq,
        ..Default::default()
    }
    .encode_to_vec();
    bytes.extend_from_slice(&[0xBA, 0x3E, 0x00]);
    server.send_raw(bytes).await;
    server.send("s1", seq + 1, unit("c1", "c2", &[1])).await;

    assert_eq!(expect_unit(&mut consumer).await.orders, vec![order(1, 2)]);
    // No resubscribe: the next client frame is the unsubscribe when the consumer leaves.
    drop(consumer);
    match server.recv().await {
        client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "s1"),
        other => panic!("expected the closing unsubscribe, got {other:?}"),
    }
    assert_eq!(server.closed().await, 1000);
}

/// The SWAPS channel's frames leave the orders stream alone: a unit of a
/// subscription this client did not open is skipped without touching the
/// orders subscription's sequence, and swaps in a unit of the orders
/// subscription are ignored while its orders are delivered.
#[tokio::test(start_paused = true)]
async fn swaps_frames_leave_the_orders_stream_alone() {
    use crate::proto::swap::v1::Swap;
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut consumer).await;

    // Another subscription's swaps, with its own sequence.
    let swaps = Unit {
        prev_cursor: "w0".into(),
        next_cursor: "w1".into(),
        swaps: vec![Swap::default(), Swap::default()],
        removed_swap_ids: vec![7],
        ..Default::default()
    };
    server.send("s-swaps", 1, swaps).await;
    // The orders subscription's next unit, carrying swaps too.
    let mut mixed = unit("c1", "c2", &[1]);
    mixed.swaps = vec![Swap::default()];
    mixed.removed_swap_ids = vec![8];
    server.send("s1", seq, mixed).await;

    assert_eq!(expect_unit(&mut consumer).await.orders, vec![order(1, 2)]);
    // No resubscribe: the next client frame is the unsubscribe when the consumer leaves.
    drop(consumer);
    match server.recv().await {
        client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "s1"),
        other => panic!("expected the closing unsubscribe, got {other:?}"),
    }
    assert_eq!(server.closed().await, 1000);
}

#[tokio::test(start_paused = true)]
async fn resync_required_replaces_the_state_with_the_next_snapshot() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s1", 1, "c1", &[1, 2]).await;
    assert_eq!(expect_snapshot(&mut consumer).await.len(), 2);

    server
        .send(
            "s1",
            seq,
            ResyncRequired {
                reason: resync_required::Reason::CURSOR_EXPIRED.into(),
                ..Default::default()
            },
        )
        .await;
    server.snapshot("s1", seq + 1, "c5", &[3]).await;
    assert_eq!(expect_snapshot(&mut consumer).await, vec![order(3, 1)]);

    // The installed state is the new snapshot, and the cursor is its cursor.
    let mut late = harness.connect(ACCOUNT);
    expect_connected(&mut late).await;
    assert_eq!(expect_snapshot(&mut late).await, vec![order(3, 1)]);
    server.close(4408).await;
    expect_disconnected(&mut consumer).await;
    let mut server = harness.server().await;
    server.auth().await;
    assert_eq!(server.subscribe().await.cursor, "c5");
}

#[tokio::test(start_paused = true)]
async fn a_snapshot_that_disagrees_with_its_count_is_taken_again_fresh() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    server.send("s1", 1, SnapshotBegin::default()).await;
    server
        .send(
            "s1",
            2,
            SnapshotEnd {
                cursor: "c1".into(),
                count: 1,
                ..Default::default()
            },
        )
        .await;
    match server.recv().await {
        client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "s1"),
        other => panic!("expected unsubscribe, got {other:?}"),
    }
    assert_eq!(server.subscribe().await.cursor, "");
    expect_disconnected(&mut consumer).await;
}

#[tokio::test(start_paused = true)]
async fn unavailable_and_available_toggle_the_stale_flag() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut consumer).await;

    server.send("s1", seq, Unavailable::default()).await;
    assert!(expect_stale(&mut consumer).await.stale);
    // Ready may arrive while the view is stale: it describes the position delivered.
    server.send("s1", seq + 1, Ready::default()).await;
    expect_ready(&mut consumer).await;
    server.send("s1", seq + 2, Available::default()).await;
    assert_eq!(expect_stale(&mut consumer).await, OrdersStale::default());
}

#[tokio::test(start_paused = true)]
async fn order_unavailable_names_its_orders_and_a_later_report_replaces_it() {
    use crate::public_id::{IdKind, test_id as pid};

    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s1", 1, "c1", &[1, 2, 3]).await;
    expect_snapshot(&mut consumer).await;

    server
        .send(
            "s1",
            seq,
            Unavailable {
                reason: UnavailableReason::ORDER_UNAVAILABLE.into(),
                order_ids: vec![1, 3],
                ..Default::default()
            },
        )
        .await;
    let only_some = OrdersStale {
        stale: true,
        reason: "order_unavailable".into(),
        order_ids: vec![pid(IdKind::Order, 1), pid(IdKind::Order, 3)],
    };
    assert_eq!(expect_stale(&mut consumer).await, only_some);
    // The rest of the view stays current: units keep arriving.
    server.send("s1", seq + 1, unit("c1", "c2", &[2])).await;
    assert_eq!(expect_unit(&mut consumer).await.orders, vec![order(2, 2)]);

    // A consumer that joins later gets the current report.
    let mut late = harness.connect(ACCOUNT);
    expect_connected(&mut late).await;
    expect_snapshot(&mut late).await;
    assert_eq!(expect_stale(&mut late).await, only_some);

    // A later report replaces the reason and the IDs.
    server
        .send(
            "s1",
            seq + 2,
            Unavailable {
                reason: UnavailableReason::VIEW_BEHIND.into(),
                ..Default::default()
            },
        )
        .await;
    let whole_view = OrdersStale {
        stale: true,
        reason: "view_behind".into(),
        order_ids: Vec::new(),
    };
    assert_eq!(expect_stale(&mut consumer).await, whole_view);
    assert_eq!(expect_stale(&mut late).await, whole_view);

    server.send("s1", seq + 3, Available::default()).await;
    assert_eq!(expect_stale(&mut consumer).await, OrdersStale::default());
    assert_eq!(expect_stale(&mut late).await, OrdersStale::default());

    // Once caught up, a new consumer is not told the view is stale.
    let mut after = harness.connect(ACCOUNT);
    expect_connected(&mut after).await;
    expect_snapshot(&mut after).await;
    expect_quiet(&mut after, Duration::from_millis(100)).await;
}

#[tokio::test(start_paused = true)]
async fn subscribe_expiring_refreshes_with_a_fresh_subscribe_token() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;

    server.send("s1", 0, SubscribeExpiring::default()).await;
    let refresh = match server.recv().await {
        client_message::Op::SubscribeRefresh(refresh) => refresh,
        other => panic!("expected subscribeRefresh, got {other:?}"),
    };
    assert_eq!(refresh.sub, "s1");
    assert_eq!(refresh.token, "sub-2");
    let channel = format!("private:spot:orders:acc_{}", format_id(ACCOUNT));
    assert_eq!(harness.subscribe_channels(), vec![channel.clone(), channel]);
    server
        .send(
            "s1",
            0,
            SubscribeRefreshed {
                id: refresh.id.clone(),
                ..Default::default()
            },
        )
        .await;
    // The subscription goes on undisturbed.
    server.snapshot("s1", 1, "c1", &[1]).await;
    assert_eq!(expect_snapshot(&mut consumer).await, vec![order(1, 1)]);
}

#[tokio::test(start_paused = true)]
async fn token_expiring_reauthenticates_with_a_fresh_connect_token() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;

    server
        .send(
            "",
            0,
            TokenExpiring {
                expires_ts_sec: 1_761_123_456,
                ..Default::default()
            },
        )
        .await;
    assert_eq!(server.auth().await, "connect-2");
    assert_eq!(harness.connect_tokens(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_heartbeat_timeout_reconnects_and_resumes_from_the_cursor() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut consumer).await;

    // Heartbeats keep the connection: 2.5 s apart is under the 3 s timeout.
    let heartbeat = crate::proto::privatews::v1::Heartbeat::default();
    for _ in 0..3 {
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        server.send("", 0, heartbeat.clone()).await;
    }
    expect_quiet(&mut consumer, Duration::from_millis(2_900)).await;
    assert_eq!(harness.connect_tokens(), 1);

    // Then silence: the client drops the socket at 3 s and reconnects.
    let started = Instant::now();
    expect_disconnected(&mut consumer).await;
    assert_eq!(server.closed().await, HEARTBEAT_CLOSE_CODE);
    let mut server = harness.server().await;
    assert_eq!(server.auth().await, "connect-2");
    let request = server.subscribe().await;
    assert_eq!(request.cursor, "c1");
    // 0.5 to 1 s of backoff after the drop.
    let waited = started.elapsed();
    assert!(waited >= Duration::from_millis(500), "{waited:?}");
    assert!(waited <= Duration::from_millis(1_100), "{waited:?}");
    server.confirm(&request, "s2").await;
    expect_connected(&mut consumer).await;
}

#[tokio::test(start_paused = true)]
async fn close_4408_reconnects_and_resubscribes_with_the_cursor() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut consumer).await;
    server.send("s1", seq, unit("c1", "c2", &[1])).await;
    expect_unit(&mut consumer).await;

    server.close(4408).await;
    expect_disconnected(&mut consumer).await;
    let (_server, request) = harness.accept("s2").await;
    assert_eq!(request.cursor, "c2");
    expect_connected(&mut consumer).await;
    assert_eq!(harness.connect_tokens(), 2);
}

#[tokio::test(start_paused = true)]
async fn close_4403_is_terminal() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;

    server.close(4403).await;
    let error = expect_error(&mut consumer).await;
    assert!(matches!(error, Error::Realtime { .. }), "{error:?}");
    assert!(error.to_string().contains("4403"), "{error}");
    expect_disconnected(&mut consumer).await;
    expect_end(&mut consumer).await;
    assert!(matches!(
        consumer.recv_result().await,
        Err(Error::Realtime { .. })
    ));

    // No reconnect follows.
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert!(harness.servers.try_recv().is_err());
    assert_eq!(harness.connect_tokens(), 1);
}

/// A token request answered with a redirect, which the SDK never follows,
/// gets the same redirect again: it ends the stream like a refused token.
#[tokio::test(start_paused = true)]
async fn a_redirected_subscribe_token_is_surfaced_and_ends_the_stream() {
    let mut harness = Harness::new();
    *harness.transport.0.subscribe_error.lock().unwrap() = Some(Error::RedirectRefused {
        context: "realtime subscription token".into(),
        status: 307,
        answer: None,
    });
    let mut consumer = harness.connect(ACCOUNT);
    let mut server = harness.server().await;
    server.auth().await;

    assert!(matches!(
        expect_error(&mut consumer).await,
        Error::RedirectRefused { status: 307, .. }
    ));
    expect_disconnected(&mut consumer).await;
    expect_end(&mut consumer).await;
    assert_eq!(
        harness.transport.0.subscribe_tokens.load(Ordering::SeqCst),
        1
    );
}

#[tokio::test(start_paused = true)]
async fn a_forbidden_subscribe_is_surfaced_and_ends_the_stream() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let mut server = harness.server().await;
    server.auth().await;
    let request = server.subscribe().await;
    server
        .send(
            "",
            0,
            RequestError {
                id: request.id.clone(),
                code: request_error::Code::FORBIDDEN.into(),
                message: "not your account".into(),
                ..Default::default()
            },
        )
        .await;

    match expect_error(&mut consumer).await {
        Error::Api { code, message, .. } => {
            assert_eq!(code, "FORBIDDEN");
            assert_eq!(message, "not your account");
        }
        other => panic!("expected a FORBIDDEN api error, got {other:?}"),
    }
    expect_disconnected(&mut consumer).await;
    expect_end(&mut consumer).await;
    // The idle connection closes normally.
    assert_eq!(server.closed().await, 1000);
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_cursor_is_retried_fresh() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut consumer).await;

    server.close(1001).await;
    expect_disconnected(&mut consumer).await;
    let mut server = harness.server().await;
    server.auth().await;
    let request = server.subscribe().await;
    assert_eq!(request.cursor, "c1");
    server
        .send(
            "",
            0,
            RequestError {
                id: request.id.clone(),
                code: request_error::Code::CURSOR_INVALID.into(),
                ..Default::default()
            },
        )
        .await;
    let retry = server.subscribe().await;
    assert_eq!(retry.cursor, "");
    server.confirm(&retry, "s2").await;
    expect_connected(&mut consumer).await;
}

#[tokio::test(start_paused = true)]
async fn consumers_of_one_account_share_one_server_subscription() {
    let mut harness = Harness::new();
    let mut first = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut first).await;
    let seq = server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut first).await;
    server.send("s1", seq, Unavailable::default()).await;
    assert!(expect_stale(&mut first).await.stale);

    // The second consumer catches up without a second server subscription.
    let mut second = harness.connect(ACCOUNT);
    expect_connected(&mut second).await;
    assert_eq!(expect_snapshot(&mut second).await, vec![order(1, 1)]);
    assert!(expect_stale(&mut second).await.stale);
    assert_eq!(harness.subscribe_channels().len(), 1);

    server.send("s1", seq + 1, unit("c1", "c2", &[1])).await;
    assert_eq!(expect_unit(&mut first).await.orders, vec![order(1, 2)]);
    assert_eq!(expect_unit(&mut second).await.orders, vec![order(1, 2)]);

    // The server subscription ends with its last consumer, then the socket.
    drop(first);
    expect_quiet(&mut second, Duration::from_millis(100)).await;
    drop(second);
    match server.recv().await {
        client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "s1"),
        other => panic!("expected unsubscribe, got {other:?}"),
    }
    assert_eq!(server.closed().await, 1000);
}

#[tokio::test(start_paused = true)]
async fn a_transient_subscribe_token_failure_is_reported_and_retried() {
    let mut harness = Harness::new();
    *harness.transport.0.subscribe_error.lock().unwrap() =
        Some(Error::realtime("token service unavailable"));
    let mut consumer = harness.connect(ACCOUNT);
    let mut server = harness.server().await;
    server.auth().await;
    assert!(matches!(
        expect_error(&mut consumer).await,
        Error::Realtime { .. }
    ));
    let request = server.subscribe().await;
    assert_eq!(request.token, "sub-2");
    server.confirm(&request, "s1").await;
    expect_connected(&mut consumer).await;
}

#[tokio::test(start_paused = true)]
async fn a_consumer_that_falls_behind_leaves_with_a_queue_overflow() {
    let mut harness = Harness::with_queue(1);
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    // Connected fills the queue of one; the snapshot overflows it.
    server.snapshot("s1", 1, "c1", &[1]).await;
    match server.recv().await {
        client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "s1"),
        other => panic!("expected unsubscribe, got {other:?}"),
    }
    expect_connected(&mut consumer).await;
    assert!(matches!(
        consumer.recv_result().await,
        Err(Error::QueueOverflow { .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn ready_follows_the_snapshot_once_per_server_subscription() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut consumer).await;
    server.send("s1", seq, Ready::default()).await;
    expect_ready(&mut consumer).await;

    // A repeated ready on the same server subscription is not delivered again.
    server.send("s1", seq + 1, Ready::default()).await;
    server.send("s1", seq + 2, unit("c1", "c2", &[1])).await;
    assert_eq!(expect_unit(&mut consumer).await.orders, vec![order(1, 2)]);
}

#[tokio::test(start_paused = true)]
async fn ready_is_delivered_again_after_a_reconnect() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut consumer).await;
    server.send("s1", seq, Ready::default()).await;
    expect_ready(&mut consumer).await;

    server.close(1001).await;
    expect_disconnected(&mut consumer).await;
    let (mut server, request) = harness.accept("s2").await;
    assert_eq!(request.cursor, "c1");
    expect_connected(&mut consumer).await;
    // A resumed subscription sends units from the cursor, then ready.
    server.send("s2", 1, unit("c1", "c2", &[1])).await;
    expect_unit(&mut consumer).await;
    server.send("s2", 2, Ready::default()).await;
    expect_ready(&mut consumer).await;

    // A consumer joining a stream that is not ready yet after a resubscribe
    // waits for the new subscription's ready.
    server.send("s2", 4, unit("c2", "c3", &[1])).await;
    expect_disconnected(&mut consumer).await;
    match server.recv().await {
        client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "s2"),
        other => panic!("expected unsubscribe, got {other:?}"),
    }
    let retry = server.subscribe().await;
    assert_eq!(retry.cursor, "c2");
    let mut late = harness.connect(ACCOUNT);
    expect_quiet(&mut late, Duration::from_millis(1)).await;
    server.confirm(&retry, "s3").await;
    expect_connected(&mut consumer).await;
    expect_connected(&mut late).await;
    expect_view_only_catch_up(&mut late).await;
    server.send("s3", 1, Ready::default()).await;
    expect_ready(&mut consumer).await;
    expect_ready(&mut late).await;
}

/// A consumer that joined while the subscription was between server
/// subscriptions catches up on the view after its Connected: no Ready until
/// the new subscription's.
async fn expect_view_only_catch_up(consumer: &mut PrivateOrdersSubscription) {
    assert_eq!(expect_snapshot(consumer).await, vec![order(1, 2)]);
    expect_quiet(consumer, Duration::from_millis(1)).await;
}

#[tokio::test(start_paused = true)]
async fn a_late_joiner_of_a_ready_stream_gets_snapshot_then_ready() {
    let mut harness = Harness::new();
    let mut first = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut first).await;
    let seq = server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut first).await;
    server.send("s1", seq, Ready::default()).await;
    expect_ready(&mut first).await;

    let mut late = harness.connect(ACCOUNT);
    expect_connected(&mut late).await;
    assert_eq!(expect_snapshot(&mut late).await, vec![order(1, 1)]);
    expect_ready(&mut late).await;
    expect_quiet(&mut first, Duration::from_millis(100)).await;
}

/// Makes the client's writes on the current socket block or fail, prompts a
/// client write, and keeps the old socket's heartbeats coming. The stream must
/// still drop the socket and resume from its cursor on a new one, within the
/// write timeout plus the first reconnect backoff.
async fn a_broken_write_path_reconnects(writes: Writes) {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    server.snapshot("s1", 1, "c1", &[1]).await;
    expect_snapshot(&mut consumer).await;

    *harness.transport.0.writes.lock().unwrap() = writes;
    let started = Instant::now();
    // The client answers this with a write: a subscribeRefresh.
    server.send("s1", 0, SubscribeExpiring::default()).await;

    // The old socket keeps getting heartbeats until the client drops it.
    let mut old_socket_open = true;
    let mut replacement = None;
    let mut disconnected = false;
    while started.elapsed() < WRITE_TIMEOUT + Duration::from_secs(2) {
        tokio::select! {
            next = harness.servers.recv() => {
                replacement = next;
                break;
            }
            event = consumer.recv() => {
                match event.expect("stream open") {
                    PrivateOrdersEvent::Disconnected => {
                        disconnected = true;
                        // A heartbeat that lands once the client dropped the
                        // socket: the 1 s heartbeat when the reconnect backoff
                        // draws its 1 s maximum.
                        if old_socket_open {
                            old_socket_open = server.heartbeat().await;
                        }
                    }
                    PrivateOrdersEvent::Error(error) => panic!("unexpected error: {error}"),
                    other => panic!("unexpected event: {other:?}"),
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(1)) => {
                // The old socket stays alive from the server's side.
                if old_socket_open {
                    old_socket_open = server.heartbeat().await;
                }
            }
        }
    }
    let mut replacement = replacement.expect("a reconnect within the write timeout plus backoff");
    let waited = started.elapsed();
    let limit = match writes {
        Writes::Block => WRITE_TIMEOUT + Duration::from_millis(1_000),
        _ => Duration::from_millis(1_000),
    };
    assert!(
        waited <= limit,
        "reconnected after {waited:?}, limit {limit:?}"
    );
    assert!(disconnected, "consumers were not told about the drop");
    assert_eq!(replacement.auth().await, "connect-2");
    let request = replacement.subscribe().await;
    assert_eq!(request.cursor, "c1");
    replacement.confirm(&request, "s2").await;
    expect_connected(&mut consumer).await;
}

#[tokio::test(start_paused = true)]
async fn a_blocked_write_reconnects_despite_heartbeats() {
    a_broken_write_path_reconnects(Writes::Block).await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_write_reconnects_despite_heartbeats() {
    a_broken_write_path_reconnects(Writes::Fail).await;
}

#[tokio::test(start_paused = true)]
async fn a_frame_queued_on_a_closed_outgoing_channel_reconnects() {
    let harness = Harness::new();
    let (_commands_tx, commands_rx) = mpsc::unbounded_channel();
    let mut actor = Actor::new(Arc::new(harness.transport.clone()), commands_rx);
    let (tx, mut rx) = mpsc::channel(8);
    actor.on_command(Command::Add {
        account: ACCOUNT,
        consumer: Consumer {
            id: 1,
            tx,
            ended: Arc::default(),
            catch_up: false,
        },
    });
    // A connected subscription on a socket whose writer has already ended.
    let (out, out_rx) = mpsc::unbounded_channel();
    drop(out_rx);
    actor.connecting = false;
    actor.conn = Some(Connection {
        id: 7,
        out,
        reader: tokio::spawn(std::future::pending()),
        opened_at: Instant::now(),
    });
    let s = actor.subs.get_mut(&ACCOUNT).unwrap();
    s.sub = "s1".into();
    s.state = State::Connected;
    s.cursor = "c1".into();

    actor.send(client_message::Op::from(
        crate::proto::privatews::v1::Ping {
            id: "p1".into(),
            ..Default::default()
        },
    ));
    actor.finish_event();

    assert!(actor.conn.is_none(), "the unwritable socket is dropped");
    assert!(actor.reconnect_at.is_some(), "a reconnect is scheduled");
    assert!(matches!(
        rx.try_recv(),
        Ok(PrivateOrdersEvent::Disconnected)
    ));
    assert_eq!(
        actor.subs[&ACCOUNT].cursor, "c1",
        "the cursor is kept to resume"
    );
}

#[test]
fn private_ws_url_uses_the_api_host() {
    assert_eq!(
        private_ws_url("https://api.example.test", false).unwrap(),
        "wss://api.example.test/v1/ws/private"
    );
    assert_eq!(
        private_ws_url("https://api.example.test/", false).unwrap(),
        "wss://api.example.test/v1/ws/private"
    );
    assert_eq!(
        private_ws_url("http://127.0.0.1:8080", false).unwrap(),
        "ws://127.0.0.1:8080/v1/ws/private"
    );
    assert!(private_ws_url("http://api.example.test", false).is_err());
    assert_eq!(
        private_ws_url("http://api.example.test", true).unwrap(),
        "ws://api.example.test/v1/ws/private"
    );
}

#[test]
fn reconnect_backoff_doubles_from_half_a_second_to_ten_seconds() {
    let mut jitter = 7;
    for (attempt, (low, high)) in [
        (0, (500, 1_000)),
        (1, (1_000, 2_000)),
        (2, (2_000, 4_000)),
        (3, (4_000, 8_000)),
        (4, (5_000, 10_000)),
        (12, (5_000, 10_000)),
    ] {
        for _ in 0..50 {
            let delay = backoff(attempt, &mut jitter).as_millis() as u64;
            assert!((low..=high).contains(&delay), "attempt {attempt}: {delay}");
        }
    }
}

/// A jitter seed whose first backoff draw at `attempt` is `delay`.
fn seed_drawing(attempt: u32, delay: Duration) -> u64 {
    (1u64..)
        .find(|seed| backoff(attempt, &mut seed.clone()) == delay)
        .expect("a seed")
}

/// The lowest first reconnect backoff: the floor of 0.5 to 1 s.
const LOWEST_FIRST_BACKOFF: Duration = Duration::from_millis(500);

/// An actor with `ACCOUNT` subscribed and its first connect in flight, drawing
/// its jitter from `seed`. Nothing runs it: a test drives its handlers.
fn actor_with_seed(harness: &Harness, seed: u64) -> (Actor, mpsc::Receiver<PrivateOrdersEvent>) {
    let (_commands_tx, commands_rx) = mpsc::unbounded_channel();
    let mut actor = Actor::new(Arc::new(harness.transport.clone()), commands_rx);
    actor.jitter = seed;
    let (tx, rx) = mpsc::channel(8);
    actor.on_command(Command::Add {
        account: ACCOUNT,
        consumer: Consumer {
            id: 1,
            tx,
            ended: Arc::default(),
            catch_up: false,
        },
    });
    assert!(actor.connecting);
    (actor, rx)
}

/// [`actor_with_seed`], connected and subscribed on socket 7.
fn connected_actor_with_seed(
    harness: &Harness,
    seed: u64,
) -> (Actor, mpsc::Receiver<PrivateOrdersEvent>) {
    let (mut actor, rx) = actor_with_seed(harness, seed);
    let (out, _) = mpsc::unbounded_channel();
    actor.connecting = false;
    actor.conn = Some(Connection {
        id: 7,
        out,
        reader: tokio::spawn(std::future::pending()),
        opened_at: Instant::now(),
    });
    let s = actor.subs.get_mut(&ACCOUNT).unwrap();
    s.sub = "s1".into();
    s.state = State::Connected;
    s.cursor = "c1".into();
    (actor, rx)
}

fn refused(retry_after: Option<f64>) -> Error {
    Error::Realtime {
        message: "private WebSocket connect: HTTP error: 503 Service Unavailable".into(),
        answer: Some(Box::new(crate::errors::AnswerMeta {
            status: 503,
            retry_after,
        })),
    }
}

/// A server at capacity sheds a connection with 1013 (Try Again Later): the
/// next connect waits at least a second, even when the backoff drew its lowest.
#[tokio::test(start_paused = true)]
async fn close_1013_waits_at_least_a_second_even_at_the_lowest_jitter() {
    let harness = Harness::new();
    let (mut actor, _rx) =
        connected_actor_with_seed(&harness, seed_drawing(0, LOWEST_FIRST_BACKOFF));
    let now = Instant::now();
    actor.on_closed(7, 1013, "");
    assert_eq!(actor.reconnect_at, Some(now + Duration::from_secs(1)));
    assert_eq!(actor.subs[&ACCOUNT].cursor, "c1", "the cursor is kept");
}

/// A 1013 close never shortens a backoff that is already longer than a second.
#[tokio::test(start_paused = true)]
async fn close_1013_keeps_a_longer_backoff() {
    let harness = Harness::new();
    let seed = seed_drawing(0, LOWEST_FIRST_BACKOFF);
    let (mut actor, _rx) = connected_actor_with_seed(&harness, seed);
    actor.reconnect_attempt = 2;
    let want = backoff(2, &mut seed.clone());
    assert!(want >= Duration::from_secs(2), "{want:?}");
    let now = Instant::now();
    actor.on_closed(7, 1013, "");
    assert_eq!(actor.reconnect_at, Some(now + want));
}

/// Every other close keeps the backoff as it was: at the lowest jitter, the
/// first reconnect follows half a second after the close.
#[tokio::test(start_paused = true)]
async fn other_closes_keep_the_plain_backoff() {
    let harness = Harness::new();
    let seed = seed_drawing(0, LOWEST_FIRST_BACKOFF);
    for code in [1000, 1001, 1006, 1011, 1012, HEARTBEAT_CLOSE_CODE, 4408] {
        let (mut actor, _rx) = connected_actor_with_seed(&harness, seed);
        let now = Instant::now();
        actor.on_closed(7, code, "");
        assert_eq!(
            actor.reconnect_at,
            Some(now + LOWEST_FIRST_BACKOFF),
            "close {code}"
        );
    }
}

/// Puts `actor` back on a connected socket `id`, as a reconnect does.
fn reattach(actor: &mut Actor, id: u64) {
    let (out, _) = mpsc::unbounded_channel();
    actor.connecting = false;
    actor.conn = Some(Connection {
        id,
        out,
        reader: tokio::spawn(std::future::pending()),
        opened_at: Instant::now(),
    });
}

/// Each reconnect in a row backs off one step further, whichever way it was
/// lost: the delays are the backoff's draws at attempts 0, 1, 2 and 3 from the
/// same jitter, a 1013 floor and a shorter `Retry-After` changing none of them.
#[tokio::test(start_paused = true)]
async fn consecutive_reconnects_step_the_backoff() {
    let harness = Harness::new();
    let seed = seed_drawing(0, LOWEST_FIRST_BACKOFF);
    let mut jitter = seed;
    let want: Vec<Duration> = (0..4)
        .map(|attempt| backoff(attempt, &mut jitter))
        .collect();
    assert_eq!(want[0], LOWEST_FIRST_BACKOFF);
    assert!(want[1] >= Duration::from_secs(1), "{want:?}");
    assert!(want[2] >= Duration::from_secs(2), "{want:?}");
    assert!(want[3] >= Duration::from_secs(4), "{want:?}");

    let (mut actor, _rx) = connected_actor_with_seed(&harness, seed);
    let now = Instant::now();
    actor.on_closed(7, 1001, "");
    assert_eq!(actor.reconnect_at, Some(now + want[0]), "a plain close");

    actor.on_internal(Internal::Opened {
        generation: actor.generation,
        result: Err(OpenFailure::Socket(refused(None))),
    });
    assert_eq!(actor.reconnect_at, Some(now + want[1]), "a refused upgrade");

    actor.on_internal(Internal::Opened {
        generation: actor.generation,
        result: Err(OpenFailure::Socket(refused(Some(1.5)))),
    });
    assert_eq!(
        actor.reconnect_at,
        Some(now + want[2]),
        "a refusal asking for less than the backoff"
    );

    reattach(&mut actor, 8);
    actor.on_closed(8, 1013, "");
    assert_eq!(actor.reconnect_at, Some(now + want[3]), "a 1013 close");
}

/// A connection that stayed up 10 s resets the backoff: its close reconnects
/// after the first step again. One closed sooner keeps counting.
#[tokio::test(start_paused = true)]
async fn a_stable_connection_resets_the_backoff() {
    let harness = Harness::new();
    let seed = seed_drawing(0, LOWEST_FIRST_BACKOFF);
    for (up, attempt) in [
        (STABLE_CONNECTION, 0),
        (STABLE_CONNECTION - Duration::from_millis(1), 3),
    ] {
        let (mut actor, _rx) = connected_actor_with_seed(&harness, seed);
        actor.reconnect_attempt = 3;
        tokio::time::advance(up).await;
        let now = Instant::now();
        actor.on_closed(7, 1001, "");
        let want = backoff(attempt, &mut seed.clone());
        assert_eq!(actor.reconnect_at, Some(now + want), "up {up:?}");
        assert_eq!(actor.reconnect_attempt, attempt + 1, "up {up:?}");
    }
}

/// A refused connect waits for the longer of the backoff and the answer's
/// `Retry-After`, whether the upgrade or its connect token was refused, and
/// never more than a day, as a read's retry.
#[tokio::test(start_paused = true)]
async fn a_refused_connect_waits_for_its_retry_after_up_to_a_day() {
    let harness = Harness::new();
    let seed = seed_drawing(0, LOWEST_FIRST_BACKOFF);
    let day = Duration::from_secs(24 * 60 * 60);
    let cases = [
        (
            "upgrade, 2 s",
            OpenFailure::Socket(refused(Some(2.0))),
            Duration::from_secs(2),
        ),
        (
            "token, 5 s",
            OpenFailure::Token(refused(Some(5.0))),
            Duration::from_secs(5),
        ),
        (
            "under the backoff",
            OpenFailure::Socket(refused(Some(0.1))),
            LOWEST_FIRST_BACKOFF,
        ),
        (
            "a date already passed",
            OpenFailure::Socket(refused(Some(0.0))),
            LOWEST_FIRST_BACKOFF,
        ),
        (
            "no Retry-After",
            OpenFailure::Socket(refused(None)),
            LOWEST_FIRST_BACKOFF,
        ),
        (
            "no answer",
            OpenFailure::Socket(Error::realtime("reset")),
            LOWEST_FIRST_BACKOFF,
        ),
        (
            "two days",
            OpenFailure::Socket(refused(Some(172_800.0))),
            day,
        ),
        ("absurd", OpenFailure::Socket(refused(Some(1e300))), day),
    ];
    for (name, failure, want) in cases {
        let (mut actor, mut rx) = actor_with_seed(&harness, seed);
        let now = Instant::now();
        actor.on_internal(Internal::Opened {
            generation: actor.generation,
            result: Err(failure),
        });
        assert_eq!(actor.reconnect_at, Some(now + want), "{name}");
        assert!(
            matches!(rx.try_recv(), Ok(PrivateOrdersEvent::Error(_))),
            "{name}: the refusal is reported"
        );
    }
}

/// An upgrade refused with HTTP 503 and `Retry-After: 2` is reported with its
/// answer, and the next upgrade waits the 2 s: longer than any first backoff.
#[tokio::test(start_paused = true)]
async fn a_refused_upgrade_waits_for_its_retry_after() {
    let mut harness = Harness::new();
    harness.refuse_next_upgrade("2");
    let started = Instant::now();
    let mut consumer = harness.connect(ACCOUNT);
    let error = expect_error(&mut consumer).await;
    assert_eq!(error.answer().map(|answer| answer.status), Some(503));
    assert_eq!(error.retry_after(), Some(2.0));
    let (_server, request) = harness.accept("s1").await;
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(2), "{waited:?}");
    assert!(waited < Duration::from_millis(2_100), "{waited:?}");
    assert_eq!(request.cursor, "");
    expect_connected(&mut consumer).await;
    assert_eq!(harness.connect_tokens(), 2);
}

/// An HTTP-date `Retry-After` on a refused upgrade is read against the wall
/// clock: 3 s past it, the next upgrade waits 3 s.
#[cfg(feature = "test-util")]
#[tokio::test(start_paused = true)]
async fn a_refused_upgrade_waits_for_its_http_date_retry_after() {
    let mut harness = Harness::new();
    // Sun, 06 Dec 2026 15:10:00 GMT.
    *harness.transport.0.wall_now.lock().unwrap() =
        Some(std::time::UNIX_EPOCH + Duration::from_secs(1_796_569_800));
    harness.refuse_next_upgrade("Sun, 06 Dec 2026 15:10:03 GMT");
    let started = Instant::now();
    let mut consumer = harness.connect(ACCOUNT);
    assert_eq!(expect_error(&mut consumer).await.retry_after(), Some(3.0));
    let _ = harness.accept("s1").await;
    let waited = started.elapsed();
    assert!(waited >= Duration::from_secs(3), "{waited:?}");
    assert!(waited < Duration::from_millis(3_100), "{waited:?}");
    expect_connected(&mut consumer).await;
}

/// A 1013 close waits at least a second, then resumes as any reconnect does:
/// a snapshot cut off by the close is discarded and taken again, and a stream
/// with an applied view resumes from its cursor.
#[tokio::test(start_paused = true)]
async fn close_1013_reconnects_after_a_second_and_resumes() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    server.send("s1", 1, SnapshotBegin::default()).await;
    server
        .send(
            "s1",
            2,
            SnapshotPage {
                orders: vec![proto_order(1, 1)],
                ..Default::default()
            },
        )
        .await;
    let closed = Instant::now();
    server.close(1013).await;
    expect_disconnected(&mut consumer).await;
    let (mut server, request) = harness.accept("s2").await;
    let waited = closed.elapsed();
    assert!(waited >= Duration::from_secs(1), "{waited:?}");
    assert!(waited <= Duration::from_millis(1_100), "{waited:?}");
    assert_eq!(request.cursor, "", "nothing was applied to resume from");
    expect_connected(&mut consumer).await;
    let seq = server.snapshot("s2", 1, "c1", &[2]).await;
    assert_eq!(expect_snapshot(&mut consumer).await, vec![order(2, 1)]);
    server.send("s2", seq, unit("c1", "c2", &[2])).await;
    expect_unit(&mut consumer).await;

    // The second reconnect in a row backs off 1 to 2 s.
    let closed = Instant::now();
    server.close(1013).await;
    expect_disconnected(&mut consumer).await;
    let (_server, request) = harness.accept("s3").await;
    let waited = closed.elapsed();
    assert!(waited >= Duration::from_secs(1), "{waited:?}");
    assert!(waited <= Duration::from_millis(2_100), "{waited:?}");
    assert_eq!(request.cursor, "c2");
    expect_connected(&mut consumer).await;
}

/// Every consumer leaves 10 minutes into a refusal's one-hour `Retry-After`,
/// and a new one subscribes at once: the new run waits out the rest of the
/// hour before it fetches a connect token.
#[tokio::test(start_paused = true)]
async fn a_subscribe_after_every_consumer_left_waits_out_the_retry_after() {
    let mut harness = Harness::new();
    harness.refuse_next_upgrade("3600");
    let mut consumer = harness.connect(ACCOUNT);
    assert_eq!(
        expect_error(&mut consumer).await.retry_after(),
        Some(3600.0)
    );
    let refused = Instant::now();
    let hour = Duration::from_secs(3600);

    tokio::time::sleep(Duration::from_secs(600)).await;
    drop(consumer);
    // The leave runs on its own, not in one batch with the next subscribe.
    tokio::time::sleep(Duration::from_millis(1)).await;
    let mut consumer = harness.connect(ACCOUNT);
    tokio::time::sleep_until(refused + hour - Duration::from_millis(1)).await;
    assert_eq!(
        harness.connect_tokens(),
        1,
        "a connect token inside the Retry-After"
    );

    let _ = harness.accept("s1").await;
    let waited = refused.elapsed();
    assert!(waited >= hour, "{waited:?}");
    assert!(waited < hour + Duration::from_millis(100), "{waited:?}");
    assert_eq!(harness.connect_tokens(), 2);
    expect_connected(&mut consumer).await;
}

/// Every consumer leaves after two refusals, and a new one subscribes at
/// once: the new run waits out the second refusal's backoff (1 to 2 s), and
/// its own refusal backs off one step further (2 to 4 s), not from the first
/// step again.
#[tokio::test(start_paused = true)]
async fn a_subscribe_after_every_consumer_left_keeps_the_backoff_step() {
    let mut harness = Harness::new();
    for _ in 0..3 {
        harness.refuse_next_upgrade_without_retry_after();
    }
    let mut consumer = harness.connect(ACCOUNT);
    expect_error(&mut consumer).await;
    expect_error(&mut consumer).await;
    let second = Instant::now();

    drop(consumer);
    tokio::time::sleep(Duration::from_millis(1)).await;
    let mut consumer = harness.connect(ACCOUNT);
    expect_error(&mut consumer).await;
    let third = Instant::now();
    let waited = third - second;
    assert!(waited >= Duration::from_secs(1), "{waited:?}");
    assert!(waited <= Duration::from_secs(2), "{waited:?}");

    let _ = harness.accept("s1").await;
    let waited = third.elapsed();
    assert!(waited >= Duration::from_secs(2), "{waited:?}");
    assert!(waited <= Duration::from_secs(4), "{waited:?}");
    assert_eq!(harness.connect_tokens(), 4);
    expect_connected(&mut consumer).await;
}

/// Every consumer leaving a connection resets the backoff only when the
/// connection was up 10 s, as its close would. A shorter one keeps the step.
/// Either way nothing is left to wait, so the next subscribe connects at once.
#[tokio::test(start_paused = true)]
async fn leaving_resets_the_backoff_only_after_a_stable_connection() {
    let harness = Harness::new();
    for (up, attempt) in [
        (STABLE_CONNECTION, 0),
        (STABLE_CONNECTION - Duration::from_millis(1), 3),
    ] {
        let (mut actor, _rx) = connected_actor_with_seed(&harness, 1);
        actor.reconnect_attempt = 3;
        tokio::time::advance(up).await;
        actor.on_command(Command::Remove { consumer: 1 });
        actor.finish_event();
        assert!(actor.subs.is_empty() && actor.conn.is_none(), "up {up:?}");
        assert_eq!(actor.reconnect_attempt, attempt, "up {up:?}");
        assert_eq!(actor.reconnect_at, None, "up {up:?}");

        let (tx, _rx) = mpsc::channel(8);
        actor.on_command(Command::Add {
            account: ACCOUNT,
            consumer: Consumer {
                id: 2,
                tx,
                ended: Arc::default(),
                catch_up: false,
            },
        });
        assert!(
            actor.connecting,
            "up {up:?}: the next subscribe connects at once"
        );
    }
}

/// A plain close still reconnects after the first backoff, 0.5 to 1 s.
#[tokio::test(start_paused = true)]
async fn a_plain_close_reconnects_after_the_first_backoff() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let closed = Instant::now();
    server.close(1001).await;
    expect_disconnected(&mut consumer).await;
    let _ = harness.accept("s2").await;
    let waited = closed.elapsed();
    assert!(waited >= LOWEST_FIRST_BACKOFF, "{waited:?}");
    assert!(waited <= Duration::from_secs(1), "{waited:?}");
    expect_connected(&mut consumer).await;
}

/// Heartbeats keep the connection alive without answering a subscribe: a new
/// subscription the server never confirms ends with the reason.
#[tokio::test(start_paused = true)]
async fn an_unconfirmed_new_subscription_ends_while_heartbeats_keep_the_connection() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let mut server = harness.server().await;
    server.auth().await;
    let _request = server.subscribe().await;
    let heartbeat = crate::proto::privatews::v1::Heartbeat::default();
    let started = Instant::now();
    let pump = async {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            server.send("", 0, heartbeat.clone()).await;
        }
    };
    let event = tokio::select! {
        _ = pump => unreachable!(),
        event = tokio::time::timeout(WAIT, consumer.recv()) => event,
    };
    let event = event.expect("the subscribe must not wait forever while heartbeats arrive");
    match event {
        Some(PrivateOrdersEvent::Error(Error::RealtimeSetupTimeout { channel, deadline })) => {
            assert_eq!(
                channel,
                format!("private:spot:orders:acc_{}", format_id(ACCOUNT))
            );
            assert_eq!(deadline, Duration::from_secs(30));
        }
        other => panic!("expected the setup timeout, got {other:?}"),
    }
    assert!(
        started.elapsed() >= Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(harness.connect_tokens(), 1, "the connection stayed up");
    expect_disconnected(&mut consumer).await;
    assert!(matches!(
        consumer.recv_result().await,
        Err(Error::RealtimeSetupTimeout { .. })
    ));
}

/// A resubscribe on a confirmed stream the server never answers reports it and
/// subscribes again; a late answer to the old request is unsubscribed.
#[tokio::test(start_paused = true)]
async fn an_unanswered_resubscribe_retries_and_recovers() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    server.send("s1", 1, SnapshotBegin::default()).await;
    server
        .send(
            "s1",
            2,
            SnapshotEnd {
                cursor: "c1".into(),
                count: 1,
                ..Default::default()
            },
        )
        .await;
    match server.recv().await {
        client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "s1"),
        other => panic!("expected unsubscribe, got {other:?}"),
    }
    let first = server.subscribe().await;
    expect_disconnected(&mut consumer).await;

    let heartbeat = crate::proto::privatews::v1::Heartbeat::default();
    let pump = async {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            server.send("", 0, heartbeat.clone()).await;
        }
    };
    let reported = tokio::select! {
        _ = pump => unreachable!(),
        reported = tokio::time::timeout(WAIT, consumer.recv()) => reported,
    }
    .expect("the resubscribe must not wait forever while heartbeats arrive");
    assert!(
        matches!(
            reported,
            Some(PrivateOrdersEvent::Error(
                Error::RealtimeSetupTimeout { .. }
            ))
        ),
        "{reported:?}"
    );

    let second = server.subscribe().await;
    assert_ne!(second.id, first.id);
    server.confirm(&second, "s2").await;
    expect_connected(&mut consumer).await;

    server
        .send(
            "late",
            0,
            Subscribed {
                id: first.id.clone(),
                account: ACCOUNT,
                ..Default::default()
            },
        )
        .await;
    match server.recv().await {
        client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "late"),
        other => panic!("expected unsubscribe, got {other:?}"),
    }
}

/// A subscribe answered within the deadline stays up past it.
#[tokio::test(start_paused = true)]
async fn a_confirmed_subscribe_is_not_expired() {
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    let heartbeat = crate::proto::privatews::v1::Heartbeat::default();
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        server.send("", 0, heartbeat.clone()).await;
    }
    expect_quiet(&mut consumer, Duration::from_millis(100)).await;
    assert_eq!(harness.connect_tokens(), 1);
}

/// SplitMix64, drawn from one seed so a failing schedule replays.
struct Schedule(u64);

impl Schedule {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % n
    }
}

fn event_kind(event: &PrivateOrdersEvent) -> &'static str {
    match event {
        PrivateOrdersEvent::Connected => "Connected",
        PrivateOrdersEvent::Disconnected => "Disconnected",
        PrivateOrdersEvent::Snapshot(_) => "Snapshot",
        PrivateOrdersEvent::Unit(_) => "Unit",
        PrivateOrdersEvent::Ready => "Ready",
        PrivateOrdersEvent::Stale(_) => "Stale",
        PrivateOrdersEvent::Error(_) => "Error",
        #[allow(unreachable_patterns)]
        _ => "Other",
    }
}

/// A consumer that joins an order stream gets Connected first. Joining while
/// the stream is disconnected, it waits for the reconnect and then gets
/// Connected before the cached snapshot, ready and stale state, as a consumer
/// joining a connected stream does.
///
/// Each schedule draws, from one seed, the cached view (orders, ready, stale),
/// the close code, when the consumer joins (before the new socket, before its
/// subscription is confirmed, or once reconnected), the pauses around the join,
/// and what the resumed subscription sends next. Set
/// `POLYESTER_INTERLEAVING_SEED` to replay a failing run and
/// `POLYESTER_INTERLEAVINGS` to run more schedules.
#[tokio::test(start_paused = true)]
async fn a_consumer_joining_during_a_disconnection_gets_connected_first() {
    use rand_core::Rng;
    let base = std::env::var("POLYESTER_INTERLEAVING_SEED")
        .ok()
        .map(|raw| {
            raw.parse::<u64>()
                .expect("POLYESTER_INTERLEAVING_SEED is a u64")
        })
        .unwrap_or_else(|| rand_core::UnwrapErr(getrandom::SysRng).next_u64());
    let count = std::env::var("POLYESTER_INTERLEAVINGS")
        .ok()
        .map(|raw| {
            raw.parse::<u64>()
                .expect("POLYESTER_INTERLEAVINGS is a u64")
        })
        .unwrap_or(32);
    for offset in 0..count {
        late_joiner_schedule(base.wrapping_add(offset)).await;
    }
}

async fn late_joiner_schedule(seed: u64) {
    let mut rng = Schedule(seed);
    let cached: Vec<u64> = (1..=rng.below(4)).collect();
    let ready = rng.below(2) == 0;
    let stale = rng.below(2) == 0;
    let close = [4408u16, 1001, 4401][rng.below(3) as usize];
    let join = [
        "before_socket",
        "before_confirm",
        "before_confirm",
        "reconnected",
    ][rng.below(4) as usize];
    let pause = Duration::from_micros(rng.below(20_000));
    let after = ["nothing", "ready", "snapshot", "available"][rng.below(4) as usize];
    let detail = format!(
        "seed={seed} orders={} ready={ready} stale={stale} close={close} join={join} after={after}: replay with POLYESTER_INTERLEAVING_SEED",
        cached.len()
    );

    let mut harness = Harness::new();
    let mut first = harness.connect(ACCOUNT);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut first).await;
    let mut seq = server.snapshot("s1", 1, "c1", &cached).await;
    expect_snapshot(&mut first).await;
    if ready {
        server.send("s1", seq, Ready::default()).await;
        seq += 1;
        expect_ready(&mut first).await;
    }
    if stale {
        server
            .send(
                "s1",
                seq,
                Unavailable {
                    reason: UnavailableReason::VIEW_BEHIND.into(),
                    ..Default::default()
                },
            )
            .await;
        expect_stale(&mut first).await;
    }
    server.close(close).await;
    expect_disconnected(&mut first).await;

    let mut late = None;
    if join == "before_socket" {
        tokio::time::sleep(pause).await;
        late = Some(harness.connect(ACCOUNT));
    }
    let mut second = harness.server().await;
    assert!(second.auth().await.starts_with("connect-"), "{detail}");
    let request = second.subscribe().await;
    if join == "before_confirm" {
        tokio::time::sleep(pause).await;
        late = Some(harness.connect(ACCOUNT));
        tokio::time::sleep(Duration::from_micros(rng.below(20_000))).await;
    }
    second.confirm(&request, "s2").await;
    expect_connected(&mut first).await;
    if join == "reconnected" {
        tokio::time::sleep(pause).await;
        late = Some(harness.connect(ACCOUNT));
    }
    match after {
        "ready" => second.send("s2", 1, Ready::default()).await,
        "snapshot" => {
            second.snapshot("s2", 1, "c2", &[9]).await;
        }
        "available" => second.send("s2", 1, Available::default()).await,
        _ => {}
    }
    let mut late = late.expect("joined");
    let mut events = Vec::new();
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_millis(100), late.recv()).await
    {
        events.push(event);
    }
    let kinds: Vec<_> = events.iter().map(event_kind).collect();

    assert!(
        matches!(events.first(), Some(PrivateOrdersEvent::Connected)),
        "first event of {kinds:?}; expected Connected first ({detail})"
    );
    assert_eq!(
        kinds.iter().filter(|kind| **kind == "Connected").count(),
        1,
        "{kinds:?} ({detail})"
    );
    let want: Vec<Order> = cached.iter().map(|id| order(*id, 1)).collect();
    assert!(
        matches!(events.get(1), Some(PrivateOrdersEvent::Snapshot(orders)) if *orders == want),
        "{kinds:?}; expected the cached snapshot second ({detail})"
    );
    if after == "snapshot" {
        assert!(
            matches!(events.last(), Some(PrivateOrdersEvent::Snapshot(orders)) if *orders == vec![order(9, 1)]),
            "{kinds:?}; expected the new snapshot last ({detail})"
        );
    }

    // The joiner is told of a stale view the resume carried, whenever it
    // joined, and of its clearing: at a Ready no Unavailable preceded, or at
    // an Available. A snapshot clears nothing.
    let reports: Vec<&OrdersStale> = events
        .iter()
        .filter_map(|event| match event {
            PrivateOrdersEvent::Stale(report) => Some(report),
            _ => None,
        })
        .collect();
    let view_behind = OrdersStale {
        stale: true,
        reason: "view_behind".into(),
        order_ids: Vec::new(),
    };
    let current = OrdersStale::default();
    let want: Vec<&OrdersStale> = match (stale, after) {
        (false, _) => Vec::new(),
        (true, "ready" | "available") => vec![&view_behind, &current],
        (true, _) => vec![&view_behind],
    };
    assert_eq!(reports, want, "{kinds:?} ({detail})");
}

/// With the catalogs loaded, the stream's orders and fills carry the pair's
/// base quantity scale, as the order reads do.
#[tokio::test(start_paused = true)]
async fn orders_and_fills_carry_the_catalog_base_scale() {
    use crate::proto::orders::v1::Fill;
    use crate::proto::privatews::v1::OrderEvent;
    use crate::types::Quantity;

    let filled = |id: u64, version: u32| ProtoOrder {
        orig_qty_scaled: 8_000,
        cum_qty_scaled: 5_000,
        leaves_qty_scaled: 3_000,
        stp_reduced_quantity: Some(2_000),
        ..proto_order(id, version)
    };
    let catalogs = Arc::new(CatalogManager::default());
    catalogs
        .hydrate_spot_config_json(serde_json::json!({
            "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 5}]
        }))
        .unwrap();
    let mut harness = Harness::new();
    let mut consumer = harness.connect(ACCOUNT).with_catalogs(catalogs);
    let (mut server, _) = harness.accept("s1").await;
    expect_connected(&mut consumer).await;
    server.send("s1", 1, SnapshotBegin::default()).await;
    server
        .send(
            "s1",
            2,
            SnapshotPage {
                orders: vec![filled(1, 1)],
                ..Default::default()
            },
        )
        .await;
    server
        .send(
            "s1",
            3,
            SnapshotEnd {
                cursor: "c1".into(),
                count: 1,
                ..Default::default()
            },
        )
        .await;
    let snapshot = expect_snapshot(&mut consumer).await;

    let mut change = unit("c1", "c2", &[]);
    change.orders = vec![filled(1, 2)];
    change.events = vec![UnitEvent {
        kind: Some(
            OrderEvent {
                order_id: 1,
                version: 2,
                kind: order_event::Kind::FILLED.into(),
                fill: buffa::MessageField::some(Fill {
                    match_id: 900,
                    ordinal: 1,
                    qty_scaled: 5_000,
                    price_ticks: 2_420_000_000_000,
                    ..Default::default()
                }),
                cumulative_qty_scaled: 5_000,
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    }];
    server.send("s1", 4, change).await;
    let delivered = expect_unit(&mut consumer).await;

    let scale = |qty: &Option<Quantity>| qty.as_ref().and_then(Quantity::scale);
    let mut seen = Vec::new();
    for (from, order) in [("snapshot", &snapshot[0]), ("unit", &delivered.orders[0])] {
        seen.push((format!("{from} orig_qty"), scale(&order.orig_qty)));
        seen.push((format!("{from} cum_qty"), scale(&order.cum_qty)));
        seen.push((format!("{from} leaves_qty"), scale(&order.leaves_qty)));
        seen.push((
            format!("{from} stp_reduced_quantity"),
            scale(&order.stp_reduced_quantity),
        ));
    }
    let Some(OrderUnitEvent::Order(OrderStreamEvent {
        fill: Some(fill),
        cumulative_qty,
        ..
    })) = delivered.events.first()
    else {
        panic!("expected a fill, got {:?}", delivered.events);
    };
    seen.push(("fill qty".into(), scale(&fill.qty)));
    seen.push(("cumulative qty".into(), scale(cumulative_qty)));
    let unscaled: Vec<_> = seen.iter().filter(|(_, s)| *s != Some(5)).collect();
    assert!(
        unscaled.is_empty(),
        "without the pair's scale: {unscaled:?}"
    );
}

/// A subscribe token refused without ending the stream, such as a 503 at
/// capacity, is fetched again after the longer of the subscription's backoff
/// and the answer's `Retry-After`, and never more than a day, as a refused
/// connect waits.
#[tokio::test(start_paused = true)]
async fn a_refused_subscribe_token_waits_for_its_retry_after_up_to_a_day() {
    let harness = Harness::new();
    let seed = seed_drawing(0, LOWEST_FIRST_BACKOFF);
    let day = Duration::from_secs(24 * 60 * 60);
    let cases = [
        ("30 s", refused(Some(30.0)), Duration::from_secs(30)),
        (
            "under the backoff",
            refused(Some(0.1)),
            LOWEST_FIRST_BACKOFF,
        ),
        ("no Retry-After", refused(None), LOWEST_FIRST_BACKOFF),
        (
            "no answer",
            Error::realtime("token service unavailable"),
            LOWEST_FIRST_BACKOFF,
        ),
        ("two days", refused(Some(172_800.0)), day),
        ("absurd", refused(Some(1e300)), day),
    ];
    for (name, err, want) in cases {
        let (mut actor, mut rx) = actor_with_seed(&harness, seed);
        let subscription = actor.subs[&ACCOUNT].id;
        actor.pending.insert(
            "r1".into(),
            PendingRequest {
                kind: RequestKind::Subscribe,
                account: ACCOUNT,
                subscription,
            },
        );
        let now = Instant::now();
        actor.on_internal(Internal::SubscribeToken {
            conn: 7,
            request: "r1".into(),
            result: Err(err),
        });
        assert_eq!(actor.subs[&ACCOUNT].retry_at, Some(now + want), "{name}");
        assert!(
            matches!(rx.try_recv(), Ok(PrivateOrdersEvent::Error(_))),
            "{name}: the refusal is reported"
        );
    }
}

/// An order the stream names by ID 0 has no ID: the frame breaks the
/// contract and nothing of it is applied, so two such orders never share
/// one empty key in the cached view and one is never lost.
#[test]
fn a_stream_order_without_its_id_is_refused() {
    let snapshot = ServerMessage {
        frame: Some(
            SnapshotPage {
                orders: vec![proto_order(0, 1), proto_order(0, 1)],
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    };
    let changed = ServerMessage {
        frame: Some(unit("c1", "c2", &[0]).into()),
        ..Default::default()
    };
    for (name, msg) in [("snapshot page", snapshot), ("unit", changed)] {
        match decode(&msg) {
            Err(Error::ResponseContract { message, .. }) => {
                assert!(message.contains("order_id"), "{name}: {message}")
            }
            Err(other) => panic!("{name}: want Error::ResponseContract, got {other:?}"),
            Ok(_) => panic!("{name}: an order without its ID decoded"),
        }
    }
}

/// The frames that name an order by ID 0, each with the field it misses: a
/// present lineage without its ID, in a snapshot page and in a unit; a
/// removed order ID of 0; an `ORDER_UNAVAILABLE` report naming order 0; and
/// an order event without its order ID.
fn frames_naming_order_0() -> Vec<(&'static str, &'static str, Frame)> {
    use crate::proto::orders::v1::OrderLineage;
    let lineage = |generation| {
        Some(OrderLineage {
            id: 0,
            generation,
            ..Default::default()
        })
        .into()
    };
    let mut page = SnapshotPage {
        orders: vec![proto_order(1, 1)],
        ..Default::default()
    };
    page.orders[0].lineage = lineage(2);
    let mut lineage_unit = unit("c1", "c2", &[1]);
    lineage_unit.orders[0].lineage = lineage(0);
    let mut removed = unit("c1", "c2", &[]);
    removed.removed_order_ids = vec![5, 0];
    let unavailable = Unavailable {
        reason: UnavailableReason::ORDER_UNAVAILABLE.into(),
        order_ids: vec![7, 0],
        ..Default::default()
    };
    let mut event = unit("c1", "c2", &[]);
    event.events = vec![UnitEvent {
        kind: Some(
            crate::proto::privatews::v1::OrderEvent {
                order_id: 0,
                version: 2,
                kind: order_event::Kind::CANCELED.into(),
                ..Default::default()
            }
            .into(),
        ),
        ..Default::default()
    }];
    vec![
        ("snapshot page lineage", "lineage.id", page.into()),
        ("unit lineage", "lineage.id", lineage_unit.into()),
        ("removed order", "removed_order_ids", removed.into()),
        ("unavailable order", "order_ids", unavailable.into()),
        ("order event", "order_id", event.into()),
    ]
}

#[test]
fn a_frame_naming_order_0_is_refused_and_an_absent_one_decodes() {
    for (name, field, frame) in frames_naming_order_0() {
        let msg = ServerMessage {
            frame: Some(frame),
            ..Default::default()
        };
        match decode(&msg) {
            Err(Error::ResponseContract { message, .. }) => {
                assert!(message.contains(field), "{name}: {message}")
            }
            Err(other) => panic!("{name}: want Error::ResponseContract, got {other:?}"),
            Ok(_) => panic!("{name}: decoded"),
        }
    }
    // No lineage, no removal and a report naming real orders all decode.
    let unavailable = Unavailable {
        reason: UnavailableReason::ORDER_UNAVAILABLE.into(),
        order_ids: vec![7],
        ..Default::default()
    };
    for frame in [Frame::from(unit("c1", "c2", &[1])), unavailable.into()] {
        let msg = ServerMessage {
            frame: Some(frame),
            ..Default::default()
        };
        decode(&msg).expect("decodes");
    }
}

/// A frame naming order 0 changes neither the cursor nor the cached view:
/// the account gets the error and subscribes again from its last applied
/// cursor, and its view resumes from there.
#[tokio::test(start_paused = true)]
async fn a_frame_naming_order_0_resubscribes_from_the_last_applied_cursor() {
    for (name, _, frame) in frames_naming_order_0() {
        let mut harness = Harness::new();
        let mut consumer = harness.connect(ACCOUNT);
        let (mut server, _) = harness.accept("s1").await;
        expect_connected(&mut consumer).await;
        let seq = server.snapshot("s1", 1, "c1", &[1]).await;
        expect_snapshot(&mut consumer).await;
        server.send("s1", seq, frame).await;
        match expect_error(&mut consumer).await {
            Error::ResponseContract { .. } => {}
            other => panic!("{name}: want a response contract error, got {other:?}"),
        }
        match server.recv().await {
            client_message::Op::Unsubscribe(unsubscribe) => assert_eq!(unsubscribe.sub, "s1"),
            other => panic!("{name}: want unsubscribe, got {other:?}"),
        }
        let resubscribe = server.subscribe().await;
        assert_eq!(resubscribe.cursor, "c1", "{name}");
        expect_disconnected(&mut consumer).await;
        server.confirm(&resubscribe, "s2").await;
        expect_connected(&mut consumer).await;
        server.send("s2", 1, unit("c1", "c2", &[1])).await;
        assert_eq!(
            expect_unit(&mut consumer).await.orders,
            vec![order(1, 2)],
            "{name}"
        );
    }
}
