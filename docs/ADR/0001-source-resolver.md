# ADR 0001 — One Core Source Resolver, Two Providers

- Status: Accepted (M0)
- Date: 2026-12-09
- License context: GPL reference for behavioral audit only

## Context

Different host applications (BitChord, Mochy, and others) have their own protocols.
Copying provider logic into each adapter would produce different behavior, duplicate
bugs, and quality violations that are hard to audit.

## Decision

1. SoMov has **one core resolver** in `somov-resolver`.
2. Protocol adapters (`somov-protocols`) only translate host requests/responses.
3. Provider adapters (`somov-providers`) only talk to Qobuz/Tidal.
4. There are only **two music providers**: Qobuz (primary) and Tidal (secondary).
5. All adapters use the `AudioProvider` trait and domain types in `somov-core`.
6. A third provider requires a specification change and a new ADR.

## Consequences

- Positive: one place for matching, quality, failover, cache, and rate limiting.
- Positive: a new host only needs to add a protocol adapter.
- Negative: traits and domain models must be stable early (M1).
- Negative: differences in host requirements must be resolved in adapters, not providers.

## Rejected alternatives

- Per-host provider logic: duplication and inconsistency.
- A single monolithic crate: hard to test and audit.
- Adding a third provider early: expands the risk surface before the quality of the
  main path is proven.

## Compliance

Implementation written from scratch in Rust. No GPL source was copied; see
`LICENSE_AUDIT.md`.
