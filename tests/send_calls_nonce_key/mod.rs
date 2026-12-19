//! `send_calls` gives every UserOperation from one account its own nonce.
//!
//! A local mock plays the chain RPC, an EntryPoint that answers
//! `getNonce(sender, key)` with the next sequence of that key, the paymaster
//! and a bundler that stores every operation it is sent. No chain is
//! contacted and the owner key is a throwaway test value.

use super::hardening_support::{HttpScript, MockHttpServer};
use super::send_calls_outcome::{
    OWNER_KEY, hex_bytes, mock_user_operation_hash, quantity, withdraw,
};
use alloy_primitives::U256;
use polyester::Error;
use polyester::chain::{
    POLYESTER_DEVNET_ENVIRONMENT, PolyesterSmartAccount, SendCallsOptions, SendCallsResult,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PARALLEL: usize = 8;

#[derive(Default)]
struct State {
    /// Next sequence of each nonce key, as `EntryPoint.getNonce` answers it.
    sequences: HashMap<U256, u64>,
    /// Nonce keys read, in order.
    keys_read: Vec<U256>,
    /// (key, sequence) of each operation sent, in arrival order.
    sent: Vec<(U256, u64)>,
}

struct Chain {
    state: Arc<Mutex<State>>,
    http: MockHttpServer,
}

impl Chain {
    async fn spawn() -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let chain_id = POLYESTER_DEVNET_ENVIRONMENT.chain_id;
        let http = MockHttpServer::spawn(move |request| {
            let body: Value = serde_json::from_slice(&request.body).expect("json-rpc request");
            let result = handle(&shared, chain_id, &body);
            HttpScript::Json {
                status: 200,
                body: serde_json::to_vec(
                    &json!({"jsonrpc": "2.0", "id": body["id"], "result": result}),
                )
                .unwrap(),
            }
        })
        .await;
        Self { state, http }
    }

    fn account(&self) -> PolyesterSmartAccount {
        let mut environment = POLYESTER_DEVNET_ENVIRONMENT.clone();
        environment.rpc_url = self.http.base_url();
        environment.account_abstraction.bundler_url = self.http.base_url();
        environment.account_abstraction.paymaster_url = self.http.base_url();
        PolyesterSmartAccount::new(OWNER_KEY, Some(environment), 0, Duration::from_secs(10))
            .expect("account")
    }

    fn snapshot(&self) -> (Vec<U256>, Vec<(U256, u64)>) {
        let state = self.state.lock().unwrap();
        (state.keys_read.clone(), state.sent.clone())
    }
}

fn handle(state: &Mutex<State>, chain_id: u64, body: &Value) -> Value {
    let params = &body["params"];
    let mut state = state.lock().unwrap();
    match body["method"].as_str().unwrap_or_default() {
        "eth_getCode" => json!("0x6080"), // deployed
        "eth_call" => {
            let data = hex_bytes(&params[0]["data"]);
            let key = U256::from_be_slice(&data[36..68]);
            state.keys_read.push(key);
            let sequence = state.sequences.get(&key).copied().unwrap_or(0);
            let nonce: U256 = (key << 64) | U256::from(sequence);
            json!(format!("0x{}", hex::encode(nonce.to_be_bytes::<32>())))
        }
        "pimlico_getUserOperationGasPrice" => {
            let tier = json!({"maxFeePerGas": "0x3b9aca00", "maxPriorityFeePerGas": "0x3b9aca00"});
            json!({"slow": tier, "standard": tier, "fast": tier})
        }
        "pm_sponsorUserOperation" => json!({
            "callGasLimit": "0x10000",
            "verificationGasLimit": "0x10000",
            "preVerificationGas": "0x10000",
            "paymasterVerificationGasLimit": "0x10000",
            "paymasterPostOpGasLimit": "0x1",
            "paymaster": "0x2222222222222222222222222222222222222222",
            "paymasterData": "0x",
        }),
        "eth_sendUserOperation" => {
            let nonce = quantity(&params[0]["nonce"]);
            let key: U256 = nonce >> 64;
            let sequence: u64 = (nonce & U256::from(u64::MAX)).to();
            state.sent.push((key, sequence));
            if state.sequences.get(&key).copied().unwrap_or(0) == sequence {
                state.sequences.insert(key, sequence + 1);
            }
            // The bundler names every operation it receives, whether or not
            // the EntryPoint will run it.
            json!(mock_user_operation_hash(
                &params[0],
                params[1].as_str().unwrap(),
                chain_id
            ))
        }
        method => panic!("unexpected JSON-RPC method {method}"),
    }
}

async fn send_hash(account: &PolyesterSmartAccount) -> String {
    match account
        .send_calls(&[withdraw()], false, Duration::ZERO)
        .await
        .expect("send_calls")
    {
        SendCallsResult::Hash(hash) => hash,
        SendCallsResult::Receipt(receipt) => panic!("no wait returned a receipt {receipt:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_sends_from_one_account_get_distinct_nonces() {
    let chain = Chain::spawn().await;
    let account = Arc::new(chain.account());

    let tasks: Vec<_> = (0..PARALLEL)
        .map(|_| {
            let account = account.clone();
            tokio::spawn(async move { send_hash(&account).await })
        })
        .collect();
    let mut hashes = HashSet::new();
    for task in tasks {
        hashes.insert(task.await.expect("send task"));
    }

    let (_, sent) = chain.snapshot();
    assert_eq!(sent.len(), PARALLEL);
    let pairs: HashSet<_> = sent.iter().copied().collect();
    assert_eq!(
        pairs.len(),
        PARALLEL,
        "(key, sequence) pairs sent: {sent:?}"
    );
    assert_eq!(hashes.len(), PARALLEL);
    assert!(sent.iter().all(|(_, sequence)| *sequence == 0), "{sent:?}");
}

#[tokio::test]
async fn get_nonce_without_a_key_takes_the_next_key() {
    let chain = Chain::spawn().await;
    let account = chain.account();

    let first = account.get_nonce(None).await.expect("get_nonce") >> 64;
    let second = account.get_nonce(None).await.expect("get_nonce") >> 64;

    assert!(second > first, "{first} then {second}");
}

#[tokio::test]
async fn nonce_key_is_used_as_given() {
    let chain = Chain::spawn().await;
    let account = chain.account();
    let key = (U256::from(1) << 192) - U256::from(1);
    let options = SendCallsOptions {
        nonce_key: Some(key),
    };

    for _ in 0..2 {
        account
            .send_calls_with_options(&[withdraw()], false, Duration::ZERO, options)
            .await
            .expect("send_calls_with_options");
    }
    send_hash(&account).await;

    let (keys_read, sent) = chain.snapshot();
    assert_eq!(keys_read.len(), 3);
    assert_eq!(&keys_read[..2], &[key, key]);
    assert!(keys_read[2] < U256::from(u128::MAX), "{keys_read:?}");
    // The second send with the same key takes that key's next sequence.
    assert_eq!(sent, vec![(key, 0), (key, 1), (keys_read[2], 0)]);
}

#[tokio::test]
async fn nonce_key_outside_uint192_is_refused_before_anything_is_sent() {
    let chain = Chain::spawn().await;
    let account = chain.account();
    for key in [U256::from(1) << 192, U256::MAX] {
        let error = account
            .send_calls_with_options(
                &[withdraw()],
                false,
                Duration::ZERO,
                SendCallsOptions {
                    nonce_key: Some(key),
                },
            )
            .await
            .expect_err("a key above 2^192-1 is refused");
        assert!(
            matches!(&error, Error::Validation(message) if message == "nonce_key must be a uint192"),
            "{error:?}"
        );
    }
    assert_eq!(chain.snapshot(), (vec![], vec![]));
}
