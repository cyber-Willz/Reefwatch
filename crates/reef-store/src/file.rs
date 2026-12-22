//! File backend (`state.json` + append-only `ledger.jsonl`) and a no-op in-memory backend.
use crate::{Batch, Event, Loaded, Outbox, Snapshot, Store, StoreError};
use reef_types::Txn;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// In-memory backend: persists nothing, but keeps the outbox so streaming can be tested without disk.
#[derive(Default, Clone)]
pub struct MemStore {
    ob: Arc<Mutex<(Vec<Event>, u64)>>,
}

impl MemStore {
    pub fn new() -> MemStore {
        MemStore::default()
    }
    pub fn outbox(&self) -> MemOutbox {
        MemOutbox { ob: self.ob.clone() }
    }
}

pub struct MemOutbox {
    ob: Arc<Mutex<(Vec<Event>, u64)>>,
}

impl Outbox for MemOutbox {
    fn pending(&self, limit: usize) -> Result<Vec<Event>, StoreError> {
        let g = self.ob.lock().unwrap();
        Ok(g.0.iter().filter(|e| e.seq > g.1).take(limit).cloned().collect())
    }
    fn ack(&self, upto: u64) -> Result<(), StoreError> {
        let mut g = self.ob.lock().unwrap();
        g.1 = g.1.max(upto);
        g.0.retain(|e| e.seq > upto);
        Ok(())
    }
    fn backlog(&self) -> Result<u64, StoreError> {
        let g = self.ob.lock().unwrap();
        Ok(g.0.iter().filter(|e| e.seq > g.1).count() as u64)
    }
}

impl Store for MemStore {
    fn load(&mut self) -> Result<Loaded, StoreError> {
        Ok(Loaded::default())
    }
    fn apply(&mut self, b: &Batch) -> Result<(), StoreError> {
        self.ob.lock().unwrap().0.extend(b.events.iter().cloned());
        Ok(())
    }
    fn describe(&self) -> String {
        "in-memory (nothing is persisted)".into()
    }
}

/// Reads the file backend's outbox (`outbox.jsonl`, acknowledged position in `outbox.ack`).
pub struct FileOutbox {
    dir: PathBuf,
}

impl FileOutbox {
    pub fn new(dir: impl Into<PathBuf>) -> FileOutbox {
        FileOutbox { dir: dir.into() }
    }
    fn acked(&self) -> u64 {
        fs::read_to_string(self.dir.join("outbox.ack")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
    }
    fn read_after(&self, after: u64, limit: usize) -> Result<Vec<Event>, StoreError> {
        let Ok(text) = fs::read_to_string(self.dir.join("outbox.jsonl")) else { return Ok(vec![]) };
        let mut out = vec![];
        for line in text.lines() {
            // A torn final line (crash mid-append) is ignored; the batch it belonged to was never acknowledged as applied.
            let Ok(e) = serde_json::from_str::<Event>(line) else { continue };
            if e.seq > after {
                out.push(e);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }
}

impl Outbox for FileOutbox {
    fn pending(&self, limit: usize) -> Result<Vec<Event>, StoreError> {
        self.read_after(self.acked(), limit)
    }
    fn ack(&self, upto: u64) -> Result<(), StoreError> {
        if upto <= self.acked() {
            return Ok(());
        }
        let tmp = self.dir.join("outbox.ack.tmp");
        fs::write(&tmp, upto.to_string())?;
        fs::rename(tmp, self.dir.join("outbox.ack"))?;
        Ok(())
    }
    fn backlog(&self) -> Result<u64, StoreError> {
        Ok(self.read_after(self.acked(), usize::MAX)?.len() as u64)
    }
}

pub struct FileStore {
    dir: PathBuf,
    mirror: Snapshot,
}

impl FileStore {
    pub fn new(dir: impl Into<PathBuf>) -> Result<FileStore, StoreError> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        Ok(FileStore { dir, mirror: Snapshot::default() })
    }
}

impl Store for FileStore {
    fn load(&mut self) -> Result<Loaded, StoreError> {
        let mut snapshot = Snapshot::default();
        if let Ok(s) = fs::read_to_string(self.dir.join("state.json")) {
            snapshot = serde_json::from_str(&s).map_err(|e| StoreError::Corrupt(format!("state.json is corrupt: {e}")))?;
        }
        let mut txns = vec![];
        if let Ok(s) = fs::read_to_string(self.dir.join("ledger.jsonl")) {
            for (n, line) in s.lines().enumerate() {
                txns.push(serde_json::from_str::<Txn>(line).map_err(|e| StoreError::Corrupt(format!("ledger.jsonl line {} is corrupt: {e}", n + 1)))?);
            }
        }
        // The outbox is appended before state.json is rewritten, so after a crash the highest sequence on disk can be
        // ahead of the saved counter. Never hand out a sequence number twice.
        if let Ok(text) = fs::read_to_string(self.dir.join("outbox.jsonl")) {
            for line in text.lines() {
                if let Ok(e) = serde_json::from_str::<Event>(line) {
                    snapshot.next_event = snapshot.next_event.max(e.seq);
                }
            }
        }
        self.mirror = snapshot.clone();
        let txn_total = txns.len() as u64;
        Ok(Loaded { snapshot, txns, txn_total })
    }

    fn apply(&mut self, b: &Batch) -> Result<(), StoreError> {
        if !b.txns.is_empty() {
            let mut f = fs::OpenOptions::new().create(true).append(true).open(self.dir.join("ledger.jsonl"))?;
            let mut buf = Vec::new();
            for t in &b.txns {
                serde_json::to_writer(&mut buf, t)?;
                buf.push(b'\n');
            }
            f.write_all(&buf)?;
        }
        if !b.events.is_empty() {
            let mut f = fs::OpenOptions::new().create(true).append(true).open(self.dir.join("outbox.jsonl"))?;
            let mut buf = Vec::new();
            for e in &b.events {
                serde_json::to_writer(&mut buf, e)?;
                buf.push(b'\n');
            }
            f.write_all(&buf)?;
        }
        if !b.only_txns() {
            self.mirror.apply(b);
            let tmp = self.dir.join("state.json.tmp");
            fs::write(&tmp, serde_json::to_vec(&self.mirror)?)?;
            fs::rename(tmp, self.dir.join("state.json"))?;
        }
        Ok(())
    }

    fn describe(&self) -> String {
        format!("files in {}", self.dir.display())
    }
}
