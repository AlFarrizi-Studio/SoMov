# ADR 0010 — Hard Tidal Playback Veto

- Status: Accepted (M1.1.1 patch)
- Date: 2026-12-09

## Context

The capability matrix may be modified in the future or configured for experiments.
Tidal full playback has no evidence of an official path/authorization. Allowing
`full_playback = Supported` or `Experimental` to be enough to open playback would
violate the compliance gate.

## Decision

1. Add a compile-time veto:
   ```rust
   pub const TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED: bool = false;
   ```
2. `ProviderCapabilities::playback_allowed(provider, allow_experimental)` returns
   `false` for `ProviderId::Tidal` while the veto is active, regardless of the
   `full_playback` value or opt-in.
3. `ProviderCapabilities::ensure_playback(provider, allow_experimental)` returns
   `UnsupportedCapability { capability: FullPlayback }` for Tidal while the veto is active.
4. `ProviderStatusReport::is_playback_ready()` and `ensure_playback()` use the same
   provider-aware gate.
5. The veto **cannot** be opened through configuration, the capability matrix, or
   experimental opt-in. Opening it requires:
   - a code change (the constant becomes `true`),
   - a new ADR/change to this ADR,
   - M3 compliance approval with evidence of an official playback path.
6. Qobuz is not affected by this veto; Qobuz Experimental still follows the normal gate
   (`allow_experimental` + authenticated).

## Consequences

- Positive: Tidal playback remains closed even if the capability is modified to
  `Supported` or `Experimental`.
- Positive: `lossless`/`hi_res` metadata is never proof of playback access.
- Negative: changing Tidal playback requires code review, not just config.
- Neutral: Tidal search/metadata can still be developed separately in M3.

## Regression tests

- Tidal `full_playback = Supported` + authenticated → reject.
- Tidal `full_playback = Experimental` + `allow_experimental = true` → reject.
- Tidal lossless/Hi-Res metadata does not open playback.
- Qobuz Experimental + opt-in + authenticated → the normal gate opens playback.
- A compile-time assertion ensures the veto is not inactive without review.
