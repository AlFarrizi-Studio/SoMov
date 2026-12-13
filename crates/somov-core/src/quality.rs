//! Canonical quality presets and the quality-result contract.
//!
//! The resolver never reports a quality that the rendition and its source
//! provenance do not prove.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

use crate::codec::{
    Codec, Container, ProviderDeclaredQuality, ProviderLossyTier, SourceProvenance,
};
use crate::errors::ValidationError;
use crate::models::{AudioRendition, validate_confidence, validate_optional_text};
use crate::provider::ProviderId;

/// Maximum length of a human-readable quality reason.
pub const MAX_REASON_LEN: usize = 512;

/// Quality preset requested by a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Quality {
    /// Best rendition that is actually available; may fall back to lossy.
    Best,
    /// Strict lossless above CD resolution.
    HiResLossless,
    /// Strict lossless at or above CD resolution.
    Lossless,
    /// Best available lossy rendition.
    High,
    /// Lowest available lossy rendition.
    Low,
    /// Provider-specific normal tier, when one exists.
    Normal,
    /// Native passthrough without re-encoding.
    Original,
}

impl Quality {
    /// Stable identifier used in JSON and configuration.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Best => "best",
            Self::HiResLossless => "hi_res_lossless",
            Self::Lossless => "lossless",
            Self::High => "high",
            Self::Low => "low",
            Self::Normal => "normal",
            Self::Original => "original",
        }
    }

    /// Human-readable name used in diagnostics.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Best => "best available",
            Self::HiResLossless => "hi-res lossless",
            Self::Lossless => "lossless",
            Self::High => "high",
            Self::Low => "low",
            Self::Normal => "normal",
            Self::Original => "original",
        }
    }

    /// Returns true when a lossy fallback would violate the preset.
    #[must_use]
    pub const fn is_strict_lossless(self) -> bool {
        matches!(self, Self::HiResLossless | Self::Lossless)
    }

    /// Returns true when the preset requires a lossless rendition.
    #[must_use]
    pub const fn requires_lossless(self) -> bool {
        self.is_strict_lossless()
    }

    /// Returns true when the preset requires a Hi-Res rendition.
    #[must_use]
    pub const fn requires_hi_res(self) -> bool {
        matches!(self, Self::HiResLossless)
    }

    /// Returns whether the resolver may return a lossy rendition for this
    /// preset. `Original` never falls back because it is a passthrough request.
    #[must_use]
    pub const fn allows_lossy_fallback(self) -> bool {
        matches!(self, Self::Best | Self::High | Self::Low | Self::Normal)
    }
}

impl fmt::Display for Quality {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.display_name())
    }
}

/// Error returned when a quality string is not recognized.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("unknown quality value: {value}")]
pub struct QualityParseError {
    /// The rejected input.
    pub value: String,
}

impl FromStr for Quality {
    type Err = QualityParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        // Removing separators makes `hi-res`, `hi_res`, and `hires` equivalent.
        let normalized = value
            .trim()
            .to_ascii_lowercase()
            .replace(['-', '_', ' '], "");

        let quality = match normalized.as_str() {
            "max" | "best" | "auto" | "maximum" => Self::Best,
            // Core treats `hires` as the strict preset. The BitChord adapter
            // maps its legacy `hires` value to `Best` before calling the core.
            "hires" | "highres" | "highresolution" | "hireslossless" => Self::HiResLossless,
            "lossless" | "flac" | "cd" | "cdquality" | "alac" => Self::Lossless,
            "high" | "320" | "256" | "mp3" | "mp3320" | "aac" => Self::High,
            "low" | "128" | "96" | "64" | "min" | "minimum" | "saver" | "datasaver" => Self::Low,
            "normal" => Self::Normal,
            "original" | "native" | "passthrough" => Self::Original,
            _ => {
                return Err(QualityParseError {
                    value: value.to_owned(),
                });
            }
        };
        Ok(quality)
    }
}

impl Serialize for Quality {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Quality {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(serde::de::Error::custom)
    }
}

/// Returns true when the resolution exceeds CD quality.
///
/// SoMov follows the original specification: bit depth >= 24 OR sample rate
/// greater than 44.1 kHz (so 48, 88.2, and 96 kHz qualify).
#[must_use]
pub fn is_hi_res_resolution(bit_depth: Option<u8>, sample_rate: Option<u32>) -> bool {
    bit_depth.is_some_and(|depth| depth >= 24) || sample_rate.is_some_and(|rate| rate > 44_100)
}

/// The effective result of a resolve request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "QualityResultWire")]
#[allow(clippy::struct_excessive_bools)]
pub struct QualityResult {
    /// Preset the host requested.
    pub requested: Quality,
    /// Quality that was actually delivered.
    pub actual: Quality,
    /// Actual codec.
    pub codec: Codec,
    /// Actual container.
    pub container: Container,
    /// True when the codec itself is intrinsically lossless.
    pub codec_is_lossless: bool,
    /// Provenance of the source that produced the rendition.
    pub source_provenance: SourceProvenance,
    /// Provider-declared quality, separate from verified quality flags.
    pub provider_declared: Option<ProviderDeclaredQuality>,
    /// Actual bit depth, when known.
    pub bit_depth: Option<u8>,
    /// Actual sample rate, when known.
    pub sample_rate: Option<u32>,
    /// Actual bitrate in bits per second, when known.
    pub bitrate: Option<u64>,
    /// Whether the delivered stream is lossless.
    pub is_lossless: bool,
    /// Whether the delivered stream is Hi-Res.
    pub is_hi_res: bool,
    /// Whether the delivered stream is an immersive mix.
    pub is_atmos: bool,
    /// Provider that delivered the stream.
    pub provider: ProviderId,
    /// Confidence of the track match, between 0.0 and 1.0.
    pub match_confidence: f32,
    /// Explanation when the result differs from the request.
    pub reason: Option<String>,
}

impl QualityResult {
    /// Builds a result from an actual rendition.
    pub fn from_rendition(
        requested: Quality,
        actual: Quality,
        rendition: &AudioRendition,
        provider: ProviderId,
        match_confidence: f32,
        reason: Option<String>,
    ) -> Result<Self, ValidationError> {
        let result = Self {
            requested,
            actual,
            codec: rendition.codec.clone(),
            container: rendition.container.clone(),
            codec_is_lossless: rendition.codec_is_lossless,
            source_provenance: rendition.source_provenance,
            provider_declared: rendition.provider_declared,
            bit_depth: rendition.bit_depth,
            sample_rate: rendition.sample_rate,
            bitrate: rendition.bitrate,
            is_lossless: rendition.is_lossless,
            is_hi_res: rendition.is_hi_res,
            is_atmos: rendition.is_atmos,
            provider,
            match_confidence,
            reason,
        };
        result.validate()?;
        Ok(result)
    }

    /// Validates the actual label, flags, provenance, strict presets, and
    /// confidence.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_confidence(self.match_confidence)?;
        validate_optional_text("reason", self.reason.as_deref(), MAX_REASON_LEN)?;

        let rendition = AudioRendition {
            codec: self.codec.clone(),
            container: self.container.clone(),
            codec_is_lossless: self.codec_is_lossless,
            source_provenance: self.source_provenance,
            provider_declared: self.provider_declared,
            bit_depth: self.bit_depth,
            sample_rate: self.sample_rate,
            bitrate: self.bitrate,
            channels: None,
            is_lossless: self.is_lossless,
            is_hi_res: self.is_hi_res,
            is_atmos: self.is_atmos,
        };
        rendition.validate()?;

        if self.actual == Quality::Best {
            return Err(ValidationError::Inconsistent {
                detail: "actual quality must be concrete, not 'best'".to_owned(),
            });
        }

        match self.actual {
            Quality::HiResLossless => {
                if !self.is_hi_res || !self.is_lossless {
                    return Err(ValidationError::Inconsistent {
                        detail: "actual hi-res lossless requires hi-res lossless flags".to_owned(),
                    });
                }
                if !self.source_provenance.is_lossless() {
                    return Err(ValidationError::Inconsistent {
                        detail: "hi-res lossless requires verified lossless provenance".to_owned(),
                    });
                }
            }
            Quality::Lossless => {
                if !self.is_lossless || self.is_hi_res {
                    return Err(ValidationError::Inconsistent {
                        detail: "actual lossless requires lossless and non-hi-res flags".to_owned(),
                    });
                }
                if !self.source_provenance.is_lossless() {
                    return Err(ValidationError::Inconsistent {
                        detail: "lossless requires verified lossless provenance".to_owned(),
                    });
                }
            }
            Quality::High | Quality::Low | Quality::Normal => {
                if self.is_lossless {
                    return Err(ValidationError::Inconsistent {
                        detail: "a lossy actual quality cannot be marked lossless".to_owned(),
                    });
                }
                if !self.codec.is_lossy() {
                    return Err(ValidationError::Inconsistent {
                        detail: format!(
                            "{actual} requires a known lossy codec, got {codec}",
                            actual = self.actual,
                            codec = self.codec
                        ),
                    });
                }
                let expected_tier = match self.actual {
                    Quality::High => ProviderLossyTier::High,
                    Quality::Low => ProviderLossyTier::Low,
                    Quality::Normal => ProviderLossyTier::Normal,
                    _ => unreachable!("matched lossy tiers only"),
                };
                let attested_tier = self
                    .provider_declared
                    .and_then(|declared| declared.lossy_tier);
                if attested_tier != Some(expected_tier) {
                    return Err(ValidationError::Inconsistent {
                        detail: format!(
                            "{actual} requires explicit {expected_tier} provider tier evidence",
                            actual = self.actual
                        ),
                    });
                }
            }
            Quality::Original => {}
            Quality::Best => unreachable!("rejected above"),
        }

        if self.requested.requires_hi_res() && self.actual != Quality::HiResLossless {
            return Err(ValidationError::Inconsistent {
                detail: "strict hi-res request cannot be satisfied by a lower rendition".to_owned(),
            });
        }
        if self.requested.requires_lossless() && !self.is_lossless {
            return Err(ValidationError::Inconsistent {
                detail: "strict lossless request cannot be satisfied by a lossy rendition"
                    .to_owned(),
            });
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)]
struct QualityResultWire {
    requested: Quality,
    actual: Quality,
    codec: Codec,
    container: Container,
    codec_is_lossless: bool,
    source_provenance: SourceProvenance,
    #[serde(default)]
    provider_declared: Option<ProviderDeclaredQuality>,
    bit_depth: Option<u8>,
    sample_rate: Option<u32>,
    bitrate: Option<u64>,
    is_lossless: bool,
    is_hi_res: bool,
    is_atmos: bool,
    provider: ProviderId,
    match_confidence: f32,
    reason: Option<String>,
}

impl TryFrom<QualityResultWire> for QualityResult {
    type Error = ValidationError;

    fn try_from(wire: QualityResultWire) -> Result<Self, Self::Error> {
        let result = Self {
            requested: wire.requested,
            actual: wire.actual,
            codec: wire.codec,
            container: wire.container,
            codec_is_lossless: wire.codec_is_lossless,
            source_provenance: wire.source_provenance,
            provider_declared: wire.provider_declared,
            bit_depth: wire.bit_depth,
            sample_rate: wire.sample_rate,
            bitrate: wire.bitrate,
            is_lossless: wire.is_lossless,
            is_hi_res: wire.is_hi_res,
            is_atmos: wire.is_atmos,
            provider: wire.provider,
            match_confidence: wire.match_confidence,
            reason: wire.reason,
        };
        result.validate()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hi_res_rendition() -> AudioRendition {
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

    fn cd_rendition() -> AudioRendition {
        AudioRendition::new(
            "flac",
            "flac",
            Some(16),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("valid rendition")
    }

    fn mp3_rendition() -> AudioRendition {
        AudioRendition::new(
            "mp3",
            "mp3",
            Some(16),
            Some(44_100),
            Some(320_000),
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("valid rendition")
    }

    fn mp3_with_tier(tier: ProviderLossyTier) -> AudioRendition {
        mp3_rendition()
            .with_provider_declared(ProviderDeclaredQuality {
                is_lossless: false,
                is_hi_res: false,
                lossy_tier: Some(tier),
            })
            .expect("declared lossy tier")
    }

    fn flac_from_lossy_source() -> AudioRendition {
        AudioRendition::new(
            "flac",
            "flac",
            Some(24),
            Some(96_000),
            None,
            Some(2),
            false,
            SourceProvenance::Lossy,
        )
        .expect("structurally valid")
    }

    fn unknown_codec_rendition() -> AudioRendition {
        AudioRendition::new(
            "application/octet-stream",
            "application/octet-stream",
            Some(16),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::Unknown,
        )
        .expect("structurally valid")
    }

    #[test]
    fn quality_parses_canonical_values_and_aliases() {
        for (input, expected) in [
            ("best", Quality::Best),
            ("max", Quality::Best),
            ("AUTO", Quality::Best),
            ("hires", Quality::HiResLossless),
            ("hi-res", Quality::HiResLossless),
            ("hi_res_lossless", Quality::HiResLossless),
            ("HI_RES_LOSSLESS", Quality::HiResLossless),
            ("hi-res-lossless", Quality::HiResLossless),
            ("flac", Quality::Lossless),
            ("CD", Quality::Lossless),
            ("320", Quality::High),
            ("mp3", Quality::High),
            ("128", Quality::Low),
            ("data-saver", Quality::Low),
            ("normal", Quality::Normal),
            ("original", Quality::Original),
        ] {
            assert_eq!(input.parse::<Quality>().expect(input), expected);
        }
    }

    #[test]
    fn quality_rejects_unknown_values() {
        let error = "ultra".parse::<Quality>().expect_err("must reject");
        assert_eq!(error.value, "ultra");
        assert!(error.to_string().contains("ultra"));
    }

    #[test]
    fn quality_serde_round_trip() {
        for quality in [
            Quality::Best,
            Quality::HiResLossless,
            Quality::Lossless,
            Quality::High,
            Quality::Low,
            Quality::Normal,
            Quality::Original,
        ] {
            let json = serde_json::to_string(&quality).expect("serialize");
            let decoded: Quality = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(decoded, quality);
        }
        assert_eq!(
            serde_json::to_string(&Quality::HiResLossless).expect("serialize"),
            "\"hi_res_lossless\""
        );
        assert_eq!(
            serde_json::from_str::<Quality>("\"MAX\"").expect("alias"),
            Quality::Best
        );
    }

    #[test]
    fn quality_classification() {
        assert!(Quality::HiResLossless.is_strict_lossless());
        assert!(Quality::Lossless.is_strict_lossless());
        assert!(!Quality::Best.is_strict_lossless());
        assert!(Quality::HiResLossless.requires_hi_res());
        assert!(!Quality::Lossless.requires_hi_res());
        assert!(Quality::Best.allows_lossy_fallback());
        assert!(Quality::High.allows_lossy_fallback());
        assert!(Quality::Low.allows_lossy_fallback());
        assert!(Quality::Normal.allows_lossy_fallback());
        assert!(!Quality::Lossless.allows_lossy_fallback());
        assert!(!Quality::HiResLossless.allows_lossy_fallback());
        assert!(!Quality::Original.allows_lossy_fallback());
    }

    #[test]
    fn quality_result_accepts_honest_hi_res() {
        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::HiResLossless,
            &hi_res_rendition(),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result");
        assert!(result.codec_is_lossless);
        assert!(result.is_lossless);
        assert!(result.is_hi_res);
        assert!(!result.is_atmos);
        result.validate().expect("valid");
    }

    #[test]
    fn quality_result_rejects_best_as_actual() {
        let mut result = QualityResult::from_rendition(
            Quality::Best,
            Quality::HiResLossless,
            &hi_res_rendition(),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result");
        result.actual = Quality::Best;
        assert!(matches!(
            result.validate(),
            Err(ValidationError::Inconsistent { .. })
        ));
    }

    #[test]
    fn quality_result_rejects_inconsistent_actual_flags() {
        let mut result = QualityResult::from_rendition(
            Quality::Best,
            Quality::HiResLossless,
            &hi_res_rendition(),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result");
        result.is_hi_res = false;
        assert!(matches!(
            result.validate(),
            Err(ValidationError::Inconsistent { .. })
        ));

        let mut result = QualityResult::from_rendition(
            Quality::Best,
            Quality::Lossless,
            &cd_rendition(),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result");
        result.is_hi_res = true;
        assert!(matches!(
            result.validate(),
            Err(ValidationError::Inconsistent { .. })
        ));

        let mut result = QualityResult::from_rendition(
            Quality::High,
            Quality::High,
            &mp3_with_tier(ProviderLossyTier::High),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result");
        result.is_lossless = true;
        assert!(result.validate().is_err());
    }

    #[test]
    fn quality_result_enforces_strict_requests() {
        let lowered = QualityResult::from_rendition(
            Quality::HiResLossless,
            Quality::Lossless,
            &cd_rendition(),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect_err("strict hi-res must not downgrade");
        assert!(matches!(lowered, ValidationError::Inconsistent { .. }));

        let lossy = QualityResult::from_rendition(
            Quality::Lossless,
            Quality::High,
            &mp3_rendition(),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect_err("strict lossless must not downgrade");
        assert!(matches!(lossy, ValidationError::Inconsistent { .. }));

        QualityResult::from_rendition(
            Quality::Lossless,
            Quality::HiResLossless,
            &hi_res_rendition(),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("an upgrade is honest and allowed");
    }

    #[test]
    fn quality_result_lossless_must_not_hide_hi_res() {
        assert!(
            QualityResult::from_rendition(
                Quality::Best,
                Quality::Lossless,
                &hi_res_rendition(),
                ProviderId::Qobuz,
                0.99,
                None,
            )
            .is_err(),
            "actual Lossless cannot carry a 24/96 rendition"
        );

        let mut forged = QualityResult::from_rendition(
            Quality::Best,
            Quality::HiResLossless,
            &hi_res_rendition(),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result");
        forged.actual = Quality::Lossless;
        forged.is_hi_res = false;
        assert!(
            forged.validate().is_err(),
            "24/96 must derive is_hi_res = true regardless of the label"
        );
    }

    #[test]
    fn quality_result_hi_res_requires_all_invariants() {
        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::HiResLossless,
            &hi_res_rendition(),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid hi-res result");
        result.validate().expect("valid invariants");

        let mut invalid = result.clone();
        invalid.is_lossless = false;
        assert!(invalid.validate().is_err());

        let mut invalid = result.clone();
        invalid.is_hi_res = false;
        assert!(invalid.validate().is_err());

        let mut invalid = result.clone();
        invalid.source_provenance = SourceProvenance::Lossy;
        assert!(invalid.validate().is_err());

        let mut invalid = result;
        invalid.bit_depth = Some(16);
        invalid.sample_rate = Some(44_100);
        assert!(
            invalid.validate().is_err(),
            "hi-res label requires hi-res resolution"
        );
    }

    #[test]
    fn known_lossy_codec_without_tier_evidence_cannot_report_high() {
        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::High,
            &mp3_rendition(),
            ProviderId::Qobuz,
            0.99,
            Some("no tier evidence".to_owned()),
        );
        assert!(
            result.is_err(),
            "lossy codec alone must not prove the High tier"
        );
    }

    #[test]
    fn known_lossy_codec_without_tier_evidence_cannot_report_low() {
        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::Low,
            &mp3_rendition(),
            ProviderId::Qobuz,
            0.99,
            Some("no tier evidence".to_owned()),
        );
        assert!(
            result.is_err(),
            "lossy codec alone must not prove the Low tier"
        );
    }

    #[test]
    fn known_lossy_codec_without_tier_evidence_cannot_report_normal() {
        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::Normal,
            &mp3_rendition(),
            ProviderId::Qobuz,
            0.99,
            Some("no tier evidence".to_owned()),
        );
        assert!(
            result.is_err(),
            "lossy codec alone must not prove the Normal tier"
        );
    }

    #[test]
    fn unknown_codec_cannot_report_normal() {
        let rendition = unknown_codec_rendition();
        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::Normal,
            &rendition,
            ProviderId::Qobuz,
            0.99,
            Some("unknown codec".to_owned()),
        );
        assert!(result.is_err(), "unknown codec must not report Normal");
    }

    #[test]
    fn mp3_high_tier_evidence_cannot_be_relabelled_low() {
        let rendition = mp3_with_tier(ProviderLossyTier::High);
        let result = QualityResult::from_rendition(
            Quality::Low,
            Quality::Low,
            &rendition,
            ProviderId::Qobuz,
            0.99,
            Some("mislabeled".to_owned()),
        );
        assert!(
            result.is_err(),
            "High tier evidence must not be relabelled Low"
        );
    }

    #[test]
    fn provider_tier_evidence_json_deserialization_validation() {
        let high = QualityResult::from_rendition(
            Quality::Best,
            Quality::High,
            &mp3_with_tier(ProviderLossyTier::High),
            ProviderId::Qobuz,
            0.99,
            Some("high tier".to_owned()),
        )
        .expect("valid high result");
        let json = serde_json::to_string(&high).expect("serialize");
        let decoded: QualityResult = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded.actual, Quality::High);

        let mut forged = serde_json::to_value(&high).expect("serialize");
        forged["actual"] = serde_json::Value::String("low".to_owned());
        assert!(
            serde_json::from_value::<QualityResult>(forged).is_err(),
            "JSON must not relabel High evidence as Low"
        );

        let mut missing = serde_json::to_value(&high).expect("serialize");
        missing["provider_declared"] = serde_json::Value::Null;
        assert!(
            serde_json::from_value::<QualityResult>(missing).is_err(),
            "High without tier evidence must be rejected on deserialization"
        );
    }

    #[test]
    fn forged_quality_result_high_without_evidence_rejected() {
        let mut result = QualityResult::from_rendition(
            Quality::Best,
            Quality::High,
            &mp3_with_tier(ProviderLossyTier::High),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result");
        result.provider_declared = None;
        assert!(
            result.validate().is_err(),
            "forged High without provider tier evidence must be rejected"
        );
    }

    #[test]
    fn unknown_codec_cannot_be_high_or_low() {
        let rendition = unknown_codec_rendition();
        for actual in [Quality::High, Quality::Low] {
            let result = QualityResult::from_rendition(
                Quality::Best,
                actual,
                &rendition,
                ProviderId::Qobuz,
                0.99,
                Some("unclassified".to_owned()),
            );
            assert!(
                result.is_err(),
                "unknown codec must not carry {actual} actual quality"
            );
        }

        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::Original,
            &rendition,
            ProviderId::Qobuz,
            0.99,
            Some("unclassified native stream".to_owned()),
        )
        .expect("Original is the honest classification");
        assert_eq!(result.actual, Quality::Original);
    }

    #[test]
    fn unknown_codec_high_json_deserialization_is_rejected() {
        let value = serde_json::json!({
            "requested": "best",
            "actual": "high",
            "codec": "application/octet-stream",
            "container": "application/octet-stream",
            "codec_is_lossless": false,
            "source_provenance": "unknown",
            "bit_depth": 16,
            "sample_rate": 44100,
            "bitrate": null,
            "is_lossless": false,
            "is_hi_res": false,
            "is_atmos": false,
            "provider": "qobuz",
            "match_confidence": 0.99,
            "reason": "forged"
        });
        assert!(serde_json::from_value::<QualityResult>(value).is_err());
    }

    #[test]
    fn known_lossy_codec_can_report_high_with_tier_evidence() {
        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::High,
            &mp3_with_tier(ProviderLossyTier::High),
            ProviderId::Qobuz,
            0.99,
            Some("lossy rendition".to_owned()),
        )
        .expect("known MP3 with high tier evidence is classifiable");
        assert_eq!(result.actual, Quality::High);
    }

    #[test]
    fn missing_bitrate_does_not_create_a_tier() {
        let mp3_without_bitrate = AudioRendition::new(
            "mp3",
            "mp3",
            Some(16),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::Unknown,
        )
        .expect("valid rendition")
        .with_provider_declared(ProviderDeclaredQuality {
            is_lossless: false,
            is_hi_res: false,
            lossy_tier: Some(ProviderLossyTier::High),
        })
        .expect("declared tier");
        let result = QualityResult::from_rendition(
            Quality::High,
            Quality::High,
            &mp3_without_bitrate,
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("bitrate is optional");
        assert_eq!(result.bitrate, None);
        assert_eq!(result.actual, Quality::High);
    }

    #[test]
    fn quality_result_rejects_flac_from_lossy_source() {
        let rendition = flac_from_lossy_source();
        assert!(rendition.codec_is_lossless);
        assert!(!rendition.is_lossless);

        assert!(
            QualityResult::from_rendition(
                Quality::Best,
                Quality::Lossless,
                &rendition,
                ProviderId::Qobuz,
                0.99,
                None,
            )
            .is_err(),
            "FLAC from a lossy source must not be labeled Lossless"
        );
        assert!(
            QualityResult::from_rendition(
                Quality::Best,
                Quality::HiResLossless,
                &rendition,
                ProviderId::Qobuz,
                0.99,
                None,
            )
            .is_err(),
            "FLAC from a lossy source must not be labeled Hi-Res Lossless"
        );

        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::Original,
            &rendition,
            ProviderId::Qobuz,
            0.99,
            Some("FLAC from a lossy source; unclassified native passthrough".to_owned()),
        )
        .expect("unclassified native stream is honest");
        assert!(!result.is_lossless);
        assert!(!result.is_hi_res);
    }

    #[test]
    fn quality_result_preserves_provider_declared_quality() {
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

        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::Original,
            &rendition,
            ProviderId::Qobuz,
            0.99,
            Some("provider-declared FLAC, provenance unverified".to_owned()),
        )
        .expect("honest provider-declared result");
        assert_eq!(
            result.provider_declared,
            Some(ProviderDeclaredQuality {
                is_lossless: true,
                is_hi_res: true,
                lossy_tier: None
            })
        );
        assert!(!result.is_lossless);
        assert!(!result.is_hi_res);

        assert!(
            QualityResult::from_rendition(
                Quality::Best,
                Quality::Lossless,
                &rendition,
                ProviderId::Qobuz,
                0.99,
                None,
            )
            .is_err(),
            "ProviderDeclared must not be converted into verified Lossless"
        );
        assert!(
            QualityResult::from_rendition(
                Quality::Best,
                Quality::HiResLossless,
                &rendition,
                ProviderId::Qobuz,
                0.99,
                None,
            )
            .is_err(),
            "ProviderDeclared must not be converted into verified Hi-Res"
        );
    }

    #[test]
    fn quality_result_rejects_unknown_provenance_as_lossless() {
        let rendition = AudioRendition::new(
            "flac",
            "flac",
            Some(24),
            Some(96_000),
            None,
            Some(2),
            false,
            SourceProvenance::Unknown,
        )
        .expect("structurally valid");
        assert!(!rendition.is_lossless);
        assert!(
            QualityResult::from_rendition(
                Quality::Best,
                Quality::HiResLossless,
                &rendition,
                ProviderId::Qobuz,
                0.99,
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn quality_result_validates_confidence_and_reason() {
        assert!(matches!(
            QualityResult::from_rendition(
                Quality::Best,
                Quality::HiResLossless,
                &hi_res_rendition(),
                ProviderId::Qobuz,
                f32::NAN,
                None
            ),
            Err(ValidationError::InvalidConfidence { .. })
        ));
        assert!(matches!(
            QualityResult::from_rendition(
                Quality::Best,
                Quality::HiResLossless,
                &hi_res_rendition(),
                ProviderId::Qobuz,
                1.1,
                None
            ),
            Err(ValidationError::InvalidConfidence { .. })
        ));
        assert!(matches!(
            QualityResult::from_rendition(
                Quality::Best,
                Quality::HiResLossless,
                &hi_res_rendition(),
                ProviderId::Qobuz,
                0.9,
                Some("  ".to_owned())
            ),
            Err(ValidationError::EmptyField { field: "reason" })
        ));
    }

    #[test]
    fn quality_result_serde_round_trip() {
        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::HiResLossless,
            &hi_res_rendition(),
            ProviderId::Tidal,
            0.95,
            Some("hi-res master".to_owned()),
        )
        .expect("valid result");
        let json = serde_json::to_string(&result).expect("serialize");
        let decoded: QualityResult = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, result);
        assert!(json.contains("\"requested\":\"best\""));
        assert!(json.contains("\"actual\":\"hi_res_lossless\""));
        assert!(json.contains("\"source_provenance\":\"lossless\""));
    }

    #[test]
    fn quality_result_deserialization_validates_invariants() {
        let result = QualityResult::from_rendition(
            Quality::Best,
            Quality::HiResLossless,
            &hi_res_rendition(),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result");
        let mut json = serde_json::to_value(&result).expect("serialize");
        json["actual"] = serde_json::Value::String("lossless".to_owned());
        assert!(serde_json::from_value::<QualityResult>(json).is_err());
    }

    #[test]
    fn hi_res_resolution_thresholds() {
        assert!(!is_hi_res_resolution(None, None));
        assert!(!is_hi_res_resolution(Some(16), Some(44_099)));
        assert!(!is_hi_res_resolution(Some(16), Some(44_100)));
        assert!(is_hi_res_resolution(Some(16), Some(48_000)));
        assert!(is_hi_res_resolution(Some(16), Some(88_200)));
        assert!(is_hi_res_resolution(Some(16), Some(96_000)));
        assert!(is_hi_res_resolution(Some(24), Some(44_100)));
        assert!(is_hi_res_resolution(Some(24), Some(48_000)));
    }
}
