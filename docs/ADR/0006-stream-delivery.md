# ADR 0006 — Direct Stream Delivery and Signed URLs

- Status: Accepted (M0)
- Date: 2026-12-09

## Context

Transcoding or proxying all audio through the server increases cost, RAM, and latency.
Providers generally offer signed CDN URLs that hosts can download directly and that
support HTTP Range. However, those URLs expire and must not be logged.

## Decision

1. Default: return a **direct CDN URL**; audio does not pass through SoMov.
2. Include `expires_at` when known; cache the URL only until `min(expiry, safe TTL)`.
3. Never return an expired URL; re-resolve at expiry.
4. Do not log signed URLs or provider tokens.
5. DASH:
   - detect `manifest_type = dash`;
   - return the MPD URL or a direct URL only if safe;
   - do not call an MPD a direct FLAC;
   - do not modify/decrypt the manifest;
   - cache the MPD no longer than its validity period and with a byte limit.
6. HLS: only if the host supports it; otherwise `UnsupportedCapability`.
7. Media processing (`somov-media`) is an optional, feature-gated component and is never
   used to create Hi-Res/Lossless claims.
8. FFmpeg is not a mandatory dependency.
9. Streaming through the server is only an explicit option for host compatibility.

## Consequences

- Positive: minimal server bandwidth/RAM; hosts use Range; low latency.
- Negative: hosts must be able to access the provider CDN (CORS/headers/geo).
- Negative: URL expiry must be handled correctly.

## Rejected alternatives

- Default audio proxy: unnecessary cost and complexity.
- Default transcoding: violates the principle and adds dependencies.
- Storing URLs forever: returns dead links.

## Compliance

No DRM circumvention; encrypted manifests are rejected. Details in `ARCHITECTURE.md`
and `PROVIDERS.md`.
