//! A reconnect refused for good ends a subscription and a managed stream with
//! that refusal: Centrifugo refusing the subscribe, the token API refusing
//! the token, or the token API redirecting the token request, which the SDK
//! never follows. Retrying cannot change any of them.

use crate::centrifugo::{ApiMock, Centrifugo, Recovery};
use futures_util::FutureExt;
use polyester::Error;
use polyester::realtime::{
    Client as RealtimeClient, SnapshotThenStream, SnapshotThenStreamConfig, SubscriptionEvent,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;
use tokio::sync::Notify;

const CHANNEL: &str = "public:spot:trades:1:proto";
const PRIVATE: &str = "private:ledger:transfers:2305843009213693953:proto";
const SUBSCRIBE_TOKEN: &str = "/v1/rt/subscribe";
const WAIT: Duration = Duration::from_secs(10);

/// A token API that answers subscription tokens with `status`: 200 with a
/// token, else that status.
async fn token_api(status: Arc<AtomicU16>) -> ApiMock {
    ApiMock::spawn(move |path| match status.load(Ordering::SeqCst) {
        200 => (200, r#"{"token":"t"}"#.to_owned()),
        403 if path == SUBSCRIBE_TOKEN => (
            403,
            r#"{"code":"permission_denied","message":"no"}"#.to_owned(),
        ),
        other if path == SUBSCRIBE_TOKEN => (other, String::new()),
        _ => (200, r#"{"token":"t"}"#.to_owned()),
    })
    .await
}

fn private_client(ws: &Centrifugo, api: &ApiMock) -> RealtimeClient {
    let credentials = polyester::auth::Credentials::new(
        "ak_test",
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    )
    .unwrap();
    RealtimeClient::new(ws.url.clone(), api.url.clone(), Some(credentials), None)
        .allow_insecure_http(true)
}

fn is_redirect_refusal(err: &Error) -> bool {
    matches!(err, Error::RedirectRefused { status: 307, .. })
}

/// A stream that fetches `snapshot` at once, or, when `fetching` is given,
/// a snapshot that never comes, notifying `fetching` as it starts.
fn stream(
    client: RealtimeClient,
    channel: &str,
    fetching: Option<Arc<Notify>>,
) -> SnapshotThenStream<String, Vec<u8>> {
    SnapshotThenStream::new(SnapshotThenStreamConfig {
        client,
        channel: channel.into(),
        decode: Arc::new(|bytes: &[u8]| Ok(bytes.to_vec())),
        fetch_snapshot: Arc::new(move || match &fetching {
            Some(fetching) => {
                fetching.notify_one();
                std::future::pending().boxed()
            }
            None => async { Ok("snapshot".to_owned()) }.boxed(),
        }),
        read_publication: Arc::new(|p| vec![p]),
        apply_snapshot: Arc::new(|_snapshot, _pending| {}),
        apply_live_publications: Arc::new(|_publications| {}),
        apply_drained_publications: None,
        max_buffered: 8,
        on_reconnect: None,
        on_snapshot_refresh: None,
        on_error: None,
    })
}

async fn await_disposed(stream: &SnapshotThenStream<String, Vec<u8>>) {
    let stopped = tokio::time::timeout(WAIT, async {
        while !stream.is_disposed() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(
        stopped.is_ok(),
        "the stream kept resubscribing; err() = {:?}",
        stream.err()
    );
}

#[tokio::test]
async fn redirected_token_on_reconnect_ends_the_subscription() {
    let ws = Centrifugo::spawn().await;
    let status = Arc::new(AtomicU16::new(200));
    let api = token_api(status.clone()).await;
    let client = private_client(&ws, &api);
    let mut sub = client.subscribe_raw(PRIVATE).await.expect("subscribe");
    ws.await_subscribed(PRIVATE).await;

    status.store(307, Ordering::SeqCst);
    ws.drop_connection(PRIVATE);
    let disconnected = tokio::time::timeout(WAIT, sub.recv_result()).await;
    assert!(
        matches!(disconnected, Ok(Ok(Some(SubscriptionEvent::Disconnected)))),
        "{disconnected:?}"
    );
    let ended = tokio::time::timeout(WAIT, sub.recv_result())
        .await
        .expect("the redirect ends the subscription");
    assert!(
        matches!(&ended, Err(err) if is_redirect_refusal(err)),
        "{ended:?}"
    );
    assert!(!sub.is_alive());
    assert_eq!(api.count(SUBSCRIBE_TOKEN), 2, "one token, one redirect");
}

#[tokio::test]
async fn managed_stream_refused_during_its_first_fetch_fails_start() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let fetching = Arc::new(Notify::new());
    let stream = stream(
        RealtimeClient::new(ws.url.clone(), "", None, None),
        CHANNEL,
        Some(fetching.clone()),
    );
    let starting = stream.clone();
    let started = tokio::spawn(async move { starting.start().await });
    ws.await_subscribed(CHANNEL).await;
    fetching.notified().await;

    ws.refuse_subscribes(|_| Some(103));
    ws.drop_connection(CHANNEL);

    let result = tokio::time::timeout(WAIT, started)
        .await
        .expect("a refusal ends start")
        .unwrap();
    let err = result.expect_err("refused");
    assert!(err.to_string().contains("centrifugo error 103"), "{err}");
    assert_eq!(
        stream.err().map(|err| err.to_string()),
        Some(err.to_string())
    );
    assert!(stream.is_disposed());
}

#[tokio::test]
async fn managed_stream_with_a_token_refused_on_reconnect_ends() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(PRIVATE, "e1", Recovery::Normal);
    let status = Arc::new(AtomicU16::new(200));
    let api = token_api(status.clone()).await;
    let stream = stream(private_client(&ws, &api), PRIVATE, None);
    stream.start().await.expect("start");
    ws.await_subscribed(PRIVATE).await;

    status.store(403, Ordering::SeqCst);
    ws.drop_connection(PRIVATE);

    await_disposed(&stream).await;
    assert!(
        matches!(
            stream.err(),
            Some(
                Error::Auth { .. } | Error::ApiKeyRejected { .. } | Error::PermissionDenied { .. }
            )
        ),
        "{:?}",
        stream.err()
    );
}

/// A redirect ends the stream at once: it never subscribes again, so a token
/// API that would then refuse is never asked.
#[tokio::test]
async fn managed_stream_with_a_token_redirected_on_reconnect_ends() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(PRIVATE, "e1", Recovery::Normal);
    let status = Arc::new(AtomicU16::new(200));
    let api = token_api(status.clone()).await;
    let stream = stream(private_client(&ws, &api), PRIVATE, None);
    stream.start().await.expect("start");
    ws.await_subscribed(PRIVATE).await;
    let before = api.count(SUBSCRIBE_TOKEN);

    status.store(307, Ordering::SeqCst);
    ws.drop_connection(PRIVATE);

    await_disposed(&stream).await;
    let err = stream.err();
    assert!(
        matches!(&err, Some(err) if is_redirect_refusal(err)),
        "{err:?}"
    );
    assert_eq!(api.count(SUBSCRIBE_TOKEN), before + 1);
}

/// A managed stream whose first subscribe is refused does not start, and does
/// not keep subscribing either.
#[tokio::test]
async fn managed_stream_whose_first_subscribe_is_refused_ends() {
    let ws = Centrifugo::spawn().await;
    let status = Arc::new(AtomicU16::new(403));
    let api = token_api(status.clone()).await;
    let stream = stream(private_client(&ws, &api), PRIVATE, None);

    let err = stream.start().await.expect_err("refused");
    assert!(matches!(err, Error::PermissionDenied { .. }), "{err:?}");
    assert!(stream.is_disposed());
    assert_eq!(
        stream.err().map(|err| err.to_string()),
        Some(err.to_string())
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(api.count(SUBSCRIBE_TOKEN), 1);
}

/// A refusal while a gap's refresh fetch is in flight ends the stream at once,
/// without waiting for that fetch, which here never returns: nothing is
/// applied after it.
#[tokio::test]
async fn managed_stream_refused_during_a_gap_refresh_ends() {
    let ws = Centrifugo::spawn().await;
    ws.keep_history(CHANNEL, "e1", Recovery::Normal);
    let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let refreshed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let refetching = Arc::new(Notify::new());
    let stream = {
        let fetches = fetches.clone();
        let refreshed = refreshed.clone();
        let refetching = refetching.clone();
        SnapshotThenStream::new(SnapshotThenStreamConfig {
            client: RealtimeClient::new(ws.url.clone(), "", None, None),
            channel: CHANNEL.into(),
            decode: Arc::new(|bytes: &[u8]| Ok(bytes.to_vec())),
            fetch_snapshot: Arc::new(move || {
                if fetches.fetch_add(1, Ordering::SeqCst) == 0 {
                    return async { Ok("snapshot".to_owned()) }.boxed();
                }
                refetching.notify_one();
                std::future::pending().boxed()
            }),
            read_publication: Arc::new(|p| vec![p]),
            apply_snapshot: Arc::new(|_snapshot, _pending| {}),
            apply_live_publications: Arc::new(|_publications| {}),
            apply_drained_publications: None,
            max_buffered: 8,
            on_reconnect: None,
            on_snapshot_refresh: Some(Arc::new(move || {
                refreshed.fetch_add(1, Ordering::SeqCst);
            })),
            on_error: None,
        })
    };
    stream.start().await.expect("start");
    ws.await_subscribed(CHANNEL).await;

    // A gap: the stream restarted while the connection was down.
    ws.restart_stream(CHANNEL, "e2");
    ws.drop_connection(CHANNEL);
    ws.await_subscribed(CHANNEL).await;
    tokio::time::timeout(WAIT, refetching.notified())
        .await
        .expect("the gap refreshes the snapshot");

    ws.refuse_subscribes(|_| Some(103));
    ws.drop_connection(CHANNEL);

    await_disposed(&stream).await;
    let err = stream.err();
    assert!(
        matches!(&err, Some(err) if err.to_string().contains("centrifugo error 103")),
        "{err:?}"
    );
    assert_eq!(
        refreshed.load(Ordering::SeqCst),
        1,
        "only the first snapshot"
    );
}
