//! Files that never change: where a registry has one, and which checksum it must have. Both who puts it into R2 and who
//! passes it on begin here.

use std::cell::Cell;
use std::collections::VecDeque;
use std::future::Future;

use js_sys::{Reflect, Uint8Array};
use muztazh_tokens::{base64, hex};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{ReadableStream, ReadableStreamDefaultReader, Response, WritableStream, WritableStreamDefaultWriter, console};

use crate::asked::Asked;
use crate::cargo;
use crate::cloudflare::{DigestStream, Env, FixedLengthStream, now, within};
use crate::download::{self, To};
use crate::fail::{Fail, said};
use crate::hold::{self, Hold, seconds};
use crate::maven::{self, Repo, Sum, plugin_file};
use crate::packages::{Listed, line_of, listed, publishers};
use crate::publisher::Publishers;
use crate::upstream::{self, Got, Known, body, length};
use crate::versions::STAGED;

/// The largest file taken.
const MAX_FILE: f64 = 2.0 * 1024.0 * 1024.0 * 1024.0;
/// The largest checksum file. Real ones are far smaller.
pub(crate) const MAX_SUM: u32 = 4 << 10;
/// Seconds after a version is let out on Central within which Google's copy has its files, most of the time.
const COPIED: f64 = 48.0 * 3600.0;
/// Milliseconds all of a file may take, but for the time that its size gives it.
const WAIT_FILE: u32 = 120_000;
/// How many addresses a download is looked for at: Gradle's sends on to GitHub, and that to where it has the file.
const HOPS: usize = 4;
/// Milliseconds that a file waits for who published its version. The client may have waited 8 seconds for this before, and
/// gets its answer after 26 at most.
const WAIT_WHO: u32 = 15_000;
/// Milliseconds a checksum file may take.
const WAIT_SUM: u32 = 10_000;
/// Milliseconds without a byte, after which a file that is passed on is given up.
const WAIT_MORE: u32 = 60_000;
/// The last bytes of a file, sent only once all of it was right.
const BACK: u32 = 64 << 10;

/// A file that has begun to come, and what it must be.
pub(crate) struct Begun {
    pub(crate) url: String,
    pub(crate) response: Response,
    /// `None` if nobody says.
    pub(crate) sum: Option<(Sum, String)>,
}

pub(crate) enum Opened<T> {
    Here(T),
    Moved(Repo),
}

/// Asks for a file, and returns what `with` makes of it. Calls `coming` as soon as a registry sends one, which is before
/// its checksum is known.
pub(crate) async fn open<T, F: Future<Output = Result<T, Fail>>>(
    env: &Env,
    asked: &Asked,
    coming: impl Fn(),
    with: impl Fn(Begun) -> F,
) -> Result<Opened<T>, Fail> {
    match asked {
        Asked::Cargo(cargo::Asked::File { name, version, sha256 }) => {
            not_held(env, name, version, sha256).await?;
            let base = env.base("CARGO_FILES", "https://static.crates.io/crates")?;
            let url = format!("{base}/{name}/{name}-{}.crate", version.replace('+', "%2B"));
            known(&url, sha256, coming, with, async |_| Ok(())).await.map(Opened::Here)
        }
        Asked::Maven(asked) if asked.kind == maven::Kind::File => in_repository(env, asked, coming, with).await,
        Asked::Download(asked) if asked.is_file() => downloaded(env, asked, coming, with).await.map(Opened::Here),
        _ => Err(Fail::Missing),
    }
}

/// Refuses a version that is too new. Only before its file is fetched: what is in R2 was let through once.
/// A file that the index doesn't name isn't there: how old it is, nobody knows, and it may have been taken back.
async fn not_held(env: &Env, name: &str, version: &str, sha256: &str) -> Result<(), Fail> {
    let Some(hold) = Hold::now(env).await? else { return Ok(()) };
    // By an index that isn't an hour old, which it may be for who only looks for versions.
    let mut line = line_of(env, name, version, "?soon").await?;
    if line.cksum != sha256 {
        // It may have been published again since.
        line = line_of(env, name, version, "?now").await?;
    }
    if line.cksum != sha256 {
        return Err(Fail::Upstream(format!("{name} {version}: the index names another file")));
    }
    let Some(published) = line.pubtime.clone().filter(|at| hold.has("cargo", name, version, Some(at))) else { return Ok(()) };
    let refusal = hold.refusal(name, version, &published);
    if !hold.asks_who() {
        return Err(refusal);
    }
    match publishers(env, name, &[line], Publishers::default(), WAIT_WHO).await.of(sha256) {
        Some(by) if hold.is_from(by) => Ok(()),
        Some(_) => Err(refusal),
        // It may be one of those let through: to be tried again, and no answer for good.
        None => Err(Fail::Upstream(format!("crates.io doesn't say now who published it, and {refusal}"))),
    }
}

/// Refuses a file of Maven's that is too new. Central's has the date of its upload, which may be long before it was let out,
/// or in Google's copy that of the copying, some hours after. So there its version's list decides, or the list would offer a
/// version whose files are refused. The file's own date counts beyond `COPIED`, as the list may have missed a new version,
/// and where there is no list.
async fn old_enough(env: &Env, hold: Option<&Hold>, asked: &maven::Asked, response: &Response) -> Result<(), Fail> {
    let (Some(hold), Some(uploaded)) = (hold, hold::published(response)?) else { return Ok(()) };
    let own = || hold.check(asked, Some(&uploaded));
    let by_list = |at: f64| at - COPIED <= hold.after() && now() / 1000.0 - at < STAGED;
    let done = if asked.repo != Repo::Central || hold.lets_through(asked) || !seconds(&uploaded).is_some_and(by_list) {
        own()
    } else {
        match listed(env, asked).await {
            Ok(Listed::New(published)) => hold.check(asked, Some(&published)),
            Ok(Listed::Old) => Ok(()),
            Ok(Listed::Nowhere) => own(),
            Err(fail) => Err(fail),
        }
    };
    if done.is_err() {
        drop_rest(response).await;
    }
    done
}

/// Has the rest of an answer not sent.
async fn drop_rest(response: &Response) {
    if let Some(body) = response.body() {
        // It may be over already.
        let _ = JsFuture::from(body.cancel()).await;
    }
}

/// When a file was uploaded, or `None` if there is none, or its registry doesn't say.
pub(crate) async fn uploaded_at(env: &Env, asked: &maven::Asked) -> Result<Option<String>, Fail> {
    let nothing = Known::default();
    let look = async |url: &str| {
        // Once: whoever asks for a list's dates tries all of it again.
        let got = upstream::once(url, &nothing, WAIT_SUM, |got| async move {
            let response = match got {
                Got::Moved(to) => return Ok(Err(to)),
                got => got.file(url)?,
            };
            drop_rest(&response).await;
            Ok(Ok(hold::published(&response)?))
        });
        match got.await {
            Err(Fail::Missing) => Ok(Ok(None)),
            got => got,
        }
    };
    let to = match look(&asked.url(env)?).await? {
        Ok(at) => return Ok(at),
        Err(to) => to,
    };
    let files = plugin_files(env)?;
    if asked.repo != Repo::Plugins || plugin_file(&files, &asked.path, &to).is_none() {
        return Ok(None);
    }
    Ok(look(&to).await?.unwrap_or(None))
}

fn plugin_files(env: &Env) -> Result<String, Fail> {
    env.base("MAVEN_PLUGIN_FILES", "https://plugins-artifacts.gradle.org")
}

/// A file whose SHA-256 is known before.
async fn known<T, F: Future<Output = Result<T, Fail>>>(
    url: &str,
    sha256: &str,
    coming: impl Fn(),
    with: impl Fn(Begun) -> F,
    check: impl AsyncFn(&Response) -> Result<(), Fail>,
) -> Result<T, Fail> {
    let (coming, with, check) = (&coming, &with, &check);
    upstream::get(url, &Known::default(), WAIT_FILE, |got| async move {
        let response = got.file(url)?;
        coming();
        check(&response).await?;
        fits(url, &response)?;
        with(Begun { url: url.to_owned(), response, sum: Some((Sum::Sha256, sha256.to_owned())) }).await
    })
    .await
}

async fn in_repository<T, F: Future<Output = Result<T, Fail>>>(
    env: &Env,
    asked: &maven::Asked,
    coming: impl Fn(),
    with: impl Fn(Begun) -> F,
) -> Result<Opened<T>, Fail> {
    let url = &asked.url(env)?;
    let hold = &Hold::now(env).await?;
    let got = {
        let (coming, with) = (&coming, &with);
        upstream::get(url, &Known::default(), WAIT_FILE, |got| async move {
            let response = match got {
                Got::Moved(to) => return Ok(Err(to)),
                got => got.file(url)?,
            };
            coming();
            old_enough(env, hold.as_ref(), asked, &response).await?;
            fits(url, &response)?;
            let sum = Some(published(url, &response).await?);
            with(Begun { url: url.clone(), response, sum }).await.map(Ok)
        })
        .await?
    };
    let to = match got {
        Ok(done) => return Ok(Opened::Here(done)),
        Err(to) => to,
    };
    if asked.repo == Repo::Plugins {
        let files = plugin_files(env)?;
        if let Some(sha256) = plugin_file(&files, &asked.path, &to) {
            let got = known(&to, sha256, coming, with, async |response| old_enough(env, hold.as_ref(), asked, response).await);
            let got = got.await.map_err(|fail| match fail {
                // The portal has just said that it is there.
                Fail::Missing => Fail::Upstream(format!("{to}: not there, though the portal says so")),
                fail => fail,
            });
            return got.map(Opened::Here);
        }
    }
    asked.sent_on(env, &to).map(Opened::Moved)
}

/// A plain download, from wherever its host sends on to.
async fn downloaded<T, F: Future<Output = Result<T, Fail>>>(
    env: &Env,
    asked: &download::Asked,
    coming: impl Fn(),
    with: impl Fn(Begun) -> F,
) -> Result<T, Fail> {
    let (coming, with, hold) = (&coming, &with, &Hold::now(env).await?);
    let (mut at, mut url, nothing) = (asked.clone(), asked.url(env)?, Known::default());
    let mut is_file = false;
    for _ in 0..HOPS {
        let (from, of, name) = (&url, &at, upstream::shown(&url));
        let got = upstream::get(from, &nothing, WAIT_FILE, |got| async move {
            let response = match got {
                Got::Moved(to) => return Ok(Err(to)),
                got => got.file(name)?,
            };
            coming();
            // Of a release GitHub says when the file was uploaded, and of an archive nothing.
            if let (Some(hold), Some((repo, tag)), Some(uploaded)) = (hold, of.release(), hold::published(&response)?)
                && hold.has("github", &repo, tag, Some(&uploaded))
            {
                drop_rest(&response).await;
                return Err(hold.refusal(&repo, tag, &uploaded));
            }
            fits(name, &response)?;
            let sum = match asked.gradle_sum(env)? {
                Some(url) => Some((Sum::Sha256, checksum(&url, Sum::Sha256).await?.ok_or_else(|| no_checksum(name))?)),
                None => md5(&response)?.map(|md5| (Sum::Md5, md5)),
            };
            // An error or a login, which would be here for good.
            if sum.is_none() && response.headers().get("content-type")?.is_some_and(|kind| kind.starts_with("text/html")) {
                drop_rest(&response).await;
                return Err(Fail::Upstream(format!("{name}: a page and no file")));
            }
            with(Begun { url: name.to_owned(), response, sum }).await.map(Ok)
        });
        let to = match got.await {
            Ok(Ok(done)) => return Ok(done),
            Ok(Err(to)) => to,
            // GitHub has just said that this release has it.
            Err(Fail::Missing) if is_file && at.release().is_some() => {
                return Err(Fail::Upstream(format!("{name}: not there, though GitHub says so")));
            }
            Err(fail) => return Err(fail),
        };
        match at.sent_on(env, &to)? {
            To::File(file) => (url, is_file) = (file, true),
            To::Other(other) => (url, at) = (other.url(env)?, other),
        }
    }
    Err(Fail::Upstream(format!("{}: sent on more than {} times", asked.path(), HOPS - 1)))
}

fn no_checksum(url: &str) -> Fail {
    Fail::Upstream(format!("{url}: its repository has no checksum for it"))
}

/// The MD5 that Google's and Microsoft's storage name in the answer itself, for Bazel's hosts and GitHub's releases. It
/// finds a damaged file; against a forged one, Bazel has a hash of its own.
pub(crate) fn md5(response: &Response) -> Result<Option<String>, JsValue> {
    let google = response.headers().get("x-goog-hash")?;
    let google = google.as_deref().and_then(|all| all.split(',').find_map(|one| one.trim().strip_prefix("md5=")));
    let microsoft = response.headers().get("x-ms-blob-content-md5")?;
    Ok(google.or(microsoft.as_deref()).and_then(base64).filter(|md5| md5.len() == 16).map(|md5| hex(&md5)))
}

fn fits(url: &str, response: &Response) -> Result<(), Fail> {
    match length(response)? {
        Some(length) if length > MAX_FILE => Err(Fail::Upstream(format!("{url}: {length} bytes are too many"))),
        _ => Ok(()),
    }
}

/// What a repository publishes for a file: the header its answer has, or else the first checksum file there is.
async fn published(url: &str, response: &Response) -> Result<(Sum, String), Fail> {
    if let Some(hex) = in_header(response)? {
        return Ok((Sum::Sha1, hex));
    }
    for sum in [Sum::Sha1, Sum::Sha256, Sum::Sha512] {
        if let Some(hex) = checksum(&format!("{url}{}", sum.suffix()), sum).await? {
            return Ok((sum, hex));
        }
    }
    Err(no_checksum(url))
}

/// What a checksum file says, if there is one.
async fn checksum(url: &str, sum: Sum) -> Result<Option<String>, Fail> {
    let nothing = Known::default();
    let text = upstream::get(url, &nothing, WAIT_SUM, |got| async move {
        match got {
            Got::File(response) => body(url, &response, MAX_SUM).await.map(Some),
            _ => Ok(None),
        }
    });
    match text.await {
        Ok(Some(text)) => sum.read(&text).map(Some).ok_or_else(|| Fail::Upstream(format!("{url}: not a checksum"))),
        Ok(None) | Err(Fail::Missing) => Ok(None),
        Err(fail) => Err(fail),
    }
}

/// Maven Central names a file's SHA-1 in the answer itself, and Google's copy of it has that for most files.
pub(crate) fn in_header(response: &Response) -> Result<Option<String>, JsValue> {
    let headers = response.headers();
    let sha1 = headers.get("x-goog-meta-checksum-sha1")?.or(headers.get("x-checksum-sha1")?);
    Ok(sha1.and_then(|text| Sum::Sha1.read(text.as_bytes())))
}

/// The file as it comes. Its last part is held back until all of it is known to be right, so that nobody has a whole
/// file that is wrong: a client sees one that is cut off.
pub(crate) fn pass_on(begun: Begun) -> Result<(ReadableStream, Option<f64>), Fail> {
    let from = begun.response.body().ok_or_else(|| Fail::Upstream(format!("{}: nothing came", begun.url)))?;
    // Cloudflare says how long an answer is only for a stream like this.
    let length = length(&begun.response)?;
    let (readable, writable) = if let Some(length) = length {
        let both = FixedLengthStream::new(length);
        (both.readable(), both.writable())
    } else {
        let both = web_sys::TransformStream::new()?;
        (both.readable(), both.writable())
    };
    spawn_local(async move {
        if let Err(fail) = pump(&begun, &from, &writable).await {
            console::error_1(&format!("{fail}").into());
        }
    });
    Ok((readable, length))
}

async fn pump(begun: &Begun, from: &ReadableStream, to: &WritableStream) -> Result<(), Fail> {
    let (reader, writer) = (from.get_reader().unchecked_into::<ReadableStreamDefaultReader>(), to.get_writer()?);
    let done = move_all(begun, &reader, &writer).await;
    if let Err(fail) = &done {
        let why = JsValue::from(js_sys::Error::new(&fail.to_string()));
        // Either may be over already.
        let _ = JsFuture::from(writer.abort_with_reason(&why)).await;
        let _ = JsFuture::from(reader.cancel_with_reason(&why)).await;
    }
    done
}

async fn move_all(begun: &Begun, reader: &ReadableStreamDefaultReader, writer: &WritableStreamDefaultWriter) -> Result<(), Fail> {
    let failed = |why: String| Fail::Upstream(format!("{}: {why}", begun.url));
    // Worked out without a checksum too, so that there is one way for both.
    let sum = begun.sum.as_ref();
    let (hash, held, mut all) = (DigestStream::new(sum.map_or(Sum::Sha256, |(sum, _)| *sum).algorithm()), Cell::new(0), 0.0);
    let hasher = hash.unchecked_ref::<WritableStream>().get_writer()?;
    let mut back = VecDeque::new();
    loop {
        let next = within(WAIT_MORE, JsFuture::from(reader.read())).await?;
        let next = next.ok_or_else(|| failed(format!("nothing came for {} s", WAIT_MORE / 1000)))?;
        let next = next.map_err(|error| failed(format!("cut off: {}", said(&error))))?;
        let Ok(chunk) = Reflect::get(&next, &"value".into())?.dyn_into::<Uint8Array>() else { break };
        all += f64::from(chunk.length());
        if all > MAX_FILE {
            return Err(failed("too many bytes".to_owned()));
        }
        JsFuture::from(hasher.write_with_chunk(&chunk)).await?;
        held.set(held.get() + chunk.length());
        back.push_back(chunk);
        while let Some(first) = back.pop_front_if(|first| held.get() - first.length() >= BACK) {
            held.set(held.get() - first.length());
            JsFuture::from(writer.write_with_chunk(&first)).await?;
        }
    }
    JsFuture::from(hasher.close()).await?;
    let ours = hex(&Uint8Array::new(&JsFuture::from(hash.digest()).await?).to_vec());
    if let Some((sum, hex)) = sum.filter(|(_, hex)| ours != *hex) {
        return Err(failed(format!("its {} is {ours}, and it has to be {hex}", sum.name())));
    }
    for chunk in back {
        JsFuture::from(writer.write_with_chunk(&chunk)).await?;
    }
    JsFuture::from(writer.close()).await?;
    Ok(())
}
