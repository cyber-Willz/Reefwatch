use reef_types::*;
use serde::{Deserialize, Serialize};

/// A detection result sent from an analytics worker to the engine (topic `reef.findings`). The `dedupe` key makes
/// delivery idempotent: the engine raises each key once, however many times the message arrives.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FindingMsg {
    pub rule_id: String,
    pub name: String,
    pub typology: String,
    pub severity: Severity,
    pub score: u8,
    pub account: String,
    /// Transaction that triggered the finding, or `graph-scan` for periodic graph results.
    pub txn_id: String,
    pub ts: Ts,
    pub evidence: Vec<Evidence>,
    pub dedupe: String,
}
