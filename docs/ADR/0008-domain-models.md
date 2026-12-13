# ADR 0008 — Domain Models and M1 Validation

- Status: Accepted (M1); partially revised by ADR 0009
- Date: 2026-12-09
- License context: GPL reference for behavioral audit only; no code copied

> M1.1 revision: see ADR 0009 for URL redaction, source provenance, experimental
> opt-in, codec/container separation, deserialization validation, and the >44.1 kHz threshold.

## Context

M1 establishes a shared domain language before the Qobuz/Tidal adapters are created.
Decisions here affect the entire crate: wrong or loose types will produce false quality
claims, failover to a different track, or secret leakage.

## Decision

### 1. Provider-agnostic models

- `ProviderId`, `ProviderCapabilities`, `ProviderStatus`, `AuthenticationState`, and
  `ProviderHealth` live in `somov-core::provider`.
- `TrackQuery`, `TrackCandidate`, `TrackMatch`, `AudioRendition`, `ResolvedStream`,
  `Quality`, and `QualityResult` do not depend on Qobuz/Tidal.
- The Tidal baseline remains `full_playback = Disabled` (regression test).
- The Qobuz baseline remains `Experimental` (M2 gate).

### 2. Timestamps without a calendar dependency

`UnixTimestamp` is an `i64` newtype of seconds since the epoch. Rationale:

- does not add `chrono`/`time` before they are needed;
- easy to serialize as a number;
- adapters can convert it to RFC 3339 when forming host responses;
- expiry can be tested deterministically without a global clock.

Validation rejects values ≤ 0. `now()` is exposed for health/expiry checks.

### 3. ISRC as a value object

`Isrc` normalizes hyphens, spaces, and lowercase letters into 12 uppercase characters.
Accepted format: `CC` (two letters), `XXX` (three alphanumerics), `YY` (two digits),
`NNNNN` (five digits). Non-ASCII input is rejected. This prevents fragile raw string
comparisons and provides the `isrc_verified` guarantee in the matching engine.

### 4. Track queries may be title-only

`TrackQuery` requires a title, but the artist may be empty for free-form search.
`has_artist()` exposes that fact; the matching engine (M4) decides that title-only is not
enough for auto-selection without an ISRC. This preserves compatibility with hosts that
send only a free-form `q`.

### 5. Quality is a claim, not a request

`Quality` is the canonical preset. `QualityResult` separates `requested` and `actual`.
Validation rejects:

- `actual = Best` (must be concrete);
- Hi-Res without lossless or without resolution evidence;
- lossless with a lossy codec;
- Atmos claimed as lossless/Hi-Res;
- strict presets whose quality was downgraded;
- confidence outside 0.0..=1.0.

Initial compatibility aliases: `max`, `best`, `auto`, and `hires` map to `Best`.
Revised in M1.1: core maps `hires` to strict `HiResLossless`; the BitChord adapter maps
the legacy `hires` value to `Best`. Strict Hi-Res can also be requested with
`hi_res_lossless` (`HI_RES_LOSSLESS`). See ADR 0009.

### 6. Stream delivery invariants

`ResolvedStream` carries `preview`, `encrypted`, `transcoded`, `fallback`, and
`expires_at`. `ensure_deliverable(now)` rejects previews, DRM, expired URLs, and
transcoded Hi-Res. Stream URLs must be HTTPS, except HTTP loopback for development.
Userinfo in URLs is rejected so credentials cannot be slipped in.

### 7. Error taxonomy

- `ValidationError` for model/config values.
- `ProviderError` for adapter failures, with
  `is_retryable`/`allows_failover`/`is_auth_error` classification.
- `DeliveryError` for streams that must not be delivered.
- `ConfigError` for TOML parsing/validation.
- `SoMovError` as the resolver aggregate.

Auth/entitlement does not automatically trigger failover. Preview, not-found, rate limit,
unavailable, and invalid response may fail over.

### 8. Minimal, validated configuration

`Config` contains only routing, default quality, cache limits, and thresholds. There are
no secrets. Validation rejects:

- an empty/too-long application name;
- thresholds outside 0.0..=1.0 (including NaN);
- search limits outside 1..=50;
- caches exceeding the limits (search 1 day, metadata 7 days, stream 1 hour);
- priority 0, duplicate priorities, or Tidal preceding Qobuz when both are active;
- all providers disabled.

TOML parsing errors map to `ConfigError::Parse`; value errors to
`ConfigError::InvalidField`.

## Consequences

- Positive: M2/M3 adapters only map provider responses into already-validated types.
- Positive: quality and failover have contracts testable without a network.
- Positive: no async/HTTP dependencies in M1; fast builds and easy audits.
- Negative: `deny_unknown_fields` means adding config fields must be deliberate.
- Negative: the `hires` = Best alias must be documented so it is not mistaken for strict
  hi-res. (Revised in M1.1: core now maps `hires` to `HiResLossless`; only the BitChord
  adapter maps the legacy value to `Best`. See ADR 0009.)
- Neutral: models do not yet have provider trait implementations; M2/M3 will follow.

## M1 Dependencies

- `serde` + `serde_json`: domain serialization/deserialization and tests.
- `thiserror`: typed errors.
- `toml`: config parsing.
- No Tokio/Axum/Reqwest in M1.
- No provider API or credentials in M1.

## Compliance

No GPL code was copied. This decision is consistent with ADR 0001–0007 and
`PROVIDER_COMPLIANCE.md`; Tidal full playback remains disabled.
