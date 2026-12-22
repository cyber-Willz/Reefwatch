//! Behavioural typologies that need relationships between transactions rather than one threshold:
//! pass-through, mule hubs and round-trip cycles. Each returns evidence in the same form rules do.
use crate::history::History;
use reef_types::text::trim_num;
use reef_types::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub struct Finding {
    pub rule_id: &'static str,
    pub name: &'static str,
    pub typology: &'static str,
    pub severity: Severity,
    pub score: u8,
    pub account: String,
    pub evidence: Vec<Evidence>,
    /// Stable key so the same pattern is reported once.
    pub dedupe: String,
}

impl Finding {
    /// Owned, serialisable form for the findings topic.
    pub fn to_msg(&self, ts: Ts, txn_id: &str) -> crate::message::FindingMsg {
        crate::message::FindingMsg { rule_id: self.rule_id.into(), name: self.name.into(), typology: self.typology.into(), severity: self.severity, score: self.score, account: self.account.clone(), txn_id: txn_id.into(), ts, evidence: self.evidence.clone(), dedupe: self.dedupe.clone() }
    }
}

pub const PASS_THROUGH: &str = "typology.pass_through";
pub const MULE_HUB: &str = "typology.mule_hub";
pub const CYCLE: &str = "typology.round_trip";
/// Smallest aggregate hop (minor units) considered when searching for round-trip loops.
pub const MIN_LOOP_HOP_MINOR: i64 = 100_000;
pub const LOOP_CLOSE: &str = "typology.loop_closed";
pub const FAN_OUT: &str = "typology.fan_out";

/// Funds arrive and almost the same amount leaves again within hours or days.
pub fn pass_through(hist: &History, t: &Txn) -> Option<Finding> {
    if t.direction != Direction::Out {
        return None;
    }
    const WINDOW: i64 = 72 * 3600;
    const MIN_IN_MINOR: i64 = 500_000;
    let (mut in_sum, mut out_sum) = (0i64, 0i64);
    let mut first_in: Option<Ts> = None;
    for x in hist.window(&t.account, t.ts, WINDOW) {
        match x.direction {
            Direction::In => {
                in_sum += x.amount_minor;
                first_in.get_or_insert(x.ts);
            }
            Direction::Out => out_sum += x.amount_minor,
        }
    }
    let first_in = first_in?;
    if in_sum < MIN_IN_MINOR || t.ts < first_in {
        return None;
    }
    let ratio = out_sum as f64 / in_sum as f64;
    if !(0.85..=1.15).contains(&ratio) {
        return None;
    }
    let dwell_h = (t.ts - first_in) as f64 / 3600.0;
    Some(Finding {
        rule_id: PASS_THROUGH,
        name: "Pass-through: funds in, same funds out",
        typology: "layering",
        severity: Severity::High,
        score: 70,
        account: t.account.clone(),
        evidence: vec![
            Evidence { label: "received in 72h".into(), observed: fmt_money(in_sum), threshold: format!("≥ {}", fmt_money(MIN_IN_MINOR)) },
            Evidence { label: "sent out in 72h".into(), observed: fmt_money(out_sum), threshold: "85%–115% of received".into() },
            Evidence { label: "out / in ratio".into(), observed: format!("{:.0}%", ratio * 100.0), threshold: "85%–115%".into() },
            Evidence { label: "dwell time".into(), observed: format!("{} h", trim_num(dwell_h)), threshold: "≤ 72 h".into() },
        ],
        dedupe: format!("pt:{}:{}", t.account, t.ts / WINDOW),
    })
}

/// Many small sources consolidate into one account which forwards nearly everything onward to very few
/// places. Concentration is measured by value (top two destinations hold >= 80% of outflow), so ordinary
/// card spending to many merchants does not hide the pattern.
pub fn mule_hub(hist: &History, t: &Txn) -> Option<Finding> {
    if t.direction != Direction::Out {
        return None;
    }
    const WINDOW: i64 = 7 * 86_400;
    let mut sources: HashSet<&str> = HashSet::new();
    let mut out_by: HashMap<&str, i64> = HashMap::new();
    let (mut in_sum, mut out_sum) = (0i64, 0i64);
    for x in hist.window(&t.account, t.ts, WINDOW) {
        match x.direction {
            Direction::In => {
                sources.insert(&x.counterparty);
                in_sum += x.amount_minor;
            }
            Direction::Out => {
                *out_by.entry(&x.counterparty).or_default() += x.amount_minor;
                out_sum += x.amount_minor;
            }
        }
    }
    if sources.len() < 6 || in_sum == 0 || (out_sum as f64) < 0.8 * in_sum as f64 {
        return None;
    }
    let mut v: Vec<i64> = out_by.values().copied().collect();
    v.sort_unstable_by(|a, b| b.cmp(a));
    let top2: i64 = v.iter().take(2).sum();
    let share = top2 as f64 / out_sum as f64;
    if share < 0.8 {
        return None;
    }
    Some(Finding {
        rule_id: MULE_HUB,
        name: "Mule hub: many sources, few destinations",
        typology: "layering",
        severity: Severity::High,
        score: 75,
        account: t.account.clone(),
        evidence: vec![
            Evidence { label: "distinct sources in 7d".into(), observed: sources.len().to_string(), threshold: "≥ 6".into() },
            Evidence { label: "outflow held by top 2 destinations".into(), observed: format!("{:.0}%", share * 100.0), threshold: "≥ 80%".into() },
            Evidence { label: "forwarded share of inflow".into(), observed: format!("{:.0}%", 100.0 * out_sum as f64 / in_sum as f64), threshold: "≥ 80%".into() },
        ],
        dedupe: format!("mh:{}:{}", t.account, t.ts / WINDOW),
    })
}

/// One account sends several similar, individually sizeable payments to many different beneficiaries within
/// days (structured distribution / smurfing). Amount similarity is what separates it from ordinary many-payee
/// spending: the largest payment is at most 1.6x the smallest.
pub fn fan_out(hist: &History, t: &Txn) -> Option<Finding> {
    if t.direction != Direction::Out {
        return None;
    }
    const WINDOW: i64 = 72 * 3600;
    const MIN_EACH_MINOR: i64 = 100_000;
    let mut dests: HashSet<&str> = HashSet::new();
    let (mut n, mut sum, mut lo, mut hi) = (0usize, 0i64, i64::MAX, 0i64);
    for x in hist.window(&t.account, t.ts, WINDOW) {
        if x.direction == Direction::Out && x.amount_minor >= MIN_EACH_MINOR && !x.counterparty.is_empty() {
            n += 1;
            sum += x.amount_minor;
            lo = lo.min(x.amount_minor);
            hi = hi.max(x.amount_minor);
            dests.insert(&x.counterparty);
        }
    }
    if t.amount_minor < MIN_EACH_MINOR || n < 5 || dests.len() < 5 || (hi as f64) > 1.6 * lo as f64 {
        return None;
    }
    Some(Finding {
        rule_id: FAN_OUT,
        name: "Fan-out: similar sizeable payments to many beneficiaries",
        typology: "structuring",
        severity: Severity::High,
        score: 70,
        account: t.account.clone(),
        evidence: vec![
            Evidence { label: "payments in 72h".into(), observed: n.to_string(), threshold: "≥ 5".into() },
            Evidence { label: "distinct beneficiaries".into(), observed: dests.len().to_string(), threshold: "≥ 5".into() },
            Evidence { label: "largest / smallest payment".into(), observed: format!("{:.2}x", hi as f64 / lo as f64), threshold: "≤ 1.6x".into() },
            Evidence { label: "total sent".into(), observed: fmt_money(sum), threshold: String::new() },
        ],
        dedupe: format!("fo:{}:{}", t.account, t.ts / WINDOW),
    })
}

/// Parameters for [`loop_closed`], taken from the AML system's `CIRCULAR_FLOW` rule.
#[derive(Clone, Copy, Debug)]
pub struct LoopParams {
    pub window_secs: i64,
    pub min_hops: usize,
    pub max_hops: usize,
    /// Every hop must carry within this fraction of the triggering amount (0 = no amount test).
    pub amount_tol: f64,
    /// A closing payment that repeats an earlier payment on the same pair at the same value (relative tolerance) is a
    /// standing order, not new round-tripping (0 = off).
    pub repeat_tol: f64,
}

impl Default for LoopParams {
    fn default() -> Self {
        LoopParams { window_secs: 14 * 86_400, min_hops: 3, max_hops: 5, amount_tol: 0.10, repeat_tol: 1e-4 }
    }
}

/// Streaming round-trip test: does this payment close a loop of recent, similar-sized payments that started and ends
/// at the paying account? Breadth-first from the beneficiary, bounded at 128 accounts. The earlier legs are named in
/// the evidence (`linked txn`) so they can be reviewed with the closing payment.
pub fn loop_closed(hist: &History, t: &Txn, p: &LoopParams) -> Option<Finding> {
    if t.direction != Direction::Out || t.counterparty.is_empty() || t.counterparty == t.account {
        return None;
    }
    let amt = t.amount();
    if p.repeat_tol > 0.0 && hist.window(&t.account, t.ts, p.window_secs).any(|x| x.id != t.id && x.direction == Direction::Out && x.counterparty == t.counterparty && (x.amount() - amt).abs() <= p.repeat_tol * amt) {
        return None;
    }
    struct Node<'a> {
        acct: &'a str,
        depth: usize,
        parent: usize,
        via: &'a str,
    }
    let mut nodes: Vec<Node> = vec![Node { acct: t.counterparty.as_str(), depth: 0, parent: usize::MAX, via: "" }];
    let mut i = 0;
    while i < nodes.len() {
        let (acct, depth) = (nodes[i].acct, nodes[i].depth);
        for f in hist.window(acct, t.ts, p.window_secs) {
            if f.direction != Direction::Out || f.counterparty.is_empty() || (p.amount_tol > 0.0 && (f.amount() - amt).abs() > p.amount_tol * amt) {
                continue;
            }
            if f.counterparty == t.account {
                let hops = depth + 2;
                if hops >= p.min_hops && hops <= p.max_hops {
                    let mut linked = vec![f.id.as_str()];
                    let mut j = i;
                    while nodes[j].parent != usize::MAX {
                        linked.push(nodes[j].via);
                        j = nodes[j].parent;
                    }
                    let mut evidence = vec![
                        Evidence { label: "loop length (hops)".into(), observed: hops.to_string(), threshold: format!("{}-{}", p.min_hops, p.max_hops) },
                        Evidence { label: "hop size vs closing payment".into(), observed: format!("within {:.0}%", p.amount_tol * 100.0), threshold: String::new() },
                    ];
                    evidence.extend(linked.into_iter().take(6).map(|id| Evidence { label: "linked txn".into(), observed: id.to_string(), threshold: String::new() }));
                    return Some(Finding {
                        rule_id: LOOP_CLOSE,
                        name: "Payment closes a round-trip loop",
                        typology: "layering",
                        severity: Severity::High,
                        score: 65,
                        account: t.account.clone(),
                        evidence,
                        dedupe: format!("lc:{}:{}", t.account, t.ts / 86_400),
                    });
                }
            } else if depth + 3 <= p.max_hops && f.counterparty != t.counterparty && nodes.len() < 128 && !nodes.iter().any(|n| n.acct == f.counterparty) {
                nodes.push(Node { acct: f.counterparty.as_str(), depth: depth + 1, parent: i, via: f.id.as_str() });
            }
        }
        i += 1;
    }
    None
}

/// Money that returns to where it started through two or more intermediaries (length 3..=5) among
/// monitored accounts, with edge sizes similar enough that value was retained around the loop.
pub fn round_trip_cycles(txns: &[Txn], monitored: &BTreeSet<String>, since: Ts) -> Vec<Finding> {
    // Aggregate payer -> payee volume among monitored accounts.
    let mut adj: BTreeMap<&str, BTreeMap<&str, (i64, u32)>> = BTreeMap::new();
    for t in txns.iter().filter(|t| t.ts >= since && t.direction == Direction::Out) {
        if monitored.contains(&t.counterparty) && t.counterparty != t.account {
            let e = adj.entry(&t.account).or_default().entry(&t.counterparty).or_insert((0, 0));
            e.0 += t.amount_minor;
            e.1 += 1;
        }
    }
    // Keep the 20 heaviest outgoing edges per node: bounds the search on hub accounts.
    let pruned: BTreeMap<&str, Vec<(&str, i64)>> = adj
        .iter()
        .map(|(k, v)| {
            // Hops under the floor cannot carry a laundering loop worth reporting and, in a busy network, drown the
            // search in tiny everyday loops.
            let mut e: Vec<(&str, i64)> = v.iter().map(|(d, (amt, _))| (*d, *amt)).filter(|(_, amt)| *amt >= MIN_LOOP_HOP_MINOR).collect();
            e.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
            e.truncate(20);
            (*k, e)
        })
        .collect();
    let nodes: Vec<&str> = pruned.keys().copied().collect();
    let mut cycles: Vec<Vec<(&str, i64)>> = vec![];
    let mut budget: u64 = 5_000_000;
    for &start in &nodes {
        let mut path: Vec<(&str, i64)> = vec![(start, 0)];
        dfs(start, start, &pruned, &mut path, &mut cycles, &mut budget);
        if cycles.len() >= 500 || budget == 0 {
            break;
        }
    }
    let mut out = vec![];
    for cyc in cycles {
        let amounts: Vec<i64> = cyc.iter().skip(1).map(|x| x.1).collect();
        let (mn, mx) = (*amounts.iter().min().unwrap(), *amounts.iter().max().unwrap());
        if (mn as f64) < 0.5 * mx as f64 {
            continue;
        }
        let names: Vec<&str> = cyc[..cyc.len() - 1].iter().map(|x| x.0).collect();
        let loop_str = format!("{} → {}", names.join(" → "), names[0]);
        out.push(Finding {
            rule_id: CYCLE,
            name: "Round-trip: funds return to origin",
            typology: "layering",
            severity: Severity::High,
            score: 80,
            account: names[0].to_string(),
            evidence: vec![
                Evidence { label: "loop".into(), observed: loop_str, threshold: "length 3–5".into() },
                Evidence { label: "smallest hop".into(), observed: fmt_money(mn), threshold: "≥ 50% of largest hop".into() },
                Evidence { label: "largest hop".into(), observed: fmt_money(mx), threshold: String::new() },
            ],
            dedupe: format!("cy:{}", names.join(">")),
        });
    }
    out
}

fn dfs<'a>(start: &'a str, cur: &'a str, g: &BTreeMap<&'a str, Vec<(&'a str, i64)>>, path: &mut Vec<(&'a str, i64)>, found: &mut Vec<Vec<(&'a str, i64)>>, budget: &mut u64) {
    if found.len() >= 500 || *budget == 0 {
        return;
    }
    *budget -= 1;
    let Some(next) = g.get(cur) else { return };
    for &(n, amt) in next {
        if n == start {
            if path.len() >= 3 {
                // Shape: [(start,0),(n1,hop1),...,(nk,hopk),(start,closing_hop)].
                let mut rec = path.clone();
                rec.push((start, amt));
                // Apply the value-retention test here so the 500-loop cap counts only loops worth reporting.
                let hops = rec.iter().skip(1).map(|x| x.1);
                let (mn, mx) = (hops.clone().min().unwrap_or(0), hops.max().unwrap_or(0));
                if (mn as f64) >= 0.5 * mx as f64 {
                    found.push(rec);
                }
            }
            continue;
        }
        // Canonical rooting: only walk through nodes that sort after the start, so each loop is found once.
        if n < start || path.iter().any(|p| p.0 == n) || path.len() >= 5 {
            continue;
        }
        path.push((n, amt));
        dfs(start, n, g, path, found, budget);
        path.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(id: &str, ts: i64, acct: &str, cp: &str, amt: i64, dir: Direction) -> Txn {
        Txn { id: id.into(), ts, account: acct.into(), counterparty: cp.into(), counterparty_country: "BZ".into(), amount_minor: amt * 100, currency: "USD".into(), direction: dir, channel: Channel::Wire, memo: String::new(), attributes: Default::default() }
    }

    #[test]
    fn pass_through_fires_on_matching_out_and_not_on_partial() {
        let mut h = History::default();
        let i = t("1", 0, "A", "src", 10_000, Direction::In);
        h.record(&i);
        let small = t("2", 3600, "A", "dst", 2_000, Direction::Out);
        h.record(&small);
        assert!(pass_through(&h, &small).is_none(), "20% out is ordinary spending");
        let big = t("3", 7200, "A", "dst", 8_000, Direction::Out);
        h.record(&big);
        let f = pass_through(&h, &big).expect("100% forwarded within 2h");
        assert_eq!(f.rule_id, PASS_THROUGH);
    }

    #[test]
    fn mule_hub_needs_fan_in_and_narrow_out() {
        let mut h = History::default();
        for k in 0..6 {
            h.record(&t(&format!("i{k}"), k * 100, "H", &format!("s{k}"), 900, Direction::In));
        }
        let o = t("o", 1000, "H", "boss", 5_200, Direction::Out);
        h.record(&o);
        assert!(mule_hub(&h, &o).is_some());
        let mut h2 = History::default();
        for k in 0..3 {
            h2.record(&t(&format!("i{k}"), k * 100, "H", &format!("s{k}"), 900, Direction::In));
        }
        let o2 = t("o", 1000, "H", "boss", 2_500, Direction::Out);
        h2.record(&o2);
        assert!(mule_hub(&h2, &o2).is_none());
    }

    #[test]
    fn card_spending_does_not_hide_a_hub_but_spread_out_funds_do_not_trigger() {
        let mut h = History::default();
        for k in 0..6 {
            h.record(&t(&format!("i{k}"), k * 100, "H", &format!("s{k}"), 900, Direction::In));
        }
        for k in 0..12 {
            h.record(&t(&format!("m{k}"), 2000 + k, "H", &format!("merchant{k}"), 20, Direction::Out));
        }
        let o = t("o", 3000, "H", "boss", 5_000, Direction::Out);
        h.record(&o);
        assert!(mule_hub(&h, &o).is_some(), "5,000 of 5,240 outflow goes to one place");
        let mut spread = History::default();
        for k in 0..6 {
            spread.record(&t(&format!("i{k}"), k * 100, "H", &format!("s{k}"), 900, Direction::In));
        }
        let mut last = None;
        for k in 0..6 {
            let x = t(&format!("o{k}"), 1000 + k, "H", &format!("dest{k}"), 850, Direction::Out);
            spread.record(&x);
            last = Some(x);
        }
        assert!(mule_hub(&spread, &last.unwrap()).is_none(), "six equal destinations is not consolidation");
    }

    #[test]
    fn finds_each_cycle_once_and_ignores_lopsided_or_short_loops() {
        let m: BTreeSet<String> = ["A", "B", "C", "D", "E"].iter().map(|s| s.to_string()).collect();
        let txns = vec![
            t("1", 10, "A", "B", 5_000, Direction::Out),
            t("2", 20, "B", "C", 4_900, Direction::Out),
            t("3", 30, "C", "A", 4_800, Direction::Out),
            // Ping-pong between D and E is length 2: not reported here.
            t("4", 40, "D", "E", 1_000, Direction::Out),
            t("5", 50, "E", "D", 1_000, Direction::Out),
        ];
        let f = round_trip_cycles(&txns, &m, 0);
        assert_eq!(f.len(), 1, "{:?}", f.iter().map(|x| x.dedupe.clone()).collect::<Vec<_>>());
        assert_eq!(f[0].dedupe, "cy:A>B>C");
        // Same loop but one hop is tiny: value is not circulating.
        let lop = vec![t("1", 10, "A", "B", 5_000, Direction::Out), t("2", 20, "B", "C", 100, Direction::Out), t("3", 30, "C", "A", 4_800, Direction::Out)];
        assert!(round_trip_cycles(&lop, &m, 0).is_empty());
    }

    #[test]
    fn fan_out_needs_many_similar_sizeable_payments() {
        let mut h = History::default();
        let mut last = None;
        for i in 0..5 {
            let x = t(&i.to_string(), i * 3600, "A", &format!("d{i}"), 9_000 + i * 100, Direction::Out);
            h.record(&x);
            last = fan_out(&h, &x);
        }
        let f = last.expect("five similar payments to five beneficiaries");
        assert_eq!(f.rule_id, FAN_OUT);
        // Same count but wildly different sizes: ordinary spending, not distribution.
        let mut h = History::default();
        let mut hit = false;
        for i in 0..6 {
            let x = t(&i.to_string(), i * 3600, "B", &format!("d{i}"), 1_000 * (1 + i * 3), Direction::Out);
            h.record(&x);
            hit |= fan_out(&h, &x).is_some();
        }
        assert!(!hit);
    }

    #[test]
    fn loop_is_found_even_when_everyday_tiny_loops_abound() {
        let monitored: BTreeSet<String> = (0..60).map(|i| format!("N{i:02}")).chain(["Z1", "Z2", "Z3", "Z4"].map(String::from)).collect();
        let mut txns = vec![];
        let mut id = 0;
        let mut add = |a: &str, b: &str, amt: i64| {
            id += 1;
            txns.push(t(&id.to_string(), id, a, b, amt, Direction::Out));
        };
        // Dense web of small payments: thousands of 3-loops, all far below the hop floor.
        for i in 0..60 {
            for j in 1..=6 {
                add(&format!("N{i:02}"), &format!("N{:02}", (i + j) % 60), 50);
            }
        }
        // One real loop that sorts after every N-node.
        add("Z1", "Z2", 60_000);
        add("Z2", "Z3", 59_000);
        add("Z3", "Z4", 58_000);
        add("Z4", "Z1", 57_000);
        let found = round_trip_cycles(&txns, &monitored, 0);
        assert_eq!(found.len(), 1, "{:?}", found.iter().map(|f| f.dedupe.clone()).collect::<Vec<_>>());
    }

    #[test]
    fn loop_closed_needs_similar_amounts_and_ignores_standing_orders() {
        let p = LoopParams::default();
        let run = |legs: &[(&str, &str, i64)], last: (&str, &str, i64)| {
            let mut h = History::default();
            for (i, (a, b, amt)) in legs.iter().enumerate() {
                h.record(&t(&format!("e{i}"), i as i64 * 3600, a, b, *amt, Direction::Out));
            }
            let c = t("close", 99_999, last.0, last.1, last.2, Direction::Out);
            h.record(&c);
            loop_closed(&h, &c, &p)
        };
        let f = run(&[("A", "B", 10_000), ("B", "C", 9_900)], ("C", "A", 9_800)).expect("3-hop loop");
        assert_eq!(f.rule_id, LOOP_CLOSE);
        assert_eq!(f.evidence.iter().filter(|e| e.label == "linked txn").count(), 2);
        assert!(run(&[("A", "B", 10_000), ("B", "C", 400)], ("C", "A", 9_800)).is_none(), "chance loop: hop sizes differ");
        assert!(run(&[("A", "B", 10_000)], ("B", "A", 10_000)).is_none(), "two-party return is not a loop of 3+");
        // C->A repeats an earlier identical C->A payment: standing order.
        assert!(run(&[("C", "A", 9_800), ("A", "B", 10_000), ("B", "C", 9_900)], ("C", "A", 9_800)).is_none());
    }
}
