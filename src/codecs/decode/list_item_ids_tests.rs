//! A list item without its identifying ID is refused with
//! `Error::ResponseContract`, as an order, trigger or transfer without its ID
//! already is: a trade (of a trades page or of an order) without its
//! `match_id`, `order_id` or `symbol_id`, a balance, balance history series or
//! dust balance (listed or quoted) without its `asset_id`, and a market without
//! its `symbol_id`. None of these IDs is ever 0: match IDs start above 0, and
//! asset 0 and symbol 0 are "all" in requests. An empty list stays empty, and
//! a real item with zero amounts decodes.

use super::*;
use crate::errors::{Error, Result};
use crate::proto::auth::v1::{GetSubaccountResponse, Subaccount};
use crate::proto::ledger::read::v1::{
    AssetBalance, BalanceSeries, GetBalanceHistoryResponse, GetBalancesResponse,
};
#[cfg(feature = "marketoverview")]
use crate::proto::marketoverview::v1::{ListMarketOverviewResponse, MarketOverview};
use crate::proto::orders::v1::{GetOrderResponse, GetUserTradesResponse, Order, UserTrade};
#[cfg(feature = "transfers")]
use crate::proto::transfer::v1::{
    DustBalance, ListDustBalancesResponse, QuoteDustConversionResponse,
};

fn refused<T: std::fmt::Debug>(got: Result<T>, operation: &str, field: &str) {
    match got {
        Err(Error::ResponseContract { context, message })
            if context == operation && message == format!("missing {field}") => {}
        other => panic!("want {operation} refused for missing {field}, got {other:?}"),
    }
}

fn trades(trade: UserTrade) -> Result<crate::models::UserTradesList> {
    user_trades_list_from_proto(&GetUserTradesResponse {
        trades: vec![trade],
        ..Default::default()
    })
}

#[test]
fn a_trade_without_one_of_its_ids_is_refused() {
    refused(trades(UserTrade::default()), "GetUserTrades", "match_id");
    let without_order = UserTrade {
        match_id: 9,
        symbol_id: 1,
        ..Default::default()
    };
    refused(trades(without_order), "GetUserTrades", "order_id");
    let without_market = UserTrade {
        match_id: 9,
        order_id: 7,
        ..Default::default()
    };
    refused(trades(without_market), "GetUserTrades", "symbol_id");
    let order = get_order_from_proto(&GetOrderResponse {
        order: Order {
            order_id: 7,
            ..Default::default()
        }
        .into(),
        trades: vec![UserTrade::default()],
        ..Default::default()
    });
    refused(order, "GetOrder", "match_id");
}

#[test]
fn a_balance_or_series_without_its_asset_is_refused() {
    let balances = balances_list_from_proto(&GetBalancesResponse {
        balances: vec![AssetBalance::default()],
        ..Default::default()
    });
    refused(balances, "GetBalances", "asset_id");
    let subaccount = get_subaccount_from_proto(&GetSubaccountResponse {
        subaccount: Subaccount {
            id: 4,
            ..Default::default()
        }
        .into(),
        balances: GetBalancesResponse {
            balances: vec![AssetBalance::default()],
            ..Default::default()
        }
        .into(),
        ..Default::default()
    });
    refused(subaccount, "GetSubaccount", "asset_id");
    let history = balance_history_from_proto(&GetBalanceHistoryResponse {
        series: vec![BalanceSeries::default()],
        ..Default::default()
    });
    refused(history, "GetBalanceHistory", "asset_id");
}

#[cfg(feature = "transfers")]
#[test]
fn a_dust_balance_without_its_asset_is_refused() {
    let listed = dust_balances_from_proto(&ListDustBalancesResponse {
        balances: vec![DustBalance::default()],
        ..Default::default()
    });
    refused(listed, "ListDustBalances", "asset_id");
    let quoted = dust_quote_from_proto(&QuoteDustConversionResponse {
        balances: vec![DustBalance::default()],
        ..Default::default()
    });
    refused(quoted, "QuoteDustConversion", "asset_id");
}

#[cfg(feature = "marketoverview")]
#[test]
fn a_market_without_its_symbol_id_is_refused() {
    let markets = market_overview_list_from_proto(&ListMarketOverviewResponse {
        markets: vec![MarketOverview::default()],
        ..Default::default()
    });
    refused(markets, "ListMarketOverview", "symbol_id");
}

#[test]
fn empty_lists_stay_empty() {
    let trades = user_trades_list_from_proto(&GetUserTradesResponse::default()).unwrap();
    assert!(trades.trades.is_empty());
    let history = balance_history_from_proto(&GetBalanceHistoryResponse::default()).unwrap();
    assert!(history.series.is_empty());
    #[cfg(feature = "transfers")]
    assert!(
        dust_balances_from_proto(&ListDustBalancesResponse::default())
            .unwrap()
            .balances
            .is_empty()
    );
    #[cfg(feature = "marketoverview")]
    assert!(
        market_overview_list_from_proto(&ListMarketOverviewResponse::default())
            .unwrap()
            .markets
            .is_empty()
    );
}

#[test]
fn real_items_with_zero_amounts_decode() {
    let list = trades(UserTrade {
        match_id: 9,
        order_id: 7,
        symbol_id: 1,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(list.trades.len(), 1);
    assert_eq!(list.trades[0].match_id, "9");
    assert_eq!(list.trades[0].symbol_id, 1);
    assert!(
        list.trades[0]
            .qty
            .as_ref()
            .is_none_or(|q| q.as_scaled() == 0)
    );
    let series = balance_history_from_proto(&GetBalanceHistoryResponse {
        series: vec![BalanceSeries {
            asset_id: 3,
            ..Default::default()
        }],
        ..Default::default()
    })
    .unwrap()
    .series;
    assert_eq!(series.len(), 1);
    assert_eq!(series[0].asset_id, 3);
    assert!(series[0].balance.is_empty());
    #[cfg(feature = "transfers")]
    {
        let dust = dust_balances_from_proto(&ListDustBalancesResponse {
            balances: vec![DustBalance {
                asset_id: 3,
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap()
        .balances;
        assert_eq!(dust.len(), 1);
        assert_eq!(dust[0].asset_id, 3);
        assert_eq!(dust[0].amount.as_scaled(), 0);
    }
    #[cfg(feature = "marketoverview")]
    {
        let markets = market_overview_list_from_proto(&ListMarketOverviewResponse {
            markets: vec![MarketOverview {
                symbol_id: 1,
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap()
        .markets;
        assert_eq!(markets.len(), 1);
        assert_eq!(markets[0].symbol_id, 1);
    }
}
