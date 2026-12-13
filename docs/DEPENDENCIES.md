# DEPENDENCIES

## 1. Method

Versions and licenses were checked with `cargo info` on 2026-12-09 from crates.io.
The numbers below are a snapshot; dependencies are pinned when the relevant crate starts
using them and after `cargo tree`/`cargo deny` is clean. There are no wildcard versions.

## 1.1 Dependencies installed at M2

Core/domain still uses `serde`, `thiserror`, `toml`, and `url`. M2 adds the
HTTP/async runtime for auth and the Qobuz provider.

| Crate | Installed version | License | MSRV | Function |
|---|---|---|---|---|
| serde | 1.0.230 | MIT OR Apache-2.0 | 1.71 | serialization |
| thiserror | 2.0.21 | MIT OR Apache-2.0 | 1.77 | typed errors |
| toml | 1.2.3+spec-1.1.0 | MIT OR Apache-2.0 | 1.85 | config |
| url | 2.5.9 | MIT OR Apache-2.0 | 1.63 | URL validation |
| tokio | 1.54.1 | MIT | 1.85 | async runtime, time, sync, fs |
| reqwest | 0.13.5 | MIT OR Apache-2.0 | 1.85 | HTTP client (rustls, json, query) |
| async-trait | 0.1.92 | MIT OR Apache-2.0 | 1.71 | provider trait |
| md-5 | 0.11.0 | MIT OR Apache-2.0 | 1.85 | Qobuz request signing |
| secrecy | 0.10.3 | Apache-2.0 OR MIT | 1.60 | secret wrapper |
| zeroize | 1.9.2 | Apache-2.0 OR MIT | 1.85 | sensitive memory cleanup |
| wiremock (dev) | 0.6.5 | MIT OR Apache-2.0 | not listed | mock HTTP tests |
| tempfile (dev) | 3.27.0 | MIT OR Apache-2.0 | 1.63 | token storage tests |
| serde_json | 1.0.157 | MIT OR Apache-2.0 | 1.71 | JSON auth/provider/test |

Transitive M1 remains. M2 adds transitive HTTP/TLS and test stack (among others
`hyper`, `h2`, `rustls`, `rustls-webpki`, `aws-lc-rs`, `tower`, `tracing`). All
direct dependencies are permissive; full-tree `cargo deny` is scheduled for M7. There are no
GPL/AGPL dependencies yet.

Note: reqwest 0.13 uses the `form` feature (OAuth Client Credentials),
`json`, `query`, and `rustls` (not `rustls-tls`). Tokio uses the `fs` feature for
token storage.

M2.1 adds no dependencies. M2.1.1–M2.1.2.3 also add no dependencies.
M3 adds no new crates; the `reqwest` `form` feature is enabled for the TIDAL token endpoint
(using the existing `serde_urlencoded`).
Custom `Deserialize` for zeroizing tokens and typed tier enums uses the existing `serde`
APIs.
Hardening uses existing APIs: `reqwest` streaming chunks, incremental `md-5`,
`zeroize`, `tokio::fs::OpenOptions` mode, and manual backup/rollback on Windows.
No Windows ACL crate was added; Windows protection is documented as a
limitation (NTFS ACL/secrets manager is the deployment's responsibility).

M3/M3.2 portability: `somov-core`, `somov-protocols`, and `somov-http` pass
`cargo check --target wasm32-unknown-unknown`. At M3.2 `somov-auth`/`somov-providers`
are still native-only; M3.5 makes them portable for the Worker and M3.6 uses them in Pages.
The native Reqwest/rustls transport remains isolated in `somov-http-reqwest`. See ADR
0014, 0017, and 0024.


## 2. Core runtime

| Crate | Version | License | MSRV | Function | Decision |
|---|---|---|---|---|---|
| tokio | 1.54.1 | MIT | 1.85 | async runtime, timers, fs, signal | Use |
| axum | 0.8.9 | MIT | 1.80 | HTTP server | Use (M5+) |
| reqwest | 0.13.5 | MIT OR Apache-2.0 | 1.85.0 | provider HTTP client | Use, rustls |
| serde | 1.0.230 | MIT OR Apache-2.0 | 1.71 | serialization | Use |
| serde_json | 1.0.157 | MIT OR Apache-2.0 | 1.71 | JSON | Use |

Planned features:

- `tokio`: `rt-multi-thread`, `macros`, `signal`, `fs`, `time`, `sync`.
- `reqwest`: `json`, `rustls-tls`, `gzip`, `brotli`, `http2`, `charset`. Avoid
  `native-tls` so cross-platform builds are consistent.
- `axum`: `json`, `tokio`, `http1`, `http2`, `tower-log`.
- `serde`: `derive`.

## 3. Matching and quality

| Crate | Version | License | MSRV | Function | Decision |
|---|---|---|---|---|---|
| strsim | 0.11.1 | MIT | 1.56 | title/artist similarity | Use |

Unicode normalization will use `unicode-normalization` (needs to be added at M4;
the Unicode-3.0/MIT license must be re-verified). Do not use crates that bring a large
database.

## 4. Cache and rate limit

| Crate | Version | License | MSRV | Function | Decision |
|---|---|---|---|---|---|
| moka | 0.12.16 | (MIT OR Apache-2.0) AND Apache-2.0 | 1.71.1 | async TTL/LRU cache | Evaluate; in-house alternative |
| governor | 0.10.4 | MIT | unknown | token bucket rate limiter | Evaluate; in-house alternative |

Notes:

- `moka` pulls in quite a few dependencies. If the need is only TTL+LRU+single-flight,
  a small in-house implementation (like the reference) is lighter and easier to audit.
- `governor` MSRV is not listed; verify before pinning. Alternative: a simple token bucket
  with `tokio::sync::Mutex` + `Instant`.
- M4 uses the in-repo TTL/LRU cache in somov-cache; moka/governor remain unused. Single-flight remains M7.

## 5. Secrets and observability

| Crate | Version | License | MSRV | Function | Decision |
|---|---|---|---|---|---|
| secrecy | 0.10.3 | Apache-2.0 OR MIT | 1.60 | secret wrapper | Use |
| zeroize | 1.9.2 | Apache-2.0 OR MIT | 1.85 | sensitive memory cleanup | Use |
| tracing | 0.1.44 | MIT | 1.65.0 | structured logging | Use |
| tracing-subscriber | 0.3.23 | MIT | 1.65.0 | subscriber/env filter | Use |

Rule: `Debug` on secret types must redact; signed URLs must not be fields
that are automatically logged.

## 6. Errors and async traits

| Crate | Version | License | MSRV | Function | Decision |
|---|---|---|---|---|---|
| thiserror | 2.0.21 | MIT OR Apache-2.0 | 1.77 | typed errors | Use |
| async-trait | 0.1.92 | MIT OR Apache-2.0 | 1.71 | async trait object | Use |

Rust 2024 already supports async fn in traits, but `dyn` compatibility is still simpler
with `async-trait` at M1. Re-evaluate if the trait does not need dyn.

## 7. Host auth (BitChord)

| Crate | Version | License | MSRV | Function | Decision |
|---|---|---|---|---|---|
| p256 | 0.14.0 | Apache-2.0 OR MIT | 1.85 | ECDSA P-256 proof verification | Use (M5) |
| ed25519-dalek | 3.0.0 | BSD-3-Clause | 1.85 | Ed25519 JWT verification | Use (M5) |
| jsonwebtoken | 12.0.0 | MIT | 1.88.0 | decode/verify JWT | Evaluate; could be replaced by manual verification |
| base64 | to be checked | MIT/Apache | — | base64url | Use (M5) |

Notes:

- `jsonwebtoken` raises MSRV to 1.88. If manual verification with
  `ed25519-dalek` + `serde_json` is sufficient, the dependency is reduced.
- `p256` and `ed25519-dalek` are also used for test vectors.
- Do not store the host private key; the verifier only needs the public key.

## 8. Config and utilities

| Crate | Version | License | MSRV | Function | Decision |
|---|---|---|---|---|---|
| toml | 1.2.3+spec-1.1.0 | MIT OR Apache-2.0 | 1.85 | config file | Use |
| url | 2.5.9 | MIT OR Apache-2.0 | 1.63 | URL validation | Use |
| time | to be checked | MIT OR Apache-2.0 | — | timestamp/expiry | Evaluate vs `chrono` |
| clap | to be checked | MIT OR Apache-2.0 | — | CLI | Use (M2+) |

Avoid two time crates at once. Choose one (`time` or `chrono`) after feature
review. All times are stored in UTC; `expires_at` in JSON uses ISO-8601/RFC 3339.

## 9. Dev and CI

| Tool | Function | Required |
|---|---|---|
| cargo-audit | vulnerability scan | Yes, M7 |
| cargo-deny | license/duplicate/source policy | Yes, M7 |
| cargo-fuzz | parser fuzzing | Yes for protocol parsers (M7) |
| cargo-nextest | fast test runner (optional) | No |
| rustfmt | formatting | Yes |
| clippy | lint | Yes |

`cargo-deny` license allowlist:

```toml
[licenses]
allow = ["MIT", "Apache-2.0", "BSD-3-Clause", "ISC", "Unicode-3.0", "Zlib", "MPL-2.0"]
```

MPL-2.0 is only allowed for dependencies, not project code. GPL/AGPL are rejected without
an explicit decision.

## 10. Not used

- Heavy database (Postgres/MySQL).
- FFmpeg as a required dependency.
- Provider HTML scrapers.
- DRM/decryption libraries.
- Libraries that carry third-party credentials.
- MusicBrainz/AcoustID as required dependencies.

SQLite may be added only if persistent metadata/config is genuinely needed,
and must go through an ADR.

## 11. MSRV and toolchain

- Development toolchain: `1.99.1` (`rust-toolchain.toml`).
- Workspace `rust-version`: `1.88` (influenced by `jsonwebtoken` 12; can be lowered if
  JWT verification is manual).
- Every MSRV increase must be recorded in an ADR/CHANGELOG.

## 12. Reproducibility

- `Cargo.lock` is committed.
- Pin tested minor/patch versions; do not use wildcards.
- Review `cargo tree -d` for duplication.
- `cargo vendor` is optional for offline CI builds.

## 1.2 M3.1 dependencies (server/runtime adapters)

| Crate | Version | License | Function |
|---|---|---|---|
| axum | 0.8.9 | MIT | native HTTP server |
| tower (dev) | 0.5.3 | MIT | router tests (`ServiceExt`) |
| http-body-util (dev) | 0.1.5 | MIT | collect response body in tests |
| tracing | 0.1.44 | MIT | server logs |
| tracing-subscriber | 0.3.23 | MIT | log filter/init |
| worker | 0.8.6 | Apache-2.0 | Cloudflare Worker Fetch adapter |
| vercel_runtime | 2.4.1 | Apache-2.0 | Vercel Rust Function adapter |

Additional dev-only `zeroize` is used by server/auth token tests. No new crate was
added for Qobuz/Tidal provider logic. `worker` and `vercel_runtime` are runtime-specific
and are not linked into portable crates.
## 1.3 M3.2 dependencies (portable HTTP transport)

| Crate | Version | License | Function | Reason |
|---|---|---|---|---|
| http | 1.6.0 | MIT OR Apache-2.0 | portable status/header types | Standard HTTP types already used by axum/reqwest; avoids implementing custom headers |
| somov-http | 0.1.0 (workspace) | MIT OR Apache-2.0 | transport contract | Separates providers from client/runtime |
| somov-http-reqwest | 0.1.0 (workspace) | MIT OR Apache-2.0 | native transport | The only place Reqwest is imported |

Dependency changes:

- `somov-auth` and `somov-providers` remove the direct `reqwest` dependency and
  add `somov-http`. The `somov-http-reqwest` dev-dependency is only used by native tests
  that need real HTTP.
- `somov-server` adds `somov-http` and `somov-http-reqwest`; the server creates one
  native transport and injects it into auth managers and providers.
- The workspace `reqwest` is narrowed to the `rustls` feature only. The `form`, `json`,
  and `query` features are no longer needed because form bodies are encoded with
  `url::form_urlencoded` and JSON is parsed by the adapters.
- `url` and `http` remain direct dependencies only in the crates that use them; providers
  import portable types through the `somov-http` re-export.
- There is no second HTTP abstraction library. `worker` and `vercel_runtime` remain
  runtime-specific and are not included in portable crates.
- `somov-http` passes `cargo check --target wasm32-unknown-unknown`. `somov-auth`,
  `somov-providers`, and `somov-http-reqwest` remain native-only at M3.2.

## 1.4 M3.2.1 dependencies (secret-safe buffers)

- `somov-http` adds `zeroize` (already in the workspace) for `SensitiveBody` and
  `QueryValue::Sensitive`. No new external crates.
- `SensitiveBody` uses `Zeroize` on `Drop`; `HttpBody` distinguishes plain and sensitive
  bodies.
- `url::form_urlencoded::byte_serialize` is used to build sensitive form bodies
  without an intermediate `String` and without realloc.
- No provider/auth dependency changes; `somov-http-reqwest` remains the only
  Reqwest importer.

## 1.5 M3.3 dependencies (portable clock)

- No new external dependencies.
- `Clock`, `ClockError`, and `ManualClock` live in `somov-core`; they only use
  `std::sync`/`std::time` (native) and the existing `thiserror`.
- `SystemClock` lives in `somov-server` and uses `std::time`.
- `WorkerClock` lives in `somov-runtime-cloudflare` and uses `worker::Date`, which is
  already a dependency of that runtime.
- `UnixTimestamp::now()` is removed; no new time crate.
- Monotonic time still uses `std::time::Instant` and Tokio timers.

## 1.6 M3.4 dependencies (portable token storage)

| Crate | Version | License | Function | Reason |
|---|---|---|---|---|
| chacha20poly1305 | 0.10.1 | Apache-2.0 OR MIT | AEAD XChaCha20-Poly1305 | Audited RustCrypto implementation; portable; 24-byte nonce |
| base64 | 0.22.1 | MIT OR Apache-2.0 | envelope/native file encoding | Stable format for nonce, ciphertext, payload |
| sha2 | 0.10.9 | MIT OR Apache-2.0 | SHA-256 key-to-filename | Native file names do not use raw identifiers |
| getrandom | 0.2.16 | MIT OR Apache-2.0 | native random nonce | Only `somov-storage-native`; fails closed on failure |
| zeroize | workspace | Apache-2.0 OR MIT | plaintext/key cleanup | Already used; added to `somov-storage` |

- `somov-storage` does not depend on the filesystem, Reqwest, environment, or host runtime;
  `somov-storage-native` is the only filesystem and `getrandom` adapter.
- `chacha20poly1305` is configured with `default-features = false, features = ["alloc"]`
  so it does not pull `getrandom`/`rand_core` into the WASM target.
- `async-trait` is removed from `somov-auth`; `TokenStore` uses boxed futures
  with conditional `Send` like `Clock`/`HttpTransport`.
- `tokio` in `somov-auth` is limited to the `sync` feature; dev-dependencies still use the
  workspace Tokio for timer/IO tests.
- There is no second encryption library and no dependency was upgraded.

## 1.7 M3.5 dependencies (Cloudflare Worker runtime)

| Crate | Version | Function | Reason |
|---|---|---|---|
| futures-util | 0.3.31 | stream/select | Worker Fetch streaming + timeout select |
| js-sys | 0.3 | Uint8Array/Reflect | Worker Fetch body and performance.now fallback |
| wasm-bindgen | 0.2 | macro runtime | `#[durable_object]`/worker macros |
| getrandom (js) | 0.2.16 | Web Crypto nonce | Worker only; native uses OS |
| url | workspace | query parsing | Already used by the workspace |
| somov-application | workspace | shared orchestration | Native/Worker do not duplicate route logic |

- `worker` remains 0.8.6 (latest 0.9.0 is available but not upgraded so the dependency
  scope remains controlled). `worker-build` 0.8.6 is installed as a build tool,
  not a runtime dependency.
- `getrandom` for `somov-storage-native` remains native; the `js` feature is only active on the
  wasm Worker target.
- `somov-providers` adds `js-sys` only for the wasm32 target (performance.now
  fallback because `std::time::Instant` is unavailable).
- There is no Reqwest/Tokio net in the Worker; no unrelated dependencies were
  upgraded.

## 1.8 M3.6 dependencies (Vercel PostgreSQL runtime)

| Crate | Version | Function | Reason |
|---|---|---|---|
| sqlx | 0.8.6 | PostgreSQL pool/SQL/TLS | Vercel native runtime; pooled serverless access |
| somov-storage-postgres | workspace | TokenStore/OAuth/refresh adapter | Postgres implementation of portable contracts |
| serial_test | 3.5 | test serialization | PostgreSQL integration tests share one database |

- `sqlx` uses `runtime-tokio-rustls` + `postgres`, no macros/offline compile.
- Pool is bounded (`SOMOV_DATABASE_MAX_CONNECTIONS`, default 3, max 20) with idle/acquire
  timeouts.
- No filesystem or Reqwest dependency added to portable storage/auth/provider crates.
- Vercel native runtime reuses existing Reqwest transport, SystemClock, encryption,
  and shared application layer.
- No unrelated dependency upgrades.

## 4. Cloudflare runtime dependencies (M3.5-M3.6)

- worker 0.8.6 for the Worker adapter and SQLite Durable Object; worker-build
  0.8.6 produces the bundle.
- wasm-bindgen 0.2.130, js-sys 0.3, and wasm-bindgen-futures 0.4 for the Pages
  WASM ABI and JS host bridge.
- getrandom with the js feature for Worker/Pages nonces; native storage keeps its
  native source.
- somov-cloudflare-protocol is an internal crate shared by Worker/Pages; it contains
  DTOs and payload bounds only, not provider logic.
- Pages Functions use Wrangler 4.173.1 locally; the generated wasm-bindgen glue is a
  build artifact and is regenerated by scripts/build-pages.*.
- No Reqwest, native filesystem, or Tokio network runtime is linked into Pages/Worker
  WASM. The host bridge owns Fetch.

M3.6 Pages adds no new third-party Rust dependency beyond wasm-bindgen/js-sys and the
existing getrandom JS feature. Node and Python 3 are test/tooling dependencies only.
