# ADR 0009 — M1.1 Security, Provenance, and Capability Hardening

- Status: Accepted (M1.1, patched by M1.1.1)
- Date: 2026-12-09
- Partially supersedes details in ADR 0008 (without removing its history)

## Context

The M1 review found seven areas that must be fixed before M2:

1. `Debug` on `ResolvedStream` exposes signed URLs.
2. Codec losslessness is not separated from source provenance.
3. `Experimental` capabilities are automatically available without opt-in.
4. Tidal full playback must be truly blocked on all paths.
5. The legacy BitChord alias `hires -> Best` pollutes core semantics.
6. Codec and container are mixed (WAV/AIFF/M4A are treated as codecs).
7. Manual URL validation and deserialized models are not always validated.
8. The Hi-Res threshold must be >44.1 kHz, not >48 kHz.

## Decision

### 1. Signed URL redaction

`ResolvedStream` no longer derives `Debug`. The manual implementation displays
`url: "[REDACTED]"` and still displays non-secret metadata. JSON serialization is
unchanged and still includes the URL for hosts.

### 2. Source provenance separate from codec

- `SourceProvenance = Lossless | Lossy | Unknown`.
- `AudioRendition.codec_is_lossless` states the intrinsic property of the codec.
- `AudioRendition.is_lossless` is the effective claim, which requires:
  - an intrinsically lossless codec (`flac`, `alac`, `pcm`), and
  - `source_provenance = lossless`.
- FLAC converted from a lossy source remains `codec_is_lossless = true`, but
  `source_provenance = lossy`, `is_lossless = false`, `is_hi_res = false`.
- `QualityResult` must not label such a rendition `Lossless`/`HiResLossless`; there is a
  dedicated regression test.

### 3. Experimental opt-in

- `ProviderConfig` has `allow_experimental` (default `false`).
- `CapabilityStatus::is_usable(allow_experimental)` is the only gate:
  - `Supported` is always usable when the provider is active;
  - `Experimental` is usable only with opt-in;
  - `Disabled`/`Unavailable` are never usable.
- `ProviderCapabilities::playback_allowed`/`search_allowed` accept the opt-in flag.
- `ProviderStatusReport` carries `allow_experimental` and uses the same gate.

### 4. Tidal playback gate

- `ProviderCapabilities::ensure_playback(provider, allow_experimental)` returns
  `UnsupportedCapability { capability: FullPlayback }` if the gate fails.
- Tidal baseline `full_playback = Disabled`; tests ensure it still fails even with
  `allow_experimental = true`.
- `lossless` and `hi_res` are metadata capabilities; raising them to `Supported` does
  not open playback. Regression tests ensure this.
- `ProviderStatusReport::ensure_playback()` is the gate the resolver must use before
  requesting a stream from a provider; it also rejects providers whose health is not
  operational.

### 5. Quality parsing

- Core maps `hires` to `HiResLossless` (strict).
- The BitChord adapter (`somov-protocols::bitchord::normalize_quality`) maps the legacy
  values `hires`/`hi-res`/`hi_res`/`highres` to `Best` before calling core.
- This maintains compatibility with old hosts without making core ambiguous.

### 6. Codec vs container

- `Codec = Flac | Alac | Pcm | Mp3 | Aac | Opus | Vorbis | Eac3 | Ac3 | Ac4 | Unknown`.
- `Container = Flac | Mp3 | Mp4 | M4a | Wav | Aiff | Ogg | Webm | Unknown`.
- Canonical mapping handles `ec-3`/`e-ac-3`/`ec3`, `ac-4`, `mp4a`, `pcm_s24le`, and
  the like.
- WAV, AIFF, and M4A are never considered intrinsic codecs. A provider that reports
  only a container must be treated as an unknown codec and must not receive a lossless
  label.

### 7. URL crate and deserialization validation

- URL validation uses `url` 2.5.9 (MIT OR Apache-2.0, MSRV 1.63).
- Delivery rules remain: HTTPS required; HTTP only for development loopback.
- Userinfo in URLs is rejected.
- External models (`TrackQuery`, `TrackCandidate`, `TrackMatch`, `AudioRendition`,
  `ResolvedStream`, `QualityResult`, `Config`) use `#[serde(try_from = "...")]`
  and call `validate()` during deserialization. Raw JSON cannot slip in inconsistent
  fields or forbidden URLs.

### 8. Hi-Res threshold

- `is_hi_res_resolution` = `bit_depth >= 24` **or** `sample_rate > 44_100`.
- Boundary tests: 44.1 kHz (false unless 24-bit), 48 kHz (true), 88.2 kHz (true),
  96 kHz (true).

## Consequences

- Positive: signed URLs do not leak through `Debug` logs.
- Positive: lossless/hi-res claims cannot be made from lossy transcodes to FLAC.
- Positive: Experimental providers (including Qobuz today) are not active without opt-in.
- Positive: Tidal playback remains closed even when quality metadata is available.
- Negative: the default config does not enable Experimental capabilities; operators must
  explicitly opt in for Qobuz/Tidal after the M2/M3 gates.
- Negative: external JSON with missing/inconsistent fields will fail deserialization.
- Neutral: no Qobuz/Tidal APIs are implemented in M1.1.

## Testing

- `Debug` redaction + JSON still works.
- FLAC from a lossy source cannot become `Lossless`/`HiResLossless`.
- Unknown provenance cannot become lossless.
- Tidal playback remains disabled with opt-in.
- BitChord alias `hires` -> Best; core `hires` -> HiResLossless.
- Codec/container mapping and WAV/AIFF/M4A separation.
- URL validation via `url`, including HTTP loopback.
- Invalid model deserialization is rejected.
- Hi-Res boundary 44.1/48/88.2/96 kHz.

## M1.1.1 — Follow-up Patch

This patch fixes two findings from the M1.1 review.

### Playback authentication gate

`ProviderStatusReport::ensure_playback()` is now a complete gate and does not depend on
the caller having already run `validate()`:

1. health must be operational (`Degraded` is still operational; `Unavailable`/`Disabled`
   are rejected);
2. `full_playback` must be usable, including Experimental opt-in;
3. authentication must be valid:
   - `NotConfigured` → `AuthRequired`;
   - `Expired`/`ReauthenticationRequired` → `AuthExpired`;
   - `Authenticated`/`ExpiringSoon` → pass.

Gate order: health → capability/opt-in → authentication. With this order, a Tidal
provider with `full_playback = Disabled` still returns `UnsupportedCapability` even when
authentication is valid, and `lossless`/`hi_res` metadata does not open playback.

Regression tests cover Qobuz Available + opt-in + NotConfigured/Expired/Authenticated,
Tidal Disabled, and health Degraded/Unavailable.

### Exact quality derivation

`AudioRendition::validate()` no longer only prevents excessive claims; it checks exactly:

```text
expected_lossless = !is_atmos && codec.is_lossless() && source_provenance.is_lossless()
expected_hi_res   = expected_lossless && (bit_depth >= 24 || sample_rate > 44_100)
is_lossless       == expected_lossless
is_hi_res         == expected_hi_res
```

As a result:

- FLAC + lossless provenance + 24/96 must be `true/true`; `false/false` is rejected.
- FLAC + lossy provenance + 24/96 must be `false/false`; `true/true` is rejected.
- FLAC + unknown provenance must not claim lossless.
- FLAC + lossless provenance + 16/44.1 must be `true/false`; `is_hi_res = true` is rejected.
- `QualityResult` actual `Lossless` must not hide Hi-Res resolution, and actual
  `HiResLossless` must satisfy lossless + hi-res + provenance + resolution.

Provenance must not be inferred from format ID or MIME type. Format/ID only indicate
codec/container; provenance must come from provider metadata, stream verification, or
`Unknown`.
