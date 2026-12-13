//! Sanitized cache failures.
//!
//! Variants carry no paths, keys, values, or operating-system error text. A
//! caller may safely degrade any error to a provider call.

use thiserror::Error;

/// Cache storage failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CacheError {
    /// The backend cannot be used in this environment or failed to read/write.
    #[error("cache storage is unavailable")]
    Unavailable,
    /// The cache path or record is not accessible with the current permissions.
    #[error("cache permission denied")]
    Permission,
    /// The value is larger than the configured cache byte bound.
    #[error("cache value exceeds the configured bound")]
    ValueTooLarge,
    /// Limits, TTL, or backend path configuration is invalid.
    #[error("cache configuration is invalid")]
    InvalidConfiguration,
}
