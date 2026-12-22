//! App shell: sign-in, navigation, shared context.
use crate::api::{spawn, use_fetch, when_loaded, Auth, Client, Load};
use crate::pages::*;
use crate::theme::GLOBAL_CSS;
use reef_types::*;
use stylist::ast::Sheet;
use stylist::yew::{styled_component, Global};
use web_sys::HtmlInputElement;
use yew::prelude::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Tide,
    Alerts,
    Cases,
    Rules,
    Screening,
    Governance,
}

impl Tab {
    const ALL: [Tab; 6] = [Tab::Tide, Tab::Alerts, Tab::Cases, Tab::Rules, Tab::Screening, Tab::Governance];
    fn label(self) -> &'static str {
        match self {
            Tab::Tide => "Tide",
            Tab::Alerts => "Alerts",
            Tab::Cases => "Cases",
            Tab::Rules => "Rules",
            Tab::Screening => "Screening",
            Tab::Governance => "Governance",
        }
    }
}

#[styled_component]
pub fn App() -> Html {
    let theme = use_memo((), |_| GLOBAL_CSS.parse::<Sheet>().expect("theme CSS parses"));
    let auth = use_state(|| None::<Auth>);
    let on_login = {
        let auth = auth.clone();
        Callback::from(move |a: Auth| auth.set(Some(a)))
    };
    let on_logout = {
        let auth = auth.clone();
        Callback::from(move |_| auth.set(None))
    };
    html! {
        <>
            <Global css={(*theme).clone()} />
            { match &*auth {
                Some(a) => html! { <Shell auth={a.clone()} {on_logout} /> },
                None => html! { <SignIn {on_login} /> },
            } }
        </>
    }
}

#[derive(Properties, PartialEq)]
struct SignInProps {
    on_login: Callback<Auth>,
}

#[styled_component]
fn SignIn(p: &SignInProps) -> Html {
    let style = css!(
        r#"
        max-width: 460px; margin: 12vh auto 0; padding: 0 20px;
        h1 { font-size: 2.6rem; margin-bottom: 0.1em; }
        .tag { color: var(--ink-soft); font-family: var(--serif); font-style: italic; margin-bottom: 28px; }
        .personas button { display: block; width: 100%; text-align: left; margin-bottom: 8px; }
    "#
    );
    let meta = use_fetch::<Meta>(Client { auth: Auth::None }, "/api/meta".into(), 0);
    let token = use_state(String::new);
    let error = use_state(|| None::<String>);
    let try_login = |auth: Auth| {
        let (cb, error) = (p.on_login.clone(), error.clone());
        Callback::from(move |_| {
            let (cb, error, auth) = (cb.clone(), error.clone(), auth.clone());
            spawn(async move {
                let client = Client { auth: auth.clone() };
                match client.request::<Whoami>("GET", "/api/whoami", None).await {
                    Ok(_) => cb.emit(auth),
                    Err(e) => error.set(Some(e)),
                }
            });
        })
    };
    let submit = {
        let (token, error, cb) = (token.clone(), error.clone(), p.on_login.clone());
        Callback::from(move |e: SubmitEvent| {
            e.prevent_default();
            let (auth, error, cb) = (Auth::Token((*token).trim().to_string()), error.clone(), cb.clone());
            spawn(async move {
                match (Client { auth: auth.clone() }).request::<Whoami>("GET", "/api/whoami", None).await {
                    Ok(_) => cb.emit(auth),
                    Err(e) => error.set(Some(e)),
                }
            });
        })
    };
    let oninput = {
        let token = token.clone();
        Callback::from(move |e: InputEvent| token.set(e.target_unchecked_into::<HtmlInputElement>().value()))
    };
    html! {
        <main class={style}>
            <h1>{"Reefwatch"}</h1>
            <p class="tag">{"Watch the water. Catch what moves under it."}</p>
            { when_loaded(&meta, |m| if m.dev { html! {
                <div class="personas">
                    <p>{"Development server. Pick a role to try the system:"}</p>
                    <button onclick={try_login(Auth::Dev { actor: "dana".into(), role: "analyst".into() })}>{"Dana, analyst"}</button>
                    <button onclick={try_login(Auth::Dev { actor: "omar".into(), role: "officer".into() })}>{"Omar, compliance officer"}</button>
                    <button onclick={try_login(Auth::Dev { actor: "ines".into(), role: "admin".into() })}>{"Ines, administrator"}</button>
                </div>
            } } else { html! {
                <form onsubmit={submit}>
                    <label for="token">{"Access token"}</label>
                    <input id="token" type="password" autocomplete="off" value={(*token).clone()} {oninput} />
                    <div style="margin-top:12px"><button type="submit" disabled={token.trim().is_empty()}>{"Sign in"}</button></div>
                </form>
            } }) }
            if let Some(e) = &*error { <p role="alert" class="sev-high" style="color:var(--sev)">{ format!("Could not sign in: {e}") }</p> }
        </main>
    }
}

#[derive(Properties, PartialEq)]
struct ShellProps {
    auth: Auth,
    on_logout: Callback<MouseEvent>,
}

#[styled_component]
fn Shell(p: &ShellProps) -> Html {
    let style = css!(
        r#"
        header { display: flex; align-items: baseline; gap: 28px; flex-wrap: wrap; padding: 14px 28px 0; border-bottom: 1px solid var(--line); }
        .brand { font-family: var(--serif); font-size: 1.45rem; font-weight: 600; margin-right: 8px; }
        nav { display: flex; gap: 4px; flex: 1; flex-wrap: wrap; }
        nav button { background: transparent; color: var(--ink-soft); border: 0; border-bottom: 3px solid transparent; border-radius: 0; padding: 8px 12px; font-weight: 600; }
        nav button[aria-current="page"] { color: var(--ink); border-bottom-color: var(--shallow); }
        .who { color: var(--ink-soft); display: flex; gap: 10px; align-items: center; padding-bottom: 8px; }
        main { padding: 24px 28px 64px; max-width: 1280px; }
        @media (max-width: 600px) { header, main { padding-left: 16px; padding-right: 16px; } }
    "#
    );
    let client = Client { auth: p.auth.clone() };
    let tick = use_state(|| 0u32);
    let tab = use_state(|| Tab::Tide);
    let me = use_fetch::<Whoami>(client.clone(), "/api/whoami".into(), 0);
    let refresh = {
        let tick = tick.clone();
        Callback::from(move |_| tick.set(*tick + 1))
    };
    let body = match &*me {
        Load::Ok(who) => {
            let ctx = AppCtx { client: client.clone(), me: who.clone(), tick: *tick, refresh };
            html! {
                <ContextProvider<AppCtx> context={ctx}>
                    <main>
                        { match *tab {
                            Tab::Tide => html! { <TidePage /> },
                            Tab::Alerts => html! { <AlertsPage /> },
                            Tab::Cases => html! { <CasesPage /> },
                            Tab::Rules => html! { <RulesPage /> },
                            Tab::Screening => html! { <ScreeningPage /> },
                            Tab::Governance => html! { <GovernancePage /> },
                        } }
                    </main>
                </ContextProvider<AppCtx>>
            }
        }
        other => html! { <main>{ when_loaded(other, |_| html! {}) }</main> },
    };
    let who_text = match &*me {
        Load::Ok(w) => format!("{}, {}", w.actor, format!("{:?}", w.role).to_lowercase()),
        _ => String::new(),
    };
    html! {
        <div class={style}>
            <header>
                <span class="brand">{"Reefwatch"}</span>
                <nav aria-label="Sections">
                    { for Tab::ALL.iter().map(|t| {
                        let (tab, t) = (tab.clone(), *t);
                        html! { <button aria-current={(*tab == t).then_some("page")} onclick={Callback::from(move |_| tab.set(t))}>{ t.label() }</button> }
                    }) }
                </nav>
                <div class="who"><span>{ who_text }</span><button class="quiet" onclick={p.on_logout.clone()}>{"Sign out"}</button></div>
            </header>
            { body }
        </div>
    }
}
