//! A file as an HTTP answer: whole, a range of it, or "you have it already".

use std::io;

use bytes::Bytes;
use futures_util::stream::try_unfold;
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt as _, Full, StreamBody};
use hyper::body::Frame;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use tokio::fs::File;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _, SeekFrom};

use crate::arrival::Arriving;
use crate::fail::Fail;

pub(crate) type Body = UnsyncBoxBody<Bytes, io::Error>;

/// How the answer was come by, sent as `x-cache`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// It was here.
    Hit,
    /// Upstream sent it for this request, or for another at the same time.
    Miss,
    /// It was here, and upstream says it is current.
    Checked,
    /// It was here, and upstream doesn't answer.
    Stale,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Source::Hit => "hit",
            Source::Miss => "miss",
            Source::Checked => "checked",
            Source::Stale => "stale",
        }
    }
}

pub(crate) enum Content {
    /// It is here, and that long.
    Here(File, u64),
    /// For who asked for the whole file only.
    Arriving(Arriving),
}

pub(crate) struct Found {
    pub(crate) content: Content,
    /// With its quotes. A file that is still arriving has none.
    pub(crate) etag: Option<String>,
    pub(crate) content_type: &'static str,
    /// How long a client may keep it without asking, or `None` for a file that never changes.
    pub(crate) max_age: Option<u64>,
    pub(crate) source: Source,
}

pub(crate) fn text(status: StatusCode, text: String) -> Response<Body> {
    let mut response = Response::new(Full::from(text).map_err(|never| match never {}).boxed_unsync());
    *response.status_mut() = status;
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    // An error must never outlive its cause in a cache between here and the client.
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// What a `Range` header asks of a file of `length` bytes.
#[derive(Debug, PartialEq, Eq)]
enum Part {
    Whole,
    /// From the first number, as many bytes as the second.
    Some(u64, u64),
    Outside,
}

/// One range is answered. Several, another unit or a mistake get the whole file, which RFC 9110 (14.2) allows.
fn part(range: Option<&str>, length: u64) -> Part {
    let Some((first, last)) = range.and_then(|r| r.strip_prefix("bytes=")).and_then(|r| r.split_once('-')) else {
        return Part::Whole;
    };
    // `parse` alone would take a sign.
    let number = |text: &str| text.bytes().all(|b| b.is_ascii_digit()).then(|| text.parse::<u64>().ok()).flatten();
    match (number(first), number(last)) {
        (Some(first), last) if last.is_some() || last_is_open(range) => {
            let last = last.unwrap_or(u64::MAX);
            if last < first {
                Part::Whole
            } else if first >= length {
                Part::Outside
            } else {
                Part::Some(first, last.min(length - 1) - first + 1)
            }
        }
        (None, Some(0)) if first.is_empty() => Part::Outside,
        (None, Some(_)) if first.is_empty() && length == 0 => Part::Outside,
        (None, Some(count)) if first.is_empty() => Part::Some(length.saturating_sub(count), count.min(length)),
        _ => Part::Whole,
    }
}

fn last_is_open(range: Option<&str>) -> bool {
    range.is_some_and(|r| r.ends_with('-'))
}

/// Whether an `If-None-Match` names `etag`, weakly compared.
fn names(header: &str, etag: &str) -> bool {
    let plain = |tag: &str| tag.trim().trim_start_matches("W/").to_owned();
    header.trim() == "*" || header.split(',').any(|tag| plain(tag) == plain(etag))
}

/// Whether a request is for a whole file, so that one still arriving will do.
pub(crate) fn whole(method: &Method, asked: &HeaderMap) -> bool {
    method == Method::GET && !asked.contains_key(header::RANGE)
}

pub(crate) async fn file(method: &Method, asked: &HeaderMap, found: Found, shared: bool) -> Result<Response<Body>, Fail> {
    let asked = |name: header::HeaderName| asked.get(name).and_then(|v| v.to_str().ok());
    // `private` when a token was needed: a cache in between that knows nothing of tokens must not hand it on. And when
    // it isn't checked yet: whether each cache notices that an answer was cut off isn't ours to say.
    let who = if shared && matches!(found.content, Content::Here(..)) { "public" } else { "private" };
    let keep = match found.max_age {
        Some(seconds) => format!("{who}, max-age={seconds}"),
        None => format!("{who}, max-age=31536000, immutable"),
    };
    let mut response = Response::builder().header(header::CACHE_CONTROL, keep).header("x-cache", found.source.name());
    if let Some(etag) = &found.etag {
        response = response.header(header::ETAG, etag);
    }
    if let (Some(tags), Some(etag)) = (asked(header::IF_NONE_MATCH), &found.etag)
        && names(tags, etag)
    {
        return finish(response.status(StatusCode::NOT_MODIFIED), None);
    }
    response = response.header(header::CONTENT_TYPE, found.content_type);
    let (mut file, length) = match found.content {
        Content::Here(file, length) => {
            response = response.header(header::ACCEPT_RANGES, "bytes");
            (file, length)
        }
        // No `Accept-Ranges`, and the formats give it no tag: who is cut off has to start again, because what came may
        // be wrong, and would be joined to the right rest.
        Content::Arriving(arriving) => {
            let response = response.header(header::CONTENT_LENGTH, arriving.length);
            let pieces = try_unfold(arriving, |mut arriving| async move {
                let piece = arriving.next().await?;
                Ok::<_, io::Error>(piece.map(|piece| (Frame::data(piece), arriving)))
            });
            return finish(response, Some(StreamBody::new(pieces).boxed_unsync()));
        }
    };
    // With an `If-Range` for another version, a part would be glued to the wrong rest.
    let range = asked(header::RANGE)
        .filter(|_| method == Method::GET && asked(header::IF_RANGE).is_none_or(|tag| Some(tag) == found.etag.as_deref()));
    let (start, count) = match part(range, length) {
        Part::Whole => (0, length),
        Part::Outside => {
            let mut response = text(StatusCode::RANGE_NOT_SATISFIABLE, "past the end\n".to_owned());
            let range = HeaderValue::from_str(&format!("bytes */{length}"));
            response.headers_mut().insert(header::CONTENT_RANGE, range.map_err(|error| Fail::Internal(error.to_string()))?);
            return Ok(response);
        }
        Part::Some(start, count) => {
            let range = format!("bytes {start}-{}/{}", start + count - 1, length);
            response = response.status(StatusCode::PARTIAL_CONTENT).header(header::CONTENT_RANGE, range);
            (start, count)
        }
    };
    response = response.header(header::CONTENT_LENGTH, count);
    if method == Method::HEAD {
        return finish(response, None);
    }
    file.seek(SeekFrom::Start(start)).await?;
    let pieces = try_unfold((file, count), |(mut file, left)| async move {
        if left == 0 {
            return Ok(None);
        }
        let mut piece = vec![0; usize::try_from(left).unwrap_or(usize::MAX).min(64 << 10)];
        let read = file.read(&mut piece).await?;
        if read == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        piece.truncate(read);
        Ok(Some((Frame::data(Bytes::from(piece)), (file, left - read as u64))))
    });
    finish(response, Some(StreamBody::new(pieces).boxed_unsync()))
}

fn finish(response: hyper::http::response::Builder, body: Option<Body>) -> Result<Response<Body>, Fail> {
    let body = body.unwrap_or_else(|| Full::default().map_err(|never| match never {}).boxed_unsync());
    response.body(body).map_err(|error| Fail::Internal(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        for (range, want) in [
            ("bytes=0-9", Part::Some(0, 10)),
            ("bytes=90-", Part::Some(90, 10)),
            ("bytes=90-1000", Part::Some(90, 10)),
            ("bytes=-10", Part::Some(90, 10)),
            ("bytes=-1000", Part::Some(0, 100)),
            ("bytes=99-99", Part::Some(99, 1)),
            ("bytes=100-", Part::Outside),
            ("bytes=-0", Part::Outside),
            ("bytes=9-0", Part::Whole),
            ("bytes=0-1,5-6", Part::Whole),
            ("bytes=+1-5", Part::Whole),
            ("bytes=1-x", Part::Whole),
            ("bytes=-", Part::Whole),
            ("lines=0-9", Part::Whole),
            ("bytes=99999999999999999999-", Part::Whole),
        ] {
            assert_eq!(part(Some(range), 100), want, "{range}");
        }
        assert_eq!(part(None, 100), Part::Whole);
        assert_eq!(part(Some("bytes=0-"), 0), Part::Outside);
        assert_eq!(part(Some("bytes=-5"), 0), Part::Outside);
    }

    #[test]
    fn etags() {
        assert!(names("\"a\"", "\"a\"") && names("W/\"a\"", "\"a\"") && names("\"b\", \"a\"", "\"a\"") && names("*", "\"a\""));
        assert!(!names("\"b\"", "\"a\"") && !names("", "\"a\""));
    }
}
