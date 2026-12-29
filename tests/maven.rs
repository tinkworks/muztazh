//! Gradle against muztazh, and muztazh against three repositories that count what they are asked.
//!
//! Gradle is the one on the `PATH`, or `$GRADLE`. GitHub's runners have it.

#[expect(dead_code, reason = "some of it is for the Worker's tests")]
mod support;

use std::path::PathBuf;
use std::process::{Command, Output};

use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use support::{Answer, Mood, Muztazh, Registry, files_in, scratch};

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

    fn muztazh(&self, args: &[&str]) -> Muztazh {
        let mut all = vec!["--maven-central", &self.central.url, "--maven-google", &self.google.url, "--maven-plugins", &self.plugins.url];
        all.extend(["--maven-plugin-files", &self.plugin_files.url]);
        all.extend(args);
        Muztazh::start(&self.dir.join("store"), &all)
    }

    fn mood(&self, mood: Mood) {
        for registry in [&self.central, &self.google, &self.plugins, &self.plugin_files] {
            registry.mood(mood);
        }
    }

    /// Runs Gradle as on a new machine where only `muztazh setup gradle` was run.
    fn gradle(&self, name: &str, muztazh: &Muztazh, token: Option<&str>) -> (Output, PathBuf) {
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
            .env("MUZTAZH_URL", format!("http://{}", muztazh.address))
            .env_remove("MUZTAZH_TOKEN")
            .env_remove("GRADLE_OPTS");
        std::fs::write(home.join("gradle.properties"), "org.gradle.jvmargs=-Xmx512m -XX:MaxMetaspaceSize=384m\n").unwrap();
        if let Some(token) = token {
            command.env("MUZTAZH_TOKEN", token);
        }
        (command.output().expect("run gradle: install it, or name it in $GRADLE"), app.join("got/tiny-1.0.jar"))
    }
}

fn passed(out: &Output) {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

fn get(muztazh: &Muztazh, repo: &str, path: &str) -> Answer {
    muztazh.get(&format!("/maven/{repo}/{path}"), &[])
}

#[test]
fn gradle_builds_through_it_and_the_second_fetch_is_from_the_cache() {
    let world = world("maven-second-fetch");
    let muztazh = world.muztazh(&[]);
    let (out, jar) = world.gradle("first", &muztazh, None);
    passed(&out);
    assert_eq!(std::fs::read_to_string(jar).unwrap(), JAR_TEXT);
    assert_eq!(world.central.asked(&format!("/{JAR}")), 1);
    assert_eq!(world.google.asked(&format!("/{LIST}")), 1, "the init script swaps google() too");
    assert_eq!(world.plugins.asked(&format!("/{PLUGIN}/hello-1.0.jar")), 1, "and the plugin portal");
    assert_eq!(world.plugin_files.asked_at_all(), 2);

    world.mood(Mood::Down);
    let asked = || [&world.central, &world.google, &world.plugins, &world.plugin_files].map(Registry::asked_at_all);
    let before = asked();
    let (out, jar) = world.gradle("second", &muztazh, None);
    passed(&out);
    assert_eq!(std::fs::read_to_string(jar).unwrap(), JAR_TEXT);
    assert_eq!(asked(), before);
}

#[test]
fn gradle_sends_its_token() {
    let world = world("maven-token");
    let tokens = world.dir.join("tokens");
    std::fs::write(&tokens, format!("laptop {:x} 9999-12-31\n", Sha256::digest("for-this-test"))).unwrap();
    let muztazh = world.muztazh(&["--tokens", tokens.to_str().unwrap()]);
    assert_eq!(get(&muztazh, "central", JAR).status, 401);
    let (out, jar) = world.gradle("app", &muztazh, Some("for-this-test"));
    passed(&out);
    assert_eq!(std::fs::read_to_string(jar).unwrap(), JAR_TEXT);
}

#[test]
fn a_file_is_checked_against_whichever_checksum_there_is() {
    let world = world("maven-checksums");
    let muztazh = world.muztazh(&[]);
    let sha256 = |text: &str| format!("{:x}", Sha256::digest(text));
    let sha512 = |text: &str| format!("{:x}", sha2::Sha512::digest(text));
    // Named by the header alone, as Maven Central does; no second request is made.
    world.central.put_with("/a/b/1/header.jar", "x", &format!("x-checksum-sha1: {}\r\n", sha1("x")));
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
        let answer = get(&muztazh, "central", &format!("a/b/1/{file}.jar"));
        assert_eq!((answer.status, &answer.body[..]), (200, &b"x"[..]), "{file}");
        assert_eq!(answer.header("cache-control"), "public, max-age=31536000, immutable");
    }
    assert_eq!(world.central.asked("/a/b/1/header.jar.sha1"), 0);
    for file in ["bad-header", "bad-sha1", "bad-sha256", "bad-sha512", "bad-page", "bad-none"] {
        assert_eq!(get(&muztazh, "central", &format!("a/b/1/{file}.jar")).status, 502, "{file}");
    }
    let store = world.dir.join("store");
    assert_eq!((files_in(&store.join("blobs")), files_in(&store.join("incoming"))), (1, 0));
}

#[test]
fn a_list_of_versions_is_checked_when_due_and_its_checksum_fits_it() {
    let world = world("maven-list");
    let muztazh = world.muztazh(&["--index-ttl", "0"]);
    let first = get(&muztazh, "central", LIST);
    assert_eq!((first.status, first.header("x-cache"), first.header("cache-control")), (200, "miss", "public, max-age=0"));
    assert_eq!(get(&muztazh, "central", LIST).header("x-cache"), "checked");
    // Upstream's own checksum may be of another version of the list, so it isn't asked for.
    world.central.put(&format!("/{LIST}.sha1"), sha1("of another version"));
    let newer = list(&["1.0", "1.1"]);
    world.central.put(&format!("/{LIST}"), newer.clone());
    assert_eq!(get(&muztazh, "central", &format!("{LIST}.sha1")).body, sha1(&newer).as_bytes());
    assert_eq!(get(&muztazh, "central", &format!("{LIST}.md5")).status, 404);
    assert_eq!(world.central.asked(&format!("/{LIST}.sha1")), 0);
    // Damaged on the way, which the header of the same answer shows.
    world.central.put_with(&format!("/{LIST}"), list(&["6.6"]), &format!("x-checksum-sha1: {}\r\n", sha1(&newer)));
    assert_eq!(get(&muztazh, "central", LIST).body, newer.as_bytes());
    world.central.put(&format!("/{LIST}"), "<html>Back soon</html>");
    let stale = get(&muztazh, "central", LIST);
    assert_eq!((stale.status, stale.header("x-cache"), &stale.body[..]), (200, "stale", newer.as_bytes()));
}

#[test]
fn not_there_is_kept_for_a_while_and_an_upstream_that_is_down_is_never_not_there() {
    let world = world("maven-missing");
    let muztazh = world.muztazh(&[]);
    for _ in 0..3 {
        let answer = get(&muztazh, "google", JAR);
        assert_eq!((answer.status, answer.header("cache-control")), (404, "no-store"));
    }
    assert_eq!(world.google.asked(&format!("/{JAR}")), 1);
    drop(muztazh);

    // Due again: a file published since then is found.
    let muztazh = world.muztazh(&["--index-ttl", "0"]);
    world.google.put_with(&format!("/{JAR}"), "x", &format!("x-checksum-sha1: {}\r\n", sha1("x")));
    assert_eq!(get(&muztazh, "google", JAR).status, 200);
    assert_eq!(get(&muztazh, "google", POM).status, 404);
    world.mood(Mood::Down);
    assert_eq!(get(&muztazh, "google", POM).status, 404, "it said so not long ago");
    assert_eq!(get(&muztazh, "google", "org/example/tiny/1.0/tiny-1.0.module").status, 502, "it was never asked about this one");
    drop(muztazh);
    let strict = world.muztazh(&["--index-ttl", "0", "--stale-limit", "0"]);
    assert_eq!(get(&strict, "google", POM).status, 502);
    assert_eq!(get(&strict, "google", JAR).status, 200, "a file never gets old");
}

#[test]
fn the_plugin_portal_sends_on_to_central_and_to_nowhere_else() {
    let world = world("maven-sent-on");
    let muztazh = world.muztazh(&[]);
    world.plugins.put_with(&format!("/{JAR}"), "", &format!("location: {}/{JAR}\r\n", world.central.url));
    assert_eq!(get(&muztazh, "gradle-plugins", JAR).body, JAR_TEXT.as_bytes());
    // The same file: Central isn't asked again, nor is the portal.
    assert_eq!(get(&muztazh, "central", JAR).header("x-cache"), "hit");
    assert_eq!((world.central.asked(&format!("/{JAR}")), world.plugins.asked(&format!("/{JAR}"))), (1, 1));
    drop(muztazh);

    // What was found that way is served however old the portal's answer is.
    let strict = world.muztazh(&["--index-ttl", "0", "--stale-limit", "0"]);
    world.mood(Mood::Down);
    assert_eq!(get(&strict, "gradle-plugins", JAR).status, 200);
    world.mood(Mood::Well);

    let stranger = Registry::start();
    stranger.put_with(&format!("/{POM}"), "x", &format!("x-checksum-sha1: {}\r\n", sha1("x")));
    world.plugins.put_with(&format!("/{POM}"), "", &format!("location: {}/{POM}\r\n", stranger.url));
    assert_eq!(get(&strict, "gradle-plugins", POM).status, 502);
    // Nor to another path of a repository that is known.
    world.plugins.put_with(&format!("/{POM}"), "", &format!("location: {}/{JAR}\r\n", world.central.url));
    assert_eq!(get(&strict, "gradle-plugins", POM).status, 502);
    assert_eq!(stranger.asked_at_all(), 0);
}

#[test]
fn paths_that_name_no_file_ask_nobody() {
    let world = world("maven-paths");
    let muztazh = world.muztazh(&[]);
    for path in [
        "/maven/",
        "/maven/central",
        "/maven/central/",
        "/maven/elsewhere/org/example/tiny/1.0/tiny-1.0.jar",
        "/maven/central/org/example/../../1.0/tiny.jar",
        "/maven/central/org/example/%2e%2e/1.0/tiny.jar",
        "/maven/central/org/example/tiny/1.0-SNAPSHOT/tiny-1.0-SNAPSHOT.jar",
    ] {
        assert_eq!(muztazh.get(path, &[]).status, 404, "{path}");
    }
    assert_eq!(world.central.asked_at_all(), 0);
}

#[test]
fn many_at_once_are_one_fetch() {
    let world = world("maven-at-once");
    let muztazh = world.muztazh(&[]);
    world.central.hold(true);
    std::thread::scope(|scope| {
        let asking: Vec<_> = (0..40).map(|_| scope.spawn(|| get(&muztazh, "central", JAR))).collect();
        while world.central.asked(&format!("/{JAR}")) == 0 {
            std::thread::yield_now();
        }
        world.central.hold(false);
        for answer in asking {
            assert_eq!(answer.join().unwrap().body, JAR_TEXT.as_bytes());
        }
    });
    assert_eq!(world.central.asked(&format!("/{JAR}")), 1);
}

#[test]
fn a_file_cut_off_halfway_is_an_error_and_not_kept() {
    let world = world("maven-cut-off");
    let muztazh = world.muztazh(&[]);
    world.central.mood(Mood::CutsOff);
    assert_eq!(get(&muztazh, "central", JAR).status, 502);
    let store = world.dir.join("store");
    assert_eq!((files_in(&store.join("blobs")), files_in(&store.join("incoming"))), (0, 0));
    world.central.mood(Mood::Well);
    assert_eq!(get(&muztazh, "central", JAR).body, JAR_TEXT.as_bytes());
}

#[test]
fn a_plugins_files_come_from_where_the_portal_keeps_them_and_only_with_the_hash_it_names() {
    let world = world("maven-plugin-files");
    let muztazh = world.muztazh(&[]);
    let jar = format!("{PLUGIN}/hello-1.0.jar");
    assert_eq!(get(&muztazh, "gradle-plugins", &jar).body, EMPTY_ZIP);
    assert_eq!(get(&muztazh, "gradle-plugins", &jar).header("x-cache"), "hit");
    let other = |content: &str, hash: &str, dir: &str| {
        let kept = format!("/{dir}/{:x}/hello-1.0.jar.asc", Sha256::digest(hash));
        world.plugin_files.put(&kept, content);
        world.plugins.put_with(&format!("/{jar}.asc"), "", &format!("location: {}{kept}\r\n", world.plugin_files.url));
        get(&muztazh, "gradle-plugins", &format!("{jar}.asc")).status
    };
    assert_eq!(other("x", "y", "org.example.hello/hello/1.0"), 502, "not the content that the hash is of");
    assert_eq!(other("x", "x", "org.example.other/hello/1.0"), 502, "another package's");
    assert_eq!(other("x", "x", "org.example.hello/hello/1.0"), 200);
}

#[test]
fn a_checksum_fits_the_file_here() {
    let world = world("maven-sums");
    let muztazh = world.muztazh(&[]);
    // Upstream's is passed on while the file isn't here, and not for longer.
    world.central.put(&format!("/{JAR}.sha256"), "0".repeat(64));
    assert_eq!(get(&muztazh, "central", &format!("{JAR}.sha256")).body, "0".repeat(64).as_bytes());
    assert_eq!(get(&muztazh, "central", JAR).status, 200);
    let sum = get(&muztazh, "central", &format!("{JAR}.sha256"));
    assert_eq!(sum.body, format!("{:x}", Sha256::digest(JAR_TEXT)).as_bytes());
}

#[test]
fn the_portals_no_such_file_gets_no_older_than_a_day() {
    let world = world("maven-portal-missing");
    let muztazh = world.muztazh(&["--index-ttl", "0"]);
    let path = "org/example/later/1.0/later-1.0.jar";
    world.plugins.put_with(&format!("/{path}"), "", &format!("location: {}/{path}\r\n", world.central.url));
    assert_eq!(get(&muztazh, "gradle-plugins", path).status, 404);
    world.plugins.mood(Mood::Down);
    assert_eq!(get(&muztazh, "gradle-plugins", path).status, 404, "the portal said so not long ago");
    // Two days later.
    let dir = world.dir.join("store/records/maven/gradle-plugins");
    let dir = std::fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
    let record = std::fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
    let mut note: serde_json::Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    note["checked"] = (note["checked"].as_u64().unwrap() - 2 * 24 * 3600).into();
    std::fs::write(&record, note.to_string()).unwrap();
    assert_eq!(get(&muztazh, "gradle-plugins", path).status, 502, "it may have been published since");
}

#[test]
fn the_portal_is_asked_while_its_file_host_is_down() {
    let world = world("maven-file-host-down");
    let muztazh = world.muztazh(&["--index-ttl", "0"]);
    world.plugins.put(&format!("/{LIST}"), list(&["1.0"]));
    assert_eq!(get(&muztazh, "gradle-plugins", LIST).header("x-cache"), "miss");
    world.plugin_files.mood(Mood::Down);
    assert_eq!(get(&muztazh, "gradle-plugins", &format!("{PLUGIN}/hello-1.0.jar")).status, 502);
    assert_eq!(get(&muztazh, "gradle-plugins", LIST).header("x-cache"), "checked");
}

#[test]
fn a_large_file_is_sent_while_it_arrives_and_its_end_only_when_it_is_right() {
    let world = world("maven-large");
    let muztazh = world.muztazh(&[]);
    let large = "a large jar ".repeat(100_000);
    let (right, wrong) = ("org/example/large/1.0/large-1.0.jar", "org/example/large/1.1/large-1.1.jar");
    for (path, sum) in [(right, sha1(&large)), (wrong, sha1("another"))] {
        world.central.put(&format!("/{path}"), large.as_str());
        world.central.put(&format!("/{path}.sha1"), sum);
    }
    world.central.mood(Mood::Pauses);
    let mut asked = [right, wrong].map(|path| muztazh.begin("GET", &format!("/maven/central/{path}"), &[]));
    for begun in &mut asked {
        begun.wait_for(200_000);
    }
    world.central.mood(Mood::Well);
    let [got_right, got_wrong] = asked.map(support::Begun::end);
    assert_eq!((got_right.status, got_right.header("x-cache"), got_right.header("etag")), (200, "miss", ""));
    assert!(got_right.body == large.as_bytes(), "{} bytes", got_right.body.len());
    assert!(got_wrong.body.len() <= large.len() - (64 << 10), "{} bytes", got_wrong.body.len());
    assert_eq!(got_wrong.header("content-length"), large.len().to_string());
    // A `miss` still, if the fetch hasn't quite ended, but not another one.
    assert!(get(&muztazh, "central", right).body == large.as_bytes());
    assert_eq!(world.central.asked(&format!("/{right}")), 1);
    assert_eq!(get(&muztazh, "central", wrong).status, 502);
}

#[test]
fn a_plugins_large_file_is_sent_while_it_arrives() {
    let world = world("maven-large-plugin");
    let muztazh = world.muztazh(&[]);
    let large = b"a large plugin ".repeat(100_000);
    world.put_plugin("hello-1.0.jar", &large);
    world.plugin_files.mood(Mood::Pauses);
    let path = format!("{PLUGIN}/hello-1.0.jar");
    let ask = format!("/maven/gradle-plugins/{path}");
    let mut part = muztazh.begin("GET", &ask, &[("range", "bytes=0-9")]);
    let mut begun = muztazh.begin("GET", &ask, &[]);
    begun.wait_for(200_000);
    assert!(part.is_silent());
    world.plugin_files.mood(Mood::Well);
    let answer = begun.end();
    assert!(answer.status == 200 && answer.body == large, "{} bytes", answer.body.len());
    assert_eq!(part.end().body, &large[..10]);
    assert!(get(&muztazh, "gradle-plugins", &path).body == large);
    assert_eq!(world.plugin_files.asked_at_all(), 1);
}
