//! The installed `cargo` against muztazh in Cloudflare's runtime, and muztazh against a registry that counts what it is
//! asked.

#[expect(dead_code, reason = "some of it is for the other formats' tests")]
mod support;

use std::time::{Duration, Instant};

use support::worker::Worker;
use support::world::{
    ASK_INDEX, ASK_VERSION, FILE, INDEX, KEPT_INDEX, ask_file, ask_who, cargo, day_of, index, index_of, passed, published_by, sha256, world,
};
use support::{Answer, Mood, Registry};

#[test]
fn cargo_builds_through_it_and_the_second_fetch_is_from_the_cache() {
    let world = world("second-fetch");
    let worker = world.worker(&[]);
    let run = |name: &str, token: &str| {
        let (home, app) = world.project(name, &worker.muztazh);
        let out = cargo(&home, &app).env("CARGO_REGISTRIES_MUZTAZH_TOKEN", token).args(["run", "--quiet"]).output().unwrap();
        (out, app)
    };
    let (refused, _) = run("refused", "mzt_wrong");
    assert!(!refused.status.success() && world.registry.asked_at_all() == 0, "{}", String::from_utf8_lossy(&refused.stderr));
    let (first, app) = run("first", &worker.token);
    passed(&first);
    // Nothing a project commits changes: its lock file still says crates.io.
    let lock = std::fs::read_to_string(app.join("Cargo.lock")).unwrap();
    assert!(lock.contains("registry+https://github.com/rust-lang/crates.io-index"), "{lock}");
    assert!(lock.contains(&sha256(&world.file)), "{lock}");
    assert_eq!((world.registry.asked(INDEX), world.registry.asked(FILE)), (1, 1));

    // Another machine, as far as cargo can tell, while the registry is down.
    world.registry.mood(Mood::Down);
    passed(&run("second", &worker.token).0);
    assert_eq!((world.registry.asked(INDEX), world.registry.asked(FILE)), (1, 1));
    assert_eq!(worker.get(&world.ask_file()).header("x-cache"), "hit");
}

#[test]
fn a_file_the_index_doesnt_name_never_reaches_cargo() {
    let world = world("mismatch");
    world.registry.put(FILE, "not the crate");
    let worker = world.worker(&[]);
    for ask in [world.ask_file(), ASK_VERSION.to_owned()] {
        let answer = worker.get(&ask);
        assert_eq!((answer.status, answer.header("cache-control")), (502, "no-store"), "{ask}");
    }
    let (home, app) = world.project("app", &worker.muztazh);
    let out = cargo(&home, &app).env("CARGO_REGISTRIES_MUZTAZH_TOKEN", &worker.token).arg("fetch").output().unwrap();
    assert!(!out.status.success());
    assert_eq!(worker.r2.keys(""), [KEPT_INDEX, "tokens"]);
    // The next request asks again, so a mended registry is enough.
    world.registry.put(FILE, world.file.clone());
    assert_eq!(worker.get(ASK_VERSION).body, world.file);
    assert_eq!(worker.r2.keys("files/"), [format!("files/{}", sha256(&world.file))]);
}

#[test]
fn a_file_cut_off_halfway_is_an_error_and_not_kept() {
    let world = world("cut-off");
    let worker = world.worker(&[]);
    world.registry.mood(Mood::CutsOff);
    assert_eq!(worker.get(ASK_INDEX).status, 502);
    assert_eq!(worker.r2.keys(""), ["tokens"]);
    world.registry.mood(Mood::Well);
    assert_eq!(worker.get(ASK_INDEX).status, 200);
    world.registry.mood(Mood::CutsOff);
    assert_eq!(worker.get(&world.ask_file()).status, 502);
    // A kept connection may have been closed just then, so each is tried twice.
    assert_eq!((world.registry.asked(FILE), world.registry.asked(INDEX)), (2, 3));
    assert_eq!(worker.r2.keys(""), [KEPT_INDEX, "tokens"]);
}

#[test]
fn many_at_once_are_one_fetch() {
    let world = world("at-once");
    // Enough for many pieces on every way it takes.
    let large = b"a large crate ".repeat(500_000);
    world.registry.put(INDEX, index(&[("1.0.0", &large)]));
    world.registry.put(FILE, large.clone());
    let worker = world.worker(&[]);
    assert_eq!(worker.get(ASK_INDEX).status, 200);
    world.registry.hold(true);
    let about_to_ask = std::sync::Barrier::new(41);
    let by_hash = ask_file("1.0.0", &large);
    std::thread::scope(|scope| {
        let ask = |at: usize| {
            about_to_ask.wait();
            worker.get(if at.is_multiple_of(2) { &by_hash } else { ASK_VERSION })
        };
        let asking: Vec<_> = (0..40).map(|at| scope.spawn(move || ask(at))).collect();
        about_to_ask.wait();
        while world.registry.asked(FILE) == 0 {
            std::thread::yield_now();
        }
        #[expect(clippy::disallowed_methods, reason = "nothing shows from outside that the other 39 have arrived and wait")]
        std::thread::sleep(Duration::from_millis(500));
        world.registry.hold(false);
        for answer in asking {
            let got = answer.join().unwrap();
            // Without the file itself in the message.
            assert!(
                got.body == large,
                "{} with {} bytes: {}",
                got.status,
                got.body.len(),
                got.body[..got.body.len().min(200)].escape_ascii()
            );
        }
    });
    assert_eq!(world.registry.asked(FILE), 1);
}

#[test]
fn a_fetch_goes_on_when_the_one_who_started_it_leaves() {
    let world = world("leaves");
    let worker = world.worker(&[]);
    assert_eq!(worker.get(ASK_INDEX).status, 200);
    world.registry.hold(true);
    let first = worker.begin("GET", &world.ask_file(), &[]);
    while world.registry.asked(FILE) == 0 {
        std::thread::yield_now();
    }
    drop(first);
    world.registry.hold(false);
    let start = Instant::now();
    while worker.r2.keys("files/").is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10), "it never came");
        std::thread::yield_now();
    }
    assert_eq!(worker.get(&world.ask_file()).body, world.file);
    assert_eq!(world.registry.asked(FILE), 1);
}

#[test]
fn an_index_is_checked_when_due_and_outlives_its_registry() {
    let world = world("stale");
    // Without the hold what is new is wanted, so the check is waited for.
    let worker = world.worker(&[("INDEX_SECONDS", "0"), ("HOLD_SECONDS", "0")]);
    assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "miss");
    assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "checked");
    world.registry.mood(Mood::Down);
    let stale = worker.get(ASK_INDEX);
    assert_eq!((stale.status, stale.header("x-cache")), (200, "stale"));
    assert_eq!(stale.header("x-keep"), "200 public, max-age=0, must-revalidate");
    // Tried twice, and then left alone for a while.
    assert_eq!((worker.get(ASK_INDEX).header("x-cache"), world.registry.asked(INDEX)), ("stale", 4));
    // A crate it never had is an error, not "no such crate": cargo must not think it is gone.
    let down = worker.get("/cargo/index/ot/he/other");
    assert_eq!((down.status, down.header("cache-control")), (502, "no-store"));
    world.registry.mood(Mood::Well);
    assert_eq!(worker.get("/cargo/index/ot/he/other").status, 404);
}

#[test]
fn cargo_doesnt_pick_a_version_of_yesterday_and_is_told_why_it_cant_have_its_file() {
    let world = world("hold");
    let new = b"the file of 1.0.1";
    // The 3 days of the first are over since midnight, and those of the second aren't.
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -3), ("1.0.1", new, -2)]));
    world.registry.put("/files/tiny-crate/tiny-crate-1.0.1.crate", new);
    let run = |name: &str, worker: &Worker, lock: Option<&str>, args: &[&str]| {
        let (home, app) = world.project(name, &worker.muztazh);
        if let Some(lock) = lock {
            std::fs::write(app.join("Cargo.lock"), lock).unwrap();
        }
        let out = cargo(&home, &app).env("CARGO_REGISTRIES_MUZTAZH_TOKEN", &worker.token).args(args).output().unwrap();
        (out, std::fs::read_to_string(app.join("Cargo.lock")).unwrap_or_default())
    };
    let open = world.worker(&[("HOLD_SECONDS", "0")]);
    let (out, newest) = run("open", &open, None, &["generate-lockfile"]);
    passed(&out);
    assert!(newest.contains("\"1.0.1\""), "{newest}");
    assert_eq!(open.get(ASK_INDEX).body, index_of(&[("1.0.0", &world.file, -3), ("1.0.1", new, -2)]).as_bytes());
    drop(open);

    let worker = world.worker(&[]);
    let (out, lock) = run("held", &worker, None, &["run", "--quiet"]);
    passed(&out);
    assert!(lock.contains("\"1.0.0\"") && !lock.contains("\"1.0.1\""), "{lock}");
    // A lock file that names it already isn't told that there is no such version.
    let (out, _) = run("locked", &worker, Some(&newest), &["fetch", "--locked"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success()
            && said.contains("muztazh-held: tiny-crate 1.0.1 was published at")
            && said.contains(&format!("lets this one through at {}T00:00:00Z", day_of(1))),
        "{said}"
    );
    for ask in [&ask_file("1.0.1", new), "/cargo/crates/tiny-crate/tiny-crate-1.0.1.crate"] {
        let answer = worker.get(ask);
        assert_eq!((answer.status, answer.header("cache-control")), (403, "no-store"), "{ask}");
    }
    assert_eq!(world.registry.asked("/files/tiny-crate/tiny-crate-1.0.1.crate"), 0);
    assert_eq!(worker.r2.keys("files/"), [format!("files/{}", sha256(&world.file))]);

    // Marked, the index is another file than the one in R2, and has to say so.
    let got = worker.get(ASK_INDEX);
    let head = worker.ask("HEAD", ASK_INDEX, &[]);
    assert_eq!((head.header("etag"), head.header("content-length")), (got.header("etag"), got.body.len().to_string().as_str()));
    assert_eq!(worker.ask("GET", ASK_INDEX, &[("if-none-match", got.header("etag"))]).status, 304);
}

#[test]
fn what_is_on_the_list_is_let_through_at_once() {
    let world = world("let-through");
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, 0)]));
    let worker = world.worker(&[]);
    // One slip in it doesn't matter to the other lines.
    worker.r2.put("let-through", "# urgent\ncargo tiny-* 1.0.0\ncargo\n");
    let (home, app) = world.project("app", &worker.muztazh);
    passed(&cargo(&home, &app).env("CARGO_REGISTRIES_MUZTAZH_TOKEN", &worker.token).args(["run", "--quiet"]).output().unwrap());
}

/// What was let through by mistake is taken back, and cargo has to see that: it asks with the etag it has.
#[test]
fn a_change_to_the_list_is_seen_in_the_index() {
    let world = world("let-through-changed");
    let text = index_of(&[("1.0.0", &world.file, -9), ("1.0.1", b"one", -1), ("1.0.2", b"two", -1)]);
    world.registry.put(INDEX, text);
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    let let_through = |worker: &Worker| {
        let got = worker.get(ASK_INDEX);
        let text = String::from_utf8(got.body.clone()).unwrap();
        let open = text.lines().filter(|line| line.contains("\"yanked\":false")).count();
        (
            open,
            ["1.0.1", "1.0.2"].map(|version| text.lines().any(|l| l.contains(version) && l.contains("false"))),
            got.header("etag").to_owned(),
        )
    };
    worker.r2.put("let-through", "cargo tiny-crate 1.0.1\n");
    let (open, which, first) = let_through(&worker);
    assert_eq!((open, which), (2, [true, false]));
    worker.r2.put("let-through", "cargo tiny-crate 1.0.2\n");
    let (open, which, second) = let_through(&worker);
    assert_eq!((open, which), (2, [false, true]));
    assert_eq!(worker.ask("GET", ASK_INDEX, &[("if-none-match", &first)]).status, 200);
    // While R2 doesn't give the list, the one from before is used.
    worker.r2.break_one("let-through");
    assert_eq!(let_through(&worker), (2, [false, true], second));
}

/// The versions that an index has, but for those marked as yanked.
fn open_in(index: &[u8]) -> Vec<String> {
    let lines = std::str::from_utf8(index).unwrap().lines().filter(|line| line.contains("\"yanked\":false"));
    lines.map(|line| line.split("\"vers\":\"").nth(1).unwrap().split('"').next().unwrap().to_owned()).collect()
}

/// An index is given out before it is known who published what is new in it. Returns the first one that has these versions.
fn once_open(worker: &Worker, index: &str, versions: &[&str]) -> Answer {
    let start = Instant::now();
    loop {
        let got = worker.get(index);
        let open = open_in(&got.body);
        if open == versions {
            return got;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "{open:?}");
        #[expect(clippy::disallowed_methods, reason = "nothing says when crates.io has answered")]
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// For how many seconds a client may keep an answer that changes.
fn kept_for(answer: &Answer) -> u32 {
    let keep = answer.header("cache-control");
    let seconds = keep.strip_prefix("private, max-age=").and_then(|keep| keep.strip_suffix(", must-revalidate"));
    seconds.and_then(|seconds| seconds.parse().ok()).unwrap_or_else(|| panic!("{keep}"))
}

#[test]
fn what_a_publisher_on_the_list_publishes_is_let_through_at_once() {
    let world = world("publisher");
    let (ours, other, mine) = (b"from our repository".as_slice(), b"from another".as_slice(), b"with a token".as_slice());
    let versions = [("1.0.0", &world.file[..], -9), ("1.0.1", ours, -1), ("1.0.2", other, -1), ("1.0.3", mine, -1)];
    world.registry.put(INDEX, index_of(&versions));
    for (version, file, _) in versions {
        world.registry.put(&format!("/files/tiny-crate/tiny-crate-{version}.crate"), file);
    }
    let who = &ask_who("tiny-crate", &["1.0.1", "1.0.2", "1.0.3"]);
    world.registry.put(who, published_by(&[(ours, "Ours/tiny"), (other, "ours-not/tiny"), (mine, "42")]));

    // Nobody is asked while no line names a publisher.
    let plain = world.worker(&[]);
    plain.r2.put("let-through", "cargo other *\n");
    assert_eq!(open_in(&plain.get(ASK_INDEX).body), ["1.0.0"]);
    assert_eq!(world.registry.asked(who), 0);
    drop(plain);

    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    worker.r2.put("let-through", "cargo from github:ours\n");
    once_open(&worker, ASK_INDEX, &["1.0.0", "1.0.1"]);
    let (home, app) = world.project("app", &worker.muztazh);
    passed(&cargo(&home, &app).env("CARGO_REGISTRIES_MUZTAZH_TOKEN", &worker.token).arg("generate-lockfile").output().unwrap());
    let lock = std::fs::read_to_string(app.join("Cargo.lock")).unwrap();
    assert!(lock.contains("\"1.0.1\""), "{lock}");
    assert_eq!(worker.get(&ask_file("1.0.1", ours)).body, ours);
    assert_eq!(worker.get("/cargo/crates/tiny-crate/tiny-crate-1.0.1.crate").body, ours);
    for (version, file) in [("1.0.2", other), ("1.0.3", mine)] {
        assert_eq!(worker.get(&ask_file(version, file)).status, 403, "{version}");
    }
    // Another line counts for what is known already.
    worker.r2.put("let-through", "cargo from user:42\n");
    let got = worker.get(ASK_INDEX);
    assert_eq!(open_in(&got.body), ["1.0.0", "1.0.3"]);
    assert_eq!(worker.get(&ask_file("1.0.3", mine)).body, mine);
    let head = worker.ask("HEAD", ASK_INDEX, &[]);
    assert_eq!((head.header("etag"), head.header("content-length")), (got.header("etag"), got.body.len().to_string().as_str()));
    assert_eq!(world.registry.asked(who), 1);
}

/// Then a version is held, but not refused for good: it may be one of our own.
#[test]
fn a_version_is_held_while_nobody_knows_who_published_it() {
    let world = world("publisher-unknown");
    let (new, before) = (b"of today".as_slice(), b"deleted, and published again since".as_slice());
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9), ("1.0.1", new, -1)]));
    world.registry.put("/files/tiny-crate/tiny-crate-1.0.1.crate", new);
    let who = &ask_who("tiny-crate", &["1.0.1"]);
    for (said, asked) in [(None, 1), (Some("<html>".to_owned()), 2), (Some(published_by(&[(before, "ours/tiny")])), 3)] {
        if let Some(said) = said {
            world.registry.put(who, said);
        }
        let worker = world.worker(&[]);
        worker.r2.put("let-through", "cargo from github:ours\n");
        for _ in 0..2 {
            let index = worker.get(ASK_INDEX);
            assert_eq!(open_in(&index.body), ["1.0.0"]);
            assert!(kept_for(&index) <= 10, "{index:?}");
        }
        let file = worker.get(&ask_file("1.0.1", new));
        let why = String::from_utf8(file.body).unwrap();
        assert!(file.status == 502 && why.contains("doesn't say now who published it") && why.contains("1.0.1 was published at"), "{why}");
        assert_eq!(worker.r2.keys("files/").len(), 0);
        // It was left alone for a while.
        assert_eq!(world.registry.asked(who), asked);
    }
}

/// Of over 100 that are held the newest count, in questions of 50.
#[test]
fn what_is_known_of_some_versions_counts_without_the_others() {
    let world = world("publisher-some");
    let files: Vec<_> = (0..120).map(|patch| (format!("1.0.{patch}"), format!("file {patch}"))).collect();
    world.registry.put(INDEX, index_of(&files.iter().map(|(version, file)| (version.as_str(), file.as_bytes(), -1)).collect::<Vec<_>>()));
    let (first, second) = (&files[20..70], &files[70..]);
    for part in [first, second] {
        let who = ask_who("tiny-crate", &part.iter().map(|(version, _)| version.as_str()).collect::<Vec<_>>());
        // The very last one isn't known there yet.
        let known = part.iter().filter(|(version, _)| version != "1.0.119").map(|(_, file)| (file.as_bytes(), "ours/tiny"));
        world.registry.put(&who, published_by(&known.collect::<Vec<_>>()));
    }
    let worker = world.worker(&[]);
    worker.r2.put("let-through", "cargo from github:ours\n");
    let ours: Vec<_> = files[20..119].iter().map(|(version, _)| version.as_str()).collect();
    for _ in 0..2 {
        assert!(kept_for(&once_open(&worker, ASK_INDEX, &ours)) <= 10);
    }
    // The index, and two questions.
    assert_eq!(world.registry.asked_at_all(), 3);
}

/// An index is given out without waiting, and a file when it is known.
#[test]
fn a_slow_answer_about_the_publisher_is_waited_for_by_a_file() {
    let (world, api) = (world("publisher-slow"), Registry::start());
    let new = b"of today".as_slice();
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9), ("1.0.1", new, -1)]));
    world.registry.put("/files/tiny-crate/tiny-crate-1.0.1.crate", new);
    api.put(&ask_who("tiny-crate", &["1.0.1"]), published_by(&[(new, "ours/tiny")]));
    api.hold(true);
    let worker = world.worker(&[("CARGO_API", &format!("{}/api", api.url))]);
    worker.r2.put("let-through", "cargo from github:ours\n");
    let start = Instant::now();
    let first = worker.get(ASK_INDEX);
    // It waited for 3 seconds once.
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    assert!(open_in(&first.body) == ["1.0.0"] && kept_for(&first) <= 10, "{first:?}");
    // The question goes on without who asked for the index.
    api.wait_for(1);
    let mut file = worker.begin("GET", &ask_file("1.0.1", new), &[]);
    assert!(file.is_silent());
    api.hold(false);
    assert_eq!(file.end().body, new);
    assert_eq!(open_in(&worker.get(ASK_INDEX).body), ["1.0.0", "1.0.1"]);
    assert_eq!(api.asked_at_all(), 1);
}

/// crates.io allows one question a second.
#[test]
fn crates_are_asked_about_one_after_another() {
    let world = world("publisher-turns");
    let worker = world.worker(&[]);
    worker.r2.put("let-through", "cargo from github:ours\n");
    let names = ["tiny-a", "tiny-b", "tiny-c"];
    for name in names {
        world.registry.put(&format!("/index/ti/ny/{name}"), index_of(&[("1.0.0", name.as_bytes(), -1)]).replace("tiny-crate", name));
        world.registry.put(&ask_who(name, &["1.0.0"]), published_by(&[(name.as_bytes(), "ours/x")]));
    }
    let start = Instant::now();
    let indexes = names.map(|name| format!("/cargo/index/ti/ny/{name}"));
    for index in &indexes {
        assert_eq!(open_in(&worker.get(index).body), [""; 0]);
    }
    for index in &indexes {
        once_open(&worker, index, &["1.0.0"]);
    }
    assert!(start.elapsed() > Duration::from_secs(2), "{:?}", start.elapsed());
}

/// A build waits for a file, and nobody for what is new in an index.
#[test]
fn a_file_goes_before_the_indexes_that_wait_to_ask_about_their_crates() {
    let world = world("publisher-first");
    let worker = world.worker(&[]);
    worker.r2.put("let-through", "cargo from github:ours\n");
    let names: Vec<_> = (b'a'..=b'j').map(|last| format!("tiny-{}", char::from(last))).collect();
    for name in &names {
        world.registry.put(&format!("/index/ti/ny/{name}"), index_of(&[("1.0.0", name.as_bytes(), -1)]).replace("tiny-crate", name));
        world.registry.put(&ask_who(name, &["1.0.0"]), published_by(&[(name.as_bytes(), "ours/x")]));
        world.registry.put(&format!("/files/{name}/{name}-1.0.0.crate"), name.as_bytes());
    }
    let (unasked, asked) = names.split_last().unwrap();
    for name in asked {
        assert_eq!(open_in(&worker.get(&format!("/cargo/index/ti/ny/{name}")).body), [""; 0]);
    }
    let start = Instant::now();
    // The last in the line, and one that isn't in it.
    for name in [asked.last().unwrap(), unasked] {
        let file = ask_file("1.0.0", name.as_bytes()).replace("tiny-crate", name);
        assert_eq!(worker.get(&file).body, name.as_bytes());
    }
    // Behind the others they would be there after 9 seconds.
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    for name in asked {
        once_open(&worker, &format!("/cargo/index/ti/ny/{name}"), &["1.0.0"]);
        assert_eq!(world.registry.asked(&ask_who(name, &["1.0.0"])), 1, "{name}");
    }
}

/// crates.io wasn't asked then, so it didn't fail, and nothing has to be left alone for a while.
#[test]
fn who_waited_too_long_for_its_turn_may_go_on_waiting_at_once() {
    let world = world("publisher-turned-away");
    let worker = world.worker(&[("TURN_SECONDS", "1")]);
    worker.r2.put("let-through", "cargo from github:ours\n");
    let names = ["tiny-a", "tiny-b", "tiny-c", "tiny-d"];
    let files = names.map(|name| {
        world.registry.put(&format!("/index/ti/ny/{name}"), index_of(&[("1.0.0", name.as_bytes(), -1)]).replace("tiny-crate", name));
        world.registry.put(&ask_who(name, &["1.0.0"]), published_by(&[(name.as_bytes(), "ours/x")]));
        world.registry.put(&format!("/files/{name}/{name}-1.0.0.crate"), name.as_bytes());
        ask_file("1.0.0", name.as_bytes()).replace("tiny-crate", name)
    });
    let all = files.each_ref().map(|file| worker.begin("GET", file, &[]));
    let turned_away: Vec<_> = all.into_iter().zip(&files).filter_map(|(got, file)| (got.end().status == 502).then_some(file)).collect();
    assert!((1..4).contains(&turned_away.len()), "{turned_away:?}");
    let start = Instant::now();
    for file in turned_away {
        assert_eq!(worker.get(file).status, 200, "{file}");
    }
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

/// cargo asks for a file right after its index. There is room for the file in a line that is too long for the index.
#[test]
fn a_file_isnt_turned_away_with_its_index() {
    let world = world("publisher-line-full");
    // Eight indexes may wait.
    let worker = world.worker(&[("TURN_SECONDS", "8")]);
    worker.r2.put("let-through", "cargo from github:ours\n");
    let put = |name: &str| {
        world.registry.put(&format!("/index/ti/ny/{name}"), index_of(&[("1.0.0", name.as_bytes(), -1)]).replace("tiny-crate", name));
        world.registry.put(&ask_who(name, &["1.0.0"]), published_by(&[(name.as_bytes(), "ours/x")]));
        world.registry.put(&format!("/files/{name}/{name}-1.0.0.crate"), name.as_bytes());
    };
    let (others, names) = (('a'..='l').map(|last| format!("tiny-{last}")), ["tiny-w", "tiny-x", "tiny-y", "tiny-z"]);
    for name in others {
        put(&name);
        assert_eq!(open_in(&worker.get(&format!("/cargo/index/ti/ny/{name}")).body), [""; 0]);
    }
    for name in names {
        put(name);
    }
    let both = names.map(|name| {
        let index = worker.begin("GET", &format!("/cargo/index/ti/ny/{name}"), &[]);
        (name, index, worker.begin("GET", &ask_file("1.0.0", name.as_bytes()).replace("tiny-crate", name), &[]))
    });
    for (name, index, file) in both {
        assert_eq!(index.end().status, 200, "{name}");
        let file = file.end();
        assert_eq!((file.status, file.body), (200, name.as_bytes().to_vec()), "{name}");
    }
}

/// What a publisher on the list brings out next is wanted at once, also when nothing of it is new now.
#[test]
fn an_index_of_a_publisher_on_the_list_is_checked_often() {
    let world = world("publisher-often");
    world.registry.put(&ask_who("tiny-crate", &["1.0.0"]), published_by(&[(&world.file, "ours/tiny")]));
    for (list, then) in [("cargo from github:ours\n", ["miss", "checked"]), ("cargo from github:other\n", ["hit", "hit"])] {
        world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -1)]));
        let worker = world.worker(&[("INDEX_SECONDS", "1")]);
        worker.r2.put("let-through", list);
        let first = worker.get(ASK_INDEX);
        assert!(first.header("x-cache") == "miss" && kept_for(&first) <= 1, "{first:?}");
        world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
        let later = [(); 2].map(|()| {
            #[expect(clippy::disallowed_methods, reason = "only time makes an index old")]
            std::thread::sleep(Duration::from_millis(1500));
            worker.get(ASK_INDEX).header("x-cache").to_owned()
        });
        assert_eq!(later, then, "{list}");
    }
}

/// What is new in the others is held for days, so nobody misses it.
#[test]
fn only_an_index_with_a_line_on_the_list_is_checked_often() {
    let world = world("index-hour");
    let after = |settings: &[(&str, &str)], list: &str| {
        let worker = world.worker(settings);
        worker.r2.put("let-through", list);
        assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "miss");
        #[expect(clippy::disallowed_methods, reason = "only time makes an index old")]
        std::thread::sleep(Duration::from_millis(2500));
        worker.get(ASK_INDEX).header("x-cache").to_owned()
    };
    let often = ("INDEX_SECONDS", "2");
    assert_eq!(after(&[often], "cargo tiny *\nmaven tiny-crate *\n"), "hit");
    assert_eq!(after(&[often], "cargo tiny-crate 9.9.9\n"), "checked");
    assert_eq!(after(&[often, ("HOLD_SECONDS", "0")], ""), "checked");
}

/// In the address of an index a crate's name has no capitals, and while the list can't be read, nobody knows whom it names.
#[test]
fn a_crate_is_named_whatever_its_capitals_and_while_the_list_cant_be_read() {
    let world = world("capitals");
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]).replace("tiny-crate", "Tiny-Crate"));
    let keep = |list: &str, broken: bool| {
        let worker = world.worker(&[]);
        worker.r2.put("let-through", list);
        if broken {
            worker.r2.break_one("let-through");
        }
        worker.get(ASK_INDEX).header("x-keep").to_owned()
    };
    for (list, broken) in [("cargo Tiny-Crate *\n", false), ("cargo Tiny-* *\n", false), ("", true)] {
        assert_eq!(keep(list, broken), "200 public, max-age=300, must-revalidate", "{list:?}");
    }
    assert_eq!(keep("cargo Tiny *\n", false), "200 public, max-age=3600, stale-while-revalidate=43200, stale-if-error=0");
}

/// Nobody waits for the new one then, but where what is new in it is wanted, or nobody knows.
#[test]
fn an_index_is_given_out_old_only_where_nobody_misses_what_is_new() {
    let world = world("meanwhile");
    let keep = |settings: &[(&str, &str)]| world.worker(settings).get(ASK_INDEX).header("x-keep").to_owned();
    assert!(keep(&[("HOLD_SECONDS", "0")]).ends_with(", must-revalidate"));
    // Never for longer than a version is held.
    assert!(keep(&[("HOLD_SECONDS", "7200")]).ends_with(", stale-while-revalidate=7200, stale-if-error=0"));
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9), ("1.0.1", b"of today", 0)]));
    assert_eq!(keep(&[]), "200 public, max-age=300, must-revalidate");
}

/// Another file of the same version would be held, so the old one does while it is looked up again.
#[test]
fn a_file_by_its_name_is_given_out_old_only_while_another_would_be_held() {
    let world = world("meanwhile-file");
    let new = b"of today".as_slice();
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9), ("1.0.1", new, 0)]));
    world.registry.put("/files/tiny-crate/tiny-crate-1.0.1.crate", new);
    let keep = |settings: &[(&str, &str)], list: &str, ask: &str| {
        let worker = world.worker(settings);
        worker.r2.put("let-through", list);
        let got = worker.get(ask);
        (got.status, got.header("x-keep").to_owned())
    };
    let now = (200, "200 public, max-age=300, must-revalidate".to_owned());
    let old = |seconds: u32| (200, format!("200 public, max-age=300, stale-while-revalidate={seconds}, stale-if-error=0"));
    assert_eq!(keep(&[], "cargo other *\n", ASK_VERSION), old(3300));
    // As long in all as its index is good, which is never longer than a version is held.
    assert_eq!(keep(&[("INDEX_SECONDS", "100")], "cargo other *\n", ASK_VERSION), old(900));
    assert_eq!(keep(&[("HOLD_SECONDS", "600")], "cargo other *\n", ASK_VERSION), old(300));
    assert_eq!(keep(&[("HOLD_SECONDS", "0")], "cargo other *\n", ASK_VERSION), now);
    // A line on any version of it: the next may be let through at once. So may one that was let through itself.
    assert_eq!(keep(&[], "cargo tiny-crate 2.0.0\n", ASK_VERSION), now);
    let by = &ask_who("tiny-crate", &["1.0.1"]);
    world.registry.put(by, published_by(&[(new, "ours/tiny")]));
    assert_eq!(keep(&[], "cargo from github:ours\n", "/cargo/crates/tiny-crate/tiny-crate-1.0.1.crate"), now);
}

/// The index that cargo is shown may be an hour old. One that lets a file in may not.
#[test]
fn a_file_that_was_taken_back_isnt_fetched_by_an_old_index() {
    let world = world("taken-back");
    let worker = world.worker(&[("INDEX_SECONDS", "2")]);
    assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "miss");
    world.registry.put(INDEX, index_of(&[("0.9.0", b"another", -9)]));
    #[expect(clippy::disallowed_methods, reason = "only time makes an index old")]
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(worker.get(&world.ask_file()).status, 404);
    assert_eq!((world.registry.asked(FILE), worker.r2.keys("files/").len()), (0, 0));
}

/// A registry that is down is left alone for a while, for a crate on the list too.
#[test]
fn an_old_index_of_a_named_crate_is_kept_for_a_while_when_its_registry_is_down() {
    let world = world("named-down");
    let worker = world.worker(&[("INDEX_SECONDS", "1")]);
    worker.r2.put("let-through", "cargo tiny-crate 9.9.9\n");
    assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "miss");
    world.registry.mood(Mood::Down);
    #[expect(clippy::disallowed_methods, reason = "only time makes an index old")]
    std::thread::sleep(Duration::from_millis(1500));
    let old = worker.get(ASK_INDEX);
    assert_eq!((old.header("x-cache"), old.header("cache-control")), ("stale", "private, max-age=12, must-revalidate"));
}

/// A version that was taken back is gone from the index first, and one of today isn't in an old index yet.
#[test]
fn a_file_that_the_index_doesnt_name_is_not_there() {
    let world = world("hold-unnamed");
    let new = b"the file of 1.0.1";
    world.registry.put("/files/tiny-crate/tiny-crate-1.0.1.crate", new);
    let worker = world.worker(&[]);
    assert_eq!(worker.get(&ask_file("1.0.1", new)).status, 404);
    // Nor is a file let through for the age of the one that had its version before.
    world.registry.put(FILE, new);
    let again = ask_file("1.0.0", new);
    assert_eq!(worker.get(&again).status, 502);
    world.registry.put(INDEX, index_of(&[("1.0.0", new, 0)]));
    assert_eq!(worker.get(&again).status, 403);
    assert_eq!((world.registry.asked(FILE), worker.r2.keys("files/").len()), (0, 0));
}

/// Neither may one odd time let the others through, nor keep anyone waiting.
#[test]
fn a_time_that_is_none_changes_nothing_for_the_other_versions() {
    let world = world("hold-odd");
    let odd = |time: &str| index(&[("1.0.0", &world.file)]).replace("}\n", &format!(",\"pubtime\":\"{time}\"}}\n"));
    let marked = index_of(&[("1.0.1", b"one", 0)]);
    // The last one is a time, though a far one.
    let times = [("unknown", 200), ("9999-99-99T00:00:00Z", 200), ("9998-02-31T00:00:00Z", 200), ("9998-02-28T00:00:00Z", 403)];
    for (time, status) in times {
        world.registry.put(INDEX, format!("{}{marked}", odd(time)));
        let worker = world.worker(&[]);
        let got = String::from_utf8(worker.get(ASK_INDEX).body).unwrap();
        assert!(got.lines().last().unwrap().contains("\"yanked\":true"), "{got}");
        assert_eq!(worker.get(&world.ask_file()).status, status, "{time}");
    }
}

/// Without the note of how new its newest version is, nobody knows that there is nothing to mark.
#[test]
fn an_index_without_its_note_is_marked() {
    let world = world("hold-no-note");
    let text = index_of(&[("1.0.0", &world.file, -9), ("1.0.1", b"one", 0)]);
    world.registry.put(INDEX, text.clone());
    let worker = world.worker(&[]);
    let first = worker.get(ASK_INDEX);
    worker.r2.put(KEPT_INDEX, text);
    let again = worker.get(ASK_INDEX);
    assert!(again.header("x-cache") == "hit" && again.body == first.body, "{again:?}");
    assert!(String::from_utf8(again.body).unwrap().contains("\"yanked\":true"));
}

/// `swc_core`'s has 17 MB.
#[test]
fn a_very_large_index_is_marked_too() {
    let world = world("hold-large");
    let worker = world.worker(&[]);
    let many: Vec<_> = (0..95_000).map(|at| (format!("0.{at}.0"), -9)).chain([("1.0.0".to_owned(), 0)]).collect();
    let many: Vec<_> = many.iter().map(|(version, day)| (version.as_str(), &world.file[..], *day)).collect();
    let text = index_of(&many);
    assert!(text.len() > 17_100_000, "{}", text.len());
    world.registry.put(INDEX, text.clone());
    let (start, end) = text.rsplit_once("\"yanked\":false").unwrap();
    for _ in 0..3 {
        let got = worker.get(ASK_INDEX);
        assert!(got.status == 200 && got.body == format!("{start}\"yanked\":true {end}").as_bytes(), "{}", got.status);
    }
}

/// cargo has the index before it asks for a file, and Bazel hasn't.
#[test]
fn a_file_is_held_too_for_who_never_asked_for_the_index() {
    let world = world("hold-file");
    let worker = world.worker(&[]);
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, 0)]));
    assert_eq!(worker.get(&world.ask_file()).status, 403);
    // Without the index nobody knows how new it is.
    let worker = world.worker(&[]);
    world.registry.mood(Mood::Down);
    assert_eq!(worker.get(&world.ask_file()).status, 502);
    assert_eq!(world.registry.asked(FILE), 0);
}

#[test]
fn an_index_past_its_last_day_is_no_answer() {
    let world = world("too-old");
    let worker = world.worker(&[("INDEX_SECONDS", "0"), ("STALE_SECONDS", "0"), ("HOLD_SECONDS", "0")]);
    assert_eq!((worker.get(ASK_INDEX).status, worker.get(&world.ask_file()).status), (200, 200));
    world.registry.mood(Mood::Down);
    let old = worker.get(ASK_INDEX);
    // Nor for Cloudflare's cache, which would otherwise go on with the answer before this one.
    assert_eq!((old.status, old.header("x-keep")), (502, "502 no-store"));
    // A file isn't as old as its index.
    let kept = worker.get(&world.ask_file());
    assert_eq!((kept.status, kept.header("x-cache")), (200, "hit"));
}

#[test]
fn what_cloudflares_cache_sees() {
    let world = world("cache-sees");
    let worker = world.worker(&[]);
    let (file, version) = (world.ask_file(), "/cargo/crates/tiny-crate/tiny-crate-1.0.0%2b1.crate");
    world.registry.put(INDEX, index(&[("1.0.0", &world.file), ("1.0.0+1", &world.file)]));
    for (ask, path, keep) in [
        (file.as_str(), file.as_str(), ("200 public, max-age=31536000", ", immutable")),
        (ASK_INDEX, ASK_INDEX, ("200 public, max-age=", ", stale-while-revalidate=43200, stale-if-error=0")),
        (version, "/cargo/crates/tiny-crate/tiny-crate-1.0.0+1.crate", ("200 public, max-age=300", ", must-revalidate")),
    ] {
        // One entry for each file, whatever a client sends, and never with a token or a condition in it. Even for who says
        // that they have whatever there is.
        let all = [("if-none-match", "*"), ("cookie", "a=b"), ("x-other", "c"), ("cache-control", "no-cache"), ("range", "bytes=0-1")];
        let answer = worker.ask("GET", &format!("{ask}?x=1"), &all);
        assert_eq!((answer.status, answer.header("x-asked")), (304, format!("https://packages{path}?2 range").as_str()));
        // Of an index's seconds one may be gone.
        let (seen, (start, end)) = (answer.header("x-keep"), keep);
        assert!(seen.starts_with(start) && seen.ends_with(end), "{seen}");
    }
}

#[test]
fn an_index_that_isnt_due_asks_nobody() {
    let world = world("not-due");
    let worker = world.worker(&[]);
    assert_eq!(worker.get(ASK_INDEX).header("cache-control"), "private, max-age=3600, must-revalidate");
    let second = worker.get(ASK_INDEX);
    assert_eq!((second.header("x-cache"), world.registry.asked(INDEX)), ("hit", 1));
    // For no longer than it is good, or two caches would keep it for twice the time.
    let left: u32 =
        second.header("cache-control").strip_prefix("private, max-age=").unwrap().trim_end_matches(", must-revalidate").parse().unwrap();
    assert!((3500..=3600).contains(&left), "{left}");
}

/// What is wanted now, and what a new line on the list may be about.
#[test]
fn an_index_that_is_named_or_has_a_held_version_isnt_kept_for_an_hour() {
    let world = world("not-an-hour");
    let of = |settings: &[(&str, &str)], list: &str| {
        let worker = world.worker(settings);
        worker.r2.put("let-through", list);
        [(); 2].map(|()| {
            let answer = worker.get(ASK_INDEX);
            let keep = answer.header("cache-control").strip_prefix("private, max-age=").unwrap();
            let seconds: u32 = keep.trim_end_matches(", must-revalidate").parse().unwrap();
            assert!((200..=300).contains(&seconds), "{list:?}: {seconds}");
            answer.header("x-cache").to_owned()
        })
    };
    assert_eq!(of(&[], "cargo tiny-crate 9.9.9\n"), ["miss", "hit"]);
    assert_eq!(of(&[("HOLD_SECONDS", "0")], ""), ["miss", "hit"]);
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9), ("1.0.1", b"new", -1)]));
    assert_eq!(of(&[], ""), ["miss", "hit"]);
}

#[test]
fn a_version_newer_than_the_kept_index_is_found() {
    let world = world("newer");
    let worker = world.worker(&[]);
    assert_eq!(worker.get(ASK_VERSION).status, 200);
    world.registry.put(INDEX, index(&[("1.0.0", &world.file), ("1.0.1", b"newer")]));
    world.registry.put("/files/tiny-crate/tiny-crate-1.0.1.crate", "newer");
    assert_eq!(worker.get("/cargo/crates/tiny-crate/tiny-crate-1.0.1.crate").body, b"newer");
    assert_eq!(worker.get("/cargo/crates/tiny-crate/tiny-crate-9.0.0.crate").status, 404);
    // While the registry is down, only what is in the index here can be said for sure.
    world.registry.mood(Mood::Down);
    assert_eq!(worker.get("/cargo/crates/tiny-crate/tiny-crate-9.0.0.crate").status, 502);
    assert_eq!(worker.get(ASK_VERSION).body, world.file);
}

#[test]
fn a_version_published_again_is_another_file() {
    let world = world("again");
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(worker.get(ASK_VERSION).header("cache-control"), "private, max-age=0, must-revalidate");
    world.registry.put(INDEX, index(&[("1.0.0", b"again")]));
    world.registry.put(FILE, "again");
    // Who has the old index gets the old file, and who has the new one the new file.
    assert_eq!(worker.get(&world.ask_file()).body, world.file);
    assert_eq!(worker.get(&ask_file("1.0.0", b"again")).body, b"again");
    // For that file the new index was fetched.
    assert_eq!(worker.get(ASK_INDEX).body, index(&[("1.0.0", b"again")]).as_bytes());
    assert_eq!(worker.get(ASK_VERSION).body, b"again");
}

/// By its name. Who has its hash still gets it.
#[test]
fn a_version_that_was_taken_back_is_gone_though_its_file_is_here() {
    for (case, rest) in [("version", Some(index_of(&[("0.9.0", b"another", -9)]))), ("crate", None)] {
        let world = world(&format!("gone-{case}"));
        // An index is good for 2 seconds then, in place of the hour.
        world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
        let worker = world.worker(&[("INDEX_SECONDS", "2"), ("HOLD_SECONDS", "2")]);
        assert_eq!(worker.get(ASK_VERSION).body, world.file);
        match rest {
            Some(rest) => world.registry.put(INDEX, rest),
            None => world.registry.remove(INDEX),
        }
        #[expect(clippy::disallowed_methods, reason = "only time makes an index old")]
        std::thread::sleep(Duration::from_millis(2500));
        let gone = worker.get(ASK_VERSION);
        assert_eq!((gone.status, gone.header("x-keep")), (404, "404 no-store"), "{case}");
        assert_eq!(worker.get(&world.ask_file()).body, world.file);
    }
}

/// An index that is due is checked for who asks next, where what is new in it would be held.
#[test]
fn nobody_waits_for_the_check_of_an_index() {
    let world = world("no-wait");
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "miss");
    let newer = index_of(&[("1.0.0", &world.file, -9), ("1.0.1", b"newer", -8)]);
    world.registry.put(INDEX, newer.clone());
    world.registry.hold(true);
    let start = Instant::now();
    let old = worker.get(ASK_INDEX);
    assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    // Not for long, as the new one is on its way.
    assert_eq!((old.header("x-cache"), old.header("x-keep")), ("old", "200 public, max-age=0, must-revalidate"));
    // Behind the answer, so maybe a moment after it.
    while world.registry.asked(INDEX) < 2 {
        assert!(start.elapsed() < Duration::from_secs(10), "the index isn't checked");
        std::thread::yield_now();
    }
    world.registry.hold(false);
    let before = Instant::now();
    while worker.get(ASK_INDEX).body != newer.as_bytes() {
        assert!(before.elapsed() < Duration::from_secs(10), "the new index never came");
    }
}

/// Unless its crate has a line on the list, or a version in it is held, or none is.
#[test]
fn an_index_is_waited_for_where_what_is_new_is_wanted() {
    for (case, list, days, hold) in
        [("named", "cargo tiny-crate 9.9.9\n", -9, "259200"), ("held", "", -1, "259200"), ("no-hold", "", -9, "0")]
    {
        let world = world(&format!("wait-{case}"));
        world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, days)]));
        let worker = world.worker(&[("INDEX_SECONDS", "0"), ("HOLD_SECONDS", hold)]);
        worker.r2.put("let-through", list);
        assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "miss", "{case}");
        assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "checked", "{case}");
    }
}

/// It isn't kept for as long as a new one, and after a while the new one is waited for.
#[test]
fn an_old_index_is_good_for_a_moment_and_not_for_ever() {
    // Good for 12 seconds and for 12 hours more, and for 1 second and 1 more.
    for (case, hold, seconds, after) in [("moment", "259200", 12_500, ("old", "10")), ("ever", "1", 2_500, ("checked", "1"))] {
        let world = world(&format!("old-{case}"));
        world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
        let worker = world.worker(&[("INDEX_SECONDS", "1"), ("HOLD_SECONDS", hold)]);
        assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "miss", "{case}");
        #[expect(clippy::disallowed_methods, reason = "only time makes an index old")]
        std::thread::sleep(Duration::from_millis(seconds));
        let got = worker.get(ASK_INDEX);
        let keep = got.header("x-keep").strip_prefix("200 public, max-age=").unwrap();
        assert_eq!((got.header("x-cache"), keep.split(',').next().unwrap()), after, "{case}");
    }
}

/// Without its note nobody knows whether a version in it is held.
#[test]
fn an_old_index_without_its_note_is_waited_for() {
    let world = world("old-no-note");
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "miss");
    worker.r2.forget("cargo/index/ti/ny/tiny-crate", "newest");
    assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "miss");
}

/// It is checked behind the answer once it is older than 5 minutes, and before it only after an hour: here 1 second and 12.
#[test]
fn a_file_by_its_name_doesnt_wait_for_the_check_of_the_index() {
    for (case, list) in [("any", "cargo other *\n"), ("named", "cargo tiny-crate 9.9.9\n")] {
        let world = world(&format!("name-no-wait-{case}"));
        world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
        let worker = world.worker(&[("INDEX_SECONDS", "1")]);
        worker.r2.put("let-through", list);
        assert_eq!(worker.get(ASK_VERSION).body, world.file);
        #[expect(clippy::disallowed_methods, reason = "only time makes an index old")]
        std::thread::sleep(Duration::from_millis(1500));
        world.registry.hold(true);
        let start = Instant::now();
        let got = worker.get(ASK_VERSION);
        assert_eq!(got.body, world.file, "{case}");
        assert_eq!(start.elapsed() < Duration::from_secs(4), case == "any", "{case}: {:?}", start.elapsed());
        if case == "any" {
            // With the seconds that the index was here, no more than 12.
            let keep = got.header("x-keep");
            let seconds = keep.strip_prefix("200 public, max-age=").and_then(|keep| keep.strip_suffix(", must-revalidate"));
            assert!(seconds.and_then(|seconds| seconds.parse::<u32>().ok()).is_some_and(|seconds| seconds <= 11), "{keep}");
        }
        while world.registry.asked(INDEX) < 2 {
            assert!(start.elapsed() < Duration::from_secs(20), "{case}: the index isn't checked");
            std::thread::yield_now();
        }
        world.registry.hold(false);
    }
}

/// A question that fails is no reason to have it back: not for who asks for the index, nor by the file's name.
#[test]
fn a_crate_that_was_deleted_stays_gone_when_its_registry_fails() {
    let world = world("deleted-down");
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    let both = || [worker.get(ASK_VERSION).status, worker.get(ASK_INDEX).status];
    assert_eq!(both(), [200, 200]);
    world.registry.remove(INDEX);
    assert_eq!(both(), [404, 404]);
    world.registry.mood(Mood::Down);
    assert_eq!(both(), [502, 502]);
    // And a crate that was never here is asked for no more often than it has to be.
    let before = world.registry.asked_at_all();
    assert_eq!(worker.get("/cargo/crates/other/other-1.0.0.crate").status, 502);
    assert_eq!(world.registry.asked_at_all() - before, 2);
    world.registry.mood(Mood::Well);
    assert_eq!(both(), [404, 404]);
    // One that came into R2 without a note goes too.
    worker.r2.put("cargo/index/ti/ny/tiny-crate", index_of(&[("1.0.0", &world.file, -9)]));
    assert_eq!(both(), [404, 404]);
    assert_eq!(worker.r2.keys("cargo/index/"), [""; 0]);
    // That it was gone may have been a mistake.
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
    assert_eq!(both(), [200, 200]);
}

/// What is looked up in R2, or deleted there, isn't waited for for long.
#[test]
fn a_crate_that_was_never_there_is_a_404_while_r2_hangs() {
    for (case, ask) in [("index", "/cargo/index/ot/he/other"), ("name", "/cargo/crates/other/other-1.0.0.crate")] {
        let world = world(&format!("never-hangs-{case}"));
        let worker = world.worker(&[]);
        // The tokens and the list are known by now, and not due again yet.
        assert_eq!(worker.get(ASK_VERSION).status, 200);
        worker.r2.hold(true);
        let start = Instant::now();
        assert_eq!(worker.get(ask).status, 404, "{case}");
        assert!(start.elapsed() < Duration::from_secs(6), "{case}: {:?}", start.elapsed());
        worker.r2.hold(false);
    }
}

/// Though its index is too old for who asks for that.
#[test]
fn a_file_is_found_by_its_name_soon_while_the_registry_hangs() {
    let world = world("name-hangs");
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
    let worker = world.worker(&[("INDEX_SECONDS", "0"), ("STALE_SECONDS", "0")]);
    assert_eq!(worker.get(ASK_VERSION).status, 200);
    world.registry.hold(true);
    let start = Instant::now();
    assert_eq!(worker.get(ASK_VERSION).body, world.file);
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

/// However old the index here is. But not for longer than usual: it may be gone by the time that the registry is back.
#[test]
fn a_file_is_found_by_its_name_while_the_registry_is_down() {
    let world = world("name-down");
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
    for stale in ["604800", "0"] {
        world.registry.mood(Mood::Well);
        let worker = world.worker(&[("INDEX_SECONDS", "0"), ("STALE_SECONDS", stale)]);
        assert_eq!(worker.get(ASK_VERSION).status, 200);
        world.registry.mood(Mood::Down);
        let kept = worker.get(ASK_VERSION);
        assert_eq!((&kept.body, kept.header("x-keep")), (&world.file, "200 public, max-age=300, must-revalidate"), "{stale}");
    }
}

#[test]
fn a_version_published_again_before_it_was_fetched_is_found_by_its_name() {
    let world = world("again-unfetched");
    world.registry.put(INDEX, index_of(&[("1.0.0", &world.file, -9)]));
    let worker = world.worker(&[]);
    assert_eq!(worker.get(ASK_INDEX).status, 200);
    world.registry.put(FILE, "again");
    // The registry's own index doesn't have it yet.
    assert_eq!(worker.get(ASK_VERSION).status, 502);
    world.registry.put(INDEX, index(&[("1.0.0", b"again")]));
    let again = worker.get(ASK_VERSION);
    assert_eq!(again.body, b"again");
    // Of the old one it was known how long it does, and not of this one.
    assert_eq!(again.header("x-keep"), "200 public, max-age=300, must-revalidate");
}

#[test]
fn conditions_parts_and_methods() {
    let world = world("parts");
    let worker = world.worker(&[]);
    let file = &world.ask_file();
    let whole = worker.get(file);
    assert_eq!(whole.header("cache-control"), "private, max-age=31536000, immutable");
    let length = world.file.len().to_string();
    assert_eq!((whole.header("content-length"), &whole.body), (length.as_str(), &world.file));
    for ask in [file, ASK_INDEX] {
        let etag = worker.get(ask).header("etag").to_owned();
        assert!(etag.starts_with('"') && etag.len() > 2, "{etag}");
        let same = worker.ask("GET", ask, &[("if-none-match", &etag)]);
        assert_eq!((same.status, same.body.len(), same.header("etag")), (304, 0, etag.as_str()));
        assert_eq!(worker.ask("GET", ask, &[("if-none-match", "\"old\"")]).status, 200);
    }
    // Cloudflare's cache cuts the part out. Without it the whole file is what is allowed.
    let part = worker.ask("GET", file, &[("range", "bytes=10-19")]);
    assert_eq!((part.status, &part.body), (200, &world.file));
    let head = worker.ask("HEAD", file, &[]);
    assert_eq!((head.status, head.body.len(), head.header("content-length")), (200, 0, length.as_str()));
    // A query would be another entry in the cache.
    assert_eq!(worker.get(&format!("{file}?x=1")).body, world.file);
    let put = worker.ask("PUT", file, &[]);
    assert_eq!((put.status, put.header("allow")), (405, "GET, HEAD"));
}

#[test]
fn what_is_lost_from_r2_is_fetched_again() {
    let world = world("lost");
    let worker = world.worker(&[]);
    let file = &world.ask_file();
    for ask in [file, ASK_VERSION, ASK_INDEX] {
        assert_eq!((worker.get(ASK_INDEX).status, worker.get(file).status), (200, 200));
        worker.r2.take(&format!("files/{}", sha256(&world.file)));
        worker.r2.take(KEPT_INDEX);
        let answer = worker.get(ask);
        assert_eq!((answer.status, answer.header("x-cache")), (200, "miss"), "{ask}");
    }
}

#[test]
fn without_r2_the_answer_is_an_error_and_never_not_found() {
    let world = world("r2-down");
    let worker = world.worker(&[]);
    let (file, version) = (world.ask_file(), "/cargo/crates/tiny-crate/tiny-crate-9.0.0.crate");
    // The list of tokens is known by now.
    assert_eq!(worker.get(ASK_INDEX).status, 200);
    worker.r2.down(true);
    for ask in [&file, ASK_INDEX, ASK_VERSION, version] {
        let answer = worker.get(ask);
        assert!((500..=502).contains(&answer.status) && answer.header("cache-control") == "no-store", "{ask}: {answer:?}");
    }
    // Here the registry itself says so.
    assert_eq!(worker.get("/cargo/index/ot/he/other").status, 404);
    worker.r2.down(false);
    assert_eq!(worker.get(&file).body, world.file);
}

#[test]
fn a_page_that_is_no_index_is_not_kept() {
    let world = world("page");
    let worker = world.worker(&[]);
    world.registry.put(INDEX, "<html>Back soon</html>");
    assert_eq!(worker.get(ASK_INDEX).status, 502);
    assert_eq!(worker.r2.keys(""), ["tokens"]);
}

#[test]
fn a_registry_that_sends_on_isnt_followed() {
    let world = world("sent-on");
    let worker = world.worker(&[]);
    world.registry.put("/files/elsewhere", world.file.clone());
    world.registry.put_with(FILE, "", &format!("location: {}/files/elsewhere\r\n", world.registry.url));
    assert_eq!(worker.get(&world.ask_file()).status, 502);
    assert_eq!(world.registry.asked("/files/elsewhere"), 0);
}

#[test]
fn a_registry_that_hangs_is_not_waited_for_when_there_is_a_copy() {
    let world = world("hangs");
    let worker = world.worker(&[("INDEX_SECONDS", "0"), ("HOLD_SECONDS", "0")]);
    assert_eq!(worker.get(ASK_INDEX).status, 200);
    world.registry.hold(true);
    let start = Instant::now();
    for _ in 0..3 {
        assert_eq!(worker.get(ASK_INDEX).header("x-cache"), "stale");
    }
    // cargo gives up after 30 s. The second and third don't ask.
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
    assert_eq!(world.registry.asked(INDEX), 2);
    // The fetch nobody waited for goes on, so a slow registry still brings the news.
    let newer = index(&[("1.0.0", &world.file), ("1.0.1", b"newer")]);
    world.registry.put(INDEX, newer.clone());
    world.registry.hold(false);
    let before = Instant::now();
    while worker.get(ASK_INDEX).body != newer.as_bytes() {
        assert!(before.elapsed() < Duration::from_secs(10), "the new index never came");
    }
}

#[test]
fn a_registry_that_doesnt_begin_its_answer_is_asked_again() {
    let world = world("no-answer");
    let worker = world.worker(&[]);
    assert_eq!(worker.get(ASK_INDEX).status, 200);
    world.registry.hold(true);
    let start = Instant::now();
    let begun = worker.begin("GET", &world.ask_file(), &[]);
    while world.registry.asked(FILE) < 2 {
        // cargo gives up after 30 s.
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::park_timeout(Duration::from_millis(50));
    }
    world.registry.hold(false);
    assert_eq!(begun.end().body, world.file);
}

/// Once, one that got no answer held up all who asked for the same file after it.
#[test]
fn a_question_to_r2_that_gets_no_answer_holds_up_nobody_for_long() {
    let world = world("r2-lost");
    let worker = world.worker(&[("INDEX_SECONDS", "0")]);
    for _ in 0..2 {
        for ask in [ASK_INDEX, &world.ask_file()] {
            if worker.r2.keys("files/").is_empty() || ask == ASK_INDEX {
                worker.r2.lose_a_head();
                let start = Instant::now();
                assert_eq!((worker.get(ask).status, worker.r2.lost_it()), (200, true), "{ask}");
                assert!(start.elapsed() < Duration::from_secs(10), "{ask}: {:?}", start.elapsed());
            }
        }
    }
}

#[test]
fn paths_that_name_no_crate_ask_nobody() {
    let world = world("paths");
    let worker = world.worker(&[]);
    let sum = sha256(b"");
    for path in [
        "/",
        "/tokens",
        "/cargo/tokens",
        "/cargo/index/ti/ny/../../../../tokens",
        "/cargo/index/xx/yy/tiny-crate",
        "/cargo/index/Ti/ny/Tiny-crate",
        "/cargo/crates/tiny-crate/other-1.0.0.crate",
        "/cargo/crates/tiny-crate/tiny-crate-1.0.0%2f..%2fx.crate",
        "/cargo/crates/..%2f..%2fx/x-1.crate",
        "/cargo/files/tiny-crate/1.0.0/tokens",
        &format!("/cargo/files/tiny-crate/..%2f1/{sum}"),
    ] {
        assert_eq!(worker.get(path).status, 404, "{path}");
    }
    assert_eq!(world.registry.asked_at_all(), 0);
}
