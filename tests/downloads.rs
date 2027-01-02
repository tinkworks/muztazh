//! Plain downloads in Cloudflare's own runtime, from hosts on this machine.

#[expect(dead_code, reason = "some of it is for the formats' tests")]
mod support;

use md5::{Digest as _, Md5};
use sha2::Sha256;
use support::r2::base64;
use support::worker::Worker;
use support::{Mood, Registry, scratch};

const RELEASE: &str = "o/r/releases/download/v1/tool.zip";
const ARCHIVE: &str = "o/r/archive/refs/tags/v1.tar.gz";
const SOURCE: &str = "modules/m/1.0/source.json";
const GRADLE: &str = "distributions/gradle-1.0-bin.zip";

struct World {
    /// Bazel's three hosts.
    bazel: Registry,
    github: Registry,
    /// Where GitHub has the files of releases, and where it packs archives.
    releases: Registry,
    archives: Registry,
    gradle: Registry,
    gradle_files: Registry,
    dir: std::path::PathBuf,
}

/// As Google's storage says it, beside another.
fn google(content: &str) -> String {
    format!("x-goog-hash: crc32c=1kFuMg==,md5={}\r\n", base64(&Md5::digest(content)))
}

fn microsoft(content: &str) -> String {
    format!("x-ms-blob-content-md5: {}\r\n", base64(&Md5::digest(content)))
}

fn send_on(from: &Registry, path: &str, to: &Registry, there: &str) {
    from.put_with(&format!("/{path}"), "", &format!("location: {}/{there}\r\n", to.url));
}

fn world(name: &str) -> World {
    let new = Registry::start;
    let world =
        World { bazel: new(), github: new(), releases: new(), archives: new(), gradle: new(), gradle_files: new(), dir: scratch(name) };
    world.bazel.put_with(&format!("/{SOURCE}"), "{\"url\": 1}", &google("{\"url\": 1}"));
    send_on(&world.github, RELEASE, &world.releases, "kept/1?sig=x");
    world.releases.put_with("/kept/1?sig=x", "the tool", &microsoft("the tool"));
    send_on(&world.github, ARCHIVE, &world.archives, "o/r/tar.gz/refs/tags/v1");
    // It is packed when it is asked for, so nobody knows its length.
    world.archives.put_with("/o/r/tar.gz/refs/tags/v1", "a\r\nthe source\r\n0\r\n\r\n", "no-length: 1\r\ntransfer-encoding: chunked\r\n");
    // Gradle's goes over GitHub, and only Gradle has its checksum.
    let release = "gradle/gradle-distributions/releases/download/v1.0.0/gradle-1.0-bin.zip";
    send_on(&world.gradle, GRADLE, &world.github, release);
    send_on(&world.github, release, &world.releases, "kept/2");
    world.releases.put("/kept/2", "gradle");
    world.gradle_files.put(&format!("/{GRADLE}.sha256"), format!("{:x}", Sha256::digest("gradle")));
    world
}

impl World {
    fn worker(&self, settings: &[(&str, &str)]) -> Worker {
        let mut all = vec![("DOWNLOAD_REGISTRY", self.bazel.url.as_str()), ("DOWNLOAD_MIRROR", &self.bazel.url)];
        all.extend([("DOWNLOAD_BAZEL", self.bazel.url.as_str()), ("DOWNLOAD_GITHUB", &self.github.url)]);
        all.extend([("DOWNLOAD_GITHUB_RELEASES", self.releases.url.as_str()), ("DOWNLOAD_GITHUB_ARCHIVES", &self.archives.url)]);
        all.extend([("DOWNLOAD_GRADLE", self.gradle.url.as_str()), ("DOWNLOAD_GRADLE_FILES", &self.gradle_files.url)]);
        all.extend(settings);
        Worker::start(&self.dir, &all)
    }

    fn mood(&self, mood: Mood) {
        for host in [&self.bazel, &self.github, &self.releases, &self.archives, &self.gradle, &self.gradle_files] {
            host.mood(mood);
        }
    }
}

fn ask(host: &str, path: &str) -> String {
    format!("/download/{host}/{path}")
}

#[test]
fn a_download_is_fetched_once_from_where_its_host_sends_on_to() {
    let world = world("downloads");
    let worker = world.worker(&[]);
    let all = [
        (ask("github.com", RELEASE), "the tool"),
        (ask("github.com", ARCHIVE), "the source"),
        (ask("services.gradle.org", GRADLE), "gradle"),
    ];
    for source in ["miss", "hit"] {
        for (path, content) in &all {
            let answer = worker.get(path);
            assert_eq!((answer.status, answer.header("x-cache")), (200, source), "{path}");
            assert_eq!(String::from_utf8(answer.body.clone()).unwrap(), *content);
            // One on GitHub may be replaced under its tag, and then has to be deleted here.
            let keep = if path.contains("github.com") { "max-age=3600, must-revalidate" } else { "max-age=31536000, immutable" };
            assert_eq!(answer.header("x-keep"), format!("200 public, {keep}"));
        }
        // The second time nobody is there to ask.
        world.mood(Mood::Down);
    }
    assert_eq!(world.releases.asked("/kept/1?sig=x"), 1);
    // And one that nobody has a checksum for may be wrong.
    world.mood(Mood::Well);
    world.bazel.put("/e.zip", "whatever");
    assert_eq!(worker.get(&ask("mirror.bazel.build", "e.zip")).header("x-keep"), "200 public, max-age=3600, must-revalidate");
    world.mood(Mood::Down);
    let metrics = world.worker(&[("SHOW_METRICS", "yes")]).get(&all[0].0).header("x-metrics").to_owned();
    assert!(metrics.contains("\"github.com\",\"502\""), "{metrics}");
    // Who has no token gets nothing.
    assert_eq!(worker.muztazh.get(&all[0].0, &[]).status, 401);
}

#[test]
fn what_bazels_registry_says_is_checked_when_due() {
    let world = world("downloads-registry");
    let worker = world.worker(&[("INDEX_SECONDS", "0"), ("SETTLED_SECONDS", "0")]);
    let path = ask("bcr.bazel.build", SOURCE);
    let answer = worker.get(&path);
    assert_eq!((answer.status, answer.header("content-type"), &answer.body[..]), (200, "application/json", &b"{\"url\": 1}"[..]));
    assert_eq!(worker.get(&path).header("x-cache"), "checked");
    world.bazel.put_with(&format!("/{SOURCE}"), "{\"url\": 22}", &google("{\"url\": 22}"));
    assert_eq!(worker.get(&path).body, b"{\"url\": 22}");
    // One that came damaged isn't kept.
    world.bazel.put_with(&format!("/{SOURCE}"), "{\"url\": 333}", &google("{\"url\": 334}"));
    let answer = worker.get(&path);
    assert_eq!((answer.header("x-cache"), &answer.body[..]), ("stale", &b"{\"url\": 22}"[..]));
    assert_eq!(worker.get(&ask("bcr.bazel.build", "modules/none/metadata.json")).status, 404);
}

#[test]
fn what_bazels_registry_says_of_a_version_is_good_for_a_day() {
    let world = world("downloads-settled");
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    let list = "modules/m/metadata.json";
    world.bazel.put(&format!("/{list}"), "{}");
    let of = |path: &str| {
        let answer = worker.get(&ask("bcr.bazel.build", path));
        let keep = answer.header("cache-control").split_once("max-age=").unwrap().1;
        (answer.header("x-cache").to_owned(), keep.split(',').next().unwrap().parse::<u32>().unwrap())
    };
    let (source, seconds) = of(SOURCE);
    assert!(source == "miss" && (86_000..=86_400).contains(&seconds), "{source} {seconds}");
    assert_eq!(of(list), ("miss".to_owned(), 0));
    // Not asked for again, while the list of versions is.
    assert!(["edge", "hit"].contains(&of(SOURCE).0.as_str()));
    assert_eq!(of(list).0, "checked");
}

#[test]
fn a_damaged_download_is_an_error_and_not_kept() {
    let world = world("downloads-damaged");
    let worker = world.worker(&[]);
    world.releases.put_with("/kept/1?sig=x", "the t00l", &microsoft("the tool"));
    world.releases.put("/kept/2", "grad1e");
    world.bazel.put_with("/a/b.zip", "damaged", &google("whole"));
    let damaged = [ask("github.com", RELEASE), ask("services.gradle.org", GRADLE), ask("mirror.bazel.build", "a/b.zip")];
    for path in &damaged {
        let answer = worker.get(path);
        // A signature in an address isn't for everybody.
        assert!(answer.status == 502 && !String::from_utf8_lossy(&answer.body).contains("sig="), "{path}");
    }
    // Gradle's own checksum counts, and not what another host has of a file.
    world.releases.put_with("/kept/2", "forged", &microsoft("forged"));
    assert_eq!(worker.get(&damaged[1]).status, 502);
    world.releases.put("/kept/2", "gradle");
    let missing = ask("services.gradle.org", "distributions/gradle-2.0-bin.zip");
    world.gradle.put("/distributions/gradle-2.0-bin.zip", "gradle");
    assert_eq!(worker.get(&missing).status, 502);
    world.gradle_files.put(&format!("/{GRADLE}.sha256"), "<html>");
    assert_eq!(worker.get(&damaged[1]).status, 502);
    // A page in place of a file that nobody has a checksum for, and one that is too large.
    let page = "content-type: text/html; charset=utf-8\r\n";
    for (headers, why) in [(page, "a page and no file\n"), ("content-length: 2147483649\r\n", "are too many\n")] {
        world.bazel.put_with("/c.zip", "<html>", headers);
        let answer = worker.get(&ask("mirror.bazel.build", "c.zip"));
        assert!(answer.status == 502 && answer.body.ends_with(why.as_bytes()), "{answer:?}");
    }
    // One that is packed when asked for has to fit into memory.
    let large = "x".repeat((32 << 20) + 1);
    let chunked = format!("{:x}\r\n{large}\r\n0\r\n\r\n", large.len());
    world.bazel.put_with("/d.zip", chunked, "no-length: 1\r\ntransfer-encoding: chunked\r\n");
    assert_eq!(worker.get(&ask("mirror.bazel.build", "d.zip")).status, 502);
    // One that GitHub says is there, and isn't.
    send_on(&world.github, "o/r/releases/download/v2/tool.zip", &world.releases, "kept/none");
    assert_eq!(worker.get(&ask("github.com", "o/r/releases/download/v2/tool.zip")).status, 502);
    // And one cut off.
    world.releases.put("/kept/1?sig=x", "the tool");
    world.mood(Mood::CutsOff);
    for path in [&damaged[0], &ask("github.com", ARCHIVE)] {
        assert_eq!(worker.get(path).status, 502, "{path}");
    }
    assert_eq!(worker.r2.keys("download/"), [""; 0]);
}

#[test]
fn a_host_sends_on_only_to_where_it_has_its_files() {
    let world = world("downloads-elsewhere");
    let worker = world.worker(&[]);
    let elsewhere = Registry::start();
    elsewhere.put("/kept/1", "another");
    let path = ask("github.com", RELEASE);
    let bad = |from: &Registry, at: &str, to: &str, path: &str| {
        from.put_with(&format!("/{at}"), "", &format!("location: {to}\r\n"));
        let answer = worker.get(path);
        assert_eq!(answer.status, 502, "{to}: {}", String::from_utf8_lossy(&answer.body));
    };
    let own = &world.github.url;
    for to in [
        format!("{}/kept/1", elsewhere.url),
        format!("{}@{}/kept/1", world.releases.url, &elsewhere.url["http://".len()..]),
        format!("{}/o/r/zip/v1", world.archives.url),
        format!("{own}/login"),
        format!("{own}/{ARCHIVE}"),
        format!("{own}/{RELEASE}"),
        "/login".to_owned(),
    ] {
        bad(&world.github, RELEASE, &to, &path);
    }
    // Gradle's are in one repository, and Bazel's hosts have theirs themselves.
    send_on(&world.github, RELEASE, &world.releases, "kept/1?sig=x");
    assert_eq!(worker.get(&path).body, b"the tool");
    worker.r2.take(&path[1..]);
    let asked = world.releases.asked("/kept/1?sig=x");
    bad(&world.gradle, GRADLE, &format!("{own}/{RELEASE}"), &ask("services.gradle.org", GRADLE));
    assert_eq!(world.releases.asked("/kept/1?sig=x"), asked, "it has another checksum, so it is a 502 anyway");
    bad(&world.bazel, "a/b.zip", &format!("{}/kept/2", world.releases.url), &ask("mirror.bazel.build", "a/b.zip"));
    bad(&world.bazel, SOURCE, &format!("{}/kept/2", world.releases.url), &ask("bcr.bazel.build", SOURCE));
    assert_eq!((elsewhere.asked_at_all(), worker.r2.keys("download/")), (0, vec![]));
    // For ever in a circle.
    let (one, two) = ("a/r/releases/download/v1/tool.zip", "b/r/releases/download/v1/tool.zip");
    send_on(&world.github, one, &world.github, two);
    bad(&world.github, two, &format!("{own}/{one}"), &ask("github.com", one));
}

#[test]
fn a_repository_that_was_renamed_is_found() {
    let world = world("downloads-renamed");
    let worker = world.worker(&[]);
    send_on(&world.github, "old/r/releases/download/v1/tool.zip", &world.github, RELEASE);
    world.github.put_with("/old/r/archive/refs/tags/v1.tar.gz", "", &format!("location: /{ARCHIVE}\r\n"));
    assert_eq!(worker.get(&ask("github.com", "old/r/releases/download/v1/tool.zip")).body, b"the tool");
    assert_eq!(worker.get(&ask("github.com", "old/r/archive/refs/tags/v1.tar.gz")).body, b"the source");
}

/// A branch's archive looks like a tag's. Kept, it would be the same for ever.
#[test]
fn what_changes_is_refused() {
    let world = world("downloads-branch");
    let worker = world.worker(&[]);
    let commit = "7fd1a60b01f91b314f59955a4e4d4e80d8edf11d";
    for (name, to) in [
        ("next", "refs/heads/next"),
        ("refs/pull/1/head", "refs/pull/1/head"),
        ("HEAD", commit),
        ("next~1", commit),
        ("none", "none"),
        ("master", "next"),
        ("7fd1a60", commit),
    ] {
        let there = format!("o/r/zip/{to}");
        send_on(&world.github, &format!("o/r/archive/{name}.zip"), &world.archives, &there);
        world.archives.put(&format!("/{there}"), "packed");
    }
    let get = |name: &str| {
        let answer = worker.get(&ask("github.com", &format!("o/r/archive/{name}.zip")));
        format!("{} {}", answer.status, String::from_utf8(answer.body).unwrap())
    };
    assert_eq!(get("next"), "403 next changes, and a file here never does: name a tag or a commit\n");
    for name in ["refs/pull/1/head", "HEAD", "next~1", "master"] {
        assert!(get(name).starts_with(&format!("403 {name} changes")), "{name}");
    }
    // A tag that isn't there: GitHub sends on all the same.
    send_on(&world.github, "o/r/archive/refs/tags/none.zip", &world.archives, "o/r/zip/refs/tags/none");
    assert_eq!(get("refs/tags/none"), "404 not found\n");
    assert_eq!((get("none"), get("7fd1a60")), ("404 not found\n".to_owned(), "200 packed".to_owned()));
    assert_eq!(worker.r2.keys("download/"), ["download/github.com/o/r/archive/7fd1a60.zip"]);
}

#[test]
fn a_tag_with_a_slash_or_a_plus_is_found_however_it_is_written() {
    let world = world("downloads-tag");
    let worker = world.worker(&[]);
    send_on(&world.github, "o/r/releases/download/a/v1%2B2/tool.zip", &world.releases, "kept/1?sig=x");
    for tag in ["a/v1+2", "a%2Fv1%2B2", "a%2fv1%2b2"] {
        assert_eq!(worker.get(&ask("github.com", &format!("o/r/releases/download/{tag}/tool.zip"))).body, b"the tool", "{tag}");
    }
    assert_eq!(world.releases.asked("/kept/1?sig=x"), 1);
    // Gradle's own checksum is asked for in the same spelling.
    let at = "distributions/gradle-1.0%2B1-bin.zip";
    world.gradle.put(&format!("/{at}"), "gradle");
    world.gradle_files.put(&format!("/{at}.sha256"), format!("{:x}", Sha256::digest("gradle")));
    assert_eq!(worker.get(&ask("services.gradle.org", "distributions/gradle-1.0+1-bin.zip")).body, b"gradle");
    // What has a checksum may be a page.
    world.bazel.put_with("/page.html", "<html>", &format!("content-type: text/html\r\n{}", google("<html>")));
    assert_eq!(worker.get(&ask("mirror.bazel.build", "page.html")).body, b"<html>");
}

#[test]
fn a_release_of_today_is_held() {
    let world = world("downloads-held");
    let worker = world.worker(&[]);
    // HTTP's own form of a time, and far enough ahead for any day this runs on.
    let new = "last-modified: Fri, 01 Jan 2100 00:00:00 GMT\r\n";
    world.releases.put_with("/kept/1?sig=x", "the tool", &format!("{}{new}", microsoft("the tool")));
    world.releases.put_with("/kept/2", "gradle", new);
    for (path, name) in [
        (ask("github.com", RELEASE), "muztazh-held: o/r v1 "),
        (ask("services.gradle.org", GRADLE), "muztazh-held: gradle/gradle-distributions v1.0.0 "),
    ] {
        let answer = worker.get(&path);
        let why = String::from_utf8(answer.body).unwrap();
        assert!(answer.status == 403 && why.starts_with(name), "{}: {why}", answer.status);
    }
    assert_eq!(worker.r2.keys("download/"), [""; 0]);
    let worker = {
        drop(worker);
        world.worker(&[("INDEX_SECONDS", "0")])
    };
    worker.r2.put("let-through", "github O/* v1\n");
    assert_eq!(worker.get(&ask("github.com", RELEASE)).body, b"the tool");
    assert_eq!(worker.get(&ask("services.gradle.org", GRADLE)).status, 403);
}

#[test]
fn a_large_download_is_sent_while_it_arrives() {
    let world = world("downloads-large");
    let worker = world.worker(&[("SLOW_SECONDS", "1")]);
    let large = "a large tool ".repeat(100_000);
    // One with a checksum, and one that nobody has one for.
    for (at, headers) in [("a.zip", google(&large)), ("b.zip", String::new())] {
        world.bazel.put_with(&format!("/{at}"), large.as_str(), &headers);
    }
    world.bazel.put_with("/wrong.zip", large.as_str(), &google("another"));
    world.mood(Mood::Pauses);
    let mut asked = ["a.zip", "b.zip", "wrong.zip"].map(|at| worker.begin("GET", &ask("mirror.bazel.build", at), &[]));
    for begun in &mut asked {
        begun.wait_for(200_000);
    }
    world.mood(Mood::Well);
    let [first, second, wrong] = asked.map(support::Begun::end);
    assert!(first.body == large.as_bytes() && second.body == large.as_bytes());
    assert!(wrong.body.len() < large.len());
}
