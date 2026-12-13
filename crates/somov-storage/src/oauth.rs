//! OAuth transaction state storage contract.
//!
//! Providers currently use Client Credentials or provider-specific token login, so
//! no OAuth flow is wired to this store in M3.6. The contract exists for a future
//! documented/authorized Authorization Code + PKCE flow and is backed by PostgreSQL.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use crate::error::StorageError;
use crate::store::StorageFuture;

/// OAuth transaction status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OAuthStateStatus {
    /// Waiting for callback.
    Pending,
    /// Consumed exactly once.
    Consumed,
}

/// One OAuth transaction record. Only hashes are persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthStateRecord {
    /// SHA-256 hash of the OAuth state value.
    pub state_hash: String,
    /// Application/client scope.
    pub application: String,
    /// User/account scope when applicable.
    pub account: Option<String>,
    /// SHA-256 hash of the PKCE code verifier.
    pub pkce_verifier_hash: String,
    /// Creation Unix seconds.
    pub created_at: u64,
    /// Expiry Unix seconds.
    pub expires_at: u64,
}

impl OAuthStateRecord {
    /// Creates and validates a record.
    pub fn new(
        state_hash: String,
        application: String,
        account: Option<String>,
        pkce_verifier_hash: String,
        created_at: u64,
        expires_at: u64,
    ) -> Result<Self, StorageError> {
        if state_hash.len() != 43
            || pkce_verifier_hash.len() != 43
            || application.trim().is_empty()
            || created_at == 0
            || expires_at <= created_at
        {
            return Err(StorageError::InvalidRecord);
        }
        Ok(Self {
            state_hash,
            application,
            account,
            pkce_verifier_hash,
            created_at,
            expires_at,
        })
    }
}

/// Result of an atomic consume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumedOAuthState {
    /// Scope returned for caller validation.
    pub application: String,
    /// Account scope returned for caller validation.
    pub account: Option<String>,
    /// Hashed PKCE verifier for constant-time verification.
    pub pkce_verifier_hash: String,
    /// Creation time.
    pub created_at: u64,
    /// Expiry time.
    pub expires_at: u64,
    /// Consumed status.
    pub status: OAuthStateStatus,
    /// Consume time.
    pub consumed_at: u64,
}

/// Portable OAuth state store.
#[cfg(not(target_arch = "wasm32"))]
pub trait OAuthStateStore: Send + Sync {
    /// Inserts a pending transaction; duplicate state is a conflict.
    fn insert(&self, record: OAuthStateRecord) -> StorageFuture<'_, Result<(), StorageError>>;

    /// Atomically consumes a pending, unexpired state scoped to application/account.
    fn consume<'a>(
        &'a self,
        state_hash: &'a str,
        application: &'a str,
        account: Option<&'a str>,
        now: u64,
    ) -> StorageFuture<'a, Result<Option<ConsumedOAuthState>, StorageError>>;
}

/// Portable OAuth state store for wasm32.
#[cfg(target_arch = "wasm32")]
pub trait OAuthStateStore {
    /// Inserts a pending transaction; duplicate state is a conflict.
    fn insert(&self, record: OAuthStateRecord) -> StorageFuture<'_, Result<(), StorageError>>;

    /// Atomically consumes a pending, unexpired state scoped to application/account.
    fn consume<'a>(
        &'a self,
        state_hash: &'a str,
        application: &'a str,
        account: Option<&'a str>,
        now: u64,
    ) -> StorageFuture<'a, Result<Option<ConsumedOAuthState>, StorageError>>;
}

/// Shared OAuth state store handle.
pub type SharedOAuthStateStore = Arc<dyn OAuthStateStore>;

/// Stores a single-use in-memory OAuth transaction for tests/ephemeral use.
type RecordEntry = (OAuthStateRecord, OAuthStateStatus, Option<u64>);

/// In-memory single-use OAuth state store for tests.
pub struct MemoryOAuthStateStore {
    records: Mutex<HashMap<String, RecordEntry>>,
}

impl MemoryOAuthStateStore {
    /// Creates an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            records: Mutex::new(HashMap::new()),
        }
    }
}

impl Default for MemoryOAuthStateStore {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for MemoryOAuthStateStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.records.lock().map_or(0, |records| records.len());
        formatter
            .debug_struct("MemoryOAuthStateStore")
            .field("records", &count)
            .finish()
    }
}

#[allow(clippy::elidable_lifetime_names)]
impl OAuthStateStore for MemoryOAuthStateStore {
    fn insert<'a>(
        &'a self,
        record: OAuthStateRecord,
    ) -> StorageFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let mut records = self.records.lock().map_err(|_| StorageError::Unavailable)?;
            if records.contains_key(&record.state_hash) {
                return Err(StorageError::Conflict { current: None });
            }
            records.insert(
                record.state_hash.clone(),
                (record, OAuthStateStatus::Pending, None),
            );
            Ok(())
        })
    }

    fn consume<'a>(
        &'a self,
        state_hash: &'a str,
        application: &'a str,
        account: Option<&'a str>,
        now: u64,
    ) -> StorageFuture<'a, Result<Option<ConsumedOAuthState>, StorageError>> {
        Box::pin(async move {
            let mut records = self.records.lock().map_err(|_| StorageError::Unavailable)?;
            let Some((record, status, consumed_at)) = records.get_mut(state_hash) else {
                return Ok(None);
            };
            if *status != OAuthStateStatus::Pending
                || record.application != application
                || record.account.as_deref() != account
                || now >= record.expires_at
                || now < record.created_at
            {
                return Ok(None);
            }
            *status = OAuthStateStatus::Consumed;
            *consumed_at = Some(now);
            Ok(Some(ConsumedOAuthState {
                application: record.application.clone(),
                account: record.account.clone(),
                pkce_verifier_hash: record.pkce_verifier_hash.clone(),
                created_at: record.created_at,
                expires_at: record.expires_at,
                status: OAuthStateStatus::Consumed,
                consumed_at: now,
            }))
        })
    }
}

/// Hashes an OAuth state value for storage/lookup.
#[must_use]
pub fn hash_oauth_state(state: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(state.as_bytes()))
}

/// Hashes a PKCE code verifier for storage.
#[must_use]
pub fn hash_pkce_verifier(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Constant-time PKCE hash comparison.
#[must_use]
pub fn verify_pkce_verifier(verifier: &str, expected_hash: &str) -> bool {
    let actual = hash_pkce_verifier(verifier);
    if actual.len() != expected_hash.len() {
        return false;
    }
    actual
        .bytes()
        .zip(expected_hash.bytes())
        .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(state: &str, app: &str, account: Option<&str>) -> OAuthStateRecord {
        OAuthStateRecord::new(
            hash_oauth_state(state),
            app.to_owned(),
            account.map(str::to_owned),
            hash_pkce_verifier("verifier"),
            1_000,
            2_000,
        )
        .expect("record")
    }

    #[tokio::test]
    async fn state_is_single_use_and_scoped() {
        let store = MemoryOAuthStateStore::new();
        let state = record("state", "app", Some("user"));
        store.insert(state.clone()).await.expect("insert");

        assert!(
            store
                .consume(&state.state_hash, "other-app", Some("user"), 1_100)
                .await
                .expect("consume")
                .is_none()
        );
        assert!(
            store
                .consume(&state.state_hash, "app", Some("other-user"), 1_100)
                .await
                .expect("consume")
                .is_none()
        );
        let consumed = store
            .consume(&state.state_hash, "app", Some("user"), 1_100)
            .await
            .expect("consume")
            .expect("consumed");
        assert_eq!(consumed.status, OAuthStateStatus::Consumed);
        assert!(verify_pkce_verifier(
            "verifier",
            &consumed.pkce_verifier_hash
        ));
        assert!(!verify_pkce_verifier("wrong", &consumed.pkce_verifier_hash));
        assert!(
            store
                .consume(&state.state_hash, "app", Some("user"), 1_100)
                .await
                .expect("replay")
                .is_none()
        );
    }

    #[tokio::test]
    async fn expired_and_duplicate_states_are_rejected() {
        let store = MemoryOAuthStateStore::new();
        let state = record("state", "app", None);
        store.insert(state.clone()).await.expect("insert");
        assert!(matches!(
            store.insert(state.clone()).await,
            Err(StorageError::Conflict { .. })
        ));
        assert!(
            store
                .consume(&state.state_hash, "app", None, 2_000)
                .await
                .expect("expired")
                .is_none()
        );
    }
}
