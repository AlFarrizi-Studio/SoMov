//! Persistent provider-cache boundary and backends (M7.2).
//!
//! `CacheBackend` is the portable async contract used by the provider cache
//! adapter. The in-memory backend is available on every target. The native file
//! backend is compiled only for non-WASM targets; WASM/serverless builds use the
//! memory backend or disable caching.
//!
//! # Safety boundaries
//!
//! Only raw provider search rows and validated provider metadata may be stored.
//! Final matching decisions, API keys, provider access/refresh tokens, JWTs,
//! proofs, authorization headers, private keys, user credentials, and signed
//! stream URLs must never be passed to this crate. In particular, signed stream
//! delivery URLs are **not** persisted: stream caching remains the memory-only,
//! expiry-aware `somov_cache::StreamCache`.
//!
//! Keys are deterministic SHA-256 hashes of provider, namespace, canonical
//! query/metadata identity, and payload version. The file backend therefore
//! never uses caller-controlled text as a path component. Corrupt, expired, or
//! unsupported-version records are cache misses, never panics. Storage errors
//! are sanitized and contain no paths or operating-system text.

#[cfg(not(target_arch = "wasm32"))]
mod envelope;
mod error;
#[cfg(not(target_arch = "wasm32"))]
mod file;
mod key;
mod limits;
mod memory;

pub use error::CacheError;
#[cfg(not(target_arch = "wasm32"))]
pub use file::FileCacheBackend;
pub use key::{CacheKey, CacheNamespace};
pub use limits::{
    CacheLimits, DEFAULT_MAX_BYTES, DEFAULT_MAX_ENTRIES, DEFAULT_TTL_SECONDS, MAX_MAX_BYTES,
    MAX_MAX_ENTRIES,
};
pub use memory::MemoryCacheBackend;
#[cfg(not(target_arch = "wasm32"))]
mod provider_cache;
#[cfg(not(target_arch = "wasm32"))]
pub use provider_cache::{CachedProvider, ProviderCache};

use async_trait::async_trait;
use somov_core::UnixTimestamp;

/// Async, provider-agnostic cache boundary.
///
/// `get` returns `None` for missing, expired, corrupt, or unsupported records.
/// Implementations must never expose credentials or signed stream URLs.
#[cfg(not(target_arch = "wasm32"))]
#[async_trait]
pub trait CacheBackend: Send + Sync {
    /// Returns the unexpired payload for `key`, or `None` on a miss.
    async fn get(&self, key: &CacheKey) -> Result<Option<Vec<u8>>, CacheError>;

    /// Stores `value` under `key` until `expires_at`.
    ///
    /// An expiry at or before the clock's current time is a no-op that removes
    /// any existing entry.
    async fn put(
        &self,
        key: CacheKey,
        value: Vec<u8>,
        expires_at: UnixTimestamp,
    ) -> Result<(), CacheError>;

    /// Removes `key`. Removing a missing key succeeds.
    async fn remove(&self, key: &CacheKey) -> Result<(), CacheError>;
}

/// Async cache boundary for single-threaded WASM runtimes.
#[cfg(target_arch = "wasm32")]
#[async_trait(?Send)]
pub trait CacheBackend {
    /// Returns the unexpired payload for `key`, or `None` on a miss.
    async fn get(&self, key: &CacheKey) -> Result<Option<Vec<u8>>, CacheError>;

    /// Stores `value` under `key` until `expires_at`.
    ///
    /// An expiry at or before the clock's current time is a no-op that removes
    /// any existing entry.
    async fn put(
        &self,
        key: CacheKey,
        value: Vec<u8>,
        expires_at: UnixTimestamp,
    ) -> Result<(), CacheError>;

    /// Removes `key`. Removing a missing key succeeds.
    async fn remove(&self, key: &CacheKey) -> Result<(), CacheError>;
}
