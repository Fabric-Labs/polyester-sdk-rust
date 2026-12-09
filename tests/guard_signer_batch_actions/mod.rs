//! `guard_signer.batch_sign_protected_actions` refuses a batch before sending
//! as the contract's request validation refuses it, before the request's
//! sub-account, with every violation in the order protovalidate reports
//! them: the list's bounds (`repeated.min_items: 1`, `max_items: 20` on
//! `actions`), then each action's `action` (`required`, `enum.defined_only`)
//! by index. The message names the first.
//!
//! The guard signer contract has no error code of its own: its request
//! validation answers `invalid_argument`, which this SDK reads as an
//! `Error::Api` with code `InvalidArgument`. A refusal raised here carries
//! that code, and each violation's message is protovalidate v1.3.0's own
//! text for the rule.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use buffa::EnumValue;
use polyester::models::OrderFieldViolation;
use polyester::proto::chain::guard::v1::{
    BatchSignProtectedActionItem, BatchSignProtectedActionsRequest,
    BatchSignProtectedActionsResponse, ProtectedAction,
};
use polyester::{Client, Config, Error};
use serde_json::json;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const BATCH_SIGN: &str = "/chain.guard.v1.GuardSignerService/BatchSignProtectedActions";
/// A configured default sub-account that is no base58 ID.
const MALFORMED_DEFAULT: &str = "not base58!";

/// A client whose server answers every batch sign with an empty approval
/// list, and the paths of the requests it received.
async fn client(
    default_sub_account_id: Option<&str>,
) -> (Client, Arc<Mutex<Vec<String>>>, MockHttpServer) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let paths = seen.clone();
    let http = MockHttpServer::spawn(move |req| {
        paths.lock().unwrap().push(req.path.clone());
        if req.path == BATCH_SIGN {
            connect_proto_ok(&BatchSignProtectedActionsResponse::default())
        } else {
            HttpScript::NotFound
        }
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        default_sub_account_id: default_sub_account_id.map(str::to_owned),
        ..Default::default()
    })
    .expect("client");
    (client, seen, http)
}

fn item(action: EnumValue<ProtectedAction>) -> BatchSignProtectedActionItem {
    BatchSignProtectedActionItem {
        action,
        ..Default::default()
    }
}

fn defined() -> BatchSignProtectedActionItem {
    item(ProtectedAction::PROTECTED_ACTION_FUNDING_ADD_EXTERNAL_WHITELIST.into())
}

fn unspecified() -> BatchSignProtectedActionItem {
    item(ProtectedAction::PROTECTED_ACTION_UNSPECIFIED.into())
}

fn undefined() -> BatchSignProtectedActionItem {
    item(EnumValue::from(99))
}

fn batch(actions: Vec<BatchSignProtectedActionItem>) -> BatchSignProtectedActionsRequest {
    BatchSignProtectedActionsRequest {
        actions,
        ..Default::default()
    }
}

/// The refusal a case expects: its message, the first violation's, and
/// every violation in order.
struct Want {
    message: String,
    violations: Vec<OrderFieldViolation>,
}

impl Want {
    fn one(message: String, path: String, rule: &str, detail: &str) -> Self {
        Want {
            message,
            violations: vec![OrderFieldViolation {
                field_path: path,
                rule_id: rule.to_owned(),
                message: detail.to_owned(),
            }],
        }
    }

    /// `self`, then `next`'s violations; the message stays the first's.
    fn and(mut self, next: Want) -> Self {
        self.violations.extend(next.violations);
        self
    }
}

fn too_few() -> Want {
    Want::one(
        "batch_sign_protected_actions requires at least one action".into(),
        "actions".into(),
        "repeated.min_items",
        "must contain at least 1 item(s)",
    )
}

fn too_many(count: usize) -> Want {
    Want::one(
        format!("batch_sign_protected_actions accepts at most 20 actions; received {count}"),
        "actions".into(),
        "repeated.max_items",
        "must contain no more than 20 item(s)",
    )
}

fn required(index: usize) -> Want {
    Want::one(
        format!("actions[{index}]: action is required"),
        format!("actions[{index}].action"),
        "required",
        "value is required",
    )
}

fn not_defined(index: usize, value: i32) -> Want {
    Want::one(
        format!("actions[{index}]: action {value} is not a defined protected action"),
        format!("actions[{index}].action"),
        "enum.defined_only",
        "value must be one of the defined enum values",
    )
}

/// How `err` differs from `want`, if it does.
fn mismatch(err: &Error, want: &Want) -> Option<String> {
    let Error::Api {
        message,
        code,
        violations,
        answer,
        ..
    } = err
    else {
        return Some(format!("not Error::Api: {err:?}"));
    };
    (code != "InvalidArgument"
        || *message != want.message
        || *violations != want.violations
        || answer.is_some()
        || err.is_retryable()
        || err.mutation_outcome_unknown())
    .then(|| format!("{err:?}"))
}

/// Each batch is refused before sending with every violation the contract
/// gives it, in protovalidate's order, the message naming the first.
#[tokio::test]
async fn a_batch_the_contract_refuses_is_refused_before_sending() {
    let cases: Vec<(&str, Option<&str>, Vec<BatchSignProtectedActionItem>, Want)> = vec![
        ("no action", None, vec![], too_few()),
        ("21 actions", None, vec![defined(); 21], too_many(21)),
        ("50 actions", None, vec![defined(); 50], too_many(50)),
        (
            "an unspecified first action",
            None,
            vec![unspecified()],
            required(0),
        ),
        (
            "an unspecified second action",
            None,
            vec![defined(), unspecified()],
            required(1),
        ),
        (
            "an undefined second action",
            None,
            vec![defined(), undefined()],
            not_defined(1, 99),
        ),
        // The list's bounds come first, then each action's own rule.
        (
            "21 actions, the first unspecified",
            None,
            std::iter::once(unspecified())
                .chain(std::iter::repeat_n(defined(), 20))
                .collect(),
            too_many(21).and(required(0)),
        ),
        (
            "21 actions, the 2nd and 21st unspecified",
            None,
            std::iter::once(defined())
                .chain(std::iter::once(unspecified()))
                .chain(std::iter::repeat_n(defined(), 18))
                .chain(std::iter::once(unspecified()))
                .collect(),
            too_many(21).and(required(1)).and(required(20)),
        ),
        // Each action's mistake, by index.
        (
            "two unspecified actions",
            None,
            vec![unspecified(), defined(), unspecified()],
            required(0).and(required(2)),
        ),
        (
            "an unspecified action before an undefined one",
            None,
            vec![defined(), unspecified(), undefined()],
            required(1).and(not_defined(2, 99)),
        ),
        (
            "an undefined action before an unspecified one",
            None,
            vec![undefined(), unspecified()],
            not_defined(0, 99).and(required(1)),
        ),
        // The request's validation comes before its sub-account.
        (
            "no action, a malformed default",
            Some(MALFORMED_DEFAULT),
            vec![],
            too_few(),
        ),
        (
            "an unspecified action, a malformed default",
            Some(MALFORMED_DEFAULT),
            vec![unspecified()],
            required(0),
        ),
    ];
    let mut failures = Vec::new();
    for (name, default, actions, want) in cases {
        let (client, seen, _http) = client(default).await;
        match client
            .guard_signer
            .batch_sign_protected_actions(batch(actions))
            .await
        {
            Ok(_) => failures.push(format!("{name}: sent")),
            Err(err) => {
                if let Some(why) = mismatch(&err, &want) {
                    failures.push(format!("{name}: {why}"));
                }
            }
        }
        let sent = seen.lock().unwrap().clone();
        if !sent.is_empty() {
            failures.push(format!("{name}: sent {sent:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// One action and 20, each defined, are sent once, as given.
#[tokio::test]
async fn a_batch_within_its_bounds_is_sent() {
    for count in [1, 20] {
        let (client, seen, _http) = client(None).await;
        client
            .guard_signer
            .batch_sign_protected_actions(batch(vec![defined(); count]))
            .await
            .unwrap_or_else(|err| panic!("{count} actions: {err:?}"));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![BATCH_SIGN.to_owned()],
            "{count}"
        );
    }
}

/// A valid batch with a malformed default sub-account is still refused for
/// its sub-account, as before, with nothing sent.
#[tokio::test]
async fn a_valid_batch_is_refused_for_a_malformed_default_sub_account() {
    let (client, seen, _http) = client(Some(MALFORMED_DEFAULT)).await;
    let err = client
        .guard_signer
        .batch_sign_protected_actions(batch(vec![defined()]))
        .await
        .expect_err("a malformed default sub-account");
    assert!(
        err.violations().is_empty() && err.to_string().contains("subaccount_id"),
        "{err:?}"
    );
    assert!(seen.lock().unwrap().is_empty(), "sent");
}

/// The API's own answer to such a batch, its request validation's
/// `invalid_argument`, reads with the code a refusal raised here carries.
#[tokio::test]
async fn the_api_answer_reads_with_the_same_code() {
    let http = MockHttpServer::spawn(|_| HttpScript::Json {
        status: 400,
        body: json!({"code": "invalid_argument", "message": "validation error"})
            .to_string()
            .into_bytes(),
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client");
    let answered = client
        .guard_signer
        .batch_sign_protected_actions(batch(vec![defined()]))
        .await
        .expect_err("the API refuses");
    assert!(
        matches!(&answered, Error::Api { code, .. } if code == "InvalidArgument"),
        "{answered:?}"
    );
}
