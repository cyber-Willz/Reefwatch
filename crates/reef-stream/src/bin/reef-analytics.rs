//! Standalone analytics service: reads the transaction topic, publishes loop, fan-out and graph-cycle findings.
//! usage: reef-analytics --kafka-brokers h:9092[,h2:9092] [--txn-topic reef.txns] [--findings-topic reef.findings]
//!                       [--start earliest|latest] [--scan-every-secs 60] [--scan-days 30] [--no-loops] [--no-fan-out]
use reef_stream::{Analytics, AnalyticsConfig, Start};
use std::time::Duration;

fn usage() -> ! {
    eprintln!("usage: reef-analytics --kafka-brokers host:9092[,..] [--txn-topic T] [--findings-topic T] [--start earliest|latest] [--scan-every-secs N] [--scan-days N] [--no-loops] [--no-fan-out]");
    std::process::exit(2)
}

fn main() {
    let mut brokers: Vec<String> = std::env::var("KAFKA_BROKERS").map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
    let mut cfg = AnalyticsConfig::new(vec![]);
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--kafka-brokers" => brokers = a.next().unwrap_or_else(|| usage()).split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
            "--txn-topic" => cfg.kafka.ingest_topic = a.next().unwrap_or_else(|| usage()),
            "--findings-topic" => cfg.findings_topic = a.next().unwrap_or_else(|| usage()),
            "--start" => cfg.kafka.start = if a.next().unwrap_or_else(|| usage()) == "latest" { Start::Latest } else { Start::Earliest },
            "--scan-every-secs" => cfg.scan_every = Duration::from_secs(a.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage())),
            "--scan-days" => cfg.worker.scan_days = a.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--no-loops" => cfg.worker.loops = false,
            "--no-fan-out" => cfg.worker.fan_out = false,
            _ => usage(),
        }
    }
    cfg.kafka.brokers = brokers;
    let svc = match Analytics::start(cfg) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("reef-analytics: {e}");
            std::process::exit(2);
        }
    };
    loop {
        std::thread::sleep(Duration::from_secs(30));
        eprintln!("reef-analytics: {}", svc.status());
    }
}
