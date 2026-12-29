//! The server: who asks, for what, and the answer.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::server::graceful::GracefulShutdown;
use muztazh_tokens::{ASK_FOR_TOKEN, LIST, MADE, ON_BEHALF, Tokens, Who, asked_with};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

use crate::answer::{self, Body};
use crate::auth::{self, Keys};
use crate::cargo::{self, Cargo};
use crate::fail::Fail;
use crate::maven::{self, Maven};
use crate::rest;
use crate::store::Store;
use crate::upstream::Upstream;

/// How long a stop waits for answers under way.
const GRACE: Duration = Duration::from_secs(20);

pub(crate) struct Config {
    pub(crate) listen: SocketAddr,
    pub(crate) dir: PathBuf,
    pub(crate) url: Option<String>,
    pub(crate) tokens: Option<PathBuf>,
    pub(crate) edge: Option<String>,
    pub(crate) cargo: cargo::Config,
    pub(crate) maven: maven::Config,
}

struct Server {
    url: String,
    keys: Option<Arc<Keys>>,
    /// The client that is the Worker at Cloudflare's edge.
    edge: Option<String>,
    cargo: Cargo,
    maven: Maven,
}

pub(crate) async fn run(config: Config) -> Result<(), String> {
    let keys = config.tokens.map(Keys::open).transpose()?.map(Arc::new);
    if keys.is_none() && !config.listen.ip().is_loopback() {
        return Err(format!("{} can be reached from outside: --tokens must say who may ask", config.listen));
    }
    if let (Some(keys), Some(edge)) = (&keys, &config.edge)
        && !keys.tokens().has(edge)
    {
        return Err(format!("--edge {edge}: no client in --tokens has that name"));
    }
    if config.url.is_none() && config.listen.ip().is_unspecified() {
        return Err(format!("{} is no address a client can use: --url must say which one is", config.listen));
    }
    let store = Store::open(&config.dir).map_err(|error| format!("{}: {error}", config.dir.display()))?;
    let (store, upstream) = (Arc::new(store), Arc::new(Upstream::new()?));
    let cargo = Cargo::new(config.cargo, Arc::clone(&store), Arc::clone(&upstream))?;
    let maven = Maven::new(config.maven, store, upstream)?;
    // Before the line that says it listens: who reads that line may send the signal at once.
    let stop = |kind| signal(kind).map_err(|error| format!("signals: {error}"));
    let (mut terminate, mut interrupt) = (stop(SignalKind::terminate())?, stop(SignalKind::interrupt())?);
    let listener = TcpListener::bind(config.listen).await.map_err(|error| format!("{}: {error}", config.listen))?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;
    let url = config.url.map_or_else(|| format!("http://{address}"), |url| url.trim_end_matches('/').to_owned());
    if let Some(keys) = keys.clone() {
        tokio::spawn(async move { keys.follow().await });
    }
    println!("listening on http://{address}");

    let server = Arc::new(Server { url, keys, edge: config.edge, cargo, maven });
    let mut http = auto::Builder::new(TokioExecutor::new());
    http.http1().timer(TokioTimer::new()).header_read_timeout(Duration::from_secs(30));
    http.http2().timer(TokioTimer::new());
    let open = GracefulShutdown::new();
    loop {
        let stream = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                // Out of file descriptors, or a client already gone: the next one may do better.
                Err(error) => {
                    eprintln!("muztazh: accept: {error}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
        };
        let _ = stream.set_nodelay(true);
        let server = Arc::clone(&server);
        let service = service_fn(move |request| {
            let server = Arc::clone(&server);
            async move { Ok::<_, Infallible>(server.answer(request).await) }
        });
        let connection = open.watch(http.serve_connection(TokioIo::new(stream), service).into_owned());
        tokio::spawn(async move {
            // A client that hangs up is no news.
            let _ = connection.await;
        });
    }
    drop(listener);
    let _ = tokio::time::timeout(GRACE, open.shutdown()).await;
    Ok(())
}

impl Server {
    async fn answer(&self, request: Request<Incoming>) -> Response<Body> {
        let start = Instant::now();
        let (method, path) = (request.method().clone(), request.uri().path().to_owned());
        let tokens = self.keys.as_ref().map(|keys| keys.tokens());
        let asker = self.asker(tokens.as_deref(), &request, &path);
        let response = match &asker {
            _ if path == "/healthz" => kept_5_seconds("ok\n".to_owned()),
            Asker::Edge(tokens, name) => {
                let mut response = kept_5_seconds(tokens.nameless_without(name));
                response.headers_mut().insert(MADE, HeaderValue::from(rest::now()));
                response
            }
            Asker::Client { who, .. } if who.refusal().is_some() => refuse(who),
            Asker::Client { .. } if method != Method::GET && method != Method::HEAD => {
                let mut response = answer::text(StatusCode::METHOD_NOT_ALLOWED, "only GET and HEAD\n".to_owned());
                response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
                response
            }
            Asker::Client { shared, .. } => self.file(&request, &path, *shared).await.unwrap_or_else(|fail| {
                if !matches!(fail, Fail::Missing) {
                    eprintln!("muztazh: {path}: {fail}");
                }
                answer::text(fail.status(), format!("{fail}\n"))
            }),
        };
        if path != "/healthz" {
            let cache = response.headers().get("x-cache").and_then(|v| v.to_str().ok()).unwrap_or("-");
            let (status, ms) = (response.status().as_u16(), start.elapsed().as_millis());
            // The path as Debug: a client must not write lines of its own into the log.
            println!("{method} {path:?} {status} {cache} {ms} ms {}", asker.name());
        }
        response
    }

    /// Who asks. The Worker asks with its own token, and names in a header whose request it passes on. That one's token
    /// is looked up again here, so that a withdrawal counts at once for all that isn't in Cloudflare's cache.
    fn asker<'a>(&'a self, tokens: Option<&'a Tokens>, request: &Request<Incoming>, path: &str) -> Asker<'a> {
        let Some(tokens) = tokens else { return Asker::Client { who: Who::Client("anyone"), shared: true } };
        let (today, unknown) = (auth::today(), Asker::Client { who: Who::Unknown, shared: false });
        let header = |name: &str| request.headers().get(name).and_then(|value| value.to_str().ok());
        let Some(sha256) = header("authorization").and_then(asked_with) else { return unknown };
        let who = tokens.who(&sha256, today);
        match (who, self.edge.as_deref()) {
            (Who::Client(name), Some(edge)) if name == edge => match request.headers().get(ON_BEHALF) {
                None if path == LIST => Asker::Edge(tokens, edge),
                None => unknown,
                Some(sha256) => match tokens.who(sha256.to_str().unwrap_or(""), today) {
                    // Or someone who has the Worker's own token could use it like a client's.
                    Who::Client(name) if name == edge => unknown,
                    who => Asker::Client { who, shared: true },
                },
            },
            (who, _) => Asker::Client { who, shared: false },
        }
    }

    async fn file(&self, request: &Request<Incoming>, path: &str, shared: bool) -> Result<Response<Body>, Fail> {
        let whole = answer::whole(request.method(), request.headers());
        if let Some(path) = path.strip_prefix("/maven/") {
            let found = self.maven.get(path, whole).await?;
            return answer::file(request.method(), request.headers(), found, shared).await;
        }
        let path = path.strip_prefix("/cargo/").ok_or(Fail::Missing)?;
        if path == "index/config.json" {
            let config = Cargo::config(&self.url, self.keys.is_some());
            let mut response = answer::text(StatusCode::OK, config);
            response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
            // As long as an index: cargo reads this first, and without it nothing else in the cache is of use.
            let keep = if shared { "public, max-age=300" } else { "private, max-age=300" };
            response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static(keep));
            return Ok(response);
        }
        let found = self.cargo.get(path, whole).await?;
        answer::file(request.method(), request.headers(), found, shared).await
    }
}

/// Who a request is from.
enum Asker<'a> {
    /// The Worker, for the list of tokens. This one's name isn't in it.
    Edge(&'a Tokens, &'a str),
    /// `shared`: whether the cache that the answer goes into asks everyone for a token.
    Client { who: Who<'a>, shared: bool },
}

impl Asker<'_> {
    /// For the log.
    fn name(&self) -> String {
        match self {
            Asker::Edge(_, name) | Asker::Client { who: Who::Client(name), .. } => (*name).to_owned(),
            Asker::Client { who: Who::Ended(name, _), .. } => format!("{name} (ended)"),
            Asker::Client { who: Who::Unknown, .. } => "-".to_owned(),
        }
    }
}

/// What Cloudflare may keep, so that a flood of requests for it doesn't get here. But not longer because the server is
/// gone: that is what these are asked for.
fn kept_5_seconds(text: String) -> Response<Body> {
    let mut response = answer::text(StatusCode::OK, text);
    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=5, must-revalidate"));
    response
}

fn refuse(who: &Who<'_>) -> Response<Body> {
    let mut response = answer::text(StatusCode::UNAUTHORIZED, who.refusal().unwrap_or_default());
    for scheme in ASK_FOR_TOKEN {
        response.headers_mut().append(header::WWW_AUTHENTICATE, HeaderValue::from_static(scheme));
    }
    response
}
