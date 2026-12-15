//! Statement exports as XLSX through the public service against a local
//! server. The contract offers XLSX, one worksheet with every CSV field stored
//! as text, for every export type: a create asks for it, valued or not, and
//! every read of such an export names its format `xlsx`.

use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok, pid};
use buffa::Message as _;
use polyester::models::{StatementExportFormat, StatementExportType, SubAccountScope};
use polyester::proto::ledger::read::v1::{
    CancelStatementExportResponse, CreateStatementExportRequest, CreateStatementExportResponse,
    GetStatementExportResponse, ListStatementExportsResponse, StatementExport,
    StatementExportFormat as ProtoFormat, StatementExportStatus, StatementExportType as ProtoType,
};
use polyester::public_id::IdKind;
use polyester::services::CreateStatementExportOptions;
use polyester::{Client, Config};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

const SERVICE: &str = "/ledger.read.v1.StatementExportService/";
const TEST_KEY: &str = "0101010101010101010101010101010101010101010101010101010101010101";
const EXPORT_ID: u64 = 7;

/// The bodies of the creates the server saw.
type Creates = Arc<Mutex<Vec<Vec<u8>>>>;

fn xlsx_export(export_type: ProtoType) -> StatementExport {
    StatementExport {
        export_id: EXPORT_ID,
        status: StatementExportStatus::STATEMENT_EXPORT_STATUS_QUEUED.into(),
        r#type: export_type.into(),
        format: ProtoFormat::XLSX.into(),
        ..Default::default()
    }
}

/// A server that answers every statement export call with an XLSX export of
/// `export_type`, recording each create.
async fn server(export_type: ProtoType) -> (Client, Creates) {
    let creates: Creates = Arc::default();
    let log = creates.clone();
    let http = MockHttpServer::spawn(move |request| {
        let export = xlsx_export(export_type);
        match request.path.strip_prefix(SERVICE) {
            Some("CreateStatementExport") => {
                log.lock().unwrap().push(request.body.clone());
                connect_proto_ok(&CreateStatementExportResponse {
                    export: export.into(),
                    ..Default::default()
                })
            }
            Some("GetStatementExport") => connect_proto_ok(&GetStatementExportResponse {
                export: export.into(),
                ..Default::default()
            }),
            Some("CancelStatementExport") => connect_proto_ok(&CancelStatementExportResponse {
                export: StatementExport {
                    status: StatementExportStatus::STATEMENT_EXPORT_STATUS_CANCELED.into(),
                    ..export
                }
                .into(),
                ..Default::default()
            }),
            Some("ListStatementExports") => connect_proto_ok(&ListStatementExportsResponse {
                exports: vec![export],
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
    // The server lives as long as the test: leak it with the client.
    std::mem::forget(http);
    (client, creates)
}

#[tokio::test]
async fn an_xlsx_export_of_every_type_is_sent_and_read_back() {
    let start = UNIX_EPOCH + Duration::from_secs(1_767_225_600);
    for (export_type, proto_type, label) in [
        (
            StatementExportType::AccountStatement,
            ProtoType::ACCOUNT_STATEMENT,
            "account_statement",
        ),
        (StatementExportType::Ledger, ProtoType::LEDGER, "ledger"),
        (
            StatementExportType::Balances,
            ProtoType::BALANCES,
            "balances",
        ),
    ] {
        for currency in [None, Some("USD")] {
            let (client, creates) = server(proto_type).await;
            let created = client
                .statements
                .create_export(CreateStatementExportOptions {
                    export_type: Some(export_type),
                    start_time: Some(start),
                    end_time: Some(start + Duration::from_secs(86_400)),
                    idempotency_key: "xlsx".into(),
                    reporting_currency: currency.map(str::to_owned),
                    format: Some(StatementExportFormat::Xlsx),
                    ..Default::default()
                })
                .await
                .unwrap_or_else(|err| panic!("{label} {currency:?}: {err:?}"));
            let bodies = std::mem::take(&mut *creates.lock().unwrap());
            let [body] = bodies.as_slice() else {
                panic!("{label} {currency:?}: sent {} creates", bodies.len());
            };
            let sent = CreateStatementExportRequest::decode_from_slice(body).unwrap();
            assert_eq!(sent.format.as_known(), Some(ProtoFormat::XLSX), "{label}");
            assert_eq!(sent.r#type.as_known(), Some(proto_type), "{label}");
            assert_eq!(sent.reporting_currency, currency.unwrap_or_default());
            assert_eq!(
                (created.format.as_str(), created.export_type.as_str()),
                ("xlsx", label)
            );
        }
    }
    assert_eq!(StatementExportFormat::Xlsx.as_str(), "xlsx");
}

#[tokio::test]
async fn every_read_of_an_xlsx_export_names_its_format() {
    let (client, _) = server(ProtoType::BALANCES).await;
    // The export's public ID, as REST and the SDK's reads write it.
    let id = pid(IdKind::StatementExport, EXPORT_ID);
    let got = client.statements.get_export(&id).await.unwrap();
    assert_eq!(
        (got.format.as_str(), got.export_type.as_str()),
        ("xlsx", "balances")
    );
    let canceled = client.statements.cancel_export(&id).await.unwrap();
    assert_eq!(canceled.format, "xlsx");
    let page = client
        .statements
        .list_exports(SubAccountScope::Main, 0, None)
        .await
        .unwrap();
    let formats: Vec<&str> = page.exports.iter().map(|e| e.format.as_str()).collect();
    assert_eq!(formats, ["xlsx"]);
}
