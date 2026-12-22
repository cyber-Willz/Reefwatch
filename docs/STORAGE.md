# Storage: PostgreSQL (SeaORM), read replicas, Redis

Reefwatch v0.2 can keep its business data in PostgreSQL instead of files. This is optional; without
`--database-url` nothing changes (files under `--dir`).

## Shape

    clients ─► writer instance ──(one tx per operation)──► PostgreSQL primary ══WAL══► replica(s)
                  │  engine in memory (rules, ledger window)                              ▲
                  │                                                                       │ list/detail reads
    clients ─► read-only instances ───────────────────────────────────────────────────────┘
                  └──────────── Redis: cached read results + "newest write" marker ───────┘

* **One writer.** The engine is a single-writer design (detection needs one ordered view of history). The writer takes
  a session-level advisory lock on a dedicated connection and runs every transaction *on that connection*. A second
  writer is refused at start; a writer that loses its database session cannot commit again. Run more instances with
  `--read-only` to scale reads.
* **Atomic operations.** Each API operation (e.g. one transaction and every alert, counter and dedupe marker it
  caused) is one PostgreSQL transaction. A batch POST of up to 1000 transactions is one transaction.
* **Fail-stop.** If a write is refused, memory is ahead of the database, so the engine rejects all further writes
  until restarted (restart reloads exactly what was committed). It never "carries on" with diverged state.
* **Reads.** `GET /api/alerts`, `/alerts/{id}`, `/cases`, `/cases/{id}`, `/customers`, `/accounts/{id}/txns` are
  served by the read model: a healthy replica, through Redis. They do not take the engine lock.
* **Read-your-writes.** After each commit the writer records its WAL position (`pg_current_wal_lsn()`), locally and in
  Redis. A read may use a replica only if that replica has replayed at least that position (checked live when the
  cached position is stale); otherwise it goes to the primary. Read-only instances learn the position through Redis.
* **Cache.** Values live under `{prefix}c:{version}:{key}`; every committed write bumps `{prefix}ver`, which orphans
  all cached entries at once. The version is read *before* the database, so a racing write can only waste an entry.
  A TTL (default 15 s) bounds anything missed. Redis is never required: errors and timeouts (250 ms) count against
  a circuit breaker (3 failures → 5 s of straight-to-database reads).

## Run

    cargo build --release -p reef-engine --features postgres

    export DATABASE_URL=postgres://reef:…@db-primary/reefwatch
    export REPLICA_URLS=postgres://reef:…@db-replica1/reefwatch,postgres://reef:…@db-replica2/reefwatch
    export REDIS_URL=redis://cache:6379
    export AIOS_AUDIT_KEY=… REEF_TOKENS=…

    reefwatch --dir /var/lib/reefwatch --addr 127.0.0.1:8080              # the writer (migrates the schema)
    reefwatch --read-only --addr 127.0.0.1:8081                           # any number of read-only instances

`GET /api/store/status` (officer+) shows replica health and lag, read routing counters and cache counters.
Passwords are masked in all status output.

## What is and is not in PostgreSQL

| In PostgreSQL | Still on local disk under `--dir/kernel` (aios embedded store) |
|---|---|
| transactions, customers, rules (draft/active), alerts, cases (incl. evidence references), lists, watchlist, counters, dedupe markers, stream offsets, event outbox | **audit chain, approvals, knowledge graph** |

Consequences you must plan for:

* Governance state (who approved what) and the tamper-evident audit chain are **not** replicated by PostgreSQL. Back up
  `--dir/kernel`, and for failover the new writer needs that directory (shared or restored volume) *and* the audit key.
  Starting a writer against the database with an empty kernel directory yields business data without its audit history.
* Read-only instances have no engine: `overview`, `rules`, `approvals`, `audit`, `screen`, graph and all writes return
  503 there. Use the writer for those.

## Schema

Created by `sea-orm-migration` at writer start (`reef_*` tables). Each object is a JSONB `payload` (the same serde
shape as the file backend) beside typed, indexed columns used for filtering and ordering. Migrations are forward-only;
the `down` step deliberately refuses, since these are compliance records.

## Limits

* The writer loads alerts, cases, customers and the most recent `--window-rows` transactions (default 200,000) into
  memory at start. Duplicate transaction ids are still caught beyond the window (database lookup), but velocity
  windows older than the loaded window are not seen after a restart.
* Replication is whatever you configure in PostgreSQL (streaming, async assumed). Reefwatch does not promote replicas;
  with async replication a primary crash can lose the last commits, as usual.
* The Redis cache script builds keys dynamically, so it needs a single Redis (or replicated pair), not Redis Cluster.
* The writer lock is session-scoped and works with direct connections or session-pooled proxies; it does not work
  behind a *transaction*-pooling proxy (PgBouncer in transaction mode) for the writer URL.
* Blocking facade: the sync engine and HTTP server call the async stack through a small dedicated runtime.

## Tests

    dev/pg-cluster.sh up      # local primary + streaming replica + Redis (development only)
    REEF_TEST_PG=1 cargo test -p reef-engine --features postgres --test pg -- --test-threads=1

The ten tests cover: lossless reload equal to the file backend; second-writer refusal and lock release; reads after
writes; cache hit, invalidation and Redis outage; dead replica; a "replica" that is really a primary; duplicate ids
beyond the window; fail-stop on a storage error; a writer whose session is killed; a read-only instance.
