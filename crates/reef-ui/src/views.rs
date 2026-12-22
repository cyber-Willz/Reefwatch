//! Presentational components. They take plain data as props, so they render identically in the browser
//! and under native server-side rendering in the tests.
use reef_types::text::{describe, fmt_ts};
use reef_types::*;
use std::collections::HashMap;
use stylist::yew::styled_component;
use yew::prelude::*;

pub fn sev_class(s: Severity) -> &'static str {
    match s {
        Severity::Low => "sev-low",
        Severity::Medium => "sev-medium",
        Severity::High => "sev-high",
    }
}

pub fn sev_label(s: Severity) -> &'static str {
    match s {
        Severity::Low => "Low",
        Severity::Medium => "Medium",
        Severity::High => "High",
    }
}

fn sev_for_score(score: u8) -> &'static str {
    if score >= 80 {
        "sev-high"
    } else if score >= 40 {
        "sev-medium"
    } else {
        "sev-low"
    }
}

// ------------------------------------------------------------------ severity mark

#[derive(Properties, PartialEq)]
pub struct SevProps {
    pub severity: Severity,
}

/// A colour dot *and* a word: severity never relies on colour alone.
#[styled_component]
pub fn SeverityMark(p: &SevProps) -> Html {
    let style = css!(
        r#"
        display: inline-flex; align-items: center; gap: 6px; font-weight: 600; color: var(--sev);
        &::before { content: ""; width: 10px; height: 10px; border-radius: 50%; background: var(--sev); }
    "#
    );
    html! { <span class={classes!(style, sev_class(p.severity))}>{ sev_label(p.severity) }</span> }
}

// ------------------------------------------------------------------ stat tile

#[derive(Properties, PartialEq)]
pub struct StatProps {
    pub value: AttrValue,
    pub label: AttrValue,
    #[prop_or_default]
    pub tone: Option<Severity>,
}

#[styled_component]
pub fn Stat(p: &StatProps) -> Html {
    let style = css!(
        r#"
        padding: 4px 18px 4px 0;
        .value { font-family: var(--serif); font-size: 2.1rem; line-height: 1.1; font-variant-numeric: tabular-nums; color: var(--sev, var(--ink)); }
        .label { color: var(--ink-soft); font-size: 0.9rem; }
    "#
    );
    let tone = p.tone.map(sev_class).unwrap_or("");
    html! { <div class={classes!(style, tone)}><div class="value">{ p.value.clone() }</div><div class="label">{ p.label.clone() }</div></div> }
}

// ------------------------------------------------------------------ tide chart

#[derive(Properties, PartialEq)]
pub struct TideProps {
    pub points: Vec<TidePoint>,
}

/// Time runs left to right. The upper band is transaction volume (the swell); below it, alerts sink
/// deeper as their score rises, past the depth lines where a payment is reviewed or held.
#[styled_component]
pub fn TideChart(p: &TideProps) -> Html {
    let style = css!(
        r#"
        width: 100%; height: auto; display: block;
        .swell { fill: var(--shallow); opacity: 0.28; stroke: var(--shallow); stroke-width: 1.5; }
        .depth { stroke: var(--line); stroke-width: 1; stroke-dasharray: 3 5; }
        .depth-hold { stroke: var(--sev-high); opacity: 0.7; }
        .depth-review { stroke: var(--sev-med); opacity: 0.8; }
        text { fill: var(--ink-soft); font-size: 11px; font-family: var(--sans); }
        .sounding { fill: var(--sev); fill-opacity: 0.8; stroke: var(--paper); stroke-width: 1.5; }
    "#
    );
    const W: f64 = 760.0;
    const H: f64 = 270.0;
    const PAD_L: f64 = 12.0;
    const PAD_R: f64 = 64.0;
    const SWELL_H: f64 = 64.0;
    const DEPTH_TOP: f64 = 84.0;
    const DEPTH_H: f64 = 160.0;
    let pts = &p.points;
    if pts.is_empty() {
        return html! { <p class="muted">{"No transactions yet. Send some to /api/txns, or start the server with --dev --seed-demo."}</p> };
    }
    let n = pts.len();
    let x_at = |i: usize| if n <= 1 { PAD_L } else { PAD_L + (W - PAD_L - PAD_R) * i as f64 / (n - 1) as f64 };
    let max_tx = pts.iter().map(|t| t.txns).max().unwrap_or(1).max(1) as f64;
    let y_swell = |v: u32| DEPTH_TOP - 14.0 - SWELL_H * v as f64 / max_tx;
    let y_depth = |score: u8| DEPTH_TOP + DEPTH_H * score as f64 / 100.0;
    let mut line = String::new();
    for (i, t) in pts.iter().enumerate() {
        line.push_str(&format!("{}{:.1},{:.1} ", if i == 0 { "M" } else { "L" }, x_at(i), y_swell(t.txns)));
    }
    let area = format!("{line}L{:.1},{:.1} L{:.1},{:.1} Z", x_at(n - 1), DEPTH_TOP - 14.0, x_at(0), DEPTH_TOP - 14.0);
    let soundings = pts.iter().enumerate().filter(|(_, t)| t.alerts > 0).map(|(i, t)| {
        let r = (4.0 + 3.0 * (t.alerts as f64).sqrt()).min(15.0);
        let title = format!("{}: {} alert{}, deepest score {}", fmt_ts(t.bucket_start), t.alerts, if t.alerts == 1 { "" } else { "s" }, t.peak_score);
        html! { <circle class={classes!("sounding", sev_for_score(t.peak_score))} cx={format!("{:.1}", x_at(i))} cy={format!("{:.1}", y_depth(t.peak_score))} r={format!("{r:.1}")}><title>{ title }</title></circle> }
    });
    let (first, last) = (fmt_ts(pts[0].bucket_start), fmt_ts(pts[n - 1].bucket_start));
    let total_alerts: u32 = pts.iter().map(|t| t.alerts).sum();
    let summary = format!("Tide chart: {} time buckets, {} alerts. Alerts sit deeper the higher their risk score.", n, total_alerts);
    html! {
        <svg class={style} viewBox={format!("0 0 {W} {H}")} role="img" aria-label={summary.clone()}>
            <title>{ summary }</title>
            <path class="swell" d={area} />
            <text x={format!("{PAD_L}")} y="14">{"transaction volume"}</text>
            <line class="depth depth-review" x1={format!("{PAD_L}")} x2={format!("{}", W - PAD_R + 6.0)} y1={format!("{:.1}", y_depth(40))} y2={format!("{:.1}", y_depth(40))} />
            <line class="depth depth-hold" x1={format!("{PAD_L}")} x2={format!("{}", W - PAD_R + 6.0)} y1={format!("{:.1}", y_depth(80))} y2={format!("{:.1}", y_depth(80))} />
            <text x={format!("{}", W - PAD_R + 10.0)} y={format!("{:.1}", y_depth(40) + 4.0)}>{"review"}</text>
            <text x={format!("{}", W - PAD_R + 10.0)} y={format!("{:.1}", y_depth(80) + 4.0)}>{"hold"}</text>
            { for soundings }
            <text x={format!("{PAD_L}")} y={format!("{}", H - 6.0)}>{ first }</text>
            <text x={format!("{}", W - PAD_R)} y={format!("{}", H - 6.0)} text-anchor="end">{ last }</text>
        </svg>
    }
}

// ------------------------------------------------------------------ sonar graph

#[derive(Properties, PartialEq)]
pub struct SonarProps {
    pub graph: EntityGraph,
}

/// Counterparties arranged in rings by hops from the subject, like a sonar sweep.
#[styled_component]
pub fn SonarGraph(p: &SonarProps) -> Html {
    let style = css!(
        r#"
        width: 100%; max-width: 560px; height: auto; display: block;
        .ring { fill: none; stroke: var(--line); stroke-dasharray: 2 6; }
        .edge { stroke: var(--ink-soft); opacity: 0.55; fill: none; }
        .node { fill: var(--panel); stroke: var(--shallow); stroke-width: 2; }
        .node.flagged { stroke: var(--sev-high); stroke-width: 3.5; }
        .node.focus { fill: var(--ink); }
        text { fill: var(--ink); font-size: 10.5px; font-family: var(--sans); text-anchor: middle; }
        .hop { fill: var(--ink-soft); }
    "#
    );
    const C: f64 = 280.0;
    let radii = [0.0, 118.0, 232.0];
    let g = &p.graph;
    let mut by_ring: [Vec<&GraphNode>; 3] = [vec![], vec![], vec![]];
    for n in &g.nodes {
        by_ring[(n.ring as usize).min(2)].push(n);
    }
    let mut pos: HashMap<&str, (f64, f64)> = HashMap::new();
    for (r, nodes) in by_ring.iter().enumerate() {
        let k = nodes.len().max(1) as f64;
        for (i, n) in nodes.iter().enumerate() {
            let a = std::f64::consts::TAU * i as f64 / k - std::f64::consts::FRAC_PI_2 + if r == 2 { 0.18 } else { 0.0 };
            pos.insert(&n.id, (C + radii[r] * a.cos(), C + radii[r] * a.sin()));
        }
    }
    let edges = g.edges.iter().filter_map(|e| {
        let (a, b) = (pos.get(e.from.as_str())?, pos.get(e.to.as_str())?);
        let w = 1.0 + (e.count as f64).ln().max(0.0);
        Some(html! { <line class="edge" x1={format!("{:.1}", a.0)} y1={format!("{:.1}", a.1)} x2={format!("{:.1}", b.0)} y2={format!("{:.1}", b.1)} stroke-width={format!("{w:.1}")} marker-end="url(#arrow)"><title>{ format!("{} → {}: {} in {} payment{}", e.from, e.to, fmt_money(e.total_minor), e.count, if e.count == 1 { "" } else { "s" }) }</title></line> })
    });
    let nodes = g.nodes.iter().filter_map(|n| {
        let (x, y) = *pos.get(n.id.as_str())?;
        let focus = n.id == g.focus;
        let label: String = if n.id.chars().count() > 14 { format!("{}…", n.id.chars().take(13).collect::<String>()) } else { n.id.clone() };
        let r = if focus { 13.0 } else { 8.0 };
        Some(html! {
            <g>
                <circle class={classes!("node", n.flagged.then_some("flagged"), focus.then_some("focus"))} cx={format!("{x:.1}")} cy={format!("{y:.1}")} r={format!("{r}")}><title>{ format!("{} ({}){}", n.label, n.id, if n.flagged { ", has open alerts" } else { "" }) }</title></circle>
                <text x={format!("{x:.1}")} y={format!("{:.1}", y + r + 12.0)}>{ label }</text>
            </g>
        })
    });
    let summary = format!("Payment relationships around {}: {} accounts, {} flows. Flagged accounts have a heavy red outline.", g.focus, g.nodes.len(), g.edges.len());
    html! {
        <svg class={style} viewBox="0 0 560 560" role="img" aria-label={summary.clone()}>
            <title>{ summary }</title>
            <defs><marker id="arrow" viewBox="0 0 10 10" refX="16" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M0,0 L10,5 L0,10 z" fill="var(--ink-soft)" /></marker></defs>
            <circle class="ring" cx={format!("{C}")} cy={format!("{C}")} r="118" />
            <circle class="ring" cx={format!("{C}")} cy={format!("{C}")} r="232" />
            <text class="hop" x={format!("{C}")} y={format!("{}", C - 118.0 + 14.0)}>{"1 hop"}</text>
            <text class="hop" x={format!("{C}")} y={format!("{}", C - 232.0 + 14.0)}>{"2 hops"}</text>
            { for edges }
            { for nodes }
        </svg>
    }
}

// ------------------------------------------------------------------ evidence & rule text

#[derive(Properties, PartialEq)]
pub struct EvidenceProps {
    pub items: Vec<Evidence>,
}

#[function_component]
pub fn EvidenceTable(p: &EvidenceProps) -> Html {
    html! {
        <table>
            <caption class="muted" style="text-align:left;padding-bottom:6px">{"Why this fired: what was observed, and the limit it crossed"}</caption>
            <thead><tr><th>{"Signal"}</th><th>{"Observed"}</th><th>{"Limit"}</th></tr></thead>
            <tbody>
                { for p.items.iter().map(|e| html! { <tr><td>{ e.label.clone() }</td><td class="num">{ e.observed.clone() }</td><td class="num muted">{ e.threshold.clone() }</td></tr> }) }
            </tbody>
        </table>
    }
}

pub fn rule_text(e: &Expr) -> String {
    describe(e)
}

pub fn mode_label(m: RuleMode) -> &'static str {
    match m {
        RuleMode::Draft => "Draft",
        RuleMode::Shadow => "Shadow",
        RuleMode::Live => "Live",
        RuleMode::Retired => "Retired",
    }
}

#[derive(Properties, PartialEq)]
pub struct AlertRowProps {
    pub alert: Alert,
    pub selected: bool,
    pub on_select: Callback<u64>,
}

#[styled_component]
pub fn AlertRow(p: &AlertRowProps) -> Html {
    let style = css!(
        r#"
        display: grid; grid-template-columns: 92px 1fr auto; gap: 10px; align-items: baseline; width: 100%; text-align: left;
        background: transparent; color: var(--ink); border: 0; border-bottom: 1px solid var(--line); border-radius: 0; padding: 10px 6px; font-weight: 400;
        &[aria-current="true"] { background: var(--panel); box-shadow: inset 3px 0 0 var(--sev); }
        .what { font-weight: 600; }
        .sub { color: var(--ink-soft); font-size: 0.88rem; }
    "#
    );
    let a = &p.alert;
    let id = a.id;
    let cb = p.on_select.clone();
    html! {
        <button class={classes!(style, sev_class(a.severity))} aria-current={p.selected.to_string()} onclick={Callback::from(move |_| cb.emit(id))}>
            <SeverityMark severity={a.severity} />
            <span><span class="what">{ a.rule_name.clone() }</span><br /><span class="sub">{ format!("{}, {}", a.account, fmt_ts(a.ts)) }</span></span>
            <span class="num">{ a.score }</span>
        </button>
    }
}
