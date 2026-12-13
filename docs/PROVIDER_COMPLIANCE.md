# PROVIDER COMPLIANCE & RISK REGISTER

This document records Qobuz/Tidal integration risks and the rules that bind the implementation.
Status follows the capability model: `Supported`, `Experimental`, `Disabled`, `Unavailable`.

## 1. Compliance principles

1. Users must have their own account and subscription.
2. SoMov does not share, sell, or stream other people's accounts.
3. No bypass of subscription, entitlement, geo restrictions, DRM, or rate limits.
4. No secret extraction from third-party APKs/binaries/apps.
5. No preview is labeled as a full track.
6. No quality claims that the response does not support.
7. Undocumented endpoints are treated as experimental and can be
   disabled without hidden workarounds.

## 2. Risk register

| # | Risk | Impact | Status | Mitigation |
|---|---|---|---|---|
| R1 | Qobuz uses an undocumented endpoint/signing | Integration can stop at any time; ToS risk | Open | Experimental adapter; M2 capability gate; health check; fast disable |
| R2 | Qobuz app secret comes from an unauthorized party | Legal/ToS violation | Open | Only credentials the operator is entitled to use; documentation; no extraction |
| R3 | Qobuz token leaks | Account misuse | Mitigated by design | Secret store, redaction, no logging, 0600, zeroize |
| R4 | Qobuz returns a sample with 200 OK | Preview labeled as a full track | Mitigated by design | Detect `sample`/`range=20-30`; mandatory test |
| R5 | Qobuz format ID changes | Wrong label/quality | Open | Do not hardcode as a contract; validate the response; test |
| R6 | Tidal client credentials are not authorized | ToS violation; account blocked | Open | Operator-owned clients only; playback disabled by default |
| R7 | Tidal playback endpoint is unofficial | Fragile integration/legal risk | Open | `full_playback = Disabled` until an official audit passes |
| R8 | Tidal returns a preview | Preview labeled as a full track | Mitigated by design | Validate manifest/asset; reject preview |
| R9 | Tidal DASH/Atmos requires host support | Host fails to play | Mitigated by design | Explicit `manifest_type`; `UnsupportedCapability` when the host does not match |
| R10 | Multi-account rotation for rate limits | ToS violation | Prohibited | Not implemented; one account per provider per deployment |
| R11 | Geo bypass via proxy/VPN | ToS violation | Prohibited | Not implemented; the operator must be in a supported region |
| R12 | DRM/encrypted stream | Circumvention | Prohibited | Reject `encrypted != false`; no decryption |
| R13 | Signed URL leaks/is reused | Unauthorized access/expired | Mitigated by design | `expires_at`, cache expiry-aware, no logging |
| R14 | Provider rate limit violated | 429/ban | Mitigated by design | Token bucket, concurrency cap, Retry-After, backoff |
| R15 | BitChord auth verified incorrectly | Addon can be called by third parties | Open | Rust implementation from protocol facts + test vectors; fail closed |
| R16 | JWKS/auth service down | All requests rejected | Accepted | 503 `unavailable`; 1-hour JWKS cache |
| R17 | Metadata mismatch → different song | Broken experience | Mitigated by design | ISRC first; strict metadata; reject ambiguous |
| R18 | Secret in logs/errors | Leak | Mitigated by design | Redaction, typed errors, review |
| R19 | Dependency license | Non-compliant distribution | Mitigated | cargo-deny allowlist; audit M0 |
| R20 | Provider changes API | Outage | Accepted | Health check; `Unavailable`; document changes |

## 3. Gate Qobuz (M2)

Before Qobuz is enabled for users:

- [ ] The operator has an active Qobuz account and a subscription that includes streaming.
- [ ] The app id/secret was obtained through an authorized channel.
- [ ] Tokens come from the operator's own account, not someone else's.
- [ ] Test search, metadata, resolve, sample detection, and expiry.
- [ ] Test 401/403/429 and confirm the classification is correct.
- [ ] Test that a preview is never returned.
- [ ] Read and record the relevant provider terms.
- [ ] Project owner reviews the results.

If the gate fails: Qobuz remains `Experimental`, or `Disabled` if there is no authorized path.

## 4. Gate Tidal (M3)

### 4.1 Search/metadata

- [ ] Client credentials are operator-owned and authorized.
- [ ] The Client Credentials token is obtained and refreshed successfully.
- [ ] Refresh succeeds and the token is stored securely.
- [ ] Search/metadata works; errors 4005/4034 are classified correctly.
- [ ] No playback endpoint is used.

### 4.2 Full playback

- [ ] Audit official Tidal documentation (developer portal/terms/Player SDK).
- [ ] Written evidence that the client is allowed to perform full playback.
- [ ] Confirmation that the manifest/CDN method does not require DRM circumvention.
- [ ] Test that the response is a full asset, not a preview.
- [ ] Test FLAC lossless and, where supported, Hi-Res/Atmos.
- [ ] Test the DASH manifest and expiry.
- [ ] Project owner reviews compliance.

If any item is not met: `full_playback = Disabled` and `resolve()` returns
`UnsupportedCapability`. Search may remain active separately.

## 5. Explicit prohibitions

- Account rotation to avoid rate limits/subscription.
- IP/proxy rotation to avoid geo restrictions.
- Sharing one subscription to circumvent provider limits.
- Extracting a client secret from another app's APK/binary.
- Requesting provider passwords through public endpoints.
- Storing plaintext tokens without access restrictions.
- Forging BitChord tokens/proofs.
- Modifying/decrypting DRM.
- Downloading full audio to the server as the primary path.
- Calling an undocumented integration an “official API”.

## 6. Data handling

- No user database.
- Logs contain only operational metadata: provider, status, latency, and a hashed
  track id when needed; no tokens/signed URLs.
- Aggregate statistics must not identify individuals.
- Signed URL caches must not be exposed to public endpoints.
- Errors returned to the host are sanitized.

## 7. Rate limits and backoff

- Token bucket per provider + concurrency semaphore.
- 429: honor `Retry-After`, exponential backoff with jitter, and a retry limit.
- Do not retry requests that failed due to auth/entitlement.
- Do not make speculative requests that are not needed.
- Search cache and single-flight reduce load.

## 8. Provider changes

When an endpoint/response changes:

1. Stop the affected requests.
2. Mark the provider `Unavailable`/`Disabled`.
3. Record the time, endpoint, and symptoms (without secrets).
4. Update the documentation and ADRs if the decision changes.
5. Do not create hidden workarounds or copy new behavior without an audit.

## 9. Incidents

- Token leak: revoke the token, rotate the credential, audit access logs, and disclose if needed.
- Signed URL leak: let it expire, re-resolve, and check the logs (no URLs are logged).
- Addon auth bypass: disable the public endpoint, rotate host configuration, patch.
- Provider ban/rate limit: lower concurrency, enable caching, contact the provider if
  needed; do not add accounts/IPs.

## 10. M3 status summary

| Item | Status |
|---|---|
| Qobuz search/metadata/resolve | Implemented M2.1.1; mock-tested; live not yet tested; `Experimental` |
| Qobuz experimental gate | `allow_experimental = false` default; no HTTP before gate |
| Qobuz health check | Local-only Disabled when opt-in false; no HTTP |
| Qobuz auth/token | Token exchange, refresh guard, reauth, secure storage; base URL allowlist; redirects disabled |
| Qobuz sample/preview rejection | Implemented; regression tests |
| Qobuz error classification | HTTP 200/4xx/5xx body classification; signature 400 = Configuration; sanitized errors |
| Qobuz restriction classification | Auth, entitlement, rights-holder/preview, format separated; only auth clears token |
| Qobuz provenance policy | `ProviderDeclared` + `ProviderDeclaredQuality`; actual quality `Original` for unverified FLAC |
| Qobuz codec mapping | Actual format from response only; unknown never falls back; contradictory rejected |
| Qobuz quality reporting | Typed `ProviderLossyTier` evidence required for High/Low/Normal; format 5 = High only; unknown codec → Original; no invented bitrate |
| Qobuz temporary secrets | `Zeroizing` copies; raw login/token buffers zeroized; login buffer preallocated 64 KiB; incremental MD5 |
| Qobuz CDN security | HTTPS; allowlist is domain trust policy for `qobuz.com`/`*.qobuz.com`; not live-CDN verified |
| Qobuz response bounds | Provider JSON 256 KiB; login JSON 64 KiB; error body 16 KiB; streaming read |
| Qobuz token storage | Unix temp `0600` from creation + atomic rename; Windows best-effort/rollback, not claimed atomic |
| Tidal auth | Client Credentials implemented M3; Authorization Code/Device Login officially internal-only and not implemented |
| Tidal catalogue | Official v2 `searchResults`/`tracks` implemented; mock-tested; live not yet tested |
| Tidal quality metadata | Catalogue `mediaTags` only; not a rendition/QualityResult and not playback proof |
| Tidal entitlement | Unsupported/Unknown; no user-context endpoint for third-party |
| Tidal full playback | **Hard compile-time veto** (`TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED = false`); adapter has no playback path |
| HTTP transport | M3.2: portable `somov-http`; Reqwest only in `somov-http-reqwest`; Worker Fetch M3.5; Pages bridge not yet |
| Compliance review | M3 mock-only; no live TIDAL/Qobuz verification |
| BitChord auth | Designed; M5 |
| Mochy adapter | Designed; M6 |
| Direct stream | Qobuz adapter returns a direct signed URL; audio does not pass through the server |
| Experimental opt-in | Implemented; default `false` |
| Compliance review | M3 mock-only; no live TIDAL/Qobuz verification |

## 11. API access and shutdown (M3.1.1)

- `/api/v1/providers`, `/api/v1/search`, and `/api/v1/tracks/{provider}/{id}` on
  native and Vercel are protected by `SOMOV_API_KEY` when configured (401 if it is
  missing or wrong). The key is never logged or returned.
- `/health` is public. `/ready` is public but only returns configuration booleans.
- A public bind without a key is allowed only with `SOMOV_ALLOW_ANONYMOUS=true`; Docker
  and Vercel must be configured with a key.
- Native shutdown accepts Ctrl-C and SIGTERM, stops accepting new requests, and
  waits for in-flight work for at most 30 seconds.
- Vercel uses warm `OnceCell` state as a per-Function-instance cache, not
  durable storage. Durable tokens live in encrypted PostgreSQL; a cold start
  reloads the token and does not need to reacquire while the token is still valid.
- No playback/manifest endpoint is added.

## 12. HTTP transport (M3.2 / M3.2.1)

- Qobuz/Tidal auth and providers use only the `somov-http` contract; there is no
  Reqwest import in their production source (a regression test checks the source).
- `somov-http-reqwest` is the only native adapter. TLS verification is enabled,
  automatic redirects are `none`, timeouts are per request, and bodies are bounded.
  The native client accessor is not exposed.
- Successful responses over the limit become `InvalidResponse`; error bodies are
  limited to a 16 KiB prefix.
- Sensitive bodies use `SensitiveBody` (zeroize-on-drop) and are transferred to Reqwest
  without `.to_vec()`. Sensitive headers/queries are marked explicitly and headers use
  `HeaderValue::set_sensitive(true)`; `Debug` redacts queries, headers, and bodies, and
  `HeaderValue`/`HeaderMap` Debug shows `Sensitive`. Reqwest/hyper/TLS copies are
  not guaranteed to be zeroized.
- There are no tokens, headers, queries, or bodies in transport errors. `Retry-After`
  is parsed centrally.
- Worker and Pages do not use the native transport. Cloudflare Fetch is implemented
  in M3.5 (Worker) and Pages host Fetch in M3.6; catalogue support is claimed only
  as far as the recorded local runtime tests.
- Tidal full playback remains hard-disabled; the transport refactor adds no
  playback/manifest/CDN endpoint.

## 13. Clock failure behavior (M3.3)

- `UnixTimestamp::now()` was removed; shared business logic receives `Clock`.
- Native/Vercel use `SystemClock`; Worker uses `WorkerClock`.
- Clock errors become `Unavailable`/HTTP 503, do not fabricate expiry, and do not
  start token refresh loops.
- Clock failure tests cover Qobuz auth, Tidal auth, Qobuz provider, and the native
  `/api/v1/providers` endpoint.
- Rate limiting, latency, timeout, and backoff remain monotonic.

## 14. Token storage and encryption (M3.4)

- Token persistence uses the portable `TokenStore` contract; provider schemas remain
  separate and are bound to key scope through AAD.
- Native tokens are encrypted with XChaCha20-Poly1305, random 24-byte nonce, versioned
  envelope, and key id. Missing/invalid/old keys are handled without plaintext fallback.
- Legacy plaintext import is opt-in; default fail-closed; original file is preserved
  until operator verification.
- Native file permissions are `0600` on Unix; Windows relies on ACL and does not claim
  Unix/atomic equivalence. Cross-process CAS is not claimed.
- Cloudflare Durable Object SQLite and Vercel PostgreSQL adapters are implemented;
  Pages uses the external Durable Object binding rather than a separate storage backend.
  Cloudflare D1, Redis, and other Vercel backends are not implemented. Durable
  serverless claims are limited to the implemented/tested backends.
- Qobuz/Tidal request formats, quality, provenance, and Tidal playback veto are
  unchanged.

## 15. Cloudflare Worker runtime (M3.5)

- Qobuz/Tidal catalogue in Worker uses the shared providers through
  `CloudflareFetchTransport` and the shared application layer; no provider parsing is
  duplicated in TypeScript.
- Local Wrangler tests used mock provider endpoints only; no live provider deployment
  or credentials were used.
- Tidal full playback remains disabled; Worker exposes no playback/manifest/CDN route.
  Authentication, durable token persistence, catalogue success, lossless/Hi-Res
  metadata, and experimental flags do not enable playback.
- Durable Object stores encrypted payloads only; API key protection and provider error
  redaction are preserved.
- Production deployment and live provider verification remain pending.

## 16. Cloudflare Pages runtime (M3.6)

- Pages Functions load the Rust WASM runtime and use the shared application/providers;
  TypeScript only bridges request/response, env, Fetch, clock, and DO calls.
- Local Wrangler Pages runtime with external M3.5 DO and mock provider endpoints passed
  health/ready, auth, Qobuz/TIDAL search/track, restart persistence, scope isolation,
  and ciphertext-only storage checks.
- No playback/manifest/CDN route; Tidal full playback remains disabled.
- No Pages deployment, live provider verification, or remote CI observation is claimed.

## 17. Vercel PostgreSQL runtime (M3.7)

- Vercel adapter uses shared providers/application; encrypted PostgreSQL token storage
  and PostgreSQL refresh leases.
- Qobuz/Tidal mock catalogue and track metadata passed through the Vercel state harness;
  no live provider verification or production deployment.
- PostgreSQL stores ciphertext only; ciphertext/tag tampering is rejected by
  XChaCha20-Poly1305 authentication.
- Migrations use a transaction-scoped advisory lock; concurrent cold-start tests prove
  one version row and no partial schema on failure.
- OAuth state store is hashed/single-use/expiring/scoped; it remains a storage
  capability not wired into `AppState` because no authorized OAuth flow exists.
- Tidal full playback remains hard-disabled; no playback/manifest/CDN route.
- Vercel CLI local HTTP runtime was blocked by Windows builder-cache symlink EPERM;
  documented as pending rather than faked.
- Linux CI is configured with PostgreSQL 17 and a mock provider. Remote CI execution
  was not observed in this environment; local PostgreSQL integration tests passed.

## 18. M5 BitChord stream resolution

- /stream/{id} uses metadata-by-ID + the M4 resolver; no provider-specific matching
  or synthetic TrackMatch/confidence exists in the protocol/server layer.
- Qobuz must retain its experimental opt-in, auth/entitlement/geo checks, preview
  rejection, signed URL expiry validation, and CDN host allowlist.
- Tidal PARTIAL catalogue remains metadata/search only. TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED
  remains false; Tidal stream resolution stays vetoed and cannot become a fallback.
- Search rows never claim verified Lossless/Hi-Res/Atmos from catalogue hints;
  streamURL is null. Stream responses use actual QualityResult/rendition values only.
- Encrypted/DRM, preview/sample, expired, non-HTTPS, malformed, and blank-URL streams
  are rejected. No audio proxy/transcode or manifest decryption exists.
- No provider credentials, tokens, or signed URLs are logged or returned in errors.

## 19. Mochy and M7 cache (M6/M7)

- Mochy reuses M4 metadata-by-ID, ranking, resolver, and M5 provider policy. It cannot
  fabricate identity/quality or bypass Tidal full-playback veto.
- Strict Mochy Lossless/Hi-Res may reject provider-declared-only FLAC; this is honest
  quality, not a provider failure.
- M7 search cache stores raw provider rows only and re-runs matching. Metadata cache
  revalidates provider/id. No final decision is cached.
- Signed stream URLs are never persisted; only the existing in-memory expiry-aware
  stream cache is used. Expired/preview/encrypted/DRM URLs remain rejected.
- No cache stores credentials or bypasses provider auth/entitlement/geo restrictions.

## 20. M8 client/provider audit

- BitChord/Mochy contracts and auth isolation preserved; no duplicate adapter.
- MetroList/SimpMusic/InnerTune/RiMusic are NOT_SUPPORTED without client-side changes
  because pinned trees expose hardcoded YouTube/InnerTube/NewPipe internals, not a
  generic external source interface.
- Qobuz ISRC search does not relax experimental/entitlement/preview/expiry/quality
  gates. No web-bundle secret extraction or mirror fallback was ported.
- Tidal full playback veto is tested across all qualities/configs and forged Hi-Res
  metadata. No external HiFi/mirror playback.
- NodeLink (GPL-3.0 pin) is research-only; no code copied.
