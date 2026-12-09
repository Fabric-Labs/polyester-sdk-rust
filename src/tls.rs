//! The TLS client configuration every connection of the crate uses.
//!
//! Each connector is built with an explicit crypto provider (ring), as rustls
//! recommends for libraries, so no connection depends on a process-level
//! default provider and the crate never installs one for the application.
//!
//! Server certificates are verified against the operating system's trust
//! store (rustls-platform-verifier), never a list of roots built into the
//! crate.

use std::sync::{Arc, OnceLock};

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

/// The connector for a WebSocket upgrade: [`client_config`] for `wss://`;
/// a `ws://` URL connects in plain text whatever the connector.
pub(crate) fn websocket_connector() -> Result<tokio_tungstenite::Connector> {
    Ok(tokio_tungstenite::Connector::Rustls(client_config()?))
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

    /// The WebSocket connector carries the very configuration HTTPS uses.
    #[test]
    fn websocket_and_https_share_one_config() {
        let tokio_tungstenite::Connector::Rustls(websocket) = websocket_connector().unwrap() else {
            panic!("the WebSocket connector is rustls");
        };
        assert!(Arc::ptr_eq(&websocket, &client_config().unwrap()));
    }
}
