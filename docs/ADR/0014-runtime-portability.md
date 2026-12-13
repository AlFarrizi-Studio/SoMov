# ADR 0014 — Runtime Portability Status (Native, WASM, Serverless)

- Status: Accepted (M3), partially implemented
- Date: 2026-12-10

## Context

SoMov targets native servers, Docker, Cloudflare Workers/WASM, Vercel, and generic Rust
hosting. That target cannot be achieved by compiling the workspace alone; each runtime
needs a different HTTP transport, token store, clock, and lifecycle.

## Decision

### What is actually verified in M3

| Area | Status |
|---|---|
| `somov-core` | Portable; `cargo check --target wasm32-unknown-unknown` passes |
| `somov-protocols` | Portable; WASM check passes |
| `somov-matching`/`somov-cache`/`somov-resolver` | Portable by dependency (still skeletons) |
| `somov-auth` | **Native-only**; Tokio `fs` + reqwest/rustls do not support wasm32-unknown-unknown |
| `somov-providers` | **Native-only** (reqwest, Tokio, wiremock dev) |
| `somov-server`/`somov-cli` | Native-only |
| Cloudflare Workers adapter | **Not implemented / not validated** |
| Vercel Functions adapter | **Not implemented / not validated** |
| Docker | Documentation provided; image not built in this environment |
| Generic Rust hosting | Native architecture can be used; deployment not tested |

### Principles

1. The domain (`somov-core`) remains runtime-agnostic and does not depend on Tokio,
   the filesystem, an HTTP framework, or a hosting platform.
2. Quality and capability validation are identical on every runtime.
3. The native adapter is the implementation that is currently tested.
4. WASM/Cloudflare/Vercel require `HttpTransport`, `TokenStore`, `OAuthStateStore`, and
   `Clock` abstractions before they can be claimed as supported. Those abstractions are
   not implemented; do not claim them.
5. Secrets must not enter source code/build artifacts. Cloudflare Secrets, Vercel
   environment variables, or a native secrets manager are the configuration paths.
6. Do not use local filesystem or process memory as durability in serverless. Durable
   storage is required for token refresh/rotation.

## Consequences

- Positive: the core and protocol adapters can be used on WASM runtimes.
- Positive: no fake deployment claims.
- Negative: Tidal auth/catalogue is currently native-only; Workers/Vercel cannot use it
  until runtime abstractions are created.
- Negative: the Cloudflare/Vercel adapter does not yet meet M3 acceptance; this is
  recorded as a remaining issue, not a completed feature.

## Next actions (outside M3)

1. Extract `HttpTransport`, `Clock`, `TokenStore`, `OAuthStateStore` into a portable
   crate.
2. Implement the native adapter (reqwest/tokio) and a Fetch/Workers adapter.
3. Add Durable Object/Redis/PostgreSQL for refresh single-flight.
4. Validate cold start, OAuth callback, and token rotation on real platforms.
5. Only after that can deployment documentation state that a platform is "supported".

## Status update M3.2 (2026-12-10)

`HttpTransport` has been extracted into `somov-http`; Qobuz/Tidal auth and providers use
that contract, and `somov-http-reqwest` is the only native implementation.
`somov-http` passes the WASM check. However, `somov-auth`/`somov-providers` remain
native-only because of Tokio `fs` token storage, Cloudflare Fetch is not yet available,
and portable `Clock`/`TokenStore` have not been extracted. The Workers/Pages/Vercel
status in this document remains in effect until the next runtime milestone. See ADR
0017.
