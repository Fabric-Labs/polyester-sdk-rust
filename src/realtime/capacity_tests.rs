//! A recovered set and the subscription's free queue space, against the
//! Centrifugo-shaped test socket that keeps history.
//!
//! Each test leaves the drop marker unread and waits until the subscription
//! has queued a second item after it. The subscription measures its free space
//! after a resubscribe before it queues anything, so by then that measurement
//! saw exactly the drop marker in the queue: the free space is known without
//! depending on timing.

use super::resubscribe::centrifugo::{Centrifugo, Recovery, SubscribeRequest};
use super::*;

const CHANNEL: &str = "public:spot:trades:1:proto";
const WAIT: Duration = Duration::from_secs(10);

type Event = SubscriptionEvent<Vec<u8>>;

fn publication(payload: &str) -> Event {
    SubscriptionEvent::Publication(payload.as_bytes().to_vec())
}

const DISCONNECTED: Event = SubscriptionEvent::Disconnected;
const RECOVERED: Event = SubscriptionEvent::Resumed { recovered: true };
const GAP: Event = SubscriptionEvent::Resumed { recovered: false };

/// A batched subscription on a queue of `max_queue`; each publication decodes
/// to `members`.
async fn subscribe_batched(
    ws: &Centrifugo,
    max_queue: usize,
    members: fn(&[u8]) -> Vec<Result<Vec<u8>>>,
) -> TypedSubscription<Vec<u8>> {
    let client = Client::new(ws.url.clone(), "", None, Some(max_queue));
    let sub = client
        .subscribe_proto_batch(CHANNEL, move |bytes: &[u8]| Ok(members(bytes)))
        .await
        .expect("subscribe");
    ws.await_subscribed(CHANNEL).await;
    sub
}

fn three(bytes: &[u8]) -> Vec<Result<Vec<u8>>> {
    vec![Ok(bytes.to_vec()), Ok(bytes.to_vec()), Ok(bytes.to_vec())]
}

/// Waits, reading nothing, until the subscription queued an item after the
/// drop marker: its free-space measurement for the resume is behind it.
async fn await_resume_measured(sub: &TypedSubscription<Vec<u8>>) {
    tokio::time::timeout(WAIT, async {
        while sub.rx.len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the subscription resumed");
}

/// The next `n` events, then nothing more for a moment.
async fn next_events(sub: &mut TypedSubscription<Vec<u8>>, n: usize) -> Vec<Event> {
    let mut events = Vec::with_capacity(n);
    for _ in 0..n {
        let event = tokio::time::timeout(WAIT, sub.recv_result())
            .await
            .unwrap_or_else(|_| panic!("event {} of {n}: {events:?}", events.len() + 1))
            .expect("no terminal error")
            .expect("subscription open");
        events.push(event);
    }
    let extra = tokio::time::timeout(Duration::from_millis(200), sub.recv()).await;
    assert!(extra.is_err(), "after {events:?}, unexpected {extra:?}");
    events
}

/// A recovered set whose items, with the resume marker, need one slot more
/// than the subscription's free queue space is not delivered: the resume is a
/// gap, not an overflow that ends the stream. A batched channel carries several
/// items per publication.
#[tokio::test]
async fn recovered_set_one_slot_over_the_queue_is_a_gap() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let mut sub = subscribe_batched(&ws, 7, three).await;

    ws.publish(CHANNEL, b"p1");
    assert_eq!(next_events(&mut sub, 3).await, vec![publication("p1"); 3]);
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p2");
    ws.publish(CHANNEL, b"p3");
    await_resume_measured(&sub).await;
    // The unread drop marker leaves six slots: six recovered items and the
    // resume marker need seven.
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
    let mut sub = subscribe_batched(&ws, 8, three).await;

    ws.publish(CHANNEL, b"p1");
    assert_eq!(next_events(&mut sub, 3).await, vec![publication("p1"); 3]);
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p2");
    ws.publish(CHANNEL, b"p3");
    await_resume_measured(&sub).await;
    // Seven slots: six recovered items and the resume marker fill them.
    let mut want = vec![DISCONNECTED];
    want.extend(vec![publication("p2"); 3]);
    want.extend(vec![publication("p3"); 3]);
    want.push(RECOVERED);
    assert_eq!(next_events(&mut sub, 8).await, want);
}

/// After a resume that was a gap because the recovered set did not fit the
/// queue, the stream continues from the server's position: the next drop
/// recovers from there, not from before the gap.
#[tokio::test]
async fn capacity_gap_continues_from_the_servers_position() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let mut sub = subscribe_batched(&ws, 7, three).await;

    ws.publish(CHANNEL, b"p1");
    assert_eq!(next_events(&mut sub, 3).await, vec![publication("p1"); 3]);
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p2");
    ws.publish(CHANNEL, b"p3");
    await_resume_measured(&sub).await;
    assert_eq!(next_events(&mut sub, 2).await, vec![DISCONNECTED, GAP]);

    // Nothing published while away this time: a recovered resume, asked from
    // the server's offset after the gap.
    ws.drop_connection(CHANNEL);
    assert_eq!(
        next_events(&mut sub, 2).await,
        vec![DISCONNECTED, RECOVERED]
    );
    assert_eq!(
        ws.subscribe_requests()[2],
        SubscribeRequest {
            channel: CHANNEL.to_owned(),
            recover: true,
            epoch: "e1".to_owned(),
            offset: 3,
        }
    );
}

/// Only the members that decode take queue space: a recovered batch's
/// undecodable members do not count against the free space.
#[tokio::test]
async fn undecodable_batch_members_do_not_count_against_the_queue() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let mut sub = subscribe_batched(&ws, 6, |bytes| {
        vec![
            Ok(bytes.to_vec()),
            Ok(bytes.to_vec()),
            Err(Error::realtime("undecodable member")),
        ]
    })
    .await;

    ws.publish(CHANNEL, b"p1");
    assert_eq!(next_events(&mut sub, 2).await, vec![publication("p1"); 2]);
    ws.drop_connection(CHANNEL);
    ws.publish(CHANNEL, b"p2");
    ws.publish(CHANNEL, b"p3");
    await_resume_measured(&sub).await;
    // The unread drop marker leaves five slots: four decoded members and the
    // resume marker fit; the two undecodable ones take none.
    assert_eq!(
        next_events(&mut sub, 6).await,
        vec![
            DISCONNECTED,
            publication("p2"),
            publication("p2"),
            publication("p3"),
            publication("p3"),
            RECOVERED,
        ]
    );
}
