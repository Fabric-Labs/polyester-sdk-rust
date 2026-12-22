//! A request with `dry_run` set goes out as JSON whatever the client's wire
//! format: a server older than a request's `dry_run` field drops it from a
//! binary request and makes the change, and refuses a JSON one. The refusal
//! is final and says that nothing was applied. Every other request keeps the
//! configured format.

use std::sync::{Arc, Mutex};

use super::dry_run_wrappers::{cancel_order, modify_order, modify_trigger, resume_trigger};
use super::hardening_support::{HttpScript, MockHttpServer, pid};
use ed25519_dalek::{Signature, SigningKey, Verifier as _};
use polyester::models::{CancelAllOpts, CancelAllTriggersOpts, SubAccountScope};
use polyester::public_id::IdKind;
use polyester::transport::WireFormat;
use polyester::{Client, Config, Error};
use serde_json::json;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// Every call whose request has a `dry_run` field, in [`send_all`]'s order.
const PATHS: [&str; 10] = [
    "/orders.v1.OrdersService/ModifyOrder",
    "/orders.v1.OrdersService/CancelOrder",
    "/orders.v1.OrdersService/CancelAllOrders",
    "/orders.v1.OrdersService/CancelOrderList",
    "/triggers.v1.TriggersService/ModifyTrigger",
    "/triggers.v1.TriggersService/PauseTrigger",
    "/triggers.v1.TriggersService/ResumeTrigger",
    "/triggers.v1.TriggersService/CancelTrigger",
    "/triggers.v1.TriggersService/CancelOco",
    "/triggers.v1.TriggersService/CancelAllTriggers",
];

/// One request as the server got it.
struct Sent {
    path: String,
    content_type: String,
    body: Vec<u8>,
    timestamp: String,
    signature: String,
}

impl Sent {
    /// Panics unless the API-key signature covers the body as received.
    fn assert_signed(&self, base_url: &str) {
        let seed: [u8; 32] = hex::decode(TEST_KEY).unwrap().try_into().unwrap();
        let payload = polyester::auth::canonical_signing_string(
            &self.timestamp,
            "POST",
            &format!("{base_url}{}", self.path),
            &self.body,
        )
        .expect("payload");
        let signature: [u8; 64] = hex::decode(&self.signature).unwrap().try_into().unwrap();
        SigningKey::from_bytes(&seed)
            .verifying_key()
            .verify(payload.as_bytes(), &Signature::from_bytes(&signature))
            .unwrap_or_else(|e| panic!("{}: {e}", self.path));
    }
}

/// A client of `http` on `wire`.
fn client(http: &MockHttpServer, wire: WireFormat) -> Client {
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        wire_format: wire,
        ..Default::default()
    })
    .expect("client");
    client
        .catalogs
        .hydrate_spot_config_json(json!({
            "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8}]
        }))
        .expect("catalog");
    client
}

/// A client on `wire` whose server is older than `dry_run`: it refuses a JSON
/// request that names the field, as the API does, and any other request with
/// a refusal of its own.
async fn old_server(wire: WireFormat) -> (Client, MockHttpServer, Arc<Mutex<Vec<Sent>>>) {
    let sent: Arc<Mutex<Vec<Sent>>> = Arc::default();
    let record = sent.clone();
    let http = MockHttpServer::spawn(move |req| {
        let header = |name: &str| req.header(name).unwrap_or_default().to_owned();
        let names_dry_run = serde_json::from_slice::<serde_json::Value>(&req.body)
            .is_ok_and(|body| body.get("dryRun").is_some());
        record.lock().unwrap().push(Sent {
            path: req.path.clone(),
            content_type: header("content-type"),
            timestamp: header("x-api-timestamp"),
            signature: header("x-api-signature"),
            body: req.body,
        });
        let message = if names_dry_run {
            r#"unmarshal message: unknown field "dryRun""#
        } else {
            "refused"
        };
        HttpScript::Raw {
            status: 400,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: json!({"code": "invalid_argument", "message": message})
                .to_string()
                .into_bytes(),
        }
    })
    .await;
    (client(&http, wire), http, sent)
}

/// Each of [`PATHS`]' calls, as a dry run or not, and the error it returned.
async fn send_all(client: &Client, dry_run: bool) -> Vec<Error> {
    let (orders, triggers) = (&client.orders, &client.triggers);
    let list = pid(IdKind::OrderList, 70);
    let trigger = pid(IdKind::Trigger, 9);
    let scope = SubAccountScope::Default;
    let all_orders = CancelAllOpts {
        dry_run,
        ..Default::default()
    };
    let all_triggers = CancelAllTriggersOpts {
        dry_run,
        ..Default::default()
    };
    if dry_run {
        vec![
            orders.preview_modify(modify_order()).await.unwrap_err(),
            orders.preview_cancel(cancel_order()).await.unwrap_err(),
            orders.cancel_all_with(all_orders).await.unwrap_err(),
            orders
                .preview_cancel_order_list(&list, scope)
                .await
                .unwrap_err(),
            triggers.preview_modify(modify_trigger()).await.unwrap_err(),
            triggers
                .preview_pause_by_id(&trigger, scope)
                .await
                .unwrap_err(),
            triggers
                .preview_resume_with(resume_trigger())
                .await
                .unwrap_err(),
            triggers
                .preview_cancel_by_id(&trigger, scope)
                .await
                .unwrap_err(),
            triggers
                .preview_cancel_oco_by_id(&list, scope)
                .await
                .unwrap_err(),
            triggers.cancel_all(all_triggers).await.unwrap_err(),
        ]
    } else {
        vec![
            orders.modify(modify_order()).await.unwrap_err(),
            orders.cancel_with(cancel_order()).await.unwrap_err(),
            orders.cancel_all_with(all_orders).await.unwrap_err(),
            orders.cancel_order_list(&list, scope).await.unwrap_err(),
            triggers.modify(modify_trigger()).await.unwrap_err(),
            triggers.pause_by_id(&trigger, scope).await.unwrap_err(),
            triggers.resume_with(resume_trigger()).await.unwrap_err(),
            triggers.cancel_by_id(&trigger, scope).await.unwrap_err(),
            triggers.cancel_oco_by_id(&list, scope).await.unwrap_err(),
            triggers.cancel_all(all_triggers).await.unwrap_err(),
        ]
    }
}

fn assert_sent(sent: &[Sent], base_url: &str, content_type: &str) {
    let got: Vec<(&str, &str)> = sent
        .iter()
        .map(|s| (s.path.as_str(), s.content_type.as_str()))
        .collect();
    // Once each: no refusal is retried.
    let want: Vec<(&str, &str)> = PATHS.iter().map(|p| (*p, content_type)).collect();
    assert_eq!(got, want);
    for request in sent {
        request.assert_signed(base_url);
    }
}

#[tokio::test]
async fn a_dry_run_is_sent_as_signed_json_on_either_wire_format() {
    for wire in [WireFormat::Binary, WireFormat::Json] {
        let (client, http, sent) = old_server(wire).await;
        send_all(&client, true).await;
        let sent = sent.lock().unwrap();
        assert_sent(&sent, &http.base_url(), "application/json");
        for request in sent.iter() {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body["dryRun"], json!(true), "{wire:?} {}", request.path);
        }
    }
}

#[tokio::test]
async fn a_request_that_is_no_dry_run_keeps_the_configured_wire_format() {
    for (wire, content_type) in [
        (WireFormat::Binary, "application/proto"),
        (WireFormat::Json, "application/json"),
    ] {
        let (client, http, sent) = old_server(wire).await;
        for err in send_all(&client, false).await {
            assert_eq!(err.to_string(), "invalid_argument: refused", "{wire:?}");
        }
        assert_sent(&sent.lock().unwrap(), &http.base_url(), content_type);
    }
}

/// The error a server older than `dry_run` answers a dry run with is final,
/// and says that the dry run was not accepted and nothing was applied.
#[tokio::test]
async fn a_dry_run_an_older_server_refuses_is_surfaced_and_not_retried() {
    let (client, _http, sent) = old_server(WireFormat::Binary).await;
    let errors = send_all(&client, true).await;
    assert_eq!(sent.lock().unwrap().len(), PATHS.len());
    for (path, err) in PATHS.iter().zip(errors) {
        let Error::Api { code, message, .. } = &err else {
            panic!("{path}: {err:?}");
        };
        assert_eq!(code, "InvalidArgument", "{path}");
        for part in [
            "did not accept the dry run",
            "nothing was applied",
            r#"unknown field "dryRun""#,
        ] {
            assert!(message.contains(part), "{path}: {message}");
        }
        assert_eq!(err.answer().map(|a| a.status), Some(400), "{path}");
        assert!(!err.is_retryable(), "{path}");
        assert!(!err.mutation_outcome_unknown(), "{path}");
    }
}

/// A refusal of its own that a server which knows `dry_run` gives, here a
/// trigger modification's about an unknown field, keeps its code and message.
#[tokio::test]
async fn a_typed_refusal_of_a_dry_run_keeps_its_code_and_message() {
    const MESSAGE: &str = "The trigger modification names an unknown field.";
    let http = MockHttpServer::spawn(|_| HttpScript::Raw {
        status: 400,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: json!({
            "code": "invalid_argument",
            "message": MESSAGE,
            "details": [{
                "type": "orders.v1.ErrorDetail",
                "value": "CIQC",
                "debug": {"code": "ERROR_CODE_TRIGGER_PATCH_FIELD_UNKNOWN"},
            }],
        })
        .to_string()
        .into_bytes(),
    })
    .await;
    let err = client(&http, WireFormat::Binary)
        .triggers
        .preview_modify(modify_trigger())
        .await
        .unwrap_err();
    let Error::Api { code, message, .. } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(code, "ERROR_CODE_TRIGGER_PATCH_FIELD_UNKNOWN");
    assert!(message.contains(MESSAGE), "{message}");
    assert!(!message.contains("dry run"), "{message}");
}

/// Every generated request with a `dry_run` field is one [`PATHS`] covers: a
/// request that gains the field must be added here, and its call made to
/// follow the rule.
#[test]
fn every_generated_request_with_dry_run_is_covered() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/src/gen/buffa");
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let source = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        let mut message = "";
        for line in source.lines() {
            // Owned messages only: a view is indented in its own module.
            if let Some(rest) = line.strip_prefix("pub struct ") {
                message = rest.trim_end_matches(" {");
            } else if line.starts_with("    pub dry_run:") {
                found.push(message.to_owned());
            }
        }
    }
    found.sort();
    let mut covered: Vec<String> = PATHS
        .iter()
        .map(|path| format!("{}Request", path.rsplit('/').next().unwrap()))
        .collect();
    covered.sort();
    assert_eq!(found, covered);
}
