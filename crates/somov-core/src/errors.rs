//! Typed errors shared by every SoMov crate.
//!
//! Error messages are safe to show to an operator: they never contain tokens,
//! passwords, signed URLs, or request signatures. Provider adapters are
//! responsible for passing only sanitized details into these variants.

use thiserror::Error;

use crate::provider::{Capability, ProviderId};
use crate::quality::Quality;

/// Error returned when an ISRC string cannot be normalized or validated.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IsrcError {
    /// The input had no characters after removing separators.
    #[error("ISRC is empty")]
    Empty,
    /// The normalized ISRC is not exactly 12 characters.
    #[error("ISRC must contain exactly 12 characters after normalization, got {actual}")]
    InvalidLength {
        /// Length observed after removing hyphens and whitespace.
        actual: usize,
    },
    /// The normalized ISRC does not follow the CC-XXX-YY-NNNNN layout.
    #[error("invalid ISRC format: {reason}")]
    InvalidFormat {
        /// Human-readable reason that contains no secret data.
        reason: String,
    },
}

/// Validation failure for a domain model or configuration value.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ValidationError {
    /// A required text field was empty or whitespace-only.
    #[error("{field} must not be empty")]
    EmptyField {
        /// Field name used in diagnostics.
        field: &'static str,
    },
    /// A text field exceeded its documented maximum length.
    #[error("{field} must be at most {max} characters")]
    TooLong {
        /// Field name used in diagnostics.
        field: &'static str,
        /// Maximum accepted character count.
        max: usize,
    },
    /// A numeric field was outside its accepted range.
    #[error("{field} is out of range: {detail}")]
    OutOfRange {
        /// Field name used in diagnostics.
        field: &'static str,
        /// Range description without secret data.
        detail: String,
    },
    /// A URL field was malformed or used a disallowed scheme.
    #[error("{field} is not an acceptable URL: {detail}")]
    InvalidUrl {
        /// Field name used in diagnostics.
        field: &'static str,
        /// Reason the URL was rejected.
        detail: String,
    },
    /// A confidence value was NaN, infinite, or outside 0.0..=1.0.
    #[error("confidence must be a finite value between 0.0 and 1.0, got {value}")]
    InvalidConfidence {
        /// Rejected confidence value.
        value: f32,
    },
    /// Two model fields contradicted each other.
    #[error("inconsistent model: {detail}")]
    Inconsistent {
        /// Explanation of the contradiction.
        detail: String,
    },
}

/// Error returned when a resolved stream must not be delivered to a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DeliveryError {
    /// The provider only returned a preview or sample.
    #[error("provider returned a preview stream, not a full track")]
    Preview,
    /// The stream is encrypted or DRM-protected.
    #[error("stream is encrypted and cannot be delivered")]
    Encrypted,
    /// The signed URL has reached its expiry.
    #[error("signed stream URL has expired")]
    Expired,
    /// Transcoding was used to produce a Hi-Res claim.
    #[error("transcoded streams cannot be claimed as hi-res")]
    TranscodedHiRes,
}

/// Configuration parsing or validation failure.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConfigError {
    /// TOML could not be parsed into the configuration schema.
    #[error("could not parse configuration: {detail}")]
    Parse {
        /// Parser diagnostic with no secret values.
        detail: String,
    },
    /// A field failed validation.
    #[error("invalid configuration field {field}: {detail}")]
    InvalidField {
        /// Dotted field path, for example `resolver.match_threshold`.
        field: &'static str,
        /// Explanation of the rejected value.
        detail: String,
    },
    /// Every provider is disabled, so the resolver cannot do useful work.
    #[error("at least one provider must be enabled")]
    NoProvidersEnabled,
    /// Qobuz is configured with a lower priority than Tidal.
    #[error("Qobuz must remain the primary provider when both providers are enabled")]
    PrimaryOrder,
}

/// A provider adapter failure.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProviderError {
    /// The provider does not implement or expose the requested capability.
    #[error("{provider} does not support {capability}")]
    UnsupportedCapability {
        /// Provider that rejected the request.
        provider: ProviderId,
        /// Missing capability.
        capability: Capability,
    },
    /// The provider holds no matching recording.
    #[error("{provider} has no matching track: {detail}")]
    NotFound {
        /// Provider that returned the miss.
        provider: ProviderId,
        /// Sanitized provider detail.
        detail: String,
    },
    /// Credentials are not configured.
    #[error("{provider} requires authentication")]
    AuthRequired {
        /// Provider that requires authentication.
        provider: ProviderId,
    },
    /// Credentials expired or were rejected.
    #[error("{provider} authentication expired")]
    AuthExpired {
        /// Provider whose credentials expired.
        provider: ProviderId,
    },
    /// The authenticated account is not entitled to the requested action.
    #[error("{provider} account is not entitled: {detail}")]
    EntitlementRequired {
        /// Provider that rejected the entitlement.
        provider: ProviderId,
        /// Sanitized entitlement detail.
        detail: String,
    },
    /// The provider asked the client to slow down.
    #[error("{provider} is rate limiting requests; retry after {retry_after_seconds}s")]
    RateLimited {
        /// Provider applying the limit.
        provider: ProviderId,
        /// Seconds to wait before the next attempt.
        retry_after_seconds: u64,
    },
    /// The provider or network is temporarily unavailable.
    #[error("{provider} is unavailable: {detail}")]
    Unavailable {
        /// Provider that is unavailable.
        provider: ProviderId,
        /// Sanitized failure detail.
        detail: String,
    },
    /// The provider returned a response the adapter cannot trust.
    #[error("{provider} returned an invalid response: {detail}")]
    InvalidResponse {
        /// Provider that returned the response.
        provider: ProviderId,
        /// Sanitized parsing or contract detail.
        detail: String,
    },
    /// Only a preview or sample is available.
    #[error("{provider} only offers a preview for this track")]
    PreviewOnly {
        /// Provider that returned the preview.
        provider: ProviderId,
    },
    /// The provider returned a signed URL that is already expired.
    #[error("{provider} returned an expired stream URL")]
    ExpiredStream {
        /// Provider that returned the stale URL.
        provider: ProviderId,
    },
    /// The provider's catalogue is not available from this network location.
    #[error("{provider} catalogue is not available from this location")]
    GeoRestricted {
        /// Provider that is geo-restricted.
        provider: ProviderId,
    },
    /// Provider configuration is missing or invalid.
    #[error("{provider} configuration is invalid: {detail}")]
    Configuration {
        /// Provider with invalid configuration.
        provider: ProviderId,
        /// Sanitized configuration detail.
        detail: String,
    },
}

impl ProviderError {
    /// Returns the provider that produced this error.
    #[must_use]
    pub const fn provider(&self) -> ProviderId {
        match self {
            Self::UnsupportedCapability { provider, .. }
            | Self::NotFound { provider, .. }
            | Self::AuthRequired { provider }
            | Self::AuthExpired { provider }
            | Self::EntitlementRequired { provider, .. }
            | Self::RateLimited { provider, .. }
            | Self::Unavailable { provider, .. }
            | Self::InvalidResponse { provider, .. }
            | Self::PreviewOnly { provider }
            | Self::ExpiredStream { provider }
            | Self::GeoRestricted { provider }
            | Self::Configuration { provider, .. } => *provider,
        }
    }

    /// Returns whether retrying the same provider after a delay may succeed.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::RateLimited { .. } | Self::Unavailable { .. })
    }

    /// Returns whether the resolver may try a different provider.
    #[must_use]
    pub const fn allows_failover(&self) -> bool {
        matches!(
            self,
            Self::UnsupportedCapability { .. }
                | Self::NotFound { .. }
                | Self::RateLimited { .. }
                | Self::Unavailable { .. }
                | Self::InvalidResponse { .. }
                | Self::PreviewOnly { .. }
                | Self::ExpiredStream { .. }
        )
    }

    /// Returns whether this error is about authentication or entitlement.
    #[must_use]
    pub const fn is_auth_error(&self) -> bool {
        matches!(
            self,
            Self::AuthRequired { .. } | Self::AuthExpired { .. } | Self::EntitlementRequired { .. }
        )
    }
}

/// Top-level resolver error.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum SoMovError {
    /// A provider operation failed.
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// A domain model failed validation.
    #[error(transparent)]
    Validation(#[from] ValidationError),
    /// A resolved stream failed delivery checks.
    #[error(transparent)]
    Delivery(#[from] DeliveryError),
    /// Configuration was rejected.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The incoming query is not usable.
    #[error("invalid track query: {detail}")]
    InvalidQuery {
        /// Sanitized query validation detail.
        detail: String,
    },
    /// No candidate reached the matching threshold.
    #[error("no matching track was found")]
    NoMatch,
    /// More than one candidate matched and the resolver refused to guess.
    #[error("ambiguous match: {candidates} candidates reached the threshold")]
    AmbiguousMatch {
        /// Number of candidates that reached the threshold.
        candidates: usize,
    },
    /// The requested quality cannot be satisfied by the selected provider.
    #[error("quality {requested} is not available from {provider}")]
    QualityUnavailable {
        /// Provider that could not satisfy the request.
        provider: ProviderId,
        /// Requested quality preset.
        requested: Quality,
    },
}

impl SoMovError {
    /// Returns whether the resolver may try a different provider.
    #[must_use]
    pub const fn allows_provider_failover(&self) -> bool {
        match self {
            Self::Provider(error) => error.allows_failover(),
            Self::QualityUnavailable { .. } => true,
            _ => false,
        }
    }

    /// Returns the provider involved in this error, when there is one.
    #[must_use]
    pub const fn provider(&self) -> Option<ProviderId> {
        match self {
            Self::Provider(error) => Some(error.provider()),
            Self::QualityUnavailable { provider, .. } => Some(*provider),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn not_found() -> ProviderError {
        ProviderError::NotFound {
            provider: ProviderId::Qobuz,
            detail: "track missing".to_owned(),
        }
    }

    #[test]
    fn provider_error_exposes_provider() {
        assert_eq!(not_found().provider(), ProviderId::Qobuz);
        assert_eq!(
            ProviderError::AuthRequired {
                provider: ProviderId::Tidal
            }
            .provider(),
            ProviderId::Tidal
        );
    }

    #[test]
    fn not_found_allows_failover_but_not_retry() {
        let error = not_found();
        assert!(error.allows_failover());
        assert!(!error.is_retryable());
        assert!(!error.is_auth_error());
    }

    #[test]
    fn expired_stream_allows_failover_but_not_retry() {
        let error = ProviderError::ExpiredStream {
            provider: ProviderId::Qobuz,
        };
        assert!(error.allows_failover());
        assert!(!error.is_retryable());
        assert!(!error.is_auth_error());
        assert!(error.to_string().contains("expired"));
    }

    #[test]
    fn rate_limit_is_retryable_and_allows_failover() {
        let error = ProviderError::RateLimited {
            provider: ProviderId::Qobuz,
            retry_after_seconds: 30,
        };
        assert!(error.is_retryable());
        assert!(error.allows_failover());
        assert!(!error.is_auth_error());
        assert!(error.to_string().contains("30s"));
    }

    #[test]
    fn auth_failures_do_not_allow_blind_failover() {
        let errors = [
            ProviderError::AuthRequired {
                provider: ProviderId::Qobuz,
            },
            ProviderError::AuthExpired {
                provider: ProviderId::Qobuz,
            },
            ProviderError::EntitlementRequired {
                provider: ProviderId::Qobuz,
                detail: "subscription does not include streaming".to_owned(),
            },
        ];
        for error in errors {
            assert!(error.is_auth_error());
            assert!(!error.allows_failover());
            assert!(!error.is_retryable());
        }
    }

    #[test]
    fn unsupported_capability_allows_failover() {
        let error = ProviderError::UnsupportedCapability {
            provider: ProviderId::Tidal,
            capability: Capability::FullPlayback,
        };
        assert!(error.allows_failover());
        assert!(!error.is_retryable());
        assert!(error.to_string().contains("full playback"));
    }

    #[test]
    fn somov_error_converts_provider_error() {
        let error: SoMovError = not_found().into();
        assert!(error.allows_provider_failover());
        assert_eq!(error.provider(), Some(ProviderId::Qobuz));
        assert!(matches!(error, SoMovError::Provider(_)));
    }

    #[test]
    fn somov_error_quality_unavailable_allows_failover() {
        let error = SoMovError::QualityUnavailable {
            provider: ProviderId::Tidal,
            requested: Quality::HiResLossless,
        };
        assert!(error.allows_provider_failover());
        assert_eq!(error.provider(), Some(ProviderId::Tidal));
    }

    #[test]
    fn somov_error_non_provider_errors_do_not_failover() {
        let errors = [
            SoMovError::NoMatch,
            SoMovError::AmbiguousMatch { candidates: 2 },
            SoMovError::InvalidQuery {
                detail: "missing title".to_owned(),
            },
        ];
        for error in errors {
            assert!(!error.allows_provider_failover());
            assert_eq!(error.provider(), None);
        }
    }

    #[test]
    fn config_error_is_wrapped() {
        let error: SoMovError = ConfigError::NoProvidersEnabled.into();
        assert!(matches!(error, SoMovError::Config(_)));
        assert!(!error.allows_provider_failover());
    }

    #[test]
    fn delivery_error_is_wrapped() {
        let error: SoMovError = DeliveryError::Expired.into();
        assert!(matches!(
            error,
            SoMovError::Delivery(DeliveryError::Expired)
        ));
    }
}
