//! The request fingerprint of an internal transfer batch create.

use crate::proto::transfer::v1::InternalTransferBatchLeg;
use crate::proto::transfer::v1::internal_transfer_batch_leg::Destination;
use sha2::{Digest, Sha256};

/// The bytes every internal transfer batch request fingerprint starts with.
const DOMAIN: &[u8] = b"internal-transfer-atomic-batch:v1";

/// True for a `0x`-prefixed 40-hex address, which is hashed lowercased.
fn is_hex_address(address: &str) -> bool {
    address.len() == 42
        && address.starts_with("0x")
        && address[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// The 32-byte SHA-256 fingerprint of a batch create request's ordered legs,
/// as the server stores it with the batch.
///
/// It hashes the bytes of `internal-transfer-atomic-batch:v1`, then per leg,
/// in request order and every integer as an unsigned 64-bit big-endian
/// value:
/// - the source sub-account ID, 0 when omitted;
/// - the destination: 1 and the root account ID, 2 and the sub-account ID,
///   or 3, the byte length and the UTF-8 bytes of the smart-account address,
///   trimmed of surrounding Unicode whitespace and lowercased when it is a
///   `0x`-prefixed 40-hex address; an unset destination is 0 alone;
/// - the asset ID;
/// - the amount's high and low 18-decimal words, 0 when unset.
///
/// Neither the idempotency key nor any serialized form is part of it.
/// [`crate::services::InternalTransfersService::abandon_batch_matching`]
/// sends it for the legs [`crate::services::InternalTransfersService::batch_create`]
/// would send.
pub fn internal_transfer_batch_request_hash(legs: &[InternalTransferBatchLeg]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN);
    let word = |hasher: &mut Sha256, value: u64| hasher.update(value.to_be_bytes());
    for leg in legs {
        word(&mut hasher, leg.subaccount_id);
        match &leg.destination {
            Some(Destination::DestinationAccountId(id)) => {
                word(&mut hasher, 1);
                word(&mut hasher, *id);
            }
            Some(Destination::DestinationSubaccountId(id)) => {
                word(&mut hasher, 2);
                word(&mut hasher, *id);
            }
            Some(Destination::DestinationSmartAccountAddress(address)) => {
                let trimmed = address.trim();
                let address = if is_hex_address(trimmed) {
                    trimmed.to_ascii_lowercase()
                } else {
                    trimmed.to_owned()
                };
                word(&mut hasher, 3);
                word(&mut hasher, address.len() as u64);
                hasher.update(address.as_bytes());
            }
            None => word(&mut hasher, 0),
        }
        word(&mut hasher, u64::from(leg.asset_id));
        let (hi, lo) = leg
            .amount_e18
            .as_option()
            .map_or((0, 0), |amount| (amount.hi, amount.lo));
        word(&mut hasher, hi);
        word(&mut hasher, lo);
    }
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::internal_transfer_batch_request_hash as hash;
    use crate::proto::polyester::r#type::v1::U128;
    use crate::proto::transfer::v1::InternalTransferBatchLeg;
    use crate::proto::transfer::v1::internal_transfer_batch_leg::Destination;

    fn hex(bytes: [u8; 32]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn u128(hi: u64, lo: u64) -> buffa::MessageField<U128> {
        buffa::MessageField::some(U128 {
            hi,
            lo,
            ..Default::default()
        })
    }

    /// Leg A: source 0, root destination 11, asset 7, amount words 0 and 5.
    fn leg_a() -> InternalTransferBatchLeg {
        InternalTransferBatchLeg {
            destination: Some(Destination::DestinationAccountId(11)),
            asset_id: 7,
            amount_e18: u128(0, 5),
            ..Default::default()
        }
    }

    /// Leg B: source 13, subaccount destination 17, asset 9, amount words 1
    /// and 2.
    fn leg_b() -> InternalTransferBatchLeg {
        InternalTransferBatchLeg {
            subaccount_id: 13,
            destination: Some(Destination::DestinationSubaccountId(17)),
            asset_id: 9,
            amount_e18: u128(1, 2),
            ..Default::default()
        }
    }

    #[test]
    fn matches_the_contract_vectors() {
        assert_eq!(
            hex(hash(&[leg_a()])),
            "a267cb0ff036ec695e8d1bb606c98969431486c3608de7fe56732a9017dce79b"
        );
        assert_eq!(
            hex(hash(&[leg_a(), leg_b()])),
            "dba4f96724d14e5f6e35aaf5e5d8b1e075b0f8321d0f61243326695cc513d9b7"
        );
        assert_eq!(
            hex(hash(&[leg_b(), leg_a()])),
            "0de1c392103a3806249cdd1c1d412d62c6cfdd990c656015603d02651285f195"
        );
    }

    fn to_address(address: &str) -> [u8; 32] {
        hash(&[InternalTransferBatchLeg {
            destination: Some(Destination::DestinationSmartAccountAddress(address.into())),
            asset_id: 7,
            amount_e18: u128(0, 5),
            ..Default::default()
        }])
    }

    /// A smart-account address is hashed trimmed, and lowercased only when it
    /// is a 0x-prefixed 40-hex address; an unset destination is its
    /// discriminator 0 alone, and an unset amount zero words.
    #[test]
    fn normalizes_the_destination() {
        assert_eq!(
            to_address("\u{a0} 0xABCDEF0123456789abcdef0123456789ABCDEF01\t"),
            to_address("0xabcdef0123456789abcdef0123456789abcdef01")
        );
        assert_ne!(
            to_address("0XABCDEF0123456789abcdef0123456789ABCDEF01"),
            to_address("0xabcdef0123456789abcdef0123456789abcdef01")
        );
        assert_ne!(to_address("Name.eth"), to_address("name.eth"));
        // U+001C to U+001F are not Unicode whitespace: kept, never trimmed.
        for kept in ['\u{1c}', '\u{1d}', '\u{1e}', '\u{1f}'] {
            assert_ne!(
                to_address(&format!("{kept}0xabcdef0123456789abcdef0123456789abcdef01")),
                to_address("0xabcdef0123456789abcdef0123456789abcdef01"),
                "{kept:?} was trimmed"
            );
        }
        assert_eq!(
            to_address("\u{2028}\u{3000}\u{85} 0xabcdef0123456789abcdef0123456789abcdef01\u{202f}"),
            to_address("0xabcdef0123456789abcdef0123456789abcdef01")
        );
        let unset = hash(&[InternalTransferBatchLeg {
            asset_id: 7,
            ..Default::default()
        }]);
        let zero_amount = hash(&[InternalTransferBatchLeg {
            asset_id: 7,
            amount_e18: u128(0, 0),
            ..Default::default()
        }]);
        assert_eq!(unset, zero_amount);
        let root_zero = hash(&[InternalTransferBatchLeg {
            asset_id: 7,
            destination: Some(Destination::DestinationAccountId(0)),
            ..Default::default()
        }]);
        assert_ne!(unset, root_zero);
    }
}
