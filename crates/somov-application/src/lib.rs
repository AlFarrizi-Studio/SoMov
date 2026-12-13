//! Shared application orchestration for native and Worker adapters.
//!
//! This crate contains no HTTP client, Axum, filesystem, or environment
//! dependency. Adapters inject provider/auth handles and translate errors.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use somov_auth::{QobuzAuthManager, TidalAccountStatus, TidalAuthManager};
#[cfg(not(target_arch = "wasm32"))]
use somov_cache::StreamCache;
#[cfg(not(target_arch = "wasm32"))]
use somov_cache_persistent::{CachedProvider, ProviderCache};
use somov_core::{
    AudioProvider, AuthenticationState, Isrc, MAX_ID_LEN, ProviderCapabilities, ProviderError,
    ProviderId, Quality, SoMovError, TrackCandidate, TrackQuery, UnixTimestamp,
};
use somov_matching::{MatchDecision, rank_candidates};
use somov_providers::{QobuzProvider, TidalProvider};
use somov_resolver::{ResolveReport, ResolveRequest, ResolveTarget, SearchReport, SearchRequest};

/// Search parameters shared by native and Worker adapters.
#[derive(Debug, Clone, Deserialize)]
pub struct SearchParams {
    /// Required free-text query.
    pub q: String,
    /// Optional artist hint.
    #[serde(default)]
    pub artist: Option<String>,
    /// Optional album hint.
    #[serde(default)]
    pub album: Option<String>,
    /// Optional duration hint in milliseconds.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Optional ISRC.
    #[serde(default)]
    pub isrc: Option<String>,
    /// Optional provider selector (`qobuz`/`tidal`).
    #[serde(default)]
    pub provider: Option<String>,
}

/// Search response shared by native and Worker adapters.
#[derive(Debug, Serialize)]
pub struct SearchResponse {
    /// Selected provider.
    pub provider: ProviderId,
    /// Matching tracks.
    pub tracks: Vec<TrackCandidate>,
}

/// Provider status row shared by native and Worker adapters.
#[derive(Debug, Serialize)]
pub struct ProviderView {
    /// Provider id.
    pub id: ProviderId,
    /// Whether the adapter is configured.
    pub configured: bool,
    /// Capability report, when configured.
    pub capabilities: Option<ProviderCapabilities>,
    /// Authentication state.
    pub authentication: AuthenticationState,
    /// Tidal Client Credentials account status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<TidalAccountStatus>,
}

/// Readiness response shared by adapters.
#[derive(Debug, Serialize)]
pub struct ReadyView {
    /// Ready when at least one provider is configured.
    pub ready: bool,
    /// Per-provider configuration flags.
    pub providers: ReadyProviders,
}

/// Per-provider readiness flags.
#[derive(Debug, Serialize)]
pub struct ReadyProviders {
    /// Qobuz configured.
    pub qobuz: bool,
    /// Tidal configured.
    pub tidal: bool,
}

/// Application-level error with shared HTTP semantics.
#[derive(Debug)]
pub enum ApplicationError {
    /// Invalid request.
    BadRequest {
        /// Stable error code.
        code: &'static str,
        /// Sanitized message.
        message: String,
    },
    /// Requested resource/provider is absent.
    NotFound {
        /// Stable error code.
        code: &'static str,
        /// Sanitized message.
        message: String,
    },
    /// No provider is available.
    ServiceUnavailable {
        /// Stable error code.
        code: &'static str,
        /// Sanitized message.
        message: String,
    },
    /// Provider failure.
    Provider(ProviderError),
}

impl ApplicationError {
    /// HTTP status code shared by native and Worker adapters.
    #[must_use]
    pub fn status_code(&self) -> u16 {
        match self {
            Self::BadRequest { .. } => 400,
            Self::NotFound { .. } => 404,
            Self::ServiceUnavailable { .. } => 503,
            Self::Provider(error) => provider_error_status(error),
        }
    }

    /// Stable error code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::BadRequest { code, .. }
            | Self::NotFound { code, .. }
            | Self::ServiceUnavailable { code, .. } => code,
            Self::Provider(_) => "provider_error",
        }
    }

    /// Sanitized message.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::BadRequest { message, .. }
            | Self::NotFound { message, .. }
            | Self::ServiceUnavailable { message, .. } => message.clone(),
            Self::Provider(error) => error.to_string(),
        }
    }

    /// Retry-After seconds for rate limits.
    #[must_use]
    pub fn retry_after_seconds(&self) -> Option<u64> {
        match self {
            Self::Provider(ProviderError::RateLimited {
                retry_after_seconds,
                ..
            }) => Some(*retry_after_seconds),
            _ => None,
        }
    }
}

/// Shared provider-error status mapping.
#[must_use]
pub fn provider_error_status(error: &ProviderError) -> u16 {
    match error {
        ProviderError::AuthRequired { .. } | ProviderError::AuthExpired { .. } => 401,
        ProviderError::EntitlementRequired { .. }
        | ProviderError::GeoRestricted { .. }
        | ProviderError::UnsupportedCapability { .. } => 403,
        ProviderError::NotFound { .. } | ProviderError::PreviewOnly { .. } => 404,
        ProviderError::RateLimited { .. } => 429,
        ProviderError::Unavailable { .. } => 503,
        ProviderError::Configuration { .. }
        | ProviderError::InvalidResponse { .. }
        | ProviderError::ExpiredStream { .. } => 502,
    }
}

/// Provider/auth handles for one application instance.
#[derive(Clone)]
pub struct Application {
    qobuz: Option<Arc<QobuzProvider>>,
    tidal: Option<Arc<TidalProvider>>,
    qobuz_auth: Option<Arc<QobuzAuthManager>>,
    tidal_auth: Option<Arc<TidalAuthManager>>,
}

impl Application {
    /// Creates an application from optional injected handles.
    #[must_use]
    pub fn new(
        qobuz: Option<Arc<QobuzProvider>>,
        tidal: Option<Arc<TidalProvider>>,
        qobuz_auth: Option<Arc<QobuzAuthManager>>,
        tidal_auth: Option<Arc<TidalAuthManager>>,
    ) -> Self {
        Self {
            qobuz,
            tidal,
            qobuz_auth,
            tidal_auth,
        }
    }

    /// Returns true when at least one provider is configured.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.qobuz.is_some() || self.tidal.is_some()
    }

    /// Readiness view.
    #[must_use]
    pub fn ready_view(&self) -> ReadyView {
        ReadyView {
            ready: self.is_ready(),
            providers: ReadyProviders {
                qobuz: self.qobuz.is_some(),
                tidal: self.tidal.is_some(),
            },
        }
    }

    /// Provider status rows.
    pub async fn provider_views(&self) -> Result<Vec<ProviderView>, ApplicationError> {
        let qobuz_auth = match &self.qobuz_auth {
            Some(auth) => auth
                .authentication_state()
                .await
                .map_err(ApplicationError::Provider)?,
            None => AuthenticationState::NotConfigured,
        };
        let tidal_auth = match &self.tidal_auth {
            Some(auth) => auth
                .authentication_state()
                .await
                .map_err(ApplicationError::Provider)?,
            None => AuthenticationState::NotConfigured,
        };
        let tidal_account = match &self.tidal_auth {
            Some(auth) => Some(
                auth.account_status()
                    .await
                    .map_err(ApplicationError::Provider)?,
            ),
            None => None,
        };
        Ok(vec![
            ProviderView {
                id: ProviderId::Qobuz,
                configured: self.qobuz.is_some(),
                capabilities: self.qobuz.as_ref().map(|provider| provider.capabilities()),
                authentication: qobuz_auth,
                account: None,
            },
            ProviderView {
                id: ProviderId::Tidal,
                configured: self.tidal.is_some(),
                capabilities: self.tidal.as_ref().map(|provider| provider.capabilities()),
                authentication: tidal_auth,
                account: tidal_account,
            },
        ])
    }

    /// Resolves the selected provider for search parameters.
    pub fn selected_provider(&self, params: &SearchParams) -> Result<ProviderId, ApplicationError> {
        let requested = match params.provider.as_deref() {
            Some("qobuz") => Some(ProviderId::Qobuz),
            Some("tidal") => Some(ProviderId::Tidal),
            Some(_) => {
                return Err(ApplicationError::BadRequest {
                    code: "invalid_provider",
                    message: "provider must be qobuz or tidal".to_owned(),
                });
            }
            None => None,
        };
        match requested {
            Some(provider) => Ok(provider),
            None if self.qobuz.is_some() => Ok(ProviderId::Qobuz),
            None if self.tidal.is_some() => Ok(ProviderId::Tidal),
            None => Err(ApplicationError::ServiceUnavailable {
                code: "no_provider",
                message: "no provider is configured".to_owned(),
            }),
        }
    }

    /// Searches the selected or default provider.
    pub async fn search(&self, params: SearchParams) -> Result<SearchResponse, ApplicationError> {
        let selected = self.selected_provider(&params)?;
        let isrc = match params.isrc.as_deref() {
            Some(value) if !value.trim().is_empty() => Some(Isrc::parse(value).map_err(
                |error| ApplicationError::BadRequest {
                    code: "invalid_isrc",
                    message: error.to_string(),
                },
            )?),
            _ => None,
        };
        let query = TrackQuery::new(
            params.q,
            params.artist.unwrap_or_default(),
            params.album,
            params.duration_ms,
            isrc,
        )
        .map_err(|error| ApplicationError::BadRequest {
            code: "invalid_query",
            message: error.to_string(),
        })?;
        let tracks = match selected {
            ProviderId::Qobuz => match &self.qobuz {
                Some(provider) => provider
                    .search(&query)
                    .await
                    .map_err(ApplicationError::Provider)?,
                None => {
                    return Err(ApplicationError::NotFound {
                        code: "provider_not_configured",
                        message: "qobuz is not configured".to_owned(),
                    });
                }
            },
            ProviderId::Tidal => match &self.tidal {
                Some(provider) => provider
                    .search(&query)
                    .await
                    .map_err(ApplicationError::Provider)?,
                None => {
                    return Err(ApplicationError::NotFound {
                        code: "provider_not_configured",
                        message: "tidal is not configured".to_owned(),
                    });
                }
            },
        };
        Ok(SearchResponse {
            provider: selected,
            tracks,
        })
    }

    /// Returns track metadata for the requested provider/id.
    pub async fn track(&self, provider: &str, id: &str) -> Result<Value, ApplicationError> {
        match provider {
            "qobuz" => match &self.qobuz {
                Some(qobuz) => {
                    let track = qobuz
                        .get_track(id)
                        .await
                        .map_err(ApplicationError::Provider)?;
                    serde_json::to_value(track).map_err(|_| {
                        ApplicationError::Provider(ProviderError::InvalidResponse {
                            provider: ProviderId::Qobuz,
                            detail: "could not serialize track".to_owned(),
                        })
                    })
                }
                None => Err(ApplicationError::NotFound {
                    code: "provider_not_configured",
                    message: "qobuz is not configured".to_owned(),
                }),
            },
            "tidal" => match &self.tidal {
                Some(tidal) => {
                    let track = tidal
                        .get_catalogue_track(id)
                        .await
                        .map_err(ApplicationError::Provider)?;
                    serde_json::to_value(track).map_err(|_| {
                        ApplicationError::Provider(ProviderError::InvalidResponse {
                            provider: ProviderId::Tidal,
                            detail: "could not serialize track".to_owned(),
                        })
                    })
                }
                None => Err(ApplicationError::NotFound {
                    code: "provider_not_configured",
                    message: "tidal is not configured".to_owned(),
                }),
            },
            _ => Err(ApplicationError::BadRequest {
                code: "invalid_provider",
                message: "provider must be qobuz or tidal".to_owned(),
            }),
        }
    }

    /// Resolves a provider track id into a verified M4 resolve target.
    ///
    /// The provider metadata is validated, echoed against the request, and
    /// ranked by the existing M4 matching engine. Only a unique
    /// [`MatchDecision::Matched`] decision produces a target; no confidence is
    /// fabricated when metadata is missing or ambiguous.
    pub async fn resolve_target_by_id(
        &self,
        provider: &str,
        track_id: &str,
        match_threshold: f32,
    ) -> Result<ResolveTarget, ApplicationError> {
        let provider = parse_provider(provider)?;
        let track_id = validate_track_id(track_id)?;
        let provider_impl = self
            .provider(provider)
            .ok_or_else(|| ApplicationError::NotFound {
                code: "provider_not_configured",
                message: format!("{} is not configured", provider.as_str()),
            })?;
        resolve_target_from_provider(provider_impl, track_id, match_threshold).await
    }

    /// Resolves a target using cached metadata-by-ID.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn resolve_target_by_id_cached(
        &self,
        provider: &str,
        track_id: &str,
        match_threshold: f32,
        cache: &ProviderCache,
        now: UnixTimestamp,
    ) -> Result<ResolveTarget, ApplicationError> {
        let provider = parse_provider(provider)?;
        let track_id = validate_track_id(track_id)?;
        let provider_impl = self
            .provider(provider)
            .ok_or_else(|| ApplicationError::NotFound {
                code: "provider_not_configured",
                message: format!("{} is not configured", provider.as_str()),
            })?;
        let cached = CachedProvider::new(provider_impl, cache, now);
        resolve_target_from_provider(&cached, track_id, match_threshold).await
    }

    fn provider(&self, provider: ProviderId) -> Option<&dyn AudioProvider> {
        match provider {
            ProviderId::Qobuz => self
                .qobuz
                .as_deref()
                .map(|provider| provider as &dyn AudioProvider),
            ProviderId::Tidal => self
                .tidal
                .as_deref()
                .map(|provider| provider as &dyn AudioProvider),
        }
    }

    /// Returns the configured providers in resolver priority order.
    ///
    /// This is the integration boundary for M4 resolver hosts; no provider
    /// parsing or matching logic is duplicated by runtime adapters.
    #[must_use]
    pub fn resolver_providers(&self) -> Vec<&dyn AudioProvider> {
        let mut providers: Vec<&dyn AudioProvider> = Vec::new();
        if let Some(qobuz) = &self.qobuz {
            providers.push(qobuz.as_ref());
        }
        if let Some(tidal) = &self.tidal {
            providers.push(tidal.as_ref());
        }
        providers
    }

    /// Runs deterministic candidate search through the M4 resolver.
    pub async fn resolver_search(
        &self,
        query: &TrackQuery,
        quality: Quality,
        search_limit: usize,
        match_threshold: f32,
    ) -> Result<SearchReport, SoMovError> {
        let providers = self.resolver_providers();
        somov_resolver::search_tracks(SearchRequest {
            query,
            quality,
            providers: &providers,
            search_limit,
            match_threshold,
        })
        .await
    }

    /// Runs resolver search through persistent provider-row caches.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn resolver_search_persistent(
        &self,
        query: &TrackQuery,
        quality: Quality,
        search_limit: usize,
        match_threshold: f32,
        cache: &ProviderCache,
        now: UnixTimestamp,
    ) -> Result<SearchReport, SoMovError> {
        let providers = self.resolver_providers();
        let cached: Vec<CachedProvider<'_>> = providers
            .iter()
            .map(|provider| CachedProvider::new(*provider, cache, now))
            .collect();
        let cached_refs: Vec<&dyn AudioProvider> = cached
            .iter()
            .map(|provider| provider as &dyn AudioProvider)
            .collect();
        somov_resolver::search_tracks(SearchRequest {
            query,
            quality,
            providers: &cached_refs,
            search_limit,
            match_threshold,
        })
        .await
    }

    /// Resolves through persistent provider caches and the in-memory stream cache.
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub async fn resolver_resolve_persistent(
        &self,
        target: &ResolveTarget,
        quality: Quality,
        allow_failover: bool,
        now: UnixTimestamp,
        match_threshold: f32,
        cache: &ProviderCache,
        stream_cache: &StreamCache,
        stream_ttl_seconds: u64,
    ) -> Result<ResolveReport, SoMovError> {
        let providers = self.resolver_providers();
        let cached: Vec<CachedProvider<'_>> = providers
            .iter()
            .map(|provider| CachedProvider::new(*provider, cache, now))
            .collect();
        let cached_refs: Vec<&dyn AudioProvider> = cached
            .iter()
            .map(|provider| provider as &dyn AudioProvider)
            .collect();
        somov_resolver::resolve_track_cached(
            &cached_refs,
            ResolveRequest {
                target,
                quality,
                allow_failover,
                now,
                match_threshold,
            },
            stream_cache,
            stream_ttl_seconds,
        )
        .await
    }

    /// Resolves through the in-memory expiry-aware stream cache without a
    /// persistent provider cache.
    #[cfg(not(target_arch = "wasm32"))]
    #[allow(clippy::too_many_arguments)]
    pub async fn resolver_resolve_memory_cached(
        &self,
        target: &ResolveTarget,
        quality: Quality,
        allow_failover: bool,
        now: UnixTimestamp,
        match_threshold: f32,
        stream_cache: &StreamCache,
        stream_ttl_seconds: u64,
    ) -> Result<ResolveReport, SoMovError> {
        let providers = self.resolver_providers();
        somov_resolver::resolve_track_cached(
            &providers,
            ResolveRequest {
                target,
                quality,
                allow_failover,
                now,
                match_threshold,
            },
            stream_cache,
            stream_ttl_seconds,
        )
        .await
    }
    /// Resolves a verified match through the M4 resolver.
    pub async fn resolver_resolve(
        &self,
        target: &ResolveTarget,
        quality: Quality,
        allow_failover: bool,
        now: UnixTimestamp,
        match_threshold: f32,
    ) -> Result<ResolveReport, SoMovError> {
        let providers = self.resolver_providers();
        somov_resolver::resolve_track(
            &providers,
            ResolveRequest {
                target,
                quality,
                allow_failover,
                now,
                match_threshold,
            },
        )
        .await
    }
}

fn parse_provider(value: &str) -> Result<ProviderId, ApplicationError> {
    value.parse().map_err(|_| ApplicationError::BadRequest {
        code: "invalid_provider",
        message: "provider must be qobuz or tidal".to_owned(),
    })
}

fn validate_track_id(track_id: &str) -> Result<&str, ApplicationError> {
    let track_id = track_id.trim();
    if track_id.is_empty() {
        return Err(ApplicationError::BadRequest {
            code: "invalid_track_id",
            message: "track id must not be empty".to_owned(),
        });
    }
    if track_id.chars().count() > MAX_ID_LEN {
        return Err(ApplicationError::BadRequest {
            code: "invalid_track_id",
            message: format!("track id must be at most {MAX_ID_LEN} characters"),
        });
    }
    if !track_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~'))
    {
        return Err(ApplicationError::BadRequest {
            code: "invalid_track_id",
            message: "track id contains malformed characters".to_owned(),
        });
    }
    Ok(track_id)
}

async fn resolve_target_from_provider(
    provider: &dyn AudioProvider,
    track_id: &str,
    match_threshold: f32,
) -> Result<ResolveTarget, ApplicationError> {
    let candidate = provider
        .get_metadata(track_id)
        .await
        .map_err(ApplicationError::Provider)?;
    resolve_target_from_candidate(provider.id(), track_id, &candidate, match_threshold)
}

fn resolve_target_from_candidate(
    provider: ProviderId,
    track_id: &str,
    candidate: &TrackCandidate,
    match_threshold: f32,
) -> Result<ResolveTarget, ApplicationError> {
    if candidate.provider != provider || candidate.provider_track_id != track_id {
        return Err(invalid_metadata(
            provider,
            "provider metadata did not echo the requested track id",
        ));
    }
    candidate
        .validate()
        .map_err(|_| invalid_metadata(provider, "provider metadata failed validation"))?;
    let query = TrackQuery::new(
        candidate.title.clone(),
        candidate.artist.clone(),
        candidate.album.clone(),
        candidate.duration_ms,
        candidate.isrc.clone(),
    )
    .map_err(|_| invalid_metadata(provider, "provider metadata cannot form a bounded query"))?;
    resolve_target_from_query(query, std::slice::from_ref(candidate), match_threshold)
}

fn resolve_target_from_query(
    query: TrackQuery,
    candidates: &[TrackCandidate],
    match_threshold: f32,
) -> Result<ResolveTarget, ApplicationError> {
    match rank_candidates(&query, candidates, match_threshold).decision {
        MatchDecision::Matched(track_match) => Ok(ResolveTarget { track_match, query }),
        MatchDecision::NoMatch => Err(ApplicationError::NotFound {
            code: "no_match",
            message: "provider metadata does not identify a unique recording".to_owned(),
        }),
        MatchDecision::Ambiguous { candidates } => Err(ApplicationError::NotFound {
            code: "ambiguous_match",
            message: format!("provider metadata is ambiguous across {candidates} candidates"),
        }),
    }
}

fn invalid_metadata(provider: ProviderId, detail: &str) -> ApplicationError {
    ApplicationError::Provider(ProviderError::InvalidResponse {
        provider,
        detail: detail.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use somov_core::{Capability, MatchMethod, ProviderHealth, ResolvedStream};

    struct MockProvider {
        id: ProviderId,
        metadata: Result<TrackCandidate, ProviderError>,
    }

    impl MockProvider {
        fn new(id: ProviderId, metadata: Result<TrackCandidate, ProviderError>) -> Self {
            Self { id, metadata }
        }
    }

    #[async_trait::async_trait]
    impl AudioProvider for MockProvider {
        fn id(&self) -> ProviderId {
            self.id
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::none()
        }

        async fn health_check(&self) -> Result<ProviderHealth, ProviderError> {
            Ok(ProviderHealth::unknown())
        }

        async fn search(&self, _query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError> {
            Err(ProviderError::UnsupportedCapability {
                provider: self.id,
                capability: Capability::Search,
            })
        }

        async fn get_metadata(&self, _track_id: &str) -> Result<TrackCandidate, ProviderError> {
            self.metadata.clone()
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

    struct DefaultMetadataProvider;

    #[async_trait::async_trait]
    impl AudioProvider for DefaultMetadataProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Qobuz
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::none()
        }

        async fn health_check(&self) -> Result<ProviderHealth, ProviderError> {
            Ok(ProviderHealth::unknown())
        }

        async fn search(&self, _query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError> {
            Err(ProviderError::UnsupportedCapability {
                provider: self.id(),
                capability: Capability::Search,
            })
        }

        async fn resolve(
            &self,
            _track_id: &str,
            _quality: Quality,
        ) -> Result<ResolvedStream, ProviderError> {
            Err(ProviderError::UnsupportedCapability {
                provider: self.id(),
                capability: Capability::FullPlayback,
            })
        }

        async fn refresh_auth(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    fn candidate(provider: ProviderId, track_id: &str, isrc: Option<&str>) -> TrackCandidate {
        TrackCandidate {
            provider,
            provider_track_id: track_id.to_owned(),
            title: "Midnight Signal".to_owned(),
            artist: "Example Artist".to_owned(),
            album: Some("Night Drive".to_owned()),
            duration_ms: Some(242_000),
            isrc: isrc.map(|isrc| Isrc::parse(isrc).expect("valid isrc")),
            artwork_url: None,
            hires_available: None,
        }
    }

    #[tokio::test]
    async fn resolve_target_by_id_rejects_unknown_provider() {
        let app = Application::new(None, None, None, None);
        assert!(matches!(
            app.resolve_target_by_id("spotify", "123", 0.95).await,
            Err(ApplicationError::BadRequest {
                code: "invalid_provider",
                ..
            })
        ));
    }

    #[test]
    fn track_id_tilde_matches_the_shared_protocol_parser() {
        assert_eq!(validate_track_id("abc~def").expect("tilde id"), "abc~def");
    }

    #[tokio::test]
    async fn resolve_target_by_id_rejects_malformed_ids() {
        let app = Application::new(None, None, None, None);
        for track_id in [
            "", "   ", "abc:def", "bad id", "bad\tid", "bad/id", "bad?id", "bad#id", "bad%2fid",
        ] {
            assert!(
                matches!(
                    app.resolve_target_by_id("qobuz", track_id, 0.95).await,
                    Err(ApplicationError::BadRequest {
                        code: "invalid_track_id",
                        ..
                    })
                ),
                "accepted malformed id {track_id:?}"
            );
        }
        let oversized = "1".repeat(MAX_ID_LEN + 1);
        assert!(matches!(
            app.resolve_target_by_id("qobuz", &oversized, 0.95).await,
            Err(ApplicationError::BadRequest {
                code: "invalid_track_id",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn resolve_target_by_id_reports_unconfigured_provider() {
        let app = Application::new(None, None, None, None);
        assert!(matches!(
            app.resolve_target_by_id("qobuz", "123", 0.95).await,
            Err(ApplicationError::NotFound {
                code: "provider_not_configured",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn resolve_target_by_id_accepts_isrc_exact_metadata() {
        let provider = MockProvider::new(
            ProviderId::Qobuz,
            Ok(candidate(ProviderId::Qobuz, "123", Some("USABC2600001"))),
        );
        let target = resolve_target_from_provider(&provider, "123", 0.95)
            .await
            .expect("target");

        assert_eq!(target.track_match.provider, ProviderId::Qobuz);
        assert_eq!(target.track_match.provider_track_id, "123");
        assert_eq!(target.track_match.method, MatchMethod::IsrcExact);
        assert!((target.track_match.confidence - 1.0).abs() <= f32::EPSILON);
        assert!(target.track_match.isrc_verified);
        assert_eq!(target.query.title, "Midnight Signal");
        assert_eq!(target.query.artist, "Example Artist");
        assert_eq!(target.query.duration_ms, Some(242_000));
        assert_eq!(
            target.query.isrc.as_ref().map(Isrc::as_str),
            Some("USABC2600001")
        );
    }

    #[tokio::test]
    async fn resolve_target_by_id_accepts_metadata_exact_metadata() {
        let provider = MockProvider::new(
            ProviderId::Tidal,
            Ok(candidate(ProviderId::Tidal, "456", None)),
        );
        let target = resolve_target_from_provider(&provider, "456", 0.95)
            .await
            .expect("target");

        assert_eq!(target.track_match.provider, ProviderId::Tidal);
        assert_eq!(target.track_match.provider_track_id, "456");
        assert_eq!(target.track_match.method, MatchMethod::MetadataExact);
        assert!(target.track_match.confidence >= 0.95);
        assert!(!target.track_match.isrc_verified);
    }

    #[tokio::test]
    async fn resolve_target_by_id_rejects_insufficient_metadata() {
        let mut metadata = candidate(ProviderId::Qobuz, "123", None);
        metadata.artist.clear();
        metadata.duration_ms = None;
        let provider = MockProvider::new(ProviderId::Qobuz, Ok(metadata));

        assert!(matches!(
            resolve_target_from_provider(&provider, "123", 0.95).await,
            Err(ApplicationError::NotFound {
                code: "no_match",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn resolve_target_by_id_rejects_missing_metadata() {
        let provider = MockProvider::new(
            ProviderId::Qobuz,
            Err(ProviderError::NotFound {
                provider: ProviderId::Qobuz,
                detail: "no such track".to_owned(),
            }),
        );

        assert!(matches!(
            resolve_target_from_provider(&provider, "123", 0.95).await,
            Err(ApplicationError::Provider(ProviderError::NotFound {
                provider: ProviderId::Qobuz,
                ..
            }))
        ));
    }

    #[tokio::test]
    async fn resolve_target_by_id_rejects_invalid_metadata() {
        let mut metadata = candidate(ProviderId::Qobuz, "123", None);
        metadata.title.clear();
        let provider = MockProvider::new(ProviderId::Qobuz, Ok(metadata));

        assert!(matches!(
            resolve_target_from_provider(&provider, "123", 0.95).await,
            Err(ApplicationError::Provider(ProviderError::InvalidResponse {
                provider: ProviderId::Qobuz,
                ..
            }))
        ));
    }

    #[tokio::test]
    async fn resolve_target_by_id_rejects_id_echo_mismatch() {
        let provider = MockProvider::new(
            ProviderId::Qobuz,
            Ok(candidate(ProviderId::Qobuz, "999", Some("USABC2600001"))),
        );

        assert!(matches!(
            resolve_target_from_provider(&provider, "123", 0.95).await,
            Err(ApplicationError::Provider(ProviderError::InvalidResponse {
                provider: ProviderId::Qobuz,
                ..
            }))
        ));
    }

    #[tokio::test]
    async fn resolve_target_by_id_preserves_auth_and_geo_errors() {
        for (error, status) in [
            (
                ProviderError::AuthExpired {
                    provider: ProviderId::Qobuz,
                },
                401,
            ),
            (
                ProviderError::GeoRestricted {
                    provider: ProviderId::Tidal,
                },
                403,
            ),
        ] {
            let provider = MockProvider::new(error.provider(), Err(error));
            let error = resolve_target_from_provider(&provider, "123", 0.95)
                .await
                .expect_err("must propagate");
            assert_eq!(error.status_code(), status);
        }
    }

    #[tokio::test]
    async fn resolve_target_by_id_default_metadata_fails_closed() {
        let provider = DefaultMetadataProvider;
        assert!(matches!(
            resolve_target_from_provider(&provider, "123", 0.95).await,
            Err(ApplicationError::Provider(
                ProviderError::UnsupportedCapability {
                    provider: ProviderId::Qobuz,
                    capability: Capability::Search,
                }
            ))
        ));
    }

    #[test]
    fn conflicting_isrc_is_rejected() {
        let query = TrackQuery::new(
            "Midnight Signal",
            "Example Artist",
            None,
            Some(242_000),
            Some(Isrc::parse("USABC2600001").expect("isrc")),
        )
        .expect("query");
        let conflicting = candidate(ProviderId::Tidal, "456", Some("GBXYZ2600002"));

        assert!(matches!(
            resolve_target_from_query(query, &[conflicting], 0.95),
            Err(ApplicationError::NotFound {
                code: "no_match",
                ..
            })
        ));
    }

    #[test]
    fn same_recording_fallback_uses_the_preserved_query() {
        let target = resolve_target_from_query(
            TrackQuery::new(
                "Midnight Signal",
                "Example Artist",
                Some("Night Drive".to_owned()),
                Some(242_000),
                None,
            )
            .expect("query"),
            &[candidate(ProviderId::Qobuz, "123", None)],
            0.95,
        )
        .expect("target");
        let fallback = candidate(ProviderId::Tidal, "456", None);
        let ranked = rank_candidates(&target.query, &[fallback], 0.95);
        let MatchDecision::Matched(fallback_match) = ranked.decision else {
            panic!("same recording must match");
        };
        assert_eq!(fallback_match.provider, ProviderId::Tidal);
        assert_eq!(fallback_match.provider_track_id, "456");
        assert_eq!(fallback_match.method, MatchMethod::MetadataExact);
    }

    #[test]
    fn ambiguous_metadata_is_rejected() {
        let query = TrackQuery::new(
            "Midnight Signal",
            "Example Artist",
            None,
            Some(242_000),
            None,
        )
        .expect("query");
        let mut second = candidate(ProviderId::Qobuz, "124", None);
        second.duration_ms = Some(246_000);
        let candidates = [candidate(ProviderId::Qobuz, "123", None), second];
        assert!(matches!(
            resolve_target_from_query(query, &candidates, 0.95),
            Err(ApplicationError::NotFound {
                code: "ambiguous_match",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn resolver_facade_reports_missing_providers() {
        let app = Application::new(None, None, None, None);
        let query = TrackQuery::new("title", "artist", None, None, None).expect("query");
        assert!(matches!(
            app.resolver_search(&query, Quality::Best, 10, 0.95).await,
            Err(SoMovError::InvalidQuery { .. })
        ));
    }

    #[test]
    fn unconfigured_application_is_not_ready() {
        let app = Application::new(None, None, None, None);
        assert!(!app.is_ready());
        assert!(!app.ready_view().ready);
        let params = SearchParams {
            q: "query".to_owned(),
            artist: None,
            album: None,
            duration_ms: None,
            isrc: None,
            provider: None,
        };
        assert!(matches!(
            app.selected_provider(&params),
            Err(ApplicationError::ServiceUnavailable {
                code: "no_provider",
                ..
            })
        ));
    }

    #[test]
    fn provider_error_status_mapping_is_shared() {
        assert_eq!(
            provider_error_status(&ProviderError::AuthRequired {
                provider: ProviderId::Qobuz
            }),
            401
        );
        assert_eq!(
            provider_error_status(&ProviderError::RateLimited {
                provider: ProviderId::Tidal,
                retry_after_seconds: 7
            }),
            429
        );
        assert_eq!(
            provider_error_status(&ProviderError::Unavailable {
                provider: ProviderId::Qobuz,
                detail: "down".to_owned()
            }),
            503
        );
    }
}
