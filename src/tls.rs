//! The TLS client configuration every connection of the crate uses.
//!
//! Each connector is built with an explicit crypto provider (ring), as rustls
//! recommends for libraries, so no connection depends on a process-level
//! default provider and the crate never installs one for the application.
//!
//! Server certificates are verified against the operating system's trust
//! store (rustls-platform-verifier), never a list of roots built into the
//! crate. Only a TLS connection reads it: a plain `http://` or `ws://`
//! connection builds no TLS configuration, so it needs no trust store.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::{Client, ResponseFuture};
use hyper_util::rt::TokioExecutor;
use rustls::ClientConfig;
use rustls_platform_verifier::BuilderVerifierExt;

use crate::errors::{Error, Result};

/// The client configuration for HTTPS and `wss://`: ring, rustls's safe
/// default protocol versions and the operating system's trust store.
///
/// It is built once per process. A failure, such as a system with no CA
/// certificates installed, is not kept: the next connection tries again.
pub(crate) fn client_config() -> Result<Arc<ClientConfig>> {
    static CONFIG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    if let Some(config) = CONFIG.get() {
        return Ok(config.clone());
    }
    let config = build_client_config().map_err(|e| {
        Error::transport(format!(
            "TLS client configuration: the operating system's trust store gave no usable \
             CA certificates (install them, for example the ca-certificates package): {e}"
        ))
    })?;
    Ok(CONFIG.get_or_init(|| Arc::new(config)).clone())
}

fn build_client_config() -> std::result::Result<ClientConfig, rustls::Error> {
    Ok(
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_platform_verifier()?
            .with_no_client_auth(),
    )
}

/// The connector for a WebSocket upgrade to `uri`: [`client_config`] for
/// `wss://`, and plain TCP for `ws://`, which reads no trust store.
pub(crate) fn websocket_connector(uri: &http::Uri) -> Result<tokio_tungstenite::Connector> {
    if uri.scheme_str() == Some("wss") {
        Ok(tokio_tungstenite::Connector::Rustls(client_config()?))
    } else {
        Ok(tokio_tungstenite::Connector::Plain)
    }
}

/// A hyper client for one scheme: HTTPS over [`client_config`], or plain
/// HTTP, which builds no TLS configuration and reads no trust store.
pub(crate) enum HttpClient<B> {
    Https(Client<hyper_rustls::HttpsConnector<HttpConnector>, B>),
    Http(Client<HttpConnector, B>),
}

impl<B> HttpClient<B>
where
    B: http_body::Body + Send + Unpin + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    /// The client for `https://` URLs when `https`, else for `http://`
    /// URLs, keeping idle connections for `idle`.
    pub(crate) fn new(https: bool, idle: Duration) -> Result<Self> {
        let mut builder = Client::builder(TokioExecutor::new());
        builder.pool_idle_timeout(idle);
        Ok(if https {
            let connector = hyper_rustls::HttpsConnectorBuilder::new()
                .with_tls_config((*client_config()?).clone())
                .https_only()
                .enable_http1()
                .build();
            Self::Https(builder.build(connector))
        } else {
            Self::Http(builder.build(HttpConnector::new()))
        })
    }

    pub(crate) fn request(&self, req: http::Request<B>) -> ResponseFuture {
        match self {
            Self::Https(client) => client.request(req),
            Self::Http(client) => client.request(req),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_config_names_its_own_provider() {
        let config = client_config().unwrap();
        assert!(Arc::ptr_eq(&config, &client_config().unwrap()));
        assert!(
            config
                .crypto_provider()
                .cipher_suites
                .iter()
                .any(|suite| suite.version() == &rustls::version::TLS13)
        );
    }

    /// The `wss://` connector carries the very configuration HTTPS uses;
    /// a `ws://` one is plain.
    #[test]
    fn websocket_and_https_share_one_config() {
        let wss: http::Uri = "wss://example.com/ws".parse().unwrap();
        let tokio_tungstenite::Connector::Rustls(websocket) = websocket_connector(&wss).unwrap()
        else {
            panic!("the wss:// connector is rustls");
        };
        assert!(Arc::ptr_eq(&websocket, &client_config().unwrap()));
        let ws: http::Uri = "ws://127.0.0.1/ws".parse().unwrap();
        assert!(matches!(
            websocket_connector(&ws).unwrap(),
            tokio_tungstenite::Connector::Plain
        ));
    }
}
