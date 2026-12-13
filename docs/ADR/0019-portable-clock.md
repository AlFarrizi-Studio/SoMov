# ADR 0019 — Portable Clock Abstraction (M3.3)

- Status: Accepted (M3.3)
- Date: 2026-12-11

## Context

`UnixTimestamp::now()` in `somov-core` read `SystemTime` directly. Qobuz/Tidal auth and
providers also called it for token expiry, refresh, request signing, and stream expiry.
As a result:

- shared business logic decided how the runtime obtains time;
- tests depended on the machine clock;
- Worker/Pages could not use the same path without native assumptions;
- clock failures could turn into fake timestamps (`1`) or refresh loops.

## Decision

### Contract

`somov-core` provides:

```rust
pub trait Clock {
    fn now(&self) -> Result<UnixTimestamp, ClockError>;
}

pub type SharedClock = Arc<dyn Clock>;

pub enum ClockError {
    BeforeUnixEpoch,
    Overflow,
    Unavailable,
}
```

- The native trait uses `Send + Sync`; wasm32 does not impose thread bounds.
- A deterministic `ManualClock` is provided in core: fixed, advance, set, move backward,
  and failure.
- `UnixTimestamp::now()` is removed. `UnixTimestamp` only represents seconds and
  retains integer serialization, validation, `checked_add_secs()`, and
  `is_expired_at()`.

### Runtime implementations

- `somov-server::SystemClock` uses `SystemTime`/`UNIX_EPOCH`, checked conversion,
  pre-epoch/overflow errors, and is thread-safe.
- Vercel Rust Functions use the same `SystemClock` through `AppState`.
- `somov-runtime-cloudflare::WorkerClock` uses `worker::Date` and converts milliseconds
  to seconds with checked conversion.
- Cloudflare Pages has no adapter yet; its clock bridge is documented as future work.

### Injection

- `QobuzAuthManager::new(config, storage, transport, clock)`
- `TidalAuthManager::new(config, store, transport, clock)`
- `QobuzProvider::new(auth, config, transport, clock)`

Auth methods use the internal clock and no longer accept `now`:
`authentication_state`, `account_status`, `needs_refresh`, `valid_token`,
`ensure_token`, `refresh`, `force_refresh`.

The Qobuz provider uses the clock for `request_ts`, `received_at`, fallback expiry, and
`ensure_deliverable`. The Tidal provider has no wall-clock read; token/refresh decisions
use the clock in `TidalAuthManager`.

### Error mapping

`ClockError` becomes `ProviderError::Unavailable` with a static detail:

- pre-epoch/overflow → "system clock returned an invalid time";
- unavailable → "system clock is unavailable".

There is no fallback or fabricated timestamp. A clock error does not change token state
and does not trigger a refresh loop.

### Monotonic time

`Instant`, Tokio sleep, rate-limit refill, latency, timeout, and backoff still use
monotonic time. Wall clock and monotonic time are not mixed.

### Token storage

`temp_path_for` still uses `SystemTime` only for the native temporary filename. This is
not business time and is not injected.

## Consequences

- Positive: deterministic expiry/auth tests; shared auth/providers do not read the clock.
- Positive: different runtimes use the same contract.
- Positive: clock failure appears as `Unavailable`, not fake state.
- Negative: auth/provider constructors changed (internal workspace).
- Negative: Workers/Pages still have no Fetch/Pages adapter; `WorkerClock` is
  compile-verified and pure conversion tested, not runtime-deployed.
- Neutral: Qobuz/Tidal wire formats, quality, provenance, and the playback veto are
  unchanged.
