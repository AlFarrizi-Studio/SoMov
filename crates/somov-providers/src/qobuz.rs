//! Qobuz provider adapter.
//!
//! This adapter talks to the experimental Qobuz web API observed in the M0
//! audit. It is not an official public API contract. The adapter never returns
//! preview/sample URLs as full tracks and never fabricates stream URLs.

use std::sync::Arc;
use std::time::Duration;

use md5::{Digest, Md5};
use secrecy::ExposeSecret;
use serde_json::Value;
use tokio::sync::{Mutex, Semaphore};

use somov_auth::qobuz::QobuzAuthManager;
use somov_core::{
    AudioProvider, AudioRendition, Capability, ClockError, Codec, Container, DeliveryError, Isrc,
    ManifestType, ProviderCapabilities, ProviderDeclaredQuality, ProviderError, ProviderHealth,
    ProviderId, ProviderLossyTier, ProviderStatus, Quality, QualityResult, ResolvedStream,
    SharedClock, SourceProvenance, TrackCandidate, TrackQuery, UnixTimestamp, is_hi_res_resolution,
};
use somov_http::{
    HeaderName, HttpRequest, HttpTransportError, SharedHttpTransport, StatusCode, Url, header,
};

/// Maximum Qobuz search limit observed in the reference implementation.
pub const MAX_QOBUZ_SEARCH_LIMIT: usize = 50;

const X_APP_ID: HeaderName = HeaderName::from_static("x-app-id");
const X_USER_AUTH_TOKEN: HeaderName = HeaderName::from_static("x-user-auth-token");
const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;
const MAX_PROVIDER_JSON_BYTES: usize = 256 * 1024;

/// Runtime settings for the Qobuz adapter.
#[derive(Debug, Clone)]
pub struct QobuzProviderConfig {
    /// Maximum search results requested.
    pub search_limit: usize,
    /// Whether Experimental capabilities are allowed. Default false.
    pub allow_experimental: bool,
    /// Sustained request rate.
    pub requests_per_second: u32,
    /// Burst capacity for the token bucket.
    pub burst: u32,
    /// Maximum concurrent in-flight requests.
    pub max_concurrency: usize,
    /// Maximum retries for transient failures.
    pub max_retries: u32,
    /// HTTP timeout per request.
    pub request_timeout: Duration,
    /// Safety TTL for signed CDN URLs when the provider does not state one.
    pub signed_url_ttl_seconds: u64,
}

impl Default for QobuzProviderConfig {
    fn default() -> Self {
        Self {
            search_limit: 25,
            allow_experimental: false,
            requests_per_second: 10,
            burst: 20,
            max_concurrency: 16,
            max_retries: 2,
            request_timeout: Duration::from_secs(15),
            signed_url_ttl_seconds: 3_600,
        }
    }
}

impl QobuzProviderConfig {
    /// Validates adapter settings.
    pub fn validate(&self) -> Result<(), ProviderError> {
        if !(1..=MAX_QOBUZ_SEARCH_LIMIT).contains(&self.search_limit) {
            return Err(configuration_error(format!(
                "search_limit must be between 1 and {MAX_QOBUZ_SEARCH_LIMIT}"
            )));
        }
        if !(1..=100).contains(&self.requests_per_second) {
            return Err(configuration_error(
                "requests_per_second must be between 1 and 100",
            ));
        }
        if !(1..=1_000).contains(&self.burst) {
            return Err(configuration_error("burst must be between 1 and 1000"));
        }
        if !(1..=128).contains(&self.max_concurrency) {
            return Err(configuration_error(
                "max_concurrency must be between 1 and 128",
            ));
        }
        if self.max_retries > 5 {
            return Err(configuration_error("max_retries must be at most 5"));
        }
        if self.request_timeout.is_zero() || self.request_timeout > Duration::from_secs(120) {
            return Err(configuration_error(
                "request_timeout must be greater than zero and at most 120 seconds",
            ));
        }
        if !(1..=86_400).contains(&self.signed_url_ttl_seconds) {
            return Err(configuration_error(
                "signed_url_ttl_seconds must be between 1 and 86400",
            ));
        }
        Ok(())
    }
}

fn configuration_error(detail: impl Into<String>) -> ProviderError {
    ProviderError::Configuration {
        provider: ProviderId::Qobuz,
        detail: detail.into(),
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

/// Qobuz provider adapter.
pub struct QobuzProvider {
    auth: Arc<QobuzAuthManager>,
    transport: SharedHttpTransport,
    clock: SharedClock,
    config: QobuzProviderConfig,
    limiter: Arc<TokenBucket>,
    semaphore: Arc<Semaphore>,
    capabilities: ProviderCapabilities,
}

impl QobuzProvider {
    /// Creates a Qobuz adapter.
    ///
    /// The caller supplies the HTTP transport and wall clock so the adapter
    /// stays independent of a specific native client and hosting runtime.
    pub fn new(
        auth: Arc<QobuzAuthManager>,
        config: QobuzProviderConfig,
        transport: SharedHttpTransport,
        clock: SharedClock,
    ) -> Result<Self, ProviderError> {
        if auth.app_id().trim().is_empty() {
            return Err(configuration_error("Qobuz app id is empty"));
        }
        config.validate()?;
        let limiter = Arc::new(TokenBucket::new(config.requests_per_second, config.burst));
        let semaphore = Arc::new(Semaphore::new(config.max_concurrency));
        Ok(Self {
            auth,
            transport,
            clock,
            config,
            limiter,
            semaphore,
            capabilities: ProviderCapabilities::qobuz_baseline(),
        })
    }

    /// Current adapter settings.
    #[must_use]
    pub fn config(&self) -> &QobuzProviderConfig {
        &self.config
    }

    fn ensure_search_capability(&self) -> Result<(), ProviderError> {
        if self
            .capabilities
            .search_allowed(self.config.allow_experimental)
        {
            Ok(())
        } else {
            Err(ProviderError::UnsupportedCapability {
                provider: ProviderId::Qobuz,
                capability: Capability::Search,
            })
        }
    }

    fn ensure_playback_capability(&self) -> Result<(), ProviderError> {
        self.capabilities
            .ensure_playback(ProviderId::Qobuz, self.config.allow_experimental)
    }

    /// Fetches metadata for one provider track id.
    pub async fn get_track(&self, track_id: &str) -> Result<TrackCandidate, ProviderError> {
        self.ensure_search_capability()?;
        if track_id.trim().is_empty() {
            return Err(ProviderError::NotFound {
                provider: ProviderId::Qobuz,
                detail: "empty track id".to_owned(),
            });
        }
        let value = self
            .request_json(
                "track/get",
                &[("track_id", track_id.to_owned())],
                true,
                true,
            )
            .await?;
        let candidate = map_qobuz_track(&value).ok_or_else(|| ProviderError::NotFound {
            provider: ProviderId::Qobuz,
            detail: "Qobuz has no metadata for this track".to_owned(),
        })?;
        candidate
            .validate()
            .map_err(|_| ProviderError::InvalidResponse {
                provider: ProviderId::Qobuz,
                detail: "Qobuz returned invalid track metadata".to_owned(),
            })?;
        Ok(candidate)
    }

    #[allow(clippy::too_many_lines)]
    async fn request_json(
        &self,
        path: &str,
        params: &[(&str, String)],
        authenticated: bool,
        allow_auth_retry: bool,
    ) -> Result<Value, ProviderError> {
        let base_url = Url::parse(&format!(
            "{}/{}",
            self.auth.base_url().trim_end_matches('/'),
            path
        ))
        .map_err(|_| configuration_error("Qobuz API URL is invalid"))?;
        let query: Vec<(String, String)> = params
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect();

        let mut token = if authenticated {
            Some(self.auth.ensure_token().await?)
        } else {
            None
        };
        let mut attempt = 0_u32;
        let mut auth_retried = false;

        loop {
            self.limiter.acquire().await;
            let permit =
                self.semaphore
                    .acquire()
                    .await
                    .map_err(|_| ProviderError::Unavailable {
                        provider: ProviderId::Qobuz,
                        detail: "request concurrency limiter is closed".to_owned(),
                    })?;

            let mut request = HttpRequest::get(base_url.clone())
                .with_timeout(self.config.request_timeout)
                .with_max_response_body_bytes(MAX_PROVIDER_JSON_BYTES)
                .with_error_body_prefix_bytes(MAX_ERROR_BODY_BYTES)
                .try_header(header::ACCEPT, "application/json")
                .map_err(|_| configuration_error("Qobuz request header is invalid"))?
                .try_header(header::USER_AGENT, self.auth.user_agent())
                .map_err(|_| configuration_error("Qobuz request header is invalid"))?
                .try_header(X_APP_ID, self.auth.app_id())
                .map_err(|_| configuration_error("Qobuz request header is invalid"))?;
            request = request.with_query_pairs(query.clone());
            request = request.with_query("app_id", self.auth.app_id());
            if let Some(token) = &token {
                request = request
                    .try_sensitive_header(X_USER_AUTH_TOKEN, token.expose_secret())
                    .map_err(|_| configuration_error("Qobuz request header is invalid"))?;
            }

            let response = match self.transport.execute(request).await {
                Ok(response) => response,
                Err(error) => {
                    drop(permit);
                    if error.is_retryable() && attempt < self.config.max_retries {
                        attempt = attempt.saturating_add(1);
                        tokio::time::sleep(backoff(attempt)).await;
                        continue;
                    }
                    return Err(transport_error(error));
                }
            };

            let status = response.status;
            if status.is_success() {
                if response.truncated {
                    return Err(response_too_large());
                }
                let value: Value = serde_json::from_slice(&response.body).map_err(|_| {
                    ProviderError::InvalidResponse {
                        provider: ProviderId::Qobuz,
                        detail: "Qobuz returned a non-JSON response".to_owned(),
                    }
                })?;
                if let Some(error) = classify_success_error(&value) {
                    if is_auth_failure(&error) {
                        self.auth.mark_auth_failure().await;
                    }
                    return Err(error);
                }
                return Ok(value);
            }

            let retry_after = response.retry_after_seconds();
            let body = response.body_text();
            let classified = classify_http_error(status, &body, retry_after);

            if status == StatusCode::UNAUTHORIZED
                && authenticated
                && allow_auth_retry
                && !auth_retried
                && matches!(
                    classified,
                    ProviderError::AuthExpired { .. } | ProviderError::AuthRequired { .. }
                )
            {
                drop(permit);
                self.auth.force_refresh().await?;
                token = Some(self.auth.ensure_token().await?);
                auth_retried = true;
                continue;
            }

            if status == StatusCode::UNAUTHORIZED && is_auth_failure(&classified) {
                self.auth.mark_auth_failure().await;
                return Err(classified);
            }

            if status == StatusCode::TOO_MANY_REQUESTS {
                drop(permit);
                if attempt < self.config.max_retries {
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(Duration::from_secs(retry_after)).await;
                    continue;
                }
                return Err(classified);
            }

            if status.is_server_error() {
                drop(permit);
                let permanent = matches!(
                    classified,
                    ProviderError::Configuration { .. }
                        | ProviderError::AuthRequired { .. }
                        | ProviderError::AuthExpired { .. }
                        | ProviderError::EntitlementRequired { .. }
                );
                if !permanent && attempt < self.config.max_retries {
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(backoff(attempt)).await;
                    continue;
                }
                return Err(classified);
            }

            return Err(classified);
        }
    }

    async fn get_file_url(
        &self,
        track_id: &str,
        format_id: u8,
        app_secret: &str,
    ) -> Result<Value, ProviderError> {
        let request_ts = self.clock.now().map_err(clock_error)?.get().to_string();
        let signature = sign_request(app_secret, format_id, "stream", track_id, &request_ts);
        let params = [
            ("track_id", track_id.to_owned()),
            ("format_id", format_id.to_string()),
            ("intent", "stream".to_owned()),
            ("request_ts", request_ts),
            ("request_sig", signature),
        ];
        self.request_json("track/getFileUrl", &params, true, true)
            .await
    }
}

/// Builds an honest `QualityResult` for a resolved Qobuz stream.
///
/// Actual quality follows the provider-attested tier only. The audited Qobuz
/// contract attests format 5 as a high-tier lossy rendition, never as Low or
/// Normal. A lossy codec without audited tier evidence, and any unknown codec,
/// is reported as `Original` (native passthrough) instead of a fabricated tier.
/// Provider-declared FLAC is reported as `Original` rather than verified
/// Lossless/Hi-Res.
pub fn quality_result_for_stream(
    requested: Quality,
    stream: &ResolvedStream,
    match_confidence: f32,
) -> Result<QualityResult, ProviderError> {
    let codec = &stream.rendition.codec;
    let declared = stream.rendition.provider_declared;
    let provider_declared_lossless = declared.is_some_and(|declared| declared.is_lossless);
    let lossy_tier = declared.and_then(|declared| declared.lossy_tier);

    let actual = if stream.rendition.is_hi_res {
        Quality::HiResLossless
    } else if stream.rendition.is_lossless {
        Quality::Lossless
    } else if provider_declared_lossless {
        Quality::Original
    } else if codec.is_lossy() {
        match lossy_tier {
            Some(ProviderLossyTier::High) => Quality::High,
            Some(ProviderLossyTier::Normal) => Quality::Normal,
            Some(ProviderLossyTier::Low) => Quality::Low,
            None => Quality::Original,
        }
    } else {
        Quality::Original
    };

    let reason = if !codec.is_known() {
        Some(
            "Codec unknown; quality classification unavailable; reporting native Original stream"
                .to_owned(),
        )
    } else if provider_declared_lossless && !stream.rendition.is_lossless {
        Some(
            "Provider-declared FLAC; source provenance is unverified, so no verified Lossless/Hi-Res claim"
                .to_owned(),
        )
    } else if codec.is_lossy() && lossy_tier.is_none() {
        Some(
            "Lossy codec without audited tier evidence; quality tier unclassified, reporting native Original stream"
                .to_owned(),
        )
    } else if requested == Quality::Best && actual == Quality::High {
        Some(
            "Provider delivered a lossy rendition; no verified lossless stream was available"
                .to_owned(),
        )
    } else if actual != requested {
        Some(format!("Actual quality is {actual}"))
    } else {
        None
    };

    QualityResult::from_rendition(
        requested,
        actual,
        &stream.rendition,
        stream.provider,
        match_confidence,
        reason,
    )
    .map_err(|_| ProviderError::InvalidResponse {
        provider: ProviderId::Qobuz,
        detail: "could not build an honest quality result".to_owned(),
    })
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl AudioProvider for QobuzProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Qobuz
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities
    }

    async fn health_check(&self) -> Result<ProviderHealth, ProviderError> {
        if !self.config.allow_experimental {
            return Ok(ProviderHealth {
                status: ProviderStatus::Disabled,
                checked_at: None,
                latency_ms: None,
                message: Some("experimental opt-in is disabled".to_owned()),
            });
        }
        let started = crate::monotonic::now_millis();
        let user_id = self.auth.user_id().await;
        let (path, params) = match user_id {
            Some(user_id) => ("user/get", vec![("user_id", user_id)]),
            None => (
                "favorite/getUserFavorites",
                vec![("type", "tracks".to_owned()), ("limit", "1".to_owned())],
            ),
        };

        match self.request_json(path, &params, true, true).await {
            Ok(_) => Ok(ProviderHealth::available(latency_ms(started))),
            Err(error) if error.is_auth_error() => Err(error),
            Err(ProviderError::RateLimited { .. }) => Ok(ProviderHealth::degraded(
                Some(latency_ms(started)),
                "Qobuz is rate limiting this server",
            )),
            Err(_) => Ok(ProviderHealth::unavailable(
                "Qobuz is temporarily unavailable",
            )),
        }
    }

    async fn search(&self, query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError> {
        self.ensure_search_capability()?;
        let query_text = search_text(query);
        let limit = self.config.search_limit.clamp(1, MAX_QOBUZ_SEARCH_LIMIT);
        let value = self
            .request_json(
                "track/search",
                &[("query", query_text), ("limit", limit.to_string())],
                true,
                true,
            )
            .await
            .map_err(|error| match error {
                ProviderError::NotFound { .. } => ProviderError::InvalidResponse {
                    provider: ProviderId::Qobuz,
                    detail: "Qobuz rejected the search request".to_owned(),
                },
                other => other,
            })?;

        let items = value
            .get("tracks")
            .and_then(|tracks| tracks.get("items"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut candidates = Vec::new();
        for item in &items {
            if let Some(candidate) = map_qobuz_track(item)
                && candidate.validate().is_ok()
            {
                candidates.push(candidate);
            }
        }
        Ok(candidates)
    }

    async fn get_metadata(&self, track_id: &str) -> Result<TrackCandidate, ProviderError> {
        let candidate = self.get_track(track_id).await?;
        ensure_metadata_echo(ProviderId::Qobuz, track_id, &candidate)?;
        Ok(candidate)
    }

    #[allow(clippy::too_many_lines)]
    async fn resolve(
        &self,
        track_id: &str,
        quality: Quality,
    ) -> Result<ResolvedStream, ProviderError> {
        self.ensure_playback_capability()?;
        self.auth.valid_token().await?;

        if track_id.trim().is_empty() {
            return Err(ProviderError::NotFound {
                provider: ProviderId::Qobuz,
                detail: "empty track id".to_owned(),
            });
        }
        let app_secret = self.auth.app_secret().expose_secret();
        if app_secret.trim().is_empty() {
            return Err(configuration_error(
                "QOBUZ_APP_SECRET is required to sign stream requests",
            ));
        }

        let plan = format_plan(quality);
        let mut saw_expired = false;
        let mut preview_only = false;

        // At most one bounded re-resolution after an expired URL.
        for attempt in 0..2 {
            saw_expired = false;
            preview_only = false;
            for &format_id in &plan {
                let value = match self
                    .get_file_url(track_id, format_id, app_secret.trim())
                    .await
                {
                    Ok(value) => value,
                    Err(ProviderError::NotFound { .. }) => continue,
                    Err(error) => return Err(error),
                };

                // Restrictions must be inspected before deciding the URL is
                // absent; an auth/entitlement restriction is not a miss.
                if let Some(error) = classify_restrictions(&value) {
                    if is_auth_failure(&error) {
                        self.auth.mark_auth_failure().await;
                    }
                    return Err(error);
                }

                let Some(url) = value
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                else {
                    continue;
                };
                if is_sample(&value, url) {
                    preview_only = true;
                    continue;
                }

                let actual_format = value.get("format_id").and_then(value_u64);
                let mime_type = value.get("mime_type").and_then(Value::as_str).unwrap_or("");
                let (codec, container) = qobuz_codec(mime_type, actual_format)?;
                let provenance = qobuz_source_provenance(&codec);
                let bit_depth = value
                    .get("bit_depth")
                    .and_then(value_u64)
                    .and_then(|depth| u8::try_from(depth).ok());
                let sample_rate = value
                    .get("sampling_rate")
                    .and_then(value_f64)
                    .and_then(khz_to_hz);
                let bitrate = value
                    .get("bitrate")
                    .and_then(value_u64)
                    .filter(|bitrate| (1_000..=10_000_000).contains(bitrate));
                let rendition = AudioRendition::new(
                    codec.as_str(),
                    container.as_str(),
                    bit_depth,
                    sample_rate,
                    bitrate,
                    None,
                    false,
                    provenance,
                )
                .map_err(|_| ProviderError::InvalidResponse {
                    provider: ProviderId::Qobuz,
                    detail: "Qobuz returned invalid rendition metadata".to_owned(),
                })?;
                let rendition = match provider_declared_quality(
                    &codec,
                    actual_format,
                    bit_depth,
                    sample_rate,
                ) {
                    Some(declared) => rendition.with_provider_declared(declared).map_err(|_| {
                        ProviderError::InvalidResponse {
                            provider: ProviderId::Qobuz,
                            detail: "Qobuz returned invalid provider-declared quality".to_owned(),
                        }
                    })?,
                    None => rendition,
                };

                if quality.requires_hi_res() && !rendition.is_hi_res {
                    continue;
                }
                if quality.requires_lossless() && !rendition.is_lossless {
                    continue;
                }

                validate_cdn_url(url)?;
                let mut stream = ResolvedStream::new(
                    ProviderId::Qobuz,
                    track_id,
                    url,
                    ManifestType::None,
                    rendition,
                )
                .map_err(|_| ProviderError::InvalidResponse {
                    provider: ProviderId::Qobuz,
                    detail: "Qobuz returned an invalid stream".to_owned(),
                })?;
                let received_at = self.clock.now().map_err(clock_error)?;
                stream.expires_at = Some(parse_stream_expiry(
                    &value,
                    received_at,
                    self.config.signed_url_ttl_seconds,
                )?);
                stream
                    .validate()
                    .map_err(|_| ProviderError::InvalidResponse {
                        provider: ProviderId::Qobuz,
                        detail: "Qobuz returned an invalid stream".to_owned(),
                    })?;
                match stream.ensure_deliverable(self.clock.now().map_err(clock_error)?) {
                    Ok(()) => return Ok(stream),
                    Err(DeliveryError::Expired) => {
                        saw_expired = true;
                    }
                    Err(_) => {
                        return Err(ProviderError::InvalidResponse {
                            provider: ProviderId::Qobuz,
                            detail: "Qobuz returned an undeliverable stream".to_owned(),
                        });
                    }
                }
            }
            if attempt == 0 && saw_expired {
                continue;
            }
            break;
        }

        if saw_expired {
            Err(ProviderError::ExpiredStream {
                provider: ProviderId::Qobuz,
            })
        } else if preview_only {
            Err(ProviderError::PreviewOnly {
                provider: ProviderId::Qobuz,
            })
        } else {
            Err(ProviderError::NotFound {
                provider: ProviderId::Qobuz,
                detail: "Qobuz has no playable rendition for this track".to_owned(),
            })
        }
    }

    async fn refresh_auth(&self) -> Result<(), ProviderError> {
        self.auth.force_refresh().await
    }
}

/// Builds the text sent to Qobuz `track/search`.
///
/// A normalized ISRC is a stronger identity signal than artist/title text, so
/// an ISRC-bearing query searches by ISRC (`qbisrc`-style) and leaves artist
/// and title for M4 matching. The provider response still goes through the
/// same candidate validation and M4 ISRC rules.
fn search_text(query: &TrackQuery) -> String {
    if let Some(isrc) = &query.isrc {
        return isrc.as_str().to_owned();
    }
    let artist = query.artist.trim();
    let title = query.title.trim();
    if artist.is_empty() {
        title.to_owned()
    } else {
        format!("{artist} {title}")
    }
}

/// Qobuz's observed API exposes one lossy rendition (format 5). High, Low, and
/// Normal intentionally collapse to that single format; actual quality reporting
/// must not pretend they are distinct.
fn format_plan(quality: Quality) -> Vec<u8> {
    match quality {
        Quality::Best | Quality::Original => vec![27, 7, 6, 5],
        Quality::HiResLossless => vec![27, 7],
        Quality::Lossless => vec![6],
        Quality::High | Quality::Low | Quality::Normal => vec![5],
    }
}

fn qobuz_codec(
    mime_type: &str,
    format_id: Option<u64>,
) -> Result<(Codec, Container), ProviderError> {
    let mime = mime_type.trim().to_ascii_lowercase();
    let (mime_codec, mime_container) = qobuz_mime(&mime);
    let (format_codec, format_container) = format_id.map_or((None, None), qobuz_declared_format);

    if let (Some(mime_codec), Some(format_codec)) = (mime_codec.as_ref(), format_codec.as_ref())
        && mime_codec != format_codec
    {
        return Err(contradictory_metadata("codec"));
    }
    if let (Some(mime_container), Some(format_container)) =
        (mime_container.as_ref(), format_container.as_ref())
        && mime_container != format_container
    {
        return Err(contradictory_metadata("container"));
    }

    let unknown_label = if mime.is_empty() {
        "unknown".to_owned()
    } else {
        mime
    };
    let codec = mime_codec
        .or(format_codec)
        .unwrap_or_else(|| Codec::Unknown(unknown_label.clone()));
    let container = mime_container
        .or(format_container)
        .unwrap_or(Container::Unknown(unknown_label));
    Ok((codec, container))
}

fn contradictory_metadata(kind: &str) -> ProviderError {
    ProviderError::InvalidResponse {
        provider: ProviderId::Qobuz,
        detail: format!("Qobuz returned contradictory {kind} metadata"),
    }
}

fn qobuz_mime(mime: &str) -> (Option<Codec>, Option<Container>) {
    match mime {
        "audio/flac" | "audio/x-flac" => (Some(Codec::Flac), Some(Container::Flac)),
        "audio/mpeg" | "audio/mp3" | "audio/x-mp3" => (Some(Codec::Mp3), Some(Container::Mp3)),
        "audio/aac" | "audio/aacp" => (Some(Codec::Aac), None),
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => (None, Some(Container::M4a)),
        "audio/ogg" | "application/ogg" => (None, Some(Container::Ogg)),
        "audio/webm" => (None, Some(Container::Webm)),
        _ => (None, None),
    }
}

fn qobuz_declared_format(format_id: u64) -> (Option<Codec>, Option<Container>) {
    match format_id {
        5 => (Some(Codec::Mp3), Some(Container::Mp3)),
        6 | 7 | 27 => (Some(Codec::Flac), Some(Container::Flac)),
        _ => (None, None),
    }
}

/// Qobuz's format declaration is not independent source verification. FLAC is
/// recorded as `ProviderDeclared`; unknown/lossy codecs remain `Unknown`.
fn qobuz_source_provenance(codec: &Codec) -> SourceProvenance {
    if codec.is_lossless() {
        SourceProvenance::ProviderDeclared
    } else {
        SourceProvenance::Unknown
    }
}

fn provider_declared_quality(
    codec: &Codec,
    actual_format_id: Option<u64>,
    bit_depth: Option<u8>,
    sample_rate: Option<u32>,
) -> Option<ProviderDeclaredQuality> {
    codec.is_known().then(|| ProviderDeclaredQuality {
        is_lossless: codec.is_lossless(),
        is_hi_res: codec.is_lossless() && is_hi_res_resolution(bit_depth, sample_rate),
        // Only an audited provider format identifier supports a lossy tier
        // label; a codec spelling or MIME type alone does not. Qobuz format 5
        // is audited as the provider's high-tier lossy rendition only.
        lossy_tier: (!codec.is_lossless() && actual_format_id == Some(AUDITED_LOSSY_FORMAT_HIGH))
            .then_some(ProviderLossyTier::High),
    })
}

/// Qobuz format ID audited as the provider's high-tier lossy rendition.
const AUDITED_LOSSY_FORMAT_HIGH: u64 = 5;

/// Qobuz-controlled CDN domain. Live CDN hostnames have not been verified in
/// this environment; only this provider-owned domain and its subdomains are
/// accepted. Any other host is rejected until it is explicitly verified.
const QOBUZ_CDN_DOMAIN: &str = "qobuz.com";

fn validate_cdn_url(value: &str) -> Result<(), ProviderError> {
    let url = Url::parse(value).map_err(|_| ProviderError::InvalidResponse {
        provider: ProviderId::Qobuz,
        detail: "Qobuz returned an invalid CDN URL".to_owned(),
    })?;
    if url.scheme() != "https" {
        return Err(ProviderError::InvalidResponse {
            provider: ProviderId::Qobuz,
            detail: "Qobuz CDN URL must use HTTPS".to_owned(),
        });
    }
    let host = url
        .host_str()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host.is_empty() {
        return Err(ProviderError::InvalidResponse {
            provider: ProviderId::Qobuz,
            detail: "Qobuz CDN URL has no host".to_owned(),
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ProviderError::InvalidResponse {
            provider: ProviderId::Qobuz,
            detail: "Qobuz CDN URL must not contain user information".to_owned(),
        });
    }
    let suffix = format!(".{QOBUZ_CDN_DOMAIN}");
    if host != QOBUZ_CDN_DOMAIN && !host.ends_with(&suffix) {
        return Err(ProviderError::InvalidResponse {
            provider: ProviderId::Qobuz,
            detail: "Qobuz CDN host is not in the verified allowlist".to_owned(),
        });
    }
    Ok(())
}

fn sign_request(
    app_secret: &str,
    format_id: u8,
    intent: &str,
    track_id: &str,
    request_ts: &str,
) -> String {
    use std::fmt::Write as _;

    let mut hasher = Md5::new();
    hasher.update(
        format!("trackgetFileUrlformat_id{format_id}intent{intent}track_id{track_id}{request_ts}")
            .as_bytes(),
    );
    hasher.update(app_secret.as_bytes());
    let digest = hasher.finalize();
    let mut signature = String::with_capacity(32);
    for byte in digest {
        let _ = write!(signature, "{byte:02x}");
    }
    signature
}

fn is_sample(value: &Value, url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    value
        .get("sample")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || lower.contains("range=20-30")
        || lower.contains("range%3d20-30")
}

const AUTH_MARKERS: &[&str] = &[
    "unauthenticated",
    "notauthenticated",
    "invalidtoken",
    "invalid_token",
    "tokenexpired",
    "token_expired",
    "auth token",
    "auth_token",
];

const ENTITLEMENT_MARKERS: &[&str] = &["subscription", "entitle"];
const SIGNATURE_MARKERS: &[&str] = &[
    "signature",
    "app secret",
    "app_secret",
    "appsecret",
    "request_sig",
    "request-sig",
];

fn contains_marker(value: &str, markers: &[&str]) -> bool {
    let lower = value.to_ascii_lowercase();
    markers.iter().any(|marker| lower.contains(marker))
}

fn is_auth_restriction(code: &str) -> bool {
    contains_marker(code, AUTH_MARKERS)
}

fn is_entitlement_restriction(code: &str) -> bool {
    contains_marker(code, ENTITLEMENT_MARKERS)
}

/// Classifies restriction/message terms without treating rights-holder,
/// preview, or format-availability codes as authentication failures.
fn classify_terms(message: &str, codes: &[String]) -> Option<ProviderError> {
    if contains_marker(message, SIGNATURE_MARKERS)
        || codes
            .iter()
            .any(|code| contains_marker(code, SIGNATURE_MARKERS))
    {
        return Some(ProviderError::Configuration {
            provider: ProviderId::Qobuz,
            detail: "Qobuz rejected the app signature or app secret".to_owned(),
        });
    }

    let entitlement = contains_marker(message, ENTITLEMENT_MARKERS)
        || codes.iter().any(|code| is_entitlement_restriction(code));
    if entitlement {
        return Some(ProviderError::EntitlementRequired {
            provider: ProviderId::Qobuz,
            detail: "Qobuz account is not entitled to this resource".to_owned(),
        });
    }

    let auth = contains_marker(message, AUTH_MARKERS)
        || codes.iter().any(|code| is_auth_restriction(code));
    if auth {
        return Some(ProviderError::AuthRequired {
            provider: ProviderId::Qobuz,
        });
    }
    None
}

fn error_terms(value: &Value) -> String {
    let message = value
        .get("message")
        .or_else(|| value.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let code = value.get("code").and_then(Value::as_str).unwrap_or("");
    format!("{message} {code}")
}

fn classify_restrictions(value: &Value) -> Option<ProviderError> {
    classify_terms(&error_terms(value), &restriction_codes(value))
}

fn classify_http_error(status: StatusCode, body: &str, retry_after: u64) -> ProviderError {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let terms = parsed.as_ref().map(error_terms).unwrap_or_default();
    let codes = parsed.as_ref().map(restriction_codes).unwrap_or_default();
    if let Some(error) = classify_terms(&terms, &codes) {
        return error;
    }

    if status == StatusCode::TOO_MANY_REQUESTS {
        return ProviderError::RateLimited {
            provider: ProviderId::Qobuz,
            retry_after_seconds: retry_after,
        };
    }
    if status == StatusCode::UNAUTHORIZED {
        return ProviderError::AuthExpired {
            provider: ProviderId::Qobuz,
        };
    }
    if status == StatusCode::FORBIDDEN {
        return ProviderError::EntitlementRequired {
            provider: ProviderId::Qobuz,
            detail: "Qobuz account is not entitled to this resource".to_owned(),
        };
    }
    if status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND {
        return ProviderError::NotFound {
            provider: ProviderId::Qobuz,
            detail: "Qobuz has no matching resource".to_owned(),
        };
    }
    if status.is_server_error() {
        return ProviderError::Unavailable {
            provider: ProviderId::Qobuz,
            detail: format!("Qobuz returned HTTP {}", status.as_u16()),
        };
    }
    ProviderError::InvalidResponse {
        provider: ProviderId::Qobuz,
        detail: format!("Qobuz returned HTTP {}", status.as_u16()),
    }
}

fn classify_success_error(value: &Value) -> Option<ProviderError> {
    if value.get("status").and_then(Value::as_str) != Some("error") {
        return None;
    }
    classify_restrictions(value).or_else(|| {
        Some(ProviderError::InvalidResponse {
            provider: ProviderId::Qobuz,
            detail: "Qobuz returned status=error".to_owned(),
        })
    })
}

fn is_auth_failure(error: &ProviderError) -> bool {
    matches!(
        error,
        ProviderError::AuthRequired { .. } | ProviderError::AuthExpired { .. }
    )
}

fn restriction_codes(value: &Value) -> Vec<String> {
    value
        .get("restrictions")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let code = entry
                        .as_str()
                        .or_else(|| entry.get("code").and_then(Value::as_str))
                        .or_else(|| entry.get("name").and_then(Value::as_str))?;
                    let code = code.trim();
                    (!code.is_empty()).then(|| code.to_owned())
                })
                .collect()
        })
        .unwrap_or_default()
}

fn response_too_large() -> ProviderError {
    ProviderError::InvalidResponse {
        provider: ProviderId::Qobuz,
        detail: "Qobuz response exceeded the configured size limit".to_owned(),
    }
}

fn transport_error(error: HttpTransportError) -> ProviderError {
    match error {
        HttpTransportError::Timeout => ProviderError::Unavailable {
            provider: ProviderId::Qobuz,
            detail: "Qobuz request timed out".to_owned(),
        },
        HttpTransportError::Network => ProviderError::Unavailable {
            provider: ProviderId::Qobuz,
            detail: "could not reach Qobuz".to_owned(),
        },
        HttpTransportError::ResponseTooLarge => response_too_large(),
        HttpTransportError::InvalidRequest
        | HttpTransportError::InvalidUrl
        | HttpTransportError::InvalidHeaders
        | HttpTransportError::Configuration
        | HttpTransportError::UnsupportedOperation => {
            configuration_error("Qobuz HTTP transport is misconfigured")
        }
    }
}

fn invalid_stream_expiry() -> ProviderError {
    ProviderError::InvalidResponse {
        provider: ProviderId::Qobuz,
        detail: "Qobuz returned malformed stream expiry".to_owned(),
    }
}

fn parse_stream_expiry(
    value: &Value,
    now: UnixTimestamp,
    ttl_seconds: u64,
) -> Result<UnixTimestamp, ProviderError> {
    if let Some(raw) = value.get("expires_at").filter(|value| !value.is_null()) {
        let seconds = value_i64(raw).ok_or_else(invalid_stream_expiry)?;
        return UnixTimestamp::new(seconds).map_err(|_| invalid_stream_expiry());
    }
    if let Some(raw) = value.get("expires_in").filter(|value| !value.is_null()) {
        let seconds = value_i64(raw).ok_or_else(invalid_stream_expiry)?;
        let seconds = u64::try_from(seconds).map_err(|_| invalid_stream_expiry())?;
        return now
            .checked_add_secs(seconds)
            .ok_or_else(invalid_stream_expiry);
    }
    now.checked_add_secs(ttl_seconds)
        .ok_or_else(invalid_stream_expiry)
}

fn ensure_metadata_echo(
    provider: ProviderId,
    track_id: &str,
    candidate: &TrackCandidate,
) -> Result<(), ProviderError> {
    if candidate.provider != provider || candidate.provider_track_id != track_id {
        return Err(ProviderError::InvalidResponse {
            provider,
            detail: "provider metadata did not echo the requested track id".to_owned(),
        });
    }
    Ok(())
}

fn map_qobuz_track(item: &Value) -> Option<TrackCandidate> {
    if item.get("streamable").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let provider_track_id = item
        .get("id")
        .and_then(|id| {
            id.as_str()
                .map(str::to_owned)
                .or_else(|| id.as_i64().map(|value| value.to_string()))
        })
        .filter(|id| !id.trim().is_empty())?;
    let title = item.get("title").and_then(Value::as_str)?.trim().to_owned();
    if title.is_empty() {
        return None;
    }
    let version = item
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let title = if version.is_empty()
        || title
            .to_ascii_lowercase()
            .contains(&version.to_ascii_lowercase())
    {
        title
    } else {
        format!("{title} ({version})")
    };
    let artist = item
        .pointer("/performer/name")
        .and_then(Value::as_str)
        .or_else(|| item.pointer("/album/artist/name").and_then(Value::as_str))
        .unwrap_or("")
        .trim()
        .to_owned();
    let album = item
        .pointer("/album/title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|album| !album.is_empty())
        .map(str::to_owned);
    let duration_ms = item
        .get("duration")
        .and_then(value_u64)
        .and_then(|seconds| seconds.checked_mul(1_000));
    let isrc = item
        .get("isrc")
        .and_then(Value::as_str)
        .and_then(|isrc| Isrc::parse(isrc).ok());
    let artwork_url = ["large", "small", "thumbnail"].iter().find_map(|key| {
        item.pointer(&format!("/album/image/{key}"))
            .and_then(Value::as_str)
            .filter(|url| is_http_url(url))
            .map(str::to_owned)
    });
    let max_bit_depth = item.get("maximum_bit_depth").and_then(value_u64);
    let hires_available = item
        .get("hires_streamable")
        .and_then(Value::as_bool)
        .or_else(|| item.get("hires").and_then(Value::as_bool))
        .map(|hires| hires && max_bit_depth.is_none_or(|depth| depth >= 24));

    Some(TrackCandidate {
        provider: ProviderId::Qobuz,
        provider_track_id,
        title,
        artist,
        album,
        duration_ms,
        isrc,
        artwork_url,
        hires_available,
    })
}

fn is_http_url(value: &str) -> bool {
    Url::parse(value)
        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
}

fn value_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|number| u64::try_from(number).ok()))
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

fn value_i64(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

fn value_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn khz_to_hz(value: f64) -> Option<u32> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let hz = if value < 1_000.0 {
        value * 1_000.0
    } else {
        value
    };
    if !(8_000.0..=768_000.0).contains(&hz) {
        return None;
    }
    Some(hz.round() as u32)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn latency_ms(started: f64) -> u32 {
    u32::try_from((crate::monotonic::now_millis() - started).max(0.0) as u64).unwrap_or(u32::MAX)
}

fn backoff(attempt: u32) -> Duration {
    let millis = 500_u64
        .saturating_mul(1_u64 << attempt.saturating_sub(1).min(4))
        .min(8_000);
    Duration::from_millis(millis)
}

struct TokenBucket {
    capacity: f64,
    refill_per_second: f64,
    state: Mutex<BucketState>,
}

struct BucketState {
    tokens: f64,
    last_refill: f64,
}

impl TokenBucket {
    fn new(requests_per_second: u32, burst: u32) -> Self {
        Self {
            capacity: f64::from(burst),
            refill_per_second: f64::from(requests_per_second),
            state: Mutex::new(BucketState {
                tokens: f64::from(burst),
                last_refill: crate::monotonic::now_millis(),
            }),
        }
    }

    async fn acquire(&self) {
        loop {
            let wait = {
                let mut state = self.state.lock().await;
                let now = crate::monotonic::now_millis();
                let elapsed = ((now - state.last_refill).max(0.0)) / 1_000.0;
                state.tokens = (state.tokens + elapsed * self.refill_per_second).min(self.capacity);
                state.last_refill = now;
                if state.tokens >= 1.0 {
                    state.tokens -= 1.0;
                    return;
                }
                let needed = 1.0 - state.tokens;
                Duration::from_secs_f64(needed / self.refill_per_second)
            };
            tokio::time::sleep(wait).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use secrecy::SecretString;
    use serde_json::json;
    use somov_auth::{QobuzAuthConfig, QobuzAuthManager};
    use somov_core::{Clock, ClockError, ManualClock, SharedClock};
    use somov_storage::MemoryTokenStore;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const TEST_NOW: i64 = 1_700_000_000;

    struct SteppingClock {
        seconds: AtomicI64,
        step: i64,
    }

    impl SteppingClock {
        fn new(start: i64, step: i64) -> Self {
            Self {
                seconds: AtomicI64::new(start),
                step,
            }
        }
    }

    impl Clock for SteppingClock {
        fn now(&self) -> Result<UnixTimestamp, ClockError> {
            let value = self.seconds.fetch_add(self.step, Ordering::SeqCst);
            UnixTimestamp::new(value).map_err(|_| ClockError::BeforeUnixEpoch)
        }
    }

    fn auth_config_with(server: &MockServer, token: Option<&str>) -> QobuzAuthConfig {
        let mut config = QobuzAuthConfig::new(
            "app-id",
            SecretString::from("app-secret".to_owned()),
            Some("user-1".to_owned()),
            token.map(|token| SecretString::from(token.to_owned())),
        );
        config.base_url = server.uri();
        config.request_timeout = Duration::from_secs(5);
        config
    }

    fn transport() -> SharedHttpTransport {
        Arc::new(somov_http_reqwest::ReqwestTransport::new().expect("transport"))
    }

    async fn test_provider_with(
        server: &MockServer,
        allow_experimental: bool,
        token: Option<&str>,
    ) -> QobuzProvider {
        let transport = transport();
        let auth_clock: SharedClock = Arc::new(ManualClock::new(TEST_NOW));
        let provider_clock: SharedClock = Arc::new(SteppingClock::new(TEST_NOW, 5));
        let auth = Arc::new(
            QobuzAuthManager::new(
                auth_config_with(server, token),
                Arc::new(MemoryTokenStore::new()),
                Arc::clone(&transport),
                auth_clock,
            )
            .await
            .expect("auth manager"),
        );
        let config = QobuzProviderConfig {
            search_limit: 10,
            allow_experimental,
            requests_per_second: 100,
            burst: 1_000,
            max_concurrency: 8,
            max_retries: 0,
            request_timeout: Duration::from_secs(5),
            signed_url_ttl_seconds: 3_600,
        };
        QobuzProvider::new(auth, config, transport, provider_clock).expect("provider")
    }

    async fn test_provider(server: &MockServer) -> QobuzProvider {
        test_provider_with(server, true, Some("token-1")).await
    }

    fn query() -> TrackQuery {
        TrackQuery::new(
            "Midnight Signal",
            "Example Artist",
            Some("Night Drive".to_owned()),
            Some(242_000),
            None,
        )
        .expect("query")
    }

    fn isrc_query() -> TrackQuery {
        TrackQuery::new(
            "Midnight Signal",
            "Example Artist",
            Some("Night Drive".to_owned()),
            Some(242_000),
            Some(Isrc::parse("USABC2600001").expect("isrc")),
        )
        .expect("query")
    }

    fn unknown_codec_stream() -> ResolvedStream {
        let rendition = AudioRendition::new(
            "application/octet-stream",
            "application/octet-stream",
            Some(16),
            Some(44_100),
            None,
            None,
            false,
            SourceProvenance::Unknown,
        )
        .expect("rendition");
        ResolvedStream::new(
            ProviderId::Qobuz,
            "123",
            "https://cdn.qobuz.com/track.bin",
            ManifestType::None,
            rendition,
        )
        .expect("stream")
    }

    #[test]
    fn format_plan_matches_m0_contract() {
        assert_eq!(format_plan(Quality::Best), vec![27, 7, 6, 5]);
        assert_eq!(format_plan(Quality::Original), vec![27, 7, 6, 5]);
        assert_eq!(format_plan(Quality::HiResLossless), vec![27, 7]);
        assert_eq!(format_plan(Quality::Lossless), vec![6]);
        assert_eq!(format_plan(Quality::High), vec![5]);
        assert_eq!(format_plan(Quality::Low), vec![5]);
        assert_eq!(format_plan(Quality::Normal), vec![5]);
    }

    #[test]
    fn unknown_codec_never_reports_high() {
        let stream = unknown_codec_stream();
        for requested in [Quality::Best, Quality::High, Quality::Low, Quality::Normal] {
            let result = quality_result_for_stream(requested, &stream, 1.0).expect("quality");
            assert_ne!(result.actual, Quality::High, "{requested}");
            assert_eq!(result.actual, Quality::Original);
            assert!(!result.is_lossless);
            assert!(!result.is_hi_res);
            assert_eq!(result.provider_declared, None);
            assert!(
                result
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("unknown"))
            );
        }
    }

    #[test]
    fn known_mp3_with_actual_format_5_reports_high() {
        let rendition = AudioRendition::new(
            "mp3",
            "mp3",
            Some(16),
            Some(44_100),
            None,
            None,
            false,
            SourceProvenance::Unknown,
        )
        .expect("rendition")
        .with_provider_declared(ProviderDeclaredQuality {
            is_lossless: false,
            is_hi_res: false,
            lossy_tier: Some(ProviderLossyTier::High),
        })
        .expect("declared quality");
        let stream = ResolvedStream::new(
            ProviderId::Qobuz,
            "123",
            "https://cdn.qobuz.com/track.mp3",
            ManifestType::None,
            rendition,
        )
        .expect("stream");

        let result = quality_result_for_stream(Quality::Best, &stream, 1.0).expect("quality");
        assert_eq!(result.actual, Quality::High);
        assert_eq!(result.bitrate, None);
        assert!(!result.is_lossless);
        assert!(
            result
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("lossy"))
        );
    }

    #[test]
    fn mime_only_mp3_without_quality_evidence_is_unclassified() {
        let rendition = AudioRendition::new(
            "mp3",
            "mp3",
            Some(16),
            Some(44_100),
            None,
            None,
            false,
            SourceProvenance::Unknown,
        )
        .expect("rendition");
        let stream = ResolvedStream::new(
            ProviderId::Qobuz,
            "123",
            "https://cdn.qobuz.com/track.mp3",
            ManifestType::None,
            rendition,
        )
        .expect("stream");

        let result = quality_result_for_stream(Quality::Best, &stream, 1.0).expect("quality");
        assert_eq!(result.actual, Quality::Original);
        assert!(
            result
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("without audited tier evidence"))
        );
    }

    #[test]
    fn missing_bitrate_does_not_invent_a_quality_tier() {
        let rendition = AudioRendition::new(
            "mp3",
            "mp3",
            Some(16),
            Some(44_100),
            None,
            None,
            false,
            SourceProvenance::Unknown,
        )
        .expect("rendition")
        .with_provider_declared(ProviderDeclaredQuality {
            is_lossless: false,
            is_hi_res: false,
            lossy_tier: Some(ProviderLossyTier::High),
        })
        .expect("declared quality");
        let stream = ResolvedStream::new(
            ProviderId::Qobuz,
            "123",
            "https://cdn.qobuz.com/track.mp3",
            ManifestType::None,
            rendition,
        )
        .expect("stream");

        let result = quality_result_for_stream(Quality::High, &stream, 1.0).expect("quality");
        assert_eq!(result.actual, Quality::High);
        assert_eq!(result.bitrate, None);
    }

    #[test]
    fn signature_has_known_vector() {
        assert_eq!(
            sign_request("secret", 27, "stream", "123", "1700000000"),
            "2d96122065d15f8954d81cc6853c05fe"
        );
    }

    #[tokio::test]
    async fn get_track_maps_metadata() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/get"))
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

        let provider = test_provider(&server).await;
        let candidate = provider.get_track("123").await.expect("metadata");
        assert_eq!(candidate.provider_track_id, "123");
        assert_eq!(candidate.title, "Midnight Signal");
        assert_eq!(candidate.duration_ms, Some(242_000));
    }

    #[tokio::test]
    async fn get_metadata_uses_validated_track_and_echoes_id() {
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

        let provider = test_provider(&server).await;
        let candidate = provider.get_metadata("123").await.expect("metadata");
        assert_eq!(candidate.provider, ProviderId::Qobuz);
        assert_eq!(candidate.provider_track_id, "123");
        assert_eq!(candidate.artist, "Example Artist");
    }

    #[tokio::test]
    async fn get_metadata_rejects_track_id_echo_mismatch() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/get"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": 999,
                "title": "Midnight Signal",
                "performer": { "name": "Example Artist" },
                "duration": 242,
                "streamable": true
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.get_metadata("123").await,
            Err(ProviderError::InvalidResponse {
                provider: ProviderId::Qobuz,
                ..
            })
        ));
    }

    #[test]
    fn default_config_disables_experimental_capabilities() {
        assert!(!QobuzProviderConfig::default().allow_experimental);
    }

    #[tokio::test]
    async fn search_is_disabled_without_experimental_opt_in() {
        let server = MockServer::start().await;
        let provider = test_provider_with(&server, false, Some("token-1")).await;
        assert!(matches!(
            provider.search(&query()).await,
            Err(ProviderError::UnsupportedCapability {
                provider: ProviderId::Qobuz,
                capability: Capability::Search
            })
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
    async fn resolve_is_disabled_without_experimental_opt_in() {
        let server = MockServer::start().await;
        let provider = test_provider_with(&server, false, Some("token-1")).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::UnsupportedCapability {
                provider: ProviderId::Qobuz,
                capability: Capability::FullPlayback
            })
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
    async fn search_requires_auth_after_opt_in() {
        let server = MockServer::start().await;
        let provider = test_provider_with(&server, true, None).await;
        assert!(matches!(
            provider.search(&query()).await,
            Err(ProviderError::AuthRequired { .. })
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
    async fn resolve_requires_auth_after_opt_in() {
        let server = MockServer::start().await;
        let provider = test_provider_with(&server, true, None).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::AuthRequired { .. })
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
    async fn oversized_success_response_is_rejected() {
        let server = MockServer::start().await;
        let body = "x".repeat(MAX_PROVIDER_JSON_BYTES + 1);
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.search(&query()).await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[tokio::test]
    async fn search_maps_qobuz_results() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .and(header("X-User-Auth-Token", "token-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tracks": {
                    "items": [
                        {
                            "id": 123,
                            "title": "Midnight Signal",
                            "version": "",
                            "performer": { "name": "Example Artist" },
                            "album": {
                                "title": "Night Drive",
                                "artist": { "name": "Example Artist" },
                                "image": { "large": "https://static.qobuz.com/cover.jpg" }
                            },
                            "duration": 242,
                            "isrc": "USABC2600001",
                            "streamable": true,
                            "hires_streamable": true,
                            "maximum_bit_depth": 24,
                            "maximum_sampling_rate": 96
                        },
                        {
                            "id": 456,
                            "title": "Unavailable",
                            "streamable": false
                        }
                    ]
                }
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let candidates = provider.search(&query()).await.expect("search");
        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.provider, ProviderId::Qobuz);
        assert_eq!(candidate.provider_track_id, "123");
        assert_eq!(candidate.title, "Midnight Signal");
        assert_eq!(candidate.artist, "Example Artist");
        assert_eq!(candidate.album.as_deref(), Some("Night Drive"));
        assert_eq!(candidate.duration_ms, Some(242_000));
        assert_eq!(
            candidate.isrc.as_ref().map(Isrc::as_str),
            Some("USABC2600001")
        );
        assert_eq!(candidate.hires_available, Some(true));

        let requests = server.received_requests().await.expect("requests");
        let search = requests
            .iter()
            .find(|request| request.url.path() == "/track/search")
            .expect("search request");
        let params: HashMap<String, String> = search.url.query_pairs().into_owned().collect();
        assert_eq!(
            params.get("query"),
            Some(&"Example Artist Midnight Signal".to_owned())
        );
        assert_eq!(params.get("limit"), Some(&"10".to_owned()));
        assert_eq!(params.get("app_id"), Some(&"app-id".to_owned()));
    }

    #[test]
    fn search_text_uses_isrc_when_present() {
        assert_eq!(search_text(&isrc_query()), "USABC2600001");
        assert_eq!(search_text(&query()), "Example Artist Midnight Signal");
    }

    #[test]
    fn search_text_falls_back_to_title_for_artistless_query() {
        let artistless = TrackQuery::new("Midnight Signal", "", None, None, None).expect("query");
        assert_eq!(search_text(&artistless), "Midnight Signal");
    }

    #[tokio::test]
    async fn search_by_isrc_sends_isrc_not_artist_title() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .and(query_param("query", "USABC2600001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tracks": {
                    "items": [
                        {
                            "id": 123,
                            "title": "Midnight Signal",
                            "version": "",
                            "performer": { "name": "Example Artist" },
                            "album": { "title": "Night Drive" },
                            "duration": 242,
                            "isrc": "USABC2600001",
                            "streamable": true
                        },
                        {
                            "id": 456,
                            "title": "Malformed ISRC",
                            "performer": { "name": "Example Artist" },
                            "isrc": "not-an-isrc",
                            "streamable": true
                        }
                    ]
                }
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let candidates = provider.search(&isrc_query()).await.expect("search");
        assert_eq!(candidates.len(), 2);
        assert_eq!(
            candidates[0].isrc.as_ref().map(Isrc::as_str),
            Some("USABC2600001"),
            "the search result must still carry M4-valid ISRC identity"
        );
        assert!(
            candidates[1].isrc.is_none(),
            "the adapter must not fabricate an invalid provider ISRC"
        );

        let requests = server.received_requests().await.expect("requests");
        let search = requests
            .iter()
            .find(|request| request.url.path() == "/track/search")
            .expect("search request");
        let params: HashMap<String, String> = search.url.query_pairs().into_owned().collect();
        assert_eq!(params.get("query"), Some(&"USABC2600001".to_owned()));
        assert_eq!(params.get("limit"), Some(&"10".to_owned()));
    }

    #[tokio::test]
    async fn search_by_isrc_still_requires_experimental_opt_in() {
        let server = MockServer::start().await;
        let provider = test_provider_with(&server, false, Some("token-1")).await;
        assert!(matches!(
            provider.search(&isrc_query()).await,
            Err(ProviderError::UnsupportedCapability {
                provider: ProviderId::Qobuz,
                capability: Capability::Search
            })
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
    async fn isrc_search_does_not_relax_playback_quality_gates() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .and(query_param("query", "USABC2600001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tracks": {
                    "items": [{
                        "id": 123,
                        "title": "Midnight Signal",
                        "performer": { "name": "Example Artist" },
                        "isrc": "USABC2600001",
                        "streamable": true
                    }]
                }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "27"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track-cd.flac",
                "format_id": 27,
                "mime_type": "audio/flac",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "7"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let candidates = provider.search(&isrc_query()).await.expect("search");
        assert_eq!(candidates.len(), 1);
        assert!(matches!(
            provider
                .resolve(&candidates[0].provider_track_id, Quality::HiResLossless)
                .await,
            Err(ProviderError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn resolve_returns_flac_hi_res_and_signs_request() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "27"))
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

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::Best)
            .await
            .expect("stream");
        assert_eq!(stream.provider, ProviderId::Qobuz);
        assert_eq!(stream.track_id, "123");
        assert_eq!(stream.url, "https://cdn.qobuz.com/track.flac");
        assert_eq!(stream.manifest_type, ManifestType::None);
        assert!(stream.rendition.codec_is_lossless);
        assert_eq!(
            stream.rendition.source_provenance,
            SourceProvenance::ProviderDeclared
        );
        assert_eq!(
            stream.rendition.provider_declared,
            Some(ProviderDeclaredQuality {
                is_lossless: true,
                is_hi_res: true,
                lossy_tier: None
            })
        );
        assert!(!stream.rendition.is_lossless);
        assert!(!stream.rendition.is_hi_res);
        assert_eq!(stream.rendition.bit_depth, Some(24));
        assert_eq!(stream.rendition.sample_rate, Some(96_000));
        assert!(stream.expires_at.is_some());
        assert!(!stream.preview);
        assert!(!stream.encrypted);

        let requests = server.received_requests().await.expect("requests");
        let request = requests
            .iter()
            .find(|request| request.url.path() == "/track/getFileUrl")
            .expect("stream request");
        let params: HashMap<String, String> = request.url.query_pairs().into_owned().collect();
        let request_ts = params.get("request_ts").expect("request_ts");
        assert_eq!(request_ts, &TEST_NOW.to_string());
        let expected = sign_request("app-secret", 27, "stream", "123", request_ts);
        assert_eq!(params.get("request_sig"), Some(&expected));
        assert_eq!(params.get("app_id"), Some(&"app-id".to_owned()));
    }

    #[tokio::test]
    async fn resolve_falls_back_when_higher_format_is_missing() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "27"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "7"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "6"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track-cd.flac",
                "format_id": 6,
                "mime_type": "audio/flac",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::Best)
            .await
            .expect("stream");
        assert_eq!(stream.url, "https://cdn.qobuz.com/track-cd.flac");
        assert!(stream.rendition.codec_is_lossless);
        assert_eq!(
            stream.rendition.source_provenance,
            SourceProvenance::ProviderDeclared
        );
        assert_eq!(
            stream.rendition.provider_declared,
            Some(ProviderDeclaredQuality {
                is_lossless: true,
                is_hi_res: false,
                lossy_tier: None
            })
        );
        assert!(!stream.rendition.is_lossless);
        assert!(!stream.rendition.is_hi_res);
        assert_eq!(stream.rendition.bit_depth, Some(16));
        assert_eq!(stream.rendition.sample_rate, Some(44_100));
    }

    #[tokio::test]
    async fn strict_hi_res_does_not_accept_cd_rendition() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "27"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track-cd.flac",
                "format_id": 27,
                "mime_type": "audio/flac",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "7"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::HiResLossless).await,
            Err(ProviderError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn strict_lossless_does_not_accept_lossy_rendition() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "6"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::Lossless).await,
            Err(ProviderError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn strict_lossless_rejects_provider_declared_only_flac() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "6"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track-cd.flac",
                "format_id": 6,
                "mime_type": "audio/flac",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::Lossless).await,
            Err(ProviderError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn lossy_bitrate_uses_response_metadata() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "bitrate": 192_000,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::High)
            .await
            .expect("stream");
        let result = quality_result_for_stream(Quality::High, &stream, 1.0).expect("quality");
        assert_eq!(result.actual, Quality::High);
        assert_eq!(result.bitrate, Some(192_000));
    }

    #[tokio::test]
    async fn lossy_presets_report_identical_actual_quality() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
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

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::High)
            .await
            .expect("stream");
        for requested in [Quality::High, Quality::Low, Quality::Normal] {
            let result = quality_result_for_stream(requested, &stream, 1.0).expect("quality");
            assert_eq!(result.actual, Quality::High);
            assert_eq!(result.bitrate, Some(320_000));
            assert!(!result.is_lossless);
            if requested == Quality::High {
                assert!(result.reason.is_none());
            } else {
                assert!(
                    result
                        .reason
                        .as_deref()
                        .is_some_and(|reason| reason.contains("Actual quality is high")),
                    "requested {requested} must document the actual High tier"
                );
            }
        }
    }

    #[tokio::test]
    async fn provider_declared_flac_reports_original_with_reason() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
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

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::Best)
            .await
            .expect("stream");
        let result = quality_result_for_stream(Quality::Best, &stream, 1.0).expect("quality");
        assert_eq!(result.actual, Quality::Original);
        assert!(!result.is_lossless);
        assert!(!result.is_hi_res);
        assert_eq!(
            result.provider_declared,
            Some(ProviderDeclaredQuality {
                is_lossless: true,
                is_hi_res: true,
                lossy_tier: None
            })
        );
        assert!(
            result
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("unverified"))
        );
    }

    #[tokio::test]
    async fn sample_flag_is_never_returned_as_full_track() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/sample.flac",
                "format_id": 27,
                "mime_type": "audio/flac",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "sample": true,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::PreviewOnly { .. })
        ));
    }

    #[tokio::test]
    async fn sample_range_url_is_never_returned_as_full_track() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/sample.flac?range=20-30",
                "format_id": 27,
                "mime_type": "audio/flac",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::PreviewOnly { .. })
        ));
    }

    #[tokio::test]
    async fn persistent_rate_limit_is_typed() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "7"))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::RateLimited {
                retry_after_seconds: 7,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn unauthorized_triggers_one_refresh_and_retry() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/login"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "user_auth_token": "new-token",
                "user": { "id": "user-1" }
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(header("X-User-Auth-Token", "token-1"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(header("X-User-Auth-Token", "new-token"))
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

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::Best)
            .await
            .expect("stream after refresh");
        assert_eq!(stream.url, "https://cdn.qobuz.com/track.flac");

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
    async fn health_check_without_opt_in_is_local_only() {
        let server = MockServer::start().await;
        let provider = test_provider_with(&server, false, Some("token-1")).await;
        let health = provider.health_check().await.expect("health");
        assert_eq!(health.status, ProviderStatus::Disabled);
        assert!(
            server
                .received_requests()
                .await
                .expect("requests")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn health_check_reports_available() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/user/get"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "user": { "id": "user-1" }
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let health = provider.health_check().await.expect("health");
        assert_eq!(health.status, somov_core::ProviderStatus::Available);
        assert!(health.latency_ms.is_some());
    }

    #[test]
    fn codec_mapping_does_not_fallback_unknown_to_flac() {
        let (codec, container) = qobuz_codec("application/octet-stream", Some(99)).expect("codec");
        assert!(matches!(codec, Codec::Unknown(_)));
        assert!(matches!(container, Container::Unknown(_)));

        let (codec, container) = qobuz_codec("audio/mp4", Some(99)).expect("codec");
        assert!(
            matches!(codec, Codec::Unknown(_)),
            "audio/mp4 is not AAC by itself"
        );
        assert_eq!(container, Container::M4a);

        let (codec, container) = qobuz_codec("audio/ogg", Some(99)).expect("codec");
        assert!(matches!(codec, Codec::Unknown(_)));
        assert_eq!(container, Container::Ogg);

        let (codec, container) = qobuz_codec("", Some(99)).expect("codec");
        assert!(matches!(codec, Codec::Unknown(_)));
        assert!(matches!(container, Container::Unknown(_)));

        let (codec, container) = qobuz_codec("", None).expect("codec");
        assert!(matches!(codec, Codec::Unknown(_)));
        assert!(matches!(container, Container::Unknown(_)));
    }

    #[test]
    fn codec_mapping_uses_declared_format_only_when_mime_is_absent() {
        let (codec, container) = qobuz_codec("", Some(27)).expect("codec");
        assert_eq!(codec, Codec::Flac);
        assert_eq!(container, Container::Flac);

        let (codec, container) = qobuz_codec("", Some(5)).expect("codec");
        assert_eq!(codec, Codec::Mp3);
        assert_eq!(container, Container::Mp3);
    }

    #[test]
    fn valid_mime_identifies_codec_without_format_id() {
        let (codec, container) = qobuz_codec("audio/flac", None).expect("codec");
        assert_eq!(codec, Codec::Flac);
        assert_eq!(container, Container::Flac);
    }

    #[test]
    fn contradictory_codec_metadata_is_rejected() {
        assert!(qobuz_codec("audio/mpeg", Some(27)).is_err());
        assert!(qobuz_codec("audio/flac", Some(5)).is_err());
        assert!(qobuz_codec("audio/mp4", Some(6)).is_err());
    }

    #[test]
    fn provider_declared_provenance_is_not_verified_lossless() {
        assert_eq!(
            qobuz_source_provenance(&Codec::Flac),
            SourceProvenance::ProviderDeclared
        );
        assert!(!qobuz_source_provenance(&Codec::Flac).is_lossless());
        assert_eq!(
            qobuz_source_provenance(&Codec::Mp3),
            SourceProvenance::Unknown
        );
    }

    #[tokio::test]
    async fn unknown_format_is_not_labeled_lossless() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.bin",
                "format_id": 99,
                "mime_type": "application/octet-stream",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::Best)
            .await
            .expect("stream");
        assert!(matches!(stream.rendition.codec, Codec::Unknown(_)));
        assert!(matches!(stream.rendition.container, Container::Unknown(_)));
        assert_eq!(
            stream.rendition.source_provenance,
            SourceProvenance::Unknown
        );
        assert_eq!(stream.rendition.provider_declared, None);
        assert!(!stream.rendition.is_lossless);
        assert!(!stream.rendition.is_hi_res);
    }

    #[tokio::test]
    async fn missing_format_id_and_mime_is_unknown() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.bin",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::Best)
            .await
            .expect("stream");
        assert!(matches!(stream.rendition.codec, Codec::Unknown(_)));
        assert!(matches!(stream.rendition.container, Container::Unknown(_)));
        assert_eq!(stream.rendition.provider_declared, None);
        assert!(!stream.rendition.is_lossless);
        assert!(!stream.rendition.is_hi_res);
    }

    #[tokio::test]
    async fn missing_format_id_uses_valid_mime() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.flac",
                "mime_type": "audio/flac",
                "bit_depth": 24,
                "sampling_rate": 96,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::Best)
            .await
            .expect("stream");
        assert_eq!(stream.rendition.codec, Codec::Flac);
        assert_eq!(stream.rendition.container, Container::Flac);
        assert_eq!(
            stream.rendition.provider_declared,
            Some(ProviderDeclaredQuality {
                is_lossless: true,
                is_hi_res: true,
                lossy_tier: None
            })
        );
        assert!(!stream.rendition.is_lossless);
        assert!(!stream.rendition.is_hi_res);
    }

    #[tokio::test]
    async fn actual_format_from_response_overrides_requested_plan() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "27"))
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

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::Best)
            .await
            .expect("stream");
        assert_eq!(stream.rendition.codec, Codec::Mp3);
        assert_eq!(stream.rendition.container, Container::Mp3);
        assert_eq!(
            stream.rendition.provider_declared,
            Some(ProviderDeclaredQuality {
                is_lossless: false,
                is_hi_res: false,
                lossy_tier: Some(ProviderLossyTier::High)
            })
        );
        assert_eq!(stream.rendition.bitrate, Some(320_000));
        assert!(!stream.rendition.is_lossless);
    }

    #[tokio::test]
    async fn contradictory_format_metadata_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "27"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.flac",
                "format_id": 27,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[tokio::test]
    async fn http_200_status_error_signature_is_configuration() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "status": "error",
                "message": "Invalid Request Signature"
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::Configuration { .. })
        ));
    }

    #[tokio::test]
    async fn http_400_signature_is_configuration_not_not_found() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "message": "Invalid Request Signature"
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::Configuration { .. })
        ));
    }

    #[tokio::test]
    async fn http_error_body_is_sanitized() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(500).set_body_json(json!({
                "message": "failure at https://cdn.example.com/secret?token=abc"
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let error = provider
            .resolve("123", Quality::Best)
            .await
            .expect_err("error");
        let text = error.to_string();
        assert!(!text.contains("cdn.example.com"));
        assert!(!text.contains("token=abc"));
    }

    #[tokio::test]
    async fn entitlement_error_does_not_clear_token() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "message": "subscription required"
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::EntitlementRequired { .. })
        ));

        Mock::given(method("GET"))
            .and(path("/track/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "tracks": { "items": [] }
            })))
            .mount(&server)
            .await;
        provider
            .search(&query())
            .await
            .expect("token must remain usable after entitlement failure");
    }

    #[tokio::test]
    async fn rights_holder_restriction_is_not_an_auth_failure() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.flac",
                "format_id": 27,
                "mime_type": "audio/flac",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": [
                    { "code": "SampleRestrictedByRightHolders" }
                ]
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::Best)
            .await
            .expect("stream");
        assert_eq!(
            stream.rendition.source_provenance,
            SourceProvenance::ProviderDeclared
        );
        assert_eq!(
            stream.rendition.provider_declared,
            Some(ProviderDeclaredQuality {
                is_lossless: true,
                is_hi_res: false,
                lossy_tier: None
            })
        );
        assert!(!stream.rendition.is_lossless);
    }

    #[tokio::test]
    async fn auth_restriction_without_url_is_auth_required() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "format_id": 27,
                "mime_type": "audio/flac",
                "restrictions": [ "Unauthenticated" ]
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::AuthRequired { .. })
        ));
        assert!(matches!(
            provider.search(&query()).await,
            Err(ProviderError::AuthExpired { .. })
        ));
    }

    #[tokio::test]
    async fn future_expiry_is_delivered() {
        let server = MockServer::start().await;
        let expires_at = TEST_NOW + 600;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "expires_at": expires_at,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::High)
            .await
            .expect("stream");
        assert_eq!(stream.expires_at.map(UnixTimestamp::get), Some(expires_at));
    }

    #[tokio::test]
    async fn missing_expiry_uses_fallback_ttl() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::High)
            .await
            .expect("stream");
        assert!(stream.expires_at.expect("fallback expiry").get() > TEST_NOW);
    }

    #[tokio::test]
    async fn already_expired_url_is_rejected_after_bounded_retry() {
        let server = MockServer::start().await;
        let expires_at = TEST_NOW - 60;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "expires_at": expires_at,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::High).await,
            Err(ProviderError::ExpiredStream { .. })
        ));
        let requests = server
            .received_requests()
            .await
            .expect("requests")
            .into_iter()
            .filter(|request| request.url.path() == "/track/getFileUrl")
            .count();
        assert_eq!(requests, 2);
    }

    #[tokio::test]
    async fn expiry_during_request_re_resolves_once() {
        let server = MockServer::start().await;
        let expired = TEST_NOW - 60;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track-old.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "expires_at": expired,
                "restrictions": []
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let fresh = TEST_NOW + 600;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track-fresh.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "expires_at": fresh,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::High)
            .await
            .expect("stream");
        assert_eq!(stream.url, "https://cdn.qobuz.com/track-fresh.mp3");
        let requests = server
            .received_requests()
            .await
            .expect("requests")
            .into_iter()
            .filter(|request| request.url.path() == "/track/getFileUrl")
            .count();
        assert_eq!(requests, 2);
    }

    #[tokio::test]
    async fn malformed_explicit_expiry_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "expires_at": "not-a-number",
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::High).await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[tokio::test]
    async fn malformed_expires_in_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "expires_in": "later",
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::High).await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[tokio::test]
    async fn delayed_expiry_re_resolves_with_fresh_signature() {
        let server = MockServer::start().await;
        let expired = TEST_NOW + 1;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "5"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(2))
                    .set_body_json(json!({
                        "url": "https://cdn.qobuz.com/track-old.mp3",
                        "format_id": 5,
                        "mime_type": "audio/mpeg",
                        "bit_depth": 16,
                        "sampling_rate": 44.1,
                        "expires_at": expired,
                        "restrictions": []
                    })),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let fresh = TEST_NOW + 600;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .and(query_param("format_id", "5"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.qobuz.com/track-fresh.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "expires_at": fresh,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        let stream = provider
            .resolve("123", Quality::High)
            .await
            .expect("stream");
        assert_eq!(stream.url, "https://cdn.qobuz.com/track-fresh.mp3");

        let requests = server.received_requests().await.expect("requests");
        let timestamps: Vec<i64> = requests
            .iter()
            .filter(|request| request.url.path() == "/track/getFileUrl")
            .filter_map(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "request_ts")
                    .and_then(|(_, value)| value.parse().ok())
            })
            .collect();
        assert_eq!(timestamps.len(), 2);
        assert!(timestamps[1] > timestamps[0]);
    }

    #[tokio::test]
    async fn clock_failure_returns_unavailable_without_network() {
        let server = MockServer::start().await;
        let transport = transport();
        let auth_clock: SharedClock = Arc::new(ManualClock::new(TEST_NOW));
        let auth = Arc::new(
            QobuzAuthManager::new(
                auth_config_with(&server, Some("token")),
                Arc::new(MemoryTokenStore::new()),
                Arc::clone(&transport),
                auth_clock,
            )
            .await
            .expect("auth manager"),
        );
        let provider_clock = Arc::new(ManualClock::new(TEST_NOW));
        let provider_clock_shared: SharedClock = Arc::clone(&provider_clock) as SharedClock;
        let provider = QobuzProvider::new(
            auth,
            QobuzProviderConfig {
                allow_experimental: true,
                ..QobuzProviderConfig::default()
            },
            transport,
            provider_clock_shared,
        )
        .expect("provider");

        provider_clock.fail_with(ClockError::Unavailable);
        assert!(matches!(
            provider.resolve("123", Quality::High).await,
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

    #[test]
    fn cdn_host_allowlist_rejects_arbitrary_https_hosts() {
        assert!(validate_cdn_url("https://cdn.qobuz.com/track.mp3").is_ok());
        assert!(validate_cdn_url("https://static.qobuz.com/track.mp3").is_ok());
        assert!(validate_cdn_url("https://qobuz.com/track.mp3").is_ok());
        assert!(validate_cdn_url("https://evil.example/track.mp3").is_err());
        assert!(validate_cdn_url("https://qobuz.com.evil.example/track.mp3").is_err());
        assert!(validate_cdn_url("https://evilqobuz.com/track.mp3").is_err());
        assert!(validate_cdn_url("https://cdn.qobuz.com.evil/track.mp3").is_err());
    }

    #[tokio::test]
    async fn arbitrary_cdn_host_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://cdn.example.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::High).await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[tokio::test]
    async fn cdn_url_must_be_https_and_credential_free() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "http://cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::High).await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[tokio::test]
    async fn cdn_url_rejects_userinfo() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/getFileUrl"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "url": "https://user:pass@cdn.qobuz.com/track.mp3",
                "format_id": 5,
                "mime_type": "audio/mpeg",
                "bit_depth": 16,
                "sampling_rate": 44.1,
                "restrictions": []
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.resolve("123", Quality::High).await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[tokio::test]
    async fn api_redirect_is_not_followed() {
        let target = MockServer::start().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/track/search"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", format!("{}/steal", target.uri())),
            )
            .mount(&server)
            .await;

        let provider = test_provider(&server).await;
        assert!(matches!(
            provider.search(&query()).await,
            Err(ProviderError::InvalidResponse { .. })
        ));
        assert!(
            target
                .received_requests()
                .await
                .expect("requests")
                .is_empty()
        );
    }
}
