//! Worker secret-backed encryption keys.

use std::fmt;

use somov_storage::{
    EncryptionKey, EncryptionKeyProvider, KeyId, StaticKeyProvider, StorageError,
    decode_key_material,
};
use worker::Env;
use zeroize::Zeroizing;

/// Worker encryption key provider backed by Secret bindings.
pub struct WorkerEncryptionKeyProvider {
    inner: StaticKeyProvider,
}

impl WorkerEncryptionKeyProvider {
    /// Reads `SOMOV_TOKEN_ENCRYPTION_KEY`, key id, and previous keys.
    pub fn from_env(env: &Env) -> Result<Self, StorageError> {
        let encoded = env
            .secret("SOMOV_TOKEN_ENCRYPTION_KEY")
            .map_err(|_| StorageError::MissingKey)?
            .to_string();
        let encoded = Zeroizing::new(encoded);
        let key_id = env
            .var("SOMOV_TOKEN_ENCRYPTION_KEY_ID")
            .map_or_else(|_| "primary".to_owned(), |value| value.to_string());
        let key_id = KeyId::new(key_id)?;
        let active = EncryptionKey::new(key_id, decode_key_material(&encoded)?);
        let mut inner = StaticKeyProvider::new(active);

        if let Ok(previous) = env.secret("SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS") {
            let previous = Zeroizing::new(previous.to_string());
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

impl fmt::Debug for WorkerEncryptionKeyProvider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WorkerEncryptionKeyProvider")
            .finish_non_exhaustive()
    }
}

impl EncryptionKeyProvider for WorkerEncryptionKeyProvider {
    fn active_key(&self) -> Result<EncryptionKey, StorageError> {
        self.inner.active_key()
    }

    fn key(&self, id: &KeyId) -> Result<EncryptionKey, StorageError> {
        self.inner.key(id)
    }
}
