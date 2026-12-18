//! Every request names this SDK in the `Polyester-SDK` header; an answer's
//! `Polyester-SDK-Latest` header logs one warning per process and never
//! changes the answer; and the server's refusal of an unsupported SDK version
//! reaches the caller as the server wrote it. Through public paths against
//! real local sockets.

use super::centrifugo::Centrifugo;
use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer, SPOT_CONFIG_PATH, connect_proto_ok};
use polyester::models::SubAccountScope;
use polyester::proto::marketdata::v1::GetSpotConfigResponse;
use polyester::proto::triggers::v1::{GetTriggerResponse, Trigger};
use polyester::public_id::IdKind;
use polyester::update_warning::LATEST_HEADER;
use polyester::user_agent::{SDK_HEADER, sdk_header_value, user_agent};
use polyester::{Client, Config, Error};
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const GET_TRIGGER: &str = "/triggers.v1.TriggersService/GetTrigger";

fn client(api_url: String, update_warning: bool) -> Client {
    Client::new(Config {
        // The market stream upgrades on the same local server.
        ws_url: Some(api_url.replacen("http", "ws", 1)),
        api_url: Some(api_url),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        update_warning,
        ..Default::default()
    })
    .expect("client")
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// `script` with `Polyester-SDK-Latest: latest` added to its headers.
fn with_latest(script: HttpScript, latest: Option<&str>) -> HttpScript {
    match (script, latest) {
        (
            HttpScript::Raw {
                status,
                mut headers,
                body,
            },
            Some(latest),
        ) => {
            headers.push((LATEST_HEADER.into(), latest.into()));
            HttpScript::Raw {
                status,
                headers,
                body,
            }
        }
        (script, _) => script,
    }
}

fn spot_config() -> HttpScript {
    connect_proto_ok(&GetSpotConfigResponse::default())
}

fn trigger() -> HttpScript {
    connect_proto_ok(&GetTriggerResponse {
        trigger: Trigger {
            trigger_id: 9,
            ..Default::default()
        }
        .into(),
        ..Default::default()
    })
}

fn problem(status: u16, body: serde_json::Value) -> HttpScript {
    let body = body.to_string().into_bytes();
    HttpScript::Raw {
        status,
        headers: vec![
            ("Content-Type".into(), "application/problem+json".into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body,
    }
}

#[tokio::test]
async fn every_connect_call_names_the_sdk_beside_its_user_agent() {
    type Seen = Vec<(String, Vec<(String, String)>)>;
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let record = seen.clone();
    let http = MockHttpServer::spawn(move |req| {
        record
            .lock()
            .unwrap()
            .push((req.path.clone(), req.headers.clone()));
        match req.path.as_str() {
            SPOT_CONFIG_PATH => spot_config(),
            GET_TRIGGER => trigger(),
            _ => HttpScript::NotFound,
        }
    })
    .await;
    let client = client(http.base_url(), true);
    client.market_data.get_spot_config().await.expect("public");
    client
        .triggers
        .get_by_id(&pid(IdKind::Trigger, 9), SubAccountScope::Default)
        .await
        .expect("signed");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    for (path, headers) in &seen {
        assert_eq!(
            header(headers, SDK_HEADER),
            Some(sdk_header_value().as_str()),
            "{path}"
        );
        assert_eq!(
            header(headers, "user-agent"),
            Some(user_agent().as_str()),
            "{path}"
        );
    }
    assert!(sdk_header_value().starts_with("rust/"));
}

#[tokio::test]
async fn the_realtime_upgrade_names_the_sdk() {
    let ws = Centrifugo::spawn().await;
    let client = Client::new(Config {
        api_url: Some("http://127.0.0.1:1".into()),
        ws_url: Some(ws.url.clone()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client");
    let _sub = client
        .realtime
        .subscribe_raw("public:spot:trades:1:proto")
        .await
        .expect("subscribed");
    let handshakes = ws.handshakes.lock().unwrap().clone();
    assert!(!handshakes.is_empty());
    for headers in &handshakes {
        assert_eq!(
            header(headers, SDK_HEADER),
            Some(sdk_header_value().as_str())
        );
    }
}

/// A `tracing` subscriber that keeps the text of every warning.
#[derive(Default, Clone)]
struct Warnings(Arc<Mutex<Vec<String>>>);

struct Text<'a>(&'a mut String);

impl tracing::field::Visit for Text<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            *self.0 = format!("{value:?}");
        }
    }
}

impl tracing::Subscriber for Warnings {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() == tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut text = String::new();
        event.record(&mut Text(&mut text));
        self.0.lock().unwrap().push(text);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

impl Warnings {
    fn updates(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|text| text.starts_with("polyester-sdk "))
            .cloned()
            .collect()
    }
}

/// The only test in this process whose answers name a newer release: the
/// warning is the process's, so a second such test would race it. A client
/// with the warning off, its market streams included, leaves it to the next.
#[tokio::test]
async fn the_latest_header_warns_once_per_process_and_never_changes_an_answer() {
    let warnings = Warnings::default();
    let _guard = tracing::subscriber::set_default(warnings.clone());
    let latest: Arc<Mutex<Option<String>>> = Arc::default();
    let answer = latest.clone();
    let http = MockHttpServer::spawn(move |req| {
        let latest = answer.lock().unwrap().clone();
        let script = match req.path.as_str() {
            SPOT_CONFIG_PATH => spot_config(),
            GET_TRIGGER => problem(
                404,
                serde_json::json!({"status": 404, "code": "TRIGGER_NOT_FOUND", "detail": "no such trigger"}),
            ),
            // The market stream's upgrade, refused.
            path if path.ends_with("market.sbe") => HttpScript::Raw {
                status: 503,
                headers: Vec::new(),
                body: Vec::new(),
            },
            _ => HttpScript::NotFound,
        };
        with_latest(script, latest.as_deref())
    })
    .await;
    let set_latest = |value: Option<&str>| *latest.lock().unwrap() = value.map(str::to_owned);
    let quiet = client(http.base_url(), false);
    let loud = client(http.base_url(), true);

    // Without the header: the answers every later one must equal.
    set_latest(None);
    let config = read(&loud).await;
    let error = refused(&loud).await;
    assert!(warnings.updates().is_empty());

    // A client with the warning off reads the same answers and leaves the
    // warning to the next client.
    set_latest(Some("99.0.0"));
    for _ in 0..5 {
        assert_eq!(read(&quiet).await, config);
        assert_eq!(refused(&quiet).await, error);
    }
    assert!(warnings.updates().is_empty(), "{:?}", warnings.updates());
    // So do its market streams, whose refused upgrade names a newer release.
    for _ in 0..2 {
        assert!(quiet.market_stream().await.is_err());
    }
    assert!(warnings.updates().is_empty(), "{:?}", warnings.updates());

    // An unreadable value warns nothing and changes nothing.
    let long = "9".repeat(65);
    for value in ["not a version", long.as_str()] {
        set_latest(Some(value));
        assert_eq!(read(&loud).await, config);
    }
    assert!(warnings.updates().is_empty(), "{:?}", warnings.updates());

    // The first answer naming a newer release warns, once, whatever follows.
    set_latest(Some("99.0.0"));
    for _ in 0..20 {
        assert_eq!(read(&loud).await, config);
        assert_eq!(refused(&loud).await, error);
    }
    set_latest(Some("100.0.0"));
    assert_eq!(read(&loud).await, config);
    assert!(loud.market_stream().await.is_err());
    let updates = warnings.updates();
    assert_eq!(
        updates,
        vec![format!(
            "polyester-sdk {} is outdated: 99.0.0 is available. Update with: cargo update -p \
             polyester-sdk (or set polyester-sdk = \"99.0.0\" in Cargo.toml)",
            polyester::VERSION
        )]
    );
}

/// The decoded spot config, as text.
async fn read(client: &Client) -> String {
    format!(
        "{:?}",
        client.market_data.get_spot_config().await.expect("config")
    )
}

/// The refusal of a trigger read, as text.
async fn refused(client: &Client) -> String {
    let err = client
        .triggers
        .get_by_id(&pid(IdKind::Trigger, 9), SubAccountScope::Default)
        .await
        .expect_err("refused");
    format!("{err}")
}

/// The refusal as devnet answers it over ConnectRPC: `failed_precondition`
/// with a `RequestErrorDetail` whose code is `SDK_VERSION_UNSUPPORTED`. It
/// reads as that code, as over REST, with the server's text whole.
#[tokio::test]
async fn an_unsupported_sdk_version_over_connect_reads_as_its_code() {
    const MESSAGE: &str = "this SDK version is no longer supported in this environment, \
                           upgrade to 0.34.0-devnet.20261216071307 or later";
    let body = serde_json::json!({
        "code": "failed_precondition",
        "message": MESSAGE,
        "details": [{
            "type": "polyester.api.v1.RequestErrorDetail",
            "value": "CAI",
            "debug": {"code": "SDK_VERSION_UNSUPPORTED"},
        }],
    })
    .to_string()
    .into_bytes();
    let script = Arc::new(Mutex::new(Some(HttpScript::Raw {
        status: 400,
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body,
    })));
    let http = MockHttpServer::spawn(move |_| {
        script
            .lock()
            .unwrap()
            .take()
            .unwrap_or(HttpScript::NotFound)
    })
    .await;
    let err = client(http.base_url(), false)
        .market_data
        .get_spot_config()
        .await
        .expect_err("refused");
    match &err {
        Error::Api { code, message, .. } => {
            assert_eq!(code, "SDK_VERSION_UNSUPPORTED", "{err:?}");
            assert_eq!(
                message,
                &format!("failed_precondition: {MESSAGE}"),
                "{err:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(!err.is_retryable(), "{err:?}");
}

#[tokio::test]
async fn an_unsupported_sdk_version_reaches_the_caller_as_the_server_wrote_it() {
    const MESSAGE: &str = "polyester-sdk rust/0.1.0 is no longer supported on this \
                           environment: update to 0.34.0 or later";
    // Each shape, with the label this SDK puts before every API error's text
    // (the ConnectRPC code a REST status reads as).
    let shapes = [
        (
            "REST problem",
            "invalid_argument",
            problem(
                400,
                serde_json::json!({
                    "type": "about:blank",
                    "title": "SDK version unsupported",
                    "status": 400,
                    "code": "SDK_VERSION_UNSUPPORTED",
                    "detail": MESSAGE,
                }),
            ),
        ),
        ("ConnectRPC failed_precondition", "failed_precondition", {
            let body = serde_json::json!({"code": "failed_precondition", "message": MESSAGE})
                .to_string()
                .into_bytes();
            HttpScript::Raw {
                status: 400,
                headers: vec![
                    ("Content-Type".into(), "application/json".into()),
                    ("Content-Length".into(), body.len().to_string()),
                ],
                body,
            }
        }),
    ];
    for (shape, label, script) in shapes {
        let script = Arc::new(Mutex::new(Some(script)));
        let answer = script.clone();
        let http = MockHttpServer::spawn(move |_| {
            answer
                .lock()
                .unwrap()
                .take()
                .unwrap_or(HttpScript::NotFound)
        })
        .await;
        let err = client(http.base_url(), false)
            .market_data
            .get_spot_config()
            .await
            .expect_err(shape);
        match &err {
            Error::Api { code, message, .. } => {
                // The server's text, whole and unchanged, after the label.
                assert_eq!(message, &format!("{label}: {MESSAGE}"), "{shape}: {err:?}");
                if shape == "REST problem" {
                    assert_eq!(code, "SDK_VERSION_UNSUPPORTED", "{shape}: {err:?}");
                    let problem = err.http_problem().expect("problem");
                    assert_eq!(problem.detail, MESSAGE, "{shape}: {err:?}");
                    assert_eq!(problem.code, "SDK_VERSION_UNSUPPORTED");
                }
            }
            other => panic!("{shape}: {other:?}"),
        }
        assert!(!err.is_retryable(), "{shape}: {err:?}");
    }
}
