//! What is behind Cloudflare's cache: answers from R2, and has a Durable Object fetch what isn't there.

use js_sys::Uint8Array;
use muztazh_tokens::hex;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Request, Response, Url};

use crate::answer::{FOR_EVER, IS, SECONDS, X_CACHE, for_now, kept, passing, short};
use crate::asked::{Asked, Is};
use crate::cargo;
use crate::cloudflare::{Env, Kept, hash, within};
use crate::fail::Fail;
use crate::file::{Opened, open, pass_on};
use crate::maven::{self, Kind, Repo};
use crate::one::{file_key, index_key};

/// What came of looking for something.
enum Found<T> {
    Here(T),
    /// Its registry has no such file. This is good for so many seconds, and was come by like that.
    Missing(String, String),
    In(Repo),
}

/// What changes, as it is in R2.
struct Current {
    kept: Kept,
    seconds: String,
    source: String,
}

pub(crate) async fn package(request: &Request, env: &Env) -> Result<Response, Fail> {
    let asked = Asked::read(&Url::new(&request.url())?.pathname()).ok_or(Fail::Missing)?;
    let head = request.method() == "HEAD";
    match &asked {
        Asked::Cargo(cargo) => match crate_file(env, head, &asked, cargo).await? {
            Found::Here(response) => Ok(response),
            Found::Missing(..) => Err(Fail::Missing),
            Found::In(repo) => Err(Fail::Internal(format!("{} is in {}", asked.path(), repo.name()))),
        },
        Asked::Maven(maven) => in_repositories(env, head, maven.clone()).await,
    }
}

async fn crate_file(env: &Env, head: bool, asked: &Asked, cargo: &cargo::Asked) -> Result<Found<Response>, Fail> {
    match cargo {
        cargo::Asked::Index(name) => index(env, head, asked, &index_key(name), "text/plain").await,
        cargo::Asked::File { sha256, .. } => file(env, head, asked, &file_key(sha256), GZIP, FOR_EVER).await,
        cargo::Asked::Version { name, version } => {
            // A version can be deleted and published again with another file, so the answer is as good as the index.
            let keep = &for_now("300");
            let of = |sha256: &str| {
                let (name, version, sha256) = (name.clone(), version.clone(), sha256.to_owned());
                (file_key(&sha256), Asked::Cargo(cargo::Asked::File { name, version, sha256 }))
            };
            let sha256 = checksum(env, name, version, "").await?;
            let (key, asked) = of(&sha256);
            let got = file(env, head, &asked, &key, GZIP, keep).await;
            if !matches!(got, Err(Fail::Upstream(_))) {
                return got;
            }
            // Then the index here is older than the file.
            let newer = checksum(env, name, version, "?now").await?;
            if newer == sha256 {
                return got;
            }
            let (key, asked) = of(&newer);
            file(env, head, &asked, &key, GZIP, keep).await
        }
    }
}

const GZIP: &str = "application/gzip";

async fn in_repositories(env: &Env, head: bool, mut asked: maven::Asked) -> Result<Response, Fail> {
    for _ in 0..2 {
        match in_one(env, head, &asked).await? {
            Found::Here(response) => return Ok(response),
            // Kept in the cache too, unlike an error: a build asks one repository after another for each package.
            Found::Missing(seconds, source) => return Ok(short(404, "not found\n", &for_now(&seconds), &source)?),
            Found::In(repo) => asked.repo = repo,
        }
    }
    Err(Fail::Upstream(format!("{}: sent on more than once", asked.path())))
}

async fn in_one(env: &Env, head: bool, maven: &maven::Asked) -> Result<Found<Response>, Fail> {
    let (asked, kind) = (&Asked::Maven(maven.clone()), maven::content_type(&maven.path));
    match maven.kind {
        Kind::File => file(env, head, asked, &maven.key(), kind, FOR_EVER).await,
        Kind::Metadata => index(env, head, asked, &maven.key(), kind).await,
        Kind::Sum(sum) => {
            // Of the file here, so that the two fit. Without it, the checksum its repository has is passed on.
            let here = env.files().head(&maven.of().key()).await?;
            if let Some(hex) = here.and_then(|kept| kept.note(sum.name())) {
                return Ok(Found::Here(short(200, &hex, FOR_EVER, "hit")?));
            }
            index(env, head, asked, &maven.key(), kind).await
        }
        Kind::MetadataSum(sum) => {
            let of = maven.of();
            Ok(match current(env, false, &Asked::Maven(of.clone()), &of.key()).await? {
                Found::Here(Current { kept, seconds, source }) => {
                    let hash = hash(sum.algorithm(), &kept.bytes().await?).await?;
                    let hex = hex(&Uint8Array::new(&hash).to_vec());
                    Found::Here(short(200, &hex, &for_now(&seconds), &source)?)
                }
                Found::Missing(seconds, source) => Found::Missing(seconds, source),
                Found::In(repo) => Found::In(repo),
            })
        }
    }
}

/// Where a Durable Object says that something is, how that was come by, and for how many seconds it is good.
struct Said {
    is: Is,
    source: String,
    seconds: String,
}

/// Has a Durable Object see to it that something is in R2, if there is such a thing.
async fn see_to(env: &Env, asked: &Asked, query: &str) -> Result<Said, Fail> {
    let said = env.ask_one(&asked.path(), query).await?;
    let header = |name: &str| said.headers().get(name).map(Option::unwrap_or_default);
    if said.status() == 204 {
        let is = header(IS)?;
        let is = Is::read(&is).ok_or_else(|| Fail::Internal(format!("{}: a Durable Object says {is:?}", asked.path())))?;
        return Ok(Said { is, source: header(X_CACHE)?, seconds: header(SECONDS)? });
    }
    let text = JsFuture::from(said.text()?).await?.as_string().unwrap_or_default();
    let why = text.trim_end().split_once(": ").map_or("", |(_, why)| why).to_owned();
    Err(match said.status() {
        404 => Fail::Missing,
        502 => Fail::Upstream(why),
        _ => Fail::Internal(why),
    })
}

/// What changes, once it is current.
async fn current(env: &Env, head: bool, asked: &Asked, key: &str) -> Result<Found<Current>, Fail> {
    // The second time only if it is gone from R2, which the Durable Object doesn't look for.
    for query in ["", "?now"] {
        let Said { is, source, seconds } = see_to(env, asked, query).await?;
        match is {
            Is::Here => {}
            Is::Missing => return Ok(Found::Missing(seconds, source)),
            Is::In(repo) => return Ok(Found::In(repo)),
        }
        if let Some(kept) = find(env, head, key).await? {
            return Ok(Found::Here(Current { kept, seconds, source }));
        }
    }
    Err(Fail::Internal(format!("{key} is gone from R2")))
}

async fn index(env: &Env, head: bool, asked: &Asked, key: &str, kind: &str) -> Result<Found<Response>, Fail> {
    Ok(match current(env, head, asked, key).await? {
        Found::Here(found) => Found::Here(kept(&found.kept, kind, &for_now(&found.seconds), &found.source)?),
        Found::Missing(seconds, source) => Found::Missing(seconds, source),
        Found::In(repo) => Found::In(repo),
    })
}

/// What never changes.
async fn file(env: &Env, head: bool, asked: &Asked, key: &str, kind: &str, keep: &str) -> Result<Found<Response>, Fail> {
    let mut source = "hit".to_owned();
    for _ in 0..2 {
        if let Some(found) = find(env, head, key).await? {
            return Ok(Found::Here(kept(&found, kind, keep, &source)?));
        }
        let said = see_to(env, asked, "");
        let said = if head {
            said.await?
        } else {
            match within(env.milliseconds("SLOW_SECONDS", 8)?, said).await? {
                Some(said) => said?,
                // The Durable Object goes on, for who asks next.
                None => return arriving(env, asked, kind).await,
            }
        };
        match said.is {
            Is::Here => source = said.source,
            Is::Missing => return Ok(Found::Missing(said.seconds, said.source)),
            Is::In(repo) => return Ok(Found::In(repo)),
        }
    }
    Err(Fail::Internal(format!("{key} is gone from R2")))
}

/// A file that takes long, straight from its registry: clients give up when nothing comes, and R2 has it only at its end.
async fn arriving(env: &Env, asked: &Asked, kind: &str) -> Result<Found<Response>, Fail> {
    match open(env, asked, |begun| async { Ok(begun) }).await {
        Ok(Opened::Here(begun)) => {
            let (content, length) = pass_on(begun)?;
            Ok(Found::Here(passing(&content, length, kind)?))
        }
        Ok(Opened::Moved(repo)) => Ok(Found::In(repo)),
        Err(fail) => Err(fail),
    }
}

async fn find(env: &Env, head: bool, key: &str) -> Result<Option<Kept>, JsValue> {
    if head { env.files().head(key).await } else { env.files().get(key).await }
}

/// The SHA-256 the index has for a version. An index that is in R2 will do however old it is, but for `?now`. A version
/// that isn't in it may be newer, so upstream is asked before the answer is no.
async fn checksum(env: &Env, name: &str, version: &str, query: &str) -> Result<String, Fail> {
    let lower = name.to_ascii_lowercase();
    let look = async || {
        let Some(kept) = env.files().get(&index_key(&lower)).await? else { return Ok(None) };
        let text = kept.text().await?.as_string().unwrap_or_default();
        cargo::sha256(text.as_bytes(), name, version).map_err(|why| Fail::Internal(format!("the index of {lower} in R2: {why}")))
    };
    if query.is_empty()
        && let Some(sha256) = look().await?
    {
        return Ok(sha256);
    }
    let said = see_to(env, &Asked::Cargo(cargo::Asked::Index(lower.clone())), "?now").await?;
    match look().await? {
        Some(sha256) => Ok(sha256),
        None if said.source == "stale" => Err(Fail::Upstream(format!("{name} {version} isn't in the index kept here"))),
        None => Err(Fail::Missing),
    }
}
