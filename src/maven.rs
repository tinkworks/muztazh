//! Maven repositories: Maven Central, Google's and the Gradle plugin portal, each under a path of its own.
//!
//! A repository is a tree of files. `maven-metadata.xml` lists versions and changes; everything else never does. Beside
//! each file its registry has a checksum, and a file is kept only if it matches. A build asks one repository after
//! another for each package, so "it isn't here" is an answer worth keeping too.

use std::sync::Arc;
use std::time::Duration;

use muztazh_tokens::{hex, is_sha256};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest as _, Sha256, Sha512};

use crate::answer::{Content, Found, Source};
use crate::arrival::{Arriving, Tell};
use crate::fail::Fail;
use crate::flight::{Flights, Landing};
use crate::rest::{Rest, WAIT_FILE, WAIT_INDEX, now};
use crate::store::{Incoming, Record, Store, digest};
use crate::upstream::{Got, Known, Upstream, check_base};

/// The largest list of versions, and the largest checksum file. Real ones are far smaller.
const MAX_METADATA: u64 = 16 << 20;
const MAX_SUM: u64 = 4 << 10;
/// The largest package file taken.
const MAX_FILE: u64 = 2 << 30;

const PLUGINS: &str = "gradle-plugins";
const METADATA: &str = "maven-metadata.xml";

/// How old "no such file" may get while upstream is down, in seconds: the file may have been published since.
const MISSING_LIMIT: u64 = 24 * 3600;

pub(crate) struct Config {
    pub(crate) central: String,
    pub(crate) google: String,
    pub(crate) plugins: String,
    /// Where the plugin portal keeps the files of plugins.
    pub(crate) plugin_files: String,
    pub(crate) ttl: Duration,
    pub(crate) stale: Duration,
}

pub(crate) struct Maven {
    inner: Arc<Inner>,
    flights: Flights<(Note, Source)>,
}

struct Inner {
    repos: [Repo; 3],
    plugin_files: String,
    ttl: u64,
    stale: u64,
    store: Arc<Store>,
    upstream: Arc<Upstream>,
}

struct Repo {
    /// Its part of the path here.
    name: &'static str,
    base: String,
    rest: Rest,
}

/// What a repository said about a path.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "lowercase")]
enum Note {
    File(Record),
    Missing {
        checked: u64,
    },
    /// Another of the repositories has it: the plugin portal sends on to Maven Central.
    Moved {
        to: String,
        checked: u64,
    },
}

impl Note {
    fn checked(&self) -> u64 {
        match self {
            Note::File(record) => record.checked,
            Note::Missing { checked } | Note::Moved { checked, .. } => *checked,
        }
    }
}

/// A path's file.
enum Reached {
    Here(Record, Source),
    Arriving(Arriving),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sum {
    Sha1,
    Sha256,
    Sha512,
    /// Passed on, and never what a file is checked against.
    Md5,
}

impl Sum {
    const ALL: [Sum; 4] = [Sum::Sha1, Sum::Sha256, Sum::Sha512, Sum::Md5];

    fn suffix(self) -> &'static str {
        match self {
            Sum::Sha1 => ".sha1",
            Sum::Sha256 => ".sha256",
            Sum::Sha512 => ".sha512",
            Sum::Md5 => ".md5",
        }
    }

    fn digits(self) -> usize {
        match self {
            Sum::Sha1 => 40,
            Sum::Sha256 => 64,
            Sum::Sha512 => 128,
            Sum::Md5 => 32,
        }
    }

    /// The checksum in a checksum file. Some have only that, some a file's name before or after it.
    fn read(self, text: &[u8]) -> Option<String> {
        let words = std::str::from_utf8(text).ok()?.split(|c: char| c.is_whitespace() || c == '=');
        let mut sums = words.filter(|w| w.len() == self.digits() && w.bytes().all(|b| b.is_ascii_hexdigit()));
        sums.next().map(str::to_ascii_lowercase)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Metadata,
    /// The checksum of the metadata: worked out from the copy here, or it could be of another version of it.
    MetadataSum(Sum),
    Sum(Sum),
    File,
}

/// What a path names, or `None` if it can't be in a repository.
fn kind(path: &str) -> Option<Kind> {
    let good = |part: &str| {
        !part.is_empty() && part != "." && part != ".." && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-+~".contains(&b))
    };
    if path.len() > 1024 || !path.split('/').all(good) {
        return None;
    }
    let (sum, plain) = match Sum::ALL.into_iter().find_map(|sum| Some((sum, path.strip_suffix(sum.suffix())?))) {
        Some((sum, plain)) => (Some(sum), plain),
        None => (None, path),
    };
    let (dir, file) = plain.rsplit_once('/')?;
    if file.is_empty() || Sum::ALL.iter().any(|sum| file.ends_with(sum.suffix())) {
        return None;
    }
    if file == METADATA {
        return Some(sum.map_or(Kind::Metadata, Kind::MetadataSum));
    }
    // GROUP/ARTIFACT/VERSION/FILE. Snapshots change under the same name, and none of these repositories has them.
    if dir.split('/').count() < 3 || dir.ends_with("-SNAPSHOT") {
        return None;
    }
    Some(sum.map_or(Kind::File, Kind::Sum))
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "pom" | "xml" => "application/xml",
        "jar" => "application/java-archive",
        "module" => "application/json",
        "sha1" | "sha256" | "sha512" | "md5" | "asc" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// The SHA-256 in an address where the plugin portal keeps `path`, or `None` if it isn't one:
/// `FILES/org.example/hello/1.0/SHA-256/hello-1.0.jar`.
fn plugin_file<'a>(files: &str, path: &str, to: &'a str) -> Option<&'a str> {
    let mut parts = path.rsplitn(4, '/');
    let (file, version, artifact, group) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let escaped = |part: &str| part.replace('+', "%2B");
    let before = format!("{files}/{}/{}/{}/", escaped(&group.replace('/', ".")), escaped(artifact), escaped(version));
    let sha256 = to.strip_prefix(&before)?.strip_suffix(&escaped(file))?.strip_suffix('/')?;
    is_sha256(sha256).then_some(sha256)
}

/// The key of a path's record. A hash, because a path can be longer than a file's name may be, and two that differ only
/// in case would be one file on some disks.
fn key(repo: &Repo, path: &str) -> String {
    let hash = hex(&Sha256::digest(path));
    format!("maven/{}/{}/{hash}", repo.name, &hash[..2])
}

impl Maven {
    pub(crate) fn new(config: Config, store: Arc<Store>, upstream: Arc<Upstream>) -> Result<Maven, String> {
        let repo = |name, base: &str| Ok::<_, String>(Repo { name, base: check_base(base)?, rest: Rest::default() });
        let inner = Inner {
            repos: [repo("central", &config.central)?, repo("google", &config.google)?, repo(PLUGINS, &config.plugins)?],
            plugin_files: check_base(&config.plugin_files)?,
            ttl: config.ttl.as_secs(),
            stale: config.stale.as_secs(),
            store,
            upstream,
        };
        Ok(Maven { inner: Arc::new(inner), flights: Flights::new() })
    }

    /// What is at `path` below `/maven/`. A package file may still be arriving if `whole` was asked for.
    pub(crate) async fn get(&self, path: &str, whole: bool) -> Result<Found, Fail> {
        let (name, path) = path.split_once('/').ok_or(Fail::Missing)?;
        let repo = self.inner.repo(name).ok_or(Fail::Missing)?;
        // Some clients escape these.
        let path = path.replace("%2B", "+").replace("%2b", "+").replace("%7E", "~").replace("%7e", "~");
        let kind = kind(&path).ok_or(Fail::Missing)?;
        let (record, source) = match kind {
            Kind::MetadataSum(sum) => {
                let (record, source) = self.record(repo, path.trim_end_matches(sum.suffix()), Kind::Metadata).await?;
                (self.inner.sum_of(&record, sum).await?, source)
            }
            // Of the file here, so that the two fit. Without it, the checksum its repository has is passed on.
            Kind::Sum(sum) if sum != Sum::Md5 => match self.inner.file_here(repo, path.trim_end_matches(sum.suffix())).await? {
                Some(record) => (self.inner.sum_of(&record, sum).await?, Source::Hit),
                None => self.record(repo, &path, kind).await?,
            },
            Kind::File => match self.reach(repo, &path, kind, whole).await? {
                Reached::Here(record, source) => (record, source),
                Reached::Arriving(file) => {
                    // Its SHA-256, which is the tag here, isn't known before its end.
                    let (content, source) = (Content::Arriving(file), Source::Miss);
                    return Ok(Found { content, etag: None, content_type: content_type(&path), max_age: None, source });
                }
            },
            _ => self.record(repo, &path, kind).await?,
        };
        let blob = self.inner.store.blob(&record.sha256).await?;
        let (file, length) = blob.ok_or_else(|| Fail::Internal(format!("{} is gone from the store", record.sha256)))?;
        Ok(Found {
            content: Content::Here(file, length),
            etag: Some(format!("\"{}\"", record.sha256)),
            content_type: content_type(&path),
            max_age: (kind != Kind::File).then_some(self.inner.ttl),
            source,
        })
    }

    async fn record(&self, repo: usize, path: &str, kind: Kind) -> Result<(Record, Source), Fail> {
        match self.reach(repo, path, kind, false).await? {
            Reached::Here(record, source) => Ok((record, source)),
            Reached::Arriving(_) => Err(Fail::Internal(format!("{path}: only package files are sent while they arrive"))),
        }
    }

    /// A file, from the repository asked or the one it sends on to.
    async fn reach(&self, repo: usize, path: &str, kind: Kind, whole: bool) -> Result<Reached, Fail> {
        let (mut at, mut old) = (repo, false);
        for _ in 0..2 {
            let note = match self.note(at, path, kind, whole).await? {
                Landing::Done(note) => note,
                Landing::Arriving(file) => return Ok(Reached::Arriving(file)),
            };
            match note {
                (Note::File(record), source) => return Ok(Reached::Here(record, source)),
                // The plugin portal sends on what it doesn't have, so this is its "no such file" too, and as old.
                (Note::Missing { .. }, _) if old => {
                    return Err(Fail::Upstream(format!("{path}: {} last said long ago that it isn't there", self.inner.repos[repo].name)));
                }
                (Note::Missing { .. }, _) => return Err(Fail::Missing),
                (Note::Moved { to, checked }, _) => {
                    old = now().saturating_sub(checked) >= MISSING_LIMIT;
                    at = self.inner.repo(&to).ok_or_else(|| Fail::Internal(format!("no repository {to}")))?;
                }
            }
        }
        Err(Fail::Upstream(format!("{path}: sent on more than once")))
    }

    async fn note(&self, repo: usize, path: &str, kind: Kind, whole: bool) -> Result<Landing<(Note, Source)>, Fail> {
        if let Some(note) = self.inner.settled(repo, path, kind).await? {
            return Ok(Landing::Done((note, Source::Hit)));
        }
        let copy = self.inner.kept(repo, path).await?.filter(|note| self.inner.usable(note));
        let inner = Arc::clone(&self.inner);
        let owned = path.to_owned();
        let key = key(&self.inner.repos[repo], path);
        let fetch = self.flights.file(&key, whole, |tell| async move { inner.fetch(repo, &owned, kind, &tell).await });
        let Some(copy) = copy else { return fetch.await };
        self.inner.repos[repo].rest.unless(path, fetch).await.unwrap_or(Ok(Landing::Done((copy, Source::Stale))))
    }
}

impl Inner {
    fn repo(&self, name: &str) -> Option<usize> {
        self.repos.iter().position(|repo| repo.name == name)
    }

    /// What was noted about a path, unless it is of a file that is gone from the store.
    async fn kept(&self, repo: usize, path: &str) -> Result<Option<Note>, Fail> {
        let note = self.store.record::<Note>(&key(&self.repos[repo], path)).await?;
        let Some(Note::File(record)) = &note else { return Ok(note) };
        let here = if path.ends_with(METADATA) {
            self.store.read(&record.sha256).await?.is_some()
        } else {
            self.store.blob(&record.sha256).await?.is_some()
        };
        Ok(if here { note } else { None })
    }

    /// Whether a note may answer while upstream doesn't.
    fn usable(&self, note: &Note) -> bool {
        let limit = if matches!(note, Note::Missing { .. }) { self.stale.min(MISSING_LIMIT) } else { self.stale };
        now().saturating_sub(note.checked()) < limit
    }

    /// The record of a file that is here, from this repository or the one it was sent on to.
    async fn file_here(&self, repo: usize, path: &str) -> Result<Option<Record>, Fail> {
        let note = match self.kept(repo, path).await? {
            Some(Note::Moved { to, .. }) => match self.repo(&to) {
                Some(to) => self.kept(to, path).await?,
                None => None,
            },
            note => note,
        };
        Ok(if let Some(Note::File(record)) = note { Some(record) } else { None })
    }

    /// The note that answers without asking upstream.
    async fn settled(&self, repo: usize, path: &str, kind: Kind) -> Result<Option<Note>, Fail> {
        let Some(note) = self.kept(repo, path).await? else { return Ok(None) };
        let settled = now().saturating_sub(note.checked()) < self.ttl
            // A file never changes, nor does it where it was sent on to.
            || kind == Kind::File && self.file_here(repo, path).await?.is_some();
        Ok(settled.then_some(note))
    }

    async fn fetch(&self, repo: usize, path: &str, kind: Kind, tell: &Tell) -> Result<(Note, Source), Fail> {
        // Another fetch may have ended between the look and this one's start.
        if let Some(note) = self.settled(repo, path, kind).await? {
            return Ok((note, Source::Hit));
        }
        let kept = self.kept(repo, path).await?;
        let limit = if kind == Kind::File { WAIT_FILE } else { WAIT_INDEX };
        let late = |_| Fail::Upstream(format!("{}: not all of it came in {} s", self.url(repo, path), limit.as_secs()));
        let got = tokio::time::timeout(limit, self.ask(repo, path, kind, kept, tell)).await.map_err(late).flatten();
        match &got {
            Ok((note, _)) => {
                // A full disk loses the note, not the answer: the next request asks upstream again.
                if let Err(error) = self.store.set_record(&key(&self.repos[repo], path), note).await {
                    eprintln!("muztazh: the record of {path}: {error}");
                }
            }
            Err(fail) => eprintln!("muztazh: {fail}"),
        }
        got
    }

    fn url(&self, repo: usize, path: &str) -> String {
        format!("{}/{}", self.repos[repo].base, path.replace('+', "%2B"))
    }

    async fn ask(&self, repo: usize, path: &str, kind: Kind, kept: Option<Note>, tell: &Tell) -> Result<(Note, Source), Fail> {
        let url = self.url(repo, path);
        let checked = now();
        let kept = kept.and_then(|note| if let Note::File(record) = note { Some(record) } else { None });
        let known =
            kept.as_ref().map_or_else(Known::default, |r| Known { etag: r.etag.as_deref(), last_modified: r.last_modified.as_deref() });
        let max = match kind {
            Kind::Metadata | Kind::MetadataSum(_) => MAX_METADATA,
            Kind::Sum(_) => MAX_SUM,
            Kind::File => MAX_FILE,
        };
        let (mut file, etag, last_modified, sha1) =
            match self.upstream.get(&url, &known, max, &self.store, (kind == Kind::File).then_some(tell)).await {
                Err(Fail::Missing) => return Ok((Note::Missing { checked }, Source::Miss)),
                Err(fail) => {
                    // Here and not for any failure: where the portal keeps plugins may be down while it is up.
                    if matches!(fail, Fail::Upstream(_)) {
                        self.repos[repo].rest.begin();
                    }
                    return Err(fail);
                }
                Ok(Got::Moved(to)) => {
                    if kind == Kind::File
                        && self.repos[repo].name == PLUGINS
                        && let Some(sha256) = plugin_file(&self.plugin_files, path, &to)
                    {
                        let record = self.plugin(&to, sha256, tell).await?;
                        return Ok((Note::File(Record { checked, ..record }), Source::Miss));
                    }
                    // Only to the same path of another repository here: an answer doesn't pick the host that is asked.
                    let other = (0..self.repos.len()).find(|other| *other != repo && self.url(*other, path) == to);
                    let other = other.ok_or_else(|| Fail::Upstream(format!("{url}: sent on to {to}")))?;
                    return Ok((Note::Moved { to: self.repos[other].name.to_owned(), checked }, Source::Miss));
                }
                Ok(Got::Same) => {
                    let record = kept.ok_or_else(|| Fail::Upstream(format!("{url}: not modified, though nothing was named")))?;
                    return Ok((Note::File(Record { checked, ..record }), Source::Checked));
                }
                Ok(Got::File { file, etag, last_modified, sha1 }) => (file, etag, last_modified, sha1),
            };
        match kind {
            Kind::Metadata | Kind::MetadataSum(_) => {
                let text = file.read().await?;
                let has = |part: &[u8]| text.windows(part.len()).any(|w| w == part);
                if !has(b"<metadata") || !has(b"</metadata>") {
                    return Err(Fail::Upstream(format!("{url}: not a list of versions")));
                }
                // Only the header of the same answer: a checksum file may be of another version of the list.
                if let Some(published) = sha1.and_then(|text| Sum::Sha1.read(text.as_bytes())) {
                    let ours = file.digest::<Sha1>().await?;
                    if ours != published {
                        return Err(Fail::Upstream(format!("{url}: its sha1 is {ours}, and its repository says {published}")));
                    }
                }
            }
            Kind::Sum(sum) => {
                if sum.read(&file.read().await?).is_none() {
                    return Err(Fail::Upstream(format!("{url}: not a checksum")));
                }
            }
            Kind::File => self.check(repo, path, &mut file, sha1).await?,
        }
        let sha256 = self.store.keep(*file, None).await?;
        Ok((Note::File(Record { sha256, etag, last_modified, checked }), Source::Miss))
    }

    /// Fetches a file from where the plugin portal keeps it, if it has the SHA-256 that the portal named.
    async fn plugin(&self, url: &str, sha256: &str, tell: &Tell) -> Result<Record, Fail> {
        match self.upstream.get(url, &Known::default(), MAX_FILE, &self.store, Some(tell)).await {
            Ok(Got::File { file, .. }) => match self.store.keep(*file, Some(sha256)).await {
                Ok(sha256) => Ok(Record { sha256, etag: None, last_modified: None, checked: 0 }),
                Err(Fail::Mismatch(why)) => Err(Fail::Mismatch(format!("{url}: {why}"))),
                Err(fail) => Err(fail),
            },
            // The portal has just said that it is there.
            Ok(Got::Same | Got::Moved(_)) | Err(Fail::Missing) => {
                Err(Fail::Upstream(format!("{url}: not there, though the portal says so")))
            }
            Err(fail) => Err(fail),
        }
    }

    /// Compares a file with what its repository publishes: the header its answer had, or else the first checksum file
    /// there is.
    async fn check(&self, repo: usize, path: &str, file: &mut Incoming, header: Option<String>) -> Result<(), Fail> {
        let mut published = header.and_then(|text| Some((Sum::Sha1, Sum::Sha1.read(text.as_bytes())?)));
        for sum in [Sum::Sha1, Sum::Sha256, Sum::Sha512] {
            if published.is_some() {
                break;
            }
            let url = self.url(repo, &format!("{path}{}", sum.suffix()));
            match self.upstream.get(&url, &Known::default(), MAX_SUM, &self.store, None).await {
                Ok(Got::File { file: mut text, .. }) => {
                    let read = sum.read(&text.read().await?);
                    published = Some((sum, read.ok_or_else(|| Fail::Upstream(format!("{url}: not a checksum")))?));
                }
                Ok(Got::Same | Got::Moved(_)) | Err(Fail::Missing) => {}
                Err(fail) => return Err(fail),
            }
        }
        let url = self.url(repo, path);
        let Some((sum, published)) = published else {
            return Err(Fail::Mismatch(format!("{url}: its repository has no checksum for it")));
        };
        let ours = match sum {
            Sum::Sha256 => file.digest::<Sha256>().await?,
            Sum::Sha512 => file.digest::<Sha512>().await?,
            Sum::Sha1 | Sum::Md5 => file.digest::<Sha1>().await?,
        };
        if ours == published {
            return Ok(());
        }
        Err(Fail::Mismatch(format!("{url}: its {} is {ours}, and its repository says {published}", &sum.suffix()[1..])))
    }

    async fn sum_of(&self, of: &Record, sum: Sum) -> Result<Record, Fail> {
        let Some((file, _)) = self.store.blob(&of.sha256).await? else {
            return Err(Fail::Internal(format!("{} is gone from the store", of.sha256)));
        };
        let text = match sum {
            Sum::Sha1 => digest::<Sha1>(file).await?,
            Sum::Sha256 => digest::<Sha256>(file).await?,
            Sum::Sha512 => digest::<Sha512>(file).await?,
            // Every client that asks for it asks for SHA-1 too.
            Sum::Md5 => return Err(Fail::Missing),
        };
        let mut incoming = self.store.incoming().await?;
        incoming.write(text.as_bytes()).await?;
        let sha256 = self.store.keep(incoming, None).await?;
        Ok(Record { sha256, ..of.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_path_names() {
        for (path, want) in [
            ("junit/junit/4.13.2/junit-4.13.2.jar", Kind::File),
            ("junit/junit/4.13.2/junit-4.13.2.jar.asc", Kind::File),
            ("junit/junit/4.13.2/junit-4.13.2.jar.sha1", Kind::Sum(Sum::Sha1)),
            ("junit/junit/4.13.2/junit-4.13.2.jar.asc.sha512", Kind::Sum(Sum::Sha512)),
            ("a/b/1.0+c~d/b-1.0+c~d.pom.md5", Kind::Sum(Sum::Md5)),
            ("junit/junit/maven-metadata.xml", Kind::Metadata),
            ("org/apache/maven/plugins/maven-metadata.xml", Kind::Metadata),
            ("junit/junit/maven-metadata.xml.sha256", Kind::MetadataSum(Sum::Sha256)),
        ] {
            assert_eq!(kind(path), Some(want), "{path}");
        }
        let long = format!("a/b/1/{}", "x".repeat(1024));
        for bad in [
            "",
            "/",
            "a",
            "a/b/c.jar",
            "a/b/1/",
            "a//1/b.jar",
            "a/../1/b.jar",
            "a/b/./b.jar",
            "/a/b/1/b.jar",
            "a/b/1/b%2f.jar",
            "a/b/1/b.jar?x",
            "a/b/1/b.jar.sha1.sha1",
            "a/b/1/.sha1",
            "a/b/1-SNAPSHOT/b-1-SNAPSHOT.jar",
            &long,
        ] {
            assert_eq!(kind(bad), None, "{bad}");
        }
    }

    #[test]
    fn where_the_portal_keeps_a_plugin() {
        let (sum, path) = ("0a".repeat(32), "org/example/hello/1.0+2/hello-1.0+2.jar");
        let to = |before: &str, after: &str| format!("{before}/{sum}/{after}");
        let good = to("https://f/org.example/hello/1.0%2B2", "hello-1.0%2B2.jar");
        assert_eq!(plugin_file("https://f", path, &good), Some(&sum[..]));
        for bad in [
            to("https://g/org.example/hello/1.0%2B2", "hello-1.0%2B2.jar"),
            to("https://f/org.example/hello/1.1", "hello-1.0%2B2.jar"),
            to("https://f/org.example/hello/1.0%2B2", "other-1.0%2B2.jar"),
            good.replace("0a0a", "0a"),
            good.replace("0a0a", "../a"),
            "https://f/org.example/hello/1.0%2B2/hello-1.0%2B2.jar".to_owned(),
        ] {
            assert_eq!(plugin_file("https://f", path, &bad), None, "{bad}");
        }
    }

    #[test]
    fn checksum_files_as_they_are_found() {
        let sum = "8ac9e16d933b6fb43bc7f576336b8f4d7eb5ba12";
        for text in [sum.to_owned(), format!("{sum}\n"), format!("{sum}  junit.jar"), format!("SHA1(junit.jar)= {sum}"), sum.to_uppercase()]
        {
            assert_eq!(Sum::Sha1.read(text.as_bytes()).as_deref(), Some(sum), "{text}");
        }
        for bad in ["", "<html>", &sum[1..], &format!("{sum}0")] {
            assert_eq!(Sum::Sha1.read(bad.as_bytes()), None, "{bad}");
        }
    }
}
