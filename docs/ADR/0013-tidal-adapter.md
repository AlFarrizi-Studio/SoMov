# ADR 0013 — Tidal Client Credentials & Catalogue Adapter

- Status: Accepted (M3)
- Date: 2026-12-10
- Official sources: TIDAL SDK `Auth.md`, TIDAL OpenAPI `tidal-api-oas.json` (2026.12.08.2),
  `developer.tidal.com` authorization docs.

## Context

M3 adds Tidal authentication and catalogue without opening playback. Official TIDAL
documentation (2026) states:

- **Client Credentials** is available to third parties and is used for catalogue
  resources.
- **Authorization Code Flow (user login)** and **Device Login** are available only to
  internal TIDAL apps "for now".
- OpenAPI security scheme: `Client_Credentials` without scopes for search/track;
  `Authorization_Code_PKCE` requires user scopes (`r_usr`, `user.read`, etc.).

Therefore SoMov does **not** implement Authorization Code + PKCE or Device Login as a
public integration. No device authorization endpoint is called.

## Decision

### Authentication

- Only **Client Credentials** (`grant_type=client_credentials`) to
  `https://auth.tidal.com/v1/oauth2/token`.
- Form `application/x-www-form-urlencoded`: `client_id`, `client_secret`,
  `grant_type`; `scope` only if the operator configures an explicit scope.
- The access token is used as `Authorization: Bearer`.
- Client Credentials does not issue a refresh token; a new token is requested before
  expiry (proactive refresh) and after a 401.
- `TIDAL_USER_AUTHORIZATION_SUPPORTED = false` and
  `TIDAL_DEVICE_LOGIN_SUPPORTED = false` are tested constants.

### Token management

- `TidalTokenRecord` is separate from Qobuz's `StoredToken`: access token, expiry,
  token type, scope, updated_at. No fake refresh token.
- `TidalTokenStore` trait with `MemoryTidalTokenStore` and `FileTidalTokenStore`.
- The file store uses the same protected file helper as Qobuz: Unix `0600` from the
  start + atomic rename; Windows best-effort/rollback and not claimed atomic.
- Raw token bodies/responses are zeroized; typed `SecretStringValue`; Debug redaction.
- Refresh lock + single-flight + retry guard; an expired token is never sent to the
  API. Refresh after a 401 uses `force_refresh`.

### Catalogue

- API base `https://openapi.tidal.com/v2`.
- `GET /searchResults?filter[query]=...&include=tracks[&countryCode=]`.
- `GET /tracks/{id}?include=artists,albums.coverArt[&countryCode=]` for metadata.
- `GET /searchResults/{id}/relationships/tracks?page[cursor]=...` for pagination.
- JSON:API `data`/`included`/`relationships`/`links.next`; unknown fields are ignored,
  missing required fields produce a typed error.
- ISO 8601 durations are parsed to milliseconds; ISRC is validated.
- Artwork is taken from `albums.coverArt` → `artworks.files[].href` when available.

### Quality

- `TidalCatalogueQuality` stores `mediaTags` and the lossless/hi-res/atmos declarations.
- This is catalogue metadata, **not** `AudioRendition`/`QualityResult`, and not playback
  evidence.
- `TrackCandidate.hires_available` is a catalogue hint only.
- No `ProviderLossyTier` from estimated bitrate; TIDAL does not provide actual bitrate
  in the catalogue endpoints used.

### Account/entitlement

- Client Credentials has no user context.
- `/users/{id}` requires Authorization Code + PKCE (not available to third parties), so
  subscription/streaming entitlement is reported as `Unsupported`.
- `TidalAccountStatus.has_user_context = false`; no fake entitlement.

### Playback

- `TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED` remains `false`.
- `TidalProvider::resolve()` always returns `UnsupportedCapability` for
  `FullPlayback` without HTTP.
- No `playbackinfopostpaywall`, `playbackinfo`, track manifest, or CDN extraction
  endpoints in M3.
- Catalogue lossless/hi-res does not open playback.

## Consequences

- Positive: only permitted OAuth methods are used.
- Positive: secure and single-flight token lifecycle; no fake refresh token.
- Positive: catalogue metadata is separate from actual quality claims.
- Negative: user identity/subscription is unavailable for third-party deployments.
- Negative: Tidal playback remains unavailable in M3.
- Neutral: Qobuz is unchanged.

## Testing

- Mock server for Client Credentials success/failure, expiry, concurrent refresh,
  refresh guard, oversized response, storage round-trip.
- Mock server for search/metadata/pagination, JSON:API, HTTP 400/401/403/404/429/500,
  invalid JSON, oversized response, country restriction.
- Hard-veto tests ensure authenticated Tidal + hi-res metadata remains
  `UnsupportedCapability`.
- No live TIDAL verification; no real credentials are used.
