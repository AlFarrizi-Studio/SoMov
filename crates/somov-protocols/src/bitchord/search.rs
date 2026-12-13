//! BitChord search request validation and search-row mapping.

use serde::{Deserialize, Serialize};
use somov_core::{Quality, TrackCandidate, TrackQuery};
use somov_resolver::SearchReport;

use super::error::ProtocolError;
use super::ids::encode_track_id;
use super::parse_quality;

/// Maximum number of rows returned by the BitChord search contract.
pub const MAX_SEARCH_ROWS: usize = 25;

/// BitChord `atmos` query preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AtmosPreference {
    /// Let the addon choose based on the available rendition.
    #[default]
    Auto,
    /// Prefer a stereo rendition.
    Stereo,
    /// Require a Dolby Atmos rendition.
    Atmos,
}

impl AtmosPreference {
    /// Parses `auto`, `0`, or `1` (case-insensitive); a missing value is
    /// `auto`.
    pub fn parse(value: Option<&str>) -> Result<Self, ProtocolError> {
        match value
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "" | "auto" => Ok(Self::Auto),
            "0" => Ok(Self::Stereo),
            "1" => Ok(Self::Atmos),
            _ => Err(ProtocolError::bad_request(
                "invalid_atmos",
                "atmos must be auto, 0, or 1",
            )),
        }
    }
}

/// Raw BitChord search query parameters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct SearchParams {
    /// Required free-text query.
    pub q: String,
    /// Requested quality value.
    pub quality: Option<String>,
    /// Optional title override for a known track.
    pub title: Option<String>,
    /// Optional artist override for a known track.
    pub artist: Option<String>,
    /// Optional `atmos` value.
    pub atmos: Option<String>,
}

/// Validated BitChord search input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRequest {
    /// Identity query for the shared resolver.
    pub query: TrackQuery,
    /// Normalized quality preset.
    pub quality: Quality,
    /// Parsed Atmos preference.
    pub atmos: AtmosPreference,
}

impl SearchParams {
    /// Validates the request and builds a resolver query.
    ///
    /// `q` is always required. A non-blank `title`/`artist` overrides the
    /// corresponding identity input. Legacy `hires` quality values map to
    /// [`Quality::Best`].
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
            atmos: AtmosPreference::parse(self.atmos.as_deref())?,
        })
    }
}

/// One BitChord search row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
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
    #[serde(rename = "artworkURL")]
    /// Cover-art URL, when present.
    pub artwork_url: Option<String>,
    #[serde(rename = "albumArtworkURL")]
    /// Album cover-art URL, when present.
    pub album_artwork_url: Option<String>,
    /// Container hint, when known. Search rows never fabricate one.
    pub format: Option<String>,
    /// Quality label hint, when known. Search rows never fabricate one.
    pub audio_quality: Option<String>,
    /// Audio mode hint, when known.
    pub audio_mode: Option<String>,
    /// Audio modes hint; empty when unknown.
    pub audio_modes: Vec<String>,
    /// True only when the row is known to be Atmos.
    pub atmos: bool,
    #[serde(rename = "streamURL")]
    /// Always null for search rows; BitChord resolves through `/stream`.
    pub stream_url: Option<String>,
    /// ISRC, when present.
    pub isrc: Option<String>,
}

impl SearchRow {
    /// Maps one provider row.
    ///
    /// Invalid rows are skipped. Quality, stream, and Atmos hints remain
    /// null/empty because [`TrackCandidate`] carries no verified playback
    /// evidence.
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
            artwork_url: candidate.artwork_url.clone(),
            album_artwork_url: candidate.artwork_url.clone(),
            format: None,
            audio_quality: None,
            audio_mode: None,
            audio_modes: Vec::new(),
            atmos: false,
            stream_url: None,
            isrc: candidate.isrc.as_ref().map(ToString::to_string),
        })
    }
}

/// BitChord search response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SearchResponse {
    /// Bounded, ordered search rows.
    pub tracks: Vec<SearchRow>,
}

impl SearchResponse {
    /// Maps a resolver report while capping the response at
    /// [`MAX_SEARCH_ROWS`].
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

#[cfg(test)]
mod tests {
    use super::*;
    use somov_core::Isrc;
    use somov_core::ProviderId;

    fn candidate(provider: ProviderId, id: &str) -> TrackCandidate {
        TrackCandidate {
            provider,
            provider_track_id: id.to_owned(),
            title: "Midnight Signal".to_owned(),
            artist: "Example Artist".to_owned(),
            album: Some("Night Drive".to_owned()),
            duration_ms: Some(242_500),
            isrc: Some(Isrc::parse("USABC2600001").expect("valid ISRC")),
            artwork_url: Some("https://cdn.example.com/cover.jpg".to_owned()),
            hires_available: Some(true),
        }
    }

    #[test]
    fn search_requires_q_and_uses_title_and_artist_overrides() {
        let params = SearchParams {
            q: "free text".to_owned(),
            quality: Some("hires".to_owned()),
            title: Some("Exact Title".to_owned()),
            artist: Some("Exact Artist".to_owned()),
            atmos: Some("auto".to_owned()),
        };
        let request = params.validate().expect("valid search");
        assert_eq!(request.query.title, "Exact Title");
        assert_eq!(request.query.artist, "Exact Artist");
        assert_eq!(request.quality, Quality::Best);
        assert_eq!(request.atmos, AtmosPreference::Auto);

        let error = SearchParams::default().validate().expect_err("blank q");
        assert_eq!(error.status_code(), 400);
        assert_eq!(error.code(), "invalid_query");
    }

    #[test]
    fn search_quality_and_atmos_values_are_strict() {
        let base = SearchParams {
            q: "query".to_owned(),
            ..SearchParams::default()
        };
        let mut params = base.clone();
        params.quality = Some("LOSSLESS".to_owned());
        assert_eq!(
            params.validate().expect("lossless").quality,
            Quality::Lossless
        );

        let mut params = base.clone();
        params.quality = Some("hi_res_lossless".to_owned());
        assert_eq!(
            params.validate().expect("strict hires").quality,
            Quality::HiResLossless
        );

        let mut params = base.clone();
        params.quality = Some("ultra".to_owned());
        assert_eq!(
            params.validate().expect_err("unknown quality").code(),
            "invalid_quality"
        );

        for (value, expected) in [
            (Some("0"), AtmosPreference::Stereo),
            (Some("1"), AtmosPreference::Atmos),
            (None, AtmosPreference::Auto),
            (Some("AUTO"), AtmosPreference::Auto),
        ] {
            assert_eq!(
                AtmosPreference::parse(value).expect("valid atmos"),
                expected
            );
        }
        assert_eq!(
            AtmosPreference::parse(Some("2"))
                .expect_err("bad atmos")
                .code(),
            "invalid_atmos"
        );
    }

    #[test]
    fn row_mapping_keeps_unknown_quality_and_stream_null() {
        let row =
            SearchRow::from_candidate(&candidate(ProviderId::Qobuz, "123")).expect("valid row");
        assert_eq!(row.id, "qobuz:123");
        assert_eq!(row.title, "Midnight Signal");
        assert_eq!(row.artist, "Example Artist");
        assert_eq!(row.album.as_deref(), Some("Night Drive"));
        assert!((row.duration.expect("duration") - 242.5).abs() < f64::EPSILON);
        assert!(row.audio_quality.is_none());
        assert!(row.format.is_none());
        assert!(row.stream_url.is_none());
        assert!(row.audio_mode.is_none());
        assert_eq!(row.audio_modes, Vec::<String>::new());
        assert!(!row.atmos);
        assert_eq!(row.isrc.as_deref(), Some("USABC2600001"));
        assert_eq!(
            row.album_artwork_url.as_deref(),
            Some("https://cdn.example.com/cover.jpg")
        );
    }

    #[test]
    fn row_mapping_preserves_metadata_gaps_and_rejects_invalid_rows() {
        let mut gap = candidate(ProviderId::Tidal, "456");
        gap.artist.clear();
        gap.album = None;
        gap.duration_ms = None;
        gap.isrc = None;
        gap.artwork_url = None;
        let row = SearchRow::from_candidate(&gap).expect("valid row without metadata");
        assert_eq!(row.id, "tidal:456");
        assert_eq!(row.artist, "");
        assert!(row.album.is_none());
        assert!(row.duration.is_none());
        assert!(row.isrc.is_none());
        assert!(row.artwork_url.is_none());

        let mut blank_title = gap;
        blank_title.title = "  ".to_owned();
        assert!(SearchRow::from_candidate(&blank_title).is_none());

        let mut bad_id = candidate(ProviderId::Qobuz, "contains:colon");
        assert!(SearchRow::from_candidate(&bad_id).is_none());
        bad_id.provider_track_id = "ok".to_owned();
        assert!(SearchRow::from_candidate(&bad_id).is_some());

        let mut bad_duration = candidate(ProviderId::Qobuz, "123");
        bad_duration.duration_ms = Some(0);
        assert!(SearchRow::from_candidate(&bad_duration).is_none());

        let mut bad_artwork = candidate(ProviderId::Qobuz, "123");
        bad_artwork.artwork_url = Some("not a URL".to_owned());
        assert!(SearchRow::from_candidate(&bad_artwork).is_none());
    }

    #[test]
    fn response_is_capped_at_twenty_five_rows() {
        let rows: Vec<TrackCandidate> = (0..30)
            .map(|index| candidate(ProviderId::Qobuz, &index.to_string()))
            .collect();
        let response = SearchResponse::from_candidates(rows.iter(), 100);
        assert_eq!(response.tracks.len(), MAX_SEARCH_ROWS);
        assert_eq!(response.tracks[0].id, "qobuz:0");
        assert_eq!(response.tracks[24].id, "qobuz:24");
    }

    #[test]
    fn multi_provider_rows_keep_their_prefixes() {
        let qobuz = candidate(ProviderId::Qobuz, "123");
        let tidal = candidate(ProviderId::Tidal, "456");
        let response = SearchResponse::from_candidates([&qobuz, &tidal], 25);
        assert_eq!(response.tracks.len(), 2);
        assert_eq!(response.tracks[0].id, "qobuz:123");
        assert_eq!(response.tracks[1].id, "tidal:456");
    }
}
