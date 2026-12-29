//! Asking a registry. Only the addresses in the configuration are asked, and a redirect is never followed here: nothing a
//! client sends, or an upstream answers, picks another host.

use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt as _, Empty};
use hyper::body::Incoming as Body;
use hyper::{Request, Response, StatusCode, header};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use tokio::time::timeout;

use crate::arrival::{LAST, Tell};
use crate::fail::Fail;
use crate::store::{Incoming, Store};

/// The longest wait between two pieces of a body.
const STEP: Duration = Duration::from_secs(20);
/// The longest wait for an answer's head, connecting included. Two tries have to fit in the 30 s that clients wait.
const HEAD: Duration = Duration::from_secs(12);

/// Registries ask automated clients to name themselves.
const AGENT: &str = concat!("package-proxy/", env!("CARGO_PKG_VERSION"));

pub(crate) struct Upstream {
    client: Client<HttpsConnector<HttpConnector>, Empty<Bytes>>,
}

/// What to say about the copy already here, so an unchanged file isn't sent again.
#[derive(Default)]
pub(crate) struct Known<'a> {
    pub(crate) etag: Option<&'a str>,
    pub(crate) last_modified: Option<&'a str>,
}

pub(crate) enum Got {
    /// The copy the caller named is current.
    Same,
    File {
        file: Box<Incoming>,
        etag: Option<String>,
        last_modified: Option<String>,
        /// The SHA-1 that Maven Central's answers name in a header.
        sha1: Option<String>,
    },
    /// Upstream says it is at this address.
    Moved(String),
}

/// `https`, or plain `http` to this machine for tests.
pub(crate) fn check_base(url: &str) -> Result<String, String> {
    let uri: hyper::Uri = url.parse().map_err(|error| format!("{url}: {error}"))?;
    let local = matches!(uri.host(), Some("127.0.0.1" | "localhost" | "[::1]"));
    match uri.scheme_str() {
        Some("https") => Ok(url.trim_end_matches('/').to_owned()),
        Some("http") if local => Ok(url.trim_end_matches('/').to_owned()),
        _ => Err(format!("{url}: an upstream needs https")),
    }
}

#[expect(deprecated, reason = "ring has no post-quantum key exchange; aws-lc-rs, which has it, isn't used in tinkworks")]
pub(crate) fn ring() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

impl Upstream {
    pub(crate) fn new() -> Result<Upstream, String> {
        let mut http = HttpConnector::new();
        http.enforce_http(false);
        http.set_connect_timeout(Some(HEAD));
        let https = hyper_rustls::HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(ring())
            .map_err(|error| error.to_string())?
            .https_or_http()
            .enable_all_versions()
            .wrap_connector(http);
        let client =
            Client::builder(TokioExecutor::new()).pool_timer(TokioTimer::new()).pool_idle_timeout(Duration::from_secs(60)).build(https);
        Ok(Upstream { client })
    }

    /// Fetches `url` into the store's unfinished files, at most `max` bytes. Tries twice: a kept connection that the
    /// other side just closed is no answer about the file. With `tell`, others hear where the file is arriving.
    pub(crate) async fn get(&self, url: &str, known: &Known<'_>, max: u64, store: &Store, tell: Option<&Tell>) -> Result<Got, Fail> {
        match self.once(url, known, max, store, tell).await {
            Err(Fail::Upstream(_)) => self.once(url, known, max, store, tell).await,
            other => other,
        }
    }

    async fn once(&self, url: &str, known: &Known<'_>, max: u64, store: &Store, tell: Option<&Tell>) -> Result<Got, Fail> {
        let mut request = Request::get(url).header(header::USER_AGENT, AGENT);
        if let Some(etag) = known.etag {
            request = request.header(header::IF_NONE_MATCH, etag);
        } else if let Some(at) = known.last_modified {
            request = request.header(header::IF_MODIFIED_SINCE, at);
        }
        let request = request.body(Empty::new()).map_err(|error| Fail::Internal(error.to_string()))?;
        let response = timeout(HEAD, self.client.request(request))
            .await
            .map_err(|_| Fail::Upstream(format!("{url}: no answer in {} s", HEAD.as_secs())))?
            .map_err(|error| Fail::Upstream(format!("{url}: {error}")))?;
        match response.status() {
            StatusCode::OK => receive(url, response, max, store, tell).await,
            StatusCode::NOT_MODIFIED if known.etag.is_some() || known.last_modified.is_some() => Ok(Got::Same),
            status if status.is_redirection() && response.headers().contains_key(header::LOCATION) => {
                let to = response.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()).unwrap_or("");
                Ok(Got::Moved(to.to_owned()))
            }
            // 451: taken down. To a client it isn't there either.
            StatusCode::NOT_FOUND | StatusCode::GONE | StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS => Err(Fail::Missing),
            other => Err(Fail::Upstream(format!("{url}: {other}"))),
        }
    }
}

async fn receive(url: &str, response: Response<Body>, max: u64, store: &Store, tell: Option<&Tell>) -> Result<Got, Fail> {
    let text = |name: header::HeaderName| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let (etag, last_modified) = (text(header::ETAG), text(header::LAST_MODIFIED));
    let sha1 = text(header::HeaderName::from_static("x-checksum-sha1"));
    let mut body = response.into_body();
    // The length that the HTTP library holds the body to. Of a chunked one there is none, whatever the header says.
    let promised = hyper::body::Body::size_hint(&body).exact().filter(|length| *length <= max);
    let mut file = store.incoming().await?;
    // Of a smaller one nothing could be sent before its end.
    if let (Some(tell), Some(length)) = (tell, promised)
        && length > LAST
    {
        tell.send_replace(Some(file.arrival(length)));
    }
    let mut length = 0_u64;
    loop {
        let frame = timeout(STEP, body.frame())
            .await
            .map_err(|_| Fail::Upstream(format!("{url}: nothing for {} s after {length} bytes", STEP.as_secs())))?;
        // A body shorter than its Content-Length is an error here, not an end.
        let Some(frame) = frame else { break };
        let frame = frame.map_err(|error| Fail::Upstream(format!("{url}: cut off after {length} bytes: {error}")))?;
        if let Some(bytes) = frame.data_ref() {
            length = length.saturating_add(bytes.len() as u64);
            if length > max {
                return Err(Fail::Mismatch(format!("{url}: over {max} bytes")));
            }
            file.write(bytes).await?;
        }
    }
    Ok(Got::File { file: Box::new(file), etag, last_modified, sha1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_upstream_is_https_or_this_machine() {
        assert_eq!(check_base("https://index.crates.io/"), Ok("https://index.crates.io".to_owned()));
        assert!(check_base("http://127.0.0.1:99/x").is_ok());
        for bad in ["http://index.crates.io", "http://localhost.example.com", "ftp://localhost", "index.crates.io", ""] {
            assert!(check_base(bad).is_err(), "{bad}");
        }
    }
}
