//! Answers, and what is in R2 as one.

use wasm_bindgen::JsValue;
use web_sys::{Headers, Request, Response, ResponseInit};

use crate::cloudflare::Kept;

/// Where an answer came from: `edge` (Cloudflare's cache), `hit` (R2), `miss` (fetched now), `checked` (it was in R2,
/// and upstream says it is current) or `stale` (it was in R2, and upstream doesn't answer).
pub(crate) const X_CACHE: &str = "x-cache";
/// For how many seconds a Durable Object says that an index is good.
pub(crate) const SECONDS: &str = "x-seconds";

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

/// Whether an `If-None-Match` names `etag`, weakly compared.
fn names(header: &str, etag: &str) -> bool {
    let plain = |tag: &str| tag.trim().trim_start_matches("W/").to_owned();
    header.trim() == "*" || header.split(',').any(|tag| plain(tag) == plain(etag))
}

/// What is in R2, whole: with a `Range`, Cloudflare's cache cuts the part out itself, and elsewhere a whole file is a good
/// answer too (RFC 9110, 14.2).
pub(crate) fn kept(request: &Request, kept: &Kept, kind: &str, keep: &str, source: &str) -> Result<Response, JsValue> {
    let (how, headers, etag) = (ResponseInit::new(), Headers::new()?, kept.etag());
    headers.set("etag", &etag)?;
    headers.set("cache-control", keep)?;
    headers.set(X_CACHE, source)?;
    let same = request.headers().get("if-none-match")?.is_some_and(|tags| names(&tags, &etag));
    if !same {
        headers.set("content-type", kind)?;
        headers.set("content-length", &format!("{:.0}", kept.size()))?;
    }
    how.set_status(if same { 304 } else { 200 });
    let body = kept.body().filter(|_| !same);
    how.set_headers(&headers);
    Response::new_with_opt_readable_stream_and_init(body.as_ref(), &how)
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
