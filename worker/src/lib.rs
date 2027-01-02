//! muztazh as a Cloudflare Worker, with its files in R2.
//!
//! `answer` checks the token, and passes on to `packages`, which has Cloudflare's cache in front of it: who has no token
//! gets nothing from the cache either. `packages`, in `packages.rs`, answers from R2, and asks a Durable Object (`one`)
//! to fetch what isn't there. `cargo run -p muztazh-worker-build` packs it.

mod answer;
mod asked;
mod cargo;
mod cloudflare;
mod download;
mod fail;
mod file;
mod hold;
mod job;
mod list;
mod maven;
mod one;
mod packages;
mod publisher;
mod turn;
mod upstream;
mod versions;

use std::cell::RefCell;
use std::rc::Rc;

use futures_util::future::join;
use muztazh_tokens::{ASK_FOR_TOKEN, Tokens, Who, date, sha256, token};
use wasm_bindgen::prelude::*;
use web_sys::{Headers, Request, RequestInit, Response, ResponseInit, Url, console};

use crate::answer::{X_CACHE, for_client, has_it, text};
use crate::asked::Asked;
use crate::cloudflare::{Context, Env, now, within};
use crate::fail::{Fail, said};
use crate::job::Job;
use crate::list::{List, Next};

/// Where R2 has the list of tokens, as `muztazh token` writes it. No path that a client asks for is under this name.
const LIST: &str = "tokens";
/// Milliseconds R2 has to give it.
const WAIT_LIST: u32 = 3_000;
/// Which of Cloudflare's caches is used: with another number all of it is empty, for everybody. It is raised, never put
/// back, to take a file out that is no longer to be served, and by a version that changes what an address answers.
const CACHE: u32 = 2;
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
pub async fn packages(request: Request, env: JsValue, context: JsValue) -> Result<Response, JsValue> {
    or_say(packages::package(&request, &env.unchecked_into(), &context.unchecked_into()).await)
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
    let start = now();
    let url = Url::new(&request.url())?;
    let path = url.pathname();
    let has_proof = path == job::PATH && request.method() == "POST";
    if !has_proof && !matches!(request.method().as_str(), "GET" | "HEAD") {
        let response = text(405, "only GET and HEAD\n")?;
        response.headers().set("allow", "GET, HEAD")?;
        return Ok(response);
    }
    if path == "/healthz" {
        return Ok(text(200, "ok\n")?);
    }
    let Some(sent) = request.headers().get("authorization")?.as_deref().and_then(token) else {
        return refuse("a token is needed\n");
    };
    let job = Job::read(&sent);
    // Both at once: a new instance has neither the list nor the key.
    let is_ours = async {
        match &job {
            Some(job) => job.is_ours(env).await,
            None => Ok(false),
        }
    };
    let (tokens, is_ours) = join(tokens(env), is_ours).await;
    let is_ours = is_ours.inspect_err(|fail| console::error_1(&fail.to_string().into()));
    let cant = || Ok(text(503, "muztazh can't check tokens now\n")?);
    let (Some(tokens), Ok(is_ours)) = (tokens, is_ours) else {
        return cant();
    };
    let hash = sha256(&sent);
    let client = tokens.who(&hash, today());
    let issuer = if let Who::Client(name) = client { muztazh_tokens::issuer(name) } else { None };
    if let Some(issuer) = issuer {
        if has_proof {
            return job::issue(issuer, tokens.last_day(&hash), request, &tokens, env).await.or_else(|fail| match fail {
                Fail::Internal(_) => {
                    console::error_1(&fail.to_string().into());
                    cant()
                }
                fail => Err(fail),
            });
        }
        return Err(Fail::Refused(format!("{} {issuer}'s own token only asks for the tokens of its jobs", job::REFUSED)));
    }
    // One whose last day is over hears that, and not that it has no proof from GitHub.
    if has_proof && !matches!(client, Who::Ended(..)) {
        return match job::exchange(&sent, &tokens, &url.origin(), env).await {
            Ok(said) => said.or_else(|why| refuse(&why)),
            Err(fail @ Fail::Internal(_)) => {
                console::error_1(&fail.to_string().into());
                cant()
            }
            Err(fail) => Err(fail),
        };
    }
    let may = job.as_ref().is_none_or(|job| job.may(&path));
    let who = match job {
        Some(job) => job.who(is_ours, &tokens),
        None => match client {
            Who::Client(name) => Ok(name.to_owned()),
            who => Err(who.refusal().unwrap_or_default()),
        },
    };
    let name = match who {
        Ok(name) => name,
        Err(why) => return refuse(&why),
    };
    if !may {
        return Err(Fail::Refused(format!("{} this job's token is for crates", job::REFUSED)));
    }
    let asked = Asked::read(&path);
    let registry = asked.as_ref().map_or("-", Asked::registry);
    let response = if path == "/cargo/index/config.json" {
        let response = text(200, &cargo::config(&url.origin()))?;
        response.headers().set("content-type", "application/json")?;
        response.headers().set("cache-control", "private, max-age=300")?;
        response
    } else if let Some(asked) = asked {
        // Said here, so that the log has this one too.
        or_say(pass_on(request, context, &asked).await)?
    } else {
        text(404, "not found\n")?
    };
    let cache = response.headers().get(X_CACHE)?;
    // The path as Debug: a client must not write lines of its own into the log.
    let (cache, status) = (cache.as_deref().unwrap_or("-"), response.status());
    let line = format!("{} {path:?} {status} {cache} {name}", request.method());
    console::log_1(&line.into());
    // Not known for an answer that is sent on while it comes without one. A HEAD has the length of what it doesn't get.
    let length = response.headers().get("content-length")?.filter(|_| request.method() != "HEAD");
    let length = length.and_then(|length| length.parse().ok()).unwrap_or_default();
    env.count(&name, &[&request.method(), registry, &status.to_string(), cache], &[now() - start, length]);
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
    let response = context.exports().packages().fetch(&format!("https://packages{}?{CACHE}", asked.path()), &how).await?;

    let headers = Headers::new_with_headers(&response.headers())?;
    // The cache behind the check of the token may keep it for everyone.
    if let Some(keep) = headers.get("cache-control")? {
        headers.set("cache-control", &for_client(&keep))?;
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

fn refuse(why: &str) -> Result<Response, Fail> {
    let response = text(401, why)?;
    for scheme in ASK_FOR_TOKEN {
        response.headers().append("www-authenticate", scheme)?;
    }
    Ok(response)
}
