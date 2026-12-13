# ADR 0002 — Qobuz as Primary Provider

- Status: Accepted (M0); integration status Experimental
- Date: 2026-12-09
- License context: `confih-addon` GPL-3.0, not copied

## Context

Qobuz provides a broad catalog with CD-quality FLAC and Hi-Res, plus signed CDN URLs
suitable for direct streaming. However, the catalog/streaming endpoints used by the
reference implementation are not fully publicly documented, and `getFileUrl` signing
requires an app secret.

## Decision

1. Qobuz becomes the primary provider with the highest priority.
2. Integration status is **Experimental** until M2 verifies:
   - the operator's account and subscription;
   - a lawfully obtained app id/secret;
   - search, resolve, sample detection, and expiry behavior;
   - the relevant provider terms.
3. The ID format `27/7/6/5` is treated as an observation that may change, not a contract.
4. Quality labels are derived from the actual response (`format_id`, `bit_depth`,
   `sampling_rate`, `mime_type`), not from the requested ID.
5. Tokens are handled by `somov-auth` with a refresh lock, atomic write, and redaction.
6. If Qobuz is unavailable/fails, the resolver may fail over to Tidal only if the
   recording matches and Tidal passes the capability gate.
7. No geo proxy/bypass, account rotation, or samples labeled as full tracks.

## Consequences

- Positive: best source quality and primary experience aligned with the product target.
- Negative: dependence on an undocumented API; high risk of change.
- Mitigation: health checks, typed errors, fast disable, and change documentation.

## Rejected alternatives

- Making Tidal primary: Tidal playback is not clear yet and is riskier.
- Copying `qobuz.py`: violates the license and clean-room policy.
- Treating format IDs as a permanent contract: produces false labels when the response
  differs.

## Compliance

No GPL code was copied. API behavior was studied as an interoperability fact; the Rust
implementation is independent.
