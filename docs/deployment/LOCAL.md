# Local Native Deployment

## Status

Implemented and runtime-tested on Windows. Linux native compiles in the workspace but
was not executed in this environment.

## Prerequisites

- Rust 1.99.1 via rustup.
- Operator-owned provider credentials (optional; server starts with providers
  unconfigured).
- Network access to provider APIs or a mock server.

## Build and run

```powershell
cargo build -p somov-server
$env:SOMOV_BIND="127.0.0.1:3000"
$env:SOMOV_LOG="info"
.\target\debug\somov-server.exe
```

Tested runtime behavior (Windows):

- `GET /health` → `{"status":"ok"}` (200)
- `GET /ready` without credentials → 503
- `GET /api/v1/providers` → qobuz/tidal entries, `configured=false`

## Configuration

Environment variables are listed in `docs/DEPLOYMENT.md`. Secrets are not printed by
the server. `SOMOV_QOBUZ_ALLOW_EXPERIMENTAL` and
`SOMOV_TIDAL_ALLOW_EXPERIMENTAL` default to false.

## Storage

Production provider credentials require encrypted persistent storage:

```powershell
$env:SOMOV_TOKEN_STORAGE_DIR = "$PWD\data\tokens"
$env:SOMOV_TOKEN_ENCRYPTION_KEY = "<base64 32-byte key>"
$env:SOMOV_TOKEN_ENCRYPTION_KEY_ID = "primary"
```

- `SOMOV_TOKEN_ENCRYPTION_KEY` is required; missing/invalid key fails startup.
- Files are written with Unix `0600` + atomic rename. Windows replacement is
  best-effort/rollback, not claimed atomic; use NTFS ACL or a secrets manager.
- Memory storage is used only with `SOMOV_ALLOW_EPHEMERAL_TOKEN_STORAGE=true` and is
  not durable.
- Old `QOBUZ_TOKEN_PATH`/`TIDAL_TOKEN_PATH` plaintext files are imported only with
  `SOMOV_ALLOW_LEGACY_PLAINTEXT_TOKEN_IMPORT=true`; the original file remains and must
  be deleted after verification.
- One key is used for both providers; records are scoped by provider/app/account/purpose.

## Limitations

- No live provider verification.
- Tidal playback hard-disabled.
- Linux runtime not executed here.

## API key and HTTP semantics

- Loopback development may run without `SOMOV_API_KEY`.
- Protected routes return 401 without a valid `X-API-Key` or
  `Authorization: Bearer` value when a key is configured.
- `/health` is public; `/ready` is public but only exposes configured booleans.
- Ctrl-C and SIGTERM (Linux) drain in-flight requests for up to 30 seconds.

## Clock

The native server creates one `somov_server::SystemClock` at startup and injects the
same `SharedClock` into Qobuz auth/provider and Tidal auth. Token expiry, `ExpiringSoon`,
request signing, and stream expiry use that clock. Clock failures return
`Unavailable`/HTTP 503; there is no `SystemTime` fallback in shared business logic.
Rate limiting, latency, timeout, and backoff continue to use monotonic `Instant`.
