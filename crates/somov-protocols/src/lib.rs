//! Host protocol adapters.
//!
//! `bitchord`: GET /manifest.json, /search, /stream/{id} plus the BitChord
//! addon-auth verifier (JWT + device proof).
//!
//! `mochy`: web-module manifest, /search, /stream/{id}, optional /lyrics and
//! /metadata.
//!
//! Both adapters call the same resolver; no provider logic lives here.
//!
//! M0: skeleton only. Implementation starts in M5 and M6.

pub mod bitchord;
#[cfg(not(target_arch = "wasm32"))]
pub mod bitchord_auth;
pub mod mochy;
