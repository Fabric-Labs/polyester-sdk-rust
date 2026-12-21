//! Version 54's ExecutionEvent fees, decoded from frames the server's own
//! encoder wrote (`server_v54.frames`). The settlement status alone says
//! whether the fees are present: an unsettled execution carries nulls, and a
//! settled one carries values, zero included.

use super::codec::frames;
use crate::errors::Error;
use crate::tradews::codec::{self, HEADER, Msg};
use crate::tradews::{Execution, FeeAsset, Liquidity, Side, TradeError};

const ORDER: u64 = 5_007_101_145_577_914_527;
const TAKER_ORDER: u64 = 2_389_008_613_423_108_357;
const EXECUTION: usize = 24;

fn server() -> Vec<Vec<u8>> {
    frames(include_str!("server_v54.frames"), "server")
}

fn execution(frame: &[u8]) -> Execution {
    match codec::decode(frame) {
        Ok(Msg::Execution(e)) => e,
        other => panic!("not an execution: {other:?}"),
    }
}

/// The recorded frames' executions, in order: unsettled, settled with a
/// rebate and a synthetic integrator fee, settled with a charge and no
/// integrator fee.
fn executions() -> Vec<Vec<u8>> {
    server()
        .into_iter()
        .filter(|f| usize::from(u16::from_le_bytes([f[2], f[3]])) == EXECUTION)
        .collect()
}

fn e18(execution: &Execution) -> (Option<i128>, Option<i128>, Option<bool>) {
    for amount in [&execution.fee, &execution.integrator_fee]
        .into_iter()
        .flatten()
    {
        assert_eq!(amount.scale(), Some(18));
    }
    (
        execution.fee.as_ref().map(|a| a.as_scaled()),
        execution.integrator_fee.as_ref().map(|a| a.as_scaled()),
        execution.fee_is_rebate,
    )
}

fn frame_error(frame: &[u8]) -> bool {
    matches!(
        codec::decode(frame),
        Err(Error::TradeSession(TradeError::Frame { .. }))
    )
}

#[test]
fn every_recorded_frame_decodes_at_version_54() {
    let frames = server();
    assert_eq!(frames.len(), 19);
    for (i, frame) in frames.iter().enumerate() {
        assert_eq!(u16::from_le_bytes([frame[6], frame[7]]), 54, "frame {i}");
        let got = codec::decode(frame);
        assert!(
            matches!(got, Ok(ref msg) if !matches!(msg, Msg::Unknown { .. })),
            "frame {i}: {got:?}"
        );
    }
    let executions = executions();
    assert_eq!(executions.len(), 3);
    for frame in &executions {
        assert_eq!(
            u16::from_le_bytes([frame[0], frame[1]]),
            105,
            "block length"
        );
    }
}

#[test]
fn an_unsettled_execution_has_no_fees() {
    let frame = &executions()[0];
    // Every byte of the fee tail is 0xff, its null.
    assert_eq!(&frame[HEADER + 72..HEADER + 105], &[0xff; 33]);
    let e = execution(frame);
    assert_eq!((e.order_id, e.settled), (ORDER, false));
    assert_eq!(e18(&e), (None, None, None));
}

#[test]
fn a_synthetic_settled_maker_execution_carries_its_rebate_and_integrator_fee() {
    let e = execution(&executions()[1]);
    assert_eq!(
        (e.symbol_id, e.match_id, e.order_id, e.side, e.liquidity),
        (1, 77, ORDER, Some(Side::Sell), Liquidity::Maker)
    );
    assert_eq!((e.settled, e.fee_asset), (true, FeeAsset::Quote));
    // A rebate of 0.09512345 and an integrator fee of 0.001, in the quote.
    // The frame is synthetic: on this 380.4938 fill the integrator's minimum
    // rate alone charges 0.003804938, so no real fill carries 0.001. It still
    // shows how both amounts and the flag decode.
    assert_eq!(
        e18(&e),
        (
            Some(95_123_450_000_000_000),
            Some(1_000_000_000_000_000),
            Some(true)
        )
    );
    assert_eq!(e.remaining_qty, None);
}

#[test]
fn a_settled_taker_execution_carries_its_charge_and_a_zero_integrator_fee() {
    let e = execution(&executions()[2]);
    assert_eq!(
        (e.order_id, e.side, e.liquidity, e.settled, e.fee_asset),
        (
            TAKER_ORDER,
            Some(Side::Buy),
            Liquidity::Taker,
            true,
            FeeAsset::Base
        )
    );
    // A charge of 0.000004 in the base, and no integrator fee: a settled zero
    // is a known amount, never None.
    assert_eq!(e18(&e), (Some(4_000_000_000_000), Some(0), Some(false)));
}

#[test]
fn the_settlement_status_alone_says_whether_the_fees_are_present() {
    // Values in an unsettled execution's tail are not read.
    let mut pending = executions()[0].clone();
    pending[HEADER + 72..HEADER + 105].fill(0);
    pending[HEADER + codec::EXECUTION_FEE_IS_REBATE] = 1;
    assert_eq!(e18(&execution(&pending)), (None, None, None));

    // The high word counts 2^64 units, the low word ones.
    let mut settled = executions()[2].clone();
    let fee = HEADER + codec::EXECUTION_FEE_AMOUNT;
    settled[fee..fee + 8].copy_from_slice(&1u64.to_le_bytes());
    settled[fee + 8..fee + 16].copy_from_slice(&5u64.to_le_bytes());
    let integrator = HEADER + codec::EXECUTION_INTEGRATOR_FEE_AMOUNT;
    settled[integrator..integrator + 8].copy_from_slice(&0u64.to_le_bytes());
    settled[integrator + 8..integrator + 16].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(
        e18(&execution(&settled)),
        (
            Some((1i128 << 64) + 5),
            Some(i128::from(u64::MAX)),
            Some(false)
        )
    );
}

#[test]
fn a_settled_execution_with_a_null_or_unknown_rebate_flag_is_refused() {
    for flag in [2, 255] {
        let mut frame = executions()[1].clone();
        frame[HEADER + codec::EXECUTION_FEE_IS_REBATE] = flag;
        assert!(frame_error(&frame), "feeIsRebate {flag}");
    }
}

#[test]
fn a_settled_fee_of_2_pow_127_or_more_is_refused() {
    // Every bit pattern is a value once settled, but an amount holds at most
    // 2^127 - 1 units: the null's all-ones pattern on a settled execution is
    // refused, never read as a fee.
    for at in [
        codec::EXECUTION_FEE_AMOUNT,
        codec::EXECUTION_INTEGRATOR_FEE_AMOUNT,
    ] {
        let mut frame = executions()[1].clone();
        frame[HEADER + at..HEADER + at + 16].fill(0xff);
        assert!(frame_error(&frame), "offset {at}");
        frame[HEADER + at..HEADER + at + 8].copy_from_slice(&(1u64 << 63).to_le_bytes());
        frame[HEADER + at + 8..HEADER + at + 16].fill(0);
        assert!(frame_error(&frame), "offset {at}: 2^127");
        frame[HEADER + at..HEADER + at + 8].copy_from_slice(&(u64::MAX >> 1).to_le_bytes());
        frame[HEADER + at + 8..HEADER + at + 16].fill(0xff);
        assert!(!frame_error(&frame), "offset {at}: 2^127 - 1");
    }
}
