//! What Cloudflare gives a Worker, as far as it is used here: R2, Durable Objects, the Worker's other entry points, and
//! its settings.

use std::future::Future;
use std::pin::pin;

use futures_util::future::{Either, select};
use js_sys::{Array, Date, Object, Promise, Reflect, Uint8Array};
use muztazh_tokens::hex;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortController, ReadableStream, RequestInit, Response, Url, WritableStream, console};

use crate::fail::{Fail, said};

#[wasm_bindgen]
extern "C" {
    /// The settings and what they name: `wrangler.toml`.
    #[derive(Clone)]
    pub(crate) type Env;
    #[wasm_bindgen(method, getter, js_name = FILES)]
    pub(crate) fn files(this: &Env) -> Bucket;
    #[wasm_bindgen(method, getter, js_name = ONE)]
    fn one(this: &Env) -> Objects;
    /// `None` where it isn't set up, as in most tests.
    #[wasm_bindgen(method, getter, js_name = METRICS)]
    fn metrics(this: &Env) -> Option<Dataset>;

    /// R2: <https://developers.cloudflare.com/r2/api/workers/workers-api-reference/>.
    pub(crate) type Bucket;
    /// `null` if there is none.
    #[wasm_bindgen(method, catch)]
    pub(crate) async fn head(this: &Bucket, key: &str) -> Result<Option<Kept>, JsValue>;
    #[wasm_bindgen(method, catch)]
    pub(crate) async fn get(this: &Bucket, key: &str) -> Result<Option<Kept>, JsValue>;
    /// The object has its key only once all of it is there, and fits the checksum in `how`.
    #[wasm_bindgen(method, catch)]
    pub(crate) async fn put(this: &Bucket, key: &str, value: &JsValue, how: &Object) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    pub(crate) async fn delete(this: &Bucket, key: &str) -> Result<JsValue, JsValue>;

    pub(crate) type Kept;
    #[wasm_bindgen(method, getter)]
    pub(crate) fn size(this: &Kept) -> f64;
    /// With its quotes.
    #[wasm_bindgen(method, getter, js_name = httpEtag)]
    pub(crate) fn etag(this: &Kept) -> String;
    #[wasm_bindgen(method, getter)]
    pub(crate) fn body(this: &Kept) -> Option<ReadableStream>;
    #[wasm_bindgen(method, getter, js_name = customMetadata)]
    fn notes(this: &Kept) -> JsValue;
    #[wasm_bindgen(method, catch)]
    pub(crate) async fn text(this: &Kept) -> Result<JsValue, JsValue>;

    /// Analytics Engine: <https://developers.cloudflare.com/analytics/analytics-engine/>.
    type Dataset;
    /// Returns at once. Cloudflare writes it later.
    #[wasm_bindgen(method, catch, js_name = writeDataPoint)]
    fn write(this: &Dataset, point: &Object) -> Result<(), JsValue>;

    type Objects;
    #[wasm_bindgen(method, js_name = getByName)]
    fn named(this: &Objects, name: &str) -> Service;

    /// What answers requests: a Durable Object, or another entry point of this Worker.
    pub(crate) type Service;
    #[wasm_bindgen(method, catch)]
    pub(crate) async fn fetch(this: &Service, url: &str, how: &RequestInit) -> Result<Response, JsValue>;

    /// What a Worker is given with each request.
    pub(crate) type Context;
    #[wasm_bindgen(method, getter)]
    pub(crate) fn exports(this: &Context) -> Exports;
    /// For 30 seconds after the answer at most.
    #[wasm_bindgen(method, js_name = waitUntil)]
    pub(crate) fn go_on(this: &Context, work: &Promise);
    pub(crate) type Exports;
    #[wasm_bindgen(method, getter, js_name = Packages)]
    pub(crate) fn packages(this: &Exports) -> Service;

    /// What a Durable Object is given once.
    pub(crate) type State;
    #[wasm_bindgen(method, getter)]
    pub(crate) fn storage(this: &State) -> Storage;
    #[wasm_bindgen(method, js_name = waitUntil)]
    pub(crate) fn wait_until(this: &State, work: &Promise);
    pub(crate) type Storage;
    #[wasm_bindgen(method, catch)]
    pub(crate) async fn get(this: &Storage, key: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    pub(crate) async fn put(this: &Storage, key: &str, value: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    pub(crate) async fn delete(this: &Storage, key: &str) -> Result<JsValue, JsValue>;

    /// A stream that gives the hash of what is written to it.
    #[wasm_bindgen(js_namespace = crypto)]
    pub(crate) type DigestStream;
    #[wasm_bindgen(constructor, js_namespace = crypto)]
    pub(crate) fn new(algorithm: &str) -> DigestStream;
    #[wasm_bindgen(method, getter)]
    pub(crate) fn digest(this: &DigestStream) -> Promise;
    pub(crate) type FixedLengthStream;
    #[wasm_bindgen(constructor)]
    pub(crate) fn new(length: f64) -> FixedLengthStream;
    #[wasm_bindgen(method, getter)]
    pub(crate) fn readable(this: &FixedLengthStream) -> ReadableStream;
    #[wasm_bindgen(method, getter)]
    pub(crate) fn writable(this: &FixedLengthStream) -> WritableStream;

    /// `WebCrypto`: <https://developers.cloudflare.com/workers/runtime-apis/web-crypto/>.
    #[derive(Clone)]
    pub(crate) type CryptoKey;
    #[wasm_bindgen(js_namespace = ["crypto", "subtle"], js_name = importKey, catch)]
    pub(crate) async fn import_key(kind: &str, key: &JsValue, how: &Object, readable: bool, uses: &Array) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_namespace = ["crypto", "subtle"], catch)]
    pub(crate) async fn sign(how: &str, key: &CryptoKey, what: &Uint8Array) -> Result<JsValue, JsValue>;
    /// Takes the same time whichever part of a signature is wrong.
    #[wasm_bindgen(js_namespace = ["crypto", "subtle"], catch)]
    pub(crate) async fn verify(how: &str, key: &CryptoKey, signature: &Uint8Array, what: &Uint8Array) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(js_namespace = crypto, js_name = getRandomValues)]
    pub(crate) fn random(into: &Uint8Array);

    #[wasm_bindgen(js_namespace = scheduler, catch)]
    async fn wait(milliseconds: u32, how: &Object) -> Result<JsValue, JsValue>;
}

impl Env {
    pub(crate) fn var(&self, name: &str) -> Option<String> {
        Reflect::get(self, &name.into()).ok()?.as_string()
    }

    /// A setting in seconds, as milliseconds.
    pub(crate) fn seconds(&self, name: &str, otherwise: f64) -> Result<f64, Fail> {
        let Some(text) = self.var(name) else { return Ok(otherwise * 1000.0) };
        let seconds = text.parse::<u32>().map_err(|_| Fail::Internal(format!("{name}: {text} is no number of seconds")))?;
        Ok(f64::from(seconds) * 1000.0)
    }

    pub(crate) fn milliseconds(&self, name: &str, otherwise: u32) -> Result<u32, Fail> {
        let seconds = self.var(name).map_or(Ok(otherwise), |text| text.parse());
        Ok(seconds.map_err(|_| Fail::Internal(format!("{name} is no number of seconds")))?.saturating_mul(1000))
    }

    /// The address of a registry: `https`, or plain `http` to this machine for tests.
    pub(crate) fn base(&self, name: &str, otherwise: &str) -> Result<String, Fail> {
        let Some(text) = self.var(name) else { return Ok(otherwise.to_owned()) };
        let url = Url::new(&text).map_err(|_| Fail::Internal(format!("{name}: {text} is no address")))?;
        let local = matches!(url.hostname().as_str(), "127.0.0.1" | "localhost" | "[::1]");
        if url.protocol() == "https:" || url.protocol() == "http:" && local {
            Ok(text.trim_end_matches('/').to_owned())
        } else {
            Err(Fail::Internal(format!("{name}: {text}: an upstream needs https")))
        }
    }

    /// Notes a request for the metrics: `about` in the order that README.md has it. A client gets its answer without this too.
    pub(crate) fn count(&self, client: &str, about: &[&str], numbers: &[f64]) {
        let Some(metrics) = self.metrics() else { return };
        let point = Object::new();
        let list = |texts: &[&str]| texts.iter().map(|text| JsValue::from(*text)).collect::<Array>();
        // What it samples by, and of at most 96 bytes. A name is ASCII.
        let index = client.get(..96).unwrap_or(client);
        let numbers = numbers.iter().map(|number| JsValue::from(*number)).collect::<Array>();
        let done = Reflect::set(&point, &"indexes".into(), &list(&[index]))
            .and_then(|_| Reflect::set(&point, &"blobs".into(), &list(&[&[client], about].concat())))
            .and_then(|_| Reflect::set(&point, &"doubles".into(), &numbers))
            .and_then(|_| metrics.write(&point));
        if let Err(error) = done {
            console::error_1(&format!("metrics: {}", said(&error)).into());
        }
    }

    /// Asks the Durable Object with this path for its name. One that Cloudflare just moved or updated fails once.
    pub(crate) async fn ask_one(&self, path: &str, query: &str) -> Result<Response, JsValue> {
        let (url, how) = (format!("https://one{path}{query}"), RequestInit::new());
        match self.one().named(path).fetch(&url, &how).await {
            Err(_) => self.one().named(path).fetch(&url, &how).await,
            said => said,
        }
    }
}

impl Kept {
    /// What was noted with it.
    pub(crate) fn note(&self, name: &str) -> Option<String> {
        Reflect::get(&self.notes(), &name.into()).ok()?.as_string()
    }
}

/// The hash of a stream, in hex.
pub(crate) async fn hash_of(algorithm: &str, content: &ReadableStream) -> Result<String, JsValue> {
    let stream = DigestStream::new(algorithm);
    JsFuture::from(content.pipe_to(stream.unchecked_ref())).await?;
    Ok(hex(&Uint8Array::new(&JsFuture::from(stream.digest()).await?).to_vec()))
}

/// Milliseconds since 1970.
pub(crate) fn now() -> f64 {
    Date::now()
}

pub(crate) fn object(entries: &[(&str, JsValue)]) -> Object {
    let object = Object::new();
    for (name, value) in entries {
        // Fails only for an object that is frozen, or no object.
        let _ = Reflect::set(&object, &(*name).into(), value);
    }
    object
}

/// What `work` ends with, or `None` if it takes longer.
pub(crate) async fn within<T>(milliseconds: u32, work: impl Future<Output = T>) -> Result<Option<T>, JsValue> {
    let done = AbortController::new()?;
    let how = object(&[("signal", done.signal().into())]);
    let got = match select(pin!(work), pin!(wait(milliseconds, &how))).await {
        Either::Left((got, _)) => Some(got),
        Either::Right(_) => None,
    };
    // Or it would go on counting, and a Durable Object is paid for until it has nothing left to wait for.
    done.abort();
    Ok(got)
}
