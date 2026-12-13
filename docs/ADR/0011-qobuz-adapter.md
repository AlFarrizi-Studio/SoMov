# ADR 0011 — Qobuz Adapter M2

- Status: Accepted (M2); provider integration Experimental, no live-provider test
- Date: 2026-12-09
- License reference: Confih GPL-3.0 behavior audit only; no code copied

## Context

M2 implements the Qobuz adapter based on the endpoints and behavior observed in M0.
Those endpoints are not documented as a public API; the adapter must be experimental,
must not invent URLs, and must not use a preview as a full track. No Qobuz account is
available in this environment, so real testing is performed with a mock server and the
actual provider integration is marked untested.

## Decision

### 1. Endpoints and formats

- Base: `https://www.qobuz.com/api.json/0.2` (configurable).
- Search: `track/search?query=&limit=` (limit 1–50).
- Metadata: `track/get?track_id=`.
- Stream: `track/getFileUrl` with an MD5 `request_sig`:
  `trackgetFileUrlformat_id{fmt}intent{intent}track_id{id}{ts}{app_secret}`.
- Format plan: Best/Original `27 → 7 → 6 → 5`; Hi-Res `27 → 7`; Lossless `6`;
  High/Low/Normal `5`.
- Actual labels use `format_id`, `mime_type`, `bit_depth`, `sampling_rate` from the
  response, not the requested format.

### 2. Authentication manager

- `QobuzAuthManager` uses `user/login` with `app_id`, `user_id`,
  `user_auth_token`.
- `needs_refresh(now, skew_seconds)` from the domain determines proactive refresh.
- Expired credentials are never sent to Qobuz; refreshing an expired token
  immediately becomes `AuthExpired`.
- Refresh uses a lock; a retry guard prevents login loops.
- Auth refresh failure → `ReauthenticationRequired` state, token removed from memory
  and storage.
- A 401 from a request triggers one `force_refresh` and retry; the next failure becomes
  `AuthExpired`.
- Tokens are stored in `FileTokenStorage` atomically (Unix 0600; Windows best-effort)
  or in `MemoryTokenStorage` for ephemeral/test deployments.
- Tokens never appear in `Debug`, logs, or error messages.

### 3. Qobuz provenance

Qobuz is a licensed lossless service. The adapter assigns:
- FLAC/ALAC/PCM → `SourceProvenance::Lossless`;
- lossy codecs (MP3/AAC/…) → `SourceProvenance::Lossy`.

This is a **provider-level provenance policy**, not a conclusion from the format ID or
MIME type alone. `AudioRendition::new` still accepts provenance as an explicit
parameter; the core never infers it from format/MIME. If the Qobuz contract is proven
violated (FLAC from a lossy source), the policy must become `Unknown` and the
compliance document updated.

### 4. Stream safety

- `sample == true` or a `range=20-30`/encoded URL → `PreviewOnly`; never returned as a
  full track.
- Auth/entitlement restriction → typed error.
- Format/rights restriction with a full URL may be accepted; labels remain actual.
- The signed URL includes `expires_at` from the response or a safety TTL (default 3600
  seconds).
- No DRM/transcoding; `manifest_type = None` for Qobuz.
- URLs are never logged; `ResolvedStream` Debug is redacted.

### 5. Rate limiting and reliability

- Token bucket per provider (default 10 req/s, burst 20).
- Concurrency semaphore (default 16).
- Bounded retries for 5xx/network/429; `Retry-After` is honored.
- 400/404 on getFileUrl is treated as a rendition miss and tries the next format.
- No account/IP rotation.

### 6. Testing

- Mock server tests for search, metadata, resolve, signature, format fallback, sample
  detection, rate limit, and 401 refresh.
- Deterministic auth tests: `needs_refresh`, expired token does not use the network,
  refresh success, refresh failure → reauth, retry guard, force refresh.
- No live Qobuz test; integration status remains `Experimental`.

## Consequences

- Positive: a real Qobuz adapter with error/quality honesty and direct URLs.
- Positive: secure and deterministic token lifecycle.
- Negative: endpoints/signing may change; a health check and disable are required.
- Negative: Qobuz provenance is a contractual policy, not per-stream verification.
- Negative: no real playback test yet; M2 stops for review.

## M2.1 — Hardening Patch

This patch fixes findings from the M2 review without changing the architecture.

### Experimental capability gates

- `QobuzProviderConfig.allow_experimental` defaults to `false`.
- `search`/`get_track` call the search capability gate before HTTP.
- `resolve` calls the full-playback capability gate and the authentication expiry
  check before HTTP.
- Default-disabled and no-auth behavior are tested with a mock server; no request is
  sent before the gate passes.

### Error classification

- HTTP 200 with `status=error` is still classified.
- The error body is read bounded (16 KiB), parsed if JSON, then mapped to
  configuration/signature, authentication, entitlement, rate limit, not found,
  unavailable, or invalid response.
- HTTP 400 `Invalid Request Signature` becomes `Configuration`, not `NotFound`.
- Error details are sanitized; raw bodies, tokens, and signed URLs are not included in
  error messages.
- `SampleRestrictedByRightHolders` is no longer treated as an authentication failure.
  Restrictions are separated into auth, entitlement, rights-holder/preview, and format
  availability. Only auth failure removes the token.
- Restrictions are checked before deciding a URL is unavailable.

### Codec and provenance

- Unknown MIME/format does not fall back to FLAC.
- Unknown codec/container becomes `Codec::Unknown`/`Container::Unknown`.
- `audio/mp4` does not automatically become AAC; the codec stays Unknown until
  explicit metadata is available.
- Conflicting format ID, MIME, codec, and container produce `InvalidResponse`.
- `SourceProvenance::ProviderDeclared` distinguishes a provider format claim from a
  verified source. Qobuz FLAC becomes `ProviderDeclared`; `is_lossless`/`is_hi_res`
  remain `false` because provenance has not been independently verified.
- Unknown/lossy codecs are never labeled verified Lossless/Hi-Res.

### Signed URL expiration

- Streams undergo structural validation and `ensure_deliverable(now)`.
- Expired URLs are rejected.
- One bounded re-resolution is attempted if the first URL is expired.
- Missing expiry uses a fallback TTL; future expiry is passed through; already-expired
  produces `ExpiredStream`.
- Deterministic mock tests cover future, missing, already-expired, and expiry during a
  request.

### Authentication and HTTP security

- The base URL is restricted to `www.qobuz.com`/`qobuz.com` over HTTPS, or loopback
  HTTP for mock/testing.
- Automatic redirects are disabled on the auth and API clients; credentials are not
  forwarded to another host.
- CDN URLs are validated separately: HTTPS, non-empty host, no userinfo.
- Startup token state is computed from the actual expiry.
- `valid_token` is documented as a local expiry check, not remote revalidation; the
  remote exchange happens via `force_refresh`/`user/login`.
- Windows token storage does not claim Unix 0600 equivalence; additional protection
  must use NTFS ACLs or a secrets manager.
- The app secret is no longer copied into a `String` during signing; the provider uses
  a `&str` reference for the duration of the request.

### Testing

- 38 provider tests and 15 auth tests, including mock opt-in/no-request, error body,
  restriction classification, unknown/contradictory codec, provenance, expiry,
  redirect, CDN URL, base URL policy, and token lifecycle.
- No claim of live Qobuz compatibility; all tests use a mock server.

## M2.1.1 — Expiry, CDN, and Secret Hardening

### Signed URL expiry

- Each request signing uses a new timestamp; no single timestamp is used for the entire
  HTTP sequence.
- Expiry is checked against the actual time after the response is received.
- `ensure_deliverable(now)` is called with the actual time before the URL is returned.
- Bounded re-resolution remains at most once.
- Explicit malformed `expires_at`/`expires_in` produce `InvalidResponse`; they are not
  silently replaced with a fallback TTL. Null fields are treated as absent.
- A delayed mock test verifies expiry during a request and new signing timestamps.

### CDN allowlist

- HTTPS remains mandatory.
- Hosts are allowed only for `qobuz.com` and the `*.qobuz.com` subdomain. The live CDN
  hostname has not been verified in this environment; other hosts are rejected until
  added through review.
- Userinfo, malformed URLs, arbitrary HTTPS hosts, and suffix confusion
  (`qobuz.com.evil.example`) are rejected.
- URLs are validated before entering `ResolvedStream`/the addon host.

### Provider-declared quality

- `ProviderDeclaredQuality { is_lossless, is_hi_res }` is added to `AudioRendition`
  and `QualityResult`.
- Qobuz FLAC displays codec/bit depth/sample rate and provider-declared lossless/hi-res,
  while verified `is_lossless`/`is_hi_res` remain `false`.
- `SourceProvenance::ProviderDeclared` is not changed to `Lossless`.
- Strict Lossless/Hi-Res still follows policy: no verified label without valid
  provenance.

### Bounded JSON

- Successful provider JSON: maximum 256 KiB.
- Login JSON: maximum 64 KiB.
- Error body: remains 16 KiB.
- All reads stream in chunks; Content-Length is checked when present, but is not the
  only limit.
- Oversized payload tests are added.

### Secret handling

- The MD5 signature uses incremental update; the app secret is not put into a temporary
  `String`.
- Token file serialization uses a borrowed `&str` (`TokenFileRef`), not a `TokenFile`
  copy.
- Debug redaction and secret tests are retained.

### Token storage

- Unix: the temporary file is created with mode `0600` from the start
  (`OpenOptions::mode`), then atomically renamed on the same filesystem.
- Windows: temporary file `create_new`; replacement uses best-effort backup/rollback.
  The operation is **not claimed atomic** because the platform does not guarantee it.
- Windows still does not apply a `0600`-equivalent ACL; the documentation recommends
  NTFS ACLs or a secrets manager.
- A replacement-file regression test is added.

### Health check

- Policy: `health_check` performs no HTTP when `allow_experimental = false`. It returns
  `ProviderStatus::Disabled` with an opt-in message.
- A test verifies zero requests under default-disabled conditions.

### Testing

- 45 provider tests and 17 auth tests; existing tests are retained.
- All tests use a mock server; there is no claim of live Qobuz compatibility.

## M2.1.2 — Actual Format and Quality Reporting

### Actual format identification

- `actual_format` comes only from `format_id` in the response; the requested format ID
  is never used as evidence of the actual format.
- A valid MIME may determine codec/container when the format ID is absent.
- If both format ID and MIME are unavailable, the result is
  `Codec::Unknown`/`Container::Unknown`.
- `ProviderDeclaredQuality` is only created for known codecs; an unknown codec yields
  `None`, not a provider-declared lossless claim.
- Conflicting response format ID, MIME, codec, and container still produce
  `InvalidResponse`.
- Tests: missing format/MIME, missing format + valid FLAC MIME, actual format different
  from requested, contradictory metadata, unknown does not claim provider-declared
  lossless.

### Actual quality reporting

- `format_plan()` still uses format 5 for High/Low/Normal because the observed Qobuz
  API provides only one lossy rendition.
- `quality_result_for_stream()` produces `QualityResult.actual` from the actual
  rendition:
  - verified hi-res ? `HiResLossless`,
  - verified lossless ? `Lossless`,
  - provider-declared lossless ? `Original` (native, unverified),
  - lossy ? `High`.
- High/Low/Normal producing an identical stream get the reason "single lossy
  rendition"; there is no claim that the presets differ.
- Bitrate is stored only when the response provides a valid `bitrate` field (bps); no
  bitrate is invented from the preset.
- Direct stream and no-transcoding are retained.

### Temporary secret handling

- `refresh_inner()` uses `Zeroizing<String>` for the temporary token copy.
- `LoginResult.token` uses `Zeroizing<String>`.
- Token file serialization still uses a borrowed `&str`; the app secret still uses
  incremental MD5 without a temporary String.
- No authentication architecture changes.

### CDN validation

- Fail-closed is retained. The `qobuz.com`/`*.qobuz.com` allowlist is a **domain trust
  policy**, not the result of live CDN validation. The actual CDN hostname has not been
  verified in this environment and is not added without review.
- Arbitrary HTTPS hosts, userinfo, malformed URLs, and suffix confusion remain
  rejected.

### Testing

- 51 provider tests and 17 auth tests; all M2.1.1 tests are retained.
- All tests use a mock server; there is no claim of live Qobuz compatibility.

## M2.1.2.1 — Unknown Codec Classification and Auth Response Zeroization

### Unknown codec quality classification

- `quality_result_for_stream()` no longer maps every non-lossless rendition to `High`.
- Codec `Unknown` ? `Quality::Original` with the reason "codec unknown; quality
  classification unavailable"; never `High`, never provider-declared Lossless/Hi-Res.
- Known lossy codec (including MP3 from the audited Qobuz format 5 contract) ? `High`.
- Bitrate still comes from a valid `bitrate` in the response (bps); no bitrate from the
  preset.
- Provider-declared FLAC remains `Original` with the reason that provenance is not
  verified.

### Authentication response zeroization

- The raw login response body is read into `Zeroizing<Vec<u8>>`.
- The login response is deserialized into a typed `LoginResponse`; the
  `user_auth_token` field uses `SecretStringValue`, which moves the string into
  `Zeroizing<String>` during deserialization.
- `refresh_inner()` uses `Zeroizing<String>` for the current token.
- The raw token file read buffer uses `Zeroizing<Vec<u8>>`; the token file field uses
  `ZeroizingString` and is moved directly into `StoredToken`.
- The authentication API, token file format, refresh behavior, Debug redaction, and
  existing tests are unchanged.
- There is no change to Qobuz signing or the provider request flow.
- The Tidal hard veto is unchanged.

### Testing

- 54 provider tests and 17 auth tests; all previous tests are retained.
- Unknown codec, known MP3, actual bitrate, auth parsing, and token storage are tested
  with a mock server.

## M2.1.2.2 — Lossy Tier Evidence and Login Buffer Cap

### QualityResult unknown codec validation

- `QualityResult::validate()` now requires `actual` High/Low to have a known
  `codec.is_lossy()`. An unknown codec cannot get actual High or Low, including
  through JSON deserialization.
- A lossy codec alone does **not** automatically prove the High tier. The lossy tier
  requires provider evidence: `ProviderDeclaredQuality.lossy_tier_evidence`.
- `lossy_tier_evidence` is only populated when the response includes the audited Qobuz
  format identifier (format 5). A MIME-only MP3 without an actual format ID is not
  considered evidence.
- `quality_result_for_stream()` maps:
  - verified hi-res/lossless ? verified preset,
  - provider-declared lossless ? `Original`,
  - known lossy + tier evidence ? `High`,
  - known lossy without evidence or unknown codec ? `Original` with a reason.
- Bitrate still comes only from the response; no tier/bitrate from the requested
  preset.
- `format_plan()` is unchanged; the ADR is unchanged for the plan.

### Login response buffer

- The bounded login reader uses `Zeroizing<Vec<u8>>` with a capacity of `64 KiB`
  allocated up front so normal reads do not realloc.
- Content-Length check, streaming chunk read, hard 64 KiB maximum, `SecretStringValue`,
  and `Zeroizing<LoginResult>` are retained.
- Zeroization guarantees buffers owned by SoMov; internal HTTP/TLS/OS copies are
  outside this crate's control and are not claimed safe.

### Testing

- 56 provider tests and 18 auth tests; all previous tests are retained (two M2.1.2
  tests were updated to include explicit tier evidence, as required).
- All tests use a mock server; there is no claim of live Qobuz compatibility.

## M2.1.2.3 — Typed Provider Lossy Tier Evidence

### Problem

M2.1.2.2 only checked `codec.is_lossy()` for `High`/`Low`. A known MP3 with no
`ProviderDeclaredQuality` could still report `High`, and `Normal` had no dedicated
validation. A boolean evidence flag also could not distinguish tiers.

### Decision

- New `ProviderLossyTier { Low, Normal, High }` in `somov-core::codec`.
- `ProviderDeclaredQuality.lossy_tier_evidence: bool` is replaced by
  `lossy_tier: Option<ProviderLossyTier>`.
- `QualityResult::validate()` now requires, for actual `High`, `Low`, or `Normal`:
  1. a known lossy codec;
  2. explicit provider evidence for exactly that tier.
  Unknown codec may only be `Original`; `Normal` is validated like the other lossy
  tiers (previously unvalidated).
- `AudioRendition::validate()` rejects `lossy_tier` on unknown/lossless codecs and on
  Atmos.
- Qobuz mapping: only audited format ID 5 maps to `ProviderLossyTier::High`. No Qobuz
  format maps to `Low` or `Normal`.
- `quality_result_for_stream()` derives actual quality from the attested tier:
  `High`?`High`, `Normal`?`Normal`, `Low`?`Low`, no evidence?`Original`. It does not
  invent a tier from the requested preset, and bitrate still comes only from the
  provider response.
- JSON deserialization uses `#[serde(try_from = ...)]`, so the same validation runs
  for external payloads.

### Serialized payload change (pre-1.0)

`ProviderDeclaredQuality` in JSON changes from:

```json
{"is_lossless": false, "is_hi_res": false, "lossy_tier_evidence": true}
```

to:

```json
{"is_lossless": false, "is_hi_res": false, "lossy_tier": "high"}
```

`lossy_tier` is optional and defaults to absent. This is a deliberate pre-1.0 schema
change; old `QualityResult` payloads carrying a lossy `High` without tier evidence are
now rejected instead of silently accepted.

### Test changes with documented reasoning

- `known_lossy_codec_can_report_high` ? `known_lossy_codec_can_report_high_with_tier_evidence`:
  requirement now demands explicit evidence; coverage is kept and strengthened.
- `missing_bitrate_does_not_create_a_tier` and
  `quality_result_rejects_inconsistent_actual_flags` now supply tier evidence, because
  `High` without evidence is intentionally invalid. Both still assert their original
  invariants.
- `lossy_presets_report_identical_actual_quality`: reason text now reports the actual
  High tier for Low/Normal requests rather than claiming all three collapse. The
  Qobuz single-lossy-rendition behavior is preserved.

### Testing

- 122 core tests, 18 auth tests, 56 provider tests, 3 protocol tests, 3 integration
  tests. No coverage removed.
- Tidal hard veto unchanged.
