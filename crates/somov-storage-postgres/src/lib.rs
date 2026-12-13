//! PostgreSQL implementations of portable token/OAuth/refresh contracts.
//!
//! This crate is native-only and is used by the Vercel runtime. It never handles
//! plaintext provider tokens: callers wrap it with `EncryptedTokenStore`.

use std::collections::HashSet;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use getrandom::getrandom;
use somov_storage::{
    ConsumedOAuthState, DeleteCondition, OAuthStateRecord, OAuthStateStatus, OAuthStateStore,
    RecordRevision, RefreshCoordinator, RefreshLease, StorageError, StorageFuture, StoredRecord,
    TokenKey, TokenStore, WriteCondition,
};
use sqlx::Row;
use sqlx::postgres::{PgPool, PgPoolOptions};

/// Maximum encrypted token payload accepted by PostgreSQL.
pub const MAX_PAYLOAD_BYTES: usize = 128 * 1024;

/// Pool/backend wrapper.
#[derive(Clone)]
pub struct PostgresBackend {
    pool: PgPool,
}

impl PostgresBackend {
    /// Connects, applies migrations, and bounds the pool for serverless use.
    pub async fn connect(database_url: &str, max_connections: u32) -> Result<Self, StorageError> {
        let max_connections = max_connections.clamp(1, 20);
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .min_connections(0)
            .acquire_timeout(Duration::from_secs(5))
            .idle_timeout(Some(Duration::from_secs(300)))
            .connect(database_url)
            .await
            .map_err(map_sqlx)?;
        migrate(&pool).await?;
        Ok(Self { pool })
    }

    /// Returns a token store sharing the pool.
    #[must_use]
    pub fn token_store(&self) -> PostgresTokenStore {
        PostgresTokenStore {
            pool: self.pool.clone(),
        }
    }

    /// Returns a refresh coordinator sharing the pool.
    #[must_use]
    pub fn refresh_coordinator(&self) -> PostgresRefreshCoordinator {
        PostgresRefreshCoordinator {
            pool: self.pool.clone(),
        }
    }

    /// Returns an OAuth state store sharing the pool.
    ///
    /// This is a storage capability for an authorized OAuth flow. It is not
    /// injected into Vercel `AppState` because no provider OAuth flow is enabled.
    #[must_use]
    pub fn oauth_state_store(&self) -> PostgresOAuthStateStore {
        PostgresOAuthStateStore {
            pool: self.pool.clone(),
        }
    }

    /// Returns the underlying pool for integration tests/embedders.
    #[must_use]
    pub const fn pool(&self) -> &PgPool {
        &self.pool
    }
}

/// Stable transaction-scoped advisory lock key (`SOMOVMIG` in ASCII).
///
/// Every cold-start migrator takes this lock before inspecting
/// `schema_migrations`. PostgreSQL releases it automatically on commit or
/// rollback, including when a migration statement fails.
pub const MIGRATION_LOCK_ID: i64 = 0x534F_4D4F_564D_4947;

/// Maximum time a migration transaction waits to acquire the advisory lock.
///
/// The pool acquire timeout bounds waiting for a connection; this transaction-local
/// `lock_timeout` separately bounds waiting for the migration lock (and any table
/// lock taken by migration DDL). A timed-out migration returns
/// [`StorageError::Unavailable`] without applying schema or version rows, so the
/// next cold start can retry safely.
pub const MIGRATION_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

struct Migration {
    version: i64,
    statements: &'static [&'static str],
}

const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    statements: &[
        "CREATE TABLE IF NOT EXISTS token_records (
            scope_hash TEXT PRIMARY KEY,
            revision BIGINT NOT NULL CHECK (revision > 0 AND revision < 9223372036854775807),
            payload BYTEA NOT NULL
        )",
        "CREATE TABLE IF NOT EXISTS refresh_leases (
            scope_hash TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            expires_at BIGINT NOT NULL
        )",
        "CREATE TABLE IF NOT EXISTS oauth_states (
            state_hash TEXT PRIMARY KEY,
            application TEXT NOT NULL,
            account TEXT,
            pkce_verifier_hash TEXT NOT NULL,
            status TEXT NOT NULL CHECK (status IN ('pending','consumed')),
            created_at BIGINT NOT NULL,
            expires_at BIGINT NOT NULL,
            consumed_at BIGINT
        )",
    ],
}];

async fn migrate(pool: &PgPool) -> Result<(), StorageError> {
    let mut transaction = pool.begin().await.map_err(map_sqlx)?;

    // Bound every lock wait in this transaction, including the advisory lock
    // below and table locks taken by migration DDL. `set_config` is
    // transaction-local, so the timeout cannot leak into later pool users.
    let lock_timeout_ms = MIGRATION_LOCK_TIMEOUT.as_millis();
    sqlx::query("SELECT set_config('lock_timeout', $1, true)")
        .bind(format!("{lock_timeout_ms}ms"))
        .execute(&mut *transaction)
        .await
        .map_err(map_sqlx)?;

    // The lock is acquired before the migrations table is created so even the
    // bootstrap step is serialized. `pg_advisory_xact_lock` blocks concurrent
    // migrators until `lock_timeout` expires, and PostgreSQL releases the lock
    // when this transaction ends.
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(MIGRATION_LOCK_ID)
        .execute(&mut *transaction)
        .await
        .map_err(map_sqlx)?;

    sqlx::query(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version BIGINT PRIMARY KEY,
            applied_at BIGINT NOT NULL
        )",
    )
    .execute(&mut *transaction)
    .await
    .map_err(map_sqlx)?;

    let applied = sqlx::query("SELECT version FROM schema_migrations")
        .fetch_all(&mut *transaction)
        .await
        .map_err(map_sqlx)?
        .into_iter()
        .map(|row| row.try_get::<i64, _>("version").map_err(map_sqlx))
        .collect::<Result<HashSet<_>, _>>()?;

    for migration in MIGRATIONS {
        if applied.contains(&migration.version) {
            continue;
        }
        for statement in migration.statements {
            sqlx::query(statement)
                .execute(&mut *transaction)
                .await
                .map_err(map_sqlx)?;
        }
        sqlx::query(
            "INSERT INTO schema_migrations (version, applied_at)
             VALUES ($1, EXTRACT(EPOCH FROM now())::BIGINT)",
        )
        .bind(migration.version)
        .execute(&mut *transaction)
        .await
        .map_err(map_sqlx)?;
    }

    transaction.commit().await.map_err(map_sqlx)?;
    Ok(())
}

/// PostgreSQL token store.
#[derive(Clone)]
pub struct PostgresTokenStore {
    pool: PgPool,
}

impl TokenStore for PostgresTokenStore {
    fn load<'a>(
        &'a self,
        key: &'a TokenKey,
    ) -> StorageFuture<'a, Result<Option<StoredRecord>, StorageError>> {
        Box::pin(async move {
            let row =
                sqlx::query("SELECT revision, payload FROM token_records WHERE scope_hash = $1")
                    .bind(key.scope_hash())
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(map_sqlx)?;
            let Some(row) = row else {
                return Ok(None);
            };
            let revision = revision_from_i64(row.try_get("revision").map_err(map_sqlx)?)?;
            let payload: Vec<u8> = row.try_get("payload").map_err(map_sqlx)?;
            Ok(Some(StoredRecord {
                revision,
                payload: zeroize::Zeroizing::new(payload),
                legacy_plaintext: false,
            }))
        })
    }

    fn save<'a>(
        &'a self,
        key: &'a TokenKey,
        payload: zeroize::Zeroizing<Vec<u8>>,
        condition: WriteCondition,
    ) -> StorageFuture<'a, Result<RecordRevision, StorageError>> {
        Box::pin(async move {
            if payload.len() > MAX_PAYLOAD_BYTES {
                return Err(StorageError::InvalidRecord);
            }
            let scope = key.scope_hash();
            match condition {
                WriteCondition::InsertOnly => {
                    let row = sqlx::query(
                        "INSERT INTO token_records (scope_hash, revision, payload)
                         VALUES ($1, 1, $2)
                         ON CONFLICT (scope_hash) DO NOTHING
                         RETURNING revision",
                    )
                    .bind(&scope)
                    .bind(payload.as_slice())
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(map_sqlx)?;
                    if let Some(row) = row {
                        return revision_from_i64(row.try_get("revision").map_err(map_sqlx)?);
                    }
                    Err(StorageError::Conflict {
                        current: self.current_revision(&scope).await?,
                    })
                }
                WriteCondition::ReplaceIfRevision(expected) => {
                    let next = expected.next().ok_or(StorageError::RevisionOverflow)?;
                    let row = sqlx::query(
                        "UPDATE token_records
                         SET revision = $3, payload = $4
                         WHERE scope_hash = $1 AND revision = $2
                         RETURNING revision",
                    )
                    .bind(&scope)
                    .bind(revision_to_i64(expected)?)
                    .bind(revision_to_i64(next)?)
                    .bind(payload.as_slice())
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(map_sqlx)?;
                    if let Some(row) = row {
                        return revision_from_i64(row.try_get("revision").map_err(map_sqlx)?);
                    }
                    Err(StorageError::Conflict {
                        current: self.current_revision(&scope).await?,
                    })
                }
                WriteCondition::Unconditional => {
                    let row = sqlx::query(
                        "INSERT INTO token_records (scope_hash, revision, payload)
                         VALUES ($1, 1, $2)
                         ON CONFLICT (scope_hash) DO UPDATE
                         SET revision = token_records.revision + 1,
                             payload = EXCLUDED.payload
                         RETURNING revision",
                    )
                    .bind(&scope)
                    .bind(payload.as_slice())
                    .fetch_one(&self.pool)
                    .await
                    .map_err(|error| {
                        if is_check_violation(&error) {
                            StorageError::RevisionOverflow
                        } else {
                            map_sqlx(error)
                        }
                    })?;
                    revision_from_i64(row.try_get("revision").map_err(map_sqlx)?)
                }
            }
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a TokenKey,
        condition: DeleteCondition,
    ) -> StorageFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let scope = key.scope_hash();
            let result = match condition {
                DeleteCondition::Any => {
                    sqlx::query("DELETE FROM token_records WHERE scope_hash = $1")
                        .bind(&scope)
                        .execute(&self.pool)
                        .await
                }
                DeleteCondition::IfRevision(expected) => {
                    sqlx::query(
                        "DELETE FROM token_records
                         WHERE scope_hash = $1 AND revision = $2",
                    )
                    .bind(&scope)
                    .bind(revision_to_i64(expected)?)
                    .execute(&self.pool)
                    .await
                }
            }
            .map_err(map_sqlx)?;
            if let DeleteCondition::IfRevision(_) = condition
                && result.rows_affected() == 0
            {
                return Err(StorageError::Conflict {
                    current: self.current_revision(&scope).await?,
                });
            }
            Ok(())
        })
    }
}

impl PostgresTokenStore {
    async fn current_revision(&self, scope: &str) -> Result<Option<RecordRevision>, StorageError> {
        let row = sqlx::query("SELECT revision FROM token_records WHERE scope_hash = $1")
            .bind(scope)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx)?;
        row.map(|row| {
            row.try_get("revision")
                .map_err(map_sqlx)
                .and_then(revision_from_i64)
        })
        .transpose()
    }
}

/// PostgreSQL-backed atomic refresh coordinator.
#[derive(Clone)]
pub struct PostgresRefreshCoordinator {
    pool: PgPool,
}

impl RefreshCoordinator for PostgresRefreshCoordinator {
    fn acquire<'a>(
        &'a self,
        key: &'a TokenKey,
        ttl_seconds: u64,
    ) -> StorageFuture<'a, Result<Option<RefreshLease>, StorageError>> {
        Box::pin(async move {
            if ttl_seconds == 0 || ttl_seconds > 300 {
                return Err(StorageError::InvalidRecord);
            }
            let mut owner_bytes = [0_u8; 16];
            getrandom(&mut owner_bytes).map_err(|_| StorageError::Unavailable)?;
            let owner = URL_SAFE_NO_PAD.encode(owner_bytes);
            let row = sqlx::query(
                "INSERT INTO refresh_leases (scope_hash, owner, expires_at)
                 VALUES ($1, $2, EXTRACT(EPOCH FROM now())::BIGINT + $3)
                 ON CONFLICT (scope_hash) DO UPDATE
                 SET owner = EXCLUDED.owner, expires_at = EXCLUDED.expires_at
                 WHERE refresh_leases.expires_at <= EXTRACT(EPOCH FROM now())::BIGINT
                 RETURNING owner, expires_at",
            )
            .bind(key.scope_hash())
            .bind(owner)
            .bind(i64::try_from(ttl_seconds).map_err(|_| StorageError::InvalidRecord)?)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx)?;
            let Some(row) = row else {
                return Ok(None);
            };
            Ok(Some(RefreshLease {
                owner: row.try_get("owner").map_err(map_sqlx)?,
                expires_at: u64::try_from(row.try_get::<i64, _>("expires_at").map_err(map_sqlx)?)
                    .map_err(|_| StorageError::Corrupt)?,
            }))
        })
    }

    fn release<'a>(
        &'a self,
        key: &'a TokenKey,
        owner: &'a str,
    ) -> StorageFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            sqlx::query("DELETE FROM refresh_leases WHERE scope_hash = $1 AND owner = $2")
                .bind(key.scope_hash())
                .bind(owner)
                .execute(&self.pool)
                .await
                .map_err(map_sqlx)?;
            Ok(())
        })
    }
}

/// PostgreSQL OAuth transaction store.
#[derive(Clone)]
pub struct PostgresOAuthStateStore {
    pool: PgPool,
}

impl OAuthStateStore for PostgresOAuthStateStore {
    fn insert(&self, record: OAuthStateRecord) -> StorageFuture<'_, Result<(), StorageError>> {
        Box::pin(async move {
            let result = sqlx::query(
                "INSERT INTO oauth_states
                 (state_hash, application, account, pkce_verifier_hash, status, created_at, expires_at)
                 VALUES ($1, $2, $3, $4, 'pending', $5, $6)
                 ON CONFLICT (state_hash) DO NOTHING",
            )
            .bind(&record.state_hash)
            .bind(&record.application)
            .bind(record.account.as_deref())
            .bind(&record.pkce_verifier_hash)
            .bind(i64::try_from(record.created_at).map_err(|_| StorageError::InvalidRecord)?)
            .bind(i64::try_from(record.expires_at).map_err(|_| StorageError::InvalidRecord)?)
            .execute(&self.pool)
            .await
            .map_err(map_sqlx)?;
            if result.rows_affected() == 0 {
                return Err(StorageError::Conflict { current: None });
            }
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
            let now = i64::try_from(now).map_err(|_| StorageError::InvalidRecord)?;
            let row = sqlx::query(
                "UPDATE oauth_states
                 SET status = 'consumed', consumed_at = $4
                 WHERE state_hash = $1
                   AND application = $2
                   AND account IS NOT DISTINCT FROM $3
                   AND status = 'pending'
                   AND expires_at > $4
                   AND created_at <= $4
                 RETURNING application, account, pkce_verifier_hash,
                           created_at, expires_at, consumed_at",
            )
            .bind(state_hash)
            .bind(application)
            .bind(account)
            .bind(now)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_sqlx)?;
            row.map(|row| {
                Ok(ConsumedOAuthState {
                    application: row.try_get("application").map_err(map_sqlx)?,
                    account: row.try_get("account").map_err(map_sqlx)?,
                    pkce_verifier_hash: row.try_get("pkce_verifier_hash").map_err(map_sqlx)?,
                    created_at: u64::try_from(
                        row.try_get::<i64, _>("created_at").map_err(map_sqlx)?,
                    )
                    .map_err(|_| StorageError::Corrupt)?,
                    expires_at: u64::try_from(
                        row.try_get::<i64, _>("expires_at").map_err(map_sqlx)?,
                    )
                    .map_err(|_| StorageError::Corrupt)?,
                    status: OAuthStateStatus::Consumed,
                    consumed_at: u64::try_from(
                        row.try_get::<i64, _>("consumed_at").map_err(map_sqlx)?,
                    )
                    .map_err(|_| StorageError::Corrupt)?,
                })
            })
            .transpose()
        })
    }
}

fn revision_to_i64(revision: RecordRevision) -> Result<i64, StorageError> {
    i64::try_from(revision.get()).map_err(|_| StorageError::RevisionOverflow)
}

fn revision_from_i64(revision: i64) -> Result<RecordRevision, StorageError> {
    if revision <= 0 {
        return Err(StorageError::Corrupt);
    }
    RecordRevision::new(u64::try_from(revision).map_err(|_| StorageError::Corrupt)?)
        .ok_or(StorageError::Corrupt)
}

fn map_sqlx(_error: sqlx::Error) -> StorageError {
    StorageError::Unavailable
}

fn is_check_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(sqlx::error::DatabaseError::is_check_violation)
}
