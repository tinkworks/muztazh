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
use muztazh_tokens::{ASK_FOR_TOKEN, Tokens, Who, asked_with};
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

use crate::answer::{self, Body};
use crate::auth::{self, Keys};
use crate::fail::Fail;
use crate::maven::{self, Maven};
use crate::store::Store;
use crate::upstream::Upstream;

/// How long a stop waits for answers under way.
const GRACE: Duration = Duration::from_secs(20);

pub(crate) struct Config {
    pub(crate) listen: SocketAddr,
    pub(crate) dir: PathBuf,
    pub(crate) tokens: Option<PathBuf>,
    pub(crate) maven: maven::Config,
}

struct Server {
    keys: Option<Arc<Keys>>,
    maven: Maven,
}

pub(crate) async fn run(config: Config) -> Result<(), String> {
    let keys = config.tokens.map(Keys::open).transpose()?.map(Arc::new);
    if keys.is_none() && !config.listen.ip().is_loopback() {
        return Err(format!("{} can be reached from outside: --tokens must say who may ask", config.listen));
    }
    let store = Store::open(&config.dir).map_err(|error| format!("{}: {error}", config.dir.display()))?;
    let (store, upstream) = (Arc::new(store), Arc::new(Upstream::new()?));
    let maven = Maven::new(config.maven, store, upstream)?;
    // Before the line that says it listens: who reads that line may send the signal at once.
    let stop = |kind| signal(kind).map_err(|error| format!("signals: {error}"));
    let (mut terminate, mut interrupt) = (stop(SignalKind::terminate())?, stop(SignalKind::interrupt())?);
    let listener = TcpListener::bind(config.listen).await.map_err(|error| format!("{}: {error}", config.listen))?;
    let address = listener.local_addr().map_err(|error| error.to_string())?;
    if let Some(keys) = keys.clone() {
        tokio::spawn(async move { keys.follow().await });
    }
    println!("listening on http://{address}");

    let server = Arc::new(Server { keys, maven });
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
        let who = asker(tokens.as_deref(), &request);
        let response = if path == "/healthz" {
            answer::text(StatusCode::OK, "ok\n".to_owned())
        } else if who.refusal().is_some() {
            refuse(&who)
        } else if method != Method::GET && method != Method::HEAD {
            let mut response = answer::text(StatusCode::METHOD_NOT_ALLOWED, "only GET and HEAD\n".to_owned());
            response.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
            response
        } else {
            self.file(&request, &path).await.unwrap_or_else(|fail| {
                if !matches!(fail, Fail::Missing) {
                    eprintln!("muztazh: {path}: {fail}");
                }
                answer::text(fail.status(), format!("{fail}\n"))
            })
        };
        if path != "/healthz" {
            let cache = response.headers().get("x-cache").and_then(|v| v.to_str().ok()).unwrap_or("-");
            let (status, ms) = (response.status().as_u16(), start.elapsed().as_millis());
            // The path as Debug: a client must not write lines of its own into the log.
            println!("{method} {path:?} {status} {cache} {ms} ms {}", name(&who));
        }
        response
    }

    async fn file(&self, request: &Request<Incoming>, path: &str) -> Result<Response<Body>, Fail> {
        let path = path.strip_prefix("/maven/").ok_or(Fail::Missing)?;
        let found = self.maven.get(path, answer::whole(request.method(), request.headers())).await?;
        // A cache between here and the client knows nothing of tokens.
        answer::file(request.method(), request.headers(), found, self.keys.is_none()).await
    }
}

fn asker<'a>(tokens: Option<&'a Tokens>, request: &Request<Incoming>) -> Who<'a> {
    let Some(tokens) = tokens else { return Who::Client("anyone") };
    let sha256 = request.headers().get("authorization").and_then(|value| asked_with(value.to_str().ok()?));
    sha256.map_or(Who::Unknown, |sha256| tokens.who(&sha256, auth::today()))
}

/// For the log.
fn name(who: &Who<'_>) -> String {
    match who {
        Who::Client(name) => (*name).to_owned(),
        Who::Ended(name, _) => format!("{name} (ended)"),
        Who::Unknown => "-".to_owned(),
    }
}

fn refuse(who: &Who<'_>) -> Response<Body> {
    let mut response = answer::text(StatusCode::UNAUTHORIZED, who.refusal().unwrap_or_default());
    for scheme in ASK_FOR_TOKEN {
        response.headers_mut().append(header::WWW_AUTHENTICATE, HeaderValue::from_static(scheme));
    }
    response
}
