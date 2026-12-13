//! Worker secure nonce source.

use somov_storage::{NONCE_LEN, NonceSource, StorageError};

/// Web Crypto-backed nonce source.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkerNonceSource;

impl NonceSource for WorkerNonceSource {
    fn nonce(&self) -> Result<[u8; NONCE_LEN], StorageError> {
        let mut nonce = [0_u8; NONCE_LEN];
        getrandom::getrandom(&mut nonce).map_err(|_| StorageError::Unavailable)?;
        Ok(nonce)
    }
}
