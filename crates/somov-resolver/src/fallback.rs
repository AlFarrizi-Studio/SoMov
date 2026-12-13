//! Provider failover helpers.
//!
//! Failover is intentionally explicit: only identity-verified recordings may be
//! resolved on another provider, and auth/entitlement failures never trigger a
//! fallback.

use somov_core::{AudioProvider, ProviderId, SoMovError};

/// A provider-scoped failure retained in search/resolve reports.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderFailure {
    /// Provider that failed.
    pub provider: ProviderId,
    /// Sanitized error.
    pub error: SoMovError,
}

/// Finds a provider by identity in caller priority order.
#[must_use]
pub fn find_provider<'a>(
    providers: &'a [&'a dyn AudioProvider],
    provider: ProviderId,
) -> Option<&'a dyn AudioProvider> {
    providers
        .iter()
        .copied()
        .find(|candidate| candidate.id() == provider)
}

/// Returns the non-primary providers in caller order.
#[must_use]
pub fn failover_candidates<'a>(
    providers: &'a [&'a dyn AudioProvider],
    primary: ProviderId,
) -> Vec<&'a dyn AudioProvider> {
    providers
        .iter()
        .copied()
        .filter(|provider| provider.id() != primary)
        .collect()
}

/// Returns true when the resolver may attempt another provider for this error.
#[must_use]
pub fn allows_failover(error: &SoMovError) -> bool {
    match error {
        SoMovError::Provider(provider) => provider.allows_failover(),
        SoMovError::QualityUnavailable { .. } | SoMovError::Delivery(_) => true,
        SoMovError::NoMatch
        | SoMovError::AmbiguousMatch { .. }
        | SoMovError::InvalidQuery { .. }
        | SoMovError::Validation(_)
        | SoMovError::Config(_) => false,
    }
}
