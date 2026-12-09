//! Snapshot-then-stream coordinator (Go `realtime.SnapshotThenStream` parity).

use crate::errors::{Error, Result};
use crate::realtime::{
    Client, ReconnectBackoff, SubscriptionEvent, TypedSubscription, lock_unpoisoned,
};
use futures_util::future::BoxFuture;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::time::Duration;

const MAX_REQUEST_REFRESH_ATTEMPTS: usize = 3;
const REQUEST_REFRESH_INITIAL_BACKOFF: Duration = Duration::from_millis(50);
const REQUEST_REFRESH_MAX_BACKOFF: Duration = Duration::from_millis(200);
/// The least a gap's snapshot refresh waits before retrying a failed fetch.
const GAP_REFRESH_RETRY_BACKOFF: Duration = Duration::from_millis(200);
/// The longest a failed snapshot fetch's `Retry-After` holds its retry back.
/// A failure asking for longer ends the stream at once with it: the view
/// would stay unready that long.
const REFRESH_RETRY_MAX_WAIT: Duration = Duration::from_secs(30);

/// How long a refresh whose fetch failed with `err` waits before its retry:
/// `backoff`, or longer when the answer behind `err` asked for more with
/// `Retry-After` ([`Error::retry_after`]). `None` past
/// [`REFRESH_RETRY_MAX_WAIT`]: the refresh does not retry, and the stream
/// ends with `err`.
fn refresh_retry_wait(backoff: Duration, err: &Error) -> Option<Duration> {
    let wait = crate::realtime::reconnect_wait(backoff, err);
    (wait <= REFRESH_RETRY_MAX_WAIT).then_some(wait)
}

/// The failure a refresh waits to retry, held while it waits; released when
/// the wait ends, however it ends, unless a later wait holds another.
struct RetryHold<'a> {
    held: &'a Mutex<Option<(u64, Error)>>,
    id: u64,
}

impl Drop for RetryHold<'_> {
    fn drop(&mut self) {
        let mut held = lock_unpoisoned(self.held);
        if held.as_ref().is_some_and(|(id, _)| *id == self.id) {
            *held = None;
        }
    }
}

type FetchSnapshotFn<TSnapshot> =
    Arc<dyn Fn() -> BoxFuture<'static, Result<TSnapshot>> + Send + Sync>;
type ApplySnapshotFn<TSnapshot, TPublication> =
    Arc<dyn Fn(TSnapshot, Vec<TPublication>) + Send + Sync>;
type ApplyLiveFn<TPublication> = Arc<dyn Fn(Vec<TPublication>) + Send + Sync>;
type ReadPublicationFn<TPublication> = Arc<dyn Fn(TPublication) -> Vec<TPublication> + Send + Sync>;
type DecodeFn<TPublication> = Arc<dyn Fn(&[u8]) -> Result<TPublication> + Send + Sync>;
type NotifyFn = Arc<dyn Fn() + Send + Sync>;
/// Callback invoked when the coordinator observes a transport, decode, snapshot,
/// or terminal buffer error.
pub type SnapshotErrorFn = Arc<dyn Fn(Error) + Send + Sync>;

/// Configuration for [`SnapshotThenStream`].
pub struct SnapshotThenStreamConfig<TSnapshot, TPublication> {
    pub client: Client,
    pub channel: String,
    pub decode: DecodeFn<TPublication>,
    pub fetch_snapshot: FetchSnapshotFn<TSnapshot>,
    pub read_publication: ReadPublicationFn<TPublication>,
    pub apply_snapshot: ApplySnapshotFn<TSnapshot, TPublication>,
    pub apply_live_publications: ApplyLiveFn<TPublication>,
    /// Receives the publications that arrive while `apply_snapshot` runs, which
    /// the coordinator drains before the stream becomes ready. The coordinator
    /// decides, under its publication lock, whether a publication is drained or
    /// dispatched live, so a callback can treat drained publications as part of
    /// the snapshot merge. When `None`, they go to `apply_live_publications`.
    pub apply_drained_publications: Option<ApplyLiveFn<TPublication>>,
    pub max_buffered: usize,
    /// Called each time the channel subscription resumes after a lost
    /// connection, before the snapshot refresh a gap needs. A resume that
    /// recovered every missed publication refreshes nothing.
    pub on_reconnect: Option<NotifyFn>,
    pub on_snapshot_refresh: Option<NotifyFn>,
    pub on_error: Option<SnapshotErrorFn>,
}

/// Coordinates REST snapshot hydration with a live protobuf channel.
pub struct SnapshotThenStream<TSnapshot, TPublication> {
    inner: Arc<Inner<TSnapshot, TPublication>>,
    counts_handle: bool,
}

struct Inner<TSnapshot, TPublication> {
    client: Client,
    channel: String,
    decode: DecodeFn<TPublication>,
    fetch_snapshot: FetchSnapshotFn<TSnapshot>,
    read_publication: ReadPublicationFn<TPublication>,
    apply_snapshot: ApplySnapshotFn<TSnapshot, TPublication>,
    apply_live_publications: ApplyLiveFn<TPublication>,
    apply_drained_publications: Option<ApplyLiveFn<TPublication>>,
    max_buffered: usize,
    on_reconnect: Option<NotifyFn>,
    on_snapshot_refresh: Option<NotifyFn>,
    on_error: Mutex<Option<SnapshotErrorFn>>,
    on_terminal_error: Mutex<Option<SnapshotErrorFn>>,
    ready: AtomicBool,
    disposed: AtomicBool,
    generation: AtomicU64,
    publications: Mutex<PublicationState<TPublication>>,
    refresh_gate: AsyncMutex<()>,
    refresh_worker_running: AtomicBool,
    refresh_requested: AtomicBool,
    last_error: Mutex<Option<Error>>,
    // The failed fetch a refresh waits to retry, while it waits, with its
    // wait's number: a recovery buffer that overflows meanwhile names it as
    // the overflow's cause.
    retry_failure: Mutex<Option<(u64, Error)>>,
    retry_waits: AtomicU64,
    // Why the stream stopped, set once by the first stop, before `disposed`
    // and `stop_tx`: a stop after it changes nothing.
    stop_reason: Mutex<Option<StopReason>>,
    stop_tx: watch::Sender<bool>,
    connection_tx: watch::Sender<Option<Result<()>>>,
    started: AtomicBool,
    connected_once: AtomicBool,
    handles: AtomicUsize,
}

/// Starts another refresh when dropped while armed, if the refresh it guards
/// is still the current one: that refresh dropped or cancelled during its own
/// fetch would otherwise leave the stream unready with no refresh in flight.
/// One a gap or a request_refresh() superseded has a newer refresh in flight
/// already. The refresh it starts is no publication gap, so it does not go
/// through request_refresh() and its bound on repeated gaps.
struct RefreshOnDrop<'a, TSnapshot: Send + 'static, TPublication: Send + 'static> {
    inner: Option<Arc<Inner<TSnapshot, TPublication>>>,
    /// The generation the guarded refresh took; 0 before it took one.
    taken: &'a AtomicU64,
}

impl<TSnapshot: Send + 'static, TPublication: Send + 'static> Drop
    for RefreshOnDrop<'_, TSnapshot, TPublication>
{
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        let taken = self.taken.load(Ordering::SeqCst);
        if taken == 0
            || taken != inner.generation.load(Ordering::SeqCst)
            || inner.disposed.load(Ordering::SeqCst)
        {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            let _refresh_guard = inner.refresh_gate.lock().await;
            let _ = inner.refresh_snapshot_once(&AtomicU64::new(0)).await;
        });
    }
}

/// What the pump does after a resume.
enum Resume {
    /// Keep reading the subscription.
    Continue,
    /// The stream stopped.
    Stopped,
    /// The subscription ended while a gap refreshed the snapshot: the pump
    /// returns this.
    Ended(Result<()>),
}

enum StopReason {
    /// `close()`, or the last public handle dropped.
    Closed,
    /// A failure closed the stream.
    Failed(Error),
}

enum PublicationState<TPublication> {
    Buffering(Vec<TPublication>),
    Ready,
}

impl<TSnapshot, TPublication> SnapshotThenStream<TSnapshot, TPublication>
where
    TSnapshot: Send + 'static,
    TPublication: Send + 'static,
{
    pub fn new(cfg: SnapshotThenStreamConfig<TSnapshot, TPublication>) -> Self {
        let max_buffered = if cfg.max_buffered == 0 {
            200
        } else {
            cfg.max_buffered
        };
        let (stop_tx, _) = watch::channel(false);
        let (connection_tx, _) = watch::channel(None);
        Self {
            inner: Arc::new(Inner {
                client: cfg.client,
                channel: cfg.channel,
                decode: cfg.decode,
                fetch_snapshot: cfg.fetch_snapshot,
                read_publication: cfg.read_publication,
                apply_snapshot: cfg.apply_snapshot,
                apply_drained_publications: cfg.apply_drained_publications,
                apply_live_publications: cfg.apply_live_publications,
                max_buffered,
                on_reconnect: cfg.on_reconnect,
                on_snapshot_refresh: cfg.on_snapshot_refresh,
                on_error: Mutex::new(cfg.on_error),
                on_terminal_error: Mutex::new(None),
                ready: AtomicBool::new(false),
                disposed: AtomicBool::new(false),
                generation: AtomicU64::new(0),
                publications: Mutex::new(PublicationState::Buffering(Vec::new())),
                refresh_gate: AsyncMutex::new(()),
                refresh_worker_running: AtomicBool::new(false),
                refresh_requested: AtomicBool::new(false),
                last_error: Mutex::new(None),
                retry_failure: Mutex::new(None),
                retry_waits: AtomicU64::new(0),
                stop_reason: Mutex::new(None),
                stop_tx,
                connection_tx,
                started: AtomicBool::new(false),
                connected_once: AtomicBool::new(false),
                handles: AtomicUsize::new(1),
            }),
            counts_handle: true,
        }
    }

    /// Begin websocket streaming and perform the initial snapshot refresh.
    pub async fn start(&self) -> Result<()> {
        let timeout = self.inner.client.request_timeout();
        match tokio::time::timeout(timeout, self.start_within_deadline()).await {
            Ok(result) => result,
            Err(_) => {
                let err = Error::realtime(format!(
                    "snapshot-then-stream startup timed out after {timeout:?}"
                ));
                // A stop that came first keeps its reason.
                self.inner.fail_closed(err);
                self.inner.overtaken()
            }
        }
    }

    async fn start_within_deadline(&self) -> Result<()> {
        if !self.inner.started.swap(true, Ordering::SeqCst) {
            let inner = self.inner.clone();
            tokio::spawn(async move {
                inner.run().await;
            });
        }
        let mut connection_rx = self.inner.connection_tx.subscribe();
        loop {
            if self.inner.disposed.load(Ordering::SeqCst) {
                return self.inner.overtaken();
            }
            // A connection can complete its handshake and close before this
            // receiver observes the transient watch value. This latch preserves
            // that first successful generation.
            if self.inner.connected_once.load(Ordering::SeqCst) {
                break;
            }
            let status = connection_rx.borrow().clone();
            if let Some(result) = status {
                result?;
                break;
            }
            if connection_rx.changed().await.is_err() {
                return Ok(());
            }
        }
        self.refresh_until_applied().await
    }

    /// Fetch a REST snapshot and merge buffered publications.
    ///
    /// On failure, readiness stays false, [`Self::err`] is set, and the pending
    /// buffer is retained so a successful retry merges each buffered publication
    /// exactly once. Success clears `err`.
    ///
    /// A gap the stream reports meanwhile discards this refresh's snapshot,
    /// which predates it: `refresh_snapshot` then waits for the gap's refresh
    /// and returns `Ok` once the stream is ready with that newer snapshot. A
    /// [`Self::request_refresh`] supersedes it the same way, and it then
    /// waits for the requested refresh. When the stream stops, it returns
    /// what the stop does: `Ok` after a [`Self::close`], the failure after a
    /// failure.
    ///
    /// The wait has no bound of its own: wrap the call in
    /// [`tokio::time::timeout`] to bound it. Dropped or cancelled during its
    /// own fetch while that refresh is still the current one, not yet
    /// superseded by a gap or [`Self::request_refresh`], `refresh_snapshot`
    /// starts another refresh, so the stream does not stay unready with no
    /// refresh in flight.
    pub async fn refresh_snapshot(&self) -> Result<()> {
        self.refresh_until_applied().await
    }

    /// Refreshes the snapshot until one is applied: when a newer refresh,
    /// such as a gap's, supersedes this one, it waits for the refreshes in
    /// flight (the gate serves them first) and returns once the stream is
    /// ready with a newer snapshot, or refreshes again.
    async fn refresh_until_applied(&self) -> Result<()> {
        loop {
            if self.refresh_snapshot_applied().await? {
                return Ok(());
            }
            if self.inner.disposed.load(Ordering::SeqCst) {
                return self.inner.overtaken();
            }
            drop(self.inner.refresh_gate.lock().await);
            if self.is_ready() {
                return Ok(());
            }
        }
    }

    /// One refresh behind the gate, telling whether it applied its snapshot.
    async fn refresh_snapshot_applied(&self) -> Result<bool> {
        let _refresh_guard = self.inner.refresh_gate.lock().await;
        // Dropped during its own fetch, while that refresh is current, it
        // starts another.
        let taken = AtomicU64::new(0);
        let mut on_drop = RefreshOnDrop {
            inner: Some(self.inner.clone()),
            taken: &taken,
        };
        let applied = self.inner.refresh_snapshot_once(&taken).await;
        on_drop.inner = None;
        applied
    }

    /// Request a snapshot refresh from a sync context (e.g. sequence gap handler).
    ///
    /// Requests are coalesced behind one worker. A request arriving during a
    /// fetch schedules a follow-up, while repeated failures or persistent gaps
    /// fail closed after a bounded number of attempts: three. A failed fetch
    /// is retried after its backoff (50 ms, then 100 ms), or after the longer
    /// delay the failure asked for with `Retry-After`
    /// ([`Error::retry_after`]), up to 30 s. A failure asking for longer ends
    /// the stream at once with it, its `Retry-After` intact in
    /// [`Self::err`]. A stream that stops ends the wait.
    pub fn request_refresh(&self) {
        self.inner.request_refresh();
    }

    pub fn is_ready(&self) -> bool {
        self.inner.ready.load(Ordering::SeqCst)
    }

    pub fn is_disposed(&self) -> bool {
        self.inner.disposed.load(Ordering::SeqCst)
    }

    /// Terminal stream error, if recovery failed closed.
    pub fn err(&self) -> Option<Error> {
        lock_unpoisoned(&self.inner.last_error).clone()
    }

    /// Register a callback for transport, decode, snapshot, and terminal
    /// buffering errors.
    ///
    /// If an error was already recorded, the callback is invoked immediately.
    /// Callback panics are isolated from the stream worker.
    pub fn set_on_error<F>(&self, callback: F)
    where
        F: Fn(Error) + Send + Sync + 'static,
    {
        let callback: SnapshotErrorFn = Arc::new(callback);
        let current = {
            *lock_unpoisoned(&self.inner.on_error) = Some(callback.clone());
            lock_unpoisoned(&self.inner.last_error).clone()
        };
        if let Some(err) = current {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(err)));
        }
    }

    // The managed consumer owns its output sender independently of the pump.
    // Keep its terminal cleanup separate from the replaceable user error callback.
    pub(crate) fn set_on_terminal_error(&self, callback: SnapshotErrorFn) {
        *lock_unpoisoned(&self.inner.on_terminal_error) = Some(callback);
    }

    /// Stop the stream.
    pub fn close(&self) {
        if !self.inner.claim_stop(StopReason::Closed) {
            return;
        }
        self.inner.disposed.store(true, Ordering::SeqCst);
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        {
            let mut publications = lock_unpoisoned(&self.inner.publications);
            *publications = PublicationState::Buffering(Vec::new());
        }
        self.inner.ready.store(false, Ordering::SeqCst);
        self.inner.connection_tx.send_replace(Some(Ok(())));
        let _ = self.inner.stop_tx.send(true);
    }

    /// Terminate the managed stream with an observable error.
    pub(crate) fn fail(&self, err: Error) {
        self.inner.fail_closed(err);
    }

    /// Request a snapshot refresh after `delay`, unless the stream stops first
    /// or `still_wanted`, asked when the delay ends, says it became obsolete.
    pub(crate) fn request_refresh_after<F>(&self, delay: Duration, still_wanted: F)
    where
        F: FnOnce() -> bool + Send + 'static,
    {
        let inner = self.inner.clone();
        let mut stop_rx = inner.stop_tx.subscribe();
        tokio::spawn(async move {
            let stopped = tokio::select! {
                changed = stop_rx.changed() => changed.is_err() || *stop_rx.borrow(),
                _ = tokio::time::sleep(delay) => false,
            };
            if !stopped && !*stop_rx.borrow() && still_wanted() {
                inner.request_refresh();
            }
        });
    }
}

impl<TSnapshot, TPublication> Inner<TSnapshot, TPublication>
where
    TSnapshot: Send + 'static,
    TPublication: Send + 'static,
{
    /// What a refresh returns once something overtook it: the failure that
    /// stopped the stream, if a failure was its first stop; nothing after a
    /// close or a newer refresh. An error the stream recovers from, held in
    /// `last_error`, never stopped it.
    fn overtaken(&self) -> Result<()> {
        match &*lock_unpoisoned(&self.stop_reason) {
            Some(StopReason::Failed(err)) => Err(err.clone()),
            Some(StopReason::Closed) | None => Ok(()),
        }
    }

    /// One snapshot refresh: Ok(true) when it applied its snapshot, Ok(false)
    /// when it applied none because the stream stopped or a newer refresh,
    /// such as a gap's, superseded it. `taken` receives the generation it
    /// took.
    async fn refresh_snapshot_once(&self, taken: &AtomicU64) -> Result<bool> {
        if self.disposed.load(Ordering::SeqCst) {
            return self.overtaken().map(|()| false);
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        taken.store(generation, Ordering::SeqCst);
        self.begin_buffering();
        // Do not clear pending here: publications buffered during a failed fetch
        // must survive for the next successful refresh.

        let mut stop_rx = self.stop_tx.subscribe();
        let snapshot = match tokio::select! {
            _ = stop_rx.changed() => return self.overtaken().map(|()| false),
            snapshot = (self.fetch_snapshot)() => snapshot,
        } {
            Ok(snapshot) => snapshot,
            Err(err) => {
                self.record_error(err.clone());
                return Err(err);
            }
        };

        if self.disposed.load(Ordering::SeqCst)
            || self.generation.load(Ordering::SeqCst) != generation
        {
            return self.overtaken().map(|()| false);
        }
        let Some(buffered) = self.take_buffered_if_current(generation) else {
            return self.overtaken().map(|()| false);
        };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (self.apply_snapshot)(snapshot, buffered)
        }))
        .is_err()
        {
            let err = Error::realtime("apply_snapshot callback panicked".to_owned());
            self.fail_closed(err.clone());
            return Err(err);
        }

        // Publications can arrive after the initial take and while the user
        // snapshot callback runs. Drain those batches before atomically changing
        // Buffering -> Ready under the same lock used by handle_publication.
        loop {
            let Some(buffered) = self.take_or_mark_ready(generation) else {
                return self.overtaken().map(|()| false);
            };
            if buffered.is_empty() {
                break;
            }
            // Without apply_drained_publications, drained publications go to
            // apply_live_publications, and a panic there is reported as before.
            let (apply, name) = match &self.apply_drained_publications {
                Some(apply) => (apply, "apply_drained_publications"),
                None => (&self.apply_live_publications, "apply_live_publications"),
            };
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| apply(buffered))).is_err() {
                let err = Error::realtime(format!("{name} callback panicked"));
                self.fail_closed(err.clone());
                return Err(err);
            }
        }

        self.clear_error();
        if let Some(cb) = &self.on_snapshot_refresh {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
        }
        Ok(true)
    }

    fn request_refresh(self: &Arc<Self>) {
        if self.disposed.load(Ordering::SeqCst) {
            return;
        }
        self.refresh_requested.store(true, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.begin_buffering();
        if self
            .refresh_worker_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let inner = self.clone();
        tokio::spawn(async move {
            inner.run_requested_refreshes().await;
        });
    }

    async fn run_requested_refreshes(self: Arc<Self>) {
        let mut attempts = 0usize;
        loop {
            self.refresh_requested.store(false, Ordering::SeqCst);
            attempts += 1;
            let last_error = {
                let _refresh_guard = self.refresh_gate.lock().await;
                self.refresh_snapshot_once(&AtomicU64::new(0)).await
            }
            .err();

            if self.disposed.load(Ordering::SeqCst) {
                return;
            }
            let follow_up = self.refresh_requested.load(Ordering::SeqCst);
            if last_error.is_none() && !follow_up {
                self.refresh_worker_running.store(false, Ordering::SeqCst);
                // Close the handoff race with a request that observed the worker
                // as running immediately before the store above.
                if !self.refresh_requested.load(Ordering::SeqCst)
                    || self
                        .refresh_worker_running
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_err()
                {
                    return;
                }
                attempts = 0;
                continue;
            }
            if attempts >= MAX_REQUEST_REFRESH_ATTEMPTS {
                if let Some(err) = last_error {
                    self.stop_after_recorded_error(err);
                } else {
                    self.fail_closed(Error::realtime(
                        "snapshot refresh did not converge after repeated publication gaps"
                            .to_owned(),
                    ));
                }
                return;
            }

            let multiplier = 1u32 << (attempts - 1).min(16);
            let delay = REQUEST_REFRESH_INITIAL_BACKOFF
                .saturating_mul(multiplier)
                .min(REQUEST_REFRESH_MAX_BACKOFF);
            if let Some(err) = last_error {
                // A failed fetch waits what it asked for, when longer; past
                // the limit the stream ends with it at once.
                let Some(wait) = refresh_retry_wait(delay, &err) else {
                    self.stop_after_recorded_error(err);
                    return;
                };
                if !self.wait_to_retry(wait, err).await {
                    return;
                }
                continue;
            }
            let mut stop_rx = self.stop_tx.subscribe();
            let stopped = tokio::select! {
                changed = stop_rx.changed() => changed.is_err() || *stop_rx.borrow(),
                _ = tokio::time::sleep(delay) => false,
            };
            if stopped {
                return;
            }
        }
    }

    fn begin_buffering(&self) {
        let mut publications = lock_unpoisoned(&self.publications);
        if matches!(*publications, PublicationState::Ready) {
            *publications = PublicationState::Buffering(Vec::new());
        }
        self.ready.store(false, Ordering::SeqCst);
    }

    fn take_buffered_if_current(&self, generation: u64) -> Option<Vec<TPublication>> {
        let mut publications = lock_unpoisoned(&self.publications);
        if self.disposed.load(Ordering::SeqCst)
            || self.generation.load(Ordering::SeqCst) != generation
        {
            return None;
        }
        match &mut *publications {
            PublicationState::Buffering(pending) => Some(std::mem::take(pending)),
            PublicationState::Ready => None,
        }
    }

    fn take_or_mark_ready(&self, generation: u64) -> Option<Vec<TPublication>> {
        let mut publications = lock_unpoisoned(&self.publications);
        if self.disposed.load(Ordering::SeqCst)
            || self.generation.load(Ordering::SeqCst) != generation
        {
            return None;
        }
        match &mut *publications {
            PublicationState::Buffering(pending) if pending.is_empty() => {
                *publications = PublicationState::Ready;
                self.ready.store(true, Ordering::SeqCst);
                Some(Vec::new())
            }
            PublicationState::Buffering(pending) => Some(std::mem::take(pending)),
            PublicationState::Ready => Some(Vec::new()),
        }
    }

    fn clear_publications(&self) {
        let mut publications = lock_unpoisoned(&self.publications);
        *publications = PublicationState::Buffering(Vec::new());
    }
}

impl<TSnapshot, TPublication> Inner<TSnapshot, TPublication> {
    /// Records why the stream stops, if nothing stopped it yet. False when an
    /// earlier stop already did: the first stop wins.
    fn claim_stop(&self, reason: StopReason) -> bool {
        let mut stop_reason = lock_unpoisoned(&self.stop_reason);
        if stop_reason.is_some() {
            return false;
        }
        *stop_reason = Some(reason);
        true
    }
}

impl<TSnapshot, TPublication> Drop for SnapshotThenStream<TSnapshot, TPublication> {
    fn drop(&mut self) {
        if !self.counts_handle {
            return;
        }
        // Background tasks also hold Arc references, so Arc::strong_count cannot
        // identify the last public handle. Track public clones explicitly.
        if self.inner.handles.fetch_sub(1, Ordering::SeqCst) != 1 {
            return;
        }
        if !self.inner.claim_stop(StopReason::Closed) {
            return;
        }
        self.inner.disposed.store(true, Ordering::SeqCst);
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        {
            let mut publications = lock_unpoisoned(&self.inner.publications);
            *publications = PublicationState::Buffering(Vec::new());
        }
        self.inner.ready.store(false, Ordering::SeqCst);
        self.inner.connection_tx.send_replace(Some(Ok(())));
        let _ = self.inner.stop_tx.send(true);
    }
}

impl<TSnapshot, TPublication> Clone for SnapshotThenStream<TSnapshot, TPublication> {
    fn clone(&self) -> Self {
        self.inner.handles.fetch_add(1, Ordering::SeqCst);
        Self {
            inner: self.inner.clone(),
            counts_handle: true,
        }
    }
}

impl<TSnapshot, TPublication> Inner<TSnapshot, TPublication>
where
    TSnapshot: Send + 'static,
    TPublication: Send + 'static,
{
    fn fail_closed(&self, err: Error) {
        if !self.claim_stop(StopReason::Failed(err.clone())) {
            return;
        }
        self.ready.store(false, Ordering::SeqCst);
        self.disposed.store(true, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.clear_publications();
        *lock_unpoisoned(&self.last_error) = Some(err.clone());
        self.notify_terminal_error(err.clone());
        self.record_error(err.clone());
        self.connection_tx.send_replace(Some(Err(err)));
        let _ = self.stop_tx.send(true);
    }

    fn stop_after_recorded_error(&self, err: Error) {
        if !self.claim_stop(StopReason::Failed(err.clone())) {
            return;
        }
        self.ready.store(false, Ordering::SeqCst);
        self.disposed.store(true, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.clear_publications();
        *lock_unpoisoned(&self.last_error) = Some(err.clone());
        self.notify_terminal_error(err);
        let _ = self.stop_tx.send(true);
    }

    fn notify_terminal_error(&self, err: Error) {
        let callback = lock_unpoisoned(&self.on_terminal_error).clone();
        if let Some(callback) = callback {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(err)));
        }
    }

    async fn run(self: Arc<Self>) {
        let mut stop_rx = self.stop_tx.subscribe();
        let mut first = true;
        let mut backoff = ReconnectBackoff::new();
        loop {
            if self.disposed.load(Ordering::SeqCst) || *stop_rx.borrow() {
                break;
            }
            let decode = self.decode.clone();
            let sub = tokio::select! {
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        break;
                    }
                    continue;
                }
                sub = self.client.subscribe_proto(
                    &self.channel,
                    move |bytes| decode(bytes),
                ) => {
                    match sub {
                        Ok(sub) => {
                            backoff.reset();
                            self.connected_once.store(true, Ordering::SeqCst);
                            self.connection_tx.send_replace(Some(Ok(())));
                            sub
                        }
                        Err(err) if first => {
                            // A stream that never connected does not start:
                            // start() returns this error, and nothing
                            // subscribes again.
                            self.fail_closed(err);
                            break;
                        }
                        Err(err) => {
                            // A refused upgrade or token's `Retry-After` is
                            // waited when longer than the backoff, up to a day.
                            let delay = crate::realtime::reconnect_wait(backoff.next_delay(), &err);
                            self.connection_tx.send_replace(Some(Err(err)));
                            if self.disposed.load(Ordering::SeqCst) {
                                break;
                            }
                            let stopped = tokio::select! {
                                changed = stop_rx.changed() => {
                                    changed.is_err() || *stop_rx.borrow()
                                }
                                _ = tokio::time::sleep(delay) => false,
                            };
                            if stopped {
                                break;
                            }
                            self.connection_tx.send_replace(None);
                            continue;
                        }
                    }
                }
            };
            if self.disposed.load(Ordering::SeqCst) || *stop_rx.borrow() {
                sub.close();
                break;
            }
            // A new subscription after one that ended starts with a gap.
            let gap = !first;
            first = false;
            if let Err(err) = self.pump_subscription(sub, gap, &mut stop_rx).await
                && !self.disposed.load(Ordering::SeqCst)
            {
                // The server ended the channel: reconnecting cannot repair it.
                if matches!(err, Error::SubscriptionEnded { .. }) {
                    self.fail_closed(err);
                    break;
                }
                self.record_error(err);
            }
            self.connection_tx.send_replace(None);
            if self.disposed.load(Ordering::SeqCst) || *stop_rx.borrow() {
                break;
            }
            // No error that asks for a delay reaches here: a refusal, which
            // can carry a `Retry-After`, failed the stream above, and an
            // overflow or a clean end carries none. The backoff alone paces
            // this resubscribe.
            let delay = backoff.next_delay();
            let stopped = tokio::select! {
                changed = stop_rx.changed() => changed.is_err() || *stop_rx.borrow(),
                _ = tokio::time::sleep(delay) => false,
            };
            if stopped {
                break;
            }
        }
    }

    /// Applies one subscription's events until it ends. The subscription
    /// reconnects by itself: a resume that recovered every missed publication
    /// continues as is, and only a gap refreshes the snapshot.
    async fn pump_subscription(
        self: &Arc<Self>,
        mut sub: TypedSubscription<TPublication>,
        gap: bool,
        stop_rx: &mut watch::Receiver<bool>,
    ) -> Result<()> {
        if gap {
            match self.reconnected(false, &mut sub).await {
                Resume::Continue => {}
                Resume::Stopped => {
                    sub.close();
                    return Ok(());
                }
                Resume::Ended(end) => return end,
            }
        }
        loop {
            let event = tokio::select! {
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        sub.close();
                        return Ok(());
                    }
                    continue;
                }
                event = sub.recv_result() => match event {
                    Ok(Some(event)) => event,
                    Ok(None) => return Ok(()),
                    Err(err) => return self.subscription_ended(&sub, err),
                },
            };
            match event {
                SubscriptionEvent::Publication(msg) => self.handle_publication(msg)?,
                SubscriptionEvent::Disconnected => {
                    if let Some(err) = sub.take_dropped() {
                        self.record_error(err);
                    }
                }
                SubscriptionEvent::Resumed { recovered } => {
                    match self.reconnected(recovered, &mut sub).await {
                        Resume::Continue => {}
                        Resume::Stopped => {
                            sub.close();
                            return Ok(());
                        }
                        Resume::Ended(end) => return end,
                    }
                }
            }
        }
    }

    /// The end of `sub` as the pump reports it: refused for good, it fails
    /// the stream, as subscribing again cannot change it.
    fn subscription_ended(&self, sub: &TypedSubscription<TPublication>, err: Error) -> Result<()> {
        if sub.refused() {
            self.fail_closed(err.clone());
        }
        Err(err)
    }

    /// Handles a resumed stream: a recovered one continues as is, a gap
    /// refreshes the snapshot while `sub` keeps being read.
    async fn reconnected(
        self: &Arc<Self>,
        recovered: bool,
        sub: &mut TypedSubscription<TPublication>,
    ) -> Resume {
        self.notify_reconnect();
        if recovered {
            self.clear_error();
            return Resume::Continue;
        }
        loop {
            let (refresh, again, ended) = self.refresh_while_draining(sub).await;
            if let Err(err) = refresh {
                // refresh_snapshot reported a failed fetch through on_error
                // already, so this stop reports it to the terminal callback
                // only. A refresh a close or a failure overtook stops
                // nothing more: the stream keeps its first stop, and its
                // terminal callback ran at most once.
                self.stop_after_recorded_error(err);
                return Resume::Stopped;
            }
            if self.disposed.load(Ordering::SeqCst) {
                return Resume::Stopped;
            }
            if let Some(end) = ended {
                return Resume::Ended(end);
            }
            if !again {
                return Resume::Continue;
            }
        }
    }

    /// Refreshes the snapshot, with one bounded retry, while it keeps reading
    /// `sub`: publications that arrive meanwhile are buffered and merged into
    /// it rather than applied after it, a drop is recorded, and a gap
    /// discards the snapshot in flight, which predates it, and is returned as
    /// `again`, to refresh once more. When `sub` ends meanwhile,
    /// its end is returned; refused for good, it fails the stream at once,
    /// which ends a fetch still in flight rather than waiting for it.
    async fn refresh_while_draining(
        self: &Arc<Self>,
        sub: &mut TypedSubscription<TPublication>,
    ) -> (Result<()>, bool, Option<Result<()>>) {
        // Every refresh in flight predates the gap, whoever began it, start()
        // or request_refresh() included: its snapshot is discarded.
        // Publications read from here on are buffered for this refresh.
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.begin_buffering();
        let refresh = self.refresh_after_gap();
        tokio::pin!(refresh);
        let mut again = false;
        let mut ended = None;
        let refreshed = loop {
            if ended.is_some() {
                break (&mut refresh).await;
            }
            tokio::select! {
                biased;
                refreshed = &mut refresh => break refreshed,
                event = sub.recv_result() => match event {
                    Ok(Some(SubscriptionEvent::Publication(msg))) => {
                        if let Err(err) = self.handle_publication(msg) {
                            ended = Some(Err(err));
                        }
                    }
                    Ok(Some(SubscriptionEvent::Disconnected)) => {
                        if let Some(err) = sub.take_dropped() {
                            self.record_error(err);
                        }
                    }
                    Ok(Some(SubscriptionEvent::Resumed { recovered })) => {
                        self.notify_reconnect();
                        if !recovered {
                            // A further gap: the snapshot in flight predates
                            // it. Discard it, and refresh again.
                            self.generation.fetch_add(1, Ordering::SeqCst);
                            self.begin_buffering();
                            again = true;
                        }
                    }
                    Ok(None) => ended = Some(Ok(())),
                    Err(err) => ended = Some(self.subscription_ended(sub, err)),
                },
            }
        };
        (refreshed, again, ended)
    }

    /// A gap's snapshot refresh, tried once more when its fetch fails: after
    /// 200 ms, or the longer delay the failure asked for with `Retry-After`,
    /// up to 30 s. A failure asking for longer is returned at once, without
    /// a retry, and ends the stream; so does a failed retry. A stream that
    /// stops ends the wait, and refreshes no more.
    async fn refresh_after_gap(self: &Arc<Self>) -> Result<()> {
        let this = SnapshotThenStream {
            inner: self.clone(),
            counts_handle: false,
        };
        let err = match this.refresh_snapshot_applied().await {
            Ok(_) => return Ok(()),
            Err(err) => err,
        };
        if self.disposed.load(Ordering::SeqCst) {
            return Err(err);
        }
        let Some(wait) = refresh_retry_wait(GAP_REFRESH_RETRY_BACKOFF, &err) else {
            return Err(err);
        };
        if !self.wait_to_retry(wait, err).await {
            return self.overtaken();
        }
        this.refresh_snapshot_applied().await.map(|_| ())
    }

    /// Waits `wait` before retrying the fetch that failed with `failure`,
    /// holding it meanwhile: a recovery buffer that overflows during the
    /// wait names it as the overflow's cause. False when the stream stopped
    /// first, which ends the wait.
    async fn wait_to_retry(&self, wait: Duration, failure: Error) -> bool {
        let id = self.retry_waits.fetch_add(1, Ordering::SeqCst) + 1;
        *lock_unpoisoned(&self.retry_failure) = Some((id, failure));
        let _hold = RetryHold {
            held: &self.retry_failure,
            id,
        };
        let mut stop_rx = self.stop_tx.subscribe();
        if self.disposed.load(Ordering::SeqCst) || *stop_rx.borrow() {
            return false;
        }
        let stopped = tokio::select! {
            changed = stop_rx.changed() => changed.is_err() || *stop_rx.borrow(),
            _ = tokio::time::sleep(wait) => false,
        };
        !stopped && !self.disposed.load(Ordering::SeqCst)
    }

    fn notify_reconnect(&self) {
        if let Some(cb) = &self.on_reconnect {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
        }
    }

    fn handle_publication(&self, msg: TPublication) -> Result<()> {
        if self.disposed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let items = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (self.read_publication)(msg)
        })) {
            Ok(items) => items,
            Err(_) => {
                let err = Error::realtime("read_publication callback panicked".to_owned());
                self.fail_closed(err.clone());
                return Err(err);
            }
        };
        if items.is_empty() {
            return Ok(());
        }
        let live_items = {
            let mut publications = lock_unpoisoned(&self.publications);
            match &mut *publications {
                PublicationState::Buffering(pending) => {
                    pending.extend(items);
                    if pending.len() > self.max_buffered {
                        pending.clear();
                        None
                    } else {
                        return Ok(());
                    }
                }
                PublicationState::Ready => Some(items),
            }
        };
        let Some(items) = live_items else {
            // A refresh waits to retry a failed fetch: keep why, and the
            // delay it asked for.
            let cause = lock_unpoisoned(&self.retry_failure)
                .as_ref()
                .map(|(_, err)| err.clone());
            self.fail_closed(Error::queue_overflow_after(
                "snapshot recovery buffer full; recreate the subscription",
                cause,
            ));
            return Ok(());
        };
        if self.disposed.load(Ordering::SeqCst) {
            return Ok(());
        }
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (self.apply_live_publications)(items)
        }))
        .is_err()
        {
            let err = Error::realtime("apply_live_publications callback panicked".to_owned());
            self.fail_closed(err.clone());
            return Err(err);
        }
        Ok(())
    }

    fn record_error(&self, err: Error) {
        let callback = {
            *lock_unpoisoned(&self.last_error) = Some(err.clone());
            lock_unpoisoned(&self.on_error).clone()
        };
        if let Some(callback) = callback {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(err)));
        }
    }

    fn clear_error(&self) {
        *lock_unpoisoned(&self.last_error) = None;
    }
}

#[cfg(test)]
mod retry_after_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::future::FutureExt;
    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn refresh_snapshot_fires_on_snapshot_refresh() {
        let fired = Arc::new(AtomicUsize::new(0));
        let fired_cb = fired.clone();
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(|| async { Ok("snap".to_string()) }.boxed()),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_s, _p| {}),
            apply_live_publications: Arc::new(|_p| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: Some(Arc::new(move || {
                fired_cb.fetch_add(1, Ordering::SeqCst);
            })),
            on_error: None,
        });
        sts.refresh_snapshot().await.expect("refresh");
        assert_eq!(fired.load(Ordering::SeqCst), 1);
        assert!(sts.is_ready());
    }

    #[tokio::test]
    async fn failed_refresh_retains_buffer_and_success_merges_each_item_once() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let fetch_attempts = attempts.clone();
        let merged = Arc::new(Mutex::new(Vec::<u8>::new()));
        let merged_cb = merged.clone();
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(move || {
                let attempt = fetch_attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    if attempt == 0 {
                        Err(Error::transport("snapshot refresh failed"))
                    } else {
                        Ok("recovered".to_owned())
                    }
                }
                .boxed()
            }),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(move |_snapshot, pending| {
                merged_cb.lock().expect("merged lock").extend(pending);
            }),
            apply_live_publications: Arc::new(|_publications| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });

        assert!(sts.refresh_snapshot().await.is_err());
        assert!(!sts.is_ready());
        assert!(sts.err().is_some());

        sts.inner.handle_publication(7).expect("buffer 7");
        sts.inner.handle_publication(9).expect("buffer 9");
        {
            let publications = lock_unpoisoned(&sts.inner.publications);
            let PublicationState::Buffering(pending) = &*publications else {
                panic!("expected buffering state");
            };
            assert_eq!(pending.as_slice(), &[7, 9]);
        }

        sts.refresh_snapshot().await.expect("retry succeeds");
        assert!(sts.is_ready());
        assert!(sts.err().is_none());
        assert_eq!(merged.lock().expect("merged lock").as_slice(), &[7, 9]);
        assert!(matches!(
            *lock_unpoisoned(&sts.inner.publications),
            PublicationState::Ready
        ));

        sts.refresh_snapshot()
            .await
            .expect("later refresh succeeds");
        assert_eq!(
            merged.lock().expect("merged lock").as_slice(),
            &[7, 9],
            "buffered publications must be applied exactly once"
        );
    }

    #[tokio::test]
    async fn refresh_snapshot_retries_after_initial_failure() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let fetch_attempts = attempts.clone();
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(move || {
                let attempt = fetch_attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    if attempt == 0 {
                        Err(crate::Error::transport("transient snapshot failure"))
                    } else {
                        Ok("snap".to_string())
                    }
                }
                .boxed()
            }),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_s, _p| {}),
            apply_live_publications: Arc::new(|_p| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });

        assert!(sts.refresh_snapshot().await.is_err());
        assert!(sts.err().is_some());
        assert!(!sts.is_ready());
        sts.refresh_snapshot().await.expect("snapshot retry");
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(sts.is_ready());
        assert!(sts.err().is_none());
        sts.close();
    }

    #[tokio::test]
    async fn refresh_snapshot_failure_retains_buffer_for_successful_retry() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let fetch_attempts = attempts.clone();
        let merged = Arc::new(Mutex::new(Vec::<u8>::new()));
        let merged_cb = merged.clone();
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(move || {
                let attempt = fetch_attempts.fetch_add(1, Ordering::SeqCst);
                async move {
                    if attempt == 0 {
                        Err(crate::Error::transport("transient snapshot failure"))
                    } else {
                        Ok("snap".to_string())
                    }
                }
                .boxed()
            }),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(move |_s, pending| {
                merged_cb.lock().expect("merged").extend(pending);
            }),
            apply_live_publications: Arc::new(|_p| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });

        // Simulate publications arriving while not ready / during failed fetch.
        sts.inner.handle_publication(10).expect("buffer 10");
        sts.inner.handle_publication(11).expect("buffer 11");
        assert!(sts.refresh_snapshot().await.is_err());
        sts.inner.handle_publication(12).expect("buffer 12");
        sts.refresh_snapshot().await.expect("retry");
        let got = merged.lock().expect("merged").clone();
        assert_eq!(
            got,
            vec![10, 11, 12],
            "each buffered pub merged exactly once"
        );
        assert!(sts.err().is_none());
        sts.close();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn publication_arriving_after_pending_take_is_drained_exactly_once() {
        let snapshot_entered = Arc::new(Barrier::new(2));
        let release_snapshot = Arc::new(Barrier::new(2));
        let snapshot_calls = Arc::new(AtomicUsize::new(0));
        let live = Arc::new(Mutex::new(Vec::<u8>::new()));
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(|| async { Ok("snap".to_owned()) }.boxed()),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: {
                let entered = snapshot_entered.clone();
                let release = release_snapshot.clone();
                let calls = snapshot_calls.clone();
                Arc::new(move |_snapshot, pending| {
                    assert!(pending.is_empty());
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        entered.wait();
                        release.wait();
                    }
                })
            },
            apply_live_publications: {
                let live = live.clone();
                Arc::new(move |publications| {
                    live.lock().expect("live lock").extend(publications);
                })
            },
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });

        let refresh = {
            let sts = sts.clone();
            tokio::spawn(async move { sts.refresh_snapshot().await })
        };
        snapshot_entered.wait();
        sts.inner
            .handle_publication(42)
            .expect("publication in vulnerable window");
        release_snapshot.wait();
        refresh.await.expect("refresh task").expect("refresh");

        assert!(sts.is_ready());
        assert_eq!(live.lock().expect("live lock").as_slice(), &[42]);
        sts.refresh_snapshot().await.expect("second refresh");
        assert_eq!(
            live.lock().expect("live lock").as_slice(),
            &[42],
            "drained publication must not be replayed"
        );
    }

    type Dispatched = Arc<Mutex<Vec<(u8, &'static str)>>>;

    // An engine whose first snapshot apply waits on `entered` and `release`,
    // whose later fetches fail, and whose live callback waits on `live_entered`
    // and `live_release` for publication 43. It records which callback each
    // publication reached.
    fn dispatch_engine(
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
        live_entered: Arc<Barrier>,
        live_release: Arc<Barrier>,
        dispatched: Dispatched,
    ) -> SnapshotThenStream<String, u8> {
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let fetches = Arc::new(AtomicUsize::new(0));
        let record = |label: &'static str, dispatched: Dispatched| {
            move |publications: Vec<u8>| {
                dispatched
                    .lock()
                    .expect("dispatched lock")
                    .extend(publications.into_iter().map(|p| (p, label)));
            }
        };
        let drained = record("drained", dispatched.clone());
        let live = record("live", dispatched);
        SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(move || {
                let first = fetches.fetch_add(1, Ordering::SeqCst) == 0;
                async move {
                    if first {
                        Ok("snap".to_owned())
                    } else {
                        Err(Error::realtime("snapshot unavailable".to_owned()))
                    }
                }
                .boxed()
            }),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(move |_snapshot, _pending| {
                entered.wait();
                release.wait();
            }),
            apply_live_publications: Arc::new(move |publications: Vec<u8>| {
                let blocks = publications.contains(&43);
                live(publications);
                if blocks {
                    live_entered.wait();
                    live_release.wait();
                }
            }),
            apply_drained_publications: Some(Arc::new(drained)),
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        })
    }

    // A publication that arrives while the snapshot is being applied is drained
    // to apply_drained_publications before the stream is ready; once it is
    // ready, publications go to apply_live_publications. A live-dispatched
    // publication stays live even when a refresh marks the stream not ready
    // before its callback returns: the coordinator chose the callback under its
    // lock, and nothing samples readiness afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn drained_and_live_publications_reach_their_own_callbacks() {
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let live_entered = Arc::new(Barrier::new(2));
        let live_release = Arc::new(Barrier::new(2));
        let dispatched: Dispatched = Arc::default();
        let sts = dispatch_engine(
            entered.clone(),
            release.clone(),
            live_entered.clone(),
            live_release.clone(),
            dispatched.clone(),
        );

        let refresh = {
            let sts = sts.clone();
            tokio::spawn(async move { sts.refresh_snapshot().await })
        };
        entered.wait();
        sts.inner
            .handle_publication(42)
            .expect("publication during apply");
        release.wait();
        refresh.await.expect("refresh task").expect("refresh");
        assert!(sts.is_ready());

        let live = {
            let inner = sts.inner.clone();
            std::thread::spawn(move || inner.handle_publication(43))
        };
        live_entered.wait();
        // The live callback is running; a refresh starts and fails.
        assert!(sts.refresh_snapshot().await.is_err());
        assert!(!sts.is_ready());
        live_release.wait();
        live.join().expect("live thread").expect("live publication");

        assert_eq!(
            dispatched.lock().expect("dispatched lock").as_slice(),
            &[(42, "drained"), (43, "live")]
        );
    }

    // Without apply_drained_publications, drained publications go to
    // apply_live_publications as before.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn drained_publications_default_to_apply_live() {
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let seen = Arc::new(Mutex::new(Vec::<u8>::new()));
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(|| async { Ok("snap".to_owned()) }.boxed()),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: {
                let entered = entered.clone();
                let release = release.clone();
                Arc::new(move |_snapshot, _pending| {
                    entered.wait();
                    release.wait();
                })
            },
            apply_live_publications: {
                let seen = seen.clone();
                Arc::new(move |publications| seen.lock().expect("seen").extend(publications))
            },
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });
        let refresh = {
            let sts = sts.clone();
            tokio::spawn(async move { sts.refresh_snapshot().await })
        };
        entered.wait();
        sts.inner
            .handle_publication(42)
            .expect("publication during apply");
        release.wait();
        refresh.await.expect("refresh task").expect("refresh");
        assert_eq!(seen.lock().expect("seen").as_slice(), &[42]);
    }

    // A drain whose callback panics fails the refresh closed, naming the
    // callback that panicked: apply_drained_publications when set, and
    // apply_live_publications, as before it existed, when drained
    // publications fall back to it. The refresh result, the stored error and
    // on_error report the same name.
    async fn drain_panic_reports(with_drained: bool) -> Vec<String> {
        let slot: Arc<Mutex<Option<SnapshotThenStream<String, u8>>>> = Arc::default();
        let reported = Arc::new(Mutex::new(Vec::<String>::new()));
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let panics: ApplyLiveFn<u8> = Arc::new(|_publications| panic!("drain callback"));
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(|| async { Ok("snap".to_owned()) }.boxed()),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: {
                let slot = slot.clone();
                Arc::new(move |_snapshot, _pending| {
                    let sts = slot.lock().expect("slot lock").clone().expect("engine");
                    sts.inner
                        .handle_publication(42)
                        .expect("publication during apply");
                })
            },
            apply_live_publications: if with_drained {
                Arc::new(|_publications| {})
            } else {
                panics.clone()
            },
            apply_drained_publications: with_drained.then_some(panics),
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: {
                let reported = reported.clone();
                Some(Arc::new(move |err: Error| {
                    reported.lock().expect("reported").push(err.to_string());
                }))
            },
        });
        *slot.lock().expect("slot lock") = Some(sts.clone());
        let refreshed = sts.refresh_snapshot().await.expect_err("drain panic");
        *slot.lock().expect("slot lock") = None;
        let mut reports = vec![
            refreshed.to_string(),
            sts.err().expect("stored error").to_string(),
        ];
        reports.extend(reported.lock().expect("reported").iter().cloned());
        reports
    }

    #[tokio::test]
    async fn a_panicking_apply_drained_publications_is_reported_by_name() {
        let reports = drain_panic_reports(true).await;
        assert!(reports.len() >= 3, "{reports:?}");
        for report in reports {
            assert!(
                report.contains("apply_drained_publications callback panicked"),
                "{report}"
            );
        }
    }

    #[tokio::test]
    async fn a_panic_in_the_apply_live_fallback_is_reported_as_before() {
        let reports = drain_panic_reports(false).await;
        assert!(reports.len() >= 3, "{reports:?}");
        for report in reports {
            assert!(
                report.contains("apply_live_publications callback panicked"),
                "{report}"
            );
        }
    }

    #[tokio::test]
    async fn request_refresh_burst_is_single_flight_and_coalesced() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let first_started = Arc::new(tokio::sync::Semaphore::new(0));
        let release_first = Arc::new(tokio::sync::Semaphore::new(0));
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: {
                let attempts = attempts.clone();
                let active = active.clone();
                let max_active = max_active.clone();
                let first_started = first_started.clone();
                let release_first = release_first.clone();
                Arc::new(move || {
                    let attempt = attempts.fetch_add(1, Ordering::SeqCst);
                    let now_active = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(now_active, Ordering::SeqCst);
                    let active = active.clone();
                    let first_started = first_started.clone();
                    let release_first = release_first.clone();
                    async move {
                        if attempt == 0 {
                            first_started.add_permits(1);
                            release_first.acquire().await.expect("release").forget();
                        }
                        active.fetch_sub(1, Ordering::SeqCst);
                        Ok("snap".to_owned())
                    }
                    .boxed()
                })
            },
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_snapshot: String, _pending: Vec<u8>| {}),
            apply_live_publications: Arc::new(|_publications| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });

        sts.request_refresh();
        first_started.acquire().await.expect("first fetch").forget();
        for _ in 0..100 {
            sts.request_refresh();
        }
        release_first.add_permits(1);
        tokio::time::timeout(Duration::from_secs(2), async {
            while sts.inner.refresh_worker_running.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("refresh worker completion");

        assert_eq!(max_active.load(Ordering::SeqCst), 1);
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            2,
            "the burst should produce one in-flight fetch and one coalesced follow-up"
        );
        assert!(sts.is_ready());
    }

    #[tokio::test]
    async fn request_refresh_persistent_failure_retries_bounded_then_fails_closed() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: {
                let attempts = attempts.clone();
                let active = active.clone();
                let max_active = max_active.clone();
                Arc::new(move || {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    let now_active = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(now_active, Ordering::SeqCst);
                    let active = active.clone();
                    async move {
                        active.fetch_sub(1, Ordering::SeqCst);
                        Err(Error::transport("persistent snapshot failure"))
                    }
                    .boxed()
                })
            },
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_snapshot: String, _pending: Vec<u8>| {}),
            apply_live_publications: Arc::new(|_publications| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });

        sts.request_refresh();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !sts.is_disposed() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("bounded failure completion");

        assert_eq!(
            attempts.load(Ordering::SeqCst),
            MAX_REQUEST_REFRESH_ATTEMPTS
        );
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
        assert!(!sts.is_ready());
        assert!(matches!(sts.err(), Some(Error::Transport { .. })));
    }

    #[tokio::test]
    async fn request_refresh_persistent_gaps_fail_closed_after_bounded_followups() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let stream_slot: Arc<Mutex<Option<SnapshotThenStream<String, u8>>>> =
            Arc::new(Mutex::new(None));
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: {
                let attempts = attempts.clone();
                Arc::new(move || {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    async { Ok("snap".to_owned()) }.boxed()
                })
            },
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: {
                let stream_slot = stream_slot.clone();
                Arc::new(move |_snapshot, _pending| {
                    lock_unpoisoned(&stream_slot)
                        .as_ref()
                        .expect("stream installed")
                        .request_refresh();
                })
            },
            apply_live_publications: Arc::new(|_publications| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });
        *lock_unpoisoned(&stream_slot) = Some(sts.clone());

        sts.request_refresh();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !sts.is_disposed() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("bounded persistent-gap completion");

        assert_eq!(
            attempts.load(Ordering::SeqCst),
            MAX_REQUEST_REFRESH_ATTEMPTS
        );
        assert!(!sts.is_ready());
        assert!(matches!(sts.err(), Some(Error::Realtime { .. })));
        lock_unpoisoned(&stream_slot).take();
    }

    #[test]
    fn snapshot_buffer_overflow_fails_closed() {
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(|| async { Ok("snap".to_string()) }.boxed()),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_s, _p| {}),
            apply_live_publications: Arc::new(|_p| {}),
            apply_drained_publications: None,
            max_buffered: 1,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });

        sts.inner.handle_publication(1).expect("first publication");
        assert!(!sts.is_disposed());
        sts.inner
            .handle_publication(2)
            .expect("overflow is persisted on the coordinator");
        assert!(sts.is_disposed());
        assert!(matches!(sts.err(), Some(Error::QueueOverflow { .. })));
    }

    #[test]
    fn dropping_last_public_handle_disposes_background_coordinator() {
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(|| async { Ok("snap".to_string()) }.boxed()),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_s, _p| {}),
            apply_live_publications: Arc::new(|_p| {}),
            apply_drained_publications: None,
            max_buffered: 1,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });
        let clone = sts.clone();
        let observer = sts.inner.clone();
        drop(sts);
        assert!(
            !observer.disposed.load(Ordering::SeqCst),
            "one public clone remains"
        );
        drop(clone);
        assert!(
            observer.disposed.load(Ordering::SeqCst),
            "last public handle must stop the coordinator even when tasks hold Arc references"
        );
    }

    /// A stream whose snapshot fetch never returns, with a count of its
    /// terminal callbacks; `fetching` is notified once a fetch starts.
    fn stream_with_a_stuck_fetch(
        fetching: Arc<tokio::sync::Notify>,
    ) -> (SnapshotThenStream<String, u8>, Arc<AtomicUsize>) {
        let client = Client::new(
            "wss://example.invalid",
            "https://example.invalid",
            None,
            None,
        );
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: "public:test".into(),
            decode: Arc::new(|_b| Ok(1u8)),
            fetch_snapshot: Arc::new(move || {
                fetching.notify_one();
                std::future::pending().boxed()
            }),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_s, _p| {}),
            apply_live_publications: Arc::new(|_p| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });
        let terminal = Arc::new(AtomicUsize::new(0));
        let count = terminal.clone();
        sts.set_on_terminal_error(Arc::new(move |_err| {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        (sts, terminal)
    }

    fn overflow() -> Error {
        Error::queue_overflow("snapshot recovery buffer full; recreate the subscription")
    }

    #[tokio::test]
    async fn a_failure_after_a_close_keeps_the_close() {
        let fetching = Arc::new(tokio::sync::Notify::new());
        let (sts, terminal) = stream_with_a_stuck_fetch(fetching.clone());
        let refreshing = sts.clone();
        let refresh = tokio::spawn(async move { refreshing.refresh_snapshot().await });
        fetching.notified().await;

        sts.close();
        sts.fail(overflow());

        let result = refresh.await.unwrap();
        assert!(result.is_ok(), "refresh returned {result:?}");
        assert!(sts.err().is_none(), "err() = {:?}", sts.err());
        assert_eq!(terminal.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_close_after_a_failure_keeps_the_failure() {
        let fetching = Arc::new(tokio::sync::Notify::new());
        let (sts, terminal) = stream_with_a_stuck_fetch(fetching.clone());
        let refreshing = sts.clone();
        let refresh = tokio::spawn(async move { refreshing.refresh_snapshot().await });
        fetching.notified().await;

        sts.fail(overflow());
        sts.close();

        let err = refresh.await.unwrap().expect_err("the failure stopped it");
        assert!(matches!(err, Error::QueueOverflow { .. }), "{err:?}");
        assert!(matches!(sts.err(), Some(Error::QueueOverflow { .. })));
        assert_eq!(terminal.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_recorded_error_is_not_the_reason_a_close_stopped_the_stream() {
        let fetching = Arc::new(tokio::sync::Notify::new());
        let (sts, terminal) = stream_with_a_stuck_fetch(fetching.clone());
        let refreshing = sts.clone();
        let refresh = tokio::spawn(async move { refreshing.refresh_snapshot().await });
        fetching.notified().await;

        // A lost connection the stream would reconnect from.
        sts.inner
            .record_error(Error::realtime("websocket closed".to_owned()));
        sts.close();

        let result = refresh.await.unwrap();
        assert!(result.is_ok(), "refresh returned {result:?}");
        assert_eq!(terminal.load(Ordering::SeqCst), 0);
    }

    /// A close and a failure racing while a refresh is in flight: the refresh
    /// returns the failure exactly when the failure stopped the stream first,
    /// which is also exactly when the terminal callback runs.
    #[test]
    fn a_close_racing_a_failure_has_one_outcome() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .unwrap();
        for _ in 0..1_000 {
            let fetching = Arc::new(tokio::sync::Notify::new());
            let (sts, terminal) = stream_with_a_stuck_fetch(fetching.clone());
            let refreshing = sts.clone();
            let refresh = runtime.spawn(async move { refreshing.refresh_snapshot().await });
            runtime.block_on(fetching.notified());
            let barrier = Arc::new(Barrier::new(2));
            let closer = {
                let sts = sts.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    sts.close();
                })
            };
            barrier.wait();
            sts.fail(overflow());
            closer.join().unwrap();

            let result = runtime.block_on(refresh).unwrap();
            let failed = terminal.load(Ordering::SeqCst);
            match result {
                Ok(()) => assert_eq!(failed, 0, "a close won, yet the failure was reported"),
                Err(err) => {
                    assert!(matches!(err, Error::QueueOverflow { .. }), "{err:?}");
                    assert_eq!(failed, 1);
                }
            }
        }
    }

    /// start() whose deadline passes after another stop, while it waits for
    /// a refresh it cannot get past: `stop` stops it while `start()` waits
    /// for the refresh gate, which ignores stops.
    async fn start_timing_out_after(
        stop: impl FnOnce(&SnapshotThenStream<String, u8>),
    ) -> Result<()> {
        let (sts, _terminal) = stream_with_a_stuck_fetch(Arc::new(tokio::sync::Notify::new()));
        // Connected, as far as start() can tell, without a socket.
        sts.inner.started.store(true, Ordering::SeqCst);
        sts.inner.connected_once.store(true, Ordering::SeqCst);
        let gate = sts.inner.refresh_gate.lock().await;
        let starting = sts.clone();
        let started = tokio::spawn(async move { starting.start().await });
        tokio::task::yield_now().await;
        stop(&sts);
        let result = started.await.unwrap();
        drop(gate);
        result
    }

    /// How long after its resubscribe is refused with `Retry-After:
    /// retry_after` a managed stream dials again. Its subscription ends when
    /// the queue overflows, so the stream subscribes again; that dial is
    /// refused.
    async fn resubscribe_wait_after_refusal(retry_after: f64) -> Duration {
        use crate::realtime::renewal_tests::{
            RenewalServer, RenewalServerConfig, refused_upgrade, transfer_publication,
            transfers_channel, wait_long,
        };
        let srv = RenewalServer::spawn(RenewalServerConfig {
            unit: Duration::from_secs(1),
            ..Default::default()
        })
        .await;
        srv.set_open_hook(move |dial| (dial == 2).then(|| refused_upgrade(retry_after)));
        let mut client = srv.client();
        client.max_queue = 1;
        let errors: Arc<Mutex<Vec<Error>>> = Arc::default();
        let seen = errors.clone();
        let sts = SnapshotThenStream::new(SnapshotThenStreamConfig {
            client,
            channel: transfers_channel(),
            decode: Arc::new(|bytes: &[u8]| Ok(bytes.to_vec())),
            fetch_snapshot: Arc::new(|| async { Ok(()) }.boxed()),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_s, _p| {}),
            apply_live_publications: Arc::new(|_p| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: Some(Arc::new(move |err| lock_unpoisoned(&seen).push(err))),
        });
        sts.start().await.expect("start");
        // Three publications in one message overflow a queue of one.
        assert_eq!(srv.publish_together(&transfer_publication(), 3), 1);
        wait_long("a dial after the refused one", || {
            srv.dialed_at().len() >= 3
        })
        .await;
        // The overflow is recorded, and the stream keeps going: it was not
        // failed for good.
        assert!(
            lock_unpoisoned(&errors)
                .iter()
                .any(|err| matches!(err, Error::QueueOverflow { .. })),
            "{:?}",
            lock_unpoisoned(&errors)
        );
        assert!(!sts.inner.disposed.load(Ordering::SeqCst));
        let dialed_at = srv.dialed_at();
        assert_eq!(dialed_at.len(), 3, "one refused resubscribe, then one more");
        sts.close();
        dialed_at[2] - dialed_at[1]
    }

    /// A refused resubscribe's `Retry-After` is waited when it is longer than
    /// the backoff (under a second here), as on every other reconnect.
    #[tokio::test(start_paused = true)]
    async fn a_refused_resubscribe_waits_its_retry_after() {
        let waited = resubscribe_wait_after_refusal(30.0).await;
        assert!(
            waited >= Duration::from_secs(30) && waited < Duration::from_secs(31),
            "{waited:?}"
        );
    }

    /// A `Retry-After` longer than a day is waited for a day.
    #[tokio::test(start_paused = true)]
    async fn a_refused_resubscribe_waits_at_most_a_day() {
        let day = Duration::from_secs(24 * 60 * 60);
        let waited = resubscribe_wait_after_refusal(2.0 * 86_400.0).await;
        assert!(
            waited >= day && waited < day + Duration::from_secs(1),
            "{waited:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn start_timing_out_after_a_close_starts_as_the_close_does() {
        let result = start_timing_out_after(|sts| sts.close()).await;
        assert!(result.is_ok(), "start returned {result:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn start_timing_out_after_a_failure_returns_the_failure() {
        let result = start_timing_out_after(|sts| sts.fail(overflow())).await;
        assert!(
            matches!(result, Err(Error::QueueOverflow { .. })),
            "start returned {result:?}"
        );
    }
}
