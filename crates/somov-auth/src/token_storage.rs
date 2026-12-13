//! Qobuz token schema and typed serialization.
//!
//! Storage I/O and encryption live in `somov-storage`/`somov-storage-native`.
//! This module only defines the provider-specific persisted record.

use std::fmt;

use serde::Deserialize;
use serde::Serialize;
use serde::de::{self, Deserializer, Visitor};
use zeroize::Zeroizing;

use somov_core::UnixTimestamp;
use somov_storage::StorageError;

/// Token record used by Qobuz auth and persistence.
#[derive(Clone)]
pub struct StoredToken {
    /// Qobuz user auth token.
    pub user_auth_token: Zeroizing<String>,
    /// Provider user id used for refresh/login.
    pub user_id: String,
    /// When this record was written.
    pub updated_at: UnixTimestamp,
    /// Known expiry, when the provider exposes one.
    pub expires_at: Option<UnixTimestamp>,
}

impl fmt::Debug for StoredToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("StoredToken")
            .field("user_auth_token", &"[REDACTED]")
            .field("user_id", &self.user_id)
            .field("updated_at", &self.updated_at)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

struct ZeroizingString(Zeroizing<String>);

impl<'de> Deserialize<'de> for ZeroizingString {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SecretVisitor;

        impl Visitor<'_> for SecretVisitor {
            type Value = ZeroizingString;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a token string")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(ZeroizingString(Zeroizing::new(value.to_owned())))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(ZeroizingString(Zeroizing::new(value)))
            }
        }

        deserializer.deserialize_string(SecretVisitor)
    }
}

const fn default_schema() -> u32 {
    1
}

#[derive(Deserialize)]
struct TokenFile {
    #[serde(default = "default_schema")]
    schema: u32,
    user_auth_token: ZeroizingString,
    user_id: String,
    updated_at: i64,
    expires_at: Option<i64>,
}

#[derive(Serialize)]
struct TokenFileRef<'a> {
    schema: u32,
    user_auth_token: &'a str,
    user_id: &'a str,
    updated_at: i64,
    expires_at: Option<i64>,
}

impl TokenFile {
    fn into_token(self) -> Result<StoredToken, StorageError> {
        if self.schema != 1 {
            return Err(StorageError::UnsupportedVersion);
        }
        if self.user_auth_token.0.as_str().trim().is_empty() {
            return Err(StorageError::InvalidRecord);
        }
        if self.user_id.trim().is_empty() {
            return Err(StorageError::InvalidRecord);
        }
        let updated_at =
            UnixTimestamp::new(self.updated_at).map_err(|_| StorageError::InvalidRecord)?;
        let expires_at = match self.expires_at {
            Some(seconds) => {
                Some(UnixTimestamp::new(seconds).map_err(|_| StorageError::InvalidRecord)?)
            }
            None => None,
        };
        Ok(StoredToken {
            user_auth_token: self.user_auth_token.0,
            user_id: self.user_id,
            updated_at,
            expires_at,
        })
    }
}

impl<'a> TokenFileRef<'a> {
    fn from_token(token: &'a StoredToken) -> Self {
        Self {
            schema: 1,
            user_auth_token: token.user_auth_token.as_str(),
            user_id: &token.user_id,
            updated_at: token.updated_at.get(),
            expires_at: token.expires_at.map(UnixTimestamp::get),
        }
    }
}

pub(crate) fn serialize_stored_token(
    token: &StoredToken,
) -> Result<Zeroizing<Vec<u8>>, StorageError> {
    serde_json::to_vec(&TokenFileRef::from_token(token))
        .map(Zeroizing::new)
        .map_err(|_| StorageError::InvalidRecord)
}

pub(crate) fn deserialize_stored_token(bytes: &[u8]) -> Result<StoredToken, StorageError> {
    let file: TokenFile = serde_json::from_slice(bytes).map_err(|_| StorageError::Corrupt)?;
    file.into_token()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_token() -> StoredToken {
        StoredToken {
            user_auth_token: Zeroizing::new("secret-token".to_owned()),
            user_id: "user-1".to_owned(),
            updated_at: UnixTimestamp::new(1_000).expect("positive"),
            expires_at: Some(UnixTimestamp::new(2_000).expect("positive")),
        }
    }

    #[test]
    fn serialization_round_trip() {
        let bytes = serialize_stored_token(&sample_token()).expect("serialize");
        let loaded = deserialize_stored_token(&bytes).expect("deserialize");
        assert_eq!(loaded.user_id, "user-1");
        assert_eq!(loaded.user_auth_token.as_str(), "secret-token");
        assert_eq!(loaded.updated_at.get(), 1_000);
        assert_eq!(loaded.expires_at.expect("expiry").get(), 2_000);
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["schema"], 1);
    }

    #[test]
    fn legacy_json_without_schema_is_accepted() {
        let bytes = br#"{"user_auth_token":"legacy","user_id":"user-1","updated_at":1000,"expires_at":null}"#;
        let loaded = deserialize_stored_token(bytes).expect("legacy");
        assert_eq!(loaded.user_auth_token.as_str(), "legacy");
    }

    #[test]
    fn unknown_schema_is_rejected() {
        let bytes = br#"{"schema":2,"user_auth_token":"token","user_id":"user-1","updated_at":1000,"expires_at":null}"#;
        assert_eq!(
            deserialize_stored_token(bytes).expect_err("schema"),
            StorageError::UnsupportedVersion
        );
    }

    #[test]
    fn malformed_or_secretless_records_are_rejected() {
        assert_eq!(
            deserialize_stored_token(b"not json").expect_err("malformed"),
            StorageError::Corrupt
        );
        let bytes =
            br#"{"user_auth_token":"","user_id":"user-1","updated_at":1000,"expires_at":null}"#;
        assert_eq!(
            deserialize_stored_token(bytes).expect_err("empty"),
            StorageError::InvalidRecord
        );
    }

    #[test]
    fn debug_redacts_token() {
        let debug = format!("{:?}", sample_token());
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("secret-token"));
    }
}
