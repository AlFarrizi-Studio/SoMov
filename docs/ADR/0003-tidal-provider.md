# ADR 0003 — Tidal as Secondary Provider with a Playback Gate

- Status: Accepted (M0); playback tightened by ADR 0010
- Date: 2026-12-09
- License context: `confih-addon` GPL-3.0, not copied

> M1.1.1 revision: Tidal full playback has a hard compile-time veto based on
> `ProviderId::Tidal`; see ADR 0010.
>
> M3 revision: the Device Code plan was cancelled. Official TIDAL documentation restricts
> Authorization Code and Device Login to internal applications; SoMov only
> implements Client Credentials for the catalog. See ADR 0013.

## Context

Tidal offers FLAC lossless, Hi-Res, and Dolby Atmos. The reference implementation uses
OAuth2 device code and the `playbackinfopostpaywall`/`playbackinfo` playback endpoints,
which are not proven to be an official full-playback path. The client identifier used
comes from the Tidal application, and the secret is read from the environment.

## Decision

1. Tidal becomes a secondary provider (fallback), not primary.
2. Device Code OAuth is implemented only with client credentials belonging to an
   authorized operator.
3. `full_playback` is **Disabled** by default. `resolve()` returns
   `UnsupportedCapability` until the M3 gate passes.
4. Search/metadata may be enabled separately as Experimental if permitted.
5. If playback is enabled in the future:
   - support FLAC lossless and Hi-Res;
   - support DASH manifests as manifest type `dash`, not a direct FLAC URL;
   - support E-AC-3 JOC/AC-4 Atmos only if the host is compatible;
   - reject encrypted manifests;
   - respect manifest/URL expiry.
6. Do not use client secrets from third-party binaries/APKs, do not perform DRM
   circumvention, and do not return previews as full tracks.
7. No multiple Tidal accounts to avoid rate limits.

## Consequences

- Positive: legal/ToS risk reduced; Qobuz remains the primary path.
- Negative: Tidal features may be unavailable until an official path exists.
- Mitigation: honest capability documentation and typed error messages.

## Rejected alternatives

- Enabling playback because the endpoint returns 200: not proof of access rights.
- Copying `tidal.py`: violates the license and clean-room policy.
- Hiding the "experimental" status in the UI: violates the honesty principle.

## Compliance

The full gate is in `PROVIDER_COMPLIANCE.md`. The implementation is written independently.
