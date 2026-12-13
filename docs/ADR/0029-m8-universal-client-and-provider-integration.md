# ADR 0029 — M8 Universal Client and Provider Integration

- Status: Accepted (M8.0)
- Date: 2026-12-13
- Related: ADR 0025, 0026, 0027, 0028

## Research pins

| Project | Pinned commit | License | Inspection |
|---|---|---|---|
| NodeLink (`PerformanC/NodeLink`) | `0a93b7a6a27efb1139c90c1bcf3d0e8162a701e4` | GPL-3.0 (`LICENSE` verified) | 2026-12-13 |
| BitChord (`kushagrasinghx/BitChord`) | `06b658585891248bb7dafa117000b22540a96673` | GPL-3.0 | 2026-12-13 |
| Mochy-Desktop (`ryukeicii/Mochy-Desktop`) | `5bc4c159e169c73bbc9df69204a1a2014793bd23` | verified upstream | 2026-12-13 |
| MetroList (`MetrolistGroup/Metrolist`) | `e6d3deda9e29db75fd0b30dab70a06940ae23a2b` | GPL-3.0 | 2026-12-13 |
| SimpMusic (`maxrave-dev/SimpMusic`) | `0f3dc8cc1ac96f9d1c0ec3ee34ffcbc6c1ee95ff` | GPL-3.0 | 2026-12-13 |
| InnerTune (`z-huang/InnerTune`) | `bfba5ecb16795cfc93ecce73d94ca583bcec917c` | GPL-3.0 | 2026-12-13 |
| RiMusic (`fast4x/RiMusic`) | `9d1fdbfc115021c0555c4c1b8a2d7f06faad846f` | GPL-3.0, archived | 2026-12-13 |

NodeLink documentation pages were checked but are not treated as authoritative over
the pinned source. No NodeLink or client source is copied into SoMov. Research only.

## Decisions

### 1. Client adapters

- **BitChord**: preserve root `/manifest.json`, `/search`, `/stream/{id}` and its optional
  EdDSA/ECDSA host authentication exactly.
- **Mochy**: preserve `/mochy/*`, opt-in, no BitChord auth, no User-Agent requirement.
  Mochy-Desktop pin `5bc4c159...` contains the web-module manifest/search/stream
  implementation (`core/src/modules.rs`); the older `docs/integrations/MOCHY.md`
  audit pin `realidkroo/Mochy-Music` `1d42419...` is retained as historical contract
  evidence, not as the M8 pin.
- **MetroList / SimpMusic / InnerTune / RiMusic**: inspected trees show hardcoded
  YouTube/InnerTube/NewPipe-style client internals, not a generic external HTTP source
  or addon interface. They are classified `NOT_SUPPORTED` for SoMov M8. A fork/client
  patch would be required; SoMov does not modify upstream clients.
- No speculative `/api/v1/clients/...` adapter is added. A new adapter requires a real
  upstream extension contract.

### 2. Protocol adapter boundaries

Existing BitChord/Mochy adapters remain separate contracts over the same
`somov-application` and M4 resolver. No duplicate provider logic. No new generic
framework is introduced without an implemented client.

### 3. Qobuz

- Preserve experimental opt-in, auth/entitlement, preview, expiry, CDN allowlist, and
  strict quality semantics.
- Add ISRC-aware search text when `TrackQuery.isrc` is present; results still pass M4
  ISRC validation. No catalogue flag becomes playback proof.
- Direct playback remains the existing authorized `/track/getFileUrl` path; no NodeLink
  signing/credential extraction or mirror fallback is ported.
- Album/playlist/artist/recommendation endpoints are not added because no current
  SoMov Application trait/route contract requires them; they are documented as deferred.
- Provider-declared-only FLAC remains uncertain and cannot satisfy strict verified
  Lossless/Hi-Res.

### 4. Tidal

- Catalogue search/metadata/pagination only.
- `TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED = false` remains unchanged. No external
  HiFi endpoints, no FLAC/Hi-Res playback, no mirror-as-Tidal fallback.
- Add regression coverage across quality requests/config combinations proving the veto.

### 5. Provider identity

Provider catalogue ID, metadata source, stream provider, transport, and actual quality
remain separate. M4 identity rules and Tidal veto prevent a mirror/external stream from
being labelled as native provider playback.

### 6. Cache

M7 guarantees remain: provider rows/metadata only, no final decisions, no signed URL
persistence, matching re-run, bounded/TTL/versioned records, single-flight. NodeLink
research does not change cache architecture.

### 7. Security/licensing

No GPL code copying/adaptation. No DRM bypass, token extraction, credential scraping,
web-bundle secret extraction, account rotation, preview delivery, expired URLs, audio
proxy, or unapproved transcoding. Provider secrets remain outside M7 cache records.

## Consequences

- M8 delivers verified research and targeted provider hardening, not fake universal
  client support.
- MetroList/SimpMusic/InnerTune/RiMusic remain unsupported without client-side changes.
- Qobuz ISRC search improves identity resolution without relaxing playback gates.
- Tidal remains catalogue-only.
- Album/playlist/artist/recommendation and new client adapters are deferred until a real
  contract exists.

## Verification

Client compatibility/research docs, Qobuz ISRC tests, Tidal veto tests, M5–M7
regression, M8 independent review, and a verified archive.
