//! BitChord stream request parsing and stream-response mapping.

use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use somov_core::{ManifestType, Quality, QualityResult, ResolvedStream, UnixTimestamp};
use somov_resolver::ResolveReport;
use url::Url;

use super::error::ProtocolError;
use super::ids::{ProviderTrackId, parse_track_id};
use super::parse_quality;
use super::search::AtmosPreference;

/// Raw BitChord stream query parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamParams {
    /// Provider-prefixed track id from the path.
    pub id: String,
    /// Requested quality value.
    pub quality: Option<String>,
    /// Optional `atmos` value.
    pub atmos: Option<String>,
}

/// Validated BitChord stream input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRequest {
    /// Parsed provider-prefixed track identifier.
    pub target: ProviderTrackId,
    /// Normalized quality preset.
    pub quality: Quality,
    /// Parsed Atmos preference.
    pub atmos: AtmosPreference,
}

impl StreamRequest {
    /// Parses a stream request from path and query values.
    pub fn parse(
        id: &str,
        quality: Option<&str>,
        atmos: Option<&str>,
    ) -> Result<Self, ProtocolError> {
        Ok(Self {
            target: parse_track_id(id)?,
            quality: parse_quality(quality)?,
            atmos: AtmosPreference::parse(atmos)?,
        })
    }
}

impl StreamParams {
    /// Validates the stream request.
    pub fn validate(&self) -> Result<StreamRequest, ProtocolError> {
        StreamRequest::parse(&self.id, self.quality.as_deref(), self.atmos.as_deref())
    }
}

/// BitChord stream response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamResponse {
    /// Direct HTTPS CDN or manifest URL.
    pub url: String,
    /// Container hint from the actual rendition.
    pub format: String,
    /// Human-readable label derived from the actual quality result.
    pub quality: String,
    /// Actual codec.
    pub codec: String,
    /// Actual container.
    pub container: String,
    /// Transport label (`none`, `dash`, or `hls`).
    pub manifest: ManifestType,
    /// Always false: encrypted streams are rejected.
    pub encrypted: bool,
    #[serde(rename = "sampleRate")]
    /// Actual sample rate in hertz, when known.
    pub sample_rate: Option<u32>,
    #[serde(rename = "bitDepth")]
    /// Actual bit depth, when known.
    pub bit_depth: Option<u8>,
    /// Actual bitrate in bits per second, when known.
    pub bitrate: Option<u64>,
    /// `ATMOS` only when the actual stream is immersive.
    pub audio_mode: Option<String>,
    #[serde(rename = "expiresAt")]
    /// RFC3339 expiry, when known.
    pub expires_at: Option<String>,
    /// Always null on success.
    pub error: Option<String>,
}

/// Maps a resolver report to the BitChord stream contract.
///
/// Only actual quality values are exposed. Encrypted, preview, DRM, expired,
/// non-HTTPS, transcoded, blank, or invalid streams are rejected with
/// sanitized errors that never repeat the stream URL. `atmos=1` requires an
/// actual Atmos rendition, and `atmos=0` rejects an Atmos-only result.
pub fn map_stream_response(
    report: &ResolveReport,
    request: &StreamRequest,
    now: UnixTimestamp,
) -> Result<StreamResponse, ProtocolError> {
    let stream = &report.stream;
    let quality = &report.quality;

    if quality.requested != request.quality {
        return Err(invalid_upstream());
    }
    if quality.provider != stream.provider || !quality_matches_rendition(quality, stream) {
        return Err(invalid_upstream());
    }
    stream.validate().map_err(|_| invalid_upstream())?;
    quality.validate().map_err(|_| invalid_upstream())?;
    stream.ensure_deliverable(now)?;
    if stream.transcoded {
        return Err(ProtocolError::forbidden(
            "unsupported_playback",
            "transcoded streams are not supported",
        ));
    }
    validate_https_url(&stream.url)?;
    if request.atmos == AtmosPreference::Atmos && !quality.is_atmos {
        return Err(ProtocolError::forbidden(
            "atmos_unavailable",
            "a Dolby Atmos stream is not available for this track",
        ));
    }
    if request.atmos == AtmosPreference::Stereo && quality.is_atmos {
        return Err(ProtocolError::forbidden(
            "unexpected_atmos",
            "only a Dolby Atmos stream is available for this track",
        ));
    }
    let expires_at = stream.expires_at.map(format_rfc3339).transpose()?;

    Ok(StreamResponse {
        url: stream.url.clone(),
        format: quality.container.as_str().to_owned(),
        quality: quality_label(quality),
        codec: quality.codec.as_str().to_owned(),
        container: quality.container.as_str().to_owned(),
        manifest: stream.manifest_type,
        encrypted: false,
        sample_rate: quality.sample_rate,
        bit_depth: quality.bit_depth,
        bitrate: quality.bitrate,
        audio_mode: quality.is_atmos.then(|| "ATMOS".to_owned()),
        expires_at,
        error: None,
    })
}

/// Builds a human-readable label from the actual quality result.
#[must_use]
pub fn quality_label(result: &QualityResult) -> String {
    let mut parts: Vec<String> = Vec::new();
    if result.is_atmos {
        parts.push("Dolby Atmos".to_owned());
        if result.codec.is_known() {
            parts.push(result.codec.as_str().to_owned());
        }
        return parts.join(" · ");
    }

    parts.push(
        match result.actual {
            Quality::HiResLossless => "Hi-Res Lossless",
            Quality::Lossless => "Lossless",
            Quality::High => "High",
            Quality::Low => "Low",
            Quality::Normal => "Normal",
            Quality::Original => "Original",
            Quality::Best => "Best Available",
        }
        .to_owned(),
    );

    match result.actual {
        Quality::HiResLossless | Quality::Lossless => {
            if let Some(details) = resolution_label(result.bit_depth, result.sample_rate) {
                parts.push(details);
            }
        }
        Quality::High | Quality::Low | Quality::Normal => {
            if let Some(bitrate) = result.bitrate {
                parts.push(bitrate_label(bitrate));
            } else if result.codec.is_known() {
                parts.push(result.codec.as_str().to_owned());
            }
        }
        Quality::Original => {
            if result.codec.is_known() {
                parts.push(result.codec.as_str().to_owned());
            } else {
                parts.push("unknown".to_owned());
            }
            if let Some(details) = resolution_label(result.bit_depth, result.sample_rate) {
                parts.push(details);
            }
        }
        Quality::Best => {}
    }

    parts.join(" · ")
}

fn quality_matches_rendition(quality: &QualityResult, stream: &ResolvedStream) -> bool {
    let rendition = &stream.rendition;
    quality.codec == rendition.codec
        && quality.container == rendition.container
        && quality.codec_is_lossless == rendition.codec_is_lossless
        && quality.source_provenance == rendition.source_provenance
        && quality.provider_declared == rendition.provider_declared
        && quality.bit_depth == rendition.bit_depth
        && quality.sample_rate == rendition.sample_rate
        && quality.bitrate == rendition.bitrate
        && quality.is_lossless == rendition.is_lossless
        && quality.is_hi_res == rendition.is_hi_res
        && quality.is_atmos == rendition.is_atmos
}

fn validate_https_url(value: &str) -> Result<(), ProtocolError> {
    if value.trim().is_empty() {
        return Err(invalid_upstream());
    }
    let parsed = Url::parse(value).map_err(|_| invalid_upstream())?;
    if parsed.scheme() != "https"
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(invalid_upstream());
    }
    Ok(())
}

fn invalid_upstream() -> ProtocolError {
    ProtocolError::bad_gateway(
        "invalid_upstream_response",
        "the resolved stream is not deliverable",
    )
}

fn format_rfc3339(timestamp: UnixTimestamp) -> Result<String, ProtocolError> {
    DateTime::from_timestamp(timestamp.get(), 0)
        .map(|date_time| date_time.to_rfc3339_opts(SecondsFormat::Secs, true))
        .ok_or_else(invalid_upstream)
}

fn resolution_label(bit_depth: Option<u8>, sample_rate: Option<u32>) -> Option<String> {
    let depth = bit_depth.map(|value| format!("{value}-bit"));
    let rate = sample_rate.map(|value| format!("{} kHz", format_rate_khz(value)));
    match (depth, rate) {
        (Some(depth), Some(rate)) => Some(format!("{depth} / {rate}")),
        (Some(depth), None) => Some(depth),
        (None, Some(rate)) => Some(rate),
        (None, None) => None,
    }
}

fn format_rate_khz(sample_rate: u32) -> String {
    let whole = sample_rate / 1_000;
    let remainder = sample_rate % 1_000;
    if remainder == 0 {
        return whole.to_string();
    }
    if remainder.is_multiple_of(100) {
        return format!("{whole}.{}", remainder / 100);
    }
    if remainder.is_multiple_of(10) {
        return format!("{whole}.{:02}", remainder / 10);
    }
    format!("{whole}.{remainder:03}")
}

fn bitrate_label(bitrate: u64) -> String {
    if bitrate < 1_000 {
        format!("{bitrate} bps")
    } else {
        format!("{} kbps", bitrate / 1_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use somov_core::{
        AudioRendition, ProviderDeclaredQuality, ProviderId, ProviderLossyTier, SourceProvenance,
    };

    fn rendition(
        codec: &str,
        container: &str,
        depth: Option<u8>,
        rate: Option<u32>,
        bitrate: Option<u64>,
        atmos: bool,
    ) -> AudioRendition {
        AudioRendition::new(
            codec,
            container,
            depth,
            rate,
            bitrate,
            Some(2),
            atmos,
            SourceProvenance::Lossless,
        )
        .expect("valid rendition")
    }

    fn hi_res_result() -> QualityResult {
        QualityResult::from_rendition(
            Quality::Best,
            Quality::HiResLossless,
            &rendition("flac", "flac", Some(24), Some(96_000), None, false),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result")
    }

    #[test]
    fn stream_request_parses_quality_and_atmos() {
        let request = StreamRequest::parse("qobuz:123", Some("hires"), Some("1"))
            .expect("valid stream request");
        assert_eq!(request.target.provider(), ProviderId::Qobuz);
        assert_eq!(request.target.track_id(), "123");
        assert_eq!(request.quality, Quality::Best);
        assert_eq!(request.atmos, AtmosPreference::Atmos);

        let request = StreamParams {
            id: "tidal:456".to_owned(),
            quality: Some("lossless".to_owned()),
            atmos: Some("0".to_owned()),
        }
        .validate()
        .expect("valid stream params");
        assert_eq!(request.quality, Quality::Lossless);
        assert_eq!(request.atmos, AtmosPreference::Stereo);

        assert_eq!(
            StreamRequest::parse("qobuz:123", Some("ultra"), None)
                .expect_err("unknown quality")
                .code(),
            "invalid_quality"
        );
    }

    #[test]
    fn quality_labels_describe_actual_quality() {
        assert_eq!(
            quality_label(&hi_res_result()),
            "Hi-Res Lossless · 24-bit / 96 kHz"
        );

        let lossless = QualityResult::from_rendition(
            Quality::Best,
            Quality::Lossless,
            &rendition("flac", "flac", Some(16), Some(44_100), None, false),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result");
        assert_eq!(quality_label(&lossless), "Lossless · 16-bit / 44.1 kHz");

        let high = QualityResult::from_rendition(
            Quality::Best,
            Quality::High,
            &rendition("aac", "mp4", Some(16), Some(44_100), Some(256_000), false)
                .with_provider_declared(ProviderDeclaredQuality {
                    is_lossless: false,
                    is_hi_res: false,
                    lossy_tier: Some(ProviderLossyTier::High),
                })
                .expect("declared tier"),
            ProviderId::Qobuz,
            0.99,
            None,
        )
        .expect("valid result");
        assert_eq!(quality_label(&high), "High · 256 kbps");

        let atmos = QualityResult::from_rendition(
            Quality::Best,
            Quality::Original,
            &rendition("eac3", "mp4", Some(16), Some(48_000), Some(768_000), true),
            ProviderId::Qobuz,
            0.99,
            Some("immersive rendition".to_owned()),
        )
        .expect("valid atmos result");
        assert_eq!(quality_label(&atmos), "Dolby Atmos · eac3");
    }

    #[test]
    fn rate_formatting_is_exact() {
        for (rate, expected) in [
            (44_100, "44.1"),
            (48_000, "48"),
            (88_200, "88.2"),
            (96_000, "96"),
            (22_050, "22.05"),
            (11_025, "11.025"),
        ] {
            assert_eq!(format_rate_khz(rate), expected);
        }
    }

    #[test]
    fn atmos_requirements_are_enforced() {
        let stream = ResolvedStream::new(
            ProviderId::Qobuz,
            "123",
            "https://cdn.example.com/audio.flac",
            ManifestType::None,
            rendition("flac", "flac", Some(24), Some(96_000), None, false),
        )
        .expect("valid stream");
        let report = ResolveReport {
            stream,
            quality: hi_res_result(),
            failures: Vec::new(),
        };
        let request = StreamRequest::parse("qobuz:123", None, Some("1")).expect("request");
        let error = map_stream_response(
            &report,
            &request,
            UnixTimestamp::new(1_700_000_000).expect("timestamp"),
        )
        .expect_err("atmos required");
        assert_eq!(error.status_code(), 403);
        assert_eq!(error.code(), "atmos_unavailable");
    }
}
