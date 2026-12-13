# DESIGN — SoMov v3

## 1. Problem

Music applications such as YouTube Music, BitChord, Metrolist, and Mochy Music play
tracks from their own catalogues. Users who also subscribe to Qobuz or Tidal often have
access to better masters, but host applications do not know how to search, match, and
retrieve those renditions.

SoMov bridges this gap: it accepts track metadata, finds the same recording on an
authorized provider, selects the best rendition that is actually available, and then
returns a signed CDN URL together with honest quality metadata.

## 2. Product

SoMov is a **source resolver and direct streaming gateway**.

Core flow:

```text
host (track metadata)
        │
        ▼
 SoMov resolver ── search Qobuz ──► match recording
        │               │
        │               ├── not found / failed ──► search Tidal (if allowed)
        │               ▼
        │         quality plan + resolve rendition
        │               ▼
        │         stream validation (sample? format? expiry?)
        ▼
 JSON: provider, codec, container, bit depth, sample rate, URL, expires_at
        ▼
host downloads audio directly from the provider CDN
```

## 3. Non-goals

- Not a music downloader and not a bulk-download service.
- Does not convert lossy audio into lossless/Hi-Res.
- Does not perform DRM circumvention.
- Does not bypass provider subscriptions, entitlements, geo restrictions, or rate limits.
- Does not collect or share provider accounts.
- Does not copy GPL code from reference repositories.
- Does not add a third provider without a specification change.

## 4. Design principles

### 4.1 Quality honesty

Quality labels are **always derived from the actual rendition response** (codec, bit
depth, sample rate, container, MIME, manifest), not from the requested preset. Qobuz
`format_id` is a plan (“up to”), not proof. Preview/sample streams must not be labeled
as a full track.

### 4.2 Recording identity matters more than speed

Exact ISRC is the primary evidence. Without ISRC, normalized titles must match, artists
must be compatible, and duration must be available and within tolerance. Live/remix/
acoustic/remaster versions must not be selected without an explicit policy. Ambiguous
results are rejected or returned as candidates, not forced.

### 4.3 Direct streaming

By default, SoMov only returns a signed URL. Audio does not pass through the server.
This keeps RAM, bandwidth, and latency low and enables HTTP Range requests from the CDN.
Streaming through the server is allowed only as an explicit option (for example, when
the host is incompatible), not as the main path.

### 4.4 Provider priority with capability gate

Qobuz is primary. Tidal is secondary. However, this order does not override the
capability gate: a provider without a legitimate playback path has status `Disabled`,
and `resolve()` returns `UnsupportedCapability`.

### 4.5 Safe failover

Failover is performed only when:

- the candidate on another provider matches as a recording (exact ISRC or strict metadata);
- the rendition is available and passes validation;
- the URL has not expired.

401/403 due to entitlement is not a reason to switch accounts or circumvent the
provider. The second provider is tried only with an authorized account that has its own
access.

### 4.6 Secrets never leak

Tokens, passwords, app secrets, signed URLs, and proofs must not appear in logs,
manifests, admin responses, or error messages. Credentials are stored separately from
public config.

## 5. Quality presets

| Preset | Behavior |
|---|---|
| `best` (Best Available) | Best rendition that is actually available; may fall back to lossy when no lossless rendition exists |
| `hi_res` (Hi-Res Lossless) | Strict: only lossless with bit depth ≥24 or sample rate >44.1 kHz; no downgrade |
| `lossless` | Strict: only lossless (FLAC/ALAC/WAV); no downgrade to lossy |
| `high` | Best available lossy |
| `low` | Lowest available lossy |
| `normal` | Only when the provider has a dedicated tier; never fabricate a tier |
| `original` | Native stream without re-encoding/transcoding |

`best` may drop one level when the requested rendition is unavailable; strict presets
may not. Every downgrade must be recorded in `QualityResult.reason`.

## 6. Operational constraints

- Only two providers: Qobuz and Tidal.
- One process can serve many hosts, but rate limits apply per provider and per client.
- Metadata caching is allowed; signed URLs may be cached only until their safe expiry.
- FFmpeg is optional and not on the main path.
- A heavy database is not required; in-memory cache + token files are sufficient.
- All admin endpoints require authentication.

## 7. Success criteria

1. The same recording is found using ISRC or strict metadata.
2. Quality labels match the actual rendition across the entire test matrix.
3. No sample/preview is returned as a full track.
4. A signed URL is never returned after expiry.
5. Failover never plays a different version of the song.
6. BitChord and Mochy use the same resolver, without duplicated provider logic.
7. An unauthorized/changed provider can be disabled without hidden workarounds.
8. `cargo test`, `cargo clippy`, `cargo audit`, and `cargo deny` are clean before release.

## M8 client/provider separation

Client protocols (BitChord root, Mochy `/mochy`) are adapters over shared Application/
M4 resolution. Provider adapters (Qobuz/Tidal) remain separate. New clients are added
only when the upstream exposes an actual addon/module contract; no speculative generic
router is introduced. Unsupported clients are documented rather than patched upstream.
Provider identity, playback gates, and cache policy are preserved.
