# ADR 0028 — M7 Persistent Provider Cache and Single-Flight

- Status: Accepted (M7.0)
- Date: 2026-12-13
- Related: ADR 0025, ADR 0026, ADR 0027

## Context

M4 provides bounded in-memory provider-row search, metadata, and stream caches.
M7 needs optional persistence and single-flight without caching final matching
decisions, provider credentials, or expired signed URLs. The native/Docker host is the
primary M7 server; serverless runtimes must not be forced to use filesystem storage.

## Decision

### Portable contract

Add a small async cache boundary:

```rust
async fn get(&self, key: &CacheKey) -> Result<Option<Vec<u8>>, CacheError>;
async fn put(&self, key: CacheKey, value: Vec<u8>, expires_at: UnixTimestamp)
    -> Result<(), CacheError>;
async fn remove(&self, key: &CacheKey) -> Result<(), CacheError>;
```

- Keys are deterministic hashes of provider + canonical query/metadata id + namespace.
- Values are versioned records with provider identity, payload version, and expiry.
- Corruption/unsupported versions are misses, never panics.
- Entries are bounded by count and total bytes; eviction is deterministic (oldest
  expiry/insertion first). TTL and entry maximum are enforced.
- Cache errors degrade to a miss/provider call; they never bypass auth or mask errors.

### Backends

- **Memory**: portable fallback, explicitly ephemeral.
- **Native file**: `somov-cache-persistent` for native/Docker using atomic
  write-temp+rename, a process mutex, startup recovery, bounded entries/bytes, TTL, and
  no partial records. One local process owner; multi-process file locking is not claimed.
- **Shared multi-instance**: not implemented in M7; the existing PostgreSQL adapter is
  a documented future backend. Do not claim shared cache.
- **Serverless**: use memory or disable cache; never require the file backend in WASM.
- No Redis/new service.

### What is cached

- Search: raw provider `TrackCandidate` rows only, keyed by provider/canonical query.
  Every hit re-enters the current M4 ranking/matching; final decisions are never cached.
- Metadata: validated provider candidate keyed by provider + track id; provider/id echo
  validation still runs.
- Stream URLs: **not persisted to disk** because they are signed secrets. Reuse the
  existing in-memory expiry-aware stream cache only. This is an explicit safety
  limitation, not a durability claim.
- Never cache API keys, provider access/refresh tokens, JWTs, proofs, auth headers,
  private keys, user credentials, or final resolver decisions.

### Single-flight

Per-key coordination only:

```text
leader creates one in-flight entry
followers await the leader's shared result
different keys are independent
leader success/failure is shared
leader cancellation/panic removes the entry and wakes followers
followers may retry after a failed/aborted leader
entries are removed and waiter growth is bounded
no global mutex held across provider I/O
```

`SingleFlight<K, T>` uses a short std/tokio mutex map and per-key notification/result
state. It is generic over cloneable values/errors; cache/provider work happens outside
the map lock. Wall-clock expiry uses the injected Clock; wait timeouts use bounded
monotonic duration.

### Provider integration

Wrap each provider in a `CachedProvider` adapter implementing `AudioProvider`:
search rows and `get_metadata` use persistent/memory cache + single-flight; `resolve`
delegates to the provider and stream caching remains the existing in-memory resolver
cache. The wrapper preserves provider identity, capability/health, auth/entitlement/
geo errors, and playback vetoes.

### Configuration

- `SOMOV_CACHE_DIR` enables the native file backend (empty disables it).
- `SOMOV_CACHE_MEMORY=true` enables explicit ephemeral memory cache.
- `SOMOV_CACHE_TTL_SECONDS` default 300.
- `SOMOV_CACHE_MAX_ENTRIES` default 256, bounded maximum.
- `SOMOV_CACHE_MAX_BYTES` default 8 MiB, bounded maximum.
- Startup validation rejects invalid bounds/paths when cache is enabled.
- Cache-off remains valid and is the default.

### Runtime scope and compatibility

M7 integrates cached Application/resolver methods used by native Mochy/BitChord routes.
Existing uncached methods and M3–M6 behavior remain available and regression-tested.
No cache is required for correctness. M4 in-memory semantics remain for runtimes that
do not opt in.

## Consequences

- Search hits remain policy-current because matching re-runs.
- Signed URLs are never persisted; restart does not preserve stream URLs.
- File cache is local, not shared; Docker must use one writer or document that
  multi-process sharing is unsupported.
- Single-flight prevents duplicate provider work but does not wrap provider auth calls.
- Serverless runtimes remain memory-only/off.

## Verification

Tests cover key determinism, versioned serialization, TTL, eviction, bounds, corrupt
records, schema mismatch, restart recovery, permission failure, concurrent readers/
writers, leader success/failure/cancel/panic, follower cancel, high contention, cache
population, cleanup, and expired stream non-delivery. File backend tests use disposable
temporary directories.

## Amendment after independent M6/M7 review (2026-12-13)

The reviewer identified two boundaries that are now explicit rather than implicit:

### Cache authorization boundary (accepted limitation)

- Search/metadata cache hits may serve previously authorized provider catalogue rows
  within the configured TTL without repeating the provider auth/geo check. Cached rows
  are **not** playback authorization and never contain signed URLs.
- Every stream resolution delegates to the provider resolve path, which re-checks
  provider auth, entitlement, geo, preview, expiry, Tidal veto, and delivery rules.
- Cache failure/hit cannot bypass playback authorization. Operators requiring per-search
  auth freshness may use a short TTL or disable cache.
- Metadata-by-ID now uses CachedProvider for streams as well as resolver search.
- Corrupt cached payloads are removed before provider fallback; one duplicate provider
  call is possible for a corrupt record, but it is not retained.

### Single-flight wait bound (accepted limitation)

- The in-flight map is bounded by distinct keys. Individual waiter counts are not
  separately capped; a follower waits until the leader completes or aborts.
- Provider operations have bounded HTTP timeouts/retries, and cache backend operations
  are local/bounded, so leader completion is bounded in the deployed server. There is
  no separate wall-clock follower timer.
- Leader cancellation/panic/timeout wakes followers and removes the entry. Tests cover
  those paths, capacity, cleanup, and retry.
- A future revision may add a configurable follower wait timeout if a host introduces
  an unbounded provider operation.

### Other review fixes

- Application track IDs now accept ~ consistently with the shared protocol parser.
- Mochy stream enforces atmos=1 (Atmos required) and atmos=0 (Atmos rejected), while
  auto reports only actual rendition evidence.
- Server uses the in-memory stream cache even when persistent provider cache is off.

