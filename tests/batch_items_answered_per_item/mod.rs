//! A batch item whose mistake the API answers on its own is sent, through
//! `orders.batch_create` and `orders.batch_replace` against a local socket.
//!
//! The API rejects such an item alone and admits the others, so the SDK
//! puts it on the wire as given, the mistake included, and returns the
//! API's rejection of it unchanged. A mistake of the whole request, or one
//! the wire cannot carry, is still refused before anything is sent.

use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use buffa::Enumeration as _;
use polyester::models::{
    AttachedRisk, BatchReplaceItem, CreateOrderParams, CreateOrderType, CreateSide,
    CreateTimeInForce, FeeAsset, MaxSlippage, OrderKey, OrderPeg, PegReference, RiskLeg,
    SubAccountScope, TrailingDistance, TrailingStop, TriggerPriceSourceKind,
};
use polyester::proto::orders::v1::{
    BatchCreateAccepted, BatchCreateOrdersRequest, BatchCreateOrdersResponse, BatchCreateRejected,
    BatchCreateResultItem, BatchReplaceAdmissionItem, BatchReplaceAdmissionStatus,
    BatchReplaceItemAdmissionStatus, BatchReplaceOrdersRequest, BatchReplaceOrdersResponse,
    ErrorCode, ErrorDetail, FeeAsset as ProtoFeeAsset, FieldViolation, ModifyActionTaken,
    OrderIntent, RiskPolicy, Side, TriggerPriceSource, batch_create_result_item, market_ioc,
    order_intent, risk_execution, risk_policy, trailing_stop_policy,
};
use polyester::public_id::IdKind;
use polyester::{Client, Config, Price, Quantity, QuantityDomain};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const PAIR: &str = "BTC-USDT";
const CREATE: &str = "/orders.v1.OrdersService/BatchCreateOrders";
const REPLACE: &str = "/orders.v1.OrdersService/BatchReplaceOrders";

/// Each request received: its path and body.
type Requests = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// A client whose server answers a batch create with `create` and a batch
/// replace with `replace`, and records every request it receives.
struct Api {
    client: Client,
    requests: Requests,
    _http: MockHttpServer,
}

impl Api {
    async fn start(create: BatchCreateOrdersResponse, replace: BatchReplaceOrdersResponse) -> Self {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let http = MockHttpServer::spawn(move |req| {
            seen.lock()
                .unwrap()
                .push((req.path.clone(), req.body.clone()));
            match req.path.as_str() {
                CREATE => connect_proto_ok(&create),
                REPLACE => connect_proto_ok(&replace),
                _ => HttpScript::NotFound,
            }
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
        client
            .catalogs
            .hydrate_spot_config_json(json!({
                "pairs": [{
                    "symbol": PAIR,
                    "symbol_id": 1,
                    "base_quantity_scale": 8,
                    "quote_quantity_scale": 6
                }]
            }))
            .expect("catalog");
        Self {
            client,
            requests,
            _http: http,
        }
    }

    /// The paths of every request received.
    fn paths(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// The one request sent, decoded; panics unless exactly one was.
    fn sent<M: buffa::Message + Default>(&self, path: &str) -> M {
        let requests = self.requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            1,
            "one request: {:?}",
            self.paths_of(&requests)
        );
        assert_eq!(requests[0].0, path);
        M::decode_from_slice(&requests[0].1).expect("a request body")
    }

    fn paths_of(&self, requests: &[(String, Vec<u8>)]) -> Vec<String> {
        requests.iter().map(|(path, _)| path.clone()).collect()
    }
}

fn px(decimal: &str) -> Price {
    Price::from_decimal_str(decimal, Some(PAIR.into())).unwrap()
}

fn qty() -> Quantity {
    Quantity::from_decimal_str("0.001", 8, Some(PAIR.into()), Some(1)).unwrap()
}

fn quote(scaled: i64) -> Quantity {
    Quantity::from_quote_scaled(scaled, 6, Some(PAIR.into()), Some(1)).unwrap()
}

fn limit(side: CreateSide, client_order_id: &str) -> CreateOrderParams {
    let mut p = CreateOrderParams::new(PAIR, side, CreateOrderType::Limit);
    p.quantity = Some(qty());
    p.price = Some(px("100"));
    p.time_in_force = Some(CreateTimeInForce::Gtc);
    p.client_order_id = Some(client_order_id.into());
    p
}

fn market(side: CreateSide, client_order_id: &str) -> CreateOrderParams {
    let mut p = CreateOrderParams::new(PAIR, side, CreateOrderType::Market);
    p.quantity = Some(qty());
    p.client_order_id = Some(client_order_id.into());
    p
}

fn trailing(distance: TrailingDistance) -> TrailingStop {
    TrailingStop::new(distance)
}

fn violation(path: &str, rule: &str, message: &str) -> FieldViolation {
    FieldViolation {
        field_path: path.into(),
        rule_id: rule.into(),
        message: message.into(),
        ..Default::default()
    }
}

/// A batch create item the API answers on its own: the item, what the
/// request must carry for it, and the API's rejection of it.
struct CreateCase {
    name: &'static str,
    item: CreateOrderParams,
    carries: fn(&OrderIntent) -> bool,
    code: ErrorCode,
    violation: Option<FieldViolation>,
}

const BAD: &str = "bad-item";

fn create_cases() -> Vec<CreateCase> {
    use CreateSide::{Buy, Sell};
    let mut cases = Vec::new();
    let mut add = |name: &'static str,
                   item: CreateOrderParams,
                   carries: fn(&OrderIntent) -> bool,
                   code: ErrorCode,
                   violation: Option<FieldViolation>| {
        cases.push(CreateCase {
            name,
            item,
            carries,
            code,
            violation,
        })
    };

    let mut p = CreateOrderParams::new("", Buy, CreateOrderType::Limit);
    p.symbol_id = Some(0);
    p.quantity =
        Some(Quantity::from_scaled(100_000, None, QuantityDomain::OrderBase, None, None).unwrap());
    p.price = Some(Price::from_decimal_str("100", None).unwrap());
    p.client_order_id = Some(BAD.into());
    add(
        "symbol_id 0, no symbol and a quantity without a scale",
        p,
        |i| {
            i.symbol_id == 0
                && i.sizing == Some(order_intent::Sizing::BaseQtyScaled(100_000))
                && i.client_order_id == BAD
        },
        ErrorCode::ERROR_CODE_VALIDATION_ERROR,
        Some(violation(
            "order.symbol_id",
            "required",
            "symbol ID is required",
        )),
    );
    add(
        "a client_order_id an earlier item has",
        limit(Buy, "ok"),
        |i| i.client_order_id == "ok",
        ErrorCode::ERROR_CODE_CONFLICT_DUPLICATE_CLIENT_ORDER_ID,
        None,
    );
    add(
        "client_order_id charset",
        limit(Buy, "bad id"),
        |i| i.client_order_id == "bad id",
        ErrorCode::ERROR_CODE_INVALID_CLIENT_ORDER_ID,
        Some(violation(
            "order.client_order_id",
            "format",
            "client order ID has an invalid format",
        )),
    );
    let long = "x".repeat(37);
    add(
        "client_order_id length",
        limit(Buy, &long),
        |i| i.client_order_id.len() == 37,
        ErrorCode::ERROR_CODE_INVALID_CLIENT_ORDER_ID,
        Some(violation(
            "order.client_order_id",
            "format",
            "client order ID has an invalid format",
        )),
    );
    add(
        "trg: client_order_id",
        limit(Buy, "trg:7"),
        |i| i.client_order_id == "trg:7",
        ErrorCode::ERROR_CODE_INVALID_CLIENT_ORDER_ID,
        None,
    );
    let mut p = limit(Buy, BAD);
    p.quantity = None;
    add(
        "no size",
        p,
        |i| i.sizing.is_none(),
        ErrorCode::ERROR_CODE_VALIDATION_ERROR,
        Some(violation(
            "order.sizing",
            "required",
            "order sizing is required",
        )),
    );
    let mut p = limit(Buy, BAD);
    p.quantity = Some(
        Quantity::from_scaled(
            0,
            Some(8),
            QuantityDomain::OrderBase,
            Some(PAIR.into()),
            Some(1),
        )
        .unwrap(),
    );
    add(
        "qty 0",
        p,
        |i| i.sizing == Some(order_intent::Sizing::BaseQtyScaled(0)),
        ErrorCode::ERROR_CODE_BAD_QTY,
        Some(violation(
            "order.base_qty_scaled",
            "positive",
            "base quantity must be positive",
        )),
    );
    let mut p = limit(Buy, BAD);
    p.quantity = None;
    p.max_quote_debit_scaled = Some(quote(0));
    p.order_type = CreateOrderType::Market;
    p.price = None;
    p.time_in_force = None;
    add(
        "max_quote_debit 0",
        p,
        |i| i.sizing == Some(order_intent::Sizing::MaxQuoteDebitScaled(0)),
        ErrorCode::ERROR_CODE_BAD_QTY,
        Some(violation(
            "order.max_quote_debit_scaled",
            "positive",
            "max quote debit must be positive",
        )),
    );
    let mut p = market(Sell, BAD);
    p.quantity = None;
    p.max_quote_debit_scaled = Some(quote(1_000_000));
    add(
        "max_quote_debit on a sell",
        p,
        |i| {
            i.side == Side::Sell
                && i.sizing == Some(order_intent::Sizing::MaxQuoteDebitScaled(1_000_000))
        },
        ErrorCode::ERROR_CODE_VALIDATION_ERROR,
        Some(violation(
            "order.max_quote_debit_scaled",
            "buy_only",
            "max quote debit sizing is only valid for BUY orders",
        )),
    );
    let mut p = market(Buy, BAD);
    p.quantity = None;
    p.quote_proceeds_scaled = Some(quote(1_000_000));
    add(
        "quote_proceeds on a buy",
        p,
        |i| {
            i.side == Side::Buy
                && i.sizing == Some(order_intent::Sizing::QuoteProceedsScaled(1_000_000))
        },
        ErrorCode::ERROR_CODE_VALIDATION_ERROR,
        Some(violation(
            "order.quote_proceeds_scaled",
            "sell_only",
            "quote proceeds sizing is only valid for SELL orders",
        )),
    );
    let mut p = limit(Buy, BAD);
    p.quantity = None;
    p.max_quote_debit_scaled = Some(quote(1_000_000));
    add(
        "max_quote_debit on a limit GTC",
        p,
        |i| {
            i.sizing == Some(order_intent::Sizing::MaxQuoteDebitScaled(1_000_000))
                && matches!(i.execution, Some(order_intent::Execution::LimitGtc(_)))
        },
        ErrorCode::ERROR_CODE_VALIDATION_ERROR,
        Some(violation(
            "order.max_quote_debit_scaled",
            "ioc_only",
            "max quote debit sizing is only valid for market IOC or limit IOC orders",
        )),
    );
    let mut p = limit(Sell, BAD);
    p.fee_asset = Some(FeeAsset::Base);
    add(
        "base fee on a sell",
        p,
        |i| i.fee_asset == ProtoFeeAsset::Base && i.side == Side::Sell,
        ErrorCode::ERROR_CODE_FEE_ASSET_NOT_ALLOWED,
        None,
    );
    let mut p = market(Buy, BAD);
    p.peg = Some(OrderPeg::new(PegReference::BestBid, -2));
    add(
        "peg on a market order",
        p,
        |i| {
            i.peg.as_option().is_some()
                && matches!(i.execution, Some(order_intent::Execution::MarketIoc(_)))
        },
        ErrorCode::ERROR_CODE_INVALID_PEG,
        Some(violation(
            "order.peg",
            "combination",
            "peg requires a book reference and base-quantity limit execution without attached risk",
        )),
    );
    let mut p = limit(Buy, BAD);
    p.peg = Some(OrderPeg::new(PegReference::BestBid, -2));
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(RiskLeg::market(px("110"))),
        ..Default::default()
    });
    add(
        "peg with attached_risk",
        p,
        |i| i.peg.as_option().is_some() && i.attached_risk.as_option().is_some(),
        ErrorCode::ERROR_CODE_INVALID_PEG,
        None,
    );
    let mut p = market(Buy, BAD);
    p.market_max_slippage = Some(MaxSlippage::Ticks(0));
    add(
        "market slippage of 0 ticks",
        p,
        |i| {
            matches!(&i.execution, Some(order_intent::Execution::MarketIoc(m))
                if m.max_slippage == Some(market_ioc::MaxSlippage::MaxSlippageTicks(0)))
        },
        ErrorCode::ERROR_CODE_MAX_SLIPPAGE_INVALID,
        Some(violation(
            "order.market_ioc.max_slippage_ticks",
            "positive",
            "max slippage ticks must be positive",
        )),
    );
    let mut p = market(Sell, BAD);
    p.market_max_slippage = Some(MaxSlippage::Bps(10_000));
    add(
        "selling market slippage of 10000 bps",
        p,
        |i| {
            matches!(&i.execution, Some(order_intent::Execution::MarketIoc(m))
                if m.max_slippage == Some(market_ioc::MaxSlippage::MaxSlippageBps(10_000)))
        },
        ErrorCode::ERROR_CODE_MAX_SLIPPAGE_INVALID,
        None,
    );
    let mut p = limit(Buy, BAD);
    p.price = None;
    add(
        "limit without price",
        p,
        |i| matches!(&i.execution, Some(order_intent::Execution::LimitGtc(l)) if l.price_ticks == 0),
        ErrorCode::ERROR_CODE_BAD_PRICE,
        Some(violation(
            "order.limit_gtc.price_ticks",
            "positive",
            "limit price must be positive",
        )),
    );
    let mut p = limit(Buy, BAD);
    p.price = Some(Price::from_ticks(0, Some(PAIR.into())).unwrap());
    p.time_in_force = Some(CreateTimeInForce::Ioc);
    add(
        "limit price 0",
        p,
        |i| matches!(&i.execution, Some(order_intent::Execution::LimitIoc(l)) if l.price_ticks == 0),
        ErrorCode::ERROR_CODE_BAD_PRICE,
        Some(violation(
            "order.limit_ioc.price_ticks",
            "positive",
            "limit price must be positive",
        )),
    );
    let mut p = limit(Buy, BAD);
    p.time_in_force = Some(CreateTimeInForce::Gtd);
    add(
        "GTD without expire_at",
        p,
        |i| {
            matches!(&i.execution, Some(order_intent::Execution::LimitGtd(l))
                if l.expire_at.as_option().is_none() && l.price_ticks == 100_000_000_000)
        },
        ErrorCode::ERROR_CODE_INVALID_TIME_IN_FORCE,
        Some(violation(
            "order.limit_gtd.expire_at",
            "timestamp",
            "expiry must be a representable protobuf timestamp",
        )),
    );
    let mut p = limit(Buy, BAD);
    p.time_in_force = Some(CreateTimeInForce::Gtd);
    p.expire_at = Some(SystemTime::now() + Duration::from_secs(40 * 24 * 60 * 60));
    add(
        "GTD expire_at 40 days out",
        p,
        |i| {
            let in_39_days = SystemTime::now() + Duration::from_secs(39 * 24 * 60 * 60);
            let in_39_days = in_39_days.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
            matches!(&i.execution, Some(order_intent::Execution::LimitGtd(l))
                if l.expire_at.as_option().is_some_and(|at| at.seconds > in_39_days))
        },
        ErrorCode::ERROR_CODE_INVALID_TIME_IN_FORCE,
        Some(violation(
            "order.limit_gtd.expire_at",
            "range",
            "expiry must be between 1 second and 30 days after admission time",
        )),
    );
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(RiskLeg::market(px("110"))),
        oco: true,
        ..Default::default()
    });
    add(
        "OCO without a stop leg",
        p,
        |i| {
            risk(i).is_some_and(|r| {
                r.oco && r.take_profit.as_option().is_some() && r.stop_leg.is_none()
            })
        },
        ErrorCode::ERROR_CODE_VALIDATION_ERROR,
        Some(violation(
            "order.attached_risk.oco",
            "oco_legs",
            "OCO requires take profit and exactly one stop leg",
        )),
    );
    let mut leg = RiskLeg::market(px("110"));
    leg.trigger_price = None;
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(leg),
        ..Default::default()
    });
    add(
        "take_profit without trigger_price",
        p,
        |i| {
            risk(i).is_some_and(|r| {
                r.take_profit
                    .as_option()
                    .is_some_and(|tp| tp.trigger_price_ticks == 0)
            })
        },
        ErrorCode::ERROR_CODE_TRIGGER_PRICE_INVALID,
        None,
    );
    let mut leg = RiskLeg::market(px("110"));
    leg.order_type = Some(CreateOrderType::Limit);
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(leg),
        ..Default::default()
    });
    add(
        "limit child without limit_price",
        p,
        |i| {
            risk(i).is_some_and(|r| {
                r.take_profit.as_option().is_some_and(|tp| {
                    matches!(&tp.child.as_option().and_then(|c| c.execution.as_ref()),
                        Some(risk_execution::Execution::LimitGtc(l)) if l.price_ticks == 0)
                })
            })
        },
        ErrorCode::ERROR_CODE_BAD_PRICE,
        None,
    );
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk {
        stop_loss: Some(
            RiskLeg::market(px("90")).with_trigger_price_source(TriggerPriceSourceKind::MarkPrice),
        ),
        ..Default::default()
    });
    add(
        "stop_loss on the mark price",
        p,
        |i| {
            matches!(risk(i).and_then(|r| r.stop_leg.as_ref()),
                Some(risk_policy::StopLeg::StopLoss(sl))
                    if sl.trigger_price_source == TriggerPriceSource::MarkPrice)
        },
        ErrorCode::ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED,
        None,
    );
    let mut stop = trailing(TrailingDistance::Bps(100));
    stop.distance = None;
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        ..Default::default()
    });
    add(
        "trailing_stop without a distance",
        p,
        |i| {
            matches!(risk(i).and_then(|r| r.stop_leg.as_ref()),
                Some(risk_policy::StopLeg::TrailingStop(ts)) if ts.trailing_distance.is_none())
        },
        ErrorCode::ERROR_CODE_TRAILING_DISTANCE_INVALID,
        None,
    );
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(trailing(TrailingDistance::Ticks(0))),
        ..Default::default()
    });
    add(
        "trailing distance of 0 ticks",
        p,
        |i| {
            matches!(risk(i).and_then(|r| r.stop_leg.as_ref()),
                Some(risk_policy::StopLeg::TrailingStop(ts))
                    if ts.trailing_distance
                        == Some(trailing_stop_policy::TrailingDistance::TrailingDistanceTicks(0)))
        },
        ErrorCode::ERROR_CODE_TRAILING_DISTANCE_INVALID,
        None,
    );
    let mut stop = trailing(TrailingDistance::Bps(100));
    stop.max_slippage = Some(MaxSlippage::Bps(10_000));
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        ..Default::default()
    });
    add(
        "trailing slippage of 10000 bps",
        p,
        |i| {
            matches!(risk(i).and_then(|r| r.stop_leg.as_ref()),
                Some(risk_policy::StopLeg::TrailingStop(ts))
                    if ts.max_slippage
                        == Some(trailing_stop_policy::MaxSlippage::MaxSlippageBps(10_000)))
        },
        ErrorCode::ERROR_CODE_MAX_SLIPPAGE_INVALID,
        None,
    );
    let mut p = limit(Sell, BAD);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(trailing(TrailingDistance::Bps(100))),
        ..Default::default()
    });
    add(
        "a sell's trailing_stop without a limit",
        p,
        |i| {
            matches!(risk(i).and_then(|r| r.stop_leg.as_ref()),
                Some(risk_policy::StopLeg::TrailingStop(ts)) if ts.limit_price_ticks == 0)
        },
        ErrorCode::ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT,
        Some(violation(
            "order.attached_risk.trailing_stop.limit_price_ticks",
            "buy_required",
            "limit_price_ticks is required when the parent order sells",
        )),
    );
    let mut stop = trailing(TrailingDistance::Bps(100));
    stop.limit_price = Some(px("110"));
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        ..Default::default()
    });
    add(
        "a buy's trailing_stop with a limit",
        p,
        |i| {
            matches!(risk(i).and_then(|r| r.stop_leg.as_ref()),
                Some(risk_policy::StopLeg::TrailingStop(ts))
                    if ts.limit_price_ticks == 110_000_000_000)
        },
        ErrorCode::ERROR_CODE_TRAILING_CHILD_NOT_MARKET,
        None,
    );
    let mut stop = trailing(TrailingDistance::Bps(100));
    stop.activation_price = Some(px("110"));
    stop.limit_price = Some(px("100"));
    let mut p = limit(Sell, BAD);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        ..Default::default()
    });
    add(
        "a trailing limit below its activation",
        p,
        |i| {
            matches!(risk(i).and_then(|r| r.stop_leg.as_ref()),
                Some(risk_policy::StopLeg::TrailingStop(ts))
                    if ts.limit_price_ticks == 100_000_000_000
                        && ts.activation_price_ticks == 110_000_000_000)
        },
        ErrorCode::ERROR_CODE_BAD_PRICE,
        None,
    );
    cases
}

fn risk(intent: &OrderIntent) -> Option<&RiskPolicy> {
    intent.attached_risk.as_option()
}

fn create_answer(case: &CreateCase) -> BatchCreateOrdersResponse {
    BatchCreateOrdersResponse {
        results: vec![
            BatchCreateResultItem {
                client_order_id: "ok".into(),
                outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
                    BatchCreateAccepted {
                        order_id: 7,
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            },
            BatchCreateResultItem {
                client_order_id: case.item.client_order_id.clone().unwrap_or_default(),
                outcome: Some(batch_create_result_item::Outcome::Rejected(Box::new(
                    BatchCreateRejected {
                        error: ErrorDetail {
                            code: case.code.into(),
                            violations: case.violation.iter().cloned().collect(),
                            ..Default::default()
                        }
                        .into(),
                        ..Default::default()
                    },
                ))),
                ..Default::default()
            },
        ],
        accepted_count: 1,
        rejected_count: 1,
        ..Default::default()
    }
}

/// Each item the API answers on its own is sent beside a valid one, its
/// mistake on the wire, and its rejection comes back as the API sent it;
/// the valid item is admitted.
#[tokio::test]
async fn a_batch_create_sends_an_item_the_api_answers_on_its_own() {
    let mut refused = Vec::new();
    for case in create_cases() {
        let api = Api::start(create_answer(&case), BatchReplaceOrdersResponse::default()).await;
        let items = vec![limit(CreateSide::Buy, "ok"), case.item.clone()];
        let result = match api
            .client
            .orders
            .batch_create(items, SubAccountScope::Default, None)
            .await
        {
            Ok(result) => result,
            Err(err) => {
                refused.push(format!("{}: {err}", case.name));
                continue;
            }
        };

        let sent: BatchCreateOrdersRequest = api.sent(CREATE);
        assert_eq!(sent.items.len(), 2, "{}", case.name);
        assert_eq!(sent.items[0].client_order_id, "ok", "{}", case.name);
        assert_eq!(sent.items[0].symbol_id, 1, "{}", case.name);
        assert!(
            (case.carries)(&sent.items[1]),
            "{}: the mistake is not on the wire: {:?}",
            case.name,
            sent.items[1]
        );

        assert_eq!(
            (result.accepted_count, result.rejected_count),
            (1, 1),
            "{}",
            case.name
        );
        let [ok, bad] = &result.results[..] else {
            panic!("{}: two results", case.name);
        };
        assert_eq!(
            (ok.status.as_str(), ok.order_id.clone()),
            ("accepted", pid(IdKind::Order, 7)),
            "{}",
            case.name
        );
        assert_eq!(bad.status, "rejected", "{}", case.name);
        assert_eq!(bad.code, case.code.proto_name(), "{}", case.name);
        let violations: Vec<_> = bad
            .violations
            .iter()
            .map(|v| {
                (
                    v.field_path.as_str(),
                    v.rule_id.as_str(),
                    v.message.as_str(),
                )
            })
            .collect();
        let want: Vec<_> = case
            .violation
            .iter()
            .map(|v| {
                (
                    v.field_path.as_str(),
                    v.rule_id.as_str(),
                    v.message.as_str(),
                )
            })
            .collect();
        assert_eq!(violations, want, "{}", case.name);
    }
    assert!(
        refused.is_empty(),
        "refused before sending:\n{}",
        refused.join("\n")
    );
}

/// A mistake of the whole request, or one the wire cannot carry, is still
/// refused before anything is sent.
#[tokio::test]
async fn a_batch_create_still_refuses_what_it_cannot_send() {
    use CreateSide::Buy;
    let mut cases: Vec<(&str, Vec<CreateOrderParams>)> = Vec::new();
    let mut p = market(Buy, BAD);
    p.time_in_force = Some(CreateTimeInForce::Gtc);
    cases.push(("a market order GTC", vec![p]));
    let mut p = market(Buy, BAD);
    p.post_only = Some(true);
    cases.push(("a post-only market order", vec![p]));
    let mut p = market(Buy, BAD);
    p.market_client_ref_price = Some(Price::from_ticks(0, Some(PAIR.into())).unwrap());
    cases.push(("a market reference price of 0", vec![p]));
    let mut p = limit(Buy, BAD);
    p.max_quote_debit_scaled = Some(quote(1_000_000));
    cases.push(("two sizes", vec![p]));
    let mut p = limit(Buy, BAD);
    p.time_in_force = Some(CreateTimeInForce::Ioc);
    p.display_quantity = Some(qty());
    cases.push(("an IOC iceberg", vec![p]));
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk {
        stop_loss: Some(RiskLeg::market(px("90"))),
        trailing_stop: Some(trailing(TrailingDistance::Bps(100))),
        ..Default::default()
    });
    cases.push(("a stop_loss and a trailing_stop", vec![p]));
    let mut p = limit(Buy, BAD);
    p.symbol = "DOGE-USDT".into();
    p.quantity = Some(Quantity::from_decimal_str("0.001", 8, None, None).unwrap());
    p.price = Some(Price::from_decimal_str("100", None).unwrap());
    cases.push(("an unlisted pair", vec![p]));
    let mut p = CreateOrderParams::new("", Buy, CreateOrderType::Limit);
    p.symbol_id = Some(0);
    p.quantity = Some(Quantity::from_decimal_str("0.001", 8, None, None).unwrap());
    p.price = Some(Price::from_decimal_str("100", None).unwrap());
    cases.push(("symbol_id 0, no symbol and a quantity at a scale", vec![p]));
    let mut p = limit(Buy, BAD);
    p.symbol_id = Some(0);
    cases.push(("symbol_id 0 beside a symbol", vec![p]));
    let mut p = limit(Buy, BAD);
    p.symbol_id = Some(0);
    p.quantity =
        Some(Quantity::from_scaled(100_000, None, QuantityDomain::OrderBase, None, None).unwrap());
    cases.push((
        "symbol_id 0 beside a symbol, a quantity without a scale",
        vec![p],
    ));
    let mut p = CreateOrderParams::new("", Buy, CreateOrderType::Market);
    p.symbol_id = Some(0);
    p.max_quote_debit_scaled = Some(Quantity::from_quote_scaled(1_000_000, 6, None, None).unwrap());
    cases.push(("symbol_id 0, no symbol and a quote amount", vec![p]));
    let mut p = CreateOrderParams::new("", Buy, CreateOrderType::Limit);
    p.symbol_id = Some(9);
    p.quantity =
        Some(Quantity::from_scaled(100_000, None, QuantityDomain::OrderBase, None, None).unwrap());
    p.price = Some(Price::from_decimal_str("100", None).unwrap());
    p.client_order_id = Some(BAD.into());
    cases.push(("an unlisted symbol_id, a quantity without a scale", vec![p]));
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk::default());
    cases.push(("an attached_risk without a leg", vec![p]));
    let mut stop = trailing(TrailingDistance::Bps(100));
    stop.activation_price = Some(Price::from_ticks(0, Some(PAIR.into())).unwrap());
    let mut p = limit(Buy, BAD);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        ..Default::default()
    });
    cases.push(("a trailing activation price of 0", vec![p]));
    cases.push((
        "a selling parent's trailing maximum price of 0",
        vec![zero_trailing_maximum(CreateSide::Sell)],
    ));
    let mut p = limit(Buy, BAD);
    p.display_quantity = Some(
        Quantity::from_scaled(
            0,
            Some(8),
            QuantityDomain::OrderBase,
            Some(PAIR.into()),
            Some(1),
        )
        .unwrap(),
    );
    cases.push(("a display quantity of 0", vec![p]));
    cases.push(("21 items", vec![limit(Buy, "ok"); 21]));
    let mut p = limit(Buy, BAD);
    p.subaccount_id = SubAccountScope::Main;
    cases.push(("an item's own sub-account", vec![p]));

    for (name, mut items) in cases {
        if items.len() == 1 {
            items.insert(0, limit(Buy, "ok"));
        }
        let api = Api::start(
            BatchCreateOrdersResponse::default(),
            BatchReplaceOrdersResponse::default(),
        )
        .await;
        let result = api
            .client
            .orders
            .batch_create(items, SubAccountScope::Default, None)
            .await;
        assert!(result.is_err(), "{name}: {result:?}");
        assert!(api.paths().is_empty(), "{name}: sent {:?}", api.paths());
    }
}

/// A limit order of `side` whose attached trailing stop has a maximum price
/// of 0, the value the wire reads as no maximum.
fn zero_trailing_maximum(side: CreateSide) -> CreateOrderParams {
    let mut stop = trailing(TrailingDistance::Bps(100));
    stop.limit_price = Some(Price::from_ticks(0, Some(PAIR.into())).unwrap());
    let mut p = limit(side, BAD);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        ..Default::default()
    });
    p
}

/// A buying parent's trailing stop sells and takes no maximum, so a maximum
/// of 0 is sent as none: the API places the item with a trailing stop that
/// has no maximum, beside the others.
#[tokio::test]
async fn a_buying_parent_s_trailing_maximum_of_0_is_sent_as_none() {
    let accepted = |client_order_id: &str, order_id: u64| BatchCreateResultItem {
        client_order_id: client_order_id.into(),
        outcome: Some(batch_create_result_item::Outcome::Accepted(Box::new(
            BatchCreateAccepted {
                order_id,
                ..Default::default()
            },
        ))),
        ..Default::default()
    };
    let answer = BatchCreateOrdersResponse {
        results: vec![accepted("ok", 7), accepted(BAD, 8)],
        accepted_count: 2,
        ..Default::default()
    };
    let api = Api::start(answer, BatchReplaceOrdersResponse::default()).await;
    let result = api
        .client
        .orders
        .batch_create(
            vec![
                limit(CreateSide::Buy, "ok"),
                zero_trailing_maximum(CreateSide::Buy),
            ],
            SubAccountScope::Default,
            None,
        )
        .await
        .expect("sent");

    let sent: BatchCreateOrdersRequest = api.sent(CREATE);
    assert_eq!(sent.items.len(), 2);
    let item = &sent.items[1];
    assert_eq!(
        (item.side, item.client_order_id.as_str()),
        (Side::Buy.into(), BAD)
    );
    match risk(item).and_then(|r| r.stop_leg.as_ref()) {
        Some(risk_policy::StopLeg::TrailingStop(ts)) => {
            assert_eq!(ts.limit_price_ticks, 0, "no maximum");
            assert_eq!(
                ts.trailing_distance,
                Some(trailing_stop_policy::TrailingDistance::TrailingDistanceBps(
                    100
                ))
            );
        }
        other => panic!("a trailing stop: {other:?}"),
    }
    assert_eq!((result.accepted_count, result.rejected_count), (2, 0));
}

/// A selling parent's trailing stop buys back and needs a maximum: one of 0
/// would go as none, so the batch is refused before sending, as a single
/// create refuses it: `ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT`, rule
/// `buy_required`, named under the item.
#[tokio::test]
async fn a_selling_parent_s_trailing_maximum_of_0_stays_local() {
    let api = Api::start(
        BatchCreateOrdersResponse::default(),
        BatchReplaceOrdersResponse::default(),
    )
    .await;
    let err = api
        .client
        .orders
        .batch_create(
            vec![
                limit(CreateSide::Buy, "ok"),
                zero_trailing_maximum(CreateSide::Sell),
            ],
            SubAccountScope::Default,
            None,
        )
        .await
        .expect_err("refused before sending");
    assert!(api.paths().is_empty(), "sent {:?}", api.paths());
    assert_eq!(
        err.auth_error_code(),
        Some("ERROR_CODE_TRIGGER_BUY_REQUIRES_LIMIT"),
        "{err:?}"
    );
    let violations: Vec<_> = err
        .violations()
        .iter()
        .map(|v| (v.field_path.as_str(), v.rule_id.as_str()))
        .collect();
    assert_eq!(
        violations,
        [(
            "items[1].attached_risk.trailing_stop.limit_price_ticks",
            "buy_required"
        )],
        "{err:?}"
    );
}

/// A batch replace item with a mark-price leg, or a trailing stop without a
/// distance or with a slippage cap of 10000 basis points, is sent as given:
/// the API rejects that item alone, with its code and no violation, and the
/// other items go ahead. Its rejection comes back as the API sent it.
#[tokio::test]
async fn a_batch_replace_sends_a_leg_the_api_answers_on_the_item() {
    let mut no_distance = trailing(TrailingDistance::Bps(100));
    no_distance.distance = None;
    let mut full_cap = trailing(TrailingDistance::Bps(100));
    full_cap.max_slippage = Some(MaxSlippage::Bps(10_000));
    type Case = (
        &'static str,
        AttachedRisk,
        fn(&RiskPolicy) -> bool,
        ErrorCode,
    );
    let cases: Vec<Case> = vec![
        (
            "a stop_loss on the mark price",
            AttachedRisk {
                stop_loss: Some(
                    RiskLeg::market(px("90"))
                        .with_trigger_price_source(TriggerPriceSourceKind::MarkPrice),
                ),
                ..Default::default()
            },
            |r| {
                matches!(r.stop_leg.as_ref(), Some(risk_policy::StopLeg::StopLoss(sl))
                    if sl.trigger_price_source == TriggerPriceSource::MarkPrice
                        && sl.trigger_price_ticks == 90_000_000_000)
            },
            ErrorCode::ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED,
        ),
        (
            "a take_profit on the mark price",
            AttachedRisk {
                take_profit: Some(
                    RiskLeg::market(px("110"))
                        .with_trigger_price_source(TriggerPriceSourceKind::MarkPrice),
                ),
                ..Default::default()
            },
            |r| {
                r.take_profit.as_option().is_some_and(|tp| {
                    tp.trigger_price_source == TriggerPriceSource::MarkPrice
                        && tp.trigger_price_ticks == 110_000_000_000
                })
            },
            ErrorCode::ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED,
        ),
        (
            "a trailing_stop on the mark price",
            AttachedRisk {
                trailing_stop: Some(
                    trailing(TrailingDistance::Bps(100))
                        .with_trigger_price_source(TriggerPriceSourceKind::MarkPrice),
                ),
                ..Default::default()
            },
            |r| {
                matches!(r.stop_leg.as_ref(), Some(risk_policy::StopLeg::TrailingStop(ts))
                    if ts.trigger_price_source == TriggerPriceSource::MarkPrice
                        && ts.trailing_distance
                            == Some(trailing_stop_policy::TrailingDistance::TrailingDistanceBps(100)))
            },
            ErrorCode::ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED,
        ),
        (
            "a trailing_stop on the mark price without a distance",
            AttachedRisk {
                trailing_stop: Some({
                    let mut stop = trailing(TrailingDistance::Bps(100))
                        .with_trigger_price_source(TriggerPriceSourceKind::MarkPrice);
                    stop.distance = None;
                    stop
                }),
                ..Default::default()
            },
            |r| {
                matches!(r.stop_leg.as_ref(), Some(risk_policy::StopLeg::TrailingStop(ts))
                    if ts.trigger_price_source == TriggerPriceSource::MarkPrice
                        && ts.trailing_distance.is_none())
            },
            ErrorCode::ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED,
        ),
        (
            "a trailing_stop without a distance",
            AttachedRisk {
                trailing_stop: Some(no_distance),
                ..Default::default()
            },
            |r| {
                matches!(r.stop_leg.as_ref(), Some(risk_policy::StopLeg::TrailingStop(ts))
                    if ts.trailing_distance.is_none())
            },
            ErrorCode::ERROR_CODE_TRAILING_DISTANCE_INVALID,
        ),
        (
            "a trailing slippage cap of 10000 bps",
            AttachedRisk {
                trailing_stop: Some(full_cap),
                ..Default::default()
            },
            |r| {
                matches!(r.stop_leg.as_ref(), Some(risk_policy::StopLeg::TrailingStop(ts))
                    if ts.max_slippage
                        == Some(trailing_stop_policy::MaxSlippage::MaxSlippageBps(10_000))
                        && ts.trailing_distance
                            == Some(trailing_stop_policy::TrailingDistance::TrailingDistanceBps(100)))
            },
            ErrorCode::ERROR_CODE_MAX_SLIPPAGE_INVALID,
        ),
    ];
    let mut refused = Vec::new();
    for (name, risk, carries, code) in cases {
        let answer = BatchReplaceOrdersResponse {
            batch_request_id: 1,
            status: BatchReplaceAdmissionStatus::BATCH_REPLACE_ADMISSION_STATUS_ADMITTED.into(),
            results: vec![
                BatchReplaceAdmissionItem {
                    item_index: 0,
                    status:
                        BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_ADMITTED
                            .into(),
                    old_order_id: 42,
                    replacement_order_id: 43,
                    action_taken: ModifyActionTaken::REPLACED.into(),
                    ..Default::default()
                },
                BatchReplaceAdmissionItem {
                    item_index: 1,
                    status:
                        BatchReplaceItemAdmissionStatus::BATCH_REPLACE_ITEM_ADMISSION_STATUS_REJECTED
                            .into(),
                    old_order_id: 44,
                    error: ErrorDetail {
                        code: code.into(),
                        ..Default::default()
                    }
                    .into(),
                    ..Default::default()
                },
            ],
            accepted_count: 1,
            rejected_count: 1,
            ..Default::default()
        };
        let api = Api::start(BatchCreateOrdersResponse::default(), answer).await;
        let item = |order_id: u64, risk: Option<AttachedRisk>| BatchReplaceItem {
            key: OrderKey::OrderId(pid(IdKind::Order, order_id)),
            new_price: Some(px("101")),
            new_qty: None,
            new_attached_risk: risk,
            clear_attached_risk: false,
            new_client_order_id: None,
        };
        let result = match api
            .client
            .orders
            .batch_replace(
                vec![item(42, None), item(44, Some(risk))],
                PAIR,
                SubAccountScope::Default,
                None,
            )
            .await
        {
            Ok(result) => result,
            Err(err) => {
                refused.push(format!("{name}: {err}"));
                continue;
            }
        };

        let sent: BatchReplaceOrdersRequest = api.sent(REPLACE);
        assert_eq!(sent.items.len(), 2, "{name}");
        assert!(
            sent.items[0].new_attached_risk.as_option().is_none(),
            "{name}"
        );
        let policy = sent.items[1]
            .new_attached_risk
            .as_option()
            .unwrap_or_else(|| panic!("{name}: no new_attached_risk on the wire"));
        assert!(carries(policy), "{name}: {policy:?}");
        assert_eq!(result.results[1].status, "rejected", "{name}");
        assert_eq!(result.results[1].code, code.proto_name(), "{name}");
    }
    assert!(
        refused.is_empty(),
        "refused before sending:\n{}",
        refused.join("\n")
    );
}

/// Every other mistake of a batch replace item's attached risk is still
/// refused before sending: a trailing slippage cap of 0 or over 10000 basis
/// points, and a mark-price leg beside one of them.
#[tokio::test]
async fn a_batch_replace_still_refuses_its_other_risk_mistakes() {
    let capped = |bps: i32| {
        let mut stop = trailing(TrailingDistance::Bps(100));
        stop.max_slippage = Some(MaxSlippage::Bps(bps));
        AttachedRisk {
            trailing_stop: Some(stop),
            ..Default::default()
        }
    };
    let cases: Vec<(&str, AttachedRisk)> = vec![
        ("a trailing slippage cap of 0 bps", capped(0)),
        ("a trailing slippage cap of 10001 bps", capped(10_001)),
        ("a mark-price trailing_stop with a cap of 0 bps", {
            let mut risk = capped(0);
            let stop = risk.trailing_stop.as_mut().unwrap();
            stop.trigger_price_source = Some(TriggerPriceSourceKind::MarkPrice);
            risk
        }),
    ];
    for (name, risk) in cases {
        let api = Api::start(
            BatchCreateOrdersResponse::default(),
            BatchReplaceOrdersResponse::default(),
        )
        .await;
        let result = api
            .client
            .orders
            .batch_replace(
                vec![BatchReplaceItem {
                    key: OrderKey::OrderId(pid(IdKind::Order, 44)),
                    new_price: Some(px("101")),
                    new_qty: None,
                    new_attached_risk: Some(risk),
                    clear_attached_risk: false,
                    new_client_order_id: None,
                }],
                PAIR,
                SubAccountScope::Default,
                None,
            )
            .await;
        assert!(result.is_err(), "{name}: {result:?}");
        assert!(api.paths().is_empty(), "{name}: sent {:?}", api.paths());
    }
}
