//! Stream resolution and identity-preserving provider failover.
//!
//! A resolve target carries both the match produced by search and the original
//! query. The query is required to prove recording identity before a fallback
//! provider is used. Auth/entitlement errors never fail over.

use somov_cache::StreamCache;
use somov_cache::stream_cache::StreamKey;
use somov_core::{
    AudioProvider, ProviderError, ProviderId, Quality, QualityResult, ResolvedStream, SoMovError,
    TrackMatch, TrackQuery, UnixTimestamp,
};
use somov_matching::{MatchDecision, rank_candidates_ordered};

use crate::fallback::{ProviderFailure, allows_failover, failover_candidates, find_provider};
use crate::quality;
use crate::validation;

/// A match plus the identity query that produced it.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolveTarget {
    /// Match selected by the matching engine.
    pub track_match: TrackMatch,
    /// Original query used for identity verification.
    pub query: TrackQuery,
}

/// Resolve request.
pub struct ResolveRequest<'a> {
    /// Target match and identity query.
    pub target: &'a ResolveTarget,
    /// Requested quality preset.
    pub quality: Quality,
    /// Whether the resolver may use another provider.
    pub allow_failover: bool,
    /// Current time for delivery checks.
    pub now: UnixTimestamp,
    /// Minimum confidence for a fallback match.
    pub match_threshold: f32,
}

/// Successful resolve report.
#[derive(Debug, Clone)]
pub struct ResolveReport {
    /// Validated stream.
    pub stream: ResolvedStream,
    /// Honest quality result.
    pub quality: QualityResult,
    /// Failures encountered before/while resolving.
    pub failures: Vec<ProviderFailure>,
}

struct Attempt {
    stream: ResolvedStream,
    quality: QualityResult,
}

struct StreamCacheContext<'a> {
    cache: &'a StreamCache,
    ttl_seconds: u64,
}

/// Resolves a stream for a verified match.
pub async fn resolve_track(
    providers: &[&dyn AudioProvider],
    request: ResolveRequest<'_>,
) -> Result<ResolveReport, SoMovError> {
    resolve_inner(providers, request, None).await
}

/// Resolves with an expiry-aware stream cache.
///
/// A cached stream is returned only when it is still deliverable. Matching
/// identity comes from the supplied [`ResolveTarget`].
pub async fn resolve_track_cached(
    providers: &[&dyn AudioProvider],
    request: ResolveRequest<'_>,
    cache: &StreamCache,
    ttl_seconds: u64,
) -> Result<ResolveReport, SoMovError> {
    resolve_inner(
        providers,
        request,
        Some(StreamCacheContext { cache, ttl_seconds }),
    )
    .await
}

#[allow(clippy::too_many_lines)]
async fn resolve_inner(
    providers: &[&dyn AudioProvider],
    request: ResolveRequest<'_>,
    cache: Option<StreamCacheContext<'_>>,
) -> Result<ResolveReport, SoMovError> {
    if providers.is_empty() {
        return Err(SoMovError::InvalidQuery {
            detail: "resolver requires at least one provider".to_owned(),
        });
    }

    if let Some(context) = cache.as_ref() {
        let key = stream_key(
            request.target.track_match.provider,
            &request.target.track_match.provider_track_id,
            request.quality,
        );
        if let Some(stream) = context.cache.get(&key, request.now)
            && let Ok(quality) = quality::quality_result_for_stream(
                request.quality,
                &stream,
                request.target.track_match.confidence,
            )
        {
            return Ok(ResolveReport {
                stream,
                quality,
                failures: Vec::new(),
            });
        }
    }

    let primary_id = request.target.track_match.provider;
    let Some(primary) = find_provider(providers, primary_id) else {
        return Err(SoMovError::Provider(ProviderError::NotFound {
            provider: primary_id,
            detail: "matched provider is not configured".to_owned(),
        }));
    };

    let mut failures = Vec::new();
    match attempt(
        primary,
        &request.target.track_match.provider_track_id,
        request.target.track_match.confidence,
        &request,
        false,
    )
    .await
    {
        Ok(attempt) => {
            cache_stream(
                cache.as_ref(),
                &attempt.stream,
                request.quality,
                request.now,
            );
            return Ok(ResolveReport {
                stream: attempt.stream,
                quality: attempt.quality,
                failures,
            });
        }
        Err(error) => failures.push(ProviderFailure {
            provider: primary_id,
            error: error.clone(),
        }),
    }

    let primary_error = failures
        .first()
        .map_or(SoMovError::NoMatch, |failure| failure.error.clone());
    if !request.allow_failover || !allows_failover(&primary_error) {
        return Err(primary_error);
    }

    for provider in failover_candidates(providers, primary_id) {
        let provider_id = provider.id();
        let rows = match provider.search(&request.target.query).await {
            Ok(rows) => rows,
            Err(error) => {
                failures.push(ProviderFailure {
                    provider: provider_id,
                    error: SoMovError::Provider(error),
                });
                continue;
            }
        };
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|row| row.provider == provider_id && row.validate().is_ok())
            .collect();
        let ranked = rank_candidates_ordered(
            &request.target.query,
            &rows,
            request.match_threshold,
            &[provider_id],
        );
        let MatchDecision::Matched(fallback_match) = ranked.decision else {
            continue;
        };

        match attempt(
            provider,
            &fallback_match.provider_track_id,
            fallback_match.confidence,
            &request,
            true,
        )
        .await
        {
            Ok(attempt) => {
                cache_stream(
                    cache.as_ref(),
                    &attempt.stream,
                    request.quality,
                    request.now,
                );
                return Ok(ResolveReport {
                    stream: attempt.stream,
                    quality: attempt.quality,
                    failures,
                });
            }
            Err(error) => failures.push(ProviderFailure {
                provider: provider_id,
                error,
            }),
        }
    }

    Err(primary_error)
}

async fn attempt(
    provider: &dyn AudioProvider,
    track_id: &str,
    match_confidence: f32,
    request: &ResolveRequest<'_>,
    fallback: bool,
) -> Result<Attempt, SoMovError> {
    let mut stream = provider
        .resolve(track_id, request.quality)
        .await
        .map_err(SoMovError::Provider)?;
    stream.fallback = fallback;
    validation::validate_stream(&stream, provider.id(), track_id, request.now)?;
    let quality = quality::quality_result_for_stream(request.quality, &stream, match_confidence)?;
    Ok(Attempt { stream, quality })
}

fn stream_key(provider: ProviderId, track_id: &str, requested: Quality) -> StreamKey {
    StreamKey {
        provider,
        track_id: track_id.to_owned(),
        requested,
    }
}

fn cache_stream(
    context: Option<&StreamCacheContext<'_>>,
    stream: &ResolvedStream,
    requested: Quality,
    now: UnixTimestamp,
) {
    let Some(context) = context else {
        return;
    };
    let ttl_seconds = StreamCache::safe_ttl_seconds(stream, now, context.ttl_seconds);
    let key = stream_key(stream.provider, &stream.track_id, requested);
    context.cache.insert(key, stream.clone(), now, ttl_seconds);
}

/// Returns true when a resolved result is a fallback from another provider.
#[must_use]
pub fn is_fallback(stream: &ResolvedStream, primary: ProviderId) -> bool {
    stream.provider != primary
}
