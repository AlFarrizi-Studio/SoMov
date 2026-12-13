# ADR 0021 — Cloudflare Worker Runtime (M3.5)

- Status: Accepted (M3.5)
- Date: 2026-12-11

## Context

M3.4 provided portable contracts (`HttpTransport`, `Clock`, `TokenStore`), and
`somov-auth`/`somov-providers` can already be compiled for wasm32. The old Worker only
provided health/capability. M3.5 needs Fetch, Durable Object SQLite, encryption
secrets, refresh coordination, and real API routes without duplicating provider logic.

## Decision

### Shared application layer

`somov-application` hosts:
- `Application` with optional provider/auth;
- provider status/readiness;
- search/track orchestration;
- `ApplicationError` and provider status mapping.

Native Axum and Worker use this layer; route adapters only parse HTTP and JSON.
There is no second Qobuz/Tidal parser.

### Worker Fetch

`CloudflareFetchTransport`:
- Builds `worker::Request` from `HttpRequest` (GET/POST, query, headers, body).
- `RequestRedirect::Manual` (does not follow redirects).
- Timeout via `AbortController` + `Delay` (not Tokio).
- Success/error body read as a stream with a hard limit; success oversize →
  `ResponseTooLarge`, error prefix is explicitly `truncated`.
- Status/headers/Retry-After mapped to `HttpResponse`.
- No Reqwest or native socket.

### Durable Object storage

`TokenStoreObject` (`#[durable_object]`, SQLite):
```sql
token_records(id=1, scope_hash TEXT, revision INTEGER, payload BLOB)
refresh_leases(id=1, scope_hash TEXT, owner TEXT, expires_at INTEGER)
```
- Object name = SHA-256 canonical TokenKey (base64 URL-safe); provider/app/account
  scopes are separate.
- The DO only accepts ciphertext from `EncryptedTokenStore`.
- CAS uses a single SQL statement: `INSERT OR IGNORE`, conditional `UPDATE ... WHERE
  revision`, conditional `DELETE ... WHERE revision`. Revision >0 and ≤ i64::MAX.
- The DO processes requests one at a time; cross-instance atomicity comes from the DO,
  not an in-memory mutex.
- Payload/body/scope/revision are validated; errors are sanitized.

### Refresh coordination

- `somov-storage::RefreshCoordinator` + `MemoryRefreshCoordinator` for contract/tests.
- Worker `DurableObjectRefreshCoordinator` uses the lease table; random owner
  (`randomblob`), expiry from `WorkerClock`/DO `Date`.
- Application boundary: acquire the lease when auth needs a refresh; after acquiring,
  reload the token from the DO; if another invocation already stored a valid token,
  release the lease without refreshing. If the lease is active, bounded 500 ms wait
  then `Unavailable`.
- The local auth `refresh_lock` is retained. This lease prevents uncoordinated refreshes
  across isolates for the proactive/expired path; 401 force-refresh still uses the local
  lock and storage CAS.
- No claim of perfect single-flight for all 401 races; see the limitation.

### Worker secrets/keys/nonce

- `WorkerEncryptionKeyProvider` reads Secret bindings with the same key format
  (`SOMOV_TOKEN_ENCRYPTION_KEY`, key id, previous keys). Length/id validation; no
  fallback.
- `WorkerNonceSource` uses Web Crypto/getrandom-js; 24 bytes; fails closed.
- `EncryptedTokenStore` always wraps the DO store; the DO never receives plaintext.

### API

Routes are the same as native; `/health` is public; catalogue requires an API key
(`X-API-Key`/Bearer, constant-time) or `SOMOV_ALLOW_ANONYMOUS=true`. Search and track
go through `Application`; there is no playback route. Tidal full playback remains disabled.

### Build/runtime

- `worker-build` 0.8.6, `wrangler.toml` with SQLite DO migration v1.
- Local Wrangler is run with mock providers: health/ready/providers/search/track,
  API key, DO schema, encrypted persistence, restart persistence.
- Production is not deployed.

## Consequences

- Positive: a real Worker catalogue with shared provider logic.
- Positive: encrypted tokens durable in the DO, separate scopes, SQL CAS.
- Positive: API contract is the same as native.
- Negative: `std::time::Instant` is unavailable in wasm; providers use
  `performance.now()`/Date fallback for rate limit/latency. This is not an ideal
  cross-runtime monotonic abstraction.
- Negative: the cross-isolate refresh lease is tested locally/by contract, not under
  production multi-isolate stress; the 401 force-refresh race is not fully serialized.
- Negative: Pages, D1, Vercel durable storage, and live provider verification are not yet present.
