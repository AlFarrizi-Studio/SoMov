#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
crate="$root/crates/somov-runtime-cloudflare-pages"
out="$crate/functions/_lib/generated"

cargo build --manifest-path "$root/Cargo.toml" \
  -p somov-runtime-cloudflare-pages \
  --target wasm32-unknown-unknown \
  --release

rm -rf "$out"
mkdir -p "$out"
wasm-bindgen \
  --target web \
  --out-dir "$out" \
  --out-name somov_pages \
  "$root/target/wasm32-unknown-unknown/release/somov_runtime_cloudflare_pages.wasm"

rm -f "$out"/*.d.ts
