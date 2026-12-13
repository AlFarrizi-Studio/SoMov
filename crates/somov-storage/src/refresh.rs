//! Cross-instance token refresh coordination.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use somov_core::SharedClock;

use crate::error::StorageError;
use crate::key::TokenKey;
use crate::store::StorageFuture;

/// A granted refresh lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshLease {
    /// Opaque owner identifier.
    pub owner: String,
    /// Unix second at which the lease expires.
    pub expires_at: u64,
}

/// Atomic per-key refresh lease contract.
#[cfg(not(target_arch = "wasm32"))]
pub trait RefreshCoordinator: Send + Sync {
    /// Acquires a lease, returning `None` when another owner is active.
    fn acquire<'a>(
        &'a self,
        key: &'a TokenKey,
        ttl_seconds: u64,
    ) -> StorageFuture<'a, Result<Option<RefreshLease>, StorageError>>;

    /// Releases a lease only when `owner` still owns it.
    fn release<'a>(
        &'a self,
        key: &'a TokenKey,
        owner: &'a str,
    ) -> StorageFuture<'a, Result<(), StorageError>>;
}

/// Atomic per-key refresh lease contract for wasm32.
#[cfg(target_arch = "wasm32")]
pub trait RefreshCoordinator {
    /// Acquires a lease, returning `None` when another owner is active.
    fn acquire<'a>(
        &'a self,
        key: &'a TokenKey,
        ttl_seconds: u64,
    ) -> StorageFuture<'a, Result<Option<RefreshLease>, StorageError>>;

    /// Releases a lease only when `owner` still owns it.
    fn release<'a>(
        &'a self,
        key: &'a TokenKey,
        owner: &'a str,
    ) -> StorageFuture<'a, Result<(), StorageError>>;
}

/// Shared refresh coordinator handle.
pub type SharedRefreshCoordinator = Arc<dyn RefreshCoordinator>;

/// In-memory refresh coordinator for tests and explicitly ephemeral deployments.
pub struct MemoryRefreshCoordinator {
    clock: SharedClock,
    leases: Mutex<HashMap<TokenKey, RefreshLease>>,
    owner_counter: AtomicU64,
}

impl MemoryRefreshCoordinator {
    /// Creates a coordinator using `clock` as authoritative time.
    #[must_use]
    pub fn new(clock: SharedClock) -> Self {
        Self {
            clock,
            leases: Mutex::new(HashMap::new()),
            owner_counter: AtomicU64::new(1),
        }
    }
}

impl fmt::Debug for MemoryRefreshCoordinator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.leases.lock().map_or(0, |leases| leases.len());
        formatter
            .debug_struct("MemoryRefreshCoordinator")
            .field("leases", &count)
            .finish_non_exhaustive()
    }
}

impl RefreshCoordinator for MemoryRefreshCoordinator {
    fn acquire<'a>(
        &'a self,
        key: &'a TokenKey,
        ttl_seconds: u64,
    ) -> StorageFuture<'a, Result<Option<RefreshLease>, StorageError>> {
        Box::pin(async move {
            let now = self
                .clock
                .now()
                .map_err(|_| StorageError::Unavailable)?
                .get();
            let now = u64::try_from(now).map_err(|_| StorageError::Unavailable)?;
            let mut leases = self.leases.lock().map_err(|_| StorageError::Unavailable)?;
            if let Some(existing) = leases.get(key)
                && existing.expires_at > now
            {
                return Ok(None);
            }
            let owner = format!(
                "memory-{}",
                self.owner_counter.fetch_add(1, Ordering::SeqCst)
            );
            let lease = RefreshLease {
                owner,
                expires_at: now.saturating_add(ttl_seconds.max(1)),
            };
            leases.insert(key.clone(), lease.clone());
            Ok(Some(lease))
        })
    }

    fn release<'a>(
        &'a self,
        key: &'a TokenKey,
        owner: &'a str,
    ) -> StorageFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let mut leases = self.leases.lock().map_err(|_| StorageError::Unavailable)?;
            if leases.get(key).is_some_and(|lease| lease.owner == owner) {
                leases.remove(key);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use somov_core::{ManualClock, ProviderId};

    use super::*;
    use crate::key::TokenPurpose;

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
    async fn acquire_conflict_expiry_and_release() {
        let manual = Arc::new(ManualClock::new(1_000));
        let clock: SharedClock = Arc::clone(&manual) as SharedClock;
        let coordinator = MemoryRefreshCoordinator::new(clock);
        let key = key();
        let lease = coordinator
            .acquire(&key, 10)
            .await
            .expect("acquire")
            .expect("lease");
        assert!(
            coordinator
                .acquire(&key, 10)
                .await
                .expect("acquire")
                .is_none()
        );
        coordinator
            .release(&key, "stale-owner")
            .await
            .expect("stale release");
        assert!(
            coordinator
                .acquire(&key, 10)
                .await
                .expect("acquire")
                .is_none()
        );

        manual.set(1_011);
        let recovered = coordinator
            .acquire(&key, 10)
            .await
            .expect("recover")
            .expect("stale lease recovered");
        assert_ne!(recovered.owner, lease.owner);
        coordinator
            .release(&key, &recovered.owner)
            .await
            .expect("release");
        assert!(
            coordinator
                .acquire(&key, 10)
                .await
                .expect("acquire")
                .is_some()
        );
    }

    #[tokio::test]
    async fn concurrent_acquire_has_one_owner() {
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let coordinator = Arc::new(MemoryRefreshCoordinator::new(clock));
        let key = Arc::new(key());
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let coordinator = Arc::clone(&coordinator);
            let key = Arc::clone(&key);
            tasks.push(tokio::spawn(async move {
                coordinator
                    .acquire(&key, 10)
                    .await
                    .expect("acquire")
                    .is_some()
            }));
        }
        let mut owners = 0;
        for task in tasks {
            if task.await.expect("task") {
                owners += 1;
            }
        }
        assert_eq!(owners, 1);
    }
}
