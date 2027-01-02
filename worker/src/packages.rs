//! What is behind Cloudflare's cache: answers from R2, and has a Durable Object fetch what isn't there.

use std::collections::HashSet;
use std::pin::pin;

use futures_util::future::{Either, join, ready, select};
use muztazh_tokens::sha256;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::{JsFuture, future_to_promise};
use web_sys::{Request, Response, Url};

use crate::answer::{FOR_EVER, IS, SECONDS, X_CACHE, changed, for_now, for_now_and_meanwhile, kept, passing, short};
use crate::asked::{Asked, Is};
use crate::cargo;
use crate::cloudflare::{Context, Env, Kept, hash_of, within};
use crate::download;
use crate::fail::Fail;
use crate::file::{Opened, open, pass_on};
use crate::hold::{self, Good, Hold};
use crate::maven::{self, Kind, Repo, Sum};
use crate::one::{MAX_INDEX, NEWEST, file_key, index_key};
use crate::publisher::{self, BY, KEPT, Publishers};
use crate::upstream::{length, read};
use crate::versions::{noted, versions, without};

/// What came of looking for something.
enum Found<T> {
    Here(T),
    /// Its registry has no such file. This is good for so many seconds, and was come by like that.
    Missing(String, String),
    /// Another repository has it. So many seconds that is good, and it was come by like that.
    In(Repo, String, String),
}

/// What changes, as it is in R2.
struct Current {
    kept: Kept,
    seconds: String,
    source: String,
    /// Who published versions of a crate, as far as that is known.
    by: Publishers,
    /// For how many seconds more it may be given out while the new one is asked for.
    meanwhile: f64,
}

/// Milliseconds until an answer has to begin. Clients give up after about 30 seconds, and the list
/// of tokens may have taken 3 before.
const WAIT: u32 = 26_000;
/// Milliseconds that the check of an index is waited for if there is one in R2. A Durable Object with a copy that isn't too
/// old answers after 5 seconds.
const WAIT_INDEX: u32 = 6_000;
/// Seconds that an index is good for while it isn't known who published a version in it.
const NOT_KNOWN: f64 = 10.0;

pub(crate) async fn package(request: &Request, env: &Env, context: &Context) -> Result<Response, Fail> {
    let late = || Fail::Upstream(format!("nothing came in {} s", WAIT / 1000));
    within(WAIT, look_for(request, env, context)).await?.ok_or_else(late)?
}

async fn look_for(request: &Request, env: &Env, context: &Context) -> Result<Response, Fail> {
    let asked = Asked::read(&Url::new(&request.url())?.pathname()).ok_or(Fail::Missing)?;
    let head = request.method() == "HEAD";
    match &asked {
        Asked::Cargo(cargo) => match crate_file(env, context, head, &asked, cargo).await? {
            Found::Here(response) => Ok(response),
            Found::Missing(..) => Err(Fail::Missing),
            Found::In(repo, ..) => Err(Fail::Internal(format!("{} is in {}", asked.path(), repo.name()))),
        },
        Asked::Maven(maven) => in_repositories(env, head, maven.clone()).await,
        Asked::Download(download) => {
            let (key, kind) = (&download.key(), download::content_type(&download.path));
            let found = if download.is_file() {
                file(env, head, &asked, key, kind, FOR_EVER).await?
            } else {
                index(env, head, &asked, key, kind).await?
            };
            match found {
                Found::Here(response) => Ok(response),
                Found::Missing(..) => Err(Fail::Missing),
                Found::In(repo, ..) => Err(Fail::Internal(format!("{} is in {}", asked.path(), repo.name()))),
            }
        }
    }
}

async fn crate_file(env: &Env, context: &Context, head: bool, asked: &Asked, cargo: &cargo::Asked) -> Result<Found<Response>, Fail> {
    match cargo {
        cargo::Asked::Index(name) => Ok(match current_crate(env, head, asked, name).await? {
            Found::Here(found) => Found::Here(crate_index(env, context, head, name, found).await?),
            Found::Missing(seconds, source) => Found::Missing(seconds, source),
            Found::In(repo, seconds, source) => Found::In(repo, seconds, source),
        }),
        cargo::Asked::File { sha256, .. } => file(env, head, asked, &file_key(sha256), GZIP, FOR_EVER).await,
        cargo::Asked::Version { name, version } => {
            let of = |sha256: &str| {
                let (name, version, sha256) = (name.clone(), version.clone(), sha256.to_owned());
                (file_key(&sha256), Asked::Cargo(cargo::Asked::File { name, version, sha256 }))
            };
            // A version can be taken back, so this isn't for ever, and the index that names it may not be an old one.
            let (hold, line) = join(Hold::now(env), current_line(env, name, version, "")).await;
            let (hold, good, mut line) = (hold?, Good::read(env)?, line?);
            if line.1.is_some_and(|seconds| good.is_due_soon(seconds)) {
                if hold.as_ref().is_none_or(|hold| hold.names_crate(name)) {
                    line = current_line(env, name, version, "?soon").await?;
                } else {
                    // For who asks next. So an index that is asked for often is never due.
                    let (env, index) = (env.clone(), Asked::Cargo(cargo::Asked::Index(name.to_ascii_lowercase())));
                    context.go_on(&future_to_promise(async move {
                        // The Durable Object writes into the log why not.
                        let _ = see_to(&env, &index, "?soon").await;
                        Ok(JsValue::UNDEFINED)
                    }));
                }
            }
            let (line, seconds) = line;
            // It may be published again with another file, too. That one is held, so nobody asks for it yet, and meanwhile the old
            // one will do while this is looked up again.
            let keep = &seconds.map_or_else(
                || for_now("300"),
                |seconds| {
                    // No longer than the index is good: with the time that it was here before, that is an hour.
                    let now = seconds.min(300.0);
                    let meanwhile = hold.map_or(0.0, |hold| hold.meanwhile_file(name, line.pubtime.as_deref()));
                    for_now_and_meanwhile(&format!("{now:.0}"), meanwhile.min(seconds - now))
                },
            );
            let sha256 = line.cksum;
            let (key, asked) = of(&sha256);
            let got = file(env, head, &asked, &key, GZIP, keep).await;
            if !matches!(got, Err(Fail::Upstream(_))) {
                return got;
            }
            // Then the index here is older than the file.
            let newer = line_of(env, name, version, "?now").await?.cksum;
            if newer == sha256 {
                return got;
            }
            let (key, asked) = of(&newer);
            file(env, head, &asked, &key, GZIP, &for_now("300")).await
        }
    }
}

/// For how many seconds a file is good that may have to be deleted.
const MAY_GO: &str = "3600";
const GZIP: &str = "application/gzip";

/// An index file, with the versions marked that are held. Who published them is asked meanwhile, for the next answer: a
/// build asks for hundreds of indexes, and what is new in most of them is somebody else's.
async fn crate_index(env: &Env, context: &Context, head: bool, name: &str, found: Current) -> Result<Response, Fail> {
    let Current { kept: found, seconds, source, by, meanwhile } = found;
    let hold = Hold::now(env).await?.filter(|hold| found.note(NEWEST).is_none_or(|newest| hold.is_new(&newest)));
    let etag = found.etag().trim_end_matches('"').to_owned();
    let Some(hold) = hold else { return Ok(kept(&found, "text/plain", &for_now_and_meanwhile(&seconds, meanwhile), &source)?) };
    let mut text = content(&with_content(env, head, &index_key(name), found).await?).await?;
    let odd = |why: String| Fail::Internal(format!("the index of {name} in R2: {why}"));
    let is_held = |line: &cargo::Line| hold.has("cargo", &line.name, &line.vers, line.pubtime.as_deref());
    let (mut ours, mut all_known) = (HashSet::new(), true);
    if hold.asks_who() {
        let mut new = cargo::which(&text, is_held).map_err(odd)?;
        // The others stay held: nobody would remember the answer about so many.
        new.drain(..new.len().saturating_sub(KEPT));
        let missing: Vec<_> = new.iter().filter(|line| by.of(&line.cksum).is_none()).collect();
        all_known = missing.is_empty();
        if !all_known {
            let (env, name, query) = (env.clone(), name.to_owned(), publisher::query(missing.into_iter()));
            context.go_on(&future_to_promise(async move {
                publishers(&env, &name, &query, WAIT).await;
                Ok(JsValue::UNDEFINED)
            }));
        }
        ours = new.into_iter().map(|line| line.cksum).filter(|sha256| by.of(sha256).is_some_and(|by| hold.is_from(by))).collect();
    }
    let marked = cargo::mark(&mut text, |line| is_held(line) && !ours.contains(&line.cksum)).map_err(odd)?;
    // Whoever waits for one of these may get a line for it on the list, and what comes next from our own is wanted at once.
    let is_quiet = marked.is_empty() && ours.is_empty();
    let seconds = if is_quiet { seconds } else { Good::read(env)?.at_most(&seconds) };
    let seconds = if all_known { seconds } else { hold::at_most(&seconds, NOT_KNOWN) };
    // With others marked it is another file.
    let etag = format!("{etag}-{}\"", &sha256(&marked.join(" "))[..16]);
    let meanwhile = if is_quiet && all_known { meanwhile } else { 0.0 };
    Ok(changed(&text, head, &etag, "text/plain", &for_now_and_meanwhile(&seconds, meanwhile), &source)?)
}

/// Who published the versions of a crate that a `publisher::query` names, as far as that is known after so many milliseconds.
pub(crate) async fn publishers(env: &Env, name: &str, query: &str, wait: u32) -> Publishers {
    let index = Asked::Cargo(cargo::Asked::Index(name.to_ascii_lowercase()));
    // The Durable Object goes on by itself, and writes into the log why not. A version that is held can wait.
    match within(wait, see_to(env, &index, query)).await {
        Ok(Some(Ok(said))) => said.by,
        _ => Publishers::default(),
    }
}

/// What a `HEAD` didn't ask for.
async fn with_content(env: &Env, head: bool, key: &str, found: Kept) -> Result<Kept, Fail> {
    if !head {
        return Ok(found);
    }
    env.files().get(key).await?.ok_or_else(|| Fail::Internal(format!("{key} is gone from R2")))
}

/// The versions in a list that are held now, by what was noted when it was fetched.
async fn held_in(env: &Env, list: &maven::Asked, found: &Kept) -> Result<Vec<String>, Fail> {
    let (Some(new), Some((name, _)), Some(hold)) = (found.note(NEWEST), list.package(), Hold::now(env).await?) else {
        return Ok(Vec::new());
    };
    let too_new = noted(&new).filter(|(version, at)| hold.has("maven", &name, version, Some(at)));
    Ok(too_new.map(|(version, _)| version.to_owned()).collect())
}

/// A list of versions without those that are held.
async fn less(found: &Kept, held: &[String]) -> Result<String, Fail> {
    let text = content(found).await?;
    let text = maven::check(&text).map_err(|why| Fail::Internal(format!("in R2: {why}")))?;
    Ok(without(text, |version| held.iter().any(|held| held == version)))
}

async fn maven_list(env: &Env, head: bool, list: &maven::Asked, kind: &str, found: Current) -> Result<Response, Fail> {
    let Current { kept: found, seconds, source, .. } = found;
    let too_new = held_in(env, list, &found).await?;
    if too_new.is_empty() {
        return Ok(kept(&found, kind, &for_now(&seconds), &source)?);
    }
    // Without others it is another file.
    let etag = format!("{}-{}\"", found.etag().trim_end_matches('"'), &sha256(&too_new.join(" "))[..16]);
    let text = less(&with_content(env, head, &list.key(), found).await?, &too_new).await?;
    Ok(changed(text.as_bytes(), head, &etag, kind, &for_now(&seconds), &source)?)
}

async fn in_repositories(env: &Env, head: bool, mut asked: maven::Asked) -> Result<Response, Fail> {
    let (mut old, mut good_for) = (false, u32::MAX);
    for _ in 0..2 {
        match in_one(env, head, &asked).await? {
            Found::Here(response) => {
                if old {
                    response.headers().set(X_CACHE, "stale")?;
                }
                return Ok(response);
            }
            // Kept in the cache too, unlike an error: a build asks one repository after another for each package. No longer
            // than the first is sure to send on: it may have the file itself by then.
            Found::Missing(seconds, source) => {
                let seconds = seconds.parse().unwrap_or(0).min(good_for).to_string();
                return Ok(short(404, "not found\n", &for_now(&seconds), if old { "stale" } else { &source })?);
            }
            Found::In(repo, seconds, source) => {
                (old, good_for) = (source == "stale", seconds.parse().unwrap_or(0));
                asked.repo = repo;
            }
        }
    }
    Err(Fail::Upstream(format!("{}: sent on more than once", asked.path())))
}

async fn in_one(env: &Env, head: bool, maven: &maven::Asked) -> Result<Found<Response>, Fail> {
    let (asked, kind) = (&Asked::Maven(maven.clone()), maven::content_type(&maven.path));
    match maven.kind {
        Kind::File => file(env, head, asked, &maven.key(), kind, FOR_EVER).await,
        Kind::Metadata => Ok(match current(env, head, asked, &maven.key()).await? {
            Found::Here(found) => Found::Here(maven_list(env, head, maven, kind, found).await?),
            Found::Missing(seconds, source) => Found::Missing(seconds, source),
            Found::In(repo, seconds, source) => Found::In(repo, seconds, source),
        }),
        Kind::Sum(sum) => {
            // Of the file here, so that the two fit. Without it, the checksum its repository has is passed on.
            match sum_here(env, maven.of(), sum).await? {
                Some(hex) => Ok(Found::Here(short(200, &hex, FOR_EVER, "hit")?)),
                None => index(env, head, asked, &maven.key(), kind).await,
            }
        }
        Kind::MetadataSum(sum) => {
            let of = maven.of();
            Ok(match current(env, false, &Asked::Maven(of.clone()), &of.key()).await? {
                Found::Here(Current { kept, seconds, source, .. }) => {
                    // Of the list as it is given out.
                    let too_new = held_in(env, &of, &kept).await?;
                    let hex = if too_new.is_empty() {
                        hash(&kept, sum).await?
                    } else {
                        let text = Response::new_with_opt_str(Some(&less(&kept, &too_new).await?))?;
                        let gone = || Fail::Internal("a text without content".to_owned());
                        hash_of(sum.algorithm(), &text.body().ok_or_else(gone)?).await?
                    };
                    Found::Here(short(200, &hex, &for_now(&seconds), &source)?)
                }
                Found::Missing(seconds, source) => Found::Missing(seconds, source),
                Found::In(repo, seconds, source) => Found::In(repo, seconds, source),
            })
        }
    }
}

/// A checksum of a file that is here, from the repository asked or the one it is known to send on to.
async fn sum_here(env: &Env, mut of: maven::Asked, sum: Sum) -> Result<Option<String>, Fail> {
    let mut found = env.files().head(&of.key()).await?;
    if found.is_none() && of.repo == Repo::Plugins {
        match see_to(env, &Asked::Maven(of.clone()), "?known").await {
            Ok(Said { is: Is::In(repo), .. }) => of.repo = repo,
            Ok(_) | Err(Fail::Missing) => return Ok(None),
            Err(fail) => return Err(fail),
        }
        found = env.files().head(&of.key()).await?;
    }
    let Some(found) = found else { return Ok(None) };
    if let Some(hex) = found.note(sum.name()) {
        return Ok(Some(hex));
    }
    match env.files().get(&of.key()).await? {
        Some(kept) => hash(&kept, sum).await.map(Some),
        None => Ok(None),
    }
}

async fn hash(kept: &Kept, sum: Sum) -> Result<String, Fail> {
    let content = kept.body().ok_or_else(|| Fail::Internal("R2 gave no content".to_owned()))?;
    Ok(hash_of(sum.algorithm(), &content).await?)
}

/// Where a Durable Object says that something is, how that was come by, and for how many seconds it is good.
struct Said {
    is: Is,
    source: String,
    seconds: String,
    by: Publishers,
}

/// Has a Durable Object see to it that something is in R2, if there is such a thing.
async fn see_to(env: &Env, asked: &Asked, query: &str) -> Result<Said, Fail> {
    let said = env.ask_one(&asked.path(), query).await?;
    let header = |name: &str| said.headers().get(name).map(Option::unwrap_or_default);
    if said.status() == 204 {
        let is = header(IS)?;
        let is = Is::read(&is).ok_or_else(|| Fail::Internal(format!("{}: a Durable Object says {is:?}", asked.path())))?;
        return Ok(Said { is, source: header(X_CACHE)?, seconds: header(SECONDS)?, by: Publishers::read(&header(BY)?) });
    }
    let text = JsFuture::from(said.text()?).await?.as_string().unwrap_or_default();
    let why = text.trim_end().split_once(": ").map_or("", |(_, why)| why).to_owned();
    Err(match said.status() {
        404 => Fail::Missing,
        403 => Fail::Refused(text.trim_end().to_owned()),
        502 => Fail::Upstream(why),
        _ => Fail::Internal(why),
    })
}

/// A crate's index. One with a line on the list of what is let through, or from a publisher on it, is good for less long:
/// what is new in it is wanted now. The list is read meanwhile, so that nobody waits for it first.
async fn current_crate(env: &Env, head: bool, asked: &Asked, name: &str) -> Result<Found<Current>, Fail> {
    let key = &index_key(name);
    let (hold, found) = join(Hold::now(env), current_from(env, head, asked, key, &["?meanwhile", "?now"])).await;
    let (hold, mut found, good) = (hold?, found?, Good::read(env)?);
    let is_ours = |hold: &Hold| matches!(&found, Found::Here(new) if new.by.all().any(|by| hold.is_from(by)));
    let is_named = hold.as_ref().is_some_and(|hold| hold.names_crate(name) || is_ours(hold));
    let is_wanted_now = is_named || hold.is_none();
    if let Found::Here(old) = &found
        && old.source == "old"
        // Who waits for a version that is held may get it at once, too.
        && (is_wanted_now || old.kept.note(NEWEST).is_none_or(|newest| hold.as_ref().is_some_and(|hold| hold.is_new(&newest))))
    {
        found = current(env, head, asked, key).await?;
    }
    if is_named
        && let Found::Here(old) = &found
        && old.source == "hit"
        && good.less(&old.seconds) == "0"
    {
        found = current_from(env, head, asked, key, &["?soon", "?now"]).await?;
    }
    if is_named
        && let Found::Here(new) = &mut found
        // Of a registry that is down the Durable Object says when it may be asked again.
        && new.source != "stale"
    {
        new.seconds = good.less(&new.seconds);
    }
    if let (Found::Here(new), Some(hold)) = (&mut found, &hold)
        && !is_named
        && !matches!(&*new.source, "stale" | "old")
    {
        new.meanwhile = hold.meanwhile();
    }
    Ok(found)
}

/// What changes, once it is current.
async fn current(env: &Env, head: bool, asked: &Asked, key: &str) -> Result<Found<Current>, Fail> {
    // The second time only if it is gone from R2, which the Durable Object doesn't look for.
    current_from(env, head, asked, key, &["", "?now"]).await
}

async fn current_from(env: &Env, head: bool, asked: &Asked, key: &str, queries: &[&str]) -> Result<Found<Current>, Fail> {
    for query in queries {
        let Said { is, source, seconds, by } = see_to(env, asked, query).await?;
        match is {
            Is::Here => {}
            Is::Missing => return Ok(Found::Missing(seconds, source)),
            Is::In(repo) => return Ok(Found::In(repo, seconds, source)),
        }
        if let Some(kept) = find(env, head, key).await? {
            return Ok(Found::Here(Current { kept, seconds, source, by, meanwhile: 0.0 }));
        }
    }
    Err(Fail::Internal(format!("{key} is gone from R2")))
}

async fn index(env: &Env, head: bool, asked: &Asked, key: &str, kind: &str) -> Result<Found<Response>, Fail> {
    Ok(match current(env, head, asked, key).await? {
        Found::Here(found) => Found::Here(kept(&found.kept, kind, &for_now(&found.seconds), &found.source)?),
        Found::Missing(seconds, source) => Found::Missing(seconds, source),
        Found::In(repo, seconds, source) => Found::In(repo, seconds, source),
    })
}

/// What never changes.
async fn file(env: &Env, head: bool, asked: &Asked, key: &str, kind: &str, keep: &str) -> Result<Found<Response>, Fail> {
    let mut source = "hit".to_owned();
    for _ in 0..2 {
        if let Some(found) = find(env, head, key).await? {
            // What nobody had a checksum for may turn out to be wrong, and a file on GitHub may be replaced under its tag. It is
            // deleted from R2 then, and has to end elsewhere too.
            let is_checked = Sum::ALL.iter().any(|sum| found.note(sum.name()).is_some());
            let keep = if is_checked && !asked.is_on_github() { keep } else { &for_now(MAY_GO) };
            return Ok(Found::Here(kept(&found, kind, keep, &source)?));
        }
        let said = see_to(env, asked, "");
        let Some(said) = within(env.milliseconds("SLOW_SECONDS", 8)?, said).await? else {
            // The Durable Object goes on, for who asks next.
            return arriving(env, head, asked, kind).await;
        };
        let said = said?;
        match said.is {
            Is::Here => source = said.source,
            Is::Missing => return Ok(Found::Missing(said.seconds, said.source)),
            Is::In(repo) => return Ok(Found::In(repo, said.seconds, said.source)),
        }
    }
    Err(Fail::Internal(format!("{key} is gone from R2")))
}

/// A file that takes long, straight from its registry: clients give up when nothing comes, and R2 has it only at its end.
async fn arriving(env: &Env, head: bool, asked: &Asked, kind: &str) -> Result<Found<Response>, Fail> {
    match open(env, asked, || (), |begun| async { Ok(begun) }).await {
        Ok(Opened::Here(begun)) => {
            if head {
                return Ok(Found::Here(passing(None, length(&begun.response)?, kind)?));
            }
            let (content, length) = pass_on(begun)?;
            Ok(Found::Here(passing(Some(&content), length, kind)?))
        }
        Ok(Opened::Moved(repo)) => Ok(Found::In(repo, "0".to_owned(), "miss".to_owned())),
        Err(fail) => Err(fail),
    }
}

async fn find(env: &Env, head: bool, key: &str) -> Result<Option<Kept>, JsValue> {
    if head { env.files().head(key).await } else { env.files().get(key).await }
}

/// All of an index in R2.
async fn content(kept: &Kept) -> Result<Vec<u8>, Fail> {
    let all = match kept.body() {
        Some(body) => read(&body, kept.size(), MAX_INDEX).await?,
        None => None,
    };
    all.ok_or_else(|| Fail::Internal("R2 gave no content, or too much".to_owned()))
}

/// What the index has about a version. An index that is in R2 will do however old it is, but for `?now` and `?soon`. A
/// version that isn't in it may be newer, so upstream is asked before the answer is no.
pub(crate) async fn line_of(env: &Env, name: &str, version: &str, query: &str) -> Result<cargo::Line, Fail> {
    Ok(line_and_seconds(env, name, version, query).await?.0)
}

/// By an index that isn't due, and for how many seconds more it isn't. Or, if nobody can say so now, by the one in R2 however
/// old it is.
async fn current_line(env: &Env, name: &str, version: &str, query: &str) -> Result<(cargo::Line, Option<f64>), Fail> {
    let mut asking = pin!(line_and_seconds(env, name, version, query));
    let why = match within(WAIT_INDEX, asking.as_mut()).await? {
        Some(Err(fail @ (Fail::Upstream(_) | Fail::Internal(_)))) => Some(fail),
        Some(got) => return got,
        None => None,
    };
    match (line_in_r2(env, name, version).await?, why) {
        (Some(line), _) => Ok((line, None)),
        (None, Some(fail)) => Err(fail),
        (None, None) => asking.await,
    }
}

async fn line_and_seconds(env: &Env, name: &str, version: &str, query: &str) -> Result<(cargo::Line, Option<f64>), Fail> {
    let index = &Asked::Cargo(cargo::Asked::Index(name.to_ascii_lowercase()));
    // At once, as mostly the index isn't due.
    let (asking, before) = (pin!(see_to(env, index, query)), pin!(line_in_r2(env, name, version)));
    let (said, before) = match select(asking, before).await {
        // R2 may hang, and if there is no such crate nobody has to wait for it.
        Either::Left((said, before)) => (said?, Either::Left(before)),
        Either::Right((before, asking)) => (asking.await?, Either::Right(ready(before))),
    };
    let good_for = |said: &Said| said.seconds.parse::<f64>().ok().filter(|_| said.source != "stale");
    let seconds = good_for(&said);
    // What was read before the check may be older than it.
    let is_new = seconds.is_none_or(|seconds| said.source != "hit" || Good::read(env).is_ok_and(|good| good.is_just_checked(seconds)));
    let line = if is_new { line_in_r2(env, name, version).await? } else { before.await? };
    if let Some(line) = line {
        return Ok((line, seconds));
    }
    if said.source == "hit" {
        let said = see_to(env, index, "?now").await?;
        if let Some(line) = line_in_r2(env, name, version).await? {
            return Ok((line, good_for(&said)));
        }
        return Err(not_in(name, version, &said.source));
    }
    Err(not_in(name, version, &said.source))
}

/// Why an index that was come by like that has no such version.
fn not_in(name: &str, version: &str, source: &str) -> Fail {
    if source == "stale" { Fail::Upstream(format!("{name} {version} isn't in the index kept here")) } else { Fail::Missing }
}

async fn line_in_r2(env: &Env, name: &str, version: &str) -> Result<Option<cargo::Line>, Fail> {
    let lower = name.to_ascii_lowercase();
    let Some(kept) = env.files().get(&index_key(&lower)).await? else { return Ok(None) };
    cargo::find(&content(&kept).await?, name, version).map_err(|why| Fail::Internal(format!("the index of {lower} in R2: {why}")))
}

/// What the list that a file's version is in says of it.
pub(crate) enum Listed {
    /// There is no list.
    Nowhere,
    Old,
    /// When it was published.
    New(String),
}

/// How new a file's version is, by what was noted with the list it is in. A version that isn't in its list yet is held:
/// nobody knows how new it is.
pub(crate) async fn listed(env: &Env, file: &maven::Asked) -> Result<Listed, Fail> {
    let (Some(list), Some((name, version))) = (file.list(), file.package()) else { return Ok(Listed::Nowhere) };
    let mut old = false;
    for query in ["", "?now"] {
        let said = match see_to(env, &Asked::Maven(list.clone()), query).await {
            Err(Fail::Missing) => return Ok(Listed::Nowhere),
            said => said?,
        };
        if said.is != Is::Here {
            return Ok(Listed::Nowhere);
        }
        old = said.source == "stale";
        let Some(kept) = env.files().get(&list.key()).await? else { continue };
        let text = content(&kept).await?;
        let text = maven::check(&text).map_err(|why| Fail::Internal(format!("{} in R2: {why}", list.key())))?;
        if versions(text).contains(&version) {
            let note = kept.note(NEWEST).unwrap_or_default();
            let at = noted(&note).find(|(new, _)| *new == version).map(|(_, at)| at.to_owned());
            return Ok(at.map_or(Listed::Old, Listed::New));
        }
    }
    if old {
        return Err(Fail::Upstream(format!("{name} {version} isn't in the list of versions kept here")));
    }
    Err(Fail::Refused(format!(
        "{name} {version} isn't in its list of versions yet, so nobody knows how new it is. muztazh holds new versions"
    )))
}
