# Deployment Overview (M3.7 Vercel, M3.8 Docker/Linux, M3.9 Acceptance)

SoMov has one shared core and provider logic, plus runtime adapters. Provider/auth code
depends on portable `somov-http`, `Clock`, and `TokenStore` contracts. Native Reqwest,
SystemClock, and encrypted file storage are isolated in `somov-http-reqwest`,
`somov-server`, and `somov-storage-native`. The native Axum server is executable and
runtime-tested. Other adapters have narrower verified scope.

M3.8 hardens the Docker/Linux path and adds smoke scripts that perform real container
and Linux-process checks. This environment has no Docker CLI, Compose plugin, Podman, or
WSL, and no Linux GNU C cross-compiler, so the image build, container runtime, and native
Linux runtime were **NOT RUN**; static review, cross-target checks, and Windows-local
Rust checks are the available evidence here. The environment was operationally re-probed
on 2026-12-12 (Agent D, `agent/ops-docker-linux`); the same blockers remain.

## Runtime compatibility matrix

Levels: Designed < Implemented < Compiles < Tests pass < Runtime tested < Deployed.

| Platform | Level achieved | Evidence / limitation |
|---|---|---|
| Windows native server | Runtime tested | `somov-server` built; `/health` 200, `/ready` 503 without providers, protected routes 401/200, search 503 and track 404 without providers |
| Linux native | Compiles (portable crates only) | Portable crates pass `x86_64-unknown-linux-gnu`; native server cross-check blocked by missing `x86_64-linux-gnu-gcc`; Linux runtime not executed |
| Docker | Implemented/audited; runtime NOT RUN | Hardened Dockerfile/compose, non-root UID 10001, healthcheck, SIGTERM/40 s stop grace, container smoke script; Docker CLI unavailable so image build/container/shutdown are unverified. Re-probed 2026-12-12: no Docker/Compose/Podman; runtime still NOT RUN |
| Cloudflare Workers | Local runtime tested | Worker bundle built; Wrangler local verified health 200, ready 200/503, API key 401/200, Qobuz/Tidal mock searches, DO persistence across restart, ciphertext-only DB; production deploy pending |
| Cloudflare Pages | Local runtime tested | Pages Functions + Rust WASM, Fetch/clock host bridge, Qobuz/TIDAL mock search/track, API auth, external DO persistence across restart, scope isolation, ciphertext-only storage; CI configured; deployment pending |
| Vercel Rust | Local integration tested | PostgreSQL 17 + mock: migration lock timeout, encrypted persistence, refresh leases, Qobuz/TIDAL catalogue and cold start; CI configured; Vercel CLI local HTTP blocked by Windows symlink EPERM; production deploy pending |
| Generic Rust hosting | Runtime tested locally | Native server path; Linux hosting not deployed |

### M3.6 Cloudflare Pages status levels

| Level | Status |
|---|---|
| Implemented | Yes: Pages Functions, Rust WASM ABI, host bridge, Fetch transport, Pages clock, external DO token/refresh storage |
| Locally tested | Yes: Wrangler Pages HTTP runtime, external Worker DO, mock Qobuz/TIDAL, API auth, restart persistence, scope isolation, Worker regression |
| CI configured | Yes: Pages WASM build, Node host tests, Pages runtime smoke, Worker build/regression |
| CI verified | No: GitHub Actions run was not observed from this environment |
| Deployment verified | No: no Pages project was deployed |
| Production verified | No: no production or live provider testing |

### M3.8 Docker/Linux status levels

| Level | Status |
|---|---|
| Implemented | Yes: hardened Dockerfile/compose/.dockerignore, container smoke script, native Linux smoke script, CI Docker and Linux smoke jobs |
| Locally tested | Partial: Rust fmt/check/clippy, release server build, full workspace tests with PostgreSQL, and portable-crate Linux GNU target check passed. Docker image build/container runtime and native Linux runtime were **NOT RUN**. Re-probe 2026-12-12: workspace check and release build passed; portable Linux GNU check passed; server Linux check still blocked at `aws-lc-sys` (missing `x86_64-linux-gnu-gcc`); smoke scripts exited 2 BLOCKED. Re-probe 2026-12-13: the same Docker/Linux runtime blockers remain. M6/M7 were subsequently integrated: the lockfile was regenerated, portable/workspace/release checks pass, Mochy/cache tests pass, and native file-cache restart persistence is tested. Docker image/container and native Linux runtime remain **NOT RUN**. |
| CI configured | Yes: Compose validation + Docker image build + container smoke, native Linux server smoke. Remote GitHub Actions execution was not observed. |
| Deployment verified | No |

Operational re-probe 2026-12-13 (Agent E, `agent/ops-validation`): Docker, Compose,
Podman, WSL, and the Linux GNU C cross-compiler remain unavailable; Docker/Linux runtime
checks remain **NOT RUN**. PostgreSQL 17.12, Node 24.15.0, Wrangler 4.173.1, and a cached
Vercel CLI 39.2.2 are present but do not provide a container or Linux runtime. A new
source-tree blocker was found: the M6/M7 scaffold commit `9e49e98` added
`somov-cache-persistent` to the workspace without updating `Cargo.lock`, so
`cargo check --locked` and the Dockerfile's `cargo build --locked` fail before
compilation. Cache persistence is not testable yet because the M7 persistent-cache crate
is a scaffold with no server integration or cache volume. Details:
`archive/M/M3/M3.8-DOCKER-LINUX-REPORT.md §10`.

Historical M3.6/M3.6.1 Vercel PostgreSQL evidence remains in the old reports and is
the base retained and hardened by M3.7; it is not the official M3.6 Pages milestone.

### M3.7 Vercel durable storage + catalogue status levels

| Level | Status |
|---|---|
| Implemented | Yes: PostgreSQL token/refresh/OAuth-state storage, bounded migration lock, shared catalogue/application, Vercel handlers |
| Locally tested | Yes: PostgreSQL 17, migration lock timeout/retry/idempotence, encrypted scope/persistence/tamper, Tidal+Qobuz two-manager leases, Vercel state/provider views/search/track/cold start with mock provider |
| CI configured | Yes: Linux PostgreSQL 17 service, mock provider, full workspace tests |
| CI verified | No: GitHub Actions run was not observed from this environment |
| Deployment verified | No: no Vercel deployment; local HTTP blocked by Windows symlink EPERM |
| Production verified | No: no production or live provider testing |

## Native server endpoints

- `GET /health` — liveness.
- `GET /ready` — 200 if at least one provider is configured, otherwise 503.
- `GET /api/v1/providers` — capabilities, auth state, Tidal account/entitlement
  (`Unsupported` for third-party Client Credentials).
- `GET /api/v1/search?q=...&artist=...&provider=qobuz|tidal`.
- `GET /api/v1/tracks/{provider}/{id}` — Qobuz metadata / Tidal catalogue metadata.
- No playback, manifest, or stream-resolution endpoint exists.

## Environment

```dotenv
SOMOV_API_KEY=
SOMOV_ALLOW_ANONYMOUS=false
SOMOV_BIND=0.0.0.0:3000
SOMOV_LOG=info
SOMOV_QOBUZ_ALLOW_EXPERIMENTAL=false
SOMOV_TIDAL_ALLOW_EXPERIMENTAL=false

# Native encrypted token storage (required when provider credentials are set)
SOMOV_TOKEN_STORAGE_DIR=/data/tokens
SOMOV_TOKEN_ENCRYPTION_KEY=
SOMOV_TOKEN_ENCRYPTION_KEY_ID=primary

# Qobuz
QOBUZ_APP_ID=
QOBUZ_APP_SECRET=
QOBUZ_USER_AUTH_TOKEN=
QOBUZ_USER_ID=
QOBUZ_TOKEN_PATH=

# Tidal Client Credentials
TIDAL_CLIENT_ID=
TIDAL_CLIENT_SECRET=
TIDAL_AUTH_URL=https://auth.tidal.com/v1
TIDAL_API_URL=https://openapi.tidal.com/v2
TIDAL_TOKEN_PATH=
```

Secrets belong in environment/secret managers, never in source or public manifests.
A public/non-loopback bind refuses to start without `SOMOV_API_KEY` unless
`SOMOV_ALLOW_ANONYMOUS=true` is an explicit decision. The Docker image defaults to
`0.0.0.0:3000`, so Docker deployments must provide a key or deliberate anonymous
opt-in. Compose reads an optional `.env`; a missing key still causes a fail-fast
startup error, not anonymous access.

## Verification

`cargo test --workspace` requires `SOMOV_TEST_DATABASE_URL` pointing at a disposable
PostgreSQL database and a loopback mock provider; the integration tests fail explicitly
when the variable is absent. CI provides both.

```bash
cargo fmt --all -- --check
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo check -p somov-http --target wasm32-unknown-unknown
cargo check -p somov-core -p somov-protocols --target wasm32-unknown-unknown
cargo check -p somov-runtime-cloudflare --target wasm32-unknown-unknown
cargo check -p somov-runtime-cloudflare-pages --target wasm32-unknown-unknown
cargo check -p somov-runtime-vercel
bash scripts/build-pages.sh   # or scripts/build-pages.ps1 on Windows
node --test crates/somov-runtime-cloudflare-pages/tests/host.test.mjs
node scripts/pages-smoke.mjs

# M3.8 Docker/Linux
rustup target add x86_64-unknown-linux-gnu
cargo check --locked -p somov-core -p somov-protocols -p somov-http -p somov-storage \
  -p somov-auth -p somov-providers -p somov-application --target x86_64-unknown-linux-gnu
cargo check --locked -p somov-server --target x86_64-unknown-linux-gnu
bash scripts/docker-smoke.sh      # real Docker required
bash scripts/linux-server-smoke.sh # real Linux required
```

M3.8 local evidence on Windows (no Docker/Compose/Podman/WSL; re-probed 2026-12-12):
`rustup target add` passed; the portable-crate Linux GNU check passed (45.66 s);
`cargo check --locked -p somov-server --target x86_64-unknown-linux-gnu` exited 101 in
`aws-lc-sys` because `x86_64-linux-gnu-gcc` is not installed. Both smoke scripts exited
2 with a `BLOCKED` message and did not fake a container or Linux run.
`cargo check --workspace --locked` and `cargo build --locked --release -p somov-server`
passed. Full `cargo test --workspace` used a dedicated disposable PostgreSQL database plus
the loopback mock provider: 420 passed, 0 failed after M4 integration (prior evidence; not
re-run in the re-validation because no Rust source changed). Docker/Linux runtime remains
**NOT RUN**.

Per-platform details: `docs/deployment/`.

## HTTP transport (M3.2)

- `somov-http` defines the portable request/response/error/trait contract. It compiles
  for `wasm32-unknown-unknown` and has no Reqwest or runtime dependency.
- `somov-http-reqwest` is the single native adapter. It is used by the native server,
  Vercel Rust Functions, Linux, Windows, Docker, and conventional Rust hosting.
- Auth managers and provider adapters receive `Arc<dyn HttpTransport>` via explicit
  constructors. There is no hidden runtime detection or process-global HTTP client.
- The native adapter uses TLS verification, no automatic redirects, explicit
  per-request timeouts, connection pooling, and bounded response reading.
- Cloudflare Workers use `CloudflareFetchTransport` (worker Fetch); Cloudflare Pages
  uses `PagesFetchTransport` through the JS host. Both implement
  `somov-http::HttpTransport` with manual redirects, timeouts, and bounded bodies, and
  neither links the native Reqwest adapter. The earlier "future Fetch" note is
  historical.

## Clock (M3.3)

- `somov-core::Clock` is the portable contract; `UnixTimestamp::now()` was removed.
- The native server creates one `SystemClock` and injects it into Qobuz auth/provider
  and Tidal auth. Vercel reuses the same `SystemClock` through `AppState`.
- Worker uses `WorkerClock` backed by `worker::Date`; Pages uses `PagesClock` backed by
  the host `Date.now()` bridge. Both convert milliseconds to Unix seconds and reject
  pre-epoch, non-integer, or overflow values.
- Clock errors map to `ProviderError::Unavailable` and HTTP 503; no timestamp is
  fabricated and no refresh loop starts.
- `ManualClock` provides deterministic expiry/error tests. Monotonic time for rate
  limits, latency, timeout, and backoff remains separate.

## API access control (M3.1.1)

- `SOMOV_API_KEY` protects `/api/v1/providers`, `/api/v1/search`, and
  `/api/v1/tracks/{provider}/{id}` on native, Worker, Pages, and Vercel adapters.
- Accepted headers: `X-API-Key: <key>` or `Authorization: Bearer <key>`.
- Constant-time comparison; keys are never logged or returned in errors.
- `/health` is always public. `/ready` is public but only returns configured booleans
  and a 200/503 status; it does not expose credentials or catalogue data.
- Loopback binds may run without a key. Non-loopback/public binds require
  `SOMOV_API_KEY` unless `SOMOV_ALLOW_ANONYMOUS=true` is explicitly set.
- Docker and Vercel deployments are public by default: configure a key.

## HTTP status semantics

Native and Vercel return the same status contract:

| Condition | Status |
|---|---:|
| Health success | 200 |
| Ready without a configured provider | 503 |
| Invalid request/query/provider | 400 |
| Unsupported method on known path | 405 |
| Missing/invalid API key | 401 |
| Provider authentication required | 401 |
| Entitlement/forbidden/capability | 403 |
| Not found | 404 |
| Rate limited | 429 (with Retry-After when available) |
| Provider unavailable | 503 |
| Invalid provider response/configuration | 502 |
| Unexpected internal error | 500 |

A JSON body containing an `error` field is never returned with HTTP 200 by the
handlers.

## Shutdown

- Native listens for Ctrl-C and SIGTERM on Unix.
- New requests stop being accepted, in-flight work is drained for up to 30 seconds
  (`SHUTDOWN_TIMEOUT`), then remaining connections are closed.
- Windows uses Ctrl-C only.
- The Docker image declares `STOPSIGNAL SIGTERM` and uses exec-form entrypoint so the
  server receives the signal. Compose adds `init: true` and sets
  `stop_grace_period: 40s`, which is longer than the 30 s drain window.
- Docker `stop`/SIGTERM behavior was **not executed** in this environment. The
  container smoke script checks exit code 0 and the `shutdown signal received` log
  where Docker is available.

## AppState lifecycle

- Native constructs state once at process start and injects one native transport.
- Vercel uses a `OnceCell` warm-state cell per Rust Function instance. Vercel deploys
  each `api/*.rs` file as an independent Function, so the cell is not a global cache
  shared across health, ready, providers, search, and track.
- It provides one safe initialization per warm instance and retries after failed
  initialization; it is not durable storage.
- Cold starts reinitialize providers and reacquire Tidal Client Credentials tokens.
- In-memory state is a performance cache, not durable persistence.

## Token storage (M3.4)

- `SOMOV_TOKEN_STORAGE_DIR` enables encrypted native file storage and requires
  `SOMOV_TOKEN_ENCRYPTION_KEY` (base64 32 bytes). `SOMOV_TOKEN_ENCRYPTION_KEY_ID`
  defaults to `primary`; `SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS` keeps old keys for
  rotation.
- Provider credentials require persistent storage. Memory storage is selected only with
  `SOMOV_ALLOW_EPHEMERAL_TOKEN_STORAGE=true` and is non-durable.
- `SOMOV_ALLOW_LEGACY_PLAINTEXT_TOKEN_IMPORT=true` explicitly imports old
  `QOBUZ_TOKEN_PATH`/`TIDAL_TOKEN_PATH` plaintext once; the original file is not
  overwritten and must be deleted after verification.
- Native file storage is encrypted with XChaCha20-Poly1305 and uses process-local CAS.
  Cross-process atomic unconditional writes are not claimed. Durable cross-instance
  backends are implemented for Worker/Pages (Durable Object SQLite) and Vercel
  PostgreSQL (M3.7). Cloudflare D1, Redis, and other Vercel
  backends are not implemented.
- Docker sets `SOMOV_TOKEN_STORAGE_DIR=/data/tokens`; mount a persistent volume at
  `/data`. The encryption key is supplied at container start and is not baked into the
  image. Losing the key makes existing encrypted token records unreadable.
- The native Docker server does **not** read PostgreSQL environment variables.
  `SOMOV_DATABASE_URL` is used only by the Vercel runtime. Do not expect a native
  container to persist tokens in PostgreSQL.

## Docker and PostgreSQL persistence

| Deployment | Token persistence | Environment/secrets persistence |
|---|---|---|
| Native Linux/Docker | Encrypted files under `/data/tokens`; requires a persistent volume | `.env`, Docker secret, or external secret manager; re-supplied every start |
| Vercel Rust | External PostgreSQL (`SOMOV_DATABASE_URL` or `POSTGRES_URL`/`DATABASE_URL`) | Vercel project environment/secrets; survives deployments |
| Cloudflare Worker/Pages | Durable Object SQLite | Wrangler secrets/project bindings |

Docker does not include a PostgreSQL service and does not need one. If the same source
is deployed to Vercel, configure PostgreSQL and the encryption key in Vercel, not in the
Docker image. `SOMOV_TOKEN_ENCRYPTION_KEY` must have the same stable value across
restarts and instances that share stored data; use
`SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS` for rotation.

## Cloudflare Worker (M3.5)

- Build: `worker-build --release` from `crates/somov-runtime-cloudflare`; Wrangler main
  is `build/worker/shim.mjs`.
- Local: `npx wrangler dev --port 8787`; verified `/health` 200, `/ready` 200/503,
  protected routes 401 without key and 200 with key, Qobuz/Tidal mock catalogue, and
  Durable Object encrypted token persistence across Worker restart.
- Durable Object: `TokenStoreObject` is SQLite-backed (`new_sqlite_classes` migration).
  Object identity is the SHA-256 scope hash; encrypted payloads only.
- Secrets: `npx wrangler secret put SOMOV_API_KEY`,
  `SOMOV_TOKEN_ENCRYPTION_KEY`, provider credentials. `wrangler.toml` vars are
  non-secret only.
- Production deployment was not run; no Cloudflare account deployment claim.
## Cloudflare Pages (M3.6)

- Build: `scripts/build-pages.ps1` / `scripts/build-pages.sh` produces the
  wasm-bindgen `web` glue and WASM in `functions/_lib/generated`.
- Local: build the Worker bundle, then run
  `wrangler pages dev -c pages/wrangler.toml -c worker/wrangler.toml --port 8788`
  with a loopback mock provider. Full procedure:
  `docs/deployment/CLOUDFLARE_PAGES.md`.
- Routes: `/health`, `/ready`, `/api/v1/providers`, `/api/v1/search`,
  `/api/v1/tracks/{provider}/{id}`. API key/Bearer/anonymous contract matches Worker.
- Storage: external `TOKEN_STORE` binding to the existing `TokenStoreObject`; Pages
  does not define a second Durable Object or a filesystem backend.
- Verified locally through actual Pages HTTP runtime, external DO, Qobuz/TIDAL mocks,
  Pages restart, scope isolation, ciphertext-only storage, and Worker regression.
- Pages deployment, production, live providers, and remote CI are not claimed.
- Vercel M3.7 retains and hardens the PostgreSQL durable backend.

## M5 BitChord native host

`somov-server` exposes:

```text
GET /manifest.json                  public
GET /search                         optional BitChord host auth
GET /stream/{provider}:{track-id}   optional BitChord host auth
GET /health, /ready, /api/v1/*      unchanged existing routes
```

Enable BitChord host auth with `SOMOV_BITCHORD_AUTH_ENABLED=true` and set
`SOMOV_BITCHORD_HOST` to the normalized public host. The default issuer is
`https://bitchord-auth.kushagrasingh.in`; JWKS is fetched over HTTPS with bounded
timeout/body and a one-hour cache. Manifest/search/stream are native-server-only in M5;
Worker/Pages/Vercel do not duplicate BitChord routes. `SOMOV_BITCHORD_ALLOW_DOWNLOADS`
must remain false because M5 has no download route. M6 Mochy and M7 persistent cache are
deferred.
## Vercel Rust + PostgreSQL (M3.7)

- Build: `cargo check -p somov-runtime-vercel`; Vercel detects `api/*.rs` bins.
- Required env: `SOMOV_DATABASE_URL` (`POSTGRES_URL`/`DATABASE_URL` fallback),
  `SOMOV_DATABASE_MAX_CONNECTIONS`, encryption key/id/previous, provider credentials,
  `SOMOV_API_KEY` (or explicit `SOMOV_ALLOW_ANONYMOUS=true`).
- Schema migration runs at cold-start pool initialization:
  `token_records`, `refresh_leases`, `oauth_states`, `schema_migrations`.
- Migration check, DDL, and version recording run in one transaction under a
  PostgreSQL transaction-scoped advisory lock. Waiting for that lock is bounded by a
  transaction-local `lock_timeout` of 5 seconds; a timeout is transient and leaves no
  schema/version row, so a later cold start retries. Concurrent cold starts serialize
  within the bound; failure rolls back both DDL and the version row.
- Encrypted payloads only; PostgreSQL CAS and database-time refresh leases.
  Ciphertext/tag modifications and ciphertext reassignment to another scope fail AEAD
  authentication.
- Refresh lease contract: 60 s TTL (above the 15 s auth request timeout), one reload
  for a losing invocation, then `Unavailable` if no new token exists. There is no
  500 ms wait or unbounded polling; callers retry on a later request. A crashed owner
  blocks refresh for at most the TTL.
- `PostgresOAuthStateStore` exists as a storage capability but is not injected into
  Vercel `AppState`; no provider OAuth flow is enabled.
- Local Vercel CLI 69.0.0 failed in the builder cache with Windows `EPERM` symlink;
  no production deployment was run. PostgreSQL migration lock timeout/retry/
  idempotence, encrypted scope/persistence/tamper, Tidal+Qobuz refresh concurrency,
  OAuth, and Vercel state/provider/search/track/cold-start tests passed locally.
- `.github/workflows/ci.yml` runs the full workspace against a PostgreSQL 17 service
  and a loopback mock provider. PostgreSQL tests fail explicitly when
  `SOMOV_TEST_DATABASE_URL` is absent; CI remote execution is not claimed here.
- See `archive/M/M3/M3.7-VERCEL-REPORT.md` and `archive/M/M3/M3.7-VERCEL-AUDIT.md`.

## Local PostgreSQL integration tests (M3.7)

Use a disposable database, never production:

```powershell
createdb -U postgres somov_test
$env:SOMOV_TEST_DATABASE_URL = "postgres://postgres:postgres@127.0.0.1:5432/somov_test"
$env:SOMOV_DATABASE_URL = $env:SOMOV_TEST_DATABASE_URL
$env:SOMOV_TOKEN_ENCRYPTION_KEY = "<base64 32-byte test key>"
$env:SOMOV_API_KEY = "test-key"
$env:SOMOV_QOBUZ_ALLOW_EXPERIMENTAL = "true"
$env:SOMOV_TIDAL_ALLOW_EXPERIMENTAL = "true"
$env:QOBUZ_APP_ID = "test-app"
$env:QOBUZ_APP_SECRET = "test-secret"
$env:QOBUZ_USER_ID = "user-1"
$env:QOBUZ_USER_AUTH_TOKEN = "test-token"
$env:QOBUZ_BASE_URL = "http://127.0.0.1:18080"
$env:TIDAL_CLIENT_ID = "test-client"
$env:TIDAL_CLIENT_SECRET = "test-secret"
$env:TIDAL_AUTH_URL = "http://127.0.0.1:18080"
$env:TIDAL_API_URL = "http://127.0.0.1:18080"
node crates/somov-runtime-vercel/tests/support/mock_provider.cjs
cargo test -p somov-storage-postgres --test postgres
cargo test -p somov-auth --test postgres_refresh
cargo test -p somov-runtime-vercel --test vercel_state
```

The mock provider is test-only. Do not reuse test credentials or the all-zero CI
encryption key outside CI.








## M6 Mochy and M7 cache

Mochy is an opt-in addon web module under /mochy:

`	ext
GET /mochy/manifest.json
GET /mochy/search?q=...&quality=...
GET /mochy/stream/{provider}:{track-id}?quality=...
`

Set SOMOV_MOCHY_ENABLED=true and point Mochy at base URL https://host/mochy.
Mochy has no host authentication; expose it only where appropriate. It does not use
BitChord JWT/proof or the API key, and provider/Tidal rules still apply.

M7 cache is optional and off by default. SOMOV_CACHE_DIR enables a local native file
backend; SOMOV_CACHE_MEMORY=true enables explicit ephemeral memory. TTL defaults to
300 s. Search rows/metadata are cached, matching is re-run, and signed stream URLs are
never persisted. The file backend is single-process/local; shared multi-instance cache
is not implemented. Existing API/BitChord routes remain unchanged.


Cache bounds are configurable with `SOMOV_CACHE_MAX_ENTRIES` (default 256, max 4096) and `SOMOV_CACHE_MAX_BYTES` (default 8 MiB, max 64 MiB).

## M8 clients and provider hardening

Only BitChord (root routes) and Mochy (`/mochy`) are supported client adapters.
MetroList, SimpMusic, InnerTune, and RiMusic are `NOT_SUPPORTED`: their inspected pinned
trees hardcode YouTube/InnerTube/NewPipe internals and have no generic external source
addon. A fork/client patch would be required; no upstream client was modified.

Qobuz adds ISRC-aware search text while retaining the experimental gate and authorized
stream path. Tidal remains catalogue-only; full playback stays disabled. No live
client/provider environment was available, so those tests are NOT RUN.
