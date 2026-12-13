//! Tidal authentication (Client Credentials) and token management.
//!
//! Official TIDAL SDK documentation (2026) states that Client Credentials is
//! available to third-party clients, while Authorization Code + PKCE and Device
//! Login are limited to TIDAL internally developed applications "for now".
//! SoMov therefore implements **Client Credentials only** and deliberately does
//! not implement user-context or device-login flows. See ADR 0013.

use std::env;
use std::fmt;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde::Serialize;
use serde::de::{self, Deserializer, Visitor};
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use somov_core::{
    AuthenticationState, ClockError, ProviderError, ProviderId, SharedClock, UnixTimestamp,
};
use somov_http::{
    HttpRequest, HttpTransportError, SensitiveBody, SharedHttpTransport, StatusCode, Url, header,
};
use somov_storage::{
    DeleteCondition, RecordRevision, RefreshLease, SharedRefreshCoordinator, SharedTokenStore,
    StorageError, TokenKey, TokenPurpose, WriteCondition,
};

use crate::REFRESH_LEASE_TTL_SECONDS;

/// Default TIDAL auth base.
pub const DEFAULT_TIDAL_AUTH_URL: &str = "https://auth.tidal.com/v1";
/// Default TIDAL API base.
pub const DEFAULT_TIDAL_API_URL: &str = "https://openapi.tidal.com/v2";
/// Default User-Agent.
pub const DEFAULT_TIDAL_USER_AGENT: &str = "SoMov/0.1.0";

/// Official documentation restricts user login flows to TIDAL internal apps.
pub const TIDAL_USER_AUTHORIZATION_SUPPORTED: bool = false;
/// Official documentation restricts Device Login to TIDAL internal apps.
pub const TIDAL_DEVICE_LOGIN_SUPPORTED: bool = false;

const MAX_TIDAL_JSON_BYTES: usize = 64 * 1024;

/// TIDAL auth mode actually supported by SoMov.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TidalAuthMode {
    /// Application-only Client Credentials.
    ClientCredentials,
}

/// Entitlement knowledge for a client that has no user context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TidalEntitlementStatus {
    /// Not enough information to determine the value.
    Unknown,
    /// The official third-party API does not expose this value.
    Unsupported,
}

/// Account/entitlement snapshot without fabricating subscription data.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TidalAccountStatus {
    /// Authentication mode currently in use.
    pub mode: TidalAuthMode,
    /// Current token state.
    pub authentication: AuthenticationState,
    /// Whether a user identity is available (always false for Client Credentials).
    pub has_user_context: bool,
    /// Subscription status, if the official API exposes it.
    pub subscription: TidalEntitlementStatus,
    /// Streaming entitlement, if the official API exposes it.
    pub streaming_entitlement: TidalEntitlementStatus,
}

impl TidalAccountStatus {
    fn client_credentials(authentication: AuthenticationState) -> Self {
        Self {
            mode: TidalAuthMode::ClientCredentials,
            authentication,
            has_user_context: false,
            subscription: TidalEntitlementStatus::Unsupported,
            streaming_entitlement: TidalEntitlementStatus::Unsupported,
        }
    }
}

/// TIDAL Client Credentials configuration.
pub struct TidalAuthConfig {
    /// Operator-owned client id.
    pub client_id: String,
    /// Operator-owned client secret.
    pub client_secret: SecretString,
    /// Auth base, default `https://auth.tidal.com/v1`.
    pub auth_base_url: String,
    /// Catalogue base, default `https://openapi.tidal.com/v2`.
    pub api_base_url: String,
    /// User-Agent.
    pub user_agent: String,
    /// Optional scopes; Client Credentials security scheme declares none.
    pub scopes: Vec<String>,
    /// Refresh this many seconds before expiry.
    pub refresh_skew_seconds: u64,
    /// Minimum seconds between refresh attempts.
    pub refresh_retry_guard_seconds: u64,
    /// HTTP timeout.
    pub request_timeout: Duration,
    /// Test/demo only: allow a custom HTTPS auth/API host.
    pub allow_custom_base_url: bool,
}

impl TidalAuthConfig {
    /// Creates a config with conservative defaults.
    #[must_use]
    pub fn new(client_id: impl Into<String>, client_secret: SecretString) -> Self {
        Self {
            client_id: client_id.into(),
            client_secret,
            auth_base_url: DEFAULT_TIDAL_AUTH_URL.to_owned(),
            api_base_url: DEFAULT_TIDAL_API_URL.to_owned(),
            user_agent: DEFAULT_TIDAL_USER_AGENT.to_owned(),
            scopes: Vec::new(),
            refresh_skew_seconds: 120,
            refresh_retry_guard_seconds: 30,
            request_timeout: Duration::from_secs(15),
            allow_custom_base_url: false,
        }
    }

    /// Loads config from the environment.
    pub fn from_env() -> Result<Self, ProviderError> {
        let client_id = env::var("TIDAL_CLIENT_ID").unwrap_or_default();
        if client_id.trim().is_empty() {
            return Err(configuration_error("TIDAL_CLIENT_ID is required"));
        }
        let client_secret = env::var("TIDAL_CLIENT_SECRET").unwrap_or_default();
        if client_secret.trim().is_empty() {
            return Err(configuration_error("TIDAL_CLIENT_SECRET is required"));
        }
        let mut config = Self::new(client_id.trim(), SecretString::from(client_secret));
        config.auth_base_url = env::var("TIDAL_AUTH_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_TIDAL_AUTH_URL.to_owned());
        config.api_base_url = env::var("TIDAL_API_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_TIDAL_API_URL.to_owned());
        config.user_agent = env::var("TIDAL_USER_AGENT")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_TIDAL_USER_AGENT.to_owned());
        Ok(config)
    }
}

fn configuration_error(detail: &str) -> ProviderError {
    ProviderError::Configuration {
        provider: ProviderId::Tidal,
        detail: detail.to_owned(),
    }
}

#[allow(clippy::needless_pass_by_value)]
fn storage_error(error: StorageError) -> ProviderError {
    match error {
        StorageError::Unavailable
        | StorageError::Conflict { .. }
        | StorageError::RevisionOverflow => ProviderError::Unavailable {
            provider: ProviderId::Tidal,
            detail: "token storage is unavailable".to_owned(),
        },
        StorageError::LegacyImportDisabled => ProviderError::Configuration {
            provider: ProviderId::Tidal,
            detail: "legacy plaintext token import is not authorized".to_owned(),
        },
        StorageError::MissingKey => ProviderError::Configuration {
            provider: ProviderId::Tidal,
            detail: "token encryption key is unavailable".to_owned(),
        },
        StorageError::MigrationFailed => ProviderError::Configuration {
            provider: ProviderId::Tidal,
            detail: "legacy TIDAL token migration failed".to_owned(),
        },
        StorageError::Io
        | StorageError::Permission
        | StorageError::InvalidKey
        | StorageError::Corrupt
        | StorageError::InvalidRecord
        | StorageError::Encrypt
        | StorageError::Decrypt
        | StorageError::UnsupportedAlgorithm
        | StorageError::UnsupportedVersion => ProviderError::Configuration {
            provider: ProviderId::Tidal,
            detail: "token storage is invalid".to_owned(),
        },
    }
}

enum LeaseDecision {
    Proceed(Option<RefreshLease>),
    AlreadyRefreshed,
}

fn refresh_in_progress() -> ProviderError {
    ProviderError::Unavailable {
        provider: ProviderId::Tidal,
        detail: "token refresh is already in progress".to_owned(),
    }
}

fn clock_error(error: ClockError) -> ProviderError {
    let detail = match error {
        ClockError::BeforeUnixEpoch | ClockError::Overflow => {
            "system clock returned an invalid time"
        }
        ClockError::Unavailable => "system clock is unavailable",
    };
    ProviderError::Unavailable {
        provider: ProviderId::Tidal,
        detail: detail.to_owned(),
    }
}

fn auth_required() -> ProviderError {
    ProviderError::AuthRequired {
        provider: ProviderId::Tidal,
    }
}

fn auth_expired() -> ProviderError {
    ProviderError::AuthExpired {
        provider: ProviderId::Tidal,
    }
}

fn validate_base_url(
    value: &str,
    allowed_host: &str,
    label: &str,
    allow_custom: bool,
) -> Result<(), ProviderError> {
    let url = Url::parse(value)
        .map_err(|_| configuration_error(&format!("TIDAL {label} URL is invalid")))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(configuration_error(&format!(
            "TIDAL {label} URL must not contain credentials"
        )));
    }
    let host = url.host_str().unwrap_or("");
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host.trim_matches(['[', ']']) == "::1";
    match url.scheme() {
        "https" if host.eq_ignore_ascii_case(allowed_host) || loopback || allow_custom => Ok(()),
        "http" if loopback => Ok(()),
        _ => Err(configuration_error(&format!(
            "TIDAL {label} URL must use HTTPS on {allowed_host}, or loopback HTTP for tests"
        ))),
    }
}

/// Tidal-specific persisted token record. Client Credentials has no refresh
/// token; a new access token is requested before expiry.
#[derive(Clone)]
pub struct TidalTokenRecord {
    /// Bearer access token.
    pub access_token: Zeroizing<String>,
    /// Absolute expiry.
    pub expires_at: UnixTimestamp,
    /// Token type, usually `Bearer`.
    pub token_type: String,
    /// Granted scopes.
    pub scope: String,
    /// When the record was written.
    pub updated_at: UnixTimestamp,
}

impl fmt::Debug for TidalTokenRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TidalTokenRecord")
            .field("access_token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .field("token_type", &self.token_type)
            .field("scope", &self.scope)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl TidalTokenRecord {
    /// Builds the portable storage key for a Tidal Client Credentials token.
    pub fn storage_key(client_id: &str) -> Result<TokenKey, StorageError> {
        TokenKey::new(
            ProviderId::Tidal,
            client_id,
            None,
            TokenPurpose::ClientCredentials,
        )
    }

    /// Encodes this record as the typed provider payload.
    pub fn encode(&self) -> Result<Zeroizing<Vec<u8>>, StorageError> {
        serialize_tidal_record(self)
    }

    /// Decodes a typed provider payload.
    pub fn decode(bytes: &[u8]) -> Result<Self, StorageError> {
        deserialize_tidal_record(bytes)
    }
}

struct SecretStringValue(Zeroizing<String>);

impl<'de> Deserialize<'de> for SecretStringValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct SecretVisitor;

        impl Visitor<'_> for SecretVisitor {
            type Value = SecretStringValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a token string")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(SecretStringValue(Zeroizing::new(value.to_owned())))
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(SecretStringValue(Zeroizing::new(value)))
            }
        }

        deserializer.deserialize_string(SecretVisitor)
    }
}

const fn default_schema() -> u32 {
    1
}

#[derive(Deserialize)]
struct TidalTokenFile {
    #[serde(default = "default_schema")]
    schema: u32,
    access_token: SecretStringValue,
    expires_at: i64,
    token_type: String,
    scope: String,
    updated_at: i64,
}

#[derive(Serialize)]
struct TidalTokenFileRef<'a> {
    schema: u32,
    access_token: &'a str,
    expires_at: i64,
    token_type: &'a str,
    scope: &'a str,
    updated_at: i64,
}

impl TidalTokenFile {
    fn into_record(self) -> Result<TidalTokenRecord, StorageError> {
        if self.schema != 1 {
            return Err(StorageError::UnsupportedVersion);
        }
        if self.access_token.0.as_str().trim().is_empty() {
            return Err(StorageError::InvalidRecord);
        }
        let expires_at =
            UnixTimestamp::new(self.expires_at).map_err(|_| StorageError::InvalidRecord)?;
        let updated_at =
            UnixTimestamp::new(self.updated_at).map_err(|_| StorageError::InvalidRecord)?;
        Ok(TidalTokenRecord {
            access_token: self.access_token.0,
            expires_at,
            token_type: self.token_type,
            scope: self.scope,
            updated_at,
        })
    }
}

impl<'a> TidalTokenFileRef<'a> {
    fn from_record(record: &'a TidalTokenRecord) -> Self {
        Self {
            schema: 1,
            access_token: record.access_token.as_str(),
            expires_at: record.expires_at.get(),
            token_type: &record.token_type,
            scope: &record.scope,
            updated_at: record.updated_at.get(),
        }
    }
}

fn serialize_tidal_record(record: &TidalTokenRecord) -> Result<Zeroizing<Vec<u8>>, StorageError> {
    serde_json::to_vec(&TidalTokenFileRef::from_record(record))
        .map(Zeroizing::new)
        .map_err(|_| StorageError::InvalidRecord)
}

fn deserialize_tidal_record(bytes: &[u8]) -> Result<TidalTokenRecord, StorageError> {
    let file: TidalTokenFile = serde_json::from_slice(bytes).map_err(|_| StorageError::Corrupt)?;
    file.into_record()
}

#[derive(Deserialize)]
struct TidalTokenResponse {
    access_token: SecretStringValue,
    expires_in: i64,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

struct TidalAuthState {
    token: Option<Zeroizing<String>>,
    expires_at: Option<UnixTimestamp>,
    token_type: String,
    scope: String,
    authentication: AuthenticationState,
    last_refresh_attempt: Option<UnixTimestamp>,
    last_refresh_error: Option<ProviderError>,
}

/// Tidal Client Credentials token manager.
pub struct TidalAuthManager {
    config: TidalAuthConfig,
    transport: SharedHttpTransport,
    clock: SharedClock,
    store: SharedTokenStore,
    storage_key: TokenKey,
    storage_revision: Mutex<Option<RecordRevision>>,
    state: Mutex<TidalAuthState>,
    refresh_lock: Mutex<()>,
    refresh_coordinator: Option<SharedRefreshCoordinator>,
}

impl TidalAuthManager {
    /// Creates a manager, validating config and loading a persisted token.
    pub async fn new(
        config: TidalAuthConfig,
        store: SharedTokenStore,
        transport: SharedHttpTransport,
        clock: SharedClock,
    ) -> Result<Self, ProviderError> {
        Self::new_full(config, store, transport, clock, None, None).await
    }

    /// Creates a manager with optional legacy plaintext bytes.
    ///
    /// The original plaintext file remains untouched; the caller must keep it as
    /// a recoverable backup and gate this path explicitly.
    pub async fn new_with_coordinator(
        config: TidalAuthConfig,
        store: SharedTokenStore,
        transport: SharedHttpTransport,
        clock: SharedClock,
        coordinator: SharedRefreshCoordinator,
    ) -> Result<Self, ProviderError> {
        Self::new_full(config, store, transport, clock, None, Some(coordinator)).await
    }

    /// Creates a manager with optional legacy bytes and coordinator.
    pub async fn new_with_legacy_and_coordinator(
        config: TidalAuthConfig,
        store: SharedTokenStore,
        transport: SharedHttpTransport,
        clock: SharedClock,
        legacy: Option<Zeroizing<Vec<u8>>>,
        coordinator: SharedRefreshCoordinator,
    ) -> Result<Self, ProviderError> {
        Self::new_full(config, store, transport, clock, legacy, Some(coordinator)).await
    }

    /// Creates a manager with optional legacy plaintext bytes.
    pub async fn new_with_legacy(
        config: TidalAuthConfig,
        store: SharedTokenStore,
        transport: SharedHttpTransport,
        clock: SharedClock,
        legacy: Option<Zeroizing<Vec<u8>>>,
    ) -> Result<Self, ProviderError> {
        Self::new_full(config, store, transport, clock, legacy, None).await
    }

    async fn new_full(
        config: TidalAuthConfig,
        store: SharedTokenStore,
        transport: SharedHttpTransport,
        clock: SharedClock,
        legacy: Option<Zeroizing<Vec<u8>>>,
        refresh_coordinator: Option<SharedRefreshCoordinator>,
    ) -> Result<Self, ProviderError> {
        if config.client_id.trim().is_empty() {
            return Err(configuration_error("TIDAL client id is empty"));
        }
        if config.client_secret.expose_secret().trim().is_empty() {
            return Err(configuration_error("TIDAL client secret is empty"));
        }
        validate_base_url(
            &config.auth_base_url,
            "auth.tidal.com",
            "auth",
            config.allow_custom_base_url,
        )?;
        validate_base_url(
            &config.api_base_url,
            "openapi.tidal.com",
            "API",
            config.allow_custom_base_url,
        )?;
        let now = clock.now().map_err(clock_error)?;

        let storage_key = TokenKey::new(
            ProviderId::Tidal,
            config.client_id.clone(),
            None,
            TokenPurpose::ClientCredentials,
        )
        .map_err(storage_error)?;

        let legacy_token = match legacy.as_deref() {
            Some(bytes) => Some(deserialize_tidal_record(bytes).map_err(storage_error)?),
            None => None,
        };
        let loaded = store.load(&storage_key).await.map_err(storage_error)?;
        let (stored, storage_revision) = match loaded {
            Some(record) => {
                let token = deserialize_tidal_record(&record.payload).map_err(storage_error)?;
                if record.legacy_plaintext {
                    let (token, revision) =
                        Self::migrate_record(&store, &storage_key, token, record.revision).await?;
                    (Some(token), Some(revision))
                } else {
                    (Some(token), Some(record.revision))
                }
            }
            None => match legacy_token {
                Some(token) => {
                    let revision = Self::store_legacy(&store, &storage_key, &token).await?;
                    (Some(token), Some(revision))
                }
                None => (None, None),
            },
        };

        let (token, expires_at, token_type, scope) = match stored {
            Some(record) => (
                Some(record.access_token),
                Some(record.expires_at),
                record.token_type,
                record.scope,
            ),
            None => (None, None, "Bearer".to_owned(), String::new()),
        };
        let skew = config.refresh_skew_seconds;
        let mut state = TidalAuthState {
            token,
            expires_at,
            token_type,
            scope,
            authentication: AuthenticationState::NotConfigured,
            last_refresh_attempt: None,
            last_refresh_error: None,
        };
        state.authentication = compute_authentication(&state, now, skew);

        Ok(Self {
            config,
            transport,
            clock,
            store,
            storage_key,
            storage_revision: Mutex::new(storage_revision),
            state: Mutex::new(state),
            refresh_lock: Mutex::new(()),
            refresh_coordinator,
        })
    }

    /// Loads config from the environment using an injected store.
    pub async fn from_env(
        store: SharedTokenStore,
        transport: SharedHttpTransport,
        clock: SharedClock,
    ) -> Result<Self, ProviderError> {
        let config = TidalAuthConfig::from_env()?;
        Self::new(config, store, transport, clock).await
    }

    async fn migrate_record(
        store: &SharedTokenStore,
        key: &TokenKey,
        record: TidalTokenRecord,
        revision: RecordRevision,
    ) -> Result<(TidalTokenRecord, RecordRevision), ProviderError> {
        let payload = serialize_tidal_record(&record).map_err(storage_error)?;
        let _ = store
            .save(key, payload, WriteCondition::ReplaceIfRevision(revision))
            .await
            .map_err(storage_error)?;
        let verified = store
            .load(key)
            .await
            .map_err(storage_error)?
            .ok_or_else(|| configuration_error("legacy TIDAL token migration failed"))?;
        if verified.legacy_plaintext {
            return Err(configuration_error("legacy TIDAL token migration failed"));
        }
        let verified_record = deserialize_tidal_record(&verified.payload).map_err(storage_error)?;
        if verified_record.access_token.as_str() != record.access_token.as_str() {
            return Err(configuration_error(
                "legacy TIDAL token migration verification failed",
            ));
        }
        Ok((verified_record, verified.revision))
    }

    async fn store_legacy(
        store: &SharedTokenStore,
        key: &TokenKey,
        record: &TidalTokenRecord,
    ) -> Result<RecordRevision, ProviderError> {
        let payload = serialize_tidal_record(record).map_err(storage_error)?;
        let revision = store
            .save(key, payload, WriteCondition::InsertOnly)
            .await
            .map_err(storage_error)?;
        let verified = store
            .load(key)
            .await
            .map_err(storage_error)?
            .ok_or_else(|| configuration_error("legacy TIDAL token import failed"))?;
        if verified.legacy_plaintext {
            return Err(configuration_error("legacy TIDAL token import failed"));
        }
        Ok(revision)
    }

    /// Client id.
    #[must_use]
    pub fn client_id(&self) -> &str {
        &self.config.client_id
    }

    /// Auth base URL.
    #[must_use]
    pub fn auth_base_url(&self) -> &str {
        &self.config.auth_base_url
    }

    /// API base URL.
    #[must_use]
    pub fn api_base_url(&self) -> &str {
        &self.config.api_base_url
    }

    /// User agent.
    #[must_use]
    pub fn user_agent(&self) -> &str {
        &self.config.user_agent
    }

    /// Refresh skew.
    #[must_use]
    pub const fn refresh_skew_seconds(&self) -> u64 {
        self.config.refresh_skew_seconds
    }

    /// Current auth mode.
    #[must_use]
    pub const fn auth_mode(&self) -> TidalAuthMode {
        TidalAuthMode::ClientCredentials
    }

    /// Account/entitlement status. Client Credentials has no user context, so
    /// subscription and streaming entitlement are explicitly `Unsupported`.
    pub async fn account_status(&self) -> Result<TidalAccountStatus, ProviderError> {
        Ok(TidalAccountStatus::client_credentials(
            self.authentication_state().await?,
        ))
    }

    /// Computes the current authentication state.
    pub async fn authentication_state(&self) -> Result<AuthenticationState, ProviderError> {
        let now = self.now()?;
        Ok(self.authentication_state_at(now).await)
    }

    async fn authentication_state_at(&self, now: UnixTimestamp) -> AuthenticationState {
        let mut state = self.state.lock().await;
        let authentication = compute_authentication(&state, now, self.config.refresh_skew_seconds);
        state.authentication = authentication.clone();
        authentication
    }

    /// Returns true when a refresh should be attempted.
    pub async fn needs_refresh(&self) -> Result<bool, ProviderError> {
        let now = self.now()?;
        Ok(self.needs_refresh_at(now).await)
    }

    async fn needs_refresh_at(&self, now: UnixTimestamp) -> bool {
        self.authentication_state_at(now)
            .await
            .needs_refresh(now, self.config.refresh_skew_seconds)
    }

    /// Returns a non-expired access token.
    ///
    /// This is a local expiry check; remote validation happens when TIDAL
    /// rejects a request with 401.
    pub async fn valid_token(&self) -> Result<SecretString, ProviderError> {
        let now = self.now()?;
        self.valid_token_at(now).await
    }

    async fn valid_token_at(&self, now: UnixTimestamp) -> Result<SecretString, ProviderError> {
        let authentication = self.authentication_state_at(now).await;
        match authentication {
            AuthenticationState::Authenticated { .. }
            | AuthenticationState::ExpiringSoon { .. } => {
                let state = self.state.lock().await;
                match state.token.as_ref() {
                    Some(token) => Ok(SecretString::from(token.as_str().to_owned())),
                    None => Err(auth_required()),
                }
            }
            AuthenticationState::Expired { .. } | AuthenticationState::ReauthenticationRequired => {
                Err(auth_expired())
            }
            AuthenticationState::NotConfigured => Err(auth_required()),
        }
    }

    /// Ensures a valid access token, refreshing proactively when needed.
    pub async fn ensure_token(&self) -> Result<SecretString, ProviderError> {
        let now = self.now()?;
        if let Ok(token) = self.valid_token_at(now).await {
            if !self.needs_refresh_at(now).await {
                return Ok(token);
            }
            if let Err(error) = self.refresh_at(now).await {
                if matches!(
                    error,
                    ProviderError::Unavailable { .. } | ProviderError::RateLimited { .. }
                ) && let Ok(token) = self.valid_token_at(now).await
                {
                    return Ok(token);
                }
                return Err(error);
            }
            self.valid_token_at(now).await
        } else {
            self.refresh_at(now).await?;
            self.valid_token_at(now).await
        }
    }

    /// Requests a new Client Credentials token.
    pub async fn refresh(&self) -> Result<(), ProviderError> {
        let now = self.now()?;
        self.refresh_at(now).await
    }

    async fn refresh_at(&self, now: UnixTimestamp) -> Result<(), ProviderError> {
        self.refresh_inner(now, false).await
    }

    /// Forces a token request, used after an upstream 401.
    pub async fn force_refresh(&self) -> Result<(), ProviderError> {
        let now = self.now()?;
        self.refresh_inner(now, true).await
    }

    fn now(&self) -> Result<UnixTimestamp, ProviderError> {
        self.clock.now().map_err(clock_error)
    }

    /// Returns the storage key used by this manager.
    #[must_use]
    pub const fn token_key(&self) -> &TokenKey {
        &self.storage_key
    }

    /// Reloads the persisted token after another instance may have refreshed it.
    pub async fn reload(&self) -> Result<(), ProviderError> {
        let now = self.now()?;
        let Some(record) = self
            .store
            .load(&self.storage_key)
            .await
            .map_err(storage_error)?
        else {
            return Ok(());
        };
        if record.legacy_plaintext {
            return Err(configuration_error(
                "legacy TIDAL token migration is required",
            ));
        }
        let token = deserialize_tidal_record(&record.payload).map_err(storage_error)?;
        {
            let mut state = self.state.lock().await;
            state.token = Some(token.access_token);
            state.expires_at = Some(token.expires_at);
            state.token_type = token.token_type;
            state.scope = token.scope;
            state.authentication =
                compute_authentication(&state, now, self.config.refresh_skew_seconds);
            state.last_refresh_error = None;
        }
        *self.storage_revision.lock().await = Some(record.revision);
        Ok(())
    }

    async fn refresh_inner(&self, now: UnixTimestamp, force: bool) -> Result<(), ProviderError> {
        let _refresh_guard = self.refresh_lock.lock().await;

        {
            let mut state = self.state.lock().await;
            let authentication =
                compute_authentication(&state, now, self.config.refresh_skew_seconds);
            state.authentication = authentication.clone();
            if !force
                && authentication.is_authenticated()
                && !authentication.needs_refresh(now, self.config.refresh_skew_seconds)
            {
                return Ok(());
            }
            if let Some(last_attempt) = state.last_refresh_attempt {
                let elapsed = now.get().saturating_sub(last_attempt.get());
                let guard =
                    i64::try_from(self.config.refresh_retry_guard_seconds).unwrap_or(i64::MAX);
                if elapsed < guard {
                    return Err(state
                        .last_refresh_error
                        .clone()
                        .unwrap_or_else(auth_required));
                }
            }
            if authentication == AuthenticationState::ReauthenticationRequired {
                return Err(auth_expired());
            }
        }

        let lease = match self.acquire_refresh_lease(now).await? {
            LeaseDecision::Proceed(lease) => lease,
            LeaseDecision::AlreadyRefreshed => return Ok(()),
        };
        let result = self.login_and_store(now).await;
        self.release_refresh_lease(lease).await;
        result
    }

    async fn login_and_store(&self, now: UnixTimestamp) -> Result<(), ProviderError> {
        {
            let mut state = self.state.lock().await;
            state.last_refresh_attempt = Some(now);
            state.last_refresh_error = None;
        }
        match self.request_token(now).await {
            Ok(response) => {
                let record = TidalTokenRecord {
                    access_token: response.access_token.clone(),
                    expires_at: response.expires_at,
                    token_type: response.token_type.clone(),
                    scope: response.scope.clone(),
                    updated_at: now,
                };
                // Persist before mutating in-memory state. A failed save must
                // not leave the process authenticating with a token that was
                // never durably stored.
                let payload = serialize_tidal_record(&record).map_err(storage_error)?;
                let condition = match *self.storage_revision.lock().await {
                    Some(revision) => WriteCondition::ReplaceIfRevision(revision),
                    None => WriteCondition::InsertOnly,
                };
                let revision = self
                    .store
                    .save(&self.storage_key, payload, condition)
                    .await
                    .map_err(storage_error)?;
                *self.storage_revision.lock().await = Some(revision);
                {
                    let mut state = self.state.lock().await;
                    state.token = Some(response.access_token);
                    state.expires_at = Some(response.expires_at);
                    state.token_type = response.token_type;
                    state.scope = response.scope;
                    state.authentication =
                        compute_authentication(&state, now, self.config.refresh_skew_seconds);
                    state.last_refresh_attempt = None;
                    state.last_refresh_error = None;
                }
                Ok(())
            }
            Err(error) => {
                let permanent = matches!(
                    error,
                    ProviderError::Configuration { .. } | ProviderError::AuthRequired { .. }
                );
                {
                    let mut state = self.state.lock().await;
                    state.last_refresh_error = Some(error.clone());
                    if permanent {
                        state.authentication = AuthenticationState::ReauthenticationRequired;
                        state.token = None;
                    }
                }
                if permanent {
                    self.clear_persisted().await;
                }
                Err(error)
            }
        }
    }

    async fn acquire_refresh_lease(
        &self,
        now: UnixTimestamp,
    ) -> Result<LeaseDecision, ProviderError> {
        let Some(coordinator) = &self.refresh_coordinator else {
            return Ok(LeaseDecision::Proceed(None));
        };
        if let Some(lease) = coordinator
            .acquire(&self.storage_key, REFRESH_LEASE_TTL_SECONDS)
            .await
            .map_err(storage_error)?
        {
            let before = *self.storage_revision.lock().await;
            self.reload().await?;
            let after = *self.storage_revision.lock().await;
            let authentication = self.authentication_state_at(now).await;
            if after != before
                && matches!(
                    authentication,
                    AuthenticationState::Authenticated { .. }
                        | AuthenticationState::ExpiringSoon { .. }
                )
            {
                let _ = coordinator.release(&self.storage_key, &lease.owner).await;
                Ok(LeaseDecision::AlreadyRefreshed)
            } else {
                Ok(LeaseDecision::Proceed(Some(lease)))
            }
        } else {
            let before = *self.storage_revision.lock().await;
            self.reload().await?;
            let after = *self.storage_revision.lock().await;
            let authentication = self.authentication_state_at(now).await;
            if after != before
                && matches!(
                    authentication,
                    AuthenticationState::Authenticated { .. }
                        | AuthenticationState::ExpiringSoon { .. }
                )
            {
                Ok(LeaseDecision::AlreadyRefreshed)
            } else {
                Err(refresh_in_progress())
            }
        }
    }

    async fn release_refresh_lease(&self, lease: Option<RefreshLease>) {
        if let (Some(coordinator), Some(lease)) = (&self.refresh_coordinator, lease) {
            let _ = coordinator.release(&self.storage_key, &lease.owner).await;
        }
    }

    async fn clear_persisted(&self) {
        let _ = self.delete_persisted().await;
    }

    async fn delete_persisted(&self) -> Result<(), ProviderError> {
        let revision = *self.storage_revision.lock().await;
        let condition = match revision {
            Some(revision) => DeleteCondition::IfRevision(revision),
            None => DeleteCondition::Any,
        };
        self.store
            .delete(&self.storage_key, condition)
            .await
            .map_err(storage_error)?;
        *self.storage_revision.lock().await = None;
        Ok(())
    }

    async fn request_token(&self, now: UnixTimestamp) -> Result<TokenResponse, ProviderError> {
        let url = Url::parse(&format!(
            "{}/oauth2/token",
            self.config.auth_base_url.trim_end_matches('/')
        ))
        .map_err(|_| configuration_error("TIDAL token URL is invalid"))?;
        let scope = self.config.scopes.join(" ");
        let mut form = vec![
            ("client_id", self.config.client_id.as_str()),
            ("client_secret", self.config.client_secret.expose_secret()),
            ("grant_type", "client_credentials"),
        ];
        if !scope.is_empty() {
            form.push(("scope", scope.as_str()));
        }
        let form_body = SensitiveBody::from_form_urlencoded(&form);

        let request = HttpRequest::post(url)
            .with_timeout(self.config.request_timeout)
            .with_max_response_body_bytes(MAX_TIDAL_JSON_BYTES)
            .with_error_body_prefix_bytes(0)
            .try_header(header::ACCEPT, "application/json")
            .map_err(|_| configuration_error("TIDAL token request header is invalid"))?
            .try_header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .map_err(|_| configuration_error("TIDAL token request header is invalid"))?
            .try_header(header::USER_AGENT, &self.config.user_agent)
            .map_err(|_| configuration_error("TIDAL token request header is invalid"))?
            .with_sensitive_body(form_body);
        let response = self
            .transport
            .execute(request)
            .await
            .map_err(transport_error)?;

        let status = response.status;
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(ProviderError::RateLimited {
                provider: ProviderId::Tidal,
                retry_after_seconds: response.retry_after_seconds(),
            });
        }
        if status == StatusCode::BAD_REQUEST
            || status == StatusCode::UNAUTHORIZED
            || status == StatusCode::FORBIDDEN
        {
            return Err(configuration_error(
                "TIDAL client credentials were rejected or are not authorized",
            ));
        }
        if status.is_server_error() {
            return Err(ProviderError::Unavailable {
                provider: ProviderId::Tidal,
                detail: "TIDAL token endpoint is temporarily unavailable".to_owned(),
            });
        }
        if !status.is_success() {
            return Err(ProviderError::InvalidResponse {
                provider: ProviderId::Tidal,
                detail: format!("TIDAL token endpoint returned HTTP {}", status.as_u16()),
            });
        }
        if response.truncated {
            return Err(ProviderError::InvalidResponse {
                provider: ProviderId::Tidal,
                detail: "TIDAL response exceeded the size limit".to_owned(),
            });
        }

        let body = Zeroizing::new(response.body);
        let parsed: TidalTokenResponse =
            serde_json::from_slice(&body).map_err(|_| ProviderError::InvalidResponse {
                provider: ProviderId::Tidal,
                detail: "TIDAL token endpoint returned non-JSON".to_owned(),
            })?;
        if parsed.expires_in <= 0 {
            return Err(ProviderError::InvalidResponse {
                provider: ProviderId::Tidal,
                detail: "TIDAL token endpoint returned an invalid expiry".to_owned(),
            });
        }
        let expires_at = now
            .checked_add_secs(u64::try_from(parsed.expires_in).unwrap_or(u64::MAX))
            .ok_or_else(|| ProviderError::InvalidResponse {
                provider: ProviderId::Tidal,
                detail: "TIDAL token expiry overflowed".to_owned(),
            })?;
        Ok(TokenResponse {
            access_token: parsed.access_token.0,
            expires_at,
            token_type: parsed.token_type.unwrap_or_else(|| "Bearer".to_owned()),
            scope: parsed.scope.unwrap_or(scope),
        })
    }

    /// Marks the token as requiring reauthentication and clears storage.
    pub async fn mark_auth_failure(&self) {
        {
            let mut state = self.state.lock().await;
            state.authentication = AuthenticationState::ReauthenticationRequired;
            state.token = None;
        }
        self.clear_persisted().await;
    }

    /// Clears in-memory and persisted state.
    pub async fn clear(&self) -> Result<(), ProviderError> {
        {
            let mut state = self.state.lock().await;
            state.token = None;
            state.expires_at = None;
            state.authentication = AuthenticationState::NotConfigured;
            state.last_refresh_attempt = None;
            state.last_refresh_error = None;
        }
        self.delete_persisted().await
    }
}

struct TokenResponse {
    access_token: Zeroizing<String>,
    expires_at: UnixTimestamp,
    token_type: String,
    scope: String,
}

fn compute_authentication(
    state: &TidalAuthState,
    now: UnixTimestamp,
    skew_seconds: u64,
) -> AuthenticationState {
    if state.authentication == AuthenticationState::ReauthenticationRequired {
        return AuthenticationState::ReauthenticationRequired;
    }
    if state.token.is_none() {
        return AuthenticationState::NotConfigured;
    }
    let skew = i64::try_from(skew_seconds).unwrap_or(i64::MAX);
    match state.expires_at {
        Some(expires_at) if expires_at.get() <= now.get() => AuthenticationState::Expired {
            expired_at: Some(expires_at),
        },
        Some(expires_at) if expires_at.get() <= now.get().saturating_add(skew) => {
            AuthenticationState::ExpiringSoon { expires_at }
        }
        _ => AuthenticationState::Authenticated {
            expires_at: state.expires_at,
        },
    }
}

fn transport_error(error: HttpTransportError) -> ProviderError {
    match error {
        HttpTransportError::Timeout => ProviderError::Unavailable {
            provider: ProviderId::Tidal,
            detail: "TIDAL token request timed out".to_owned(),
        },
        HttpTransportError::Network => ProviderError::Unavailable {
            provider: ProviderId::Tidal,
            detail: "could not reach TIDAL token endpoint".to_owned(),
        },
        HttpTransportError::ResponseTooLarge => ProviderError::InvalidResponse {
            provider: ProviderId::Tidal,
            detail: "TIDAL response exceeded the size limit".to_owned(),
        },
        HttpTransportError::InvalidRequest
        | HttpTransportError::InvalidUrl
        | HttpTransportError::InvalidHeaders
        | HttpTransportError::Configuration
        | HttpTransportError::UnsupportedOperation => {
            configuration_error("TIDAL HTTP transport is misconfigured")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use secrecy::ExposeSecret;
    use serde_json::json;
    use somov_core::ManualClock;
    use somov_storage::{
        EncryptedTokenStore, EncryptionKey, KeyId, MemoryRefreshCoordinator, MemoryTokenStore,
        NonceSource, SharedRefreshCoordinator, StaticKeyProvider, StorageFuture, StoredRecord,
        TokenStore,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn now(seconds: i64) -> UnixTimestamp {
        UnixTimestamp::new(seconds).expect("positive")
    }

    fn transport() -> SharedHttpTransport {
        Arc::new(somov_http_reqwest::ReqwestTransport::new().expect("transport"))
    }

    fn test_key() -> TokenKey {
        TokenKey::new(
            ProviderId::Tidal,
            "client-id",
            None,
            TokenPurpose::ClientCredentials,
        )
        .expect("key")
    }

    struct FixedNonceSource;

    impl NonceSource for FixedNonceSource {
        fn nonce(&self) -> Result<[u8; 24], StorageError> {
            Ok([7_u8; 24])
        }
    }

    fn test_keys() -> StaticKeyProvider {
        StaticKeyProvider::new(EncryptionKey::new(
            KeyId::new("test-key").expect("key id"),
            [9_u8; 32],
        ))
    }

    fn encrypted_memory_store() -> Arc<EncryptedTokenStore<MemoryTokenStore>> {
        Arc::new(EncryptedTokenStore::new(
            MemoryTokenStore::new(),
            Arc::new(test_keys()),
            Arc::new(FixedNonceSource),
            false,
        ))
    }

    #[derive(Clone)]
    struct MemoryTidalTokenStore {
        inner: Arc<MemoryTokenStore>,
        key: TokenKey,
    }

    impl MemoryTidalTokenStore {
        fn new() -> Self {
            Self {
                inner: Arc::new(MemoryTokenStore::new()),
                key: test_key(),
            }
        }

        #[allow(clippy::needless_pass_by_value)]
        fn with_token(token: TidalTokenRecord) -> Self {
            let key = test_key();
            let payload = serialize_tidal_record(&token).expect("serialize");
            Self {
                inner: Arc::new(MemoryTokenStore::with_record(key.clone(), payload)),
                key,
            }
        }

        async fn load(&self) -> Option<TidalTokenRecord> {
            self.inner
                .load(&self.key)
                .await
                .expect("load token")
                .map(|record| deserialize_tidal_record(&record.payload).expect("decode token"))
        }
    }

    impl TokenStore for MemoryTidalTokenStore {
        fn load<'a>(
            &'a self,
            key: &'a TokenKey,
        ) -> StorageFuture<'a, Result<Option<StoredRecord>, StorageError>> {
            TokenStore::load(&*self.inner, key)
        }

        fn save<'a>(
            &'a self,
            key: &'a TokenKey,
            payload: Zeroizing<Vec<u8>>,
            condition: WriteCondition,
        ) -> StorageFuture<'a, Result<RecordRevision, StorageError>> {
            TokenStore::save(&*self.inner, key, payload, condition)
        }

        fn delete<'a>(
            &'a self,
            key: &'a TokenKey,
            condition: DeleteCondition,
        ) -> StorageFuture<'a, Result<(), StorageError>> {
            TokenStore::delete(&*self.inner, key, condition)
        }
    }

    fn record(token: &str, expires_at: Option<i64>) -> TidalTokenRecord {
        TidalTokenRecord {
            access_token: Zeroizing::new(token.to_owned()),
            expires_at: UnixTimestamp::new(expires_at.unwrap_or(2_000)).expect("positive"),
            token_type: "Bearer".to_owned(),
            scope: String::new(),
            updated_at: now(900),
        }
    }

    fn config(server: &MockServer) -> TidalAuthConfig {
        let mut config =
            TidalAuthConfig::new("client-id", SecretString::from("client-secret".to_owned()));
        config.auth_base_url = server.uri();
        config.api_base_url = server.uri();
        config.request_timeout = Duration::from_secs(5);
        config
    }

    async fn token_mock(server: &MockServer, token: &str, expires_in: i64) {
        let body = json!({
            "access_token": token,
            "expires_in": expires_in,
            "token_type": "Bearer",
            "scope": ""
        });
        Mock::given(method("POST"))
            .and(path("/oauth2/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn concurrent_force_refresh_is_serialized_by_coordinator() {
        let server = MockServer::start().await;
        token_mock(&server, "tidal-token", 3_600).await;
        let store = Arc::new(MemoryTidalTokenStore::new());
        let manual = Arc::new(ManualClock::new(1_000));
        let clock: SharedClock = Arc::clone(&manual) as SharedClock;
        let coordinator: SharedRefreshCoordinator =
            Arc::new(MemoryRefreshCoordinator::new(Arc::clone(&clock)));
        let transport = transport();
        let first = TidalAuthManager::new_with_coordinator(
            config(&server),
            store.clone(),
            Arc::clone(&transport),
            Arc::clone(&clock),
            Arc::clone(&coordinator),
        )
        .await
        .expect("first manager");
        let second = TidalAuthManager::new_with_coordinator(
            config(&server),
            store,
            transport,
            clock,
            coordinator,
        )
        .await
        .expect("second manager");

        let (left, right) = tokio::join!(first.force_refresh(), second.force_refresh());
        assert!(left.is_ok() || right.is_ok());
        assert!(left.is_err() || right.is_err());
        assert_eq!(server.received_requests().await.expect("requests").len(), 1);

        // The losing manager reloads the winner token and does not refresh again.
        second.force_refresh().await.expect("reloaded token");
        assert_eq!(server.received_requests().await.expect("requests").len(), 1);
    }

    #[tokio::test]
    async fn client_credentials_success_persists_token() {
        let server = MockServer::start().await;
        token_mock(&server, "tidal-token", 3_600).await;
        let store = Arc::new(MemoryTidalTokenStore::new());
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = TidalAuthManager::new(
            config(&server),
            store.clone(),
            transport(),
            Arc::clone(&clock),
        )
        .await
        .expect("manager");

        let token = manager.ensure_token().await.expect("token");
        assert_eq!(token.expose_secret(), "tidal-token");
        assert!(
            manager
                .authentication_state()
                .await
                .expect("state")
                .is_authenticated()
        );
        let stored = store.load().await.expect("stored");
        assert_eq!(stored.access_token.as_str(), "tidal-token");
        assert_eq!(stored.expires_at.get(), 4_600);

        let requests = server.received_requests().await.expect("requests");
        assert_eq!(requests.len(), 1);
        let body = String::from_utf8_lossy(&requests[0].body);
        assert!(body.contains("grant_type=client_credentials"));
        assert!(body.contains("client_id=client-id"));
        assert!(body.contains("client_secret=client-secret"));
    }

    #[tokio::test]
    async fn token_request_encodes_sensitive_form_body() {
        let server = MockServer::start().await;
        token_mock(&server, "tidal-token", 3_600).await;
        let mut config =
            TidalAuthConfig::new("client-id", SecretString::from("s3cr3t & value".to_owned()));
        config.auth_base_url = server.uri();
        config.api_base_url = server.uri();
        config.request_timeout = Duration::from_secs(5);
        config.scopes = vec!["read write".to_owned()];
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = TidalAuthManager::new(
            config,
            Arc::new(MemoryTidalTokenStore::new()),
            transport(),
            clock,
        )
        .await
        .expect("manager");

        manager.ensure_token().await.expect("token");
        let requests = server.received_requests().await.expect("requests");
        assert_eq!(requests.len(), 1);
        let body = String::from_utf8_lossy(&requests[0].body);
        assert_eq!(
            body,
            "client_id=client-id&client_secret=s3cr3t+%26+value&grant_type=client_credentials&scope=read+write"
        );
    }

    #[tokio::test]
    async fn missing_token_is_auth_required() {
        let server = MockServer::start().await;
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = TidalAuthManager::new(
            config(&server),
            Arc::new(MemoryTidalTokenStore::new()),
            transport(),
            clock,
        )
        .await
        .expect("manager");
        assert!(matches!(
            manager.valid_token().await,
            Err(ProviderError::AuthRequired { .. })
        ));
    }

    #[tokio::test]
    async fn expired_token_is_not_returned_and_is_refetched() {
        let server = MockServer::start().await;
        token_mock(&server, "fresh-token", 3_600).await;
        let store = Arc::new(MemoryTidalTokenStore::with_token(record(
            "old-token",
            Some(1_000),
        )));
        let clock: SharedClock = Arc::new(ManualClock::new(1_001));
        let manager =
            TidalAuthManager::new(config(&server), store, transport(), Arc::clone(&clock))
                .await
                .expect("manager");

        assert!(matches!(
            manager.valid_token().await,
            Err(ProviderError::AuthExpired { .. })
        ));
        let token = manager.ensure_token().await.expect("token");
        assert_eq!(token.expose_secret(), "fresh-token");
    }

    #[tokio::test]
    async fn proactive_refresh_happens_before_expiry() {
        let server = MockServer::start().await;
        token_mock(&server, "fresh-token", 3_600).await;
        let store = Arc::new(MemoryTidalTokenStore::with_token(record(
            "near-expiry",
            Some(1_100),
        )));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager =
            TidalAuthManager::new(config(&server), store, transport(), Arc::clone(&clock))
                .await
                .expect("manager");

        assert!(matches!(
            manager.authentication_state().await.expect("state"),
            AuthenticationState::ExpiringSoon { .. }
        ));
        let token = manager.ensure_token().await.expect("token");
        assert_eq!(token.expose_secret(), "fresh-token");
        assert_eq!(server.received_requests().await.expect("requests").len(), 1);
    }

    #[tokio::test]
    async fn expiry_boundary_is_expired() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryTidalTokenStore::with_token(record(
            "boundary-token",
            Some(1_000),
        )));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = TidalAuthManager::new(config(&server), store, transport(), clock)
            .await
            .expect("manager");

        assert!(matches!(
            manager.authentication_state().await.expect("state"),
            AuthenticationState::Expired { expired_at: Some(expired) } if expired.get() == 1_000
        ));
        assert!(matches!(
            manager.valid_token().await,
            Err(ProviderError::AuthExpired { .. })
        ));
    }

    #[tokio::test]
    async fn clock_failure_propagates_without_network() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryTidalTokenStore::with_token(record(
            "clock-token",
            Some(2_000),
        )));
        let manual = Arc::new(ManualClock::new(1_000));
        let clock: SharedClock = Arc::clone(&manual) as SharedClock;
        let manager = TidalAuthManager::new(config(&server), store, transport(), clock)
            .await
            .expect("manager");

        manual.fail_with(ClockError::Unavailable);
        assert!(matches!(
            manager.ensure_token().await,
            Err(ProviderError::Unavailable { .. })
        ));
        assert!(matches!(
            manager.authentication_state().await,
            Err(ProviderError::Unavailable { .. })
        ));
        assert!(
            server
                .received_requests()
                .await
                .expect("requests")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn invalid_client_credentials_are_configuration_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth2/token"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let store = Arc::new(MemoryTidalTokenStore::new());
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = TidalAuthManager::new(
            config(&server),
            store.clone(),
            transport(),
            Arc::clone(&clock),
        )
        .await
        .expect("manager");

        assert!(matches!(
            manager.ensure_token().await,
            Err(ProviderError::Configuration { .. })
        ));
        assert_eq!(
            manager.authentication_state().await.expect("state"),
            AuthenticationState::ReauthenticationRequired
        );
        assert!(store.load().await.is_none());
    }

    #[tokio::test]
    async fn concurrent_refresh_is_single_flight() {
        let server = MockServer::start().await;
        token_mock(&server, "new-token", 3_600).await;
        let store = Arc::new(MemoryTidalTokenStore::with_token(record(
            "old-token",
            Some(1_100),
        )));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = Arc::new(
            TidalAuthManager::new(config(&server), store, transport(), clock)
                .await
                .expect("manager"),
        );

        let first = manager.ensure_token();
        let second = manager.ensure_token();
        let (first, second) = tokio::join!(first, second);
        assert_eq!(first.expect("first").expose_secret(), "new-token");
        assert_eq!(second.expect("second").expose_secret(), "new-token");
        assert_eq!(server.received_requests().await.expect("requests").len(), 1);
    }

    #[tokio::test]
    async fn refresh_guard_prevents_loop() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth2/token"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let store = Arc::new(MemoryTidalTokenStore::with_token(record(
            "old-token",
            Some(1_100),
        )));
        let manual = Arc::new(ManualClock::new(1_000));
        let clock: SharedClock = Arc::clone(&manual) as SharedClock;
        let manager =
            TidalAuthManager::new(config(&server), store, transport(), Arc::clone(&clock))
                .await
                .expect("manager");

        assert!(manager.force_refresh().await.is_err());
        manual.set(1_010);
        assert!(manager.force_refresh().await.is_err());
        assert_eq!(server.received_requests().await.expect("requests").len(), 1);
    }

    #[tokio::test]
    async fn oversized_token_response_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth2/token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("x".repeat(MAX_TIDAL_JSON_BYTES + 1)),
            )
            .mount(&server)
            .await;
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = TidalAuthManager::new(
            config(&server),
            Arc::new(MemoryTidalTokenStore::new()),
            transport(),
            clock,
        )
        .await
        .expect("manager");
        assert!(matches!(
            manager.ensure_token().await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[tokio::test]
    async fn account_status_does_not_fabricate_entitlement() {
        let server = MockServer::start().await;
        let store = Arc::new(MemoryTidalTokenStore::with_token(record(
            "token",
            Some(2_000),
        )));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = TidalAuthManager::new(config(&server), store, transport(), clock)
            .await
            .expect("manager");
        let status = manager.account_status().await.expect("status");
        assert_eq!(status.mode, TidalAuthMode::ClientCredentials);
        assert!(!status.has_user_context);
        assert_eq!(status.subscription, TidalEntitlementStatus::Unsupported);
        assert_eq!(
            status.streaming_entitlement,
            TidalEntitlementStatus::Unsupported
        );
    }

    #[test]
    fn user_flows_are_explicitly_unavailable() {
        const {
            assert!(!TIDAL_USER_AUTHORIZATION_SUPPORTED);
        }
        const {
            assert!(!TIDAL_DEVICE_LOGIN_SUPPORTED);
        }
    }

    #[test]
    fn token_record_debug_redacts_access_token() {
        let debug = format!("{:?}", record("secret-token", Some(2_000)));
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("secret-token"));
    }

    #[test]
    fn base_url_policy_allows_tidal_or_loopback() {
        assert!(
            validate_base_url("https://auth.tidal.com/v1", "auth.tidal.com", "auth", false).is_ok()
        );
        assert!(
            validate_base_url(
                "https://openapi.tidal.com/v2",
                "openapi.tidal.com",
                "API",
                false
            )
            .is_ok()
        );
        assert!(
            validate_base_url("http://127.0.0.1:8080", "openapi.tidal.com", "API", false).is_ok()
        );
        assert!(
            validate_base_url("https://evil.example", "openapi.tidal.com", "API", false).is_err()
        );
        assert!(
            validate_base_url("https://mock.example", "openapi.tidal.com", "API", true).is_ok()
        );
        assert!(
            validate_base_url(
                "http://openapi.tidal.com/v2",
                "openapi.tidal.com",
                "API",
                false
            )
            .is_err()
        );
    }

    #[test]
    fn tidal_token_schema_round_trip() {
        let bytes = serialize_tidal_record(&record("file-token", Some(2_000))).expect("serialize");
        let loaded = deserialize_tidal_record(&bytes).expect("deserialize");
        assert_eq!(loaded.access_token.as_str(), "file-token");
        let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(value["schema"], 1);
    }

    #[test]
    fn legacy_tidal_token_without_schema_is_accepted() {
        let bytes = br#"{"access_token":"legacy","expires_at":2000,"token_type":"Bearer","scope":"","updated_at":1000}"#;
        let loaded = deserialize_tidal_record(bytes).expect("legacy");
        assert_eq!(loaded.access_token.as_str(), "legacy");
    }

    #[test]
    fn malformed_tidal_token_file_is_invalid() {
        assert_eq!(
            deserialize_tidal_record(b"{\"access_token\":\"\"}").expect_err("malformed"),
            StorageError::Corrupt
        );
        assert_eq!(
            deserialize_tidal_record(br#"{"schema":2,"access_token":"t","expires_at":2000,"token_type":"Bearer","scope":"","updated_at":1000}"#).expect_err("schema"),
            StorageError::UnsupportedVersion
        );
    }
    #[tokio::test]
    async fn legacy_plaintext_import_is_disabled_by_default() {
        let server = MockServer::start().await;
        let key = test_key();
        let plaintext = record("legacy-token", Some(2_000))
            .encode()
            .expect("encode");
        let inner = MemoryTokenStore::with_record(key, plaintext);
        let store: SharedTokenStore = Arc::new(EncryptedTokenStore::new(
            inner,
            Arc::new(test_keys()),
            Arc::new(FixedNonceSource),
            false,
        ));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let result = TidalAuthManager::new(config(&server), store, transport(), clock).await;
        assert!(matches!(result, Err(ProviderError::Configuration { .. })));
    }

    #[tokio::test]
    async fn explicit_legacy_migration_encrypts_and_verifies() {
        let server = MockServer::start().await;
        let key = test_key();
        let store = encrypted_memory_store();
        let legacy = record("legacy-token", Some(2_000))
            .encode()
            .expect("encode");
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = TidalAuthManager::new_with_legacy(
            config(&server),
            store.clone(),
            transport(),
            clock,
            Some(legacy),
        )
        .await
        .expect("manager");

        let token = manager.valid_token().await.expect("token");
        assert_eq!(token.expose_secret(), "legacy-token");
        let raw = store
            .inner()
            .load(&key)
            .await
            .expect("load")
            .expect("record");
        assert!(!raw.legacy_plaintext);
        assert!(
            !raw.payload
                .windows(12)
                .any(|window| window == b"legacy-token")
        );
        let decoded = store.load(&key).await.expect("load").expect("record");
        let decoded = TidalTokenRecord::decode(&decoded.payload).expect("decode");
        assert_eq!(decoded.access_token.as_str(), "legacy-token");
    }
}

#[cfg(test)]
mod persistence_failure_tests {
    use std::sync::Arc;

    use secrecy::ExposeSecret;
    use serde_json::json;
    use somov_core::ManualClock;
    use somov_storage::{
        DeleteCondition, RecordRevision, StorageError, StorageFuture, StoredRecord, TokenStore,
        WriteCondition,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    struct FailingStore {
        old: TidalTokenRecord,
    }

    impl TokenStore for FailingStore {
        fn load<'a>(
            &'a self,
            _key: &'a TokenKey,
        ) -> StorageFuture<'a, Result<Option<StoredRecord>, StorageError>> {
            let payload = serialize_tidal_record(&self.old).expect("serialize");
            Box::pin(async move {
                Ok(Some(StoredRecord {
                    revision: RecordRevision::new(1).expect("revision"),
                    payload,
                    legacy_plaintext: false,
                }))
            })
        }

        fn save<'a>(
            &'a self,
            _key: &'a TokenKey,
            _payload: Zeroizing<Vec<u8>>,
            _condition: WriteCondition,
        ) -> StorageFuture<'a, Result<RecordRevision, StorageError>> {
            Box::pin(async { Err(StorageError::Io) })
        }

        fn delete<'a>(
            &'a self,
            _key: &'a TokenKey,
            _condition: DeleteCondition,
        ) -> StorageFuture<'a, Result<(), StorageError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn now(seconds: i64) -> UnixTimestamp {
        UnixTimestamp::new(seconds).expect("positive")
    }

    fn transport() -> SharedHttpTransport {
        Arc::new(somov_http_reqwest::ReqwestTransport::new().expect("transport"))
    }

    #[tokio::test]
    async fn failed_persistence_does_not_update_in_memory_token() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth2/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "new-token",
                "expires_in": 3_600,
                "token_type": "Bearer",
                "scope": ""
            })))
            .mount(&server)
            .await;

        let mut config =
            TidalAuthConfig::new("client-id", SecretString::from("client-secret".to_owned()));
        config.auth_base_url = server.uri();
        config.api_base_url = server.uri();
        config.request_timeout = Duration::from_secs(5);
        let old = TidalTokenRecord {
            access_token: Zeroizing::new("old-token".to_owned()),
            expires_at: now(1_100),
            token_type: "Bearer".to_owned(),
            scope: String::new(),
            updated_at: now(900),
        };
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager =
            TidalAuthManager::new(config, Arc::new(FailingStore { old }), transport(), clock)
                .await
                .expect("manager");

        let error = manager.ensure_token().await.expect_err("save fails");
        assert!(matches!(error, ProviderError::Configuration { .. }));

        let token = manager.valid_token().await.expect("old token still valid");
        assert_eq!(token.expose_secret(), "old-token");
    }
}
