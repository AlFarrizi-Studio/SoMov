//! Native file cache backend with atomic records and startup recovery.
//!
//! One local process owns the directory. Cross-process file locking is not
//! claimed. Record names are fixed-length base64 digests, never caller text.
//! Writes go to a unique temporary file followed by rename; on Windows the
//! previous record is moved to a backup first because `rename` does not replace
//! an existing destination. Startup removes temporary files, restores a backup
//! when the final record is missing, and drops corrupt, unsupported, or expired
//! records.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use somov_core::{SharedClock, UnixTimestamp};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

use crate::envelope::CacheEnvelope;
use crate::{CacheBackend, CacheError, CacheKey, CacheLimits};

const RECORD_PREFIX: &str = "cache-";
const RECORD_SUFFIX: &str = ".json";
const BACKUP_SUFFIX: &str = ".bak";
const TEMP_SUFFIX: &str = ".tmp";
const ENVELOPE_SLACK_BYTES: u64 = 4_096;
const DIGEST_TEXT_LEN: usize = 43;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy)]
struct EntryMeta {
    expires_at: UnixTimestamp,
    inserted_at: UnixTimestamp,
    payload_len: u64,
}

#[derive(Debug, Default)]
struct State {
    entries: HashMap<[u8; 32], EntryMeta>,
    total_bytes: u64,
}

enum EnvelopeRead {
    Missing,
    Corrupt,
    Valid(CacheEnvelope),
}

/// Native durable cache backend.
pub struct FileCacheBackend {
    root: PathBuf,
    limits: CacheLimits,
    clock: SharedClock,
    state: Mutex<State>,
}

impl FileCacheBackend {
    /// Opens or creates a cache rooted at `root` and performs startup recovery.
    ///
    /// The directory must be writable. Recovery removes stale temporary files,
    /// restores pending Windows backups, and discards corrupt, unsupported, or
    /// expired records before enforcing the configured bounds.
    pub async fn open(
        root: impl Into<PathBuf>,
        limits: CacheLimits,
        clock: SharedClock,
    ) -> Result<Self, CacheError> {
        let root = root.into();
        ensure_directory(&root).await?;
        let backend = Self {
            root,
            limits,
            clock,
            state: Mutex::new(State::default()),
        };
        backend.recover().await?;
        Ok(backend)
    }

    /// Returns the cache directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn now(&self) -> Result<UnixTimestamp, CacheError> {
        self.clock.now().map_err(|_| CacheError::Unavailable)
    }

    fn max_record_bytes(&self) -> u64 {
        self.limits
            .max_bytes()
            .saturating_mul(2)
            .saturating_add(ENVELOPE_SLACK_BYTES)
    }

    fn record_path(&self, key: &CacheKey) -> PathBuf {
        self.record_path_for_digest(key.digest())
    }

    fn record_path_for_digest(&self, digest: &[u8; 32]) -> PathBuf {
        self.root.join(record_file_name(digest))
    }

    async fn recover(&self) -> Result<(), CacheError> {
        let entries = read_directory(&self.root).await?;

        for (name, path) in &entries {
            if name.ends_with(TEMP_SUFFIX) {
                remove_file_if_present(path).await?;
            } else if let Some(target_name) = name.strip_suffix(BACKUP_SUFFIX) {
                let target = self.root.join(target_name);
                if tokio::fs::try_exists(&target).await.map_err(map_io_error)? {
                    remove_file_if_present(path).await?;
                } else {
                    tokio::fs::rename(path, &target)
                        .await
                        .map_err(map_io_error)?;
                }
            }
        }

        let now = self.now()?;
        let mut state = self.state.lock().await;
        for (name, path) in read_directory(&self.root).await? {
            let Some(digest) = parse_record_name(&name) else {
                continue;
            };
            match read_envelope_at(&path, self.max_record_bytes()).await? {
                EnvelopeRead::Missing => {}
                EnvelopeRead::Corrupt => remove_file_if_present(&path).await?,
                EnvelopeRead::Valid(envelope) => {
                    if !envelope.matches_digest(&digest) {
                        remove_file_if_present(&path).await?;
                        continue;
                    }
                    let Some(payload) = envelope.decode_payload() else {
                        remove_file_if_present(&path).await?;
                        continue;
                    };
                    let payload_len = value_len(&payload);
                    if payload_len > self.limits.max_bytes()
                        || envelope.expires_at.is_expired_at(now)
                    {
                        remove_file_if_present(&path).await?;
                        continue;
                    }
                    if let Some(previous) = state.entries.insert(
                        digest,
                        EntryMeta {
                            expires_at: envelope.expires_at,
                            inserted_at: envelope.inserted_at,
                            payload_len,
                        },
                    ) {
                        state.total_bytes = state.total_bytes.saturating_sub(previous.payload_len);
                    }
                    state.total_bytes = state.total_bytes.saturating_add(payload_len);
                }
            }
        }

        self.remove_expired_locked(&mut state, now).await?;
        self.enforce_bounds_locked(&mut state).await?;
        Ok(())
    }

    async fn get_at(
        &self,
        key: &CacheKey,
        now: UnixTimestamp,
    ) -> Result<Option<Vec<u8>>, CacheError> {
        let mut state = self.state.lock().await;
        let Some(meta) = state.entries.get(key.digest()).copied() else {
            return Ok(None);
        };
        let path = self.record_path(key);

        if meta.expires_at.is_expired_at(now) {
            let _ = remove_file_if_present(&path).await;
            remove_index_entry(&mut state, key.digest());
            return Ok(None);
        }

        let envelope = match read_envelope_at(&path, self.max_record_bytes()).await? {
            EnvelopeRead::Missing => {
                remove_index_entry(&mut state, key.digest());
                return Ok(None);
            }
            EnvelopeRead::Corrupt => {
                let _ = remove_file_if_present(&path).await;
                remove_index_entry(&mut state, key.digest());
                return Ok(None);
            }
            EnvelopeRead::Valid(envelope) => envelope,
        };

        if !envelope.matches_key(key) || envelope.expires_at.is_expired_at(now) {
            let _ = remove_file_if_present(&path).await;
            remove_index_entry(&mut state, key.digest());
            return Ok(None);
        }

        let Some(payload) = envelope.decode_payload() else {
            let _ = remove_file_if_present(&path).await;
            remove_index_entry(&mut state, key.digest());
            return Ok(None);
        };
        let payload_len = value_len(&payload);
        if payload_len > self.limits.max_bytes() {
            let _ = remove_file_if_present(&path).await;
            remove_index_entry(&mut state, key.digest());
            return Ok(None);
        }

        let previous_len = state
            .entries
            .get(key.digest())
            .map_or(0, |entry| entry.payload_len);
        state.total_bytes = state
            .total_bytes
            .saturating_sub(previous_len)
            .saturating_add(payload_len);
        if let Some(entry) = state.entries.get_mut(key.digest()) {
            entry.payload_len = payload_len;
            entry.expires_at = envelope.expires_at;
            entry.inserted_at = envelope.inserted_at;
        }
        if state.total_bytes > self.limits.max_bytes()
            || state.entries.len() > self.limits.max_entries()
        {
            self.enforce_bounds_locked(&mut state).await?;
        }
        Ok(Some(payload))
    }

    async fn put_at(
        &self,
        key: CacheKey,
        value: Vec<u8>,
        inserted_at: UnixTimestamp,
        expires_at: UnixTimestamp,
    ) -> Result<(), CacheError> {
        let payload_len = value_len(&value);
        if payload_len > self.limits.max_bytes() {
            return Err(CacheError::ValueTooLarge);
        }

        let path = self.record_path(&key);
        let mut state = self.state.lock().await;
        remove_index_entry(&mut state, key.digest());

        if expires_at.is_expired_at(inserted_at) {
            remove_file_if_present(&path).await?;
            return Ok(());
        }

        let envelope = CacheEnvelope::new(&key, &value, inserted_at, expires_at);
        let encoded = envelope.encode()?;

        self.remove_expired_locked(&mut state, inserted_at).await?;
        self.evict_until_fits_locked(&mut state, payload_len)
            .await?;
        write_record(&path, &encoded).await?;
        state.entries.insert(
            *key.digest(),
            EntryMeta {
                expires_at,
                inserted_at,
                payload_len,
            },
        );
        state.total_bytes = state.total_bytes.saturating_add(payload_len);
        Ok(())
    }

    async fn remove_inner(&self, key: &CacheKey) -> Result<(), CacheError> {
        let mut state = self.state.lock().await;
        remove_file_if_present(&self.record_path(key)).await?;
        remove_index_entry(&mut state, key.digest());
        Ok(())
    }

    async fn remove_expired_locked(
        &self,
        state: &mut State,
        now: UnixTimestamp,
    ) -> Result<(), CacheError> {
        let expired: Vec<[u8; 32]> = state
            .entries
            .iter()
            .filter(|(_, entry)| entry.expires_at.is_expired_at(now))
            .map(|(digest, _)| *digest)
            .collect();
        for digest in expired {
            remove_file_if_present(&self.record_path_for_digest(&digest)).await?;
            remove_index_entry(state, &digest);
        }
        Ok(())
    }

    async fn evict_until_fits_locked(
        &self,
        state: &mut State,
        incoming: u64,
    ) -> Result<(), CacheError> {
        while state.entries.len() >= self.limits.max_entries()
            || state.total_bytes.saturating_add(incoming) > self.limits.max_bytes()
        {
            let Some(victim) = eviction_victim(state) else {
                break;
            };
            remove_file_if_present(&self.record_path_for_digest(&victim)).await?;
            remove_index_entry(state, &victim);
        }
        Ok(())
    }

    async fn enforce_bounds_locked(&self, state: &mut State) -> Result<(), CacheError> {
        while state.entries.len() > self.limits.max_entries()
            || state.total_bytes > self.limits.max_bytes()
        {
            let Some(victim) = eviction_victim(state) else {
                break;
            };
            remove_file_if_present(&self.record_path_for_digest(&victim)).await?;
            remove_index_entry(state, &victim);
        }
        Ok(())
    }
}

impl fmt::Debug for FileCacheBackend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileCacheBackend")
            .field("root", &self.root)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl CacheBackend for FileCacheBackend {
    async fn get(&self, key: &CacheKey) -> Result<Option<Vec<u8>>, CacheError> {
        let now = self.now()?;
        self.get_at(key, now).await
    }

    async fn put(
        &self,
        key: CacheKey,
        value: Vec<u8>,
        expires_at: UnixTimestamp,
    ) -> Result<(), CacheError> {
        let now = self.now()?;
        self.put_at(key, value, now, expires_at).await
    }

    async fn remove(&self, key: &CacheKey) -> Result<(), CacheError> {
        self.remove_inner(key).await
    }
}

async fn ensure_directory(root: &Path) -> Result<(), CacheError> {
    tokio::fs::create_dir_all(root)
        .await
        .map_err(map_io_error)?;
    let metadata = tokio::fs::metadata(root).await.map_err(map_io_error)?;
    if !metadata.is_dir() {
        return Err(CacheError::Unavailable);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

async fn read_directory(root: &Path) -> Result<Vec<(String, PathBuf)>, CacheError> {
    let mut directory = tokio::fs::read_dir(root).await.map_err(map_io_error)?;
    let mut entries = Vec::new();
    loop {
        match directory.next_entry().await {
            Ok(Some(entry)) => {
                let file_name = entry.file_name();
                if let Some(name) = file_name.to_str() {
                    entries.push((name.to_owned(), entry.path()));
                }
            }
            Ok(None) => break,
            Err(error) => return Err(map_io_error(error)),
        }
    }
    Ok(entries)
}

async fn read_envelope_at(path: &Path, max_bytes: u64) -> Result<EnvelopeRead, CacheError> {
    let metadata = match tokio::fs::metadata(path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(EnvelopeRead::Missing);
        }
        Err(error) => return Err(map_io_error(error)),
    };
    if !metadata.is_file() {
        return Ok(EnvelopeRead::Missing);
    }
    if metadata.len() > max_bytes {
        return Ok(EnvelopeRead::Corrupt);
    }
    let bytes = match tokio::fs::read(path).await {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(EnvelopeRead::Missing);
        }
        Err(error) => return Err(map_io_error(error)),
    };
    let Ok(envelope) = serde_json::from_slice::<CacheEnvelope>(&bytes) else {
        return Ok(EnvelopeRead::Corrupt);
    };
    if !envelope.is_supported() {
        return Ok(EnvelopeRead::Corrupt);
    }
    if envelope.expires_at <= envelope.inserted_at {
        return Ok(EnvelopeRead::Corrupt);
    }
    Ok(EnvelopeRead::Valid(envelope))
}

async fn write_record(path: &Path, bytes: &[u8]) -> Result<(), CacheError> {
    let temp = temp_path_for(path);
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options.open(&temp).await.map_err(map_io_error)?;
    if let Err(error) = file.write_all(bytes).await {
        drop(file);
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(map_io_error(error));
    }
    if let Err(error) = file.sync_all().await {
        drop(file);
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(map_io_error(error));
    }
    drop(file);

    #[cfg(windows)]
    {
        let backup = backup_path_for(path);
        let _ = tokio::fs::remove_file(&backup).await;
        let had_existing = match tokio::fs::try_exists(path).await {
            Ok(exists) => exists,
            Err(error) => {
                let _ = tokio::fs::remove_file(&temp).await;
                return Err(map_io_error(error));
            }
        };
        if had_existing && let Err(error) = tokio::fs::rename(path, &backup).await {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(map_io_error(error));
        }
        match tokio::fs::rename(&temp, path).await {
            Ok(()) => {
                if had_existing {
                    let _ = tokio::fs::remove_file(&backup).await;
                }
                Ok(())
            }
            Err(error) => {
                if had_existing {
                    let _ = tokio::fs::rename(&backup, path).await;
                }
                let _ = tokio::fs::remove_file(&temp).await;
                Err(map_io_error(error))
            }
        }
    }

    #[cfg(not(windows))]
    {
        match tokio::fs::rename(&temp, path).await {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = tokio::fs::remove_file(&temp).await;
                Err(map_io_error(error))
            }
        }
    }
}

async fn remove_file_if_present(path: &Path) -> Result<(), CacheError> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io_error(error)),
    }
}

fn remove_index_entry(state: &mut State, digest: &[u8; 32]) {
    if let Some(entry) = state.entries.remove(digest) {
        state.total_bytes = state.total_bytes.saturating_sub(entry.payload_len);
    }
}

fn eviction_victim(state: &State) -> Option<[u8; 32]> {
    state
        .entries
        .iter()
        .min_by_key(|(digest, entry)| (entry.expires_at, entry.inserted_at, **digest))
        .map(|(digest, _)| *digest)
}

fn record_file_name(digest: &[u8; 32]) -> String {
    format!(
        "{RECORD_PREFIX}{}{RECORD_SUFFIX}",
        URL_SAFE_NO_PAD.encode(digest)
    )
}

fn parse_record_name(name: &str) -> Option<[u8; 32]> {
    let encoded = name
        .strip_prefix(RECORD_PREFIX)?
        .strip_suffix(RECORD_SUFFIX)?;
    if encoded.len() != DIGEST_TEXT_LEN {
        return None;
    }
    URL_SAFE_NO_PAD.decode(encoded).ok()?.try_into().ok()
}

fn temp_path_for(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cache");
    let serial = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.subsec_nanos());
    path.with_file_name(format!(
        ".{name}.{}.{nanos}.{serial}{TEMP_SUFFIX}",
        std::process::id()
    ))
}

#[cfg(windows)]
fn backup_path_for(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("cache");
    path.with_file_name(format!("{name}{BACKUP_SUFFIX}"))
}

fn value_len(value: &[u8]) -> u64 {
    u64::try_from(value.len()).unwrap_or(u64::MAX)
}

#[allow(clippy::needless_pass_by_value)]
fn map_io_error(error: std::io::Error) -> CacheError {
    if error.kind() == std::io::ErrorKind::PermissionDenied {
        CacheError::Permission
    } else {
        CacheError::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_errors_are_sanitized() {
        let permission = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        let other = std::io::Error::from(std::io::ErrorKind::Other);
        assert_eq!(map_io_error(permission), CacheError::Permission);
        assert_eq!(map_io_error(other), CacheError::Unavailable);
        assert_eq!(
            format!(
                "{:?} {}",
                map_io_error(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
                map_io_error(std::io::Error::from(std::io::ErrorKind::Other))
            ),
            "Permission cache storage is unavailable"
        );
    }

    #[test]
    fn record_names_are_fixed_length_digest_names() {
        let digest = [7_u8; 32];
        let name = record_file_name(&digest);
        assert_eq!(
            name.len(),
            RECORD_PREFIX.len() + DIGEST_TEXT_LEN + RECORD_SUFFIX.len()
        );
        assert!(!name.contains('/'));
        assert!(!name.contains('\\'));
        assert_eq!(parse_record_name(&name), Some(digest));
        assert_eq!(parse_record_name("cache-not-a-digest.json"), None);
        assert_eq!(parse_record_name("token-abc.json"), None);
    }

    #[test]
    fn temporary_names_are_bounded_and_hidden() {
        let path = Path::new("/cache/cache-record.json");
        let temp = temp_path_for(path);
        let name = temp
            .file_name()
            .and_then(|name| name.to_str())
            .expect("name");
        assert!(name.starts_with('.'));
        assert!(name.ends_with(TEMP_SUFFIX));
        assert!(name.contains("cache-record.json"));
    }
}
