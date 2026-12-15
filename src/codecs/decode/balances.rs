//! Ledger balance / transfer decoders.

use crate::codecs::decode::common::{require_id, require_str_id};
use crate::codecs::decode::money::decode_asset_amount_u128;
use crate::codecs::scalars::{LEDGER_SCALE, u128_to_str};
use crate::errors::{Error, Result};
use crate::models::{
    AssetBalance, BalanceHistory, BalanceHistorySeries, BalanceUpdate, BalanceUpdateAccount,
    BalanceUpdateAsset, BalancesList, LedgerTransfer, TradingEpoch, TransferSide, TransfersList,
};
use crate::proto::ledger::read::v1::{
    AssetBalance as ProtoAssetBalance, BalanceRange, BalanceUpdate as ProtoBalanceUpdate,
    GetBalanceHistoryResponse, GetBalancesResponse, ListTransfersResponse, TransferRow,
    TransferSide as ProtoTransferSide, TransferSideKind,
};
use crate::proto::ledger::v1::AccountCode;
use crate::proto::polyester::r#type::v1::U128;
use crate::public_id::{self as pid, fields::ledger_read_v1 as f};
use crate::types::QuantityDomain;

fn u128_field(msg: Option<&U128>) -> String {
    match msg {
        Some(u) => u128_to_str(u.hi, u.lo),
        None => "0".to_owned(),
    }
}

fn balance_range_label(range: buffa::EnumValue<BalanceRange>) -> String {
    match range.as_known() {
        Some(BalanceRange::Day1) => "1d".to_owned(),
        Some(BalanceRange::Day7) => "7d".to_owned(),
        Some(BalanceRange::Day30) => "30d".to_owned(),
        Some(BalanceRange::Day90) => "90d".to_owned(),
        Some(BalanceRange::Day180) => "180d".to_owned(),
        Some(BalanceRange::Day365) => "365d".to_owned(),
        Some(_) => String::new(),
        None => format!("UNKNOWN({})", range.to_i32()),
    }
}

pub fn asset_balance_from_proto(msg: &ProtoAssetBalance) -> AssetBalance {
    AssetBalance {
        asset_id: msg.asset_id,
        trading: u128_field(msg.trading.as_option()),
        funding: u128_field(msg.funding.as_option()),
        reserved: u128_field(msg.reserved.as_option()),
        available: u128_field(msg.available.as_option()),
        funding_revision: msg.funding_revision,
    }
}

/// A `GetBalances` reply, refused with `Error::ResponseContract` when a
/// balance has no `asset_id`.
pub fn balances_list_from_proto(msg: &GetBalancesResponse) -> Result<BalancesList> {
    balances_list("GetBalances", msg)
}

pub(crate) fn balances_list(operation: &str, msg: &GetBalancesResponse) -> Result<BalancesList> {
    for balance in &msg.balances {
        require_id(operation, "asset_id", u64::from(balance.asset_id))?;
    }
    Ok(BalancesList {
        balances: msg.balances.iter().map(asset_balance_from_proto).collect(),
        trading_epoch: TradingEpoch::new(msg.trading_epoch),
        trading_sequence: msg.trading_sequence,
        trading_applied_through_ts_ns: msg.trading_applied_through_ts_ns,
    })
}

fn optional_u128(msg: Option<&U128>) -> Option<String> {
    msg.map(|u| u128_to_str(u.hi, u.lo))
}

fn balance_update_asset_from_proto(msg: &ProtoAssetBalance) -> BalanceUpdateAsset {
    BalanceUpdateAsset {
        asset_id: msg.asset_id,
        trading: optional_u128(msg.trading.as_option()),
        reserved: optional_u128(msg.reserved.as_option()),
        available: optional_u128(msg.available.as_option()),
        funding: optional_u128(msg.funding.as_option()),
        funding_revision: msg.funding_revision,
    }
}

/// Decode one balance stream publication as it is, with no buffering or
/// reordering: an unknown `account` value is kept as
/// [`BalanceUpdateAccount::Unknown`] instead of failing the stream.
pub fn balance_update_from_proto(msg: &ProtoBalanceUpdate) -> BalanceUpdate {
    let account = match msg.account.as_known() {
        Some(AccountCode::TRADING) => BalanceUpdateAccount::Trading,
        Some(AccountCode::FUNDING) => BalanceUpdateAccount::Funding,
        _ => BalanceUpdateAccount::Unknown(msg.account.to_i32()),
    };
    BalanceUpdate {
        account,
        trading_epoch: TradingEpoch::new(msg.trading_epoch),
        trading_sequence: msg.trading_sequence,
        complete: msg.complete,
        balances: msg
            .balances
            .iter()
            .map(balance_update_asset_from_proto)
            .collect(),
        transfers: msg.transfers.iter().map(transfer_row_from_proto).collect(),
        trading_applied_through_ts_ns: msg.trading_applied_through_ts_ns,
    }
}

/// Decode a balance history. Each series' `balance` is decoded exactly from
/// its `U128` values at the 18-decimal ledger scale.
///
/// A series with another number of balances than the response's `points`,
/// or a balance above the largest amount this SDK represents (2^127 - 1 at
/// 10^-18), is an [`Error::ResponseContract`]: the contract aligns one
/// balance with each point. A server on the previous contract sends its
/// balances in a field this SDK no longer reads, so its series arrive empty
/// and are refused here instead of reading as no balances.
/// Refuses a history whose first point comes after its last.
fn history_window(operation: &str, start_ts_sec: u32, end_ts_sec: u32) -> Result<()> {
    if start_ts_sec > end_ts_sec {
        return Err(Error::response_contract(
            operation,
            format!("start_ts_sec {start_ts_sec} is after end_ts_sec {end_ts_sec}"),
        ));
    }
    Ok(())
}

pub fn balance_history_from_proto(msg: &GetBalanceHistoryResponse) -> Result<BalanceHistory> {
    history_window("GetBalanceHistory", msg.start_ts_sec, msg.end_ts_sec)?;
    let points = usize::try_from(msg.points).unwrap_or(usize::MAX);
    let series = msg
        .series
        .iter()
        .map(|s| {
            require_id("GetBalanceHistory", "asset_id", u64::from(s.asset_id))?;
            if s.balance.len() != points {
                return Err(Error::response_contract(
                    "GetBalanceHistory",
                    format!(
                        "series of asset {} has {} balances for {} points",
                        s.asset_id,
                        s.balance.len(),
                        msg.points
                    ),
                ));
            }
            let mut balance = Vec::with_capacity(points);
            for value in &s.balance {
                balance.push(
                    decode_asset_amount_u128(
                        value.hi,
                        value.lo,
                        Some(LEDGER_SCALE),
                        QuantityDomain::LedgerE18,
                        Some(s.asset_id),
                    )
                    .ok_or_else(|| {
                        Error::response_contract(
                            "GetBalanceHistory",
                            format!("balance of asset {} is out of range", s.asset_id),
                        )
                    })?,
                );
            }
            Ok(BalanceHistorySeries {
                asset_id: s.asset_id,
                account_code: s.account_code.to_i32(),
                balance,
            })
        })
        .collect::<Result<_>>()?;
    Ok(BalanceHistory {
        range: balance_range_label(msg.range),
        bucket: msg.bucket.clone(),
        start_ts_sec: msg.start_ts_sec as i64,
        end_ts_sec: msg.end_ts_sec as i64,
        points: msg.points,
        series,
    })
}

/// Decodes equity chart series. An equity series or BTC price series without
/// one value per point, or a window that ends before it starts, is refused
/// with [`Error::ResponseContract`], as a balance history's misaligned series
/// is.
pub fn equity_history_from_proto(
    msg: &crate::proto::ledger::read::v1::GetEquityHistorySeriesResponse,
) -> Result<crate::models::EquityHistory> {
    use crate::models::{EquityHistory, EquityHistorySeries};
    use crate::proto::ledger::read::v1::__buffa::oneof::equity_series::Grouping;
    history_window("GetEquityHistorySeries", msg.start_ts_sec, msg.end_ts_sec)?;
    let points = usize::try_from(msg.points).unwrap_or(usize::MAX);
    for (index, series) in msg.series.iter().enumerate() {
        if series.equity_q.len() != points {
            return Err(Error::response_contract(
                "GetEquityHistorySeries",
                format!(
                    "series {index} has {} values for {} points",
                    series.equity_q.len(),
                    msg.points
                ),
            ));
        }
    }
    if msg.btc_prices_q.len() != points {
        return Err(Error::response_contract(
            "GetEquityHistorySeries",
            format!(
                "btc_prices_q has {} values for {} points",
                msg.btc_prices_q.len(),
                msg.points
            ),
        ));
    }
    Ok(EquityHistory {
        range: balance_range_label(msg.range),
        bucket: msg.bucket.clone(),
        start_ts_sec: msg.start_ts_sec as i64,
        end_ts_sec: msg.end_ts_sec as i64,
        quote_asset: msg.quote_asset.clone(),
        points: msg.points,
        btc_prices_q: msg.btc_prices_q.clone(),
        series: msg
            .series
            .iter()
            .map(|s| {
                let mut row = EquityHistorySeries {
                    account_code: 0,
                    account_name: String::new(),
                    asset_id: 0,
                    asset_symbol: String::new(),
                    portfolio_account_id: String::new(),
                    portfolio_remaining: false,
                    equity_q: s.equity_q.clone(),
                };
                match s.grouping.as_ref() {
                    Some(Grouping::Account(a)) => {
                        row.account_code = a.account_code;
                        row.account_name = a.name.clone();
                    }
                    Some(Grouping::Asset(a)) => {
                        row.asset_id = a.id;
                        row.asset_symbol = a.symbol.clone();
                    }
                    Some(Grouping::PortfolioAccount(a)) => {
                        row.portfolio_account_id = pid::optional_text(
                            f::portfolio_account_grouping::ACCOUNT_ID,
                            a.account_id,
                        )
                        .unwrap_or_default();
                        row.portfolio_remaining = a.remaining;
                    }
                    None => {}
                }
                row
            })
            .collect(),
    })
}

fn transfer_side_kind_label(kind: buffa::EnumValue<TransferSideKind>) -> String {
    match kind.as_known() {
        Some(TransferSideKind::FundingAccount) => "funding_account".to_owned(),
        Some(TransferSideKind::TradingAccount) => "trading_account".to_owned(),
        Some(TransferSideKind::ExternalAddress) => "external_address".to_owned(),
        Some(TransferSideKind::PrivateCounterparty) => "private_counterparty".to_owned(),
        Some(TransferSideKind::FeeAccount) => "fee_account".to_owned(),
        Some(TransferSideKind::SystemAccount) => "system_account".to_owned(),
        Some(TransferSideKind::TRANSFER_SIDE_KIND_UNSPECIFIED) | None => String::new(),
    }
}

fn transfer_side_from_proto(msg: Option<&ProtoTransferSide>) -> Option<TransferSide> {
    let msg = msg?;
    let side = TransferSide {
        kind: transfer_side_kind_label(msg.kind),
        account_id: pid::optional_text(f::transfer_side::ACCOUNT_ID, msg.account_id)
            .unwrap_or_default(),
        address: msg.address.clone(),
        chain_id: msg.chain_id,
    };
    if side.kind.is_empty()
        && side.account_id.is_empty()
        && side.address.is_empty()
        && side.chain_id.is_none()
    {
        None
    } else {
        Some(side)
    }
}

pub fn transfer_row_from_proto(msg: &TransferRow) -> LedgerTransfer {
    LedgerTransfer {
        asset_id: msg.asset_id,
        amount: u128_field(msg.amount_e18.as_option()),
        transfer_type: msg.transfer_code.to_i32(),
        account_code: msg.account_code.to_i32(),
        timestamp: msg.ts_us as i64,
        ts_ns: msg.ts_ns,
        tx_id: msg.flow_id.clone(),
        is_debit: msg.is_debit,
        source: transfer_side_from_proto(msg.source.as_option()),
        destination: transfer_side_from_proto(msg.destination.as_option()),
        transfer_id: pid::decimal_text(f::transfer_row::TRANSFER_ID, &msg.transfer_id),
        balance_after: msg
            .balance_after_e18
            .as_option()
            .map(|u| u128_to_str(u.hi, u.lo)),
        link_id: (msg.link_id != 0).then(|| msg.link_id.to_string()),
    }
}

/// A transfer row, refused with `Error::ResponseContract` without its
/// transfer ID: an empty one, or the decimal `"0"`, which is written as
/// nothing.
pub(crate) fn required_transfer_row(operation: &str, row: &TransferRow) -> Result<LedgerTransfer> {
    let transfer = transfer_row_from_proto(row);
    require_str_id(operation, "transfer_id", &transfer.transfer_id)?;
    Ok(transfer)
}

/// Decode a `ListTransfers` answer, refused with `Error::ResponseContract`
/// when a row has no transfer ID.
pub fn transfers_list_from_proto(msg: &ListTransfersResponse) -> Result<TransfersList> {
    Ok(TransfersList {
        transfers: msg
            .transfers
            .iter()
            .map(|row| required_transfer_row("ListTransfers", row))
            .collect::<Result<_>>()?,
        next_page_token: msg.next_page_token.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::ledger::read::v1::__buffa::oneof::equity_series::Grouping;
    use crate::proto::ledger::read::v1::{
        AccountGrouping, BalanceSeries, GetBalanceHistoryResponse, GetEquityHistorySeriesResponse,
        ListTransfersResponse, PortfolioAccountGrouping,
    };
    use crate::public_id::{IdKind, test_id as pid};

    #[test]
    fn balances_list_maps_u128() {
        let msg = GetBalancesResponse {
            balances: vec![ProtoAssetBalance {
                asset_id: 7,
                trading: U128 {
                    hi: 0,
                    lo: 500,
                    ..Default::default()
                }
                .into(),
                funding_revision: u64::MAX - 1,
                ..Default::default()
            }],
            trading_epoch: u64::MAX,
            trading_sequence: u64::MAX - 2,
            trading_applied_through_ts_ns: u64::MAX - 3,
            ..Default::default()
        };
        let list = balances_list_from_proto(&msg).unwrap();
        assert_eq!(list.balances.len(), 1);
        assert_eq!(list.balances[0].asset_id, 7);
        assert_eq!(list.balances[0].trading, "500");
        assert_eq!(list.balances[0].funding_revision, u64::MAX - 1);
        // The position keeps every bit of its unsigned 64-bit values.
        assert_eq!(list.trading_epoch, TradingEpoch::new(u64::MAX));
        assert_eq!(list.trading_epoch.get(), u64::MAX);
        assert_eq!(list.trading_sequence, u64::MAX - 2);
        assert_eq!(list.trading_applied_through_ts_ns, u64::MAX - 3);

        // M5: 1e18 ledger integer must stay as the scaled string (not re-scaled to "1").
        let one_e18 = GetBalancesResponse {
            balances: vec![ProtoAssetBalance {
                asset_id: 1,
                trading: U128 {
                    hi: 0,
                    lo: 1_000_000_000_000_000_000,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let list = balances_list_from_proto(&one_e18).unwrap();
        assert_eq!(list.balances[0].trading, "1000000000000000000");
    }

    #[test]
    fn balances_list_without_a_position_reads_zero() {
        let list = balances_list_from_proto(&GetBalancesResponse::default()).unwrap();
        assert!(list.balances.is_empty());
        assert_eq!(list.trading_epoch, TradingEpoch::default());
        assert_eq!(
            (list.trading_sequence, list.trading_applied_through_ts_ns),
            (0, 0)
        );
    }

    /// A TRADING update keeps its position, its Trading fields and its
    /// transfer legs; the Funding fields it leaves unset read `None`, not 0.
    #[test]
    fn trading_balance_update_keeps_position_fields_and_legs() {
        let msg = ProtoBalanceUpdate {
            account: AccountCode::TRADING.into(),
            trading_epoch: 4_294_967_303,
            trading_sequence: 43,
            complete: true,
            trading_applied_through_ts_ns: 1_767_225_600_123_456_789,
            balances: vec![ProtoAssetBalance {
                asset_id: 2,
                trading: u128(250).into(),
                reserved: U128::default().into(),
                available: u128(250).into(),
                ..Default::default()
            }],
            transfers: vec![TransferRow {
                asset_id: 2,
                amount_e18: u128(25).into(),
                transfer_id: "340282366920938463463374607431768211455".into(),
                ts_us: 1_767_225_600_123_456,
                ts_ns: 1_767_225_600_123_456_789,
                is_debit: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let update = balance_update_from_proto(&msg);
        assert_eq!(update.account, BalanceUpdateAccount::Trading);
        assert_eq!(update.trading_epoch.get(), 4_294_967_303);
        assert_eq!(update.trading_sequence, 43);
        assert!(update.complete);
        assert_eq!(
            update.trading_applied_through_ts_ns,
            1_767_225_600_123_456_789
        );
        assert_eq!(
            update.balances,
            vec![BalanceUpdateAsset {
                asset_id: 2,
                trading: Some("250".into()),
                reserved: Some("0".into()),
                available: Some("250".into()),
                funding: None,
                funding_revision: 0,
            }]
        );
        let leg = &update.transfers[0];
        assert_eq!(leg.ts_ns, 1_767_225_600_123_456_789);
        assert_eq!(leg.timestamp, 1_767_225_600_123_456);
        // The wire's decimal u128, as REST writes it.
        assert_eq!(leg.transfer_id, "xfr_YcVfxkQb6JRzqk5kF2tNLv");
        assert!(leg.is_debit);
    }

    /// A FUNDING update has no position: its Trading fields read `None`.
    /// An account value this SDK does not know is kept, not refused.
    #[test]
    fn funding_and_unknown_balance_updates_decode() {
        let funding = balance_update_from_proto(&ProtoBalanceUpdate {
            account: AccountCode::FUNDING.into(),
            balances: vec![ProtoAssetBalance {
                asset_id: 1,
                funding: u128(1_000_500_000_000_000_000_000).into(),
                funding_revision: 81,
                ..Default::default()
            }],
            ..Default::default()
        });
        assert_eq!(funding.account, BalanceUpdateAccount::Funding);
        assert_eq!(funding.trading_epoch, TradingEpoch::default());
        assert_eq!(funding.trading_sequence, 0);
        assert!(funding.transfers.is_empty());
        let asset = &funding.balances[0];
        assert_eq!(asset.funding.as_deref(), Some("1000500000000000000000"));
        assert_eq!(asset.funding_revision, 81);
        assert_eq!(
            (&asset.trading, &asset.reserved, &asset.available),
            (&None, &None, &None)
        );

        let unknown = balance_update_from_proto(&ProtoBalanceUpdate {
            account: buffa::EnumValue::from(999),
            ..Default::default()
        });
        assert_eq!(unknown.account, BalanceUpdateAccount::Unknown(999));
    }

    fn u128(value: u128) -> U128 {
        U128 {
            hi: (value >> 64) as u64,
            lo: value as u64,
            ..Default::default()
        }
    }

    #[test]
    fn balance_history_maps_range_and_series() {
        let msg = GetBalanceHistoryResponse {
            range: BalanceRange::Day7.into(),
            bucket: "1h".into(),
            start_ts_sec: 100,
            end_ts_sec: 200,
            points: 2,
            series: vec![BalanceSeries {
                asset_id: 1,
                balance: vec![u128(100), u128(1_500_000_000_000_000_000)],
                ..Default::default()
            }],
            ..Default::default()
        };
        let result = balance_history_from_proto(&msg).unwrap();
        assert_eq!(result.range, "7d");
        assert_eq!(result.bucket, "1h");
        assert_eq!(result.series.len(), 1);
        let balance = &result.series[0].balance;
        assert_eq!(
            balance.iter().map(|b| b.as_scaled()).collect::<Vec<_>>(),
            vec![100, 1_500_000_000_000_000_000]
        );
        assert!(balance.iter().all(|b| b.scale() == Some(18)
            && b.domain() == QuantityDomain::LedgerE18
            && b.asset_id() == Some(1)));
    }

    /// A balance above the previous 7-decimal field's limit
    /// (1,844,674,407,370.9551615 units) decodes exactly, digit for digit.
    #[test]
    fn balance_history_decodes_exact_u128_balances() {
        use crate::proto::ledger::read::v1::BalanceSeries;

        let big = 1_844_674_407_370_955_161_549_999_999_999_999u128;
        let msg = GetBalanceHistoryResponse {
            points: 2,
            series: vec![BalanceSeries {
                asset_id: 1,
                account_code: buffa::EnumValue::from(-7),
                balance: vec![u128(big), u128(i128::MAX as u128)],
                ..Default::default()
            }],
            ..Default::default()
        };

        let result = balance_history_from_proto(&msg).unwrap();
        assert_eq!(result.series[0].balance[0].as_scaled(), big as i128);
        assert_eq!(result.series[0].balance[1].as_scaled(), i128::MAX);
        assert_eq!(result.series[0].account_code, -7);
    }

    /// One balance per point: a series of another length, such as the empty
    /// series a server on the previous contract yields, is refused, as is a
    /// balance this SDK cannot represent.
    #[test]
    fn balance_history_refuses_misaligned_or_unrepresentable_series() {
        use crate::proto::ledger::read::v1::BalanceSeries;

        for (points, balance) in [
            (2, vec![]),
            (2, vec![u128(1)]),
            (1, vec![u128(1), u128(2)]),
            (1, vec![u128(i128::MAX as u128 + 1)]),
            (1, vec![u128(u128::MAX)]),
        ] {
            let msg = GetBalanceHistoryResponse {
                points,
                series: vec![BalanceSeries {
                    asset_id: 3,
                    balance: balance.clone(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let err = balance_history_from_proto(&msg).unwrap_err();
            assert!(
                matches!(err, Error::ResponseContract { .. }),
                "{points}/{balance:?}: {err:?}"
            );
        }
        let empty = GetBalanceHistoryResponse {
            points: 0,
            series: vec![BalanceSeries {
                asset_id: 3,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(
            balance_history_from_proto(&empty).unwrap().series[0]
                .balance
                .is_empty()
        );
    }

    /// As a balance history refuses a series without one balance per point,
    /// an equity history refuses an equity or BTC price series without one
    /// value per point; both refuse a window that ends before it starts.
    #[test]
    fn equity_history_refuses_misaligned_series_or_a_reversed_window() {
        use crate::proto::ledger::read::v1::EquitySeries;
        let answer = |equity_q: Vec<i64>, btc_prices_q: Vec<i64>, start_ts_sec: u32| {
            GetEquityHistorySeriesResponse {
                start_ts_sec,
                end_ts_sec: 200,
                points: 2,
                series: vec![EquitySeries {
                    equity_q,
                    ..Default::default()
                }],
                btc_prices_q,
                ..Default::default()
            }
        };
        for (case, msg) in [
            ("short equity series", answer(vec![1], vec![10, 20], 100)),
            ("short btc prices", answer(vec![1, 2], vec![10], 100)),
            ("start after end", answer(vec![1, 2], vec![10, 20], 300)),
        ] {
            let err = equity_history_from_proto(&msg).unwrap_err();
            assert!(
                matches!(&err, Error::ResponseContract { .. })
                    && err.to_string().contains("GetEquityHistorySeries"),
                "{case}: {err:?}"
            );
        }
        assert!(equity_history_from_proto(&answer(vec![1, 2], vec![10, 20], 100)).is_ok());
        let err = balance_history_from_proto(&GetBalanceHistoryResponse {
            start_ts_sec: 300,
            end_ts_sec: 200,
            ..Default::default()
        })
        .unwrap_err();
        assert!(
            matches!(&err, Error::ResponseContract { .. })
                && err.to_string().contains("GetBalanceHistory"),
            "{err:?}"
        );
    }

    #[test]
    fn equity_history_maps_account_grouping() {
        let msg = GetEquityHistorySeriesResponse {
            range: BalanceRange::Day30.into(),
            bucket: "1d".into(),
            start_ts_sec: 1,
            end_ts_sec: 2,
            quote_asset: "USD".into(),
            points: 1,
            series: vec![crate::proto::ledger::read::v1::EquitySeries {
                equity_q: vec![999],
                grouping: Some(Grouping::Account(Box::new(AccountGrouping {
                    account_code: 5,
                    name: "Trading".into(),
                    ..Default::default()
                }))),
                ..Default::default()
            }],
            btc_prices_q: vec![1],
            ..Default::default()
        };
        let result = equity_history_from_proto(&msg).unwrap();
        assert_eq!(result.range, "30d");
        assert_eq!(result.quote_asset, "USD");
        assert_eq!(result.series[0].account_code, 5);
        assert_eq!(result.series[0].account_name, "Trading");
        assert_eq!(result.series[0].equity_q, vec![999]);
        assert!(result.series[0].portfolio_account_id.is_empty());
        assert!(!result.series[0].portfolio_remaining);
    }

    #[test]
    fn equity_history_maps_portfolio_account_grouping() {
        let msg = GetEquityHistorySeriesResponse {
            range: BalanceRange::Day7.into(),
            quote_asset: "USDT".into(),
            points: 2,
            series: vec![
                crate::proto::ledger::read::v1::EquitySeries {
                    equity_q: vec![100, 200],
                    grouping: Some(Grouping::PortfolioAccount(Box::new(
                        PortfolioAccountGrouping {
                            account_id: Some(42),
                            remaining: false,
                            ..Default::default()
                        },
                    ))),
                    ..Default::default()
                },
                crate::proto::ledger::read::v1::EquitySeries {
                    equity_q: vec![10, 20],
                    grouping: Some(Grouping::PortfolioAccount(Box::new(
                        PortfolioAccountGrouping {
                            account_id: None,
                            remaining: true,
                            ..Default::default()
                        },
                    ))),
                    ..Default::default()
                },
            ],
            btc_prices_q: vec![1, 2],
            ..Default::default()
        };
        let result = equity_history_from_proto(&msg).unwrap();
        assert_eq!(result.series.len(), 2);
        assert_eq!(
            result.series[0].portfolio_account_id,
            pid(IdKind::Account, 42)
        );
        assert!(!result.series[0].portfolio_remaining);
        assert_eq!(result.series[0].account_code, 0);
        assert!(result.series[1].portfolio_account_id.is_empty());
        assert!(result.series[1].portfolio_remaining);
        assert_eq!(result.series[0].equity_q[0], 100);
        assert_eq!(result.series[1].equity_q[1], 20);
    }

    #[test]
    fn history_point_counts_preserve_full_u32_range() {
        let balance = balance_history_from_proto(&GetBalanceHistoryResponse {
            points: u32::MAX,
            ..Default::default()
        })
        .unwrap();
        // An equity history needs a BTC price per point, so this one is
        // refused, naming the full count.
        let equity = equity_history_from_proto(&GetEquityHistorySeriesResponse {
            points: u32::MAX,
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(balance.points, u32::MAX);
        assert!(
            equity.to_string().contains("for 4294967295 points"),
            "{equity}"
        );
    }

    /// Both values lie beyond f64's exact integer range: 2^64+5 and 2^63+1.
    fn populated_transfer_row() -> TransferRow {
        TransferRow {
            asset_id: 2,
            amount_e18: U128 {
                lo: 1000,
                ..Default::default()
            }
            .into(),
            balance_after_e18: U128 {
                hi: 1,
                lo: 5,
                ..Default::default()
            }
            .into(),
            link_id: 9_223_372_036_854_775_809,
            ts_us: 999,
            transfer_id: "42".into(),
            ..Default::default()
        }
    }

    // Debug output keeps this check independent of the field types it checks.
    #[test]
    fn transfer_read_and_stream_keep_balance_after_and_link_id() {
        use buffa::Message;
        let row = populated_transfer_row();
        let batch = crate::proto::ledger::read::v1::TransferRowBatch {
            events: vec![row.clone()],
            ..Default::default()
        };
        let streamed = super::super::ledger_transfer_batch_from_bytes(&batch.encode_to_vec())
            .expect("stream decode")
            .remove(0)
            .expect("stream row");
        let listed = transfers_list_from_proto(&ListTransfersResponse {
            transfers: vec![row],
            ..Default::default()
        })
        .unwrap()
        .transfers
        .remove(0);
        for (path, transfer) in [("list", listed), ("stream", streamed)] {
            let debug = format!("{transfer:?}");
            assert!(
                debug.contains(r#"balance_after: Some("18446744073709551621")"#),
                "{path}: want the exact E18 balance in {debug}"
            );
            assert!(
                debug.contains(r#"link_id: Some("9223372036854775809")"#),
                "{path}: want the exact link ID in {debug}"
            );
        }
    }

    #[test]
    fn transfer_balance_after_zero_is_not_absent() {
        let mut zero = populated_transfer_row();
        zero.balance_after_e18 = U128::default().into();
        zero.link_id = 0;
        let debug = format!("{:?}", transfer_row_from_proto(&zero));
        assert!(
            debug.contains(r#"balance_after: Some("0")"#),
            "a zero post-transfer balance must read \"0\": {debug}"
        );
        // The contract sends link_id 0 when no correlation ID exists.
        assert!(
            debug.contains("link_id: None"),
            "link_id 0 means unavailable: {debug}"
        );

        let mut absent = populated_transfer_row();
        absent.balance_after_e18 = Default::default();
        let debug = format!("{:?}", transfer_row_from_proto(&absent));
        assert!(
            debug.contains("balance_after: None"),
            "an absent post-transfer balance must be None: {debug}"
        );
    }

    #[test]
    fn transfer_row_and_list_cursor() {
        let row = TransferRow {
            asset_id: 2,
            amount_e18: U128 {
                hi: 0,
                lo: 1000,
                ..Default::default()
            }
            .into(),
            transfer_code: buffa::EnumValue::from(5),
            account_code: buffa::EnumValue::from(1),
            ts_us: 999,
            is_debit: true,
            flow_id: "flow-abc".into(),
            ..Default::default()
        };
        let transfer = transfer_row_from_proto(&row);
        assert_eq!(transfer.amount, "1000");
        assert_eq!(transfer.transfer_type, 5);
        assert_eq!(transfer.tx_id, "flow-abc");
        assert!(transfer.is_debit);
        assert!(transfer.source.is_none());
        assert!(transfer.destination.is_none());

        let mut external = row.clone();
        external.source = ProtoTransferSide {
            kind: TransferSideKind::FundingAccount.into(),
            account_id: Some(11),
            address: "0x1111111111111111111111111111111111111111".into(),
            ..Default::default()
        }
        .into();
        external.destination = ProtoTransferSide {
            kind: TransferSideKind::ExternalAddress.into(),
            address: "0x2222222222222222222222222222222222222222".into(),
            chain_id: Some(8453),
            ..Default::default()
        }
        .into();
        let with_sides = transfer_row_from_proto(&external);
        let source = with_sides.source.expect("source");
        assert_eq!(source.kind, "funding_account");
        assert_eq!(source.account_id, pid(IdKind::Account, 11));
        assert_eq!(source.chain_id, None);
        let destination = with_sides.destination.expect("destination");
        assert_eq!(destination.kind, "external_address");
        assert_eq!(destination.chain_id, Some(8453));

        let list = transfers_list_from_proto(&ListTransfersResponse {
            transfers: vec![TransferRow {
                asset_id: 1,
                transfer_id: "7".into(),
                ..Default::default()
            }],
            next_page_token: "12345".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(list.transfers.len(), 1);
        assert_eq!(list.next_page_token, "12345");
    }

    fn system_adjustment_row(is_debit: bool) -> TransferRow {
        TransferRow {
            asset_id: 2,
            amount_e18: U128 {
                hi: 0,
                lo: 5_000_000_000_000_000_000,
                ..Default::default()
            }
            .into(),
            transfer_code: crate::proto::ledger::v1::TransferCode::SYSTEM_ADJUSTMENT.into(),
            account_code: buffa::EnumValue::from(1),
            is_debit,
            transfer_id: "1074".into(),
            source: ProtoTransferSide {
                kind: TransferSideKind::SystemAccount.into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    }

    /// Seeding an account from a system account is a system
    /// adjustment (1074) credit; `is_debit` alone gives its direction.
    #[test]
    fn system_adjustment_seeding_credit() {
        let transfer = transfer_row_from_proto(&system_adjustment_row(false));
        assert_eq!(transfer.transfer_type, 1074);
        assert!(!transfer.is_debit, "a seeding credit is no debit");
        assert_eq!(transfer.amount, "5000000000000000000");
        assert_eq!(
            transfer.source.as_ref().map(|side| side.kind.as_str()),
            Some("system_account")
        );
    }

    /// A balance correction that takes value back is a system
    /// adjustment (1074) debit, never counted as a credit.
    #[test]
    fn system_adjustment_debit_correction() {
        let transfer = transfer_row_from_proto(&system_adjustment_row(true));
        assert_eq!(transfer.transfer_type, 1074);
        assert!(transfer.is_debit, "a debit correction must stay a debit");
    }

    /// Every transfer code the contract added keeps its number on a decoded
    /// row.
    #[test]
    fn added_transfer_codes_keep_their_numbers() {
        use crate::proto::ledger::v1::TransferCode;
        use buffa::Enumeration;

        for (code, number) in [
            (TransferCode::FUNDING_OPENING_BALANCE, 1064),
            (TransferCode::TRADING_WITHDRAW_FEE_LEG, 1066),
            (TransferCode::QUICKSWAP_POLYESTER_FEE, 1067),
            (TransferCode::QUICKSWAP_BROKER_FEE, 1068),
            (TransferCode::QUICKSWAP_AFFILIATE_FEE, 1069),
            (TransferCode::FEE_SWEEP, 1072),
            (TransferCode::FEE_REFILL, 1073),
            (TransferCode::SYSTEM_ADJUSTMENT, 1074),
            (TransferCode::WITHDRAW_FAILED, 1075),
            (TransferCode::LENDING_BORROW, 1080),
            (TransferCode::LENDING_SUPPLY, 1083),
            (TransferCode::LENDING_WITHDRAW, 1085),
            (TransferCode::LENDING_REPAY, 1089),
            (TransferCode::LENDING_LIQUIDATION_PURCHASE, 1095),
            (TransferCode::LENDING_LIQUIDATION_PENALTY, 1096),
            (TransferCode::LENDING_BACKSTOP_RELEASE, 1099),
            (TransferCode::LENDING_TREASURY_RESERVE_CREDIT, 1100),
            (TransferCode::LENDING_REVENUE_SWEEP, 1102),
            (TransferCode::LENDING_EMERGENCY_FUND_CREDIT, 1105),
            (TransferCode::LENDING_CREDIT_LINE_DRAW, 1110),
            (TransferCode::LENDING_YIELD_RESERVE_CREDIT, 1111),
            (TransferCode::LENDING_CREDIT_LINE_RECOVERY, 1114),
            (TransferCode::LENDING_YIELD_RESERVE_RETURN, 1116),
            (TransferCode::LENDING_TAKEOVER_COLLATERAL, 1118),
        ] {
            let mut row = system_adjustment_row(true);
            row.transfer_code = code.into();
            let transfer_type = transfer_row_from_proto(&row).transfer_type;
            assert_eq!(transfer_type, number, "{code:?}");
            assert_eq!(TransferCode::from_i32(transfer_type), Some(code));
        }
    }
}
