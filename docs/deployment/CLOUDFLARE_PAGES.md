# Cloudflare Pages (M3.6)

## Status

| Level | Status |
|---|---|
| Implemented | Yes: Rust WASM runtime, JS host bridge, Pages Functions routes, Fetch transport, Pages clock, external Durable Object storage |
| Locally tested | Yes: Wrangler Pages local HTTP runtime, Worker-hosted DO, Qobuz/TIDAL mocks, restart persistence, auth |
| CI configured | Yes: Pages build, Node host tests, local Pages runtime smoke, Worker regression |
| CI verified | No: remote GitHub Actions execution has not been observed |
| Deployment verified | No: no Pages project was deployed |
| Production verified | No: no live provider or production behaviour was tested |

Cloudflare Pages runs the API through Rust/WASM and the shared `somov-application`
layer. It is not a static site, a Worker reverse proxy, or a TypeScript provider
implementation.

## Architecture

```text
Cloudflare Pages
â”œâ”€â”€ public/ static assets
â””â”€â”€ functions/
    â”œâ”€â”€ health.js
    â”œâ”€â”€ ready.js
    â”œâ”€â”€ api/v1/[[path]].js
    â””â”€â”€ _lib/
        â”œâ”€â”€ bridge.js            request/response, env allowlist, WASM loader
        â”œâ”€â”€ host.js              Fetch, DO, Date.now host functions
        â””â”€â”€ generated/
            â”œâ”€â”€ somov_pages.js   wasm-bindgen web glue
            â””â”€â”€ somov_pages_bg.wasm
                â”‚
                â””â”€â”€ somov-runtime-cloudflare-pages
                    â”œâ”€â”€ somov-application
                    â”œâ”€â”€ somov-auth
                    â”œâ”€â”€ somov-providers
                    â”œâ”€â”€ somov-core
                    â”œâ”€â”€ somov-http
                    â””â”€â”€ somov-storage
                        â””â”€â”€ external Worker DO: TokenStoreObject
                            â”œâ”€â”€ token_records
                            â””â”€â”€ refresh_leases
```

The bridge owns only host interoperability: request/response conversion, the
environment allowlist, WebAssembly loading, Fetch calls, `Date.now()` calls, and
Durable Object stub calls. Provider orchestration, authentication, search, metadata,
quality, and error mapping remain in Rust.

## WASM ABI

`crates/somov-runtime-cloudflare-pages` exports:

```text
abi_version() -> u32
handle_request(request_json, body, env_json, host) -> Promise<string>
```

- `request_json`: `{method, url, headers: [[name, value]]}`.
- `body`: `Uint8Array`, bounded to 256 KiB.
- `env_json`: allowlisted environment values plus `TOKEN_STORE_BOUND`.
- `host`: `{ nowMs, fetch, doFetch }`.
- The result is a JSON envelope `{status, headers, body}` where `body` is UTF-8 JSON.

The runtime returns stable JSON errors instead of panicking. The bridge catches WASM
initialization or handler rejection and returns a generic `500 internal_error` without
a stack or secret. The WASM module has no native filesystem or Reqwest dependency.

## Build

```powershell
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked
powershell -ExecutionPolicy Bypass -File scripts/build-pages.ps1
```

Linux/macOS:

```bash
cargo install wasm-bindgen-cli --version 0.2.130 --locked
bash scripts/build-pages.sh
```

The build produces `functions/_lib/generated/somov_pages_bg.wasm` and
`functions/_lib/generated/somov_pages.js` using the wasm-bindgen `web` target. Pages
Functions import the `.wasm` as a `WebAssembly.Module`; the bridge calls
`init({ module_or_path: wasmModule })`. Generated `.d.ts` files are removed because the
Pages Functions bundler treats them as JavaScript input.

## Routes

| Method | Endpoint | Auth | Notes |
|---|---|---|---|
| GET | `/health` | Public | `200 {"status":"ok"}` |
| GET | `/ready` | Public | `200` when at least one provider is configured, otherwise `503` |
| GET | `/api/v1/providers` | Protected | Same provider/capability contract as Worker/native |
| GET | `/api/v1/search` | Protected | `q` required; provider/artist/album/isrc/duration_ms accepted |
| GET | `/api/v1/tracks/{provider}/{id}` | Protected | Qobuz metadata or Tidal catalogue metadata |

Unknown API routes return `404 not_found`; malformed query/provider input returns `400`;
oversized request bodies return `413`; missing/invalid API keys return `401`; missing
API key configuration returns `503 api_key_not_configured`; anonymous access requires
`SOMOV_ALLOW_ANONYMOUS=true`. `/health` remains public.

Unsupported methods on known paths return `405 method_not_allowed` (aligned in M3.9
across native, Worker, and Pages); unknown paths return `404`. There is no playback,
manifest, CDN, or stream endpoint. Tidal full playback remains hard-disabled.

## Bindings and secrets

Pages Functions cannot define Durable Objects. The Pages project binds the existing
Worker class:

```toml
[[durable_objects.bindings]]
name = "TOKEN_STORE"
class_name = "TokenStoreObject"
script_name = "somov"
```

The DO Worker must be deployed separately before Pages. The Pages binding receives a
`DurableObjectNamespace`; the JS host calls `idFromName(scopeHash)` and the existing M3.5
protocol. Storage logic is not duplicated.

Configure these as Pages secrets, never `[vars]` or source:

```text
SOMOV_API_KEY
SOMOV_TOKEN_ENCRYPTION_KEY
SOMOV_TOKEN_ENCRYPTION_KEY_ID
SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS
QOBUZ_APP_ID
QOBUZ_APP_SECRET
QOBUZ_USER_ID
QOBUZ_USER_AUTH_TOKEN
TIDAL_CLIENT_ID
TIDAL_CLIENT_SECRET
```

Non-secret URLs, user agents, country, experimental flags, and
`SOMOV_ALLOW_ANONYMOUS` may be vars. The bridge forwards only an allowlisted set; it
does not expose bindings to responses or logs.

Local `.dev.vars` is supported for development and must never be committed.

## Local development

The Pages runtime requires the Worker DO process. The simplest local setup is one
Wrangler dev session with two configs:

```powershell
# Terminal 1: mock providers
node crates/somov-runtime-vercel/tests/support/mock_provider.cjs

# Terminal 2: Pages + Worker DO configs
npx wrangler pages dev `
  -c crates/somov-runtime-cloudflare-pages/wrangler.toml `
  -c crates/somov-runtime-cloudflare/wrangler.toml `
  --port 8788 `
  --binding SOMOV_ALLOW_EXPERIMENTAL_QOBUZ=true `
  --binding SOMOV_ALLOW_EXPERIMENTAL_TIDAL=true
```

The Worker config must already contain `build/worker/shim.mjs`:

```powershell
cd crates/somov-runtime-cloudflare
worker-build --release
```

Alternative separate-process binding using `--do TOKEN_STORE=TokenStoreObject@somov`
is supported by Wrangler, but the combined two-config session was the configuration
used for verified local tests.

Test-only `.dev.vars` values are written by the smoke script and removed afterwards.
The script uses a temporary `--persist-to` directory so local state is disposable.

## Automated local/CI smoke

```bash
cargo test -p somov-runtime-cloudflare-pages
node --test crates/somov-runtime-cloudflare-pages/tests/host.test.mjs
node scripts/pages-smoke.mjs
```

`scripts/pages-smoke.mjs` starts the mock provider, the Pages + Worker DO dev session,
and asserts:

- health/ready, API-key/Bearer auth, anonymous opt-in and anonymous denial;
- Qobuz and TIDAL mock search, track metadata, and capability output;
- unknown routes, invalid query/provider input, large-body rejection;
- TIDAL token persistence across a Pages restart with no second token request;
- two TIDAL scopes in separate DO records;
- ciphertext-only storage, no plaintext token, no lingering refresh lease;
- unready 503 without provider configuration;
- Worker health/ready/auth/search/track regression.

It requires Node and Python 3 (SQLite inspection), both present in the CI runner.
This smoke is local-runtime verification, not a deployment.

## Deployment procedure

1. Deploy the Worker and its SQLite Durable Object migration:
   `cd crates/somov-runtime-cloudflare && wrangler deploy`.
2. Configure Pages secrets in the dashboard.
3. Ensure `wrangler.toml` binds `TOKEN_STORE` to `TokenStoreObject` with
   `script_name = "somov"`.
4. Build the Pages artifacts with `scripts/build-pages.sh` or `.ps1`.
5. Deploy the Pages project with `wrangler pages deploy` from
   `crates/somov-runtime-cloudflare-pages`.
6. Verify `/health`, `/ready`, auth, and mock or permitted provider calls before
   claiming production support.

No deployment was run for M3.6.

## Remaining limitations

- No Pages deployment or production verification.
- No remote CI execution observed; the job is configured only.
- No live Qobuz/TIDAL verification or production credentials.
- WASM startup-failure handling is implemented in the bridge but was not fault-injected
  as a separate runtime scenario.
- Local verification uses Node/Python tooling for smoke and SQLite inspection.
- Cloudflare Pages cannot define Durable Objects; the external Worker remains a
  deployment dependency.
- Refresh loser semantics remain the existing `Unavailable`-then-retry behavior; the
  documented 500 ms bounded wait was not present in the M3.5/M3.6 runtime and is a
  documentation correction/backlog item, not a Pages regression.

