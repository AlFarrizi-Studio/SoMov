//! Authenticated encryption for persisted token records.
//!
//! XChaCha20-Poly1305 provides confidentiality and integrity. The associated
//! data binds the ciphertext to the provider/application/account/purpose key and
//! the record/envelope versions, so a record cannot be silently moved between
//! scopes.

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key as AeadKey, XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::StorageError;
use crate::key::TokenKey;
use crate::record::{DeleteCondition, RecordRevision, StoredRecord, WriteCondition};
use crate::store::TokenStore;

/// Envelope schema version.
pub const ENVELOPE_VERSION: u32 = 1;
/// Provider token record schema version bound into the envelope.
pub const TOKEN_RECORD_SCHEMA_VERSION: u32 = 1;
/// Algorithm identifier for XChaCha20-Poly1305.
pub const ALGORITHM: &str = "xchacha20poly1305";
/// Nonce length in bytes.
pub const NONCE_LEN: usize = 24;
/// Key length in bytes.
pub const KEY_LEN: usize = 32;

/// Decodes a base64 32-byte key (padded or unpadded).
pub fn decode_key_material(encoded: &str) -> Result<[u8; KEY_LEN], StorageError> {
    let encoded = encoded.trim();
    let bytes = STANDARD
        .decode(encoded)
        .or_else(|_| STANDARD_NO_PAD.decode(encoded))
        .map_err(|_| StorageError::InvalidKey)?;
    bytes.try_into().map_err(|_| StorageError::InvalidKey)
}

/// Validated encryption key identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyId(String);

impl KeyId {
    /// Creates a key id using `[A-Za-z0-9._-]`, length 1..=64.
    pub fn new(value: impl Into<String>) -> Result<Self, StorageError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            return Err(StorageError::InvalidKey);
        }
        Ok(Self(value))
    }

    /// Returns the identifier.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Key material for the active or a previous encryption key.
#[derive(Clone)]
pub struct EncryptionKey {
    id: KeyId,
    material: Zeroizing<[u8; KEY_LEN]>,
}

impl EncryptionKey {
    /// Creates a key from raw bytes.
    pub fn new(id: KeyId, material: [u8; KEY_LEN]) -> Self {
        Self {
            id,
            material: Zeroizing::new(material),
        }
    }

    /// Key identifier.
    #[must_use]
    pub const fn id(&self) -> &KeyId {
        &self.id
    }

    /// Raw key bytes for the AEAD implementation.
    #[must_use]
    pub fn material(&self) -> &[u8; KEY_LEN] {
        &self.material
    }
}

impl fmt::Debug for EncryptionKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EncryptionKey")
            .field("id", &self.id)
            .field("material", &"[REDACTED]")
            .finish()
    }
}

/// Key retrieval abstraction.
#[cfg(not(target_arch = "wasm32"))]
pub trait EncryptionKeyProvider: Send + Sync {
    /// Returns the active encryption key.
    fn active_key(&self) -> Result<EncryptionKey, StorageError>;
    /// Returns a previous/decryption key by id.
    fn key(&self, id: &KeyId) -> Result<EncryptionKey, StorageError>;
}

/// Key retrieval abstraction for `wasm32-unknown-unknown`.
#[cfg(target_arch = "wasm32")]
pub trait EncryptionKeyProvider {
    /// Returns the active encryption key.
    fn active_key(&self) -> Result<EncryptionKey, StorageError>;
    /// Returns a previous/decryption key by id.
    fn key(&self, id: &KeyId) -> Result<EncryptionKey, StorageError>;
}

/// Cryptographically secure nonce source.
#[cfg(not(target_arch = "wasm32"))]
pub trait NonceSource: Send + Sync {
    /// Returns a fresh 24-byte nonce or fails closed.
    fn nonce(&self) -> Result<[u8; NONCE_LEN], StorageError>;
}

/// Nonce source for `wasm32-unknown-unknown`.
#[cfg(target_arch = "wasm32")]
pub trait NonceSource {
    /// Returns a fresh 24-byte nonce or fails closed.
    fn nonce(&self) -> Result<[u8; NONCE_LEN], StorageError>;
}

/// Static key provider for native adapters, tests, and rotation.
#[derive(Clone)]
pub struct StaticKeyProvider {
    active: KeyId,
    keys: HashMap<KeyId, EncryptionKey>,
}

impl StaticKeyProvider {
    /// Creates a provider with an active key.
    #[must_use]
    pub fn new(active: EncryptionKey) -> Self {
        let active_id = active.id().clone();
        let mut keys = HashMap::new();
        keys.insert(active_id.clone(), active);
        Self {
            active: active_id,
            keys,
        }
    }

    /// Adds a previous decryption key. Returns an error for a duplicate id.
    pub fn add_previous(&mut self, key: EncryptionKey) -> Result<(), StorageError> {
        if self.keys.contains_key(key.id()) {
            return Err(StorageError::InvalidKey);
        }
        self.keys.insert(key.id().clone(), key);
        Ok(())
    }
}

impl fmt::Debug for StaticKeyProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StaticKeyProvider")
            .field("active", &self.active)
            .field("key_count", &self.keys.len())
            .finish()
    }
}

impl EncryptionKeyProvider for StaticKeyProvider {
    fn active_key(&self) -> Result<EncryptionKey, StorageError> {
        self.key(&self.active)
    }

    fn key(&self, id: &KeyId) -> Result<EncryptionKey, StorageError> {
        self.keys.get(id).cloned().ok_or(StorageError::MissingKey)
    }
}

/// Encrypted envelope stored by the native backend.
#[derive(Debug, Serialize, Deserialize)]
struct Envelope {
    v: u32,
    alg: String,
    kid: String,
    nonce: String,
    revision_hint: u64,
    rsv: u32,
    ct: String,
}

/// Token store wrapper that encrypts payloads before delegating.
pub struct EncryptedTokenStore<S> {
    inner: S,
    keys: Arc<dyn EncryptionKeyProvider>,
    nonces: Arc<dyn NonceSource>,
    allow_legacy_plaintext: bool,
}

impl<S> EncryptedTokenStore<S> {
    /// Wraps `inner` with authenticated encryption.
    #[must_use]
    pub fn new(
        inner: S,
        keys: Arc<dyn EncryptionKeyProvider>,
        nonces: Arc<dyn NonceSource>,
        allow_legacy_plaintext: bool,
    ) -> Self {
        Self {
            inner,
            keys,
            nonces,
            allow_legacy_plaintext,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<S> EncryptedTokenStore<S>
where
    S: TokenStore + Send + Sync + 'static,
{
    /// Returns the wrapped inner store.
    #[must_use]
    pub const fn inner(&self) -> &S {
        &self.inner
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<S> EncryptedTokenStore<S>
where
    S: TokenStore + Send + Sync + 'static,
{
    /// Re-encrypts one record with the active key.
    ///
    /// Returns false when no record exists. A CAS conflict is returned if
    /// another writer changed the record while rotating.
    pub async fn rotate_record(&self, key: &TokenKey) -> Result<bool, StorageError> {
        let Some(record) = self.load(key).await? else {
            return Ok(false);
        };
        if record.legacy_plaintext {
            return Err(StorageError::MigrationFailed);
        }
        self.save(
            key,
            record.payload,
            WriteCondition::ReplaceIfRevision(record.revision),
        )
        .await?;
        Ok(true)
    }
}

#[cfg(target_arch = "wasm32")]
impl<S> EncryptedTokenStore<S>
where
    S: TokenStore + 'static,
{
    /// Returns the wrapped inner store.
    #[must_use]
    pub const fn inner(&self) -> &S {
        &self.inner
    }
}

#[cfg(target_arch = "wasm32")]
impl<S> EncryptedTokenStore<S>
where
    S: TokenStore + 'static,
{
    /// Re-encrypts one record with the active key.
    pub async fn rotate_record(&self, key: &TokenKey) -> Result<bool, StorageError> {
        let Some(record) = self.load(key).await? else {
            return Ok(false);
        };
        if record.legacy_plaintext {
            return Err(StorageError::MigrationFailed);
        }
        self.save(
            key,
            record.payload,
            WriteCondition::ReplaceIfRevision(record.revision),
        )
        .await?;
        Ok(true)
    }
}

impl<S> fmt::Debug for EncryptedTokenStore<S> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EncryptedTokenStore")
            .field("allow_legacy_plaintext", &self.allow_legacy_plaintext)
            .finish_non_exhaustive()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<S> TokenStore for EncryptedTokenStore<S>
where
    S: TokenStore + Send + Sync + 'static,
{
    fn load<'a>(
        &'a self,
        key: &'a TokenKey,
    ) -> crate::store::StorageFuture<'a, Result<Option<StoredRecord>, StorageError>> {
        Box::pin(async move {
            let Some(record) = self.inner.load(key).await? else {
                return Ok(None);
            };
            match self.decrypt_record(key, &record) {
                Ok(payload) => Ok(Some(StoredRecord {
                    revision: record.revision,
                    payload,
                    legacy_plaintext: false,
                })),
                Err(StorageError::LegacyImportDisabled) if self.allow_legacy_plaintext => {
                    Ok(Some(StoredRecord {
                        revision: record.revision,
                        payload: record.payload,
                        legacy_plaintext: true,
                    }))
                }
                Err(error) => Err(error),
            }
        })
    }

    fn save<'a>(
        &'a self,
        key: &'a TokenKey,
        payload: Zeroizing<Vec<u8>>,
        condition: WriteCondition,
    ) -> crate::store::StorageFuture<'a, Result<RecordRevision, StorageError>> {
        Box::pin(async move {
            let encrypted = self.encrypt_payload(key, payload.as_slice(), condition)?;
            self.inner.save(key, encrypted, condition).await
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a TokenKey,
        condition: DeleteCondition,
    ) -> crate::store::StorageFuture<'a, Result<(), StorageError>> {
        self.inner.delete(key, condition)
    }
}

#[cfg(target_arch = "wasm32")]
impl<S> TokenStore for EncryptedTokenStore<S>
where
    S: TokenStore + 'static,
{
    fn load<'a>(
        &'a self,
        key: &'a TokenKey,
    ) -> crate::store::StorageFuture<'a, Result<Option<StoredRecord>, StorageError>> {
        Box::pin(async move {
            let Some(record) = self.inner.load(key).await? else {
                return Ok(None);
            };
            match self.decrypt_record(key, &record) {
                Ok(payload) => Ok(Some(StoredRecord {
                    revision: record.revision,
                    payload,
                    legacy_plaintext: false,
                })),
                Err(StorageError::LegacyImportDisabled) if self.allow_legacy_plaintext => {
                    Ok(Some(StoredRecord {
                        revision: record.revision,
                        payload: record.payload,
                        legacy_plaintext: true,
                    }))
                }
                Err(error) => Err(error),
            }
        })
    }

    fn save<'a>(
        &'a self,
        key: &'a TokenKey,
        payload: Zeroizing<Vec<u8>>,
        condition: WriteCondition,
    ) -> crate::store::StorageFuture<'a, Result<RecordRevision, StorageError>> {
        Box::pin(async move {
            let encrypted = self.encrypt_payload(key, payload.as_slice(), condition)?;
            self.inner.save(key, encrypted, condition).await
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a TokenKey,
        condition: DeleteCondition,
    ) -> crate::store::StorageFuture<'a, Result<(), StorageError>> {
        self.inner.delete(key, condition)
    }
}

impl<S> EncryptedTokenStore<S> {
    fn encrypt_payload(
        &self,
        key: &TokenKey,
        payload: &[u8],
        condition: WriteCondition,
    ) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        let encryption_key = self.keys.active_key()?;
        let nonce = self.nonces.nonce()?;
        let revision_hint = condition.revision_hint();
        let aad = build_aad(
            key,
            ENVELOPE_VERSION,
            ALGORITHM,
            encryption_key.id(),
            revision_hint,
            TOKEN_RECORD_SCHEMA_VERSION,
        );
        let cipher = XChaCha20Poly1305::new(AeadKey::from_slice(encryption_key.material()));
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: payload,
                    aad: &aad,
                },
            )
            .map_err(|_| StorageError::Encrypt)?;
        let envelope = Envelope {
            v: ENVELOPE_VERSION,
            alg: ALGORITHM.to_owned(),
            kid: encryption_key.id().as_str().to_owned(),
            nonce: STANDARD_NO_PAD.encode(nonce),
            revision_hint,
            rsv: TOKEN_RECORD_SCHEMA_VERSION,
            ct: STANDARD_NO_PAD.encode(ciphertext),
        };
        let bytes = serde_json::to_vec(&envelope).map_err(|_| StorageError::Encrypt)?;
        Ok(Zeroizing::new(bytes))
    }

    fn decrypt_record(
        &self,
        key: &TokenKey,
        record: &StoredRecord,
    ) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        if record.legacy_plaintext {
            return Err(StorageError::Corrupt);
        }
        let envelope: Envelope = serde_json::from_slice(&record.payload)
            .map_err(|_| StorageError::LegacyImportDisabled)?;
        if envelope.v != ENVELOPE_VERSION {
            return Err(StorageError::UnsupportedVersion);
        }
        if envelope.alg != ALGORITHM {
            return Err(StorageError::UnsupportedAlgorithm);
        }
        if envelope.rsv != TOKEN_RECORD_SCHEMA_VERSION {
            return Err(StorageError::UnsupportedVersion);
        }
        let key_id = KeyId::new(envelope.kid.clone())?;
        let encryption_key = self.keys.key(&key_id)?;
        let nonce = STANDARD_NO_PAD
            .decode(&envelope.nonce)
            .map_err(|_| StorageError::Corrupt)?;
        if nonce.len() != NONCE_LEN {
            return Err(StorageError::Corrupt);
        }
        let ciphertext = STANDARD_NO_PAD
            .decode(&envelope.ct)
            .map_err(|_| StorageError::Corrupt)?;
        let aad = build_aad(
            key,
            envelope.v,
            &envelope.alg,
            &key_id,
            envelope.revision_hint,
            envelope.rsv,
        );
        let cipher = XChaCha20Poly1305::new(AeadKey::from_slice(encryption_key.material()));
        let plaintext = cipher
            .decrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| StorageError::Decrypt)?;
        Ok(Zeroizing::new(plaintext))
    }
}

fn build_aad(
    key: &TokenKey,
    version: u32,
    algorithm: &str,
    key_id: &KeyId,
    revision_hint: u64,
    record_schema: u32,
) -> Vec<u8> {
    let mut aad = Vec::new();
    push_component(&mut aad, &key.canonical_bytes());
    push_component(&mut aad, &version.to_be_bytes());
    push_component(&mut aad, algorithm.as_bytes());
    push_component(&mut aad, key_id.as_str().as_bytes());
    push_component(&mut aad, &revision_hint.to_be_bytes());
    push_component(&mut aad, &record_schema.to_be_bytes());
    aad
}

fn push_component(out: &mut Vec<u8>, value: &[u8]) {
    let length = u32::try_from(value.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(value);
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, Ordering};

    use somov_core::ProviderId;

    use super::*;
    use crate::key::{TokenKey, TokenPurpose};
    use crate::memory::MemoryTokenStore;
    use crate::record::DeleteCondition;

    struct FixedNonceSource {
        byte: AtomicU8,
    }

    impl FixedNonceSource {
        fn new() -> Self {
            Self {
                byte: AtomicU8::new(7),
            }
        }
    }

    struct MissingKeys;

    impl EncryptionKeyProvider for MissingKeys {
        fn active_key(&self) -> Result<EncryptionKey, StorageError> {
            Err(StorageError::MissingKey)
        }

        fn key(&self, _id: &KeyId) -> Result<EncryptionKey, StorageError> {
            Err(StorageError::MissingKey)
        }
    }

    #[tokio::test]
    async fn missing_key_fails_closed() {
        let store = EncryptedTokenStore::new(
            MemoryTokenStore::new(),
            Arc::new(MissingKeys),
            Arc::new(FixedNonceSource::new()),
            false,
        );
        let scope = key(ProviderId::Qobuz, "user");
        assert_eq!(
            store
                .save(
                    &scope,
                    Zeroizing::new(b"token".to_vec()),
                    WriteCondition::InsertOnly
                )
                .await
                .expect_err("missing key"),
            StorageError::MissingKey
        );
    }

    impl NonceSource for FixedNonceSource {
        fn nonce(&self) -> Result<[u8; NONCE_LEN], StorageError> {
            Ok([self.byte.load(Ordering::SeqCst); NONCE_LEN])
        }
    }

    fn key(provider: ProviderId, account: &str) -> TokenKey {
        TokenKey::new(
            provider,
            "app",
            Some(account.to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key")
    }

    fn key_id(value: &str) -> KeyId {
        KeyId::new(value).expect("key id")
    }

    fn key_material(byte: u8) -> [u8; KEY_LEN] {
        [byte; KEY_LEN]
    }

    fn encrypted_store(
        inner: MemoryTokenStore,
        provider: &StaticKeyProvider,
        allow_legacy: bool,
    ) -> EncryptedTokenStore<MemoryTokenStore> {
        EncryptedTokenStore::new(
            inner,
            Arc::new(provider.clone()),
            Arc::new(FixedNonceSource::new()),
            allow_legacy,
        )
    }

    #[tokio::test]
    async fn encryption_round_trip() {
        let provider =
            StaticKeyProvider::new(EncryptionKey::new(key_id("primary"), key_material(1)));
        let store = encrypted_store(MemoryTokenStore::new(), &provider, false);
        let scope = key(ProviderId::Qobuz, "user");

        let revision = store
            .save(
                &scope,
                Zeroizing::new(b"super-secret".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        let record = store.load(&scope).await.expect("load").expect("record");
        assert_eq!(record.revision, revision);
        assert_eq!(record.payload.as_slice(), b"super-secret");
        assert!(!record.legacy_plaintext);

        let raw = store.inner.load(&scope).await.expect("inner").expect("raw");
        let plaintext = b"super-secret";
        assert!(
            !raw.payload
                .windows(plaintext.len())
                .any(|window| window == plaintext)
        );
    }

    #[tokio::test]
    async fn wrong_key_and_tampering_fail() {
        let provider =
            StaticKeyProvider::new(EncryptionKey::new(key_id("primary"), key_material(1)));
        let store = encrypted_store(MemoryTokenStore::new(), &provider, false);
        let scope = key(ProviderId::Qobuz, "user");
        store
            .save(
                &scope,
                Zeroizing::new(b"super-secret".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        let raw = store.inner.load(&scope).await.expect("inner").expect("raw");
        let raw_revision = raw.revision;
        let raw_payload = Zeroizing::new(raw.payload.to_vec());

        let wrong_provider =
            StaticKeyProvider::new(EncryptionKey::new(key_id("primary"), key_material(2)));
        let wrong_store = encrypted_store(MemoryTokenStore::new(), &wrong_provider, false);
        wrong_store
            .inner
            .save(
                &scope,
                Zeroizing::new(raw_payload.to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("seed");
        assert_eq!(
            wrong_store.load(&scope).await.expect_err("wrong key"),
            StorageError::Decrypt
        );

        let mut envelope: Envelope = serde_json::from_slice(&raw_payload).expect("envelope");
        envelope.ct.replace_range(
            0..1,
            if envelope.ct.starts_with('A') {
                "B"
            } else {
                "A"
            },
        );
        let corrupted = serde_json::to_vec(&envelope).expect("json");
        store
            .inner
            .save(
                &scope,
                Zeroizing::new(corrupted),
                WriteCondition::ReplaceIfRevision(raw_revision),
            )
            .await
            .expect("tamper");
        assert_eq!(
            store.load(&scope).await.expect_err("tamper"),
            StorageError::Decrypt
        );
    }

    #[tokio::test]
    async fn associated_data_prevents_scope_substitution() {
        let provider =
            StaticKeyProvider::new(EncryptionKey::new(key_id("primary"), key_material(1)));
        let store = encrypted_store(MemoryTokenStore::new(), &provider, false);
        let left = key(ProviderId::Qobuz, "user-1");
        let right = key(ProviderId::Qobuz, "user-2");
        store
            .save(
                &left,
                Zeroizing::new(b"user-1-token".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        let record = store
            .inner
            .load(&left)
            .await
            .expect("load")
            .expect("record");
        store
            .inner
            .save(&right, record.payload, WriteCondition::InsertOnly)
            .await
            .expect("copy");
        assert_eq!(
            store.load(&right).await.expect_err("wrong aad"),
            StorageError::Decrypt
        );
    }

    #[tokio::test]
    async fn legacy_plaintext_requires_explicit_allow() {
        let provider =
            StaticKeyProvider::new(EncryptionKey::new(key_id("primary"), key_material(1)));
        let scope = key(ProviderId::Qobuz, "user");

        let disabled = encrypted_store(MemoryTokenStore::new(), &provider, false);
        disabled
            .inner
            .save(
                &scope,
                Zeroizing::new(b"{\"user_auth_token\":\"legacy\"}".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("seed");
        assert_eq!(
            disabled.load(&scope).await.expect_err("disabled"),
            StorageError::LegacyImportDisabled
        );

        let enabled = encrypted_store(MemoryTokenStore::new(), &provider, true);
        enabled
            .inner
            .save(
                &scope,
                Zeroizing::new(b"{\"user_auth_token\":\"legacy\"}".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("seed");
        let record = enabled.load(&scope).await.expect("load").expect("record");
        assert!(record.legacy_plaintext);
        assert_eq!(
            record.payload.as_slice(),
            b"{\"user_auth_token\":\"legacy\"}"
        );
    }

    #[tokio::test]
    async fn key_rotation_uses_previous_key_for_decryption() {
        let old = StaticKeyProvider::new(EncryptionKey::new(key_id("old"), key_material(3)));
        let old_store = encrypted_store(MemoryTokenStore::new(), &old, false);
        let scope = key(ProviderId::Qobuz, "user");
        old_store
            .save(
                &scope,
                Zeroizing::new(b"token".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        let raw = old_store
            .inner
            .load(&scope)
            .await
            .expect("load")
            .expect("raw");
        let old_envelope = Zeroizing::new(raw.payload.to_vec());

        let new_key = EncryptionKey::new(key_id("new"), key_material(4));
        let mut rotated = StaticKeyProvider::new(new_key);
        rotated
            .add_previous(EncryptionKey::new(key_id("old"), key_material(3)))
            .expect("previous");
        let rotated_store = encrypted_store(MemoryTokenStore::new(), &rotated, false);
        rotated_store
            .inner
            .save(
                &scope,
                Zeroizing::new(old_envelope.to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("seed");
        assert_eq!(
            rotated_store
                .load(&scope)
                .await
                .expect("load")
                .expect("record")
                .payload
                .as_slice(),
            b"token"
        );
        assert!(rotated_store.rotate_record(&scope).await.expect("rotate"));
        let envelope: Envelope = serde_json::from_slice(
            &rotated_store
                .inner
                .load(&scope)
                .await
                .expect("load")
                .expect("raw")
                .payload,
        )
        .expect("envelope");
        assert_eq!(envelope.kid, "new");
        assert_eq!(
            rotated_store
                .load(&scope)
                .await
                .expect("load")
                .expect("record")
                .payload
                .as_slice(),
            b"token"
        );

        let no_previous =
            StaticKeyProvider::new(EncryptionKey::new(key_id("new"), key_material(4)));
        let no_previous_store = encrypted_store(MemoryTokenStore::new(), &no_previous, false);
        no_previous_store
            .inner
            .save(
                &scope,
                Zeroizing::new(old_envelope.to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("seed");
        assert_eq!(
            no_previous_store
                .load(&scope)
                .await
                .expect_err("missing key"),
            StorageError::MissingKey
        );
    }

    #[tokio::test]
    async fn nonce_modification_is_rejected() {
        let provider =
            StaticKeyProvider::new(EncryptionKey::new(key_id("primary"), key_material(1)));
        let store = encrypted_store(MemoryTokenStore::new(), &provider, false);
        let scope = key(ProviderId::Qobuz, "user");
        store
            .save(
                &scope,
                Zeroizing::new(b"token".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        let raw = store.inner.load(&scope).await.expect("inner").expect("raw");
        let mut envelope: Envelope = serde_json::from_slice(&raw.payload).expect("envelope");
        envelope.nonce.replace_range(
            0..1,
            if envelope.nonce.starts_with('A') {
                "B"
            } else {
                "A"
            },
        );
        let modified = serde_json::to_vec(&envelope).expect("json");
        store
            .inner
            .save(
                &scope,
                Zeroizing::new(modified),
                WriteCondition::ReplaceIfRevision(raw.revision),
            )
            .await
            .expect("modify nonce");
        assert_eq!(
            store.load(&scope).await.expect_err("nonce"),
            StorageError::Decrypt
        );
    }

    #[tokio::test]
    async fn unknown_envelope_version_algorithm_and_schema_are_rejected() {
        let provider =
            StaticKeyProvider::new(EncryptionKey::new(key_id("primary"), key_material(1)));
        for (field, expected) in [
            ("version", StorageError::UnsupportedVersion),
            ("algorithm", StorageError::UnsupportedAlgorithm),
            ("schema", StorageError::UnsupportedVersion),
        ] {
            let store = encrypted_store(MemoryTokenStore::new(), &provider, false);
            let scope = key(ProviderId::Qobuz, "user");
            store
                .save(
                    &scope,
                    Zeroizing::new(b"token".to_vec()),
                    WriteCondition::InsertOnly,
                )
                .await
                .expect("save");
            let raw = store.inner.load(&scope).await.expect("inner").expect("raw");
            let mut envelope: Envelope = serde_json::from_slice(&raw.payload).expect("envelope");
            match field {
                "version" => envelope.v = 99,
                "algorithm" => envelope.alg = "unknown".to_owned(),
                "schema" => envelope.rsv = 99,
                _ => unreachable!(),
            }
            let modified = serde_json::to_vec(&envelope).expect("json");
            store
                .inner
                .save(
                    &scope,
                    Zeroizing::new(modified),
                    WriteCondition::ReplaceIfRevision(raw.revision),
                )
                .await
                .expect("modify");
            assert_eq!(store.load(&scope).await.expect_err(field), expected);
        }
    }

    #[tokio::test]
    async fn delete_is_conditional() {
        let provider =
            StaticKeyProvider::new(EncryptionKey::new(key_id("primary"), key_material(1)));
        let store = encrypted_store(MemoryTokenStore::new(), &provider, false);
        let scope = key(ProviderId::Qobuz, "user");
        let revision = store
            .save(
                &scope,
                Zeroizing::new(b"token".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        assert!(matches!(
            store
                .delete(
                    &scope,
                    DeleteCondition::IfRevision(RecordRevision::new(99).expect("revision"))
                )
                .await,
            Err(StorageError::Conflict { .. })
        ));
        store
            .delete(&scope, DeleteCondition::IfRevision(revision))
            .await
            .expect("delete");
        assert!(store.load(&scope).await.expect("load").is_none());
    }

    #[test]
    fn key_material_debug_is_redacted() {
        let key = EncryptionKey::new(key_id("primary"), key_material(9));
        let debug = format!("{key:?}");
        assert!(debug.contains("primary"));
        assert!(!debug.contains("9, 9"));
        assert!(debug.contains("REDACTED"));
    }
}

#[cfg(test)]
mod key_id_tests {
    use super::*;

    #[test]
    fn key_id_validation() {
        assert!(KeyId::new("primary").is_ok());
        assert!(KeyId::new("k-1_2.3").is_ok());
        for value in ["", "a/b", "a b", "a\\nb"] {
            assert_eq!(
                KeyId::new(value).expect_err("invalid"),
                StorageError::InvalidKey
            );
        }
        let long = "a".repeat(65);
        assert_eq!(
            KeyId::new(long).expect_err("too long"),
            StorageError::InvalidKey
        );
    }
}
