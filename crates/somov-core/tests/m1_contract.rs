//! M1 public API contract tests.
//!
//! These tests exercise only the re-exported surface, so a breaking change in the
//! public domain vocabulary is caught even if the internal unit tests still pass.

use somov_core::{
    AudioRendition, Config, Isrc, ManifestType, MatchMethod, ProviderCapabilities, ProviderId,
    Quality, QualityResult, ResolvedStream, SourceProvenance, TrackCandidate, TrackMatch,
    TrackQuery, UnixTimestamp,
};

#[test]
fn public_domain_flow_is_consistent() {
    let isrc = Isrc::parse("US-ABC-26-00001").expect("valid ISRC");
    let query = TrackQuery::new(
        "Midnight Signal",
        "Example Artist",
        Some("Night Drive".to_owned()),
        Some(242_000),
        Some(isrc.clone()),
    )
    .expect("valid query");
    assert!(query.has_artist());

    let candidate = TrackCandidate {
        provider: ProviderId::Qobuz,
        provider_track_id: "qobuz:123".to_owned(),
        title: "Midnight Signal".to_owned(),
        artist: "Example Artist".to_owned(),
        album: Some("Night Drive".to_owned()),
        duration_ms: Some(242_000),
        isrc: Some(isrc),
        artwork_url: Some("https://static.qobuz.com/cover.jpg".to_owned()),
        hires_available: Some(true),
    };
    candidate.validate().expect("valid candidate");

    let matched = TrackMatch::new(
        candidate.provider,
        &candidate.provider_track_id,
        1.0,
        MatchMethod::IsrcExact,
        true,
    )
    .expect("valid match");
    assert!(matched.meets_threshold(0.90));

    let rendition = AudioRendition::new(
        "flac",
        "flac",
        Some(24),
        Some(96_000),
        None,
        Some(2),
        false,
        SourceProvenance::Lossless,
    )
    .expect("valid rendition");
    let quality = QualityResult::from_rendition(
        Quality::Best,
        Quality::HiResLossless,
        &rendition,
        ProviderId::Qobuz,
        matched.confidence,
        None,
    )
    .expect("valid quality result");
    assert!(quality.is_lossless);
    assert!(quality.is_hi_res);
    assert!(!quality.is_atmos);

    let mut stream = ResolvedStream::new(
        ProviderId::Qobuz,
        "qobuz:123",
        "https://cdn.qobuz.com/audio.flac",
        ManifestType::None,
        rendition,
    )
    .expect("valid stream");
    stream.expires_at = Some(UnixTimestamp::new(2_000).expect("positive"));
    stream
        .ensure_deliverable(UnixTimestamp::new(1_000).expect("positive"))
        .expect("deliverable");

    let debug = format!("{stream:?}");
    assert!(debug.contains("[REDACTED]"));
    assert!(!debug.contains("cdn.qobuz.com"));
}

#[test]
fn tidal_playback_remains_disabled_by_default() {
    let capabilities = ProviderCapabilities::tidal_baseline();
    assert!(!capabilities.playback_allowed(ProviderId::Tidal, false));
    assert!(!capabilities.playback_allowed(ProviderId::Tidal, true));
    assert!(capabilities.search_allowed(true));
    assert_eq!(
        capabilities.full_playback,
        somov_core::CapabilityStatus::Disabled
    );
    assert!(
        capabilities
            .ensure_playback(ProviderId::Tidal, true)
            .is_err()
    );
}

#[test]
fn config_defaults_and_validation_are_stable() {
    let config = Config::default();
    config.validate().expect("default config is valid");
    assert_eq!(config.general.default_quality, Quality::Best);
    assert_eq!(config.providers.qobuz.priority, 1);
    assert_eq!(config.providers.tidal.priority, 2);
    assert!(!config.providers.qobuz.allow_experimental);
    assert!(!config.providers.tidal.allow_experimental);

    let parsed = Config::from_toml_str(
        r#"
[general]
app_name = "SoMov Integration"
default_quality = "HI_RES_LOSSLESS"

[providers.qobuz]
enabled = true
priority = 1
allow_experimental = true

[providers.tidal]
enabled = true
priority = 2
"#,
    )
    .expect("valid config");
    assert_eq!(parsed.general.app_name, "SoMov Integration");
    assert_eq!(parsed.general.default_quality, Quality::HiResLossless);
    assert!(parsed.providers.qobuz.allow_experimental);
}
