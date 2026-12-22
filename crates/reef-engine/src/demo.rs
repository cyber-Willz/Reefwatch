//! Starter rules and a deterministic synthetic data set with planted scenarios.
//! All names, accounts and amounts are fictional. Thresholds are illustrative defaults for demonstration:
//! operators must set their own from their jurisdiction's requirements and their risk assessment.
use reef_types::*;

fn num(n: f64) -> Value {
    Value::Num(n)
}
fn text(s: &str) -> Value {
    Value::Text(s.into())
}

pub fn default_rules() -> Vec<Rule> {
    let day = 86_400;
    let base = |id: &str, name: &str, desc: &str, sev: Severity, score: u8, typ: &str, expr: Expr| Rule { id: id.into(), name: name.into(), description: desc.into(), version: 1, severity: sev, score, typology: typ.into(), mode: RuleMode::Live, expr, author: "starter-set".into() };
    vec![
        base(
            "cash.repeated_near_threshold",
            "Repeated cash just under the reporting line",
            "Three or more cash movements between 8,000 and 10,000 within three days (illustrative band).",
            Severity::High,
            65,
            "structuring",
            Expr::Agg { metric: Metric::Count, window_secs: 3 * day, cmp: Cmp::Ge, value: 3.0, filter: Some(Box::new(Expr::All { of: vec![Expr::Cmp { field: Field::Channel, cmp: Cmp::Eq, value: text("cash") }, Expr::Cmp { field: Field::Amount, cmp: Cmp::Ge, value: num(8000.0) }, Expr::Cmp { field: Field::Amount, cmp: Cmp::Lt, value: num(10000.0) }] })) },
        ),
        base(
            "wire.high_risk_jurisdiction",
            "Wire to a high-risk jurisdiction",
            "Wire of 3,000 or more where the counterparty country is on the operator's high-risk list.",
            Severity::Medium,
            55,
            "jurisdiction",
            Expr::All { of: vec![Expr::Cmp { field: Field::Channel, cmp: Cmp::Eq, value: text("wire") }, Expr::InList { field: Field::CounterpartyCountry, list: "high_risk_jurisdictions".into() }, Expr::Cmp { field: Field::Amount, cmp: Cmp::Ge, value: num(3000.0) }] },
        ),
        base("velocity.counterparty_spread", "Unusually many counterparties in a day", "Eight or more distinct counterparties within 24 hours.", Severity::Medium, 45, "velocity", Expr::Agg { metric: Metric::DistinctCounterparties, window_secs: day, cmp: Cmp::Ge, value: 8.0, filter: None }),
        base(
            "account.new_high_volume",
            "New account with heavy volume",
            "Account under 30 days old moving 20,000 or more in a week.",
            Severity::High,
            60,
            "account_behaviour",
            Expr::All { of: vec![Expr::Cmp { field: Field::AccountAgeDays, cmp: Cmp::Lt, value: num(30.0) }, Expr::Agg { metric: Metric::SumAmount, window_secs: 7 * day, cmp: Cmp::Ge, value: 20_000.0, filter: None }] },
        ),
        base("pep.large_movement", "Large movement on a PEP account", "Single movement of 5,000 or more on a politically exposed customer.", Severity::Medium, 50, "pep", Expr::All { of: vec![Expr::Cmp { field: Field::Pep, cmp: Cmp::Eq, value: Value::Bool(true) }, Expr::Cmp { field: Field::Amount, cmp: Cmp::Ge, value: num(5000.0) }] }),
    ]
}

/// Small deterministic generator (xorshift64*). No external RNG so datasets are reproducible.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo + 1) as u64) as i64
    }
}

pub fn generate(now: i64) -> (Vec<Customer>, Vec<Txn>) {
    let day = 86_400i64;
    let start = now - 14 * day;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let first = ["Ana", "Ben", "Cora", "Dev", "Elena", "Femi", "Gus", "Hana", "Ivo", "Jada", "Kofi", "Lena"];
    let last = ["Almond", "Bright", "Cobb", "Dacosta", "Easton", "Fuller", "Garbutt", "Hyde"];
    let mut customers = vec![];
    for i in 0..40usize {
        let id = format!("ACC-{}", 1001 + i);
        let biz = i % 7 == 3;
        let name = if biz { format!("{} {} Supply Co", last[i % last.len()], first[i % first.len()]) } else { format!("{} {}", first[i % first.len()], last[(i * 3 + 1) % last.len()]) };
        customers.push(Customer { id, name, country: "BZ".into(), kind: if biz { PartyKind::Business } else { PartyKind::Individual }, risk_tier: if i % 11 == 0 { RiskTier::Medium } else { RiskTier::Low }, pep: false, opened_ts: now - (200 + rng.range(0, 900)) * day, attributes: Default::default() });
    }
    let set = |cs: &mut Vec<Customer>, id: &str, f: &dyn Fn(&mut Customer)| {
        if let Some(c) = cs.iter_mut().find(|c| c.id == id) {
            f(c)
        }
    };
    set(&mut customers, "ACC-1005", &|c| {
        c.pep = true;
        c.risk_tier = RiskTier::High
    });
    set(&mut customers, "ACC-1036", &|c| c.name = "Harbour Light Traders".into());
    set(&mut customers, "ACC-1039", &|c| c.opened_ts = now - 10 * day);

    let mut txns: Vec<Txn> = vec![];
    let mut n = 0u64;
    let mut push = |ts: i64, acct: &str, cp: &str, country: &str, major: i64, dir: Direction, ch: Channel, memo: &str| {
        n += 1;
        txns.push(Txn { id: format!("T{n:06}"), ts, account: acct.into(), counterparty: cp.into(), counterparty_country: country.into(), amount_minor: major * 100, currency: "USD".into(), direction: dir, channel: ch, memo: memo.into(), attributes: Default::default() });
    };

    // Background: salary in, rent and card spend out, light peer transfers. Deliberately unremarkable.
    for i in 0..40usize {
        let acct = format!("ACC-{}", 1001 + i);
        for d in 0..14i64 {
            let t0 = start + d * day;
            if d % 7 == 2 {
                push(t0 + 9 * 3600, &acct, "Employer Payroll", "BZ", rng.range(1200, 3200), Direction::In, Channel::Ach, "payroll");
            }
            for k in 0..rng.range(1, 3) {
                push(t0 + (11 + k * 3) * 3600 + rng.range(0, 1800), &acct, &format!("Merchant {}", rng.range(1, 30)), "BZ", rng.range(8, 220), Direction::Out, Channel::Card, "card");
            }
            if d == 5 {
                push(t0 + 15 * 3600, &acct, "Landlord Holdings", "BZ", rng.range(700, 1600), Direction::Out, Channel::Ach, "rent");
            }
        }
    }

    // 1. Structuring: three near-threshold cash deposits over three days.
    for (d, amt) in [(3, 9200), (4, 9500), (5, 9800)] {
        push(start + d * day + 10 * 3600, "ACC-1007", "Cash deposit", "BZ", amt, Direction::In, Channel::Cash, "teller deposit");
    }
    // 2. Pass-through: large wire in, nearly all out hours later to a high-risk jurisdiction.
    push(start + 8 * day + 9 * 3600, "ACC-1012", "Halcyon Imports", "BZ", 24_000, Direction::In, Channel::Wire, "invoice 4471");
    push(start + 8 * day + 15 * 3600, "ACC-1012", "Tidewater Supply", "XA", 23_500, Direction::Out, Channel::Wire, "settlement");
    // 3. Round-trip ring among four monitored accounts.
    let ring = ["ACC-1020", "ACC-1021", "ACC-1022", "ACC-1023"];
    for (k, amt) in [15_000, 14_800, 14_650, 14_500].into_iter().enumerate() {
        push(start + 9 * day + (k as i64) * 4 * 3600 + 8 * 3600, ring[k], ring[(k + 1) % 4], "BZ", amt, Direction::Out, Channel::Internal, "consulting fee");
    }
    // 4. Mule hub: many small inbound transfers from distinct people, then one forwarded out.
    for k in 0..7 {
        push(start + 10 * day + k * 2400 + 8 * 3600, "ACC-1030", &format!("Individual {}", 500 + k), "BZ", 900 + k * 10, Direction::In, Channel::Ach, "gift");
    }
    push(start + 10 * day + 14 * 3600, "ACC-1030", "Mr Collector", "BZ", 6_000, Direction::Out, Channel::Wire, "family");
    // 5. High-risk jurisdiction wire.
    push(start + 6 * day + 13 * 3600, "ACC-1033", "Overseas Freight Ltd", "XB", 6_500, Direction::Out, Channel::Wire, "freight");
    // 6. Name that resembles a synthetic watchlist entry.
    push(start + 11 * day + 12 * 3600, "ACC-1036", "Victor Quilfeather", "BZ", 4_000, Direction::Out, Channel::Wire, "consulting");
    // 7. New account, heavy volume.
    for k in 0..6 {
        push(start + (4 + k) * day + 10 * 3600, "ACC-1039", &format!("Counterparty {}", k + 1), "BZ", 5_200, if k % 2 == 0 { Direction::In } else { Direction::Out }, Channel::Wire, "trade");
    }
    // 8. PEP large movement.
    push(start + 12 * day + 11 * 3600, "ACC-1005", "Estate Services Ltd", "BZ", 6_200, Direction::Out, Channel::Wire, "property");
    // Some ordinary internal peer payments so the relationship graph has texture.
    for k in 0..30 {
        let a = rng.range(1, 19);
        let b = rng.range(24, 40);
        push(start + rng.range(0, 13 * day), &format!("ACC-{}", 1000 + a), &format!("ACC-{}", 1000 + b), "BZ", rng.range(20, 400), Direction::Out, Channel::Internal, &format!("split {k}"));
    }
    txns.sort_by_key(|t| t.ts);
    (customers, txns)
}
