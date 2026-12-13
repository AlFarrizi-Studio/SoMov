//! Pages request routing and shared application construction.

#![allow(clippy::arc_with_non_send_sync)]

use std::sync::Arc;

use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use somov_application::{Application, ApplicationError, SearchParams};
use somov_auth::{
    DEFAULT_QOBUZ_BASE_URL, DEFAULT_QOBUZ_USER_AGENT, DEFAULT_TIDAL_API_URL,
    DEFAULT_TIDAL_AUTH_URL, DEFAULT_TIDAL_USER_AGENT, QobuzAuthConfig, QobuzAuthManager,
    TidalAuthConfig, TidalAuthManager,
};
use somov_core::{ProviderError, ProviderId, SharedClock};
use somov_http::{HeaderMap, HeaderName, HeaderValue, SharedHttpTransport, Url};
use somov_providers::{QobuzProvider, QobuzProviderConfig, TidalProvider, TidalProviderConfig};
use somov_storage::{
    EncryptedTokenStore, EncryptionKeyProvider, NonceSource, SharedRefreshCoordinator,
    SharedTokenStore, TokenKey, TokenPurpose,
};
use wasm_bindgen::JsValue;

use crate::clock::PagesClock;
use crate::env::PagesEnv;
use crate::fetch_transport::PagesFetchTransport;
use crate::host::PagesHost;
use crate::nonce::PagesNonceSource;
use crate::secrets::PagesEncryptionKeyProvider;
use crate::token_store::{PagesRefreshCoordinator, PagesTokenStore};

/// Maximum request body accepted by the Pages ABI.
pub const MAX_REQUEST_BODY_BYTES: usize = 256 * 1024;
const MAX_URL_BYTES: usize = 8 * 1024;
const MAX_HEADERS: usize = 128;
const MAX_HEADER_NAME_BYTES: usize = 256;
const MAX_HEADER_VALUE_BYTES: usize = 8 * 1024;

#[derive(Debug, Deserialize)]
struct WireRequest {
    method: String,
    url: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
}

#[derive(Debug)]
struct PagesRequest {
    method: String,
    url: Url,
    headers: HeaderMap,
}

impl PagesRequest {
    fn parse(json: &str, body: &[u8]) -> Result<Self, PagesResponse> {
        if body.len() > MAX_REQUEST_BODY_BYTES {
            return Err(error_response(
                413,
                "request_too_large",
                "request body is too large",
            ));
        }
        let wire: WireRequest = serde_json::from_str(json)
            .map_err(|_| error_response(400, "invalid_request", "request is invalid"))?;
        let method = wire.method.trim().to_ascii_uppercase();
        if method.is_empty() || method.len() > 16 {
            return Err(error_response(400, "invalid_request", "request is invalid"));
        }
        if wire.url.len() > MAX_URL_BYTES {
            return Err(error_response(400, "invalid_request", "URL is too large"));
        }
        if wire.headers.len() > MAX_HEADERS {
            return Err(error_response(
                400,
                "invalid_request",
                "too many request headers",
            ));
        }
        let url = Url::parse(&wire.url)
            .map_err(|_| error_response(400, "invalid_request", "URL is invalid"))?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err(error_response(400, "invalid_request", "URL is invalid"));
        }
        let mut headers = HeaderMap::new();
        for (name, value) in wire.headers {
            if name.len() > MAX_HEADER_NAME_BYTES || value.len() > MAX_HEADER_VALUE_BYTES {
                return Err(error_response(
                    400,
                    "invalid_request",
                    "request header is too large",
                ));
            }
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| error_response(400, "invalid_request", "request header is invalid"))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|_| error_response(400, "invalid_request", "request header is invalid"))?;
            headers.append(name, value);
        }
        Ok(Self {
            method,
            url,
            headers,
        })
    }
}

/// Serializable response returned to the JavaScript bridge.
#[derive(Debug, Serialize)]
pub struct PagesResponse {
    /// HTTP status.
    pub status: u16,
    /// Response headers.
    pub headers: Vec<(String, String)>,
    /// JSON body as UTF-8 text.
    pub body: String,
}

impl PagesResponse {
    /// Serializes the response envelope for the ABI.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            "{\"status\":500,\"headers\":[[\"content-type\",\"application/json\"]],\
             \"body\":\"{\\\"error\\\":\\\"internal_error\\\",\\\"message\\\":\\\"internal error\\\"}\"}"
                .to_owned()
        })
    }
}

/// Handles one Pages request.
pub async fn handle(
    request_json: &str,
    body: &[u8],
    env_json: &str,
    host_value: JsValue,
) -> PagesResponse {
    let request = match PagesRequest::parse(request_json, body) {
        Ok(request) => request,
        Err(response) => return response,
    };
    if request.method == "GET" && request.url.path() == "/health" {
        return json_response(200, &json!({"status": "ok"}));
    }
    let Ok(env) = PagesEnv::parse(env_json) else {
        return error_response(
            500,
            "runtime_configuration_error",
            "runtime configuration is invalid",
        );
    };
    let host = PagesHost::new(host_value);
    handle_request(&request, &env, host)
        .await
        .unwrap_or_else(|response| response)
}

async fn handle_request(
    request: &PagesRequest,
    env: &PagesEnv,
    host: PagesHost,
) -> Result<PagesResponse, PagesResponse> {
    let path = request.url.path();
    match (request.method.as_str(), path) {
        ("GET", "/ready") => {
            let Ok(runtime) = PagesRuntime::build(env, host).await else {
                return Ok(json_response(
                    503,
                    &json!({
                        "ready": false,
                        "providers": {"qobuz": false, "tidal": false}
                    }),
                ));
            };
            let view = runtime.application.ready_view();
            let status = if view.ready { 200 } else { 503 };
            Ok(json_response(
                status,
                &serde_json::to_value(&view).unwrap_or_else(|_| json!({"ready": false})),
            ))
        }
        ("GET", "/api/v1/providers") => {
            authorize(env, &request.headers)?;
            let runtime = PagesRuntime::build(env, host)
                .await
                .map_err(|error| application_error_response(&error))?;
            let views = runtime
                .application
                .provider_views()
                .await
                .map_err(|error| application_error_response(&error))?;
            Ok(json_response(200, &json!({"providers": views})))
        }
        ("GET", "/api/v1/search") => {
            authorize(env, &request.headers)?;
            let params = parse_search_params(&request.url)?;
            let runtime = PagesRuntime::build(env, host)
                .await
                .map_err(|error| application_error_response(&error))?;
            let response = runtime
                .search(params)
                .await
                .map_err(|error| application_error_response(&error))?;
            Ok(json_response(200, &response))
        }
        ("GET", path) if path.starts_with("/api/v1/tracks/") => {
            authorize(env, &request.headers)?;
            let rest = path.strip_prefix("/api/v1/tracks/").unwrap_or_default();
            let Some((provider, id)) = rest.split_once('/') else {
                return Err(error_response(
                    400,
                    "invalid_request",
                    "provider and id are required",
                ));
            };
            if provider.is_empty() || id.is_empty() {
                return Err(error_response(
                    400,
                    "invalid_request",
                    "provider and id are required",
                ));
            }
            let runtime = PagesRuntime::build(env, host)
                .await
                .map_err(|error| application_error_response(&error))?;
            let value = runtime
                .application
                .track(provider, id)
                .await
                .map_err(|error| application_error_response(&error))?;
            Ok(json_response(200, &value))
        }
        _ if known_path(path) => Ok(error_response(405, "method_not_allowed", "GET is required")),
        _ => Ok(error_response(404, "not_found", "route not found")),
    }
}

fn known_path(path: &str) -> bool {
    matches!(
        path,
        "/health" | "/ready" | "/api/v1/providers" | "/api/v1/search"
    ) || path.starts_with("/api/v1/tracks/")
}

struct PagesRuntime {
    application: Application,
}

impl PagesRuntime {
    #[allow(clippy::too_many_lines)]
    async fn build(env: &PagesEnv, host: PagesHost) -> Result<Self, ApplicationError> {
        if env.qobuz_incomplete() || env.tidal_incomplete() {
            return Err(ApplicationError::ServiceUnavailable {
                code: "incomplete_provider_configuration",
                message: "provider credentials are incomplete".to_owned(),
            });
        }
        if !env.qobuz_configured() && !env.tidal_configured() {
            return Ok(Self {
                application: Application::new(None, None, None, None),
            });
        }
        if !env.token_store_bound {
            return Err(ApplicationError::ServiceUnavailable {
                code: "token_storage_unavailable",
                message: "TOKEN_STORE Durable Object binding is missing".to_owned(),
            });
        }

        let transport: SharedHttpTransport = Arc::new(PagesFetchTransport::new(host.clone()));
        let clock: SharedClock = Arc::new(PagesClock::new(host.clone()));
        let keys: Arc<dyn EncryptionKeyProvider> =
            Arc::new(PagesEncryptionKeyProvider::from_env(env).map_err(|_| {
                ApplicationError::ServiceUnavailable {
                    code: "token_encryption_unavailable",
                    message: "token encryption key configuration is missing or invalid".to_owned(),
                }
            })?);
        let nonces: Arc<dyn NonceSource> = Arc::new(PagesNonceSource);
        let mut qobuz = None;
        let mut qobuz_auth = None;
        let mut tidal = None;
        let mut tidal_auth = None;

        if env.qobuz_configured() {
            let app_id = env.value(&env.qobuz_app_id).ok_or_else(|| {
                ApplicationError::ServiceUnavailable {
                    code: "incomplete_provider_configuration",
                    message: "QOBUZ_APP_ID is required".to_owned(),
                }
            })?;
            let app_secret = env.value(&env.qobuz_app_secret).ok_or_else(|| {
                ApplicationError::ServiceUnavailable {
                    code: "incomplete_provider_configuration",
                    message: "QOBUZ_APP_SECRET is required".to_owned(),
                }
            })?;
            let user_id = env.value(&env.qobuz_user_id).ok_or_else(|| {
                ApplicationError::ServiceUnavailable {
                    code: "incomplete_provider_configuration",
                    message: "QOBUZ_USER_ID is required for token storage".to_owned(),
                }
            })?;
            let mut config = QobuzAuthConfig::new(
                app_id.clone(),
                SecretString::from(app_secret),
                Some(user_id.clone()),
                env.value(&env.qobuz_user_auth_token)
                    .map(SecretString::from),
            );
            config.base_url = env
                .value(&env.qobuz_base_url)
                .unwrap_or_else(|| DEFAULT_QOBUZ_BASE_URL.to_owned());
            config.user_agent = env
                .value(&env.qobuz_user_agent)
                .unwrap_or_else(|| DEFAULT_QOBUZ_USER_AGENT.to_owned());
            let key = TokenKey::new(
                ProviderId::Qobuz,
                app_id,
                Some(user_id),
                TokenPurpose::AccessToken,
            )
            .map_err(|_| ApplicationError::ServiceUnavailable {
                code: "token_storage_unavailable",
                message: "Qobuz token key is invalid".to_owned(),
            })?;
            let store: SharedTokenStore = Arc::new(EncryptedTokenStore::new(
                PagesTokenStore::new(host.clone(), &key),
                Arc::clone(&keys),
                Arc::clone(&nonces),
                false,
            ));
            let coordinator: SharedRefreshCoordinator =
                Arc::new(PagesRefreshCoordinator::new(host.clone(), &key));
            let auth = Arc::new(
                QobuzAuthManager::new_with_coordinator(
                    config,
                    store,
                    Arc::clone(&transport),
                    Arc::clone(&clock),
                    Arc::clone(&coordinator),
                )
                .await
                .map_err(ApplicationError::Provider)?,
            );
            let provider = QobuzProvider::new(
                Arc::clone(&auth),
                QobuzProviderConfig {
                    allow_experimental: PagesEnv::enabled(&env.qobuz_allow_experimental),
                    ..QobuzProviderConfig::default()
                },
                Arc::clone(&transport),
                Arc::clone(&clock),
            )
            .map_err(ApplicationError::Provider)?;
            qobuz = Some(Arc::new(provider));
            qobuz_auth = Some(auth);
        }

        if env.tidal_configured() {
            let client_id = env.value(&env.tidal_client_id).ok_or_else(|| {
                ApplicationError::ServiceUnavailable {
                    code: "incomplete_provider_configuration",
                    message: "TIDAL_CLIENT_ID is required".to_owned(),
                }
            })?;
            let client_secret = env.value(&env.tidal_client_secret).ok_or_else(|| {
                ApplicationError::ServiceUnavailable {
                    code: "incomplete_provider_configuration",
                    message: "TIDAL_CLIENT_SECRET is required".to_owned(),
                }
            })?;
            let mut config =
                TidalAuthConfig::new(client_id.clone(), SecretString::from(client_secret));
            config.auth_base_url = env
                .value(&env.tidal_auth_url)
                .unwrap_or_else(|| DEFAULT_TIDAL_AUTH_URL.to_owned());
            config.api_base_url = env
                .value(&env.tidal_api_url)
                .unwrap_or_else(|| DEFAULT_TIDAL_API_URL.to_owned());
            config.user_agent = env
                .value(&env.tidal_user_agent)
                .unwrap_or_else(|| DEFAULT_TIDAL_USER_AGENT.to_owned());
            let key = TokenKey::new(
                ProviderId::Tidal,
                client_id,
                None,
                TokenPurpose::ClientCredentials,
            )
            .map_err(|_| ApplicationError::ServiceUnavailable {
                code: "token_storage_unavailable",
                message: "Tidal token key is invalid".to_owned(),
            })?;
            let store: SharedTokenStore = Arc::new(EncryptedTokenStore::new(
                PagesTokenStore::new(host.clone(), &key),
                Arc::clone(&keys),
                Arc::clone(&nonces),
                false,
            ));
            let coordinator: SharedRefreshCoordinator =
                Arc::new(PagesRefreshCoordinator::new(host.clone(), &key));
            let auth = Arc::new(
                TidalAuthManager::new_with_coordinator(
                    config,
                    store,
                    Arc::clone(&transport),
                    Arc::clone(&clock),
                    Arc::clone(&coordinator),
                )
                .await
                .map_err(ApplicationError::Provider)?,
            );
            let provider = TidalProvider::new(
                Arc::clone(&auth),
                TidalProviderConfig {
                    allow_experimental: PagesEnv::enabled(&env.tidal_allow_experimental),
                    country_code: env.value(&env.tidal_country_code),
                    ..TidalProviderConfig::default()
                },
                Arc::clone(&transport),
            )
            .map_err(ApplicationError::Provider)?;
            tidal = Some(Arc::new(provider));
            tidal_auth = Some(auth);
        }

        Ok(Self {
            application: Application::new(qobuz, tidal, qobuz_auth, tidal_auth),
        })
    }

    async fn search(&self, params: SearchParams) -> Result<Value, ApplicationError> {
        let selected = self.application.selected_provider(&params)?;
        let response = self.application.search(params).await?;
        serde_json::to_value(response).map_err(|_| {
            ApplicationError::Provider(ProviderError::InvalidResponse {
                provider: selected,
                detail: "could not serialize search response".to_owned(),
            })
        })
    }
}

fn parse_search_params(url: &Url) -> Result<SearchParams, PagesResponse> {
    let mut params = SearchParams {
        q: String::new(),
        artist: None,
        album: None,
        duration_ms: None,
        isrc: None,
        provider: None,
    };
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "q" => params.q = value.into_owned(),
            "artist" => params.artist = Some(value.into_owned()),
            "album" => params.album = Some(value.into_owned()),
            "duration_ms" => {
                params.duration_ms = Some(value.parse().map_err(|_| {
                    error_response(400, "invalid_query", "duration_ms must be an integer")
                })?);
            }
            "isrc" => params.isrc = Some(value.into_owned()),
            "provider" => params.provider = Some(value.into_owned()),
            _ => {}
        }
    }
    if params.q.trim().is_empty() {
        return Err(error_response(400, "invalid_query", "q is required"));
    }
    Ok(params)
}

fn authorize(env: &PagesEnv, headers: &HeaderMap) -> Result<(), PagesResponse> {
    let Some(expected) = env.api_key() else {
        if PagesEnv::enabled(&env.allow_anonymous) {
            return Ok(());
        }
        return Err(error_response(
            503,
            "api_key_not_configured",
            "API key is not configured",
        ));
    };
    let provided = headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .or_else(|| {
            headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer ").map(str::to_owned))
        });
    match provided {
        None => Err(error_response(
            401,
            "missing_api_key",
            "API key is required",
        )),
        Some(provided) if constant_time_eq(provided.as_bytes(), expected.as_bytes()) => Ok(()),
        Some(_) => Err(error_response(
            401,
            "invalid_api_key",
            "API key is required",
        )),
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right.iter())
        .fold(0_u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

fn json_response<T: Serialize>(status: u16, value: &T) -> PagesResponse {
    let body = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned());
    PagesResponse {
        status,
        headers: vec![("content-type".to_owned(), "application/json".to_owned())],
        body,
    }
}

fn error_response(status: u16, code: &str, message: &str) -> PagesResponse {
    json_response(status, &json!({"error": code, "message": message}))
}

fn application_error_response(error: &ApplicationError) -> PagesResponse {
    let mut response = json_response(
        error.status_code(),
        &json!({"error": error.code(), "message": error.message()}),
    );
    if let Some(seconds) = error.retry_after_seconds() {
        response
            .headers
            .push(("retry-after".to_owned(), seconds.to_string()));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_query_requires_q_and_valid_duration() {
        let missing = Url::parse("https://pages.test/api/v1/search").expect("url");
        assert_eq!(parse_search_params(&missing).expect_err("q").status, 400);
        let invalid =
            Url::parse("https://pages.test/api/v1/search?q=x&duration_ms=nope").expect("url");
        assert_eq!(
            parse_search_params(&invalid).expect_err("duration").status,
            400
        );
        let valid =
            Url::parse("https://pages.test/api/v1/search?q=x&duration_ms=1000").expect("url");
        assert_eq!(
            parse_search_params(&valid).expect("params").duration_ms,
            Some(1_000)
        );
    }

    #[test]
    fn request_limits_are_enforced() {
        let body = vec![0_u8; MAX_REQUEST_BODY_BYTES + 1];
        let response = PagesRequest::parse(
            r#"{"method":"GET","url":"https://x.test","headers":[]}"#,
            &body,
        )
        .expect_err("body limit");
        assert_eq!(response.status, 413);
    }

    #[test]
    fn constant_time_compare_rejects_different_lengths() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"abc", b"abd"));
    }
}
