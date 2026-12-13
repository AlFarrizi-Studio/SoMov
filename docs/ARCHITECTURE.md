# ARCHITECTURE — SoMov v3

## 1. Architecture principles

- **One core resolver**; all hosts/protocols call the same functions.
- **Separate adapters** for each provider and each host protocol.
- **Typed errors** and explicit capability status; no ambiguous error strings.
- **Async-safe**: no blocking I/O in the Tokio runtime.
- **Bounded**: concurrency, cache, retry, and response size are bounded.
- **No hidden workaround**: when a provider changes, the adapter becomes `Unavailable`
  instead of being forced to work with tricks.

## 2. Workspace

```text
somov/
â”œâ”€â”€ Cargo.toml                 workspace (resolver v3, edition 2024, MSRV 1.88)
â”œâ”€â”€ rust-toolchain.toml        1.99.1
â”œâ”€â”€ crates/
â”‚   â”œâ”€â”€ somov-core             domain model + provider trait + error + config
â”‚   â”œâ”€â”€ somov-http             portable HTTP contract (request/response/error/trait)
â”‚   â”œâ”€â”€ somov-http-reqwest     native HTTP implementation (Reqwest)
â”‚   â”œâ”€â”€ somov-storage          TokenStore contract, key, memory, encryption
â”‚   â”œâ”€â”€ somov-storage-native   encrypted file store + native key/nonce
â”‚   â”œâ”€â”€ somov-auth             Qobuz/Tidal typed token schema + auth manager
â”‚   â”œâ”€â”€ somov-providers        Qobuz & Tidal adapters
â”‚   â”œâ”€â”€ somov-matching         normalization, ISRC, duration, fuzzy, ranking
â”‚   â”œâ”€â”€ somov-resolver         search/resolve/quality/fallback/validation
â”‚   â”œâ”€â”€ somov-cache            search/metadata/stream cache
â”‚   â”œâ”€â”€ somov-protocols        BitChord & Mochy adapters
â”‚   â”œâ”€â”€ somov-server           Axum HTTP server + admin API
â”‚   â”œâ”€â”€ somov-cli              operator CLI
â”‚   â””â”€â”€ somov-media            optional media processing (feature `transcode`)
â”œâ”€â”€ tests/                     cross-crate integration tests
â””â”€â”€ docs/
```

`default-members` excludes `somov-server`, `somov-cli`, and `somov-media`. A full build
uses `--workspace`; a core build uses the default members.

## 3. Dependency direction

```mermaid
graph TD
    core[somov-core]
    app[somov-application]
    http[somov-http]
    httpn[somov-http-reqwest]
    storage[somov-storage]
    storagen[somov-storage-native]
    auth[somov-auth]
    prov[somov-providers]
    match[somov-matching]
    res[somov-resolver]
    cache[somov-cache]
    proto[somov-protocols]
    server[somov-server]
    cli[somov-cli]
    media[somov-media]

    app --> core
    app --> auth
    app --> prov
    auth --> core
    auth --> http
    auth --> storage
    prov --> core
    prov --> auth
    prov --> http
    httpn --> http
    storage --> core
    storagen --> storage
    storagepg[somov-storage-postgres] --> storage
    match --> core
    res --> core
    res --> prov
    res --> match
    res --> cache
    proto --> core
    proto --> res
    server --> core
    server --> res
    server --> proto
    server --> auth
    server --> httpn
    server --> storagen
    server --> app
    worker[somov-runtime-cloudflare] --> app
    worker --> http
    worker --> auth
    worker --> storage
    vercel[somov-runtime-vercel] --> app
    vercel --> server
    vercel --> storagepg
    cli --> core
    cli --> res
    cli --> auth
    media --> core
```

Rules: `somov-core` must not depend on any other crate. Protocol adapters must not
contain provider logic. Providers must not import protocol adapters. `somov-auth` and
`somov-providers` depend only on the `somov-http`/`Clock`/`TokenStore` contracts, not
on Reqwest or the native filesystem; the host runtime chooses the transport, clock, and
storage implementations.

## 4. Domain model (M1 plan)

```rust
pub enum ProviderId { Qobuz, Tidal }

pub struct TrackQuery {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub isrc: Option<String>,
}

pub struct TrackCandidate {
    pub provider: ProviderId,
    pub provider_track_id: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_ms: Option<u64>,
    pub isrc: Option<String>,
    pub artwork_url: Option<String>,
    pub hires_available: Option<bool>,
}

pub struct AudioRendition {
    pub codec: Codec,
    pub container: Container,
    pub codec_is_lossless: bool,
    pub source_provenance: SourceProvenance,
    pub provider_declared: Option<ProviderDeclaredQuality>,
    pub bit_depth: Option<u8>,
    pub sample_rate: Option<u32>,
    pub bitrate: Option<u64>,
    pub channels: Option<u8>,
    pub is_lossless: bool,
    pub is_hi_res: bool,
    pub is_atmos: bool,
}

pub struct ResolvedStream {
    pub provider: ProviderId,
    pub track_id: String,
    pub url: String, // redacted from Debug output
    pub manifest_type: ManifestType,
    pub rendition: AudioRendition,
    pub expires_at: Option<UnixTimestamp>,
    pub preview: bool,
    pub encrypted: bool,
    pub transcoded: bool,
    pub fallback: bool,
}
```

All public types must implement `Debug`, `Clone`, and `Serialize`/`Deserialize` when they
cross process boundaries. Exception: `ResolvedStream` uses a custom `Debug` that replaces
the signed URL with `[REDACTED]`. External models use validated deserializers (`try_from`)
so raw JSON cannot bypass invariants.

## 5. Provider trait

```rust
#[async_trait::async_trait]
pub trait AudioProvider: Send + Sync {
    fn id(&self) -> ProviderId;
    fn capabilities(&self) -> ProviderCapabilities;

    async fn health_check(&self) -> Result<ProviderHealth, ProviderError>;
    async fn search(&self, query: &TrackQuery) -> Result<Vec<TrackCandidate>, ProviderError>;
    async fn resolve(
        &self,
        track_id: &str,
        quality: Quality,
    ) -> Result<ResolvedStream, ProviderError>;
    async fn refresh_auth(&self) -> Result<(), ProviderError>;
}
```

`refresh_auth` may return `UnsupportedCapability` when the provider has no automatic
refresh. `resolve` on a provider with `full_playback = false` must return
`UnsupportedCapability`.

## 5.1 HTTP transport (M3.2)

One provider implementation is used with multiple transports:

```text
QobuzAuthManager / TidalAuthManager / QobuzProvider / TidalProvider
                    â”‚
                    â–¼
        somov-http::HttpTransport (portable contract)
                    â”‚
        â”Œâ”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”´â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”
        â–¼                       â–¼
somov-http-reqwest          CloudflareFetchTransport + PagesFetchTransport
(native, Vercel, Linux,     (wasm32 Worker M3.5; Pages M3.6
 Windows, Docker)            through JS Fetch host)
```

Main contract:

```rust
pub trait HttpTransport {
    fn execute(
        &self,
        request: HttpRequest,
    ) -> HttpFuture<'_, Result<HttpResponse, HttpTransportError>>;
}

pub struct HttpRequest {
    pub method: HttpMethod,          // GET / POST
    pub url: Url,
    pub headers: HeaderMap,
    pub query: Vec<(String, QueryValue)>, // Plain or Sensitive
    pub body: Option<HttpBody>,      // Plain or SensitiveBody
    pub timeout: Duration,
    pub max_response_body_bytes: usize,
    pub error_body_prefix_bytes: usize,
}

pub struct HttpResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub truncated: bool,
}
```

Rules:

- `somov-http` does not depend on Reqwest or a host runtime; only on `http`, `url`,
  `thiserror`, and `std`. This crate passes `wasm32-unknown-unknown`.
- On native, the trait uses `Send + Sync` and `Send` futures so it is safe for the Tokio
  multi-thread runtime. On wasm32, the `Send` bound is removed so future Fetch adapters
  can use single-threaded futures.
- Managers/providers receive `Arc<dyn HttpTransport>` through explicit constructors.
  There is no global HTTP client or hidden runtime detection.
- `somov-http-reqwest` is the only crate that imports Reqwest. The implementation uses
  TLS verification, `redirect::Policy::none()`, per-request timeouts, connection
  pooling, and bounded body reads.
- A successful response that exceeds the limit becomes `ResponseTooLarge`. A non-success
  response stores a bounded prefix and sets `truncated = true`; there is no silent
  truncation.
- Transport errors contain no tokens, headers, URL queries, or bodies. Request and
  response `Debug` output also redacts sensitive values.
- Sensitive request bodies use `SensitiveBody` (zeroize-on-drop). `HttpBody` distinguishes
  plain and sensitive bodies; the reqwest adapter transfers ownership without `.to_vec()`.
  Buffers that have entered Reqwest/hyper are not guaranteed to be zeroized by SoMov.
- Sensitive queries use `QueryValue::Sensitive` (zeroize-on-drop); sensitive headers use
  `try_sensitive_header` or `try_sensitive_bearer_auth` and set
  `HeaderValue::set_sensitive(true)`, so `HeaderValue`/`HeaderMap` `Debug` shows
  `Sensitive`. `http::HeaderValue` and `Url` keep copies that SoMov cannot zeroize.
- `ReqwestTransport::client()` is not exposed; providers/auth use only the trait.
- `Retry-After` is parsed once in `HttpResponse` (default 5 seconds, clamped to 1–60
  seconds) so Qobuz, Tidal, and auth share the same policy.

## 5.2 Clock (M3.3)

```rust
pub trait Clock {
    fn now(&self) -> Result<UnixTimestamp, ClockError>;
}

pub type SharedClock = Arc<dyn Clock>;
```

- `Clock`, `ClockError`, and `ManualClock` live in `somov-core`; there is no new crate.
  Native uses `Send + Sync` and `Arc<dyn Clock>`; wasm32 does not impose a thread bound.
- `SystemClock` in `somov-server` uses `SystemTime`/`UNIX_EPOCH` with checked conversion.
  Vercel Rust Functions use the same `SystemClock` through `AppState`.
- `WorkerClock` in `somov-runtime-cloudflare` uses `worker::Date` and converts
  milliseconds to seconds; it is available to subsequent Fetch adapters.
- `ManualClock` is deterministic for tests: fixed, advance, set, move backward, and
  failure.
- `QobuzAuthManager`, `TidalAuthManager`, and `QobuzProvider` receive `SharedClock`
  through constructors. The Tidal provider has no wall-clock reads; token/refresh
  decisions use the clock in `TidalAuthManager`.
- `UnixTimestamp` represents time only; `UnixTimestamp::now()` was removed.
- `ClockError` maps to `ProviderError::Unavailable` with a static detail. There is no
  `SystemTime` fallback or fabricated timestamp.
- `Instant`, rate-limit refill, latency, timeout, and backoff still use monotonic time;
  they are not mixed with wall clock.
- Token storage `temp_path_for` still uses `SystemTime` only for native temporary
  filenames, not as business time.

## 5.3 Token storage (M3.4)

```rust
pub trait TokenStore {
    fn load<'a>(&'a self, key: &'a TokenKey)
        -> StorageFuture<'a, Result<Option<StoredRecord>, StorageError>>;
    fn save<'a>(&'a self, key: &'a TokenKey, payload: Zeroizing<Vec<u8>>,
        condition: WriteCondition)
        -> StorageFuture<'a, Result<RecordRevision, StorageError>>;
    fn delete<'a>(&'a self, key: &'a TokenKey, condition: DeleteCondition)
        -> StorageFuture<'a, Result<(), StorageError>>;
}
```

- `somov-storage` is a portable crate: validated keys (provider/application/account/
  purpose), record revision + CAS, memory store, and `EncryptedTokenStore`.
- `TokenKey` uses canonical length-prefixed bytes for hashing/filenames and AAD.
- `WriteCondition` supports `InsertOnly`, `ReplaceIfRevision`, and `Unconditional`;
  revision prevents stale overwrites on backends that honor CAS.
- `EncryptedTokenStore` uses XChaCha20-Poly1305, a random 24-byte nonce, a versioned
  envelope with algorithm/key id, and AAD binding the key scope + envelope/record
  version + revision hint. Records cannot be moved between providers/applications/
  accounts.
- Native `TokenStore` uses `Send + Sync`; wasm32 does not force a thread bound.
- `MemoryTokenStore` is for tests/ephemeral use only and is never silently selected for
  production.
- `somov-storage-native::FileTokenStore` is the only filesystem adapter: SHA-256
  filename from the key, `0600` files on Unix, atomic rename, Windows backup/rollback,
  and a process-local CAS lock. Cross-process CAS is not claimed.
- `key_provider_from_env` reads `SOMOV_TOKEN_ENCRYPTION_KEY` (base64 32 bytes), key id,
  and previous keys. Old keys remain available for decryption/rotation.
- `EncryptedTokenStore::rotate_record` decrypts with the old key and rewrites with the
  active key using CAS.
- Legacy plaintext is imported only through `new_with_legacy` with explicit bytes from
  the server; the original file is not overwritten.
  `SOMOV_ALLOW_LEGACY_PLAINTEXT_TOKEN_IMPORT=false` is the fail-closed default.
- `somov-auth` stores typed payloads (Qobuz `StoredToken`, Tidal `TidalTokenRecord`) and
  performs no filesystem I/O.

## 5.4 Cloudflare Worker runtime (M3.5)

```text
Worker fetch
  â”œâ”€â”€ /health, /ready
  â”œâ”€â”€ API-key guard
  â””â”€â”€ somov-application::Application
          â”œâ”€â”€ Qobuz/Tidal providers
          â”œâ”€â”€ CloudflareFetchTransport (somov-http::HttpTransport)
          â”œâ”€â”€ WorkerClock
          â””â”€â”€ EncryptedTokenStore
                  â””â”€â”€ DurableObjectTokenStore
                          â””â”€â”€ TokenStoreObject (SQLite DO)
```

- `somov-application` contains the search/track/provider-status/error mapping used by
  the native server and the Worker; provider parsing stays in `somov-providers`.
- `CloudflareFetchTransport` uses Worker Fetch, does not follow redirects
  (`RequestRedirect::Manual`), applies timeouts through `AbortController`+`Delay`, and
  reads streaming bodies with a hard limit. There is no Reqwest/Tokio/net in the Worker.
- `TokenStoreObject` uses a SQLite DO (`token_records`, `refresh_leases`) with a SHA-256
  `scope_hash` of the `TokenKey`; the object ID is the scope hash. CAS uses a single SQL
  statement for InsertOnly/Replace/Delete.
- `EncryptedTokenStore` always sits outside the DO; the DO receives only ciphertext
  envelopes.
- `WorkerEncryptionKeyProvider` reads Secret bindings; `WorkerNonceSource` uses Web
  Crypto/getrandom-js.
- Refresh coordination happens at the application boundary with an atomic per-TokenKey
  lease in the DO; the local auth `refresh_lock` remains. The lease TTL is 60 seconds; a
  loser does one reload and then `Unavailable`, with no infinite polling or 500 ms wait.
  This one-reload contract is final for M3.7. Auth `reload()` fetches the token stored
  by another invocation before deciding to refresh.
- Worker routes: `/health`, `/ready`, `/api/v1/providers`, `/api/v1/search`,
  `/api/v1/tracks/{provider}/{id}`. `/health` is public; catalogue requires
  `SOMOV_API_KEY` or `SOMOV_ALLOW_ANONYMOUS=true`.
- The local Wrangler runtime has been verified for health/ready/providers/search/track,
  API key, DO schema, encrypted token persistence, and restart. Production deployment
  has not been performed.

## 5.5 Cloudflare Pages runtime (M3.6)

```text
Pages Functions (JS)
  â”œâ”€â”€ static assets
  â”œâ”€â”€ /health, /ready, /api/v1/*
  â”œâ”€â”€ WASM loader + request/response bridge
  â”œâ”€â”€ env/secret allowlist
  â”œâ”€â”€ Fetch host + Date.now host
  â””â”€â”€ external DO host call
          â”‚
          â””â”€â”€ Rust WASM: somov-runtime-cloudflare-pages
                  â”œâ”€â”€ somov-application
                  â”œâ”€â”€ somov-auth / somov-providers
                  â”œâ”€â”€ PagesFetchTransport
                  â”œâ”€â”€ PagesClock
                  â””â”€â”€ EncryptedTokenStore<PagesTokenStore>
                          â””â”€â”€ M3.5 TokenStoreObject via binding
```

- Pages has its own crate and Functions bridge; Worker source is not reused as a
  reverse proxy. Provider/auth/application logic remains shared Rust.
- WASM ABI: `abi_version()` and async
  `handle_request(request_json, body, env_json, host)` returning a JSON response
  envelope. Request body is capped at 256 KiB; provider transport keeps its M3.2 limits.
- `PagesFetchTransport` implements `somov-http::HttpTransport` via the JS host
  (`fetch`, manual redirect, timeout/abort, streaming body caps). No Reqwest or Tokio
  network runtime is linked.
- `PagesClock` uses `Date.now()` through the host, converts ms to Unix seconds, and
  rejects pre-epoch/non-integer/overflow values.
- `PagesTokenStore` and `PagesRefreshCoordinator` speak the shared
  `somov-cloudflare-protocol` to the external M3.5 Durable Object; no storage logic is
  duplicated and only ciphertext envelopes reach the DO.
- Pages Functions cannot define Durable Objects. The Pages project binds
  `TOKEN_STORE=TokenStoreObject` from the existing `somov` Worker using `script_name`.
- `/health` is public; catalogue routes use the same API key/Bearer/constant-time and
  anonymous-opt-in contract as Worker/native. No playback route exists.
- Verified locally through Wrangler Pages HTTP runtime, external DO, mock Qobuz/TIDAL,
  Pages restart, scope isolation, encrypted persistence, and Worker regression.
  Deployment/production are not claimed.

## 5.6 Vercel PostgreSQL runtime (M3.7)

```text
Vercel Rust Function
  â”œâ”€â”€ thin /api/{health,ready,providers,search,track}
  â”œâ”€â”€ WarmState per Function instance (not durable/global)
  â””â”€â”€ somov-application::Application
          â”œâ”€â”€ native Reqwest transport + SystemClock
          â”œâ”€â”€ EncryptedTokenStore
          â”‚       â””â”€â”€ PostgresTokenStore (transactional CAS)
          â””â”€â”€ PostgresRefreshCoordinator
```

- Vercel state is built from environment secrets: PostgreSQL URL, encryption key, provider
  credentials, API key. No native filesystem and no native `AppState::from_env`.
- `PostgresTokenStore` implements the portable `TokenStore` with pooled connections,
  migrations, `INSERT ... ON CONFLICT DO NOTHING`, conditional `UPDATE ... WHERE revision`,
  and conditional delete. Payloads are encrypted envelopes only.
- Migration check, DDL, and version insert execute in one transaction under
  `pg_advisory_xact_lock('SOMOVMIG')`; concurrent cold starts serialize within a
  transaction-local 5 s `lock_timeout`, and a failed/timed-out migration rolls back
  its tables and version row (ADR 0023, amended by M3.7).
- `PostgresRefreshCoordinator` uses a `refresh_leases` row and database `now()` for
  atomic lease acquisition/expiry; auth managers use it for both proactive and 401
  force-refresh paths. The shared 60 s TTL exceeds the 15 s auth request timeout; a
  losing invocation does one reload then returns `Unavailable`.
- `PostgresOAuthStateStore` implements hashed-state, single-use, expiring, scoped OAuth
  transaction storage. It is available from `PostgresBackend` but is intentionally not
  injected into Vercel `AppState`; no provider OAuth flow is enabled.
- `somov-auth` refresh now accepts an optional distributed coordinator. Native passes
  none (local lock only); Worker/Vercel inject their backend coordinator.
- `/api/health` public; catalogue routes require `SOMOV_API_KEY` or explicit anonymous
  opt-in. Native/Vercel responses use the shared application contract.
- Local Vercel CLI runtime was blocked by Windows symlink EPERM in the Vercel builder
  cache; source compilation, PostgreSQL integration, state/search/track/cold-start tests
  passed. Production deployment is not claimed.
- Roadmap note: this Vercel work was historically named M3.6/M3.6.1 before the official
  roadmap correction. It is retained as available pre-work for M3.7; the official M3.6
  is Cloudflare Pages. See `docs/ROADMAP.md`.

## 5.7 BitChord protocol and host runtime (M5)

```text
BitChord host (JWT + device proof)
        │
        ├── /manifest.json (public)
        ├── /search       (optional BitChord auth)
        └── /stream/{provider}:{id} (optional BitChord auth)
                │
                └── somov-server
                      ├── BitChord manifest/search/stream DTOs (somov-protocols)
                      ├── metadata-by-ID → M4 rank → ResolveTarget
                      └── Application::resolver_search/resolver_resolve
                                └── M4 matching/resolver/cache
```

- Provider IDs in BitChord rows are `<provider>:<track-id>`; stream lookup parses
  provider and id strictly.
- Metadata-by-ID calls the provider trait, echoes/validates provider/id, builds a
  bounded `TrackQuery`, and runs the existing M4 ranking. Only `Matched` becomes a
  `ResolveTarget`; no synthetic confidence or fabricated match exists.
- `/stream` uses the existing resolver and returns actual `ResolvedStream`/
  `QualityResult` values, including `none|dash|hls`, codec/container, expiry, and
  actual lossless/hi-res flags. Preview, encrypted/DRM, expired, non-HTTPS, and
  unsupported Atmos results are rejected. No audio proxy/transcode is added.
- BitChord host auth is separate from provider account auth and API key. It uses EdDSA
  Ed25519 JWT, EC P-256 device proof, normalized host binding, and a bounded cached
  JWKS (`{issuer}/.well-known/jwks.json`, 1h TTL, 5m unknown-kid refresh throttle).
- `/manifest.json` is public and reflects actual `bitchordAuth`; `/search` and
  `/stream` enforce auth only when configured. Existing `/api/v1/*` remains
  API-key-protected and independent.
- M5 hosts BitChord only in native `somov-server`. Worker/Pages/Vercel do not expose
  BitChord routes in M5; their existing shared API stays regression-tested.
- Tidal metadata/search remains available but full playback remains hard-disabled;
  Tidal cannot become a playback fallback.
- M6 Mochy and M7 persistent/single-flight cache are deferred.
## 5.8 Mochy and persistent cache (M6/M7)

```text
/mochy/manifest.json        Mochy manifest (opt-in, no host auth)
/mochy/search               M4 resolver search, strict Mochy quality, 10 rows
/mochy/stream/{provider:id} M4 resolver + actual stream mapping
        │
        └── AppState
             ├── optional ProviderCache (file/memory)
             │     ├── raw provider search rows (re-matched on every hit)
             │     └── validated metadata
             └── in-memory StreamCache only (signed URLs never persisted)
```

- Mochy is served under `/mochy` because its manifest schema conflicts with accepted
  BitChord root `/manifest.json`. Relative Mochy paths remain documented endpoints.
- Mochy is disabled by default; it has no BitChord JWT/proof and does not use the API
  key. Operators control public exposure.
- Mochy strict quality is separate from BitChord legacy hires→Best. Stream response
  uses actual provider quality/codec/rate/depth and rejects preview/encrypted/expired/
  non-HTTPS/transcoded streams. Tidal playback veto remains.
- M7 adds a portable `CacheBackend`, native atomic file backend, memory backend,
  versioned TTL records, deterministic SHA-256 keys, and per-key `SingleFlight`.
- Search cache stores only provider rows; matching is re-run. Metadata cache enforces
  provider/id echo. Stream URLs are memory-only and expiry-checked.
- File cache is local single-owner; shared PostgreSQL/Redis cache and multi-process
  file locking are deferred. Cache is off by default.
- Existing BitChord/API routes and serverless adapters remain unchanged.
## 5.9 M8 client/provider boundaries

- BitChord and Mochy remain the only supported client adapters; their namespaces,
  authentication isolation, and contracts are unchanged.
- MetroList/SimpMusic/InnerTune/RiMusic pinned trees expose hardcoded YouTube/InnerTube/
  NewPipe internals, not a generic external source/addon contract. They remain
  `NOT_SUPPORTED`; no speculative adapter was added.
- Provider adapters remain behind `AudioProvider`/`Application`; client protocols never
  implement matching/provider logic.
- Qobuz adds ISRC-aware search text only; experimental opt-in, authorized playback,
  preview/expiry/quality gates stay. Album/playlist/artist/recommendations are deferred.
- Tidal remains catalog-only; full playback veto is compile-time and regression-tested
  for all qualities/configs. No external HiFi/mirror playback exists.
- M7 cache/identity guarantees remain: provider rows/metadata only, matching re-run,
  signed URLs memory-only, no secrets.

## 6. Capability model

```rust
pub struct ProviderCapabilities {
    pub search: CapabilityStatus,
    pub full_playback: CapabilityStatus,
    pub lossless: CapabilityStatus,
    pub hi_res: CapabilityStatus,
    pub dash: CapabilityStatus,
    pub atmos: CapabilityStatus,
}

pub enum CapabilityStatus { Supported, Experimental, Disabled, Unavailable }

impl CapabilityStatus {
    pub fn is_usable(self, allow_experimental: bool) -> bool { ... }
}
```

`Supported` can be used when the provider is enabled. `Experimental` can be used only
when the provider is configured with `allow_experimental = true`. `Disabled` and
`Unavailable` can never be used, even with opt-in. Tidal has a **hard compliance veto**
based on `ProviderId::Tidal`: `full_playback` remains denied even if the matrix is
changed to `Supported`/`Experimental` or opt-in is enabled. `lossless`/`hi_res`
metadata does not grant playback access.

```toml
[providers.qobuz]
enabled = true
priority = 1
allow_experimental = false

[providers.tidal]
enabled = true
priority = 2
allow_experimental = false
```

M2 implements `AudioProvider` and `QobuzProvider`; Qobuz remains `Experimental` and is
tested only with a mock server. M3 adds `TidalProvider` (Client Credentials, official
v2 catalogue) with playback hard-disabled; see ADR 0013.

Initial status:

| Provider | search | full_playback | lossless | hi_res | dash | atmos |
|---|---|---|---|---|---|---|
| Qobuz | Experimental | Experimental | Experimental | Experimental | Disabled | Disabled |
| Tidal | Experimental | Disabled | Disabled | Disabled | Disabled | Disabled |

Status is raised only after real testing with a valid account and a compliance review.

## 7. Request flow

### 7.1 Search

```text
protocol adapter -> resolver.search_tracks(SearchRequest)
  -> normalize query (somov-matching)
  -> optional provider-row cache lookup (no cached decision)
  -> provider.search in caller order (Qobuz primary, Tidal merge)
  -> validate + merge/dedupe candidates
  -> rank_candidates_ordered (ISRC/metadata/fuzzy, grouping, ambiguity)
  -> SearchReport { ranked, decision, failures }
```

M4 exposes the library facade only; existing `/api/v1/search` remains unchanged.
Search labels are catalogue hints, never verified stream quality.

### 7.2 Resolve

```text
caller -> resolver.resolve_track(ResolveRequest)
  -> ResolveTarget carries TrackMatch + original TrackQuery
  -> optional stream cache lookup (expiry-aware)
  -> provider.resolve(track_id, requested quality)
  -> validate identity/track id/model/delivery (sample, encrypted, expiry, transcode)
  -> classify actual quality -> QualityResult
  -> failover only for the same recording when the error allows it
  -> ResolvedStream + QualityResult (fallback flag on secondary provider)
```

M4 does not add a metadata-by-ID method to `AudioProvider`; a stream-only host
request needs an M5 integration decision. Auth/entitlement/geo errors never
fail over, and Tidal full playback remains vetoed.

### 7.3 Rendition validation order

1. The URL exists and uses the `https` scheme (or `http` only for an explicit local host).
2. `preview`/`sample` is not true; the URL contains no known sample marker.
3. `encrypted` is not true; DRM is not supported.
4. The codec/container is recognized or declared `unknown`.
5. Bit depth/sample rate are consistent with the label that will be sent.
6. `expires_at` has not passed; if absent, the cache TTL is conservative.

## 8. Error model

```rust
pub enum ProviderError {
    UnsupportedCapability { capability: &'static str },
    NotFound { provider: ProviderId, detail: String },
    AuthRequired { provider: ProviderId },
    AuthExpired { provider: ProviderId },
    EntitlementRequired { provider: ProviderId },
    RateLimited { provider: ProviderId, retry_after: Duration },
    Unavailable { provider: ProviderId, detail: String },
    InvalidResponse { provider: ProviderId, detail: String },
    PreviewOnly { provider: ProviderId },
    GeoRestricted { provider: ProviderId },
}
```

Rules:

- `NotFound`/`PreviewOnly`/`Unavailable`/`RateLimited` may trigger failover.
- `EntitlementRequired` must not trigger account rotation or bypass.
- `AuthExpired` may trigger one refresh; if that fails → `AuthRequired`.
- All errors returned to the host must be sanitized (no tokens/URLs).

## 9. Concurrency and reliability

- Tokio multi-thread runtime.
- One `Semaphore` per provider to bound in-flight requests.
- One `TokenBucket` per provider for rate limiting + honoring 429/`Retry-After`.
- `RwLock`/`Mutex` for token refresh; the refresh lock prevents concurrent refreshes.
- Single-flight per cache key prevents duplicate identical requests.
- Per-request timeouts are enforced by `HttpTransport`; there are no unlimited retries.
- Wall-clock reads use the injected `Clock`; clock failure becomes `Unavailable` and
  does not trigger a refresh loop.
- Backoff, timeout, latency, and rate-limit refill still use monotonic `Instant`; wall
  clock and monotonic time are not mixed.
- Exponential backoff with jitter and a bounded maximum.
- Response bodies are always bounded; error bodies are only a prefix for classification.
- Graceful shutdown; pending token writes are completed.
- Periodic health checks and per-provider status; auth failures must not crash the
  process.

## 10. Cache

| Cache | Key | Initial TTL | M4 status |
|---|---|---|---|
| Search | provider + canonical query + limit + quality | call config | In-memory; stores provider rows only, matching is re-run on every hit |
| Track metadata | provider + track id | call config | In-memory contract exists; not wired into host routes |
| Stream URL | provider + track + requested quality | min(expiry, config) | In-memory; expired URLs are never returned |
| DASH manifest | hash + expiry | not in M4 | Deferred with M7 |

M4 cache is bounded and in-memory only. There is no single-flight and no
persistent/shared cache. The cache must not store credentials. Signed URLs must not be
logged. Cached search rows are re-matched, so a threshold or policy change takes effect
immediately.

## 11. Deployment

- A single `somov-server` binary (after M1+) + TOML config + secret store.
- HTTPS is required for BitChord addon auth and for public deployments.
- Direct CDN egress: the server calls only provider APIs, not the audio CDN.
- Reverse proxy is optional; `X-Forwarded-For` is trusted only when configured.
- Observability: structured tracing, health metrics, no PII/tokens.

## 12. Milestone-to-crate mapping

| Milestone | Primary crate |
|---|---|
| M1 | `somov-core` |
| M2 | `somov-auth`, `somov-providers` (Qobuz) |
| M3 | `somov-auth`, `somov-providers` (Tidal) |
| M3.2 | `somov-http`, `somov-http-reqwest` (portable transport) |
| M3.3 | Clock in `somov-core`, `SystemClock`, `WorkerClock` |
| M3.4 | `somov-storage`, `somov-storage-native`, encrypted token persistence |
| M3.5 | Worker Fetch, SQLite Durable Object storage, shared application layer |
| M3.6 | Cloudflare Pages Functions, Pages WASM ABI, Fetch/clock host bridge, external DO |
| M3.6.1 | Historical PostgreSQL/Vercel hardening; available pre-work for M3.7 |
| M3.7 | Vercel durable storage + catalogue expansion |
| M3.8 | Docker/Linux verification |
| M3.9 | Full M3 acceptance |
| M4 | `somov-matching`, `somov-resolver`, `somov-cache` (implemented locally; host integration in M5) |
| M5 | `somov-protocols` (BitChord), `somov-server` |
| M6 | `somov-protocols` (Mochy) |
| M7 | `somov-server`, `somov-cache`, CI |


