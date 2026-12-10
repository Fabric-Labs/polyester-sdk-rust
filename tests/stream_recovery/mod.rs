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
    /// The publications read: buffered or applied.
    reads: Arc<AtomicUsize>,
}

async fn managed(ws: &Centrifugo) -> Managed {
    managed_holding(ws, None).await
}

/// A started managed stream whose second snapshot fetch, when `hold` is
/// given, waits until `hold` is notified.
async fn managed_holding(ws: &Centrifugo, hold: Option<Arc<tokio::sync::Notify>>) -> Managed {
    let managed = new_managed(ws, &[2], hold);
    managed.stream.start().await.expect("initial snapshot");
    managed
}

/// A managed stream, not started, whose snapshot fetches numbered in
/// `hold_at`, when `hold` is given, each wait until `hold` is notified.
fn new_managed(
    ws: &Centrifugo,
    hold_at: &[usize],
    hold: Option<Arc<tokio::sync::Notify>>,
) -> Managed {
    new_managed_failing(ws, hold_at, hold, None)
}

/// `new_managed`, whose snapshot fetches from number `fail_from` on fail.
fn new_managed_failing(
    ws: &Centrifugo,
    hold_at: &[usize],
    hold: Option<Arc<tokio::sync::Notify>>,
    fail_from: Option<usize>,
) -> Managed {
    let hold_at = hold_at.to_vec();
    let reads = Arc::new(AtomicUsize::new(0));
    let read_count = reads.clone();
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
            let hold = hold.clone().filter(|_| hold_at.contains(&n));
            let fails = fail_from.is_some_and(|from| n >= from);
            async move {
                if let Some(hold) = hold {
                    hold.notified().await;
                }
                if fails {
                    return Err(polyester::Error::transport("snapshot unavailable"));
                }
                Ok(format!("snapshot {n}"))
            }
            .boxed()
        }),
        read_publication: Arc::new(move |p| {
            read_count.fetch_add(1, Ordering::SeqCst);
            vec![p]
        }),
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
    Managed {
        stream,
        applied,
        fetches,
        reconnects,
        reads,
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

/// A second gap while a refresh waits on its fetch discards that refresh's
/// snapshot, which predates the gap: it is never applied, with publications
/// after the gap merged into it. The second gap's refresh takes them.
#[tokio::test]
async fn managed_stream_discards_a_snapshot_older_than_a_second_gap() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Expired);
    let release = Arc::new(tokio::sync::Notify::new());
    let managed = managed_holding(&ws, Some(release.clone())).await;
    ws.await_subscribed(CHANNEL).await;
    ws.publish(CHANNEL, b"a");
    managed.await_applied(&["snapshot 1", "a"]).await;

    ws.drop_connection(CHANNEL);
    ws.await_subscribed(CHANNEL).await;
    wait_until(|| managed.fetches.load(Ordering::SeqCst) == 2).await;
    ws.drop_connection(CHANNEL);
    ws.await_subscribed(CHANNEL).await;
    wait_until(|| managed.reconnects.load(Ordering::SeqCst) == 2).await;
    ws.publish(CHANNEL, b"b");
    release.notify_one();

    managed
        .await_applied(&["snapshot 1", "a", "snapshot 3", "b"])
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    managed
        .await_applied(&["snapshot 1", "a", "snapshot 3", "b"])
        .await;
}

/// A gap discards a refresh `request_refresh()` began before it: its
/// snapshot predates the publications after the gap, which go into the gap's
/// refresh instead.
#[tokio::test]
async fn managed_stream_gap_discards_a_requested_refresh_in_flight() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Expired);
    let release = Arc::new(tokio::sync::Notify::new());
    let managed = managed_holding(&ws, Some(release.clone())).await;
    ws.await_subscribed(CHANNEL).await;
    managed.stream.request_refresh();
    wait_until(|| managed.fetches.load(Ordering::SeqCst) == 2).await;

    ws.drop_connection(CHANNEL);
    ws.await_subscribed(CHANNEL).await;
    wait_until(|| managed.reconnects.load(Ordering::SeqCst) == 1).await;
    ws.publish(CHANNEL, b"x");
    wait_until(|| managed.reads.load(Ordering::SeqCst) == 1).await;
    release.notify_one();

    managed
        .await_applied(&["snapshot 1", "snapshot 3", "x"])
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    managed
        .await_applied(&["snapshot 1", "snapshot 3", "x"])
        .await;
}

/// A gap during start()'s first fetch discards that fetch's snapshot:
/// start() returns ready only once a snapshot newer than the gap is applied.
#[tokio::test]
async fn managed_start_returns_ready_with_a_snapshot_newer_than_a_gap_during_its_fetch() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Expired);
    let release = Arc::new(tokio::sync::Notify::new());
    // The first fetch and the gap's both wait to be released.
    let managed = new_managed(&ws, &[1, 2], Some(release.clone()));
    let starting = managed.stream.clone();
    let started = tokio::spawn(async move { starting.start().await });
    ws.await_subscribed(CHANNEL).await;
    wait_until(|| managed.fetches.load(Ordering::SeqCst) == 1).await;

    ws.drop_connection(CHANNEL);
    ws.await_subscribed(CHANNEL).await;
    wait_until(|| managed.reconnects.load(Ordering::SeqCst) == 1).await;
    ws.publish(CHANNEL, b"x");
    wait_until(|| managed.reads.load(Ordering::SeqCst) == 1).await;
    release.notify_one();
    // start()'s snapshot is discarded: it waits for the gap's.
    wait_until(|| managed.fetches.load(Ordering::SeqCst) == 2).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !started.is_finished(),
        "start returned before the gap's snapshot"
    );
    release.notify_one();

    tokio::time::timeout(WAIT, started)
        .await
        .expect("start returns")
        .unwrap()
        .expect("start");
    assert!(managed.stream.is_ready(), "start returned before ready");
    let applied = managed.applied.lock().unwrap().clone();
    assert_eq!(applied, ["snapshot 2", "x"], "applied when start returned");
}

/// A refresh_snapshot() a gap superseded mid-fetch returns Ok only once the
/// gap's newer snapshot is applied and the stream is ready.
#[tokio::test]
async fn managed_refresh_snapshot_superseded_by_a_gap_returns_with_the_newer_snapshot() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Expired);
    // The manual refresh's fetch and the gap's both wait to be released.
    let release = Arc::new(tokio::sync::Notify::new());
    let managed = new_managed(&ws, &[2, 3], Some(release.clone()));
    managed.stream.start().await.expect("start");
    ws.await_subscribed(CHANNEL).await;
    let refreshing = managed.stream.clone();
    let refreshed = tokio::spawn(async move { refreshing.refresh_snapshot().await });
    wait_until(|| managed.fetches.load(Ordering::SeqCst) == 2).await;

    ws.drop_connection(CHANNEL);
    ws.await_subscribed(CHANNEL).await;
    wait_until(|| managed.reconnects.load(Ordering::SeqCst) == 1).await;
    ws.publish(CHANNEL, b"x");
    wait_until(|| managed.reads.load(Ordering::SeqCst) == 1).await;
    release.notify_one();
    // The manual refresh's snapshot is discarded: it waits for the gap's.
    wait_until(|| managed.fetches.load(Ordering::SeqCst) == 3).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !refreshed.is_finished(),
        "refresh_snapshot returned before the gap's snapshot"
    );
    release.notify_one();

    tokio::time::timeout(WAIT, refreshed)
        .await
        .expect("refresh_snapshot returns")
        .unwrap()
        .expect("refresh");
    assert!(managed.stream.is_ready());
    assert!(managed.stream.err().is_none(), "{:?}", managed.stream.err());
    let applied = managed.applied.lock().unwrap().clone();
    assert!(
        applied.starts_with(&["snapshot 1".into(), "snapshot 3".into(), "x".into()]),
        "applied {applied:?}, want it to start with snapshot 1, snapshot 3, x"
    );
}

/// A refresh_snapshot() waiting for a gap's snapshot returns the failure
/// that stops the stream meanwhile: here every refresh after the gap fails.
#[tokio::test]
async fn managed_refresh_snapshot_waiting_returns_the_failure_that_stops_the_stream() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Expired);
    let release = Arc::new(tokio::sync::Notify::new());
    let managed = new_managed_failing(&ws, &[2], Some(release.clone()), Some(3));
    managed.stream.start().await.expect("start");
    ws.await_subscribed(CHANNEL).await;
    let refreshing = managed.stream.clone();
    let refreshed = tokio::spawn(async move { refreshing.refresh_snapshot().await });
    wait_until(|| managed.fetches.load(Ordering::SeqCst) == 2).await;
    ws.drop_connection(CHANNEL);
    ws.await_subscribed(CHANNEL).await;
    wait_until(|| managed.reconnects.load(Ordering::SeqCst) == 1).await;

    // Its snapshot is discarded: it waits for the gap's, whose fetches fail.
    release.notify_one();

    let result = tokio::time::timeout(WAIT, refreshed)
        .await
        .expect("refresh_snapshot returns")
        .unwrap();
    assert!(result.is_err(), "refresh_snapshot returned {result:?}");
    wait_until(|| managed.stream.is_disposed()).await;
    assert!(!managed.stream.is_ready());
}

/// A start() waiting for a gap's snapshot returns the failure that stops
/// the stream meanwhile: here every refresh after the gap fails.
#[tokio::test]
async fn managed_start_waiting_returns_the_failure_that_stops_the_stream() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Expired);
    let release = Arc::new(tokio::sync::Notify::new());
    let managed = new_managed_failing(&ws, &[1], Some(release.clone()), Some(2));
    let starting = managed.stream.clone();
    let started = tokio::spawn(async move { starting.start().await });
    ws.await_subscribed(CHANNEL).await;
    wait_until(|| managed.fetches.load(Ordering::SeqCst) == 1).await;
    ws.drop_connection(CHANNEL);
    ws.await_subscribed(CHANNEL).await;
    wait_until(|| managed.reconnects.load(Ordering::SeqCst) == 1).await;

    // Its snapshot is discarded: it waits for the gap's, whose fetches fail.
    release.notify_one();

    let result = tokio::time::timeout(WAIT, started)
        .await
        .expect("start returns")
        .unwrap();
    assert!(result.is_err(), "start returned {result:?}");
    // The gap's retry waits at least 200 ms before it fails the stream.
    wait_until(|| managed.stream.is_disposed()).await;
}

/// A refresh_snapshot() dropped during its own fetch requests another
/// refresh, so the stream does not stay unready with none in flight.
#[tokio::test]
async fn managed_refresh_snapshot_dropped_mid_fetch_requests_another() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let release = Arc::new(tokio::sync::Notify::new());
    let managed = new_managed(&ws, &[2], Some(release.clone()));
    managed.stream.start().await.expect("start");
    ws.await_subscribed(CHANNEL).await;
    let refreshing = managed.stream.clone();
    let refreshed = tokio::spawn(async move { refreshing.refresh_snapshot().await });
    wait_until(|| managed.fetches.load(Ordering::SeqCst) == 2).await;

    refreshed.abort();
    let _ = refreshed.await;

    wait_until(|| managed.stream.is_ready()).await;
    let applied = managed.applied.lock().unwrap().clone();
    assert!(
        applied.contains(&"snapshot 3".to_owned()),
        "applied {applied:?}"
    );
}

/// A refresh_snapshot() dropped after a gap or a request_refresh()
/// superseded it starts no refresh of its own: the newer refresh brings the
/// snapshot, with no extra fetch.
#[tokio::test]
async fn managed_refresh_snapshot_dropped_after_being_superseded_fetches_no_more() {
    for superseded_by in ["gap", "request_refresh"] {
        let ws = Centrifugo::spawn().await;
        ws.keep_history(CHANNEL, "e1", Recovery::Expired);
        let release = Arc::new(tokio::sync::Notify::new());
        let managed = new_managed(&ws, &[2], Some(release.clone()));
        managed.stream.start().await.expect("start");
        ws.await_subscribed(CHANNEL).await;
        let refreshing = managed.stream.clone();
        let refreshed = tokio::spawn(async move { refreshing.refresh_snapshot().await });
        wait_until(|| managed.fetches.load(Ordering::SeqCst) == 2).await;
        if superseded_by == "gap" {
            ws.drop_connection(CHANNEL);
            ws.await_subscribed(CHANNEL).await;
            wait_until(|| managed.reconnects.load(Ordering::SeqCst) == 1).await;
        } else {
            managed.stream.request_refresh();
        }

        refreshed.abort();
        let _ = refreshed.await;

        wait_until(|| managed.stream.is_ready()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            managed.fetches.load(Ordering::SeqCst),
            3,
            "superseded by {superseded_by}: start, the dropped refresh, the newer one"
        );
        assert!(managed.stream.is_ready(), "superseded by {superseded_by}");
    }
}

/// refresh_snapshot() called in a timeout loop that drops each call during
/// its slow fetch: the refreshes its drops start are no publication gaps, so
/// they never fail the stream for not converging, and a call given the time
/// ends with a fresh snapshot.
#[tokio::test]
async fn managed_refresh_snapshot_timeout_loop_keeps_the_stream_running() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let fetches = Arc::new(AtomicUsize::new(0));
    let fetch_count = fetches.clone();
    let stream: SnapshotThenStream<String, Vec<u8>> =
        SnapshotThenStream::new(SnapshotThenStreamConfig {
            client: RealtimeClient::new(ws.url.clone(), "", None, None),
            channel: CHANNEL.into(),
            decode: Arc::new(|bytes: &[u8]| Ok(bytes.to_vec())),
            fetch_snapshot: Arc::new(move || {
                let n = fetch_count.fetch_add(1, Ordering::SeqCst) + 1;
                async move {
                    if n > 1 {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                    }
                    Ok(format!("snapshot {n}"))
                }
                .boxed()
            }),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_snapshot, _pending| {}),
            apply_live_publications: Arc::new(|_publications| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: None,
            on_error: None,
        });
    stream.start().await.expect("start");
    ws.await_subscribed(CHANNEL).await;

    for _ in 0..12 {
        let _ = tokio::time::timeout(Duration::from_millis(100), stream.refresh_snapshot()).await;
        assert!(!stream.is_disposed(), "err() = {:?}", stream.err());
    }

    tokio::time::timeout(WAIT, stream.refresh_snapshot())
        .await
        .expect("refresh_snapshot returns")
        .expect("refresh");
    assert!(stream.is_ready());
    assert!(!stream.is_disposed());
}

async fn wait_until(done: impl Fn() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("in time");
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
