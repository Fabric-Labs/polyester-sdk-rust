use super::*;
use buffa::Enumeration as _;

/// The contract's public ID vectors: `kind` is the prefix an ID is read as
/// (or, with `"mode": "any"`, the kind it is), `value` the number it names
/// and `error` the class of its refusal. `"mode": "wire_decimal"` is the
/// decimal text of a 128-bit ConnectRPC field.
const CONTRACT_VECTORS: &str = r#"[
    {"mode": "wire_decimal", "kind": "xfr", "value": "0", "text": "xfr_1"},
    {"mode": "wire_decimal", "kind": "xfr", "value": "01", "error": "malformed"},
    {"mode": "wire_decimal", "kind": "xfr", "value": "77001", "text": "xfr_Ptc"},
    {"mode": "wire_decimal", "kind": "xfr", "value": "340282366920938463463374607431768211455", "text": "xfr_YcVfxkQb6JRzqk5kF2tNLv"},
    {"mode": "wire_decimal", "kind": "xfr", "value": "340282366920938463463374607431768211456", "error": "out_of_range"},
    {"mode": "wire_decimal", "kind": "xfr", "value": "tb-transfer", "error": "malformed"},
    {"kind": "ord", "text": "ord_1", "value": "0"},
    {"kind": "ord", "text": "ord_2", "value": "1"},
    {"kind": "ord", "text": "ord_21", "value": "58"},
    {"kind": "ord", "text": "ord_234", "value": "3483"},
    {"kind": "ord", "text": "ord_z", "value": "57"},
    {"kind": "ord", "text": "ord_C3CPq7c8PY", "value": "81985529216486895"},
    {"kind": "ord", "text": "ord_jpXCZedGfVQ", "value": "18446744073709551615"},
    {"kind": "setup", "text": "setup_2", "value": "1"},
    {"kind": "flow", "text": "flow_2", "value": "1"},
    {"kind": "xfr", "text": "xfr_1", "value": "0"},
    {"kind": "xfr", "text": "xfr_jpXCZedGfVR", "value": "18446744073709551616"},
    {"kind": "xfr", "text": "xfr_YcVfxkQb6JRzqk5kF2tNLv", "value": "340282366920938463463374607431768211455"},
    {"kind": "cnv", "text": "cnv_YcVfxkQb6JRzqk5kF2tNLv", "value": "340282366920938463463374607431768211455"},
    {"kind": "ord", "text": "", "error": "malformed"},
    {"kind": "ord", "text": "ord_2222222222222222222222222", "error": "malformed"},
    {"kind": "ord", "text": "trg_ééééééééééééé", "error": "malformed"},
    {"kind": "ord", "text": "trg_😀😀😀😀😀😀😀", "error": "malformed"},
    {"kind": "ord", "text": "2", "error": "missing_kind"},
    {"kind": "ord", "text": "XpsZERAyJ1Z", "error": "missing_kind"},
    {"kind": "ord", "text": "123", "error": "missing_kind"},
    {"kind": "ord", "text": "ord-2", "error": "missing_kind"},
    {"kind": "ord", "text": "ORD_2", "error": "malformed"},
    {"kind": "ord", "text": "Ord_2", "error": "malformed"},
    {"kind": "ord", "text": "_2", "error": "malformed"},
    {"kind": "ord", "text": " ord_2", "error": "malformed"},
    {"kind": "ord", "text": "o_2", "error": "malformed"},
    {"kind": "ord", "text": "orders_2", "error": "malformed"},
    {"kind": "ord", "text": "ORD_zzzzzzzzzzzz", "error": "malformed"},
    {"kind": "ord", "text": "xyz_2", "error": "unknown_kind"},
    {"kind": "ord", "text": "xyz_1O", "error": "unknown_kind"},
    {"kind": "ord", "text": "abcde_2", "error": "unknown_kind"},
    {"kind": "ord", "text": "trd_2", "error": "unknown_kind"},
    {"kind": "ord", "text": "qsk_2", "error": "unknown_kind"},
    {"kind": "ord", "text": "oi_2", "error": "unknown_kind"},
    {"kind": "ord", "text": "trg_2", "error": "wrong_kind"},
    {"kind": "ord", "text": "trg_2_3", "error": "wrong_kind"},
    {"mode": "any", "text": "trg_2", "kind": "trg", "value": "1"},
    {"mode": "any", "text": "trg_2_3", "error": "malformed"},
    {"kind": "ord", "text": "flow_2", "error": "wrong_kind"},
    {"kind": "ord", "text": "trg_zzzzzzzzzzzz", "error": "wrong_kind"},
    {"kind": "ord", "text": "trg_😀😀😀😀😀😀", "error": "wrong_kind"},
    {"kind": "ord", "text": "ord_", "error": "malformed"},
    {"kind": "ord", "text": "ord_11", "error": "malformed"},
    {"kind": "ord", "text": "ord_12", "error": "malformed"},
    {"kind": "ord", "text": "ord_0", "error": "malformed"},
    {"kind": "ord", "text": "ord_O", "error": "malformed"},
    {"kind": "ord", "text": "ord_I", "error": "malformed"},
    {"kind": "ord", "text": "ord_l", "error": "malformed"},
    {"kind": "ord", "text": "ord_2 ", "error": "malformed"},
    {"kind": "ord", "text": "ord_2_3", "error": "malformed"},
    {"kind": "ord", "text": "ord_O2222222222222", "error": "malformed"},
    {"kind": "ord", "text": "ord_222222222222", "error": "out_of_range"},
    {"kind": "ord", "text": "ord_jpXCZedGfVR", "error": "out_of_range"},
    {"kind": "ord", "text": "ord_zzzzzzzzzzz", "error": "out_of_range"},
    {"kind": "xfr", "text": "xfr_YcVfxkQb6JRzqk5kF2tNLw", "error": "out_of_range"},
    {"kind": "xfr", "text": "xfr_22222222222222222222222", "error": "out_of_range"}
]"#;

fn kind_of(prefix: &str) -> IdKind {
    registry::KINDS
        .iter()
        .find(|(_, p, _)| *p == prefix)
        .map(|(kind, _, _)| *kind)
        .unwrap_or_else(|| panic!("no kind {prefix}"))
}

fn class(refusal: &Refusal) -> &'static str {
    match refusal {
        Refusal::Empty | Refusal::Malformed => "malformed",
        Refusal::MissingKind => "missing_kind",
        Refusal::UnknownKind(_) => "unknown_kind",
        Refusal::WrongKind(_) => "wrong_kind",
        Refusal::OutOfRange => "out_of_range",
    }
}

#[test]
fn the_codec_follows_the_contract_vectors() {
    let vectors: Vec<serde_json::Value> = serde_json::from_str(CONTRACT_VECTORS).unwrap();
    assert_eq!(vectors.len(), 62);
    for vector in vectors {
        let field = |name: &str| vector.get(name).and_then(|v| v.as_str());
        // An "any" vector that is refused names no kind.
        let kind = field("kind").map_or(IdKind::Unspecified, kind_of);
        let value = field("value").map(|v| v.parse::<u128>());
        match field("mode") {
            Some("wire_decimal") => {
                let decimal = field("value").unwrap();
                let parsed = decimal
                    .parse::<u128>()
                    .ok()
                    .filter(|_| decimal == "0" || !decimal.starts_with('0'));
                match (field("text"), field("error")) {
                    (Some(text), None) => {
                        assert_eq!(format_wide_public_id(kind, parsed.unwrap()).unwrap(), text);
                        // An unset 0 is written as nothing.
                        let want = if decimal == "0" { "" } else { text };
                        assert_eq!(decimal_text(kind, decimal), want, "{vector}");
                    }
                    (None, Some(_)) => {
                        assert!(
                            parsed.is_none_or(|v| format_wide_public_id(kind, v).is_err()),
                            "{vector}"
                        );
                        assert_eq!(decimal_text(kind, decimal), decimal, "{vector}");
                    }
                    _ => panic!("{vector}"),
                }
            }
            Some("any") => {
                let text = field("text").unwrap();
                match value {
                    Some(value) => assert_eq!(
                        parse_any_public_id(text).unwrap(),
                        (kind, value.unwrap()),
                        "{vector}"
                    ),
                    None => assert!(parse_any_public_id(text).is_err(), "{vector}"),
                }
            }
            None => {
                let text = field("text").unwrap();
                let decoded = decode(kind, text, max_value(registry::entry(kind).unwrap().1));
                match (value, field("error")) {
                    (Some(value), None) => {
                        let value = value.unwrap();
                        assert_eq!(decoded, Ok(value), "{vector}");
                        if registry::entry(kind).unwrap().1 == Form::Text {
                            // The API writes these as text: the helpers have
                            // no number for them.
                            assert!(format_wide_public_id(kind, value).is_err());
                            assert!(parse_wide_public_id(kind, text).is_err());
                            continue;
                        }
                        assert_eq!(format_wide_public_id(kind, value).unwrap(), text);
                        assert_eq!(parse_wide_public_id(kind, text).unwrap(), value);
                    }
                    (None, Some(error)) => {
                        let refusal = decoded.expect_err(&vector.to_string());
                        assert_eq!(class(&refusal), error, "{vector}");
                        assert!(parse_wide_public_id(kind, text).is_err(), "{vector}");
                    }
                    _ => panic!("{vector}"),
                }
            }
            Some(other) => panic!("unknown mode {other}"),
        }
    }
}

/// The registry is written from the descriptor `manifest.json` pins: a
/// contract update rewrites it with `scripts/gen_public_ids.py`.
#[test]
fn the_registry_is_written_from_the_pinned_descriptor() {
    let manifest: serde_json::Value =
        serde_json::from_str(include_str!("../../manifest.json")).unwrap();
    assert_eq!(
        manifest["publicDescriptorSha256"].as_str(),
        Some(registry::DESCRIPTOR_SHA256),
        "src/public_id/registry.rs is stale: rerun scripts/gen_public_ids.py --descriptor"
    );
}

/// Every kind of the generated `IdKind` has its prefix, and the generated
/// field constants name the contract's kinds.
#[test]
fn every_kind_has_a_prefix() {
    for kind in IdKind::values() {
        let entry = registry::entry(*kind);
        assert_eq!(entry.is_none(), *kind == IdKind::Unspecified, "{kind:?}");
    }
    assert_eq!(registry::KINDS.len() + 1, IdKind::values().len());
    assert_eq!(fields::orders_v1::order::ORDER_ID, IdKind::Order);
    assert_eq!(
        fields::orders_v1::order::BATCH_REQUEST_ID,
        IdKind::BatchRequest
    );
    assert_eq!(fields::triggers_v1::trigger::SUBACCOUNT_ID, IdKind::Account);
    assert_eq!(
        fields::transfer_v1::resolved_destination::ROOT_ACCOUNT_PUBLIC_ID,
        IdKind::Account
    );
    // A field is named with its message: the same field name takes each
    // message's own kind.
    assert_eq!(fields::auth_v1::subaccount::ID, IdKind::Account);
    assert_eq!(fields::auth_v1::subaccount_policy_view::ID, IdKind::Policy);
    assert_eq!(fields::auth_v1::subaccount_invite::ID, IdKind::Invite);
    assert_eq!(id_prefix(IdKind::Flow), Some("flow"));
    assert_eq!(id_prefix(IdKind::LendingRequest), Some("lrq"));
}

#[test]
fn ids_are_written_with_their_prefix_and_zero_as_nothing() {
    assert_eq!(
        text(IdKind::Order, 13_279_700_488_083_146_260),
        "ord_XpsZERAyJ1Z"
    );
    assert_eq!(text(IdKind::Order, 0), "");
    assert_eq!(
        optional_text(IdKind::Trigger, Some(1)),
        Some("trg_2".to_owned())
    );
    assert_eq!(optional_text(IdKind::Trigger, Some(0)), None);
    assert_eq!(optional_text(IdKind::Trigger, None), None);
    assert_eq!(decimal_text(IdKind::Transfer, "77001"), "xfr_Ptc");
    assert_eq!(decimal_text(IdKind::Transfer, ""), "");
    assert_eq!(decimal_text(IdKind::Transfer, "xfr_Ptc"), "xfr_Ptc");
    assert_eq!(bare_text(IdKind::Account, "RAi47sggXAD"), "acc_RAi47sggXAD");
    assert_eq!(bare_text(IdKind::Account, ""), "");
    for odd in ["1", "acc_RAi47sggXAD", "0x12", " RAi47sggXAD"] {
        assert_eq!(bare_text(IdKind::Account, odd), odd);
    }
}

#[test]
fn inputs_take_the_canonical_non_zero_id_of_their_kind() {
    assert_eq!(
        parse_input(IdKind::Order, "ord_XpsZERAyJ1Z", "order_id").unwrap(),
        13_279_700_488_083_146_260
    );
    for (text, says) in [
        ("", "not empty"),
        ("XpsZERAyJ1Z", "as REST writes it"),
        ("trg_XpsZERAyJ1Z", "not trg_"),
        ("abc_XpsZERAyJ1Z", "unknown prefix abc_"),
        ("ord_1", "non-zero"),
        ("ord_11", "canonical form"),
        ("ord_jpXCZedGfVR", "out of range"),
    ] {
        match parse_input(IdKind::Order, text, "order_id") {
            Err(Error::Validation(message)) => {
                assert!(message.starts_with("order_id "), "{text:?}: {message}");
                assert!(message.contains("ord_"), "{text:?}: {message}");
                assert!(message.contains(says), "{text:?}: {message}");
            }
            other => panic!("{text:?}: {other:?}"),
        }
    }
    assert_eq!(
        parse_wide_input(
            IdKind::Transfer,
            "xfr_YcVfxkQb6JRzqk5kF2tNLv",
            "transfer_id"
        )
        .unwrap(),
        u128::MAX.to_string()
    );
    assert!(parse_wide_input(IdKind::Transfer, "xfr_1", "transfer_id").is_err());
}
