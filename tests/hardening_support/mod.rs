//! Local mock HTTP/WS servers for the L2 hardening tests.

use buffa::Message as BuffaMessage;
use futures_util::{SinkExt, StreamExt};
use polyester::auth::Credentials;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::http::{Request as WsRequest, Response as WsResponse};
use tokio_tungstenite::{WebSocketStream, accept_hdr_async};

/// A tool on the host can discover a listening port and send it `HEAD /`.
/// The SDK never sends that, so a mock does not count it or show it to a test.
pub fn is_port_probe(request: &[u8]) -> bool {
    request.starts_with(b"HEAD / ")
}

/// The next connection that is not a port probe, for mocks that accept a fixed
/// number of connections.
pub async fn accept_skipping_port_probes(listener: &TcpListener) -> TcpStream {
    loop {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut head = [0u8; 7];
        match stream.peek(&mut head).await {
            Ok(n) if n > 0 && !is_port_probe(&head[..n]) => return stream,
            _ => {}
        }
    }
}

/// A loopback address that refuses every connection for as long as this
/// lives, for tests of a transport failure.
///
/// The socket stays bound to its port without listening: the kernel refuses a
/// connection to it, and no other socket can bind the port, so a listener
/// another test spawns in parallel can't take it and answer. A probe listener
/// that is dropped frees its port for exactly that.
pub struct RefusedPort {
    _socket: tokio::net::TcpSocket,
    addr: std::net::SocketAddr,
}

impl RefusedPort {
    pub fn bind() -> Self {
        let socket = tokio::net::TcpSocket::new_v4().expect("socket");
        // Without SO_REUSEADDR, no other socket can bind this port.
        socket.set_reuseaddr(false).expect("reuseaddr");
        socket
            .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("bind");
        let addr = socket.local_addr().expect("addr");
        Self {
            _socket: socket,
            addr,
        }
    }

    pub fn addr(&self) -> std::net::SocketAddr {
        self.addr
    }

    pub fn http_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

pub struct ParsedRequest {
    #[allow(dead_code)]
    pub method: String,
    pub path: String,
    /// The query string after `?`, as sent; empty without one.
    #[allow(dead_code)]
    pub query: String,
    /// Request headers, names in lower case, in the order sent.
    #[allow(dead_code)]
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl ParsedRequest {
    /// Whether the request carries `name` (any case).
    #[allow(dead_code)]
    pub fn has_header(&self, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        self.headers.iter().any(|(k, _)| *k == name)
    }

    /// The format the request came in, by its content type: JSON for a dry
    /// run, whatever the client's own format.
    #[allow(dead_code)]
    pub fn wire_format(&self) -> polyester::transport::WireFormat {
        match self.header("content-type") {
            Some("application/json") => polyester::transport::WireFormat::Json,
            _ => polyester::transport::WireFormat::Binary,
        }
    }

    /// The request's `name` header (any case), as sent.
    #[allow(dead_code)]
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.as_str())
    }
}

pub enum HttpScript {
    NotFound,
    NeverRespond {
        stall: Duration,
    },
    Json {
        status: u16,
        body: Vec<u8>,
    },
    Raw {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// `Raw`, then a lingering close: the server stops writing and reads
    /// the rest of the request until the client is done, as an HTTP server
    /// that refuses a request before reading its body does.
    RawLingering {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    /// `Raw`, answered after `delay`: a slow server.
    RawAfter {
        delay: Duration,
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    HeadersThenStall {
        status: u16,
        headers: Vec<(String, String)>,
        stall: Duration,
    },
    /// `HeadersThenStall`, with the headers sent after `delay`.
    DelayedHeadersThenStall {
        delay: Duration,
        status: u16,
        headers: Vec<(String, String)>,
        stall: Duration,
    },
    /// Chunked transfer that keeps sending until `total_bytes` then stops.
    ChunkedBody {
        status: u16,
        total_bytes: usize,
        chunk_size: usize,
    },
    /// Fixed-length response whose body arrives slowly enough to exceed a
    /// whole-request deadline while each individual read still succeeds.
    SlowDrip {
        status: u16,
        headers: Vec<(String, String)>,
        chunks: Vec<Vec<u8>>,
        inter_chunk_delay: Duration,
    },
}

pub struct MockHttpServer {
    base_url: String,
    pub requests: Arc<AtomicUsize>,
    pub in_flight: Arc<AtomicUsize>,
    accept: tokio::task::JoinHandle<()>,
}

// Dropping a JoinHandle detaches its task: without this, every mock a test
// spawned kept its listening socket open until the test's runtime ended, and
// a test that spawns a mock per case held hundreds of descriptors at once.
// Several such tests in parallel passed a 1024 open-file limit, an accept
// failed, and the mocks spawned after it refused every connection.
impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

impl MockHttpServer {
    pub async fn spawn(
        handler: impl Fn(ParsedRequest) -> HttpScript + Send + Sync + 'static,
    ) -> Self {
        Self::spawn_counted(handler).await
    }

    pub async fn spawn_counted(
        handler: impl Fn(ParsedRequest) -> HttpScript + Send + Sync + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http");
        let addr = listener.local_addr().expect("addr");
        let handler = Arc::new(handler);
        let requests = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let requests_task = requests.clone();
        let in_flight_task = in_flight.clone();
        let join = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = handler.clone();
                let requests = requests_task.clone();
                let in_flight = in_flight_task.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let n = match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    if is_port_probe(&buf[..n]) {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        return;
                    }
                    in_flight.fetch_add(1, Ordering::SeqCst);
                    let _guard = ConnGuard(in_flight);
                    requests.fetch_add(1, Ordering::SeqCst);
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    let mut lines = raw.split("\r\n");
                    let request_line = lines.next().unwrap_or("");
                    let mut parts = request_line.split_whitespace();
                    let method = parts.next().unwrap_or("").to_owned();
                    let target = parts.next().unwrap_or("/");
                    let (path, query) = target.split_once('?').unwrap_or((target, ""));
                    let (path, query) = (path.to_owned(), query.to_owned());
                    let headers = lines
                        .by_ref()
                        .take_while(|line| !line.is_empty())
                        .filter_map(|line| line.split_once(':'))
                        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
                        .collect();
                    let body = buf[..n]
                        .windows(4)
                        .position(|window| window == b"\r\n\r\n")
                        .map(|index| buf[index + 4..n].to_vec())
                        .unwrap_or_default();
                    match handler(ParsedRequest {
                        method,
                        path,
                        query,
                        headers,
                        body,
                    }) {
                        HttpScript::NotFound => {
                            let _ = stream
                                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                                .await;
                        }
                        HttpScript::NeverRespond { stall } => {
                            let mut peek = [0u8; 1];
                            tokio::select! {
                                _ = tokio::time::sleep(stall) => {}
                                _ = stream.read(&mut peek) => {}
                            }
                        }
                        HttpScript::Json { status, body } => {
                            let head = format!(
                                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.write_all(&body).await;
                        }
                        HttpScript::RawAfter {
                            delay,
                            status,
                            headers,
                            body,
                        } => {
                            tokio::time::sleep(delay).await;
                            let mut head = format!("HTTP/1.1 {status} OK\r\n");
                            for (k, v) in headers {
                                head.push_str(&format!("{k}: {v}\r\n"));
                            }
                            head.push_str("Connection: close\r\n\r\n");
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.write_all(&body).await;
                        }
                        HttpScript::RawLingering {
                            status,
                            headers,
                            body,
                        } => {
                            let mut head = format!("HTTP/1.1 {status} OK\r\n");
                            for (k, v) in headers {
                                head.push_str(&format!("{k}: {v}\r\n"));
                            }
                            head.push_str("Connection: close\r\n\r\n");
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.write_all(&body).await;
                            let _ = stream.shutdown().await;
                            let mut sink = vec![0u8; 64 * 1024];
                            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                                while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
                            })
                            .await;
                        }
                        HttpScript::Raw {
                            status,
                            headers,
                            body,
                        } => {
                            let mut head = format!("HTTP/1.1 {status} OK\r\n");
                            for (k, v) in headers {
                                head.push_str(&format!("{k}: {v}\r\n"));
                            }
                            head.push_str("Connection: close\r\n\r\n");
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.write_all(&body).await;
                        }
                        HttpScript::DelayedHeadersThenStall {
                            delay,
                            status,
                            headers,
                            stall,
                        } => {
                            tokio::time::sleep(delay).await;
                            let mut head = format!("HTTP/1.1 {status} OK\r\n");
                            for (k, v) in headers {
                                head.push_str(&format!("{k}: {v}\r\n"));
                            }
                            head.push_str("\r\n");
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.flush().await;
                            let mut peek = [0u8; 1];
                            tokio::select! {
                                _ = tokio::time::sleep(stall) => {}
                                _ = stream.read(&mut peek) => {}
                            }
                        }
                        HttpScript::HeadersThenStall {
                            status,
                            headers,
                            stall,
                        } => {
                            let mut head = format!("HTTP/1.1 {status} OK\r\n");
                            for (k, v) in headers {
                                head.push_str(&format!("{k}: {v}\r\n"));
                            }
                            head.push_str("\r\n");
                            let _ = stream.write_all(head.as_bytes()).await;
                            let _ = stream.flush().await;
                            // Exit early when the client aborts (E6 cancel-orphan).
                            let mut peek = [0u8; 1];
                            tokio::select! {
                                _ = tokio::time::sleep(stall) => {}
                                _ = stream.read(&mut peek) => {}
                            }
                        }
                        HttpScript::ChunkedBody {
                            status,
                            total_bytes,
                            chunk_size,
                        } => {
                            let head = format!(
                                "HTTP/1.1 {status} OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                            );
                            let _ = stream.write_all(head.as_bytes()).await;
                            let mut sent = 0usize;
                            while sent < total_bytes {
                                let n = (total_bytes - sent).min(chunk_size.max(1));
                                let chunk = vec![b'x'; n];
                                let header = format!("{n:x}\r\n");
                                if stream.write_all(header.as_bytes()).await.is_err() {
                                    break;
                                }
                                if stream.write_all(&chunk).await.is_err() {
                                    break;
                                }
                                if stream.write_all(b"\r\n").await.is_err() {
                                    break;
                                }
                                sent += n;
                            }
                            let _ = stream.write_all(b"0\r\n\r\n").await;
                        }
                        HttpScript::SlowDrip {
                            status,
                            headers,
                            chunks,
                            inter_chunk_delay,
                        } => {
                            let total_bytes = chunks.iter().map(Vec::len).sum::<usize>();
                            let mut head = format!("HTTP/1.1 {status} OK\r\n");
                            for (k, v) in headers {
                                head.push_str(&format!("{k}: {v}\r\n"));
                            }
                            head.push_str(&format!(
                                "Content-Length: {total_bytes}\r\nConnection: close\r\n\r\n"
                            ));
                            if stream.write_all(head.as_bytes()).await.is_err() {
                                return;
                            }
                            for chunk in chunks {
                                if stream.write_all(&chunk).await.is_err() {
                                    break;
                                }
                                let _ = stream.flush().await;
                                tokio::time::sleep(inter_chunk_delay).await;
                            }
                        }
                    }
                });
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            requests,
            in_flight,
            accept: join,
        }
    }

    pub fn base_url(&self) -> String {
        self.base_url.clone()
    }
}

pub struct MockWsServer {
    addr: String,
    pub connects: Arc<AtomicUsize>,
    #[allow(dead_code)]
    pub active: Arc<AtomicUsize>,
    _join: tokio::task::JoinHandle<()>,
}

impl MockWsServer {
    pub fn ws_url(&self) -> String {
        format!("ws://{}/connection/websocket", self.addr)
    }

    pub async fn spawn_hang_after_accept() -> Self {
        Self::spawn_hang_after_accept_counted(Arc::new(AtomicUsize::new(0))).await
    }

    pub async fn spawn_hang_after_accept_counted(active: Arc<AtomicUsize>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let addr = listener.local_addr().expect("addr").to_string();
        let connects = Arc::new(AtomicUsize::new(0));
        let connects_task = connects.clone();
        let active_task = active.clone();
        let join = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let active = active_task.clone();
                let connects = connects_task.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = accept_protobuf_ws(stream).await else {
                        return;
                    };
                    connects.fetch_add(1, Ordering::SeqCst);
                    active.fetch_add(1, Ordering::SeqCst);
                    let _guard = ConnGuard(active);
                    while let Some(Ok(_)) = ws.next().await {}
                });
            }
        });
        Self {
            addr,
            connects,
            active,
            _join: join,
        }
    }

    pub async fn spawn_centrifugo_public(active: Arc<AtomicUsize>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let addr = listener.local_addr().expect("addr").to_string();
        let connects = Arc::new(AtomicUsize::new(0));
        let connects_task = connects.clone();
        let active_task = active.clone();
        let join = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let active = active_task.clone();
                let connects = connects_task.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = accept_protobuf_ws(stream).await else {
                        return;
                    };
                    connects.fetch_add(1, Ordering::SeqCst);
                    active.fetch_add(1, Ordering::SeqCst);
                    let _guard = ConnGuard(active);
                    let mut replies = 0u8;
                    while let Some(msg) = ws.next().await {
                        let Ok(msg) = msg else { break };
                        match msg {
                            Message::Binary(_) if replies < 2 => {
                                replies += 1;
                                let id = u32::from(replies);
                                let _ = ws
                                    .send(Message::Binary(centrifugo_ok_reply(id).into()))
                                    .await;
                            }
                            Message::Ping(p) => {
                                let _ = ws.send(Message::Pong(p)).await;
                            }
                            Message::Close(_) => break,
                            _ => {}
                        }
                    }
                });
            }
        });
        Self {
            addr,
            connects,
            active,
            _join: join,
        }
    }

    /// Accept connect+subscribe, then send one Centrifugo publication.
    pub async fn spawn_centrifugo_publication_after_handshake(
        active: Arc<AtomicUsize>,
        payload: Vec<u8>,
    ) -> Self {
        Self::spawn_centrifugo_publications_after_handshake(active, vec![payload]).await
    }

    /// Accept connect+subscribe, then send each payload as a publication, in order.
    pub async fn spawn_centrifugo_publications_after_handshake(
        active: Arc<AtomicUsize>,
        payloads: Vec<Vec<u8>>,
    ) -> Self {
        Self::spawn_centrifugo_publications_after_delay(active, payloads, Duration::ZERO).await
    }

    /// Accept connect+subscribe, wait `delay`, then send each payload as a
    /// publication, in order.
    pub async fn spawn_centrifugo_publications_after_delay(
        active: Arc<AtomicUsize>,
        payloads: Vec<Vec<u8>>,
        delay: Duration,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let addr = listener.local_addr().expect("addr").to_string();
        let connects = Arc::new(AtomicUsize::new(0));
        let connects_task = connects.clone();
        let active_task = active.clone();
        let join = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let active = active_task.clone();
                let connects = connects_task.clone();
                let payloads = payloads.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = accept_protobuf_ws(stream).await else {
                        return;
                    };
                    connects.fetch_add(1, Ordering::SeqCst);
                    active.fetch_add(1, Ordering::SeqCst);
                    let _guard = ConnGuard(active);
                    let mut replies = 0u8;
                    while let Some(msg) = ws.next().await {
                        let Ok(msg) = msg else { break };
                        if let Message::Binary(_) = msg
                            && replies < 2
                        {
                            replies += 1;
                            let _ = ws
                                .send(Message::Binary(
                                    centrifugo_ok_reply(u32::from(replies)).into(),
                                ))
                                .await;
                            if replies == 2 {
                                tokio::time::sleep(delay).await;
                                for payload in &payloads {
                                    let _ = ws
                                        .send(Message::Binary(
                                            centrifugo_publication(payload).into(),
                                        ))
                                        .await;
                                }
                            }
                        }
                    }
                });
            }
        });
        Self {
            addr,
            connects,
            active,
            _join: join,
        }
    }

    /// Accept connect+subscribe, then flood identical publications.
    pub async fn spawn_centrifugo_publication_flood_after_handshake(
        active: Arc<AtomicUsize>,
        payload: Vec<u8>,
        count: usize,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let addr = listener.local_addr().expect("addr").to_string();
        let connects = Arc::new(AtomicUsize::new(0));
        let connects_task = connects.clone();
        let active_task = active.clone();
        let join = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let active = active_task.clone();
                let connects = connects_task.clone();
                let payload = payload.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = accept_protobuf_ws(stream).await else {
                        return;
                    };
                    connects.fetch_add(1, Ordering::SeqCst);
                    active.fetch_add(1, Ordering::SeqCst);
                    let _guard = ConnGuard(active);
                    let mut replies = 0u8;
                    while let Some(msg) = ws.next().await {
                        let Ok(msg) = msg else { break };
                        if let Message::Binary(_) = msg
                            && replies < 2
                        {
                            replies += 1;
                            let _ = ws
                                .send(Message::Binary(
                                    centrifugo_ok_reply(u32::from(replies)).into(),
                                ))
                                .await;
                            if replies == 2 {
                                // Let snapshot-then-stream finish its initial
                                // snapshot so publications exercise the live
                                // managed output queue rather than coalescing
                                // into the startup buffer.
                                tokio::time::sleep(Duration::from_millis(500)).await;
                                for _ in 0..count {
                                    if ws
                                        .send(Message::Binary(
                                            centrifugo_publication(&payload).into(),
                                        ))
                                        .await
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                });
            }
        });
        Self {
            addr,
            connects,
            active,
            _join: join,
        }
    }

    /// Accept connect+subscribe, then send one binary message of `message_bytes`.
    pub async fn spawn_centrifugo_oversized_after_handshake(
        active: Arc<AtomicUsize>,
        message_bytes: usize,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let addr = listener.local_addr().expect("addr").to_string();
        let connects = Arc::new(AtomicUsize::new(0));
        let connects_task = connects.clone();
        let active_task = active.clone();
        let join = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let active = active_task.clone();
                let connects = connects_task.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = accept_protobuf_ws(stream).await else {
                        return;
                    };
                    connects.fetch_add(1, Ordering::SeqCst);
                    active.fetch_add(1, Ordering::SeqCst);
                    let _guard = ConnGuard(active);
                    let mut replies = 0u8;
                    while let Some(msg) = ws.next().await {
                        let Ok(msg) = msg else { break };
                        if let Message::Binary(_) = msg
                            && replies < 2
                        {
                            replies += 1;
                            let _ = ws
                                .send(Message::Binary(
                                    centrifugo_ok_reply(u32::from(replies)).into(),
                                ))
                                .await;
                            if replies == 2 {
                                let _ = ws
                                    .send(Message::Binary(vec![0; message_bytes].into()))
                                    .await;
                                break;
                            }
                        }
                    }
                });
            }
        });
        Self {
            addr,
            connects,
            active,
            _join: join,
        }
    }

    /// Accept connect+subscribe, then drop the socket so the client reconnects.
    pub async fn spawn_centrifugo_disconnect_after_handshake(active: Arc<AtomicUsize>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let addr = listener.local_addr().expect("addr").to_string();
        let connects = Arc::new(AtomicUsize::new(0));
        let connects_task = connects.clone();
        let active_task = active.clone();
        let join = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let active = active_task.clone();
                let connects = connects_task.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = accept_protobuf_ws(stream).await else {
                        return;
                    };
                    connects.fetch_add(1, Ordering::SeqCst);
                    active.fetch_add(1, Ordering::SeqCst);
                    let _guard = ConnGuard(active);
                    let mut replies = 0u8;
                    while let Some(msg) = ws.next().await {
                        let Ok(msg) = msg else { break };
                        if let Message::Binary(_) = msg
                            && replies < 2
                        {
                            replies += 1;
                            let _ = ws
                                .send(Message::Binary(
                                    centrifugo_ok_reply(u32::from(replies)).into(),
                                ))
                                .await;
                            if replies == 2 {
                                break;
                            }
                        }
                    }
                });
            }
        });
        Self {
            addr,
            connects,
            active,
            _join: join,
        }
    }

    /// Disconnect the first subscribed socket, then keep its replacement idle.
    pub async fn spawn_centrifugo_disconnect_once_then_idle(active: Arc<AtomicUsize>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
        let addr = listener.local_addr().expect("addr").to_string();
        let connects = Arc::new(AtomicUsize::new(0));
        let connects_task = connects.clone();
        let active_task = active.clone();
        let join = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let active = active_task.clone();
                let connects = connects_task.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = accept_protobuf_ws(stream).await else {
                        return;
                    };
                    let connection_index = connects.fetch_add(1, Ordering::SeqCst);
                    active.fetch_add(1, Ordering::SeqCst);
                    let _guard = ConnGuard(active);
                    let mut replies = 0u8;
                    while let Some(msg) = ws.next().await {
                        let Ok(msg) = msg else { break };
                        if let Message::Binary(_) = msg
                            && replies < 2
                        {
                            replies += 1;
                            let _ = ws
                                .send(Message::Binary(
                                    centrifugo_ok_reply(u32::from(replies)).into(),
                                ))
                                .await;
                            if replies == 2 && connection_index == 0 {
                                // Let SnapshotThenStream finish its initial snapshot
                                // before forcing the reconnect under test.
                                tokio::time::sleep(Duration::from_millis(100)).await;
                                break;
                            }
                        }
                    }
                });
            }
        });
        Self {
            addr,
            connects,
            active,
            _join: join,
        }
    }
}

struct ConnGuard(Arc<AtomicUsize>);
impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn accept_protobuf_ws(
    stream: tokio::net::TcpStream,
) -> Result<WebSocketStream<tokio::net::TcpStream>, ()> {
    accept_hdr_async(
        stream,
        #[allow(clippy::result_large_err)]
        |req: &WsRequest<()>, mut response: WsResponse<()>| {
            let proto = req
                .headers()
                .get("Sec-WebSocket-Protocol")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if proto.split(',').any(|p| p.trim() == "centrifuge-protobuf") {
                response.headers_mut().insert(
                    "Sec-WebSocket-Protocol",
                    "centrifuge-protobuf".parse().unwrap(),
                );
            }
            Ok(response)
        },
    )
    .await
    .map_err(|_| ())
}

/// Encode a Centrifugo protobuf Reply with `id` and no error.
pub fn centrifugo_ok_reply(id: u32) -> Vec<u8> {
    let mut message = Vec::new();
    // Field 1 (id), wire type 0 (varint).
    message.push(0x08);
    put_varint(&mut message, u64::from(id));
    length_delimit(message)
}

pub fn centrifugo_publication(payload: &[u8]) -> Vec<u8> {
    let mut publication = Vec::new();
    put_bytes_field(&mut publication, 4, payload);
    let mut push = Vec::new();
    put_bytes_field(&mut push, 4, &publication);
    let mut reply = Vec::new();
    put_bytes_field(&mut reply, 4, &push);
    length_delimit(reply)
}

fn put_bytes_field(buf: &mut Vec<u8>, field: u32, value: &[u8]) {
    put_varint(buf, u64::from((field << 3) | 2));
    put_varint(buf, value.len() as u64);
    buf.extend_from_slice(value);
}

fn put_varint(buf: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        buf.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn length_delimit(message: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    put_varint(&mut out, message.len() as u64);
    out.extend(message);
    out
}

pub fn test_credentials(key_id: &str, private_hex: &str) -> Credentials {
    Credentials::new(key_id, private_hex).expect("test credentials")
}

/// `id` as a public ID of `kind`, as REST writes it (`ord_XpsZERAyJ1Z`).
pub fn pid(kind: polyester::public_id::IdKind, id: u64) -> String {
    polyester::public_id::format_public_id(kind, id).expect("a kind with a number")
}

/// Connect unary protobuf success response (`Content-Type: application/proto`).
pub fn connect_proto_ok<M: BuffaMessage>(msg: &M) -> HttpScript {
    HttpScript::Raw {
        status: 200,
        headers: vec![("Content-Type".into(), "application/proto".into())],
        body: msg.encode_to_bytes().to_vec(),
    }
}

pub const SPOT_CONFIG_PATH: &str = "/marketdata.v1.MarketDataService/GetSpotConfig";
pub const ZIPPER_CONFIG_PATH: &str = "/chain.zipper.v1.ZipperService/GetDepositWithdrawConfig";
pub const GET_ORDER_PATH: &str = "/orders.v1.OrdersReadService/GetOrder";
pub const GET_BALANCES_PATH: &str = "/ledger.read.v1.LedgerReadService/GetBalances";
pub const GET_TRADES_PATH: &str = "/marketdata.v1.MarketDataService/GetTrades";

/// The longest a test waits for something it expects at once, or by a short
/// deadline of its own (a close, a cancel, a request's timeout). A loaded
/// runner never takes this long, and it is a third of the SDK's 30 s
/// Centrifugo read timeout and setup deadline, the soonest anything would end
/// a socket the SDK forgot. Each test makes what it rules out (a stall, a
/// late answer) take an hour, so the guard tells the two apart without timing
/// the runner.
pub const PROMPT: Duration = Duration::from_secs(10);

/// `fut`'s output, failing the test when it does not end within [`PROMPT`].
pub async fn prompt<F: std::future::Future>(what: &str, fut: F) -> F::Output {
    match tokio::time::timeout(PROMPT, fut).await {
        Ok(output) => output,
        Err(_) => panic!("{what}: did not end within {PROMPT:?}"),
    }
}

/// How long a test's server holds what it stalls: far past [`PROMPT`].
pub const STALL: Duration = Duration::from_secs(60 * 60);

pub async fn wait_until(pred: impl FnMut() -> bool, timeout: Duration) {
    if !eventually(pred, timeout).await {
        panic!("condition not met within {timeout:?}");
    }
}

/// Polls `pred` until it holds; false once `timeout` passes without it.
pub async fn eventually(mut pred: impl FnMut() -> bool, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    while !pred() {
        if start.elapsed() > timeout {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// Runs a test's read retries on their own backoff clock: the retry budget
/// counts the backoff waits alone, not how long the runner takes to answer
/// (`polyester::test_util`, under the `test-util` feature CI enables). The
/// waits are still slept. Without the feature the test runs on the real clock.
pub async fn on_backoff_clock<F: std::future::Future>(fut: F) -> F::Output {
    #[cfg(feature = "test-util")]
    {
        polyester::test_util::with_backoff_clock(Box::pin(fut)).await
    }
    #[cfg(not(feature = "test-util"))]
    {
        fut.await
    }
}

/// The backoff waited so far on [`on_backoff_clock`]; `None` off it, and
/// without the `test-util` feature.
pub fn backoff_waited() -> Option<Duration> {
    #[cfg(feature = "test-util")]
    {
        polyester::test_util::backoff_waited()
    }
    #[cfg(not(feature = "test-util"))]
    {
        None
    }
}

/// Runs `fut` with the wall clock an HTTP-date `Retry-After` is counted from
/// fixed at `now`. Needs the `test-util` feature: a test that reads such a
/// date's delay is compiled only with it.
#[cfg(feature = "test-util")]
pub async fn on_wall_clock<F: std::future::Future>(
    now: std::time::SystemTime,
    fut: F,
) -> F::Output {
    polyester::test_util::with_wall_clock(now, Box::pin(fut)).await
}

/// Asserts that a read asked to wait 30 s returned at once instead. On
/// [`on_backoff_clock`] it waited nothing since `before` (read with
/// [`backoff_waited`] before the read), however slow the runner. On the real
/// clock, without the `test-util` feature, it returned within [`PROMPT`] of
/// `started`: a third of the 30 s wait, which no runner's slowness reaches.
pub fn assert_returned_at_once(before: Option<Duration>, started: std::time::Instant, case: &str) {
    match (before, backoff_waited()) {
        (Some(before), Some(now)) => {
            assert_eq!(now - before, Duration::ZERO, "{case}: a backoff wait")
        }
        _ => assert!(
            started.elapsed() < PROMPT,
            "{case}: waited {:?} for a 30 s Retry-After",
            started.elapsed()
        ),
    }
}
