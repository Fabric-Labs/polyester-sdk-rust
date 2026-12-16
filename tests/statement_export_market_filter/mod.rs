//! Order and trade history statement exports, of every market or of one,
//! through the public service against a local server. A create takes
//! `OrderHistory` or `TradeHistory` and keeps one market of it with `symbol`
//! (a name the loaded catalogs resolve) or `symbol_id`, sent as `symbol_id`.
//! Every read of the export names that market. The public contract's
//! `create_statement_export.history_filters` rule keeps `symbol_id` to these
//! two types, and `asset_id` and `reporting_currency` to the others, so a mix
//! it refuses is refused before sending.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use buffa::Message as _;
use polyester::Error;
use polyester::models::{StatementExportType, SubAccountScope};
use polyester::proto::ledger::read::v1::{
    CreateStatementExportRequest, CreateStatementExportResponse, GetStatementExportResponse,
    ListStatementExportsResponse, StatementExport, StatementExportStatus,
    StatementExportType as ProtoType,
};
use polyester::services::CreateStatementExportOptions;
use polyester::{Client, Config};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

const SERVICE: &str = "/ledger.read.v1.StatementExportService/";
const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";

/// The creates the server saw, and the export it last created.
#[derive(Default)]
struct Seen {
    creates: Vec<CreateStatementExportRequest>,
    export: StatementExport,
}

/// A server that answers a create with the export it describes, its market
/// included, and every read with that export. The client's catalogs list
/// BTC-USDT as symbol 1.
async fn server() -> (Client, Arc<Mutex<Seen>>) {
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let log = seen.clone();
    let http = MockHttpServer::spawn(move |request| {
        let mut seen = log.lock().unwrap();
        match request.path.strip_prefix(SERVICE) {
            Some("CreateStatementExport") => {
                let sent = CreateStatementExportRequest::decode_from_slice(&request.body).unwrap();
                seen.export = StatementExport {
                    export_id: 7,
                    status: StatementExportStatus::STATEMENT_EXPORT_STATUS_QUEUED.into(),
                    r#type: sent.r#type,
                    symbol_id: sent.symbol_id,
                    ..Default::default()
                };
                seen.creates.push(sent);
                connect_proto_ok(&CreateStatementExportResponse {
                    export: seen.export.clone().into(),
                    ..Default::default()
                })
            }
            Some("GetStatementExport") => connect_proto_ok(&GetStatementExportResponse {
                export: seen.export.clone().into(),
                ..Default::default()
            }),
            Some("ListStatementExports") => connect_proto_ok(&ListStatementExportsResponse {
                exports: vec![seen.export.clone()],
                ..Default::default()
            }),
            _ => HttpScript::NotFound,
        }
    })
    .await;
    let client = Client::new(Config {
        api_url: Some(http.base_url()),
        api_key_id: Some("ak_test".into()),
        api_private_key: Some(TEST_KEY.into()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .unwrap();
    client
        .catalogs
        .hydrate_spot_config_json(json!({
            "pairs": [{"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8}]
        }))
        .unwrap();
    // The server lives as long as the test: leak it with the client.
    std::mem::forget(http);
    (client, seen)
}

fn history(export_type: StatementExportType) -> CreateStatementExportOptions {
    let start = UNIX_EPOCH + Duration::from_secs(1_793_491_200);
    CreateStatementExportOptions {
        export_type: Some(export_type),
        start_time: Some(start),
        end_time: Some(start + Duration::from_secs(30 * 86_400)),
        idempotency_key: "history".into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_history_export_keeps_one_market_and_reads_it_back() {
    for (export_type, proto_type, label) in [
        (
            StatementExportType::OrderHistory,
            ProtoType::ORDER_HISTORY,
            "order_history",
        ),
        (
            StatementExportType::TradeHistory,
            ProtoType::TRADE_HISTORY,
            "trade_history",
        ),
    ] {
        assert_eq!(export_type.as_str(), label);
        for (market, symbol, symbol_id, want) in [
            ("symbol", Some(" BTC-USDT "), None, 1),
            ("symbol_id", None, Some(5), 5),
            ("every market", None, None, 0),
        ] {
            let (client, seen) = server().await;
            let mut opts = history(export_type);
            opts.symbol = symbol.map(str::to_owned);
            opts.symbol_id = symbol_id;
            let created = client
                .statements
                .create_export(opts)
                .await
                .unwrap_or_else(|err| panic!("{label} {market}: {err:?}"));
            let got = client
                .statements
                .get_export(&created.export_id)
                .await
                .unwrap();
            let listed = client
                .statements
                .list_exports(SubAccountScope::Main, 0, None)
                .await
                .unwrap();
            let creates = std::mem::take(&mut seen.lock().unwrap().creates);
            let [sent] = creates.as_slice() else {
                panic!("{label} {market}: sent {} creates", creates.len());
            };
            assert_eq!(sent.r#type.as_known(), Some(proto_type), "{label} {market}");
            assert_eq!(sent.symbol_id, want, "{label} {market}");
            for export in [&created, &got, &listed.exports[0]] {
                assert_eq!(export.export_type, label, "{label} {market}");
                assert_eq!(export.symbol_id, want, "{label} {market}");
            }
        }
    }
}

#[tokio::test]
async fn a_market_filter_mix_the_contract_refuses_is_refused_before_sending() {
    let cases: Vec<(&str, CreateStatementExportOptions)> = vec![
        ("symbol on a ledger", {
            let mut opts = history(StatementExportType::Ledger);
            opts.symbol = Some("BTC-USDT".into());
            opts
        }),
        ("symbol_id on an account statement", {
            let mut opts = history(StatementExportType::AccountStatement);
            opts.symbol_id = Some(1);
            opts
        }),
        ("symbol_id on balances", {
            let mut opts = history(StatementExportType::Balances);
            opts.symbol_id = Some(1);
            opts
        }),
        ("asset on order history", {
            let mut opts = history(StatementExportType::OrderHistory);
            opts.asset_id = Some(3);
            opts
        }),
        ("reporting currency on trade history", {
            let mut opts = history(StatementExportType::TradeHistory);
            opts.reporting_currency = Some("USD".into());
            opts
        }),
        ("unknown symbol", {
            let mut opts = history(StatementExportType::TradeHistory);
            opts.symbol = Some("DOGE-USDT".into());
            opts
        }),
        ("symbol_id 0, which every optional market filter refuses", {
            let mut opts = history(StatementExportType::OrderHistory);
            opts.symbol_id = Some(0);
            opts
        }),
        ("symbol and symbol_id", {
            let mut opts = history(StatementExportType::OrderHistory);
            opts.symbol = Some("BTC-USDT".into());
            opts.symbol_id = Some(1);
            opts
        }),
    ];
    for (name, opts) in cases {
        let (client, seen) = server().await;
        let err = client.statements.create_export(opts).await.expect_err(name);
        assert!(matches!(err, Error::Validation(_)), "{name}: {err}");
        assert!(seen.lock().unwrap().creates.is_empty(), "{name}: sent");
    }
}
