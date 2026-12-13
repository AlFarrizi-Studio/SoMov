//! PostgreSQL integration tests.
//!
//! `SOMOV_TEST_DATABASE_URL` is mandatory. CI provides a real PostgreSQL
//! service; local runs must point at a disposable test database. A missing
//! variable or connection failure fails the test explicitly instead of
//! silently skipping it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serial_test::serial;
use somov_core::ProviderId;
use somov_storage::{
    ConsumedOAuthState, DeleteCondition, EncryptedTokenStore, EncryptionKey, EncryptionKeyProvider,
    KeyId, OAuthStateRecord, OAuthStateStatus, OAuthStateStore, RefreshCoordinator,
    StaticKeyProvider, StorageError, TokenKey, TokenPurpose, TokenStore, WriteCondition,
    hash_oauth_state, hash_pkce_verifier, verify_pkce_verifier,
};
use somov_storage_postgres::{MIGRATION_LOCK_ID, MIGRATION_LOCK_TIMEOUT, PostgresBackend};
use sqlx::Row;
use zeroize::Zeroizing;

fn database_url() -> String {
    std::env::var("SOMOV_TEST_DATABASE_URL").unwrap_or_else(|_| {
        panic!(
            "SOMOV_TEST_DATABASE_URL is required for PostgreSQL integration tests; \
             provide a disposable PostgreSQL test database"
        )
    })
}

async fn backend() -> PostgresBackend {
    let backend = PostgresBackend::connect(&database_url(), 5)
        .await
        .expect("postgres");
    sqlx::query("TRUNCATE token_records, refresh_leases, oauth_states")
        .execute(backend.pool())
        .await
        .expect("truncate");
    backend
}

async fn reset_database() {
    let pool = sqlx::PgPool::connect(&database_url())
        .await
        .expect("postgres admin connection");
    for table in [
        "oauth_states",
        "refresh_leases",
        "token_records",
        "schema_migrations",
    ] {
        sqlx::query(&format!("DROP TABLE IF EXISTS {table}"))
            .execute(&pool)
            .await
            .expect("drop table");
    }
    pool.close().await;
}

fn key(account: &str) -> TokenKey {
    TokenKey::new(
        ProviderId::Qobuz,
        "app",
        Some(account.to_owned()),
        TokenPurpose::AccessToken,
    )
    .expect("key")
}

struct FixedNonce;

impl somov_storage::NonceSource for FixedNonce {
    fn nonce(&self) -> Result<[u8; 24], StorageError> {
        Ok([7_u8; 24])
    }
}

#[tokio::test]
#[serial]
async fn token_cas_load_replace_delete_and_scope_isolation() {
    let backend = backend().await;
    let store = backend.token_store();
    let left = key("user-1");
    let right = key("user-2");
    assert!(store.load(&left).await.expect("load").is_none());

    let first = store
        .save(
            &left,
            Zeroizing::new(b"cipher-a".to_vec()),
            WriteCondition::InsertOnly,
        )
        .await
        .expect("insert");
    assert_eq!(first.get(), 1);
    assert!(matches!(
        store
            .save(
                &left,
                Zeroizing::new(b"other".to_vec()),
                WriteCondition::InsertOnly
            )
            .await,
        Err(StorageError::Conflict { current: Some(current) }) if current == first
    ));
    let second = store
        .save(
            &left,
            Zeroizing::new(b"cipher-b".to_vec()),
            WriteCondition::ReplaceIfRevision(first),
        )
        .await
        .expect("replace");
    assert_eq!(second.get(), 2);
    assert!(store.load(&right).await.expect("load").is_none());
    assert!(matches!(
        store
            .delete(&left, DeleteCondition::IfRevision(first))
            .await,
        Err(StorageError::Conflict { .. })
    ));
    store
        .delete(&left, DeleteCondition::IfRevision(second))
        .await
        .expect("delete");
    assert!(store.load(&left).await.expect("load").is_none());
}

#[tokio::test]
#[serial]
async fn encrypted_postgres_store_persists_ciphertext_and_cold_starts() {
    let backend = backend().await;
    let keys: Arc<dyn EncryptionKeyProvider> = Arc::new(StaticKeyProvider::new(
        EncryptionKey::new(KeyId::new("primary").expect("id"), [9_u8; 32]),
    ));
    let store = Arc::new(EncryptedTokenStore::new(
        backend.token_store(),
        keys,
        Arc::new(FixedNonce),
        false,
    ));
    let scope = key("user-1");
    let plaintext = b"plaintext-token-record";
    store
        .save(
            &scope,
            Zeroizing::new(plaintext.to_vec()),
            WriteCondition::InsertOnly,
        )
        .await
        .expect("save");

    let raw: Vec<u8> = sqlx::query("SELECT payload FROM token_records WHERE scope_hash = $1")
        .bind(scope.scope_hash())
        .fetch_one(backend.pool())
        .await
        .expect("raw")
        .get("payload");
    assert!(
        !raw.windows(plaintext.len())
            .any(|window| window == plaintext)
    );

    let cold_backend = PostgresBackend::connect(&database_url(), 2)
        .await
        .expect("cold backend");
    let cold_keys = Arc::new(StaticKeyProvider::new(EncryptionKey::new(
        KeyId::new("primary").expect("id"),
        [9_u8; 32],
    )));
    let cold = EncryptedTokenStore::new(
        cold_backend.token_store(),
        cold_keys,
        Arc::new(FixedNonce),
        false,
    );
    let loaded = cold.load(&scope).await.expect("load").expect("record");
    assert_eq!(loaded.payload.as_slice(), b"plaintext-token-record");
    assert_eq!(loaded.revision.get(), 1);
}

#[tokio::test]
#[serial]
async fn encrypted_payload_cannot_be_reassigned_to_another_scope() {
    let backend = backend().await;
    let keys: Arc<dyn EncryptionKeyProvider> = Arc::new(StaticKeyProvider::new(
        EncryptionKey::new(KeyId::new("primary").expect("id"), [9_u8; 32]),
    ));
    let store = EncryptedTokenStore::new(
        backend.token_store(),
        Arc::clone(&keys),
        Arc::new(FixedNonce),
        false,
    );
    let left = key("scope-left");
    let right = key("scope-right");
    let plaintext = b"scope-bound-token";
    store
        .save(
            &left,
            Zeroizing::new(plaintext.to_vec()),
            WriteCondition::InsertOnly,
        )
        .await
        .expect("save left");

    let envelope: Vec<u8> = sqlx::query("SELECT payload FROM token_records WHERE scope_hash = $1")
        .bind(left.scope_hash())
        .fetch_one(backend.pool())
        .await
        .expect("left payload")
        .get("payload");
    sqlx::query(
        "INSERT INTO token_records (scope_hash, revision, payload)
         VALUES ($1, 1, $2)",
    )
    .bind(right.scope_hash())
    .bind(envelope)
    .execute(backend.pool())
    .await
    .expect("copy envelope to another scope");

    assert_eq!(
        store.load(&right).await.expect_err("scope reassignment"),
        StorageError::Decrypt,
        "AEAD associated data must bind the encrypted payload to its scope"
    );
    let left_record = store.load(&left).await.expect("left load").expect("left");
    assert_eq!(left_record.payload.as_slice(), plaintext);
}

#[tokio::test]
#[serial]
async fn modified_ciphertext_or_authentication_tag_is_rejected() {
    let backend = backend().await;
    let keys: Arc<dyn EncryptionKeyProvider> = Arc::new(StaticKeyProvider::new(
        EncryptionKey::new(KeyId::new("primary").expect("id"), [9_u8; 32]),
    ));
    let store = EncryptedTokenStore::new(
        backend.token_store(),
        Arc::clone(&keys),
        Arc::new(FixedNonce),
        false,
    );
    let scope = key("tamper");
    let plaintext = b"tampered-token-record";
    store
        .save(
            &scope,
            Zeroizing::new(plaintext.to_vec()),
            WriteCondition::InsertOnly,
        )
        .await
        .expect("save");

    let original: Vec<u8> = sqlx::query("SELECT payload FROM token_records WHERE scope_hash = $1")
        .bind(scope.scope_hash())
        .fetch_one(backend.pool())
        .await
        .expect("raw")
        .get("payload");
    assert!(
        !original
            .windows(plaintext.len())
            .any(|window| window == plaintext)
    );
    let envelope: serde_json::Value =
        serde_json::from_slice(&original).expect("encrypted envelope");
    let ciphertext = envelope["ct"].as_str().expect("ciphertext").to_owned();

    for position in ["ciphertext", "authentication-tag"] {
        let mut modified = envelope.clone();
        let index = if position == "ciphertext" {
            0
        } else {
            ciphertext.len() - 1
        };
        let current = ciphertext.as_bytes()[index];
        let replacement = if current == b'A' { "B" } else { "A" };
        let mut mutated_ciphertext = ciphertext.clone();
        mutated_ciphertext.replace_range(index..=index, replacement);
        modified["ct"] = serde_json::Value::String(mutated_ciphertext);
        let payload = serde_json::to_vec(&modified).expect("modified envelope");
        sqlx::query("UPDATE token_records SET payload = $2 WHERE scope_hash = $1")
            .bind(scope.scope_hash())
            .bind(payload)
            .execute(backend.pool())
            .await
            .expect("tamper");

        let cold = EncryptedTokenStore::new(
            backend.token_store(),
            Arc::clone(&keys),
            Arc::new(FixedNonce),
            false,
        );
        assert_eq!(
            cold.load(&scope).await.expect_err(position),
            StorageError::Decrypt,
            "{position} modification must fail authentication"
        );

        sqlx::query("UPDATE token_records SET payload = $2 WHERE scope_hash = $1")
            .bind(scope.scope_hash())
            .bind(&original)
            .execute(backend.pool())
            .await
            .expect("restore");
    }

    let cold = EncryptedTokenStore::new(backend.token_store(), keys, Arc::new(FixedNonce), false);
    let loaded = cold.load(&scope).await.expect("load").expect("record");
    assert_eq!(loaded.payload.as_slice(), plaintext);
}

#[tokio::test]
#[serial]
async fn concurrent_migrations_are_serialized_and_apply_version_once() {
    reset_database().await;
    let url = database_url();
    let barrier = Arc::new(tokio::sync::Barrier::new(8));
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let url = url.clone();
        let barrier = Arc::clone(&barrier);
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            PostgresBackend::connect(&url, 2).await.map(|_| ())
        }));
    }
    for task in tasks {
        task.await.expect("migration task").expect("migration");
    }

    let pool = sqlx::PgPool::connect(&url)
        .await
        .expect("verification connection");
    let version_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM schema_migrations WHERE version = 1")
            .fetch_one(&pool)
            .await
            .expect("migration count");
    assert_eq!(version_count, 1);
    for table in ["token_records", "refresh_leases", "oauth_states"] {
        let relation = format!("public.{table}");
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(relation)
            .fetch_one(&pool)
            .await
            .expect("table lookup");
        assert!(exists, "{table} must exist after concurrent migration");
    }
    pool.close().await;
}

#[tokio::test]
#[serial]
async fn failed_migration_rolls_back_schema_and_version() {
    reset_database().await;
    let url = database_url();
    let pool = sqlx::PgPool::connect(&url)
        .await
        .expect("verification connection");
    sqlx::query(
        "CREATE TABLE schema_migrations (
            version BIGINT PRIMARY KEY CHECK (version < 0),
            applied_at BIGINT NOT NULL
        )",
    )
    .execute(&pool)
    .await
    .expect("failing migrations table");

    let failure = PostgresBackend::connect(&url, 2).await;
    assert!(failure.is_err(), "migration must fail");

    let version_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schema_migrations")
        .fetch_one(&pool)
        .await
        .expect("version count");
    assert_eq!(version_count, 0);
    for table in ["token_records", "refresh_leases", "oauth_states"] {
        let relation = format!("public.{table}");
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(relation)
            .fetch_one(&pool)
            .await
            .expect("table lookup");
        assert!(!exists, "{table} must be rolled back");
    }

    sqlx::query("DROP TABLE schema_migrations")
        .execute(&pool)
        .await
        .expect("drop failing table");
    pool.close().await;

    let recovered = PostgresBackend::connect(&url, 2)
        .await
        .expect("recovered migration");
    let version_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schema_migrations")
        .fetch_one(recovered.pool())
        .await
        .expect("version count");
    assert_eq!(version_count, 1);
}

#[tokio::test]
#[serial]
async fn migration_lock_wait_is_bounded_and_retry_is_idempotent() {
    reset_database().await;
    let url = database_url();
    let holder = sqlx::PgPool::connect(&url)
        .await
        .expect("lock holder connection");
    let mut lock_transaction = holder.begin().await.expect("lock transaction");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(MIGRATION_LOCK_ID)
        .execute(&mut *lock_transaction)
        .await
        .expect("hold migration lock");

    let started = Instant::now();
    let timed_out = PostgresBackend::connect(&url, 2).await;
    let waited = started.elapsed();
    assert_eq!(
        timed_out.err(),
        Some(StorageError::Unavailable),
        "a held migration lock must surface as a transient storage error"
    );
    assert!(
        waited >= MIGRATION_LOCK_TIMEOUT,
        "migration must wait for the bounded lock timeout, waited {waited:?}"
    );
    assert!(
        waited < MIGRATION_LOCK_TIMEOUT + Duration::from_secs(15),
        "migration lock wait must stay bounded, waited {waited:?}"
    );

    let schema_created: bool =
        sqlx::query_scalar("SELECT to_regclass('public.schema_migrations') IS NOT NULL")
            .fetch_one(&holder)
            .await
            .expect("schema lookup");
    assert!(
        !schema_created,
        "a timed-out migration must not create schema"
    );

    lock_transaction.rollback().await.expect("release lock");

    let recovered = PostgresBackend::connect(&url, 2)
        .await
        .expect("retry after lock release");
    let applied_at: i64 =
        sqlx::query_scalar("SELECT applied_at FROM schema_migrations WHERE version = 1")
            .fetch_one(recovered.pool())
            .await
            .expect("applied_at");
    let version_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schema_migrations")
        .fetch_one(recovered.pool())
        .await
        .expect("version count");
    assert_eq!(version_count, 1);
    for table in ["token_records", "refresh_leases", "oauth_states"] {
        let relation = format!("public.{table}");
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(relation)
            .fetch_one(recovered.pool())
            .await
            .expect("table lookup");
        assert!(exists, "{table} must exist after retry");
    }

    let idempotent = PostgresBackend::connect(&url, 2)
        .await
        .expect("idempotent migration");
    let version_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schema_migrations")
        .fetch_one(idempotent.pool())
        .await
        .expect("idempotent version count");
    let applied_at_after: i64 =
        sqlx::query_scalar("SELECT applied_at FROM schema_migrations WHERE version = 1")
            .fetch_one(idempotent.pool())
            .await
            .expect("idempotent applied_at");
    assert_eq!(version_count, 1, "migration must apply exactly once");
    assert_eq!(
        applied_at_after, applied_at,
        "idempotent migration must not rewrite the applied version"
    );

    idempotent.pool().close().await;
    recovered.pool().close().await;
    holder.close().await;
}

#[tokio::test]
#[serial]
async fn oauth_state_is_single_use_expiring_and_scoped() {
    let backend = backend().await;
    let store = backend.oauth_state_store();
    let state = hash_oauth_state("state-value");
    let verifier_hash = hash_pkce_verifier("verifier");
    let record = OAuthStateRecord::new(
        state.clone(),
        "app".to_owned(),
        Some("user-1".to_owned()),
        verifier_hash.clone(),
        1_000,
        2_000,
    )
    .expect("record");
    store.insert(record.clone()).await.expect("insert");
    assert!(matches!(
        store.insert(record).await,
        Err(StorageError::Conflict { .. })
    ));
    assert!(
        store
            .consume(&state, "other-app", Some("user-1"), 1_100)
            .await
            .expect("scope")
            .is_none()
    );
    assert!(
        store
            .consume(&state, "app", Some("user-2"), 1_100)
            .await
            .expect("scope")
            .is_none()
    );
    let invocation = PostgresBackend::connect(&database_url(), 2)
        .await
        .expect("second invocation")
        .oauth_state_store();
    let consumed: ConsumedOAuthState = invocation
        .consume(&state, "app", Some("user-1"), 1_100)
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
            .consume(&state, "app", Some("user-1"), 1_100)
            .await
            .expect("replay")
            .is_none()
    );

    let expired = hash_oauth_state("expired-state");
    store
        .insert(
            OAuthStateRecord::new(
                expired.clone(),
                "app".to_owned(),
                None,
                verifier_hash,
                1_000,
                1_500,
            )
            .expect("record"),
        )
        .await
        .expect("insert");
    assert!(
        store
            .consume(&expired, "app", None, 1_500)
            .await
            .expect("expired")
            .is_none()
    );
}

#[tokio::test]
#[serial]
async fn refresh_lease_is_atomic_expiring_and_released() {
    let backend = backend().await;
    let coordinator = Arc::new(backend.refresh_coordinator());
    let scope = Arc::new(key("user-1"));

    let first = coordinator
        .acquire(&scope, 60)
        .await
        .expect("acquire")
        .expect("lease");
    assert!(
        coordinator
            .acquire(&scope, 60)
            .await
            .expect("acquire")
            .is_none()
    );
    coordinator
        .release(&scope, "stale-owner")
        .await
        .expect("stale release");
    assert!(
        coordinator
            .acquire(&scope, 60)
            .await
            .expect("acquire")
            .is_none()
    );
    coordinator
        .release(&scope, &first.owner)
        .await
        .expect("release");
    assert!(
        coordinator
            .acquire(&scope, 60)
            .await
            .expect("acquire")
            .is_some()
    );

    let mut tasks = Vec::new();
    let scope = Arc::new(key("user-2"));
    for _ in 0..8 {
        let coordinator = Arc::clone(&coordinator);
        let scope = Arc::clone(&scope);
        tasks.push(tokio::spawn(async move {
            coordinator
                .acquire(&scope, 60)
                .await
                .expect("acquire")
                .is_some()
        }));
    }
    let mut winners = 0;
    for task in tasks {
        if task.await.expect("task") {
            winners += 1;
        }
    }
    assert_eq!(winners, 1);
}

#[tokio::test]
#[serial]
async fn expired_refresh_lease_is_reacquired_using_database_time() {
    let backend = backend().await;
    let coordinator = backend.refresh_coordinator();
    let scope = key("lease-expiry");

    assert_eq!(
        coordinator.acquire(&scope, 0).await.expect_err("zero TTL"),
        StorageError::InvalidRecord
    );
    assert_eq!(
        coordinator
            .acquire(&scope, 301)
            .await
            .expect_err("oversized TTL"),
        StorageError::InvalidRecord
    );

    let first = coordinator
        .acquire(&scope, 60)
        .await
        .expect("acquire")
        .expect("lease");
    sqlx::query(
        "UPDATE refresh_leases
         SET expires_at = EXTRACT(EPOCH FROM now())::BIGINT - 1
         WHERE scope_hash = $1",
    )
    .bind(scope.scope_hash())
    .execute(backend.pool())
    .await
    .expect("expire lease");

    let second = coordinator
        .acquire(&scope, 60)
        .await
        .expect("reacquire")
        .expect("expired lease must be reacquired");
    assert_ne!(first.owner, second.owner);
    coordinator
        .release(&scope, &second.owner)
        .await
        .expect("release");
}

#[tokio::test]
#[serial]
async fn revision_overflow_and_database_failure_are_sanitized() {
    let backend = backend().await;
    let store = backend.token_store();
    let scope = key("user-1");
    store
        .save(
            &scope,
            Zeroizing::new(b"cipher".to_vec()),
            WriteCondition::InsertOnly,
        )
        .await
        .expect("insert");
    sqlx::query("UPDATE token_records SET revision = 9223372036854775806 WHERE scope_hash = $1")
        .bind(scope.scope_hash())
        .execute(backend.pool())
        .await
        .expect("bump revision");
    assert!(matches!(
        store
            .save(
                &scope,
                Zeroizing::new(b"next".to_vec()),
                WriteCondition::Unconditional
            )
            .await,
        Err(StorageError::RevisionOverflow)
    ));

    let failure =
        PostgresBackend::connect("postgres://postgres:postgres@127.0.0.1:1/somov_missing", 1).await;
    assert!(failure.is_err());
}
