//! BitChord host authentication verifier (M5.2).
//!
//! BitChord sends `X-BitChord-Token` (compact EdDSA/Ed25519 JWT) and
//! `X-BitChord-Proof` (a host-bound ECDSA P-256 device proof) to `/search` and
//! `/stream`. This module implements the verifier only; HTTP routing,
//! configuration, and response mapping stay in the host server.
//!
//! The verifier:
//!
//! - validates `alg=EdDSA`, issuer, audience `bitchord-addons`, `exp` with a
//!   60-second skew, and rejects future `iat`;
//! - binds the token to an EC P-256 key from the `cnf.jwk` claim;
//! - verifies the proof over the canonical host/timestamp/token-hash message;
//! - fetches `{issuer}/.well-known/jwks.json` over HTTPS through the injected
//!   `somov-http` transport (or an injected [`JwksFetcher`] in tests);
//! - caches the key set for one hour and throttles unknown-`kid` refreshes to
//!   one attempt per five minutes;
//! - fails closed when the clock, transport, or key set is unavailable.
//!
//! Tokens, proofs, and key material are never printed by `Debug`, `Display`,
//! error descriptions, or the provided challenge/JSON helpers. The JWKS URL is
//! derived only from the configured issuer; request headers never select a key
//! URL or a canonical host.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use ed25519_dalek::{Signature as Ed25519Signature, VerifyingKey as Ed25519VerifyingKey};
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature as P256Signature, VerifyingKey as P256VerifyingKey};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use thiserror::Error;

use somov_core::{Clock, SharedClock, UnixTimestamp};
use somov_http::{
    HeaderMap, HeaderName, HttpRequest, HttpTransportError, SharedHttpTransport, StatusCode, Url,
    header,
};

/// Audience that the BitChord host must present.
pub const BITCHORD_AUDIENCE: &str = "bitchord-addons";
/// Default issuer from the audited BitChord 1.10.1 contract.
pub const DEFAULT_BITCHORD_ISSUER: &str = "https://bitchord-auth.kushagrasingh.in";
/// Header carrying the compact JWT.
pub const TOKEN_HEADER: &str = "x-bitchord-token";
/// Header carrying the v1 device proof.
pub const PROOF_HEADER: &str = "x-bitchord-proof";
/// Accepted clock skew for the JWT `exp` claim.
pub const JWT_CLOCK_SKEW_SECONDS: i64 = 60;
/// Maximum accepted age of a device proof.
pub const PROOF_MAX_AGE_MILLIS: i64 = 120_000;
/// Maximum accepted future offset of a device proof timestamp.
pub const PROOF_MAX_FUTURE_MILLIS: i64 = 5_000;
/// How long a fetched JWKS key set stays fresh.
pub const JWKS_CACHE_TTL_SECONDS: i64 = 3_600;
/// Minimum interval between unknown-`kid` JWKS refreshes.
pub const JWKS_REFRESH_THROTTLE_SECONDS: i64 = 300;
/// Timeout for one JWKS request.
pub const JWKS_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum accepted JWKS response body size.
pub const JWKS_MAX_BODY_BYTES: usize = 256 * 1024;
/// Maximum number of keys accepted in one JWKS document.
pub const MAX_JWKS_KEYS: usize = 32;
/// Maximum accepted compact JWT size.
pub const MAX_JWT_BYTES: usize = 16 * 1024;
/// Maximum accepted `kid` length.
pub const MAX_KID_BYTES: usize = 256;

const JWT_ALGORITHM: &str = "EdDSA";
const PROOF_VERSION: &str = "v1";
const PROOF_MESSAGE_PREFIX: &str = "bitchord-addon-proof/v1";
const PROOF_SIGNATURE_BYTES: usize = 64;
const PROOF_SIGNATURE_TEXT_BYTES: usize = 86;
const MAX_PROOF_BYTES: usize = 512;
const TOKEN_HEADER_NAME: HeaderName = HeaderName::from_static(TOKEN_HEADER);
const PROOF_HEADER_NAME: HeaderName = HeaderName::from_static(PROOF_HEADER);
const ERROR_KIND: &str = "bitchord_auth";

/// Configuration for BitChord host authentication.
///
/// `new` normalizes the host to lowercase `host[:port]` and trims trailing
/// slashes from the issuer. The canonical proof host comes from this value
/// only; a request `Host` or forwarding header is never consulted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitChordAuthConfig {
    /// Expected JWT `iss` and the base of the JWKS URL.
    pub issuer: String,
    /// Expected JWT audience. Defaults to [`BITCHORD_AUDIENCE`].
    pub audience: String,
    /// Normalized lowercase host (optionally with port) used by the proof.
    pub host: String,
    /// Accepted clock skew for `exp`, in seconds.
    pub clock_skew_seconds: i64,
    /// Maximum accepted proof age, in milliseconds.
    pub proof_max_age_millis: i64,
    /// Maximum accepted proof timestamp future offset, in milliseconds.
    pub proof_max_future_millis: i64,
    /// JWKS cache freshness window, in seconds.
    pub jwks_cache_ttl_seconds: i64,
    /// Minimum interval between unknown-`kid` refreshes, in seconds.
    pub jwks_refresh_throttle_seconds: i64,
}

impl BitChordAuthConfig {
    /// Creates a configuration with the M5 defaults.
    pub fn new(
        issuer: impl Into<String>,
        host: impl Into<String>,
    ) -> Result<Self, BitChordAuthConfigError> {
        let issuer = issuer.into();
        let host = normalize_host(&host.into())?;
        let config = Self {
            issuer: issuer.trim().trim_end_matches('/').to_owned(),
            audience: BITCHORD_AUDIENCE.to_owned(),
            host,
            clock_skew_seconds: JWT_CLOCK_SKEW_SECONDS,
            proof_max_age_millis: PROOF_MAX_AGE_MILLIS,
            proof_max_future_millis: PROOF_MAX_FUTURE_MILLIS,
            jwks_cache_ttl_seconds: JWKS_CACHE_TTL_SECONDS,
            jwks_refresh_throttle_seconds: JWKS_REFRESH_THROTTLE_SECONDS,
        };
        config.validate()?;
        Ok(config)
    }

    /// Creates a configuration using [`DEFAULT_BITCHORD_ISSUER`].
    pub fn with_default_issuer(host: impl Into<String>) -> Result<Self, BitChordAuthConfigError> {
        Self::new(DEFAULT_BITCHORD_ISSUER, host)
    }

    /// Validates all configuration fields.
    ///
    /// Call this after mutating public fields and before constructing a
    /// verifier; the verifier also validates independently.
    pub fn validate(&self) -> Result<(), BitChordAuthConfigError> {
        validate_issuer(&self.issuer)?;
        validate_audience(&self.audience)?;
        if normalize_host(&self.host)? != self.host {
            return Err(BitChordAuthConfigError::InvalidHost);
        }
        if self.clock_skew_seconds < 0
            || self.proof_max_age_millis <= 0
            || self.proof_max_future_millis <= 0
            || self.jwks_cache_ttl_seconds <= 0
            || self.jwks_refresh_throttle_seconds < 0
        {
            return Err(BitChordAuthConfigError::InvalidPolicy);
        }
        Ok(())
    }

    /// Returns the validated JWKS URL derived from the configured issuer.
    pub fn jwks_url(&self) -> Result<Url, BitChordAuthConfigError> {
        validate_issuer(&self.issuer)?;
        Url::parse(&format!(
            "{}/.well-known/jwks.json",
            self.issuer.trim_end_matches('/')
        ))
        .map_err(|_| BitChordAuthConfigError::InvalidIssuer)
    }
}

/// Configuration failure. Details are static and contain no secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum BitChordAuthConfigError {
    /// The issuer is not an absolute HTTPS URL without credentials, query, or
    /// fragment.
    #[error("BitChord issuer must be an absolute HTTPS URL without credentials")]
    InvalidIssuer,
    /// The host is empty, contains a scheme/path, or is not normalized.
    #[error("BitChord host must be a normalized lowercase host[:port]")]
    InvalidHost,
    /// The audience is empty or contains unsafe characters.
    #[error("BitChord audience is invalid")]
    InvalidAudience,
    /// A timing policy value is outside its accepted range.
    #[error("BitChord auth policy values are invalid")]
    InvalidPolicy,
}

/// Normalizes a configured host to lowercase `host[:port]`.
///
/// Schemes, paths, user information, whitespace, control characters, and
/// non-ASCII input are rejected. Bracketed IPv6 literals are accepted.
pub fn normalize_host(value: &str) -> Result<String, BitChordAuthConfigError> {
    let value = value.trim();
    if value.is_empty() || !value.is_ascii() {
        return Err(BitChordAuthConfigError::InvalidHost);
    }
    if value.bytes().any(|byte| {
        byte.is_ascii_whitespace()
            || byte.is_ascii_control()
            || matches!(byte, b'/' | b'\\' | b'?' | b'#' | b'@')
    }) {
        return Err(BitChordAuthConfigError::InvalidHost);
    }

    let normalized = value.to_ascii_lowercase();
    if let Some(rest) = normalized.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return Err(BitChordAuthConfigError::InvalidHost);
        };
        let address = &rest[..end];
        let suffix = &rest[end + 1..];
        if address.is_empty()
            || !address
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || matches!(byte, b':' | b'.'))
        {
            return Err(BitChordAuthConfigError::InvalidHost);
        }
        if suffix.is_empty() {
            return Ok(normalized);
        }
        let port = suffix
            .strip_prefix(':')
            .ok_or(BitChordAuthConfigError::InvalidHost)?;
        validate_port(port)?;
        return Ok(normalized);
    }

    let mut parts = normalized.split(':');
    let host = parts.next().unwrap_or_default();
    let port = parts.next();
    if host.is_empty()
        || parts.next().is_some()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    {
        return Err(BitChordAuthConfigError::InvalidHost);
    }
    if let Some(port) = port {
        validate_port(port)?;
    }
    Ok(normalized)
}

fn validate_port(port: &str) -> Result<(), BitChordAuthConfigError> {
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(BitChordAuthConfigError::InvalidHost);
    }
    let port = port
        .parse::<u16>()
        .map_err(|_| BitChordAuthConfigError::InvalidHost)?;
    if port == 0 {
        return Err(BitChordAuthConfigError::InvalidHost);
    }
    Ok(())
}

fn validate_issuer(issuer: &str) -> Result<Url, BitChordAuthConfigError> {
    let url = Url::parse(issuer).map_err(|_| BitChordAuthConfigError::InvalidIssuer)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(BitChordAuthConfigError::InvalidIssuer);
    }
    Ok(url)
}

fn validate_audience(audience: &str) -> Result<(), BitChordAuthConfigError> {
    if audience.is_empty()
        || audience.len() > 256
        || !audience.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'/' | b':' | b'+')
        })
    {
        return Err(BitChordAuthConfigError::InvalidAudience);
    }
    Ok(())
}

/// Authentication failure.
///
/// Each variant maps to the BitChord client code from `AUTHENTICATION.md` and
/// to a fixed sanitized description. Use [`Self::code`],
/// [`Self::description`], [`Self::status_code`], [`Self::www_authenticate`],
/// and [`Self::json_body`] to build the response. The variants never contain a
/// token, proof, key, URL, or upstream body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum BitChordAuthError {
    /// One or both authentication headers are absent or empty.
    #[error("BitChord authentication headers are missing")]
    Missing,
    /// The JWT is well formed but its `exp` claim is outside the skew window.
    #[error("BitChord token has expired")]
    Expired,
    /// The JWT is malformed, has an unknown key, or fails validation.
    #[error("BitChord token is invalid")]
    InvalidToken,
    /// The device proof is malformed, targets another host, or fails its
    /// signature check.
    #[error("BitChord device proof is invalid")]
    InvalidProof,
    /// The device proof timestamp is older than the accepted window.
    #[error("BitChord device proof is stale")]
    StaleProof,
    /// The clock, transport, or JWKS key set is unavailable.
    #[error("BitChord key service is unavailable")]
    Unavailable,
}

impl BitChordAuthError {
    /// Returns the BitChord client error code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Expired => "expired",
            Self::InvalidToken => "invalid_token",
            Self::InvalidProof => "invalid_proof",
            Self::StaleProof => "stale_proof",
            Self::Unavailable => "unavailable",
        }
    }

    /// Returns the stable description used in the challenge and JSON body.
    pub const fn description(self) -> &'static str {
        match self {
            Self::Missing => "BitChord authentication headers are missing",
            Self::Expired => "BitChord token has expired",
            Self::InvalidToken => "BitChord token is invalid",
            Self::InvalidProof => "BitChord device proof is invalid",
            Self::StaleProof => "BitChord device proof is stale",
            Self::Unavailable => "BitChord key service is unavailable",
        }
    }

    /// Returns the HTTP status recommended for this failure.
    ///
    /// `unavailable` maps to 503; every client authentication failure maps to
    /// 401.
    pub const fn status_code(self) -> u16 {
        match self {
            Self::Unavailable => 503,
            Self::Missing
            | Self::Expired
            | Self::InvalidToken
            | Self::InvalidProof
            | Self::StaleProof => 401,
        }
    }

    /// Builds the `WWW-Authenticate` challenge value.
    ///
    /// `realm` must be a header-safe value; use the configured audience. The
    /// code and description are fixed ASCII strings without quotes.
    pub fn www_authenticate(self, realm: &str) -> String {
        format!(
            "BitChord realm=\"{realm}\", error=\"{}\", error_description=\"{}\"",
            self.code(),
            self.description()
        )
    }

    /// Builds the sanitized JSON error body.
    pub fn json_body(self) -> String {
        format!(
            "{{\"error\":\"{ERROR_KIND}\",\"code\":\"{}\",\"message\":\"{}\"}}",
            self.code(),
            self.description()
        )
    }
}

/// Identity and expiry data from a verified BitChord request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BitChordAuthContext {
    /// JWT `iat` converted to a Unix timestamp.
    pub issued_at: UnixTimestamp,
    /// JWT `exp` converted to a Unix timestamp.
    pub expires_at: UnixTimestamp,
    /// JWT `sub`, when present.
    pub subject: Option<String>,
}

/// Injectable JWKS source.
///
/// Native hosts use [`HttpJwksFetcher`], which delegates to the injected
/// `somov-http` transport. Tests inject synthetic key sets without network I/O
/// or OS randomness.
#[async_trait]
pub trait JwksFetcher: Send + Sync {
    /// Fetches the raw JWKS document.
    async fn fetch(&self, jwks_url: &Url) -> Result<Vec<u8>, JwksFetchError>;
}

/// Sanitized JWKS fetch failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum JwksFetchError {
    /// The endpoint failed, returned a non-200 status, or was unreachable.
    #[error("BitChord JWKS endpoint is unavailable")]
    Unavailable,
    /// The URL was not a usable HTTPS URL.
    #[error("BitChord JWKS URL is invalid")]
    InvalidUrl,
    /// The response body exceeded [`JWKS_MAX_BODY_BYTES`].
    #[error("BitChord JWKS response exceeded the size limit")]
    ResponseTooLarge,
}

/// HTTPS JWKS fetcher backed by the injected portable transport.
pub struct HttpJwksFetcher {
    transport: SharedHttpTransport,
}

impl HttpJwksFetcher {
    /// Creates a fetcher over an injected transport.
    pub fn new(transport: SharedHttpTransport) -> Self {
        Self { transport }
    }
}

#[async_trait]
impl JwksFetcher for HttpJwksFetcher {
    async fn fetch(&self, jwks_url: &Url) -> Result<Vec<u8>, JwksFetchError> {
        if jwks_url.scheme() != "https" || jwks_url.host_str().is_none() {
            return Err(JwksFetchError::InvalidUrl);
        }
        let request = HttpRequest::get(jwks_url.clone())
            .with_timeout(JWKS_REQUEST_TIMEOUT)
            .with_max_response_body_bytes(JWKS_MAX_BODY_BYTES)
            .with_error_body_prefix_bytes(0)
            .try_header(header::ACCEPT, "application/json")
            .map_err(|_| JwksFetchError::Unavailable)?;
        let response = self.transport.execute(request).await.map_err(|error| {
            if error == HttpTransportError::ResponseTooLarge {
                JwksFetchError::ResponseTooLarge
            } else {
                JwksFetchError::Unavailable
            }
        })?;
        if response.status != StatusCode::OK {
            return Err(JwksFetchError::Unavailable);
        }
        if response.truncated || response.body.len() > JWKS_MAX_BODY_BYTES {
            return Err(JwksFetchError::ResponseTooLarge);
        }
        Ok(response.body)
    }
}

/// BitChord host authentication verifier.
///
/// Construct once at server startup with the configured issuer, host, shared
/// clock, and transport; call [`Self::verify_headers`] (or [`Self::verify`])
/// for each protected request.
pub struct BitChordAuthVerifier {
    config: BitChordAuthConfig,
    jwks_url: Url,
    clock: SharedClock,
    fetcher: Arc<dyn JwksFetcher>,
    cache: JwksCache,
}

impl fmt::Debug for BitChordAuthVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BitChordAuthVerifier")
            .field("issuer", &self.config.issuer)
            .field("audience", &self.config.audience)
            .field("host", &self.config.host)
            .finish_non_exhaustive()
    }
}

impl BitChordAuthVerifier {
    /// Creates a verifier with the HTTPS transport-backed JWKS fetcher.
    pub fn new(
        config: BitChordAuthConfig,
        transport: SharedHttpTransport,
        clock: SharedClock,
    ) -> Result<Self, BitChordAuthConfigError> {
        Self::with_fetcher(config, Arc::new(HttpJwksFetcher::new(transport)), clock)
    }

    /// Creates a verifier with an injected JWKS fetcher.
    pub fn with_fetcher(
        config: BitChordAuthConfig,
        fetcher: Arc<dyn JwksFetcher>,
        clock: SharedClock,
    ) -> Result<Self, BitChordAuthConfigError> {
        config.validate()?;
        let jwks_url = config.jwks_url()?;
        Ok(Self {
            cache: JwksCache::new(
                config.jwks_cache_ttl_seconds,
                config.jwks_refresh_throttle_seconds,
            ),
            config,
            jwks_url,
            clock,
            fetcher,
        })
    }

    /// Returns the validated configuration.
    pub fn config(&self) -> &BitChordAuthConfig {
        &self.config
    }

    /// Verifies the two authentication header values.
    ///
    /// An absent or empty value yields [`BitChordAuthError::Missing`]. The JWT
    /// is verified before the proof, and both must be present.
    pub async fn verify(
        &self,
        token: Option<&str>,
        proof: Option<&str>,
    ) -> Result<BitChordAuthContext, BitChordAuthError> {
        let token = token
            .filter(|value| !value.trim().is_empty())
            .ok_or(BitChordAuthError::Missing)?;
        let proof = proof
            .filter(|value| !value.trim().is_empty())
            .ok_or(BitChordAuthError::Missing)?;
        let verified = self.verify_token(token).await?;
        let now = self.now_seconds()?;
        self.verify_proof(proof, token, now, &verified.device_key)?;
        Ok(verified.context)
    }

    /// Verifies the authentication headers in a header map.
    ///
    /// Header values that are present but not valid UTF-8 fail with
    /// `invalid_token`/`invalid_proof` respectively.
    pub async fn verify_headers(
        &self,
        headers: &HeaderMap,
    ) -> Result<BitChordAuthContext, BitChordAuthError> {
        let token = optional_header(headers, TOKEN_HEADER_NAME, BitChordAuthError::InvalidToken)?;
        let proof = optional_header(headers, PROOF_HEADER_NAME, BitChordAuthError::InvalidProof)?;
        self.verify(token, proof).await
    }

    async fn verify_token(&self, token: &str) -> Result<VerifiedToken, BitChordAuthError> {
        if token.len() > MAX_JWT_BYTES {
            return Err(BitChordAuthError::InvalidToken);
        }
        let mut segments = token.split('.');
        let Some(header_segment) = segments.next() else {
            return Err(BitChordAuthError::InvalidToken);
        };
        let Some(payload_segment) = segments.next() else {
            return Err(BitChordAuthError::InvalidToken);
        };
        let Some(signature_segment) = segments.next() else {
            return Err(BitChordAuthError::InvalidToken);
        };
        if segments.next().is_some() {
            return Err(BitChordAuthError::InvalidToken);
        }

        let header_bytes =
            decode_base64url(header_segment).ok_or(BitChordAuthError::InvalidToken)?;
        let header: JwtHeader =
            serde_json::from_slice(&header_bytes).map_err(|_| BitChordAuthError::InvalidToken)?;
        if header.alg != JWT_ALGORITHM || header.kid.is_empty() || header.kid.len() > MAX_KID_BYTES
        {
            return Err(BitChordAuthError::InvalidToken);
        }

        let key = self
            .cache
            .key_for(
                &header.kid,
                self.clock.as_ref(),
                self.fetcher.as_ref(),
                &self.jwks_url,
            )
            .await?;

        let Some(signature_dot) = token.rfind('.') else {
            return Err(BitChordAuthError::InvalidToken);
        };
        let signing_input = &token[..signature_dot];
        let signature_bytes =
            decode_base64url(signature_segment).ok_or(BitChordAuthError::InvalidToken)?;
        if signature_bytes.len() != 64 {
            return Err(BitChordAuthError::InvalidToken);
        }
        let signature = Ed25519Signature::from_slice(&signature_bytes)
            .map_err(|_| BitChordAuthError::InvalidToken)?;
        key.verify_strict(signing_input.as_bytes(), &signature)
            .map_err(|_| BitChordAuthError::InvalidToken)?;

        let payload_bytes =
            decode_base64url(payload_segment).ok_or(BitChordAuthError::InvalidToken)?;
        let claims: JwtClaims =
            serde_json::from_slice(&payload_bytes).map_err(|_| BitChordAuthError::InvalidToken)?;
        let now = self.now_seconds()?;
        if claims.iss != self.config.issuer {
            return Err(BitChordAuthError::InvalidToken);
        }
        if !audience_contains(&claims.aud, &self.config.audience) {
            return Err(BitChordAuthError::InvalidToken);
        }
        let exp = claims.exp.as_i64().ok_or(BitChordAuthError::InvalidToken)?;
        let iat = claims.iat.as_i64().ok_or(BitChordAuthError::InvalidToken)?;
        if iat > now {
            return Err(BitChordAuthError::InvalidToken);
        }
        if now.saturating_sub(self.config.clock_skew_seconds) > exp {
            return Err(BitChordAuthError::Expired);
        }
        let device_key = parse_device_key(&claims.cnf.jwk)?;
        let issued_at = UnixTimestamp::new(iat).map_err(|_| BitChordAuthError::InvalidToken)?;
        let expires_at = UnixTimestamp::new(exp).map_err(|_| BitChordAuthError::InvalidToken)?;

        Ok(VerifiedToken {
            context: BitChordAuthContext {
                issued_at,
                expires_at,
                subject: claims.sub,
            },
            device_key,
        })
    }

    fn verify_proof(
        &self,
        proof: &str,
        token: &str,
        now: i64,
        device_key: &P256VerifyingKey,
    ) -> Result<(), BitChordAuthError> {
        if proof.len() > MAX_PROOF_BYTES {
            return Err(BitChordAuthError::InvalidProof);
        }
        let mut segments = proof.split('.');
        let Some(version) = segments.next() else {
            return Err(BitChordAuthError::InvalidProof);
        };
        let Some(timestamp) = segments.next() else {
            return Err(BitChordAuthError::InvalidProof);
        };
        let Some(signature_segment) = segments.next() else {
            return Err(BitChordAuthError::InvalidProof);
        };
        if version != PROOF_VERSION || segments.next().is_some() {
            return Err(BitChordAuthError::InvalidProof);
        }
        if !(10..=16).contains(&timestamp.len())
            || !timestamp.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(BitChordAuthError::InvalidProof);
        }
        let Ok(timestamp_ms) = timestamp.parse::<i128>() else {
            return Err(BitChordAuthError::InvalidProof);
        };
        let now_ms = i128::from(now) * 1_000;
        if now_ms - timestamp_ms > i128::from(self.config.proof_max_age_millis) {
            return Err(BitChordAuthError::StaleProof);
        }
        if timestamp_ms - now_ms > i128::from(self.config.proof_max_future_millis) {
            return Err(BitChordAuthError::InvalidProof);
        }
        if signature_segment.len() != PROOF_SIGNATURE_TEXT_BYTES
            || !signature_segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(BitChordAuthError::InvalidProof);
        }
        let signature_bytes =
            decode_base64url(signature_segment).ok_or(BitChordAuthError::InvalidProof)?;
        if signature_bytes.len() != PROOF_SIGNATURE_BYTES {
            return Err(BitChordAuthError::InvalidProof);
        }
        let signature = P256Signature::from_slice(&signature_bytes)
            .map_err(|_| BitChordAuthError::InvalidProof)?;
        let token_hash = URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()));
        let message = format!(
            "{PROOF_MESSAGE_PREFIX}\n{}\n{timestamp}\n{token_hash}",
            self.config.host
        );
        device_key
            .verify(message.as_bytes(), &signature)
            .map_err(|_| BitChordAuthError::InvalidProof)
    }

    fn now_seconds(&self) -> Result<i64, BitChordAuthError> {
        now_seconds(self.clock.as_ref())
    }
}

struct VerifiedToken {
    context: BitChordAuthContext,
    device_key: P256VerifyingKey,
}

fn now_seconds(clock: &dyn Clock) -> Result<i64, BitChordAuthError> {
    clock
        .now()
        .map(UnixTimestamp::get)
        .map_err(|_| BitChordAuthError::Unavailable)
}

fn optional_header(
    headers: &HeaderMap,
    name: HeaderName,
    invalid: BitChordAuthError,
) -> Result<Option<&str>, BitChordAuthError> {
    match headers.get(name) {
        None => Ok(None),
        Some(value) => value.to_str().map(Some).map_err(|_| invalid),
    }
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
struct JwtClaims {
    iss: String,
    aud: Value,
    exp: Value,
    iat: Value,
    cnf: ConfirmationClaim,
    #[serde(default)]
    sub: Option<String>,
}

#[derive(Deserialize)]
struct ConfirmationClaim {
    jwk: Jwk,
}

#[derive(Deserialize)]
struct Jwk {
    kty: String,
    #[serde(default)]
    crv: Option<String>,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default)]
    x: Option<String>,
    #[serde(default)]
    y: Option<String>,
}

#[derive(Deserialize)]
struct JwksDocument {
    keys: Vec<Jwk>,
}

fn audience_contains(value: &Value, expected: &str) -> bool {
    match value {
        Value::String(value) => value == expected,
        Value::Array(values) => values.iter().any(|value| value.as_str() == Some(expected)),
        _ => false,
    }
}

fn parse_device_key(jwk: &Jwk) -> Result<P256VerifyingKey, BitChordAuthError> {
    if jwk.kty != "EC" || jwk.crv.as_deref() != Some("P-256") {
        return Err(BitChordAuthError::InvalidToken);
    }
    let x = jwk
        .x
        .as_deref()
        .and_then(decode_jwk_coordinate)
        .ok_or(BitChordAuthError::InvalidToken)?;
    let y = jwk
        .y
        .as_deref()
        .and_then(decode_jwk_coordinate)
        .ok_or(BitChordAuthError::InvalidToken)?;
    let mut sec1 = [0_u8; 65];
    sec1[0] = 0x04;
    sec1[1..33].copy_from_slice(&x);
    sec1[33..65].copy_from_slice(&y);
    P256VerifyingKey::from_sec1_bytes(&sec1).map_err(|_| BitChordAuthError::InvalidToken)
}

fn decode_jwk_coordinate(value: &str) -> Option<[u8; 32]> {
    let bytes = decode_base64url(value)?;
    bytes.try_into().ok()
}

fn decode_base64url(value: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(value)
        .ok()
        .or_else(|| URL_SAFE.decode(value).ok())
}

fn parse_jwks(body: &[u8]) -> Result<HashMap<String, Ed25519VerifyingKey>, ()> {
    let document: JwksDocument = serde_json::from_slice(body).map_err(|_| ())?;
    if document.keys.len() > MAX_JWKS_KEYS {
        return Err(());
    }
    let mut keys = HashMap::new();
    for jwk in document.keys {
        if jwk.kty != "OKP" || jwk.crv.as_deref() != Some("Ed25519") {
            continue;
        }
        let kid = jwk
            .kid
            .filter(|kid| !kid.is_empty() && kid.len() <= MAX_KID_BYTES)
            .ok_or(())?;
        let x = jwk.x.as_deref().and_then(decode_jwk_coordinate).ok_or(())?;
        let key = Ed25519VerifyingKey::from_bytes(&x).map_err(|_| ())?;
        if keys.insert(kid, key).is_some() {
            return Err(());
        }
    }
    if keys.is_empty() {
        return Err(());
    }
    Ok(keys)
}

struct JwksCache {
    state: Mutex<JwksCacheState>,
    refreshing: AtomicBool,
    ttl_seconds: i64,
    throttle_seconds: i64,
}

#[derive(Default)]
struct JwksCacheState {
    cached: Option<CachedJwks>,
    last_attempt: Option<i64>,
    last_unknown_attempt: Option<i64>,
    last_unknown_failed: bool,
}

struct CachedJwks {
    fetched_at: i64,
    keys: HashMap<String, Ed25519VerifyingKey>,
}

enum Lookup {
    Found(Ed25519VerifyingKey),
    FreshUnknown,
    MissingOrStale,
}

#[derive(Clone, Copy)]
enum RefreshReason {
    UnknownKid,
    MissingOrStale,
}

impl RefreshReason {
    const fn is_unknown_kid(self) -> bool {
        matches!(self, Self::UnknownKid)
    }
}

impl JwksCache {
    fn new(ttl_seconds: i64, throttle_seconds: i64) -> Self {
        Self {
            state: Mutex::new(JwksCacheState::default()),
            refreshing: AtomicBool::new(false),
            ttl_seconds,
            throttle_seconds,
        }
    }

    async fn key_for(
        &self,
        kid: &str,
        clock: &dyn Clock,
        fetcher: &dyn JwksFetcher,
        jwks_url: &Url,
    ) -> Result<Ed25519VerifyingKey, BitChordAuthError> {
        let now = now_seconds(clock)?;
        match self.lookup(kid, now) {
            Lookup::Found(key) => return Ok(key),
            Lookup::FreshUnknown => {
                if let Some(error) = self.unknown_refresh_block(now) {
                    return Err(error);
                }
            }
            Lookup::MissingOrStale if self.refresh_is_recent(now) => {
                return Err(BitChordAuthError::Unavailable);
            }
            Lookup::MissingOrStale => {}
        }

        if self
            .refreshing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            let now = now_seconds(clock)?;
            return match self.lookup(kid, now) {
                Lookup::Found(key) => Ok(key),
                Lookup::FreshUnknown | Lookup::MissingOrStale => {
                    Err(BitChordAuthError::Unavailable)
                }
            };
        }
        let _guard = RefreshGuard {
            refreshing: &self.refreshing,
        };

        let now = now_seconds(clock)?;
        let reason = match self.lookup(kid, now) {
            Lookup::Found(key) => return Ok(key),
            Lookup::FreshUnknown => {
                if let Some(error) = self.unknown_refresh_block(now) {
                    return Err(error);
                }
                RefreshReason::UnknownKid
            }
            Lookup::MissingOrStale => {
                if self.refresh_is_recent(now) {
                    return Err(BitChordAuthError::Unavailable);
                }
                RefreshReason::MissingOrStale
            }
        };

        self.start_attempt(now, reason);
        let Ok(body) = fetcher.fetch(jwks_url).await else {
            self.finish_failure(now, reason);
            return Err(BitChordAuthError::Unavailable);
        };
        if body.len() > JWKS_MAX_BODY_BYTES {
            self.finish_failure(now, reason);
            return Err(BitChordAuthError::Unavailable);
        }
        let Ok(keys) = parse_jwks(&body) else {
            self.finish_failure(now, reason);
            return Err(BitChordAuthError::Unavailable);
        };
        let found = keys.get(kid).copied();
        self.finish_success(now, keys, reason, found.is_none());
        found.ok_or(BitChordAuthError::InvalidToken)
    }

    fn lookup(&self, kid: &str, now: i64) -> Lookup {
        let state = self.lock_state();
        match state.cached.as_ref() {
            Some(cached) if now.saturating_sub(cached.fetched_at) < self.ttl_seconds => {
                match cached.keys.get(kid) {
                    Some(key) => Lookup::Found(*key),
                    None => Lookup::FreshUnknown,
                }
            }
            _ => Lookup::MissingOrStale,
        }
    }

    fn refresh_is_recent(&self, now: i64) -> bool {
        let state = self.lock_state();
        state
            .last_attempt
            .is_some_and(|last| now.saturating_sub(last) < self.throttle_seconds)
    }

    fn unknown_refresh_block(&self, now: i64) -> Option<BitChordAuthError> {
        let state = self.lock_state();
        let last = state.last_unknown_attempt?;
        if now.saturating_sub(last) < self.throttle_seconds {
            Some(if state.last_unknown_failed {
                BitChordAuthError::Unavailable
            } else {
                BitChordAuthError::InvalidToken
            })
        } else {
            None
        }
    }

    fn start_attempt(&self, now: i64, reason: RefreshReason) {
        let mut state = self.lock_state();
        state.last_attempt = Some(now);
        if reason.is_unknown_kid() {
            state.last_unknown_attempt = Some(now);
            state.last_unknown_failed = false;
        }
    }

    fn finish_success(
        &self,
        now: i64,
        keys: HashMap<String, Ed25519VerifyingKey>,
        reason: RefreshReason,
        kid_missing: bool,
    ) {
        let mut state = self.lock_state();
        state.last_attempt = Some(now);
        if reason.is_unknown_kid() || kid_missing {
            state.last_unknown_attempt = Some(now);
            state.last_unknown_failed = false;
        }
        state.cached = Some(CachedJwks {
            fetched_at: now,
            keys,
        });
    }

    fn finish_failure(&self, now: i64, reason: RefreshReason) {
        let mut state = self.lock_state();
        state.last_attempt = Some(now);
        if reason.is_unknown_kid() {
            state.last_unknown_attempt = Some(now);
            state.last_unknown_failed = true;
        }
        if state
            .cached
            .as_ref()
            .is_some_and(|cached| now.saturating_sub(cached.fetched_at) >= self.ttl_seconds)
        {
            state.cached = None;
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, JwksCacheState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

struct RefreshGuard<'a> {
    refreshing: &'a AtomicBool,
}

impl Drop for RefreshGuard<'_> {
    fn drop(&mut self) {
        self.refreshing.store(false, Ordering::Release);
    }
}
