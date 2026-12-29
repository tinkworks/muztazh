//! The Cloudflare Worker in front of muztazh. It checks the token of a request before Cloudflare's cache is asked, so
//! that who has none gets nothing from the cache and never reaches the server. `cargo run -p muztazh-edge-build` packs
//! it.

mod list;

use std::cell::RefCell;
use std::rc::Rc;

use js_sys::{Date, Object, Promise, Reflect};
use muztazh_tokens::{ASK_FOR_TOKEN, LIST, MADE, ON_BEHALF, Tokens, asked_with, date};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortSignal, Headers, Request, RequestInit, RequestRedirect, Response, ResponseInit, Url, console};

use crate::list::{List, Next};

/// Milliseconds the server has to give its list of tokens. With the 5 seconds that the cache keeps one, less than the 10
/// that `list` allows.
const WAIT_LIST: u32 = 3_000;
/// The Worker's own token, as a secret of this name.
const SECRET: &str = "EDGE_TOKEN";
/// What is passed on of a request. Nothing else, so that no client can say something in the Worker's name.
const PASSED_ON: [&str; 4] = ["accept", "if-none-match", "if-range", "range"];

thread_local! {
    static TOKENS: RefCell<List> = const { RefCell::new(List::new()) };
}

#[wasm_bindgen]
extern "C" {
    /// Through Cloudflare's cache to the server.
    #[wasm_bindgen(js_name = fetch)]
    fn ask(url: &str, how: &RequestInit) -> Promise;
}

/// Cloudflare calls this for each request.
#[wasm_bindgen]
pub async fn answer(request: Request, env: JsValue) -> Result<Response, JsValue> {
    match check_and_pass_on(&request, &env).await {
        Ok(response) => Ok(response),
        Err(error) => {
            // Only into the log: it may say more than a client should know.
            console::error_1(&error);
            text(502, "muztazh doesn't answer\n")
        }
    }
}

async fn check_and_pass_on(request: &Request, env: &JsValue) -> Result<Response, JsValue> {
    if !matches!(request.method().as_str(), "GET" | "HEAD") {
        let response = text(405, "only GET and HEAD\n")?;
        response.headers().set("allow", "GET, HEAD")?;
        return Ok(response);
    }
    let url = Url::new(&request.url())?;
    let path = url.pathname();
    let secret = Reflect::get(env, &SECRET.into())?.as_string().ok_or("the secret EDGE_TOKEN isn't set")?;
    if path == "/healthz" {
        return pass_on(request, &url, &secret, None).await;
    }
    let Some(sha256) = request.headers().get("authorization")?.as_deref().and_then(asked_with) else {
        return refuse("a token is needed\n");
    };
    let Some(tokens) = tokens(&url, &secret).await else {
        return text(503, "muztazh can't check tokens now\n");
    };
    if let Some(why) = tokens.who(&sha256, today()).refusal() {
        return refuse(&why);
    }
    if !is_file(&path) {
        return text(404, "not found\n");
    }
    pass_on(request, &url, &secret, Some(&sha256)).await
}

/// Every format's files are below a directory, and the server's own pages aren't. The cache may hold the list of
/// tokens, so no client's request may be for that page, in any spelling.
fn is_file(path: &str) -> bool {
    path.trim_matches('/').contains('/')
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a time after 1970, and far below 2^53")]
fn today() -> u64 {
    date::of((Date::now() / 1000.0) as u64)
}

/// The server's list, this instance's copy if it is new enough.
async fn tokens(url: &Url, secret: &str) -> Option<Rc<Tokens>> {
    let old = match TOKENS.with_borrow_mut(|list| list.next(Date::now())) {
        Next::Use(tokens) => return Some(tokens),
        Next::Ask(old) => old,
    };
    match list(url, secret).await {
        Ok((tokens, made)) => {
            let tokens = Rc::new(tokens);
            let good = TOKENS.with_borrow_mut(|list| list.keep(Rc::clone(&tokens), made, Date::now()));
            good.then_some(tokens)
        }
        Err(error) => {
            console::error_2(&"no list of tokens:".into(), &error);
            TOKENS.with_borrow_mut(|list| list.failed(Date::now()));
            old
        }
    }
}

/// The server's list, or Cloudflare's copy of it, and when the server made it.
async fn list(url: &Url, secret: &str) -> Result<(Tokens, f64), JsValue> {
    let how = as_the_worker(secret, &Headers::new()?)?;
    how.set_signal(Some(&AbortSignal::timeout_with_u32(WAIT_LIST)));
    let response: Response = JsFuture::from(ask(&format!("{}{LIST}", url.origin()), &how)).await?.dyn_into()?;
    let text = JsFuture::from(response.text()?).await?.as_string().unwrap_or_default();
    if response.status() != 200 {
        return Err(format!("the server says {}: {text}", response.status()).into());
    }
    let made = response.headers().get(MADE)?.and_then(|seconds| seconds.parse::<f64>().ok());
    let made = made.filter(|seconds| seconds.is_finite()).ok_or("the list doesn't say when it was made")?;
    Ok((Tokens::parse(&text)?, made * 1000.0))
}

async fn pass_on(request: &Request, url: &Url, secret: &str, sha256: Option<&str>) -> Result<Response, JsValue> {
    let headers = Headers::new()?;
    for name in PASSED_ON {
        if let Some(value) = request.headers().get(name)? {
            headers.set(name, &value)?;
        }
    }
    if let Some(sha256) = sha256 {
        headers.set(ON_BEHALF, sha256)?;
    }
    let how = as_the_worker(secret, &headers)?;
    how.set_method(&request.method());
    // Without the query: no format has one, and each other one would be another entry of the cache.
    let address = format!("{}{}", url.origin(), url.pathname());
    let response: Response = JsFuture::from(ask(&address, &how)).await?.dyn_into()?;

    let headers = Headers::new_with_headers(&response.headers())?;
    // The cache behind this Worker may keep it for everyone. One between here and the client knows nothing of tokens.
    if let Some(keep) = headers.get("cache-control")? {
        headers.set("cache-control", &keep.replace("public", "private"))?;
    }
    // The server's word is from when the cache got it.
    if headers.get("cf-cache-status")?.as_deref() == Some("HIT") {
        headers.set("x-cache", "edge")?;
    }
    let new = ResponseInit::new();
    new.set_status(response.status());
    new.set_headers(&headers);
    Response::new_with_opt_readable_stream_and_init(response.body().as_ref(), &new)
}

/// A request with the Worker's own token, that the cache may answer. What it may keep is what the server calls `public`.
fn as_the_worker(secret: &str, headers: &Headers) -> Result<RequestInit, JsValue> {
    headers.set("authorization", &format!("Bearer {secret}"))?;
    let (how, cf) = (RequestInit::new(), Object::new());
    // Without this only some file extensions are kept, and `.crate` isn't one.
    Reflect::set(&cf, &"cacheEverything".into(), &true.into())?;
    Reflect::set(&how, &"cf".into(), &cf)?;
    how.set_headers(headers);
    how.set_redirect(RequestRedirect::Manual);
    Ok(how)
}

fn text(status: u16, text: &str) -> Result<Response, JsValue> {
    let (how, headers) = (ResponseInit::new(), Headers::new()?);
    headers.set("content-type", "text/plain; charset=utf-8")?;
    headers.set("cache-control", "no-store")?;
    how.set_status(status);
    how.set_headers(&headers);
    Response::new_with_opt_str_and_init(Some(text), &how)
}

fn refuse(why: &str) -> Result<Response, JsValue> {
    let response = text(401, why)?;
    for scheme in ASK_FOR_TOKEN {
        response.headers().append("www-authenticate", scheme)?;
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_servers_own_pages_are_no_files() {
        for path in ["/cargo/index/config.json", "/maven/central/a/b"] {
            assert!(is_file(path), "{path}");
        }
        for path in ["/", "", "/tokens", "/%74okens", "/tokens%2f", "/tokens/", "//tokens", "//tokens//", "/healthz"] {
            assert!(!is_file(path), "{path}");
        }
    }
}
