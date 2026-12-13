# M0 Audit Report — Repository & Providers

Audit date: 2026-12-09. Method: clone the reference repositories, read the source and
documentation, record actual behavior, then verify dependency metadata via `cargo info`.
No reference code was copied into this workspace.

## 1. Audited repository snapshot

| Repository | Commit | Commit date | Application version | License |
|---|---|---|---|---|
| `confnameless/confih-addon` | `cdaea2a624e08d5f733cd1fbbcfad2963f2c69ef` | 2026-11-22 | addon 2.6.1 | GPL-3.0 |
| `kushagrasinghx/BitChord` | `06b658585891248bb7dafa117000b22540a96673` | 2026-12-07 | 1.10.1 | GPL-3.0 |
| `realidkroo/Mochy-Music` | `1d42419ad781da376f6baec3fd805804ed4062e5` | 2026-12-09 | 10.1.0 build 1319 | GPL-3.0 |

Note: all three repositories are GPL-3.0 licensed. SoMov remains MIT OR Apache-2.0 and
only uses those repositories as references for behavior/architecture. Details are in
`LICENSE_AUDIT.md`.

## 2. Confih Addon — main findings

### 2.1 Architecture

Confih is a Python HTTP addon (FastAPI + httpx + pydantic) that implements three addon
endpoints (`/manifest.json`, `/search`, `/stream/{id}`) and several operational
endpoints. Audio is not proxied: responses contain signed CDN URLs that the client
downloads directly. The search/metadata/stream cache uses TTL + LRU + single-flight.

Audited files: `app/qobuz.py`, `app/tidal.py`, `app/pool.py`, `app/quality.py`,
`app/models.py`, `app/config.py`, `app/cache.py`, `app/ratelimit.py`, `app/main.py`,
`scripts/qobuz_login.py`, `docs/SELF-HOSTING.md`, `.env.example`, `LICENSE`, `SECURITY.md`.

### 2.2 Qobuz

- Base API: `https://www.qobuz.com/api.json/0.2`; the source comments state that this API
  is **undocumented**.
- Endpoints used: `track/search`, `track/get`, `user/login`, `user/get`,
  `favorite/getUserFavorites`, `track/getFileUrl`.
- Headers: `X-App-Id`, `X-User-Auth-Token` (only for authenticated requests).
- `track/getFileUrl` requires `request_sig` = MD5 of
  `trackgetFileUrlformat_id{fmt}intent{intent}track_id{id}{ts}{app_secret}` with
  `request_ts` as an integer in Unix seconds. This is a signing mechanism that is not
  publicly documented.
- Observed format IDs: `27` (Hi-Res up to 24/192), `7` (Hi-Res up to 24/96),
  `6` (CD FLAC 16/44.1), `5` (MP3 320). The source itself confirms that these IDs are the
  plan ("up to"), not evidence of the actual rendition.
- Quality plans: `max` = `(27,7,6,5)`, `lossless` = `(6,5)`, `high` = `(5,)`,
  `low` = `(5,)`.
- Sample/preview detection: `sample == true` or `range=20-30` in the URL → treated as a
  failure, not a full track. This is exactly the risk prohibited by the SoMov
  specification.
- `restrictions` may contain codes that still produce a full URL
  (`FormatRestrictedByFormatAvailability`, `SampleRestrictedByRightHolders`).
  The implementation stores coded renditions as a fallback and selects a "clean"
  rendition when one is available.
- Token: login token exchange via `user/login` (`user_id` + `user_auth_token` + `app_id`),
  refresh lock, 30-second guard to prevent a login loop, atomic token file `chmod 0600`.
- Password login uses MD5(password), only as an explicit option.
- Rate limit: default token bucket 10 req/s, burst 20, concurrency 16; respects
  `Retry-After` (maximum 60 seconds) and bounded backoff 0.5→8 seconds.
- Geo check: catalogue query "daft punk"; a total of 0 is considered an IP in an
  unserved country. Confih suggests a proxy/VPN to change the egress IP. **SoMov will
  not implement geo bypass.**
- Confih supports multiple Qobuz accounts and round-robin to get around per-account
  limits. **This behavior is rejected for SoMov** (prohibited by the specification and
  risky under the ToS).

### 2.3 Tidal

- Auth: OAuth2 device authorization at `https://auth.tidal.com/v1/oauth2/device_authorization`,
  token polling at `/token`, scope `r_usr w_usr w_sub`. Refresh uses
  `grant_type=refresh_token`.
- The hardcoded client identifiers come from the Tidal app (Android Automotive,
  Fire TV, legacy Android TV). Secrets are **not** in the repo; they are read from the
  environment (`TIDAL_ATMOS_CLIENT_SECRET`, `TIDAL_FIRE_TV_CLIENT_SECRET`,
  `TIDAL_LEGACY_CLIENT_SECRET`). This is still the "client owned by another app"
  pattern that must not be adopted without a clear permission path.
- Catalogue API: `https://api.tidal.com/v1`; search `search/tracks`, metadata
  `tracks/{id}`, sessions `sessions`, subscription `users/{id}/subscription`.
- Playback: `tracks/{id}/playbackinfopostpaywall` then `tracks/{id}/playbackinfo`,
  parameters `playbackmode=STREAM`, `assetpresentation=FULL`, `audioquality=...`,
  optional `audioMode=DOLBY_ATMOS`. This is a playback endpoint that is not documented
  as a public API and does not prove full playback rights.
- Playback response: base64 manifest.
  - `vnd.tidal.bts`: JSON containing `urls`, `codecs`, `encryptionType`. Encryption other
    than `NONE` is rejected.
  - `dash+xml`: MPD; if there is a single `BaseURL` without `SegmentTemplate`, the URL is
    extracted directly; otherwise the MPD (~2 KB) is stored and served via `/dash/{id}.mpd`.
- Formats: FLAC 16/44.1, FLAC 24/96–192, E-AC-3 JOC (Atmos), AC-4. Quality labels are
  derived from the actual codec/bit depth/sample rate.
- Errors: `4005` (asset not ready) and `4034` (no content matching client capabilities)
  are classified as track unavailable, not auth revocation; other 401/403 are treated
  as auth errors; 429 triggers a cooldown.
- Confih uses `HI_RES_LOSSLESS`, `LOSSLESS`, `HIGH`, `LOW` as quality values.
- Honest status: all of these Tidal playback paths are **experimental/undocumented**.
  There is no evidence yet that the client credentials used have full playback rights.

### 2.4 Shared resolver (`pool.py`)

- Search: Qobuz primary → Tidal fallback; merge results with the ISRC key when available,
  otherwise `base_title|primary_artist|duration/4`; Atmos is stored as a companion.
- Failover matching `_tracks_match`: exact ISRC wins; otherwise titles must match after
  normalization, artists must be compatible, and duration must be ±5 seconds (strict
  default). Missing duration = unverifiable, rejected unless ISRC matches. This aligns
  with the principle "do not force the first search result".
- Resolution: a rendition below the target bit depth is stored as a fallback, the next
  account is tried; if another provider offers a higher rendition, that rendition wins
  (`_better_on_other_platform`).
- Signed URLs are given an `expiresAt` of about 1 hour; MPD cache is 2 hours with a
  48 MB cap.
- BitChord addon auth is verified with an Ed25519 JWT + ECDSA P-256 proof; the verifier
  file is vendored at `app/vendor/bitchord_addon_auth.py` and is claimed to come from
  official BitChord documentation.

### 2.5 Tests available in Confih

`tests/`: `test_qobuz.py`, `test_tidal_failover.py`, `test_contract_v110.py`,
`test_cache.py`, `test_api.py`, `test_m1_caching_routing.py`, and others.
`tests_e2e/`: HTTP + browser journeys. These tests are useful as scenario references,
not for copying.

## 3. BitChord — addon contract

Full details are in `docs/integrations/BITCHORD.md`. Summary:

- Three GET endpoints: `/manifest.json`, `/search?q=...`, `/stream/{id}`.
- Manifest: `id`, `name`, `version`, `resources`, `settings`, `allowDownloads`,
  `checkValidLossless`, `bitchordAuth`. Empty `resources` or resources containing `search`
  are considered playable.
- Search: `tracks[]` with `id`, `title`, `artist`, `album`, `duration` (seconds),
  `artworkURL`, `albumArtworkURL`, `format`, `audioQuality`, `audioMode(s)`,
  `atmos`, optional `streamURL`. The `isrc` field is sent but **not read** by
  BitChord 1.10.1.
- Stream: `url`, `format`, `quality`, `codec`, `container`, `manifest`
  (`none`/`dash`/`hls`), `encrypted`, `sampleRate`, `bitDepth`, `bitrate`,
  `audioMode(s)`, `error`. `manifest` is a transport label, not a URL.
- `expiresAt` is sent by the addon but **not read** by BitChord 1.10.1; the client
  stores the stream URL for 5 minutes.
- Optional auth `bitchordAuth`: EdDSA JWT token (Ed25519, JWKS) + proof
  `v1.<timestamp_ms>.<base64url(r||s)>` over
  `bitchord-addon-proof/v1\n<host>\n<timestamp_ms>\n<base64url(SHA-256(token))>`
  with ECDSA P-256. The manifest remains public; `/search` and `/stream` require the
  header. 401 uses `WWW-Authenticate: BitChord ... error="..."`.
- Errors: 404 = miss; 429 = back-pressure with `Retry-After`; 5xx = unavailable.
  Error bodies are not parsed by the client, but a consistent JSON envelope is still used.

## 4. Mochy — song source contract

Full details are in `docs/integrations/MOCHY.md`. Summary:

- The song source is a **web module**: `GET /manifest.json`, `GET /search?q=`,
  `GET /stream/{id}`, optional `/lyrics` and `/metadata`. Headers
  `Accept: application/json`, `User-Agent: Mochy`; all manifest settings are sent
  as query parameters.
- Minimal manifest: `id`/`name`, `resources` must contain `search` to be considered a
  song source, `settings` (key/default/options), `version`. There is no `apiVersion`.
- Search: `tracks[]` with `id`, `title`, `artist`, `album`, `duration` (seconds;
  >10000 is read as ms), `isrc`, optional `streamURL`. Mochy uses its own matcher
  and does not validate quality claims.
- Stream: `url`, `format`, `manifest`/`mediaType`, `codec`, `quality`,
  `sampleRate` (Hz or kHz <1000), `bitDepth`, `encrypted`, `atmos`.
  `manifest`/`format` values of `dash`/`mpd` trigger DASH; `hls`/`m3u8` trigger HLS.
- Quality values sent by Mochy: `LOSSLESS`, `HI_RES_LOSSLESS`, `HIGH`, `LOW`
  (or the nearest manifest option). Atmos is sent as `atmos=auto` only when the
  device supports it.
- No auth header; credentials can only pass through text settings → query parameters.
  Maximum 5 redirects; maximum 10 MB response; rate limit 150 req/10 seconds;
  Media3 uses HTTP Range for seeking.
- Errors: non-2xx status = miss/unavailable; error body not required.

## 5. Provider verification and audit limitations

- Confih's `docs/SELF-HOSTING.md` (lines 78–93) explicitly states:
  - "Official API playback | Partner-only" for Qobuz;
  - "Only through the official Player SDK; third-party apps get previews" for Tidal;
  - the Tidal path used by the addon is "Unofficial web API, with more auth/manifest
    churn".
  This supports the conservative status: Qobuz experimental, Tidal playback disabled.
- The official Tidal portal (`developer.tidal.com`) is reachable, but its content is
  rendered by JavaScript; a static fetch only returns the page title. Detailed
  documentation and playback terms cannot be verified from this environment.
- The Qobuz portal (`developer.qobuz.com`) cannot be reached from this environment.
- Therefore, integration status is set conservatively:
  - Qobuz: **Experimental** until M2 verifies the account, entitlement, and terms of
    use with the user's own credentials.
  - Tidal search: **Experimental**; Tidal full playback: **Disabled** until a lawful and
    verified access path exists (official API/partnership/Player SDK).
- The Tidal playback endpoint and Qobuz signing above must not be called an "official API"
  without evidence of official documentation.
- There was no live provider testing at M0. All behavior above comes from the reference
  source and in-repo documentation.

## 6. Decisions made for SoMov

1. One core resolver; BitChord and Mochy are only protocol adapters.
2. Qobuz primary, Tidal secondary; failover only with proof of the same recording.
3. Qobuz format IDs are treated as changeable observations, not a contract.
4. Tidal playback is disabled by default; the adapter returns `UnsupportedCapability`
   when the capability gate has not passed, not a preview URL.
5. No multi-account rotation, geo bypass, proxy to evade limits,
   DRM circumvention, or secret extraction from third-party binaries.
6. BitChord auth is reimplemented in Rust from protocol facts; the GPL Python verifier
   is not copied.
7. Signed URL cache only until safe expiry; `expiresAt` is always included.

## 7. M0 audit limitations

- No access to users' Qobuz/Tidal accounts, so entitlement and playback have not been
  tested.
- Official provider documentation cannot be fully extracted from JS portals.
- API behavior can change at any time; all adapters must have health checks,
  typed errors, and a disable mechanism.
