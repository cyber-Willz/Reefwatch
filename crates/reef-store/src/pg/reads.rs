//! The read model: list and detail queries served from replicas (or the primary), through the Redis cache.
use super::entities::*;
use super::{db_err, Pg};
use crate::{ReadModel, StoreError};
use reef_types::*;
use sea_orm::{ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::json;
use std::future::Future;
use std::sync::Arc;

pub struct PgReads {
    pg: Arc<Pg>,
}

fn decode<T: DeserializeOwned>(v: serde_json::Value) -> Result<T, DbErr> {
    serde_json::from_value(v).map_err(|e| DbErr::Custom(format!("corrupt stored document: {e}")))
}
fn status_tag(s: AlertStatus) -> &'static str {
    match s {
        AlertStatus::Open => "open",
        AlertStatus::InCase => "in_case",
        AlertStatus::Dismissed => "dismissed",
    }
}

impl PgReads {
    pub(super) fn new(pg: Arc<Pg>) -> PgReads {
        PgReads { pg }
    }

    /// Cache-aside read. The version is read before the database, and results are only trusted from a replica
    /// that has replayed the newest write recorded either locally or in Redis.
    fn cached<T, F, Fut>(&self, key: String, f: F) -> Result<T, StoreError>
    where
        T: Serialize + DeserializeOwned,
        F: Fn(DatabaseConnection) -> Fut,
        Fut: Future<Output = Result<T, DbErr>>,
    {
        let pg = &self.pg;
        pg.rt.block_on(async {
            let mut min_lsn = pg.router.last_write_lsn();
            let mut version = None;
            if let Some(c) = &pg.cache {
                if let Some(l) = c.lookup(&key).await {
                    if let Some(bytes) = &l.value {
                        if let Ok(v) = serde_json::from_slice::<T>(bytes) {
                            return Ok(v);
                        }
                    }
                    min_lsn = min_lsn.max(l.lsn);
                    version = Some(l.version);
                }
            }
            let (v, _) = pg.router.read(min_lsn, f).await.map_err(db_err)?;
            if let (Some(c), Some(ver)) = (&pg.cache, version) {
                if let Ok(bytes) = serde_json::to_vec(&v) {
                    c.store(&ver, &key, &bytes).await;
                }
            }
            Ok(v)
        })
    }
}

impl ReadModel for PgReads {
    fn alerts(&self, status: Option<AlertStatus>, include_shadow: bool, limit: usize) -> Result<Vec<Alert>, StoreError> {
        let limit = limit.min(1000) as u64;
        let key = format!("alerts:{}:{}:{}", status.map(status_tag).unwrap_or("*"), include_shadow, limit);
        self.cached(key, move |db| async move {
            use alert::Column as C;
            let mut q = alert::Entity::find();
            if !include_shadow {
                q = q.filter(C::Shadow.eq(false));
            }
            if let Some(s) = status {
                q = q.filter(C::Status.eq(status_tag(s)));
            }
            let rows = q.order_by_desc(C::Severity).order_by_desc(C::Score).order_by_desc(C::Ts).order_by_desc(C::Id).limit(limit).all(&db).await?;
            rows.into_iter().map(|r| decode::<Alert>(r.payload)).collect()
        })
    }

    fn alert(&self, id: u64) -> Result<Option<Alert>, StoreError> {
        self.cached(format!("alert:{id}"), move |db| async move { alert::Entity::find_by_id(id as i64).one(&db).await?.map(|r| decode::<Alert>(r.payload)).transpose() })
    }

    fn cases(&self) -> Result<Vec<Case>, StoreError> {
        self.cached("cases".into(), |db| async move {
            use case_file::Column as C;
            let rows = case_file::Entity::find().order_by_asc(C::Closed).order_by_desc(C::PeakSev).order_by_desc(C::Id).all(&db).await?;
            rows.into_iter().map(|r| decode::<Case>(r.payload)).collect()
        })
    }

    fn case(&self, id: u64) -> Result<Option<Case>, StoreError> {
        self.cached(format!("case:{id}"), move |db| async move { case_file::Entity::find_by_id(id as i64).one(&db).await?.map(|r| decode::<Case>(r.payload)).transpose() })
    }

    fn customers(&self) -> Result<Vec<Customer>, StoreError> {
        self.cached("customers".into(), |db| async move {
            let rows = customer::Entity::find().order_by_asc(customer::Column::Id).all(&db).await?;
            rows.into_iter().map(|r| decode::<Customer>(r.payload)).collect()
        })
    }

    fn account_txns(&self, account: &str, limit: usize) -> Result<Vec<Txn>, StoreError> {
        let limit = limit.min(500) as u64;
        let acct = account.to_string();
        self.cached(format!("txns:{account}:{limit}"), move |db| {
            let acct = acct.clone();
            async move {
                use txn::Column as C;
                let rows = txn::Entity::find().filter(C::Account.eq(acct)).order_by_desc(C::Ts).order_by_desc(C::Seq).limit(limit).all(&db).await?;
                rows.into_iter().map(|r| decode::<Txn>(r.payload)).collect()
            }
        })
    }

    fn status(&self) -> serde_json::Value {
        json!({
            "backend": "postgres",
            "primary": super::redact(&self.pg.cfg.primary_url),
            "router": self.pg.router.status(),
            "cache": self.pg.cache.as_ref().map(|c| c.status()),
        })
    }
}
