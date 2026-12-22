//! Kafka-protocol streaming.
//!
//! * **Relay** publishes the engine's transactional outbox (alerts, cases, rule changes, decisions, dead letters)
//!   to topics, then acknowledges. Delivery is at-least-once; every message carries a unique, increasing `id`.
//! * **Consumer** reads transactions from the ingest topic and hands them to the engine together with their
//!   offsets. The engine stores offset and data in one atomic batch, so a restart resumes exactly where the
//!   stored data ends (exactly-once effect with PostgreSQL; at-least-once with idempotent duplicates otherwise).
//!
//! Plain-text connections only in this version (no TLS/SASL).
use parking_lot::Mutex;
use reef_store::{Event, Outbox};
use rskafka::client::partition::{Compression, OffsetAt, UnknownTopicHandling};
use rskafka::client::{Client, ClientBuilder};
use rskafka::record::Record;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    Earliest,
    Latest,
}

#[derive(Clone, Debug)]
pub struct KafkaConfig {
    pub brokers: Vec<String>,
    /// Topic the engine consumes transactions from (JSON `Txn` or an array of them per message).
    pub ingest_topic: String,
    /// Where to begin when no offset has been stored yet.
    pub start: Start,
    /// Partitions / replication used only when this process has to create a missing topic.
    pub partitions: i32,
    pub replication: i16,
}

impl KafkaConfig {
    pub fn new(brokers: Vec<String>) -> KafkaConfig {
        KafkaConfig { brokers, ingest_topic: "reef.txns".into(), start: Start::Earliest, partitions: 3, replication: 1 }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    pub next_offset: i64,
    pub ingested: usize,
    pub duplicates: usize,
    pub rejected: usize,
}

/// What the consumer needs from the engine. Implemented over `Arc<Mutex<Engine>>` in the engine crate.
pub trait IngestSink: Send + Sync + 'static {
    fn offset(&self, topic: &str, partition: i32) -> Option<i64>;
    fn ingest(&self, topic: &str, partition: i32, msgs: Vec<(i64, Vec<u8>)>) -> Result<Progress, String>;
}

#[derive(Default)]
struct Stats {
    published: AtomicU64,
    publish_errors: AtomicU64,
    ingested: AtomicU64,
    duplicates: AtomicU64,
    rejected: AtomicU64,
    consume_errors: AtomicU64,
    offset_resets: AtomicU64,
    connected: AtomicBool,
    last_error: Mutex<Option<String>>,
    parts: Mutex<BTreeMap<i32, (i64, i64)>>, // partition -> (position, high watermark)
}

impl Stats {
    fn err(&self, what: &str, e: impl std::fmt::Display) {
        let msg = format!("{what}: {e}");
        eprintln!("reefwatch: kafka {msg}");
        *self.last_error.lock() = Some(msg);
    }
}

pub struct Stream {
    rt: Option<tokio::runtime::Runtime>,
    stop: Arc<AtomicBool>,
    stats: Arc<Stats>,
    outbox: Arc<dyn Outbox>,
    cfg: KafkaConfig,
}

fn fnv1a(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf29ce484222325u64, |h, x| (h ^ *x as u64).wrapping_mul(0x100000001b3))
}

async fn connect(cfg: &KafkaConfig) -> Result<Client, String> {
    ClientBuilder::new(cfg.brokers.clone()).client_id("reefwatch").build().await.map_err(|e| e.to_string())
}

impl Stream {
    /// Start the relay (always) and the consumer (when `sink` is given: writer instances only).
    pub fn start(cfg: KafkaConfig, outbox: Arc<dyn Outbox>, sink: Option<Arc<dyn IngestSink>>) -> Result<Stream, String> {
        let topic = cfg.ingest_topic.clone();
        Stream::start_with(cfg, outbox, sink.map(|s| (topic, s)).into_iter().collect())
    }

    /// Like [`Stream::start`] with any number of consumed topics (transactions, analytics findings, ...), each with
    /// its own sink. Offsets are kept per topic and partition by the sink.
    pub fn start_with(cfg: KafkaConfig, outbox: Arc<dyn Outbox>, sinks: Vec<(String, Arc<dyn IngestSink>)>) -> Result<Stream, String> {
        if cfg.brokers.is_empty() {
            return Err("no Kafka brokers configured".into());
        }
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("reef-kafka").enable_all().build().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Stats::default());
        rt.spawn(supervise(cfg.clone(), outbox.clone(), sinks, stop.clone(), stats.clone()));
        Ok(Stream { rt: Some(rt), stop, stats, outbox, cfg })
    }

    pub fn status(&self) -> serde_json::Value {
        let s = &self.stats;
        let parts: Vec<_> = s.parts.lock().iter().map(|(p, (pos, hw))| json!({ "partition": p, "position": pos, "high_watermark": hw, "lag": (hw - pos).max(0) })).collect();
        json!({
            "brokers": self.cfg.brokers,
            "connected": s.connected.load(Relaxed),
            "ingest_topic": self.cfg.ingest_topic,
            "consumer_partitions": parts,
            "ingested": s.ingested.load(Relaxed),
            "duplicates_skipped": s.duplicates.load(Relaxed),
            "rejected_to_dead_letter": s.rejected.load(Relaxed),
            "consume_errors": s.consume_errors.load(Relaxed),
            "offset_resets": s.offset_resets.load(Relaxed),
            "events_published": s.published.load(Relaxed),
            "publish_errors": s.publish_errors.load(Relaxed),
            "outbox_backlog": self.outbox.backlog().ok(),
            "last_error": *s.last_error.lock(),
        })
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_secs(3));
        }
    }
}

async fn supervise(cfg: KafkaConfig, outbox: Arc<dyn Outbox>, sinks: Vec<(String, Arc<dyn IngestSink>)>, stop: Arc<AtomicBool>, stats: Arc<Stats>) {
    let mut backoff = Duration::from_millis(500);
    let client = loop {
        if stop.load(Relaxed) {
            return;
        }
        match connect(&cfg).await {
            Ok(c) => break Arc::new(c),
            Err(e) => {
                stats.err("cannot reach brokers (retrying)", &e);
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(10));
            }
        }
    };
    stats.connected.store(true, Relaxed);
    for (topic, sink) in sinks {
        let mut c = cfg.clone();
        c.ingest_topic = topic;
        tokio::spawn(consumers(client.clone(), c, sink, stop.clone(), stats.clone()));
    }
    relay(client, cfg, outbox, stop, stats).await;
}

// ---------------------------------------------------------------------------------------------- relay

async fn ensure_topic(client: &Client, cfg: &KafkaConfig, name: &str) -> Result<usize, String> {
    for attempt in 0..2 {
        let topics = client.list_topics().await.map_err(|e| e.to_string())?;
        if let Some(t) = topics.iter().find(|t| t.name == name) {
            return Ok(t.partitions.len().max(1));
        }
        if attempt == 0 {
            // Another instance may create it at the same moment: "already exists" is fine, we re-list.
            let ctl = client.controller_client().map_err(|e| e.to_string())?;
            let _ = ctl.create_topic(name, cfg.partitions, cfg.replication, 5_000).await;
        }
    }
    Err(format!("topic '{name}' does not exist and could not be created"))
}

async fn relay(client: Arc<Client>, cfg: KafkaConfig, outbox: Arc<dyn Outbox>, stop: Arc<AtomicBool>, stats: Arc<Stats>) {
    let mut parts: HashMap<String, usize> = HashMap::new();
    let mut backoff = Duration::from_millis(250);
    while !stop.load(Relaxed) {
        let ob = outbox.clone();
        let pending = match tokio::task::spawn_blocking(move || ob.pending(500)).await {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => {
                stats.err("outbox read", &e);
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            Err(_) => return,
        };
        if pending.is_empty() {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        match publish(&client, &cfg, &mut parts, &pending).await {
            Ok(()) => {
                let upto = pending.iter().map(|e| e.seq).max().unwrap_or(0);
                let ob = outbox.clone();
                match tokio::task::spawn_blocking(move || ob.ack(upto)).await {
                    Ok(Ok(())) => {
                        stats.published.fetch_add(pending.len() as u64, Relaxed);
                        backoff = Duration::from_millis(250);
                    }
                    // Not acknowledged: the same events will be sent again (consumers de-duplicate on `id`).
                    Ok(Err(e)) => stats.err("outbox ack", &e),
                    Err(_) => return,
                }
            }
            Err(e) => {
                stats.publish_errors.fetch_add(1, Relaxed);
                stats.err("publish (will retry, nothing is lost)", &e);
                parts.clear();
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(10));
            }
        }
    }
}

async fn publish(client: &Client, cfg: &KafkaConfig, parts: &mut HashMap<String, usize>, events: &[Event]) -> Result<(), String> {
    let mut groups: BTreeMap<(String, i32), Vec<Record>> = BTreeMap::new();
    for e in events {
        let n = match parts.get(&e.topic) {
            Some(n) => *n,
            None => {
                let n = ensure_topic(client, cfg, &e.topic).await?;
                parts.insert(e.topic.clone(), n);
                n
            }
        };
        let p = (fnv1a(e.key.as_bytes()) % n as u64) as i32;
        let kind = e.payload.get("type").and_then(|v| v.as_str()).unwrap_or("").as_bytes().to_vec();
        let mut headers = BTreeMap::new();
        headers.insert("event-type".to_string(), kind);
        headers.insert("event-id".to_string(), e.seq.to_string().into_bytes());
        groups.entry((e.topic.clone(), p)).or_default().push(Record { key: Some(e.key.clone().into_bytes()), value: Some(serde_json::to_vec(&e.payload).map_err(|x| x.to_string())?), headers, timestamp: chrono::Utc::now() });
    }
    for ((topic, p), recs) in groups {
        let pc = client.partition_client(topic.clone(), p, UnknownTopicHandling::Retry).await.map_err(|e| e.to_string())?;
        for chunk in recs.chunks(200) {
            pc.produce(chunk.to_vec(), Compression::NoCompression).await.map_err(|e| format!("produce to {topic}/{p}: {e}"))?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------------------------------- consumer

async fn consumers(client: Arc<Client>, cfg: KafkaConfig, sink: Arc<dyn IngestSink>, stop: Arc<AtomicBool>, stats: Arc<Stats>) {
    let mut running: HashMap<i32, ()> = HashMap::new();
    while !stop.load(Relaxed) {
        match ensure_topic(&client, &cfg, &cfg.ingest_topic).await {
            Ok(_) => {
                if let Ok(topics) = client.list_topics().await {
                    if let Some(t) = topics.iter().find(|t| t.name == cfg.ingest_topic) {
                        for p in &t.partitions {
                            if running.insert(*p, ()).is_none() {
                                tokio::spawn(consume_partition(client.clone(), cfg.clone(), sink.clone(), *p, stop.clone(), stats.clone()));
                            }
                        }
                    }
                }
            }
            Err(e) => stats.err("ingest topic", &e),
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

async fn consume_partition(client: Arc<Client>, cfg: KafkaConfig, sink: Arc<dyn IngestSink>, p: i32, stop: Arc<AtomicBool>, stats: Arc<Stats>) {
    let topic = cfg.ingest_topic.clone();
    let mut backoff = Duration::from_millis(500);
    let pc = loop {
        match client.partition_client(topic.clone(), p, UnknownTopicHandling::Retry).await {
            Ok(pc) => break pc,
            Err(e) => {
                stats.err("partition client", &e);
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(10));
                if stop.load(Relaxed) {
                    return;
                }
            }
        }
    };
    let mut next = loop {
        let sink2 = sink.clone();
        let t2 = topic.clone();
        let stored = tokio::task::spawn_blocking(move || sink2.offset(&t2, p)).await.ok().flatten();
        if let Some(n) = stored {
            break n;
        }
        match pc.get_offset(if cfg.start == Start::Earliest { OffsetAt::Earliest } else { OffsetAt::Latest }).await {
            Ok(n) => break n,
            Err(e) => {
                stats.err("initial offset", &e);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    };
    let mut backoff = Duration::from_millis(250);
    while !stop.load(Relaxed) {
        match pc.fetch_records(next, 1..4_000_000, 500).await {
            Ok((recs, hw)) => {
                stats.parts.lock().insert(p, (next, hw));
                let msgs: Vec<(i64, Vec<u8>)> = recs.into_iter().filter(|r| r.offset >= next).map(|r| (r.offset, r.record.value.unwrap_or_default())).collect();
                if msgs.is_empty() {
                    continue;
                }
                let (s2, t2) = (sink.clone(), topic.clone());
                match tokio::task::spawn_blocking(move || s2.ingest(&t2, p, msgs)).await {
                    Ok(Ok(prog)) => {
                        next = prog.next_offset;
                        stats.ingested.fetch_add(prog.ingested as u64, Relaxed);
                        stats.duplicates.fetch_add(prog.duplicates as u64, Relaxed);
                        stats.rejected.fetch_add(prog.rejected as u64, Relaxed);
                        stats.parts.lock().insert(p, (next, hw));
                        backoff = Duration::from_millis(250);
                    }
                    Ok(Err(e)) => {
                        // The engine refused (storage down, or it stopped itself): do not advance; retry later.
                        stats.consume_errors.fetch_add(1, Relaxed);
                        stats.err(&format!("engine refused {topic}/{p}@{next}"), &e);
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(15));
                    }
                    Err(_) => return,
                }
            }
            Err(e) => {
                let text = e.to_string();
                if text.contains("OffsetOutOfRange") {
                    // Retention removed our position, or the topic was recreated. Restart from the earliest
                    // record; anything already applied is skipped as a duplicate.
                    stats.offset_resets.fetch_add(1, Relaxed);
                    stats.err(&format!("offset {next} out of range on {topic}/{p}; restarting from the earliest record"), &text);
                    next = pc.get_offset(OffsetAt::Earliest).await.unwrap_or(0);
                } else {
                    stats.consume_errors.fetch_add(1, Relaxed);
                    stats.err(&format!("fetch {topic}/{p}"), &text);
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(10));
                }
            }
        }
    }
}

// ------------------------------------------------------------------------------------- client helpers

/// A message read back from a topic.
#[derive(Debug, Clone)]
pub struct Message {
    pub partition: i32,
    pub offset: i64,
    pub key: Option<String>,
    pub value: Vec<u8>,
    pub headers: BTreeMap<String, String>,
}

/// Small blocking helpers for tools and tests: send one message to a topic (creating it if needed), and read a
/// whole topic from the start.
pub mod tools {
    use super::*;

    fn rt() -> Result<tokio::runtime::Runtime, String> {
        tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())
    }

    pub fn send(brokers: &[String], topic: &str, key: &str, value: &[u8]) -> Result<(), String> {
        let cfg = KafkaConfig::new(brokers.to_vec());
        rt()?.block_on(async {
            let client = connect(&cfg).await?;
            let n = ensure_topic(&client, &cfg, topic).await?;
            let p = (fnv1a(key.as_bytes()) % n as u64) as i32;
            let pc = client.partition_client(topic.to_string(), p, UnknownTopicHandling::Retry).await.map_err(|e| e.to_string())?;
            pc.produce(vec![Record { key: Some(key.as_bytes().to_vec()), value: Some(value.to_vec()), headers: BTreeMap::new(), timestamp: chrono::Utc::now() }], Compression::NoCompression).await.map_err(|e| e.to_string())?;
            Ok(())
        })
    }

    /// Everything currently in `topic`, partition by partition (empty if the topic does not exist).
    pub fn read_all(brokers: &[String], topic: &str) -> Result<Vec<Message>, String> {
        let cfg = KafkaConfig::new(brokers.to_vec());
        rt()?.block_on(async {
            let client = connect(&cfg).await?;
            let Some(t) = client.list_topics().await.map_err(|e| e.to_string())?.into_iter().find(|t| t.name == topic) else { return Ok(vec![]) };
            let mut out = vec![];
            for p in t.partitions {
                let pc = client.partition_client(topic.to_string(), p, UnknownTopicHandling::Retry).await.map_err(|e| e.to_string())?;
                let mut next = pc.get_offset(OffsetAt::Earliest).await.map_err(|e| e.to_string())?;
                let end = pc.get_offset(OffsetAt::Latest).await.map_err(|e| e.to_string())?;
                while next < end {
                    let (recs, _) = pc.fetch_records(next, 1..4_000_000, 300).await.map_err(|e| e.to_string())?;
                    if recs.is_empty() {
                        break;
                    }
                    for r in recs {
                        next = r.offset + 1;
                        out.push(Message { partition: p, offset: r.offset, key: r.record.key.map(|k| String::from_utf8_lossy(&k).into_owned()), value: r.record.value.unwrap_or_default(), headers: r.record.headers.into_iter().map(|(k, v)| (k, String::from_utf8_lossy(&v).into_owned())).collect() });
                    }
                }
            }
            Ok(out)
        })
    }
}

// ------------------------------------------------------------------------------------- analytics service

/// Settings for the standalone analytics service.
#[derive(Clone, Debug)]
pub struct AnalyticsConfig {
    pub kafka: KafkaConfig,
    /// Where findings are published (the engine consumes this topic).
    pub findings_topic: String,
    /// Seconds between graph scans.
    pub scan_every: Duration,
    pub worker: reef_analytics::worker::WorkerConfig,
}

impl AnalyticsConfig {
    pub fn new(brokers: Vec<String>) -> AnalyticsConfig {
        AnalyticsConfig { kafka: KafkaConfig::new(brokers), findings_topic: "reef.findings".into(), scan_every: Duration::from_secs(60), worker: Default::default() }
    }
}

/// Handle to a running analytics service; dropping it stops the service.
pub struct Analytics {
    rt: Option<tokio::runtime::Runtime>,
    stop: Arc<AtomicBool>,
    shared: Arc<AnalyticsShared>,
}

#[derive(Default)]
struct AnalyticsShared {
    seen: AtomicU64,
    findings: AtomicU64,
    publish_errors: AtomicU64,
    parse_errors: AtomicU64,
    scans: AtomicU64,
    connected: AtomicBool,
    last_error: Mutex<Option<String>>,
}

impl Analytics {
    /// Consume the transaction topic from the configured start (default: earliest, which rebuilds the worker's state
    /// after a restart) and publish findings. Safe to run several copies against different partitions or on its own
    /// schedule: findings are idempotent.
    pub fn start(cfg: AnalyticsConfig) -> Result<Analytics, String> {
        if cfg.kafka.brokers.is_empty() {
            return Err("no Kafka brokers configured".into());
        }
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("reef-analytics").enable_all().build().map_err(|e| e.to_string())?;
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(AnalyticsShared::default());
        rt.spawn(analytics_main(cfg, stop.clone(), shared.clone()));
        Ok(Analytics { rt: Some(rt), stop, shared })
    }

    pub fn status(&self) -> serde_json::Value {
        let s = &self.shared;
        json!({ "connected": s.connected.load(Relaxed), "transactions_seen": s.seen.load(Relaxed), "findings_published": s.findings.load(Relaxed), "graph_scans": s.scans.load(Relaxed), "publish_errors": s.publish_errors.load(Relaxed), "unreadable_messages": s.parse_errors.load(Relaxed), "last_error": *s.last_error.lock() })
    }
}

impl Drop for Analytics {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(Duration::from_secs(3));
        }
    }
}

async fn publish_findings(client: &Client, cfg: &AnalyticsConfig, parts: &mut Option<usize>, findings: &[reef_analytics::message::FindingMsg]) -> Result<(), String> {
    if findings.is_empty() {
        return Ok(());
    }
    let n = match parts {
        Some(n) => *n,
        None => {
            let n = ensure_topic(client, &cfg.kafka, &cfg.findings_topic).await?;
            *parts = Some(n);
            n
        }
    };
    let mut groups: BTreeMap<i32, Vec<Record>> = BTreeMap::new();
    for f in findings {
        let p = (fnv1a(f.account.as_bytes()) % n as u64) as i32;
        let mut headers = BTreeMap::new();
        headers.insert("finding-rule".to_string(), f.rule_id.clone().into_bytes());
        groups.entry(p).or_default().push(Record { key: Some(f.account.clone().into_bytes()), value: Some(serde_json::to_vec(f).map_err(|e| e.to_string())?), headers, timestamp: chrono::Utc::now() });
    }
    for (p, recs) in groups {
        let pc = client.partition_client(cfg.findings_topic.clone(), p, UnknownTopicHandling::Retry).await.map_err(|e| e.to_string())?;
        pc.produce(recs, Compression::NoCompression).await.map_err(|e| format!("produce to {}/{p}: {e}", cfg.findings_topic))?;
    }
    Ok(())
}

async fn analytics_main(cfg: AnalyticsConfig, stop: Arc<AtomicBool>, shared: Arc<AnalyticsShared>) {
    use reef_analytics::worker::Worker;
    let worker = Arc::new(Mutex::new(Worker::new(cfg.worker.clone())));
    let client = loop {
        if stop.load(Relaxed) {
            return;
        }
        match connect(&cfg.kafka).await {
            Ok(c) => break Arc::new(c),
            Err(e) => {
                *shared.last_error.lock() = Some(format!("cannot reach brokers (retrying): {e}"));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    };
    shared.connected.store(true, Relaxed);
    // Periodic graph analytics.
    {
        let (client, cfg, worker, stop, shared) = (client.clone(), cfg.clone(), worker.clone(), stop.clone(), shared.clone());
        tokio::spawn(async move {
            let mut parts = None;
            while !stop.load(Relaxed) {
                tokio::time::sleep(cfg.scan_every).await;
                let w = worker.clone();
                let found = tokio::task::spawn_blocking(move || w.lock().scan_graph()).await.unwrap_or_default();
                shared.scans.fetch_add(1, Relaxed);
                match publish_findings(&client, &cfg, &mut parts, &found).await {
                    Ok(()) => {
                        shared.findings.fetch_add(found.len() as u64, Relaxed);
                    }
                    Err(e) => {
                        shared.publish_errors.fetch_add(1, Relaxed);
                        *shared.last_error.lock() = Some(e);
                    }
                }
            }
        });
    }
    // One reader per partition of the transaction topic.
    let mut running: HashMap<i32, ()> = HashMap::new();
    while !stop.load(Relaxed) {
        match ensure_topic(&client, &cfg.kafka, &cfg.kafka.ingest_topic).await {
            Ok(_) => {
                if let Ok(topics) = client.list_topics().await {
                    if let Some(t) = topics.iter().find(|t| t.name == cfg.kafka.ingest_topic) {
                        for p in &t.partitions {
                            if running.insert(*p, ()).is_none() {
                                tokio::spawn(analytics_partition(client.clone(), cfg.clone(), worker.clone(), *p, stop.clone(), shared.clone()));
                            }
                        }
                    }
                }
            }
            Err(e) => *shared.last_error.lock() = Some(format!("transaction topic: {e}")),
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

async fn analytics_partition(client: Arc<Client>, cfg: AnalyticsConfig, worker: Arc<Mutex<reef_analytics::worker::Worker>>, p: i32, stop: Arc<AtomicBool>, shared: Arc<AnalyticsShared>) {
    let topic = cfg.kafka.ingest_topic.clone();
    let pc = loop {
        match client.partition_client(topic.clone(), p, UnknownTopicHandling::Retry).await {
            Ok(pc) => break pc,
            Err(e) => {
                *shared.last_error.lock() = Some(format!("partition client: {e}"));
                tokio::time::sleep(Duration::from_secs(1)).await;
                if stop.load(Relaxed) {
                    return;
                }
            }
        }
    };
    let mut next = loop {
        match pc.get_offset(if cfg.kafka.start == Start::Earliest { OffsetAt::Earliest } else { OffsetAt::Latest }).await {
            Ok(n) => break n,
            Err(e) => {
                *shared.last_error.lock() = Some(format!("initial offset: {e}"));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    };
    let (mut parts, mut backoff) = (None, Duration::from_millis(250));
    while !stop.load(Relaxed) {
        match pc.fetch_records(next, 1..4_000_000, 500).await {
            Ok((recs, _)) => {
                let recs: Vec<_> = recs.into_iter().filter(|r| r.offset >= next).collect();
                if recs.is_empty() {
                    continue;
                }
                let last = recs.last().map(|r| r.offset + 1).unwrap_or(next);
                let (w, sh) = (worker.clone(), shared.clone());
                let found = tokio::task::spawn_blocking(move || {
                    let mut out = vec![];
                    let mut w = w.lock();
                    for r in recs {
                        let v = r.record.value.unwrap_or_default();
                        let txns: Result<Vec<reef_types::Txn>, _> = match serde_json::from_slice::<serde_json::Value>(&v) {
                            Ok(x) if x.is_array() => serde_json::from_value(x),
                            Ok(x) => serde_json::from_value(x).map(|t| vec![t]),
                            Err(e) => Err(e),
                        };
                        match txns {
                            Ok(list) => {
                                for t in list {
                                    sh.seen.fetch_add(1, Relaxed);
                                    out.extend(w.on_txn(t));
                                }
                            }
                            Err(_) => {
                                sh.parse_errors.fetch_add(1, Relaxed);
                            }
                        }
                    }
                    out
                })
                .await
                .unwrap_or_default();
                match publish_findings(&client, &cfg, &mut parts, &found).await {
                    Ok(()) => {
                        shared.findings.fetch_add(found.len() as u64, Relaxed);
                        next = last;
                        backoff = Duration::from_millis(250);
                    }
                    Err(e) => {
                        // Do not advance: the batch is read and analysed again. The worker ignores repeated
                        // transactions, so those findings are only re-sent from the idempotent emitted set.
                        shared.publish_errors.fetch_add(1, Relaxed);
                        *shared.last_error.lock() = Some(format!("publish findings (will retry): {e}"));
                        parts = None;
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(10));
                    }
                }
            }
            Err(e) => {
                let text = e.to_string();
                if text.contains("OffsetOutOfRange") {
                    next = pc.get_offset(OffsetAt::Earliest).await.unwrap_or(0);
                } else {
                    *shared.last_error.lock() = Some(format!("fetch {topic}/{p}: {text}"));
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(10));
                }
            }
        }
    }
}
