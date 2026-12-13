//! Cloudflare Workers adapter.
//!
//! The Worker uses the shared `somov-application` orchestration, a Fetch-backed
//! `HttpTransport`, WorkerClock, encrypted Secret-backed keys, Web Crypto nonce
//! generation, and a SQLite Durable Object token store. Native Axum/Reqwest and
//! filesystem code are not linked into this crate.
#![cfg_attr(target_arch = "wasm32", allow(missing_docs))]

use somov_core::{Clock, ClockError, UnixTimestamp};
use worker::{Context, Env, Request, Response, Result, event};

#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod durable;
#[cfg(target_arch = "wasm32")]
mod fetch_transport;
#[cfg(target_arch = "wasm32")]
mod nonce;
#[allow(dead_code, unused_imports)]
mod protocol {
    pub use somov_cloudflare_protocol::*;
}
#[cfg(target_arch = "wasm32")]
mod secrets;
#[cfg(target_arch = "wasm32")]
mod token_store;

/// Cloudflare Worker wall clock backed by the runtime `Date` API.
#[derive(Debug, Clone, Copy, Default)]
pub struct WorkerClock;

impl WorkerClock {
    /// Creates a Worker clock.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl Clock for WorkerClock {
    fn now(&self) -> std::result::Result<UnixTimestamp, ClockError> {
        millis_to_timestamp(worker::Date::now().as_millis())
    }
}

fn millis_to_timestamp(millis: u64) -> std::result::Result<UnixTimestamp, ClockError> {
    let seconds = millis / 1_000;
    if seconds == 0 {
        return Err(ClockError::BeforeUnixEpoch);
    }
    let seconds = i64::try_from(seconds).map_err(|_| ClockError::Overflow)?;
    UnixTimestamp::new(seconds).map_err(|_| ClockError::BeforeUnixEpoch)
}

/// SQLite Durable Object used by the encrypted token store.
#[cfg(target_arch = "wasm32")]
#[allow(missing_docs)]
#[worker::durable_object]
pub struct TokenStoreObject {
    state: worker::State,
    env: Env,
}

#[cfg(target_arch = "wasm32")]
#[allow(missing_docs)]
impl worker::DurableObject for TokenStoreObject {
    fn new(state: worker::State, env: Env) -> Self {
        Self { state, env }
    }

    async fn fetch(&self, request: Request) -> Result<Response> {
        let _ = &self.env;
        durable::handle(&self.state, request).await
    }
}

#[event(fetch)]
async fn fetch(request: Request, env: Env, ctx: Context) -> Result<Response> {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = ctx;
        app::handle(request, env).await
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (request, env, ctx);
        Response::error("SoMov Worker runtime is only available on wasm32", 500)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_millis_convert_to_unix_seconds() {
        let timestamp = millis_to_timestamp(1_700_000_000_123).expect("timestamp");
        assert_eq!(timestamp.get(), 1_700_000_000);
    }

    #[test]
    fn worker_epoch_and_subsecond_values_are_rejected() {
        assert_eq!(
            millis_to_timestamp(0).expect_err("epoch"),
            ClockError::BeforeUnixEpoch
        );
        assert_eq!(
            millis_to_timestamp(999).expect_err("subsecond"),
            ClockError::BeforeUnixEpoch
        );
    }

    #[test]
    fn worker_clock_is_constructible_without_native_time() {
        let _clock = WorkerClock::new();
    }
}
