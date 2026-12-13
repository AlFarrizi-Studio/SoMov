//! Bounded in-memory TTL caches for provider search, metadata, and streams.
//!
//! Cache entries are provider-level values, not matching decisions. A cached
//! search row is re-evaluated by the matching engine on every use, so threshold
//! or policy changes take effect immediately. Caches are in-memory only; errors
//! are never cached and signed stream values are never logged.

pub mod metadata_cache;
pub mod search_cache;
#[cfg(not(target_arch = "wasm32"))]
pub mod singleflight;
pub mod stream_cache;

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Mutex, MutexGuard};

use somov_core::UnixTimestamp;

pub use metadata_cache::{MetadataCache, MetadataKey};
pub use search_cache::{SearchCache, SearchKey};
pub use stream_cache::{StreamCache, StreamKey};

/// Default maximum entries per cache.
pub const DEFAULT_MAX_ENTRIES: usize = 256;

struct Entry<Value> {
    value: Value,
    expires_at: UnixTimestamp,
}

impl<Value> Entry<Value> {
    fn is_expired(&self, now: UnixTimestamp) -> bool {
        self.expires_at.is_expired_at(now)
    }
}

struct CacheState<Key, Value> {
    entries: HashMap<Key, Entry<Value>>,
    order: VecDeque<Key>,
}

impl<Key, Value> Default for CacheState<Key, Value> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }
}

pub(crate) struct TtlCache<Key, Value> {
    max_entries: usize,
    state: Mutex<CacheState<Key, Value>>,
}

impl<Key, Value> TtlCache<Key, Value>
where
    Key: Clone + Eq + Hash,
    Value: Clone,
{
    pub(crate) fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            state: Mutex::new(CacheState::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, CacheState<Key, Value>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn get(&self, key: &Key, now: UnixTimestamp) -> Option<Value> {
        let mut state = self.lock();
        let expired = state
            .entries
            .get(key)
            .is_some_and(|entry| entry.is_expired(now));
        if expired {
            state.entries.remove(key);
            return None;
        }
        state.entries.get(key).map(|entry| entry.value.clone())
    }

    pub(crate) fn insert(&self, key: Key, value: Value, now: UnixTimestamp, ttl_seconds: u64) {
        if ttl_seconds == 0 {
            return;
        }
        let Some(expires_at) = now.checked_add_secs(ttl_seconds) else {
            return;
        };
        let mut state = self.lock();
        if state.entries.len() >= self.max_entries && !state.entries.contains_key(&key) {
            while let Some(oldest) = state.order.pop_front() {
                if state.entries.remove(&oldest).is_some() {
                    break;
                }
            }
        }
        let is_new = state
            .entries
            .insert(key.clone(), Entry { value, expires_at })
            .is_none();
        if is_new {
            state.order.push_back(key);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub(crate) fn remove_expired(&self, now: UnixTimestamp) {
        let mut state = self.lock();
        state.entries.retain(|_, entry| !entry.is_expired(now));
    }
}
