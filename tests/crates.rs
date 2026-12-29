//! The installed `cargo` against muztazh, and muztazh against a registry that counts what it is asked.

mod support;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};
use support::{Mood, Muztazh, Registry, files_in, scratch};

const INDEX: &str = "/index/ti/ny/tiny-crate";
const FILE: &str = "/files/tiny-crate/tiny-crate-1.0.0.crate";
const ASK_INDEX: &str = "/cargo/index/ti/ny/tiny-crate";
const ASK_FILE: &str = "/cargo/crates/tiny-crate/tiny-crate-1.0.0.crate";

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// `cargo` as a user has it, but for a home of its own: nothing it fetched before, and none of the test run's settings.
fn cargo(home: &Path, dir: &Path) -> Command {
    let mut command = Command::new("cargo");
    for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("CARGO")) {
        command.env_remove(name);
    }
    command.env("CARGO_HOME", home).env("CARGO_NET_RETRY", "0").current_dir(dir);
    command
}

fn passed(out: &Output) {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

struct World {
    dir: PathBuf,
    registry: Registry,
    file: Vec<u8>,
}

/// A registry with one crate, packed by cargo itself.
fn world(name: &str) -> World {
    let dir = scratch(name);
    let source = dir.join("tiny-crate");
    std::fs::create_dir_all(source.join("src")).unwrap();
    std::fs::write(
        source.join("Cargo.toml"),
        "[package]\nname = \"tiny-crate\"\nversion = \"1.0.0\"\nedition = \"2021\"\ndescription = \"x\"\nlicense = \"MIT\"\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(source.join("src/lib.rs"), "pub const ANSWER: u32 = 42;\n").unwrap();
    let args = ["package", "--offline", "--no-verify", "--allow-dirty", "--target-dir", "target"];
    passed(&cargo(&dir.join("packer"), &source).args(args).output().expect("run cargo"));
    let file = std::fs::read(source.join("target/package/tiny-crate-1.0.0.crate")).unwrap();
    let registry = Registry::start();
    registry.put(INDEX, index(&[("1.0.0", &file)]));
    registry.put(FILE, file.clone());
    World { dir, registry, file }
}

fn index(versions: &[(&str, &[u8])]) -> String {
    let line = |(version, file): &(&str, &[u8])| {
        format!(
            "{{\"name\":\"tiny-crate\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\"yanked\":false}}\n",
            sha256(file)
        )
    };
    versions.iter().map(line).collect()
}

impl World {
    fn muztazh(&self, args: &[&str]) -> Muztazh {
        let (index, files) = (format!("{}/index", self.registry.url), format!("{}/files", self.registry.url));
        let mut all = vec!["--cargo-index", &index, "--cargo-files", &files];
        all.extend(args);
        Muztazh::start(&self.dir.join("store"), &all)
    }

    /// A project that uses the crate, and a cargo home that knows only muztazh's address.
    fn project(&self, name: &str, muztazh: &Muztazh) -> (PathBuf, PathBuf) {
        let (home, app) = (self.dir.join(name).join("home"), self.dir.join(name).join("app"));
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let config = format!(
            "[source.crates-io]\nreplace-with = \"muztazh\"\n\
             [registries.muztazh]\nindex = \"sparse+http://{}/cargo/index/\"\ncredential-provider = \"cargo:token\"\n",
            muztazh.address
        );
        std::fs::write(home.join("config.toml"), config).unwrap();
        std::fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2021\"\n[dependencies]\ntiny-crate = \"1\"\n[workspace]\n",
        )
        .unwrap();
        std::fs::write(app.join("src/main.rs"), "fn main() { assert_eq!(tiny_crate::ANSWER, 42); }\n").unwrap();
        (home, app)
    }
}

#[test]
fn cargo_builds_through_it_and_the_second_fetch_is_from_the_cache() {
    let world = world("second-fetch");
    let muztazh = world.muztazh(&[]);
    let (home, app) = world.project("first", &muztazh);
    passed(&cargo(&home, &app).args(["run", "--quiet"]).output().unwrap());
    // Nothing a project commits changes: its lock file still says crates.io.
    let lock = std::fs::read_to_string(app.join("Cargo.lock")).unwrap();
    assert!(lock.contains("registry+https://github.com/rust-lang/crates.io-index"), "{lock}");
    assert!(lock.contains(&sha256(&world.file)), "{lock}");
    assert_eq!((world.registry.asked(INDEX), world.registry.asked(FILE)), (1, 1));

    // Another machine, as far as cargo can tell, while the registry is down.
    world.registry.mood(Mood::Down);
    let (home, app) = world.project("second", &muztazh);
    passed(&cargo(&home, &app).args(["run", "--quiet"]).output().unwrap());
    assert_eq!((world.registry.asked(INDEX), world.registry.asked(FILE)), (1, 1));
    assert_eq!(muztazh.get(ASK_FILE, &[]).header("x-cache"), "hit");
}

#[test]
fn a_file_the_index_doesnt_name_never_reaches_cargo() {
    let world = world("mismatch");
    world.registry.put(FILE, "not the crate");
    let muztazh = world.muztazh(&[]);
    let answer = muztazh.get(ASK_FILE, &[]);
    assert_eq!((answer.status, answer.header("cache-control")), (502, "no-store"));
    let (home, app) = world.project("app", &muztazh);
    let out = cargo(&home, &app).arg("fetch").output().unwrap();
    assert!(!out.status.success());
    // The index file's blob, and nothing of the bad one.
    let store = world.dir.join("store");
    assert_eq!((files_in(&store.join("blobs")), files_in(&store.join("incoming"))), (1, 0));
    // The next request asks again, so a mended registry is enough.
    world.registry.put(FILE, world.file.clone());
    assert_eq!(muztazh.get(ASK_FILE, &[]).body, world.file);
}

#[test]
fn a_file_cut_off_halfway_is_an_error_and_not_kept() {
    let world = world("cut-off");
    let muztazh = world.muztazh(&[]);
    assert_eq!(muztazh.get(ASK_INDEX, &[]).status, 200);
    world.registry.mood(Mood::CutsOff);
    assert_eq!(muztazh.get(ASK_FILE, &[]).status, 502);
    let store = world.dir.join("store");
    assert_eq!((files_in(&store.join("blobs")), files_in(&store.join("incoming"))), (1, 0));
}

#[test]
fn many_at_once_are_one_fetch() {
    let world = world("at-once");
    let muztazh = world.muztazh(&[]);
    assert_eq!(muztazh.get(ASK_INDEX, &[]).status, 200);
    world.registry.hold(true);
    let about_to_ask = std::sync::Barrier::new(41);
    std::thread::scope(|scope| {
        let ask = || {
            about_to_ask.wait();
            muztazh.get(ASK_FILE, &[])
        };
        let asking: Vec<_> = (0..40).map(|_| scope.spawn(ask)).collect();
        about_to_ask.wait();
        while world.registry.asked(FILE) == 0 {
            std::thread::yield_now();
        }
        #[expect(clippy::disallowed_methods, reason = "nothing shows from outside that the other 39 have arrived and wait")]
        std::thread::sleep(Duration::from_millis(300));
        world.registry.hold(false);
        for answer in asking {
            assert_eq!(answer.join().unwrap().body, world.file);
        }
    });
    assert_eq!(world.registry.asked(FILE), 1);
}

#[test]
fn an_index_is_checked_when_due_and_outlives_its_registry() {
    let world = world("stale");
    let muztazh = world.muztazh(&["--index-ttl", "0"]);
    assert_eq!(muztazh.get(ASK_INDEX, &[]).header("x-cache"), "miss");
    assert_eq!(muztazh.get(ASK_INDEX, &[]).header("x-cache"), "checked");
    world.registry.mood(Mood::Down);
    let stale = muztazh.get(ASK_INDEX, &[]);
    assert_eq!((stale.status, stale.header("x-cache")), (200, "stale"));
    // A crate it never had is an error, not "no such crate": cargo must not think it is gone.
    assert_eq!(muztazh.get("/cargo/index/ot/he/other", &[]).status, 502);
    drop(muztazh);
    let strict = world.muztazh(&["--index-ttl", "0", "--stale-limit", "0"]);
    assert_eq!(strict.get(ASK_INDEX, &[]).status, 502);
}

#[test]
fn a_version_newer_than_the_kept_index_is_found() {
    let world = world("newer");
    let muztazh = world.muztazh(&[]);
    assert_eq!(muztazh.get(ASK_FILE, &[]).status, 200);
    world.registry.put(INDEX, index(&[("1.0.0", &world.file), ("1.0.1", b"newer")]));
    world.registry.put("/files/tiny-crate/tiny-crate-1.0.1.crate", "newer");
    assert_eq!(muztazh.get("/cargo/crates/tiny-crate/tiny-crate-1.0.1.crate", &[]).body, b"newer");
    assert_eq!(muztazh.get("/cargo/crates/tiny-crate/tiny-crate-9.0.0.crate", &[]).status, 404);
}

#[test]
fn parts_and_conditions() {
    let world = world("parts");
    let muztazh = world.muztazh(&[]);
    let whole = muztazh.get(ASK_FILE, &[]);
    assert_eq!(whole.header("cache-control"), "public, max-age=31536000, immutable");
    let etag = whole.header("etag").to_owned();
    assert_eq!(etag, format!("\"{}\"", sha256(&world.file)));
    let part = muztazh.get(ASK_FILE, &[("range", "bytes=10-19"), ("if-range", &etag)]);
    assert_eq!((part.status, &part.body[..]), (206, &world.file[10..20]));
    assert_eq!(part.header("content-range"), format!("bytes 10-19/{}", world.file.len()));
    assert_eq!(muztazh.get(ASK_FILE, &[("range", "bytes=10-19"), ("if-range", "\"old\"")]).status, 200);
    let outside = muztazh.get(ASK_FILE, &[("range", "bytes=9999999-")]);
    assert_eq!((outside.status, outside.header("cache-control")), (416, "no-store"));
    let same = muztazh.get(ASK_FILE, &[("if-none-match", &etag)]);
    assert_eq!((same.status, same.body.len()), (304, 0));
    let head = muztazh.ask("HEAD", ASK_FILE, &[]);
    assert_eq!((head.status, head.body.len()), (200, 0));
    assert_eq!(head.header("content-length"), world.file.len().to_string());
    assert_eq!(muztazh.ask("HEAD", ASK_FILE, &[("range", "bytes=10-19")]).status, 200);
    let put = muztazh.ask("PUT", ASK_FILE, &[]);
    assert_eq!((put.status, put.header("allow")), (405, "GET, HEAD"));
}

#[test]
fn a_kept_crate_outlives_its_index() {
    let world = world("outlives");
    let store = ["--index-ttl", "0", "--stale-limit", "0"];
    let muztazh = world.muztazh(&store);
    assert_eq!(muztazh.get(ASK_FILE, &[]).status, 200);
    world.registry.mood(Mood::Down);
    assert_eq!(muztazh.get(ASK_INDEX, &[]).status, 502);
    let kept = muztazh.get(ASK_FILE, &[]);
    assert_eq!((kept.status, kept.header("x-cache"), &kept.body), (200, "hit", &world.file));
}

#[test]
fn a_file_lost_from_the_store_is_fetched_again() {
    let world = world("lost");
    let muztazh = world.muztazh(&[]);
    for ask in [ASK_FILE, ASK_INDEX] {
        assert_eq!(muztazh.get(ASK_FILE, &[]).status, 200);
        std::fs::remove_dir_all(world.dir.join("store/blobs")).unwrap();
        let answer = muztazh.get(ask, &[]);
        assert_eq!((answer.status, answer.header("x-cache")), (200, "miss"), "{ask}");
    }
}

#[test]
fn a_page_that_is_no_index_is_not_kept() {
    let world = world("page");
    let muztazh = world.muztazh(&[]);
    world.registry.put(INDEX, "<html>Back soon</html>");
    assert_eq!(muztazh.get(ASK_INDEX, &[]).status, 502);
    assert_eq!(files_in(&world.dir.join("store/blobs")), 0);
}

#[test]
fn a_record_that_cant_be_written_is_no_reason_to_fail() {
    use std::os::unix::fs::PermissionsExt as _;
    let world = world("full");
    let muztazh = world.muztazh(&["--index-ttl", "0"]);
    assert_eq!(muztazh.get(ASK_INDEX, &[]).status, 200);
    let records = world.dir.join("store/records/cargo/ti/ny");
    std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o555)).unwrap();
    let answer = muztazh.get(ASK_INDEX, &[]);
    std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!((answer.status, answer.header("x-cache")), (200, "checked"));
}

#[test]
fn a_registry_that_hangs_is_not_waited_for_when_there_is_a_copy() {
    let world = world("hangs");
    let muztazh = world.muztazh(&["--index-ttl", "0"]);
    assert_eq!(muztazh.get(ASK_INDEX, &[]).status, 200);
    world.registry.hold(true);
    let start = Instant::now();
    for _ in 0..3 {
        assert_eq!(muztazh.get(ASK_INDEX, &[]).header("x-cache"), "stale");
    }
    // cargo gives up after 30 s. The second and third don't ask.
    assert!(start.elapsed() < Duration::from_secs(15), "{:?}", start.elapsed());
    assert_eq!(world.registry.asked(INDEX), 2);
    // The fetch nobody waited for goes on, so a slow registry still brings the news.
    let newer = index(&[("1.0.0", &world.file), ("1.0.1", b"newer")]);
    world.registry.put(INDEX, newer.clone());
    world.registry.hold(false);
    let before = Instant::now();
    while muztazh.get(ASK_INDEX, &[]).body != newer.as_bytes() {
        assert!(before.elapsed() < Duration::from_secs(10), "the new index never came");
    }
}

#[test]
fn a_version_published_again_is_served_with_its_new_checksum() {
    let world = world("again");
    let muztazh = world.muztazh(&[]);
    assert_eq!(muztazh.get(ASK_INDEX, &[]).status, 200);
    world.registry.put(INDEX, index(&[("1.0.0", b"again")]));
    world.registry.put(FILE, "again");
    assert_eq!(muztazh.get(ASK_FILE, &[]).body, b"again");
}

#[test]
fn a_damaged_index_is_fetched_again_and_never_a_missing_crate() {
    let world = world("damaged");
    let muztazh = world.muztazh(&[]);
    assert_eq!(muztazh.get(ASK_INDEX, &[]).status, 200);
    let sum = sha256(index(&[("1.0.0", &world.file)]).as_bytes());
    let blob = world.dir.join("store/blobs").join(&sum[..2]).join(&sum);
    std::fs::write(&blob, "{").unwrap();
    assert_eq!(muztazh.get(ASK_FILE, &[]).body, world.file);
    std::fs::write(&blob, "{").unwrap();
    assert_eq!(muztazh.get(ASK_INDEX, &[]).body, index(&[("1.0.0", &world.file)]).as_bytes());
}

#[test]
fn paths_that_name_no_crate_ask_nobody() {
    let world = world("paths");
    let muztazh = world.muztazh(&[]);
    for path in [
        "/",
        "/cargo/index/ti/ny/../../secret",
        "/cargo/index/xx/yy/tiny-crate",
        "/cargo/index/Ti/ny/Tiny-crate",
        "/cargo/crates/tiny-crate/other-1.0.0.crate",
        "/cargo/crates/tiny-crate/tiny-crate-1.0.0%2f..%2fx.crate",
        "/cargo/crates/..%2f..%2fx/x-1.crate",
    ] {
        assert_eq!(muztazh.get(path, &[]).status, 404, "{path}");
    }
    assert_eq!(world.registry.asked_at_all(), 0);
}

#[test]
fn with_tokens_only_who_has_one_is_served() {
    let world = world("tokens");
    let tokens = world.dir.join("tokens");
    std::fs::write(&tokens, format!("laptop {} 9999-12-31\n", sha256(b"for-this-test"))).unwrap();
    let muztazh = world.muztazh(&["--tokens", tokens.to_str().unwrap()]);
    for path in ["/cargo/index/config.json", ASK_INDEX, ASK_FILE] {
        assert_eq!(muztazh.get(path, &[]).status, 401, "{path}");
        assert_eq!(muztazh.get(path, &[("authorization", "wrong")]).status, 401, "{path}");
    }
    assert_eq!(world.registry.asked(INDEX), 0, "a stranger makes no request upstream");
    let kept = muztazh.get(ASK_FILE, &[("authorization", "Bearer for-this-test")]);
    assert_eq!((kept.status, kept.header("cache-control")), (200, "private, max-age=31536000, immutable"));
    let (home, app) = world.project("app", &muztazh);
    assert!(!cargo(&home, &app).arg("fetch").output().unwrap().status.success());
    passed(&cargo(&home, &app).arg("fetch").env("CARGO_REGISTRIES_MUZTAZH_TOKEN", "for-this-test").output().unwrap());
}

/// A registry that has stopped halfway through a crate of over a megabyte.
fn halfway(name: &str) -> (World, Muztazh, Vec<u8>) {
    let world = world(name);
    let large = b"a large crate ".repeat(100_000);
    world.registry.put(INDEX, index(&[("1.0.0", &large)]));
    world.registry.put(FILE, large.clone());
    let muztazh = world.muztazh(&[]);
    assert_eq!(muztazh.get(ASK_INDEX, &[]).status, 200);
    world.registry.mood(Mood::Pauses);
    (world, muztazh, large)
}

#[test]
fn a_large_file_reaches_all_who_ask_while_it_arrives() {
    let (world, muztazh, large) = halfway("arriving");
    let mut first = muztazh.begin("GET", ASK_FILE, &[]);
    first.wait_for(200_000);
    let mut part = muztazh.begin("GET", ASK_FILE, &[("range", "bytes=0-9")]);
    let mut head = muztazh.begin("HEAD", ASK_FILE, &[]);
    // One that asked for the whole after them has some of it by now.
    let mut second = muztazh.begin("GET", ASK_FILE, &[]);
    second.wait_for(200_000);
    assert!(part.is_silent() && head.is_silent());
    world.registry.mood(Mood::Well);
    for begun in [first, second] {
        let answer = begun.end();
        assert_eq!((answer.status, answer.header("x-cache")), (200, "miss"));
        assert_eq!((answer.header("etag"), answer.header("accept-ranges")), ("", ""));
        assert_eq!(answer.header("content-length"), large.len().to_string());
        assert!(answer.body == large, "{} bytes", answer.body.len());
    }
    let part = part.end();
    assert_eq!((part.status, part.body.as_slice()), (206, &large[..10]));
    let head = head.end();
    assert_eq!((head.status, head.header("content-length")), (200, large.len().to_string().as_str()));
    assert_eq!(world.registry.asked(FILE), 1);
}

#[test]
fn a_large_file_that_is_wrong_or_cut_off_never_gets_to_its_end() {
    let ends = |name: &str, end: Mood, wrong: bool| {
        let (world, muztazh, large) = halfway(name);
        if wrong {
            let mut other = large.clone();
            other[0] ^= 1;
            world.registry.put(FILE, other);
        }
        let mut begun = muztazh.begin("GET", ASK_FILE, &[]);
        begun.wait_for(200_000);
        world.registry.mood(end);
        let answer = begun.end();
        assert_eq!(answer.header("content-length"), large.len().to_string());
        assert!(answer.body.len() <= large.len() - (64 << 10), "{} bytes", answer.body.len());
        // After the fetch has ended: this one asks anew, and fails before its first byte.
        assert_eq!(muztazh.get(ASK_FILE, &[]).status, 502);
        let store = world.dir.join("store");
        assert_eq!((files_in(&store.join("blobs")), files_in(&store.join("incoming"))), (1, 0));
    };
    std::thread::scope(|scope| {
        scope.spawn(|| ends("arriving-wrong", Mood::Well, true));
        scope.spawn(|| ends("arriving-cut-off", Mood::CutsOff, false));
    });
}

fn token(file: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_muztazh")).arg("token").args(args).arg("--tokens").arg(file).output().expect("run muztazh")
}

/// Makes a token that has to work.
fn add(file: &Path, name: &str) -> String {
    let out = token(file, &["add", name]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("text").trim().to_owned()
}

/// Asks with `token` until the answer is `want`: the server looks at its file every few seconds.
fn becomes(muztazh: &Muztazh, token: &str, want: u16) {
    let start = Instant::now();
    while muztazh.get("/cargo/index/config.json", &[("authorization", token)]).status != want {
        assert!(start.elapsed() < Duration::from_secs(20), "never {want}");
        std::thread::park_timeout(Duration::from_millis(50));
    }
}

#[test]
fn a_token_is_given_out_and_withdrawn_without_a_restart() {
    let dir = scratch("tokens-live");
    let file = dir.join("tokens");
    let laptop = add(&file, "a-laptop");
    assert!(laptop.starts_with("mzt_") && laptop.len() == 68);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("a-laptop ") && !text.contains(&laptop) && !text.contains(&laptop[4..]));
    let muztazh = Muztazh::start(&dir.join("store"), &["--tokens", file.to_str().unwrap()]);
    becomes(&muztazh, &laptop, 200);
    let ci = add(&file, "example/app-ci");
    becomes(&muztazh, &ci, 200);
    assert!(token(&file, &["remove", "a-laptop"]).status.success());
    becomes(&muztazh, &laptop, 401);
    becomes(&muztazh, &ci, 200);
    // The last one too.
    assert!(token(&file, &["remove", "example/app-ci"]).status.success());
    becomes(&muztazh, &ci, 401);
}

#[test]
fn a_token_whose_last_day_is_over_says_so() {
    let dir = scratch("tokens-ended");
    let file = dir.join("tokens");
    let old = add(&file, "old");
    let text = std::fs::read_to_string(&file).unwrap();
    let (rest, _day) = text.trim_end().rsplit_once(' ').unwrap();
    std::fs::write(&file, format!("{rest} 2020-02-29\n")).unwrap();
    let listed = token(&file, &["list"]);
    assert_eq!(String::from_utf8_lossy(&listed.stdout), "old 2020-02-29 ended\n");
    let muztazh = Muztazh::start(&dir.join("store"), &["--tokens", file.to_str().unwrap()]);
    let answer = muztazh.get("/cargo/index/config.json", &[("authorization", &old)]);
    assert_eq!((answer.status, answer.body.as_slice()), (401, b"the token of old was good until 2020-02-29\n".as_slice()));
}

#[test]
fn one_name_has_one_token() {
    let file = scratch("tokens-names").join("tokens");
    add(&file, "ci");
    for (args, why) in [
        (vec!["add", "ci"], "has a token already"),
        (vec!["add", "two words"], "is no name"),
        (vec!["add", "x", "--days", "0"], "0"),
        (vec!["remove", "c"], "has no token"),
    ] {
        let out = token(&file, &args);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && out.stdout.is_empty() && error.contains(why), "{args:?}: {error}");
    }
    let text = std::fs::read_to_string(&file).unwrap();
    assert_eq!(text.lines().count(), 1);
    std::fs::write(&file, format!("{text}oops\n")).unwrap();
    let out = token(&file, &["add", "another"]);
    assert!(!out.status.success() && out.stdout.is_empty(), "a broken file is not made longer");
}

#[test]
fn without_a_good_token_no_registry_is_asked() {
    let dir = scratch("tokens-nobody");
    let file = dir.join("tokens");
    add(&file, "ci");
    let registry = Registry::start();
    let args = ["--tokens", file.to_str().unwrap(), "--cargo-index", &registry.url, "--maven-central", &registry.url];
    let muztazh = Muztazh::start(&dir.join("store"), &args);
    for path in ["/cargo/index/se/rd/serde", "/maven/central/junit/junit/4.13.2/junit-4.13.2.jar"] {
        for headers in [vec![], vec![("authorization", "Bearer mzt_wrong")]] {
            assert_eq!(muztazh.ask("GET", path, &headers).status, 401);
        }
    }
    assert_eq!((registry.asked_at_all(), files_in(&dir.join("store/blobs"))), (0, 0));
}

#[test]
fn a_changed_token_file_keeps_its_mode_and_nothing_is_written_through_a_link() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let dir = scratch("tokens-link");
    let (file, link, victim) = (dir.join("tokens"), dir.join("link"), dir.join("victim"));
    add(&file, "a");
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
    // A link where the new file is written first: what it names is left alone.
    std::fs::write(&victim, "mine").unwrap();
    symlink(&victim, dir.join("tokens.new")).unwrap();
    add(&file, "b");
    assert!(token(&file, &["remove", "a"]).status.success());
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "mine");
    assert_eq!(mode(&file), 0o640);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("b ") && text.lines().count() == 1, "{text}");
    // The file by another name: refused, with the file's own.
    symlink(&file, &link).unwrap();
    for args in [["remove", "b"], ["add", "c"]] {
        let out = token(&link, &args);
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && out.stdout.is_empty() && error.contains(file.to_str().unwrap()), "{error}");
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    std::fs::remove_file(&link).unwrap();
    symlink(dir.join("missing"), &link).unwrap();
    assert!(!token(&link, &["add", "c"]).status.success());
}

#[test]
fn changes_at_once_are_all_made() {
    let file = scratch("tokens-at-once").join("tokens");
    add(&file, "old");
    std::thread::scope(|scope| {
        let file = &file;
        for at in 0..8 {
            scope.spawn(move || add(file, &format!("ci-{at}")));
        }
        scope.spawn(move || assert!(token(file, &["remove", "old"]).status.success()));
    });
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.lines().count() == 8 && !text.contains("old"), "{text}");
}
