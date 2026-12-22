//! Schema migrations (sea-orm-migration). Run by the writer only, under the writer lock.
use sea_orm_migration::prelude::*;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(M0001Init), Box::new(M0002Outbox), Box::new(M0003Attributes)]
    }
}

struct M0001Init;
struct M0002Outbox;
struct M0003Attributes;

// Names are recorded in `seaql_migrations`. `DeriveMigrationName` would name both after this file, so they are
// written out. The first keeps the name v0.2 recorded ("migration") so existing databases are not re-migrated.
impl MigrationName for M0001Init {
    fn name(&self) -> &str {
        "migration"
    }
}
impl MigrationName for M0003Attributes {
    fn name(&self) -> &str {
        "m0003_attributes"
    }
}
impl MigrationName for M0002Outbox {
    fn name(&self) -> &str {
        "m0002_outbox"
    }
}

const UP: &str = r#"
CREATE TABLE reef_txn (
    id            TEXT PRIMARY KEY,
    seq           BIGINT GENERATED ALWAYS AS IDENTITY,
    ts            BIGINT NOT NULL,
    account       TEXT NOT NULL,
    counterparty  TEXT NOT NULL,
    amount_minor  BIGINT NOT NULL,
    payload       JSONB NOT NULL
);
CREATE UNIQUE INDEX reef_txn_seq ON reef_txn (seq);
CREATE INDEX reef_txn_account_ts ON reef_txn (account, ts DESC, seq DESC);

CREATE TABLE reef_customer    (id TEXT PRIMARY KEY, payload JSONB NOT NULL);
CREATE TABLE reef_rule_draft  (id TEXT PRIMARY KEY, payload JSONB NOT NULL);
CREATE TABLE reef_rule_active (id TEXT PRIMARY KEY, payload JSONB NOT NULL);

CREATE TABLE reef_alert (
    id        BIGINT PRIMARY KEY,
    ts        BIGINT NOT NULL,
    account   TEXT NOT NULL,
    rule_id   TEXT NOT NULL,
    status    TEXT NOT NULL,
    severity  SMALLINT NOT NULL,
    score     SMALLINT NOT NULL,
    shadow    BOOLEAN NOT NULL,
    case_id   BIGINT,
    payload   JSONB NOT NULL
);
CREATE INDEX reef_alert_queue ON reef_alert (shadow, status, severity DESC, score DESC, ts DESC);
CREATE INDEX reef_alert_account ON reef_alert (account);

CREATE TABLE reef_case (
    id        BIGINT PRIMARY KEY,
    status    TEXT NOT NULL,
    closed    BOOLEAN NOT NULL,
    peak_sev  SMALLINT NOT NULL,
    subject   TEXT NOT NULL,
    payload   JSONB NOT NULL
);
CREATE INDEX reef_case_queue ON reef_case (closed, peak_sev DESC, id DESC);

CREATE TABLE reef_list  (name TEXT PRIMARY KEY, members JSONB NOT NULL);
CREATE TABLE reef_watch (id INT PRIMARY KEY CHECK (id = 1), rows JSONB NOT NULL);
CREATE TABLE reef_fired (key TEXT PRIMARY KEY);
CREATE TABLE reef_meta  (key TEXT PRIMARY KEY, value JSONB NOT NULL);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0001Init {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(UP).await.map(|_| ())
    }
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Migration("irreversible: refusing to drop compliance records".into()))
    }
}

const UP2: &str = r#"
CREATE TABLE reef_outbox (
    seq      BIGINT PRIMARY KEY,
    topic    TEXT NOT NULL,
    key      TEXT NOT NULL,
    payload  JSONB NOT NULL
);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0002Outbox {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(UP2).await.map(|_| ())
    }
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Migration("irreversible".into()))
    }
}

// Dynamic attributes. `payload` stays the authoritative copy of each transaction; `attributes` is the same object
// as an indexed column so risk teams can query it (`attributes @> '{"device_risk": 0.9}'`) without a schema change
// per signal. Existing rows are backfilled from their payload.
const UP3: &str = r#"
ALTER TABLE reef_txn ADD COLUMN attributes JSONB NOT NULL DEFAULT '{}'::jsonb;
UPDATE reef_txn SET attributes = COALESCE(payload -> 'attributes', '{}'::jsonb);
CREATE INDEX reef_txn_attributes ON reef_txn USING GIN (attributes jsonb_path_ops);
CREATE INDEX reef_customer_attributes ON reef_customer USING GIN ((payload -> 'attributes') jsonb_path_ops);
"#;

#[async_trait::async_trait]
impl MigrationTrait for M0003Attributes {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(UP3).await.map(|_| ())
    }
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Err(DbErr::Migration("irreversible".into()))
    }
}
