//! Wire types shared by the Reefwatch engine and its Yew front end.
//!
//! Original design: these shapes are Reefwatch's own. Nothing here is derived from the data models
//! of any other monitoring product.
use serde::{Deserialize, Serialize};

pub mod text;
pub use text::fmt_ts;

/// Unix seconds.
pub type Ts = i64;

/// Free-form, operator-defined facts attached to a transaction or customer (device risk, login failures, sanctions
/// or blockchain scores, ...). Stored as JSONB; rules read them with `Expr::Attr`.
pub type Attrs = std::collections::BTreeMap<String, serde_json::Value>;

// ---------------------------------------------------------------- transactions & customers

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Cash,
    Wire,
    Card,
    Ach,
    Crypto,
    Internal,
}

impl Channel {
    pub const ALL: [Channel; 6] = [Channel::Cash, Channel::Wire, Channel::Card, Channel::Ach, Channel::Crypto, Channel::Internal];
    pub fn as_str(&self) -> &'static str {
        match self {
            Channel::Cash => "cash",
            Channel::Wire => "wire",
            Channel::Card => "card",
            Channel::Ach => "ach",
            Channel::Crypto => "crypto",
            Channel::Internal => "internal",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    In,
    Out,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Txn {
    pub id: String,
    pub ts: Ts,
    /// The monitored customer/account this movement belongs to.
    pub account: String,
    pub counterparty: String,
    /// ISO-3166 alpha-2 (or any code the operator's lists use).
    pub counterparty_country: String,
    /// Minor units (cents). Integer money, no floats.
    pub amount_minor: i64,
    pub currency: String,
    pub direction: Direction,
    pub channel: Channel,
    #[serde(default)]
    pub memo: String,
    #[serde(default, skip_serializing_if = "Attrs::is_empty")]
    pub attributes: Attrs,
}

impl Txn {
    pub fn amount(&self) -> f64 {
        self.amount_minor as f64 / 100.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartyKind {
    Individual,
    Business,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Customer {
    /// Also the account id used in [`Txn::account`].
    pub id: String,
    pub name: String,
    pub country: String,
    pub kind: PartyKind,
    pub risk_tier: RiskTier,
    pub pep: bool,
    pub opened_ts: Ts,
    #[serde(default, skip_serializing_if = "Attrs::is_empty")]
    pub attributes: Attrs,
}

// ---------------------------------------------------------------- detection rules (JSON AST)

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    /// Major units.
    Amount,
    Channel,
    Direction,
    CounterpartyCountry,
    Counterparty,
    Account,
    CustomerCountry,
    /// 0 low, 1 medium, 2 high.
    CustomerRisk,
    /// 1 if politically exposed, else 0.
    Pep,
    /// 0..=23 UTC.
    HourOfDay,
    AccountAgeDays,
    /// 1 if the counterparty country differs from the customer's country (0 if either is unknown).
    CrossBorder,
    /// Amount divided by the account's mean earlier amount in the same direction (up to 90d); 1 until 5 earlier ones exist.
    AmountVsBaseline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cmp {
    pub fn symbol(&self) -> &'static str {
        match self {
            Cmp::Eq => "=",
            Cmp::Ne => "≠",
            Cmp::Lt => "<",
            Cmp::Le => "≤",
            Cmp::Gt => ">",
            Cmp::Ge => "≥",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    Bool(bool),
    Num(f64),
    Text(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    Count,
    SumAmount,
    MaxAmount,
    AvgAmount,
    DistinctCounterparties,
    DistinctCountries,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Expr {
    All { of: Vec<Expr> },
    Any { of: Vec<Expr> },
    Not { of: Box<Expr> },
    Cmp { field: Field, cmp: Cmp, value: Value },
    /// Membership in a named operator-maintained list (e.g. `high_risk_jurisdictions`).
    InList { field: Field, list: String },
    /// Compare a dynamic attribute (`key` may be a dotted path into nested objects). A missing attribute or one of the
    /// wrong type never matches, whatever the operator (including `ne`).
    Attr { #[serde(default)] source: AttrSource, key: String, cmp: Cmp, value: Value },
    /// Membership of a text attribute in a named list.
    AttrInList { #[serde(default)] source: AttrSource, key: String, list: String },
    /// Rolling aggregate over this account's history, ending at the current transaction.
    Agg { metric: Metric, window_secs: i64, cmp: Cmp, value: f64, #[serde(default)] filter: Option<Box<Expr>> },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttrSource {
    #[default]
    Txn,
    Customer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleMode {
    /// Editable, never evaluated on live traffic.
    Draft,
    /// Evaluated and recorded, but does not raise live alerts or affect decisions.
    Shadow,
    Live,
    Retired,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub version: u32,
    pub severity: Severity,
    /// 1..=100 contribution to the transaction risk score (combined noisy-OR).
    pub score: u8,
    pub typology: String,
    pub mode: RuleMode,
    pub expr: Expr,
    #[serde(default)]
    pub author: String,
}

// ---------------------------------------------------------------- alerts, cases

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub label: String,
    pub observed: String,
    pub threshold: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertStatus {
    Open,
    InCase,
    Dismissed,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub id: u64,
    pub ts: Ts,
    pub account: String,
    pub txn_id: String,
    pub rule_id: String,
    pub rule_name: String,
    pub rule_version: u32,
    pub severity: Severity,
    pub score: u8,
    pub shadow: bool,
    pub evidence: Vec<Evidence>,
    pub status: AlertStatus,
    pub case_id: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseStatus {
    Open,
    Investigating,
    /// Waiting for a second person to approve the closure.
    PendingClosure,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    NoAction,
    SarRecommended,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub ts: Ts,
    pub author: String,
    pub text: String,
}

/// Working priority of a case; it sets the default response deadline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    #[default]
    Medium,
    High,
    Critical,
}

impl Priority {
    /// Default time allowed from opening to a decision, in seconds.
    pub fn sla_secs(self) -> i64 {
        86_400 * match self { Priority::Critical => 1, Priority::High => 3, Priority::Medium => 7, Priority::Low => 14 }
    }
    pub fn label(self) -> &'static str {
        match self { Priority::Critical => "Critical", Priority::High => "High", Priority::Medium => "Medium", Priority::Low => "Low" }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Case {
    pub id: u64,
    pub opened_ts: Ts,
    pub subject: String,
    pub subject_name: String,
    pub alert_ids: Vec<u64>,
    pub status: CaseStatus,
    pub disposition: Option<Disposition>,
    pub notes: Vec<Note>,
    pub approval_id: Option<u64>,
    /// Draft narrative for a human to edit. Reefwatch never files anything with a regulator.
    pub report_draft: String,
    pub peak_severity: Severity,
    /// Files attached to the case (stored in object storage; only references live here).
    #[serde(default)]
    pub evidence: Vec<EvidenceFile>,
    /// Who is working the case; `None` = unassigned.
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub priority: Priority,
    /// Response deadline (UTC seconds). Cases opened before deadlines existed have none.
    #[serde(default)]
    pub due_ts: Option<Ts>,
    /// System-recorded activity (opened, assigned, priority and deadline changes), oldest first. Analysts' own notes
    /// stay in `notes`; the console merges both into one timeline.
    #[serde(default)]
    pub activity: Vec<Note>,
}

/// The case list together with the engine's clock, so deadlines are judged against the server's time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseQueue {
    pub now: Ts,
    pub cases: Vec<Case>,
}

/// Where an exported artifact (case report, audit archive) was stored, and its SHA-256.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArchiveRef {
    pub key: String,
    pub sha256: String,
    pub size: u64,
}

/// A file attached to a case. `sha256` is computed by the server and recorded in the audit chain, so a file
/// swapped in the bucket later is detected on download.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EvidenceFile {
    pub name: String,
    pub content_type: String,
    pub size: u64,
    pub sha256: String,
    pub key: String,
    pub added_by: String,
    pub ts: Ts,
}

// ---------------------------------------------------------------- decisions, screening

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Allow,
    Review,
    Hold,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScreenHit {
    pub query: String,
    pub matched: String,
    pub list: String,
    pub country: String,
    /// 0.0..=1.0
    pub score: f64,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TxnDecision {
    pub txn_id: String,
    pub action: Action,
    pub risk_score: u8,
    pub alerts: Vec<Alert>,
    pub shadow_alerts: usize,
    pub screening: Vec<ScreenHit>,
}

// ---------------------------------------------------------------- backtest

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BacktestReport {
    pub rule_id: String,
    pub txns_replayed: usize,
    pub alerts: usize,
    pub accounts_flagged: usize,
    pub alerts_per_1000: f64,
    /// Accounts this candidate flags that no current live rule flagged during the same replay.
    pub incremental_accounts: Vec<String>,
    pub sample: Vec<Alert>,
}

// ---------------------------------------------------------------- governance & audit

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ApprovalView {
    pub id: u64,
    pub action: String,
    pub summary: String,
    pub requested_by: String,
    pub risk: String,
    pub status: String,
    pub approvers: Vec<String>,
    pub needed: usize,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditRow {
    pub seq: i64,
    pub ts: i64,
    pub actor: String,
    pub event: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AuditStatus {
    pub entries: usize,
    pub intact: bool,
    /// First broken sequence number when `intact` is false.
    pub first_bad: Option<i64>,
}

// ---------------------------------------------------------------- views

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TidePoint {
    pub bucket_start: Ts,
    pub txns: u32,
    pub alerts: u32,
    pub peak_score: u8,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Overview {
    pub txns: usize,
    pub open_alerts: usize,
    pub open_cases: usize,
    pub pending_approvals: usize,
    pub live_rules: usize,
    pub shadow_rules: usize,
    pub audit: AuditStatus,
    pub tide: Vec<TidePoint>,
    pub top_accounts: Vec<(String, u32)>,
    pub by_typology: Vec<(String, u32)>,
    pub gnn_trained: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub label: String,
    /// Hops from the focus account.
    pub ring: u8,
    pub flagged: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub total_minor: i64,
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntityGraph {
    pub focus: String,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuleView {
    pub draft: Rule,
    pub active: Option<Rule>,
    pub pending_approval: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ScanReport {
    pub cycles_found: usize,
    pub new_alerts: usize,
    pub gnn_trained: bool,
    pub gnn_note: String,
    pub holdout_auc: Option<f64>,
    pub baseline_auc: Option<f64>,
    pub link_alerts: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    pub name: String,
    pub dev: bool,
}

// ---------------------------------------------------------------- identity

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Analyst,
    Officer,
    Admin,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Whoami {
    pub actor: String,
    pub role: Role,
}

pub fn fmt_money(minor: i64) -> String {
    let neg = minor < 0;
    let m = minor.unsigned_abs();
    let whole = (m / 100).to_string();
    let mut out = String::new();
    for (i, ch) in whole.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    let whole: String = out.chars().rev().collect();
    format!("{}{}.{:02}", if neg { "-" } else { "" }, whole, m % 100)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn money_format() {
        assert_eq!(fmt_money(123456789), "1,234,567.89");
        assert_eq!(fmt_money(-5), "-0.05");
        assert_eq!(fmt_money(100), "1.00");
    }
    #[test]
    fn expr_json_roundtrip() {
        let e = Expr::All { of: vec![Expr::Cmp { field: Field::Amount, cmp: Cmp::Ge, value: Value::Num(9000.0) }, Expr::InList { field: Field::CounterpartyCountry, list: "x".into() }, Expr::Agg { metric: Metric::Count, window_secs: 60, cmp: Cmp::Ge, value: 3.0, filter: None }] };
        let s = serde_json::to_string(&e).unwrap();
        let back: Expr = serde_json::from_str(&s).unwrap();
        assert_eq!(e, back);
    }
}
