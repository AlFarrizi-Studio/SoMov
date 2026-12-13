//! Search orchestration.
//!
//! Providers are called in caller priority order. Search is catalogue
//! discovery, so partial provider success returns a report with failures rather
//! than discarding usable rows. Matching and ambiguity decisions are delegated
//! to `somov-matching`.

use std::collections::HashMap;

use somov_cache::SearchCache;
use somov_cache::search_cache::SearchKey;
use somov_core::{
    AudioProvider, ProviderError, ProviderId, Quality, SoMovError, TrackCandidate, TrackQuery,
    UnixTimestamp,
};
use somov_matching::{
    CandidateDisposition, CandidateEvaluation, MatchDecision, normalize_text,
    rank_candidates_ordered,
};

use crate::fallback::ProviderFailure;

/// Search request.
pub struct SearchRequest<'a> {
    /// Query metadata.
    pub query: &'a TrackQuery,
    /// Requested quality (cache key / future host label; search is metadata-only).
    pub quality: Quality,
    /// Ordered provider list.
    pub providers: &'a [&'a dyn AudioProvider],
    /// Maximum rows requested from each provider.
    pub search_limit: usize,
    /// Minimum confidence for automatic selection.
    pub match_threshold: f32,
}

/// A candidate with its evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedCandidate {
    /// Provider row.
    pub candidate: TrackCandidate,
    /// Matching evaluation.
    pub evaluation: CandidateEvaluation,
}

/// Search report.
#[derive(Debug, Clone)]
pub struct SearchReport {
    /// Deterministic candidate list; rejected rows are omitted.
    pub ranked: Vec<RankedCandidate>,
    /// Automatic match decision.
    pub decision: MatchDecision,
    /// Partial provider failures.
    pub failures: Vec<ProviderFailure>,
}

struct CacheContext<'a> {
    cache: &'a SearchCache,
    now: UnixTimestamp,
    ttl_seconds: u64,
}

/// Searches providers and ranks the merged candidate set.
pub async fn search_tracks(request: SearchRequest<'_>) -> Result<SearchReport, SoMovError> {
    search_inner(request, None).await
}

/// Searches providers with provider-row caching.
///
/// Only successful provider rows are cached; matching and ambiguity decisions
/// are re-evaluated on every call.
pub async fn search_tracks_cached(
    request: SearchRequest<'_>,
    cache: &SearchCache,
    now: UnixTimestamp,
    ttl_seconds: u64,
) -> Result<SearchReport, SoMovError> {
    search_inner(
        request,
        Some(CacheContext {
            cache,
            now,
            ttl_seconds,
        }),
    )
    .await
}

async fn search_inner(
    request: SearchRequest<'_>,
    cache: Option<CacheContext<'_>>,
) -> Result<SearchReport, SoMovError> {
    if request.providers.is_empty() {
        return Err(SoMovError::InvalidQuery {
            detail: "resolver requires at least one provider".to_owned(),
        });
    }
    if request.search_limit == 0 {
        return Err(SoMovError::InvalidQuery {
            detail: "search_limit must be greater than zero".to_owned(),
        });
    }

    let mut candidates: Vec<TrackCandidate> = Vec::new();
    let mut failures = Vec::new();
    let mut successful_providers = 0_usize;
    let mut provider_order = Vec::with_capacity(request.providers.len());
    let query_key = cache
        .as_ref()
        .map(|_| canonical_query_key(request.query, request.quality));

    for provider in request.providers {
        let provider_id = provider.id();
        provider_order.push(provider_id);

        if let (Some(context), Some(query_key)) = (cache.as_ref(), query_key.as_ref()) {
            let key = SearchKey {
                provider: provider_id,
                query_key: query_key.clone(),
                limit: request.search_limit,
            };
            if let Some(rows) = context.cache.get(&key, context.now) {
                successful_providers += 1;
                push_rows(&mut candidates, provider_id, rows, request.search_limit);
                continue;
            }
        }

        match provider.search(request.query).await {
            Ok(rows) => {
                successful_providers += 1;
                let rows = valid_rows(provider_id, rows, request.search_limit);
                if let (Some(context), Some(query_key)) = (cache.as_ref(), query_key.as_ref()) {
                    let key = SearchKey {
                        provider: provider_id,
                        query_key: query_key.clone(),
                        limit: request.search_limit,
                    };
                    context
                        .cache
                        .insert(key, rows.clone(), context.now, context.ttl_seconds);
                }
                candidates.extend(rows);
            }
            Err(error) => failures.push(ProviderFailure {
                provider: provider_id,
                error: SoMovError::Provider(error),
            }),
        }
    }

    if successful_providers == 0 {
        if let Some(failure) = failures.into_iter().next() {
            return Err(failure.error);
        }
        return Err(SoMovError::InvalidQuery {
            detail: "resolver requires at least one provider".to_owned(),
        });
    }

    let candidates = merge_candidates(candidates);
    let ranked_candidates = rank_candidates_ordered(
        request.query,
        &candidates,
        request.match_threshold,
        &provider_order,
    );

    let mut by_identity: HashMap<(ProviderId, String), TrackCandidate> = HashMap::new();
    for candidate in candidates {
        by_identity.insert(
            (candidate.provider, candidate.provider_track_id.clone()),
            candidate,
        );
    }

    let ranked = ranked_candidates
        .ranked
        .into_iter()
        .filter(|evaluation| evaluation.disposition != CandidateDisposition::Rejected)
        .filter_map(|evaluation| {
            by_identity
                .get(&(evaluation.provider, evaluation.provider_track_id.clone()))
                .cloned()
                .map(|candidate| RankedCandidate {
                    candidate,
                    evaluation,
                })
        })
        .collect();

    Ok(SearchReport {
        ranked,
        decision: ranked_candidates.decision,
        failures,
    })
}

fn push_rows(
    candidates: &mut Vec<TrackCandidate>,
    provider: ProviderId,
    rows: Vec<TrackCandidate>,
    limit: usize,
) {
    candidates.extend(valid_rows(provider, rows, limit));
}

fn valid_rows(
    provider: ProviderId,
    rows: Vec<TrackCandidate>,
    limit: usize,
) -> Vec<TrackCandidate> {
    rows.into_iter()
        .filter(|row| row.provider == provider && row.validate().is_ok())
        .take(limit)
        .collect()
}

fn merge_candidates(candidates: Vec<TrackCandidate>) -> Vec<TrackCandidate> {
    let mut merged: Vec<TrackCandidate> = Vec::new();
    for candidate in candidates {
        let duplicate_id = merged.iter().any(|existing| {
            existing.provider == candidate.provider
                && existing.provider_track_id == candidate.provider_track_id
        });
        if duplicate_id {
            continue;
        }
        if let Some(candidate_isrc) = candidate.isrc.as_ref()
            && merged.iter().any(|existing| {
                existing
                    .isrc
                    .as_ref()
                    .is_some_and(|isrc| isrc == candidate_isrc)
            })
        {
            continue;
        }
        merged.push(candidate);
    }
    merged
}

fn canonical_query_key(query: &TrackQuery, quality: Quality) -> String {
    format!(
        "title={}|artist={}|album={}|duration={:?}|isrc={}|quality={}",
        normalize_text(&query.title),
        normalize_text(&query.artist),
        query
            .album
            .as_deref()
            .map(normalize_text)
            .unwrap_or_default(),
        query.duration_ms,
        query.isrc.as_ref().map_or("", |isrc| isrc.as_str()),
        quality.as_str()
    )
}

/// Converts a provider error to a search failure row.
#[must_use]
pub fn failure(provider: ProviderId, error: ProviderError) -> ProviderFailure {
    ProviderFailure {
        provider,
        error: SoMovError::Provider(error),
    }
}
