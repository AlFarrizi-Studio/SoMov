//! Portable HTTP response representation.

use std::fmt;

use http::HeaderMap;
use http::StatusCode;
use http::header::RETRY_AFTER;

/// A portable HTTP response.
///
/// `Debug` never prints the body or header values because provider responses
/// can contain access tokens.
pub struct HttpResponse {
    /// HTTP status code.
    pub status: StatusCode,
    /// Response headers.
    pub headers: HeaderMap,
    /// Response body bytes read up to the configured limit.
    pub body: Vec<u8>,
    /// True when the body was longer than the configured limit and only a
    /// bounded prefix was preserved. Success responses must not be truncated;
    /// transports reject those with [`crate::HttpTransportError::ResponseTooLarge`].
    pub truncated: bool,
}

impl HttpResponse {
    /// Creates a response.
    #[must_use]
    pub fn new(status: StatusCode, headers: HeaderMap, body: Vec<u8>, truncated: bool) -> Self {
        Self {
            status,
            headers,
            body,
            truncated,
        }
    }

    /// Parses `Retry-After` as seconds, clamped to 1..=60.
    ///
    /// Returns 5 seconds when the header is absent or malformed, matching the
    /// provider rate-limit policy established in M2/M3.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn retry_after_seconds(&self) -> u64 {
        self.headers
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<f64>().ok())
            .map_or(5, |seconds| seconds.clamp(1.0, 60.0).round() as u64)
    }

    /// Returns the body as lossy UTF-8 for bounded error classification.
    #[must_use]
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &format!("[{} header(s)]", self.headers.len()))
            .field("body", &format!("[{} byte(s) redacted]", self.body.len()))
            .field("truncated", &self.truncated)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use http::HeaderValue;
    use http::header;

    use super::*;

    #[test]
    fn status_and_headers_are_preserved() {
        let response =
            HttpResponse::new(StatusCode::NOT_FOUND, HeaderMap::new(), Vec::new(), false);
        assert_eq!(response.status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn retry_after_parses_and_clamps() {
        for (header, expected) in [
            (Some("7"), 7),
            (Some("0"), 1),
            (Some("120"), 60),
            (Some("abc"), 5),
            (None, 5),
        ] {
            let mut headers = HeaderMap::new();
            if let Some(value) = header {
                headers.insert(
                    header::RETRY_AFTER,
                    HeaderValue::from_str(value).expect("header"),
                );
            }
            let response = HttpResponse::new(StatusCode::OK, headers, Vec::new(), false);
            assert_eq!(response.retry_after_seconds(), expected, "{header:?}");
        }
    }

    #[test]
    fn debug_redacts_body() {
        let response = HttpResponse::new(
            StatusCode::OK,
            HeaderMap::new(),
            b"access_token=super-secret".to_vec(),
            false,
        );
        let debug = format!("{response:?}");
        assert!(!debug.contains("super-secret"));
        assert!(debug.contains("redacted"));
    }

    #[test]
    fn body_text_is_lossy() {
        let response = HttpResponse::new(
            StatusCode::BAD_REQUEST,
            HeaderMap::new(),
            vec![0xff, b'o', b'k'],
            true,
        );
        assert!(response.body_text().contains("ok"));
        assert!(response.truncated);
    }
}
