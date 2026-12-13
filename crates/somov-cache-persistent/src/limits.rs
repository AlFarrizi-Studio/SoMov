//! Cache bounds.
//!
//! Both backends enforce an entry-count and payload-byte bound. Eviction is
//! deterministic: earliest expiry first, then earliest insertion, then digest.

use crate::CacheError;

/// Default maximum entries per backend.
pub const DEFAULT_MAX_ENTRIES: usize = 256;
/// Largest accepted entry-count bound.
pub const MAX_MAX_ENTRIES: usize = 4_096;
/// Default maximum total payload bytes per backend (8 MiB).
pub const DEFAULT_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Largest accepted total payload-byte bound (64 MiB).
pub const MAX_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Default provider-cache TTL used by the application configuration.
pub const DEFAULT_TTL_SECONDS: u64 = 300;

/// Validated cache bounds.
///
/// `max_bytes` counts payload bytes, not JSON/base64 envelope overhead. File
/// records add a bounded per-record envelope, so on-disk usage remains bounded
/// by roughly `4/3 * max_bytes` plus a small constant per entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheLimits {
    max_entries: usize,
    max_bytes: u64,
}

impl CacheLimits {
    /// Validates and creates cache bounds.
    ///
    /// Rejects zero values and values above the crate maximums.
    pub fn new(max_entries: usize, max_bytes: u64) -> Result<Self, CacheError> {
        if max_entries == 0 || max_entries > MAX_MAX_ENTRIES {
            return Err(CacheError::InvalidConfiguration);
        }
        if max_bytes == 0 || max_bytes > MAX_MAX_BYTES {
            return Err(CacheError::InvalidConfiguration);
        }
        Ok(Self {
            max_entries,
            max_bytes,
        })
    }

    /// Maximum number of retained entries.
    #[must_use]
    pub const fn max_entries(self) -> usize {
        self.max_entries
    }

    /// Maximum total payload bytes across retained entries.
    #[must_use]
    pub const fn max_bytes(self) -> u64 {
        self.max_bytes
    }
}

impl Default for CacheLimits {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_within_bounds() {
        let limits = CacheLimits::default();
        assert_eq!(limits.max_entries(), DEFAULT_MAX_ENTRIES);
        assert_eq!(limits.max_bytes(), DEFAULT_MAX_BYTES);
    }

    #[test]
    fn invalid_bounds_are_rejected() {
        assert_eq!(
            CacheLimits::new(0, 1).expect_err("zero entries"),
            CacheError::InvalidConfiguration
        );
        assert_eq!(
            CacheLimits::new(1, 0).expect_err("zero bytes"),
            CacheError::InvalidConfiguration
        );
        assert_eq!(
            CacheLimits::new(MAX_MAX_ENTRIES + 1, 1).expect_err("too many entries"),
            CacheError::InvalidConfiguration
        );
        assert_eq!(
            CacheLimits::new(1, MAX_MAX_BYTES + 1).expect_err("too many bytes"),
            CacheError::InvalidConfiguration
        );
    }

    #[test]
    fn maximum_bounds_are_accepted() {
        let limits = CacheLimits::new(MAX_MAX_ENTRIES, MAX_MAX_BYTES).expect("bounds");
        assert_eq!(limits.max_entries(), MAX_MAX_ENTRIES);
        assert_eq!(limits.max_bytes(), MAX_MAX_BYTES);
    }
}
