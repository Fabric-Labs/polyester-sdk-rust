//! A managed stream whose startup fails while its first snapshot fetch is in
//! flight: `start` returns that failure, at once, without waiting on the
//! fetch. A close during that fetch still starts cleanly, also after an error
//! the stream recovers from.

use crate::centrifugo::{Centrifugo, Recovery};
use futures_util::FutureExt;
use polyester::realtime::{Client as RealtimeClient, SnapshotThenStream, SnapshotThenStreamConfig};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

const CHANNEL: &str = "public:spot:trades:1:proto";
const WAIT: Duration = Duration::from_secs(10);

/// A stream that buffers at most two publications and whose snapshot fetch
/// never returns; `fetching` is notified once it starts.
fn stream_with_a_stuck_fetch(
    ws: &Centrifugo,
    fetching: Arc<Notify>,
) -> SnapshotThenStream<String, Vec<u8>> {
    SnapshotThenStream::new(SnapshotThenStreamConfig {
        client: RealtimeClient::new(ws.url.clone(), "", None, None),
        channel: CHANNEL.into(),
        decode: Arc::new(|bytes: &[u8]| Ok(bytes.to_vec())),
        fetch_snapshot: Arc::new(move || {
            fetching.notify_one();
            std::future::pending().boxed()
        }),
        read_publication: Arc::new(|p| vec![p]),
        apply_snapshot: Arc::new(|_snapshot, _pending| {}),
        apply_live_publications: Arc::new(|_publications| {}),
        apply_drained_publications: None,
        max_buffered: 2,
        on_reconnect: None,
        on_snapshot_refresh: None,
        on_error: None,
    })
}

#[tokio::test]
async fn overflow_during_the_first_fetch_fails_start() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let fetching = Arc::new(Notify::new());
    let stream = stream_with_a_stuck_fetch(&ws, fetching.clone());
    let starting = stream.clone();
    let started = tokio::spawn(async move { starting.start().await });
    ws.await_subscribed(CHANNEL).await;
    fetching.notified().await;

    for payload in [b"1", b"2", b"3"] {
        ws.publish(CHANNEL, payload);
    }

    let result = tokio::time::timeout(WAIT, started)
        .await
        .expect("start must not wait on the fetch")
        .unwrap();
    let err = result.expect_err("a stream that failed closed did not start");
    assert!(
        err.to_string().contains("buffer full"),
        "start returned {err}"
    );
    assert_eq!(
        stream.err().map(|err| err.to_string()),
        Some(err.to_string())
    );
    assert!(stream.is_disposed());
}

#[tokio::test]
async fn close_during_the_first_fetch_starts_cleanly() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let fetching = Arc::new(Notify::new());
    let stream = stream_with_a_stuck_fetch(&ws, fetching.clone());
    let starting = stream.clone();
    let started = tokio::spawn(async move { starting.start().await });
    fetching.notified().await;

    stream.close();

    let result = tokio::time::timeout(WAIT, started)
        .await
        .expect("start must not wait on the fetch")
        .unwrap();
    assert!(result.is_ok(), "start returned {result:?}");
    assert!(stream.err().is_none());
}

/// A lost connection is recorded in `err()` while the stream reconnects; it
/// is not what stopped the stream when a close does.
#[tokio::test]
async fn close_after_a_dropped_connection_during_the_first_fetch_starts_cleanly() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let fetching = Arc::new(Notify::new());
    let stream = stream_with_a_stuck_fetch(&ws, fetching.clone());
    let starting = stream.clone();
    let started = tokio::spawn(async move { starting.start().await });
    ws.await_subscribed(CHANNEL).await;
    fetching.notified().await;
    ws.stop_confirming();
    ws.drop_connection(CHANNEL);
    tokio::time::timeout(WAIT, async {
        while stream.err().is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the dropped connection is recorded");
    assert!(!stream.is_disposed());

    stream.close();

    let result = tokio::time::timeout(WAIT, started)
        .await
        .expect("start must not wait on the fetch")
        .unwrap();
    assert!(result.is_ok(), "start returned {result:?}");
}
