//! Gradle against muztazh, and muztazh against three repositories that count what they are asked.
//!
//! Gradle is the one on the `PATH`, or `$GRADLE`. GitHub's runners have it.

#[expect(dead_code, reason = "some of it is for the other formats' tests")]
mod support;

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use muztazh_tokens::date;
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use support::worker::{Worker, setup};
use support::{Answer, Mood, Registry, scratch};

const POM: &str = "org/example/tiny/1.0/tiny-1.0.pom";
const JAR: &str = "org/example/tiny/1.0/tiny-1.0.jar";
const LIST: &str = "org/example/tiny/maven-metadata.xml";
const MARKER: &str = "org/example/hello/org.example.hello.gradle.plugin/1.0/org.example.hello.gradle.plugin-1.0.pom";
/// The directory of the plugin's own files.
const PLUGIN: &str = "org/example/hello/hello/1.0";
const EMPTY_ZIP: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
const JAR_TEXT: &str = "no real jar, and Gradle doesn't look";

/// How the plugin portal names Central. Nobody is there: it is a copy that is asked.
const CENTRAL: &str = "https://central.invalid/maven2";
/// For Java that lives for one small build: compiled quickly, not well, and with one thread to clean up.
const JVM: &str = "-Xmx512m -XX:MaxMetaspaceSize=384m -XX:TieredStopAtLevel=1 -XX:+UseSerialGC";

fn sha1(bytes: &str) -> String {
    format!("{:x}", Sha1::digest(bytes))
}

/// A day counted from today, as `2026-12-29`.
fn day_text(day: i64) -> String {
    let today = date::of(std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs());
    date::write(today.checked_add_signed(day).unwrap())
}

/// A day counted from today, as `Last-Modified` has it.
fn day_of(day: i64) -> String {
    let today = date::of(std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs());
    let number = today.checked_add_signed(day).unwrap();
    let text = date::write(number);
    let (month, week) = ("JanFebMarAprMayJunJulAugSepOctNovDec", "ThuFriSatSunMonTueWed");
    let part = |names: &'static str, at: usize| &names[at * 3..at * 3 + 3];
    let month = part(month, text[5..7].parse::<usize>().unwrap() - 1);
    format!("{}, {} {month} {} 00:00:00 GMT", part(week, usize::try_from(number % 7).unwrap()), &text[8..10], &text[..4])
}

/// As a real list has it: with the latest version, and when the list was changed.
fn dated_list(versions: &[&str], day: i64) -> String {
    let today = date::of(std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs());
    let updated = date::write(today.checked_add_signed(day).unwrap()).replace('-', "");
    let last = versions.last().unwrap();
    list(versions)
        .replace("<versioning>", &format!("<versioning><latest>{last}</latest><release>{last}</release>"))
        .replace("</versioning>", &format!("<lastUpdated>{updated}000000</lastUpdated></versioning>"))
}

fn list(versions: &[&str]) -> String {
    let versions = versions.join("</version><version>");
    format!(
        "<?xml version=\"1.0\"?>\n<metadata><groupId>org.example</groupId><artifactId>tiny</artifactId>\
         <versioning><versions><version>{versions}</version></versions></versioning></metadata>\n"
    )
}

/// A file with its checksum in the header of the answer, as Maven Central has it.
fn put(registry: &Registry, path: &str, content: &str) {
    registry.put_with(&format!("/{path}"), content, &format!("x-checksum-sha1: {}\r\n", sha1(content)));
}

/// Maven Central with one package, Google's repository with nothing, and the plugin portal with one plugin.
struct World {
    dir: PathBuf,
    central: Registry,
    google: Registry,
    plugins: Registry,
    /// Where the portal keeps the plugin's own files.
    plugin_files: Registry,
}

fn world(name: &str) -> World {
    let world = World {
        dir: scratch(name),
        central: Registry::start(),
        google: Registry::start(),
        plugins: Registry::start(),
        plugin_files: Registry::start(),
    };
    let pom = "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId><artifactId>tiny</artifactId>\
               <version>1.0</version></project>";
    for (path, text) in [(POM, pom), (JAR, JAR_TEXT)] {
        world.central.put(&format!("/{path}"), text);
        world.central.put(&format!("/{path}.sha1"), sha1(text));
    }
    world.central.put(&format!("/{LIST}"), list(&["1.0"]));
    let pom = |artifact: &str, more: &str| {
        format!(
            "<project><modelVersion>4.0.0</modelVersion><groupId>org.example.hello</groupId>\
             <artifactId>{artifact}</artifactId><version>1.0</version>{more}</project>"
        )
    };
    // The portal itself answers with the plugin's marker, and sends on for the files it names.
    let marker = pom(
        "org.example.hello.gradle.plugin",
        "<packaging>pom</packaging><dependencies><dependency><groupId>org.example.hello</groupId>\
         <artifactId>hello</artifactId><version>1.0</version></dependency></dependencies>",
    );
    world.plugins.put(&format!("/{MARKER}.sha1"), sha1(&marker));
    world.plugins.put(&format!("/{MARKER}"), marker);
    world.put_plugin("hello-1.0.pom", pom("hello", "").as_bytes());
    world.put_plugin("hello-1.0.jar", EMPTY_ZIP);
    world
}

impl World {
    fn put_plugin(&self, file: &str, content: &[u8]) {
        let kept = format!("/org.example.hello/hello/1.0/{:x}/{file}", Sha256::digest(content));
        self.plugins.put_with(&format!("/{PLUGIN}/{file}"), "", &format!("location: {}{kept}\r\n", self.plugin_files.url));
        self.plugin_files.put(&kept, content);
    }

    fn worker(&self, settings: &[(&str, &str)]) -> Worker {
        let mut all = vec![("MAVEN_CENTRAL", self.central.url.as_str()), ("MAVEN_GOOGLE", &self.google.url)];
        all.push(("MAVEN_CENTRAL_NAME", CENTRAL));
        all.extend([("MAVEN_PLUGINS", self.plugins.url.as_str()), ("MAVEN_PLUGIN_FILES", &self.plugin_files.url)]);
        all.extend(settings);
        Worker::start(&self.dir, &all)
    }

    fn send_on(&self, path: &str, to: &str) {
        self.plugins.put_with(&format!("/{path}"), "", &format!("location: {to}\r\n"));
    }

    fn mood(&self, mood: Mood) {
        for registry in [&self.central, &self.google, &self.plugins, &self.plugin_files] {
            registry.mood(mood);
        }
    }

    /// Puts a version of the package into Central that was published so many days from today.
    fn publish(&self, version: &str, day: i64) {
        let pom = format!(
            "<project><modelVersion>4.0.0</modelVersion><groupId>org.example</groupId><artifactId>tiny</artifactId>\
             <version>{version}</version></project>"
        );
        for (kind, text) in [("pom", &pom), ("jar", &format!("the jar of {version}"))] {
            let headers = format!("x-checksum-sha1: {}\r\nlast-modified: {}\r\n", sha1(text), day_of(day));
            self.central.put_with(&format!("/org/example/tiny/{version}/tiny-{version}.{kind}"), text.as_str(), &headers);
        }
    }

    /// Runs Gradle as on a new machine where only `muztazh setup gradle` was run.
    fn gradle(&self, name: &str, worker: &Worker) -> (Output, PathBuf) {
        self.gradle_with(name, worker, "1.+")
    }

    fn gradle_with(&self, name: &str, worker: &Worker, version: &str) -> (Output, PathBuf) {
        let (home, app) = (self.dir.join(name).join("home"), self.dir.join(name).join("app"));
        std::fs::create_dir_all(&app).unwrap();
        passed(&setup("gradle", &home, &format!("http://{}", worker.muztazh.address), &worker.token));
        std::fs::write(app.join("settings.gradle"), "rootProject.name = 'app'\n").unwrap();
        // As Android projects have it: Google's repository is asked first for everything.
        std::fs::write(
            app.join("build.gradle"),
            "plugins { id 'org.example.hello' version '1.0' apply false }\n\
             repositories { google(); mavenCentral() }\n\
             configurations { tiny }\n\
             dependencies { tiny 'org.example:tiny:VERSION' }\n\
             tasks.register('get', Copy) { from configurations.tiny; into 'got' }\n"
                .replace("VERSION", version),
        )
        .unwrap();
        let mut command = Command::new(std::env::var_os("GRADLE").unwrap_or_else(|| "gradle".into()));
        command
            .args(["--no-daemon", "--console=plain", "--quiet", "get"])
            .current_dir(&app)
            .env("GRADLE_USER_HOME", &home)
            // The same settings as the client process, or it starts a second one to run the build.
            .env("JAVA_OPTS", JVM)
            .env("MUZTAZH_URL", format!("http://{}", worker.muztazh.address))
            .env("MUZTAZH_TOKEN", &worker.token)
            .env_remove("GRADLE_OPTS");
        std::fs::write(home.join("gradle.properties"), format!("org.gradle.jvmargs={JVM}\n")).unwrap();
        (command.output().expect("run gradle: install it, or name it in $GRADLE"), app.join("got/tiny-1.0.jar"))
    }
}

fn passed(out: &Output) {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

fn get(worker: &Worker, repo: &str, path: &str) -> Answer {
    worker.get(&format!("/maven/{repo}/{path}"))
}

#[test]
fn gradle_builds_through_it_and_the_second_fetch_is_from_r2() {
    let world = world("maven-second-fetch");
    let worker = world.worker(&[]);
    assert_eq!(worker.muztazh.get(&format!("/maven/central/{JAR}"), &[]).status, 401);
    let (out, jar) = world.gradle("first", &worker);
    passed(&out);
    assert_eq!(std::fs::read_to_string(jar).unwrap(), JAR_TEXT);
    assert_eq!(world.central.asked(&format!("/{JAR}")), 1);
    assert_eq!(world.google.asked(&format!("/{LIST}")), 1, "the init script swaps google() too");
    assert_eq!(world.plugins.asked(&format!("/{PLUGIN}/hello-1.0.jar")), 1, "and the plugin portal");
    assert_eq!(world.plugin_files.asked_at_all(), 2);

    world.mood(Mood::Down);
    let asked = || [&world.central, &world.google, &world.plugins, &world.plugin_files].map(Registry::asked_at_all);
    let before = asked();
    let (out, jar) = world.gradle("second", &worker);
    passed(&out);
    assert_eq!(std::fs::read_to_string(jar).unwrap(), JAR_TEXT);
    assert_eq!(asked(), before);
}

#[test]
fn a_file_is_checked_against_whichever_checksum_there_is() {
    let world = world("maven-checksums");
    let worker = world.worker(&[]);
    let sha256 = |text: &str| format!("{:x}", Sha256::digest(text));
    let sha512 = |text: &str| format!("{:x}", sha2::Sha512::digest(text));
    // Named by the header alone, as Maven Central does; no second request is made.
    put(&world.central, "a/b/1/header.jar", "x");
    world.central.put_with("/a/b/1/bad-header.jar", "x", &format!("x-checksum-sha1: {}\r\n", sha1("y")));
    // And as Google's copy of it does.
    for (file, of) in [("copy.jar", "x"), ("bad-copy.jar", "y")] {
        world.central.put_with(&format!("/a/b/1/{file}"), "x", &format!("x-goog-meta-checksum-sha1: {}\r\n", sha1(of)));
    }
    for (file, suffix, sum) in [
        ("sha1.jar", "sha1", sha1("x")),
        ("sha256.jar", "sha256", sha256("x")),
        ("sha512.jar", "sha512", sha512("x")),
        ("bad-sha1.jar", "sha1", sha1("y")),
        ("bad-sha256.jar", "sha256", sha256("y")),
        ("bad-sha512.jar", "sha512", sha512("y")),
        ("bad-page.jar", "sha1", "<html>Back soon</html>".to_owned()),
    ] {
        world.central.put(&format!("/a/b/1/{file}"), "x");
        world.central.put(&format!("/a/b/1/{file}.{suffix}"), sum);
    }
    world.central.put("/a/b/1/bad-none.jar", "x");
    for file in ["copy", "header", "sha1", "sha256", "sha512"] {
        let answer = get(&worker, "central", &format!("a/b/1/{file}.jar"));
        assert_eq!((answer.status, &answer.body[..]), (200, &b"x"[..]), "{file}");
        assert_eq!(answer.header("cache-control"), "private, max-age=31536000, immutable");
        assert_eq!(answer.header("content-type"), "application/java-archive");
    }
    assert_eq!(world.central.asked("/a/b/1/header.jar.sha1"), 0);
    for file in ["bad-copy", "bad-header", "bad-sha1", "bad-sha256", "bad-sha512", "bad-page", "bad-none"] {
        assert_eq!(get(&worker, "central", &format!("a/b/1/{file}.jar")).status, 502, "{file}");
    }
    let names = ["copy", "header", "sha1", "sha256", "sha512"].map(|file| format!("maven/central/a/b/1/{file}.jar"));
    assert_eq!(worker.r2.keys("maven/"), names);
}

#[test]
fn a_list_of_versions_is_checked_when_due_and_its_checksum_fits_it() {
    let world = world("maven-list");
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    worker.r2.put("let-through", "maven org.example:tiny *\n");
    let first = get(&worker, "central", LIST);
    assert_eq!((first.status, first.header("x-cache")), (200, "miss"));
    assert_eq!(first.header("cache-control"), "private, max-age=0, must-revalidate");
    assert_eq!(get(&worker, "central", LIST).header("x-cache"), "checked");
    // Upstream's own checksum may be of another version of the list, so it isn't asked for.
    world.central.put(&format!("/{LIST}.sha1"), sha1("of another version"));
    let newer = list(&["1.0", "1.1"]);
    world.central.put(&format!("/{LIST}"), newer.clone());
    assert_eq!(get(&worker, "central", &format!("{LIST}.sha1")).body, sha1(&newer).as_bytes());
    let sha512 = format!("{:x}", sha2::Sha512::digest(&newer));
    assert_eq!(get(&worker, "central", &format!("{LIST}.sha512")).body, sha512.as_bytes());
    assert_eq!(world.central.asked(&format!("/{LIST}.sha1")), 0);
    // Damaged on the way, which the header of the same answer shows.
    world.central.put_with(&format!("/{LIST}"), list(&["6.6"]), &format!("x-checksum-sha1: {}\r\n", sha1(&newer)));
    let damaged = get(&worker, "central", LIST);
    assert_eq!((damaged.header("x-cache"), &damaged.body[..]), ("stale", newer.as_bytes()));
}

#[test]
fn an_error_page_is_no_list_of_versions() {
    let world = world("maven-error-page");
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    let first = get(&worker, "central", LIST);
    world.central.put(&format!("/{LIST}"), "<html>Back soon</html>");
    let stale = get(&worker, "central", LIST);
    assert_eq!((stale.status, stale.header("x-cache"), &stale.body), (200, "stale", &first.body));
}

#[test]
fn not_there_is_kept_for_a_while_and_an_upstream_that_is_down_is_never_not_there() {
    let world = world("maven-missing");
    let worker = world.worker(&[]);
    for source in ["miss", "hit", "hit"] {
        let answer = get(&worker, "google", JAR);
        assert_eq!((answer.status, answer.header("x-cache")), (404, source));
        let keep = answer.header("cache-control");
        let seconds = keep.strip_prefix("private, max-age=").and_then(|keep| keep.strip_suffix(", must-revalidate"));
        assert!((290..=300).contains(&seconds.expect(keep).parse().unwrap()), "{keep}");
    }
    assert_eq!(world.google.asked(&format!("/{JAR}")), 1);
    drop(worker);

    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    for path in [JAR, POM] {
        assert_eq!(get(&worker, "google", path).status, 404);
    }
    // Due again: a file published since then is found.
    put(&world.google, JAR, "x");
    assert_eq!(get(&worker, "google", JAR).body, b"x");
    world.mood(Mood::Down);
    let old = get(&worker, "google", POM);
    assert_eq!((old.status, old.header("x-cache")), (404, "stale"), "it said so not long ago");
    let never = get(&worker, "google", "org/example/tiny/1.0/tiny-1.0.module");
    assert_eq!((never.status, never.header("cache-control")), (502, "no-store"), "it was never asked about this one");
    drop(worker);

    let strict = world.worker(&[("INDEX_SECONDS", "0"), ("MISSING_SECONDS", "0")]);
    world.mood(Mood::Well);
    assert_eq!((get(&strict, "google", POM).status, get(&strict, "google", JAR).status), (404, 200));
    world.mood(Mood::Down);
    assert_eq!(get(&strict, "google", POM).status, 502, "it may have been published since");
    assert_eq!(get(&strict, "google", JAR).status, 200, "a file never gets old");
}

#[test]
fn the_plugin_portal_sends_on_to_central_and_to_nowhere_else() {
    let world = world("maven-sent-on");
    let worker = world.worker(&[("INDEX_SECONDS", "0"), ("STALE_SECONDS", "0")]);
    for path in [JAR, LIST] {
        world.send_on(path, &format!("{CENTRAL}/{path}"));
    }
    assert_eq!(get(&worker, "gradle-plugins", JAR).body, JAR_TEXT.as_bytes());
    // The same file: Central isn't asked again, nor is the portal.
    assert_eq!(get(&worker, "central", JAR).header("x-cache"), "hit");
    assert_eq!(get(&worker, "gradle-plugins", JAR).header("x-cache"), "hit");
    assert_eq!((world.central.asked(&format!("/{JAR}")), world.plugins.asked(&format!("/{JAR}"))), (1, 1));
    let list = get(&worker, "gradle-plugins", LIST);
    assert_eq!(list.body, get(&worker, "central", LIST).body);
    assert_eq!(get(&worker, "gradle-plugins", &format!("{LIST}.sha1")).body, format!("{:x}", Sha1::digest(&list.body)).as_bytes());

    // What was found that way is served however old the portal's answer is.
    world.mood(Mood::Down);
    assert_eq!(get(&worker, "gradle-plugins", JAR).status, 200);
    assert_eq!(get(&worker, "gradle-plugins", LIST).status, 502);
    world.mood(Mood::Well);

    let stranger = Registry::start();
    put(&stranger, POM, "x");
    world.send_on(POM, &format!("{}/{POM}", stranger.url));
    assert_eq!(get(&worker, "gradle-plugins", POM).status, 502);
    // Nor to another path of a repository that is known.
    world.send_on(POM, &format!("{CENTRAL}/{JAR}"));
    assert_eq!(get(&worker, "gradle-plugins", POM).status, 502);
    assert_eq!(stranger.asked_at_all(), 0);
    // Nor to the copy, which the portal doesn't know.
    world.send_on(POM, &format!("{}/{POM}", world.central.url));
    assert_eq!(get(&worker, "gradle-plugins", POM).status, 502);
    // It is there at Central, but not what the portal said a while ago.
    let later = "org/example/later/1.0/later-1.0.jar";
    world.send_on(later, &format!("{CENTRAL}/{later}"));
    assert_eq!(get(&worker, "gradle-plugins", later).status, 404);
}

#[test]
fn paths_that_name_no_file_ask_nobody() {
    let world = world("maven-paths");
    let worker = world.worker(&[]);
    for path in [
        "/maven/",
        "/maven/central",
        "/maven/central/",
        "/maven/elsewhere/org/example/tiny/1.0/tiny-1.0.jar",
        "/maven/central/org/example/../../1.0/tiny.jar",
        "/maven/central/org/example/%2e%2e/1.0/tiny.jar",
        "/maven/central/org/example/tiny/1.0-SNAPSHOT/tiny-1.0-SNAPSHOT.jar",
    ] {
        assert_eq!(worker.get(path).status, 404, "{path}");
    }
    assert_eq!(world.central.asked_at_all(), 0);
}

#[test]
fn many_at_once_are_one_fetch() {
    let world = world("maven-at-once");
    let worker = world.worker(&[]);
    world.central.hold(true);
    let asking: Vec<_> = (0..40).map(|_| worker.begin("GET", &format!("/maven/central/{JAR}"), &[])).collect();
    while world.central.asked(&format!("/{JAR}")) == 0 {
        std::thread::yield_now();
    }
    world.central.hold(false);
    for answer in asking {
        assert_eq!(answer.end().body, JAR_TEXT.as_bytes());
    }
    assert_eq!(world.central.asked(&format!("/{JAR}")), 1);
}

#[test]
fn a_file_cut_off_halfway_is_an_error_and_not_kept() {
    let world = world("maven-cut-off");
    let worker = world.worker(&[]);
    world.central.mood(Mood::CutsOff);
    assert_eq!(get(&worker, "central", JAR).status, 502);
    assert_eq!(worker.r2.keys("maven/"), [""; 0]);
    world.central.mood(Mood::Well);
    assert_eq!(get(&worker, "central", JAR).body, JAR_TEXT.as_bytes());
}

#[test]
fn a_plugins_files_come_from_where_the_portal_keeps_them_and_only_with_the_hash_it_names() {
    let world = world("maven-plugin-files");
    let worker = world.worker(&[]);
    let jar = format!("{PLUGIN}/hello-1.0.jar");
    assert_eq!(get(&worker, "gradle-plugins", &jar).body, EMPTY_ZIP);
    assert_eq!(get(&worker, "gradle-plugins", &jar).header("x-cache"), "hit");
    let other = |content: &str, hash: &str, dir: &str| {
        let kept = format!("/{dir}/{:x}/hello-1.0.jar.asc", Sha256::digest(hash));
        world.plugin_files.put(&kept, content);
        world.send_on(&format!("{jar}.asc"), &format!("{}{kept}", world.plugin_files.url));
        get(&worker, "gradle-plugins", &format!("{jar}.asc")).status
    };
    assert_eq!(other("x", "y", "org.example.hello/hello/1.0"), 502, "not the content that the hash is of");
    assert_eq!(other("x", "x", "org.example.other/hello/1.0"), 502, "another package's");
    world.send_on(&format!("{jar}.asc"), &format!("{}/org.example.hello/hello/1.0/{:064}/hello-1.0.jar.asc", world.plugin_files.url, 0));
    assert_eq!(get(&worker, "gradle-plugins", &format!("{jar}.asc")).status, 502, "gone, though the portal says it is there");
    assert_eq!(other("x", "x", "org.example.hello/hello/1.0"), 200);
    world.plugin_files.mood(Mood::Down);
    assert_eq!(get(&worker, "gradle-plugins", MARKER).status, 200, "the portal is asked while its file host is down");
}

#[test]
fn a_checksum_fits_the_file_here() {
    let world = world("maven-sums");
    let worker = world.worker(&[]);
    // Upstream's is passed on while the file isn't here, and not for longer.
    let sum = || get(&worker, "central", &format!("{JAR}.sha1")).body;
    world.central.put(&format!("/{JAR}.sha1"), "0".repeat(40));
    assert_eq!(sum(), "0".repeat(40).as_bytes());
    put(&world.central, JAR, JAR_TEXT);
    assert_eq!(get(&worker, "central", JAR).status, 200);
    assert_eq!(sum(), sha1(JAR_TEXT).as_bytes());
    // Its repository has none of these.
    let sum = get(&worker, "central", &format!("{JAR}.sha256"));
    assert_eq!(sum.body, format!("{:x}", Sha256::digest(JAR_TEXT)).as_bytes());
    assert_eq!(get(&worker, "central", &format!("{POM}.sha256")).status, 404);
    world.central.put(&format!("/{POM}.md5"), "<html>Back soon</html>");
    assert_eq!(get(&worker, "central", &format!("{POM}.md5")).status, 502);
}

const LARGE: &str = "org/example/large/1.0/large-1.0.jar";

#[test]
fn a_large_file_is_sent_while_it_arrives_and_its_end_only_when_it_is_right() {
    let world = world("maven-large");
    let worker = world.worker(&[("SLOW_SECONDS", "1")]);
    let large = "a large jar ".repeat(100_000);
    let wrong = "org/example/large/1.1/large-1.1.jar";
    for (path, sum) in [(LARGE, sha1(&large)), (wrong, sha1("another"))] {
        world.central.put_with(&format!("/{path}"), large.as_str(), &format!("x-checksum-sha1: {sum}\r\n"));
    }
    world.central.mood(Mood::Pauses);
    let mut asked = [LARGE, wrong].map(|path| worker.begin("GET", &format!("/maven/central/{path}"), &[]));
    for begun in &mut asked {
        begun.wait_for(200_000);
    }
    assert_eq!(worker.r2.keys("maven/"), [""; 0]);
    world.central.mood(Mood::Well);
    let [got_right, got_wrong] = asked.map(support::Begun::end);
    assert_eq!((got_right.status, got_right.header("x-cache"), got_right.header("etag")), (200, "miss", ""));
    assert_eq!((got_right.header("x-keep"), got_right.header("content-length")), ("200 no-store", large.len().to_string().as_str()));
    assert!(got_right.body == large.as_bytes(), "{} bytes", got_right.body.len());
    assert!(got_wrong.body.len() <= large.len() - (64 << 10), "{} bytes", got_wrong.body.len());
    assert_eq!(got_wrong.header("content-length"), large.len().to_string());
    // Once for R2, and once for the client that couldn't wait.
    assert!(get(&worker, "central", LARGE).body == large.as_bytes());
    assert_eq!(world.central.asked(&format!("/{LARGE}")), 2);
    assert_eq!(get(&worker, "central", wrong).status, 502);
    assert_eq!(worker.r2.keys("maven/"), [format!("maven/central/{LARGE}")]);
}

#[test]
fn a_plugins_large_file_is_sent_while_it_arrives_and_one_cut_off_has_no_end() {
    let world = world("maven-large-plugin");
    let worker = world.worker(&[("SLOW_SECONDS", "1")]);
    let large = b"a large plugin ".repeat(100_000);
    for (file, after, whole) in [("cut-off.jar", Mood::CutsOff, false), ("hello-1.0.jar", Mood::Well, true)] {
        world.put_plugin(file, &large);
        world.plugin_files.mood(Mood::Pauses);
        let mut begun = worker.begin("GET", &format!("/maven/gradle-plugins/{PLUGIN}/{file}"), &[]);
        begun.wait_for(200_000);
        world.plugin_files.mood(after);
        let answer = begun.end();
        assert!(answer.status == 200 && (answer.body == large) == whole, "{} bytes", answer.body.len());
    }
    assert!(get(&worker, "gradle-plugins", &format!("{PLUGIN}/hello-1.0.jar")).body == large);
}

#[test]
fn a_wrong_file_is_an_error_though_there_was_none_before() {
    let world = world("maven-wrong-late");
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(get(&worker, "google", JAR).status, 404);
    world.google.put_with(&format!("/{JAR}"), "x", &format!("x-checksum-sha1: {}\r\n", sha1("y")));
    for _ in 0..2 {
        assert_eq!(get(&worker, "google", JAR).status, 502);
    }
}

/// Once, one that took over 5 seconds was still not there.
#[test]
fn a_file_that_comes_slowly_after_it_wasnt_there_is_there() {
    let world = world("maven-late");
    // As it is set by default, but that the first answer is soon old.
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(get(&worker, "central", LARGE).status, 404);
    let large = "a large jar ".repeat(100_000);
    put(&world.central, LARGE, &large);
    world.central.mood(Mood::Pauses);
    let start = Instant::now();
    let mut begun = worker.begin("GET", &format!("/maven/central/{LARGE}"), &[]);
    begun.wait_for(200_000);
    let after = start.elapsed();
    assert!((7..12).contains(&after.as_secs()), "{after:?}");
    let head = worker.ask("HEAD", &format!("/maven/central/{LARGE}"), &[]);
    assert_eq!((head.status, head.header("content-length")), (200, large.len().to_string().as_str()));
    world.central.mood(Mood::Well);
    assert!(begun.end().body == large.as_bytes());
}

/// After an answer from what was known, upstream isn't asked for 30 seconds. But then it may be known that the file is
/// coming.
#[test]
fn a_file_that_has_begun_to_come_is_waited_for_though_upstream_was_slow() {
    let world = world("maven-late-rest");
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(get(&worker, "central", LARGE).status, 404);
    let large = "a large jar ".repeat(100_000);
    put(&world.central, LARGE, &large);
    world.central.hold(true);
    assert_eq!(get(&worker, "central", LARGE).status, 404);
    world.central.mood(Mood::Pauses);
    world.central.hold(false);
    let wait = || {
        #[expect(clippy::disallowed_methods, reason = "nothing shows from outside that half of it has come, or that a request waits")]
        std::thread::sleep(Duration::from_millis(500));
    };
    wait();
    let begun = worker.begin("GET", &format!("/maven/central/{LARGE}"), &[]);
    wait();
    world.central.mood(Mood::Well);
    assert!(begun.end().body == large.as_bytes());
}

#[test]
fn a_file_of_unknown_length_is_checked_and_one_too_large_is_refused() {
    let world = world("maven-no-length");
    let worker = world.worker(&[("SLOW_SECONDS", "1")]);
    let put = |path: &str, content: &str, sum: &str, length: &str| {
        world.central.put_with(&format!("/{path}"), content, &format!("{length}\r\nx-checksum-sha1: {sum}\r\n"));
    };
    put(JAR, JAR_TEXT, &sha1(JAR_TEXT), "no-length: x");
    assert_eq!(get(&worker, "central", JAR).body, JAR_TEXT.as_bytes());
    put(POM, JAR_TEXT, &sha1("another"), "no-length: x");
    assert_eq!(get(&worker, "central", POM).status, 502);
    put(POM, JAR_TEXT, &sha1(JAR_TEXT), "content-length: 2147483649");
    let refused = get(&worker, "central", POM);
    assert!(refused.status == 502 && refused.body.ends_with(b"are too many\n"), "{refused:?}");

    let large = "a large jar ".repeat(100_000);
    put(LARGE, &large, &sha1("another"), "no-length: x");
    world.central.mood(Mood::Pauses);
    let mut begun = worker.begin("GET", &format!("/maven/central/{LARGE}"), &[]);
    begun.wait_for(200_000);
    world.central.mood(Mood::Well);
    let wrong = begun.end();
    assert_eq!((wrong.status, wrong.header("transfer-encoding")), (200, "chunked"));
    assert!(!wrong.body.ends_with(b"0\r\n\r\n"), "it must not look whole");
    assert_eq!(worker.r2.keys("maven/"), [format!("maven/central/{JAR}")]);
}

#[test]
fn while_the_portal_is_down_what_it_sent_on_has_its_checksums() {
    let world = world("maven-portal-down");
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    let plugin = format!("{PLUGIN}/hello-1.0.jar");
    for path in [JAR, LIST] {
        world.send_on(path, &format!("{CENTRAL}/{path}"));
    }
    for path in [JAR, LIST, &plugin] {
        assert_eq!(get(&worker, "gradle-plugins", path).status, 200, "{path}");
    }
    world.plugins.mood(Mood::Down);
    for (path, content) in [(JAR, JAR_TEXT.as_bytes()), (&plugin, EMPTY_ZIP)] {
        let sum = |suffix: &str| get(&worker, "gradle-plugins", &format!("{path}.{suffix}")).body;
        assert_eq!(sum("sha1"), format!("{:x}", Sha1::digest(content)).as_bytes());
        assert_eq!(sum("sha256"), format!("{:x}", Sha256::digest(content)).as_bytes());
    }
    let list = get(&worker, "gradle-plugins", LIST);
    assert_eq!((list.status, list.header("x-cache")), (200, "stale"), "the portal may have its own by now");
}

#[test]
fn a_registry_that_never_begins_its_answer_is_given_up() {
    let world = world("maven-no-answer");
    let worker = world.worker(&[]);
    world.central.hold(true);
    let start = Instant::now();
    let asked = [("GET", JAR), ("HEAD", POM), ("GET", LIST)];
    for begun in asked.map(|(method, path)| worker.begin(method, &format!("/maven/central/{path}"), &[])) {
        assert_eq!(begun.end().status, 502);
        assert!(start.elapsed() < Duration::from_millis(29_500), "Gradle gives up after 30 s: {:?}", start.elapsed());
    }
    world.central.hold(false);
}

#[test]
fn gradle_doesnt_pick_a_version_of_yesterday_and_is_told_why_it_cant_have_it() {
    let world = world("maven-hold");
    world.publish("1.0", -9);
    world.publish("1.1", -1);
    let all = dated_list(&["1.0", "1.1"], -1);
    world.central.put(&format!("/{LIST}"), all.clone());
    let open = world.worker(&[("HOLD_SECONDS", "0")]);
    assert_eq!(get(&open, "central", LIST).body, all.as_bytes());
    assert_eq!(world.central.asked("/org/example/tiny/1.1/tiny-1.1.pom"), 0);
    drop(open);

    let worker = world.worker(&[]);
    let (out, _) = world.gradle("held", &worker);
    passed(&out);
    let jar = |name: &str, version: &str| std::fs::read_to_string(world.dir.join(name).join(format!("app/got/tiny-{version}.jar")));
    assert_eq!(jar("held", "1.0").unwrap(), "the jar of 1.0");
    let (out, _) = world.gradle_with("named", &worker, "1.1");
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && said.contains("status code 403"), "{said}");
    for file in ["pom", "jar"] {
        let answer = get(&worker, "central", &format!("org/example/tiny/1.1/tiny-1.1.{file}"));
        assert_eq!((answer.status, answer.header("cache-control")), (403, "no-store"));
        let text = String::from_utf8(answer.body).unwrap();
        assert!(
            text.starts_with("muztazh-held: org.example:tiny 1.1 was published at") && text.contains("lets this one through at"),
            "{text}"
        );
    }
    assert!(worker.r2.keys("maven/").iter().all(|key| !key.contains("/1.1/")), "{:?}", worker.r2.keys("maven/"));

    // The list says nothing of it, and its checksums and headers are those of what is given out.
    let got = get(&worker, "central", LIST);
    let text = String::from_utf8(got.body.clone()).unwrap();
    assert!(!text.contains("1.1") && text.contains("<latest>1.0</latest><release>1.0</release>"), "{text}");
    assert_eq!(get(&worker, "central", &format!("{LIST}.sha1")).body, sha1(&text).as_bytes());
    let head = worker.ask("HEAD", &format!("/maven/central/{LIST}"), &[]);
    let of = |answer: &Answer| ["etag", "content-length", "content-type"].map(|name| answer.header(name).to_owned());
    assert_eq!(of(&head), of(&got));
    assert_eq!(of(&got)[1..], [text.len().to_string(), "application/xml".to_owned()]);
}

#[test]
fn a_version_of_mavens_on_the_list_is_let_through_at_once() {
    let world = world("maven-let-through");
    world.publish("1.1", 0);
    world.central.put(&format!("/{LIST}"), dated_list(&["1.0", "1.1"], 0));
    let worker = world.worker(&[]);
    worker.r2.put("let-through", "maven org.example:* 1.1\n");
    let (out, _) = world.gradle("app", &worker);
    passed(&out);
    assert_eq!(std::fs::read_to_string(world.dir.join("app/app/got/tiny-1.1.jar")).unwrap(), "the jar of 1.1");
}

/// A list is in the order of its versions, so a new one can be anywhere.
#[test]
fn new_versions_of_every_line_are_held_and_few_dates_are_asked_for() {
    let world = world("maven-lines");
    let days = [("1.8", -90), ("1.9", -80), ("2.0.1", -70), ("2.0.2", -2), ("2.0.3", -1), ("2.1.0", -60), ("2.1.1", 0), ("3.0", -50)];
    for (version, day) in days {
        world.publish(version, day);
    }
    let versions = days.map(|(version, _)| version);
    world.central.put(&format!("/{LIST}"), dated_list(&versions, 0));
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    let left = |answer: &Answer| {
        let text = String::from_utf8(answer.body.clone()).unwrap();
        versions.into_iter().filter(|version| text.contains(&format!("<version>{version}</version>"))).collect::<Vec<_>>()
    };
    assert_eq!(left(&get(&worker, "central", LIST)), ["1.8", "1.9", "2.0.1", "2.1.0", "3.0"]);
    let asked = world.central.asked_at_all();
    // A list that is the same is no reason to ask for the dates again.
    let again = get(&worker, "central", LIST);
    assert_eq!((again.header("x-cache"), left(&again).len()), ("checked", 5));
    assert_eq!(world.central.asked_at_all(), asked + 1);
    // Nor is one that hasn't changed for longer than versions are held.
    world.central.put(&format!("/{LIST}"), dated_list(&versions[..7], -5));
    assert_eq!(get(&worker, "central", LIST).header("x-cache"), "miss");
    assert_eq!(world.central.asked_at_all(), asked + 2);
}

/// Without a date a version of today would be in the list as if it were old, and stay there.
#[test]
fn a_list_isnt_kept_while_its_dates_cant_be_had() {
    let world = world("maven-no-dates");
    let pom = "/org/example/tiny/1.2/tiny-1.2.pom";
    let list = dated_list(&["1.0", "1.2"], 0);
    world.central.put(&format!("/{LIST}"), list.clone());
    world.central.put_with(pom, "x", "content-length: no\r\n");
    let worker = world.worker(&[]);
    assert_eq!(get(&worker, "central", LIST).status, 502);
    // Tried twice with all of the list, and not twice more each time.
    assert_eq!((world.central.asked(pom), worker.r2.keys("maven/").len()), (2, 0));
    // Sent on to nowhere that is asked, or not there at all: then nobody can have it, or its file is refused.
    world.central.put_with(pom, "", "location: http://127.0.0.1:1/\r\n");
    assert_eq!(get(&worker, "central", LIST).body, list.as_bytes());
}

fn jar_of(version: &str) -> String {
    format!("org/example/tiny/{version}/tiny-{version}.jar")
}

fn versions_in(answer: &Answer) -> Vec<String> {
    let text = String::from_utf8(answer.body.clone()).unwrap();
    let after = text.split("<version>").skip(1);
    after.map(|part| part.split("</version>").next().unwrap().to_owned()).collect()
}

/// Apache's projects upload a version, vote on it for days, and then let it out: its files look old on its first day.
#[test]
fn a_version_that_waited_before_it_was_let_out_is_held_from_then() {
    let world = world("maven-staged");
    for (version, day) in [("1.0", -90), ("1.1", -20)] {
        world.publish(version, day);
    }
    world.central.put(&format!("/{LIST}"), dated_list(&["1.0", "1.1"], -20));
    let seen = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(versions_in(&get(&seen, "central", LIST)), ["1.0", "1.1"]);
    world.publish("1.2", -6);
    let list = dated_list(&["1.0", "1.1", "1.2"], -1);
    // Its files may be there before the list names it.
    assert_eq!(get(&seen, "central", &jar_of("1.2")).status, 403);
    world.central.put(&format!("/{LIST}"), list);
    // Whether the list was here before, or is seen for the first time, or not asked for at all.
    let (first, never) = (world.worker(&[]), world.worker(&[]));
    for worker in [&seen, &first] {
        assert_eq!(versions_in(&get(worker, "central", LIST)), ["1.0", "1.1"]);
    }
    let until = day_text(2);
    for worker in [&seen, &first, &never] {
        let refused = get(worker, "central", &jar_of("1.2"));
        let text = String::from_utf8(refused.body).unwrap();
        assert!(refused.status == 403 && text.contains(&format!("lets this one through at {until}T00:00:00Z")), "{text}");
        assert_eq!(get(worker, "central", &jar_of("1.1")).status, 200);
    }
    // What is older than any vote takes isn't looked up.
    let alone = world.worker(&[]);
    let asked = world.central.asked(&format!("/{LIST}"));
    assert_eq!(get(&alone, "central", &jar_of("1.0")).status, 200);
    assert_eq!(world.central.asked(&format!("/{LIST}")), asked);
    let through = world.worker(&[]);
    through.r2.put("let-through", "maven org.example:tiny 1.2\n");
    assert_eq!(get(&through, "central", &jar_of("1.2")).status, 200);
}

/// Google's copy of Central has a new version's files some hours later than its list says, and they are dated then.
#[test]
fn a_version_that_the_list_offers_has_its_files() {
    let world = world("maven-copied");
    for (version, day) in [("1.0", -90), ("1.1", -2)] {
        world.publish(version, day);
    }
    world.central.put(&format!("/{LIST}"), dated_list(&["1.0", "1.1"], -4));
    let worker = world.worker(&[]);
    assert_eq!(versions_in(&get(&worker, "central", LIST)), ["1.0", "1.1"]);
    passed(&world.gradle("app", &worker).0);
    assert!(world.dir.join("app/app/got/tiny-1.1.jar").exists());
    // Nor does it matter which of the two is asked for first.
    assert_eq!(get(&world.worker(&[]), "central", &jar_of("1.1")).status, 200);
    // But a file of today is new, whatever its list says.
    world.publish("1.1", 0);
    assert_eq!(get(&world.worker(&[]), "central", &jar_of("1.1")).status, 403);
    // And without a list a file has only its own date.
    let alone = "org/example/alone/1.1/alone-1.1.jar";
    let headers = format!("x-checksum-sha1: {}\r\nlast-modified: {}\r\n", sha1("x"), day_of(-2));
    world.central.put_with(&format!("/{alone}"), "x", &headers);
    assert_eq!(get(&worker, "central", alone).status, 403);
    assert_eq!(get(&world.worker(&[("HOLD_SECONDS", "3600")]), "central", alone).status, 200);
}

/// Longer than a file is taken to wait before it is let out.
#[test]
fn a_hold_of_more_than_30_days_holds_files_too() {
    let world = world("maven-long-hold");
    world.publish("1.1", -31);
    world.central.put(&format!("/{LIST}"), dated_list(&["1.0", "1.1"], -31));
    let worker = world.worker(&[("HOLD_SECONDS", "2937600")]);
    assert_eq!(versions_in(&get(&worker, "central", LIST)), ["1.0"]);
    assert_eq!(get(&worker, "central", &jar_of("1.1")).status, 403);
    // One that its list doesn't name yet is held too, and a program can tell.
    world.publish("1.2", -40);
    let answer = get(&worker, "central", &jar_of("1.2"));
    let said = String::from_utf8_lossy(&answer.body);
    assert!(answer.status == 403 && said.starts_with("muztazh-held: ") && said.contains("isn't in its list of versions yet"), "{said}");
}

/// What was noted before counts on, whatever the list says when it next changes.
#[test]
fn a_second_new_version_doesnt_let_the_first_one_through() {
    let world = world("maven-two");
    world.publish("1.1", -1);
    world.central.put(&format!("/{LIST}"), dated_list(&["1.0", "1.1"], -1));
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(versions_in(&get(&worker, "central", LIST)), ["1.0"]);
    // Uploaded long ago, in a list with an old time, and in one of the future: new to the copy here, and so from today.
    for (version, day) in [("1.2", -20), ("1.3", 20_000)] {
        world.publish(version, -20);
        let all: Vec<_> = ["1.0", "1.1", "1.2", "1.3"].into_iter().filter(|other| *other <= version).collect();
        world.central.put(&format!("/{LIST}"), dated_list(&all, day));
        assert_eq!(versions_in(&get(&worker, "central", LIST)), ["1.0"]);
        let refused = String::from_utf8(get(&worker, "central", &jar_of(version)).body).unwrap();
        assert!(refused.contains(&format!("lets this one through at {}T", day_text(3))), "{refused}");
    }
}

/// What came out since may be old enough by now.
#[test]
fn a_copy_that_is_older_than_the_hold_doesnt_say_what_is_new() {
    let world = world("maven-old-copy");
    let worker = world.worker(&[("INDEX_SECONDS", "0"), ("HOLD_SECONDS", "2")]);
    assert_eq!(versions_in(&get(&worker, "central", LIST)), ["1.0"]);
    #[expect(clippy::disallowed_methods, reason = "the time is what is tested")]
    std::thread::sleep(Duration::from_secs(3));
    world.publish("1.1", -20);
    world.central.put(&format!("/{LIST}"), dated_list(&["1.0", "1.1"], -20));
    assert_eq!(versions_in(&get(&worker, "central", LIST)), ["1.0", "1.1"]);
}

/// Only on Central do files wait: elsewhere the date of a file is that of its release, and its list isn't asked for.
#[test]
fn files_of_other_repositories_go_by_their_own_date() {
    let world = world("maven-google-dates");
    let (jar, pom) = (jar_of("1.1"), "/org/example/tiny/1.1/tiny-1.1.pom");
    let dated = format!("last-modified: {}\r\n", day_of(-6));
    world.google.put_with(&format!("/{jar}"), "an old jar", &dated);
    world.google.put_with(pom, "a pom", &dated);
    world.google.put(&format!("/{jar}.sha1"), sha1("an old jar"));
    world.google.put(&format!("/{LIST}"), dated_list(&["1.0", "1.1"], 0));
    let worker = world.worker(&[]);
    assert_eq!(get(&worker, "google", &jar).status, 200);
    let held = jar_of("1.2");
    world.google.put_with(&format!("/{held}"), "a new jar", &format!("last-modified: {}\r\n", day_of(-2)));
    world.google.put(&format!("/{held}.sha1"), sha1("a new jar"));
    assert_eq!(get(&worker, "google", &held).status, 403);
    assert_eq!(world.google.asked(&format!("/{LIST}")), 0);
    assert_eq!(versions_in(&get(&worker, "google", LIST)), ["1.0", "1.1"]);
}

/// Without its list a version can't be told from one of today.
#[test]
fn a_file_isnt_let_through_while_its_list_is_old() {
    let world = world("maven-old-list");
    world.publish("1.1", -6);
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(versions_in(&get(&worker, "central", LIST)), ["1.0"]);
    world.central.put(&format!("/{LIST}"), "<html>Back soon</html>");
    assert_eq!(get(&worker, "central", &jar_of("1.1")).status, 502);
    world.central.put(&format!("/{LIST}"), dated_list(&["1.0", "1.1"], -6));
    // New to the copy here, but its list hasn't changed for longer than versions are held.
    let fresh = world.worker(&[]);
    assert_eq!(get(&fresh, "central", &jar_of("1.1")).status, 200);
}

/// Its registry has just begun to send it, so it isn't missing any more.
#[test]
fn a_file_that_came_isnt_missing_because_its_list_is_down() {
    let world = world("maven-came");
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(get(&worker, "central", &jar_of("1.2")).status, 404);
    world.publish("1.2", -6);
    world.central.put(&format!("/{LIST}"), "<html>Back soon</html>");
    assert_eq!(get(&worker, "central", &jar_of("1.2")).status, 502);
}

/// The plugin portal's lists are in the order of letters, where a release comes before its candidates.
#[test]
fn gradle_takes_an_older_version_in_whatever_order_the_list_is() {
    let world = world("maven-letters");
    for (version, day) in [("1.0.0", -90), ("2.0.0", -1), ("2.0.0-RC1", -40)] {
        world.publish(version, day);
    }
    let list = dated_list(&["1.0.0", "2.0.0", "2.0.0-RC1"], -1).replace("<release>2.0.0-RC1", "<release>2.0.0");
    world.central.put(&format!("/{LIST}"), list);
    let worker = world.worker(&[]);
    let (out, _) = world.gradle_with("app", &worker, "latest.release");
    passed(&out);
    assert!(world.dir.join("app/app/got/tiny-2.0.0-RC1.jar").exists());
    let text = String::from_utf8(get(&worker, "central", LIST).body).unwrap();
    assert!(text.contains("<release>1.0.0</release>"), "{text}");
}

/// A client asks with the etag it has, and must see that there is one version more.
#[test]
fn a_list_with_a_version_let_through_is_another_file() {
    let world = world("maven-etag");
    world.publish("1.1", 0);
    world.central.put(&format!("/{LIST}"), dated_list(&["1.0", "1.1"], 0));
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    let ask = format!("/maven/central/{LIST}");
    let held = worker.get(&ask);
    assert_eq!(versions_in(&held), ["1.0"]);
    let same = ("if-none-match", held.header("etag"));
    assert_eq!(worker.ask("GET", &ask, &[same]).status, 304);
    worker.r2.put("let-through", "maven org.example:tiny 1.1\n");
    let through = worker.ask("GET", &ask, &[same]);
    assert_eq!((through.status, versions_in(&through).len()), (200, 2));
}

/// As from a time when nothing was held: upstream's "not modified" would leave it like that.
#[test]
fn a_list_without_its_note_is_fetched_again() {
    let world = world("maven-no-note");
    world.publish("1.1", 0);
    world.central.put(&format!("/{LIST}"), dated_list(&["1.0", "1.1"], 0));
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(get(&worker, "central", LIST).header("x-cache"), "miss");
    assert_eq!(get(&worker, "central", LIST).header("x-cache"), "checked");
    worker.r2.forget(&format!("maven/central/{LIST}"), "newest");
    let again = get(&worker, "central", LIST);
    assert_eq!((again.header("x-cache"), versions_in(&again)), ("miss", vec!["1.0".to_owned()]));
}

#[test]
fn dates_are_asked_for_only_so_often() {
    let world = world("maven-many");
    let many: Vec<_> = (0..200).map(|patch| format!("1.0.{patch}")).collect();
    for version in &many {
        world.publish(version, 0);
    }
    let many: Vec<_> = many.iter().map(String::as_str).collect();
    world.central.put(&format!("/{LIST}"), dated_list(&many, 0));
    let worker = world.worker(&[]);
    assert_eq!(versions_in(&get(&worker, "central", LIST)).len(), 80);
    assert_eq!(world.central.asked_at_all(), 121);
}

/// The portal sends on for a plugin's own files, and where it does they have their date.
#[test]
fn a_plugin_of_today_is_held() {
    let world = world("maven-hold-plugin");
    let (jar, date) = ("a new plugin", day_of(0));
    let path = format!("/org.example.hello/hello/1.0/{:x}/hello-1.0.jar", Sha256::digest(jar));
    world.plugins.put_with(&format!("/{PLUGIN}/hello-1.0.jar"), "", &format!("location: {}{path}\r\n", world.plugin_files.url));
    world.plugin_files.put_with(&path, jar, &format!("last-modified: {date}\r\n"));
    let worker = world.worker(&[]);
    assert_eq!(get(&worker, "gradle-plugins", &format!("{PLUGIN}/hello-1.0.jar")).status, 403);
    // And the version isn't in the list of the plugin's own files, which the portal has too.
    let (dir, _) = PLUGIN.rsplit_once('/').unwrap();
    let pom = format!("/org.example.hello/hello/2.0/{:x}/hello-2.0.pom", Sha256::digest("a pom"));
    world.plugins.put_with(&format!("/{dir}/2.0/hello-2.0.pom"), "", &format!("location: {}{pom}\r\n", world.plugin_files.url));
    world.plugin_files.put_with(&pom, "a pom", &format!("last-modified: {date}\r\n"));
    world.plugins.put(&format!("/{dir}/maven-metadata.xml"), dated_list(&["0.9", "2.0"], 0));
    assert_eq!(versions_in(&get(&worker, "gradle-plugins", &format!("{dir}/maven-metadata.xml"))), ["0.9"]);
    // So is one that the portal sends on to Central for.
    world.publish("1.1", 0);
    let path = "org/example/tiny/1.1/tiny-1.1.jar";
    world.send_on(path, &format!("{CENTRAL}/{path}"));
    assert_eq!(get(&worker, "gradle-plugins", path).status, 403);
}

/// Cloudflare takes an object out of memory when nobody has asked for it for 10 seconds.
#[test]
fn what_was_noted_outlives_an_idle_time() {
    let world = world("maven-idle");
    let worker = world.worker(&[]);
    assert_eq!(get(&worker, "google", LIST).status, 404);
    world.mood(Mood::Down);
    #[expect(clippy::disallowed_methods, reason = "the time is what is tested")]
    std::thread::sleep(Duration::from_secs(13));
    assert_eq!(get(&worker, "google", LIST).status, 404);
}
