//! The Reefwatch engine: ingest pipeline, rule lifecycle, cases and four-eyes governance, built on the
//! aios kernel (knowledge graph, link GNN, human-in-the-loop approvals, HMAC audit chain).
use crate::rules::{self, EvalCtx, History, Lists};
use crate::screening::{self, Screener, WatchEntry};
use crate::typology::{self, Finding};
use crate::util::{digest, fmt_ts};
use aios::hitl::{ApprovalKind, ApprovalRequest, Decision, Risk, APPROVED, PENDING, REJECTED};
use aios::kernel::Kernel;
use reef_types::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use reef_store::{Batch, Blobs, Counters, Event, Snapshot, Store, StoreError, WatchRow};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const AGENT: &str = "reefwatch";
pub const SCREEN_THRESHOLD: f64 = 0.88;
const COOLDOWN_SECS: i64 = 86_400;
/// Default number of transactions kept in memory for scans, back-tests and case views. Beyond it the oldest tenth is
/// retired (the store keeps everything); the engine no longer stops accepting payments.
pub const DEFAULT_LEDGER_CAP: usize = 1_000_000;
pub const GNN_MAX_ENTITIES: usize = 1_500;
pub const HOLD_AT: u8 = 80;
pub const REVIEW_AT: u8 = 40;

#[derive(Debug)]
pub enum EngineError {
    Invalid(String),
    NotFound(String),
    Forbidden(String),
    Conflict(String),
    Internal(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::Invalid(s) | EngineError::NotFound(s) | EngineError::Forbidden(s) | EngineError::Conflict(s) | EngineError::Internal(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for EngineError {}
impl From<aios::Error> for EngineError {
    fn from(e: aios::Error) -> Self {
        EngineError::Internal(e.to_string())
    }
}
impl From<std::io::Error> for EngineError {
    fn from(e: std::io::Error) -> Self {
        EngineError::Internal(e.to_string())
    }
}
impl From<StoreError> for EngineError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Conflict(m) => EngineError::Conflict(m),
            other => EngineError::Internal(other.to_string()),
        }
    }
}
pub type Res<T> = Result<T, EngineError>;

fn invalid<T>(s: impl Into<String>) -> Res<T> {
    Err(EngineError::Invalid(s.into()))
}

#[derive(Clone, Debug)]
pub struct Actor {
    pub name: String,
    pub role: Role,
}

type State = Snapshot;

/// Entities changed since the last flush. Flushing reads their *current* values, so several edits to one
/// entity in one operation are stored once.
#[derive(Default)]
struct Dirty {
    txns: Vec<Txn>,
    customers: BTreeSet<String>,
    drafts: BTreeSet<String>,
    active: BTreeSet<String>,
    alerts: BTreeSet<u64>,
    cases: BTreeSet<u64>,
    lists: BTreeSet<String>,
    watchlist: bool,
    fired: Vec<String>,
    counters: bool,
    seeded: bool,
    offsets: BTreeSet<String>,
    events: Vec<Event>,
}

pub struct Engine {
    pub kernel: Kernel,
    state: State,
    ledger: Vec<Txn>,
    ledger_cap: usize,
    ledger_retired: u64,
    loop_params: typology::LoopParams,
    async_analytics: bool,
    hist: History,
    ids: HashSet<String>,
    screener: Screener,
    last_alert: HashMap<String, Ts>,
    kg_seen: HashSet<(String, String)>,
    kg_names: HashMap<String, String>,
    store: Box<dyn Store>,
    dirty: Dirty,
    defer: u32,
    poisoned: Option<String>,
    txn_total: u64,
    events_prefix: Option<String>,
    blobs: Option<Arc<dyn Blobs>>,
}

pub fn typology_of(rule_id: &str, rules: &BTreeMap<String, Rule>) -> String {
    if rule_id == typology::FAN_OUT {
        "structuring".into()
    } else if rule_id.starts_with("typology.") {
        "layering".into()
    } else if rule_id.starts_with("screen.") {
        "screening".into()
    } else if rule_id.starts_with("graph.") {
        "network".into()
    } else {
        rules.get(rule_id).map(|r| r.typology.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| "other".into())
    }
}

impl Engine {
    pub fn new(kernel: Kernel, mut store: Box<dyn Store>) -> Res<Engine> {
        let loaded = store.load()?;
        let mut e = Engine { kernel, state: loaded.snapshot, ledger: vec![], ledger_cap: DEFAULT_LEDGER_CAP, ledger_retired: 0, loop_params: typology::LoopParams::default(), async_analytics: false, hist: History::default(), ids: HashSet::new(), screener: Screener::new(vec![], SCREEN_THRESHOLD), last_alert: HashMap::new(), kg_seen: HashSet::new(), kg_names: HashMap::new(), store, dirty: Dirty::default(), defer: 0, poisoned: None, txn_total: loaded.txn_total, events_prefix: None, blobs: None };
        if !e.state.seeded {
            e.seed_defaults();
        }
        for t in loaded.txns {
            e.ids.insert(t.id.clone());
            e.hist.record(&t);
            e.index_kg(&t);
            e.ledger.push(t);
        }
        for a in &e.state.alerts {
            let k = format!("{}|{}", a.account, a.rule_id);
            let v = e.last_alert.entry(k).or_insert(0);
            *v = (*v).max(a.ts);
        }
        e.rebuild_screener();
        e.flush()?;
        Ok(e)
    }

    /// A copy of everything the engine persists (except the ledger). Used by tests to prove a reload is lossless.
    pub fn state_snapshot(&self) -> Snapshot {
        self.state.clone()
    }

    pub fn store_description(&self) -> String {
        self.store.describe()
    }

    /// Hold persistence until [`end_batch`](Self::end_batch): many transactions, one atomic write.
    pub fn begin_batch(&mut self) {
        self.defer += 1;
    }
    pub fn end_batch(&mut self) -> Res<()> {
        self.defer = self.defer.saturating_sub(1);
        self.flush()
    }

    fn seed_defaults(&mut self) {
        self.state.lists.insert("high_risk_jurisdictions".into(), ["XA", "XB", "XC"].iter().map(|s| s.to_string()).collect());
        self.dirty.lists.insert("high_risk_jurisdictions".into());
        for r in crate::demo::default_rules() {
            self.dirty.drafts.insert(r.id.clone());
            self.dirty.active.insert(r.id.clone());
            self.state.drafts.insert(r.id.clone(), r.clone());
            self.state.active.insert(r.id.clone(), r);
        }
        self.dirty.watchlist = true;
        self.state.watchlist = screening::synthetic_demo_list().into_iter().map(|w| WatchRow { name: w.name, aliases: w.aliases, list: w.list, country: w.country }).collect();
        self.state.seeded = true;
        self.dirty.seeded = true;
    }

    fn rebuild_screener(&mut self) {
        let entries = self.state.watchlist.iter().map(|w| WatchEntry { name: w.name.clone(), aliases: w.aliases.clone(), list: w.list.clone(), country: w.country.clone() }).collect();
        self.screener = Screener::new(entries, SCREEN_THRESHOLD);
    }

    fn now(&self) -> i64 {
        self.kernel.env.clock.now() as i64
    }

    fn audit(&self, actor: &str, event: &str, detail: impl AsRef<str>) {
        // The audit chain is the system of record; a failure here must be loud, not silent.
        if let Err(e) = self.kernel.audit.log(0, actor, event, detail.as_ref()) {
            eprintln!("reefwatch: AUDIT WRITE FAILED for {event}: {e}");
        }
    }

    // ------------------------------------------------------------------ persistence

    fn writable(&self) -> Res<()> {
        match &self.poisoned {
            Some(m) => Err(EngineError::Internal(format!("storage failed earlier ({m}); restart to reload the last stored state"))),
            None => Ok(()),
        }
    }

    /// Record a one-time key (dedupe marker). Returns true the first time.
    fn fire(&mut self, key: String) -> bool {
        if self.state.fired.insert(key.clone()) {
            self.dirty.fired.push(key);
            true
        } else {
            false
        }
    }

    /// Store everything changed since the last flush as one atomic batch. If the store refuses, memory is now
    /// ahead of durable state, so the engine stops accepting writes (fail-stop) rather than drift silently.
    fn flush(&mut self) -> Res<()> {
        if self.defer > 0 {
            return Ok(());
        }
        let s = &self.state;
        let d = std::mem::take(&mut self.dirty);
        let mut b = Batch { txns: d.txns, fired: d.fired, seeded: d.seeded, events: d.events, ..Batch::default() };
        b.offsets = d.offsets.iter().filter_map(|k| s.offsets.get(k).map(|v| (k.clone(), *v))).collect();
        b.customers = d.customers.iter().filter_map(|k| s.customers.get(k).cloned()).collect();
        b.drafts = d.drafts.iter().filter_map(|k| s.drafts.get(k).cloned()).collect();
        b.active = d.active.iter().filter_map(|k| s.active.get(k).cloned()).collect();
        b.alerts = d.alerts.iter().filter_map(|id| s.alerts.binary_search_by_key(id, |a| a.id).ok().map(|i| s.alerts[i].clone())).collect();
        b.cases = d.cases.iter().filter_map(|id| s.cases.iter().find(|c| c.id == *id).cloned()).collect();
        b.lists = d.lists.iter().filter_map(|k| s.lists.get(k).map(|v| (k.clone(), v.clone()))).collect();
        if d.watchlist {
            b.watchlist = Some(s.watchlist.clone());
        }
        if d.counters {
            b.counters = Some(Counters { next_alert: s.next_alert, next_case: s.next_case, seq: s.seq, next_event: s.next_event });
        }
        if b.is_empty() {
            return Ok(());
        }
        match self.store.apply(&b) {
            Ok(()) => Ok(()),
            Err(e) => {
                eprintln!("reefwatch: STORAGE FAILURE, refusing further writes: {e}");
                self.poisoned = Some(e.to_string());
                Err(EngineError::from(e))
            }
        }
    }

    // ------------------------------------------------------------------ customers & screening

    pub fn upsert_customer(&mut self, c: Customer, actor: &str) -> Res<Vec<ScreenHit>> {
        self.writable()?;
        if c.id.trim().is_empty() || c.id.len() > 64 || c.name.trim().is_empty() || c.name.len() > 200 {
            return invalid("customer needs an id (<=64 chars) and a name (<=200 chars)");
        }
        if let Err(e) = rules::validate_attrs(&c.attributes) {
            return invalid(format!("attributes: {e}"));
        }
        let hits = self.screener.screen(&c.name);
        let is_new = !self.state.customers.contains_key(&c.id);
        self.audit(actor, if is_new { "customer.create" } else { "customer.update" }, format!("id={} tier={:?} pep={}", c.id, c.risk_tier, c.pep));
        let (id, name, opened) = (c.id.clone(), c.name.clone(), c.opened_ts);
        self.state.customers.insert(c.id.clone(), c);
        self.dirty.customers.insert(id.clone());
        if let Some(h) = hits.first() {
            let key = format!("sc:{id}:{}", h.matched);
            if self.fire(key) {
                self.raise(opened.max(self.now()), &id, "onboarding", "screen.customer", "Customer name matches a watchlist entry", 1, Severity::High, (h.score * 100.0).round() as u8, false, vec![Evidence { label: "customer name".into(), observed: name, threshold: format!("watchlist '{}' ({})", h.list, h.matched) }, Evidence { label: "similarity".into(), observed: format!("{:.3}", h.score), threshold: format!("≥ {SCREEN_THRESHOLD}") }, Evidence { label: "basis".into(), observed: h.why.clone(), threshold: String::new() }]);
            }
        }
        self.flush()?;
        Ok(hits)
    }

    pub fn customers(&self) -> Vec<Customer> {
        self.state.customers.values().cloned().collect()
    }

    pub fn screen(&self, name: &str) -> Res<Vec<ScreenHit>> {
        if name.trim().is_empty() || name.len() > 300 {
            return invalid("name must be 1-300 characters");
        }
        Ok(self.screener.screen(name))
    }

    pub fn watchlist_size(&self) -> usize {
        self.screener.len()
    }

    pub fn load_watchlist(&mut self, csv: &str, actor: &Actor) -> Res<usize> {
        self.writable()?;
        need(actor, Role::Admin, "load a watchlist")?;
        let rows = screening::parse_watchlist_csv(csv).map_err(EngineError::Invalid)?;
        if rows.is_empty() {
            return invalid("watchlist is empty");
        }
        let n = rows.len();
        self.state.watchlist = rows.into_iter().map(|w| WatchRow { name: w.name, aliases: w.aliases, list: w.list, country: w.country }).collect();
        self.dirty.watchlist = true;
        self.rebuild_screener();
        self.audit(&actor.name, "watchlist.load", format!("entries={n}"));
        self.flush()?;
        Ok(n)
    }

    pub fn set_list(&mut self, name: &str, values: Vec<String>, actor: &Actor) -> Res<()> {
        self.writable()?;
        need(actor, Role::Admin, "edit a reference list")?;
        if name.is_empty() || name.len() > 48 || values.len() > 5000 {
            return invalid("list name 1-48 chars, at most 5000 values");
        }
        let set: BTreeSet<String> = values.into_iter().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).collect();
        self.audit(&actor.name, "list.set", format!("list={name} size={}", set.len()));
        self.state.lists.insert(name.to_string(), set);
        self.dirty.lists.insert(name.to_string());
        self.flush()
    }

    pub fn lists(&self) -> &Lists {
        &self.state.lists
    }

    // ------------------------------------------------------------------ ingest

    fn validate_txn(&self, t: &Txn) -> Res<()> {
        if t.id.is_empty() || t.id.len() > 80 || t.account.is_empty() || t.account.len() > 64 || t.counterparty.len() > 200 || t.memo.len() > 500 {
            return invalid("id/account required; field length limit exceeded");
        }
        if let Err(e) = rules::validate_attrs(&t.attributes) {
            return invalid(&format!("attributes: {e}"));
        }
        if t.amount_minor <= 0 || t.amount_minor > 1_000_000_000_000 {
            return invalid("amount_minor must be positive and under 10^12");
        }
        if t.currency.len() != 3 || !t.currency.bytes().all(|b| b.is_ascii_uppercase()) {
            return invalid("currency must be a 3-letter uppercase code");
        }
        if t.ts < 0 || t.ts > self.now() + 86_400 * 2 {
            return invalid("timestamp out of range");
        }
        Ok(())
    }

    fn index_kg(&mut self, t: &Txn) {
        // Only monitored<->monitored flows enter the knowledge graph; external names would bloat it.
        if !self.state.customers.contains_key(&t.counterparty) || t.counterparty == t.account {
            return;
        }
        let (payer, payee) = match t.direction {
            Direction::Out => (&t.account, &t.counterparty),
            Direction::In => (&t.counterparty, &t.account),
        };
        if self.kg_seen.insert((payer.clone(), payee.clone())) {
            self.kg_names.insert(aios::kg::norm_name(payer), payer.clone());
            self.kg_names.insert(aios::kg::norm_name(payee), payee.clone());
            if let Err(e) = self.kernel.kg.assert_fact(payer, "paid", payee, 0.9, "reef-ledger") {
                eprintln!("reefwatch: kg assert failed: {e}");
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn raise(&mut self, ts: Ts, account: &str, txn_id: &str, rule_id: &str, name: &str, version: u32, sev: Severity, score: u8, shadow: bool, evidence: Vec<Evidence>) -> Alert {
        self.state.next_alert += 1;
        let a = Alert { id: self.state.next_alert, ts, account: account.into(), txn_id: txn_id.into(), rule_id: rule_id.into(), rule_name: name.into(), rule_version: version, severity: sev, score, shadow, evidence, status: AlertStatus::Open, case_id: None };
        if !shadow {
            self.audit("engine", "alert.raise", format!("alert={} account={} rule={}@{} score={} txn={}", a.id, account, rule_id, version, score, txn_id));
        }
        let k = format!("{account}|{rule_id}");
        let v = self.last_alert.entry(k).or_insert(0);
        *v = (*v).max(ts);
        self.state.alerts.push(a.clone());
        self.dirty.alerts.insert(a.id);
        self.dirty.counters = true;
        self.emit("alerts", account, "alert.raised", serde_json::to_value(&a).unwrap_or_default());
        a
    }

    fn in_cooldown(&self, account: &str, rule_id: &str, ts: Ts) -> bool {
        self.last_alert.get(&format!("{account}|{rule_id}")).is_some_and(|last| ts - last < COOLDOWN_SECS && ts >= *last)
    }

    pub fn ingest(&mut self, t: Txn) -> Res<TxnDecision> {
        self.writable()?;
        self.validate_txn(&t)?;
        if self.ids.contains(&t.id) {
            return Err(EngineError::Conflict(format!("transaction '{}' already ingested", t.id)));
        }
        if self.ledger.len() >= self.ledger_cap {
            let k = (self.ledger_cap / 10).max(1).min(self.ledger.len());
            for old in self.ledger.drain(..k) {
                self.ids.remove(&old.id);
            }
            self.ledger_retired += k as u64;
        }
        if self.store.has_txn(&t.id)? {
            return Err(EngineError::Conflict(format!("transaction '{}' already ingested", t.id)));
        }
        self.dirty.txns.push(t.clone());
        self.txn_total += 1;
        self.ids.insert(t.id.clone());
        self.hist.record(&t);
        self.index_kg(&t);
        let cust = self.state.customers.get(&t.account).cloned();

        // 1. Operator rules.
        struct M {
            id: String,
            name: String,
            version: u32,
            sev: Severity,
            score: u8,
            shadow: bool,
            ev: Vec<Evidence>,
        }
        let mut matched: Vec<M> = vec![];
        {
            let ctx = EvalCtx { txn: &t, customer: cust.as_ref(), hist: &self.hist, lists: &self.state.lists };
            for r in self.state.active.values() {
                let shadow = match r.mode {
                    RuleMode::Live => false,
                    RuleMode::Shadow => true,
                    _ => continue,
                };
                let mut ev = vec![];
                if rules::eval(&r.expr, &ctx, &mut ev) {
                    matched.push(M { id: r.id.clone(), name: r.name.clone(), version: r.version, sev: r.severity, score: r.score, shadow, ev });
                }
            }
        }
        // 2. Built-in behavioural typologies.
        let mut findings: Vec<Finding> = vec![];
        findings.extend(typology::pass_through(&self.hist, &t));
        findings.extend(typology::mule_hub(&self.hist, &t));
        if !self.async_analytics {
            findings.extend(typology::fan_out(&self.hist, &t));
            findings.extend(typology::loop_closed(&self.hist, &t, &self.loop_params));
        }
        // 3. Counterparty screening (only free-text names; monitored accounts are not screened here).
        let mut screening_hits = vec![];
        if !self.state.customers.contains_key(&t.counterparty) {
            screening_hits = self.screener.screen(&t.counterparty);
        }

        let mut raised: Vec<Alert> = vec![];
        let mut shadow_n = 0usize;
        let mut live_scores: Vec<u8> = vec![];
        for m in matched {
            if m.shadow {
                shadow_n += 1;
                if !self.in_cooldown(&t.account, &format!("shadow:{}", m.id), t.ts) {
                    self.raise(t.ts, &t.account, &t.id, &m.id, &m.name, m.version, m.sev, m.score, true, m.ev);
                    self.last_alert.insert(format!("{}|shadow:{}", t.account, m.id), t.ts);
                }
                continue;
            }
            live_scores.push(m.score);
            if !self.in_cooldown(&t.account, &m.id, t.ts) {
                raised.push(self.raise(t.ts, &t.account, &t.id, &m.id, &m.name, m.version, m.sev, m.score, false, m.ev));
            }
        }
        for mut f in findings {
            // Operators can retune or switch off a built-in typology through the `typology_scores` list
            // (entries `rule_id=score`; 0 switches it off). Calibration output feeds straight into it.
            match self.typology_score(f.rule_id) {
                Some(0) => continue,
                Some(s) => f.score = s,
                None => {}
            }
            live_scores.push(f.score);
            if self.fire(f.dedupe.clone()) {
                raised.push(self.raise(t.ts, &f.account, &t.id, f.rule_id, f.name, 1, f.severity, f.score, false, f.evidence));
            }
        }
        for h in screening_hits.iter().take(3) {
            let score = ((h.score * 100.0).round() as u8).min(100);
            live_scores.push(score);
            let key = format!("sw:{}:{}:{}", t.account, t.id, h.matched);
            if self.fire(key) {
                let ev = vec![Evidence { label: "counterparty name".into(), observed: h.query.clone(), threshold: format!("watchlist '{}' entry '{}'", h.list, h.matched) }, Evidence { label: "similarity".into(), observed: format!("{:.3}", h.score), threshold: format!("≥ {SCREEN_THRESHOLD}") }, Evidence { label: "basis".into(), observed: h.why.clone(), threshold: String::new() }];
                raised.push(self.raise(t.ts, &t.account, &t.id, "screen.counterparty", "Counterparty matches a watchlist entry", 1, Severity::High, score, false, ev));
            }
        }
        let risk = rules::fuse(&live_scores);
        let action = if risk >= HOLD_AT {
            Action::Hold
        } else if risk >= REVIEW_AT {
            Action::Review
        } else {
            Action::Allow
        };
        self.ledger.push(t.clone());
        if action != Action::Allow {
            let ids: Vec<u64> = raised.iter().map(|a| a.id).collect();
            self.emit("decisions", &t.account, "txn.decision", serde_json::json!({ "txn_id": t.id, "account": t.account, "action": action, "risk_score": risk, "alert_ids": ids }));
        }
        self.flush()?;
        Ok(TxnDecision { txn_id: t.id, action, risk_score: risk, alerts: raised, shadow_alerts: shadow_n, screening: screening_hits })
    }

    // ------------------------------------------------------------------ outgoing events (transactional outbox)

    /// Start recording events for the stream relay. Topics are `{prefix}alerts`, `cases`, `rules`, `decisions` and
    /// `txns.dlq`. Off by default: with no relay attached, the outbox would only grow.
    pub fn enable_events(&mut self, prefix: &str) {
        self.events_prefix = Some(prefix.to_string());
    }

    fn emit(&mut self, topic: &str, key: &str, kind: &str, data: serde_json::Value) {
        let Some(prefix) = &self.events_prefix else { return };
        self.state.next_event += 1;
        let seq = self.state.next_event;
        let payload = serde_json::json!({ "id": seq, "type": kind, "ts": self.now(), "data": data });
        self.dirty.events.push(Event { seq, topic: format!("{prefix}{topic}"), key: key.to_string(), payload });
        self.dirty.counters = true;
    }

    /// The next stream offset to read for `topic/partition` (None: never consumed).
    pub fn stream_offset(&self, topic: &str, partition: i32) -> Option<i64> {
        self.state.offsets.get(&format!("{topic}/{partition}")).copied()
    }

    /// Ingest messages read from the stream. The new offset is stored in the same atomic batch as the
    /// transactions it produced, so with PostgreSQL a crash can neither lose nor double-apply a message.
    /// Duplicates (redelivery) are skipped; unreadable or invalid messages go to the dead-letter topic.
    pub fn ingest_stream(&mut self, topic: &str, partition: i32, msgs: &[StreamMsg]) -> Res<StreamOutcome> {
        self.writable()?;
        let key = format!("{topic}/{partition}");
        let mut out = StreamOutcome { next_offset: self.state.offsets.get(&key).copied().unwrap_or(0), ..Default::default() };
        if msgs.is_empty() {
            return Ok(out);
        }
        self.begin_batch();
        let mut failure = None;
        'msgs: for m in msgs {
            let parsed: Result<Vec<Txn>, String> = match serde_json::from_slice::<serde_json::Value>(&m.value) {
                Ok(v) if v.is_array() => serde_json::from_value(v).map_err(|e| e.to_string()),
                Ok(v) => serde_json::from_value::<Txn>(v).map(|t| vec![t]).map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            match parsed {
                Err(why) => {
                    out.rejected += 1;
                    self.dead_letter(topic, partition, m, &format!("not a transaction: {why}"));
                }
                Ok(list) => {
                    for t in list {
                        match self.ingest(t) {
                            Ok(_) => out.ingested += 1,
                            Err(EngineError::Conflict(c)) if c.contains("already ingested") => out.duplicates += 1,
                            Err(EngineError::Invalid(why)) => {
                                out.rejected += 1;
                                self.dead_letter(topic, partition, m, &why);
                            }
                            Err(other) => {
                                failure = Some(other);
                                break 'msgs;
                            }
                        }
                    }
                }
            }
            out.next_offset = m.offset + 1;
        }
        self.state.offsets.insert(key.clone(), out.next_offset);
        self.dirty.offsets.insert(key);
        let flushed = self.end_batch();
        if let Some(f) = failure {
            return Err(f);
        }
        flushed?;
        Ok(out)
    }

    fn dead_letter(&mut self, topic: &str, partition: i32, m: &StreamMsg, why: &str) {
        let mut body = String::from_utf8_lossy(&m.value).to_string();
        body.truncate(16 * 1024);
        eprintln!("reefwatch: rejected stream message {topic}/{partition}@{}: {why}", m.offset);
        self.emit("txns.dlq", &format!("{topic}/{partition}/{}", m.offset), "txn.rejected", serde_json::json!({ "source": { "topic": topic, "partition": partition, "offset": m.offset }, "error": why, "payload": body }));
    }

    // ------------------------------------------------------------------ object storage: evidence, exports, archives

    pub fn set_blobs(&mut self, b: Arc<dyn Blobs>) {
        self.blobs = Some(b);
    }

    pub fn blobs_description(&self) -> Option<String> {
        self.blobs.as_ref().map(|b| b.describe())
    }

    fn blobs(&self) -> Res<&Arc<dyn Blobs>> {
        self.blobs.as_ref().ok_or_else(|| EngineError::Conflict("object storage is not configured on this instance".into()))
    }

    /// Attach a file to an open case. The server hashes it; the hash goes into the case and the audit chain.
    pub fn add_evidence(&mut self, case_id: u64, actor: &Actor, name: &str, content_type: &str, bytes: &[u8]) -> Res<Case> {
        self.writable()?;
        need(actor, Role::Analyst, "attach evidence")?;
        let ctype = evidence_type(content_type).ok_or_else(|| EngineError::Invalid(format!("content type '{content_type}' is not allowed; use pdf, png, jpeg, txt, csv, json or docx")))?;
        let safe = safe_name(name).ok_or_else(|| EngineError::Invalid("file name must be 1-100 characters of letters, digits, space, dot, dash or underscore".into()))?;
        if bytes.is_empty() || bytes.len() > MAX_EVIDENCE {
            return invalid(&format!("a file must be between 1 byte and {} MiB", MAX_EVIDENCE >> 20));
        }
        let blobs = self.blobs()?.clone();
        let sha = hex_sha256(bytes);
        let case = self.state.cases.iter().find(|c| c.id == case_id).ok_or_else(|| EngineError::NotFound(format!("no case {case_id}")))?;
        if case.status == CaseStatus::Closed {
            return Err(EngineError::Conflict("the case is closed; evidence cannot be added".into()));
        }
        if case.evidence.len() >= MAX_EVIDENCE_FILES {
            return Err(EngineError::Conflict(format!("a case holds at most {MAX_EVIDENCE_FILES} files")));
        }
        if case.evidence.iter().any(|e| e.sha256 == sha) {
            return Err(EngineError::Conflict("this exact file is already attached to the case".into()));
        }
        let key = format!("evidence/case-{case_id}/{}-{safe}", &sha[..16]);
        blobs.put(&key, bytes, ctype)?;
        let ts = self.now();
        let file = EvidenceFile { name: safe.clone(), content_type: ctype.into(), size: bytes.len() as u64, sha256: sha.clone(), key, added_by: actor.name.clone(), ts };
        let c = self.state.cases.iter_mut().find(|c| c.id == case_id).expect("checked above");
        c.evidence.push(file);
        let out = c.clone();
        self.dirty.cases.insert(case_id);
        self.audit(&actor.name, "evidence.add", format!("case={case_id} name={safe} size={} sha256={sha}", bytes.len()));
        self.flush()?;
        Ok(out)
    }

    /// Fetch an attached file and verify it still matches the hash recorded when it was attached.
    pub fn evidence_bytes(&self, case_id: u64, index: usize, actor: &Actor) -> Res<(EvidenceFile, Vec<u8>)> {
        let case = self.state.cases.iter().find(|c| c.id == case_id).ok_or_else(|| EngineError::NotFound(format!("no case {case_id}")))?;
        let f = case.evidence.get(index).ok_or_else(|| EngineError::NotFound(format!("case {case_id} has no file #{index}")))?.clone();
        let bytes = self.blobs()?.get(&f.key)?.ok_or_else(|| EngineError::Conflict(format!("file '{}' is missing from object storage", f.name)))?;
        if hex_sha256(&bytes) != f.sha256 {
            self.audit(&actor.name, "evidence.integrity_failure", format!("case={case_id} name={} expected_sha256={}", f.name, f.sha256));
            return Err(EngineError::Conflict(format!("file '{}' no longer matches the hash recorded when it was attached; it may have been altered in storage", f.name)));
        }
        self.audit(&actor.name, "evidence.read", format!("case={case_id} name={} sha256={}", f.name, f.sha256));
        Ok((f, bytes))
    }

    /// Write a self-contained Markdown record of a case to object storage and log its hash in the audit chain.
    pub fn export_case(&mut self, case_id: u64, actor: &Actor) -> Res<ArchiveRef> {
        need(actor, Role::Officer, "export a case")?;
        let blobs = self.blobs()?.clone();
        let c = self.case(case_id)?;
        let mut md = format!("# Case {} — {} ({})\n\n", c.id, c.subject_name, c.subject);
        md += &format!("- Opened: {}\n- Status: {:?}\n- Disposition: {}\n- Peak severity: {:?}\n- Exported by {} at {}\n\n", fmt_ts(c.opened_ts), c.status, c.disposition.map(|d| format!("{d:?}")).unwrap_or_else(|| "none".into()), c.peak_severity, actor.name, fmt_ts(self.now()));
        md += "## Alerts\n\n";
        for id in &c.alert_ids {
            if let Some(a) = self.state.alerts.iter().find(|a| a.id == *id) {
                md += &format!("### Alert {} — {} (score {}, {:?})\n{} · txn {}\n\n", a.id, a.rule_name, a.score, a.severity, fmt_ts(a.ts), a.txn_id);
                for e in &a.evidence {
                    md += &format!("- {}: {}{}\n", e.label, e.observed, if e.threshold.is_empty() { String::new() } else { format!(" (threshold: {})", e.threshold) });
                }
                md += "\n";
            }
        }
        md += "## Investigation notes\n\n";
        for n in &c.notes {
            md += &format!("- {} — {}: {}\n", fmt_ts(n.ts), n.author, n.text);
        }
        md += &format!("\n## Draft report\n\n{}\n\n## Attached files\n\n", c.report_draft);
        for f in &c.evidence {
            md += &format!("- {} ({}, {} bytes) sha256 {} — added by {}\n", f.name, f.content_type, f.size, f.sha256, f.added_by);
        }
        let bytes = md.into_bytes();
        let sha = hex_sha256(&bytes);
        let key = format!("exports/case-{case_id}/{}-{}.md", self.now(), &sha[..12]);
        blobs.put(&key, &bytes, "text/markdown")?;
        self.audit(&actor.name, "case.export", format!("case={case_id} key={key} sha256={sha}"));
        Ok(ArchiveRef { key, sha256: sha, size: bytes.len() as u64 })
    }

    /// Copy the whole audit chain, with its verification result, to object storage (an off-box copy).
    pub fn archive_audit(&mut self, actor: &Actor) -> Res<ArchiveRef> {
        need(actor, Role::Admin, "archive the audit chain")?;
        let blobs = self.blobs()?.clone();
        let status = self.audit_status();
        let mut out = Vec::new();
        for x in self.kernel.audit.entries().iter() {
            serde_json::to_writer(&mut out, &AuditRow { seq: x.seq, ts: x.ts, actor: x.agent.clone(), event: x.event.clone(), detail: x.detail.clone() }).map_err(|e| EngineError::Internal(e.to_string()))?;
            out.push(b'\n');
        }
        serde_json::to_writer(&mut out, &serde_json::json!({ "verification": status, "archived_at": self.now(), "archived_by": actor.name })).map_err(|e| EngineError::Internal(e.to_string()))?;
        out.push(b'\n');
        let sha = hex_sha256(&out);
        let key = format!("audit/{}-{}.jsonl", self.now(), &sha[..12]);
        blobs.put(&key, &out, "application/x-ndjson")?;
        self.audit(&actor.name, "audit.archive", format!("key={key} entries={} sha256={sha}", status.entries));
        Ok(ArchiveRef { key, sha256: sha, size: out.len() as u64 })
    }

    pub fn list_archive(&self, prefix: &str) -> Res<Vec<(String, u64)>> {
        Ok(self.blobs()?.list(prefix, 500)?.into_iter().map(|b| (b.key, b.size)).collect())
    }

    // ------------------------------------------------------------------ graph scan (cycles + link model)

    pub fn scan_graph(&mut self) -> Res<ScanReport> {
        self.scan_graph_window(30)
    }

    /// Like [`scan_graph`](Self::scan_graph) but looks for round-trip loops in the last `days` days of ledger time.
    /// The link model is skipped above [`GNN_MAX_ENTITIES`] monitored-to-monitored entities: its dense training took
    /// minutes at ~3,500 accounts while holding the engine lock, so it is reported as skipped rather than run.
    pub fn scan_graph_window(&mut self, days: i64) -> Res<ScanReport> {
        self.writable()?;
        let days = days.clamp(1, 3650);
        let mut rep = ScanReport::default();
        let latest = self.ledger.iter().map(|t| t.ts).max().unwrap_or(0);
        let monitored: BTreeSet<String> = self.state.customers.keys().cloned().collect();
        let t0 = std::time::Instant::now();
        let findings = if self.async_analytics { vec![] } else { typology::round_trip_cycles(&self.ledger, &monitored, latest - days * 86_400) };
        if std::env::var_os("REEF_TRACE").is_some() { eprintln!("trace: cycles search {:.1}s, {} found", t0.elapsed().as_secs_f64(), findings.len()); }
        rep.cycles_found = findings.len();
        for f in findings {
            if self.fire(f.dedupe.clone()) {
                self.raise(latest, &f.account, "graph-scan", f.rule_id, f.name, 1, f.severity, f.score, false, f.evidence);
                rep.new_alerts += 1;
            }
        }

        // Link model: advisory "this payment relationship is structurally unexpected", only surfaced where
        // it touches an account that is already flagged, to keep the signal useful.
        let skip_gnn = self.kg_names.len() > GNN_MAX_ENTITIES;
        if skip_gnn {
            rep.gnn_note = format!("link model skipped: {} entities exceeds the {GNN_MAX_ENTITIES} limit", self.kg_names.len());
        }
        match if skip_gnn { Err(aios::Error::Invalid("skipped".into())) } else { self.kernel.gnn.train_link() } {
            Ok(r) => {
                rep.gnn_trained = true;
                rep.holdout_auc = r.holdout_auc;
                rep.baseline_auc = r.baseline_auc;
                rep.gnn_note = format!("trained on {} accounts / {} relationships", r.nodes, r.facts);
                if let Ok(scores) = self.kernel.gnn.edge_scores() {
                    let mut surprises: Vec<f64> = scores.iter().map(|s| s.surprise).collect();
                    surprises.sort_by(|a, b| a.total_cmp(b));
                    if let Some(&p95) = surprises.get(surprises.len() * 95 / 100) {
                        let flagged: HashSet<String> = self.state.alerts.iter().filter(|a| !a.shadow && a.status != AlertStatus::Dismissed).map(|a| a.account.clone()).collect();
                        for s in scores.iter().filter(|s| s.surprise >= p95) {
                            let a = self.kg_names.get(&aios::kg::norm_name(&s.a_name)).cloned().unwrap_or_else(|| s.a_name.clone());
                            let b = self.kg_names.get(&aios::kg::norm_name(&s.b_name)).cloned().unwrap_or_else(|| s.b_name.clone());
                            let near = if flagged.contains(&a) {
                                a.clone()
                            } else if flagged.contains(&b) {
                                b.clone()
                            } else {
                                continue;
                            };
                            let key = format!("gl:{a}>{b}");
                            if self.fire(key) {
                                let ev = vec![Evidence { label: "relationship".into(), observed: format!("{a} → {b}"), threshold: String::new() }, Evidence { label: "link-model surprise (advisory)".into(), observed: format!("{:.3}", s.surprise), threshold: format!("≥ p95 = {p95:.3}") }, Evidence { label: "sheaf energy".into(), observed: format!("{:.3}", s.energy), threshold: String::new() }, Evidence { label: "adjacent to flagged account".into(), observed: near.clone(), threshold: String::new() }];
                                self.raise(latest, &near, "graph-scan", "graph.link_surprise", "Structurally unexpected link next to a flagged account", 1, Severity::Medium, 35, false, ev);
                                rep.link_alerts += 1;
                                rep.new_alerts += 1;
                            }
                        }
                    }
                }
            }
            Err(e) => {
                if !skip_gnn {
                    rep.gnn_note = format!("link model not trained: {e}");
                }
            }
        }
        self.audit("engine", "graph.scan", format!("cycles={} new_alerts={} gnn={}", rep.cycles_found, rep.new_alerts, rep.gnn_trained));
        self.flush()?;
        Ok(rep)
    }

    // ------------------------------------------------------------------ rules lifecycle

    pub fn rules(&self) -> Vec<RuleView> {
        let pending: HashMap<String, u64> = self.pending_requests().into_iter().filter(|(_, r)| matches!(r.action.as_str(), "publish_rule" | "retire_rule")).filter_map(|(id, r)| r.args.get("rule_id").map(|rid| (rid.clone(), id))).collect();
        self.state.drafts.values().map(|d| RuleView { draft: d.clone(), active: self.state.active.get(&d.id).cloned(), pending_approval: pending.get(&d.id).copied() }).collect()
    }

    pub fn save_draft(&mut self, mut r: Rule, actor: &Actor) -> Res<Rule> {
        self.writable()?;
        need(actor, Role::Officer, "edit rules")?;
        rules::validate_rule(&r, &self.state.lists).map_err(|e| EngineError::Invalid(e.join("; ")))?;
        r.mode = RuleMode::Draft;
        r.author = actor.name.clone();
        r.version = self.state.active.get(&r.id).map(|a| a.version).unwrap_or(0);
        self.audit(&actor.name, "rule.draft", format!("rule={} digest={}", r.id, &rule_digest(&r)[..16]));
        self.state.drafts.insert(r.id.clone(), r.clone());
        self.dirty.drafts.insert(r.id.clone());
        self.flush()?;
        Ok(r)
    }

    fn draft(&self, id: &str) -> Res<&Rule> {
        self.state.drafts.get(id).ok_or_else(|| EngineError::NotFound(format!("no rule '{id}'")))
    }

    pub fn backtest(&self, rule_id: &str) -> Res<BacktestReport> {
        let rule = self.draft(rule_id)?;
        rules::validate_rule(rule, &self.state.lists).map_err(|e| EngineError::Invalid(e.join("; ")))?;
        let mut txns: Vec<&Txn> = self.ledger.iter().collect();
        txns.sort_by_key(|t| t.ts);
        let skip = txns.len().saturating_sub(250_000);
        let txns = &txns[skip..];
        let mut h = History::default();
        let mut alerts: Vec<Alert> = vec![];
        let mut last: HashMap<String, Ts> = HashMap::new();
        let mut flagged_live: HashSet<String> = HashSet::new();
        let mut cand_accounts: BTreeSet<String> = BTreeSet::new();
        for (i, t) in txns.iter().enumerate() {
            h.record(t);
            let cust = self.state.customers.get(&t.account);
            let ctx = EvalCtx { txn: t, customer: cust, hist: &h, lists: &self.state.lists };
            let mut ev = vec![];
            if rules::eval(&rule.expr, &ctx, &mut ev) {
                cand_accounts.insert(t.account.clone());
                let cool = last.get(&t.account).is_some_and(|l| t.ts - l < COOLDOWN_SECS);
                if !cool {
                    last.insert(t.account.clone(), t.ts);
                    alerts.push(Alert { id: i as u64, ts: t.ts, account: t.account.clone(), txn_id: t.id.clone(), rule_id: rule.id.clone(), rule_name: rule.name.clone(), rule_version: rule.version + 1, severity: rule.severity, score: rule.score, shadow: true, evidence: ev, status: AlertStatus::Open, case_id: None });
                }
            }
            for lr in self.state.active.values().filter(|r| r.mode == RuleMode::Live && r.id != rule.id) {
                if !flagged_live.contains(&t.account) && rules::eval(&lr.expr, &ctx, &mut vec![]) {
                    flagged_live.insert(t.account.clone());
                }
            }
        }
        let n = txns.len().max(1) as f64;
        let incremental: Vec<String> = cand_accounts.iter().filter(|a| !flagged_live.contains(*a)).cloned().collect();
        let sample = alerts.iter().rev().take(5).cloned().collect();
        Ok(BacktestReport { rule_id: rule.id.clone(), txns_replayed: txns.len(), alerts: alerts.len(), accounts_flagged: cand_accounts.len(), alerts_per_1000: (alerts.len() as f64 / n * 1000.0 * 100.0).round() / 100.0, incremental_accounts: incremental, sample })
    }

    /// Shadow deployment records what a rule *would* do on live traffic without raising live alerts.
    pub fn deploy_shadow(&mut self, rule_id: &str, actor: &Actor) -> Res<Rule> {
        self.writable()?;
        need(actor, Role::Officer, "deploy a rule to shadow")?;
        let mut r = self.draft(rule_id)?.clone();
        rules::validate_rule(&r, &self.state.lists).map_err(|e| EngineError::Invalid(e.join("; ")))?;
        if self.state.active.get(rule_id).is_some_and(|a| a.mode == RuleMode::Live) {
            return Err(EngineError::Conflict("rule is live; retire it (with approval) before shadowing a new version".into()));
        }
        r.mode = RuleMode::Shadow;
        r.version = self.state.active.get(rule_id).map(|a| a.version).unwrap_or(0) + 1;
        self.audit(&actor.name, "rule.shadow", format!("rule={rule_id} version={}", r.version));
        self.state.active.insert(rule_id.to_string(), r.clone());
        self.dirty.active.insert(rule_id.to_string());
        self.flush()?;
        Ok(r)
    }

    pub fn request_publish(&mut self, rule_id: &str, actor: &Actor) -> Res<ApprovalView> {
        self.writable()?;
        need(actor, Role::Officer, "request publication")?;
        let d = self.draft(rule_id)?.clone();
        rules::validate_rule(&d, &self.state.lists).map_err(|e| EngineError::Invalid(e.join("; ")))?;
        if self.pending_requests().iter().any(|(_, r)| r.args.get("rule_id").map(|x| x == rule_id).unwrap_or(false) && matches!(r.action.as_str(), "publish_rule" | "retire_rule")) {
            return Err(EngineError::Conflict("an approval for this rule is already pending".into()));
        }
        let version = self.state.active.get(rule_id).map(|a| a.version).unwrap_or(0) + 1;
        let mut args = BTreeMap::new();
        args.insert("rule_id".to_string(), rule_id.to_string());
        args.insert("version".to_string(), version.to_string());
        args.insert("digest".to_string(), rule_digest(&d));
        args.insert("summary".to_string(), format!("Publish '{}' v{version}: {}", d.name, rules::describe(&d.expr)));
        let req = self.file_approval("publish_rule", args, Risk::High, 2, "Changing live detection logic is a control change: two independent approvers are required.", actor)?;
        self.audit(&actor.name, "rule.publish.request", format!("rule={rule_id} version={version} approval={}", req.id));
        Ok(self.view_approval(&req))
    }

    pub fn request_retire(&mut self, rule_id: &str, actor: &Actor) -> Res<ApprovalView> {
        self.writable()?;
        need(actor, Role::Officer, "request retirement")?;
        let a = self.state.active.get(rule_id).ok_or_else(|| EngineError::NotFound(format!("rule '{rule_id}' is not active")))?;
        let name = a.name.clone();
        let mut args = BTreeMap::new();
        args.insert("rule_id".to_string(), rule_id.to_string());
        args.insert("summary".to_string(), format!("Retire rule '{name}'"));
        let req = self.file_approval("retire_rule", args, Risk::High, 2, "Retiring a detection rule weakens coverage: two independent approvers are required.", actor)?;
        self.audit(&actor.name, "rule.retire.request", format!("rule={rule_id} approval={}", req.id));
        Ok(self.view_approval(&req))
    }

    // ------------------------------------------------------------------ approvals (four-eyes)

    fn file_approval(&mut self, action: &str, mut args: BTreeMap<String, String>, risk: Risk, min: usize, reason: &str, actor: &Actor) -> Res<ApprovalRequest> {
        self.state.seq += 1;
        self.dirty.counters = true;
        args.insert("requested_by".into(), actor.name.clone());
        args.insert("seq".into(), self.state.seq.to_string());
        let r = self.kernel.hitl.file_n(ApprovalKind::Proposal, AGENT, 0, action, &args, risk, reason, min)?;
        self.flush()?;
        Ok(r)
    }

    fn pending_requests(&self) -> Vec<(u64, ApprovalRequest)> {
        self.kernel.hitl.pending().into_iter().filter(|r| r.agent == AGENT).map(|r| (r.id, r)).collect()
    }

    fn view_approval(&self, r: &ApprovalRequest) -> ApprovalView {
        ApprovalView { id: r.id, action: r.action.clone(), summary: r.args.get("summary").cloned().unwrap_or_default(), requested_by: r.args.get("requested_by").cloned().unwrap_or_default(), risk: r.risk.name().to_string(), status: r.status.clone(), approvers: r.approvers.clone(), needed: r.needed as usize, note: r.note.clone() }
    }

    pub fn approvals(&self) -> Vec<ApprovalView> {
        let mut v: Vec<ApprovalView> = self.kernel.hitl.all().into_iter().filter(|r| r.agent == AGENT).map(|r| self.view_approval(&r)).collect();
        v.sort_by(|a, b| (b.status == PENDING).cmp(&(a.status == PENDING)).then(b.id.cmp(&a.id)));
        v
    }

    pub fn decide(&mut self, id: u64, actor: &Actor, approve: bool, note: &str) -> Res<ApprovalView> {
        self.writable()?;
        need(actor, Role::Officer, "decide approvals")?;
        let req = self.kernel.hitl.get(id).filter(|r| r.agent == AGENT).ok_or_else(|| EngineError::NotFound(format!("no approval #{id}")))?;
        if req.status != PENDING {
            return Err(EngineError::Conflict(format!("approval #{id} is already {}", req.status)));
        }
        let requester = req.args.get("requested_by").cloned().unwrap_or_default();
        if requester == actor.name {
            return Err(EngineError::Forbidden("four-eyes rule: you cannot decide your own request".into()));
        }
        if note.len() > 1000 {
            return invalid("note too long");
        }
        let d = if approve { Decision::Approve { by: actor.name.clone(), note: note.to_string() } } else { Decision::Reject { by: actor.name.clone(), reason: if note.is_empty() { "rejected".into() } else { note.to_string() } } };
        let after = self.kernel.hitl.decide(id, d).map_err(|e| EngineError::Conflict(e.to_string()))?;
        self.audit(&actor.name, if approve { "approval.approve" } else { "approval.reject" }, format!("approval={id} action={} progress={}/{} note={}", req.action, after.approvers.len(), after.needed, note));
        match after.status.as_str() {
            APPROVED => self.apply_approved(&after, &actor.name)?,
            REJECTED => self.apply_rejected(&after, &actor.name, note)?,
            _ => {}
        }
        self.flush()?;
        Ok(self.view_approval(&self.kernel.hitl.get(id).unwrap_or(after)))
    }

    fn apply_approved(&mut self, r: &ApprovalRequest, by: &str) -> Res<()> {
        match r.action.as_str() {
            "publish_rule" => {
                let id = r.args.get("rule_id").cloned().unwrap_or_default();
                let version: u32 = r.args.get("version").and_then(|v| v.parse().ok()).unwrap_or(0);
                let draft = self.draft(&id)?.clone();
                let cur = self.state.active.get(&id).map(|a| a.version).unwrap_or(0);
                if rule_digest(&draft) != r.args.get("digest").cloned().unwrap_or_default() || cur + 1 != version {
                    self.audit(by, "rule.publish.stale", format!("rule={id}: draft changed after approval was requested; nothing published"));
                    return Err(EngineError::Conflict("the draft changed after this approval was requested; nothing was published. Re-submit.".into()));
                }
                let mut live = draft;
                live.mode = RuleMode::Live;
                live.version = version;
                self.state.active.insert(id.clone(), live);
                self.dirty.active.insert(id.clone());
                self.audit(by, "rule.publish", format!("rule={id} version={version} approvers={}", r.approvers.join("+")));
                self.emit("rules", &id, "rule.published", serde_json::json!({ "rule_id": id, "version": version, "approvers": r.approvers }));
            }
            "retire_rule" => {
                let id = r.args.get("rule_id").cloned().unwrap_or_default();
                if let Some(a) = self.state.active.get_mut(&id) {
                    a.mode = RuleMode::Retired;
                    self.dirty.active.insert(id.clone());
                }
                self.audit(by, "rule.retire", format!("rule={id} approvers={}", r.approvers.join("+")));
                self.emit("rules", &id, "rule.retired", serde_json::json!({ "rule_id": id, "approvers": r.approvers }));
            }
            "close_case" => {
                let cid: u64 = r.args.get("case_id").and_then(|v| v.parse().ok()).unwrap_or(0);
                let disp = if r.args.get("disposition").map(|d| d == "sar_recommended").unwrap_or(false) { Disposition::SarRecommended } else { Disposition::NoAction };
                if let Some(c) = self.state.cases.iter_mut().find(|c| c.id == cid) {
                    c.status = CaseStatus::Closed;
                    c.disposition = Some(disp);
                    c.approval_id = None;
                    self.dirty.cases.insert(cid);
                }
                self.audit(by, "case.close", format!("case={cid} disposition={disp:?} approvers={}", r.approvers.join("+")));
                self.emit("cases", &cid.to_string(), "case.closed", serde_json::json!({ "case_id": cid, "disposition": disp, "approvers": r.approvers }));
            }
            other => return Err(EngineError::Internal(format!("unknown approval action '{other}'"))),
        }
        Ok(())
    }

    fn apply_rejected(&mut self, r: &ApprovalRequest, by: &str, note: &str) -> Res<()> {
        if r.action == "close_case" {
            let cid: u64 = r.args.get("case_id").and_then(|v| v.parse().ok()).unwrap_or(0);
            let now = self.now();
            if let Some(c) = self.state.cases.iter_mut().find(|c| c.id == cid) {
                c.status = CaseStatus::Investigating;
                c.approval_id = None;
                c.notes.push(Note { ts: now, author: by.into(), text: format!("Closure rejected: {note}") });
                self.dirty.cases.insert(cid);
            }
        }
        self.audit(by, "approval.rejected.applied", format!("approval={} action={}", r.id, r.action));
        Ok(())
    }

    // ------------------------------------------------------------------ alerts & cases

    pub fn alerts(&self, status: Option<AlertStatus>, include_shadow: bool, limit: usize) -> Vec<Alert> {
        let mut v: Vec<Alert> = self.state.alerts.iter().filter(|a| (include_shadow || !a.shadow) && status.is_none_or(|s| a.status == s)).cloned().collect();
        v.sort_by(|a, b| b.severity.cmp(&a.severity).then(b.score.cmp(&a.score)).then(b.ts.cmp(&a.ts)));
        v.truncate(limit.min(1000));
        v
    }

    pub fn alert(&self, id: u64) -> Res<Alert> {
        self.state.alerts.iter().find(|a| a.id == id).cloned().ok_or_else(|| EngineError::NotFound(format!("no alert {id}")))
    }

    pub fn dismiss_alert(&mut self, id: u64, actor: &Actor, reason: &str) -> Res<Alert> {
        self.writable()?;
        if reason.trim().len() < 10 {
            return invalid("give a reason of at least 10 characters");
        }
        let a = self.state.alerts.iter_mut().find(|a| a.id == id).ok_or_else(|| EngineError::NotFound(format!("no alert {id}")))?;
        if a.status != AlertStatus::Open {
            return Err(EngineError::Conflict("alert is not open".into()));
        }
        if a.severity == Severity::High {
            return Err(EngineError::Forbidden("high-severity alerts cannot be dismissed directly; open a case so the closure is reviewed".into()));
        }
        a.status = AlertStatus::Dismissed;
        self.dirty.alerts.insert(id);
        let out = a.clone();
        self.audit(&actor.name, "alert.dismiss", format!("alert={id} reason={reason}"));
        self.flush()?;
        Ok(out)
    }

    pub fn cases(&self) -> Vec<Case> {
        let mut v = self.state.cases.clone();
        v.sort_by(|a, b| (a.status == CaseStatus::Closed).cmp(&(b.status == CaseStatus::Closed)).then(b.peak_severity.cmp(&a.peak_severity)).then(b.id.cmp(&a.id)));
        v
    }

    /// Every alert attached to a case, whatever its current status, oldest first.
    pub fn case_alerts(&self, id: u64) -> Res<Vec<Alert>> {
        let c = self.case(id)?;
        let mut v: Vec<Alert> = self.state.alerts.iter().filter(|a| c.alert_ids.contains(&a.id)).cloned().collect();
        v.sort_by_key(|a| (a.ts, a.id));
        Ok(v)
    }

    pub fn case_queue(&self) -> CaseQueue {
        CaseQueue { now: self.now(), cases: self.cases() }
    }

    pub fn case(&self, id: u64) -> Res<Case> {
        self.state.cases.iter().find(|c| c.id == id).cloned().ok_or_else(|| EngineError::NotFound(format!("no case {id}")))
    }

    pub fn open_case(&mut self, alert_ids: &[u64], actor: &Actor) -> Res<Case> {
        self.writable()?;
        if alert_ids.is_empty() || alert_ids.len() > 200 {
            return invalid("choose between 1 and 200 alerts");
        }
        let mut picked: Vec<Alert> = vec![];
        for id in alert_ids {
            let a = self.alert(*id)?;
            if a.shadow {
                return invalid("shadow alerts cannot be investigated; promote the rule first");
            }
            if a.status != AlertStatus::Open {
                return Err(EngineError::Conflict(format!("alert {id} is not open")));
            }
            picked.push(a);
        }
        let account = picked[0].account.clone();
        if picked.iter().any(|a| a.account != account) {
            return invalid("all alerts in a case must belong to the same account");
        }
        let cust = self.state.customers.get(&account);
        let subject_name = cust.map(|c| c.name.clone()).unwrap_or_else(|| account.clone());
        let peak = picked.iter().map(|a| a.severity).max().unwrap();
        self.state.next_case += 1;
        self.dirty.counters = true;
        let id = self.state.next_case;
        let report = self.build_report(&account, &picked);
        let opened = self.now();
        let priority = match peak { Severity::High => Priority::High, Severity::Medium => Priority::Medium, Severity::Low => Priority::Low };
        let case = Case { id, opened_ts: opened, subject: account.clone(), subject_name, alert_ids: alert_ids.to_vec(), status: CaseStatus::Open, disposition: None, notes: vec![], approval_id: None, report_draft: report, peak_severity: peak, evidence: vec![], assignee: None, priority, due_ts: Some(opened + priority.sla_secs()), activity: vec![Note { ts: opened, author: actor.name.clone(), text: format!("Case opened with {} alert{}; priority {} (from the most severe alert).", alert_ids.len(), if alert_ids.len() == 1 { "" } else { "s" }, priority.label()) }] };
        for a in self.state.alerts.iter_mut().filter(|a| alert_ids.contains(&a.id)) {
            a.status = AlertStatus::InCase;
            a.case_id = Some(id);
            self.dirty.alerts.insert(a.id);
        }
        self.audit(&actor.name, "case.open", format!("case={id} account={account} alerts={}", alert_ids.len()));
        self.state.cases.push(case.clone());
        self.dirty.cases.insert(id);
        self.emit("cases", &id.to_string(), "case.opened", serde_json::to_value(&case).unwrap_or_default());
        self.flush()?;
        Ok(case)
    }

    fn build_report(&self, account: &str, alerts: &[Alert]) -> String {
        let cust = self.state.customers.get(account);
        let mut s = String::new();
        s.push_str("DRAFT FOR HUMAN REVIEW. Reefwatch drafts; it never files anything with any authority.\n\n");
        match cust {
            Some(c) => s.push_str(&format!("Subject: {} ({}), {}, {:?}, risk tier {:?}{}\n", c.name, c.id, c.country, c.kind, c.risk_tier, if c.pep { ", politically exposed" } else { "" })),
            None => s.push_str(&format!("Subject: account {account} (no customer record)\n")),
        }
        let (first, last) = (alerts.iter().map(|a| a.ts).min().unwrap_or(0), alerts.iter().map(|a| a.ts).max().unwrap_or(0));
        s.push_str(&format!("Alert window: {} to {} UTC\n", fmt_ts(first), fmt_ts(last)));
        let (mut tin, mut tout) = (0i64, 0i64);
        let mut cps: BTreeMap<&str, i64> = BTreeMap::new();
        for t in self.ledger.iter().filter(|t| t.account == account && t.ts >= first - 7 * 86_400 && t.ts <= last) {
            match t.direction {
                Direction::In => tin += t.amount_minor,
                Direction::Out => tout += t.amount_minor,
            }
            *cps.entry(&t.counterparty).or_default() += t.amount_minor;
        }
        s.push_str(&format!("Activity from 7 days before the first alert: received {}, sent {}\n", fmt_money(tin), fmt_money(tout)));
        let mut top: Vec<_> = cps.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        if !top.is_empty() {
            s.push_str("Largest counterparties:\n");
            for (n, v) in top.iter().take(5) {
                s.push_str(&format!("  - {n}: {}\n", fmt_money(*v)));
            }
        }
        s.push_str("\nDetection basis:\n");
        for a in alerts {
            s.push_str(&format!("  - [{:?}] {} (alert {}, score {})\n", a.severity, a.rule_name, a.id, a.score));
            for e in a.evidence.iter().take(4) {
                s.push_str(&format!("      {}: {}{}\n", e.label, e.observed, if e.threshold.is_empty() { String::new() } else { format!(" (threshold {})", e.threshold) }));
            }
        }
        s.push_str("\nAnalyst narrative: [Describe why this activity is or is not suspicious, citing the evidence above. Add what the customer profile and any outreach show.]\n");
        s
    }

    pub fn add_note(&mut self, case_id: u64, actor: &Actor, text: &str) -> Res<Case> {
        self.writable()?;
        if text.trim().is_empty() || text.len() > 4000 {
            return invalid("note must be 1-4000 characters");
        }
        let now = self.now();
        let c = self.state.cases.iter_mut().find(|c| c.id == case_id).ok_or_else(|| EngineError::NotFound(format!("no case {case_id}")))?;
        if c.status == CaseStatus::Closed {
            return Err(EngineError::Conflict("case is closed".into()));
        }
        c.notes.push(Note { ts: now, author: actor.name.clone(), text: text.into() });
        self.dirty.cases.insert(case_id);
        let out = c.clone();
        self.audit(&actor.name, "case.note", format!("case={case_id} chars={}", text.len()));
        self.flush()?;
        Ok(out)
    }

    /// Assign a case (or release it with `None`). Anyone can take an unassigned case for themselves or give theirs
    /// back; handing a case to someone else, or taking one from another person, needs an officer.
    pub fn assign_case(&mut self, case_id: u64, actor: &Actor, assignee: Option<String>) -> Res<Case> {
        self.writable()?;
        let assignee = assignee.map(|a| a.trim().to_string()).filter(|a| !a.is_empty());
        if assignee.as_ref().is_some_and(|a| a.chars().count() > 64) {
            return invalid("assignee must be at most 64 characters");
        }
        let now = self.now();
        let c = self.state.cases.iter_mut().find(|c| c.id == case_id).ok_or_else(|| EngineError::NotFound(format!("no case {case_id}")))?;
        if c.status == CaseStatus::Closed {
            return Err(EngineError::Conflict("case is closed".into()));
        }
        let own = |n: &Option<String>| n.as_deref() == Some(actor.name.as_str());
        let simple = (assignee.is_none() && (own(&c.assignee) || c.assignee.is_none())) || (own(&assignee) && (c.assignee.is_none() || own(&c.assignee)));
        if !simple && actor.role < Role::Officer {
            return Err(EngineError::Forbidden("handing a case to someone else, or taking one from another person, needs an officer".into()));
        }
        if c.assignee == assignee {
            return Ok(c.clone());
        }
        let text = match (&c.assignee, &assignee) {
            (_, Some(to)) => format!("Assigned to {to}."),
            (Some(from), None) => format!("Released by {from}."),
            (None, None) => unreachable!(),
        };
        c.assignee = assignee;
        c.activity.push(Note { ts: now, author: actor.name.clone(), text });
        self.dirty.cases.insert(case_id);
        let out = c.clone();
        self.audit(&actor.name, "case.assign", format!("case={case_id} assignee={}", out.assignee.as_deref().unwrap_or("-")));
        self.flush()?;
        Ok(out)
    }

    /// Change a case's priority and deadline (officers). Without `due_in_days` the deadline restarts from the
    /// priority's standard allowance, counted from now.
    pub fn set_case_priority(&mut self, case_id: u64, actor: &Actor, priority: Priority, due_in_days: Option<u32>) -> Res<Case> {
        self.writable()?;
        need(actor, Role::Officer, "change a case's priority or deadline")?;
        if due_in_days.is_some_and(|d| d > 365) {
            return invalid("deadline must be within 365 days");
        }
        let now = self.now();
        let c = self.state.cases.iter_mut().find(|c| c.id == case_id).ok_or_else(|| EngineError::NotFound(format!("no case {case_id}")))?;
        if c.status == CaseStatus::Closed {
            return Err(EngineError::Conflict("case is closed".into()));
        }
        let due = now + due_in_days.map(|d| d as i64 * 86_400).unwrap_or_else(|| priority.sla_secs());
        c.activity.push(Note { ts: now, author: actor.name.clone(), text: format!("Priority {} (was {}); due {} UTC.", priority.label(), c.priority.label(), fmt_ts(due)) });
        c.priority = priority;
        c.due_ts = Some(due);
        self.dirty.cases.insert(case_id);
        let out = c.clone();
        self.audit(&actor.name, "case.priority", format!("case={case_id} priority={}", priority.label()));
        self.flush()?;
        Ok(out)
    }

    pub fn start_investigation(&mut self, case_id: u64, actor: &Actor) -> Res<Case> {
        self.writable()?;
        let now = self.now();
        let c = self.state.cases.iter_mut().find(|c| c.id == case_id).ok_or_else(|| EngineError::NotFound(format!("no case {case_id}")))?;
        if c.status != CaseStatus::Open {
            return Err(EngineError::Conflict("case is not open".into()));
        }
        c.status = CaseStatus::Investigating;
        c.activity.push(Note { ts: now, author: actor.name.clone(), text: "Investigation started.".into() });
        if c.assignee.is_none() {
            c.assignee = Some(actor.name.clone());
            c.activity.push(Note { ts: now, author: actor.name.clone(), text: format!("Assigned to {}.", actor.name) });
        }
        self.dirty.cases.insert(case_id);
        let out = c.clone();
        self.audit(&actor.name, "case.investigate", format!("case={case_id}"));
        self.flush()?;
        Ok(out)
    }

    pub fn update_report(&mut self, case_id: u64, actor: &Actor, text: &str) -> Res<Case> {
        self.writable()?;
        if text.len() > 20_000 {
            return invalid("report too long");
        }
        let c = self.state.cases.iter_mut().find(|c| c.id == case_id).ok_or_else(|| EngineError::NotFound(format!("no case {case_id}")))?;
        if c.status == CaseStatus::Closed || c.status == CaseStatus::PendingClosure {
            return Err(EngineError::Conflict("report is locked while closure is pending or after closing".into()));
        }
        c.report_draft = text.into();
        self.dirty.cases.insert(case_id);
        let out = c.clone();
        self.audit(&actor.name, "case.report.edit", format!("case={case_id} chars={}", text.len()));
        self.flush()?;
        Ok(out)
    }

    pub fn request_closure(&mut self, case_id: u64, actor: &Actor, disposition: Disposition, rationale: &str) -> Res<ApprovalView> {
        self.writable()?;
        if rationale.trim().len() < 20 {
            return invalid("rationale must be at least 20 characters");
        }
        let c = self.case(case_id)?;
        if c.status != CaseStatus::Investigating {
            return Err(EngineError::Conflict("start the investigation before requesting closure".into()));
        }
        let sar = disposition == Disposition::SarRecommended;
        let (risk, min) = if sar {
            (Risk::Critical, 2)
        } else if c.peak_severity == Severity::High {
            (Risk::High, 2)
        } else {
            (Risk::Medium, 1)
        };
        let mut args = BTreeMap::new();
        args.insert("case_id".to_string(), case_id.to_string());
        args.insert("disposition".to_string(), if sar { "sar_recommended" } else { "no_action" }.to_string());
        args.insert("summary".to_string(), format!("Close case {case_id} ({}) as {}: {}", c.subject_name, if sar { "report recommended" } else { "no action" }, rationale.trim()));
        let req = self.file_approval("close_case", args, risk, min, "Case closure is reviewed by a different person than the requester.", actor)?;
        let now = self.now();
        if let Some(cc) = self.state.cases.iter_mut().find(|x| x.id == case_id) {
            self.dirty.cases.insert(case_id);
            cc.status = CaseStatus::PendingClosure;
            cc.approval_id = Some(req.id);
            cc.notes.push(Note { ts: now, author: actor.name.clone(), text: format!("Closure requested ({}): {}", if sar { "report recommended" } else { "no action" }, rationale.trim()) });
        }
        self.audit(&actor.name, "case.closure.request", format!("case={case_id} disposition={disposition:?} approval={}", req.id));
        self.flush()?;
        Ok(self.view_approval(&req))
    }

    // ------------------------------------------------------------------ views

    pub fn audit_status(&self) -> AuditStatus {
        match self.kernel.audit.verify() {
            Ok(n) => AuditStatus { entries: n, intact: true, first_bad: None },
            Err(seq) => AuditStatus { entries: self.kernel.audit.entries().len(), intact: false, first_bad: Some(seq) },
        }
    }

    pub fn audit_tail(&self, limit: usize) -> Vec<AuditRow> {
        let e = self.kernel.audit.entries();
        e.iter().rev().take(limit.min(1000)).map(|x| AuditRow { seq: x.seq, ts: x.ts, actor: x.agent.clone(), event: x.event.clone(), detail: x.detail.clone() }).collect()
    }

    pub fn overview(&self) -> Overview {
        let open: Vec<&Alert> = self.state.alerts.iter().filter(|a| !a.shadow && a.status == AlertStatus::Open).collect();
        let mut per_acct: BTreeMap<&str, u32> = BTreeMap::new();
        let mut per_typ: BTreeMap<String, u32> = BTreeMap::new();
        for a in &open {
            *per_acct.entry(&a.account).or_default() += 1;
            *per_typ.entry(typology_of(&a.rule_id, &self.state.drafts)).or_default() += 1;
        }
        let mut top: Vec<(String, u32)> = per_acct.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        top.truncate(6);
        let mut typ: Vec<(String, u32)> = per_typ.into_iter().collect();
        typ.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

        let (lo, hi) = (self.ledger.iter().map(|t| t.ts).min().unwrap_or(0), self.ledger.iter().map(|t| t.ts).max().unwrap_or(0));
        let span = (hi - lo).max(1);
        let bucket = ((span / 48 / 3600) + 1) * 3600;
        let n_buckets = (span / bucket + 1) as usize;
        let mut tide: Vec<TidePoint> = (0..n_buckets).map(|i| TidePoint { bucket_start: lo + i as i64 * bucket, txns: 0, alerts: 0, peak_score: 0 }).collect();
        for t in &self.ledger {
            let i = ((t.ts - lo) / bucket) as usize;
            if let Some(p) = tide.get_mut(i) {
                p.txns += 1;
            }
        }
        for a in self.state.alerts.iter().filter(|a| !a.shadow) {
            let i = ((a.ts - lo).max(0) / bucket) as usize;
            if let Some(p) = tide.get_mut(i) {
                p.alerts += 1;
                p.peak_score = p.peak_score.max(a.score);
            }
        }
        Overview {
            txns: self.txn_total as usize,
            open_alerts: open.len(),
            open_cases: self.state.cases.iter().filter(|c| c.status != CaseStatus::Closed).count(),
            pending_approvals: self.pending_requests().len(),
            live_rules: self.state.active.values().filter(|r| r.mode == RuleMode::Live).count(),
            shadow_rules: self.state.active.values().filter(|r| r.mode == RuleMode::Shadow).count(),
            audit: self.audit_status(),
            tide,
            top_accounts: top,
            by_typology: typ,
            gnn_trained: self.kernel.gnn.is_trained(),
        }
    }

    pub fn entity_graph(&self, focus: &str) -> Res<EntityGraph> {
        let mut adj: HashMap<&str, BTreeMap<&str, (i64, u32)>> = HashMap::new();
        let mut edges: BTreeMap<(&str, &str), (i64, u32)> = BTreeMap::new();
        for t in &self.ledger {
            let (a, b) = match t.direction {
                Direction::Out => (t.account.as_str(), t.counterparty.as_str()),
                Direction::In => (t.counterparty.as_str(), t.account.as_str()),
            };
            let e = edges.entry((a, b)).or_insert((0, 0));
            e.0 += t.amount_minor;
            e.1 += 1;
            adj.entry(a).or_default().insert(b, (0, 0));
            adj.entry(b).or_default().insert(a, (0, 0));
        }
        if !adj.contains_key(focus) {
            return Err(EngineError::NotFound(format!("account '{focus}' has no transactions")));
        }
        let mut ring: BTreeMap<&str, u8> = BTreeMap::new();
        let mut frontier = vec![focus];
        ring.insert(focus, 0);
        for depth in 1..=2u8 {
            let mut next = vec![];
            for n in &frontier {
                for m in adj.get(n).into_iter().flat_map(|x| x.keys()) {
                    if !ring.contains_key(m) && ring.len() < 60 {
                        ring.insert(m, depth);
                        next.push(*m);
                    }
                }
            }
            frontier = next;
        }
        let flagged: HashSet<&str> = self.state.alerts.iter().filter(|a| !a.shadow && a.status != AlertStatus::Dismissed).map(|a| a.account.as_str()).collect();
        let nodes = ring.iter().map(|(id, r)| GraphNode { id: id.to_string(), label: self.state.customers.get(*id).map(|c| c.name.clone()).unwrap_or_else(|| id.to_string()), ring: *r, flagged: flagged.contains(id) }).collect();
        let edges = edges.into_iter().filter(|((a, b), _)| ring.contains_key(a) && ring.contains_key(b)).map(|((a, b), (m, c))| GraphEdge { from: a.into(), to: b.into(), total_minor: m, count: c }).collect();
        Ok(EntityGraph { focus: focus.into(), nodes, edges })
    }

    /// Raise or lower the in-memory ledger size (minimum 1,000). Larger values cost memory, not correctness.
    /// Score override for a built-in typology from the `typology_scores` list, if any.
    pub fn typology_score(&self, rule_id: &str) -> Option<u8> {
        let list = self.state.lists.get("typology_scores")?;
        list.iter().find_map(|e| e.strip_prefix(rule_id)?.strip_prefix('=')?.trim().parse::<u8>().ok().map(|s| s.min(100)))
    }

    pub fn set_ledger_cap(&mut self, cap: usize) {
        self.ledger_cap = cap.max(1_000);
    }

    /// How many of the oldest transactions have been retired from the in-memory ledger.
    pub fn ledger_retired(&self) -> u64 {
        self.ledger_retired
    }

    /// Hand loop, fan-out and graph-cycle detection to external analytics workers: the engine stops computing them
    /// inline and raises alerts from `reef.findings` messages instead (see [`Engine::ingest_findings`]). Their alerts
    /// arrive after the payment decision, so they create alerts and cases but do not change that decision's action.
    pub fn set_async_analytics(&mut self, on: bool) {
        self.async_analytics = on;
    }

    pub fn async_analytics(&self) -> bool {
        self.async_analytics
    }

    /// Raise alerts for findings computed elsewhere. Idempotent per `dedupe` key; honours `typology_scores`
    /// (0 switches a typology off). Returns (raised, skipped).
    pub fn apply_findings(&mut self, msgs: &[reef_analytics::message::FindingMsg]) -> Res<(usize, usize)> {
        self.writable()?;
        let (mut raised, mut skipped) = (0, 0);
        for m in msgs {
            let score = match self.typology_score(&m.rule_id) {
                Some(0) => {
                    skipped += 1;
                    continue;
                }
                Some(s) => s,
                None => m.score.min(100),
            };
            if m.account.is_empty() || m.dedupe.is_empty() || !self.fire(m.dedupe.clone()) {
                skipped += 1;
                continue;
            }
            self.raise(m.ts, &m.account, &m.txn_id, &m.rule_id, &m.name, 1, m.severity, score, false, m.evidence.clone());
            raised += 1;
        }
        self.flush()?;
        Ok((raised, skipped))
    }

    /// Consume a batch from the findings topic, with the same offset bookkeeping as [`Engine::ingest_stream`].
    pub fn ingest_findings(&mut self, topic: &str, partition: i32, msgs: &[StreamMsg]) -> Res<StreamOutcome> {
        self.writable()?;
        let key = format!("{topic}/{partition}");
        let mut out = StreamOutcome { next_offset: self.state.offsets.get(&key).copied().unwrap_or(0), ..Default::default() };
        if msgs.is_empty() {
            return Ok(out);
        }
        self.begin_batch();
        let mut failure = None;
        for m in msgs {
            let parsed: Result<Vec<reef_analytics::message::FindingMsg>, String> = match serde_json::from_slice::<serde_json::Value>(&m.value) {
                Ok(v) if v.is_array() => serde_json::from_value(v).map_err(|e| e.to_string()),
                Ok(v) => serde_json::from_value(v).map(|f| vec![f]).map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            match parsed {
                Err(why) => {
                    out.rejected += 1;
                    self.dead_letter(topic, partition, m, &format!("not a finding: {why}"));
                }
                Ok(list) => match self.apply_findings(&list) {
                    Ok((raised, skipped)) => {
                        out.ingested += raised;
                        out.duplicates += skipped;
                    }
                    Err(other) => {
                        failure = Some(other);
                        break;
                    }
                },
            }
            out.next_offset = m.offset + 1;
        }
        self.state.offsets.insert(key.clone(), out.next_offset);
        self.dirty.offsets.insert(key);
        let flushed = self.end_batch();
        if let Some(f) = failure {
            return Err(f);
        }
        flushed?;
        Ok(out)
    }

    pub fn set_loop_params(&mut self, p: typology::LoopParams) {
        self.loop_params = p;
    }

    /// Advisory calibration from analyst outcomes: alerts escalated to a case count as confirmed, dismissed alerts as
    /// false positives, open alerts are ignored. Shadow alerts are excluded.
    pub fn calibration(&self) -> serde_json::Value {
        let mut items: Vec<(Vec<String>, u8, bool)> = vec![];
        for a in self.state.alerts.iter().filter(|a| !a.shadow) {
            let y = match a.status {
                AlertStatus::InCase => true,
                AlertStatus::Dismissed => false,
                AlertStatus::Open => continue,
            };
            items.push((vec![a.rule_id.clone()], a.score, y));
        }
        let reviewed = items.len();
        let confirmed = items.iter().filter(|i| i.2).count();
        let points: Vec<(u8, bool)> = items.iter().map(|i| (i.1, i.2)).collect();
        let cal = crate::calibrate::Calibrator::fit(&points.iter().map(|p| (p.0 as f64, p.1)).collect::<Vec<_>>());
        let rules = crate::calibrate::rule_stats(items.iter().map(|i| (i.0.as_slice(), i.2)), 30);
        serde_json::json!({
            "reviewed": reviewed,
            "confirmed": confirmed,
            "threshold_advice": crate::calibrate::advise_threshold(&points, REVIEW_AT, 0.25, 0.7, 10),
            "calibration": cal,
            "rules": rules,
            "note": "Advisory only. Statistics cover alerted-and-reviewed items; they cannot find missing rules or undetected activity.",
        })
    }

    pub fn ledger_len(&self) -> usize {
        self.ledger.len()
    }

    pub fn recent_txns(&self, account: &str, limit: usize) -> Vec<Txn> {
        let mut v: Vec<Txn> = self.ledger.iter().filter(|t| t.account == account).cloned().collect();
        v.sort_by_key(|t| std::cmp::Reverse(t.ts));
        v.truncate(limit.min(500));
        v
    }

    // ------------------------------------------------------------------ demo

    pub fn seed_demo(&mut self, actor: &Actor) -> Res<usize> {
        self.writable()?;
        need(actor, Role::Admin, "seed demo data")?;
        if !self.ledger.is_empty() {
            return Err(EngineError::Conflict("ledger is not empty; demo data only seeds a fresh system".into()));
        }
        let (customers, txns) = crate::demo::generate(self.now());
        for c in customers {
            self.upsert_customer(c, &actor.name)?;
        }
        let n = txns.len();
        for t in txns {
            self.ingest(t)?;
        }
        self.scan_graph()?;
        self.audit(&actor.name, "demo.seed", format!("txns={n}"));
        Ok(n)
    }
}

fn rule_digest(r: &Rule) -> String {
    let mut c = r.clone();
    c.version = 0;
    c.mode = RuleMode::Draft;
    c.author.clear();
    digest(serde_json::to_string(&c).unwrap_or_default().as_bytes())
}

pub fn need(actor: &Actor, min: Role, what: &str) -> Res<()> {
    if actor.role >= min {
        Ok(())
    } else {
        Err(EngineError::Forbidden(format!("{:?} role cannot {what}; requires {:?} or above", actor.role, min)))
    }
}

pub const MAX_EVIDENCE: usize = 25 << 20;
const MAX_EVIDENCE_FILES: usize = 50;

#[derive(Debug, Clone)]
pub struct StreamMsg {
    pub offset: i64,
    pub value: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StreamOutcome {
    pub ingested: usize,
    pub duplicates: usize,
    pub rejected: usize,
    /// Offset to read next (everything before it is fully processed).
    pub next_offset: i64,
}

fn hex_sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Canonical content type for an allowed upload, as a static string (it is later served back in a header).
pub fn evidence_type(t: &str) -> Option<&'static str> {
    Some(match t.split(';').next().unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "application/pdf" => "application/pdf",
        "image/png" => "image/png",
        "image/jpeg" => "image/jpeg",
        "text/plain" => "text/plain",
        "text/csv" => "text/csv",
        "application/json" => "application/json",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        _ => return None,
    })
}

fn safe_name(n: &str) -> Option<String> {
    let n = n.trim();
    let ok = !n.is_empty() && n.len() <= 100 && !n.starts_with('.') && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_'));
    ok.then(|| n.to_string())
}
