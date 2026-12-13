# Mochy Song Source Integration

Audit source: `realidkroo/Mochy-Music` commit `1d42419` (app 10.1.0 build 1319),
mainly `app/src/main/kotlin/com/mochyy/mochymusic/modules/web/WebModule.kt`,
`WebModuleManifest.kt`, `ModuleRegistry.kt`, `ModuleUrlGuard.kt`, and
`docs/wiki/index.html`. Repo GPL-3.0; the contract is studied as an interoperability fact.

## 1. Module types

Mochy loads several module types:

- built-in/app module (Kotlin `SourceModule`) — not a SoMov target;
- web module (HTTP JSON) — **SoMov target**;
- local zip module (look/player/font) — does not play songs;
- zip with `url` — uses the same web module contract.

A song source is a “tiny HTTP service”; no code runs inside Mochy.
A module link can be a base URL or a `manifest.json` URL; both are normalized.

## 2. Manifest

```json
{
  "id": "somov",
  "name": "SoMov",
  "version": "0.1.0",
  "description": "Qobuz + Tidal source resolver",
  "author": "SoMov",
  "icon": "https://.../icon.png",
  "resources": ["search", "stream"],
  "settings": [
    {
      "key": "quality",
      "default": "lossless",
      "options": ["lossless", "hires", "high", "low"]
    }
  ]
}
```

Rules:

- `id` or `name` must be non-blank.
- `resources` containing `search` → song source. Empty `resources` without look/audio is also
  considered a song source. `["stream"]` alone is not a song source.
- `version` is for display/update only, not an API version; there is no `apiVersion`.
- `settings[].key` becomes a query parameter on every request. The first default value
  is sent; select defaults to the first option; toggle defaults to `"false"`; empty text is omitted.
- `quality` and `atmos` are reserved; Mochy replaces them with the stream/mix selection.
- User manifests must not contain secrets; use a text setting (the value is sent
  as a query parameter).
- Website/PWA manifests are rejected (detects `start_url`, `display`, `short_name`, `icons`).

## 3. Endpoint

| Endpoint | Method | Notes |
|---|---|---|
| `{base}/manifest.json` | GET | Module installation and verification |
| `{base}/search?q=...` | GET | Search |
| `{base}/stream/{id}` | GET | Stream resolution |
| `{base}/lyrics?...` | GET | Optional |
| `{base}/metadata?...` | GET | Optional |

API headers: `Accept: application/json`, `User-Agent: Mochy`.
Note: the manifest fetch during installation uses only `Accept`, so do not require a
User-Agent on `/manifest.json`.

Limits:

- maximum response 10 MB;
- rate limit 150 requests/10 seconds per module;
- client timeouts 12 s connect / 30 s read / 60 s call; provider budget 12 seconds;
- maximum 5 redirects; cross-host drops Authorization/Cookie;
- cookie jar disabled;
- userinfo in the URL is rejected;
- JSON requests do not carry auth headers.

## 4. Search

Request:

```http
GET {base}/search?q=<artist title>&<settings...>&quality=<value>[&atmos=auto]
```

- `q` = first artist + “ ” + cleaned title (`TrackMatcher.core`).
- There is no `album`, `duration`, `isrc`, or `videoId` in search.
- Quality sent when the manifest does not declare `quality`:
  `LOSSLESS`, `HI_RES_LOSSLESS`, `HIGH`, `LOW`.
- Atmos is sent only when the device supports it; `atmos=auto` or a manifest option.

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
      "isrc": "USABC2600001",
      "streamURL": null
    }
  ]
}
```

- `id`/`title` are required; rows without them are dropped.
- `duration` in seconds; >10000 is read as ms.
- `artist` should contain all credited artists in one line; an artist mismatch can
  produce a score of 0.
- `album` gives a 4% bonus; an exact `isrc` match = score 1.0.
- `streamURL` is optional; if present, Mochy skips `/stream`.
- Atmos is marked by `"atmos": true` or the word `atmos`/`joc`/`ec+3` in `audioMode`,
  `audioModes`, `audioQuality`, `quality`, `streamQuality`, `codec`, `format`.
- Return the 5–10 best results.

## 5. Stream

Request:

```http
GET {base}/stream/{id}?<settings...>&quality=<value>[&atmos=auto]
```

Response:

```json
{
  "url": "https://cdn.example.com/signed-audio",
  "format": "flac",
  "codec": "flac",
  "quality": "Lossless · 16-bit / 44.1 kHz",
  "sampleRate": 44100,
  "bitDepth": 16,
  "encrypted": false,
  "atmos": false
}
```

- `url` is required; it must be `http`/`https`, without userinfo.
- `format`/`manifest`/`mediaType` determine the transport:
  - `dash`/`mpd` → DASH;
  - `hls`/`m3u8` → HLS;
  - `application/vnd.apple.mpegurl` is **not** recognized; use `hls` or `.m3u8`.
- `codec` mapping: `flac`, `alac`, `aac/mp4a/m4a/mp4`, `opus/webm`, `mp3/mpeg`,
  `eac3-joc/ec3-joc/ec+3/atmos`, `eac3/ec-3`, `ac3`.
- `quality`/`audioQuality` are display labels; they are **not validated** by Mochy.
- `sampleRate` in Hz; <1000 is multiplied by 1000. `bitDepth` is only for labeling.
- `encrypted` truthy → the stream is skipped.
- `mimeType`, `headers`, `drm`, and `expires` are not read.
- Mochy does not send special headers to media URLs; the CDN must be accessible without headers.

## 6. Quality and Atmos

Four Mochy options:

| Option | Default value sent |
|---|---|
| Lossless | `LOSSLESS` |
| Hi-Res | `HI_RES_LOSSLESS` |
| High | `HIGH` |
| Low | `LOW` |

If the manifest declares `quality`, Mochy selects the nearest option:

- hi-res: `hi-res|24-bit|max`;
- lossless: `lossless|flac|alac|hi-fi|cd|16-bit`;
- high: `high|320|256|normal|standard`;
- low: `low|96|128|min`.

Rules:

- Do not send labels that do not match the response.
- Atmos is a separate mix; do not raise the stereo bit depth.
- Data saver can force `high`; honor the value received.

## 7. Errors and redirects

- Search non-2xx → `Unavailable`.
- Invalid JSON / missing `tracks` → `NotFound`.
- Stream non-2xx, missing `url`, unsafe URL, or `encrypted` → `Unavailable`.
- An error body is not required; a JSON envelope is still recommended.
- 302/307 redirects to a CDN are allowed; keep the same scheme (HTTPS→HTTPS).
- Byte ranges are supported for seeking; return `206` when possible.
- Do not return web/HTML pages for JSON endpoints.

## 8. Optional: lyrics and metadata

- `/lyrics`: query `title`, `artist`, `album`, `duration`, `isrc`, settings.
  Response: `syncedLyrics`, `lrc`, `lyrics`, or `plainLyrics` (priority order).
- `/metadata`: response fields `album`, `releaseDate`/`released`/`year`, `genres`/`genre`,
  `writers`, `producers`, `label`, `about`/`description`, `coverUrl`/`cover`/`artwork`,
  `isrc`.
- For M6, these features are optional; the core song source is only search/stream.

## 9. SoMov implementation requirements (M6)

- [ ] Manifest with `resources: ["search","stream"]`.
- [ ] All settings are sent as query parameters on search/stream.
- [ ] `q` is built from title+artist; support additional `title`/`artist` parameters.
- [ ] `quality` and `atmos` are mapped to `Quality`.
- [ ] `manifest`/`format` are set to `dash`/`hls` when relevant; the MPD/M3U8 URL goes in `url`.
- [ ] `encrypted=false`; reject encrypted streams.
- [ ] Quality labels come from the actual response.
- [ ] Range/redirect support on the CDN side (not proxied).
- [ ] Contract tests with fixtures and a mock provider.
- [ ] Test real playback in Mochy (search, stream, seeking, fallback).

## 10. License

Mochy is GPL-3.0. SoMov does not copy code; it only implements the HTTP contract.

## Implementation status (M6)

SoMov implements the web-module contract under base path /mochy:

- /mochy/manifest.json (public, no User-Agent requirement)
- /mochy/search (q required; strict quality/Atmos; max 10 rows)
- /mochy/stream/{provider}:{track-id} (metadata-by-ID + M4 resolver)

Mochy is disabled unless SOMOV_MOCHY_ENABLED=true. It has no BitChord host auth and
does not use the API key; deployment exposure must be controlled externally. Responses
never fabricate quality, codec, sample rate, bit depth, Atmos, metadata, or signed URLs.
Tidal full playback remains disabled. Optional lyrics/metadata and downloads are
deferred. Live Mochy client playback is NOT RUN without an official client/authorized
account; local contract/server tests are not live playback evidence.

## M8 compatibility

Mochy remains supported at `/mochy` with opt-in, no BitChord auth, and no User-Agent
requirement for manifest. M8 did not change its contract. M8 client audit classifies
Mochy as `NATIVE_ADDON_SUPPORTED`.
