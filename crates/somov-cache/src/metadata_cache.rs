//! Provider-scoped metadata cache.

use somov_core::{ProviderId, TrackCandidate, UnixTimestamp};

use crate::{DEFAULT_MAX_ENTRIES, TtlCache};

/// Metadata cache key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MetadataKey {
    /// Provider that produced the row.
    pub provider: ProviderId,
    /// Provider-specific track id.
    pub track_id: String,
}

/// Bounded in-memory metadata cache.
pub struct MetadataCache {
    inner: TtlCache<MetadataKey, TrackCandidate>,
}

impl MetadataCache {
    /// Creates a cache with the given maximum entry count.
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: TtlCache::new(max_entries),
        }
    }

    /// Returns a cached row that has not expired.
    #[must_use]
    pub fn get(&self, key: &MetadataKey, now: UnixTimestamp) -> Option<TrackCandidate> {
        self.inner.get(key, now)
    }

    /// Stores metadata; zero TTL disables the insert.
    pub fn insert(
        &self,
        key: MetadataKey,
        candidate: TrackCandidate,
        now: UnixTimestamp,
        ttl_seconds: u64,
    ) {
        self.inner.insert(key, candidate, now, ttl_seconds);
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

impl Default for MetadataCache {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_ENTRIES)
    }
}
