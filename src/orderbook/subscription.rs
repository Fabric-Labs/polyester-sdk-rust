//! Managed orderbook subscription (Go `orderbook.Subscription` parity).

use crate::errors::{Error, Result};
use crate::models::{OrderBookDeltaUpdate, OrderbookData};
use crate::realtime::{SnapshotThenStream, lock_unpoisoned};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Managed orderbook stream with snapshot prefetch and sequence-checked deltas.
///
/// Delivery contract: a full consumer queue fails the subscription with
/// [`Error::QueueOverflow`] instead of silently dropping books.
pub struct Subscription {
    rx: mpsc::Receiver<OrderbookData>,
    stream: SnapshotThenStream<OrderbookData, OrderBookDeltaUpdate>,
    closed: Arc<AtomicBool>,
    bucket_ticks: Arc<Mutex<i64>>,
    emit: Arc<dyn Fn() + Send + Sync>,
    last_error: Arc<Mutex<Option<Error>>>,
    tx_slot: Arc<Mutex<Option<mpsc::Sender<OrderbookData>>>>,
    publications: PublicationClock,
}

/// When a managed stream last delivered a publication.
#[derive(Clone)]
pub(crate) struct PublicationClock {
    started: Instant,
    /// The latest publication, in nanoseconds after `started`.
    last: Arc<AtomicU64>,
}

impl PublicationClock {
    pub(crate) fn new() -> Self {
        Self {
            started: Instant::now(),
            last: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Record a publication delivered now.
    pub(crate) fn note(&self) {
        let elapsed = u64::try_from(self.started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.last.fetch_max(elapsed, Ordering::SeqCst);
    }

    fn since_last(&self) -> Duration {
        self.started
            .elapsed()
            .saturating_sub(Duration::from_nanos(self.last.load(Ordering::SeqCst)))
    }
}

impl Subscription {
    pub(crate) fn new(
        rx: mpsc::Receiver<OrderbookData>,
        stream: SnapshotThenStream<OrderbookData, OrderBookDeltaUpdate>,
        closed: Arc<AtomicBool>,
        bucket_ticks: Arc<Mutex<i64>>,
        emit: Arc<dyn Fn() + Send + Sync>,
        last_error: Arc<Mutex<Option<Error>>>,
        tx_slot: Arc<Mutex<Option<mpsc::Sender<OrderbookData>>>>,
    ) -> Self {
        stream.set_on_terminal_error(Arc::new({
            let closed = closed.clone();
            let tx_slot = tx_slot.clone();
            move |_err| {
                closed.store(true, Ordering::SeqCst);
                let _ = lock_unpoisoned(&tx_slot).take();
            }
        }));
        Self {
            rx,
            stream,
            closed,
            bucket_ticks,
            emit,
            last_error,
            tx_slot,
            publications: PublicationClock::new(),
        }
    }

    /// Report publications from `clock`, which the stream's reader notes.
    pub(crate) fn with_publication_clock(mut self, clock: PublicationClock) -> Self {
        self.publications = clock;
        self
    }

    /// How long ago the stream last delivered a publication, or how long ago
    /// the subscription started when none has arrived. Views from a snapshot
    /// or a bucket change don't count.
    ///
    /// It tells a stalled publisher from a quiet market. The server
    /// republishes each book's whole view, as a reset, about every 30 s even
    /// when nothing changed: seen on every market and depth of devnet and
    /// testnet, though the public contract does not promise a cadence. So a
    /// quiet market stays well under that, and an age far above it, such as
    /// 90 s, means the publisher or the path to it stalled while the socket
    /// stayed open. The SDK sets no threshold and takes no action: poll it,
    /// and on a stall call [`Self::refresh_snapshot`], or close and subscribe
    /// again.
    pub fn since_last_publication(&self) -> Duration {
        self.publications.since_last()
    }

    /// Receiver for merged orderbook snapshots.
    pub fn updates(&mut self) -> &mut mpsc::Receiver<OrderbookData> {
        &mut self.rx
    }

    /// Terminal subscription error, if the stream failed (e.g. queue overflow).
    pub fn err(&self) -> Option<Error> {
        if self.stream.is_disposed() {
            // The terminal coordinator error supersedes any earlier local
            // refresh error, and is recorded before closing the output.
            return self
                .stream
                .err()
                .or_else(|| lock_unpoisoned(&self.last_error).clone());
        }
        lock_unpoisoned(&self.last_error)
            .clone()
            .or_else(|| self.stream.err())
    }

    /// Register a callback for background transport, decode, snapshot, or
    /// terminal buffering errors.
    pub fn set_on_error<F>(&self, callback: F)
    where
        F: Fn(Error) + Send + Sync + 'static,
    {
        self.stream.set_on_error(callback);
    }

    /// Change the active price bucket and re-emit the current book.
    pub fn set_bucket(&self, bucket: &str) -> Result<()> {
        let ticks = crate::orderbook::parse_bucket_ticks(bucket)?;
        *lock_unpoisoned(&self.bucket_ticks) = ticks;
        if self.stream.is_ready() && !self.closed.load(Ordering::SeqCst) {
            (self.emit)();
        }
        Ok(())
    }

    /// Refetch the REST snapshot. A gap the stream reports meanwhile discards
    /// that snapshot: this then waits for the gap's refresh and returns `Ok`
    /// once the subscription is ready with that newer snapshot. The wait has
    /// no bound while gaps keep coming: wrap the call in
    /// [`tokio::time::timeout`] to bound it. Dropped or cancelled during its
    /// own fetch, while that refresh is still the current one, it starts
    /// another refresh, so the subscription does not stay unready with no
    /// refresh in flight. See
    /// [`crate::realtime::SnapshotThenStream::refresh_snapshot`].
    pub async fn refresh_snapshot(&self) -> Result<()> {
        self.stream.refresh_snapshot().await
    }

    /// Stop the subscription.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        // Drop the sender so `updates().recv()` unblocks with None.
        let _ = lock_unpoisoned(&self.tx_slot).take();
        self.stream.close();
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.close();
    }
}
