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
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

use crate::answer::{self, Body};
use crate::auth::{Keys, Who};
use crate::cargo::{self, Cargo};
use crate::date;
use crate::fail::Fail;
use crate::maven::{self, Maven};
use crate::store::Store;
use crate::upstream::Upstream;

/// How long a stop waits for answers under way.
const GRACE: Duration = Duration::from_secs(20);

pub(crate) struct Config {
    pub(crate) listen: SocketAddr,
    pub(crate) dir: PathBuf,
    pub(crate) url: Option<String>,
    pub(crate) tokens: Option<PathBuf>,
    pub(crate) cargo: cargo::Config,
    pub(crate) maven: maven::Config,
}

struct Server {
    url: String,
    keys: Option<Arc<Keys>>,
    cargo: Cargo,
    maven: Maven,
}

pub(crate) async fn run(config: Config) -> Result<(), String> {
    let keys = config.tokens.map(Keys::open).transpose()?.map(Arc::new);
    if keys.is_none() && !config.listen.ip().is_loopback() {
        return Err(format!("{} can be reached from outside: --tokens must say who may ask", config.listen));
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

    let server = Arc::new(Server { url, keys, cargo, maven });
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
        let who = request.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
        let tokens = self.keys.as_ref().map(|keys| keys.tokens());
        let who = match (&tokens, who) {
            (None, _) => Who::Client("anyone"),
            (Some(tokens), Some(header)) => tokens.who(header, date::today()),
            (Some(_), None) => Who::Unknown,
        };
        let client = if let Who::Client(name) = who { Some(name) } else { None };
        let response = match client {
            _ if path == "/healthz" => answer::text(StatusCode::OK, "ok\n".to_owned()),
            None => refuse(&who),
            Some(_) if method != Method::GET && method != Method::HEAD => {
                let mut response = answer::text(StatusCode::METHOD_NOT_ALLOWED, "only GET and HEAD\n".to_owned());
                response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
                response
            }
            Some(_) => self.file(&request, &path).await.unwrap_or_else(|fail| {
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
            println!("{method} {path:?} {status} {cache} {ms} ms {}", asker(&who));
        }
        response
    }

    async fn file(&self, request: &Request<Incoming>, path: &str) -> Result<Response<Body>, Fail> {
        let whole = answer::whole(request.method(), request.headers());
        if let Some(path) = path.strip_prefix("/maven/") {
            let found = self.maven.get(path, whole).await?;
            return answer::file(request.method(), request.headers(), found, self.keys.is_none()).await;
        }
        let path = path.strip_prefix("/cargo/").ok_or(Fail::Missing)?;
        if path == "index/config.json" {
            let config = Cargo::config(&self.url, self.keys.is_some());
            let mut response = answer::text(StatusCode::OK, config);
            response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
            return Ok(response);
        }
        let found = self.cargo.get(path, whole).await?;
        answer::file(request.method(), request.headers(), found, self.keys.is_none()).await
    }
}

/// Who asked, for the log.
fn asker(who: &Who<'_>) -> String {
    match who {
        Who::Client(name) => (*name).to_owned(),
        Who::Ended(name, _) => format!("{name} (ended)"),
        Who::Unknown => "-".to_owned(),
    }
}

/// Asks for a token in the way each client understands: cargo reads its own scheme, the rest `Basic`.
fn refuse(who: &Who<'_>) -> Response<Body> {
    let why = match who {
        Who::Ended(name, until) => format!("the token of {name} was good until {}\n", date::write(*until)),
        _ => "a token is needed\n".to_owned(),
    };
    let mut response = answer::text(StatusCode::UNAUTHORIZED, why);
    response.headers_mut().append(header::WWW_AUTHENTICATE, HeaderValue::from_static("Cargo"));
    response.headers_mut().append(header::WWW_AUTHENTICATE, HeaderValue::from_static("Basic realm=\"muztazh\""));
    response
}
