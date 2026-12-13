//! Worker application construction and HTTP routes.
#![allow(clippy::arc_with_non_send_sync)]

use secrecy::SecretString;
use serde_json::{Value, json};
use somov_application::{Application, ApplicationError, SearchParams};
use somov_auth::{
    DEFAULT_QOBUZ_BASE_URL, DEFAULT_QOBUZ_USER_AGENT, DEFAULT_TIDAL_API_URL,
    DEFAULT_TIDAL_AUTH_URL, DEFAULT_TIDAL_USER_AGENT, QobuzAuthConfig, QobuzAuthManager,
    TidalAuthConfig, TidalAuthManager,
};
use somov_core::{Clock, ProviderError, ProviderId, SharedClock};
use somov_http::SharedHttpTransport;
use somov_protocols::bitchord::{
    Manifest, ProtocolError, SearchParams as BitChordSearchParams,
    SearchResponse as BitChordSearchResponse, StreamParams as BitChordStreamParams,
    map_stream_response as map_bit_chord_stream,
};
use somov_protocols::mochy::{
    Manifest as MochyManifest, SearchParams as MochySearchParams,
    SearchResponse as MochySearchResponse, StreamParams as MochyStreamParams,
    map_stream_response as map_mochy_stream,
};
use somov_providers::{QobuzProvider, QobuzProviderConfig, TidalProvider, TidalProviderConfig};
use somov_storage::{
    EncryptedTokenStore, EncryptionKeyProvider, NonceSource, SharedRefreshCoordinator,
    SharedTokenStore, TokenKey, TokenPurpose,
};
use std::sync::Arc;
use worker::{Env, Headers, Method, Request, Response, Result};

use crate::WorkerClock;
use crate::fetch_transport::CloudflareFetchTransport;
use crate::nonce::WorkerNonceSource;
use crate::secrets::WorkerEncryptionKeyProvider;
use crate::token_store::{DurableObjectRefreshCoordinator, DurableObjectTokenStore};

/// Builds and handles one Worker API request.
pub async fn handle(request: Request, env: Env) -> Result<Response> {
    let url = request.url()?;
    let path = url.path().to_owned();
    match (request.method(), path.as_str()) {
        (Method::Get, "/health") => json_response(200, &json!({"status": "ok"})),
        (Method::Get, "/ready") => {
            let Ok(runtime) = WorkerRuntime::build(&env).await else {
                return json_response(
                    503,
                    &json!({
                        "ready": false,
                        "providers": {"qobuz": false, "tidal": false}
                    }),
                );
            };
            let view = runtime.application.ready_view();
            let status = if view.ready { 200 } else { 503 };
            json_response(
                status,
                &serde_json::to_value(&view).unwrap_or_else(|_| json!({"ready": false})),
            )
        }
        (Method::Get, "/api/v1/providers") => {
            if let Err(response) = authorize(&env, request.headers()) {
                return Ok(response);
            }
            let runtime = match WorkerRuntime::build(&env).await {
                Ok(runtime) => runtime,
                Err(error) => return application_error_response(&error),
            };
            match runtime.application.provider_views().await {
                Ok(views) => json_response(200, &json!({"providers": views})),
                Err(error) => application_error_response(&error),
            }
        }
        (Method::Get, "/api/v1/search") => {
            if let Err(response) = authorize(&env, request.headers()) {
                return Ok(response);
            }
            let params = match parse_search_params(&url) {
                Ok(params) => params,
                Err(error) => return application_error_response(&error),
            };
            let runtime = match WorkerRuntime::build(&env).await {
                Ok(runtime) => runtime,
                Err(error) => return application_error_response(&error),
            };
            match runtime.search(params).await {
                Ok(response) => json_response(200, &response),
                Err(error) => application_error_response(&error),
            }
        }
        (Method::Get, path) if path.starts_with("/api/v1/tracks/") => {
            if let Err(response) = authorize(&env, request.headers()) {
                return Ok(response);
            }
            let Some(rest) = path.strip_prefix("/api/v1/tracks/") else {
                return Ok(error_response(
                    400,
                    "invalid_request",
                    "provider and id are required",
                ));
            };
            let Some((provider, id)) = rest.split_once('/') else {
                return Ok(error_response(
                    400,
                    "invalid_request",
                    "provider and id are required",
                ));
            };
            if provider.is_empty() || id.is_empty() {
                return Ok(error_response(
                    400,
                    "invalid_request",
                    "provider and id are required",
                ));
            }
            let runtime = match WorkerRuntime::build(&env).await {
                Ok(runtime) => runtime,
                Err(error) => return application_error_response(&error),
            };
            match runtime.track(provider, id).await {
                Ok(value) => json_response(200, &value),
                Err(error) => application_error_response(&error),
            }
        }
        (Method::Get, "/manifest.json") => json_response(
            200,
            &Manifest::somov(env!("CARGO_PKG_VERSION"), false, false, false),
        ),
        (Method::Get, "/mochy/manifest.json") => {
            json_response(200, &MochyManifest::somov(env!("CARGO_PKG_VERSION")))
        }
        (Method::Get, "/search") => bit_chord_search(&url, &env).await,
        (Method::Get, "/mochy/search") => mochy_search(&url, &env).await,
        (Method::Get, path) if path.starts_with("/stream/") => {
            addon_stream(&url, &path, true, &env).await
        }
        (Method::Get, path) if path.starts_with("/mochy/stream/") => {
            addon_stream(&url, &path, false, &env).await
        }
        _ if known_path(&path) => Ok(method_not_allowed_response()),
        _ => Ok(error_response(404, "not_found", "route not found")),
    }
}

fn known_path(path: &str) -> bool {
    matches!(
        path,
        "/health" | "/ready" | "/api/v1/providers" | "/api/v1/search"
    ) || path.starts_with("/api/v1/tracks/")
}

fn method_not_allowed_response() -> Response {
    error_response(405, "method_not_allowed", "GET is required")
}

struct WorkerRuntime {
    application: Application,
}

impl WorkerRuntime {
    #[allow(clippy::too_many_lines)]
    async fn build(env: &Env) -> std::result::Result<Self, ApplicationError> {
        let transport: SharedHttpTransport = Arc::new(CloudflareFetchTransport::new());
        let clock: SharedClock = Arc::new(WorkerClock);

        let qobuz_app_id = var(env, "QOBUZ_APP_ID");
        let qobuz_secret = secret(env, "QOBUZ_APP_SECRET");
        let qobuz_configured = qobuz_app_id.is_some() && qobuz_secret.is_some();
        let qobuz_incomplete = qobuz_app_id.is_some() != qobuz_secret.is_some();

        let tidal_client_id = var(env, "TIDAL_CLIENT_ID");
        let tidal_secret = secret(env, "TIDAL_CLIENT_SECRET");
        let tidal_configured = tidal_client_id.is_some() && tidal_secret.is_some();
        let tidal_incomplete = tidal_client_id.is_some() != tidal_secret.is_some();

        if qobuz_incomplete || tidal_incomplete {
            return Err(ApplicationError::ServiceUnavailable {
                code: "incomplete_provider_configuration",
                message: "provider credentials are incomplete".to_owned(),
            });
        }
        if !qobuz_configured && !tidal_configured {
            return Ok(Self {
                application: Application::new(None, None, None, None),
            });
        }

        let namespace = env.durable_object("TOKEN_STORE").map_err(|_| {
            ApplicationError::ServiceUnavailable {
                code: "token_storage_unavailable",
                message: "TOKEN_STORE Durable Object binding is missing".to_owned(),
            }
        })?;
        let keys: Arc<dyn EncryptionKeyProvider> =
            Arc::new(WorkerEncryptionKeyProvider::from_env(env).map_err(|_| {
                ApplicationError::ServiceUnavailable {
                    code: "token_encryption_unavailable",
                    message: "token encryption key configuration is missing or invalid".to_owned(),
                }
            })?);
        let nonces: Arc<dyn NonceSource> = Arc::new(WorkerNonceSource);

        let mut qobuz = None;
        let mut qobuz_auth = None;
        if qobuz_configured {
            let app_id = qobuz_app_id.expect("checked");
            let app_secret = qobuz_secret.expect("checked");
            let user_id =
                var(env, "QOBUZ_USER_ID").ok_or_else(|| ApplicationError::ServiceUnavailable {
                    code: "incomplete_provider_configuration",
                    message: "QOBUZ_USER_ID is required for token storage".to_owned(),
                })?;
            let mut config = QobuzAuthConfig::new(
                app_id.clone(),
                SecretString::from(app_secret.to_string()),
                Some(user_id.clone()),
                secret(env, "QOBUZ_USER_AUTH_TOKEN")
                    .map(|token| SecretString::from(token.to_string())),
            );
            config.base_url =
                var(env, "QOBUZ_BASE_URL").unwrap_or_else(|| DEFAULT_QOBUZ_BASE_URL.to_owned());
            config.user_agent =
                var(env, "QOBUZ_USER_AGENT").unwrap_or_else(|| DEFAULT_QOBUZ_USER_AGENT.to_owned());
            config.allow_custom_base_url = bool_var(env, "SOMOV_ALLOW_CUSTOM_PROVIDER_HOSTS");
            let key = TokenKey::new(
                ProviderId::Qobuz,
                app_id.clone(),
                Some(user_id),
                TokenPurpose::AccessToken,
            )
            .map_err(|_| ApplicationError::ServiceUnavailable {
                code: "token_storage_unavailable",
                message: "Qobuz token key is invalid".to_owned(),
            })?;
            let store: SharedTokenStore = Arc::new(EncryptedTokenStore::new(
                DurableObjectTokenStore::new(&namespace, &key).map_err(|_| {
                    ApplicationError::ServiceUnavailable {
                        code: "token_storage_unavailable",
                        message: "Qobuz Durable Object storage is unavailable".to_owned(),
                    }
                })?,
                Arc::clone(&keys),
                Arc::clone(&nonces),
                false,
            ));
            let coordinator: SharedRefreshCoordinator = Arc::new(
                DurableObjectRefreshCoordinator::new(&namespace, &key).map_err(|_| {
                    ApplicationError::ServiceUnavailable {
                        code: "refresh_coordination_unavailable",
                        message: "Qobuz refresh coordinator is unavailable".to_owned(),
                    }
                })?,
            );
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
                    allow_experimental: bool_var(env, "SOMOV_ALLOW_EXPERIMENTAL_QOBUZ"),
                    ..QobuzProviderConfig::default()
                },
                Arc::clone(&transport),
                Arc::clone(&clock),
            )
            .map_err(ApplicationError::Provider)?;
            qobuz = Some(Arc::new(provider));
            qobuz_auth = Some(auth);
        }

        let mut tidal = None;
        let mut tidal_auth = None;
        if tidal_configured {
            let client_id = tidal_client_id.expect("checked");
            let client_secret = tidal_secret.expect("checked");
            let mut config = TidalAuthConfig::new(
                client_id.clone(),
                SecretString::from(client_secret.to_string()),
            );
            config.auth_base_url =
                var(env, "TIDAL_AUTH_URL").unwrap_or_else(|| DEFAULT_TIDAL_AUTH_URL.to_owned());
            config.api_base_url =
                var(env, "TIDAL_API_URL").unwrap_or_else(|| DEFAULT_TIDAL_API_URL.to_owned());
            config.user_agent =
                var(env, "TIDAL_USER_AGENT").unwrap_or_else(|| DEFAULT_TIDAL_USER_AGENT.to_owned());
            config.allow_custom_base_url = bool_var(env, "SOMOV_ALLOW_CUSTOM_PROVIDER_HOSTS");
            let key = TokenKey::new(
                ProviderId::Tidal,
                client_id.clone(),
                None,
                TokenPurpose::ClientCredentials,
            )
            .map_err(|_| ApplicationError::ServiceUnavailable {
                code: "token_storage_unavailable",
                message: "Tidal token key is invalid".to_owned(),
            })?;
            let store: SharedTokenStore = Arc::new(EncryptedTokenStore::new(
                DurableObjectTokenStore::new(&namespace, &key).map_err(|_| {
                    ApplicationError::ServiceUnavailable {
                        code: "token_storage_unavailable",
                        message: "Tidal Durable Object storage is unavailable".to_owned(),
                    }
                })?,
                Arc::clone(&keys),
                Arc::clone(&nonces),
                false,
            ));
            let coordinator: SharedRefreshCoordinator = Arc::new(
                DurableObjectRefreshCoordinator::new(&namespace, &key).map_err(|_| {
                    ApplicationError::ServiceUnavailable {
                        code: "refresh_coordination_unavailable",
                        message: "Tidal refresh coordinator is unavailable".to_owned(),
                    }
                })?,
            );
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
                    allow_experimental: bool_var(env, "SOMOV_ALLOW_EXPERIMENTAL_TIDAL"),
                    country_code: var(env, "TIDAL_COUNTRY_CODE"),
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

    async fn search(&self, params: SearchParams) -> std::result::Result<Value, ApplicationError> {
        let selected = self.application.selected_provider(&params)?;
        let response = self.application.search(params).await?;
        serde_json::to_value(response).map_err(|_| {
            ApplicationError::Provider(ProviderError::InvalidResponse {
                provider: selected,
                detail: "could not serialize search response".to_owned(),
            })
        })
    }

    async fn track(
        &self,
        provider: &str,
        id: &str,
    ) -> std::result::Result<Value, ApplicationError> {
        self.application.track(provider, id).await
    }
}

fn protocol_response(error: &ProtocolError) -> Response {
    let status = error.status_code();
    Response::from_json(&error.error_body())
        .map(|response| response.with_status(status))
        .unwrap_or_else(|_| error_response(500, "internal_error", "internal error"))
}

fn protocol_from_application(error: &ApplicationError) -> ProtocolError {
    let code = error.code();
    let message = error.message();
    match error.status_code() {
        400 => ProtocolError::bad_request(code, message),
        403 => ProtocolError::forbidden(code, message),
        404 => ProtocolError::not_found(code, message),
        429 => ProtocolError::rate_limited(error.retry_after_seconds().unwrap_or(1)),
        502 => ProtocolError::bad_gateway(code, message),
        503 => ProtocolError::service_unavailable(code, message),
        _ => ProtocolError::internal(code, message),
    }
}

fn query_value(url: &url::Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

async fn bit_chord_search(url: &url::Url, env: &Env) -> Result<Response> {
    let params = BitChordSearchParams {
        q: query_value(url, "q").unwrap_or_default(),
        quality: query_value(url, "quality"),
        title: query_value(url, "title"),
        artist: query_value(url, "artist"),
        atmos: query_value(url, "atmos"),
    };
    let request = match params.validate() {
        Ok(request) => request,
        Err(error) => return Ok(protocol_response(&error)),
    };
    let runtime = match WorkerRuntime::build(env).await {
        Ok(runtime) => runtime,
        Err(error) => return Ok(protocol_response(&protocol_from_application(&error))),
    };
    if runtime.application.resolver_providers().is_empty() {
        return Ok(protocol_response(&ProtocolError::service_unavailable(
            "provider_unavailable",
            "no provider is configured",
        )));
    }
    let report = match runtime
        .application
        .resolver_search(&request.query, request.quality, 25, 0.95)
        .await
    {
        Ok(report) => report,
        Err(error) => return Ok(protocol_response(&ProtocolError::from(&error))),
    };
    json_response(200, &BitChordSearchResponse::from_report(&report))
}

async fn mochy_search(url: &url::Url, env: &Env) -> Result<Response> {
    let params = MochySearchParams {
        q: query_value(url, "q").unwrap_or_default(),
        quality: query_value(url, "quality"),
        title: query_value(url, "title"),
        artist: query_value(url, "artist"),
        atmos: query_value(url, "atmos"),
    };
    let request = match params.validate() {
        Ok(request) => request,
        Err(error) => return Ok(protocol_response(&error)),
    };
    let runtime = match WorkerRuntime::build(env).await {
        Ok(runtime) => runtime,
        Err(error) => return Ok(protocol_response(&protocol_from_application(&error))),
    };
    if runtime.application.resolver_providers().is_empty() {
        return Ok(protocol_response(&ProtocolError::service_unavailable(
            "provider_unavailable",
            "no provider is configured",
        )));
    }
    let report = match runtime
        .application
        .resolver_search(
            &request.query,
            request.quality,
            somov_protocols::mochy::MAX_SEARCH_ROWS,
            0.95,
        )
        .await
    {
        Ok(report) => report,
        Err(error) => return Ok(protocol_response(&ProtocolError::from(&error))),
    };
    json_response(200, &MochySearchResponse::from_report(&report))
}

async fn addon_stream(url: &url::Url, path: &str, bit_chord: bool, env: &Env) -> Result<Response> {
    let prefix = if bit_chord {
        "/stream/"
    } else {
        "/mochy/stream/"
    };
    let Some(id) = path.strip_prefix(prefix) else {
        return Ok(error_response(404, "not_found", "route not found"));
    };
    if id.is_empty() || id.contains('/') {
        return Ok(protocol_response(&ProtocolError::bad_request(
            "invalid_stream",
            "provider and track id are required",
        )));
    }
    let runtime = match WorkerRuntime::build(env).await {
        Ok(runtime) => runtime,
        Err(error) => return Ok(protocol_response(&protocol_from_application(&error))),
    };
    let Ok(now) = WorkerClock.now() else {
        return Ok(protocol_response(&ProtocolError::service_unavailable(
            "clock_unavailable",
            "the runtime clock is unavailable",
        )));
    };
    if bit_chord {
        let request = match (BitChordStreamParams {
            id: id.to_owned(),
            quality: query_value(url, "quality"),
            atmos: query_value(url, "atmos"),
        })
        .validate()
        {
            Ok(request) => request,
            Err(error) => return Ok(protocol_response(&error)),
        };
        let target = match runtime
            .application
            .resolve_target_by_id(
                request.target.provider().as_str(),
                request.target.track_id(),
                0.95,
            )
            .await
        {
            Ok(target) => target,
            Err(error) => return Ok(protocol_response(&protocol_from_application(&error))),
        };
        let report = match runtime
            .application
            .resolver_resolve(&target, request.quality, true, now, 0.95)
            .await
        {
            Ok(report) => report,
            Err(error) => return Ok(protocol_response(&ProtocolError::from(&error))),
        };
        match map_bit_chord_stream(&report, &request, now) {
            Ok(response) => json_response(200, &response),
            Err(error) => Ok(protocol_response(&error)),
        }
    } else {
        let request = match (MochyStreamParams {
            id: id.to_owned(),
            quality: query_value(url, "quality"),
            atmos: query_value(url, "atmos"),
        })
        .validate()
        {
            Ok(request) => request,
            Err(error) => return Ok(protocol_response(&error)),
        };
        let target = match runtime
            .application
            .resolve_target_by_id(
                request.target.provider().as_str(),
                request.target.track_id(),
                0.95,
            )
            .await
        {
            Ok(target) => target,
            Err(error) => return Ok(protocol_response(&protocol_from_application(&error))),
        };
        let report = match runtime
            .application
            .resolver_resolve(&target, request.quality, true, now, 0.95)
            .await
        {
            Ok(report) => report,
            Err(error) => return Ok(protocol_response(&ProtocolError::from(&error))),
        };
        match map_mochy_stream(&report, &request, now) {
            Ok(response) => json_response(200, &response),
            Err(error) => Ok(protocol_response(&error)),
        }
    }
}
fn parse_search_params(url: &url::Url) -> std::result::Result<SearchParams, ApplicationError> {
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

fn authorize(env: &Env, headers: &Headers) -> std::result::Result<(), Response> {
    let expected = secret(env, "SOMOV_API_KEY");
    let Some(expected) = expected else {
        if bool_var(env, "SOMOV_ALLOW_ANONYMOUS") {
            return Ok(());
        }
        return Err(error_response(
            503,
            "api_key_not_configured",
            "API key is not configured",
        ));
    };
    let provided = headers.get("x-api-key").ok().flatten().or_else(|| {
        headers
            .get("authorization")
            .ok()
            .flatten()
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

fn secret(env: &Env, name: &str) -> Option<zeroize::Zeroizing<String>> {
    env.secret(name)
        .ok()
        .map(|value| zeroize::Zeroizing::new(value.to_string()))
        .filter(|value| !value.trim().is_empty())
}

fn var(env: &Env, name: &str) -> Option<String> {
    env.var(name)
        .ok()
        .map(|value| value.to_string())
        .filter(|value| !value.trim().is_empty())
}

fn bool_var(env: &Env, name: &str) -> bool {
    var(env, name).is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn json_response<T: serde::Serialize>(status: u16, value: &T) -> Result<Response> {
    Ok(Response::from_json(value)?.with_status(status))
}

fn error_response(status: u16, code: &str, message: &str) -> Response {
    Response::from_json(&json!({"error": code, "message": message}))
        .unwrap_or_else(|_| Response::error("error", 500).expect("response"))
        .with_status(status)
}

fn application_error_response(error: &ApplicationError) -> Result<Response> {
    let status = error.status_code();
    let mut response = Response::from_json(&json!({
        "error": error.code(),
        "message": error.message()
    }))?
    .with_status(status);
    if let Some(seconds) = error.retry_after_seconds() {
        let _ = response
            .headers_mut()
            .set("retry-after", &seconds.to_string());
    }
    Ok(response)
}
