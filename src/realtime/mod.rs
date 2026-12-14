//! Realtime clients: Centrifugo channels and the private WebSocket order stream.

mod auth;
#[cfg(test)]
mod capacity_tests;
#[cfg(feature = "privatews")]
mod private_orders;
mod protocol;
mod renewal;
#[cfg(test)]
mod renewal_tests;
mod resubscribe;
mod snapshot_then_stream;

#[cfg(feature = "privatews")]
#[cfg_attr(docsrs, doc(cfg(feature = "privatews")))]
pub use private_orders::{PRIVATE_WS_PATH, PRIVATE_WS_SUBPROTOCOL, PrivateOrdersSubscription};
pub use snapshot_then_stream::{SnapshotErrorFn, SnapshotThenStream, SnapshotThenStreamConfig};

use crate::auth::Credentials;
use crate::errors::{Error, Result, SubscriptionEndReason};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use getrandom::SysRng;
use rand_core::{Rng, UnwrapErr};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Duration, timeout};
use tokio_tungstenite::{
    connect_async_tls_with_config,
    tungstenite::{
        self, Message,
        client::IntoClientRequest,
        http::{HeaderValue, header::SEC_WEBSOCKET_PROTOCOL},
        protocol::WebSocketConfig,
    },
};

const WS_PATH: &str = "/connection/websocket";
const DEFAULT_QUEUE: usize = 1000;
const CENTRIFUGO_READ_TIMEOUT: Duration = Duration::from_secs(30);
const RECONNECT_INITIAL_CAP: Duration = Duration::from_millis(500);
const RECONNECT_MAX_CAP: Duration = Duration::from_secs(30);
const CENTRIFUGO_PROTOBUF_SUBPROTOCOL: &str = "centrifuge-protobuf";
/// Bounds connecting, both tokens and both confirmations together. Pings keep a
/// connection alive without answering, so a timeout between frames cannot.
const CENTRIFUGO_SETUP_DEADLINE: Duration = Duration::from_secs(30);

type ErrorCallback = Arc<dyn Fn(Error) + Send + Sync>;

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
pub(crate) type WsSink = Pin<Box<dyn Sink<Message, Error = tungstenite::Error> + Send>>;
pub(crate) type WsStream =
    Pin<Box<dyn Stream<Item = std::result::Result<Message, tungstenite::Error>> + Send>>;

/// Tokens and sockets for a realtime connection: the live API in production,
/// an in-process fake server in tests.
pub(crate) trait Transport: Send + Sync + 'static {
    fn connect_token(&self) -> BoxFuture<Result<String>>;
    fn subscribe_token(&self, channel: String) -> BoxFuture<Result<String>>;
    fn open(&self) -> BoxFuture<Result<(WsSink, WsStream)>>;

    /// The REST list of the sub-accounts the key can access, as its JSON
    /// body: what decides whether a subscription the server ended resumes.
    fn list_subaccounts(&self) -> BoxFuture<Result<bytes::Bytes>>;
}

/// The REST list of the sub-accounts `credentials` can access, as its JSON
/// body, from the API at `api_url`.
pub(crate) async fn fetch_subaccount_list(
    credentials: Credentials,
    api_url: String,
    timeout: Duration,
    allow_insecure_http: bool,
    update_warning: bool,
) -> Result<bytes::Bytes> {
    crate::transport::validate_http_url(&api_url, allow_insecure_http)?;
    let url = format!("{}/v1/auth/subaccounts", api_url.trim_end_matches('/'));
    auth::signed_get(
        &credentials,
        &url,
        resubscribe::SUBACCOUNTS_LIST_LABEL,
        resubscribe::MAX_SUBACCOUNT_LIST_BYTES,
        timeout,
        allow_insecure_http,
        update_warning,
    )
    .await
}

/// Centrifugo's WebSocket, with tokens from the API's realtime token endpoints.
struct CentrifugoTransport {
    /// The configured WebSocket URL, and the endpoint it names.
    ws_url: String,
    url: String,
    api_url: String,
    credentials: Option<Credentials>,
    timeout: Duration,
    allow_insecure_http: bool,
    /// Whether answers may log the update warning.
    update_warning: bool,
}

impl CentrifugoTransport {
    fn credentials(&self) -> Result<Credentials> {
        self.credentials
            .clone()
            .ok_or_else(|| Error::auth("private channel requires credentials"))
    }
}

impl Transport for CentrifugoTransport {
    fn connect_token(&self) -> BoxFuture<Result<String>> {
        let credentials = self.credentials();
        let api_url = self.api_url.clone();
        let (timeout, insecure) = (self.timeout, self.allow_insecure_http);
        let warn = self.update_warning;
        Box::pin(async move {
            auth::fetch_connection_token(&credentials?, &api_url, timeout, insecure, warn).await
        })
    }

    fn subscribe_token(&self, channel: String) -> BoxFuture<Result<String>> {
        let credentials = self.credentials();
        let api_url = self.api_url.clone();
        let (timeout, insecure) = (self.timeout, self.allow_insecure_http);
        let warn = self.update_warning;
        Box::pin(async move {
            auth::fetch_subscription_token(
                &credentials?,
                &api_url,
                &channel,
                timeout,
                insecure,
                warn,
            )
            .await
        })
    }

    fn list_subaccounts(&self) -> BoxFuture<Result<bytes::Bytes>> {
        let credentials = self.credentials();
        let api_url = self.api_url.clone();
        let (timeout, insecure) = (self.timeout, self.allow_insecure_http);
        let warn = self.update_warning;
        Box::pin(async move {
            fetch_subaccount_list(credentials?, api_url, timeout, insecure, warn).await
        })
    }

    fn open(&self) -> BoxFuture<Result<(WsSink, WsStream)>> {
        let (ws_url, url) = (self.ws_url.clone(), self.url.clone());
        let insecure = self.allow_insecure_http;
        let warn = self.update_warning;
        Box::pin(async move {
            crate::transport::validate_ws_url(&ws_url, insecure)?;
            let mut request = url
                .into_client_request()
                .map_err(|e| Error::realtime(format!("ws request: {e}")))?;
            request.headers_mut().insert(
                SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_static(CENTRIFUGO_PROTOBUF_SUBPROTOCOL),
            );
            crate::user_agent::insert_sdk_header(request.headers_mut());
            let websocket_config = WebSocketConfig::default()
                .max_message_size(Some(MAX_REALTIME_MESSAGE_BYTES))
                .max_frame_size(Some(MAX_REALTIME_MESSAGE_BYTES));
            let connector = crate::tls::websocket_connector(request.uri())?;
            let (ws, response) = timeout(
                CENTRIFUGO_READ_TIMEOUT,
                connect_async_tls_with_config(
                    request,
                    Some(websocket_config),
                    false,
                    Some(connector),
                ),
            )
            .await
            .map_err(|_| Error::realtime("websocket connect timed out".to_owned()))?
            .map_err(|e| {
                note_refused_upgrade(&e, warn);
                upgrade_error(format!("ws connect: {e}"), &e)
            })?;
            crate::update_warning::note(response.headers(), warn);
            if response
                .headers()
                .get(SEC_WEBSOCKET_PROTOCOL)
                .and_then(|value| value.to_str().ok())
                != Some(CENTRIFUGO_PROTOBUF_SUBPROTOCOL)
            {
                return Err(Error::realtime(
                    "server did not negotiate centrifuge-protobuf websocket subprotocol".to_owned(),
                ));
            }
            let (sink, stream) = ws.split();
            Ok((Box::pin(sink) as WsSink, Box::pin(stream) as WsStream))
        })
    }
}

pub(crate) fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn read_unpoisoned<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub(crate) fn write_unpoisoned<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct SubscriptionErrorState {
    /// The error [`TypedSubscription::err`] reports: a terminal one, or a
    /// delivery or renewal error of a live connection.
    last: Option<Error>,
    /// Why the connection last dropped, when the subscription retried it: a
    /// retried error is no error of the stream, so a close while it
    /// reconnects ends cleanly.
    dropped: Option<Error>,
    /// Set when a reconnect was refused for good, by Centrifugo or the token
    /// API, and ended the subscription with `last`.
    refused: bool,
    callback: Option<ErrorCallback>,
}

struct SubscriptionAttempt<'a> {
    stop: &'a mut watch::Receiver<bool>,
    ready: &'a mut Option<oneshot::Sender<Result<()>>>,
    /// The stream position of the last publication delivered, kept across
    /// connections so a resubscribe can recover what it missed.
    position: &'a mut Option<protocol::StreamPosition>,
    /// Whether the consumer was last told the subscription is up: by its
    /// first subscribe or a [`SubscriptionEvent::Resumed`].
    up: &'a mut bool,
    /// Set when the server refused the connect or subscribe for good: an
    /// error neither temporary nor an expired token.
    refused: &'a mut bool,
    error_state: &'a Arc<Mutex<SubscriptionErrorState>>,
    connected: &'a mut Option<tokio::time::Instant>,
}

fn invoke_error_callback(callback: ErrorCallback, err: Error) {
    // A consumer callback must not be able to kill the websocket worker.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(err)));
}

fn record_subscription_error(state: &Arc<Mutex<SubscriptionErrorState>>, err: Error) {
    let callback = {
        let mut state = lock_unpoisoned(state);
        state.last = Some(err.clone());
        state.callback.clone()
    };
    if let Some(callback) = callback {
        invoke_error_callback(callback, err);
    }
}

/// Reports the error a dropped connection the subscription retries ended
/// with: to the callback, and as the drop's cause, but not as the stream's.
fn report_dropped(state: &Arc<Mutex<SubscriptionErrorState>>, err: Error) {
    let callback = {
        let mut state = lock_unpoisoned(state);
        state.dropped = Some(err.clone());
        state.callback.clone()
    };
    if let Some(callback) = callback {
        invoke_error_callback(callback, err);
    }
}

fn clear_subscription_error(state: &Arc<Mutex<SubscriptionErrorState>>) {
    lock_unpoisoned(state).last = None;
}

/// How long a stream waits before its next connection: the backoff's delay,
/// or longer when the answer behind `err`, such as a refused WebSocket
/// upgrade, asked for more with `Retry-After` ([`crate::Error::retry_after`]).
/// The backoff's ceiling applies to the backoff alone: a server's
/// `Retry-After` is waited in full, up to the day a read's retry waits at most.
pub(crate) fn reconnect_wait(backoff: Duration, err: &crate::Error) -> Duration {
    match err.retry_after() {
        Some(seconds) => backoff.max(crate::services::retry_clock::retry_after_wait(seconds)),
        None => backoff,
    }
}

pub(crate) struct ReconnectBackoff {
    failures: u32,
    jitter_state: u64,
}

impl ReconnectBackoff {
    pub(crate) fn new() -> Self {
        Self::with_seed(UnwrapErr(SysRng).next_u64())
    }

    fn with_seed(seed: u64) -> Self {
        Self {
            failures: 0,
            jitter_state: if seed == 0 {
                0x9e37_79b9_7f4a_7c15
            } else {
                seed
            },
        }
    }

    pub(crate) fn reset(&mut self) {
        self.failures = 0;
    }

    pub(crate) fn next_delay(&mut self) -> Duration {
        let multiplier = 1u64 << self.failures.min(16);
        let cap_ms = (RECONNECT_INITIAL_CAP.as_millis() as u64)
            .saturating_mul(multiplier)
            .min(RECONNECT_MAX_CAP.as_millis() as u64);
        self.failures = self.failures.saturating_add(1);

        // Xorshift64 gives each subscription a cheap independent jitter stream
        // after the OS-random seed, avoiding fleet-wide synchronized reconnects.
        self.jitter_state ^= self.jitter_state << 13;
        self.jitter_state ^= self.jitter_state >> 7;
        self.jitter_state ^= self.jitter_state << 17;
        let floor_ms = cap_ms / 2;
        let delay_ms = floor_ms + self.jitter_state % (cap_ms - floor_ms + 1);
        Duration::from_millis(delay_ms)
    }
}

/// Maximum accepted binary Centrifugo WebSocket message and frame size.
///
/// This bounds transport buffering and the subsequent protobuf decoder copy.
pub const MAX_REALTIME_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// Enqueue a publication without blocking. On a full queue, mark the
/// subscription closed and return [`Error::QueueOverflow`] — never silently drop.
pub fn try_enqueue<T>(
    tx: &mpsc::Sender<T>,
    item: T,
    closed: &AtomicBool,
    last_error: &std::sync::Mutex<Option<Error>>,
    message: &str,
) -> bool {
    if closed.load(Ordering::SeqCst) {
        return false;
    }
    match tx.try_send(item) {
        Ok(()) => true,
        Err(mpsc::error::TrySendError::Full(_)) => {
            closed.store(true, Ordering::SeqCst);
            *lock_unpoisoned(last_error) = Some(Error::queue_overflow(message));
            false
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {
            closed.store(true, Ordering::SeqCst);
            false
        }
    }
}

fn try_send_direct<T>(tx: &mpsc::Sender<T>, item: T, message: &str) -> Result<bool> {
    match tx.try_send(item) {
        Ok(()) => Ok(true),
        Err(mpsc::error::TrySendError::Full(_)) => Err(Error::queue_overflow(message)),
        Err(mpsc::error::TrySendError::Closed(_)) => Ok(false),
    }
}

/// Realtime websocket client.
#[derive(Clone)]
pub struct Client {
    ws_url: String,
    api_url: String,
    credentials: Option<Credentials>,
    max_queue: usize,
    /// Deadline for private-channel HTTP token exchange (request + body).
    timeout: Duration,
    allow_insecure_http: bool,
    /// Whether answers may log the update warning.
    update_warning: bool,
    #[cfg(feature = "privatews")]
    /// Account order streams, shared by every clone of this client.
    private_orders: private_orders::PrivateOrderStreams,
    /// Decides whether a subscription the server ended may resume, shared by
    /// every clone of this client.
    access: Arc<resubscribe::SubaccountAccess>,
    /// One deadline over the whole setup of a subscription.
    setup_deadline: Duration,
    /// The unit of a Centrifugo token TTL: a second; tests shorten it.
    renewal_unit: Duration,
    /// Replaces the live endpoints; tests set an in-process server.
    transport: Option<Arc<dyn Transport>>,
}

impl Client {
    pub fn new(
        ws_url: impl Into<String>,
        api_url: impl Into<String>,
        credentials: Option<Credentials>,
        max_queue: Option<usize>,
    ) -> Self {
        Self::with_timeout(
            ws_url,
            api_url,
            credentials,
            max_queue,
            auth::DEFAULT_TOKEN_REQUEST_TIMEOUT,
        )
    }

    pub fn with_timeout(
        ws_url: impl Into<String>,
        api_url: impl Into<String>,
        credentials: Option<Credentials>,
        max_queue: Option<usize>,
        timeout: Duration,
    ) -> Self {
        let max_queue = max_queue.unwrap_or(DEFAULT_QUEUE).max(1);
        let timeout = if timeout.is_zero() {
            auth::DEFAULT_TOKEN_REQUEST_TIMEOUT
        } else {
            timeout
        };
        Self {
            ws_url: ws_url.into(),
            api_url: api_url.into(),
            credentials,
            max_queue,
            timeout,
            // A configured HTTP timeout covers each of the two token requests.
            setup_deadline: CENTRIFUGO_SETUP_DEADLINE.max(timeout.saturating_mul(2)),
            allow_insecure_http: false,
            update_warning: true,
            #[cfg(feature = "privatews")]
            private_orders: private_orders::PrivateOrderStreams::new(max_queue),
            access: Arc::new(resubscribe::SubaccountAccess::new(
                resubscribe::ResubscribeTiming::default(),
            )),
            renewal_unit: Duration::from_secs(1),
            transport: None,
        }
    }

    /// Permit remote `http://` / `ws://` endpoints for this realtime client.
    pub fn allow_insecure_http(mut self, allow: bool) -> Self {
        self.allow_insecure_http = allow;
        self
    }

    /// Whether this client's answers may log the update warning
    /// ([`crate::update_warning`]); `true` by default.
    pub fn update_warning(mut self, enabled: bool) -> Self {
        self.update_warning = enabled;
        self
    }

    pub(crate) fn request_timeout(&self) -> Duration {
        self.timeout
    }

    /// Tokens and the socket of a Centrifugo connection.
    fn transport(&self) -> Arc<dyn Transport> {
        self.transport.clone().unwrap_or_else(|| {
            Arc::new(CentrifugoTransport {
                ws_url: self.ws_url.clone(),
                url: self.ws_endpoint(),
                api_url: self.api_url.clone(),
                credentials: self.credentials.clone(),
                timeout: self.timeout,
                allow_insecure_http: self.allow_insecure_http,
                update_warning: self.update_warning,
            })
        })
    }

    fn ws_endpoint(&self) -> String {
        let base = self.ws_url.trim_end_matches('/');
        if base.contains(WS_PATH) {
            base.to_owned()
        } else {
            format!("{base}{WS_PATH}")
        }
    }

    fn validate_channel(&self, channel: &str) -> Result<()> {
        if is_private_channel(channel) {
            if self.credentials.is_none() {
                return Err(Error::auth(format!(
                    "Cannot subscribe to private channel \"{channel}\" without API-key credentials"
                )));
            }
            if self.api_url.is_empty() {
                return Err(Error::realtime(
                    "Realtime private channels require api_url".to_owned(),
                ));
            }
        }
        Ok(())
    }

    #[cfg(feature = "privatews")]
    #[cfg_attr(docsrs, doc(cfg(feature = "privatews")))]
    /// Streams one account's orders over the private WebSocket
    /// ([`PRIVATE_WS_PATH`] on the API host).
    ///
    /// `account_id` is the account's public ID (base58), bare or with the
    /// `acc_` prefix the API writes before it. Returns at once;
    /// [`crate::models::PrivateOrdersEvent::Connected`] follows when the
    /// server confirms the subscription, then a snapshot of the live view and
    /// its changes. Consumers of the same account share one server
    /// subscription, and a consumer that joins a running one first receives
    /// its current state. The stream reconnects and resumes from its last
    /// applied position by itself; it ends only on a terminal error.
    ///
    /// Reconnects wait a jittered backoff of 0.5 s doubling to 10 s, longer
    /// when the server is at capacity: an upgrade or connect token refused
    /// with `Retry-After` waits that delay (up to a day), and a connection
    /// closed with 1013 (Try Again Later) waits at least 1 s. The pacing
    /// outlives the subscriptions: after every consumer has left, the next
    /// subscribe still waits out the rest of the delay, and the backoff goes
    /// on from its step unless the connection was up for 10 s.
    pub async fn subscribe_private_orders(
        &self,
        account_id: &str,
    ) -> Result<PrivateOrdersSubscription> {
        let credentials = self.credentials.clone().ok_or_else(|| {
            Error::auth("Cannot subscribe to private orders without API-key credentials")
        })?;
        if self.api_url.is_empty() {
            return Err(Error::realtime(
                "Realtime private order streams require api_url".to_owned(),
            ));
        }
        let account = crate::codecs::scalars::parse_account_id(account_id, "account_id")?;
        let url = private_orders::private_ws_url(&self.api_url, self.allow_insecure_http)?;
        let transport = private_orders::LiveTransport {
            url,
            api_url: self.api_url.clone(),
            credentials,
            timeout: self.timeout,
            allow_insecure_http: self.allow_insecure_http,
            update_warning: self.update_warning,
        };
        Ok(self.private_orders.connect(account, || Arc::new(transport)))
    }

    /// Subscribe to a protobuf channel and receive raw publication payloads.
    ///
    /// Returns only after the initial websocket handshake and channel
    /// subscription succeed.
    pub async fn subscribe_raw(&self, channel: &str) -> Result<TypedSubscription<Vec<u8>>> {
        self.subscribe_proto(channel, |bytes| Ok(bytes.to_vec()))
            .await
    }

    /// Subscribe to a protobuf Centrifugo channel and decode publications.
    ///
    /// Returns only after the initial websocket handshake and channel
    /// subscription succeed.
    pub async fn subscribe_proto<T, F>(
        &self,
        channel: &str,
        decode: F,
    ) -> Result<TypedSubscription<T>>
    where
        T: Send + 'static,
        F: Fn(&[u8]) -> Result<T> + Send + Sync + 'static,
    {
        self.subscribe_proto_with_options(channel, decode, true)
            .await
    }

    /// Subscribe with optional auto-reconnect control.
    ///
    /// With `auto_reconnect=false` the subscription ends at the first lost
    /// connection, with its error, instead of reporting
    /// [`SubscriptionEvent::Disconnected`] and resuming.
    pub async fn subscribe_proto_with_options<T, F>(
        &self,
        channel: &str,
        decode: F,
        auto_reconnect: bool,
    ) -> Result<TypedSubscription<T>>
    where
        T: Send + 'static,
        F: Fn(&[u8]) -> Result<T> + Send + Sync + 'static,
    {
        self.subscribe_publications(
            channel,
            move |bytes: &[u8]| decode(bytes).map(Publication::One),
            auto_reconnect,
        )
        .await
    }

    /// Subscribe to a protobuf Centrifugo channel whose publications batch
    /// several events, and receive every event in order.
    ///
    /// `decode` returns one result per batch member. A member that fails to
    /// decode is reported through [`TypedSubscription::set_on_error`] and
    /// [`TypedSubscription::err`], and the rest of its batch is still
    /// delivered. A publication that is not a valid batch at all fails the
    /// connection, as with [`Self::subscribe_proto`].
    ///
    /// Returns only after the initial websocket handshake and channel
    /// subscription succeed.
    pub async fn subscribe_proto_batch<T, F>(
        &self,
        channel: &str,
        decode: F,
    ) -> Result<TypedSubscription<T>>
    where
        T: Send + 'static,
        F: Fn(&[u8]) -> Result<Vec<Result<T>>> + Send + Sync + 'static,
    {
        self.subscribe_publications(
            channel,
            move |bytes: &[u8]| decode(bytes).map(Publication::Batch),
            true,
        )
        .await
    }

    async fn subscribe_publications<T, F>(
        &self,
        channel: &str,
        decode: F,
        auto_reconnect: bool,
    ) -> Result<TypedSubscription<T>>
    where
        T: Send + 'static,
        F: Fn(&[u8]) -> Result<Publication<T>> + Send + Sync + 'static,
    {
        self.validate_channel(channel)?;

        let (stop_tx, mut stop_rx) = watch::channel(false);
        let alive = Arc::new(AtomicBool::new(true));
        let error_state = Arc::new(Mutex::new(SubscriptionErrorState::default()));
        let (ready_tx, ready_rx) = oneshot::channel();
        let (tx, rx) = mpsc::channel::<SubscriptionEvent<T>>(self.max_queue);
        let decode = Arc::new(decode);

        let this = self.clone();
        let channel = channel.to_owned();
        let alive_task = alive.clone();
        let error_task = error_state.clone();
        let task = tokio::spawn(async move {
            let _guard = AliveGuard(alive_task.clone());
            let mut ready = Some(ready_tx);
            let mut backoff = ReconnectBackoff::new();
            let mut resume: Option<resubscribe::ResubscribeAttempt> = None;
            let mut position = None;
            let mut up = false;
            while !*stop_rx.borrow() {
                let mut connected_this_attempt = None;
                let mut refused = false;
                let mut attempt = SubscriptionAttempt {
                    stop: &mut stop_rx,
                    ready: &mut ready,
                    position: &mut position,
                    up: &mut up,
                    refused: &mut refused,
                    error_state: &error_task,
                    connected: &mut connected_this_attempt,
                };
                let outcome = this
                    .run_proto_subscription_once(&channel, decode.as_ref(), &tx, &mut attempt)
                    .await;
                if let (Some(at), Some(resume)) = (connected_this_attempt, resume.as_mut()) {
                    resume.note_ready(at);
                }
                match outcome {
                    Ok(()) => break,
                    Err(_) if *stop_rx.borrow() => break,
                    Err(err) if matches!(err, Error::QueueOverflow { .. }) => {
                        record_subscription_error(&error_task, err.clone());
                        if let Some(ready) = ready.take() {
                            let _ = ready.send(Err(err));
                        }
                        break;
                    }
                    // The server ended this subscription: resume, or say why not.
                    Err(Error::SubscriptionEnded {
                        channel: ended_channel,
                        code,
                        server_reason,
                        reason,
                        cause,
                    }) => {
                        let ended = resubscribe::ServerUnsubscribe {
                            code,
                            reason: server_reason,
                        };
                        if !auto_reconnect {
                            record_subscription_error(
                                &error_task,
                                Error::SubscriptionEnded {
                                    channel: ended_channel,
                                    code,
                                    server_reason: ended.reason,
                                    reason,
                                    cause,
                                },
                            );
                            break;
                        }
                        // The consumer hears of the drop now, not after the
                        // access check that decides whether it resumes.
                        if resubscribe::resumable(&this, &channel).is_some()
                            && std::mem::take(&mut up)
                            && !send_disconnected(&tx, &error_task)
                        {
                            break;
                        }
                        let attempt = this.access.attempt_after(resume.take(), ended);
                        let resuming = resume.insert(attempt);
                        if let Some(stop) = this
                            .access
                            .await_resume(&this, &channel, resuming, &mut stop_rx)
                            .await
                        {
                            record_subscription_error(&error_task, stop);
                            break;
                        }
                    }
                    // An attempt to resume failed: retry within its limit.
                    Err(err) if resume.as_ref().is_some_and(|resume| !resume.ready) => {
                        let resuming = resume.as_mut().expect("resume checked above");
                        if auth::is_refusal(&err) || refused {
                            let reason = if refused {
                                SubscriptionEndReason::NotResubscribable
                            } else {
                                SubscriptionEndReason::TokenRefused
                            };
                            record_subscription_error(
                                &error_task,
                                resuming.ended.stop(&channel, reason, Some(err)),
                            );
                            break;
                        }
                        report_dropped(&error_task, err.clone());
                        resuming.last = Some(err);
                        if let Some(stop) = this
                            .access
                            .await_resume(&this, &channel, resuming, &mut stop_rx)
                            .await
                        {
                            record_subscription_error(&error_task, stop);
                            break;
                        }
                    }
                    Err(err) => {
                        if connected_this_attempt.is_some() {
                            backoff.reset();
                        }
                        if let Some(ready) = ready.take() {
                            record_subscription_error(&error_task, err.clone());
                            let _ = ready.send(Err(err));
                            break;
                        }
                        if *stop_rx.borrow() {
                            break;
                        }
                        // A refused token, channel or connection does not
                        // change by retrying: it ends the stream.
                        if refused || auth::is_refusal(&err) {
                            lock_unpoisoned(&error_task).refused = true;
                            record_subscription_error(&error_task, err);
                            break;
                        }
                        if !auto_reconnect {
                            record_subscription_error(&error_task, err);
                            break;
                        }
                        // Per-subscription exponential backoff with jitter avoids
                        // synchronized reconnect storms while remaining cancellable;
                        // a refused upgrade or token's `Retry-After` is waited when
                        // longer, up to a day.
                        let delay = reconnect_wait(backoff.next_delay(), &err);
                        report_dropped(&error_task, err);
                        if std::mem::take(&mut up) && !send_disconnected(&tx, &error_task) {
                            break;
                        }
                        tokio::select! {
                            _ = stop_rx.changed() => {
                                if *stop_rx.borrow() {
                                    break;
                                }
                            }
                            _ = tokio::time::sleep(delay) => {}
                        }
                    }
                }
            }
            alive_task.store(false, Ordering::SeqCst);
            drop(tx);
        });
        // If the caller cancels while awaiting readiness, abort the setup task
        // so in-flight HTTP token / WS handshake work does not linger.
        let mut abort_on_cancel = AbortOnDrop(Some(task));
        let ready_result = ready_rx
            .await
            .map_err(|_| Error::realtime("realtime task ended before handshake".to_owned()))
            .and_then(|inner| inner);
        let task = abort_on_cancel
            .0
            .take()
            .expect("subscription task present after ready");
        ready_result?;

        Ok(TypedSubscription {
            rx,
            stop: stop_tx,
            alive,
            task,
            error_state,
        })
    }

    async fn handshake_channel<W, R>(
        &self,
        transport: &dyn Transport,
        write: &mut W,
        read: &mut R,
        channel: &str,
        recover: Option<&protocol::StreamPosition>,
        setup: &mut Setup,
    ) -> Result<Handshake>
    where
        W: SinkExt<Message> + Unpin,
        W::Error: std::fmt::Display,
        R: StreamExt<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>
            + Unpin,
    {
        if is_private_channel(channel) {
            if self.credentials.is_none() {
                return Err(Error::auth("private channel requires credentials"));
            }
            let connection_token = transport.connect_token().await?;
            let connection_ttl =
                centrifugo_connect(write, read, Some(&connection_token), setup).await?;
            // The connection token's TTL runs from its reply, through the rest of setup.
            let connection_expiry = (tokio::time::Instant::now(), connection_ttl);
            let subscription_token = transport.subscribe_token(channel.to_owned()).await?;
            let (subscription_ttl, subscribed) = centrifugo_subscribe(
                write,
                read,
                channel,
                Some(&subscription_token),
                recover,
                setup,
            )
            .await?;
            Ok(Handshake {
                connection: connection_expiry,
                subscription: (tokio::time::Instant::now(), subscription_ttl),
                subscribed,
            })
        } else {
            centrifugo_connect(write, read, None, setup).await?;
            let (_, subscribed) =
                centrifugo_subscribe(write, read, channel, None, recover, setup).await?;
            let now = tokio::time::Instant::now();
            Ok(Handshake {
                connection: (now, None),
                subscription: (now, None),
                subscribed,
            })
        }
    }

    async fn run_proto_subscription_once<T, F>(
        &self,
        channel: &str,
        decode: &F,
        tx: &mpsc::Sender<SubscriptionEvent<T>>,
        attempt: &mut SubscriptionAttempt<'_>,
    ) -> Result<()>
    where
        F: Fn(&[u8]) -> Result<Publication<T>>,
    {
        let transport = self.transport();
        // A resubscribe asks to recover from the last delivered position.
        let recover = attempt.position.clone();
        let mut setup = Setup::default();
        let connected = timeout(self.setup_deadline, async {
            let (mut write, mut read) = transport.open().await?;
            let handshake = self
                .handshake_channel(
                    &*transport,
                    &mut write,
                    &mut read,
                    channel,
                    recover.as_ref(),
                    &mut setup,
                )
                .await?;
            Ok::<_, Error>((write, read, handshake))
        })
        .await;
        *attempt.refused = setup.refused;
        let (mut write, mut read, handshake) =
            connected.map_err(|_| Error::RealtimeSetupTimeout {
                channel: channel.to_owned(),
                deadline: self.setup_deadline,
            })??;
        let mut pending = setup.pending;
        *attempt.connected = Some(tokio::time::Instant::now());
        clear_subscription_error(attempt.error_state);
        let subaccounts_channel = channel.starts_with(resubscribe::SUBACCOUNTS_CHANNEL_PREFIX);
        let mut delivery = Delivery {
            decode,
            tx,
            error_state: attempt.error_state,
            subaccounts: subaccounts_channel.then_some(&*self.access),
        };
        let subscribed = handshake.subscribed;
        if let Some(ready) = attempt.ready.take() {
            *attempt.position = subscribed.position;
            *attempt.up = true;
            let _ = ready.send(Ok(()));
        } else {
            // Recovered only when the server returned every publication since
            // the position asked for, in the same epoch, all of them decode,
            // and they fit in the queue's free space with the resume marker:
            // a recovered set is delivered whole or not at all, and a set
            // that does not fit is a gap, not an overflow that ends the
            // stream.
            let mut next = attempt.position.clone();
            let recovered = (subscribed.recovered
                && matches!(
                    (&recover, &subscribed.position),
                    (Some(asked), Some(now)) if asked.epoch == now.epoch
                ))
            .then(|| delivery.prepare_recovered(subscribed.publications, &mut next))
            .flatten()
            .filter(|prepared| delivery.fits(prepared));
            let recovered = match recovered {
                Some(prepared) => {
                    for publication in prepared {
                        if !delivery.send_decoded(publication)? {
                            return Ok(());
                        }
                    }
                    // The server's position covers what it filtered out.
                    if let (Some(position), Some(now)) = (next.as_mut(), subscribed.position) {
                        position.offset = position.offset.max(now.offset);
                    }
                    *attempt.position = next;
                    true
                }
                None => {
                    // A gap: continue from the server's position, if any.
                    *attempt.position = subscribed.position;
                    false
                }
            };
            if !delivery.send(SubscriptionEvent::Resumed { recovered })? {
                return Ok(());
            }
            *attempt.up = true;
        }
        // Renewal belongs to this connection and ends with it.
        let (mut renewer, mut fetched) = renewal::TokenRenewer::new(
            renewal::TokenSource {
                transport,
                channel: channel.to_owned(),
            },
            self.renewal_unit,
            3,
        );
        let (connected_at, connection_ttl) = handshake.connection;
        let (subscribed_at, subscription_ttl) = handshake.subscription;
        renewer.schedule(
            renewal::RenewalKind::Connection,
            connected_at,
            connection_ttl,
        );
        renewer.schedule(
            renewal::RenewalKind::Subscription,
            subscribed_at,
            subscription_ttl,
        );

        loop {
            if *attempt.stop.borrow() {
                return Ok(());
            }
            if let Some(incoming) = pending.pop_front() {
                match incoming {
                    protocol::Incoming::Ping => {
                        write
                            .send(Message::Binary(protocol::pong_command().into()))
                            .await
                            .map_err(|e| Error::realtime(format!("protobuf pong send: {e}")))?;
                    }
                    protocol::Incoming::Publication(publication) => {
                        if !delivery.deliver(publication, attempt.position)? {
                            return Ok(());
                        }
                    }
                    protocol::Incoming::Unsubscribe {
                        channel: ended,
                        code,
                        reason,
                    } => {
                        if ended.is_empty() || ended == channel {
                            return Err(resubscribe::ServerUnsubscribe { code, reason }
                                .into_connection_error(channel));
                        }
                    }
                    protocol::Incoming::Reply {
                        id, error, expiry, ..
                    } => match renewer.take_reply(id, error.as_ref(), expiry) {
                        Some(Ok(())) => {}
                        Some(Err(refused)) => {
                            record_subscription_error(attempt.error_state, refused)
                        }
                        None => {
                            if let Some(err) = error {
                                return Err(centrifugo_protocol_error(err));
                            }
                        }
                    },
                }
                continue;
            }
            let renewal_due = renewer.next_due();
            let msg = tokio::select! {
                changed = attempt.stop.changed() => {
                    if changed.is_err() || *attempt.stop.borrow() {
                        return Ok(());
                    }
                    None
                }
                _ = until(renewal_due) => {
                    renewer.start_due();
                    None
                }
                Some((kind, token)) = fetched.recv() => {
                    match token {
                        Ok(token) => {
                            write
                                .send(Message::Binary(renewer.command(kind, &token).into()))
                                .await
                                .map_err(|e| Error::realtime(format!("token renewal send: {e}")))?;
                        }
                        // An unrenewed token expires and the server ends it.
                        Err(err) => record_subscription_error(attempt.error_state, err),
                    }
                    None
                }
                msg = timeout(CENTRIFUGO_READ_TIMEOUT, read.next()) => {
                    Some(match msg {
                        Ok(Some(Ok(msg))) => msg,
                        Ok(Some(Err(e))) => return Err(Error::realtime(e.to_string())),
                        Ok(None) => return Err(Error::realtime("websocket closed".to_owned())),
                        // Half-open TCP: a read timeout is connection death, not a no-op.
                        Err(_) => {
                            return Err(Error::realtime("websocket read timeout".to_owned()));
                        }
                    })
                }
            };
            let Some(msg) = msg else {
                continue;
            };
            match msg {
                Message::Binary(frame) => {
                    pending.extend(protocol::decode_replies(&frame)?);
                }
                Message::Text(_) => {
                    return Err(Error::realtime(
                        "received JSON text frame on protobuf websocket".to_owned(),
                    ));
                }
                Message::Ping(payload) => {
                    write
                        .send(Message::Pong(payload))
                        .await
                        .map_err(|e| Error::realtime(format!("ws pong: {e}")))?;
                }
                Message::Close(_) => {
                    return Err(Error::realtime("websocket closed".to_owned()));
                }
                _ => {}
            }
        }
    }
}

/// One decoded publication: a single event, or a batch whose members decode
/// independently.
enum Publication<T> {
    One(T),
    Batch(Vec<Result<T>>),
}

const QUEUE_FULL: &str = "typed realtime subscription queue full; consumer too slow";

/// Hands one connection's publications to the subscription's queue.
struct Delivery<'a, F, T> {
    decode: &'a F,
    tx: &'a mpsc::Sender<SubscriptionEvent<T>>,
    error_state: &'a Arc<Mutex<SubscriptionErrorState>>,
    /// Set on a sub-account update channel: it learns of removed access.
    subaccounts: Option<&'a resubscribe::SubaccountAccess>,
}

impl<F, T> Delivery<'_, F, T>
where
    F: Fn(&[u8]) -> Result<Publication<T>>,
{
    /// Queues `event`; false when the receiver is gone.
    fn send(&mut self, event: SubscriptionEvent<T>) -> Result<bool> {
        try_send_direct(self.tx, event, QUEUE_FULL)
    }

    /// Decodes `publication` unless the stream delivered it already, and
    /// moves `position` past it; `None` for one delivered already.
    fn prepare(
        &self,
        publication: protocol::Publication,
        position: &mut Option<protocol::StreamPosition>,
    ) -> Result<Option<(Vec<u8>, Publication<T>)>> {
        if let Some(position) = position.as_mut()
            && publication.offset != 0
        {
            if publication.offset <= position.offset {
                return Ok(None);
            }
            position.offset = publication.offset;
        }
        let decoded = (self.decode)(&publication.data)?;
        Ok(Some((publication.data, decoded)))
    }

    /// Queues one decoded publication's items. False when the receiver is
    /// gone.
    fn send_decoded(&mut self, (data, decoded): (Vec<u8>, Publication<T>)) -> Result<bool> {
        if let Some(access) = self.subaccounts {
            access.note_update(&data);
        }
        match decoded {
            Publication::One(item) => self.send(SubscriptionEvent::Publication(item)),
            Publication::Batch(items) => {
                for item in items {
                    match item {
                        Ok(item) => {
                            if !self.send(SubscriptionEvent::Publication(item))? {
                                return Ok(false);
                            }
                        }
                        // One bad member must not drop the rest of its batch.
                        Err(err) => record_subscription_error(self.error_state, err),
                    }
                }
                Ok(true)
            }
        }
    }

    /// Delivers a live `publication` unless the stream delivered it already,
    /// and moves `position` past it. False when the receiver is gone.
    fn deliver(
        &mut self,
        publication: protocol::Publication,
        position: &mut Option<protocol::StreamPosition>,
    ) -> Result<bool> {
        match self.prepare(publication, position) {
            Ok(Some(prepared)) => self.send_decoded(prepared),
            Ok(None) => Ok(true),
            Err(err) => {
                // Not delivered: the next subscribe must not recover past it,
                // so it reports the gap instead.
                *position = None;
                Err(err)
            }
        }
    }

    /// Whether every item of `prepared`, and the resume marker after them,
    /// fit in the queue's free space. A reader only adds to it meanwhile.
    fn fits(&self, prepared: &[(Vec<u8>, Publication<T>)]) -> bool {
        let items: usize = prepared
            .iter()
            .map(|(_, decoded)| match decoded {
                Publication::One(_) => 1,
                Publication::Batch(items) => items.iter().filter(|item| item.is_ok()).count(),
            })
            .sum();
        items < self.tx.capacity()
    }

    /// Decodes every recovered publication, or none: a set with one that does
    /// not decode is not delivered at all, and the error is reported.
    fn prepare_recovered(
        &self,
        publications: Vec<protocol::Publication>,
        position: &mut Option<protocol::StreamPosition>,
    ) -> Option<Vec<(Vec<u8>, Publication<T>)>> {
        let mut prepared = Vec::with_capacity(publications.len());
        for publication in publications {
            match self.prepare(publication, position) {
                Ok(Some(decoded)) => prepared.push(decoded),
                Ok(None) => {}
                Err(err) => {
                    record_subscription_error(self.error_state, err);
                    return None;
                }
            }
        }
        Some(prepared)
    }
}

/// Tells the consumer the connection dropped; false when the subscription
/// must end instead, its receiver gone or its queue full.
fn send_disconnected<T>(
    tx: &mpsc::Sender<SubscriptionEvent<T>>,
    error_state: &Arc<Mutex<SubscriptionErrorState>>,
) -> bool {
    match try_send_direct(tx, SubscriptionEvent::Disconnected, QUEUE_FULL) {
        Ok(delivered) => delivered,
        Err(err) => {
            record_subscription_error(error_state, err);
            false
        }
    }
}

/// One item of a [`TypedSubscription`], in stream order: a publication, or a
/// change of the connection carrying it.
///
/// A dropped connection yields [`Self::Disconnected`] right after the last
/// publication received before the drop. The subscription reconnects by
/// itself and asks the server for every publication it missed; it then yields
/// one [`Self::Resumed`]. With `recovered: true`, the missed publications came
/// first, in order, so the stream has no gap. With `recovered: false`,
/// publications may have been missed: reload any state built from the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubscriptionEvent<T> {
    Publication(T),
    /// The connection dropped. The subscription stays open and reconnects;
    /// the error callback ([`TypedSubscription::set_on_error`]) has the cause.
    /// A refused token, channel or connection ends the subscription instead,
    /// with that error.
    Disconnected,
    /// The subscription is back after a [`Self::Disconnected`] or a
    /// subscription the server ended and the SDK resumed.
    Resumed {
        /// Every publication missed meanwhile was delivered before this
        /// marker, and none twice. False when the server could not return
        /// them (its history expired, or the stream restarted with a new
        /// epoch), the channel keeps no history, or they did not fit in the
        /// subscription's free queue space, which must also hold this
        /// marker: a gap. A set that did not fit
        /// reports nothing through [`TypedSubscription::set_on_error`],
        /// unlike one with a publication that did not decode.
        recovered: bool,
    },
}

/// Handle for a typed protobuf realtime subscription.
///
/// It yields [`SubscriptionEvent`]s: publications, and in the same order
/// the connection's drops and resumes. Each publication is delivered once,
/// across reconnects too.
pub struct TypedSubscription<T> {
    rx: mpsc::Receiver<SubscriptionEvent<T>>,
    stop: watch::Sender<bool>,
    alive: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
    error_state: Arc<Mutex<SubscriptionErrorState>>,
}

impl<T> TypedSubscription<T> {
    pub async fn recv(&mut self) -> Option<SubscriptionEvent<T>> {
        self.rx.recv().await
    }

    /// Receive one event while preserving terminal delivery failures.
    ///
    /// Unlike [`Self::recv`], a closed feed with a recorded error returns that
    /// error instead of being indistinguishable from a clean shutdown. A
    /// connection the subscription will reconnect is not an error here: it
    /// is [`SubscriptionEvent::Disconnected`].
    pub async fn recv_result(&mut self) -> Result<Option<SubscriptionEvent<T>>> {
        match self.rx.recv().await {
            Some(item) => Ok(Some(item)),
            None => match self.take_err() {
                Some(err) => Err(err),
                None => Ok(None),
            },
        }
    }

    /// Register a callback for background transport/protocol errors.
    ///
    /// If an error was already recorded, the callback is invoked immediately.
    /// Callback panics are isolated from the websocket worker.
    pub fn set_on_error<F>(&self, callback: F)
    where
        F: Fn(Error) + Send + Sync + 'static,
    {
        let callback: ErrorCallback = Arc::new(callback);
        let current = {
            let mut state = lock_unpoisoned(&self.error_state);
            state.callback = Some(callback.clone());
            state.last.clone()
        };
        if let Some(err) = current {
            invoke_error_callback(callback, err);
        }
    }

    /// True while the background websocket task is still running.
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst) && !self.task.is_finished()
    }

    /// The error that ended the subscription, or the most recent delivery or
    /// token renewal error. A lost connection the subscription retries is no
    /// error here: it is [`SubscriptionEvent::Disconnected`], with its cause
    /// passed to [`Self::set_on_error`].
    pub fn err(&self) -> Option<Error> {
        lock_unpoisoned(&self.error_state).last.clone()
    }

    /// Whether a reconnect refused for good ended this subscription.
    pub(crate) fn refused(&self) -> bool {
        lock_unpoisoned(&self.error_state).refused
    }

    /// Takes the cause of the last connection the subscription retried.
    pub(crate) fn take_dropped(&self) -> Option<Error> {
        lock_unpoisoned(&self.error_state).dropped.take()
    }

    /// Take and clear the most recent background error.
    pub fn take_err(&self) -> Option<Error> {
        lock_unpoisoned(&self.error_state).last.take()
    }

    pub fn close(&self) {
        let _ = self.stop.send(true);
        self.task.abort();
    }
}

impl<T> Drop for TypedSubscription<T> {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        self.task.abort();
    }
}

struct AliveGuard(Arc<AtomicBool>);

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Aborts a JoinHandle if dropped before the handle is taken (cancel-safe setup).
struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

pub fn is_private_channel(channel: &str) -> bool {
    channel.starts_with("private:")
}

async fn centrifugo_connect<W, R>(
    write: &mut W,
    read: &mut R,
    token: Option<&str>,
    setup: &mut Setup,
) -> Result<Option<u32>>
where
    W: SinkExt<Message> + Unpin,
    W::Error: std::fmt::Display,
    R: StreamExt<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    write
        .send(Message::Binary(protocol::connect_command(1, token).into()))
        .await
        .map_err(|e| Error::realtime(format!("connect send: {e}")))?;
    Ok(read_centrifugo_reply(write, read, 1, setup).await?.0)
}

/// Subscribes to `channel`, recovering from `recover` when given; returns the
/// token expiry and what the result says about the stream.
async fn centrifugo_subscribe<W, R>(
    write: &mut W,
    read: &mut R,
    channel: &str,
    token: Option<&str>,
    recover: Option<&protocol::StreamPosition>,
    setup: &mut Setup,
) -> Result<(Option<u32>, protocol::Subscribed)>
where
    W: SinkExt<Message> + Unpin,
    W::Error: std::fmt::Display,
    R: StreamExt<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    write
        .send(Message::Binary(
            protocol::subscribe_command(2, channel, token, recover).into(),
        ))
        .await
        .map_err(|e| Error::realtime(format!("subscribe send: {e}")))?;
    let (expiry, subscribed) = read_centrifugo_reply(write, read, 2, setup).await?;
    Ok((expiry, subscribed.unwrap_or_default()))
}

/// Waits for the reply to `expected_id`, holding back anything else that
/// arrives first, and returns its token expiry and subscribe result. An error
/// reply that retrying cannot change sets `setup.refused`.
async fn read_centrifugo_reply<W, R>(
    write: &mut W,
    read: &mut R,
    expected_id: u32,
    setup: &mut Setup,
) -> Result<(Option<u32>, Option<protocol::Subscribed>)>
where
    W: SinkExt<Message> + Unpin,
    W::Error: std::fmt::Display,
    R: StreamExt<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    loop {
        let msg = timeout(Duration::from_secs(10), read.next())
            .await
            .map_err(|_| Error::realtime("centrifugo reply timeout".to_owned()))?
            .ok_or_else(|| Error::realtime("centrifugo closed before reply".to_owned()))?
            .map_err(|e| Error::realtime(format!("centrifugo read: {e}")))?;
        match msg {
            Message::Binary(frame) => {
                let mut matched = None;
                for incoming in protocol::decode_replies(&frame)? {
                    match incoming {
                        protocol::Incoming::Reply {
                            id,
                            error: Some(err),
                            ..
                        } if id == expected_id => {
                            setup.refused = is_refusal_reply(&err);
                            return Err(centrifugo_protocol_error(err));
                        }
                        protocol::Incoming::Reply {
                            id,
                            error: None,
                            expiry,
                            subscribed,
                        } if id == expected_id => {
                            matched = Some((expiry, subscribed));
                        }
                        protocol::Incoming::Ping => {
                            write
                                .send(Message::Binary(protocol::pong_command().into()))
                                .await
                                .map_err(|e| Error::realtime(format!("protobuf pong send: {e}")))?;
                        }
                        incoming => {
                            if setup.pending.len() >= 200 {
                                return Err(Error::queue_overflow("realtime setup buffer full"));
                            }
                            setup.pending.push_back(incoming);
                        }
                    }
                }
                if let Some(reply) = matched {
                    return Ok(reply);
                }
            }
            Message::Text(_) => {
                return Err(Error::realtime(
                    "received JSON text reply on protobuf websocket".to_owned(),
                ));
            }
            Message::Ping(payload) => {
                write
                    .send(Message::Pong(payload))
                    .await
                    .map_err(|e| Error::realtime(format!("ws pong: {e}")))?;
            }
            Message::Close(_) => {
                return Err(Error::realtime("centrifugo closed before reply".to_owned()));
            }
            _ => {}
        }
    }
}

/// A WebSocket connect failure as [`Error::Realtime`]; a refused upgrade is an
/// answer, so its error carries the answer's status and delay. A connect that
/// got no answer, such as a refused connection, carries none.
/// Reads a refused upgrade's answer for the update warning, as an accepted
/// upgrade's is: the answer may name a newer release of this SDK.
pub(crate) fn note_refused_upgrade(err: &tokio_tungstenite::tungstenite::Error, warn: bool) {
    if let tokio_tungstenite::tungstenite::Error::Http(response) = err {
        crate::update_warning::note(response.headers(), warn);
    }
}

pub(crate) fn upgrade_error(message: String, err: &tokio_tungstenite::tungstenite::Error) -> Error {
    let error = Error::realtime(message);
    match err {
        tokio_tungstenite::tungstenite::Error::Http(response) => error.with_answer(
            crate::errors::answer_from_headers(response.status().as_u16(), response.headers()),
        ),
        _ => error,
    }
}

fn centrifugo_protocol_error_message(error: &protocol::ProtoError) -> String {
    format!(
        "centrifugo error {}: {}{}",
        error.code,
        error.message,
        if error.temporary { " (temporary)" } else { "" }
    )
}

/// Centrifugo error 109: the token expired. A client fetches a new one and
/// subscribes again.
const CENTRIFUGO_TOKEN_EXPIRED: u32 = 109;

/// Whether a connect or subscribe error reply refuses for good, as
/// Centrifugo's clients treat one: neither temporary nor an expired token.
fn is_refusal_reply(error: &protocol::ProtoError) -> bool {
    !error.temporary && error.code != CENTRIFUGO_TOKEN_EXPIRED
}

fn centrifugo_protocol_error(error: protocol::ProtoError) -> Error {
    Error::realtime(centrifugo_protocol_error_message(&error))
}

/// When a reply carrying a token TTL arrived, and its TTL when the token expires.
type TokenExpiry = (tokio::time::Instant, Option<u32>);

/// What connecting and subscribing gathered besides their replies.
#[derive(Default)]
struct Setup {
    /// What arrived before the replies, held back for the connection.
    pending: VecDeque<protocol::Incoming>,
    /// Set when the server refused the connect or subscribe for good.
    refused: bool,
}

/// A completed connect and subscribe.
struct Handshake {
    connection: TokenExpiry,
    subscription: TokenExpiry,
    subscribed: protocol::Subscribed,
}

/// Sleeps until `at`; forever when there is nothing to wait for.
async fn until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_private_channel_detects_prefix() {
        assert!(is_private_channel("private:spot:trades:acct:proto"));
        assert!(!is_private_channel("public:spot:market:trades:1:proto"));
    }

    #[tokio::test]
    async fn unauthenticated_private_subscribe_fails_before_network_io() {
        let client = Client::new("not a websocket URL", "", None, None);
        let err = match client.subscribe_raw("private:spot:trades:acct:proto").await {
            Err(err) => err,
            Ok(_) => panic!("private subscribe without credentials must fail"),
        };
        assert!(matches!(err, Error::Auth { .. }));
        assert!(err.to_string().contains("without API-key credentials"));
    }

    /// Accepts the WebSocket upgrade, if `upgrade`, and answers every other
    /// request with `status`, `body` and `Retry-After: 30`.
    async fn answering_server(status: u16, body: &'static str, upgrade: bool) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut head = [0u8; 64];
                    let n = stream.peek(&mut head).await.unwrap_or(0);
                    if upgrade && head[..n].starts_with(b"GET /connection/websocket") {
                        // Echo the requested subprotocol, as the server does.
                        let echo = |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                                    mut response: tokio_tungstenite::tungstenite::handshake::server::Response| {
                            if let Some(protocol) = request.headers().get("sec-websocket-protocol") {
                                response
                                    .headers_mut()
                                    .insert("sec-websocket-protocol", protocol.clone());
                            }
                            Ok(response)
                        };
                        if let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(stream, echo).await
                        {
                            use futures_util::StreamExt;
                            while ws.next().await.is_some() {}
                        }
                        return;
                    }
                    let mut buf = vec![0u8; 16 * 1024];
                    let _ = stream.read(&mut buf).await;
                    let head = format!(
                        "HTTP/1.1 {status} Answer\r\nContent-Type: application/json\r\nRetry-After: 30\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body.as_bytes()).await;
                });
            }
        });
        addr.to_string()
    }

    async fn subscribe_error(host: &str) -> Error {
        let (secret_hex, _) = crate::auth::generate_ed25519_keypair();
        let creds = Credentials::new("key_answer", &secret_hex).unwrap();
        let client = Client::new(
            format!("ws://{host}/connection/websocket"),
            format!("http://{host}"),
            Some(creds),
            None,
        );
        match tokio::time::timeout(
            Duration::from_secs(10),
            client.subscribe_raw("private:spot:trades:acct:proto"),
        )
        .await
        {
            Ok(Err(err)) => err,
            Ok(Ok(_)) => panic!("the answer refuses the subscription"),
            Err(_) => panic!("the subscription neither failed nor succeeded"),
        }
    }

    /// A realtime token answer becomes an error that carries the answer: a
    /// temporary failure (`Error::Realtime`) and an auth or permission refusal
    /// alike, through `subscribe_raw`.
    #[tokio::test]
    async fn token_answers_carry_their_metadata_through_subscribe_raw() {
        for (status, body) in [
            (
                503u16,
                r#"{"code":"AUTH_TEMPORARILY_UNAVAILABLE","status":503}"#,
            ),
            (
                401,
                r#"{"code":"unauthenticated","message":"bad signature"}"#,
            ),
            (403, r#"{"code":"permission_denied","message":"refused"}"#),
        ] {
            let err = subscribe_error(&answering_server(status, body, true).await).await;
            if status == 503 {
                assert!(
                    matches!(&err, Error::Realtime { message, .. } if message.contains("HTTP 503")),
                    "{err:?}"
                );
            }
            assert_eq!(
                err.answer()
                    .map(|answer| (answer.status, answer.retry_after)),
                Some((status, Some(30.0))),
                "{status}: {err:?}"
            );
            assert_eq!(err.retry_after(), Some(30.0), "{status}: {err:?}");
        }
    }

    /// A refused WebSocket upgrade is an answer too.
    #[tokio::test]
    async fn refused_upgrade_carries_its_answer_through_subscribe_raw() {
        let err = subscribe_error(&answering_server(503, "busy", false).await).await;
        assert!(
            matches!(&err, Error::Realtime { message, .. } if message.starts_with("ws connect")),
            "{err:?}"
        );
        assert_eq!(
            err.answer()
                .map(|answer| (answer.status, answer.retry_after)),
            Some((503, Some(30.0))),
            "{err:?}"
        );
    }

    /// A token answer's metadata is read from its headers before its body: a
    /// body cut short, too large or still arriving at the deadline, and a
    /// redirect the SDK never follows (a valid or a malformed `Location`), all
    /// leave an error carrying the answer's status and Retry-After, after one
    /// request and at once. A refused connection carries no answer.
    #[tokio::test]
    async fn token_body_failures_and_redirects_carry_their_answer_through_subscribe_raw() {
        use crate::answer_test_server::{
            Answer, AnswerBody, Expected, MALFORMED_LOCATION, answering, counting_target,
        };
        // The token request: a GET of the token path signed with the key.
        let token = Expected {
            method: "GET",
            path: "/v1/rt/token",
            header: crate::auth::HEADER_KEY_ID,
            value: None,
        };
        // Any request a followed redirect makes counts there.
        let (target, target_hits) = counting_target().await;
        let too_large = auth::MAX_TOKEN_RESPONSE_BYTES + 1;
        let cases = [
            ("truncated", Answer::unavailable(AnswerBody::Truncated)),
            (
                "oversized",
                Answer::unavailable(AnswerBody::Sized(too_large)),
            ),
            (
                "oversized-chunked",
                Answer::unavailable(AnswerBody::Chunked(too_large)),
            ),
            ("body-deadline", Answer::unavailable(AnswerBody::Stalled)),
            ("redirect", Answer::redirect(target)),
            (
                "redirect-malformed",
                Answer::redirect(MALFORMED_LOCATION.to_owned()),
            ),
        ];
        for (name, answer) in cases {
            let status = answer.status;
            let (host, requests) = answering(answer, true, token).await;
            let (secret_hex, _) = crate::auth::generate_ed25519_keypair();
            let client = Client::with_timeout(
                format!("ws://{host}/connection/websocket"),
                format!("http://{host}"),
                Some(Credentials::new("key_answer", &secret_hex).unwrap()),
                None,
                Duration::from_millis(400),
            );
            // Each ends by the 400 ms deadline, without waiting out the
            // answer's 30 s Retry-After or a stalled body held for an hour.
            // The guard only tells those apart, so a slow runner does not fail
            // it.
            let err = match tokio::time::timeout(
                Duration::from_secs(20),
                client.subscribe_raw("private:spot:trades:acct:proto"),
            )
            .await
            {
                Ok(Err(err)) => err,
                Ok(Ok(_)) => panic!("{name}: the answer refuses the subscription"),
                Err(_) => panic!("{name}: the subscription outlived its deadline"),
            };
            assert_eq!(requests.load(Ordering::SeqCst), 1, "{name}: {err:?}");
            assert_eq!(
                err.answer()
                    .map(|answer| (answer.status, answer.retry_after)),
                Some((status, Some(30.0))),
                "{name}: {err:?}"
            );
        }
        assert_eq!(
            target_hits.load(Ordering::SeqCst),
            0,
            "a redirect was followed"
        );
        // Port 1 on the loopback refuses the connection: no answer at all.
        let host = "127.0.0.1:1";
        let (secret_hex, _) = crate::auth::generate_ed25519_keypair();
        let client = Client::with_timeout(
            format!("ws://{host}/connection/websocket"),
            format!("http://{host}"),
            Some(Credentials::new("key_answer", &secret_hex).unwrap()),
            None,
            Duration::from_millis(400),
        );
        let err = tokio::time::timeout(
            Duration::from_secs(10),
            client.subscribe_raw("private:spot:trades:acct:proto"),
        )
        .await
        .expect("a refused connection fails at once");
        let Err(err) = err else {
            panic!("no server, no subscription");
        };
        assert!(err.answer().is_none(), "{err:?}");
    }

    #[test]
    fn rwlock_helpers_recover_from_poison() {
        let lock = RwLock::new(7u32);
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = lock.write().unwrap();
            panic!("poison rwlock");
        }));
        assert!(lock.read().is_err());
        assert_eq!(*read_unpoisoned(&lock), 7);
        *write_unpoisoned(&lock) = 9;
        assert_eq!(*read_unpoisoned(&lock), 9);
    }

    #[test]
    fn protobuf_websocket_subprotocol_is_centrifuge_protobuf() {
        assert_eq!(CENTRIFUGO_PROTOBUF_SUBPROTOCOL, "centrifuge-protobuf");
        let value = HeaderValue::from_static(CENTRIFUGO_PROTOBUF_SUBPROTOCOL);
        assert_eq!(value.to_str().unwrap(), "centrifuge-protobuf");
    }

    #[test]
    fn try_enqueue_fails_on_overflow_without_silent_drop() {
        use std::sync::Mutex;

        let (tx, mut rx) = mpsc::channel::<u8>(1);
        let closed = AtomicBool::new(false);
        let last_error = Mutex::new(None);
        assert!(try_enqueue(
            &tx,
            1,
            &closed,
            &last_error,
            "orderbook subscription queue full; consumer too slow"
        ));
        assert!(!try_enqueue(
            &tx,
            2,
            &closed,
            &last_error,
            "orderbook subscription queue full; consumer too slow"
        ));
        assert!(closed.load(Ordering::SeqCst));
        assert!(matches!(
            last_error.lock().unwrap().as_ref(),
            Some(Error::QueueOverflow { .. })
        ));
        assert_eq!(rx.try_recv().unwrap(), 1);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn direct_subscription_queue_fails_closed_on_overflow() {
        let (tx, mut rx) = mpsc::channel::<u8>(1);
        assert!(try_send_direct(&tx, 1, "full").unwrap());
        assert!(matches!(
            try_send_direct(&tx, 2, "full"),
            Err(Error::QueueOverflow { .. })
        ));
        assert_eq!(rx.try_recv().unwrap(), 1);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn realtime_queue_capacity_is_never_zero() {
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            Some(0),
        );
        assert_eq!(client.max_queue, 1);
    }

    #[tokio::test]
    async fn subscribe_surfaces_initial_handshake_failure() {
        let client = Client::new("not a websocket URL", "", None, None);

        let result =
            tokio::time::timeout(Duration::from_secs(2), client.subscribe_raw("public:test"))
                .await
                .expect("subscribe should not hang");
        assert!(result.is_err(), "initial handshake error must be returned");
    }

    #[test]
    fn read_timeout_constant_is_positive() {
        assert!(CENTRIFUGO_READ_TIMEOUT > Duration::from_secs(0));
    }

    /// On paused time the 500 ms guard only passes once nothing else can
    /// run: the aborted task is dropped before then, however slow the
    /// runner.
    #[tokio::test(start_paused = true)]
    async fn dropping_typed_subscription_signals_stop_and_aborts() {
        let (stop, stop_rx) = watch::channel(false);
        let (_tx, rx) = mpsc::channel::<SubscriptionEvent<u8>>(1);
        let alive = Arc::new(AtomicBool::new(true));
        let (marker_tx, marker_rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _marker = marker_tx;
            std::future::pending::<()>().await
        });
        let subscription = TypedSubscription {
            rx,
            stop,
            alive,
            task,
            error_state: Arc::new(Mutex::new(SubscriptionErrorState::default())),
        };

        drop(subscription);

        assert!(*stop_rx.borrow(), "close/Drop must signal stop");
        assert!(
            tokio::time::timeout(Duration::from_millis(500), marker_rx)
                .await
                .expect("abort should drop task locals promptly")
                .is_err(),
            "JoinHandle must be aborted on Drop"
        );
    }

    #[test]
    fn reconnect_backoff_is_bounded_exponential_and_jittered() {
        let mut first = ReconnectBackoff::with_seed(1);
        let mut second = ReconnectBackoff::with_seed(2);
        let mut first_delays = Vec::new();
        let mut second_delays = Vec::new();

        for attempt in 0..12 {
            let first_delay = first.next_delay();
            let second_delay = second.next_delay();
            let cap_ms = (RECONNECT_INITIAL_CAP.as_millis() as u64)
                .saturating_mul(1u64 << attempt.min(16))
                .min(RECONNECT_MAX_CAP.as_millis() as u64);
            let floor = Duration::from_millis(cap_ms / 2);
            let cap = Duration::from_millis(cap_ms);
            assert!((floor..=cap).contains(&first_delay));
            assert!((floor..=cap).contains(&second_delay));
            first_delays.push(first_delay);
            second_delays.push(second_delay);
        }

        assert_ne!(
            first_delays, second_delays,
            "independent subscriptions must not share one reconnect schedule"
        );
        assert!(first_delays.iter().all(|delay| *delay <= RECONNECT_MAX_CAP));

        first.reset();
        assert!(first.next_delay() <= RECONNECT_INITIAL_CAP);
    }

    #[test]
    fn reconnect_wait_is_the_longer_of_backoff_and_retry_after() {
        let refused = |seconds: f64| crate::Error::Realtime {
            message: "refused".into(),
            answer: Some(Box::new(crate::errors::AnswerMeta {
                status: 503,
                retry_after: Some(seconds),
            })),
        };
        let ms = Duration::from_millis;
        let cases = [
            (
                "no answer",
                ms(300),
                crate::Error::realtime("reset"),
                ms(300),
            ),
            (
                "an answer without Retry-After",
                ms(300),
                crate::Error::Realtime {
                    message: "refused".into(),
                    answer: Some(Box::new(crate::errors::AnswerMeta {
                        status: 503,
                        retry_after: None,
                    })),
                },
                ms(300),
            ),
            (
                "0.4 s over a shorter backoff",
                ms(300),
                refused(0.4),
                ms(400),
            ),
            (
                "the backoff over a shorter Retry-After",
                ms(800),
                refused(0.4),
                ms(800),
            ),
            ("30 s", ms(900), refused(30.0), Duration::from_secs(30)),
            (
                "past the backoff's ceiling",
                Duration::from_secs(30),
                refused(45.0),
                Duration::from_secs(45),
            ),
            (
                "two days, past a day",
                ms(300),
                refused(172_800.0),
                Duration::from_secs(86_400),
            ),
            (
                "an absurd Retry-After",
                ms(300),
                refused(1e300),
                Duration::from_secs(86_400),
            ),
        ];
        for (name, backoff, err, want) in cases {
            assert_eq!(reconnect_wait(backoff, &err), want, "{name}");
        }
    }
}
