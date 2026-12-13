//! Fixture-driven Mochy web-module contract tests.

use serde::Deserialize;
use somov_core::{
    AudioRendition, Isrc, ManifestType, ProviderDeclaredQuality, ProviderId, ProviderLossyTier,
    Quality, QualityResult, ResolvedStream, SourceProvenance, TrackCandidate, UnixTimestamp,
};
use somov_protocols::bitchord::AtmosPreference;
use somov_protocols::mochy::{
    MAX_SEARCH_ROWS, Manifest, SearchParams, SearchResponse, SearchRow, StreamParams,
    StreamRequest, StreamResponse, map_stream_response, parse_atmos, parse_quality,
};
use somov_resolver::ResolveReport;

macro_rules! fixture {
    ($name:literal) => {
        include_str!(concat!("fixtures/mochy/", $name))
    };
}

const MANIFEST: &str = fixture!("manifest.json");
const SEARCH_EMPTY: &str = fixture!("search-empty.json");
const SEARCH_VALID: &str = fixture!("search-valid.json");
const SEARCH_MULTI_PROVIDER: &str = fixture!("search-multi-provider.json");
const SEARCH_METADATA_GAPS: &str = fixture!("search-metadata-gaps.json");
const STREAM_VALID: &str = fixture!("stream-valid.json");
const STREAM_DASH: &str = fixture!("stream-dash.json");
const STREAM_HLS: &str = fixture!("stream-hls.json");
const STREAM_ATMOS: &str = fixture!("stream-atmos.json");

fn parse_fixture<T: for<'de> Deserialize<'de>>(text: &str) -> T {
    serde_json::from_str(text).expect("fixture JSON")
}

fn candidate(
    provider: ProviderId,
    id: &str,
    title: &str,
    artist: &str,
    album: Option<&str>,
    duration_ms: Option<u64>,
    isrc: Option<&str>,
) -> TrackCandidate {
    TrackCandidate {
        provider,
        provider_track_id: id.to_owned(),
        title: title.to_owned(),
        artist: artist.to_owned(),
        album: album.map(str::to_owned),
        duration_ms,
        isrc: isrc.map(|value| Isrc::parse(value).expect("valid ISRC")),
        artwork_url: Some("https://cdn.example.com/cover.jpg".to_owned()),
        hires_available: Some(true),
    }
}

fn qobuz_candidate() -> TrackCandidate {
    candidate(
        ProviderId::Qobuz,
        "12345678",
        "Midnight Signal",
        "Example Artist",
        Some("Night Drive"),
        Some(242_000),
        Some("USABC2600001"),
    )
}

fn tidal_candidate() -> TrackCandidate {
    candidate(
        ProviderId::Tidal,
        "987654",
        "Second Signal",
        "Another Artist",
        None,
        Some(180_500),
        None,
    )
}

fn gap_candidate() -> TrackCandidate {
    candidate(
        ProviderId::Tidal,
        "987654",
        "Metadata Gap",
        "",
        None,
        None,
        None,
    )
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

#[test]
fn manifest_fixture_matches_the_mochy_contract() {
    let manifest: Manifest = parse_fixture(MANIFEST);
    manifest.validate().expect("valid manifest");
    assert_eq!(manifest, Manifest::somov("0.1.0"));
    assert_eq!(manifest.id, "somov");
    assert_eq!(manifest.name, "SoMov");
    assert_eq!(manifest.version, "0.1.0");
    assert_eq!(manifest.description, "Qobuz + Tidal source resolver");
    assert_eq!(manifest.author, "SoMov");
    assert_eq!(manifest.resources, ["search", "stream"]);
    assert!(manifest.is_song_source());

    assert_eq!(manifest.settings.len(), 1);
    let setting = &manifest.settings[0];
    assert_eq!(setting.key, "quality");
    assert_eq!(setting.default, "lossless");
    assert_eq!(setting.options, ["lossless", "hires", "high", "low"]);

    let json = serde_json::to_value(&manifest).expect("serialize");
    assert_eq!(json["id"], "somov");
    assert_eq!(
        json["settings"][0],
        serde_json::json!({
            "key": "quality",
            "default": "lossless",
            "options": ["lossless", "hires", "high", "low"]
        })
    );
    assert!(json.get("apiVersion").is_none());
}

#[test]
fn manifest_requires_an_identifier_and_marks_search_as_a_song_source() {
    let mut manifest = Manifest::somov("0.1.0");
    manifest.id.clear();
    manifest.name.clear();
    let error = manifest.validate().expect_err("blank id and name");
    assert_eq!(error.status_code(), 400);
    assert_eq!(error.code(), "invalid_manifest");

    manifest.name = "SoMov".to_owned();
    manifest.validate().expect("name alone is enough");

    manifest.resources = vec!["stream".to_owned()];
    assert!(!manifest.is_song_source());
    manifest.resources = vec!["search".to_owned()];
    assert!(manifest.is_song_source());
    manifest.resources.clear();
    assert!(manifest.is_song_source());
}

#[test]
fn search_requires_q_and_honors_title_artist_overrides() {
    for params in [
        SearchParams::default(),
        SearchParams {
            q: "   ".to_owned(),
            ..SearchParams::default()
        },
        SearchParams {
            q: String::new(),
            title: Some("Exact Title".to_owned()),
            ..SearchParams::default()
        },
    ] {
        let error = params.validate().expect_err("blank q");
        assert_eq!(error.status_code(), 400);
        assert_eq!(error.code(), "invalid_query");
    }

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
    assert_eq!(request.quality, Quality::HiResLossless);
    assert_eq!(request.atmos, AtmosPreference::Auto);

    let params = SearchParams {
        q: "Artist Title".to_owned(),
        ..SearchParams::default()
    };
    let request = params.validate().expect("q-only search");
    assert_eq!(request.query.title, "Artist Title");
    assert_eq!(request.query.artist, "");
    assert_eq!(request.quality, Quality::Lossless);
    assert_eq!(request.atmos, AtmosPreference::Auto);
}

#[test]
fn quality_mapping_is_strict_and_defaults_to_lossless() {
    for (value, expected) in [
        ("LOSSLESS", Quality::Lossless),
        ("lossless", Quality::Lossless),
        ("  lossless  ", Quality::Lossless),
        ("HI_RES_LOSSLESS", Quality::HiResLossless),
        ("hi_res_lossless", Quality::HiResLossless),
        ("hires", Quality::HiResLossless),
        ("HIRES", Quality::HiResLossless),
        ("HIGH", Quality::High),
        ("high", Quality::High),
        ("LOW", Quality::Low),
        ("low", Quality::Low),
    ] {
        assert_eq!(
            parse_quality(Some(value)).expect(value),
            expected,
            "{value}"
        );
    }

    for missing in [None, Some(""), Some("   ")] {
        assert_eq!(
            parse_quality(missing).expect("missing quality"),
            Quality::Lossless
        );
    }

    for invalid in [
        "max", "best", "auto", "flac", "alac", "320", "hi_res", "hi-res",
    ] {
        let error = parse_quality(Some(invalid)).expect_err(invalid);
        assert_eq!(error.status_code(), 400, "{invalid}");
        assert_eq!(error.code(), "invalid_quality", "{invalid}");
    }
}

#[test]
fn atmos_parsing_accepts_auto_and_boolean_like_values() {
    for value in [None, Some(""), Some("auto"), Some("AUTO")] {
        assert_eq!(
            parse_atmos(value).expect("auto"),
            AtmosPreference::Auto,
            "{value:?}"
        );
    }
    for value in ["1", "true", "TRUE", "yes", "on"] {
        assert_eq!(
            parse_atmos(Some(value)).expect(value),
            AtmosPreference::Atmos,
            "{value}"
        );
    }
    for value in ["0", "false", "FALSE", "no", "off"] {
        assert_eq!(
            parse_atmos(Some(value)).expect(value),
            AtmosPreference::Stereo,
            "{value}"
        );
    }
    for invalid in ["2", "maybe", "stereo"] {
        let error = parse_atmos(Some(invalid)).expect_err(invalid);
        assert_eq!(error.status_code(), 400);
        assert_eq!(error.code(), "invalid_atmos");
    }
}

#[test]
fn empty_search_maps_to_an_empty_track_list() {
    let actual = SearchResponse::from_candidates(std::iter::empty(), MAX_SEARCH_ROWS);
    let expected: SearchResponse = parse_fixture(SEARCH_EMPTY);
    assert_eq!(actual, expected);
}

#[test]
fn search_rows_preserve_provider_ids_and_duration_seconds() {
    let actual = SearchResponse::from_candidates([&qobuz_candidate()], MAX_SEARCH_ROWS);
    let expected: SearchResponse = parse_fixture(SEARCH_VALID);
    assert_eq!(actual, expected);
    assert_eq!(actual.tracks[0].id, "qobuz:12345678");
    assert!((actual.tracks[0].duration.expect("duration") - 242.0).abs() < f64::EPSILON);
    assert_eq!(actual.tracks[0].isrc.as_deref(), Some("USABC2600001"));
    assert!(actual.tracks[0].stream_url.is_none());
}

#[test]
fn multi_provider_search_keeps_both_prefixes_in_order() {
    let actual =
        SearchResponse::from_candidates([&qobuz_candidate(), &tidal_candidate()], MAX_SEARCH_ROWS);
    let expected: SearchResponse = parse_fixture(SEARCH_MULTI_PROVIDER);
    assert_eq!(actual, expected);
    assert_eq!(
        actual
            .tracks
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>(),
        ["qobuz:12345678", "tidal:987654"]
    );
}

#[test]
fn metadata_gaps_stay_missing_and_invalid_rows_are_skipped() {
    let actual = SearchResponse::from_candidates([&gap_candidate()], MAX_SEARCH_ROWS);
    let expected: SearchResponse = parse_fixture(SEARCH_METADATA_GAPS);
    assert_eq!(actual, expected);
    let row = &actual.tracks[0];
    assert_eq!(row.id, "tidal:987654");
    assert_eq!(row.artist, "");
    assert!(row.album.is_none());
    assert!(row.duration.is_none());
    assert!(row.isrc.is_none());
    assert!(row.stream_url.is_none());

    let mut blank_title = gap_candidate();
    blank_title.title = "   ".to_owned();
    assert!(SearchRow::from_candidate(&blank_title).is_none());

    let mut invalid_id = qobuz_candidate();
    invalid_id.provider_track_id = "qobuz:123".to_owned();
    assert!(SearchRow::from_candidate(&invalid_id).is_none());

    let mut zero_duration = qobuz_candidate();
    zero_duration.duration_ms = Some(0);
    assert!(SearchRow::from_candidate(&zero_duration).is_none());

    let mut invalid_artwork = qobuz_candidate();
    invalid_artwork.artwork_url = Some("not a URL".to_owned());
    assert!(SearchRow::from_candidate(&invalid_artwork).is_none());
}

#[test]
fn search_rows_never_fabricate_quality_urls_or_atmos() {
    let row = SearchRow::from_candidate(&qobuz_candidate()).expect("valid row");
    assert!(row.stream_url.is_none());

    let json = serde_json::to_value(&row).expect("serialize");
    let object = json.as_object().expect("row object");
    assert_eq!(object.len(), 7);
    for fabricated in ["format", "quality", "audioQuality", "audioMode", "atmos"] {
        assert!(
            json.get(fabricated).is_none(),
            "{fabricated} was fabricated"
        );
    }
    assert!(json["streamURL"].is_null());
}

#[test]
fn search_response_is_capped_at_ten_rows_deterministically() {
    let rows: Vec<TrackCandidate> = (0..MAX_SEARCH_ROWS + 2)
        .map(|index| {
            candidate(
                ProviderId::Qobuz,
                &index.to_string(),
                "Midnight Signal",
                "Example Artist",
                None,
                Some(242_000),
                None,
            )
        })
        .collect();

    let response = SearchResponse::from_candidates(rows.iter(), 100);
    assert_eq!(response.tracks.len(), MAX_SEARCH_ROWS);
    assert_eq!(MAX_SEARCH_ROWS, 10);
    assert_eq!(
        response
            .tracks
            .iter()
            .map(|row| row.id.clone())
            .collect::<Vec<_>>(),
        (0..10)
            .map(|index| format!("qobuz:{index}"))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        response,
        SearchResponse::from_candidates(rows.iter(), 100),
        "mapping is deterministic"
    );
    assert_eq!(
        SearchResponse::from_candidates(rows.iter(), 5).tracks.len(),
        5
    );
}

#[test]
fn valid_stream_maps_actual_quality_and_transport_fields() {
    let mut report = report(
        ProviderId::Qobuz,
        "12345678",
        "https://cdn.example.com/signed-audio",
        ManifestType::None,
        rendition("flac", "flac", Some(24), Some(96_000), None, false),
        Quality::HiResLossless,
        Quality::HiResLossless,
    );
    report.stream.expires_at = Some(UnixTimestamp::new(1_700_000_000).expect("timestamp"));
    let request =
        StreamRequest::parse("qobuz:12345678", Some("hires"), Some("auto")).expect("request");
    let actual = map_stream_response(&report, &request, now()).expect("valid stream");
    let expected: StreamResponse = parse_fixture(STREAM_VALID);
    assert_eq!(actual, expected);
    assert_eq!(actual.format, "flac");
    assert_eq!(actual.codec, "flac");
    assert_eq!(actual.sample_rate, Some(96_000));
    assert_eq!(actual.bit_depth, Some(24));
    assert!(!actual.encrypted);
    assert!(!actual.atmos);
}

#[test]
fn dash_and_hls_streams_use_transport_format_labels() {
    let dash = report(
        ProviderId::Qobuz,
        "12345678",
        "https://cdn.example.com/stream.mpd",
        ManifestType::Dash,
        rendition("flac", "flac", Some(16), Some(44_100), None, false),
        Quality::Lossless,
        Quality::Lossless,
    );
    let request = StreamRequest::parse("qobuz:12345678", Some("lossless"), None).expect("request");
    let actual = map_stream_response(&dash, &request, now()).expect("dash stream");
    let expected: StreamResponse = parse_fixture(STREAM_DASH);
    assert_eq!(actual, expected);
    assert_eq!(actual.format, "dash");
    assert_eq!(actual.url, "https://cdn.example.com/stream.mpd");

    let tiered = rendition("aac", "mp4", Some(16), Some(44_100), Some(256_000), false)
        .with_provider_declared(ProviderDeclaredQuality {
            is_lossless: false,
            is_hi_res: false,
            lossy_tier: Some(ProviderLossyTier::High),
        })
        .expect("declared tier");
    let hls = report(
        ProviderId::Qobuz,
        "12345678",
        "https://cdn.example.com/stream.m3u8",
        ManifestType::Hls,
        tiered,
        Quality::High,
        Quality::High,
    );
    let request = StreamRequest::parse("qobuz:12345678", Some("HIGH"), None).expect("request");
    let actual = map_stream_response(&hls, &request, now()).expect("hls stream");
    let expected: StreamResponse = parse_fixture(STREAM_HLS);
    assert_eq!(actual, expected);
    assert_eq!(actual.format, "hls");
    assert_eq!(actual.codec, "aac");
    assert_eq!(actual.quality, "High · 256 kbps");
}

#[test]
fn atmos_is_reported_only_when_the_actual_stream_is_immersive() {
    let atmos = report(
        ProviderId::Qobuz,
        "12345678",
        "https://cdn.example.com/atmos.m4a",
        ManifestType::None,
        rendition("eac3", "mp4", Some(16), Some(48_000), Some(768_000), true),
        Quality::Best,
        Quality::Original,
    );
    let request =
        StreamRequest::parse("qobuz:12345678", Some("lossless"), Some("1")).expect("atmos request");
    let actual = map_stream_response(&atmos, &request, now()).expect("atmos stream");
    let expected: StreamResponse = parse_fixture(STREAM_ATMOS);
    assert_eq!(actual, expected);
    assert!(actual.atmos);
    assert_eq!(actual.codec, "eac3");
    assert_eq!(actual.quality, "Dolby Atmos · eac3");

    let stereo = report(
        ProviderId::Qobuz,
        "12345678",
        "https://cdn.example.com/signed-audio",
        ManifestType::None,
        rendition("flac", "flac", Some(16), Some(44_100), None, false),
        Quality::Best,
        Quality::Lossless,
    );
    let request =
        StreamRequest::parse("qobuz:12345678", Some("lossless"), Some("1")).expect("request");
    let error = map_stream_response(&stereo, &request, now())
        .expect_err("Atmos preference cannot accept stereo");
    assert_eq!(error.status_code(), 403);
    assert_eq!(error.code(), "unsupported_capability");

    let stereo_request =
        StreamRequest::parse("qobuz:12345678", Some("lossless"), Some("0")).expect("request");
    let actual = map_stream_response(&stereo, &stereo_request, now()).expect("stereo");
    assert!(!actual.atmos, "stereo request must not be relabelled Atmos");

    let error = map_stream_response(&atmos, &stereo_request, now())
        .expect_err("stereo preference cannot accept Atmos");
    assert_eq!(error.status_code(), 403);
}

#[test]
fn preview_encrypted_expired_and_transcoded_streams_are_rejected() {
    let base = || {
        report(
            ProviderId::Qobuz,
            "12345678",
            "https://cdn.example.com/signed-audio",
            ManifestType::None,
            rendition("flac", "flac", Some(24), Some(96_000), None, false),
            Quality::HiResLossless,
            Quality::HiResLossless,
        )
    };
    let request = StreamRequest::parse("qobuz:12345678", Some("hires"), None).expect("request");

    let mut preview = base();
    preview.stream.preview = true;
    let error = map_stream_response(&preview, &request, now()).expect_err("preview");
    assert_eq!(error.status_code(), 403);
    assert_eq!(error.code(), "preview_only");

    let mut encrypted = base();
    encrypted.stream.encrypted = true;
    let error = map_stream_response(&encrypted, &request, now()).expect_err("encrypted");
    assert_eq!(error.status_code(), 403);
    assert_eq!(error.code(), "encrypted_stream");

    let mut expired = base();
    expired.stream.expires_at = Some(UnixTimestamp::new(1_699_998_999).expect("timestamp"));
    let error = map_stream_response(&expired, &request, now()).expect_err("expired");
    assert_eq!(error.status_code(), 502);
    assert_eq!(error.code(), "expired_stream");

    let mut transcoded = report(
        ProviderId::Qobuz,
        "12345678",
        "https://cdn.example.com/signed-audio",
        ManifestType::None,
        rendition("flac", "flac", Some(16), Some(44_100), None, false),
        Quality::Lossless,
        Quality::Lossless,
    );
    transcoded.stream.transcoded = true;
    let request_lossless =
        StreamRequest::parse("qobuz:12345678", Some("lossless"), None).expect("request");
    let error = map_stream_response(&transcoded, &request_lossless, now()).expect_err("transcoded");
    assert_eq!(error.status_code(), 403);
    assert_eq!(error.code(), "unsupported_playback");
}

#[test]
fn unsafe_missing_or_mismatched_streams_are_rejected_without_echoing_urls() {
    let unsafe_urls = [
        "",
        "   ",
        "http://cdn.example.com/audio.flac",
        "ftp://cdn.example.com/audio.flac",
        "https://user:secret@cdn.example.com/audio.flac",
        "not a URL",
    ];
    let request = StreamRequest::parse("qobuz:12345678", Some("hires"), None).expect("request");

    for url in unsafe_urls {
        let mut report = report(
            ProviderId::Qobuz,
            "12345678",
            "https://cdn.example.com/signed-audio",
            ManifestType::None,
            rendition("flac", "flac", Some(24), Some(96_000), None, false),
            Quality::HiResLossless,
            Quality::HiResLossless,
        );
        report.stream.url = url.to_owned();
        let error = map_stream_response(&report, &request, now()).expect_err(url);
        assert_eq!(error.status_code(), 502, "{url}");
        assert_eq!(error.code(), "invalid_upstream_response", "{url}");
        assert!(!error.message().contains("cdn.example.com"), "{url}");
        assert!(!format!("{error:?}").contains("secret"), "{url}");
    }

    let mismatched = report(
        ProviderId::Qobuz,
        "99999999",
        "https://cdn.example.com/signed-audio",
        ManifestType::None,
        rendition("flac", "flac", Some(24), Some(96_000), None, false),
        Quality::HiResLossless,
        Quality::HiResLossless,
    );
    let error = map_stream_response(&mismatched, &request, now()).expect_err("wrong track id");
    assert_eq!(error.status_code(), 502);
    assert_eq!(error.code(), "invalid_upstream_response");
}

#[test]
fn tidal_full_playback_is_vetoed_even_with_otherwise_valid_stream() {
    let report = report(
        ProviderId::Tidal,
        "987654",
        "https://cdn.example.com/signed-audio",
        ManifestType::None,
        rendition("flac", "flac", Some(24), Some(96_000), None, false),
        Quality::HiResLossless,
        Quality::HiResLossless,
    );
    let request = StreamRequest::parse("tidal:987654", Some("hires"), None).expect("request");
    let error = map_stream_response(&report, &request, now()).expect_err("Tidal veto");
    assert_eq!(error.status_code(), 403);
    assert_eq!(error.code(), "unsupported_playback");
    assert!(!error.message().contains("cdn.example.com"));
}

#[test]
fn stream_request_parses_provider_id_quality_and_atmos() {
    let request = StreamRequest::parse("qobuz:123", Some("HI_RES_LOSSLESS"), Some("auto"))
        .expect("valid request");
    assert_eq!(request.target.provider(), ProviderId::Qobuz);
    assert_eq!(request.target.track_id(), "123");
    assert_eq!(request.quality, Quality::HiResLossless);
    assert_eq!(request.atmos, AtmosPreference::Auto);

    let request = StreamParams {
        id: "TIDAL:456".to_owned(),
        quality: Some("low".to_owned()),
        atmos: Some("false".to_owned()),
    }
    .validate()
    .expect("valid params");
    assert_eq!(request.target.provider(), ProviderId::Tidal);
    assert_eq!(request.quality, Quality::Low);
    assert_eq!(request.atmos, AtmosPreference::Stereo);

    let request = StreamRequest::parse("qobuz:123", None, None).expect("defaults");
    assert_eq!(request.quality, Quality::Lossless);
    assert_eq!(request.atmos, AtmosPreference::Auto);

    assert_eq!(
        StreamRequest::parse("spotify:123", None, None)
            .expect_err("unknown provider")
            .code(),
        "unknown_provider"
    );
    assert_eq!(
        StreamRequest::parse("qobuz", None, None)
            .expect_err("missing provider")
            .code(),
        "invalid_track_id"
    );
    assert_eq!(
        StreamRequest::parse("qobuz:123", Some("max"), None)
            .expect_err("invalid quality")
            .code(),
        "invalid_quality"
    );
    assert_eq!(
        StreamRequest::parse("qobuz:123", None, Some("maybe"))
            .expect_err("invalid atmos")
            .code(),
        "invalid_atmos"
    );
}
