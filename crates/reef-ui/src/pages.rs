//! Screens. Each reads the shared [`AppCtx`], fetches what it shows, and posts actions back through the API.
use crate::api::{spawn, use_fetch, when_loaded, Client, Load};
use crate::views::*;
use reef_types::text::fmt_ts;
use reef_types::*;
use serde::Serialize;
use stylist::yew::{styled_component, use_style};
use web_sys::{HtmlInputElement, HtmlSelectElement, HtmlTextAreaElement};
use yew::prelude::*;

#[derive(Clone, PartialEq)]
pub struct AppCtx {
    pub client: Client,
    pub me: Whoami,
    pub tick: u32,
    pub refresh: Callback<()>,
}

#[derive(Clone, PartialEq)]
pub enum Flash {
    Ok(String),
    Err(String),
}

pub(crate) fn flash_view(f: &UseStateHandle<Option<Flash>>) -> Html {
    match &**f {
        Some(Flash::Ok(m)) => html! { <p role="status" class="sev-low" style="color:var(--sev)">{ m.clone() }</p> },
        Some(Flash::Err(m)) => html! { <p role="alert" class="sev-high" style="color:var(--sev)">{ m.clone() }</p> },
        None => html! {},
    }
}

/// Fire a request, report the outcome in `flash`, and refresh the screen.
pub(crate) fn act(ctx: &AppCtx, method: &'static str, path: String, body: Option<String>, flash: &UseStateHandle<Option<Flash>>, done: &'static str) {
    let (client, refresh, flash) = (ctx.client.clone(), ctx.refresh.clone(), flash.clone());
    spawn(async move {
        match client.request::<serde_json::Value>(method, &path, body).await {
            Ok(_) => flash.set(Some(Flash::Ok(done.into()))),
            Err(e) => flash.set(Some(Flash::Err(e))),
        }
        refresh.emit(());
    });
}

pub(crate) fn json<T: Serialize>(v: &T) -> Option<String> {
    serde_json::to_string(v).ok()
}

pub(crate) fn on_input(s: &UseStateHandle<String>) -> Callback<InputEvent> {
    let s = s.clone();
    Callback::from(move |e: InputEvent| s.set(e.target_unchecked_into::<HtmlInputElement>().value()))
}
pub(crate) fn on_area(s: &UseStateHandle<String>) -> Callback<InputEvent> {
    let s = s.clone();
    Callback::from(move |e: InputEvent| s.set(e.target_unchecked_into::<HtmlTextAreaElement>().value()))
}

#[hook]
pub(crate) fn use_ctx() -> AppCtx {
    use_context::<AppCtx>().expect("AppCtx provided by Shell")
}

// ------------------------------------------------------------------ Tide (overview)

#[styled_component]
pub fn TidePage() -> Html {
    let c = use_ctx();
    let ov = use_fetch::<Overview>(c.client.clone(), "/api/overview".into(), c.tick);
    let flash = use_state(|| None::<Flash>);
    let style = css!(
        r#"
        .stats { display: flex; gap: 22px; flex-wrap: wrap; margin: 6px 0 22px; }
        .cols { display: grid; grid-template-columns: 1fr 1fr; gap: 28px; margin-top: 22px; @media (max-width: 760px) { grid-template-columns: 1fr; } }
        ul { list-style: none; padding: 0; margin: 0; }
        li { display: flex; justify-content: space-between; padding: 6px 0; border-bottom: 1px solid var(--line); }
    "#
    );
    let scan = {
        let (c2, flash) = (c.clone(), flash.clone());
        Callback::from(move |_| act(&c2, "POST", "/api/scan".into(), None, &flash, "Graph scan finished"))
    };
    let can_scan = c.me.role >= Role::Officer;
    html! {
        <section class={style}>
            <h1>{"Tide"}</h1>
            { when_loaded(&ov, |o| html! {
                <>
                    <div class="stats">
                        <Stat value={o.open_alerts.to_string()} label="open alerts" tone={(o.open_alerts > 0).then_some(Severity::High)} />
                        <Stat value={o.open_cases.to_string()} label="cases in progress" />
                        <Stat value={o.pending_approvals.to_string()} label="waiting for a second person" tone={(o.pending_approvals > 0).then_some(Severity::Medium)} />
                        <Stat value={o.live_rules.to_string()} label="live rules" />
                        <Stat value={o.shadow_rules.to_string()} label="rules in shadow" />
                        <Stat value={o.txns.to_string()} label="transactions seen" />
                    </div>
                    <TideChart points={o.tide.clone()} />
                    <div class="cols">
                        <div>
                            <h2>{"Where alerts are piling up"}</h2>
                            if o.top_accounts.is_empty() { <p class="muted">{"No open alerts."}</p> } else {
                                <ul>{ for o.top_accounts.iter().map(|(a, n)| html! { <li><span>{ a.clone() }</span><span class="num">{ format!("{n} open") }</span></li> }) }</ul>
                            }
                        </div>
                        <div>
                            <h2>{"By pattern"}</h2>
                            if o.by_typology.is_empty() { <p class="muted">{"Nothing open."}</p> } else {
                                <ul>{ for o.by_typology.iter().map(|(t, n)| html! { <li><span>{ t.replace('_', " ") }</span><span class="num">{ *n }</span></li> }) }</ul>
                            }
                        </div>
                    </div>
                    <p class="muted" style="margin-top:22px">
                        { if o.audit.intact { format!("Audit chain verified: {} entries, none altered.", o.audit.entries) } else { format!("Audit chain broken at entry {}. Treat records after that point as untrusted.", o.audit.first_bad.unwrap_or(0)) } }
                        { if o.gnn_trained { " Link model trained." } else { " Link model not trained yet." } }
                    </p>
                </>
            }) }
            <div class="row" style="margin-top:12px">
                <button class="quiet" disabled={!can_scan} onclick={scan}>{"Scan relationships"}</button>
                if !can_scan { <span class="muted">{"Officers and admins can run scans."}</span> }
            </div>
            { flash_view(&flash) }
        </section>
    }
}

// ------------------------------------------------------------------ Alerts

#[styled_component]
pub fn AlertsPage() -> Html {
    let c = use_ctx();
    let status = use_state(|| "open".to_string());
    let selected = use_state(|| None::<u64>);
    let reason = use_state(String::new);
    let flash = use_state(|| None::<Flash>);
    let list = use_fetch::<Vec<Alert>>(c.client.clone(), format!("/api/alerts?status={}&limit=300", *status), c.tick);
    let split = use_style!(
        r#"
        display: grid; grid-template-columns: minmax(280px, 400px) 1fr; gap: 28px; align-items: start;
        @media (max-width: 860px) { grid-template-columns: 1fr; }
        .list { border-top: 1px solid var(--line); }
        .detail { background: var(--panel); border: 1px solid var(--line); border-radius: var(--radius); padding: 18px 20px; min-width: 0; }
    "#
    );
    let on_status = {
        let (status, selected) = (status.clone(), selected.clone());
        Callback::from(move |e: Event| {
            status.set(e.target_unchecked_into::<HtmlSelectElement>().value());
            selected.set(None);
        })
    };
    let pick = {
        let selected = selected.clone();
        Callback::from(move |id: u64| selected.set(Some(id)))
    };
    html! {
        <section class={split}>
            <div>
                <h1>{"Alerts"}</h1>
                <label class="muted" for="alert-status">{"Show"}</label>
                <select id="alert-status" onchange={on_status} value={(*status).clone()}>
                    <option value="open" selected={*status == "open"}>{"Open"}</option>
                    <option value="in_case" selected={*status == "in_case"}>{"In a case"}</option>
                    <option value="dismissed" selected={*status == "dismissed"}>{"Dismissed"}</option>
                </select>
                <div class="list" style="margin-top:12px">
                    { when_loaded(&list, |alerts| if alerts.is_empty() { html! { <p class="muted" style="padding:10px 0">{"No alerts in this view."}</p> } } else {
                        html! { <>{ for alerts.iter().map(|a| html! { <AlertRow key={a.id} alert={a.clone()} selected={*selected == Some(a.id)} on_select={pick.clone()} /> }) }</> }
                    }) }
                </div>
            </div>
            <div class="detail" aria-live="polite">
                { match (&*selected, &*list) {
                    (Some(id), Load::Ok(alerts)) => match alerts.iter().find(|a| a.id == *id) {
                        Some(a) => {
                            let same_account: Vec<u64> = alerts.iter().filter(|x| x.account == a.account && x.status == AlertStatus::Open && !x.shadow).map(|x| x.id).collect();
                            let open_case = {
                                let (c2, flash, ids) = (c.clone(), flash.clone(), same_account.clone());
                                Callback::from(move |_| act(&c2, "POST", "/api/cases".into(), json(&serde_json::json!({ "alert_ids": ids })), &flash, "Case opened. Find it under Cases."))
                            };
                            let dismiss = {
                                let (c2, flash, id, reason) = (c.clone(), flash.clone(), a.id, reason.clone());
                                Callback::from(move |_| act(&c2, "POST", format!("/api/alerts/{id}/dismiss"), json(&serde_json::json!({ "reason": &*reason })), &flash, "Alert dismissed"))
                            };
                            let is_open = a.status == AlertStatus::Open;
                            html! {
                                <div class="stack">
                                    <div class="row"><SeverityMark severity={a.severity} /><span class="muted num">{ format!("score {}", a.score) }</span></div>
                                    <h2>{ a.rule_name.clone() }</h2>
                                    <p class="muted">{ format!("Account {} on {} UTC, triggered by transaction {}.", a.account, fmt_ts(a.ts), a.txn_id) }</p>
                                    <EvidenceTable items={a.evidence.clone()} />
                                    if is_open {
                                        <div class="row"><button onclick={open_case}>{ format!("Open a case for {} ({} open)", a.account, same_account.len()) }</button></div>
                                        if a.severity == Severity::High {
                                            <p class="muted">{"High-severity alerts can't be dismissed directly. Open a case so a second person reviews the closure."}</p>
                                        } else {
                                            <div>
                                                <label for="dismiss-reason" class="muted">{"Dismiss with a reason (at least 10 characters)"}</label>
                                                <input id="dismiss-reason" type="text" value={(*reason).clone()} oninput={on_input(&reason)} />
                                                <div style="margin-top:8px"><button class="quiet" disabled={reason.trim().len() < 10} onclick={dismiss}>{"Dismiss alert"}</button></div>
                                            </div>
                                        }
                                    }
                                    { flash_view(&flash) }
                                </div>
                            }
                        }
                        None => html! { <p class="muted">{"That alert is no longer in this view."}</p> },
                    },
                    _ => html! { <p class="muted">{"Choose an alert to see what triggered it."}</p> },
                } }
            </div>
        </section>
    }
}

// ------------------------------------------------------------------ Cases

pub use crate::cases::CasesPage;

// ------------------------------------------------------------------ Rules

#[derive(Properties, PartialEq)]
struct RuleCardProps {
    view: RuleView,
}

#[function_component]
fn RuleCard(p: &RuleCardProps) -> Html {
    let c = use_ctx();
    let v = &p.view;
    let id = v.draft.id.clone();
    let flash = use_state(|| None::<Flash>);
    let editing = use_state(|| false);
    let text = use_state(|| serde_json::to_string_pretty(&v.draft).unwrap_or_default());
    let backtest = use_state(|| None::<Result<BacktestReport, String>>);
    let can_edit = c.me.role >= Role::Officer;
    let post = |path: String, msg: &'static str| {
        let (c2, flash) = (c.clone(), flash.clone());
        Callback::from(move |_| act(&c2, "POST", path.clone(), None, &flash, msg))
    };
    let run_backtest = {
        let (client, backtest, id) = (c.client.clone(), backtest.clone(), id.clone());
        Callback::from(move |_| {
            let (client, backtest, id) = (client.clone(), backtest.clone(), id.clone());
            spawn(async move { backtest.set(Some(client.request::<BacktestReport>("POST", &format!("/api/rules/{id}/backtest"), None).await)) });
        })
    };
    let save = {
        let (c2, flash, text) = (c.clone(), flash.clone(), text.clone());
        Callback::from(move |_| act(&c2, "PUT", "/api/rules".into(), Some((*text).clone()), &flash, "Draft saved. Back-test it before asking for publication."))
    };
    let toggle = {
        let editing = editing.clone();
        Callback::from(move |_| editing.set(!*editing))
    };
    let live = v.active.as_ref().is_some_and(|a| a.mode == RuleMode::Live);
    let status = match &v.active {
        Some(a) => format!("{} v{}", mode_label(a.mode), a.version),
        None => "Draft only".into(),
    };
    html! {
        <article class="stack" style="padding:16px 0;border-bottom:1px solid var(--line)">
            <div class="row" style="justify-content:space-between">
                <h2 style="margin:0">{ v.draft.name.clone() }</h2>
                <span class={classes!("num", sev_class(v.draft.severity))}>{ format!("{}, {}, score {}", status, sev_label(v.draft.severity), v.draft.score) }</span>
            </div>
            if !v.draft.description.is_empty() { <p>{ v.draft.description.clone() }</p> }
            <p class="muted">{ format!("Fires when {}", rule_text(&v.draft.expr)) }</p>
            if let Some(a) = v.pending_approval { <p>{ format!("Waiting for approval #{a} under Governance.") }</p> }
            <div class="row">
                <button class="quiet" onclick={run_backtest}>{"Back-test on history"}</button>
                if can_edit {
                    <button class="quiet" onclick={post(format!("/api/rules/{id}/shadow"), "Running in shadow: it records matches without raising live alerts")}>{"Run in shadow"}</button>
                    <button onclick={post(format!("/api/rules/{id}/publish"), "Publication requested. Two other people must approve.")}>{"Request publication"}</button>
                    if live { <button class="danger" onclick={post(format!("/api/rules/{id}/retire"), "Retirement requested. Two other people must approve.")}>{"Request retirement"}</button> }
                    <button class="quiet" onclick={toggle}>{ if *editing { "Close editor" } else { "Edit definition" } }</button>
                }
            </div>
            { match &*backtest {
                Some(Ok(r)) => html! {
                    <p>{ format!("Replayed {} transactions: {} alerts ({} per 1,000), {} accounts flagged. {}", r.txns_replayed, r.alerts, r.alerts_per_1000, r.accounts_flagged,
                        if r.incremental_accounts.is_empty() { "Every account it flags is already caught by a live rule.".to_string() } else { format!("Not caught by any live rule: {}.", r.incremental_accounts.join(", ")) }) }</p>
                },
                Some(Err(e)) => html! { <p role="alert" class="sev-high" style="color:var(--sev)">{ e.clone() }</p> },
                None => html! {},
            } }
            if *editing {
                <div class="stack">
                    <label class="muted" for={format!("json-{id}")}>{"Rule definition (JSON). The server validates it and lists every problem at once."}</label>
                    <textarea id={format!("json-{id}")} style="min-height:18em;font-family:ui-monospace,Menlo,Consolas,monospace;font-size:13px" value={(*text).clone()} oninput={on_area(&text)} />
                    <div><button onclick={save}>{"Save draft"}</button></div>
                </div>
            }
            { flash_view(&flash) }
        </article>
    }
}

#[function_component]
pub fn RulesPage() -> Html {
    let c = use_ctx();
    let rules = use_fetch::<Vec<RuleView>>(c.client.clone(), "/api/rules".into(), c.tick);
    html! {
        <section>
            <h1>{"Rules"}</h1>
            <p class="muted">{"Changing live detection takes two people besides the author. Back-test first; run in shadow to watch a rule on real traffic before it can raise alerts."}</p>
            { when_loaded(&rules, |rs| html! { <>{ for rs.iter().map(|r| html! { <RuleCard key={r.draft.id.clone()} view={r.clone()} /> }) }</> }) }
        </section>
    }
}

// ------------------------------------------------------------------ Screening

#[function_component]
pub fn ScreeningPage() -> Html {
    let c = use_ctx();
    let name = use_state(String::new);
    let result = use_state(|| None::<Result<Vec<ScreenHit>, String>>);
    let run = {
        let (client, name, result) = (c.client.clone(), name.clone(), result.clone());
        Callback::from(move |e: SubmitEvent| {
            e.prevent_default();
            let (client, name, result) = (client.clone(), (*name).clone(), result.clone());
            spawn(async move { result.set(Some(client.request::<Vec<ScreenHit>>("POST", "/api/screen", json(&serde_json::json!({ "name": name }))).await)) });
        })
    };
    html! {
        <section>
            <h1>{"Screening"}</h1>
            <p class="muted">{"Check a person or company name against the loaded watchlists. Matches tolerate spelling variants, reordered names, initials and aliases."}</p>
            <form onsubmit={run} class="row" style="max-width:560px">
                <label for="screen-name" class="muted">{"Name"}</label>
                <input id="screen-name" type="text" style="flex:1" value={(*name).clone()} oninput={on_input(&name)} />
                <button type="submit" disabled={name.trim().is_empty()}>{"Screen"}</button>
            </form>
            { match &*result {
                Some(Ok(hits)) if hits.is_empty() => html! { <p style="margin-top:16px">{"No watchlist matches above the threshold."}</p> },
                Some(Ok(hits)) => html! {
                    <table style="margin-top:16px">
                        <thead><tr><th>{"Match"}</th><th>{"List"}</th><th>{"Similarity"}</th><th>{"Why it matched"}</th></tr></thead>
                        <tbody>{ for hits.iter().map(|h| html! { <tr><td>{ format!("{} ({})", h.matched, h.country) }</td><td>{ h.list.clone() }</td><td class="num">{ format!("{:.0}%", h.score * 100.0) }</td><td class="muted">{ h.why.clone() }</td></tr> }) }</tbody>
                    </table>
                },
                Some(Err(e)) => html! { <p role="alert" class="sev-high" style="color:var(--sev)">{ e.clone() }</p> },
                None => html! {},
            } }
        </section>
    }
}

// ------------------------------------------------------------------ Governance

#[function_component]
pub fn GovernancePage() -> Html {
    let c = use_ctx();
    let approvals = use_fetch::<Vec<ApprovalView>>(c.client.clone(), "/api/approvals".into(), c.tick);
    let audit = use_fetch::<Vec<AuditRow>>(c.client.clone(), "/api/audit?limit=40".into(), c.tick);
    let status = use_fetch::<AuditStatus>(c.client.clone(), "/api/audit/verify".into(), c.tick);
    let note = use_state(String::new);
    let flash = use_state(|| None::<Flash>);
    let decide = |id: u64, approve: bool| {
        let (c2, flash, note) = (c.clone(), flash.clone(), note.clone());
        Callback::from(move |_| {
            act(&c2, "POST", format!("/api/approvals/{id}/decide"), json(&serde_json::json!({ "approve": approve, "note": &*note })), &flash, if approve { "Approval recorded" } else { "Rejection recorded" });
            note.set(String::new());
        })
    };
    let me = c.me.clone();
    html! {
        <section class="stack">
            <h1>{"Governance"}</h1>
            <p class="muted">{"Publishing or retiring a rule and closing a case need other people's approval. You can't approve your own request."}</p>
            <label class="muted" for="decision-note">{"Note for your decision"}</label>
            <input id="decision-note" type="text" value={(*note).clone()} oninput={on_input(&note)} />
            { flash_view(&flash) }
            { when_loaded(&approvals, |list| if list.is_empty() { html! { <p class="muted">{"Nothing has been submitted for approval."}</p> } } else {
                html! {
                    <table>
                        <thead><tr><th>{"Request"}</th><th>{"From"}</th><th>{"Progress"}</th><th>{"Decision"}</th></tr></thead>
                        <tbody>{ for list.iter().map(|a| {
                            let pending = a.status == "pending";
                            let own = a.requested_by == me.actor;
                            let allowed = pending && !own && me.role >= Role::Officer && !a.approvers.contains(&me.actor);
                            html! { <tr key={a.id}>
                                <td><strong>{ format!("#{} ", a.id) }</strong>{ a.summary.clone() }</td>
                                <td>{ a.requested_by.clone() }</td>
                                <td class="num">{ if pending { format!("{} of {} approvals", a.approvers.len(), a.needed) } else { format!("{} ({})", a.status, a.approvers.join(", ")) } }</td>
                                <td>{ if pending { html! { <div class="row">
                                    <button disabled={!allowed} onclick={decide(a.id, true)}>{"Approve"}</button>
                                    <button class="quiet" disabled={!allowed} onclick={decide(a.id, false)}>{"Reject"}</button>
                                    if own { <span class="muted">{"Your request"}</span> }
                                </div> } } else { html! {} } }</td>
                            </tr> }
                        }) }</tbody>
                    </table>
                }
            }) }
            <h2>{"Audit trail"}</h2>
            { when_loaded(&status, |s| html! { <p>{ if s.intact { format!("Verified: all {} entries are unaltered.", s.entries) } else { format!("Tampering detected at entry {}.", s.first_bad.unwrap_or(0)) } }</p> }) }
            { when_loaded(&audit, |rows| html! {
                <table>
                    <thead><tr><th>{"#"}</th><th>{"When (UTC)"}</th><th>{"Who"}</th><th>{"What"}</th></tr></thead>
                    <tbody>{ for rows.iter().map(|r| html! { <tr key={r.seq}><td class="num">{ r.seq }</td><td class="num">{ fmt_ts(r.ts) }</td><td>{ r.actor.clone() }</td><td><strong>{ r.event.clone() }</strong>{ format!(" {}", r.detail) }</td></tr> }) }</tbody>
                </table>
            }) }
        </section>
    }
}
