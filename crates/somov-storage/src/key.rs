//! Validated, provider-scoped token storage keys.

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use somov_core::ProviderId;

use crate::error::StorageError;

/// Token purpose within a provider/application/account scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TokenPurpose {
    /// Qobuz user access token.
    AccessToken,
    /// Tidal Client Credentials access token.
    ClientCredentials,
}

impl TokenPurpose {
    /// Stable lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AccessToken => "access_token",
            Self::ClientCredentials => "client_credentials",
        }
    }
}

/// Storage key scoping a token to provider, application, account, and purpose.
///
/// Application/account values are identifiers (for example a Qobuz app id and
/// user id), never provider secrets.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TokenKey {
    provider: ProviderId,
    application: String,
    account: Option<String>,
    purpose: TokenPurpose,
}

impl TokenKey {
    /// Creates a validated key.
    pub fn new(
        provider: ProviderId,
        application: impl Into<String>,
        account: Option<String>,
        purpose: TokenPurpose,
    ) -> Result<Self, StorageError> {
        let application = application.into();
        validate_component(&application)?;
        if let Some(account) = account.as_deref() {
            validate_component(account)?;
        }
        Ok(Self {
            provider,
            application,
            account,
            purpose,
        })
    }

    /// Provider scope.
    #[must_use]
    pub const fn provider(&self) -> ProviderId {
        self.provider
    }

    /// Application/client scope.
    #[must_use]
    pub fn application(&self) -> &str {
        &self.application
    }

    /// Account/subject scope, when applicable.
    #[must_use]
    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }

    /// Token purpose.
    #[must_use]
    pub const fn purpose(&self) -> TokenPurpose {
        self.purpose
    }

    /// Stable, unambiguous bytes used for hashing and authenticated data.
    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        push_component(&mut out, self.provider.as_str().as_bytes());
        push_component(&mut out, self.application.as_bytes());
        match self.account.as_deref() {
            Some(account) => {
                out.push(1);
                push_component(&mut out, account.as_bytes());
            }
            None => out.push(0),
        }
        push_component(&mut out, self.purpose.as_str().as_bytes());
        out
    }

    /// Stable SHA-256 scope hash (base64 URL-safe, no padding).
    #[must_use]
    pub fn scope_hash(&self) -> String {
        URL_SAFE_NO_PAD.encode(Sha256::digest(self.canonical_bytes()))
    }
}

impl fmt::Debug for TokenKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TokenKey")
            .field("provider", &self.provider)
            .field("application", &self.application)
            .field("account", &self.account)
            .field("purpose", &self.purpose)
            .finish()
    }
}

fn validate_component(value: &str) -> Result<(), StorageError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err(StorageError::InvalidKey);
    }
    if trimmed != value {
        return Err(StorageError::InvalidKey);
    }
    if !value.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':' | b'@')
    }) {
        return Err(StorageError::InvalidKey);
    }
    Ok(())
}

fn push_component(out: &mut Vec<u8>, value: &[u8]) {
    let length = u32::try_from(value.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(value);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_scoping_and_canonical_bytes_are_stable() {
        let left = TokenKey::new(
            ProviderId::Qobuz,
            "app-1",
            Some("user-1".to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key");
        let right = left.clone();
        assert_eq!(left, right);
        assert_eq!(left.canonical_bytes(), right.canonical_bytes());

        let other_account = TokenKey::new(
            ProviderId::Qobuz,
            "app-1",
            Some("user-2".to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key");
        assert_ne!(left.canonical_bytes(), other_account.canonical_bytes());

        let other_provider = TokenKey::new(
            ProviderId::Tidal,
            "app-1",
            Some("user-1".to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key");
        assert_ne!(left.canonical_bytes(), other_provider.canonical_bytes());

        let other_application = TokenKey::new(
            ProviderId::Qobuz,
            "app-2",
            Some("user-1".to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key");
        assert_ne!(left.canonical_bytes(), other_application.canonical_bytes());

        let other_purpose = TokenKey::new(
            ProviderId::Qobuz,
            "app-1",
            Some("user-1".to_owned()),
            TokenPurpose::ClientCredentials,
        )
        .expect("key");
        assert_ne!(left.canonical_bytes(), other_purpose.canonical_bytes());
    }

    #[test]
    fn key_validation_rejects_empty_control_and_oversized_components() {
        for value in ["", " ", "../x", "a/b", "a\\b", "a\nb"] {
            assert_eq!(
                TokenKey::new(ProviderId::Qobuz, value, None, TokenPurpose::AccessToken)
                    .expect_err("invalid"),
                StorageError::InvalidKey
            );
        }
        assert_eq!(
            TokenKey::new(
                ProviderId::Qobuz,
                "a".repeat(257),
                None,
                TokenPurpose::AccessToken
            )
            .expect_err("too long"),
            StorageError::InvalidKey
        );
    }

    #[test]
    fn debug_contains_scope_but_no_credentials() {
        let key = TokenKey::new(
            ProviderId::Qobuz,
            "app-1",
            Some("user-1".to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key");
        let debug = format!("{key:?}");
        assert!(debug.contains("Qobuz"));
        assert!(debug.contains("app-1"));
        assert!(debug.contains("AccessToken"));
    }
}
