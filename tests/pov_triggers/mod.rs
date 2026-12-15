//! POV (percent-of-volume) triggers through the public `triggers` service
//! against a local server, in binary and JSON: a create sends
//! `TriggerIntent.pov`, a read decodes its settings and its progress at the
//! pair's scale, the `trigger_type` filters send `POV`, a create the contract
//! refuses sends nothing, and the server's POV refusals read the same over
//! ConnectRPC and REST.

use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer};
use base64::Engine as _;
use buffa::Message as _;
use buffa_types::google::protobuf::Timestamp;
use polyester::models::{
    CancelAllTriggersOpts, CreateOrderType, CreateSide, CreateTimeInForce, CreateTriggerParams,
    CreateTriggerType, ListTriggersOpts, SubAccountScope, TriggerDetails,
};
use polyester::proto::orders::v1::{ErrorCode, ErrorDetail, Side};
use polyester::proto::polyester::r#type::v1::U128;
use polyester::proto::triggers::v1::{
    CancelAllTriggersRequest, CancelAllTriggersResponse, CreateTriggerRequest,
    CreateTriggerResponse, GetTriggerResponse, ListTriggersRequest, ListTriggersResponse,
    PovDetails, PovTrigger, Trigger as ProtoTrigger, TriggerStatus, TriggerType,
    cancel_all_triggers_response, trigger, trigger_intent,
};
use polyester::public_id::IdKind;
use polyester::transport::WireFormat;
use polyester::{Client, Config, Error, Price, Quantity};
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const LIST: &str = "/triggers.v1.TriggersService/ListTriggers";
const GET: &str = "/triggers.v1.TriggersService/GetTrigger";
const CREATE: &str = "/triggers.v1.TriggersService/CreateTrigger";
const CANCEL_ALL: &str = "/triggers.v1.TriggersService/CancelAllTriggers";
const WIRES: [WireFormat; 2] = [WireFormat::Binary, WireFormat::Json];

/// A Connect answer in the client's wire format.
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

/// A Connect request body in the client's wire format.
fn request<M: buffa::Message + serde::de::DeserializeOwned + Default>(
    wire: WireFormat,
    body: &[u8],
) -> M {
    match wire {
        WireFormat::Binary => M::decode_from_slice(body).expect("binary request"),
        WireFormat::Json => serde_json::from_slice(body).expect("JSON request"),
    }
}

/// A SELL POV of 1 BTC that has sold 0.25 BTC into 0.75 BTC of eligible
/// volume, at most 10% of the volume for an hour, never below 65000.
fn pov_read() -> ProtoTrigger {
    ProtoTrigger {
        trigger_id: 21,
        symbol_id: 1,
        qty_scaled: 100_000,
        status: TriggerStatus::StatusRunning.into(),
        client_trigger_id: "pov-1".into(),
        configuration: Some(trigger::Configuration::Pov(Box::new(PovTrigger {
            side: Side::Sell.into(),
            limit_price_ticks: 65_000_000_000_000,
            participation_rate_bps: 1_000,
            duration_ms: 3_600_000,
            ..Default::default()
        }))),
        runtime_details: Some(trigger::RuntimeDetails::PovState(Box::new(PovDetails {
            executed_qty_scaled: 25_000,
            eligible_volume_scaled: U128 {
                hi: 0,
                lo: 75_000,
                ..Default::default()
            }
            .into(),
            slices_placed: 3,
            beyond_limit: false,
            expires_at: Timestamp {
                seconds: 1_796_003_600,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }))),
        ..Default::default()
    }
}

struct Server {
    client: Client,
    http: MockHttpServer,
    creates: Arc<Mutex<Vec<CreateTriggerRequest>>>,
    lists: Arc<Mutex<Vec<ListTriggersRequest>>>,
    cancel_alls: Arc<Mutex<Vec<CancelAllTriggersRequest>>>,
}

async fn server(wire: WireFormat, create: fn(WireFormat) -> HttpScript) -> Server {
    let creates = Arc::new(Mutex::new(Vec::new()));
    let lists = Arc::new(Mutex::new(Vec::new()));
    let cancel_alls = Arc::new(Mutex::new(Vec::new()));
    let (c, l, a) = (creates.clone(), lists.clone(), cancel_alls.clone());
    let http = MockHttpServer::spawn(move |req| match req.path.as_str() {
        CREATE => {
            c.lock().unwrap().push(request(wire, &req.body));
            create(wire)
        }
        GET => answer(
            wire,
            &GetTriggerResponse {
                trigger: pov_read().into(),
                ..Default::default()
            },
        ),
        LIST => {
            l.lock().unwrap().push(request(wire, &req.body));
            answer(
                wire,
                &ListTriggersResponse {
                    triggers: vec![pov_read()],
                    ..Default::default()
                },
            )
        }
        CANCEL_ALL => {
            a.lock().unwrap().push(request(wire, &req.body));
            answer(
                wire,
                &CancelAllTriggersResponse {
                    status: cancel_all_triggers_response::Status::SUBMITTED.into(),
                    matched_triggers: 1,
                    ..Default::default()
                },
            )
        }
        _ => HttpScript::NotFound,
    })
    .await;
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
            "pairs": [{
                "symbol": "BTC-USDT",
                "symbol_id": 1,
                "base_quantity_scale": 5,
                "quote_quantity_scale": 6
            }]
        }))
        .expect("catalog");
    Server {
        client,
        http,
        creates,
        lists,
        cancel_alls,
    }
}

fn created(wire: WireFormat) -> HttpScript {
    answer(
        wire,
        &CreateTriggerResponse {
            trigger_id: 21,
            client_trigger_id: "pov-1".into(),
            ..Default::default()
        },
    )
}

/// A BUY POV of 1 BTC at most 65000, trading 10% of the volume for an hour.
fn pov_create() -> CreateTriggerParams {
    let qty = Quantity::from_decimal_str("1", 5, Some("BTC-USDT".into()), Some(1)).unwrap();
    let mut params = CreateTriggerParams::new(
        "BTC-USDT",
        CreateTriggerType::Pov,
        CreateSide::Buy,
        CreateOrderType::Limit,
        qty,
    );
    params.client_trigger_id = "pov-1".into();
    params.limit_price = Some(Price::from_decimal_str("65000", None).unwrap());
    params.pov_participation_rate_bps = Some(1_000);
    params.pov_duration_ms = Some(3_600_000);
    params
}

#[tokio::test]
async fn a_pov_create_sends_its_intent() {
    for wire in WIRES {
        let s = server(wire, created).await;
        for tif in [None, Some(CreateTimeInForce::Ioc)] {
            let mut params = pov_create();
            params.time_in_force = tif;
            let result = s.client.triggers.create(params).await.expect("create");
            assert_eq!(result.trigger_id, pid(IdKind::Trigger, 21), "{wire:?}");
            let sent = s.creates.lock().unwrap().pop().expect("one create");
            let intent = sent.trigger.as_option().expect("intent");
            assert_eq!(intent.symbol_id, 1, "{wire:?}");
            assert_eq!(intent.qty_scaled, 100_000, "{wire:?}");
            assert_eq!(intent.client_trigger_id, "pov-1", "{wire:?}");
            let Some(trigger_intent::Strategy::Pov(pov)) = intent.strategy.as_ref() else {
                panic!(
                    "{wire:?}: expected a pov strategy, got {:?}",
                    intent.strategy
                );
            };
            assert_eq!(
                **pov,
                PovTrigger {
                    side: Side::Buy.into(),
                    limit_price_ticks: 65_000_000_000_000,
                    participation_rate_bps: 1_000,
                    duration_ms: 3_600_000,
                    ..Default::default()
                },
                "{wire:?} {tif:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_pov_read_reports_its_settings_and_progress() {
    for wire in WIRES {
        let s = server(wire, created).await;
        let got = s
            .client
            .triggers
            .get_by_id(&pid(IdKind::Trigger, 21), SubAccountScope::Default)
            .await
            .expect("get")
            .expect("trigger");
        let listed = s
            .client
            .triggers
            .list_with(ListTriggersOpts::default())
            .await
            .expect("list")
            .triggers;
        for (path, t) in [("get", got), ("list", listed[0].clone())] {
            assert_eq!(t.trigger_type, "pov", "{wire:?} {path}");
            assert_eq!(t.symbol, "BTC-USDT", "{wire:?} {path}");
            assert_eq!(
                (
                    t.side.as_str(),
                    t.order_type.as_str(),
                    t.time_in_force.as_str()
                ),
                ("sell", "limit", "ioc"),
                "{wire:?} {path}"
            );
            assert_eq!(
                t.limit_price.as_ref().map(Price::as_ticks),
                Some(65_000_000_000_000),
                "{wire:?} {path}"
            );
            assert!(t.max_slippage.is_none(), "{wire:?} {path}");
            let Some(TriggerDetails::Pov(pov)) = t.details.as_ref() else {
                panic!("{wire:?} {path}: expected pov details, got {:?}", t.details);
            };
            assert_eq!(pov.pov_participation_rate_bps, 1_000, "{wire:?} {path}");
            assert_eq!(pov.pov_duration_ms, 3_600_000, "{wire:?} {path}");
            assert_eq!(
                pov.executed_qty
                    .as_ref()
                    .map(|q| q.format(None).unwrap())
                    .as_deref(),
                Some("0.25"),
                "{wire:?} {path}"
            );
            assert_eq!(pov.eligible_volume_scaled, "75000", "{wire:?} {path}");
            assert_eq!(pov.slices_placed, 3, "{wire:?} {path}");
            assert_eq!(
                pov.expires_at.as_ref().map(|ts| ts.seconds),
                Some(1_796_003_600),
                "{wire:?} {path}"
            );
            assert_eq!(
                t.details.as_ref().unwrap().participation(),
                Some(0.25),
                "{wire:?} {path}"
            );
        }
    }
}

#[tokio::test]
async fn pov_filters_send_the_pov_type() {
    for wire in WIRES {
        let s = server(wire, created).await;
        s.client
            .triggers
            .list_with(ListTriggersOpts {
                trigger_type: Some(CreateTriggerType::Pov),
                ..Default::default()
            })
            .await
            .expect("list");
        assert_eq!(
            s.lists.lock().unwrap()[0].trigger_type,
            TriggerType::POV,
            "{wire:?}"
        );
        s.client
            .triggers
            .cancel_all(CancelAllTriggersOpts {
                trigger_types: vec![
                    CreateTriggerType::Pov,
                    CreateTriggerType::Twap,
                    CreateTriggerType::Pov,
                ],
                request_id: Some("stop-povs".into()),
                ..Default::default()
            })
            .await
            .expect("cancel all");
        let sent = s.cancel_alls.lock().unwrap()[0].clone();
        assert_eq!(
            sent.trigger_types,
            vec![
                buffa::EnumValue::from(TriggerType::POV),
                buffa::EnumValue::from(TriggerType::TWAP),
            ],
            "{wire:?}"
        );
    }
}

/// A create the contract refuses is refused before sending, with the code
/// the server answers for the same mistake; options a POV does not take are
/// validation errors.
#[tokio::test]
async fn a_refused_pov_create_sends_nothing() {
    type Edit = fn(&mut CreateTriggerParams);
    let coded: [(Edit, &str); 6] = [
        (
            |p| p.limit_price = None,
            "ERROR_CODE_POV_LIMIT_PRICE_REQUIRED",
        ),
        (
            |p| p.limit_price = Some(Price::from_ticks(0, None).unwrap()),
            "ERROR_CODE_POV_LIMIT_PRICE_REQUIRED",
        ),
        (
            |p| p.pov_participation_rate_bps = Some(5_001),
            "ERROR_CODE_POV_RATE_INVALID",
        ),
        (
            |p| p.pov_duration_ms = Some(59_999),
            "ERROR_CODE_POV_DURATION_INVALID",
        ),
        (
            |p| p.pov_duration_ms = None,
            "ERROR_CODE_POV_DURATION_INVALID",
        ),
        (
            |p| p.time_in_force = Some(CreateTimeInForce::Gtc),
            "ERROR_CODE_INVALID_TIME_IN_FORCE",
        ),
    ];
    let shaped: [Edit; 2] = [
        |p| p.order_type = CreateOrderType::Market,
        |p| p.max_slippage_bps = Some(10),
    ];
    for wire in WIRES {
        let s = server(wire, created).await;
        for (edit, want) in coded {
            let mut params = pov_create();
            edit(&mut params);
            let err = s.client.triggers.create(params).await.unwrap_err();
            assert!(
                matches!(&err, Error::Api { code, .. } if code == want),
                "{wire:?}: want {want}, got {err:?}"
            );
        }
        for edit in shaped {
            let mut params = pov_create();
            edit(&mut params);
            let err = s.client.triggers.create(params).await.unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{wire:?}: {err:?}");
        }
        assert_eq!(s.http.requests.load(Ordering::SeqCst), 0, "{wire:?}");
    }
}

fn refused_over_connect(_: WireFormat) -> HttpScript {
    let detail = ErrorDetail {
        code: ErrorCode::ERROR_CODE_POV_RATE_INVALID.into(),
        ..Default::default()
    };
    raw(
        400,
        "application/json",
        json!({
            "code": "invalid_argument",
            "message": "participation rate out of range",
            "details": [{
                "type": "orders.v1.ErrorDetail",
                "value": base64::engine::general_purpose::STANDARD_NO_PAD
                    .encode(detail.encode_to_vec()),
            }],
        }),
    )
}

fn refused_over_rest(_: WireFormat) -> HttpScript {
    raw(
        400,
        "application/problem+json",
        json!({
            "status": 400,
            "code": "POV_RATE_INVALID",
            "detail": "participation rate out of range",
        }),
    )
}

fn raw(status: u16, content_type: &str, body: serde_json::Value) -> HttpScript {
    let body = body.to_string();
    HttpScript::Raw {
        status,
        headers: vec![
            ("Content-Type".into(), content_type.into()),
            ("Content-Length".into(), body.len().to_string()),
        ],
        body: body.into_bytes(),
    }
}

/// The server's POV refusal names the same code whether ConnectRPC's typed
/// detail or a REST problem carries it, as a TWAP refusal does.
#[tokio::test]
async fn server_pov_refusals_read_alike_over_connect_and_rest() {
    for (path, create) in [
        (
            "connect",
            refused_over_connect as fn(WireFormat) -> HttpScript,
        ),
        ("rest", refused_over_rest),
    ] {
        for wire in WIRES {
            let s = server(wire, create).await;
            let err = s.client.triggers.create(pov_create()).await.unwrap_err();
            assert!(
                matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_POV_RATE_INVALID"),
                "{path} {wire:?}: {err:?}"
            );
            assert!(!err.is_retryable(), "{path} {wire:?}: {err:?}");
            assert!(!err.mutation_outcome_unknown(), "{path} {wire:?}: {err:?}");
            assert_eq!(s.creates.lock().unwrap().len(), 1, "{path} {wire:?}");
        }
    }
}
