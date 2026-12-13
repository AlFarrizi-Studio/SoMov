# Vercel Rust Functions

## Status

**Implemented and locally integration tested through M3.7; CI configured. Local HTTP
runtime is blocked by a Windows symlink EPERM; production is not deployed and remote
CI execution is not claimed here.**

## Architecture

- Crate: `crates/somov-runtime-vercel`.
- Thin entrypoints: `api/health.rs`, `api/ready.rs`, `api/providers.rs`,
  `api/search.rs`, `api/track.rs`.
- Shared `somov-application::Application`; no provider logic duplication.
- Native Reqwest transport + SystemClock.
- `EncryptedTokenStore<PostgresTokenStore>`; PostgreSQL pooled, TLS via rustls.
- `PostgresRefreshCoordinator` for proactive and 401 force-refresh serialization.
- `WarmState` is per deployed Function instance; it is **not** durable and not shared
  across independently deployed health/ready/providers/search/track functions.

## Environment

Secrets (Vercel dashboard / `vercel env`):

```text
SOMOV_API_KEY
SOMOV_DATABASE_URL            # or POSTGRES_URL / DATABASE_URL
SOMOV_TOKEN_ENCRYPTION_KEY    # base64 32-byte key
SOMOV_TOKEN_ENCRYPTION_KEY_ID # optional, default primary
SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS
QOBUZ_APP_ID / QOBUZ_APP_SECRET / QOBUZ_USER_ID
QOBUZ_USER_AUTH_TOKEN         # initial Qobuz user token; required for refresh
TIDAL_CLIENT_ID / TIDAL_CLIENT_SECRET
```

Non-secret: `SOMOV_DATABASE_MAX_CONNECTIONS` (default 3), `SOMOV_ALLOW_ANONYMOUS`
(explicit opt-in only), `SOMOV_QOBUZ_ALLOW_EXPERIMENTAL`,
`SOMOV_TIDAL_ALLOW_EXPERIMENTAL`, provider base URLs/country.

## Database

- Pool: max connections bounded 1..20; acquire timeout 5s; idle timeout 300s.
- Migration `schema_migrations` version 1 creates:
  - `token_records(scope_hash PK, revision BIGINT, payload BYTEA)`
  - `refresh_leases(scope_hash PK, owner, expires_at)`
  - `oauth_states(state_hash PK, application, account, pkce_verifier_hash, status,
    created_at, expires_at, consumed_at)`
- Migration check, DDL, and the version insert run inside one transaction guarded by
  `pg_advisory_xact_lock` with the stable `SOMOVMIG` key. Waiting for that lock is
  bounded by a transaction-local `lock_timeout` of 5 seconds, which also bounds table
  locks taken by migration DDL. A timeout returns transient `Unavailable` without
  applying schema or version rows; the next cold start retries safely. A failure
  rolls back both schema changes and the version row. The lock is transaction-scoped
  and is released automatically.
- Concurrent migration, lock-held/timeout, retry, and idempotence tests use a real
  PostgreSQL database.
- Token CAS:
  - InsertOnly: `INSERT ... ON CONFLICT DO NOTHING RETURNING`.
  - Replace: `UPDATE ... WHERE revision = expected RETURNING`.
  - Unconditional: upsert with `revision = revision + 1`.
  - Delete: conditional `DELETE ... WHERE revision`.
- Only encrypted envelopes are stored. Encryption keys are independent of DB
  credentials.
- Encrypted payloads are bound to their token scope by AEAD associated data;
  copying an envelope to another `scope_hash` fails decryption.

## Refresh lease contract

- TTL is 60 seconds (`REFRESH_LEASE_TTL_SECONDS`), above the 15 second auth request
  timeout.
- The winner acquires the lease, reloads storage, and refreshes the token.
- A losing invocation performs exactly one reload and returns `Unavailable`
  (`token refresh is already in progress`) if no new valid token exists. It does not
  wait 500 ms and never polls.
- The lease is released after success and after upstream failure. If the owner
  crashes, another instance can acquire after the TTL at the latest.
- Lease time comes from PostgreSQL `now()`, and TTL is validated to 1..=300 seconds.
- Deterministic two-manager PostgreSQL tests exist for both Tidal and Qobuz with a
  gated transport that holds the winning upstream request.

## OAuth state

`OAuthStateStore` is implemented by `PostgresOAuthStateStore`: hashed state/PKCE
verifier, application/account scope, expiry, single-use atomic consume, replay and
expiry rejection. No provider OAuth flow is enabled, so the adapter is intentionally
not injected into `AppState`; it remains available from `PostgresBackend` for a future
documented/authorized flow. Do not describe `state()` as initializing all three adapters.

## Local testing

PostgreSQL 17 was installed locally and `somov_test` used. Integration tests are
mandatory and fail when `SOMOV_TEST_DATABASE_URL` is absent. Verified locally:

- concurrent cold-start migrations: all connectors succeed, one version row, all tables
  present;
- a held advisory lock makes a connector fail within the bounded 5 s timeout without
  creating schema; retry after release succeeds and a repeated connect is idempotent;
- failed migration: schema and version roll back, then a clean retry succeeds;
- token insert/load/replace/conflict/delete/scope isolation;
- encrypted ciphertext in PostgreSQL, no plaintext window, cold-start reload with a new
  pool, rejection of modified ciphertext/authentication tags, and rejection of an
  envelope copied to another scope;
- OAuth single-use, expiry, replay, scope, PKCE verification;
- refresh lease atomic winner, stale release, concurrent acquisition, expiry by
  database time, and TTL validation;
- two actual `TidalAuthManager` and two actual `QobuzAuthManager` instances sharing one
  PostgreSQL scope and coordinator: one upstream request, one lease owner, loser
  reload, consistent token, lease release, and lease release after upstream failure;
- revision overflow and database connection failure sanitization;
- Vercel `state()` readiness, provider views/capabilities, default provider,
  Qobuz/Tidal mock search, track metadata, invalid-provider rejection, and cold-start
  Tidal token reload without a second token request.

Run local tests with a disposable database and the loopback mock provider; see
`docs/DEPLOYMENT.md` for the full environment. CI uses PostgreSQL 17 and the same mock
provider script at `crates/somov-runtime-vercel/tests/support/mock_provider.cjs`.

Vercel CLI 69.0.0 `dev --local` failed before serving with:
`EPERM: operation not permitted, symlink ... @vercel/build-utils`. This is a Windows
builder-cache permission limitation in this environment, not a source failure. Local
HTTP runtime and production deploy are therefore pending.

## HTTP semantics

- `/api/health` public 200.
- `/api/ready` 200/503, native-shaped readiness.
- `/api/providers`, `/api/search`, `/api/track` protected; 401 missing/invalid key;
  503 when configuration is incomplete.
- Same shared application status/error/Retry-After mapping as native.
- No playback/manifest/CDN route; Tidal full playback remains disabled.

## Deploy

```bash
cd crates/somov-runtime-vercel
vercel deploy
```

Do not claim deployment until it actually succeeds.