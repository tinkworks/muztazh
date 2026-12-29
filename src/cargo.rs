//! Rust crates: the sparse index (<https://doc.rust-lang.org/cargo/reference/registry-index.html>) and the crate files,
//! under the paths `static.crates.io` has, so that Bazel's downloader can be sent here by one rule.
//!
//! The index names each crate file's SHA-256. A file is fetched only for a version the index has, kept only if its hash
//! is the index's, and found again by that hash.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use tokio::time::timeout;

use crate::answer::{Found, Source};
use crate::fail::Fail;
use crate::flight::Flights;
use crate::store::{Record, Store, is_sha256};
use crate::upstream::{Got, Known, Upstream, check_base};

/// The largest index file taken. crates.io's largest are a few MB.
const MAX_INDEX: u64 = 64 << 20;
/// The largest crate file taken. crates.io's own limit is far lower.
const MAX_CRATE: u64 = 512 << 20;
/// Seconds without asking an upstream that just failed about an index that is here: a build asks for hundreds, and
/// would wait for each.
const REST: u64 = 30;
/// The longest an index is waited for when there is a copy to answer with. The fetch goes on, for who asks next.
const WAIT_WITH_COPY: Duration = Duration::from_secs(5);
/// The longest a fetch of an index may take.
const WAIT_INDEX: Duration = Duration::from_secs(120);
/// The longest a crate file may take: one that trickles in must not hold up all who ask for it for ever.
const WAIT_FILE: Duration = Duration::from_secs(600);

pub(crate) struct Config {
    pub(crate) index: String,
    pub(crate) files: String,
    pub(crate) ttl: Duration,
    pub(crate) stale: Duration,
}

pub(crate) struct Cargo {
    inner: Arc<Inner>,
    indexes: Flights<(Record, Source)>,
    files: Flights<()>,
}

struct Inner {
    index: String,
    files: String,
    ttl: u64,
    stale: u64,
    store: Arc<Store>,
    upstream: Arc<Upstream>,
    /// Until when, in seconds since 1970, the index upstream isn't asked.
    resting: AtomicU64,
}

/// A line of an index file, as far as it is read here.
#[derive(Deserialize)]
struct Version {
    name: String,
    vers: String,
    cksum: String,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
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
            resting: AtomicU64::new(0),
        };
        Ok(Cargo { inner: Arc::new(inner), indexes: Flights::new(), files: Flights::new() })
    }

    /// The index's `config.json`: crate files come from here too, and cargo must send its token with every request.
    pub(crate) fn config(url: &str, token: bool) -> String {
        serde_json::json!({ "dl": format!("{url}/cargo/crates/{{crate}}/{{crate}}-{{version}}.crate"), "auth-required": token }).to_string()
    }

    /// What is at `path` below `/cargo/`.
    pub(crate) async fn get(&self, path: &str) -> Result<Found, Fail> {
        if let Some(index) = path.strip_prefix("index/") {
            let name = index.rsplit('/').next().unwrap_or("");
            if !is_name(name) || name.bytes().any(|b| b.is_ascii_uppercase()) || index_path(name) != index {
                return Err(Fail::Missing);
            }
            return self.index_file(name).await;
        }
        let (name, file) = path.strip_prefix("crates/").and_then(|p| p.split_once('/')).ok_or(Fail::Missing)?;
        let version = version_of(name, file).filter(|_| is_name(name)).ok_or(Fail::Missing)?;
        self.crate_file(name, &version).await
    }

    async fn index_file(&self, name: &str) -> Result<Found, Fail> {
        let (record, source) = self.record(name, false).await?;
        let (file, length) = self.inner.blob(&record.sha256).await?;
        Ok(Found {
            file,
            length,
            etag: format!("\"{}\"", record.sha256),
            content_type: "text/plain",
            max_age: Some(self.inner.ttl),
            source,
        })
    }

    async fn crate_file(&self, name: &str, version: &str) -> Result<Found, Fail> {
        let mut sha256 = self.checksum(name, version).await?;
        let mut source = Source::Hit;
        if self.inner.store.blob(&sha256).await?.is_none() {
            source = Source::Miss;
            if let Err(fail) = self.fetch_crate(name, version, &sha256).await {
                // The index here may be older than the file: a version can be deleted and published again.
                let Fail::Mismatch(_) = fail else { return Err(fail) };
                let newer = self.checksum_now(name, version).await?;
                if newer == sha256 {
                    return Err(fail);
                }
                self.fetch_crate(name, version, &newer).await?;
                sha256 = newer;
            }
        }
        let (file, length) = self.inner.blob(&sha256).await?;
        let etag = format!("\"{sha256}\"");
        Ok(Found { file, length, etag, content_type: "application/gzip", max_age: None, source })
    }

    async fn fetch_crate(&self, name: &str, version: &str, sha256: &str) -> Result<(), Fail> {
        let (inner, sum) = (Arc::clone(&self.inner), sha256.to_owned());
        let url = format!("{}/{name}/{name}-{}.crate", inner.files, version.replace('+', "%2B"));
        self.files.run(sha256, async move { inner.fetch_crate(&url, &sum).await }).await
    }

    /// The SHA-256 the index has for a version. An index kept here will do however old it is. A version that isn't in
    /// it may be newer, so upstream is asked before the answer is no.
    async fn checksum(&self, name: &str, version: &str) -> Result<String, Fail> {
        let key = key(&name.to_ascii_lowercase());
        if let Some(record) = self.inner.kept(&key).await? {
            match self.inner.find(&record, name, version).await {
                Ok(Some(sha256)) => return Ok(sha256),
                Ok(None) => {}
                // Damaged. With its record, upstream would only say that it hasn't changed.
                Err(fail) => {
                    eprintln!("muztazh: {fail}");
                    self.inner.store.forget(&key).await?;
                }
            }
        }
        self.checksum_now(name, version).await
    }

    async fn checksum_now(&self, name: &str, version: &str) -> Result<String, Fail> {
        let (record, source) = self.record(&name.to_ascii_lowercase(), true).await?;
        match self.inner.find(&record, name, version).await? {
            Some(sha256) => Ok(sha256),
            None if source == Source::Stale => Err(Fail::Upstream(format!("{name} {version} isn't in the index kept here"))),
            None => Err(Fail::Missing),
        }
    }

    /// The record of a crate's index file, asking upstream when it is due, or when `now_please`.
    async fn record(&self, lower: &str, now_please: bool) -> Result<(Record, Source), Fail> {
        let key = key(lower);
        let kept = self.inner.kept(&key).await?;
        let age = kept.as_ref().map(|record| now().saturating_sub(record.checked));
        if !now_please
            && age.is_some_and(|age| age < self.inner.ttl)
            && let Some(record) = kept
        {
            return Ok((record, Source::Hit));
        }
        let (inner, lower) = (Arc::clone(&self.inner), lower.to_owned());
        let fetch = {
            let key = key.clone();
            async move { inner.fetch_index(&key, &lower).await }
        };
        let Some(copy) = kept.filter(|_| age.is_some_and(|age| age < self.inner.stale)) else {
            return self.indexes.run(&key, fetch).await;
        };
        if now() < self.inner.resting.load(Ordering::Relaxed) {
            return Ok((copy, Source::Stale));
        }
        match timeout(WAIT_WITH_COPY, self.indexes.run(&key, fetch)).await {
            Ok(Err(Fail::Upstream(_) | Fail::Internal(_))) => Ok((copy, Source::Stale)),
            Ok(other) => other,
            Err(_) => {
                eprintln!("muztazh: {key}: no answer in {} s, so the copy here is used", WAIT_WITH_COPY.as_secs());
                self.inner.rest();
                Ok((copy, Source::Stale))
            }
        }
    }
}

impl Inner {
    fn rest(&self) {
        self.resting.store(now() + REST, Ordering::Relaxed);
    }

    /// The record of an index file that is still here: without it, it is no copy.
    async fn kept(&self, key: &str) -> Result<Option<Record>, Fail> {
        let Some(record) = self.store.record(key).await? else { return Ok(None) };
        Ok(self.store.blob(&record.sha256).await?.is_some().then_some(record))
    }

    async fn blob(&self, sha256: &str) -> Result<(tokio::fs::File, u64), Fail> {
        self.store.blob(sha256).await?.ok_or_else(|| Fail::Internal(format!("{sha256} is gone from the store")))
    }

    /// The SHA-256 that an index file kept here has for a version, if the file is here and has it.
    async fn find(&self, record: &Record, name: &str, version: &str) -> Result<Option<String>, Fail> {
        use tokio::io::AsyncReadExt as _;
        let Some((mut file, _)) = self.store.blob(&record.sha256).await? else { return Ok(None) };
        let mut text = Vec::new();
        file.read_to_end(&mut text).await?;
        let versions = versions(&text, &name.to_ascii_lowercase());
        let versions = versions.map_err(|why| Fail::Internal(format!("the index of {name} kept here: {why}")))?;
        // By the exact name: `Serde` is no crate, though its index file is found.
        Ok(versions.into_iter().find(|v| v.name == name && v.vers == version).map(|v| v.cksum))
    }

    async fn fetch_crate(&self, url: &str, sha256: &str) -> Result<(), Fail> {
        // Another fetch may have ended between the look and this one's start.
        if self.store.blob(sha256).await?.is_some() {
            return Ok(());
        }
        let known = Known::default();
        let get = self.upstream.get(url, &known, MAX_CRATE, &self.store);
        let late = |_| Fail::Upstream(format!("{url}: not all of it came in {} s", WAIT_FILE.as_secs()));
        match timeout(WAIT_FILE, get).await.map_err(late)?? {
            Got::Same => Err(Fail::Upstream(format!("{url}: not modified, though nothing was named"))),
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
            self.rest();
        }
        got
    }

    async fn ask_index(&self, key: &str, lower: &str, kept: Option<Record>) -> Result<(Record, Source), Fail> {
        let url = format!("{}/{}", self.index, index_path(lower));
        let known = kept
            .as_ref()
            .map_or_else(Known::default, |record| Known { etag: record.etag.as_deref(), last_modified: record.last_modified.as_deref() });
        let checked = now();
        let (record, source) = match self.upstream.get(&url, &known, MAX_INDEX, &self.store).await? {
            Got::Same => {
                let record = kept.ok_or_else(|| Fail::Upstream(format!("{url}: not modified, though nothing was named")))?;
                (Record { checked, ..record }, Source::Checked)
            }
            Got::File { mut file, etag, last_modified } => {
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
