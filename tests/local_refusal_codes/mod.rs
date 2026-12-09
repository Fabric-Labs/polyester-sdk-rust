//! An order or trigger refused before sending, for a mistake the contract's
//! `orders.v1.ErrorCode` names, carries that code: [`Error::Api`] with the
//! code, the message, the field's violation where the create path names
//! one, and no answer. It is a definite refusal, never retryable and
//! never an unknown outcome, and nothing is sent. Over the order create,
//! preview and batch create paths, modify, batch replace, the cancel family,
//! order reads, and trigger create, OCO, modify, batch cancel, cancel-all
//! and list. Nothing is live.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{
    AttachedRisk, BatchCancelItem, BatchReplaceItem, CancelAllAfterOpts, CancelAllOpts,
    CancelAllTriggersOpts, CancelOrderParams, CreateOcoParams, CreateOrderParams, CreateOrderType,
    CreateSide, CreateTimeInForce, CreateTriggerParams, CreateTriggerType, ListOrderHistoryOpts,
    ListTriggersOpts, ListUserTradesOpts, MaxSlippage, ModifyOrderParams, ModifyTriggerParams,
    OcoLegParams, OrderKey, OrderPeg, PegReference, PreviewOrderParams, RiskLeg, SubAccountScope,
    TrailingDistance, TrailingStop, TriggerPriceSourceKind,
};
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

type Call<'a> = Pin<Box<dyn Future<Output = Result<(), Error>> + 'a>>;

/// What a refusal must read.
struct Want {
    code: &'static str,
    message: String,
    /// The field path and rule ID of the one violation, or none.
    violation: Option<(String, &'static str)>,
}

fn want(code: &'static str, message: impl Into<String>) -> Want {
    Want {
        code: format!("ERROR_CODE_{code}").leak(),
        message: message.into(),
        violation: None,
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
        trigger_id: "2".into(),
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
            "required",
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
        want(
            "TRIGGER_PRICE_INVALID",
            "attached take_profit requires trigger_price",
        ),
    );
    add(
        "attached stop_loss without trigger_price",
        risk(AttachedRisk {
            stop_loss: Some(leg(None, CreateOrderType::Market, None)),
            ..Default::default()
        }),
        want(
            "TRIGGER_PRICE_INVALID",
            "attached stop_loss requires trigger_price",
        ),
    );
    add(
        "attached limit child without limit_price",
        risk(AttachedRisk {
            take_profit: Some(leg(Some(px("110")), CreateOrderType::Limit, None)),
            ..Default::default()
        }),
        want(
            "BAD_PRICE",
            "attached_risk LIMIT child requires limit_price",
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
            "TRAILING_CHILD_NOT_MARKET",
            "attached trailing_stop limit_price is only valid when the parent order sells (its buy-back maximum price)",
            "order.attached_risk.trailing_stop.limit_price_ticks",
            "sell_unset",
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
        want(
            "BATCH_TOO_LARGE",
            "batch_create accepts at most 20 items; received 21",
        ),
    );
    add(
        "batch_cancel 51 items",
        Box::pin(async move {
            let item = BatchCancelItem {
                key: OrderKey::OrderId("9".into()),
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
            let item = replace_item(OrderKey::OrderId("9".into()));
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
                t.batch_cancel(vec!["2".into(); 51], SubAccountScope::Default, None)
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
        want("INVALID_CLIENT_ORDER_ID", CID_CHARSET),
    );
    add(
        "modify new_client_order_id",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("9".into()));
            p.new_client_order_id = Some("x".repeat(37));
            done(o.modify(p).await)
        }),
        want("INVALID_CLIENT_ORDER_ID", format!("new_{CID_LENGTH}")),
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
        want("INVALID_CLIENT_ORDER_ID", CID_CHARSET),
    );
    add(
        "batch_replace new_client_order_id",
        Box::pin(async move {
            let mut item = replace_item(OrderKey::OrderId("9".into()));
            item.new_client_order_id = Some(BAD_CID.into());
            done(
                o.batch_replace(vec![item], PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        want("INVALID_CLIENT_ORDER_ID", format!("new_{CID_CHARSET}")),
    );
    add(
        "cancel by client order ID",
        Box::pin(async move {
            done(
                o.cancel_by_client_order_id(BAD_CID, Some(PAIR), SubAccountScope::Default)
                    .await,
            )
        }),
        want("INVALID_CLIENT_ORDER_ID", CID_CHARSET),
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
        want("INVALID_CLIENT_ORDER_ID", CID_CHARSET),
    );

    // Modify.
    add(
        "modify behavior label",
        Box::pin(async move {
            let mut p = modify(OrderKey::OrderId("9".into()));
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
            let mut p = modify(OrderKey::OrderId("9".into()));
            p.new_attached_risk = Some(tp_mark());
            done(o.modify(p).await)
        }),
        want("TRIGGER_PRICE_SOURCE_UNSUPPORTED", mark_message),
    );
    add(
        "batch_replace attached mark",
        Box::pin(async move {
            let mut item = replace_item(OrderKey::OrderId("9".into()));
            item.new_attached_risk = Some(tp_mark());
            done(
                o.batch_replace(vec![item], PAIR, SubAccountScope::Default, None)
                    .await,
            )
        }),
        want("TRIGGER_PRICE_SOURCE_UNSUPPORTED", mark_message),
    );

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
            want(
                "CANCEL_ALL_AFTER_TIMEOUT_INVALID",
                format!(
                    "cancel_all_after timeout_sec must be 0 or between 10 and 120; received {timeout_sec}"
                ),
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
        want(
            "CANCEL_SCOPE_TOO_LARGE",
            "orders.cancel_all accepts at most 100 symbol_ids",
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
        want(
            "CANCEL_SCOPE_TOO_LARGE",
            "triggers.cancel_all accepts at most 100 symbol_ids",
        ),
    );
    add(
        "triggers.batch_cancel sub-account 0",
        Box::pin(async move {
            done(
                t.batch_cancel(vec!["2".into()], SubAccountScope::Id(0), None)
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
        want(
            "TRAILING_CHILD_NOT_MARKET",
            "limit_price is only valid for a buy trailing_stop (its maximum price)",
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
        want(
            "TRIGGER_BUY_REQUIRES_LIMIT",
            "a buy trailing_stop requires limit_price: the maximum price its child pays",
        ),
    ));
    let mut p = trigger(Trailing, Buy, Market);
    p.limit_price = Some(px("0"));
    triggers.push(create(
        "buying trailing_stop with a limit_price of 0",
        p,
        want(
            "TRIGGER_BUY_REQUIRES_LIMIT",
            "a buy trailing_stop limit_price (its maximum price) must be positive",
        ),
    ));
    let mut p = trigger(Trailing, Buy, Market);
    p.activation_price = Some(px("120"));
    triggers.push(create(
        "buying trailing_stop limit below its activation",
        p,
        want(
            "BAD_PRICE",
            "a buy trailing_stop limit_price (its maximum price) must be at least its activation_price",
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
        want(
            "INVALID_STP_MODE",
            "self_trade_prevention_mode must be expire_taker, expire_maker, expire_both, or decrement",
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
        want("TRIGGER_QTY_INVALID", "qty must be positive"),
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
        want(
            "INVALID_STP_MODE",
            "self_trade_prevention_mode must be expire_taker, expire_maker, expire_both, or decrement",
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
                    ..modify(OrderKey::OrderId("9".into()))
                })
                .await,
            )
        }),
    );
    add(
        "batch_replace unlisted",
        Box::pin(async move {
            let item = replace_item(OrderKey::OrderId("9".into()));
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
                    key: OrderKey::OrderId("9".into()),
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
        .map(|(path, rule)| (path.clone(), (*rule).to_owned(), want.message.clone()))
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
    for (name, params, want) in create_cases() {
        for (path, result) in [
            ("create", done(client.orders.create(params.clone()).await)),
            (
                "preview",
                done(client.orders.preview(preview(&params)).await),
            ),
            (
                "batch_create",
                done(
                    client
                        .orders
                        .batch_create(vec![params.clone()], SubAccountScope::Default, None)
                        .await,
                ),
            ),
        ] {
            if let Some(why) = mismatch(result, &want) {
                failures.push(format!("{path} {name}: {why}"));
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
        failures.is_empty() && sent.is_empty(),
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}

/// A label no code names stays an uncoded [`Error::Validation`] that names
/// its field.
#[tokio::test]
async fn a_label_no_code_names_stays_uncoded_and_names_its_field() {
    let (client, seen, _http) = client().await;
    let mut p = trigger(
        CreateTriggerType::Ladder,
        CreateSide::Sell,
        CreateOrderType::Limit,
    );
    p.ladder_distribution = Some("geometric".into());
    let err = client.triggers.create(p).await.unwrap_err();
    assert!(
        matches!(&err, Error::Validation(message) if message.starts_with("ladder_distribution ")),
        "{err:?}"
    );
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
            let why = if listed {
                mismatch(result, &want("UNKNOWN_SYMBOL", UNKNOWN_SYMBOL_MSG))
            } else {
                match result {
                    Err(Error::Validation(message)) if message == UNKNOWN_SYMBOL_MSG => None,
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
                match result {
                    Err(Error::Validation(message)) if message == REFUSAL => {}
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
