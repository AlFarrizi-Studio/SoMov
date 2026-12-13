//! M4 resolver contract tests with fake providers.
//!
//! No network, no database, no real provider adapter.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use somov_core::{
    AudioProvider, AudioRendition, ManifestType, MatchMethod, ProviderCapabilities, ProviderError,
    ProviderHealth, ProviderId, Quality, ResolvedStream, SoMovError, SourceProvenance,
    TrackCandidate, TrackMatch, TrackQuery, UnixTimestamp,
};
use somov_matching::MatchDecision;
use somov_resolver::{ResolveRequest, ResolveTarget, SearchRequest, resolve_track, search_tracks};

const NOW: i64 = 2_000;

#[derive(Clone)]
struct FakeProvider {
    id: ProviderId,
    candidates: Vec<TrackCandidate>,
    search_error: Option<ProviderError>,
    resolve_result: Result<ResolvedStream, ProviderError>,
    search_calls: Arc<AtomicUsize>,
    resolve_calls: Arc<AtomicUsize>,
}

impl FakeProvider {
    fn new(id: ProviderId, candidates: Vec<TrackCandidate>) -> Self {
        Self {
            id,
            candidates,
            search_error: None,
            resolve_result: Err(ProviderError::NotFound {
                provider: id,
                detail: "not configured for this test".to_owned(),
            }),
            search_calls: Arc::new(AtomicUsize::new(0)),
            resolve_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn with_resolve(mut self, stream: ResolvedStream) -> Self {
        self.resolve_result = Ok(stream);
        self
    }

    fn with_resolve_error(mut self, error: ProviderError) -> Self {
        self.resolve_result = Err(error);
        self
    }

    fn with_search_error(mut self, error: ProviderError) -> Self {
        self.search_error = Some(error);
        self
    }

    fn search_calls(&self) -> usize {
        self.search_calls.load(Ordering::SeqCst)
    }

    fn resolve_calls(&self) -> usize {
        self.resolve_calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl AudioProvider for FakeProvider {
    fn id(&self) -> ProviderId {
        self.id
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities::for_provider(self.id)
    }

    async fn health_check(&self) -> Result<ProviderHealth, ProviderError> {
        Ok(ProviderHealth::available(0))
    }

    async fn search(&self, _query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError> {
        self.search_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = &self.search_error {
            return Err(error.clone());
        }
        Ok(self.candidates.clone())
    }

    async fn resolve(
        &self,
        _track_id: &str,
        _quality: Quality,
    ) -> Result<ResolvedStream, ProviderError> {
        self.resolve_calls.fetch_add(1, Ordering::SeqCst);
        self.resolve_result.clone()
    }

    async fn refresh_auth(&self) -> Result<(), ProviderError> {
        Ok(())
    }
}

fn query() -> TrackQuery {
    TrackQuery::new(
        "Midnight Signal",
        "Example Artist",
        Some("Night Drive".to_owned()),
        Some(242_000),
        Some(somov_core::Isrc::parse("USABC2600001").expect("ISRC")),
    )
    .expect("query")
}

fn candidate(
    provider: ProviderId,
    track_id: &str,
    title: &str,
    artist: &str,
    duration_ms: u64,
    isrc: Option<&str>,
) -> TrackCandidate {
    TrackCandidate {
        provider,
        provider_track_id: track_id.to_owned(),
        title: title.to_owned(),
        artist: artist.to_owned(),
        album: None,
        duration_ms: Some(duration_ms),
        isrc: isrc.map(|isrc| somov_core::Isrc::parse(isrc).expect("ISRC")),
        artwork_url: None,
        hires_available: None,
    }
}

fn matching_candidate(provider: ProviderId, track_id: &str) -> TrackCandidate {
    candidate(
        provider,
        track_id,
        "Midnight Signal",
        "Example Artist",
        242_000,
        Some("USABC2600001"),
    )
}

fn stream(
    provider: ProviderId,
    track_id: &str,
    codec: &str,
    bit_depth: u8,
    sample_rate: u32,
    provenance: SourceProvenance,
    preview: bool,
) -> ResolvedStream {
    let rendition = AudioRendition::new(
        codec,
        codec,
        Some(bit_depth),
        Some(sample_rate),
        None,
        Some(2),
        false,
        provenance,
    )
    .expect("rendition");
    let mut stream = ResolvedStream::new(
        provider,
        track_id,
        "https://cdn.example.com/audio",
        ManifestType::None,
        rendition,
    )
    .expect("stream");
    stream.preview = preview;
    stream
}

fn hi_res_stream(provider: ProviderId, track_id: &str) -> ResolvedStream {
    stream(
        provider,
        track_id,
        "flac",
        24,
        96_000,
        SourceProvenance::Lossless,
        false,
    )
}

fn target(provider: ProviderId, track_id: &str) -> ResolveTarget {
    ResolveTarget {
        track_match: TrackMatch::new(provider, track_id, 1.0, MatchMethod::IsrcExact, true)
            .expect("track match"),
        query: query(),
    }
}

fn now() -> UnixTimestamp {
    UnixTimestamp::new(NOW).expect("now")
}

#[tokio::test]
async fn search_merges_partial_success_and_keeps_failures() {
    let qobuz = FakeProvider::new(
        ProviderId::Qobuz,
        vec![matching_candidate(ProviderId::Qobuz, "q1")],
    );
    let tidal = FakeProvider::new(ProviderId::Tidal, Vec::new()).with_search_error(
        ProviderError::Unavailable {
            provider: ProviderId::Tidal,
            detail: "down".to_owned(),
        },
    );
    let query = query();
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz, &tidal];
    let report = search_tracks(SearchRequest {
        query: &query,
        quality: Quality::Best,
        providers: &providers,
        search_limit: 10,
        match_threshold: 0.90,
    })
    .await
    .expect("partial success");
    assert_eq!(report.ranked.len(), 1);
    assert_eq!(report.failures.len(), 1);
    assert!(matches!(report.decision, MatchDecision::Matched(_)));
}

#[tokio::test]
async fn search_returns_all_provider_error_when_everything_fails() {
    let qobuz = FakeProvider::new(ProviderId::Qobuz, Vec::new()).with_search_error(
        ProviderError::AuthExpired {
            provider: ProviderId::Qobuz,
        },
    );
    let query = query();
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz];
    let result = search_tracks(SearchRequest {
        query: &query,
        quality: Quality::Best,
        providers: &providers,
        search_limit: 10,
        match_threshold: 0.90,
    })
    .await;
    assert!(matches!(
        result,
        Err(SoMovError::Provider(ProviderError::AuthExpired { .. }))
    ));
}

#[tokio::test]
async fn search_deduplicates_same_isrc_across_providers() {
    let qobuz = FakeProvider::new(
        ProviderId::Qobuz,
        vec![matching_candidate(ProviderId::Qobuz, "q1")],
    );
    let tidal = FakeProvider::new(
        ProviderId::Tidal,
        vec![matching_candidate(ProviderId::Tidal, "t1")],
    );
    let query = query();
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz, &tidal];
    let report = search_tracks(SearchRequest {
        query: &query,
        quality: Quality::Best,
        providers: &providers,
        search_limit: 10,
        match_threshold: 0.90,
    })
    .await
    .expect("search");
    assert_eq!(report.ranked.len(), 1);
    assert_eq!(report.ranked[0].candidate.provider, ProviderId::Qobuz);
}

#[tokio::test]
async fn resolve_success_preserves_quality_and_does_not_fallback() {
    let qobuz = FakeProvider::new(ProviderId::Qobuz, Vec::new())
        .with_resolve(hi_res_stream(ProviderId::Qobuz, "q1"));
    let target = target(ProviderId::Qobuz, "q1");
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz];
    let report = resolve_track(
        &providers,
        ResolveRequest {
            target: &target,
            quality: Quality::Best,
            allow_failover: true,
            now: now(),
            match_threshold: 0.90,
        },
    )
    .await
    .expect("resolve");
    assert!(!report.stream.fallback);
    assert_eq!(report.quality.actual, Quality::HiResLossless);
    assert_eq!(report.quality.requested, Quality::Best);
    assert_eq!(qobuz.resolve_calls(), 1);
}

#[tokio::test]
async fn resolve_failover_requires_same_recording_and_sets_flag() {
    let tidal_stream = hi_res_stream(ProviderId::Tidal, "t1");
    let qobuz = FakeProvider::new(ProviderId::Qobuz, Vec::new()).with_resolve_error(
        ProviderError::NotFound {
            provider: ProviderId::Qobuz,
            detail: "missing".to_owned(),
        },
    );
    let tidal = FakeProvider::new(
        ProviderId::Tidal,
        vec![matching_candidate(ProviderId::Tidal, "t1")],
    )
    .with_resolve(tidal_stream);
    let target = target(ProviderId::Qobuz, "q1");
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz, &tidal];
    let report = resolve_track(
        &providers,
        ResolveRequest {
            target: &target,
            quality: Quality::Best,
            allow_failover: true,
            now: now(),
            match_threshold: 0.90,
        },
    )
    .await
    .expect("fallback");
    assert!(report.stream.fallback);
    assert_eq!(report.stream.provider, ProviderId::Tidal);
    assert_eq!(tidal.search_calls(), 1);
    assert_eq!(tidal.resolve_calls(), 1);
    assert_eq!(report.failures.len(), 1);
}

#[tokio::test]
async fn auth_error_does_not_fail_over() {
    let qobuz = FakeProvider::new(ProviderId::Qobuz, Vec::new()).with_resolve_error(
        ProviderError::AuthExpired {
            provider: ProviderId::Qobuz,
        },
    );
    let tidal = FakeProvider::new(
        ProviderId::Tidal,
        vec![matching_candidate(ProviderId::Tidal, "t1")],
    )
    .with_resolve(hi_res_stream(ProviderId::Tidal, "t1"));
    let target = target(ProviderId::Qobuz, "q1");
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz, &tidal];
    let result = resolve_track(
        &providers,
        ResolveRequest {
            target: &target,
            quality: Quality::Best,
            allow_failover: true,
            now: now(),
            match_threshold: 0.90,
        },
    )
    .await;
    assert!(matches!(
        result,
        Err(SoMovError::Provider(ProviderError::AuthExpired { .. }))
    ));
    assert_eq!(tidal.search_calls(), 0);
    assert_eq!(tidal.resolve_calls(), 0);
}

#[tokio::test]
async fn preview_stream_triggers_failover() {
    let qobuz = FakeProvider::new(ProviderId::Qobuz, Vec::new()).with_resolve(stream(
        ProviderId::Qobuz,
        "q1",
        "flac",
        16,
        44_100,
        SourceProvenance::Lossless,
        true,
    ));
    let tidal = FakeProvider::new(
        ProviderId::Tidal,
        vec![matching_candidate(ProviderId::Tidal, "t1")],
    )
    .with_resolve(hi_res_stream(ProviderId::Tidal, "t1"));
    let target = target(ProviderId::Qobuz, "q1");
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz, &tidal];
    let report = resolve_track(
        &providers,
        ResolveRequest {
            target: &target,
            quality: Quality::Best,
            allow_failover: true,
            now: now(),
            match_threshold: 0.90,
        },
    )
    .await
    .expect("preview should fail over");
    assert_eq!(report.stream.provider, ProviderId::Tidal);
    assert!(report.stream.fallback);
}

#[tokio::test]
async fn strict_lossless_rejects_lossy_stream_honestly() {
    let qobuz = FakeProvider::new(ProviderId::Qobuz, Vec::new()).with_resolve(stream(
        ProviderId::Qobuz,
        "q1",
        "mp3",
        16,
        44_100,
        SourceProvenance::Unknown,
        false,
    ));
    let target = target(ProviderId::Qobuz, "q1");
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz];
    let result = resolve_track(
        &providers,
        ResolveRequest {
            target: &target,
            quality: Quality::Lossless,
            allow_failover: false,
            now: now(),
            match_threshold: 0.90,
        },
    )
    .await;
    assert!(matches!(
        result,
        Err(SoMovError::QualityUnavailable {
            requested: Quality::Lossless,
            ..
        })
    ));
}

#[tokio::test]
async fn expired_stream_is_rejected_and_can_fail_over() {
    let mut expired = hi_res_stream(ProviderId::Qobuz, "q1");
    expired.expires_at = Some(UnixTimestamp::new(1_000).expect("expiry"));
    let qobuz = FakeProvider::new(ProviderId::Qobuz, Vec::new()).with_resolve(expired);
    let tidal = FakeProvider::new(
        ProviderId::Tidal,
        vec![matching_candidate(ProviderId::Tidal, "t1")],
    )
    .with_resolve(hi_res_stream(ProviderId::Tidal, "t1"));
    let target = target(ProviderId::Qobuz, "q1");
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz, &tidal];
    let report = resolve_track(
        &providers,
        ResolveRequest {
            target: &target,
            quality: Quality::Best,
            allow_failover: true,
            now: now(),
            match_threshold: 0.90,
        },
    )
    .await
    .expect("expired primary should fail over");
    assert_eq!(report.stream.provider, ProviderId::Tidal);
}

#[tokio::test]
async fn provider_declared_lossless_is_not_verified_lossless() {
    let qobuz = FakeProvider::new(ProviderId::Qobuz, Vec::new()).with_resolve(stream(
        ProviderId::Qobuz,
        "q1",
        "flac",
        24,
        96_000,
        SourceProvenance::ProviderDeclared,
        false,
    ));
    let target = target(ProviderId::Qobuz, "q1");
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz];
    let report = resolve_track(
        &providers,
        ResolveRequest {
            target: &target,
            quality: Quality::Best,
            allow_failover: false,
            now: now(),
            match_threshold: 0.90,
        },
    )
    .await
    .expect("best can report unverified original");
    assert_eq!(report.quality.actual, Quality::Original);
    assert!(!report.quality.is_lossless);

    let providers: Vec<&dyn AudioProvider> = vec![&qobuz];
    let result = resolve_track(
        &providers,
        ResolveRequest {
            target: &target,
            quality: Quality::Lossless,
            allow_failover: false,
            now: now(),
            match_threshold: 0.90,
        },
    )
    .await;
    assert!(matches!(result, Err(SoMovError::QualityUnavailable { .. })));
}

#[tokio::test]
async fn search_cache_prevents_duplicate_provider_calls() {
    let qobuz = FakeProvider::new(
        ProviderId::Qobuz,
        vec![matching_candidate(ProviderId::Qobuz, "q1")],
    );
    let query = query();
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz];
    let cache = somov_cache::SearchCache::new(8);
    let request = || SearchRequest {
        query: &query,
        quality: Quality::Best,
        providers: &providers,
        search_limit: 10,
        match_threshold: 0.90,
    };
    let first = somov_resolver::search_tracks_cached(request(), &cache, now(), 60)
        .await
        .expect("first search");
    let second = somov_resolver::search_tracks_cached(request(), &cache, now(), 60)
        .await
        .expect("cached search");
    assert_eq!(qobuz.search_calls(), 1);
    assert_eq!(first.ranked.len(), second.ranked.len());
}

#[tokio::test]
async fn stream_cache_prevents_duplicate_resolve_calls() {
    let qobuz = FakeProvider::new(ProviderId::Qobuz, Vec::new())
        .with_resolve(hi_res_stream(ProviderId::Qobuz, "q1"));
    let target = target(ProviderId::Qobuz, "q1");
    let providers: Vec<&dyn AudioProvider> = vec![&qobuz];
    let cache = somov_cache::StreamCache::new(8);
    let request = || ResolveRequest {
        target: &target,
        quality: Quality::Best,
        allow_failover: false,
        now: now(),
        match_threshold: 0.90,
    };
    let first = somov_resolver::resolve_track_cached(&providers, request(), &cache, 60)
        .await
        .expect("first resolve");
    let second = somov_resolver::resolve_track_cached(&providers, request(), &cache, 60)
        .await
        .expect("cached resolve");
    assert_eq!(qobuz.resolve_calls(), 1);
    assert_eq!(first.stream.track_id, second.stream.track_id);
}
