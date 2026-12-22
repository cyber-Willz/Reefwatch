//! Primary/replica routing. Reads go to a healthy replica that has replayed at least the WAL position of the
//! last write the caller must see; otherwise they fall back to the primary.
use super::{connect, parse_lsn, redact, PgConfig};
use parking_lot::{Mutex, RwLock};
use sea_orm::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use serde_json::json;
use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Primary,
    Replica(usize),
}

#[derive(Default, Clone)]
struct ReplicaState {
    healthy: bool,
    replay_lsn: u64,
    lag_bytes: u64,
    last_err: Option<String>,
}

struct Replica {
    url: String,
    max_conns: u32,
    conn: RwLock<Option<DatabaseConnection>>,
    st: Mutex<ReplicaState>,
}

#[derive(Default)]
struct Metrics {
    replica_reads: AtomicU64,
    primary_reads: AtomicU64,
    ryw_fallbacks: AtomicU64,
    health_fallbacks: AtomicU64,
    replica_errors: AtomicU64,
}

pub struct Router {
    primary: DatabaseConnection,
    replicas: Vec<Replica>,
    last_write_lsn: AtomicU64,
    rr: AtomicUsize,
    max_lag: u64,
    m: Metrics,
}

fn one_text(row: Option<sea_orm::QueryResult>, col: &str) -> Option<String> {
    row?.try_get::<String>("", col).ok()
}

impl Router {
    pub(super) fn start(rt: &tokio::runtime::Runtime, primary: DatabaseConnection, cfg: &PgConfig) -> Arc<Router> {
        let replicas = cfg.replica_urls.iter().map(|u| Replica { url: u.clone(), max_conns: cfg.max_conns, conn: RwLock::new(None), st: Mutex::new(ReplicaState::default()) }).collect();
        let r = Arc::new(Router { primary, replicas, last_write_lsn: AtomicU64::new(0), rr: AtomicUsize::new(0), max_lag: cfg.max_lag_bytes, m: Metrics::default() });
        if !r.replicas.is_empty() {
            // First pass runs now so the first request already knows which replicas are usable.
            rt.block_on(r.health_pass());
            let (me, every) = (r.clone(), cfg.health_interval);
            rt.spawn(async move {
                loop {
                    tokio::time::sleep(every).await;
                    me.health_pass().await;
                }
            });
        }
        r
    }

    pub fn primary(&self) -> &DatabaseConnection {
        &self.primary
    }

    /// Record the WAL position of a committed write (called by the writer).
    pub fn note_write(&self, lsn: u64) {
        self.last_write_lsn.fetch_max(lsn, Relaxed);
    }
    pub fn last_write_lsn(&self) -> u64 {
        self.last_write_lsn.load(Relaxed)
    }

    async fn health_pass(&self) {
        let primary_lsn = one_text(self.primary.query_one(Statement::from_string(DbBackend::Postgres, "SELECT pg_current_wal_lsn()::text AS v")).await.ok().flatten(), "v").and_then(|s| parse_lsn(&s));
        for (i, r) in self.replicas.iter().enumerate() {
            let conn = r.conn.read().clone();
            let conn = match conn {
                Some(c) => c,
                None => match connect(&r.url, r.max_conns).await {
                    Ok(c) => {
                        *r.conn.write() = Some(c.clone());
                        c
                    }
                    Err(e) => {
                        *r.st.lock() = ReplicaState { healthy: false, last_err: Some(format!("connect: {e}")), ..Default::default() };
                        continue;
                    }
                },
            };
            let q = Statement::from_string(DbBackend::Postgres, "SELECT pg_is_in_recovery() AS rec, COALESCE(pg_last_wal_replay_lsn()::text, '') AS lsn");
            let res = tokio::time::timeout(Duration::from_secs(3), conn.query_one(q)).await;
            let mut st = r.st.lock();
            match res {
                Ok(Ok(Some(row))) => {
                    let rec: bool = row.try_get("", "rec").unwrap_or(false);
                    let lsn = row.try_get::<String>("", "lsn").ok().and_then(|s| parse_lsn(&s)).unwrap_or(0);
                    let lag = primary_lsn.map(|p| p.saturating_sub(lsn)).unwrap_or(0);
                    st.replay_lsn = lsn;
                    st.lag_bytes = lag;
                    if !rec {
                        st.healthy = false;
                        st.last_err = Some("not a standby (pg_is_in_recovery() is false); refusing to treat it as a replica".into());
                    } else if lag > self.max_lag {
                        st.healthy = false;
                        st.last_err = Some(format!("lagging {lag} bytes (limit {})", self.max_lag));
                    } else {
                        st.healthy = true;
                        st.last_err = None;
                    }
                }
                Ok(Ok(None)) => {
                    st.healthy = false;
                    st.last_err = Some("empty health reply".into());
                }
                Ok(Err(e)) => {
                    st.healthy = false;
                    st.last_err = Some(e.to_string());
                    // Drop the pool so a restarted replica gets fresh connections.
                    drop(st);
                    *r.conn.write() = None;
                    let _ = i;
                }
                Err(_) => {
                    st.healthy = false;
                    st.last_err = Some("health check timed out".into());
                }
            }
        }
    }

    fn mark_bad(&self, i: usize, why: &str) {
        let mut st = self.replicas[i].st.lock();
        st.healthy = false;
        st.last_err = Some(why.to_string());
    }

    /// Choose a connection for a read that must reflect every write up to `min_lsn` (0 = no requirement).
    async fn pick(&self, min_lsn: u64) -> (DatabaseConnection, Source) {
        let n = self.replicas.len();
        let mut lag_skipped = false;
        let mut unhealthy_skipped = false;
        if n > 0 {
            let start = self.rr.fetch_add(1, Relaxed);
            for k in 0..n {
                let i = (start + k) % n;
                let r = &self.replicas[i];
                let (healthy, mut replay) = {
                    let s = r.st.lock();
                    (s.healthy, s.replay_lsn)
                };
                let Some(conn) = r.conn.read().clone() else {
                    unhealthy_skipped = true;
                    continue;
                };
                if !healthy {
                    unhealthy_skipped = true;
                    continue;
                }
                if replay < min_lsn {
                    // The cached position is up to one health interval old: ask the replica itself.
                    let q = Statement::from_string(DbBackend::Postgres, "SELECT COALESCE(pg_last_wal_replay_lsn()::text, '') AS v");
                    if let Ok(Ok(row)) = tokio::time::timeout(Duration::from_secs(2), conn.query_one(q)).await {
                        if let Some(l) = one_text(row, "v").and_then(|s| parse_lsn(&s)) {
                            replay = l;
                            r.st.lock().replay_lsn = l;
                        }
                    }
                }
                if replay >= min_lsn {
                    return (conn, Source::Replica(i));
                }
                lag_skipped = true;
            }
            if lag_skipped {
                self.m.ryw_fallbacks.fetch_add(1, Relaxed);
            } else if unhealthy_skipped {
                self.m.health_fallbacks.fetch_add(1, Relaxed);
            }
        }
        (self.primary.clone(), Source::Primary)
    }

    /// Run a read on a replica that has caught up to `min_lsn`, retrying once on the primary if the replica
    /// errors. Returns where the data came from.
    pub async fn read<T, F, Fut>(&self, min_lsn: u64, f: F) -> Result<(T, Source), DbErr>
    where
        F: Fn(DatabaseConnection) -> Fut,
        Fut: Future<Output = Result<T, DbErr>>,
    {
        let (conn, src) = self.pick(min_lsn).await;
        match src {
            Source::Replica(i) => match f(conn).await {
                Ok(v) => {
                    self.m.replica_reads.fetch_add(1, Relaxed);
                    Ok((v, src))
                }
                Err(e) => {
                    self.m.replica_errors.fetch_add(1, Relaxed);
                    self.mark_bad(i, &e.to_string());
                    let v = f(self.primary.clone()).await?;
                    self.m.primary_reads.fetch_add(1, Relaxed);
                    Ok((v, Source::Primary))
                }
            },
            Source::Primary => {
                let v = f(conn).await?;
                self.m.primary_reads.fetch_add(1, Relaxed);
                Ok((v, Source::Primary))
            }
        }
    }

    pub fn status(&self) -> serde_json::Value {
        let reps: Vec<_> = self
            .replicas
            .iter()
            .map(|r| {
                let s = r.st.lock().clone();
                json!({ "url": redact(&r.url), "healthy": s.healthy, "replay_lsn": s.replay_lsn, "lag_bytes": s.lag_bytes, "last_error": s.last_err })
            })
            .collect();
        json!({
            "replicas": reps,
            "last_write_lsn": self.last_write_lsn(),
            "reads_from_replica": self.m.replica_reads.load(Relaxed),
            "reads_from_primary": self.m.primary_reads.load(Relaxed),
            "fallbacks_read_your_writes": self.m.ryw_fallbacks.load(Relaxed),
            "fallbacks_replica_unhealthy": self.m.health_fallbacks.load(Relaxed),
            "replica_query_errors": self.m.replica_errors.load(Relaxed),
        })
    }
}
