//! Fixture-driven BitChord contract tests.

use std::collections::BTreeMap;

use serde::Deserialize;
use somov_core::{
    AudioProvider, AudioRendition, Capability, Isrc, ManifestType, ProviderCapabilities,
    ProviderDeclaredQuality, ProviderError, ProviderHealth, ProviderId, ProviderLossyTier, Quality,
    QualityResult, ResolvedStream, SoMovError, SourceProvenance, TrackCandidate, TrackQuery,
    UnixTimestamp,
};
use somov_protocols::bitchord::{
    AuthChallenge, AuthErrorCode, ErrorBody, MAX_SEARCH_ROWS, Manifest, ProtocolError,
    SearchResponse, StreamRequest, StreamResponse, map_stream_response,
};
use somov_resolver::{ResolveReport, SearchRequest, search_tracks};

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("fixtures/bitchord/", $name))
    };
}

const MANIFEST: &str = fixture!("manifest.json");
const SEARCH_EMPTY: &str = fixture!("search-empty.json");
const SEARCH_VALID: &str = fixture!("search-valid.json");
const SEARCH_MULTI_PROVIDER: &str = fixture!("search-multi-provider.json");
const SEARCH_PARTIAL_FAILURE: &str = fixture!("search-partial-failure.json");
const SEARCH_METADATA_GAPS: &str = fixture!("search-metadata-gaps.json");
const STREAM_VALID: &str = fixture!("stream-valid.json");
const STREAM_DASH: &str = fixture!("stream-dash.json");
const STREAM_HLS: &str = fixture!("stream-hls.json");
const STREAM_ATMOS: &str = fixture!("stream-atmos.json");
const ERROR_UNKNOWN_PROVIDER: &str = fixture!("error-unknown-provider.json");
const ERROR_UNSUPPORTED: &str = fixture!("error-unsupported.json");
const ERROR_QUALITY: &str = fixture!("error-quality.json");
const ERROR_PREVIEW: &str = fixture!("error-preview.json");
const ERROR_ENCRYPTED: &str = fixture!("error-encrypted.json");
const ERROR_EXPIRED: &str = fixture!("error-expired.json");
const ERROR_RATE_LIMIT: &str = fixture!("error-rate-limit.json");
const ERROR_AUTH_CHALLENGE: &str = fixture!("error-auth-challenge.json");

fn parse_fixture<T: for<'de> Deserialize<'de>>(text: &str) -> T {
    serde_json::from_str(text).expect("fixture JSON")
}

#[derive(Debug, Deserialize)]
struct ExpectedError {
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    body: ErrorBody,
}

fn assert_error(error: &ProtocolError, text: &str) {
    let expected: ExpectedError = parse_fixture(text);
    assert_eq!(error.status_code(), expected.status, "{text}");
    assert_eq!(error.error_body(), expected.body, "{text}");
    assert_eq!(
        error.retry_after_header(),
        expected.headers.get("Retry-After").cloned(),
        "{text}"
    );
    assert_eq!(
        error.www_authenticate(),
        expected.headers.get("WWW-Authenticate").cloned(),
        "{text}"
    );
}

fn qobuz_candidate() -> TrackCandidate {
    TrackCandidate {
        provider: ProviderId::Qobuz,
        provider_track_id: "12345678".to_owned(),
        title: "Midnight Signal".to_owned(),
        artist: "Example Artist".to_owned(),
        album: Some("Night Drive".to_owned()),
        duration_ms: Some(242_000),
        isrc: Some(Isrc::parse("USABC2600001").expect("valid ISRC")),
        artwork_url: Some("https://cdn.example.com/cover.jpg".to_owned()),
        hires_available: Some(true),
    }
}

fn tidal_candidate() -> TrackCandidate {
    TrackCandidate {
        provider: ProviderId::Tidal,
        provider_track_id: "987654".to_owned(),
        title: "Second Signal".to_owned(),
        artist: "Another Artist".to_owned(),
        album: None,
        duration_ms: Some(180_500),
        isrc: None,
        artwork_url: None,
        hires_available: None,
    }
}

fn gap_candidate() -> TrackCandidate {
    TrackCandidate {
        provider: ProviderId::Tidal,
        provider_track_id: "987654".to_owned(),
        title: "Metadata Gap".to_owned(),
        artist: String::new(),
        album: None,
        duration_ms: None,
        isrc: None,
        artwork_url: None,
        hires_available: None,
    }
}

fn rendition(
    codec: &str,
    container: &str,
    bit_depth: Option<u8>,
    sample_rate: Option<u32>,
    bitrate: Option<u64>,
    atmos: bool,
) -> AudioRendition {
    AudioRendition::new(
        codec,
        container,
        bit_depth,
        sample_rate,
        bitrate,
        Some(2),
        atmos,
        SourceProvenance::Lossless,
    )
    .expect("valid rendition")
}

fn report(
    provider: ProviderId,
    track_id: &str,
    url: &str,
    manifest: ManifestType,
    rendition: AudioRendition,
    requested: Quality,
    actual: Quality,
) -> ResolveReport {
    let stream = ResolvedStream::new(provider, track_id, url, manifest, rendition).expect("stream");
    let quality =
        QualityResult::from_rendition(requested, actual, &stream.rendition, provider, 0.99, None)
            .expect("quality result");
    ResolveReport {
        stream,
        quality,
        failures: Vec::new(),
    }
}

fn now() -> UnixTimestamp {
    UnixTimestamp::new(1_699_999_000).expect("timestamp")
}

struct FakeProvider {
    id: ProviderId,
    rows: Vec<TrackCandidate>,
    error: Option<ProviderError>,
}

#[async_trait::async_trait]
impl AudioProvider for FakeProvider {
    fn id(&self) -> ProviderId {
        self.id
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::none()
    }

    async fn health_check(&self) -> Result<ProviderHealth, ProviderError> {
        Ok(ProviderHealth::available(1))
    }

    async fn search(&self, _query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError> {
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(self.rows.clone()),
        }
    }

    async fn resolve(
        &self,
        _track_id: &str,
        _quality: Quality,
    ) -> Result<ResolvedStream, ProviderError> {
        Err(ProviderError::UnsupportedCapability {
            provider: self.id,
            capability: Capability::FullPlayback,
        })
    }

    async fn refresh_auth(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

#[test]
fn manifest_fixture_parses_and_serializes_contract_fields() {
    let manifest: Manifest = parse_fixture(MANIFEST);
    manifest.validate().expect("valid manifest");
    assert_eq!(manifest.id, "app.somov");
    assert_eq!(manifest.name, "SoMov");
    assert_eq!(manifest.version, "0.1.0");
    assert!(manifest.allow_downloads);
    assert!(!manifest.check_valid_lossless);
    assert!(manifest.bitchord_auth);
    assert!(manifest.is_playable());
    assert_eq!(manifest.settings[0].key, "quality");
    assert_eq!(manifest.settings[0].kind.as_deref(), Some("select"));
    assert_eq!(manifest.settings[0].options.len(), 5);

    let json = serde_json::to_value(&manifest).expect("serialize");
    assert_eq!(json["bitchordAuth"], true);
    assert_eq!(json["allowDownloads"], true);
    assert_eq!(json["checkValidLossless"], false);
    assert_eq!(json["settings"][0]["type"], "select");
    assert!(json["settings"][0].get("kind").is_none());
}

#[test]
fn empty_search_maps_to_an_empty_track_list() {
    let actual: SearchResponse =
        SearchResponse::from_candidates(std::iter::empty(), MAX_SEARCH_ROWS);
    let expected: SearchResponse = parse_fixture(SEARCH_EMPTY);
    assert_eq!(actual, expected);
}

#[test]
fn valid_search_row_maps_without_fabricated_quality_or_stream() {
    let candidate = qobuz_candidate();
    let actual = SearchResponse::from_candidates([&candidate], MAX_SEARCH_ROWS);
    let expected: SearchResponse = parse_fixture(SEARCH_VALID);
    assert_eq!(actual, expected);

    let json = serde_json::to_value(&actual).expect("serialize");
    let row = &json["tracks"][0];
    assert_eq!(row["id"], "qobuz:12345678");
    assert_eq!(row["duration"], 242.0);
    assert_eq!(row["atmos"], false);
    assert!(row["audioQuality"].is_null());
    assert!(row["format"].is_null());
    assert!(row["audioMode"].is_null());
    assert!(row["streamURL"].is_null());
    assert_eq!(row["isrc"], "USABC2600001");
}

#[test]
fn multi_provider_search_keeps_both_prefixes() {
    let qobuz = qobuz_candidate();
    let tidal = tidal_candidate();
    let actual = SearchResponse::from_candidates([&qobuz, &tidal], MAX_SEARCH_ROWS);
    let expected: SearchResponse = parse_fixture(SEARCH_MULTI_PROVIDER);
    assert_eq!(actual, expected);
    assert_eq!(actual.tracks[0].id, "qobuz:12345678");
    assert_eq!(actual.tracks[1].id, "tidal:987654");
}

#[test]
fn metadata_gaps_remain_null_or_empty() {
    let actual = SearchResponse::from_candidates([&gap_candidate()], MAX_SEARCH_ROWS);
    let expected: SearchResponse = parse_fixture(SEARCH_METADATA_GAPS);
    assert_eq!(actual, expected);
    assert_eq!(actual.tracks[0].artist, "");
    assert!(actual.tracks[0].album.is_none());
    assert!(actual.tracks[0].duration.is_none());
    assert!(actual.tracks[0].isrc.is_none());
    assert!(actual.tracks[0].artwork_url.is_none());
}

#[tokio::test]
async fn partial_provider_failure_is_sanitized_from_search_rows() {
    let query = TrackQuery::new(
        "Midnight Signal",
        "Example Artist",
        None,
        Some(242_000),
        Some(Isrc::parse("USABC2600001").expect("valid ISRC")),
    )
    .expect("query");
    let successful = FakeProvider {
        id: ProviderId::Qobuz,
        rows: vec![qobuz_candidate()],
        error: None,
    };
    let failing = FakeProvider {
        id: ProviderId::Tidal,
        rows: Vec::new(),
        error: Some(ProviderError::RateLimited {
            provider: ProviderId::Tidal,
            retry_after_seconds: 5,
        }),
    };
    let providers: Vec<&dyn AudioProvider> = vec![&successful, &failing];
    let report = search_tracks(SearchRequest {
        query: &query,
        quality: Quality::Best,
        providers: &providers,
        search_limit: MAX_SEARCH_ROWS,
        match_threshold: 0.9,
    })
    .await
    .expect("one provider succeeds");
    assert_eq!(report.failures.len(), 1);

    let actual = SearchResponse::from_report(&report);
    let expected: SearchResponse = parse_fixture(SEARCH_PARTIAL_FAILURE);
    assert_eq!(actual, expected);
    let json = serde_json::to_string(&actual).expect("serialize");
    assert!(!json.contains("rate limit"));
    assert!(!json.contains("Retry-After"));
}

#[test]
fn valid_stream_fixture_matches_actual_quality_and_expiry() {
    let mut report = report(
        ProviderId::Qobuz,
        "12345678",
        "https://cdn.example.com/signed-audio",
        ManifestType::None,
        rendition("flac", "flac", Some(24), Some(96_000), None, false),
        Quality::Best,
        Quality::HiResLossless,
    );
    report.stream.expires_at = Some(UnixTimestamp::new(1_700_000_000).expect("timestamp"));
    let request = StreamRequest::parse("qobuz:12345678", Some("max"), None).expect("request");
    let actual = map_stream_response(&report, &request, now()).expect("valid stream");
    let expected: StreamResponse = parse_fixture(STREAM_VALID);
    assert_eq!(actual, expected);
    assert_eq!(actual.expires_at.as_deref(), Some("2023-11-14T22:13:20Z"));
}

#[test]
fn dash_stream_uses_mpd_url_and_dash_label() {
    let report = report(
        ProviderId::Qobuz,
        "12345678",
        "https://cdn.example.com/stream.mpd",
        ManifestType::Dash,
        rendition("flac", "flac", Some(16), Some(44_100), None, false),
        Quality::Lossless,
        Quality::Lossless,
    );
    let request = StreamRequest::parse("qobuz:12345678", Some("lossless"), None).expect("request");
    let actual = map_stream_response(&report, &request, now()).expect("valid stream");
    let expected: StreamResponse = parse_fixture(STREAM_DASH);
    assert_eq!(actual, expected);
    assert_eq!(actual.manifest, ManifestType::Dash);
    assert_eq!(actual.url, "https://cdn.example.com/stream.mpd");
}

#[test]
fn hls_stream_reports_actual_lossy_quality() {
    let tiered = rendition("aac", "mp4", Some(16), Some(44_100), Some(256_000), false)
        .with_provider_declared(ProviderDeclaredQuality {
            is_lossless: false,
            is_hi_res: false,
            lossy_tier: Some(ProviderLossyTier::High),
        })
        .expect("declared tier");
    let report = report(
        ProviderId::Qobuz,
        "12345678",
        "https://cdn.example.com/stream.m3u8",
        ManifestType::Hls,
        tiered,
        Quality::High,
        Quality::High,
    );
    let request = StreamRequest::parse("qobuz:12345678", Some("high"), None).expect("request");
    let actual = map_stream_response(&report, &request, now()).expect("valid stream");
    let expected: StreamResponse = parse_fixture(STREAM_HLS);
    assert_eq!(actual, expected);
    assert_eq!(actual.manifest, ManifestType::Hls);
    assert_eq!(actual.quality, "High · 256 kbps");
}

#[test]
fn atmos_stream_requires_matching_atmos_request() {
    let report = report(
        ProviderId::Qobuz,
        "12345678",
        "https://cdn.example.com/atmos.m4a",
        ManifestType::None,
        rendition("eac3", "mp4", Some(16), Some(48_000), Some(768_000), true),
        Quality::Best,
        Quality::Original,
    );
    let request = StreamRequest::parse("qobuz:12345678", None, Some("1")).expect("request");
    let actual = map_stream_response(&report, &request, now()).expect("valid atmos stream");
    let expected: StreamResponse = parse_fixture(STREAM_ATMOS);
    assert_eq!(actual, expected);
    assert_eq!(actual.audio_mode.as_deref(), Some("ATMOS"));

    let stereo_request = StreamRequest::parse("qobuz:12345678", None, Some("0")).expect("request");
    let error = map_stream_response(&report, &stereo_request, now()).expect_err("stereo requested");
    assert_eq!(error.status_code(), 403);
    assert_eq!(error.code(), "unexpected_atmos");
}

#[test]
fn preview_encrypted_and_expired_streams_are_rejected() {
    let base = || {
        report(
            ProviderId::Qobuz,
            "12345678",
            "https://cdn.example.com/signed-audio",
            ManifestType::None,
            rendition("flac", "flac", Some(24), Some(96_000), None, false),
            Quality::Best,
            Quality::HiResLossless,
        )
    };
    let request = StreamRequest::parse("qobuz:12345678", None, None).expect("request");

    let mut preview = base();
    preview.stream.preview = true;
    let error = map_stream_response(&preview, &request, now()).expect_err("preview");
    assert_error(&error, ERROR_PREVIEW);

    let mut encrypted = base();
    encrypted.stream.encrypted = true;
    let error = map_stream_response(&encrypted, &request, now()).expect_err("encrypted");
    assert_error(&error, ERROR_ENCRYPTED);

    let mut expired = base();
    expired.stream.expires_at = Some(UnixTimestamp::new(1_699_998_999).expect("timestamp"));
    let error = map_stream_response(&expired, &request, now()).expect_err("expired");
    assert_error(&error, ERROR_EXPIRED);
    assert!(!error.message().contains("cdn.example.com"));
    assert!(!format!("{error:?}").contains("cdn.example.com"));
}

#[test]
fn non_https_streams_are_rejected_without_echoing_the_url() {
    let report = report(
        ProviderId::Qobuz,
        "12345678",
        "http://localhost/audio.flac",
        ManifestType::None,
        rendition("flac", "flac", Some(24), Some(96_000), None, false),
        Quality::Best,
        Quality::HiResLossless,
    );
    let request = StreamRequest::parse("qobuz:12345678", None, None).expect("request");
    let error = map_stream_response(&report, &request, now()).expect_err("non-HTTPS");
    assert_eq!(error.status_code(), 502);
    assert_eq!(error.code(), "invalid_upstream_response");
    assert!(!error.message().contains("localhost"));
}

#[test]
fn unknown_provider_and_unsupported_capability_map_to_contract_errors() {
    let error = StreamRequest::parse("spotify:123", None, None).expect_err("unknown provider");
    assert_error(&error, ERROR_UNKNOWN_PROVIDER);

    let unsupported = SoMovError::Provider(ProviderError::UnsupportedCapability {
        provider: ProviderId::Tidal,
        capability: Capability::FullPlayback,
    });
    assert_error(&ProtocolError::from(&unsupported), ERROR_UNSUPPORTED);

    let quality = SoMovError::QualityUnavailable {
        provider: ProviderId::Qobuz,
        requested: Quality::HiResLossless,
    };
    assert_error(&ProtocolError::from(&quality), ERROR_QUALITY);
}

#[test]
fn rate_limit_and_auth_challenge_headers_match_the_contract() {
    let rate_limit = SoMovError::Provider(ProviderError::RateLimited {
        provider: ProviderId::Qobuz,
        retry_after_seconds: 30,
    });
    assert_error(&ProtocolError::from(&rate_limit), ERROR_RATE_LIMIT);

    let challenge = AuthChallenge::new(AuthErrorCode::InvalidToken, "token validation failed");
    assert_error(
        &ProtocolError::unauthorized(challenge),
        ERROR_AUTH_CHALLENGE,
    );
}
