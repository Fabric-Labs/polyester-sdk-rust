//! An order cancel given a symbol checks the inputs that need no catalog (the
//! side, the sub-account and, for the dead-man switch, the request ID) before
//! it waits for the catalogs: a failed or pending catalog load must never hide
//! their refusal behind a catalog error or a wait. A side that names no side
//! is refused with the contract's `ERROR_CODE_INVALID_SIDE`; the others are
//! validation errors.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{CancelAllAfterOpts, CancelAllOpts, SubAccountScope};
use polyester::{Client, Config, Error};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A server whose catalog load fails (every request is answered 404) or
/// never finishes (no request is answered), and that records every cancel
/// request it reads.
async fn server(catalogs: &'static str) -> (MockHttpServer, Arc<Mutex<Vec<String>>>) {
    let cancels = Arc::new(Mutex::new(Vec::new()));
    let seen = cancels.clone();
    let http = MockHttpServer::spawn(move |req| {
        if req.path.contains("CancelAll") {
            seen.lock().unwrap().push(req.path.clone());
        }
        match catalogs {
            "failed" => HttpScript::NotFound,
            _ => HttpScript::NeverRespond {
                stall: Duration::from_secs(30),
            },
        }
    })
    .await;
    (http, cancels)
}

fn client(http: &MockHttpServer) -> Client {
    Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: true,
        ..Default::default()
    })
    .expect("client")
}

type Call = Box<dyn Fn(Client) -> Pin<Box<dyn Future<Output = Option<Error>> + Send>>>;

fn calls() -> Vec<(&'static str, Call)> {
    fn cancel_all(opts: CancelAllOpts) -> Call {
        Box::new(move |c: Client| {
            let opts = opts.clone();
            Box::pin(async move { c.orders.cancel_all_with(opts).await.err() })
        })
    }
    fn cancel_all_after(opts: CancelAllAfterOpts) -> Call {
        Box::new(move |c: Client| {
            let opts = opts.clone();
            Box::pin(async move { c.orders.cancel_all_after_with(opts).await.err() })
        })
    }
    let symbol = || Some("BTC-USDT".to_owned());
    vec![
        (
            "cancel_all_with side \"\"",
            cancel_all(CancelAllOpts {
                symbol: symbol(),
                side: Some(String::new()),
                dry_run: true,
                ..Default::default()
            }),
        ),
        (
            "cancel_all_with side both",
            cancel_all(CancelAllOpts {
                symbols: vec!["BTC-USDT".into()],
                side: Some("both".into()),
                dry_run: true,
                ..Default::default()
            }),
        ),
        (
            "cancel_all_with sub-account 0",
            cancel_all(CancelAllOpts {
                symbol: symbol(),
                subaccount_id: SubAccountScope::Id(0),
                dry_run: true,
                ..Default::default()
            }),
        ),
        (
            "cancel_all_after_with side \"\"",
            cancel_all_after(CancelAllAfterOpts {
                timeout_sec: 30,
                symbol: symbol(),
                side: Some(String::new()),
                ..Default::default()
            }),
        ),
        (
            "cancel_all_after_with side both",
            cancel_all_after(CancelAllAfterOpts {
                timeout_sec: 30,
                symbol: symbol(),
                side: Some("both".into()),
                ..Default::default()
            }),
        ),
        (
            "cancel_all_after_with sub-account 0",
            cancel_all_after(CancelAllAfterOpts {
                timeout_sec: 30,
                symbol: symbol(),
                subaccount_id: SubAccountScope::Id(0),
                ..Default::default()
            }),
        ),
        (
            "cancel_all_after_with request ID",
            cancel_all_after(CancelAllAfterOpts {
                timeout_sec: 30,
                symbol: symbol(),
                request_id: Some("bad!key".into()),
                ..Default::default()
            }),
        ),
    ]
}

async fn check(catalogs: &'static str) {
    let mut failures = Vec::new();
    for (label, call) in calls() {
        let (http, cancels) = server(catalogs).await;
        let c = client(&http);
        let side = label.contains(" side ");
        let request_id = label.contains(" request ID");
        match tokio::time::timeout(Duration::from_secs(2), call(c)).await {
            Ok(Some(Error::Validation(_))) if !side && !request_id => {}
            Ok(Some(Error::Api {
                code, answer: None, ..
            })) if side && code == "ERROR_CODE_INVALID_SIDE" => {}
            Ok(Some(Error::Api {
                code, answer: None, ..
            })) if request_id && code == "ERROR_CODE_VALIDATION_ERROR" => {}
            Ok(other) => failures.push(format!("{label}: got {other:?}")),
            Err(_) => failures.push(format!("{label}: the call waited")),
        }
        if !cancels.lock().unwrap().is_empty() {
            failures.push(format!("{label}: a cancel was sent"));
        }
    }
    assert!(
        failures.is_empty(),
        "{catalogs} catalogs, want a refusal before the wait:\n{}",
        failures.join("\n")
    );
}

#[tokio::test]
async fn cancel_input_checks_run_before_a_failed_catalog_load() {
    check("failed").await;
}

#[tokio::test]
async fn cancel_input_checks_run_before_a_pending_catalog_load() {
    check("pending").await;
}
