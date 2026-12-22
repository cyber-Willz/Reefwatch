//! Replay a labelled dataset through the real engine and write one decision per transaction.
//! usage: replay <txns.csv> <customers.csv> <out.csv> [config.json]
//! txns (header row, any order): id,ts,account,counterparty,country,amount,direction(in|out),channel[,currency]
//! customers: id,country,risk,opened_ts. Also writes <out>.alerts.csv (account,rule,txn,ts) after a final graph scan.
//! config: {"lists": {name: [..]}, "rules": [Rule]}  - rules go through shadow + two-person approval.
use reef_engine::Actor;
use reef_types::*;
use std::io::Write;

/// CSV cell to JSON: empty = absent, numbers and true/false keep their type, anything else is text.
fn attr_value(v: &str) -> serde_json::Value {
    if v.is_empty() {
        serde_json::Value::Null
    } else if let Ok(n) = v.parse::<f64>() {
        serde_json::json!(n)
    } else if v == "true" || v == "false" {
        serde_json::json!(v == "true")
    } else {
        serde_json::json!(v)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 3 {
        return Err("usage: replay <txns.csv> <customers.csv> <out.csv> [config.json]".into());
    }
    let mut e = reef_engine::in_memory()?;
    if let Some(cap) = std::env::var("REEF_LEDGER_CAP").ok().and_then(|v| v.parse().ok()) {
        e.set_ledger_cap(cap);
    }
    let labels: Option<std::collections::HashMap<String, bool>> = std::env::var("REEF_LABELS").ok().map(|p| std::fs::read_to_string(p).map(|t| t.lines().skip(1).filter_map(|l| { let f: Vec<&str> = l.split(',').collect(); Some((f.first()?.to_string(), f.get(3)? == &"1")) }).collect())).transpose()?;
    let mut obs: Vec<(Vec<String>, bool)> = vec![];
    // REEF_ASYNC=1: loop, fan-out and graph-cycle detection run in an analytics worker; its findings are applied to the
    // engine in batches of 1,000 transactions, as the findings topic would deliver them.
    let mut worker = std::env::var_os("REEF_ASYNC").map(|_| reef_analytics::worker::Worker::new(Default::default()));
    if worker.is_some() {
        e.set_async_analytics(true);
    }
    let mut pending: Vec<reef_analytics::message::FindingMsg> = vec![];
    let (mut worker_secs, mut apply_secs) = (0.0f64, 0.0f64);
    let who = |n: &str, role| Actor { name: n.into(), role };
    for line in std::fs::read_to_string(&a[1])?.lines().skip(1) {
        let f: Vec<&str> = line.split(',').collect();
        let risk_tier = match f[2] { "low" => RiskTier::Low, "high" => RiskTier::High, _ => RiskTier::Medium };
        e.upsert_customer(Customer { id: f[0].into(), name: f[0].into(), country: f[1].into(), kind: PartyKind::Individual, risk_tier, pep: false, opened_ts: f[3].parse()?, attributes: Default::default() }, "replay")?;
    }
    if let Some(path) = a.get(3) {
        let cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
        if let Some(lists) = cfg["lists"].as_object() {
            for (name, v) in lists {
                e.set_list(name, serde_json::from_value(v.clone())?, &who("admin", Role::Admin))?;
            }
        }
        if let Some(ids) = cfg["retire"].as_array() {
            for id in ids.iter().filter_map(|v| v.as_str()) {
                let ap = e.request_retire(id, &who("author", Role::Officer))?;
                e.decide(ap.id, &who("second", Role::Officer), true, "replay")?;
                e.decide(ap.id, &who("third", Role::Admin), true, "replay")?;
            }
        }
        let rules: Vec<Rule> = serde_json::from_value(cfg.get("rules").cloned().unwrap_or_else(|| serde_json::json!([])))?;
        for r in rules {
            let id = r.id.clone();
            let author = who("author", Role::Officer);
            e.save_draft(r, &author)?;
            e.deploy_shadow(&id, &author)?;
            let ap = e.request_publish(&id, &author)?;
            e.decide(ap.id, &who("second", Role::Officer), true, "replay")?;
            e.decide(ap.id, &who("third", Role::Admin), true, "replay")?;
        }
    }
    let mut out = std::io::BufWriter::new(std::fs::File::create(&a[2])?);
    writeln!(out, "id,risk,action,rules")?;
    let (start, mut n, mut rejected) = (std::time::Instant::now(), 0usize, 0usize);
    let text = std::fs::read_to_string(&a[0])?;
    let mut lines = text.lines();
    let head: Vec<&str> = lines.next().ok_or("empty txns file")?.split(',').collect();
    let col = |name: &str| head.iter().position(|h| *h == name);
    let need = |name: &str| col(name).ok_or_else(|| format!("txns file needs a '{name}' column"));
    let (ci, ct, ca, cc, cn, cm, cd, ch) = (need("id")?, need("ts")?, need("account")?, col("counterparty"), need("country")?, need("amount")?, need("direction")?, need("channel")?);
    let ccur = col("currency");
    for line in lines {
        let f: Vec<&str> = line.split(',').collect();
        let channel: Channel = serde_json::from_value(f[ch].into())?;
        let direction = if f[cd] == "in" { Direction::In } else { Direction::Out };
        let t = Txn { id: f[ci].into(), ts: f[ct].parse()?, account: f[ca].into(), counterparty: cc.map(|i| f[i].to_string()).unwrap_or_default(), counterparty_country: f[cn].into(), amount_minor: (f[cm].parse::<f64>()? * 100.0).round() as i64, currency: ccur.map(|i| f[i].to_string()).unwrap_or_else(|| "USD".into()), direction, channel, memo: String::new(), attributes: f.iter().zip(&head).filter_map(|(v, h)| h.strip_prefix("attr.").map(|k| (k.to_string(), attr_value(v)))).filter(|(_, v)| !v.is_null()).collect() };
        let for_worker = worker.as_ref().map(|_| t.clone());
        match e.ingest(t) {
            Ok(d) => {
                let ids: Vec<&str> = d.alerts.iter().map(|x| x.rule_id.as_str()).collect();
                writeln!(out, "{},{},{:?},{}", d.txn_id, d.risk_score, d.action, ids.join("|"))?;
                if let Some(l) = &labels {
                    if let Some(&y) = l.get(&d.txn_id) {
                        obs.push((ids.iter().map(|s| s.to_string()).collect(), y));
                    }
                }
                n += 1;
                if let (Some(w), Some(t)) = (worker.as_mut(), for_worker) {
                    let t0 = std::time::Instant::now();
                    pending.extend(w.on_txn(t));
                    worker_secs += t0.elapsed().as_secs_f64();
                    if n % 1000 == 0 && !pending.is_empty() {
                        let t1 = std::time::Instant::now();
                        e.apply_findings(&std::mem::take(&mut pending))?;
                        apply_secs += t1.elapsed().as_secs_f64();
                    }
                }
            }
            Err(_) => rejected += 1,
        }
    }
    if let Some(w) = worker.as_mut() {
        pending.extend(w.scan_graph());
        e.apply_findings(&std::mem::take(&mut pending))?;
        eprintln!("async analytics: worker {:.1}s (separate process in production), applying findings {:.1}s, stats {:?}", worker_secs, apply_secs, w.stats);
    }
    eprintln!("ingest: n={n} rejected={rejected} secs={:.1}", start.elapsed().as_secs_f64());
    let scan_start = std::time::Instant::now();
    let scan = e.scan_graph_window(std::env::var("REEF_SCAN_DAYS").ok().and_then(|v| v.parse().ok()).unwrap_or(30))?;
    eprintln!("scan_graph secs={:.1}", scan_start.elapsed().as_secs_f64());
    eprintln!("scan: cycles_found={} new_alerts={} link_alerts={} gnn={} holdout_auc={:?} baseline_auc={:?}", scan.cycles_found, scan.new_alerts, scan.link_alerts, scan.gnn_trained, scan.holdout_auc, scan.baseline_auc);
    let mut al = std::io::BufWriter::new(std::fs::File::create(format!("{}.alerts.csv", a[2]))?);
    writeln!(al, "account,rule,txn,ts,shadow,score,linked")?;
    for x in e.state_snapshot().alerts {
        let linked: Vec<&str> = x.evidence.iter().filter(|v| v.label == "linked txn").map(|v| v.observed.as_str()).collect();
        writeln!(al, "{},{},{},{},{},{},{}", x.account, x.rule_id, x.txn_id, x.ts, x.shadow, x.score, linked.join("|"))?;
    }
    if labels.is_some() {
        eprintln!("rule statistics against labels (per transaction leg):");
        eprintln!("  {:34} {:>7} {:>7} {:>8} {:>8} {:>7} {:>6}", "rule", "hits", "pos", "prec", "lower", "lift", "score");
        for r in reef_engine::calibrate::rule_stats(obs.iter().map(|(v, y)| (v.as_slice(), *y)), 30) {
            eprintln!("  {:34} {:>7} {:>7} {:>8.3} {:>8.3} {:>7.1} {:>6}", r.rule, r.hits, r.positives, r.precision, r.precision_lower, r.lift, r.suggested_score.map(|v| v.to_string()).unwrap_or_default());
        }
    }
    eprintln!("ledger_len={} retired={}", e.ledger_len(), e.ledger_retired());
    let secs = start.elapsed().as_secs_f64();
    let st = e.audit_status();
    eprintln!("ingested={n} rejected={rejected} secs={secs:.1} tps={:.0} audit_entries={} audit_intact={}", n as f64 / secs, st.entries, st.intact);
    Ok(())
}
