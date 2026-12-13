$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$crate = Join-Path $root "crates\somov-runtime-cloudflare-pages"
$out = Join-Path $crate "functions\_lib\generated"
$wasm = Join-Path $root "target\wasm32-unknown-unknown\release\somov_runtime_cloudflare_pages.wasm"

cargo build --manifest-path (Join-Path $root "Cargo.toml") -p somov-runtime-cloudflare-pages --target wasm32-unknown-unknown --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

if (Test-Path -LiteralPath $out) {
    Remove-Item -LiteralPath $out -Recurse -Force
}
New-Item -ItemType Directory -Path $out -Force | Out-Null
wasm-bindgen --target web --out-dir $out --out-name somov_pages $wasm
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Get-ChildItem -LiteralPath $out -Filter *.d.ts | Remove-Item -Force
