//! Mochy web-module protocol.
//!
//! Mochy's manifest schema is not interchangeable with BitChord's. The host
//! serves this contract under `/mochy`, with `manifest.json`, `search`, and
//! `stream/{id}` relative paths.
//!
//! This module owns the serializable manifest, request validation, search-row
//! mapping, and stream-response mapping. It consumes the shared Application and
//! resolver types and the shared BitChord provider-id and quality-label helpers.
//! No matching, provider-specific resolution, HTTP client, proxy, or auth code
//! lives here: the Mochy routes are unauthenticated by contract.

use serde::{Deserialize, Serialize};
use somov_core::{
    ManifestType, ProviderId, Quality, QualityResult, ResolvedStream,
    TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED, TrackCandidate, TrackQuery, UnixTimestamp,
};
use somov_resolver::{ResolveReport, SearchReport};
use url::Url;

use super::bitchord::{
    AtmosPreference, ProtocolError, ProviderTrackId, encode_track_id, parse_track_id, quality_label,
};

/// Manifest identifier served by the SoMov Mochy module.
pub const SOMOV_MANIFEST_ID: &str = "somov";
/// Manifest display name served by the SoMov Mochy module.
pub const SOMOV_MANIFEST_NAME: &str = "SoMov";
/// Manifest description served by the SoMov Mochy module.
pub const SOMOV_MANIFEST_DESCRIPTION: &str = "Qobuz + Tidal source resolver";
/// Manifest author served by the SoMov Mochy module.
pub const SOMOV_MANIFEST_AUTHOR: &str = "SoMov";
/// Mochy quality setting key.
pub const QUALITY_SETTING_KEY: &str = "quality";
/// Maximum accepted manifest identifier/name length.
pub const MAX_MANIFEST_TEXT_LEN: usize = 256;
/// Maximum accepted number of manifest resources.
pub const MAX_MANIFEST_RESOURCES: usize = 32;
/// Maximum accepted number of manifest settings.
pub const MAX_MANIFEST_SETTINGS: usize = 64;
/// Maximum accepted number of options for one manifest setting.
pub const MAX_SETTING_OPTIONS: usize = 32;
/// Maximum number of rows returned by the Mochy search contract.
pub const MAX_SEARCH_ROWS: usize = 10;

/// Mochy web-module manifest.
///
/// The manifest is fetched without a `User-Agent` during installation, so no
/// header requirement is part of this contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Module identifier; Mochy requires `id` or `name` to be non-blank.
    #[serde(default)]
    pub id: String,
    /// Module display name.
    #[serde(default)]
    pub name: String,
    /// Package version for display/update checks, not an API version.
    #[serde(default)]
    pub version: String,
    /// Short human-readable description.
    #[serde(default)]
    pub description: String,
    /// Module author.
    #[serde(default)]
    pub author: String,
    /// Advertised resources. `search` marks this module as a song source.
    #[serde(default)]
    pub resources: Vec<String>,
    /// Settings exposed to the client. Values are sent as query parameters.
    #[serde(default)]
    pub settings: Vec<ManifestSetting>,
}

impl Manifest {
    /// Builds the SoMov manifest served by the Mochy module.
    #[must_use]
    pub fn somov(version: impl Into<String>) -> Self {
        Self {
            id: SOMOV_MANIFEST_ID.to_owned(),
            name: SOMOV_MANIFEST_NAME.to_owned(),
            version: version.into(),
            description: SOMOV_MANIFEST_DESCRIPTION.to_owned(),
            author: SOMOV_MANIFEST_AUTHOR.to_owned(),
            resources: vec!["search".to_owned(), "stream".to_owned()],
            settings: vec![quality_setting()],
        }
    }

    /// Validates the manifest fields Mochy relies on.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        if self.id.trim().is_empty() && self.name.trim().is_empty() {
            return Err(ProtocolError::bad_request(
                "invalid_manifest",
                "manifest id or name must not be blank",
            ));
        }
        for (field, value) in [
            ("id", &self.id),
            ("name", &self.name),
            ("version", &self.version),
            ("description", &self.description),
            ("author", &self.author),
        ] {
            if value.chars().count() > MAX_MANIFEST_TEXT_LEN {
                return Err(ProtocolError::bad_request(
                    "invalid_manifest",
                    format!("manifest {field} is too long"),
                ));
            }
        }
        if self.resources.len() > MAX_MANIFEST_RESOURCES {
            return Err(ProtocolError::bad_request(
                "invalid_manifest",
                "too many manifest resources",
            ));
        }
        if self.settings.len() > MAX_MANIFEST_SETTINGS {
            return Err(ProtocolError::bad_request(
                "invalid_manifest",
                "too many manifest settings",
            ));
        }
        let mut keys = std::collections::HashSet::new();
        for setting in &self.settings {
            if setting.key.trim().is_empty() {
                return Err(ProtocolError::bad_request(
                    "invalid_manifest",
                    "manifest setting key must not be blank",
                ));
            }
            if !keys.insert(setting.key.as_str()) {
                return Err(ProtocolError::bad_request(
                    "invalid_manifest",
                    "manifest setting keys must be unique",
                ));
            }
            if setting.options.len() > MAX_SETTING_OPTIONS {
                return Err(ProtocolError::bad_request(
                    "invalid_manifest",
                    "too many options for a manifest setting",
                ));
            }
        }
        Ok(())
    }

    /// Returns true when Mochy may treat this module as a song source.
    ///
    /// Mochy accepts an empty resource list, or a list containing `search`.
    /// A `stream`-only module is not a song source.
    #[must_use]
    pub fn is_song_source(&self) -> bool {
        self.resources.is_empty()
            || self
                .resources
                .iter()
                .any(|resource| resource.eq_ignore_ascii_case("search"))
    }
}

/// One selectable setting exposed by the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSetting {
    /// Query parameter name.
    pub key: String,
    /// Default value sent with each request.
    #[serde(default)]
    pub default: String,
    /// Selectable lowercase values.
    #[serde(default)]
    pub options: Vec<String>,
}

fn quality_setting() -> ManifestSetting {
    ManifestSetting {
        key: QUALITY_SETTING_KEY.to_owned(),
        default: "lossless".to_owned(),
        options: ["lossless", "hires", "high", "low"]
            .into_iter()
            .map(str::to_owned)
            .collect(),
    }
}

/// Parses a Mochy quality value strictly.
///
/// Mochy sends `LOSSLESS`, `HI_RES_LOSSLESS`, `HIGH`, or `LOW` when the
/// manifest does not declare `quality`, and sends the lowercase manifest
/// options (`lossless`, `hires`, `high`, `low`) when it does. A missing value
/// defaults to [`Quality::Lossless`]. Core aliases such as `max`, `flac`, or
/// `320` are not part of this contract and are rejected.
pub fn parse_quality(value: Option<&str>) -> Result<Quality, ProtocolError> {
    let value = value.map(str::trim).unwrap_or_default();
    if value.is_empty() {
        return Ok(Quality::Lossless);
    }
    match value.to_ascii_lowercase().as_str() {
        "lossless" => Ok(Quality::Lossless),
        "hi_res_lossless" | "hires" => Ok(Quality::HiResLossless),
        "high" => Ok(Quality::High),
        "low" => Ok(Quality::Low),
        _ => Err(ProtocolError::bad_request(
            "invalid_quality",
            "quality must be lossless, hires, high, or low",
        )),
    }
}

/// Parses a Mochy `atmos` value.
///
/// `auto`, `1`, `true`, `yes`, and `on` mean the caller accepts an Atmos mix;
/// `0`, `false`, `no`, and `off` request stereo. A missing value is `auto`.
/// The preference never creates Atmos evidence by itself.
pub fn parse_atmos(value: Option<&str>) -> Result<AtmosPreference, ProtocolError> {
    let value = value
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase();
    match value.as_str() {
        "" | "auto" => Ok(AtmosPreference::Auto),
        "1" | "true" | "yes" | "on" => Ok(AtmosPreference::Atmos),
        "0" | "false" | "no" | "off" => Ok(AtmosPreference::Stereo),
        _ => Err(ProtocolError::bad_request(
            "invalid_atmos",
            "atmos must be auto or a boolean value",
        )),
    }
}

/// Raw Mochy search query parameters.
///
/// Unknown settings are ignored by serde and never alter provider behavior.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SearchParams {
    /// Required free-text query.
    pub q: String,
    /// Requested quality value.
    pub quality: Option<String>,
    /// Optional exact title override for a known track.
    pub title: Option<String>,
    /// Optional exact artist override for a known track.
    pub artist: Option<String>,
    /// Optional `atmos` value.
    pub atmos: Option<String>,
}

/// Validated Mochy search input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRequest {
    /// Identity query for the shared resolver.
    pub query: TrackQuery,
    /// Normalized Mochy quality preset.
    pub quality: Quality,
    /// Parsed Atmos preference.
    pub atmos: AtmosPreference,
}

impl SearchParams {
    /// Validates the request and builds a resolver query.
    ///
    /// `q` is always required. A non-blank `title`/`artist` overrides the
    /// corresponding identity input. Missing quality defaults to Lossless,
    /// matching Mochy's default.
    pub fn validate(&self) -> Result<SearchRequest, ProtocolError> {
        let q = self.q.trim();
        if q.is_empty() {
            return Err(ProtocolError::bad_request(
                "invalid_query",
                "q must not be empty",
            ));
        }
        let title = self
            .title
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(q);
        let artist = self.artist.as_deref().map(str::trim).unwrap_or_default();
        let query = TrackQuery::new(title, artist, None, None, None).map_err(|_| {
            ProtocolError::bad_request("invalid_query", "the search query is not usable")
        })?;
        Ok(SearchRequest {
            query,
            quality: parse_quality(self.quality.as_deref())?,
            atmos: parse_atmos(self.atmos.as_deref())?,
        })
    }
}

/// One Mochy search row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchRow {
    /// `<provider>:<track-id>` identifier.
    pub id: String,
    /// Track title.
    pub title: String,
    /// Artist display line; empty when the provider omitted it.
    pub artist: String,
    /// Album title, when present.
    pub album: Option<String>,
    /// Duration in seconds, when present.
    pub duration: Option<f64>,
    /// ISRC, when present.
    pub isrc: Option<String>,
    #[serde(rename = "streamURL")]
    /// Always null: Mochy must resolve through `/stream` so the stream
    /// contract can validate actual playback.
    pub stream_url: Option<String>,
}

impl SearchRow {
    /// Maps one provider row.
    ///
    /// Invalid rows are skipped. Catalogue hints are never promoted to a
    /// quality or Atmos claim, and no stream URL is fabricated.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn from_candidate(candidate: &TrackCandidate) -> Option<Self> {
        if candidate.validate().is_err() || candidate.title.trim().is_empty() {
            return None;
        }
        let id = encode_track_id(candidate.provider, &candidate.provider_track_id).ok()?;
        Some(Self {
            id,
            title: candidate.title.clone(),
            artist: candidate.artist.clone(),
            album: candidate.album.clone(),
            duration: candidate
                .duration_ms
                .map(|milliseconds| milliseconds as f64 / 1_000.0),
            isrc: candidate.isrc.as_ref().map(ToString::to_string),
            stream_url: None,
        })
    }
}

/// Mochy search response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    /// Bounded, deterministically ordered search rows.
    pub tracks: Vec<SearchRow>,
}

impl SearchResponse {
    /// Maps a resolver report while preserving its deterministic ranking and
    /// capping the response at [`MAX_SEARCH_ROWS`].
    ///
    /// Ranking decisions and partial provider failures are internal and are
    /// never exposed through this contract.
    #[must_use]
    pub fn from_report(report: &SearchReport) -> Self {
        Self::from_candidates(
            report.ranked.iter().map(|ranked| &ranked.candidate),
            MAX_SEARCH_ROWS,
        )
    }

    /// Maps candidate rows with an explicit cap, further bounded by
    /// [`MAX_SEARCH_ROWS`].
    #[must_use]
    pub fn from_candidates<'a>(
        candidates: impl IntoIterator<Item = &'a TrackCandidate>,
        limit: usize,
    ) -> Self {
        let tracks = candidates
            .into_iter()
            .filter_map(SearchRow::from_candidate)
            .take(limit.min(MAX_SEARCH_ROWS))
            .collect();
        Self { tracks }
    }
}

/// Raw Mochy stream query parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamParams {
    /// Provider-prefixed track id from the path.
    pub id: String,
    /// Requested quality value.
    pub quality: Option<String>,
    /// Optional `atmos` value.
    pub atmos: Option<String>,
}

/// Validated Mochy stream input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamRequest {
    /// Parsed provider-prefixed track identifier.
    pub target: ProviderTrackId,
    /// Normalized Mochy quality preset.
    pub quality: Quality,
    /// Parsed Atmos preference.
    pub atmos: AtmosPreference,
}

impl StreamRequest {
    /// Parses a stream request from path and query values.
    ///
    /// The provider prefix is parsed by the shared BitChord identifier parser;
    /// the quality mapping is Mochy-specific.
    pub fn parse(
        id: &str,
        quality: Option<&str>,
        atmos: Option<&str>,
    ) -> Result<Self, ProtocolError> {
        Ok(Self {
            target: parse_track_id(id)?,
            quality: parse_quality(quality)?,
            atmos: parse_atmos(atmos)?,
        })
    }
}

impl StreamParams {
    /// Validates the stream request.
    pub fn validate(&self) -> Result<StreamRequest, ProtocolError> {
        StreamRequest::parse(&self.id, self.quality.as_deref(), self.atmos.as_deref())
    }
}

/// Mochy stream response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamResponse {
    /// Direct CDN or transport-manifest URL. Mochy handles Range itself.
    pub url: String,
    /// `dash`/`hls` for transport manifests, otherwise the actual container.
    pub format: String,
    /// Actual codec evidence from the rendition.
    pub codec: String,
    /// Human-readable label derived from the actual quality result.
    pub quality: String,
    /// Actual sample rate in hertz, when known.
    pub sample_rate: Option<u32>,
    /// Actual bit depth, when known.
    pub bit_depth: Option<u8>,
    /// Always false: encrypted/DRM streams are rejected.
    pub encrypted: bool,
    /// True only when the delivered rendition is an Atmos mix.
    pub atmos: bool,
}

/// Maps a resolver report to the Mochy stream contract.
///
/// Only actual quality values are exposed. Missing/blank/userinfo/non-HTTPS,
/// expired, preview, encrypted/DRM, transcoded, unsupported, and Tidal
/// full-playback streams are rejected with sanitized errors that never repeat
/// the stream URL. The Atmos preference never upgrades a stereo stream; the
/// response reports only the actual rendition.
///
/// The report quality must describe the reported stream, but its internal
/// `requested` preset is not compared with the Mochy-facing preset: an Atmos
/// resolution may use a permissive resolver preset while Mochy still receives
/// its strict quality mapping.
pub fn map_stream_response(
    report: &ResolveReport,
    request: &StreamRequest,
    now: UnixTimestamp,
) -> Result<StreamResponse, ProtocolError> {
    let stream = &report.stream;
    let quality = &report.quality;

    ensure_full_playback_allowed(stream.provider)?;
    if !stream.fallback
        && (stream.provider != request.target.provider()
            || stream.track_id != request.target.track_id())
    {
        return Err(invalid_upstream());
    }
    if quality.provider != stream.provider || !quality_matches_rendition(quality, stream) {
        return Err(invalid_upstream());
    }
    stream.validate().map_err(|_| invalid_upstream())?;
    quality.validate().map_err(|_| invalid_upstream())?;
    stream.ensure_deliverable(now)?;
    match request.atmos {
        AtmosPreference::Atmos if !quality.is_atmos => {
            return Err(ProtocolError::forbidden(
                "unsupported_capability",
                "an Atmos rendition is not available",
            ));
        }
        AtmosPreference::Stereo if quality.is_atmos => {
            return Err(ProtocolError::forbidden(
                "unsupported_capability",
                "an Atmos rendition cannot satisfy a stereo request",
            ));
        }
        _ => {}
    }
    if stream.transcoded {
        return Err(ProtocolError::forbidden(
            "unsupported_playback",
            "transcoded streams are not supported",
        ));
    }
    validate_https_url(&stream.url)?;

    let format = match stream.manifest_type {
        ManifestType::Dash => "dash",
        ManifestType::Hls => "hls",
        ManifestType::None => quality.container.as_str(),
    }
    .to_owned();

    Ok(StreamResponse {
        url: stream.url.clone(),
        format,
        codec: quality.codec.as_str().to_owned(),
        quality: quality_label(quality),
        sample_rate: quality.sample_rate,
        bit_depth: quality.bit_depth,
        encrypted: false,
        atmos: quality.is_atmos,
    })
}

fn ensure_full_playback_allowed(provider: ProviderId) -> Result<(), ProtocolError> {
    match provider {
        ProviderId::Tidal if !TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED => {
            Err(ProtocolError::forbidden(
                "unsupported_playback",
                "Tidal full playback is not authorized",
            ))
        }
        _ => Ok(()),
    }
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
