//! Renders the real Yew components server-side (no browser needed) and checks the output.
#![cfg(feature = "ssr")]
use reef_types::*;
use reef_ui::api::{Auth, Client};
use reef_ui::pages::{AppCtx, CasesPage, GovernancePage, TidePage};
use reef_ui::views::*;
use stylist::manager::{render_static, StyleManager};
use stylist::yew::ManagerProvider;
use yew::prelude::*;
use yew::LocalServerRenderer;

#[derive(Clone, PartialEq)]
enum Fixture {
    Tide(Vec<TidePoint>),
    Sonar(EntityGraph),
    Evidence(Vec<Evidence>),
    Sev(Severity),
    Row(Alert, bool),
    TidePageLoading,
    GovernanceLoading,
    SignedOut,
    CaseRow(Case, Ts, bool),
    CasesLoading,
}

#[derive(Properties, PartialEq, Clone)]
struct HarnessProps {
    fixture: Fixture,
    manager: StyleManager,
}

#[function_component]
fn Harness(p: &HarnessProps) -> Html {
    let ctx = AppCtx { client: Client { auth: Auth::Dev { actor: "dana".into(), role: "analyst".into() } }, me: Whoami { actor: "dana".into(), role: Role::Analyst }, tick: 0, refresh: Callback::noop() };
    let inner = match &p.fixture {
        Fixture::Tide(pts) => html! { <TideChart points={pts.clone()} /> },
        Fixture::Sonar(g) => html! { <SonarGraph graph={g.clone()} /> },
        Fixture::Evidence(e) => html! { <EvidenceTable items={e.clone()} /> },
        Fixture::Sev(s) => html! { <SeverityMark severity={*s} /> },
        Fixture::Row(a, sel) => html! { <AlertRow alert={a.clone()} selected={*sel} on_select={Callback::noop()} /> },
        Fixture::TidePageLoading => html! { <ContextProvider<AppCtx> context={ctx}><TidePage /></ContextProvider<AppCtx>> },
        Fixture::GovernanceLoading => html! { <ContextProvider<AppCtx> context={ctx}><GovernancePage /></ContextProvider<AppCtx>> },
        Fixture::SignedOut => html! { <reef_ui::App /> },
        Fixture::CaseRow(k, now, sel) => html! { <reef_ui::cases::CaseRow case={k.clone()} now={*now} selected={*sel} on_select={Callback::noop()} /> },
        Fixture::CasesLoading => html! { <ContextProvider<AppCtx> context={ctx}><CasesPage /></ContextProvider<AppCtx>> },
    };
    html! { <ManagerProvider manager={p.manager.clone()}>{ inner }</ManagerProvider> }
}

/// Returns (markup, collected CSS).
async fn render(fixture: Fixture) -> (String, String) {
    let (writer, reader) = render_static();
    let manager = StyleManager::builder().writer(writer).build().unwrap();
    let local = tokio::task::LocalSet::new();
    let html = local.run_until(LocalServerRenderer::<Harness>::with_props(HarnessProps { fixture, manager }).render()).await;
    let mut css = String::new();
    reader.read_style_data().write_static_markup(&mut css).unwrap();
    (html, css)
}

fn count(hay: &str, needle: &str) -> usize {
    hay.matches(needle).count()
}

fn tide(n: usize) -> Vec<TidePoint> {
    (0..n).map(|i| TidePoint { bucket_start: 1_700_000_000 + i as i64 * 3600, txns: 10 + (i as u32 * 7) % 40, alerts: if i % 4 == 0 { 2 } else { 0 }, peak_score: if i % 4 == 0 { (30 + i * 9).min(95) as u8 } else { 0 } }).collect()
}

#[tokio::test(flavor = "current_thread")]
async fn tide_chart_draws_one_sounding_per_alert_bucket_with_accessible_summary() {
    let (html, css) = render(Fixture::Tide(tide(24))).await;
    assert!(html.contains("<svg") && html.contains("role=\"img\""));
    assert_eq!(count(&html, "class=\"sounding"), 6 + 0, "{html}");
    assert!(html.contains("review") && html.contains("hold"), "depth lines are labelled");
    assert!(html.contains("2023-11-14"), "axis shows real dates");
    assert!(html.contains("Alerts sit deeper the higher their risk score"));
    assert!(css.contains("var(--sev)"), "Stylist emitted the scoped component CSS");
}

#[tokio::test(flavor = "current_thread")]
async fn tide_chart_handles_empty_and_single_point() {
    let (html, _) = render(Fixture::Tide(vec![])).await;
    assert!(html.contains("No transactions yet"));
    let (html, _) = render(Fixture::Tide(tide(1))).await;
    assert!(html.contains("<svg"));
    assert!(!html.contains("NaN"), "single bucket must not divide by zero");
}

#[tokio::test(flavor = "current_thread")]
async fn tide_chart_colours_by_score_band() {
    let pts = vec![TidePoint { bucket_start: 0, txns: 5, alerts: 1, peak_score: 20 }, TidePoint { bucket_start: 3600, txns: 5, alerts: 1, peak_score: 55 }, TidePoint { bucket_start: 7200, txns: 5, alerts: 1, peak_score: 90 }];
    let (html, _) = render(Fixture::Tide(pts)).await;
    assert!(html.contains("sounding sev-low") && html.contains("sounding sev-medium") && html.contains("sounding sev-high"));
}

fn graph() -> EntityGraph {
    let node = |id: &str, ring: u8, flagged: bool| GraphNode { id: id.into(), label: format!("Name of {id}"), ring, flagged };
    EntityGraph {
        focus: "ACC-1".into(),
        nodes: vec![node("ACC-1", 0, true), node("ACC-2", 1, false), node("ACC-3", 1, true), node("EXTERNAL-LONG-NAME-HERE", 2, false)],
        edges: vec![GraphEdge { from: "ACC-1".into(), to: "ACC-2".into(), total_minor: 150_000, count: 3 }, GraphEdge { from: "ACC-3".into(), to: "ACC-1".into(), total_minor: 9_900, count: 1 }, GraphEdge { from: "ACC-1".into(), to: "GHOST".into(), total_minor: 1, count: 1 }],
    }
}

#[tokio::test(flavor = "current_thread")]
async fn sonar_graph_places_nodes_flags_and_ignores_dangling_edges() {
    let (html, _) = render(Fixture::Sonar(graph())).await;
    assert_eq!(count(&html, "class=\"node"), 4);
    assert_eq!(count(&html, "node flagged"), 2);
    assert_eq!(count(&html, "class=\"edge\""), 2, "edge to a node outside the graph is dropped, not drawn to nowhere");
    assert!(html.contains("1 hop") && html.contains("2 hops"));
    assert!(html.contains("EXTERNAL-LONG…"), "long ids are truncated for the label");
    assert!(html.contains("1,500.00 in 3 payments"), "edge tooltips carry the amounts");
    assert!(!html.contains("NaN"));
}

#[tokio::test(flavor = "current_thread")]
async fn sonar_graph_with_only_the_focus_node_still_renders() {
    let g = EntityGraph { focus: "A".into(), nodes: vec![GraphNode { id: "A".into(), label: "A".into(), ring: 0, flagged: false }], edges: vec![] };
    let (html, _) = render(Fixture::Sonar(g)).await;
    assert_eq!(count(&html, "class=\"node"), 1);
    assert!(!html.contains("NaN"));
}

#[tokio::test(flavor = "current_thread")]
async fn evidence_table_escapes_untrusted_text() {
    let ev = vec![Evidence { label: "counterparty name".into(), observed: "<script>alert(1)</script>".into(), threshold: "≥ 8000".into() }];
    let (html, _) = render(Fixture::Evidence(ev)).await;
    assert!(!html.contains("<script>"), "alert evidence can contain attacker-controlled names; it must be escaped");
    assert!(html.contains("&lt;script&gt;"));
    assert!(html.contains("Why this fired"));
}

#[tokio::test(flavor = "current_thread")]
async fn severity_is_text_not_just_colour() {
    for (s, word) in [(Severity::Low, "Low"), (Severity::Medium, "Medium"), (Severity::High, "High")] {
        let (html, _) = render(Fixture::Sev(s)).await;
        assert!(html.contains(word), "{html}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn alert_row_marks_the_selected_item() {
    let a = Alert { id: 9, ts: 1_700_000_000, account: "ACC-7".into(), txn_id: "T1".into(), rule_id: "r".into(), rule_name: "Wire to a high-risk jurisdiction".into(), rule_version: 1, severity: Severity::Medium, score: 55, shadow: false, evidence: vec![], status: AlertStatus::Open, case_id: None };
    let (sel, _) = render(Fixture::Row(a.clone(), true)).await;
    let (unsel, _) = render(Fixture::Row(a, false)).await;
    assert!(sel.contains("aria-current=\"true\"") && unsel.contains("aria-current=\"false\""));
    assert!(sel.contains("Wire to a high-risk jurisdiction") && sel.contains("ACC-7, 2023-11-14 22:13"));
}

#[tokio::test(flavor = "current_thread")]
async fn pages_render_a_loading_state_before_data_arrives() {
    let (html, _) = render(Fixture::TidePageLoading).await;
    assert!(html.contains("<h1>Tide</h1>") && html.contains("Loading…"));
    assert!(html.contains("Scan relationships") && html.contains("disabled"), "analysts see the scan button disabled");
    assert!(html.contains("Officers and admins can run scans."));
    let (html, _) = render(Fixture::GovernanceLoading).await;
    assert!(html.contains("can't approve your own request"));
}

#[tokio::test(flavor = "current_thread")]
async fn signed_out_app_shows_sign_in_and_global_theme() {
    let (html, css) = render(Fixture::SignedOut).await;
    assert!(html.contains("Reefwatch") && html.contains("Watch the water"));
    assert!(css.contains("--paper") && css.contains("prefers-color-scheme"), "global theme with dark variant is emitted");
}

fn sample_case(due: Option<Ts>, assignee: Option<&str>, status: CaseStatus) -> Case {
    Case { id: 12, opened_ts: 1_700_000_000, subject: "ACC-7".into(), subject_name: "Ada <b>Quill</b>".into(), alert_ids: vec![1, 2], status, disposition: None, notes: vec![], approval_id: None, report_draft: String::new(), peak_severity: Severity::High, evidence: vec![], assignee: assignee.map(String::from), priority: Priority::Critical, due_ts: due, activity: vec![] }
}

#[tokio::test(flavor = "current_thread")]
async fn case_row_says_priority_deadline_and_owner_in_words() {
    let now = 1_700_100_000;
    let (late, _) = render(Fixture::CaseRow(sample_case(Some(now - 2 * 86_400 - 60), None, CaseStatus::Open), now, false)).await;
    assert!(late.contains("Critical priority") && late.contains("Overdue by 2 d") && late.contains("Unassigned") && late.contains("aria-current=\"false\""), "{late}");
    let (soon, _) = render(Fixture::CaseRow(sample_case(Some(now + 3 * 3600), Some("dana"), CaseStatus::Investigating), now, true)).await;
    assert!(soon.contains("Due in 3 h") && soon.contains("dana") && soon.contains("Investigating") && soon.contains("aria-current=\"true\""), "{soon}");
    assert!(late.contains("&lt;b&gt;Quill&lt;/b&gt;") && !late.contains("<b>Quill"), "customer names are untrusted text and must be escaped");
    let (done, _) = render(Fixture::CaseRow(sample_case(Some(now - 99), None, CaseStatus::Closed), now, false)).await;
    assert!(done.contains("Closed") && !done.contains("Overdue"), "{done}");
}

#[tokio::test(flavor = "current_thread")]
async fn cases_page_shows_filters_and_a_loading_state() {
    let (html, _) = render(Fixture::CasesLoading).await;
    assert!(html.contains("<h1>Cases</h1>") && html.contains("Loading…"), "{html}");
    for want in ["Show", "Priority", "Mine", "Unassigned", "Search cases"] {
        assert!(html.contains(want), "missing {want}: {html}");
    }
}
