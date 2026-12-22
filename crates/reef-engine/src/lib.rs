//! Reefwatch engine: AML / fraud transaction monitoring on the aios platform.
pub mod api;
pub use reef_analytics::typology;
pub mod calibrate;
pub mod demo;
pub mod engine;
pub mod guard;
pub mod rules;
pub mod screening;
#[cfg(feature = "kafka")]
pub mod stream;
pub mod util;

pub use engine::{Actor, Engine, EngineError};

use aios::hitl::QueueReviewer;
use aios::kernel::Kernel;
use aios::llm::RuleLlm;
use std::path::Path;
use std::sync::Arc;

pub use reef_store::{self as store, Store};

/// Build an engine on a fresh in-memory aios kernel and no persistence (tests, demos).
pub fn in_memory() -> Result<Engine, EngineError> {
    let k = Kernel::in_memory(Arc::new(RuleLlm), Arc::new(QueueReviewer))?;
    Engine::new(k, Box::new(store::MemStore::new()))
}

/// Open (or create) a file-backed engine under `dir`. The aios kernel lives in `dir/kernel`.
pub fn open(dir: impl AsRef<Path>) -> Result<Engine, EngineError> {
    let dir = dir.as_ref();
    let st = store::FileStore::new(dir)?;
    open_with_store(dir, Box::new(st))
}

/// Open an engine whose business data lives in `store` (for example PostgreSQL). The aios kernel (audit chain,
/// approvals, knowledge graph) always lives in `kernel_dir/kernel`.
pub fn open_with_store(kernel_dir: impl AsRef<Path>, store: Box<dyn Store>) -> Result<Engine, EngineError> {
    let k = Kernel::open(kernel_dir.as_ref().join("kernel"), Arc::new(RuleLlm), Arc::new(QueueReviewer))?;
    Engine::new(k, store)
}
