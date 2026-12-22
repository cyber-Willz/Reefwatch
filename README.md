# Reefwatch

AML and fraud transaction monitoring, built on the **aios** platform (`aios_v0.3/`, included unmodified), with a
**Yew + Stylist** front end.

## What it does

- **Rules** are JSON expression trees over the transaction, the customer and rolling account history
  (counts, sums, distinct counterparties, windows up to 90 days). Every alert carries *evidence*: observed value
  next to the limit it crossed.
- **Behavioural detectors** that a single threshold cannot express: pass-through, mule hubs, round-trip loops
  among monitored accounts.
- **Name screening** with Jaro-Winkler, token alignment, initials and Soundex, against lists you load.
- **Relationship scan** using the aios knowledge graph and link GNN. Advisory only: it surfaces structurally
  unexpected links *next to already-flagged accounts*, and reports its own held-out AUC so you can judge it.
- **Rule lifecycle**: draft, back-test on history (with accounts no live rule catches), shadow mode, then publish.
- **Four-eyes governance** on the aios HITL queue: publishing or retiring a rule needs two approvers other than the
  author; closing a case needs a different person (two for a report recommendation or a high-severity case).
  An approval is bound to the exact rule text reviewed; editing it afterwards blocks publication.
- **Tamper-evident audit** on the aios HMAC chain, verified in the UI and at `/api/audit/verify`.
- **Cases** with a drafted report. Reefwatch never files anything with an authority.

## Layout

    crates/reef-types    shared wire types (compiles to wasm)
    crates/reef-store    storage: files, memory, and (feature postgres) SeaORM + replicas + Redis
    crates/reef-stream   (feature kafka) Kafka-protocol ingest consumer and outbox relay
    crates/reef-blob     (feature rustfs) S3-compatible object storage client (RustFS)
    crates/reef-engine   engine, API server, `reefwatch` binary
    crates/reef-ui       Yew + Stylist front end
    aios_v0.3/           your aios platform, untouched

## Run it

    # tests
    cargo test -p reef-types -p reef-engine
    cargo test -p reef-ui --no-default-features --features ssr

    # build the UI into ./dist_ui (needs: rustup target add wasm32-unknown-unknown; cargo install wasm-bindgen-cli)
    ./dev/build-ui.sh            # PowerShell: .\dev\build-ui.ps1

    # try it locally with synthetic data (dev mode binds loopback only and trusts identity headers)
    cargo run -p reef-engine --bin reefwatch -- --dir ./data --dev --seed-demo --ui-dir dist_ui
    # open http://127.0.0.1:8080 and pick a role

    # production
    export AIOS_AUDIT_KEY="<32+ random bytes>"
    export REEF_TOKENS="<24+ char token>=alice:analyst;<token>=omar:officer;<token>=ines:admin"
    reefwatch --dir /var/lib/reefwatch --addr 127.0.0.1:8080 --ui-dir /srv/reefwatch/dist   # behind a TLS proxy

## PostgreSQL, replicas and Redis (optional)

    cargo build --release -p reef-engine --features postgres
    DATABASE_URL=postgres://… REPLICA_URLS=postgres://…,postgres://… REDIS_URL=redis://… reefwatch --dir /var/lib/reefwatch
    reefwatch --read-only …        # extra read-only instances

One writer (advisory lock) commits each operation atomically; list/detail reads are served from healthy replicas
through Redis with read-your-writes protection. Redis or replica outages degrade to the primary, never to errors.
The aios audit chain, approvals and knowledge graph stay in `--dir/kernel`, not in PostgreSQL. Read `docs/STORAGE.md`
before relying on this.

## Kafka and RustFS (optional)

    cargo build --release -p reef-engine --features postgres,kafka,rustfs
    KAFKA_BROKERS=… S3_ENDPOINT=… S3_ACCESS_KEY=… S3_SECRET_KEY=… reefwatch --dir … --s3-bucket reefwatch

Transactions are read from a Kafka topic with their offsets stored atomically alongside the data; alerts, decisions,
case and rule events leave through a transactional outbox (at-least-once, ids for de-duplication); bad messages go to
a dead-letter topic. RustFS (any S3 server) holds case evidence files (SHA-256 recorded in the audit chain and
re-checked on download), case exports and off-box audit archives. Read `docs/STREAMING.md` first: no TLS/SASL to
brokers yet, and see the test notes below for what was and was not run.

## Verification status (be aware)

| Area | Status |
|---|---|
| Engine: 16 unit + 21 integration tests (file/memory backends) | pass |
| **PostgreSQL**: 10 integration tests against a real primary + streaming replica + Redis, 2 unit tests | pass (local PG 16 and Redis; no other versions, no managed services, no TLS to the database, no load test) |
| Two live processes (writer + read-only) against PG, replica and Redis | pass |
| **Outbox, stream ingest, evidence, export, audit archive** (no brokers): 8 tests incl. HTTP upload/download/limits | pass |
| **Kafka**: 3 tests against a real broker (**Tansu 0.6**, a Kafka-protocol broker; **not Apache Kafka**): topic→engine, alerts→topic, dead letters, resume from stored offset, broker outage | pass |
| **Object storage client** (S3 API): 3 tests through the engine, incl. tamper detection, against **moto** (an S3 mock) | pass. **RustFS itself was NOT run:** its only real release (1.0.1) needs Rust 1.98.1 and ran the build sandbox out of memory (>5 GB for one crate). Credential rejection (wrong keys) is therefore unverified against a real server. Run `dev/brokers.sh up` with `S3_VERIFIES_CREDS=1` against your RustFS before relying on it. |
| **PostgreSQL atomicity of offsets + outbox** (batch rolled back, redelivery applies once) | pass |
| Shared types: 2 tests | pass |
| UI components: 10 server-side render tests | pass |
| Live server smoke test (seed, auth, screening, ingest) | pass |
| UI compiled to WebAssembly (wasm32, Yew + Stylist) | pass: builds with `dev/build-ui.sh`; 1.6 MB wasm |
| UI driven end to end in a headless DOM (jsdom) against the real server, token and dev modes | pass (`dev/ui-smoke`); not yet viewed in a graphical browser, so visual design is unchecked |
| End-to-end life cycle, Linux shell and PowerShell 7 | pass, 0 failed checks (`dev/lifecycle.sh`, `dev/lifecycle.ps1`) |

## Limits

- Single writer; engine state sits behind one mutex. The working ledger is held in memory (cap 1,000,000 transactions).
  File backend: `state.json` is rewritten on every state change and the ledger is appended without fsync (use PostgreSQL for durability).
- The aios link GNN is dense and capped at 5,000 entities.
- Rule editing is a validated JSON editor, not a visual builder.
- Thresholds in the starter rules and the `XA/XB/XC` high-risk list are **illustrative**. Set yours from your
  regulator's requirements and your own risk assessment. The bundled watchlist is synthetic.
- Static bearer tokens, no TLS: run behind a reverse proxy. This is not a certified compliance product.

See `LICENSE-COMPLIANCE.md` for the licensing record.

## v0.6.0: end-to-end life cycle, working front end, file-based evidence

- `dev/lifecycle.sh` and `dev/lifecycle.ps1` run the whole life cycle against the real service (see Reefwatch_User_Doc.md).
- `dev/build-ui.sh` / `dev/build-ui.ps1` build the Yew/Stylist front end; `dev/ui-smoke` drives it in a headless DOM.
- Case evidence, case exports and audit archives now work without an S3 server: they are kept as files under
  `<data dir>/blobs`. Use `--s3-endpoint` to switch to object storage.
