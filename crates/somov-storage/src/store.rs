//! Portable asynchronous token storage contract.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use zeroize::Zeroizing;

use crate::error::StorageError;
use crate::key::TokenKey;
use crate::record::{DeleteCondition, RecordRevision, StoredRecord, WriteCondition};

/// Boxed storage future. Native builds require `Send`; wasm builds do not.
#[cfg(not(target_arch = "wasm32"))]
pub type StorageFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Boxed storage future for `wasm32-unknown-unknown`.
#[cfg(target_arch = "wasm32")]
pub type StorageFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Asynchronous, provider-scoped token store.
#[cfg(not(target_arch = "wasm32"))]
pub trait TokenStore: Send + Sync {
    /// Loads the current record for `key`.
    fn load<'a>(
        &'a self,
        key: &'a TokenKey,
    ) -> StorageFuture<'a, Result<Option<StoredRecord>, StorageError>>;

    /// Saves `payload` under `key`, subject to `condition`.
    fn save<'a>(
        &'a self,
        key: &'a TokenKey,
        payload: Zeroizing<Vec<u8>>,
        condition: WriteCondition,
    ) -> StorageFuture<'a, Result<RecordRevision, StorageError>>;

    /// Deletes the record for `key`, subject to `condition`.
    fn delete<'a>(
        &'a self,
        key: &'a TokenKey,
        condition: DeleteCondition,
    ) -> StorageFuture<'a, Result<(), StorageError>>;
}

/// Asynchronous token store for `wasm32-unknown-unknown`.
#[cfg(target_arch = "wasm32")]
pub trait TokenStore {
    /// Loads the current record for `key`.
    fn load<'a>(
        &'a self,
        key: &'a TokenKey,
    ) -> StorageFuture<'a, Result<Option<StoredRecord>, StorageError>>;

    /// Saves `payload` under `key`, subject to `condition`.
    fn save<'a>(
        &'a self,
        key: &'a TokenKey,
        payload: Zeroizing<Vec<u8>>,
        condition: WriteCondition,
    ) -> StorageFuture<'a, Result<RecordRevision, StorageError>>;

    /// Deletes the record for `key`, subject to `condition`.
    fn delete<'a>(
        &'a self,
        key: &'a TokenKey,
        condition: DeleteCondition,
    ) -> StorageFuture<'a, Result<(), StorageError>>;
}

/// Shared token store handle used by authentication managers.
pub type SharedTokenStore = Arc<dyn TokenStore>;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::memory::MemoryTokenStore;

    #[tokio::test]
    async fn store_is_object_safe() {
        let store: SharedTokenStore = Arc::new(MemoryTokenStore::new());
        let key = TokenKey::new(
            somov_core::ProviderId::Qobuz,
            "app",
            Some("user".to_owned()),
            crate::key::TokenPurpose::AccessToken,
        )
        .expect("key");
        assert!(store.load(&key).await.expect("load").is_none());
    }
}
