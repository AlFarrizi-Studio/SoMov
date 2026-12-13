//! Sanitized storage errors.

use thiserror::Error;

use crate::record::RecordRevision;

/// Failure from a token storage backend or encryption layer.
///
/// Variants never carry token values, plaintext, ciphertext, or key material.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StorageError {
    /// The backend is temporarily unavailable.
    #[error("token storage is unavailable")]
    Unavailable,
    /// Backend I/O failed.
    #[error("token storage I/O failed")]
    Io,
    /// The backend denied access.
    #[error("token storage permission denied")]
    Permission,
    /// The storage key is invalid.
    #[error("token storage key is invalid")]
    InvalidKey,
    /// The stored payload is malformed or corrupt.
    #[error("token storage record is corrupt")]
    Corrupt,
    /// The decrypted record does not match its expected schema.
    #[error("token record is invalid")]
    InvalidRecord,
    /// A conditional write lost to a concurrent update.
    #[error("token storage revision conflict")]
    Conflict {
        /// Current revision, if a record exists.
        current: Option<RecordRevision>,
    },
    /// The record revision cannot be incremented.
    #[error("token storage revision overflow")]
    RevisionOverflow,
    /// The required encryption key is unavailable.
    #[error("token encryption key is unavailable")]
    MissingKey,
    /// Encryption failed.
    #[error("token encryption failed")]
    Encrypt,
    /// Decryption or authentication failed.
    #[error("token decryption failed")]
    Decrypt,
    /// A plaintext legacy record was found but import is disabled.
    #[error("legacy plaintext token import is disabled")]
    LegacyImportDisabled,
    /// Legacy migration did not produce a verified encrypted record.
    #[error("legacy token migration failed")]
    MigrationFailed,
    /// The encryption algorithm is not supported.
    #[error("unsupported token encryption algorithm")]
    UnsupportedAlgorithm,
    /// The storage/envelope version is not supported.
    #[error("unsupported token storage version")]
    UnsupportedVersion,
}

impl StorageError {
    /// Returns true when a bounded retry may succeed.
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable | Self::Io | Self::Conflict { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_display_is_sanitized() {
        for error in [
            StorageError::Unavailable,
            StorageError::Io,
            StorageError::Permission,
            StorageError::InvalidKey,
            StorageError::Corrupt,
            StorageError::InvalidRecord,
            StorageError::Conflict { current: None },
            StorageError::RevisionOverflow,
            StorageError::MissingKey,
            StorageError::Encrypt,
            StorageError::Decrypt,
            StorageError::LegacyImportDisabled,
            StorageError::MigrationFailed,
            StorageError::UnsupportedAlgorithm,
            StorageError::UnsupportedVersion,
        ] {
            let text = format!("{error:?} {error}");
            assert!(!text.contains("token="));
            assert!(!text.contains("secret"));
            assert!(!text.contains("ciphertext"));
        }
    }

    #[test]
    fn transient_classification() {
        assert!(StorageError::Unavailable.is_transient());
        assert!(StorageError::Io.is_transient());
        assert!(StorageError::Conflict { current: None }.is_transient());
        assert!(!StorageError::Corrupt.is_transient());
        assert!(!StorageError::MissingKey.is_transient());
    }
}
