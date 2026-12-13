# BitChord Addon Integration

Audit source: `kushagrasinghx/BitChord` commit `06b6585` (app 1.10.1), source
`app/src/main/java/com/music/bitchord/data/sources/addon/` and
`.../sources/AddonSource.kt`. The repo is GPL-3.0 licensed; the contract below is studied
as an interoperability fact, not as copied code.

## 1. Endpoint

| Endpoint | Method | Function |
|---|---|---|
| `{base}/manifest.json` | GET | Addon description; cached for 10 minutes |
| `{base}/search?q=...` | GET | Search |
| `{base}/stream/{trackId}` | GET | Stream resolution |

- GET only. No pagination (`limit`/`offset`/`cursor`).
- The base URL is normalized: a trailing `/` is removed; a final `*.json` segment is removed.
- The track id is encoded as a single path segment.
- Client headers: `Accept: application/json`, `User-Agent: BitChord/v<version>`.
- Client timeouts: read 60 seconds, call 45 seconds; addon targets: search <5 seconds,
  stream <3 seconds.
- Maximum 3 redirects; credentials are dropped when the scheme/host/port changes.

## 2. Manifest

Fields read:

```json
{
  "id": "app.somov",
  "name": "SoMov",
  "version": "0.1.0",
  "resources": ["search", "stream", "settings"],
  "settings": [
    {
      "key": "quality",
      "type": "select",
      "label": "Audio quality",
      "default": "max",
      "options": [
        { "value": "max", "label": "Best Available" },
        { "value": "lossless", "label": "Lossless" },
        { "value": "high", "label": "High" },
        { "value": "low", "label": "Low" }
      ]
    }
  ],
  "allowDownloads": 1,
  "checkValidLossless": 0,
  "bitchordAuth": false
}
```

Rules:

- `id` must be non-blank; otherwise the URL is not considered an addon.
- `resources` empty or containing `search` → playable. `stream` is not required because
  search rows may carry `streamURL`.
- `settings[].key` becomes a query parameter; `default` is sent on every request.
- `quality` options require at least 2 distinct values for the picker to appear. Values sent:
  `LOSSLESS`/`HIGH`/`LOW` from the tier, or the nearest manifest option.
- Legacy `hires`/`hi-res`/`hi_res`/`highres` values from older BitChord mean “max”.
  The SoMov adapter maps them to `Best` in `somov-protocols::bitchord::normalize_quality`
  before calling the core. The core itself treats `hires` as strict `HiResLossless`.
  New manifests should offer `max` and `hi_res_lossless` separately.
- `bitchordAuth: true` → the manifest remains public; search/stream require auth.
- `allowDownloads` and `checkValidLossless` are bool-ish (bool/number/string
  `1/true/yes/on`).
- The manifest version is displayed only; it is not compared.

## 3. Search

Request:

```http
GET {base}/search?q=<query>&quality=<value>[&title=...][&artist=...][&atmos=auto]
```

- `q` is required; an empty query is not sent.
- BitChord 1.10+ sends `title` and `artist` when resolving an already-known track.
- `atmos`: `auto` (device default if supported), `0` (select stereo), or a setting value.
- Other default settings are also sent.

Response:

```json
{
  "tracks": [
    {
      "id": "qobuz:123",
      "title": "Midnight Signal",
      "artist": "Example Artist",
      "album": "Night Drive",
      "duration": 242,
      "artworkURL": "https://...",
      "albumArtworkURL": "https://...",
      "format": "flac",
      "audioQuality": "HI_RES_LOSSLESS",
      "audioMode": "STEREO",
      "audioModes": ["STEREO"],
      "atmos": false,
      "streamURL": null,
      "isrc": "USABC2600001"
    }
  ]
}
```

- `duration` is in seconds (Double accepted); ≤0 is ignored.
- Blank `id`/`title` → the row is dropped.
- `isrc` is sent but not read by BitChord 1.10.1.
- `streamURL` is only a fallback; BitChord still calls `/stream`.
- Row quality labels are mapped to a tier: `FLAC`/`HI-RES`/`24-BIT` → LOSSLESS;
  `MP3`/`320`/`AAC` → HIGH; `LOW`/`96`/`64` → LOW; Atmos → DOLBY.
- Include 5–25 rows; the host trims them.

## 4. Stream

Request:

```http
GET {base}/stream/{id}?quality=<value>[&atmos=auto]
```

Response:

```json
{
  "url": "https://cdn.example.com/signed-audio",
  "format": "flac",
  "quality": "Hi-Res · 24-bit / 96 kHz",
  "codec": "flac",
  "container": "flac",
  "manifest": "none",
  "encrypted": false,
  "sampleRate": 96000,
  "bitDepth": 24,
  "bitrate": null,
  "audioMode": "STEREO",
  "expiresAt": "2026-12-09T10:00:00Z",
  "error": null
}
```

- `url` is required; if blank, the client uses the search row's `streamURL` or treats it as a miss.
- `manifest` is a **transport label** (`none`/`dash`/`hls`), not a URL. For DASH,
  `url` contains the MPD and `manifest` contains `dash`.
- `format` may also be a transport hint (`dash`/`hls`) as a fallback.
- `encrypted`: `false`/`"false"`/`""`/`"none"` is considered clear; any other value is rejected.
- `sampleRate` in Hz; values <1000 are treated as kHz.
- `bitDepth` 8–32.
- `bitrate` in kbps; >3000 is treated as bps.
- `expiresAt` is sent but not parsed by BitChord 1.10.1; the client caches the URL for 5 minutes.

## 5. Auth `bitchordAuth`

Headers:

```http
X-BitChord-Token: <JWT>
X-BitChord-Proof: v1.<timestamp_ms>.<base64url(r||s)>
```

Canonical proof:

```text
bitchord-addon-proof/v1
<normalized-host>
<timestamp-ms>
<base64url(SHA-256(token))>
```

- JWT: `alg=EdDSA` Ed25519, issuer `https://bitchord-auth.kushagrasingh.in`,
  audience `bitchord-addons`, claims `exp`, `iat`, `cnf.jwk` (P-256).
- Proof: ECDSA P-256 + SHA-256, maximum age 120 seconds, host-bound.
- The manifest is fetched without credentials; only search/stream return 401.
- 401 responses must include `WWW-Authenticate: BitChord realm="bitchord-addons",
  error="<code>", error_description="..."`.
- Codes: `missing`, `expired`, `invalid_token`, `invalid_proof`, `stale_proof`,
  `unavailable`.
- JWKS is cached; an unknown `kid` triggers a refresh (at most every 5 minutes).
- Do not forge tokens/proofs.

## 6. Errors and status

| Status | Client behavior |
|---|---|
| 200 + valid JSON | success |
| 200 + empty/invalid body | addon error |
| 404 | miss; for the manifest → “No manifest at that URL” |
| 401 + BitChord challenge | auth flow |
| 401 without challenge | HTTP 401 error |
| 429 | `Retry-After` backoff or 500 ms–8 s, max 2 retries |
| ≥500 | `AddonUnavailable` |
| other 4xx | error |

The error body is not parsed; a JSON envelope is still recommended:

```json
{"error":"not_found","code":"not_found","message":"..."}
```

## 7. SoMov implementation requirements (M5)

- [ ] Manifest with `bitchordAuth` matching the configuration.
- [ ] `/search` and `/stream` use the same resolver as Mochy.
- [ ] Rust auth verifier (JWT + proof) with fail-closed behavior and JWKS caching.
- [ ] `quality`/`atmos`/`title`/`artist` are mapped to `TrackQuery`/`Quality`.
- [ ] `manifest` is set to `none`/`dash`/`hls`; the MPD URL goes in `url`.
- [ ] `expiresAt` is always set when known.
- [ ] 404/429/5xx are mapped correctly; `Retry-After` is honored.
- [ ] Contract tests with JSON fixtures and a mock provider.
- [ ] Test real playback in the official BitChord client (at least one track per format).

## 8. Compatibility notes

- BitChord 1.10.1 ignores `expiresAt`; the server must still honor expiry.
- `isrc` is not read; it is still sent for future use/other tools.
- `streamURL` is not a substitute for `/stream`; implement `/stream`.
- Android does not handle base URLs with query strings well; do not require them.
- The in-repo documentation (`docs/web-app-build-prompt.md`) has stale sections;
  the source code is the behavioral reference.

## 9. License

BitChord is GPL-3.0. SoMov does not copy code; it only implements the HTTP contract.

## Implementation status (M5)

M5 implements the native somov-server BitChord host:

- GET /manifest.json is public; bitchordAuth reflects whether /search and
  /stream enforce host auth.
- GET /search returns up to 25 actual resolver-ranked catalogue rows with
  <provider>:<track-id> IDs, null-safe quality hints, and streamURL: null.
- GET /stream/{id} parses the provider prefix, recovers identity through provider
  metadata-by-ID, runs the existing M4 resolver, and returns actual
  ResolvedStream/QualityResult values. It does not proxy audio.
- Host auth is EdDSA JWT + ECDSA P-256 proof + cached JWKS. SOMOV_BITCHORD_*
  configuration is documented in .env.example and ADR 0026.
- Tidal metadata/search is available, but full playback remains hard-disabled and
  cannot be used as a playback fallback. Preview/encrypted/DRM/expired/non-HTTPS
  streams are rejected.
- Missing/unknown metadata, unsupported strict quality, and Atmos requests that do not
  produce Atmos evidence fail honestly.
- M6 Mochy and M7 persistent/single-flight cache remain out of scope.
- Local mock integration and contract fixtures pass. Official BitChord client/live
  playback remains NOT RUN because no official client/account is available.

## M8 compatibility

BitChord remains supported at its existing root routes and optional host-auth contract.
No M8 change was made to its manifest/search/stream DTOs, authentication, or stream
policy. M8 client audit classifies BitChord as `NATIVE_ADDON_SUPPORTED`.
