//! BitChord error, status, and authentication-challenge contract helpers.
//!
//! Error bodies never include provider credentials, JWTs, proofs, or signed
//! URLs. Callers map resolver failures through [`ProtocolError::from`] and then
//! use [`ProtocolError::error_body`], [`ProtocolError::status_code`], and the
//! optional `WWW-Authenticate`/`Retry-After` helpers.

use serde::{Deserialize, Serialize};
use somov_core::{DeliveryError, ProviderError, SoMovError};
use thiserror::Error;

/// Authentication realm used by BitChord addon challenges.
pub const AUTH_REALM: &str = "bitchord-addons";
/// Authentication scheme used by BitChord addon challenges.
pub const AUTH_SCHEME: &str = "BitChord";
/// Maximum accepted length of an authentication challenge description.
pub const MAX_AUTH_DESCRIPTION_LEN: usize = 256;

/// Error labels accepted in a BitChord `WWW-Authenticate` challenge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthErrorCode {
    /// No token was supplied.
    Missing,
    /// The token is past its expiry window.
    Expired,
    /// The token is malformed or its signature is invalid.
    InvalidToken,
    /// The device proof is malformed or its signature is invalid.
    InvalidProof,
    /// The device proof timestamp is outside the accepted window.
    StaleProof,
    /// JWKS or verifier state is temporarily unavailable.
    Unavailable,
}

impl AuthErrorCode {
    /// Stable challenge label used in `WWW-Authenticate`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Expired => "expired",
            Self::InvalidToken => "invalid_token",
            Self::InvalidProof => "invalid_proof",
            Self::StaleProof => "stale_proof",
            Self::Unavailable => "unavailable",
        }
    }

    const fn default_description(self) -> &'static str {
        match self {
            Self::Missing => "authentication token is required",
            Self::Expired => "authentication token has expired",
            Self::InvalidToken => "authentication token is invalid",
            Self::InvalidProof => "device proof is invalid",
            Self::StaleProof => "device proof is stale",
            Self::Unavailable => "authentication is temporarily unavailable",
        }
    }
}

impl std::fmt::Display for AuthErrorCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A sanitized BitChord authentication challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthChallenge {
    code: AuthErrorCode,
    description: String,
}

impl AuthChallenge {
    /// Creates a challenge with a sanitized, bounded description.
    ///
    /// Control characters are removed, quotes and backslashes are neutralized,
    /// and the description is truncated to [`MAX_AUTH_DESCRIPTION_LEN`].
    #[must_use]
    pub fn new(code: AuthErrorCode, description: &str) -> Self {
        let description = sanitize_header_text(description);
        let description = description.trim();
        let description = if description.is_empty() {
            code.default_description().to_owned()
        } else {
            description.to_owned()
        };
        Self { code, description }
    }

    /// Creates a challenge with the default description for `code`.
    #[must_use]
    pub fn for_code(code: AuthErrorCode) -> Self {
        Self::new(code, code.default_description())
    }

    /// Challenge error code.
    #[must_use]
    pub const fn code(&self) -> AuthErrorCode {
        self.code
    }

    /// Sanitized human-readable challenge description.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Complete `WWW-Authenticate` header value.
    #[must_use]
    pub fn header_value(&self) -> String {
        format!(
            "{AUTH_SCHEME} realm=\"{AUTH_REALM}\", error=\"{}\", error_description=\"{}\"",
            self.code.as_str(),
            self.description
        )
    }
}

impl std::fmt::Display for AuthChallenge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.header_value())
    }
}

/// JSON error envelope recommended by the BitChord addon contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    /// Stable error category.
    pub error: String,
    /// Stable machine-readable code.
    pub code: String,
    /// Sanitized human-readable message.
    pub message: String,
}

/// Protocol-level failure with a BitChord HTTP status.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProtocolError {
    /// Invalid request input.
    #[error("{message}")]
    BadRequest {
        /// Stable machine-readable code.
        code: &'static str,
        /// Sanitized message.
        message: String,
    },
    /// BitChord host authentication failed.
    #[error("{0}")]
    Unauthorized(AuthChallenge),
    /// Playback, quality, or capability is not supported.
    #[error("{message}")]
    Forbidden {
        /// Stable machine-readable code.
        code: &'static str,
        /// Sanitized message.
        message: String,
    },
    /// No matching track or resource exists.
    #[error("{message}")]
    NotFound {
        /// Stable machine-readable code.
        code: &'static str,
        /// Sanitized message.
        message: String,
    },
    /// The HTTP method is not supported.
    #[error("method not allowed")]
    MethodNotAllowed,
    /// The provider asked the caller to slow down.
    #[error("provider rate limit reached; retry after {retry_after_seconds}s")]
    RateLimited {
        /// Seconds to wait before the next attempt.
        retry_after_seconds: u64,
    },
    /// An upstream response could not be trusted.
    #[error("{message}")]
    BadGateway {
        /// Stable machine-readable code.
        code: &'static str,
        /// Sanitized message.
        message: String,
    },
    /// A required provider or authentication service is unavailable.
    #[error("{message}")]
    ServiceUnavailable {
        /// Stable machine-readable code.
        code: &'static str,
        /// Sanitized message.
        message: String,
    },
    /// An unexpected sanitized server failure.
    #[error("{message}")]
    Internal {
        /// Stable machine-readable code.
        code: &'static str,
        /// Sanitized message.
        message: String,
    },
}

impl ProtocolError {
    /// Creates a `400 Bad Request` error.
    #[must_use]
    pub fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::BadRequest {
            code,
            message: message.into(),
        }
    }

    /// Creates a `401 Unauthorized` error with a BitChord challenge.
    #[must_use]
    pub fn unauthorized(challenge: AuthChallenge) -> Self {
        Self::Unauthorized(challenge)
    }

    /// Creates a `403 Forbidden` error.
    #[must_use]
    pub fn forbidden(code: &'static str, message: impl Into<String>) -> Self {
        Self::Forbidden {
            code,
            message: message.into(),
        }
    }

    /// Creates a `404 Not Found` error.
    #[must_use]
    pub fn not_found(code: &'static str, message: impl Into<String>) -> Self {
        Self::NotFound {
            code,
            message: message.into(),
        }
    }

    /// Creates a `429 Too Many Requests` error.
    #[must_use]
    pub const fn rate_limited(retry_after_seconds: u64) -> Self {
        Self::RateLimited {
            retry_after_seconds,
        }
    }

    /// Creates a `502 Bad Gateway` error.
    #[must_use]
    pub fn bad_gateway(code: &'static str, message: impl Into<String>) -> Self {
        Self::BadGateway {
            code,
            message: message.into(),
        }
    }

    /// Creates a `503 Service Unavailable` error.
    #[must_use]
    pub fn service_unavailable(code: &'static str, message: impl Into<String>) -> Self {
        Self::ServiceUnavailable {
            code,
            message: message.into(),
        }
    }

    /// Creates a sanitized `500 Internal Server Error`.
    #[must_use]
    pub fn internal(code: &'static str, message: impl Into<String>) -> Self {
        Self::Internal {
            code,
            message: message.into(),
        }
    }

    /// HTTP status code for this failure.
    #[must_use]
    pub const fn status_code(&self) -> u16 {
        match self {
            Self::BadRequest { .. } => 400,
            Self::Unauthorized(_) => 401,
            Self::Forbidden { .. } => 403,
            Self::NotFound { .. } => 404,
            Self::MethodNotAllowed => 405,
            Self::RateLimited { .. } => 429,
            Self::BadGateway { .. } => 502,
            Self::ServiceUnavailable { .. } => 503,
            Self::Internal { .. } => 500,
        }
    }

    /// Stable machine-readable code used in the JSON envelope.
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::BadRequest { code, .. }
            | Self::Forbidden { code, .. }
            | Self::NotFound { code, .. }
            | Self::BadGateway { code, .. }
            | Self::ServiceUnavailable { code, .. }
            | Self::Internal { code, .. } => code,
            Self::Unauthorized(challenge) => challenge.code().as_str(),
            Self::MethodNotAllowed => "method_not_allowed",
            Self::RateLimited { .. } => "rate_limited",
        }
    }

    /// Sanitized message used in the JSON envelope.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::BadRequest { message, .. }
            | Self::Forbidden { message, .. }
            | Self::NotFound { message, .. }
            | Self::BadGateway { message, .. }
            | Self::ServiceUnavailable { message, .. }
            | Self::Internal { message, .. } => message.clone(),
            Self::Unauthorized(challenge) => challenge.description().to_owned(),
            Self::MethodNotAllowed => "method not allowed".to_owned(),
            Self::RateLimited {
                retry_after_seconds,
            } => format!("provider rate limit reached; retry after {retry_after_seconds}s"),
        }
    }

    /// Stable error category used in the JSON envelope.
    #[must_use]
    pub const fn error_name(&self) -> &'static str {
        match self {
            Self::BadRequest { .. } => "bad_request",
            Self::Unauthorized(_) => "unauthorized",
            Self::Forbidden { .. } => "forbidden",
            Self::NotFound { .. } => "not_found",
            Self::MethodNotAllowed => "method_not_allowed",
            Self::RateLimited { .. } => "rate_limited",
            Self::BadGateway { .. } => "bad_gateway",
            Self::ServiceUnavailable { .. } => "service_unavailable",
            Self::Internal { .. } => "internal_error",
        }
    }

    /// Builds the JSON error envelope.
    #[must_use]
    pub fn error_body(&self) -> ErrorBody {
        ErrorBody {
            error: self.error_name().to_owned(),
            code: self.code().to_owned(),
            message: self.message(),
        }
    }

    /// `WWW-Authenticate` value for authentication failures.
    #[must_use]
    pub fn www_authenticate(&self) -> Option<String> {
        match self {
            Self::Unauthorized(challenge) => Some(challenge.header_value()),
            _ => None,
        }
    }

    /// `Retry-After` seconds for rate limits.
    #[must_use]
    pub const fn retry_after_seconds(&self) -> Option<u64> {
        match self {
            Self::RateLimited {
                retry_after_seconds,
            } => Some(*retry_after_seconds),
            _ => None,
        }
    }

    /// `Retry-After` header value for rate limits.
    #[must_use]
    pub fn retry_after_header(&self) -> Option<String> {
        self.retry_after_seconds()
            .map(|seconds| seconds.to_string())
    }
}

impl From<DeliveryError> for ProtocolError {
    fn from(error: DeliveryError) -> Self {
        match error {
            DeliveryError::Preview => {
                Self::forbidden("preview_only", "preview streams are not supported")
            }
            DeliveryError::Encrypted => Self::forbidden(
                "encrypted_stream",
                "encrypted or DRM-protected streams are not supported",
            ),
            DeliveryError::Expired => {
                Self::bad_gateway("expired_stream", "the upstream stream URL has expired")
            }
            DeliveryError::TranscodedHiRes => Self::forbidden(
                "unsupported_playback",
                "transcoded streams cannot be claimed as hi-res",
            ),
        }
    }
}

impl From<&ProviderError> for ProtocolError {
    fn from(error: &ProviderError) -> Self {
        match error {
            ProviderError::UnsupportedCapability { .. } => Self::forbidden(
                "unsupported_playback",
                "the requested playback capability is not supported",
            ),
            ProviderError::NotFound { .. } => {
                Self::not_found("not_found", "the requested track was not found")
            }
            ProviderError::AuthRequired { .. } | ProviderError::AuthExpired { .. } => {
                Self::service_unavailable(
                    "provider_unavailable",
                    "provider authentication is unavailable",
                )
            }
            ProviderError::EntitlementRequired { .. } => Self::forbidden(
                "unsupported_playback",
                "the provider account is not entitled to this playback",
            ),
            ProviderError::RateLimited {
                retry_after_seconds,
                ..
            } => Self::rate_limited(*retry_after_seconds),
            ProviderError::Unavailable { .. } => Self::service_unavailable(
                "provider_unavailable",
                "the provider is temporarily unavailable",
            ),
            ProviderError::InvalidResponse { .. } => Self::bad_gateway(
                "invalid_upstream_response",
                "the provider returned an invalid response",
            ),
            ProviderError::PreviewOnly { .. } => {
                Self::forbidden("preview_only", "only a preview stream is available")
            }
            ProviderError::ExpiredStream { .. } => {
                Self::bad_gateway("expired_stream", "the provider returned an expired stream")
            }
            ProviderError::GeoRestricted { .. } => Self::forbidden(
                "geo_restricted",
                "the provider catalogue is not available from this location",
            ),
            ProviderError::Configuration { .. } => Self::internal(
                "provider_configuration",
                "provider configuration is invalid",
            ),
        }
    }
}

impl From<&SoMovError> for ProtocolError {
    fn from(error: &SoMovError) -> Self {
        match error {
            SoMovError::Provider(provider) => Self::from(provider),
            SoMovError::Validation(_) => Self::bad_gateway(
                "invalid_upstream_response",
                "the resolved track failed validation",
            ),
            SoMovError::Delivery(delivery) => Self::from(*delivery),
            SoMovError::Config(_) => {
                Self::internal("configuration_error", "server configuration is invalid")
            }
            SoMovError::InvalidQuery { .. } => {
                Self::bad_request("invalid_query", "the search query is not usable")
            }
            SoMovError::NoMatch | SoMovError::AmbiguousMatch { .. } => {
                Self::not_found("not_found", "no matching track was found")
            }
            SoMovError::QualityUnavailable { .. } => Self::forbidden(
                "unsupported_quality",
                "the requested quality is not available",
            ),
        }
    }
}

fn sanitize_header_text(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .map(|character| match character {
            '"' => '\'',
            '\\' => '/',
            _ => character,
        })
        .take(MAX_AUTH_DESCRIPTION_LEN)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use somov_core::{Capability, ProviderId, Quality};

    fn provider(code: &'static str, message: &str) -> ProtocolError {
        ProtocolError::bad_request(code, message)
    }

    #[test]
    fn status_codes_follow_the_contract_table() {
        assert_eq!(provider("invalid_query", "bad").status_code(), 400);
        assert_eq!(
            ProtocolError::Unauthorized(AuthChallenge::for_code(AuthErrorCode::Missing))
                .status_code(),
            401
        );
        assert_eq!(
            ProtocolError::forbidden("unsupported_playback", "no").status_code(),
            403
        );
        assert_eq!(
            ProtocolError::not_found("not_found", "miss").status_code(),
            404
        );
        assert_eq!(ProtocolError::MethodNotAllowed.status_code(), 405);
        assert_eq!(ProtocolError::rate_limited(7).status_code(), 429);
        assert_eq!(
            ProtocolError::bad_gateway("invalid_upstream_response", "bad").status_code(),
            502
        );
        assert_eq!(
            ProtocolError::service_unavailable("provider_unavailable", "down").status_code(),
            503
        );
        assert_eq!(
            ProtocolError::internal("configuration_error", "bad").status_code(),
            500
        );
    }

    #[test]
    fn provider_and_somov_errors_map_to_sanitized_statuses() {
        let rate_limit = ProviderError::RateLimited {
            provider: ProviderId::Qobuz,
            retry_after_seconds: 30,
        };
        let error = ProtocolError::from(&rate_limit);
        assert_eq!(error.status_code(), 429);
        assert_eq!(error.retry_after_header().as_deref(), Some("30"));

        let unsupported = SoMovError::Provider(ProviderError::UnsupportedCapability {
            provider: ProviderId::Tidal,
            capability: Capability::FullPlayback,
        });
        assert_eq!(ProtocolError::from(&unsupported).status_code(), 403);

        let quality = SoMovError::QualityUnavailable {
            provider: ProviderId::Qobuz,
            requested: Quality::HiResLossless,
        };
        let error = ProtocolError::from(&quality);
        assert_eq!(error.status_code(), 403);
        assert_eq!(error.code(), "unsupported_quality");

        let not_found = SoMovError::Provider(ProviderError::NotFound {
            provider: ProviderId::Qobuz,
            detail: "no row".to_owned(),
        });
        assert_eq!(ProtocolError::from(&not_found).status_code(), 404);

        let provider_auth = SoMovError::Provider(ProviderError::AuthExpired {
            provider: ProviderId::Qobuz,
        });
        assert_eq!(ProtocolError::from(&provider_auth).status_code(), 503);

        assert_eq!(ProtocolError::from(&SoMovError::NoMatch).status_code(), 404);
        assert_eq!(
            ProtocolError::from(&SoMovError::AmbiguousMatch { candidates: 2 }).status_code(),
            404
        );
        assert_eq!(
            ProtocolError::from(&SoMovError::InvalidQuery {
                detail: "missing".to_owned()
            })
            .status_code(),
            400
        );
    }

    #[test]
    fn auth_challenge_header_is_exact_and_sanitized() {
        let challenge = AuthChallenge::new(
            AuthErrorCode::InvalidToken,
            "bad \"token\"\r\ninjected\\value",
        );
        assert_eq!(
            challenge.header_value(),
            "BitChord realm=\"bitchord-addons\", error=\"invalid_token\", error_description=\"bad 'token'injected/value\""
        );
        let error = ProtocolError::unauthorized(challenge);
        assert_eq!(error.status_code(), 401);
        assert_eq!(error.code(), "invalid_token");
        assert_eq!(
            error.www_authenticate().as_deref(),
            Some(
                "BitChord realm=\"bitchord-addons\", error=\"invalid_token\", error_description=\"bad 'token'injected/value\""
            )
        );
        assert_eq!(error.error_body().error, "unauthorized");
    }

    #[test]
    fn blank_auth_description_uses_the_default() {
        let challenge = AuthChallenge::new(AuthErrorCode::Missing, " \r\n ");
        assert_eq!(challenge.description(), "authentication token is required");
        assert_eq!(challenge.code(), AuthErrorCode::Missing);
        assert_eq!(AuthErrorCode::Missing.to_string(), "missing");
    }

    #[test]
    fn error_body_has_stable_envelope_fields() {
        let body = protocol_body(&ProtocolError::not_found(
            "not_found",
            "the requested track was not found",
        ));
        assert_eq!(body.error, "not_found");
        assert_eq!(body.code, "not_found");
        assert_eq!(body.message, "the requested track was not found");

        let body = protocol_body(&ProtocolError::MethodNotAllowed);
        assert_eq!(body.error, "method_not_allowed");
        assert_eq!(body.code, "method_not_allowed");
        assert_eq!(body.message, "method not allowed");
    }

    fn protocol_body(error: &ProtocolError) -> ErrorBody {
        error.error_body()
    }
}
