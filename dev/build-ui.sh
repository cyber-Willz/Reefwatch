#!/usr/bin/env bash
# Build the Yew/Stylist front end into ./dist_ui (served by `reefwatch --ui-dir dist_ui`).
# Needs: rustup target add wasm32-unknown-unknown; cargo install wasm-bindgen-cli --version <same as Cargo.lock>
set -euo pipefail
cd "$(dirname "$0")/.."
WB=$(awk '/name = "wasm-bindgen"$/{getline; gsub(/[^0-9.]/,"",$0); print; exit}' Cargo.lock)
HAVE=$(wasm-bindgen --version 2>/dev/null | awk '{print $2}' || true)
[ "$HAVE" = "$WB" ] || { echo "wasm-bindgen CLI $WB is required (found '${HAVE:-none}'): cargo install wasm-bindgen-cli --version $WB --locked"; exit 1; }
cargo build --release --target wasm32-unknown-unknown -p reef-ui
rm -rf dist_ui; mkdir dist_ui
wasm-bindgen --target web --no-typescript --out-dir dist_ui --out-name reef_ui "${CARGO_TARGET_DIR:-target}/wasm32-unknown-unknown/release/reef-ui.wasm"
echo "import init from './reef_ui.js'; init();" > dist_ui/boot.js
cp crates/reef-ui/console/* dist_ui/
cat > dist_ui/index.html <<'HTML'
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
HTML
echo "front end built in dist_ui ($(du -h dist_ui/reef_ui_bg.wasm | cut -f1) wasm)"
