//! PostgreSQL (SeaORM) backend: one writer on the primary, reads from streaming replicas with
//! read-your-writes protection, and an optional Redis cache in front of the read model.
mod cache;
pub mod entities;
mod migration;
mod reads;
mod router;
mod store;

pub use cache::Cache;
pub use migration::Migrator;
pub use reads::PgReads;
pub use router::{Router, Source};
pub use store::{PgOutbox, PgStore};

use crate::StoreError;
use sea_orm::{ConnectOptions, Database, DatabaseConnection, DbErr};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct PgConfig {
    pub primary_url: String,
    pub replica_urls: Vec<String>,
    pub redis_url: Option<String>,
    /// Most recent transactions the writer loads into memory at start-up (the engine's working window).
    pub window_rows: u64,
    pub max_conns: u32,
    pub cache_ttl: Duration,
    pub health_interval: Duration,
    /// A replica further behind than this (bytes of WAL) is not used for reads.
    pub max_lag_bytes: u64,
    pub key_prefix: String,
}

impl PgConfig {
    pub fn new(primary_url: impl Into<String>) -> PgConfig {
        PgConfig {
            primary_url: primary_url.into(),
            replica_urls: vec![],
            redis_url: None,
            window_rows: 200_000,
            max_conns: 8,
            cache_ttl: Duration::from_secs(15),
            health_interval: Duration::from_millis(1000),
            max_lag_bytes: 64 << 20,
            key_prefix: "reef:".into(),
        }
    }
}

pub(crate) fn db_err(e: DbErr) -> StoreError {
    let s = e.to_string();
    if s.contains("duplicate key") || s.contains("23505") {
        StoreError::Conflict(s)
    } else {
        StoreError::Db(s)
    }
}

pub(crate) async fn connect(url: &str, max: u32) -> Result<DatabaseConnection, DbErr> {
    let mut o = ConnectOptions::new(url.to_string());
    o.max_connections(max).min_connections(0).connect_timeout(Duration::from_secs(5)).acquire_timeout(Duration::from_secs(5)).sqlx_logging(false);
    Database::connect(o).await
}

/// `postgres://user:secret@host/db` → `postgres://user:***@host/db`, for status pages and logs.
pub fn redact(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(i), Some(at)) if at > i => {
            let (scheme, rest) = url.split_at(i + 3);
            let creds_end = at - (i + 3);
            let creds = &rest[..creds_end];
            let Some((user, _)) = creds.split_once(':') else { return url.to_string() };
            format!("{scheme}{user}:***{}", &rest[creds_end..])
        }
        _ => url.to_string(),
    }
}

/// `16/B374D848` → 64-bit WAL position.
pub fn parse_lsn(s: &str) -> Option<u64> {
    let (hi, lo) = s.trim().split_once('/')?;
    Some((u64::from_str_radix(hi, 16).ok()? << 32) | u64::from_str_radix(lo, 16).ok()?)
}

/// Shared handles: the runtime that drives all async I/O, the router, and the cache.
pub struct Pg {
    pub rt: Arc<tokio::runtime::Runtime>,
    pub router: Arc<Router>,
    pub cache: Option<Arc<Cache>>,
    pub cfg: PgConfig,
}

impl Pg {
    /// Connect to the primary (required), replicas (lazy: a down replica is retried in the background) and
    /// Redis (optional: failure only disables caching).
    pub fn connect(cfg: PgConfig) -> Result<Arc<Pg>, StoreError> {
        let rt = Arc::new(tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("reef-pg").enable_all().build().map_err(|e| StoreError::Io(e.to_string()))?);
        let primary = rt.block_on(connect(&cfg.primary_url, cfg.max_conns)).map_err(|e| StoreError::Db(format!("cannot connect to primary {}: {e}", redact(&cfg.primary_url))))?;
        let router = Router::start(&rt, primary, &cfg);
        let cache = cfg.redis_url.as_deref().map(|u| Cache::new(u, &cfg));
        Ok(Arc::new(Pg { rt, router, cache, cfg }))
    }

    /// The read model every instance (writer or read-only) serves list/detail queries from.
    pub fn reads(self: &Arc<Pg>) -> PgReads {
        PgReads::new(self.clone())
    }

    /// Verify the schema exists without changing anything (for read-only instances).
    pub fn require_schema(&self) -> Result<(), StoreError> {
        use sea_orm::ConnectionTrait;
        let db = self.router.primary().clone();
        self.rt.block_on(async move { db.execute_unprepared("SELECT 1 FROM reef_meta LIMIT 1").await }).map(|_| ()).map_err(|_| StoreError::Db("schema not found on the primary: start the writer instance first (it runs the migrations)".into()))
    }

    /// Run one SQL statement on the primary. For operators' maintenance and for fault-injection in tests.
    pub fn exec_on_primary(&self, sql: &str) -> Result<(), StoreError> {
        use sea_orm::ConnectionTrait;
        let db = self.router.primary().clone();
        let sql = sql.to_string();
        self.rt.block_on(async move { db.execute_unprepared(&sql).await }).map(|_| ()).map_err(db_err)
    }

    /// Block until `url` accepts connections (used to wait for a replica to replay a new database).
    pub fn wait_until_reachable(&self, url: &str, secs: u64) -> bool {
        let end = std::time::Instant::now() + Duration::from_secs(secs);
        while std::time::Instant::now() < end {
            if self.rt.block_on(connect(url, 1)).is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn redacts_passwords_but_keeps_user_and_host() {
        assert_eq!(redact("postgres://reef:s3cret@db:5432/x"), "postgres://reef:***@db:5432/x");
        assert_eq!(redact("postgres://reef@db/x"), "postgres://reef@db/x");
        assert_eq!(redact("redis://:pw@cache:6379"), "redis://:***@cache:6379");
    }
    #[test]
    fn parses_wal_positions() {
        assert_eq!(parse_lsn("0/10"), Some(16));
        assert_eq!(parse_lsn("16/B374D848"), Some((0x16u64 << 32) | 0xB374D848));
        assert_eq!(parse_lsn("garbage"), None);
    }
}
