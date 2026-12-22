//! OCO create and cancel, the batch trigger cancel, and the OCO fields and
//! filters of trigger reads, through the public `triggers` service against a
//! local server, in binary and JSON: what each call sends, what it returns,
//! that a retry sends the identical request, and that a refused call sends
//! nothing.

use super::hardening_support::{HttpScript, MockHttpServer, MockWsServer};
use buffa::Message as _;
use polyester::models::SubAccountScope;
use polyester::models::{
    CancelAllTriggersOpts, CreateOcoParams, CreateSide, CreateTriggerType, ListTriggersOpts,
    OcoLegParams, Trigger,
};
use polyester::proto::orders::v1::{
    ErrorDetail, FieldViolation, Side, TriggerPriceSource, risk_execution,
};
use polyester::proto::polyester::ratelimit::v1::RateLimitDetail;
use polyester::proto::triggers::v1::{
    BatchCancelTriggersRequest, BatchCancelTriggersResponse, BatchCancelTriggersResultItem,
    CancelAllTriggersRequest, CancelAllTriggersResponse, CancelOcoRequest, CancelOcoResponse,
    CreateOcoRequest, CreateOcoResponse, GetTriggerResponse, ListTriggersRequest,
    ListTriggersResponse, Trigger as ProtoTrigger, TriggerStatus, TriggerType,
    batch_cancel_triggers_result_item, cancel_all_triggers_response,
};
use polyester::transport::WireFormat;
use polyester::{Client, Config, Error, Price, Quantity};
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CREATE_OCO: &str = "/triggers.v1.TriggersService/CreateOco";
const CANCEL_OCO: &str = "/triggers.v1.TriggersService/CancelOco";
const BATCH_CANCEL: &str = "/triggers.v1.TriggersService/BatchCancelTriggers";
const CANCEL_ALL: &str = "/triggers.v1.TriggersService/CancelAllTriggers";
const LIST: &str = "/triggers.v1.TriggersService/ListTriggers";
const GET: &str = "/triggers.v1.TriggersService/GetTrigger";

/// An OCO leg as trigger reads send it: it carries the OCO's ID and client
/// OCO ID, and has no parent order.
fn oco_leg(trigger_id: u64) -> ProtoTrigger {
    ProtoTrigger {
        trigger_id,
        symbol_id: 1,
        status: TriggerStatus::StatusArmed.into(),
        order_list_id: Some(70),
        client_list_id: "oco-btc-1".into(),
        ..Default::default()
    }
}

/// A trigger of no OCO.
fn plain_trigger() -> ProtoTrigger {
    ProtoTrigger {
        trigger_id: 73,
        symbol_id: 1,
        status: TriggerStatus::StatusArmed.into(),
        ..Default::default()
    }
}

fn listed() -> Vec<ProtoTrigger> {
    vec![oco_leg(71), oco_leg(72), plain_trigger()]
}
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

fn rejected_item() -> BatchCancelTriggersResultItem {
    BatchCancelTriggersResultItem {
        status: batch_cancel_triggers_result_item::Status::Rejected.into(),
        trigger_id: 40,
        code: "RATE_LIMIT_EXCEEDED".into(),
        error: ErrorDetail {
            rate_limit: RateLimitDetail {
                retry_after_ms: Some(250),
                ..Default::default()
            }
            .into(),
            violations: vec![FieldViolation {
                field_path: "trigger_ids[1]".into(),
                rule_id: "rate_limit".into(),
                message: "Too many trigger cancels.".into(),
                ..Default::default()
            }],
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

struct Server {
    client: Client,
    http: MockHttpServer,
    /// Raw request bodies, so a retry can be compared byte for byte.
    creates: Arc<Mutex<Vec<Vec<u8>>>>,
    cancels: Arc<Mutex<Vec<CancelOcoRequest>>>,
    batches: Arc<Mutex<Vec<BatchCancelTriggersRequest>>>,
    lists: Arc<Mutex<Vec<ListTriggersRequest>>>,
    cancel_alls: Arc<Mutex<Vec<CancelAllTriggersRequest>>>,
}

impl Server {
    fn sent(&self) -> usize {
        self.http.requests.load(Ordering::SeqCst)
    }
}

async fn server(wire: WireFormat) -> Server {
    let creates = Arc::new(Mutex::new(Vec::new()));
    let cancels = Arc::new(Mutex::new(Vec::new()));
    let batches = Arc::new(Mutex::new(Vec::new()));
    let lists = Arc::new(Mutex::new(Vec::new()));
    let cancel_alls = Arc::new(Mutex::new(Vec::new()));
    let (c, x, b, l, a) = (
        creates.clone(),
        cancels.clone(),
        batches.clone(),
        lists.clone(),
        cancel_alls.clone(),
    );
    let http = MockHttpServer::spawn(move |req| match req.path.as_str() {
        LIST => {
            l.lock().unwrap().push(request(wire, &req.body));
            answer(
                wire,
                &ListTriggersResponse {
                    triggers: listed(),
                    ..Default::default()
                },
            )
        }
        GET => answer(
            wire,
            &GetTriggerResponse {
                trigger: oco_leg(71).into(),
                ..Default::default()
            },
        ),
        CREATE_OCO => {
            c.lock().unwrap().push(req.body.clone());
            let sent: CreateOcoRequest = request(wire, &req.body);
            answer(
                wire,
                &CreateOcoResponse {
                    order_list_id: 70,
                    client_list_id: sent.oco.as_option().unwrap().client_list_id.clone(),
                    take_profit_trigger_id: 71,
                    stop_loss_trigger_id: 72,
                    accepted_at_ts_ns: 1_700_000_000_000_000_000,
                    ..Default::default()
                },
            )
        }
        CANCEL_OCO => {
            let sent: CancelOcoRequest = request(wire, &req.body);
            let order_list_id = sent.order_list_id;
            x.lock().unwrap().push(sent);
            answer(
                wire,
                &CancelOcoResponse {
                    order_list_id,
                    status: TriggerStatus::StatusCanceled.into(),
                    ..Default::default()
                },
            )
        }
        BATCH_CANCEL => {
            b.lock().unwrap().push(request(wire, &req.body));
            answer(
                wire,
                &BatchCancelTriggersResponse {
                    results: vec![
                        BatchCancelTriggersResultItem {
                            status: batch_cancel_triggers_result_item::Status::Accepted.into(),
                            trigger_id: 42,
                            ..Default::default()
                        },
                        rejected_item(),
                    ],
                    accepted_count: 1,
                    rejected_count: 1,
                    ..Default::default()
                },
            )
        }
        CANCEL_ALL => {
            // A dry run comes in as JSON on either wire.
            let wire = req.wire_format();
            let sent: CancelAllTriggersRequest = request(wire, &req.body);
            let status = if sent.dry_run {
                cancel_all_triggers_response::Status::DRY_RUN
            } else {
                cancel_all_triggers_response::Status::SUBMITTED
            };
            a.lock().unwrap().push(sent);
            answer(
                wire,
                &CancelAllTriggersResponse {
                    status: status.into(),
                    matched_triggers: 4,
                    ts_ns: 1_700_000_000_000_000_001,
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
        cancels,
        batches,
        lists,
        cancel_alls,
    }
}

/// An OCO's public ID, as REST writes it.
fn oco(raw: u64) -> String {
    polyester::public_id::format_public_id(polyester::public_id::IdKind::OrderList, raw).unwrap()
}

/// A trigger's public ID, as REST writes it.
fn trg(raw: u64) -> String {
    polyester::public_id::format_public_id(polyester::public_id::IdKind::Trigger, raw).unwrap()
}

/// A sell OCO over 0.002 BTC: a limit take-profit at 65000 (limit 64990) and
/// a market stop-loss at 58000 watching the index price.
fn sell_oco() -> CreateOcoParams {
    let qty = Quantity::from_decimal_str("0.002", 5, Some("BTC-USDT".into()), Some(1)).unwrap();
    let mut stop_loss = OcoLegParams::market(Price::from_decimal_str("58000", None).unwrap());
    stop_loss.trigger_price_source = Some("index".into());
    let mut params = CreateOcoParams::new(
        "BTC-USDT",
        CreateSide::Sell,
        qty,
        OcoLegParams::limit(
            Price::from_decimal_str("65000", None).unwrap(),
            Price::from_decimal_str("64990", None).unwrap(),
        ),
        stop_loss,
    );
    params.client_list_id = "oco-btc-1".into();
    params
}

/// `create_oco` sends the OCO's market, side, quantity, client OCO ID and both
/// legs, and returns the OCO's ID and its legs' trigger IDs. A retry with the
/// same params and `client_list_id` sends the identical request, which the
/// server answers with the same OCO.
#[tokio::test]
async fn create_oco_sends_both_legs_and_a_retry_sends_the_same_request() {
    for wire in WIRES {
        let s = server(wire).await;
        let first = s
            .client
            .triggers
            .create_oco(sell_oco())
            .await
            .expect("create");
        assert_eq!(first.order_list_id, oco(70), "{wire:?}");
        assert_eq!(first.client_list_id, "oco-btc-1", "{wire:?}");
        assert_eq!(first.take_profit_trigger_id, trg(71), "{wire:?}");
        assert_eq!(first.stop_loss_trigger_id, trg(72), "{wire:?}");

        let creates = s.creates.lock().unwrap().clone();
        let sent: CreateOcoRequest = request(wire, &creates[0]);
        assert_eq!(sent.subaccount_id, None, "{wire:?}");
        let oco = sent.oco.as_option().expect("oco");
        assert_eq!(oco.symbol_id, 1, "{wire:?}");
        assert_eq!(oco.side, Side::Sell, "{wire:?}");
        assert_eq!(oco.qty_scaled, 200, "{wire:?}");
        assert_eq!(oco.client_list_id, "oco-btc-1", "{wire:?}");
        let tp = oco.take_profit.as_option().expect("take_profit");
        assert_eq!(tp.trigger_price_ticks, 65_000_000_000_000, "{wire:?}");
        match tp.child.as_option().and_then(|c| c.execution.as_ref()) {
            Some(risk_execution::Execution::LimitGtc(limit)) => {
                assert_eq!(limit.price_ticks, 64_990_000_000_000, "{wire:?}");
            }
            other => panic!("{wire:?} take_profit child: {other:?}"),
        }
        let sl = oco.stop_loss.as_option().expect("stop_loss");
        assert_eq!(sl.trigger_price_ticks, 58_000_000_000_000, "{wire:?}");
        assert_eq!(
            sl.trigger_price_source,
            TriggerPriceSource::IndexPrice,
            "{wire:?}"
        );
        assert!(
            matches!(
                sl.child.as_option().and_then(|c| c.execution.as_ref()),
                Some(risk_execution::Execution::MarketIoc(_))
            ),
            "{wire:?} stop_loss child: {:?}",
            sl.child
        );

        let retry = s
            .client
            .triggers
            .create_oco(sell_oco())
            .await
            .expect("retry");
        assert_eq!(retry, first, "{wire:?}");
        let creates = s.creates.lock().unwrap().clone();
        assert_eq!(creates.len(), 2, "{wire:?}");
        assert_eq!(
            creates[1], creates[0],
            "{wire:?}: a retry must send the same OCO"
        );
    }
}

/// A create the SDK can refuse is refused before anything is sent: a missing
/// client OCO ID or a price source label trigger reads do not use with
/// `Error::Validation`, and a limit leg without its limit price with
/// `Error::Api` carrying the server's code for it, `ERROR_CODE_BAD_PRICE`.
#[tokio::test]
async fn create_oco_refuses_invalid_params_before_sending() {
    for wire in WIRES {
        let s = server(wire).await;
        let mut unknown_source = sell_oco();
        unknown_source.stop_loss.trigger_price_source = Some("oracle".into());
        let mut no_id = sell_oco();
        no_id.client_list_id = String::new();
        let mut no_limit = sell_oco();
        no_limit.take_profit.limit_price = None;
        for (params, want, code) in [
            (
                unknown_source,
                "trigger_price_source",
                Some("ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED"),
            ),
            (
                no_id,
                "client_list_id",
                Some("ERROR_CODE_CLIENT_LIST_ID_INVALID"),
            ),
            (no_limit, "limit_price", Some("ERROR_CODE_BAD_PRICE")),
        ] {
            let err = s
                .client
                .triggers
                .create_oco(params)
                .await
                .expect_err("refused");
            match code {
                None => assert!(matches!(err, Error::Validation(_)), "{wire:?}: {err}"),
                Some(code) => assert!(
                    matches!(&err, Error::Api { code: got, .. } if got == code),
                    "{wire:?}: {err:?}"
                ),
            }
            assert!(err.to_string().contains(want), "{wire:?}: {err}");
        }
        assert_eq!(s.sent(), 0, "{wire:?}: a refused create must send nothing");
    }
}

/// `cancel_oco_by_id` sends the OCO's ID and returns it with both legs'
/// status; an ID that is not `ol_` and canonical base58 (bare, decimal, with
/// whitespace, or with a leading `1`) is refused before sending.
#[tokio::test]
async fn cancel_oco_sends_the_oco_id() {
    for wire in WIRES {
        let s = server(wire).await;
        for raw in [oco(70)] {
            let canceled = s
                .client
                .triggers
                .cancel_oco_by_id(&raw, SubAccountScope::Id(3))
                .await
                .expect("cancel");
            assert_eq!(canceled.order_list_id, oco(70), "{wire:?} {raw}");
            assert_eq!(canceled.status, "canceled", "{wire:?} {raw}");
            let sent = s.cancels.lock().unwrap().last().cloned().unwrap();
            assert_eq!(sent.order_list_id, 70, "{wire:?} {raw}");
            assert_eq!(sent.subaccount_id, Some(3), "{wire:?} {raw}");
        }
        let sent = s.sent();
        // A leading `1` is a base58 zero: another spelling of OCO 70.
        let padded = format!("ol_1{}", polyester::codecs::scalars::format_id(70));
        let bare = polyester::codecs::scalars::format_id(70);
        for bad in [
            "",
            "0",
            "70",
            " 2 ",
            "not an id",
            padded.as_str(),
            bare.as_str(),
        ] {
            let err = s
                .client
                .triggers
                .cancel_oco_by_id(bad, SubAccountScope::Default)
                .await
                .expect_err("invalid OCO ID");
            assert!(
                matches!(err, Error::Validation(_)),
                "{wire:?} {bad:?}: {err}"
            );
            assert!(err.to_string().contains("order_list_id"), "{err}");
        }
        assert_eq!(
            s.sent(),
            sent,
            "{wire:?}: a refused cancel must send nothing"
        );
    }
}

/// `batch_cancel` sends each trigger ID with the caller's `request_id`, and
/// returns one result per trigger in request order: an accepted one, and a
/// rejected one with its code, rate-limit guidance and field violations. A
/// retry with the same `request_id` sends the same request.
#[tokio::test]
async fn batch_cancel_returns_each_triggers_result() {
    for wire in WIRES {
        let s = server(wire).await;
        let ids = vec![trg(42), trg(40)];
        let result = s
            .client
            .triggers
            .batch_cancel(
                ids.clone(),
                SubAccountScope::Default,
                Some("cancel-run-1".into()),
            )
            .await
            .expect("batch cancel");
        assert_eq!((result.accepted_count, result.rejected_count), (1, 1));
        let [accepted, rejected] = result.results.as_slice() else {
            panic!("{wire:?}: {:?}", result.results);
        };
        assert_eq!(accepted.status, "accepted", "{wire:?}");
        assert_eq!(accepted.trigger_id, trg(42), "{wire:?}");
        assert_eq!(accepted.code, "", "{wire:?}");
        assert!(accepted.rate_limit.is_none() && accepted.violations.is_empty());
        assert_eq!(rejected.status, "rejected", "{wire:?}");
        assert_eq!(rejected.trigger_id, trg(40), "{wire:?}");
        assert_eq!(rejected.code, "ERROR_CODE_RATE_LIMIT_EXCEEDED", "{wire:?}");
        assert_eq!(
            rejected.rate_limit.as_ref().and_then(|r| r.retry_after_ms),
            Some(250),
            "{wire:?}"
        );
        assert_eq!(rejected.violations.len(), 1, "{wire:?}");
        assert_eq!(rejected.violations[0].field_path, "trigger_ids[1]");

        s.client
            .triggers
            .batch_cancel(ids, SubAccountScope::Default, Some("cancel-run-1".into()))
            .await
            .expect("retry");
        let batches = s.batches.lock().unwrap().clone();
        assert_eq!(batches.len(), 2, "{wire:?}");
        assert_eq!(batches[0].trigger_ids, vec![42, 40], "{wire:?}");
        assert_eq!(batches[0].request_id, "cancel-run-1", "{wire:?}");
        assert_eq!(batches[0].subaccount_id, None, "{wire:?}");
        assert_eq!(
            batches[1], batches[0],
            "{wire:?}: a retry must send the same batch"
        );
    }
}

/// A batch the SDK can refuse is refused with `Error::Validation` before
/// anything is sent: no trigger, more than 50, the same trigger twice.
#[tokio::test]
async fn batch_cancel_refuses_invalid_batches_before_sending() {
    for wire in WIRES {
        let s = server(wire).await;
        let fifty_one: Vec<String> = (1..=51).map(|n: u64| trg(n * 1000)).collect();
        let err = s
            .client
            .triggers
            .batch_cancel(fifty_one, SubAccountScope::Default, None)
            .await
            .expect_err("refused");
        assert!(
            matches!(&err, Error::Api { code, answer: None, .. }
                if code == "ERROR_CODE_BATCH_TOO_LARGE"),
            "{wire:?}: {err:?}"
        );
        assert!(err.to_string().contains("at most 50"), "{wire:?}: {err}");
        for (ids, want) in [
            (Vec::new(), "at least one trigger_id"),
            (vec![trg(40), trg(40)], "duplicate trigger_id"),
            // A leading `1` is a base58 zero: another spelling of trigger 40.
            (
                vec![format!(
                    "trg_1{}",
                    polyester::codecs::scalars::format_id(40)
                )],
                "canonical form",
            ),
            (vec!["40".into()], "with the trg_ prefix"),
        ] {
            let err = s
                .client
                .triggers
                .batch_cancel(ids, SubAccountScope::Default, None)
                .await
                .expect_err("refused");
            // An empty or repeated list breaks the contract's rule on
            // `trigger_ids`; an ID that does not decode is the SDK's own.
            let rule = want.starts_with("at least") || want.starts_with("duplicate");
            assert!(
                if rule {
                    matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_VALIDATION_ERROR")
                } else {
                    matches!(err, Error::Validation(_))
                },
                "{wire:?}: {err:?}"
            );
            assert!(err.to_string().contains(want), "{wire:?}: {err}");
        }
        assert_eq!(s.sent(), 0, "{wire:?}: a refused batch must send nothing");
    }
}

/// `cancel_all` sends the account's filters (markets by symbol ID, side,
/// trigger types, dry run) with its request ID, and returns the count and
/// time. A retry with the same request ID sends the identical request.
#[tokio::test]
async fn cancel_all_sends_its_filters_and_a_retry_sends_the_same_request() {
    for wire in WIRES {
        let s = server(wire).await;
        let opts = CancelAllTriggersOpts {
            symbol: Some("BTC-USDT".into()),
            side: Some(CreateSide::Sell),
            trigger_types: vec![CreateTriggerType::StopLoss, CreateTriggerType::TakeProfit],
            request_id: Some("ui-tpsl-cancel-all-7f3a".into()),
            ..Default::default()
        };
        let result = s
            .client
            .triggers
            .cancel_all(opts.clone())
            .await
            .expect("cancel all");
        assert_eq!(result.status, "submitted", "{wire:?}");
        assert_eq!(result.matched_triggers, 4, "{wire:?}");
        assert_eq!(result.ts_ns, 1_700_000_000_000_000_001, "{wire:?}");

        s.client.triggers.cancel_all(opts).await.expect("retry");
        let dry_run = s
            .client
            .triggers
            .cancel_all(CancelAllTriggersOpts {
                dry_run: true,
                ..Default::default()
            })
            .await
            .expect("dry run");
        assert_eq!(dry_run.status, "dry_run", "{wire:?}");

        let sent = s.cancel_alls.lock().unwrap().clone();
        assert_eq!(sent.len(), 3, "{wire:?}");
        assert_eq!(sent[0].symbol_ids, vec![1], "{wire:?}");
        assert_eq!(sent[0].side, Side::Sell, "{wire:?}");
        assert_eq!(
            sent[0].trigger_types,
            vec![
                buffa::EnumValue::from(TriggerType::STOP_LOSS),
                buffa::EnumValue::from(TriggerType::TAKE_PROFIT)
            ],
            "{wire:?}"
        );
        assert_eq!(sent[0].request_id, "ui-tpsl-cancel-all-7f3a", "{wire:?}");
        assert_eq!(sent[0].subaccount_id, None, "{wire:?}");
        assert!(!sent[0].dry_run, "{wire:?}");
        assert_eq!(
            sent[1], sent[0],
            "{wire:?}: a retry must send the same request"
        );
        assert!(sent[2].dry_run, "{wire:?}");
        assert!(sent[2].symbol_ids.is_empty() && sent[2].trigger_types.is_empty());
        assert!(
            sent[2].request_id.starts_with("cancel-all-triggers-"),
            "{wire:?}: {}",
            sent[2].request_id
        );
    }
}

/// Filters the SDK can refuse are refused before anything is sent.
#[tokio::test]
async fn cancel_all_refuses_invalid_filters_before_sending() {
    for wire in WIRES {
        let s = server(wire).await;
        for (opts, want) in [
            (
                CancelAllTriggersOpts {
                    symbol: Some("BTC-USDT".into()),
                    symbol_ids: vec![1],
                    ..Default::default()
                },
                "only one of symbol, symbols, or symbol_ids",
            ),
            (
                CancelAllTriggersOpts {
                    symbol: Some(" ".into()),
                    ..Default::default()
                },
                "symbol must not be blank",
            ),
            (
                CancelAllTriggersOpts {
                    symbols: vec!["".into()],
                    ..Default::default()
                },
                "symbols[0] must not be blank",
            ),
            (
                CancelAllTriggersOpts {
                    request_id: Some("not valid!".into()),
                    ..Default::default()
                },
                "request_id",
            ),
            (
                CancelAllTriggersOpts {
                    request_id: Some(" ".into()),
                    ..Default::default()
                },
                "request_id",
            ),
        ] {
            let err = s
                .client
                .triggers
                .cancel_all(opts)
                .await
                .expect_err("refused");
            // A request ID breaks the contract's rule on `request_id`.
            assert!(
                if want == "request_id" {
                    matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_VALIDATION_ERROR")
                } else {
                    matches!(err, Error::Validation(_))
                },
                "{wire:?}: {err:?}"
            );
            assert!(err.to_string().contains(want), "{wire:?}: {err}");
        }
        // More than 100 markets: the contract's code for it.
        let err = s
            .client
            .triggers
            .cancel_all(CancelAllTriggersOpts {
                symbol_ids: (1..=101).collect(),
                ..Default::default()
            })
            .await
            .expect_err("refused");
        assert!(
            matches!(&err, Error::Api { code, answer: None, .. }
                if code == "ERROR_CODE_CANCEL_SCOPE_TOO_LARGE"),
            "{wire:?}: {err:?}"
        );
        assert!(
            err.to_string().contains("at most 100 symbol_ids"),
            "{wire:?}: {err}"
        );
        assert_eq!(s.sent(), 0, "{wire:?}: a refused cancel must send nothing");
    }
}

/// Which way round the legs must be for the side, and whether a market has
/// an index price, are the server's to refuse: a BUY OCO with a sell OCO's
/// legs, and `index` legs, are sent as given. The contract does not support
/// `mark` on an OCO, so a `mark` leg is refused before anything is sent.
#[tokio::test]
async fn create_oco_sends_leg_order_and_sources_for_the_server_to_judge() {
    for wire in WIRES {
        let s = server(wire).await;
        let mut marked = sell_oco();
        marked.stop_loss.trigger_price_source = Some("mark".into());
        let err = s
            .client
            .triggers
            .create_oco(marked)
            .await
            .expect_err("mark is refused");
        assert!(
            matches!(&err, Error::Api { code, answer: None, .. }
                if code == "ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED"),
            "{wire:?}: {err:?}"
        );
        assert_eq!(s.sent(), 0, "{wire:?}: a refused OCO must send nothing");

        let mut params = sell_oco();
        params.side = CreateSide::Buy;
        params.take_profit.trigger_price_source = Some("index".into());
        params.stop_loss.trigger_price_source = Some("index".into());
        s.client
            .triggers
            .create_oco(params)
            .await
            .expect("sent to the server");
        let creates = s.creates.lock().unwrap().clone();
        let sent: CreateOcoRequest = request(wire, &creates[0]);
        let oco = sent.oco.as_option().unwrap();
        assert_eq!(oco.side, Side::Buy, "{wire:?}");
        let tp = oco.take_profit.as_option().unwrap();
        let sl = oco.stop_loss.as_option().unwrap();
        assert!(
            tp.trigger_price_ticks > sl.trigger_price_ticks,
            "{wire:?}: legs sent as given"
        );
        assert_eq!(tp.trigger_price_source, TriggerPriceSource::IndexPrice);
        assert_eq!(sl.trigger_price_source, TriggerPriceSource::IndexPrice);
    }
}

/// Trigger reads report the OCO a take-profit or stop-loss belongs to: both
/// legs carry its public `order_list_id` and its `client_list_id`, and have
/// no parent order; any other trigger reads `None` and empty.
#[tokio::test]
async fn trigger_reads_report_the_oco_of_each_leg() {
    for wire in WIRES {
        let s = server(wire).await;
        let got = s
            .client
            .triggers
            .get_by_id(&trg(71), SubAccountScope::Default)
            .await
            .expect("get")
            .expect("trigger");
        assert_eq!(got.order_list_id, Some(oco(70)), "{wire:?} get");
        assert_eq!(got.client_list_id, "oco-btc-1", "{wire:?} get");
        assert_eq!(got.parent_order_id, None, "{wire:?} get");

        let list = s
            .client
            .triggers
            .list_with(ListTriggersOpts::default())
            .await
            .expect("list");
        let read: Vec<_> = list
            .triggers
            .iter()
            .map(|t| (t.order_list_id.clone(), t.client_list_id.as_str()))
            .collect();
        assert_eq!(
            read,
            vec![
                (Some(oco(70)), "oco-btc-1"),
                (Some(oco(70)), "oco-btc-1"),
                (None, ""),
            ],
            "{wire:?} list"
        );
    }

    let ws = MockWsServer::spawn_centrifugo_publications_after_handshake(
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        vec![oco_leg(72).encode_to_vec(), plain_trigger().encode_to_vec()],
    )
    .await;
    let (client, _http) = super::streaming_client(&ws).await;
    let mut sub = client
        .triggers
        .subscribe(Some("acc_t"))
        .await
        .expect("subscribe");
    let streamed: Vec<Trigger> = super::recv_n(&mut sub, 2).await;
    assert_eq!(streamed[0].order_list_id, Some(oco(70)), "stream");
    assert_eq!(streamed[0].client_list_id, "oco-btc-1", "stream");
    assert_eq!(streamed[1].order_list_id, None, "stream");
    assert_eq!(streamed[1].client_list_id, "", "stream");
    sub.close();
}

/// `list_with` sends the `order_list_id` and `client_list_id` filters as the
/// contract's `ListTriggersRequest` fields; without them the request is as
/// before. An OCO ID that is not one is refused before sending.
#[tokio::test]
async fn list_sends_the_oco_filters() {
    for wire in WIRES {
        let s = server(wire).await;
        s.client
            .triggers
            .list_with(ListTriggersOpts::default())
            .await
            .unwrap();
        let unfiltered = s.lists.lock().unwrap()[0].clone();
        assert_eq!(unfiltered.order_list_id, None, "{wire:?}");
        assert_eq!(unfiltered.client_list_id, None, "{wire:?}");

        for raw in [oco(70)] {
            s.client
                .triggers
                .list_with(ListTriggersOpts {
                    order_list_id: Some(raw.clone()),
                    ..Default::default()
                })
                .await
                .unwrap();
            let sent = s.lists.lock().unwrap().last().cloned().unwrap();
            assert_eq!(sent.order_list_id, Some(70), "{wire:?} {raw}");
            assert_eq!(sent.client_list_id, None, "{wire:?} {raw}");
        }

        s.client
            .triggers
            .list_with(ListTriggersOpts {
                client_list_id: Some("oco-btc-1".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let sent = s.lists.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            sent.client_list_id.as_deref(),
            Some("oco-btc-1"),
            "{wire:?}"
        );
        assert_eq!(sent.order_list_id, None, "{wire:?}");

        let sent_before = s.sent();
        // A leading `1` is a base58 zero: another spelling of OCO 70.
        let padded = format!("ol_1{}", polyester::codecs::scalars::format_id(70));
        let bare = polyester::codecs::scalars::format_id(70);
        for bad in [
            "",
            "0",
            "70",
            " 2 ",
            "not an id",
            padded.as_str(),
            bare.as_str(),
        ] {
            let err = s
                .client
                .triggers
                .list_with(ListTriggersOpts {
                    order_list_id: Some(bad.into()),
                    ..Default::default()
                })
                .await
                .expect_err("invalid OCO ID");
            assert!(
                matches!(err, Error::Validation(_)),
                "{wire:?} {bad:?}: {err}"
            );
            assert!(err.to_string().contains("order_list_id"), "{err}");
        }
        assert_eq!(
            s.sent(),
            sent_before,
            "{wire:?}: a refused filter must send nothing"
        );
    }
}

/// A client OCO ID follows the client order ID rule
/// (`^[A-Za-z0-9._:/-]{1,36}$`): the create and the recovery listing send the
/// caller's key unchanged, so the listing finds the OCO the create made. Any
/// other key (empty, too long, with spaces or non-ASCII characters) is
/// refused by both before anything is sent.
#[tokio::test]
async fn create_and_list_send_the_same_client_oco_id_bytes() {
    let key = "tp-sl:btc/2026-11-15_1";
    for wire in WIRES {
        let s = server(wire).await;
        let mut params = sell_oco();
        params.client_list_id = key.into();
        let created = s.client.triggers.create_oco(params).await.expect("create");
        assert_eq!(created.client_list_id, key, "{wire:?}");
        assert_eq!(
            created.accepted_ts_ns, 1_700_000_000_000_000_000,
            "{wire:?}"
        );
        let creates = s.creates.lock().unwrap().clone();
        let sent: CreateOcoRequest = request(wire, &creates[0]);
        let created_key = sent.oco.as_option().expect("oco").client_list_id.clone();
        assert_eq!(created_key, key, "{wire:?}");

        s.client
            .triggers
            .list_with(ListTriggersOpts {
                client_list_id: Some(key.into()),
                ..Default::default()
            })
            .await
            .expect("list");
        let listed = s.lists.lock().unwrap().last().cloned().unwrap();
        assert_eq!(
            listed.client_list_id.as_deref(),
            Some(created_key.as_str()),
            "{wire:?}"
        );

        let sent_before = s.sent();
        for bad in [
            String::new(),
            "x".repeat(37),
            "\u{30b9}".repeat(12),
            " oco-1 ".to_owned(),
            "oco 1".to_owned(),
        ] {
            let mut params = sell_oco();
            params.client_list_id = bad.clone();
            let err = s.client.triggers.create_oco(params).await.unwrap_err();
            assert!(
                matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_CLIENT_LIST_ID_INVALID"),
                "{wire:?} {bad:?}: {err}"
            );
            let err = s
                .client
                .triggers
                .list_with(ListTriggersOpts {
                    client_list_id: Some(bad.clone()),
                    ..Default::default()
                })
                .await
                .expect_err("invalid client OCO ID");
            assert!(
                matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_CLIENT_LIST_ID_INVALID"),
                "{wire:?} {bad:?}: {err}"
            );
            assert!(err.to_string().contains("client_list_id"), "{err}");
        }
        assert_eq!(
            s.sent(),
            sent_before,
            "{wire:?}: a refused filter must send nothing"
        );
    }
}

/// The client trigger ID filter (`ListTriggersRequest.client_trigger_id`)
/// finds the triggers a create made with that ID: it is sent exactly as
/// given, as the create sends it. It follows the create's rule, 1 to 36 bytes
/// of UTF-8 without NUL; any other ID is refused with the code the
/// server answers, before anything is sent. Unset, nothing is sent.
#[tokio::test]
async fn list_sends_the_client_trigger_id_filter_as_given() {
    for wire in WIRES {
        let s = server(wire).await;
        s.client
            .triggers
            .list_with(ListTriggersOpts::default())
            .await
            .unwrap();
        let unfiltered = s.lists.lock().unwrap().last().cloned().unwrap();
        assert_eq!(unfiltered.client_trigger_id, None, "{wire:?}");

        for key in [
            "tp-btc-1".to_owned(),
            " padded ".to_owned(),
            "x".repeat(36),
            "\u{6b62}".repeat(12),
            "tab\there\u{1}\u{7f}".to_owned(),
            "\u{fffd}".to_owned(),
        ] {
            s.client
                .triggers
                .list_with(ListTriggersOpts {
                    client_trigger_id: Some(key.clone()),
                    ..Default::default()
                })
                .await
                .expect("list");
            let sent = s.lists.lock().unwrap().last().cloned().unwrap();
            assert_eq!(
                sent.client_trigger_id.as_deref(),
                Some(key.as_str()),
                "{wire:?}"
            );
            assert_eq!(sent.client_list_id, None, "{wire:?}");
        }

        let sent_before = s.sent();
        for bad in [
            String::new(),
            "x".repeat(37),
            "\u{6b62}".repeat(13),
            "\0".to_owned(),
            "tp\0btc".to_owned(),
        ] {
            let err = s
                .client
                .triggers
                .list_with(ListTriggersOpts {
                    client_trigger_id: Some(bad.clone()),
                    ..Default::default()
                })
                .await
                .expect_err("invalid client trigger ID");
            assert!(
                matches!(&err, Error::Api { code, .. } if code == "ERROR_CODE_CLIENT_TRIGGER_ID_INVALID"),
                "{wire:?} {bad:?}: {err}"
            );
            assert!(err.to_string().contains("client_trigger_id"), "{err}");
        }
        assert_eq!(
            s.sent(),
            sent_before,
            "{wire:?}: a refused filter must send nothing"
        );
    }
}
