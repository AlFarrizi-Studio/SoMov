# ADR 0012 — Typed Provider Lossy Tier Evidence

- Status: Accepted (M2.1.2.3)
- Date: 2026-12-09

## Context

M2.1.2.2 used a boolean `ProviderDeclaredQuality.lossy_tier_evidence`. That boolean
could not distinguish High/Low/Normal, and `QualityResult::validate()` only checked
`codec.is_lossy()` for High/Low. As a result, a known MP3 without provider evidence
could still be reported as `High`, and `Normal` was not validated at all.

## Decision

1. Add `ProviderLossyTier { Low, Normal, High }`.
2. Replace `lossy_tier_evidence: bool` with `lossy_tier: Option<ProviderLossyTier>`.
3. Validate `QualityResult` for actual High/Low/Normal:
   - the codec must be known lossy;
   - the provider tier must match the actual exactly.
4. Unknown codec may only be `Original`.
5. Qobuz format ID 5 may only map to `High`; no Qobuz format maps to Low/Normal before
   there is audited evidence.
6. `quality_result_for_stream()` follows the tier evidence; without evidence → `Original`.
7. JSON deserialization uses the same validation.
8. Bitrate still comes only from the provider response.

## Payload change (pre-1.0)

```json
{"is_lossless": false, "is_hi_res": false, "lossy_tier": "high"}
```

Replaces the previous boolean field. Old payloads with `High` without tier evidence are
now rejected. This change is deliberate because SoMov is not yet 1.0 and it is better
to fail closed than to accept an unproven tier claim.

## Consequences

- Positive: no lossy tier can be invented from a codec or preset.
- Positive: external JSON cannot slip in a fake High/Low/Normal.
- Negative: old payloads are incompatible; hosts must send `lossy_tier`.
- Neutral: the Tidal hard veto and provider request flow are unchanged.
