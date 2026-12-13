//! Expiry-aware signed stream URL cache.
//!
//! A cached stream is re-checked against its own `expires_at` on every read. A
//! dead URL is never returned. Values are never logged.

use somov_core::{ProviderId, Quality, ResolvedStream, UnixTimestamp};

use crate::{DEFAULT_MAX_ENTRIES, TtlCache};

/// Stream cache key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StreamKey {
    /// Provider serving the stream.
    pub provider: ProviderId,
    /// Provider track id.
    pub track_id: String,
    /// Requested quality preset.
    pub requested: Quality,
}

/// Bounded in-memory stream cache.
pub struct StreamCache {
    inner: TtlCache<StreamKey, ResolvedStream>,
}

impl StreamCache {
    /// Creates a cache with the given maximum entry count.
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: TtlCache::new(max_entries),
        }
    }

    /// Returns a stream that is neither cache-expired nor URL-expired.
    #[must_use]
    pub fn get(&self, key: &StreamKey, now: UnixTimestamp) -> Option<ResolvedStream> {
        let stream = self.inner.get(key, now)?;
        (!stream.is_expired_at(now)).then_some(stream)
    }

    /// Stores a stream; zero TTL disables the insert.
    pub fn insert(
        &self,
        key: StreamKey,
        stream: ResolvedStream,
        now: UnixTimestamp,
        ttl_seconds: u64,
    ) {
        self.inner.insert(key, stream, now, ttl_seconds);
    }

    /// Returns a TTL that never outlives the stream expiry.
    #[must_use]
    pub fn safe_ttl_seconds(
        stream: &ResolvedStream,
        now: UnixTimestamp,
        configured_ttl: u64,
    ) -> u64 {
        let Some(expires_at) = stream.expires_at else {
            return configured_ttl;
        };
        let remaining = expires_at.get().saturating_sub(now.get());
        u64::try_from(remaining.max(0))
            .unwrap_or(0)
            .min(configured_ttl)
    }

    /// Number of retained entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Returns true when no entry is retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drops expired cache entries.
    pub fn remove_expired(&self, now: UnixTimestamp) {
        self.inner.remove_expired(now);
    }
}

impl Default for StreamCache {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ENTRIES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use somov_core::{AudioRendition, ManifestType, SourceProvenance};

    fn stream(expires_at: Option<i64>) -> ResolvedStream {
        let rendition = AudioRendition::new(
            "flac",
            "flac",
            Some(16),
            Some(44_100),
            None,
            Some(2),
            false,
            SourceProvenance::Lossless,
        )
        .expect("rendition");
        let mut stream = ResolvedStream::new(
            ProviderId::Qobuz,
            "1",
            "https://cdn.example.com/audio",
            ManifestType::None,
            rendition,
        )
        .expect("stream");
        stream.expires_at = expires_at.map(|value| UnixTimestamp::new(value).expect("expiry"));
        stream
    }

    #[test]
    fn never_returns_expired_url_and_respects_safe_ttl() {
        let now = UnixTimestamp::new(1_000).expect("now");
        let key = StreamKey {
            provider: ProviderId::Qobuz,
            track_id: "1".to_owned(),
            requested: Quality::Best,
        };
        let cache = StreamCache::new(4);
        let stream = stream(Some(1_010));
        assert_eq!(StreamCache::safe_ttl_seconds(&stream, now, 60), 10);
        cache.insert(key.clone(), stream.clone(), now, 5);
        assert!(cache.get(&key, now).is_some());
        assert!(
            cache
                .get(&key, UnixTimestamp::new(1_004).expect("now"))
                .is_some()
        );
        assert!(
            cache
                .get(&key, UnixTimestamp::new(1_011).expect("now"))
                .is_none()
        );
    }
}
