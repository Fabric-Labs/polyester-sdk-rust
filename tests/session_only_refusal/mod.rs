//! A method the contract publishes for a user's interactive session token
//! alone (`polyester.api.authentication_methods` is `SESSION_TOKEN`) is
//! refused by the server for an API key with `AUTH_SESSION_KIND_NOT_ALLOWED`.
//! This SDK authenticates with an API key, so it refuses every such method it
//! wraps before sending, with the same typed error the server's answer maps
//! to: `Error::SessionRequired`, with no answer. Methods that take an API key
//! are sent as before.

use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::models::{CreateWalletTradingWithdrawParams, SubAccountScope};
use polyester::proto::auth::v1 as auth;
use polyester::proto::chain::guard::v1 as guard;
use polyester::types::{AssetAmount, QuantityDomain};
use polyester::{Client, Config, Error};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A client on a server that counts every request it gets.
async fn client(with_key: bool) -> (Client, Arc<AtomicUsize>, MockHttpServer) {
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let http = MockHttpServer::spawn(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        HttpScript::NotFound
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: with_key.then(|| "ak_test".into()),
        api_private_key: with_key.then(|| TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client");
    (client, requests, http)
}

type Call<'a> = Pin<Box<dyn Future<Output = Result<(), Error>> + 'a>>;

fn done<T>(result: Result<T, Error>) -> Result<(), Error> {
    result.map(|_| ())
}

/// Every session-only method this SDK wraps, with a request it would send.
fn session_only_calls(client: &Client) -> Vec<(&'static str, Call<'_>)> {
    let withdraw = CreateWalletTradingWithdrawParams {
        action: "to_funding".into(),
        asset_id: 1,
        amount: AssetAmount::from_scaled(
            1_000_000_000_000_000_000,
            Some(18),
            QuantityDomain::LedgerE18,
            Some(1),
        )
        .unwrap(),
        idempotency_key: "withdraw-1".into(),
        payload_signature: vec![1; 65],
        signer_wallet: "0x0000000000000000000000000000000000000001".into(),
        destination_chain_id: 0,
        destination_address: String::new(),
        subaccount_id: SubAccountScope::Default,
        amount_scale: None,
        deadline_ts_sec: Some(4_102_444_800),
        nonce: 7,
    };
    let book = &client.address_book;
    let guard_signer = &client.guard_signer;
    vec![
        (
            "/auth.v1.AddressBookService/CreateAddressBookEntry",
            Box::pin(async { done(book.create_entry(Default::default()).await) }),
        ),
        (
            "/auth.v1.AddressBookService/UpdateAddressBookEntry",
            Box::pin(async { done(book.update_entry(Default::default()).await) }),
        ),
        (
            "/auth.v1.AddressBookService/DeleteAddressBookEntry",
            Box::pin(async { done(book.delete_entry(Default::default()).await) }),
        ),
        (
            "/auth.v1.AddressBookService/CopyAddressBookEntry",
            Box::pin(async { done(book.copy_entry(Default::default()).await) }),
        ),
        (
            "/auth.v1.AddressBookService/CreateAddressBookTag",
            Box::pin(async { done(book.create_tag(Default::default()).await) }),
        ),
        (
            "/auth.v1.AddressBookService/UpdateAddressBookTag",
            Box::pin(async { done(book.update_tag(Default::default()).await) }),
        ),
        (
            "/auth.v1.AddressBookService/DeleteAddressBookTag",
            Box::pin(async { done(book.delete_tag(Default::default()).await) }),
        ),
        (
            "/auth.v1.SocialVerificationService/StartSocialVerification",
            Box::pin(async {
                done(
                    client
                        .social_verification
                        .start("twitter", "profile", "handle")
                        .await,
                )
            }),
        ),
        (
            "/auth.v1.SocialVerificationService/SocialVerificationReady",
            Box::pin(async { done(client.social_verification.mark_ready("twitter").await) }),
        ),
        (
            "/chain.guard.v1.GuardSignerService/CreateGuardSignerWallet",
            Box::pin(async {
                done(
                    guard_signer
                        .create_wallet(guard::CreateGuardSignerWalletRequest::default())
                        .await,
                )
            }),
        ),
        (
            "/chain.guard.v1.GuardSignerService/SignProtectedAction",
            Box::pin(async {
                done(
                    guard_signer
                        .sign_protected_action(guard::SignProtectedActionRequest::default())
                        .await,
                )
            }),
        ),
        (
            "/chain.guard.v1.GuardSignerService/BatchSignProtectedActions",
            Box::pin(async {
                done(
                    guard_signer
                        .batch_sign_protected_actions(Default::default())
                        .await,
                )
            }),
        ),
        (
            "/chain.guard.v1.GuardSignerService/RotateGuardSignerWallet",
            Box::pin(async { done(guard_signer.rotate_wallet(Default::default()).await) }),
        ),
        (
            "/chain.guard.v1.GuardSignerService/ExportGuardSignerWallet",
            Box::pin(async { done(guard_signer.export_wallet(Default::default()).await) }),
        ),
        (
            "/chain.withdraw.v1.WithdrawService/CreateWalletTradingWithdraw",
            Box::pin(async {
                done(
                    client
                        .withdraw
                        .create_wallet_trading_withdraw(withdraw)
                        .await,
                )
            }),
        ),
    ]
}

#[track_caller]
fn assert_session_required(procedure: &str, result: Result<(), Error>) {
    let err = match result {
        Err(err @ Error::SessionRequired { .. }) => err,
        other => panic!("{procedure}: expected Error::SessionRequired, got {other:?}"),
    };
    assert!(err.is_session_required(), "{procedure}");
    assert_eq!(
        err.auth_error_code(),
        Some("AUTH_SESSION_KIND_NOT_ALLOWED"),
        "{procedure}"
    );
    assert!(err.answer().is_none(), "{procedure}: nothing was answered");
    assert!(!err.is_retryable(), "{procedure}");
    assert!(
        !err.mutation_outcome_unknown(),
        "{procedure}: nothing was sent"
    );
    let message = err.to_string();
    assert!(message.contains(procedure), "{procedure}: {message}");
    assert!(message.contains("session"), "{procedure}: {message}");
}

#[tokio::test]
async fn an_api_key_client_refuses_every_session_only_method_before_sending() {
    let (client, requests, _http) = client(true).await;
    let calls = session_only_calls(&client);
    assert_eq!(calls.len(), 15);
    for (procedure, call) in calls {
        assert_session_required(procedure, call.await);
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0, "nothing was sent");
}

/// A client without a key cannot call one either, and a key would not help:
/// the refusal says it needs a session, not a key.
#[tokio::test]
async fn a_keyless_client_is_told_a_session_is_required() {
    let (client, requests, _http) = client(false).await;
    for (procedure, call) in session_only_calls(&client) {
        assert_session_required(procedure, call.await);
    }
    assert_eq!(requests.load(Ordering::SeqCst), 0, "nothing was sent");
}

/// A method that takes an API key is still signed and sent.
#[tokio::test]
async fn a_method_that_takes_an_api_key_is_still_sent() {
    let (client, requests, _http) = client(true).await;
    let result = client
        .address_book
        .list_books(auth::ListAddressBooksRequest::default())
        .await;
    assert!(
        !matches!(result, Err(Error::SessionRequired { .. })),
        "{result:?}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1, "the read was sent");
}
