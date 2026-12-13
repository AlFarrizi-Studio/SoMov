# ADR 0017 — Portable HTTP Transport (M3.2)

- Status: Accepted (M3.2)
- Date: 2026-12-10

## Context

M3.1.1 successfully added the native server, Vercel Functions, and Worker
health/capability, but Qobuz/Tidal auth and providers still created their own Reqwest
clients. As a result:

- provider business logic was tied to one HTTP library and the native runtime;
- each adapter duplicated body limits, `Retry-After`, timeouts, and redirect policy;
- Worker/Fetch and non-native runtimes could not use the same provider implementation
  without duplicating code;
- HTTP client changes risked touching quality/auth logic.

## Decision

### Portable contract

Create a `somov-http` crate containing only request/response models, sanitized errors,
and the transport trait. This crate does not depend on Reqwest or a host runtime and
passes `cargo check --target wasm32-unknown-unknown`.

```rust
pub trait HttpTransport {
    fn execute(
        &self,
        request: HttpRequest,
    ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>>;
}
```

- `HttpRequest` carries the method (GET/POST), URL, headers, query, optional body,
  timeout, success body limit, and error body prefix limit.
- `HttpResponse` carries the status, headers, body bytes, and a `truncated` flag.
- `HttpMethod`, `StatusCode`, `HeaderMap`, `Url`, and `HttpTransportError` are portable
  types; no Reqwest types in the public API.
- `Debug` for requests/responses redacts query, headers, body, and tokens.

### Send and WASM

- Native: the trait is `Send + Sync` and futures are `Send`; supports
  `Arc<dyn HttpTransport>` on multi-threaded Tokio.
- `wasm32-unknown-unknown`: the `Send` bound is dropped and futures need not be `Send`
  so a future Fetch adapter can use single-threaded promises.
- There is no claim that auth/providers are already WASM-compatible; M3.2 only verifies
  the `somov-http` contract.

### Native implementation

`somov-http-reqwest` is the only crate that imports Reqwest:

- TLS verification enabled, no certificate bypass;
- `reqwest::redirect::Policy::none()`;
- per-request timeout;
- connection pooling;
- success bodies are bounded; error bodies are prefixes only;
- Reqwest errors are mapped to `Timeout`, `Network`, `InvalidRequest`, `InvalidUrl`,
  `ResponseTooLarge`, `InvalidHeaders`, `Configuration`, or `UnsupportedOperation`
  without sensitive details.

### Dependency injection

- `QobuzAuthManager::new(config, storage, transport)`
- `TidalAuthManager::new(config, store, transport)`
- `QobuzProvider::new(auth, config, transport)`
- `TidalProvider::new(auth, config, transport)`

`somov-server::AppState::from_env` creates one native `ReqwestTransport` and injects
it. Vercel uses the same `AppState`. There is no global client or hidden runtime
detection. `somov-auth` and `somov-providers` have no direct `reqwest` dependency; a
regression test inspects their production sources.

### Body limits and redirects

- Qobuz success body 256 KiB, Tidal 512 KiB, auth token 64 KiB.
- Error body prefix 16 KiB for classification; auth uses 0 because it is status-based.
- A success response exceeding the limit becomes `ResponseTooLarge` and maps to
  `InvalidResponse`, rather than being silently truncated.
- A non-success response exceeding the prefix is marked `truncated = true`.
- Redirects are not followed; 3xx is classified as a non-success response.

### Retry-After

`HttpResponse::retry_after_seconds()` parses the header once with a default of 5
seconds and clamps to 1–60 seconds. Qobuz, Tidal, and auth use the same value.

### Error mapping

Transport errors are mapped consistently:

| Transport | Provider/auth |
|---|---|
| Timeout, Network | `Unavailable` |
| ResponseTooLarge | `InvalidResponse` |
| InvalidRequest, InvalidUrl, InvalidHeaders, Configuration | `Configuration` |
| UnsupportedOperation | `Configuration` |

Tidal persistence-before-memory, Qobuz refresh guard, redirect allowlist, signature,
quality semantics, and the Tidal playback hard-veto are unchanged.

## Consequences

- Positive: one provider implementation can use native transport, Fetch, or another
  runtime in the future.
- Positive: body limits, timeouts, redirects, and `Retry-After` become a single policy.
- Positive: Reqwest is isolated and auditable in one crate.
- Positive: the auth/provider dependency graph is smaller and not native-coupled.
- Negative: manager/provider constructors changed (internal workspace, `publish = false`).
- Negative: Cloudflare Fetch and Pages are not implemented yet; the Worker remains
  health/capability-only.
- Neutral: the native transport has not been tested live against Qobuz/Tidal; all tests
  use wiremock.
