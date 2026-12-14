//! Public contract b1e3b035 (devnet 0.94.3), through the public services
//! against a local server: the multi-kind and multi-state flow filters, the
//! selected dust sources and the dust refusal that names its sources.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use base64::Engine as _;
use buffa::{Enumeration as _, Message as _};
use polyester::models::SubAccountScope;
use polyester::proto::chain::lifecycle::v1::{
    FlowKind, FlowState, ListAccountFlowsRequest, ListAccountFlowsResponse, ListFlowsRequest,
    ListFlowsResponse,
};
use polyester::proto::transfer::v1::{
    DustAssetEligibility, DustIneligibleSource, DustNotEligibleDetail, ErrorCode, ErrorDetail,
    QuoteDustConversionRequest, QuoteDustConversionResponse,
};
use polyester::{Client, Config, Error};
use serde_json::json;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const SIGNED_HEADER: &str = "X-API-KEY-ID";

/// Each request a server saw: its path, whether it was signed, and its body.
type Seen = Arc<Mutex<Vec<(String, bool, Vec<u8>)>>>;

async fn server(reply: impl Fn(&str) -> HttpScript + Send + Sync + 'static) -> (Client, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let http = MockHttpServer::spawn(move |request| {
        log.lock().unwrap().push((
            request.path.clone(),
            request.has_header(SIGNED_HEADER),
            request.body.clone(),
        ));
        reply(&request.path)
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .unwrap();
    // The server lives as long as the test: leak it with the client.
    std::mem::forget(http);
    (client, seen)
}

fn requests(seen: &Seen) -> Vec<(String, bool, Vec<u8>)> {
    std::mem::take(&mut *seen.lock().unwrap())
}

/// The four flow filters: which request, which field.
#[derive(Clone, Copy, Debug)]
enum Filter {
    FlowsKinds,
    FlowsStates,
    AccountKinds,
    AccountStates,
}

impl Filter {
    const ALL: [Filter; 4] = [
        Filter::FlowsKinds,
        Filter::FlowsStates,
        Filter::AccountKinds,
        Filter::AccountStates,
    ];

    fn field(self) -> &'static str {
        match self {
            Filter::FlowsKinds | Filter::AccountKinds => "flow_kinds",
            Filter::FlowsStates | Filter::AccountStates => "flow_states",
        }
    }

    /// `n` valid values, a repeat every other one: the contract counts
    /// repeats against the limit and sends them as given.
    fn values(self, n: usize) -> Vec<i32> {
        let (a, b) = match self {
            Filter::FlowsKinds | Filter::AccountKinds => (
                FlowKind::KIND_DEPOSIT as i32,
                FlowKind::KIND_WITHDRAW as i32,
            ),
            Filter::FlowsStates | Filter::AccountStates => (
                FlowState::STATE_PENDING_SOURCE as i32,
                FlowState::STATE_FAILED as i32,
            ),
        };
        (0..n).map(|i| if i % 2 == 0 { a } else { b }).collect()
    }

    /// Send the filter holding `values`.
    async fn send(self, client: &Client, values: &[i32]) -> Result<(), Error> {
        fn kinds<T: buffa::Enumeration>(v: &[i32]) -> Vec<buffa::EnumValue<T>> {
            v.iter().map(|n| buffa::EnumValue::from(*n)).collect()
        }
        match self {
            Filter::FlowsKinds => client
                .lifecycle
                .list_flows(ListFlowsRequest {
                    flow_kinds: kinds(values),
                    ..Default::default()
                })
                .await
                .map(|_| ()),
            Filter::FlowsStates => client
                .lifecycle
                .list_flows(ListFlowsRequest {
                    flow_states: kinds(values),
                    ..Default::default()
                })
                .await
                .map(|_| ()),
            Filter::AccountKinds => client
                .lifecycle
                .list_account_flows(ListAccountFlowsRequest {
                    flow_kinds: kinds(values),
                    ..Default::default()
                })
                .await
                .map(|_| ()),
            Filter::AccountStates => client
                .lifecycle
                .list_account_flows(ListAccountFlowsRequest {
                    flow_states: kinds(values),
                    ..Default::default()
                })
                .await
                .map(|_| ()),
        }
    }

    fn sent(self, body: &[u8]) -> Vec<i32> {
        match self {
            Filter::FlowsKinds => ListFlowsRequest::decode_from_slice(body)
                .unwrap()
                .flow_kinds
                .iter()
                .map(|v| v.to_i32())
                .collect(),
            Filter::FlowsStates => ListFlowsRequest::decode_from_slice(body)
                .unwrap()
                .flow_states
                .iter()
                .map(|v| v.to_i32())
                .collect(),
            Filter::AccountKinds => ListAccountFlowsRequest::decode_from_slice(body)
                .unwrap()
                .flow_kinds
                .iter()
                .map(|v| v.to_i32())
                .collect(),
            Filter::AccountStates => ListAccountFlowsRequest::decode_from_slice(body)
                .unwrap()
                .flow_states
                .iter()
                .map(|v| v.to_i32())
                .collect(),
        }
    }
}

/// Every flow filter of `lifecycle.list_flows` and
/// `lifecycle.list_account_flows` follows its contract rule (at most 100
/// entries, repeats counted, each a defined value other than unspecified):
/// exactly 100 are sent as given, and 101, an unspecified or an unknown value
/// is refused before anything is sent.
#[tokio::test]
async fn flow_filters_follow_the_contract_rule() {
    let (client, seen) = server(|path| match path {
        "/chain.lifecycle.v1.LifecycleReadService/ListFlows" => {
            connect_proto_ok(&ListFlowsResponse::default())
        }
        _ => connect_proto_ok(&ListAccountFlowsResponse::default()),
    })
    .await;
    for filter in Filter::ALL {
        let field = filter.field();
        let mut too_many = filter.values(100);
        too_many.push(too_many[0]);
        let mut unspecified = filter.values(3);
        unspecified.push(0);
        let mut unknown = filter.values(1);
        unknown.push(99);
        for (values, want) in [
            (
                too_many,
                format!("{field} holds at most 100 values, not 101"),
            ),
            (unspecified, format!("{field} holds an unspecified value")),
            (
                unknown,
                format!("{field} holds 99, a value this SDK does not know"),
            ),
        ] {
            let err = filter.send(&client, &values).await.unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{filter:?}: {err:?}");
            assert!(err.to_string().contains(&want), "{filter:?}: {err}");
        }
        assert!(
            requests(&seen).is_empty(),
            "{filter:?}: a refused filter was sent"
        );

        let at_limit = filter.values(100);
        filter.send(&client, &at_limit).await.unwrap();
        let sent = requests(&seen);
        assert_eq!(sent.len(), 1, "{filter:?}");
        assert_eq!(filter.sent(&sent[0].2), at_limit, "{filter:?}");
        // The public list goes unsigned, the account list signed.
        let signed = matches!(filter, Filter::AccountKinds | Filter::AccountStates);
        assert_eq!(sent[0].1, signed, "{filter:?}");

        // No selection selects every value the scope allows.
        filter.send(&client, &[]).await.unwrap();
        assert_eq!(filter.sent(&requests(&seen)[0].2), Vec::<i32>::new());
    }
}

/// `dust.quote_selected` sends the selected sources in the order given, and
/// `dust.quote` sends none; a selection of more than 20, a repeated ID or ID
/// 0 is refused before sending, and exactly 20 distinct IDs pass.
#[tokio::test]
async fn dust_quote_sends_the_selected_sources() {
    let (client, seen) = server(|_| {
        connect_proto_ok(&QuoteDustConversionResponse {
            quote_id: Some("dq_1".into()),
            target_asset_id: 3,
            ..Default::default()
        })
    })
    .await;
    client
        .dust
        .quote_selected(3, &[7, 2, 9], SubAccountScope::Id(5))
        .await
        .unwrap();
    client.dust.quote(3, SubAccountScope::Id(5)).await.unwrap();
    let twenty: Vec<u32> = (1..=20).collect();
    client
        .dust
        .quote_selected(3, &twenty, SubAccountScope::Id(5))
        .await
        .unwrap();
    let sent = requests(&seen);
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|(_, signed, _)| *signed));
    let sources = |i: usize| {
        let q = QuoteDustConversionRequest::decode_from_slice(&sent[i].2).unwrap();
        assert_eq!((q.subaccount_id, q.target_asset_id), (5, 3));
        q.source_asset_ids
    };
    assert_eq!(sources(0), vec![7, 2, 9]);
    assert_eq!(sources(1), Vec::<u32>::new());
    assert_eq!(sources(2), twenty);

    let twenty_one: Vec<u32> = (1..=21).collect();
    for (ids, want) in [
        (
            twenty_one.as_slice(),
            "source_asset_ids holds at most 20 IDs, not 21",
        ),
        (&[4, 6, 4][..], "source_asset_ids repeats 4"),
        (&[5, 0][..], "source_asset_ids IDs must be positive"),
    ] {
        let err = client
            .dust
            .quote_selected(3, ids, SubAccountScope::Id(5))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Validation(_)), "{want}: {err:?}");
        assert!(err.to_string().contains(want), "{want}: {err}");
    }
    let err = client
        .dust
        .quote_selected(0, &[7], SubAccountScope::Id(5))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Validation(_)), "{err:?}");
    assert!(requests(&seen).is_empty(), "a refused selection was sent");
}

/// A selection with a balance that no longer converts is refused whole: the
/// refusal still reads `ERROR_CODE_DUST_NOT_ELIGIBLE`, final, with the message
/// that names the refused IDs, beside the new `DustNotEligibleDetail`.
#[tokio::test]
async fn dust_refusal_with_its_sources_reads_dust_not_eligible() {
    let b64 = |bytes: Vec<u8>| base64::engine::general_purpose::STANDARD.encode(bytes);
    let message = "selected balances do not convert as dust: asset ids 7, 9";
    let body = json!({
        "code": "failed_precondition",
        "message": message,
        "details": [
            {
                "type": "transfer.v1.ErrorDetail",
                "value": b64(ErrorDetail {
                    code: ErrorCode::ERROR_CODE_DUST_NOT_ELIGIBLE.into(),
                    ..Default::default()
                }
                .encode_to_vec()),
            },
            {
                "type": "transfer.v1.DustNotEligibleDetail",
                "value": b64(DustNotEligibleDetail {
                    sources: vec![
                        DustIneligibleSource {
                            asset_id: 7,
                            eligibility:
                                DustAssetEligibility::DUST_ASSET_ELIGIBILITY_TRADABLE.into(),
                            ..Default::default()
                        },
                        DustIneligibleSource {
                            asset_id: 9,
                            eligibility:
                                DustAssetEligibility::DUST_ASSET_ELIGIBILITY_NO_BALANCE.into(),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }
                .encode_to_vec()),
            },
        ],
    })
    .to_string();
    let (client, _) = server(move |_| HttpScript::Raw {
        status: 400,
        headers: vec![
            ("Content-Type".into(), "application/json".into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.clone().into_bytes(),
    })
    .await;
    let err = client
        .dust
        .quote_selected(3, &[7, 9], SubAccountScope::Default)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_DUST_NOT_ELIGIBLE"),
        "{err:?}"
    );
    assert!(!err.is_retryable(), "{err:?}");
    // The contract's whole message comes through, after the Connect code the
    // SDK puts before it.
    assert!(
        matches!(&err, Error::Api { message: got, .. } if got.ends_with(message)),
        "{err:?}"
    );
}

const SELECTION_REFUSAL: &str = "selected balances do not convert as dust: asset ids 1, 12";

/// A raw HTTP answer with `status`, `content_type` and `body`.
fn raw_answer(status: u16, content_type: &str, body: String) -> HttpScript {
    HttpScript::Raw {
        status,
        headers: vec![
            ("Content-Type".into(), content_type.into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.into_bytes(),
    }
}

/// A ConnectRPC `failed_precondition` refusal: a `transfer.v1.ErrorDetail`
/// with `code`, then `sources` in a `DustNotEligibleDetail` when given.
fn dust_refusal(code: ErrorCode, sources: Option<Vec<(u32, i32)>>) -> String {
    dust_refusal_with(
        code,
        sources.map(|sources| DustNotEligibleDetail {
            sources: sources
                .into_iter()
                .map(|(asset_id, eligibility)| DustIneligibleSource {
                    asset_id,
                    eligibility: buffa::EnumValue::from(eligibility),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }),
    )
}

/// A ConnectRPC `failed_precondition` refusal: a `transfer.v1.ErrorDetail`
/// with `code`, then `detail` when given.
fn dust_refusal_with(code: ErrorCode, detail: Option<DustNotEligibleDetail>) -> String {
    let b64 = |bytes: Vec<u8>| base64::engine::general_purpose::STANDARD.encode(bytes);
    let mut details = vec![json!({
        "type": "transfer.v1.ErrorDetail",
        "value": b64(ErrorDetail { code: code.into(), ..Default::default() }.encode_to_vec()),
    })];
    if let Some(detail) = detail {
        details.push(json!({
            "type": "transfer.v1.DustNotEligibleDetail",
            "value": b64(detail.encode_to_vec()),
        }));
    }
    json!({ "code": "failed_precondition", "message": SELECTION_REFUSAL, "details": details })
        .to_string()
}

/// The error a selection's quote is refused with when the server answers
/// `body` with `status` and `content_type`.
async fn quote_refusal(status: u16, content_type: &'static str, body: String) -> Error {
    let (client, _) = server(move |_| raw_answer(status, content_type, body.clone())).await;
    client
        .dust
        .quote_selected(1, &[1, 12], SubAccountScope::Default)
        .await
        .unwrap_err()
}

/// A DUST_NOT_ELIGIBLE refusal names each refused balance and why, from its
/// `DustNotEligibleDetail`, in the detail's order.
#[tokio::test]
async fn dust_not_eligible_names_each_refused_balance() {
    let err = quote_refusal(
        400,
        "application/json",
        dust_refusal(
            ErrorCode::ERROR_CODE_DUST_NOT_ELIGIBLE,
            Some(vec![
                (
                    1,
                    DustAssetEligibility::DUST_ASSET_ELIGIBILITY_TARGET_ASSET as i32,
                ),
                (
                    12,
                    DustAssetEligibility::DUST_ASSET_ELIGIBILITY_TRADABLE as i32,
                ),
            ]),
        ),
    )
    .await;
    assert!(
        matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_DUST_NOT_ELIGIBLE"),
        "{err:?}"
    );
    assert_eq!(
        err.dust_not_eligible(),
        Some(vec![
            polyester::models::DustIneligibleSource {
                asset_id: 1,
                eligibility: "target_asset".into(),
            },
            polyester::models::DustIneligibleSource {
                asset_id: 12,
                eligibility: "tradable".into(),
            },
        ])
    );
}

/// An eligibility newer than this SDK reads `UNKNOWN(<n>)`, as a balance's
/// does, and never fails the refusal.
#[tokio::test]
async fn dust_not_eligible_reads_an_unknown_eligibility() {
    let err = quote_refusal(
        400,
        "application/json",
        dust_refusal(
            ErrorCode::ERROR_CODE_DUST_NOT_ELIGIBLE,
            Some(vec![
                (
                    1,
                    DustAssetEligibility::DUST_ASSET_ELIGIBILITY_TRADABLE as i32,
                ),
                (12, 99),
            ]),
        ),
    )
    .await;
    let sources = err.dust_not_eligible().expect("the refused balances");
    let read: Vec<(u32, &str)> = sources
        .iter()
        .map(|s| (s.asset_id, s.eligibility.as_str()))
        .collect();
    assert_eq!(read, [(1, "tradable"), (12, "UNKNOWN(99)")], "{err:?}");
}

/// Without the detail, and for every other refusal, there is no list.
#[tokio::test]
async fn dust_not_eligible_is_none_without_its_detail() {
    for code in [
        ErrorCode::ERROR_CODE_DUST_NOT_ELIGIBLE,
        ErrorCode::ERROR_CODE_DUST_QUOTE_EXPIRED,
    ] {
        let err = quote_refusal(400, "application/json", dust_refusal(code, None)).await;
        assert!(
            matches!(&err, Error::Api { code: got, .. } if got == code.proto_name()),
            "{err:?}"
        );
        assert_eq!(err.dust_not_eligible(), None, "{code:?}");
    }
}

/// A REST problem carries no `DustNotEligibleDetail`: the refusal keeps its
/// code and the message that names the refused IDs, without a list.
#[tokio::test]
async fn dust_not_eligible_rest_problem_names_no_balance() {
    let body = json!({ "status": 400, "code": "DUST_NOT_ELIGIBLE", "detail": SELECTION_REFUSAL });
    let err = quote_refusal(400, "application/problem+json", body.to_string()).await;
    assert!(
        matches!(&err, Error::Api { code, message, .. }
            if code == "ERROR_CODE_DUST_NOT_ELIGIBLE" && message.contains(SELECTION_REFUSAL)),
        "{err:?}"
    );
    assert_eq!(err.dust_not_eligible(), None);
}

/// A payout that rounds down to zero names no balance: the flag is true and
/// the list empty.
#[tokio::test]
async fn dust_payout_rounds_to_zero_names_no_balance() {
    let detail = DustNotEligibleDetail {
        payout_rounds_to_zero: true,
        ..Default::default()
    };
    let err = quote_refusal(
        400,
        "application/json",
        dust_refusal_with(ErrorCode::ERROR_CODE_DUST_NOT_ELIGIBLE, Some(detail)),
    )
    .await;
    assert!(
        matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_DUST_NOT_ELIGIBLE"),
        "{err:?}"
    );
    assert_eq!(err.dust_payout_rounds_to_zero(), Some(true), "{err:?}");
    assert_eq!(err.dust_not_eligible(), Some(vec![]), "{err:?}");
}

/// Refused balances read `Some(false)`; without the detail, and for every
/// other refusal, there is no flag.
#[tokio::test]
async fn dust_payout_rounds_to_zero_otherwise() {
    let refused = dust_refusal(
        ErrorCode::ERROR_CODE_DUST_NOT_ELIGIBLE,
        Some(vec![(
            12,
            DustAssetEligibility::DUST_ASSET_ELIGIBILITY_TRADABLE as i32,
        )]),
    );
    let err = quote_refusal(400, "application/json", refused).await;
    assert_eq!(err.dust_payout_rounds_to_zero(), Some(false), "{err:?}");
    for code in [
        ErrorCode::ERROR_CODE_DUST_NOT_ELIGIBLE,
        ErrorCode::ERROR_CODE_DUST_QUOTE_EXPIRED,
    ] {
        let err = quote_refusal(400, "application/json", dust_refusal(code, None)).await;
        assert_eq!(err.dust_payout_rounds_to_zero(), None, "{code:?}");
    }
}
