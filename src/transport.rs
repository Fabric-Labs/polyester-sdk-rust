//! HTTP/Connect transport factory and API-key request signing.

use crate::auth::{self, Credentials};
use crate::errors::{Error, Result, map_connect_error};
use crate::user_agent::user_agent;
use buffa::{Enumeration, Message};
use bytes::Bytes;
use connectrpc::client::{
    BoxFuture, CallOptions, ClientBody, ClientConfig, ClientTransport, HttpClient,
};
use connectrpc::{CompressionRegistry, ConnectError, ErrorCode, ErrorDetail};
use http::header::{CONTENT_ENCODING, CONTENT_TYPE, USER_AGENT};
use http::{HeaderValue, Request, Response, StatusCode, Uri};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

pub(crate) mod dry_run;
pub(crate) mod session_only;

pub const DEFAULT_API_URL: &str = "https://api.devnet.polyester.com";
pub const DEFAULT_WS_URL: &str = "wss://api.devnet.polyester.com";
/// Maximum decompressed ConnectRPC response message accepted by the SDK.
///
/// This is set explicitly instead of relying on the transport dependency's
/// default so catalog and other unary responses remain allocation-bounded
/// across dependency upgrades.
pub const MAX_CONNECT_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Wire encoding for Connect unary calls.
///
/// A dry run, a request with its `dry_run` field set to true, is always sent
/// and answered as JSON, whatever the format configured here. A server older
/// than the field drops it from a binary request and makes the change, where
/// it refuses the JSON one: a final [`Error::Api`] (HTTP 400,
/// `InvalidArgument`) whose message says that the dry run was not accepted and
/// nothing was applied. A dry run that cannot be written as JSON is refused
/// before sending, with [`Error::Validation`], and never sent in binary. Every
/// other request keeps the configured format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WireFormat {
    #[default]
    Binary,
    Json,
}

impl WireFormat {
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "json" => Self::Json,
            _ => Self::Binary,
        }
    }
}

/// Transport configuration.
#[derive(Clone)]
pub struct Config {
    pub api_url: String,
    pub ws_url: String,
    pub timeout: Duration,
    /// The format of every request except a dry run, which is always sent as
    /// JSON ([`WireFormat`]).
    pub wire_format: WireFormat,
    /// Allow non-loopback `http://` / `ws://` endpoints. Loopback plaintext
    /// stays allowed without this flag.
    pub allow_insecure_http: bool,
    /// Receive window of every signed request, in milliseconds (1 to 60000),
    /// sent as the signed `X-API-RECV-WINDOW` header. `None` sends none, and
    /// the server applies 5000.
    pub recv_window_ms: Option<u32>,
}

impl std::fmt::Debug for Config {
    /// The endpoint URLs with their scheme, host and port only: the rest can
    /// carry a credential.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("api_url", &url_for_error(&self.api_url))
            .field("ws_url", &url_for_error(&self.ws_url))
            .field("timeout", &self.timeout)
            .field("wire_format", &self.wire_format)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("recv_window_ms", &self.recv_window_ms)
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_url: DEFAULT_API_URL.to_owned(),
            ws_url: DEFAULT_WS_URL.to_owned(),
            timeout: Duration::from_secs(10),
            wire_format: WireFormat::Binary,
            allow_insecure_http: false,
            recv_window_ms: None,
        }
    }
}

/// Environment variable that opts `Client::from_env` into remote plaintext.
pub const ALLOW_INSECURE_HTTP_ENV: &str = "POLYESTER_ALLOW_INSECURE_HTTP";

/// True when `POLYESTER_ALLOW_INSECURE_HTTP` is `1`, `true`, or `yes`.
pub fn env_allow_insecure_http() -> bool {
    match std::env::var(ALLOW_INSECURE_HTTP_ENV) {
        Ok(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        ),
        Err(_) => false,
    }
}

/// Whether `url` targets localhost / 127.0.0.0/8 / ::1.
pub fn host_is_loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.').to_ascii_lowercase();
            host == "localhost"
        }
        Some(url::Host::Ipv4(addr)) => addr.is_loopback(),
        Some(url::Host::Ipv6(addr)) => addr.is_loopback(),
        None => false,
    }
}

/// `raw` without its userinfo (user name and password), for errors and
/// diagnostics. A URL with an `@` that does not parse becomes
/// `[REDACTED INVALID URL]`, since its userinfo cannot be told apart from the
/// rest of it.
pub(crate) fn url_without_userinfo(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(parsed) if parsed.username().is_empty() && parsed.password().is_none() => raw.to_owned(),
        Ok(parsed) => redact_url_for_log(&parsed),
        Err(_) if !raw.contains('@') => raw.to_owned(),
        Err(_) => "[REDACTED INVALID URL]".to_owned(),
    }
}

/// `raw` as the SDK prints an endpoint URL (the API, WebSocket, chain RPC,
/// bundler or paymaster URL) in an error, a `Debug` rendering or a log line:
/// its scheme, host and port only. Its userinfo, path, query and fragment are
/// dropped, as any of them can carry a credential: hosted RPC providers put
/// their key in the path (`/v2/<key>`). A URL that does not parse, or has no
/// host, becomes `[REDACTED INVALID URL]`.
pub(crate) fn url_for_error(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(parsed) if parsed.has_host() => parsed.origin().ascii_serialization(),
        _ => "[REDACTED INVALID URL]".to_owned(),
    }
}

/// Proxy settings an HTTP client may read from the environment.
const PROXY_ENV: [&str; 6] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// `text` with every URL in it reduced as [`url_for_error`] reduces one, and
/// every proxy URL from the environment as `[proxy]`. For text that quotes an answer or a
/// transport, such as an error message.
pub(crate) fn redact_text(text: &str) -> String {
    let mut text = text.to_owned();
    for name in PROXY_ENV {
        let Ok(proxy) = std::env::var(name) else {
            continue;
        };
        let proxy = proxy.trim();
        if proxy.is_empty() {
            continue;
        }
        let mut forms = vec![proxy.to_owned(), proxy.trim_end_matches('/').to_owned()];
        let stripped = url_without_userinfo(proxy);
        if stripped != "[REDACTED INVALID URL]" {
            forms.push(stripped.trim_end_matches('/').to_owned());
            forms.push(stripped);
        }
        forms.sort_by_key(|form| std::cmp::Reverse(form.len()));
        for form in forms.iter().filter(|form| !form.is_empty()) {
            text = text.replace(form.as_str(), "[proxy]");
        }
    }
    // URLs first, so a registered secret inside one can't make it unparsable.
    let mut text = strip_url_secrets(&text);
    for secret in secrets_in_effect() {
        text = text.replace(&secret, "[REDACTED]");
    }
    text
}

/// A client-held secret shorter than this is too common to replace in text.
const MIN_SECRET_LENGTH: usize = 4;

/// Client-held secrets, each with the number of live registrations holding
/// it: a secret two clients share stays redacted until both are dropped.
static KNOWN_SECRETS: std::sync::Mutex<std::collections::BTreeMap<String, usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Client-held secrets, such as an API private key, that [`redact_text`]
/// removes wherever they appear while this registration lives. Dropping it
/// forgets each secret no other registration holds.
pub(crate) struct SecretRegistration {
    secrets: Vec<String>,
}

impl SecretRegistration {
    pub(crate) fn new(secrets: impl IntoIterator<Item = String>) -> Self {
        let secrets: Vec<String> = secrets
            .into_iter()
            .filter(|secret| secret.len() >= MIN_SECRET_LENGTH)
            .collect();
        let mut known = crate::realtime::lock_unpoisoned(&KNOWN_SECRETS);
        for secret in &secrets {
            *known.entry(secret.clone()).or_insert(0) += 1;
        }
        Self { secrets }
    }
}

impl Drop for SecretRegistration {
    fn drop(&mut self) {
        let mut known = crate::realtime::lock_unpoisoned(&KNOWN_SECRETS);
        for secret in &self.secrets {
            if let Some(count) = known.get_mut(secret) {
                *count -= 1;
                if *count == 0 {
                    known.remove(secret);
                }
            }
        }
    }
}

/// The userinfo of a URL the client holds, and its password, raw and decoded.
pub(crate) fn url_secrets(raw: &str) -> Vec<String> {
    userinfo_parts(raw)
        .into_iter()
        .flat_map(|part| {
            let decoded = urlencoding_decode(&part).ok();
            std::iter::once(part).chain(decoded)
        })
        .collect()
}

fn urlencoding_decode(text: &str) -> std::result::Result<String, ()> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| ())?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| ())?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

/// The exact userinfo of `raw` and its password: a user name alone is not
/// secret and too common to replace in text.
fn userinfo_parts(raw: &str) -> Vec<String> {
    let Some((_, rest)) = raw.split_once("://") else {
        return Vec::new();
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let Some(at) = authority.rfind('@') else {
        return Vec::new();
    };
    let userinfo = &authority[..at];
    if userinfo.is_empty() {
        return Vec::new();
    }
    let password = userinfo
        .split_once(':')
        .map_or("", |(_, password)| password);
    vec![userinfo.to_owned(), password.to_owned()]
}

/// The registered secrets and the userinfo of the proxies the environment
/// sets, longest first.
fn secrets_in_effect() -> Vec<String> {
    let mut secrets: Vec<String> = crate::realtime::lock_unpoisoned(&KNOWN_SECRETS)
        .keys()
        .cloned()
        .collect();
    for name in PROXY_ENV {
        if let Ok(proxy) = std::env::var(name) {
            secrets.extend(proxy_secrets(proxy.trim()));
        }
    }
    secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    secrets
}

/// The userinfo and password of a proxy URL from the environment, raw and
/// decoded, as [`url_secrets`] returns them.
fn proxy_secrets(proxy: &str) -> Vec<String> {
    url_secrets(proxy)
        .into_iter()
        .filter(|part| part.len() >= MIN_SECRET_LENGTH)
        .collect()
}

/// After each `://`, up to the next whitespace, drop everything up to the last
/// `@` (the userinfo, whatever it holds), and everything from the next `?` or
/// `#` on (the query and fragment). A URL [`url_for_error`] refuses is
/// replaced whole. The URL is not parsed, so a userinfo or
/// query holding parentheses or quotes is dropped whole.
fn strip_url_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut position = 0;
    while let Some(found) = text[position..].find("://") {
        let start = position + found + 3;
        let end = text[start..]
            .find(char::is_whitespace)
            .map_or(text.len(), |i| start + i);
        let mut token = &text[start..end];
        let separator = start - 3;
        let scheme = text[position..separator]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
            .map_or(position, |i| position + i + 1);
        if url_for_error(&text[scheme..end]) == "[REDACTED INVALID URL]" {
            // What the URL parser refuses stays refused: dropped whole.
            out.push_str(&text[position..scheme]);
            out.push_str("[REDACTED INVALID URL]");
            position = end;
            continue;
        }
        // Fail closed: the last `@` anywhere ends a userinfo, even one that
        // holds `?` or `#`.
        if let Some(at) = token.rfind('@') {
            token = &token[at + 1..];
        }
        let cut = token.find(['?', '#']).unwrap_or(token.len());
        out.push_str(&text[position..start]);
        out.push_str(&token[..cut]);
        position = end;
    }
    out.push_str(&text[position..]);
    out
}

fn redact_url_for_log(url: &url::Url) -> String {
    let mut redacted = url.clone();
    let _ = redacted.set_username("");
    let _ = redacted.set_password(None);
    redacted.to_string()
}

fn accept_plaintext(url: &url::Url, allow_insecure: bool, kind: &str) -> Result<()> {
    if allow_insecure || host_is_loopback(url) {
        tracing::warn!(
            url = %url_for_error(url.as_str()),
            "{kind} is plaintext; credentials or tokens may travel in the clear"
        );
        return Ok(());
    }
    Err(Error::validation(format!(
        "{kind} must use a TLS scheme unless the host is loopback or allow_insecure_http is set"
    )))
}

/// Validate an HTTP(S) endpoint. Remote `http://` requires `allow_insecure`.
pub fn validate_http_url(raw: &str, allow_insecure: bool) -> Result<url::Url> {
    let parsed =
        url::Url::parse(raw).map_err(|e| Error::validation(format!("invalid URL: {e}")))?;
    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" => {
            accept_plaintext(&parsed, allow_insecure, "http URL")?;
            Ok(parsed)
        }
        other => Err(Error::validation(format!(
            "URL must start with http:// or https://, got {other}"
        ))),
    }
}

/// Validate a WebSocket endpoint. Remote `ws://` requires `allow_insecure`.
pub fn validate_ws_url(raw: &str, allow_insecure: bool) -> Result<url::Url> {
    let parsed =
        url::Url::parse(raw).map_err(|e| Error::validation(format!("invalid ws_url: {e}")))?;
    match parsed.scheme() {
        "wss" => Ok(parsed),
        "ws" => {
            accept_plaintext(&parsed, allow_insecure, "ws_url")?;
            Ok(parsed)
        }
        other => Err(Error::validation(format!(
            "ws_url must start with ws:// or wss://, got {other}"
        ))),
    }
}

/// Shared transport handle used by all generated Connect clients.
pub type SharedTransport = GatewayTransport;

/// Type URL of the SDK-local Connect error detail that marks an API-gateway
/// rejection. It never travels on the wire; [`GatewayTransport`] attaches it
/// and [`crate::errors::map_connect_error`] reads it back.
pub(crate) const GATEWAY_REJECTION_TYPE: &str = "polyester.sdk.GatewayRejection";

/// Type URL of the SDK-local Connect error detail that marks a REST 403
/// problem refusing the operation, not the API key's credentials: a contract
/// code such as `SUBACCOUNT_READ_FORBIDDEN`. Its `debug` holds the `code` and
/// the request path as `endpoint`; [`crate::errors::map_connect_error`] reads
/// it into [`Error::PermissionDenied`].
pub(crate) const PERMISSION_REFUSAL_TYPE: &str = "polyester.sdk.PermissionRefusal";

/// Type URL of the SDK-local Connect error detail that marks a bare HTTP 404, a
/// plain 504 or a contract code at 501: a failed response whose body is not a
/// Connect error. The error's HTTP status is the response's.
pub(crate) const BARE_HTTP_ERROR_TYPE: &str = "polyester.sdk.BareHttpError";

/// Type URL of the SDK-local Connect error detail that marks an answer read by
/// its status alone (see `connect_reads`): nothing else of its body is kept.
/// It never leaves the transport.
const BY_STATUS_TYPE: &str = "polyester.sdk.ByStatus";

/// Type URL of the SDK-local Connect error detail that keeps the typed details
/// (in `debug`, a list) of a REST problem, which is read by its code: read
/// together with that reading, they can only take a refusal or a retry back
/// (see [`crate::errors::map_connect_error`]).
pub(crate) const BESIDE_TYPE: &str = "polyester.sdk.beside";

/// Type URL of the SDK-local Connect error detail that keeps the code a typed
/// detail of a 504 named (in `debug.code`), and whether another service named it
/// (`debug.foreign`). The 504 stays an unknown outcome whatever
/// it says; see [`crate::errors::answer_error_code`].
pub(crate) const DIAGNOSTIC_CODE_TYPE: &str = "polyester.sdk.diagnostic_code";

/// Type URL of the SDK-local Connect error detail that carries the
/// `rateLimit` object of a REST rate-limit problem, as sent, in `debug`.
/// [`crate::errors::map_connect_error`] reads it into the error's detail.
pub(crate) const RATE_LIMIT_PROBLEM_TYPE: &str = "polyester.sdk.rate_limit_problem";

/// Type URL of the SDK-local Connect error detail that carries the
/// `timestampWindow` object of a REST timestamp-skew problem, as sent, in
/// `debug`. [`crate::errors::map_connect_error`] reads it into the error.
pub(crate) const TIMESTAMP_WINDOW_PROBLEM_TYPE: &str = "polyester.sdk.timestamp_window_problem";

/// Type URL of the SDK-local Connect error detail that carries the
/// `historyAvailableFrom` member of a REST statement-history problem, as
/// sent, in `debug`. [`crate::errors::map_connect_error`] reads it into
/// [`crate::Error::statement_history_available_from`].
pub(crate) const STATEMENT_HISTORY_PROBLEM_TYPE: &str = "polyester.sdk.statement_history_problem";

/// Type URL of the SDK-local Connect error detail that carries the
/// `deadlineHorizon` member of a REST `REQUEST_TIMESTAMP_AHEAD` problem, as
/// sent, in `debug`. [`crate::errors::map_connect_error`] reads it into
/// [`crate::Error::deadline_horizon`].
pub(crate) const DEADLINE_HORIZON_PROBLEM_TYPE: &str = "polyester.sdk.deadline_horizon_problem";

/// Longest body excerpt kept in a bare HTTP error message.
const BARE_HTTP_ERROR_EXCERPT_CHARS: usize = 256;

/// [`HttpClient`] that keeps what Connect would lose from a failed response
/// that is not a Connect error.
///
/// - The API gateway rejects API-key requests before any service sees them,
///   with a plain JSON (or problem JSON) body such as
///   `401 {"code":"TIMESTAMP_SKEW"}`. Connect would keep only the HTTP status
///   and drop the code. This transport reports the code, so the rejection
///   maps to [`Error::TimestampSkew`] or [`Error::ApiKeyRejected`].
/// - A REST 403 problem whose contract code refuses the operation, such as
///   `SUBACCOUNT_READ_FORBIDDEN`, maps to [`Error::PermissionDenied`] with its
///   code and the request path: the key is valid, the operation is not allowed.
/// - An answer with no recognised code is reported by its real status, because a
///   gateway or an edge can send it too and it proves nothing about a mutation:
///   [`Error::Server`], or [`Error::RouteNotFound`] for a bare 404, rather than
///   Connect's guess from the status.
///
/// Every request it sends carries the
/// [`Polyester-SDK`](crate::user_agent::SDK_HEADER) header, and every answer,
/// a failed one included, is read for the update warning
/// ([`crate::update_warning`]) as its headers arrive, without changing it.
#[derive(Clone)]
pub struct GatewayTransport {
    inner: HttpClient,
    /// The decoders connectrpc itself applies to a `Content-Encoding` body.
    compression: CompressionRegistry,
    /// Whether this client's answers may log the update warning.
    update_warning: bool,
}

impl GatewayTransport {
    fn new(inner: HttpClient) -> Self {
        Self {
            inner,
            compression: CompressionRegistry::default(),
            update_warning: true,
        }
    }
}

/// Every answer is read whole here, a success as connectrpc reads a unary
/// answer, so a body cut short is caught as no answer.
type GatewayResponseBody = Full<Bytes>;

impl ClientTransport for GatewayTransport {
    type ResponseBody = GatewayResponseBody;
    type Error = ConnectError;

    fn send(
        &self,
        mut request: Request<ClientBody>,
    ) -> BoxFuture<'static, std::result::Result<Response<Self::ResponseBody>, ConnectError>> {
        crate::user_agent::insert_sdk_header(request.headers_mut());
        let update_warning = self.update_warning;
        let path = request.uri().path().to_owned();
        // The call's deadline, which connectrpc set from this budget just
        // before sending: a failed answer's body is read within it.
        let body_deadline = body_deadline(request.headers());
        let response = self.inner.send(request);
        let compression = self.compression.clone();
        Box::pin(async move {
            // A request that got no answer, such as a refused or reset
            // connection, is marked so: it is no server error.
            let response = response.await.map_err(no_answer)?;
            crate::update_warning::note(response.headers(), update_warning);
            let Some(body_type) = inspected_failure(&response) else {
                let (parts, body) = response.into_parts();
                let body = read_success(body).await.map_err(|e| {
                    no_answer(ConnectError::internal(format!(
                        "failed to read response body: {e}"
                    )))
                })?;
                return Ok(Response::from_parts(parts, Full::new(body)));
            };
            let (mut parts, body) = response.into_parts();
            // The answer's real status, captured here for every failed
            // answer as soon as its headers arrive, before its body is read:
            // a ConnectRPC error connectrpc decodes keeps it in its response
            // headers, where its code alone implies another, and an error
            // made here carries the same headers.
            parts.headers.insert(
                http::HeaderName::from_static(ANSWER_STATUS_HEADER),
                http::HeaderValue::from(parts.status.as_u16()),
            );
            // The called path, recorded the same way: it names the service
            // whose typed details the answer may be read by. Whatever the
            // server sent under this name is dropped.
            parts.headers.remove(ANSWER_PATH_HEADER);
            if let Ok(called) = http::HeaderValue::from_str(&path) {
                parts
                    .headers
                    .insert(http::HeaderName::from_static(ANSWER_PATH_HEADER), called);
            }
            let read = Limited::new(body, MAX_CONNECT_RESPONSE_BYTES).collect();
            let read = match body_deadline {
                Some(deadline) => tokio::time::timeout_at(deadline, read)
                    .await
                    .unwrap_or_else(|_| Err("the call's deadline passed".into())),
                None => read.await,
            };
            let body = match read {
                Ok(collected) => collected.to_bytes(),
                Err(e) => return Err(unreadable_answer(parts, &path, &e.to_string())),
            };
            // Classify the decoded body; an encoding this client cannot
            // decode leaves no readable Connect error, so it reads as empty.
            let decoded = match parts
                .headers
                .get(CONTENT_ENCODING)
                .and_then(|value| value.to_str().ok())
            {
                None => body.clone(),
                Some(encoding) => compression
                    .decompress_with_limit(
                        &encoding.trim().to_ascii_lowercase(),
                        body.clone(),
                        MAX_CONNECT_RESPONSE_BYTES,
                    )
                    .unwrap_or_default(),
            };
            if let Some(mut err) =
                classify_failed_response(parts.status, body_type, &decoded, &path)
            {
                err.set_response_headers(parts.headers.clone());
                return Err(err);
            }
            // Hand Connect the response exactly as received, encoding included.
            Ok(Response::from_parts(parts, Full::new(body)))
        })
    }
}

/// A success answer's body, read whole: at most one byte past
/// [`MAX_CONNECT_RESPONSE_BYTES`], so connectrpc still refuses a longer one by
/// its size, as it did reading it itself.
async fn read_success(body: Incoming) -> std::result::Result<Bytes, hyper::Error> {
    let mut body = std::pin::pin!(body);
    let mut read = bytes::BytesMut::new();
    while read.len() <= MAX_CONNECT_RESPONSE_BYTES {
        let Some(frame) = body.frame().await else {
            break;
        };
        if let Ok(data) = frame?.into_data() {
            read.extend_from_slice(&data);
        }
    }
    Ok(read.freeze())
}

/// Type URL of the SDK-local Connect error detail that marks a call that got
/// no complete HTTP answer: a request that failed before any answer, such as
/// a refused or reset connection, or a success answer whose body was cut
/// short. It never leaves the client; [`GatewayTransport`] attaches it and
/// [`crate::errors::map_connect_error`] reads it into [`Error::Transport`].
pub(crate) const NO_ANSWER_TYPE: &str = "polyester.sdk.NoAnswer";

fn no_answer(err: ConnectError) -> ConnectError {
    err.with_detail(ErrorDetail {
        type_url: NO_ANSWER_TYPE.into(),
        value: None,
        debug: None,
    })
}

/// Carries a failed answer's real HTTP status in the response headers of the
/// error made from it. The transport sets it on every failed answer; it never
/// leaves the client.
pub(crate) const ANSWER_STATUS_HEADER: &str = "polyester-sdk-answer-status";

/// Carries the called path (`/package.Service/Method`) of a failed answer, as
/// [`ANSWER_STATUS_HEADER`] carries its status.
pub(crate) const ANSWER_PATH_HEADER: &str = "polyester-sdk-answer-path";

/// What a failed answer's `Content-Type` says its body is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyType {
    /// Neither JSON nor a problem.
    Other,
    /// JSON or a problem (`application/problem+json`), but not with the
    /// exact content type a ConnectRPC error has.
    Json,
    /// `application/json`, alone or with `charset=utf-8`, exactly as written
    /// here, case included: the only content type the other SDKs decode a
    /// ConnectRPC error from.
    ConnectJson,
}

impl BodyType {
    fn is_json(self) -> bool {
        self != Self::Other
    }
}

/// For a failed response, what its body is; `None` for a success, which
/// is handed on as received (see `read_success`). Every other answer, a redirect included, is a
/// failed answer the transport reads and classifies itself.
fn inspected_failure<B>(response: &Response<B>) -> Option<BodyType> {
    if response.status().is_success() {
        return None;
    }
    let content_type = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    // The ConnectRPC content type is matched as sent, case included; JSON in
    // any case.
    let lowercase = content_type.to_ascii_lowercase();
    Some(
        if matches!(
            content_type,
            "application/json" | "application/json; charset=utf-8"
        ) {
            BodyType::ConnectJson
        } else if lowercase.starts_with("application/json")
            || lowercase.starts_with("application/problem+json")
        {
            BodyType::Json
        } else {
            BodyType::Other
        },
    )
}

/// How much earlier than the call's own deadline a failed answer's body
/// must be read, so that the error made from it, with the answer's
/// headers, is the call's error rather than connectrpc's bare deadline.
const BODY_DEADLINE_MARGIN: Duration = Duration::from_millis(20);

/// When reading a failed answer's body must stop: the call's budget, sent as
/// `connect-timeout-ms`, from now, less [`BODY_DEADLINE_MARGIN`]. connectrpc
/// started the same budget just before, so this is never after its deadline.
/// `None` when the call has no deadline.
fn body_deadline(headers: &http::HeaderMap) -> Option<tokio::time::Instant> {
    let budget = Duration::from_millis(
        headers
            .get("connect-timeout-ms")?
            .to_str()
            .ok()?
            .trim()
            .parse()
            .ok()?,
    );
    let margin = BODY_DEADLINE_MARGIN.min(budget / 4);
    Some(tokio::time::Instant::now() + budget.saturating_sub(margin))
}

/// The error for a failed answer whose body could not be read: cut short,
/// larger than [`MAX_CONNECT_RESPONSE_BYTES`], or still arriving at the
/// call's deadline. It reads by the answer's status, as an answer with no
/// readable body, and carries the answer's headers, so its status and
/// Retry-After ride along. A redirect reads as one.
fn unreadable_answer(parts: http::response::Parts, path: &str, reason: &str) -> ConnectError {
    let status = parts.status;
    let reason = format!("unreadable body: {reason}");
    let mut err = classify_failed_response(status, BodyType::Other, reason.as_bytes(), path)
        .unwrap_or_else(|| {
            // Statuses connectrpc reads by its own table.
            let code = match status.as_u16() {
                401 => ErrorCode::Unauthenticated,
                403 => ErrorCode::PermissionDenied,
                _ => ErrorCode::Unavailable,
            };
            ConnectError::new(code, bare_http_message(status, reason.as_bytes()))
                .with_http_status(status)
        });
    err.set_response_headers(parts.headers);
    err
}

/// The Connect error for a failed response that Connect would misreport, or
/// `None` for a Connect error body or any other failure, which Connect then
/// maps as usual.
fn classify_failed_response(
    status: StatusCode,
    body_type: BodyType,
    body: &[u8],
    path: &str,
) -> Option<ConnectError> {
    let mut err = classify_failed_response_inner(status, body_type, body, path)?;
    if let Some(beside) = details_beside(body) {
        err = err.with_detail(ErrorDetail {
            type_url: BESIDE_TYPE.into(),
            value: None,
            debug: Some(beside),
        });
    }
    let by_status = err.details.len();
    err.details
        .retain(|detail| detail.type_url != BY_STATUS_TYPE);
    if err.details.len() != by_status {
        return Some(err);
    }
    if let Some(problem) = crate::problem::decode_http_problem(body, status.as_u16()) {
        err = err.with_detail(ErrorDetail {
            type_url: HTTP_PROBLEM_TYPE.into(),
            value: None,
            debug: serde_json::to_value(problem).ok(),
        });
        // The service the request went to, which a REST problem's code
        // belongs to (crate::Error::is_retryable reads it).
        if let Some(service) = path.rsplit('/').nth(1).filter(|s| s.contains('.')) {
            err = err.with_detail(ErrorDetail {
                type_url: PROBLEM_SERVICE_TYPE.into(),
                value: None,
                debug: Some(serde_json::json!({ "service": service })),
            });
        }
    }
    // The claim a REST CLAIM_OUTCOME_UNKNOWN problem names, for
    // crate::Error::claim_id.
    if let Some(claim_id) = body_type
        .is_json()
        .then(|| serde_json::from_slice::<serde_json::Value>(body).ok())
        .flatten()
        .and_then(|value| value.get("claim_id")?.as_str().map(str::to_owned))
        .filter(|claim_id| !claim_id.is_empty())
    {
        err = err.with_detail(ErrorDetail {
            type_url: PROBLEM_CLAIM_ID_TYPE.into(),
            value: None,
            debug: Some(serde_json::json!({ "claim_id": claim_id })),
        });
    }
    Some(err)
}

/// The typed details of a REST problem, a body that names a REST code of its
/// own. Any other body that is no ConnectRPC error reads by its status alone.
fn details_beside(body: &[u8]) -> Option<serde_json::Value> {
    let mut body: serde_json::Value = serde_json::from_slice(body).ok()?;
    body.get("code")
        .and_then(serde_json::Value::as_str)
        .filter(|code| {
            crate::errors::is_rest_code(code) && !crate::errors::is_placeholder_code(code)
        })?;
    let details = body.get_mut("details")?.as_array_mut()?;
    details.retain(|detail| !detail.is_null());
    (!details.is_empty()).then(|| std::mem::take(details).into())
}

fn classify_failed_response_inner(
    status: StatusCode,
    body_type: BodyType,
    body: &[u8],
    path: &str,
) -> Option<ConnectError> {
    #[derive(Deserialize)]
    struct BodyDetail {
        #[serde(rename = "type")]
        type_url: Option<String>,
        value: Option<String>,
    }
    #[derive(Deserialize)]
    struct Body {
        code: Option<String>,
        title: Option<String>,
        detail: Option<String>,
        message: Option<String>,
        // A `null` detail is passed over here; see connect_reads.
        details: Option<Vec<Option<BodyDetail>>>,
        #[serde(rename = "rateLimit")]
        rate_limit: Option<serde_json::Value>,
        #[serde(rename = "timestampWindow")]
        timestamp_window: Option<serde_json::Value>,
        #[serde(rename = "historyAvailableFrom")]
        history_available_from: Option<serde_json::Value>,
        #[serde(rename = "deadlineHorizon")]
        deadline_horizon: Option<serde_json::Value>,
        violations: Option<serde_json::Value>,
    }
    let is_json = body_type.is_json();
    // A 504's body is read whatever its content type: it may name the
    // outcome it leaves unknown.
    let parsed = (is_json || status == StatusCode::GATEWAY_TIMEOUT)
        .then(|| serde_json::from_slice::<Body>(body).ok())
        .flatten();
    let history_available_from = parsed
        .as_ref()
        .and_then(|body| body.history_available_from.clone());
    let deadline_horizon = parsed
        .as_ref()
        .and_then(|body| body.deadline_horizon.clone());
    let code = parsed
        .as_ref()
        .and_then(|body| body.code.clone())
        .filter(|code| !code.is_empty() && !crate::errors::is_placeholder_code(code));
    let body_details: Vec<ErrorDetail> = parsed
        .as_ref()
        .and_then(|body| body.details.as_ref())
        .map(|details| {
            details
                .iter()
                .flatten()
                .map(|detail| ErrorDetail {
                    type_url: detail.type_url.clone().unwrap_or_default(),
                    value: detail.value.clone(),
                    debug: None,
                })
                .collect()
        })
        .unwrap_or_default();
    // The status never makes a refusal of an answer that carries one of these.
    let has_service_detail = body_details
        .iter()
        .any(|detail| crate::errors::detail_counts(path, detail));
    let body_message = parsed
        .as_ref()
        .and_then(|body| {
            [&body.message, &body.detail, &body.title]
                .into_iter()
                .flatten()
                .find(|message| !message.is_empty())
                .cloned()
        })
        .unwrap_or_else(|| bare_http_message(status, body));
    // A redirect is never followed: the request was not processed where it
    // was sent, and its Location is not repeated, since it may name anything.
    if status.is_redirection() {
        return Some(no_recognised_code_error(
            status,
            format!("HTTP {}: redirect not followed", status.as_u16()),
        ));
    }
    // A REST problem's code from an orders or triggers call (the triggers
    // service answers with the orders codes) that is one of the order codes
    // the contract marks final.
    let orders_call = path
        .rsplit('/')
        .nth(1)
        .and_then(|service| service.rsplit_once('.'))
        .is_some_and(|(package, _)| matches!(package, "orders.v1" | "triggers.v1"));
    let final_order_code = orders_call
        && code.as_deref().is_some_and(|code| {
            code.parse::<ErrorCode>().is_err() && crate::errors::final_resource_code(code)
        });
    // The HTTP status decides outcome certainty first. A 504 never proves a
    // refusal: the API answers it only where a write's outcome is unknown,
    // and an edge answers it for a request that may have reached the API. So
    // before any code, message or typed detail is read for a refusal, a 504
    // is an unknown outcome that safe reads retry: the outcome-unknown code
    // the answer names (a problem's code, its message when that is only such
    // a code, or an orders or claims detail's code), else
    // [`crate::Error::GatewayTimeout`], which keeps the code of a typed
    // detail. No body, a ConnectRPC code, a
    // retryable rate-limit, admission or authentication code, or a typed
    // detail included, changes that, with two exceptions read after the
    // unknown outcome: details of the called service that all stand under
    // every status (see crate::errors::details_stand_at_504), left to the
    // ConnectRPC mapping, and a final order code (see
    // crate::errors::final_resource_code) as the code of a problem from an
    // orders or triggers call.
    if status == StatusCode::GATEWAY_TIMEOUT {
        // A problem's code, and its message when that is only an outcome-unknown
        // code, rank with the typed details that come with it: one names the
        // outcome, in whatever order they came.
        let outcome_message = parsed
            .as_ref()
            .and_then(|body| body.message.as_deref())
            .map(str::trim)
            .filter(|message| message.ends_with("_OUTCOME_UNKNOWN"));
        let rest_code = code
            .as_deref()
            .filter(|code| crate::errors::is_rest_code(code));
        let codes: Vec<&str> = rest_code
            .into_iter()
            .chain(outcome_message)
            .filter(|_| !body_details.is_empty())
            .collect();
        let ranked = crate::errors::with_problem_codes(path, &codes, &body_details);
        let naming = crate::errors::naming_detail_at_504(path, &ranked);
        let outcome = match naming {
            Some(naming) => crate::errors::outcome_unknown_code(naming),
            None => rest_code
                .filter(|code| code.ends_with("_OUTCOME_UNKNOWN"))
                .or(outcome_message)
                .map(str::to_owned),
        };
        let message = parsed
            .as_ref()
            .and_then(|body| {
                [&body.detail, &body.title, &body.message]
                    .into_iter()
                    .flatten()
                    .find(|message| !message.is_empty())
                    .cloned()
            })
            .or_else(|| outcome.clone())
            .unwrap_or_else(|| bare_http_message(status, body));
        // A typed claims outcome-unknown detail travels as it is, so its
        // claim ID survives the 504 (see crate::errors::claim_error).
        if let Some(claim) = naming.filter(|detail| crate::errors::is_claim_outcome_unknown(detail))
        {
            return Some(
                ConnectError::new(ErrorCode::DeadlineExceeded, message)
                    .with_http_status(status)
                    .with_detail(claim.clone()),
            );
        }
        if let Some(outcome) = outcome {
            use crate::proto::orders::v1::{
                ErrorCode as OrderErrorCode, ErrorDetail as OrderErrorDetail,
            };
            let order_name = if outcome.starts_with("ERROR_CODE_") {
                outcome.clone()
            } else {
                format!("ERROR_CODE_{outcome}")
            };
            let err =
                ConnectError::new(ErrorCode::DeadlineExceeded, message).with_http_status(status);
            return Some(match OrderErrorCode::from_proto_name(&order_name) {
                Some(order_code) => err.with_detail(ErrorDetail::from_message(
                    "orders.v1.ErrorDetail",
                    &OrderErrorDetail {
                        code: order_code.into(),
                        ..Default::default()
                    },
                )),
                // A code newer than this SDK: the mapping reads it from the
                // message, as for a REST problem.
                None => {
                    ConnectError::new(ErrorCode::DeadlineExceeded, outcome).with_http_status(status)
                }
            });
        }
        // The ConnectRPC mapping reads the details that stand at a 504. Beside
        // any other detail, another service's included, or a REST problem's
        // own code, none does.
        let details_stand = crate::errors::details_stand_at_504(path, &body_details);
        if details_stand && !code.as_deref().is_some_and(crate::errors::is_rest_code) {
            return connect_reads(status, body_type, body);
        }
        if final_order_code && naming.is_none() && (details_stand || !has_service_detail) {
            let code = code.unwrap_or_default();
            let message = parsed
                .as_ref()
                .and_then(|body| {
                    [&body.detail, &body.title]
                        .into_iter()
                        .flatten()
                        .find(|message| !message.is_empty())
                        .cloned()
                })
                .unwrap_or_else(|| code.clone());
            return Some(rest_reading(
                status,
                message,
                "api",
                order_code_name(&code),
                None,
            ));
        }
        if code.as_deref() == Some("deadline_exceeded") {
            // ConnectRPC answers its own deadline_exceeded with 504: the
            // request's deadline passed, read as the deadline it is
            // ([`crate::Error::Transport`], an unknown outcome that reads
            // retry), whatever its message or detail says. The prefix keeps
            // a code-like message from reading as a refusal.
            return Some(with_diagnostic_code(
                ConnectError::new(
                    ErrorCode::DeadlineExceeded,
                    format!("deadline exceeded: {message}"),
                )
                .with_http_status(status),
                path,
                None,
                &ranked,
            ));
        }
        return Some(with_diagnostic_code(
            sdk_marked_error(
                ErrorCode::Unavailable,
                message,
                status,
                BARE_HTTP_ERROR_TYPE,
            ),
            path,
            rest_code.filter(|_| body_details.is_empty()),
            &ranked,
        ));
    }
    if let Some(code) = code {
        // Connect error codes are lowercase names such as `unimplemented`.
        if let Ok(connect_code) = code.parse::<ErrorCode>() {
            // The contract never uses these, and they say nothing a 401 or 403
            // doesn't already say better.
            let ambiguous = matches!(
                connect_code,
                ErrorCode::Unknown | ErrorCode::DataLoss | ErrorCode::Canceled
            );
            return (ambiguous && !has_service_detail)
                .then(|| refusal_by_status(status, &body_message))
                .flatten()
                .or_else(|| connect_reads(status, body_type, body));
        }
        // A REST problem names one code, read in the order the ConnectRPC
        // mapping reads an answer (crate::errors::map_connect_error); the
        // first step that applies decides.
        let message = parsed
            .as_ref()
            .and_then(|body| body.detail.clone().or_else(|| body.title.clone()))
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| code.clone());
        let order_name = if code.starts_with("ERROR_CODE_") {
            code.clone()
        } else {
            format!("ERROR_CODE_{code}")
        };
        let read = |reading: &str, named: String| {
            Some(rest_reading(status, message.clone(), reading, named, None))
        };
        // 1. An explicit unknown outcome, kept with its code.
        if code == "OUTCOME_UNKNOWN" {
            return read("server", code.clone());
        }
        if order_name.ends_with("_OUTCOME_UNKNOWN") {
            use crate::proto::orders::v1::{
                ErrorCode as OrderErrorCode, ErrorDetail as OrderErrorDetail,
            };
            let err = ConnectError::new(ErrorCode::DeadlineExceeded, message.clone())
                .with_http_status(status);
            return Some(match OrderErrorCode::from_proto_name(&order_name) {
                Some(order_code) => err.with_detail(ErrorDetail::from_message(
                    "orders.v1.ErrorDetail",
                    &OrderErrorDetail {
                        code: order_code.into(),
                        ..Default::default()
                    },
                )),
                None => ConnectError::new(ErrorCode::DeadlineExceeded, code.clone())
                    .with_http_status(status),
            });
        }
        let path_defines = crate::errors::path_package(path)
            .is_some_and(|package| crate::errors::package_defines(package, &code));
        // 2. A generic code of the called service: an unknown outcome at
        //    every status.
        if crate::errors::rest_generic_code(path, &code) {
            return read("server", crate::errors::path_code_name(path, &code));
        }
        // 3. At a 5xx, a code the called service does not define proves
        //    nothing, even when another service defines it. Every service
        //    answers the authentication codes.
        if status.is_server_error()
            && crate::errors::is_service_code_message(&code)
            && !path_defines
            && !crate::errors::is_auth_code(&code)
        {
            // Kept for diagnosis only.
            return Some(rest_reading(
                status,
                format!("{code}: {message}"),
                "server",
                order_code_name(&code),
                None,
            ));
        }
        // 4. A rate refusal by its code.
        if crate::errors::retryable_resource_code(&order_name) {
            use crate::proto::orders::v1::{
                ErrorCode as OrderErrorCode, ErrorDetail as OrderErrorDetail,
            };
            let rate_limit = parsed.as_ref().and_then(|body| body.rate_limit.clone());
            let mut err = ConnectError::new(ErrorCode::ResourceExhausted, message.clone())
                .with_http_status(status)
                .with_detail(ErrorDetail::from_message(
                    "orders.v1.ErrorDetail",
                    &OrderErrorDetail {
                        code: OrderErrorCode::from_proto_name(&order_name)?.into(),
                        ..Default::default()
                    },
                ));
            if let Some(rate_limit) = rate_limit {
                // A rate-limit problem's `rateLimit`, whichever side refused.
                err = err.with_detail(ErrorDetail {
                    type_url: RATE_LIMIT_PROBLEM_TYPE.into(),
                    value: None,
                    debug: Some(rate_limit),
                });
            }
            return Some(err);
        }
        if let Some((connect_code, auth_code)) = rest_auth_problem(&code).filter(|(_, auth)| {
            *auth == crate::proto::auth::v1::AuthErrorCode::AUTH_REPLAY_CAPACITY_EXHAUSTED
        }) {
            return Some(auth_problem(status, connect_code, auth_code, message));
        }
        // 5. A code whose reading the contract fixes: a final order code from
        //    an orders or triggers call, and ORDER_SEQUENCE_EXHAUSTED from any
        //    call that reaches here; a route that is not configured and
        //    authentication briefly unavailable at 503; a withdraw or internal
        //    transfer REQUEST_DEADLINE_EXCEEDED; and the claims payout delays.
        if final_order_code || order_name == "ERROR_CODE_ORDER_SEQUENCE_EXHAUSTED" {
            return read("api", order_name);
        }
        if status == StatusCode::SERVICE_UNAVAILABLE {
            if order_name == "ERROR_CODE_ACCOUNT_ROUTING_INVALID" {
                return read("api", order_name);
            }
            if code == crate::errors::auth_codes::TEMPORARILY_UNAVAILABLE {
                return Some(auth_problem(
                    status,
                    ErrorCode::Unavailable,
                    crate::proto::auth::v1::AuthErrorCode::AUTH_TEMPORARILY_UNAVAILABLE,
                    message,
                ));
            }
        }
        // This attempt was not committed in time, as its ConnectRPC detail
        // reads.
        if crate::errors::rest_attempt_refused(path, &code) {
            return read("api", crate::errors::path_code_name(path, &code));
        }
        if order_name == crate::errors::claim_codes::CLAIM_TEMPORARILY_UNAVAILABLE
            || order_name == crate::errors::claim_codes::CLAIM_PAYOUT_UNAVAILABLE
        {
            return read("api", order_name);
        }
        // 6. Any other code at 503: a refusal to retry later when 503 is the
        //    code's own status in the service that answered, else an unknown
        //    outcome. Any other code at 502: an unknown outcome.
        if status == StatusCode::SERVICE_UNAVAILABLE
            && crate::errors::is_service_code_message(&code)
        {
            let reading = if crate::errors::rest_unavailable_refusal(path, &code) {
                "admission"
            } else {
                "server"
            };
            return read(reading, crate::errors::path_code_name(path, &code));
        }
        if matches!(status.as_u16(), 502 | 503) && code == code.to_ascii_uppercase() {
            return read("server", crate::errors::path_code_name(path, &code));
        }
        // 6a. At 401 or 403, an orders or triggers code the contract says to
        //     retry whatever its status: a refusal that changed nothing, not
        //     a refused credential or operation.
        if orders_call
            && matches!(status.as_u16(), 401 | 403)
            && crate::errors::retryable_refusal_order_code(&order_name)
        {
            return read("api", order_name);
        }
        // 7. A timestamp skew, a locked owner role, a session required.
        if code == crate::errors::auth_codes::TIMESTAMP_SKEW
            || code == format!("AUTH_{}", crate::errors::auth_codes::TIMESTAMP_SKEW)
        {
            let mut err = gateway_rejection(
                StatusCode::UNAUTHORIZED,
                crate::errors::auth_codes::TIMESTAMP_SKEW.to_owned(),
            )?
            .with_http_status(status);
            if let Some(window) = parsed
                .as_ref()
                .and_then(|body| body.timestamp_window.clone())
            {
                err = err.with_detail(ErrorDetail {
                    type_url: TIMESTAMP_WINDOW_PROBLEM_TYPE.into(),
                    value: None,
                    debug: Some(window),
                });
            }
            return Some(err);
        }
        if let Some((connect_code, auth_code)) = rest_auth_problem(&code).filter(|(_, auth)| {
            *auth != crate::proto::auth::v1::AuthErrorCode::AUTH_TEMPORARILY_UNAVAILABLE
        }) {
            return Some(auth_problem(status, connect_code, auth_code, message));
        }
        // 8. At 401 or 403: a refused credential or operation.
        // A contract code that is no credential reason refuses the operation;
        // the API key itself was accepted.
        if status == StatusCode::FORBIDDEN
            && crate::errors::is_recognised_rest_code(&code)
            && !crate::errors::is_credential_refusal_code(&code)
        {
            return Some(
                ConnectError::new(ErrorCode::PermissionDenied, message)
                    .with_http_status(status)
                    .with_detail(ErrorDetail {
                        type_url: PERMISSION_REFUSAL_TYPE.into(),
                        value: None,
                        debug: Some(serde_json::json!({"code": code, "endpoint": path})),
                    }),
            );
        }
        if let Some(err) = gateway_rejection(status, code.clone()) {
            return Some(err);
        }
        let recognised = crate::errors::is_recognised_rest_code(&code);
        // 9. Field violations with a recognised code: a refusal that names
        //    what to fix.
        if recognised
            && let Some(violations) = parsed
                .as_ref()
                .and_then(|body| body.violations.clone())
                .filter(|violations| violations.as_array().is_some_and(|v| !v.is_empty()))
        {
            return Some(rest_reading(
                status,
                message,
                "api",
                crate::errors::rest_code_name(&code),
                Some(violations),
            ));
        }
        // 10. A recognised code at 501, then at any other 5xx.
        if recognised && status == StatusCode::NOT_IMPLEMENTED {
            return read("not_implemented", order_code_name(&code));
        }
        if recognised && status.is_server_error() {
            return read("server", crate::errors::path_code_name(path, &code));
        }
        // 11. A recognised code, or at a 4xx other than 401 and 403 any code
        //     in the contract's form that is no bare status name: the
        //     server's refusal, keeping the code as sent.
        let refusal = recognised
            || (status.is_client_error()
                && crate::errors::is_service_code_message(&code)
                && (status == StatusCode::TOO_MANY_REQUESTS
                    || !crate::errors::is_status_echo_code(&code)));
        if refusal {
            let mut err = rest_reading(
                status,
                message,
                "api",
                crate::errors::rest_code_name(&code),
                None,
            );
            // The REST code drops the enum's ERROR_CODE_ prefix.
            if code.trim_start_matches("ERROR_CODE_")
                == crate::errors::ledger_codes::STATEMENT_HISTORY_UNAVAILABLE
                    .trim_start_matches("ERROR_CODE_")
                && let Some(from) = history_available_from
            {
                err = err.with_detail(ErrorDetail {
                    type_url: STATEMENT_HISTORY_PROBLEM_TYPE.into(),
                    value: None,
                    debug: Some(from),
                });
            }
            if let Some(horizon) = deadline_horizon {
                err = err.with_detail(ErrorDetail {
                    type_url: DEADLINE_HORIZON_PROBLEM_TYPE.into(),
                    value: None,
                    debug: Some(horizon),
                });
            }
            return Some(err);
        }
        // 12. Anything else reads by its status: the code proves nothing and
        //     is kept for diagnosis only.
        let message = if message == code {
            code
        } else {
            format!("{code}: {message}")
        };
        return Some(no_recognised_code_error(status, message));
    }
    if status == StatusCode::GATEWAY_TIMEOUT {
        return Some(sdk_marked_error(
            ErrorCode::Unavailable,
            bare_http_message(status, body),
            status,
            BARE_HTTP_ERROR_TYPE,
        ));
    }
    if has_service_detail || !(status.is_client_error() || status.is_server_error()) {
        return connect_reads(status, body_type, body);
    }
    // Connect's status table already reads these correctly.
    if matches!(status.as_u16(), 401 | 403 | 429 | 502 | 503) {
        return connect_reads(status, body_type, body);
    }
    if status == StatusCode::NOT_FOUND
        && (!is_json || body.is_empty() || is_route_not_found_message(&body_message))
    {
        return Some(sdk_marked_error(
            ErrorCode::Unimplemented,
            bare_http_message(status, body),
            status,
            BARE_HTTP_ERROR_TYPE,
        ));
    }
    let mut err = no_recognised_code_error(status, body_message);
    // The error mapping names a typed code this SDK can't name, for diagnosis.
    for detail in body_details {
        if crate::errors::has_future_code(&detail) {
            err = err.with_detail(detail);
        }
    }
    Some(err)
}

/// The error of a 408 ConnectRPC error body, a JSON object, that connectrpc's
/// decoder would read by its status, as `deadline_exceeded`: one that names no
/// code it can parse, or whose fields it can't read. It is the error
/// connectrpc makes of it, its message and details included, with
/// connect-go's code for a 408, `unknown`. `None` for a body connectrpc reads
/// a code from.
fn unknown_408(body: &[u8]) -> Option<ConnectError> {
    #[derive(Deserialize)]
    struct Wire {
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        message: Option<String>,
        #[serde(default)]
        details: Vec<ErrorDetail>,
    }
    let mut err = match serde_json::from_slice::<Wire>(body) {
        Ok(wire)
            if wire
                .code
                .as_deref()
                .is_some_and(|code| code.parse::<ErrorCode>().is_ok()) =>
        {
            return None;
        }
        Ok(wire) => {
            let mut err = ConnectError::new(ErrorCode::Unknown, wire.message.unwrap_or_default());
            err.details = wire.details;
            err
        }
        Err(_) => ConnectError::new(
            ErrorCode::Unknown,
            format!("HTTP error 408: {}", String::from_utf8_lossy(body)),
        ),
    };
    // Read by its status: kept as it is (see classify_failed_response).
    err.details.push(ErrorDetail {
        type_url: BY_STATUS_TYPE.into(),
        value: None,
        debug: None,
    });
    Some(err)
}

/// An answer with no recognised code, by its status. A gateway or an edge can
/// send any of these, so none proves that a mutation was refused.
fn no_recognised_code_error(status: StatusCode, message: String) -> ConnectError {
    let code = match status.as_u16() {
        429 | 502 | 503 => ErrorCode::Unavailable,
        _ => ErrorCode::Internal,
    };
    ConnectError::new(code, message).with_http_status(status)
}

/// `None` to leave a failed answer to connectrpc's decoder, unless the other
/// SDKs read it differently. They decode a ConnectRPC error only from a body
/// with its exact content type (see [`BodyType::ConnectJson`]): any other
/// JSON object reads by its status alone, as a body connectrpc can't decode
/// does. A `null` detail makes a malformed answer whose outcome is unknown.
/// And they read a 408 that names no code by connect-go's status table, as
/// `unknown`, where connectrpc's reads it as `deadline_exceeded`.
fn connect_reads(status: StatusCode, body_type: BodyType, body: &[u8]) -> Option<ConnectError> {
    let object = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .filter(serde_json::Value::is_object)?;
    if body_type != BodyType::ConnectJson {
        let message = bare_http_message(status, body);
        let err = match status.as_u16() {
            404 => sdk_marked_error(
                ErrorCode::Unimplemented,
                message,
                status,
                BARE_HTTP_ERROR_TYPE,
            ),
            504 => sdk_marked_error(
                ErrorCode::Unavailable,
                message,
                status,
                BARE_HTTP_ERROR_TYPE,
            ),
            code => {
                let code = match code {
                    400 => ErrorCode::Internal,
                    401 => ErrorCode::Unauthenticated,
                    403 => ErrorCode::PermissionDenied,
                    429 | 502 | 503 => ErrorCode::Unavailable,
                    _ => ErrorCode::Unknown,
                };
                ConnectError::new(code, message).with_http_status(status)
            }
        };
        return Some(err.with_detail(ErrorDetail {
            type_url: BY_STATUS_TYPE.into(),
            value: None,
            debug: None,
        }));
    }
    if object
        .get("details")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|details| details.iter().any(serde_json::Value::is_null))
    {
        return Some(rest_reading(
            status,
            "an error answer with a null detail".to_owned(),
            "contract",
            String::new(),
            None,
        ));
    }
    if status == StatusCode::REQUEST_TIMEOUT {
        return unknown_408(body);
    }
    None
}

/// A REST problem read by the transport, carried to the error mapping:
/// `reading` names the kind (`server`, `admission`, `api` or
/// `not_implemented`), `code` the code and `violations` the problem's field
/// violations.
fn rest_reading(
    status: StatusCode,
    message: String,
    reading: &str,
    code: String,
    violations: Option<serde_json::Value>,
) -> ConnectError {
    let connect_code = match status.as_u16() {
        502..=504 => ErrorCode::Unavailable,
        501 => ErrorCode::Unimplemented,
        500.. => ErrorCode::Internal,
        _ => refusal_code_by_status(status),
    };
    let mut debug = serde_json::json!({ "reading": reading, "code": code });
    if let Some(violations) = violations {
        debug["violations"] = violations;
    }
    ConnectError::new(connect_code, message)
        .with_http_status(status)
        .with_detail(ErrorDetail {
            type_url: REST_READING_TYPE.into(),
            value: None,
            debug: Some(debug),
        })
}

/// A REST code as the orders service names it (`ERROR_CODE_POLICY_UNAVAILABLE`)
/// when the orders service defines it, else as sent.
fn order_code_name(code: &str) -> String {
    crate::errors::order_codes::from_status_code(code).unwrap_or_else(|| code.to_owned())
}

/// The ConnectRPC code of a REST refusal at a 4xx status.
fn refusal_code_by_status(status: StatusCode) -> ErrorCode {
    match status.as_u16() {
        400 | 413 | 422 => ErrorCode::InvalidArgument,
        404 => ErrorCode::NotFound,
        409 => ErrorCode::AlreadyExists,
        412 => ErrorCode::FailedPrecondition,
        429 => ErrorCode::ResourceExhausted,
        _ => ErrorCode::FailedPrecondition,
    }
}

/// The refusal a 401 or 403 makes on its status alone.
fn refusal_by_status(status: StatusCode, message: &str) -> Option<ConnectError> {
    let code = match status {
        StatusCode::UNAUTHORIZED => ErrorCode::Unauthenticated,
        StatusCode::FORBIDDEN => ErrorCode::PermissionDenied,
        _ => return None,
    };
    Some(ConnectError::new(code, message.to_owned()).with_http_status(status))
}

/// A router's own answer for a path it doesn't know.
fn is_route_not_found_message(message: &str) -> bool {
    matches!(
        message.trim().to_ascii_lowercase().as_str(),
        "not found" | "404 page not found" | "404 not found"
    )
}

fn bare_http_message(status: StatusCode, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let excerpt: String = text
        .trim()
        .chars()
        .take(BARE_HTTP_ERROR_EXCERPT_CHARS)
        .collect();
    if excerpt.is_empty() {
        format!("HTTP {}", status.as_u16())
    } else {
        format!("HTTP {}: {excerpt}", status.as_u16())
    }
}

/// The Connect error for an API-gateway rejection `code`, or `None` when the
/// status is not one the gateway uses for it.
fn gateway_rejection(status: StatusCode, code: String) -> Option<ConnectError> {
    let connect_code = if code == crate::errors::auth_codes::TIMESTAMP_SKEW {
        ErrorCode::Unauthenticated
    } else {
        match status {
            StatusCode::UNAUTHORIZED => ErrorCode::Unauthenticated,
            StatusCode::FORBIDDEN => ErrorCode::PermissionDenied,
            _ => return None,
        }
    };
    Some(sdk_marked_error(
        connect_code,
        code,
        status,
        GATEWAY_REJECTION_TYPE,
    ))
}

/// REST problem codes that ConnectRPC answers with an `auth.v1.AuthErrorDetail`,
/// with the Connect code it uses: a sub-account owner role lock (HTTP 412,
/// `failed_precondition`), an API key on a session-only method (HTTP 403,
/// `permission_denied`), the replay record's capacity (HTTP 429,
/// `resource_exhausted`) and authentication that is temporarily unavailable
/// (HTTP 503, `unavailable`), which the account endpoints answer too: it
/// refused the request before it was processed, so it is retryable.
fn rest_auth_problem(code: &str) -> Option<(ErrorCode, crate::proto::auth::v1::AuthErrorCode)> {
    use crate::errors::auth_codes;
    use crate::proto::auth::v1::AuthErrorCode;
    match code {
        auth_codes::SUBACCOUNT_OWNER_ROLE_LOCKED => Some((
            ErrorCode::FailedPrecondition,
            AuthErrorCode::AUTH_SUBACCOUNT_OWNER_ROLE_LOCKED,
        )),
        auth_codes::SESSION_KIND_NOT_ALLOWED => Some((
            ErrorCode::PermissionDenied,
            AuthErrorCode::AUTH_SESSION_KIND_NOT_ALLOWED,
        )),
        "REPLAY_CAPACITY_EXHAUSTED" | auth_codes::REPLAY_CAPACITY_EXHAUSTED => Some((
            ErrorCode::ResourceExhausted,
            AuthErrorCode::AUTH_REPLAY_CAPACITY_EXHAUSTED,
        )),
        auth_codes::TEMPORARILY_UNAVAILABLE => Some((
            ErrorCode::Unavailable,
            AuthErrorCode::AUTH_TEMPORARILY_UNAVAILABLE,
        )),
        _ => None,
    }
}

/// The Connect error ConnectRPC answers for `auth_code`, built from the REST
/// problem body so both shapes map to the same SDK error.
fn auth_problem(
    status: StatusCode,
    connect_code: ErrorCode,
    auth_code: crate::proto::auth::v1::AuthErrorCode,
    message: String,
) -> ConnectError {
    use crate::proto::auth::v1::AuthErrorDetail;
    let detail = AuthErrorDetail {
        code: auth_code.into(),
        message: message.clone(),
        ..Default::default()
    };
    ConnectError::new(connect_code, message)
        .with_http_status(status)
        .with_detail(ErrorDetail::from_message(
            "auth.v1.AuthErrorDetail",
            &detail,
        ))
}

/// `err`, a 504 to the call `path`, with the `code` of a REST problem without
/// details when it leaves the outcome unknown by itself, else the code `details`
/// name, if any, and
/// whether it is another service's ([`crate::errors::code_at_504`]): kept on the
/// error ([`DIAGNOSTIC_CODE_TYPE`]), whose outcome stays unknown.
fn with_diagnostic_code(
    err: ConnectError,
    path: &str,
    code: Option<&str>,
    details: &[ErrorDetail],
) -> ConnectError {
    let own = code
        .filter(|code| {
            crate::errors::rest_generic_code(path, code)
                || crate::errors::batch_backlogged(path, code)
        })
        .map(|code| (crate::errors::path_code_name(path, code), false));
    match own.or_else(|| crate::errors::code_at_504(path, details)) {
        Some((code, foreign)) => err.with_detail(ErrorDetail {
            type_url: DIAGNOSTIC_CODE_TYPE.to_owned(),
            value: None,
            debug: Some(serde_json::json!({ "code": code, "foreign": foreign })),
        }),
        None => err,
    }
}

fn sdk_marked_error(
    code: ErrorCode,
    message: String,
    status: StatusCode,
    marker: &str,
) -> ConnectError {
    ConnectError::new(code, message)
        .with_http_status(status)
        .with_detail(ErrorDetail {
            type_url: marker.to_owned(),
            value: None,
            debug: None,
        })
}

/// Owns HTTP client, Connect config, and optional credentials.
#[derive(Clone)]
pub struct Factory {
    pub config: Config,
    pub credentials: Option<Credentials>,
    transport: SharedTransport,
    connect_config: ClientConfig,
    /// Whether this client's answers may log the update warning.
    update_warning: bool,
    /// The userinfo of the API and WebSocket URLs, redacted while the factory
    /// or a clone of it lives.
    _url_secrets: Arc<SecretRegistration>,
}

impl Factory {
    pub fn new(config: Config, credentials: Option<Credentials>) -> Result<Self> {
        auth::validate_recv_window_ms(config.recv_window_ms)?;
        // Client-held secrets never reach an error's text (see redact_text).
        let url_secrets = Arc::new(SecretRegistration::new(
            url_secrets(&config.api_url)
                .into_iter()
                .chain(url_secrets(&config.ws_url)),
        ));
        let parsed = validate_http_url(&config.api_url, config.allow_insecure_http)?;
        if parsed.query().is_some() || parsed.fragment().is_some() {
            return Err(Error::validation(
                "api_url must not contain a query string or fragment",
            ));
        }
        // The same rule for ws_url: the realtime client sends it as configured
        // on every connect and reconnect, outside any signature.
        let ws = validate_ws_url(&config.ws_url, config.allow_insecure_http)?;
        if ws.query().is_some() || ws.fragment().is_some() {
            return Err(Error::validation(
                "ws_url must not contain a query string or fragment",
            ));
        }
        let uri: Uri = config
            .api_url
            .parse()
            .map_err(|e| Error::validation(format!("invalid api_url: {e}")))?;

        let transport = build_http_client(&config.api_url)?;

        let ua = HeaderValue::from_str(&user_agent())
            .map_err(|e| Error::validation(format!("invalid User-Agent header value: {e}")))?;
        let mut connect_config = ClientConfig::new(uri)
            .with_default_timeout(config.timeout)
            .with_default_max_message_size(MAX_CONNECT_RESPONSE_BYTES)
            .with_default_header(USER_AGENT, ua);

        if config.wire_format == WireFormat::Json {
            connect_config = connect_config.json();
        }

        Ok(Self {
            config,
            credentials,
            transport,
            connect_config,
            update_warning: true,
            _url_secrets: url_secrets,
        })
    }

    /// Whether this client's answers may log the update warning
    /// ([`crate::update_warning`]); on by default.
    pub(crate) fn with_update_warning(mut self, enabled: bool) -> Self {
        self.update_warning = enabled;
        self.transport.update_warning = enabled;
        self
    }

    pub(crate) fn transport(&self) -> SharedTransport {
        self.transport.clone()
    }

    pub(crate) fn connect_config(&self) -> ClientConfig {
        self.connect_config.clone()
    }

    /// [`Self::connect_config`] in the format `request` is sent in: the client
    /// of every call whose request has a `dry_run` field takes it. One that
    /// did not would send a binary dry run under a signature over its JSON,
    /// which the server refuses.
    pub(crate) fn connect_config_for<M: Serialize>(&self, request: &M) -> ClientConfig {
        match self.wire_format_for(request) {
            WireFormat::Binary => self.connect_config().proto(),
            WireFormat::Json => self.connect_config().json(),
        }
    }

    /// The format `request` is sent in: JSON for a dry run, whatever
    /// [`Config::wire_format`] says, and that format otherwise. See
    /// [`WireFormat`].
    pub fn wire_format_for<M: Serialize>(&self, request: &M) -> WireFormat {
        match self.config.wire_format {
            WireFormat::Binary if dry_run::is_set(request) => WireFormat::Json,
            format => format,
        }
    }

    /// The exact bytes Connect sends for `request`.
    fn request_body<M: Message + Serialize>(&self, request: &M) -> Result<Bytes> {
        match self.wire_format_for(request) {
            WireFormat::Binary => Ok(request.encode_to_bytes()),
            WireFormat::Json => connectrpc::JsonCodec::encode(request).map_err(|err| {
                if dry_run::is_set(request) {
                    dry_run::unsendable(&err)
                } else {
                    Self::map_error(err)
                }
            }),
        }
    }

    /// A transport like [`Self::transport`] with a connection pool of its
    /// own, so a read retried through it opens a new connection instead of
    /// queueing behind one that dropped or stalled.
    pub(crate) fn fresh_transport(&self) -> Result<SharedTransport> {
        let mut transport = build_http_client(&self.config.api_url)?;
        transport.update_warning = self.update_warning;
        Ok(transport)
    }

    pub fn require_credentials(&self) -> Result<&Credentials> {
        self.credentials
            .as_ref()
            .ok_or_else(|| Error::auth("This endpoint requires Polyester API-key credentials"))
    }

    pub fn map_error(err: ConnectError) -> Error {
        map_connect_error(err)
    }

    /// Build `CallOptions` with API-key signatures over the exact bytes that
    /// Connect will send in the request's format, [`Self::wire_format_for`]:
    /// a client that sends a dry run with these options must send it as JSON.
    pub fn sign_options<M: Message + Serialize>(
        &self,
        procedure: &str,
        request: &M,
    ) -> Result<CallOptions> {
        session_only::refuse_session_only(procedure)?;
        let creds = self.require_credentials()?;
        let body = self.request_body(request)?;
        let sign_url = auth::request_url(&self.config.api_url, procedure);
        let headers = creds.sign_request_with_recv_window(
            "POST",
            &sign_url,
            &body,
            None,
            self.config.recv_window_ms,
        )?;
        let mut opts = CallOptions::default().with_header(USER_AGENT, user_agent());
        for (k, v) in headers {
            opts = opts.with_header(k, v);
        }
        Ok(opts)
    }

    /// Async variant used by SDK network calls so timestamp-capacity
    /// backpressure never blocks a Tokio worker thread.
    ///
    /// The call's deadline, [`Config::timeout`], starts here, before signing:
    /// a wait for signing capacity spends it and ends at it with the error the
    /// call's own deadline gives, sending nothing, and the options give the
    /// call only the time left.
    pub async fn sign_options_async<M: Message + Serialize>(
        &self,
        procedure: &str,
        request: &M,
    ) -> Result<CallOptions> {
        // A session-only method can't be sent with an API key, or without
        // one: it needs a session, whatever the client's credentials.
        session_only::refuse_session_only(procedure)?;
        let deadline = tokio::time::Instant::now().checked_add(self.config.timeout);
        let creds = self.require_credentials()?;
        let body = self.request_body(request)?;
        let sign_url = auth::request_url(&self.config.api_url, procedure);
        let Some(headers) = creds
            .sign_request_with_recv_window_before(
                "POST",
                &sign_url,
                &body,
                self.config.recv_window_ms,
                deadline,
            )
            .await?
        else {
            return Err(call_deadline_exceeded(procedure));
        };
        let mut opts = CallOptions::default().with_header(USER_AGENT, user_agent());
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            if left.is_zero() {
                return Err(call_deadline_exceeded(procedure));
            }
            opts = opts.with_timeout(left);
        }
        for (k, v) in headers {
            opts = opts.with_header(k, v);
        }
        Ok(opts)
    }
}

/// The error a call's own deadline gives when it passes in flight
/// (connectrpc's client-side deadline), for a call whose deadline passed
/// before it was sent.
fn call_deadline_exceeded(procedure: &str) -> Error {
    Factory::map_error(ConnectError::deadline_exceeded(
        "client-side deadline exceeded",
    ))
    .for_procedure(procedure)
}

fn build_http_client(api_url: &str) -> Result<GatewayTransport> {
    if api_url.starts_with("https://") {
        Ok(GatewayTransport::new(HttpClient::with_tls(
            crate::tls::client_config()?,
        )))
    } else if api_url.starts_with("http://") {
        Ok(GatewayTransport::new(HttpClient::plaintext()))
    } else {
        Err(Error::validation(
            "api_url must start with http:// or https://",
        ))
    }
}

pub(crate) const HTTP_PROBLEM_TYPE: &str = "polyester.sdk.http_problem";
/// Carries a REST problem's reading from the transport to the error
/// mapping, in `debug`.
pub(crate) const REST_READING_TYPE: &str = "polyester.sdk.rest_reading";
/// Names the service a REST problem answered for, from the request path
/// (`orders.v1.OrdersService`), in `debug.service`.
pub(crate) const PROBLEM_SERVICE_TYPE: &str = "polyester.sdk.problem_service";
/// Marks the `claim_id` of a REST problem (a CLAIM_OUTCOME_UNKNOWN), in
/// `debug.claim_id`.
pub(crate) const PROBLEM_CLAIM_ID_TYPE: &str = "polyester.sdk.problem_claim_id";

#[cfg(test)]
mod combined_detail_tests;
#[cfg(test)]
mod typed_code_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::user_agent::user_agent;

    /// A 504 with a typed detail keeps the detail's code, whichever 504 branch
    /// reads it, and stays the gateway timeout it is, whose outcome is unknown.
    #[test]
    fn a_504_keeps_the_code_of_its_typed_detail() {
        use crate::proto::transfer::v1::{ErrorCode as TransferCode, ErrorDetail as Detail};
        use base64::Engine as _;
        let value = base64::engine::general_purpose::STANDARD_NO_PAD.encode(
            Detail {
                code: TransferCode::ERROR_CODE_SERVICE_UNAVAILABLE.into(),
                ..Default::default()
            }
            .encode_to_vec(),
        );
        for connect in ["deadline_exceeded", "unavailable"] {
            let body = serde_json::json!({
                "code": connect,
                "message": "try again",
                "details": [{"type": "transfer.v1.ErrorDetail", "value": value}],
            })
            .to_string();
            let err = classify_failed_response(
                StatusCode::GATEWAY_TIMEOUT,
                BodyType::ConnectJson,
                body.as_bytes(),
                "/transfer.v1.InternalTransferService/BatchCreateInternalTransfers",
            )
            .expect("a 504 is classified");
            assert_eq!(
                crate::errors::answer_error_code(&err).as_deref(),
                Some("ERROR_CODE_SERVICE_UNAVAILABLE"),
                "{connect}"
            );
            let mapped = crate::errors::map_connect_error(err);
            assert!(
                matches!(&mapped, Error::GatewayTimeout { code: Some(code), .. }
                    if code == "ERROR_CODE_SERVICE_UNAVAILABLE"),
                "{connect}: {mapped:?}"
            );
            assert!(mapped.mutation_outcome_unknown(), "{connect}: {mapped:?}");
        }
    }

    #[test]
    fn failed_responses_keep_their_status_and_gateway_code() {
        let classify = |status: u16, is_json: bool, body: &str| {
            classify_failed_response(
                StatusCode::from_u16(status).unwrap(),
                if is_json {
                    BodyType::ConnectJson
                } else {
                    BodyType::Other
                },
                body.as_bytes(),
                "/orders.v1.OrdersService/CreateOrder",
            )
        };
        let marker = |err: &ConnectError| {
            err.details
                .iter()
                .map(|d| d.type_url.clone())
                .collect::<Vec<_>>()
        };

        // Connect error bodies are left to Connect, with or without a message.
        assert!(classify(501, true, r#"{"code":"unimplemented"}"#).is_none());
        assert!(classify(404, true, r#"{"code":"not_found","message":"x"}"#).is_none());
        // Failures Connect maps correctly by status are left alone.
        assert!(classify(503, true, "{}").is_none());
        assert!(classify(401, false, "oops").is_none());
        // A status Connect would guess at is reported as it is.
        for (status, is_json, body) in [
            (500, true, "{}"),
            (500, true, r#"{"code":"INTERNAL_ERROR"}"#),
            (500, false, "oops"),
            (501, false, "Not Implemented"),
            (409, true, r#"{"message":"m"}"#),
        ] {
            let err = classify(status, is_json, body).expect("server error");
            assert_eq!(err.code, ErrorCode::Internal, "{status} {body}");
            assert_eq!(err.http_status().as_u16(), status);
        }
        assert_eq!(
            classify(503, true, r#"{"code":"MAINTENANCE"}"#)
                .unwrap()
                .code,
            ErrorCode::Unavailable
        );

        for (status, is_json, body, message) in [
            (404, false, "", "HTTP 404"),
            (404, true, "", "HTTP 404"),
            (404, false, "oops", "HTTP 404: oops"),
            (
                404,
                true,
                r#"{"message":"Not Found"}"#,
                r#"HTTP 404: {"message":"Not Found"}"#,
            ),
        ] {
            let err = classify(status, is_json, body).expect("bare HTTP error");
            assert_eq!(err.code, ErrorCode::Unimplemented);
            assert_eq!(err.http_status().as_u16(), status);
            assert_eq!(err.message.as_deref(), Some(message));
            assert_eq!(marker(&err), [BARE_HTTP_ERROR_TYPE]);
        }

        let skew = classify(401, true, r#"{"code":"TIMESTAMP_SKEW"}"#).unwrap();
        assert_eq!(
            (
                skew.code,
                skew.http_status().as_u16(),
                skew.message.as_deref()
            ),
            (ErrorCode::Unauthenticated, 401, Some("TIMESTAMP_SKEW"))
        );
        assert_eq!(
            marker(&skew),
            [
                GATEWAY_REJECTION_TYPE,
                HTTP_PROBLEM_TYPE,
                PROBLEM_SERVICE_TYPE
            ]
        );
        let denied = classify(403, true, r#"{"code":"IP_NOT_ALLOWED"}"#).unwrap();
        assert_eq!(denied.code, ErrorCode::PermissionDenied);
        // A JSON body is only read for its code when it is JSON: any other
        // reads by its status, as a body connectrpc can't decode does.
        let by_status = classify(401, false, r#"{"code":"TIMESTAMP_SKEW"}"#).unwrap();
        assert_eq!(by_status.code, ErrorCode::Unauthenticated);
        assert!(marker(&by_status).is_empty(), "{by_status:?}");

        // REST answers a sub-account owner role lock as a 412 problem; it
        // maps like the ConnectRPC answer.
        let locked = classify(
            412,
            true,
            r#"{"status":412,"code":"AUTH_SUBACCOUNT_OWNER_ROLE_LOCKED","title":"Subaccount Owner Role Locked"}"#,
        )
        .unwrap();
        assert_eq!(
            (locked.code, locked.http_status().as_u16()),
            (ErrorCode::FailedPrecondition, 412)
        );
        let mapped = crate::errors::map_connect_error(locked);
        assert!(mapped.is_subaccount_owner_role_locked(), "{mapped:?}");
        assert_eq!(mapped.to_string(), "Subaccount Owner Role Locked");
        assert!(!mapped.is_retryable());
    }

    #[test]
    fn connect_config_sets_polyester_user_agent() {
        let factory = Factory::new(
            Config {
                api_url: "http://127.0.0.1:9".into(),
                ..Default::default()
            },
            None,
        )
        .expect("factory");
        let config = factory.connect_config();
        let ua = config
            .default_headers()
            .get(USER_AGENT)
            .expect("User-Agent default header")
            .to_str()
            .expect("ascii");
        assert_eq!(ua, user_agent());
    }

    #[test]
    fn api_base_rejects_query_and_fragment_but_allows_local_http() {
        for api_url in [
            "https://api.example.test?x=1",
            "https://api.example.test/base?x=1",
            "https://api.example.test#fragment",
            "https://api.example.test/base#fragment",
        ] {
            let err = match Factory::new(
                Config {
                    api_url: api_url.into(),
                    ..Default::default()
                },
                None,
            ) {
                Ok(_) => panic!("query/fragment API base must fail before Connect joining"),
                Err(err) => err,
            };
            assert!(matches!(err, Error::Validation(_)), "{api_url}: {err}");
        }

        Factory::new(
            Config {
                api_url: "http://127.0.0.1:9".into(),
                ..Default::default()
            },
            None,
        )
        .expect("localhost HTTP remains supported");
    }

    #[test]
    fn factory_rejects_remote_plaintext_unless_opted_in() {
        let err = match Factory::new(
            Config {
                api_url: "http://api.example.test".into(),
                ..Default::default()
            },
            None,
        ) {
            Ok(_) => panic!("remote http must fail"),
            Err(err) => err,
        };
        assert!(matches!(err, Error::Validation(_)), "{err}");

        let err = match Factory::new(
            Config {
                api_url: "https://api.example.test".into(),
                ws_url: "ws://api.example.test".into(),
                ..Default::default()
            },
            None,
        ) {
            Ok(_) => panic!("remote ws must fail"),
            Err(err) => err,
        };
        assert!(matches!(err, Error::Validation(_)), "{err}");

        Factory::new(
            Config {
                api_url: "http://api.example.test".into(),
                ws_url: "ws://api.example.test".into(),
                allow_insecure_http: true,
                ..Default::default()
            },
            None,
        )
        .expect("explicit insecure opt-in");
    }
}

#[cfg(test)]
mod url_userinfo_tests {
    use super::{proxy_secrets, url_without_userinfo};

    #[test]
    fn url_for_error_keeps_only_scheme_host_and_port() {
        for (raw, want) in [
            (
                "https://api.example.test/v1/rt/token",
                "https://api.example.test",
            ),
            (
                "https://rpc.example.test/v2/fake-rpc-key",
                "https://rpc.example.test",
            ),
            ("http://[::1]:8545/v2/fake-rpc-key", "http://[::1]:8545"),
            (
                "https://fake-user:fake-password@api.example.test:8443/v1?token=fake-token#fake-fragment",
                "https://api.example.test:8443",
            ),
            ("mailto:fake-user@example.test", "[REDACTED INVALID URL]"),
            (
                "http://fake-user:fake-password@127.0.0.1:notaport/v1?token=fake-token",
                "[REDACTED INVALID URL]",
            ),
        ] {
            assert_eq!(super::url_for_error(raw), want, "{raw}");
        }
    }

    #[test]
    fn environment_proxy_userinfo_is_redacted_decoded() {
        let secrets =
            proxy_secrets("http://decoded%2Denv%2Duser:decoded%2Denv%2Dsecret%2DA73x@127.0.0.1:9");
        for secret in [
            "decoded-env-user:decoded-env-secret-A73x",
            "decoded-env-secret-A73x",
        ] {
            assert!(
                secrets.iter().any(|item| item == secret),
                "{secret} not in {secrets:?}"
            );
        }
    }

    #[test]
    fn url_without_userinfo_drops_only_userinfo() {
        for (raw, want) in [
            ("https://api.example.test/v1", "https://api.example.test/v1"),
            (
                "https://fake-user:fake-password-marker@api.example.test/v1",
                "https://api.example.test/v1",
            ),
            (
                "wss://fake-user@ws.example.test/c?x=1",
                "wss://ws.example.test/c?x=1",
            ),
            ("", ""),
            ("not a url", "not a url"),
            (
                "http://fake-user:fake-password-marker@127.0.0.1:notaport",
                "[REDACTED INVALID URL]",
            ),
        ] {
            assert_eq!(url_without_userinfo(raw), want, "{raw}");
        }
    }
}
