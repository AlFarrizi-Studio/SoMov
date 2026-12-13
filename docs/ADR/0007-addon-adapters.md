# ADR 0007 — BitChord and Mochy Protocol Adapters

- Status: Accepted (M0)
- Date: 2026-12-09
- License context: BitChord and Mochy are GPL-3.0; contracts studied as facts

## Context

BitChord and Mochy both play audio from HTTP sources, but their contracts differ:
fields, auth, and the way DASH/HLS is marked are not identical. Combining the two in one
handler would produce bugs and contract violations.

## Decision

1. Two separate adapters in `somov-protocols`: `bitchord` and `mochy`.
2. Both call the same resolver functions (`search_tracks`, `resolve_track`).
3. No Qobuz/Tidal logic in the adapters.
4. BitChord:
   - GET `/manifest.json`, `/search`, `/stream/{id}`;
   - public manifest; `bitchordAuth` auth on search/stream;
   - `manifest` is a transport label, not a URL;
   - honor 404/429/5xx and `Retry-After`;
   - do not rely on `expiresAt` (client 1.10.1 ignores it).
5. Mochy:
   - GET `/manifest.json`, `/search`, `/stream/{id}`, optional `/lyrics` and `/metadata`;
   - all manifest settings become query parameters;
   - `format`/`manifest` `dash`/`mpd`/`hls`/`m3u8` determine the transport;
   - no auth header; credentials only via text settings (query);
   - reasonable maximum redirects; JSON response;
   - honor the `atmos`/`quality` values sent.
6. Response differences are normalized in the adapter, not by changing the host protocol.
7. No patches to host applications except for approved integration tests.

## Consequences

- Positive: host contracts remain valid; easy to test per adapter.
- Positive: one resolver fix applies to all hosts.
- Negative: two sets of contract tests and two error-mapping surfaces.
- Mitigation: contract tests and JSON fixtures.

## Rejected alternatives

- One "universal" endpoint: not compatible with both hosts.
- Copying adapters from the GPL repository: violates the license.
- Changing BitChord/Mochy fields to a custom format: violates the contract.

## Compliance

Details are in `docs/integrations/BITCHORD.md` and `docs/integrations/MOCHY.md`.
