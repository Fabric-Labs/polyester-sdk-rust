//! Private realtime channel names carry the account as the REST spells it,
//! `acc_` and its base58 public ID, in the subscription token request
//! (`GET /v1/rt/subscribe?channel=...`). Callers pass the bare base58 ID or
//! the API's `acc_` spelling of it, explicitly or as the configured default;
//! the channel always names it with one `acc_`. The API refuses a channel
//! with a bare ID.

use super::hardening_support::{HttpScript, MockHttpServer, MockWsServer};
use polyester::codecs::format_id;
use polyester::{Client, Config, Error};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const ACCOUNT: u64 = 2_305_843_009_213_693_953;

/// A client whose token API answers every request, recording the channel of
/// each subscription token it is asked for, and whose realtime server accepts
/// the connect and one subscribe.
async fn recording_client(
    default_account_id: Option<String>,
) -> (
    Client,
    Arc<Mutex<Vec<String>>>,
    MockHttpServer,
    MockWsServer,
) {
    let channels = Arc::new(Mutex::new(Vec::new()));
    let log = channels.clone();
    let http = MockHttpServer::spawn(move |req| {
        if req.path == "/v1/rt/subscribe"
            && let Some(channel) = req.query.strip_prefix("channel=")
        {
            log.lock().unwrap().push(channel.replace("%3A", ":"));
        }
        if req.path == "/v1/rt/token" || req.path.starts_with("/v1/rt/subscribe") {
            HttpScript::Json {
                status: 200,
                body: br#"{"token":"t"}"#.to_vec(),
            }
        } else {
            HttpScript::NotFound
        }
    })
    .await;
    let ws = MockWsServer::spawn_centrifugo_public(Arc::new(AtomicUsize::new(0))).await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        ws_url: Some(ws.ws_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        default_account_id,
        hydrate_catalogs: false,
        timeout: Duration::from_secs(2),
        ..Default::default()
    })
    .expect("client");
    (client, channels, http, ws)
}

type Subscribe = for<'a> fn(
    &'a Client,
    Option<&'a str>,
) -> Pin<Box<dyn Future<Output = Result<(), Error>> + 'a>>;

macro_rules! private {
    ($($service:ident).+) => {{
        let subscribe: Subscribe = |client, account| {
            Box::pin(async move {
                client.$($service).+(account).await.map(|sub| sub.close())
            })
        };
        subscribe
    }};
}

/// Every private channel this SDK subscribes to, with the channel it must
/// request for account `acc_<id>`.
fn private_channels() -> Vec<(&'static str, Subscribe)> {
    vec![
        (
            "private:ledger:balances:{}:proto",
            private!(balances.subscribe),
        ),
        (
            "private:ledger:transfers:{}:proto",
            private!(transfers.subscribe),
        ),
        ("private:spot:trades:{}:proto", private!(trades.subscribe)),
        (
            "private:spot:triggers:{}:proto",
            private!(triggers.subscribe),
        ),
        (
            "private:spot:triggers:events:{}:proto",
            private!(triggers.subscribe_events),
        ),
        (
            "private:auth:subaccounts:{}:proto",
            private!(sub_accounts.subscribe),
        ),
        (
            "private:auth:api-keys:{}:proto",
            private!(sub_accounts.subscribe_api_keys),
        ),
        (
            "private:auth:api-keys:{}:proto",
            private!(api_keys.subscribe),
        ),
        (
            "private:auth:subaccount-policies:{}:proto",
            private!(policies.subscribe),
        ),
        (
            "private:auth:subaccount-policies:{}:proto",
            private!(policies.subscribe_subaccount_policies),
        ),
        (
            "private:auth:api-policies:{}:proto",
            private!(policies.subscribe_api_policies),
        ),
        (
            "private:auth:address-books:{}:proto",
            private!(address_book.subscribe),
        ),
        (
            "private:auth:address-books:{}:proto",
            private!(address_book.subscribe_view_invalidations),
        ),
    ]
}

#[tokio::test]
async fn private_channels_name_the_account_with_its_acc_prefix() {
    let account = format_id(ACCOUNT);
    for (template, subscribe) in private_channels() {
        let want = template.replace("{}", &format!("acc_{account}"));
        // The configured default, then the same ID given explicitly.
        for explicit in [None, Some(account.as_str())] {
            let (client, channels, _http, _ws) = recording_client(Some(account.clone())).await;
            subscribe(&client, explicit)
                .await
                .unwrap_or_else(|err| panic!("{want} ({explicit:?}): {err}"));
            assert_eq!(
                channels.lock().unwrap().clone(),
                vec![want.clone()],
                "{explicit:?}"
            );
        }
    }
}

/// The open-flows stream takes the account only explicitly; with one it
/// subscribes to the account's private lifecycle channel.
#[tokio::test]
async fn private_lifecycle_flows_name_the_account_with_its_acc_prefix() {
    let account = format_id(ACCOUNT);
    let (client, channels, _http, _ws) = recording_client(None).await;
    client
        .lifecycle
        .subscribe_open_flows(Some(&account))
        .await
        .expect("open flows")
        .close();
    assert_eq!(
        channels.lock().unwrap().clone(),
        vec![format!("private:chain:lifecycle:flows:acc_{account}:proto")]
    );
}

/// An account ID as the API writes it, `acc_` and the base58 ID, given
/// explicitly or as the configured default, names the same channel as the
/// bare ID: one `acc_`, never `acc_acc_...`.
#[tokio::test]
async fn a_prefixed_account_id_names_the_channel_with_one_acc_prefix() {
    let account = format_id(ACCOUNT);
    let prefixed = format!("acc_{account}");
    for (template, subscribe) in private_channels() {
        let want = template.replace("{}", &prefixed);
        for (default, explicit) in [
            (None, Some(prefixed.as_str())),
            (Some(prefixed.clone()), None),
            (Some(prefixed.clone()), Some(prefixed.as_str())),
            (Some(account.clone()), Some(prefixed.as_str())),
            (Some(prefixed.clone()), Some(account.as_str())),
        ] {
            let (client, channels, _http, _ws) = recording_client(default.clone()).await;
            subscribe(&client, explicit)
                .await
                .unwrap_or_else(|err| panic!("{want} ({default:?}, {explicit:?}): {err}"));
            assert_eq!(
                channels.lock().unwrap().clone(),
                vec![want.clone()],
                "{default:?}, {explicit:?}"
            );
        }
    }
    let (client, channels, _http, _ws) = recording_client(None).await;
    client
        .lifecycle
        .subscribe_open_flows(Some(&prefixed))
        .await
        .expect("open flows")
        .close();
    assert_eq!(
        channels.lock().unwrap().clone(),
        vec![format!("private:chain:lifecycle:flows:acc_{account}:proto")]
    );
}

/// Only the exact lower-case `acc_`, once, is taken: any other spelling is
/// refused before anything is requested, given or configured.
#[tokio::test]
async fn a_misspelled_account_id_is_refused_before_requesting_a_token() {
    let id = format_id(ACCOUNT);
    for raw in [
        "acc_".to_owned(),
        format!("acc_acc_{id}"),
        format!("ACC_{id}"),
        format!("Acc_{id}"),
        format!(" acc_{id}"),
        format!("acc_{id} "),
        format!("acc_ {id}"),
    ] {
        for (template, subscribe) in private_channels() {
            for (default, explicit) in [(None, Some(raw.as_str())), (Some(raw.clone()), None)] {
                let (client, channels, _http, _ws) = recording_client(default).await;
                let err = subscribe(&client, explicit).await.expect_err("refused");
                assert!(
                    matches!(err, Error::Validation(_)),
                    "{template} {raw:?}: {err}"
                );
                assert!(channels.lock().unwrap().is_empty(), "{template} {raw:?}");
            }
        }
    }
}
