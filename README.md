# SoMov v3 — Source Music Resolver

SoMov is a Rust-based **audio source resolver** that finds the same recording on
Qobuz and Tidal, selects the best audio rendition that is actually available, and then
returns a **direct stream URL** to the host application. SoMov is not a downloader and
is not an engine that converts lossy audio into Hi-Res.

Status: **M8 universal client/provider audit and hardening accepted for local integration scope after independent review.** M8 preserves BitChord and Mochy, adds Qobuz ISRC-aware search and Tidal full-playback veto regression tests, and classifies MetroList/SimpMusic/InnerTune/RiMusic as `NOT_SUPPORTED` because their pinned trees expose no generic external source/addon contract. NodeLink was audited read-only at a GPL-3.0 pin; no code was copied. M7 cache/identity guarantees remain. Qobuz/Tidal live playback, unsupported clients, Docker/Linux runtime, remote CI, and deployment are not claimed (582 Rust workspace tests, 7 Node host tests, Pages/Worker smoke).

## Principles

- Qobuz primary, Tidal secondary; failover only after the recording is proven to be the same.
- Quality is reported from the actual rendition, not from the requested preset.
- Direct streaming: audio does not pass through the SoMov server.
- No DRM circumvention, account sharing, geo bypass, or secret extraction.
- Provider capability must be honest: `Supported`, `Experimental`, `Disabled`, or `Unavailable`.

## Workspace structure

```text
crates/
  somov-core        domain model, provider trait, quality, error, config
  somov-application shared orchestration for native/Worker
  somov-http        portable HTTP contract (request/response/error/trait)
  somov-http-reqwest native HTTP implementation (Reqwest)
  somov-storage     portable TokenStore contract, key, memory, encryption
  somov-storage-native encrypted file store, native key/nonce, legacy reader
  somov-storage-postgres PostgreSQL TokenStore/OAuthState/refresh, migration lock
  somov-auth        Qobuz/Tidal token & credential management
  somov-providers   Qobuz and Tidal adapters
  somov-cloudflare-protocol shared Worker/Pages Durable Object protocol DTOs
  somov-runtime-cloudflare Worker + TokenStoreObject runtime
  somov-runtime-cloudflare-pages Pages WASM runtime + Functions bridge
  somov-runtime-vercel Vercel Rust Functions adapter (M3.7)
  somov-storage-postgres PostgreSQL durable storage, migration lock, refresh lease
  somov-matching    ISRC + metadata matching
  somov-resolver    search, resolve, quality engine, failover
  somov-cache       search/metadata/stream cache
  somov-protocols   BitChord and Mochy adapters
  somov-server      HTTP server (Axum)
  somov-cli         operator CLI
  somov-media       optional media processing (feature-gated)
docs/               audit, design, ADR, compliance
```

## Build

Toolchain: Rust `1.99.1` (see `rust-toolchain.toml`), declarative MSRV `1.88`.

```powershell
cargo check --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
rustup target add wasm32-unknown-unknown
cargo check -p somov-runtime-cloudflare-pages --target wasm32-unknown-unknown
node --test crates/somov-runtime-cloudflare-pages/tests/host.test.mjs
```

`cargo test --workspace` requires a PostgreSQL test database
(`SOMOV_TEST_DATABASE_URL`) and a mock provider. Integration tests fail explicitly when
the database is unavailable; local steps are in `docs/DEPLOYMENT.md`. Linux CI provides
both.

Core dependencies are currently `serde`, `thiserror`, `toml`, `url`, `http`, `tokio`,
`reqwest` (only in `somov-http-reqwest`), `chacha20poly1305`, `base64`, `sha2`,
`getrandom` (native and Worker/Pages JS), `md-5`, `secrecy`, `zeroize`,
`wasm-bindgen`/`js-sys` (Pages/Worker WASM), and `sqlx` (PostgreSQL).
`wiremock`, `tempfile`, and `somov-http-reqwest` (dev) are for tests only. Auth and
providers do not import Reqwest or the filesystem directly.


## Documentation

- [docs/AUDIT_M0.md](docs/AUDIT_M0.md) — M0 audit report.
- [docs/DESIGN.md](docs/DESIGN.md) — goals, non-goals, principles.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — crates, data flow, concurrency.
- [docs/PROVIDERS.md](docs/PROVIDERS.md) — Qobuz/Tidal capability and behavior.
- [docs/AUTHENTICATION.md](docs/AUTHENTICATION.md) — authentication and token model.
- [docs/QUALITY.md](docs/QUALITY.md) — quality resolver and label-honesty rules.
- [docs/LICENSE_AUDIT.md](docs/LICENSE_AUDIT.md) — reference license audit.
- [docs/PROVIDER_COMPLIANCE.md](docs/PROVIDER_COMPLIANCE.md) — compliance risks and gates.
- [docs/DEPENDENCIES.md](docs/DEPENDENCIES.md) — evaluated dependencies.
- [docs/ROADMAP.md](docs/ROADMAP.md) — official milestone order and historical M3.6 naming note.
- [docs/ADR/](docs/ADR/) — Architecture Decision Records 0001–0029.
- [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) — runtime compatibility matrix and deployment constraints.
- [docs/deployment/CLOUDFLARE_PAGES.md](docs/deployment/CLOUDFLARE_PAGES.md) — Pages architecture/build/runtime.
- [docs/integrations/BITCHORD.md](docs/integrations/BITCHORD.md) — BitChord addon contract.
- [docs/integrations/MOCHY.md](docs/integrations/MOCHY.md) — Mochy song source contract.

## Project History

Historical milestone reports, technical audits, acceptance matrices, and
milestone-specific research are maintained locally under `archive/M/` and are
intentionally not published in this repository.

## License

SoMov is licensed as **MIT OR Apache-2.0**. The reference repositories (Confih Addon,
BitChord, Mochy Music) are licensed GPL-3.0; no GPL code was copied into this project.
See [docs/LICENSE_AUDIT.md](docs/LICENSE_AUDIT.md).

SoMov is not affiliated with Qobuz, Tidal, BitChord, Mochy Music, or any label. Users
must have their own accounts and subscriptions and comply with provider terms.
