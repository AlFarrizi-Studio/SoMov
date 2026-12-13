//! Axum HTTP server for SoMov.
//!
//! M3.1 exposes health, readiness, provider capability/status, catalogue search,
//! and track metadata. It does not expose playback, manifests, or Tidal stream
//! resolution.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use thiserror::Error;
use tokio::net::TcpListener;
use tracing::info;
use zeroize::Zeroizing;

use somov_application::{
    Application, ApplicationError, SearchParams, provider_error_status as app_status,
};
use somov_auth::{QobuzAuthConfig, QobuzAuthManager, TidalAuthConfig, TidalAuthManager};
use somov_cache::StreamCache;
use somov_cache_persistent::{
    CacheBackend, CacheLimits, FileCacheBackend, MemoryCacheBackend, ProviderCache,
};
use somov_core::{ProviderError, SharedClock, SoMovError};
use somov_http::SharedHttpTransport;
use somov_http_reqwest::ReqwestTransport;
use somov_protocols::bitchord::{
    AUTH_REALM, Manifest, ProtocolError, SearchParams as BitChordSearchParams,
    SearchResponse as BitChordSearchResponse, StreamParams as BitChordStreamParams,
    map_stream_response,
};
use somov_protocols::bitchord_auth::{
    BitChordAuthConfig, BitChordAuthVerifier, DEFAULT_BITCHORD_ISSUER, normalize_host,
};
use somov_protocols::mochy::{
    Manifest as MochyManifest, SearchParams as MochySearchParams,
    SearchResponse as MochySearchResponse, StreamParams as MochyStreamParams,
    map_stream_response as map_mochy_stream,
};
use somov_providers::{
    QobuzProvider, QobuzProviderConfig, TidalCatalogueTrack, TidalProvider, TidalProviderConfig,
};
use somov_storage::{EncryptedTokenStore, MemoryTokenStore, SharedTokenStore};
use somov_storage_native::{
    FileTokenStore, OsNonceSource, key_provider_from_env, read_legacy_plaintext_token,
};

pub mod clock;

pub use clock::SystemClock;

/// Allowed experimental opt-in for a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExperimentalPolicy {
    /// Qobuz experimental opt-in.
    pub qobuz: bool,
    /// Tidal experimental opt-in.
    pub tidal: bool,
}

/// BitChord host configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct BitchordSettings {
    /// Require BitChord JWT/proof on `/search` and `/stream`.
    pub auth_enabled: bool,
    /// Normalized proof host, required when auth is enabled.
    pub host: String,
    /// Expected JWT issuer/JWKS base.
    pub issuer: String,
    /// Advertised download support. M5 has no download route, so this must be false.
    pub allow_downloads: bool,
    /// Ask the client to validate lossless playback.
    pub check_valid_lossless: bool,
    /// Minimum confidence for BitChord metadata matching.
    pub match_threshold: f32,
}

impl BitchordSettings {
    /// Loads BitChord configuration from the environment.
    pub fn from_env() -> Result<Self, ServerError> {
        let auth_enabled = env_bool_strict("SOMOV_BITCHORD_AUTH_ENABLED")?;
        let issuer = std::env::var("SOMOV_BITCHORD_ISSUER")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BITCHORD_ISSUER.to_owned());
        let allow_downloads = env_bool_strict("SOMOV_BITCHORD_ALLOW_DOWNLOADS")?;
        if allow_downloads {
            return Err(ServerError::Config(
                "BitChord downloads are not supported in M5".to_owned(),
            ));
        }
        let host = if auth_enabled {
            let host = std::env::var("SOMOV_BITCHORD_HOST")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    ServerError::Config(
                        "SOMOV_BITCHORD_HOST is required when BitChord auth is enabled".to_owned(),
                    )
                })?;
            normalize_host(&host)
                .map_err(|error| ServerError::Config(format!("BitChord host: {error}")))?
        } else {
            String::new()
        };
        if auth_enabled {
            BitChordAuthConfig::new(&issuer, &host)
                .map_err(|error| ServerError::Config(format!("BitChord auth: {error}")))?;
        }
        Ok(Self {
            auth_enabled,
            host,
            issuer,
            allow_downloads,
            check_valid_lossless: env_bool_strict("SOMOV_BITCHORD_CHECK_VALID_LOSSLESS")?,
            match_threshold: parse_match_threshold(
                std::env::var("SOMOV_BITCHORD_MATCH_THRESHOLD")
                    .ok()
                    .as_deref(),
            )?,
        })
    }
}

impl Default for BitchordSettings {
    fn default() -> Self {
        Self {
            auth_enabled: false,
            host: String::new(),
            issuer: DEFAULT_BITCHORD_ISSUER.to_owned(),
            allow_downloads: false,
            check_valid_lossless: false,
            match_threshold: 0.95,
        }
    }
}
/// Mochy web-module configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct MochySettings {
    /// Enable `/mochy` routes. Defaults to false to avoid public exposure.
    pub enabled: bool,
    /// Minimum confidence for Mochy metadata matching.
    pub match_threshold: f32,
}

impl MochySettings {
    /// Loads Mochy configuration from the environment.
    pub fn from_env() -> Result<Self, ServerError> {
        Ok(Self {
            enabled: env_bool_strict("SOMOV_MOCHY_ENABLED")?,
            match_threshold: parse_mochy_threshold(
                std::env::var("SOMOV_MOCHY_MATCH_THRESHOLD").ok().as_deref(),
            )?,
        })
    }
}

impl Default for MochySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            match_threshold: 0.95,
        }
    }
}
/// M7 provider cache configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheSettings {
    /// Native file-cache directory; empty disables persistence.
    pub dir: Option<PathBuf>,
    /// Explicit ephemeral memory cache when no directory is configured.
    pub memory: bool,
    /// Provider-row/metadata TTL in seconds.
    pub ttl_seconds: u64,
    /// Maximum retained cache entries.
    pub max_entries: usize,
    /// Maximum total payload bytes.
    pub max_bytes: u64,
}

impl CacheSettings {
    /// Loads optional cache configuration from the environment.
    pub fn from_env() -> Result<Self, ServerError> {
        let memory = env_bool_strict("SOMOV_CACHE_MEMORY")?;
        let dir = std::env::var("SOMOV_CACHE_DIR")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from);
        let ttl_seconds = std::env::var("SOMOV_CACHE_TTL_SECONDS")
            .ok()
            .map(|value| {
                value.trim().parse::<u64>().map_err(|_| {
                    ServerError::Config("SOMOV_CACHE_TTL_SECONDS must be an integer".to_owned())
                })
            })
            .transpose()?
            .unwrap_or(300);
        if !(1..=86_400).contains(&ttl_seconds) {
            return Err(ServerError::Config(
                "SOMOV_CACHE_TTL_SECONDS must be between 1 and 86400".to_owned(),
            ));
        }
        let max_entries = parse_cache_usize("SOMOV_CACHE_MAX_ENTRIES", 256)?;
        let max_bytes = parse_cache_u64("SOMOV_CACHE_MAX_BYTES", 8 * 1024 * 1024)?;
        Ok(Self {
            dir,
            memory,
            ttl_seconds,
            max_entries,
            max_bytes,
        })
    }
}

impl Default for CacheSettings {
    fn default() -> Self {
        Self {
            dir: None,
            memory: false,
            ttl_seconds: 300,
            max_entries: 256,
            max_bytes: 8 * 1024 * 1024,
        }
    }
}
/// Server configuration loaded from the environment.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Bind address.
    pub bind: SocketAddr,
    /// Tracing filter.
    pub log_filter: String,
    /// Experimental policy.
    pub experimental: ExperimentalPolicy,
    /// Optional API key. Missing keys are only allowed on loopback or when
    /// anonymous access is explicitly enabled.
    pub api_key: Option<Arc<SecretString>>,
    /// Explicit anonymous access opt-in for public bindings.
    pub allow_anonymous: bool,
    /// BitChord host configuration.
    pub bitchord: BitchordSettings,
    /// Mochy web-module configuration.
    pub mochy: MochySettings,
    /// Provider cache configuration.
    pub cache: CacheSettings,
}

impl ServerConfig {
    /// Loads configuration from the environment with safe defaults.
    pub fn from_env() -> Result<Self, ServerError> {
        let bind = std::env::var("SOMOV_BIND")
            .unwrap_or_else(|_| "0.0.0.0:3000".to_owned())
            .parse::<SocketAddr>()
            .map_err(|_| {
                ServerError::Config("SOMOV_BIND is not a valid socket address".to_owned())
            })?;
        let log_filter = std::env::var("SOMOV_LOG").unwrap_or_else(|_| "info".to_owned());
        let experimental = ExperimentalPolicy {
            qobuz: env_bool("SOMOV_QOBUZ_ALLOW_EXPERIMENTAL"),
            tidal: env_bool("SOMOV_TIDAL_ALLOW_EXPERIMENTAL"),
        };
        let api_key = std::env::var("SOMOV_API_KEY")
            .ok()
            .filter(|key| !key.trim().is_empty())
            .map(|key| Arc::new(SecretString::from(key)));
        let allow_anonymous = env_bool("SOMOV_ALLOW_ANONYMOUS");
        if !bind.ip().is_loopback() && api_key.is_none() && !allow_anonymous {
            return Err(ServerError::Config(
                "public bind requires SOMOV_API_KEY or SOMOV_ALLOW_ANONYMOUS=true".to_owned(),
            ));
        }
        let bitchord = BitchordSettings::from_env()?;
        let mochy = MochySettings::from_env()?;
        let cache = CacheSettings::from_env()?;
        Ok(Self {
            bind,
            log_filter,
            experimental,
            api_key,
            allow_anonymous,
            bitchord,
            mochy,
            cache,
        })
    }
}

fn env_bool_strict(name: &str) -> Result<bool, ServerError> {
    let Some(value) = std::env::var(name).ok() else {
        return Ok(false);
    };
    parse_strict_bool(&value).ok_or_else(|| {
        ServerError::Config(format!(
            "{name} must be a boolean (true/false/1/0/yes/no/on/off)"
        ))
    })
}

fn parse_strict_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn parse_match_threshold(value: Option<&str>) -> Result<f32, ServerError> {
    let Some(value) = value else {
        return Ok(0.95);
    };
    let threshold = value.trim().parse::<f32>().map_err(|_| {
        ServerError::Config("SOMOV_BITCHORD_MATCH_THRESHOLD must be a number".to_owned())
    })?;
    if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
        return Err(ServerError::Config(
            "SOMOV_BITCHORD_MATCH_THRESHOLD must be between 0 and 1".to_owned(),
        ));
    }
    Ok(threshold)
}
fn parse_cache_usize(name: &str, default: usize) -> Result<usize, ServerError> {
    let Some(value) = std::env::var(name).ok() else {
        return Ok(default);
    };
    let value = value
        .trim()
        .parse::<usize>()
        .map_err(|_| ServerError::Config(format!("{name} must be a positive integer")))?;
    if value == 0 {
        return Err(ServerError::Config(format!("{name} must be positive")));
    }
    Ok(value)
}

fn parse_cache_u64(name: &str, default: u64) -> Result<u64, ServerError> {
    let Some(value) = std::env::var(name).ok() else {
        return Ok(default);
    };
    let value = value
        .trim()
        .parse::<u64>()
        .map_err(|_| ServerError::Config(format!("{name} must be a positive integer")))?;
    if value == 0 {
        return Err(ServerError::Config(format!("{name} must be positive")));
    }
    Ok(value)
}

fn parse_mochy_threshold(value: Option<&str>) -> Result<f32, ServerError> {
    let Some(value) = value else {
        return Ok(0.95);
    };
    let threshold = value.trim().parse::<f32>().map_err(|_| {
        ServerError::Config("SOMOV_MOCHY_MATCH_THRESHOLD must be a number".to_owned())
    })?;
    if !threshold.is_finite() || !(0.0..=1.0).contains(&threshold) {
        return Err(ServerError::Config(
            "SOMOV_MOCHY_MATCH_THRESHOLD must be between 0 and 1".to_owned(),
        ));
    }
    Ok(threshold)
}

fn env_bool(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Builds the native HTTP transport used by the server and by native adapters.
///
/// Vercel Rust Functions and conventional native hosts use this same
/// Reqwest-backed transport. Cloudflare Workers must not call it.
pub fn native_transport() -> Result<SharedHttpTransport, ServerError> {
    ReqwestTransport::new()
        .map(|transport| Arc::new(transport) as SharedHttpTransport)
        .map_err(|error| ServerError::Config(format!("HTTP transport: {error}")))
}

/// Builds the native token store.
///
/// `SOMOV_TOKEN_STORAGE_DIR` selects encrypted file storage and requires
/// `SOMOV_TOKEN_ENCRYPTION_KEY`. Memory storage is selected only with an
/// explicit `SOMOV_ALLOW_EPHEMERAL_TOKEN_STORAGE=true` opt-in.
pub fn native_token_store() -> Result<SharedTokenStore, ServerError> {
    if let Ok(directory) = std::env::var("SOMOV_TOKEN_STORAGE_DIR") {
        if directory.trim().is_empty() {
            return Err(ServerError::Config(
                "SOMOV_TOKEN_STORAGE_DIR is empty".to_owned(),
            ));
        }
        let keys = key_provider_from_env()
            .map_err(|error| ServerError::Config(format!("token encryption: {error}")))?;
        let inner = FileTokenStore::new(directory);
        let store = EncryptedTokenStore::new(inner, Arc::new(keys), Arc::new(OsNonceSource), false);
        return Ok(Arc::new(store));
    }
    if env_bool("SOMOV_ALLOW_EPHEMERAL_TOKEN_STORAGE") {
        return Ok(Arc::new(MemoryTokenStore::new()));
    }
    Err(ServerError::Config(
        "SOMOV_TOKEN_STORAGE_DIR is required for provider credentials; set \
         SOMOV_ALLOW_EPHEMERAL_TOKEN_STORAGE=true only for explicit ephemeral use"
            .to_owned(),
    ))
}

async fn legacy_token_from_env(variable: &str) -> Result<Option<Zeroizing<Vec<u8>>>, ServerError> {
    if !env_bool("SOMOV_ALLOW_LEGACY_PLAINTEXT_TOKEN_IMPORT") {
        return Ok(None);
    }
    let Some(path) = std::env::var(variable)
        .ok()
        .filter(|path| !path.trim().is_empty())
    else {
        return Ok(None);
    };
    let legacy = read_legacy_plaintext_token(std::path::Path::new(&path))
        .await
        .map_err(|error| ServerError::Config(format!("legacy token import: {error}")))?;
    if legacy.is_some() {
        info!(variable, "legacy plaintext token import enabled");
    }
    Ok(legacy)
}

/// Shared server state. Providers are optional so the server can start before an
/// operator has configured credentials.
#[derive(Clone)]
pub struct AppState {
    /// Qobuz adapter, when configured.
    pub qobuz: Option<Arc<QobuzProvider>>,
    /// Tidal catalogue adapter, when configured.
    pub tidal: Option<Arc<TidalProvider>>,
    /// Qobuz auth manager, when configured.
    pub qobuz_auth: Option<Arc<QobuzAuthManager>>,
    /// Tidal auth manager, when configured.
    pub tidal_auth: Option<Arc<TidalAuthManager>>,
    /// Optional API key for protected routes.
    pub api_key: Option<Arc<SecretString>>,
    /// Portable clock used by BitChord stream/resolve routes.
    pub clock: SharedClock,
    /// Manifest served at `/manifest.json`.
    pub bitchord_manifest: Manifest,
    /// BitChord host authentication, when enabled.
    pub bitchord_auth: Option<Arc<BitChordAuthVerifier>>,
    /// Minimum confidence for BitChord metadata matching.
    pub bitchord_match_threshold: f32,
    /// Serve Mochy routes and manifest.
    pub mochy_enabled: bool,
    /// Minimum confidence for Mochy metadata matching.
    pub mochy_match_threshold: f32,
    /// Optional persistent/memory provider-row cache.
    pub cache: Option<Arc<ProviderCache>>,
    /// In-memory expiry-aware stream URL cache (never persisted).
    pub stream_cache: Arc<StreamCache>,
    /// Stream cache TTL in seconds.
    pub cache_ttl_seconds: u64,
}

impl AppState {
    /// Creates an empty state.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            qobuz: None,
            tidal: None,
            qobuz_auth: None,
            tidal_auth: None,
            api_key: None,
            clock: Arc::new(SystemClock::new()),
            bitchord_manifest: Manifest::somov(env!("CARGO_PKG_VERSION"), false, false, false),
            bitchord_auth: None,
            bitchord_match_threshold: 0.95,
            mochy_enabled: false,
            mochy_match_threshold: 0.95,
            cache: None,
            stream_cache: Arc::new(StreamCache::new(256)),
            cache_ttl_seconds: 300,
        }
    }

    /// Builds state from environment variables. Providers without complete
    /// credentials are left unconfigured; configured-but-invalid providers fail
    /// startup with a sanitized error.
    #[allow(clippy::too_many_lines)]
    pub async fn from_env(
        experimental: ExperimentalPolicy,
        api_key: Option<Arc<SecretString>>,
        bitchord: BitchordSettings,
        mochy: MochySettings,
        cache: CacheSettings,
    ) -> Result<Self, ServerError> {
        let mut state = Self::empty();
        state.api_key = api_key;
        state.bitchord_manifest = Manifest::somov(
            env!("CARGO_PKG_VERSION"),
            bitchord.auth_enabled,
            bitchord.allow_downloads,
            bitchord.check_valid_lossless,
        );
        state.bitchord_match_threshold = bitchord.match_threshold;
        state.mochy_enabled = mochy.enabled;
        state.mochy_match_threshold = mochy.match_threshold;
        let clock: SharedClock = Arc::new(SystemClock::new());
        state.clock = Arc::clone(&clock);
        state.cache_ttl_seconds = cache.ttl_seconds;
        let limits = CacheLimits::new(cache.max_entries, cache.max_bytes)
            .map_err(|error| ServerError::Config(format!("cache limits: {error}")))?;
        let backend: Option<Arc<dyn CacheBackend>> = if let Some(dir) = cache.dir {
            Some(Arc::new(
                FileCacheBackend::open(dir, limits, Arc::clone(&clock))
                    .await
                    .map_err(|error| ServerError::Config(format!("cache file backend: {error}")))?,
            ))
        } else if cache.memory {
            Some(Arc::new(MemoryCacheBackend::new(
                limits,
                Arc::clone(&clock),
            )))
        } else {
            None
        };
        if let Some(backend) = backend {
            state.cache = Some(Arc::new(ProviderCache::new(
                backend,
                cache.ttl_seconds,
                64,
                512 * 1024,
            )));
        }
        let qobuz_configured =
            std::env::var("QOBUZ_APP_ID").is_ok() && std::env::var("QOBUZ_APP_SECRET").is_ok();
        let tidal_configured = std::env::var("TIDAL_CLIENT_ID").is_ok()
            && std::env::var("TIDAL_CLIENT_SECRET").is_ok();
        let needs_transport = bitchord.auth_enabled || qobuz_configured || tidal_configured;
        let transport = needs_transport.then(native_transport).transpose()?;
        if bitchord.auth_enabled {
            let config = BitChordAuthConfig::new(bitchord.issuer.clone(), bitchord.host.clone())
                .map_err(|error| ServerError::Config(format!("BitChord auth: {error}")))?;
            let verifier = BitChordAuthVerifier::new(
                config,
                transport
                    .as_ref()
                    .expect("BitChord auth requires transport")
                    .clone(),
                Arc::clone(&clock),
            )
            .map_err(|error| ServerError::Config(format!("BitChord auth: {error}")))?;
            state.bitchord_auth = Some(Arc::new(verifier));
        }
        if !qobuz_configured && !tidal_configured {
            return Ok(state);
        }

        let transport = transport.expect("providers require transport");
        let store = native_token_store()?;

        if qobuz_configured {
            let config = QobuzAuthConfig::from_env()
                .map_err(|error| ServerError::Config(format!("Qobuz auth: {error}")))?;
            let legacy = legacy_token_from_env("QOBUZ_TOKEN_PATH").await?;
            let auth = Arc::new(
                QobuzAuthManager::new_with_legacy(
                    config,
                    Arc::clone(&store),
                    Arc::clone(&transport),
                    Arc::clone(&clock),
                    legacy,
                )
                .await
                .map_err(|error| ServerError::Config(format!("Qobuz auth: {error}")))?,
            );
            let provider = QobuzProvider::new(
                Arc::clone(&auth),
                QobuzProviderConfig {
                    allow_experimental: experimental.qobuz,
                    ..QobuzProviderConfig::default()
                },
                Arc::clone(&transport),
                Arc::clone(&clock),
            )
            .map_err(|error| ServerError::Config(format!("Qobuz provider: {error}")))?;
            state.qobuz = Some(Arc::new(provider));
            state.qobuz_auth = Some(auth);
        }

        if tidal_configured {
            let config = TidalAuthConfig::from_env()
                .map_err(|error| ServerError::Config(format!("Tidal auth: {error}")))?;
            let legacy = legacy_token_from_env("TIDAL_TOKEN_PATH").await?;
            let auth = Arc::new(
                TidalAuthManager::new_with_legacy(
                    config,
                    Arc::clone(&store),
                    Arc::clone(&transport),
                    Arc::clone(&clock),
                    legacy,
                )
                .await
                .map_err(|error| ServerError::Config(format!("Tidal auth: {error}")))?,
            );
            let provider = TidalProvider::new(
                Arc::clone(&auth),
                TidalProviderConfig {
                    allow_experimental: experimental.tidal,
                    ..TidalProviderConfig::default()
                },
                transport,
            )
            .map_err(|error| ServerError::Config(format!("Tidal provider: {error}")))?;
            state.tidal = Some(Arc::new(provider));
            state.tidal_auth = Some(auth);
        }

        Ok(state)
    }

    /// Resolves provider metadata-by-ID with M7 metadata caching when configured.
    pub async fn resolve_target_by_id(
        &self,
        provider: &str,
        track_id: &str,
        threshold: f32,
    ) -> Result<somov_resolver::ResolveTarget, ApplicationError> {
        if let Some(cache) = &self.cache
            && let Ok(now) = self.clock.now()
        {
            return self
                .application()
                .resolve_target_by_id_cached(provider, track_id, threshold, cache, now)
                .await;
        }
        self.application()
            .resolve_target_by_id(provider, track_id, threshold)
            .await
    }
    /// Runs resolver search with M7 caches when configured.
    pub async fn resolver_search(
        &self,
        query: &somov_core::TrackQuery,
        quality: somov_core::Quality,
        limit: usize,
        threshold: f32,
    ) -> Result<somov_resolver::SearchReport, SoMovError> {
        if let Some(cache) = &self.cache
            && let Ok(now) = self.clock.now()
        {
            return self
                .application()
                .resolver_search_persistent(query, quality, limit, threshold, cache, now)
                .await;
        }
        self.application()
            .resolver_search(query, quality, limit, threshold)
            .await
    }

    /// Resolves a target with M7 provider caches and the memory stream cache.
    pub async fn resolver_resolve(
        &self,
        target: &somov_resolver::ResolveTarget,
        quality: somov_core::Quality,
        allow_failover: bool,
        now: somov_core::UnixTimestamp,
        threshold: f32,
    ) -> Result<somov_resolver::ResolveReport, SoMovError> {
        if let Some(cache) = &self.cache {
            return self
                .application()
                .resolver_resolve_persistent(
                    target,
                    quality,
                    allow_failover,
                    now,
                    threshold,
                    cache,
                    &self.stream_cache,
                    self.cache_ttl_seconds,
                )
                .await;
        }
        self.application()
            .resolver_resolve_memory_cached(
                target,
                quality,
                allow_failover,
                now,
                threshold,
                &self.stream_cache,
                self.cache_ttl_seconds,
            )
            .await
    }

    /// Builds the shared application over the configured providers.
    pub fn application(&self) -> Application {
        Application::new(
            self.qobuz.clone(),
            self.tidal.clone(),
            self.qobuz_auth.clone(),
            self.tidal_auth.clone(),
        )
    }

    /// Returns true when at least one provider is configured.
    pub const fn is_ready(&self) -> bool {
        self.qobuz.is_some() || self.tidal.is_some()
    }
}

/// Server startup/runtime error. Messages never contain credentials.
#[derive(Debug, Error)]
pub enum ServerError {
    /// Invalid configuration.
    #[error("server configuration error: {0}")]
    Config(String),
    /// Socket bind failure.
    #[error("could not bind server socket: {0}")]
    Bind(std::io::Error),
    /// Server failure.
    #[error("server failed: {0}")]
    Serve(std::io::Error),
}

/// API-key authentication failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiAuthError {
    /// No credential was supplied.
    Missing,
    /// The supplied credential did not match.
    Invalid,
}

/// Checks an API key against protected request headers.
///
/// If the server has no API key configured, protected routes are anonymous
/// (loopback/local mode or explicit anonymous opt-in). Comparison is
/// constant-time to avoid leaking key bytes through timing.
pub fn check_api_key(state: &AppState, headers: &HeaderMap) -> Result<(), ApiAuthError> {
    let Some(expected) = state.api_key.as_ref() else {
        return Ok(());
    };
    let provided = headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .map(str::to_owned)
        });
    match provided {
        None => Err(ApiAuthError::Missing),
        Some(provided)
            if constant_time_eq(provided.as_bytes(), expected.expose_secret().as_bytes()) =>
        {
            Ok(())
        }
        Some(_) => Err(ApiAuthError::Invalid),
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

async fn require_api_key(State(state): State<AppState>, request: Request, next: Next) -> Response {
    match check_api_key(&state, request.headers()) {
        Ok(()) => next.run(request).await,
        Err(error) => {
            let code = match error {
                ApiAuthError::Missing => "missing_api_key",
                ApiAuthError::Invalid => "invalid_api_key",
            };
            error_response(StatusCode::UNAUTHORIZED, code, "API key is required")
        }
    }
}

/// Builds the Axum router.
pub fn router(state: AppState) -> Router {
    let bitchord_protected = Router::new()
        .route("/search", get(bitchord_search))
        .route("/stream/{id}", get(bitchord_stream))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_bit_chord_auth,
        ));
    let protected = Router::new()
        .route("/api/v1/providers", get(providers))
        .route("/api/v1/search", get(search))
        .route("/api/v1/tracks/{provider}/{id}", get(track))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_api_key,
        ));
    Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/manifest.json", get(bitchord_manifest))
        .route("/mochy/manifest.json", get(mochy_manifest))
        .route("/mochy/search", get(mochy_search))
        .route("/mochy/stream/{id}", get(mochy_stream))
        .merge(bitchord_protected)
        .merge(protected)
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .with_state(state)
}

#[derive(Debug, Default, Deserialize)]
struct BitChordSearchQuery {
    q: Option<String>,
    quality: Option<String>,
    title: Option<String>,
    artist: Option<String>,
    atmos: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct BitChordStreamQuery {
    quality: Option<String>,
    atmos: Option<String>,
}

async fn bitchord_manifest(State(state): State<AppState>) -> Response {
    Json(state.bitchord_manifest.clone()).into_response()
}

async fn bitchord_search(
    State(state): State<AppState>,
    params: Result<Query<BitChordSearchQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(params)) = params else {
        return protocol_error_response(&ProtocolError::bad_request(
            "invalid_query",
            "the search query is not usable",
        ));
    };
    let params = BitChordSearchParams {
        q: params.q.unwrap_or_default(),
        quality: params.quality,
        title: params.title,
        artist: params.artist,
        atmos: params.atmos,
    };
    let request = match params.validate() {
        Ok(request) => request,
        Err(error) => return protocol_error_response(&error),
    };
    if state.application().resolver_providers().is_empty() {
        return protocol_error_response(&ProtocolError::service_unavailable(
            "provider_unavailable",
            "no provider is configured",
        ));
    }
    let report = match state
        .resolver_search(
            &request.query,
            request.quality,
            25,
            state.bitchord_match_threshold,
        )
        .await
    {
        Ok(report) => report,
        Err(error) => return protocol_error_response(&protocol_from_somov(&error)),
    };
    Json(BitChordSearchResponse::from_report(&report)).into_response()
}

async fn bitchord_stream(
    State(state): State<AppState>,
    Path(id): Path<String>,
    params: Result<Query<BitChordStreamQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(params)) = params else {
        return protocol_error_response(&ProtocolError::bad_request(
            "invalid_stream",
            "the stream request is not usable",
        ));
    };
    let request = match (BitChordStreamParams {
        id,
        quality: params.quality,
        atmos: params.atmos,
    })
    .validate()
    {
        Ok(request) => request,
        Err(error) => return protocol_error_response(&error),
    };
    let target = match state
        .resolve_target_by_id(
            request.target.provider().as_str(),
            request.target.track_id(),
            state.bitchord_match_threshold,
        )
        .await
    {
        Ok(target) => target,
        Err(error) => return protocol_error_response(&protocol_from_application(&error)),
    };
    let Ok(now) = state.clock.now() else {
        return protocol_error_response(&ProtocolError::service_unavailable(
            "clock_unavailable",
            "the runtime clock is unavailable",
        ));
    };
    let report = match state
        .resolver_resolve(
            &target,
            request.quality,
            true,
            now,
            state.bitchord_match_threshold,
        )
        .await
    {
        Ok(report) => report,
        Err(error) => return protocol_error_response(&protocol_from_somov(&error)),
    };
    match map_stream_response(&report, &request, now) {
        Ok(response) => Json(response).into_response(),
        Err(error) => protocol_error_response(&error),
    }
}

async fn require_bit_chord_auth(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let Some(auth) = state.bitchord_auth.as_ref() else {
        return next.run(request).await;
    };
    match auth.verify_headers(request.headers()).await {
        Ok(_) => next.run(request).await,
        Err(error) => {
            let status =
                StatusCode::from_u16(error.status_code()).unwrap_or(StatusCode::UNAUTHORIZED);
            let mut response = (status, Body::from(error.json_body())).into_response();
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            if status == StatusCode::UNAUTHORIZED
                && let Ok(value) = HeaderValue::from_str(&error.www_authenticate(AUTH_REALM))
            {
                response
                    .headers_mut()
                    .insert(header::WWW_AUTHENTICATE, value);
            }
            response
        }
    }
}

fn protocol_error_response(error: &ProtocolError) -> Response {
    let status =
        StatusCode::from_u16(error.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = (status, Json(error.error_body())).into_response();
    if let Some(value) = error.www_authenticate()
        && let Ok(value) = HeaderValue::from_str(&value)
    {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    if let Some(seconds) = error.retry_after_seconds()
        && let Ok(value) = HeaderValue::from_str(&seconds.to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn protocol_from_application(error: &ApplicationError) -> ProtocolError {
    if let ApplicationError::Provider(provider_error) = error {
        return ProtocolError::from(provider_error);
    }
    if error.code() == "provider_not_configured" {
        return ProtocolError::service_unavailable(
            "provider_unavailable",
            "the requested provider is not configured",
        );
    }
    let code = error.code();
    let message = error.message();
    match error.status_code() {
        400 => ProtocolError::bad_request(code, message),
        401 => ProtocolError::service_unavailable("provider_unavailable", message),
        403 => ProtocolError::forbidden(code, message),
        404 => ProtocolError::not_found(code, message),
        429 => ProtocolError::rate_limited(error.retry_after_seconds().unwrap_or(1)),
        502 => ProtocolError::bad_gateway(code, message),
        503 => ProtocolError::service_unavailable(code, message),
        _ => ProtocolError::internal(code, message),
    }
}

fn protocol_from_somov(error: &somov_core::SoMovError) -> ProtocolError {
    ProtocolError::from(error)
}
#[derive(Debug, Default, Deserialize)]
struct MochyStreamQuery {
    quality: Option<String>,
    atmos: Option<String>,
}

async fn mochy_manifest(State(state): State<AppState>) -> Response {
    if !state.mochy_enabled {
        return not_found().await;
    }
    Json(MochyManifest::somov(env!("CARGO_PKG_VERSION"))).into_response()
}

async fn mochy_search(
    State(state): State<AppState>,
    params: Result<Query<MochySearchParams>, QueryRejection>,
) -> Response {
    if !state.mochy_enabled {
        return not_found().await;
    }
    let Ok(Query(params)) = params else {
        return protocol_error_response(&ProtocolError::bad_request(
            "invalid_query",
            "the search query is not usable",
        ));
    };
    let request = match params.validate() {
        Ok(request) => request,
        Err(error) => return protocol_error_response(&error),
    };
    if state.application().resolver_providers().is_empty() {
        return protocol_error_response(&ProtocolError::service_unavailable(
            "provider_unavailable",
            "no provider is configured",
        ));
    }
    let report = match state
        .resolver_search(
            &request.query,
            request.quality,
            somov_protocols::mochy::MAX_SEARCH_ROWS,
            state.mochy_match_threshold,
        )
        .await
    {
        Ok(report) => report,
        Err(error) => return protocol_error_response(&protocol_from_somov(&error)),
    };
    Json(MochySearchResponse::from_report(&report)).into_response()
}

async fn mochy_stream(
    State(state): State<AppState>,
    Path(id): Path<String>,
    params: Result<Query<MochyStreamQuery>, QueryRejection>,
) -> Response {
    if !state.mochy_enabled {
        return not_found().await;
    }
    let Ok(Query(params)) = params else {
        return protocol_error_response(&ProtocolError::bad_request(
            "invalid_stream",
            "the stream request is not usable",
        ));
    };
    let request = match (MochyStreamParams {
        id,
        quality: params.quality,
        atmos: params.atmos,
    })
    .validate()
    {
        Ok(request) => request,
        Err(error) => return protocol_error_response(&error),
    };
    let target = match state
        .resolve_target_by_id(
            request.target.provider().as_str(),
            request.target.track_id(),
            state.mochy_match_threshold,
        )
        .await
    {
        Ok(target) => target,
        Err(error) => return protocol_error_response(&protocol_from_application(&error)),
    };
    let Ok(now) = state.clock.now() else {
        return protocol_error_response(&ProtocolError::service_unavailable(
            "clock_unavailable",
            "the runtime clock is unavailable",
        ));
    };
    let report = match state
        .resolver_resolve(
            &target,
            request.quality,
            true,
            now,
            state.mochy_match_threshold,
        )
        .await
    {
        Ok(report) => report,
        Err(error) => return protocol_error_response(&protocol_from_somov(&error)),
    };
    match map_mochy_stream(&report, &request, now) {
        Ok(response) => Json(response).into_response(),
        Err(error) => protocol_error_response(&error),
    }
}
async fn health() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({"status": "ok"})))
}

async fn ready(State(state): State<AppState>) -> Response {
    let view = state.application().ready_view();
    let status = if view.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let body = serde_json::to_value(&view).unwrap_or_else(|_| serde_json::json!({"ready": false}));
    (status, Json(body)).into_response()
}

async fn providers(State(state): State<AppState>) -> Response {
    match state.application().provider_views().await {
        Ok(views) => (
            StatusCode::OK,
            Json(serde_json::json!({"providers": views})),
        )
            .into_response(),
        Err(error) => application_error_response(&error),
    }
}

async fn search(
    State(state): State<AppState>,
    params: Result<Query<SearchParams>, QueryRejection>,
) -> Response {
    let Ok(Query(params)) = params else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "invalid_query",
            "the search query is invalid or missing q",
        );
    };
    match state.application().search(params).await {
        Ok(response) => (StatusCode::OK, Json(response)).into_response(),
        Err(error) => application_error_response(&error),
    }
}

async fn not_found() -> Response {
    error_response(StatusCode::NOT_FOUND, "not_found", "route not found")
}

async fn method_not_allowed() -> Response {
    error_response(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "GET is required",
    )
}

async fn track(
    State(state): State<AppState>,
    Path((provider, id)): Path<(String, String)>,
) -> Response {
    match state.application().track(&provider, &id).await {
        Ok(track) => (StatusCode::OK, Json(track)).into_response(),
        Err(error) => application_error_response(&error),
    }
}

fn application_error_response(error: &ApplicationError) -> Response {
    let status =
        StatusCode::from_u16(error.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut response = error_response(status, error.code(), &error.message());
    if let Some(seconds) = error.retry_after_seconds()
        && let Ok(value) = HeaderValue::from_str(&seconds.to_string())
    {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

fn error_response(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(serde_json::json!({"error": code, "message": message})),
    )
        .into_response()
}

/// Maps a provider error to the HTTP status shared by native and serverless
/// adapters.
#[must_use]
pub fn provider_error_status(error: &ProviderError) -> StatusCode {
    StatusCode::from_u16(app_status(error)).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// Maximum time to drain in-flight requests during shutdown.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs the native server until Ctrl-C or SIGTERM.
pub async fn run(config: ServerConfig, state: AppState) -> Result<(), ServerError> {
    let listener = TcpListener::bind(config.bind)
        .await
        .map_err(ServerError::Bind)?;
    info!(address = %config.bind, "SoMov server listening");
    let server = axum::serve(listener, router(state)).with_graceful_shutdown(shutdown_signal());
    if let Ok(result) = tokio::time::timeout(SHUTDOWN_TIMEOUT, server).await {
        result.map_err(ServerError::Serve)
    } else {
        tracing::warn!("graceful shutdown timed out; closing remaining connections");
        Ok(())
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    info!("shutdown signal received");
}

/// Minimal helper for tests and embedders that need to construct a Qobuz
/// provider without reading process-global environment variables.
pub async fn qobuz_provider_for(
    config: QobuzAuthConfig,
    provider_config: QobuzProviderConfig,
    transport: SharedHttpTransport,
    clock: SharedClock,
) -> Result<(Arc<QobuzProvider>, Arc<QobuzAuthManager>), ServerError> {
    let auth = Arc::new(
        QobuzAuthManager::new(
            config,
            Arc::new(MemoryTokenStore::new()),
            Arc::clone(&transport),
            Arc::clone(&clock),
        )
        .await
        .map_err(|error| ServerError::Config(format!("Qobuz auth: {error}")))?,
    );
    let provider = QobuzProvider::new(Arc::clone(&auth), provider_config, transport, clock)
        .map_err(|error| ServerError::Config(format!("Qobuz provider: {error}")))?;
    Ok((Arc::new(provider), auth))
}

/// Minimal helper for constructing a Tidal provider with a supplied token store.
pub async fn tidal_provider_for(
    config: TidalAuthConfig,
    store: SharedTokenStore,
    provider_config: TidalProviderConfig,
    transport: SharedHttpTransport,
    clock: SharedClock,
) -> Result<(Arc<TidalProvider>, Arc<TidalAuthManager>), ServerError> {
    let auth = Arc::new(
        TidalAuthManager::new(config, store, Arc::clone(&transport), Arc::clone(&clock))
            .await
            .map_err(|error| ServerError::Config(format!("Tidal auth: {error}")))?,
    );
    let provider = TidalProvider::new(Arc::clone(&auth), provider_config, transport)
        .map_err(|error| ServerError::Config(format!("Tidal provider: {error}")))?;
    Ok((Arc::new(provider), auth))
}

/// Exposes the track metadata view for host adapters that need Tidal catalogue
/// quality metadata without playback.
pub type TidalTrackView = TidalCatalogueTrack;

/// Optional helper to build a response body for tests.
#[doc(hidden)]
pub fn empty_body() -> Body {
    Body::empty()
}

// Keep the SecretString import used by downstream helpers without exposing it.
#[allow(dead_code)]
fn _secret_marker(_: &SecretString) {}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use secrecy::SecretString;
    use serde_json::json;
    use somov_auth::{QobuzAuthConfig, QobuzAuthManager};
    use somov_core::{ClockError, ManualClock};
    use somov_providers::{QobuzProvider, QobuzProviderConfig};
    use tower::ServiceExt;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    async fn qobuz_state(server: &MockServer) -> AppState {
        let clock: SharedClock = Arc::new(ManualClock::new(1_700_000_000));
        qobuz_state_with_clock(server, clock).await
    }

    async fn qobuz_state_with_clock(server: &MockServer, clock: SharedClock) -> AppState {
        let mut config = QobuzAuthConfig::new(
            "app-id",
            SecretString::from("app-secret".to_owned()),
            Some("user-1".to_owned()),
            Some(SecretString::from("token".to_owned())),
        );
        config.base_url = server.uri();
        config.request_timeout = Duration::from_secs(5);
        let transport = native_transport().expect("transport");
        let auth = Arc::new(
            QobuzAuthManager::new(
                config,
                Arc::new(MemoryTokenStore::new()),
                Arc::clone(&transport),
                Arc::clone(&clock),
            )
            .await
            .expect("auth"),
        );
        let provider = Arc::new(
            QobuzProvider::new(
                Arc::clone(&auth),
                QobuzProviderConfig {
                    allow_experimental: true,
                    ..QobuzProviderConfig::default()
                },
                transport,
                Arc::clone(&clock),
            )
            .expect("provider"),
        );
        AppState {
            qobuz: Some(provider),
            tidal: None,
            qobuz_auth: Some(auth),
            tidal_auth: None,
            api_key: None,
            clock,
            bitchord_manifest: Manifest::somov("test", false, false, false),
            bitchord_auth: None,
            bitchord_match_threshold: 0.95,
            mochy_enabled: true,
            mochy_match_threshold: 0.95,
            cache: None,
            stream_cache: Arc::new(StreamCache::new(256)),
            cache_ttl_seconds: 300,
        }
    }

    async fn body_json(response: axum::response::Response) -> serde_json::Value {
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        serde_json::from_slice(&bytes).expect("json")
    }

    #[tokio::test]
    async fn unknown_route_is_json_404() {
        let app = router(AppState::empty());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/missing")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = body_json(response).await;
        assert_eq!(body["error"], "not_found");
    }

    #[tokio::test]
    async fn unsupported_method_is_json_405() {
        let app = router(AppState::empty());
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/health")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        let body = body_json(response).await;
        assert_eq!(body["error"], "method_not_allowed");
    }

    #[tokio::test]
    async fn missing_search_q_is_json_400() {
        let app = router(AppState::empty());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/search")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = body_json(response).await;
        assert_eq!(body["error"], "invalid_query");
    }

    #[test]
    fn bit_chord_provider_error_mapping_preserves_status_and_code() {
        let auth =
            protocol_from_application(&ApplicationError::Provider(ProviderError::AuthRequired {
                provider: somov_core::ProviderId::Qobuz,
            }));
        assert_eq!(auth.status_code(), 503);
        assert_eq!(auth.code(), "provider_unavailable");

        let missing = protocol_from_application(&ApplicationError::NotFound {
            code: "provider_not_configured",
            message: "qobuz is not configured".to_owned(),
        });
        assert_eq!(missing.status_code(), 503);
        assert_eq!(missing.code(), "provider_unavailable");

        let entitlement = protocol_from_application(&ApplicationError::Provider(
            ProviderError::EntitlementRequired {
                provider: somov_core::ProviderId::Qobuz,
                detail: "subscription required".to_owned(),
            },
        ));
        assert_eq!(entitlement.status_code(), 403);
        assert_eq!(entitlement.code(), "unsupported_playback");
    }

    #[test]
    fn bit_chord_config_rejects_typos_and_invalid_thresholds() {
        assert_eq!(parse_strict_bool("true"), Some(true));
        assert_eq!(parse_strict_bool("OFF"), Some(false));
        assert_eq!(parse_strict_bool("treu"), None);
        assert_eq!(parse_match_threshold(None).expect("default"), 0.95);
        assert_eq!(
            parse_match_threshold(Some("0.90")).expect("threshold"),
            0.90
        );
        assert!(parse_match_threshold(Some("nan")).is_err());
        assert!(parse_match_threshold(Some("1.1")).is_err());
        assert!(parse_match_threshold(Some("nope")).is_err());
    }
    #[tokio::test]
    async fn mochy_manifest_is_public_opt_in_and_contract_complete() {
        let mut state = AppState::empty();
        let disabled = router(state.clone());
        let response = disabled
            .oneshot(
                Request::builder()
                    .uri("/mochy/manifest.json")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        state.mochy_enabled = true;
        let app = router(state);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/mochy/manifest.json")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["id"], "somov");
        assert_eq!(body["resources"], json!(["search", "stream"]));
        assert_eq!(body["settings"][0]["key"], "quality");
        assert!(body.get("bitchordAuth").is_none());
        assert!(body.get("api_key").is_none());
    }

    #[tokio::test]
    async fn cached_metadata_and_stream_cache_avoid_duplicate_provider_calls() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/get"))
            .and(query_param("track_id", "42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 42,
                "title": "Worker Track",
                "version": "",
                "performer": { "name": "Worker Artist" },
                "album": { "title": "Worker Album" },
                "duration": 180,
                "isrc": "USABC2600042",
                "streamable": true
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "bitrate": 320_000,
                "restrictions": []
            })))
            .mount(&server)
            .await;
        let mut state = qobuz_state(&server).await;
        state.cache = Some(Arc::new(ProviderCache::new(
            Arc::new(MemoryCacheBackend::new(
                CacheLimits::default(),
                Arc::clone(&state.clock),
            )),
            300,
            8,
            512 * 1024,
        )));
        let app = router(state);

        for _ in 0..2 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/mochy/stream/qobuz:42?quality=high")
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("stream");
            assert_eq!(response.status(), StatusCode::OK);
        }
        let requests = server.received_requests().await.expect("requests");
        let metadata = requests
            .iter()
            .filter(|request| request.url.path() == "/track/get")
            .count();
        let stream_urls = requests
            .iter()
            .filter(|request| request.url.path() == "/track/getFileUrl")
            .count();
        assert_eq!(metadata, 1, "metadata-by-ID should use the provider cache");
        assert_eq!(
            stream_urls, 1,
            "second stream resolution should use the memory stream cache"
        );
    }
    #[tokio::test]
    async fn file_cache_persists_provider_rows_across_runtime_restart() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tracks": {"items": [{
                    "id": 42,
                    "title": "Worker Track",
                    "version": "",
                    "performer": { "name": "Worker Artist" },
                    "album": { "title": "Worker Album" },
                    "duration": 180,
                    "isrc": "USABC2600042",
                    "streamable": true
                }]}
            })))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let mut first_state = qobuz_state(&server).await;
        let backend = Arc::new(
            FileCacheBackend::open(
                dir.path(),
                CacheLimits::default(),
                Arc::clone(&first_state.clock),
            )
            .await
            .expect("file cache"),
        );
        first_state.cache = Some(Arc::new(ProviderCache::new(backend, 300, 8, 512 * 1024)));
        let first_router = router(first_state);
        let response = first_router
            .oneshot(
                Request::builder()
                    .uri("/mochy/search?q=Worker&title=Worker%20Track&artist=Worker%20Artist&quality=lossless")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("search");
        assert_eq!(response.status(), StatusCode::OK);

        let mut second_state = qobuz_state(&server).await;
        let backend = Arc::new(
            FileCacheBackend::open(
                dir.path(),
                CacheLimits::default(),
                Arc::clone(&second_state.clock),
            )
            .await
            .expect("reopened file cache"),
        );
        second_state.cache = Some(Arc::new(ProviderCache::new(backend, 300, 8, 512 * 1024)));
        let second_router = router(second_state);
        let response = second_router
            .oneshot(
                Request::builder()
                    .uri("/mochy/search?q=Worker&title=Worker%20Track&artist=Worker%20Artist&quality=lossless")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("cached search");
        assert_eq!(response.status(), StatusCode::OK);

        let searches = server
            .received_requests()
            .await
            .expect("requests")
            .into_iter()
            .filter(|request| request.url.path() == "/track/search")
            .count();
        assert_eq!(
            searches, 1,
            "provider rows must persist across cache reopen"
        );
    }
    #[tokio::test]
    async fn mochy_search_uses_persistent_provider_rows_and_rematches_on_hit() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tracks": {"items": [{
                    "id": 42,
                    "title": "Worker Track",
                    "version": "",
                    "performer": { "name": "Worker Artist" },
                    "album": { "title": "Worker Album" },
                    "duration": 180,
                    "isrc": "USABC2600042",
                    "streamable": true
                }]}
            })))
            .mount(&server)
            .await;
        let mut state = qobuz_state(&server).await;
        state.cache = Some(Arc::new(ProviderCache::new(
            Arc::new(MemoryCacheBackend::new(
                CacheLimits::default(),
                Arc::clone(&state.clock),
            )),
            300,
            8,
            512 * 1024,
        )));
        let app = router(state);

        for _ in 0..2 {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/mochy/search?q=Worker&title=Worker%20Track&artist=Worker%20Artist&quality=lossless")
                        .body(Body::empty())
                        .expect("request"),
                )
                .await
                .expect("search");
            assert_eq!(response.status(), StatusCode::OK);
        }
        let searches = server
            .received_requests()
            .await
            .expect("requests")
            .into_iter()
            .filter(|request| request.url.path() == "/track/search")
            .count();
        assert_eq!(
            searches, 1,
            "second search should be a provider-row cache hit"
        );
    }
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn mochy_search_and_stream_use_the_shared_resolver_without_bit_chord_auth() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tracks": {
                    "items": [{
                        "id": 42,
                        "title": "Worker Track",
                        "version": "",
                        "performer": { "name": "Worker Artist" },
                        "album": { "title": "Worker Album" },
                        "duration": 180,
                        "isrc": "USABC2600042",
                        "streamable": true
                    }]
                }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/get"))
            .and(query_param("track_id", "42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 42,
                "title": "Worker Track",
                "version": "",
                "performer": { "name": "Worker Artist" },
                "album": { "title": "Worker Album" },
                "duration": 180,
                "isrc": "USABC2600042",
                "streamable": true
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "bitrate": 320_000,
                "restrictions": []
            })))
            .mount(&server)
            .await;
        let state = qobuz_state(&server).await;
        let app = router(state);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(
                        "/mochy/search?q=Worker&title=Worker%20Track&artist=Worker%20Artist&quality=lossless",
                    )
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("search");
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["tracks"][0]["id"], "qobuz:42");
        assert_eq!(body["tracks"][0]["duration"], 180.0);
        assert!(body["tracks"][0]["streamURL"].is_null());

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/mochy/stream/qobuz:42?quality=high")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("stream");
        let status = response.status();
        let body = body_json(response).await;
        assert_eq!(status, StatusCode::OK, "body={body}");
        assert_eq!(body["format"], "mp3");
        assert_eq!(body["codec"], "mp3");
        assert_eq!(body["sampleRate"], 44100);
        assert_eq!(body["bitDepth"], 16);
        assert_eq!(body["encrypted"], false);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/mochy/stream/qobuz:42?quality=high")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("cached stream");
        assert_eq!(response.status(), StatusCode::OK);
        let stream_urls = server
            .received_requests()
            .await
            .expect("requests")
            .into_iter()
            .filter(|request| request.url.path() == "/track/getFileUrl")
            .count();
        assert_eq!(
            stream_urls, 1,
            "stream cache must work even without provider cache"
        );
    }
    #[tokio::test]
    async fn bit_chord_manifest_is_public_and_contract_complete() {
        let app = router(AppState::empty());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/manifest.json")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["id"], "app.somov");
        assert_eq!(body["resources"], json!(["search", "stream", "settings"]));
        assert_eq!(body["bitchordAuth"], false);
        assert_eq!(body["settings"][0]["type"], "select");
        assert!(body["settings"][0].get("kind").is_none());
        assert!(body.get("api_key").is_none());

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/manifest.json")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn bit_chord_search_and_stream_validate_without_auth_when_disabled() {
        let app = router(AppState::empty());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/search")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(body_json(response).await["code"], "invalid_query");

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/search?q=test")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body_json(response).await["code"], "provider_unavailable");

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/stream/qobuz")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/stream/qobuz:123")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn bit_chord_auth_protects_only_enabled_bitchord_routes() {
        let config =
            BitChordAuthConfig::new(DEFAULT_BITCHORD_ISSUER, "example.test").expect("auth config");
        let verifier = BitChordAuthVerifier::new(
            config,
            native_transport().expect("transport"),
            Arc::new(ManualClock::new(1_700_000_000)),
        )
        .expect("verifier");
        let mut state = AppState::empty();
        state.bitchord_manifest = Manifest::somov("test", true, false, false);
        state.bitchord_auth = Some(Arc::new(verifier));
        state.mochy_enabled = true;
        let app = router(state);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/manifest.json")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_json(response).await["bitchordAuth"], true);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/search?q=test")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(
            response
                .headers()
                .get(header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.contains("error=\"missing\""))
        );
        let body = body_json(response).await;
        assert_eq!(body["error"], "bitchord_auth");
        assert_eq!(body["code"], "missing");

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/stream/qobuz:123")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/mochy/manifest.json")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/providers")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
    }
    #[tokio::test]
    async fn health_returns_ok() {
        let app = router(AppState::empty());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["status"], "ok");
    }

    #[tokio::test]
    async fn ready_is_503_without_providers() {
        let app = router(AppState::empty());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = body_json(response).await;
        assert_eq!(body["ready"], false);
    }

    #[tokio::test]
    async fn ready_and_provider_status_with_configured_qobuz() {
        let server = MockServer::start().await;
        let app = router(qobuz_state(&server).await);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/ready")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/providers")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        let providers = body["providers"].as_array().expect("providers");
        let qobuz = providers
            .iter()
            .find(|provider| provider["id"] == "qobuz")
            .expect("qobuz");
        assert_eq!(qobuz["configured"], true);
        assert_eq!(qobuz["capabilities"]["search"], "experimental");
        assert_eq!(qobuz["capabilities"]["full_playback"], "experimental");
    }

    #[tokio::test]
    async fn provider_status_clock_failure_is_503() {
        let server = MockServer::start().await;
        let manual = Arc::new(ManualClock::new(1_700_000_000));
        let clock: SharedClock = Arc::clone(&manual) as SharedClock;
        let app = router(qobuz_state_with_clock(&server, clock).await);
        manual.fail_with(ClockError::Unavailable);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/providers")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn bit_chord_search_and_stream_use_the_shared_resolver() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tracks": {
                    "items": [{
                        "id": 123,
                        "title": "Midnight Signal",
                        "version": "",
                        "performer": { "name": "Example Artist" },
                        "album": { "title": "Night Drive" },
                        "duration": 242,
                        "isrc": "USABC2600001",
                        "streamable": true
                    }]
                }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/get"))
            .and(query_param("track_id", "123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 123,
                "title": "Midnight Signal",
                "version": "",
                "performer": { "name": "Example Artist" },
                "album": { "title": "Night Drive" },
                "duration": 242,
                "isrc": "USABC2600001",
                "streamable": true
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("track_id", "123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.flac",
                "format_id": 27,
                "mime_type": "audio/flac",
                "bit_depth": 24,
                "sampling_rate": 96,
                "restrictions": []
            })))
            .mount(&server)
            .await;
        let app = router(qobuz_state(&server).await);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(
                        "/search?q=Midnight%20Signal&title=Midnight%20Signal&artist=Example%20Artist&quality=best",
                    )
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("search");
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["tracks"][0]["id"], "qobuz:123");
        assert_eq!(body["tracks"][0]["title"], "Midnight Signal");
        assert_eq!(body["tracks"][0]["duration"], 242.0);
        assert!(body["tracks"][0]["streamURL"].is_null());

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/stream/qobuz:123?quality=best")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("stream");
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["url"], "https://cdn.qobuz.com/track.flac");
        assert_eq!(body["format"], "flac");
        assert_eq!(body["codec"], "flac");
        assert_eq!(body["container"], "flac");
        assert_eq!(body["manifest"], "none");
        assert_eq!(body["encrypted"], false);
        assert_eq!(body["sampleRate"], 96000);
        assert_eq!(body["bitDepth"], 24);
    }
    #[tokio::test]
    async fn search_returns_qobuz_tracks() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tracks": {
                    "items": [{
                        "id": 123,
                        "title": "Midnight Signal",
                        "version": "",
                        "performer": { "name": "Example Artist" },
                        "album": { "title": "Night Drive" },
                        "duration": 242,
                        "isrc": "USABC2600001",
                        "streamable": true
                    }]
                }
            })))
            .mount(&server)
            .await;
        let app = router(qobuz_state(&server).await);

        let response = app
            .oneshot(
                Request::builder()
                    .uri(
                        "/api/v1/search?q=Midnight%20Signal&artist=Example%20Artist&provider=qobuz",
                    )
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["provider"], "qobuz");
        assert_eq!(body["tracks"][0]["title"], "Midnight Signal");
        assert_eq!(body["tracks"][0]["artist"], "Example Artist");
    }

    #[tokio::test]
    async fn track_returns_qobuz_metadata() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/get"))
            .and(query_param("track_id", "123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 123,
                "title": "Midnight Signal",
                "version": "",
                "performer": { "name": "Example Artist" },
                "album": { "title": "Night Drive" },
                "duration": 242,
                "isrc": "USABC2600001",
                "streamable": true
            })))
            .mount(&server)
            .await;
        let app = router(qobuz_state(&server).await);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/tracks/qobuz/123")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["provider"], "qobuz");
        assert_eq!(body["provider_track_id"], "123");
        assert_eq!(body["title"], "Midnight Signal");
        assert_eq!(body["artist"], "Example Artist");
    }

    #[tokio::test]
    async fn missing_provider_is_503() {
        let app = router(AppState::empty());
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/search?q=Midnight%20Signal")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn provider_error_mapping_keeps_auth_distinct() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/login"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let app = router(qobuz_state(&server).await);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/search?q=Midnight%20Signal&provider=qobuz")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn protected_routes_require_api_key() {
        let server = MockServer::start().await;
        let mut state = qobuz_state(&server).await;
        state.api_key = Some(Arc::new(SecretString::from("secret-key".to_owned())));
        let app = router(state);

        let unauthorized = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/providers")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let wrong = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/providers")
                    .header("x-api-key", "wrong")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);

        let authorized = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/providers")
                    .header("x-api-key", "secret-key")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(authorized.status(), StatusCode::OK);

        let health = app
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(health.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn bearer_api_key_is_accepted() {
        let server = MockServer::start().await;
        let mut state = qobuz_state(&server).await;
        state.api_key = Some(Arc::new(SecretString::from("secret-key".to_owned())));
        let app = router(state);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/providers")
                    .header("authorization", "Bearer secret-key")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(response.status(), StatusCode::OK);
    }
}
