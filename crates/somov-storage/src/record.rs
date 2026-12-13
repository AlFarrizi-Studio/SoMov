//! Versioned storage records and conditional-write conditions.

use std::fmt;

use zeroize::Zeroizing;

/// Monotonic record revision assigned by a storage backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordRevision(u64);

impl RecordRevision {
    /// Creates a non-zero revision.
    #[must_use]
    pub const fn new(value: u64) -> Option<Self> {
        if value == 0 { None } else { Some(Self(value)) }
    }

    /// Returns the raw revision.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Returns the next revision, or `None` on overflow.
    #[must_use]
    pub const fn next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(value) => Self::new(value),
            None => None,
        }
    }
}

/// A record returned by a token store.
pub struct StoredRecord {
    /// Backend revision.
    pub revision: RecordRevision,
    /// Opaque payload. For an encrypted store this is an authenticated
    /// envelope; for a memory/test store it is the caller-provided bytes.
    pub payload: Zeroizing<Vec<u8>>,
    /// True when the backend returned a legacy plaintext payload that must be
    /// migrated by the typed authentication layer.
    pub legacy_plaintext: bool,
}

impl fmt::Debug for StoredRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredRecord")
            .field("revision", &self.revision)
            .field(
                "payload",
                &format!("[{} byte(s) redacted]", self.payload.len()),
            )
            .field("legacy_plaintext", &self.legacy_plaintext)
            .finish()
    }
}

/// Conditional write semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteCondition {
    /// Create only when no record exists.
    InsertOnly,
    /// Replace only when the current revision matches.
    ReplaceIfRevision(RecordRevision),
    /// Replace regardless of the current revision.
    ///
    /// Callers should use this only where the backend provides a stronger
    /// single-writer guarantee.
    Unconditional,
}

impl WriteCondition {
    /// Revision hint bound into an encrypted envelope's associated data.
    #[must_use]
    pub const fn revision_hint(self) -> u64 {
        match self {
            Self::InsertOnly | Self::Unconditional => 0,
            Self::ReplaceIfRevision(revision) => revision.get(),
        }
    }
}

/// Conditional delete semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteCondition {
    /// Delete regardless of revision.
    Any,
    /// Delete only when the current revision matches.
    IfRevision(RecordRevision),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_rejects_zero_and_detects_overflow() {
        assert!(RecordRevision::new(0).is_none());
        assert_eq!(RecordRevision::new(1).expect("one").get(), 1);
        assert_eq!(
            RecordRevision::new(1)
                .expect("one")
                .next()
                .expect("two")
                .get(),
            2
        );
        assert_eq!(RecordRevision::new(u64::MAX).expect("max").next(), None);
    }

    #[test]
    fn record_debug_redacts_payload() {
        let record = StoredRecord {
            revision: RecordRevision::new(3).expect("revision"),
            payload: Zeroizing::new(b"secret-payload".to_vec()),
            legacy_plaintext: false,
        };
        let debug = format!("{record:?}");
        assert!(!debug.contains("secret-payload"));
        assert!(debug.contains("redacted"));
    }
}
