//! A refusal of a request's validation (`buf.validate.Violations`) that a
//! service's error detail also codes reads with the service's code, and with
//! the request's violations when that detail names none.

use super::*;
use crate::proto::orders::v1::FieldViolation;
use buffa::EnumValue;

/// `buf.validate.Violations` as the Go protobuf runtime encodes it, an
/// encoder independent of this crate:
/// - `legs[1].asset_id`, `uint32.gt`, "value must be greater than 0";
/// - `labels["a\"b"].flags[true].by_int[-3].by_uint[18446744073709551615]`
///   (a `for_key` violation), `string.min_len`, "value length must be at
///   least 1 characters";
/// - no field, `message.oneof`, "exactly one field is required in oneof".
const GO_VIOLATIONS: &str = "0a63120975696e7433322e67741a1c76616c7565206d7573742062652067726561746572207468616e20302a1e0a0c080112046c656773180b30010a0e0805120861737365745f6964180d32180a0c080d120675696e743332180b0a08080412026774180d0a8b01120e737472696e672e6d696e5f6c656e1a2a76616c7565206c656e677468206d757374206265206174206c656173742031206368617261637465727320012a4b0a1312066c6162656c73180b2009280952036122620a091205666c61677338010a13120662795f696e7440fdffffffffffffffff010a14120762795f75696e7448ffffffffffffffffff010a37120d6d6573736167652e6f6e656f661a2665786163746c79206f6e65206669656c6420697320726571756972656420696e206f6e656f66";

fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn violations_detail(bytes: &[u8]) -> ErrorDetail {
    ErrorDetail {
        type_url: "type.googleapis.com/buf.validate.Violations".into(),
        value: Some(STANDARD_NO_PAD.encode(bytes)),
        debug: None,
    }
}

/// The Go fixture's violations, as this SDK reads them.
fn go_violations() -> Vec<OrderFieldViolation> {
    let violation = |path: &str, rule: &str, message: &str| OrderFieldViolation {
        field_path: path.into(),
        rule_id: rule.into(),
        message: message.into(),
    };
    vec![
        violation(
            "legs[1].asset_id",
            "uint32.gt",
            "value must be greater than 0",
        ),
        violation(
            r#"labels["a\"b"].flags[true].by_int[-3].by_uint[18446744073709551615]"#,
            "string.min_len",
            "value length must be at least 1 characters",
        ),
        violation(
            "",
            "message.oneof",
            "exactly one field is required in oneof",
        ),
    ]
}

fn withdraw_detail(code: i32) -> ErrorDetail {
    let detail = WithdrawErrorDetail {
        code: EnumValue::from(code),
        ..Default::default()
    };
    ErrorDetail::from_message("chain.withdraw.v1.ErrorDetail", &detail)
}

fn transfer_detail(code: i32) -> ErrorDetail {
    let detail = TransferErrorDetail {
        code: EnumValue::from(code),
        ..Default::default()
    };
    ErrorDetail::from_message("transfer.v1.ErrorDetail", &detail)
}

fn order_detail(code: OrderErrorCode, violations: &[(&str, &str)]) -> ErrorDetail {
    let detail = OrderErrorDetail {
        code: EnumValue::Known(code),
        violations: violations
            .iter()
            .map(|(path, rule)| FieldViolation {
                field_path: (*path).into(),
                rule_id: (*rule).into(),
                message: "the order detail's".into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    };
    ErrorDetail::from_message("orders.v1.ErrorDetail", &detail)
}

/// The answer to a request refused by its validation: `details` in the
/// order sent.
fn refused(code: ErrorCode, details: Vec<ErrorDetail>) -> Error {
    let mut err = ConnectError::new(code, "validation error");
    for detail in details {
        err = err.with_detail(detail);
    }
    map_connect_error(err)
}

fn read(err: &Error) -> (String, Vec<(String, String)>) {
    let Error::Api {
        code, violations, ..
    } = err
    else {
        panic!("not Error::Api: {err:?}");
    };
    (
        code.clone(),
        violations
            .iter()
            .map(|v| (v.field_path.clone(), v.rule_id.clone()))
            .collect(),
    )
}

const WITHDRAW_INVALID_REQUEST: i32 = WithdrawErrorCode::InvalidRequest as i32;
const TRANSFER_INVALID_REQUEST: i32 = TransferErrorCode::InvalidRequest as i32;

#[test]
fn request_violations_read_as_go_encodes_them() {
    let err = refused(
        ErrorCode::InvalidArgument,
        vec![
            violations_detail(&hex_bytes(GO_VIOLATIONS)),
            withdraw_detail(WITHDRAW_INVALID_REQUEST),
        ],
    );
    assert_eq!(err.auth_error_code(), Some("ERROR_CODE_INVALID_REQUEST"));
    assert_eq!(err.violations(), go_violations());
}

#[test]
fn a_coded_service_detail_names_the_code_and_keeps_the_request_violations() {
    let go = || violations_detail(&hex_bytes(GO_VIOLATIONS));
    let all: Vec<_> = go_violations()
        .into_iter()
        .map(|v| (v.field_path, v.rule_id))
        .collect();
    // The withdraw and transfer APIs send the request's violations, then
    // their own detail with no violations.
    let withdraw = refused(
        ErrorCode::InvalidArgument,
        vec![go(), withdraw_detail(WITHDRAW_INVALID_REQUEST)],
    );
    assert_eq!(
        read(&withdraw),
        ("ERROR_CODE_INVALID_REQUEST".to_owned(), all.clone())
    );
    let transfer = refused(
        ErrorCode::InvalidArgument,
        vec![go(), transfer_detail(TRANSFER_INVALID_REQUEST)],
    );
    assert_eq!(
        read(&transfer),
        ("ERROR_CODE_INVALID_REQUEST".to_owned(), all.clone())
    );
    // A detail sent first reads the same.
    let first = refused(
        ErrorCode::InvalidArgument,
        vec![transfer_detail(TRANSFER_INVALID_REQUEST), go()],
    );
    assert_eq!(read(&first), read(&transfer));
    for err in [&withdraw, &transfer] {
        assert!(!err.is_retryable() && !err.mutation_outcome_unknown());
    }
    // An orders detail with its own violations keeps them; one with none
    // takes the request's.
    let own = refused(
        ErrorCode::InvalidArgument,
        vec![
            go(),
            order_detail(
                OrderErrorCode::ERROR_CODE_VALIDATION_ERROR,
                &[("timeout_sec", "cancel_all_after.timeout_range")],
            ),
        ],
    );
    assert_eq!(
        read(&own),
        (
            "ERROR_CODE_VALIDATION_ERROR".to_owned(),
            vec![(
                "timeout_sec".to_owned(),
                "cancel_all_after.timeout_range".to_owned()
            )]
        )
    );
    let mapped = refused(
        ErrorCode::InvalidArgument,
        vec![
            go(),
            order_detail(OrderErrorCode::ERROR_CODE_INVALID_SIDE, &[]),
        ],
    );
    assert_eq!(
        read(&mapped),
        ("ERROR_CODE_INVALID_SIDE".to_owned(), all.clone())
    );
}

#[test]
fn request_violations_alone_or_a_service_detail_alone_read_as_before() {
    let go = || violations_detail(&hex_bytes(GO_VIOLATIONS));
    // Violations alone: the ConnectRPC code, as before.
    let alone = refused(ErrorCode::InvalidArgument, vec![go()]);
    assert_eq!(read(&alone), ("InvalidArgument".to_owned(), Vec::new()));
    // A service detail alone: its code, with no violations.
    let detail = refused(
        ErrorCode::InvalidArgument,
        vec![withdraw_detail(WITHDRAW_INVALID_REQUEST)],
    );
    assert_eq!(
        read(&detail),
        ("ERROR_CODE_INVALID_REQUEST".to_owned(), Vec::new())
    );
    // A service detail whose code is 0 says nothing: as violations alone.
    for zero in [withdraw_detail(0), transfer_detail(0)] {
        let err = refused(ErrorCode::InvalidArgument, vec![go(), zero]);
        assert_eq!(read(&err), ("InvalidArgument".to_owned(), Vec::new()));
    }
    // An unknown outcome keeps its error, with no violations.
    let unknown = refused(
        ErrorCode::InvalidArgument,
        vec![
            go(),
            order_detail(OrderErrorCode::ERROR_CODE_ORDER_CANCEL_OUTCOME_UNKNOWN, &[]),
        ],
    );
    assert!(unknown.mutation_outcome_unknown());
    assert!(unknown.violations().is_empty());
    // Another status keeps its error and code, with no violations.
    let unavailable = refused(
        ErrorCode::Unavailable,
        vec![go(), withdraw_detail(WITHDRAW_INVALID_REQUEST)],
    );
    assert!(matches!(unavailable, Error::Server { .. }));
    let denied = refused(
        ErrorCode::FailedPrecondition,
        vec![go(), withdraw_detail(WITHDRAW_INVALID_REQUEST)],
    );
    assert_eq!(
        read(&denied),
        ("ERROR_CODE_INVALID_REQUEST".to_owned(), Vec::new())
    );
}

#[test]
fn malformed_request_violations_are_passed_over() {
    for bytes in [
        // A truncated varint, a length past the end, an unknown wire type.
        vec![0x0a, 0x80],
        vec![0x0a, 0x05, 0x12, 0x01],
        vec![0x0f],
    ] {
        let err = refused(
            ErrorCode::InvalidArgument,
            vec![
                violations_detail(&bytes),
                withdraw_detail(WITHDRAW_INVALID_REQUEST),
            ],
        );
        assert_eq!(
            read(&err),
            ("ERROR_CODE_INVALID_REQUEST".to_owned(), Vec::new()),
            "{bytes:?}"
        );
    }
}
