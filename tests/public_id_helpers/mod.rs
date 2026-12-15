//! `polyester::public_id` formats and parses a public ID of a given kind as
//! REST writes it, `<prefix>_<base58>`, the prefix being the contract's
//! `(polyester.api.id_prefix)` of the kind.

use polyester::Error;
use polyester::public_id::{
    IdKind, format_public_id, format_wide_public_id, id_prefix, parse_any_public_id,
    parse_public_id, parse_wide_public_id,
};

#[test]
fn a_kind_formats_and_parses_with_its_prefix() {
    for (kind, text, value) in [
        (
            IdKind::Order,
            "ord_XpsZERAyJ1Z",
            13_279_700_488_083_146_260u64,
        ),
        (
            IdKind::Trigger,
            "trg_LcyS6x5DzfH",
            8_452_474_945_647_567_088,
        ),
        (
            IdKind::StatementExport,
            "exp_BhF699ubTFx",
            4_606_952_652_040_319_771,
        ),
        (
            IdKind::Account,
            "acc_RAi47sggXAD",
            10_411_407_366_224_533_270,
        ),
        (IdKind::Order, "ord_jpXCZedGfVQ", u64::MAX),
        (IdKind::Setup, "setup_2", 1),
        (IdKind::Order, "ord_1", 0),
    ] {
        assert_eq!(format_public_id(kind, value).unwrap(), text);
        assert_eq!(parse_public_id(kind, text).unwrap(), value, "{text}");
        assert_eq!(
            parse_any_public_id(text).unwrap(),
            (kind, u128::from(value)),
            "{text}"
        );
    }
    assert_eq!(id_prefix(IdKind::Order), Some("ord"));
    assert_eq!(id_prefix(IdKind::Account), Some("acc"));
    assert_eq!(id_prefix(IdKind::Unspecified), None);
}

/// Transfer and dust conversion IDs are unsigned 128-bit values.
#[test]
fn wide_kinds_take_128_bit_values() {
    for (kind, text, value) in [
        (IdKind::Transfer, "xfr_Ptc", 77_001u128),
        (IdKind::Transfer, "xfr_jpXCZedGfVR", 1 << 64),
        (IdKind::Transfer, "xfr_YcVfxkQb6JRzqk5kF2tNLv", u128::MAX),
        (
            IdKind::DustConversion,
            "cnv_YcVfxkQb6JRzqk5kF2tNLv",
            u128::MAX,
        ),
    ] {
        assert_eq!(format_wide_public_id(kind, value).unwrap(), text);
        assert_eq!(parse_wide_public_id(kind, text).unwrap(), value);
    }
    assert!(format_wide_public_id(IdKind::Order, 1 << 64).is_err());
    assert!(parse_wide_public_id(IdKind::Transfer, "xfr_YcVfxkQb6JRzqk5kF2tNLw").is_err());
}

#[test]
fn bare_wrong_kind_and_malformed_ids_are_refused_naming_the_prefix() {
    for text in [
        "XpsZERAyJ1Z",
        "trg_XpsZERAyJ1Z",
        "flow_2",
        "xyz_2",
        "ord_",
        "ord_11",
        "ord_0",
        "ord_2 ",
        " ord_2",
        "ORD_2",
        "ord_2_3",
        "ord_jpXCZedGfVR",
    ] {
        match parse_public_id(IdKind::Order, text) {
            Err(Error::Validation(message)) => {
                assert!(message.contains("ord_"), "{text:?}: {message}")
            }
            other => panic!("{text:?}: want Error::Validation, got {other:?}"),
        }
    }
}

/// Kinds the API already writes as finished text have no number to format.
#[test]
fn finished_text_kinds_are_not_formatted() {
    for kind in [IdKind::Flow, IdKind::ApiKey, IdKind::Unspecified] {
        assert!(format_public_id(kind, 1).is_err(), "{kind:?}");
        assert!(parse_public_id(kind, "flow_2").is_err(), "{kind:?}");
    }
}
