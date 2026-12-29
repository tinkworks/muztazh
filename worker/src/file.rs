//! Files that never change: where a registry has one, and which checksum it must have. Both who puts it into R2 and who
//! passes it on begin here.

use std::cell::Cell;
use std::collections::VecDeque;
use std::future::Future;

use js_sys::{Reflect, Uint8Array};
use muztazh_tokens::hex;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{ReadableStream, ReadableStreamDefaultReader, Response, WritableStream, WritableStreamDefaultWriter, console};

use crate::asked::Asked;
use crate::cargo;
use crate::cloudflare::{DigestStream, Env, FixedLengthStream, now, within};
use crate::fail::{Fail, said};
use crate::hold::{self, Hold, seconds};
use crate::maven::{self, Repo, Sum, plugin_file};
use crate::packages::{line_of, listed};
use crate::upstream::{self, Got, Known, body, length};
use crate::versions::STAGED;

/// The largest file taken.
const MAX_FILE: f64 = 2.0 * 1024.0 * 1024.0 * 1024.0;
/// The largest checksum file. Real ones are far smaller.
pub(crate) const MAX_SUM: u32 = 4 << 10;
/// Milliseconds all of a file may take, but for the time that its size gives it.
const WAIT_FILE: u32 = 120_000;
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
    pub(crate) sum: Sum,
    pub(crate) hex: String,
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
        _ => Err(Fail::Missing),
    }
}

/// Refuses a version that is too new. Only before its file is fetched: what is in R2 was let through once.
/// A file that the index doesn't name isn't there: how old it is, nobody knows, and it may have been taken back.
async fn not_held(env: &Env, name: &str, version: &str, sha256: &str) -> Result<(), Fail> {
    let Some(hold) = Hold::now(env).await? else { return Ok(()) };
    let mut line = line_of(env, name, version, "").await?;
    if line.cksum != sha256 {
        // It may have been published again since.
        line = line_of(env, name, version, "?now").await?;
    }
    if line.cksum != sha256 {
        return Err(Fail::Upstream(format!("{name} {version}: the index names another file")));
    }
    match line.pubtime {
        Some(published) if hold.has("cargo", name, version, Some(&published)) => Err(hold.refusal(name, version, &published)),
        _ => Ok(()),
    }
}

/// Refuses a file of Maven's that is too new. On Central it may have been uploaded long before it was let out, so there its
/// version's list is asked too.
async fn old_enough(env: &Env, hold: Option<&Hold>, asked: &maven::Asked, response: &Response) -> Result<(), Fail> {
    let (Some(hold), Some(uploaded)) = (hold, hold::published(response)?) else { return Ok(()) };
    let mut done = hold.check(asked, Some(&uploaded));
    let may_be_staged = seconds(&uploaded).is_some_and(|at| now() / 1000.0 - at < STAGED);
    if done.is_ok() && asked.repo == Repo::Central && may_be_staged && !hold.lets_through(asked) {
        done = match listed(env, asked).await {
            Ok(published) => hold.check(asked, published.as_deref()),
            Err(fail) => Err(fail),
        };
    }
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
        with(Begun { url: url.to_owned(), response, sum: Sum::Sha256, hex: sha256.to_owned() }).await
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
            let (sum, hex) = published(url, &response).await?;
            with(Begun { url: url.clone(), response, sum, hex }).await.map(Ok)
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
        let url = &format!("{url}{}", sum.suffix());
        let nothing = Known::default();
        let text = upstream::get(url, &nothing, WAIT_SUM, |got| async move {
            match got {
                Got::File(response) => body(url, &response, MAX_SUM).await.map(Some),
                _ => Ok(None),
            }
        });
        match text.await {
            Ok(Some(text)) => {
                let hex = sum.read(&text).ok_or_else(|| Fail::Upstream(format!("{url}: not a checksum")))?;
                return Ok((sum, hex));
            }
            Ok(None) | Err(Fail::Missing) => {}
            Err(fail) => return Err(fail),
        }
    }
    Err(Fail::Upstream(format!("{url}: its repository has no checksum for it")))
}

/// Maven Central names a file's SHA-1 in the answer itself.
pub(crate) fn in_header(response: &Response) -> Result<Option<String>, JsValue> {
    Ok(response.headers().get("x-checksum-sha1")?.and_then(|text| Sum::Sha1.read(text.as_bytes())))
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
    let (hash, held, mut all) = (DigestStream::new(begun.sum.algorithm()), Cell::new(0), 0.0);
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
    if ours != begun.hex {
        return Err(failed(format!("its {} is {ours}, and it has to be {}", begun.sum.name(), begun.hex)));
    }
    for chunk in back {
        JsFuture::from(writer.write_with_chunk(&chunk)).await?;
    }
    JsFuture::from(writer.close()).await?;
    Ok(())
}
