//! Versioned on-disk record envelope.
//!
//! Payload bytes are base64-encoded inside JSON so the envelope is self
//! describing without a binary parser. The envelope records its schema version,
//! provider identity, cache namespace, payload version, insertion/expiry times,
//! and payload. Records whose schema version is not current are misses.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use somov_core::{ProviderId, UnixTimestamp};

use crate::{CacheError, CacheKey, CacheNamespace};

/// Current envelope schema. Unknown values are treated as unsupported records.
pub(crate) const RECORD_VERSION: u16 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CacheEnvelope {
    pub(crate) record_version: u16,
    pub(crate) provider: ProviderId,
    pub(crate) namespace: CacheNamespace,
    pub(crate) payload_version: u16,
    pub(crate) key_digest: String,
    pub(crate) inserted_at: UnixTimestamp,
    pub(crate) expires_at: UnixTimestamp,
    payload: String,
}

impl CacheEnvelope {
    pub(crate) fn new(
        key: &CacheKey,
        payload: &[u8],
        inserted_at: UnixTimestamp,
        expires_at: UnixTimestamp,
    ) -> Self {
        Self {
            record_version: RECORD_VERSION,
            provider: key.provider(),
            namespace: key.namespace(),
            payload_version: key.payload_version(),
            key_digest: URL_SAFE_NO_PAD.encode(key.digest()),
            inserted_at,
            expires_at,
            payload: STANDARD_NO_PAD.encode(payload),
        }
    }

    pub(crate) fn encode(&self) -> Result<Vec<u8>, CacheError> {
        serde_json::to_vec(self).map_err(|_| CacheError::Unavailable)
    }

    pub(crate) fn decode_payload(&self) -> Option<Vec<u8>> {
        STANDARD_NO_PAD.decode(self.payload.as_bytes()).ok()
    }

    pub(crate) fn matches_key(&self, key: &CacheKey) -> bool {
        self.provider == key.provider()
            && self.namespace == key.namespace()
            && self.payload_version == key.payload_version()
            && self.matches_digest(key.digest())
    }

    pub(crate) fn matches_digest(&self, digest: &[u8; 32]) -> bool {
        self.key_digest == URL_SAFE_NO_PAD.encode(digest)
    }

    pub(crate) const fn is_supported(&self) -> bool {
        self.record_version == RECORD_VERSION
    }
}

#[cfg(test)]
mod tests {
    use somov_core::ProviderId;

    use super::*;

    fn timestamp(seconds: i64) -> UnixTimestamp {
        UnixTimestamp::new(seconds).expect("timestamp")
    }

    #[test]
    fn envelope_round_trips_and_matches_key() {
        let key = CacheKey::new(ProviderId::Tidal, CacheNamespace::Metadata, "track-42", 3);
        let envelope =
            CacheEnvelope::new(&key, b"provider-row", timestamp(1_000), timestamp(1_300));
        assert!(envelope.is_supported());
        assert!(envelope.matches_key(&key));
        assert!(envelope.matches_digest(key.digest()));
        let other = CacheKey::new(ProviderId::Tidal, CacheNamespace::Metadata, "track-43", 3);
        assert!(!envelope.matches_key(&other));
        assert!(!envelope.matches_digest(other.digest()));
        assert_eq!(
            envelope.decode_payload().as_deref(),
            Some(b"provider-row".as_slice())
        );

        let encoded = envelope.encode().expect("encode");
        let decoded: CacheEnvelope = serde_json::from_slice(&encoded).expect("decode");
        assert_eq!(decoded.record_version, RECORD_VERSION);
        assert_eq!(decoded.provider, ProviderId::Tidal);
        assert_eq!(decoded.namespace, CacheNamespace::Metadata);
        assert_eq!(decoded.payload_version, 3);
        assert_eq!(decoded.expires_at, timestamp(1_300));
        assert_eq!(
            decoded.decode_payload().as_deref(),
            Some(b"provider-row".as_slice())
        );
    }

    #[test]
    fn unknown_schema_and_missing_fields_are_detectable() {
        let key = CacheKey::new(ProviderId::Qobuz, CacheNamespace::Search, "query", 1);
        let envelope = CacheEnvelope::new(&key, b"value", timestamp(1_000), timestamp(2_000));
        let mut value = serde_json::to_value(envelope).expect("json");
        value["record_version"] = serde_json::json!(99);
        let unsupported: CacheEnvelope = serde_json::from_value(value).expect("parse");
        assert!(!unsupported.is_supported());

        let malformed = serde_json::json!({
            "record_version": RECORD_VERSION,
            "provider": "qobuz"
        });
        assert!(serde_json::from_value::<CacheEnvelope>(malformed).is_err());
    }
}
