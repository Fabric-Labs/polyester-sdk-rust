//! Daily rewards through the public `daily_claims` service against a local
//! server, in binary and JSON: what the status read and the claim send and
//! return, that a repeated claim returns the same claim, that refusals keep
//! their codes, and that nothing is sent again by the SDK.

use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer};
use base64::Engine as _;
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use polyester::codecs::scalars::format_uint64_id;
use polyester::errors::claim_codes;
use polyester::models::{
    DailyClaimCampaign, DailyClaimPolicy, DailyClaimState, DailyClaimTransfer,
};
use polyester::proto::auth::v1::{AuthErrorCode, AuthErrorDetail};
use polyester::proto::claims::v1::{
    ClaimCampaign, ClaimDailyRewardRequest, ClaimDailyRewardResponse, ClaimPolicy,
    DailyClaimReward, DailyClaimState as ProtoState, DailyClaimTransfer as ProtoTransfer,
    ErrorCode, ErrorDetail, GetDailyClaimStatusResponse,
};
use polyester::proto::polyester::r#type::v1::U128;
use polyester::public_id::IdKind;
use polyester::transport::WireFormat;
use polyester::{Client, Config, Error};
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const STATUS: &str = "/claims.v1.ClaimsService/GetDailyClaimStatus";
const CLAIM: &str = "/claims.v1.ClaimsService/ClaimDailyReward";
const WIRES: [WireFormat; 2] = [WireFormat::Binary, WireFormat::Json];
/// 2026-12-02T00:00:00Z, the next UTC day.
const RESET: i64 = 1_796_169_600;
/// 1.5 at 18 decimals.
const ONE_AND_A_HALF_E18: u64 = 1_500_000_000_000_000_000;

fn answer<M: buffa::Message + serde::Serialize>(wire: WireFormat, msg: &M) -> HttpScript {
    let (content_type, body) = match wire {
        WireFormat::Binary => ("application/proto", msg.encode_to_vec()),
        WireFormat::Json => ("application/json", serde_json::to_vec(msg).unwrap()),
    };
    HttpScript::Raw {
        status: 200,
        headers: vec![("Content-Type".into(), content_type.into())],
        body,
    }
}

fn request<M: buffa::Message + serde::de::DeserializeOwned + Default>(
    wire: WireFormat,
    body: &[u8],
) -> M {
    match wire {
        WireFormat::Binary => M::decode_from_slice(body).expect("binary request"),
        WireFormat::Json => serde_json::from_slice(body).expect("JSON request"),
    }
}

/// A Connect error answer carrying one typed detail.
fn connect_error(status: u16, code: &str, type_name: &str, detail: Vec<u8>) -> HttpScript {
    let body = json!({
        "code": code,
        "message": "refused",
        "details": [{
            "type": type_name,
            "value": base64::engine::general_purpose::STANDARD_NO_PAD.encode(detail),
        }],
    })
    .to_string();
    HttpScript::Raw {
        status,
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.into_bytes(),
    }
}

fn claim_error(status: u16, code: &str, claim_code: ErrorCode, claim_id: &str) -> HttpScript {
    let detail = ErrorDetail {
        code: claim_code.into(),
        claim_id: claim_id.into(),
        ..Default::default()
    };
    connect_error(
        status,
        code,
        "claims.v1.ErrorDetail",
        detail.encode_to_vec(),
    )
}

fn ts(seconds: i64) -> buffa::MessageField<Timestamp> {
    Timestamp {
        seconds,
        ..Default::default()
    }
    .into()
}

fn reward() -> DailyClaimReward {
    DailyClaimReward {
        asset_id: 2,
        asset_code: "USDT".into(),
        amount_e18: U128 {
            hi: 0,
            lo: ONE_AND_A_HALF_E18,
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

fn campaign() -> buffa::MessageField<ClaimCampaign> {
    ClaimCampaign {
        campaign_id: "camp-1".into(),
        name: "Daily USDT".into(),
        description: "A daily reward".into(),
        claim_policy: ClaimPolicy::UTC_DAILY.into(),
        ..Default::default()
    }
    .into()
}

fn want_campaign() -> DailyClaimCampaign {
    DailyClaimCampaign {
        campaign_id: "camp-1".into(),
        name: "Daily USDT".into(),
        description: "A daily reward".into(),
        claim_policy: Some(DailyClaimPolicy::UtcDaily),
    }
}

/// A claims server that keeps one claim per day, as the contract does: the
/// first claim fixes the destination, and every later claim returns it.
struct Server {
    client: Client,
    http: MockHttpServer,
    claims: Arc<Mutex<Vec<ClaimDailyRewardRequest>>>,
}

async fn server(wire: WireFormat, default_sub_account_id: Option<String>) -> Server {
    let claims = Arc::new(Mutex::new(Vec::<ClaimDailyRewardRequest>::new()));
    let log = claims.clone();
    let http = MockHttpServer::spawn(move |req| match req.path.as_str() {
        STATUS => answer(
            wire,
            &GetDailyClaimStatusResponse {
                state: ProtoState::CLAIM_PAYOUT_DELAYED.into(),
                reset_at: ts(RESET),
                rewards: vec![reward()],
                claim_id: Some("claim-1".into()),
                campaign: campaign(),
                subaccount_id: 42,
                payout_delay_reason: ErrorCode::ERROR_CODE_CLAIM_PAYOUT_UNAVAILABLE.into(),
                ..Default::default()
            },
        ),
        CLAIM => {
            let mut log = log.lock().unwrap();
            log.push(request(wire, &req.body));
            // The destination of the day's first claim.
            let destination = log[0].subaccount_id;
            answer(
                wire,
                &ClaimDailyRewardResponse {
                    claim_id: "claim-1".into(),
                    state: ProtoState::CLAIM_CLAIMED.into(),
                    claimed_at: ts(RESET - 3_600),
                    rewards: vec![reward()],
                    transfers: vec![ProtoTransfer {
                        asset_id: 2,
                        transfer_id: "xfer-1".into(),
                        ..Default::default()
                    }],
                    reset_at: ts(RESET),
                    campaign: campaign(),
                    subaccount_id: destination,
                    ..Default::default()
                },
            )
        }
        _ => HttpScript::NotFound,
    })
    .await;
    let client = api_key_client(&http, wire, default_sub_account_id);
    Server {
        client,
        http,
        claims,
    }
}

fn api_key_client(
    http: &MockHttpServer,
    wire: WireFormat,
    default_sub_account_id: Option<String>,
) -> Client {
    Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        wire_format: wire,
        default_sub_account_id,
        ..Default::default()
    })
    .expect("client")
}

/// `get_status` returns the state, the exact amounts, the reset time, the
/// claim, its campaign and destination, and why its payout is delayed.
#[tokio::test]
async fn status_returns_todays_reward_and_claim() {
    for wire in WIRES {
        let s = server(wire, None).await;
        let status = s.client.daily_claims.get_status().await.expect("status");
        assert_eq!(
            status.state,
            Some(DailyClaimState::PayoutDelayed),
            "{wire:?}"
        );
        assert_eq!(status.reset_at.unwrap().seconds, RESET, "{wire:?}");
        assert_eq!(status.rewards.len(), 1, "{wire:?}");
        let reward = &status.rewards[0];
        assert_eq!(
            (reward.asset_id, reward.asset_code.as_str()),
            (2, "USDT"),
            "{wire:?}"
        );
        assert_eq!(reward.amount.as_scaled(), i128::from(ONE_AND_A_HALF_E18));
        assert_eq!(reward.amount.scale(), Some(18), "{wire:?}");
        assert_eq!(reward.amount.asset_id(), Some(2), "{wire:?}");
        assert_eq!(status.claim_id.as_deref(), Some("claim-1"), "{wire:?}");
        assert_eq!(status.campaign, Some(want_campaign()), "{wire:?}");
        assert_eq!(
            status.subaccount_id,
            Some(pid(IdKind::Account, 42)),
            "{wire:?}"
        );
        assert_eq!(
            status.payout_delay_reason.as_deref(),
            Some(claim_codes::CLAIM_PAYOUT_UNAVAILABLE),
            "{wire:?}"
        );
        assert_eq!(s.http.requests.load(Ordering::SeqCst), 1, "{wire:?}");
    }
}

/// `claim` sends the destination and returns the claim with its transfers,
/// completion time and destination.
#[tokio::test]
async fn claim_pays_the_named_destination() {
    for wire in WIRES {
        let s = server(wire, None).await;
        let claim = s.client.daily_claims.claim(Some(42)).await.expect("claim");
        assert_eq!(claim.claim_id, "claim-1", "{wire:?}");
        assert_eq!(claim.state, Some(DailyClaimState::Claimed), "{wire:?}");
        assert_eq!(claim.claimed_at.unwrap().seconds, RESET - 3_600, "{wire:?}");
        assert_eq!(claim.reset_at.unwrap().seconds, RESET, "{wire:?}");
        assert_eq!(
            claim.transfers,
            vec![DailyClaimTransfer {
                asset_id: 2,
                transfer_id: "xfer-1".into(),
            }],
            "{wire:?}"
        );
        assert_eq!(
            claim.rewards[0].amount.as_scaled(),
            i128::from(ONE_AND_A_HALF_E18)
        );
        assert_eq!(claim.campaign, Some(want_campaign()), "{wire:?}");
        assert_eq!(
            claim.subaccount_id,
            Some(pid(IdKind::Account, 42)),
            "{wire:?}"
        );
        assert_eq!(s.claims.lock().unwrap()[0].subaccount_id, 42, "{wire:?}");
    }
}

/// An omitted destination pays the main account even when the client has a
/// default sub-account configured; a named sub-account is sent as given, and
/// sub-account 0 is refused before anything is sent.
#[tokio::test]
async fn an_omitted_destination_pays_the_main_account_whatever_the_default() {
    for wire in WIRES {
        let s = server(wire, Some(format_uint64_id(7))).await;
        let main = s.client.daily_claims.claim(None).await.expect("main");
        assert_eq!(main.subaccount_id, None, "{wire:?}");
        let err = s
            .client
            .daily_claims
            .claim(Some(0))
            .await
            .expect_err("zero");
        assert!(matches!(err, Error::Validation(_)), "{err:?}");
        let sent = s.claims.lock().unwrap();
        assert_eq!(
            sent.iter().map(|r| r.subaccount_id).collect::<Vec<_>>(),
            vec![0],
            "{wire:?}"
        );
    }
}

/// A repeated claim the same day returns the same claim and its first
/// destination, whatever destination it names; each call sends one request.
#[tokio::test]
async fn a_repeated_claim_returns_the_same_claim() {
    for wire in WIRES {
        let s = server(wire, None).await;
        let first = s.client.daily_claims.claim(Some(42)).await.expect("first");
        let again = s.client.daily_claims.claim(None).await.expect("again");
        assert_eq!(again, first, "{wire:?}");
        assert_eq!(
            again.subaccount_id,
            Some(pid(IdKind::Account, 42)),
            "{wire:?}"
        );
        assert_eq!(s.http.requests.load(Ordering::SeqCst), 2, "{wire:?}");
    }
}

/// A key without `READ_DAILY_CLAIMS` or `CLAIM_DAILY_REWARD` is refused with
/// `AUTH_API_KEY_ACCESS_DENIED`, final, and the call is sent once.
#[tokio::test]
async fn a_key_without_the_permission_is_refused() {
    let detail = AuthErrorDetail {
        code: AuthErrorCode::AUTH_API_KEY_ACCESS_DENIED.into(),
        message: "API key policy does not grant CLAIM_DAILY_REWARD".into(),
        ..Default::default()
    }
    .encode_to_vec();
    for wire in WIRES {
        let detail = detail.clone();
        let http = MockHttpServer::spawn(move |_| {
            connect_error(
                403,
                "permission_denied",
                "auth.v1.AuthErrorDetail",
                detail.clone(),
            )
        })
        .await;
        let client = api_key_client(&http, wire, None);
        let err = client.daily_claims.claim(None).await.expect_err("refused");
        assert_eq!(
            err.auth_error_code(),
            Some("AUTH_API_KEY_ACCESS_DENIED"),
            "{err:?}"
        );
        assert!(err.to_string().contains("CLAIM_DAILY_REWARD"), "{err}");
        assert!(!err.is_retryable(), "{err:?}");
        assert!(!err.mutation_outcome_unknown(), "{err:?}");
        let err = client.daily_claims.get_status().await.expect_err("refused");
        assert_eq!(
            err.auth_error_code(),
            Some("AUTH_API_KEY_ACCESS_DENIED"),
            "{err:?}"
        );
        assert_eq!(http.requests.load(Ordering::SeqCst), 2, "{wire:?}");
    }
}

/// An unconfirmed payout is an unknown outcome naming the claim, and the
/// SDK does not send the claim again by itself.
#[tokio::test]
async fn an_unknown_claim_outcome_names_the_claim_and_is_not_retried() {
    let http = MockHttpServer::spawn(|_| {
        claim_error(
            503,
            "unavailable",
            ErrorCode::ERROR_CODE_CLAIM_OUTCOME_UNKNOWN,
            "claim-1",
        )
    })
    .await;
    let client = api_key_client(&http, WireFormat::Binary, None);
    let err = client.daily_claims.claim(None).await.expect_err("unknown");
    assert!(
        matches!(&err, Error::Api { code, .. } if code == claim_codes::CLAIM_OUTCOME_UNKNOWN),
        "{err:?}"
    );
    assert_eq!(err.claim_id(), Some("claim-1"));
    assert!(err.mutation_outcome_unknown(), "{err:?}");
    assert!(!err.is_retryable(), "{err:?}");
    assert_eq!(http.requests.load(Ordering::SeqCst), 1);
}

/// Every other claims refusal keeps its `claims.v1.ErrorCode` and is sent
/// once.
#[tokio::test]
async fn claim_refusals_keep_their_codes() {
    for (status, connect, code, retryable) in [
        (
            400,
            "failed_precondition",
            ErrorCode::ERROR_CODE_SOCIAL_VERIFICATION_REQUIRED,
            false,
        ),
        (
            400,
            "failed_precondition",
            ErrorCode::ERROR_CODE_CLAIM_UNAVAILABLE,
            false,
        ),
        (
            404,
            "not_found",
            ErrorCode::ERROR_CODE_SUBACCOUNT_NOT_FOUND,
            false,
        ),
        (409, "aborted", ErrorCode::ERROR_CODE_CONFLICT, true),
        (
            503,
            "unavailable",
            ErrorCode::ERROR_CODE_CLAIM_PAYOUT_UNAVAILABLE,
            false,
        ),
        // "Please try again later.": nothing was paid, so it is retryable.
        (
            503,
            "unavailable",
            ErrorCode::ERROR_CODE_CLAIM_TEMPORARILY_UNAVAILABLE,
            true,
        ),
    ] {
        let http = MockHttpServer::spawn(move |_| claim_error(status, connect, code, "")).await;
        let client = api_key_client(&http, WireFormat::Json, None);
        let err = client.daily_claims.claim(None).await.expect_err("refused");
        let name = buffa::Enumeration::proto_name(&code);
        assert!(
            matches!(&err, Error::Api { code, .. } if code == name),
            "{name}: {err:?}"
        );
        assert_eq!(err.is_retryable(), retryable, "{name}: {err:?}");
        assert!(!err.mutation_outcome_unknown(), "{name}: {err:?}");
        assert_eq!(err.claim_id(), None, "{name}");
        assert_eq!(http.requests.load(Ordering::SeqCst), 1, "{name}");
    }

    // A refused grant is a permission refusal with its code; the service
    // failing is a server error, an unknown outcome for a claim.
    let http = MockHttpServer::spawn(|_| {
        claim_error(
            403,
            "permission_denied",
            ErrorCode::ERROR_CODE_PERMISSION_DENIED,
            "",
        )
    })
    .await;
    let err = api_key_client(&http, WireFormat::Json, None)
        .daily_claims
        .claim(None)
        .await
        .expect_err("denied");
    assert!(
        matches!(&err, Error::PermissionDenied { code, .. } if code == claim_codes::PERMISSION_DENIED),
        "{err:?}"
    );
    let http = MockHttpServer::spawn(|_| {
        claim_error(
            503,
            "unavailable",
            ErrorCode::ERROR_CODE_SERVICE_UNAVAILABLE,
            "",
        )
    })
    .await;
    let err = api_key_client(&http, WireFormat::Json, None)
        .daily_claims
        .claim(None)
        .await
        .expect_err("unavailable");
    assert!(
        matches!(&err, Error::Server { code: Some(code), .. } if code == "ERROR_CODE_SERVICE_UNAVAILABLE"),
        "{err:?}"
    );
    assert!(err.mutation_outcome_unknown(), "{err:?}");
    assert_eq!(http.requests.load(Ordering::SeqCst), 1);
}

/// `CLAIM_OUTCOME_UNKNOWN` keeps its claim whatever shape the answer takes:
/// a typed detail under a code-only ConnectRPC message, or a REST problem at
/// 503 or 504.
#[tokio::test]
async fn an_unknown_claim_outcome_keeps_its_claim_on_every_shape() {
    let check = |err: Error, shape: &str| {
        assert!(
            matches!(&err, Error::Api { code, .. } if code == claim_codes::CLAIM_OUTCOME_UNKNOWN),
            "{shape}: {err:?}"
        );
        assert_eq!(err.claim_id(), Some("claim-1"), "{shape}: {err:?}");
        assert!(err.mutation_outcome_unknown(), "{shape}: {err:?}");
        assert!(!err.is_retryable(), "{shape}: {err:?}");
    };
    for (status, message) in [
        (503u16, "ERROR_CODE_CLAIM_OUTCOME_UNKNOWN"),
        (503, "CLAIM_OUTCOME_UNKNOWN"),
        (504, "claim payout result is not confirmed yet"),
        (504, "ERROR_CODE_CLAIM_OUTCOME_UNKNOWN"),
    ] {
        let detail = ErrorDetail {
            code: ErrorCode::ERROR_CODE_CLAIM_OUTCOME_UNKNOWN.into(),
            claim_id: "claim-1".into(),
            ..Default::default()
        }
        .encode_to_vec();
        let http = MockHttpServer::spawn(move |_| {
            let body = json!({
                "code": "unavailable",
                "message": message,
                "details": [{
                    "type": "claims.v1.ErrorDetail",
                    "value": base64::engine::general_purpose::STANDARD_NO_PAD.encode(&detail),
                }],
            })
            .to_string();
            HttpScript::Raw {
                status,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: body.into_bytes(),
            }
        })
        .await;
        let err = api_key_client(&http, WireFormat::Binary, None)
            .daily_claims
            .claim(None)
            .await
            .expect_err("unknown");
        check(err, &format!("{status} {message}"));
        assert_eq!(
            http.requests.load(Ordering::SeqCst),
            1,
            "{status} {message}"
        );
    }
    for status in [503u16, 504] {
        let http = MockHttpServer::spawn(move |_| {
            let body = json!({
                "status": 503,
                "detail": "claim payout result is not confirmed yet",
                "code": "CLAIM_OUTCOME_UNKNOWN",
                "claim_id": "claim-1",
            })
            .to_string();
            HttpScript::Raw {
                status,
                headers: vec![("Content-Type".into(), "application/problem+json".into())],
                body: body.into_bytes(),
            }
        })
        .await;
        let err = api_key_client(&http, WireFormat::Json, None)
            .daily_claims
            .claim(None)
            .await
            .expect_err("unknown");
        check(err, &format!("REST {status}"));
        assert_eq!(http.requests.load(Ordering::SeqCst), 1, "{status}");
    }
}

/// The payout delay refusals read the same from a REST problem: an
/// `Error::Api` with a known outcome, not retryable. A REST `CONFLICT` from
/// the claims service stays its retryable refusal.
#[tokio::test]
async fn rest_claim_refusals_keep_their_meaning() {
    for (status, code, retryable) in [
        (503u16, "CLAIM_TEMPORARILY_UNAVAILABLE", true),
        (503, "CLAIM_PAYOUT_UNAVAILABLE", false),
        (409, "CONFLICT", true),
    ] {
        let http = MockHttpServer::spawn(move |_| {
            let body = json!({"status": status, "detail": "refused", "code": code}).to_string();
            HttpScript::Raw {
                status,
                headers: vec![("Content-Type".into(), "application/problem+json".into())],
                body: body.into_bytes(),
            }
        })
        .await;
        let err = api_key_client(&http, WireFormat::Json, None)
            .daily_claims
            .claim(None)
            .await
            .expect_err("refused");
        let want = format!("ERROR_CODE_{code}");
        assert!(
            matches!(&err, Error::Api { code, .. } if *code == want),
            "{code}: {err:?}"
        );
        assert!(!err.mutation_outcome_unknown(), "{code}: {err:?}");
        assert_eq!(err.is_retryable(), retryable, "{code}: {err:?}");
        assert_eq!(http.requests.load(Ordering::SeqCst), 1, "{code}");
    }
}
