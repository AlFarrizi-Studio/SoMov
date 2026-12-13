# ADR 0022 — Vercel Durable Runtime & PostgreSQL Storage (M3.6)

- Status: Accepted (M3.6)
- Date: 2026-12-11

## Context

The M3.5 Worker uses a Durable Object; Vercel still uses the native `AppState::from_env`,
which requires a filesystem and a native token dir, and duplicates search/track
orchestration. There is no durable storage, OAuth transaction storage, or cross-instance
refresh lease for Vercel. HTTP 401 force-refresh can still race.

## Decision

### Shared application

Vercel handlers use `somov-application::Application`; only HTTP/JSON parsing is
specific. Native already uses the same layer as well.

### PostgreSQL token store

- `somov-storage-postgres::PostgresTokenStore` implements `TokenStore`.
- `PgPool` is bounded (`SOMOV_DATABASE_MAX_CONNECTIONS` 1..20, default 3), acquire 5s,
  idle 300s; TLS connections via rustls.
- Versioned migrations in `schema_migrations`; tables `token_records`, `refresh_leases`,
  `oauth_states`. M3.6.1 adds a transaction-scoped advisory lock for concurrent
  initialization (ADR 0023).
- Atomic SQL CAS: insert-only `ON CONFLICT DO NOTHING`, replace `UPDATE ... WHERE
  revision`, unconditional `revision = revision + 1`, conditional delete.
- Payload is the encrypted envelope from `EncryptedTokenStore`; the DB never receives
  plaintext tokens. DB credentials and encryption keys are separate.

### OAuth state

`OAuthStateStore`/`OAuthStateRecord` portable; `PostgresOAuthStateStore` stores the
state hash + PKCE verifier hash, application/account, expiry/status. Consume uses a
single `UPDATE ... RETURNING`, single-use, expiry/replay/scoping rejection. No provider
OAuth flow is enabled in M3.6.

### Refresh concurrency

`somov-auth` now accepts an optional `SharedRefreshCoordinator`:
- native: none, local lock;
- Worker: Durable Object lease;
- Vercel: PostgreSQL `refresh_leases` with database `now()`.
The lease is taken for proactive and 401 force-refresh. After acquiring, auth reloads
the token; if another invocation already stored a valid token, the lease is released
without refreshing. If the lease is active, auth reloads and returns `Unavailable` if
the token is still invalid; there is no unbounded polling. Revision conflicts remain
protected by CAS.

### Vercel HTTP

Routes `/api/health`, `/api/ready`, `/api/providers`, `/api/search`, `/api/track`;
shared status/error/Retry-After; API key required unless anonymous opt-in. `WarmState`
is per Function instance only.

## Consequences

- Positive: encrypted tokens durable in PostgreSQL, surviving cold start.
- Positive: single-use/expiring OAuth state available with a durable backend.
- Positive: cross-instance refresh serialized for proactive and 401.
- Negative: SQLx adds binary size/cold-start compile; the pool is bounded.
- Negative: the Vercel CLI local HTTP runtime cannot run in this Windows environment
  because of an EPERM symlink in the builder cache; production deployment is not verified.
- Negative: the provider OAuth flow is not implemented; only the storage contract, and
  it is not injected into `AppState`.
- Neutral: Worker still uses a DO; native still uses file storage.
