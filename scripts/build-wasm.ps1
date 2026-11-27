$ErrorActionPreference = "Stop"

# Build focode-wasm for wasm32-unknown-unknown and generate ES module bindings for web/src/wasm
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (-not (Get-Command wasm-bindgen -ErrorAction SilentlyContinue)) {
    Write-Host "Installing wasm-bindgen-cli (0.2.130)..."
    cargo install wasm-bindgen-cli --version 0.2.130
}

Write-Host "Building focode-wasm (release, wasm32-unknown-unknown)..."
cargo build --release -p focode-wasm --target wasm32-unknown-unknown
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$wasmPath = Join-Path $root "target\wasm32-unknown-unknown\release\focode_wasm.wasm"
$outDir = Join-Path $root "web\src\wasm"
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

Write-Host "Generating JS/TS bindings in web/src/wasm..."
wasm-bindgen --target web --out-dir $outDir $wasmPath
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "WASM plugin built successfully -> $outDir"
