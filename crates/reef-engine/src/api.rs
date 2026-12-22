//! JSON API + static file host for the Yew UI.
//!
//! Auth: bearer tokens mapped to (actor, role). `--dev` additionally trusts `X-Reef-Actor` / `X-Reef-Role`
//! headers, and the binary refuses to start in dev mode on a non-loopback address.
use crate::engine::{Actor, Engine, EngineError};
use crate::util::ct_eq;
use reef_types::*;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const MAX_BODY: usize = 1 << 20;

pub struct ApiConfig {
    pub tokens: Vec<(String, Actor)>,
    pub dev: bool,
    pub ui_dir: Option<PathBuf>,
    /// When set, list/detail GETs are served from this read model (PostgreSQL replicas + Redis) instead of the
    /// engine's memory, without taking the engine lock.
    pub reads: Option<Arc<dyn reef_store::ReadModel>>,
    /// A read-only instance has no engine: everything that is not a read-model query answers 503.
    pub read_only: bool,
    /// Streaming status provider for `/api/stream/status` (set when Kafka is configured).
    pub stream: Option<Arc<dyn Fn() -> serde_json::Value + Send + Sync>>,
}

pub struct Resp {
    pub status: u16,
    pub ctype: &'static str,
    pub body: Vec<u8>,
    /// Extra response headers (downloads).
    pub extra: Vec<(&'static str, String)>,
}

impl Resp {
    fn json<T: serde::Serialize>(status: u16, v: &T) -> Resp {
        Resp { status, ctype: "application/json", body: serde_json::to_vec(v).unwrap_or_else(|_| b"{}".to_vec()), extra: vec![] }
    }
    fn err(status: u16, msg: &str) -> Resp {
        Resp::json(status, &serde_json::json!({ "error": msg }))
    }
}

/// Evidence uploads may be large; every other request body is capped at 1 MiB.
fn body_limit(method: &str, path: &str) -> usize {
    if method == "POST" && path.starts_with("/api/cases/") && path.ends_with("/evidence") {
        crate::engine::MAX_EVIDENCE
    } else {
        MAX_BODY
    }
}

fn reef_engine_evidence_type(t: &str) -> &'static str {
    crate::engine::evidence_type(t).unwrap_or("application/octet-stream")
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_engine(e: EngineError) -> Resp {
    match e {
        EngineError::Invalid(m) => Resp::err(400, &m),
        EngineError::NotFound(m) => Resp::err(404, &m),
        EngineError::Forbidden(m) => Resp::err(403, &m),
        EngineError::Conflict(m) => Resp::err(409, &m),
        EngineError::Internal(m) => {
            eprintln!("reefwatch: internal error: {m}");
            Resp::err(500, "internal error")
        }
    }
}

fn parse_role(s: &str) -> Option<Role> {
    match s {
        "analyst" => Some(Role::Analyst),
        "officer" => Some(Role::Officer),
        "admin" => Some(Role::Admin),
        _ => None,
    }
}

/// Parse `token=actor:role;token2=actor2:role`. Tokens under 24 characters are rejected.
pub fn parse_tokens(spec: &str) -> Result<Vec<(String, Actor)>, String> {
    let mut out = vec![];
    for part in spec.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let (tok, who) = part.split_once('=').ok_or("expected token=actor:role")?;
        let (name, role) = who.split_once(':').ok_or("expected actor:role")?;
        if tok.len() < 24 {
            return Err(format!("token for '{name}' is shorter than 24 characters"));
        }
        let role = parse_role(role).ok_or_else(|| format!("unknown role '{role}' (analyst|officer|admin)"))?;
        if name.is_empty() || name.len() > 40 || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
            return Err(format!("bad actor name '{name}'"));
        }
        out.push((tok.to_string(), Actor { name: name.to_string(), role }));
    }
    if out.is_empty() {
        return Err("no tokens configured".into());
    }
    Ok(out)
}

pub struct Headers<'a> {
    pub authorization: Option<&'a str>,
    pub dev_actor: Option<&'a str>,
    pub dev_role: Option<&'a str>,
}

fn authenticate(cfg: &ApiConfig, h: &Headers) -> Option<Actor> {
    if let Some(a) = h.authorization.and_then(|v| v.strip_prefix("Bearer ")) {
        let mut found = None;
        for (tok, actor) in &cfg.tokens {
            // No early exit: every token is compared so timing does not reveal which one matched.
            if ct_eq(tok.as_bytes(), a.as_bytes()) {
                found = Some(actor.clone());
            }
        }
        if found.is_some() {
            return found;
        }
    }
    if cfg.dev {
        if let (Some(n), Some(r)) = (h.dev_actor, h.dev_role) {
            if let Some(role) = parse_role(r) {
                if !n.is_empty() && n.len() <= 40 && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
                    return Some(Actor { name: n.to_string(), role });
                }
            }
        }
    }
    None
}

fn body<T: DeserializeOwned>(b: &[u8]) -> Result<T, Resp> {
    serde_json::from_slice(b).map_err(|e| Resp::err(400, &format!("bad JSON body: {e}")))
}

fn query_param<'a>(q: &'a str, key: &str) -> Option<&'a str> {
    q.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v)
}

#[derive(Deserialize)]
struct ReasonBody {
    reason: String,
}
#[derive(Deserialize)]
struct TextBody {
    text: String,
}
#[derive(Deserialize)]
struct AssignBody {
    #[serde(default)]
    assignee: Option<String>,
}

#[derive(Deserialize)]
struct PriorityBody {
    priority: Priority,
    #[serde(default)]
    due_in_days: Option<u32>,
}

#[derive(Deserialize)]
struct CaseOpen {
    alert_ids: Vec<u64>,
}
#[derive(Deserialize)]
struct CloseBody {
    disposition: Disposition,
    rationale: String,
}
#[derive(Deserialize)]
struct DecideBody {
    approve: bool,
    #[serde(default)]
    note: String,
}
#[derive(Deserialize)]
struct NameBody {
    name: String,
}
#[derive(Deserialize)]
struct CsvBody {
    csv: String,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    Many(Vec<Txn>),
    One(Box<Txn>),
}

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

/// Route one request. Pure with respect to I/O so it can be tested without sockets.
pub fn dispatch(engine: &Mutex<Engine>, cfg: &ApiConfig, method: &str, url: &str, h: &Headers, payload: &[u8]) -> Resp {
    dispatch_with(Some(engine), cfg, method, url, h, payload)
}

fn store_err(e: reef_store::StoreError) -> Resp {
    eprintln!("reefwatch: read model error: {e}");
    Resp::err(503, "the database is not reachable right now; try again shortly")
}

/// Serve a list/detail GET from the read model. `None` means the route is not a read-model route.
fn serve_reads(rm: &dyn reef_store::ReadModel, segs: &[&str], query: &str) -> Option<Resp> {
    let one = |r: Result<Option<serde_json::Value>, reef_store::StoreError>, what: &str, id: &str| -> Resp {
        match r {
            Ok(Some(v)) => Resp::json(200, &v),
            Ok(None) => Resp::err(404, &format!("no {what} {id}")),
            Err(e) => store_err(e),
        }
    };
    Some(match segs {
        ["alerts"] => {
            let st = match query_param(query, "status") {
                Some("open") => Some(AlertStatus::Open),
                Some("in_case") => Some(AlertStatus::InCase),
                Some("dismissed") => Some(AlertStatus::Dismissed),
                _ => None,
            };
            let limit = query_param(query, "limit").and_then(|v| v.parse().ok()).unwrap_or(200);
            match rm.alerts(st, query_param(query, "shadow") == Some("1"), limit) {
                Ok(v) => Resp::json(200, &v),
                Err(e) => store_err(e),
            }
        }
        ["alerts", a] => {
            let Ok(n) = a.parse::<u64>() else { return Some(Resp::err(400, "bad id")) };
            one(rm.alert(n).map(|o| o.map(|x| serde_json::to_value(x).unwrap_or_default())), "alert", a)
        }
        ["cases"] => match rm.cases() {
            Ok(v) => Resp::json(200, &v),
            Err(e) => store_err(e),
        },
        ["cases", "queue"] => match rm.cases() {
            Ok(cases) => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
                Resp::json(200, &CaseQueue { now, cases })
            }
            Err(e) => store_err(e),
        },
        ["cases", c, "alerts"] => {
            let Ok(n) = c.parse::<u64>() else { return Some(Resp::err(400, "bad id")) };
            match rm.case(n) {
                Ok(Some(case)) => {
                    let mut v: Vec<Alert> = vec![];
                    for id in &case.alert_ids {
                        match rm.alert(*id) {
                            Ok(Some(a)) => v.push(a),
                            Ok(None) => {}
                            Err(e) => return Some(store_err(e)),
                        }
                    }
                    v.sort_by_key(|a| (a.ts, a.id));
                    Resp::json(200, &v)
                }
                Ok(None) => Resp::err(404, &format!("no case {c}")),
                Err(e) => store_err(e),
            }
        }
        ["cases", c] => {
            let Ok(n) = c.parse::<u64>() else { return Some(Resp::err(400, "bad id")) };
            one(rm.case(n).map(|o| o.map(|x| serde_json::to_value(x).unwrap_or_default())), "case", c)
        }
        ["customers"] => match rm.customers() {
            Ok(v) => Resp::json(200, &v),
            Err(e) => store_err(e),
        },
        ["accounts", a, "txns"] => match rm.account_txns(a, 100) {
            Ok(v) => Resp::json(200, &v),
            Err(e) => store_err(e),
        },
        _ => return None,
    })
}

pub fn dispatch_with(engine: Option<&Mutex<Engine>>, cfg: &ApiConfig, method: &str, url: &str, h: &Headers, payload: &[u8]) -> Resp {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    if method == "GET" && path == "/api/meta" {
        return Resp::json(200, &serde_json::json!({ "name": "Reefwatch", "dev": cfg.dev }));
    }
    if !path.starts_with("/api/") {
        return if method == "GET" { static_file(cfg, path) } else { Resp::err(405, "method not allowed") };
    }
    let Some(actor) = authenticate(cfg, h) else { return Resp::err(401, "authentication required") };
    if payload.len() > body_limit(method, path) {
        return Resp::err(413, "body too large");
    }
    let segs: Vec<&str> = path.trim_start_matches("/api/").split('/').collect();
    if method == "GET" && segs.as_slice() == ["store", "status"] {
        if actor.role < Role::Officer {
            return Resp::err(403, "officer role required");
        }
        let mut v = match &cfg.reads {
            Some(r) => r.status(),
            None => serde_json::json!({ "backend": "engine memory (no read model configured)" }),
        };
        v["mode"] = serde_json::json!(if cfg.read_only { "read-only" } else { "writer" });
        if let Some(eng) = engine {
            v["engine_store"] = serde_json::json!(eng.lock().unwrap_or_else(|p| p.into_inner()).store_description());
        }
        return Resp::json(200, &v);
    }
    if method == "GET" && segs.as_slice() == ["stream", "status"] {
        if actor.role < Role::Officer {
            return Resp::err(403, "officer role required");
        }
        return match &cfg.stream {
            Some(f) => Resp::json(200, &f()),
            None => Resp::err(404, "streaming is not configured on this instance"),
        };
    }
    if method == "GET" {
        if let Some(rm) = &cfg.reads {
            if let Some(r) = serve_reads(rm.as_ref(), &segs, query) {
                return r;
            }
        }
    }
    let Some(engine) = engine else {
        return if segs.as_slice() == ["whoami"] { Resp::json(200, &Whoami { actor: actor.name, role: actor.role }) } else { Resp::err(503, "this instance is read-only: send this request to the writer instance") };
    };
    let mut e = engine.lock().unwrap_or_else(|p| p.into_inner());
    let id = |s: &str| s.parse::<u64>().map_err(|_| Resp::err(400, "bad id"));
    match (method, segs.as_slice()) {
        ("GET", ["whoami"]) => Resp::json(200, &Whoami { actor: actor.name, role: actor.role }),
        ("GET", ["overview"]) => Resp::json(200, &e.overview()),
        ("GET", ["alerts"]) => {
            let st = match query_param(query, "status") {
                Some("open") => Some(AlertStatus::Open),
                Some("in_case") => Some(AlertStatus::InCase),
                Some("dismissed") => Some(AlertStatus::Dismissed),
                _ => None,
            };
            let limit = query_param(query, "limit").and_then(|v| v.parse().ok()).unwrap_or(200);
            Resp::json(200, &e.alerts(st, query_param(query, "shadow") == Some("1"), limit))
        }
        ("GET", ["calibration"]) => Resp::json(200, &e.calibration()),
        ("GET", ["alerts", a]) => match e.alert(tri!(id(a))) {
            Ok(v) => Resp::json(200, &v),
            Err(x) => from_engine(x),
        },
        ("POST", ["alerts", a, "dismiss"]) => {
            let b: ReasonBody = tri!(body(payload));
            match e.dismiss_alert(tri!(id(a)), &actor, &b.reason) {
                Ok(v) => Resp::json(200, &v),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["cases", c, "evidence"]) => {
            let (Some(name), Some(ty)) = (query_param(query, "name"), query_param(query, "type")) else { return Resp::err(400, "query parameters name and type are required") };
            match e.add_evidence(tri!(id(c)), &actor, &pct_decode(name), &pct_decode(ty), payload) {
                Ok(v) => Resp::json(201, &v),
                Err(x) => from_engine(x),
            }
        }
        ("GET", ["cases", c, "evidence", n]) => {
            let Ok(idx) = n.parse::<usize>() else { return Resp::err(400, "bad file number") };
            match e.evidence_bytes(tri!(id(c)), idx, &actor) {
                Ok((f, bytes)) => Resp { status: 200, ctype: reef_engine_evidence_type(&f.content_type), body: bytes, extra: vec![("Content-Disposition", format!("attachment; filename=\"{}\"", f.name)), ("X-Evidence-SHA256", f.sha256)] },
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["cases", c, "export"]) => match e.export_case(tri!(id(c)), &actor) {
            Ok(v) => Resp::json(201, &v),
            Err(x) => from_engine(x),
        },
        ("POST", ["audit", "archive"]) => match e.archive_audit(&actor) {
            Ok(v) => Resp::json(201, &v),
            Err(x) => from_engine(x),
        },
        ("GET", ["archive"]) => {
            if actor.role < Role::Officer {
                return Resp::err(403, "officer role required");
            }
            match e.list_archive(query_param(query, "prefix").unwrap_or("")) {
                Ok(v) => Resp::json(200, &v.into_iter().map(|(key, size)| serde_json::json!({ "key": key, "size": size })).collect::<Vec<_>>()),
                Err(x) => from_engine(x),
            }
        }
        ("GET", ["cases"]) => Resp::json(200, &e.cases()),
        ("GET", ["cases", "queue"]) => Resp::json(200, &e.case_queue()),
        ("GET", ["cases", c, "alerts"]) => match e.case_alerts(tri!(id(c))) {
            Ok(v) => Resp::json(200, &v),
            Err(x) => from_engine(x),
        },
        ("GET", ["cases", c]) => match e.case(tri!(id(c))) {
            Ok(v) => Resp::json(200, &v),
            Err(x) => from_engine(x),
        },
        ("POST", ["cases"]) => {
            let b: CaseOpen = tri!(body(payload));
            match e.open_case(&b.alert_ids, &actor) {
                Ok(v) => Resp::json(201, &v),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["cases", c, "note"]) => {
            let b: TextBody = tri!(body(payload));
            match e.add_note(tri!(id(c)), &actor, &b.text) {
                Ok(v) => Resp::json(200, &v),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["cases", c, "assign"]) => {
            let b: AssignBody = tri!(body(payload));
            match e.assign_case(tri!(id(c)), &actor, b.assignee) {
                Ok(v) => Resp::json(200, &v),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["cases", c, "priority"]) => {
            let b: PriorityBody = tri!(body(payload));
            match e.set_case_priority(tri!(id(c)), &actor, b.priority, b.due_in_days) {
                Ok(v) => Resp::json(200, &v),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["cases", c, "investigate"]) => match e.start_investigation(tri!(id(c)), &actor) {
            Ok(v) => Resp::json(200, &v),
            Err(x) => from_engine(x),
        },
        ("POST", ["cases", c, "report"]) => {
            let b: TextBody = tri!(body(payload));
            match e.update_report(tri!(id(c)), &actor, &b.text) {
                Ok(v) => Resp::json(200, &v),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["cases", c, "close"]) => {
            let b: CloseBody = tri!(body(payload));
            match e.request_closure(tri!(id(c)), &actor, b.disposition, &b.rationale) {
                Ok(v) => Resp::json(202, &v),
                Err(x) => from_engine(x),
            }
        }
        ("GET", ["rules"]) => Resp::json(200, &e.rules()),
        ("PUT", ["rules"]) => {
            let r: Rule = tri!(body(payload));
            match e.save_draft(r, &actor) {
                Ok(v) => Resp::json(200, &v),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["rules", r, "backtest"]) => match e.backtest(r) {
            Ok(v) => Resp::json(200, &v),
            Err(x) => from_engine(x),
        },
        ("POST", ["rules", r, "shadow"]) => match e.deploy_shadow(r, &actor) {
            Ok(v) => Resp::json(200, &v),
            Err(x) => from_engine(x),
        },
        ("POST", ["rules", r, "publish"]) => match e.request_publish(r, &actor) {
            Ok(v) => Resp::json(202, &v),
            Err(x) => from_engine(x),
        },
        ("POST", ["rules", r, "retire"]) => match e.request_retire(r, &actor) {
            Ok(v) => Resp::json(202, &v),
            Err(x) => from_engine(x),
        },
        ("GET", ["approvals"]) => Resp::json(200, &e.approvals()),
        ("POST", ["approvals", a, "decide"]) => {
            let b: DecideBody = tri!(body(payload));
            match e.decide(tri!(id(a)), &actor, b.approve, &b.note) {
                Ok(v) => Resp::json(200, &v),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["txns"]) => {
            let items = match tri!(body::<OneOrMany>(payload)) {
                OneOrMany::One(t) => vec![*t],
                OneOrMany::Many(v) => v,
            };
            if items.len() > 1000 {
                return Resp::err(400, "at most 1000 transactions per request");
            }
            let mut out = vec![];
            e.begin_batch();
            let mut failure = None;
            for t in items {
                match e.ingest(t) {
                    Ok(d) => out.push(d),
                    Err(x) => {
                        failure = Some(x);
                        break;
                    }
                }
            }
            // Persist what was applied even when a later item failed, so memory and storage never diverge.
            let flushed = e.end_batch();
            if let Some(x) = failure {
                return from_engine(x);
            }
            if let Err(x) = flushed {
                return from_engine(x);
            }
            Resp::json(200, &out)
        }
        ("GET", ["accounts", a, "graph"]) => match e.entity_graph(a) {
            Ok(v) => Resp::json(200, &v),
            Err(x) => from_engine(x),
        },
        ("GET", ["accounts", a, "txns"]) => Resp::json(200, &e.recent_txns(a, 100)),
        ("GET", ["customers"]) => Resp::json(200, &e.customers()),
        ("POST", ["customers"]) => {
            if actor.role < Role::Admin {
                return Resp::err(403, "admin role required");
            }
            let c: Customer = tri!(body(payload));
            match e.upsert_customer(c, &actor.name) {
                Ok(h) => Resp::json(200, &h),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["screen"]) => {
            let b: NameBody = tri!(body(payload));
            match e.screen(&b.name) {
                Ok(v) => Resp::json(200, &v),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["watchlist"]) => {
            let b: CsvBody = tri!(body(payload));
            match e.load_watchlist(&b.csv, &actor) {
                Ok(n) => Resp::json(200, &serde_json::json!({ "entries": n })),
                Err(x) => from_engine(x),
            }
        }
        ("POST", ["scan"]) => {
            if actor.role < Role::Officer {
                return Resp::err(403, "officer role required");
            }
            match e.scan_graph() {
                Ok(v) => Resp::json(200, &v),
                Err(x) => from_engine(x),
            }
        }
        ("GET", ["audit"]) => Resp::json(200, &e.audit_tail(query_param(query, "limit").and_then(|v| v.parse().ok()).unwrap_or(100))),
        ("GET", ["audit", "verify"]) => Resp::json(200, &e.audit_status()),
        ("POST", ["demo", "seed"]) => {
            if !cfg.dev {
                return Resp::err(403, "demo seeding is only available in --dev mode");
            }
            match e.seed_demo(&actor) {
                Ok(n) => Resp::json(200, &serde_json::json!({ "txns": n })),
                Err(x) => from_engine(x),
            }
        }
        _ => Resp::err(404, "no such endpoint"),
    }
}

fn static_file(cfg: &ApiConfig, path: &str) -> Resp {
    let Some(root) = &cfg.ui_dir else { return Resp::err(404, "no UI directory configured; run with --ui-dir <trunk dist>") };
    let rel = Path::new(path.trim_start_matches('/'));
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Resp::err(400, "bad path");
    }
    let mut full = root.join(rel);
    if rel.as_os_str().is_empty() || full.is_dir() {
        full = root.join("index.html");
    }
    // SPA fallback: unknown extension-less paths serve the app shell.
    if !full.exists() && rel.extension().is_none() {
        full = root.join("index.html");
    }
    let (Ok(canon), Ok(root_canon)) = (full.canonicalize(), root.canonicalize()) else { return Resp::err(404, "not found") };
    if !canon.starts_with(&root_canon) {
        return Resp::err(400, "bad path");
    }
    match std::fs::read(&canon) {
        Ok(bytes) => {
            let ctype = match canon.extension().and_then(|e| e.to_str()).unwrap_or("") {
                "html" => "text/html; charset=utf-8",
                "js" => "text/javascript",
                "wasm" => "application/wasm",
                "css" => "text/css",
                "svg" => "image/svg+xml",
                "png" => "image/png",
                "ico" => "image/x-icon",
                "json" => "application/json",
                _ => "application/octet-stream",
            };
            Resp { status: 200, ctype, body: bytes, extra: vec![] }
        }
        Err(_) => Resp::err(404, "not found"),
    }
}

fn header_of(rq: &tiny_http::Request, name: &'static str) -> Option<String> {
    rq.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name)).map(|h| h.value.as_str().to_string())
}

/// Blocking server. `workers` threads share one listener.
pub fn serve(engine: Option<Arc<Mutex<Engine>>>, cfg: Arc<ApiConfig>, addr: &str, workers: usize) -> Result<(), String> {
    let server = Arc::new(tiny_http::Server::http(addr).map_err(|e| e.to_string())?);
    let guard = Arc::new(crate::guard::Guard::default());
    let mut handles = vec![];
    for _ in 0..workers.max(1) {
        let (server, engine, cfg, guard) = (server.clone(), engine.clone(), cfg.clone(), guard.clone());
        handles.push(std::thread::spawn(move || {
            for mut rq in server.incoming_requests() {
                let method = rq.method().as_str().to_string();
                let url = rq.url().to_string();
                let (auth, da, dr) = (header_of(&rq, "Authorization"), header_of(&rq, "X-Reef-Actor"), header_of(&rq, "X-Reef-Role"));
                let mut buf = Vec::new();
                {
                    use std::io::Read;
                    let path = url.split('?').next().unwrap_or("");
                    let _ = rq.as_reader().take(body_limit(&method, path) as u64 + 1).read_to_end(&mut buf);
                }
                let h = Headers { authorization: auth.as_deref(), dev_actor: da.as_deref(), dev_role: dr.as_deref() };
                let ip = rq.remote_addr().map(|a| a.ip()).unwrap_or(std::net::IpAddr::from([127, 0, 0, 1]));
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                let path = url.split('?').next().unwrap_or("");
                let mut resp = if path.starts_with("/api/") && guard.blocked(ip, now) {
                    let mut r = Resp::err(429, "too many failed sign-ins; wait a minute and try again");
                    r.extra.push(("Retry-After", "60".into()));
                    r
                } else if method == "GET" && path == "/api/security/status" {
                    // Officer and admin only; the role check reuses the normal sign-in path.
                    let who = dispatch_with(engine.as_deref(), &cfg, "GET", "/api/whoami", &h, &[]);
                    match serde_json::from_slice::<Whoami>(&who.body) {
                        Ok(w) if w.role >= Role::Officer => Resp::json(200, &guard.status(now)),
                        Ok(_) => Resp::err(403, "officer role required"),
                        Err(_) => who,
                    }
                } else {
                    dispatch_with(engine.as_deref(), &cfg, &method, &url, &h, &buf)
                };
                if resp.status == 401 && (h.authorization.is_some() || h.dev_actor.is_some()) {
                    guard.failed(ip, now);
                }
                resp.extra.push(("X-Frame-Options", "DENY".into()));
                let mut r = tiny_http::Response::from_data(resp.body).with_status_code(resp.status);
                let add = |r: &mut tiny_http::Response<std::io::Cursor<Vec<u8>>>, k: &str, v: &str| {
                    if let Ok(hd) = tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()) {
                        r.add_header(hd);
                    }
                };
                add(&mut r, "Content-Type", resp.ctype);
                for (k, v) in &resp.extra {
                    add(&mut r, k, v);
                }
                add(&mut r, "X-Content-Type-Options", "nosniff");
                add(&mut r, "Referrer-Policy", "no-referrer");
                add(&mut r, "Cache-Control", "no-store");
                add(&mut r, "Content-Security-Policy", "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'");
                let _ = rq.respond(r);
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}
