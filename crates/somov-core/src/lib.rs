//! Core domain types and contracts for SoMov.
//!
//! This crate owns the provider-agnostic vocabulary: provider identity,
//! capabilities, status, authentication state, track models, codec/container
//! mapping, source provenance, renditions, resolved streams, quality
//! presets/results, typed errors, and validated configuration.
//!
//! M1.1: security redaction, source provenance, experimental opt-in, canonical
//! codec mapping, strict deserialization validation, and the corrected Hi-Res
//! threshold are implemented with unit tests. Provider API adapters start in M2
//! and M3.

pub mod clock;
pub mod codec;
pub mod config;
pub mod errors;
pub mod models;
pub mod provider;
pub mod quality;

pub use clock::{Clock, ClockError, ManualClock, SharedClock};
pub use codec::{
    Codec, Container, ProviderDeclaredQuality, ProviderLossyTier, SourceProvenance,
    is_lossless_codec, is_lossy_codec,
};
pub use config::{
    Config, GeneralConfig, MAX_APP_NAME_LEN, MAX_METADATA_CACHE_SECONDS, MAX_SEARCH_CACHE_SECONDS,
    MAX_SEARCH_LIMIT, MAX_STREAM_CACHE_SECONDS, ProviderConfig, ProvidersConfig, ResolverConfig,
};
pub use errors::{
    ConfigError, DeliveryError, IsrcError, ProviderError, SoMovError, ValidationError,
};
pub use models::{
    AudioRendition, Isrc, MAX_ID_LEN, MAX_TEXT_FIELD_LEN, MAX_TRACK_DURATION_MS, MAX_URL_LEN,
    ManifestType, MatchMethod, ResolvedStream, TrackCandidate, TrackMatch, TrackQuery,
    UnixTimestamp,
};
pub use provider::{
    AudioProvider, AuthenticationState, Capability, CapabilityStatus, ProviderCapabilities,
    ProviderHealth, ProviderId, ProviderIdParseError, ProviderStatus, ProviderStatusReport,
    TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED,
};
pub use quality::{Quality, QualityParseError, QualityResult, is_hi_res_resolution};
