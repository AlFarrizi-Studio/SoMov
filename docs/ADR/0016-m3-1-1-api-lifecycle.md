# ADR 0016 — API Access, Lifecycle, and HTTP Semantics (M3.1.1)

- Status: Accepted (M3.1.1)
- Date: 2026-12-10

## Context

M3.1 has a native server and a Vercel adapter that still return HTTP 200 for error
bodies, create a new AppState per invocation, lack API access control, do not handle
SIGTERM, and lack a Vercel track endpoint.

## Decision

### HTTP semantics

- Native and Vercel use the shared `provider_error_status`.
- Status: 200/400/401/403/404/429/502/503/500 per the contract.
- Error JSON bodies are never sent with status 200.
- Rate-limited responses include `Retry-After` when available.

### Vercel AppState lifecycle

- `WarmState<T>` based on `tokio::sync::OnceCell`.
- One initialization per warm process; a failed initialization may be retried.
- No `unsafe` global mutable state.
- State in memory is not durable storage; a cold start reinitializes and Tidal Client
  Credentials can reacquire tokens.
- Vercel `/api/v1/tracks/:provider/:id` is added via a rewrite to `api/track`.

### Native graceful shutdown

- Ctrl-C and SIGTERM (Unix) are supported.
- In-flight request draining is bounded by `SHUTDOWN_TIMEOUT` of 30 seconds, then
  connections are closed.
- Windows still uses Ctrl-C.

### API access control

- `SOMOV_API_KEY` is optional; `X-API-Key` or `Authorization: Bearer` is accepted.
- Constant-time comparison; the key is not logged/returned.
- `/health` is public; `/ready` is public with limited information.
- Loopback may run without a key; a public bind requires a key or
  `SOMOV_ALLOW_ANONYMOUS=true`.
- Vercel follows the same policy through `ServerConfig`.

### Secret hygiene

- `TidalAuthManager::client_secret()` was already removed in M3.1.
- Token Debug redaction, URL allowlists, redirect policy, response limits, and the
  playback hard veto remain.

## Consequences

- Positive: native and Vercel are consistent for status/errors and track metadata.
- Positive: warm instances do not repeat token acquisition on every invocation.
- Positive: public deployment fails closed without an API key/anonymous opt-in.
- Negative: key management is still single-key, not multi-tenant.
- Negative: the Vercel runtime/CLI has not been tested in this environment.
- Neutral: provider HTTP transport and durable storage remain pending.
