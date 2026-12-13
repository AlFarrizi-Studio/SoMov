//! Provider-agnostic domain models.
//!
//! Every model carries only metadata that is safe to serialize to an admin API
//! or a host adapter. Signed URLs live in [`ResolvedStream`] but are redacted
//! from `Debug` output.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use url::{Host, Url};

use crate::codec::{Codec, Container, ProviderDeclaredQuality, SourceProvenance};
use crate::errors::{DeliveryError, IsrcError, ValidationError};
use crate::provider::ProviderId;
use crate::quality::is_hi_res_resolution;

/// Maximum accepted length for a title, artist, or album string.
pub const MAX_TEXT_FIELD_LEN: usize = 512;
/// Maximum accepted length for an identifier.
pub const MAX_ID_LEN: usize = 256;
/// Maximum accepted URL length.
pub const MAX_URL_LEN: usize = 2_048;
/// Maximum accepted track duration (24 hours) in milliseconds.
pub const MAX_TRACK_DURATION_MS: u64 = 24 * 60 * 60 * 1_000;

/// Unix timestamp in seconds.
///
/// A newtype is used instead of `chrono`/`time` so the core domain has no
/// calendar dependency. Adapters convert it to RFC 3339 when needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnixTimestamp(i64);

impl UnixTimestamp {
    /// Creates a timestamp from a positive number of seconds since the epoch.
    pub fn new(seconds: i64) -> Result<Self, ValidationError> {
        if seconds <= 0 {
            return Err(ValidationError::OutOfRange {
                field: "unix_timestamp",
                detail: "must be a positive number of seconds".to_owned(),
            });
        }
        Ok(Self(seconds))
    }

    /// Returns the raw seconds since the epoch.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    /// Returns a timestamp `seconds` later, or `None` on overflow.
    #[must_use]
    pub fn checked_add_secs(self, seconds: u64) -> Option<Self> {
        let delta = i64::try_from(seconds).ok()?;
        let value = self.0.checked_add(delta)?;
        Self::new(value).ok()
    }

    /// Returns true when this timestamp is at or before `now`.
    #[must_use]
    pub const fn is_expired_at(self, now: Self) -> bool {
        self.0 <= now.0
    }
}

impl Serialize for UnixTimestamp {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_i64(self.0)
    }
}

impl<'de> Deserialize<'de> for UnixTimestamp {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let seconds = i64::deserialize(deserializer)?;
        Self::new(seconds).map_err(serde::de::Error::custom)
    }
}

/// A validated International Standard Recording Code.
///
/// Input may contain hyphens and lowercase letters; the stored form is the
/// compact uppercase 12-character representation, for example
/// `USABC2600001`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Isrc(String);

impl Isrc {
    /// Parses and normalizes an ISRC.
    pub fn parse(value: &str) -> Result<Self, IsrcError> {
        let normalized: String = value
            .chars()
            .filter(|character| !character.is_ascii_whitespace() && *character != '-')
            .collect();
        if normalized.is_empty() {
            return Err(IsrcError::Empty);
        }
        if !normalized.is_ascii() {
            return Err(IsrcError::InvalidFormat {
                reason: "ISRC must contain ASCII characters only".to_owned(),
            });
        }
        if normalized.len() != 12 {
            return Err(IsrcError::InvalidLength {
                actual: normalized.len(),
            });
        }

        let normalized = normalized.to_ascii_uppercase();
        let bytes = normalized.as_bytes();
        if !bytes[0..2].iter().all(u8::is_ascii_alphabetic) {
            return Err(IsrcError::InvalidFormat {
                reason: "country code must be two letters".to_owned(),
            });
        }
        if !bytes[2..5].iter().all(u8::is_ascii_alphanumeric) {
            return Err(IsrcError::InvalidFormat {
                reason: "registrant code must be three alphanumeric characters".to_owned(),
            });
        }
        if !bytes[5..12].iter().all(u8::is_ascii_digit) {
            return Err(IsrcError::InvalidFormat {
                reason: "year and designation must be seven digits".to_owned(),
            });
        }
        Ok(Self(normalized))
    }

    /// Returns the compact uppercase ISRC.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Isrc {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for Isrc {
    type Err = IsrcError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}

impl AsRef<str> for Isrc {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Serialize for Isrc {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Isrc {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).map_err(serde::de::Error::custom)
    }
}

/// Metadata supplied by the host when asking SoMov to resolve a track.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TrackQueryWire")]
pub struct TrackQuery {
    /// Track title.
    pub title: String,
    /// Primary artist or all credited artists.
    pub artist: String,
    /// Album title, when known.
    pub album: Option<String>,
    /// Duration in milliseconds, when known.
    pub duration_ms: Option<u64>,
    /// ISRC, when known.
    pub isrc: Option<Isrc>,
}

impl TrackQuery {
    /// Creates a query and validates it.
    pub fn new(
        title: impl Into<String>,
        artist: impl Into<String>,
        album: Option<String>,
        duration_ms: Option<u64>,
        isrc: Option<Isrc>,
    ) -> Result<Self, ValidationError> {
        let query = Self {
            title: title.into(),
            artist: artist.into(),
            album,
            duration_ms,
            isrc,
        };
        query.validate()?;
        Ok(query)
    }

    /// Validates required fields and numeric bounds.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_required_text("title", &self.title, MAX_TEXT_FIELD_LEN)?;
        validate_text_allow_empty("artist", &self.artist, MAX_TEXT_FIELD_LEN)?;
        validate_optional_text("album", self.album.as_deref(), MAX_TEXT_FIELD_LEN)?;
        validate_duration("duration_ms", self.duration_ms)
    }

    /// Returns true when the query includes an artist. A title-only query is
    /// valid for search, but it is not enough for automatic selection without
    /// an ISRC; the matching engine enforces that policy.
    #[must_use]
    pub fn has_artist(&self) -> bool {
        !self.artist.trim().is_empty()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackQueryWire {
    title: String,
    artist: String,
    album: Option<String>,
    duration_ms: Option<u64>,
    isrc: Option<Isrc>,
}

impl TryFrom<TrackQueryWire> for TrackQuery {
    type Error = ValidationError;

    fn try_from(wire: TrackQueryWire) -> Result<Self, Self::Error> {
        let query = Self {
            title: wire.title,
            artist: wire.artist,
            album: wire.album,
            duration_ms: wire.duration_ms,
            isrc: wire.isrc,
        };
        query.validate()?;
        Ok(query)
    }
}

/// A track returned by a provider search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "TrackCandidateWire")]
pub struct TrackCandidate {
    /// Provider that returned the row.
    pub provider: ProviderId,
    /// Provider-specific track identifier.
    pub provider_track_id: String,
    /// Track title.
    pub title: String,
    /// Artist display line. May be empty if the provider omitted it.
    pub artist: String,
    /// Album title, when present.
    pub album: Option<String>,
    /// Duration in milliseconds, when present.
    pub duration_ms: Option<u64>,
    /// ISRC, when present and valid.
    pub isrc: Option<Isrc>,
    /// Cover-art URL, when present.
    pub artwork_url: Option<String>,
    /// Whether the catalogue reports a hi-res rendition for this recording.
    pub hires_available: Option<bool>,
}

impl TrackCandidate {
    /// Validates identifiers, text bounds, duration, and artwork URL.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_required_text("provider_track_id", &self.provider_track_id, MAX_ID_LEN)?;
        validate_required_text("title", &self.title, MAX_TEXT_FIELD_LEN)?;
        validate_text_allow_empty("artist", &self.artist, MAX_TEXT_FIELD_LEN)?;
        validate_optional_text("album", self.album.as_deref(), MAX_TEXT_FIELD_LEN)?;
        validate_duration("duration_ms", self.duration_ms)?;
        if let Some(url) = &self.artwork_url {
            validate_url_common("artwork_url", url)?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackCandidateWire {
    provider: ProviderId,
    provider_track_id: String,
    title: String,
    artist: String,
    album: Option<String>,
    duration_ms: Option<u64>,
    isrc: Option<Isrc>,
    artwork_url: Option<String>,
    hires_available: Option<bool>,
}

impl TryFrom<TrackCandidateWire> for TrackCandidate {
    type Error = ValidationError;

    fn try_from(wire: TrackCandidateWire) -> Result<Self, Self::Error> {
        let candidate = Self {
            provider: wire.provider,
            provider_track_id: wire.provider_track_id,
            title: wire.title,
            artist: wire.artist,
            album: wire.album,
            duration_ms: wire.duration_ms,
            isrc: wire.isrc,
            artwork_url: wire.artwork_url,
            hires_available: wire.hires_available,
        };
        candidate.validate()?;
        Ok(candidate)
    }
}

/// Method used to decide that two rows describe the same recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMethod {
    /// Exact ISRC match.
    IsrcExact,
    /// Exact normalized title plus compatible artist and duration.
    MetadataExact,
    /// Fuzzy metadata similarity; never sufficient on its own for automatic
    /// selection without an explicit policy.
    FuzzyMetadata,
}

/// A candidate selected by the matching engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "TrackMatchWire")]
pub struct TrackMatch {
    /// Provider of the matched candidate.
    pub provider: ProviderId,
    /// Provider-specific track identifier.
    pub provider_track_id: String,
    /// Confidence between 0.0 and 1.0.
    pub confidence: f32,
    /// How the match was decided.
    pub method: MatchMethod,
    /// Whether an ISRC was present on both sides and matched exactly.
    pub isrc_verified: bool,
}

impl TrackMatch {
    /// Creates a match and validates its invariants.
    pub fn new(
        provider: ProviderId,
        provider_track_id: impl Into<String>,
        confidence: f32,
        method: MatchMethod,
        isrc_verified: bool,
    ) -> Result<Self, ValidationError> {
        let track_match = Self {
            provider,
            provider_track_id: provider_track_id.into(),
            confidence,
            method,
            isrc_verified,
        };
        track_match.validate()?;
        Ok(track_match)
    }

    /// Validates method/confidence consistency.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_required_text("provider_track_id", &self.provider_track_id, MAX_ID_LEN)?;
        validate_confidence(self.confidence)?;
        match self.method {
            MatchMethod::IsrcExact => {
                if !self.isrc_verified {
                    return Err(ValidationError::Inconsistent {
                        detail: "IsrcExact requires isrc_verified = true".to_owned(),
                    });
                }
                if self.confidence < 0.99 {
                    return Err(ValidationError::Inconsistent {
                        detail: "IsrcExact requires confidence >= 0.99".to_owned(),
                    });
                }
            }
            MatchMethod::MetadataExact => {
                if self.isrc_verified {
                    return Err(ValidationError::Inconsistent {
                        detail: "a verified ISRC must use MatchMethod::IsrcExact".to_owned(),
                    });
                }
            }
            MatchMethod::FuzzyMetadata => {
                if self.isrc_verified {
                    return Err(ValidationError::Inconsistent {
                        detail: "a verified ISRC must use MatchMethod::IsrcExact".to_owned(),
                    });
                }
                if self.confidence >= 1.0 {
                    return Err(ValidationError::Inconsistent {
                        detail: "FuzzyMetadata must have confidence below 1.0".to_owned(),
                    });
                }
            }
        }
        Ok(())
    }

    /// Returns true when this match meets an inclusive confidence threshold.
    #[must_use]
    pub fn meets_threshold(&self, threshold: f32) -> bool {
        threshold.is_finite() && (0.0..=1.0).contains(&threshold) && self.confidence >= threshold
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackMatchWire {
    provider: ProviderId,
    provider_track_id: String,
    confidence: f32,
    method: MatchMethod,
    isrc_verified: bool,
}

impl TryFrom<TrackMatchWire> for TrackMatch {
    type Error = ValidationError;

    fn try_from(wire: TrackMatchWire) -> Result<Self, Self::Error> {
        let track_match = Self {
            provider: wire.provider,
            provider_track_id: wire.provider_track_id,
            confidence: wire.confidence,
            method: wire.method,
            isrc_verified: wire.isrc_verified,
        };
        track_match.validate()?;
        Ok(track_match)
    }
}

/// Audio properties of a rendition as reported by the provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "AudioRenditionWire")]
#[allow(clippy::struct_excessive_bools)]
pub struct AudioRendition {
    /// Canonical codec.
    pub codec: Codec,
    /// Canonical container.
    pub container: Container,
    /// True when the codec itself is intrinsically lossless.
    pub codec_is_lossless: bool,
    /// Provenance of the source that produced this rendition.
    pub source_provenance: SourceProvenance,
    /// Provider-declared quality, separate from verified quality flags.
    pub provider_declared: Option<ProviderDeclaredQuality>,
    /// Bit depth in bits, when known.
    pub bit_depth: Option<u8>,
    /// Sample rate in hertz, when known.
    pub sample_rate: Option<u32>,
    /// Bitrate in bits per second, when known.
    pub bitrate: Option<u64>,
    /// Channel count, when known.
    pub channels: Option<u8>,
    /// True only when the delivered stream can honestly be called lossless.
    pub is_lossless: bool,
    /// True only when the delivered stream is lossless and above CD quality.
    pub is_hi_res: bool,
    /// True for Dolby Atmos or another immersive mix.
    pub is_atmos: bool,
}

impl AudioRendition {
    /// Creates a rendition and derives honest flags from the codec, source
    /// provenance, and resolution.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        codec: &str,
        container: &str,
        bit_depth: Option<u8>,
        sample_rate: Option<u32>,
        bitrate: Option<u64>,
        channels: Option<u8>,
        is_atmos: bool,
        source_provenance: SourceProvenance,
    ) -> Result<Self, ValidationError> {
        let codec = Codec::parse(codec);
        let container = Container::parse(container);
        let codec_is_lossless = codec.is_lossless();
        let is_lossless = !is_atmos && codec_is_lossless && source_provenance.is_lossless();
        let is_hi_res = !is_atmos && is_lossless && is_hi_res_resolution(bit_depth, sample_rate);
        let rendition = Self {
            codec,
            container,
            codec_is_lossless,
            source_provenance,
            provider_declared: None,
            bit_depth,
            sample_rate,
            bitrate,
            channels,
            is_lossless,
            is_hi_res,
            is_atmos,
        };
        rendition.validate()?;
        Ok(rendition)
    }

    /// Attaches provider-declared quality metadata and revalidates.
    pub fn with_provider_declared(
        mut self,
        declared: ProviderDeclaredQuality,
    ) -> Result<Self, ValidationError> {
        self.provider_declared = Some(declared);
        self.validate()?;
        Ok(self)
    }

    /// Validates codec fields, numeric ranges, provenance, and honesty
    /// invariants.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.codec.as_str().trim().is_empty() {
            return Err(ValidationError::EmptyField { field: "codec" });
        }
        if self.container.as_str().trim().is_empty() {
            return Err(ValidationError::EmptyField { field: "container" });
        }
        if self.codec_is_lossless != self.codec.is_lossless() {
            return Err(ValidationError::Inconsistent {
                detail: "codec_is_lossless must match the canonical codec".to_owned(),
            });
        }
        if self
            .bit_depth
            .is_some_and(|bit_depth| !(8..=64).contains(&bit_depth))
        {
            return Err(ValidationError::OutOfRange {
                field: "bit_depth",
                detail: "must be between 8 and 64".to_owned(),
            });
        }
        if self
            .sample_rate
            .is_some_and(|sample_rate| !(8_000..=768_000).contains(&sample_rate))
        {
            return Err(ValidationError::OutOfRange {
                field: "sample_rate",
                detail: "must be between 8000 and 768000 Hz".to_owned(),
            });
        }
        if self
            .bitrate
            .is_some_and(|bitrate| !(1..=10_000_000).contains(&bitrate))
        {
            return Err(ValidationError::OutOfRange {
                field: "bitrate",
                detail: "must be between 1 and 10000000 bps".to_owned(),
            });
        }
        if self
            .channels
            .is_some_and(|channels| !(1..=16).contains(&channels))
        {
            return Err(ValidationError::OutOfRange {
                field: "channels",
                detail: "must be between 1 and 16".to_owned(),
            });
        }
        if self.is_atmos && self.codec.is_lossless() {
            return Err(ValidationError::Inconsistent {
                detail: "the supported Atmos codecs are not lossless codecs".to_owned(),
            });
        }
        if let Some(declared) = self.provider_declared {
            if declared.is_lossless && !self.codec_is_lossless {
                return Err(ValidationError::Inconsistent {
                    detail: "provider-declared lossless requires a lossless codec".to_owned(),
                });
            }
            if declared.is_hi_res
                && (!declared.is_lossless
                    || !is_hi_res_resolution(self.bit_depth, self.sample_rate))
            {
                return Err(ValidationError::Inconsistent {
                    detail:
                        "provider-declared hi-res requires declared lossless and hi-res resolution"
                            .to_owned(),
                });
            }
            if declared.lossy_tier.is_some() && (self.is_atmos || !self.codec.is_lossy()) {
                return Err(ValidationError::Inconsistent {
                    detail: "provider-declared lossy tier requires a non-Atmos known lossy codec"
                        .to_owned(),
                });
            }
        }

        let expected_lossless =
            !self.is_atmos && self.codec.is_lossless() && self.source_provenance.is_lossless();
        let expected_hi_res =
            expected_lossless && is_hi_res_resolution(self.bit_depth, self.sample_rate);

        if self.is_lossless != expected_lossless {
            return Err(ValidationError::Inconsistent {
                detail: format!(
                    "is_lossless must be exactly {expected_lossless} for this codec/provenance"
                ),
            });
        }
        if self.is_hi_res != expected_hi_res {
            return Err(ValidationError::Inconsistent {
                detail: format!("is_hi_res must be exactly {expected_hi_res} for this resolution"),
            });
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)]
struct AudioRenditionWire {
    codec: Codec,
    container: Container,
    codec_is_lossless: bool,
    source_provenance: SourceProvenance,
    #[serde(default)]
    provider_declared: Option<ProviderDeclaredQuality>,
    bit_depth: Option<u8>,
    sample_rate: Option<u32>,
    bitrate: Option<u64>,
    channels: Option<u8>,
    is_lossless: bool,
    is_hi_res: bool,
    is_atmos: bool,
}

impl TryFrom<AudioRenditionWire> for AudioRendition {
    type Error = ValidationError;

    fn try_from(wire: AudioRenditionWire) -> Result<Self, Self::Error> {
        let rendition = Self {
            codec: wire.codec,
            container: wire.container,
            codec_is_lossless: wire.codec_is_lossless,
            source_provenance: wire.source_provenance,
            provider_declared: wire.provider_declared,
            bit_depth: wire.bit_depth,
            sample_rate: wire.sample_rate,
            bitrate: wire.bitrate,
            channels: wire.channels,
            is_lossless: wire.is_lossless,
            is_hi_res: wire.is_hi_res,
            is_atmos: wire.is_atmos,
        };
        rendition.validate()?;
        Ok(rendition)
    }
}

/// Transport type of a resolved stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestType {
    /// Progressive audio file.
    None,
    /// MPEG-DASH manifest or direct DASH base URL.
    Dash,
    /// HLS playlist.
    Hls,
}

impl ManifestType {
    /// Stable identifier used in JSON.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Dash => "dash",
            Self::Hls => "hls",
        }
    }
}

impl fmt::Display for ManifestType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A stream resolved by a provider adapter.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ResolvedStreamWire")]
#[allow(clippy::struct_excessive_bools)]
pub struct ResolvedStream {
    /// Provider serving the stream.
    pub provider: ProviderId,
    /// Provider-specific track identifier.
    pub track_id: String,
    /// Signed CDN URL or manifest URL. Never shown by `Debug`.
    pub url: String,
    /// Transport type.
    pub manifest_type: ManifestType,
    /// Actual rendition metadata.
    pub rendition: AudioRendition,
    /// When the URL stops working, when known.
    pub expires_at: Option<UnixTimestamp>,
    /// True when the provider returned a preview or sample.
    pub preview: bool,
    /// True when the stream is encrypted or DRM-protected.
    pub encrypted: bool,
    /// True when SoMov re-encoded the audio.
    pub transcoded: bool,
    /// True when the stream came from provider failover.
    pub fallback: bool,
}

impl fmt::Debug for ResolvedStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResolvedStream")
            .field("provider", &self.provider)
            .field("track_id", &self.track_id)
            .field("url", &"[REDACTED]")
            .field("manifest_type", &self.manifest_type)
            .field("rendition", &self.rendition)
            .field("expires_at", &self.expires_at)
            .field("preview", &self.preview)
            .field("encrypted", &self.encrypted)
            .field("transcoded", &self.transcoded)
            .field("fallback", &self.fallback)
            .finish()
    }
}

impl ResolvedStream {
    /// Creates a plain progressive stream and validates it.
    pub fn new(
        provider: ProviderId,
        track_id: impl Into<String>,
        url: impl Into<String>,
        manifest_type: ManifestType,
        rendition: AudioRendition,
    ) -> Result<Self, ValidationError> {
        let stream = Self {
            provider,
            track_id: track_id.into(),
            url: url.into(),
            manifest_type,
            rendition,
            expires_at: None,
            preview: false,
            encrypted: false,
            transcoded: false,
            fallback: false,
        };
        stream.validate()?;
        Ok(stream)
    }

    /// Validates identifiers, URL policy, rendition, and transcoding claims.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_required_text("track_id", &self.track_id, MAX_ID_LEN)?;
        validate_stream_url("url", &self.url)?;
        self.rendition.validate()?;
        if self.transcoded && self.rendition.is_hi_res {
            return Err(ValidationError::Inconsistent {
                detail: "transcoding cannot produce a hi-res claim".to_owned(),
            });
        }
        Ok(())
    }

    /// Returns true when the signed URL has reached its expiry.
    #[must_use]
    pub fn is_expired_at(&self, now: UnixTimestamp) -> bool {
        self.expires_at
            .is_some_and(|expires_at| expires_at.is_expired_at(now))
    }

    /// Rejects streams that must never be delivered to a host.
    pub fn ensure_deliverable(&self, now: UnixTimestamp) -> Result<(), DeliveryError> {
        if self.preview {
            return Err(DeliveryError::Preview);
        }
        if self.encrypted {
            return Err(DeliveryError::Encrypted);
        }
        if self.is_expired_at(now) {
            return Err(DeliveryError::Expired);
        }
        if self.transcoded && self.rendition.is_hi_res {
            return Err(DeliveryError::TranscodedHiRes);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)]
struct ResolvedStreamWire {
    provider: ProviderId,
    track_id: String,
    url: String,
    manifest_type: ManifestType,
    rendition: AudioRendition,
    expires_at: Option<UnixTimestamp>,
    preview: bool,
    encrypted: bool,
    transcoded: bool,
    fallback: bool,
}

impl TryFrom<ResolvedStreamWire> for ResolvedStream {
    type Error = ValidationError;

    fn try_from(wire: ResolvedStreamWire) -> Result<Self, Self::Error> {
        let stream = Self {
            provider: wire.provider,
            track_id: wire.track_id,
            url: wire.url,
            manifest_type: wire.manifest_type,
            rendition: wire.rendition,
            expires_at: wire.expires_at,
            preview: wire.preview,
            encrypted: wire.encrypted,
            transcoded: wire.transcoded,
            fallback: wire.fallback,
        };
        stream.validate()?;
        Ok(stream)
    }
}

/// Validates a required text field.
pub(crate) fn validate_required_text(
    field: &'static str,
    value: &str,
    max: usize,
) -> Result<(), ValidationError> {
    if value.trim().is_empty() {
        return Err(ValidationError::EmptyField { field });
    }
    if value.chars().count() > max {
        return Err(ValidationError::TooLong { field, max });
    }
    Ok(())
}

/// Validates an optional text field. `Some("")` is rejected.
pub(crate) fn validate_optional_text(
    field: &'static str,
    value: Option<&str>,
    max: usize,
) -> Result<(), ValidationError> {
    if let Some(value) = value {
        validate_required_text(field, value, max)?;
    }
    Ok(())
}

/// Validates text that may be empty (for example an artist display line).
pub(crate) fn validate_text_allow_empty(
    field: &'static str,
    value: &str,
    max: usize,
) -> Result<(), ValidationError> {
    if value.chars().count() > max {
        return Err(ValidationError::TooLong { field, max });
    }
    Ok(())
}

/// Validates a track duration in milliseconds.
pub(crate) fn validate_duration(
    field: &'static str,
    value: Option<u64>,
) -> Result<(), ValidationError> {
    if value.is_some_and(|duration| duration == 0 || duration > MAX_TRACK_DURATION_MS) {
        return Err(ValidationError::OutOfRange {
            field,
            detail: format!("must be between 1 and {MAX_TRACK_DURATION_MS} milliseconds"),
        });
    }
    Ok(())
}

/// Validates a confidence value.
pub(crate) fn validate_confidence(value: f32) -> Result<(), ValidationError> {
    if !value.is_finite() || !(0.0..=1.0).contains(&value) {
        return Err(ValidationError::InvalidConfidence { value });
    }
    Ok(())
}

fn parse_http_url(field: &'static str, value: &str) -> Result<Url, ValidationError> {
    if value.trim().is_empty() {
        return Err(ValidationError::EmptyField { field });
    }
    if value.chars().count() > MAX_URL_LEN {
        return Err(ValidationError::TooLong {
            field,
            max: MAX_URL_LEN,
        });
    }
    if value
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(ValidationError::InvalidUrl {
            field,
            detail: "URL must not contain whitespace or control characters".to_owned(),
        });
    }

    let parsed = Url::parse(value).map_err(|error| ValidationError::InvalidUrl {
        field,
        detail: format!("could not parse URL: {error}"),
    })?;

    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ValidationError::InvalidUrl {
            field,
            detail: "only http and https URLs are accepted".to_owned(),
        });
    }
    if parsed.host().is_none() {
        return Err(ValidationError::InvalidUrl {
            field,
            detail: "URL has no host".to_owned(),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ValidationError::InvalidUrl {
            field,
            detail: "URL must not contain user information".to_owned(),
        });
    }
    Ok(parsed)
}

/// Validates an HTTP(S) URL and rejects embedded credentials.
pub(crate) fn validate_url_common(field: &'static str, value: &str) -> Result<(), ValidationError> {
    parse_http_url(field, value).map(|_| ())
}

/// Validates a signed stream URL. Plain HTTP is allowed only for loopback
/// development hosts.
pub(crate) fn validate_stream_url(field: &'static str, value: &str) -> Result<(), ValidationError> {
    let parsed = parse_http_url(field, value)?;
    if parsed.scheme() == "https" {
        return Ok(());
    }
    match parsed.host() {
        Some(Host::Domain(domain)) if domain.eq_ignore_ascii_case("localhost") => Ok(()),
        Some(Host::Ipv4(address)) if address.is_loopback() => Ok(()),
        Some(Host::Ipv6(address)) if address.is_loopback() => Ok(()),
        _ => Err(ValidationError::InvalidUrl {
            field,
            detail: "plain HTTP is only allowed for loopback development hosts".to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_isrc() -> Isrc {
        Isrc::parse("USABC2600001").expect("valid ISRC")
    }

    fn sample_rendition() -> AudioRendition {
        AudioRendition::new(
            "flac",
            "flac",
            Some(24),
            Some(96_000),
            None,
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("valid rendition")
    }

    fn sample_query() -> TrackQuery {
        TrackQuery::new(
            "Midnight Signal",
            "Example Artist",
            Some("Night Drive".to_owned()),
            Some(242_000),
            Some(sample_isrc()),
        )
        .expect("valid query")
    }

    fn sample_stream() -> ResolvedStream {
        ResolvedStream {
            provider: ProviderId::Qobuz,
            track_id: "123".to_owned(),
            url: "https://cdn.example.com/audio.flac".to_owned(),
            manifest_type: ManifestType::None,
            rendition: sample_rendition(),
            expires_at: Some(UnixTimestamp::new(2_000).expect("positive")),
            preview: false,
            encrypted: false,
            transcoded: false,
            fallback: false,
        }
    }

    #[test]
    fn unix_timestamp_validation_and_serde() {
        let timestamp = UnixTimestamp::new(1_700_000_000).expect("valid");
        assert_eq!(timestamp.get(), 1_700_000_000);
        assert!(UnixTimestamp::new(0).is_err());
        assert!(UnixTimestamp::new(-1).is_err());

        let json = serde_json::to_string(&timestamp).expect("serialize");
        assert_eq!(json, "1700000000");
        let decoded: UnixTimestamp = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, timestamp);
        assert!(serde_json::from_str::<UnixTimestamp>("-5").is_err());
    }

    #[test]
    fn unix_timestamp_expiry_and_arithmetic() {
        let timestamp = UnixTimestamp::new(1_000).expect("valid");
        assert!(timestamp.is_expired_at(UnixTimestamp::new(1_000).expect("valid")));
        assert!(!timestamp.is_expired_at(UnixTimestamp::new(999).expect("valid")));
        assert_eq!(
            timestamp.checked_add_secs(500).map(UnixTimestamp::get),
            Some(1_500)
        );
        assert!(timestamp.checked_add_secs(u64::MAX).is_none());
    }

    #[test]
    fn isrc_parses_compact_and_hyphenated_values() {
        let compact = Isrc::parse("USABC2600001").expect("compact ISRC");
        let hyphenated = Isrc::parse("us-abc-26-00001").expect("hyphenated ISRC");
        let spaced = Isrc::parse("us abc 26 00001").expect("spaced ISRC");
        assert_eq!(compact.as_str(), "USABC2600001");
        assert_eq!(hyphenated, compact);
        assert_eq!(spaced, compact);
        assert_eq!(
            "US-ABC-26-00001".parse::<Isrc>().expect("from_str"),
            compact
        );
        assert_eq!(compact.to_string(), "USABC2600001");
    }

    #[test]
    fn isrc_rejects_invalid_values() {
        assert_eq!(Isrc::parse("").expect_err("empty"), IsrcError::Empty);
        assert!(matches!(
            Isrc::parse("USABC260000").expect_err("short"),
            IsrcError::InvalidLength { actual: 11 }
        ));
        for invalid in [
            "1SABC2600001",
            "USAB!2600001",
            "USABC26A0001",
            "USABC26000A1",
            "USABC26000１",
        ] {
            assert!(
                matches!(
                    Isrc::parse(invalid).expect_err("must reject"),
                    IsrcError::InvalidFormat { .. }
                ),
                "{invalid} should be rejected"
            );
        }
    }

    #[test]
    fn isrc_serde_round_trip_and_invalid_input() {
        let isrc = sample_isrc();
        let json = serde_json::to_string(&isrc).expect("serialize");
        assert_eq!(json, "\"USABC2600001\"");
        let decoded: Isrc = serde_json::from_str("\"us-abc-26-00001\"").expect("deserialize");
        assert_eq!(decoded, isrc);
        assert!(serde_json::from_str::<Isrc>("\"invalid\"").is_err());
    }

    #[test]
    fn track_query_accepts_valid_metadata() {
        let query = sample_query();
        query.validate().expect("valid query");
        assert_eq!(query.title, "Midnight Signal");
        assert_eq!(query.artist, "Example Artist");
        assert_eq!(query.duration_ms, Some(242_000));
        assert_eq!(query.isrc.as_ref().map(Isrc::as_str), Some("USABC2600001"));
    }

    #[test]
    fn track_query_rejects_invalid_metadata() {
        assert!(matches!(
            TrackQuery::new("", "Artist", None, None, None),
            Err(ValidationError::EmptyField { field: "title" })
        ));
        assert!(matches!(
            TrackQuery::new("Title", "Artist", Some("  ".to_owned()), None, None),
            Err(ValidationError::EmptyField { field: "album" })
        ));
        assert!(matches!(
            TrackQuery::new("Title", "Artist", None, Some(0), None),
            Err(ValidationError::OutOfRange {
                field: "duration_ms",
                ..
            })
        ));
        assert!(matches!(
            TrackQuery::new(
                "Title",
                "Artist",
                None,
                Some(MAX_TRACK_DURATION_MS + 1),
                None
            ),
            Err(ValidationError::OutOfRange {
                field: "duration_ms",
                ..
            })
        ));
        assert!(matches!(
            TrackQuery::new(
                "x".repeat(MAX_TEXT_FIELD_LEN + 1),
                "Artist",
                None,
                None,
                None
            ),
            Err(ValidationError::TooLong { field: "title", .. })
        ));
    }

    #[test]
    fn track_query_serde_round_trip() {
        let query = sample_query();
        let json = serde_json::to_string(&query).expect("serialize");
        let decoded: TrackQuery = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, query);
        assert!(serde_json::from_str::<TrackQuery>("{\"title\":\"x\"}").is_err());
    }

    #[test]
    fn track_query_deserialization_validates_required_fields() {
        let json = r#"{
            "title": "   ",
            "artist": "Artist",
            "album": null,
            "duration_ms": null,
            "isrc": null
        }"#;
        assert!(serde_json::from_str::<TrackQuery>(json).is_err());
    }

    #[test]
    fn track_query_allows_title_only_search() {
        let query = TrackQuery::new("Midnight Signal", "", None, None, None)
            .expect("title-only query is valid for search");
        assert!(!query.has_artist());
        assert!(query.isrc.is_none());

        let query = TrackQuery::new("Midnight Signal", "Example Artist", None, None, None)
            .expect("artist query is valid");
        assert!(query.has_artist());
    }

    #[test]
    fn track_candidate_validation() {
        let candidate = TrackCandidate {
            provider: ProviderId::Tidal,
            provider_track_id: "tidal:123".to_owned(),
            title: "Midnight Signal".to_owned(),
            artist: "Example Artist".to_owned(),
            album: Some("Night Drive".to_owned()),
            duration_ms: Some(242_000),
            isrc: Some(sample_isrc()),
            artwork_url: Some("https://resources.tidal.com/cover.jpg".to_owned()),
            hires_available: Some(true),
        };
        candidate.validate().expect("valid candidate");

        let mut invalid = candidate.clone();
        invalid.provider_track_id.clear();
        assert!(matches!(
            invalid.validate(),
            Err(ValidationError::EmptyField {
                field: "provider_track_id"
            })
        ));

        let mut invalid = candidate.clone();
        invalid.title.clear();
        assert!(matches!(
            invalid.validate(),
            Err(ValidationError::EmptyField { field: "title" })
        ));

        let mut invalid = candidate.clone();
        invalid.duration_ms = Some(0);
        assert!(matches!(
            invalid.validate(),
            Err(ValidationError::OutOfRange {
                field: "duration_ms",
                ..
            })
        ));

        let mut invalid = candidate;
        invalid.artwork_url = Some("ftp://example.com/cover.jpg".to_owned());
        assert!(matches!(
            invalid.validate(),
            Err(ValidationError::InvalidUrl {
                field: "artwork_url",
                ..
            })
        ));
    }

    #[test]
    fn track_candidate_deserialization_validates_artwork_url() {
        let json = r#"{
            "provider": "qobuz",
            "provider_track_id": "123",
            "title": "Midnight Signal",
            "artist": "Example Artist",
            "album": null,
            "duration_ms": 242000,
            "isrc": null,
            "artwork_url": "ftp://example.com/cover.jpg",
            "hires_available": null
        }"#;
        assert!(serde_json::from_str::<TrackCandidate>(json).is_err());
    }

    #[test]
    fn track_candidate_allows_missing_artist_for_catalogue_rows() {
        let candidate = TrackCandidate {
            provider: ProviderId::Qobuz,
            provider_track_id: "qobuz:1".to_owned(),
            title: "Untitled".to_owned(),
            artist: String::new(),
            album: None,
            duration_ms: None,
            isrc: None,
            artwork_url: None,
            hires_available: None,
        };
        candidate.validate().expect("artist may be empty");
    }

    #[test]
    fn track_match_invariants() {
        assert!(TrackMatch::new(ProviderId::Qobuz, "1", 1.0, MatchMethod::IsrcExact, true).is_ok());
        assert!(
            TrackMatch::new(ProviderId::Qobuz, "1", 0.5, MatchMethod::IsrcExact, true).is_err()
        );
        assert!(
            TrackMatch::new(ProviderId::Qobuz, "1", 1.0, MatchMethod::IsrcExact, false).is_err()
        );
        assert!(
            TrackMatch::new(
                ProviderId::Qobuz,
                "1",
                0.95,
                MatchMethod::MetadataExact,
                false
            )
            .is_ok()
        );
        assert!(
            TrackMatch::new(
                ProviderId::Qobuz,
                "1",
                0.95,
                MatchMethod::MetadataExact,
                true
            )
            .is_err()
        );
        assert!(
            TrackMatch::new(
                ProviderId::Tidal,
                "2",
                0.80,
                MatchMethod::FuzzyMetadata,
                false
            )
            .is_ok()
        );
        assert!(
            TrackMatch::new(
                ProviderId::Tidal,
                "2",
                1.0,
                MatchMethod::FuzzyMetadata,
                false
            )
            .is_err()
        );
    }

    #[test]
    fn track_match_confidence_and_threshold() {
        assert!(matches!(
            TrackMatch::new(
                ProviderId::Qobuz,
                "1",
                f32::NAN,
                MatchMethod::MetadataExact,
                false
            ),
            Err(ValidationError::InvalidConfidence { .. })
        ));
        assert!(matches!(
            TrackMatch::new(
                ProviderId::Qobuz,
                "1",
                1.1,
                MatchMethod::MetadataExact,
                false
            ),
            Err(ValidationError::InvalidConfidence { .. })
        ));
        let track_match = TrackMatch::new(
            ProviderId::Qobuz,
            "1",
            0.95,
            MatchMethod::MetadataExact,
            false,
        )
        .expect("valid match");
        assert!(track_match.meets_threshold(0.90));
        assert!(!track_match.meets_threshold(0.96));
        assert!(!track_match.meets_threshold(f32::NAN));
    }

    #[test]
    fn track_match_deserialization_validates_confidence() {
        let json = r#"{
            "provider": "qobuz",
            "provider_track_id": "1",
            "confidence": 1.5,
            "method": "metadata_exact",
            "isrc_verified": false
        }"#;
        assert!(serde_json::from_str::<TrackMatch>(json).is_err());
    }

    #[test]
    fn audio_rendition_derives_flags() {
        let hi_res = sample_rendition();
        assert!(hi_res.codec_is_lossless);
        assert!(hi_res.is_lossless);
        assert!(hi_res.is_hi_res);

        let cd = AudioRendition::new(
            "flac",
            "flac",
            Some(16),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("valid");
        assert!(cd.is_lossless);
        assert!(!cd.is_hi_res);

        let bit_depth_hires = AudioRendition::new(
            "flac",
            "flac",
            Some(24),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("valid");
        assert!(bit_depth_hires.is_hi_res);

        let rate_hires = AudioRendition::new(
            "flac",
            "flac",
            Some(16),
            Some(48_000),
            None,
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("valid");
        assert!(rate_hires.is_hi_res);

        let mp3 = AudioRendition::new(
            "mp3",
            "mp3",
            Some(16),
            Some(44_100),
            Some(320_000),
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("valid");
        assert!(!mp3.codec_is_lossless);
        assert!(!mp3.is_lossless);
        assert!(!mp3.is_hi_res);

        let atmos = AudioRendition::new(
            "eac3",
            "m4a",
            Some(16),
            Some(48_000),
            Some(768_000),
            Some(6),
            true,
            SourceProvenance::Lossy,
        )
        .expect("valid");
        assert!(atmos.is_atmos);
        assert!(!atmos.is_lossless);
        assert!(!atmos.is_hi_res);
    }

    #[test]
    fn provider_declared_quality_is_separate_from_verified_flags() {
        let rendition = AudioRendition::new(
            "flac",
            "flac",
            Some(24),
            Some(96_000),
            None,
            Some(2),
            false,
            SourceProvenance::ProviderDeclared,
        )
        .expect("valid")
        .with_provider_declared(ProviderDeclaredQuality {
            is_lossless: true,
            is_hi_res: true,
            lossy_tier: None,
        })
        .expect("declared quality");

        assert!(rendition.codec_is_lossless);
        assert_eq!(
            rendition.source_provenance,
            SourceProvenance::ProviderDeclared
        );
        assert_eq!(
            rendition.provider_declared,
            Some(ProviderDeclaredQuality {
                is_lossless: true,
                is_hi_res: true,
                lossy_tier: None
            })
        );
        assert!(!rendition.is_lossless);
        assert!(!rendition.is_hi_res);

        let mp3 = AudioRendition::new(
            "mp3",
            "mp3",
            Some(16),
            Some(44_100),
            Some(320_000),
            Some(2),
            false,
            SourceProvenance::Unknown,
        )
        .expect("valid");
        assert!(
            mp3.clone()
                .with_provider_declared(ProviderDeclaredQuality {
                    is_lossless: true,
                    is_hi_res: false,
                    lossy_tier: None
                })
                .is_err()
        );

        let cd = AudioRendition::new(
            "flac",
            "flac",
            Some(16),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::ProviderDeclared,
        )
        .expect("valid");
        assert!(
            cd.with_provider_declared(ProviderDeclaredQuality {
                is_lossless: true,
                is_hi_res: true,
                lossy_tier: None
            })
            .is_err()
        );
    }

    #[test]
    fn lossless_claim_requires_lossless_source_provenance() {
        let from_lossy = AudioRendition::new(
            "flac",
            "flac",
            Some(24),
            Some(96_000),
            None,
            Some(2),
            false,
            SourceProvenance::Lossy,
        )
        .expect("structurally valid");
        assert!(from_lossy.codec_is_lossless);
        assert!(!from_lossy.is_lossless);
        assert!(!from_lossy.is_hi_res);

        let unknown = AudioRendition::new(
            "flac",
            "flac",
            Some(16),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::Unknown,
        )
        .expect("structurally valid");
        assert!(!unknown.is_lossless);
        assert!(!unknown.is_hi_res);
    }

    #[test]
    fn audio_rendition_flags_must_equal_exact_derivation() {
        let lossless_hi_res = AudioRendition::new(
            "flac",
            "flac",
            Some(24),
            Some(96_000),
            None,
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("valid");
        assert!(lossless_hi_res.is_lossless);
        assert!(lossless_hi_res.is_hi_res);
        lossless_hi_res.validate().expect("exact flags");

        let mut forged = lossless_hi_res.clone();
        forged.is_lossless = false;
        forged.is_hi_res = false;
        assert!(
            forged.validate().is_err(),
            "under-claiming lossless on a lossless source must be rejected"
        );

        let mut forged = lossless_hi_res.clone();
        forged.is_hi_res = false;
        assert!(
            forged.validate().is_err(),
            "is_hi_res must be derived exactly from resolution"
        );

        let lossy_source = AudioRendition::new(
            "flac",
            "flac",
            Some(24),
            Some(96_000),
            None,
            Some(2),
            false,
            SourceProvenance::Lossy,
        )
        .expect("valid");
        assert!(!lossy_source.is_lossless);
        assert!(!lossy_source.is_hi_res);
        lossy_source.validate().expect("exact lossy source flags");

        let unknown_source = AudioRendition::new(
            "flac",
            "flac",
            Some(16),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::Unknown,
        )
        .expect("valid");
        assert!(!unknown_source.is_lossless);
        assert!(!unknown_source.is_hi_res);
        unknown_source
            .validate()
            .expect("exact unknown source flags");

        let mut forged = unknown_source;
        forged.is_lossless = true;
        forged.is_hi_res = false;
        assert!(
            forged.validate().is_err(),
            "unknown provenance must not claim lossless"
        );

        let cd_lossless = AudioRendition::new(
            "flac",
            "flac",
            Some(16),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("valid");
        assert!(cd_lossless.is_lossless);
        assert!(!cd_lossless.is_hi_res);
        cd_lossless.validate().expect("exact CD flags");

        let mut forged = cd_lossless;
        forged.is_hi_res = true;
        assert!(
            forged.validate().is_err(),
            "CD resolution must not claim hi-res"
        );
    }

    #[test]
    fn non_codec_containers_cannot_be_claimed_lossless() {
        let wav = AudioRendition::new(
            "wav",
            "wav",
            Some(16),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("valid but not lossless by codec");
        assert!(!wav.codec.is_known());
        assert!(!wav.codec_is_lossless);
        assert!(!wav.is_lossless);

        let m4a = AudioRendition::new(
            "m4a",
            "m4a",
            Some(16),
            Some(44_100),
            Some(256_000),
            Some(2),
            false,
            SourceProvenance::Lossy,
        )
        .expect("valid");
        assert!(!m4a.codec.is_known());
        assert!(!m4a.is_lossless);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn audio_rendition_rejects_bad_ranges() {
        assert!(
            AudioRendition::new(
                "",
                "flac",
                None,
                None,
                None,
                None,
                false,
                SourceProvenance::Unknown
            )
            .is_err()
        );
        assert!(
            AudioRendition::new(
                "flac",
                "",
                None,
                None,
                None,
                None,
                false,
                SourceProvenance::Unknown
            )
            .is_err()
        );
        assert!(
            AudioRendition::new(
                "flac",
                "flac",
                Some(7),
                None,
                None,
                None,
                false,
                SourceProvenance::Lossless
            )
            .is_err()
        );
        assert!(
            AudioRendition::new(
                "flac",
                "flac",
                Some(65),
                None,
                None,
                None,
                false,
                SourceProvenance::Lossless
            )
            .is_err()
        );
        assert!(
            AudioRendition::new(
                "flac",
                "flac",
                None,
                Some(1),
                None,
                None,
                false,
                SourceProvenance::Lossless
            )
            .is_err()
        );
        assert!(
            AudioRendition::new(
                "flac",
                "flac",
                None,
                Some(768_001),
                None,
                None,
                false,
                SourceProvenance::Lossless
            )
            .is_err()
        );
        assert!(
            AudioRendition::new(
                "flac",
                "flac",
                None,
                None,
                Some(0),
                None,
                false,
                SourceProvenance::Lossless
            )
            .is_err()
        );
        assert!(
            AudioRendition::new(
                "flac",
                "flac",
                None,
                None,
                None,
                Some(0),
                false,
                SourceProvenance::Lossless
            )
            .is_err()
        );
        assert!(
            AudioRendition::new(
                "flac",
                "flac",
                None,
                None,
                None,
                Some(17),
                false,
                SourceProvenance::Lossless
            )
            .is_err()
        );
    }

    #[test]
    fn audio_rendition_rejects_inconsistent_flags() {
        let base = sample_rendition();

        let mut invalid = base.clone();
        invalid.codec_is_lossless = false;
        assert!(
            invalid.validate().is_err(),
            "lossless codec cannot lie about codec_is_lossless"
        );

        let mut invalid = base.clone();
        invalid.bit_depth = Some(16);
        invalid.sample_rate = Some(44_100);
        assert!(matches!(
            invalid.validate(),
            Err(ValidationError::Inconsistent { .. })
        ));

        let mut invalid = base.clone();
        invalid.source_provenance = SourceProvenance::Lossy;
        assert!(matches!(
            invalid.validate(),
            Err(ValidationError::Inconsistent { .. })
        ));

        let mut invalid = base;
        invalid.is_atmos = true;
        invalid.source_provenance = SourceProvenance::Lossy;
        assert!(matches!(
            invalid.validate(),
            Err(ValidationError::Inconsistent { .. })
        ));

        let mut invalid = sample_rendition();
        invalid.is_atmos = true;
        invalid.is_lossless = false;
        invalid.is_hi_res = false;
        invalid.source_provenance = SourceProvenance::Lossless;
        assert!(
            invalid.validate().is_err(),
            "Atmos cannot use a lossless codec in this project"
        );
    }

    #[test]
    fn audio_rendition_deserialization_validates_ranges() {
        let json = r#"{
            "codec": "flac",
            "container": "flac",
            "codec_is_lossless": true,
            "source_provenance": "lossless",
            "bit_depth": 16,
            "sample_rate": 1,
            "bitrate": null,
            "channels": 2,
            "is_lossless": true,
            "is_hi_res": false,
            "is_atmos": false
        }"#;
        assert!(serde_json::from_str::<AudioRendition>(json).is_err());
    }

    #[test]
    fn resolved_stream_validation_and_delivery() {
        let stream = sample_stream();
        stream.validate().expect("valid stream");
        let now = UnixTimestamp::new(1_000).expect("valid");
        stream.ensure_deliverable(now).expect("deliverable");
        assert!(!stream.is_expired_at(now));
        assert!(stream.is_expired_at(UnixTimestamp::new(2_000).expect("valid")));

        let mut preview = stream.clone();
        preview.preview = true;
        assert_eq!(preview.ensure_deliverable(now), Err(DeliveryError::Preview));

        let mut encrypted = stream.clone();
        encrypted.encrypted = true;
        assert_eq!(
            encrypted.ensure_deliverable(now),
            Err(DeliveryError::Encrypted)
        );

        let mut expired = stream.clone();
        expired.expires_at = Some(UnixTimestamp::new(900).expect("valid"));
        assert_eq!(expired.ensure_deliverable(now), Err(DeliveryError::Expired));

        let mut transcoded = stream;
        transcoded.transcoded = true;
        assert!(matches!(
            transcoded.validate(),
            Err(ValidationError::Inconsistent { .. })
        ));
        assert_eq!(
            transcoded.ensure_deliverable(now),
            Err(DeliveryError::TranscodedHiRes)
        );
    }

    #[test]
    fn resolved_stream_debug_redacts_signed_url() {
        let stream = sample_stream();
        let debug = format!("{stream:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("cdn.example.com"));
        assert!(!debug.contains("audio.flac"));

        let json = serde_json::to_string(&stream).expect("serialize");
        assert!(json.contains("cdn.example.com"));
        assert!(json.contains("audio.flac"));
    }

    #[test]
    fn resolved_stream_rejects_bad_urls() {
        let mut stream = sample_stream();
        stream.track_id.clear();
        assert!(matches!(
            stream.validate(),
            Err(ValidationError::EmptyField { field: "track_id" })
        ));

        let mut stream = sample_stream();
        stream.url.clear();
        assert!(matches!(
            stream.validate(),
            Err(ValidationError::EmptyField { field: "url" })
        ));

        for url in [
            "ftp://example.com/a.flac",
            "http://example.com/a.flac",
            "https://user:pass@example.com/a.flac",
            "https://",
            "https://example.com/a b.flac",
        ] {
            let mut stream = sample_stream();
            stream.url = url.to_owned();
            assert!(
                matches!(stream.validate(), Err(ValidationError::InvalidUrl { .. })),
                "{url} should be rejected"
            );
        }

        for url in [
            "https://cdn.example.com/a.flac",
            "http://localhost:8080/a.flac",
            "http://127.0.0.1/a.flac",
            "http://[::1]:8080/a.flac",
        ] {
            let mut stream = sample_stream();
            stream.url = url.to_owned();
            stream.validate().expect("URL should be accepted");
        }
    }

    #[test]
    fn resolved_stream_deserialization_validates_url() {
        let stream = sample_stream();
        let mut json = serde_json::to_value(&stream).expect("serialize");
        json["url"] = serde_json::Value::String("ftp://example.com/a.flac".to_owned());
        assert!(serde_json::from_value::<ResolvedStream>(json).is_err());
    }

    #[test]
    fn resolved_stream_serde_round_trip() {
        let stream = sample_stream();
        let json = serde_json::to_string(&stream).expect("serialize");
        let decoded: ResolvedStream = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, stream);
        assert!(json.contains("\"manifest_type\":\"none\""));
    }

    #[test]
    fn manifest_type_serde_values() {
        assert_eq!(
            serde_json::to_string(&ManifestType::None).expect("serialize"),
            "\"none\""
        );
        assert_eq!(
            serde_json::to_string(&ManifestType::Dash).expect("serialize"),
            "\"dash\""
        );
        assert_eq!(
            serde_json::to_string(&ManifestType::Hls).expect("serialize"),
            "\"hls\""
        );
    }

    #[test]
    fn confidence_boundaries() {
        assert!(validate_confidence(0.0).is_ok());
        assert!(validate_confidence(1.0).is_ok());
        assert!(validate_confidence(0.5).is_ok());
        for invalid in [-0.1, 1.1, f32::NAN, f32::INFINITY] {
            assert!(matches!(
                validate_confidence(invalid),
                Err(ValidationError::InvalidConfidence { .. })
            ));
        }
    }
}
