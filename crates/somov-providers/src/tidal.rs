//! Tidal catalogue adapter (official TIDAL API v2).
//!
//! M3 implements Client Credentials authentication plus catalogue search and
//! track metadata only. TIDAL full playback remains hard-disabled. This module
//! never calls playback/manifest endpoints.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use secrecy::ExposeSecret;
use serde_json::Value;
use tokio::sync::Mutex;

use somov_auth::tidal::TidalAuthManager;
use somov_core::{
    AudioProvider, Capability, Isrc, ProviderCapabilities, ProviderError, ProviderHealth,
    ProviderId, ProviderStatus, Quality, ResolvedStream, TrackCandidate, TrackQuery,
};
use somov_http::{HttpRequest, HttpTransportError, SharedHttpTransport, StatusCode, Url, header};

/// Maximum TIDAL search result we hydrate per call.
pub const MAX_TIDAL_SEARCH_LIMIT: usize = 25;

const MAX_PROVIDER_JSON_BYTES: usize = 512 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;

/// Runtime settings for the Tidal catalogue adapter.
#[derive(Debug, Clone)]
pub struct TidalProviderConfig {
    /// Experimental opt-in. Defaults to false.
    pub allow_experimental: bool,
    /// Optional ISO 3166-1 alpha-2 country code.
    pub country_code: Option<String>,
    /// Maximum tracks hydrated per search.
    pub search_limit: usize,
    /// Sustained request rate.
    pub requests_per_second: u32,
    /// Burst capacity.
    pub burst: u32,
    /// Retry attempts for transient failures.
    pub max_retries: u32,
    /// HTTP timeout.
    pub request_timeout: Duration,
}

impl Default for TidalProviderConfig {
    fn default() -> Self {
        Self {
            allow_experimental: false,
            country_code: None,
            search_limit: 10,
            requests_per_second: 5,
            burst: 10,
            max_retries: 2,
            request_timeout: Duration::from_secs(15),
        }
    }
}

impl TidalProviderConfig {
    /// Validates adapter settings.
    pub fn validate(&self) -> Result<(), ProviderError> {
        if !(1..=MAX_TIDAL_SEARCH_LIMIT).contains(&self.search_limit) {
            return Err(configuration_error(format!(
                "search_limit must be between 1 and {MAX_TIDAL_SEARCH_LIMIT}"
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
        if self.max_retries > 3 {
            return Err(configuration_error("max_retries must be at most 3"));
        }
        if self.request_timeout.is_zero() || self.request_timeout > Duration::from_secs(120) {
            return Err(configuration_error(
                "request_timeout must be greater than zero and at most 120 seconds",
            ));
        }
        if let Some(country) = &self.country_code {
            let valid =
                country.len() == 2 && country.bytes().all(|byte| byte.is_ascii_alphabetic());
            if !valid {
                return Err(configuration_error(
                    "country_code must be a two-letter ISO 3166-1 alpha-2 code",
                ));
            }
        }
        Ok(())
    }
}

fn configuration_error(detail: impl Into<String>) -> ProviderError {
    ProviderError::Configuration {
        provider: ProviderId::Tidal,
        detail: detail.into(),
    }
}

/// Catalogue quality metadata. This is **not** a playback rendition and never
/// becomes an `AudioRendition`/`QualityResult`.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct TidalCatalogueQuality {
    /// Raw `mediaTags` from the TIDAL resource.
    pub media_tags: Vec<String>,
    /// Provider catalogue declares a lossless rendition.
    pub declares_lossless: bool,
    /// Provider catalogue declares a Hi-Res rendition.
    pub declares_hi_res: bool,
    /// Provider catalogue declares an immersive (Atmos) rendition.
    pub declares_atmos: bool,
}

impl TidalCatalogueQuality {
    /// Builds catalogue quality from `mediaTags`.
    #[must_use]
    pub fn from_tags(tags: &[String]) -> Self {
        let upper: Vec<String> = tags.iter().map(|tag| tag.to_ascii_uppercase()).collect();
        let declares_lossless = upper.iter().any(|tag| tag.contains("LOSSLESS"));
        let declares_hi_res = upper
            .iter()
            .any(|tag| tag.contains("HIRES_LOSSLESS") || tag.contains("HI_RES"));
        let declares_atmos = upper.iter().any(|tag| tag.contains("ATMOS"));
        Self {
            media_tags: tags.to_vec(),
            declares_lossless,
            declares_hi_res,
            declares_atmos,
        }
    }
}

/// Provider-specific catalogue track with quality metadata separated from
/// playback quality.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TidalCatalogueTrack {
    /// TIDAL track id.
    pub id: String,
    /// Track title.
    pub title: String,
    /// Artist names.
    pub artists: Vec<String>,
    /// Album title.
    pub album: Option<String>,
    /// Duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// ISRC, when present and valid.
    pub isrc: Option<Isrc>,
    /// Album artwork URL, when included by the API.
    pub artwork_url: Option<String>,
    /// Catalogue quality declarations.
    pub quality: TidalCatalogueQuality,
}

impl TidalCatalogueTrack {
    /// Converts to the generic candidate model. Catalogue quality is only a
    /// metadata hint, never playback support.
    #[must_use]
    pub fn to_candidate(&self) -> TrackCandidate {
        TrackCandidate {
            provider: ProviderId::Tidal,
            provider_track_id: self.id.clone(),
            title: self.title.clone(),
            artist: self.artists.join(", "),
            album: self.album.clone(),
            duration_ms: self.duration_ms,
            isrc: self.isrc.clone(),
            artwork_url: self.artwork_url.clone(),
            hires_available: if self.quality.media_tags.is_empty() {
                None
            } else {
                Some(self.quality.declares_hi_res)
            },
        }
    }
}

/// One catalogue search page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TidalCataloguePage {
    /// Search result resource id.
    pub search_id: String,
    /// Tracks on this page.
    pub tracks: Vec<TidalCatalogueTrack>,
    /// Opaque cursor for the next page.
    pub next_cursor: Option<String>,
}

/// Tidal catalogue adapter.
pub struct TidalProvider {
    auth: Arc<TidalAuthManager>,
    transport: SharedHttpTransport,
    config: TidalProviderConfig,
    capabilities: ProviderCapabilities,
    throttle: TidalThrottle,
}

impl TidalProvider {
    /// Creates a Tidal catalogue adapter.
    ///
    /// The caller supplies the HTTP transport. Wall-clock decisions for Tidal
    /// token acquisition and refresh are owned by the injected clock in
    /// `TidalAuthManager`; the catalogue adapter itself has no direct wall-clock
    /// read in this milestone.
    pub fn new(
        auth: Arc<TidalAuthManager>,
        config: TidalProviderConfig,
        transport: SharedHttpTransport,
    ) -> Result<Self, ProviderError> {
        config.validate()?;
        Ok(Self {
            auth,
            transport,
            throttle: TidalThrottle::new(config.requests_per_second, config.burst),
            config,
            capabilities: ProviderCapabilities::tidal_baseline(),
        })
    }

    /// Current adapter settings.
    #[must_use]
    pub fn config(&self) -> &TidalProviderConfig {
        &self.config
    }

    /// Account/entitlement status. Client Credentials has no user context, so
    /// subscription and streaming entitlement are unsupported/unknown.
    pub async fn account_status(&self) -> Result<somov_auth::TidalAccountStatus, ProviderError> {
        self.auth.account_status().await
    }

    fn ensure_search_capability(&self) -> Result<(), ProviderError> {
        if self
            .capabilities
            .search_allowed(self.config.allow_experimental)
        {
            Ok(())
        } else {
            Err(ProviderError::UnsupportedCapability {
                provider: ProviderId::Tidal,
                capability: Capability::Search,
            })
        }
    }

    /// Searches the catalogue and returns provider-specific quality metadata.
    pub async fn search_catalogue(
        &self,
        query: &TrackQuery,
    ) -> Result<TidalCataloguePage, ProviderError> {
        self.ensure_search_capability()?;
        let query_text = search_text(query);
        if query_text.is_empty() {
            return Err(ProviderError::NotFound {
                provider: ProviderId::Tidal,
                detail: "empty Tidal search query".to_owned(),
            });
        }

        let mut params = vec![
            ("filter[query]", query_text),
            ("include", "tracks".to_owned()),
        ];
        if let Some(country) = &self.config.country_code {
            params.push(("countryCode", country.clone()));
        }
        let value = self.request_json("searchResults", &params).await?;
        let search = value
            .get("data")
            .and_then(Value::as_array)
            .and_then(|items| {
                items
                    .iter()
                    .find(|item| item.get("type").and_then(Value::as_str) == Some("searchResults"))
            })
            .ok_or_else(|| ProviderError::InvalidResponse {
                provider: ProviderId::Tidal,
                detail: "Tidal search returned no searchResults resource".to_owned(),
            })?;
        let search_id = search
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let track_ids = relationship_ids(search, "tracks");
        let next_cursor = search
            .get("relationships")
            .and_then(|relationships| relationships.get("tracks"))
            .and_then(|tracks| tracks.get("links"))
            .and_then(|links| links.get("next"))
            .and_then(Value::as_str)
            .and_then(cursor_from_link);
        let tracks = self.hydrate_tracks(track_ids).await?;
        Ok(TidalCataloguePage {
            search_id,
            tracks,
            next_cursor,
        })
    }

    /// Fetches a subsequent page with an opaque cursor.
    pub async fn search_catalogue_page(
        &self,
        search_id: &str,
        cursor: Option<&str>,
    ) -> Result<TidalCataloguePage, ProviderError> {
        self.ensure_search_capability()?;
        if search_id.trim().is_empty() {
            return Err(ProviderError::NotFound {
                provider: ProviderId::Tidal,
                detail: "empty Tidal search id".to_owned(),
            });
        }
        let path = format!("searchResults/{search_id}/relationships/tracks");
        let mut params = vec![("include", "tracks".to_owned())];
        if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
            params.push(("page[cursor]", cursor.to_owned()));
        }
        if let Some(country) = &self.config.country_code {
            params.push(("countryCode", country.clone()));
        }
        let value = self.request_json(&path, &params).await?;
        let track_ids = value
            .get("data")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("id").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let next_cursor = value
            .get("links")
            .and_then(|links| links.get("next"))
            .and_then(Value::as_str)
            .and_then(cursor_from_link);
        let tracks = self.hydrate_tracks(track_ids).await?;
        Ok(TidalCataloguePage {
            search_id: search_id.to_owned(),
            tracks,
            next_cursor,
        })
    }

    /// Fetches one catalogue track with artists/album metadata.
    pub async fn get_catalogue_track(
        &self,
        track_id: &str,
    ) -> Result<TidalCatalogueTrack, ProviderError> {
        self.ensure_search_capability()?;
        if track_id.trim().is_empty() {
            return Err(ProviderError::NotFound {
                provider: ProviderId::Tidal,
                detail: "empty Tidal track id".to_owned(),
            });
        }
        let path = format!("tracks/{track_id}");
        let mut params = vec![("include", "artists,albums.coverArt".to_owned())];
        if let Some(country) = &self.config.country_code {
            params.push(("countryCode", country.clone()));
        }
        let value = self.request_json(&path, &params).await?;
        let included = included_map(&value);
        let resource = value
            .get("data")
            .ok_or_else(|| ProviderError::InvalidResponse {
                provider: ProviderId::Tidal,
                detail: "Tidal track response has no data".to_owned(),
            })?;
        parse_catalogue_track(resource, &included).ok_or_else(|| ProviderError::InvalidResponse {
            provider: ProviderId::Tidal,
            detail: "Tidal track metadata is incomplete".to_owned(),
        })
    }

    async fn hydrate_tracks(
        &self,
        track_ids: Vec<String>,
    ) -> Result<Vec<TidalCatalogueTrack>, ProviderError> {
        let mut tracks = Vec::new();
        for track_id in track_ids.into_iter().take(self.config.search_limit) {
            match self.get_catalogue_track(&track_id).await {
                Ok(track) => tracks.push(track),
                Err(ProviderError::NotFound { .. }) => {}
                Err(ProviderError::GeoRestricted { .. }) => {
                    return Err(ProviderError::GeoRestricted {
                        provider: ProviderId::Tidal,
                    });
                }
                Err(error) => return Err(error),
            }
        }
        Ok(tracks)
    }

    #[allow(clippy::too_many_lines)]
    async fn request_json(
        &self,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<Value, ProviderError> {
        let base_url = Url::parse(&format!(
            "{}/{}",
            self.auth.api_base_url().trim_end_matches('/'),
            path
        ))
        .map_err(|_| configuration_error("TIDAL API URL is invalid"))?;
        let query: Vec<(String, String)> = params
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect();
        let mut token = Some(self.auth.ensure_token().await?);
        let mut attempt = 0_u32;
        let mut auth_retried = false;

        loop {
            self.throttle.acquire().await;
            let mut request = HttpRequest::get(base_url.clone())
                .with_timeout(self.config.request_timeout)
                .with_max_response_body_bytes(MAX_PROVIDER_JSON_BYTES)
                .with_error_body_prefix_bytes(MAX_ERROR_BODY_BYTES)
                .try_header(header::ACCEPT, "application/vnd.api+json")
                .map_err(|_| configuration_error("TIDAL request header is invalid"))?
                .try_header(header::USER_AGENT, self.auth.user_agent())
                .map_err(|_| configuration_error("TIDAL request header is invalid"))?
                .with_query_pairs(query.clone());
            if let Some(token) = &token {
                request = request
                    .try_sensitive_bearer_auth(token.expose_secret())
                    .map_err(|_| configuration_error("TIDAL request header is invalid"))?;
            }

            let response = match self.transport.execute(request).await {
                Ok(response) => response,
                Err(error) => {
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
                return serde_json::from_slice(&response.body).map_err(|_| {
                    ProviderError::InvalidResponse {
                        provider: ProviderId::Tidal,
                        detail: "TIDAL returned non-JSON".to_owned(),
                    }
                });
            }

            let retry_after = response.retry_after_seconds();
            let body = response.body_text();
            let classified = classify_http_error(status, &body, retry_after);

            if status == StatusCode::UNAUTHORIZED && !auth_retried {
                self.auth.force_refresh().await?;
                token = Some(self.auth.ensure_token().await?);
                auth_retried = true;
                continue;
            }
            if status == StatusCode::UNAUTHORIZED {
                self.auth.mark_auth_failure().await;
                return Err(ProviderError::AuthExpired {
                    provider: ProviderId::Tidal,
                });
            }
            if status == StatusCode::TOO_MANY_REQUESTS {
                if attempt < self.config.max_retries {
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(Duration::from_secs(retry_after)).await;
                    continue;
                }
                return Err(classified);
            }
            if status.is_server_error() {
                if attempt < self.config.max_retries {
                    attempt = attempt.saturating_add(1);
                    tokio::time::sleep(backoff(attempt)).await;
                    continue;
                }
                return Err(classified);
            }
            return Err(classified);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
impl AudioProvider for TidalProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Tidal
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
        let mut params = vec![
            ("filter[query]", "soMovHealth".to_owned()),
            ("include", "tracks".to_owned()),
        ];
        if let Some(country) = &self.config.country_code {
            params.push(("countryCode", country.clone()));
        }
        match self.request_json("searchResults", &params).await {
            Ok(_) => Ok(ProviderHealth::available(latency_ms(started))),
            Err(error) if error.is_auth_error() => Err(error),
            Err(ProviderError::RateLimited { .. }) => Ok(ProviderHealth::degraded(
                Some(latency_ms(started)),
                "TIDAL is rate limiting this server",
            )),
            Err(_) => Ok(ProviderHealth::unavailable(
                "TIDAL is temporarily unavailable",
            )),
        }
    }

    async fn search(&self, query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError> {
        let page = self.search_catalogue(query).await?;
        let mut candidates = Vec::new();
        for track in page.tracks {
            let candidate = track.to_candidate();
            if candidate.validate().is_ok() {
                candidates.push(candidate);
            }
        }
        Ok(candidates)
    }

    async fn get_metadata(&self, track_id: &str) -> Result<TrackCandidate, ProviderError> {
        let track = self.get_catalogue_track(track_id).await?;
        let candidate = track.to_candidate();
        candidate
            .validate()
            .map_err(|_| ProviderError::InvalidResponse {
                provider: ProviderId::Tidal,
                detail: "TIDAL returned invalid track metadata".to_owned(),
            })?;
        ensure_metadata_echo(ProviderId::Tidal, track_id, &candidate)?;
        Ok(candidate)
    }

    async fn resolve(
        &self,
        _track_id: &str,
        _quality: Quality,
    ) -> Result<ResolvedStream, ProviderError> {
        // M3 is catalogue-only. TIDAL playback is hard-disabled in core and the
        // adapter intentionally contains no playback path.
        self.capabilities
            .ensure_playback(ProviderId::Tidal, self.config.allow_experimental)?;
        Err(ProviderError::UnsupportedCapability {
            provider: ProviderId::Tidal,
            capability: Capability::FullPlayback,
        })
    }

    async fn refresh_auth(&self) -> Result<(), ProviderError> {
        self.auth.force_refresh().await
    }
}

fn search_text(query: &TrackQuery) -> String {
    let artist = query.artist.trim();
    let title = query.title.trim();
    if artist.is_empty() {
        title.to_owned()
    } else {
        format!("{artist} {title}")
    }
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

fn classify_http_error(status: StatusCode, body: &str, retry_after: u64) -> ProviderError {
    let detail = jsonapi_error_detail(body);
    let lower = detail.to_ascii_lowercase();
    if lower.contains("country") || lower.contains("territor") {
        return ProviderError::GeoRestricted {
            provider: ProviderId::Tidal,
        };
    }
    match status {
        StatusCode::UNAUTHORIZED => ProviderError::AuthExpired {
            provider: ProviderId::Tidal,
        },
        StatusCode::FORBIDDEN => ProviderError::EntitlementRequired {
            provider: ProviderId::Tidal,
            detail: "TIDAL account/client is not entitled to this resource".to_owned(),
        },
        StatusCode::NOT_FOUND => ProviderError::NotFound {
            provider: ProviderId::Tidal,
            detail: "TIDAL has no matching resource".to_owned(),
        },
        StatusCode::TOO_MANY_REQUESTS => ProviderError::RateLimited {
            provider: ProviderId::Tidal,
            retry_after_seconds: retry_after,
        },
        StatusCode::BAD_REQUEST => ProviderError::InvalidResponse {
            provider: ProviderId::Tidal,
            detail: "TIDAL rejected the catalogue request".to_owned(),
        },
        status if status.is_server_error() => ProviderError::Unavailable {
            provider: ProviderId::Tidal,
            detail: format!("TIDAL returned HTTP {}", status.as_u16()),
        },
        status => ProviderError::InvalidResponse {
            provider: ProviderId::Tidal,
            detail: format!("TIDAL returned HTTP {}", status.as_u16()),
        },
    }
}

fn jsonapi_error_detail(body: &str) -> String {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    parsed
        .as_ref()
        .and_then(|value| value.get("errors"))
        .and_then(Value::as_array)
        .and_then(|errors| errors.first())
        .and_then(|error| error.get("detail").or_else(|| error.get("title")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn response_too_large() -> ProviderError {
    ProviderError::InvalidResponse {
        provider: ProviderId::Tidal,
        detail: "TIDAL response exceeded the configured size limit".to_owned(),
    }
}

fn transport_error(error: HttpTransportError) -> ProviderError {
    match error {
        HttpTransportError::Timeout => ProviderError::Unavailable {
            provider: ProviderId::Tidal,
            detail: "TIDAL request timed out".to_owned(),
        },
        HttpTransportError::Network => ProviderError::Unavailable {
            provider: ProviderId::Tidal,
            detail: "could not reach TIDAL API".to_owned(),
        },
        HttpTransportError::ResponseTooLarge => response_too_large(),
        HttpTransportError::InvalidRequest
        | HttpTransportError::InvalidUrl
        | HttpTransportError::InvalidHeaders
        | HttpTransportError::Configuration
        | HttpTransportError::UnsupportedOperation => {
            configuration_error("TIDAL HTTP transport is misconfigured")
        }
    }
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

fn included_map(value: &Value) -> HashMap<(String, String), &Value> {
    value
        .get("included")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let resource_type = item.get("type").and_then(Value::as_str)?;
                    let id = item.get("id").and_then(Value::as_str)?;
                    Some(((resource_type.to_owned(), id.to_owned()), item))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn relationship_ids(resource: &Value, name: &str) -> Vec<String> {
    resource
        .get("relationships")
        .and_then(|relationships| relationships.get(name))
        .and_then(|relationship| relationship.get("data"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("id").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[allow(clippy::too_many_lines)]
fn parse_catalogue_track(
    resource: &Value,
    included: &HashMap<(String, String), &Value>,
) -> Option<TidalCatalogueTrack> {
    if resource.get("type").and_then(Value::as_str) != Some("tracks") {
        return None;
    }
    let id = resource.get("id").and_then(Value::as_str)?.to_owned();
    let attributes = resource.get("attributes")?;
    let title = attributes
        .get("title")
        .and_then(Value::as_str)?
        .trim()
        .to_owned();
    if title.is_empty() {
        return None;
    }
    let version = attributes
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
    let duration_ms = attributes
        .get("duration")
        .and_then(Value::as_str)
        .and_then(parse_iso8601_duration_ms);
    let isrc = attributes
        .get("isrc")
        .and_then(Value::as_str)
        .and_then(|isrc| Isrc::parse(isrc).ok());
    let media_tags: Vec<String> = attributes
        .get("mediaTags")
        .and_then(Value::as_array)
        .map(|tags| {
            tags.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let artists = relationship_ids(resource, "artists")
        .into_iter()
        .filter_map(|artist_id| {
            included
                .get(&("artists".to_owned(), artist_id))
                .and_then(|artist| artist.get("attributes"))
                .and_then(|attributes| attributes.get("name"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect();

    let album_id = relationship_ids(resource, "albums").into_iter().next();
    let album_resource = album_id
        .as_ref()
        .and_then(|album_id| included.get(&("albums".to_owned(), album_id.clone())));
    let album = album_resource
        .and_then(|album| album.get("attributes"))
        .and_then(|attributes| attributes.get("title"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let album_media_tags = album_resource
        .and_then(|album| album.get("attributes"))
        .and_then(|attributes| attributes.get("mediaTags"))
        .and_then(Value::as_array)
        .map(|tags| {
            tags.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let artwork_url = album_resource
        .map(|album| relationship_ids(album, "coverArt"))
        .unwrap_or_default()
        .into_iter()
        .find_map(|artwork_id| {
            included
                .get(&("artworks".to_owned(), artwork_id))
                .and_then(|artwork| artwork.get("attributes"))
                .and_then(|attributes| attributes.get("files"))
                .and_then(Value::as_array)
                .and_then(|files| files.first())
                .and_then(|file| file.get("href"))
                .and_then(Value::as_str)
                .filter(|url| is_https_url(url))
                .map(str::to_owned)
        });

    let mut tags = media_tags;
    for tag in album_media_tags {
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    let quality = TidalCatalogueQuality::from_tags(&tags);

    Some(TidalCatalogueTrack {
        id,
        title,
        artists,
        album,
        duration_ms,
        isrc,
        artwork_url,
        quality,
    })
}

fn is_https_url(value: &str) -> bool {
    Url::parse(value).is_ok_and(|url| url.scheme() == "https" && url.host().is_some())
}

fn parse_iso8601_duration_ms(value: &str) -> Option<u64> {
    let value = value.trim();
    let mut chars = value.chars();
    if chars.next()? != 'P' {
        return None;
    }
    let mut total_ms = 0_u64;
    let mut number = 0_u64;
    let mut in_time = false;
    let mut saw_unit = false;
    for character in chars {
        if character == 'T' {
            in_time = true;
            continue;
        }
        if let Some(digit) = character.to_digit(10) {
            number = number.checked_mul(10)?.checked_add(u64::from(digit))?;
            continue;
        }
        let multiplier = match character {
            'D' => 86_400_000_u64,
            'H' if in_time => 3_600_000,
            'M' if in_time => 60_000,
            'S' if in_time => 1_000,
            _ => return None,
        };
        total_ms = total_ms.checked_add(number.checked_mul(multiplier)?)?;
        number = 0;
        saw_unit = true;
    }
    if number != 0 {
        return None;
    }
    saw_unit.then_some(total_ms)
}

fn cursor_from_link(link: &str) -> Option<String> {
    let url = Url::parse(&format!("https://placeholder{link}")).ok()?;
    url.query_pairs()
        .find(|(key, _)| key == "page[cursor]")
        .map(|(_, value)| value.into_owned())
}

struct TidalThrottle {
    capacity: f64,
    refill_per_second: f64,
    state: Mutex<ThrottleState>,
}

struct ThrottleState {
    tokens: f64,
    last_refill: f64,
}

impl TidalThrottle {
    fn new(requests_per_second: u32, burst: u32) -> Self {
        Self {
            capacity: f64::from(burst),
            refill_per_second: f64::from(requests_per_second),
            state: Mutex::new(ThrottleState {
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
    use std::sync::Arc;

    use secrecy::SecretString;
    use serde_json::json;
    use somov_auth::{TidalAuthConfig, TidalAuthManager, TidalTokenRecord};
    use somov_core::{ManualClock, SharedClock, UnixTimestamp};
    use somov_storage::{MemoryTokenStore, TokenStore, WriteCondition};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};
    use zeroize::Zeroizing;

    use super::*;

    fn token_record() -> TidalTokenRecord {
        TidalTokenRecord {
            access_token: Zeroizing::new("tidal-token".to_owned()),
            expires_at: UnixTimestamp::new(4_000_000_000).expect("positive"),
            token_type: "Bearer".to_owned(),
            scope: String::new(),
            updated_at: UnixTimestamp::new(1_000).expect("positive"),
        }
    }

    fn transport() -> SharedHttpTransport {
        Arc::new(somov_http_reqwest::ReqwestTransport::new().expect("transport"))
    }

    async fn test_provider(server: &MockServer, allow_experimental: bool) -> TidalProvider {
        let mut auth_config =
            TidalAuthConfig::new("client-id", SecretString::from("client-secret".to_owned()));
        auth_config.auth_base_url = server.uri();
        auth_config.api_base_url = server.uri();
        auth_config.request_timeout = Duration::from_secs(5);
        let transport = transport();
        let clock: SharedClock = Arc::new(ManualClock::new(1_000_000));
        let store = Arc::new(MemoryTokenStore::new());
        let key = TidalTokenRecord::storage_key("client-id").expect("storage key");
        store
            .save(
                &key,
                token_record().encode().expect("encode token"),
                WriteCondition::InsertOnly,
            )
            .await
            .expect("seed token");
        let auth = Arc::new(
            TidalAuthManager::new(auth_config, store, Arc::clone(&transport), clock)
                .await
                .expect("auth manager"),
        );
        let config = TidalProviderConfig {
            allow_experimental,
            country_code: Some("US".to_owned()),
            search_limit: 5,
            requests_per_second: 100,
            burst: 1_000,
            max_retries: 0,
            request_timeout: Duration::from_secs(5),
        };
        TidalProvider::new(auth, config, transport).expect("provider")
    }

    async fn mount_search(server: &MockServer, track_ids: &[&str], next: Option<&str>) {
        let data: Vec<Value> = track_ids
            .iter()
            .map(|id| json!({"type": "tracks", "id": id}))
            .collect();
        let links = match next {
            Some(next) => json!({"next": next}),
            None => json!({}),
        };
        Mock::given(method("GET"))
            .and(path("/searchResults"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{
                    "type": "searchResults",
                    "id": "s1",
                    "relationships": {
                        "tracks": { "data": data, "links": links }
                    }
                }],
                "links": { "self": "/searchResults" }
            })))
            .mount(server)
            .await;
    }

    async fn mount_track(server: &MockServer, id: &str, media_tag: &str) {
        Mock::given(method("GET"))
            .and(path(format!("/tracks/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "type": "tracks",
                    "id": id,
                    "attributes": {
                        "title": "Midnight Signal",
                        "version": "",
                        "duration": "PT4M2S",
                        "isrc": "USABC2600001",
                        "mediaTags": [media_tag]
                    },
                    "relationships": {
                        "artists": { "data": [{ "type": "artists", "id": "a1" }] },
                        "albums": { "data": [{ "type": "albums", "id": "al1" }] }
                    }
                },
                "included": [
                    { "type": "artists", "id": "a1", "attributes": { "name": "Example Artist" } },
                    {
                        "type": "albums",
                        "id": "al1",
                        "attributes": { "title": "Night Drive", "mediaTags": [media_tag] },
                        "relationships": {
                            "coverArt": { "data": [{ "type": "artworks", "id": "art1" }] }
                        }
                    },
                    {
                        "type": "artworks",
                        "id": "art1",
                        "attributes": {
                            "files": [{ "href": "https://resources.tidal.com/cover.jpg" }]
                        }
                    }
                ]
            })))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn search_disabled_without_opt_in_makes_no_request() {
        let server = MockServer::start().await;
        let provider = test_provider(&server, false).await;
        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");
        assert!(matches!(
            provider.search(&query).await,
            Err(ProviderError::UnsupportedCapability {
                capability: Capability::Search,
                ..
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
    async fn resolve_remains_hard_disabled_without_http() {
        let server = MockServer::start().await;
        let provider = test_provider(&server, true).await;
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::UnsupportedCapability {
                capability: Capability::FullPlayback,
                ..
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

    const ALL_QUALITIES: [Quality; 7] = [
        Quality::Best,
        Quality::Original,
        Quality::HiResLossless,
        Quality::Lossless,
        Quality::High,
        Quality::Low,
        Quality::Normal,
    ];

    fn assert_sanitized_full_playback_veto(error: &ProviderError) {
        assert!(
            matches!(
                error,
                ProviderError::UnsupportedCapability {
                    provider: ProviderId::Tidal,
                    capability: Capability::FullPlayback,
                }
            ),
            "expected the Tidal full-playback veto, got {error:?}"
        );
        let rendered = error.to_string();
        assert_eq!(rendered, "Tidal does not support full playback");
        for marker in ["http", "://", ".com", "resources.tidal"] {
            assert!(
                !rendered.contains(marker),
                "the veto must not return a provider request or URL ({marker}): {rendered}"
            );
        }
    }

    #[tokio::test]
    async fn resolve_vetoes_every_quality_with_and_without_experimental_opt_in() {
        for allow_experimental in [false, true] {
            let server = MockServer::start().await;
            let provider = test_provider(&server, allow_experimental).await;
            for quality in ALL_QUALITIES {
                let Err(error) = provider.resolve("123", quality).await else {
                    panic!("Tidal full playback must stay vetoed for {quality}");
                };
                assert_sanitized_full_playback_veto(&error);
            }
            assert!(
                server
                    .received_requests()
                    .await
                    .expect("requests")
                    .is_empty(),
                "the Tidal playback veto must not issue a provider request"
            );
        }
    }

    #[tokio::test]
    async fn forged_hi_res_catalogue_keeps_catalogue_available_and_vetoes_all_qualities() {
        let server = MockServer::start().await;
        mount_search(&server, &["123"], None).await;
        mount_track(&server, "123", "HIRES_LOSSLESS").await;
        let provider = test_provider(&server, true).await;

        let forged_track = TidalCatalogueTrack {
            id: "forged".to_owned(),
            title: "Forged Hi-Res".to_owned(),
            artists: vec!["Forged Artist".to_owned()],
            album: Some("Forged Album".to_owned()),
            duration_ms: Some(180_000),
            isrc: None,
            artwork_url: None,
            quality: TidalCatalogueQuality {
                media_tags: vec!["HIRES_LOSSLESS".to_owned(), "LOSSLESS".to_owned()],
                declares_lossless: true,
                declares_hi_res: true,
                declares_atmos: true,
            },
        };
        assert_eq!(forged_track.to_candidate().hires_available, Some(true));

        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");
        let page = provider.search_catalogue(&query).await.expect("catalogue");
        assert_eq!(page.tracks.len(), 1);
        assert!(page.tracks[0].quality.declares_lossless);
        assert!(page.tracks[0].quality.declares_hi_res);

        let candidates = provider.search(&query).await.expect("search");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].hires_available, Some(true));

        let metadata = provider.get_metadata("123").await.expect("metadata");
        assert_eq!(metadata.provider_track_id, "123");
        assert_eq!(metadata.hires_available, Some(true));
        assert!(provider.capabilities().search_allowed(true));
        assert!(
            !provider
                .capabilities()
                .playback_allowed(ProviderId::Tidal, true)
        );

        let catalogue_requests = server.received_requests().await.expect("requests");
        assert!(!catalogue_requests.is_empty());
        for request in &catalogue_requests {
            let path = request.url.path();
            assert!(
                path == "/searchResults" || path == "/tracks/123",
                "the catalogue-only Tidal adapter must not request {path}"
            );
        }

        for quality in ALL_QUALITIES {
            let Err(error) = provider.resolve("123", quality).await else {
                panic!("forged Hi-Res catalogue metadata must not unlock {quality}");
            };
            assert_sanitized_full_playback_veto(&error);
        }
        assert_eq!(
            server.received_requests().await.expect("requests").len(),
            catalogue_requests.len(),
            "the playback veto must not issue provider requests"
        );
    }

    #[tokio::test]
    async fn forged_capability_matrix_cannot_unlock_any_quality() {
        let server = MockServer::start().await;
        let mut provider = test_provider(&server, true).await;
        provider.capabilities.search = somov_core::CapabilityStatus::Supported;
        provider.capabilities.full_playback = somov_core::CapabilityStatus::Supported;
        provider.capabilities.lossless = somov_core::CapabilityStatus::Supported;
        provider.capabilities.hi_res = somov_core::CapabilityStatus::Supported;
        provider.capabilities.dash = somov_core::CapabilityStatus::Supported;
        provider.capabilities.atmos = somov_core::CapabilityStatus::Supported;
        assert!(
            !provider
                .capabilities
                .playback_allowed(ProviderId::Tidal, true)
        );

        for quality in ALL_QUALITIES {
            let Err(error) = provider.resolve("123", quality).await else {
                panic!("a forged capability matrix must not unlock {quality}");
            };
            assert_sanitized_full_playback_veto(&error);
        }
        assert!(
            server
                .received_requests()
                .await
                .expect("requests")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn health_disabled_without_opt_in_makes_no_request() {
        let server = MockServer::start().await;
        let provider = test_provider(&server, false).await;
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
    async fn search_maps_track_artist_album_and_artwork() {
        let server = MockServer::start().await;
        mount_search(&server, &["123"], None).await;
        mount_track(&server, "123", "LOSSLESS").await;
        let provider = test_provider(&server, true).await;
        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");

        let candidates = provider.search(&query).await.expect("search");
        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.provider, ProviderId::Tidal);
        assert_eq!(candidate.provider_track_id, "123");
        assert_eq!(candidate.title, "Midnight Signal");
        assert_eq!(candidate.artist, "Example Artist");
        assert_eq!(candidate.album.as_deref(), Some("Night Drive"));
        assert_eq!(candidate.duration_ms, Some(242_000));
        assert_eq!(
            candidate.isrc.as_ref().map(Isrc::as_str),
            Some("USABC2600001")
        );
        assert_eq!(
            candidate.artwork_url.as_deref(),
            Some("https://resources.tidal.com/cover.jpg")
        );
        assert_eq!(candidate.hires_available, Some(false));
    }

    #[tokio::test]
    async fn get_metadata_returns_candidate_but_playback_stays_vetoed() {
        let server = MockServer::start().await;
        mount_track(&server, "123", "LOSSLESS").await;
        let provider = test_provider(&server, true).await;

        let candidate = provider.get_metadata("123").await.expect("metadata");
        assert_eq!(candidate.provider, ProviderId::Tidal);
        assert_eq!(candidate.provider_track_id, "123");
        assert_eq!(candidate.artist, "Example Artist");
        assert!(matches!(
            provider.resolve("123", Quality::Best).await,
            Err(ProviderError::UnsupportedCapability {
                capability: Capability::FullPlayback,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn get_metadata_rejects_track_id_echo_mismatch() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tracks/123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {
                    "type": "tracks",
                    "id": "999",
                    "attributes": {
                        "title": "Midnight Signal",
                        "duration": "PT4M2S"
                    },
                    "relationships": {
                        "artists": { "data": [{ "type": "artists", "id": "a1" }] }
                    }
                },
                "included": [
                    { "type": "artists", "id": "a1", "attributes": { "name": "Example Artist" } }
                ]
            })))
            .mount(&server)
            .await;
        let provider = test_provider(&server, true).await;

        assert!(matches!(
            provider.get_metadata("123").await,
            Err(ProviderError::InvalidResponse {
                provider: ProviderId::Tidal,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn get_metadata_preserves_geo_restriction() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tracks/123"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "errors": [{ "detail": "not available in this country" }]
            })))
            .mount(&server)
            .await;
        let provider = test_provider(&server, true).await;

        assert!(matches!(
            provider.get_metadata("123").await,
            Err(ProviderError::GeoRestricted {
                provider: ProviderId::Tidal
            })
        ));
    }

    #[tokio::test]
    async fn catalogue_hi_res_metadata_does_not_open_playback() {
        let server = MockServer::start().await;
        mount_search(&server, &["123"], None).await;
        mount_track(&server, "123", "HIRES_LOSSLESS").await;
        let provider = test_provider(&server, true).await;
        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");

        let page = provider.search_catalogue(&query).await.expect("catalogue");
        assert_eq!(page.tracks.len(), 1);
        assert!(page.tracks[0].quality.declares_lossless);
        assert!(page.tracks[0].quality.declares_hi_res);
        assert_eq!(
            provider.search(&query).await.expect("search")[0].hires_available,
            Some(true)
        );
        assert!(matches!(
            provider.resolve("123", Quality::HiResLossless).await,
            Err(ProviderError::UnsupportedCapability {
                capability: Capability::FullPlayback,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn empty_search_is_an_empty_result() {
        let server = MockServer::start().await;
        mount_search(&server, &[], None).await;
        let provider = test_provider(&server, true).await;
        let query =
            TrackQuery::new("Unknown Track", "Unknown Artist", None, None, None).expect("query");
        let results = provider.search(&query).await.expect("search");
        assert_eq!(results.len(), 0);
    }

    #[tokio::test]
    async fn search_pagination_returns_next_cursor() {
        let server = MockServer::start().await;
        mount_search(
            &server,
            &["123"],
            Some("/searchResults/s1/relationships/tracks?page[cursor]=next1"),
        )
        .await;
        mount_track(&server, "123", "LOSSLESS").await;
        Mock::given(method("GET"))
            .and(path("/searchResults/s1/relationships/tracks"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{ "type": "tracks", "id": "123" }],
                "links": {}
            })))
            .mount(&server)
            .await;

        let provider = test_provider(&server, true).await;
        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");
        let page = provider.search_catalogue(&query).await.expect("page");
        assert_eq!(page.next_cursor.as_deref(), Some("next1"));

        let next = provider
            .search_catalogue_page("s1", Some("next1"))
            .await
            .expect("next page");
        assert_eq!(next.tracks.len(), 1);
        assert!(next.next_cursor.is_none());
    }

    #[tokio::test]
    async fn http_404_is_not_found() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/searchResults"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        let provider = test_provider(&server, true).await;
        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");
        assert!(matches!(
            provider.search(&query).await,
            Err(ProviderError::NotFound { .. })
        ));
    }

    #[tokio::test]
    async fn http_403_country_is_geo_restricted() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/searchResults"))
            .respond_with(ResponseTemplate::new(403).set_body_json(json!({
                "errors": [{ "detail": "not available in this country" }]
            })))
            .mount(&server)
            .await;
        let provider = test_provider(&server, true).await;
        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");
        assert!(matches!(
            provider.search(&query).await,
            Err(ProviderError::GeoRestricted { .. })
        ));
    }

    #[tokio::test]
    async fn http_429_is_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/searchResults"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "7"))
            .mount(&server)
            .await;
        let provider = test_provider(&server, true).await;
        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");
        assert!(matches!(
            provider.search(&query).await,
            Err(ProviderError::RateLimited {
                retry_after_seconds: 7,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn http_500_is_unavailable() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/searchResults"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let provider = test_provider(&server, true).await;
        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");
        assert!(matches!(
            provider.search(&query).await,
            Err(ProviderError::Unavailable { .. })
        ));
    }

    #[tokio::test]
    async fn invalid_json_is_invalid_response() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/searchResults"))
            .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
            .mount(&server)
            .await;
        let provider = test_provider(&server, true).await;
        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");
        assert!(matches!(
            provider.search(&query).await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[tokio::test]
    async fn oversized_response_is_rejected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/searchResults"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("x".repeat(MAX_PROVIDER_JSON_BYTES + 1)),
            )
            .mount(&server)
            .await;
        let provider = test_provider(&server, true).await;
        let query =
            TrackQuery::new("Midnight Signal", "Example Artist", None, None, None).expect("query");
        assert!(matches!(
            provider.search(&query).await,
            Err(ProviderError::InvalidResponse { .. })
        ));
    }

    #[test]
    fn iso8601_duration_parsing() {
        assert_eq!(parse_iso8601_duration_ms("PT4M2S"), Some(242_000));
        assert_eq!(parse_iso8601_duration_ms("PT1H2M3S"), Some(3_723_000));
        assert_eq!(parse_iso8601_duration_ms("P1DT1S"), Some(86_401_000));
        assert_eq!(parse_iso8601_duration_ms("nope"), None);
        assert_eq!(parse_iso8601_duration_ms("PT1M"), Some(60_000));
    }

    #[tokio::test]
    async fn capabilities_are_catalogue_only() {
        let server = MockServer::start().await;
        let provider = test_provider(&server, true).await;
        let capabilities = provider.capabilities();
        assert_eq!(
            capabilities.search,
            somov_core::CapabilityStatus::Experimental
        );
        assert_eq!(
            capabilities.full_playback,
            somov_core::CapabilityStatus::Disabled
        );
        assert_eq!(
            capabilities.lossless,
            somov_core::CapabilityStatus::Disabled
        );
        assert_eq!(capabilities.hi_res, somov_core::CapabilityStatus::Disabled);
        assert_eq!(capabilities.dash, somov_core::CapabilityStatus::Disabled);
        assert_eq!(capabilities.atmos, somov_core::CapabilityStatus::Disabled);
    }

    #[tokio::test]
    async fn account_status_does_not_fabricate_entitlement() {
        let server = MockServer::start().await;
        let provider = test_provider(&server, true).await;
        let status = provider.account_status().await.expect("status");
        assert!(!status.has_user_context);
        assert_eq!(
            status.subscription,
            somov_auth::TidalEntitlementStatus::Unsupported
        );
        assert_eq!(
            status.streaming_entitlement,
            somov_auth::TidalEntitlementStatus::Unsupported
        );
    }
}
