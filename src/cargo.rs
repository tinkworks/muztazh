//! Rust crates: the sparse index (<https://doc.rust-lang.org/cargo/reference/registry-index.html>) and the crate files,
//! under the paths `static.crates.io` has, so that Bazel's downloader can be sent here by one rule.
//!
//! The index names each crate file's SHA-256. A file is fetched only for a version the index has, kept only if its hash
//! is the index's, and found again by that hash.

use std::sync::Arc;
use std::time::Duration;

use muztazh_tokens::is_sha256;
use serde::Deserialize;
use tokio::time::timeout;

use crate::answer::{Content, Found, Source};
use crate::arrival::Tell;
use crate::fail::Fail;
use crate::flight::{Flights, Landing};
use crate::rest::{Rest, WAIT_FILE, WAIT_INDEX, now};
use crate::store::{Record, Store};
use crate::upstream::{Got, Known, Upstream, check_base};

/// The largest index file taken. crates.io's largest are a few MB.
const MAX_INDEX: u64 = 64 << 20;
/// The largest crate file taken. crates.io's own limit is far lower.
const MAX_CRATE: u64 = 512 << 20;
pub(crate) struct Config {
    pub(crate) index: String,
    pub(crate) files: String,
    pub(crate) ttl: Duration,
    pub(crate) stale: Duration,
}

pub(crate) struct Cargo {
    inner: Arc<Inner>,
    files: Flights<()>,
}

struct Inner {
    index: String,
    files: String,
    ttl: u64,
    stale: u64,
    store: Arc<Store>,
    upstream: Arc<Upstream>,
    /// For the index upstream.
    rest: Rest,
    indexes: Flights<(Record, Source)>,
}

/// A line of an index file, as far as it is read here.
#[derive(Deserialize)]
struct Version {
    name: String,
    vers: String,
    cksum: String,
}

/// Whether crates.io could have a crate of this name: it becomes a path here and part of a URL.
fn is_name(name: &str) -> bool {
    name.len() <= 64
        && name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Where the index has a crate, for its name in lowercase.
fn index_path(name: &str) -> String {
    match name.len() {
        1 | 2 => format!("{}/{name}", name.len()),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    }
}

/// Under which key the store has the record of a crate's index file.
fn key(lower: &str) -> String {
    format!("cargo/{}", index_path(lower))
}

/// The version that `NAME-VERSION.crate` names, for a crate called `name`.
fn version_of(name: &str, file: &str) -> Option<String> {
    let version = file.strip_prefix(name)?.strip_prefix('-')?.strip_suffix(".crate")?;
    // Build metadata: `1.0.0+abi.2`, which some clients escape.
    let version = version.replace("%2B", "+").replace("%2b", "+");
    let fits = version.len() <= 128
        && version.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && version.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b));
    fits.then_some(version)
}

/// The versions in an index file, or why it isn't the index file of `lower`: an error page must not become the index.
fn versions(text: &[u8], lower: &str) -> Result<Vec<Version>, String> {
    let mut versions = Vec::new();
    for line in text.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let version: Version = serde_json::from_slice(line).map_err(|error| error.to_string())?;
        if !version.name.eq_ignore_ascii_case(lower) {
            return Err(format!("it is about {:?}", version.name));
        }
        if !is_sha256(&version.cksum) {
            return Err(format!("{} has no SHA-256", version.vers));
        }
        versions.push(version);
    }
    if versions.is_empty() { Err("it is empty".to_owned()) } else { Ok(versions) }
}

impl Cargo {
    pub(crate) fn new(config: Config, store: Arc<Store>, upstream: Arc<Upstream>) -> Result<Cargo, String> {
        let inner = Inner {
            index: check_base(&config.index)?,
            files: check_base(&config.files)?,
            ttl: config.ttl.as_secs(),
            stale: config.stale.as_secs(),
            store,
            upstream,
            rest: Rest::default(),
            indexes: Flights::new(),
        };
        Ok(Cargo { inner: Arc::new(inner), files: Flights::new() })
    }

    /// The index's `config.json`: crate files come from here too, and cargo must send its token with every request.
    pub(crate) fn config(url: &str, token: bool) -> String {
        serde_json::json!({ "dl": format!("{url}/cargo/crates/{{crate}}/{{crate}}-{{version}}.crate"), "auth-required": token }).to_string()
    }

    /// What is at `path` below `/cargo/`. A crate file may still be arriving if `whole` was asked for.
    pub(crate) async fn get(&self, path: &str, whole: bool) -> Result<Found, Fail> {
        if let Some(index) = path.strip_prefix("index/") {
            let name = index.rsplit('/').next().unwrap_or("");
            if !is_name(name) || name.bytes().any(|b| b.is_ascii_uppercase()) || index_path(name) != index {
                return Err(Fail::Missing);
            }
            return self.index_file(name).await;
        }
        let (name, file) = path.strip_prefix("crates/").and_then(|p| p.split_once('/')).ok_or(Fail::Missing)?;
        let version = version_of(name, file).filter(|_| is_name(name)).ok_or(Fail::Missing)?;
        self.crate_file(name, &version, whole).await
    }

    async fn index_file(&self, name: &str) -> Result<Found, Fail> {
        let (record, source) = self.inner.record(name, false).await?;
        let (file, length) = self.inner.blob(&record.sha256).await?;
        Ok(Found {
            content: Content::Here(file, length),
            etag: Some(format!("\"{}\"", record.sha256)),
            content_type: "text/plain",
            max_age: Some(self.inner.ttl),
            source,
        })
    }

    async fn crate_file(&self, name: &str, version: &str, whole: bool) -> Result<Found, Fail> {
        let mut sha256 = self.checksum(name, version).await?;
        let mut source = Source::Hit;
        let mut arriving = None;
        if self.inner.store.blob(&sha256).await?.is_none() {
            source = Source::Miss;
            let landing = match self.fetch_crate(name, version, &sha256, whole).await {
                // The fetch has looked at the index again. If that brought another checksum, it was the old one's fault.
                Err(fail @ Fail::Mismatch(_)) => {
                    let newer = self.checksum(name, version).await?;
                    if newer == sha256 {
                        return Err(fail);
                    }
                    sha256 = newer;
                    self.fetch_crate(name, version, &sha256, whole).await?
                }
                landing => landing?,
            };
            if let Landing::Arriving(file) = landing {
                arriving = Some(Content::Arriving(file));
            }
        }
        let content = if let Some(content) = arriving {
            content
        } else {
            let (file, length) = self.inner.blob(&sha256).await?;
            Content::Here(file, length)
        };
        // What is still arriving isn't sure to be the file with that hash.
        let etag = matches!(content, Content::Here(..)).then(|| format!("\"{sha256}\""));
        Ok(Found { content, etag, content_type: "application/gzip", max_age: None, source })
    }

    async fn fetch_crate(&self, name: &str, version: &str, sha256: &str, whole: bool) -> Result<Landing<()>, Fail> {
        let (inner, sum, lower) = (Arc::clone(&self.inner), sha256.to_owned(), name.to_ascii_lowercase());
        let url = format!("{}/{name}/{name}-{}.crate", inner.files, version.replace('+', "%2B"));
        let fetch = |tell| async move {
            let got = inner.fetch_crate(&url, &sum, &tell).await;
            if let Err(fail) = &got {
                // Those the file was sent on to are only cut off.
                eprintln!("muztazh: {fail}");
            }
            if matches!(got, Err(Fail::Mismatch(_))) {
                // The index here may be older than the file: a version can be deleted and published again. Here and
                // not where the fetch is waited for, because nobody may be waiting.
                let _ = inner.record(&lower, true).await;
            }
            got
        };
        self.files.file(sha256, whole, fetch).await
    }

    /// The SHA-256 the index has for a version. An index kept here will do however old it is. A version that isn't in
    /// it may be newer, so upstream is asked before the answer is no.
    async fn checksum(&self, name: &str, version: &str) -> Result<String, Fail> {
        let key = key(&name.to_ascii_lowercase());
        if let Some(record) = self.inner.kept(&key).await?
            && let Some(sha256) = self.inner.find(&record, name, version).await?
        {
            return Ok(sha256);
        }
        self.checksum_now(name, version).await
    }

    async fn checksum_now(&self, name: &str, version: &str) -> Result<String, Fail> {
        let (record, source) = self.inner.record(&name.to_ascii_lowercase(), true).await?;
        match self.inner.find(&record, name, version).await? {
            Some(sha256) => Ok(sha256),
            None if source == Source::Stale => Err(Fail::Upstream(format!("{name} {version} isn't in the index kept here"))),
            None => Err(Fail::Missing),
        }
    }
}

impl Inner {
    /// The record of a crate's index file, asking upstream when it is due, or when `now_please`.
    async fn record(self: &Arc<Self>, lower: &str, now_please: bool) -> Result<(Record, Source), Fail> {
        let key = key(lower);
        let kept = self.kept(&key).await?;
        let age = kept.as_ref().map(|record| now().saturating_sub(record.checked));
        if !now_please
            && age.is_some_and(|age| age < self.ttl)
            && let Some(record) = kept
        {
            return Ok((record, Source::Hit));
        }
        let (inner, lower) = (Arc::clone(self), lower.to_owned());
        let fetch = {
            let key = key.clone();
            async move { inner.fetch_index(&key, &lower).await }
        };
        let Some(copy) = kept.filter(|_| age.is_some_and(|age| age < self.stale)) else {
            return self.indexes.run(&key, fetch).await;
        };
        let fetch = self.indexes.run(&key, fetch);
        self.rest.unless(&key, fetch).await.unwrap_or(Ok((copy, Source::Stale)))
    }

    /// The record of an index file that is still here: without it, it is no copy.
    async fn kept(&self, key: &str) -> Result<Option<Record>, Fail> {
        let Some(record) = self.store.record::<Record>(key).await? else { return Ok(None) };
        Ok(self.store.read(&record.sha256).await?.is_some().then_some(record))
    }

    async fn blob(&self, sha256: &str) -> Result<(tokio::fs::File, u64), Fail> {
        self.store.blob(sha256).await?.ok_or_else(|| Fail::Internal(format!("{sha256} is gone from the store")))
    }

    /// The SHA-256 that an index file kept here has for a version, if the file is here and has it.
    async fn find(&self, record: &Record, name: &str, version: &str) -> Result<Option<String>, Fail> {
        let Some(text) = self.store.read(&record.sha256).await? else { return Ok(None) };
        let versions = versions(&text, &name.to_ascii_lowercase());
        let versions = versions.map_err(|why| Fail::Internal(format!("the index of {name} kept here: {why}")))?;
        // By the exact name: `Serde` is no crate, though its index file is found.
        Ok(versions.into_iter().find(|v| v.name == name && v.vers == version).map(|v| v.cksum))
    }

    async fn fetch_crate(&self, url: &str, sha256: &str, tell: &Tell) -> Result<(), Fail> {
        // Another fetch may have ended between the look and this one's start.
        if self.store.blob(sha256).await?.is_some() {
            return Ok(());
        }
        let known = Known::default();
        let get = self.upstream.get(url, &known, MAX_CRATE, &self.store, Some(tell));
        let late = |_| Fail::Upstream(format!("{url}: not all of it came in {} s", WAIT_FILE.as_secs()));
        match timeout(WAIT_FILE, get).await.map_err(late)?? {
            Got::Same => Err(Fail::Upstream(format!("{url}: not modified, though nothing was named"))),
            Got::Moved(to) => Err(Fail::Upstream(format!("{url}: sent on to {to}"))),
            Got::File { file, .. } => match self.store.keep(*file, Some(sha256)).await {
                Err(Fail::Mismatch(why)) => Err(Fail::Mismatch(format!("{url}: {why}"))),
                other => other.map(|_| ()),
            },
        }
    }

    async fn fetch_index(&self, key: &str, lower: &str) -> Result<(Record, Source), Fail> {
        let kept = self.kept(key).await?;
        let late = |_| Fail::Upstream(format!("the index of {lower}: not all of it came in {} s", WAIT_INDEX.as_secs()));
        let got = timeout(WAIT_INDEX, self.ask_index(key, lower, kept)).await.map_err(late).flatten();
        if let Err(fail @ (Fail::Upstream(_) | Fail::Internal(_))) = &got {
            eprintln!("muztazh: {fail}");
        }
        if matches!(got, Err(Fail::Upstream(_))) {
            self.rest.begin();
        }
        got
    }

    async fn ask_index(&self, key: &str, lower: &str, kept: Option<Record>) -> Result<(Record, Source), Fail> {
        let url = format!("{}/{}", self.index, index_path(lower));
        let known = kept
            .as_ref()
            .map_or_else(Known::default, |record| Known { etag: record.etag.as_deref(), last_modified: record.last_modified.as_deref() });
        let checked = now();
        let (record, source) = match self.upstream.get(&url, &known, MAX_INDEX, &self.store, None).await? {
            Got::Same => {
                let record = kept.ok_or_else(|| Fail::Upstream(format!("{url}: not modified, though nothing was named")))?;
                (Record { checked, ..record }, Source::Checked)
            }
            Got::Moved(to) => return Err(Fail::Upstream(format!("{url}: sent on to {to}"))),
            Got::File { mut file, etag, last_modified, .. } => {
                versions(&file.read().await?, lower).map_err(|why| Fail::Upstream(format!("{url}: not an index file: {why}")))?;
                let sha256 = self.store.keep(*file, None).await?;
                (Record { sha256, etag, last_modified, checked }, Source::Miss)
            }
        };
        // A full disk loses the note, not the answer: the next request asks upstream again.
        if let Err(error) = self.store.set_record(key, &record).await {
            eprintln!("muztazh: the record of {key}: {error}");
        }
        Ok((record, source))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_paths_are_cargos() {
        for (name, path) in [("a", "1/a"), ("ab", "2/ab"), ("abc", "3/a/abc"), ("abcd", "ab/cd/abcd"), ("serde", "se/rd/serde")] {
            assert_eq!(index_path(name), path);
        }
    }

    #[test]
    fn only_names_and_versions_that_can_be() {
        assert!(is_name("serde") && is_name("a") && is_name("x-y_Z9"));
        for bad in ["", "..", "a/b", "a.b", "-a", "9a", "a%2f", "é", &"a".repeat(65)] {
            assert!(!is_name(bad), "{bad}");
        }
        assert_eq!(version_of("a", "a-1.0.0.crate").as_deref(), Some("1.0.0"));
        assert_eq!(version_of("a-b", "a-b-1.0.0-rc.1.crate").as_deref(), Some("1.0.0-rc.1"));
        assert_eq!(version_of("a", "a-1.0.0%2B3.crate").as_deref(), Some("1.0.0+3"));
        for bad in ["b-1.0.0.crate", "a-1.0.0", "a-.crate", "a-1/../2.crate", "a-x.crate", "a-1?x.crate", "a-1%2f.crate"] {
            assert_eq!(version_of("a", bad), None, "{bad}");
        }
    }

    #[test]
    fn an_error_page_or_another_crates_file_is_no_index() {
        let sum = "0".repeat(64);
        let line = |name: &str, sum: &str| format!("{{\"name\":\"{name}\",\"vers\":\"1.0.0\",\"cksum\":\"{sum}\",\"deps\":[]}}\n");
        assert_eq!(versions(line("Ab", &sum).as_bytes(), "ab").map_err(|_| ()).map(|v| v.len()), Ok(1));
        for bad in ["", "<html></html>", "{}", &line("cd", &sum), &line("ab", "short")] {
            assert!(versions(bad.as_bytes(), "ab").is_err(), "{bad}");
        }
    }
}
