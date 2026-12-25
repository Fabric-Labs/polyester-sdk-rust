//! An order or trigger refused before sending, for a mistake the contract's
//! `orders.v1.ErrorCode` names, carries that code: [`Error::Api`] with the
//! code, the message, the field's violation where the create path names
//! one, and no answer. It is a definite refusal, never retryable and
//! never an unknown outcome, and nothing is sent. Over the order create,
//! preview and batch create paths, modify, batch replace, the cancel family,
//! order reads, and trigger create, OCO, modify, batch cancel, cancel-all
//! and list. A batch create item whose mistake the API answers on the item
//! is sent instead ([`answered_per_item`]). Nothing is live.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{
    AttachedRisk, BatchCancelItem, BatchReplaceItem, CancelAllAfterOpts, CancelAllOpts,
    CancelAllTriggersOpts, CancelOrderParams, CreateOcoParams, CreateOrderParams, CreateOrderType,
    CreateSide, CreateTimeInForce, CreateTriggerParams, CreateTriggerType, FeeAsset,
    ListOrderHistoryOpts, ListTriggersOpts, ListUserTradesOpts, MaxSlippage, ModifyOrderParams,
    ModifyTriggerParams, OcoLegParams, OrderKey, OrderPeg, PegReference, PreviewOrderParams,
    ResumeTriggerParams, RiskLeg, SubAccountScope, TrailingDistance, TrailingStop,
    TriggerPriceSourceKind,
};
use polyester::proto::orders::v1::{CancelOrderRequest, cancel_order_request};
use polyester::{Client, Config, Error, Price, Quantity, QuantityDomain};
use serde_json::json;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const PAIR: &str = "BTC-USDT";
const UNLISTED: &str = "DOGE-USDT";
/// A listed pair whose catalog row has no quote quantity scale.
const NO_QUOTE_SCALE_PAIR: &str = "SOL-USDT";
const BAD_CID: &str = "bad id";
const CID_CHARSET: &str =
    "client_order_id contains invalid characters; allowed: A-Z a-z 0-9 . _ : / -";
const CID_LENGTH: &str = "client_order_id must be 1 to 36 characters";
const UNKNOWN_SYMBOL_MSG: &str =
    "unknown symbol DOGE-USDT; call hydrate_catalogs / get_spot_config first";
/// A standalone trailing stop's maximum price, as the Triggers API names it
/// (the request's field path names no oneof).
const TRAILING_LIMIT: &str = "trigger.trailing_stop.limit_price_ticks";

type Call<'a> = Pin<Box<dyn Future<Output = Result<(), Error>> + 'a>>;

/// What a refusal must read.
struct Want {
    code: &'static str,
    message: String,
    /// The field path and rule ID of the one violation, or none.
    violation: Option<(String, &'static str)>,
    /// The violation's message, the API's text for the rule ([`with_detail`]),
    /// when it is not `message`.
    detail: Option<String>,
}

fn want(code: &'static str, message: impl Into<String>) -> Want {
    Want {
        code: format!("ERROR_CODE_{code}").leak(),
        message: message.into(),
        violation: None,
        detail: None,
    }
}

// The API's request validation (protovalidate v1.3.0's native rules) words a
// violation of the contract's standard rules so.
const GREATER_THAN_ZERO: &str = "must be greater than 0";
const AT_LEAST_ONE_CHARACTER: &str = "must be at least 1 characters";
const CID_TOO_LONG: &str = "must be at most 36 characters";
const REQUEST_ID_TOO_LONG: &str = "must be at most 64 characters";
const ID_PATTERN: &str = "does not match regex pattern `^[A-Za-z0-9._:/-]+$`";
/// A batch cancel item's client order ID, which may be empty.
const OPTIONAL_ID_PATTERN: &str = "does not match regex pattern `^[A-Za-z0-9._:/-]*$`";
const AT_LEAST_ONE_ITEM: &str = "must contain at least 1 item(s)";
const UNIQUE_ITEMS: &str = "repeated value must contain unique items";
const AT_LEAST_ZERO: &str = "must be greater than or equal to 0";
const ONE_TO_10000: &str = "must be greater than or equal to 1 and less than or equal to 10000";

/// `want` whose violation reads `detail`, the API's own text for its rule,
/// while the refusal keeps the SDK's sentence.
fn with_detail(want: Want, detail: &str) -> Want {
    Want {
        detail: Some(detail.to_owned()),
        ..want
    }
}

fn want_at(
    code: &'static str,
    message: impl Into<String>,
    path: impl Into<String>,
    rule: &'static str,
) -> Want {
    Want {
        violation: Some((path.into(), rule)),
        ..want(code, message)
    }
}

/// `want` as batch create reads it for item `index`: the violation's field,
/// `order.` in a single create, is named under the item, `items[i].`, as the
/// contract names a batch item's field when the whole request is refused.
/// A refusal that names no field names the item before its message,
/// `items[i]: `.
fn in_item(want: &Want, index: usize) -> Want {
    Want {
        code: want.code,
        message: if want.violation.is_none() {
            format!("items[{index}]: {}", want.message)
        } else {
            want.message.clone()
        },
        violation: want.violation.as_ref().map(|(path, rule)| {
            let field = path.strip_prefix("order.").unwrap_or(path);
            (format!("items[{index}].{field}"), *rule)
        }),
        detail: want.detail.clone(),
    }
}

/// A client whose server records every request and answers none, with a
/// spot catalog that lists BTC-USDT.
async fn client() -> (Client, Arc<Mutex<Vec<String>>>, MockHttpServer) {
    client_with(true).await
}

/// [`client`], with the spot catalog loaded only when `listed`: otherwise
/// the client never loads one.
async fn client_with(listed: bool) -> (Client, Arc<Mutex<Vec<String>>>, MockHttpServer) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_server = seen.clone();
    let http = MockHttpServer::spawn(move |req| {
        seen_server.lock().unwrap().push(req.path.clone());
        HttpScript::NotFound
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
    if listed {
        client
            .catalogs
            .hydrate_spot_config_json(json!({
                "pairs": [{
                    "symbol": PAIR,
                    "symbol_id": 1,
                    "base_quantity_scale": 8,
                    "quote_quantity_scale": 6
                }, {
                    "symbol": NO_QUOTE_SCALE_PAIR,
                    "symbol_id": 2,
                    "base_quantity_scale": 8
                }]
            }))
            .expect("catalog");
    }
    (client, seen, http)
}

fn px(decimal: &str) -> Price {
    Price::from_decimal_str(decimal, Some(PAIR.into())).unwrap()
}

fn qty() -> Quantity {
    Quantity::from_decimal_str("0.001", 8, Some(PAIR.into()), Some(1)).unwrap()
}

fn zero_qty(domain: QuantityDomain, scale: u32) -> Quantity {
    Quantity::from_scaled(0, Some(scale), domain, Some(PAIR.into()), Some(1)).unwrap()
}

fn limit(side: CreateSide, tif: Option<CreateTimeInForce>) -> CreateOrderParams {
    let mut p = CreateOrderParams::new(PAIR, side, CreateOrderType::Limit);
    p.quantity = Some(qty());
    p.price = Some(px("100"));
    p.time_in_force = tif;
    if tif == Some(CreateTimeInForce::Gtd) {
        p.expire_at = Some(SystemTime::now() + Duration::from_secs(3600));
    }
    p
}

fn market(side: CreateSide) -> CreateOrderParams {
    let mut p = CreateOrderParams::new(PAIR, side, CreateOrderType::Market);
    p.quantity = Some(qty());
    p
}

fn preview(p: &CreateOrderParams) -> PreviewOrderParams {
    let mut v = PreviewOrderParams::new(&p.symbol, p.side, p.order_type);
    v.symbol_id = p.symbol_id;
    v.quantity = p.quantity.clone();
    v.display_quantity = p.display_quantity.clone();
    v.max_quote_debit_scaled = p.max_quote_debit_scaled.clone();
    v.quote_proceeds_scaled = p.quote_proceeds_scaled.clone();
    v.price = p.price.clone();
    v.peg = p.peg;
    v.time_in_force = p.time_in_force;
    v.client_order_id = p.client_order_id.clone();
    v.post_only = p.post_only;
    v.market_client_ref_price = p.market_client_ref_price.clone();
    v.fee_asset = p.fee_asset;
    v.self_trade_prevention = p.self_trade_prevention;
    v.market_max_slippage = p.market_max_slippage;
    v.attached_risk = p.attached_risk.clone();
    v.expire_at = p.expire_at;
    v.allow_borrow = p.allow_borrow;
    v
}

fn leg(trigger: Option<Price>, order_type: CreateOrderType, limit: Option<Price>) -> RiskLeg {
    let mut leg = RiskLeg::market(px("1"));
    leg.trigger_price = trigger;
    leg.order_type = Some(order_type);
    leg.limit_price = limit;
    leg
}

fn mark(leg: RiskLeg) -> RiskLeg {
    leg.with_trigger_price_source(TriggerPriceSourceKind::MarkPrice)
}

fn modify(key: OrderKey) -> ModifyOrderParams {
    ModifyOrderParams {
        symbol: PAIR.into(),
        key,
        subaccount_id: SubAccountScope::Default,
        request_id: None,
        new_price: Some(px("101")),
        new_qty: None,
        new_attached_risk: None,
        clear_attached_risk: false,
        behavior: None,
        new_client_order_id: None,
    }
}

fn replace_item(key: OrderKey) -> BatchReplaceItem {
    BatchReplaceItem {
        key,
        new_price: Some(px("101")),
        new_qty: None,
        new_attached_risk: None,
        clear_attached_risk: false,
        new_client_order_id: None,
    }
}

fn trigger(
    trigger_type: CreateTriggerType,
    side: CreateSide,
    order_type: CreateOrderType,
) -> CreateTriggerParams {
    let mut p = CreateTriggerParams::new(PAIR, trigger_type, side, order_type, qty());
    p.client_trigger_id = "t-1".into();
    match trigger_type {
        CreateTriggerType::StopLoss | CreateTriggerType::TakeProfit => {
            p.trigger_price = Some(px("90"));
            if order_type == CreateOrderType::Limit {
                p.limit_price = Some(px("89"));
            }
        }
        CreateTriggerType::TrailingStop => {
            p.trailing_distance_bps = Some(100);
            if side == CreateSide::Buy {
                p.limit_price = Some(px("110"));
            }
        }
        CreateTriggerType::Twap => {
            p.twap_duration_ms = Some(60_000);
            p.twap_slice_interval_ms = Some(1_000);
            if order_type == CreateOrderType::Limit {
                p.limit_price = Some(px("100"));
            }
        }
        CreateTriggerType::Ladder => {
            p.ladder_price_min = Some(px("90"));
            p.ladder_price_max = Some(px("100"));
            p.ladder_levels = Some(5);
            p.ladder_distribution = Some(polyester::models::LadderSizeDistribution::Even);
        }
        CreateTriggerType::Pov => {
            p.limit_price = Some(px("100"));
            p.pov_participation_rate_bps = Some(1_000);
            p.pov_duration_ms = Some(60_000);
        }
    }
    p
}

fn oco() -> CreateOcoParams {
    let mut p = CreateOcoParams::new(
        PAIR,
        CreateSide::Sell,
        qty(),
        OcoLegParams::market(px("110")),
        OcoLegParams::market(px("90")),
    );
    p.client_list_id = "oco-1".into();
    p
}

fn modify_trigger() -> ModifyTriggerParams {
    ModifyTriggerParams {
        trigger_id: "trg_2".into(),
        subaccount_id: SubAccountScope::Default,
        symbol: Some(PAIR.into()),
        symbol_id: None,
        trigger_price: None,
        activation_price: None,
        trailing_distance_ticks: None,
        trailing_distance_bps: Some(50),
        max_slippage_ticks: None,
        max_slippage_bps: None,
    }
}

fn done<T>(result: Result<T, Error>) -> Result<(), Error> {
    result.map(drop)
}

/// Every create-family case: the order intent create, preview and batch
/// create share, each refused alike.
fn create_cases() -> Vec<(String, CreateOrderParams, Want)> {
    use CreateSide::{Buy, Sell};
    use CreateTimeInForce::{Fok, Gtc, Gtd, Ioc};
    let mut cases = Vec::new();
    let mut add = |name: &str, p: CreateOrderParams, w: Want| cases.push((name.to_owned(), p, w));

    let mut p = limit(Buy, None);
    p.client_order_id = Some(BAD_CID.into());
    add(
        "client_order_id charset",
        p,
        want_at(
            "INVALID_CLIENT_ORDER_ID",
            CID_CHARSET,
            "order.client_order_id",
            "format",
        ),
    );
    let mut p = limit(Buy, None);
    p.client_order_id = Some("x".repeat(37));
    add(
        "client_order_id length",
        p,
        want_at(
            "INVALID_CLIENT_ORDER_ID",
            CID_LENGTH,
            "order.client_order_id",
            "format",
        ),
    );

    let mut p = limit(Buy, None);
    p.quantity = Some(zero_qty(QuantityDomain::OrderBase, 8));
    add(
        "qty 0",
        p,
        want_at(
            "BAD_QTY",
            "qty must be positive",
            "order.base_qty_scaled",
            "positive",
        ),
    );
    let mut p = market(Buy);
    p.quantity = None;
    p.max_quote_debit_scaled = Some(zero_qty(QuantityDomain::OrderQuote, 6));
    add(
        "max_quote_debit 0",
        p,
        want_at(
            "BAD_QTY",
            "quote amount must be positive",
            "order.max_quote_debit_scaled",
            "positive",
        ),
    );
    let mut p = market(Sell);
    p.quantity = None;
    p.quote_proceeds_scaled = Some(zero_qty(QuantityDomain::OrderQuote, 6));
    add(
        "quote_proceeds 0",
        p,
        want_at(
            "BAD_QTY",
            "quote_proceeds_scaled must be positive",
            "order.quote_proceeds_scaled",
            "positive",
        ),
    );

    for (name, mut p) in [
        ("display on market", market(Buy)),
        ("display on ioc", limit(Buy, Some(Ioc))),
        ("display on fok", limit(Buy, Some(Fok))),
    ] {
        p.display_quantity = Some(qty());
        add(
            name,
            p,
            want(
                "ICEBERG_NOT_ALLOWED",
                "display_quantity is valid only for limit GTC or limit GTD orders",
            ),
        );
    }

    for (tif, message) in [
        (Gtc, "tif=gtc is only valid for limit orders"),
        (Fok, "tif=fok is only valid for limit orders"),
        (Gtd, "tif=gtd / expire_at is only valid for limit orders"),
    ] {
        let mut p = market(Buy);
        p.time_in_force = Some(tif);
        add(
            &format!("market tif {tif:?}"),
            p,
            want("INVALID_TIME_IN_FORCE", message),
        );
    }
    let mut p = market(Buy);
    p.expire_at = Some(SystemTime::now() + Duration::from_secs(3600));
    add(
        "market expire_at",
        p,
        want(
            "INVALID_TIME_IN_FORCE",
            "tif=gtd / expire_at is only valid for limit orders",
        ),
    );
    for tif in [None, Some(Gtc), Some(Ioc), Some(Fok)] {
        let mut p = limit(Buy, tif);
        p.expire_at = Some(SystemTime::now() + Duration::from_secs(3600));
        add(
            &format!("expire_at on {tif:?}"),
            p,
            want(
                "INVALID_TIME_IN_FORCE",
                "expire_at is only valid for limit GTD orders",
            ),
        );
    }
    let mut p = limit(Buy, Some(Gtd));
    p.expire_at = None;
    add(
        "gtd without expire_at",
        p,
        want_at(
            "INVALID_TIME_IN_FORCE",
            "tif=gtd requires expire_at",
            "order.limit_gtd.expire_at",
            "timestamp",
        ),
    );
    for (name, when) in [
        ("gtd expired", SystemTime::now() - Duration::from_secs(10)),
        (
            "gtd beyond 30 days",
            SystemTime::now() + Duration::from_secs(31 * 24 * 60 * 60),
        ),
    ] {
        let mut p = limit(Buy, Some(Gtd));
        p.expire_at = Some(when);
        add(
            name,
            p,
            want_at(
                "INVALID_TIME_IN_FORCE",
                "expire_at must be between 1 second and 30 days after validation",
                "order.limit_gtd.expire_at",
                "range",
            ),
        );
    }

    let mut p = market(Buy);
    p.post_only = Some(true);
    add(
        "post_only on market",
        p,
        want(
            "POST_ONLY_LIMIT_ONLY",
            "post_only is not supported for market orders",
        ),
    );
    for (tif, label) in [(Ioc, "ioc"), (Fok, "fok")] {
        let mut p = limit(Buy, Some(tif));
        p.post_only = Some(true);
        add(
            &format!("post_only on {label}"),
            p,
            want(
                "INVALID_ORDER_FLAGS",
                format!("post_only is not supported for {label} limit orders"),
            ),
        );
    }

    let peg = || Some(OrderPeg::new(PegReference::BestBid, 0));
    let mut p = market(Buy);
    p.peg = peg();
    add(
        "peg on market",
        p,
        want_at(
            "INVALID_PEG",
            "peg is valid only for limit orders",
            "order.peg",
            "combination",
        ),
    );
    let mut p = limit(Buy, Some(Ioc));
    p.quantity = None;
    p.max_quote_debit_scaled =
        Some(Quantity::from_quote_scaled(1_000_000, 6, Some(PAIR.into()), Some(1)).unwrap());
    p.peg = peg();
    add(
        "peg with quote sizing",
        p,
        want_at(
            "INVALID_PEG",
            "peg needs base quantity sizing: it cannot be combined with max_quote_debit_scaled or quote_proceeds_scaled",
            "order.peg",
            "combination",
        ),
    );
    let mut p = limit(Buy, None);
    p.peg = peg();
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(leg(Some(px("110")), CreateOrderType::Market, None)),
        ..Default::default()
    });
    add(
        "peg with attached_risk",
        p,
        want_at(
            "INVALID_PEG",
            "peg cannot be combined with attached_risk",
            "order.peg",
            "combination",
        ),
    );

    for (name, side, slippage, message, path, rule) in [
        (
            "market slippage ticks 0",
            Buy,
            MaxSlippage::Ticks(0),
            "market_max_slippage must be positive",
            "order.market_ioc.max_slippage_ticks",
            "positive",
        ),
        (
            "market slippage bps 0",
            Buy,
            MaxSlippage::Bps(0),
            "market_max_slippage_bps must be between 1 and 10000",
            "order.market_ioc.max_slippage_bps",
            "range",
        ),
        (
            "market buy slippage bps 10001",
            Buy,
            MaxSlippage::Bps(10_001),
            "market_max_slippage_bps must be between 1 and 10000",
            "order.market_ioc.max_slippage_bps",
            "range",
        ),
        (
            "market sell slippage bps 10000",
            Sell,
            MaxSlippage::Bps(10_000),
            "market_max_slippage_bps must be between 1 and 9999",
            "order.market_ioc.max_slippage_bps",
            "range",
        ),
    ] {
        let mut p = market(side);
        p.market_max_slippage = Some(slippage);
        add(
            name,
            p,
            want_at("MAX_SLIPPAGE_INVALID", message, path, rule),
        );
    }

    for (tif, execution) in [
        (None, "limit_gtc"),
        (Some(Gtc), "limit_gtc"),
        (Some(Ioc), "limit_ioc"),
        (Some(Fok), "limit_fok"),
        (Some(Gtd), "limit_gtd"),
    ] {
        let mut p = limit(Buy, tif);
        p.price = None;
        add(
            &format!("limit without price {tif:?}"),
            p,
            want_at(
                "BAD_PRICE",
                "price is required for limit orders (use Price::from_decimal or Price::from_ticks)",
                format!("order.{execution}.price_ticks"),
                "positive",
            ),
        );
        let mut p = limit(Buy, tif);
        p.price = Some(px("0"));
        add(
            &format!("limit price 0 {tif:?}"),
            p,
            want_at(
                "BAD_PRICE",
                "price must be positive for a limit order",
                format!("order.{execution}.price_ticks"),
                "positive",
            ),
        );
    }

    let risk = |risk: AttachedRisk| {
        let mut p = limit(Buy, None);
        p.attached_risk = Some(risk);
        p
    };
    add(
        "attached take_profit without trigger_price",
        risk(AttachedRisk {
            take_profit: Some(leg(None, CreateOrderType::Market, None)),
            ..Default::default()
        }),
        want_at(
            "TRIGGER_PRICE_INVALID",
            "attached take_profit requires trigger_price",
            "order.attached_risk.take_profit.trigger_price_ticks",
            "positive",
        ),
    );
    add(
        "attached stop_loss without trigger_price",
        risk(AttachedRisk {
            stop_loss: Some(leg(None, CreateOrderType::Market, None)),
            ..Default::default()
        }),
        want_at(
            "TRIGGER_PRICE_INVALID",
            "attached stop_loss requires trigger_price",
            "order.attached_risk.stop_loss.trigger_price_ticks",
            "positive",
        ),
    );
    add(
        "attached limit child without limit_price",
        risk(AttachedRisk {
            take_profit: Some(leg(Some(px("110")), CreateOrderType::Limit, None)),
            ..Default::default()
        }),
        want_at(
            "BAD_PRICE",
            "attached_risk LIMIT child requires limit_price",
            "order.attached_risk.take_profit.child.limit_gtc.price_ticks",
            "positive",
        ),
    );
    add(
        "attached stop_loss trigger_price 0",
        risk(AttachedRisk {
            stop_loss: Some(RiskLeg::market(px("0"))),
            ..Default::default()
        }),
        want_at(
            "TRIGGER_PRICE_INVALID",
            "attached_risk stop_loss trigger_price must be positive",
            "order.attached_risk.stop_loss.trigger_price_ticks",
            "positive",
        ),
    );
    add(
        "attached stop_loss limit child price 0",
        risk(AttachedRisk {
            stop_loss: Some(leg(Some(px("90")), CreateOrderType::Limit, Some(px("0")))),
            ..Default::default()
        }),
        want_at(
            "BAD_PRICE",
            "attached_risk stop_loss limit_price must be positive",
            "order.attached_risk.stop_loss.child.limit_gtc.price_ticks",
            "positive",
        ),
    );
    let mark_message =
        "attached trigger_price_source MarkPrice is not supported: spot markets have no mark price";
    add(
        "attached take_profit mark",
        risk(AttachedRisk {
            take_profit: Some(mark(leg(Some(px("110")), CreateOrderType::Market, None))),
            ..Default::default()
        }),
        want("TRIGGER_PRICE_SOURCE_UNSUPPORTED", mark_message),
    );
    add(
        "attached stop_loss mark",
        risk(AttachedRisk {
            stop_loss: Some(mark(leg(Some(px("90")), CreateOrderType::Market, None))),
            ..Default::default()
        }),
        want("TRIGGER_PRICE_SOURCE_UNSUPPORTED", mark_message),
    );
    let mut trailing = TrailingStop::new(TrailingDistance::Bps(100));
    trailing.trigger_price_source = Some(TriggerPriceSourceKind::MarkPrice);
    add(
        "attached trailing_stop mark",
        risk(AttachedRisk {
            trailing_stop: Some(trailing),
            ..Default::default()
        }),
        want("TRIGGER_PRICE_SOURCE_UNSUPPORTED", mark_message),
    );
    let mut trailing = TrailingStop::new(TrailingDistance::Bps(100));
    trailing.limit_price = Some(px("90"));
    add(
        "attached selling trailing_stop with a limit",
        risk(AttachedRisk {
            trailing_stop: Some(trailing),
            ..Default::default()
        }),
        want_at(
            "TRAILING_LIMIT_PRICE_BUY_ONLY",
            TRAILING_MAX_ON_A_BUY,
            "order.attached_risk.trailing_stop.limit_price_ticks",
            "sell_unset",
        ),
    );
    // A selling parent's trailing stop buys back: the rest of its fields
    // are checked on a sell order with a maximum.
    let sell_risk = |stop: TrailingStop| {
        let mut p = market(Sell);
        p.attached_risk = Some(AttachedRisk {
            trailing_stop: Some(stop.with_limit_price(px("120"))),
            ..Default::default()
        });
        p
    };
    let mut stop = TrailingStop::new(TrailingDistance::Bps(100));
    stop.distance = None;
    add(
        "attached trailing_stop without a distance",
        sell_risk(stop),
        want_at(
            "TRAILING_DISTANCE_INVALID",
            "attached trailing_stop requires trailing_distance_ticks or trailing_distance_bps",
            "order.attached_risk.trailing_stop.trailing_distance",
            "required",
        ),
    );
    add(
        "attached trailing_stop distance ticks 0",
        sell_risk(TrailingStop::new(TrailingDistance::Ticks(0))),
        want_at(
            "TRAILING_DISTANCE_INVALID",
            "trailing_distance_ticks must be positive",
            "order.attached_risk.trailing_stop.trailing_distance_ticks",
            "positive",
        ),
    );
    add(
        "attached trailing_stop distance bps 10001",
        sell_risk(TrailingStop::new(TrailingDistance::Bps(10_001))),
        want_at(
            "TRAILING_DISTANCE_INVALID",
            "trailing_distance_bps must be between 1 and 10000",
            "order.attached_risk.trailing_stop.trailing_distance_bps",
            "range",
        ),
    );
    for (name, slippage, code, message, path, rule) in [
        (
            "attached trailing_stop cap ticks 0",
            MaxSlippage::Ticks(0),
            "SLIPPAGE_TICKS_INVALID",
            "max_slippage_ticks must be positive",
            "order.attached_risk.trailing_stop.max_slippage_ticks",
            "positive",
        ),
        (
            "attached trailing_stop cap bps 0",
            MaxSlippage::Bps(0),
            "SLIPPAGE_BPS_INVALID",
            "max_slippage_bps must be between 1 and 9999",
            "order.attached_risk.trailing_stop.max_slippage_bps",
            "range",
        ),
        (
            "attached trailing_stop cap bps 10001",
            MaxSlippage::Bps(10_001),
            "MAX_SLIPPAGE_INVALID",
            "max_slippage_bps must be between 1 and 9999",
            "order.attached_risk.trailing_stop.max_slippage_bps",
            "range",
        ),
    ] {
        add(
            name,
            sell_risk(TrailingStop::new(TrailingDistance::Bps(100)).with_max_slippage(slippage)),
            want_at(code, message, path, rule),
        );
    }
    // A cap of 10000, which the account's trading engine refuses, names no
    // field.
    add(
        "attached trailing_stop cap bps 10000",
        sell_risk(
            TrailingStop::new(TrailingDistance::Bps(100))
                .with_max_slippage(MaxSlippage::Bps(10_000)),
        ),
        want(
            "MAX_SLIPPAGE_INVALID",
            "max_slippage_bps must be between 1 and 9999",
        ),
    );

    let mut p = market(Sell);
    p.fee_asset = Some(FeeAsset::Base);
    add(
        "a sell's base fee",
        p,
        want_at(
            "FEE_ASSET_NOT_ALLOWED",
            "fee_asset=base is only valid for BUY orders",
            "order.fee_asset",
            "sell_quote_only",
        ),
    );
    let mut p = market(Buy);
    p.market_client_ref_price = Some(px("0"));
    add(
        "market reference price 0",
        p,
        want_at(
            "BAD_PRICE",
            "market_client_ref_price must be positive",
            "order.market_ioc.client_ref_price_ticks",
            "positive",
        ),
    );

    cases
}

/// Every other order and trigger case, as calls on `client`.
fn other_cases<'a>(client: &'a Client) -> Vec<(String, Call<'a>, Want)> {
    use CreateOrderType::{Limit, Market};
    use CreateSide::{Buy, Sell};
    use CreateTriggerType::{Ladder, Pov, StopLoss, TrailingStop as Trailing, Twap};
    let o = &client.orders;
    let t = &client.triggers;
    let mut cases: Vec<(String, Call<'a>, Want)> = Vec::new();
    let mut add = |name: &str, call: Call<'a>, w: Want| cases.push((name.to_owned(), call, w));
    let mark_message =
        "attached trigger_price_source MarkPrice is not supported: spot markets have no mark price";
    let tp_mark = || AttachedRisk {
        take_profit: Some(mark(leg(Some(px("110")), Market, None))),
        ..Default::default()
    };

    // Batches.
    add(
        "batch_create 21 items",
        Box::pin(async move {
            done(
                o.batch_create(vec![limit(Buy, None); 21], SubAccountScope::Default, None)
                    .await,
            )
        }),
        want_at(
            "BATCH_TOO_LARGE",
            "batch_create accepts at most 20 items; received 21",
            "items",
            "max_items",
        ),
    );
    add(
        "batch_cancel 51 items",
        Box::pin(async move {
            let item = BatchCancelItem {
                key: OrderKey::OrderId("ord_9".into()),
                symbol_id: Some(1),
            };
            done(
                o.batch_cancel(vec![item; 51], SubAccountScope::Default, None)
                    .await,
            )
        }),
        want(
            "BATCH_TOO_LARGE",
            "batch_cancel accepts at most 50 items; received 51",
        ),
    );
    add(
        "batch_replace 51 items",
        Box::pin(async move {
            let item = replace_item(OrderKey::OrderId("ord_9".into()));
            done(
                o.batch_replace(vec![item; 51], PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        want(
            "BATCH_TOO_LARGE",
            "batch_replace accepts at most 50 items; received 51",
        ),
    );
    add(
        "triggers.batch_cancel 51 ids",
        Box::pin(async move {
            done(
                t.batch_cancel(vec!["trg_2".into(); 51], SubAccountScope::Default, None)
                    .await,
            )
        }),
        want(
            "BATCH_TOO_LARGE",
            "batch_cancel accepts at most 50 trigger_ids; received 51",
        ),
    );

    // Client order IDs that name an order.
    add(
        "modify key",
        Box::pin(async move {
            done(
                o.modify(modify(OrderKey::ClientOrderId(BAD_CID.into())))
                    .await,
            )
        }),
        with_detail(
            want_at(
                "INVALID_CLIENT_ORDER_ID",
                CID_CHARSET,
                "client_order_id",
                "string.pattern",
            ),
            ID_PATTERN,
        ),
    );
    add(
        "modify new_client_order_id",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_client_order_id = Some("x".repeat(37));
            done(o.modify(p).await)
        }),
        with_detail(
            want_at(
                "INVALID_CLIENT_ORDER_ID",
                format!("new_{CID_LENGTH}"),
                "new_client_order_id",
                "string.max_len",
            ),
            CID_TOO_LONG,
        ),
    );
    add(
        "batch_replace key",
        Box::pin(async move {
            let item = replace_item(OrderKey::ClientOrderId(BAD_CID.into()));
            done(
                o.batch_replace(vec![item], PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            want_at(
                "INVALID_CLIENT_ORDER_ID",
                CID_CHARSET,
                "items[0].client_order_id",
                "string.pattern",
            ),
            ID_PATTERN,
        ),
    );
    add(
        "batch_replace new_client_order_id",
        Box::pin(async move {
            let mut item = replace_item(OrderKey::OrderId("ord_9".into()));
            item.new_client_order_id = Some(BAD_CID.into());
            done(
                o.batch_replace(vec![item], PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            want_at(
                "INVALID_CLIENT_ORDER_ID",
                format!("new_{CID_CHARSET}"),
                "items[0].new_client_order_id",
                "string.pattern",
            ),
            ID_PATTERN,
        ),
    );
    add(
        "cancel by client order ID",
        Box::pin(async move {
            done(
                o.cancel_by_client_order_id(BAD_CID, Some(PAIR), SubAccountScope::Default)
                    .await,
            )
        }),
        with_detail(
            want_at(
                "INVALID_CLIENT_ORDER_ID",
                CID_CHARSET,
                "client_order_id",
                "string.pattern",
            ),
            ID_PATTERN,
        ),
    );
    add(
        "batch_cancel key",
        Box::pin(async move {
            let item = BatchCancelItem {
                key: OrderKey::ClientOrderId(BAD_CID.into()),
                symbol_id: Some(1),
            };
            done(
                o.batch_cancel(vec![item], SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            want_at(
                "INVALID_CLIENT_ORDER_ID",
                CID_CHARSET,
                "items[0].client_order_id",
                "string.pattern",
            ),
            OPTIONAL_ID_PATTERN,
        ),
    );
    order_key_cases(o, &mut add);

    // Modify.
    add(
        "modify behavior label",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.behavior = Some("fast".into());
            done(o.modify(p).await)
        }),
        want(
            "INVALID_MODIFY_BEHAVIOR",
            "behavior must be amend_or_replace, amend_only, or replace_only",
        ),
    );
    add(
        "modify attached mark",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_attached_risk = Some(tp_mark());
            done(o.modify(p).await)
        }),
        want("TRIGGER_PRICE_SOURCE_UNSUPPORTED", mark_message),
    );
    // A batch replace item's mark-price leg is sent: the API rejects that
    // item alone (see batch_items_answered_per_item).

    // Cancel family.
    for timeout_sec in [5, 121] {
        add(
            &format!("cancel_all_after {timeout_sec}"),
            Box::pin(async move {
                done(
                    o.cancel_all_after_with(CancelAllAfterOpts {
                        timeout_sec,
                        ..Default::default()
                    })
                    .await,
                )
            }),
            with_detail(
                want_at(
                    "CANCEL_ALL_AFTER_TIMEOUT_INVALID",
                    format!(
                        "cancel_all_after timeout_sec must be 0 or between 10 and 120; received {timeout_sec}"
                    ),
                    "timeout_sec",
                    "cancel_all_after.timeout_range",
                ),
                "timeout_sec must be 0 or between 10 and 120",
            ),
        );
    }
    add(
        "cancel_all_after side label",
        Box::pin(async move {
            done(
                o.cancel_all_after_with(CancelAllAfterOpts {
                    timeout_sec: 30,
                    side: Some("long".into()),
                    ..Default::default()
                })
                .await,
            )
        }),
        want("INVALID_SIDE", "side must be buy or sell"),
    );
    add(
        "cancel_all side label",
        Box::pin(async move {
            done(
                o.cancel_all_with(CancelAllOpts {
                    side: Some("long".into()),
                    ..Default::default()
                })
                .await,
            )
        }),
        want("INVALID_SIDE", "side must be buy or sell"),
    );
    add(
        "cancel_all 101 markets",
        Box::pin(async move {
            done(
                o.cancel_all_with(CancelAllOpts {
                    symbol_ids: (1..=101).collect(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            want_at(
                "CANCEL_SCOPE_TOO_LARGE",
                "orders.cancel_all accepts at most 100 symbol_ids",
                "symbol_ids",
                "repeated.max_items",
            ),
            "must contain no more than 100 item(s)",
        ),
    );
    add(
        "triggers.cancel_all 101 markets",
        Box::pin(async move {
            done(
                t.cancel_all(CancelAllTriggersOpts {
                    symbol_ids: (1..=101).collect(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            want_at(
                "CANCEL_SCOPE_TOO_LARGE",
                "triggers.cancel_all accepts at most 100 symbol_ids",
                "symbol_ids",
                "repeated.max_items",
            ),
            "must contain no more than 100 item(s)",
        ),
    );
    add(
        "triggers.batch_cancel sub-account 0",
        Box::pin(async move {
            done(
                t.batch_cancel(vec!["trg_2".into()], SubAccountScope::Id(0), None)
                    .await,
            )
        }),
        want(
            "INVALID_ARGUMENT",
            "subaccount_id must be a non-zero ID, not 0",
        ),
    );

    // Triggers.
    let create = |name: &str, p: CreateTriggerParams, w: Want| {
        (
            name.to_owned(),
            Box::pin(async move { done(t.create(p).await) }) as Call<'a>,
            w,
        )
    };
    let mut triggers = Vec::new();
    let mut p = trigger(Trailing, Sell, Market);
    p.limit_price = Some(px("90"));
    triggers.push(create(
        "selling trailing_stop with a limit_price",
        p,
        want_at(
            "TRAILING_LIMIT_PRICE_BUY_ONLY",
            "limit_price is only valid for a buy trailing_stop (its maximum price)",
            TRAILING_LIMIT,
            "sell_unset",
        ),
    ));
    triggers.push(create(
        "selling trailing_stop with a limit child",
        trigger(Trailing, Sell, Limit),
        want(
            "TRAILING_CHILD_NOT_MARKET",
            "order_type=limit applies only to buy trailing_stop children",
        ),
    ));
    let mut p = trigger(Trailing, Buy, Market);
    p.limit_price = None;
    triggers.push(create(
        "buying trailing_stop without a limit_price",
        p,
        want_at(
            "TRIGGER_BUY_REQUIRES_LIMIT",
            "a buy trailing_stop requires limit_price: the maximum price its child pays",
            TRAILING_LIMIT,
            "buy_required",
        ),
    ));
    let mut p = trigger(Trailing, Buy, Market);
    p.limit_price = Some(px("0"));
    triggers.push(create(
        "buying trailing_stop with a limit_price of 0",
        p,
        want_at(
            "TRIGGER_BUY_REQUIRES_LIMIT",
            "a buy trailing_stop limit_price (its maximum price) must be positive",
            TRAILING_LIMIT,
            "buy_required",
        ),
    ));
    let mut p = trigger(Trailing, Buy, Market);
    p.activation_price = Some(px("120"));
    triggers.push(create(
        "buying trailing_stop limit below its activation",
        p,
        want_at(
            "BAD_PRICE",
            "a buy trailing_stop limit_price (its maximum price) must be at least its activation_price",
            TRAILING_LIMIT,
            "buy_at_least_activation",
        ),
    ));
    let mut p = trigger(Trailing, Sell, Market);
    p.max_slippage_bps = Some(10_001);
    triggers.push(create(
        "trailing_stop slippage bps 10001",
        p,
        want(
            "MAX_SLIPPAGE_INVALID",
            "max_slippage_bps must be between 1 and 9999",
        ),
    ));
    for (name, mut p, message) in [
        (
            "trailing_stop both slippages",
            trigger(Trailing, Sell, Market),
            "trailing_stop allows at most one of max_slippage_ticks or max_slippage_bps",
        ),
        (
            "market child both slippages",
            trigger(StopLoss, Sell, Market),
            "a market child allows at most one of max_slippage_ticks or max_slippage_bps",
        ),
        (
            "twap market both slippages",
            trigger(Twap, Sell, Market),
            "twap market_ioc allows at most one of max_slippage_ticks or max_slippage_bps",
        ),
    ] {
        p.max_slippage_ticks = Some(1);
        p.max_slippage_bps = Some(1);
        triggers.push(create(name, p, want("SLIPPAGE_BOUNDS_CONFLICT", message)));
    }
    let mut p = trigger(Twap, Sell, Limit);
    p.max_slippage_bps = Some(10);
    triggers.push(create(
        "twap limit with slippage",
        p,
        want(
            "LIMIT_CHILD_SLIPPAGE_SET",
            "max_slippage_ticks and max_slippage_bps apply only to market children or trailing_stop",
        ),
    ));
    let mut p = trigger(StopLoss, Sell, Market);
    p.trigger_price_source = Some("mark".into());
    triggers.push(create(
        "trigger mark",
        p,
        want(
            "TRIGGER_PRICE_SOURCE_UNSUPPORTED",
            "trigger_price_source mark is not supported: spot markets have no mark price",
        ),
    ));
    let mut p = trigger(StopLoss, Sell, Market);
    p.trigger_price_source = Some("oracle".into());
    triggers.push(create(
        "trigger price source label",
        p,
        want(
            "TRIGGER_PRICE_SOURCE_UNSUPPORTED",
            "trigger_price_source must be last or index",
        ),
    ));
    let mut p = trigger(StopLoss, Sell, Market);
    p.self_trade_prevention_mode = Some("decrease".into());
    triggers.push(create(
        "trigger stp label",
        p,
        with_detail(
            want_at(
                "INVALID_STP_MODE",
                "self_trade_prevention_mode must be expire_taker, expire_maker, expire_both, or decrement",
                "trigger.self_trade_prevention_mode",
                "enum.defined_only",
            ),
            "value must be one of the defined enum values",
        ),
    ));
    for (name, p, tif, message) in [
        (
            "stop gtd",
            trigger(StopLoss, Sell, Limit),
            CreateTimeInForce::Gtd,
            "time_in_force=Gtd is not valid for trigger child orders",
        ),
        (
            "pov gtc",
            trigger(Pov, Sell, Limit),
            CreateTimeInForce::Gtc,
            "time_in_force must be Ioc for pov slices",
        ),
        (
            "ladder ioc",
            trigger(Ladder, Sell, Limit),
            CreateTimeInForce::Ioc,
            "time_in_force must be Gtc for ladder or twap limit slices",
        ),
        (
            "trailing fok",
            trigger(Trailing, Sell, Market),
            CreateTimeInForce::Fok,
            "time_in_force=Fok applies only to stop_loss or take_profit limit children",
        ),
        (
            "market child gtc",
            trigger(StopLoss, Sell, Market),
            CreateTimeInForce::Gtc,
            "time_in_force=Gtc applies only to limit children; a market or trailing_stop child executes IOC",
        ),
    ] {
        let mut p = p;
        p.time_in_force = Some(tif);
        triggers.push(create(name, p, want("INVALID_TIME_IN_FORCE", message)));
    }
    for (name, p, tif, message) in [
        (
            "trailing post_only",
            trigger(Trailing, Sell, Market),
            None,
            "post_only applies only to limit GTC stops or ladder",
        ),
        (
            "market child post_only",
            trigger(StopLoss, Sell, Market),
            None,
            "post_only is only valid for limit GTC executions",
        ),
        (
            "ioc child post_only",
            trigger(StopLoss, Sell, Limit),
            Some(CreateTimeInForce::Ioc),
            "post_only is only valid for limit GTC executions",
        ),
    ] {
        let mut p = p;
        p.post_only = true;
        p.time_in_force = tif;
        triggers.push(create(name, p, want("INVALID_ORDER_FLAGS", message)));
    }
    cases.extend(triggers);

    let create_oco = |name: &str, p: CreateOcoParams, w: Want| {
        (
            name.to_owned(),
            Box::pin(async move { done(t.create_oco(p).await) }) as Call<'a>,
            w,
        )
    };
    let mut p = oco();
    p.qty = zero_qty(QuantityDomain::OrderBase, 8);
    cases.push(create_oco(
        "oco qty 0",
        p,
        with_detail(
            want_at(
                "TRIGGER_QTY_INVALID",
                "qty must be positive",
                "oco.qty_scaled",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    ));
    let mut p = oco();
    p.self_trade_prevention_mode = Some("decrement".into());
    cases.push(create_oco(
        "oco decrement",
        p,
        want(
            "STP_MODE_NOT_ALLOWED",
            "self_trade_prevention_mode of an OCO must be expire_taker, expire_maker or expire_both; decrement is not supported on an OCO",
        ),
    ));
    let mut p = oco();
    p.self_trade_prevention_mode = Some("decrease".into());
    cases.push(create_oco(
        "oco stp label",
        p,
        with_detail(
            want_at(
                "INVALID_STP_MODE",
                "self_trade_prevention_mode must be expire_taker, expire_maker, expire_both, or decrement",
                "oco.self_trade_prevention_mode",
                "enum.defined_only",
            ),
            "value must be one of the defined enum values",
        ),
    ));
    let mut p = oco();
    p.take_profit.trigger_price_source = Some("mark".into());
    cases.push(create_oco(
        "oco leg mark",
        p,
        want(
            "TRIGGER_PRICE_SOURCE_UNSUPPORTED",
            "take_profit trigger_price_source mark is not supported on an OCO: spot markets have no mark price; use last or index",
        ),
    ));
    let mut p = oco();
    p.stop_loss.trigger_price_source = Some("oracle".into());
    cases.push(create_oco(
        "oco leg price source label",
        p,
        want(
            "TRIGGER_PRICE_SOURCE_UNSUPPORTED",
            "stop_loss trigger_price_source must be last or index",
        ),
    ));
    cases.push((
        "triggers.modify both slippages".into(),
        Box::pin(async move {
            let mut p = modify_trigger();
            p.max_slippage_ticks = Some(1);
            p.max_slippage_bps = Some(1);
            done(t.modify(p).await)
        }),
        want(
            "SLIPPAGE_BOUNDS_CONFLICT",
            "modify allows at most one max slippage representation",
        ),
    ));
    cases
}

/// A call naming the market [`UNLISTED`] on every order and trigger path
/// that takes a market name.
fn unlisted_calls<'a>(client: &'a Client) -> Vec<(&'static str, Call<'a>)> {
    use CreateOrderType::Market;
    use CreateSide::{Buy, Sell};
    use CreateTriggerType::StopLoss;
    let o = &client.orders;
    let t = &client.triggers;
    let mut calls: Vec<(&'static str, Call<'a>)> = Vec::new();
    let mut add = |name: &'static str, call: Call<'a>| calls.push((name, call));
    let mut order = limit(Buy, None);
    order.symbol = UNLISTED.into();
    let create = order.clone();
    add(
        "orders.create unlisted",
        Box::pin(async move { done(o.create(create).await) }),
    );
    let previewed = preview(&order);
    add(
        "orders.preview unlisted",
        Box::pin(async move { done(o.preview(previewed).await) }),
    );
    add(
        "orders.batch_create unlisted",
        Box::pin(async move {
            done(
                o.batch_create(vec![order], SubAccountScope::Default, None)
                    .await,
            )
        }),
    );
    add(
        "modify unlisted",
        Box::pin(async move {
            done(
                o.modify(ModifyOrderParams {
                    symbol: UNLISTED.into(),
                    ..modify(OrderKey::OrderId("ord_9".into()))
                })
                .await,
            )
        }),
    );
    add(
        "batch_replace unlisted",
        Box::pin(async move {
            let item = replace_item(OrderKey::OrderId("ord_9".into()));
            done(
                o.batch_replace(vec![item], UNLISTED, SubAccountScope::Default, None)
                    .await,
            )
        }),
    );
    add(
        "cancel unlisted",
        Box::pin(async move {
            done(
                o.cancel_with(CancelOrderParams {
                    key: OrderKey::OrderId("ord_9".into()),
                    symbol: Some(UNLISTED.into()),
                    symbol_id: None,
                    subaccount_id: SubAccountScope::Default,
                })
                .await,
            )
        }),
    );
    add(
        "cancel_all unlisted",
        Box::pin(async move {
            done(
                o.cancel_all_with(CancelAllOpts {
                    symbol: Some(UNLISTED.into()),
                    ..Default::default()
                })
                .await,
            )
        }),
    );
    add(
        "cancel_all_after unlisted",
        Box::pin(async move {
            done(
                o.cancel_all_after_with(CancelAllAfterOpts {
                    timeout_sec: 30,
                    symbol: Some(UNLISTED.into()),
                    ..Default::default()
                })
                .await,
            )
        }),
    );
    add(
        "orders.list_history unlisted",
        Box::pin(async move {
            done(
                o.list_history_with(ListOrderHistoryOpts {
                    symbol: Some(UNLISTED.into()),
                    ..Default::default()
                })
                .await,
            )
        }),
    );
    add(
        "trades.list unlisted",
        Box::pin(async move {
            done(
                client
                    .trades
                    .list_with(ListUserTradesOpts {
                        symbol: Some(UNLISTED.into()),
                        ..Default::default()
                    })
                    .await,
            )
        }),
    );
    add(
        "triggers.create unlisted",
        Box::pin(async move {
            let mut p = trigger(StopLoss, Sell, Market);
            p.symbol = UNLISTED.into();
            done(t.create(p).await)
        }),
    );
    add(
        "triggers.create_oco unlisted",
        Box::pin(async move {
            let mut p = oco();
            p.symbol = UNLISTED.into();
            done(t.create_oco(p).await)
        }),
    );
    add(
        "triggers.modify unlisted",
        Box::pin(async move {
            let mut p = modify_trigger();
            p.symbol = Some(UNLISTED.into());
            done(t.modify(p).await)
        }),
    );
    add(
        "triggers.cancel_all unlisted",
        Box::pin(async move {
            done(
                t.cancel_all(CancelAllTriggersOpts {
                    symbol: Some(UNLISTED.into()),
                    ..Default::default()
                })
                .await,
            )
        }),
    );
    add(
        "triggers.list unlisted",
        Box::pin(async move {
            done(
                t.list_with(ListTriggersOpts {
                    symbol: Some(UNLISTED.into()),
                    ..Default::default()
                })
                .await,
            )
        }),
    );
    calls
}

/// The cases whose batch create item is sent: the API answers that item's
/// mistake on the item alone, with its code and, when it names a field, the
/// violation, and admits the others. Every other case's batch create is
/// refused before sending, named under the item.
fn answered_per_item(name: &str) -> bool {
    const SENT: &[&str] = &[
        "attached limit child without limit_price",
        "attached selling trailing_stop with a limit",
        "attached stop_loss mark",
        "attached stop_loss without trigger_price",
        "attached take_profit mark",
        "attached take_profit without trigger_price",
        "allow_borrow with attached risk",
        "attached trailing_stop mark",
        "client_order_id charset",
        "client_order_id length",
        "gtd beyond 30 days",
        "gtd expired",
        "gtd without expire_at",
        "market buy slippage bps 10001",
        "market sell slippage bps 10000",
        "market slippage bps 0",
        "market slippage ticks 0",
        "max_quote_debit 0",
        "max_quote_debit on a FOK buy",
        "max_quote_debit on a GTC buy",
        "max_quote_debit on a sell",
        "no price and max_quote_debit on a GTC order",
        "no price and no GTD expiry",
        "no size",
        "no size and a zero slippage",
        "oco shape and a mark source",
        "oco without a stop leg",
        "oco without a take_profit",
        "peg on market",
        "peg with attached_risk",
        "peg with quote sizing",
        "qty 0",
        "quote_proceeds 0",
        "quote_proceeds on a GTC sell",
        "quote_proceeds on a buy",
        "zero max_quote_debit on a sell",
    ];
    // The order check's cases and their pairs of mistakes: a single create
    // or preview refuses them before sending, in the order check's
    // precedence, and a batch create item sends them for the API to answer
    // on the item.
    const ORDER_CHECK_SENT: &[&str] = &[
        "a mark source and a maximum on a buy",
        "a sell's base fee",
        "a sell's slippage cap of 10000 and a take_profit trigger price of 0",
        "a sell's slippage cap of 10000 and no size",
        "a take_profit child price of 0 and a mark source",
        "a trailing cap of 0 and a maximum on a buy",
        "a trailing cap of 10000 and a take_profit trigger price of 0",
        "a trailing distance of 0, a mark source and no maximum on a sell",
        "a trailing maximum below its activation price and no size",
        "a trg: client_order_id and a limit price of 0",
        "a trg: client_order_id and a sell's base fee",
        "a trg: client_order_id and no size",
        "allow_borrow with attached risk and a limit IOC price of 0",
        "allow_borrow with attached risk and a take_profit trigger price of 0",
        "allow_borrow with attached risk and no size",
        "allow_borrow with attached risk and the oco shape",
        "attached stop_loss limit child price 0",
        "attached stop_loss trigger_price 0",
        "attached trailing_stop cap bps 0",
        "attached trailing_stop cap bps 10000",
        "attached trailing_stop cap bps 10001",
        "attached trailing_stop cap ticks 0",
        "attached trailing_stop distance bps 10001",
        "attached trailing_stop distance ticks 0",
        "attached trailing_stop without a distance",
        "max_quote_debit on a GTC order and a peg",
        "max_quote_debit on a GTC sell",
        "max_quote_debit on a sell and a bad client_order_id",
        "no size and a bad client_order_id",
        "no size and a limit price of 0",
        "no size and a zero slippage on a sell",
        "oco shape and a take_profit trigger price of 0",
        "quote_proceeds on a buy and a limit IOC price of 0",
        "quote_proceeds on a buy with attached risk",
        "quote_proceeds with attached risk",
        "quote_proceeds with attached risk and a take_profit trigger price of 0",
    ];
    SENT.contains(&name)
        || ORDER_CHECK_SENT.contains(&name)
        || name.starts_with("limit price 0 ")
        || name.starts_with("limit without price ")
}

/// Whether exactly one more request than `before` reached the server, a
/// batch create, as the item of a case [`answered_per_item`] names must be
/// sent.
fn sent_one_batch_create(seen: &Mutex<Vec<String>>, before: usize) -> bool {
    let seen = seen.lock().unwrap();
    seen.len() == before + 1 && seen[before] == "/orders.v1.OrdersService/BatchCreateOrders"
}

/// How `result` differs from the refusal `want` describes, if it does.
fn mismatch(result: Result<(), Error>, want: &Want) -> Option<String> {
    let err = match result {
        Ok(()) => return Some("accepted".into()),
        Err(err) => err,
    };
    let Error::Api {
        message,
        code,
        metadata,
        violations,
        answer,
    } = &err
    else {
        return Some(format!("not Error::Api: {err:?}"));
    };
    let violations: Vec<_> = violations
        .iter()
        .map(|v| (v.field_path.clone(), v.rule_id.clone(), v.message.clone()))
        .collect();
    let wanted: Vec<_> = want
        .violation
        .iter()
        .map(|(path, rule)| {
            let message = want.detail.as_ref().unwrap_or(&want.message);
            (path.clone(), (*rule).to_owned(), message.clone())
        })
        .collect();
    if code != want.code
        || *message != want.message
        || violations != wanted
        || !metadata.is_empty()
        || answer.is_some()
    {
        return Some(format!(
            "got {code} {message:?} {violations:?}; want {} {:?} {wanted:?}",
            want.code, want.message
        ));
    }
    if err.auth_error_code() != Some(want.code) {
        return Some(format!("auth_error_code {:?}", err.auth_error_code()));
    }
    if err.is_retryable() || err.mutation_outcome_unknown() || err.retry_after().is_some() {
        return Some("retryable or an unknown outcome".into());
    }
    None
}

#[tokio::test]
async fn order_and_trigger_refusals_carry_the_contract_code_before_sending() {
    let (client, seen, _http) = client().await;
    let mut failures = Vec::new();
    let mut expected_sent = 0;
    for (name, params, want) in create_cases() {
        let before = seen.lock().unwrap().len();
        let item = in_item(&want, 0);
        for (path, result, want) in [
            (
                "create",
                done(client.orders.create(params.clone()).await),
                &want,
            ),
            (
                "preview",
                done(client.orders.preview(preview(&params)).await),
                &want,
            ),
            (
                "batch_create",
                done(
                    client
                        .orders
                        .batch_create(vec![params.clone()], SubAccountScope::Default, None)
                        .await,
                ),
                &item,
            ),
        ] {
            if path == "batch_create" && answered_per_item(&name) {
                continue;
            }
            if let Some(why) = mismatch(result, want) {
                failures.push(format!("{path} {name}: {why}"));
            }
        }
        if answered_per_item(&name) {
            expected_sent += 1;
            if !sent_one_batch_create(&seen, before) {
                failures.push(format!("batch_create {}: not sent", name));
            }
        }
    }
    for (name, call, want) in other_cases(&client) {
        if let Some(why) = mismatch(call.await, &want) {
            failures.push(format!("{name}: {why}"));
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.len() == expected_sent,
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}

/// A modify's or batch replace item's new client order ID that is too long
/// or breaks the pattern is refused as request validation answers it:
/// `ERROR_CODE_INVALID_CLIENT_ORDER_ID` with the violation
/// `new_client_order_id`, or `items[i].new_client_order_id`, under
/// `string.max_len` (counted in characters, checked first) or
/// `string.pattern`, in protovalidate's words. The refusal keeps the SDK's
/// sentence. Nothing is sent.
#[tokio::test]
async fn a_bad_new_client_order_id_carries_the_api_violation() {
    let (client, seen, _http) = client().await;
    let o = &client.orders;
    let new_length = format!("new_{CID_LENGTH}");
    let new_charset = format!("new_{CID_CHARSET}");
    // Trimmed before it is checked, as before it is sent.
    let cases = [
        ("x".repeat(37), "string.max_len", &new_length, CID_TOO_LONG),
        (
            format!(" {} ", "x".repeat(37)),
            "string.max_len",
            &new_length,
            CID_TOO_LONG,
        ),
        // Too long and outside the pattern: the length answers first.
        (
            format!("{}!", "x".repeat(36)),
            "string.max_len",
            &new_length,
            CID_TOO_LONG,
        ),
        (
            "bad id".to_owned(),
            "string.pattern",
            &new_charset,
            ID_PATTERN,
        ),
        ("id!".to_owned(), "string.pattern", &new_charset, ID_PATTERN),
        // 36 characters, over 36 bytes: only the pattern breaks, though the
        // SDK's sentence counts bytes.
        ("é".repeat(36), "string.pattern", &new_length, ID_PATTERN),
    ];
    let mut failures = Vec::new();
    for (id, rule_id, message, detail) in &cases {
        let mut p = modify(OrderKey::OrderId("ord_9".into()));
        p.new_client_order_id = Some(id.clone());
        let want = with_detail(
            want_at(
                "INVALID_CLIENT_ORDER_ID",
                message.as_str(),
                "new_client_order_id",
                rule_id,
            ),
            detail,
        );
        if let Some(why) = mismatch(done(o.modify(p).await), &want) {
            failures.push(format!("modify {id:?}: {why}"));
        }

        let mut second = replace_item(OrderKey::OrderId("ord_8".into()));
        second.new_client_order_id = Some(id.clone());
        let items = vec![replace_item(OrderKey::OrderId("ord_9".into())), second];
        let want = with_detail(
            want_at(
                "INVALID_CLIENT_ORDER_ID",
                message.as_str(),
                "items[1].new_client_order_id",
                rule_id,
            ),
            detail,
        );
        let result = done(
            o.batch_replace(items, PAIR, SubAccountScope::Default, None)
                .await,
        );
        if let Some(why) = mismatch(result, &want) {
            failures.push(format!("batch_replace {id:?}: {why}"));
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{}\nsent: {sent:?}",
        failures.join("\n")
    );
}

/// A maximum price of 0 is no maximum on the wire, which a trailing stop that
/// sells may send: neither a SELL trailing stop trigger nor a BUY order's
/// attached trailing stop is refused `TRAILING_LIMIT_PRICE_BUY_ONLY` for it.
#[tokio::test]
async fn a_zero_maximum_on_a_selling_trailing_stop_is_sent() {
    let (client, seen, _http) = client().await;
    let mut p = trigger(
        CreateTriggerType::TrailingStop,
        CreateSide::Sell,
        CreateOrderType::Market,
    );
    p.limit_price = Some(px("0"));
    let trigger_result = client.triggers.create(p).await;
    let mut p = limit(CreateSide::Buy, None);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(
            TrailingStop::new(TrailingDistance::Bps(100)).with_limit_price(px("0")),
        ),
        ..Default::default()
    });
    let order_result = client.orders.create(p).await;
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "/triggers.v1.TriggersService/CreateTrigger",
            "/orders.v1.OrdersService/CreateOrder",
        ],
        "trigger {trigger_result:?}; order {order_result:?}"
    );
}

/// A ladder's size distribution the contract refuses (an exponential ratio
/// out of range, custom weights that do not total 10000) answers the
/// server's generic validation error, so it stays an uncoded
/// [`Error::Validation`] that names its field, and nothing is sent.
#[tokio::test]
async fn a_ladder_distribution_the_contract_refuses_stays_uncoded_and_names_its_field() {
    use polyester::models::LadderSizeDistribution;
    let (client, seen, _http) = client().await;
    for (distribution, field) in [
        (
            LadderSizeDistribution::Exponential { ratio_bps: 10_000 },
            "ladder ratio_bps ",
        ),
        (
            LadderSizeDistribution::Custom {
                weights_bps: vec![2_000; 4],
            },
            "ladder weights_bps ",
        ),
    ] {
        let mut p = trigger(
            CreateTriggerType::Ladder,
            CreateSide::Sell,
            CreateOrderType::Limit,
        );
        p.ladder_distribution = Some(distribution);
        let err = client.triggers.create(p).await.unwrap_err();
        assert!(
            matches!(&err, Error::Validation(message) if message.starts_with(field)),
            "{err:?}"
        );
    }
    assert!(seen.lock().unwrap().is_empty());
}

/// A market name the catalogs do not list is refused before sending on every
/// order and trigger path. It carries `ERROR_CODE_UNKNOWN_SYMBOL` only once
/// a loaded spot catalog lists pairs, so the lookup could tell; with no
/// catalog loaded the name may be a market the client has not loaded, and
/// the refusal stays an uncoded [`Error::Validation`] with the same message.
#[tokio::test]
async fn an_unlisted_symbol_is_coded_only_once_the_catalog_lists_pairs() {
    let mut failures = Vec::new();
    for listed in [true, false] {
        let (client, seen, _http) = client_with(listed).await;
        for (name, call) in unlisted_calls(&client) {
            let result = call.await;
            // A batch create item's market is the item's: its refusal names
            // the item. A batch replace's market is the whole batch's.
            let wanted = if name == "orders.batch_create unlisted" {
                format!("items[0]: {UNKNOWN_SYMBOL_MSG}")
            } else {
                UNKNOWN_SYMBOL_MSG.to_owned()
            };
            let why = if listed {
                mismatch(result, &want("UNKNOWN_SYMBOL", wanted))
            } else {
                match result {
                    Err(Error::Validation(message)) if message == wanted => None,
                    other => Some(format!("want the uncoded refusal, got {other:?}")),
                }
            };
            if let Some(why) = why {
                failures.push(format!("listed={listed} {name}: {why}"));
            }
        }
        let sent = seen.lock().unwrap().clone();
        if !sent.is_empty() {
            failures.push(format!("listed={listed}: sent {sent:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} case(s) differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// A market order takes no price, whatever its value: one given a price is
/// refused as set, before the price is read, with an uncoded
/// [`Error::Validation`]. It never reads as a limit price refusal
/// (`ERROR_CODE_BAD_PRICE` on `order.limit_*`), even for a zero price or one
/// bound to another market.
#[tokio::test]
async fn a_market_order_with_a_price_is_refused_before_its_price_is_read() {
    const REFUSAL: &str = "price is not valid for market orders; use market_client_ref_price for a reservation reference";
    let (client, seen, _http) = client().await;
    let mut failures = Vec::new();
    for (form, price) in [
        ("a price", px("100")),
        ("zero", px("0")),
        (
            "another market's price",
            Price::from_decimal_str("100", Some("ETH-USDT".into())).unwrap(),
        ),
    ] {
        for side in [CreateSide::Buy, CreateSide::Sell] {
            let mut p = market(side);
            p.price = Some(price.clone());
            for (path, result) in [
                ("create", done(client.orders.create(p.clone()).await)),
                ("preview", done(client.orders.preview(preview(&p)).await)),
                (
                    "batch_create",
                    done(
                        client
                            .orders
                            .batch_create(vec![p.clone()], SubAccountScope::Default, None)
                            .await,
                    ),
                ),
            ] {
                // A batch create item's refusal names the item.
                let wanted = if path == "batch_create" {
                    format!("items[0]: {REFUSAL}")
                } else {
                    REFUSAL.to_owned()
                };
                match result {
                    Err(Error::Validation(message)) if message == wanted => {}
                    other => failures.push(format!("{path} {side:?} {form}: {other:?}")),
                }
            }
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{}\nsent: {sent:?}",
        failures.join("\n")
    );
}

/// A size of zero that also carries another scale than the pair's is
/// refused for the mismatch, uncoded, on every order and trigger path: only a
/// size whose own scale fits is refused for not being positive, with its
/// code.
#[tokio::test]
async fn a_zero_size_at_another_scale_keeps_the_uncoded_mismatch_refusal() {
    use CreateOrderType::Market;
    use CreateSide::{Buy, Sell};
    let (client, seen, _http) = client().await;
    // The pair's base scale is 8 and its quote scale 6.
    let base_at_6 = zero_qty(QuantityDomain::OrderBase, 6);
    let quote_at_8 = zero_qty(QuantityDomain::OrderQuote, 8);
    let mut cases: Vec<(&str, Call<'_>, &str)> = Vec::new();
    let mut order = limit(Buy, None);
    order.quantity = Some(base_at_6.clone());
    cases.push((
        "orders.create quantity",
        Box::pin(async { done(client.orders.create(order).await) }),
        "quantity scale mismatch: value scale is 6, destination is 8",
    ));
    let mut debit = market(Buy);
    debit.quantity = None;
    debit.max_quote_debit_scaled = Some(quote_at_8.clone());
    cases.push((
        "orders.create max_quote_debit_scaled",
        Box::pin(async { done(client.orders.create(debit).await) }),
        "quantity scale mismatch: value scale is 8, destination is 6",
    ));
    let mut proceeds = market(Sell);
    proceeds.quantity = None;
    proceeds.quote_proceeds_scaled = Some(quote_at_8);
    cases.push((
        "orders.create quote_proceeds_scaled",
        Box::pin(async { done(client.orders.create(proceeds).await) }),
        "quantity scale mismatch: value scale is 8, destination is 6",
    ));
    // A zero quote amount with no scale, and one for a pair with no quote
    // scale, are refused for that, not for being zero.
    let mut unscaled = market(Sell);
    unscaled.quantity = None;
    unscaled.quote_proceeds_scaled =
        Some(Quantity::from_scaled(0, None, QuantityDomain::OrderQuote, None, None).unwrap());
    cases.push((
        "orders.create quote_proceeds_scaled without a scale",
        Box::pin(async { done(client.orders.create(unscaled).await) }),
        "quote amount scale is required; use Quantity::from_quote_scaled/from_quote_decimal",
    ));
    let mut no_quote_scale = CreateOrderParams::new(NO_QUOTE_SCALE_PAIR, Sell, Market);
    no_quote_scale.quote_proceeds_scaled =
        Some(Quantity::from_quote_scaled(0, 6, None, None).unwrap());
    cases.push((
        "orders.create quote_proceeds_scaled on a pair with no quote scale",
        Box::pin(async { done(client.orders.create(no_quote_scale).await) }),
        "quote quantity scale for \"SOL-USDT\" is unavailable; await client.wait_for_catalogs() before sizing an order by a quote amount",
    ));
    let mut stop = trigger(CreateTriggerType::StopLoss, Sell, Market);
    stop.qty = base_at_6.clone();
    cases.push((
        "triggers.create qty",
        Box::pin(async { done(client.triggers.create(stop).await) }),
        "quantity scale mismatch: value scale is 6, destination is 8",
    ));
    let mut oco = oco();
    oco.qty = base_at_6;
    cases.push((
        "triggers.create_oco qty",
        Box::pin(async { done(client.triggers.create_oco(oco).await) }),
        "quantity scale mismatch: value scale is 6, destination is 8",
    ));
    let mut failures = Vec::new();
    for (name, call, message) in cases {
        match call.await {
            Err(Error::Validation(got)) if got == message => {}
            other => failures.push(format!("{name}: {other:?}")),
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{}\nsent: {sent:?}",
        failures.join("\n")
    );
}

/// A batch create item refused before sending names its field under the
/// item's index, `items[i].`, where a single create names it `order.`: the
/// form the contract's `FieldViolation` gives a batch item's field when the
/// whole request is refused. Code and message are a single create's.
#[tokio::test]
async fn a_batch_create_item_refusal_names_the_item_by_its_index() {
    let (client, seen, _http) = client().await;
    let mut failures = Vec::new();
    let cases = create_cases().into_iter().chain(
        schema_create_cases()
            .into_iter()
            .map(|c| (c.name, c.params, c.want)),
    );
    let mut expected_sent = 0;
    for (name, params, want) in cases {
        let items = vec![limit(CreateSide::Buy, None), params];
        let before = seen.lock().unwrap().len();
        let result = done(
            client
                .orders
                .batch_create(items, SubAccountScope::Default, None)
                .await,
        );
        if answered_per_item(&name) {
            expected_sent += 1;
            if !sent_one_batch_create(&seen, before) {
                failures.push(format!("{name}: not sent"));
            }
        } else if let Some(why) = mismatch(result, &in_item(&want, 1)) {
            failures.push(format!("{name}: {why}"));
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.len() == expected_sent,
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}

/// Order keys of modify, batch replace, cancel and batch cancel that name no
/// order, with the contract's codes for them. An order ID that is 0 or does
/// not decode is `ERROR_CODE_INVALID_ORDER_ID` ("The order identifier ... is
/// not valid"), with no violation. A client order ID that is blank, too long
/// or has a character outside the rule is `ERROR_CODE_INVALID_CLIENT_ORDER_ID`
/// with the violation the server gives on that path: `string.min_len`,
/// `string.max_len` (counted in characters) or `string.pattern`; a batch
/// cancel item's blank ID, which no field rule covers, its
/// `batch_cancel_item.key_required` rule.
fn order_key_cases<'a>(
    o: &'a polyester::services::OrdersService,
    add: &mut impl FnMut(&str, Call<'a>, Want),
) {
    let long_chars = "é".repeat(20);
    let order_id_cases: [(&str, &str); 4] = [
        // "ord_1" is 0: "1" is 0 in base58.
        ("ord_1", ZERO_ORDER_ID),
        (
            "",
            "order_id must be a public ID with the ord_ prefix, not empty",
        ),
        (
            "9",
            "order_id must be a public ID with the ord_ prefix, as REST writes it: ord_ and the base58 ID",
        ),
        (
            "ord_19",
            "order_id must be a public ID in canonical form: ord_ and base58 digits, without a leading 1 or whitespace",
        ),
    ];
    for (raw, message) in order_id_cases {
        add(
            &format!("modify order_id {raw:?}"),
            Box::pin(async move { done(o.modify(modify(OrderKey::OrderId(raw.into()))).await) }),
            want("INVALID_ORDER_ID", message),
        );
        add(
            &format!("batch_replace order_id {raw:?}"),
            Box::pin(async move {
                let items = vec![
                    replace_item(OrderKey::OrderId("ord_9".into())),
                    replace_item(OrderKey::OrderId(raw.into())),
                ];
                done(
                    o.batch_replace(items, PAIR, SubAccountScope::Default, None)
                        .await,
                )
            }),
            want("INVALID_ORDER_ID", format!("items[1]: {message}")),
        );
        add(
            &format!("cancel_by_order_id {raw:?}"),
            Box::pin(
                async move { done(o.cancel_by_order_id(raw, SubAccountScope::Default).await) },
            ),
            want("INVALID_ORDER_ID", message),
        );
        add(
            &format!("cancel_with order_id {raw:?}"),
            Box::pin(async move {
                done(
                    o.cancel_with(CancelOrderParams {
                        key: OrderKey::OrderId(raw.into()),
                        symbol: None,
                        symbol_id: Some(1),
                        subaccount_id: SubAccountScope::Default,
                    })
                    .await,
                )
            }),
            want("INVALID_ORDER_ID", message),
        );
        add(
            &format!("batch_cancel order_id {raw:?}"),
            Box::pin(async move {
                let items = vec![
                    BatchCancelItem {
                        key: OrderKey::OrderId("ord_9".into()),
                        symbol_id: Some(1),
                    },
                    BatchCancelItem {
                        key: OrderKey::OrderId(raw.into()),
                        symbol_id: Some(1),
                    },
                ];
                done(o.batch_cancel(items, SubAccountScope::Default, None).await)
            }),
            want("INVALID_ORDER_ID", format!("items[1]: {message}")),
        );
    }

    // (client order ID, message, field rule).
    let cid_cases = [
        (" ".to_owned(), BLANK_CID, "string.min_len"),
        ("x".repeat(37), CID_LENGTH, "string.max_len"),
        // 20 two-byte characters: more than 36 bytes, but 20 characters,
        // which the rule counts; the characters break the pattern.
        (long_chars, CID_LENGTH, "string.pattern"),
    ];
    for (cid, message, rule_id) in cid_cases {
        let blank = cid.trim().is_empty();
        let detail = id_detail(rule_id, CID_TOO_LONG, ID_PATTERN);
        // A cancel's blank key names no order: the request's own
        // `cancel_order.key_required` rule, which runs first.
        let cancel_want = |message: &'static str, rule_id: &'static str| {
            if blank {
                with_detail(
                    want_at(
                        "INVALID_CLIENT_ORDER_ID",
                        message,
                        "",
                        "cancel_order.key_required",
                    ),
                    "exactly one of order_id or client_order_id must be set",
                )
            } else {
                with_detail(
                    want_at(
                        "INVALID_CLIENT_ORDER_ID",
                        message,
                        "client_order_id",
                        rule_id,
                    ),
                    detail,
                )
            }
        };
        let (a, b, c, d, e) = (cid.clone(), cid.clone(), cid.clone(), cid.clone(), cid);
        add(
            &format!("modify client_order_id {a:?}"),
            Box::pin(async move { done(o.modify(modify(OrderKey::ClientOrderId(a))).await) }),
            with_detail(
                want_at(
                    "INVALID_CLIENT_ORDER_ID",
                    message,
                    "client_order_id",
                    rule_id,
                ),
                detail,
            ),
        );
        add(
            &format!("batch_replace client_order_id {b:?}"),
            Box::pin(async move {
                let items = vec![
                    replace_item(OrderKey::OrderId("ord_9".into())),
                    replace_item(OrderKey::ClientOrderId(b)),
                ];
                done(
                    o.batch_replace(items, PAIR, SubAccountScope::Default, None)
                        .await,
                )
            }),
            with_detail(
                want_at(
                    "INVALID_CLIENT_ORDER_ID",
                    message,
                    "items[1].client_order_id",
                    rule_id,
                ),
                detail,
            ),
        );
        add(
            &format!("cancel_by_client_order_id {c:?}"),
            Box::pin(async move {
                done(
                    o.cancel_by_client_order_id(&c, None, SubAccountScope::Default)
                        .await,
                )
            }),
            cancel_want(message, rule_id),
        );
        add(
            &format!("raw cancel client_order_id {d:?}"),
            Box::pin(async move {
                done(
                    o.cancel(CancelOrderRequest {
                        key: Some(cancel_order_request::Key::ClientOrderId(d)),
                        ..Default::default()
                    })
                    .await,
                )
            }),
            cancel_want(message, rule_id),
        );
        // The item's ID may be empty: its pattern allows it.
        let (path, rule_id, detail) = if blank {
            (
                "items[1]",
                "batch_cancel_item.key_required",
                "exactly one of order_id or client_order_id must be set",
            )
        } else {
            (
                "items[1].client_order_id",
                rule_id,
                id_detail(rule_id, CID_TOO_LONG, OPTIONAL_ID_PATTERN),
            )
        };
        add(
            &format!("batch_cancel client_order_id {e:?}"),
            Box::pin(async move {
                let items = vec![
                    BatchCancelItem {
                        key: OrderKey::OrderId("ord_9".into()),
                        symbol_id: Some(1),
                    },
                    BatchCancelItem {
                        key: OrderKey::ClientOrderId(e),
                        symbol_id: Some(1),
                    },
                ];
                done(o.batch_cancel(items, SubAccountScope::Default, None).await)
            }),
            with_detail(
                want_at("INVALID_CLIENT_ORDER_ID", message, path, rule_id),
                detail,
            ),
        );
    }
}

/// The API's text for an identifier's string rule `rule_id`.
fn id_detail(rule_id: &str, too_long: &'static str, pattern: &'static str) -> &'static str {
    match rule_id {
        "string.min_len" => AT_LEAST_ONE_CHARACTER,
        "string.max_len" => too_long,
        _ => pattern,
    }
}

const REQUEST_ID_CHARSET: &str =
    "request_id contains invalid characters; allowed: A-Z a-z 0-9 . _ : / -";
const REQUEST_ID_LENGTH: &str = "request_id must be 1 to 64 characters";
const ZERO_ORDER_ID: &str = "order_id must be a non-zero ID, not ord_1 (0)";
const ZERO_TRIGGER_ID: &str = "trigger_id must be a non-zero ID, not trg_1 (0)";
const BLANK_CID: &str = "client_order_id is required and must remain stable across retries";
const OCO_SHAPE: &str =
    "attached_risk oco=true requires take_profit plus exactly one of stop_loss or trailing_stop";
const OCO_RULE: &str = "risk_policy.oco_requires_tp_and_one_stop";
const NO_ATTACHED_RISK: &str = "quote_proceeds_scaled cannot carry attached_risk";
const BORROW_NO_ATTACHED_RISK: &str = "allow_borrow cannot be combined with attached_risk";
const TRAILING_MAX_ON_A_BUY: &str = "attached trailing_stop limit_price is only valid when the parent order sells (its buy-back maximum price)";

/// A mistake only a validation rule names, refused as the server answers it:
/// `ERROR_CODE_VALIDATION_ERROR` and the one violation, its field path and
/// rule ID, the server gives for it.
fn rule(message: impl Into<String>, path: impl Into<String>, rule: &'static str) -> Want {
    want_at("VALIDATION_ERROR", message, path, rule)
}

/// A create-family mistake only a validation rule names, as the API's one
/// order check answers it: create's handler rule IDs, the same for a create,
/// a preview and each batch create item.
struct SchemaCase {
    name: String,
    params: CreateOrderParams,
    want: Want,
}

fn schema_create_cases() -> Vec<SchemaCase> {
    use CreateSide::{Buy, Sell};
    use CreateTimeInForce::{Fok, Ioc};
    let mut cases = Vec::new();
    let mut add = |name: &str, params: CreateOrderParams, want: Want| {
        cases.push(SchemaCase {
            name: name.to_owned(),
            params,
            want,
        });
    };

    let message = "symbol_id must be non-zero when supplied";
    let mut p = limit(Buy, None);
    p.symbol_id = Some(0);
    add(
        "symbol_id 0",
        p,
        rule(message, "order.symbol_id", "required"),
    );

    let message = "set exactly one of quantity, max_quote_debit_scaled or quote_proceeds_scaled";
    let mut p = limit(Buy, None);
    p.quantity = None;
    add("no size", p, rule(message, "order.sizing", "required"));

    let message = "max_quote_debit_scaled is valid only for BUY market IOC or BUY limit IOC orders";
    let debit =
        || Some(Quantity::from_quote_decimal_str("10", 6, Some(PAIR.into()), Some(1)).unwrap());
    let mut p = market(Sell);
    p.quantity = None;
    p.max_quote_debit_scaled = debit();
    add(
        "max_quote_debit on a sell",
        p,
        rule(message, "order.max_quote_debit_scaled", "buy_only"),
    );
    for (name, tif) in [
        ("max_quote_debit on a GTC buy", None),
        ("max_quote_debit on a FOK buy", Some(Fok)),
    ] {
        let mut p = limit(Buy, tif);
        p.quantity = None;
        p.max_quote_debit_scaled = debit();
        add(
            name,
            p,
            rule(message, "order.max_quote_debit_scaled", "ioc_only"),
        );
    }

    let message =
        "quote_proceeds_scaled is valid only for SELL market IOC or SELL limit IOC orders";
    let proceeds =
        || Some(Quantity::from_quote_decimal_str("10", 6, Some(PAIR.into()), Some(1)).unwrap());
    let mut p = limit(Buy, Some(Ioc));
    p.quantity = None;
    p.quote_proceeds_scaled = proceeds();
    add(
        "quote_proceeds on a buy",
        p,
        rule(message, "order.quote_proceeds_scaled", "sell_only"),
    );
    let mut p = limit(Sell, None);
    p.quantity = None;
    p.quote_proceeds_scaled = proceeds();
    add(
        "quote_proceeds on a GTC sell",
        p,
        rule(message, "order.quote_proceeds_scaled", "ioc_only"),
    );
    // A quote proceeds order carries no attached risk.
    let mut p = market(Sell);
    p.quantity = None;
    p.quote_proceeds_scaled = proceeds();
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(RiskLeg::market(px("90"))),
        ..Default::default()
    });
    add(
        "quote_proceeds with attached risk",
        p,
        rule(
            NO_ATTACHED_RISK,
            "order.quote_proceeds_scaled",
            "no_attached_risk",
        ),
    );
    // Neither does an order that may borrow.
    let mut p = limit(Buy, None);
    p.allow_borrow = Some(true);
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(RiskLeg::market(px("110"))),
        ..Default::default()
    });
    add(
        "allow_borrow with attached risk",
        p,
        rule(
            BORROW_NO_ATTACHED_RISK,
            "order.allow_borrow",
            "no_attached_risk",
        ),
    );

    for (name, risk) in [
        (
            "oco without a stop leg",
            AttachedRisk {
                take_profit: Some(RiskLeg::market(px("110"))),
                oco: true,
                ..Default::default()
            },
        ),
        (
            "oco without a take_profit",
            AttachedRisk {
                stop_loss: Some(RiskLeg::market(px("90"))),
                oco: true,
                ..Default::default()
            },
        ),
    ] {
        let mut p = limit(Buy, None);
        p.attached_risk = Some(risk);
        add(
            name,
            p,
            rule(OCO_SHAPE, "order.attached_risk.oco", "oco_legs"),
        );
    }
    cases
}

/// Every other mistake only a validation rule names, as calls on `client`.
fn schema_other_cases<'a>(client: &'a Client) -> Vec<(String, Call<'a>, Want)> {
    let o = &client.orders;
    let t = &client.triggers;
    let mut cases: Vec<(String, Call<'a>, Want)> = Vec::new();
    let mut add = |name: &str, call: Call<'a>, w: Want| cases.push((name.to_owned(), call, w));
    let bad_oco = || AttachedRisk {
        take_profit: Some(RiskLeg::market(px("110"))),
        oco: true,
        ..Default::default()
    };
    let zero_new_qty = || {
        Some(
            Quantity::from_scaled(
                0,
                Some(8),
                QuantityDomain::OrderBase,
                Some(PAIR.into()),
                Some(1),
            )
            .unwrap(),
        )
    };

    // Modify.
    add(
        "modify without a patch",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_price = None;
            done(o.modify(p).await)
        }),
        with_detail(
            rule(
                "modify requires new_price, new_qty, new_attached_risk, and/or clear_attached_risk",
                "",
                "modify_order.patch_required",
            ),
            "at least one of new_price_ticks, new_qty_scaled, or new_attached_risk must be set",
        ),
    );
    add(
        "modify new_price 0",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_price = Some(px("0"));
            done(o.modify(p).await)
        }),
        with_detail(
            rule(
                "new_price must be positive; leave it None to keep the order's price",
                "new_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "modify new_qty 0",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_qty = zero_new_qty();
            done(o.modify(p).await)
        }),
        with_detail(
            rule(
                "new_qty must be positive; leave it None to keep the order's quantity",
                "new_qty_scaled",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "modify new_attached_risk oco shape",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_attached_risk = Some(bad_oco());
            done(o.modify(p).await)
        }),
        with_detail(
            rule(OCO_SHAPE, "new_attached_risk", OCO_RULE),
            "oco requires take_profit and exactly one stop leg (stop_loss or trailing_stop)",
        ),
    );
    for (name, id, message, rule_id) in [
        (
            "modify request_id charset",
            "bad id".to_owned(),
            REQUEST_ID_CHARSET,
            "string.pattern",
        ),
        (
            "modify request_id length",
            "r".repeat(65),
            REQUEST_ID_LENGTH,
            "string.max_len",
        ),
        // 33 two-byte characters: more than 64 bytes, but 33 characters,
        // which the rule counts; the characters break the pattern.
        (
            "modify request_id of long characters",
            "é".repeat(33),
            REQUEST_ID_LENGTH,
            "string.pattern",
        ),
    ] {
        add(
            name,
            Box::pin(async move {
                let mut p = modify(OrderKey::OrderId("ord_9".into()));
                p.request_id = Some(id);
                done(o.modify(p).await)
            }),
            with_detail(
                rule(message, "request_id", rule_id),
                id_detail(rule_id, REQUEST_ID_TOO_LONG, ID_PATTERN),
            ),
        );
    }

    // Batch replace: the second item is the refused one.
    let replace = |item: BatchReplaceItem| -> Call<'a> {
        Box::pin(async move {
            let items = vec![replace_item(OrderKey::OrderId("ord_9".into())), item];
            done(
                o.batch_replace(items, PAIR, SubAccountScope::Default, None)
                    .await,
            )
        })
    };
    let mut item = replace_item(OrderKey::OrderId("ord_8".into()));
    item.new_price = None;
    add(
        "batch_replace item without a patch",
        replace(item),
        with_detail(
            rule(
                "each batch item requires new_price, new_qty, new_attached_risk, and/or clear_attached_risk",
                "items[1]",
                "batch_replace_item.patch_required",
            ),
            "at least one patch field must be set",
        ),
    );
    let mut item = replace_item(OrderKey::OrderId("ord_8".into()));
    item.new_price = Some(px("0"));
    add(
        "batch_replace item new_price 0",
        replace(item),
        with_detail(
            rule(
                "new_price must be positive; leave it None to keep the order's price",
                "items[1].new_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    let mut item = replace_item(OrderKey::OrderId("ord_8".into()));
    item.new_qty = zero_new_qty();
    add(
        "batch_replace item new_qty 0",
        replace(item),
        with_detail(
            rule(
                "new_qty must be positive; leave it None to keep the order's quantity",
                "items[1].new_qty_scaled",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    let mut item = replace_item(OrderKey::OrderId("ord_8".into()));
    item.new_attached_risk = Some(bad_oco());
    add(
        "batch_replace item oco shape",
        replace(item),
        with_detail(
            rule(OCO_SHAPE, "items[1].new_attached_risk", OCO_RULE),
            "oco requires take_profit and exactly one stop leg (stop_loss or trailing_stop)",
        ),
    );
    add(
        "batch_replace request_id",
        Box::pin(async move {
            let items = vec![replace_item(OrderKey::OrderId("ord_9".into()))];
            done(
                o.batch_replace(items, PAIR, SubAccountScope::Default, Some("bad id".into()))
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );

    // Empty batches.
    add(
        "batch_create no items",
        Box::pin(async move { done(o.batch_create(vec![], SubAccountScope::Default, None).await) }),
        rule(
            "batch_create requires at least one item",
            "items",
            "min_items",
        ),
    );
    add(
        "batch_cancel no items",
        Box::pin(async move { done(o.batch_cancel(vec![], SubAccountScope::Default, None).await) }),
        with_detail(
            rule(
                "batch_cancel requires at least one item",
                "items",
                "repeated.min_items",
            ),
            AT_LEAST_ONE_ITEM,
        ),
    );
    add(
        "batch_replace no items",
        Box::pin(async move {
            done(
                o.batch_replace(vec![], PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            rule(
                "batch_replace requires at least one item",
                "items",
                "repeated.min_items",
            ),
            AT_LEAST_ONE_ITEM,
        ),
    );
    add(
        "triggers.batch_cancel no ids",
        Box::pin(async move { done(t.batch_cancel(vec![], SubAccountScope::Default, None).await) }),
        with_detail(
            rule(
                "batch_cancel requires at least one trigger_id",
                "trigger_ids",
                "repeated.min_items",
            ),
            AT_LEAST_ONE_ITEM,
        ),
    );

    // Batch create's request ID, which its own envelope check refuses.
    for (name, id, message) in [
        (
            "batch_create request_id charset",
            "bad id".to_owned(),
            REQUEST_ID_CHARSET,
        ),
        (
            "batch_create request_id length",
            "r".repeat(65),
            REQUEST_ID_LENGTH,
        ),
    ] {
        add(
            name,
            Box::pin(async move {
                let items = vec![limit(CreateSide::Buy, None)];
                done(
                    o.batch_create(items, SubAccountScope::Default, Some(id))
                        .await,
                )
            }),
            rule(message, "request_id", "format"),
        );
    }

    add(
        "batch_cancel request_id",
        Box::pin(async move {
            let items = vec![BatchCancelItem {
                key: OrderKey::OrderId("ord_9".into()),
                symbol_id: Some(1),
            }];
            done(
                o.batch_cancel(items, SubAccountScope::Default, Some("r".repeat(65)))
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_LENGTH, "request_id", "string.max_len"),
            REQUEST_ID_TOO_LONG,
        ),
    );

    // Cancel-all, whose request ID is sent exactly as given.
    for (name, id, message, rule_id) in [
        (
            "cancel_all request_id empty",
            String::new(),
            REQUEST_ID_LENGTH,
            "string.min_len",
        ),
        (
            "cancel_all request_id padded",
            " r-1 ".to_owned(),
            REQUEST_ID_CHARSET,
            "string.pattern",
        ),
        (
            "cancel_all request_id length",
            "r".repeat(65),
            REQUEST_ID_LENGTH,
            "string.max_len",
        ),
    ] {
        add(
            name,
            Box::pin(async move {
                done(
                    o.cancel_all_with(CancelAllOpts {
                        request_id: Some(id),
                        ..Default::default()
                    })
                    .await,
                )
            }),
            with_detail(
                rule(message, "request_id", rule_id),
                id_detail(rule_id, REQUEST_ID_TOO_LONG, ID_PATTERN),
            ),
        );
    }
    // The wire carries each market once: a zero's index is among the
    // markets that reach the wire.
    for (name, symbol_id, symbol_ids, path) in [
        ("cancel_all symbol_ids [0]", None, vec![0], "symbol_ids[0]"),
        (
            "cancel_all symbol_ids [1, 1, 0]",
            None,
            vec![1, 1, 0],
            "symbol_ids[1]",
        ),
        ("cancel_all symbol_id 0", Some(0), vec![], "symbol_ids[0]"),
    ] {
        add(
            name,
            Box::pin(async move {
                done(
                    o.cancel_all_with(CancelAllOpts {
                        symbol_id,
                        symbol_ids,
                        ..Default::default()
                    })
                    .await,
                )
            }),
            with_detail(
                rule(
                    "orders.cancel_all symbol_ids must be positive",
                    path,
                    "uint32.gt",
                ),
                GREATER_THAN_ZERO,
            ),
        );
    }
    add(
        "cancel_all_after request_id",
        Box::pin(async move {
            done(
                o.cancel_all_after_with(CancelAllAfterOpts {
                    timeout_sec: 30,
                    request_id: Some("bad id".into()),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );

    // Triggers.
    let zero_trigger = with_detail(
        rule(ZERO_TRIGGER_ID, "trigger_id", "fixed64.gt"),
        GREATER_THAN_ZERO,
    );
    let same = |w: &Want| Want {
        detail: w.detail.clone(),
        ..rule(
            w.message.clone(),
            w.violation.clone().unwrap().0,
            w.violation.as_ref().unwrap().1,
        )
    };
    add(
        "triggers.cancel_by_id 0",
        Box::pin(async move { done(t.cancel_by_id("trg_1", SubAccountScope::Default).await) }),
        same(&zero_trigger),
    );
    add(
        "triggers.pause_by_id 0",
        Box::pin(async move { done(t.pause_by_id("trg_1", SubAccountScope::Default).await) }),
        same(&zero_trigger),
    );
    add(
        "triggers.resume_by_id 0",
        Box::pin(async move {
            done(
                t.resume_by_id("trg_1", None, SubAccountScope::Default)
                    .await,
            )
        }),
        same(&zero_trigger),
    );
    add(
        "triggers.resume_with 0",
        Box::pin(async move {
            done(
                t.resume_with(ResumeTriggerParams {
                    trigger_id: "trg_1".into(),
                    subaccount_id: SubAccountScope::Default,
                    symbol: None,
                    symbol_id: Some(1),
                })
                .await,
            )
        }),
        same(&zero_trigger),
    );
    add(
        "triggers.modify 0",
        Box::pin(async move {
            let mut p = modify_trigger();
            p.trigger_id = "trg_1".into();
            done(t.modify(p).await)
        }),
        same(&zero_trigger),
    );
    add(
        "triggers.cancel_oco_by_id 0",
        Box::pin(async move { done(t.cancel_oco_by_id("ol_1", SubAccountScope::Default).await) }),
        with_detail(
            rule(
                "order_list_id must be a non-zero ID, not ol_1 (0)",
                "order_list_id",
                "fixed64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "triggers.batch_cancel id 0",
        Box::pin(async move {
            done(
                t.batch_cancel(
                    vec!["trg_2".into(), "trg_1".into()],
                    SubAccountScope::Default,
                    None,
                )
                .await,
            )
        }),
        with_detail(
            rule(ZERO_TRIGGER_ID, "trigger_ids[1]", "fixed64.gt"),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "triggers.batch_cancel duplicate id",
        Box::pin(async move {
            done(
                t.batch_cancel(
                    vec!["trg_2".into(), "trg_2".into()],
                    SubAccountScope::Default,
                    None,
                )
                .await,
            )
        }),
        with_detail(
            rule(
                "duplicate trigger_id \"trg_2\" in batch_cancel",
                "trigger_ids",
                "repeated.unique",
            ),
            UNIQUE_ITEMS,
        ),
    );
    add(
        "triggers.batch_cancel request_id",
        Box::pin(async move {
            done(
                t.batch_cancel(
                    vec!["trg_2".into()],
                    SubAccountScope::Default,
                    Some("bad id".into()),
                )
                .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "triggers.cancel_all request_id empty",
        Box::pin(async move {
            done(
                t.cancel_all(CancelAllTriggersOpts {
                    request_id: Some(String::new()),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_LENGTH, "request_id", "string.min_len"),
            AT_LEAST_ONE_CHARACTER,
        ),
    );
    add(
        "triggers.cancel_all symbol_ids [0]",
        Box::pin(async move {
            done(
                t.cancel_all(CancelAllTriggersOpts {
                    symbol_ids: vec![0],
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            rule(
                "triggers.cancel_all symbol_ids must be positive",
                "symbol_ids[0]",
                "uint32.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    cases
}

/// A mistake only a validation rule names is refused before sending as the
/// server answers it: `ERROR_CODE_VALIDATION_ERROR` with the one violation
/// the server gives, the same message, no answer, never retryable and never
/// an unknown outcome. Nothing is sent.
#[tokio::test]
async fn a_mistake_only_a_validation_rule_names_is_refused_as_the_server_answers_it() {
    let (client, seen, _http) = client().await;
    let mut failures = Vec::new();
    let mut expected_sent = 0;
    for case in schema_create_cases() {
        let before = seen.lock().unwrap().len();
        let item = in_item(&case.want, 0);
        for (path, result, want) in [
            (
                "create",
                done(client.orders.create(case.params.clone()).await),
                &case.want,
            ),
            (
                "preview",
                done(client.orders.preview(preview(&case.params)).await),
                &case.want,
            ),
            (
                "batch_create",
                done(
                    client
                        .orders
                        .batch_create(vec![case.params.clone()], SubAccountScope::Default, None)
                        .await,
                ),
                &item,
            ),
        ] {
            if path == "batch_create" && answered_per_item(&case.name) {
                continue;
            }
            if let Some(why) = mismatch(result, want) {
                failures.push(format!("{path} {}: {why}", case.name));
            }
        }
        if answered_per_item(&case.name) {
            expected_sent += 1;
            if !sent_one_batch_create(&seen, before) {
                failures.push(format!("batch_create {}: not sent", case.name));
            }
        }
    }
    for (name, call, want) in schema_other_cases(&client) {
        if let Some(why) = mismatch(call.await, &want) {
            failures.push(format!("{name}: {why}"));
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.len() == expected_sent,
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}

/// Refusals the server answers with no `ERROR_CODE_VALIDATION_ERROR` stay
/// uncoded [`Error::Validation`], with nothing sent: a trigger read's
/// (the read service answers a refused field with no order code), a zero
/// display quantity (the server reads 0 as a plain order), and an order
/// read's key.
#[tokio::test]
async fn a_refusal_the_server_answers_with_no_validation_error_stays_uncoded() {
    let (client, seen, _http) = client().await;
    let o = &client.orders;
    let t = &client.triggers;
    let mut display = limit(CreateSide::Buy, None);
    display.display_quantity = Some(zero_qty(QuantityDomain::OrderBase, 8));
    let mut calls: Vec<(&str, Call<'_>)> = vec![
        (
            "triggers.get_by_id 0",
            Box::pin(async move { done(t.get_by_id("trg_1", SubAccountScope::Default).await) }),
        ),
        (
            "triggers.list_events_by_id 0",
            Box::pin(async move { done(t.list_events_by_id("trg_1", Default::default()).await) }),
        ),
        (
            "triggers.list_with limit 1001",
            Box::pin(async move {
                done(
                    t.list_with(ListTriggersOpts {
                        limit: Some(1001),
                        ..Default::default()
                    })
                    .await,
                )
            }),
        ),
        (
            "orders.get order_id 0",
            Box::pin(async move {
                done(
                    o.get(OrderKey::OrderId("ord_1".into()), SubAccountScope::Default)
                        .await,
                )
            }),
        ),
        (
            "display_quantity 0",
            Box::pin(async move { done(o.create(display).await) }),
        ),
    ];
    // A zero new quantity at another scale than the pair's is refused for
    // the mismatch, before its value is read.
    let other_scale = || {
        Some(
            Quantity::from_scaled(
                0,
                Some(6),
                QuantityDomain::OrderBase,
                Some(PAIR.into()),
                Some(1),
            )
            .unwrap(),
        )
    };
    calls.push((
        "modify new_qty 0 at another scale",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_qty = other_scale();
            done(o.modify(p).await)
        }),
    ));
    calls.push((
        "batch_replace new_qty 0 at another scale",
        Box::pin(async move {
            let mut item = replace_item(OrderKey::OrderId("ord_9".into()));
            item.new_qty = other_scale();
            done(
                o.batch_replace(vec![item], PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
    ));
    let mut failures = Vec::new();
    for (name, call) in calls {
        match call.await {
            Err(Error::Validation(message)) if name.ends_with("at another scale") => {
                if !message.contains("scale mismatch") {
                    failures.push(format!("{name}: {message}"));
                }
            }
            Err(Error::Validation(_)) => {}
            other => failures.push(format!("{name}: {other:?}")),
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{failures:#?}\nsent: {sent:?}"
    );
}

/// Create-family requests with two mistakes, refused for the one the API's
/// one order check answers first, with that mistake's own code, the same on
/// a create, a preview and a batch create item. It checks the ID, the size
/// and its side, the client order ID, the fee asset, the execution, the time
/// in force a quote size needs, the price, the peg, then the attached risk;
/// a mistake with a precise code answers before one of the order's shape
/// (`ERROR_CODE_VALIDATION_ERROR`), and a mistake the API checks after the
/// order check (the trading engine's) answers last.
fn two_mistake_create_cases() -> Vec<SchemaCase> {
    use CreateSide::{Buy, Sell};
    let mut cases = Vec::new();
    let mut add = |name: &str, params: CreateOrderParams, want: Want| {
        cases.push(SchemaCase {
            name: name.to_owned(),
            params,
            want,
        });
    };
    let sizing_message =
        "set exactly one of quantity, max_quote_debit_scaled or quote_proceeds_scaled";
    let symbol_message = "symbol_id must be non-zero when supplied";
    let debit =
        || Some(Quantity::from_quote_decimal_str("10", 6, Some(PAIR.into()), Some(1)).unwrap());
    let zero_slippage = || {
        want_at(
            "MAX_SLIPPAGE_INVALID",
            "market_max_slippage must be positive",
            "order.market_ioc.max_slippage_ticks",
            "positive",
        )
    };
    let no_price = |execution: &str| {
        want_at(
            "BAD_PRICE",
            "price is required for limit orders (use Price::from_decimal or Price::from_ticks)",
            format!("order.{execution}.price_ticks"),
            "positive",
        )
    };

    let mut p = market(Sell);
    p.quantity = None;
    p.max_quote_debit_scaled = Some(zero_qty(QuantityDomain::OrderQuote, 6));
    add(
        "zero max_quote_debit on a sell",
        p,
        want_at(
            "BAD_QTY",
            "quote amount must be positive",
            "order.max_quote_debit_scaled",
            "positive",
        ),
    );

    let mut p = market(Buy);
    p.quantity = None;
    p.market_max_slippage = Some(MaxSlippage::Ticks(0));
    add("no size and a zero slippage", p, zero_slippage());

    let mut p = limit(Buy, None);
    p.symbol_id = Some(0);
    p.client_order_id = Some(BAD_CID.into());
    add(
        "symbol_id 0 and a bad client_order_id",
        p,
        rule(symbol_message, "order.symbol_id", "required"),
    );

    let mut p = limit(Buy, None);
    p.symbol_id = Some(0);
    p.quantity = Some(zero_qty(QuantityDomain::OrderBase, 8));
    add(
        "symbol_id 0 and a zero qty",
        p,
        rule(symbol_message, "order.symbol_id", "required"),
    );

    // The GTD expiry is the execution's, checked before the limit price.
    let mut p = limit(Buy, Some(CreateTimeInForce::Gtd));
    p.price = None;
    p.expire_at = None;
    add(
        "no price and no GTD expiry",
        p,
        want_at(
            "INVALID_TIME_IN_FORCE",
            "tif=gtd requires expire_at",
            "order.limit_gtd.expire_at",
            "timestamp",
        ),
    );
    let mut p = limit(Buy, None);
    p.price = None;
    p.quantity = None;
    p.max_quote_debit_scaled = debit();
    add(
        "no price and max_quote_debit on a GTC order",
        p,
        no_price("limit_gtc"),
    );

    // A trigger price source the account's trading engine refuses answers
    // after the order's shape.
    let mut p = limit(Buy, None);
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(mark(leg(Some(px("110")), CreateOrderType::Market, None))),
        oco: true,
        ..Default::default()
    });
    add(
        "oco shape and a mark source",
        p,
        rule(OCO_SHAPE, "order.attached_risk.oco", "oco_legs"),
    );

    let mut p = market(Sell);
    p.symbol_id = Some(0);
    p.quantity = None;
    p.max_quote_debit_scaled = debit();
    add(
        "symbol_id 0 and max_quote_debit on a sell",
        p,
        rule(symbol_message, "order.symbol_id", "required"),
    );

    let mut p = limit(Buy, None);
    p.symbol_id = Some(0);
    p.quantity = None;
    add(
        "symbol_id 0 and no size",
        p,
        rule(symbol_message, "order.symbol_id", "required"),
    );

    // A mistake that cannot go on the wire ranks where its field does: the
    // execution, after the market's ID and the size.
    let mut p = market(Buy);
    p.symbol_id = Some(0);
    p.time_in_force = Some(CreateTimeInForce::Gtc);
    add(
        "symbol_id 0 and a market GTC",
        p,
        rule(symbol_message, "order.symbol_id", "required"),
    );
    let mut p = market(Buy);
    p.quantity = Some(zero_qty(QuantityDomain::OrderBase, 8));
    p.post_only = Some(true);
    add(
        "zero qty and a market post_only",
        p,
        want_at(
            "BAD_QTY",
            "qty must be positive",
            "order.base_qty_scaled",
            "positive",
        ),
    );
    let mut p = market(Buy);
    p.symbol_id = Some(0);
    p.display_quantity = Some(qty());
    add(
        "symbol_id 0 and a market display",
        p,
        rule(symbol_message, "order.symbol_id", "required"),
    );

    // A precise mistake answers before one of the order's shape, wherever
    // it is: no size, a quote size's side or attached risk, ioc_only, an
    // OCO without its legs.
    let mut p = limit(Buy, None);
    p.quantity = None;
    p.client_order_id = Some(BAD_CID.into());
    add(
        "no size and a bad client_order_id",
        p,
        want_at(
            "INVALID_CLIENT_ORDER_ID",
            CID_CHARSET,
            "order.client_order_id",
            "format",
        ),
    );
    let mut p = market(Sell);
    p.quantity = None;
    p.market_max_slippage = Some(MaxSlippage::Ticks(0));
    add("no size and a zero slippage on a sell", p, zero_slippage());
    let mut p = limit(Buy, None);
    p.quantity = None;
    p.price = Some(px("0"));
    add(
        "no size and a limit price of 0",
        p,
        want_at(
            "BAD_PRICE",
            "price must be positive for a limit order",
            "order.limit_gtc.price_ticks",
            "positive",
        ),
    );
    let mut p = market(Sell);
    p.quantity = None;
    p.max_quote_debit_scaled = debit();
    p.client_order_id = Some(BAD_CID.into());
    add(
        "max_quote_debit on a sell and a bad client_order_id",
        p,
        want_at(
            "INVALID_CLIENT_ORDER_ID",
            CID_CHARSET,
            "order.client_order_id",
            "format",
        ),
    );
    let mut p = limit(Buy, Some(CreateTimeInForce::Ioc));
    p.quantity = None;
    p.quote_proceeds_scaled = debit();
    p.price = Some(px("0"));
    add(
        "quote_proceeds on a buy and a limit IOC price of 0",
        p,
        want_at(
            "BAD_PRICE",
            "price must be positive for a limit order",
            "order.limit_ioc.price_ticks",
            "positive",
        ),
    );
    let mut p = market(Sell);
    p.quantity = None;
    p.quote_proceeds_scaled = debit();
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(RiskLeg::market(px("0"))),
        ..Default::default()
    });
    add(
        "quote_proceeds with attached risk and a take_profit trigger price of 0",
        p,
        want_at(
            "TRIGGER_PRICE_INVALID",
            "attached_risk take_profit trigger_price must be positive",
            "order.attached_risk.take_profit.trigger_price_ticks",
            "positive",
        ),
    );
    // An order that may borrow is checked for attached risk after the peg and
    // before the risk's own shape; a precise code answers first.
    let borrow = |risk: AttachedRisk| {
        let mut p = limit(Buy, None);
        p.allow_borrow = Some(true);
        p.attached_risk = Some(risk);
        p
    };
    let take_profit = |price: &str| AttachedRisk {
        take_profit: Some(RiskLeg::market(px(price))),
        ..Default::default()
    };
    add(
        "allow_borrow with attached risk and a take_profit trigger price of 0",
        borrow(take_profit("0")),
        want_at(
            "TRIGGER_PRICE_INVALID",
            "attached_risk take_profit trigger_price must be positive",
            "order.attached_risk.take_profit.trigger_price_ticks",
            "positive",
        ),
    );
    let mut p = borrow(take_profit("110"));
    p.time_in_force = Some(CreateTimeInForce::Ioc);
    p.price = Some(px("0"));
    add(
        "allow_borrow with attached risk and a limit IOC price of 0",
        p,
        want_at(
            "BAD_PRICE",
            "price must be positive for a limit order",
            "order.limit_ioc.price_ticks",
            "positive",
        ),
    );
    let mut p = borrow(take_profit("110"));
    p.quantity = None;
    add(
        "allow_borrow with attached risk and no size",
        p,
        rule(
            "set exactly one of quantity, max_quote_debit_scaled or quote_proceeds_scaled",
            "order.sizing",
            "required",
        ),
    );
    add(
        "allow_borrow with attached risk and the oco shape",
        borrow(AttachedRisk {
            oco: true,
            ..take_profit("110")
        }),
        rule(
            BORROW_NO_ATTACHED_RISK,
            "order.allow_borrow",
            "no_attached_risk",
        ),
    );
    let mut p = market(Buy);
    p.quantity = None;
    p.quote_proceeds_scaled = debit();
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(RiskLeg::market(px("110"))),
        ..Default::default()
    });
    add(
        "quote_proceeds on a buy with attached risk",
        p,
        rule(
            "quote_proceeds_scaled is valid only for SELL market IOC or SELL limit IOC orders",
            "order.quote_proceeds_scaled",
            "sell_only",
        ),
    );
    let mut p = limit(Buy, None);
    p.quantity = None;
    p.max_quote_debit_scaled = debit();
    p.peg = Some(OrderPeg::new(PegReference::BestBid, 0));
    add(
        "max_quote_debit on a GTC order and a peg",
        p,
        want_at(
            "INVALID_PEG",
            "peg needs base quantity sizing: it cannot be combined with max_quote_debit_scaled or quote_proceeds_scaled",
            "order.peg",
            "combination",
        ),
    );
    let mut p = limit(Buy, None);
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(RiskLeg::market(px("0"))),
        oco: true,
        ..Default::default()
    });
    add(
        "oco shape and a take_profit trigger price of 0",
        p,
        want_at(
            "TRIGGER_PRICE_INVALID",
            "attached_risk take_profit trigger_price must be positive",
            "order.attached_risk.take_profit.trigger_price_ticks",
            "positive",
        ),
    );
    // Of two mistakes of the order's shape, the first answers.
    let mut p = limit(Sell, None);
    p.quantity = None;
    p.max_quote_debit_scaled = debit();
    add(
        "max_quote_debit on a GTC sell",
        p,
        rule(
            "max_quote_debit_scaled is valid only for BUY market IOC or BUY limit IOC orders",
            "order.max_quote_debit_scaled",
            "buy_only",
        ),
    );

    // A mistake the API checks after the order check (the trading engine's)
    // answers last: a sell's slippage cap of 10000, an attached trailing
    // stop's cap of 10000 or maximum below its activation price, a mark
    // price source, the reserved `trg:` prefix.
    let mut p = market(Sell);
    p.market_max_slippage = Some(MaxSlippage::Bps(10_000));
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(RiskLeg::market(px("0"))),
        ..Default::default()
    });
    add(
        "a sell's slippage cap of 10000 and a take_profit trigger price of 0",
        p,
        want_at(
            "TRIGGER_PRICE_INVALID",
            "attached_risk take_profit trigger_price must be positive",
            "order.attached_risk.take_profit.trigger_price_ticks",
            "positive",
        ),
    );
    let mut p = market(Sell);
    p.market_max_slippage = Some(MaxSlippage::Bps(10_000));
    p.quantity = None;
    add(
        "a sell's slippage cap of 10000 and no size",
        p,
        rule(sizing_message, "order.sizing", "required"),
    );
    let mut stop = TrailingStop::new(TrailingDistance::Bps(100));
    stop.max_slippage = Some(MaxSlippage::Bps(10_000));
    stop.limit_price = Some(px("120"));
    stop.trigger_price_source = Some(TriggerPriceSourceKind::LastPrice);
    let mut p = market(Sell);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        take_profit: Some(RiskLeg::market(px("0"))),
        ..Default::default()
    });
    add(
        "a trailing cap of 10000 and a take_profit trigger price of 0",
        p,
        want_at(
            "TRIGGER_PRICE_INVALID",
            "attached_risk take_profit trigger_price must be positive",
            "order.attached_risk.take_profit.trigger_price_ticks",
            "positive",
        ),
    );
    let mut stop = TrailingStop::new(TrailingDistance::Bps(100));
    stop.activation_price = Some(px("130"));
    stop.limit_price = Some(px("120"));
    let mut p = market(Sell);
    p.quantity = None;
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        ..Default::default()
    });
    add(
        "a trailing maximum below its activation price and no size",
        p,
        rule(sizing_message, "order.sizing", "required"),
    );
    let mut p = limit(Buy, None);
    p.client_order_id = Some("trg:mine".into());
    p.price = Some(px("0"));
    add(
        "a trg: client_order_id and a limit price of 0",
        p,
        want_at(
            "BAD_PRICE",
            "price must be positive for a limit order",
            "order.limit_gtc.price_ticks",
            "positive",
        ),
    );
    let mut p = limit(Buy, None);
    p.client_order_id = Some("trg:mine".into());
    p.quantity = None;
    add(
        "a trg: client_order_id and no size",
        p,
        rule(sizing_message, "order.sizing", "required"),
    );
    let mut p = market(Sell);
    p.client_order_id = Some("trg:mine".into());
    p.fee_asset = Some(FeeAsset::Base);
    add(
        "a trg: client_order_id and a sell's base fee",
        p,
        want_at(
            "FEE_ASSET_NOT_ALLOWED",
            "fee_asset=base is only valid for BUY orders",
            "order.fee_asset",
            "sell_quote_only",
        ),
    );

    // An attached leg's fields in declared order: a take-profit's or
    // stop-loss's trigger price, its child, then its price source; a
    // trailing stop's distance, cap, activation price, price source, then
    // its maximum; the trailing stop's side rule after them all.
    let mut tp = leg(Some(px("110")), CreateOrderType::Limit, Some(px("0")));
    tp.trigger_price_source = Some(TriggerPriceSourceKind::MarkPrice);
    let mut p = limit(Buy, None);
    p.attached_risk = Some(AttachedRisk {
        take_profit: Some(tp),
        ..Default::default()
    });
    add(
        "a take_profit child price of 0 and a mark source",
        p,
        want_at(
            "BAD_PRICE",
            "attached_risk take_profit limit_price must be positive",
            "order.attached_risk.take_profit.child.limit_gtc.price_ticks",
            "positive",
        ),
    );
    let mut stop = TrailingStop::new(TrailingDistance::Ticks(0));
    stop.trigger_price_source = Some(TriggerPriceSourceKind::MarkPrice);
    let mut p = market(Sell);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        ..Default::default()
    });
    add(
        "a trailing distance of 0, a mark source and no maximum on a sell",
        p,
        want_at(
            "TRAILING_DISTANCE_INVALID",
            "trailing_distance_ticks must be positive",
            "order.attached_risk.trailing_stop.trailing_distance_ticks",
            "positive",
        ),
    );
    let mut stop = TrailingStop::new(TrailingDistance::Bps(100));
    stop.max_slippage = Some(MaxSlippage::Ticks(0));
    stop.limit_price = Some(px("120"));
    let mut p = market(Buy);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        ..Default::default()
    });
    add(
        "a trailing cap of 0 and a maximum on a buy",
        p,
        want_at(
            "SLIPPAGE_TICKS_INVALID",
            "max_slippage_ticks must be positive",
            "order.attached_risk.trailing_stop.max_slippage_ticks",
            "positive",
        ),
    );
    let mut stop = TrailingStop::new(TrailingDistance::Bps(100));
    stop.trigger_price_source = Some(TriggerPriceSourceKind::MarkPrice);
    stop.limit_price = Some(px("120"));
    let mut p = market(Buy);
    p.attached_risk = Some(AttachedRisk {
        trailing_stop: Some(stop),
        ..Default::default()
    });
    add(
        "a mark source and a maximum on a buy",
        p,
        want_at(
            "TRAILING_LIMIT_PRICE_BUY_ONLY",
            TRAILING_MAX_ON_A_BUY,
            "order.attached_risk.trailing_stop.limit_price_ticks",
            "sell_unset",
        ),
    );
    cases
}

/// A trigger cancel-all naming all six trigger types.
fn six_trigger_types(request_id: Option<String>) -> CancelAllTriggersOpts {
    use CreateTriggerType::{Ladder, Pov, StopLoss, TakeProfit, TrailingStop as Trailing, Twap};
    CancelAllTriggersOpts {
        trigger_types: vec![StopLoss, TakeProfit, Trailing, Twap, Ladder, Pov],
        request_id,
        ..Default::default()
    }
}

/// Every other request with two mistakes, as calls on `client`.
fn two_mistake_other_cases<'a>(client: &'a Client) -> Vec<(String, Call<'a>, Want)> {
    let o = &client.orders;
    let t = &client.triggers;
    let mut cases: Vec<(String, Call<'a>, Want)> = Vec::new();
    let mut add = |name: &str, call: Call<'a>, w: Want| cases.push((name.to_owned(), call, w));
    let bad_id = || Some("bad id".to_owned());
    let cancel_item = |key: &str| BatchCancelItem {
        key: OrderKey::OrderId(key.into()),
        symbol_id: Some(1),
    };

    // The mistake the server answers first, with its own code.
    add(
        "modify without a patch, keyed by a bad client_order_id",
        Box::pin(async move {
            let mut p = modify(OrderKey::ClientOrderId("bad id!".into()));
            p.new_price = None;
            done(o.modify(p).await)
        }),
        with_detail(
            rule(
                "modify requires new_price, new_qty, new_attached_risk, and/or clear_attached_risk",
                "",
                "modify_order.patch_required",
            ),
            "at least one of new_price_ticks, new_qty_scaled, or new_attached_risk must be set",
        ),
    );
    add(
        "modify new_price 0 and a bad new_client_order_id",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_price = Some(px("0"));
            p.new_client_order_id = Some("bad id!".into());
            done(o.modify(p).await)
        }),
        with_detail(
            rule(
                "new_price must be positive; leave it None to keep the order's price",
                "new_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "modify keyed by a bad client_order_id and request_id",
        Box::pin(async move {
            let mut p = modify(OrderKey::ClientOrderId("bad id!".into()));
            p.request_id = bad_id();
            done(o.modify(p).await)
        }),
        with_detail(
            want_at(
                "INVALID_CLIENT_ORDER_ID",
                CID_CHARSET,
                "client_order_id",
                "string.pattern",
            ),
            ID_PATTERN,
        ),
    );
    add(
        "modify order_id 0 and an unlisted market",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_1".into()));
            p.symbol = UNLISTED.into();
            done(o.modify(p).await)
        }),
        want("INVALID_ORDER_ID", ZERO_ORDER_ID),
    );
    add(
        "cancel_with order_id 0 and an unlisted market",
        Box::pin(async move {
            done(
                o.cancel_with(CancelOrderParams {
                    key: OrderKey::OrderId("ord_1".into()),
                    symbol: Some(UNLISTED.into()),
                    symbol_id: None,
                    subaccount_id: SubAccountScope::Default,
                })
                .await,
            )
        }),
        want("INVALID_ORDER_ID", ZERO_ORDER_ID),
    );
    add(
        "modify request_id and order_id 0",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_1".into()));
            p.request_id = bad_id();
            done(o.modify(p).await)
        }),
        want("INVALID_ORDER_ID", ZERO_ORDER_ID),
    );
    add(
        "modify new_price 0 and a behavior label",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_price = Some(px("0"));
            p.behavior = Some("amend".into());
            done(o.modify(p).await)
        }),
        with_detail(
            rule(
                "new_price must be positive; leave it None to keep the order's price",
                "new_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "cancel_all_after timeout and request_id",
        Box::pin(async move {
            done(
                o.cancel_all_after_with(CancelAllAfterOpts {
                    timeout_sec: 5,
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            want_at(
                "CANCEL_ALL_AFTER_TIMEOUT_INVALID",
                "cancel_all_after timeout_sec must be 0 or between 10 and 120; received 5",
                "timeout_sec",
                "cancel_all_after.timeout_range",
            ),
            "timeout_sec must be 0 or between 10 and 120",
        ),
    );
    add(
        "cancel_all_after side and request_id",
        Box::pin(async move {
            done(
                o.cancel_all_after_with(CancelAllAfterOpts {
                    timeout_sec: 30,
                    side: Some("both".into()),
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        want("INVALID_SIDE", "side must be buy or sell"),
    );
    add(
        "cancel_all_after unlisted symbol and request_id",
        Box::pin(async move {
            done(
                o.cancel_all_after_with(CancelAllAfterOpts {
                    timeout_sec: 30,
                    symbol: Some(UNLISTED.into()),
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        want("UNKNOWN_SYMBOL", UNKNOWN_SYMBOL_MSG),
    );
    add(
        "cancel_all scope and request_id",
        Box::pin(async move {
            done(
                o.cancel_all_with(CancelAllOpts {
                    symbol_ids: (1..=101).collect(),
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            want_at(
                "CANCEL_SCOPE_TOO_LARGE",
                "orders.cancel_all accepts at most 100 symbol_ids",
                "symbol_ids",
                "repeated.max_items",
            ),
            "must contain no more than 100 item(s)",
        ),
    );
    add(
        "cancel_all scope with a zero",
        Box::pin(async move {
            done(
                o.cancel_all_with(CancelAllOpts {
                    symbol_ids: (0..=100).collect(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            want_at(
                "CANCEL_SCOPE_TOO_LARGE",
                "orders.cancel_all accepts at most 100 symbol_ids",
                "symbol_ids",
                "repeated.max_items",
            ),
            "must contain no more than 100 item(s)",
        ),
    );
    add(
        "cancel_all side and request_id",
        Box::pin(async move {
            done(
                o.cancel_all_with(CancelAllOpts {
                    side: Some("both".into()),
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        want("INVALID_SIDE", "side must be buy or sell"),
    );
    add(
        "cancel_all unlisted symbol and request_id",
        Box::pin(async move {
            done(
                o.cancel_all_with(CancelAllOpts {
                    symbol: Some(UNLISTED.into()),
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        want("UNKNOWN_SYMBOL", UNKNOWN_SYMBOL_MSG),
    );
    add(
        "triggers.cancel_all scope and request_id",
        Box::pin(async move {
            done(
                t.cancel_all(CancelAllTriggersOpts {
                    symbol_ids: (1..=101).collect(),
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            want_at(
                "CANCEL_SCOPE_TOO_LARGE",
                "triggers.cancel_all accepts at most 100 symbol_ids",
                "symbol_ids",
                "repeated.max_items",
            ),
            "must contain no more than 100 item(s)",
        ),
    );
    add(
        "triggers.cancel_all unlisted symbol and request_id",
        Box::pin(async move {
            done(
                t.cancel_all(CancelAllTriggersOpts {
                    symbol: Some(UNLISTED.into()),
                    request_id: Some(String::new()),
                    ..Default::default()
                })
                .await,
            )
        }),
        want("UNKNOWN_SYMBOL", UNKNOWN_SYMBOL_MSG),
    );
    add(
        "batch_create 21 items and request_id",
        Box::pin(async move {
            done(
                o.batch_create(
                    vec![limit(CreateSide::Buy, None); 21],
                    SubAccountScope::Default,
                    bad_id(),
                )
                .await,
            )
        }),
        want_at(
            "BATCH_TOO_LARGE",
            "batch_create accepts at most 20 items; received 21",
            "items",
            "max_items",
        ),
    );
    add(
        "batch_create item symbol_id 0 and a later item's zero qty",
        Box::pin(async move {
            let mut first = limit(CreateSide::Buy, None);
            first.symbol_id = Some(0);
            let mut second = limit(CreateSide::Buy, None);
            second.quantity = Some(zero_qty(QuantityDomain::OrderBase, 8));
            done(
                o.batch_create(vec![first, second], SubAccountScope::Default, None)
                    .await,
            )
        }),
        rule(
            "symbol_id must be non-zero when supplied",
            "items[0].symbol_id",
            "required",
        ),
    );
    add(
        "batch_create request_id and an item's zero qty",
        Box::pin(async move {
            let mut item = limit(CreateSide::Buy, None);
            item.quantity = Some(zero_qty(QuantityDomain::OrderBase, 8));
            done(
                o.batch_create(vec![item], SubAccountScope::Default, Some("bad id!".into()))
                    .await,
            )
        }),
        rule(REQUEST_ID_CHARSET, "request_id", "format"),
    );
    add(
        "batch_create request_id and an item's bad client_order_id",
        Box::pin(async move {
            let mut item = limit(CreateSide::Buy, None);
            item.client_order_id = Some("bad id!".into());
            done(
                o.batch_create(vec![item], SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        rule(REQUEST_ID_CHARSET, "request_id", "format"),
    );
    add(
        "batch_replace item without a patch and a later item's order_id 0",
        Box::pin(async move {
            let mut first = replace_item(OrderKey::OrderId("ord_9".into()));
            first.new_price = None;
            let items = vec![first, replace_item(OrderKey::OrderId("ord_1".into()))];
            done(
                o.batch_replace(items, PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            rule(
                "each batch item requires new_price, new_qty, new_attached_risk, and/or clear_attached_risk",
                "items[0]",
                "batch_replace_item.patch_required",
            ),
            "at least one patch field must be set",
        ),
    );
    add(
        "batch_replace item without a patch and with order_id 0",
        Box::pin(async move {
            let mut item = replace_item(OrderKey::OrderId("ord_1".into()));
            item.new_price = None;
            done(
                o.batch_replace(vec![item], PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            rule(
                "each batch item requires new_price, new_qty, new_attached_risk, and/or clear_attached_risk",
                "items[0]",
                "batch_replace_item.patch_required",
            ),
            "at least one patch field must be set",
        ),
    );
    add(
        "batch_replace request_id and an item's bad key",
        Box::pin(async move {
            let items = vec![replace_item(OrderKey::ClientOrderId("bad id!".into()))];
            done(
                o.batch_replace(
                    items,
                    PAIR,
                    SubAccountScope::Default,
                    Some("bad id!".into()),
                )
                .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "batch_replace a malformed order ID key and request_id",
        Box::pin(async move {
            let items = vec![replace_item(OrderKey::OrderId("0".into()))];
            done(
                o.batch_replace(items, PAIR, SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "batch_replace item new_price 0 and a later item's new_client_order_id",
        Box::pin(async move {
            let mut first = replace_item(OrderKey::OrderId("ord_9".into()));
            first.new_price = Some(px("0"));
            let mut second = replace_item(OrderKey::OrderId("ord_8".into()));
            second.new_client_order_id = Some(BAD_CID.into());
            done(
                o.batch_replace(vec![first, second], PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            rule(
                "new_price must be positive; leave it None to keep the order's price",
                "items[0].new_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "batch_replace no items on an unlisted symbol",
        Box::pin(async move {
            done(
                o.batch_replace(vec![], UNLISTED, SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "batch_cancel request_id and an item's order_id 0",
        Box::pin(async move {
            let items = vec![cancel_item("ord_9"), cancel_item("ord_1")];
            done(
                o.batch_cancel(items, SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "batch_cancel request_id and an item's bad key",
        Box::pin(async move {
            let items = vec![BatchCancelItem {
                key: OrderKey::ClientOrderId("bad id!".into()),
                symbol_id: Some(1),
            }];
            done(
                o.batch_cancel(items, SubAccountScope::Default, Some("bad id!".into()))
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "batch_cancel an item's order_id 0 before a later item's bad key",
        Box::pin(async move {
            let items = vec![
                cancel_item("ord_1"),
                BatchCancelItem {
                    key: OrderKey::ClientOrderId("bad id!".into()),
                    symbol_id: Some(1),
                },
            ];
            done(o.batch_cancel(items, SubAccountScope::Default, None).await)
        }),
        want("INVALID_ORDER_ID", format!("items[0]: {ZERO_ORDER_ID}")),
    );
    add(
        "batch_create item symbol_id 0 and a later item's market FOK",
        Box::pin(async move {
            let mut first = limit(CreateSide::Buy, None);
            first.symbol_id = Some(0);
            let mut second = market(CreateSide::Buy);
            second.time_in_force = Some(CreateTimeInForce::Fok);
            done(
                o.batch_create(vec![first, second], SubAccountScope::Default, None)
                    .await,
            )
        }),
        rule(
            "symbol_id must be non-zero when supplied",
            "items[0].symbol_id",
            "required",
        ),
    );
    add(
        "batch_replace the same order ID twice",
        Box::pin(async move {
            let items = vec![
                replace_item(OrderKey::OrderId("ord_9".into())),
                replace_item(OrderKey::OrderId("ord_9".into())),
            ];
            done(
                o.batch_replace(items, PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            rule(
                "batch_replace items must each name another order: item 1 names one an earlier item names",
                "",
                "batch_replace_orders.unique_targets",
            ),
            "each item target must be unique within a batch",
        ),
    );
    add(
        "batch_replace the same bad client order ID twice",
        Box::pin(async move {
            let items = vec![
                replace_item(OrderKey::ClientOrderId("bad id!".into())),
                replace_item(OrderKey::ClientOrderId("bad id!".into())),
            ];
            done(
                o.batch_replace(items, PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            rule(
                "batch_replace items must each name another order: item 1 names one an earlier item names",
                "",
                "batch_replace_orders.unique_targets",
            ),
            "each item target must be unique within a batch",
        ),
    );
    add(
        "batch_replace a repeated order and a zero price",
        Box::pin(async move {
            let mut first = replace_item(OrderKey::OrderId("ord_9".into()));
            first.new_price = Some(px("0"));
            let items = vec![first, replace_item(OrderKey::OrderId("ord_9".into()))];
            done(
                o.batch_replace(items, PAIR, SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        with_detail(
            rule(
                "batch_replace items must each name another order: item 1 names one an earlier item names",
                "",
                "batch_replace_orders.unique_targets",
            ),
            "each item target must be unique within a batch",
        ),
    );
    add(
        "batch_replace no items on an unlisted market",
        Box::pin(async move {
            done(
                o.batch_replace(vec![], UNLISTED, SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            rule(
                "batch_replace requires at least one item",
                "items",
                "repeated.min_items",
            ),
            AT_LEAST_ONE_ITEM,
        ),
    );
    add(
        "triggers.cancel_all six trigger types",
        Box::pin(async move { done(t.cancel_all(six_trigger_types(None)).await) }),
        with_detail(
            rule(
                "triggers.cancel_all accepts at most 5 trigger_types; received 6",
                "trigger_types",
                "repeated.max_items",
            ),
            "must contain no more than 5 item(s)",
        ),
    );
    add(
        "triggers.cancel_all request_id and six trigger types",
        Box::pin(async move { done(t.cancel_all(six_trigger_types(bad_id())).await) }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "triggers.batch_cancel duplicate and sub-account 0",
        Box::pin(async move {
            done(
                t.batch_cancel(
                    vec!["trg_2".into(), "trg_2".into()],
                    SubAccountScope::Id(0),
                    None,
                )
                .await,
            )
        }),
        with_detail(
            rule(
                "duplicate trigger_id \"trg_2\" in batch_cancel",
                "trigger_ids",
                "repeated.unique",
            ),
            UNIQUE_ITEMS,
        ),
    );
    add(
        "triggers.batch_cancel sub-account 0 alone",
        Box::pin(async move {
            done(
                t.batch_cancel(vec!["trg_2".into()], SubAccountScope::Id(0), None)
                    .await,
            )
        }),
        want(
            "INVALID_ARGUMENT",
            "subaccount_id must be a non-zero ID, not 0",
        ),
    );
    // A sub-account of 0 is the handler's check: it answers after the
    // request's own fields.
    add(
        "modify sub-account 0 and new_price 0",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.subaccount_id = SubAccountScope::Id(0);
            p.new_price = Some(px("0"));
            done(o.modify(p).await)
        }),
        with_detail(
            rule(
                "new_price must be positive; leave it None to keep the order's price",
                "new_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "cancel_all sub-account 0 and request_id",
        Box::pin(async move {
            done(
                o.cancel_all_with(CancelAllOpts {
                    subaccount_id: SubAccountScope::Id(0),
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "cancel_all_after sub-account 0 and request_id",
        Box::pin(async move {
            done(
                o.cancel_all_after_with(CancelAllAfterOpts {
                    timeout_sec: 30,
                    subaccount_id: SubAccountScope::Id(0),
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "batch_cancel sub-account 0 and request_id",
        Box::pin(async move {
            done(
                o.batch_cancel(vec![cancel_item("ord_9")], SubAccountScope::Id(0), bad_id())
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "triggers.cancel_all sub-account 0 and request_id",
        Box::pin(async move {
            done(
                t.cancel_all(CancelAllTriggersOpts {
                    subaccount_id: SubAccountScope::Id(0),
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "triggers.modify sub-account 0 and trigger_id 0",
        Box::pin(async move {
            let mut p = modify_trigger();
            p.trigger_id = "trg_1".into();
            p.subaccount_id = SubAccountScope::Id(0);
            done(t.modify(p).await)
        }),
        with_detail(
            rule(ZERO_TRIGGER_ID, "trigger_id", "fixed64.gt"),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "triggers.modify trigger_id 0 and an unlisted symbol",
        Box::pin(async move {
            let mut p = modify_trigger();
            p.trigger_id = "trg_1".into();
            p.symbol = Some(UNLISTED.into());
            done(t.modify(p).await)
        }),
        with_detail(
            rule(ZERO_TRIGGER_ID, "trigger_id", "fixed64.gt"),
            GREATER_THAN_ZERO,
        ),
    );
    // The Triggers API codes a request validation refusal with its first
    // violation that has a precise code: a later field's precise code
    // answers before the trigger ID's `ERROR_CODE_VALIDATION_ERROR`.
    add(
        "triggers.modify trigger_id 0 and a zero trigger_price",
        Box::pin(async move {
            let mut p = modify_trigger();
            p.trigger_id = "trg_1".into();
            p.trigger_price = Some(px("0"));
            done(t.modify(p).await)
        }),
        with_detail(
            want_at(
                "TRIGGER_PRICE_INVALID",
                "trigger_price must be positive",
                "trigger_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "triggers.modify trigger_id 0 and a trailing distance of 0 ticks",
        Box::pin(async move {
            let mut p = modify_trigger();
            p.trigger_id = "trg_1".into();
            p.trailing_distance_bps = None;
            p.trailing_distance_ticks = Some(0);
            done(t.modify(p).await)
        }),
        with_detail(
            want_at(
                "TRAILING_DISTANCE_INVALID",
                "trailing_distance_ticks must be positive",
                "trailing_distance_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "triggers.modify trigger_id 0 and a trailing distance of 0 bps",
        Box::pin(async move {
            let mut p = modify_trigger();
            p.trigger_id = "trg_1".into();
            p.trailing_distance_bps = Some(0);
            done(t.modify(p).await)
        }),
        with_detail(
            want_at(
                "TRAILING_DISTANCE_INVALID",
                "trailing_distance_bps must be between 1 and 10000",
                "trailing_distance_bps",
                "int32.gte_lte",
            ),
            ONE_TO_10000,
        ),
    );
    add(
        "triggers.modify trigger_id 0 and a negative slippage cap",
        Box::pin(async move {
            let mut p = modify_trigger();
            p.trigger_id = "trg_1".into();
            p.max_slippage_bps = Some(-1);
            done(t.modify(p).await)
        }),
        with_detail(
            want_at(
                "SLIPPAGE_BPS_INVALID",
                "max_slippage_bps must be non-negative",
                "max_slippage_bps",
                "int32.gte",
            ),
            AT_LEAST_ZERO,
        ),
    );
    add(
        "triggers.modify trigger_id 0 and a negative slippage cap in ticks",
        Box::pin(async move {
            let mut p = modify_trigger();
            p.trigger_id = "trg_1".into();
            p.max_slippage_ticks = Some(-1);
            done(t.modify(p).await)
        }),
        with_detail(
            want_at(
                "SLIPPAGE_TICKS_INVALID",
                "max_slippage_ticks must be non-negative",
                "max_slippage_ticks",
                "int64.gte",
            ),
            AT_LEAST_ZERO,
        ),
    );
    add(
        "triggers.modify trigger_id 0 and nothing to change",
        Box::pin(async move {
            let mut p = modify_trigger();
            p.trigger_id = "trg_1".into();
            p.trailing_distance_bps = None;
            done(t.modify(p).await)
        }),
        with_detail(
            rule(ZERO_TRIGGER_ID, "trigger_id", "fixed64.gt"),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "triggers.resume_with trigger_id 0 and an unlisted symbol",
        Box::pin(async move {
            done(
                t.resume_with(ResumeTriggerParams {
                    trigger_id: "trg_1".into(),
                    subaccount_id: SubAccountScope::Default,
                    symbol: Some(UNLISTED.into()),
                    symbol_id: None,
                })
                .await,
            )
        }),
        with_detail(
            rule(ZERO_TRIGGER_ID, "trigger_id", "fixed64.gt"),
            GREATER_THAN_ZERO,
        ),
    );
    // A trigger's shape is checked before its schema, its sub-account and
    // its market: a TWAP's window, a POV's side, fee asset and STP mode.
    add(
        "triggers.create TWAP of 999 ms on an unlisted market",
        Box::pin(async move {
            let mut p = trigger(
                CreateTriggerType::Twap,
                CreateSide::Buy,
                CreateOrderType::Market,
            );
            p.symbol = UNLISTED.into();
            p.twap_duration_ms = Some(999);
            done(t.create(p).await)
        }),
        want_at(
            "TWAP_DURATION_INVALID",
            "twap_duration_ms 999 is below the minimum 1000",
            "trigger.twap.duration_ms",
            "range",
        ),
    );
    add(
        "triggers.create TWAP slice longer than its duration on an unlisted market",
        Box::pin(async move {
            let mut p = trigger(
                CreateTriggerType::Twap,
                CreateSide::Buy,
                CreateOrderType::Market,
            );
            p.symbol = UNLISTED.into();
            p.twap_slice_interval_ms = Some(120_000);
            done(t.create(p).await)
        }),
        want_at(
            "TWAP_INTERVAL_INVALID",
            "twap_slice_interval_ms must not exceed twap_duration_ms",
            "trigger.twap.slice_interval_ms",
            "range",
        ),
    );
    add(
        "triggers.create sell POV with a base fee on an unlisted market",
        Box::pin(async move {
            let mut p = trigger(
                CreateTriggerType::Pov,
                CreateSide::Sell,
                CreateOrderType::Limit,
            );
            p.symbol = UNLISTED.into();
            p.fee_asset = Some(FeeAsset::Base);
            done(t.create(p).await)
        }),
        want_at(
            "FEE_ASSET_NOT_ALLOWED",
            "fee_asset=base is only valid for BUY triggers",
            "trigger.fee_asset",
            "sell_quote_only",
        ),
    );
    add(
        "triggers.create POV with an STP label on an unlisted market",
        Box::pin(async move {
            let mut p = trigger(
                CreateTriggerType::Pov,
                CreateSide::Buy,
                CreateOrderType::Limit,
            );
            p.symbol = UNLISTED.into();
            p.self_trade_prevention_mode = Some("none".into());
            done(t.create(p).await)
        }),
        with_detail(
            want_at(
                "INVALID_STP_MODE",
                "self_trade_prevention_mode must be expire_taker, expire_maker, expire_both, or decrement",
                "trigger.self_trade_prevention_mode",
                "enum.defined_only",
            ),
            "value must be one of the defined enum values",
        ),
    );

    // Two validation-rule mistakes: the server's order.
    add(
        "batch_create request_id and an item without a size",
        Box::pin(async move {
            let mut item = limit(CreateSide::Buy, None);
            item.quantity = None;
            done(
                o.batch_create(vec![item], SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        rule(REQUEST_ID_CHARSET, "request_id", "format"),
    );
    add(
        "batch_create no items and request_id",
        Box::pin(async move {
            done(
                o.batch_create(vec![], SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        rule(REQUEST_ID_CHARSET, "request_id", "format"),
    );
    add(
        "batch_cancel no items and request_id",
        Box::pin(async move {
            done(
                o.batch_cancel(vec![], SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "batch_replace no items and request_id",
        Box::pin(async move {
            done(
                o.batch_replace(vec![], PAIR, SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "batch_replace request_id and an item without a patch",
        Box::pin(async move {
            let mut item = replace_item(OrderKey::OrderId("ord_9".into()));
            item.new_price = None;
            done(
                o.batch_replace(vec![item], PAIR, SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "batch_replace item new_qty 0 before a later item without a patch",
        Box::pin(async move {
            let mut first = replace_item(OrderKey::OrderId("ord_9".into()));
            first.new_qty = Some(zero_qty(QuantityDomain::OrderBase, 8));
            let mut second = replace_item(OrderKey::OrderId("ord_8".into()));
            second.new_price = None;
            done(
                o.batch_replace(vec![first, second], PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        with_detail(
            rule(
                "new_qty must be positive; leave it None to keep the order's quantity",
                "items[0].new_qty_scaled",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "triggers.batch_cancel no ids and request_id",
        Box::pin(async move {
            done(
                t.batch_cancel(vec![], SubAccountScope::Default, bad_id())
                    .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "triggers.batch_cancel request_id and a duplicate",
        Box::pin(async move {
            done(
                t.batch_cancel(
                    vec!["trg_2".into(), "trg_2".into()],
                    SubAccountScope::Default,
                    bad_id(),
                )
                .await,
            )
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "triggers.batch_cancel a zero before a later duplicate",
        Box::pin(async move {
            done(
                t.batch_cancel(
                    vec!["trg_1".into(), "trg_2".into(), "trg_2".into()],
                    SubAccountScope::Default,
                    None,
                )
                .await,
            )
        }),
        with_detail(
            rule(
                "duplicate trigger_id \"trg_2\" in batch_cancel",
                "trigger_ids",
                "repeated.unique",
            ),
            UNIQUE_ITEMS,
        ),
    );
    add(
        "modify without a patch and request_id",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_price = None;
            p.request_id = bad_id();
            done(o.modify(p).await)
        }),
        with_detail(
            rule(
                "modify requires new_price, new_qty, new_attached_risk, and/or clear_attached_risk",
                "",
                "modify_order.patch_required",
            ),
            "at least one of new_price_ticks, new_qty_scaled, or new_attached_risk must be set",
        ),
    );
    add(
        "modify new_price 0 and request_id",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("ord_9".into()));
            p.new_price = Some(px("0"));
            p.request_id = bad_id();
            done(o.modify(p).await)
        }),
        with_detail(
            rule(REQUEST_ID_CHARSET, "request_id", "string.pattern"),
            ID_PATTERN,
        ),
    );
    add(
        "cancel_all zero symbol_id and request_id",
        Box::pin(async move {
            done(
                o.cancel_all_with(CancelAllOpts {
                    symbol_ids: vec![0],
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            rule(
                "orders.cancel_all symbol_ids must be positive",
                "symbol_ids[0]",
                "uint32.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    add(
        "triggers.cancel_all zero symbol_id and request_id",
        Box::pin(async move {
            done(
                t.cancel_all(CancelAllTriggersOpts {
                    symbol_ids: vec![0],
                    request_id: bad_id(),
                    ..Default::default()
                })
                .await,
            )
        }),
        with_detail(
            rule(
                "triggers.cancel_all symbol_ids must be positive",
                "symbol_ids[0]",
                "uint32.gt",
            ),
            GREATER_THAN_ZERO,
        ),
    );
    cases
}

/// A request with two mistakes is refused for the one the server answers
/// first, with that mistake's own code: request validation's order (a
/// message's own rules, its oneofs, then its fields in declaration order,
/// item by item), then the handler's. A mistake that cannot reach the wire
/// (a label, an ID that does not decode) keeps its own refusal where it is
/// found. Nothing is sent.
#[tokio::test]
async fn a_request_with_two_mistakes_is_refused_for_the_one_the_server_names_first() {
    let (client, seen, _http) = client().await;
    let mut failures = Vec::new();
    let mut expected_sent = 0;
    for case in two_mistake_create_cases() {
        let before = seen.lock().unwrap().len();
        let item = in_item(&case.want, 0);
        for (path, result, want) in [
            (
                "create",
                done(client.orders.create(case.params.clone()).await),
                &case.want,
            ),
            (
                "preview",
                done(client.orders.preview(preview(&case.params)).await),
                &case.want,
            ),
            (
                "batch_create",
                done(
                    client
                        .orders
                        .batch_create(vec![case.params.clone()], SubAccountScope::Default, None)
                        .await,
                ),
                &item,
            ),
        ] {
            if path == "batch_create" && answered_per_item(&case.name) {
                continue;
            }
            if let Some(why) = mismatch(result, want) {
                failures.push(format!("{path} {}: {why}", case.name));
            }
        }
        if answered_per_item(&case.name) {
            expected_sent += 1;
            if !sent_one_batch_create(&seen, before) {
                failures.push(format!("batch_create {}: not sent", case.name));
            }
        }
    }
    for (name, call, want) in two_mistake_other_cases(&client) {
        if let Some(why) = mismatch(call.await, &want) {
            failures.push(format!("{name}: {why}"));
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.len() == expected_sent,
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}

/// A preview is refused before sending exactly as a create is, with the
/// same code, message and violation: the API checks a preview with a
/// create's one order check.
#[tokio::test]
async fn a_preview_is_refused_exactly_as_a_create() {
    let (client, seen, _http) = client().await;
    let mut orders: Vec<(String, CreateOrderParams)> = create_cases()
        .into_iter()
        .map(|(name, params, _)| (name, params))
        .collect();
    for case in schema_create_cases()
        .into_iter()
        .chain(two_mistake_create_cases())
    {
        orders.push((case.name, case.params));
    }
    let mut failures = Vec::new();
    for (name, params) in orders {
        let created = client.orders.create(params.clone()).await.map(|_| ());
        let previewed = client.orders.preview(preview(&params)).await.map(|_| ());
        let (Err(created), Err(previewed)) = (created, previewed) else {
            failures.push(format!("{name}: not both refused"));
            continue;
        };
        if format!("{created:?}") != format!("{previewed:?}") {
            failures.push(format!("{name}: preview {previewed:?}, create {created:?}"));
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}

const SUB_ZERO: &str = "subaccount_id must be a non-zero ID, not 0";

/// A sub-account of 0 is refused where the server authorizes it: after the
/// request's schema and before its handler's checks, a pair lookup included;
/// on a create, before the order. Alone, or before a handler's mistake, it
/// keeps its uncoded refusal (`None` below); after a schema mistake, that
/// mistake answers. Nothing is sent.
#[tokio::test]
async fn a_sub_account_of_0_answers_after_the_schema_and_before_the_handler() {
    use CreateOrderType::{Limit, Market};
    use CreateSide::{Buy, Sell};
    use CreateTriggerType::{Pov, StopLoss, TrailingStop as Trailing};
    let (client, seen, _http) = client().await;
    let o = &client.orders;
    let t = &client.triggers;
    let zero = SubAccountScope::Id(0);
    let mut calls: Vec<(&str, Call<'_>, Option<Want>)> = Vec::new();
    let mut add = |name, call, want| calls.push((name, call, want));

    // Orders.
    let create = |mut p: CreateOrderParams| -> Call<'_> {
        p.subaccount_id = zero;
        Box::pin(async move { done(o.create(p).await) })
    };
    let preview_of = |p: CreateOrderParams| -> Call<'_> {
        let mut v = preview(&p);
        v.subaccount_id = zero;
        Box::pin(async move { done(o.preview(v).await) })
    };
    add("create alone", create(limit(Buy, None)), None);
    let mut p = limit(Buy, None);
    p.symbol = UNLISTED.into();
    add("create on an unlisted market", create(p.clone()), None);
    add("preview on an unlisted market", preview_of(p), None);
    let mut p = limit(Buy, None);
    p.quantity = Some(zero_qty(QuantityDomain::OrderBase, 8));
    add("create with a zero qty", create(p.clone()), None);
    // A preview authorizes its sub-account first, as a create does.
    add("preview with a zero qty", preview_of(p), None);
    let mut p = market(Sell);
    p.market_max_slippage = Some(MaxSlippage::Bps(10_000));
    add("preview a sell with a cap of 10000", preview_of(p), None);
    let modify_with = |edit: fn(&mut ModifyOrderParams)| -> Call<'_> {
        let mut p = modify(OrderKey::OrderId("ord_9".into()));
        p.subaccount_id = zero;
        edit(&mut p);
        Box::pin(async move { done(o.modify(p).await) })
    };
    add(
        "modify on an unlisted market",
        modify_with(|p| p.symbol = UNLISTED.into()),
        None,
    );
    add(
        "modify with a zero new_price",
        modify_with(|p| p.new_price = Some(px("0"))),
        Some(with_detail(
            rule(
                "new_price must be positive; leave it None to keep the order's price",
                "new_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        )),
    );
    let batch_create = |item: CreateOrderParams, request_id: Option<String>| -> Call<'_> {
        Box::pin(async move { done(o.batch_create(vec![item], zero, request_id).await) })
    };
    let mut p = limit(Buy, None);
    p.quantity = Some(zero_qty(QuantityDomain::OrderBase, 8));
    add(
        "batch_create an item with a zero qty",
        batch_create(p, None),
        None,
    );
    let mut p = limit(Buy, None);
    p.symbol = UNLISTED.into();
    add(
        "batch_create an item on an unlisted market",
        batch_create(p, None),
        None,
    );
    add(
        "batch_create with a bad request_id",
        batch_create(limit(Buy, None), Some("bad id".into())),
        Some(rule(REQUEST_ID_CHARSET, "request_id", "format")),
    );
    add(
        "batch_replace on an unlisted market",
        Box::pin(async move {
            let items = vec![replace_item(OrderKey::OrderId("ord_9".into()))];
            done(o.batch_replace(items, UNLISTED, zero, None).await)
        }),
        None,
    );
    add(
        "batch_replace an item with a zero new_price",
        Box::pin(async move {
            let mut item = replace_item(OrderKey::OrderId("ord_9".into()));
            item.new_price = Some(px("0"));
            done(o.batch_replace(vec![item], PAIR, zero, None).await)
        }),
        Some(with_detail(
            rule(
                "new_price must be positive; leave it None to keep the order's price",
                "items[0].new_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        )),
    );

    // Triggers.
    let create_trigger = |mut p: CreateTriggerParams| -> Call<'_> {
        p.subaccount_id = zero;
        Box::pin(async move { done(t.create(p).await) })
    };
    let mut p = trigger(StopLoss, Sell, Market);
    p.symbol = UNLISTED.into();
    add("trigger on an unlisted market", create_trigger(p), None);
    let mut p = trigger(StopLoss, Sell, Market);
    p.qty = zero_qty(QuantityDomain::OrderBase, 8);
    add(
        "trigger with a zero qty",
        create_trigger(p),
        Some(want("TRIGGER_QTY_INVALID", "qty must be positive")),
    );
    let mut p = trigger(StopLoss, Sell, Market);
    p.fee_asset = Some(FeeAsset::Base);
    add("sell stop with a base fee", create_trigger(p), None);
    let mut p = trigger(Pov, Sell, Limit);
    p.fee_asset = Some(FeeAsset::Base);
    add(
        "sell POV with a base fee",
        create_trigger(p),
        Some(want_at(
            "FEE_ASSET_NOT_ALLOWED",
            "fee_asset=base is only valid for BUY triggers",
            "trigger.fee_asset",
            "sell_quote_only",
        )),
    );
    let mut p = trigger(Trailing, Sell, Market);
    p.limit_price = Some(px("90"));
    add("sell trailing with a limit", create_trigger(p), None);
    let mut p = trigger(Trailing, Buy, Market);
    p.limit_price = None;
    add("buy trailing without a limit", create_trigger(p), None);
    let mut p = trigger(Trailing, Sell, Market);
    p.trailing_distance_bps = Some(10_000);
    add("sell trailing distance of 10000", create_trigger(p), None);
    let mut p = trigger(Trailing, Sell, Market);
    p.max_slippage_bps = Some(10_000);
    add("trailing cap of 10000", create_trigger(p), None);
    let create_oco = |mut p: CreateOcoParams| -> Call<'_> {
        p.subaccount_id = zero;
        Box::pin(async move { done(t.create_oco(p).await) })
    };
    let mut p = oco();
    p.self_trade_prevention_mode = Some("decrement".into());
    add("OCO with decrement", create_oco(p), None);
    let mut p = oco();
    p.take_profit.trigger_price_source = Some("mark".into());
    add("OCO with a mark leg", create_oco(p), None);
    let mut p = oco();
    p.symbol = UNLISTED.into();
    add("OCO on an unlisted market", create_oco(p), None);
    let modify_trigger_with = |edit: fn(&mut ModifyTriggerParams)| -> Call<'_> {
        let mut p = modify_trigger();
        p.subaccount_id = zero;
        edit(&mut p);
        Box::pin(async move { done(t.modify(p).await) })
    };
    add(
        "trigger modify with nothing to change",
        modify_trigger_with(|p| p.trailing_distance_bps = None),
        None,
    );
    add(
        "trigger modify on an unlisted market",
        modify_trigger_with(|p| p.symbol = Some(UNLISTED.into())),
        None,
    );
    add(
        "trigger modify of trigger 0",
        modify_trigger_with(|p| p.trigger_id = "trg_1".into()),
        Some(with_detail(
            rule(ZERO_TRIGGER_ID, "trigger_id", "fixed64.gt"),
            GREATER_THAN_ZERO,
        )),
    );

    let mut failures = Vec::new();
    for (name, call, want) in calls {
        let result = call.await;
        let why = match want {
            Some(want) => mismatch(result, &want),
            None => match result {
                Err(Error::Validation(message)) if message == SUB_ZERO => None,
                other => Some(format!("want the sub-account's refusal, got {other:?}")),
            },
        };
        if let Some(why) = why {
            failures.push(format!("{name}: {why}"));
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}

/// A trigger's label the contract's schema checks as a defined enum (its STP
/// mode, a trigger price source) is refused at its field's place in request
/// validation: after an earlier field's mistake, before a later field's, and
/// before the sub-account and the pair lookup, which come after the schema.
/// A `mark` source, which the schema allows, is refused after the
/// sub-account. Nothing is sent.
#[tokio::test]
async fn a_trigger_label_is_refused_at_its_field_before_the_sub_account_and_the_market() {
    use CreateOrderType::Market;
    use CreateSide::{Buy, Sell};
    use CreateTriggerType::{StopLoss, TrailingStop};
    const STP: &str =
        "self_trade_prevention_mode must be expire_taker, expire_maker, expire_both, or decrement";
    const SOURCE: &str = "trigger_price_source must be last or index";
    const TP_SOURCE: &str = "take_profit trigger_price_source must be last or index";
    let (client, seen, _http) = client().await;
    let t = &client.triggers;
    let zero = SubAccountScope::Id(0);
    let mut calls: Vec<(&str, Call<'_>, Option<Want>)> = Vec::new();
    let mut add = |name, call, want| calls.push((name, call, want));
    let stp_want = || {
        Some(with_detail(
            want_at(
                "INVALID_STP_MODE",
                STP,
                "trigger.self_trade_prevention_mode",
                "enum.defined_only",
            ),
            "value must be one of the defined enum values",
        ))
    };
    let oco_stp_want = || {
        Some(with_detail(
            want_at(
                "INVALID_STP_MODE",
                STP,
                "oco.self_trade_prevention_mode",
                "enum.defined_only",
            ),
            "value must be one of the defined enum values",
        ))
    };
    let source_want = || Some(want("TRIGGER_PRICE_SOURCE_UNSUPPORTED", SOURCE));
    let tp_source_want = || Some(want("TRIGGER_PRICE_SOURCE_UNSUPPORTED", TP_SOURCE));

    // Trigger create: `self_trade_prevention_mode` is field 4 of the intent,
    // after `qty_scaled` (2) and before `client_trigger_id` (5); a stop's
    // `trigger_price_source` is field 4 of its strategy, after its trigger
    // price (1); a trailing stop's is field 8, after its distance (1, 2).
    let create = |edit: &dyn Fn(&mut CreateTriggerParams)| -> Call<'_> {
        let mut p = trigger(StopLoss, Sell, Market);
        edit(&mut p);
        Box::pin(async move { done(t.create(p).await) })
    };
    let bad_stp = |p: &mut CreateTriggerParams| p.self_trade_prevention_mode = Some("none".into());
    let bad_source = |p: &mut CreateTriggerParams| p.trigger_price_source = Some("book".into());
    add(
        "triggers.create STP label on an unlisted market",
        create(&|p| {
            bad_stp(p);
            p.symbol = UNLISTED.into();
        }),
        stp_want(),
    );
    add(
        "triggers.create STP label with sub-account 0",
        create(&|p| {
            bad_stp(p);
            p.subaccount_id = zero;
        }),
        stp_want(),
    );
    add(
        "triggers.create STP label and an earlier zero qty",
        create(&|p| {
            bad_stp(p);
            p.qty = zero_qty(QuantityDomain::OrderBase, 8);
        }),
        Some(want("TRIGGER_QTY_INVALID", "qty must be positive")),
    );
    add(
        "triggers.create STP label and a later empty client_trigger_id",
        create(&|p| {
            bad_stp(p);
            p.client_trigger_id = String::new();
        }),
        stp_want(),
    );
    add(
        "triggers.create STP label and a later bad trigger price source",
        create(&|p| {
            bad_stp(p);
            bad_source(p);
            p.symbol = UNLISTED.into();
        }),
        stp_want(),
    );
    add(
        "triggers.create source label on an unlisted market",
        create(&|p| {
            bad_source(p);
            p.symbol = UNLISTED.into();
        }),
        source_want(),
    );
    add(
        "triggers.create source label with sub-account 0",
        create(&|p| {
            bad_source(p);
            p.subaccount_id = zero;
        }),
        source_want(),
    );
    add(
        "triggers.create source label and an earlier zero trigger price",
        create(&|p| {
            bad_source(p);
            p.trigger_price = Some(px("0"));
        }),
        Some(want(
            "TRIGGER_PRICE_INVALID",
            "trigger_price must be positive",
        )),
    );
    add(
        "triggers.create source label and an earlier empty client_trigger_id",
        create(&|p| {
            bad_source(p);
            p.client_trigger_id = String::new();
        }),
        Some(want(
            "CLIENT_TRIGGER_ID_INVALID",
            "client_trigger_id is required and must remain stable across retries",
        )),
    );
    let trailing = |edit: &dyn Fn(&mut CreateTriggerParams)| -> Call<'_> {
        let mut p = trigger(TrailingStop, Sell, Market);
        edit(&mut p);
        Box::pin(async move { done(t.create(p).await) })
    };
    add(
        "triggers.create trailing source label and an earlier zero distance",
        trailing(&|p| {
            bad_source(p);
            p.trailing_distance_bps = None;
            p.trailing_distance_ticks = Some(0);
        }),
        Some(want(
            "TRAILING_DISTANCE_INVALID",
            "trailing_distance_ticks must be positive",
        )),
    );
    add(
        "triggers.create trailing source label on an unlisted market",
        trailing(&|p| {
            bad_source(p);
            p.symbol = UNLISTED.into();
        }),
        source_want(),
    );
    // `mark` is a source the schema allows: its refusal is the handler's.
    add(
        "triggers.create mark source with sub-account 0",
        create(&|p| {
            p.trigger_price_source = Some("mark".into());
            p.subaccount_id = zero;
        }),
        None,
    );
    add(
        "triggers.create mark source alone",
        create(&|p| p.trigger_price_source = Some("mark".into())),
        Some(want(
            "TRIGGER_PRICE_SOURCE_UNSUPPORTED",
            "trigger_price_source mark is not supported: spot markets have no mark price",
        )),
    );
    let mut p = trigger(StopLoss, Buy, Market);
    p.trigger_price_source = Some("mark".into());
    p.symbol = UNLISTED.into();
    add(
        "triggers.create mark source on an unlisted market",
        Box::pin(async move { done(t.create(p).await) }),
        Some(want("UNKNOWN_SYMBOL", UNKNOWN_SYMBOL_MSG)),
    );

    // OCO create: `self_trade_prevention_mode` is field 4 of the intent,
    // after `qty_scaled` (3) and before `client_list_id` (5) and the legs
    // (6, 7); a leg's `trigger_price_source` is its field 3, after its
    // trigger price (1).
    let create_oco = |edit: &dyn Fn(&mut CreateOcoParams)| -> Call<'_> {
        let mut p = oco();
        edit(&mut p);
        Box::pin(async move { done(t.create_oco(p).await) })
    };
    let oco_stp = |p: &mut CreateOcoParams| p.self_trade_prevention_mode = Some("none".into());
    let tp_source =
        |p: &mut CreateOcoParams| p.take_profit.trigger_price_source = Some("book".into());
    add(
        "triggers.create_oco STP label on an unlisted market",
        create_oco(&|p| {
            oco_stp(p);
            p.symbol = UNLISTED.into();
        }),
        oco_stp_want(),
    );
    add(
        "triggers.create_oco STP label with sub-account 0",
        create_oco(&|p| {
            oco_stp(p);
            p.subaccount_id = zero;
        }),
        oco_stp_want(),
    );
    add(
        "triggers.create_oco STP label and an earlier zero qty",
        create_oco(&|p| {
            oco_stp(p);
            p.qty = zero_qty(QuantityDomain::OrderBase, 8);
        }),
        Some(with_detail(
            want_at(
                "TRIGGER_QTY_INVALID",
                "qty must be positive",
                "oco.qty_scaled",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        )),
    );
    add(
        "triggers.create_oco STP label and a later bad client_list_id",
        create_oco(&|p| {
            oco_stp(p);
            p.client_list_id = "bad id".into();
        }),
        oco_stp_want(),
    );
    add(
        "triggers.create_oco STP label and a later zero take-profit trigger price",
        create_oco(&|p| {
            oco_stp(p);
            p.take_profit.trigger_price = px("0");
        }),
        oco_stp_want(),
    );
    add(
        "triggers.create_oco take-profit source label on an unlisted market",
        create_oco(&|p| {
            tp_source(p);
            p.symbol = UNLISTED.into();
        }),
        tp_source_want(),
    );
    add(
        "triggers.create_oco take-profit source label with sub-account 0",
        create_oco(&|p| {
            tp_source(p);
            p.subaccount_id = zero;
        }),
        tp_source_want(),
    );
    add(
        "triggers.create_oco take-profit source label and an earlier zero take-profit trigger price",
        create_oco(&|p| {
            tp_source(p);
            p.take_profit.trigger_price = px("0");
        }),
        Some(with_detail(
            want_at(
                "TRIGGER_PRICE_INVALID",
                "take_profit trigger_price must be positive",
                "oco.take_profit.trigger_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        )),
    );
    add(
        "triggers.create_oco take-profit source label and a later zero stop-loss trigger price",
        create_oco(&|p| {
            tp_source(p);
            p.stop_loss.trigger_price = px("0");
        }),
        tp_source_want(),
    );
    add(
        "triggers.create_oco take-profit source label and an earlier bad client_list_id",
        create_oco(&|p| {
            tp_source(p);
            p.client_list_id = "bad id".into();
        }),
        Some(with_detail(
            want_at(
                "CLIENT_LIST_ID_INVALID",
                "client_list_id contains invalid characters; allowed: A-Z a-z 0-9 . _ : / -",
                "oco.client_list_id",
                "string.pattern",
            ),
            ID_PATTERN,
        )),
    );

    // On a market the catalog does not list, a mistake of the schema that
    // needs no pair answers as it does on a listed one: at its field, with
    // the labels, before the sub-account and the lookup. Each probe has an
    // earlier pair-free mistake and a later label.
    // Prices on an unlisted market are bound to no market: one bound to
    // another market is the SDK's own refusal.
    let free = |decimal: &str| Price::from_decimal_str(decimal, None).unwrap();
    let unlisted = |p: &mut CreateTriggerParams| {
        p.symbol = UNLISTED.into();
        if p.trigger_price.is_some() {
            p.trigger_price = Some(free("90"));
        }
    };
    let limit_child = |p: &mut CreateTriggerParams| {
        p.order_type = CreateOrderType::Limit;
        p.limit_price = None;
    };
    const NO_LIMIT: &str = "limit trigger requires limit_price";
    add(
        "triggers.create zero qty and a later STP label on an unlisted market",
        create(&|p| {
            p.qty = zero_qty(QuantityDomain::OrderBase, 8);
            bad_stp(p);
            unlisted(p);
        }),
        Some(want("TRIGGER_QTY_INVALID", "qty must be positive")),
    );
    add(
        "triggers.create empty client_trigger_id and a later source label on an unlisted market",
        create(&|p| {
            p.client_trigger_id = String::new();
            bad_source(p);
            unlisted(p);
        }),
        Some(want(
            "CLIENT_TRIGGER_ID_INVALID",
            "client_trigger_id is required and must remain stable across retries",
        )),
    );
    add(
        "triggers.create zero trigger price and a later source label on an unlisted market",
        create(&|p| {
            bad_source(p);
            unlisted(p);
            p.trigger_price = Some(free("0"));
        }),
        Some(want(
            "TRIGGER_PRICE_INVALID",
            "trigger_price must be positive",
        )),
    );
    add(
        "triggers.create limit child without its price and a later source label on an unlisted market",
        create(&|p| {
            limit_child(p);
            bad_source(p);
            unlisted(p);
        }),
        Some(want("BAD_PRICE", NO_LIMIT)),
    );
    add(
        "triggers.create limit child without its price and a later source label",
        create(&|p| {
            limit_child(p);
            bad_source(p);
        }),
        Some(want("BAD_PRICE", NO_LIMIT)),
    );
    add(
        "triggers.create trailing zero distance and a later source label on an unlisted market",
        trailing(&|p| {
            p.trailing_distance_bps = None;
            p.trailing_distance_ticks = Some(0);
            bad_source(p);
            unlisted(p);
        }),
        Some(want(
            "TRAILING_DISTANCE_INVALID",
            "trailing_distance_ticks must be positive",
        )),
    );
    add(
        "triggers.create zero qty on an unlisted market",
        create(&|p| {
            p.qty = zero_qty(QuantityDomain::OrderBase, 8);
            unlisted(p);
        }),
        Some(want("TRIGGER_QTY_INVALID", "qty must be positive")),
    );
    // A Quantity cannot be malformed: it is parsed when built. Its scale is
    // checked against the pair, so on an unlisted market a zero quantity at
    // another scale answers for being zero.
    add(
        "triggers.create zero qty at another scale on an unlisted market",
        create(&|p| {
            p.qty = zero_qty(QuantityDomain::OrderBase, 6);
            unlisted(p);
        }),
        Some(want("TRIGGER_QTY_INVALID", "qty must be positive")),
    );
    add(
        "triggers.create zero qty with sub-account 0 on an unlisted market",
        create(&|p| {
            p.qty = zero_qty(QuantityDomain::OrderBase, 8);
            p.subaccount_id = zero;
            unlisted(p);
        }),
        Some(want("TRIGGER_QTY_INVALID", "qty must be positive")),
    );
    // A TWAP's, ladder's or POV's strategy needs no pair either.
    let strategy =
        |trigger_type: CreateTriggerType, edit: &dyn Fn(&mut CreateTriggerParams)| -> Call<'_> {
            let mut p = trigger(trigger_type, Buy, CreateOrderType::Limit);
            p.symbol = UNLISTED.into();
            p.limit_price = p.limit_price.as_ref().map(|_| free("100"));
            p.ladder_price_min = p.ladder_price_min.as_ref().map(|_| free("90"));
            p.ladder_price_max = p.ladder_price_max.as_ref().map(|_| free("100"));
            edit(&mut p);
            Box::pin(async move { done(t.create(p).await) })
        };
    add(
        "triggers.create ladder of 1 level on an unlisted market",
        strategy(CreateTriggerType::Ladder, &|p| p.ladder_levels = Some(1)),
        Some(want(
            "LADDER_LEVELS_INVALID",
            "ladder_levels 1 is outside 2..=100",
        )),
    );
    add(
        "triggers.create ladder of 1 level with sub-account 0 on an unlisted market",
        strategy(CreateTriggerType::Ladder, &|p| {
            p.ladder_levels = Some(1);
            p.subaccount_id = zero;
        }),
        Some(want(
            "LADDER_LEVELS_INVALID",
            "ladder_levels 1 is outside 2..=100",
        )),
    );
    add(
        "triggers.create twap limit price of 0 on an unlisted market",
        strategy(CreateTriggerType::Twap, &|p| {
            p.limit_price = Some(free("0"))
        }),
        Some(want("BAD_PRICE", "limit_price must be positive")),
    );
    add(
        "triggers.create pov participation rate of 1 bp on an unlisted market",
        strategy(CreateTriggerType::Pov, &|p| {
            p.pov_participation_rate_bps = Some(1)
        }),
        Some(want(
            "POV_RATE_INVALID",
            "pov_participation_rate_bps 1 is outside 100..=5000",
        )),
    );
    add(
        "triggers.create pov limit price of 0 on an unlisted market",
        strategy(CreateTriggerType::Pov, &|p| p.limit_price = Some(free("0"))),
        Some(want(
            "POV_LIMIT_PRICE_REQUIRED",
            "limit_price must be positive",
        )),
    );
    // A mistake only the handler refuses waits for the pair.
    add(
        "triggers.create sell base fee on an unlisted market",
        create(&|p| {
            p.fee_asset = Some(FeeAsset::Base);
            unlisted(p);
        }),
        Some(want("UNKNOWN_SYMBOL", UNKNOWN_SYMBOL_MSG)),
    );
    // A TWAP, ladder or POV carries no source: its label keeps its place,
    // after the lookup.
    let twap = |edit: &dyn Fn(&mut CreateTriggerParams)| -> Call<'_> {
        let mut p = trigger(CreateTriggerType::Twap, Buy, Market);
        edit(&mut p);
        Box::pin(async move { done(t.create(p).await) })
    };
    add(
        "triggers.create twap source label on an unlisted market",
        twap(&|p| {
            bad_source(p);
            unlisted(p);
        }),
        Some(want("UNKNOWN_SYMBOL", UNKNOWN_SYMBOL_MSG)),
    );
    add(
        "triggers.create twap source label",
        twap(&|p| bad_source(p)),
        source_want(),
    );
    let sl_source =
        |p: &mut CreateOcoParams| p.stop_loss.trigger_price_source = Some("book".into());
    const SL_SOURCE: &str = "stop_loss trigger_price_source must be last or index";
    add(
        "triggers.create_oco bad client_list_id and a later take-profit source label on an unlisted market",
        create_oco(&|p| {
            p.client_list_id = "bad id".into();
            tp_source(p);
            p.symbol = UNLISTED.into();
        }),
        Some(want(
            "CLIENT_LIST_ID_INVALID",
            "client_list_id contains invalid characters; allowed: A-Z a-z 0-9 . _ : / -",
        )),
    );
    add(
        "triggers.create_oco zero take-profit trigger price and a later stop-loss source label on an unlisted market",
        create_oco(&|p| {
            p.take_profit.trigger_price = free("0");
            sl_source(p);
            p.symbol = UNLISTED.into();
        }),
        Some(with_detail(
            want_at(
                "TRIGGER_PRICE_INVALID",
                "take_profit trigger_price must be positive",
                "oco.take_profit.trigger_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        )),
    );
    add(
        "triggers.create_oco bad client_list_id on an unlisted market",
        create_oco(&|p| {
            p.client_list_id = "bad id".into();
            p.symbol = UNLISTED.into();
        }),
        Some(want(
            "CLIENT_LIST_ID_INVALID",
            "client_list_id contains invalid characters; allowed: A-Z a-z 0-9 . _ : / -",
        )),
    );
    add(
        "triggers.create_oco stop-loss source label on an unlisted market",
        create_oco(&|p| {
            sl_source(p);
            p.symbol = UNLISTED.into();
        }),
        Some(want("TRIGGER_PRICE_SOURCE_UNSUPPORTED", SL_SOURCE)),
    );
    add(
        "triggers.create_oco stop-loss source label and an earlier zero take-profit trigger price",
        create_oco(&|p| {
            sl_source(p);
            p.take_profit.trigger_price = px("0");
        }),
        Some(with_detail(
            want_at(
                "TRIGGER_PRICE_INVALID",
                "take_profit trigger_price must be positive",
                "oco.take_profit.trigger_price_ticks",
                "int64.gt",
            ),
            GREATER_THAN_ZERO,
        )),
    );
    add(
        "triggers.create_oco decrement on an unlisted market",
        create_oco(&|p| {
            p.self_trade_prevention_mode = Some("decrement".into());
            p.symbol = UNLISTED.into();
        }),
        Some(want("UNKNOWN_SYMBOL", UNKNOWN_SYMBOL_MSG)),
    );
    let mut failures = Vec::new();
    for (name, call, want) in calls {
        let result = call.await;
        let why = match want {
            Some(want) => mismatch(result, &want),
            None => match result {
                Err(Error::Validation(message)) if message == SUB_ZERO => None,
                other => Some(format!("want the sub-account's refusal, got {other:?}")),
            },
        };
        if let Some(why) = why {
            failures.push(format!("{name}: {why}"));
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}

/// A base quantity at `scale` with `scaled` units, for the listed pair.
fn base_at(scaled: i64, scale: u32) -> Quantity {
    Quantity::from_scaled(
        scaled,
        Some(scale),
        QuantityDomain::OrderBase,
        Some(PAIR.into()),
        Some(1),
    )
    .unwrap()
}

/// The pair's base scale is 8: 0.000000001 at scale 9 has a digit past it.
fn past_the_step() -> Quantity {
    base_at(1, 9)
}

const QTY_PAST_THE_STEP: &str = "qty supports at most 8 decimal places: 0.000000001";
const NEW_QTY_PAST_THE_STEP: &str = "new_qty supports at most 8 decimal places: 0.000000001";

/// A base quantity at a scale finer than the pair's with a digit past the
/// pair's scale is off the pair's step: the order calls refuse it before
/// sending as the API answers a quantity off the step, with
/// `ERROR_CODE_QTY_STEP_SIZE` and the `step_size` violation at the proto
/// field, a batch item's named under its index. An iceberg display past the
/// step keeps `ERROR_CODE_ICEBERG_DISPLAY_INVALID`, with no violation. As in
/// the Go and Python SDKs, the message is the SDK's own.
#[tokio::test]
async fn a_quantity_past_the_pairs_step_is_refused_with_the_step_code() {
    use CreateSide::Buy;
    let (client, seen, _http) = client().await;
    let o = &client.orders;
    let step = |path: &str, message: &str| want_at("QTY_STEP_SIZE", message, path, "step_size");
    let mut fine = limit(Buy, None);
    fine.quantity = Some(past_the_step());
    let mut display = limit(Buy, None);
    display.display_quantity = Some(past_the_step());
    let display_want = || {
        want(
            "ICEBERG_DISPLAY_INVALID",
            "display_quantity supports at most 8 decimal places: 0.000000001",
        )
    };
    let mut new_qty = modify(OrderKey::ClientOrderId("a".into()));
    new_qty.new_price = None;
    new_qty.new_qty = Some(past_the_step());
    let mut replaced = replace_item(OrderKey::ClientOrderId("b".into()));
    replaced.new_price = None;
    replaced.new_qty = Some(past_the_step());
    let calls: Vec<(&str, Call<'_>, Want)> = vec![
        (
            "create",
            Box::pin(async { done(o.create(fine.clone()).await) }),
            step("order.base_qty_scaled", QTY_PAST_THE_STEP),
        ),
        (
            "preview",
            Box::pin(async { done(o.preview(preview(&fine)).await) }),
            step("order.base_qty_scaled", QTY_PAST_THE_STEP),
        ),
        (
            "batch_create item",
            Box::pin(async {
                let items = vec![limit(Buy, None), fine.clone()];
                done(o.batch_create(items, SubAccountScope::Default, None).await)
            }),
            step("items[1].base_qty_scaled", QTY_PAST_THE_STEP),
        ),
        (
            "create display",
            Box::pin(async { done(o.create(display.clone()).await) }),
            display_want(),
        ),
        (
            "preview display",
            Box::pin(async { done(o.preview(preview(&display)).await) }),
            display_want(),
        ),
        (
            "batch_create item display",
            Box::pin(async {
                let items = vec![limit(Buy, None), display.clone()];
                done(o.batch_create(items, SubAccountScope::Default, None).await)
            }),
            in_item(&display_want(), 1),
        ),
        (
            "modify new_qty",
            Box::pin(async { done(o.modify(new_qty).await) }),
            step("new_qty_scaled", NEW_QTY_PAST_THE_STEP),
        ),
        (
            "batch_replace item new_qty",
            Box::pin(async {
                let items = vec![replace_item(OrderKey::ClientOrderId("a".into())), replaced];
                done(
                    o.batch_replace(items, PAIR, SubAccountScope::Default, None)
                        .await,
                )
            }),
            step("items[1].new_qty_scaled", NEW_QTY_PAST_THE_STEP),
        ),
    ];
    let mut failures = Vec::new();
    for (name, call, want) in calls {
        if let Some(why) = mismatch(call.await, &want) {
            failures.push(format!("{name}: {why}"));
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{}\nsent: {sent:?}",
        failures.join("\n")
    );
}

/// Only a digit past the pair's scale is off its step. A finer scale that
/// divides evenly to the pair's (0.001 at scale 9) and a coarser scale
/// (0.000001 at scale 6) keep today's uncoded scale mismatch refusal, on
/// every order call, as a quantity, a display and a new quantity: nothing
/// refused before is accepted, and nothing is sent.
#[tokio::test]
async fn an_even_finer_or_a_coarser_quantity_scale_keeps_the_uncoded_mismatch() {
    use CreateSide::Buy;
    let (client, seen, _http) = client().await;
    let o = &client.orders;
    let mut failures = Vec::new();
    for (label, qty, scale) in [
        ("an even finer scale", base_at(100_000_000, 9), 9),
        ("a coarser scale", base_at(1, 6), 6),
    ] {
        let message = format!("quantity scale mismatch: value scale is {scale}, destination is 8");
        let mut order = limit(Buy, None);
        order.quantity = Some(qty.clone());
        let mut display = limit(Buy, None);
        display.display_quantity = Some(qty.clone());
        let mut new_qty = modify(OrderKey::ClientOrderId("a".into()));
        new_qty.new_price = None;
        new_qty.new_qty = Some(qty.clone());
        let mut replaced = replace_item(OrderKey::ClientOrderId("b".into()));
        replaced.new_price = None;
        replaced.new_qty = Some(qty.clone());
        let calls: Vec<(&str, Call<'_>, String)> = vec![
            (
                "create",
                Box::pin(async { done(o.create(order.clone()).await) }),
                message.clone(),
            ),
            (
                "preview",
                Box::pin(async { done(o.preview(preview(&order)).await) }),
                message.clone(),
            ),
            (
                "batch_create item",
                Box::pin(async {
                    let items = vec![limit(Buy, None), order.clone()];
                    done(o.batch_create(items, SubAccountScope::Default, None).await)
                }),
                format!("items[1]: {message}"),
            ),
            (
                "create display",
                Box::pin(async { done(o.create(display.clone()).await) }),
                message.clone(),
            ),
            (
                "modify new_qty",
                Box::pin(async { done(o.modify(new_qty).await) }),
                message.clone(),
            ),
            (
                "batch_replace item new_qty",
                Box::pin(async {
                    let items = vec![replace_item(OrderKey::ClientOrderId("a".into())), replaced];
                    done(
                        o.batch_replace(items, PAIR, SubAccountScope::Default, None)
                            .await,
                    )
                }),
                format!("items[1]: {message}"),
            ),
        ];
        for (name, call, want) in calls {
            match call.await {
                Err(Error::Validation(got)) if got == want => {}
                other => failures.push(format!("{label}, {name}: {other:?}; want {want:?}")),
            }
        }
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{}\nsent: {sent:?}",
        failures.join("\n")
    );
}

/// The API checks the pair's step after its one order check (a create, a
/// preview, a batch create item) and after the request's schema and the
/// sub-account (a modify, a batch replace): beside a quantity past the step,
/// a mistake those check answers, exactly as it answers alone. A mistake
/// the trading engine checks after the grid, such as a sell's slippage cap
/// of 10000, answers after the step.
#[tokio::test]
async fn the_order_check_answers_before_a_quantity_past_the_step() {
    use CreateSide::{Buy, Sell};
    let (client, seen, _http) = client().await;
    let o = &client.orders;
    let fine = |mut p: CreateOrderParams| {
        p.quantity = Some(past_the_step());
        p
    };
    let mut bad_cid = limit(Buy, None);
    bad_cid.client_order_id = Some(BAD_CID.into());
    let mut zero_price = limit(Buy, None);
    zero_price.price = Some(Price::from_ticks(0, Some(PAIR.into())).unwrap());
    let mut base_fee = limit(Sell, None);
    base_fee.fee_asset = Some(FeeAsset::Base);
    let mut oco_shape = limit(Buy, None);
    oco_shape.attached_risk = Some(AttachedRisk {
        take_profit: Some(RiskLeg::market(px("110"))),
        oco: true,
        ..Default::default()
    });
    let mut zero_sub = limit(Buy, None);
    zero_sub.subaccount_id = SubAccountScope::Id(0);
    let mut failures = Vec::new();
    for (name, alone) in [
        ("a bad client_order_id", bad_cid),
        ("a limit price of 0", zero_price),
        ("a sell's base fee", base_fee),
        ("an oco without a stop leg", oco_shape),
        ("a sub-account of 0", zero_sub),
    ] {
        let alone_create = format!("{:?}", o.create(alone.clone()).await.err());
        let both_create = format!("{:?}", o.create(fine(alone.clone())).await.err());
        if both_create != alone_create || !alone_create.starts_with("Some(") {
            failures.push(format!("create {name}: {both_create}; want {alone_create}"));
        }
        // The preview helper keeps the default sub-account.
        if alone.subaccount_id == SubAccountScope::Id(0) {
            continue;
        }
        let alone_preview = format!("{:?}", o.preview(preview(&alone)).await.err());
        let both_preview = format!("{:?}", o.preview(preview(&fine(alone.clone()))).await.err());
        if both_preview != alone_preview {
            failures.push(format!(
                "preview {name}: {both_preview}; want {alone_preview}"
            ));
        }
    }
    // The trading engine's check of a sell's slippage cap answers after the step.
    let mut capped = market(Sell);
    capped.quantity = Some(past_the_step());
    capped.market_max_slippage = Some(MaxSlippage::Bps(10_000));
    if let Some(why) = mismatch(
        done(o.create(capped).await),
        &want_at(
            "QTY_STEP_SIZE",
            QTY_PAST_THE_STEP,
            "order.base_qty_scaled",
            "step_size",
        ),
    ) {
        failures.push(format!("create a sell's slippage cap of 10000: {why}"));
    }
    // A modify's schema and sub-account answer before its new quantity's step.
    let mut long_cid = modify(OrderKey::ClientOrderId("a".into()));
    long_cid.new_price = None;
    long_cid.new_client_order_id = Some("a".repeat(37));
    let mut sub_zero = modify(OrderKey::ClientOrderId("a".into()));
    sub_zero.new_price = None;
    sub_zero.subaccount_id = SubAccountScope::Id(0);
    for (name, alone) in [
        ("a new client order ID too long", long_cid),
        ("a sub-account of 0", sub_zero),
    ] {
        let mut both = alone.clone();
        both.new_qty = Some(past_the_step());
        let mut alone = alone;
        alone.new_qty = Some(qty());
        let want = format!("{:?}", o.modify(alone).await.err());
        let got = format!("{:?}", o.modify(both).await.err());
        if got != want || !want.starts_with("Some(") {
            failures.push(format!("modify {name}: {got}; want {want}"));
        }
    }
    // A later batch replace item's schema mistake answers before an earlier
    // item's quantity past the step.
    let mut first = replace_item(OrderKey::ClientOrderId("a".into()));
    first.new_price = None;
    first.new_qty = Some(past_the_step());
    let mut second = replace_item(OrderKey::ClientOrderId("b".into()));
    second.new_price = Some(Price::from_ticks(0, Some(PAIR.into())).unwrap());
    let mut first_ok = first.clone();
    first_ok.new_qty = Some(qty());
    let want = format!(
        "{:?}",
        o.batch_replace(
            vec![first_ok, second.clone()],
            PAIR,
            SubAccountScope::Default,
            None
        )
        .await
        .err()
    );
    let got = format!(
        "{:?}",
        o.batch_replace(vec![first, second], PAIR, SubAccountScope::Default, None)
            .await
            .err()
    );
    if got != want || !want.starts_with("Some(") {
        failures.push(format!(
            "batch_replace a later item's new price 0: {got}; want {want}"
        ));
    }
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{}\nsent: {sent:?}",
        failures.join("\n")
    );
}

/// A standalone trailing stop is refused before sending as the Triggers API
/// answers it, as the Python SDK refuses it: a SELL's maximum price with
/// `ERROR_CODE_TRAILING_LIMIT_PRICE_BUY_ONLY` / `sell_unset`, a BUY's
/// maximum below its activation price with `ERROR_CODE_BAD_PRICE` /
/// `buy_at_least_activation`, both at the trailing stop's
/// `limit_price_ticks`, and a slippage cap of 10000 with
/// `ERROR_CODE_MAX_SLIPPAGE_INVALID`, the API's side-specific message and
/// `sell_below_10000` or `buy_below_10000` at its `max_slippage_bps`. The
/// API checks the maximum's side rule, then the distance and the activation
/// price, then the cap. A modify that names no field to change is
/// `ERROR_CODE_TRIGGER_PATCH_EMPTY` with the request-level `patch_empty`
/// violation. Nothing is sent, and a cap of 9999 is.
#[tokio::test]
async fn a_standalone_trailing_stop_is_refused_as_the_triggers_api_answers() {
    use CreateOrderType::Market;
    use CreateSide::{Buy, Sell};
    use CreateTriggerType::TrailingStop as Trailing;
    const SLIPPAGE: &str = "trigger.trailing_stop.max_slippage_bps";
    const SELL_UNSET: &str =
        "limit_price is only valid for a buy trailing_stop (its maximum price)";
    const BELOW_ACTIVATION: &str =
        "a buy trailing_stop limit_price (its maximum price) must be at least its activation_price";
    const BUY_REQUIRED: &str =
        "a buy trailing_stop requires limit_price: the maximum price its child pays";
    let sell_unset = || {
        want_at(
            "TRAILING_LIMIT_PRICE_BUY_ONLY",
            SELL_UNSET,
            TRAILING_LIMIT,
            "sell_unset",
        )
    };
    let below_activation = || {
        want_at(
            "BAD_PRICE",
            BELOW_ACTIVATION,
            TRAILING_LIMIT,
            "buy_at_least_activation",
        )
    };
    let (client, seen, _http) = client().await;
    let t = &client.triggers;
    let sell = |edit: fn(&mut CreateTriggerParams)| {
        let mut p = trigger(Trailing, Sell, Market);
        edit(&mut p);
        p
    };
    let buy = |edit: fn(&mut CreateTriggerParams)| {
        let mut p = trigger(Trailing, Buy, Market);
        edit(&mut p);
        p
    };
    let cases = [
        (
            "sell with a maximum",
            sell(|p| p.limit_price = Some(px("100"))),
            sell_unset(),
        ),
        (
            "buy with a maximum below its activation price",
            buy(|p| p.activation_price = Some(px("120"))),
            below_activation(),
        ),
        (
            "sell with a slippage cap of 10000",
            sell(|p| p.max_slippage_bps = Some(10_000)),
            want_at(
                "MAX_SLIPPAGE_INVALID",
                "max_slippage_bps must be below 10000 for a SELL trailing stop",
                SLIPPAGE,
                "sell_below_10000",
            ),
        ),
        (
            "buy with a slippage cap of 10000",
            buy(|p| p.max_slippage_bps = Some(10_000)),
            want_at(
                "MAX_SLIPPAGE_INVALID",
                "max_slippage_bps must be below 10000 for a BUY trailing stop",
                SLIPPAGE,
                "buy_below_10000",
            ),
        ),
        (
            "sell with a maximum and a slippage cap of 10000",
            sell(|p| {
                p.limit_price = Some(px("100"));
                p.max_slippage_bps = Some(10_000);
            }),
            sell_unset(),
        ),
        (
            "buy below its activation price with a slippage cap of 10000",
            buy(|p| {
                p.activation_price = Some(px("120"));
                p.max_slippage_bps = Some(10_000);
            }),
            below_activation(),
        ),
        (
            "buy without a maximum and a slippage cap of 10000",
            buy(|p| {
                p.limit_price = None;
                p.max_slippage_bps = Some(10_000);
            }),
            want_at(
                "TRIGGER_BUY_REQUIRES_LIMIT",
                BUY_REQUIRED,
                TRAILING_LIMIT,
                "buy_required",
            ),
        ),
        (
            "sell with a maximum and a distance of 10000",
            sell(|p| {
                p.limit_price = Some(px("100"));
                p.trailing_distance_bps = Some(10_000);
            }),
            sell_unset(),
        ),
    ];
    let mut failures = Vec::new();
    for (name, params, want) in cases {
        if let Some(why) = mismatch(done(t.create(params).await), &want) {
            failures.push(format!("{name}: {why}"));
        }
    }
    let mut empty = modify_trigger();
    empty.trailing_distance_bps = None;
    const PATCH_EMPTY: &str = "modify requires at least one of trigger_price, trailing_distance_ticks, trailing_distance_bps, activation_price, max_slippage_ticks, or max_slippage_bps";
    if let Some(why) = mismatch(
        done(t.modify(empty).await),
        &want_at("TRIGGER_PATCH_EMPTY", PATCH_EMPTY, "", "patch_empty"),
    ) {
        failures.push(format!("modify with no field to change: {why}"));
    }
    assert!(
        failures.is_empty() && seen.lock().unwrap().is_empty(),
        "{}\nsent: {:?}",
        failures.join("\n"),
        seen.lock().unwrap()
    );
    // A cap of 9999 is sent, on either side.
    for p in [
        sell(|p| p.max_slippage_bps = Some(9_999)),
        buy(|p| p.max_slippage_bps = Some(9_999)),
    ] {
        let before = seen.lock().unwrap().len();
        let _ = t.create(p).await;
        assert_eq!(
            seen.lock().unwrap().len(),
            before + 1,
            "a cap of 9999 was not sent"
        );
    }
}
