//! Deterministic, bounded cache keys.
//!
//! A key is a SHA-256 digest over a domain separator, provider, namespace,
//! caller-supplied canonical query/metadata identity, and payload version.
//! Length-prefixing keeps the inputs unambiguous. The digest is the only value
//! used in a filesystem path, so key material never becomes a path component.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use somov_core::ProviderId;

const KEY_DOMAIN: &[u8] = b"somov-cache-key-v1";

/// Allowed durable cache namespaces.
///
/// The enum deliberately omits stream and authentication namespaces: signed
/// stream URLs stay in the memory-only stream cache, and credentials are never
/// cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheNamespace {
    /// Raw provider search rows.
    Search,
    /// Validated provider metadata candidates.
    Metadata,
}

impl CacheNamespace {
    /// Stable lowercase identifier used in hashing and envelopes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Metadata => "metadata",
        }
    }
}

/// Deterministic provider-scoped cache key.
///
/// Equal inputs always produce the same digest; any provider, namespace,
/// canonical identity, or payload-version change produces a different key.
/// Digest collisions are treated as a single key (SHA-256 probability is
/// negligible).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CacheKey {
    digest: [u8; 32],
    provider: ProviderId,
    namespace: CacheNamespace,
    payload_version: u16,
}

impl CacheKey {
    /// Derives a cache key.
    ///
    /// `canonical` is the caller-built canonical query or metadata identity.
    /// `payload_version` is the serialized provider-row/metadata schema version;
    /// changing it invalidates older records instead of mixing payload shapes.
    #[must_use]
    pub fn new(
        provider: ProviderId,
        namespace: CacheNamespace,
        canonical: &str,
        payload_version: u16,
    ) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(KEY_DOMAIN);
        update_framed(&mut hasher, provider.as_str().as_bytes());
        update_framed(&mut hasher, namespace.as_str().as_bytes());
        update_framed(&mut hasher, canonical.as_bytes());
        hasher.update(payload_version.to_be_bytes());

        let digest: [u8; 32] = hasher.finalize().into();
        Self {
            digest,
            provider,
            namespace,
            payload_version,
        }
    }

    /// Returns the 32-byte digest used for storage naming.
    #[must_use]
    pub const fn digest(&self) -> &[u8; 32] {
        &self.digest
    }

    /// Returns the provider bound into the key.
    #[must_use]
    pub const fn provider(&self) -> ProviderId {
        self.provider
    }

    /// Returns the namespace bound into the key.
    #[must_use]
    pub const fn namespace(&self) -> CacheNamespace {
        self.namespace
    }

    /// Returns the payload schema version bound into the key.
    #[must_use]
    pub const fn payload_version(&self) -> u16 {
        self.payload_version
    }
}

fn update_framed(hasher: &mut Sha256, bytes: &[u8]) {
    let length = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    hasher.update(length.to_be_bytes());
    hasher.update(bytes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derivation_is_deterministic_and_scope_sensitive() {
        let base = CacheKey::new(ProviderId::Qobuz, CacheNamespace::Search, "artist=song", 1);
        let same = CacheKey::new(ProviderId::Qobuz, CacheNamespace::Search, "artist=song", 1);
        assert_eq!(base, same);
        assert_eq!(base.digest(), same.digest());
        assert_eq!(base.digest().len(), 32);

        assert_ne!(
            base,
            CacheKey::new(ProviderId::Tidal, CacheNamespace::Search, "artist=song", 1)
        );
        assert_ne!(
            base,
            CacheKey::new(
                ProviderId::Qobuz,
                CacheNamespace::Metadata,
                "artist=song",
                1
            )
        );
        assert_ne!(
            base,
            CacheKey::new(ProviderId::Qobuz, CacheNamespace::Search, "artist=song", 2)
        );
        assert_ne!(
            base,
            CacheKey::new(ProviderId::Qobuz, CacheNamespace::Search, "artist=other", 1)
        );
    }

    #[test]
    fn length_framing_prevents_input_concatenation_ambiguity() {
        let first = CacheKey::new(ProviderId::Qobuz, CacheNamespace::Search, "ab", 1);
        let second = CacheKey::new(ProviderId::Qobuz, CacheNamespace::Search, "a", 1);
        assert_ne!(first, second);
    }

    #[test]
    fn namespace_identifiers_are_stable() {
        assert_eq!(CacheNamespace::Search.as_str(), "search");
        assert_eq!(CacheNamespace::Metadata.as_str(), "metadata");
    }
}
