//! Dry runs of an order modify or cancel, an order list cancel, a trigger
//! modify, pause, resume or cancel, and an OCO cancel: each `preview_*`
//! helper sends its call's request with `dry_run` set and returns the
//! answer's `DryRunResult`, decoded in full; the call itself sends
//! `dry_run` unset. A raw request sent with `dry_run` reads as `dry_run`,
//! with its result, on the binary and the JSON wire, its status unset. A
//! dry run answered without its result is refused.

use std::sync::{Arc, Mutex};

use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer};
use buffa::Message;
use buffa_types::google::protobuf::Timestamp;
use polyester::models::{
    CancelOrderParams, DryRunHold, DryRunOrderEffect, DryRunResult, DryRunTriggerEffect,
    DryRunUnplacedLeg, MarketCheck, ModifyOrderParams, ModifyTriggerParams, OrderKey,
    ResumeTriggerParams, SubAccountScope,
};
use polyester::proto::orders::v1::{
    CancelOrderListRequest, CancelOrderListResponse, CancelOrderRequest, CancelOrderResponse,
    DryRunHold as ProtoHold, DryRunOrderEffect as ProtoOrderEffect,
    DryRunResult as ProtoDryRunResult, DryRunTriggerEffect as ProtoTriggerEffect,
    DryRunUnplacedLeg as ProtoUnplacedLeg, ErrorCode, ErrorDetail, MarketCheck as ProtoMarketCheck,
    ModifyActionTaken, ModifyOrderRequest, ModifyOrderResponse, SelfTradePreventionMode,
    cancel_order_request, dry_run_order_effect, dry_run_trigger_effect, market_check,
};
use polyester::proto::triggers::v1::{
    CancelOcoRequest, CancelOcoResponse, CancelTriggerRequest, CancelTriggerResponse,
    ModifyTriggerRequest, ModifyTriggerResponse, PauseTriggerRequest, PauseTriggerResponse,
    ResumeTriggerRequest, ResumeTriggerResponse,
};
use polyester::public_id::IdKind;
use polyester::transport::WireFormat;
use polyester::{Client, Config, Error, Price};
use serde_json::json;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const EVALUATED_MS: i64 = 1_763_164_740_987;

fn timestamp(seconds: i64) -> Timestamp {
    Timestamp {
        seconds,
        nanos: 987_000_000,
        ..Default::default()
    }
}

/// A dry run's answer with every field set: an admissible amend that keeps
/// a hold, cancels an order, installs a take-profit leg, ends an order list,
/// would never place a stop-loss and found a price band at risk.
fn proto_result() -> ProtoDryRunResult {
    ProtoDryRunResult {
        admissible: true,
        evaluated_at: timestamp(1_763_164_740).into(),
        holds: vec![ProtoHold {
            asset_id: 2,
            reserve: "10.5".into(),
            fee_reserve: "0.01".into(),
            release: "3".into(),
            fee_release: "0.002".into(),
            ..Default::default()
        }],
        orders: vec![ProtoOrderEffect {
            order_id: 42,
            effect: dry_run_order_effect::Effect::CANCELED.into(),
            ..Default::default()
        }],
        triggers: vec![
            ProtoTriggerEffect {
                trigger_id: 0,
                effect: dry_run_trigger_effect::Effect::INSTALLED.into(),
                leg: dry_run_trigger_effect::Leg::TAKE_PROFIT.into(),
                if_unfilled: true,
                pause_kept: false,
                replaces_trigger_id: 7,
                ..Default::default()
            },
            ProtoTriggerEffect {
                trigger_id: 9,
                effect: dry_run_trigger_effect::Effect::RESUMED.into(),
                trigger_price_ticks: Some(67_000_000_000_000),
                self_trade_prevention_mode: SelfTradePreventionMode::EXPIRE_MAKER.into(),
                ..Default::default()
            },
            // A trailing stop has no trigger price of its own.
            ProtoTriggerEffect {
                trigger_id: 10,
                effect: dry_run_trigger_effect::Effect::RESUMED.into(),
                self_trade_prevention_mode: SelfTradePreventionMode::EXPIRE_TAKER.into(),
                ..Default::default()
            },
            ProtoTriggerEffect {
                trigger_id: 11,
                effect: dry_run_trigger_effect::Effect::ENDS_BELOW_MINIMUM.into(),
                leg: dry_run_trigger_effect::Leg::STOP_LOSS.into(),
                ..Default::default()
            },
        ],
        ended_order_list_ids: vec![70],
        unplaced_legs: vec![ProtoUnplacedLeg {
            leg: dry_run_trigger_effect::Leg::STOP_LOSS.into(),
            code: ErrorCode::ERROR_CODE_MIN_QTY.into(),
            ..Default::default()
        }],
        market_checks: vec![ProtoMarketCheck {
            kind: market_check::Kind::PRICE_BAND.into(),
            result: market_check::Result::AT_RISK.into(),
            price_ticks: Some(100_000_000_000),
            observed_at: timestamp(1_763_164_739).into(),
            ..Default::default()
        }],
        replays_earlier_request: true,
        modify_action: ModifyActionTaken::Amended.into(),
        ..Default::default()
    }
}

fn trigger_effect(trigger_id: &str, effect: &str, leg: &str) -> DryRunTriggerEffect {
    DryRunTriggerEffect {
        trigger_id: trigger_id.into(),
        effect: effect.into(),
        leg: leg.into(),
        if_unfilled: false,
        pause_kept: false,
        replaces_trigger_id: String::new(),
        trigger_price: None,
        self_trade_prevention_mode: String::new(),
    }
}

fn expected() -> DryRunResult {
    DryRunResult {
        admissible: true,
        rejection: None,
        evaluated_at_ms: EVALUATED_MS,
        holds: vec![DryRunHold {
            asset_id: 2,
            reserve: "10.5".into(),
            fee_reserve: "0.01".into(),
            release: "3".into(),
            fee_release: "0.002".into(),
        }],
        orders: vec![DryRunOrderEffect {
            order_id: pid(IdKind::Order, 42),
            effect: "canceled".into(),
        }],
        triggers: vec![
            DryRunTriggerEffect {
                if_unfilled: true,
                replaces_trigger_id: pid(IdKind::Trigger, 7),
                ..trigger_effect("", "installed", "take_profit")
            },
            DryRunTriggerEffect {
                trigger_price: Some(Price::from_ticks(67_000_000_000_000, None).unwrap()),
                self_trade_prevention_mode: "expire_maker".into(),
                ..trigger_effect(&pid(IdKind::Trigger, 9), "resumed", "")
            },
            DryRunTriggerEffect {
                self_trade_prevention_mode: "expire_taker".into(),
                ..trigger_effect(&pid(IdKind::Trigger, 10), "resumed", "")
            },
            trigger_effect(&pid(IdKind::Trigger, 11), "ends_below_minimum", "stop_loss"),
        ],
        ended_order_list_ids: vec![pid(IdKind::OrderList, 70)],
        unplaced_legs: vec![DryRunUnplacedLeg {
            leg: "stop_loss".into(),
            code: "ERROR_CODE_MIN_QTY".into(),
        }],
        market_checks: vec![MarketCheck {
            kind: "price_band".into(),
            result: "at_risk".into(),
            price: Some(Price::from_ticks(100_000_000_000, None).unwrap()),
            observed_at_ms: Some(EVALUATED_MS - 1000),
        }],
        replays_earlier_request: true,
        modify_action: "amended".into(),
    }
}

/// The answer on `wire`: binary proto, or ProtoJSON, which omits an unset
/// status.
fn answer<M: Message + serde::Serialize>(wire: WireFormat, msg: &M) -> HttpScript {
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

/// The request sent on `wire`.
fn request<M: Message + serde::de::DeserializeOwned>(wire: WireFormat, body: &[u8]) -> M {
    match wire {
        WireFormat::Binary => M::decode(&mut &body[..]).unwrap(),
        WireFormat::Json => serde_json::from_slice(body).unwrap(),
    }
}

/// Each request's path and its `dry_run`.
type Sent = Arc<Mutex<Vec<(String, bool)>>>;

/// A client whose server answers each of the eight calls with a dry run's
/// answer when the request set `dry_run` (or with `with_result` false, an
/// answer without its result) in the request's format, and records what it
/// was sent.
async fn client(with_result: bool) -> (Client, MockHttpServer, Sent) {
    client_on(with_result, WireFormat::Binary).await
}

/// [`client`], on `wire`.
async fn client_on(with_result: bool, wire: WireFormat) -> (Client, MockHttpServer, Sent) {
    let sent: Sent = Arc::default();
    let record = sent.clone();
    let http = MockHttpServer::spawn(move |req| {
        // The format the request came in, which its answer takes too.
        let wire = req.wire_format();
        let dry = |dry_run: bool| -> buffa::MessageField<ProtoDryRunResult> {
            if dry_run && with_result {
                proto_result().into()
            } else {
                Default::default()
            }
        };
        let body = req.body.as_slice();
        let dry_run = match req.path.as_str() {
            "/orders.v1.OrdersService/ModifyOrder" => {
                request::<ModifyOrderRequest>(wire, body).dry_run
            }
            "/orders.v1.OrdersService/CancelOrder" => {
                request::<CancelOrderRequest>(wire, body).dry_run
            }
            "/orders.v1.OrdersService/CancelOrderList" => {
                request::<CancelOrderListRequest>(wire, body).dry_run
            }
            "/triggers.v1.TriggersService/ModifyTrigger" => {
                request::<ModifyTriggerRequest>(wire, body).dry_run
            }
            "/triggers.v1.TriggersService/PauseTrigger" => {
                request::<PauseTriggerRequest>(wire, body).dry_run
            }
            "/triggers.v1.TriggersService/ResumeTrigger" => {
                request::<ResumeTriggerRequest>(wire, body).dry_run
            }
            "/triggers.v1.TriggersService/CancelTrigger" => {
                request::<CancelTriggerRequest>(wire, body).dry_run
            }
            "/triggers.v1.TriggersService/CancelOco" => {
                request::<CancelOcoRequest>(wire, body).dry_run
            }
            _ => return HttpScript::NotFound,
        };
        record.lock().unwrap().push((req.path.clone(), dry_run));
        match req.path.as_str() {
            // The other outcome fields are empty in a dry run.
            "/orders.v1.OrdersService/ModifyOrder" => answer(
                wire,
                &ModifyOrderResponse {
                    dry_run_result: dry(dry_run),
                    ..Default::default()
                },
            ),
            "/orders.v1.OrdersService/CancelOrder" => answer(
                wire,
                &CancelOrderResponse {
                    order_id: 42,
                    dry_run_result: dry(dry_run),
                    ..Default::default()
                },
            ),
            "/orders.v1.OrdersService/CancelOrderList" => answer(
                wire,
                &CancelOrderListResponse {
                    order_list_id: 70,
                    dry_run_result: dry(dry_run),
                    ..Default::default()
                },
            ),
            "/triggers.v1.TriggersService/ModifyTrigger" => answer(
                wire,
                &ModifyTriggerResponse {
                    trigger_id: 9,
                    dry_run_result: dry(dry_run),
                    ..Default::default()
                },
            ),
            "/triggers.v1.TriggersService/PauseTrigger" => answer(
                wire,
                &PauseTriggerResponse {
                    trigger_id: 9,
                    dry_run_result: dry(dry_run),
                    ..Default::default()
                },
            ),
            "/triggers.v1.TriggersService/ResumeTrigger" => answer(
                wire,
                &ResumeTriggerResponse {
                    trigger_id: 9,
                    dry_run_result: dry(dry_run),
                    ..Default::default()
                },
            ),
            "/triggers.v1.TriggersService/CancelTrigger" => answer(
                wire,
                &CancelTriggerResponse {
                    trigger_id: 9,
                    dry_run_result: dry(dry_run),
                    ..Default::default()
                },
            ),
            _ => answer(
                wire,
                &CancelOcoResponse {
                    order_list_id: 70,
                    dry_run_result: dry(dry_run),
                    ..Default::default()
                },
            ),
        }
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
            "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8}]
        }))
        .expect("catalog");
    (client, http, sent)
}

pub(super) fn modify_order() -> ModifyOrderParams {
    ModifyOrderParams {
        symbol: "BTC-USDT".into(),
        key: OrderKey::OrderId(pid(IdKind::Order, 42)),
        subaccount_id: SubAccountScope::Default,
        request_id: None,
        new_price: Some(Price::from_decimal_str("101", Some("BTC-USDT".into())).unwrap()),
        new_qty: None,
        new_attached_risk: None,
        clear_attached_risk: false,
        behavior: None,
        new_client_order_id: None,
    }
}

pub(super) fn cancel_order() -> CancelOrderParams {
    CancelOrderParams {
        key: OrderKey::OrderId(pid(IdKind::Order, 42)),
        symbol: None,
        symbol_id: None,
        subaccount_id: SubAccountScope::Default,
    }
}

pub(super) fn modify_trigger() -> ModifyTriggerParams {
    ModifyTriggerParams {
        trigger_id: pid(IdKind::Trigger, 9),
        subaccount_id: SubAccountScope::Default,
        symbol: Some("BTC-USDT".into()),
        symbol_id: None,
        trigger_price: Some(Price::from_decimal_str("99", Some("BTC-USDT".into())).unwrap()),
        activation_price: None,
        trailing_distance_ticks: None,
        trailing_distance_bps: None,
        max_slippage_ticks: None,
        max_slippage_bps: None,
    }
}

pub(super) fn resume_trigger() -> ResumeTriggerParams {
    ResumeTriggerParams {
        trigger_id: pid(IdKind::Trigger, 9),
        subaccount_id: SubAccountScope::Default,
        symbol: None,
        symbol_id: None,
    }
}

const PATHS: [&str; 8] = [
    "/orders.v1.OrdersService/ModifyOrder",
    "/orders.v1.OrdersService/CancelOrder",
    "/orders.v1.OrdersService/CancelOrderList",
    "/triggers.v1.TriggersService/ModifyTrigger",
    "/triggers.v1.TriggersService/PauseTrigger",
    "/triggers.v1.TriggersService/ResumeTrigger",
    "/triggers.v1.TriggersService/CancelTrigger",
    "/triggers.v1.TriggersService/CancelOco",
];

/// The eight previews, in [`PATHS`] order.
async fn previews(client: &Client) -> Vec<polyester::Result<DryRunResult>> {
    let (orders, triggers) = (&client.orders, &client.triggers);
    let list = pid(IdKind::OrderList, 70);
    let trigger = pid(IdKind::Trigger, 9);
    vec![
        orders.preview_modify(modify_order()).await,
        orders.preview_cancel(cancel_order()).await,
        orders
            .preview_cancel_order_list(&list, SubAccountScope::Default)
            .await,
        triggers.preview_modify(modify_trigger()).await,
        triggers
            .preview_pause_by_id(&trigger, SubAccountScope::Default)
            .await,
        triggers.preview_resume_with(resume_trigger()).await,
        triggers
            .preview_cancel_by_id(&trigger, SubAccountScope::Default)
            .await,
        triggers
            .preview_cancel_oco_by_id(&list, SubAccountScope::Default)
            .await,
    ]
}

#[tokio::test]
async fn each_preview_sends_a_dry_run_and_returns_its_result() {
    let (client, _http, sent) = client(true).await;
    let results = previews(&client).await;
    for (path, result) in PATHS.iter().zip(results) {
        assert_eq!(result.expect(path), expected(), "{path}");
    }
    let want: Vec<(String, bool)> = PATHS.iter().map(|p| (p.to_string(), true)).collect();
    assert_eq!(*sent.lock().unwrap(), want);
}

#[tokio::test]
async fn the_calls_themselves_send_no_dry_run() {
    let (client, _http, sent) = client(true).await;
    let list = pid(IdKind::OrderList, 70);
    let trigger = pid(IdKind::Trigger, 9);
    let (orders, triggers) = (&client.orders, &client.triggers);
    // Their answers here are not a submit's, so only what was sent counts.
    let _ = orders.modify(modify_order()).await;
    let _ = orders.cancel_with(cancel_order()).await;
    let _ = orders
        .cancel_order_list(&list, SubAccountScope::Default)
        .await;
    let _ = triggers.modify(modify_trigger()).await;
    let _ = triggers
        .pause_by_id(&trigger, SubAccountScope::Default)
        .await;
    let _ = triggers.resume_with(resume_trigger()).await;
    let _ = triggers
        .cancel_by_id(&trigger, SubAccountScope::Default)
        .await;
    let _ = triggers
        .cancel_oco_by_id(&list, SubAccountScope::Default)
        .await;
    let want: Vec<(String, bool)> = PATHS.iter().map(|p| (p.to_string(), false)).collect();
    assert_eq!(*sent.lock().unwrap(), want);
}

/// A raw request with `dry_run` set reads as a dry run: status `dry_run`
/// and its result, with nothing else.
#[tokio::test]
async fn a_raw_request_sent_as_a_dry_run_reads_as_one() {
    let (client, _http, _sent) = client(true).await;
    let cancelled = client
        .orders
        .cancel(CancelOrderRequest {
            key: Some(cancel_order_request::Key::OrderId(42)),
            dry_run: true,
            ..Default::default()
        })
        .await
        .expect("cancel");
    assert_eq!(cancelled.status, "dry_run");
    assert_eq!(cancelled.order_id, pid(IdKind::Order, 42));
    assert_eq!(cancelled.dry_run_result, Some(expected()));

    let paused = client
        .triggers
        .pause(PauseTriggerRequest {
            trigger_id: 9,
            dry_run: true,
            ..Default::default()
        })
        .await
        .expect("pause");
    assert_eq!(paused.status, "dry_run");
    assert_eq!(paused.dry_run_result, Some(expected()));

    let oco = client
        .triggers
        .cancel_oco(CancelOcoRequest {
            order_list_id: 70,
            dry_run: true,
            ..Default::default()
        })
        .await
        .expect("cancel oco");
    assert_eq!(oco.status, "dry_run");
    assert_eq!(oco.dry_run_result, Some(expected()));
}

/// A dry-run order cancel, trigger cancel and trigger pause, answered with
/// only the result and the status unset (omitted from ProtoJSON), read as
/// the dry run on either wire: status `dry_run`, the result decoded, and no
/// cancel, pause or acceptance reported.
#[tokio::test]
async fn a_dry_run_without_a_status_reads_as_one_on_either_wire() {
    // ProtoJSON leaves the unset status out: the answer names only the result.
    let omitted = serde_json::to_value(CancelTriggerResponse {
        trigger_id: 9,
        dry_run_result: proto_result().into(),
        ..Default::default()
    })
    .unwrap();
    assert!(omitted.get("status").is_none(), "{omitted}");
    assert!(omitted.get("dryRunResult").is_some(), "{omitted}");

    for wire in [WireFormat::Binary, WireFormat::Json] {
        let (client, _http, sent) = client_on(true, wire).await;
        let cancelled = client
            .orders
            .cancel(CancelOrderRequest {
                key: Some(cancel_order_request::Key::OrderId(42)),
                dry_run: true,
                ..Default::default()
            })
            .await
            .unwrap_or_else(|e| panic!("{wire:?} cancel order: {e:?}"));
        assert_eq!(cancelled.status, "dry_run", "{wire:?}");
        assert_eq!(cancelled.order_id, pid(IdKind::Order, 42), "{wire:?}");
        assert_eq!(cancelled.dry_run_result, Some(expected()), "{wire:?}");
        assert_eq!(cancelled.client_order_id, "", "{wire:?}");
        assert_eq!(cancelled.accepted_ts_ns, 0, "{wire:?}");
        assert_eq!(cancelled.resolved_base_qty, None, "{wire:?}");

        for (name, result) in [
            (
                "cancel trigger",
                client
                    .triggers
                    .cancel(CancelTriggerRequest {
                        trigger_id: 9,
                        dry_run: true,
                        ..Default::default()
                    })
                    .await,
            ),
            (
                "pause trigger",
                client
                    .triggers
                    .pause(PauseTriggerRequest {
                        trigger_id: 9,
                        dry_run: true,
                        ..Default::default()
                    })
                    .await,
            ),
        ] {
            let result = result.unwrap_or_else(|e| panic!("{wire:?} {name}: {e:?}"));
            assert_eq!(result.status, "dry_run", "{wire:?} {name}");
            assert_eq!(
                result.trigger_id,
                pid(IdKind::Trigger, 9),
                "{wire:?} {name}"
            );
            assert_eq!(result.dry_run_result, Some(expected()), "{wire:?} {name}");
            assert_eq!(result.client_trigger_id, "", "{wire:?} {name}");
            assert_eq!(
                (result.accepted_ts_ns, result.ts_ns),
                (0, 0),
                "{wire:?} {name}"
            );
        }
        let paths: Vec<(String, bool)> = sent.lock().unwrap().clone();
        assert_eq!(
            paths,
            [
                "/orders.v1.OrdersService/CancelOrder",
                "/triggers.v1.TriggersService/CancelTrigger",
                "/triggers.v1.TriggersService/PauseTrigger",
            ]
            .map(|p| (p.to_string(), true))
            .to_vec(),
            "{wire:?}"
        );
    }
}

/// A dry run answered without its result is refused, never read as an
/// empty one: as a broken contract, or, where the call requires a status
/// and the answer has none, as the invalid answer it is.
#[tokio::test]
async fn a_dry_run_answered_without_its_result_is_refused() {
    let (client, _http, _sent) = client(false).await;
    for (path, result) in PATHS.iter().zip(previews(&client).await) {
        assert!(
            matches!(
                result,
                Err(Error::ResponseContract { .. } | Error::Transport { .. })
            ),
            "{path}: {result:?}"
        );
    }
}

/// A refusal a submit would get is reported in the result, with its code,
/// not raised; enum values this SDK does not know keep their number.
#[test]
fn a_refused_dry_run_keeps_its_code_and_unknown_values() {
    use polyester::codecs::decode::dry_run_result_from_proto;

    let msg = ProtoDryRunResult {
        admissible: false,
        rejection: ErrorDetail {
            code: ErrorCode::ERROR_CODE_ORDER_ALREADY_TERMINAL.into(),
            ..Default::default()
        }
        .into(),
        evaluated_at: timestamp(1_763_164_740).into(),
        orders: vec![ProtoOrderEffect {
            order_id: 42,
            effect: buffa::EnumValue::Unknown(99),
            ..Default::default()
        }],
        triggers: vec![ProtoTriggerEffect {
            trigger_id: 9,
            effect: dry_run_trigger_effect::Effect::ENDS.into(),
            ..Default::default()
        }],
        market_checks: vec![ProtoMarketCheck {
            kind: buffa::EnumValue::Unknown(77),
            result: market_check::Result::NOT_CHECKED.into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let result = dry_run_result_from_proto("CancelOrder", &msg).unwrap();
    assert!(!result.admissible);
    assert_eq!(
        result.rejection.map(|r| r.code).as_deref(),
        Some("ERROR_CODE_ORDER_ALREADY_TERMINAL")
    );
    assert_eq!(result.orders[0].effect, "UNKNOWN(99)");
    // A standalone trigger names no leg.
    assert_eq!(
        (
            result.triggers[0].effect.as_str(),
            result.triggers[0].leg.as_str()
        ),
        ("ends", "")
    );
    assert_eq!(
        result.triggers[0].trigger_id,
        pid(IdKind::Trigger, 9),
        "an existing trigger keeps its ID"
    );
    assert_eq!(result.triggers[0].replaces_trigger_id, "");
    let check = &result.market_checks[0];
    assert_eq!(
        (check.kind.as_str(), check.result.as_str()),
        ("UNKNOWN(77)", "not_checked")
    );
    assert_eq!((check.price.clone(), check.observed_at_ms), (None, None));
    assert_eq!(result.modify_action, "");

    let without_time = ProtoDryRunResult {
        admissible: true,
        ..Default::default()
    };
    assert!(matches!(
        dry_run_result_from_proto("CancelOrder", &without_time),
        Err(Error::ResponseContract { .. })
    ));
}
