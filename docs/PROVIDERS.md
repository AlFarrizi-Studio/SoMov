# PROVIDERS — Qobuz & Tidal

This document records provider behavior **observed from the reference implementation** and
SoMov's capability status. No endpoint here may be called an "official API" without
official documentation from the provider.

## 1. Capability summary

| Provider | Search | Full playback | Lossless | Hi-Res | DASH | Atmos | Initial status |
|---|---|---|---|---|---|---|---|
| Qobuz | Experimental | Experimental | Experimental | Experimental | No | No | Primary, M2 adapter (mock-tested) |
| Tidal | Experimental | **Disabled (hard veto)** | Disabled | Disabled | Disabled | Disabled | Secondary, catalogue M3 |

Reasons:

- Qobuz uses endpoints and signing that are not publicly documented. They must be verified
  with the user's account and the provider's terms before being enabled.
- Tidal uses Client Credentials for the official catalogue. Authorization Code + PKCE and
  Device Login are restricted to internal TIDAL applications and are not implemented.
  The playback endpoints `playbackinfopostpaywall`/`playbackinfo` and the BTS/DASH
  manifests are not proven to be an official full playback path. Without proof of access
  rights, playback must be `Disabled`.
- Tidal search may be enabled separately only if the user's client credentials are
  permitted to use the catalogue API.

## 2. Qobuz (primary)

### 2.1 Observed endpoints

Base: `https://www.qobuz.com/api.json/0.2`

| Operation | Endpoint | Auth | Notes |
|---|---|---|---|
| Search | `GET /track/search?query=&limit=` | token | limit 1–50 |
| Track metadata | `GET /track/get?track_id=` | optional | used for metadata failover |
| Token exchange | `GET /user/login?user_id=&user_auth_token=&app_id=` | no | returns a new token |
| Password login | `GET /user/login?email=&password=<md5>&app_id=` | no | explicit option |
| Auth probe | `GET /user/get?user_id=` | token | alternative `favorite/getUserFavorites` |
| Signed stream | `GET /track/getFileUrl?...` | token | requires `request_sig` |

Important headers: `X-App-Id`, `X-User-Auth-Token`. The reference implementation uses a
browser User-Agent; SoMov will use an honest, configurable SoMov User-Agent, not
impersonate a browser by default.

### 2.2 `getFileUrl` signing

Observed formula:

```text
message = "trackgetFileUrl" +
          "format_id" + format_id +
          "intent" + intent +
          "track_id" + track_id +
          request_ts +
          app_secret
request_sig = md5_hex(message)
```

`request_ts` is an integer Unix seconds string identical to the one sent.
This is **not** an official contract; it may change. Signature failure must produce a
clear `AuthRequired`/`ConfigurationError`, not a retry loop.

### 2.3 Format IDs (observation, not contract)

| Format ID | Observed meaning | Internal label |
|---|---|---|
| `27` | FLAC Hi-Res up to 24/192 | `hi_res_192` |
| `7` | FLAC Hi-Res up to 24/96 | `hi_res_96` |
| `6` | FLAC CD 16/44.1 | `lossless_cd` |
| `5` | MP3 320 | `lossy_320` |

Rules:

- IDs are a **ceiling**, not a guarantee. The actual response may be 16/44.1 under
  format 27.
- Do not assume IDs are stable forever. The adapter must map based on the response
  (`format_id`, `bit_depth`, `sampling_rate`, `mime_type`), with this table only as a
  fallback.
- Missing `bit_depth`/`sampling_rate` must not be assumed hi-res. If unverified,
  downgrade the label to `lossless` or `unknown`.

### 2.4 Quality plans

| SoMov preset | Qobuz plan |
|---|---|
| `best` | 27 → 7 → 6 → 5 |
| `hi_res` | 27 → 7 (strict; fails if <24 bit and ≤44.1 kHz) |
| `lossless` | 6 (strict; does not fall back to 5) |
| `high` | 5 |
| `low` | 5 (the provider only has one lossy tier; the result is the same as `high` and must be labeled the same) |
| `original` | best available format without transcode |

`low` and `high` may produce the same file. SoMov must not invent a bitrate
difference.

### 2.5 Samples, previews, and restrictions

- `sample == true` or a URL with `range=20-30` → **preview**, not a full track.
- `restrictions` may contain codes:
  - auth/entitlement codes (`unauthenticated`, `subscription`, `entitle`, `sample`,
    `preview`) → `AuthRequired`/`EntitlementRequired`;
  - format/rights codes (`FormatRestrictedByFormatAvailability`,
    `SampleRestrictedByRightHolders`) that still come with a full URL → may be used
    as a fallback when no "clean" rendition exists, but the label must still be accurate.
- Never return a preview URL to the host as a full track.

### 2.6 Token and health

- Token exchange requires `user_id` + `user_auth_token` + `app_id`.
- Refresh lock + guard to prevent repeated logins.
- Token is stored atomically with permission `0600`.
- Health may include: configuration, valid token, geo/catalogue reachable, latency.
- Geo: an empty catalogue search may mean the IP is in an unserved country.
  SoMov does **not** perform geo bypass; the operator must run the server in a supported
  region or disable the provider.

### 2.7 Rate limit

- Reference defaults: 10 req/s, burst 20, concurrency 16.
- 429 → respect `Retry-After` (reasonable maximum), exponential backoff, then
  `RateLimited` to the resolver.
- Do not rotate accounts/IPs to avoid limits.

### 2.8 Playback status

The reference documentation states that Qobuz playback through the official API is
"Partner-only". The mechanism used by the community implementation (app secret + signing)
must not be promoted as official. SoMov status: **Experimental** until the operator
verifies access rights and terms with their own account.

### 2.9 M2 adapter implementation

`QobuzProvider` is implemented with:

- `track/search` (limit 1–50), `track/get`, `track/getFileUrl`;
- signed MD5 request identical to the reference;
- Best/Original format plan `27 → 7 → 6 → 5`, Hi-Res `27 → 7`, Lossless `6`,
  High/Low/Normal `5`;
- sample detection (`sample: true` or `range=20-30`), which is always rejected as a
  full track;
- actual quality labels from `format_id`/`mime_type`/`bit_depth`/`sampling_rate`;
- strict `HiResLossless` rejects CD/lossy renditions, and strict `Lossless` rejects
  lossy renditions; the adapter tries the next format or returns a miss;
- signed URL `expires_at` from the response or a safety TTL of 3600 seconds;
- token bucket 10 req/s (burst 20) + concurrency 16 + bounded 5xx/429 retry;
- error mapping to `AuthRequired`/`AuthExpired`/`EntitlementRequired`/`RateLimited`/
  `Unavailable`/`NotFound`/`PreviewOnly`/`InvalidResponse`.

**Provenance policy:** Qobuz is a licensed lossless service, but the format/MIME from the
response is not independent verification. The adapter sets FLAC/ALAC/PCM as
`SourceProvenance::ProviderDeclared` and lossy/unknown codecs as
`SourceProvenance::Unknown`. This is a provider-level policy, **not** a conclusion
from the format ID or MIME alone. The core receives provenance explicitly; if the
provider contract is proven to be violated, the policy must be changed to `Unknown`.

M2 testing uses a mock server. There is no playback test with a real Qobuz account;
the real integration remains **Experimental/untested**.

### 2.10 M2.1 hardening

- `QobuzProviderConfig.allow_experimental` defaults to `false`. Search/get metadata and
  resolve are rejected before HTTP if the capability/auth gate has not passed.
- HTTP 200 `status=error` is still classified. The error body is read bounded to 16 KiB;
  400 `Invalid Request Signature` becomes `Configuration`, not `NotFound`.
- Error details are sanitized; tokens/signed URLs/raw bodies are not included in errors.
- Restrictions are separated: account auth, entitlement, rights-holder/preview, and format
  availability. `SampleRestrictedByRightHolders` is not an auth failure and does not remove
  the token; restrictions are checked before a URL is considered unavailable.
- Unknown MIME/format does not fall back to FLAC. Unknown codec/container becomes
  `Unknown`; `audio/mp4` is not automatically AAC; conflicting metadata
  produces `InvalidResponse`.
- Qobuz FLAC is `SourceProvenance::ProviderDeclared`, not verified lossless.
  Because provenance has not been independently verified, `is_lossless`/`is_hi_res` remain
  `false`; strict Lossless/Hi-Res returns a miss until independent verification
  is added. This is intentional so there are no false labels.
- Before a stream is returned: structural validation + `ensure_deliverable(now)`.
  Expired URLs are rejected; one bounded re-resolution is attempted; missing expiry uses a
  fallback TTL; expiry during a request is tested with a mock sequence.
- The base URL is restricted to the Qobuz HTTPS host or loopback HTTP for tests. Automatic
  redirects are disabled; CDN URLs are validated separately for HTTPS/host/userinfo.
- Windows token storage does not claim Unix 0600 equivalence; see AUTHENTICATION.md.

### 2.11 M2.1.1 hardening

- Request signing uses a fresh timestamp for each request; expiry is checked
  using the actual time after the response. `ensure_deliverable(now)` is called before
  the URL is returned. Bounded re-resolution is at most once.
- Explicit malformed `expires_at`/`expires_in` are rejected, not replaced with a fallback
  TTL. Null fields are considered absent. A delayed mock test covers expiry during a request.
- The CDN allowlist is only `qobuz.com` and the `*.qobuz.com` subdomain. HTTPS is mandatory;
  arbitrary HTTPS hosts, suffix confusion, userinfo, and malformed URLs are rejected. The
  live CDN hostname has not been verified; other hosts must be added through review.
- `ProviderDeclaredQuality` is separate from verified flags: Qobuz FLAC displays
  codec/resolution and provider-declared lossless/Hi-Res, but verified
  `is_lossless`/`is_hi_res` remain `false`. Strict Lossless/Hi-Res still follows the
  approved policy.
- Successful provider JSON is capped at 256 KiB; login JSON 64 KiB; error body 16 KiB.
  Streaming read + Content-Length check. Oversized payload tests added.
- MD5 signature uses incremental update; the app secret does not enter a temporary String.
  Token file uses borrowed serialization.
- Unix token temp files are created `0600` from the start; Windows replacement is best-effort
  backup/rollback and is **not** claimed atomic. Windows ACL `0600` remains
  unguaranteed.
- `health_check` does not send HTTP when `allow_experimental = false`; it
  returns a Disabled status. Policy documentation is in AUTHENTICATION/PROVIDERS.

### 2.12 M2.1.2 hardening

- `actual_format` only comes from the response's `format_id`. The requested format ID is not used
  as evidence of the actual format. A valid MIME can determine codec/container; if
  both are absent, the result is `Unknown`. `ProviderDeclaredQuality` is only created for
  known codecs; unknown does not claim provider-declared lossless.
- High/Low/Normal use a single lossy format (format 5). `QualityResult.actual`
  is reported the same (`High`) with the reason "single lossy rendition". Qobuz FLAC
  provider-declared is reported as `Original`, not verified Lossless/Hi-Res.
- Codec `Unknown` is never reported as `High`/`Low`/`Normal`; its actual is `Original`
  with the reason that quality cannot be determined.
- Lossy tiers require `ProviderDeclaredQuality.lossy_tier` evidence matching the
  actual (`high`/`normal`/`low`). Audited Qobuz format ID 5 only maps to
  `ProviderLossyTier::High`; no Qobuz format maps to Low/Normal.
  MIME-only MP3 without an actual format ID remains `Original`/unclassified.
  `QualityResult::validate()` rejects High/Low/Normal without matching tier evidence,
  including from external JSON.
- Bitrate is only stored if the response provides a valid `bitrate` field (bps); no
  bitrate is invented from presets.
- Temporary token copies in `refresh_inner()` and `LoginResult` use
  `Zeroizing<String>`; the raw login response and raw token file read buffer use
  `Zeroizing`; the app secret remains incremental MD5 without a temporary String.
- The `qobuz.com`/`*.qobuz.com` CDN allowlist is a **domain trust policy**, not the result
  of live CDN validation. Fail-closed is maintained; unverified hostnames are not
  added.

## 3. Tidal (secondary)

### 3.1 Official OAuth

TIDAL SDK documentation (2026) and OpenAPI `tidal-api-oas.json` (2026.12.08.2):

- **Client Credentials** are available to third parties and are used for the catalogue.
- **Authorization Code + PKCE** and **Device Login** are only available to internal
  TIDAL applications "for now". SoMov does not implement them.
- Token endpoint: `POST https://auth.tidal.com/v1/oauth2/token`,
  `application/x-www-form-urlencoded`, fields `client_id`, `client_secret`,
  `grant_type=client_credentials` (+ `scope` if configured).
- The access token is used as `Authorization: Bearer`. There is no refresh token with
  Client Credentials; a new token is requested before expiry or after a 401.

### 3.2 Official catalogue endpoints

Base: `https://openapi.tidal.com/v2` (JSON:API).

| Operation | Endpoint | Status |
|---|---|---|
| Search | `GET /searchResults?filter[query]=...&include=tracks` | Implemented (mock-tested) |
| Track metadata | `GET /tracks/{id}?include=artists,albums.coverArt` | Implemented (mock-tested) |
| Pagination | `GET /searchResults/{id}/relationships/tracks?page[cursor]=...` | Implemented (mock-tested) |
| User identity/subscription | `GET /users/{id}` | Requires Authorization Code + PKCE; **Unsupported** for third parties |
| Playback/manifests | `playbackinfopostpaywall`, `playbackinfo`, trackManifests | **Not called** (hard-disabled) |

### 3.3 Search and metadata

- `filter[query]` = artist + title; `countryCode` only if configured.
- JSON:API response: `data` searchResults, `relationships.tracks.data`,
  `links.next`, `included`.
- Tracks are hydrated with `include=artists,albums.coverArt`; artist/album/artwork
  are mapped from `included`. `albums.coverArt` ? `artworks.files[].href` when available.
- ISO 8601 duration (`PT4M2S`) is parsed to milliseconds; ISRC is validated.
- Unknown optional fields are ignored; missing required fields become
  `InvalidResponse`.
- Pagination uses the opaque `page[cursor]` from `links.next`.

### 3.4 Catalogue quality

- `TidalCatalogueQuality` stores `mediaTags` and the lossless/hi-res/atmos declarations.
- This is **catalogue metadata**, not an actual rendition and not proof of playback.
- TIDAL does not provide actual bitrate on the catalogue endpoints used; SoMov
  does not invent bitrate or `ProviderLossyTier`.
- No `AudioRendition`/`QualityResult` is built from `mediaTags`.
- `TrackCandidate.hires_available` is only a catalogue hint.

### 3.5 Errors

| Condition | Classification |
|---|---|
| 404 | `NotFound` |
| 401 | one `force_refresh`; on failure ? `AuthExpired`/`Configuration` |
| 403 + country/territory message | `GeoRestricted` |
| other 403 | `EntitlementRequired` |
| 429 | `RateLimited` + `Retry-After`, bounded retry |
| 5xx/timeout/network | `Unavailable`, bounded retry |
| 400/invalid JSON/oversized | `InvalidResponse` |

There are no unbounded retries. Successful responses are capped at 512 KiB; error body 16 KiB.

### 3.6 Capability and playback

| Capability | Status |
|---|---|
| Search | Experimental |
| Catalogue metadata | Experimental |
| Full playback | Disabled |
| Lossless playback | Disabled |
| Hi-Res playback | Disabled |
| DASH playback | Disabled |
| Atmos playback | Disabled |

- `TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED = false` is unchanged.
- The `ProviderId::Tidal`-based veto still applies even if the capability matrix is changed
  to Supported/Experimental, opt-in is active, the token is valid, or lossless/hi-res
  metadata is available.
- `TidalProvider::resolve()` always returns `UnsupportedCapability { FullPlayback }` without HTTP.
- There are no playback/manifest/CDN extraction endpoints in M3.

### 3.7 Account and entitlement

Client Credentials have no user context. `TidalAccountStatus` reports
`has_user_context=false`, `subscription=Unsupported`, and
`streaming_entitlement=Unsupported`. Subscription is not inferred from authentication
success.
## 4. Failover

Default order: Qobuz → Tidal.

Failover may occur when:

- the track is not found;
- the requested rendition is unavailable;
- a provider error is retryable;
- the signed URL is invalid/expired;
- the provider is unavailable.

Failover **must not** occur because of:

- entitlement/auth failure (401/403) — unless the other provider has its own lawful access and
  the recording matches; still without circumventing accounts;
- rate limits deliberately avoided with rotation;
- geo restrictions avoided with a proxy.

Failover requirements:

1. Same recording: exact ISRC, or identical normalized title + compatible artist +
   duration within tolerance.
2. The obtained rendition passes validation.
3. It is not a different live/remix/acoustic/remaster, unless the matching policy
   explicitly allows it.
4. The final result records `fallback = true` and a safe reason.

## 5. API changes

If a provider changes its response:

- Do not create hidden workarounds.
- Mark the provider `Unavailable`/`Disabled`.
- Record the change in `PROVIDER_COMPLIANCE.md` and the health report.
- Return a clear typed error to the host.

## 6. HTTP transport (M3.2 / M3.2.1)

Qobuz auth, Tidal auth, and both provider adapters no longer create or own their own
HTTP client. They call `somov_http::HttpTransport`, injected via the constructor:

```text
QobuzAuthManager::new(config, storage, transport)
TidalAuthManager::new(config, store, transport)
QobuzProvider::new(auth, config, transport)
TidalProvider::new(auth, config, transport)
```

- `somov-http-reqwest::ReqwestTransport` is the native transport for Windows, Linux,
  Docker, native servers, and Vercel Rust Functions. The underlying client accessor is not
  exposed; providers/auth only use the trait.
- Requests use portable URL/headers, a separate query, per-request timeout, and success/error
  body limits. An oversized success response becomes `InvalidResponse`;
  the error body is only a 16 KiB prefix for classification.
- Sensitive bodies (the Tidal Client Credentials form) use `SensitiveBody` with
  zeroize-on-drop and no `.to_vec()`. Ownership is transferred to Reqwest; internal
  HTTP/TLS copies are not guaranteed to be zeroized by SoMov.
- Sensitive headers use `try_sensitive_header`/`try_sensitive_bearer_auth` and
  set `HeaderValue::set_sensitive(true)`; sensitive queries use
  `QueryValue::Sensitive`. The wire format is unchanged and `Debug` redacts the query,
  headers, and body; `HeaderValue`/`HeaderMap` Debug shows `Sensitive`.
- Automatic redirects remain disabled (`Policy::none()`). The base URL, CDN allowlist,
  signature, quality mapping, and playback veto are unchanged.
- Transport errors are sanitized and mapped to `Unavailable` (timeout/network),
  `InvalidResponse` (response too large), or `Configuration` (invalid request/header/
  transport). No token, header, query, or body appears in error messages.
- `Retry-After` is now parsed by `HttpResponse` and used the same way by Qobuz,
  Tidal, and auth.
- The Cloudflare Worker does not yet use this transport; the Fetch adapter is the next
  milestone. The Worker health/capability adapter remains compile-verified and does not
  claim catalogue support.

## 7. Clock (M3.3)

- `QobuzAuthManager::new(config, storage, transport, clock)` and
  `TidalAuthManager::new(config, store, transport, clock)` accept a `SharedClock`.
- `QobuzProvider::new(auth, config, transport, clock)` uses the clock for
  `request_ts` signing, `received_at`, fallback expiry, and `ensure_deliverable`.
- The Tidal provider has no wall-clock read of its own; token acquisition, refresh,
  authentication state, and expiry use the clock in `TidalAuthManager`.
- `UnixTimestamp::now()` is removed. Native uses `SystemClock`, the Worker uses
  `WorkerClock`, and tests use `ManualClock`.
- Clock failure becomes `Unavailable` and does not change quality/provenance. There is no
  fallback to `SystemTime` or fake timestamps.
- `Instant`/`tokio::time::sleep` are still used for rate limiting, latency, timeout, and
  backoff; wall clock and monotonic time are separate.

## 8. Token storage (M3.4)

- Qobuz and Tidal use `somov-storage::TokenStore`; there is no file store in the provider
  or auth source.
- Qobuz key: provider Qobuz + app id + user id + `access_token`. Tidal key: provider
  Tidal + client id + `client_credentials`.
- The schema remains provider-specific (`StoredToken` / `TidalTokenRecord`) and is not
  interchangeable; ciphertext is also bound to the key scope via AAD.
- The native server uses `EncryptedTokenStore<FileTokenStore>` with a native key/nonce;
  the Worker and Pages use the same encrypted Durable Object SQLite (M3.5/M3.6);
  Vercel uses encrypted PostgreSQL with CAS and a refresh lease (M3.7).
  D1/Redis are not implemented.
- Provider behavior, quality, provenance, request format, and playback veto are
  unchanged.

## 9. Cloudflare Worker catalogue (M3.5)

- Qobuz/Tidal provider code is shared with native; Worker injects
  `CloudflareFetchTransport`, `WorkerClock`, and encrypted Durable Object storage.
- Qobuz search/track and Tidal Client Credentials/search/track were exercised locally
  with mock provider endpoints through Wrangler; no live provider calls.
- Tidal playback remains disabled; Worker exposes no playback/manifest/CDN route.
