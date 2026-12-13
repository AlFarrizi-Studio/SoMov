# ADR 0025 — M4 Matching and Resolver Policy

- Status: Accepted (M4)
- Date: 2026-12-12
- Scope: `somov-matching`, `somov-resolver`, `somov-cache`
- References: `archive/M/M4/M4-ARCHITECTURE-PROPOSAL.md`, `archive/M/M4/M4-RESOLVER-REPORT.md`,
  `archive/M/M4/M4-RESOLVER-AUDIT.md`, ADR 0005, ADR 0008

## Context

M4 must find the same recording across providers without guessing. The core
domain already provides validated `TrackQuery`, `TrackCandidate`, `Isrc`,
`TrackMatch`, `QualityResult`, `AudioProvider`, and provider failover predicates.
The provider adapters expose only one title string, one artist string, and an
optional provider version already folded into the title. Hosts may send title-only
queries, featured credits in either title or artist, and no ISRC.

The design must be deterministic, portable to wasm, honest about quality and
failover, and must not change provider parsing/selection, playback vetoes, public
routes, or runtime adapters.

## Decisions

1. **ISRC is the strongest identity.**
   - Both sides present and equal → `MatchMethod::IsrcExact`, confidence `1.0`,
     `isrc_verified = true`, regardless of title/artist/duration differences.
   - Both sides present and different → hard reject. Never fall back to metadata.
   - Query present, candidate absent → not eligible for automatic selection.
     Search may still rank the candidate; resolution must not guess.
   - Query absent, candidate present → metadata matching remains allowed.

2. **Metadata exactness is strict.**
   All of the following are required for `MatchMethod::MetadataExact`:
   - normalized base titles equal;
   - equal edition signature;
   - compatible artist credit sets, including featured-credit rules;
   - both durations present and within `5_000 ms`;
   - no conflicting ISRC.

3. **Edition descriptors are identity-bearing.**
   Live, remix, acoustic, unplugged, instrumental, karaoke, demo, radio/single
   edit, extended/club mix, remaster, mono/stereo, explicit/clean/dirty, and
   unknown descriptors are identity-bearing. Album decorations (`Deluxe Edition`,
   `Bonus Track`, `Album Version`, `Original Mix`, `From the Film ...`) are
   removed as non-identity. Remaster years are ignored, but a remaster still does
   not match the plain title without ISRC. This follows `docs/DESIGN.md` and ADR
   0005/0008: remaster/version changes are not auto-selected without policy.

4. **Featured credits are checked on both sides.**
   - A query featured credit must exist in the candidate's effective credits.
   - A candidate featured credit must exist in the query's effective credits.
   - Role differences (primary vs featured) are allowed only when the above pass,
     with a confidence penalty.
   - Conflicting featured credits reject metadata auto-selection even when the
     base title and duration match.

5. **Normalization is Unicode-safe and deterministic.**
   NFKC, lowercase, explicit Latin compatibility maps, NFKD mark removal only for
   Latin base characters, punctuation/whitespace collapse, and a bounded output
   length. Original query/candidate strings are never mutated. Non-Latin scripts
   are preserved.

6. **Fuzzy similarity is ranking-only.**
   In-repo Jaro-Winkler/token-set similarity may order search rows but never
   produces an automatic match. Fuzzy confidence is capped at `0.89`. Edition
   mismatch caps fuzzy confidence at `0.40`.

7. **Confidence is not fabricated.**
   `IsrcExact` is exactly `1.0`. `MetadataExact` uses integer basis points in
   `0.92..=0.98`: base 0.95, small bonuses for album/duration/credit exactness,
   small penalties for credit-role/extra credits. Fuzzy rows never produce a
   `TrackMatch`.

8. **Ambiguity is rejected.**
   Eligible candidates are grouped by recording identity (equal ISRC, or
   metadata-equivalent rows with durations within 2 s). If two or more distinct
   groups clear the threshold, return `SoMovError::AmbiguousMatch`; there is no
   "confidence margin" auto-win. Same-recording rows across providers form one
   group and prefer caller provider priority.

9. **Resolver identity is explicit.**
   `ResolveTarget` carries both the `TrackMatch` and the original `TrackQuery`.
   This avoids fabricating match confidence and proves identity before failover.
   M4 does not add a metadata-by-ID method to `AudioProvider`; stream-only host
   requests remain an M5 integration concern.

10. **Failover is honest.**
    Failover requires `allow_failover`, an identity query, a failover-eligible
    error (or strict quality failure), and a matching same-recording candidate in
    the other provider. Auth/entitlement/geo errors never fail over or rotate
    accounts. A secondary stream sets `fallback = true`. Tidal full playback
    remains hard-disabled and is not bypassed.

11. **Quality provenance is preserved.**
    Resolver classification mirrors the audited Qobuz helper: hi-res verified,
    lossless verified, provider-declared lossless → `Original`, known lossy tier →
    High/Normal/Low, unknown/unverified → `Original`. Strict presets that cannot
    be met return `QualityUnavailable`; no label is invented.

12. **Cache stores provider data, not decisions.**
    Search cache stores raw candidate rows keyed by provider + canonical query +
    limit; matching/re-ambiguity run on every hit. Stream cache is expiry-aware
    and never returns a dead URL. M4 has no single-flight and no persistent cache;
    those remain M7 work.

## Consequences

- Positive: deterministic behavior, no wrong-recording auto-selection, honest
  quality/failover, portable wasm-safe matching/resolver, no core/provider/route
  churn.
- Negative: strict edition and query-only-ISRC policies produce more `NoMatch`
  outcomes; stream-only resolution needs an M5 contract; Tidal cannot be a real
  playback fallback in M4.
- Mitigation: search still returns ranked fuzzy candidates; explicit failure
  reasons and ambiguity outcomes are testable; provider metadata gaps are
  documented rather than hidden.

## Alternatives rejected

- Trusting provider search order or the first result.
- Using fuzzy similarity to auto-select.
- Matching a live/remix/remaster/acoustic version without an ISRC or explicit
  policy.
- Rotating accounts or using a different provider on auth/entitlement failure.
- Claiming lossless from a provider-declared FLAC without verified provenance.
- Caching final matching decisions and letting stale policy override a new
  threshold.
