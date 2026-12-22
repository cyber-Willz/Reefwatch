//! The writer: the only code that mutates PostgreSQL. It holds a session-level advisory lock on a dedicated
//! single connection and runs every batch in one transaction *on that same connection*, so a second engine
//! pointed at the same database is refused at start, and a writer that loses its session (and therefore its
//! lock) cannot commit another batch.
use super::entities::*;
use super::{db_err, parse_lsn, Pg};
use crate::{Batch, Counters, Loaded, Snapshot, Store, StoreError, WatchRow};
use reef_types::*;
use sea_orm::sea_query::OnConflict;
use sea_orm::{ActiveValue::NotSet, ActiveValue::Set, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, DbErr, EntityTrait, PaginatorTrait, QueryOrder, QuerySelect, Statement, TransactionTrait};
use super::Migrator;
use sea_orm_migration::MigratorTrait;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Advisory-lock key pair: "REEF" and a format version.
const LOCK_A: i32 = 0x5245_4546;
const LOCK_B: i32 = 1;

pub struct PgStore {
    pg: Arc<Pg>,
    writer: DatabaseConnection,
    window_rows: u64,
}

fn doc<T: serde::Serialize>(v: &T) -> Result<Value, StoreError> {
    serde_json::to_value(v).map_err(StoreError::from)
}
fn tag<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|x| x.as_str().map(String::from)).unwrap_or_default()
}
fn undoc<T: serde::de::DeserializeOwned>(v: Value, what: &str) -> Result<T, StoreError> {
    serde_json::from_value(v).map_err(|e| StoreError::Corrupt(format!("{what}: {e}")))
}

impl PgStore {
    /// Take the writer lock, migrate the schema, and return the store. Fails with `Conflict` if another
    /// writer already holds the lock.
    pub fn open(pg: Arc<Pg>) -> Result<PgStore, StoreError> {
        let url = pg.cfg.primary_url.clone();
        let writer = pg.rt.block_on(async {
            // Exactly one connection that never recycles: the lock belongs to this session.
            let mut o = sea_orm::ConnectOptions::new(url);
            o.max_connections(1).min_connections(1).max_lifetime(std::time::Duration::from_secs(315_360_000)).idle_timeout(std::time::Duration::from_secs(315_360_000)).connect_timeout(std::time::Duration::from_secs(5)).sqlx_logging(false);
            sea_orm::Database::connect(o).await
        });
        let writer = writer.map_err(|e| StoreError::Db(format!("writer connection: {e}")))?;
        let got = pg.rt.block_on(async { writer.query_one(Statement::from_sql_and_values(DbBackend::Postgres, "SELECT pg_try_advisory_lock($1, $2) AS ok", [LOCK_A.into(), LOCK_B.into()])).await }).map_err(db_err)?;
        let ok: bool = got.and_then(|r| r.try_get("", "ok").ok()).unwrap_or(false);
        if !ok {
            return Err(StoreError::Conflict("another Reefwatch writer already holds the database lock; start this instance with --read-only, or stop the other writer".into()));
        }
        pg.rt.block_on(Migrator::up(&writer, None)).map_err(|e| StoreError::Db(format!("migration failed: {e}")))?;
        let window_rows = pg.cfg.window_rows;
        Ok(PgStore { pg, writer, window_rows })
    }

    fn block<T>(&self, f: impl std::future::Future<Output = T>) -> T {
        self.pg.rt.block_on(f)
    }

    async fn write(&self, b: &Batch) -> Result<Option<u64>, StoreError> {
        let tx = self.writer.begin().await.map_err(db_err)?;
        let held = tx
            .query_one(Statement::from_sql_and_values(DbBackend::Postgres, "SELECT count(*) AS n FROM pg_locks WHERE locktype = 'advisory' AND pid = pg_backend_pid() AND classid = $1::int8::oid AND objid = $2::int8::oid AND objsubid = 2 AND granted", [(LOCK_A as i64).into(), (LOCK_B as i64).into()]))
            .await
            .map_err(db_err)?
            .and_then(|r| r.try_get::<i64>("", "n").ok())
            .unwrap_or(0);
        if held != 1 {
            return Err(StoreError::Conflict("the writer lock was lost (database session restarted); refusing to write".into()));
        }
        apply_tx(&tx, b).await?;
        tx.commit().await.map_err(db_err)?;
        let lsn = self.writer.query_one(Statement::from_string(DbBackend::Postgres, "SELECT pg_current_wal_lsn()::text AS v")).await.map_err(db_err)?.and_then(|r| r.try_get::<String>("", "v").ok()).and_then(|s| parse_lsn(&s));
        Ok(lsn)
    }
}

async fn apply_tx(tx: &DatabaseTransaction, b: &Batch) -> Result<(), StoreError> {
    macro_rules! upsert_doc {
        ($m:ident, $rows:expr) => {
            for (id, v) in $rows {
                let am = $m::ActiveModel { id: Set(id), payload: Set(v) };
                $m::Entity::insert(am).on_conflict(OnConflict::column($m::Column::Id).update_column($m::Column::Payload).to_owned()).exec_without_returning(tx).await.map_err(db_err)?;
            }
        };
    }
    for chunk in b.txns.chunks(500) {
        let rows = chunk
            .iter()
            .map(|t| Ok(txn::ActiveModel { id: Set(t.id.clone()), seq: NotSet, ts: Set(t.ts), account: Set(t.account.clone()), counterparty: Set(t.counterparty.clone()), amount_minor: Set(t.amount_minor), payload: Set(doc(t)?), attributes: Set(doc(&t.attributes)?) }))
            .collect::<Result<Vec<_>, StoreError>>()?;
        txn::Entity::insert_many(rows).exec_without_returning(tx).await.map_err(db_err)?;
    }
    upsert_doc!(customer, b.customers.iter().map(|c| Ok::<_, StoreError>((c.id.clone(), doc(c)?))).collect::<Result<Vec<_>, _>>()?);
    upsert_doc!(rule_draft, b.drafts.iter().map(|c| Ok::<_, StoreError>((c.id.clone(), doc(c)?))).collect::<Result<Vec<_>, _>>()?);
    upsert_doc!(rule_active, b.active.iter().map(|c| Ok::<_, StoreError>((c.id.clone(), doc(c)?))).collect::<Result<Vec<_>, _>>()?);
    for a in &b.alerts {
        let am = alert::ActiveModel { id: Set(a.id as i64), ts: Set(a.ts), account: Set(a.account.clone()), rule_id: Set(a.rule_id.clone()), status: Set(tag(&a.status)), severity: Set(a.severity as i16), score: Set(a.score as i16), shadow: Set(a.shadow), case_id: Set(a.case_id.map(|c| c as i64)), payload: Set(doc(a)?) };
        use alert::Column as C;
        alert::Entity::insert(am).on_conflict(OnConflict::column(C::Id).update_columns([C::Ts, C::Account, C::RuleId, C::Status, C::Severity, C::Score, C::Shadow, C::CaseId, C::Payload]).to_owned()).exec_without_returning(tx).await.map_err(db_err)?;
    }
    for c in &b.cases {
        let am = case_file::ActiveModel { id: Set(c.id as i64), status: Set(tag(&c.status)), closed: Set(c.status == CaseStatus::Closed), peak_sev: Set(c.peak_severity as i16), subject: Set(c.subject.clone()), payload: Set(doc(c)?) };
        use case_file::Column as C;
        case_file::Entity::insert(am).on_conflict(OnConflict::column(C::Id).update_columns([C::Status, C::Closed, C::PeakSev, C::Subject, C::Payload]).to_owned()).exec_without_returning(tx).await.map_err(db_err)?;
    }
    for (name, members) in &b.lists {
        let am = list::ActiveModel { name: Set(name.clone()), members: Set(doc(members)?) };
        list::Entity::insert(am).on_conflict(OnConflict::column(list::Column::Name).update_column(list::Column::Members).to_owned()).exec_without_returning(tx).await.map_err(db_err)?;
    }
    if let Some(w) = &b.watchlist {
        let am = watch::ActiveModel { id: Set(1), rows: Set(doc(w)?) };
        watch::Entity::insert(am).on_conflict(OnConflict::column(watch::Column::Id).update_column(watch::Column::Rows).to_owned()).exec_without_returning(tx).await.map_err(db_err)?;
    }
    if !b.fired.is_empty() {
        let rows: Vec<_> = b.fired.iter().map(|k| fired::ActiveModel { key: Set(k.clone()) }).collect();
        fired::Entity::insert_many(rows).on_conflict(OnConflict::column(fired::Column::Key).do_nothing().to_owned()).do_nothing().exec_without_returning(tx).await.map_err(db_err)?;
    }
    let mut metas = vec![];
    if let Some(c) = b.counters {
        metas.push(("counters".to_string(), json!({ "next_alert": c.next_alert, "next_case": c.next_case, "seq": c.seq, "next_event": c.next_event })));
    }
    for (k, v) in &b.offsets {
        metas.push((format!("offset:{k}"), json!(v)));
    }
    for chunk in b.events.chunks(500) {
        let rows: Vec<_> = chunk.iter().map(|e| outbox::ActiveModel { seq: Set(e.seq as i64), topic: Set(e.topic.clone()), key: Set(e.key.clone()), payload: Set(e.payload.clone()) }).collect();
        outbox::Entity::insert_many(rows).exec_without_returning(tx).await.map_err(db_err)?;
    }
    if b.seeded {
        metas.push(("seeded".to_string(), json!(true)));
    }
    for (k, v) in metas {
        let am = meta::ActiveModel { key: Set(k), value: Set(v) };
        meta::Entity::insert(am).on_conflict(OnConflict::column(meta::Column::Key).update_column(meta::Column::Value).to_owned()).exec_without_returning(tx).await.map_err(db_err)?;
    }
    Ok(())
}

impl Store for PgStore {
    fn load(&mut self) -> Result<Loaded, StoreError> {
        let window = self.window_rows;
        let db = &self.writer;
        self.block(async {
            let mut s = Snapshot::default();
            for r in customer::Entity::find().order_by_asc(customer::Column::Id).all(db).await.map_err(db_err)? {
                s.customers.insert(r.id, undoc(r.payload, "customer")?);
            }
            for r in rule_draft::Entity::find().all(db).await.map_err(db_err)? {
                s.drafts.insert(r.id, undoc(r.payload, "rule draft")?);
            }
            for r in rule_active::Entity::find().all(db).await.map_err(db_err)? {
                s.active.insert(r.id, undoc(r.payload, "active rule")?);
            }
            for r in alert::Entity::find().order_by_asc(alert::Column::Id).all(db).await.map_err(db_err)? {
                s.alerts.push(undoc(r.payload, "alert")?);
            }
            for r in case_file::Entity::find().order_by_asc(case_file::Column::Id).all(db).await.map_err(db_err)? {
                s.cases.push(undoc(r.payload, "case")?);
            }
            for r in list::Entity::find().all(db).await.map_err(db_err)? {
                s.lists.insert(r.name, undoc(r.members, "list")?);
            }
            if let Some(w) = watch::Entity::find_by_id(1).one(db).await.map_err(db_err)? {
                s.watchlist = undoc::<Vec<WatchRow>>(w.rows, "watchlist")?;
            }
            s.fired = fired::Entity::find().all(db).await.map_err(db_err)?.into_iter().map(|r| r.key).collect::<BTreeSet<_>>();
            for m in meta::Entity::find().all(db).await.map_err(db_err)? {
                match m.key.as_str() {
                    "counters" => {
                        let c: Value = m.value;
                        s.next_alert = c["next_alert"].as_u64().unwrap_or(0);
                        s.next_case = c["next_case"].as_u64().unwrap_or(0);
                        s.seq = c["seq"].as_u64().unwrap_or(0);
                        s.next_event = c["next_event"].as_u64().unwrap_or(0);
                    }
                    k if k.starts_with("offset:") => {
                        if let Some(n) = m.value.as_i64() {
                            s.offsets.insert(k["offset:".len()..].to_string(), n);
                        }
                    }
                    "seeded" => s.seeded = m.value.as_bool().unwrap_or(false),
                    _ => {}
                }
            }
            let mut rows = txn::Entity::find().order_by_desc(txn::Column::Seq).limit(window).all(db).await.map_err(db_err)?;
            rows.reverse();
            let txns = rows.into_iter().map(|r| undoc::<Txn>(r.payload, "txn")).collect::<Result<Vec<_>, _>>()?;
            let txn_total = txn::Entity::find().count(db).await.map_err(db_err)?;
            Ok(Loaded { snapshot: s, txns, txn_total })
        })
    }

    fn apply(&mut self, b: &Batch) -> Result<(), StoreError> {
        let lsn = self.block(self.write(b))?;
        // Make the write visible to readers *after* it is durable: publish the WAL position, then invalidate.
        if let Some(l) = lsn {
            self.pg.router.note_write(l);
        }
        if let Some(c) = &self.pg.cache {
            self.block(c.bump(lsn.unwrap_or(0)));
        }
        Ok(())
    }

    fn has_txn(&mut self, id: &str) -> Result<bool, StoreError> {
        let db = &self.writer;
        let n = self.block(txn::Entity::find_by_id(id.to_string()).count(db)).map_err(db_err)?;
        Ok(n > 0)
    }

    fn describe(&self) -> String {
        format!("postgres writer {} ({} replica(s), redis {})", super::redact(&self.pg.cfg.primary_url), self.pg.cfg.replica_urls.len(), if self.pg.cache.is_some() { "on" } else { "off" })
    }
}

impl Drop for PgStore {
    fn drop(&mut self) {
        // Releasing the lock explicitly lets a standby writer take over without waiting for the TCP session to die.
        let w = self.writer.clone();
        let _ = self.pg.rt.block_on(async move { w.execute(Statement::from_sql_and_values(DbBackend::Postgres, "SELECT pg_advisory_unlock($1, $2)", [LOCK_A.into(), LOCK_B.into()])).await });
    }
}

/// The relay's handle on the outbox table. Uses the ordinary primary pool: it only reads rows and deletes
/// rows it has already published, so it does not need the writer lock.
pub struct PgOutbox {
    pg: Arc<Pg>,
}

impl PgOutbox {
    pub fn new(pg: Arc<Pg>) -> PgOutbox {
        PgOutbox { pg }
    }
}

impl crate::Outbox for PgOutbox {
    fn pending(&self, limit: usize) -> Result<Vec<crate::Event>, StoreError> {
        let db = self.pg.router.primary().clone();
        let rows = self.pg.rt.block_on(async move { outbox::Entity::find().order_by_asc(outbox::Column::Seq).limit(limit as u64).all(&db).await }).map_err(db_err)?;
        Ok(rows.into_iter().map(|r| crate::Event { seq: r.seq as u64, topic: r.topic, key: r.key, payload: r.payload }).collect())
    }
    fn ack(&self, upto: u64) -> Result<(), StoreError> {
        use sea_orm::ColumnTrait;
        use sea_orm::QueryFilter;
        let db = self.pg.router.primary().clone();
        self.pg.rt.block_on(async move { outbox::Entity::delete_many().filter(outbox::Column::Seq.lte(upto as i64)).exec(&db).await }).map(|_| ()).map_err(db_err)
    }
    fn backlog(&self) -> Result<u64, StoreError> {
        let db = self.pg.router.primary().clone();
        self.pg.rt.block_on(async move { outbox::Entity::find().count(&db).await }).map_err(db_err)
    }
}

#[allow(dead_code)]
fn _assert(_: DbErr, _: Counters) {}
