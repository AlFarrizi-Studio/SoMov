# ADR 0005 — Quality Resolution and Label Honesty

- Status: Accepted (M0); thresholds revised by ADR 0009
- Date: 2026-12-09

> M1.1 revision: the Hi-Res threshold is `bit_depth >= 24` or `sample_rate > 44.1 kHz`,
> not >48 kHz. See ADR 0009.

## Context

Providers accept the requested quality as a ceiling, but may return a lower rendition.
Qobuz uses unstable format IDs; Tidal accepts `HI_RES_LOSSLESS` but may respond with
16-bit. A preview may arrive with HTTP 200. Displaying labels based on the request would
produce false claims.

## Decision

1. `QualityResult` separates `requested` and `actual`.
2. The `actual` label is derived from the stream response:
   - codec/container;
   - bit depth;
   - sample rate;
   - bitrate (if present);
   - preview/encrypted flag.
3. `is_lossless` only for a verified lossless codec and not a preview.
4. `is_hi_res` only if lossless and (`bit_depth >= 24` or `sample_rate > 44.1 kHz`).
5. Atmos is a separate category; not stereo Hi-Res.
6. Strict presets (`hi_res`, `lossless`) must not be silently downgraded; if not
   available → `NotFound`/`UnsupportedCapability`.
7. `best` may lower quality, but `reason` is required.
8. No transcoding/upsampling to create quality claims.
9. `low` and `high` may point to the same file; do not invent differences.
10. Previews/samples are never returned as full tracks.

## Consequences

- Positive: host and user trust; easy audit.
- Negative: some requests will fail instead of receiving a fake "upgrade".
- Mitigation: clear error messages and suggestions for other presets.

## Rejected alternatives

- Label from the requested preset: dishonest.
- Format ID as proof: invalid when the response differs.
- Transcoding to achieve a label: prohibited.

## Compliance

Matrix and test cases are in `QUALITY.md`.
