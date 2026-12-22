//! Rule evaluation: a JSON expression tree evaluated against a transaction, the customer, and the
//! account's rolling history. Every positive evaluation returns *evidence*: the observed value next to
//! the threshold, so an analyst never has to guess why an alert fired.
use reef_types::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

pub const MAX_DEPTH: usize = 8;
pub const MAX_NODES: usize = 64;

pub type Lists = BTreeMap<String, BTreeSet<String>>;

pub use reef_analytics::history::{History, MAX_WINDOW_SECS};

pub struct EvalCtx<'a> {
    pub txn: &'a Txn,
    pub customer: Option<&'a Customer>,
    pub hist: &'a History,
    pub lists: &'a Lists,
}

enum Fv {
    Num(f64),
    Text(String),
}

pub const BASELINE_MIN_HISTORY: usize = 5;

fn amount_vs_baseline(txn: &Txn, hist: &History) -> f64 {
    let (n, sum) = hist.window(&txn.account, txn.ts, MAX_WINDOW_SECS).filter(|x| x.id != txn.id && x.direction == txn.direction).fold((0usize, 0.0), |(n, s), x| (n + 1, s + x.amount()));
    if n < BASELINE_MIN_HISTORY || sum <= 0.0 {
        1.0
    } else {
        txn.amount() / (sum / n as f64)
    }
}

fn field_value(f: Field, txn: &Txn, cust: Option<&Customer>, hist: &History) -> Fv {
    match f {
        Field::Amount => Fv::Num(txn.amount()),
        Field::Channel => Fv::Text(txn.channel.as_str().into()),
        Field::Direction => Fv::Text(match txn.direction {
            Direction::In => "in".into(),
            Direction::Out => "out".into(),
        }),
        Field::CounterpartyCountry => Fv::Text(txn.counterparty_country.clone()),
        Field::Counterparty => Fv::Text(txn.counterparty.clone()),
        Field::Account => Fv::Text(txn.account.clone()),
        Field::CustomerCountry => Fv::Text(cust.map(|c| c.country.clone()).unwrap_or_default()),
        Field::CustomerRisk => Fv::Num(match cust.map(|c| c.risk_tier) {
            Some(RiskTier::Low) => 0.0,
            Some(RiskTier::High) => 2.0,
            _ => 1.0,
        }),
        Field::Pep => Fv::Num(if cust.is_some_and(|c| c.pep) { 1.0 } else { 0.0 }),
        Field::HourOfDay => Fv::Num(((txn.ts.rem_euclid(86_400)) / 3600) as f64),
        Field::CrossBorder => Fv::Num(if cust.is_some_and(|c| !c.country.is_empty() && !txn.counterparty_country.is_empty() && !c.country.eq_ignore_ascii_case(&txn.counterparty_country)) { 1.0 } else { 0.0 }),
        Field::AmountVsBaseline => Fv::Num(amount_vs_baseline(txn, hist)),
        // Unknown accounts are treated as old so "new account" rules never fire on missing data.
        Field::AccountAgeDays => Fv::Num(cust.map(|c| ((txn.ts - c.opened_ts).max(0) / 86_400) as f64).unwrap_or(36_500.0)),
    }
}

pub fn is_numeric(f: Field) -> bool {
    matches!(f, Field::Amount | Field::CustomerRisk | Field::Pep | Field::HourOfDay | Field::AccountAgeDays | Field::CrossBorder | Field::AmountVsBaseline)
}

fn cmp_num(a: f64, c: Cmp, b: f64) -> bool {
    match c {
        Cmp::Eq => (a - b).abs() < 1e-9,
        Cmp::Ne => (a - b).abs() >= 1e-9,
        Cmp::Lt => a < b,
        Cmp::Le => a <= b,
        Cmp::Gt => a > b,
        Cmp::Ge => a >= b,
    }
}

pub use reef_types::text::{describe, field_name, human_window, metric_name, trim_num};

fn value_str(v: &Value) -> String {
    match v {
        Value::Bool(b) => b.to_string(),
        Value::Num(n) => trim_num(*n),
        Value::Text(t) => t.clone(),
    }
}

fn eval_cmp_leaf(field: Field, cmp: Cmp, value: &Value, txn: &Txn, cust: Option<&Customer>, hist: &History) -> Option<String> {
    let fv = field_value(field, txn, cust, hist);
    let (ok, observed) = match (&fv, value) {
        (Fv::Num(a), Value::Num(b)) => (cmp_num(*a, cmp, *b), trim_num(*a)),
        (Fv::Num(a), Value::Bool(b)) => (cmp_num(*a, cmp, if *b { 1.0 } else { 0.0 }), trim_num(*a)),
        (Fv::Text(a), Value::Text(b)) => {
            let eq = a.eq_ignore_ascii_case(b);
            (
                match cmp {
                    Cmp::Eq => eq,
                    Cmp::Ne => !eq,
                    _ => false,
                },
                a.clone(),
            )
        }
        _ => (false, String::new()),
    };
    ok.then_some(observed)
}

/// Evaluate `e`. On `true`, `out` receives the evidence for every leaf that contributed.
pub fn eval(e: &Expr, c: &EvalCtx, out: &mut Vec<Evidence>) -> bool {
    match e {
        Expr::All { of } => {
            let mut tmp = vec![];
            for x in of {
                if !eval(x, c, &mut tmp) {
                    return false;
                }
            }
            out.extend(tmp);
            !of.is_empty()
        }
        Expr::Any { of } => {
            let mut hit = false;
            for x in of {
                let mut tmp = vec![];
                if eval(x, c, &mut tmp) {
                    out.extend(tmp);
                    hit = true;
                }
            }
            hit
        }
        Expr::Not { of } => {
            let mut tmp = vec![];
            if eval(of, c, &mut tmp) {
                false
            } else {
                out.push(Evidence { label: "condition absent".into(), observed: "not matched".into(), threshold: describe(of) });
                true
            }
        }
        Expr::Cmp { field, cmp, value } => match eval_cmp_leaf(*field, *cmp, value, c.txn, c.customer, c.hist) {
            Some(observed) => {
                out.push(Evidence { label: field_name(*field).into(), observed, threshold: format!("{} {}", cmp.symbol(), value_str(value)) });
                true
            }
            None => false,
        },
        Expr::InList { field, list } => {
            let Some(set) = c.lists.get(list) else { return false };
            let v = match field_value(*field, c.txn, c.customer, c.hist) {
                Fv::Text(t) => t,
                Fv::Num(n) => trim_num(n),
            };
            let hit = set.iter().any(|x| x.eq_ignore_ascii_case(&v));
            if hit {
                out.push(Evidence { label: field_name(*field).into(), observed: v, threshold: format!("in list '{list}'") });
            }
            hit
        }
        Expr::Attr { source, key, cmp, value } => match attr_lookup(c, *source, key).and_then(|v| attr_cmp(v, *cmp, value)) {
            Some(shown) => {
                out.push(Evidence { label: format!("attribute {key}"), observed: shown, threshold: format!("{} {}", cmp.symbol(), value_str(value)) });
                true
            }
            None => false,
        },
        Expr::AttrInList { source, key, list } => {
            let Some(set) = c.lists.get(list) else { return false };
            match attr_lookup(c, *source, key).and_then(|v| v.as_str()) {
                Some(v) if set.iter().any(|x| x.eq_ignore_ascii_case(v)) => {
                    out.push(Evidence { label: format!("attribute {key}"), observed: v.to_string(), threshold: format!("in list '{list}'") });
                    true
                }
                _ => false,
            }
        }
        Expr::Agg { metric, window_secs, cmp, value, filter } => {
            let mut count = 0u64;
            let mut sum = 0.0f64;
            let mut max = 0.0f64;
            let mut cps: HashSet<&str> = HashSet::new();
            let mut countries: HashSet<&str> = HashSet::new();
            for t in c.hist.window(&c.txn.account, c.txn.ts, *window_secs) {
                if let Some(f) = filter {
                    let sub = EvalCtx { txn: t, customer: c.customer, hist: c.hist, lists: c.lists };
                    if !eval(f, &sub, &mut vec![]) {
                        continue;
                    }
                }
                count += 1;
                sum += t.amount();
                max = max.max(t.amount());
                cps.insert(t.counterparty.as_str());
                countries.insert(t.counterparty_country.as_str());
            }
            let observed = match metric {
                Metric::Count => count as f64,
                Metric::SumAmount => sum,
                Metric::MaxAmount => max,
                Metric::AvgAmount => {
                    if count == 0 {
                        0.0
                    } else {
                        sum / count as f64
                    }
                }
                Metric::DistinctCounterparties => cps.len() as f64,
                Metric::DistinctCountries => countries.len() as f64,
            };
            let hit = count > 0 && cmp_num(observed, *cmp, *value);
            if hit {
                let scope = filter.as_ref().map(|f| format!(" [{}]", describe(f))).unwrap_or_default();
                out.push(Evidence {
                    label: format!("{} / {}{}", metric_name(*metric), human_window(*window_secs), scope),
                    observed: trim_num(observed),
                    threshold: format!("{} {}", cmp.symbol(), trim_num(*value)),
                });
            }
            hit
        }
    }
}

fn attr_lookup<'a>(c: &'a EvalCtx, source: AttrSource, key: &str) -> Option<&'a serde_json::Value> {
    let attrs = match source {
        AttrSource::Txn => &c.txn.attributes,
        AttrSource::Customer => &c.customer?.attributes,
    };
    let mut parts = key.split('.');
    let mut cur = attrs.get(parts.next()?)?;
    for p in parts {
        cur = cur.get(p)?;
    }
    Some(cur)
}

/// Compare a JSON value with a rule value; `None` when the types differ (never a match). Returns the observed value as text.
fn attr_cmp(v: &serde_json::Value, cmp: Cmp, want: &Value) -> Option<String> {
    use serde_json::Value as J;
    match (v, want) {
        (J::Number(n), Value::Num(w)) => {
            let x = n.as_f64()?;
            cmp_num(x, cmp, *w).then(|| trim_num(x))
        }
        (J::String(s), Value::Text(w)) => match cmp {
            Cmp::Eq => s.eq_ignore_ascii_case(w).then(|| s.clone()),
            Cmp::Ne => (!s.eq_ignore_ascii_case(w)).then(|| s.clone()),
            _ => None,
        },
        (J::Bool(b), Value::Bool(w)) => match cmp {
            Cmp::Eq => (b == w).then(|| b.to_string()),
            Cmp::Ne => (b != w).then(|| b.to_string()),
            _ => None,
        },
        _ => None,
    }
}

/// Noisy-OR fusion of rule scores into one 0..=100 transaction risk score.
pub fn fuse(scores: &[u8]) -> u8 {
    let p: f64 = scores.iter().fold(1.0, |acc, s| acc * (1.0 - (*s as f64).clamp(0.0, 100.0) / 100.0));
    ((1.0 - p) * 100.0).round().clamp(0.0, 100.0) as u8
}

/// Structural validation. Returns every problem found, so an author can fix them in one pass.
pub fn validate_rule(r: &Rule, lists: &Lists) -> Result<(), Vec<String>> {
    let mut errs = vec![];
    let id_ok = !r.id.is_empty() && r.id.len() <= 48 && r.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'));
    if !id_ok {
        errs.push("rule id must be 1-48 chars of a-z 0-9 _ - .".into());
    }
    if r.name.trim().is_empty() || r.name.len() > 80 {
        errs.push("rule name must be 1-80 characters".into());
    }
    if !(1..=100).contains(&r.score) {
        errs.push("score must be between 1 and 100".into());
    }
    if r.typology.len() > 40 {
        errs.push("typology label too long".into());
    }
    let mut nodes = 0usize;
    check_expr(&r.expr, 1, false, lists, &mut nodes, &mut errs);
    if nodes > MAX_NODES {
        errs.push(format!("expression has {nodes} nodes; the limit is {MAX_NODES}"));
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs)
    }
}

/// Valid attribute names: 1-64 characters of letters, digits, `_`, `-` and `.` (a dot separates nested keys).
pub fn valid_attr_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 64 && !k.starts_with('.') && !k.ends_with('.') && !k.contains("..") && k.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Limits for attributes accepted from outside: at most 32 top-level keys, scalar values or objects nested one level
/// (16 keys), strings up to 256 characters, finite numbers, 4 KiB of JSON in all. No nulls or arrays.
pub fn validate_attrs(a: &Attrs) -> Result<(), String> {
    use serde_json::Value as J;
    fn scalar(v: &J) -> Result<(), String> {
        match v {
            J::Bool(_) => Ok(()),
            J::Number(n) if n.as_f64().is_some_and(f64::is_finite) => Ok(()),
            J::String(s) if s.chars().count() <= 256 => Ok(()),
            _ => Err("values must be yes/no, a finite number or text of at most 256 characters".into()),
        }
    }
    if a.len() > 32 {
        return Err("at most 32 attributes".into());
    }
    for (k, v) in a {
        if !valid_attr_key(k) || k.contains('.') {
            return Err(format!("attribute name '{k}' is not valid (letters, digits, _ and - only; at most 64 characters)"));
        }
        match v {
            J::Object(o) if o.len() <= 16 => {
                for (k2, v2) in o {
                    if !valid_attr_key(k2) || k2.contains('.') {
                        return Err(format!("attribute name '{k}.{k2}' is not valid"));
                    }
                    scalar(v2).map_err(|e| format!("attribute '{k}.{k2}': {e}"))?;
                }
            }
            J::Object(_) => return Err(format!("attribute '{k}' has more than 16 members")),
            other => scalar(other).map_err(|e| format!("attribute '{k}': {e}"))?,
        }
    }
    if serde_json::to_vec(a).map(|b| b.len()).unwrap_or(usize::MAX) > 4096 {
        return Err("attributes are larger than 4 KiB".into());
    }
    Ok(())
}

fn check_attr_key(k: &str, errs: &mut Vec<String>) {
    if !valid_attr_key(k) {
        errs.push(format!("attribute name '{k}' is not valid (letters, digits, _ - and . only; at most 64 characters)"));
    }
}

fn check_expr(e: &Expr, depth: usize, in_filter: bool, lists: &Lists, nodes: &mut usize, errs: &mut Vec<String>) {
    *nodes += 1;
    if depth > MAX_DEPTH {
        if depth == MAX_DEPTH + 1 {
            errs.push(format!("expression nests deeper than {MAX_DEPTH} levels"));
        }
        return;
    }
    match e {
        Expr::All { of } | Expr::Any { of } => {
            if of.is_empty() {
                errs.push("AND/OR groups need at least one condition".into());
            }
            for x in of {
                check_expr(x, depth + 1, in_filter, lists, nodes, errs);
            }
        }
        Expr::Not { of } => check_expr(of, depth + 1, in_filter, lists, nodes, errs),
        Expr::Cmp { field, cmp, value } => match (is_numeric(*field), value) {
            (true, Value::Num(n)) if n.is_finite() => {}
            (true, Value::Bool(_)) if matches!(field, Field::Pep | Field::CrossBorder) => {}
            (false, Value::Text(_)) => {
                if !matches!(cmp, Cmp::Eq | Cmp::Ne) {
                    errs.push(format!("{} is text: only = and ≠ apply", field_name(*field)));
                }
            }
            _ => errs.push(format!("value type does not fit field '{}'", field_name(*field))),
        },
        Expr::InList { field, list } => {
            if is_numeric(*field) {
                errs.push(format!("list membership needs a text field, not '{}'", field_name(*field)));
            }
            if !lists.contains_key(list) {
                errs.push(format!("unknown list '{list}'"));
            }
        }
        Expr::Attr { key, cmp, value, .. } => {
            check_attr_key(key, errs);
            match value {
                Value::Num(n) if !n.is_finite() => errs.push("attribute value must be a finite number".into()),
                Value::Text(_) | Value::Bool(_) if !matches!(cmp, Cmp::Eq | Cmp::Ne) => errs.push(format!("attribute '{key}': only = and ≠ apply to text and yes/no values")),
                _ => {}
            }
        }
        Expr::AttrInList { key, list, .. } => {
            check_attr_key(key, errs);
            if !lists.contains_key(list) {
                errs.push(format!("unknown list '{list}'"));
            }
        }
        Expr::Agg { window_secs, value, filter, .. } => {
            if in_filter {
                errs.push("aggregates cannot be nested inside an aggregate filter".into());
            }
            if *window_secs < 1 || *window_secs > MAX_WINDOW_SECS {
                errs.push(format!("window must be between 1s and {}d", MAX_WINDOW_SECS / 86_400));
            }
            if !value.is_finite() {
                errs.push("aggregate threshold must be a finite number".into());
            }
            if let Some(f) = filter {
                check_expr(f, depth + 1, true, lists, nodes, errs);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx(id: &str, ts: i64, amt: i64, ch: Channel, dir: Direction, cp: &str) -> Txn {
        Txn { id: id.into(), ts, account: "A1".into(), counterparty: cp.into(), counterparty_country: "BZ".into(), amount_minor: amt * 100, currency: "USD".into(), direction: dir, channel: ch, memo: String::new(), attributes: Default::default() }
    }

    fn near_threshold() -> Expr {
        Expr::All { of: vec![Expr::Cmp { field: Field::Channel, cmp: Cmp::Eq, value: Value::Text("cash".into()) }, Expr::Cmp { field: Field::Amount, cmp: Cmp::Ge, value: Value::Num(8000.0) }, Expr::Cmp { field: Field::Amount, cmp: Cmp::Lt, value: Value::Num(10000.0) }] }
    }

    #[test]
    fn aggregate_counts_only_window_and_filter() {
        let mut h = History::default();
        let lists = Lists::new();
        let rule = Expr::Agg { metric: Metric::Count, window_secs: 3 * 86_400, cmp: Cmp::Ge, value: 3.0, filter: Some(Box::new(near_threshold())) };
        let day = 86_400;
        let txs = [tx("1", 0, 9000, Channel::Cash, Direction::In, "x"), tx("2", day, 9500, Channel::Cash, Direction::In, "x"), tx("3", 2 * day, 100, Channel::Cash, Direction::In, "x"), tx("4", 2 * day + 10, 9900, Channel::Cash, Direction::In, "x")];
        let mut last = false;
        for t in &txs {
            h.record(t);
            let mut ev = vec![];
            last = eval(&rule, &EvalCtx { txn: t, customer: None, hist: &h, lists: &lists }, &mut ev);
            if t.id == "3" {
                assert!(!last, "small cash must not count toward structuring");
            }
        }
        assert!(last, "three near-threshold cash deposits inside 3 days");
        // Move far past the window: the old ones no longer count.
        let late = tx("5", 20 * day, 9900, Channel::Cash, Direction::In, "x");
        h.record(&late);
        assert!(!eval(&rule, &EvalCtx { txn: &late, customer: None, hist: &h, lists: &lists }, &mut vec![]));
    }

    #[test]
    fn evidence_carries_observed_and_threshold() {
        let h = History::default();
        let t = tx("1", 0, 9100, Channel::Cash, Direction::In, "x");
        let mut ev = vec![];
        assert!(eval(&near_threshold(), &EvalCtx { txn: &t, customer: None, hist: &h, lists: &Lists::new() }, &mut ev));
        assert!(ev.iter().any(|e| e.label == "amount" && e.observed == "9100" && e.threshold == "≥ 8000"));
    }

    #[test]
    fn out_of_order_arrivals_stay_sorted() {
        let mut h = History::default();
        h.record(&tx("b", 200, 1, Channel::Ach, Direction::In, "x"));
        h.record(&tx("a", 100, 1, Channel::Ach, Direction::In, "x"));
        let ids: Vec<_> = h.window("A1", 300, 1000).map(|t| t.id.clone()).collect();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn baseline_and_cross_border_fields() {
        let mut h = History::default();
        let cust = Customer { id: "A1".into(), name: "a".into(), country: "IN".into(), kind: PartyKind::Individual, risk_tier: RiskTier::Low, pep: false, opened_ts: 0, attributes: Default::default() };
        let spike = Expr::All { of: vec![Expr::Cmp { field: Field::AmountVsBaseline, cmp: Cmp::Ge, value: Value::Num(4.0) }, Expr::Cmp { field: Field::CrossBorder, cmp: Cmp::Eq, value: Value::Bool(true) }] };
        let lists = Lists::new();
        let check = |h: &History, t: &Txn| eval(&spike, &EvalCtx { txn: t, customer: Some(&cust), hist: h, lists: &lists }, &mut vec![]);
        for i in 0..4 {
            h.record(&tx(&i.to_string(), i, 100, Channel::Card, Direction::Out, "x"));
        }
        let early = tx("early", 4, 900, Channel::Card, Direction::Out, "x");
        h.record(&early);
        assert!(!check(&h, &early), "four earlier transactions are not a baseline");
        let big = tx("big", 5, 2000, Channel::Card, Direction::Out, "x");
        h.record(&big);
        assert!(check(&h, &big), "BZ counterparty, IN customer, far above average");
    }

    #[test]
    fn fuse_is_noisy_or() {
        assert_eq!(fuse(&[]), 0);
        assert_eq!(fuse(&[50]), 50);
        assert_eq!(fuse(&[50, 50]), 75);
        assert_eq!(fuse(&[100, 10]), 100);
    }

    #[test]
    fn validation_reports_all_problems() {
        let r = Rule {
            id: "Bad Id".into(),
            name: "".into(),
            description: String::new(),
            version: 1,
            severity: Severity::Low,
            score: 0,
            typology: String::new(),
            mode: RuleMode::Draft,
            expr: Expr::All { of: vec![Expr::Cmp { field: Field::Channel, cmp: Cmp::Gt, value: Value::Text("cash".into()) }, Expr::InList { field: Field::CounterpartyCountry, list: "nope".into() }, Expr::Agg { metric: Metric::Count, window_secs: 0, cmp: Cmp::Ge, value: 1.0, filter: Some(Box::new(Expr::Agg { metric: Metric::Count, window_secs: 5, cmp: Cmp::Ge, value: 1.0, filter: None })) }] },
            author: String::new(),
        };
        let errs = validate_rule(&r, &Lists::new()).unwrap_err();
        assert!(errs.len() >= 6, "{errs:?}");
    }

    #[test]
    fn deep_nesting_is_rejected_not_overflowed() {
        let mut e = Expr::Cmp { field: Field::Amount, cmp: Cmp::Gt, value: Value::Num(1.0) };
        for _ in 0..200 {
            e = Expr::Not { of: Box::new(e) };
        }
        let r = Rule { id: "deep".into(), name: "deep".into(), description: String::new(), version: 1, severity: Severity::Low, score: 5, typology: String::new(), mode: RuleMode::Draft, expr: e, author: String::new() };
        assert!(validate_rule(&r, &Lists::new()).is_err());
    }
}
