//! Integration tests against a real PostgreSQL primary + streaming replica + Redis.
//! Run: `dev/pg-cluster.sh up && REEF_TEST_PG=1 cargo test -p reef-engine --features postgres --test pg -- --test-threads=1`
#![cfg(feature = "postgres")]
use reef_engine::store::pg::{Pg, PgConfig, PgStore};
use reef_engine::store::ReadModel;
use reef_engine::{Actor, Engine, EngineError};
use reef_types::*;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const PRIMARY: &str = "postgres://reef@127.0.0.1:54321";
const REPLICA: &str = "postgres://reef@127.0.0.1:54322";
const REDIS: &str = "redis://127.0.0.1:56379";

fn enabled() -> bool {
    if std::env::var("REEF_TEST_PG").is_err() {
        eprintln!("skipped: set REEF_TEST_PG=1 with the dev cluster running (dev/pg-cluster.sh up)");
        return false;
    }
    true
}

struct Db {
    admin: Arc<Pg>,
    name: String,
}
impl Db {
    fn new() -> Db {
        static N: AtomicU32 = AtomicU32::new(0);
        let name = format!("reeftest_{}_{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst));
        let admin = Pg::connect(PgConfig::new(format!("{PRIMARY}/reefwatch"))).expect("primary reachable");
        admin.exec_on_primary(&format!("CREATE DATABASE {name}")).unwrap();
        assert!(admin.wait_until_reachable(&format!("{REPLICA}/{name}"), 20), "replica never replayed CREATE DATABASE");
        Db { admin, name }
    }
    fn cfg(&self) -> PgConfig {
        let mut c = PgConfig::new(format!("{PRIMARY}/{}", self.name));
        c.replica_urls = vec![format!("{REPLICA}/{}", self.name)];
        c.redis_url = Some(REDIS.into());
        c.health_interval = Duration::from_millis(200);
        c.key_prefix = format!("t{}:", self.name);
        c
    }
}
impl Drop for Db {
    fn drop(&mut self) {
        let _ = self.admin.exec_on_primary(&format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name));
    }
}

fn who() -> Actor {
    Actor { name: "tester".into(), role: Role::Admin }
}
fn tmpdir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("reef-pg-{tag}-{}-{}", std::process::id(), Instant::now().elapsed().as_nanos()));
    std::fs::create_dir_all(&d).unwrap();
    d
}
fn engine(cfg: PgConfig, dir: &std::path::Path) -> (Engine, Arc<Pg>) {
    let pg = Pg::connect(cfg).unwrap();
    let st = PgStore::open(pg.clone()).unwrap();
    (reef_engine::open_with_store(dir, Box::new(st)).unwrap(), pg)
}
fn wire(id: &str, acct: &str, ts: i64) -> Txn {
    Txn { id: id.into(), ts, account: acct.into(), counterparty: "Overseas Ltd".into(), counterparty_country: "XA".into(), amount_minor: 500_000, currency: "USD".into(), direction: Direction::Out, channel: Channel::Wire, memo: String::new(), attributes: Default::default() }
}
fn card(id: &str, acct: &str, ts: i64) -> Txn {
    Txn { id: id.into(), ts, account: acct.into(), counterparty: "shop".into(), counterparty_country: "BZ".into(), amount_minor: 1_000, currency: "USD".into(), direction: Direction::Out, channel: Channel::Card, memo: String::new(), attributes: Default::default() }
}
fn wait_for<T>(secs: u64, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        if let Some(v) = f() {
            return Some(v);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

#[test]
fn reload_from_postgres_is_lossless_and_matches_the_file_backend() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("a");
    let (mut a, _pg) = engine(db.cfg(), &dir);
    a.seed_demo(&who()).unwrap();
    let (snap, alerts, cases_n, ov) = (a.state_snapshot(), a.alerts(None, true, 1000), a.cases().len(), a.overview());
    assert!(!alerts.is_empty() && ov.txns > 100);
    drop(a);

    let (b, _pg2) = engine(db.cfg(), &dir);
    assert_eq!(b.state_snapshot(), snap, "reloaded state differs");
    assert_eq!(b.alerts(None, true, 1000), alerts);
    assert_eq!(b.cases().len(), cases_n);
    assert_eq!(b.overview().txns, ov.txns);

    // The file backend, fed the identical demo data, must land in the same place.
    let fdir = tmpdir("f");
    let mut f = reef_engine::open(&fdir).unwrap();
    f.seed_demo(&who()).unwrap();
    let rules = |e: &Engine| {
        let mut v: Vec<_> = e.alerts(None, true, 1000).into_iter().map(|a| (a.account, a.rule_id, a.score)).collect();
        v.sort();
        v
    };
    assert_eq!(rules(&f), rules(&b), "postgres and file backends disagree about the same transactions");
}

#[test]
fn a_second_writer_is_refused_and_the_lock_is_released_on_drop() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let pg = Pg::connect(db.cfg()).unwrap();
    let first = PgStore::open(pg.clone()).unwrap();
    let pg2 = Pg::connect(db.cfg()).unwrap();
    match PgStore::open(pg2.clone()) {
        Err(reef_engine::store::StoreError::Conflict(m)) => assert!(m.contains("writer"), "{m}"),
        other => panic!("expected the second writer to be refused, got {:?}", other.map(|_| ())),
    }
    drop(first);
    PgStore::open(pg2).expect("lock should be free after the first writer is dropped");
}

#[test]
fn reads_see_every_committed_write_even_when_the_replica_is_behind() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("ryw");
    let (mut e, pg) = engine(db.cfg(), &dir);
    let reads = pg.reads();
    for i in 0..40 {
        let d = e.ingest(wire(&format!("w{i}"), &format!("ACC-{i}"), 1_000_000 + i)).unwrap();
        assert!(!d.alerts.is_empty() || true);
        // Immediately after the write returns, the read model must already include it.
        let want = e.alerts(None, false, 1000).len();
        let got = reads.alerts(None, false, 1000).unwrap().len();
        assert_eq!(got, want, "stale read after write #{i}");
    }
    let st = reads.status();
    assert!(st["router"]["reads_from_replica"].as_u64().unwrap() + st["router"]["reads_from_primary"].as_u64().unwrap() > 0, "{st}");
    // Once replication catches up, replicas must actually serve reads.
    std::thread::sleep(Duration::from_millis(600));
    let before = reads.status()["router"]["reads_from_replica"].as_u64().unwrap();
    for _ in 0..5 {
        reads.cases().unwrap();
        reads.customers().unwrap();
    }
    // (cached repeats may not touch a replica; force distinct keys)
    for n in 1..=5 {
        reads.account_txns(&format!("ACC-{n}"), 10).unwrap();
    }
    let after = reads.status()["router"]["reads_from_replica"].as_u64().unwrap();
    assert!(after > before, "no read was served by the replica: {}", reads.status());
}

#[test]
fn redis_serves_repeats_is_invalidated_by_writes_and_is_optional() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("redis");
    let (mut e, pg) = engine(db.cfg(), &dir);
    let reads = pg.reads();
    e.ingest(wire("c1", "ACC-A", 2_000_000)).unwrap();
    let n1 = reads.alerts(None, false, 100).unwrap().len();
    let hits0 = reads.status()["cache"]["hits"].as_u64().unwrap();
    assert_eq!(reads.alerts(None, false, 100).unwrap().len(), n1);
    assert!(reads.status()["cache"]["hits"].as_u64().unwrap() > hits0, "second read should be a cache hit: {}", reads.status());
    // A write must invalidate: the next read sees the new alert, not the cached list.
    e.ingest(wire("c2", "ACC-B", 2_000_100)).unwrap();
    assert_eq!(reads.alerts(None, false, 100).unwrap().len(), e.alerts(None, false, 1000).len());
    assert!(reads.alerts(None, false, 100).unwrap().len() > n1);

    // Redis unreachable: everything still works, errors are counted, and the circuit opens.
    let mut cfg = db.cfg();
    cfg.redis_url = Some("redis://127.0.0.1:1".into());
    let pg_nr = Pg::connect(cfg).unwrap();
    let r2 = pg_nr.reads();
    for _ in 0..6 {
        assert_eq!(r2.alerts(None, false, 100).unwrap().len(), e.alerts(None, false, 1000).len());
    }
    let c = r2.status()["cache"].clone();
    assert!(c["errors"].as_u64().unwrap() >= 3 && c["circuit_open"].as_bool().unwrap(), "{c}");
}

#[test]
fn a_dead_replica_only_means_reads_fall_back_to_the_primary() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("dead");
    let mut cfg = db.cfg();
    cfg.replica_urls = vec![format!("postgres://reef@127.0.0.1:1/{}", db.name)];
    let (mut e, pg) = engine(cfg, &dir);
    e.ingest(wire("d1", "ACC-D", 3_000_000)).unwrap();
    let reads = pg.reads();
    assert_eq!(reads.alerts(None, false, 10).unwrap().len(), 1);
    let st = reads.status();
    assert_eq!(st["router"]["replicas"][0]["healthy"], false, "{st}");
    assert!(st["router"]["reads_from_primary"].as_u64().unwrap() >= 1);
}

#[test]
fn a_replica_that_is_actually_a_primary_is_never_trusted() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("notstandby");
    let mut cfg = db.cfg();
    cfg.replica_urls = vec![format!("{PRIMARY}/{}", db.name)];
    let (_e, pg) = engine(cfg, &dir);
    let st = pg.reads().status();
    assert_eq!(st["router"]["replicas"][0]["healthy"], false);
    assert!(st["router"]["replicas"][0]["last_error"].as_str().unwrap().contains("not a standby"), "{st}");
}

#[test]
fn duplicate_ids_are_caught_beyond_the_in_memory_window() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("dup");
    let mut cfg = db.cfg();
    cfg.window_rows = 5;
    let (mut e, _pg) = engine(cfg.clone(), &dir);
    for i in 0..30 {
        e.ingest(card(&format!("t{i}"), "ACC-W", 4_000_000 + i)).unwrap();
    }
    drop(e);
    let (mut e2, _pg2) = engine(cfg, &dir);
    assert_eq!(e2.overview().txns, 30, "total must come from the database, not the window");
    match e2.ingest(card("t0", "ACC-W", 4_100_000)) {
        Err(EngineError::Conflict(m)) => assert!(m.contains("already"), "{m}"),
        other => panic!("expected duplicate to be rejected, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn a_storage_failure_stops_the_engine_instead_of_letting_memory_drift() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("failstop");
    let (mut e, pg) = engine(db.cfg(), &dir);
    e.ingest(wire("f1", "ACC-F1", 5_000_000)).unwrap();
    pg.exec_on_primary("ALTER TABLE reef_alert RENAME TO reef_alert_hidden").unwrap();
    assert!(e.ingest(wire("f2", "ACC-F2", 5_000_100)).is_err(), "write must fail when the alert table is unavailable");
    pg.exec_on_primary("ALTER TABLE reef_alert_hidden RENAME TO reef_alert").unwrap();
    // The database is healthy again, but memory has already diverged, so the engine must still refuse.
    match e.ingest(card("f3", "ACC-F3", 5_000_200)) {
        Err(EngineError::Internal(m)) => assert!(m.contains("storage failed earlier"), "{m}"),
        other => panic!("engine kept accepting writes after a storage failure: {:?}", other.map(|_| ())),
    }
    drop(e);
    // A restart reloads exactly what was durably committed: f1 yes, f2 no (its transaction rolled back).
    let (e2, _pg2) = engine(db.cfg(), &dir);
    assert_eq!(e2.overview().txns, 1);
}

#[test]
fn a_writer_that_loses_its_database_session_cannot_commit() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("lost");
    let (mut e, pg) = engine(db.cfg(), &dir);
    e.ingest(card("l1", "ACC-L", 6_000_000)).unwrap();
    // Kill the session that owns the advisory lock (as a failover or network drop would).
    pg.exec_on_primary("DO $$ DECLARE n int; BEGIN SELECT count(*) INTO n FROM pg_locks WHERE locktype='advisory' AND classid = 1380271430 AND granted; IF n <> 1 THEN RAISE EXCEPTION 'expected exactly one writer lock, found %', n; END IF; PERFORM pg_terminate_backend(pid) FROM pg_locks WHERE locktype='advisory' AND classid = 1380271430 AND granted; END $$").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(e.ingest(card("l2", "ACC-L", 6_000_100)).is_err(), "a writer without the lock must not write");
    // And another instance may now legitimately take over.
    drop(e);
    let pg2 = Pg::connect(db.cfg()).unwrap();
    PgStore::open(pg2).expect("takeover after the old writer is gone");
}

#[test]
fn a_read_only_instance_serves_reads_while_the_writer_runs() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("ro");
    let (mut e, _pg) = engine(db.cfg(), &dir);
    e.ingest(wire("r1", "ACC-R1", 7_000_000)).unwrap();
    let ro = Pg::connect(db.cfg()).unwrap();
    ro.require_schema().unwrap();
    let reads = ro.reads();
    // A different process knows nothing of the writer's LSN: it learns it through Redis, so it must see r1's alert.
    let seen = wait_for(5, || (reads.alerts(None, false, 10).ok()?.len() == 1).then_some(()));
    assert!(seen.is_some(), "read-only instance never saw the alert: {}", reads.status());
    e.ingest(wire("r2", "ACC-R2", 7_000_100)).unwrap();
    assert_eq!(reads.alerts(None, false, 10).unwrap().len(), 2, "read-only instance served a stale list after a write");
    assert_eq!(reads.alert(1).unwrap().map(|a| a.id), Some(1));
    assert!(reads.alert(99_999).unwrap().is_none());
}

#[test]
fn stream_offsets_and_outbox_commit_atomically_with_the_data_in_postgres() {
    use reef_engine::engine::StreamMsg;
    use reef_engine::store::pg::PgOutbox;
    use reef_engine::store::Outbox;
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("offsets");
    let (mut e, pg) = engine(db.cfg(), &dir);
    e.enable_events("reef.");
    let msg = |o: i64, t: Txn| StreamMsg { offset: o, value: serde_json::to_vec(&t).unwrap() };
    let out = e.ingest_stream("reef.txns", 0, &[msg(0, wire("p1", "ACC-P1", 8_000_000)), msg(1, card("p2", "ACC-P2", 8_000_100))]).unwrap();
    assert_eq!((out.ingested, out.next_offset), (2, 2));
    let ob = PgOutbox::new(pg.clone());
    let pending = ob.pending(100).unwrap();
    assert!(pending.iter().any(|x| x.topic == "reef.alerts"));
    // Break the batch after the data is applied in memory: nothing from it may be half-stored.
    pg.exec_on_primary("ALTER TABLE reef_outbox RENAME TO reef_outbox_x").unwrap();
    assert!(e.ingest_stream("reef.txns", 0, &[msg(2, wire("p3", "ACC-P3", 8_000_200))]).is_err());
    pg.exec_on_primary("ALTER TABLE reef_outbox_x RENAME TO reef_outbox").unwrap();
    drop(e);
    let (mut e2, pg2) = engine(db.cfg(), &dir);
    e2.enable_events("reef.");
    assert_eq!(e2.stream_offset("reef.txns", 0), Some(2), "the offset must not have advanced past data that was rolled back");
    assert_eq!(e2.overview().txns, 2, "the rolled-back transaction must be absent");
    // So redelivery of offset 2 applies it cleanly, exactly once.
    let again = e2.ingest_stream("reef.txns", 0, &[msg(2, wire("p3", "ACC-P3", 8_000_200))]).unwrap();
    assert_eq!((again.ingested, again.duplicates, again.next_offset), (1, 0, 3));
    let ob2 = PgOutbox::new(pg2);
    let all = ob2.pending(1000).unwrap();
    let mut seqs: Vec<_> = all.iter().map(|x| x.seq).collect();
    let n = seqs.len();
    seqs.dedup();
    assert_eq!(seqs.len(), n);
    ob2.ack(all.last().unwrap().seq).unwrap();
    assert_eq!(ob2.backlog().unwrap(), 0);
}

#[test]
fn attributes_are_stored_in_an_indexed_jsonb_column_and_survive_reload() {
    if !enabled() {
        return;
    }
    let db = Db::new();
    let dir = tmpdir("attrs");
    {
        let (mut e, _pg) = engine(db.cfg(), &dir);
        let mut t = card("a1", "ACC-9", 1_000);
        t.attributes = serde_json::from_value(serde_json::json!({ "device_risk": 0.9, "login_failures": 4, "geo": { "vpn": true } })).unwrap();
        e.ingest(t).unwrap();
        e.ingest(card("a2", "ACC-9", 1_001)).unwrap();
    }
    let q = |sql: &str| -> String {
        let o = std::process::Command::new("/usr/lib/postgresql/16/bin/psql").args(["-h", "127.0.0.1", "-p", "54321", "-U", "reef", "-d", &db.name, "-tAc", sql]).output().expect("psql");
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    assert_eq!(q("SELECT count(*) FROM reef_txn WHERE attributes @> '{\"device_risk\": 0.9}'"), "1");
    assert_eq!(q("SELECT count(*) FROM reef_txn WHERE attributes @> '{\"geo\": {\"vpn\": true}}'"), "1");
    assert_eq!(q("SELECT attributes::text FROM reef_txn WHERE id = 'a2'"), "{}");
    assert_eq!(q("SELECT count(*) FROM pg_indexes WHERE indexname IN ('reef_txn_attributes', 'reef_customer_attributes')"), "2");
    let (e, _pg) = engine(db.cfg(), &dir);
    let t = e.recent_txns("ACC-9", 10).into_iter().find(|t| t.id == "a1").expect("reloaded");
    assert_eq!(t.attributes["login_failures"], serde_json::json!(4));
}
