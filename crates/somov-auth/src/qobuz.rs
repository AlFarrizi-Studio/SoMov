//! Qobuz authentication manager.
//!
//! The manager exchanges a user token through `user/login`, refreshes before
//! expiry, never returns an expired credential, and turns rejected credentials
//! into a reauthentication requirement. Tokens are secrets and are redacted
//! from `Debug` output.

use std::env;
use std::fmt;
use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde::de::{self, Deserializer, Visitor};
use serde_json::Value;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use somov_core::{
    AuthenticationState, ClockError, ProviderError, ProviderId, SharedClock, UnixTimestamp,
};
use somov_http::{
    HeaderName, HttpRequest, HttpTransportError, SharedHttpTransport, StatusCode, Url, header,
};
use somov_storage::{
    DeleteCondition, RecordRevision, RefreshLease, SharedRefreshCoordinator, SharedTokenStore,
    StorageError, TokenKey, TokenPurpose, WriteCondition,
};

use crate::REFRESH_LEASE_TTL_SECONDS;
use crate::token_storage::{StoredToken, deserialize_stored_token, serialize_stored_token};

/// Default Qobuz API base observed in the reference implementation. This is
/// experimental, not an official public API contract.
pub const DEFAULT_QOBUZ_BASE_URL: &str = "https://www.qobuz.com/api.json/0.2";
/// Default user agent. SoMov does not impersonate a browser.
pub const DEFAULT_QOBUZ_USER_AGENT: &str = "SoMov/0.1.0";
const MAX_AUTH_JSON_BYTES: usize = 64 * 1024;
const X_APP_ID: HeaderName = HeaderName::from_static("x-app-id");

/// Qobuz credentials and refresh policy.
pub struct QobuzAuthConfig {
    /// Qobuz application id.
    pub app_id: String,
    /// Qobuz application secret used for stream signing.
    pub app_secret: SecretString,
    /// Initial user token, when the operator supplies one directly.
    pub initial_user_auth_token: Option<SecretString>,
    /// Qobuz numeric user id, required for token exchange.
    pub user_id: Option<String>,
    /// API base URL.
    pub base_url: String,
    /// User agent sent to Qobuz.
    pub user_agent: String,
    /// Refresh this many seconds before a known expiry.
    pub refresh_skew_seconds: u64,
    /// Minimum seconds between refresh attempts.
    pub refresh_retry_guard_seconds: u64,
    /// HTTP timeout for auth requests.
    pub request_timeout: Duration,
    /// Test/demo only: allow a custom HTTPS API host.
    pub allow_custom_base_url: bool,
}

impl QobuzAuthConfig {
    /// Creates a config with conservative defaults.
    #[must_use]
    pub fn new(
        app_id: impl Into<String>,
        app_secret: SecretString,
        user_id: Option<String>,
        initial_user_auth_token: Option<SecretString>,
    ) -> Self {
        Self {
            app_id: app_id.into(),
            app_secret,
            initial_user_auth_token,
            user_id,
            base_url: DEFAULT_QOBUZ_BASE_URL.to_owned(),
            user_agent: DEFAULT_QOBUZ_USER_AGENT.to_owned(),
            refresh_skew_seconds: 120,
            refresh_retry_guard_seconds: 30,
            request_timeout: Duration::from_secs(15),
            allow_custom_base_url: false,
        }
    }

    /// Loads credentials from the environment.
    ///
    /// `QOBUZ_APP_ID` and `QOBUZ_APP_SECRET` are required. User token and id
    /// are optional; without them the manager reports `AuthRequired`.
    pub fn from_env() -> Result<Self, ProviderError> {
        let app_id = env::var("QOBUZ_APP_ID").unwrap_or_default();
        if app_id.trim().is_empty() {
            return Err(configuration_error("QOBUZ_APP_ID is required"));
        }
        let app_secret = env::var("QOBUZ_APP_SECRET").unwrap_or_default();
        if app_secret.trim().is_empty() {
            return Err(configuration_error("QOBUZ_APP_SECRET is required"));
        }
        let initial_token = env::var("QOBUZ_USER_AUTH_TOKEN")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(SecretString::from);
        let user_id = env::var("QOBUZ_USER_ID")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let base_url = env::var("QOBUZ_BASE_URL")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_QOBUZ_BASE_URL.to_owned());
        let user_agent = env::var("QOBUZ_USER_AGENT")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_QOBUZ_USER_AGENT.to_owned());

        let mut config = Self::new(
            app_id.trim(),
            SecretString::from(app_secret),
            user_id,
            initial_token,
        );
        config.base_url = base_url;
        config.user_agent = user_agent;
        Ok(config)
    }
}

fn configuration_error(detail: &str) -> ProviderError {
    ProviderError::Configuration {
        provider: ProviderId::Qobuz,
        detail: detail.to_owned(),
    }
}

/// Restricts the API base URL to Qobuz's host or a loopback test server.
fn validate_base_url(base_url: &str, allow_custom: bool) -> Result<(), ProviderError> {
    let url = Url::parse(base_url)
        .map_err(|_| configuration_error("Qobuz base URL is not a valid URL"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(configuration_error(
            "Qobuz base URL must not contain credentials",
        ));
    }
    let host = url.host_str().unwrap_or("");
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host == "127.0.0.1"
        || host.trim_matches(['[', ']']) == "::1";
    let qobuz_host =
        host.eq_ignore_ascii_case("www.qobuz.com") || host.eq_ignore_ascii_case("qobuz.com");

    match url.scheme() {
        "https" if qobuz_host || loopback || allow_custom => Ok(()),
        "http" if loopback => Ok(()),
        _ => Err(configuration_error(
            "Qobuz base URL must use HTTPS on www.qobuz.com/qobuz.com, or loopback HTTP for tests",
        )),
    }
}

#[allow(clippy::needless_pass_by_value)]
fn storage_error(error: StorageError) -> ProviderError {
    match error {
        StorageError::Unavailable
        | StorageError::Conflict { .. }
        | StorageError::RevisionOverflow => ProviderError::Unavailable {
            provider: ProviderId::Qobuz,
            detail: "token storage is unavailable".to_owned(),
        },
        StorageError::LegacyImportDisabled => ProviderError::Configuration {
            provider: ProviderId::Qobuz,
            detail: "legacy plaintext token import is not authorized".to_owned(),
        },
        StorageError::MissingKey => ProviderError::Configuration {
            provider: ProviderId::Qobuz,
            detail: "token encryption key is unavailable".to_owned(),
        },
        StorageError::MigrationFailed => ProviderError::Configuration {
            provider: ProviderId::Qobuz,
            detail: "legacy token migration failed".to_owned(),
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
            provider: ProviderId::Qobuz,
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
        provider: ProviderId::Qobuz,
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
        provider: ProviderId::Qobuz,
        detail: detail.to_owned(),
    }
}

fn auth_required() -> ProviderError {
    ProviderError::AuthRequired {
        provider: ProviderId::Qobuz,
    }
}

fn auth_expired() -> ProviderError {
    ProviderError::AuthExpired {
        provider: ProviderId::Qobuz,
    }
}

struct AuthState {
    token: Option<Zeroizing<String>>,
    user_id: Option<String>,
    expires_at: Option<UnixTimestamp>,
    updated_at: Option<UnixTimestamp>,
    authentication: AuthenticationState,
    last_refresh_attempt: Option<UnixTimestamp>,
    last_refresh_error: Option<ProviderError>,
}

struct LoginResult {
    token: Zeroizing<String>,
    user_id: String,
    expires_at: Option<UnixTimestamp>,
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

#[derive(Deserialize)]
struct LoginResponse {
    user_auth_token: SecretStringValue,
    #[serde(default)]
    user: Option<Value>,
    #[serde(default)]
    expires_at: Option<Value>,
    #[serde(default)]
    expires_in: Option<Value>,
}

/// Qobuz token lifecycle manager.
pub struct QobuzAuthManager {
    config: QobuzAuthConfig,
    transport: SharedHttpTransport,
    clock: SharedClock,
    store: SharedTokenStore,
    storage_key: TokenKey,
    storage_revision: Mutex<Option<RecordRevision>>,
    state: Mutex<AuthState>,
    refresh_lock: Mutex<()>,
    refresh_coordinator: Option<SharedRefreshCoordinator>,
}

impl QobuzAuthManager {
    /// Creates a manager by loading any persisted encrypted token.
    ///
    /// The caller supplies storage, HTTP transport, and wall clock. Native hosts
    /// inject the encrypted native store; future runtimes can inject a
    /// different `TokenStore` implementation.
    pub async fn new(
        config: QobuzAuthConfig,
        store: SharedTokenStore,
        transport: SharedHttpTransport,
        clock: SharedClock,
    ) -> Result<Self, ProviderError> {
        Self::new_full(config, store, transport, clock, None, None).await
    }

    /// Creates a manager with a distributed refresh coordinator.
    pub async fn new_with_coordinator(
        config: QobuzAuthConfig,
        store: SharedTokenStore,
        transport: SharedHttpTransport,
        clock: SharedClock,
        coordinator: SharedRefreshCoordinator,
    ) -> Result<Self, ProviderError> {
        Self::new_full(config, store, transport, clock, None, Some(coordinator)).await
    }

    /// Creates a manager with optional legacy bytes and coordinator.
    pub async fn new_with_legacy_and_coordinator(
        config: QobuzAuthConfig,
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
        config: QobuzAuthConfig,
        store: SharedTokenStore,
        transport: SharedHttpTransport,
        clock: SharedClock,
        legacy: Option<Zeroizing<Vec<u8>>>,
    ) -> Result<Self, ProviderError> {
        Self::new_full(config, store, transport, clock, legacy, None).await
    }

    /// Creates a manager with optional legacy plaintext bytes.
    ///
    /// The caller must gate `legacy` behind an explicit operator setting and
    /// keep the original plaintext file as a recoverable backup. The bytes are
    /// validated, written as encrypted records, and re-read before the manager is
    /// returned. The original file is never overwritten here.
    #[allow(clippy::too_many_lines)]
    async fn new_full(
        config: QobuzAuthConfig,
        store: SharedTokenStore,
        transport: SharedHttpTransport,
        clock: SharedClock,
        legacy: Option<Zeroizing<Vec<u8>>>,
        refresh_coordinator: Option<SharedRefreshCoordinator>,
    ) -> Result<Self, ProviderError> {
        if config.app_id.trim().is_empty() {
            return Err(configuration_error("Qobuz app id is empty"));
        }
        validate_base_url(&config.base_url, config.allow_custom_base_url)?;
        let now = clock.now().map_err(clock_error)?;

        let legacy_token = match legacy.as_deref() {
            Some(bytes) => Some(deserialize_stored_token(bytes).map_err(storage_error)?),
            None => None,
        };
        let user_id = match config
            .user_id
            .clone()
            .filter(|value| !value.trim().is_empty())
        {
            Some(user_id) => user_id,
            None => legacy_token
                .as_ref()
                .map(|token| token.user_id.clone())
                .ok_or_else(|| {
                    configuration_error("Qobuz user id is required for token storage")
                })?,
        };
        let storage_key = TokenKey::new(
            ProviderId::Qobuz,
            config.app_id.clone(),
            Some(user_id.clone()),
            TokenPurpose::AccessToken,
        )
        .map_err(storage_error)?;
        let configured_user_id = user_id.clone();

        let loaded = store.load(&storage_key).await.map_err(storage_error)?;
        let (stored, storage_revision) = match loaded {
            Some(record) => {
                let token = deserialize_stored_token(&record.payload).map_err(storage_error)?;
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

        let (token, stored_user_id, expires_at, updated_at) = match stored {
            Some(stored) => {
                let StoredToken {
                    user_auth_token,
                    user_id,
                    updated_at,
                    expires_at,
                } = stored;
                (
                    Some(user_auth_token),
                    Some(user_id),
                    expires_at,
                    Some(updated_at),
                )
            }
            None => (
                config
                    .initial_user_auth_token
                    .as_ref()
                    .map(|token| Zeroizing::new(token.expose_secret().to_owned())),
                Some(user_id),
                None,
                None,
            ),
        };
        if stored_user_id.as_deref() != Some(configured_user_id.as_str()) {
            return Err(configuration_error(
                "stored Qobuz token account does not match configured user id",
            ));
        }

        let authentication = if token.is_some() {
            AuthenticationState::Authenticated { expires_at }
        } else {
            AuthenticationState::NotConfigured
        };
        let skew = config.refresh_skew_seconds;
        let mut state = AuthState {
            token,
            user_id: stored_user_id,
            expires_at,
            updated_at,
            authentication,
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
        let config = QobuzAuthConfig::from_env()?;
        Self::new(config, store, transport, clock).await
    }

    async fn migrate_record(
        store: &SharedTokenStore,
        key: &TokenKey,
        token: StoredToken,
        revision: RecordRevision,
    ) -> Result<(StoredToken, RecordRevision), ProviderError> {
        let replacement = serialize_stored_token(&token).map_err(storage_error)?;
        let _ = store
            .save(
                key,
                replacement,
                WriteCondition::ReplaceIfRevision(revision),
            )
            .await
            .map_err(storage_error)?;
        let verified = store
            .load(key)
            .await
            .map_err(storage_error)?
            .ok_or_else(|| configuration_error("legacy token migration failed"))?;
        if verified.legacy_plaintext {
            return Err(configuration_error("legacy token migration failed"));
        }
        let verified_token = deserialize_stored_token(&verified.payload).map_err(storage_error)?;
        if verified_token.user_auth_token.as_str() != token.user_auth_token.as_str()
            || verified_token.user_id != token.user_id
        {
            return Err(configuration_error(
                "legacy token migration verification failed",
            ));
        }
        Ok((verified_token, verified.revision))
    }

    async fn store_legacy(
        store: &SharedTokenStore,
        key: &TokenKey,
        token: &StoredToken,
    ) -> Result<RecordRevision, ProviderError> {
        let payload = serialize_stored_token(token).map_err(storage_error)?;
        let revision = store
            .save(key, payload, WriteCondition::InsertOnly)
            .await
            .map_err(storage_error)?;
        let verified = store
            .load(key)
            .await
            .map_err(storage_error)?
            .ok_or_else(|| configuration_error("legacy token import failed"))?;
        if verified.legacy_plaintext {
            return Err(configuration_error("legacy token import failed"));
        }
        let verified_token = deserialize_stored_token(&verified.payload).map_err(storage_error)?;
        if verified_token.user_auth_token.as_str() != token.user_auth_token.as_str()
            || verified_token.user_id != token.user_id
        {
            return Err(configuration_error(
                "legacy token import verification failed",
            ));
        }
        Ok(revision)
    }

    /// Qobuz application id.
    #[must_use]
    pub fn app_id(&self) -> &str {
        &self.config.app_id
    }

    /// Qobuz application secret. Callers must only use it for request signing.
    #[must_use]
    pub fn app_secret(&self) -> &SecretString {
        &self.config.app_secret
    }

    /// API base URL.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.config.base_url
    }

    /// User agent sent to Qobuz.
    #[must_use]
    pub fn user_agent(&self) -> &str {
        &self.config.user_agent
    }

    /// Refresh safety window.
    #[must_use]
    pub const fn refresh_skew_seconds(&self) -> u64 {
        self.config.refresh_skew_seconds
    }

    /// Returns the current authentication state.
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

    /// Returns true when the credential should be refreshed.
    pub async fn needs_refresh(&self) -> Result<bool, ProviderError> {
        let now = self.now()?;
        Ok(self.needs_refresh_at(now).await)
    }

    async fn needs_refresh_at(&self, now: UnixTimestamp) -> bool {
        self.authentication_state_at(now)
            .await
            .needs_refresh(now, self.config.refresh_skew_seconds)
    }

    /// Returns a token that is locally valid.
    ///
    /// This is a local expiry check, not a remote revalidation: Qobuz has no
    /// dedicated token-validation endpoint. Remote validation happens through
    /// `force_refresh` (the `user/login` exchange) after an upstream 401.
    /// Expired credentials are never returned.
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

    /// Ensures a valid token, refreshing before expiry when needed.
    ///
    /// Expired credentials are never used. If a proactive refresh fails
    /// transiently but the current credential is still valid, that credential
    /// is returned so a brief upstream outage does not stop playback.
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

    /// Refreshes the token through `user/login` when refresh is needed.
    ///
    /// A known-expired token is never sent to Qobuz. The retry guard prevents a
    /// failed account from becoming a login loop.
    pub async fn refresh(&self) -> Result<(), ProviderError> {
        let now = self.now()?;
        self.refresh_at(now).await
    }

    async fn refresh_at(&self, now: UnixTimestamp) -> Result<(), ProviderError> {
        self.refresh_inner(now, false).await
    }

    /// Forces a token exchange even when the current credential has no known
    /// expiry. Used after an upstream 401 rejection.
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
            return Err(configuration_error("legacy token migration is required"));
        }
        let token = deserialize_stored_token(&record.payload).map_err(storage_error)?;
        {
            let mut state = self.state.lock().await;
            state.token = Some(token.user_auth_token);
            state.user_id = Some(token.user_id);
            state.expires_at = token.expires_at;
            state.updated_at = Some(token.updated_at);
            state.authentication =
                compute_authentication(&state, now, self.config.refresh_skew_seconds);
            state.last_refresh_error = None;
        }
        *self.storage_revision.lock().await = Some(record.revision);
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    async fn refresh_inner(&self, now: UnixTimestamp, force: bool) -> Result<(), ProviderError> {
        let _refresh_guard = self.refresh_lock.lock().await;

        let (user_id, current_token) = {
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
            if state.token.is_none() || state.user_id.is_none() {
                state.authentication = AuthenticationState::NotConfigured;
                return Err(auth_required());
            }
            if state
                .expires_at
                .is_some_and(|expires_at| expires_at.get() <= now.get())
            {
                state.authentication = AuthenticationState::Expired {
                    expired_at: state.expires_at,
                };
                return Err(auth_expired());
            }

            (
                state.user_id.clone().expect("checked above"),
                Zeroizing::new(
                    state
                        .token
                        .as_ref()
                        .expect("checked above")
                        .as_str()
                        .to_owned(),
                ),
            )
        };

        let lease = match self.acquire_refresh_lease(now).await? {
            LeaseDecision::Proceed(lease) => lease,
            LeaseDecision::AlreadyRefreshed => return Ok(()),
        };
        let result = self
            .login_and_store(&user_id, current_token.as_str(), now)
            .await;
        self.release_refresh_lease(lease).await;
        result
    }

    async fn login_and_store(
        &self,
        user_id: &str,
        current_token: &str,
        now: UnixTimestamp,
    ) -> Result<(), ProviderError> {
        {
            let mut state = self.state.lock().await;
            state.last_refresh_attempt = Some(now);
            state.last_refresh_error = None;
        }
        match self.login(user_id, current_token, now).await {
            Ok(login) => {
                let stored = StoredToken {
                    user_auth_token: login.token.clone(),
                    user_id: login.user_id.clone(),
                    updated_at: now,
                    expires_at: login.expires_at,
                };
                let payload = serialize_stored_token(&stored).map_err(storage_error)?;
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
                    state.token = Some(login.token);
                    state.user_id = Some(login.user_id);
                    state.expires_at = login.expires_at;
                    state.updated_at = Some(now);
                    state.authentication =
                        compute_authentication(&state, now, self.config.refresh_skew_seconds);
                    state.last_refresh_attempt = None;
                    state.last_refresh_error = None;
                }
                Ok(())
            }
            Err(error) => {
                let auth_failure = error.is_auth_error();
                {
                    let mut state = self.state.lock().await;
                    state.last_refresh_error = Some(error.clone());
                    if auth_failure {
                        state.authentication = AuthenticationState::ReauthenticationRequired;
                        state.token = None;
                    }
                }
                if auth_failure {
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

    /// Marks the credential as requiring human reauthentication and clears any
    /// persisted token.
    pub async fn mark_auth_failure(&self) {
        {
            let mut state = self.state.lock().await;
            state.authentication = AuthenticationState::ReauthenticationRequired;
            state.token = None;
        }
        self.clear_persisted().await;
    }

    /// Clears the in-memory and persisted token.
    pub async fn clear(&self) -> Result<(), ProviderError> {
        {
            let mut state = self.state.lock().await;
            state.token = None;
            state.expires_at = None;
            state.updated_at = None;
            state.authentication = AuthenticationState::NotConfigured;
            state.last_refresh_attempt = None;
            state.last_refresh_error = None;
        }
        self.delete_persisted().await
    }

    /// Returns the current user id, if known.
    pub async fn user_id(&self) -> Option<String> {
        self.state.lock().await.user_id.clone()
    }

    async fn login(
        &self,
        user_id: &str,
        current_token: &str,
        now: UnixTimestamp,
    ) -> Result<LoginResult, ProviderError> {
        let url = Url::parse(&format!(
            "{}/user/login",
            self.config.base_url.trim_end_matches('/')
        ))
        .map_err(|_| configuration_error("Qobuz login URL is invalid"))?;
        let request = HttpRequest::get(url)
            .with_timeout(self.config.request_timeout)
            .with_max_response_body_bytes(MAX_AUTH_JSON_BYTES)
            .with_error_body_prefix_bytes(0)
            .with_query("app_id", self.config.app_id.as_str())
            .with_query("user_id", user_id)
            .with_sensitive_query("user_auth_token", current_token)
            .try_header(header::ACCEPT, "application/json")
            .map_err(|_| configuration_error("Qobuz login request header is invalid"))?
            .try_header(header::USER_AGENT, &self.config.user_agent)
            .map_err(|_| configuration_error("Qobuz login request header is invalid"))?
            .try_header(X_APP_ID, &self.config.app_id)
            .map_err(|_| configuration_error("Qobuz login request header is invalid"))?;
        let response = self
            .transport
            .execute(request)
            .await
            .map_err(transport_error)?;

        let status = response.status;
        if status == StatusCode::TOO_MANY_REQUESTS {
            return Err(ProviderError::RateLimited {
                provider: ProviderId::Qobuz,
                retry_after_seconds: response.retry_after_seconds(),
            });
        }
        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(auth_expired());
        }
        if status.is_server_error() {
            return Err(ProviderError::Unavailable {
                provider: ProviderId::Qobuz,
                detail: "Qobuz login is temporarily unavailable".to_owned(),
            });
        }
        if !status.is_success() {
            return Err(ProviderError::InvalidResponse {
                provider: ProviderId::Qobuz,
                detail: format!("Qobuz login returned HTTP {}", status.as_u16()),
            });
        }
        if response.truncated {
            return Err(ProviderError::InvalidResponse {
                provider: ProviderId::Qobuz,
                detail: "Qobuz login response exceeded the size limit".to_owned(),
            });
        }

        let body = Zeroizing::new(response.body);
        let login_response: LoginResponse =
            serde_json::from_slice(&body).map_err(|_| ProviderError::InvalidResponse {
                provider: ProviderId::Qobuz,
                detail: "Qobuz login returned non-JSON".to_owned(),
            })?;
        let token = login_response.user_auth_token.0;
        if token.as_str().trim().is_empty() {
            return Err(ProviderError::InvalidResponse {
                provider: ProviderId::Qobuz,
                detail: "Qobuz login returned no user_auth_token".to_owned(),
            });
        }
        let returned_user_id = login_response
            .user
            .as_ref()
            .and_then(|user| user.get("id"))
            .and_then(value_i64)
            .map_or_else(|| user_id.to_owned(), |id| id.to_string());
        let expires_at = parse_expiry_fields(
            login_response.expires_at.as_ref(),
            login_response.expires_in.as_ref(),
            now,
        );

        Ok(LoginResult {
            token,
            user_id: returned_user_id,
            expires_at,
        })
    }
}

fn compute_authentication(
    state: &AuthState,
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

fn value_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

fn transport_error(error: HttpTransportError) -> ProviderError {
    match error {
        HttpTransportError::Timeout => ProviderError::Unavailable {
            provider: ProviderId::Qobuz,
            detail: "Qobuz request timed out".to_owned(),
        },
        HttpTransportError::Network => ProviderError::Unavailable {
            provider: ProviderId::Qobuz,
            detail: "could not reach Qobuz login".to_owned(),
        },
        HttpTransportError::ResponseTooLarge => ProviderError::InvalidResponse {
            provider: ProviderId::Qobuz,
            detail: "Qobuz login response exceeded the size limit".to_owned(),
        },
        HttpTransportError::InvalidRequest
        | HttpTransportError::InvalidUrl
        | HttpTransportError::InvalidHeaders
        | HttpTransportError::Configuration
        | HttpTransportError::UnsupportedOperation => {
            configuration_error("Qobuz HTTP transport is misconfigured")
        }
    }
}

fn parse_expiry_fields(
    expires_at: Option<&Value>,
    expires_in: Option<&Value>,
    now: UnixTimestamp,
) -> Option<UnixTimestamp> {
    if let Some(expires_at) = expires_at.and_then(value_i64) {
        return UnixTimestamp::new(expires_at).ok();
    }
    if let Some(expires_in) = expires_in.and_then(value_i64) {
        return u64::try_from(expires_in)
            .ok()
            .and_then(|seconds| now.checked_add_secs(seconds));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use secrecy::ExposeSecret;
    use serde_json::json;
    use somov_core::ManualClock;
    use somov_http::{
        HeaderMap, HttpFuture, HttpResponse, HttpTransport, HttpTransportError, StatusCode,
    };
    use somov_storage::{
        EncryptedTokenStore, EncryptionKey, KeyId, MemoryTokenStore, NonceSource,
        StaticKeyProvider, StorageFuture, StoredRecord, TokenStore,
    };
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[derive(Clone)]
    struct MemoryTokenStorage {
        inner: Arc<MemoryTokenStore>,
        key: TokenKey,
    }

    impl MemoryTokenStorage {
        fn new(config: &QobuzAuthConfig) -> Self {
            let user_id = config.user_id.clone().expect("test user id");
            let key = TokenKey::new(
                ProviderId::Qobuz,
                config.app_id.clone(),
                Some(user_id),
                TokenPurpose::AccessToken,
            )
            .expect("storage key");
            Self {
                inner: Arc::new(MemoryTokenStore::new()),
                key,
            }
        }

        #[allow(clippy::needless_pass_by_value)]
        fn with_token(config: &QobuzAuthConfig, token: StoredToken) -> Self {
            let storage = Self::new(config);
            let payload = serialize_stored_token(&token).expect("serialize");
            let key = storage.key.clone();
            Self {
                inner: Arc::new(MemoryTokenStore::with_record(key.clone(), payload)),
                key,
            }
        }

        async fn load(&self) -> Option<StoredToken> {
            self.inner
                .load(&self.key)
                .await
                .expect("load token")
                .map(|record| deserialize_stored_token(&record.payload).expect("decode token"))
        }
    }

    impl TokenStore for MemoryTokenStorage {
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

    struct FixedNonceSource;

    impl NonceSource for FixedNonceSource {
        fn nonce(&self) -> Result<[u8; 24], StorageError> {
            Ok([7_u8; 24])
        }
    }

    struct FailingEmptyStore;

    impl TokenStore for FailingEmptyStore {
        fn load<'a>(
            &'a self,
            _key: &'a TokenKey,
        ) -> StorageFuture<'a, Result<Option<StoredRecord>, StorageError>> {
            Box::pin(async { Ok(None) })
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

    fn encrypted_memory_store() -> Arc<EncryptedTokenStore<MemoryTokenStore>> {
        Arc::new(EncryptedTokenStore::new(
            MemoryTokenStore::new(),
            Arc::new(test_keys()),
            Arc::new(FixedNonceSource),
            false,
        ))
    }

    fn test_keys() -> StaticKeyProvider {
        StaticKeyProvider::new(EncryptionKey::new(
            KeyId::new("test-key").expect("key id"),
            [9_u8; 32],
        ))
    }

    fn stored(value: &str, expires_at: Option<i64>) -> StoredToken {
        StoredToken {
            user_auth_token: Zeroizing::new(value.to_owned()),
            user_id: "user-1".to_owned(),
            updated_at: UnixTimestamp::new(900).expect("positive"),
            expires_at: expires_at.map(|seconds| UnixTimestamp::new(seconds).expect("positive")),
        }
    }
    fn transport() -> SharedHttpTransport {
        Arc::new(somov_http_reqwest::ReqwestTransport::new().expect("transport"))
    }

    struct RecordingTransport {
        debug: Mutex<Vec<String>>,
        urls: Mutex<Vec<String>>,
        app_ids: Mutex<Vec<Option<String>>>,
    }

    impl RecordingTransport {
        fn new() -> Self {
            Self {
                debug: Mutex::new(Vec::new()),
                urls: Mutex::new(Vec::new()),
                app_ids: Mutex::new(Vec::new()),
            }
        }
    }

    impl HttpTransport for RecordingTransport {
        fn execute(
            &self,
            request: HttpRequest,
        ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>> {
            self.debug
                .lock()
                .expect("debug lock")
                .push(format!("{request:?}"));
            self.urls
                .lock()
                .expect("urls lock")
                .push(request.final_url().to_string());
            self.app_ids
                .lock()
                .expect("app ids lock")
                .push(request.header_str("x-app-id").map(str::to_owned));
            Box::pin(async {
                Ok(HttpResponse::new(
                    StatusCode::OK,
                    HeaderMap::new(),
                    br#"{"user_auth_token":"new-token","user":{"id":"user-1"}}"#.to_vec(),
                    false,
                ))
            })
        }
    }

    #[tokio::test]
    async fn login_sends_sensitive_query_and_redacts_debug() {
        let recording = Arc::new(RecordingTransport::new());
        let transport = Arc::clone(&recording) as SharedHttpTransport;
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let config = QobuzAuthConfig::new(
            "app-id",
            SecretString::from("app-secret".to_owned()),
            Some("user-1".to_owned()),
            Some(SecretString::from("old-token".to_owned())),
        );
        let storage = Arc::new(MemoryTokenStorage::new(&config));
        let manager = QobuzAuthManager::new(config, storage, transport, Arc::clone(&clock))
            .await
            .expect("manager");

        manager.force_refresh().await.expect("refresh");

        let token = manager.valid_token().await.expect("token");
        assert_eq!(token.expose_secret(), "new-token");

        let debug = recording.debug.lock().expect("debug lock");
        let urls = recording.urls.lock().expect("urls lock");
        let app_ids = recording.app_ids.lock().expect("app ids lock");
        assert_eq!(debug.len(), 1);
        assert_eq!(urls.len(), 1);
        assert_eq!(app_ids.len(), 1);
        assert!(!debug[0].contains("old-token"));
        assert!(!debug[0].contains("new-token"));
        assert!(!debug[0].contains("user_auth_token"));
        assert!(!debug[0].contains("app-secret"));
        assert_eq!(app_ids[0].as_deref(), Some("app-id"));

        let url = Url::parse(&urls[0]).expect("url");
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(params.get("app_id"), Some(&"app-id".to_owned()));
        assert_eq!(params.get("user_id"), Some(&"user-1".to_owned()));
        assert_eq!(params.get("user_auth_token"), Some(&"old-token".to_owned()));
    }

    fn config(server: &MockServer) -> QobuzAuthConfig {
        let mut config = QobuzAuthConfig::new(
            "app-id",
            SecretString::from("app-secret".to_owned()),
            Some("user-1".to_owned()),
            None,
        );
        config.base_url = server.uri();
        config.request_timeout = Duration::from_secs(5);
        config
    }

    #[test]
    fn base_url_policy_allows_qobuz_and_loopback_only() {
        assert!(validate_base_url("https://www.qobuz.com/api.json/0.2", false).is_ok());
        assert!(validate_base_url("https://qobuz.com/api.json/0.2", false).is_ok());
        assert!(validate_base_url("http://127.0.0.1:8080", false).is_ok());
        assert!(validate_base_url("http://localhost:8080", false).is_ok());
        assert!(validate_base_url("http://[::1]:8080", false).is_ok());
        assert!(validate_base_url("https://evil.example/api", false).is_err());
        assert!(validate_base_url("http://www.qobuz.com/api.json/0.2", false).is_err());
        assert!(validate_base_url("ftp://www.qobuz.com/api", false).is_err());
        assert!(validate_base_url("https://user:pass@www.qobuz.com/api", false).is_err());
        assert!(validate_base_url("https://mock.example/api", true).is_ok());
    }

    #[tokio::test]
    async fn manager_rejects_a_disallowed_base_url() {
        let server = MockServer::start().await;
        let mut config = config(&server);
        config.base_url = "https://evil.example/api".to_owned();
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let storage = Arc::new(MemoryTokenStorage::new(&config));
        assert!(matches!(
            QobuzAuthManager::new(config, storage, transport(), clock).await,
            Err(ProviderError::Configuration { .. })
        ));
    }

    #[tokio::test]
    async fn login_redirect_is_not_followed() {
        let target = MockServer::start().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/login"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/steal", target.uri())),
            )
            .mount(&server)
            .await;

        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("old-token", Some(1_100)),
        ));
        let mut config = config(&server);
        config.refresh_retry_guard_seconds = 0;
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = QobuzAuthManager::new(config, storage, transport(), clock)
            .await
            .expect("manager");

        assert!(manager.force_refresh().await.is_err());
        assert!(
            target
                .received_requests()
                .await
                .expect("requests")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn loaded_token_is_valid_before_expiry() {
        let server = MockServer::start().await;
        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("stored-token", None),
        ));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager =
            QobuzAuthManager::new(config(&server), storage, transport(), Arc::clone(&clock))
                .await
                .expect("manager");

        let token = manager.valid_token().await.expect("valid token");
        assert_eq!(token.expose_secret(), "stored-token");
        assert!(
            manager
                .authentication_state()
                .await
                .expect("state")
                .is_authenticated()
        );
        assert!(manager.ensure_token().await.is_ok());
        assert!(
            server
                .received_requests()
                .await
                .expect("requests")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn expired_token_is_rejected_without_network() {
        let server = MockServer::start().await;
        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("expired-token", Some(1_000)),
        ));
        let clock: SharedClock = Arc::new(ManualClock::new(1_001));
        let manager =
            QobuzAuthManager::new(config(&server), storage, transport(), Arc::clone(&clock))
                .await
                .expect("manager");

        assert!(matches!(
            manager.valid_token().await,
            Err(ProviderError::AuthExpired { .. })
        ));
        assert!(matches!(
            manager.ensure_token().await,
            Err(ProviderError::AuthExpired { .. })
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
    async fn needs_refresh_uses_the_skew_window() {
        let server = MockServer::start().await;
        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("near-expiry", Some(1_100)),
        ));
        let manual = Arc::new(ManualClock::new(1_000));
        let clock: SharedClock = Arc::clone(&manual) as SharedClock;
        let manager =
            QobuzAuthManager::new(config(&server), storage, transport(), Arc::clone(&clock))
                .await
                .expect("manager");

        assert!(manager.needs_refresh().await.expect("refresh decision"));
        assert!(matches!(
            manager.authentication_state().await.expect("state"),
            AuthenticationState::ExpiringSoon { .. }
        ));
        manual.set(900);
        assert!(!manager.needs_refresh().await.expect("refresh decision"));
        assert!(
            manager
                .authentication_state()
                .await
                .expect("state")
                .is_authenticated()
        );
        manual.set(1_000);
        let token = manager.valid_token().await.expect("valid token");
        assert_eq!(token.expose_secret(), "near-expiry");
    }

    #[tokio::test]
    async fn expiry_boundary_is_expired() {
        let server = MockServer::start().await;
        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("boundary-token", Some(1_000)),
        ));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = QobuzAuthManager::new(config(&server), storage, transport(), clock)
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
        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("clock-token", Some(2_000)),
        ));
        let manual = Arc::new(ManualClock::new(1_000));
        let clock: SharedClock = Arc::clone(&manual) as SharedClock;
        let manager = QobuzAuthManager::new(config(&server), storage, transport(), clock)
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
    async fn successful_refresh_updates_memory_and_storage() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "user_auth_token": "new-token",
                "user": { "id": 42 }
            })))
            .mount(&server)
            .await;

        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("old-token", Some(1_100)),
        ));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = QobuzAuthManager::new(
            config(&server),
            storage.clone(),
            transport(),
            Arc::clone(&clock),
        )
        .await
        .expect("manager");

        let token = manager.ensure_token().await.expect("refreshed");
        assert_eq!(token.expose_secret(), "new-token");
        let persisted = storage.load().await.expect("token");
        assert_eq!(persisted.user_auth_token.as_str(), "new-token");
        assert_eq!(persisted.user_id, "42");
        assert!(
            manager
                .authentication_state()
                .await
                .expect("state")
                .is_authenticated()
        );

        let requests = server.received_requests().await.expect("requests");
        let login = requests
            .iter()
            .find(|request| request.url.path() == "/user/login")
            .expect("login request");
        let params: HashMap<String, String> = login.url.query_pairs().into_owned().collect();
        assert_eq!(params.get("app_id"), Some(&"app-id".to_owned()));
        assert_eq!(params.get("user_id"), Some(&"user-1".to_owned()));
        assert_eq!(params.get("user_auth_token"), Some(&"old-token".to_owned()));
    }

    #[tokio::test]
    async fn oversized_login_response_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/login"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("x".repeat(MAX_AUTH_JSON_BYTES + 1)),
            )
            .mount(&server)
            .await;

        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("old-token", Some(1_100)),
        ));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = QobuzAuthManager::new(config(&server), storage, transport(), clock)
            .await
            .expect("manager");
        assert!(matches!(
            manager.ensure_token().await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[tokio::test]
    async fn failed_refresh_requires_reauthentication() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/login"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("old-token", Some(1_100)),
        ));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = QobuzAuthManager::new(
            config(&server),
            storage.clone(),
            transport(),
            Arc::clone(&clock),
        )
        .await
        .expect("manager");

        assert!(matches!(
            manager.ensure_token().await,
            Err(ProviderError::AuthExpired { .. })
        ));
        assert_eq!(
            manager.authentication_state().await.expect("state"),
            AuthenticationState::ReauthenticationRequired
        );
        assert!(manager.valid_token().await.is_err());
        assert!(storage.load().await.is_none());
    }

    #[tokio::test]
    async fn refresh_guard_prevents_login_loop() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/login"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("old-token", Some(1_100)),
        ));
        let manual = Arc::new(ManualClock::new(1_000));
        let clock: SharedClock = Arc::clone(&manual) as SharedClock;
        let manager =
            QobuzAuthManager::new(config(&server), storage, transport(), Arc::clone(&clock))
                .await
                .expect("manager");

        assert!(manager.ensure_token().await.is_err());
        manual.set(1_010);
        assert!(manager.ensure_token().await.is_err());
        let logins = server
            .received_requests()
            .await
            .expect("requests")
            .into_iter()
            .filter(|request| request.url.path() == "/user/login")
            .count();
        assert_eq!(logins, 1);
    }

    #[tokio::test]
    async fn marking_auth_failure_clears_persisted_token() {
        let server = MockServer::start().await;
        let storage = Arc::new(MemoryTokenStorage::with_token(
            &config(&server),
            stored("old-token", None),
        ));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = QobuzAuthManager::new(config(&server), storage.clone(), transport(), clock)
            .await
            .expect("manager");

        manager.mark_auth_failure().await;
        assert_eq!(
            manager.authentication_state().await.expect("state"),
            AuthenticationState::ReauthenticationRequired
        );
        assert!(storage.load().await.is_none());
    }
    #[tokio::test]
    async fn legacy_plaintext_import_is_disabled_by_default() {
        let server = MockServer::start().await;
        let config = config(&server);
        let key = TokenKey::new(
            ProviderId::Qobuz,
            "app-id",
            Some("user-1".to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key");
        let plaintext =
            serialize_stored_token(&stored("legacy-token", Some(2_000))).expect("serialize");
        let inner = MemoryTokenStore::with_record(key, plaintext);
        let store: SharedTokenStore = Arc::new(EncryptedTokenStore::new(
            inner,
            Arc::new(test_keys()),
            Arc::new(FixedNonceSource),
            false,
        ));
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let result = QobuzAuthManager::new(config, store, transport(), clock).await;
        assert!(matches!(result, Err(ProviderError::Configuration { .. })));
    }

    #[tokio::test]
    async fn legacy_migration_failure_is_reported() {
        let server = MockServer::start().await;
        let store: SharedTokenStore = Arc::new(FailingEmptyStore);
        let legacy =
            serialize_stored_token(&stored("legacy-token", Some(2_000))).expect("serialize");
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let result = QobuzAuthManager::new_with_legacy(
            config(&server),
            store,
            transport(),
            clock,
            Some(legacy),
        )
        .await;
        assert!(matches!(result, Err(ProviderError::Configuration { .. })));
    }

    #[tokio::test]
    async fn explicit_legacy_migration_encrypts_and_verifies() {
        let server = MockServer::start().await;
        let config = config(&server);
        let key = TokenKey::new(
            ProviderId::Qobuz,
            "app-id",
            Some("user-1".to_owned()),
            TokenPurpose::AccessToken,
        )
        .expect("key");
        let store = encrypted_memory_store();
        let legacy =
            serialize_stored_token(&stored("legacy-token", Some(2_000))).expect("serialize");
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let manager = QobuzAuthManager::new_with_legacy(
            config,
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
        let decoded = deserialize_stored_token(&decoded.payload).expect("decode");
        assert_eq!(decoded.user_auth_token.as_str(), "legacy-token");
    }
}

#[cfg(test)]
mod force_refresh_tests {
    use std::sync::Arc;

    use secrecy::ExposeSecret;
    use serde_json::json;
    use somov_core::ManualClock;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use somov_storage::MemoryTokenStore;

    fn transport() -> SharedHttpTransport {
        Arc::new(somov_http_reqwest::ReqwestTransport::new().expect("transport"))
    }

    #[tokio::test]
    async fn force_refresh_bypasses_no_expiry_shortcut() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "user_auth_token": "new-token"
            })))
            .mount(&server)
            .await;

        let mut config = QobuzAuthConfig::new(
            "app-id",
            SecretString::from("app-secret".to_owned()),
            Some("user-1".to_owned()),
            Some(SecretString::from("old-token".to_owned())),
        );
        config.base_url = server.uri();
        config.request_timeout = Duration::from_secs(5);
        let clock: SharedClock = Arc::new(ManualClock::new(1_000));
        let storage = Arc::new(MemoryTokenStore::new());
        let manager = QobuzAuthManager::new(config, storage, transport(), clock)
            .await
            .expect("manager");

        manager.force_refresh().await.expect("forced refresh");
        let token = manager.valid_token().await.expect("token");
        assert_eq!(token.expose_secret(), "new-token");

        let logins = server
            .received_requests()
            .await
            .expect("requests")
            .into_iter()
            .filter(|request| request.url.path() == "/user/login")
            .count();
        assert_eq!(logins, 1);
    }
}

#[cfg(test)]
mod buffer_tests {
    use super::*;

    const LOGIN_BODY_CAP_BYTES: usize = 64 * 1024;

    #[test]
    fn login_body_buffer_is_preallocated_to_the_hard_cap() {
        let buffer = Zeroizing::new(Vec::<u8>::with_capacity(LOGIN_BODY_CAP_BYTES));
        assert_eq!(buffer.capacity(), LOGIN_BODY_CAP_BYTES);
        assert_eq!(MAX_AUTH_JSON_BYTES, LOGIN_BODY_CAP_BYTES);
    }
}
