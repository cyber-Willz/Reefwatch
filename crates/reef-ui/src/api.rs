//! Browser HTTP client. On native targets (tests) calls return an error: views are tested with fixtures instead.
use serde::de::DeserializeOwned;
use std::future::Future;
use yew::prelude::*;

#[derive(Clone, PartialEq, Debug)]
pub enum Auth {
    None,
    Token(String),
    /// Honoured by the server only when it runs with `--dev` on a loopback address.
    Dev { actor: String, role: String },
}

#[derive(Clone, PartialEq, Debug)]
pub struct Client {
    pub auth: Auth,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Load<T> {
    Loading,
    Ok(T),
    Err(String),
}

#[cfg(target_arch = "wasm32")]
pub fn spawn(f: impl Future<Output = ()> + 'static) {
    wasm_bindgen_futures::spawn_local(f);
}
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn(f: impl Future<Output = ()> + 'static) {
    drop(f);
}

impl Client {
    #[cfg(target_arch = "wasm32")]
    pub async fn request<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<String>) -> Result<T, String> {
        use gloo_net::http::Request;
        let mut b = match method {
            "GET" => Request::get(path),
            "POST" => Request::post(path),
            "PUT" => Request::put(path),
            _ => return Err("unsupported method".into()),
        };
        match &self.auth {
            Auth::Token(t) => b = b.header("Authorization", &format!("Bearer {t}")),
            Auth::Dev { actor, role } => b = b.header("X-Reef-Actor", actor).header("X-Reef-Role", role),
            Auth::None => {}
        }
        let resp = match body {
            Some(s) => b.header("Content-Type", "application/json").body(s).map_err(|e| e.to_string())?.send().await,
            None => b.send().await,
        }
        .map_err(|e| e.to_string())?;
        if !resp.ok() {
            let msg = resp.json::<serde_json::Value>().await.ok().and_then(|v| v["error"].as_str().map(String::from)).unwrap_or_else(|| format!("request failed (HTTP {})", resp.status()));
            return Err(msg);
        }
        resp.json::<T>().await.map_err(|e| e.to_string())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub async fn request<T: DeserializeOwned>(&self, _method: &str, _path: &str, _body: Option<String>) -> Result<T, String> {
        Err("the API client only runs in the browser".into())
    }
}

#[hook]
pub fn use_fetch<T: DeserializeOwned + 'static>(client: Client, path: String, tick: u32) -> UseStateHandle<Load<T>> {
    let state = use_state(|| Load::<T>::Loading);
    {
        let state = state.clone();
        use_effect_with((path, tick, client), move |(path, _, client)| {
            let (path, client, state) = (path.clone(), client.clone(), state.clone());
            spawn(async move {
                match client.request::<T>("GET", &path, None).await {
                    Ok(v) => state.set(Load::Ok(v)),
                    Err(e) => state.set(Load::Err(e)),
                }
            });
            || ()
        });
    }
    state
}

/// Render a fetch state: a status line while loading or failed, `f` once data has arrived.
pub fn when_loaded<T>(l: &Load<T>, f: impl FnOnce(&T) -> Html) -> Html {
    match l {
        Load::Loading => html! { <p class="muted" role="status">{"Loading…"}</p> },
        Load::Err(e) => html! { <p role="alert" class="sev-high" style="color:var(--sev)">{ format!("Could not load: {e}") }</p> },
        Load::Ok(v) => f(v),
    }
}
