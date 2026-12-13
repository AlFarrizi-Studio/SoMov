//! Integration tests for the persistent cache backends.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use somov_cache_persistent::{
    CacheBackend, CacheError, CacheKey, CacheLimits, CacheNamespace, FileCacheBackend,
    MemoryCacheBackend,
};
use somov_core::{ManualClock, ProviderId, UnixTimestamp};

fn timestamp(seconds: i64) -> UnixTimestamp {
    UnixTimestamp::new(seconds).expect("timestamp")
}

fn search_key(canonical: &str) -> CacheKey {
    CacheKey::new(ProviderId::Qobuz, CacheNamespace::Search, canonical, 1)
}

fn limits(entries: usize, bytes: u64) -> CacheLimits {
    CacheLimits::new(entries, bytes).expect("limits")
}

fn clock_at(seconds: i64) -> Arc<ManualClock> {
    Arc::new(ManualClock::new(seconds))
}

fn record_files(root: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(root)
        .expect("read cache dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    files.sort();
    files
}

fn assert_no_records(root: &Path) {
    assert_eq!(record_files(root).len(), 0, "unexpected cache records");
}

fn single_record(root: &Path) -> PathBuf {
    let files = record_files(root);
    assert_eq!(files.len(), 1, "expected exactly one record");
    files.into_iter().next().expect("record")
}

fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(path).expect("read record")).expect("record json")
}

fn write_json(path: &Path, value: &serde_json::Value) {
    std::fs::write(path, serde_json::to_vec(value).expect("encode")).expect("write record");
}

#[tokio::test]
async fn file_backend_round_trip_overwrite_and_remove() {
    let directory = tempfile::tempdir().expect("temp dir");
    let clock = clock_at(1_000);
    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock)
        .await
        .expect("open");
    let key = search_key("artist=song&limit=10");

    assert_eq!(backend.get(&key).await.expect("miss"), None);
    backend
        .put(key, b"first".to_vec(), timestamp(1_100))
        .await
        .expect("put");
    assert_eq!(
        backend.get(&key).await.expect("hit"),
        Some(b"first".to_vec())
    );

    backend
        .put(key, b"second".to_vec(), timestamp(1_100))
        .await
        .expect("overwrite");
    assert_eq!(
        backend.get(&key).await.expect("hit"),
        Some(b"second".to_vec())
    );
    assert_eq!(record_files(directory.path()).len(), 1);

    backend.remove(&key).await.expect("remove");
    assert_eq!(backend.get(&key).await.expect("miss"), None);
    assert_no_records(directory.path());
    backend.remove(&key).await.expect("idempotent remove");
}

#[tokio::test]
async fn file_backend_expiry_uses_injected_clock() {
    let directory = tempfile::tempdir().expect("temp dir");
    let clock = clock_at(1_000);
    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock.clone())
        .await
        .expect("open");
    let key = search_key("query");
    backend
        .put(key, b"payload".to_vec(), timestamp(1_010))
        .await
        .expect("put");

    clock.set(1_009);
    assert_eq!(
        backend.get(&key).await.expect("hit"),
        Some(b"payload".to_vec())
    );
    clock.set(1_010);
    assert_eq!(backend.get(&key).await.expect("expired"), None);
    assert_no_records(directory.path());

    backend
        .put(key, b"old".to_vec(), timestamp(1_050))
        .await
        .expect("put");
    backend
        .put(key, b"ignored".to_vec(), timestamp(1_010))
        .await
        .expect("expired put");
    assert_eq!(backend.get(&key).await.expect("miss"), None);
    assert_no_records(directory.path());
}

#[tokio::test]
async fn file_backend_enforces_entry_byte_and_value_bounds() {
    let directory = tempfile::tempdir().expect("temp dir");
    let clock = clock_at(1_000);
    let backend = FileCacheBackend::open(directory.path(), limits(2, 1_024), clock)
        .await
        .expect("open");
    backend
        .put(search_key("first"), b"1".to_vec(), timestamp(1_030))
        .await
        .expect("first");
    backend
        .put(search_key("second"), b"2".to_vec(), timestamp(1_020))
        .await
        .expect("second");
    backend
        .put(search_key("third"), b"3".to_vec(), timestamp(1_040))
        .await
        .expect("third");

    assert_eq!(backend.get(&search_key("second")).await.expect("get"), None);
    assert_eq!(
        backend.get(&search_key("first")).await.expect("get"),
        Some(b"1".to_vec())
    );
    assert_eq!(
        backend.get(&search_key("third")).await.expect("get"),
        Some(b"3".to_vec())
    );
    assert_eq!(record_files(directory.path()).len(), 2);

    let directory = tempfile::tempdir().expect("temp dir");
    let clock = clock_at(1_000);
    let backend = FileCacheBackend::open(directory.path(), limits(8, 10), clock)
        .await
        .expect("open");
    backend
        .put(search_key("large-first"), vec![1; 6], timestamp(1_100))
        .await
        .expect("first");
    backend
        .put(search_key("large-second"), vec![2; 6], timestamp(1_100))
        .await
        .expect("second");
    assert_eq!(
        backend.get(&search_key("large-first")).await.expect("get"),
        None
    );
    assert_eq!(
        backend.get(&search_key("large-second")).await.expect("get"),
        Some(vec![2; 6])
    );
    assert_eq!(record_files(directory.path()).len(), 1);
    assert_eq!(
        backend
            .put(search_key("oversized"), vec![0; 11], timestamp(1_100))
            .await
            .expect_err("oversized"),
        CacheError::ValueTooLarge
    );
}

#[tokio::test]
async fn file_backend_persists_across_restart() {
    let directory = tempfile::tempdir().expect("temp dir");
    let clock = clock_at(1_000);
    {
        let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock.clone())
            .await
            .expect("open");
        backend
            .put(search_key("first"), b"one".to_vec(), timestamp(1_100))
            .await
            .expect("first");
        backend
            .put(search_key("second"), b"two".to_vec(), timestamp(1_100))
            .await
            .expect("second");
    }

    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock)
        .await
        .expect("reopen");
    assert_eq!(
        backend.get(&search_key("first")).await.expect("first"),
        Some(b"one".to_vec())
    );
    assert_eq!(
        backend.get(&search_key("second")).await.expect("second"),
        Some(b"two".to_vec())
    );
}

#[tokio::test]
async fn startup_recovers_backup_and_removes_temp_files() {
    let directory = tempfile::tempdir().expect("temp dir");
    let clock = clock_at(1_000);
    {
        let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock.clone())
            .await
            .expect("open");
        backend
            .put(search_key("first"), b"one".to_vec(), timestamp(1_100))
            .await
            .expect("first");
        backend
            .put(search_key("second"), b"two".to_vec(), timestamp(1_100))
            .await
            .expect("second");
    }

    let records = record_files(directory.path());
    assert_eq!(records.len(), 2);
    let backup = records[0].with_file_name(format!(
        "{}.bak",
        records[0].file_name().expect("name").to_string_lossy()
    ));
    std::fs::rename(&records[0], &backup).expect("create backup");
    let stale_temp = directory.path().join(".cache-stale.json.1.2.tmp");
    std::fs::write(&stale_temp, b"partial").expect("stale temp");

    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock)
        .await
        .expect("reopen");
    assert!(!stale_temp.exists());
    assert_eq!(record_files(directory.path()).len(), 2);
    assert_eq!(
        backend.get(&search_key("first")).await.expect("first"),
        Some(b"one".to_vec())
    );
    assert_eq!(
        backend.get(&search_key("second")).await.expect("second"),
        Some(b"two".to_vec())
    );
}

#[tokio::test]
async fn corrupt_and_unsupported_records_are_misses() {
    let directory = tempfile::tempdir().expect("temp dir");
    let clock = clock_at(1_000);
    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock.clone())
        .await
        .expect("open");
    let key = search_key("query");

    backend
        .put(key, b"payload".to_vec(), timestamp(1_100))
        .await
        .expect("put");
    let record = single_record(directory.path());
    std::fs::write(&record, b"not json").expect("corrupt");
    assert_eq!(backend.get(&key).await.expect("corrupt miss"), None);
    assert_no_records(directory.path());

    backend
        .put(key, b"payload".to_vec(), timestamp(1_100))
        .await
        .expect("put");
    let record = single_record(directory.path());
    let mut value = read_json(&record);
    value["record_version"] = serde_json::json!(99);
    write_json(&record, &value);
    assert_eq!(backend.get(&key).await.expect("unsupported miss"), None);
    assert_no_records(directory.path());

    backend
        .put(key, b"payload".to_vec(), timestamp(1_100))
        .await
        .expect("put");
    let record = single_record(directory.path());
    let mut value = read_json(&record);
    value.as_object_mut().expect("object").remove("payload");
    write_json(&record, &value);
    assert_eq!(backend.get(&key).await.expect("schema miss"), None);
    assert_no_records(directory.path());

    backend
        .put(key, b"payload".to_vec(), timestamp(1_100))
        .await
        .expect("put");
    drop(backend);
    let record = single_record(directory.path());
    std::fs::write(record, b"still not json").expect("corrupt");

    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock)
        .await
        .expect("reopen");
    assert_eq!(backend.get(&key).await.expect("miss"), None);
    assert_no_records(directory.path());
}

#[tokio::test]
async fn renamed_record_does_not_satisfy_another_key() {
    let directory = tempfile::tempdir().expect("temp dir");
    let clock = clock_at(1_000);
    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock.clone())
        .await
        .expect("open");
    let first = search_key("first");
    let second = search_key("second");

    backend
        .put(first, b"first-payload".to_vec(), timestamp(1_100))
        .await
        .expect("first");
    let first_bytes = std::fs::read(single_record(directory.path())).expect("read first");
    backend.remove(&first).await.expect("remove first");
    backend
        .put(second, b"second-payload".to_vec(), timestamp(1_100))
        .await
        .expect("second");
    let second_path = single_record(directory.path());
    std::fs::remove_file(&second_path).expect("remove second");
    std::fs::write(&second_path, first_bytes).expect("copy first over second");

    assert_eq!(backend.get(&second).await.expect("miss"), None);
    assert_no_records(directory.path());

    backend
        .put(first, b"first-payload".to_vec(), timestamp(1_100))
        .await
        .expect("first");
    let first_bytes = std::fs::read(single_record(directory.path())).expect("read first");
    backend.remove(&first).await.expect("remove first");
    backend
        .put(second, b"second-payload".to_vec(), timestamp(1_100))
        .await
        .expect("second");
    let second_path = single_record(directory.path());
    std::fs::remove_file(&second_path).expect("remove second");
    std::fs::write(&second_path, first_bytes).expect("copy first over second");
    drop(backend);

    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock)
        .await
        .expect("reopen");
    assert_eq!(backend.get(&second).await.expect("miss"), None);
    assert_no_records(directory.path());
}

#[tokio::test]
async fn startup_discards_expired_records() {
    let directory = tempfile::tempdir().expect("temp dir");
    let clock = clock_at(1_000);
    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock.clone())
        .await
        .expect("open");
    let key = search_key("query");
    backend
        .put(key, b"payload".to_vec(), timestamp(1_010))
        .await
        .expect("put");
    drop(backend);
    clock.set(1_020);

    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock)
        .await
        .expect("reopen");
    assert_eq!(backend.get(&key).await.expect("miss"), None);
    assert_no_records(directory.path());
}

#[tokio::test]
async fn concurrent_readers_and_writers_are_serialized() {
    let directory = tempfile::tempdir().expect("temp dir");
    let clock = clock_at(1_000);
    let backend = Arc::new(
        FileCacheBackend::open(directory.path(), limits(256, 1024 * 1024), clock)
            .await
            .expect("open"),
    );

    let mut tasks = Vec::new();
    for task in 0..6 {
        let backend = Arc::clone(&backend);
        tasks.push(tokio::spawn(async move {
            for index in 0..20 {
                let canonical = format!("task={task}&index={index}");
                let key = search_key(&canonical);
                let value = format!("value-{task}-{index}").into_bytes();
                backend
                    .put(key, value.clone(), timestamp(1_100))
                    .await
                    .expect("put");
                assert_eq!(backend.get(&key).await.expect("get"), Some(value));
            }
        }));
    }
    for task in tasks {
        task.await.expect("join");
    }

    for task in 0..6 {
        for index in 0..20 {
            let canonical = format!("task={task}&index={index}");
            assert_eq!(
                backend.get(&search_key(&canonical)).await.expect("get"),
                Some(format!("value-{task}-{index}").into_bytes())
            );
        }
    }
    assert_eq!(record_files(directory.path()).len(), 120);
}

#[tokio::test]
async fn unavailable_backend_and_invalid_limits_are_sanitized() {
    let directory = tempfile::tempdir().expect("temp dir");
    let file_root = directory.path().join("not-a-directory");
    std::fs::write(&file_root, b"file").expect("file root");
    assert_eq!(
        FileCacheBackend::open(&file_root, limits(8, 1_024), clock_at(1_000))
            .await
            .expect_err("unavailable"),
        CacheError::Unavailable
    );

    assert_eq!(
        CacheLimits::new(0, 1).expect_err("entries"),
        CacheError::InvalidConfiguration
    );
    assert_eq!(
        CacheLimits::new(1, 0).expect_err("bytes"),
        CacheError::InvalidConfiguration
    );
}

#[cfg(unix)]
#[tokio::test]
async fn unwritable_directory_is_sanitized_permission_failure() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().expect("temp dir");
    let backend = FileCacheBackend::open(directory.path(), limits(8, 1_024), clock_at(1_000))
        .await
        .expect("open");
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o500))
        .expect("chmod");
    let result = backend
        .put(search_key("query"), b"payload".to_vec(), timestamp(1_100))
        .await;
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
        .expect("restore");
    assert_eq!(result.expect_err("permission"), CacheError::Permission);
}

#[tokio::test]
async fn memory_backend_is_ephemeral_and_object_safe() {
    let clock = clock_at(1_000);
    let backend: Arc<dyn CacheBackend> =
        Arc::new(MemoryCacheBackend::new(limits(4, 1_024), clock.clone()));
    let key = search_key("query");
    backend
        .put(key, b"payload".to_vec(), timestamp(1_010))
        .await
        .expect("put");
    assert_eq!(
        backend.get(&key).await.expect("hit"),
        Some(b"payload".to_vec())
    );
    clock.set(1_010);
    assert_eq!(backend.get(&key).await.expect("expired"), None);
    backend.remove(&key).await.expect("remove");

    let restarted = MemoryCacheBackend::new(limits(4, 1_024), clock);
    assert_eq!(restarted.get(&key).await.expect("miss"), None);
}

#[test]
fn cache_key_is_deterministic_and_scope_sensitive() {
    let key = search_key("artist=song");
    assert_eq!(key, search_key("artist=song"));
    assert_ne!(key, search_key("artist=other"));
    assert_ne!(
        key,
        CacheKey::new(ProviderId::Tidal, CacheNamespace::Search, "artist=song", 1)
    );
    assert_ne!(
        key,
        CacheKey::new(
            ProviderId::Qobuz,
            CacheNamespace::Metadata,
            "artist=song",
            1
        )
    );
    assert_ne!(
        key,
        CacheKey::new(ProviderId::Qobuz, CacheNamespace::Search, "artist=song", 2)
    );
    assert_eq!(key.digest().len(), 32);
}
