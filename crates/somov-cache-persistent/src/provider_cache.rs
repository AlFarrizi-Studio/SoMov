//! Provider-level persistent cache adapter (M7.4).
//!
//! Search rows and validated metadata are cached; final matching decisions and
//! signed stream URLs are never persisted. Every cache hit is re-evaluated by
//! the current M4 matching policy.

use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use somov_cache::singleflight::SingleFlight;
use somov_core::{
    AudioProvider, ProviderCapabilities, ProviderError, ProviderHealth, Quality, ResolvedStream,
    TrackCandidate, TrackQuery, UnixTimestamp,
};

use crate::{CacheBackend, CacheKey, CacheNamespace};

/// Payload schema version bound into persistent keys.
pub const PROVIDER_CACHE_PAYLOAD_VERSION: u16 = 1;

/// Shared persistent provider cache state.
pub struct ProviderCache {
    backend: Arc<dyn CacheBackend>,
    flights: SingleFlight<String, Option<Vec<u8>>, ProviderError>,
    stream_flights: SingleFlight<String, ResolvedStream, ProviderError>,
    ttl_seconds: u64,
    max_payload_bytes: usize,
}

impl ProviderCache {
    /// Creates a cache with a bounded TTL, in-flight table, and payload size.
    #[must_use]
    pub fn new(
        backend: Arc<dyn CacheBackend>,
        ttl_seconds: u64,
        max_in_flight: usize,
        max_payload_bytes: usize,
    ) -> Self {
        Self {
            backend,
            flights: SingleFlight::new(max_in_flight),
            stream_flights: SingleFlight::new(max_in_flight),
            ttl_seconds: ttl_seconds.max(1),
            max_payload_bytes: max_payload_bytes.max(1),
        }
    }

    /// Returns the backend for runtime configuration/testing.
    #[must_use]
    pub fn backend(&self) -> &Arc<dyn CacheBackend> {
        &self.backend
    }

    /// Returns the configured TTL in seconds.
    #[must_use]
    pub const fn ttl_seconds(&self) -> u64 {
        self.ttl_seconds
    }

    async fn load<F, Fut>(
        &self,
        key: CacheKey,
        now: UnixTimestamp,
        load: F,
    ) -> Result<Option<Vec<u8>>, ProviderError>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<Vec<u8>, ProviderError>> + Send,
    {
        if let Ok(Some(value)) = self.backend.get(&key).await {
            return Ok(Some(value));
        }
        let backend = Arc::clone(&self.backend);
        let flight_key = key_token(&key);
        let expires_at = UnixTimestamp::new(
            now.get()
                .saturating_add(i64::try_from(self.ttl_seconds).unwrap_or(i64::MAX)),
        )
        .unwrap_or(now);
        let max_payload_bytes = self.max_payload_bytes;
        self.flights
            .run(flight_key, || async move {
                if let Ok(Some(value)) = backend.get(&key).await {
                    return Ok(Some(value));
                }
                let value = load().await?;
                if value.len() <= max_payload_bytes {
                    let _ = backend.put(key, value.clone(), expires_at).await;
                }
                Ok(Some(value))
            })
            .await
    }
}

/// Borrowed provider decorator that caches search rows and metadata.
pub struct CachedProvider<'a> {
    inner: &'a dyn AudioProvider,
    cache: &'a ProviderCache,
    now: UnixTimestamp,
}

impl<'a> CachedProvider<'a> {
    /// Wraps one provider with persistent search/metadata caching.
    #[must_use]
    pub const fn new(
        inner: &'a dyn AudioProvider,
        cache: &'a ProviderCache,
        now: UnixTimestamp,
    ) -> Self {
        Self { inner, cache, now }
    }

    fn search_key(&self, query: &TrackQuery) -> Option<CacheKey> {
        let canonical = serde_json::to_string(query).ok()?;
        Some(CacheKey::new(
            self.inner.id(),
            CacheNamespace::Search,
            &canonical,
            PROVIDER_CACHE_PAYLOAD_VERSION,
        ))
    }

    fn metadata_key(&self, track_id: &str) -> CacheKey {
        CacheKey::new(
            self.inner.id(),
            CacheNamespace::Metadata,
            track_id,
            PROVIDER_CACHE_PAYLOAD_VERSION,
        )
    }
}

#[async_trait]
impl AudioProvider for CachedProvider<'_> {
    fn id(&self) -> somov_core::ProviderId {
        self.inner.id()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.inner.capabilities()
    }

    async fn health_check(&self) -> Result<ProviderHealth, ProviderError> {
        self.inner.health_check().await
    }

    async fn search(&self, query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError> {
        let Some(key) = self.search_key(query) else {
            return self.inner.search(query).await;
        };
        let inner = self.inner;
        let bytes = self
            .cache
            .load(key, self.now, || async move {
                let rows = inner.search(query).await?;
                serde_json::to_vec(&rows).map_err(|_| ProviderError::InvalidResponse {
                    provider: inner.id(),
                    detail: "provider rows could not be cached".to_owned(),
                })
            })
            .await?;
        let Some(bytes) = bytes else {
            return self.inner.search(query).await;
        };
        match serde_json::from_slice::<Vec<TrackCandidate>>(&bytes) {
            Ok(rows)
                if rows
                    .iter()
                    .all(|row| row.provider == self.inner.id() && row.validate().is_ok()) =>
            {
                Ok(rows)
            }
            _ => {
                let _ = self.cache.backend().remove(&key).await;
                self.inner.search(query).await
            }
        }
    }

    async fn get_metadata(&self, track_id: &str) -> Result<TrackCandidate, ProviderError> {
        let key = self.metadata_key(track_id);
        let inner = self.inner;
        let bytes = self
            .cache
            .load(key, self.now, || async move {
                let candidate = inner.get_metadata(track_id).await?;
                serde_json::to_vec(&candidate).map_err(|_| ProviderError::InvalidResponse {
                    provider: inner.id(),
                    detail: "provider metadata could not be cached".to_owned(),
                })
            })
            .await?;
        let Some(bytes) = bytes else {
            return self.inner.get_metadata(track_id).await;
        };
        match serde_json::from_slice::<TrackCandidate>(&bytes) {
            Ok(candidate)
                if candidate.provider == self.inner.id()
                    && candidate.provider_track_id == track_id
                    && candidate.validate().is_ok() =>
            {
                Ok(candidate)
            }
            _ => {
                let _ = self.cache.backend().remove(&key).await;
                self.inner.get_metadata(track_id).await
            }
        }
    }

    async fn resolve(
        &self,
        track_id: &str,
        quality: Quality,
    ) -> Result<ResolvedStream, ProviderError> {
        let key = format!("{}:{track_id}:{quality}", self.inner.id());
        let inner = self.inner;
        self.cache
            .stream_flights
            .run(
                key,
                || async move { inner.resolve(track_id, quality).await },
            )
            .await
    }

    async fn refresh_auth(&self) -> Result<(), ProviderError> {
        self.inner.refresh_auth().await
    }
}

fn key_token(key: &CacheKey) -> String {
    let mut value = String::with_capacity(64);
    for byte in key.digest() {
        use std::fmt::Write as _;
        let _ = write!(value, "{byte:02x}");
    }
    value
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use somov_core::{
        Capability, Isrc, ManualClock, ProviderCapabilities, ProviderError, ProviderId,
        ProviderStatus, SharedClock, TrackCandidate, TrackQuery, UnixTimestamp,
    };
    use somov_core::{ProviderHealth, Quality, ResolvedStream};

    use super::*;
    use crate::{CacheLimits, MemoryCacheBackend};

    struct FakeProvider {
        searches: AtomicUsize,
        metadata: AtomicUsize,
        resolves: AtomicUsize,
    }

    impl FakeProvider {
        fn new() -> Self {
            Self {
                searches: AtomicUsize::new(0),
                metadata: AtomicUsize::new(0),
                resolves: AtomicUsize::new(0),
            }
        }

        fn candidate(id: &str) -> TrackCandidate {
            TrackCandidate {
                provider: ProviderId::Qobuz,
                provider_track_id: id.to_owned(),
                title: "Worker Track".to_owned(),
                artist: "Worker Artist".to_owned(),
                album: Some("Worker Album".to_owned()),
                duration_ms: Some(180_000),
                isrc: Isrc::parse("USABC2600042").ok(),
                artwork_url: None,
                hires_available: None,
            }
        }
    }

    #[async_trait]
    impl AudioProvider for FakeProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Qobuz
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities::none()
        }

        async fn health_check(&self) -> Result<ProviderHealth, ProviderError> {
            Ok(ProviderHealth {
                status: ProviderStatus::Available,
                checked_at: None,
                latency_ms: None,
                message: None,
            })
        }

        async fn search(&self, _query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError> {
            self.searches.fetch_add(1, Ordering::SeqCst);
            Ok(vec![Self::candidate("42")])
        }

        async fn get_metadata(&self, track_id: &str) -> Result<TrackCandidate, ProviderError> {
            self.metadata.fetch_add(1, Ordering::SeqCst);
            Ok(Self::candidate(track_id))
        }

        async fn resolve(
            &self,
            _track_id: &str,
            _quality: Quality,
        ) -> Result<ResolvedStream, ProviderError> {
            tokio::task::yield_now().await;
            self.resolves.fetch_add(1, Ordering::SeqCst);
            Err(ProviderError::UnsupportedCapability {
                provider: ProviderId::Qobuz,
                capability: Capability::FullPlayback,
            })
        }

        async fn refresh_auth(&self) -> Result<(), ProviderError> {
            Ok(())
        }
    }

    fn cache(clock: SharedClock) -> ProviderCache {
        ProviderCache::new(
            Arc::new(MemoryCacheBackend::new(CacheLimits::default(), clock)),
            60,
            8,
            512 * 1024,
        )
    }

    #[tokio::test]
    async fn search_rows_and_metadata_are_cached_and_concurrent_misses_coalesce() {
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let cache = cache(Arc::clone(&clock));
        let provider = FakeProvider::new();
        let now = UnixTimestamp::new(1_000).expect("now");
        let cached = CachedProvider::new(&provider, &cache, now);
        let query = TrackQuery::new(
            "Worker Track",
            "Worker Artist",
            Some("Worker Album".to_owned()),
            Some(180_000),
            Isrc::parse("USABC2600042").ok(),
        )
        .expect("query");

        let (first, second) = tokio::join!(cached.search(&query), cached.search(&query));
        assert_eq!(first.expect("first").len(), 1);
        assert_eq!(second.expect("second").len(), 1);
        assert_eq!(provider.searches.load(Ordering::SeqCst), 1);

        let third = cached.search(&query).await.expect("cached");
        assert_eq!(third.len(), 1);
        assert_eq!(provider.searches.load(Ordering::SeqCst), 1);

        let other = TrackQuery::new("Other", "Artist", None, None, None).expect("query");
        cached.search(&other).await.expect("other");
        assert_eq!(provider.searches.load(Ordering::SeqCst), 2);

        cached.get_metadata("42").await.expect("metadata");
        cached.get_metadata("42").await.expect("metadata cached");
        assert_eq!(provider.metadata.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cached_provider_delegates_stream_resolution_and_does_not_cache_urls() {
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let cache = cache(clock);
        let provider = FakeProvider::new();
        let now = UnixTimestamp::new(1_000).expect("now");
        let cached = CachedProvider::new(&provider, &cache, now);
        let (a, b) = tokio::join!(
            cached.resolve("42", Quality::High),
            cached.resolve("42", Quality::High)
        );
        assert!(a.is_err());
        assert!(b.is_err());
        assert_eq!(provider.resolves.load(Ordering::SeqCst), 1);
        assert!(cached.resolve("42", Quality::High).await.is_err());
        assert_eq!(provider.resolves.load(Ordering::SeqCst), 2);
    }
}
