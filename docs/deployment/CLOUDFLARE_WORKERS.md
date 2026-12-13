# Cloudflare Workers

## Status

**Implemented and local-runtime tested with mock providers.** Production deployment
was not performed (no account deployment was run). Cloudflare Pages is implemented as
a separate adapter in M3.6; see `docs/deployment/CLOUDFLARE_PAGES.md`.

## Implemented

- Crate: `crates/somov-runtime-cloudflare`, Worker 0.8.6.
- Routes: `GET /health`, `GET /ready`, `GET /api/v1/providers`,
  `GET /api/v1/search`, `GET /api/v1/tracks/{provider}/{id}`.
- Shared application layer: `somov-application`.
- Worker Fetch transport: `CloudflareFetchTransport` implementing `somov-http::HttpTransport`.
  No automatic redirect following (`RequestRedirect::Manual`), `AbortController` +
  `Delay` timeout, streaming body limits.
- `WorkerClock` backed by `worker::Date`; timestamp conversion tested in the host test
  suite and used at runtime locally.
- `WorkerEncryptionKeyProvider` reads Secret bindings; `WorkerNonceSource` uses Web
  Crypto/getrandom-js; encrypted payloads only reach the Durable Object.
- `TokenStoreObject` SQLite Durable Object:
  - `token_records` (scope hash, revision, ciphertext BLOB);
  - `refresh_leases` (scope hash, random owner, expiry);
  - single-statement CAS for insert/replace/delete.
- Application-level refresh lease: 60 s TTL, atomic acquire/release, token reload
  before refresh, and `Unavailable` instead of indefinite polling. The runtime does not
  currently implement the previously documented 500 ms bounded wait; a loser reloads
  once and callers retry. This is recorded for M3.7 review.
- API key: `SOMOV_API_KEY` secret; `X-API-Key` or Bearer; constant-time compare;
  `SOMOV_ALLOW_ANONYMOUS=true` explicit opt-in only. `/health` public.
- No playback/manifest/CDN route; Tidal full playback remains hard-disabled.

## Build

```powershell
rustup target add wasm32-unknown-unknown
cargo check -p somov-runtime-cloudflare --target wasm32-unknown-unknown
cargo install worker-build --version 0.8.6 --locked
worker-build --release
npx wrangler dev --port 8787
```

`worker-build` generated `build/worker/shim.mjs` and the wasm bundle. `wrangler.toml`
maps `main` to that shim and binds:

```toml
[[durable_objects.bindings]]
name = "TOKEN_STORE"
class_name = "TokenStoreObject"

[[migrations]]
tag = "v1"
new_sqlite_classes = ["TokenStoreObject"]
```

## Secrets

Set secrets with Wrangler; do not put them in `wrangler.toml` or commit them:

```bash
npx wrangler secret put SOMOV_API_KEY
npx wrangler secret put SOMOV_TOKEN_ENCRYPTION_KEY
npx wrangler secret put SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS   # rotation only
npx wrangler secret put QOBUZ_APP_ID
npx wrangler secret put QOBUZ_APP_SECRET
npx wrangler secret put QOBUZ_USER_ID
npx wrangler secret put QOBUZ_USER_AUTH_TOKEN
npx wrangler secret put TIDAL_CLIENT_ID
npx wrangler secret put TIDAL_CLIENT_SECRET
```

Non-secret vars in `wrangler.toml`: `SOMOV_TOKEN_ENCRYPTION_KEY_ID`,
`SOMOV_ALLOW_ANONYMOUS`, `SOMOV_ALLOW_EXPERIMENTAL_QOBUZ`,
`SOMOV_ALLOW_EXPERIMENTAL_TIDAL`.

## Local runtime verification

`npx wrangler dev --port 8787` was run with mock provider endpoints. Verified:

- `/health` 200; `/ready` 503 unconfigured and 200 configured;
- protected routes 401 without/invalid API key, 200 with key/Bearer;
- Qobuz mock search and track metadata through Worker Fetch;
- Tidal mock Client Credentials, search, and track metadata;
- DO SQLite schema initialized; encrypted token record persisted;
- token survived Worker restart (no new token POST on the next search);
- SQLite payload starts with encrypted envelope (`{"v":1,"alg":"xchach...`) and no
  plaintext token was present;
- Tidal capability report remains `full_playback: disabled`.

## Not implemented

- Production deployment and live Qobuz/TIDAL verification.
- Cross-isolate load/lease stress beyond local Wrangler checks.
- A 500 ms bounded refresh wait or equivalent retry policy (M3.7 review).
- D1 backend (Durable Object SQLite is used).

The Worker does not link Reqwest, native filesystem, or Tokio net code.

## Demo-only custom provider hosts

`SOMOV_ALLOW_CUSTOM_PROVIDER_HOSTS=true` permits a non-Qobuz/Tidal HTTPS base URL
(e.g. a mock provider Worker/Pages deployment) for local demos. It defaults to false
and must never be enabled in production; the normal allowlist remains Qobuz/Tidal or
loopback HTTP.
