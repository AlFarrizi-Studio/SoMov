//! Portable HTTP request representation.

use std::fmt;
use std::time::Duration;

use http::HeaderValue;
use http::header::AsHeaderName;
use url::Url;
use zeroize::Zeroizing;

use crate::body::{HttpBody, SensitiveBody};
use crate::error::HttpTransportError;

/// Default per-request timeout used by [`HttpRequest::new`].
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Default maximum success response body accepted by a transport.
pub const DEFAULT_MAX_RESPONSE_BODY_BYTES: usize = 1024 * 1024;
/// Default prefix preserved from an oversized non-success response body.
pub const DEFAULT_ERROR_BODY_PREFIX_BYTES: usize = 16 * 1024;

/// HTTP method required by the audited provider flows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    /// `GET`.
    Get,
    /// `POST`.
    Post,
}

impl HttpMethod {
    /// Uppercase method spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// A query parameter value with optional sensitivity marking.
///
/// `Debug` redacts both variants. Sensitive values are zeroized when the request
/// is dropped, but the final `Url` handed to the transport may contain a plain
/// copy that SoMov cannot zeroize.
pub enum QueryValue {
    /// Ordinary query value.
    Plain(String),
    /// Sensitive query value with zeroize-on-drop storage.
    Sensitive(Zeroizing<String>),
}

impl QueryValue {
    /// Returns the query value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Plain(value) => value,
            Self::Sensitive(value) => value.as_str(),
        }
    }

    /// Returns true when the value is marked sensitive.
    #[must_use]
    pub const fn is_sensitive(&self) -> bool {
        matches!(self, Self::Sensitive(_))
    }
}

impl fmt::Debug for QueryValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QueryValue")
            .field("sensitive", &self.is_sensitive())
            .field("value", &"[REDACTED]")
            .finish()
    }
}

/// A portable HTTP request.
///
/// The request owns its URL, headers, query parameters, and optional body.
/// `Debug` redacts the query, headers, and body because provider requests can
/// carry tokens and client secrets.
pub struct HttpRequest {
    /// HTTP method.
    pub method: HttpMethod,
    /// Absolute request URL without appended query parameters.
    pub url: Url,
    /// Request headers. Values are owned and validated by `http`.
    pub headers: http::HeaderMap,
    /// Query parameters appended by the transport when building the final URL.
    pub query: Vec<(String, QueryValue)>,
    /// Optional request body.
    pub body: Option<HttpBody>,
    /// Per-request timeout enforced by the transport.
    pub timeout: Duration,
    /// Maximum accepted success (2xx) response body size.
    pub max_response_body_bytes: usize,
    /// Prefix preserved from an oversized non-success response body.
    pub error_body_prefix_bytes: usize,
}

impl HttpRequest {
    /// Creates a request with conservative defaults.
    #[must_use]
    pub fn new(method: HttpMethod, url: Url) -> Self {
        Self {
            method,
            url,
            headers: http::HeaderMap::new(),
            query: Vec::new(),
            body: None,
            timeout: DEFAULT_REQUEST_TIMEOUT,
            max_response_body_bytes: DEFAULT_MAX_RESPONSE_BODY_BYTES,
            error_body_prefix_bytes: DEFAULT_ERROR_BODY_PREFIX_BYTES,
        }
    }

    /// Creates a `GET` request.
    #[must_use]
    pub fn get(url: Url) -> Self {
        Self::new(HttpMethod::Get, url)
    }

    /// Creates a `POST` request.
    #[must_use]
    pub fn post(url: Url) -> Self {
        Self::new(HttpMethod::Post, url)
    }

    /// Sets the per-request timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets the maximum accepted success response body size.
    #[must_use]
    pub const fn with_max_response_body_bytes(mut self, max_bytes: usize) -> Self {
        self.max_response_body_bytes = max_bytes;
        self
    }

    /// Sets the prefix preserved from an oversized non-success response body.
    #[must_use]
    pub const fn with_error_body_prefix_bytes(mut self, max_bytes: usize) -> Self {
        self.error_body_prefix_bytes = max_bytes;
        self
    }
    /// Appends one query parameter.
    #[must_use]
    pub fn with_query(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.query
            .push((key.into(), QueryValue::Plain(value.into())));
        self
    }

    /// Appends one query parameter marked as sensitive.
    ///
    /// Debug output is redacted for all query parameters; the marker documents
    /// intent and enables zeroize-on-drop for the request-owned value.
    #[must_use]
    pub fn with_sensitive_query(
        mut self,
        key: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        self.query.push((
            key.into(),
            QueryValue::Sensitive(Zeroizing::new(value.into())),
        ));
        self
    }

    /// Appends several query parameters.
    #[must_use]
    pub fn with_query_pairs(mut self, pairs: impl IntoIterator<Item = (String, String)>) -> Self {
        self.query.extend(
            pairs
                .into_iter()
                .map(|(key, value)| (key, QueryValue::Plain(value))),
        );
        self
    }

    /// Inserts a validated header.
    #[must_use]
    pub fn with_header(mut self, name: http::HeaderName, value: HeaderValue) -> Self {
        self.headers.insert(name, value);
        self
    }

    /// Validates and inserts a header value.
    ///
    /// Returns [`HttpTransportError::InvalidHeaders`] when the value is not a
    /// legal HTTP header value (for example, it contains a newline).
    pub fn try_header(
        mut self,
        name: http::HeaderName,
        value: &str,
    ) -> Result<Self, HttpTransportError> {
        let value = HeaderValue::from_str(value).map_err(|_| HttpTransportError::InvalidHeaders)?;
        self.headers.insert(name, value);
        Ok(self)
    }

    /// Validates and inserts a header value marked as sensitive.
    ///
    /// The value's `http::HeaderValue` sensitivity flag is set, so `HeaderValue`
    /// and `HeaderMap` `Debug` output mask it. The header map still owns a copy
    /// that SoMov cannot zeroize.
    pub fn try_sensitive_header(
        mut self,
        name: http::HeaderName,
        value: &str,
    ) -> Result<Self, HttpTransportError> {
        let mut value =
            HeaderValue::from_str(value).map_err(|_| HttpTransportError::InvalidHeaders)?;
        value.set_sensitive(true);
        self.headers.insert(name, value);
        Ok(self)
    }

    /// Inserts `Authorization: Bearer <token>` without an intermediate ordinary
    /// `String`.
    ///
    /// The temporary buffer is zeroized immediately and the resulting header
    /// value is marked sensitive. The `HeaderValue` copy is owned by the header
    /// map and is not zeroized by SoMov.
    pub fn try_sensitive_bearer_auth(mut self, token: &str) -> Result<Self, HttpTransportError> {
        let mut buffer = Zeroizing::new(Vec::with_capacity(7 + token.len()));
        buffer.extend_from_slice(b"Bearer ");
        buffer.extend_from_slice(token.as_bytes());
        let mut value =
            HeaderValue::from_bytes(&buffer).map_err(|_| HttpTransportError::InvalidHeaders)?;
        value.set_sensitive(true);
        self.headers.insert(http::header::AUTHORIZATION, value);
        Ok(self)
    }

    /// Sets an ordinary request body.
    #[must_use]
    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = Some(HttpBody::plain(body));
        self
    }

    /// Sets a sensitive request body with zeroize-on-drop storage.
    #[must_use]
    pub fn with_sensitive_body(mut self, body: SensitiveBody) -> Self {
        self.body = Some(HttpBody::Sensitive(body));
        self
    }

    /// Returns the request body bytes.
    #[must_use]
    pub fn body_bytes(&self) -> Option<&[u8]> {
        self.body.as_ref().map(HttpBody::as_bytes)
    }

    /// Returns the final URL with query parameters appended.
    ///
    /// The result may contain sensitive query values and must not be logged.
    #[must_use]
    pub fn final_url(&self) -> Url {
        let mut url = self.url.clone();
        if !self.query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (key, value) in &self.query {
                pairs.append_pair(key, value.as_str());
            }
        }
        url
    }

    /// Returns a header value, if present and valid UTF-8.
    #[must_use]
    pub fn header_str(&self, name: impl AsHeaderName) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

impl fmt::Debug for HttpRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &format_args!("{}", redacted_url(&self.url)))
            .field(
                "headers",
                &format_args!("[{} header(s)]", self.headers.len()),
            )
            .field(
                "query",
                &format_args!("[{} parameter(s) redacted]", self.query.len()),
            )
            .field(
                "body",
                &format_args!("[{} byte(s) redacted]", self.body_len()),
            )
            .field("timeout", &self.timeout)
            .field("max_response_body_bytes", &self.max_response_body_bytes)
            .field("error_body_prefix_bytes", &self.error_body_prefix_bytes)
            .finish()
    }
}

impl HttpRequest {
    fn body_len(&self) -> usize {
        self.body.as_ref().map_or(0, HttpBody::len)
    }
}

fn redacted_url(url: &Url) -> String {
    let host = url.host_str().unwrap_or("<no-host>");
    format!("{}://{}{}", url.scheme(), host, url.path())
}

/// Encodes pairs as an `application/x-www-form-urlencoded` body.
#[must_use]
pub fn form_urlencoded_body(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.extend_pairs(pairs);
    serializer.finish().into_bytes()
}

#[cfg(test)]
mod tests {
    use http::HeaderName;
    use http::header;
    use zeroize::Zeroizing;

    use super::*;
    use crate::body::SensitiveBody;

    fn url() -> Url {
        Url::parse("https://api.example.test/v1/items").expect("url")
    }

    #[test]
    fn get_request_carries_method_url_query_headers_and_limits() {
        let request = HttpRequest::get(url())
            .with_timeout(Duration::from_secs(3))
            .with_max_response_body_bytes(1024)
            .with_error_body_prefix_bytes(64)
            .with_query("artist", "Example Artist")
            .with_query("limit", "10")
            .try_header(header::ACCEPT, "application/json")
            .expect("header");

        assert_eq!(request.method, HttpMethod::Get);
        assert_eq!(request.timeout, Duration::from_secs(3));
        assert_eq!(request.max_response_body_bytes, 1024);
        assert_eq!(request.error_body_prefix_bytes, 64);
        assert_eq!(request.header_str(header::ACCEPT), Some("application/json"));

        let final_url = request.final_url();
        let pairs: Vec<(String, String)> = final_url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            vec![
                ("artist".to_owned(), "Example Artist".to_owned()),
                ("limit".to_owned(), "10".to_owned())
            ]
        );
    }

    #[test]
    fn post_request_carries_body() {
        let request = HttpRequest::post(url()).with_body(form_urlencoded_body(&[
            ("grant_type", "client_credentials"),
            ("scope", "a b"),
        ]));
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(
            request.body_bytes(),
            Some(b"grant_type=client_credentials&scope=a+b".as_slice())
        );
    }

    #[test]
    fn sensitive_body_carries_bytes_and_is_marked() {
        let request = HttpRequest::post(url())
            .with_sensitive_body(SensitiveBody::new(b"client_secret=super-secret".to_vec()));
        assert_eq!(
            request.body_bytes(),
            Some(b"client_secret=super-secret".as_slice())
        );
        assert!(request.body.as_ref().is_some_and(HttpBody::is_sensitive));
    }

    #[test]
    fn invalid_header_value_is_rejected() {
        let result =
            HttpRequest::get(url()).try_header(HeaderName::from_static("x-test"), "bad\nvalue");
        assert!(matches!(result, Err(HttpTransportError::InvalidHeaders)));
    }

    #[test]
    fn valid_header_value_is_accepted() {
        let request = HttpRequest::get(url())
            .try_header(HeaderName::from_static("x-test"), "safe-value")
            .expect("header");
        assert_eq!(request.header_str("x-test"), Some("safe-value"));
    }

    #[test]
    fn ordinary_header_remains_non_sensitive() {
        let name = HeaderName::from_static("x-test");
        let request = HttpRequest::get(url())
            .try_header(name.clone(), "visible-value")
            .expect("header");
        let value = request.headers.get(&name).expect("header value");
        assert!(!value.is_sensitive());
        assert_eq!(format!("{value:?}"), "\"visible-value\"");

        let map_debug = format!("{:?}", request.headers);
        assert!(map_debug.contains("visible-value"));
        assert!(!map_debug.contains("Sensitive"));
    }

    #[test]
    fn sensitive_header_sets_flag_and_keeps_wire_value() {
        let name = HeaderName::from_static("x-user-auth-token");
        let request = HttpRequest::get(url())
            .try_sensitive_header(name.clone(), "super-secret")
            .expect("header");
        let value = request.headers.get(&name).expect("header value");
        assert!(value.is_sensitive());
        assert_eq!(value.as_bytes(), b"super-secret");
        assert_eq!(request.header_str(&name), Some("super-secret"));
    }

    #[test]
    fn sensitive_header_value_and_map_debug_are_masked() {
        let name = HeaderName::from_static("x-user-auth-token");
        let request = HttpRequest::get(url())
            .try_header(header::ACCEPT, "application/json")
            .expect("header")
            .try_sensitive_header(name.clone(), "super-secret")
            .expect("sensitive header");
        let value = request.headers.get(&name).expect("header value");
        let value_debug = format!("{value:?}");
        assert_eq!(value_debug, "Sensitive");
        assert!(!value_debug.contains("super-secret"));

        let map_debug = format!("{:?}", request.headers);
        assert!(!map_debug.contains("super-secret"));
        assert!(map_debug.contains("Sensitive"));
        assert!(map_debug.contains("application/json"));
    }

    #[test]
    fn sensitive_bearer_sets_flag_and_preserves_wire_value() {
        let request = HttpRequest::get(url())
            .try_sensitive_bearer_auth("super-secret")
            .expect("bearer");
        let value = request
            .headers
            .get(header::AUTHORIZATION)
            .expect("authorization header");
        assert!(value.is_sensitive());
        assert_eq!(value.as_bytes(), b"Bearer super-secret");
        assert_eq!(
            request.header_str(header::AUTHORIZATION),
            Some("Bearer super-secret")
        );
        assert_eq!(format!("{value:?}"), "Sensitive");
        assert!(!format!("{:?}", request.headers).contains("super-secret"));
    }

    #[test]
    fn sensitive_header_rejects_invalid_value() {
        let result = HttpRequest::get(url())
            .try_sensitive_header(HeaderName::from_static("x-user-auth-token"), "bad\nvalue");
        assert!(matches!(result, Err(HttpTransportError::InvalidHeaders)));
    }

    #[test]
    fn debug_redacts_sensitive_query_headers_and_body() {
        let request = HttpRequest::post(url())
            .with_sensitive_query("user_auth_token", "super-secret-token")
            .try_sensitive_header(
                HeaderName::from_static("x-user-auth-token"),
                "super-secret-token",
            )
            .expect("header")
            .try_sensitive_bearer_auth("super-secret-token")
            .expect("bearer")
            .with_sensitive_body(SensitiveBody::new(
                b"client_secret=super-secret-token".to_vec(),
            ));

        let debug = format!("{request:?}");
        assert!(!debug.contains("super-secret-token"));
        assert!(!debug.contains("client_secret"));
        assert!(!debug.contains("user_auth_token"));
        assert!(!debug.contains("Bearer"));
        assert!(debug.contains("redacted") || debug.contains("REDACTED"));
    }

    #[test]
    fn sensitive_markers_do_not_change_wire_format() {
        let request = HttpRequest::get(url())
            .with_query("app_id", "app-id")
            .with_sensitive_query("user_auth_token", "old-token")
            .try_sensitive_header(HeaderName::from_static("x-app-id"), "app-id")
            .expect("header")
            .try_sensitive_bearer_auth("tidal-token")
            .expect("bearer");

        assert_eq!(request.query[0].1.as_str(), "app-id");
        assert_eq!(request.query[1].1.as_str(), "old-token");
        assert!(request.query[1].1.is_sensitive());
        assert_eq!(
            request.header_str(HeaderName::from_static("x-app-id")),
            Some("app-id")
        );
        assert_eq!(
            request.header_str(header::AUTHORIZATION),
            Some("Bearer tidal-token")
        );

        let final_url = request.final_url();
        let pairs: Vec<(String, String)> = final_url.query_pairs().into_owned().collect();
        assert_eq!(
            pairs,
            vec![
                ("app_id".to_owned(), "app-id".to_owned()),
                ("user_auth_token".to_owned(), "old-token".to_owned())
            ]
        );
    }

    #[test]
    fn query_value_debug_is_redacted_for_both_variants() {
        for value in [
            QueryValue::Plain("super-secret-query".to_owned()),
            QueryValue::Sensitive(Zeroizing::new("super-secret-query".to_owned())),
        ] {
            let debug = format!("{value:?}");
            assert!(!debug.contains("super-secret-query"));
            assert!(debug.contains("REDACTED"));
        }
    }

    #[test]
    fn bearer_auth_rejects_invalid_token_bytes() {
        let result = HttpRequest::get(url()).try_sensitive_bearer_auth("bad\nvalue");
        assert!(matches!(result, Err(HttpTransportError::InvalidHeaders)));
    }

    #[test]
    fn form_body_encodes_reserved_characters() {
        let body = form_urlencoded_body(&[("value", "a b&c=d")]);
        assert_eq!(String::from_utf8(body).expect("utf8"), "value=a+b%26c%3Dd");
    }
}
