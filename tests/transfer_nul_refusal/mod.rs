//! A transfer, dust conversion or withdraw string that holds NUL (U+0000) is
//! refused before sending, as the API refuses it: after the field's own rules
//! and before its handler, with `ERROR_CODE_INVALID_REQUEST`, the message
//! `<field path>: must not contain NUL (U+0000)` and no field violation. It
//! covers the strings the SDK already checks locally. Nothing is sent.

use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{
    BatchCreateInternalTransfersParams, CreateApiKeyTradingWithdrawParams,
    CreateInternalTransferParams, InternalTransferBatchLeg, SubAccountScope,
};
use polyester::public_id::IdKind;
use polyester::{AssetAmount, Client, Config, Error, QuantityDomain};
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const NUL_KEY: &str = "batch\0key";

async fn client() -> (Client, Arc<Mutex<Vec<String>>>, MockHttpServer) {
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
    (client, seen, http)
}

fn amount() -> AssetAmount {
    AssetAmount::from_scaled(1, Some(18), QuantityDomain::LedgerE18, Some(7)).unwrap()
}

fn transfer(key: &str) -> CreateInternalTransferParams {
    CreateInternalTransferParams {
        asset_id: 7,
        quantity: amount(),
        idempotency_key: key.into(),
        subaccount_id: SubAccountScope::Default,
        destination_account_id: Some(pid(IdKind::Account, 9)),
        destination_subaccount_id: None,
        destination_smart_account_address: None,
        quantity_scale: Some(18),
    }
}

fn leg() -> InternalTransferBatchLeg {
    let t = transfer("k");
    InternalTransferBatchLeg {
        asset_id: t.asset_id,
        quantity: t.quantity,
        quantity_scale: t.quantity_scale,
        subaccount_id: t.subaccount_id,
        destination_account_id: t.destination_account_id,
        destination_subaccount_id: t.destination_subaccount_id,
        destination_smart_account_address: t.destination_smart_account_address,
    }
}

fn withdraw(key: &str, address: &str, nonce: u128) -> CreateApiKeyTradingWithdrawParams {
    CreateApiKeyTradingWithdrawParams {
        asset_id: 7,
        amount: amount(),
        destination_address: address.into(),
        idempotency_key: key.into(),
        amount_scale: Some(18),
        deadline_ts_sec: Some(4_000_000_000),
        nonce: Some(nonce),
    }
}

/// Fails unless `result` is the NUL refusal of `path`.
fn assert_nul_refusal<T: std::fmt::Debug>(name: &str, result: Result<T, Error>, path: &str) {
    match result {
        Err(Error::Api {
            code,
            message,
            violations,
            answer: None,
            ..
        }) => {
            assert_eq!(code, "ERROR_CODE_INVALID_REQUEST", "{name}");
            assert_eq!(
                message,
                format!("{path}: must not contain NUL (U+0000)"),
                "{name}"
            );
            assert!(violations.is_empty(), "{name}: {violations:?}");
        }
        other => panic!("{name}: {other:?}, want the NUL refusal of {path}"),
    }
}

#[tokio::test]
async fn transfer_and_withdraw_strings_with_nul_are_refused_before_sending() {
    let (client, seen, _http) = client().await;
    let transfers = &client.internal_transfers;
    assert_nul_refusal(
        "transfer create",
        transfers.create(transfer(NUL_KEY)).await,
        "idempotency_key",
    );
    assert_nul_refusal(
        "transfer batch create",
        transfers
            .batch_create(BatchCreateInternalTransfersParams {
                legs: vec![leg()],
                idempotency_key: NUL_KEY.into(),
            })
            .await,
        "idempotency_key",
    );
    assert_nul_refusal(
        "transfer get batch by key",
        transfers.get_batch_by_key(NUL_KEY, None).await,
        "idempotency_key",
    );
    assert_nul_refusal(
        "transfer abandon",
        transfers.abandon_batch(NUL_KEY).await,
        "idempotency_key",
    );
    assert_nul_refusal(
        "dust convert key",
        client
            .dust
            .convert("q1", NUL_KEY, SubAccountScope::Default)
            .await,
        "idempotency_key",
    );
    assert_nul_refusal(
        "dust convert quote",
        client
            .dust
            .convert("q\u{0}1", "k1", SubAccountScope::Default)
            .await,
        "quote_id",
    );
    assert_nul_refusal(
        "dust list page token",
        client
            .dust
            .list_conversions(0, Some("a\0b"), SubAccountScope::Default)
            .await,
        "page_token",
    );
    assert_nul_refusal(
        "withdraw key",
        client
            .withdraw
            .create_api_key_to_funding(withdraw(NUL_KEY, "", 42))
            .await,
        "payload.idempotency_key",
    );
    // Both hold NUL: the address comes first, in the payload's field order.
    assert_nul_refusal(
        "withdraw address before key",
        client
            .withdraw
            .create_api_key_to_external_chain(withdraw(NUL_KEY, "0xabc\0", 42), 6)
            .await,
        "payload.destination_address",
    );
    // A nonce of 0 is the handler's refusal: NUL in the key is met first.
    assert_nul_refusal(
        "withdraw key before a handler mistake",
        client
            .withdraw
            .create_api_key_to_funding(withdraw(NUL_KEY, "", 0))
            .await,
        "payload.idempotency_key",
    );
    assert_nul_refusal(
        "validate destination",
        client.withdraw.validate_destination(6, "0xabc\0").await,
        "destination_address",
    );
    assert!(
        seen.lock().unwrap().is_empty(),
        "sent {:?}",
        seen.lock().unwrap()
    );
}

/// The field's own length rule comes before NUL.
#[tokio::test]
async fn a_transfer_key_length_rule_comes_before_nul() {
    let (client, seen, _http) = client().await;
    let key = format!("\0{}", "k".repeat(200));
    let err = client
        .internal_transfers
        .abandon_batch(&key)
        .await
        .expect_err("refused");
    assert!(!err.to_string().contains("NUL"), "{err}");
    assert!(seen.lock().unwrap().is_empty());
}
