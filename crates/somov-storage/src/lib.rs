//! Portable token storage and encryption contracts.
//!
//! This crate contains no native filesystem, network, environment, or runtime
//! dependencies. Native file storage lives in `somov-storage-native`.

pub mod encryption;
pub mod error;
pub mod key;
pub mod memory;
pub mod oauth;
pub mod record;
pub mod refresh;
pub mod store;

pub use encryption::{
    ALGORITHM, ENVELOPE_VERSION, EncryptedTokenStore, EncryptionKey, EncryptionKeyProvider, KeyId,
    NONCE_LEN, NonceSource, StaticKeyProvider, TOKEN_RECORD_SCHEMA_VERSION, decode_key_material,
};
pub use error::StorageError;
pub use key::{TokenKey, TokenPurpose};
pub use memory::MemoryTokenStore;
pub use oauth::{
    ConsumedOAuthState, MemoryOAuthStateStore, OAuthStateRecord, OAuthStateStatus, OAuthStateStore,
    SharedOAuthStateStore, hash_oauth_state, hash_pkce_verifier, verify_pkce_verifier,
};
pub use record::{DeleteCondition, RecordRevision, StoredRecord, WriteCondition};
pub use refresh::{
    MemoryRefreshCoordinator, RefreshCoordinator, RefreshLease, SharedRefreshCoordinator,
};
pub use store::{SharedTokenStore, StorageFuture, TokenStore};
