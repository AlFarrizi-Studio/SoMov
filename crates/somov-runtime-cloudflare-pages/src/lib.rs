//! Cloudflare Pages WASM runtime for SoMov.
//!
//! The Pages Functions bridge owns request/response conversion, WASM loading,
//! environment bindings, Fetch, and Durable Object transport. This crate owns
//! the HTTP contract, provider orchestration, authentication, and storage
//! semantics.

#![cfg_attr(target_arch = "wasm32", allow(missing_docs))]

#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod fetch_transport;
#[cfg(target_arch = "wasm32")]
mod host;
#[cfg(target_arch = "wasm32")]
mod nonce;
#[cfg(target_arch = "wasm32")]
mod secrets;
#[cfg(target_arch = "wasm32")]
mod token_store;

pub mod clock;
pub mod env;

/// Stable Pages WASM ABI version.
pub const ABI_VERSION: u32 = 1;

/// Handles one HTTP request from the Pages Functions bridge.
///
/// The bridge passes request metadata as JSON, the raw body separately, the
/// allowlisted environment bindings as JSON, and a host object with Fetch,
/// Durable Object, and clock functions. The function returns a JSON response
/// envelope and never exposes bindings or secrets.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
pub async fn handle_request(
    request_json: String,
    body: Vec<u8>,
    env_json: String,
    host: wasm_bindgen::JsValue,
) -> String {
    app::handle(&request_json, &body, &env_json, host)
        .await
        .to_json()
}

/// Returns the ABI version expected by the JavaScript bridge.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen]
#[must_use]
pub fn abi_version() -> u32 {
    ABI_VERSION
}
