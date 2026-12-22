Headless check of the real front end (no browser needed). Needs Node 20+.

    wasm-bindgen --target no-modules --no-typescript --out-dir dist_nomod --out-name reef_ui \
        target/wasm32-unknown-unknown/release/reef-ui.wasm
    (cd dev/ui-smoke && npm install)
    node dev/ui-smoke/ui_smoke.js http://127.0.0.1:8080 <analyst-token> dist_nomod      # token mode
    node dev/ui-smoke/ui_smoke.js http://127.0.0.1:8082 dev:omar dist_nomod             # --dev mode (dana|omar|ines)

The server must already hold at least one case. It signs in (and checks a wrong token is refused), visits every
section, opens a case, takes it, adds a note, changes priority (officer), and exercises the filters.
