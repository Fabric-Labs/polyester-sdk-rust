//! Signed HTTP token exchange for private Centrifugo channels.

use crate::auth::{Credentials, encode_query_component};
use crate::errors::{Error, Result, auth_codes, gateway_rejection_error};
use crate::user_agent::{cloudflare_1010_message, is_cloudflare_browser_ban, user_agent};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::header::{CONTENT_LENGTH, HeaderName, HeaderValue, USER_AGENT};
use hyper::{Method, Request};
use serde::Deserialize;
use std::time::Duration;

type HyperClient = crate::tls::HttpClient<Empty<bytes::Bytes>>;

/// Default when callers do not pass an SDK config timeout.
pub const DEFAULT_TOKEN_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const MAX_TOKEN_RESPONSE_BYTES: usize = 64 * 1024;
const MAX_ERROR_BODY_CHARS: usize = 256;

pub fn connection_token_url(api_url: &str) -> String {
    format!("{}/v1/rt/token", api_url.trim_end_matches('/'))
}

pub fn subscription_token_url(api_url: &str, channel: &str) -> String {
    // Must use the same encoder as API-key canonical_query so the signed query
    // string matches the request URL (preserve RFC 3986 unreserved chars).
    format!(
        "{}/v1/rt/subscribe?channel={}",
        api_url.trim_end_matches('/'),
        encode_query_component(channel)
    )
}

#[derive(Deserialize)]
struct TokenResponse {
    token: String,
}

pub async fn fetch_connection_token(
    creds: &Credentials,
    api_url: &str,
    timeout: Duration,
    allow_insecure: bool,
    update_warning: bool,
) -> Result<String> {
    crate::transport::validate_http_url(api_url, allow_insecure)?;
    let url = connection_token_url(api_url);
    fetch_rt_token(
        creds,
        &url,
        "realtime connection token",
        timeout,
        allow_insecure,
        update_warning,
    )
    .await
}

pub async fn fetch_subscription_token(
    creds: &Credentials,
    api_url: &str,
    channel: &str,
    timeout: Duration,
    allow_insecure: bool,
    update_warning: bool,
) -> Result<String> {
    crate::transport::validate_http_url(api_url, allow_insecure)?;
    let url = subscription_token_url(api_url, channel);
    fetch_rt_token(
        creds,
        &url,
        &format!("realtime subscription token for {channel}"),
        timeout,
        allow_insecure,
        update_warning,
    )
    .await
}

async fn fetch_rt_token(
    creds: &Credentials,
    url: &str,
    label: &str,
    timeout: Duration,
    allow_insecure: bool,
    update_warning: bool,
) -> Result<String> {
    let body = signed_get(
        creds,
        url,
        label,
        MAX_TOKEN_RESPONSE_BYTES,
        timeout,
        allow_insecure,
        update_warning,
    )
    .await?;
    let payload: TokenResponse = serde_json::from_slice(&body)
        .map_err(|e| Error::realtime(format!("{label}: invalid token response: {e}")))?;
    if payload.token.is_empty() {
        return Err(Error::realtime(format!("{label}: response missing token")));
    }
    Ok(payload.token)
}

/// One API-key-signed GET, returning a successful body. 401 and 403 become the
/// refusal errors [`is_refusal`] recognises.
pub(super) async fn signed_get(
    creds: &Credentials,
    url: &str,
    label: &str,
    max_bytes: usize,
    timeout: Duration,
    allow_insecure: bool,
    update_warning: bool,
) -> Result<bytes::Bytes> {
    let timeout = if timeout.is_zero() {
        DEFAULT_TOKEN_REQUEST_TIMEOUT
    } else {
        timeout
    };
    // The request's deadline starts before signing: a wait for signing
    // capacity spends it and ends at it, sending nothing.
    let deadline = tokio::time::Instant::now().checked_add(timeout);
    let timed_out =
        || Error::realtime(format!("{label}: HTTP request timed out after {timeout:?}"));
    let client = build_http_client(url, allow_insecure)?;
    let Some(headers) = creds
        .sign_request_with_recv_window_before("GET", url, b"", None, deadline)
        .await?
    else {
        return Err(timed_out());
    };
    let uri: hyper::Uri = url
        .parse()
        .map_err(|e| Error::realtime(format!("{label}: invalid url: {e}")))?;
    let mut req = Request::builder()
        .method(Method::GET)
        .uri(uri)
        .body(Empty::<bytes::Bytes>::new())
        .map_err(|e| Error::realtime(format!("{label}: request build: {e}")))?;
    let ua = HeaderValue::from_str(&user_agent())
        .map_err(|e| Error::realtime(format!("{label}: User-Agent: {e}")))?;
    req.headers_mut().insert(USER_AGENT, ua);
    crate::user_agent::insert_sdk_header(req.headers_mut());
    for (name, value) in headers {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|e| Error::realtime(format!("{label}: header name: {e}")))?;
        let value = HeaderValue::from_str(&value)
            .map_err(|e| Error::realtime(format!("{label}: header value: {e}")))?;
        req.headers_mut().insert(name, value);
    }

    // A failed answer's metadata, read from its headers as soon as they
    // arrive: every error from that answer carries it, one its body causes
    // (cut short, too large, or still arriving at the deadline) included.
    let mut failed_answer = None;
    let left = deadline.map_or(timeout, |deadline| {
        deadline.saturating_duration_since(tokio::time::Instant::now())
    });
    if left.is_zero() {
        return Err(timed_out());
    }
    // One deadline covers headers + bounded body collect (F-18).
    let outcome = tokio::time::timeout(left, async {
        let resp = client
            .request(req)
            .await
            .map_err(|e| Error::realtime(format!("{label}: HTTP request failed: {e}")))?;
        let status = resp.status();
        crate::update_warning::note(resp.headers(), update_warning);
        let answer = crate::errors::answer_from_headers(status.as_u16(), resp.headers());
        if !status.is_success() {
            failed_answer = Some(answer.clone());
        }
        // A signed request is never redirected: the signature, key ID and
        // timestamp would reach the target, and asking again gets the same
        // redirect. It is refused for its status, its body unread, so a body
        // cut short, too large or still arriving changes nothing; the
        // refusal carries the answer's status and delay.
        if status.is_redirection() {
            return Err(Error::RedirectRefused {
                context: label.to_owned(),
                status: status.as_u16(),
                answer: None,
            });
        }
        if content_length_exceeds_limit(resp.headers(), max_bytes) {
            return Err(Error::realtime(format!(
                "{label}: response exceeds {max_bytes} bytes"
            )));
        }
        let body = Limited::new(resp.into_body(), max_bytes)
            .collect()
            .await
            .map_err(|e| Error::realtime(format!("{label}: read bounded body: {e}")))?
            .to_bytes();
        Ok::<_, Error>((status, body, answer))
    })
    .await
    .unwrap_or_else(|_| Err(timed_out()))
    .map_err(|err| match failed_answer.take() {
        Some(answer) => err.with_answer(answer),
        None => err,
    })?;

    let (status, body, answer) = outcome;
    // Every error from this answer carries its status and delay.
    let refuse = |err: Error| Err(err.with_answer(answer.clone()));
    let status_code = status.as_u16();
    let gateway_code = gateway_code(&body);
    if !status.is_success() && gateway_code.as_deref() == Some(auth_codes::TIMESTAMP_SKEW) {
        return refuse(Error::TimestampSkew {
            problem: crate::problem::decode_http_problem(&body, status_code).map(Box::new),
            status: status_code,
            answer: None,
            window: crate::errors::TimestampWindow::from_problem_body(&body),
        });
    }
    if status_code == 401 {
        if let Some(code) = gateway_code {
            let err = gateway_rejection_error(status_code, &code);
            return refuse(
                if let Some(problem) = crate::problem::decode_http_problem(&body, status_code) {
                    err.with_http_problem(problem)
                } else {
                    err
                },
            );
        }
        return refuse(Error::auth(format!(
            "{label}: authentication failed (HTTP 401)"
        )));
    }
    if status_code == 403 {
        let text = String::from_utf8_lossy(&body);
        if is_cloudflare_browser_ban(&text) {
            return refuse(Error::transport(cloudflare_1010_message()));
        }
        return refuse(map_permission_denied(
            label,
            &crate::transport::url_for_error(url),
            status_code,
            &body,
        ));
    }
    if !status.is_success() {
        return refuse(Error::realtime(format!(
            "{label}: HTTP {status_code}: {}",
            truncate_body(&body)
        )));
    }
    Ok(body)
}

/// Whether the server refused this API key, as opposed to failing to answer:
/// it rejected the key, or redirected a request signed with it.
pub(super) fn is_refusal(err: &Error) -> bool {
    matches!(
        err,
        Error::Auth { .. }
            | Error::ApiKeyRejected { .. }
            | Error::PermissionDenied { .. }
            | Error::RedirectRefused { .. }
    )
}

/// The API gateway's rejection code from a `{"code": ...}` JSON body.
fn gateway_code(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()?
        .get("code")?
        .as_str()
        .filter(|code| !code.trim().is_empty())
        .map(str::to_owned)
}

fn map_permission_denied(label: &str, endpoint: &str, status: u16, body: &[u8]) -> Error {
    let parsed = serde_json::from_slice::<serde_json::Value>(body).ok();
    let code = parsed
        .as_ref()
        .and_then(|value| value.get("code"))
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("permission_denied")
        .to_owned();
    let problem = crate::problem::decode_http_problem(body, status);
    let message = parsed
        .as_ref()
        .and_then(|value| value.get("detail").or_else(|| value.get("message")))
        .and_then(|value| value.as_str())
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| truncate_body(body));
    Error::PermissionDenied {
        message,
        status,
        code,
        context: label.to_owned(),
        endpoint: endpoint.to_owned(),
        problem: problem.map(Box::new),
        answer: None,
    }
}

fn truncate_body(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_ERROR_BODY_CHARS {
        return trimmed.to_owned();
    }
    let mut out = trimmed
        .chars()
        .take(MAX_ERROR_BODY_CHARS)
        .collect::<String>();
    out.push('…');
    out
}

fn content_length_exceeds_limit(headers: &http::HeaderMap, max_bytes: usize) -> bool {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|length| length > max_bytes)
}

fn build_http_client(url: &str, allow_insecure: bool) -> Result<HyperClient> {
    let parsed = crate::transport::validate_http_url(url, allow_insecure)?;
    // Only an `https://` token URL reads the trust store.
    HyperClient::new(parsed.scheme() == "https", Duration::from_secs(30))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::canonical_query;

    #[test]
    fn subscription_token_url_preserves_hyphens_for_signing() {
        let url = subscription_token_url(
            "https://api.example.test",
            "private:auth:api-keys:account:proto",
        );
        assert_eq!(
            url,
            "https://api.example.test/v1/rt/subscribe?channel=private%3Aauth%3Aapi-keys%3Aaccount%3Aproto"
        );
        assert_eq!(
            canonical_query(&url).unwrap(),
            "channel=private%3Aauth%3Aapi-keys%3Aaccount%3Aproto"
        );
        assert!(
            !canonical_query(&url).unwrap().contains("%2D"),
            "hyphens must not be percent-encoded in the signed query"
        );
    }

    #[test]
    fn realtime_token_exchange_has_finite_limits() {
        assert_eq!(DEFAULT_TOKEN_REQUEST_TIMEOUT, Duration::from_secs(10));
        assert_eq!(MAX_TOKEN_RESPONSE_BYTES, 64 * 1024);
    }

    #[test]
    fn content_length_above_cap_is_rejected() {
        let mut headers = http::HeaderMap::new();
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("65537"));
        assert!(content_length_exceeds_limit(
            &headers,
            MAX_TOKEN_RESPONSE_BYTES
        ));
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("1024"));
        assert!(!content_length_exceeds_limit(
            &headers,
            MAX_TOKEN_RESPONSE_BYTES
        ));
    }

    #[test]
    fn http_403_maps_to_structured_permission_denied() {
        let err = map_permission_denied(
            "realtime connection token",
            "https://api.example/v1/rt/token",
            403,
            br#"{"code":"permission_denied","message":"missing transfer:read"}"#,
        );
        match err {
            Error::PermissionDenied {
                message,
                status,
                code,
                context,
                endpoint,
                ..
            } => {
                assert_eq!(message, "missing transfer:read");
                assert_eq!(status, 403);
                assert_eq!(code, "permission_denied");
                assert_eq!(context, "realtime connection token");
                assert_eq!(endpoint, "https://api.example/v1/rt/token");
            }
            other => panic!("expected PermissionDenied, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod problem_contract_tests {
    use super::*;
    #[test]
    fn realtime_problem_keeps_status_code_detail_and_type() {
        for supplied_type in [
            None,
            Some("https://polyester.dev/problems/AUTH_SESSION_KIND_NOT_ALLOWED"),
        ] {
            let mut body = serde_json::json!({"status":403,"code":"AUTH_SESSION_KIND_NOT_ALLOWED","detail":"missing read permission"});
            if let Some(value) = supplied_type {
                body["type"] = value.into();
            }
            let err = map_permission_denied(
                "token",
                "https://api.test/v1/rt/subscribe",
                403,
                body.to_string().as_bytes(),
            );
            let problem = err.http_problem().expect("problem metadata");
            assert_eq!(problem.code, "AUTH_SESSION_KIND_NOT_ALLOWED");
            assert_eq!(problem.status, 403);
            assert_eq!(problem.detail, "missing read permission");
            assert_eq!(
                problem.problem_type,
                "https://polyester.dev/problems/auth-session-kind-not-allowed"
            );
        }
    }
}

#[cfg(test)]
mod userinfo_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// An obviously fake password placed in URL userinfo.
    const FAKE_URL_PASSWORD: &str = "fake-url-password-marker";

    /// Answers every request with `status` and a JSON refusal body.
    async fn refusing_server(status: u16) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let _ = stream.read(&mut buf).await;
                    let body = r#"{"code":"permission_denied","message":"refused"}"#;
                    let head = format!(
                        "HTTP/1.1 {status} Refused\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(body.as_bytes()).await;
                });
            }
        });
        addr.to_string()
    }

    fn credentials() -> Credentials {
        let (secret_hex, _) = crate::auth::generate_ed25519_keypair();
        Credentials::new("key_userinfo", &secret_hex).unwrap()
    }

    /// Both token paths refuse with 401 and 403. Neither the error text nor a
    /// structured endpoint may carry the password from the API URL's userinfo,
    /// and the endpoint keeps only the URL's scheme, host and port.
    #[tokio::test]
    async fn token_errors_redact_url_userinfo() {
        for status in [401u16, 403] {
            let host = refusing_server(status).await;
            for userinfo in [true, false] {
                let api_url = if userinfo {
                    format!("http://fake-user:{FAKE_URL_PASSWORD}@{host}")
                } else {
                    format!("http://{host}")
                };
                let creds = credentials();
                // The endpoint keeps only the API's scheme, host and port: an
                // endpoint URL's path can carry a key. The context names the
                // channel.
                for (path, endpoint) in [
                    ("connection", format!("http://{host}")),
                    ("subscription", format!("http://{host}")),
                ] {
                    let timeout = Duration::from_secs(5);
                    let err = if path == "connection" {
                        fetch_connection_token(&creds, &api_url, timeout, false, true).await
                    } else {
                        fetch_subscription_token(&creds, &api_url, "orders:1", timeout, false, true)
                            .await
                    }
                    .expect_err("the server refuses the token");
                    let label = format!("{path} HTTP {status} userinfo={userinfo}");
                    for rendered in [err.to_string(), format!("{err:?}"), format!("{err:#?}")] {
                        assert!(
                            !rendered.contains(FAKE_URL_PASSWORD)
                                && !rendered.contains("fake-user"),
                            "{label}: error leaked URL userinfo: {rendered}"
                        );
                    }
                    if let Error::PermissionDenied { endpoint: got, .. } = &err {
                        assert_eq!(got, &endpoint, "{label}");
                        assert!(
                            err.to_string().contains(&format!("[{endpoint}]")),
                            "{label}"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod redirect_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Answers every request with `answer`, counting the requests and those
    /// that carry an API-key header.
    async fn serve(
        answer: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> (String, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let (requests, signed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (requests_task, signed_task) = (requests.clone(), signed.clone());
        let answer = Arc::new(answer);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let (requests, signed, answer) =
                    (requests_task.clone(), signed_task.clone(), answer.clone());
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let head = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                    requests.fetch_add(1, Ordering::SeqCst);
                    if ["x-api-key-id:", "x-api-timestamp:", "x-api-signature:"]
                        .iter()
                        .any(|name| head.contains(name))
                    {
                        signed.fetch_add(1, Ordering::SeqCst);
                    }
                    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let _ = stream.write_all(answer(&path).as_bytes()).await;
                });
            }
        });
        (addr, requests, signed)
    }

    /// [`serve`], keeping each connection open after the answer, so a body
    /// shorter than its length is still arriving at the request's deadline.
    async fn serve_and_hold(answer: String) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let answer = answer.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let _ = stream.read(&mut buf).await;
                    let _ = stream.write_all(answer.as_bytes()).await;
                    tokio::time::sleep(Duration::from_secs(30)).await;
                });
            }
        });
        addr
    }

    /// A redirect is refused for its status, before its body is read: one cut
    /// short, longer than the request takes, or still arriving at the deadline
    /// is never read, and the refusal keeps the answer's status and
    /// Retry-After. On the token request and the sub-account list alike.
    #[tokio::test]
    async fn a_redirect_is_refused_before_its_body_is_read() {
        let (secret_hex, _) = crate::auth::generate_ed25519_keypair();
        let creds = Credentials::new("ak_redirect_test", &secret_hex).unwrap();
        let head = |length: usize| {
            format!(
                "HTTP/1.1 302 Found\r\nLocation: /elsewhere\r\nRetry-After: 7\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
            )
        };
        let cut_short = format!("{}partial", head(100));
        let token_oversized = head(MAX_TOKEN_RESPONSE_BYTES + 1);
        let list_oversized = head(super::super::resubscribe::MAX_SUBACCOUNT_LIST_BYTES + 1);
        let timeout = Duration::from_secs(1);
        let token = |origin: String| {
            let creds = creds.clone();
            async move {
                fetch_connection_token(&creds, &format!("http://{origin}"), timeout, false, true)
                    .await
                    .map(drop)
            }
        };
        let list = |origin: String| {
            let creds = creds.clone();
            async move {
                super::super::fetch_subaccount_list(
                    creds,
                    format!("http://{origin}"),
                    timeout,
                    false,
                    true,
                )
                .await
                .map(drop)
            }
        };
        let mut failures = Vec::new();
        for (name, answer, held, context) in [
            (
                "token, body cut short",
                cut_short.clone(),
                false,
                "realtime connection token",
            ),
            (
                "token, body over the limit",
                token_oversized,
                false,
                "realtime connection token",
            ),
            (
                "token, body arriving at the deadline",
                cut_short.clone(),
                true,
                "realtime connection token",
            ),
            (
                "sub-account list, body cut short",
                cut_short.clone(),
                false,
                super::super::resubscribe::SUBACCOUNTS_LIST_LABEL,
            ),
            (
                "sub-account list, body over the limit",
                list_oversized,
                false,
                super::super::resubscribe::SUBACCOUNTS_LIST_LABEL,
            ),
            (
                "sub-account list, body arriving at the deadline",
                cut_short.clone(),
                true,
                super::super::resubscribe::SUBACCOUNTS_LIST_LABEL,
            ),
        ] {
            let origin = if held {
                serve_and_hold(answer).await
            } else {
                let answer = answer.clone();
                serve(move |_| answer.clone()).await.0
            };
            let result = if name.starts_with("token") {
                token(origin).await
            } else {
                list(origin).await
            };
            match result {
                Err(Error::RedirectRefused {
                    context: got,
                    status: 302,
                    answer: Some(answer),
                }) if got == context && answer.status == 302 && answer.retry_after == Some(7.0) => {
                }
                other => failures.push(format!("{name}: {other:?}")),
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A signed token GET answered with any redirect status goes no further:
    /// hyper does not follow redirects, so the destination receives nothing.
    #[tokio::test]
    async fn token_request_is_not_forwarded_across_origins() {
        let body = r#"{"token":"captured"}"#;
        let (destination, requests, signed) = serve(move |_| {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        })
        .await;
        let (secret_hex, _) = crate::auth::generate_ed25519_keypair();
        let creds = Credentials::new("ak_redirect_test", &secret_hex).unwrap();
        for status in [301u16, 302, 303, 307, 308] {
            let target = destination.clone();
            let (origin, _, _) = serve(move |path| {
                format!(
                    "HTTP/1.1 {status} Redirect\r\nLocation: http://{target}{path}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            })
            .await;
            let result = fetch_connection_token(
                &creds,
                &format!("http://{origin}"),
                Duration::from_secs(5),
                false,
                true,
            )
            .await;
            assert!(result.is_err(), "{status}: {result:?}");
            assert_eq!(signed.load(Ordering::SeqCst), 0, "{status}");
            assert_eq!(requests.load(Ordering::SeqCst), 0, "{status}");
        }
    }

    /// A token GET answered with a redirect whose Location does not parse
    /// fails, and its error never repeats the Location's userinfo, query or
    /// fragment.
    #[tokio::test]
    async fn malformed_redirect_token_error_carries_no_location_secrets() {
        let (secret_hex, _) = crate::auth::generate_ed25519_keypair();
        let creds = Credentials::new("ak_redirect_test", &secret_hex).unwrap();
        let secrets = [
            "synthetic-rt-user",
            "synthetic-rt-password",
            "synthetic-rt-token",
            "synthetic-rt-fragment",
        ];
        let tail = "/v1/rt/token?token=synthetic-rt-token#synthetic-rt-fragment";
        let userinfo = "synthetic-rt-user:synthetic-rt-password";
        for location in [
            format!("http://{userinfo}@127.0.0.1:notaport{tail}"),
            format!("http://{userinfo}@[::1{tail}"),
        ] {
            for status in [301u16, 307, 308] {
                let answer = location.clone();
                let (origin, requests, _) = serve(move |_| {
                    format!(
                        "HTTP/1.1 {status} Redirect\r\nLocation: {answer}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                })
                .await;
                let err = fetch_connection_token(
                    &creds,
                    &format!("http://{origin}"),
                    Duration::from_secs(5),
                    false,
                    true,
                )
                .await
                .expect_err("malformed redirect");
                assert_eq!(requests.load(Ordering::SeqCst), 1, "{status} {location}");
                for rendered in [err.to_string(), format!("{err:?}")] {
                    for secret in secrets.iter().copied().chain([location.as_str()]) {
                        assert!(
                            !rendered.contains(secret),
                            "{status}: error exposes {secret:?}: {rendered}"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod signing_deadline_tests {
    use super::*;
    use crate::signing_deadline_tests::{GUARD, SEED_HEX, TIMEOUT, silent_server};
    use std::sync::atomic::Ordering;

    #[tokio::test]
    async fn a_token_request_timeout_bounds_its_wait_for_signing_capacity() {
        let (addr, requests) = silent_server("/v1/rt/token").await;
        let creds = Credentials::new("ak_signing_deadline_token", SEED_HEX).unwrap();
        let held = creds.hold_signing_capacity();
        let url = format!("http://{addr}/v1/rt/token");
        let err = tokio::time::timeout(
            GUARD,
            signed_get(&creds, &url, "realtime token", 1024, TIMEOUT, false, true),
        )
        .await
        .expect("the request's own timeout ends it, not the ten-second cap")
        .expect_err("capacity is held");

        let timed_out = Error::realtime(format!(
            "realtime token: HTTP request timed out after {TIMEOUT:?}"
        ));
        assert_eq!(err.to_string(), timed_out.to_string());
        assert_eq!(requests.load(Ordering::SeqCst), 0, "the request was sent");
        assert_eq!(
            creds.last_signing_timestamp(),
            held,
            "a timestamp was taken"
        );
    }
}
