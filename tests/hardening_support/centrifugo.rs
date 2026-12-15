//! A real Centrifugo-shaped socket server and token/list API for tests. Counts
//! only the operation each counter names. A channel can keep a history with a
//! stream position, as a Centrifugo namespace with history and recovery does.

use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;

const WAIT: Duration = Duration::from_secs(10);

/// Per channel, its latest connection; `None` asks it to close.
type Connections = Arc<Mutex<HashMap<String, mpsc::UnboundedSender<Option<Vec<u8>>>>>>;

/// Real Centrifugo-shaped socket server: answers connect and subscribe, then
/// writes frames pushed to the channel's latest connection.
pub struct Centrifugo {
    pub url: String,
    conns: Connections,
    subscribed: Mutex<mpsc::UnboundedReceiver<String>>,
    pub connects: Arc<AtomicUsize>,
    on_subscribed: Arc<Mutex<Option<Vec<u8>>>>,
    silent: Arc<std::sync::atomic::AtomicBool>,
    refuse: Refusals,
    streams: Streams,
    requests: Arc<Mutex<Vec<SubscribeRequest>>>,
    /// The headers of each WebSocket upgrade request, in arrival order.
    pub handshakes: Handshakes,
    task: tokio::task::JoinHandle<()>,
}

/// The headers of each WebSocket upgrade request, in arrival order.
pub type Handshakes = Arc<Mutex<Vec<Vec<(String, String)>>>>;

/// Picks the Centrifugo error code a subscribe to a channel is refused with.
type Refusals = Arc<Mutex<Option<Box<dyn Fn(&str) -> Option<u32> + Send + Sync>>>>;

/// How a channel with history answers a subscribe that asks to recover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// As Centrifugo does: recovered, with every publication after the asked
    /// offset, when the epoch matches and the history still holds them all.
    Normal,
    /// The history expired: never recovered.
    Expired,
    /// Like `Normal`, but also returns this many publications at or before
    /// the asked offset, ones the client delivered already.
    Overlap(u64),
    /// Like `Normal`, but leaves out the last this many missed publications,
    /// as a publication filter does, while the result's offset still covers
    /// them.
    Filtered(u64),
    /// Like `Normal`, but never compares epochs: it answers recovered from a
    /// stream of another epoch.
    IgnoreEpoch,
    /// Not recovered, yet returns the publications it has after the asked
    /// offset, as Centrifugo does when it cannot cover the whole gap.
    ExpiredWithPublications,
}

/// One channel's stream: its epoch, top offset and history.
struct Stream {
    epoch: String,
    top: u64,
    history: Vec<(u64, Vec<u8>)>,
    recovery: Recovery,
}

/// What one subscribe command asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubscribeRequest {
    pub channel: String,
    pub recover: bool,
    pub epoch: String,
    pub offset: u64,
}

type Streams = Arc<Mutex<HashMap<String, Stream>>>;

impl Drop for Centrifugo {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn channel_in(command: &[u8]) -> String {
    let find = |needle: &[u8]| command.windows(needle.len()).position(|w| w == needle);
    let start = [find(b"private:"), find(b"public:")]
        .into_iter()
        .flatten()
        .min()
        .expect("subscribe command names a channel");
    let len = usize::from(command[start - 1]);
    String::from_utf8_lossy(&command[start..start + len]).into_owned()
}

impl Centrifugo {
    pub async fn spawn() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let conns: Connections = Arc::default();
        let connects = Arc::new(AtomicUsize::new(0));
        let (subscribed_tx, subscribed) = mpsc::unbounded_channel();
        let accept_conns = conns.clone();
        let accept_connects = connects.clone();
        let on_subscribed: Arc<Mutex<Option<Vec<u8>>>> = Arc::default();
        let accept_hook = on_subscribed.clone();
        let silent = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let accept_silent = silent.clone();
        let refuse: Refusals = Arc::default();
        let accept_refuse = refuse.clone();
        let streams: Streams = Arc::default();
        let accept_streams = streams.clone();
        let requests: Arc<Mutex<Vec<SubscribeRequest>>> = Arc::default();
        let accept_requests = requests.clone();
        let handshakes: Handshakes = Arc::default();
        let accept_handshakes = handshakes.clone();
        let task = tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let conns = accept_conns.clone();
                let subscribed = subscribed_tx.clone();
                let connects = accept_connects.clone();
                let on_subscribed = accept_hook.clone();
                let silent = accept_silent.clone();
                let refuse = accept_refuse.clone();
                let streams = accept_streams.clone();
                let requests = accept_requests.clone();
                let handshakes = accept_handshakes.clone();
                tokio::spawn(async move {
                    let accepted = tokio_tungstenite::accept_hdr_async(
                        socket,
                        |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                         mut response: tokio_tungstenite::tungstenite::handshake::server::Response| {
                            handshakes.lock().unwrap().push(
                                request
                                    .headers()
                                    .iter()
                                    .map(|(k, v)| {
                                        (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned())
                                    })
                                    .collect(),
                            );
                            response.headers_mut().insert(
                                "sec-websocket-protocol",
                                "centrifuge-protobuf".parse().unwrap(),
                            );
                            Ok(response)
                        },
                    )
                    .await;
                    let Ok(mut ws) = accepted else { return };
                    connects.fetch_add(1, Ordering::SeqCst);
                    if silent.load(Ordering::SeqCst) {
                        while let Some(Ok(_)) = ws.next().await {}
                        return;
                    }
                    let mut channel = String::new();
                    let (tx, mut rx) = mpsc::unbounded_channel::<Option<Vec<u8>>>();
                    for id in 1..=2u32 {
                        let Some(Ok(command)) = ws.next().await else {
                            return;
                        };
                        let mut reply = centrifugo_ok_reply(id);
                        if id == 2 {
                            let command = command.into_data();
                            channel = channel_in(&command);
                            let refused = refuse.lock().unwrap().as_ref().and_then(|f| f(&channel));
                            if let Some(code) = refused {
                                let _ = ws
                                    .send(WsMessage::Binary(
                                        centrifugo_error_reply(id, code).into(),
                                    ))
                                    .await;
                                while let Some(Ok(_)) = ws.next().await {}
                                return;
                            }
                            let request = subscribe_request(&command);
                            requests.lock().unwrap().push(request.clone());
                            // Answer from the history and go live in one step,
                            // so a publication is either answered or pushed.
                            let streams = streams.lock().unwrap();
                            if let Some(stream) = streams.get(&channel) {
                                reply = subscribe_reply(id, stream, &request);
                            }
                            conns.lock().unwrap().insert(channel.clone(), tx.clone());
                        }
                        if ws.send(WsMessage::Binary(reply.into())).await.is_err() {
                            return;
                        }
                    }
                    if let Some(frame) = on_subscribed.lock().unwrap().clone() {
                        let _ = tx.send(Some(frame));
                    }
                    let _ = subscribed.send(channel);
                    loop {
                        tokio::select! {
                            frame = rx.recv() => match frame {
                                Some(Some(frame)) => {
                                    if ws.send(WsMessage::Binary(frame.into())).await.is_err() {
                                        return;
                                    }
                                }
                                // A drop request closes this connection.
                                Some(None) | None => {
                                    let _ = ws.close(None).await;
                                    return;
                                }
                            },
                            message = ws.next() => match message {
                                Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => return,
                                Some(Ok(_)) => {}
                            },
                        }
                    }
                });
            }
        });
        Self {
            url,
            conns,
            subscribed: Mutex::new(subscribed),
            connects,
            on_subscribed,
            silent,
            refuse,
            streams,
            requests,
            handshakes,
            task,
        }
    }

    /// `channel` keeps a history from now on, with a stream at `epoch`: its
    /// subscribe results carry the stream position, and a subscribe asking
    /// to recover is answered by `recovery`.
    pub fn keep_history(&self, channel: &str, epoch: &str, recovery: Recovery) {
        self.streams.lock().unwrap().insert(
            channel.to_owned(),
            Stream {
                epoch: epoch.to_owned(),
                top: 0,
                history: Vec::new(),
                recovery,
            },
        );
    }

    /// Restarts `channel`'s stream with a new epoch and an empty history, as
    /// Centrifugo does when it loses the stream.
    pub fn restart_stream(&self, channel: &str, epoch: &str) {
        let mut streams = self.streams.lock().unwrap();
        let stream = streams.get_mut(channel).expect("channel keeps history");
        stream.epoch = epoch.to_owned();
        stream.top = 0;
        stream.history.clear();
    }

    /// Publishes `payload` on `channel`'s stream: it goes into the history at
    /// the next offset and to the channel's live connection, if any. Returns
    /// its offset.
    pub fn publish(&self, channel: &str, payload: &[u8]) -> u64 {
        let mut streams = self.streams.lock().unwrap();
        let stream = streams.get_mut(channel).expect("channel keeps history");
        stream.top += 1;
        let offset = stream.top;
        stream.history.push((offset, payload.to_vec()));
        if let Some(conn) = self.conns.lock().unwrap().get(channel) {
            let _ = conn.send(Some(centrifugo_publication_at(payload, offset)));
        }
        offset
    }

    /// Pushes the publication at `offset` of `channel`'s history to its live
    /// connection again, as a duplicate.
    pub fn republish(&self, channel: &str, offset: u64) {
        let streams = self.streams.lock().unwrap();
        let stream = streams.get(channel).expect("channel keeps history");
        let (_, payload) = stream
            .history
            .iter()
            .find(|(at, _)| *at == offset)
            .expect("offset in history");
        self.push(channel, centrifugo_publication_at(payload, offset));
    }

    /// Every subscribe command so far, in arrival order.
    pub fn subscribe_requests(&self) -> Vec<SubscribeRequest> {
        self.requests.lock().unwrap().clone()
    }

    /// Refuses every later subscribe for which `code_for` names a code, with
    /// a Centrifugo error reply of that code.
    pub fn refuse_subscribes(
        &self,
        code_for: impl Fn(&str) -> Option<u32> + Send + Sync + 'static,
    ) {
        *self.refuse.lock().unwrap() = Some(Box::new(code_for));
    }

    /// Later connections are accepted but never confirmed.
    pub fn stop_confirming(&self) {
        self.silent.store(true, Ordering::SeqCst);
    }

    /// Writes `frame` right after every subscribe from now on.
    pub fn after_subscribe(&self, frame: Vec<u8>) {
        *self.on_subscribed.lock().unwrap() = Some(frame);
    }

    pub async fn await_subscribed(&self, channel: &str) {
        let mut rx = std::mem::replace(
            &mut *self.subscribed.lock().unwrap(),
            mpsc::unbounded_channel().1,
        );
        let found = tokio::time::timeout(WAIT, async {
            while let Some(got) = rx.recv().await {
                if got == channel {
                    return true;
                }
            }
            false
        })
        .await;
        *self.subscribed.lock().unwrap() = rx;
        assert!(matches!(found, Ok(true)), "{channel} was not subscribed");
    }

    /// Waits for `count` subscribes on any channel, in any order.
    pub async fn await_subscribes(&self, count: usize) {
        let mut rx = std::mem::replace(
            &mut *self.subscribed.lock().unwrap(),
            mpsc::unbounded_channel().1,
        );
        let mut seen = 0;
        let finished = tokio::time::timeout(3 * WAIT, async {
            while seen < count && rx.recv().await.is_some() {
                seen += 1;
            }
        })
        .await;
        *self.subscribed.lock().unwrap() = rx;
        assert!(
            finished.is_ok(),
            "only {seen} of {count} subscribes arrived"
        );
    }

    pub fn push(&self, channel: &str, frame: Vec<u8>) {
        self.conns
            .lock()
            .unwrap()
            .get(channel)
            .expect("channel connected")
            .send(Some(frame))
            .unwrap();
    }

    /// Like [`Self::push`], for a channel that may have no live connection.
    pub fn try_push(&self, channel: &str, frame: Vec<u8>) -> bool {
        self.conns
            .lock()
            .unwrap()
            .get(channel)
            .is_some_and(|conn| conn.send(Some(frame)).is_ok())
    }

    pub fn drop_connection(&self, channel: &str) {
        self.conns
            .lock()
            .unwrap()
            .get(channel)
            .expect("channel connected")
            .send(None)
            .unwrap();
    }
}

fn put_varint(buf: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        buf.push(if value == 0 { byte } else { byte | 0x80 });
        if value == 0 {
            return;
        }
    }
}

fn put_field(buf: &mut Vec<u8>, field: u64, payload: &[u8]) {
    put_varint(buf, (field << 3) | 2);
    put_varint(buf, payload.len() as u64);
    buf.extend_from_slice(payload);
}

/// `Reply.push { channel = 2, unsubscribe = 7 { code = 2, reason = 3 } }`.
pub fn unsubscribe_frame(channel: &str, code: u64, reason: &str) -> Vec<u8> {
    let mut body = Vec::new();
    put_varint(&mut body, 2 << 3);
    put_varint(&mut body, code);
    put_field(&mut body, 3, reason.as_bytes());
    let mut push = Vec::new();
    put_field(&mut push, 2, channel.as_bytes());
    put_field(&mut push, 7, &body);
    let mut reply = Vec::new();
    put_field(&mut reply, 4, &push);
    let mut frame = Vec::new();
    put_varint(&mut frame, reply.len() as u64);
    frame.extend_from_slice(&reply);
    frame
}

/// `Reply { id, error = 2 { code = 1, message = 2 } }`.
pub fn centrifugo_error_reply(id: u32, code: u32) -> Vec<u8> {
    let mut error = Vec::new();
    put_varint(&mut error, 1 << 3);
    put_varint(&mut error, u64::from(code));
    put_field(&mut error, 2, b"bad request");
    let mut reply = Vec::new();
    put_varint(&mut reply, 1 << 3);
    put_varint(&mut reply, u64::from(id));
    put_field(&mut reply, 2, &error);
    let mut frame = Vec::new();
    put_varint(&mut frame, reply.len() as u64);
    frame.extend_from_slice(&reply);
    frame
}

/// `Reply { id }`.
pub fn centrifugo_ok_reply(id: u32) -> Vec<u8> {
    let mut reply = Vec::new();
    put_varint(&mut reply, 1 << 3);
    put_varint(&mut reply, u64::from(id));
    let mut frame = Vec::new();
    put_varint(&mut frame, reply.len() as u64);
    frame.extend_from_slice(&reply);
    frame
}

/// Parses `Command { subscribe = 5 { channel = 1, recover = 3, epoch = 6,
/// offset = 7 } }` from a length-delimited command frame.
fn subscribe_request(frame: &[u8]) -> SubscribeRequest {
    fn varint(bytes: &[u8], at: &mut usize) -> u64 {
        let mut value = 0;
        let mut shift = 0;
        loop {
            let byte = bytes[*at];
            *at += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return value;
            }
            shift += 7;
        }
    }
    /// The fields of one message: (number, varint value or bytes).
    fn fields(bytes: &[u8]) -> Vec<(u64, u64, &[u8])> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            let key = varint(bytes, &mut at);
            match key & 7 {
                0 => out.push((key >> 3, varint(bytes, &mut at), &[][..])),
                2 => {
                    let len = varint(bytes, &mut at) as usize;
                    out.push((key >> 3, 0, &bytes[at..at + len]));
                    at += len;
                }
                wire => panic!("unexpected wire type {wire}"),
            }
        }
        out
    }
    let mut at = 0;
    let len = varint(frame, &mut at) as usize;
    let command = &frame[at..at + len];
    let mut request = SubscribeRequest::default();
    for (field, _, body) in fields(command) {
        if field != 5 {
            continue;
        }
        for (field, value, bytes) in fields(body) {
            match field {
                1 => request.channel = String::from_utf8_lossy(bytes).into_owned(),
                3 => request.recover = value != 0,
                6 => request.epoch = String::from_utf8_lossy(bytes).into_owned(),
                7 => request.offset = value,
                _ => {}
            }
        }
    }
    request
}

/// `Reply { id, subscribe = 6 { recoverable = 3, epoch = 6, publications = 7,
/// recovered = 8, offset = 9, positioned = 10, was_recovering = 12 } }`.
fn subscribe_reply(id: u32, stream: &Stream, request: &SubscribeRequest) -> Vec<u8> {
    let mut result = Vec::new();
    put_varint(&mut result, 3 << 3);
    put_varint(&mut result, 1);
    put_field(&mut result, 6, stream.epoch.as_bytes());
    if request.recover {
        let from = match stream.recovery {
            Recovery::Overlap(extra) => request.offset.saturating_sub(extra),
            _ => request.offset,
        };
        let missed: Vec<_> = stream
            .history
            .iter()
            .filter(|(offset, _)| *offset > from)
            .collect();
        // Every offset after the asked one is still in the history.
        let complete = missed.len() as u64 + from == stream.top;
        let same_epoch = request.epoch == stream.epoch || stream.recovery == Recovery::IgnoreEpoch;
        let recovered = !matches!(
            stream.recovery,
            Recovery::Expired | Recovery::ExpiredWithPublications
        ) && same_epoch
            && complete;
        let returned = match stream.recovery {
            Recovery::Filtered(left_out) => {
                &missed[..missed.len().saturating_sub(left_out as usize)]
            }
            _ => &missed[..],
        };
        if recovered || stream.recovery == Recovery::ExpiredWithPublications {
            for (offset, payload) in returned {
                put_field(&mut result, 7, &publication(payload, *offset));
            }
        }
        if recovered {
            put_varint(&mut result, 8 << 3);
            put_varint(&mut result, 1);
        }
    }
    put_varint(&mut result, 9 << 3);
    put_varint(&mut result, stream.top);
    put_varint(&mut result, 10 << 3);
    put_varint(&mut result, 1);
    if request.recover {
        put_varint(&mut result, 12 << 3);
        put_varint(&mut result, 1);
    }
    let mut reply = Vec::new();
    put_varint(&mut reply, 1 << 3);
    put_varint(&mut reply, u64::from(id));
    put_field(&mut reply, 6, &result);
    let mut frame = Vec::new();
    put_varint(&mut frame, reply.len() as u64);
    frame.extend_from_slice(&reply);
    frame
}

/// `Publication { data = 4, offset = 6 }`.
fn publication(payload: &[u8], offset: u64) -> Vec<u8> {
    let mut publication = Vec::new();
    put_field(&mut publication, 4, payload);
    if offset != 0 {
        put_varint(&mut publication, 6 << 3);
        put_varint(&mut publication, offset);
    }
    publication
}

/// `Reply.push.pub` with `data` and its stream `offset`.
pub fn centrifugo_publication_at(payload: &[u8], offset: u64) -> Vec<u8> {
    let mut push = Vec::new();
    put_field(&mut push, 4, &publication(payload, offset));
    let mut reply = Vec::new();
    put_field(&mut reply, 4, &push);
    let mut frame = Vec::new();
    put_varint(&mut frame, reply.len() as u64);
    frame.extend_from_slice(&reply);
    frame
}

/// `Reply.push.pub.data`.
pub fn centrifugo_publication(payload: &[u8]) -> Vec<u8> {
    let mut publication = Vec::new();
    put_field(&mut publication, 4, payload);
    let mut push = Vec::new();
    put_field(&mut push, 4, &publication);
    let mut reply = Vec::new();
    put_field(&mut reply, 4, &push);
    let mut frame = Vec::new();
    put_varint(&mut frame, reply.len() as u64);
    frame.extend_from_slice(&reply);
    frame
}

type Responder = dyn Fn(&str) -> (u16, String) + Send + Sync;

/// Local HTTP API answering by path, counting requests per path.
pub struct ApiMock {
    pub url: String,
    counts: Arc<Mutex<HashMap<String, usize>>>,
    respond: Arc<Mutex<Arc<Responder>>>,
    /// While it holds a path, requests to that path wait without blocking a worker.
    held: tokio::sync::watch::Sender<Option<String>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for ApiMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl ApiMock {
    pub async fn spawn(respond: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) -> Self {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let counts: Arc<Mutex<HashMap<String, usize>>> = Arc::default();
        let responder: Arc<Responder> = Arc::new(respond);
        let respond = Arc::new(Mutex::new(responder));
        let task_counts = counts.clone();
        let task_respond = respond.clone();
        let (held, held_rx) = tokio::sync::watch::channel(None::<String>);
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let counts = task_counts.clone();
                let respond = task_respond.clone();
                let mut held = held_rx.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let raw = String::from_utf8_lossy(&buf[..n]);
                    let mut request_line = raw.lines().next().unwrap_or("").split_whitespace();
                    let method = request_line.next().unwrap_or("");
                    let target = request_line.next().unwrap_or("/");
                    let path = target.split('?').next().unwrap_or(target).to_owned();
                    let (status, body) = if method == "GET" {
                        *counts.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
                        let _ = held
                            .wait_for(|hold| hold.as_deref() != Some(path.as_str()))
                            .await;
                        let responder = respond.lock().unwrap().clone();
                        responder(&path)
                    } else {
                        (404, String::new())
                    };
                    let response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        Self {
            url,
            counts,
            respond,
            held,
            task,
        }
    }

    /// Holds later and waiting requests to `path` until [`Self::release`].
    pub fn hold(&self, path: &str) {
        self.held.send_replace(Some(path.to_owned()));
    }

    pub fn release(&self) {
        self.held.send_replace(None);
    }

    pub fn set_respond(&self, respond: impl Fn(&str) -> (u16, String) + Send + Sync + 'static) {
        *self.respond.lock().unwrap() = Arc::new(respond);
    }

    pub fn count(&self, path: &str) -> usize {
        self.counts.lock().unwrap().get(path).copied().unwrap_or(0)
    }
}
