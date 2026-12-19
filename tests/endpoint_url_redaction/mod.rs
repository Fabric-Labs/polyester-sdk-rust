//! No SDK error or `Debug` output prints an endpoint URL's credential.
//!
//! Hosted RPC providers put their key in the URL's path (`/v2/<key>`), others
//! in the query (`?apikey=`) or the userinfo, and a fragment may hold one too.
//! An endpoint URL prints with its scheme, host and port only: in an error's
//! `Display` and `Debug`, in every error of its `source()` chain, and in the
//! `Debug` of the client, the environment and the configs that hold it.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::chain::{JsonRpcClient, POLYESTER_DEVNET_ENVIRONMENT, PolyesterSmartAccount};
use std::error::Error as _;
use std::time::Duration;

const SECRET: &str = "fake-endpoint-secret-marker";
const OWNER_KEY: &str = "0x4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f4f"; // throwaway

/// Each way an endpoint URL carries a credential, from its origin.
fn leaky_urls(origin: &str) -> Vec<(&'static str, String)> {
    vec![
        ("path key", format!("{origin}/v2/{SECRET}")),
        ("query key", format!("{origin}/rpc?apikey={SECRET}")),
        (
            "userinfo",
            format!(
                "{}/rpc",
                origin.replacen("://", &format!("://fake-user:{SECRET}@"), 1)
            ),
        ),
        ("fragment", format!("{origin}/rpc#{SECRET}")),
    ]
}

fn closed_port_origin() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    drop(listener);
    origin
}

fn assert_prints_no_secret(label: &str, error: &polyester::Error) {
    let mut shown = vec![
        format!("{error}"),
        format!("{error:?}"),
        format!("{error:#?}"),
    ];
    let mut source = error.source();
    while let Some(inner) = source {
        shown.push(format!("{inner}"));
        shown.push(format!("{inner:?}"));
        source = inner.source();
    }
    for text in shown {
        assert!(!text.contains(SECRET), "{label}: prints the secret: {text}");
    }
}

#[tokio::test]
async fn an_unreachable_rpc_prints_no_credential() {
    for (kind, url) in leaky_urls(&closed_port_origin()) {
        let Ok(client) = JsonRpcClient::new(url.as_str(), Duration::from_secs(5)) else {
            continue; // refused before any request: nothing to print
        };
        let error = client
            .request("eth_chainId", serde_json::json!([]))
            .await
            .expect_err("unreachable");
        assert_prints_no_secret(kind, &error);
    }
}

#[tokio::test]
async fn an_rpc_http_error_prints_no_credential() {
    let server = MockHttpServer::spawn(|_| HttpScript::Json {
        status: 503,
        body: b"down".to_vec(),
    })
    .await;
    for (kind, url) in leaky_urls(&server.base_url()) {
        let Ok(client) = JsonRpcClient::new(url.as_str(), Duration::from_secs(5)) else {
            continue;
        };
        let error = client
            .request("eth_chainId", serde_json::json!([]))
            .await
            .expect_err("HTTP 503");
        assert_prints_no_secret(kind, &error);
    }
}

#[tokio::test]
async fn a_smart_account_call_on_an_unreachable_rpc_prints_no_credential() {
    for (kind, url) in leaky_urls(&closed_port_origin()) {
        let mut environment = POLYESTER_DEVNET_ENVIRONMENT.clone();
        environment.rpc_url = url.clone();
        environment.account_abstraction.bundler_url = url.clone();
        environment.account_abstraction.paymaster_url = url.clone();
        let account = match PolyesterSmartAccount::new(
            OWNER_KEY,
            Some(environment),
            0,
            Duration::from_secs(5),
        ) {
            Ok(account) => account,
            Err(error) => {
                assert_prints_no_secret(kind, &error);
                continue;
            }
        };
        let error = account.is_deployed().await.expect_err("unreachable");
        assert_prints_no_secret(kind, &error);
    }
}

#[test]
fn clients_environments_and_configs_debug_print_no_credential() {
    for (kind, url) in leaky_urls("https://rpc.example.test:8443") {
        let mut environment = POLYESTER_DEVNET_ENVIRONMENT.clone();
        environment.api_url = url.clone();
        environment.websocket_url = url.replacen("https", "wss", 1);
        environment.rpc_url = url.clone();
        environment.account_abstraction.bundler_url = url.clone();
        environment.account_abstraction.paymaster_url = url.clone();
        let config = polyester::Config {
            api_url: Some(url.clone()),
            ws_url: Some(url.replacen("https", "wss", 1)),
            environment: Some(environment.clone()),
            ..Default::default()
        };
        let transport_config = polyester::transport::Config {
            api_url: url.clone(),
            ws_url: url.replacen("https", "wss", 1),
            ..Default::default()
        };
        let mut shown = vec![
            format!("{environment:?}"),
            format!("{environment:#?}"),
            format!("{:?}", environment.account_abstraction),
            format!("{config:?}"),
            format!("{transport_config:?}"),
        ];
        if let Ok(client) = JsonRpcClient::new(url.as_str(), Duration::from_secs(1)) {
            shown.push(format!("{client:?}"));
        }
        for text in &shown {
            assert!(
                !text.contains(SECRET),
                "{kind}: Debug prints the secret: {text}"
            );
        }
        assert!(
            format!("{environment:?}").contains("rpc_url: \"https://rpc.example.test:8443\""),
            "{kind}: {environment:?}"
        );
        // The values themselves are kept as given.
        assert_eq!(environment.rpc_url, url);
    }
}

/// A `tracing` subscriber that keeps every field of every event.
#[derive(Default, Clone)]
struct Events(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

impl tracing::Subscriber for Events {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut text = String::new();
        event.record(&mut Fields(&mut text));
        self.0.lock().unwrap().push(text);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[test]
fn the_plaintext_endpoint_warning_prints_no_credential() {
    let events = Events::default();
    let _guard = tracing::subscriber::set_default(events.clone());
    // Another test's thread may have registered the warning's callsite while
    // no subscriber listened, caching that it is never enabled: recompute it
    // with this subscriber in place.
    tracing::callsite::rebuild_interest_cache();
    for (_, url) in leaky_urls("http://127.0.0.1:8545") {
        let _ = JsonRpcClient::new(url.as_str(), Duration::from_secs(1));
    }
    let logged = events.0.lock().unwrap().clone();
    assert!(!logged.is_empty(), "the plaintext warning was not logged");
    for line in &logged {
        assert!(!line.contains(SECRET), "log line prints the secret: {line}");
        assert!(line.contains("http://127.0.0.1:8545"), "{line}");
    }
}
