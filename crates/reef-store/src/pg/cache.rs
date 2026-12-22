//! Redis cache-aside with whole-namespace invalidation.
//!
//! Every cached value lives under `{prefix}c:{version}:{key}`. A committed write bumps `{prefix}ver`, which
//! orphans all older entries at once (they expire on their TTL), and records the write's WAL position in
//! `{prefix}lsn` so any instance, including read-only ones, can refuse replicas that are behind it.
//! Redis is never required: on any error, timeout, or open circuit the caller just reads the database.
use super::PgConfig;
use parking_lot::Mutex;
use redis::aio::ConnectionManager;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

const OP_TIMEOUT: Duration = Duration::from_millis(250);
const TRIP_AFTER: u32 = 3;
const COOL_OFF: Duration = Duration::from_secs(5);

const LOOKUP: &str = r#"
local v = redis.call('GET', KEYS[1]); if not v then v = '0' end
local l = redis.call('GET', KEYS[2]); if not l then l = '0' end
local val = redis.call('GET', ARGV[1] .. 'c:' .. v .. ':' .. ARGV[2])
if not val then val = '' end
return {v, l, val}
"#;

const BUMP: &str = r#"
redis.call('INCR', KEYS[1])
local cur = tonumber(redis.call('GET', KEYS[2]) or '0')
if tonumber(ARGV[1]) > cur then redis.call('SET', KEYS[2], ARGV[1]) end
return 1
"#;

pub struct Lookup {
    pub version: String,
    /// WAL position (as of the newest write any instance has recorded) a reader must have replayed.
    pub lsn: u64,
    pub value: Option<Vec<u8>>,
}

#[derive(Default)]
struct Counters {
    hits: AtomicU64,
    misses: AtomicU64,
    errors: AtomicU64,
    skipped: AtomicU64,
    bumps: AtomicU64,
}

#[derive(Default)]
struct Breaker {
    fails: u32,
    open_until: Option<Instant>,
}

pub struct Cache {
    client: Option<redis::Client>,
    conn: tokio::sync::Mutex<Option<ConnectionManager>>,
    prefix: String,
    ttl: Duration,
    breaker: Mutex<Breaker>,
    c: Counters,
    url: String,
}

impl Cache {
    pub fn new(url: &str, cfg: &PgConfig) -> std::sync::Arc<Cache> {
        let client = redis::Client::open(url).map_err(|e| eprintln!("reefwatch: redis url rejected, caching disabled: {e}")).ok();
        std::sync::Arc::new(Cache { client, conn: tokio::sync::Mutex::new(None), prefix: cfg.key_prefix.clone(), ttl: cfg.cache_ttl, breaker: Mutex::new(Breaker::default()), c: Counters::default(), url: super::redact(url) })
    }

    fn open(&self) -> bool {
        let mut b = self.breaker.lock();
        match b.open_until {
            Some(t) if Instant::now() < t => false,
            Some(_) => {
                b.open_until = None; // half-open: let one attempt through
                true
            }
            None => true,
        }
    }
    fn ok(&self) {
        let mut b = self.breaker.lock();
        b.fails = 0;
        b.open_until = None;
    }
    fn fail(&self, what: &str, e: &str) {
        self.c.errors.fetch_add(1, Relaxed);
        let mut b = self.breaker.lock();
        b.fails += 1;
        if b.fails >= TRIP_AFTER || b.open_until.is_some() {
            if b.open_until.is_none() {
                eprintln!("reefwatch: redis {what} failing ({e}); serving from the database for {}s", COOL_OFF.as_secs());
            }
            b.open_until = Some(Instant::now() + COOL_OFF);
        }
    }

    async fn conn(&self) -> Result<ConnectionManager, String> {
        let mut g = self.conn.lock().await;
        if let Some(c) = g.as_ref() {
            return Ok(c.clone());
        }
        let client = self.client.as_ref().ok_or("no client")?;
        let c = tokio::time::timeout(OP_TIMEOUT * 4, ConnectionManager::new(client.clone())).await.map_err(|_| "connect timed out".to_string())?.map_err(|e| e.to_string())?;
        *g = Some(c.clone());
        Ok(c)
    }

    /// Look a key up. `None` means Redis is unavailable (the caller must not try to store either).
    pub async fn lookup(&self, key: &str) -> Option<Lookup> {
        if !self.open() {
            self.c.skipped.fetch_add(1, Relaxed);
            return None;
        }
        let run = async {
            let mut c = self.conn().await?;
            let inv = redis::Script::new(LOOKUP).key(format!("{}ver", self.prefix)).key(format!("{}lsn", self.prefix)).arg(&self.prefix).arg(key).invoke_async::<(String, String, Vec<u8>)>(&mut c).await.map_err(|e| e.to_string())?;
            Ok::<_, String>(inv)
        };
        match tokio::time::timeout(OP_TIMEOUT, run).await {
            Ok(Ok((version, lsn, val))) => {
                self.ok();
                let hit = !val.is_empty();
                if hit {
                    self.c.hits.fetch_add(1, Relaxed);
                } else {
                    self.c.misses.fetch_add(1, Relaxed);
                }
                Some(Lookup { version, lsn: lsn.parse().unwrap_or(0), value: hit.then_some(val) })
            }
            Ok(Err(e)) => {
                self.fail("lookup", &e);
                None
            }
            Err(_) => {
                self.fail("lookup", "timeout");
                None
            }
        }
    }

    /// Store under the version that was read *before* the database read, so a write that lands in between
    /// can only orphan this entry, never leave stale data visible.
    pub async fn store(&self, version: &str, key: &str, value: &[u8]) {
        if !self.open() {
            return;
        }
        let run = async {
            let mut c = self.conn().await?;
            redis::cmd("SET").arg(format!("{}c:{version}:{key}", self.prefix)).arg(value).arg("EX").arg(self.ttl.as_secs().max(1)).query_async::<()>(&mut c).await.map_err(|e| e.to_string())
        };
        match tokio::time::timeout(OP_TIMEOUT, run).await {
            Ok(Ok(())) => self.ok(),
            Ok(Err(e)) => self.fail("store", &e),
            Err(_) => self.fail("store", "timeout"),
        }
    }

    /// Invalidate everything and publish the write's WAL position. Best effort: if this fails, entries
    /// simply live out their TTL, and the writer's own router still enforces read-your-writes locally.
    pub async fn bump(&self, lsn: u64) {
        self.c.bumps.fetch_add(1, Relaxed);
        if !self.open() {
            return;
        }
        let run = async {
            let mut c = self.conn().await?;
            redis::Script::new(BUMP).key(format!("{}ver", self.prefix)).key(format!("{}lsn", self.prefix)).arg(lsn).invoke_async::<i64>(&mut c).await.map_err(|e| e.to_string())
        };
        match tokio::time::timeout(OP_TIMEOUT, run).await {
            Ok(Ok(_)) => self.ok(),
            Ok(Err(e)) => self.fail("invalidate", &e),
            Err(_) => self.fail("invalidate", "timeout"),
        }
    }

    pub fn status(&self) -> serde_json::Value {
        let open = self.breaker.lock().open_until.is_some_and(|t| Instant::now() < t);
        json!({ "url": self.url, "circuit_open": open, "ttl_secs": self.ttl.as_secs(), "hits": self.c.hits.load(Relaxed), "misses": self.c.misses.load(Relaxed), "errors": self.c.errors.load(Relaxed), "skipped_while_down": self.c.skipped.load(Relaxed), "invalidations": self.c.bumps.load(Relaxed) })
    }
}
