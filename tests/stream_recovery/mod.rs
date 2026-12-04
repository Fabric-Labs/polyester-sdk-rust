//! Centrifugo stream recovery across reconnects, through the public realtime
//! client against a real local Centrifugo-shaped socket that keeps history.
//!
//! The stream reports a lost connection in band, right after the last
//! publication before it, and the resume after it: recovered, with the missed
//! publications first, or a gap.

use crate::centrifugo::{ApiMock, Centrifugo, Recovery, SubscribeRequest};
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

/// A recovered set is delivered whole or not at all: one publication in its
/// middle that does not decode makes the resume a gap, with none of the set
/// before it, and the error is reported. The stream continues live.
#[tokio::test]
async fn recovered_set_with_an_undecodable_publication_is_a_gap() {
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
    ws.publish(CHANNEL, b"p2");
    ws.publish(CHANNEL, b"bad");
    ws.publish(CHANNEL, b"p4");
    assert_eq!(
        next_events(&mut sub, 3).await,
        vec![publication("p1"), DISCONNECTED, GAP]
    );
    assert!(
        sub.err()
            .is_some_and(|err| err.to_string().contains("undecodable")),
        "{:?}",
        sub.err()
    );
    ws.publish(CHANNEL, b"p5");
    assert_eq!(next_events(&mut sub, 1).await, vec![publication("p5")]);
    assert_eq!(ws.subscribe_requests().len(), 2, "no further reconnect");
}

/// A server that answers recovered from another epoch is not trusted: the
/// resume is a gap, and none of what it returned is delivered.
#[tokio::test]
async fn recovered_answer_from_another_epoch_is_a_gap() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::IgnoreEpoch);
    let mut sub = subscribe(&ws).await;

    ws.publish(CHANNEL, b"p1");
    ws.drop_connection(CHANNEL);
    ws.restart_stream(CHANNEL, "e2");
    ws.publish(CHANNEL, b"q1");
    ws.publish(CHANNEL, b"q2");
    assert_eq!(
        next_events(&mut sub, 3).await,
        vec![publication("p1"), DISCONNECTED, GAP]
    );
    assert_eq!(ws.subscribe_requests()[1], recover_from("e1", 1));
    ws.publish(CHANNEL, b"q3");
    assert_eq!(next_events(&mut sub, 1).await, vec![publication("q3")]);
}

/// Publications a server returns while saying it did not recover are not
/// delivered: the resume is a gap.
#[tokio::test]
async fn publications_returned_without_recovery_are_not_delivered() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::ExpiredWithPublications);
    let mut sub = subscribe(&ws).await;

    ws.publish(CHANNEL, b"p1");
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p2");
    assert_eq!(
        next_events(&mut sub, 3).await,
        vec![publication("p1"), DISCONNECTED, GAP]
    );
}

/// After a recovered resume the stream continues from the server's position,
/// also past publications the server left out, as a filter does: those are
/// not delivered when they arrive again.
#[tokio::test]
async fn recovered_resume_continues_from_the_servers_position() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Filtered(1));
    let mut sub = subscribe(&ws).await;

    ws.publish(CHANNEL, b"p1");
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p2");
    ws.publish(CHANNEL, b"p3");
    assert_eq!(
        next_events(&mut sub, 4).await,
        vec![
            publication("p1"),
            DISCONNECTED,
            publication("p2"),
            RECOVERED
        ]
    );
    ws.republish(CHANNEL, 3);
    ws.publish(CHANNEL, b"p4");
    assert_eq!(next_events(&mut sub, 1).await, vec![publication("p4")]);
}

/// The stream ends with the refusal when the server refuses the channel on a
/// reconnect: a refusal that retrying cannot change.
#[tokio::test]
async fn refused_channel_on_reconnect_ends_the_subscription() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let mut sub = subscribe(&ws).await;

    ws.publish(CHANNEL, b"p1");
    ws.refuse_subscribes(|_| Some(103));
    ws.drop_connection(CHANNEL);
    assert_eq!(
        next_events(&mut sub, 2).await,
        vec![publication("p1"), DISCONNECTED]
    );
    let ended = tokio::time::timeout(WAIT, sub.recv_result())
        .await
        .expect("the refusal ends the subscription");
    assert!(
        matches!(&ended, Err(err) if err.to_string().contains("centrifugo error 103")),
        "{ended:?}"
    );
    assert!(!sub.is_alive());
}

/// An expired-token reply on a reconnect is retried with a fresh token, as
/// Centrifugo's clients do.
#[tokio::test]
async fn expired_token_reply_on_reconnect_is_retried() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let mut sub = subscribe(&ws).await;

    ws.publish(CHANNEL, b"p1");
    let replies = AtomicUsize::new(0);
    ws.refuse_subscribes(move |_| (replies.fetch_add(1, Ordering::SeqCst) == 0).then_some(109));
    ws.drop_connection(CHANNEL);
    assert_eq!(
        next_events(&mut sub, 3).await,
        vec![publication("p1"), DISCONNECTED, RECOVERED]
    );
    assert!(sub.err().is_none(), "{:?}", sub.err());
}

/// The stream ends with the refusal when the token API refuses the token for
/// a reconnect.
#[tokio::test]
async fn refused_token_on_reconnect_ends_the_subscription() {
    const SUBSCRIBE_TOKEN: &str = "/v1/rt/subscribe";
    let channel = "private:ledger:transfers:2305843009213693953:proto";
    let ws = Centrifugo::spawn().await;
    let refusing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let api_refusing = refusing.clone();
    let api = ApiMock::spawn(move |path| {
        if path == SUBSCRIBE_TOKEN && api_refusing.load(Ordering::SeqCst) {
            (
                403,
                r#"{"code":"permission_denied","message":"no"}"#.to_owned(),
            )
        } else {
            (200, r#"{"token":"t"}"#.to_owned())
        }
    })
    .await;
    let credentials = polyester::auth::Credentials::new(
        "ak_test",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )
    .unwrap();
    let client = RealtimeClient::new(ws.url.clone(), api.url.clone(), Some(credentials), None)
        .allow_insecure_http(true);
    let mut sub = client.subscribe_raw(channel).await.expect("subscribe");
    ws.await_subscribed(channel).await;

    refusing.store(true, Ordering::SeqCst);
    ws.drop_connection(channel);
    assert_eq!(next_events(&mut sub, 1).await, vec![DISCONNECTED]);
    let ended = tokio::time::timeout(WAIT, sub.recv_result())
        .await
        .expect("the refusal ends the subscription");
    assert!(
        matches!(
            &ended,
            Err(polyester::Error::Auth { .. }
                | polyester::Error::ApiKeyRejected { .. }
                | polyester::Error::PermissionDenied { .. })
        ),
        "{ended:?}"
    );
    assert!(!sub.is_alive());
}

/// Closing a subscription while it reconnects ends it cleanly: the lost
/// connection it was retrying is no error of the stream.
#[tokio::test]
async fn close_while_reconnecting_ends_cleanly() {
    let ws = Centrifugo::spawn().await;
    let mut sub = subscribe(&ws).await;

    ws.stop_confirming();
    ws.drop_connection(CHANNEL);
    assert_eq!(next_events(&mut sub, 1).await, vec![DISCONNECTED]);
    sub.close();
    let end = tokio::time::timeout(WAIT, sub.recv_result())
        .await
        .expect("closed");
    assert!(matches!(end, Ok(None)), "{end:?}");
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

/// A batched subscription on a queue of `max_queue`, three items per
/// publication.
async fn subscribe_batched(ws: &Centrifugo, max_queue: usize) -> TypedSubscription<Vec<u8>> {
    let client = RealtimeClient::new(ws.url.clone(), "", None, Some(max_queue));
    let sub = client
        .subscribe_proto_batch(CHANNEL, |bytes: &[u8]| {
            Ok(vec![
                Ok(bytes.to_vec()),
                Ok(bytes.to_vec()),
                Ok(bytes.to_vec()),
            ])
        })
        .await
        .expect("subscribe");
    ws.await_subscribed(CHANNEL).await;
    sub
}

/// Waits until the resubscribe was answered, reading nothing meanwhile: the
/// drop marker stays in the queue while the subscription recovers.
async fn await_resume_unread(ws: &Centrifugo) {
    ws.await_subscribed(CHANNEL).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
}

/// A recovered set whose items do not fit in the subscription's free queue
/// space is not delivered: the resume is a gap, not an overflow that ends the
/// stream. A batched channel carries several items per publication.
#[tokio::test]
async fn recovered_set_larger_than_the_queue_is_a_gap() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let mut sub = subscribe_batched(&ws, 7).await;

    ws.publish(CHANNEL, b"p1");
    assert_eq!(next_events(&mut sub, 3).await, vec![publication("p1"); 3]);
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p2");
    ws.publish(CHANNEL, b"p3");
    await_resume_unread(&ws).await;
    // The unread drop marker leaves six slots: six recovered items and the
    // resume marker do not fit.
    assert_eq!(next_events(&mut sub, 2).await, vec![DISCONNECTED, GAP]);
    ws.publish(CHANNEL, b"p4");
    assert_eq!(next_events(&mut sub, 3).await, vec![publication("p4"); 3]);
    assert!(sub.err().is_none(), "{:?}", sub.err());
}

/// A recovered set that, with its resume marker, exactly fills the free queue
/// space is delivered.
#[tokio::test]
async fn recovered_set_that_exactly_fits_the_queue_is_delivered() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let mut sub = subscribe_batched(&ws, 8).await;

    ws.publish(CHANNEL, b"p1");
    assert_eq!(next_events(&mut sub, 3).await, vec![publication("p1"); 3]);
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p2");
    ws.publish(CHANNEL, b"p3");
    await_resume_unread(&ws).await;
    // The unread drop marker leaves seven slots: six recovered items and the
    // resume marker fill them exactly.
    let mut want = vec![DISCONNECTED];
    want.extend(vec![publication("p2"); 3]);
    want.extend(vec![publication("p3"); 3]);
    want.push(RECOVERED);
    assert_eq!(next_events(&mut sub, 8).await, want);
}

/// A live publication that does not decode was not delivered: the
/// subscription reconnects without recovering past it, and the resume is a
/// gap.
#[tokio::test]
async fn undecodable_live_publication_is_a_gap() {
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
    ws.publish(CHANNEL, b"bad");
    assert_eq!(
        next_events(&mut sub, 3).await,
        vec![publication("p1"), DISCONNECTED, GAP]
    );
    assert_eq!(ws.subscribe_requests()[1], plain(), "no recovery past it");
    ws.publish(CHANNEL, b"p3");
    assert_eq!(next_events(&mut sub, 1).await, vec![publication("p3")]);
}
