//! Portable, explicitly ephemeral memory cache backend.

#![allow(clippy::unused_async_trait_impl)]

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use async_trait::async_trait;
use somov_core::{SharedClock, UnixTimestamp};

use crate::{CacheBackend, CacheError, CacheKey, CacheLimits};

#[derive(Debug, Clone)]
struct Entry {
    value: Vec<u8>,
    expires_at: UnixTimestamp,
    inserted_at: UnixTimestamp,
}

#[derive(Debug, Default)]
struct State {
    entries: HashMap<CacheKey, Entry>,
    total_bytes: u64,
}

/// Bounded in-process cache backend.
///
/// This backend is ephemeral and loses all entries on restart. It is the
/// portable fallback for runtimes without a durable cache path. Entries are
/// bounded by count and payload bytes; eviction is by earliest expiry, then
/// earliest insertion, then key digest.
pub struct MemoryCacheBackend {
    limits: CacheLimits,
    clock: SharedClock,
    state: Mutex<State>,
}

impl MemoryCacheBackend {
    /// Creates an empty memory backend using `clock` for expiry decisions.
    #[must_use]
    pub fn new(limits: CacheLimits, clock: SharedClock) -> Self {
        Self {
            limits,
            clock,
            state: Mutex::new(State::default()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn now(&self) -> Result<UnixTimestamp, CacheError> {
        self.clock.now().map_err(|_| CacheError::Unavailable)
    }

    fn get_inner(&self, key: &CacheKey) -> Result<Option<Vec<u8>>, CacheError> {
        let now = self.now()?;
        let mut state = self.lock();
        let expired = state
            .entries
            .get(key)
            .is_some_and(|entry| entry.expires_at.is_expired_at(now));
        if expired {
            if let Some(entry) = state.entries.remove(key) {
                state.total_bytes = state.total_bytes.saturating_sub(value_len(&entry.value));
            }
            return Ok(None);
        }
        Ok(state.entries.get(key).map(|entry| entry.value.clone()))
    }

    fn put_inner(
        &self,
        key: CacheKey,
        value: Vec<u8>,
        expires_at: UnixTimestamp,
    ) -> Result<(), CacheError> {
        let value_bytes = value_len(&value);
        if value_bytes > self.limits.max_bytes() {
            return Err(CacheError::ValueTooLarge);
        }
        let now = self.now()?;
        let mut state = self.lock();

        if let Some(previous) = state.entries.remove(&key) {
            state.total_bytes = state.total_bytes.saturating_sub(value_len(&previous.value));
        }
        if expires_at.is_expired_at(now) {
            return Ok(());
        }

        remove_expired(&mut state, now);
        evict_until_fits(
            &mut state,
            self.limits.max_entries(),
            self.limits.max_bytes(),
            value_bytes,
        );
        state.entries.insert(
            key,
            Entry {
                value,
                expires_at,
                inserted_at: now,
            },
        );
        state.total_bytes = state.total_bytes.saturating_add(value_bytes);
        Ok(())
    }

    #[allow(clippy::unnecessary_wraps)]
    fn remove_inner(&self, key: &CacheKey) -> Result<(), CacheError> {
        let mut state = self.lock();
        if let Some(entry) = state.entries.remove(key) {
            state.total_bytes = state.total_bytes.saturating_sub(value_len(&entry.value));
        }
        Ok(())
    }
}

impl fmt::Debug for MemoryCacheBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MemoryCacheBackend")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[async_trait]
impl CacheBackend for MemoryCacheBackend {
    async fn get(&self, key: &CacheKey) -> Result<Option<Vec<u8>>, CacheError> {
        self.get_inner(key)
    }

    async fn put(
        &self,
        key: CacheKey,
        value: Vec<u8>,
        expires_at: UnixTimestamp,
    ) -> Result<(), CacheError> {
        self.put_inner(key, value, expires_at)
    }

    async fn remove(&self, key: &CacheKey) -> Result<(), CacheError> {
        self.remove_inner(key)
    }
}

#[cfg(target_arch = "wasm32")]
#[async_trait(?Send)]
impl CacheBackend for MemoryCacheBackend {
    async fn get(&self, key: &CacheKey) -> Result<Option<Vec<u8>>, CacheError> {
        self.get_inner(key)
    }

    async fn put(
        &self,
        key: CacheKey,
        value: Vec<u8>,
        expires_at: UnixTimestamp,
    ) -> Result<(), CacheError> {
        self.put_inner(key, value, expires_at)
    }

    async fn remove(&self, key: &CacheKey) -> Result<(), CacheError> {
        self.remove_inner(key)
    }
}

fn value_len(value: &[u8]) -> u64 {
    u64::try_from(value.len()).unwrap_or(u64::MAX)
}

fn remove_expired(state: &mut State, now: UnixTimestamp) {
    let expired: Vec<CacheKey> = state
        .entries
        .iter()
        .filter(|(_, entry)| entry.expires_at.is_expired_at(now))
        .map(|(key, _)| *key)
        .collect();
    for key in expired {
        if let Some(entry) = state.entries.remove(&key) {
            state.total_bytes = state.total_bytes.saturating_sub(value_len(&entry.value));
        }
    }
}

fn evict_until_fits(state: &mut State, max_entries: usize, max_bytes: u64, incoming: u64) {
    while state.entries.len() >= max_entries
        || state.total_bytes.saturating_add(incoming) > max_bytes
    {
        let victim = state
            .entries
            .iter()
            .min_by_key(|(key, entry)| (entry.expires_at, entry.inserted_at, **key))
            .map(|(key, _)| *key);
        let Some(victim) = victim else {
            break;
        };
        if let Some(entry) = state.entries.remove(&victim) {
            state.total_bytes = state.total_bytes.saturating_sub(value_len(&entry.value));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use somov_core::{ManualClock, ProviderId};

    use super::*;
    use crate::CacheNamespace;

    fn key(canonical: &str) -> CacheKey {
        CacheKey::new(ProviderId::Qobuz, CacheNamespace::Search, canonical, 1)
    }

    fn timestamp(seconds: i64) -> UnixTimestamp {
        UnixTimestamp::new(seconds).expect("timestamp")
    }

    fn backend(max_entries: usize, max_bytes: u64) -> (Arc<ManualClock>, MemoryCacheBackend) {
        let clock = Arc::new(ManualClock::new(1_000));
        let limits = CacheLimits::new(max_entries, max_bytes).expect("limits");
        let backend = MemoryCacheBackend::new(limits, clock.clone());
        (clock, backend)
    }

    #[tokio::test]
    async fn round_trip_expiry_and_remove() {
        let (clock, backend) = backend(4, 1_024);
        let key = key("query");
        assert_eq!(backend.get(&key).await.expect("get"), None);

        backend
            .put(key, b"payload".to_vec(), timestamp(1_010))
            .await
            .expect("put");
        assert_eq!(
            backend.get(&key).await.expect("get"),
            Some(b"payload".to_vec())
        );

        clock.set(1_010);
        assert_eq!(backend.get(&key).await.expect("expired"), None);
        assert_eq!(backend.lock().entries.len(), 0);

        backend
            .put(key, b"again".to_vec(), timestamp(1_100))
            .await
            .expect("put");
        backend.remove(&key).await.expect("remove");
        assert_eq!(backend.get(&key).await.expect("get"), None);
        backend.remove(&key).await.expect("idempotent remove");
    }

    #[tokio::test]
    async fn expired_put_removes_previous_value() {
        let (clock, backend) = backend(4, 1_024);
        let key = key("query");
        backend
            .put(key, b"old".to_vec(), timestamp(1_050))
            .await
            .expect("put");
        clock.set(1_060);
        backend
            .put(key, b"new".to_vec(), timestamp(1_060))
            .await
            .expect("expired put");
        assert_eq!(backend.get(&key).await.expect("get"), None);
        assert_eq!(backend.lock().entries.len(), 0);
    }

    #[tokio::test]
    async fn evicts_earliest_expiry_then_oldest_insertion() {
        let (clock, backend) = backend(2, 1_024);
        backend
            .put(key("first"), b"1".to_vec(), timestamp(1_030))
            .await
            .expect("first");
        clock.set(1_001);
        backend
            .put(key("second"), b"2".to_vec(), timestamp(1_020))
            .await
            .expect("second");
        clock.set(1_002);
        backend
            .put(key("third"), b"3".to_vec(), timestamp(1_040))
            .await
            .expect("third");

        assert_eq!(backend.get(&key("second")).await.expect("get"), None);
        assert_eq!(
            backend.get(&key("first")).await.expect("get"),
            Some(b"1".to_vec())
        );
        assert_eq!(
            backend.get(&key("third")).await.expect("get"),
            Some(b"3".to_vec())
        );
        assert_eq!(backend.lock().entries.len(), 2);
    }

    #[tokio::test]
    async fn enforces_byte_bound_and_rejects_oversized_values() {
        let (_, backend) = backend(8, 10);
        backend
            .put(key("first"), vec![1; 6], timestamp(1_100))
            .await
            .expect("first");
        backend
            .put(key("second"), vec![2; 6], timestamp(1_100))
            .await
            .expect("second");
        assert_eq!(backend.get(&key("first")).await.expect("get"), None);
        assert_eq!(
            backend.get(&key("second")).await.expect("get"),
            Some(vec![2; 6])
        );
        assert_eq!(backend.lock().total_bytes, 6);

        assert_eq!(
            backend
                .put(key("large"), vec![0; 11], timestamp(1_100))
                .await
                .expect_err("too large"),
            CacheError::ValueTooLarge
        );
        assert_eq!(backend.lock().entries.len(), 1);
    }

    #[tokio::test]
    async fn clock_failure_is_a_sanitized_unavailable_error() {
        let (clock, backend) = backend(4, 1_024);
        clock.fail_with(somov_core::ClockError::Unavailable);
        assert_eq!(
            backend.get(&key("query")).await.expect_err("clock"),
            CacheError::Unavailable
        );
    }
}
