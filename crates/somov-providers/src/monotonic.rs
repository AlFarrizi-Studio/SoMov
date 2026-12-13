//! Monotonic-ish millisecond clock for rate limiting and latency.
//!
//! Native uses `Instant`. `wasm32-unknown-unknown` has no `std::time::Instant`,
//! so Worker builds use `performance.now()` (falling back to `Date.now()`).

#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

#[cfg(not(target_arch = "wasm32"))]
static START: OnceLock<Instant> = OnceLock::new();

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn now_millis() -> f64 {
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1_000.0
}

#[cfg(target_arch = "wasm32")]
use js_sys::wasm_bindgen::JsCast;

#[cfg(target_arch = "wasm32")]
pub(crate) fn now_millis() -> f64 {
    fn call_now(target: &js_sys::Object) -> Option<f64> {
        js_sys::Reflect::get(target, &"now".into())
            .ok()
            .and_then(|value| value.dyn_into::<js_sys::Function>().ok())
            .and_then(|function| function.call0(target).ok())
            .and_then(|value| value.as_f64())
    }

    js_sys::Reflect::get(&js_sys::global(), &"performance".into())
        .ok()
        .and_then(|performance| performance.dyn_into::<js_sys::Object>().ok())
        .and_then(|performance| call_now(&performance))
        .unwrap_or_else(js_sys::Date::now)
}
