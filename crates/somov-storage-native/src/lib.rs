//! Native file-backed token storage and encryption configuration.
//!
//! This crate is the only place that performs token filesystem I/O. It never
//! stores plaintext provider tokens: the server wraps it in
//! `somov_storage::EncryptedTokenStore`.

use std::fmt;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use somov_storage::{
    DeleteCondition, EncryptionKey, KeyId, NONCE_LEN, NonceSource, RecordRevision,
    StaticKeyProvider, StorageError, StorageFuture, StoredRecord, TokenKey, TokenStore,
    WriteCondition,
};

/// Native file store rooted at a token directory.
///
/// Each key maps to a SHA-256-named file. On Unix the file and its temporary
/// replacement use mode `0600`; existing files with group/other bits are
/// rejected. Writes are atomic via same-filesystem rename on Unix and a
/// best-effort backup/rollback on Windows. The in-process mutex provides CAS
/// serialization only; cross-process conditional writes are not claimed.
pub struct FileTokenStore {
    root: PathBuf,
    guard: Mutex<()>,
}

impl FileTokenStore {
    /// Creates a file store rooted at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            guard: Mutex::new(()),
        }
    }

    /// Returns the root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn record_path(&self, key: &TokenKey) -> PathBuf {
        let digest = Sha256::digest(key.canonical_bytes());
        let encoded = URL_SAFE_NO_PAD.encode(digest);
        self.root.join(format!("token-{encoded}.json"))
    }

    async fn read_record_unlocked(
        &self,
        key: &TokenKey,
    ) -> Result<Option<StoredRecord>, StorageError> {
        let path = self.record_path(key);
        check_file_permissions(&path).await?;
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(StorageError::Permission);
            }
            Err(_) => return Err(StorageError::Io),
        };
        let file: FileRecord = serde_json::from_slice(&bytes).map_err(|_| StorageError::Corrupt)?;
        let revision = RecordRevision::new(file.revision).ok_or(StorageError::Corrupt)?;
        let payload = STANDARD_NO_PAD
            .decode(file.payload.as_bytes())
            .map_err(|_| StorageError::Corrupt)?;
        Ok(Some(StoredRecord {
            revision,
            payload: Zeroizing::new(payload),
            legacy_plaintext: false,
        }))
    }
}

impl fmt::Debug for FileTokenStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileTokenStore")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
struct FileRecord {
    revision: u64,
    payload: String,
}

impl TokenStore for FileTokenStore {
    fn load<'a>(
        &'a self,
        key: &'a TokenKey,
    ) -> StorageFuture<'a, Result<Option<StoredRecord>, StorageError>> {
        Box::pin(async move {
            let _guard = self.guard.lock().await;
            self.read_record_unlocked(key).await
        })
    }

    fn save<'a>(
        &'a self,
        key: &'a TokenKey,
        payload: Zeroizing<Vec<u8>>,
        condition: WriteCondition,
    ) -> StorageFuture<'a, Result<RecordRevision, StorageError>> {
        Box::pin(async move {
            let _guard = self.guard.lock().await;
            let current = self.read_record_unlocked(key).await?;
            let current_revision = current.map(|record| record.revision);
            match condition {
                WriteCondition::InsertOnly if current_revision.is_some() => {
                    return Err(StorageError::Conflict {
                        current: current_revision,
                    });
                }
                WriteCondition::ReplaceIfRevision(expected)
                    if current_revision != Some(expected) =>
                {
                    return Err(StorageError::Conflict {
                        current: current_revision,
                    });
                }
                _ => {}
            }
            let revision = match current_revision {
                Some(current) => current.next().ok_or(StorageError::RevisionOverflow)?,
                None => RecordRevision::new(1).ok_or(StorageError::RevisionOverflow)?,
            };
            let file = FileRecord {
                revision: revision.get(),
                payload: STANDARD_NO_PAD.encode(payload.as_slice()),
            };
            let bytes = Zeroizing::new(serde_json::to_vec(&file).map_err(|_| StorageError::Io)?);
            write_protected_file(&self.record_path(key), bytes.as_slice()).await?;
            Ok(revision)
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a TokenKey,
        condition: DeleteCondition,
    ) -> StorageFuture<'a, Result<(), StorageError>> {
        Box::pin(async move {
            let _guard = self.guard.lock().await;
            let current = self.read_record_unlocked(key).await?;
            let current_revision = current.map(|record| record.revision);
            if let DeleteCondition::IfRevision(expected) = condition
                && current_revision != Some(expected)
            {
                return Err(StorageError::Conflict {
                    current: current_revision,
                });
            }
            match tokio::fs::remove_file(self.record_path(key)).await {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                    Err(StorageError::Permission)
                }
                Err(_) => Err(StorageError::Io),
            }
        })
    }
}

#[allow(clippy::unused_async)]
async fn check_file_permissions(path: &Path) -> Result<(), StorageError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match tokio::fs::metadata(path).await {
            Ok(metadata) => {
                let mode = metadata.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    return Err(StorageError::Permission);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                return Err(StorageError::Permission);
            }
            Err(_) => return Err(StorageError::Io),
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn temp_path_for(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("token");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    path.with_file_name(format!(".{file_name}.{}.{nanos}.tmp", std::process::id()))
}

async fn write_protected_file(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|_| StorageError::Io)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let permissions = std::fs::Permissions::from_mode(0o700);
            let _ = std::fs::set_permissions(parent, permissions);
        }
    }

    let temp = temp_path_for(path);
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        options.mode(0o600);
    }
    let mut file = options.open(&temp).await.map_err(|_| StorageError::Io)?;
    file.write_all(bytes).await.map_err(|_| StorageError::Io)?;
    file.sync_all().await.map_err(|_| StorageError::Io)?;
    drop(file);

    #[cfg(windows)]
    {
        let backup = temp.with_extension("bak");
        let had_existing = tokio::fs::try_exists(path)
            .await
            .map_err(|_| StorageError::Io)?;
        if had_existing {
            tokio::fs::rename(path, &backup)
                .await
                .map_err(|_| StorageError::Io)?;
        }
        if tokio::fs::rename(&temp, path).await.is_ok() {
            if had_existing {
                let _ = tokio::fs::remove_file(&backup).await;
            }
            Ok(())
        } else {
            if had_existing {
                let _ = tokio::fs::rename(&backup, path).await;
            }
            let _ = tokio::fs::remove_file(&temp).await;
            Err(StorageError::Io)
        }
    }

    #[cfg(not(windows))]
    {
        tokio::fs::rename(&temp, path)
            .await
            .map_err(|_| StorageError::Io)
    }
}

/// Reads a legacy plaintext token file without parsing it.
///
/// The caller must gate this behind `SOMOV_ALLOW_LEGACY_PLAINTEXT_TOKEN_IMPORT`
/// and pass the bytes to the provider-specific migration constructor. The
/// original file is never overwritten or deleted here.
pub async fn read_legacy_plaintext_token(
    path: &Path,
) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
    check_file_permissions(path).await?;
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(Some(Zeroizing::new(bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            Err(StorageError::Permission)
        }
        Err(_) => Err(StorageError::Io),
    }
}

/// Native OS nonce source backed by `getrandom`.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsNonceSource;

impl NonceSource for OsNonceSource {
    fn nonce(&self) -> Result<[u8; NONCE_LEN], StorageError> {
        let mut nonce = [0_u8; NONCE_LEN];
        getrandom::getrandom(&mut nonce).map_err(|_| StorageError::Unavailable)?;
        Ok(nonce)
    }
}

/// Builds a static key provider from environment configuration.
///
/// `SOMOV_TOKEN_ENCRYPTION_KEY` is required and must be base64 for exactly 32
/// bytes. `SOMOV_TOKEN_ENCRYPTION_KEY_ID` defaults to `primary`.
/// `SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS` accepts `kid:base64,kid:base64`.
pub fn key_provider_from_env() -> Result<StaticKeyProvider, StorageError> {
    let encoded =
        std::env::var("SOMOV_TOKEN_ENCRYPTION_KEY").map_err(|_| StorageError::MissingKey)?;
    let key_id =
        std::env::var("SOMOV_TOKEN_ENCRYPTION_KEY_ID").unwrap_or_else(|_| "primary".to_owned());
    let key_id = KeyId::new(key_id)?;
    let active = EncryptionKey::new(key_id, decode_key(&encoded)?);
    let mut provider = StaticKeyProvider::new(active);

    if let Ok(previous) = std::env::var("SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS") {
        for entry in previous.split(',').filter(|entry| !entry.trim().is_empty()) {
            let (id, encoded) = entry.split_once(':').ok_or(StorageError::InvalidKey)?;
            let id = KeyId::new(id.trim())?;
            let key = EncryptionKey::new(id, decode_key(encoded)?);
            provider.add_previous(key)?;
        }
    }
    Ok(provider)
}

fn decode_key(encoded: &str) -> Result<[u8; 32], StorageError> {
    let encoded = encoded.trim();
    let bytes = STANDARD
        .decode(encoded)
        .or_else(|_| STANDARD_NO_PAD.decode(encoded))
        .map_err(|_| StorageError::InvalidKey)?;
    let bytes: [u8; 32] = bytes.try_into().map_err(|_| StorageError::InvalidKey)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use somov_core::ProviderId;
    use somov_storage::{EncryptedTokenStore, MemoryTokenStore, TokenPurpose};

    use super::*;

    fn key() -> TokenKey {
        TokenKey::new(
            ProviderId::Qobuz,
            "app",
            Some("user".to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key")
    }

    fn encryption_key() -> StaticKeyProvider {
        StaticKeyProvider::new(EncryptionKey::new(
            KeyId::new("primary").expect("key id"),
            [7_u8; 32],
        ))
    }

    #[tokio::test]
    async fn file_store_round_trip_and_revision_conflict() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = FileTokenStore::new(dir.path());
        assert!(store.load(&key()).await.expect("load").is_none());
        let first = store
            .save(
                &key(),
                Zeroizing::new(b"ciphertext".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        assert_eq!(first.get(), 1);

        let record = store.load(&key()).await.expect("load").expect("record");
        assert_eq!(record.revision, first);
        assert_eq!(record.payload.as_slice(), b"ciphertext");

        assert!(matches!(
            store
                .save(
                    &key(),
                    Zeroizing::new(b"other".to_vec()),
                    WriteCondition::InsertOnly
                )
                .await,
            Err(StorageError::Conflict { .. })
        ));
        let second = store
            .save(
                &key(),
                Zeroizing::new(b"replacement".to_vec()),
                WriteCondition::ReplaceIfRevision(first),
            )
            .await
            .expect("replace");
        assert_eq!(second.get(), 2);

        store
            .delete(&key(), DeleteCondition::IfRevision(second))
            .await
            .expect("delete");
        assert!(store.load(&key()).await.expect("load").is_none());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn file_store_rejects_open_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("temp dir");
        let store = FileTokenStore::new(dir.path());
        store
            .save(
                &key(),
                Zeroizing::new(b"ciphertext".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        let path = store.record_path(&key());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert_eq!(
            store.load(&key()).await.expect_err("permissions"),
            StorageError::Permission
        );
    }

    #[tokio::test]
    async fn file_store_rejects_corrupt_record() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = FileTokenStore::new(dir.path());
        store
            .save(
                &key(),
                Zeroizing::new(b"ciphertext".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        tokio::fs::write(store.record_path(&key()), b"not json")
            .await
            .expect("write");
        assert_eq!(
            store.load(&key()).await.expect_err("corrupt"),
            StorageError::Corrupt
        );
    }

    #[tokio::test]
    async fn encrypted_file_store_round_trip() {
        let dir = tempfile::tempdir().expect("temp dir");
        let inner = FileTokenStore::new(dir.path());
        let encrypted = EncryptedTokenStore::new(
            inner,
            Arc::new(encryption_key()),
            Arc::new(OsNonceSource),
            false,
        );
        encrypted
            .save(
                &key(),
                Zeroizing::new(b"secret-token-record".to_vec()),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("save");
        let record = encrypted.load(&key()).await.expect("load").expect("record");
        assert_eq!(record.payload.as_slice(), b"secret-token-record");
        let raw = tokio::fs::read(
            dir.path()
                .read_dir()
                .expect("read dir")
                .next()
                .expect("entry")
                .expect("entry")
                .path(),
        )
        .await
        .expect("raw");
        assert!(
            !raw.windows(19)
                .any(|window| window == b"secret-token-record")
        );
    }

    #[test]
    fn key_decode_accepts_padded_and_unpadded_base64() {
        let bytes = [1_u8; 32];
        assert_eq!(decode_key(&STANDARD.encode(bytes)).expect("padded"), bytes);
        assert_eq!(
            decode_key(&STANDARD_NO_PAD.encode(bytes)).expect("unpadded"),
            bytes
        );
        assert_eq!(
            decode_key("short").expect_err("invalid"),
            StorageError::InvalidKey
        );
    }

    #[test]
    fn os_nonce_has_expected_length() {
        assert_eq!(OsNonceSource.nonce().expect("nonce").len(), NONCE_LEN);
    }

    #[tokio::test]
    async fn legacy_reader_returns_bytes_without_parsing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("legacy.json");
        tokio::fs::write(&path, b"{\"user_auth_token\":\"legacy\"}")
            .await
            .expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = tokio::fs::metadata(&path)
                .await
                .expect("metadata")
                .permissions();
            permissions.set_mode(0o600);
            tokio::fs::set_permissions(&path, permissions)
                .await
                .expect("permissions");
        }
        let bytes = read_legacy_plaintext_token(&path)
            .await
            .expect("read")
            .expect("bytes");
        assert_eq!(bytes.as_slice(), b"{\"user_auth_token\":\"legacy\"}");
    }

    #[tokio::test]
    async fn memory_store_is_available_for_native_tests() {
        let store = MemoryTokenStore::new();
        assert!(store.load(&key()).await.expect("load").is_none());
    }
}
