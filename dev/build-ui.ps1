# Build the Yew/Stylist front end into .\dist_ui (served by `reefwatch --ui-dir dist_ui`).
# Needs: rustup target add wasm32-unknown-unknown; cargo install wasm-bindgen-cli --version <same as Cargo.lock> --locked
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')
$lock = Get-Content Cargo.lock -Raw
$want = [regex]::Match($lock, 'name = "wasm-bindgen"\r?\nversion = "([0-9.]+)"').Groups[1].Value
$have = try { ((wasm-bindgen --version) -split ' ')[1] } catch { 'none' }
if ($have -ne $want) { throw "wasm-bindgen CLI $want is required (found $have): cargo install wasm-bindgen-cli --version $want --locked" }
cargo build --release --target wasm32-unknown-unknown -p reef-ui; if ($LASTEXITCODE) { throw 'cargo build failed' }
if (Test-Path dist_ui) { Remove-Item -Recurse -Force dist_ui }
New-Item -ItemType Directory dist_ui | Out-Null
$tdir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
wasm-bindgen --target web --no-typescript --out-dir dist_ui --out-name reef_ui (Join-Path $tdir 'wasm32-unknown-unknown/release/reef-ui.wasm'); if ($LASTEXITCODE) { throw 'wasm-bindgen failed' }
@'
<!doctype html>
<html lang="en">
  <head>
    <meta charset="utf-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1" />
    <meta name="color-scheme" content="light dark" />
    <title>Reefwatch</title>
  </head>
  <body>
    <script type="module" src="/boot.js"></script>
  </body>
</html>
'@ | Set-Content -Encoding utf8 dist_ui/index.html
"import init from './reef_ui.js'; init();" | Set-Content -Encoding utf8 dist_ui/boot.js
Copy-Item crates/reef-ui/console/* dist_ui/
"front end built in dist_ui ($([int]((Get-Item dist_ui/reef_ui_bg.wasm).Length / 1KB)) KiB wasm)"
