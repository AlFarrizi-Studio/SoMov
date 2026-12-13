# ADR 0024 — Cloudflare Pages WASM Bridge and External Durable Object (M3.6)

- Status: Accepted (M3.6)
- Date: 2026-12-12
- Related: ADR 0014, 0017, 0021, 0022

## Context

M3.5 provides the Worker Fetch transport, portable clock/storage, and a SQLite
`TokenStoreObject` in a Durable Object. The official M3.6 target is Cloudflare Pages,
not Vercel; the earlier Vercel PostgreSQL work is retained as M3.7 pre-work.

Pages Functions cannot define their own Durable Object class. Pages also does not run
the `worker` crate handler directly; a JavaScript bridge and a WASM module that Pages
Functions can load are required. The goal remains the same song source API, not a proxy
to the Worker or a provider implementation in TypeScript.

## Decision

- Add the `somov-runtime-cloudflare-pages` crate as a separate runtime adapter.
- Build as `wasm32-unknown-unknown` + wasm-bindgen `web` target. Pages Functions
  import `.wasm` as a `WebAssembly.Module` and call
  `init({ module_or_path: wasmModule })`.
- Expose a minimal ABI:
  `abi_version()` and async `handle_request(request_json, body, env_json, host)`.
  The response is a JSON envelope `{status, headers, body}`.
- The JavaScript bridge only handles:
  request/response conversion, WASM loading, allowlisted environment forwarding,
  Fetch, `Date.now()`, and Durable Object stub calls.
- Rust holds all provider/auth/application/quality/error logic. There is no
  parser/provider duplication in TypeScript.
- Fetch is executed by the JS host; Rust `PagesFetchTransport` validates URL/method/limit
  and normalizes timeout, network, redirect, oversized body, and error prefixes.
- Clock uses the host `Date.now()`; Rust converts ms to Unix seconds and validates
  epoch/overflow.
- Token/refresh storage uses the M3.5 `TokenStoreObject` through the external binding
  `TOKEN_STORE` (`class_name = "TokenStoreObject"`, `script_name = "somov"`). There is
  no second storage backend.
- The DO protocol is moved to the internal `somov-cloudflare-protocol` crate so Worker
  and Pages use the same DTOs/bounds.
- Pages secrets are restricted by the bridge allowlist and sent to WASM per request only;
  they do not enter static assets, responses, WASM constants, or logs.
- Tidal full playback remains hard-disabled; there is no playback route.

## Consequences

- Positive: Pages runs the same Rust as Worker/native, not a proxy.
- Positive: storage remains a single implementation (M3.5 DO), with ciphertext-only payloads.
- Positive: Pages can be tested locally with two Wrangler configs and a mock provider.
- Positive: the ABI is small and stable; the host bridge can be tested separately.
- Negative: Pages requires an external Worker DO deployment and the `script_name` binding.
- Negative: wasm-bindgen glue and the generated `.wasm` must be built; `.d.ts` must be
  deleted because the Functions bundler treats it as JS input.
- Negative: the request body crosses the JS/WASM boundary and is limited to 256 KiB.
- Negative: the Pages local runtime requires Wrangler, a Worker build, Node, and Python
  for smoke SQLite inspection.
- Neutral: Pages Functions cannot define a DO; this is a platform limitation, not
  intentional duplication.

## Verification

- Pages WASM build and wasm-bindgen web glue.
- Node host tests for GET/POST, redirect, timeout, oversized/error body, network,
  invalid URL/method.
- Wrangler Pages local HTTP runtime with an external DO and mock Qobuz/TIDAL.
- API auth/Bearer/anonymous, search/track, unknown route, limits.
- TIDAL token survives a Pages restart without a second token request.
- Two Tidal scopes are stored in separate DO records; ciphertext payload; no plaintext;
  no leftover lease.
- Worker regression health/ready/auth/search/track.
