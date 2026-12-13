# AUTHENTICATION — Qobuz, Tidal, and BitChord Addon

All credentials are secrets equivalent to passwords. No token, password,
app secret, signed URL, or proof may appear in logs, manifests, public responses, or error messages.

## 1. General model

SoMov separates:

1. **Provider application credentials** — the application identity used to call the
   provider API (Qobuz app id/secret; the user's Tidal client id/secret).
2. **User authorization** — tokens that prove the user's account and entitlement.
3. **Host authorization** — verification that a request comes from official BitChord
   (optional, only for the BitChord adapter).

Provider credentials are never forwarded to the host application. The host only receives stream
URLs and quality metadata.

## 2. Qobuz

### 2.1 Configuration

```dotenv
QOBUZ_APP_ID=
QOBUZ_APP_SECRET=
QOBUZ_USER_AUTH_TOKEN=
QOBUZ_USER_ID=
QOBUZ_BASE_URL=
QOBUZ_USER_AGENT=
QOBUZ_TOKEN_PATH=
QOBUZ_EMAIL=
QOBUZ_PASSWORD=
```

- `QOBUZ_APP_ID` and `QOBUZ_APP_SECRET` are the application credentials used to
  sign `track/getFileUrl`. Their values must come from a path that is permitted
  for the operator; do not extract them from another party's APK/binary.
- `QOBUZ_USER_AUTH_TOKEN` + `QOBUZ_USER_ID` are the user token. A token from the
  `play.qobuz.com` browser must be treated as a password.
- `QOBUZ_EMAIL` + `QOBUZ_PASSWORD` are only an explicit option for automatic refresh.
  The password is MD5-hashed before being sent (observed web client behavior), but
  SoMov does not recommend storing a plaintext password when a token is sufficient.

### 2.2 Token flow

```text
start
  │
  ├─ token + user_id available ──▶ user/login (exchange) ──▶ new token
  │
  ├─ token file is newer ────────▶ user/login ──▶ new token
  │
  ├─ email/password available ───────▶ user/login (MD5) ──▶ new token
  │
  └─ authenticated probe ─────────▶ user/get / favorites
```

Rules:

- **Refresh lock**: only one concurrent refresh; other callers wait for its result.
- **No login loop**: auth attempts at most once per 30 seconds; repeated failures
  become `AuthRequired`, not an unbounded retry.
- **Atomic persistence**: write to a temporary file with permission `0600`, then rename.
- **Expiry monitoring**: periodic health check; rejected tokens are marked and not
  used again until refresh succeeds.
- **Manual reauthentication**: if automatic refresh is unavailable/fails, the operator must
  be able to enter a new token via CLI/admin, not a public endpoint.

### 2.3 Error statuses

| Condition | Result |
|---|---|
| Token missing | `AuthRequired` |
| Token expired/rejected | `AuthExpired`, one refresh, then `AuthRequired` |
| Wrong signature/app secret | `ConfigurationError` (do not retry) |
| Entitlement/subscription does not cover streaming | `EntitlementRequired` |
| 429 | `RateLimited` + `Retry-After` |
| Sample/preview | `PreviewOnly` |

### 2.4 M2 implementation

`somov-auth::qobuz::QobuzAuthManager` is implemented:

- Token exchange uses `user/login` with `app_id`, `user_id`, `user_auth_token`.
  Password login is not implemented; the token is the primary path.
- `needs_refresh(now, skew_seconds)` from the domain is used before requests. Refresh
  is performed proactively within the safety window.
- Expired credentials are **never** sent to Qobuz. If expiry is
  known and already past, the manager returns `AuthExpired` without network.
- A 401 from a request triggers one `force_refresh` and retry. A subsequent failure becomes
  `AuthExpired`.
- A refresh failure due to auth → state `ReauthenticationRequired`, token removed from
  memory and storage. Network/5xx failures do not remove a still-valid token.
- The refresh lock prevents concurrent refreshes; a 30-second retry guard prevents login loops.
- Tokens are persisted through encrypted `somov-storage::TokenStore`. The Qobuz key scope is provider + app id + user id + `access_token`; the application
  secret is not part of the key. `QOBUZ_USER_ID` is required for token storage.
  `SOMOV_TOKEN_STORAGE_DIR` enables the native `FileTokenStore`; without it the server
  refuses to start unless `SOMOV_ALLOW_EPHEMERAL_TOKEN_STORAGE=true` (memory, non-durable).
- The file store uses Unix `0600` + atomic rename and Windows best-effort backup/rollback.
  Windows does not claim Unix `0600` equivalence; deployment requires explicit NTFS ACLs
  or a secrets manager.
- The old `QOBUZ_TOKEN_PATH` is only used for explicit plaintext migration via
  `SOMOV_ALLOW_LEGACY_PLAINTEXT_TOKEN_IMPORT=true`; by default plaintext is rejected. The old file
  is not overwritten and must be deleted by the operator after verification.
- Login JSON is capped at 64 KiB; provider JSON at 256 KiB; error body 16 KiB.
  Reads use streaming chunks and check Content-Length when available.
- The base URL is restricted to `https://www.qobuz.com`/`https://qobuz.com` (or loopback HTTP
  for mock/testing). Automatic redirects are disabled on the auth and API clients;
  credentials are not forwarded to another host.
- Startup token state is computed from the actual expiry using the injected `Clock`.
  `valid_token()` is a **local expiry check**, not remote revalidation; Qobuz has no
  dedicated validation endpoint. Remote exchange happens via
  `force_refresh`/`user/login` after a 401.
- Token/app secret copies are minimized: signing uses `&str` from `SecretString` without
  `to_owned()` and incremental MD5; the token file uses borrowed `&str` serialization.
- The raw login response body is read into `Zeroizing<Vec<u8>>` allocated with a
  maximum capacity of 64 KiB from the start so normal reads do not
  realloc. Deserialization uses a typed `LoginResponse` with `SecretStringValue`
  that moves the token into `Zeroizing<String>` during deserialization. `refresh_inner()`
  also uses `Zeroizing<String>` for temporary token copies, and
  `LoginResult.token` is `Zeroizing<String>`.
- Zeroization only guarantees buffers owned by SoMov. Internal HTTP/TLS/OS copies are outside
  this crate's control and are not claimed safe.
- The raw token file read buffer uses `Zeroizing<Vec<u8>>`; token file fields use
  `ZeroizingString` and are moved directly into `StoredToken`. The file format and
  authentication API are unchanged.
- A token returned as `SecretString` still requires one copy at the API
  boundary. The token storage buffer is serialized in `Zeroizing<Vec<u8>>`.
- `health_check` does not send HTTP when `allow_experimental = false`; the provider
  returns a Disabled status. This prevents provider activity before opt-in.
- Tokens do not appear in `Debug`, logs, or errors.
- Deterministic regression tests cover `needs_refresh`, expired token without network,
  successful refresh, failed refresh → reauth, retry guard, force refresh, storage,
  oversized login response, file replacement, and base URL policy.

Qobuz integration remains **Experimental**; the auth manager does not enable Tidal playback and
does not change the capability gate.

## 3. Tidal

### 3.1 Configuration

```dotenv
TIDAL_CLIENT_ID=
TIDAL_CLIENT_SECRET=
TIDAL_AUTH_URL=https://auth.tidal.com/v1
TIDAL_API_URL=https://openapi.tidal.com/v2
TIDAL_USER_AGENT=SoMov/0.1.0
TIDAL_TOKEN_PATH=
```

- The client must belong to the operator and be authorized for the flow used.
- Do not use a stolen client secret, one extracted from another application's binary, or
  one that has no permission for use.
- The old `TIDAL_TOKEN_PATH` is only used for explicit plaintext migration. Active storage
  uses `SOMOV_TOKEN_STORAGE_DIR` + the same encryption key as Qobuz.

### 3.2 Client Credentials (the only implemented flow)

Official TIDAL SDK documentation (2026) states that Client Credentials are available to third
parties, while Authorization Code Flow and Device Login are only for internal TIDAL
applications "for now". Therefore SoMov only implements Client
Credentials.

```text
POST https://auth.tidal.com/v1/oauth2/token
Content-Type: application/x-www-form-urlencoded

client_id=<operator client>
client_secret=<operator secret>
grant_type=client_credentials
[scope=<configured scopes>]   # optional; the catalogue security scheme does not request scope
```

Response used: `access_token`, `expires_in`, `token_type`, `scope`.
Client Credentials do not issue a refresh token, so:

- refresh = request a new access token before expiry (proactive);
- an expired access token is never sent to the API;
- a 401 on the API triggers one `force_refresh` then retry;
- refresh uses a lock + single-flight + retry guard.

### 3.3 User authorization and Device Login

Both are **not implemented**:

```rust
pub const TIDAL_USER_AUTHORIZATION_SUPPORTED: bool = false;
pub const TIDAL_DEVICE_LOGIN_SUPPORTED: bool = false;
```

There is no `device_authorization` endpoint, PKCE exchange, or user OAuth callback at
M3. Adding such a flow requires proof of specific permission from TIDAL and a new ADR.
Do not use undocumented authentication endpoints from third-party
applications.

### 3.4 Token storage

`TidalTokenRecord` is separate from Qobuz's `StoredToken`: access token, `expires_at`,
`token_type`, `scope`, `updated_at` (no fake refresh token).

- `MemoryTokenStore` for tests/ephemeral; encrypted `FileTokenStore` for native.
- Tidal key scope: provider + client id + `client_credentials`; no account.
- A new token is persisted to the store **before** the in-memory state is changed; if save fails,
  the old token remains valid and a `Configuration` error is returned (regression test).
- Records use a schema version; legacy JSON without a schema is accepted only through
  explicit migration, not a silent downgrade.
- `TidalAuthManager::client_secret()` was removed; there is no unnecessary public secret accessor.
- Raw token response/read buffers are zeroized; the access token is in `Zeroizing<String>`;
  Debug redacts tokens.
- Zeroization only guarantees buffers owned by SoMov, not internal HTTP/TLS/OS or
  ciphertext database/crypto copies.

### 3.5 Account and entitlement

Client Credentials have no user context. The `/users/{id}` endpoint requires
Authorization Code + PKCE, which is not available to third parties; therefore
`TidalAccountStatus` reports:

- `has_user_context = false`
- `subscription = Unsupported`
- `streaming_entitlement = Unsupported`

Do not infer a subscription from authentication success.

### 3.6 Playback authorization

A valid catalogue token is **not** proof of full playback. M3 has no playback
path:

- `TIDAL_FULL_PLAYBACK_COMPLIANCE_APPROVED` remains `false`;
- `TidalProvider::resolve()` always returns `UnsupportedCapability { FullPlayback }`;
- there is no `playbackinfopostpaywall`, `playbackinfo`, manifest, or CDN extraction;
- lossless/hi-res catalogue metadata does not unlock playback.

## 4. BitChord addon auth

This is **host → addon** authentication, not provider authentication. BitChord sends:

```http
X-BitChord-Token: <JWT>
X-BitChord-Proof: v1.<timestamp_ms>.<base64url(r||s)>
```

### 4.1 Token verification

- JWT compact `header.payload.signature`.
- Header: `alg = EdDSA`, `kid` string.
- Signature: Ed25519 over `header.payload`.
- JWKS: `{issuer}/.well-known/jwks.json`, key `kty=OKP`, `crv=Ed25519`.
- Required claims:
  - `iss` matches the issuer;
  - `aud` string/array containing `bitchord-addons`;
  - `exp` not past (clock skew 60 seconds);
  - `iat` not in the future;
  - `cnf.jwk` contains EC P-256 `x`/`y`.
- JWKS cache 1 hour; an unknown `kid` triggers a refresh at most every 5 minutes.

### 4.2 Proof verification

Canonical message:

```text
bitchord-addon-proof/v1
<normalized-host>
<timestamp-ms>
<base64url(SHA-256(token))>
```

- Proof regex: `^v1\.(\d{10,16})\.([A-Za-z0-9_-]{86})$`.
- Signature: ECDSA P-256 + SHA-256, raw 64-byte `r || s`.
- Proof maximum age 120 seconds.
- The host must match the configured host.
- Token hash = base64url(SHA-256(token UTF-8)).

### 4.3 Failure response

```http
HTTP/1.1 401
WWW-Authenticate: BitChord realm="bitchord-addons", error="<code>", error_description="<text>"
Content-Type: application/json

{"error":"bitchord_auth","code":"<code>","message":"<text>"}
```

Codes recognized by the client: `missing`, `expired`, `invalid_token`, `invalid_proof`,
`stale_proof`, `unavailable`. Status 503 is used when JWKS cannot be loaded.

The manifest remains public. Only `/search` and `/stream` are protected. This is important:
BitChord fetches the manifest without credentials first.

### 4.4 M5 implementation

The BitChord verifier is implemented in `somov-protocols::bitchord_auth` and the
`somov-server` middleware. Host auth uses `SOMOV_BITCHORD_AUTH_ENABLED` (default
false), `SOMOV_BITCHORD_HOST` is required when enabled, the default issuer is
`https://bitchord-auth.kushagrasingh.in`, and JWKS is fetched through the portable transport
with a 5 second/256 KiB limit and a 1 hour cache. `/manifest.json` is always public;
`/search` and `/stream` use the middleware only when enabled. The old API-key auth remains
separate and unchanged. Tests use ephemeral key fixtures; no official/live BitChord
credentials are used.

### 4.5 Limitations

- Addon auth proves "official BitChord", not "the user is entitled to Qobuz/Tidal".
- Desktop tokens may have the claim `sl=desktop`; an addon that only wants Android can
  reject it explicitly.
- Do not create fake tokens/proofs or bypass the verifier.

## 5. Secret storage

M2 plan:

- TOML config does not contain secrets; only paths/references.
- Secret store:
  - a separate file with permission `0600` (Linux/macOS) or a user ACL (Windows);
  - optional OS keychain for desktop;
  - atomic write + `zeroize` for temporary buffers.
- Old tokens are deleted after a successful refresh.
- Log redaction: secret values are replaced with `[REDACTED]`; signed URLs are never logged.
- The admin API never returns tokens; only status (`configured`, `expires_at`,
  `healthy`).

## 6. Account management

Planned operations (admin-only):

- Connect/disconnect Qobuz.
- Revalidate Tidal Client Credentials (not Device Login).
- Test connection.
- Show token expiry (not the token).
- Refresh session.
- Disable provider.
- Rotate credential.

There is no public endpoint for receiving provider passwords/tokens. There is no multi-account
to avoid rate limits or share subscriptions.

## 7. HTTP transport and Clock injection (M3.2 / M3.3)

`QobuzAuthManager` and `TidalAuthManager` no longer create a Reqwest client or
read the system clock. Both receive a transport and wall clock:

```rust
QobuzAuthManager::new(config, storage, transport, clock).await
TidalAuthManager::new(config, store, transport, clock).await
```

- The native host (server/Vercel/Linux/Windows/Docker) injects
  `somov-http-reqwest::ReqwestTransport` and a single `somov_server::SystemClock`.
  Other runtimes can inject different implementations without changing the auth manager.
- All expiry decisions, `ExpiringSoon`, proactive refresh, retry guard, and
  `updated_at` use the injected clock. `authentication_state()`,
  `account_status()`, `needs_refresh()`, `valid_token()`, `ensure_token()`,
  `refresh()`, and `force_refresh()` no longer receive `now` from the caller.
- `UnixTimestamp::now()` is removed from `somov-core`. `ClockError` becomes
  `ProviderError::Unavailable` with static detail; there is no fallback or fabricated
  timestamp. Clock failure does not change token state and does not trigger a refresh loop.
- Qobuz login uses `GET /user/login` with query `app_id`, `user_id`,
  `user_auth_token`, headers `Accept`, `X-App-Id`, and `User-Agent`. The token in the query
  is marked `QueryValue::Sensitive` and zeroized while the request is owned by SoMov;
  request `Debug` redacts the entire query. The final URL given to the transport
  contains a token copy that SoMov cannot zeroize.
- Tidal token requests use `POST /oauth2/token` with a form-urlencoded body
  (`client_id`, `client_secret`, `grant_type`, optional `scope`). The body is built
  directly into `SensitiveBody` without an intermediate `String`, without `.to_vec()`, and
  with worst-case capacity to avoid realloc.
- The Tidal Bearer header uses `try_sensitive_bearer_auth`; the Qobuz token header uses
  `try_sensitive_header`. There is no intermediate `Bearer ...` string. Both
  set `HeaderValue::set_sensitive(true)` so `HeaderValue`/`HeaderMap`
  `Debug` shows `Sensitive`. `http::HeaderValue` copies cannot be zeroized
  by SoMov.
- The transport enforces a per-request timeout and body limits: login/token response 64 KiB;
  error body prefix 16 KiB for providers and 0 for auth because auth classification
  is status-based. An oversized success response becomes `InvalidResponse`.
- The token response body is moved into `Zeroizing<Vec<u8>>` before deserialization.
  Zeroization still only guarantees buffers owned by SoMov, not internal
  HTTP/TLS/OS copies.
- `SensitiveBody::into_vec` transfers ownership to Reqwest without cloning. After
  transfer, Reqwest/hyper owns the allocation and it is not guaranteed to be zeroized.
  If the request fails before transfer, `SensitiveBody::Drop` performs zeroize.
- Redirects are not followed. The base URL allowlist, retry guard, refresh lock, and
  persistence-before-memory for Tidal are unchanged.
- Transport errors are sanitized; timeout/network becomes `Unavailable`, response too
  large becomes `InvalidResponse`, and invalid request/header/transport becomes
  `Configuration`. No token, header, query, or body appears in errors.
- Cancellation: dropping the `execute` future cancels the Reqwest request and drops the
  body/request still owned by SoMov. Auth state only changes after a successful response
  is parsed and (for Tidal) the token is stored.
- Monotonic time (`Instant`) is still used for rate-limit refill, latency, timeout,
  and backoff; it is not wall clock and is not combined with `UnixTimestamp`.
- There is no live Qobuz/TIDAL verification.

## 8. Portable token storage and encryption (M3.4)

- `somov-storage::TokenStore` is the shared contract: load/save/delete, key
  provider/application/account/purpose, record revision, CAS, and sanitized errors.
- Qobuz and Tidal keep their respective schemas (`StoredToken`,
  `TidalTokenRecord`); serialization/validation remains in `somov-auth`.
- The native server assembles one `EncryptedTokenStore<FileTokenStore>` and injects it
  into both auth managers. `somov-auth` does not perform filesystem I/O.
- Encryption: XChaCha20-Poly1305, a random 24-byte nonce from the OS, a versioned envelope
  (`v`, `alg`, `kid`, `nonce`, `revision_hint`, `rsv`), and AAD binding the key scope
  + envelope/record version + revision hint.
- Key: `SOMOV_TOKEN_ENCRYPTION_KEY` base64 32 bytes, `SOMOV_TOKEN_ENCRYPTION_KEY_ID`,
  and `SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS`. Keys are not derived from API keys,
  provider secrets, passwords, or metadata.
- Rotation: old keys remain available for decryption; `rotate_record` rewrites with the
  active key using CAS. Do not delete old keys before all records are validated.
- `SOMOV_TOKEN_STORAGE_DIR` is required for provider credentials. Memory is only selected
  with `SOMOV_ALLOW_EPHEMERAL_TOKEN_STORAGE=true`.
- Legacy plaintext: `SOMOV_ALLOW_LEGACY_PLAINTEXT_TOKEN_IMPORT=true` reads the old file
  bytes, validates, writes encrypted, then reads back for verification. The old file
  is not overwritten; the operator must delete it after verification.
- Native CAS is process-local. Cross-process CAS is not claimed for native files;
  the Worker Durable Object and Vercel PostgreSQL provide their own backend atomicity.
  Pages uses the same Durable Object Worker through an external binding. D1/Redis
  are not implemented.

## 9. Cloudflare Worker authentication/storage (M3.5)

- Worker builds Qobuz/Tidal auth from Secret bindings (`QOBUZ_APP_ID`,
  `QOBUZ_APP_SECRET`, `QOBUZ_USER_ID`, `QOBUZ_USER_AUTH_TOKEN`,
  `TIDAL_CLIENT_ID`, `TIDAL_CLIENT_SECRET`). Incomplete pairs leave the provider
  unconfigured; a configured provider without user id/encryption fails safely.
- `WorkerEncryptionKeyProvider` reads `SOMOV_TOKEN_ENCRYPTION_KEY`,
  `SOMOV_TOKEN_ENCRYPTION_KEY_ID`, and previous keys from Secret bindings. No key
  fallback or derivation from API/provider secrets.
- `WorkerNonceSource` uses Web Crypto-backed randomness (getrandom js); failure is
  fail-closed.
- The Durable Object receives only encrypted envelopes. Object identity is the SHA-256
  hash of the TokenKey canonical bytes; per-provider/app/account keys map to separate
  objects.
- DO SQLite stores `token_records` (revision, scope_hash, payload BLOB) and
  `refresh_leases` (owner, expiry). CAS uses single SQL statements; revision overflow
  and scope mismatch are rejected.
- Refresh coordination: application acquires a 60s lease (`REFRESH_LEASE_TTL_SECONDS`)
  before a needed refresh and reloads the token after acquiring. A loser performs one
  reload and returns `Unavailable` instead of unlimited polling; it does **not** wait
  the previously documented 500 ms. That bounded one-reload contract is final for
  M3.7, not a pending item. Auth keeps its in-process refresh lock; the DO lease is the
  cross-isolate contract. If processing did not finish within the TTL, another
  invocation may acquire after expiry.
- Cloudflare Pages uses the same DO-backed token/refresh lease through an external
  `TokenStoreObject` binding. Pages stores only encrypted envelopes and uses the same
  scope isolation/CAS contract as the Worker.
- `/health` is public; protected catalogue routes require `SOMOV_API_KEY`
  (`X-API-Key`/Bearer) or explicit `SOMOV_ALLOW_ANONYMOUS=true`. Constant-time compare;
  keys are never returned.
- Local Wrangler verification passed health, readiness, API-key enforcement, Qobuz
  catalogue against mocks, Tidal Client Credentials+catalogue against mocks, DO
  persistence across restart, and ciphertext-only DO payload inspection. Pages local
  runtime passed the same auth/provider/storage checks through its WASM bridge. Production
  deployment and live providers were not tested.

## 10. Vercel PostgreSQL and OAuth state (M3.7)

- Vercel builds provider/auth state from environment secrets and a PostgreSQL pool; it
  does not use native `AppState::from_env` or local filesystem storage.
- `EncryptedTokenStore<PostgresTokenStore>` stores only XChaCha20-Poly1305 envelopes.
  `token_records` uses scope hash as PK and SQL CAS:
  `INSERT ... ON CONFLICT DO NOTHING`, `UPDATE ... WHERE revision = expected`,
  conditional `DELETE`. AAD binds the envelope to provider/application/account/
  purpose, so copying a payload to another scope fails decryption.
- Migrations inspect `schema_migrations`, execute DDL, and insert the version row in
  one transaction under `pg_advisory_xact_lock('SOMOVMIG')`. A transaction-local
  `lock_timeout` of 5 seconds bounds waiting for the advisory lock and migration table
  locks; timeout is transient and leaves no schema/version row, so a later cold start
  retries. Concurrent cold starts serialize; migration failure rolls back tables and
  version. The lock is transaction-scoped, so PostgreSQL releases it on commit,
  rollback, or connection loss.
- `PostgresRefreshCoordinator` uses `refresh_leases` with database `now()`; auth
  managers accept an optional coordinator and use it for both proactive and 401
  force-refresh paths. The lease TTL is the shared 60-second
  `REFRESH_LEASE_TTL_SECONDS`, which exceeds the 15-second auth request timeout. A
  losing instance performs one reload and returns `Unavailable` if no new token
  exists; it does not wait 500 ms or poll. A crashed owner blocks refresh for at most
  the TTL. Native keeps local locks only; Worker injects DO leases; Vercel injects
  PostgreSQL leases. PostgreSQL-backed manager concurrency is tested end-to-end for
  both Tidal and Qobuz.
- OAuth transaction storage: `OAuthStateStore` persists hashed state, application,
  account scope, hashed PKCE verifier, creation/expiry, and status. PostgreSQL consume
  is one atomic `UPDATE ... RETURNING`; state is single-use, expiring, scoped, and
  replay-protected. No provider OAuth flow is enabled; `PostgresOAuthStateStore` is a
  storage capability and is not injected into `AppState`.
- API key: Vercel state refuses to initialize without `SOMOV_API_KEY` unless
  `SOMOV_ALLOW_ANONYMOUS=true`; protected routes use the shared constant-time check.
- Local Vercel CLI runtime was blocked by a Windows symlink EPERM in the Vercel builder
  cache. Source, PostgreSQL integration, state/search/track/cold-start, OAuth state, and
  refresh concurrency were tested; production deployment/live providers were not.



## 11. Mochy and M7 cache (M6/M7)

- Mochy has no documented host-auth scheme. Mochy routes are opt-in
  (SOMOV_MOCHY_ENABLED=true) and do not use BitChord JWT/proof or the existing API
  key. Public exposure must be controlled by deployment/proxy.
- Provider account authentication and Tidal playback veto still apply to Mochy stream
  resolution; disabling host auth never disables provider authorization.
- M7 caches provider rows/metadata only. It never caches API keys, provider tokens,
  JWTs, proofs, auth headers, or signed stream URLs. Cache errors degrade to provider
  calls, not authorization bypass.
