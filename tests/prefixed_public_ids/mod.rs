//! A public ID the SDK takes or writes as text carries its kind prefix, as
//! REST writes it: `ord_` for an order, `trg_` for a trigger, `exp_` for a
//! statement export, `acc_` for an account. An ID copied from REST is taken
//! as given; a bare base58 ID, another kind's prefix, a leading `1`, zero or
//! an out-of-range value is refused before sending, naming the field and the
//! prefix it takes. The wire still carries the number.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use buffa::Message as _;
use polyester::models::{OrderKey, SubAccountScope};
use polyester::proto::ledger::read::v1::{
    GetStatementExportRequest, GetStatementExportResponse, StatementExport,
};
use polyester::proto::orders::v1::{GetOrderRequest, GetOrderResponse, Order, get_order_request};
use polyester::proto::triggers::v1::{GetTriggerRequest, GetTriggerResponse, Trigger};
use polyester::{Client, Config, Error};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// IDs as REST writes them, and the numbers they name on the wire.
const ORDER: (&str, u64) = ("ord_XpsZERAyJ1Z", 13_279_700_488_083_146_260);
const TRIGGER: (&str, u64) = ("trg_LcyS6x5DzfH", 8_452_474_945_647_567_088);
const EXPORT: (&str, u64) = ("exp_BhF699ubTFx", 4_606_952_652_040_319_771);
const SUB_ACCOUNT: (&str, u64) = ("acc_RAi47sggXAD", 10_411_407_366_224_533_270);

/// What each request named: `(path, ID, sub-account ID)`.
type Sent = Arc<Mutex<Vec<(&'static str, u64, Option<u64>)>>>;

async fn server(default_sub_account_id: Option<&str>) -> (Client, MockHttpServer, Sent) {
    let sent: Sent = Arc::new(Mutex::new(Vec::new()));
    let log = sent.clone();
    let http = MockHttpServer::spawn(move |req| match req.path.as_str() {
        "/orders.v1.OrdersReadService/GetOrder" => {
            let request = GetOrderRequest::decode_from_slice(&req.body).unwrap();
            let Some(get_order_request::Key::OrderId(id)) = request.key else {
                panic!("GetOrder without an order ID: {:?}", request.key);
            };
            log.lock()
                .unwrap()
                .push(("GetOrder", id, request.subaccount_id));
            connect_proto_ok(&GetOrderResponse {
                order: Some(Order {
                    order_id: id,
                    symbol_id: 1,
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            })
        }
        "/triggers.v1.TriggersService/GetTrigger" => {
            let request = GetTriggerRequest::decode_from_slice(&req.body).unwrap();
            log.lock()
                .unwrap()
                .push(("GetTrigger", request.trigger_id, request.subaccount_id));
            connect_proto_ok(&GetTriggerResponse {
                trigger: Some(Trigger {
                    trigger_id: request.trigger_id,
                    subaccount_id: request.subaccount_id.unwrap_or_default(),
                    symbol_id: 1,
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            })
        }
        "/ledger.read.v1.StatementExportService/GetStatementExport" => {
            let request = GetStatementExportRequest::decode_from_slice(&req.body).unwrap();
            log.lock()
                .unwrap()
                .push(("GetStatementExport", request.export_id, None));
            connect_proto_ok(&GetStatementExportResponse {
                export: Some(StatementExport {
                    export_id: request.export_id,
                    subaccount_id: Some(SUB_ACCOUNT.1),
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            })
        }
        _ => HttpScript::NotFound,
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        default_sub_account_id: default_sub_account_id.map(str::to_owned),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .expect("client");
    (client, http, sent)
}

/// IDs copied from REST are taken: the request carries the numbers they
/// name, and the reads write them back with their prefixes.
#[tokio::test]
async fn ids_copied_from_rest_are_taken_and_read_back_with_their_prefix() {
    let (client, _http, sent) = server(Some(SUB_ACCOUNT.0)).await;

    let order = client
        .orders
        .get(OrderKey::OrderId(ORDER.0.into()), SubAccountScope::Default)
        .await
        .expect("an ord_ ID is taken")
        .order
        .expect("the order");
    assert_eq!(order.order_id, ORDER.0);

    let trigger = client
        .triggers
        .get_by_id(TRIGGER.0, SubAccountScope::Default)
        .await
        .expect("a trg_ ID is taken")
        .expect("the trigger");
    assert_eq!(trigger.trigger_id, TRIGGER.0);
    assert_eq!(trigger.subaccount_id, SUB_ACCOUNT.0);

    let export = client
        .statements
        .get_export(EXPORT.0)
        .await
        .expect("an exp_ ID is taken");
    assert_eq!(export.export_id, EXPORT.0);
    assert_eq!(export.subaccount_id.as_deref(), Some(SUB_ACCOUNT.0));

    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            ("GetOrder", ORDER.1, Some(SUB_ACCOUNT.1)),
            ("GetTrigger", TRIGGER.1, Some(SUB_ACCOUNT.1)),
            ("GetStatementExport", EXPORT.1, None),
        ]
    );
}

/// The spellings an ID of `prefix` (as REST writes `id`) is refused in: bare,
/// another kind's prefix, no digits, a leading `1`, zero, out of range, and
/// prefixes in another case or with whitespace.
fn refused_spellings(prefix: &str, id: &str, other: &str) -> Vec<String> {
    let digits = id.strip_prefix(prefix).unwrap().strip_prefix('_').unwrap();
    vec![
        digits.to_owned(),
        format!("{other}_{digits}"),
        format!("{prefix}_"),
        format!("{prefix}_1{digits}"),
        format!("{prefix}_1"),
        format!("{prefix}_jpXCZedGfVR"),
        format!("{}_{digits}", prefix.to_uppercase()),
        format!(" {id}"),
        format!("{id} "),
        format!("{prefix}{digits}"),
    ]
}

fn assert_refused<T: std::fmt::Debug>(
    what: &str,
    input: &str,
    field: &str,
    prefix: &str,
    result: polyester::Result<T>,
) {
    match result {
        Err(Error::Validation(message)) => assert!(
            message.contains(field) && message.contains(&format!("{prefix}_")),
            "{what}({input:?}): the refusal names {field} and {prefix}_: {message}"
        ),
        other => panic!("{what}({input:?}): want Error::Validation, got {other:?}"),
    }
}

/// A bare ID, another kind's ID or a malformed one is refused before
/// sending, naming the field and the prefix it takes.
#[tokio::test]
async fn bare_wrong_kind_and_malformed_ids_are_refused_before_sending() {
    let (client, http, _) = server(None).await;
    for id in refused_spellings("ord", ORDER.0, "trg") {
        let result = client
            .orders
            .get(OrderKey::OrderId(id.clone()), SubAccountScope::Main)
            .await;
        assert_refused("orders.get", &id, "order_id", "ord", result);
    }
    for id in refused_spellings("trg", TRIGGER.0, "ord") {
        let result = client.triggers.get_by_id(&id, SubAccountScope::Main).await;
        assert_refused("triggers.get_by_id", &id, "trigger_id", "trg", result);
    }
    for id in refused_spellings("exp", EXPORT.0, "acc") {
        let result = client.statements.get_export(&id).await;
        assert_refused("statements.get_export", &id, "export_id", "exp", result);
    }
    assert_eq!(http.requests.load(Ordering::SeqCst), 0);
}

/// A configured default sub-account is an account ID as REST writes it: a
/// bare one, or one of another kind, is refused before sending.
#[tokio::test]
async fn a_default_sub_account_without_the_acc_prefix_is_refused() {
    for id in refused_spellings("acc", SUB_ACCOUNT.0, "ord") {
        let (client, http, _) = server(Some(&id)).await;
        let result = client
            .orders
            .get(OrderKey::OrderId(ORDER.0.into()), SubAccountScope::Default)
            .await;
        assert_refused(
            "default_sub_account_id",
            &id,
            "subaccount_id",
            "acc",
            result,
        );
        assert_eq!(http.requests.load(Ordering::SeqCst), 0);
    }
}
