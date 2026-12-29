//! One Durable Object for each file that is fetched, and for each index. Cloudflare runs one instance of it in the world,
//! so that all who ask at the same time wait for one fetch. It puts the file into R2 and says so; the file itself never
//! goes through here to a client.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use futures_util::future::{FutureExt as _, LocalBoxFuture, Shared};
use js_sys::{Object, Promise, Reflect, Uint8Array};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, future_to_promise};
use web_sys::{Request, Response, Url, console};

use crate::answer::{SECONDS, X_CACHE, nothing, text};
use crate::cargo::{self, Asked, index_path};
use crate::cloudflare::{Bucket, Env, Kept, State, now, object, within};
use crate::fail::{Fail, said};
use crate::upstream::{self, Known};

/// The largest index file taken. crates.io's largest are a few MB, and an instance has 128 MB.
const MAX_INDEX: u32 = 16 << 20;
/// The largest crate file taken. crates.io's own limit is far lower.
const MAX_CRATE: f64 = 512.0 * 1024.0 * 1024.0;
/// Milliseconds all of an index may take, and all of a file, each time it is tried.
const WAIT_INDEX: u32 = 30_000;
const WAIT_FILE: u32 = 120_000;
/// And whatever else may hang: after this long a fetch has ended, so that the next request starts a new one.
const WAIT_FLIGHT: u32 = 300_000;
/// Milliseconds R2 has to say what is there. Without its answer the file is fetched.
const WAIT_R2: u32 = 3_000;
/// Milliseconds a fetch is waited for when there is a copy to answer with. The fetch goes on, for who asks next.
const WAIT_WITH_COPY: u32 = 5_000;
/// Milliseconds without asking an upstream that just failed about what is already here.
const REST: f64 = 30_000.0;
/// Under this name an index's object keeps when upstream last said that it is current.
const CHECKED: &str = "checked";

/// How what is in R2 now was come by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// It was there.
    Hit,
    /// Upstream sent it for this request, or for another at the same time.
    Miss,
    /// It was there, and upstream says it is current.
    Checked,
    /// It was there, and upstream doesn't answer.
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

type Flight = Shared<LocalBoxFuture<'static, Result<Source, Fail>>>;

#[wasm_bindgen]
pub struct One(Rc<Inner>);

struct Inner {
    state: State,
    env: Env,
    running: RefCell<Option<Flight>>,
    /// Until when upstream isn't asked about what is already here.
    rest: Cell<f64>,
}

#[wasm_bindgen]
impl One {
    #[wasm_bindgen(constructor)]
    pub fn new(state: JsValue, env: JsValue) -> One {
        let (state, env) = (state.unchecked_into(), env.unchecked_into());
        One(Rc::new(Inner { state, env, running: RefCell::new(None), rest: Cell::new(0.0) }))
    }

    /// For a path below `/cargo/`: sees to it that its file is in R2. With `?now` an index is checked although it isn't
    /// due.
    pub fn fetch(&self, request: Request) -> Promise {
        let inner = Rc::clone(&self.0);
        future_to_promise(async move {
            let url = Url::new(&request.url())?;
            let got = match Asked::read(&url.pathname()) {
                Some(Asked::Index(name)) => inner.index(name, url.search() == "?now").await,
                Some(Asked::File { name, version, sha256 }) => {
                    let work = Rc::clone(&inner).fetch_file(name, version, sha256);
                    inner.fly(work).await.map(|source| (source, 0.0))
                }
                _ => Err(Fail::Missing),
            };
            Ok(match got {
                Ok((source, good_for)) => {
                    let response = nothing(204)?;
                    response.headers().set(X_CACHE, source.name())?;
                    response.headers().set(SECONDS, &format!("{:.0}", good_for / 1000.0))?;
                    response
                }
                Err(fail) => text(fail.status(), &format!("{fail}\n"))?,
            }
            .into())
        })
    }
}

impl Inner {
    /// The fetch that is under way, or `work` as a new one. It goes on when nobody waits for it any more.
    fn fly(self: &Rc<Self>, work: impl Future<Output = Result<Source, Fail>> + 'static) -> Flight {
        let mut running = self.running.borrow_mut();
        if let Some(flight) = &*running {
            return flight.clone();
        }
        let inner = Rc::clone(self);
        let flight = async move {
            let late = || Fail::Internal(format!("a fetch didn't end in {} s", WAIT_FLIGHT / 1000));
            let got = within(WAIT_FLIGHT, work).await.map_err(Fail::from).and_then(|got| got.ok_or_else(late)?);
            if let Err(fail @ (Fail::Upstream(_) | Fail::Internal(_))) = &got {
                console::error_1(&fail.to_string().into());
            }
            inner.running.take();
            got
        };
        let flight = flight.boxed_local().shared();
        let all = flight.clone();
        self.state.wait_until(&future_to_promise(async move {
            // Whoever waits for it is told.
            let _ = all.await;
            Ok(JsValue::UNDEFINED)
        }));
        *running = Some(flight.clone());
        flight
    }

    /// Sees to it that an index is there, and says for how many milliseconds it is good.
    async fn index(self: &Rc<Self>, name: String, now_please: bool) -> Result<(Source, f64), Fail> {
        let (ttl, stale) = (self.env.seconds("INDEX_SECONDS", 300.0)?, self.env.seconds("STALE_SECONDS", 7.0 * 24.0 * 3600.0)?);
        let checked = self.state.storage().get(CHECKED).await?.as_f64();
        let age = checked.map_or(f64::INFINITY, |checked| now() - checked);
        if !now_please && age < ttl {
            return Ok((Source::Hit, ttl - age));
        }
        let copy = age < stale;
        // Not for long: upstream may be back soon.
        let old = Ok((Source::Stale, REST.min(ttl)));
        if copy && now() < self.rest.get() {
            return old;
        }
        let flight = self.fly(Rc::clone(self).fetch_index(name.clone()));
        let good = |got: Result<Source, Fail>| got.map(|source| (source, ttl));
        if !copy {
            return good(flight.await);
        }
        match within(WAIT_WITH_COPY, flight).await? {
            Some(Err(Fail::Upstream(_) | Fail::Internal(_))) => old,
            Some(got) => good(got),
            None => {
                let why = format!("the index of {name}: no answer in {} s, so the copy here is used", WAIT_WITH_COPY / 1000);
                console::error_1(&why.into());
                self.rest.set(now() + REST);
                old
            }
        }
    }

    async fn fetch_index(self: Rc<Self>, name: String) -> Result<Source, Fail> {
        let got = self.ask_index(&name).await;
        self.rest.set(if matches!(got, Err(Fail::Upstream(_))) { now() + REST } else { 0.0 });
        got
    }

    async fn ask_index(&self, name: &str) -> Result<Source, Fail> {
        let (files, key) = (&self.env.files(), &key(name));
        let url = &format!("{}/{}", self.env.base("CARGO_INDEX", "https://index.crates.io")?, index_path(name));
        let note = |notes: &JsValue, name: &str| Reflect::get(notes, &name.into()).ok()?.as_string();
        let known = there(files, key)
            .await
            .map(|kept| kept.notes())
            .map_or_else(Known::default, |notes| Known { etag: note(&notes, "etag"), last_modified: note(&notes, "last-modified") });
        let checked = now();
        let source = upstream::get(url, &known, WAIT_INDEX, |response| async move {
            if response.status() == 304 {
                return Ok(Source::Checked);
            }
            let bytes = body(url, &response, MAX_INDEX).await?;
            cargo::check(&bytes, name).map_err(|why| Fail::Upstream(format!("{url}: not an index file: {why}")))?;
            let notes = Object::new();
            for header in ["etag", "last-modified"] {
                if let Some(value) = response.headers().get(header)? {
                    Reflect::set(&notes, &header.into(), &value.into())?;
                }
            }
            files.put(key, &Uint8Array::from(&bytes[..]), &object(&[("customMetadata", notes.into())])).await?;
            Ok(Source::Miss)
        });
        let source = source.await?;
        self.state.storage().put(CHECKED, checked).await?;
        Ok(source)
    }

    /// R2 compares the file with its hash while it arrives, and keeps it only if it fits and is whole.
    async fn fetch_file(self: Rc<Self>, name: String, version: String, sha256: String) -> Result<Source, Fail> {
        let (files, key) = (&self.env.files(), &file_key(&sha256));
        // Another fetch may have ended between the look and this one's start.
        if there(files, key).await.is_some() {
            return Ok(Source::Hit);
        }
        let base = self.env.base("CARGO_FILES", "https://static.crates.io/crates")?;
        let url = &format!("{base}/{name}/{name}-{}.crate", version.replace('+', "%2B"));
        let how = &object(&[("sha256", sha256.into())]);
        upstream::get(url, &Known::default(), WAIT_FILE, |response| async move {
            let length = length(&response)?;
            if length.is_none_or(|length| length > MAX_CRATE) {
                return Err(Fail::Upstream(format!("{url}: {length:?} bytes: none, or too many")));
            }
            let body = response.body().map_or(JsValue::NULL, JsValue::from);
            // Not told apart: cut off, another file, or R2's own trouble.
            files.put(key, &body, how).await.map_err(|error| Fail::Upstream(format!("{url}: not kept: {}", said(&error))))?;
            Ok(Source::Miss)
        })
        .await
    }
}

/// Where R2 has the index of a crate.
pub(crate) fn key(name: &str) -> String {
    format!("cargo/index/{}", index_path(name))
}

/// Where R2 has a file, of whatever format.
pub(crate) fn file_key(sha256: &str) -> String {
    format!("files/{sha256}")
}

/// What R2 has, or `None` if it doesn't say in time.
async fn there(files: &Bucket, key: &str) -> Option<Kept> {
    let why = match within(WAIT_R2, files.head(key)).await {
        Ok(Some(Ok(kept))) => return kept,
        Ok(Some(Err(error))) | Err(error) => said(&error),
        Ok(None) => format!("no answer in {} s", WAIT_R2 / 1000),
    };
    console::error_1(&format!("R2, about {key}: {why}").into());
    None
}

fn length(response: &Response) -> Result<Option<f64>, JsValue> {
    Ok(response.headers().get("content-length")?.and_then(|length| length.parse().ok()))
}

async fn body(url: &str, response: &Response, max: u32) -> Result<Vec<u8>, Fail> {
    let cut_off = |error: JsValue| Fail::Upstream(format!("{url}: cut off: {}", said(&error)));
    let many = || Fail::Upstream(format!("{url}: over {max} bytes"));
    // Before it is in memory, where the length is said.
    if length(response)?.is_some_and(|length| length > f64::from(max)) {
        return Err(many());
    }
    let bytes = Uint8Array::new(&JsFuture::from(response.array_buffer()?).await.map_err(cut_off)?);
    if bytes.length() > max {
        return Err(many());
    }
    Ok(bytes.to_vec())
}
