//! `catalogs::Manager::floor_quantity_for_symbol` floors a quantity onto a
//! pair's grid: its `base_quantity_scale` and its `step_size` together. The
//! result is never larger than the input and less than one step below it,
//! and every refusal is an uncoded `Error::Validation` naming the field it
//! refuses. The order calls are unchanged: they never round.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use buffa::Message as _;
use polyester::catalogs::Manager;
use polyester::models::{CreateOrderParams, CreateOrderType, CreateSide};
use polyester::proto::orders::v1::order_intent::Sizing;
use polyester::proto::orders::v1::{CreateOrderRequest, CreateOrderResponse};
use polyester::{Client, Config, Error, Quantity, QuantityDomain};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::{Arc, Mutex};

fn pair(symbol: &str, symbol_id: u32, scale: u32, step: Value) -> Value {
    json!({
        "symbol": symbol,
        "symbol_id": symbol_id,
        "base_quantity_scale": scale,
        "step_size": step,
    })
}

fn doge() -> Value {
    pair("DOGE-USDT", 7, 8, json!("0.000001"))
}

fn btc() -> Value {
    pair("BTC-USDT", 1, 8, json!("0.001"))
}

fn catalogs(pairs: &[Value]) -> Manager {
    let catalogs = Manager::new();
    catalogs
        .hydrate_spot_config_json(json!({ "pairs": pairs }))
        .expect("spot config");
    catalogs
}

fn dec(text: &str) -> Decimal {
    Decimal::from_str(text).expect("decimal")
}

/// The refusal's message, after checking it is an uncoded `Error::Validation`.
#[track_caller]
fn refusal(result: polyester::errors::Result<Quantity>) -> String {
    match result {
        Err(Error::Validation(message)) => message,
        other => panic!("expected Error::Validation, got {other:?}"),
    }
}

#[test]
fn doge_floors_to_the_step_finer_than_the_scale_allows() {
    let result = catalogs(&[doge()])
        .floor_quantity_for_symbol("DOGE-USDT", dec("123.45678912"))
        .expect("floor");

    let expected = Quantity::from_scaled(
        12_345_678_900,
        Some(8),
        QuantityDomain::OrderBase,
        Some("DOGE-USDT".into()),
        Some(7),
    )
    .unwrap();
    assert_eq!(result, expected);
    assert_eq!(result.format(None).unwrap(), "123.456789");
}

#[test]
fn a_decimal_string_and_a_quantity_floor_like_a_decimal() {
    let catalogs = catalogs(&[doge()]);
    let floor = |qty: polyester::catalogs::QuantityInput<'_>| {
        catalogs
            .floor_quantity_for_symbol("DOGE-USDT", qty)
            .expect("floor")
            .as_scaled()
    };

    assert_eq!(floor("123.45678912".into()), 12_345_678_900);
    assert_eq!(
        floor((&String::from("123.45678912")).into()),
        12_345_678_900
    );
    assert_eq!(floor((&dec("123.45678912")).into()), 12_345_678_900);
    // A fill's cum_qty, bound to the pair at its scale.
    let filled = Quantity::from_scaled(
        12_345_678_912,
        Some(8),
        QuantityDomain::OrderBase,
        Some("DOGE-USDT".into()),
        Some(7),
    )
    .unwrap();
    assert_eq!(floor((&filled).into()), 12_345_678_900);
    // A Quantity with no scale is in the pair's units, as an order reads it.
    let unscaled =
        Quantity::from_scaled(12_345_678_912, None, QuantityDomain::OrderBase, None, None).unwrap();
    assert_eq!(floor((&unscaled).into()), 12_345_678_900);
    // A Quantity at another scale is read at its own scale.
    let finer = Quantity::from_scaled(
        1_234_567_891_299,
        Some(10),
        QuantityDomain::OrderBase,
        None,
        None,
    )
    .unwrap();
    assert_eq!(floor((&finer).into()), 12_345_678_900);
    // ASCII whitespace around a string is trimmed, as an order's text is.
    assert_eq!(floor(" 123.45678912\t".into()), 12_345_678_900);
}

#[test]
fn more_digits_than_the_scale_are_floored_not_refused() {
    let catalogs = catalogs(&[doge()]);
    let long = format!("123.456789{}", "9".repeat(200));
    assert_eq!(
        catalogs
            .floor_quantity_for_symbol("DOGE-USDT", long.as_str())
            .unwrap()
            .as_scaled(),
        12_345_678_900
    );
    // 28 fractional digits, the most a Decimal holds.
    let decimal = dec("1.2345678912999999999999999999");
    assert_eq!(
        catalogs
            .floor_quantity_for_symbol("DOGE-USDT", decimal)
            .unwrap()
            .as_scaled(),
        123_456_700
    );
}

#[test]
fn scale_zero_is_valid() {
    let catalogs = catalogs(&[pair("WHOLE-USDT", 3, 0, json!("1"))]);

    let result = catalogs
        .floor_quantity_for_symbol("WHOLE-USDT", dec("41.999"))
        .unwrap();
    assert_eq!((result.as_scaled(), result.scale()), (41, Some(0)));
    let result = catalogs
        .floor_quantity_for_symbol("WHOLE-USDT", "7")
        .unwrap();
    assert_eq!((result.as_scaled(), result.scale()), (7, Some(0)));

    let threes = catalogs_with_step(0, json!("3"));
    assert_eq!(
        threes
            .floor_quantity_for_symbol("X-Y", "10.9")
            .unwrap()
            .as_scaled(),
        9
    );
}

fn catalogs_with_step(scale: u32, step: Value) -> Manager {
    catalogs(&[pair("X-Y", 1, scale, step)])
}

#[test]
fn a_step_coarser_than_the_scale_unit() {
    let catalogs = catalogs(&[btc()]);
    let result = catalogs
        .floor_quantity_for_symbol("BTC-USDT", dec("0.12345678"))
        .unwrap();
    assert_eq!(result.as_scaled(), 12_300_000);
    assert_eq!(result.format(None).unwrap(), "0.123");

    let whole_steps = catalogs_with_step(4, json!("5"));
    let result = whole_steps
        .floor_quantity_for_symbol("X-Y", "14.9999")
        .unwrap();
    assert_eq!(result.format(None).unwrap(), "10");
}

#[test]
fn a_step_equal_to_the_scale_unit_only_truncates_to_the_scale() {
    let catalogs = catalogs_with_step(8, json!("0.00000001"));
    let result = catalogs
        .floor_quantity_for_symbol("X-Y", dec("0.123456789"))
        .unwrap();
    assert_eq!(result.as_scaled(), 12_345_678);
}

#[test]
fn a_step_that_is_not_a_power_of_ten() {
    let fives = catalogs(&[pair("DOGE-USDT", 7, 8, json!("0.000005"))]);
    let result = fives
        .floor_quantity_for_symbol("DOGE-USDT", "123.45678912")
        .unwrap();
    assert_eq!(result.format(None).unwrap(), "123.456785");
    assert_eq!(result.as_scaled() % 500, 0);

    let quarters = catalogs_with_step(2, json!("0.25"));
    let floor = |qty: &str| {
        quarters
            .floor_quantity_for_symbol("X-Y", qty)
            .unwrap()
            .format(None)
            .unwrap()
    };
    assert_eq!(floor("7.99"), "7.75");
    assert_eq!(floor("7.75"), "7.75");
    assert_eq!(floor("0.5"), "0.5");
    assert_eq!(floor("0.4999"), "0.25");
    assert!(
        refusal(quarters.floor_quantity_for_symbol("X-Y", "0.24"))
            .contains("qty 0.24 floors to zero on X-Y's step_size 0.25")
    );
}

#[test]
fn a_value_already_on_the_grid_comes_back_unchanged() {
    let catalogs = catalogs(&[doge(), btc()]);
    for (symbol, value) in [
        ("DOGE-USDT", "123.456789"),
        ("BTC-USDT", "2.5"),
        ("BTC-USDT", "0.001"),
    ] {
        let result = catalogs.floor_quantity_for_symbol(symbol, value).unwrap();
        assert_eq!(result.format(None).unwrap(), value);
    }
    // Trailing zeros past the scale are the same value.
    assert_eq!(
        catalogs
            .floor_quantity_for_symbol("DOGE-USDT", "1.0000000000000")
            .unwrap()
            .as_scaled(),
        100_000_000
    );
    // A Quantity already on the grid is returned bound to the pair.
    let on_grid = Quantity::from_scaled(
        12_345_678_900,
        Some(8),
        QuantityDomain::OrderBase,
        None,
        None,
    )
    .unwrap();
    let result = catalogs
        .floor_quantity_for_symbol("DOGE-USDT", &on_grid)
        .unwrap();
    assert_eq!(result.as_scaled(), 12_345_678_900);
    assert_eq!(
        (result.symbol(), result.symbol_id()),
        (Some("DOGE-USDT"), Some(7))
    );
}

#[test]
fn a_step_written_with_trailing_zeros_or_camel_case_is_read() {
    let catalogs = Manager::new();
    catalogs
        .hydrate_spot_config_json(json!({
            "pairs": [{
                "symbol": "DOGE-USDT",
                "symbolId": 7,
                "baseQuantityScale": 8,
                "stepSize": "0.0000010",
            }]
        }))
        .unwrap();
    assert_eq!(
        catalogs
            .floor_quantity_for_symbol("DOGE-USDT", "1.0000019")
            .unwrap()
            .as_scaled(),
        100_000_100
    );
    // A padded symbol names the pair, as an order's does.
    assert_eq!(
        catalogs
            .floor_quantity_for_symbol(" DOGE-USDT ", "1")
            .unwrap()
            .symbol(),
        Some("DOGE-USDT")
    );
}

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// A client on a mock server that records each create's base quantity.
async fn order_client() -> (Client, Arc<Mutex<Vec<i64>>>, MockHttpServer) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = sent.clone();
    let http = MockHttpServer::spawn(move |req| {
        if !req.path.ends_with("/CreateOrder") {
            return HttpScript::NotFound;
        }
        let request = CreateOrderRequest::decode_from_slice(&req.body).unwrap();
        let qty = match request.order.as_option().and_then(|o| o.sizing.clone()) {
            Some(Sizing::BaseQtyScaled(qty)) => qty,
            other => panic!("expected a base quantity, got {other:?}"),
        };
        seen.lock().unwrap().push(qty);
        connect_proto_ok(&CreateOrderResponse {
            order_id: 7,
            ..Default::default()
        })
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
    (client, sent, http)
}

fn market_sell(symbol: &str, qty: Quantity) -> CreateOrderParams {
    let mut params = CreateOrderParams::new(symbol, CreateSide::Sell, CreateOrderType::Market);
    params.quantity = Some(qty);
    params
}

#[tokio::test]
async fn an_order_takes_the_floored_quantity_as_is_and_another_pair_refuses_it() {
    let (client, sent, _http) = order_client().await;
    // Before the catalogs load, the helper refuses and says what to await.
    let message = refusal(client.catalogs.floor_quantity_for_symbol("DOGE-USDT", "1"));
    assert!(message.contains("spot catalog is not loaded"), "{message}");
    assert!(message.contains("wait_for_catalogs"), "{message}");
    client
        .catalogs
        .hydrate_spot_config_json(json!({ "pairs": [doge(), btc()] }))
        .unwrap();

    let qty = client
        .catalogs
        .floor_quantity_for_symbol("DOGE-USDT", "123.45678912")
        .unwrap();
    client
        .orders
        .create(market_sell("DOGE-USDT", qty.clone()))
        .await
        .expect("create with the floored quantity");
    assert_eq!(*sent.lock().unwrap(), vec![12_345_678_900]);

    let error = client
        .orders
        .create(market_sell("BTC-USDT", qty))
        .await
        .expect_err("another pair refuses the quantity");
    let Error::Validation(message) = error else {
        panic!("expected Error::Validation, got {error:?}");
    };
    assert!(message.contains("quantity symbol mismatch"), "{message}");
    assert_eq!(sent.lock().unwrap().len(), 1, "nothing more was sent");
}

#[tokio::test]
async fn order_calls_still_never_round() {
    let (client, sent, _http) = order_client().await;
    client
        .catalogs
        .hydrate_spot_config_json(json!({ "pairs": [doge()] }))
        .unwrap();

    // More decimals than the scale is refused where the quantity is built.
    assert!(Quantity::from_decimal_str("123.456789123", 8, None, None).is_err());
    // Off the step but within the scale: sent as given, for the server to refuse.
    let off_step = Quantity::from_decimal_str("123.45678912", 8, None, None).unwrap();
    client
        .orders
        .create(market_sell("DOGE-USDT", off_step))
        .await
        .expect("create");
    assert_eq!(*sent.lock().unwrap(), vec![12_345_678_912]);
}

#[test]
fn a_quantity_bound_to_another_pair_or_a_quote_amount_is_refused() {
    let catalogs = catalogs(&[doge(), btc()]);
    let btc_qty = Quantity::from_scaled(
        100_000_000,
        Some(8),
        QuantityDomain::OrderBase,
        Some("BTC-USDT".into()),
        Some(1),
    )
    .unwrap();
    let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", &btc_qty));
    assert!(message.contains("quantity symbol mismatch"), "{message}");

    let other_id = Quantity::from_scaled(
        100_000_000,
        Some(8),
        QuantityDomain::OrderBase,
        None,
        Some(1),
    )
    .unwrap();
    let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", &other_id));
    assert!(message.contains("quantity symbol_id mismatch"), "{message}");

    let quote = Quantity::from_quote_scaled(1_000_000, 6, None, None).unwrap();
    let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", &quote));
    assert!(message.contains("quantity domain mismatch"), "{message}");
}

#[test]
fn a_result_of_zero_is_refused() {
    let catalogs = catalogs(&[doge()]);
    let below_one_step =
        Quantity::from_scaled(99, Some(8), QuantityDomain::OrderBase, None, None).unwrap();
    let cases: [(polyester::catalogs::QuantityInput<'_>, &str); 7] = [
        (
            dec("0.00000099").into(),
            "qty 0.00000099 floors to zero on DOGE-USDT's step_size 0.000001",
        ),
        (
            "0.000000009".into(),
            "qty 0.000000009 floors to zero on DOGE-USDT's step_size 0.000001",
        ),
        (
            Decimal::ZERO.into(),
            "qty 0 floors to zero on DOGE-USDT's step_size 0.000001",
        ),
        (
            dec("-0").into(),
            "qty 0 floors to zero on DOGE-USDT's step_size 0.000001",
        ),
        (
            "-0.000".into(),
            "qty 0 floors to zero on DOGE-USDT's step_size 0.000001",
        ),
        (
            "0".into(),
            "qty 0 floors to zero on DOGE-USDT's step_size 0.000001",
        ),
        ((&below_one_step).into(), "qty 0.00000099 floors to zero"),
    ];
    for (qty, expected) in cases {
        let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", qty));
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn an_invalid_input_is_refused() {
    let catalogs = catalogs(&[doge()]);
    let huge = "9".repeat(5000);
    let cases: Vec<(polyester::catalogs::QuantityInput<'_>, &str)> = vec![
        (dec("-1").into(), "qty must be non-negative"),
        (dec("-0.000001").into(), "qty must be non-negative"),
        ("-1".into(), "qty must be non-negative"),
        ("-0.0000001".into(), "qty must be non-negative"),
        ("1e3".into(), "qty must be a valid decimal string"),
        ("1_000".into(), "qty must be a valid decimal string"),
        ("".into(), "qty must be a valid decimal string"),
        ("   ".into(), "qty must be a valid decimal string"),
        ("١".into(), "qty must be a valid decimal string"),
        ("\u{a0}1".into(), "qty must be a valid decimal string"),
        ("+1".into(), "qty must be a valid decimal string"),
        ("--1".into(), "qty must be a valid decimal string"),
        ("- 1".into(), "qty must be a valid decimal string"),
        (".5".into(), "qty must be a valid decimal string"),
        ("1.".into(), "qty must be a valid decimal string"),
        ("1.2.3".into(), "qty must be a valid decimal string"),
        ("NaN".into(), "qty must be a valid decimal string"),
        ("92233720368.54775808".into(), "qty exceeds int64 range"),
        (huge.as_str().into(), "qty exceeds int64 range"),
        (Decimal::MAX.into(), "qty exceeds int64 range"),
    ];
    for (qty, expected) in cases {
        let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", qty));
        assert!(message.contains(expected), "{expected}: {message}");
    }
}

#[test]
fn the_largest_int64_quantity_floors() {
    let catalogs = catalogs_with_step(8, json!("0.00000001"));
    let result = catalogs
        .floor_quantity_for_symbol("X-Y", "92233720368.54775807")
        .unwrap();
    assert_eq!(result.as_scaled(), i64::MAX);
    let at_max =
        Quantity::from_scaled(i64::MAX, Some(8), QuantityDomain::OrderBase, None, None).unwrap();
    assert_eq!(
        catalogs
            .floor_quantity_for_symbol("X-Y", &at_max)
            .unwrap()
            .as_scaled(),
        i64::MAX
    );
    // One scale unit further is out of range even with digits to drop.
    let message = refusal(catalogs.floor_quantity_for_symbol("X-Y", "92233720368.547758081"));
    assert!(message.contains("qty exceeds int64 range"), "{message}");
}

#[test]
fn an_unknown_or_blank_symbol_is_refused() {
    let catalogs = catalogs(&[doge()]);
    let message = refusal(catalogs.floor_quantity_for_symbol("SHIB-USDT", "1"));
    assert!(
        message.contains("symbol \"SHIB-USDT\" is not in the loaded spot catalog"),
        "{message}"
    );
    let message = refusal(catalogs.floor_quantity_for_symbol("  ", "1"));
    assert!(message.contains("symbol must be non-empty"), "{message}");
}

#[test]
fn no_loaded_catalog_is_refused() {
    let message = refusal(Manager::new().floor_quantity_for_symbol("DOGE-USDT", "1"));
    assert!(message.contains("spot catalog is not loaded"), "{message}");
    assert!(message.contains("wait_for_catalogs"), "{message}");
}

#[test]
fn a_pair_without_a_scale_leaves_the_catalog_unloaded() {
    // Hydration refuses a pair without base_quantity_scale, so the helper
    // never reads one: it refuses as for an unloaded catalog.
    let catalogs = Manager::new();
    let error = catalogs
        .hydrate_spot_config_json(json!({
            "pairs": [{"symbol": "DOGE-USDT", "symbol_id": 7, "step_size": "0.000001"}]
        }))
        .expect_err("a pair without a scale");
    assert!(error.to_string().contains("base_quantity_scale"), "{error}");
    let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", "1"));
    assert!(message.contains("spot catalog is not loaded"), "{message}");
}

#[test]
fn a_missing_step_is_refused() {
    let absent = catalogs(&[json!({
        "symbol": "DOGE-USDT",
        "symbol_id": 7,
        "base_quantity_scale": 8,
    })]);
    let both_null = catalogs(&[json!({
        "symbol": "DOGE-USDT",
        "symbol_id": 7,
        "base_quantity_scale": 8,
        "step_size": null,
        "stepSize": null,
    })]);
    for catalogs in [
        absent,
        both_null,
        catalogs(&[pair("DOGE-USDT", 7, 8, Value::Null)]),
        catalogs(&[pair("DOGE-USDT", 7, 8, json!(""))]),
    ] {
        let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", "1"));
        assert!(
            message.contains("catalog step_size for \"DOGE-USDT\" is missing"),
            "{message}"
        );
    }
}

#[test]
fn a_null_step_size_falls_back_to_step_size_in_camel_case() {
    // As the Go and Python SDKs read it: a null `step_size` is absent.
    let fallback = catalogs(&[json!({
        "symbol": "X-Y",
        "symbol_id": 1,
        "base_quantity_scale": 2,
        "step_size": null,
        "stepSize": "0.25",
    })]);
    let result = fallback.floor_quantity_for_symbol("X-Y", "7.99").unwrap();
    assert_eq!(result.format(None).unwrap(), "7.75");

    // A `step_size` that is set wins, even an empty one.
    let empty_snake = catalogs(&[json!({
        "symbol": "X-Y",
        "symbol_id": 1,
        "base_quantity_scale": 2,
        "step_size": "",
        "stepSize": "0.25",
    })]);
    let message = refusal(empty_snake.floor_quantity_for_symbol("X-Y", "7.99"));
    assert!(
        message.contains("catalog step_size for \"X-Y\" is missing"),
        "{message}"
    );
}

#[test]
fn a_step_of_zero_or_less_is_refused() {
    for step in [
        json!("0"),
        json!("0.000"),
        json!("-0.000001"),
        json!(0),
        json!(-1),
    ] {
        let catalogs = catalogs(&[pair("DOGE-USDT", 7, 8, step.clone())]);
        let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", "1"));
        assert!(
            message.contains("catalog step_size for \"DOGE-USDT\" must be positive"),
            "{step}: {message}"
        );
    }
}

#[test]
fn a_step_that_is_not_a_decimal_is_refused() {
    for step in [
        json!("abc"),
        json!("NaN"),
        json!("Infinity"),
        json!("1e-6"),
        json!(" 0.000001"),
        json!(0.5),
        json!(true),
        json!([1]),
        json!({"value": "1"}),
    ] {
        let catalogs = catalogs(&[pair("DOGE-USDT", 7, 8, step.clone())]);
        let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", "1"));
        assert!(
            message
                .contains("catalog step_size for \"DOGE-USDT\" must be a positive decimal string"),
            "{step}: {message}"
        );
    }
}

#[test]
fn a_step_finer_than_the_scale_unit_is_refused() {
    for (scale, step) in [
        (8, "0.000000001"),
        (8, "0.0000000015"),
        (0, "0.5"),
        (0, "1.5"),
    ] {
        let catalogs = catalogs(&[pair("DOGE-USDT", 7, scale, json!(step))]);
        let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", "1"));
        assert!(
            message.contains(&format!(
                "catalog step_size {step} for \"DOGE-USDT\" is not a whole number of base_quantity_scale {scale} units"
            )),
            "{message}"
        );
    }
}

#[test]
fn a_step_larger_than_any_quantity_floors_to_zero() {
    let step = format!("1{}", "0".repeat(30));
    let catalogs = catalogs_with_step(8, json!(step));
    let message = refusal(catalogs.floor_quantity_for_symbol("X-Y", "92233720368.54775807"));
    assert!(message.contains("floors to zero"), "{message}");
}

/// A value with this many fraction digits is past the widest padding a
/// format string takes (65,535), so a message must not pad with one.
const LONG_FRACTION: usize = 70_000;

#[test]
fn a_qty_with_a_very_long_fraction_floors_to_zero_with_a_shortened_message() {
    let catalogs = catalogs(&[doge()]);
    let qty = format!("0.{}1", "0".repeat(LONG_FRACTION));
    let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", qty.as_str()));
    let shown = format!("0.{}", "0".repeat(62));
    assert!(
        message.contains(&format!(
            "qty {shown}... ({} characters) floors to zero on DOGE-USDT's step_size 0.000001",
            LONG_FRACTION + 3
        )),
        "{}",
        &message[..message.len().min(300)]
    );
    assert!(message.len() < 300, "the message stays short");
}

#[test]
fn a_step_with_a_very_long_fraction_is_refused_with_a_shortened_message() {
    let step = format!("0.{}1", "0".repeat(LONG_FRACTION));
    let catalogs = catalogs(&[pair("DOGE-USDT", 7, 8, json!(step))]);
    let message = refusal(catalogs.floor_quantity_for_symbol("DOGE-USDT", "1"));
    let shown = format!("0.{}", "0".repeat(62));
    assert!(
        message.contains(&format!(
            "catalog step_size {shown}... ({} characters) for \"DOGE-USDT\" is not a whole \
             number of base_quantity_scale 8 units",
            LONG_FRACTION + 3
        )),
        "{}",
        &message[..message.len().min(300)]
    );
    assert!(message.len() < 300, "the message stays short");
}

#[test]
fn flooring_only_reads_the_catalog() {
    let catalogs = catalogs(&[doge()]);
    let before = (
        catalogs.base_quantity_scale_for_symbol("DOGE-USDT"),
        catalogs.symbol_id_for_symbol("DOGE-USDT"),
        catalogs.pair_order_limits_for_symbol("DOGE-USDT"),
    );
    catalogs
        .floor_quantity_for_symbol("DOGE-USDT", "123.45678912")
        .unwrap();
    let _ = catalogs.floor_quantity_for_symbol("DOGE-USDT", "-1");
    let after = (
        catalogs.base_quantity_scale_for_symbol("DOGE-USDT"),
        catalogs.symbol_id_for_symbol("DOGE-USDT"),
        catalogs.pair_order_limits_for_symbol("DOGE-USDT"),
    );
    assert_eq!(before, after);
}

/// SplitMix64: a small seeded generator, so a failure replays exactly.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform enough in `low..=high` for a test.
    fn range(&mut self, low: u64, high: u64) -> u64 {
        low + self.next() % (high - low + 1)
    }
}

/// `units / 10^exp` in plain decimal notation.
fn plain(units: u128, exp: u32) -> String {
    let digits = format!("{units:0>width$}", width = exp as usize + 1);
    let (whole, fraction) = digits.split_at(digits.len() - exp as usize);
    if fraction.is_empty() {
        whole.to_owned()
    } else {
        format!("{whole}.{fraction}")
    }
}

#[test]
fn property_the_result_matches_an_exact_integer_reference() {
    let mut rng = SplitMix64(0x5EED);
    let mut floored = 0;
    for case in 0..4000 {
        let scale = rng.range(0, 18) as u32;
        let step_units: u128 = match rng.range(0, 8) {
            0 => 1,
            1 => 2,
            2 => 5,
            3 => 10,
            4 => 25,
            5 => 100,
            6 => 1000,
            7 => 3,
            _ => u128::from(rng.range(1, 1_000_000)),
        };
        let extra = rng.range(0, 10) as u32;
        let raw_units = u128::from(rng.range(0, 1_000_000_000_000_000));
        let input_exp = scale + extra;
        let catalogs = catalogs_with_step(scale, json!(plain(step_units, scale)));

        let text = plain(raw_units, input_exp);
        let decimal = Decimal::from_i128_with_scale(raw_units as i128, input_exp);
        let quantity = Quantity::from_scaled(
            raw_units as i64,
            Some(input_exp),
            QuantityDomain::OrderBase,
            None,
            None,
        )
        .unwrap();
        let input: polyester::catalogs::QuantityInput<'_> = match case % 3 {
            0 => text.as_str().into(),
            1 => decimal.into(),
            _ => (&quantity).into(),
        };

        // The reference: the input in units of 10^-input_exp, floored to
        // whole multiples of the step (step_units * 10^extra of them).
        let unit = 10u128.pow(extra);
        let expected = raw_units / (step_units * unit) * step_units;
        let result = catalogs.floor_quantity_for_symbol("X-Y", input);
        if expected == 0 {
            let message = refusal(result);
            assert!(message.contains("floors to zero"), "{text}: {message}");
            continue;
        }
        let result = result.unwrap_or_else(|e| panic!("{text} on {step_units}@{scale}: {e}"));
        floored += 1;
        let out = result.as_scaled() as u128;
        assert_eq!(
            out, expected,
            "{text} on step {step_units} at scale {scale}"
        );
        assert_eq!(result.scale(), Some(scale));
        assert_eq!(out % step_units, 0, "on the step");
        assert!(out * unit <= raw_units, "never larger than the input");
        assert!(
            raw_units - out * unit < step_units * unit,
            "within one step"
        );
    }
    assert!(floored > 1000, "the cases reach the floor: {floored}");
}
