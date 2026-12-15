//! `policies` list and get reads through the public service against a local
//! server: the sub-account and key each sends, the policies it returns, and
//! what it refuses before sending or after the reply.

use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer};
use base64::Engine as _;
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use polyester::models::SubAccountScope;
use polyester::proto::auth::v1::{
    ApiPolicyView, AuthErrorCode, AuthErrorDetail, GetApiPolicyRequest, GetApiPolicyResponse,
    GetSubaccountPolicyRequest, GetSubaccountPolicyResponse, ListApiPoliciesRequest,
    ListApiPoliciesResponse, ListSubaccountPoliciesRequest, ListSubaccountPoliciesResponse,
    PolicyAction, SpotMarketRule, SubaccountPolicyView, market_scope,
};
use polyester::public_id::IdKind;
use polyester::{Client, Config, Error};
use serde_json::json;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const POLICY: u64 = 9_000_000_101;
const OTHER: u64 = 9_000_000_102;
const SUB: u64 = 9_000_000_201;
const DEFAULT_SUB: u64 = 9_000_000_202;
const TEMPLATE: u64 = 9_000_000_301;

/// What the server answers each read with.
#[derive(Clone, Default)]
struct Answers {
    subaccount: Vec<SubaccountPolicyView>,
    api: Vec<ApiPolicyView>,
    deny: bool,
}

/// Each request the server read, with whether it was signed.
#[derive(Default)]
struct Seen {
    list_sub: Vec<ListSubaccountPoliciesRequest>,
    get_sub: Vec<GetSubaccountPolicyRequest>,
    list_api: Vec<ListApiPoliciesRequest>,
    get_api: Vec<GetApiPolicyRequest>,
    unsigned: usize,
}

impl Seen {
    fn count(&self) -> usize {
        self.list_sub.len() + self.get_sub.len() + self.list_api.len() + self.get_api.len()
    }
}

fn ok<M: buffa::Message>(msg: &M) -> HttpScript {
    HttpScript::Raw {
        status: 200,
        headers: vec![("Content-Type".into(), "application/proto".into())],
        body: msg.encode_to_vec(),
    }
}

struct Server {
    client: Client,
    _http: MockHttpServer,
    seen: Arc<Mutex<Seen>>,
}

async fn server(answers: Answers, default_sub: Option<u64>) -> Server {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let log = seen.clone();
    let http = MockHttpServer::spawn(move |req| {
        let mut seen = log.lock().unwrap();
        if !req.has_header("X-API-KEY-ID") {
            seen.unsigned += 1;
        }
        let body = req.body.as_slice();
        match req.path.as_str() {
            "/auth.v1.PolicyService/ListSubaccountPolicies" => {
                seen.list_sub
                    .push(ListSubaccountPoliciesRequest::decode_from_slice(body).unwrap());
            }
            "/auth.v1.PolicyService/GetSubaccountPolicy" => {
                seen.get_sub
                    .push(GetSubaccountPolicyRequest::decode_from_slice(body).unwrap());
            }
            "/auth.v1.PolicyService/ListApiPolicies" => {
                seen.list_api
                    .push(ListApiPoliciesRequest::decode_from_slice(body).unwrap());
            }
            "/auth.v1.PolicyService/GetApiPolicy" => {
                seen.get_api
                    .push(GetApiPolicyRequest::decode_from_slice(body).unwrap());
            }
            _ => return HttpScript::NotFound,
        }
        if answers.deny {
            return denied();
        }
        match req.path.as_str() {
            "/auth.v1.PolicyService/ListSubaccountPolicies" => {
                ok(&ListSubaccountPoliciesResponse {
                    policies: answers.subaccount.clone(),
                    ..Default::default()
                })
            }
            "/auth.v1.PolicyService/GetSubaccountPolicy" => ok(&GetSubaccountPolicyResponse {
                policy: answers.subaccount.first().cloned().into(),
                ..Default::default()
            }),
            "/auth.v1.PolicyService/ListApiPolicies" => ok(&ListApiPoliciesResponse {
                policies: answers.api.clone(),
                ..Default::default()
            }),
            _ => ok(&GetApiPolicyResponse {
                policy: answers.api.first().cloned().into(),
                ..Default::default()
            }),
        }
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        default_sub_account_id: default_sub.map(|id| pid(IdKind::Account, id)),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client");
    client
        .catalogs
        .hydrate_spot_config_json(json!({
            "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 5}]
        }))
        .expect("catalog");
    Server {
        client,
        _http: http,
        seen,
    }
}

/// The API's refusal of a key without the read's permission: permission
/// denied with the typed auth detail.
fn denied() -> HttpScript {
    let detail = AuthErrorDetail {
        code: AuthErrorCode::AUTH_API_KEY_ACCESS_DENIED.into(),
        message: "API key lacks READ_API_POLICIES".into(),
        ..Default::default()
    };
    let body = json!({
        "code": "permission_denied",
        "message": "API key lacks READ_API_POLICIES",
        "details": [{
            "type": "auth.v1.AuthErrorDetail",
            "value": base64::engine::general_purpose::STANDARD_NO_PAD.encode(detail.encode_to_vec()),
        }],
    })
    .to_string();
    HttpScript::Raw {
        status: 403,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: body.into_bytes(),
    }
}

/// When the server says a policy was created and last updated; the
/// nanoseconds are kept.
fn created() -> Timestamp {
    Timestamp {
        seconds: 1_794_505_093,
        nanos: 825_341_001,
        ..Default::default()
    }
}

fn updated() -> Timestamp {
    Timestamp {
        seconds: 1_794_591_493,
        nanos: 7,
        ..Default::default()
    }
}

fn subaccount_view(id: u64) -> SubaccountPolicyView {
    SubaccountPolicyView {
        id,
        created_at: created().into(),
        updated_at: updated().into(),
        name: "desk".into(),
        revision: 3,
        max_open_orders: 50,
        trading_halted: true,
        actions: vec![PolicyAction::TRADE_SPOT.into()],
        spot_markets: vec![SpotMarketRule {
            symbol_id: 1,
            ..Default::default()
        }],
        spot_market_scope: market_scope::Value::ALLOWLIST.into(),
        source_template_id: TEMPLATE,
        source_template_revision: 2,
        ..Default::default()
    }
}

fn api_view(id: u64) -> ApiPolicyView {
    ApiPolicyView {
        id,
        created_at: created().into(),
        name: "bot".into(),
        revision: 1,
        actions: vec![PolicyAction::READ_PNL.into()],
        spot_market_scope: market_scope::Value::ALL.into(),
        ..Default::default()
    }
}

fn subaccount_answers() -> Answers {
    Answers {
        subaccount: vec![subaccount_view(POLICY)],
        ..Default::default()
    }
}

/// The sub-account policy reads send the call's sub-account as the other
/// reads take it: the client's default sub-account for `Default`, none for
/// `Main`, and the one an `Id` names.
#[tokio::test]
async fn subaccount_policy_reads_send_the_sub_account_scope() {
    for (default_sub, scope, want) in [
        (None, SubAccountScope::Default, None),
        (
            Some(DEFAULT_SUB),
            SubAccountScope::Default,
            Some(DEFAULT_SUB),
        ),
        (Some(DEFAULT_SUB), SubAccountScope::Main, None),
        (Some(DEFAULT_SUB), SubAccountScope::Id(SUB), Some(SUB)),
    ] {
        let s = server(subaccount_answers(), default_sub).await;
        let policies = &s.client.policies;
        policies.list_subaccount_policies(scope).await.unwrap();
        policies
            .get_subaccount_policy(&pid(IdKind::Policy, POLICY), scope)
            .await
            .unwrap();
        let seen = s.seen.lock().unwrap();
        assert_eq!(seen.list_sub[0].subaccount_id, want, "{scope:?}");
        assert_eq!(seen.get_sub[0].subaccount_id, want, "{scope:?}");
        assert_eq!(seen.get_sub[0].policy_id, POLICY);
        assert_eq!(seen.unsigned, 0);
    }
}

/// The API-key policy reads take no sub-account: `key_id` is sent as given,
/// and left out when the call names none.
#[tokio::test]
async fn api_policy_reads_send_the_key_as_given() {
    let key = "ak_0123456789abcdef0123456789abcdef";
    for key_id in [None, Some(key)] {
        let answers = Answers {
            api: vec![api_view(POLICY)],
            ..Default::default()
        };
        let s = server(answers, Some(DEFAULT_SUB)).await;
        let policies = &s.client.policies;
        policies.list_api_policies(key_id).await.unwrap();
        policies
            .get_api_policy(&pid(IdKind::Policy, POLICY), key_id)
            .await
            .unwrap();
        let seen = s.seen.lock().unwrap();
        assert_eq!(seen.list_api[0].key_id.as_deref(), key_id);
        assert_eq!(seen.get_api[0].key_id.as_deref(), key_id);
        assert_eq!(seen.get_api[0].policy_id, POLICY);
    }
}

/// The reads return the models the subscriptions deliver, with each spot
/// market named from the client's catalog.
#[tokio::test]
async fn policy_reads_return_the_policies() {
    let answers = Answers {
        subaccount: vec![subaccount_view(POLICY), subaccount_view(OTHER)],
        api: vec![api_view(POLICY)],
        deny: false,
    };
    let s = server(answers, None).await;
    let policies = &s.client.policies;
    let list = policies
        .list_subaccount_policies(SubAccountScope::Default)
        .await
        .unwrap();
    assert_eq!(list.policies.len(), 2);
    assert_eq!(list.policies[1].policy_id, pid(IdKind::Policy, OTHER));
    let p = &list.policies[0];
    assert_eq!(p.policy_id, pid(IdKind::Policy, POLICY));
    assert_eq!(
        (p.name.as_str(), p.revision, p.max_open_orders),
        ("desk", 3, 50)
    );
    assert!(p.trading_halted);
    assert_eq!(p.spot_market_scope, "ALLOWLIST");
    assert_eq!(p.actions, ["TRADE_SPOT"]);
    assert_eq!(p.spot_markets[0].symbol_id, 1);
    assert_eq!(p.spot_markets[0].symbol, "BTC-USDT");
    assert_eq!(p.created_at, Some(created()));
    assert_eq!(p.updated_at, Some(updated()));
    let template = p.source_template.as_ref().unwrap();
    assert_eq!(template.template_id, pid(IdKind::Policy, TEMPLATE));
    assert_eq!(template.template_revision, 2);
    let got = policies
        .get_subaccount_policy(&pid(IdKind::Policy, POLICY), SubAccountScope::Default)
        .await
        .unwrap();
    assert_eq!(&got, p);

    let apis = policies.list_api_policies(None).await.unwrap();
    assert_eq!(apis.policies.len(), 1);
    let a = &apis.policies[0];
    assert_eq!(
        (a.name.as_str(), a.spot_market_scope.as_str()),
        ("bot", "ALL")
    );
    assert_eq!(a.actions, ["READ_PNL"]);
    // An API policy never updated: the server sends no update time.
    assert_eq!(
        (a.created_at.as_ref(), a.updated_at.as_ref()),
        (Some(&created()), None)
    );
    let got = policies
        .get_api_policy(&pid(IdKind::Policy, POLICY), None)
        .await
        .unwrap();
    assert_eq!(&got, a);
}

/// A policy ID that names no ID is refused before sending.
#[tokio::test]
async fn a_policy_id_that_names_no_id_is_refused_before_sending() {
    let s = server(subaccount_answers(), None).await;
    let policies = &s.client.policies;
    for id in ["", "1", "0", "not-base58!"] {
        let err = policies
            .get_subaccount_policy(id, SubAccountScope::Default)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{id:?}: {err:?}");
        let err = policies.get_api_policy(id, None).await.unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{id:?}: {err:?}");
    }
    assert_eq!(s.seen.lock().unwrap().count(), 0);
}

/// A get reply naming another policy or none, and a policy without its ID or
/// with half a template lineage, break the response contract.
#[tokio::test]
async fn a_reply_that_breaks_the_contract_is_refused() {
    let mut half = subaccount_view(POLICY);
    half.source_template_revision = 0;
    let contract = |err: Error| matches!(err, Error::ResponseContract { .. });
    for (name, answers) in [
        (
            "another policy",
            Answers {
                subaccount: vec![subaccount_view(OTHER)],
                api: vec![api_view(OTHER)],
                deny: false,
            },
        ),
        ("no policy", Answers::default()),
        (
            "no ID",
            Answers {
                subaccount: vec![subaccount_view(0)],
                api: vec![api_view(0)],
                deny: false,
            },
        ),
    ] {
        let s = server(answers, None).await;
        let policies = &s.client.policies;
        let id = pid(IdKind::Policy, POLICY);
        let err = policies
            .get_subaccount_policy(&id, SubAccountScope::Default)
            .await
            .unwrap_err();
        assert!(contract(err), "{name}: get subaccount policy");
        let err = policies.get_api_policy(&id, None).await.unwrap_err();
        assert!(contract(err), "{name}: get API policy");
        if name == "no ID" {
            let err = policies
                .list_subaccount_policies(SubAccountScope::Default)
                .await
                .unwrap_err();
            assert!(contract(err), "{name}: list subaccount policies");
            let err = policies.list_api_policies(None).await.unwrap_err();
            assert!(contract(err), "{name}: list API policies");
        }
    }
    let s = server(
        Answers {
            subaccount: vec![half],
            ..Default::default()
        },
        None,
    )
    .await;
    let err = s
        .client
        .policies
        .list_subaccount_policies(SubAccountScope::Default)
        .await
        .unwrap_err();
    assert!(contract(err), "half a lineage");
}

/// A key without the read's permission gets the API's typed denial, named
/// `AUTH_API_KEY_ACCESS_DENIED`, as on the other reads.
#[tokio::test]
async fn a_refused_read_returns_the_refusal() {
    let s = server(
        Answers {
            deny: true,
            ..Default::default()
        },
        None,
    )
    .await;
    let policies = &s.client.policies;
    let id = pid(IdKind::Policy, POLICY);
    let errors = [
        policies
            .list_subaccount_policies(SubAccountScope::Default)
            .await
            .unwrap_err(),
        policies
            .get_subaccount_policy(&id, SubAccountScope::Default)
            .await
            .unwrap_err(),
        policies.list_api_policies(None).await.unwrap_err(),
        policies.get_api_policy(&id, None).await.unwrap_err(),
    ];
    for err in errors {
        assert!(
            matches!(&err, Error::Api { code, .. } if code == "AUTH_API_KEY_ACCESS_DENIED"),
            "{err:?}"
        );
        assert_eq!(
            err.auth_error_code(),
            Some("AUTH_API_KEY_ACCESS_DENIED"),
            "{err:?}"
        );
        assert!(!err.is_retryable(), "{err:?}");
    }
}
