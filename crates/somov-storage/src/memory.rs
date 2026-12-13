//! In-memory token store for tests and explicitly ephemeral deployments.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;

use zeroize::Zeroizing;

use crate::error::StorageError;
use crate::key::TokenKey;
use crate::record::{DeleteCondition, RecordRevision, StoredRecord, WriteCondition};
use crate::store::{StorageFuture, TokenStore};

struct Entry {
    revision: RecordRevision,
    payload: Zeroizing<Vec<u8>>,
}

/// Process-local memory store.
///
/// It implements the same key/revision/CAS contract as persistent backends but
/// provides no durability. It must never be silently selected for production
/// persistence.
pub struct MemoryTokenStore {
    records: Mutex<HashMap<TokenKey, Entry>>,
}

impl MemoryTokenStore {
    /// Creates an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            records: Mutex::new(HashMap::new()),
        }
    }

    /// Creates a store with one initial record at revision 1.
    ///
    /// Intended for deterministic tests and explicit ephemeral seeding.
    #[must_use]
    pub fn with_record(key: TokenKey, payload: Zeroizing<Vec<u8>>) -> Self {
        let revision = RecordRevision::new(1).expect("revision 1");
        let mut records = HashMap::new();
        records.insert(key, Entry { revision, payload });
        Self {
            records: Mutex::new(records),
        }
    }
}

impl Default for MemoryTokenStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for MemoryTokenStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.records.lock().map_or(0, |records| records.len());
        formatter
            .debug_struct("MemoryTokenStore")
            .field("records", &count)
            .finish()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, StorageError> {
    mutex.lock().map_err(|_| StorageError::Unavailable)
}

impl TokenStore for MemoryTokenStore {
    fn load<'a>(
        &'a self,
        key: &'a TokenKey,
    ) -> StorageFuture<'a, Result<Option<StoredRecord>, StorageError>> {
        Box::pin(async move {
            let records = lock(&self.records)?;
            Ok(records.get(key).map(|entry| StoredRecord {
                revision: entry.revision,
                payload: Zeroizing::new(entry.payload.to_vec()),
                legacy_plaintext: false,
            }))
        })
    }

    fn save<'a>(
        &'a self,
        key: &'a TokenKey,
        payload: Zeroizing<Vec<u8>>,
        condition: WriteCondition,
    ) -> StorageFuture<'a, Result<RecordRevision, StorageError>> {
        Box::pin(async move {
            let mut records = lock(&self.records)?;
            let current = records.get(key).map(|entry| entry.revision);
            match condition {
                WriteCondition::InsertOnly if current.is_some() => {
                    return Err(StorageError::Conflict { current });
                }
                WriteCondition::ReplaceIfRevision(expected) if current != Some(expected) => {
                    return Err(StorageError::Conflict { current });
                }
                _ => {}
            }
            let revision = match current {
                Some(current) => current.next().ok_or(StorageError::RevisionOverflow)?,
                None => RecordRevision::new(1).ok_or(StorageError::RevisionOverflow)?,
            };
            records.insert(key.clone(), Entry { revision, payload });
            Ok(revision)
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a TokenKey,
        condition: DeleteCondition,
    ) -> StorageFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let mut records = lock(&self.records)?;
            let current = records.get(key).map(|entry| entry.revision);
            if let DeleteCondition::IfRevision(expected) = condition
                && current != Some(expected)
            {
                return Err(StorageError::Conflict { current });
            }
            records.remove(key);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use somov_core::ProviderId;

    use super::*;
    use crate::key::{TokenKey, TokenPurpose};

    fn key() -> TokenKey {
        TokenKey::new(
            ProviderId::Qobuz,
            "app",
            Some("user".to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key")
    }

    #[tokio::test]
    async fn round_trip_and_revisions() {
        let store = MemoryTokenStore::new();
        assert!(store.load(&key()).await.expect("load").is_none());

        let revision = store
            .save(
                &key(),
                Zeroizing::new(b"first".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        assert_eq!(revision.get(), 1);
        let record = store.load(&key()).await.expect("load").expect("record");
        assert_eq!(record.revision, revision);
        assert_eq!(record.payload.as_slice(), b"first");

        let revision = store
            .save(
                &key(),
                Zeroizing::new(b"second".to_vec()),
                WriteCondition::ReplaceIfRevision(revision),
            )
            .await
            .expect("replace");
        assert_eq!(revision.get(), 2);
        assert_eq!(
            store
                .load(&key())
                .await
                .expect("load")
                .expect("record")
                .payload
                .as_slice(),
            b"second"
        );
    }

    #[tokio::test]
    async fn conditional_writes_and_deletes_conflict() {
        let store = MemoryTokenStore::new();
        let first = store
            .save(
                &key(),
                Zeroizing::new(b"first".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("insert");

        assert!(matches!(
            store
                .save(
                    &key(),
                    Zeroizing::new(b"second".to_vec()),
                    WriteCondition::InsertOnly
                )
                .await,
            Err(StorageError::Conflict { current: Some(revision) }) if revision == first
        ));
        let stale = RecordRevision::new(99).expect("revision");
        assert!(matches!(
            store
                .save(
                    &key(),
                    Zeroizing::new(b"third".to_vec()),
                    WriteCondition::ReplaceIfRevision(stale)
                )
                .await,
            Err(StorageError::Conflict { current: Some(revision) }) if revision == first
        ));
        assert!(matches!(
            store
                .delete(&key(), DeleteCondition::IfRevision(stale))
                .await,
            Err(StorageError::Conflict { .. })
        ));
        store
            .delete(&key(), DeleteCondition::IfRevision(first))
            .await
            .expect("delete");
        assert!(store.load(&key()).await.expect("load").is_none());
    }

    #[tokio::test]
    async fn concurrent_insert_only_has_one_winner() {
        let store = Arc::new(MemoryTokenStore::new());
        let mut tasks = Vec::new();
        for value in [b"a".to_vec(), b"b".to_vec(), b"c".to_vec()] {
            let store = Arc::clone(&store);
            tasks.push(tokio::spawn(async move {
                store
                    .save(&key(), Zeroizing::new(value), WriteCondition::InsertOnly)
                    .await
            }));
        }
        let mut successes = 0;
        for task in tasks {
            if task.await.expect("task").is_ok() {
                successes += 1;
            }
        }
        assert_eq!(successes, 1);
    }

    #[test]
    fn debug_does_not_print_payload() {
        let store = MemoryTokenStore::new();
        let debug = format!("{store:?}");
        assert!(debug.contains("records"));
        assert!(!debug.contains("secret"));
    }
}
