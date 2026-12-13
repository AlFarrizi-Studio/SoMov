# ADR 0015 — Native Server & Runtime Adapters (M3.1)

- Status: Accepted (M3.1), partially implemented
- Date: 2026-12-10

## Context

ADR 0014 establishes that Cloudflare/Vercel/Docker are not yet implemented and that the
provider still depends on reqwest. M3.1 adds a native server and runtime adapters that
can be built in this environment, without claiming unverified platforms.

## Decision

### Native server

- `somov-server` now has an Axum binary.
- Endpoints: `/health`, `/ready`, `/api/v1/providers`, `/api/v1/search`,
  `/api/v1/tracks/{provider}/{id}`.
- No playback/manifest endpoints. Tidal resolve is not exposed.
- Config: `SOMOV_BIND`, `SOMOV_LOG`, `SOMOV_QOBUZ_ALLOW_EXPERIMENTAL`,
  `SOMOV_TIDAL_ALLOW_EXPERIMENTAL`.
- Provider construction from env; incomplete providers are left unconfigured.
- Local runtime test: health 200, ready 503 without providers, providers JSON.
- The Windows native server was run; Linux has not been run in this environment.

### Docker

- Multi-stage `Dockerfile`, non-root runtime, healthcheck, `/data` volume.
- `.dockerignore` and `compose.yaml` are available.
- **Not built/run** because Docker is not available in this environment.

### Cloudflare Workers

- The `somov-runtime-cloudflare` crate uses `worker` 0.8.6 and the Fetch API.
- Endpoints `/health`, `/ready`, `/api/v1/providers`.
- The wasm32-unknown-unknown build succeeds.
- Provider catalogue/transport and durable token storage are **not** wired; the Worker
  reports not-configured rather than fake data.
- Wrangler is not available; runtime testing has not been performed.

### Cloudflare Pages

- Not implemented. No JS/WASM bridge was created.
- The Worker entrypoint does not automatically become a Pages Function.
- See `docs/deployment/CLOUDFLARE_PAGES.md`.

### Vercel

- The `somov-runtime-vercel` crate uses `vercel_runtime` 2.4.1.
- Entrypoints: `api/health.rs`, `api/ready.rs`, `api/providers.rs`, `api/search.rs`.
- `search` uses the same `AppState`/providers; no provider logic duplication.
- Native build succeeds (`cargo check -p somov-runtime-vercel`).
- Vercel CLI is not available; local runtime/cold start has not been tested.
- The token store uses memory when the path is unset (Client Credentials can
  reacquire); an external durable store for user refresh tokens is not implemented.

### Portable HTTP transport

- **Not yet refactored.** Qobuz and Tidal still use reqwest directly. This is the main
  remaining issue for full portability and the Worker/Vercel catalogue.
- `somov-core` and `somov-protocols` remain portable and pass the WASM check.
- `somov-auth`/`somov-providers` do not compile for wasm32 yet.

### Clock

- There is no `Clock` trait yet; `UnixTimestamp::now()` still uses SystemTime.

### Token storage consistency

- Tidal `refresh_inner()` now saves the token to the store **before** mutating
  in-memory state. If the save fails, the old token remains valid and a Configuration
  error is returned. A regression test was added.

### Secret accessor

- `TidalAuthManager::client_secret()` was removed because it was unused.

### Encryption

- Token files are still protected by permissions/atomic replace, not encrypted at rest.
  This is a remaining issue; do not claim encrypted storage.

## Consequences

- Positive: executable native service, runtime-tested for health/readiness.
- Positive: real Worker and Vercel adapters (not empty stubs), with clear limitations.
- Positive: persistence failure no longer produces unsaved in-memory state.
- Negative: providers are not fully portable; the Worker/Vercel catalogue does not work
  yet.
- Negative: Pages, Docker runtime, token encryption, and external Vercel storage are
  still pending.

## Verification

- Native: 238 tests, health/ready runtime test.
- WASM: core/protocols/Worker check.
- Vercel: compile check.
- Docker/Pages/Vercel runtime: pending external tooling/credentials.

## Status update M3.3 (2026-12-11)

`HttpTransport` and `Clock` are now portable. Qobuz/Tidal auth and the Qobuz provider
use the injected transport/clock; `UnixTimestamp::now()` was removed. Native
`SystemClock` and Worker `WorkerClock` are available. `somov-auth`/`somov-providers`
remain native-only because of Tokio `fs` token storage; Cloudflare Fetch/Pages and M3.4
storage are not yet implemented. See ADRs 0017 and 0019.
