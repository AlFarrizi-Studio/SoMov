//! Sanitized HTTP transport errors.
//!
//! Variants never carry response bodies, request URLs, headers, tokens, or
//! credentials. Callers may log the variant itself without leaking secrets.

use thiserror::Error;

/// Failure returned by an [`crate::HttpTransport`] implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum HttpTransportError {
    /// The request exceeded its configured timeout.
    #[error("request timed out")]
    Timeout,
    /// The network connection failed or was interrupted.
    #[error("network failure")]
    Network,
    /// The request could not be constructed.
    #[error("invalid request")]
    InvalidRequest,
    /// The URL was not an absolute HTTP(S) URL or contained user information.
    #[error("invalid URL")]
    InvalidUrl,
    /// The response body exceeded the configured limit.
    #[error("response body exceeded the configured size limit")]
    ResponseTooLarge,
    /// A header name or value was invalid.
    #[error("invalid HTTP header")]
    InvalidHeaders,
    /// The transport could not be configured.
    #[error("transport configuration error")]
    Configuration,
    /// The transport does not support the requested operation.
    #[error("unsupported transport operation")]
    UnsupportedOperation,
}

impl HttpTransportError {
    /// Returns true when the error is transient and a bounded retry is safe.
    #[must_use]
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Timeout | Self::Network)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_timeout_and_network_are_retryable() {
        assert!(HttpTransportError::Timeout.is_retryable());
        assert!(HttpTransportError::Network.is_retryable());
        for error in [
            HttpTransportError::InvalidRequest,
            HttpTransportError::InvalidUrl,
            HttpTransportError::ResponseTooLarge,
            HttpTransportError::InvalidHeaders,
            HttpTransportError::Configuration,
            HttpTransportError::UnsupportedOperation,
        ] {
            assert!(!error.is_retryable(), "{error:?}");
        }
    }

    #[test]
    fn debug_and_display_are_sanitized() {
        let error = HttpTransportError::Network;
        let text = format!("{error:?} {error}");
        assert!(!text.contains("http"));
        assert!(!text.contains("token"));
        assert!(!text.contains("secret"));
    }
}
