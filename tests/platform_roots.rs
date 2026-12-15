//! Every TLS connection of the crate verifies the server against the
//! operating system's trust store, never a list of roots built into the
//! crate. On Linux the system store can be replaced with `SSL_CERT_FILE`, so
//! this test trusts a certificate authority it generates only through that
//! file, and checks that each kind of connection completes its handshake with
//! a local server whose certificate that authority signed: the Connect client,
//! the chain JSON-RPC client, the realtime token request (which a private
//! order stream makes first) and the market, trade and realtime WebSockets.
//! The private order WebSocket takes the same connector as the realtime one
//! (see the crate's `tls` tests). With an empty store, a TLS connection is
//! refused, with a message that names the remedy, while every plain
//! `http://` and `ws://` connection, which needs no trust store, still
//! connects.
//!
//! This file is its own test binary: the trust store is read once per
//! process, and the test sets `SSL_CERT_FILE` before any connection.
#![cfg(all(unix, not(target_os = "android"), not(target_vendor = "apple")))]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use polyester::auth::Credentials;
use polyester::{Client, Config, marketstream, realtime, tradews};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;

/// A certificate authority, and a server certificate for `localhost` it signed.
struct Pki {
    ca_pem: String,
    server_chain: Vec<CertificateDer<'static>>,
    server_key: PrivateKeyDer<'static>,
}

fn pki() -> Pki {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);
    let server_key = KeyPair::generate().unwrap();
    let server = CertificateParams::new(vec!["localhost".to_owned()])
        .unwrap()
        .signed_by(&server_key, &issuer)
        .unwrap();
    Pki {
        ca_pem: ca.pem(),
        server_chain: vec![server.der().clone()],
        server_key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_key.serialize_der())),
    }
}

/// What a client did on a connection: the first line of the HTTP request it
/// sent once the handshake completed, or why the handshake failed.
type Seen = Result<String, String>;

/// A TLS server on `localhost` presenting `pki`'s server certificate. It
/// reports each connection, and answers each request 503 and closes.
async fn tls_server(pki: &Pki) -> (u16, mpsc::UnboundedReceiver<Seen>) {
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(pki.server_chain.clone(), pki.server_key.clone_key())
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (seen, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut tls = match acceptor.accept(tcp).await {
                    Ok(tls) => tls,
                    Err(e) => {
                        let _ = seen.send(Err(e.to_string()));
                        return;
                    }
                };
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tls.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&request)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                let _ = seen.send(Ok(line));
                let _ = tls
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
                let _ = tls.shutdown().await;
            });
        }
    });
    (port, rx)
}

/// A plain TCP server that reports the first line of each HTTP request it
/// reads, and answers it 503 and closes.
async fn plain_server() -> (u16, mpsc::UnboundedReceiver<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (seen, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                return;
            };
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match tcp.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&request)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                let _ = seen.send(Ok(line));
                let _ = tcp
                    .write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
                let _ = tcp.shutdown().await;
            });
        }
    });
    (port, rx)
}

/// Starts `connect` and returns the first connection the server saw, or a
/// failure when none comes within 20 s; the call itself is abandoned,
/// whatever it would have returned.
async fn first_connection<F>(seen: &mut mpsc::UnboundedReceiver<Seen>, connect: F) -> Seen
where
    F: std::future::Future + Send + 'static,
{
    let call = tokio::spawn(async move {
        let _ = connect.await;
    });
    let first = match tokio::time::timeout(Duration::from_secs(20), seen.recv()).await {
        Ok(first) => first.expect("the server reports the connection"),
        Err(_) => Err("no connection within 20 s".to_owned()),
    };
    call.abort();
    first
}

fn credentials() -> Credentials {
    Credentials::new("ak_test", &"11".repeat(32)).unwrap()
}

fn write(dir: &std::path::Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn every_tls_connection_trusts_the_operating_system_store() {
    let dir = std::env::temp_dir().join(format!("polyester-platform-roots-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pki = pki();
    let empty_store = write(&dir, "empty.pem", "");
    let ca_store = write(&dir, "ca.pem", &pki.ca_pem);
    let (port, mut seen) = tls_server(&pki).await;
    let api_url = format!("https://localhost:{port}");

    // SAFETY: no other thread reads the environment while it is set: the
    // test's own tasks are not started yet, and nothing else runs in this
    // test binary.
    unsafe {
        std::env::remove_var("SSL_CERT_DIR");
        std::env::set_var("SSL_CERT_FILE", &empty_store);
    }
    // A trust store with no certificate authority: a TLS connection is
    // refused before it is attempted, naming the trust store.
    let err = Client::new(Config {
        api_url: Some(api_url.clone()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .err()
    .expect("a Client for an https:// API needs a trust store");
    assert!(
        err.to_string().contains("trust store"),
        "the refusal names the trust store: {err}"
    );
    // A plain connection needs no trust store: each still sends its request.
    let (plain_port, mut plain_seen) = plain_server().await;
    let plain_api = format!("http://127.0.0.1:{plain_port}");
    let plain_ws = format!("ws://127.0.0.1:{plain_port}");
    let plain_client = Client::new(Config {
        api_url: Some(plain_api.clone()),
        hydrate_catalogs: false,
        allow_insecure_http: true,
        ..Default::default()
    })
    .expect("a Client for an http:// API needs no trust store");
    let plain_cases: Vec<(&str, &str, Seen)> = vec![
        (
            "Connect client over http://",
            "POST /",
            first_connection(
                &mut plain_seen,
                async move { plain_client.get_time().await },
            )
            .await,
        ),
        (
            "chain JSON-RPC client over http://",
            "POST /rpc",
            first_connection(&mut plain_seen, {
                let url = format!("{plain_api}/rpc");
                async move {
                    let rpc =
                        polyester::chain::JsonRpcClient::new_insecure(url, Duration::from_secs(5))?;
                    rpc.request("eth_chainId", serde_json::json!([])).await
                }
            })
            .await,
        ),
        (
            "market WebSocket over ws://",
            "GET /ws/market.sbe",
            first_connection(&mut plain_seen, {
                let mut config = marketstream::Config::new(
                    format!("{plain_ws}/ws/market.sbe"),
                    Arc::new(polyester::catalogs::Manager::new()),
                );
                config.allow_insecure_http = true;
                async move { marketstream::connect(config).await.map(drop) }
            })
            .await,
        ),
        (
            "trade WebSocket over ws://",
            "GET /ws/trade.sbe",
            first_connection(&mut plain_seen, {
                let mut config = tradews::Config::new(
                    format!("{plain_ws}/ws/trade.sbe"),
                    credentials(),
                    Arc::new(polyester::catalogs::Manager::new()),
                );
                config.allow_insecure_http = true;
                async move { tradews::connect(config).await.map(drop) }
            })
            .await,
        ),
        (
            "realtime WebSocket over ws://",
            "GET /connection/websocket",
            first_connection(&mut plain_seen, {
                let realtime = realtime::Client::new(
                    format!("{plain_ws}/connection/websocket"),
                    "",
                    None,
                    None,
                )
                .allow_insecure_http(true);
                async move { realtime.subscribe_raw("public:test").await.map(drop) }
            })
            .await,
        ),
        (
            "realtime token request over http:// (private orders)",
            "GET /v1/rt/token",
            first_connection(&mut plain_seen, {
                let realtime = realtime::Client::new(
                    format!("{plain_ws}/connection/websocket"),
                    plain_api.clone(),
                    Some(credentials()),
                    None,
                )
                .allow_insecure_http(true);
                async move {
                    let mut orders = realtime
                        .subscribe_private_orders(
                            &polyester::public_id::format_public_id(
                                polyester::public_id::IdKind::Account,
                                7,
                            )
                            .unwrap(),
                        )
                        .await?;
                    orders.recv().await;
                    Ok::<_, polyester::Error>(())
                }
            })
            .await,
        ),
    ];

    // SAFETY: as above.
    unsafe { std::env::set_var("SSL_CERT_FILE", &ca_store) };
    // Trusted only through the operating system's store, the authority now
    // verifies the server: the store is read again after a failed attempt.
    let client = Client::new(Config {
        api_url: Some(api_url.clone()),
        hydrate_catalogs: false,
        ..Default::default()
    })
    .unwrap();
    let cases: Vec<(&str, &str, Seen)> = vec![
        (
            "Connect client",
            "POST /",
            first_connection(&mut seen, async move { client.get_time().await }).await,
        ),
        (
            "chain JSON-RPC client",
            "POST /rpc",
            first_connection(&mut seen, {
                let url = format!("{api_url}/rpc");
                async move {
                    let rpc = polyester::chain::JsonRpcClient::new(url, Duration::from_secs(5))?;
                    rpc.request("eth_chainId", serde_json::json!([])).await
                }
            })
            .await,
        ),
        (
            "market WebSocket",
            "GET /ws/market.sbe",
            first_connection(&mut seen, {
                let config = marketstream::Config::new(
                    format!("wss://localhost:{port}/ws/market.sbe"),
                    Arc::new(polyester::catalogs::Manager::new()),
                );
                async move { marketstream::connect(config).await.map(drop) }
            })
            .await,
        ),
        (
            "trade WebSocket",
            "GET /ws/trade.sbe",
            first_connection(&mut seen, {
                let config = tradews::Config::new(
                    format!("wss://localhost:{port}/ws/trade.sbe"),
                    credentials(),
                    Arc::new(polyester::catalogs::Manager::new()),
                );
                async move { tradews::connect(config).await.map(drop) }
            })
            .await,
        ),
        (
            "realtime WebSocket",
            "GET /connection/websocket",
            first_connection(&mut seen, {
                let realtime = realtime::Client::new(
                    format!("wss://localhost:{port}/connection/websocket"),
                    "",
                    None,
                    None,
                );
                async move { realtime.subscribe_raw("public:test").await.map(drop) }
            })
            .await,
        ),
        (
            "realtime token request (private orders)",
            "GET /v1/rt/token",
            first_connection(&mut seen, {
                let realtime = realtime::Client::new(
                    format!("wss://localhost:{port}/connection/websocket"),
                    format!("https://localhost:{port}"),
                    Some(credentials()),
                    None,
                );
                async move {
                    let mut orders = realtime
                        .subscribe_private_orders(
                            &polyester::public_id::format_public_id(
                                polyester::public_id::IdKind::Account,
                                7,
                            )
                            .unwrap(),
                        )
                        .await?;
                    orders.recv().await;
                    Ok::<_, polyester::Error>(())
                }
            })
            .await,
        ),
    ];
    let _ = std::fs::remove_dir_all(&dir);
    let mut failed = Vec::new();
    for (name, want, seen) in plain_cases.into_iter().chain(cases) {
        match seen {
            Ok(line) if line.starts_with(want) => {}
            other => failed.push(format!(
                "{name}: {other:?}, want a request starting {want:?}"
            )),
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
