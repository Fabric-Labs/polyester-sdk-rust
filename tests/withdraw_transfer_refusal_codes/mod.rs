//! A withdraw or internal transfer refused before sending carries the code
//! its API answers for the mistake: [`Error::Api`] with the code, the
//! message, the violation the request's schema names (its field path and
//! rule ID) where the schema refuses it, and no answer. It is a definite
//! refusal, never retryable and never an unknown outcome, and nothing is
//! sent. A request with several mistakes is refused for the one the API
//! names first: its schema (message rules, then oneofs, then fields in
//! declaration order), then its handler's checks in the handler's order. A
//! mistake that cannot be put on the wire keeps its uncoded refusal and
//! ranks where its field does. Nothing is live.

use super::hardening_support::pid;
use super::hardening_support::{HttpScript, MockHttpServer};
use polyester::codecs::scalars::format_id;
use polyester::models::{
    BatchCreateInternalTransfersParams, CreateApiKeyTradingWithdrawParams,
    CreateInternalTransferParams, CreateTradingWithdrawParams, CreateWalletTradingWithdrawParams,
    InternalTransferBatchLeg, SubAccountScope,
};
use polyester::proto::chain::withdraw::v1::{
    CreateTradingWithdrawRequest, TradingWithdrawAction, TradingWithdrawIntentPayload,
};
use polyester::proto::polyester::r#type::v1::U128;
use polyester::public_id::IdKind;
use polyester::{AssetAmount, Client, Config, Error, PreparedTradingWithdraw, QuantityDomain};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const INVALID_REQUEST: &str = "ERROR_CODE_INVALID_REQUEST";
const INVALID_AMOUNT: &str = "ERROR_CODE_INVALID_AMOUNT";
const INVALID_DESTINATION: &str = "ERROR_CODE_INVALID_DESTINATION";
const INVALID_DESTINATION_CHAIN: &str = "ERROR_CODE_INVALID_DESTINATION_CHAIN";
const INVALID_DESTINATION_ADDRESS: &str = "ERROR_CODE_INVALID_DESTINATION_ADDRESS";
const INVALID_SUBACCOUNT_ID: &str = "ERROR_CODE_INVALID_SUBACCOUNT_ID";
const CHAIN: u64 = 6;
const ADDRESS: &str = "0x00000000000000000000000000000000000000d1";
const SIGNER: &str = "0x00000000000000000000000000000000000000a1";
/// A configured default sub-account that is no public ID.
const MALFORMED_SUB: &str = "0";
const SUB_ZERO: &str = "subaccount_id must be a non-zero ID, not 0";
/// A configured default sub-account of 0: `acc_1`.
const ZERO_DEFAULT_SUB: &str = "acc_1";
const SUB_ZERO_DEFAULT: &str = "subaccount_id must be a non-zero ID, not acc_1 (0)";
const SUB_MALFORMED: &str = "subaccount_id must be a public ID with the acc_ prefix, as REST writes it: acc_ and the base58 ID";
const AMOUNT_NOT_POSITIVE: &str = "amount must be positive";
const AMOUNT_DOMAIN: &str = "amount domain mismatch: value is Asset, destination is LedgerE18";
const KEY_EMPTY: &str = "idempotency_key is required";
const DEADLINE_ZERO: &str = "deadline_ts_sec must be non-zero";
const DEADLINE_MISSING: &str = "deadline_ts_sec is required when payload_signature is precomputed";
const SIGNATURE_MISSING: &str = "payload_signature is required for trading withdraw";
const ASSET_MISSING: &str = "asset_id is required";
const CHAIN_MISSING: &str = "destination_chain_id is required for external-chain withdraw";
const ADDRESS_MISSING: &str = "destination_address is required for external-chain withdraw";
const NONCE_ZERO: &str = "nonce must be non-zero";
const ONE_DESTINATION: &str = "create requires exactly one of destination_account_id, destination_subaccount_id, or destination_smart_account_address";
const CREATE_KEY: &str = "create requires a non-empty idempotency_key reused across retries";
const BATCH: &str = "batch_create_internal_transfers";
const READ: &str = "get_internal_transfer_batch";
const ABANDON: &str = "abandon_internal_transfer_batch";
const PREPARED_PAYLOAD: &str = "prepared withdraw request is missing payload";
const PREPARED_SIGNATURE: &str = "prepared withdraw request is missing payload_signature";
const PREPARED_SIGNATURE_LENGTH: &str =
    "prepared withdraw request has invalid payload_signature length";
const PREPARED_ASSET: &str = "prepared withdraw request has invalid asset_id or amount_e18";
const PREPARED_SEAL: &str =
    "prepared withdraw request is missing deadline, nonce, or idempotency_key";
const PREPARED_ACTION: &str = "prepared withdraw request has unknown action";
const PREPARED_EXTERNAL: &str =
    "prepared external withdraw is missing destination chain or address";
const PREPARED_FUNDING_CHAIN: &str = "prepared funding withdraw has destination_chain_id";
const FUNDING_CHAIN: &str = "a to_funding withdraw names no destination_chain_id";
const SIGNER_PATTERN: &str = "signer_wallet must match ^0x[0-9a-fA-F]{40}$";

type Call<'a> = Pin<Box<dyn Future<Output = Result<(), Error>> + 'a>>;

/// What a refusal must read.
enum Want {
    /// [`Error::Api`] with this code and message, and this one violation
    /// (field path and rule ID) or none. The violation's message is
    /// `detail`, the API's text for its rule, or `message` without one.
    Coded {
        code: &'static str,
        message: String,
        violation: Option<(String, &'static str)>,
        detail: Option<&'static str>,
    },
    /// [`Error::Validation`] with this message.
    Uncoded(String),
}

/// A mistake the request's schema names: `ERROR_CODE_INVALID_REQUEST` with
/// the field's violation.
fn schema(message: impl Into<String>, path: impl Into<String>, rule: &'static str) -> Want {
    let path = path.into();
    Want::Coded {
        code: INVALID_REQUEST,
        message: message.into(),
        detail: Some(api_text(&path, rule)),
        violation: Some((path, rule)),
    }
}

/// The API's text for a violation of the request's schema at `path` under
/// `rule`: protovalidate v1.3.0's native wording of the contract's rules on
/// the withdraw and internal transfer requests.
fn api_text(path: &str, rule: &str) -> &'static str {
    let field = path.rsplit('.').next().unwrap_or(path);
    match (field, rule) {
        (_, "uint32.gt" | "uint64.gt" | "fixed64.gt") => "must be greater than 0",
        // A transfer's or leg's destination oneof.
        ("destination", "required") => "exactly one field is required in oneof",
        (_, "required") => "value is required",
        (_, "enum.defined_only") => "value must be one of the defined enum values",
        (_, "string.min_len") => "must be at least 1 characters",
        // A batch request ID, decimal digits of a 128-bit number.
        ("request_id", "string.max_len") => "must be at most 39 characters",
        (_, "string.max_len") => "must be at most 128 characters",
        ("signer_wallet", "string.pattern") => "does not match regex pattern `^0x[0-9a-fA-F]{40}$`",
        ("request_id", "string.pattern") => "does not match regex pattern `^[1-9][0-9]*$`",
        (_, "bytes.min_len") => "must be at least 1 bytes",
        (_, "repeated.min_items") => "must contain at least 1 item(s)",
        (_, "message.oneof") => "one of request_id, idempotency_key must be set",
        _ => panic!("no API text pinned for {path:?} under {rule}"),
    }
}

/// A mistake the API's handler refuses with `code`, naming no field.
fn handler(code: &'static str, message: impl Into<String>) -> Want {
    Want::Coded {
        code,
        message: message.into(),
        violation: None,
        detail: None,
    }
}

fn uncoded(message: impl Into<String>) -> Want {
    Want::Uncoded(message.into())
}

fn done<T>(result: Result<T, Error>) -> Result<(), Error> {
    result.map(|_| ())
}

/// How `result` differs from the refusal `want` describes, if it does.
fn mismatch(result: Result<(), Error>, want: &Want) -> Option<String> {
    let err = match result {
        Ok(()) => return Some("accepted".into()),
        Err(err) => err,
    };
    if err.is_retryable() || err.mutation_outcome_unknown() || err.retry_after().is_some() {
        return Some(format!("retryable or an unknown outcome: {err:?}"));
    }
    match want {
        Want::Uncoded(want) => match &err {
            Error::Validation(message) if message == want => None,
            _ => Some(format!("got {err:?}; want Validation({want:?})")),
        },
        Want::Coded {
            code: want_code,
            message: want_message,
            violation,
            detail,
        } => {
            let Error::Api {
                message,
                code,
                metadata,
                violations,
                answer,
            } = &err
            else {
                return Some(format!("not Error::Api: {err:?}"));
            };
            let got: Vec<_> = violations
                .iter()
                .map(|v| (v.field_path.clone(), v.rule_id.clone(), v.message.clone()))
                .collect();
            let wanted: Vec<_> = violation
                .iter()
                .map(|(path, rule)| {
                    let message = detail.map_or_else(|| want_message.clone(), str::to_owned);
                    (path.clone(), (*rule).to_owned(), message)
                })
                .collect();
            if code != want_code
                || message != want_message
                || got != wanted
                || !metadata.is_empty()
                || answer.is_some()
            {
                return Some(format!(
                    "got {code} {message:?} {got:?}; want {want_code} {want_message:?} {wanted:?}"
                ));
            }
            if err.auth_error_code() != Some(want_code) {
                return Some(format!("auth_error_code {:?}", err.auth_error_code()));
            }
            None
        }
    }
}

/// A client whose server records every request and answers none, with
/// `default_sub` as its configured default sub-account.
async fn client(default_sub: Option<&str>) -> (Client, Arc<Mutex<Vec<String>>>, MockHttpServer) {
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
        default_sub_account_id: default_sub.map(str::to_owned),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client");
    (client, seen, http)
}

/// Fail with every case that differs, and with any request sent.
fn report(failures: Vec<String>, seen: &Arc<Mutex<Vec<String>>>) {
    let sent = seen.lock().unwrap().clone();
    assert!(
        failures.is_empty() && sent.is_empty(),
        "{} case(s) differ:\n{}\nsent: {sent:?}",
        failures.len(),
        failures.join("\n")
    );
}

fn amount(scaled: i128) -> AssetAmount {
    AssetAmount::from_scaled(scaled, Some(18), QuantityDomain::LedgerE18, Some(7)).unwrap()
}

/// An amount for no asset, which fits any `asset_id`, 0 included.
fn any_asset_amount() -> AssetAmount {
    AssetAmount::from_scaled(1, Some(18), QuantityDomain::LedgerE18, None).unwrap()
}

/// An amount that cannot be put on the wire: it is in another domain.
fn bad_amount() -> AssetAmount {
    AssetAmount::from_scaled(1, Some(18), QuantityDomain::Asset, None).unwrap()
}

// ---------------------------------------------------------------- withdraw

/// The fields of a withdraw, as each create call takes them.
#[derive(Clone)]
struct Withdraw {
    asset_id: u32,
    amount: AssetAmount,
    key: String,
    /// `None`: an API-key call generates one, a signed call has none.
    deadline: Option<u64>,
    nonce: u128,
    chain: u64,
    address: String,
    signature: Vec<u8>,
    /// The wallet call's action label, when not the destination's.
    action: Option<&'static str>,
    /// The chain a wallet withdraw to funding names, which it must not.
    funding_chain: u64,
    /// The wallet call's `signer_wallet`.
    signer: &'static str,
    sub: SubAccountScope,
}

fn withdraw() -> Withdraw {
    Withdraw {
        asset_id: 7,
        amount: amount(1),
        key: "wd-key".into(),
        deadline: Some(4_000_000_000),
        nonce: 42,
        chain: CHAIN,
        address: ADDRESS.into(),
        signature: vec![1; 64],
        action: None,
        funding_chain: 0,
        signer: SIGNER,
        sub: SubAccountScope::Default,
    }
}

/// The calls a withdraw row runs through.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Via {
    /// `prepare_api_key_to_*`, which signs and sends nothing.
    Prepare,
    /// `create_api_key_to_*`.
    ApiKey,
    /// `create_to_*`, signed by the caller.
    Signed,
    /// `create_wallet_trading_withdraw`.
    Wallet,
}

const ALL: &[Via] = &[Via::Prepare, Via::ApiKey, Via::Signed, Via::Wallet];
const SIGNED: &[Via] = &[Via::Signed, Via::Wallet];
const API_KEY: &[Via] = &[Via::Prepare, Via::ApiKey, Via::Signed];
const WALLET: &[Via] = &[Via::Wallet];

/// The destination a withdraw row runs to.
#[derive(Clone, Copy, Debug, PartialEq)]
enum To {
    Funding,
    External,
}

const BOTH: &[To] = &[To::Funding, To::External];
const EXTERNAL: &[To] = &[To::External];
const FUNDING: &[To] = &[To::Funding];

fn withdraw_call<'a>(client: &'a Client, via: Via, to: To, w: Withdraw) -> Call<'a> {
    let address = match to {
        To::Funding => String::new(),
        To::External => w.address.clone(),
    };
    let api = CreateApiKeyTradingWithdrawParams {
        asset_id: w.asset_id,
        amount: w.amount.clone(),
        destination_address: address.clone(),
        idempotency_key: w.key.clone(),
        amount_scale: Some(18),
        deadline_ts_sec: w.deadline,
        nonce: Some(w.nonce),
    };
    let signed = CreateTradingWithdrawParams {
        asset_id: w.asset_id,
        amount: w.amount.clone(),
        payload_signature: w.signature.clone(),
        destination_address: address.clone(),
        idempotency_key: w.key.clone(),
        amount_scale: Some(18),
        deadline_ts_sec: w.deadline,
        nonce: w.nonce,
    };
    let withdraw = &client.withdraw;
    match (via, to) {
        (Via::Prepare, To::Funding) => {
            Box::pin(async move { done(withdraw.prepare_api_key_to_funding(api)) })
        }
        (Via::Prepare, To::External) => {
            Box::pin(async move { done(withdraw.prepare_api_key_to_external_chain(api, w.chain)) })
        }
        (Via::ApiKey, To::Funding) => {
            Box::pin(async move { done(withdraw.create_api_key_to_funding(api).await) })
        }
        (Via::ApiKey, To::External) => Box::pin(async move {
            done(
                withdraw
                    .create_api_key_to_external_chain(api, w.chain)
                    .await,
            )
        }),
        (Via::Signed, To::Funding) => {
            Box::pin(async move { done(withdraw.create_to_funding(signed).await) })
        }
        (Via::Signed, To::External) => {
            Box::pin(async move { done(withdraw.create_to_external_chain(signed, w.chain).await) })
        }
        (Via::Wallet, to) => {
            let (label, chain) = match to {
                To::Funding => ("to_funding", w.funding_chain),
                To::External => ("to_external_chain", w.chain),
            };
            let params = CreateWalletTradingWithdrawParams {
                action: w.action.unwrap_or(label).into(),
                asset_id: w.asset_id,
                amount: w.amount,
                idempotency_key: w.key,
                payload_signature: w.signature,
                signer_wallet: w.signer.into(),
                destination_chain_id: chain,
                destination_address: address,
                subaccount_id: w.sub,
                amount_scale: Some(18),
                deadline_ts_sec: w.deadline,
                nonce: w.nonce,
            };
            Box::pin(async move { done(withdraw.create_wallet_trading_withdraw(params).await) })
        }
    }
}

struct WithdrawRow {
    name: &'static str,
    withdraw: Withdraw,
    via: &'static [Via],
    to: &'static [To],
    want: Want,
}

fn row(
    name: &'static str,
    via: &'static [Via],
    to: &'static [To],
    edit: impl FnOnce(&mut Withdraw),
    want: Want,
) -> WithdrawRow {
    let mut withdraw = withdraw();
    edit(&mut withdraw);
    WithdrawRow {
        name,
        withdraw,
        via,
        to,
        want,
    }
}

fn withdraw_rows() -> Vec<WithdrawRow> {
    vec![
        // One mistake.
        row(
            "asset_id 0",
            ALL,
            BOTH,
            |w| {
                w.asset_id = 0;
                w.amount = any_asset_amount();
            },
            schema(ASSET_MISSING, "payload.asset_id", "uint32.gt"),
        ),
        row(
            "deadline 0",
            ALL,
            BOTH,
            |w| w.deadline = Some(0),
            schema(DEADLINE_ZERO, "payload.deadline_ts_sec", "uint64.gt"),
        ),
        row(
            "no deadline on a signed payload",
            SIGNED,
            BOTH,
            |w| w.deadline = None,
            schema(DEADLINE_MISSING, "payload.deadline_ts_sec", "uint64.gt"),
        ),
        row(
            "empty key",
            ALL,
            BOTH,
            |w| w.key = String::new(),
            schema(KEY_EMPTY, "payload.idempotency_key", "string.min_len"),
        ),
        row(
            "no signature",
            SIGNED,
            BOTH,
            |w| w.signature = Vec::new(),
            schema(SIGNATURE_MISSING, "payload_signature", "bytes.min_len"),
        ),
        row(
            "external chain 0",
            ALL,
            EXTERNAL,
            |w| w.chain = 0,
            handler(INVALID_DESTINATION_CHAIN, CHAIN_MISSING),
        ),
        row(
            "amount 0",
            ALL,
            BOTH,
            |w| w.amount = amount(0),
            handler(INVALID_AMOUNT, AMOUNT_NOT_POSITIVE),
        ),
        row(
            "nonce 0",
            ALL,
            BOTH,
            |w| w.nonce = 0,
            handler(INVALID_REQUEST, NONCE_ZERO),
        ),
        row(
            "external address empty",
            API_KEY,
            EXTERNAL,
            |w| w.address = String::new(),
            handler(INVALID_DESTINATION_ADDRESS, ADDRESS_MISSING),
        ),
        row(
            "external address blank, API-key signed",
            &[Via::Prepare, Via::ApiKey],
            EXTERNAL,
            |w| w.address = "  ".into(),
            handler(INVALID_DESTINATION_ADDRESS, ADDRESS_MISSING),
        ),
        row(
            "funding naming a chain",
            WALLET,
            FUNDING,
            |w| w.funding_chain = CHAIN,
            handler(INVALID_DESTINATION_CHAIN, FUNDING_CHAIN),
        ),
        row(
            "signer_wallet 0x1",
            WALLET,
            BOTH,
            |w| w.signer = "0x1",
            schema(SIGNER_PATTERN, "signer_wallet", "string.pattern"),
        ),
        row(
            "signer_wallet with a 0X prefix",
            WALLET,
            BOTH,
            |w| w.signer = "0X00000000000000000000000000000000000000a1",
            schema(SIGNER_PATTERN, "signer_wallet", "string.pattern"),
        ),
        row(
            "signer_wallet empty",
            WALLET,
            BOTH,
            |w| w.signer = "",
            schema(SIGNER_PATTERN, "signer_wallet", "string.pattern"),
        ),
        // `$` is the end of the text: a trailing newline does not match.
        row(
            "signer_wallet with a trailing newline",
            WALLET,
            BOTH,
            |w| w.signer = "0x00000000000000000000000000000000000000a1\n",
            schema(SIGNER_PATTERN, "signer_wallet", "string.pattern"),
        ),
        row(
            "signer_wallet of 39 hex digits",
            WALLET,
            BOTH,
            |w| w.signer = "0x00000000000000000000000000000000000000a",
            schema(SIGNER_PATTERN, "signer_wallet", "string.pattern"),
        ),
        row(
            "signer_wallet with a non-hex digit",
            WALLET,
            BOTH,
            |w| w.signer = "0x00000000000000000000000000000000000000g1",
            schema(SIGNER_PATTERN, "signer_wallet", "string.pattern"),
        ),
        row(
            "amount in another domain",
            ALL,
            BOTH,
            |w| w.amount = bad_amount(),
            uncoded(AMOUNT_DOMAIN),
        ),
        row(
            "unknown action label",
            WALLET,
            BOTH,
            |w| w.action = Some("future_action"),
            uncoded("unknown trading withdraw action: future_action"),
        ),
        row(
            "sub-account 0",
            WALLET,
            BOTH,
            |w| w.sub = SubAccountScope::Id(0),
            uncoded(SUB_ZERO),
        ),
        // Several mistakes: the payload's schema, then the signature, then
        // the handler (the sub-account, the chain, the amount, the nonce,
        // then the destination address).
        row(
            "empty key and no signature",
            SIGNED,
            BOTH,
            |w| {
                w.key = String::new();
                w.signature = Vec::new();
            },
            schema(KEY_EMPTY, "payload.idempotency_key", "string.min_len"),
        ),
        row(
            "no signature and amount 0",
            SIGNED,
            BOTH,
            |w| {
                w.signature = Vec::new();
                w.amount = amount(0);
            },
            schema(SIGNATURE_MISSING, "payload_signature", "bytes.min_len"),
        ),
        row(
            "asset_id 0 and an amount in another domain",
            ALL,
            BOTH,
            |w| {
                w.asset_id = 0;
                w.amount = bad_amount();
            },
            schema(ASSET_MISSING, "payload.asset_id", "uint32.gt"),
        ),
        row(
            "an amount in another domain and deadline 0",
            ALL,
            BOTH,
            |w| {
                w.amount = bad_amount();
                w.deadline = Some(0);
            },
            uncoded(AMOUNT_DOMAIN),
        ),
        row(
            "deadline 0 and empty key",
            ALL,
            BOTH,
            |w| {
                w.deadline = Some(0);
                w.key = String::new();
            },
            schema(DEADLINE_ZERO, "payload.deadline_ts_sec", "uint64.gt"),
        ),
        row(
            "nonce 0 and empty key",
            ALL,
            BOTH,
            |w| {
                w.nonce = 0;
                w.key = String::new();
            },
            schema(KEY_EMPTY, "payload.idempotency_key", "string.min_len"),
        ),
        row(
            "external chain 0 and amount 0",
            ALL,
            EXTERNAL,
            |w| {
                w.chain = 0;
                w.amount = amount(0);
            },
            handler(INVALID_DESTINATION_CHAIN, CHAIN_MISSING),
        ),
        row(
            "amount 0 and nonce 0",
            ALL,
            BOTH,
            |w| {
                w.amount = amount(0);
                w.nonce = 0;
            },
            handler(INVALID_AMOUNT, AMOUNT_NOT_POSITIVE),
        ),
        row(
            "nonce 0 and external address empty",
            API_KEY,
            EXTERNAL,
            |w| {
                w.nonce = 0;
                w.address = String::new();
            },
            handler(INVALID_REQUEST, NONCE_ZERO),
        ),
        row(
            "external address empty and external chain 0",
            API_KEY,
            EXTERNAL,
            |w| {
                w.address = String::new();
                w.chain = 0;
            },
            handler(INVALID_DESTINATION_CHAIN, CHAIN_MISSING),
        ),
        row(
            "unknown action label and empty key",
            WALLET,
            BOTH,
            |w| {
                w.action = Some("future_action");
                w.key = String::new();
            },
            uncoded("unknown trading withdraw action: future_action"),
        ),
        row(
            "no signature and unknown action label",
            WALLET,
            BOTH,
            |w| {
                w.signature = Vec::new();
                w.action = Some("future_action");
            },
            uncoded("unknown trading withdraw action: future_action"),
        ),
        row(
            "sub-account 0 and empty key",
            WALLET,
            BOTH,
            |w| {
                w.sub = SubAccountScope::Id(0);
                w.key = String::new();
            },
            schema(KEY_EMPTY, "payload.idempotency_key", "string.min_len"),
        ),
        row(
            "sub-account 0 and no signature",
            WALLET,
            BOTH,
            |w| {
                w.sub = SubAccountScope::Id(0);
                w.signature = Vec::new();
            },
            schema(SIGNATURE_MISSING, "payload_signature", "bytes.min_len"),
        ),
        row(
            "sub-account 0 and amount 0",
            WALLET,
            BOTH,
            |w| {
                w.sub = SubAccountScope::Id(0);
                w.amount = amount(0);
            },
            uncoded(SUB_ZERO),
        ),
        row(
            "sub-account 0 and external chain 0",
            WALLET,
            EXTERNAL,
            |w| {
                w.sub = SubAccountScope::Id(0);
                w.chain = 0;
            },
            uncoded(SUB_ZERO),
        ),
        row(
            "funding naming a chain and amount 0",
            WALLET,
            FUNDING,
            |w| {
                w.funding_chain = CHAIN;
                w.amount = amount(0);
            },
            handler(INVALID_DESTINATION_CHAIN, FUNDING_CHAIN),
        ),
        row(
            "funding naming a chain and nonce 0",
            WALLET,
            FUNDING,
            |w| {
                w.funding_chain = CHAIN;
                w.nonce = 0;
            },
            handler(INVALID_DESTINATION_CHAIN, FUNDING_CHAIN),
        ),
        row(
            "funding naming a chain and empty key",
            WALLET,
            FUNDING,
            |w| {
                w.funding_chain = CHAIN;
                w.key = String::new();
            },
            schema(KEY_EMPTY, "payload.idempotency_key", "string.min_len"),
        ),
        row(
            "sub-account 0 and funding naming a chain",
            WALLET,
            FUNDING,
            |w| {
                w.sub = SubAccountScope::Id(0);
                w.funding_chain = CHAIN;
            },
            uncoded(SUB_ZERO),
        ),
        // `signer_wallet` is the request's field 3: after the payload,
        // before `payload_signature` and every handler check.
        row(
            "signer_wallet 0x1 and amount 0",
            WALLET,
            BOTH,
            |w| {
                w.signer = "0x1";
                w.amount = amount(0);
            },
            schema(SIGNER_PATTERN, "signer_wallet", "string.pattern"),
        ),
        row(
            "signer_wallet 0x1 and no signature",
            WALLET,
            BOTH,
            |w| {
                w.signer = "0x1";
                w.signature = Vec::new();
            },
            schema(SIGNER_PATTERN, "signer_wallet", "string.pattern"),
        ),
        row(
            "empty key and signer_wallet 0x1",
            WALLET,
            BOTH,
            |w| {
                w.key = String::new();
                w.signer = "0x1";
            },
            schema(KEY_EMPTY, "payload.idempotency_key", "string.min_len"),
        ),
        row(
            "sub-account 0 and signer_wallet 0x1",
            WALLET,
            BOTH,
            |w| {
                w.sub = SubAccountScope::Id(0);
                w.signer = "0x1";
            },
            schema(SIGNER_PATTERN, "signer_wallet", "string.pattern"),
        ),
        row(
            "signer_wallet 0x1 and funding naming a chain",
            WALLET,
            FUNDING,
            |w| {
                w.signer = "0x1";
                w.funding_chain = CHAIN;
            },
            schema(SIGNER_PATTERN, "signer_wallet", "string.pattern"),
        ),
        row(
            "sub-account 0 and nonce 0",
            WALLET,
            FUNDING,
            |w| {
                w.sub = SubAccountScope::Id(0);
                w.nonce = 0;
            },
            uncoded(SUB_ZERO),
        ),
    ]
}

#[tokio::test]
async fn a_withdraw_mistake_is_refused_as_the_api_answers_it() {
    let (client, seen, _http) = client(None).await;
    let mut failures = Vec::new();
    for row in withdraw_rows() {
        for &via in row.via {
            for &to in row.to {
                let result = withdraw_call(&client, via, to, row.withdraw.clone()).await;
                if let Some(why) = mismatch(result, &row.want) {
                    failures.push(format!("{via:?} {to:?} {}: {why}", row.name));
                }
            }
        }
    }
    report(failures, &seen);
}

/// The wallet withdraw's API decodes the configured default sub-account in
/// its handler, before the payload's handler checks: one that is no public
/// ID is `ERROR_CODE_INVALID_SUBACCOUNT_ID`, and one that decodes to 0
/// keeps its uncoded refusal.
#[tokio::test]
async fn a_wallet_withdraw_default_sub_account_is_refused_in_the_handler() {
    let mut failures = Vec::new();
    let mut sent = Vec::new();
    for (default, want_alone) in [
        (MALFORMED_SUB, handler(INVALID_SUBACCOUNT_ID, SUB_MALFORMED)),
        (ZERO_DEFAULT_SUB, uncoded(SUB_ZERO_DEFAULT)),
    ] {
        let (client, seen, _http) = client(Some(default)).await;
        let zero_amount = Withdraw {
            amount: amount(0),
            ..withdraw()
        };
        let empty_key = Withdraw {
            key: String::new(),
            ..withdraw()
        };
        let bad_signer = Withdraw {
            signer: "0x1",
            ..withdraw()
        };
        let key_want = schema(KEY_EMPTY, "payload.idempotency_key", "string.min_len");
        // `signer_wallet` is the schema's, before the handler's sub-account.
        let signer_want = schema(SIGNER_PATTERN, "signer_wallet", "string.pattern");
        for (name, w, want) in [
            ("alone", withdraw(), &want_alone),
            ("and amount 0", zero_amount, &want_alone),
            ("and empty key", empty_key, &key_want),
            ("and signer_wallet 0x1", bad_signer, &signer_want),
        ] {
            for to in [To::Funding, To::External] {
                let result = withdraw_call(&client, Via::Wallet, to, w.clone()).await;
                if let Some(why) = mismatch(result, want) {
                    failures.push(format!("default {default:?} {to:?} {name}: {why}"));
                }
            }
        }
        sent.extend(seen.lock().unwrap().iter().cloned());
    }
    report(failures, &Arc::new(Mutex::new(sent)));
}

#[tokio::test]
async fn validate_destination_is_refused_as_its_schema_answers_it() {
    let (client, seen, _http) = client(None).await;
    let mut failures = Vec::new();
    for (name, chain, address, want) in [
        (
            "chain 0",
            0,
            ADDRESS,
            schema(
                "destination_chain_id must be non-zero",
                "destination_chain_id",
                "uint64.gt",
            ),
        ),
        (
            "address empty",
            CHAIN,
            "",
            schema(
                "destination_address is required",
                "destination_address",
                "string.min_len",
            ),
        ),
        (
            "chain 0 and address empty",
            0,
            "",
            schema(
                "destination_chain_id must be non-zero",
                "destination_chain_id",
                "uint64.gt",
            ),
        ),
        // The schema takes a blank address: only the SDK refuses it.
        (
            "address blank",
            CHAIN,
            "  ",
            uncoded("destination_address is required"),
        ),
    ] {
        let result = done(client.withdraw.validate_destination(chain, address).await);
        if let Some(why) = mismatch(result, &want) {
            failures.push(format!("{name}: {why}"));
        }
    }
    report(failures, &seen);
}

fn u128_proto(value: u128) -> U128 {
    U128 {
        hi: (value >> 64) as u64,
        lo: value as u64,
        ..Default::default()
    }
}

/// A prepared request the API takes, to edit one field at a time.
fn prepared() -> CreateTradingWithdrawRequest {
    let mut payload = TradingWithdrawIntentPayload {
        action: TradingWithdrawAction::ToExternalChain.into(),
        asset_id: 7,
        destination_chain_id: CHAIN,
        destination_address: ADDRESS.into(),
        idempotency_key: "wd-key".into(),
        deadline_ts_sec: 4_000_000_000,
        ..Default::default()
    };
    *payload.amount_e18.get_or_insert_default() = u128_proto(1);
    *payload.nonce.get_or_insert_default() = u128_proto(42);
    let mut request = CreateTradingWithdrawRequest {
        payload_signature: vec![1; 64],
        ..Default::default()
    };
    *request.payload.get_or_insert_default() = payload;
    request
}

fn restore(request: &CreateTradingWithdrawRequest) -> Result<(), Error> {
    use buffa::Message;
    done(PreparedTradingWithdraw::from_request_bytes(
        &request.encode_to_vec(),
    ))
}

#[test]
fn a_restored_prepared_withdraw_is_refused_as_the_api_answers_it() {
    fn payload(request: &mut CreateTradingWithdrawRequest) -> &mut TradingWithdrawIntentPayload {
        request.payload.get_or_insert_default()
    }
    type Edit = fn(&mut CreateTradingWithdrawRequest);
    let rows: Vec<(&str, Edit, Want)> = vec![
        (
            "no payload",
            |r| r.payload = Default::default(),
            schema(PREPARED_PAYLOAD, "payload", "required"),
        ),
        (
            "action unspecified",
            |r| payload(r).action = TradingWithdrawAction::ActionUnspecified.into(),
            schema(PREPARED_ACTION, "payload.action", "required"),
        ),
        (
            "action undefined",
            |r| payload(r).action = buffa::EnumValue::from(9),
            schema(PREPARED_ACTION, "payload.action", "enum.defined_only"),
        ),
        (
            "asset_id 0",
            |r| payload(r).asset_id = 0,
            schema(PREPARED_ASSET, "payload.asset_id", "uint32.gt"),
        ),
        (
            "no amount",
            |r| payload(r).amount_e18 = Default::default(),
            schema(PREPARED_ASSET, "payload.amount_e18", "required"),
        ),
        (
            "deadline 0",
            |r| payload(r).deadline_ts_sec = 0,
            schema(PREPARED_SEAL, "payload.deadline_ts_sec", "uint64.gt"),
        ),
        (
            "no nonce",
            |r| payload(r).nonce = Default::default(),
            schema(PREPARED_SEAL, "payload.nonce", "required"),
        ),
        (
            "empty key",
            |r| payload(r).idempotency_key = String::new(),
            schema(PREPARED_SEAL, "payload.idempotency_key", "string.min_len"),
        ),
        (
            "no signature",
            |r| r.payload_signature = Vec::new(),
            schema(PREPARED_SIGNATURE, "payload_signature", "bytes.min_len"),
        ),
        (
            "funding naming a chain",
            |r| payload(r).action = TradingWithdrawAction::ToFunding.into(),
            handler(INVALID_DESTINATION_CHAIN, PREPARED_FUNDING_CHAIN),
        ),
        (
            "external chain 0",
            |r| payload(r).destination_chain_id = 0,
            handler(INVALID_DESTINATION_CHAIN, PREPARED_EXTERNAL),
        ),
        (
            "amount 0",
            |r| *payload(r).amount_e18.get_or_insert_default() = u128_proto(0),
            handler(INVALID_AMOUNT, PREPARED_ASSET),
        ),
        (
            "nonce 0",
            |r| *payload(r).nonce.get_or_insert_default() = u128_proto(0),
            handler(INVALID_REQUEST, PREPARED_SEAL),
        ),
        (
            "signature of 63 bytes",
            |r| r.payload_signature = vec![1; 63],
            uncoded(PREPARED_SIGNATURE_LENGTH),
        ),
        (
            "external address empty",
            |r| payload(r).destination_address = String::new(),
            handler(INVALID_DESTINATION_ADDRESS, PREPARED_EXTERNAL),
        ),
        // Several mistakes.
        (
            "empty key and no signature",
            |r| {
                payload(r).idempotency_key = String::new();
                r.payload_signature = Vec::new();
            },
            schema(PREPARED_SEAL, "payload.idempotency_key", "string.min_len"),
        ),
        (
            "no signature and amount 0",
            |r| {
                r.payload_signature = Vec::new();
                *payload(r).amount_e18.get_or_insert_default() = u128_proto(0);
            },
            schema(PREPARED_SIGNATURE, "payload_signature", "bytes.min_len"),
        ),
        (
            "signature of 63 bytes and amount 0",
            |r| {
                r.payload_signature = vec![1; 63];
                *payload(r).amount_e18.get_or_insert_default() = u128_proto(0);
            },
            handler(INVALID_AMOUNT, PREPARED_ASSET),
        ),
        (
            "external address empty and signature of 63 bytes",
            |r| {
                payload(r).destination_address = String::new();
                r.payload_signature = vec![1; 63];
            },
            uncoded(PREPARED_SIGNATURE_LENGTH),
        ),
    ];
    let mut failures = Vec::new();
    for (name, edit, want) in rows {
        let mut request = prepared();
        edit(&mut request);
        if let Some(why) = mismatch(restore(&request), &want) {
            failures.push(format!("{name}: {why}"));
        }
    }
    assert!(restore(&prepared()).is_ok());
    let mut funding = prepared();
    funding.payload.get_or_insert_default().action = TradingWithdrawAction::ToFunding.into();
    funding.payload.get_or_insert_default().destination_chain_id = 0;
    assert!(restore(&funding).is_ok());
    assert!(
        failures.is_empty(),
        "{} case(s) differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// ------------------------------------------------------- internal transfers

fn transfer() -> CreateInternalTransferParams {
    CreateInternalTransferParams {
        asset_id: 7,
        quantity: amount(1),
        idempotency_key: "tr-key".into(),
        subaccount_id: SubAccountScope::Default,
        destination_account_id: Some(pid(IdKind::Account, 9)),
        destination_subaccount_id: None,
        destination_smart_account_address: None,
        quantity_scale: Some(18),
    }
}

fn leg() -> InternalTransferBatchLeg {
    let t = transfer();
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

/// The mistakes of a transfer, or of a batch leg, each set on both.
#[derive(Clone, Copy, Debug)]
enum Mistake {
    NoDestination,
    /// An address of only spaces, the only destination.
    BlankAddressOnly,
    /// An empty address, the only destination.
    EmptyAddressOnly,
    /// An address of 129 characters, the only destination.
    AddressTooLong,
    /// A blank address beside the destination ID, which drops it.
    BlankAddressBesideId,
    /// An empty address beside the destination ID, which drops it.
    EmptyAddressBesideId,
    TwoDestinations,
    DestinationZero,
    DestinationSubZero,
    DestinationMalformed,
    AssetZero,
    AmountZero,
    AmountOtherDomain,
    SubZero,
}

fn set_mistake(
    mistake: Mistake,
    asset_id: &mut u32,
    quantity: &mut AssetAmount,
    sub: &mut SubAccountScope,
    account: &mut Option<String>,
    subaccount: &mut Option<String>,
    address: &mut Option<String>,
) {
    match mistake {
        Mistake::NoDestination => *account = None,
        Mistake::BlankAddressOnly => {
            *account = None;
            *address = Some("  ".into());
        }
        Mistake::EmptyAddressOnly => {
            *account = None;
            *address = Some(String::new());
        }
        Mistake::AddressTooLong => {
            *account = None;
            *address = Some("a".repeat(129));
        }
        Mistake::BlankAddressBesideId => *address = Some("  ".into()),
        Mistake::EmptyAddressBesideId => *address = Some(String::new()),
        Mistake::TwoDestinations => *subaccount = Some(pid(IdKind::Account, 8)),
        Mistake::DestinationZero => *account = Some("acc_1".into()),
        Mistake::DestinationSubZero => {
            *account = None;
            *subaccount = Some("acc_1".into());
        }
        Mistake::DestinationMalformed => *account = Some("0".into()),
        Mistake::AssetZero => {
            *asset_id = 0;
            *quantity = any_asset_amount();
        }
        Mistake::AmountZero => *quantity = amount(0),
        Mistake::AmountOtherDomain => *quantity = bad_amount(),
        Mistake::SubZero => *sub = SubAccountScope::Id(0),
    }
}

fn transfer_with(mistakes: &[Mistake]) -> CreateInternalTransferParams {
    let mut t = transfer();
    for &mistake in mistakes {
        set_mistake(
            mistake,
            &mut t.asset_id,
            &mut t.quantity,
            &mut t.subaccount_id,
            &mut t.destination_account_id,
            &mut t.destination_subaccount_id,
            &mut t.destination_smart_account_address,
        );
    }
    t
}

fn leg_with(mistakes: &[Mistake]) -> InternalTransferBatchLeg {
    let mut l = leg();
    for &mistake in mistakes {
        set_mistake(
            mistake,
            &mut l.asset_id,
            &mut l.quantity,
            &mut l.subaccount_id,
            &mut l.destination_account_id,
            &mut l.destination_subaccount_id,
            &mut l.destination_smart_account_address,
        );
    }
    l
}

/// The refusal of `mistake` alone on a transfer (`item` empty) or on the
/// batch leg `item` (`"legs[1]"`): `path` names the field under the item,
/// and the message names the item.
fn mistake_want(mistake: Mistake, item: &str) -> Want {
    let path = |field: &str| {
        if item.is_empty() {
            field.to_owned()
        } else {
            format!("{item}.{field}")
        }
    };
    let message = |text: &str| {
        if item.is_empty() {
            text.to_owned()
        } else {
            format!("{BATCH} {item}: {text}")
        }
    };
    let one_destination = if item.is_empty() {
        ONE_DESTINATION.to_owned()
    } else {
        format!(
            "{BATCH} {item} requires exactly one of destination_account_id, destination_subaccount_id, or destination_smart_account_address"
        )
    };
    match mistake {
        Mistake::NoDestination => schema(one_destination, path("destination"), "required"),
        // The API's handler trims a blank address to none.
        Mistake::BlankAddressOnly => handler(
            INVALID_DESTINATION,
            message("destination_smart_account_address is not a valid smart account address"),
        ),
        Mistake::EmptyAddressOnly => schema(
            message("destination_smart_account_address is required"),
            path("destination_smart_account_address"),
            "string.min_len",
        ),
        Mistake::AddressTooLong => schema(
            message("destination_smart_account_address is 129 characters; at most 128 are allowed"),
            path("destination_smart_account_address"),
            "string.max_len",
        ),
        Mistake::BlankAddressBesideId | Mistake::EmptyAddressBesideId => {
            unreachable!("{mistake:?} alone is sent")
        }
        Mistake::TwoDestinations => uncoded(one_destination),
        Mistake::DestinationZero => schema(
            message("destination_account_id must be a non-zero ID, not acc_1 (0)"),
            path("destination_account_id"),
            "fixed64.gt",
        ),
        Mistake::DestinationSubZero => schema(
            message("destination_subaccount_id must be a non-zero ID, not acc_1 (0)"),
            path("destination_subaccount_id"),
            "fixed64.gt",
        ),
        Mistake::DestinationMalformed => handler(
            INVALID_DESTINATION,
            message(
                "destination_account_id must be a public ID with the acc_ prefix, as REST writes it: acc_ and the base58 ID",
            ),
        ),
        Mistake::AssetZero => schema(
            if item.is_empty() {
                ASSET_MISSING.to_owned()
            } else {
                format!("{BATCH} {item}.asset_id is required")
            },
            path("asset_id"),
            "uint32.gt",
        ),
        Mistake::AmountZero => handler(INVALID_AMOUNT, message(AMOUNT_NOT_POSITIVE)),
        Mistake::AmountOtherDomain => uncoded(message(AMOUNT_DOMAIN)),
        Mistake::SubZero => uncoded(message(SUB_ZERO)),
    }
}

const SINGLE: &[Mistake] = &[
    Mistake::NoDestination,
    Mistake::BlankAddressOnly,
    Mistake::EmptyAddressOnly,
    Mistake::AddressTooLong,
    Mistake::TwoDestinations,
    Mistake::DestinationZero,
    Mistake::DestinationSubZero,
    Mistake::DestinationMalformed,
    Mistake::AssetZero,
    Mistake::AmountZero,
    Mistake::AmountOtherDomain,
    Mistake::SubZero,
];

/// Two mistakes on one transfer or leg, and the one refused: the
/// destination oneof, its ID, the asset and the amount in field order (one
/// that cannot be put on the wire ranks at its field), then the handler's
/// sub-account, amount and destination ID.
const PAIRS: &[(Mistake, Mistake, Mistake)] = &[
    // An empty or too long address alone is its schema's, at field 4; a
    // blank one alone is the handler's, after the amount; beside an ID
    // either is dropped.
    (
        Mistake::EmptyAddressOnly,
        Mistake::AssetZero,
        Mistake::EmptyAddressOnly,
    ),
    (
        Mistake::AddressTooLong,
        Mistake::AssetZero,
        Mistake::AddressTooLong,
    ),
    (
        Mistake::BlankAddressOnly,
        Mistake::AssetZero,
        Mistake::AssetZero,
    ),
    (
        Mistake::BlankAddressOnly,
        Mistake::AmountZero,
        Mistake::AmountZero,
    ),
    (
        Mistake::SubZero,
        Mistake::BlankAddressOnly,
        Mistake::SubZero,
    ),
    (
        Mistake::BlankAddressBesideId,
        Mistake::AssetZero,
        Mistake::AssetZero,
    ),
    (
        Mistake::EmptyAddressBesideId,
        Mistake::AssetZero,
        Mistake::AssetZero,
    ),
    (
        Mistake::EmptyAddressBesideId,
        Mistake::DestinationMalformed,
        Mistake::DestinationMalformed,
    ),
    (
        Mistake::NoDestination,
        Mistake::AssetZero,
        Mistake::NoDestination,
    ),
    (
        Mistake::TwoDestinations,
        Mistake::AssetZero,
        Mistake::TwoDestinations,
    ),
    (
        Mistake::DestinationZero,
        Mistake::AssetZero,
        Mistake::DestinationZero,
    ),
    (
        Mistake::AssetZero,
        Mistake::AmountOtherDomain,
        Mistake::AssetZero,
    ),
    (
        Mistake::AmountOtherDomain,
        Mistake::SubZero,
        Mistake::AmountOtherDomain,
    ),
    (Mistake::AssetZero, Mistake::SubZero, Mistake::AssetZero),
    (Mistake::SubZero, Mistake::AmountZero, Mistake::SubZero),
    (
        Mistake::SubZero,
        Mistake::DestinationMalformed,
        Mistake::SubZero,
    ),
    (
        Mistake::AmountZero,
        Mistake::DestinationMalformed,
        Mistake::AmountZero,
    ),
    (
        Mistake::DestinationZero,
        Mistake::SubZero,
        Mistake::DestinationZero,
    ),
];

fn long_key() -> String {
    "k".repeat(129)
}

#[tokio::test]
async fn an_internal_transfer_mistake_is_refused_as_the_api_answers_it() {
    let (client, seen, _http) = client(None).await;
    let transfers = &client.internal_transfers;
    let mut failures = Vec::new();
    let mut check = |name: String, result: Result<(), Error>, want: &Want| {
        if let Some(why) = mismatch(result, want) {
            failures.push(format!("{name}: {why}"));
        }
    };
    for &mistake in SINGLE {
        let result = done(transfers.create(transfer_with(&[mistake])).await);
        check(
            format!("create {mistake:?}"),
            result,
            &mistake_want(mistake, ""),
        );
    }
    for &(a, b, first) in PAIRS {
        let result = done(transfers.create(transfer_with(&[a, b])).await);
        check(
            format!("create {a:?} and {b:?}"),
            result,
            &mistake_want(first, ""),
        );
    }
    let key = |key: &str| CreateInternalTransferParams {
        idempotency_key: key.to_owned(),
        ..transfer()
    };
    let key_with = |key: &str, mistakes: &[Mistake]| CreateInternalTransferParams {
        idempotency_key: key.to_owned(),
        ..transfer_with(mistakes)
    };
    let long =
        "create_internal_transfer idempotency_key is 129 characters; at most 128 are allowed";
    for (name, params, want) in [
        (
            "empty key",
            key(""),
            schema(CREATE_KEY, "idempotency_key", "string.min_len"),
        ),
        (
            "key of 129 characters",
            key(&long_key()),
            schema(long, "idempotency_key", "string.max_len"),
        ),
        ("blank key", key("  "), handler(INVALID_REQUEST, CREATE_KEY)),
        (
            "destination ID 0 and empty key",
            key_with("", &[Mistake::DestinationZero]),
            mistake_want(Mistake::DestinationZero, ""),
        ),
        (
            "an amount in another domain and empty key",
            key_with("", &[Mistake::AmountOtherDomain]),
            mistake_want(Mistake::AmountOtherDomain, ""),
        ),
        (
            "sub-account 0 and empty key",
            key_with("", &[Mistake::SubZero]),
            schema(CREATE_KEY, "idempotency_key", "string.min_len"),
        ),
        (
            "sub-account 0 and blank key",
            key_with("  ", &[Mistake::SubZero]),
            mistake_want(Mistake::SubZero, ""),
        ),
        (
            "blank key and amount 0",
            key_with("  ", &[Mistake::AmountZero]),
            handler(INVALID_REQUEST, CREATE_KEY),
        ),
        (
            "blank key and destination ID malformed",
            key_with("  ", &[Mistake::DestinationMalformed]),
            handler(INVALID_REQUEST, CREATE_KEY),
        ),
    ] {
        let result = done(transfers.create(params).await);
        check(format!("create {name}"), result, &want);
    }
    report(failures, &seen);
}

/// A transfer's or a batch leg's configured default sub-account that is no
/// public ID is `ERROR_CODE_INVALID_SUBACCOUNT_ID`, refused by the handler
/// first; one that decodes to 0 keeps its uncoded refusal.
#[tokio::test]
async fn a_transfer_default_sub_account_is_refused_in_the_handler() {
    let mut failures = Vec::new();
    let mut sent = Vec::new();
    for (default, alone, leg0) in [
        (
            MALFORMED_SUB,
            handler(INVALID_SUBACCOUNT_ID, SUB_MALFORMED),
            handler(
                INVALID_SUBACCOUNT_ID,
                format!("{BATCH} legs[0]: {SUB_MALFORMED}"),
            ),
        ),
        (
            ZERO_DEFAULT_SUB,
            uncoded(SUB_ZERO_DEFAULT),
            uncoded(format!("{BATCH} legs[0]: {SUB_ZERO_DEFAULT}")),
        ),
    ] {
        let (client, seen, _http) = client(Some(default)).await;
        let transfers = &client.internal_transfers;
        let blank_key = CreateInternalTransferParams {
            idempotency_key: "  ".into(),
            ..transfer()
        };
        for (name, params, want) in [
            ("alone", transfer(), &alone),
            ("and blank key", blank_key, &alone),
            (
                "and amount 0",
                transfer_with(&[Mistake::AmountZero]),
                &alone,
            ),
            (
                "and asset_id 0",
                transfer_with(&[Mistake::AssetZero]),
                &mistake_want(Mistake::AssetZero, ""),
            ),
        ] {
            if let Some(why) = mismatch(done(transfers.create(params).await), want) {
                failures.push(format!("default {default:?} create {name}: {why}"));
            }
        }
        let batch = |legs: Vec<InternalTransferBatchLeg>| BatchCreateInternalTransfersParams {
            legs,
            idempotency_key: "batch-key".into(),
        };
        for (name, params, want) in [
            ("alone", batch(vec![leg(), leg()]), &leg0),
            (
                "and leg 1 amount 0",
                batch(vec![leg(), leg_with(&[Mistake::AmountZero])]),
                &leg0,
            ),
            (
                "and leg 1 asset_id 0",
                batch(vec![leg(), leg_with(&[Mistake::AssetZero])]),
                &mistake_want(Mistake::AssetZero, "legs[1]"),
            ),
        ] {
            if let Some(why) = mismatch(done(transfers.batch_create(params).await), want) {
                failures.push(format!("default {default:?} batch_create {name}: {why}"));
            }
        }
        sent.extend(seen.lock().unwrap().iter().cloned());
    }
    report(failures, &Arc::new(Mutex::new(sent)));
}

#[tokio::test]
async fn a_batch_transfer_mistake_is_refused_as_the_api_answers_it() {
    let (client, seen, _http) = client(None).await;
    let transfers = &client.internal_transfers;
    let mut failures = Vec::new();
    let batch =
        |legs: Vec<InternalTransferBatchLeg>, key: &str| BatchCreateInternalTransfersParams {
            legs,
            idempotency_key: key.to_owned(),
        };
    // Each leg mistake, on leg 1 of two.
    for &mistake in SINGLE {
        let params = batch(vec![leg(), leg_with(&[mistake])], "batch-key");
        if let Some(why) = mismatch(
            done(transfers.batch_create(params).await),
            &mistake_want(mistake, "legs[1]"),
        ) {
            failures.push(format!("leg 1 {mistake:?}: {why}"));
        }
    }
    for &(a, b, first) in PAIRS {
        let params = batch(vec![leg(), leg_with(&[a, b])], "batch-key");
        if let Some(why) = mismatch(
            done(transfers.batch_create(params).await),
            &mistake_want(first, "legs[1]"),
        ) {
            failures.push(format!("leg 1 {a:?} and {b:?}: {why}"));
        }
    }
    let many = |mistakes: &[Mistake]| {
        let mut legs = vec![leg(); 501];
        legs[3] = leg_with(mistakes);
        legs
    };
    let legs_count = |n: usize| format!("{BATCH} takes 1 to 500 legs, not {n}");
    let key_empty = schema(
        format!("{BATCH} idempotency_key is required"),
        "idempotency_key",
        "string.min_len",
    );
    let key_blank = handler(
        INVALID_REQUEST,
        format!("{BATCH} idempotency_key must not be blank"),
    );
    let rows: Vec<(&str, BatchCreateInternalTransfersParams, Want)> = vec![
        (
            "no legs",
            batch(Vec::new(), "batch-key"),
            schema(legs_count(0), "legs", "repeated.min_items"),
        ),
        (
            "501 legs",
            batch(vec![leg(); 501], "batch-key"),
            handler(INVALID_REQUEST, legs_count(501)),
        ),
        ("empty key", batch(vec![leg()], ""), key_empty),
        (
            "key of 129 characters",
            batch(vec![leg()], &long_key()),
            schema(
                format!("{BATCH} idempotency_key is 129 characters; at most 128 are allowed"),
                "idempotency_key",
                "string.max_len",
            ),
        ),
        ("blank key", batch(vec![leg()], "  "), key_blank),
        // The legs (field 1) come before the key (field 2).
        (
            "no legs and empty key",
            batch(Vec::new(), ""),
            schema(legs_count(0), "legs", "repeated.min_items"),
        ),
        (
            "leg 0 asset_id 0 and empty key",
            batch(vec![leg_with(&[Mistake::AssetZero])], ""),
            mistake_want(Mistake::AssetZero, "legs[0]"),
        ),
        (
            "leg 0 amount in another domain and empty key",
            batch(vec![leg_with(&[Mistake::AmountOtherDomain])], ""),
            mistake_want(Mistake::AmountOtherDomain, "legs[0]"),
        ),
        // The schema, leg by leg, before any handler check.
        (
            "leg 0 amount 0 and leg 1 asset_id 0",
            batch(
                vec![
                    leg_with(&[Mistake::AmountZero]),
                    leg_with(&[Mistake::AssetZero]),
                ],
                "batch-key",
            ),
            mistake_want(Mistake::AssetZero, "legs[1]"),
        ),
        (
            "leg 0 sub-account 0 and leg 1 no destination",
            batch(
                vec![
                    leg_with(&[Mistake::SubZero]),
                    leg_with(&[Mistake::NoDestination]),
                ],
                "batch-key",
            ),
            mistake_want(Mistake::NoDestination, "legs[1]"),
        ),
        (
            "leg 0 asset_id 0 and leg 1 no destination",
            batch(
                vec![
                    leg_with(&[Mistake::AssetZero]),
                    leg_with(&[Mistake::NoDestination]),
                ],
                "batch-key",
            ),
            mistake_want(Mistake::AssetZero, "legs[0]"),
        ),
        // The handler: a blank key, too many legs, every leg's sub-account,
        // then each leg's amount and destination ID.
        (
            "blank key and leg 0 amount 0",
            batch(vec![leg_with(&[Mistake::AmountZero])], "  "),
            handler(
                INVALID_REQUEST,
                format!("{BATCH} idempotency_key must not be blank"),
            ),
        ),
        (
            "blank key and leg 0 sub-account 0",
            batch(vec![leg_with(&[Mistake::SubZero])], "  "),
            handler(
                INVALID_REQUEST,
                format!("{BATCH} idempotency_key must not be blank"),
            ),
        ),
        (
            "leg 0 amount 0 and leg 1 sub-account 0",
            batch(
                vec![
                    leg_with(&[Mistake::AmountZero]),
                    leg_with(&[Mistake::SubZero]),
                ],
                "batch-key",
            ),
            mistake_want(Mistake::SubZero, "legs[1]"),
        ),
        (
            "leg 0 destination ID malformed and leg 1 amount 0",
            batch(
                vec![
                    leg_with(&[Mistake::DestinationMalformed]),
                    leg_with(&[Mistake::AmountZero]),
                ],
                "batch-key",
            ),
            mistake_want(Mistake::DestinationMalformed, "legs[0]"),
        ),
        (
            "501 legs and empty key",
            batch(vec![leg(); 501], ""),
            schema(
                format!("{BATCH} idempotency_key is required"),
                "idempotency_key",
                "string.min_len",
            ),
        ),
        (
            "501 legs and leg 3 asset_id 0",
            batch(many(&[Mistake::AssetZero]), "batch-key"),
            mistake_want(Mistake::AssetZero, "legs[3]"),
        ),
        (
            "501 legs and leg 3 amount in another domain",
            batch(many(&[Mistake::AmountOtherDomain]), "batch-key"),
            mistake_want(Mistake::AmountOtherDomain, "legs[3]"),
        ),
        (
            "501 legs and blank key",
            batch(vec![leg(); 501], "  "),
            handler(
                INVALID_REQUEST,
                format!("{BATCH} idempotency_key must not be blank"),
            ),
        ),
        (
            "501 legs and leg 3 sub-account 0",
            batch(many(&[Mistake::SubZero]), "batch-key"),
            handler(INVALID_REQUEST, legs_count(501)),
        ),
    ];
    for (name, params, want) in rows {
        if let Some(why) = mismatch(done(transfers.batch_create(params).await), &want) {
            failures.push(format!("{name}: {why}"));
        }
    }
    report(failures, &seen);
}

#[tokio::test]
async fn a_batch_read_or_abandon_mistake_is_refused_as_the_api_answers_it() {
    let (client, seen, _http) = client(None).await;
    let transfers = &client.internal_transfers;
    let mut failures = Vec::new();
    for (request_id, want) in [
        (
            String::new(),
            schema(
                format!("{READ} request_id is required"),
                "",
                "message.oneof",
            ),
        ),
        (
            "1".repeat(40),
            schema(
                format!("{READ} request_id is 40 characters; at most 39 are allowed"),
                "request_id",
                "string.max_len",
            ),
        ),
        (
            "012".into(),
            schema(
                format!(
                    "{READ} request_id \"012\" is not a batch request ID: decimal digits without a leading zero"
                ),
                "request_id",
                "string.pattern",
            ),
        ),
        (
            "12a".into(),
            schema(
                format!(
                    "{READ} request_id \"12a\" is not a batch request ID: decimal digits without a leading zero"
                ),
                "request_id",
                "string.pattern",
            ),
        ),
    ] {
        if let Some(why) = mismatch(done(transfers.get_batch(&request_id).await), &want) {
            failures.push(format!("get_batch {request_id:?}: {why}"));
        }
    }
    let blank_read = handler(
        INVALID_REQUEST,
        format!("{READ} idempotency_key must not be blank"),
    );
    // Legs only make the fingerprint the API compares, so their mistakes
    // are refused uncoded.
    let leg_asset = uncoded(format!("{BATCH} legs[0].asset_id is required"));
    let leg_amount = uncoded(format!("{BATCH} legs[0]: {AMOUNT_NOT_POSITIVE}"));
    for (name, key, legs, want) in [
        (
            "empty key",
            String::new(),
            None,
            schema(
                format!("{READ} idempotency_key is required"),
                "",
                "message.oneof",
            ),
        ),
        (
            "key of 129 characters",
            long_key(),
            None,
            schema(
                format!("{READ} idempotency_key is 129 characters; at most 128 are allowed"),
                "idempotency_key",
                "string.max_len",
            ),
        ),
        ("blank key", "  ".into(), None, blank_read),
        (
            "blank key and a leg's asset_id 0",
            "  ".into(),
            Some(vec![leg_with(&[Mistake::AssetZero])]),
            handler(
                INVALID_REQUEST,
                format!("{READ} idempotency_key must not be blank"),
            ),
        ),
        (
            "a leg's asset_id 0",
            "batch-key".into(),
            Some(vec![leg_with(&[Mistake::AssetZero])]),
            leg_asset,
        ),
        (
            "a leg's amount 0",
            "batch-key".into(),
            Some(vec![leg_with(&[Mistake::AmountZero])]),
            leg_amount,
        ),
        (
            "no legs",
            "batch-key".into(),
            Some(Vec::new()),
            uncoded(format!("{BATCH} takes 1 to 500 legs, not 0")),
        ),
    ] {
        if let Some(why) = mismatch(done(transfers.get_batch_by_key(&key, legs).await), &want) {
            failures.push(format!("get_batch_by_key {name}: {why}"));
        }
    }
    let abandon_empty = || {
        schema(
            format!("{ABANDON} idempotency_key is required"),
            "idempotency_key",
            "string.min_len",
        )
    };
    let abandon_long = || {
        schema(
            format!("{ABANDON} idempotency_key is 129 characters; at most 128 are allowed"),
            "idempotency_key",
            "string.max_len",
        )
    };
    let abandon_blank = || {
        handler(
            INVALID_REQUEST,
            format!("{ABANDON} idempotency_key must not be blank"),
        )
    };
    for (key, want) in [
        (String::new(), abandon_empty()),
        (long_key(), abandon_long()),
        ("  ".to_owned(), abandon_blank()),
    ] {
        if let Some(why) = mismatch(done(transfers.abandon_batch(&key).await), &want) {
            failures.push(format!("abandon_batch {key:?}: {why}"));
        }
    }
    let matching =
        |legs: Vec<InternalTransferBatchLeg>, key: &str| BatchCreateInternalTransfersParams {
            legs,
            idempotency_key: key.to_owned(),
        };
    for (name, params, want) in [
        ("empty key", matching(vec![leg()], ""), abandon_empty()),
        (
            "key of 129 characters",
            matching(vec![leg()], &long_key()),
            abandon_long(),
        ),
        (
            "no legs and empty key",
            matching(Vec::new(), ""),
            abandon_empty(),
        ),
        ("blank key", matching(vec![leg()], "  "), abandon_blank()),
        (
            "no legs and blank key",
            matching(Vec::new(), "  "),
            abandon_blank(),
        ),
        (
            "a leg's asset_id 0 and blank key",
            matching(vec![leg_with(&[Mistake::AssetZero])], "  "),
            abandon_blank(),
        ),
        (
            "a leg's asset_id 0 and empty key",
            matching(vec![leg_with(&[Mistake::AssetZero])], ""),
            abandon_empty(),
        ),
        (
            "a leg's asset_id 0",
            matching(vec![leg_with(&[Mistake::AssetZero])], "batch-key"),
            uncoded(format!("{BATCH} legs[0].asset_id is required")),
        ),
        (
            "a leg's sub-account 0",
            matching(vec![leg_with(&[Mistake::SubZero])], "batch-key"),
            uncoded(format!("{BATCH} legs[0]: {SUB_ZERO}")),
        ),
        (
            "no legs",
            matching(Vec::new(), "batch-key"),
            uncoded(format!("{BATCH} takes 1 to 500 legs, not 0")),
        ),
    ] {
        if let Some(why) = mismatch(done(transfers.abandon_batch_matching(params).await), &want) {
            failures.push(format!("abandon_batch_matching {name}: {why}"));
        }
    }
    report(failures, &seen);
}

/// Control: a `signer_wallet` the contract's pattern takes, in either case
/// of hex digit, is not refused for its wallet. A wallet withdraw is
/// session-only and this SDK holds only an API key, so each one gets past
/// every check of its request and is refused at signing as session-only,
/// with nothing sent; a malformed wallet is refused before that, for its
/// pattern.
#[tokio::test]
async fn a_well_formed_signer_wallet_is_not_refused_for_its_wallet() {
    let requests = Arc::new(Mutex::new(0usize));
    let counted = requests.clone();
    let http = MockHttpServer::spawn(move |_| {
        *counted.lock().unwrap() += 1;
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
    for signer in [
        "0x00000000000000000000000000000000000000a1",
        "0xABCDEF0123456789ABCDEF0123456789ABCDEF01",
        "0xAbCdEf0123456789aBcDeF0123456789AbCdEf01",
    ] {
        let w = Withdraw {
            signer,
            ..withdraw()
        };
        let result = withdraw_call(&client, Via::Wallet, To::Funding, w).await;
        assert!(
            matches!(result, Err(Error::SessionRequired { answer: None, .. })),
            "{signer}: {result:?}"
        );
    }
    let malformed = Withdraw {
        signer: "0x00000000000000000000000000000000000000g1",
        ..withdraw()
    };
    let result = withdraw_call(&client, Via::Wallet, To::Funding, malformed).await;
    assert!(
        matches!(&result, Err(Error::Api { code, .. }) if code == INVALID_REQUEST),
        "{result:?}"
    );
    assert_eq!(*requests.lock().unwrap(), 0, "nothing was sent");
}

/// The source sub-account (the configured default) and the destination
/// account or sub-account of a transfer and of a batch leg are taken as the
/// API writes them, `acc_` and the base58 ID, and sent as their numbers.
#[tokio::test]
async fn transfer_account_ids_take_their_acc_prefix() {
    use buffa::Message as _;
    use polyester::proto::transfer::v1::{
        BatchCreateInternalTransfersRequest, CreateInternalTransferRequest,
        create_internal_transfer_request, internal_transfer_batch_leg,
    };
    let bodies = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
    let seen = bodies.clone();
    let http = MockHttpServer::spawn(move |req| {
        seen.lock()
            .unwrap()
            .push((req.path.clone(), req.body.clone()));
        HttpScript::NotFound
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        default_sub_account_id: Some(format!("acc_{}", format_id(5))),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client");
    let transfers = &client.internal_transfers;
    let _ = transfers
        .create(CreateInternalTransferParams {
            destination_account_id: Some(format!("acc_{}", format_id(9))),
            ..transfer()
        })
        .await;
    let _ = transfers
        .batch_create(BatchCreateInternalTransfersParams {
            legs: vec![
                leg(),
                InternalTransferBatchLeg {
                    destination_account_id: None,
                    destination_subaccount_id: Some(format!("acc_{}", format_id(11))),
                    ..leg()
                },
            ],
            idempotency_key: "batch-key".into(),
        })
        .await;
    let bodies = bodies.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert!(
        bodies[0].0.ends_with("/CreateInternalTransfer"),
        "{}",
        bodies[0].0
    );
    let single = CreateInternalTransferRequest::decode_from_slice(&bodies[0].1).expect("create");
    assert_eq!(single.subaccount_id, 5);
    assert_eq!(
        single.destination,
        Some(create_internal_transfer_request::Destination::DestinationAccountId(9))
    );
    assert!(
        bodies[1].0.ends_with("/BatchCreateInternalTransfers"),
        "{}",
        bodies[1].0
    );
    let batch =
        BatchCreateInternalTransfersRequest::decode_from_slice(&bodies[1].1).expect("batch");
    assert_eq!(batch.legs.len(), 2);
    assert!(batch.legs.iter().all(|leg| leg.subaccount_id == 5));
    assert_eq!(
        batch.legs[0].destination,
        Some(internal_transfer_batch_leg::Destination::DestinationAccountId(9))
    );
    assert_eq!(
        batch.legs[1].destination,
        Some(internal_transfer_batch_leg::Destination::DestinationSubaccountId(11))
    );
}
