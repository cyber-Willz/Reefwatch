//! What the engine persists, and the change batches it sends to a backend.
use reef_types::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct WatchRow {
    pub name: String,
    pub aliases: Vec<String>,
    pub list: String,
    pub country: String,
}

pub type Lists = BTreeMap<String, BTreeSet<String>>;

/// Everything the engine keeps except the transaction ledger. Field names are stable: they are also the
/// on-disk format of the file backend's `state.json`.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
pub struct Snapshot {
    #[serde(default)]
    pub customers: BTreeMap<String, Customer>,
    #[serde(default)]
    pub drafts: BTreeMap<String, Rule>,
    #[serde(default)]
    pub active: BTreeMap<String, Rule>,
    #[serde(default)]
    pub alerts: Vec<Alert>,
    #[serde(default)]
    pub cases: Vec<Case>,
    #[serde(default)]
    pub lists: Lists,
    #[serde(default)]
    pub watchlist: Vec<WatchRow>,
    #[serde(default)]
    pub fired: BTreeSet<String>,
    #[serde(default)]
    pub next_alert: u64,
    #[serde(default)]
    pub next_case: u64,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub seeded: bool,
    /// Next stream offset to read, keyed `topic/partition`. Stored atomically with the data the offsets produced.
    #[serde(default)]
    pub offsets: BTreeMap<String, i64>,
    #[serde(default)]
    pub next_event: u64,
}

/// A message waiting to be published to the stream (transactional outbox).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Event {
    pub seq: u64,
    pub topic: String,
    pub key: String,
    pub payload: serde_json::Value,
}

/// What a backend returns at start-up.
#[derive(Default, Debug)]
pub struct Loaded {
    pub snapshot: Snapshot,
    /// The working window of transactions, oldest first.
    pub txns: Vec<Txn>,
    /// Total transactions ever stored (may exceed `txns.len()`).
    pub txn_total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counters {
    pub next_alert: u64,
    pub next_case: u64,
    pub seq: u64,
    pub next_event: u64,
}

/// A set of changes applied atomically: either every part is stored or none is.
#[derive(Default, Debug, Clone)]
pub struct Batch {
    pub txns: Vec<Txn>,
    pub customers: Vec<Customer>,
    pub drafts: Vec<Rule>,
    pub active: Vec<Rule>,
    pub alerts: Vec<Alert>,
    pub cases: Vec<Case>,
    pub lists: Vec<(String, BTreeSet<String>)>,
    pub watchlist: Option<Vec<WatchRow>>,
    pub fired: Vec<String>,
    pub counters: Option<Counters>,
    pub seeded: bool,
    pub offsets: Vec<(String, i64)>,
    pub events: Vec<Event>,
}

impl Batch {
    pub fn is_empty(&self) -> bool {
        self.txns.is_empty() && self.only_state_is_empty()
    }
    fn only_state_is_empty(&self) -> bool {
        self.customers.is_empty() && self.drafts.is_empty() && self.active.is_empty() && self.alerts.is_empty() && self.cases.is_empty() && self.lists.is_empty() && self.watchlist.is_none() && self.fired.is_empty() && self.counters.is_none() && !self.seeded && self.offsets.is_empty() && self.events.is_empty()
    }
    /// True when the batch only appends transactions (the common, cheap case).
    pub fn only_txns(&self) -> bool {
        self.only_state_is_empty()
    }
}

impl Snapshot {
    /// Apply a batch to an in-memory snapshot. The file backend uses this to keep its mirror current, and
    /// tests use it as the reference semantics every backend must match.
    pub fn apply(&mut self, b: &Batch) {
        for c in &b.customers {
            self.customers.insert(c.id.clone(), c.clone());
        }
        for r in &b.drafts {
            self.drafts.insert(r.id.clone(), r.clone());
        }
        for r in &b.active {
            self.active.insert(r.id.clone(), r.clone());
        }
        for a in &b.alerts {
            match self.alerts.binary_search_by_key(&a.id, |x| x.id) {
                Ok(i) => self.alerts[i] = a.clone(),
                Err(i) => self.alerts.insert(i, a.clone()),
            }
        }
        for c in &b.cases {
            match self.cases.binary_search_by_key(&c.id, |x| x.id) {
                Ok(i) => self.cases[i] = c.clone(),
                Err(i) => self.cases.insert(i, c.clone()),
            }
        }
        for (k, v) in &b.lists {
            self.lists.insert(k.clone(), v.clone());
        }
        if let Some(w) = &b.watchlist {
            self.watchlist = w.clone();
        }
        self.fired.extend(b.fired.iter().cloned());
        if let Some(c) = b.counters {
            self.next_alert = c.next_alert;
            self.next_case = c.next_case;
            self.seq = c.seq;
            self.next_event = c.next_event;
        }
        for (k, v) in &b.offsets {
            self.offsets.insert(k.clone(), *v);
        }
        if b.seeded {
            self.seeded = true;
        }
    }
}
