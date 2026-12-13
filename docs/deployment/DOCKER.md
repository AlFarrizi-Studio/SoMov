# Docker Deployment

## Status

The Docker configuration is implemented and statically audited. The image build,
container runtime, healthcheck execution, non-root runtime, volume persistence, and
SIGTERM shutdown were **NOT RUN** in this environment because the Docker CLI and WSL
are unavailable. Do not claim a successful Docker test until `scripts/docker-smoke.sh`
passes on a host with Docker.

Operational re-probe 2026-12-12 (Agent D, `agent/ops-docker-linux`): Docker, Compose,
Podman, nerdctl, and WSL remain unavailable; no Linux GNU C cross-compiler is installed.
Runtime checks remain **NOT RUN**. The Dockerfile/compose/.dockerignore/CI files were
normalized to LF and the smoke scripts were extended; none of that is a runtime proof.

Operational re-probe 2026-12-13 (Agent E, `agent/ops-validation`): Docker, Compose,
Podman, nerdctl, buildah, containerd, WSL, and the Linux GNU C cross-compiler remain
unavailable. Runtime checks remain **NOT RUN**. PostgreSQL 17.12, Node 24.15.0,
Wrangler 4.173.1, and a cached Vercel CLI 39.2.2 are present but do not provide a
container or Linux runtime. A new source-tree blocker was found: the M6/M7 scaffold
commit `9e49e98` added `somov-cache-persistent` to the workspace without updating
`Cargo.lock`, so `cargo build --locked` (used by the Dockerfile) fails before
compilation. See `archive/M/M3/M3.8-DOCKER-LINUX-REPORT.md §10`.

| Check | Status |
|---|---|
| Dockerfile/compose/.dockerignore | Implemented, statically reviewed, LF-normalized |
| Image build | **NOT RUN** (Docker CLI unavailable; re-probed 2026-12-12 and 2026-12-13) |
| Locked dependency resolution | **PASS**: committed M6/M7 lockfile; `cargo check --locked --workspace` passed |
| Container start / `/health` / `/ready` | **NOT RUN** (smoke now also checks image contents, secrets, restart, log redaction) |
| Non-root UID 10001 | **NOT RUN** (configuration reviewed only) |
| `/data` volume persistence | **NOT RUN** |
| SIGTERM graceful shutdown | **NOT RUN** (source path reviewed) |
| Linux GNU target, portable crates | Passed locally; committed `--locked` passes |
| Native server Linux cross-check | **BLOCKED** (exit 101 in `aws-lc-sys`; missing `x86_64-linux-gnu-gcc`) |
| Native Linux runtime | **BLOCKED** (no Linux/WSL) |
| Compose config validation | **NOT RUN** locally; CI step added |
| CI configured | Yes: Compose validation + image build + container smoke, native Linux server smoke |
| CI verified / deployment verified | No |

## Files

- `Dockerfile` — multi-stage build, Debian runtime, non-root user, healthcheck,
  `STOPSIGNAL SIGTERM`, `/data` token volume.
- `.dockerignore` — excludes VCS/worktree state, docs/tests, env files, and generated
  Worker/Pages output from the build context.
- `compose.yaml` — named `/data` volume, `init`, 40 s stop grace, dropped capabilities.
- `scripts/docker-smoke.sh` — real container smoke test (build, health/readiness,
  auth, non-root, image contents/secrets, restart, persistence, SIGTERM, log redaction);
  exits 2 with `BLOCKED` when Docker is absent.
- `scripts/linux-server-smoke.sh` — native Linux process smoke test (health/readiness,
  API-key/Bearer auth, log redaction, SIGTERM); exits 2 on non-Linux hosts.
- `.github/workflows/ci.yml` — Compose validation, Docker build + smoke, and native Linux
  server smoke jobs.
- `.gitattributes` — forces LF for `Dockerfile`, `.dockerignore`, `compose.yaml`, the CI
  workflow, and shell scripts so Linux checkouts and Docker build contexts do not receive
  CRLF.

## Image design

- Builder: `rust:1.99.1-bookworm`. The tag was verified through the Docker Hub
  registry API on 2026-12-12 (index digest
  `sha256:e6f2cff35d0f309acf8433b4f05878ed77092602c5065cc81801177da0bb3a9c`).
  The tag is pinned, not the digest; no image was pulled or built here.
- `cmake` and `perl` are installed in the builder because `aws-lc-sys` (the rustls
  crypto provider selected by the workspace lockfile) needs them in addition to the
  C toolchain in the official Rust image.
- The build uses `--locked` and BuildKit cache mounts for the Cargo registry and
  `/build/target`. Because cache mounts are not committed to the image layer, the
  release binary is copied to `/build/somov-server` in the same `RUN`; the runtime
  stage copies that normal-layer file.
- Runtime: `debian:bookworm-slim` with `ca-certificates` (outbound TLS) and `curl`
  (healthcheck).
- User/group `somov`, UID/GID 10001. `/data/tokens` is created and owned by `somov`.
- `ENTRYPOINT` is exec-form, so `somov-server` is PID 1 and receives SIGTERM.
  `STOPSIGNAL SIGTERM` is explicit.
- `HEALTHCHECK` is liveness: `/health` returns 200 whenever the process serves HTTP.
  `/ready` is separate and returns 503 until at least one provider is configured.
  The healthcheck uses `curl --noproxy '*'`, so proxy variables inherited through
  `.env` cannot route the loopback check through a proxy.
- OCI title/description/license labels are set.

## Build precondition (2026-12-13)

The Dockerfile uses `cargo build --locked`. On the current branch, `Cargo.lock` is
stale: the M6/M7 scaffold commit `9e49e98` added `somov-cache-persistent` to the
workspace but did not update the lock. `cargo check --locked --workspace` exits 101 and
the image build would fail at lockfile resolution before compiling. Update `Cargo.lock`
and verify `cargo check --locked --workspace` before building. This is independent of
Docker availability.

## Build and run

```bash
docker build --tag somov:local .
docker run --rm --publish 3000:3000 --env-file .env \
  --volume somov-data:/data somov:local
```

The image binds to `0.0.0.0:3000` by default. A public bind refuses to start without
`SOMOV_API_KEY` unless `SOMOV_ALLOW_ANONYMOUS=true` is an explicit decision. Ensure
`.env` is present and contains at least:

```dotenv
SOMOV_API_KEY=<long random value>
```

Health and readiness:

```bash
curl -fsS http://localhost:3000/health
curl -i http://localhost:3000/ready
curl -i http://localhost:3000/api/v1/providers
```

Expected without provider credentials: `/health` 200, `/ready` 503, protected routes
401 without `X-API-Key`/Bearer and 200 with the key. `/ready` only becomes 200 after a
provider is configured.

Docker Compose v2 with support for the optional `env_file` mapping form (the legacy
v1 `docker-compose` does not parse it):

```bash
docker compose config --quiet
docker compose up --build --detach
docker compose ps
docker compose logs --follow
docker compose down
```

Compose reads an optional `.env`, mounts the named `somov-data` volume at `/data`,
injects `init` for signal forwarding/reaping, and sets `stop_grace_period: 40s`
(the server drains for up to 30 s). It drops all Linux capabilities and sets
`no-new-privileges`. The Compose file pins the container bind to `0.0.0.0:3000`; set
provider opt-ins and secrets in `.env`.

## Persistent storage

The image sets `SOMOV_TOKEN_STORAGE_DIR=/data/tokens`. Mount a persistent volume at
`/data` and supply the encryption key at runtime:

```text
SOMOV_TOKEN_STORAGE_DIR=/data/tokens
SOMOV_TOKEN_ENCRYPTION_KEY=<base64 32-byte key>
SOMOV_TOKEN_ENCRYPTION_KEY_ID=primary
SOMOV_TOKEN_ENCRYPTION_PREVIOUS_KEYS=<kid:base64,...>   # rotation only
```

- The encryption key is never baked into the image or shipped in `.env.example`.
- Losing the key makes existing encrypted token records unreadable. Keep it in a
  Docker secret, an excluded env file, or an external secret manager.
- File records are `0600` and written with atomic rename on Linux. The file store uses
  process-local CAS; cross-process conditional writes are not claimed.
- Memory storage is used only with `SOMOV_ALLOW_EPHEMERAL_TOKEN_STORAGE=true` and is
  not durable.
- A named or host volume is required for container replacement. Files under `/data`
  survive `docker rm` only when the volume is retained.

## PostgreSQL and environment persistence

The native Docker server does **not** connect to PostgreSQL. `SOMOV_DATABASE_URL` and
the `POSTGRES_URL`/`DATABASE_URL` fallbacks are read only by the Vercel runtime
(`somov-runtime-vercel`, M3.7 pre-work). Compose deliberately starts no database.

- Native Docker persistence is the `/data` volume plus the stable encryption key.
- Environment values and secrets are not stored in the image; supply them on every
  container start through `.env`, Docker secrets, or an external manager.
- For Vercel, PostgreSQL and `SOMOV_TOKEN_ENCRYPTION_KEY` must persist in the Vercel
  project environment across deployments.
- Do not point the native container at PostgreSQL expecting token persistence.

## Secrets

Use Docker secrets, an env file excluded from Git, or an external secrets manager.
Never bake `SOMOV_API_KEY`, `QOBUZ_APP_SECRET`, `TIDAL_CLIENT_SECRET`,
`SOMOV_TOKEN_ENCRYPTION_KEY`, access tokens, or refresh tokens into the image.
`.dockerignore` excludes `.env` and `.env.*` (except `.env.example`). The Dockerfile
does not copy environment files.

## Container smoke test

The script performs real Docker operations and checks:

1. image build (unless `SKIP_BUILD=1`);
2. `/health` 200; HEALTHCHECK exists and targets `/health`;
3. runtime image contains `/usr/local/bin/somov-server`, no `/build`, and no `.env`;
4. image `Config.Env` contains no API, token-encryption, or provider secret names;
5. non-root UID 10001 / `Config.User=somov`;
6. `/ready` 503 without providers;
7. protected route 401 without/with an invalid key and 200 with `X-API-Key` or Bearer;
8. `/data/tokens` writable with mode `0600`;
9. `docker restart` returns to healthy;
10. `docker stop` exits 0, logs `shutdown signal received`, and leaks no API key;
11. named-volume data survives container replacement;
12. missing `SOMOV_API_KEY` on a public bind exits 1;
13. provider credentials without `SOMOV_TOKEN_ENCRYPTION_KEY` exit 1.

```bash
bash scripts/docker-smoke.sh
# Reuse an image built by CI:
IMAGE=somov:ci SKIP_BUILD=1 bash scripts/docker-smoke.sh
```

Exit code 0 means every check passed. Exit code 2 means Docker is missing and nothing
was run. Exit code 1 is a real failure.

## Linux target checks

```bash
rustup target add x86_64-unknown-linux-gnu
cargo check -p somov-core -p somov-protocols -p somov-http -p somov-storage \
  --target x86_64-unknown-linux-gnu
cargo check -p somov-server --target x86_64-unknown-linux-gnu
```

In this environment the portable-crate check passed. The native server check is
**BLOCKED** on Windows: `aws-lc-sys` needs a Linux C target compiler and fails with
`failed to find tool "x86_64-linux-gnu-gcc": program not found`. Run it on Linux or
with a GNU cross toolchain.

Native Linux process smoke:

```bash
bash scripts/linux-server-smoke.sh
```

The script builds `somov-server`, runs it with a test API key and no providers, checks
`/health` 200, `/ready` 503, protected routes (missing/invalid key 401, `X-API-Key` or
Bearer 200), verifies that the API key does not appear in logs, sends SIGTERM, and
requires exit code 0 plus the `shutdown signal received` log. It exits 2 on non-Linux
hosts.

## Verification performed here

Re-probed 2026-12-12 (Agent D) and 2026-12-13 (Agent E); exact command output is in
`archive/M/M3/M3.8-DOCKER-LINUX-REPORT.md §9` and `§10`.

### 2026-12-12 (Agent D)

| Command | Result |
|---|---|
| `where.exe docker` / `docker --version` | Not found / not recognized (CLI unavailable) |
| `docker compose version` / `podman --version` / `nerdctl` | Not found |
| `wsl --status` | WSL not installed (exit 50) |
| `x86_64-linux-gnu-gcc`, `clang`, `zig`, `lld` | Not found |
| `bash scripts/docker-smoke.sh` | BLOCKED, exit 2, no container run |
| `bash scripts/linux-server-smoke.sh` | BLOCKED, exit 2 on MINGW64 |
| `cargo check ... -p somov-core ... -p somov-storage -p somov-auth -p somov-providers -p somov-application --target x86_64-unknown-linux-gnu` | Passed (45.66 s) |
| `cargo check -p somov-server --target x86_64-unknown-linux-gnu` | Exit 101 at `aws-lc-sys` (no `x86_64-linux-gnu-gcc`) |
| `cargo check --workspace --locked` | Passed (3m 08s) |
| `cargo build --locked --release -p somov-server` | Passed (2m 45s) |
| `cargo fmt --all -- --check` | Passed |
| `cargo test --workspace` (PostgreSQL 17 + mock) | 372 passed, 0 failed (prior M3.8 run; not re-run) |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings` | Passed (prior M3.8 run; not re-run) |
| `bash -n scripts/docker-smoke.sh scripts/linux-server-smoke.sh` | Passed |
| Compose/CI YAML parse | Passed (PyYAML static parse) |
| Docker Hub tag/digest re-query | Passed; images not pulled |
| Line-ending check | Windows checkout materialized CRLF; blobs were LF. `.gitattributes` now forces LF for owned config files and the worktree was renormalized |

### 2026-12-13 (Agent E)

| Command | Result |
|---|---|
| `docker --version` / `docker compose version` / `where.exe docker` | Not recognized / not found (CLI absent) |
| `podman`, `nerdctl`, `docker-compose`, `buildah`, `skopeo`, `containerd`, `ctr` | Not found |
| Docker/Podman/containerd services | None; only NVIDIA display services and `postgresql-x64-17` |
| Docker Desktop / Rancher / Podman Desktop paths, `~/.docker`, `~/.wslconfig` | Absent |
| `wsl --status` / `wsl -l -v` | WSL not installed (exit 50 / exit 1) |
| Native Linux (`uname -s`) | `MINGW64_NT-10.0-26300` (not Linux) |
| `gcc`, `cc`, `clang`, `zig`, `lld`, `x86_64-linux-gnu-gcc` | Not found |
| `bash scripts/docker-smoke.sh` | BLOCKED, exit 2, no container run |
| `bash scripts/linux-server-smoke.sh` | BLOCKED, exit 2 on MINGW64 |
| `cargo check --locked --workspace` | PASS after M6/M7 lockfile regeneration |
| Portable Linux GNU check after temporary lock regeneration | Passed (50.03 s) |
| `cargo check -p somov-server --target x86_64-unknown-linux-gnu` | Exit 101 at `aws-lc-sys` (no `x86_64-linux-gnu-gcc`) |
| `cargo check --workspace` after temporary lock regeneration | Passed (2m 20s) |
| `cargo build --release -p somov-server` after temporary lock regeneration | Passed (4m 21s) |
| `cargo fmt --all -- --check` | Passed |
| PostgreSQL 17.12 | Client/server present; `127.0.0.1:5432` accepting; not used by native Docker |
| Node / npm / Wrangler | 24.15.0 / 11.12.1 / 4.173.1 |
| Vercel CLI | Cached 39.2.2 runs; 69.0.0 incomplete; local HTTP EPERM not safely rechecked |
| Docker Hub tag/digest re-query | Passed; images not pulled |
| M7 cache persistence | Native file backend + server restart test PASS; Docker `/data/cache` volume NOT RUN |
| `Cargo.lock` | Regenerated for M6/M7 and committed; `--locked` check passes |

The earlier scaffold lockfile blocker was resolved during M6/M7 integration. M6/M7
source, Mochy/cache tests, lockfile, and native file-cache restart persistence are now
integrated. Docker image/container and `/data/cache` persistence remain NOT RUN because
no Docker/WSL runtime exists on this host.

## Known limitations and residual risks

- The M6/M7 lockfile was regenerated and committed; `cargo check --locked` is expected
  to pass. No Docker build has been run to prove the full image path.
- M7 file cache and server integration are implemented; Compose mounts `/data` and sets
  `SOMOV_CACHE_DIR=/data/cache`. Docker cache persistence is **NOT RUN** and must not be
  claimed until the container test executes.
- Image build, container runtime, image content/secret inspection, non-root execution,
  volume persistence, restart, and graceful shutdown are unverified until the smoke
  script runs on a Docker host.
- Compose startup was not executed; only static parsing and a CI `docker compose config`
  step exist. The optional `env_file` form requires a Compose v2 release that supports
  the mapping form; legacy v1 `docker-compose` does not.
- Podman was probed but is unavailable; no Podman compatibility claim is made.
- No TLS termination. Run behind a TLS reverse proxy.
- The image tag is pinned by version, not digest; a registry re-tag could change the
  base image. The current tag/index digest was re-verified on 2026-12-12 and 2026-12-13.
- Only the server binary is built; no multi-arch claim is made. Building for another
  architecture still requires the matching Docker platform/toolchain.
- The healthcheck is liveness only. It does not represent provider readiness; use
  `/ready` for that.
- Tidal full playback remains hard-disabled.
- The native file token store is not a cross-process conditional store. Use one writer
  or a future durable backend for multi-instance deployments.
- The native Docker server does not use PostgreSQL; a container + PostgreSQL persistence
  scenario is not applicable and was not run.
- The Docker/Linux config files are now LF via `.gitattributes`; binaries/scripts copied
  from a non-LF checkout should still be checked on the target host.

## Required follow-up on a Docker host

Before the following, update `Cargo.lock` for `somov-cache-persistent` (and the
`somov-cache` tokio edge) and verify `cargo check --locked --workspace`. The Dockerfile
uses `--locked`; without this, the build fails before compiling.

1. `docker build --tag somov:local .` and record the digest.
2. Run `bash scripts/docker-smoke.sh` and attach the full output, including image
   content/secret inspection, restart, audit auth, and log redaction.
3. Run `docker compose config` and `docker compose up --build` with a test `.env`.
4. Run `bash scripts/linux-server-smoke.sh` on Linux.
5. Run `cargo check -p somov-server --target x86_64-unknown-linux-gnu` on Linux or with
   a GNU cross toolchain.
6. Confirm the Compose `env_file` optional form works with the deployed Compose v2
   version (legacy v1 does not parse the mapping form).
