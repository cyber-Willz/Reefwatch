//! Integration tests against a real Kafka-protocol broker (Tansu) and RustFS.
//! Run: `dev/brokers.sh up && REEF_TEST_BROKERS=1 cargo test -p reef-engine --features kafka,rustfs --test brokers -- --test-threads=1`
#![cfg(all(feature = "kafka", feature = "rustfs"))]
use reef_blob::{S3Blobs, S3Config};
use reef_engine::store::{Blobs, FileOutbox};
use reef_engine::stream::EngineSink;
use reef_engine::{Actor, Engine};
use reef_stream::{tools, KafkaConfig, Start, Stream};
use reef_types::*;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BROKER: &str = "127.0.0.1:19092";
const S3: &str = "http://127.0.0.1:19000";

fn enabled() -> bool {
    if std::env::var("REEF_TEST_BROKERS").is_err() {
        eprintln!("skipped: set REEF_TEST_BROKERS=1 with the brokers running (dev/brokers.sh up)");
        return false;
    }
    true
}
fn uniq(tag: &str) -> String {
    format!("t{}x{}{}", std::process::id(), tag, Instant::now().elapsed().as_nanos() % 100000 + std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos() as u128 % 100000)
}
fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("reef-br-{tag}-{}", uniq("d")));
    std::fs::create_dir_all(&d).unwrap();
    d
}
fn brokers() -> Vec<String> {
    vec![BROKER.to_string()]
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
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}
fn writer(dir: &std::path::Path, prefix: &str) -> Arc<Mutex<Engine>> {
    let mut e = reef_engine::open(dir).unwrap();
    e.enable_events(prefix);
    Arc::new(Mutex::new(e))
}
fn start(dir: &std::path::Path, eng: &Arc<Mutex<Engine>>, topic: &str, sink: bool) -> Stream {
    let mut c = KafkaConfig::new(brokers());
    c.ingest_topic = topic.into();
    c.partitions = 2;
    c.start = Start::Earliest;
    Stream::start(c, Arc::new(FileOutbox::new(dir)), sink.then(|| Arc::new(EngineSink(eng.clone())) as _)).unwrap()
}
fn txns(e: &Arc<Mutex<Engine>>) -> usize {
    e.lock().unwrap().overview().txns
}

#[test]
fn transactions_flow_in_and_alerts_flow_out() {
    if !enabled() {
        return;
    }
    let (dir, p) = (tmp("flow"), format!("{}.", uniq("p")));
    let topic = format!("{p}txns");
    let eng = writer(&dir, &p);
    let stream = start(&dir, &eng, &topic, true);
    let mut sent = 0;
    for i in 0..12 {
        let t = if i % 3 == 0 { wire(&format!("k{i}"), &format!("ACC-{i}"), 1_000_000 + i) } else { card(&format!("k{i}"), &format!("ACC-{i}"), 1_000_000 + i) };
        tools::send(&brokers(), &topic, &t.account, &serde_json::to_vec(&t).unwrap()).unwrap();
        sent += 1;
    }
    tools::send(&brokers(), &topic, "bad", b"{definitely not a txn").unwrap();
    assert!(wait_for(30, || (txns(&eng) == sent).then_some(())).is_some(), "engine only ingested {} of {sent}: {}", txns(&eng), stream.status());
    let alerts = eng.lock().unwrap().alerts(None, false, 1000).len();
    assert!(alerts >= 4, "the four wires to XA must alert, got {alerts}");

    // Relay: every alert (and the dead letter) shows up on its topic exactly once, with ids and headers.
    let got = wait_for(30, || {
        let m = tools::read_all(&brokers(), &format!("{p}alerts")).ok()?;
        (m.len() >= alerts).then_some(m)
    })
    .unwrap_or_else(|| panic!("alerts never reached Kafka: {}", stream.status()));
    let mut ids: Vec<u64> = got.iter().map(|m| serde_json::from_slice::<serde_json::Value>(&m.value).unwrap()["id"].as_u64().unwrap()).collect();
    let n = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n, "duplicate event ids on the alerts topic");
    assert!(got.iter().all(|m| m.headers.get("event-type").map(String::as_str) == Some("alert.raised")));
    let dlq = wait_for(20, || {
        let m = tools::read_all(&brokers(), &format!("{p}txns.dlq")).ok()?;
        (!m.is_empty()).then_some(m)
    })
    .expect("dead letter never published");
    assert!(String::from_utf8_lossy(&dlq[0].value).contains("definitely not a txn"));
    assert!(wait_for(20, || (FileOutbox::new(&dir).backlog_is_empty()).then_some(())).is_some(), "outbox never drained: {}", stream.status());
    let st = stream.status();
    assert_eq!(st["rejected_to_dead_letter"], 1, "{st}");
    assert!(st["consumer_partitions"].as_array().unwrap().iter().all(|x| x["lag"] == 0), "{st}");
}

trait Drained {
    fn backlog_is_empty(&self) -> bool;
}
impl Drained for FileOutbox {
    fn backlog_is_empty(&self) -> bool {
        use reef_engine::store::Outbox;
        self.backlog().map(|n| n == 0).unwrap_or(false)
    }
}

#[test]
fn a_restart_resumes_from_the_stored_offset_without_reprocessing() {
    if !enabled() {
        return;
    }
    let (dir, p) = (tmp("resume"), format!("{}.", uniq("p")));
    let topic = format!("{p}txns");
    let send = |range: std::ops::Range<i64>| {
        for i in range {
            let t = card(&format!("r{i}"), &format!("ACC-R{i}"), 2_000_000 + i);
            tools::send(&brokers(), &topic, &t.account, &serde_json::to_vec(&t).unwrap()).unwrap();
        }
    };
    send(0..10);
    {
        let eng = writer(&dir, &p);
        let s = start(&dir, &eng, &topic, true);
        assert!(wait_for(30, || (txns(&eng) == 10).then_some(())).is_some(), "{}", s.status());
    }
    send(10..15);
    let eng = writer(&dir, &p);
    let s = start(&dir, &eng, &topic, true);
    assert!(wait_for(30, || (txns(&eng) == 15).then_some(())).is_some(), "{}", s.status());
    std::thread::sleep(Duration::from_millis(500));
    let st = s.status();
    assert_eq!(st["ingested"], 5, "only the new five may be read: {st}");
    assert_eq!(st["duplicates_skipped"], 0, "resuming must not even re-read old messages: {st}");
}

#[test]
fn with_no_broker_the_engine_keeps_working_and_events_wait_in_the_outbox_until_it_returns() {
    if !enabled() {
        return;
    }
    let (dir, p) = (tmp("outage"), format!("{}.", uniq("p")));
    let eng = writer(&dir, &p);
    let mut dead = KafkaConfig::new(vec!["127.0.0.1:1".into()]);
    dead.ingest_topic = format!("{p}txns");
    let s = Stream::start(dead, Arc::new(FileOutbox::new(&dir)), Some(Arc::new(EngineSink(eng.clone())))).unwrap();
    // The API path is unaffected by Kafka being down.
    let d = eng.lock().unwrap().ingest(wire("o1", "ACC-O", 3_000_000)).unwrap();
    assert!(!d.alerts.is_empty());
    std::thread::sleep(Duration::from_millis(800));
    let st = s.status();
    assert_eq!(st["connected"], false, "{st}");
    assert!(st["outbox_backlog"].as_u64().unwrap() >= 1, "{st}");
    drop(s);
    // Broker back (a new stream on the same data directory): the backlog is delivered, nothing was lost.
    let s2 = start(&dir, &eng, &format!("{p}txns"), false);
    let got = wait_for(30, || {
        let m = tools::read_all(&brokers(), &format!("{p}alerts")).ok()?;
        (!m.is_empty()).then_some(m)
    });
    assert!(got.is_some(), "backlog never delivered: {}", s2.status());
}

fn s3cfg(bucket: &str) -> S3Config {
    S3Config { endpoint: S3.into(), bucket: bucket.into(), access_key: std::env::var("S3_ACCESS_KEY").unwrap_or("reefadmin".into()), secret_key: std::env::var("S3_SECRET_KEY").unwrap_or("reefadmin-secret".into()), region: "us-east-1".into(), create_bucket: true }
}

#[test]
fn rustfs_stores_lists_and_misses_correctly() {
    if !enabled() {
        return;
    }
    let b = S3Blobs::connect(s3cfg(&format!("t{}", uniq("b")).to_lowercase())).unwrap();
    b.put("a/one.txt", b"hello", "text/plain").unwrap();
    b.put("a/two.bin", &vec![7u8; 3 << 20], "application/octet-stream").unwrap();
    assert_eq!(b.get("a/one.txt").unwrap().unwrap(), b"hello");
    assert_eq!(b.get("a/two.bin").unwrap().unwrap().len(), 3 << 20);
    assert!(b.get("a/missing").unwrap().is_none());
    let l = b.list("a/", 10).unwrap();
    assert_eq!(l.len(), 2);
    assert!(l.iter().any(|x| x.key == "a/one.txt" && x.size == 5));
    assert!(b.list("zzz/", 10).unwrap().is_empty());
}

#[test]
fn rustfs_connection_errors_are_clear() {
    if !enabled() {
        return;
    }
    let mut c = s3cfg("nope");
    c.endpoint = "http://127.0.0.1:1".into();
    assert!(S3Blobs::connect(c).is_err());
    let mut c = s3cfg(&format!("t{}", uniq("w")).to_lowercase());
    c.secret_key = "wrong-secret".into();
    // moto (the stand-in used when RustFS is unavailable) accepts any key; set S3_VERIFIES_CREDS=1 for real servers.
    if std::env::var("S3_VERIFIES_CREDS").is_ok() {
        assert!(S3Blobs::connect(c).is_err(), "wrong credentials must not look like success");
    }
    let mut c = s3cfg("does-not-exist-and-not-created");
    c.create_bucket = false;
    assert!(S3Blobs::connect(c).is_err());
}

#[test]
fn evidence_on_rustfs_end_to_end_including_tamper_detection() {
    if !enabled() {
        return;
    }
    let bucket = format!("t{}", uniq("e")).to_lowercase();
    let blobs = Arc::new(S3Blobs::connect(s3cfg(&bucket)).unwrap());
    let mut e = reef_engine::in_memory().unwrap();
    e.set_blobs(blobs.clone());
    let me = Actor { name: "jane".into(), role: Role::Admin };
    let d = e.ingest(wire("e1", "ACC-E", 4_000_000)).unwrap();
    let case = e.open_case(&[d.alerts[0].id], &me).unwrap();
    let c = e.add_evidence(case.id, &me, "statement.pdf", "application/pdf", b"%PDF-1.4 statement").unwrap();
    let key = c.evidence[0].key.clone();
    assert_eq!(e.evidence_bytes(case.id, 0, &me).unwrap().1, b"%PDF-1.4 statement");
    let ex = e.export_case(case.id, &me).unwrap();
    let au = e.archive_audit(&me).unwrap();
    assert!(blobs.get(&ex.key).unwrap().is_some() && blobs.get(&au.key).unwrap().is_some());
    // Alter the object directly in the bucket.
    blobs.put(&key, b"%PDF-1.4 FORGED!!!", "application/pdf").unwrap();
    assert!(e.evidence_bytes(case.id, 0, &me).is_err(), "forged object was served");
    assert!(e.audit_tail(20).iter().any(|r| r.event == "evidence.integrity_failure"));
}
