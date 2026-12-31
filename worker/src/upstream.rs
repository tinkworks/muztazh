//! Asking a registry. Only the addresses in the settings are asked, and a redirect is never followed: nothing a client
//! sends, or an upstream answers, picks another host.

use std::future::Future;

use js_sys::{Promise, Reflect, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AbortController, Headers, ReadableStream, ReadableStreamDefaultReader, RequestCache, RequestInit, RequestRedirect, Response,
};

use crate::cloudflare::{now, within};
use crate::fail::{Fail, said};

/// Milliseconds an upstream has to begin its answer. Two tries fit in the 26 s that `packages` has.
const HEAD: u32 = 12_000;
/// And after a failure this soon, there is time for a second try.
const SOON: f64 = 15_000.0;
/// Bytes a millisecond: a file that comes more slowly than this isn't waited for to its end.
const SLOWEST: f64 = 2_500.0;
/// Milliseconds the largest file has. Cloudflare may end a Durable Object that nobody has asked for 15 minutes.
const LONGEST: f64 = 840_000.0;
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

/// What an upstream answered.
pub(crate) enum Got {
    File(Response),
    /// The copy here is current.
    Same,
    /// It is at this address.
    Moved(String),
}

impl Got {
    /// The file, where only that is an answer.
    pub(crate) fn file(self, url: &str) -> Result<Response, Fail> {
        match self {
            Got::File(response) => Ok(response),
            Got::Same => Err(Fail::Upstream(format!("{url}: not modified, though nothing was named"))),
            Got::Moved(to) => Err(sent_on(url, &to)),
        }
    }
}

pub(crate) fn sent_on(url: &str, to: &str) -> Fail {
    Fail::Upstream(format!("{}: sent on to {}", shown(url), shown(to)))
}

/// An address as errors have it: what is after the `?` may be a signature that lets anybody have the file for a while.
pub(crate) fn shown(url: &str) -> &str {
    url.split('?').next().unwrap_or_default()
}

/// How long upstream says its answer is.
pub(crate) fn length(response: &Response) -> Result<Option<f64>, JsValue> {
    Ok(response.headers().get("content-length")?.and_then(|length| length.parse().ok()))
}

/// All of an answer that isn't large.
pub(crate) async fn body(url: &str, response: &Response, max: u32) -> Result<Vec<u8>, Fail> {
    let cut_off = |error: JsValue| Fail::Upstream(format!("{url}: cut off: {}", said(&error)));
    let many = || Fail::Upstream(format!("{url}: over {max} bytes"));
    // Before it is in memory, where the length is said.
    if length(response)?.is_some_and(|length| length > f64::from(max)) {
        return Err(many());
    }
    let Some(content) = response.body() else { return Ok(Vec::new()) };
    read(&content, length(response)?.unwrap_or(0.0), max).await.map_err(cut_off)?.ok_or_else(many)
}

/// All of a stream, or `None` if it is longer than `max`. `about` is how long it should be: with room for all of it from the
/// start, a large one is in memory only once.
#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "at most `max`")]
pub(crate) async fn read(content: &ReadableStream, about: f64, max: u32) -> Result<Option<Vec<u8>>, JsValue> {
    let mut all = Vec::with_capacity(about.clamp(0.0, f64::from(max)) as usize);
    let reader: ReadableStreamDefaultReader = content.get_reader().unchecked_into();
    loop {
        let next = JsFuture::from(reader.read()).await?;
        let Ok(chunk) = Reflect::get(&next, &"value".into())?.dyn_into::<Uint8Array>() else { return Ok(Some(all)) };
        all.extend(chunk.to_vec());
        if all.len() > max as usize {
            // It may have ended by itself.
            let _ = JsFuture::from(reader.cancel()).await;
            return Ok(None);
        }
    }
}

/// What `with` makes of upstream's answer. All of it has `limit` milliseconds, and a large file more. Tried twice: a
/// kept connection that the other side just closed is no answer about the file.
pub(crate) async fn get<T, F: Future<Output = Result<T, Fail>>>(
    url: &str,
    known: &Known,
    limit: u32,
    with: impl Fn(Got) -> F,
) -> Result<T, Fail> {
    let start = now();
    match once(url, known, limit, &with).await {
        Err(Fail::Upstream(_)) if now() - start < SOON => once(url, known, limit, &with).await,
        other => other,
    }
}

/// As `get`, but only one try.
pub(crate) async fn once<T, F: Future<Output = Result<T, Fail>>>(
    url: &str,
    known: &Known,
    limit: u32,
    with: impl Fn(Got) -> F,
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
    let name = shown(url);
    let late = |limit: u32| {
        stop.abort();
        Fail::Upstream(format!("{name}: not all of it came in {} s", limit / 1000))
    };
    let failed = |error: JsValue| Fail::Upstream(format!("{name}: {}", said(&error)));
    let response = within(HEAD, JsFuture::from(ask(url, &how))).await?.ok_or_else(|| late(HEAD))?.map_err(failed)?;
    let response: Response = response.unchecked_into();
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "at most `LONGEST`")]
    let limit = length(&response)?.map_or(limit, |length| (f64::from(limit) + length / SLOWEST).clamp(0.0, LONGEST) as u32);
    let got = match response.status() {
        200 => Got::File(response),
        304 if known.etag.is_some() || known.last_modified.is_some() => Got::Same,
        // 451: taken down. To a client it isn't there either.
        404 | 410 | 451 => return Err(Fail::Missing),
        status @ (301 | 302 | 303 | 307 | 308) => match response.headers().get("location")? {
            Some(to) => Got::Moved(to),
            None => return Err(Fail::Upstream(format!("{name}: {status}, and to nowhere"))),
        },
        status => return Err(Fail::Upstream(format!("{name}: {status}"))),
    };
    within(limit, with(got)).await?.ok_or_else(|| late(limit))?
}
