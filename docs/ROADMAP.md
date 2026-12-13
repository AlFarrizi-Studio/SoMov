# SoMov Roadmap Alignment

This file is the authoritative milestone order after the M3.6 naming correction.

| Milestone | Scope | Status |
|---|---|---|
| M3.1.1 | Native/Vercel correctness | Complete |
| M3.2 | Portable HTTP transport | Complete |
| M3.2.1–2 | HTTP secret hardening | Complete |
| M3.3 | Portable Clock | Complete |
| M3.4 | Portable TokenStore + encryption | Complete |
| M3.5 | Cloudflare Workers + Durable Objects | Complete |
| M3.6 | Cloudflare Pages | Complete for implemented/local scope; deployment not verified |
| M3.7 | Vercel durable storage + catalogue | Complete for implemented/local scope; deployment not verified |
| M3.8 | Docker/Linux verification | Implemented and statically audited; Docker image/container/runtime and native Linux runtime NOT RUN (host limitation); portable Linux GNU cross-check passed |
| M3.9 | Full M3 acceptance | Accepted with documented Docker/Linux runtime exception |
| M4 | Resolver | Accepted for library/application-façade scope |
| M5 | BitChord adapter + `somov-server` | Accepted for local integration scope; Docker/Linux runtime and official live-client playback remain BLOCKED/NOT RUN |
| M6 | Mochy protocol | Accepted for local integration scope under `/mochy`; live client NOT RUN |
| M7 | Persistent/single-flight cache and CI/runtime improvements | Accepted for local integration scope; shared/multi-instance cache deferred |
| M8 | Universal client/provider audit and capability hardening | Accepted for local integration scope; unsupported clients and live provider tests NOT RUN |

## Naming correction

The files `archive/M/M3/M3.6-REPORT.md`, `archive/M/M3/M3.6-AUDIT.md`, `archive/M/M3/M3.6.1-REPORT.md`, and
`archive/M/M3/M3.6.1-AUDIT.md`, plus ADR 0022 and ADR 0023, record Vercel PostgreSQL work that was
historically labelled M3.6. That history is retained unchanged.

Under the official roadmap:

- **M3.6** is **Cloudflare Pages** and is documented by
  `archive/M/M3/M3.6-PAGES-REPORT.md` and `archive/M/M3/M3.6-PAGES-AUDIT.md`.
- **M3.7** is **Vercel durable storage + catalogue**; the retained Vercel PostgreSQL
  implementation and M3.6.1 hardening are the base, hardened further in M3.7. See
  `archive/M/M3/M3.7-VERCEL-REPORT.md` and `archive/M/M3/M3.7-VERCEL-AUDIT.md`.
- **M3.8** is the Docker/Linux deployment and runtime work, documented by
  `archive/M/M3/M3.8-DOCKER-LINUX-REPORT.md` and `archive/M/M3/M3.8-DOCKER-LINUX-AUDIT.md`.
- Historical reports must not be renamed, overwritten, or treated as the Pages report.

## Status levels

| Status | Meaning |
|---|---|
| Implemented | Source implementation exists |
| Locally tested | An actual local test was executed |
| CI configured | Workflow contains the corresponding job |
| CI verified | Remote GitHub Actions execution was observed |
| Deployment verified | Actual deployment was confirmed |
| Production verified | Live production behaviour was tested |

M3.6 Pages is locally tested and CI configured. It is not CI verified, deployment
verified, or production verified.

M3.7 Vercel is locally tested with PostgreSQL 17 and the loopback mock provider, and is
CI configured. It is not CI verified, deployment verified, or production verified; the
Windows Vercel CLI local runtime remains blocked by a builder-cache symlink `EPERM`.

M3.8 Docker/Linux is implemented and statically audited. Docker image/container
runtime and native Linux runtime are **NOT RUN** in this environment (no Docker CLI,
no WSL). Portable crates pass the Linux GNU target check; native `somov-server` Linux
cross-check is blocked by the missing GNU C cross-compiler for `aws-lc-sys`.

## Resolved in M4

- ISRC-first matching with hard conflict rejection and conservative query-only-ISRC policy.
- Strict metadata gates (title/edition/artist/featured/duration) and fuzzy ranking-only.
- Deterministic ranking, same-recording grouping, and ambiguous-match rejection.
- Resolver search/resolve facade, quality/delivery validation, identity-preserving failover.
- Bounded in-memory search/metadata/stream TTL caches; no single-flight/persistence yet.
- M4 library tests are offline; no network/Postgres required.

## Resolved in M3.7

- PostgreSQL advisory migration lock waiting is bounded by a transaction-local
  `lock_timeout` (5 s). Lock-held, timeout, retry, concurrent migration, and
  idempotence tests pass.
- Auth refresh losers keep the one-reload-then-`Unavailable` contract; there is no
  500 ms wait. The 60 s lease TTL is documented against the 15 s auth timeout and is
  covered by real PostgreSQL two-manager tests for Tidal and Qobuz.
- Vercel catalogue readiness/provider views/default provider/search/track/cold-start
  behavior is covered by the real PostgreSQL state harness.

## Carry-forward backlog

- M3.7 deployment verification: Vercel CLI local HTTP is blocked by Windows symlink
  `EPERM`; production deployment, remote CI execution, and live providers are not
  verified.
- M3.8: Docker image build, container start/health/graceful shutdown/persistence, and
  native Linux runtime remain NOT RUN until a Docker/WSL/Linux host is available.
- M3.8: native `somov-server` Linux cross-check needs a GNU C cross-compiler.
- M3.8: decide whether image digests should be pinned instead of version tags.
- M3.9 is accepted with the documented Docker/Linux exception; matrix/report/audit are in `archive/M/`.
- M4: host integration (application/server/protocol routes), live-provider verification,
  stream-only resolve metadata contract, and durable/single-flight cache remain open.
  M4 matching/resolver/cache implementation is locally tested; no production claim.








