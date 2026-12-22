//! Human-readable descriptions shared by the engine (alert evidence) and the UI (rule studio).
use crate::*;

pub fn trim_num(n: f64) -> String {
    if (n - n.round()).abs() < 1e-9 {
        format!("{}", n.round() as i64)
    } else {
        format!("{n:.2}")
    }
}

pub fn field_name(f: Field) -> &'static str {
    match f {
        Field::Amount => "amount",
        Field::Channel => "channel",
        Field::Direction => "direction",
        Field::CounterpartyCountry => "counterparty country",
        Field::Counterparty => "counterparty",
        Field::Account => "account",
        Field::CustomerCountry => "customer country",
        Field::CustomerRisk => "customer risk tier",
        Field::Pep => "PEP flag",
        Field::HourOfDay => "hour of day (UTC)",
        Field::AccountAgeDays => "account age (days)",
        Field::CrossBorder => "cross-border flag",
        Field::AmountVsBaseline => "amount vs account average (x)",
    }
}

pub fn metric_name(m: Metric) -> &'static str {
    match m {
        Metric::Count => "transaction count",
        Metric::SumAmount => "total amount",
        Metric::MaxAmount => "largest amount",
        Metric::AvgAmount => "average amount",
        Metric::DistinctCounterparties => "distinct counterparties",
        Metric::DistinctCountries => "distinct countries",
    }
}

pub fn human_window(s: i64) -> String {
    if s % 86_400 == 0 {
        format!("{}d", s / 86_400)
    } else if s % 3600 == 0 {
        format!("{}h", s / 3600)
    } else if s % 60 == 0 {
        format!("{}m", s / 60)
    } else {
        format!("{s}s")
    }
}

fn value_str(v: &Value) -> String {
    match v {
        Value::Bool(b) => b.to_string(),
        Value::Num(n) => trim_num(*n),
        Value::Text(t) => t.clone(),
    }
}

pub fn describe(e: &Expr) -> String {
    match e {
        Expr::All { of } => format!("({})", of.iter().map(describe).collect::<Vec<_>>().join(" AND ")),
        Expr::Any { of } => format!("({})", of.iter().map(describe).collect::<Vec<_>>().join(" OR ")),
        Expr::Not { of } => format!("NOT {}", describe(of)),
        Expr::Cmp { field, cmp, value } => format!("{} {} {}", field_name(*field), cmp.symbol(), value_str(value)),
        Expr::InList { field, list } => format!("{} in list '{}'", field_name(*field), list),
        Expr::Attr { source, key, cmp, value } => format!("{}attribute '{}' {} {}", if *source == AttrSource::Customer { "customer " } else { "" }, key, cmp.symbol(), value_str(value)),
        Expr::AttrInList { source, key, list } => format!("{}attribute '{}' in list '{}'", if *source == AttrSource::Customer { "customer " } else { "" }, key, list),
        Expr::Agg { metric, window_secs, cmp, value, filter } => {
            let f = filter.as_ref().map(|f| format!(" where {}", describe(f))).unwrap_or_default();
            format!("{} over {} {} {}{}", metric_name(*metric), human_window(*window_secs), cmp.symbol(), trim_num(*value), f)
        }
    }
}

/// `YYYY-MM-DD HH:MM` in UTC (Howard Hinnant's public-domain civil-from-days algorithm).
pub fn fmt_ts(ts: Ts) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", secs / 3600, (secs % 3600) / 60)
}
