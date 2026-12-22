//! Reefwatch persistence layer.
mod file;
mod model;

pub use file::{FileOutbox, FileStore, MemOutbox, MemStore};
mod blobs;
pub use blobs::{BlobInfo, Blobs, FsBlobs, MemBlobs};
pub use model::*;
use reef_types::{Alert, AlertStatus, Case, Customer, Txn};

#[derive(Debug)]
pub enum StoreError {
    Io(String),
    Corrupt(String),
    Db(String),
    Conflict(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Io(s) | StoreError::Corrupt(s) | StoreError::Db(s) | StoreError::Conflict(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for StoreError {}
impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        StoreError::Io(e.to_string())
    }
}
impl From<serde_json::Error> for StoreError {
    fn from(e: serde_json::Error) -> Self {
        StoreError::Corrupt(e.to_string())
    }
}

/// A durable home for the engine's state. The engine is the only writer; backends apply batches atomically.
pub trait Store: Send {
    /// Read everything needed to start: the snapshot and the working window of transactions.
    fn load(&mut self) -> Result<Loaded, StoreError>;
    /// Apply a batch atomically. An error means *nothing* was stored.
    fn apply(&mut self, batch: &Batch) -> Result<(), StoreError>;
    /// Whether a transaction id already exists anywhere in durable storage (not just the loaded window).
    fn has_txn(&mut self, _id: &str) -> Result<bool, StoreError> {
        Ok(false)
    }
    fn describe(&self) -> String;
}

#[cfg(feature = "postgres")]
pub mod pg;

/// Read-side queries served from somewhere other than the engine's memory (read replicas, optionally cached).
/// Implementations must be safe to call from many threads and must never block on the engine.
pub trait ReadModel: Send + Sync {
    fn alerts(&self, status: Option<AlertStatus>, include_shadow: bool, limit: usize) -> Result<Vec<Alert>, StoreError>;
    fn alert(&self, id: u64) -> Result<Option<Alert>, StoreError>;
    fn cases(&self) -> Result<Vec<Case>, StoreError>;
    fn case(&self, id: u64) -> Result<Option<Case>, StoreError>;
    fn customers(&self) -> Result<Vec<Customer>, StoreError>;
    fn account_txns(&self, account: &str, limit: usize) -> Result<Vec<Txn>, StoreError>;
    /// Operational status (replica health, cache counters) for `/api/store/status`.
    fn status(&self) -> serde_json::Value;
}

/// The relay's view of the transactional outbox. Events are written by the engine inside the same atomic batch
/// as the change that caused them; the relay publishes them and then acknowledges.
pub trait Outbox: Send + Sync {
    /// Oldest unacknowledged events, in sequence order.
    fn pending(&self, limit: usize) -> Result<Vec<Event>, StoreError>;
    /// Forget everything up to and including `upto_seq`.
    fn ack(&self, upto_seq: u64) -> Result<(), StoreError>;
    fn backlog(&self) -> Result<u64, StoreError>;
}
