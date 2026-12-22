use reef_engine::api::{parse_tokens, serve, ApiConfig};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn usage() -> ! {
    eprintln!("usage: reefwatch --dir <data dir> [--addr 127.0.0.1:8080] [--ui-dir <built front end folder>] [--dev] [--seed-demo]\n                 [--database-url <postgres url>] [--replica-url <url>]... [--redis-url <url>] [--read-only] [--window-rows N]\n                 [--kafka-brokers h:9092,...] [--kafka-ingest-topic reef.txns] [--kafka-start earliest|latest] [--kafka-partitions 3] [--event-prefix reef.]\n                 [--async-analytics] [--kafka-findings-topic reef.findings]  (loop/fan-out/graph cycles computed by `reef-analytics` workers)\n                 [--s3-endpoint http://host:9000] [--s3-bucket reefwatch] [--s3-region us-east-1] [--s3-create-bucket]\n\nenv: REEF_TOKENS='token=actor:role;...' (tokens >= 24 chars; roles analyst|officer|admin)\n     AIOS_AUDIT_KEY  (>= 32 bytes; required unless --dev)\n     DATABASE_URL, REPLICA_URLS (comma separated), REDIS_URL, KAFKA_BROKERS, S3_ENDPOINT, S3_BUCKET, S3_REGION  (preferred over flags: flags show up in `ps`)\n     S3_ACCESS_KEY, S3_SECRET_KEY  (environment only)\n\nWithout --database-url the engine stores data under --dir (file backend). With it, business data lives in\nPostgreSQL (one writer holds an advisory lock; start extra instances with --read-only), and list/detail\nreads come from replicas through the Redis cache. Needs a build with --features postgres.");
    std::process::exit(2)
}

fn fatal<T, E: std::fmt::Display>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => {
            eprintln!("cannot start ({what}): {e}");
            std::process::exit(1)
        }
    }
}

fn main() {
    let mut dir: Option<PathBuf> = None;
    let mut addr = "127.0.0.1:8080".to_string();
    let mut ui: Option<PathBuf> = None;
    let (mut dev, mut seed, mut read_only) = (false, false, false);
    let mut db_url = std::env::var("DATABASE_URL").ok();
    let mut replicas: Vec<String> = std::env::var("REPLICA_URLS").map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
    let mut redis_url = std::env::var("REDIS_URL").ok();
    let mut window: Option<u64> = None;
    let mut kafka_brokers: Vec<String> = std::env::var("KAFKA_BROKERS").map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
    let (mut kafka_topic, mut kafka_start, mut kafka_parts) = ("reef.txns".to_string(), "earliest".to_string(), 3i32);
    let mut event_prefix = "reef.".to_string();
    let (mut async_analytics, mut findings_topic) = (false, "reef.findings".to_string());
    let mut s3_endpoint = std::env::var("S3_ENDPOINT").ok();
    let mut s3_bucket = std::env::var("S3_BUCKET").unwrap_or_else(|_| "reefwatch".into());
    let mut s3_region = std::env::var("S3_REGION").unwrap_or_else(|_| "us-east-1".into());
    let mut s3_create = false;
    let mut a = std::env::args().skip(1);
    while let Some(x) = a.next() {
        match x.as_str() {
            "--dir" => dir = a.next().map(PathBuf::from),
            "--addr" => addr = a.next().unwrap_or_else(|| usage()),
            "--ui-dir" => ui = a.next().map(PathBuf::from),
            "--dev" => dev = true,
            "--seed-demo" => seed = true,
            "--read-only" => read_only = true,
            "--database-url" => db_url = a.next(),
            "--replica-url" => replicas.push(a.next().unwrap_or_else(|| usage())),
            "--redis-url" => redis_url = a.next(),
            "--window-rows" => window = a.next().and_then(|v| v.parse().ok()),
            "--kafka-brokers" => kafka_brokers = a.next().unwrap_or_else(|| usage()).split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect(),
            "--kafka-ingest-topic" => kafka_topic = a.next().unwrap_or_else(|| usage()),
            "--kafka-start" => kafka_start = a.next().unwrap_or_else(|| usage()),
            "--kafka-partitions" => kafka_parts = a.next().and_then(|v| v.parse().ok()).unwrap_or_else(|| usage()),
            "--async-analytics" => async_analytics = true,
            "--kafka-findings-topic" => findings_topic = a.next().unwrap_or_else(|| usage()),
            "--event-prefix" => event_prefix = a.next().unwrap_or_else(|| usage()),
            "--s3-endpoint" => s3_endpoint = a.next(),
            "--s3-bucket" => s3_bucket = a.next().unwrap_or_else(|| usage()),
            "--s3-region" => s3_region = a.next().unwrap_or_else(|| usage()),
            "--s3-create-bucket" => s3_create = true,
            _ => usage(),
        }
    }
    if read_only && db_url.is_none() {
        eprintln!("refusing: --read-only needs --database-url (there is no engine to serve from)");
        std::process::exit(2);
    }
    if read_only && seed {
        eprintln!("refusing: --read-only cannot seed demo data");
        std::process::exit(2);
    }
    if dir.is_none() && !read_only {
        usage()
    }
    if read_only && (!kafka_brokers.is_empty() || s3_endpoint.is_some()) {
        eprintln!("refusing: Kafka and object storage belong to the writer instance, not a --read-only one");
        std::process::exit(2);
    }
    if !["earliest", "latest"].contains(&kafka_start.as_str()) {
        eprintln!("refusing: --kafka-start must be earliest or latest");
        std::process::exit(2);
    }

    if dev && !(addr.starts_with("127.0.0.1:") || addr.starts_with("localhost:") || addr.starts_with("[::1]:")) {
        eprintln!("refusing: --dev trusts identity headers and may only bind a loopback address");
        std::process::exit(2);
    }
    let key = std::env::var("AIOS_AUDIT_KEY").unwrap_or_default();
    if !dev && key.len() < 32 {
        eprintln!("refusing: set AIOS_AUDIT_KEY to at least 32 bytes (the audit chain is only as strong as its key)");
        std::process::exit(2);
    }
    let tokens = match std::env::var("REEF_TOKENS") {
        Ok(s) => match parse_tokens(&s) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("REEF_TOKENS: {e}");
                std::process::exit(2)
            }
        },
        Err(_) if dev => vec![],
        Err(_) => {
            eprintln!("refusing: REEF_TOKENS is not set");
            std::process::exit(2)
        }
    };
    // Storage: files under --dir, or PostgreSQL (+ replicas + Redis).
    let mut reads: Option<Arc<dyn reef_engine::store::ReadModel>> = None;
    let mut outbox: Option<Arc<dyn reef_engine::store::Outbox>> = None;
    let engine: Option<reef_engine::Engine> = if let Some(url) = db_url {
        #[cfg(feature = "postgres")]
        {
            use reef_engine::store::pg::{Pg, PgConfig, PgStore};
            let mut c = PgConfig::new(url);
            c.replica_urls = replicas;
            c.redis_url = redis_url;
            if let Some(w) = window {
                c.window_rows = w;
            }
            let pg = fatal(Pg::connect(c), "database");
            reads = Some(Arc::new(pg.reads()));
            if read_only {
                fatal(pg.require_schema(), "database schema");
                None
            } else {
                let dir = dir.as_ref().expect("checked above");
                fatal(std::fs::create_dir_all(dir), "data dir");
                outbox = Some(Arc::new(reef_engine::store::pg::PgOutbox::new(pg.clone())));
                let st = fatal(PgStore::open(pg), "writer lock / migrations");
                Some(fatal(reef_engine::open_with_store(dir, Box::new(st)), "engine"))
            }
        }
        #[cfg(not(feature = "postgres"))]
        {
            let _ = (url, &replicas, &redis_url, window);
            eprintln!("this binary was built without PostgreSQL support: rebuild with `cargo build --release -p reef-engine --features postgres`");
            std::process::exit(2)
        }
    } else {
        if !replicas.is_empty() || redis_url.is_some() {
            eprintln!("refusing: replicas and Redis only apply together with --database-url");
            std::process::exit(2);
        }
        let d = dir.as_ref().expect("checked above");
        outbox = Some(Arc::new(reef_engine::store::FileOutbox::new(d)));
        Some(fatal(reef_engine::open(d), "engine"))
    };
    let mut engine = engine;

    // Without an S3 server, evidence and exports are kept as files next to the data (`<dir>/blobs`).
    if s3_endpoint.is_none() {
        if let Some(e) = engine.as_mut() {
            let blob_dir = dir.as_ref().map(|d| d.join("blobs")).unwrap_or_else(|| PathBuf::from("blobs"));
            e.set_blobs(Arc::new(fatal(reef_store::FsBlobs::new(blob_dir), "object storage")));
        }
    }
    // Object storage (RustFS or any S3-compatible server): evidence, case exports, audit archives.
    if let (Some(endpoint), Some(e)) = (s3_endpoint.clone(), engine.as_mut()) {
        #[cfg(feature = "rustfs")]
        {
            let (ak, sk) = (std::env::var("S3_ACCESS_KEY").unwrap_or_default(), std::env::var("S3_SECRET_KEY").unwrap_or_default());
            if ak.is_empty() || sk.is_empty() {
                eprintln!("refusing: set S3_ACCESS_KEY and S3_SECRET_KEY in the environment (they are not accepted as flags)");
                std::process::exit(2);
            }
            let cfg = reef_blob::S3Config { endpoint, bucket: s3_bucket.clone(), access_key: ak, secret_key: sk, region: s3_region.clone(), create_bucket: s3_create };
            e.set_blobs(Arc::new(fatal(reef_blob::S3Blobs::connect(cfg), "object storage")));
        }
        #[cfg(not(feature = "rustfs"))]
        {
            let _ = (endpoint, &s3_bucket, &s3_region, s3_create, &e);
            eprintln!("this binary was built without object storage support: rebuild with `--features rustfs`");
            std::process::exit(2);
        }
    }
    if !kafka_brokers.is_empty() {
        if let Some(e) = engine.as_mut() {
            e.enable_events(&event_prefix);
        }
    }
    let engine = engine.map(|e| Arc::new(Mutex::new(e)));

    // Kafka: consume transactions, publish alerts and decisions. Held until exit.
    let mut stream_status: Option<Arc<dyn Fn() -> serde_json::Value + Send + Sync>> = None;
    #[cfg(feature = "kafka")]
    let _stream_guard = if !kafka_brokers.is_empty() {
        let (Some(eng), Some(ob)) = (engine.clone(), outbox.clone()) else {
            eprintln!("refusing: Kafka needs a writer instance with a durable outbox");
            std::process::exit(2);
        };
        let mut kc = reef_stream::KafkaConfig::new(kafka_brokers.clone());
        kc.ingest_topic = kafka_topic.clone();
        kc.partitions = kafka_parts;
        kc.start = if kafka_start == "latest" { reef_stream::Start::Latest } else { reef_stream::Start::Earliest };
        let mut sinks: Vec<(String, Arc<dyn reef_stream::IngestSink>)> = vec![(kafka_topic.clone(), Arc::new(reef_engine::stream::EngineSink(eng.clone())))];
        if async_analytics {
            eng.lock().unwrap_or_else(|p| p.into_inner()).set_async_analytics(true);
            sinks.push((findings_topic.clone(), Arc::new(reef_engine::stream::FindingsSink(eng.clone()))));
        }
        let s = Arc::new(fatal(reef_stream::Stream::start_with(kc, ob, sinks), "kafka"));
        let s2 = s.clone();
        stream_status = Some(Arc::new(move || s2.status()));
        Some(s)
    } else {
        None
    };
    #[cfg(not(feature = "kafka"))]
    if !kafka_brokers.is_empty() {
        let _ = (&kafka_topic, &kafka_start, kafka_parts, &outbox, async_analytics, &findings_topic);
        eprintln!("this binary was built without Kafka support: rebuild with `--features kafka`");
        std::process::exit(2);
    }
    if seed {
        let actor = reef_engine::Actor { name: "seed".into(), role: reef_types::Role::Admin };
        if let Some(e) = &engine {
            match e.lock().unwrap().seed_demo(&actor) {
                Ok(n) => eprintln!("seeded {n} synthetic transactions"),
                Err(e) => eprintln!("seed skipped: {e}"),
            }
        }
    }
    eprintln!("Reefwatch listening on http://{addr}{}", if dev { "  [DEV MODE: identity headers trusted]" } else { "" });
    let cfg = Arc::new(ApiConfig { tokens, dev, ui_dir: ui, reads, read_only, stream: stream_status });
    if let Err(e) = serve(engine, cfg, &addr, 4) {
        eprintln!("server error: {e}");
        std::process::exit(1);
    }
}
