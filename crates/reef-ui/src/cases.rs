//! Case console: a work queue (filters, priority, deadlines, owner) and a case view (timeline, linked alerts,
//! assignment, closure workflow). Ordering and deadline logic live in [`crate::case_queue`].
use crate::api::{use_fetch, when_loaded, Load};
use crate::case_queue::*;
use crate::pages::{act, flash_view, json, on_area, on_input, use_ctx, Flash};
use crate::views::*;
use reef_types::text::fmt_ts;
use reef_types::*;
use stylist::yew::use_style;
use web_sys::{HtmlInputElement, HtmlSelectElement};
use yew::prelude::*;

pub fn case_status_label(s: CaseStatus) -> &'static str {
    match s {
        CaseStatus::Open => "Open",
        CaseStatus::Investigating => "Investigating",
        CaseStatus::PendingClosure => "Waiting for approval",
        CaseStatus::Closed => "Closed",
    }
}

fn sla_class(s: Sla) -> &'static str {
    match s {
        Sla::Overdue(_) => "sev-high",
        Sla::DueSoon(_) => "sev-medium",
        _ => "muted",
    }
}

fn priority_key(p: Priority) -> &'static str {
    match p {
        Priority::Low => "low",
        Priority::Medium => "medium",
        Priority::High => "high",
        Priority::Critical => "critical",
    }
}

fn priority_from(k: &str) -> Priority {
    [Priority::Low, Priority::Medium, Priority::High, Priority::Critical].into_iter().find(|p| priority_key(*p) == k).unwrap_or_default()
}

const PRIORITIES: [Priority; 4] = [Priority::Critical, Priority::High, Priority::Medium, Priority::Low];

// ------------------------------------------------------------------ queue

#[derive(Properties, PartialEq)]
pub struct CaseRowProps {
    pub case: Case,
    pub now: Ts,
    pub selected: bool,
    pub on_select: Callback<u64>,
}

#[function_component]
pub fn CaseRow(p: &CaseRowProps) -> Html {
    let k = &p.case;
    let s = sla(k, p.now);
    let id = k.id;
    let on_select = p.on_select.clone();
    html! {
        <button class={classes!("quiet", sev_class(k.peak_severity))} style="display:block;width:100%;text-align:left;border-radius:0;border-width:0 0 1px 0;padding:10px 6px"
            aria-current={p.selected.to_string()} onclick={Callback::from(move |_| on_select.emit(id))}>
            <strong>{ format!("#{} {} ({})", k.id, k.subject_name, k.subject) }</strong><br />
            <span class="muted">{ format!("{} priority · {} · ", k.priority.label(), case_status_label(k.status)) }</span>
            <span class={sla_class(s)}>{ sla_text(s) }</span>
            <span class="muted">{ format!(" · {}", k.assignee.clone().unwrap_or_else(|| "Unassigned".into())) }</span>
        </button>
    }
}

#[derive(Properties, PartialEq)]
struct SummaryProps {
    summary: Summary,
}

#[function_component]
fn QueueSummary(p: &SummaryProps) -> Html {
    let s = p.summary;
    html! {
        <p class="row muted" role="status" style="gap:14px;flex-wrap:wrap">
            <span><strong class="num">{ s.active }</strong>{" active"}</span>
            <span class={if s.overdue > 0 { "sev-high" } else { "" }}><strong class="num">{ s.overdue }</strong>{" overdue"}</span>
            <span><strong class="num">{ s.unassigned }</strong>{" unassigned"}</span>
            <span><strong class="num">{ s.mine }</strong>{" mine"}</span>
            <span><strong class="num">{ s.waiting }</strong>{" waiting for approval"}</span>
        </p>
    }
}

// ------------------------------------------------------------------ case view

#[derive(Properties, PartialEq)]
struct TimelineProps {
    case: Case,
}

#[function_component]
fn CaseTimeline(p: &TimelineProps) -> Html {
    let items = timeline(&p.case);
    html! {
        <ol style="list-style:none;margin:0;padding:0" aria-label="Case timeline">
            { for items.iter().map(|e| html! {
                <li style="padding:6px 0;border-bottom:1px solid var(--line)">
                    <span class="muted num">{ format!("{} UTC · ", fmt_ts(e.ts)) }</span>
                    <strong>{ e.author.clone() }</strong>
                    <span class="muted">{ if e.kind == Kind::Note { " noted: " } else { ": " } }</span>
                    <span>{ e.text.clone() }</span>
                </li>
            }) }
        </ol>
    }
}

#[derive(Properties, PartialEq)]
struct CaseDetailProps {
    case: Case,
    now: Ts,
}

#[function_component]
fn CaseDetail(p: &CaseDetailProps) -> Html {
    let c = use_ctx();
    let case = &p.case;
    let note = use_state(String::new);
    let rationale = use_state(String::new);
    let disposition = use_state(|| "no_action".to_string());
    let report = use_state(|| case.report_draft.clone());
    let new_priority = use_state(|| case.priority);
    let days = use_state(String::new);
    let flash = use_state(|| None::<Flash>);
    {
        let report = report.clone();
        use_effect_with(case.report_draft.clone(), move |r| {
            report.set(r.clone());
            || ()
        });
    }
    let graph = use_fetch::<EntityGraph>(c.client.clone(), format!("/api/accounts/{}/graph", case.subject), c.tick);
    let linked = use_fetch::<Vec<Alert>>(c.client.clone(), format!("/api/cases/{}/alerts", case.id), c.tick);
    let id = case.id;
    let me = c.me.actor.clone();
    let is_officer = c.me.role >= Role::Officer;
    let post = |path: String, body: Option<String>, msg: &'static str| {
        let (c2, flash) = (c.clone(), flash.clone());
        Callback::from(move |_| act(&c2, "POST", path.clone(), body.clone(), &flash, msg))
    };
    let add_note = {
        let (c2, flash, note) = (c.clone(), flash.clone(), note.clone());
        Callback::from(move |_| {
            act(&c2, "POST", format!("/api/cases/{id}/note"), json(&serde_json::json!({ "text": &*note })), &flash, "Note added");
            note.set(String::new());
        })
    };
    let save_report = {
        let (c2, flash, report) = (c.clone(), flash.clone(), report.clone());
        Callback::from(move |_| act(&c2, "POST", format!("/api/cases/{id}/report"), json(&serde_json::json!({ "text": &*report })), &flash, "Draft saved"))
    };
    let request_close = {
        let (c2, flash, d, r) = (c.clone(), flash.clone(), disposition.clone(), rationale.clone());
        Callback::from(move |_| act(&c2, "POST", format!("/api/cases/{id}/close"), json(&serde_json::json!({ "disposition": &*d, "rationale": &*r })), &flash, "Closure requested. A different person has to approve it under Governance."))
    };
    let save_priority = {
        let (c2, flash, pr, days) = (c.clone(), flash.clone(), new_priority.clone(), days.clone());
        Callback::from(move |_| {
            let due = days.trim().parse::<u32>().ok();
            act(&c2, "POST", format!("/api/cases/{id}/priority"), json(&serde_json::json!({ "priority": priority_key(*pr), "due_in_days": due })), &flash, "Priority and deadline updated");
        })
    };
    let on_disp = {
        let d = disposition.clone();
        Callback::from(move |e: Event| d.set(e.target_unchecked_into::<HtmlSelectElement>().value()))
    };
    let on_priority = {
        let pr = new_priority.clone();
        Callback::from(move |e: Event| pr.set(priority_from(&e.target_unchecked_into::<HtmlSelectElement>().value())))
    };
    let editable = matches!(case.status, CaseStatus::Open | CaseStatus::Investigating);
    let open = case.status != CaseStatus::Closed;
    let s = sla(case, p.now);
    let mine = case.assignee.as_deref() == Some(me.as_str());
    html! {
        <div class="stack">
            <div class="row" style="gap:14px;flex-wrap:wrap">
                <SeverityMark severity={case.peak_severity} />
                <span class="muted">{ case_status_label(case.status) }</span>
                <span><strong>{ format!("{} priority", case.priority.label()) }</strong></span>
                <span class={sla_class(s)}>{ sla_text(s) }</span>
            </div>
            <h2>{ format!("#{} {} ({})", case.id, case.subject_name, case.subject) }</h2>
            <p class="muted">{ format!("Opened {} UTC with {} alert{}. Owner: {}.", fmt_ts(case.opened_ts), case.alert_ids.len(), if case.alert_ids.len() == 1 { "" } else { "s" }, case.assignee.clone().unwrap_or_else(|| "nobody yet".into())) }</p>
            if open {
                <div class="row" style="gap:10px;flex-wrap:wrap;align-items:end">
                    if !mine { <button class="quiet" onclick={post(format!("/api/cases/{id}/assign"), json(&serde_json::json!({ "assignee": &me })), "Assigned to you")}>{ if case.assignee.is_some() { "Take over" } else { "Assign to me" } }</button> }
                    if case.assignee.is_some() && (mine || is_officer) { <button class="quiet" onclick={post(format!("/api/cases/{id}/assign"), json(&serde_json::json!({ "assignee": serde_json::Value::Null })), "Case released")}>{"Release"}</button> }
                    if is_officer {
                        <label class="muted" for="case-priority">{"Priority"}</label>
                        <select id="case-priority" onchange={on_priority}>
                            { for PRIORITIES.iter().map(|pr| html! { <option value={priority_key(*pr)} selected={*new_priority == *pr}>{ pr.label() }</option> }) }
                        </select>
                        <label class="muted" for="case-days">{"Days to deadline (blank = standard)"}</label>
                        <input id="case-days" inputmode="numeric" size="4" value={(*days).clone()} oninput={on_input(&days)} />
                        <button class="quiet" onclick={save_priority}>{"Update"}</button>
                    }
                </div>
            }
            { when_loaded(&graph, |g| html! { <SonarGraph graph={g.clone()} /> }) }
            { match case.status {
                CaseStatus::Open => html! { <button onclick={post(format!("/api/cases/{id}/investigate"), None, "Investigation started")}>{"Start investigation"}</button> },
                CaseStatus::PendingClosure => html! { <p>{ format!("Closure is waiting for approval #{}. The person who requested it can't approve it.", case.approval_id.unwrap_or(0)) }</p> },
                CaseStatus::Closed => html! { <p>{ match case.disposition { Some(Disposition::SarRecommended) => "Closed: a suspicious activity report was recommended. File it through your regulator's channel.", _ => "Closed with no action needed." } }</p> },
                CaseStatus::Investigating => html! {
                    <div class="stack">
                        <h3>{"Request closure"}</h3>
                        <select aria-label="Outcome" onchange={on_disp}>
                            <option value="no_action" selected={*disposition == "no_action"}>{"No action needed"}</option>
                            <option value="sar_recommended" selected={*disposition == "sar_recommended"}>{"Recommend a suspicious activity report"}</option>
                        </select>
                        <label class="muted" for="rationale">{"Why (at least 20 characters)"}</label>
                        <textarea id="rationale" value={(*rationale).clone()} oninput={on_area(&rationale)} />
                        <button disabled={rationale.trim().len() < 20} onclick={request_close}>{"Request closure"}</button>
                    </div>
                },
            } }
            <h3>{"Timeline"}</h3>
            <CaseTimeline case={case.clone()} />
            if editable {
                <div class="stack">
                    <label class="muted" for="note">{"Add a note"}</label>
                    <textarea id="note" value={(*note).clone()} oninput={on_area(&note)} />
                    <div><button class="quiet" disabled={note.trim().is_empty()} onclick={add_note}>{"Add note"}</button></div>
                </div>
            }
            <h3>{"Alerts in this case"}</h3>
            { match &*linked {
                Load::Ok(alerts) if alerts.is_empty() => html! { <p class="muted">{"No alerts found."}</p> },
                Load::Ok(alerts) => html! { <>{ for alerts.iter().map(|a| html! {
                    <details key={a.id} style="padding:6px 0;border-bottom:1px solid var(--line)">
                        <summary><SeverityMark severity={a.severity} />{ format!(" {} · score {} · transaction {} · {} UTC", a.rule_name, a.score, a.txn_id, fmt_ts(a.ts)) }</summary>
                        <EvidenceTable items={a.evidence.clone()} />
                    </details>
                }) }</> },
                _ => when_loaded(&linked, |_| html! {}),
            } }
            <h3>{"Report draft"}</h3>
            <p class="muted">{"Reefwatch drafts this from the evidence. A person edits it and files it; nothing is sent anywhere automatically."}</p>
            <textarea aria-label="Report draft" style="min-height:16em" disabled={!editable} value={(*report).clone()} oninput={on_area(&report)} />
            if editable { <div><button class="quiet" onclick={save_report}>{"Save draft"}</button></div> }
            { flash_view(&flash) }
        </div>
    }
}

// ------------------------------------------------------------------ page

#[function_component]
pub fn CasesPage() -> Html {
    let c = use_ctx();
    let queue = use_fetch::<CaseQueue>(c.client.clone(), "/api/cases/queue".into(), c.tick);
    let selected = use_state(|| None::<u64>);
    let filter = use_state(Filter::default);
    let split = use_style!(
        r#"
        display: grid; grid-template-columns: minmax(300px, 440px) 1fr; gap: 28px; align-items: start;
        @media (max-width: 860px) { grid-template-columns: 1fr; }
        .list { border-top: 1px solid var(--line); }
        .detail { background: var(--panel); border: 1px solid var(--line); border-radius: var(--radius); padding: 18px 20px; min-width: 0; }
        .filters { display: flex; flex-wrap: wrap; gap: 8px 12px; align-items: center; margin: 8px 0 12px; }
    "#
    );
    let on_status = {
        let f = filter.clone();
        Callback::from(move |e: Event| f.set(Filter { status: StatusFilter::from_key(&e.target_unchecked_into::<HtmlSelectElement>().value()), ..(*f).clone() }))
    };
    let on_prio = {
        let f = filter.clone();
        Callback::from(move |e: Event| {
            let v = e.target_unchecked_into::<HtmlSelectElement>().value();
            f.set(Filter { priority: if v == "any" { None } else { Some(priority_from(&v)) }, ..(*f).clone() })
        })
    };
    let on_mine = {
        let f = filter.clone();
        Callback::from(move |e: Event| f.set(Filter { mine: e.target_unchecked_into::<HtmlInputElement>().checked(), ..(*f).clone() }))
    };
    let on_unassigned = {
        let f = filter.clone();
        Callback::from(move |e: Event| f.set(Filter { unassigned: e.target_unchecked_into::<HtmlInputElement>().checked(), ..(*f).clone() }))
    };
    let on_text = {
        let f = filter.clone();
        Callback::from(move |e: InputEvent| f.set(Filter { text: e.target_unchecked_into::<HtmlInputElement>().value(), ..(*f).clone() }))
    };
    let me = c.me.actor.clone();
    let pick = {
        let sel = selected.clone();
        Callback::from(move |id| sel.set(Some(id)))
    };
    html! {
        <section class={split}>
            <div>
                <h1>{"Cases"}</h1>
                { when_loaded(&queue, |q| html! { <QueueSummary summary={summary(&q.cases, &me, q.now)} /> }) }
                <div class="filters" role="search">
                    <label class="muted" for="cf-status">{"Show"}</label>
                    <select id="cf-status" onchange={on_status}>
                        { for StatusFilter::ALL.iter().map(|s| html! { <option value={s.key()} selected={filter.status == *s}>{ s.label() }</option> }) }
                    </select>
                    <label class="muted" for="cf-prio">{"Priority"}</label>
                    <select id="cf-prio" onchange={on_prio}>
                        <option value="any" selected={filter.priority.is_none()}>{"Any"}</option>
                        { for PRIORITIES.iter().map(|pr| html! { <option value={priority_key(*pr)} selected={filter.priority == Some(*pr)}>{ pr.label() }</option> }) }
                    </select>
                    <label><input type="checkbox" checked={filter.mine} onchange={on_mine} />{" Mine"}</label>
                    <label><input type="checkbox" checked={filter.unassigned} onchange={on_unassigned} />{" Unassigned"}</label>
                    <input type="search" aria-label="Search cases" placeholder="Search name, account, #, owner" value={filter.text.clone()} oninput={on_text} />
                </div>
                <div class="list">
                    { when_loaded(&queue, |q| {
                        let shown = visible(&q.cases, &filter, &c.me.actor, q.now);
                        if q.cases.is_empty() { html! { <p class="muted" style="padding:10px 0">{"No cases yet. Open one from an alert."}</p> } }
                        else if shown.is_empty() { html! { <p class="muted" style="padding:10px 0">{"No cases match these filters."}</p> } }
                        else { html! { <>{ for shown.iter().map(|k| html! { <CaseRow key={k.id} case={k.clone()} now={q.now} selected={*selected == Some(k.id)} on_select={pick.clone()} /> }) }</> } }
                    }) }
                </div>
            </div>
            <div class="detail">
                { match (&*selected, &*queue) {
                    (Some(id), Load::Ok(q)) => match q.cases.iter().find(|k| k.id == *id) {
                        Some(k) => html! { <CaseDetail key={k.id} case={k.clone()} now={q.now} /> },
                        None => html! { <p class="muted">{"Case not found."}</p> },
                    },
                    _ => html! { <p class="muted">{"Choose a case to work on it."}</p> },
                } }
            </div>
        </section>
    }
}
