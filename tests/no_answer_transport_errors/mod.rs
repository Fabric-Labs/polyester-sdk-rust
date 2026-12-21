//! A call that gets no complete HTTP answer fails with `Error::Transport`.
//!
//! `Error::Server` is for an HTTP error answer only: a connection refused, a
//! request the server drops without answering, or a success answer whose body
//! is cut short, is no answer at all. Each case goes through a public read and
//! a public create against a raw local socket.

use super::hardening_support::pid;
use polyester::models::{
    BatchCreateInternalTransfersParams, CreateOrderParams, CreateOrderType, CreateSide,
    CreateTimeInForce, InternalTransferBatchLeg, SubAccountScope,
};
use polyester::public_id::IdKind;
use polyester::{AssetAmount, Client, Config, Error, Price, Quantity, QuantityDomain};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";

#[derive(Clone, Copy)]
enum Answer {
    /// Nothing listens: the connection is refused.
    Refused,
    /// The request is read, then the connection closed without an answer.
    Dropped,
    /// A success answer whose body stops short of its length.
    CutShort,
    /// An HTTP 503 with an empty body.
    Unavailable,
}

/// A local base URL that answers every request as `answer` says.
async fn serve(answer: Answer) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    if matches!(answer, Answer::Refused) {
        drop(listener);
        return base;
    }
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                // Read the request's head and its body, as far as it came.
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    request.extend_from_slice(&buf[..n]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if request.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let reply: &[u8] = match answer {
                    Answer::Refused | Answer::Dropped => b"",
                    Answer::CutShort => {
                        b"HTTP/1.1 200 OK\r\ncontent-type: application/proto\r\ncontent-length: 100\r\n\r\n\x0a"
                    }
                    Answer::Unavailable => {
                        b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    }
                };
                let _ = socket.write_all(reply).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    base
}

async fn fail(answer: Answer, op: &str) -> Error {
    let client = Client::new(Config {
        api_url: Some(serve(answer).await),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client");
    client
        .catalogs
        .hydrate_spot_config_json(
            json!({"pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8}]}),
        )
        .expect("catalog");
    if op == "batch" {
        // A transfer batch keeps every answered failure an unknown outcome;
        // one with no answer stays a transport error.
        return client
            .internal_transfers
            .batch_create(BatchCreateInternalTransfersParams {
                legs: vec![InternalTransferBatchLeg {
                    asset_id: 1,
                    quantity: AssetAmount::from_decimal_str(
                        "1",
                        18,
                        QuantityDomain::LedgerE18,
                        Some(1),
                    )
                    .expect("amount"),
                    quantity_scale: None,
                    subaccount_id: SubAccountScope::Main,
                    destination_account_id: None,
                    destination_subaccount_id: None,
                    destination_smart_account_address: Some(
                        "0x2222222222222222222222222222222222222222".into(),
                    ),
                }],
                idempotency_key: "batch-1".into(),
            })
            .await
            .expect_err("no answer");
    }
    if op == "read" {
        client
            .triggers
            .get_by_id(&pid(IdKind::Trigger, 9), SubAccountScope::Default)
            .await
            .expect_err("no answer")
    } else {
        let mut params =
            CreateOrderParams::new("BTC-USDT", CreateSide::Buy, CreateOrderType::Limit);
        params.quantity = Some(
            Quantity::from_scaled(
                1,
                Some(8),
                QuantityDomain::OrderBase,
                Some("BTC-USDT".into()),
                Some(1),
            )
            .expect("quantity"),
        );
        params.price = Some(Price::from_ticks(1, Some("BTC-USDT".into())).expect("price"));
        params.time_in_force = Some(CreateTimeInForce::Gtc);
        client.orders.create(params).await.expect_err("no answer")
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_complete_answer_is_a_transport_error() {
    for (name, answer) in [
        ("refused", Answer::Refused),
        ("dropped", Answer::Dropped),
        ("cut short", Answer::CutShort),
    ] {
        for op in ["read", "write", "batch"] {
            let err = fail(answer, op).await;
            assert!(
                matches!(err, Error::Transport { answer: None, .. }),
                "{name} {op}: {err:?}"
            );
            assert!(!err.is_retryable(), "{name} {op}: {err:?}");
            assert!(err.mutation_outcome_unknown(), "{name} {op}: {err:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_http_error_answer_stays_a_server_error() {
    for op in ["read", "write"] {
        let err = fail(Answer::Unavailable, op).await;
        assert!(matches!(err, Error::Server { .. }), "{op}: {err:?}");
        assert_eq!(err.answer().map(|a| a.status), Some(503), "{op}: {err:?}");
    }
}
