//! Event-driven analytics worker. Feed it transactions in order; it answers with findings.
//!
//! It keeps its own history and rolling ledger, so it can run in a separate process (or machine) from the engine and
//! scale or restart independently. State is rebuilt by replaying the transaction topic; findings are idempotent
//! (every one carries a `dedupe` key the engine honours), so replays never double-alert.
use crate::history::History;
use crate::message::FindingMsg;
use crate::typology::{self, Finding, LoopParams};
use reef_types::*;
use std::collections::{BTreeSet, HashSet, VecDeque};

#[derive(Clone, Debug)]
pub struct WorkerConfig {
    pub loops: bool,
    pub fan_out: bool,
    pub loop_params: LoopParams,
    /// Round-trip search looks back this many days of ledger time.
    pub scan_days: i64,
    /// Transactions kept for graph scans; the oldest tenth is retired at the cap.
    pub ledger_cap: usize,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        WorkerConfig { loops: true, fan_out: true, loop_params: LoopParams::default(), scan_days: 30, ledger_cap: 1_000_000 }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WorkerStats {
    pub seen: u64,
    pub duplicates: u64,
    pub findings: u64,
    pub scans: u64,
    pub retired: u64,
}

pub struct Worker {
    cfg: WorkerConfig,
    hist: History,
    ledger: VecDeque<Txn>,
    ids: HashSet<String>,
    accounts: BTreeSet<String>,
    emitted: HashSet<String>,
    newest: Ts,
    pub stats: WorkerStats,
}

impl Worker {
    pub fn new(cfg: WorkerConfig) -> Worker {
        Worker { cfg, hist: History::default(), ledger: VecDeque::new(), ids: HashSet::new(), accounts: BTreeSet::new(), emitted: HashSet::new(), newest: 0, stats: WorkerStats::default() }
    }

    fn keep(&mut self, f: Finding, ts: Ts, txn_id: &str, out: &mut Vec<FindingMsg>) {
        if self.emitted.len() > 2_000_000 {
            self.emitted.clear(); // the engine de-duplicates too; this only bounds memory
        }
        if self.emitted.insert(f.dedupe.clone()) {
            self.stats.findings += 1;
            out.push(f.to_msg(ts, txn_id));
        }
    }

    /// Record a transaction and return any findings it triggers. Repeats of an id are ignored.
    pub fn on_txn(&mut self, t: Txn) -> Vec<FindingMsg> {
        self.stats.seen += 1;
        if !self.ids.insert(t.id.clone()) {
            self.stats.duplicates += 1;
            return vec![];
        }
        if self.ledger.len() >= self.cfg.ledger_cap {
            let k = (self.cfg.ledger_cap / 10).max(1).min(self.ledger.len());
            for old in self.ledger.drain(..k) {
                self.ids.remove(&old.id);
            }
            self.stats.retired += k as u64;
        }
        self.hist.record(&t);
        self.accounts.insert(t.account.clone());
        self.newest = self.newest.max(t.ts);
        let mut out = vec![];
        if self.cfg.fan_out {
            if let Some(f) = typology::fan_out(&self.hist, &t) {
                self.keep(f, t.ts, &t.id, &mut out);
            }
        }
        if self.cfg.loops {
            if let Some(f) = typology::loop_closed(&self.hist, &t, &self.cfg.loop_params) {
                self.keep(f, t.ts, &t.id, &mut out);
            }
        }
        self.ledger.push_back(t);
        out
    }

    /// Periodic graph analytics: round-trip loops among accounts this worker has seen, over the recent ledger.
    pub fn scan_graph(&mut self) -> Vec<FindingMsg> {
        self.stats.scans += 1;
        let since = self.newest - self.cfg.scan_days.clamp(1, 3650) * 86_400;
        let slice = self.ledger.make_contiguous();
        let found = typology::round_trip_cycles(slice, &self.accounts, since);
        let (ts, mut out) = (self.newest, vec![]);
        for f in found {
            self.keep(f, ts, "graph-scan", &mut out);
        }
        out
    }

    pub fn ledger_len(&self) -> usize {
        self.ledger.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: &str, ts: i64, from: &str, to: &str, amt: i64) -> Txn {
        Txn { id: id.into(), ts, account: from.into(), counterparty: to.into(), counterparty_country: String::new(), amount_minor: amt * 100, currency: "USD".into(), direction: Direction::Out, channel: Channel::Wire, memo: String::new(), attributes: Default::default() }
    }

    #[test]
    fn finds_a_loop_once_and_ignores_replays() {
        let mut w = Worker::new(WorkerConfig::default());
        let legs = [t("1", 100, "A", "B", 9_000), t("2", 200, "B", "C", 8_900), t("3", 300, "C", "A", 8_800)];
        let mut found = vec![];
        for l in legs.iter().cloned() {
            found.extend(w.on_txn(l));
        }
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rule_id, "typology.loop_closed");
        assert!(found[0].evidence.iter().filter(|e| e.label == "linked txn").count() == 2);
        // Replaying the whole topic (restart) produces nothing new, and a second worker agrees.
        let mut again = vec![];
        for l in legs.iter().cloned() {
            again.extend(w.on_txn(l));
        }
        assert!(again.is_empty());
        let mut w2 = Worker::new(WorkerConfig::default());
        let f2: Vec<_> = legs.iter().cloned().flat_map(|l| w2.on_txn(l)).collect();
        assert_eq!(f2[0].dedupe, found[0].dedupe, "same input, same idempotency key");
    }

    #[test]
    fn graph_scan_reports_loops_among_seen_accounts_and_fan_out_fires_inline() {
        let mut w = Worker::new(WorkerConfig { loops: false, ..Default::default() });
        for (i, (a, b)) in [("A", "B"), ("B", "C"), ("C", "D"), ("D", "A")].into_iter().enumerate() {
            assert!(w.on_txn(t(&i.to_string(), 100 + i as i64, a, b, 20_000 - i as i64 * 100)).is_empty());
        }
        let scan = w.scan_graph();
        assert_eq!(scan.len(), 1);
        assert_eq!(scan[0].rule_id, "typology.round_trip");
        assert!(w.scan_graph().is_empty(), "already reported");
        let mut f = vec![];
        for i in 0..6 {
            f.extend(w.on_txn(t(&format!("f{i}"), 1_000 + i * 600, "HUB", &format!("d{i}"), 9_000 + i * 50)));
        }
        assert!(f.iter().any(|m| m.rule_id == "typology.fan_out"));
    }

    #[test]
    fn ledger_rolls() {
        let mut w = Worker::new(WorkerConfig { ledger_cap: 100, ..Default::default() });
        for i in 0..350 {
            w.on_txn(t(&i.to_string(), i, "A", "B", 10));
        }
        assert!(w.ledger_len() <= 100 && w.stats.retired > 0);
    }
}
