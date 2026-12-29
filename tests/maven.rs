//! Gradle against muztazh, and muztazh against three repositories that count what they are asked.
//!
//! Gradle is the one on the `PATH`, or `$GRADLE`. GitHub's runners have it.

#[expect(dead_code, reason = "some of it is for the other formats' tests")]
mod support;

use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use support::worker::Worker;
use support::{Answer, Mood, Registry, scratch};

const POM: &str = "org/example/tiny/1.0/tiny-1.0.pom";
const JAR: &str = "org/example/tiny/1.0/tiny-1.0.jar";
const LIST: &str = "org/example/tiny/maven-metadata.xml";
const MARKER: &str = "org/example/hello/org.example.hello.gradle.plugin/1.0/org.example.hello.gradle.plugin-1.0.pom";
/// The directory of the plugin's own files.
const PLUGIN: &str = "org/example/hello/hello/1.0";
const EMPTY_ZIP: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
const JAR_TEXT: &str = "no real jar, and Gradle doesn't look";

fn sha1(bytes: &str) -> String {
    format!("{:x}", Sha1::digest(bytes))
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

    /// Runs Gradle as on a new machine where only `muztazh setup gradle` was run.
    fn gradle(&self, name: &str, worker: &Worker) -> (Output, PathBuf) {
        let (home, app) = (self.dir.join(name).join("home"), self.dir.join(name).join("app"));
        std::fs::create_dir_all(&app).unwrap();
        passed(&Command::new(env!("CARGO_BIN_EXE_muztazh")).args(["setup", "gradle", "--home"]).arg(&home).output().unwrap());
        std::fs::write(app.join("settings.gradle"), "rootProject.name = 'app'\n").unwrap();
        // As Android projects have it: Google's repository is asked first for everything.
        std::fs::write(
            app.join("build.gradle"),
            "plugins { id 'org.example.hello' version '1.0' apply false }\n\
             repositories { google(); mavenCentral() }\n\
             configurations { tiny }\n\
             dependencies { tiny 'org.example:tiny:1.+' }\n\
             tasks.register('get', Copy) { from configurations.tiny; into 'got' }\n",
        )
        .unwrap();
        let mut command = Command::new(std::env::var_os("GRADLE").unwrap_or_else(|| "gradle".into()));
        command
            .args(["--no-daemon", "--console=plain", "--quiet", "get"])
            .current_dir(&app)
            .env("GRADLE_USER_HOME", &home)
            // The same settings as the client process, or it starts a second one to run the build.
            .env("JAVA_OPTS", "-Xmx512m -XX:MaxMetaspaceSize=384m")
            .env("MUZTAZH_URL", format!("http://{}", worker.muztazh.address))
            .env("MUZTAZH_TOKEN", worker.token.trim_start_matches("Bearer "))
            .env_remove("GRADLE_OPTS");
        std::fs::write(home.join("gradle.properties"), "org.gradle.jvmargs=-Xmx512m -XX:MaxMetaspaceSize=384m\n").unwrap();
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
    for file in ["header", "sha1", "sha256", "sha512"] {
        let answer = get(&worker, "central", &format!("a/b/1/{file}.jar"));
        assert_eq!((answer.status, &answer.body[..]), (200, &b"x"[..]), "{file}");
        assert_eq!(answer.header("cache-control"), "private, max-age=31536000, immutable");
        assert_eq!(answer.header("content-type"), "application/java-archive");
    }
    assert_eq!(world.central.asked("/a/b/1/header.jar.sha1"), 0);
    for file in ["bad-header", "bad-sha1", "bad-sha256", "bad-sha512", "bad-page", "bad-none"] {
        assert_eq!(get(&worker, "central", &format!("a/b/1/{file}.jar")).status, 502, "{file}");
    }
    let names = ["header", "sha1", "sha256", "sha512"].map(|file| format!("maven/central/a/b/1/{file}.jar"));
    assert_eq!(worker.r2.keys("maven/"), names);
}

#[test]
fn a_list_of_versions_is_checked_when_due_and_its_checksum_fits_it() {
    let world = world("maven-list");
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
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
        world.send_on(path, &format!("{}/{path}", world.central.url));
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
    world.send_on(POM, &format!("{}/{JAR}", world.central.url));
    assert_eq!(get(&worker, "gradle-plugins", POM).status, 502);
    assert_eq!(stranger.asked_at_all(), 0);
    // It is there at Central, but not what the portal said a while ago.
    let later = "org/example/later/1.0/later-1.0.jar";
    world.send_on(later, &format!("{}/{later}", world.central.url));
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
        world.send_on(path, &format!("{}/{path}", world.central.url));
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
