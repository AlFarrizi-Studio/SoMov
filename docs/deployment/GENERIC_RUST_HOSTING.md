# Generic Rust Hosting (Fly.io, Railway, Render, VPS)

## Status

Native server is implemented and runtime-tested locally. No remote deployment was
performed.

## Build

```bash
cargo build --release -p somov-server
```

## Run

```bash
SOMOV_BIND=0.0.0.0:3000 ./target/release/somov-server
```

Health/readiness endpoints:

```bash
curl -fsS http://localhost:3000/health
curl -i http://localhost:3000/ready
```

## Environment

See `docs/DEPLOYMENT.md`. Provide secrets through the platform secret manager.
`SOMOV_QOBUZ_ALLOW_EXPERIMENTAL`/`SOMOV_TIDAL_ALLOW_EXPERIMENTAL` default false.

## Storage

Mount a persistent volume and set `SOMOV_TOKEN_STORAGE_DIR` (for example `/data/tokens`)
plus `SOMOV_TOKEN_ENCRYPTION_KEY` (base64 32 bytes) and
`SOMOV_TOKEN_ENCRYPTION_KEY_ID=primary`. The native server uses encrypted files; the
legacy `TIDAL_TOKEN_PATH`/`QOBUZ_TOKEN_PATH` variables are only for explicit one-time
plaintext import. Do not use process memory as durable storage for user refresh tokens.
Tidal Client Credentials can reacquire tokens. PostgreSQL (`SOMOV_DATABASE_URL`) is not
read by the native server; it belongs to the Vercel runtime.

## Platform notes

- Fly.io: use a persistent volume for `/data` and the container image.
- Railway/Render: attach a persistent disk or external secret store; expose port 3000.
- VPS: run behind a TLS reverse proxy and a process supervisor.

No Fly.io/Railway/Render deployment was tested. Tidal playback remains hard-disabled.
