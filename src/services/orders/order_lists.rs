//! Order lists on the Orders service: a working GTC limit order and a pending
//! limit order (OTO) or take-profit and stop-loss OCO (OTOCO), the pending
//! member placed once the working order has fully executed and settled.

use super::{OrdersService, leg_codes};
use crate::catalogs::Market;
use crate::codecs::decode::{
    attach_order_list_scale, cancel_order_list_from_proto, create_order_list_from_proto,
    get_order_list_from_proto, order_lists_page_from_proto, require_dry_run, require_echoed_id,
};
use crate::errors::{Error, Result};
use crate::models::{
    CancelOrderListResult, CreateOrderListParams, CreateOrderListResult, CreateSide, DryRunResult,
    FeeAsset, ListOrderListsOpts, ORDER_LIST_PHASE_VALUES, OrderList, OrderListKey,
    OrderListLimitParams, OrderListOcoParams, OrderListsPage, OrderSelfTradePrevention, RiskLeg,
    SubAccountScope,
};
use crate::proto::orders::v1::{
    CancelOrderListRequest, CreateOrderListRequest, FeeAsset as ProtoFeeAsset, GetOrderListRequest,
    ListOrderListsRequest, OrderListLimit, OrderListOco, OrderListPhase, RiskExecution, Side,
    StopLossPolicy, TriggerPriceSource, create_order_list_request, get_order_list_request,
};
use crate::public_id::{self as pid, IdKind, fields::orders_v1 as f};
use crate::services::batch_item::stp_mode;
use crate::services::changelog::{paginate, timestamp_field};

/// The code the API answers a self-trade prevention mode an order list does
/// not allow with.
const STP_MODE_NOT_ALLOWED: &str = "ERROR_CODE_STP_MODE_NOT_ALLOWED";
use crate::services::correlation_id::require_client_list_id;
use crate::services::held_rule::{HeldRule, Place, Rank, Stage};
use crate::services::limits::{LIST_ORDER_LISTS_LIMIT_MAX, check_limit};
use crate::services::{scope, unary, violation_text};
use crate::types::{Price, Quantity, resolve_price_ticks, resolve_qty_scaled};
use futures_util::Stream;

const CREATE_ORDER_LIST: &str = "/orders.v1.OrdersService/CreateOrderList";
const CANCEL_ORDER_LIST: &str = "/orders.v1.OrdersService/CancelOrderList";
const GET_ORDER_LIST: &str = "/orders.v1.OrdersReadService/GetOrderList";
const LIST_ORDER_LISTS: &str = "/orders.v1.OrdersReadService/ListOrderLists";

// Where a create's mistakes fall in request validation's order: the
// request's required `pending` oneof, then its fields as the contract
// declares them (`symbol_id`, `client_list_id`, `working`, `pending_order`,
// `pending_oco`, `stp_mode`), each member's fields in their own order.
const PENDING_RANK: Rank = (0, 0, 0);
const CLIENT_LIST_ID_RANK: Rank = (3, 0, 0);
const WORKING_RANK: usize = 4;
const PENDING_ORDER_RANK: usize = 5;
const PENDING_OCO_RANK: usize = 6;
const STP_RANK: Rank = (7, 0, 0);
/// A leg watching the mark price, a defined source the schema allows: the
/// handler refuses it, after request validation and the sub-account.
const LEG_SOURCE_PLACE: Place = (Stage::Handler, (0, 0, 0));

/// An order list ID a request names: one that does not decode is refused
/// with [`Error::Validation`], and one that decodes to 0 breaks the
/// contract's `fixed64.gt` rule on `order_list_id` and is refused with
/// `ERROR_CODE_VALIDATION_ERROR` and that violation.
fn order_list_id_input(kind: IdKind, raw: &str) -> Result<u64> {
    pid::parse_input_or(kind, raw, "order_list_id", |message| {
        violation_text::rule_refusal(
            "order_list_id",
            "fixed64.gt",
            message,
            violation_text::greater_than(0),
        )
    })
}

/// A member's base quantity at the pair's scale. One that does not fit the
/// pair (another domain, scale, symbol or symbol ID) keeps its uncoded
/// refusal, and one that fits and is not positive is refused as the API
/// refuses it: `ERROR_CODE_BAD_QTY` with the contract's `int64.gt` rule on
/// `{field}.base_qty_scaled`.
fn member_qty(qty: &Quantity, market: &Market, field: &str) -> Result<i64> {
    let (scale, symbol, symbol_id) = (
        market.base_quantity_scale,
        Some(market.symbol.as_str()),
        Some(market.symbol_id),
    );
    if qty.as_scaled() <= 0 {
        qty.compatible_with(
            crate::QuantityDomain::OrderBase,
            Some(scale),
            symbol,
            symbol_id,
        )?;
        return Err(violation_text::refusal(
            leg_codes::BAD_QTY,
            format!("{field}.base_qty_scaled"),
            "int64.gt",
            format!("{field} qty must be positive"),
            violation_text::greater_than(0),
        ));
    }
    resolve_qty_scaled(qty, scale, symbol, symbol_id)
}

/// A limit member's price in ticks: one bound to another market keeps its
/// uncoded refusal, and zero is refused as the API refuses it:
/// `ERROR_CODE_BAD_PRICE` with the contract's `int64.gt` rule on
/// `{field}.price_ticks`.
fn member_price(price: &Price, market: &Market, field: &str) -> Result<i64> {
    let ticks = resolve_price_ticks(price, Some(&market.symbol))?;
    if ticks <= 0 {
        return Err(violation_text::refusal(
            leg_codes::BAD_PRICE,
            format!("{field}.price_ticks"),
            "int64.gt",
            format!("{field} price must be positive"),
            violation_text::greater_than(0),
        ));
    }
    Ok(ticks)
}

fn side(side: CreateSide) -> Side {
    match side {
        CreateSide::Buy => Side::Buy,
        CreateSide::Sell => Side::Sell,
    }
}

/// A list phase filter label, in any case: one of
/// [`ORDER_LIST_PHASE_VALUES`]. Another is refused with
/// [`Error::Validation`].
fn phase_filter(label: &str) -> Result<OrderListPhase> {
    Ok(match label.to_ascii_lowercase().as_str() {
        "waiting_working" => OrderListPhase::WAITING_WORKING,
        "waiting_settlement" => OrderListPhase::WAITING_SETTLEMENT,
        "pending_submitted" => OrderListPhase::PENDING_SUBMITTED,
        "failed" => OrderListPhase::LIST_FAILED,
        "canceled" => OrderListPhase::LIST_CANCELED,
        "ended" => OrderListPhase::LIST_ENDED,
        _ => {
            return Err(Error::validation(format!(
                "orders.list_order_lists phase must be one of {}, not {label:?}",
                ORDER_LIST_PHASE_VALUES.join(", ")
            )));
        }
    })
}

impl OrdersService {
    /// Create an order list: place and fund the working GTC limit order now,
    /// and submit the pending member, a second GTC limit order (OTO) or a
    /// take-profit and stop-loss OCO (OTOCO), only once the working order has
    /// fully executed and settled, subject to the funds available and the
    /// trading rules then. A partial fill alone never submits it. The pending
    /// member is funded only then. Members cannot be modified: cancel the
    /// list and create it again.
    ///
    /// `client_list_id` is the idempotency key: a create with identical
    /// terms under the same key recovers the original receipt until 90
    /// seconds after the list's obligations close. Read the members' fills
    /// with the order read ([`Self::get`]) by `working_order_id` and
    /// [`OrderList::pending_order_id`], and an OTOCO's legs with the trigger
    /// read by [`OrderList::take_profit_trigger_id`] and
    /// [`OrderList::stop_loss_trigger_id`].
    ///
    /// Until the feature opens, the API answers every create with
    /// `ERROR_CODE_ORDER_LIST_NOT_SUPPORTED` ([`Error::Api`]).
    ///
    /// Refused before sending: neither pending member (`ERROR_CODE_VALIDATION_ERROR`,
    /// violation `pending`, rule `required`), both ([`Error::Validation`]),
    /// a `client_list_id` that breaks its rule (`ERROR_CODE_CLIENT_LIST_ID_INVALID`),
    /// a member's quantity that is not positive (`ERROR_CODE_BAD_QTY`, violation
    /// such as `working.base_qty_scaled`) or price (`ERROR_CODE_BAD_PRICE`,
    /// violation such as `pending_order.price_ticks`), both with rule
    /// `int64.gt`, `Decrement` self-trade prevention
    /// (`ERROR_CODE_STP_MODE_NOT_ALLOWED`, as the API answers it), and an OCO leg refused as an order's attached
    /// take-profit or stop-loss leg is (a missing or non-positive trigger
    /// price `ERROR_CODE_TRIGGER_PRICE_INVALID`, a limit leg without a price
    /// `ERROR_CODE_BAD_PRICE`, the mark price
    /// `ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED`). With several mistakes,
    /// the one the API names first is returned.
    pub async fn create_order_list(
        &self,
        params: CreateOrderListParams,
    ) -> Result<CreateOrderListResult> {
        self.ctx.wait_for_catalogs().await?;
        let req = self.encode_create_order_list(&params)?;
        let client = self.write_client();
        let resp = unary::await_auth(&self.ctx.factory, CREATE_ORDER_LIST, req, |req, opts| {
            client.create_order_list_with_options(req, opts)
        })
        .await?
        .into_owned();
        let mut result = create_order_list_from_proto(&resp)?;
        result.symbol = self.ctx.catalogs.display_symbol(result.symbol_id);
        Ok(result)
    }

    /// The create request of `params`, refused before sending as
    /// [`HeldRule`] orders its mistakes.
    fn encode_create_order_list(
        &self,
        params: &CreateOrderListParams,
    ) -> Result<CreateOrderListRequest> {
        let mut held = HeldRule::precise_first();
        let req = self.check_create_order_list(params, &mut held);
        held.settle(req)
    }

    fn check_create_order_list(
        &self,
        params: &CreateOrderListParams,
        held: &mut HeldRule,
    ) -> Result<CreateOrderListRequest> {
        match (&params.pending_order, &params.pending_oco) {
            // Two members, which the wire's oneof cannot carry.
            (Some(_), Some(_)) => {
                return Err(Error::validation(
                    "create_order_list takes exactly one of pending_order or pending_oco, not both",
                ));
            }
            (None, None) => held.hold(
                PENDING_RANK,
                violation_text::rule_refusal(
                    "pending",
                    "required",
                    "create_order_list requires exactly one of pending_order or pending_oco",
                    violation_text::ONEOF_REQUIRED,
                ),
            ),
            _ => {}
        }
        if params.self_trade_prevention == Some(OrderSelfTradePrevention::Decrement) {
            // A mode the contract names but an order list does not allow, as
            // the API answers it.
            held.hold(
                STP_RANK,
                Error::code_refusal(
                    STP_MODE_NOT_ALLOWED,
                    "self_trade_prevention of an order list must be expire_taker, expire_maker or expire_both, not decrement",
                ),
            );
        }
        let client_list_id = held
            .note(
                CLIENT_LIST_ID_RANK,
                require_client_list_id(&params.client_list_id, "client_list_id"),
            )?
            .unwrap_or_default();
        let subaccount_id = scope::resolve_write_subaccount(&self.ctx, params.subaccount_id, held)?;
        // The pair's ID, scales and symbol checks come from the catalog. A
        // pair it does not list answers after the mistakes held so far.
        let market = self
            .ctx
            .catalogs
            .require_order_market(&params.symbol, params.symbol_id)
            .map_err(|err| held.after_lookup(err))?;
        let mut req = CreateOrderListRequest {
            subaccount_id,
            symbol_id: market.symbol_id,
            client_list_id,
            stp_mode: stp_mode(params.self_trade_prevention),
            ..Default::default()
        };
        *req.working.get_or_insert_default() =
            Self::order_list_limit(&params.working, &market, "working", WORKING_RANK, held)?;
        req.pending = match (&params.pending_order, &params.pending_oco) {
            (Some(limit), _) => Some(create_order_list_request::Pending::PendingOrder(Box::new(
                Self::order_list_limit(limit, &market, "pending_order", PENDING_ORDER_RANK, held)?,
            ))),
            (None, Some(oco)) => Some(create_order_list_request::Pending::PendingOco(Box::new(
                self.order_list_oco(oco, &market, held)?,
            ))),
            (None, None) => None,
        };
        Ok(req)
    }

    /// A limit member, `field` of the request at `rank`: its side, quantity
    /// at the pair's base quantity scale, price at the 1e9 price scale,
    /// post-only flag and fee asset.
    fn order_list_limit(
        limit: &OrderListLimitParams,
        market: &Market,
        field: &str,
        rank: usize,
        held: &mut HeldRule,
    ) -> Result<OrderListLimit> {
        let base_qty_scaled = held
            .note((rank, 0, 2), member_qty(&limit.qty, market, field))?
            .unwrap_or_default();
        let price_ticks = held
            .note((rank, 0, 3), member_price(&limit.price, market, field))?
            .unwrap_or_default();
        Ok(OrderListLimit {
            side: side(limit.side).into(),
            base_qty_scaled,
            price_ticks,
            post_only: limit.post_only,
            fee_asset: match limit.fee_asset {
                None => ProtoFeeAsset::FeeAssetUnspecified,
                Some(FeeAsset::Quote) => ProtoFeeAsset::Quote,
                Some(FeeAsset::Base) => ProtoFeeAsset::Base,
            }
            .into(),
            ..Default::default()
        })
    }

    /// The pending OCO: its side and quantity, and each leg built as an
    /// order's attached take-profit and stop-loss leg is
    /// ([`Self::encode_price_leg`]).
    fn order_list_oco(
        &self,
        oco: &OrderListOcoParams,
        market: &Market,
        held: &mut HeldRule,
    ) -> Result<OrderListOco> {
        let base_qty_scaled = held
            .note(
                (PENDING_OCO_RANK, 0, 2),
                member_qty(&oco.qty, market, "pending_oco"),
            )?
            .unwrap_or_default();
        let mut out = OrderListOco {
            side: side(oco.side).into(),
            base_qty_scaled,
            ..Default::default()
        };
        if let Some((trigger_price_ticks, child, trigger_price_source)) =
            self.order_list_leg(&oco.take_profit, market, "take_profit", 3, held)?
        {
            let policy = out.take_profit.get_or_insert_default();
            policy.trigger_price_ticks = trigger_price_ticks;
            policy.trigger_price_source = trigger_price_source;
            *policy.child.get_or_insert_default() = child;
        }
        if let Some((trigger_price_ticks, child, trigger_price_source)) =
            self.order_list_leg(&oco.stop_loss, market, "stop_loss", 4, held)?
        {
            let mut policy = StopLossPolicy {
                trigger_price_ticks,
                trigger_price_source,
                ..Default::default()
            };
            *policy.child.get_or_insert_default() = child;
            *out.stop_loss.get_or_insert_default() = policy;
        }
        Ok(out)
    }

    /// One leg of the pending OCO, `leg` of it at field `number`, or `None`
    /// with its coded refusal held.
    fn order_list_leg(
        &self,
        leg: &RiskLeg,
        market: &Market,
        name: &str,
        number: usize,
        held: &mut HeldRule,
    ) -> Result<Option<(i64, RiskExecution, buffa::EnumValue<TriggerPriceSource>)>> {
        let encoded = self.encode_price_leg(
            leg,
            Some(market.symbol.as_str()),
            name,
            None,
            (&mut *held, LEG_SOURCE_PLACE),
        );
        held.note((PENDING_OCO_RANK, 0, number), encoded)
    }

    /// Cancel an order list by the public ID (`ol_`) its creation returned:
    /// stop a pending activation and request cancellation of the live
    /// member. Executions already committed can still settle. A repeat
    /// returns the list's current state.
    ///
    /// An ID that does not decode is refused before sending with
    /// [`Error::Validation`], and `ol_1` (0) with `ERROR_CODE_VALIDATION_ERROR`
    /// and the violation `order_list_id` (rule `fixed64.gt`). Until the
    /// feature opens, the API answers every cancel with
    /// `ERROR_CODE_ORDER_LIST_NOT_SUPPORTED` ([`Error::Api`]).
    pub async fn cancel_order_list(
        &self,
        order_list_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<CancelOrderListResult> {
        self.send_cancel_order_list(order_list_id, subaccount_id, false)
            .await
    }

    /// What [`Self::cancel_order_list`] would do now, without changing
    /// anything: the same cancel sent as a dry run (`dry_run`). The returned
    /// [`DryRunResult`] says whether a submit would be admitted (a refusal it
    /// would get is in `rejection`, with the same code), the orders and
    /// triggers it would end and what it would release. Nothing is canceled
    /// or released. It is charged to the account's trading read budget. Only
    /// a failure of the dry run itself is an error.
    pub async fn preview_cancel_order_list(
        &self,
        order_list_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<DryRunResult> {
        let result = self
            .send_cancel_order_list(order_list_id, subaccount_id, true)
            .await?;
        require_dry_run("CancelOrderList", result.dry_run_result)
    }

    async fn send_cancel_order_list(
        &self,
        order_list_id: &str,
        subaccount_id: SubAccountScope,
        dry_run: bool,
    ) -> Result<CancelOrderListResult> {
        let order_list_id =
            order_list_id_input(f::cancel_order_list_request::ORDER_LIST_ID, order_list_id)?;
        let req = CancelOrderListRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            order_list_id,
            dry_run,
            ..Default::default()
        };
        let client = self.write_client_for(&req);
        let resp = unary::await_auth(&self.ctx.factory, CANCEL_ORDER_LIST, req, |req, opts| {
            client.cancel_order_list_with_options(req, opts)
        })
        .await?
        .into_owned();
        let mut result = cancel_order_list_from_proto(&resp)?;
        self.ctx.settle_catalogs().await;
        result.symbol = self.ctx.catalogs.display_symbol(result.symbol_id);
        Ok(result)
    }

    /// Read one order list: by its permanent ID, readable after the list
    /// ends, or the account's latest list created under a client list ID.
    ///
    /// A list that does not exist is refused by the API with its own error
    /// ([`Error::Api`]), as [`Self::get`] refuses an unknown order. A reply
    /// without the list, or naming another, is [`Error::ResponseContract`].
    /// Retries `unavailable` (HTTP 503) with the same request while the
    /// list's history catches up, as the trigger reads do: from 25 ms,
    /// doubling up to 500 ms, giving up after about 2 s with the last error.
    ///
    /// An ID that does not decode is refused before sending with
    /// [`Error::Validation`], and `ol_1` (0) with `ERROR_CODE_VALIDATION_ERROR`
    /// and the violation `order_list_id` (rule `fixed64.gt`). A client list ID
    /// that breaks its rule is refused with `ERROR_CODE_CLIENT_LIST_ID_INVALID`.
    pub async fn get_order_list(
        &self,
        key: OrderListKey,
        subaccount_id: SubAccountScope,
    ) -> Result<OrderList> {
        let selector = match &key {
            OrderListKey::OrderListId(raw) => get_order_list_request::Selector::OrderListId(
                order_list_id_input(f::get_order_list_request::ORDER_LIST_ID, raw)?,
            ),
            OrderListKey::ClientListId(raw) => get_order_list_request::Selector::ClientListId(
                require_client_list_id(raw, "client_list_id")?,
            ),
        };
        let req = GetOrderListRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            selector: Some(selector.clone()),
            ..Default::default()
        };
        let client = self.read_client();
        let resp = unary::await_auth_retrying_unavailable(
            &self.ctx.factory,
            GET_ORDER_LIST,
            req,
            unary::ORDER_LIST_READ_RETRY,
            |req, opts| client.get_order_list_with_options(req, opts),
        )
        .await?
        .into_owned();
        let mut list = get_order_list_from_proto(&resp)?;
        // A read by key must answer the list it asked for.
        match &selector {
            get_order_list_request::Selector::OrderListId(id) => require_echoed_id(
                "GetOrderList",
                "order_list_id",
                &list.order_list_id,
                &pid::text(f::get_order_list_request::ORDER_LIST_ID, *id),
            )?,
            get_order_list_request::Selector::ClientListId(key) => {
                require_echoed_id("GetOrderList", "client_list_id", &list.client_list_id, key)?
            }
        }
        self.ctx.settle_catalogs().await;
        self.label_order_list(&mut list);
        Ok(list)
    }

    /// One page of the account's order lists, newest creation first, with
    /// the filters of `opts` (see [`ListOrderListsOpts`]). Follow
    /// `next_page_token` with the same filters and time bounds, or use
    /// [`Self::order_lists`]. A limit above 500 or a phase label this SDK
    /// does not name is refused with [`Error::Validation`] before sending.
    pub async fn list_order_lists(&self, opts: ListOrderListsOpts) -> Result<OrderListsPage> {
        let req = self.encode_list_order_lists(opts).await?;
        let client = self.read_client();
        let resp = unary::await_auth(&self.ctx.factory, LIST_ORDER_LISTS, req, |req, opts| {
            client.list_order_lists_with_options(req, opts)
        })
        .await?
        .into_owned();
        let mut page = order_lists_page_from_proto(&resp)?;
        self.ctx.settle_catalogs().await;
        for list in &mut page.order_lists {
            self.label_order_list(list);
        }
        Ok(page)
    }

    /// Every order list matching `opts` from `opts.page_token` on, newest
    /// creation first, fetching pages with [`Self::list_order_lists`] as the
    /// stream is polled, with the same filters on every page. The stream ends
    /// at the first error.
    pub fn order_lists(
        &self,
        opts: ListOrderListsOpts,
    ) -> impl Stream<Item = Result<OrderList>> + Send + 'static {
        let svc = self.clone();
        paginate(
            "order list pagination",
            opts.page_token.clone(),
            move |page_token| {
                let svc = svc.clone();
                let opts = ListOrderListsOpts {
                    page_token: Some(page_token),
                    ..opts.clone()
                };
                async move {
                    let page = svc.list_order_lists(opts).await?;
                    Ok((page.order_lists, page.next_page_token))
                }
            },
        )
    }

    async fn encode_list_order_lists(
        &self,
        opts: ListOrderListsOpts,
    ) -> Result<ListOrderListsRequest> {
        const OP: &str = "orders.list_order_lists";
        // 0 asks for the server's default.
        let limit = opts.limit.unwrap_or(0);
        check_limit(OP, limit, LIST_ORDER_LISTS_LIMIT_MAX)?;
        let phase = match opts.phase.as_deref() {
            Some(label) => phase_filter(label)?,
            None => OrderListPhase::LIST_PHASE_UNSPECIFIED,
        };
        // A blank market name would list every pair: refused before any wait.
        crate::catalogs::Manager::check_optional_symbol(opts.symbol.as_deref())?;
        if opts.symbol.is_some() {
            self.ctx.wait_for_catalogs().await?;
        }
        let symbol_id = self
            .ctx
            .catalogs
            .optional_order_symbol_id(opts.symbol.as_deref(), opts.symbol_id)?;
        Ok(ListOrderListsRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, opts.subaccount_id)?,
            symbol_id,
            phase: phase.into(),
            start_time: timestamp_field(opts.start_time),
            end_time: timestamp_field(opts.end_time),
            limit,
            page_token: opts.page_token.unwrap_or_default(),
            open_only: opts.open_only,
            ..Default::default()
        })
    }

    /// Names a read list's symbol and gives its quantities the pair's base
    /// quantity scale, both from the loaded catalogs. Without them the list
    /// keeps an empty symbol and unscaled quantities.
    fn label_order_list(&self, list: &mut OrderList) {
        list.symbol = self.ctx.catalogs.display_symbol(list.symbol_id);
        attach_order_list_scale(
            list,
            self.ctx
                .catalogs
                .base_quantity_scale_for_symbol_id(list.symbol_id),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AttachedRisk, CreateOrderType, TriggerPriceSourceKind};
    use crate::proto::orders::v1::SelfTradePreventionMode;
    use crate::proto::orders::v1::{risk_execution, risk_policy};
    use serde_json::json;
    use std::time::{Duration, UNIX_EPOCH};

    fn client() -> crate::Client {
        let client = crate::Client::new(crate::Config {
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        client
            .catalogs
            .hydrate_spot_config_json(json!({
                "pairs": [{
                    "symbol": "BTC-USDT",
                    "symbol_id": 7,
                    "base_quantity_scale": 8,
                    "quote_quantity_scale": 6
                }]
            }))
            .expect("hydrate");
        client
    }

    fn qty(decimal: &str) -> Quantity {
        Quantity::from_decimal_str(decimal, 8, Some("BTC-USDT".into()), Some(7)).unwrap()
    }

    fn price(decimal: &str) -> Price {
        Price::from_decimal_str(decimal, None).unwrap()
    }

    fn working() -> OrderListLimitParams {
        let mut working = OrderListLimitParams::new(CreateSide::Buy, qty("0.002"), price("60000"));
        working.post_only = true;
        working
    }

    fn take_profit() -> RiskLeg {
        RiskLeg::limit(price("65000"), price("64990"))
    }

    fn stop_loss() -> RiskLeg {
        RiskLeg::market(price("58000"))
            .with_trigger_price_source(TriggerPriceSourceKind::IndexPrice)
    }

    fn oto() -> CreateOrderListParams {
        let mut pending = OrderListLimitParams::new(CreateSide::Sell, qty("0.002"), price("61000"));
        pending.fee_asset = Some(FeeAsset::Quote);
        CreateOrderListParams::oto("BTC-USDT", "oto-1", working(), pending)
    }

    fn otoco() -> CreateOrderListParams {
        CreateOrderListParams::otoco(
            "BTC-USDT",
            "otoco-1",
            working(),
            OrderListOcoParams::new(CreateSide::Sell, qty("0.0015"), take_profit(), stop_loss()),
        )
    }

    /// The code and the violations (field path, rule ID, message) of a
    /// refusal raised before sending.
    fn refusal(err: Error) -> (String, Vec<(String, String, String)>) {
        match err {
            Error::Api {
                code,
                violations,
                answer: None,
                ..
            } => (
                code,
                violations
                    .into_iter()
                    .map(|v| (v.field_path, v.rule_id, v.message))
                    .collect(),
            ),
            other => panic!("want a coded refusal, got {other:?}"),
        }
    }

    fn violation(path: &str, rule: &str, message: &str) -> Vec<(String, String, String)> {
        vec![(path.into(), rule.into(), message.into())]
    }

    /// An OTO create sends the pair's ID, the client list ID as given, both
    /// limit orders at the pair's base quantity scale and the 1e9 price
    /// scale, and the API's default self-trade prevention mode.
    #[test]
    fn an_oto_create_sends_both_limit_orders() {
        let client = client();
        let req = client.orders.encode_create_order_list(&oto()).unwrap();
        assert_eq!(req.subaccount_id, None);
        assert_eq!(req.symbol_id, 7);
        assert_eq!(req.client_list_id, "oto-1");
        assert_eq!(req.stp_mode, SelfTradePreventionMode::ExpireMaker);
        let working = req.working.as_option().expect("working");
        assert_eq!(working.side, Side::Buy);
        assert_eq!(working.base_qty_scaled, 200_000);
        assert_eq!(working.price_ticks, 60_000_000_000_000);
        assert!(working.post_only);
        assert_eq!(working.fee_asset, ProtoFeeAsset::FeeAssetUnspecified);
        match req.pending.as_ref() {
            Some(create_order_list_request::Pending::PendingOrder(pending)) => {
                assert_eq!(pending.side, Side::Sell);
                assert_eq!(pending.base_qty_scaled, 200_000);
                assert_eq!(pending.price_ticks, 61_000_000_000_000);
                assert!(!pending.post_only);
                assert_eq!(pending.fee_asset, ProtoFeeAsset::Quote);
            }
            other => panic!("want a pending order, got {other:?}"),
        }

        let mut params = oto();
        params.self_trade_prevention = Some(OrderSelfTradePrevention::ExpireBoth);
        params.subaccount_id = SubAccountScope::Id(5);
        params.symbol = String::new();
        params.symbol_id = Some(7);
        let req = client.orders.encode_create_order_list(&params).unwrap();
        assert_eq!(req.stp_mode, SelfTradePreventionMode::ExpireBoth);
        assert_eq!(req.subaccount_id, Some(5));
        assert_eq!(req.symbol_id, 7);
    }

    /// An OTOCO create's legs are the take-profit and stop-loss policies an
    /// order's attached risk sends for the same legs: the same builder.
    #[test]
    fn an_otoco_create_builds_its_legs_as_attached_risk() {
        let client = client();
        let req = client.orders.encode_create_order_list(&otoco()).unwrap();
        let oco = match req.pending.as_ref() {
            Some(create_order_list_request::Pending::PendingOco(oco)) => oco,
            other => panic!("want a pending OCO, got {other:?}"),
        };
        assert_eq!(oco.side, Side::Sell);
        assert_eq!(oco.base_qty_scaled, 150_000);
        let tp = oco.take_profit.as_option().expect("take_profit");
        assert_eq!(tp.trigger_price_ticks, 65_000_000_000_000);
        assert_eq!(
            tp.trigger_price_source,
            TriggerPriceSource::TriggerPriceSourceUnspecified
        );
        match tp.child.as_option().and_then(|c| c.execution.as_ref()) {
            Some(risk_execution::Execution::LimitGtc(limit)) => {
                assert_eq!(limit.price_ticks, 64_990_000_000_000)
            }
            other => panic!("take_profit child: {other:?}"),
        }
        let sl = oco.stop_loss.as_option().expect("stop_loss");
        assert_eq!(sl.trigger_price_ticks, 58_000_000_000_000);
        assert_eq!(sl.trigger_price_source, TriggerPriceSource::IndexPrice);
        assert!(matches!(
            sl.child.as_option().and_then(|c| c.execution.as_ref()),
            Some(risk_execution::Execution::MarketIoc(_))
        ));

        let mut order = OrdersService::create_params(
            "BTC-USDT",
            CreateSide::Buy,
            CreateOrderType::Limit,
            qty("0.002"),
            Some(price("60000")),
            None,
        );
        order.attached_risk = Some(AttachedRisk {
            take_profit: Some(take_profit()),
            stop_loss: Some(stop_loss()),
            trailing_stop: None,
            oco: true,
        });
        let order = client.orders.encode_create_params(&order).unwrap();
        let risk = order
            .order
            .as_option()
            .and_then(|o| o.attached_risk.as_option())
            .expect("attached risk");
        assert_eq!(risk.take_profit.as_option(), Some(tp));
        match risk.stop_leg.as_ref() {
            Some(risk_policy::StopLeg::StopLoss(attached)) => assert_eq!(&**attached, sl),
            other => panic!("attached stop leg: {other:?}"),
        }
    }

    /// Neither pending member breaks the contract's required oneof. Both,
    /// which the wire cannot carry, is the SDK's own refusal.
    #[test]
    fn a_create_needs_exactly_one_pending_member() {
        let client = client();
        let mut neither = oto();
        neither.pending_order = None;
        let (code, violations) = refusal(
            client
                .orders
                .encode_create_order_list(&neither)
                .unwrap_err(),
        );
        assert_eq!(code, "ERROR_CODE_VALIDATION_ERROR");
        assert_eq!(
            violations,
            violation("pending", "required", violation_text::ONEOF_REQUIRED)
        );

        let mut both = otoco();
        both.pending_order = oto().pending_order;
        match client.orders.encode_create_order_list(&both) {
            Err(Error::Validation(message)) => {
                assert!(message.contains("not both"), "{message}")
            }
            other => panic!("want Error::Validation, got {other:?}"),
        }
    }

    /// DECREMENT, a mode the contract names but an order list does not
    /// allow, is refused as the API answers it: `STP_MODE_NOT_ALLOWED`,
    /// naming no field. An unknown mode cannot be expressed: the mode is a
    /// typed enum.
    #[test]
    fn a_create_refuses_decrement() {
        let client = client();
        for mut params in [oto(), otoco()] {
            params.self_trade_prevention = Some(OrderSelfTradePrevention::Decrement);
            let (code, violations) =
                refusal(client.orders.encode_create_order_list(&params).unwrap_err());
            assert_eq!(code, "ERROR_CODE_STP_MODE_NOT_ALLOWED");
            assert!(violations.is_empty(), "{violations:?}");
        }
    }

    /// A client list ID is checked as `triggers.create_oco` checks its own,
    /// never trimmed: one that breaks the rule is refused with
    /// `CLIENT_LIST_ID_INVALID`, and answers before a mistake that only a
    /// validation rule names.
    #[test]
    fn a_create_refuses_a_client_list_id_that_breaks_its_rule() {
        let client = client();
        for bad in ["", " oto-1", "oto 1", "é", &"a".repeat(37)] {
            let mut params = oto();
            params.client_list_id = bad.into();
            params.self_trade_prevention = Some(OrderSelfTradePrevention::Decrement);
            let (code, violations) =
                refusal(client.orders.encode_create_order_list(&params).unwrap_err());
            assert_eq!(code, "ERROR_CODE_CLIENT_LIST_ID_INVALID", "{bad:?}");
            assert!(violations.is_empty(), "{bad:?}");
        }
        let mut params = oto();
        params.client_list_id = "a.b_c:d/e-f".repeat(3);
        let req = client.orders.encode_create_order_list(&params).unwrap();
        assert_eq!(req.client_list_id, params.client_list_id);
    }

    /// A member's quantity or price of zero is refused with the code a single
    /// order's is, `BAD_QTY` or `BAD_PRICE`, and the violation of the member's
    /// field.
    #[test]
    fn a_create_refuses_zero_quantities_and_prices() {
        let client = client();
        let zero_qty = || {
            Quantity::from_scaled(
                0,
                Some(8),
                crate::QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(7),
            )
            .unwrap()
        };
        let zero_price = || Price::from_ticks(0, None).unwrap();
        let mut working_qty = oto();
        working_qty.working.qty = zero_qty();
        let mut working_price = oto();
        working_price.working.price = zero_price();
        let mut pending_qty = oto();
        pending_qty.pending_order.as_mut().unwrap().qty = zero_qty();
        let mut pending_price = oto();
        pending_price.pending_order.as_mut().unwrap().price = zero_price();
        let mut oco_qty = otoco();
        oco_qty.pending_oco.as_mut().unwrap().qty = zero_qty();
        for (params, want, field) in [
            (working_qty, "ERROR_CODE_BAD_QTY", "working.base_qty_scaled"),
            (working_price, "ERROR_CODE_BAD_PRICE", "working.price_ticks"),
            (
                pending_qty,
                "ERROR_CODE_BAD_QTY",
                "pending_order.base_qty_scaled",
            ),
            (
                pending_price,
                "ERROR_CODE_BAD_PRICE",
                "pending_order.price_ticks",
            ),
            (oco_qty, "ERROR_CODE_BAD_QTY", "pending_oco.base_qty_scaled"),
        ] {
            let (code, violations) =
                refusal(client.orders.encode_create_order_list(&params).unwrap_err());
            assert_eq!(code, want, "{field}");
            assert_eq!(
                violations,
                violation(field, "int64.gt", "must be greater than 0")
            );
        }
    }

    /// The API codes a refused request with its first violation that has a
    /// precise code: a zero quantity answers before a missing pending member,
    /// which only a validation rule names, and after a client list ID, whose
    /// field comes first.
    #[test]
    fn a_zero_quantity_is_named_in_the_apis_order() {
        let client = client();
        let mut params = oto();
        params.pending_order = None;
        let (code, violations) =
            refusal(client.orders.encode_create_order_list(&params).unwrap_err());
        assert_eq!(code, "ERROR_CODE_VALIDATION_ERROR");
        assert_eq!(violations[0].0, "pending");

        params.working.qty = Quantity::from_scaled(
            0,
            Some(8),
            crate::QuantityDomain::OrderBase,
            Some("BTC-USDT".into()),
            Some(7),
        )
        .unwrap();
        let (code, _) = refusal(client.orders.encode_create_order_list(&params).unwrap_err());
        assert_eq!(code, "ERROR_CODE_BAD_QTY");

        params.client_list_id = String::new();
        let (code, _) = refusal(client.orders.encode_create_order_list(&params).unwrap_err());
        assert_eq!(code, "ERROR_CODE_CLIENT_LIST_ID_INVALID");
    }

    /// An OCO leg is refused as an attached leg is: a missing trigger price
    /// with `TRIGGER_PRICE_INVALID`, a limit leg without its price with
    /// `BAD_PRICE`, and the mark price with
    /// `TRIGGER_PRICE_SOURCE_UNSUPPORTED`, which the handler checks after
    /// request validation.
    #[test]
    fn a_create_refuses_an_oco_leg_as_an_attached_leg() {
        let client = client();
        let with_leg = |take_profit: RiskLeg| {
            let mut params = otoco();
            params.pending_oco.as_mut().unwrap().take_profit = take_profit;
            params
        };
        let no_trigger = RiskLeg {
            trigger_price: None,
            ..take_profit()
        };
        let (code, _) = refusal(
            client
                .orders
                .encode_create_order_list(&with_leg(no_trigger))
                .unwrap_err(),
        );
        assert_eq!(code, "ERROR_CODE_TRIGGER_PRICE_INVALID");
        let no_limit = RiskLeg {
            limit_price: None,
            ..take_profit()
        };
        let (code, _) = refusal(
            client
                .orders
                .encode_create_order_list(&with_leg(no_limit))
                .unwrap_err(),
        );
        assert_eq!(code, "ERROR_CODE_BAD_PRICE");
        let mark = take_profit().with_trigger_price_source(TriggerPriceSourceKind::MarkPrice);
        let (code, _) = refusal(
            client
                .orders
                .encode_create_order_list(&with_leg(mark.clone()))
                .unwrap_err(),
        );
        assert_eq!(code, "ERROR_CODE_TRIGGER_PRICE_SOURCE_UNSUPPORTED");
        let mut params = with_leg(mark);
        params.self_trade_prevention = Some(OrderSelfTradePrevention::Decrement);
        let (code, _) = refusal(client.orders.encode_create_order_list(&params).unwrap_err());
        assert_eq!(
            code, "ERROR_CODE_STP_MODE_NOT_ALLOWED",
            "the STP mode before the handler"
        );
    }

    /// A list read's filters: the market by name, a phase label in any
    /// case, the open-only flag, both time bounds, the page size and token.
    /// None of them sends every pair and phase with the server's page size.
    #[tokio::test]
    async fn a_list_sends_its_filters() {
        let client = client();
        let start = UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let end = start + Duration::from_secs(3_600);
        let req = client
            .orders
            .encode_list_order_lists(ListOrderListsOpts {
                subaccount_id: SubAccountScope::Id(5),
                symbol: Some("BTC-USDT".into()),
                phase: Some("Pending_Submitted".into()),
                open_only: true,
                start_time: Some(start),
                end_time: Some(end),
                limit: Some(500),
                page_token: Some("next".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(req.subaccount_id, Some(5));
        assert_eq!(req.symbol_id, 7);
        assert_eq!(req.phase, OrderListPhase::PENDING_SUBMITTED);
        assert!(req.open_only);
        let ts = req.start_time.as_option().unwrap();
        assert_eq!((ts.seconds, ts.nanos), (1_700_000_000, 123_000_000));
        let ts = req.end_time.as_option().unwrap();
        assert_eq!((ts.seconds, ts.nanos), (1_700_003_600, 123_000_000));
        assert_eq!(req.limit, 500);
        assert_eq!(req.page_token, "next");

        let req = client
            .orders
            .encode_list_order_lists(ListOrderListsOpts::default())
            .await
            .unwrap();
        assert_eq!(req.subaccount_id, None);
        assert_eq!(req.symbol_id, 0);
        assert_eq!(req.phase, OrderListPhase::LIST_PHASE_UNSPECIFIED);
        assert!(!req.open_only);
        assert!(req.start_time.as_option().is_none());
        assert!(req.end_time.as_option().is_none());
        assert_eq!(req.limit, 0);
        assert_eq!(req.page_token, "");

        let req = client
            .orders
            .encode_list_order_lists(ListOrderListsOpts {
                symbol_id: Some(9),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(req.symbol_id, 9);
    }

    /// A page size above 500, a phase this SDK does not name, a blank market
    /// and a market by name and ID are refused before sending.
    #[tokio::test]
    async fn a_list_refuses_filters_outside_the_contract() {
        let client = client();
        for opts in [
            ListOrderListsOpts {
                limit: Some(501),
                ..Default::default()
            },
            ListOrderListsOpts {
                phase: Some("open".into()),
                ..Default::default()
            },
            ListOrderListsOpts {
                symbol: Some(" ".into()),
                ..Default::default()
            },
            ListOrderListsOpts {
                symbol: Some("BTC-USDT".into()),
                symbol_id: Some(7),
                ..Default::default()
            },
        ] {
            match client.orders.encode_list_order_lists(opts.clone()).await {
                Err(Error::Validation(_)) => {}
                other => panic!("{opts:?}: want Error::Validation, got {other:?}"),
            }
        }
    }

    /// Every phase label a read writes is one the filter takes, and the
    /// filter sends that phase.
    #[test]
    fn phase_filter_labels_are_the_read_labels() {
        for label in ORDER_LIST_PHASE_VALUES {
            let phase = phase_filter(label).unwrap();
            assert_eq!(
                crate::codecs::decode::order_list_phase_label(phase.into()),
                *label
            );
        }
        assert_eq!(ORDER_LIST_PHASE_VALUES.len(), 6);
    }

    /// An order list ID that names 0 breaks the contract's `fixed64.gt`
    /// rule, and one of another kind or malformed does not decode.
    #[test]
    fn order_list_ids_are_checked_before_sending() {
        let kind = f::cancel_order_list_request::ORDER_LIST_ID;
        assert_eq!(
            order_list_id_input(kind, &pid::test_id(IdKind::OrderList, 70)).unwrap(),
            70
        );
        let (code, violations) = refusal(order_list_id_input(kind, "ol_1").unwrap_err());
        assert_eq!(code, "ERROR_CODE_VALIDATION_ERROR");
        assert_eq!(
            violations,
            violation("order_list_id", "fixed64.gt", "must be greater than 0")
        );
        for bad in ["", "70", &pid::test_id(IdKind::Order, 70), "ol_0"] {
            match order_list_id_input(kind, bad) {
                Err(Error::Validation(message)) => {
                    assert!(message.contains("order_list_id"), "{bad:?}: {message}")
                }
                other => panic!("{bad:?}: want Error::Validation, got {other:?}"),
            }
        }
    }
}
