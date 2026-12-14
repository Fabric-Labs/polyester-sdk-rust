//! Stable HTTP User-Agent for Polyester SDK clients.
//!
//! hyper omits User-Agent by default. That accidental omission currently
//! dodges Cloudflare error 1010 ("browser signature banned"), but a WAF rule
//! change that bans missing/unknown signatures would break every Rust client
//! with an error that does not mention Cloudflare. Always send an explicit
//! Polyester identity instead.

use crate::VERSION;

/// Explicit SDK identity for edge WAF allowlisting.
pub fn user_agent() -> String {
    format!("polyester-sdk-rust/{VERSION}")
}

/// Request header that names this SDK and its version on every request to
/// Polyester, ConnectRPC, HTTP and WebSocket upgrades alike, next to the
/// User-Agent: `rust/<version>`, the version [`user_agent`] carries.
pub const SDK_HEADER: &str = "Polyester-SDK";

/// The value of [`SDK_HEADER`]: `rust/<version>`.
pub fn sdk_header_value() -> String {
    format!("rust/{VERSION}")
}

/// Sets [`SDK_HEADER`] on an outgoing request's headers.
pub(crate) fn insert_sdk_header(headers: &mut http::HeaderMap) {
    if let Ok(value) = http::HeaderValue::from_str(&sdk_header_value()) {
        headers.insert(http::HeaderName::from_static("polyester-sdk"), value);
    }
}

/// True when a response body looks like Cloudflare error 1010.
pub fn is_cloudflare_browser_ban(body: &str) -> bool {
    let lowered = body.to_ascii_lowercase();
    if lowered.contains("error code: 1010") || lowered.contains("error code 1010") {
        return true;
    }
    lowered.contains("attention required") && lowered.contains("cloudflare")
}

/// Explain a WAF block that is not an API authentication failure.
pub fn cloudflare_1010_message() -> String {
    format!(
        "Request blocked by edge WAF (Cloudflare error 1010: browser signature banned). \
         This is not an API authentication failure. \
         Retry with User-Agent '{}' (set automatically by this SDK).",
        user_agent()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_agent_is_polyester_identity() {
        let ua = user_agent();
        assert!(ua.starts_with("polyester-sdk-rust/"));
        assert!(!ua.contains("hyper"));
    }

    #[test]
    fn sdk_header_names_the_language_and_the_user_agent_version() {
        assert_eq!(sdk_header_value(), format!("rust/{VERSION}"));
        assert!(user_agent().ends_with(&format!("/{VERSION}")));
        let mut headers = http::HeaderMap::new();
        insert_sdk_header(&mut headers);
        assert_eq!(
            headers.get(SDK_HEADER).and_then(|v| v.to_str().ok()),
            Some(sdk_header_value().as_str())
        );
    }

    #[test]
    fn detects_cloudflare_1010() {
        let body = "<!DOCTYPE html><title>Attention Required! | Cloudflare</title>error code: 1010";
        assert!(is_cloudflare_browser_ban(body));
        assert!(!is_cloudflare_browser_ban(
            r#"{"code":"permission_denied"}"#
        ));
    }
}
