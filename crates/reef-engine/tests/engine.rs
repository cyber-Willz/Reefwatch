use reef_engine::api::{dispatch, parse_tokens, ApiConfig, Headers};
use reef_engine::{Actor, Engine, EngineError};
use reef_types::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

fn who(name: &str, role: Role) -> Actor {
    Actor { name: name.into(), role }
}

fn seeded() -> Engine {
    let mut e = reef_engine::in_memory().unwrap();
    e.seed_demo(&who("seed", Role::Admin)).unwrap();
    e
}

fn rules_by_account(e: &Engine) -> BTreeMap<String, BTreeSet<String>> {
    let mut m: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for a in e.alerts(None, false, 1000) {
        m.entry(a.account).or_default().insert(a.rule_id);
    }
    m
}

#[test]
fn every_planted_scenario_is_detected() {
    let e = seeded();
    let m = rules_by_account(&e);
    let has = |acct: &str, rule: &str| m.get(acct).is_some_and(|s| s.contains(rule));
    assert!(has("ACC-1007", "cash.repeated_near_threshold"), "{m:#?}");
    assert!(has("ACC-1012", "typology.pass_through"), "{m:#?}");
    assert!(has("ACC-1012", "wire.high_risk_jurisdiction"));
    assert!(has("ACC-1030", "typology.mule_hub"), "{m:#?}");
    assert!(has("ACC-1033", "wire.high_risk_jurisdiction"));
    assert!(has("ACC-1036", "screen.counterparty"), "{m:#?}");
    assert!(has("ACC-1039", "account.new_high_volume"), "{m:#?}");
    assert!(has("ACC-1005", "pep.large_movement"));
    assert!(m.values().any(|s| s.contains("typology.round_trip")), "ring not found: {m:#?}");
}

#[test]
fn ordinary_accounts_stay_quiet() {
    let e = seeded();
    let planted: BTreeSet<&str> = ["ACC-1005", "ACC-1007", "ACC-1012", "ACC-1020", "ACC-1021", "ACC-1022", "ACC-1023", "ACC-1030", "ACC-1033", "ACC-1036", "ACC-1039"].into_iter().collect();
    let noisy: Vec<_> = e.alerts(None, false, 1000).into_iter().filter(|a| !planted.contains(a.account.as_str())).map(|a| (a.account, a.rule_id)).collect();
    // Link-model alerts only ever attach to already-flagged accounts, so nothing outside the planted set should fire.
    assert!(noisy.is_empty(), "false positives on ordinary accounts: {noisy:?}");
}

#[test]
fn decisions_reflect_risk_and_shadow_rules_do_not_change_them() {
    let mut e = reef_engine::in_memory().unwrap();
    let now = 1_000_000;
    // Shadow a rule that would fire on every transaction >= 1.
    let analyst = who("rita", Role::Officer);
    let r = Rule { id: "shadow.any".into(), name: "any".into(), description: String::new(), version: 0, severity: Severity::High, score: 99, typology: "test".into(), mode: RuleMode::Draft, expr: Expr::Cmp { field: Field::Amount, cmp: Cmp::Ge, value: Value::Num(1.0) }, author: String::new() };
    e.save_draft(r, &analyst).unwrap();
    e.deploy_shadow("shadow.any", &analyst).unwrap();
    let t = Txn { id: "x1".into(), ts: now, account: "A".into(), counterparty: "shop".into(), counterparty_country: "BZ".into(), amount_minor: 5_000, currency: "USD".into(), direction: Direction::Out, channel: Channel::Card, memo: String::new(), attributes: Default::default() };
    let d = e.ingest(t.clone()).unwrap();
    assert_eq!(d.action, Action::Allow);
    assert_eq!(d.risk_score, 0);
    assert_eq!(d.shadow_alerts, 1);
    assert!(e.alerts(None, false, 10).is_empty(), "shadow alerts must stay out of the live queue");
    assert_eq!(e.alerts(None, true, 10).len(), 1);
    assert!(matches!(e.ingest(t), Err(EngineError::Conflict(_))), "duplicate ids rejected");
}

#[test]
fn bad_transactions_are_rejected() {
    let mut e = reef_engine::in_memory().unwrap();
    let ok = Txn { id: "ok".into(), ts: 10, account: "A".into(), counterparty: "b".into(), counterparty_country: "BZ".into(), amount_minor: 100, currency: "USD".into(), direction: Direction::In, channel: Channel::Ach, memo: String::new(), attributes: Default::default() };
    for bad in [Txn { amount_minor: 0, id: "z".into(), ..ok.clone() }, Txn { amount_minor: -5, id: "n".into(), ..ok.clone() }, Txn { currency: "usd".into(), id: "c".into(), ..ok.clone() }, Txn { account: String::new(), id: "a".into(), ..ok.clone() }, Txn { ts: i64::MAX, id: "f".into(), ..ok.clone() }] {
        assert!(matches!(e.ingest(bad), Err(EngineError::Invalid(_))));
    }
    assert!(e.ingest(ok).is_ok());
}

fn rule_for_gov() -> Rule {
    Rule { id: "big.out".into(), name: "Big outflow".into(), description: "test".into(), version: 0, severity: Severity::Medium, score: 50, typology: "test".into(), mode: RuleMode::Draft, expr: Expr::All { of: vec![Expr::Cmp { field: Field::Direction, cmp: Cmp::Eq, value: Value::Text("out".into()) }, Expr::Cmp { field: Field::Amount, cmp: Cmp::Ge, value: Value::Num(1000.0) }] }, author: String::new() }
}

#[test]
fn publishing_a_rule_needs_two_distinct_non_requesters() {
    let mut e = reef_engine::in_memory().unwrap();
    let (author, b, c, analyst) = (who("alice", Role::Officer), who("bob", Role::Officer), who("carol", Role::Admin), who("dan", Role::Analyst));
    e.save_draft(rule_for_gov(), &author).unwrap();
    let req = e.request_publish("big.out", &author).unwrap();
    assert_eq!(req.needed, 2);

    assert!(matches!(e.decide(req.id, &author, true, ""), Err(EngineError::Forbidden(_))), "requester cannot approve own change");
    assert!(matches!(e.decide(req.id, &analyst, true, ""), Err(EngineError::Forbidden(_))), "analysts cannot decide");
    assert!(matches!(e.request_publish("big.out", &author), Err(EngineError::Conflict(_))), "no duplicate pending request");

    let v = e.decide(req.id, &b, true, "ok").unwrap();
    assert_eq!(v.status, "pending", "one approval is not enough");
    assert!(e.rules().iter().find(|r| r.draft.id == "big.out").unwrap().active.is_none(), "not live yet");
    assert!(e.decide(req.id, &b, true, "again").is_err(), "same person cannot approve twice");
    let v = e.decide(req.id, &c, true, "ok").unwrap();
    assert_eq!(v.status, "approved");
    let live = e.rules().into_iter().find(|r| r.draft.id == "big.out").unwrap().active.unwrap();
    assert_eq!((live.mode, live.version), (RuleMode::Live, 1));

    // Live rule now affects decisions.
    let t = Txn { id: "t1".into(), ts: 100, account: "A".into(), counterparty: "shop".into(), counterparty_country: "BZ".into(), amount_minor: 250_000, currency: "USD".into(), direction: Direction::Out, channel: Channel::Wire, memo: String::new(), attributes: Default::default() };
    let d = e.ingest(t).unwrap();
    assert_eq!(d.risk_score, 50);
    assert_eq!(d.action, Action::Review);

    let st = e.audit_status();
    assert!(st.intact && st.entries >= 6, "{st:?}");
    let events: Vec<String> = e.audit_tail(100).into_iter().map(|r| r.event).collect();
    for want in ["rule.publish.request", "approval.approve", "rule.publish"] {
        assert!(events.iter().any(|x| x == want), "missing audit event {want}: {events:?}");
    }
}

#[test]
fn editing_a_draft_after_approval_was_requested_blocks_publication() {
    let mut e = reef_engine::in_memory().unwrap();
    let (author, b, c) = (who("alice", Role::Officer), who("bob", Role::Officer), who("carol", Role::Admin));
    e.save_draft(rule_for_gov(), &author).unwrap();
    let req = e.request_publish("big.out", &author).unwrap();
    e.decide(req.id, &b, true, "").unwrap();
    // Author quietly loosens the threshold after the first approval.
    let mut sneaky = rule_for_gov();
    sneaky.expr = Expr::Cmp { field: Field::Amount, cmp: Cmp::Ge, value: Value::Num(1.0) };
    e.save_draft(sneaky, &author).unwrap();
    let err = e.decide(req.id, &c, true, "").unwrap_err();
    assert!(matches!(err, EngineError::Conflict(_)), "{err}");
    assert!(e.rules().into_iter().find(|r| r.draft.id == "big.out").unwrap().active.is_none(), "nothing may go live");
    assert!(e.audit_tail(50).iter().any(|r| r.event == "rule.publish.stale"));
}

#[test]
fn analysts_cannot_author_rules() {
    let mut e = reef_engine::in_memory().unwrap();
    assert!(matches!(e.save_draft(rule_for_gov(), &who("dan", Role::Analyst)), Err(EngineError::Forbidden(_))));
}

#[test]
fn invalid_rules_are_rejected_with_every_reason() {
    let mut e = reef_engine::in_memory().unwrap();
    let mut r = rule_for_gov();
    r.score = 0;
    r.expr = Expr::InList { field: Field::Amount, list: "nope".into() };
    match e.save_draft(r, &who("alice", Role::Officer)) {
        Err(EngineError::Invalid(m)) => assert!(m.contains("score") && m.contains("text field") && m.contains("unknown list"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn backtest_reports_volume_and_incremental_accounts() {
    let mut e = seeded();
    // A candidate that flags any wire >= 20,000: only ACC-1012's inbound hits, which live rules already flag via typology
    // but NOT via any operator rule, so it should show up as incremental.
    let r = Rule { id: "wire.very_large".into(), name: "Very large wire".into(), description: String::new(), version: 0, severity: Severity::Medium, score: 40, typology: "test".into(), mode: RuleMode::Draft, expr: Expr::All { of: vec![Expr::Cmp { field: Field::Channel, cmp: Cmp::Eq, value: Value::Text("wire".into()) }, Expr::Cmp { field: Field::Amount, cmp: Cmp::Ge, value: Value::Num(20_000.0) }] }, author: String::new() };
    e.save_draft(r, &who("alice", Role::Officer)).unwrap();
    let rep = e.backtest("wire.very_large").unwrap();
    assert_eq!(rep.txns_replayed, e.ledger_len());
    assert_eq!(rep.accounts_flagged, 1);
    assert_eq!(rep.alerts, 1, "in-wire 24,000 and out-wire 23,500 hit the same account inside the 24h cooldown, so one alert");
    assert!(rep.incremental_accounts.is_empty() || rep.incremental_accounts == ["ACC-1012"]);
    assert_eq!(rep.sample.len(), 1);
}

#[test]
fn case_flow_requires_second_person_and_rejection_reopens() {
    let mut e = seeded();
    let (analyst, b, c) = (who("dan", Role::Analyst), who("bob", Role::Officer), who("carol", Role::Admin));
    let alert = e.alerts(Some(AlertStatus::Open), false, 1000).into_iter().find(|a| a.account == "ACC-1007").unwrap();
    let case = e.open_case(&[alert.id], &analyst).unwrap();
    assert!(case.report_draft.contains("DRAFT FOR HUMAN REVIEW") && case.report_draft.contains("ACC-1007"));
    assert!(matches!(e.request_closure(case.id, &analyst, Disposition::SarRecommended, "Structuring pattern across three days confirmed"), Err(EngineError::Conflict(_))), "must investigate first");
    e.start_investigation(case.id, &analyst).unwrap();
    assert!(e.request_closure(case.id, &analyst, Disposition::NoAction, "short").is_err(), "rationale too short");
    let req = e.request_closure(case.id, &analyst, Disposition::SarRecommended, "Structuring pattern across three days confirmed").unwrap();
    assert_eq!(req.needed, 2);
    assert_eq!(e.case(case.id).unwrap().status, CaseStatus::PendingClosure);

    // A rejection sends it back to investigation with the reason recorded.
    e.decide(req.id, &b, false, "needs customer outreach first").unwrap();
    let cs = e.case(case.id).unwrap();
    assert_eq!(cs.status, CaseStatus::Investigating);
    assert!(cs.notes.iter().any(|n| n.text.contains("needs customer outreach")));

    let req2 = e.request_closure(case.id, &analyst, Disposition::SarRecommended, "Outreach done; no credible explanation given").unwrap();
    e.decide(req2.id, &b, true, "").unwrap();
    assert_eq!(e.case(case.id).unwrap().status, CaseStatus::PendingClosure);
    e.decide(req2.id, &c, true, "").unwrap();
    let done = e.case(case.id).unwrap();
    assert_eq!((done.status, done.disposition), (CaseStatus::Closed, Some(Disposition::SarRecommended)));
    assert!(matches!(e.add_note(case.id, &analyst, "late"), Err(EngineError::Conflict(_))));
    assert!(e.audit_status().intact);
}

#[test]
fn high_severity_alerts_cannot_be_waved_away() {
    let mut e = seeded();
    let high = e.alerts(Some(AlertStatus::Open), false, 1000).into_iter().find(|a| a.severity == Severity::High).unwrap();
    assert!(matches!(e.dismiss_alert(high.id, &who("dan", Role::Analyst), "looks fine to me, honestly"), Err(EngineError::Forbidden(_))));
    let med = e.alerts(Some(AlertStatus::Open), false, 1000).into_iter().find(|a| a.severity == Severity::Medium).unwrap();
    assert!(e.dismiss_alert(med.id, &who("dan", Role::Analyst), "known customer, documented invoice").is_ok());
    assert!(e.dismiss_alert(med.id, &who("dan", Role::Analyst), "known customer, documented invoice").is_err(), "already dismissed");
}

#[test]
fn cases_cannot_mix_accounts_or_shadow_alerts() {
    let mut e = seeded();
    let open = e.alerts(Some(AlertStatus::Open), false, 1000);
    let a = open.iter().find(|a| a.account == "ACC-1007").unwrap();
    let b = open.iter().find(|a| a.account == "ACC-1033").unwrap();
    assert!(matches!(e.open_case(&[a.id, b.id], &who("dan", Role::Analyst)), Err(EngineError::Invalid(_))));
    assert!(e.open_case(&[], &who("dan", Role::Analyst)).is_err());
    assert!(e.open_case(&[999_999], &who("dan", Role::Analyst)).is_err());
}

#[test]
fn entity_graph_has_rings_and_flags() {
    let e = seeded();
    let g = e.entity_graph("ACC-1020").unwrap();
    assert_eq!(g.focus, "ACC-1020");
    let ring_ids: BTreeSet<_> = g.nodes.iter().filter(|n| n.ring <= 1).map(|n| n.id.as_str()).collect();
    assert!(ring_ids.contains("ACC-1021") && ring_ids.contains("ACC-1023"));
    assert!(g.nodes.iter().find(|n| n.id == "ACC-1020").unwrap().flagged);
    assert!(g.edges.iter().any(|x| x.from == "ACC-1020" && x.to == "ACC-1021"));
    assert!(matches!(e.entity_graph("nope"), Err(EngineError::NotFound(_))));
}

#[test]
fn graph_scan_reports_model_honestly() {
    let mut e = seeded();
    let rep = e.scan_graph().unwrap();
    // Re-scan must not duplicate alerts.
    assert_eq!(rep.new_alerts, 0, "second scan finds nothing new: {rep:?}");
    if rep.gnn_trained {
        assert!(rep.gnn_note.contains("accounts"));
    }
    assert!(e.overview().audit.intact);
}

#[test]
fn state_survives_restart() {
    let dir = std::env::temp_dir().join(format!("reef-test-{}-{}", std::process::id(), 7));
    let _ = std::fs::remove_dir_all(&dir);
    let (n, alerts);
    {
        let mut e = reef_engine::open(&dir).unwrap();
        e.seed_demo(&who("seed", Role::Admin)).unwrap();
        n = e.ledger_len();
        alerts = e.alerts(None, true, 1000).len();
        assert!(n > 500 && alerts > 5);
    }
    let mut e = reef_engine::open(&dir).unwrap();
    assert_eq!(e.ledger_len(), n);
    assert_eq!(e.alerts(None, true, 1000).len(), alerts);
    assert!(e.audit_status().intact, "audit chain must verify after reopen");
    // Rebuilt history still dedupes and still detects.
    let dup = e.recent_txns("ACC-1007", 1)[0].clone();
    assert!(matches!(e.ingest(dup), Err(EngineError::Conflict(_))));
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------------ API

fn cfg() -> ApiConfig {
    ApiConfig { tokens: parse_tokens("tok-analyst-aaaaaaaaaaaaaaaaaaaa=dan:analyst;tok-officer-bbbbbbbbbbbbbbbbbbbbb=bob:officer;tok-admin-cccccccccccccccccccccc=carol:admin").unwrap(), dev: false, ui_dir: None, reads: None, read_only: false, stream: None }
}

fn call(e: &Mutex<Engine>, c: &ApiConfig, method: &str, url: &str, token: Option<&str>, body: &str) -> (u16, serde_json::Value) {
    let auth = token.map(|t| format!("Bearer {t}"));
    let h = Headers { authorization: auth.as_deref(), dev_actor: None, dev_role: None };
    let r = dispatch(e, c, method, url, &h, body.as_bytes());
    (r.status, serde_json::from_slice(&r.body).unwrap_or(serde_json::Value::Null))
}

#[test]
fn api_requires_authentication_and_enforces_roles() {
    let e = Mutex::new(seeded());
    let c = cfg();
    assert_eq!(call(&e, &c, "GET", "/api/overview", None, "").0, 401);
    assert_eq!(call(&e, &c, "GET", "/api/overview", Some("wrong-token-wrong-token-wrong"), "").0, 401);
    assert_eq!(call(&e, &c, "GET", "/api/meta", None, "").0, 200, "meta is public and leaks nothing sensitive");
    let (s, v) = call(&e, &c, "GET", "/api/overview", Some("tok-analyst-aaaaaaaaaaaaaaaaaaaa"), "");
    assert_eq!(s, 200);
    assert!(v["txns"].as_u64().unwrap() > 500);
    let (s, v) = call(&e, &c, "GET", "/api/whoami", Some("tok-officer-bbbbbbbbbbbbbbbbbbbbb"), "");
    assert_eq!((s, v["actor"].as_str(), v["role"].as_str()), (200, Some("bob"), Some("officer")));

    // Analyst cannot write rules; officer can.
    let rule = serde_json::to_string(&rule_for_gov()).unwrap();
    assert_eq!(call(&e, &c, "PUT", "/api/rules", Some("tok-analyst-aaaaaaaaaaaaaaaaaaaa"), &rule).0, 403);
    assert_eq!(call(&e, &c, "PUT", "/api/rules", Some("tok-officer-bbbbbbbbbbbbbbbbbbbbb"), &rule).0, 200);
    // Demo seeding is dev-only.
    assert_eq!(call(&e, &c, "POST", "/api/demo/seed", Some("tok-admin-cccccccccccccccccccccc"), "").0, 403);
    // Errors do not leak internals and malformed JSON is a 400.
    assert_eq!(call(&e, &c, "POST", "/api/screen", Some("tok-analyst-aaaaaaaaaaaaaaaaaaaa"), "{nope").0, 400);
    assert_eq!(call(&e, &c, "GET", "/api/alerts/abc", Some("tok-analyst-aaaaaaaaaaaaaaaaaaaa"), "").0, 400);
    assert_eq!(call(&e, &c, "GET", "/api/alerts/999999", Some("tok-analyst-aaaaaaaaaaaaaaaaaaaa"), "").0, 404);
    assert_eq!(call(&e, &c, "GET", "/api/nope", Some("tok-analyst-aaaaaaaaaaaaaaaaaaaa"), "").0, 404);
}

#[test]
fn api_four_eyes_end_to_end() {
    let e = Mutex::new(seeded());
    let c = cfg();
    let (o, a) = ("tok-officer-bbbbbbbbbbbbbbbbbbbbb", "tok-admin-cccccccccccccccccccccc");
    assert_eq!(call(&e, &c, "PUT", "/api/rules", Some(o), &serde_json::to_string(&rule_for_gov()).unwrap()).0, 200);
    let (s, req) = call(&e, &c, "POST", "/api/rules/big.out/publish", Some(o), "");
    assert_eq!(s, 202);
    let id = req["id"].as_u64().unwrap();
    let url = format!("/api/approvals/{id}/decide");
    assert_eq!(call(&e, &c, "POST", &url, Some(o), r#"{"approve":true}"#).0, 403, "bob requested it");
    assert_eq!(call(&e, &c, "POST", &url, Some(a), r#"{"approve":true}"#).0, 200);
    let (_, list) = call(&e, &c, "GET", "/api/approvals", Some(a), "");
    let row = list.as_array().unwrap().iter().find(|r| r["id"].as_u64() == Some(id)).unwrap();
    assert_eq!(row["status"], "pending", "needs a second distinct approver");
    let (s, v) = call(&e, &c, "GET", "/api/audit/verify", Some(a), "");
    assert_eq!((s, v["intact"].as_bool()), (200, Some(true)));
}

#[test]
fn api_ingest_returns_decisions_and_limits_batches() {
    let e = Mutex::new(reef_engine::in_memory().unwrap());
    let c = cfg();
    let one = r#"{"id":"api1","ts":100,"account":"Z","counterparty":"shop","counterparty_country":"BZ","amount_minor":1234,"currency":"USD","direction":"out","channel":"card"}"#;
    let (s, v) = call(&e, &c, "POST", "/api/txns", Some("tok-analyst-aaaaaaaaaaaaaaaaaaaa"), one);
    assert_eq!(s, 200);
    assert_eq!(v[0]["action"], "allow");
    assert_eq!(call(&e, &c, "POST", "/api/txns", Some("tok-analyst-aaaaaaaaaaaaaaaaaaaa"), one).0, 409);
    let big = vec![one; 1001].join(",");
    assert_eq!(call(&e, &c, "POST", "/api/txns", Some("tok-analyst-aaaaaaaaaaaaaaaaaaaa"), &format!("[{big}]")).0, 400);
}

#[test]
fn dev_headers_only_work_in_dev_mode() {
    let e = Mutex::new(reef_engine::in_memory().unwrap());
    let mut c = cfg();
    let h = Headers { authorization: None, dev_actor: Some("eve"), dev_role: Some("admin") };
    assert_eq!(dispatch(&e, &c, "GET", "/api/whoami", &h, b"").status, 401);
    c.dev = true;
    assert_eq!(dispatch(&e, &c, "GET", "/api/whoami", &h, b"").status, 200);
    let bad = Headers { authorization: None, dev_actor: Some("e v/e"), dev_role: Some("admin") };
    assert_eq!(dispatch(&e, &c, "GET", "/api/whoami", &bad, b"").status, 401);
}

#[test]
fn static_files_cannot_escape_the_ui_dir() {
    let dir = std::env::temp_dir().join(format!("reef-ui-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("index.html"), "<html>app</html>").unwrap();
    std::fs::write(dir.join("app.wasm"), [0u8, 97, 115, 109]).unwrap();
    std::fs::write(dir.parent().unwrap().join("reef-secret.txt"), "secret").unwrap();
    let c = ApiConfig { tokens: vec![], dev: false, ui_dir: Some(dir.clone()), reads: None, read_only: false, stream: None };
    let e = Mutex::new(reef_engine::in_memory().unwrap());
    let h = Headers { authorization: None, dev_actor: None, dev_role: None };
    let get = |p: &str| dispatch(&e, &c, "GET", p, &h, b"");
    assert_eq!(get("/").status, 200);
    assert_eq!(get("/some/spa/route").body, b"<html>app</html>", "SPA fallback");
    assert_eq!(get("/app.wasm").ctype, "application/wasm");
    assert_eq!(get("/../reef-secret.txt").status, 400);
    assert_eq!(get("/%2e%2e/reef-secret.txt").status, 404, "encoded dots are not decoded, so they simply do not exist");
    assert_eq!(dispatch(&e, &c, "POST", "/", &h, b"").status, 405);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn token_config_is_validated() {
    assert!(parse_tokens("short=a:admin").is_err());
    assert!(parse_tokens("tok-aaaaaaaaaaaaaaaaaaaaaaaaaaaa=a:root").is_err());
    assert!(parse_tokens("tok-aaaaaaaaaaaaaaaaaaaaaaaaaaaa=a b:admin").is_err());
    assert!(parse_tokens("").is_err());
    assert_eq!(parse_tokens("tok-aaaaaaaaaaaaaaaaaaaaaaaaaaaa=a:admin;tok-bbbbbbbbbbbbbbbbbbbbbbbbbbbb=b:analyst").unwrap().len(), 2);
}

fn leg(id: &str, ts: i64, from: &str, to: &str, amount: i64) -> Txn {
    Txn { id: id.into(), ts, account: from.into(), counterparty: to.into(), counterparty_country: String::new(), amount_minor: amount * 100, currency: "USD".into(), direction: Direction::Out, channel: Channel::Wire, memo: String::new(), attributes: Default::default() }
}

#[test]
fn closing_a_loop_raises_an_alert_naming_the_earlier_legs_and_override_can_silence_it() {
    for (silenced, expect) in [(false, true), (true, false)] {
        let mut e = reef_engine::in_memory().unwrap();
        for a in ["P", "Q", "R"] {
            e.upsert_customer(Customer { id: a.into(), name: a.into(), country: String::new(), kind: PartyKind::Individual, risk_tier: RiskTier::Low, pep: false, opened_ts: 0, attributes: Default::default() }, "t").unwrap();
        }
        if silenced {
            e.set_list("typology_scores", ["typology.loop_closed=0".to_string()].into_iter().collect(), &who("admin", Role::Admin)).unwrap();
        }
        let day = 86_400;
        e.ingest(leg("1", 10 * day, "P", "Q", 7_000)).unwrap();
        e.ingest(leg("2", 11 * day, "Q", "R", 6_900)).unwrap();
        let d = e.ingest(leg("3", 12 * day, "R", "P", 6_800)).unwrap();
        let a = d.alerts.iter().find(|a| a.rule_id == "typology.loop_closed");
        assert_eq!(a.is_some(), expect, "{d:?}");
        if let Some(a) = a {
            let linked: Vec<_> = a.evidence.iter().filter(|v| v.label == "linked txn").map(|v| v.observed.as_str()).collect();
            assert!(linked.contains(&"1") && linked.contains(&"2"), "{linked:?}");
        }
    }
}

#[test]
fn ledger_rolls_instead_of_refusing_new_payments() {
    let mut e = reef_engine::in_memory().unwrap();
    e.set_ledger_cap(1_000);
    for i in 0..2_500 {
        e.ingest(leg(&format!("t{i}"), i, "A", "B", 10)).unwrap();
    }
    assert!(e.ledger_len() <= 1_000 && e.ledger_retired() > 0, "len={} retired={}", e.ledger_len(), e.ledger_retired());
}

#[test]
fn calibration_endpoint_reports_reviewed_alerts_only() {
    let e = seeded();
    let c = e.calibration();
    assert_eq!(c["reviewed"], 0, "no alert has been reviewed yet");
    assert!(c["threshold_advice"]["note"].as_str().unwrap().contains("too few"));
}

fn publish_rule(e: &mut Engine, r: Rule) {
    let id = r.id.clone();
    let author = who("author", Role::Officer);
    e.save_draft(r, &author).unwrap();
    e.deploy_shadow(&id, &author).unwrap();
    let ap = e.request_publish(&id, &author).unwrap();
    e.decide(ap.id, &who("second", Role::Officer), true, "ok").unwrap();
    e.decide(ap.id, &who("third", Role::Admin), true, "ok").unwrap();
}

fn attr_rule() -> Rule {
    let cmp = |key: &str, c: Cmp, v: Value, source: AttrSource| Expr::Attr { source, key: key.into(), cmp: c, value: v };
    Rule {
        id: "attr.risky_device".into(),
        name: "Risky device on a young customer".into(),
        description: "test".into(),
        author: String::new(),
        version: 0,
        severity: Severity::High,
        score: 70,
        typology: "device".into(),
        mode: RuleMode::Draft,
        expr: Expr::All { of: vec![cmp("device.risk", Cmp::Ge, Value::Num(0.8), AttrSource::Txn), cmp("login_failures", Cmp::Ge, Value::Num(3.0), AttrSource::Txn), cmp("segment", Cmp::Eq, Value::Text("student".into()), AttrSource::Customer)] },
    }
}

#[test]
fn attribute_rules_read_transaction_and_customer_attributes_and_missing_means_no_match() {
    let mut e = reef_engine::in_memory().unwrap();
    let mut c = Customer { id: "U1".into(), name: "U One".into(), country: "BZ".into(), kind: PartyKind::Individual, risk_tier: RiskTier::Low, pep: false, opened_ts: 0, attributes: Default::default() };
    c.attributes.insert("segment".into(), serde_json::json!("Student"));
    e.upsert_customer(c, "t").unwrap();
    publish_rule(&mut e, attr_rule());
    let mk = |id: &str, attrs: serde_json::Value| {
        let mut t = leg(id, 1_000, "U1", "shop", 50);
        t.attributes = serde_json::from_value(attrs).unwrap();
        t
    };
    let hit = e.ingest(mk("a", serde_json::json!({ "device": { "risk": 0.93 }, "login_failures": 5 }))).unwrap();
    assert!(hit.alerts.iter().any(|a| a.rule_id == "attr.risky_device"), "{hit:?}");
    let ev: Vec<_> = hit.alerts[0].evidence.iter().map(|v| v.label.as_str()).collect();
    assert!(ev.contains(&"attribute device.risk") && ev.contains(&"attribute segment"), "{ev:?}");
    for (id, attrs) in [("b", serde_json::json!({ "device": { "risk": 0.2 }, "login_failures": 5 })), ("c", serde_json::json!({ "login_failures": 5 })), ("d", serde_json::json!({ "device": { "risk": "high" }, "login_failures": 5 })), ("e", serde_json::json!({}))] {
        let d = e.ingest(mk(id, attrs)).unwrap();
        assert!(d.alerts.iter().all(|a| a.rule_id != "attr.risky_device"), "{id}: {d:?}");
    }
}

#[test]
fn attributes_are_validated_on_input_and_in_rules() {
    let mut e = reef_engine::in_memory().unwrap();
    let mut t = leg("x", 1_000, "A", "B", 10);
    for bad in [serde_json::json!({ "a b": 1 }), serde_json::json!({ "x.y": 1 }), serde_json::json!({ "k": null }), serde_json::json!({ "k": [1, 2] }), serde_json::json!({ "k": "z".repeat(300) }), serde_json::json!({ "k": { "n": { "deeper": 1 } } })] {
        t.attributes = serde_json::from_value(bad.clone()).unwrap();
        assert!(matches!(e.ingest(t.clone()), Err(EngineError::Invalid(_))), "{bad}");
    }
    t.attributes = (0..33).map(|i| (format!("k{i}"), serde_json::json!(i))).collect();
    assert!(matches!(e.ingest(t.clone()), Err(EngineError::Invalid(_))), "33 keys");
    t.attributes = serde_json::from_value(serde_json::json!({ "device_risk": 0.5, "flags": { "vpn": true }, "provider": "acme" })).unwrap();
    assert!(e.ingest(t).is_ok());
    let mut r = attr_rule();
    r.expr = Expr::Attr { source: AttrSource::Txn, key: "bad key!".into(), cmp: Cmp::Ge, value: Value::Num(1.0) };
    assert!(e.save_draft(r, &who("author", Role::Officer)).is_err());
}

#[test]
fn async_analytics_moves_loops_to_findings_and_is_idempotent() {
    use reef_analytics::worker::{Worker, WorkerConfig};
    let day = 86_400;
    let legs = [leg("1", 10 * day, "P", "Q", 7_000), leg("2", 11 * day, "Q", "R", 6_900), leg("3", 12 * day, "R", "P", 6_800)];
    // Inline engine alerts on the closing payment.
    let mut inline = reef_engine::in_memory().unwrap();
    let inline_hit = legs.iter().cloned().map(|l| inline.ingest(l).unwrap()).any(|d| d.alerts.iter().any(|a| a.rule_id == "typology.loop_closed"));
    assert!(inline_hit);
    // Async engine: nothing inline, the worker's finding creates the alert afterwards.
    let mut e = reef_engine::in_memory().unwrap();
    e.set_async_analytics(true);
    let mut w = Worker::new(WorkerConfig::default());
    let mut findings = vec![];
    for l in legs.iter().cloned() {
        let d = e.ingest(l.clone()).unwrap();
        assert!(d.alerts.iter().all(|a| a.rule_id != "typology.loop_closed"));
        findings.extend(w.on_txn(l));
    }
    assert_eq!(findings.len(), 1);
    assert_eq!(e.apply_findings(&findings).unwrap(), (1, 0));
    assert_eq!(e.apply_findings(&findings).unwrap(), (0, 1), "same finding again is a duplicate");
    assert!(e.alerts(None, false, 100).iter().any(|a| a.rule_id == "typology.loop_closed" && a.account == "R"));
    // Switching the typology off through typology_scores also silences remote findings.
    let mut f2 = findings.clone();
    f2[0].dedupe = "other".into();
    e.set_list("typology_scores", ["typology.loop_closed=0".to_string()].into_iter().collect(), &who("admin", Role::Admin)).unwrap();
    assert_eq!(e.apply_findings(&f2).unwrap(), (0, 1));
}

#[test]
fn findings_topic_batches_track_offsets_and_dead_letter_garbage() {
    use reef_engine::engine::StreamMsg;
    let mut e = reef_engine::in_memory().unwrap();
    e.set_async_analytics(true);
    let mut w = reef_analytics::worker::Worker::new(Default::default());
    let found: Vec<_> = [leg("1", 100, "P", "Q", 7_000), leg("2", 200, "Q", "R", 6_900), leg("3", 300, "R", "P", 6_800)].into_iter().flat_map(|l| w.on_txn(l)).collect();
    let msgs = vec![StreamMsg { offset: 0, value: serde_json::to_vec(&found[0]).unwrap() }, StreamMsg { offset: 1, value: b"not json".to_vec() }];
    let o = e.ingest_findings("reef.findings", 0, &msgs).unwrap();
    assert_eq!((o.ingested, o.rejected, o.next_offset), (1, 1, 2));
    assert_eq!(e.stream_offset("reef.findings", 0), Some(2));
    let again = e.ingest_findings("reef.findings", 0, &msgs[..1]).unwrap();
    assert_eq!((again.ingested, again.duplicates), (0, 1));
}

fn open_one(e: &mut Engine, analyst: &Actor) -> Case {
    let alert = e.alerts(Some(AlertStatus::Open), false, 500).into_iter().find(|a| e.alerts(Some(AlertStatus::Open), false, 500).iter().filter(|b| b.account == a.account).count() >= 1).expect("an open alert");
    e.open_case(&[alert.id], analyst).unwrap()
}

#[test]
fn new_cases_get_a_priority_deadline_and_activity_trail() {
    let mut e = seeded();
    let analyst = who("dana", Role::Analyst);
    let c = open_one(&mut e, &analyst);
    let expected = match c.peak_severity { Severity::High => Priority::High, Severity::Medium => Priority::Medium, Severity::Low => Priority::Low };
    assert_eq!(c.priority, expected);
    assert_eq!(c.due_ts, Some(c.opened_ts + c.priority.sla_secs()));
    assert_eq!(c.assignee, None);
    assert!(c.activity[0].text.contains("Case opened"));
    let started = e.start_investigation(c.id, &analyst).unwrap();
    assert_eq!(started.assignee.as_deref(), Some("dana"), "the person who starts the work owns it");
    assert!(started.activity.iter().any(|n| n.text == "Investigation started.") && started.activity.iter().any(|n| n.text.contains("Assigned to dana")));
}

#[test]
fn assignment_follows_who_may_hand_cases_around() {
    let mut e = seeded();
    let (dana, eli, boss) = (who("dana", Role::Analyst), who("eli", Role::Analyst), who("boss", Role::Officer));
    let c = open_one(&mut e, &dana);
    let id = c.id;
    // An analyst takes an unassigned case, and releases it.
    assert_eq!(e.assign_case(id, &dana, Some("dana".into())).unwrap().assignee.as_deref(), Some("dana"));
    // Another analyst cannot take it from her or give it to a third person...
    assert!(matches!(e.assign_case(id, &eli, Some("eli".into())), Err(EngineError::Forbidden(_))));
    assert!(matches!(e.assign_case(id, &dana, Some("eli".into())), Err(EngineError::Forbidden(_))));
    // ...an officer can.
    assert_eq!(e.assign_case(id, &boss, Some("eli".into())).unwrap().assignee.as_deref(), Some("eli"));
    assert!(matches!(e.assign_case(id, &dana, None), Err(EngineError::Forbidden(_))), "not hers to release any more");
    assert_eq!(e.assign_case(id, &eli, None).unwrap().assignee, None);
    assert!(e.assign_case(id, &boss, Some("x".repeat(65))).is_err());
    assert!(e.case(id).unwrap().activity.iter().filter(|n| n.text.starts_with("Assigned") || n.text.starts_with("Released")).count() >= 3);
}

#[test]
fn only_officers_change_priority_and_deadlines_and_closed_cases_stay_put() {
    let mut e = seeded();
    let (dana, boss) = (who("dana", Role::Analyst), who("boss", Role::Officer));
    let c = open_one(&mut e, &dana);
    assert!(matches!(e.set_case_priority(c.id, &dana, Priority::Critical, None), Err(EngineError::Forbidden(_))));
    let up = e.set_case_priority(c.id, &boss, Priority::Critical, None).unwrap();
    assert_eq!(up.priority, Priority::Critical);
    assert!(up.due_ts.unwrap() - up.activity.last().unwrap().ts == Priority::Critical.sla_secs());
    let custom = e.set_case_priority(c.id, &boss, Priority::Low, Some(30)).unwrap();
    assert_eq!(custom.due_ts.unwrap() - custom.activity.last().unwrap().ts, 30 * 86_400);
    assert!(e.set_case_priority(c.id, &boss, Priority::Low, Some(400)).is_err());
    // A case that waits for closure approval is still editable by the officer until closed; a closed one is not.
    e.start_investigation(c.id, &dana).unwrap();
    let req = e.request_closure(c.id, &dana, Disposition::NoAction, "Reviewed the activity, consistent with profile").unwrap();
    e.decide(req.id, &who("second", Role::Officer), true, "ok").unwrap();
    e.decide(req.id, &who("third", Role::Admin), true, "ok").unwrap();
    assert!(matches!(e.assign_case(c.id, &boss, Some("boss".into())), Err(EngineError::Conflict(_))));
    assert!(matches!(e.set_case_priority(c.id, &boss, Priority::High, None), Err(EngineError::Conflict(_))));
}
