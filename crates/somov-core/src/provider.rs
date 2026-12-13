//! Provider identity, capability, status, and authentication state.
//!
//! These types describe what a provider is allowed to do and how healthy it is.
//! They never contain credentials or signed URLs.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::errors::{ProviderError, ValidationError};
use crate::models::{ResolvedStream, TrackCandidate, TrackQuery, UnixTimestamp};
use crate::quality::Quality;

/// The two providers SoMov supports. Adding another provider requires a
/// specification change and a new ADR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    /// Qobuz, the primary provider.
    Qobuz,
    /// Tidal, the secondary provider.
    Tidal,
}

impl ProviderId {
    /// Stable lowercase identifier used in configuration and JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Qobuz => "qobuz",
            Self::Tidal => "tidal",
        }
    }

    /// Human-readable provider name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Qobuz => "Qobuz",
            Self::Tidal => "Tidal",
        }
    }

    /// All providers in default priority order.
    #[must_use]
    pub const fn all() -> [Self; 2] {
        [Self::Qobuz, Self::Tidal]
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.display_name())
    }
}

/// Error returned when a provider name is not recognized.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("unknown provider: {value}")]
pub struct ProviderIdParseError {
    /// The rejected input.
    pub value: String,
}

impl FromStr for ProviderId {
    type Err = ProviderIdParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "qobuz" => Ok(Self::Qobuz),
            "tidal" => Ok(Self::Tidal),
            _ => Err(ProviderIdParseError {
                value: value.to_owned(),
            }),
        }
    }
}

/// A provider capability that can be gated independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    /// Catalogue search.
    Search,
    /// Full-length playback, not preview.
    FullPlayback,
    /// Lossless audio.
    Lossless,
    /// Lossless audio above CD resolution.
    HiRes,
    /// MPEG-DASH manifests.
    Dash,
    /// Dolby Atmos or other immersive mixes.
    Atmos,
}

impl Capability {
    /// Stable identifier used in diagnostics and JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::FullPlayback => "full_playback",
            Self::Lossless => "lossless",
            Self::HiRes => "hi_res",
            Self::Dash => "dash",
            Self::Atmos => "atmos",
        }
    }

    /// Human-readable capability name.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::FullPlayback => "full playback",
            Self::Lossless => "lossless",
            Self::HiRes => "hi-res",
            Self::Dash => "DASH",
            Self::Atmos => "Dolby Atmos",
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.display_name())
    }
}

/// Verification status of one provider capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStatus {
    /// Verified against the real provider and approved for use.
    Supported,
    /// Implemented but not fully verified; the operator must opt in.
    Experimental,
    /// Intentionally turned off; no workaround exists.
    Disabled,
    /// The provider or capability is currently unreachable.
    Unavailable,
}

impl CapabilityStatus {
    /// Returns true when the capability is declared available.
    ///
    /// This is not an authorization gate: `Experimental` still requires an
    /// explicit operator opt-in. Use [`Self::is_usable`] before calling a
    /// provider.
    #[must_use]
    pub const fn is_available(self) -> bool {
        matches!(self, Self::Supported | Self::Experimental)
    }

    /// Returns true when the capability may be used under the given opt-in.
    #[must_use]
    pub const fn is_usable(self, allow_experimental: bool) -> bool {
        match self {
            Self::Supported => true,
            Self::Experimental => allow_experimental,
            Self::Disabled | Self::Unavailable => false,
        }
    }

    /// Returns true only when the capability is fully verified.
    #[must_use]
    pub const fn is_supported(self) -> bool {
        matches!(self, Self::Supported)
    }

    /// Stable identifier used in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Experimental => "experimental",
            Self::Disabled => "disabled",
            Self::Unavailable => "unavailable",
        }
    }
}

impl fmt::Display for CapabilityStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Capability matrix for a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapabilities {
    /// Catalogue search.
    pub search: CapabilityStatus,
    /// Full-length playback.
    pub full_playback: CapabilityStatus,
    /// Lossless rendition.
    pub lossless: CapabilityStatus,
    /// Hi-Res rendition.
    pub hi_res: CapabilityStatus,
    /// DASH manifest support.
    pub dash: CapabilityStatus,
    /// Immersive audio support.
    pub atmos: CapabilityStatus,
}

impl Default for ProviderCapabilities {
    fn default() -> Self {
        Self::none()
    }
}

/// Hard compliance veto for Tidal full playback.
///
/// This is intentionally not configuration. It may be changed only by a code
/// change accompanied by an ADR and the M3 compliance approval. Leaving it
/// `false` means Tidal playback is rejected even if a caller forges
/// `ProviderCapabilities` or enables experimental features.
pub const TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED: bool = false;

const fn playback_compliance_veto(provider: ProviderId) -> bool {
    matches!(provider, ProviderId::Tidal) && !TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED
}

impl ProviderCapabilities {
    /// Every capability disabled. This is the conservative default.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            search: CapabilityStatus::Disabled,
            full_playback: CapabilityStatus::Disabled,
            lossless: CapabilityStatus::Disabled,
            hi_res: CapabilityStatus::Disabled,
            dash: CapabilityStatus::Disabled,
            atmos: CapabilityStatus::Disabled,
        }
    }

    /// Capability matrix approved in M0 for Qobuz.
    #[must_use]
    pub const fn qobuz_baseline() -> Self {
        Self {
            search: CapabilityStatus::Experimental,
            full_playback: CapabilityStatus::Experimental,
            lossless: CapabilityStatus::Experimental,
            hi_res: CapabilityStatus::Experimental,
            dash: CapabilityStatus::Disabled,
            atmos: CapabilityStatus::Disabled,
        }
    }

    /// Capability matrix approved in M3: catalogue search is Experimental;
    /// every playback capability remains Disabled. Lossless/Hi-Res/DASH/Atmos
    /// catalogue metadata is not playback support.
    #[must_use]
    pub const fn tidal_baseline() -> Self {
        Self {
            search: CapabilityStatus::Experimental,
            full_playback: CapabilityStatus::Disabled,
            lossless: CapabilityStatus::Disabled,
            hi_res: CapabilityStatus::Disabled,
            dash: CapabilityStatus::Disabled,
            atmos: CapabilityStatus::Disabled,
        }
    }

    /// Returns the baseline matrix for a provider.
    #[must_use]
    pub const fn for_provider(provider: ProviderId) -> Self {
        match provider {
            ProviderId::Qobuz => Self::qobuz_baseline(),
            ProviderId::Tidal => Self::tidal_baseline(),
        }
    }

    /// Returns true when full-length playback is allowed for this provider,
    /// including the hard Tidal compliance veto and the operator's experimental
    /// opt-in.
    #[must_use]
    pub const fn playback_allowed(&self, provider: ProviderId, allow_experimental: bool) -> bool {
        if playback_compliance_veto(provider) {
            return false;
        }
        self.full_playback.is_usable(allow_experimental)
    }

    /// Returns true when search is allowed by the capability gate and the
    /// operator's experimental opt-in.
    #[must_use]
    pub const fn search_allowed(&self, allow_experimental: bool) -> bool {
        self.search.is_usable(allow_experimental)
    }

    /// Returns `UnsupportedCapability` unless full playback is authorized.
    ///
    /// Metadata capabilities such as `lossless` or `hi_res` never grant
    /// playback access on their own. The hard Tidal compliance veto applies
    /// even when a caller forges `full_playback = Supported`.
    pub fn ensure_playback(
        &self,
        provider: ProviderId,
        allow_experimental: bool,
    ) -> Result<(), ProviderError> {
        if self.playback_allowed(provider, allow_experimental) {
            Ok(())
        } else {
            Err(ProviderError::UnsupportedCapability {
                provider,
                capability: Capability::FullPlayback,
            })
        }
    }

    /// Validates capability dependencies.
    ///
    /// Hi-Res cannot be available when lossless is disabled. Playback
    /// authorization is deliberately independent: Tidal declares lossless
    /// support while full playback remains disabled.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.hi_res.is_available() && !self.lossless.is_available() {
            return Err(ValidationError::Inconsistent {
                detail: "hi-res cannot be available when lossless is disabled".to_owned(),
            });
        }
        Ok(())
    }
}

/// Runtime status of a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    /// Healthy and usable.
    Available,
    /// Reachable, but one or more capabilities are failing.
    Degraded,
    /// Intentionally disabled by the operator.
    Disabled,
    /// Temporarily unreachable or unhealthy.
    Unavailable,
}

impl ProviderStatus {
    /// Returns true when the provider can serve at least some requests.
    #[must_use]
    pub const fn is_operational(self) -> bool {
        matches!(self, Self::Available | Self::Degraded)
    }

    /// Returns true only when the provider is fully healthy.
    #[must_use]
    pub const fn is_available(self) -> bool {
        matches!(self, Self::Available)
    }

    /// Stable identifier used in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Degraded => "degraded",
            Self::Disabled => "disabled",
            Self::Unavailable => "unavailable",
        }
    }
}

impl fmt::Display for ProviderStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Authentication state without any secret material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AuthenticationState {
    /// No credentials are configured.
    NotConfigured,
    /// Credentials are valid. A `None` expiry means the credential is not
    /// known to expire (for example an operator-managed token).
    Authenticated {
        /// Expiry of the current credential, when known.
        expires_at: Option<UnixTimestamp>,
    },
    /// Credentials are valid but should be refreshed soon.
    ExpiringSoon {
        /// Expiry of the current credential.
        expires_at: UnixTimestamp,
    },
    /// Credentials have expired.
    Expired {
        /// When the credential expired, when known.
        expired_at: Option<UnixTimestamp>,
    },
    /// The provider revoked or rejected the authorization; a human must
    /// reconnect the account.
    ReauthenticationRequired,
}

impl AuthenticationState {
    /// Returns true when the provider can be called with these credentials.
    #[must_use]
    pub const fn is_authenticated(&self) -> bool {
        matches!(self, Self::Authenticated { .. } | Self::ExpiringSoon { .. })
    }

    /// Returns true when credentials are expired or revoked.
    #[must_use]
    pub const fn is_expired(&self) -> bool {
        matches!(self, Self::Expired { .. } | Self::ReauthenticationRequired)
    }

    /// Returns the known credential expiry.
    #[must_use]
    pub const fn expires_at(&self) -> Option<UnixTimestamp> {
        match self {
            Self::Authenticated { expires_at } => *expires_at,
            Self::ExpiringSoon { expires_at } => Some(*expires_at),
            _ => None,
        }
    }

    /// Returns whether a refresh should be attempted now.
    ///
    /// `skew_seconds` is the safety window before expiry. Missing
    /// configuration is not a refresh condition; expired or revoked
    /// credentials are.
    #[must_use]
    pub fn needs_refresh(&self, now: UnixTimestamp, skew_seconds: u64) -> bool {
        match self {
            Self::Authenticated { expires_at } => expires_at.is_some_and(|expiry| {
                expiry.get()
                    <= now
                        .get()
                        .saturating_add(i64::try_from(skew_seconds).unwrap_or(i64::MAX))
            }),
            Self::ExpiringSoon { .. } | Self::Expired { .. } | Self::ReauthenticationRequired => {
                true
            }
            Self::NotConfigured => false,
        }
    }
}

/// Health snapshot for one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderHealth {
    /// Current status.
    pub status: ProviderStatus,
    /// When the check ran, when known.
    pub checked_at: Option<UnixTimestamp>,
    /// Observed API latency in milliseconds.
    pub latency_ms: Option<u32>,
    /// Sanitized diagnostic message. Never contains credentials or signed URLs.
    pub message: Option<String>,
}

impl Default for ProviderHealth {
    fn default() -> Self {
        Self::unknown()
    }
}

impl ProviderHealth {
    /// Maximum accepted latency in milliseconds (10 minutes).
    pub const MAX_LATENCY_MS: u32 = 600_000;
    /// Maximum diagnostic message length.
    pub const MAX_MESSAGE_LEN: usize = 512;

    /// Unknown health: unavailable with no detail.
    #[must_use]
    pub const fn unknown() -> Self {
        Self {
            status: ProviderStatus::Unavailable,
            checked_at: None,
            latency_ms: None,
            message: None,
        }
    }

    /// Provider is healthy with the given latency.
    #[must_use]
    pub const fn available(latency_ms: u32) -> Self {
        Self {
            status: ProviderStatus::Available,
            checked_at: None,
            latency_ms: Some(latency_ms),
            message: None,
        }
    }

    /// Provider is reachable but degraded.
    #[must_use]
    pub fn degraded(latency_ms: Option<u32>, message: impl Into<String>) -> Self {
        Self {
            status: ProviderStatus::Degraded,
            checked_at: None,
            latency_ms,
            message: Some(message.into()),
        }
    }

    /// Provider is unavailable with a sanitized reason.
    #[must_use]
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: ProviderStatus::Unavailable,
            checked_at: None,
            latency_ms: None,
            message: Some(message.into()),
        }
    }

    /// Provider is intentionally disabled.
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            status: ProviderStatus::Disabled,
            checked_at: None,
            latency_ms: None,
            message: None,
        }
    }

    /// Validates health bounds and message hygiene.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self
            .latency_ms
            .is_some_and(|latency| latency > Self::MAX_LATENCY_MS)
        {
            return Err(ValidationError::OutOfRange {
                field: "latency_ms",
                detail: format!("must be at most {}", Self::MAX_LATENCY_MS),
            });
        }
        if let Some(message) = &self.message {
            if message.trim().is_empty() {
                return Err(ValidationError::EmptyField { field: "message" });
            }
            if message.chars().count() > Self::MAX_MESSAGE_LEN {
                return Err(ValidationError::TooLong {
                    field: "message",
                    max: Self::MAX_MESSAGE_LEN,
                });
            }
        }
        Ok(())
    }
}

/// Combined status view for one provider, suitable for an admin endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStatusReport {
    /// Provider described by this report.
    pub provider: ProviderId,
    /// Latest health snapshot.
    pub health: ProviderHealth,
    /// Authentication state without secrets.
    pub authentication: AuthenticationState,
    /// Capability matrix.
    pub capabilities: ProviderCapabilities,
    /// Whether the operator explicitly opted into Experimental capabilities.
    #[serde(default)]
    pub allow_experimental: bool,
}

impl ProviderStatusReport {
    /// Returns true when search may be attempted.
    #[must_use]
    pub fn is_search_ready(&self) -> bool {
        self.health.status.is_operational()
            && self.capabilities.search_allowed(self.allow_experimental)
    }

    /// Returns true when full playback may be attempted.
    #[must_use]
    pub fn is_playback_ready(&self) -> bool {
        self.health.status.is_operational()
            && self
                .capabilities
                .playback_allowed(self.provider, self.allow_experimental)
            && self.authentication.is_authenticated()
    }

    /// Ensures full playback is authorized before a resolver calls a provider.
    ///
    /// This is a complete gate and does not depend on the caller having invoked
    /// [`Self::validate`] first:
    ///
    /// 1. health must be operational;
    /// 2. full playback capability must be usable under the experimental opt-in;
    /// 3. authentication must be valid.
    ///
    /// Missing credentials map to [`ProviderError::AuthRequired`]; expired or
    /// revoked authorization maps to [`ProviderError::AuthExpired`].
    pub fn ensure_playback(&self) -> Result<(), ProviderError> {
        if !self.health.status.is_operational() {
            return Err(ProviderError::Unavailable {
                provider: self.provider,
                detail: "provider health is not operational".to_owned(),
            });
        }
        self.capabilities
            .ensure_playback(self.provider, self.allow_experimental)?;
        match &self.authentication {
            AuthenticationState::NotConfigured => Err(ProviderError::AuthRequired {
                provider: self.provider,
            }),
            AuthenticationState::Expired { .. } | AuthenticationState::ReauthenticationRequired => {
                Err(ProviderError::AuthExpired {
                    provider: self.provider,
                })
            }
            AuthenticationState::Authenticated { .. }
            | AuthenticationState::ExpiringSoon { .. } => Ok(()),
        }
    }

    /// Validates the report's internal consistency.
    ///
    /// A provider cannot claim operational playback without valid
    /// authentication. A disabled provider is allowed to keep its declared
    /// capabilities for display.
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.health.validate()?;
        self.capabilities.validate()?;
        if self.health.status.is_operational()
            && self
                .capabilities
                .playback_allowed(self.provider, self.allow_experimental)
            && !self.authentication.is_authenticated()
        {
            return Err(ValidationError::Inconsistent {
                detail: "available playback requires authenticated credentials".to_owned(),
            });
        }
        Ok(())
    }
}

/// Contract implemented by every provider adapter.
///
/// Adapters must not return synthetic URLs. A provider without an authorized
/// playback path returns [`ProviderError::UnsupportedCapability`].
#[cfg(not(target_arch = "wasm32"))]
#[async_trait::async_trait]
pub trait AudioProvider: Send + Sync {
    /// Provider identity.
    fn id(&self) -> ProviderId;

    /// Current capability matrix.
    fn capabilities(&self) -> ProviderCapabilities;

    /// Performs a lightweight health check.
    async fn health_check(&self) -> Result<ProviderHealth, ProviderError>;

    /// Searches the provider catalogue for a recording.
    async fn search(&self, query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError>;

    /// Fetches metadata for one provider track id.
    ///
    /// The default fails closed for adapters that do not implement
    /// metadata-by-ID. Implementations must validate the response and echo the
    /// requested provider and track id.
    async fn get_metadata(&self, _track_id: &str) -> Result<TrackCandidate, ProviderError> {
        Err(ProviderError::UnsupportedCapability {
            provider: self.id(),
            capability: Capability::Search,
        })
    }

    /// Resolves a full-length stream for a provider track id.
    async fn resolve(
        &self,
        track_id: &str,
        quality: Quality,
    ) -> Result<ResolvedStream, ProviderError>;

    /// Refreshes authentication, or returns an auth error when human
    /// reauthentication is required.
    async fn refresh_auth(&self) -> Result<(), ProviderError>;
}

#[cfg(target_arch = "wasm32")]
/// Provider contract for single-threaded WASM runtimes.
#[async_trait::async_trait(?Send)]
pub trait AudioProvider {
    /// Provider identity.
    fn id(&self) -> ProviderId;

    /// Current capability matrix.
    fn capabilities(&self) -> ProviderCapabilities;

    /// Performs a lightweight health check.
    async fn health_check(&self) -> Result<ProviderHealth, ProviderError>;

    /// Searches the provider catalogue for a recording.
    async fn search(&self, query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError>;

    /// Fetches metadata for one provider track id.
    ///
    /// The default fails closed for adapters that do not implement
    /// metadata-by-ID. Implementations must validate the response and echo the
    /// requested provider and track id.
    async fn get_metadata(&self, _track_id: &str) -> Result<TrackCandidate, ProviderError> {
        Err(ProviderError::UnsupportedCapability {
            provider: self.id(),
            capability: Capability::Search,
        })
    }

    /// Resolves a full-length stream for a provider track id.
    async fn resolve(
        &self,
        track_id: &str,
        quality: Quality,
    ) -> Result<ResolvedStream, ProviderError>;

    /// Refreshes authentication, or returns an auth error when human
    /// reauthentication is required.
    async fn refresh_auth(&self) -> Result<(), ProviderError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    const _: () = assert!(!TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED);

    fn authenticated() -> AuthenticationState {
        AuthenticationState::Authenticated {
            expires_at: Some(UnixTimestamp::new(2_000).expect("positive")),
        }
    }

    #[test]
    fn provider_id_round_trips_and_is_case_insensitive() {
        for (input, expected) in [
            ("qobuz", ProviderId::Qobuz),
            ("QOBUZ", ProviderId::Qobuz),
            (" Tidal ", ProviderId::Tidal),
        ] {
            assert_eq!(
                input.parse::<ProviderId>().expect("valid provider"),
                expected
            );
        }
        assert_eq!(ProviderId::Qobuz.as_str(), "qobuz");
        assert_eq!(ProviderId::Tidal.to_string(), "Tidal");
    }

    #[test]
    fn provider_id_rejects_unknown_names() {
        let error = "spotify".parse::<ProviderId>().expect_err("must reject");
        assert_eq!(error.value, "spotify");
        assert!(error.to_string().contains("spotify"));
    }

    #[test]
    fn capability_status_availability() {
        assert!(CapabilityStatus::Supported.is_available());
        assert!(CapabilityStatus::Experimental.is_available());
        assert!(!CapabilityStatus::Disabled.is_available());
        assert!(!CapabilityStatus::Unavailable.is_available());
        assert!(CapabilityStatus::Supported.is_supported());
        assert!(!CapabilityStatus::Experimental.is_supported());
        assert!(CapabilityStatus::Supported.is_usable(false));
        assert!(!CapabilityStatus::Experimental.is_usable(false));
        assert!(CapabilityStatus::Experimental.is_usable(true));
        assert!(!CapabilityStatus::Disabled.is_usable(true));
        assert!(!CapabilityStatus::Unavailable.is_usable(true));
    }

    #[test]
    fn experimental_capabilities_require_explicit_opt_in() {
        let capabilities = ProviderCapabilities::qobuz_baseline();
        assert_eq!(capabilities.search, CapabilityStatus::Experimental);
        assert_eq!(capabilities.full_playback, CapabilityStatus::Experimental);
        assert!(!capabilities.search_allowed(false));
        assert!(!capabilities.playback_allowed(ProviderId::Qobuz, false));
        assert!(capabilities.search_allowed(true));
        assert!(capabilities.playback_allowed(ProviderId::Qobuz, true));
    }

    #[test]
    fn qobuz_baseline_matches_m0_decision() {
        let capabilities = ProviderCapabilities::qobuz_baseline();
        assert_eq!(capabilities.search, CapabilityStatus::Experimental);
        assert_eq!(capabilities.full_playback, CapabilityStatus::Experimental);
        assert_eq!(capabilities.dash, CapabilityStatus::Disabled);
        assert_eq!(capabilities.atmos, CapabilityStatus::Disabled);
        capabilities.validate().expect("qobuz baseline is valid");
    }

    #[test]
    fn tidal_baseline_keeps_full_playback_disabled() {
        let capabilities = ProviderCapabilities::tidal_baseline();
        assert_eq!(capabilities.search, CapabilityStatus::Experimental);
        assert_eq!(capabilities.full_playback, CapabilityStatus::Disabled);
        assert!(!capabilities.playback_allowed(ProviderId::Tidal, false));
        assert!(!capabilities.playback_allowed(ProviderId::Tidal, true));
        assert!(matches!(
            capabilities.ensure_playback(ProviderId::Tidal, true),
            Err(ProviderError::UnsupportedCapability {
                provider: ProviderId::Tidal,
                capability: Capability::FullPlayback
            })
        ));
        capabilities.validate().expect("tidal baseline is valid");
    }

    #[test]
    fn tidal_metadata_capabilities_do_not_grant_playback() {
        let mut capabilities = ProviderCapabilities::tidal_baseline();
        capabilities.lossless = CapabilityStatus::Supported;
        capabilities.hi_res = CapabilityStatus::Supported;
        capabilities.dash = CapabilityStatus::Supported;
        capabilities.atmos = CapabilityStatus::Supported;
        assert!(!capabilities.playback_allowed(ProviderId::Tidal, true));
        assert!(
            capabilities
                .ensure_playback(ProviderId::Tidal, true)
                .is_err()
        );
    }

    #[test]
    fn tidal_supported_playback_is_still_vetoed() {
        let mut capabilities = ProviderCapabilities::tidal_baseline();
        capabilities.full_playback = CapabilityStatus::Supported;
        capabilities.lossless = CapabilityStatus::Supported;
        capabilities.hi_res = CapabilityStatus::Supported;
        let report = ProviderStatusReport {
            provider: ProviderId::Tidal,
            health: ProviderHealth::available(20),
            authentication: authenticated(),
            capabilities,
            allow_experimental: true,
        };
        assert!(
            !report
                .capabilities
                .playback_allowed(ProviderId::Tidal, true)
        );
        assert!(!report.is_playback_ready());
        assert!(matches!(
            report.ensure_playback(),
            Err(ProviderError::UnsupportedCapability {
                provider: ProviderId::Tidal,
                capability: Capability::FullPlayback
            })
        ));
    }

    #[test]
    fn tidal_experimental_opt_in_is_still_vetoed() {
        let mut capabilities = ProviderCapabilities::tidal_baseline();
        capabilities.full_playback = CapabilityStatus::Experimental;
        let report = ProviderStatusReport {
            provider: ProviderId::Tidal,
            health: ProviderHealth::available(20),
            authentication: authenticated(),
            capabilities,
            allow_experimental: true,
        };
        assert!(!report.is_playback_ready());
        assert!(matches!(
            report.ensure_playback(),
            Err(ProviderError::UnsupportedCapability {
                provider: ProviderId::Tidal,
                capability: Capability::FullPlayback
            })
        ));
    }

    #[test]
    fn qobuz_experimental_playback_follows_normal_gate() {
        let authenticated_report = ProviderStatusReport {
            provider: ProviderId::Qobuz,
            health: ProviderHealth::available(20),
            authentication: authenticated(),
            capabilities: ProviderCapabilities::qobuz_baseline(),
            allow_experimental: true,
        };
        authenticated_report
            .ensure_playback()
            .expect("Qobuz opt-in follows the normal gate");

        let mut without_opt_in = authenticated_report;
        without_opt_in.allow_experimental = false;
        assert!(matches!(
            without_opt_in.ensure_playback(),
            Err(ProviderError::UnsupportedCapability { .. })
        ));
    }

    #[test]
    fn hi_res_capability_requires_lossless() {
        let mut capabilities = ProviderCapabilities::none();
        capabilities.hi_res = CapabilityStatus::Experimental;
        let error = capabilities.validate().expect_err("must reject");
        assert!(matches!(error, ValidationError::Inconsistent { .. }));
    }

    #[test]
    fn provider_status_helpers() {
        assert!(ProviderStatus::Available.is_available());
        assert!(ProviderStatus::Available.is_operational());
        assert!(ProviderStatus::Degraded.is_operational());
        assert!(!ProviderStatus::Degraded.is_available());
        assert!(!ProviderStatus::Disabled.is_operational());
        assert!(!ProviderStatus::Unavailable.is_operational());
    }

    #[test]
    fn authentication_state_authentication() {
        let expiry = UnixTimestamp::new(2_000).expect("positive");
        assert!(
            AuthenticationState::Authenticated {
                expires_at: Some(expiry)
            }
            .is_authenticated()
        );
        assert!(AuthenticationState::ExpiringSoon { expires_at: expiry }.is_authenticated());
        assert!(!AuthenticationState::NotConfigured.is_authenticated());
        assert!(AuthenticationState::Expired { expired_at: None }.is_expired());
        assert!(AuthenticationState::ReauthenticationRequired.is_expired());
    }

    #[test]
    fn authentication_state_refresh_window() {
        let now = UnixTimestamp::new(1_000).expect("positive");
        let expiry = UnixTimestamp::new(1_100).expect("positive");
        let authenticated = AuthenticationState::Authenticated {
            expires_at: Some(expiry),
        };
        assert!(authenticated.needs_refresh(now, 120));
        assert!(!authenticated.needs_refresh(UnixTimestamp::new(900).expect("positive"), 120));
        assert!(!AuthenticationState::NotConfigured.needs_refresh(now, 120));
        assert!(AuthenticationState::ReauthenticationRequired.needs_refresh(now, 120));
        assert!(AuthenticationState::Expired { expired_at: None }.needs_refresh(now, 120));
        assert_eq!(authenticated.expires_at(), Some(expiry));
    }

    #[test]
    fn health_validation_rejects_out_of_range_values() {
        let mut health = ProviderHealth::available(10);
        health.validate().expect("valid health");
        health.latency_ms = Some(ProviderHealth::MAX_LATENCY_MS + 1);
        assert!(matches!(
            health.validate(),
            Err(ValidationError::OutOfRange { .. })
        ));
        health.latency_ms = None;
        health.message = Some("   ".to_owned());
        assert!(matches!(
            health.validate(),
            Err(ValidationError::EmptyField { .. })
        ));
        health.message = Some("x".repeat(ProviderHealth::MAX_MESSAGE_LEN + 1));
        assert!(matches!(
            health.validate(),
            Err(ValidationError::TooLong { .. })
        ));
    }

    #[test]
    fn status_report_requires_auth_for_playback() {
        let report = ProviderStatusReport {
            provider: ProviderId::Qobuz,
            health: ProviderHealth::available(25),
            authentication: AuthenticationState::NotConfigured,
            capabilities: ProviderCapabilities::qobuz_baseline(),
            allow_experimental: true,
        };
        assert!(matches!(
            report.validate(),
            Err(ValidationError::Inconsistent { .. })
        ));
        assert!(!report.is_playback_ready());
    }

    #[test]
    fn qobuz_playback_rejects_missing_auth() {
        let report = ProviderStatusReport {
            provider: ProviderId::Qobuz,
            health: ProviderHealth::available(25),
            authentication: AuthenticationState::NotConfigured,
            capabilities: ProviderCapabilities::qobuz_baseline(),
            allow_experimental: true,
        };
        assert!(matches!(
            report.ensure_playback(),
            Err(ProviderError::AuthRequired {
                provider: ProviderId::Qobuz
            })
        ));
    }

    #[test]
    fn qobuz_playback_rejects_expired_or_revoked_auth() {
        for authentication in [
            AuthenticationState::Expired { expired_at: None },
            AuthenticationState::ReauthenticationRequired,
        ] {
            let report = ProviderStatusReport {
                provider: ProviderId::Qobuz,
                health: ProviderHealth::available(25),
                authentication,
                capabilities: ProviderCapabilities::qobuz_baseline(),
                allow_experimental: true,
            };
            assert!(matches!(
                report.ensure_playback(),
                Err(ProviderError::AuthExpired {
                    provider: ProviderId::Qobuz
                })
            ));
        }
    }

    #[test]
    fn qobuz_playback_allows_valid_auth() {
        let report = ProviderStatusReport {
            provider: ProviderId::Qobuz,
            health: ProviderHealth::available(25),
            authentication: authenticated(),
            capabilities: ProviderCapabilities::qobuz_baseline(),
            allow_experimental: true,
        };
        report.ensure_playback().expect("playback is authorized");
        assert!(report.is_playback_ready());
    }

    #[test]
    fn experimental_playback_requires_opt_in() {
        let report = ProviderStatusReport {
            provider: ProviderId::Qobuz,
            health: ProviderHealth::available(25),
            authentication: authenticated(),
            capabilities: ProviderCapabilities::qobuz_baseline(),
            allow_experimental: false,
        };
        assert!(matches!(
            report.ensure_playback(),
            Err(ProviderError::UnsupportedCapability {
                provider: ProviderId::Qobuz,
                capability: Capability::FullPlayback
            })
        ));
        assert!(!report.is_playback_ready());
    }

    #[test]
    fn degraded_health_allows_playback_when_authorized() {
        let report = ProviderStatusReport {
            provider: ProviderId::Qobuz,
            health: ProviderHealth::degraded(Some(50), "partial outage"),
            authentication: authenticated(),
            capabilities: ProviderCapabilities::qobuz_baseline(),
            allow_experimental: true,
        };
        report
            .ensure_playback()
            .expect("degraded is still operational");
        assert!(report.is_playback_ready());
    }

    #[test]
    fn degraded_playback_still_requires_auth() {
        let report = ProviderStatusReport {
            provider: ProviderId::Qobuz,
            health: ProviderHealth::degraded(Some(50), "partial outage"),
            authentication: AuthenticationState::NotConfigured,
            capabilities: ProviderCapabilities::qobuz_baseline(),
            allow_experimental: true,
        };
        assert!(matches!(
            report.validate(),
            Err(ValidationError::Inconsistent { .. })
        ));
        assert!(matches!(
            report.ensure_playback(),
            Err(ProviderError::AuthRequired { .. })
        ));
    }

    #[test]
    fn status_report_allows_search_only_without_auth() {
        let mut capabilities = ProviderCapabilities::none();
        capabilities.search = CapabilityStatus::Experimental;
        let report = ProviderStatusReport {
            provider: ProviderId::Qobuz,
            health: ProviderHealth::available(20),
            authentication: AuthenticationState::NotConfigured,
            capabilities,
            allow_experimental: true,
        };
        report.validate().expect("search-only is valid");
        assert!(report.is_search_ready());
        assert!(!report.is_playback_ready());

        let mut report = report;
        report.allow_experimental = false;
        report.validate().expect("search-only is still valid");
        assert!(!report.is_search_ready());
    }

    #[test]
    fn disabled_provider_may_keep_declared_capabilities() {
        let report = ProviderStatusReport {
            provider: ProviderId::Tidal,
            health: ProviderHealth::disabled(),
            authentication: AuthenticationState::NotConfigured,
            capabilities: ProviderCapabilities::tidal_baseline(),
            allow_experimental: true,
        };
        report.validate().expect("disabled is valid");
        assert!(!report.is_search_ready());
        assert!(!report.is_playback_ready());
    }

    #[test]
    fn tidal_report_never_becomes_playback_ready() {
        let expiry = UnixTimestamp::new(2_000).expect("positive");
        let report = ProviderStatusReport {
            provider: ProviderId::Tidal,
            health: ProviderHealth::available(30),
            authentication: AuthenticationState::Authenticated {
                expires_at: Some(expiry),
            },
            capabilities: ProviderCapabilities::tidal_baseline(),
            allow_experimental: true,
        };
        report.validate().expect("report is consistent");
        assert!(report.is_search_ready());
        assert!(!report.is_playback_ready());
        assert!(matches!(
            report.ensure_playback(),
            Err(ProviderError::UnsupportedCapability { .. })
        ));
    }

    #[test]
    fn unavailable_health_blocks_playback() {
        let expiry = UnixTimestamp::new(2_000).expect("positive");
        let report = ProviderStatusReport {
            provider: ProviderId::Qobuz,
            health: ProviderHealth::unavailable("upstream down"),
            authentication: AuthenticationState::Authenticated {
                expires_at: Some(expiry),
            },
            capabilities: ProviderCapabilities::qobuz_baseline(),
            allow_experimental: true,
        };
        assert!(matches!(
            report.ensure_playback(),
            Err(ProviderError::Unavailable { .. })
        ));
        assert!(!report.is_playback_ready());
    }

    #[test]
    fn status_report_serde_round_trip() {
        let report = ProviderStatusReport {
            provider: ProviderId::Tidal,
            health: ProviderHealth::disabled(),
            authentication: AuthenticationState::ReauthenticationRequired,
            capabilities: ProviderCapabilities::tidal_baseline(),
            allow_experimental: true,
        };
        let json = serde_json::to_string(&report).expect("serialize");
        let decoded: ProviderStatusReport = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, report);
    }
}
