//! muztazh as a Cloudflare Worker, with its files in R2.
//!
//! `answer` checks the token, and passes on to `packages`, which has Cloudflare's cache in front of it: who has no token
//! gets nothing from the cache either. `packages` answers from R2, and asks a Durable Object (`one`) to fetch what isn't
//! there. `cargo run -p muztazh-worker-build` packs it.

mod answer;
mod cargo;
mod cloudflare;
mod fail;
mod list;
mod maven;
mod one;
mod upstream;

use std::cell::RefCell;
use std::rc::Rc;

use muztazh_tokens::{ASK_FOR_TOKEN, Tokens, Who, asked_with, date};
use wasm_bindgen::prelude::*;
use web_sys::{Headers, Request, RequestInit, Response, ResponseInit, Url, console};

use crate::answer::{SECONDS, X_CACHE, has_it, kept, text};
use crate::cargo::Asked;
use crate::cloudflare::{Context, Env, now, within};
use crate::fail::{Fail, said};
use crate::list::{List, Next};
use crate::one::{file_key, key};

/// Where R2 has the list of tokens, as `muztazh token` writes it. No path that a client asks for is under this name.
const LIST: &str = "tokens";
/// Milliseconds R2 has to give it.
const WAIT_LIST: u32 = 3_000;
/// Of what changes. Without the last word Cloudflare's cache would go on with an old answer for as long as `packages` has
/// none, and nobody would see that it is old.
fn for_now(seconds: &str) -> String {
    format!("public, max-age={seconds}, must-revalidate")
}

/// Of a file that never changes.
const FOR_EVER: &str = "public, max-age=31536000, immutable";

/// What Cloudflare's cache calls an answer that it had.
const FROM_CACHE: [&str; 4] = ["HIT", "REVALIDATED", "STALE", "UPDATING"];

thread_local! {
    static TOKENS: RefCell<List> = const { RefCell::new(List::new()) };
}

/// Cloudflare calls this for each request.
#[wasm_bindgen]
pub async fn answer(request: Request, env: JsValue, context: JsValue) -> Result<Response, JsValue> {
    let (env, context): (Env, Context) = (env.unchecked_into(), context.unchecked_into());
    or_say(check_and_pass_on(&request, &env, &context).await)
}

/// The entry point behind Cloudflare's cache. Only `answer` calls it, with a path that names something.
#[wasm_bindgen]
pub async fn packages(request: Request, env: JsValue) -> Result<Response, JsValue> {
    or_say(package(&request, &env.unchecked_into()).await)
}

fn or_say(response: Result<Response, Fail>) -> Result<Response, JsValue> {
    response.or_else(|fail| match fail {
        // Only into the log: it may say more than a client should know.
        Fail::Internal(why) => {
            console::error_1(&why.into());
            text(500, "internal\n")
        }
        fail => text(fail.status(), &format!("{fail}\n")),
    })
}

async fn check_and_pass_on(request: &Request, env: &Env, context: &Context) -> Result<Response, Fail> {
    if !matches!(request.method().as_str(), "GET" | "HEAD") {
        let response = text(405, "only GET and HEAD\n")?;
        response.headers().set("allow", "GET, HEAD")?;
        return Ok(response);
    }
    let url = Url::new(&request.url())?;
    let path = url.pathname();
    if path == "/healthz" {
        return Ok(text(200, "ok\n")?);
    }
    let Some(sha256) = request.headers().get("authorization")?.as_deref().and_then(asked_with) else {
        return refuse("a token is needed\n");
    };
    let Some(tokens) = tokens(env).await else {
        return Ok(text(503, "muztazh can't check tokens now\n")?);
    };
    let who = tokens.who(&sha256, today());
    if let Some(why) = who.refusal() {
        return refuse(&why);
    }
    let response = if path == "/cargo/index/config.json" {
        let response = text(200, &cargo::config(&url.origin()))?;
        response.headers().set("content-type", "application/json")?;
        response.headers().set("cache-control", "private, max-age=300")?;
        response
    } else if let Some(asked) = Asked::read(&path) {
        // Said here, so that the log has this one too.
        or_say(pass_on(request, context, &asked).await)?
    } else {
        text(404, "not found\n")?
    };
    if let Who::Client(name) = who {
        let cache = response.headers().get(X_CACHE)?;
        // The path as Debug: a client must not write lines of its own into the log.
        let line = format!("{} {path:?} {} {} {name}", request.method(), response.status(), cache.as_deref().unwrap_or("-"));
        console::log_1(&line.into());
    }
    Ok(response)
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a time after 1970, and far below 2^53")]
fn today() -> u64 {
    date::of((now() / 1000.0) as u64)
}

/// The list in R2, or this instance's copy if it is new enough.
async fn tokens(env: &Env) -> Option<Rc<Tokens>> {
    let at = now();
    let old = match TOKENS.with_borrow_mut(|list| list.next(at)) {
        Next::Use(tokens) => return Some(tokens),
        Next::Ask(old) => old,
    };
    match within(WAIT_LIST, list(env)).await {
        Ok(Some(Ok(tokens))) => {
            let tokens = Rc::new(tokens);
            TOKENS.with_borrow_mut(|list| list.keep(Rc::clone(&tokens), at));
            Some(tokens)
        }
        failed => {
            let why = match failed {
                Ok(Some(Err(fail))) => fail.to_string(),
                Err(error) => said(&error),
                Ok(_) => format!("no answer in {} s", WAIT_LIST / 1000),
            };
            console::error_1(&format!("no list of tokens: {why}").into());
            TOKENS.with_borrow_mut(|list| list.failed(now()));
            old
        }
    }
}

async fn list(env: &Env) -> Result<Tokens, Fail> {
    // One that is gone isn't an empty one: nobody meant to withdraw them all.
    let kept = env.files().get(LIST).await?.ok_or_else(|| Fail::Internal(format!("R2 has no {LIST}")))?;
    let text = kept.text().await?.as_string().unwrap_or_default();
    Tokens::parse(&text).map_err(Fail::Internal)
}

/// Asks the cache, and `packages` for what isn't in it. Without the token, which would keep the answer out of the cache,
/// and with the one path that names a file, because each other one would be another entry. An `If-None-Match` is answered
/// here: `packages` always says what there is, and only that is for the cache.
async fn pass_on(request: &Request, context: &Context, asked: &Asked) -> Result<Response, Fail> {
    let (how, headers) = (RequestInit::new(), Headers::new()?);
    for name in ["if-range", "range"] {
        if let Some(value) = request.headers().get(name)? {
            headers.set(name, &value)?;
        }
    }
    how.set_method(&request.method());
    how.set_headers(&headers);
    let response = context.exports().packages().fetch(&format!("https://packages{}", asked.path()), &how).await?;

    let headers = Headers::new_with_headers(&response.headers())?;
    // The cache behind the check of the token may keep it for everyone. One between here and the client knows nothing of
    // tokens.
    if let Some(keep) = headers.get("cache-control")? {
        headers.set("cache-control", &keep.replace("public", "private"))?;
    }
    // The word in it is from when the cache got it.
    if headers.get("cf-cache-status")?.is_some_and(|status| FROM_CACHE.contains(&status.as_str())) {
        headers.set(X_CACHE, "edge")?;
    }
    let new = ResponseInit::new();
    if has_it(request, &response)? {
        for name in ["content-length", "content-range", "content-type"] {
            headers.delete(name)?;
        }
        new.set_status(304);
        new.set_headers(&headers);
        return Ok(Response::new_with_opt_str_and_init(None, &new)?);
    }
    new.set_status(response.status());
    new.set_headers(&headers);
    Ok(Response::new_with_opt_readable_stream_and_init(response.body().as_ref(), &new)?)
}

async fn package(request: &Request, env: &Env) -> Result<Response, Fail> {
    match Asked::read(&Url::new(&request.url())?.pathname()).ok_or(Fail::Missing)? {
        asked @ Asked::Index(_) => index(request, env, &asked).await,
        asked @ Asked::File { .. } => file(request, env, &asked, FOR_EVER).await,
        Asked::Version { name, version } => {
            // A version can be deleted and published again with another file, so the answer is as good as the index.
            let keep = for_now("300");
            let sha256 = checksum(env, &name, &version, "").await?;
            let asked = Asked::File { name: name.clone(), version: version.clone(), sha256: sha256.clone() };
            let got = file(request, env, &asked, &keep).await;
            if !matches!(got, Err(Fail::Upstream(_))) {
                return got;
            }
            // Then the index here is older than the file.
            let newer = checksum(env, &name, &version, "?now").await?;
            if newer == sha256 {
                return got;
            }
            file(request, env, &Asked::File { name, version, sha256: newer }, &keep).await
        }
    }
}

/// Has a Durable Object see to it that something is in R2. Returns where that got it, and for how many seconds it is good.
async fn see_to(env: &Env, asked: &Asked, query: &str) -> Result<(String, String), Fail> {
    let said = env.ask_one(&asked.path(), query).await?;
    let header = |name: &str| said.headers().get(name).map(Option::unwrap_or_default);
    if said.status() == 204 {
        return Ok((header(X_CACHE)?, header(SECONDS)?));
    }
    let text = wasm_bindgen_futures::JsFuture::from(said.text()?).await?.as_string().unwrap_or_default();
    let why = text.trim_end().split_once(": ").map_or("", |(_, why)| why).to_owned();
    Err(match said.status() {
        404 => Fail::Missing,
        502 => Fail::Upstream(why),
        _ => Fail::Internal(why),
    })
}

async fn index(request: &Request, env: &Env, asked: &Asked) -> Result<Response, Fail> {
    let Asked::Index(name) = asked else { return Err(Fail::Missing) };
    // The second time only if it is gone from R2, which the Durable Object doesn't look for.
    for query in ["", "?now"] {
        let (source, seconds) = see_to(env, asked, query).await?;
        if let Some(found) = find(request, env, &key(name)).await? {
            return Ok(kept(&found, "text/plain", &for_now(&seconds), &source)?);
        }
    }
    Err(Fail::Internal(format!("the index of {name} is gone from R2")))
}

async fn file(request: &Request, env: &Env, asked: &Asked, keep: &str) -> Result<Response, Fail> {
    let Asked::File { sha256, .. } = asked else { return Err(Fail::Missing) };
    let mut source = "hit".to_owned();
    for _ in 0..2 {
        if let Some(found) = find(request, env, &file_key(sha256)).await? {
            return Ok(kept(&found, "application/gzip", keep, &source)?);
        }
        source = see_to(env, asked, "").await?.0;
    }
    Err(Fail::Internal(format!("{sha256} is gone from R2")))
}

async fn find(request: &Request, env: &Env, key: &str) -> Result<Option<cloudflare::Kept>, JsValue> {
    if request.method() == "HEAD" { env.files().head(key).await } else { env.files().get(key).await }
}

/// The SHA-256 the index has for a version. An index that is in R2 will do however old it is, but for `?now`. A version
/// that isn't in it may be newer, so upstream is asked before the answer is no.
async fn checksum(env: &Env, name: &str, version: &str, query: &str) -> Result<String, Fail> {
    let lower = name.to_ascii_lowercase();
    let look = async || {
        let Some(kept) = env.files().get(&key(&lower)).await? else { return Ok(None) };
        let text = kept.text().await?.as_string().unwrap_or_default();
        cargo::sha256(text.as_bytes(), name, version).map_err(|why| Fail::Internal(format!("the index of {lower} in R2: {why}")))
    };
    if query.is_empty()
        && let Some(sha256) = look().await?
    {
        return Ok(sha256);
    }
    let (source, _) = see_to(env, &Asked::Index(lower.clone()), "?now").await?;
    match look().await? {
        Some(sha256) => Ok(sha256),
        None if source == "stale" => Err(Fail::Upstream(format!("{name} {version} isn't in the index kept here"))),
        None => Err(Fail::Missing),
    }
}

fn refuse(why: &str) -> Result<Response, Fail> {
    let response = text(401, why)?;
    for scheme in ASK_FOR_TOKEN {
        response.headers().append("www-authenticate", scheme)?;
    }
    Ok(response)
}
