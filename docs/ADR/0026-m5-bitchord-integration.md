# ADR 0026 — M5 BitChord Integration and Metadata-by-ID

- Status: Accepted (M5.0)
- Date: 2026-12-12
- Related: ADR 0001, 0004, 0006, 0007, 0010, 0025

## Context

M4 provides deterministic matching and resolver primitives plus a thin
`Application` façade. BitChord's `/stream/{id}` supplies a provider track id and
quality, not a full identity query. M4 intentionally refuses to fabricate a
`TrackMatch`; a stream request must therefore recover recording identity legitimately
before resolution.

M5 also adds BitChord host authentication (JWT + device proof), a public manifest,
search rows, and direct signed-stream responses. Mochy remains M6 and persistent /
single-flight cache remains M7.

## Decision

### 1. Metadata-by-ID strategy

Extend `AudioProvider` with a default-async metadata lookup:

```rust
async fn get_metadata(&self, track_id: &str) -> Result<TrackCandidate, ProviderError> {
    Err(ProviderError::UnsupportedCapability { provider: self.id(), capability: Capability::Search })
}
```

- Qobuz delegates to its existing validated `get_track` path.
- Tidal uses catalogue `get_catalogue_track`, validates the candidate, and converts via
  `to_candidate`.
- Native and WASM trait definitions receive the same method/default.
- Third-party providers remain source-compatible: the default fails closed.

`Application` adds a metadata-by-ID façade that:

1. parses provider and track id;
2. calls the selected provider's `get_metadata`;
3. verifies provider id and track id echo;
4. builds a bounded `TrackQuery` from returned metadata;
5. runs the **existing M4 ranking function** on that candidate;
6. only accepts `MatchDecision::Matched`;
7. constructs `ResolveTarget` from that decision and query.

A stream id is never converted directly to `TrackMatch`. Missing artist/duration/ISRC
metadata that cannot satisfy M4 gates produces `NoMatch`/`UnsupportedCapability`, not a
synthetic confidence score.

### 2. ResolveTarget construction

`ResolveTarget { track_match, query }` is built only after M4 decides the candidate is
eligible. The match retains the provider id, provider track id, exact confidence, method,
and ISRC verification flag. Failover still uses the same query and M4 identity rules.

### 3. Provider-ID encoding

Search rows return `<provider>:<track-id>` (`qobuz:123`, `tidal:456`). `/stream/{id}`
splits at the first colon, lowercases the provider, rejects empty/oversized ids, unknown
providers, extra colon-containing ids, and malformed values. The id is not URL-encoded
twice.

### 4. Search contract

`GET /search?q=&quality=&title=&artist=&atmos=`:

- `q` required non-empty; `title`/`artist` override identity inputs when present.
- `quality` uses `normalize_quality`; legacy `hires` variants map to `Best` before core.
- `atmos` is parsed (`auto`/`0`/`1`); search rows do not claim Atmos without evidence.
- Uses `Application::resolver_search` with M4 threshold and 25-row cap.
- Rows expose id/title/artist/album/duration seconds/artwork/ISRC and null-safe
  quality/stream hints. Missing metadata stays null/empty; catalogue hints never become
  verified Lossless/Hi-Res claims. `streamURL` is always null in search.
- Partial provider failures are sanitized; no signed URL is included.

### 5. Stream contract

`GET /stream/{id}?quality=&atmos=`:

1. parse id and quality;
2. metadata-by-ID + M4 target;
3. `Application::resolver_resolve` with injected clock and configured match threshold;
4. validate deliverability again in protocol mapping;
5. return actual `ResolvedStream`/`QualityResult` values only.

`url` is the direct CDN/MPD URL. `manifest` is `none|dash|hls` from
`ManifestType`; DASH uses the MPD URL in `url`. `format` is a container hint.
`expiresAt` is RFC3339 when known. Encrypted, preview, DRM, expired, non-HTTPS, blank,
or invalid streams are rejected. No audio is proxied or transcoded. `atmos=1` requiring
Atmos and receiving a stereo result is an unsupported-capability response, not a false
Atmos claim.

### 6. BitChord host authentication boundary

Host authentication is independent from provider account authentication and from the
existing API key. It applies only to `/search` and `/stream` when
`SOMOV_BITCHORD_AUTH_ENABLED=true`. `/manifest.json` remains public. Disabling host auth
does not disable provider auth, capability gates, or playback authorization.

JWT requirements:

- compact three-part JWT; `alg=EdDSA`; Ed25519 signature; known `kid`;
- configured issuer; audience contains `bitchord-addons`;
- `exp` valid with 60 s clock skew; `iat` not in the future;
- `cnf.jwk` is EC P-256 with valid `x`/`y`;
- `none`, unknown algorithms, malformed claims/keys, and wrong signatures fail closed.

Device proof:

- `X-BitChord-Proof: v1.<timestamp_ms>.<base64url(r||s)>`;
- timestamp 10–16 digits, maximum age 120 s, no future timestamp beyond 5 s;
- raw 64-byte ECDSA P-256 r||s over
  `bitchord-addon-proof/v1\n<normalized-host>\n<timestamp-ms>\n<base64url(SHA-256(token))>`;
- configured normalized host only; no untrusted `Host`/forwarded-header trust.

### 7. JWKS fetch/cache

`{issuer}/.well-known/jwks.json` over HTTPS only. Injected fetcher and portable clock.
Cache keys 1 hour. Unknown `kid` triggers at most one refresh per 5 minutes. Timeout 5 s,
response body ≤256 KiB, bounded key count. No arbitrary user-supplied JWKS URL. A
missing key/cache yields sanitized 503 `unavailable`; no JWT/proof/key logging.

### 8. HTTP and middleware integration

Native `somov-server` only for M5:

- public `GET /manifest.json`;
- `GET /search` and `GET /stream/{id}` behind optional BitChord auth;
- existing `/health`, `/ready`, `/api/v1/*` and API-key auth unchanged;
- unsupported methods return the existing JSON 405; unknown resources JSON 404.

Manifest `bitchordAuth` is computed from the same config used by middleware. Worker,
Pages, Vercel, and Docker host routes are not expanded in M5; the server is the
authoritative BitChord host. Shared protocol code contains no Qobuz/Tidal imports.

### 9. Configuration

- `SOMOV_BITCHORD_AUTH_ENABLED` (default false; must be explicitly true in production)
- `SOMOV_BITCHORD_HOST` (required when auth enabled; normalized lowercase host[:port])
- `SOMOV_BITCHORD_ISSUER` (default `https://bitchord-auth.kushagrasingh.in`)
- `SOMOV_BITCHORD_ALLOW_DOWNLOADS` (default false)
- `SOMOV_BITCHORD_CHECK_VALID_LOSSLESS` (default false)
- `SOMOV_BITCHORD_MATCH_THRESHOLD` (default 0.95, must be 0–1)
- existing provider experimental/API-key settings remain independent.

Boolean BitChord flags are parsed strictly; typos fail startup rather than silently
disabling auth. Invalid match-threshold values fail startup unconditionally. Invalid
host/issuer/JWKS configuration fails startup when auth is enabled.

### 10. Error/status mapping

| Condition | Status |
|---|---|
| invalid query/quality/provider id | 400 |
| BitChord auth failure | 401 + `WWW-Authenticate` |
| unsupported playback/quality/Atmos/capability | 403 |
| unknown provider track | 404 |
| unsupported method | 405 |
| provider rate limit | 429 + `Retry-After` |
| invalid upstream response | 502 |
| provider/JWKS unavailable | 503 |
| unexpected sanitized failure | 500 |

Error bodies never contain provider credentials, JWTs, proofs, or signed URLs.

### 11. Quality and transport mapping

Quality is derived from `QualityResult`, never the requested preset. Strict presets
fail when the actual rendition is insufficient. Lossy labels require codec/tier
evidence. DASH manifests are labeled `dash`; encrypted manifests are rejected, not
modified. Tidal full playback remains vetoed; Tidal metadata/search remains available.

### 12. Runtime scope

M5 targets `somov-protocols` and `somov-server`. Existing M3/M4 shared API and
serverless runtimes remain regression-tested but do not expose BitChord endpoints in
M5. This avoids duplicating host middleware in TypeScript and keeps the application and
portable contracts intact.

### 13. Security/compliance

No DRM bypass, encrypted-manifest decryption, provider credential in requests/logs,
signed URL logging, audio proxy, transcoding, fabricated Atmos/Hi-Res, or account
rotation. Test cryptography uses explicit ephemeral fixtures only. No GPL BitChord
implementation code is copied.

### 14. Out of scope

- Mochy manifest/search/stream/settings/lyrics (M6).
- Persistent/shared cache, distributed single-flight, DASH cache redesign (M7).
- BitChord routes in Worker/Pages/Vercel in M5.
- Live BitChord client playback unless official client/credentials are actually
  available; mock success is not live playback evidence.

## Consequences

- Metadata-by-ID preserves M4 guarantees and supports restart-safe stateless stream
  requests.
- A malicious/incorrect provider metadata response cannot force a match; ranking still
  applies.
- BitChord host authentication adds crypto dependencies to the native protocol layer
  only.
- The server is the only M5 BitChord host; serverless adapters remain unchanged.

## Verification

M5 contract tests cover identity, search/stream fields, strict quality, errors, auth
JWT/proof/JWKS, Tidal veto, existing API regressions, and mock-provider integration.

