//! Centrifugo stream recovery across reconnects, through the public realtime
//! client against a real local Centrifugo-shaped socket that keeps history.
//!
//! The stream reports a lost connection in band, right after the last
//! publication before it, and the resume after it: recovered, with the missed
//! publications first, or a gap.

use crate::centrifugo::{Centrifugo, Recovery, SubscribeRequest};
use futures_util::FutureExt;
use polyester::realtime::{
    Client as RealtimeClient, SnapshotThenStream, SnapshotThenStreamConfig, SubscriptionEvent,
    TypedSubscription,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const CHANNEL: &str = "public:spot:trades:1:proto";
const WAIT: Duration = Duration::from_secs(10);

type Event = SubscriptionEvent<Vec<u8>>;

fn publication(payload: &str) -> Event {
    SubscriptionEvent::Publication(payload.as_bytes().to_vec())
}

const DISCONNECTED: Event = SubscriptionEvent::Disconnected;
const RECOVERED: Event = SubscriptionEvent::Resumed { recovered: true };
const GAP: Event = SubscriptionEvent::Resumed { recovered: false };

async fn subscribe(ws: &Centrifugo) -> TypedSubscription<Vec<u8>> {
    let client = RealtimeClient::new(ws.url.clone(), "", None, None);
    let sub = client.subscribe_raw(CHANNEL).await.expect("subscribe");
    ws.await_subscribed(CHANNEL).await;
    sub
}

/// The next `n` events, then nothing more for a moment.
async fn next_events(sub: &mut TypedSubscription<Vec<u8>>, n: usize) -> Vec<Event> {
    let mut events = Vec::with_capacity(n);
    for _ in 0..n {
        let event = tokio::time::timeout(WAIT, sub.recv_result())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "event {} of {n} not within {WAIT:?}: {events:?}",
                    events.len() + 1
                )
            })
            .expect("no terminal error")
            .expect("subscription open");
        events.push(event);
    }
    let extra = tokio::time::timeout(Duration::from_millis(200), sub.recv()).await;
    assert!(extra.is_err(), "after {events:?}, unexpected {extra:?}");
    events
}

fn recover_from(epoch: &str, offset: u64) -> SubscribeRequest {
    SubscribeRequest {
        channel: CHANNEL.to_owned(),
        recover: true,
        epoch: epoch.to_owned(),
        offset,
    }
}

fn plain() -> SubscribeRequest {
    SubscribeRequest {
        channel: CHANNEL.to_owned(),
        ..Default::default()
    }
}

/// A reconnect the server recovers: no gap. The missed publications arrive in
/// order before the recovered marker, and the offsets continue.
#[tokio::test]
async fn recovered_resume_delivers_missed_publications_before_the_marker() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let mut sub = subscribe(&ws).await;

    ws.publish(CHANNEL, b"p1");
    ws.publish(CHANNEL, b"p2");
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p3");
    ws.publish(CHANNEL, b"p4");
    assert_eq!(
        next_events(&mut sub, 6).await,
        vec![
            publication("p1"),
            publication("p2"),
            DISCONNECTED,
            publication("p3"),
            publication("p4"),
            RECOVERED,
        ]
    );
    assert_eq!(ws.publish(CHANNEL, b"p5"), 5);
    assert_eq!(next_events(&mut sub, 1).await, vec![publication("p5")]);
    assert_eq!(
        ws.subscribe_requests(),
        vec![plain(), recover_from("e1", 2)],
        "the resubscribe asks to recover from the last delivered publication"
    );

    // A second drop recovers from the position the first resume reached.
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p6");
    assert_eq!(
        next_events(&mut sub, 3).await,
        vec![DISCONNECTED, publication("p6"), RECOVERED]
    );
    assert_eq!(ws.subscribe_requests()[2], recover_from("e1", 5));
    assert!(sub.err().is_none(), "{:?}", sub.err());
}

/// A resume the server does not recover (its history expired) is a gap,
/// with no publication before the marker.
#[tokio::test]
async fn unrecovered_resume_raises_the_gap() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Expired);
    let mut sub = subscribe(&ws).await;

    ws.publish(CHANNEL, b"p1");
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p2");
    assert_eq!(
        next_events(&mut sub, 3).await,
        vec![publication("p1"), DISCONNECTED, GAP]
    );
    assert_eq!(ws.subscribe_requests()[1], recover_from("e1", 1));
    // The stream continues from the server's position.
    ws.publish(CHANNEL, b"p3");
    assert_eq!(next_events(&mut sub, 1).await, vec![publication("p3")]);
}

/// A stream that restarted with a new epoch while the client was away is a
/// gap, and its offsets, lower than the old epoch's, are delivered.
#[tokio::test]
async fn changed_epoch_raises_the_gap_and_restarts_the_offsets() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let mut sub = subscribe(&ws).await;

    for payload in [b"p1", b"p2", b"p3"] {
        ws.publish(CHANNEL, payload);
    }
    ws.drop_connection(CHANNEL);
    ws.restart_stream(CHANNEL, "e2");
    ws.publish(CHANNEL, b"q1");
    assert_eq!(
        next_events(&mut sub, 5).await,
        vec![
            publication("p1"),
            publication("p2"),
            publication("p3"),
            DISCONNECTED,
            GAP
        ]
    );
    assert_eq!(ws.subscribe_requests()[1], recover_from("e1", 3));
    assert_eq!(ws.publish(CHANNEL, b"q2"), 2);
    assert_eq!(next_events(&mut sub, 1).await, vec![publication("q2")]);

    // The next resume recovers within the new epoch.
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"q3");
    assert_eq!(
        next_events(&mut sub, 3).await,
        vec![DISCONNECTED, publication("q3"), RECOVERED]
    );
    assert_eq!(ws.subscribe_requests()[2], recover_from("e2", 2));
}

/// A publication the stream delivered already is not delivered again: not
/// when the recovery returns it, nor when it arrives live a second time.
#[tokio::test]
async fn duplicates_are_delivered_once() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Overlap(2));
    let mut sub = subscribe(&ws).await;

    ws.publish(CHANNEL, b"p1");
    ws.publish(CHANNEL, b"p2");
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p3");
    ws.publish(CHANNEL, b"p4");
    assert_eq!(
        next_events(&mut sub, 6).await,
        vec![
            publication("p1"),
            publication("p2"),
            DISCONNECTED,
            publication("p3"),
            publication("p4"),
            RECOVERED,
        ]
    );
    ws.republish(CHANNEL, 4);
    ws.republish(CHANNEL, 1);
    ws.publish(CHANNEL, b"p5");
    assert_eq!(next_events(&mut sub, 1).await, vec![publication("p5")]);
}

/// A recovered publication that does not decode was not delivered, so the
/// resume is a gap, reported once, and the next subscribe does not recover
/// past it.
#[tokio::test]
async fn undecodable_recovered_publication_is_a_gap() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let client = RealtimeClient::new(ws.url.clone(), "", None, None);
    let mut sub = client
        .subscribe_proto(CHANNEL, |bytes: &[u8]| {
            if bytes == b"bad" {
                Err(polyester::Error::realtime("undecodable"))
            } else {
                Ok(bytes.to_vec())
            }
        })
        .await
        .expect("subscribe");
    ws.await_subscribed(CHANNEL).await;

    ws.publish(CHANNEL, b"p1");
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"bad");
    ws.publish(CHANNEL, b"p3");
    assert_eq!(
        next_events(&mut sub, 3).await,
        vec![publication("p1"), DISCONNECTED, GAP]
    );
    let requests = ws.subscribe_requests();
    assert_eq!(requests[1], recover_from("e1", 1));
    assert_eq!(requests[2], plain(), "no recovery past the undecodable one");
    ws.publish(CHANNEL, b"p4");
    assert_eq!(next_events(&mut sub, 1).await, vec![publication("p4")]);
}

/// A snapshot-then-stream consumer: what it applied, and how often it loaded
/// its snapshot and saw a reconnect.
struct Managed {
    stream: SnapshotThenStream<String, Vec<u8>>,
    applied: Arc<Mutex<Vec<String>>>,
    fetches: Arc<AtomicUsize>,
    reconnects: Arc<AtomicUsize>,
}

async fn managed(ws: &Centrifugo) -> Managed {
    let applied: Arc<Mutex<Vec<String>>> = Arc::default();
    let fetches = Arc::new(AtomicUsize::new(0));
    let reconnects = Arc::new(AtomicUsize::new(0));
    let record = |applied: &Arc<Mutex<Vec<String>>>| {
        let applied = applied.clone();
        Arc::new(move |publications: Vec<Vec<u8>>| {
            applied.lock().unwrap().extend(
                publications
                    .into_iter()
                    .map(|p| String::from_utf8(p).unwrap()),
            );
        })
    };
    let live = record(&applied);
    let drained = record(&applied);
    let snapshot_applied = applied.clone();
    let fetch_count = fetches.clone();
    let reconnect_count = reconnects.clone();
    let stream = SnapshotThenStream::new(SnapshotThenStreamConfig {
        client: RealtimeClient::new(ws.url.clone(), "", None, None),
        channel: CHANNEL.into(),
        decode: Arc::new(|bytes: &[u8]| Ok(bytes.to_vec())),
        fetch_snapshot: Arc::new(move || {
            let n = fetch_count.fetch_add(1, Ordering::SeqCst) + 1;
            async move { Ok(format!("snapshot {n}")) }.boxed()
        }),
        read_publication: Arc::new(|p| vec![p]),
        apply_snapshot: Arc::new(move |snapshot, pending: Vec<Vec<u8>>| {
            let mut applied = snapshot_applied.lock().unwrap();
            applied.push(snapshot);
            applied.extend(pending.into_iter().map(|p| String::from_utf8(p).unwrap()));
        }),
        apply_live_publications: live,
        apply_drained_publications: Some(drained),
        max_buffered: 8,
        on_reconnect: Some(Arc::new(move || {
            reconnect_count.fetch_add(1, Ordering::SeqCst);
        })),
        on_snapshot_refresh: None,
        on_error: None,
    });
    stream.start().await.expect("initial snapshot");
    Managed {
        stream,
        applied,
        fetches,
        reconnects,
    }
}

impl Managed {
    async fn await_applied(&self, want: &[&str]) {
        let reached = tokio::time::timeout(WAIT, async {
            while *self.applied.lock().unwrap() != want {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(
            reached.is_ok(),
            "applied {:?}, want {want:?}",
            self.applied.lock().unwrap()
        );
    }
}

/// A managed stream keeps its snapshot across a recovered resume: the missed
/// publication is applied live, and no snapshot is loaded again.
#[tokio::test]
async fn managed_stream_does_not_reload_after_a_recovered_resume() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let managed = managed(&ws).await;
    ws.await_subscribed(CHANNEL).await;

    ws.publish(CHANNEL, b"a");
    managed.await_applied(&["snapshot 1", "a"]).await;
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"b");
    managed.await_applied(&["snapshot 1", "a", "b"]).await;
    ws.await_subscribed(CHANNEL).await;
    ws.publish(CHANNEL, b"c");
    managed.await_applied(&["snapshot 1", "a", "b", "c"]).await;
    assert_eq!(managed.reconnects.load(Ordering::SeqCst), 1);
    assert_eq!(managed.fetches.load(Ordering::SeqCst), 1, "no reload");
    assert!(managed.stream.is_ready());
    assert!(managed.stream.err().is_none(), "{:?}", managed.stream.err());
}

/// After a resume that did not recover, a managed stream loads its snapshot
/// again.
#[tokio::test]
async fn managed_stream_reloads_after_a_gap() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Expired);
    let managed = managed(&ws).await;
    ws.await_subscribed(CHANNEL).await;

    ws.publish(CHANNEL, b"a");
    managed.await_applied(&["snapshot 1", "a"]).await;
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"lost");
    managed
        .await_applied(&["snapshot 1", "a", "snapshot 2"])
        .await;
    ws.publish(CHANNEL, b"c");
    managed
        .await_applied(&["snapshot 1", "a", "snapshot 2", "c"])
        .await;
    assert_eq!(managed.reconnects.load(Ordering::SeqCst), 1);
    assert_eq!(managed.fetches.load(Ordering::SeqCst), 2, "one reload");
    assert!(managed.stream.is_ready());
}
