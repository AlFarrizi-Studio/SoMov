//! Pages secret-backed encryption keys.

use std::fmt;

use somov_storage::{
    EncryptionKey, EncryptionKeyProvider, KeyId, StaticKeyProvider, StorageError,
    decode_key_material,
};
use zeroize::Zeroizing;

use crate::env::PagesEnv;

/// Encryption key provider built from Pages bindings.
pub struct PagesEncryptionKeyProvider {
    inner: StaticKeyProvider,
}

impl PagesEncryptionKeyProvider {
    /// Reads the active key, key id, and previous keys from the forwarded env.
    pub fn from_env(env: &PagesEnv) -> Result<Self, StorageError> {
        let encoded = env
            .value(&env.token_encryption_key)
            .ok_or(StorageError::MissingKey)?;
        let encoded = Zeroizing::new(encoded);
        let key_id = env
            .value(&env.token_encryption_key_id)
            .unwrap_or_else(|| "primary".to_owned());
        let key_id = KeyId::new(key_id)?;
        let active = EncryptionKey::new(key_id, decode_key_material(&encoded)?);
        let mut inner = StaticKeyProvider::new(active);

        if let Some(previous) = env.value(&env.token_encryption_previous_keys) {
            let previous = Zeroizing::new(previous);
            for entry in previous.split(',').filter(|entry| !entry.trim().is_empty()) {
                let (id, encoded) = entry.split_once(':').ok_or(StorageError::InvalidKey)?;
                let id = KeyId::new(id.trim())?;
                let key = EncryptionKey::new(id, decode_key_material(encoded)?);
                inner.add_previous(key)?;
            }
        }
        Ok(Self { inner })
    }
}

impl fmt::Debug for PagesEncryptionKeyProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PagesEncryptionKeyProvider")
            .finish_non_exhaustive()
    }
}

impl EncryptionKeyProvider for PagesEncryptionKeyProvider {
    fn active_key(&self) -> Result<EncryptionKey, StorageError> {
        self.inner.active_key()
    }

    fn key(&self, id: &KeyId) -> Result<EncryptionKey, StorageError> {
        self.inner.key(id)
    }
}
