//! Credential and token management for Qobuz and Tidal.
//!
//! M3.4 replaces provider-specific file stores with the portable
//! `somov-storage::TokenStore` contract. Native file I/O and encryption live in
//! `somov-storage-native`; this crate contains typed provider records and auth
//! state only.

pub mod qobuz;
pub mod tidal;
pub mod token_manager;
pub mod token_storage;

pub use qobuz::{
    DEFAULT_QOBUZ_BASE_URL, DEFAULT_QOBUZ_USER_AGENT, QobuzAuthConfig, QobuzAuthManager,
};
pub use tidal::{
    DEFAULT_TIDAL_API_URL, DEFAULT_TIDAL_AUTH_URL, DEFAULT_TIDAL_USER_AGENT,
    TIDAL_DEVICE_LOGIN_SUPPORTED, TIDAL_USER_AUTHORIZATION_SUPPORTED, TidalAccountStatus,
    TidalAuthConfig, TidalAuthManager, TidalAuthMode, TidalEntitlementStatus, TidalTokenRecord,
};
pub use token_storage::StoredToken;

/// TTL for cross-instance refresh leases.
///
/// The default auth request timeout is 15 seconds and callers always pass this
/// TTL to the coordinator. Sixty seconds leaves ample margin for a slow token
/// request and PostgreSQL scheduling while bounding how long a crashed owner can
/// block other instances. A losing invocation never waits for the owner: it
/// performs one reload and returns `Unavailable` if no new valid token exists.
pub const REFRESH_LEASE_TTL_SECONDS: u64 = 60;

#[cfg(test)]
mod tests {
    use secrecy::SecretString;

    use super::*;

    #[test]
    fn refresh_lease_ttl_bounds_default_auth_timeouts() {
        let qobuz =
            QobuzAuthConfig::new("app", SecretString::from("secret".to_owned()), None, None);
        let tidal = TidalAuthConfig::new("client", SecretString::from("secret".to_owned()));
        assert!(REFRESH_LEASE_TTL_SECONDS >= qobuz.request_timeout.as_secs());
        assert!(REFRESH_LEASE_TTL_SECONDS >= tidal.request_timeout.as_secs());
        const { assert!(REFRESH_LEASE_TTL_SECONDS <= 300) };
    }
}
