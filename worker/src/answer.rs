//! Answers, and what is in R2 as one.

use js_sys::Uint8Array;
use wasm_bindgen::JsValue;
use web_sys::{Headers, ReadableStream, Request, Response, ResponseInit};

use crate::cloudflare::Kept;

/// Where an answer came from: `edge` (Cloudflare's cache), `hit` (R2), `miss` (fetched now), `checked` (it was in R2,
/// and upstream says it is current) or `stale` (it was in R2, and upstream doesn't answer).
pub(crate) const X_CACHE: &str = "x-cache";
/// For how many seconds a Durable Object says that its answer is good.
pub(crate) const SECONDS: &str = "x-seconds";
/// Where it says that something is: `Is`.
pub(crate) const IS: &str = "x-is";

/// Of what changes. Without the last word Cloudflare's cache would go on with an old answer for as long as `packages` has
/// none, and nobody would see that it is old.
pub(crate) fn for_now(seconds: &str) -> String {
    format!("public, max-age={seconds}, must-revalidate")
}

/// The same, but for so many seconds more Cloudflare's cache may go on with the old answer while it asks for the new one.
/// After them it waits again, and an error is an error: without the last word it would go on with the old one then too.
pub(crate) fn for_now_and_meanwhile(seconds: &str, meanwhile: f64) -> String {
    if meanwhile < 1.0 {
        return for_now(seconds);
    }
    format!("public, max-age={seconds}{MEANWHILE}{meanwhile:.0}, stale-if-error=0")
}

const MEANWHILE: &str = ", stale-while-revalidate=";

/// What a client is told of that. A cache between here and there knows nothing of tokens, and would add its own time to
/// Cloudflare's.
pub(crate) fn for_client(keep: &str) -> String {
    let keep = keep.replace("public", "private");
    keep.split_once(MEANWHILE).map_or(keep.clone(), |(now, _)| format!("{now}, must-revalidate"))
}

/// Of a file that never changes.
pub(crate) const FOR_EVER: &str = "public, max-age=31536000, immutable";

pub(crate) fn text(status: u16, text: &str) -> Result<Response, JsValue> {
    let (how, headers) = (ResponseInit::new(), Headers::new()?);
    headers.set("content-type", "text/plain; charset=utf-8")?;
    // An error must never outlive its cause in a cache.
    headers.set("cache-control", "no-store")?;
    how.set_status(status);
    how.set_headers(&headers);
    Response::new_with_opt_str_and_init(Some(text), &how)
}

pub(crate) fn nothing(status: u16) -> Result<Response, JsValue> {
    let how = ResponseInit::new();
    how.set_status(status);
    Response::new_with_opt_str_and_init(None, &how)
}

/// Whether a client has this answer already, by the `If-None-Match` it sent.
pub(crate) fn has_it(request: &Request, response: &Response) -> Result<bool, JsValue> {
    let (tags, etag) = (request.headers().get("if-none-match")?, response.headers().get("etag")?);
    Ok(response.ok() && tags.zip(etag).is_some_and(|(tags, etag)| names(&tags, &etag)))
}

/// Whether an `If-None-Match` names `etag`, weakly compared.
fn names(header: &str, etag: &str) -> bool {
    let plain = |tag: &str| tag.trim().trim_start_matches("W/").to_owned();
    header.trim() == "*" || header.split(',').any(|tag| plain(tag) == plain(etag))
}

/// An answer with these headers over those of `text`.
pub(crate) fn short(status: u16, content: &str, keep: &str, source: &str) -> Result<Response, JsValue> {
    let response = text(status, content)?;
    response.headers().set("cache-control", keep)?;
    response.headers().set(X_CACHE, source)?;
    Ok(response)
}

/// What was made of a file in R2.
pub(crate) fn changed(content: &[u8], head: bool, etag: &str, kind: &str, keep: &str, source: &str) -> Result<Response, JsValue> {
    let (how, headers) = (ResponseInit::new(), Headers::new()?);
    headers.set("etag", etag)?;
    headers.set("cache-control", keep)?;
    headers.set(X_CACHE, source)?;
    headers.set("content-type", kind)?;
    headers.set("content-length", &content.len().to_string())?;
    how.set_headers(&headers);
    let content = Uint8Array::from(content);
    Response::new_with_opt_js_u8_array_and_init((!head).then_some(&content), &how)
}

/// A file that is passed on. No cache has it: whether it is right is known only at its end.
pub(crate) fn passing(content: Option<&ReadableStream>, length: Option<f64>, kind: &str) -> Result<Response, JsValue> {
    let (how, headers) = (ResponseInit::new(), Headers::new()?);
    headers.set("cache-control", "no-store")?;
    headers.set(X_CACHE, "miss")?;
    headers.set("content-type", kind)?;
    if let Some(length) = length {
        headers.set("content-length", &format!("{length:.0}"))?;
    }
    how.set_headers(&headers);
    Response::new_with_opt_readable_stream_and_init(content, &how)
}

/// What is in R2, whole: with a `Range`, Cloudflare's cache cuts the part out itself, and elsewhere a whole file is a good
/// answer too (RFC 9110, 14.2).
pub(crate) fn kept(kept: &Kept, kind: &str, keep: &str, source: &str) -> Result<Response, JsValue> {
    let (how, headers) = (ResponseInit::new(), Headers::new()?);
    headers.set("etag", &kept.etag())?;
    headers.set("cache-control", keep)?;
    headers.set(X_CACHE, source)?;
    headers.set("content-type", kind)?;
    headers.set("content-length", &format!("{:.0}", kept.size()))?;
    how.set_headers(&headers);
    Response::new_with_opt_readable_stream_and_init(kept.body().as_ref(), &how)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn etags() {
        assert!(names("\"a\"", "\"a\"") && names("W/\"a\"", "\"a\"") && names("\"b\", \"a\"", "\"a\"") && names("*", "\"a\""));
        assert!(!names("\"b\"", "\"a\"") && !names("", "\"a\""));
    }
}
