//! `triggers.modify` given a market checks its sub-account before the
//! catalogs, as the API authorizes the sub-account before it looks up the
//! pair: when the catalog load fails, a sub-account it refuses answers, not
//! the load error. A sub-account of 0, given or configured, and a configured
//! default that is no public ID are each refused, and nothing is sent.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{ModifyTriggerParams, SubAccountScope};
use polyester::{Client, Config, Error, Price};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A server whose catalog load fails, as every request is answered 404, and
/// that records every trigger modify it reads.
async fn server() -> (MockHttpServer, Arc<Mutex<Vec<String>>>) {
    let modifies = Arc::new(Mutex::new(Vec::new()));
    let seen = modifies.clone();
    let http = MockHttpServer::spawn(move |req| {
        if req.path.contains("ModifyTrigger") {
            seen.lock().unwrap().push(req.path.clone());
        }
        HttpScript::NotFound
    })
    .await;
    (http, modifies)
}

fn client(http: &MockHttpServer, default_sub: Option<&str>) -> Client {
    Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: true,
        default_sub_account_id: default_sub.map(str::to_owned),
        ..Default::default()
    })
    .expect("client")
}

/// A modify that names its market by `symbol`, or by `symbol_id` with a
/// price bound to a market: either one waits for the catalogs.
fn modify(subaccount_id: SubAccountScope, by_symbol: bool) -> ModifyTriggerParams {
    let price = Price::from_ticks(1, Some("BTC-USDT".into())).unwrap();
    ModifyTriggerParams {
        trigger_id: "trg_9".into(),
        subaccount_id,
        symbol: by_symbol.then(|| "BTC-USDT".into()),
        symbol_id: (!by_symbol).then_some(1),
        trigger_price: Some(price),
        activation_price: None,
        trailing_distance_ticks: None,
        trailing_distance_bps: None,
        max_slippage_ticks: None,
        max_slippage_bps: None,
    }
}

#[tokio::test]
async fn a_refused_sub_account_answers_before_a_failed_catalog_load() {
    let cases: [(&str, SubAccountScope, Option<&str>, &str); 3] = [
        (
            "sub-account 0",
            SubAccountScope::Id(0),
            None,
            "subaccount_id must be a non-zero ID, not 0",
        ),
        (
            "a configured default that decodes to 0",
            SubAccountScope::Default,
            Some("acc_1"),
            "subaccount_id must be a non-zero ID, not acc_1 (0)",
        ),
        (
            "a malformed configured default",
            SubAccountScope::Default,
            Some("acc_0OIl"),
            "subaccount_id",
        ),
    ];
    let mut failures = Vec::new();
    for (label, scope, default_sub, want) in cases {
        for by_symbol in [true, false] {
            let label = format!(
                "{label}, by {}",
                if by_symbol { "symbol" } else { "symbol_id" }
            );
            let (http, modifies) = server().await;
            let c = client(&http, default_sub);
            let call = c.triggers.modify(modify(scope, by_symbol));
            match tokio::time::timeout(Duration::from_secs(5), call).await {
                Ok(Err(Error::Validation(message))) if message.starts_with(want) => {}
                Ok(other) => failures.push(format!("{label}: got {other:?}")),
                Err(_) => failures.push(format!("{label}: the call waited")),
            }
            if !modifies.lock().unwrap().is_empty() {
                failures.push(format!("{label}: a modify was sent"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "want the sub-account refusal, not the catalog load error:\n{}",
        failures.join("\n")
    );
}
