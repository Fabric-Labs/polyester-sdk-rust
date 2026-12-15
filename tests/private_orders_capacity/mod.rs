//! The private order stream against a private WebSocket at capacity, through
//! `orders.subscribe` over real TCP: an upgrade refused with HTTP 503 and
//! `Retry-After` is tried again only once that delay has passed.

use super::hardening_support::pid;
use buffa::Message as _;
use futures_util::{SinkExt, StreamExt};
use polyester::models::PrivateOrdersEvent;
use polyester::proto::privatews::v1::{
    ClientMessage, ServerMessage, Subscribed, client_message, server_message::Frame,
};
use polyester::public_id::IdKind;
use polyester::realtime::PrivateOrdersSubscription;
use polyester::{Client, Config};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::http::{Request, Response};

const ACCOUNT: u64 = 8_215_573_541_720_371;
const KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const WAIT: Duration = Duration::from_secs(10);

/// What the local API host saw of one private WebSocket upgrade.
enum Upgrade {
    /// Refused with 503; when the answer was written.
    Refused(Instant),
    /// Accepted; when the request arrived.
    Accepted(Instant, Box<WebSocketStream<TcpStream>>),
}

/// A local API host that answers realtime token requests and refuses the
/// first private WebSocket upgrade with 503 and `Retry-After: <retry_after>`.
struct AtCapacity {
    addr: std::net::SocketAddr,
    upgrades: mpsc::UnboundedReceiver<Upgrade>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for AtCapacity {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl AtCapacity {
    async fn start(retry_after: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, upgrades) = mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            let refused = Arc::new(AtomicBool::new(false));
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (tx, refused) = (tx.clone(), refused.clone());
                tokio::spawn(async move {
                    if let Some(upgrade) = serve(stream, &refused, retry_after).await {
                        let _ = tx.send(upgrade);
                    }
                });
            }
        });
        Self {
            addr,
            upgrades,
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

    async fn upgrade(&mut self) -> Upgrade {
        tokio::time::timeout(WAIT, self.upgrades.recv())
            .await
            .expect("an upgrade in time")
            .expect("server running")
    }
}

async fn read_head(stream: &mut TcpStream) -> Option<()> {
    let mut request = Vec::new();
    let mut buf = [0u8; 4096];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 {
            return None;
        }
        request.extend_from_slice(&buf[..n]);
    }
    Some(())
}

/// Answers a token request, refuses the first upgrade, or accepts a later one.
async fn serve(mut stream: TcpStream, refused: &AtomicBool, retry_after: &str) -> Option<Upgrade> {
    let arrived = Instant::now();
    let mut head = [0u8; 32];
    let n = stream.peek(&mut head).await.ok()?;
    if n == 0 || head.starts_with(b"HEAD / ") {
        return None;
    }
    if !head[..n].starts_with(b"GET /v1/ws/private") {
        read_head(&mut stream).await?;
        let body = r#"{"token":"token"}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.ok()?;
        return None;
    }
    if !refused.swap(true, Ordering::SeqCst) {
        read_head(&mut stream).await?;
        let response = format!(
            "HTTP/1.1 503 Service Unavailable\r\nRetry-After: {retry_after}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(response.as_bytes()).await.ok()?;
        return Some(Upgrade::Refused(Instant::now()));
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
    Some(Upgrade::Accepted(arrived, Box::new(ws)))
}

async fn recv(ws: &mut WebSocketStream<TcpStream>) -> client_message::Op {
    loop {
        let frame = tokio::time::timeout(WAIT, ws.next())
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

async fn next(orders: &mut PrivateOrdersSubscription) -> PrivateOrdersEvent {
    tokio::time::timeout(WAIT, orders.recv())
        .await
        .expect("event in time")
        .expect("stream open")
}

/// The first upgrade is refused with `Retry-After: 2`: the stream reports the
/// refusal with its answer, and the next upgrade comes 2 s later at the
/// earliest, past the 0.5 to 1 s of its first backoff. Then it subscribes.
#[tokio::test]
async fn a_refused_upgrade_waits_for_its_retry_after() {
    let mut host = AtCapacity::start("2").await;
    let client = host.client();
    let mut orders = client.orders.subscribe(None).await.unwrap();

    let Upgrade::Refused(refused_at) = host.upgrade().await else {
        panic!("the first upgrade is refused");
    };
    match next(&mut orders).await {
        PrivateOrdersEvent::Error(error) => {
            assert_eq!(error.answer().map(|answer| answer.status), Some(503));
            assert_eq!(error.retry_after(), Some(2.0));
        }
        other => panic!("expected the refusal, got {other:?}"),
    }

    let Upgrade::Accepted(arrived, mut ws) = host.upgrade().await else {
        panic!("the second upgrade is accepted");
    };
    let waited = arrived.duration_since(refused_at);
    assert!(waited >= Duration::from_secs(2), "{waited:?}");

    assert!(matches!(recv(&mut ws).await, client_message::Op::Auth(_)));
    let client_message::Op::Subscribe(subscribe) = recv(&mut ws).await else {
        panic!("expected subscribe");
    };
    assert_eq!(subscribe.cursor, "");
    let subscribed = ServerMessage {
        sub: "s1".into(),
        frame: Some(Frame::from(Subscribed {
            id: subscribe.id.clone(),
            account: subscribe.account,
            ..Default::default()
        })),
        ..Default::default()
    };
    ws.send(Message::Binary(subscribed.encode_to_vec().into()))
        .await
        .unwrap();
    assert!(matches!(
        next(&mut orders).await,
        PrivateOrdersEvent::Connected
    ));
}
