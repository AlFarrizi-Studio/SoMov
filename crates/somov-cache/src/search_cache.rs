//! Provider search-row cache.
//!
//! The key is provider + canonical query + limit. Values are raw candidate rows;
//! matching is deliberately re-run on every cache hit.

use somov_core::{ProviderId, TrackCandidate, UnixTimestamp};

use crate::{DEFAULT_MAX_ENTRIES, TtlCache};

/// Search cache key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SearchKey {
    /// Provider that produced the rows.
    pub provider: ProviderId,
    /// Caller-built canonical query key.
    pub query_key: String,
    /// Requested row limit.
    pub limit: usize,
}

/// Bounded in-memory search cache.
pub struct SearchCache {
    inner: TtlCache<SearchKey, Vec<TrackCandidate>>,
}

impl SearchCache {
    /// Creates a cache with the given maximum entry count.
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: TtlCache::new(max_entries),
        }
    }

    /// Returns cached search rows that have not expired.
    #[must_use]
    pub fn get(&self, key: &SearchKey, now: UnixTimestamp) -> Option<Vec<TrackCandidate>> {
        self.inner.get(key, now)
    }

    /// Stores search rows; zero TTL disables the insert.
    pub fn insert(
        &self,
        key: SearchKey,
        rows: Vec<TrackCandidate>,
        now: UnixTimestamp,
        ttl_seconds: u64,
    ) {
        self.inner.insert(key, rows, now, ttl_seconds);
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

    /// Drops expired entries.
    pub fn remove_expired(&self, now: UnixTimestamp) {
        self.inner.remove_expired(now);
    }
}

impl Default for SearchCache {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ENTRIES)
    }
}

#[cfg(test)]
mod tests {
    use somov_core::TrackCandidate;

    use super::*;

    fn candidate() -> TrackCandidate {
        TrackCandidate {
            provider: ProviderId::Qobuz,
            provider_track_id: "1".to_owned(),
            title: "Song".to_owned(),
            artist: "Artist".to_owned(),
            album: None,
            duration_ms: Some(240_000),
            isrc: None,
            artwork_url: None,
            hires_available: None,
        }
    }

    fn key() -> SearchKey {
        SearchKey {
            provider: ProviderId::Qobuz,
            query_key: "artist song".to_owned(),
            limit: 10,
        }
    }

    #[test]
    fn caches_until_expiry_and_drops_errors_by_omission() {
        let cache = SearchCache::new(4);
        let now = UnixTimestamp::new(1_000).expect("now");
        cache.insert(key(), vec![candidate()], now, 10);
        assert_eq!(cache.get(&key(), now).map(|rows| rows.len()), Some(1));
        assert!(
            cache
                .get(&key(), UnixTimestamp::new(1_010).expect("now"))
                .is_none()
        );
        assert!(cache.is_empty());
    }

    #[test]
    fn zero_ttl_does_not_cache_and_bound_is_respected() {
        let cache = SearchCache::new(1);
        let now = UnixTimestamp::new(1_000).expect("now");
        cache.insert(key(), vec![candidate()], now, 0);
        assert!(cache.is_empty());

        cache.insert(key(), vec![candidate()], now, 10);
        cache.insert(
            SearchKey {
                provider: ProviderId::Tidal,
                query_key: "other".to_owned(),
                limit: 5,
            },
            vec![candidate()],
            now,
            10,
        );
        assert_eq!(cache.len(), 1);
    }
}
