//! Vercel Rust Function adapter.
//!
//! Thin handlers over the shared `somov-application` orchestration. Provider
//! tokens are stored in PostgreSQL through `EncryptedTokenStore`; no native
//! filesystem or process-global durable state is used. `WarmState` only caches
//! initialization per deployed Function instance.

use std::future::Future;
use std::sync::Arc;

use secrecy::SecretString;
use serde_json::{Value, json};
use somov_application::{ApplicationError, SearchParams};
use somov_auth::{
    DEFAULT_QOBUZ_BASE_URL, DEFAULT_QOBUZ_USER_AGENT, DEFAULT_TIDAL_API_URL,
    DEFAULT_TIDAL_AUTH_URL, DEFAULT_TIDAL_USER_AGENT, QobuzAuthConfig, QobuzAuthManager,
    TidalAuthConfig, TidalAuthManager,
};
use somov_core::SharedClock;
use somov_http::SharedHttpTransport;
use somov_providers::{QobuzProvider, QobuzProviderConfig, TidalProvider, TidalProviderConfig};
use somov_server::{
    ApiAuthError, AppState, ServerConfig, SystemClock, check_api_key, native_transport,
};
use somov_storage::{
    EncryptedTokenStore, EncryptionKeyProvider, NonceSource, SharedRefreshCoordinator,
    SharedTokenStore,
};
use somov_storage_native::{OsNonceSource, key_provider_from_env};
use somov_storage_postgres::PostgresBackend;
use tokio::sync::OnceCell;
use vercel_runtime::{Error, Request, Response, ResponseBody};

/// Warm-instance state cell. Per deployed Function instance only; not durable.
pub struct WarmState<T> {
    cell: OnceCell<T>,
}

impl<T> WarmState<T> {
    /// Creates an empty warm-state cell.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cell: OnceCell::const_new(),
        }
    }

    /// Initializes once; failed initialization leaves the cell empty for retry.
    pub async fn get_or_init<F, Fut, E>(&self, init: F) -> Result<&T, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        self.cell.get_or_try_init(init).await
    }
}

impl<T> Default for WarmState<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Process-local warm state for the current Rust Function instance.
pub static APP_STATE: WarmState<AppState> = WarmState::new();

fn boxed(error: impl std::fmt::Display) -> Error {
    Box::new(std::io::Error::other(error.to_string()))
}

fn env_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// Builds PostgreSQL-backed provider state from environment variables.
///
/// `AppState` contains the token store and refresh coordinator used by the
/// provider-facing application. `PostgresOAuthStateStore` remains available
/// from `PostgresBackend` but is not injected because no provider OAuth flow is
/// enabled; wiring it into `AppState` before an authorized flow exists would
/// imply unimplemented behavior.
#[allow(clippy::too_many_lines)]
pub async fn state() -> Result<AppState, Error> {
    let config = ServerConfig::from_env().map_err(boxed)?;
    if config.api_key.is_none() && !config.allow_anonymous {
        return Err(boxed(
            "SOMOV_API_KEY is required; set SOMOV_ALLOW_ANONYMOUS=true only for explicit anonymous deployments",
        ));
    }
    let mut state = AppState::empty();
    state.api_key = config.api_key.clone();

    let qobuz_configured =
        env_value("QOBUZ_APP_ID").is_some() && env_value("QOBUZ_APP_SECRET").is_some();
    let tidal_configured =
        env_value("TIDAL_CLIENT_ID").is_some() && env_value("TIDAL_CLIENT_SECRET").is_some();
    if !qobuz_configured && !tidal_configured {
        return Ok(state);
    }

    let database_url = env_value("SOMOV_DATABASE_URL")
        .or_else(|| env_value("POSTGRES_URL"))
        .or_else(|| env_value("DATABASE_URL"))
        .ok_or_else(|| boxed("SOMOV_DATABASE_URL is required for durable token storage"))?;
    let max_connections = env_value("SOMOV_DATABASE_MAX_CONNECTIONS")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(3)
        .clamp(1, 20);
    let backend = PostgresBackend::connect(&database_url, max_connections)
        .await
        .map_err(boxed)?;

    let keys: Arc<dyn EncryptionKeyProvider> = Arc::new(key_provider_from_env().map_err(boxed)?);
    let nonces: Arc<dyn NonceSource> = Arc::new(OsNonceSource);
    let transport: SharedHttpTransport = native_transport().map_err(boxed)?;
    let clock: SharedClock = Arc::new(SystemClock::new());

    if qobuz_configured {
        let app_id = env_value("QOBUZ_APP_ID").expect("checked");
        let app_secret = env_value("QOBUZ_APP_SECRET").expect("checked");
        let user_id = env_value("QOBUZ_USER_ID")
            .ok_or_else(|| boxed("QOBUZ_USER_ID is required for token storage"))?;
        let mut auth_config = QobuzAuthConfig::new(
            app_id.clone(),
            SecretString::from(app_secret),
            Some(user_id.clone()),
            env_value("QOBUZ_USER_AUTH_TOKEN").map(SecretString::from),
        );
        auth_config.base_url =
            env_value("QOBUZ_BASE_URL").unwrap_or_else(|| DEFAULT_QOBUZ_BASE_URL.to_owned());
        auth_config.user_agent =
            env_value("QOBUZ_USER_AGENT").unwrap_or_else(|| DEFAULT_QOBUZ_USER_AGENT.to_owned());
        let store: SharedTokenStore = Arc::new(EncryptedTokenStore::new(
            backend.token_store(),
            Arc::clone(&keys),
            Arc::clone(&nonces),
            false,
        ));
        let coordinator: SharedRefreshCoordinator = Arc::new(backend.refresh_coordinator());
        let auth = Arc::new(
            QobuzAuthManager::new_with_coordinator(
                auth_config,
                store,
                Arc::clone(&transport),
                Arc::clone(&clock),
                coordinator,
            )
            .await
            .map_err(boxed)?,
        );
        let provider = QobuzProvider::new(
            Arc::clone(&auth),
            QobuzProviderConfig {
                allow_experimental: config.experimental.qobuz,
                ..QobuzProviderConfig::default()
            },
            Arc::clone(&transport),
            Arc::clone(&clock),
        )
        .map_err(boxed)?;
        state.qobuz = Some(Arc::new(provider));
        state.qobuz_auth = Some(auth);
    }

    if tidal_configured {
        let client_id = env_value("TIDAL_CLIENT_ID").expect("checked");
        let client_secret = env_value("TIDAL_CLIENT_SECRET").expect("checked");
        let mut auth_config =
            TidalAuthConfig::new(client_id.clone(), SecretString::from(client_secret));
        auth_config.auth_base_url =
            env_value("TIDAL_AUTH_URL").unwrap_or_else(|| DEFAULT_TIDAL_AUTH_URL.to_owned());
        auth_config.api_base_url =
            env_value("TIDAL_API_URL").unwrap_or_else(|| DEFAULT_TIDAL_API_URL.to_owned());
        auth_config.user_agent =
            env_value("TIDAL_USER_AGENT").unwrap_or_else(|| DEFAULT_TIDAL_USER_AGENT.to_owned());
        let store: SharedTokenStore = Arc::new(EncryptedTokenStore::new(
            backend.token_store(),
            Arc::clone(&keys),
            Arc::clone(&nonces),
            false,
        ));
        let coordinator: SharedRefreshCoordinator = Arc::new(backend.refresh_coordinator());
        let auth = Arc::new(
            TidalAuthManager::new_with_coordinator(
                auth_config,
                store,
                Arc::clone(&transport),
                Arc::clone(&clock),
                coordinator,
            )
            .await
            .map_err(boxed)?,
        );
        let provider = TidalProvider::new(
            Arc::clone(&auth),
            TidalProviderConfig {
                allow_experimental: config.experimental.tidal,
                country_code: env_value("TIDAL_COUNTRY_CODE"),
                ..TidalProviderConfig::default()
            },
            transport,
        )
        .map_err(boxed)?;
        state.tidal = Some(Arc::new(provider));
        state.tidal_auth = Some(auth);
    }

    Ok(state)
}

/// Returns the warm shared state, initializing safely under concurrent calls.
pub async fn shared_state() -> Result<&'static AppState, Error> {
    APP_STATE.get_or_init(state).await
}

fn json_response(status: u16, value: Value) -> Result<Response<ResponseBody>, Error> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(ResponseBody::from(value))
        .map_err(Error::from)
}

fn error_json(status: u16, code: &str, message: &str) -> Result<Response<ResponseBody>, Error> {
    json_response(status, json!({"error": code, "message": message}))
}

fn application_error_response(error: &ApplicationError) -> Result<Response<ResponseBody>, Error> {
    let mut builder = Response::builder()
        .status(error.status_code())
        .header("content-type", "application/json");
    if let Some(seconds) = error.retry_after_seconds() {
        builder = builder.header("retry-after", seconds.to_string());
    }
    builder
        .body(ResponseBody::from(json!({
            "error": error.code(),
            "message": error.message()
        })))
        .map_err(Error::from)
}

fn authorize(state: &AppState, request: &Request) -> Result<(), Response<ResponseBody>> {
    check_api_key(state, request.headers()).map_err(|error| {
        let code = match error {
            ApiAuthError::Missing => "missing_api_key",
            ApiAuthError::Invalid => "invalid_api_key",
        };
        error_json(401, code, "API key is required").unwrap_or_else(|_| {
            Response::builder()
                .status(401)
                .body(ResponseBody::from("{}"))
                .expect("static 401 response")
        })
    })
}

/// Health handler (public).
#[allow(clippy::unused_async)]
pub async fn health(request: Request) -> Result<Response<ResponseBody>, Error> {
    if request.method().as_str() != "GET" {
        return error_json(405, "method_not_allowed", "GET is required");
    }
    json_response(200, json!({"status": "ok"}))
}

/// Readiness handler.
pub async fn ready(request: Request) -> Result<Response<ResponseBody>, Error> {
    if request.method().as_str() != "GET" {
        return error_json(405, "method_not_allowed", "GET is required");
    }
    match shared_state().await {
        Ok(state) => {
            let view = state.application().ready_view();
            let status = if view.ready { 200 } else { 503 };
            json_response(
                status,
                serde_json::to_value(&view).unwrap_or_else(|_| json!({"ready": false})),
            )
        }
        Err(_) => json_response(
            503,
            json!({
                "ready": false,
                "providers": {"qobuz": false, "tidal": false}
            }),
        ),
    }
}

/// Provider status/capability handler (protected).
pub async fn providers(request: Request) -> Result<Response<ResponseBody>, Error> {
    if request.method().as_str() != "GET" {
        return error_json(405, "method_not_allowed", "GET is required");
    }
    let Ok(state) = shared_state().await else {
        return error_json(
            503,
            "server_unavailable",
            "server configuration is incomplete",
        );
    };
    if let Err(response) = authorize(state, &request) {
        return Ok(response);
    }
    match state.application().provider_views().await {
        Ok(views) => json_response(200, json!({"providers": views})),
        Err(error) => application_error_response(&error),
    }
}

/// Catalogue search handler (protected). Playback is never exposed.
pub async fn search(request: Request) -> Result<Response<ResponseBody>, Error> {
    if request.method().as_str() != "GET" {
        return error_json(405, "method_not_allowed", "GET is required");
    }
    let Ok(state) = shared_state().await else {
        return error_json(
            503,
            "server_unavailable",
            "server configuration is incomplete",
        );
    };
    if let Err(response) = authorize(state, &request) {
        return Ok(response);
    }
    let params = match search_params(&request) {
        Ok(params) => params,
        Err(error) => return application_error_response(&error),
    };
    match state.application().search(params).await {
        Ok(response) => json_response(200, serde_json::to_value(&response)?),
        Err(error) => application_error_response(&error),
    }
}

/// Track metadata handler (protected), matching native `/api/v1/tracks/...`.
pub async fn track(request: Request) -> Result<Response<ResponseBody>, Error> {
    if request.method().as_str() != "GET" {
        return error_json(405, "method_not_allowed", "GET is required");
    }
    let Ok(state) = shared_state().await else {
        return error_json(
            503,
            "server_unavailable",
            "server configuration is incomplete",
        );
    };
    if let Err(response) = authorize(state, &request) {
        return Ok(response);
    }
    let Some(query_string) = request.uri().query() else {
        return error_json(400, "invalid_request", "provider and id are required");
    };
    if query_string.len() > 8 * 1024 {
        return error_json(400, "invalid_request", "query is too large");
    }
    let mut provider = None;
    let mut id = None;
    for (key, value) in url::form_urlencoded::parse(query_string.as_bytes()) {
        match key.as_ref() {
            "provider" => provider = Some(value.into_owned()),
            "id" => id = Some(value.into_owned()),
            _ => {}
        }
    }
    let (Some(provider), Some(id)) = (provider, id.filter(|id| !id.trim().is_empty())) else {
        return error_json(400, "invalid_request", "provider and id are required");
    };
    match state.application().track(&provider, &id).await {
        Ok(value) => json_response(200, value),
        Err(error) => application_error_response(&error),
    }
}

fn search_params(request: &Request) -> Result<SearchParams, ApplicationError> {
    let query_string = request.uri().query().unwrap_or_default();
    if query_string.len() > 8 * 1024 {
        return Err(ApplicationError::BadRequest {
            code: "invalid_query",
            message: "query is too large".to_owned(),
        });
    }
    let mut params = SearchParams {
        q: String::new(),
        artist: None,
        album: None,
        duration_ms: None,
        isrc: None,
        provider: None,
    };
    for (key, value) in url::form_urlencoded::parse(query_string.as_bytes()) {
        match key.as_ref() {
            "q" => params.q = value.into_owned(),
            "artist" => params.artist = Some(value.into_owned()),
            "album" => params.album = Some(value.into_owned()),
            "duration_ms" => {
                params.duration_ms =
                    Some(value.parse().map_err(|_| ApplicationError::BadRequest {
                        code: "invalid_query",
                        message: "duration_ms must be an integer".to_owned(),
                    })?);
            }
            "isrc" => params.isrc = Some(value.into_owned()),
            "provider" => params.provider = Some(value.into_owned()),
            _ => {}
        }
    }
    if params.q.trim().is_empty() {
        return Err(ApplicationError::BadRequest {
            code: "invalid_query",
            message: "q is required".to_owned(),
        });
    }
    Ok(params)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_response_has_status_and_content_type() {
        let response = json_response(429, json!({"error": "rate_limited"})).expect("response");
        assert_eq!(response.status(), 429);
        assert_eq!(
            response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
    }

    #[test]
    fn application_errors_use_shared_status_mapping() {
        let error = ApplicationError::Provider(somov_core::ProviderError::RateLimited {
            provider: somov_core::ProviderId::Tidal,
            retry_after_seconds: 7,
        });
        let response = application_error_response(&error).expect("response");
        assert_eq!(response.status(), 429);
        assert_eq!(
            response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok()),
            Some("7")
        );
    }

    #[tokio::test]
    async fn warm_state_reuses_single_initialization() {
        let warm: WarmState<AppState> = WarmState::new();
        let (first, second) = tokio::join!(
            warm.get_or_init(|| async { Ok::<_, ()>(AppState::empty()) }),
            warm.get_or_init(|| async { Ok::<_, ()>(AppState::empty()) })
        );
        let first = first.expect("first");
        let second = second.expect("second");
        assert!(std::ptr::eq(first, second));
    }

    #[tokio::test]
    async fn warm_state_retries_after_failed_initialization() {
        let warm: WarmState<AppState> = WarmState::new();
        assert!(
            warm.get_or_init(|| async { Err::<AppState, ()>(()) })
                .await
                .is_err()
        );
        assert!(
            warm.get_or_init(|| async { Ok::<_, ()>(AppState::empty()) })
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn warm_state_multiple_requests_share_state() {
        let warm: WarmState<AppState> = WarmState::new();
        for _ in 0..3 {
            assert!(
                warm.get_or_init(|| async { Ok::<AppState, ()>(AppState::empty()) })
                    .await
                    .is_ok()
            );
        }
    }
}
