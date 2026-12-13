# QUALITY — Resolver and Honesty Rules

## 1. Purpose

The quality engine selects the rendition that is **actually available** and reports the
quality that is **actually received**. It must not make claims unsupported by stream
data.

## 2. Canonical presets

| Preset | Request value | Behavior |
|---|---|---|
| Best Available | `best` | Best available rendition; may fall back to lossy |
| Hi-Res Lossless | `hi_res_lossless` | Strict lossless + (bit depth ≥24 or sample rate >44.1 kHz); no downgrade |
| Lossless | `lossless` | Strict lossless; no downgrade to lossy |
| High | `high` | Best available lossy |
| Low | `low` | Lowest lossy that is actually available |
| Normal | `normal` | Only when the provider has a dedicated tier; never fabricate a bitrate |
| Original | `original` | Native stream without re-encoding |

Accepted core aliases: `max`, `best`, `auto`, `hires`, `hi-res`, `hi_res`,
`hi_res_lossless`, `flac`, `cd`, `320`, `128`, `96`, `min`, `normal`, `original`.
In core, `hires` means **strict** `HiResLossless`. The BitChord adapter maps the legacy
BitChord value `hires` to `Best` before calling core; see
`docs/integrations/BITCHORD.md`. Normalization must be documented and tested.

## 3. Plan per provider

### 3.1 Qobuz

| Preset | Plan (format ID) |
|---|---|
| `best` | 27 → 7 → 6 → 5 |
| `hi_res` | 27 → 7 (actual validation ≥24 bit or >44.1 kHz) |
| `lossless` | 6 (lossless validation) |
| `high` | 5 |
| `low` | 5 |
| `original` | best native format |

Format ID is a ceiling. The final label uses the response `format_id` + `bit_depth` +
`sampling_rate` + `mime_type`.

### 3.2 Tidal

| Preset | Plan |
|---|---|
| `best` | `HI_RES_LOSSLESS` → `LOSSLESS` → `HIGH` |
| `hi_res` | `HI_RES_LOSSLESS` |
| `lossless` | `LOSSLESS` |
| `high` | `HIGH` → `LOW` |
| `low` | `LOW` |
| Atmos | plan + `audioMode=DOLBY_ATMOS` |

Tidal quality values are also a ceiling: a non-hi-res account may answer
`HI_RES_LOSSLESS` with a 16-bit rendition. The label must follow the response.

## 4. QualityResult

```rust
pub struct QualityResult {
    pub requested: Quality,
    pub actual: Quality,

    pub codec: Codec,
    pub container: Container,
    pub codec_is_lossless: bool,
    pub source_provenance: SourceProvenance,
    pub provider_declared: Option<ProviderDeclaredQuality>,

    pub bit_depth: Option<u8>,
    pub sample_rate: Option<u32>,
    pub bitrate: Option<u64>,

    pub is_lossless: bool,
    pub is_hi_res: bool,
    pub is_atmos: bool,

    pub provider: ProviderId,
    pub match_confidence: f32,

    pub reason: Option<String>,
}
```

Rules:

- `requested` is the user preset; `actual` is the result.
- `reason` is required when `actual` is lower than `requested`.
- `match_confidence` comes from the matching engine (0.0–1.0).
- `provider` is the provider that actually serves the stream.
- `codec_is_lossless` states the intrinsic property of the codec. `is_lossless` is the
  effective claim, which also requires `source_provenance = lossless`.
- `QualityResult` deserialization re-validates every invariant; external JSON cannot
  slip in fake labels.

## 5. Quality derivation

### 5.1 Lossless

`is_lossless = true` only when:

- the codec is **intrinsically** lossless: `flac`, `alac`, or `pcm`; and
- `source_provenance = lossless` (verified lossless master/source); and
- the stream is not a preview/sample; and
- there is no indication of prior lossy transcoding.

WAV, AIFF, and M4A are **containers**, not codecs. A provider that reports only the
`wav`/`aiff`/`m4a` codec is treated as having an unknown codec and must not be labeled
lossless until the actual codec (for example `pcm`, `aac`, `alac`) is available.

FLAC converted from a lossy source still has `codec_is_lossless = true`, but
`source_provenance = lossy`, so `is_lossless = false` and `is_hi_res = false`. The
correct label is `High`/`Low` according to the lossy rendition, not `Lossless`.

Derivation must be exact:

```text
expected_lossless = !is_atmos && codec.is_lossless() && source_provenance.is_lossless()
expected_hi_res   = expected_lossless && (bit_depth >= 24 || sample_rate > 44_100)
is_lossless       == expected_lossless
is_hi_res         == expected_hi_res
```

A `false/false` value for FLAC + lossless provenance + 24/96 is still **rejected** as an
under-claim; both flags must exactly match the derivation result. `is_atmos` forces both
flags to `false`.

Provenance **must not be inferred from format ID or MIME type alone**. Qobuz format ID
or the MIME `audio/flac` indicates only the container/codec, not the master source.
Provenance must come from relevant provider metadata, stream verification, or `Unknown`
when it cannot be proven.

Qobuz M2.1.1 implementation note: the adapter does not infer verified lossless from
MIME/format ID. Qobuz FLAC is recorded as `SourceProvenance::ProviderDeclared` with a
separate `ProviderDeclaredQuality { is_lossless, is_hi_res }`, so the host can still see
the codec/resolution reported by the provider. Verified `is_lossless`/`is_hi_res` remain
`false`; the verified labels `Lossless`/`Hi-Res Lossless` must not be given.
Unknown/lossy codecs become `Unknown`. If independent verification is added in the
future, provenance may be raised to `Lossless` through an ADR and new tests; do not
silently change `ProviderDeclared` into `Lossless`.

Core still receives provenance as an explicit parameter and does not infer it itself.
Format ID or MIME type is never proof of provenance.

If provenance is unknown → `is_lossless = false`; do not invent one. MP3/AAC/Opus/
E-AC-3/AC-4 are never lossless.

### 5.2 Hi-Res

`is_hi_res = true` only when:

- `is_lossless == true`; and
- `bit_depth >= 24` **or** `sample_rate > 44_100`; and
- the value comes from response/stream data, not from the preset name or format ID.

Tested boundaries: 44.1 kHz is not hi-res (unless bit depth ≥24), 48 kHz is hi-res,
88.2 kHz is hi-res, 96 kHz is hi-res. Do not treat upsampling as Hi-Res. Do not treat
format ID 27 as automatically Hi-Res when the response states 16/44.1.

### 5.3 Bitrate

- Store bits/second (bps) in the domain; display kbps in adapters.
- Do not guess a lossless bitrate from sample rate × bit depth when the response does
  not provide it; use `None`.
- For lossy, use the response bitrate when present; otherwise use a codec label (for
  example “MP3 320”) only when the provider states it.

### 5.4 Atmos

- `is_atmos = true` when `audioMode`/`audioModes`/codec indicates Dolby Atmos,
  E-AC-3 JOC, or AC-4.
- Atmos is not Hi-Res stereo. Do not raise Atmos `bit_depth`/`sample_rate` to 24/192.
- E-AC-3 JOC and AC-4 require host support; if unsupported, return
  `UnsupportedCapability` or request stereo, and do not fake the format.

## 6. Labels sent to the host

### BitChord

Send actual fields:

```json
{
  "format": "flac",
  "codec": "flac",
  "container": "flac",
  "quality": "Hi-Res · 24-bit / 96 kHz",
  "sampleRate": 96000,
  "bitDepth": 24,
  "bitrate": null,
  "manifest": "none",
  "encrypted": false
}
```

- `quality` is a human-readable label, not an enum.
- `manifest` is a transport label (`none`/`dash`/`hls`), not a URL.
- `encrypted` must be `false` for supported streams.

### Mochy

Same, but the `quality`/`audioQuality` field is used as the label; `manifest`/`format`
determines DASH/HLS. Do not send `mimeType` in place of `format` for HLS, because the
Mochy parser recognizes only `hls`/`m3u8`/`dash`/`mpd`.

## 7. Special cases

| Case | Behavior |
|---|---|
| Format ID 27 but 16/44.1 | Label `Lossless · 16-bit / 44.1 kHz`, `is_hi_res=false` |
| Bit depth/sample rate missing | Codec label + `unknown`; do not claim Hi-Res |
| Preview/sample | Reject; `PreviewOnly`; try another rendition/provider |
| Encrypted/DRM | Reject; `UnsupportedCapability` |
| DASH without codec info | Label `unknown`, `manifest="dash"`; do not mention FLAC |
| `low` = `high` | Both may point to the same file; do not invent a difference |
| Hi-Res requested for lossy | Strict: `NotFound`/`UnsupportedCapability`, not a fake upgrade |
| Atmos requested but device does not support it | Return stereo or an error; do not send Atmos |

## 7.1 Actual quality reporting

- `QualityResult.actual` is derived from the actual rendition, not from the requested
  preset.
- When a provider has only one lossy rendition (Qobuz format 5), High, Low, and Normal
  produce the same actual (`High`) and must have a `reason` stating that those presets
  collapse to the same stream.
- A known lossy codec alone is **not** enough for `High`/`Low`/`Normal`. The lossy tier
  requires `ProviderDeclaredQuality.lossy_tier` that exactly matches the actual:
  - `High` → `ProviderLossyTier::High`;
  - `Normal` → `ProviderLossyTier::Normal`;
  - `Low` → `ProviderLossyTier::Low`.
- `QualityResult::validate()` rejects actual `High`/`Low`/`Normal` for an `Unknown` codec
  and for known lossy without tier evidence, including during external JSON
  deserialization.
- Qobuz format ID 5 (audited contract) maps only to `ProviderLossyTier::High`. No Qobuz
  format maps to Low or Normal.
- MIME-only MP3 without an actual format ID remains `Original`/unclassified.
- An `Unknown` codec **must not** be reported as `High`, `Low`, or `Normal`. Its actual
  is `Original` with a reason that quality cannot be determined. An unknown codec also
  must not claim provider-declared Lossless/Hi-Res.
- The `ProviderDeclaredQuality` JSON payload uses `"lossy_tier": "high" | "normal" |
  "low"` (optional); the old boolean field has been removed (pre-1.0, ADR 0012).
- Qobuz FLAC with `ProviderDeclared` provenance is reported as `Original` (native
  provider stream), not verified `Lossless`/`HiResLossless`; the reason explains that
  provenance is not yet verified.
- Bitrate is populated only when the provider response supplies a valid bitrate value.
  Bitrate must not be invented from the preset/format ID.
- Direct stream and no-transcoding are preserved.

## 7.2 Tidal catalogue metadata

- TIDAL v2 `mediaTags` (e.g. `LOSSLESS`, `HIRES_LOSSLESS`, `ATMOS`) are catalogue
  metadata, not the rendition being played.
- `TidalCatalogueQuality` stores them separately and does not form an
  `AudioRendition`/`QualityResult`.
- Lossless/hi-res metadata does not unlock playback and does not become a
  `ProviderLossyTier`.
- TIDAL does not provide the actual bitrate on the catalogue endpoints used; no bitrate
  is invented.

## 8. Best Available

Ladder:

1. FLAC 24/192
2. FLAC 24/96
3. FLAC 24/44.1–48
4. FLAC 16/44.1
5. Best lossy (AAC/MP3/Opus)
6. Lowest lossy

The ladder is used only to choose among renditions that are **already verified**. If the
provider offers only one rendition, that rendition is used and labeled as-is.

## 9. Prohibitions

- No transcoding to create a Lossless/Hi-Res claim.
- No upsampling presented as source quality.
- No preview labeled as a full track.
- No label from the requested preset when the response differs.
- No invented bitrate.
- No conversion to “Normal” from a source without a clear need.

## 10. Planned testing (M4)

- Matrix of format ID × bit depth × sample rate × MIME.
- Responses with missing fields.
- Sample/preview responses.
- Encrypted responses.
- DASH manifest with/without `BaseURL`.
- Atmos E-AC-3/AC-4.
- Strict preset vs `best`.
- BitChord/Mochy adapter labels for each case.

## 11. Runtime verification gates (M3.6 Cloudflare Pages)

Audio quality semantics were not changed by M3.6. Pages uses the same
somov-application, provider parsers, and QualityResult validation as native and
Worker. The Pages adapter is verified through:

- cargo test -p somov-runtime-cloudflare-pages;
- Node host tests for GET/POST, redirect, timeout, body limits, network and invalid
  input;
- Wrangler Pages local HTTP runtime with mock Qobuz/TIDAL and external Durable Object;
- health/ready, API-key/Bearer/constant-time auth, anonymous opt-in/denial;
- Qobuz and TIDAL search + track metadata, response equality with Worker for the same
  mock requests;
- token persistence across Pages restart with no duplicate token request;
- two independent Tidal scopes in separate DO records, ciphertext-only payload, no
  plaintext token, and no lingering refresh lease;
- unknown routes 404, query/provider errors 400, oversized body 413;
- Worker health/ready/auth/search/track regression;
- playback remains disabled: no stream, manifest, CDN, or playback endpoint exists.

Local runtime evidence is not a deployment claim. Remote CI execution and production
provider behaviour remain unverified.

## 12. M4 matching/resolver quality gates

M4 does not change the audio-quality meaning of a result. It adds recording identity
and source-resolution policy:

- ISRC equality is the only 1.0-confidence path; conflicting ISRCs hard-reject.
- MetadataExact requires normalized title, edition signature, compatible artists,
  featured-credit rules, and both durations within 5000 ms.
- Fuzzy similarity is ranking-only and capped at 0.89; it never auto-selects.
- Distinct eligible recording groups produce ambiguity, not a guess.
- Resolver failover requires the same identity query; auth/entitlement/geo errors do not
  fail over. Secondary streams are flagged as fallback.
- Quality classification mirrors the audited Qobuz evidence rules; provider-declared
  lossless remains Original, and strict lossless/hi-res can return QualityUnavailable.
- Search/stream caches store provider data, not decisions; expired URLs are never used.
- Tidal full playback remains hard-disabled; M4 adds no route or playback path.

Verification: 39 M4 crate tests and 419 total workspace tests pass locally. Matching and
resolver fixtures are offline and deterministic.

## 13. M5 BitChord quality contract

- Search rows are catalogue discovery only: no verified Lossless/Hi-Res/Atmos claim,
  no signed URL, no fabricated codec/bitrate.
- /stream maps actual ResolvedStream and QualityResult; requested quality never
  becomes a quality claim.
- Provider-declared FLAC remains distinct from verified lossless; Qobuz's audited
  provider-declared path and M4 quality rules are unchanged.
- Strict Hi-Res/Lossless requests fail honestly when actual rendition is insufficient.
- Atmos is returned only when provider evidence supports it; otherwise the request
  fails as unsupported capability or returns a safe non-Atmos result only when
  Atmos was not required.
- Preview, encrypted/DRM, expired, non-HTTPS, blank/invalid URL, and manifest
  decryption are rejected. Tidal full playback veto remains.
- M5 tests cover DASH/HLS labels, actual quality labels, expiry, metadata gaps,
  ambiguous/no-match, provider failures, and auth challenges.

## 14. Mochy and cache quality (M6/M7)

- Mochy strict quality mapping never upgrades a requested preset into an actual claim.
  Stream codec/rate/depth/Atmos come from actual rendition evidence.
- Search rows carry no verified lossless/Hi-Res claim and no signed URL.
- Qobuz provider-declared-only lossless remains distinct from verified lossless; strict
  Mochy presets fail honestly when evidence is insufficient.
- Tidal full playback veto remains in force for Mochy.
- M7 cache stores provider rows/metadata only; every search hit re-runs M4 matching so
  thresholds/policy changes take effect immediately.
- Cache expiry never returns an expired signed URL; stream URLs are memory-only.
- Cache corrupt/version mismatch is a miss, not a quality or identity claim.

## 15. M8 provider/client hardening

- Qobuz ISRC-aware search changes only the provider search text. Candidate validation,
  M4 ISRC identity, experimental opt-in, preview/expiry, and strict actual-quality rules
  are unchanged.
- Tidal full playback remains vetoed for every quality/config; forged Hi-Res catalogue
  metadata cannot unlock playback. Catalogue quality flags remain non-playback evidence.
- Client adapters do not create quality claims; BitChord/Mochy mappings remain actual
  rendition based.
- NodeLink research did not change SoMov quality semantics or fallback identity.
