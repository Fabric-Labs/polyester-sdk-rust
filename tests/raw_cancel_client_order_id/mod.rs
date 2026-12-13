//! A raw `orders.cancel(CancelOrderRequest)` keyed by client order ID follows
//! the typed helpers' rule: as given, never trimmed, 1 to 36 of `A-Z a-z 0-9 . _ : / -`,
//! and refused before sending otherwise. One ID gives one outcome whichever
//! way the cancel is written.

use super::hardening_support::{HttpScript, MockHttpServer};
use buffa::Message as _;
use polyester::models::SubAccountScope;
use polyester::proto::orders::v1::{CancelOrderRequest, cancel_order_request};
use polyester::{Client, Config, Error};
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

type Sent = Arc<Mutex<Vec<Option<cancel_order_request::Key>>>>;

async fn client() -> (Client, MockHttpServer, Sent) {
    let sent: Sent = Arc::new(Mutex::new(Vec::new()));
    let seen = sent.clone();
    let http = MockHttpServer::spawn(move |req| {
        if req.path == "/orders.v1.OrdersService/CancelOrder" {
            let request =
                CancelOrderRequest::decode_from_slice(&req.body).expect("CancelOrderRequest");
            seen.lock().unwrap().push(request.key);
        }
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
    (client, http, sent)
}

/// What a cancel keyed by `id` did: sent this key, or refused before sending.
async fn outcome(client: &Client, sent: &Sent, raw: bool, id: &str) -> Result<String, String> {
    sent.lock().unwrap().clear();
    let result = if raw {
        client
            .orders
            .cancel(CancelOrderRequest {
                key: Some(cancel_order_request::Key::ClientOrderId(id.to_owned())),
                ..Default::default()
            })
            .await
    } else {
        client
            .orders
            .cancel_by_client_order_id(id, None, SubAccountScope::Default)
            .await
    };
    let sent = sent.lock().unwrap().clone();
    // A local refusal: a validation error, or the contract's code for an
    // invalid client order ID, with no answer behind it.
    let local = |err: &Error| {
        matches!(err, Error::Validation(_))
            || matches!(err, Error::Api { code, answer: None, .. }
                if code == "ERROR_CODE_INVALID_CLIENT_ORDER_ID")
    };
    match (result, sent.as_slice()) {
        (Err(err), []) if local(&err) => Err(format!("{err:?}")),
        (Err(err), _) if local(&err) => panic!("{id:?}: refused ({err}) but sent"),
        (_, [Some(cancel_order_request::Key::ClientOrderId(cid))]) => Ok(cid.clone()),
        (result, sent) => panic!("{id:?}: {result:?}, sent {sent:?}"),
    }
}

#[tokio::test]
async fn raw_cancel_client_order_id_follows_the_typed_rule() {
    let (client, _http, sent) = client().await;
    for id in [
        "cid-1",
        " cid-1",
        "cid-1 ",
        "\tcid-1\n",
        "",
        " ",
        "has space",
        "bad!",
        &"x".repeat(37),
    ] {
        let typed = outcome(&client, &sent, false, id).await;
        let raw = outcome(&client, &sent, true, id).await;
        assert_eq!(
            raw, typed,
            "{id:?}: the raw cancel and the typed helper differ"
        );
    }
    // Never trimmed: a padded ID breaks the rule, as the typed helper says.
    assert!(outcome(&client, &sent, true, " cid-1 ").await.is_err());
    assert_eq!(
        outcome(&client, &sent, true, "cid-1").await,
        Ok("cid-1".to_owned())
    );
}
