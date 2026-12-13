# ADR 0027 — M6 Mochy Web-Module Integration

- Status: Accepted (M6.0)
- Date: 2026-12-13
- Related: ADR 0025, ADR 0026

## Context

Mochy is a GPL-3.0 Android client that consumes a small HTTP JSON "web module".
SoMov implements only the documented interoperability contract, not Mochy code.
Mochy's manifest schema and BitChord's manifest schema are not interchangeable, and
both protocols use `/manifest.json`, `/search`, and `/stream/{id}`. Serving one root
manifest for both would break one protocol.

## Decision

### Route namespace

- Keep BitChord's accepted root routes unchanged: `/manifest.json`, `/search`,
  `/stream/{id}`.
- Serve Mochy under the explicit module base path `/mochy`:
  - `/mochy/manifest.json`
  - `/mochy/search`
  - `/mochy/stream/{id}`
- Mochy is configured with base URL `https://host/mochy`; the relative paths remain
  exactly the documented Mochy contract.
- Mochy routes are disabled unless `SOMOV_MOCHY_ENABLED=true`. This avoids exposing a
  public unauthenticated addon surface by default. BitChord JWT/proof is **not**
  required for Mochy; the existing API key remains independent and is not required.
- The server may sit behind a reverse proxy; Mochy has no defined host-auth scheme.
  Operators must restrict exposure/rate limits at the proxy if needed.

### Manifest

Mochy manifest fields: `id=somov`, `name=SoMov`, package version, description, author,
resources `["search","stream"]`, and a `quality` setting with lowercase options
`lossless|hires|high|low`. No secrets, downloads, lyrics, metadata, or unsupported
features. Manifest is fetched without User-Agent; no UA requirement exists.

### Search

- `q` required non-empty; optional `title`/`artist` override identity fields.
- Quality maps strictly:
  - `LOSSLESS`/`lossless` → `Lossless`
  - `HI_RES_LOSSLESS`/`hires` → `HiResLossless`
  - `HIGH`/`high` → `High`
  - `LOW`/`low` → `Low`
  - missing → `Lossless` (Mochy default)
- `atmos=auto` and boolean-like values are accepted; Atmos is never inferred from
  stereo metadata.
- Existing M4 resolver is used. Return at most 10 ranked catalogue rows (5–10 preferred
  when available), never final matching decisions. Provider-prefixed IDs and duration
  seconds are preserved; missing metadata stays missing; `streamURL` is null.
- No catalogue hint is promoted to verified Lossless/Hi-Res/Atmos.

### Stream

- Parse provider-prefixed ID via the shared protocol ID parser.
- Reuse M5 metadata-by-ID, M4 resolver, and shared stream validation/quality label.
  Protocol code must not implement matching or provider-specific resolution.
- Response: `url`, `format`, `codec`, `quality`, `sampleRate`, `bitDepth`,
  `encrypted=false`, `atmos`. `format` is `dash`/`hls` for transport manifests,
  otherwise the actual container/format hint. `codec` is actual provider evidence.
- Reject missing/blank/userinfo/non-http(s) URL, expired URL, encrypted/DRM,
  preview/sample, unsupported capability, and Tidal full playback.
- HTTPS required; local test hosts may be explicitly allowed only in test fixtures.
- No proxy/transcode/manifest modification. Mochy receives the direct CDN URL and
  handles Range itself. SoMov does not claim seeking support beyond what the CDN does.

### Errors

JSON errors with sanitized statuses: 400 invalid input, 404 unknown track/provider,
429 + `Retry-After`, 502 invalid upstream, 503 unavailable. 500 only unexpected.
Search non-2xx/stream non-2xx map to Mochy `Unavailable`; malformed/missing search
`tracks` maps to NotFound at the adapter boundary. No signed URLs/tokens in errors.

### Settings

Only `quality` is declared. Unknown settings are ignored safely and never alter
provider behavior. `quality` and `atmos` are reserved. No credentials in query.

### Deferred

- Optional `/lyrics` and `/metadata`.
- Mochy downloads.
- Mochy playback proxy/seeking server.
- Mochy live-client playback unless official client/authorized environment exists.
- Bundle/JSON `/bundle` features not documented in the audited contract.
- M7 persistent cache is a separate milestone, though cached provider rows may be
  reused by Mochy once implemented.

### Security/licensing

Do not copy GPL Mochy source. Implement the HTTP contract only. Keep Tidal full
playback veto, Qobuz experimental/entitlement/expiry/rules, no DRM bypass, no preview,
no credential/signed-URL logging, no unsafe redirect or cross-scheme downgrade.

## Consequences

- BitChord root compatibility is preserved; Mochy uses a distinct base path because
  manifest schemas conflict.
- Mochy public access is opt-in and unauthenticated by contract; deployment exposure
  must be controlled externally.
- Shared Application/resolver code prevents a second matching implementation.

## Verification

Automated contract/server tests cover manifest without UA, search validation/quality/
atmos/10-row limit, provider IDs, metadata gaps, stream actual quality/transport,
expiry/preview/encrypted/DRM/Tidal veto, errors, and BitChord/API regression.
Live Mochy playback is separately reported; no live claim without an actual client.
