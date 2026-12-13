//! Internal Worker <-> Durable Object token-store protocol.

use base64::Engine;
use base64::engine::general_purpose::STANDARD_NO_PAD;
use serde::{Deserialize, Serialize};
use somov_storage::{RecordRevision, StorageError, TokenKey};

/// Maximum encrypted payload accepted by the Durable Object.
pub const MAX_PAYLOAD_BYTES: usize = 128 * 1024;
/// Maximum internal request body.
pub const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;

/// Stable Durable Object name/scope hash for a token key.
#[must_use]
pub fn scope_hash(key: &TokenKey) -> String {
    key.scope_hash()
}

/// Validates a scope hash received by the Durable Object.
pub fn validate_scope_hash(value: &str) -> Result<(), StorageError> {
    if value.len() != 43
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(StorageError::InvalidKey);
    }
    Ok(())
}

/// Load request.
#[derive(Debug, Serialize, Deserialize)]
pub struct LoadRequest {
    /// Scope hash.
    pub scope_hash: String,
}

/// Stored record DTO.
#[derive(Debug, Serialize, Deserialize)]
pub struct RecordDto {
    /// Revision.
    pub revision: u64,
    /// Base64 encrypted payload.
    pub payload: String,
}

/// Load response.
#[derive(Debug, Serialize, Deserialize)]
pub struct LoadResponse {
    /// Record or null.
    pub record: Option<RecordDto>,
}

/// Write condition DTO.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConditionDto {
    /// Insert only.
    InsertOnly,
    /// Replace if revision.
    ReplaceIfRevision {
        /// Expected revision.
        revision: u64,
    },
    /// Unconditional.
    Unconditional,
}

/// Save request.
#[derive(Debug, Serialize, Deserialize)]
pub struct SaveRequest {
    /// Scope hash.
    pub scope_hash: String,
    /// Base64 encrypted payload.
    pub payload: String,
    /// Condition.
    pub condition: ConditionDto,
}

/// Save response.
#[derive(Debug, Serialize, Deserialize)]
pub struct SaveResponse {
    /// New revision.
    pub revision: u64,
}

/// Delete condition DTO.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeleteConditionDto {
    /// Any revision.
    Any,
    /// If revision.
    IfRevision {
        /// Expected revision.
        revision: u64,
    },
}

/// Delete request.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeleteRequest {
    /// Scope hash.
    pub scope_hash: String,
    /// Condition.
    pub condition: DeleteConditionDto,
}

/// Delete response.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeleteResponse {
    /// Whether a record was deleted.
    pub deleted: bool,
}

/// Lease acquire request.
#[derive(Debug, Serialize, Deserialize)]
pub struct LeaseAcquireRequest {
    /// Scope hash.
    pub scope_hash: String,
    /// TTL seconds.
    pub ttl_seconds: u64,
}

/// Lease acquire response.
#[derive(Debug, Serialize, Deserialize)]
pub struct LeaseAcquireResponse {
    /// Granted lease or null.
    pub lease: Option<LeaseDto>,
}

/// Lease DTO.
#[derive(Debug, Serialize, Deserialize)]
pub struct LeaseDto {
    /// Opaque owner.
    pub owner: String,
    /// Expiry Unix seconds.
    pub expires_at: u64,
}

/// Lease release request.
#[derive(Debug, Serialize, Deserialize)]
pub struct LeaseReleaseRequest {
    /// Scope hash.
    pub scope_hash: String,
    /// Owner.
    pub owner: String,
}

/// Error response.
#[derive(Debug, Serialize, Deserialize)]
pub struct ErrorResponse {
    /// Stable error.
    pub error: String,
    /// Current revision for conflicts.
    pub current: Option<u64>,
}

/// Decodes a payload and validates size.
pub fn decode_payload(encoded: &str) -> Result<Vec<u8>, StorageError> {
    let bytes = STANDARD_NO_PAD
        .decode(encoded)
        .map_err(|_| StorageError::Corrupt)?;
    if bytes.len() > MAX_PAYLOAD_BYTES {
        return Err(StorageError::InvalidRecord);
    }
    Ok(bytes)
}

/// Encodes an encrypted payload.
#[must_use]
pub fn encode_payload(payload: &[u8]) -> String {
    STANDARD_NO_PAD.encode(payload)
}

/// Converts a stored revision.
pub fn revision_from_i64(revision: i64) -> Result<RecordRevision, StorageError> {
    if revision <= 0 {
        return Err(StorageError::Corrupt);
    }
    let value = u64::try_from(revision).map_err(|_| StorageError::Corrupt)?;
    RecordRevision::new(value).ok_or(StorageError::Corrupt)
}

#[cfg(test)]
mod tests {
    use somov_core::ProviderId;
    use somov_storage::{TokenKey, TokenPurpose};

    use super::*;

    fn key(provider: ProviderId, account: &str) -> TokenKey {
        TokenKey::new(
            provider,
            "app",
            Some(account.to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key")
    }

    #[test]
    fn scope_hash_is_stable_and_scoped() {
        let left = scope_hash(&key(ProviderId::Qobuz, "user-1"));
        assert_eq!(left, scope_hash(&key(ProviderId::Qobuz, "user-1")));
        assert_ne!(left, scope_hash(&key(ProviderId::Qobuz, "user-2")));
        assert_ne!(left, scope_hash(&key(ProviderId::Tidal, "user-1")));
        assert_eq!(validate_scope_hash(&left), Ok(()));
        assert_eq!(
            validate_scope_hash("not-a-hash"),
            Err(StorageError::InvalidKey)
        );
    }

    #[test]
    fn payload_size_and_revision_are_validated() {
        let small = encode_payload(b"token");
        assert_eq!(decode_payload(&small).expect("payload"), b"token");
        assert!(decode_payload(&"A".repeat(MAX_PAYLOAD_BYTES * 2)).is_err());
        assert_eq!(revision_from_i64(0), Err(StorageError::Corrupt));
        assert_eq!(revision_from_i64(2).expect("revision").get(), 2);
    }
}
