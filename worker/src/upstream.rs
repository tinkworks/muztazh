//! Asking a registry. Only the addresses in the settings are asked, and a redirect is never followed: nothing a client
//! sends, or an upstream answers, picks another host.

use std::future::Future;

use js_sys::Promise;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortController, Headers, RequestCache, RequestInit, RequestRedirect, Response};

use crate::cloudflare::{now, within};
use crate::fail::{Fail, said};

/// Milliseconds an upstream has to begin its answer. Two tries have to fit in the 30 s that clients wait.
const HEAD: u32 = 12_000;
/// And after a failure this soon, there is time for a second try.
const SOON: f64 = 15_000.0;
/// Registries ask automated clients to name themselves.
const AGENT: &str = concat!("package-proxy/", env!("CARGO_PKG_VERSION"));

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = fetch)]
    fn ask(url: &str, how: &RequestInit) -> Promise;
}

/// What is known of the copy already here, so an unchanged file isn't sent again.
#[derive(Default)]
pub(crate) struct Known {
    pub(crate) etag: Option<String>,
    pub(crate) last_modified: Option<String>,
}

/// What `with` makes of upstream's answer, a 200 or, when something was `known`, a 304. All of it has `limit`
/// milliseconds. Tried twice: a kept connection that the other side just closed is no answer about the file.
pub(crate) async fn get<T, F: Future<Output = Result<T, Fail>>>(
    url: &str,
    known: &Known,
    limit: u32,
    with: impl Fn(Response) -> F,
) -> Result<T, Fail> {
    let start = now();
    match once(url, known, limit, &with).await {
        Err(Fail::Upstream(_)) if now() - start < SOON => once(url, known, limit, &with).await,
        other => other,
    }
}

async fn once<T, F: Future<Output = Result<T, Fail>>>(
    url: &str,
    known: &Known,
    limit: u32,
    with: impl Fn(Response) -> F,
) -> Result<T, Fail> {
    let (headers, how, stop) = (Headers::new()?, RequestInit::new(), AbortController::new()?);
    headers.set("user-agent", AGENT)?;
    // What is hashed, and how long it is said to be, is the file itself.
    headers.set("accept-encoding", "identity")?;
    if let Some(etag) = &known.etag {
        headers.set("if-none-match", etag)?;
    } else if let Some(at) = &known.last_modified {
        headers.set("if-modified-since", at)?;
    }
    how.set_headers(&headers);
    how.set_redirect(RequestRedirect::Manual);
    // Past Cloudflare's cache: whether something changed is what is asked.
    how.set_cache(RequestCache::NoStore);
    how.set_signal(Some(&stop.signal()));
    let late = |limit: u32| {
        stop.abort();
        Fail::Upstream(format!("{url}: not all of it came in {} s", limit / 1000))
    };
    let failed = |error: JsValue| Fail::Upstream(format!("{url}: {}", said(&error)));
    let response = within(HEAD, JsFuture::from(ask(url, &how))).await?.ok_or_else(|| late(HEAD))?.map_err(failed)?;
    let response: Response = response.unchecked_into();
    match response.status() {
        200 => {}
        304 if known.etag.is_some() || known.last_modified.is_some() => {}
        // 451: taken down. To a client it isn't there either.
        404 | 410 | 451 => return Err(Fail::Missing),
        status @ 300..400 => {
            let to = response.headers().get("location")?.unwrap_or_default();
            return Err(Fail::Upstream(format!("{url}: {status}, sent on to {to}")));
        }
        status => return Err(Fail::Upstream(format!("{url}: {status}"))),
    }
    within(limit, with(response)).await?.ok_or_else(|| late(limit))?
}
