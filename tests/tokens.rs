//! Tokens: given out and withdrawn on the command line, and asked for by the Worker.

#[expect(dead_code, reason = "some of it is for the formats' tests")]
mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use support::scratch;
use support::worker::{Worker, add, token};
use support::world::{ASK_INDEX, World, sha256, world};

const CONFIG: &str = "/cargo/index/config.json";

fn status(worker: &Worker, path: &str, token: &str) -> u16 {
    worker.muztazh.get(path, &[("authorization", token)]).status
}

/// Puts the file of tokens where the Worker reads it.
fn publish(world: &World, worker: &Worker) {
    worker.r2.put("tokens", std::fs::read(world.dir.join("tokens")).unwrap());
}

#[test]
fn without_a_good_token_nothing_is_said_and_no_registry_is_asked() {
    let world = world("tokens-nobody");
    let worker = world.worker(&[]);
    assert_eq!(worker.muztazh.get("/healthz", &[]).body, b"ok\n");
    let file = world.ask_file();
    for path in [CONFIG, ASK_INDEX, &file, "/", "/tokens"] {
        for headers in [vec![], vec![("authorization", "Bearer mzt_wrong")], vec![("authorization", "x y z")], vec![("authorization", "")]]
        {
            let answer = worker.muztazh.get(path, &headers);
            assert_eq!((answer.status, answer.header("cache-control")), (401, "no-store"), "{path} {headers:?}");
            assert_ne!(answer.header("www-authenticate"), "");
        }
        // The hash, which is in the list, is no token.
        assert_eq!(status(&worker, path, &sha256(worker.token.as_bytes())), 401);
    }
    assert_eq!((world.registry.asked_at_all(), worker.r2.keys("")), (0, vec!["tokens".to_owned()]));
    // As cargo sends it, and as others do.
    assert_eq!(status(&worker, &file, &worker.token), 200);
    assert_eq!(status(&worker, &file, &format!("Bearer {}", worker.token)), 200);
}

#[test]
fn a_token_is_given_out_and_withdrawn_within_10_seconds() {
    let world = world("tokens-live");
    let worker = world.worker(&[]);
    assert_eq!(status(&worker, CONFIG, &worker.token), 200);
    let tokens = world.dir.join("tokens");
    let laptop = add(&tokens, "a-laptop");
    assert!(laptop.starts_with("mzt_") && laptop.len() == 68);
    let text = std::fs::read_to_string(&tokens).unwrap();
    assert!(text.contains("a-laptop ") && !text.contains(&laptop) && !text.contains(&laptop[4..]));
    assert!(token(&tokens, &["remove", "ci"]).status.success());
    publish(&world, &worker);
    let start = Instant::now();
    while status(&worker, CONFIG, &laptop) != 200 || status(&worker, CONFIG, &worker.token) != 401 {
        assert!(start.elapsed() < Duration::from_secs(11));
        std::thread::park_timeout(Duration::from_millis(50));
    }
    // The last one too.
    assert!(token(&tokens, &["remove", "a-laptop"]).status.success());
    publish(&world, &worker);
    let start = Instant::now();
    while status(&worker, CONFIG, &laptop) != 401 {
        assert!(start.elapsed() < Duration::from_secs(11));
        std::thread::park_timeout(Duration::from_millis(50));
    }
}

/// After a quiet time, which is when a Worker has an old list and many requests come at once.
#[test]
fn after_10_seconds_no_request_finds_an_old_list_of_tokens() {
    let world = world("tokens-quiet");
    let worker = world.worker(&[]);
    assert_eq!(status(&worker, CONFIG, &worker.token), 200);
    let tokens = world.dir.join("tokens");
    assert!(token(&tokens, &["remove", "ci"]).status.success());
    let other = add(&tokens, "other");
    publish(&world, &worker);
    #[expect(clippy::disallowed_methods, reason = "the 10 seconds are what is promised, and asking meanwhile would end the quiet")]
    std::thread::sleep(Duration::from_secs(10));
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| assert_eq!(status(&worker, CONFIG, &other), 200));
            scope.spawn(|| assert_eq!(status(&worker, CONFIG, &worker.token), 401));
        }
    });
}

#[test]
fn without_a_list_nobody_gets_a_wrong_answer() {
    let world = world("tokens-no-list");
    let known = world.worker(&[]);
    assert_eq!(status(&known, CONFIG, &known.token), 200);
    // Longer ago than a list is used without asking.
    #[expect(clippy::disallowed_methods, reason = "only time makes a list old")]
    std::thread::sleep(Duration::from_secs(5));
    for trouble in ["down", "gone", "broken"] {
        let new = World { dir: world.dir.join(trouble), registry: world.registry.clone(), file: world.file.clone() }.worker(&[]);
        for worker in [&known, &new] {
            match trouble {
                "down" => worker.r2.down(true),
                "gone" => {
                    worker.r2.down(false);
                    worker.r2.take("tokens");
                }
                _ => worker.r2.put("tokens", "oops"),
            }
        }
        // One that had a list goes on with it. One that never had any can't tell a good token from a wrong one.
        assert_eq!((status(&known, CONFIG, &known.token), status(&known, CONFIG, "mzt_wrong")), (200, 401), "{trouble}");
        let answer = new.muztazh.get(CONFIG, &[("authorization", &new.token)]);
        assert_eq!((answer.status, answer.header("cache-control")), (503, "no-store"), "{trouble}");
    }
}

#[test]
fn r2_that_hangs_holds_up_nobody_who_has_a_list() {
    let world = world("tokens-hang");
    let worker = world.worker(&[]);
    assert_eq!(status(&worker, CONFIG, &worker.token), 200);
    #[expect(clippy::disallowed_methods, reason = "only time makes a list old")]
    std::thread::sleep(Duration::from_secs(5));
    worker.r2.hold(true);
    let start = Instant::now();
    for _ in 0..5 {
        assert_eq!(status(&worker, CONFIG, &worker.token), 200);
    }
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

#[test]
fn a_token_whose_last_day_is_over_says_so() {
    let world = world("tokens-ended");
    let worker = world.worker(&[]);
    let tokens = world.dir.join("tokens");
    let text = std::fs::read_to_string(&tokens).unwrap();
    let (rest, _day) = text.trim_end().rsplit_once(' ').unwrap();
    std::fs::write(&tokens, format!("{rest} 2020-02-29\n")).unwrap();
    let listed = token(&tokens, &["list"]);
    assert_eq!(String::from_utf8_lossy(&listed.stdout), "ci 2020-02-29 ended\n");
    publish(&world, &worker);
    let answer = worker.get(CONFIG);
    assert_eq!((answer.status, answer.body.as_slice()), (401, b"the token of ci was good until 2020-02-29\n".as_slice()));
}

#[test]
fn one_name_has_one_token() {
    let file = scratch("tokens-names").join("tokens");
    add(&file, "ci");
    for (args, why) in [
        (vec!["add", "ci"], "has a token already"),
        (vec!["add", "two words"], "is no name"),
        (vec!["add", "Issuer/mek"], "is `issuer/NAME`"),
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

#[test]
fn each_request_of_a_client_is_a_line_of_the_metrics() {
    let world = world("metrics");
    let worker = world.worker(&[("SHOW_METRICS", "yes")]);
    let file = world.ask_file();
    // The numbers are the milliseconds until the answer and its length.
    let line = |method: &str, path: &str, headers: &[(&str, &str)]| {
        let answer = worker.ask(method, path, headers);
        let points: Vec<serde_json::Value> = serde_json::from_str(answer.header("x-metrics")).unwrap();
        let [point] = &points[..] else { panic!("{points:?}") };
        assert_eq!(point["indexes"], serde_json::json!(["ci"]));
        let time = point["doubles"][0].as_f64().unwrap();
        assert!((0.0..10_000.0).contains(&time), "{time}");
        let about: Vec<_> = point["blobs"].as_array().unwrap().iter().map(|text| text.as_str().unwrap()).collect();
        format!("{} {}", about.join(" "), point["doubles"][1])
    };
    let size = world.file.len();
    assert_eq!(line("GET", &file, &[]), format!("ci GET crates 200 miss {size}"));
    assert_eq!(line("HEAD", &file, &[]), "ci HEAD crates 200 hit 0");
    let etag = worker.get(&file).header("etag").to_owned();
    assert_eq!(line("GET", &file, &[("if-none-match", &etag)]), "ci GET crates 304 hit 0");
    assert!(line("GET", CONFIG, &[]).starts_with("ci GET - 200 - "));
    assert!(line("GET", "/nothing", &[]).starts_with("ci GET - 404 - "));
    world.registry.mood(support::Mood::Down);
    assert!(line("GET", "/maven/central/a/b/1/b-1.jar", &[]).starts_with("ci GET central 502 - "));
    for (repo, path) in [("google", "/maven/google/a/b/1/b-1.jar"), ("gradle-plugins", "/maven/gradle-plugins/a/b/1/b-1.jar")] {
        assert!(line("GET", path, &[]).starts_with(&format!("ci GET {repo} 502 - ")));
    }
    // Who has no token can't fill them.
    let nobody = worker.muztazh.get(&file, &[]);
    assert_eq!((nobody.status, nobody.header("x-metrics")), (401, "[]"));
    // Nor does a client wait for them, or get less.
    let broken = world.worker(&[("SHOW_METRICS", "broken")]);
    assert_eq!(broken.get(&file).status, 502);
    world.registry.mood(support::Mood::Well);
    assert_eq!(broken.get(&file).body, world.file);
}

/// The time is all that the client waited, for the list of tokens too.
#[test]
fn the_metrics_have_the_time_a_client_waited() {
    let world = world("metrics-time");
    let worker = world.worker(&[("SHOW_METRICS", "yes")]);
    // The second is a little less, because the request takes a moment to get there.
    let (wait, least) = (Duration::from_millis(700), Duration::from_millis(500));
    let time = |path: &str, hold: &dyn Fn(bool)| {
        hold(true);
        let (start, begun) = (Instant::now(), worker.begin("GET", path, &[]));
        #[expect(clippy::disallowed_methods, reason = "the time itself is what is tested")]
        std::thread::sleep(wait);
        hold(false);
        let answer = begun.end();
        let points: serde_json::Value = serde_json::from_str(answer.header("x-metrics")).unwrap();
        let time = Duration::from_secs_f64(points[0]["doubles"][0].as_f64().unwrap() / 1000.0);
        // The Worker's clock has whole milliseconds, so its time may be one too long.
        assert!(answer.status == 200 && time <= start.elapsed() + Duration::from_millis(1), "{} {time:?}", answer.status);
        time
    };
    assert!(time(CONFIG, &|held| worker.r2.hold(held)) > least);
    assert!(time(&world.ask_file(), &|held| world.registry.hold(held)) > least);
}

/// Analytics Engine takes an index of 96 bytes at most, and a name may have 100.
#[test]
fn a_long_name_is_counted_too() {
    let world = world("metrics-long");
    let worker = world.worker(&[("SHOW_METRICS", "yes")]);
    let name = "a".repeat(100);
    let token = add(&world.dir.join("tokens"), &name);
    publish(&world, &worker);
    let start = Instant::now();
    let points = loop {
        let answer = worker.muztazh.get(CONFIG, &[("authorization", &token)]);
        if answer.status == 200 {
            break answer.header("x-metrics").to_owned();
        }
        assert!(start.elapsed() < Duration::from_secs(11));
    };
    let points: serde_json::Value = serde_json::from_str(&points).unwrap();
    assert_eq!((&points[0]["indexes"][0], &points[0]["blobs"][0]), (&name[..96].into(), &name.into()));
}

/// Bucket and wrangler in one: a script that keeps the object as a file, and does what `trick` says before its `call`th call.
struct Bucket(std::path::PathBuf);

impl Bucket {
    fn new(name: &str, call: usize, trick: &str) -> Bucket {
        let dir = scratch(name);
        std::fs::write(dir.join("object"), "github 7 tea/pot\n").unwrap();
        let (object, calls) = (dir.join("object"), dir.join("calls"));
        let script = format!(
            "#!/bin/sh\nobject='{}' calls='{}'\necho \"$*\" >> \"$calls\"\n\
             [ \"$1 $2 $4 $5 $6\" = 'r2 object muztazh/tokens --remote --file' ] || exit 9\n\
             if [ \"$(wc -l < \"$calls\")\" -eq {call} ]; then {trick}; fi\n\
             case $3 in get) cat \"$object\" > \"$7\" ;; put) cat \"$7\" > \"$object\" ;; *) exit 9 ;; esac\n",
            object.display(),
            calls.display()
        );
        let wrangler = dir.join("wrangler");
        std::fs::write(&wrangler, script).unwrap();
        std::fs::set_permissions(&wrangler, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        Bucket(dir)
    }

    /// Whether it succeeded, and all that it said.
    fn token(&self, args: &[&str]) -> (bool, String) {
        let path = format!("{}:{}", self.0.display(), std::env::var("PATH").unwrap());
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_muztazh"));
        let temporary = self.0.join("temporary");
        std::fs::create_dir_all(&temporary).unwrap();
        let out = command.arg("token").args(args).env("PATH", path).env("TMPDIR", &temporary).output().unwrap();
        assert_eq!(std::fs::read_dir(temporary).unwrap().count(), 0, "a list is left behind");
        (out.status.success(), String::from_utf8([out.stdout, out.stderr].concat()).unwrap())
    }

    fn object(&self) -> String {
        std::fs::read_to_string(self.0.join("object")).unwrap()
    }
}

const ADD: [&str; 4] = ["add", "issuer/tea", "--bucket", "muztazh"];

#[test]
fn the_list_is_changed_in_the_bucket_and_a_program_takes_the_token() {
    let bucket = Bucket::new("tokens-bucket", 0, ":");
    let got = bucket.0.join("got");
    let take = format!("cat > '{}'", got.display());
    let (done, said) = bucket.token(&[&ADD[..], &["--as", "SECRET", "--", "sh", "-c", &take]].concat());
    assert!(done && said.contains("was given issuer/tea's token as SECRET, and succeeded. It is good until 20"), "{said}");
    let got = std::fs::read_to_string(got).unwrap();
    let token = got.strip_prefix("SECRET=").unwrap().strip_suffix('\n').unwrap();
    assert!(token.starts_with("mzt_") && !said.contains(token) && !bucket.object().contains(token), "{said}");
    assert!(bucket.object().starts_with(&format!("github 7 tea/pot\nissuer/tea {} 20", sha256(token.as_bytes()))), "{}", bucket.object());
    assert!(bucket.token(&["list", "--bucket", "muztazh"]).1.starts_with("issuer/tea 20"));
    // Without a program it is printed, as with a file.
    let (done, said) = bucket.token(&["add", "ci", "--bucket", "muztazh"]);
    assert!(done && said.starts_with("mzt_"), "{said}");
    for name in ["ci", "issuer/tea"] {
        assert!(bucket.token(&["remove", name, "--bucket", "muztazh"]).0);
    }
    assert_eq!(bucket.object(), "github 7 tea/pot\n");
}

#[test]
fn a_token_that_no_program_took_is_withdrawn() {
    for (name, command) in [("fails", &["false"][..]), ("missing", &["/nowhere/fly"])] {
        let bucket = Bucket::new(&format!("tokens-program-{name}"), 0, ":");
        let (done, said) = bucket.token(&[&ADD[..], &["--as", "SECRET", "--"], command].concat());
        assert!(!done && said.contains("issuer/tea's token is withdrawn") && !said.contains("mzt_"), "{said}");
        assert_eq!(bucket.object(), "github 7 tea/pot\n");
    }
}

#[test]
fn a_token_that_cant_be_withdrawn_is_said_to_be_good() {
    // get, get, put, get, then the program, and the first get of the withdrawal.
    let bucket = Bucket::new("tokens-program-stuck", 5, "echo down >&2; exit 1");
    let (done, said) = bucket.token(&[&ADD[..], &["--as", "SECRET", "--", "false"]].concat());
    assert!(!done && said.contains("STILL GOOD") && !said.contains("mzt_"), "{said}");
    assert!(said.ends_with("Withdraw it: muztazh token remove issuer/tea --bucket muztazh\n"), "{said}");
    assert!(bucket.object().contains("issuer/tea "));
}

/// Somebody stops the command while the program runs: what to do then was said before.
#[test]
fn what_to_do_if_it_is_stopped_is_said_before_the_program_runs() {
    let bucket = Bucket::new("tokens-program-stopped", 0, ":");
    let (done, said) = bucket.token(&[&ADD[..], &["--as", "SECRET", "--", "sh", "-c", "echo RUNS >&2; kill -9 $PPID"]].concat());
    let hint = said.find("If you stop this: muztazh token remove issuer/tea --bucket muztazh").expect(&said);
    assert!(!done && hint < said.rfind("RUNS").unwrap(), "{said}");
    assert!(bucket.object().contains("issuer/tea "));
}

#[test]
fn a_wrong_name_of_a_variable_or_an_empty_list_changes_nothing() {
    for name in ["", "A=B", "A B", "A\nB", "1A", "Ä"] {
        let bucket = Bucket::new("tokens-variable", 0, ":");
        let (done, said) = bucket.token(&[&ADD[..], &["--as", name, "--", "true"]].concat());
        assert!(!done && !bucket.0.join("calls").exists(), "{name:?}: {said}");
    }
    let bucket = Bucket::new("tokens-empty", 1, ": > \"$object\"");
    let (done, said) = bucket.token(&ADD);
    assert!(!done && said.contains("muztazh/tokens is empty") && bucket.object().is_empty(), "{said}");
    let bucket = Bucket::new("tokens-broken", 1, "echo broken > \"$object\"");
    let (done, said) = bucket.token(&["list", "--bucket", "muztazh"]);
    assert!(!done && said.contains("muztazh/tokens") && !said.contains("temporary"), "{said}");
}

#[test]
fn most_changes_of_somebody_elses_are_noticed() {
    // get, get again, put, get again.
    let other = "echo 'github 8 cups/*' >> \"$object\"";
    let bucket = Bucket::new("tokens-race-before", 2, other);
    let (done, said) = bucket.token(&ADD);
    assert!(!done && said.contains("nothing is changed here, so run this again") && !said.contains("token remove"), "{said}");
    assert_eq!(bucket.object(), "github 7 tea/pot\ngithub 8 cups/*\n");
    let bucket = Bucket::new("tokens-race-after", 4, other);
    let (done, said) = bucket.token(&ADD);
    assert!(!done && said.contains("changed the list at the same moment") && said.contains("muztazh token remove issuer/tea"), "{said}");
    // wrangler is down, at first and when the new list is put.
    for (call, why) in [(1, "r2 object get"), (3, "maybe it is changed all the same")] {
        let bucket = Bucket::new(&format!("tokens-down-{call}"), call, "echo down >&2; exit 1");
        let (done, said) = bucket.token(&ADD);
        assert!(!done && said.contains(why) && said.contains("down") && !said.contains("mzt_"), "{said}");
        assert_eq!(said.contains("token remove"), call == 3, "{said}");
        assert_eq!(bucket.object(), "github 7 tea/pot\n");
    }
}

/// The name's token is in use: nothing may say to withdraw it.
#[test]
fn a_name_that_has_a_token_keeps_it() {
    let bucket = Bucket::new("tokens-again", 0, ":");
    assert!(bucket.token(&ADD).0);
    let was = bucket.object();
    for more in [&[][..], &["--as", "SECRET", "--", "cat"]] {
        let (done, said) = bucket.token(&[&ADD[..], more].concat());
        assert!(!done && said.contains("has a token already") && !said.contains("token remove"), "{said}");
    }
    assert_eq!(bucket.object(), was);
}

#[test]
fn a_list_is_in_one_place() {
    let bucket = Bucket::new("tokens-one-place", 0, ":");
    for args in [
        &["list"][..],
        &["list", "--bucket", "muztazh", "--tokens", "x"],
        &["add", "x", "--bucket", "muztazh", "--as", "SECRET"],
        &["add", "x", "--bucket", "muztazh", "--", "cat"],
        &["add", "x", "--tokens", "x", "--as", "SECRET", "--", "cat"],
    ] {
        assert!(!bucket.token(args).0, "{args:?}");
    }
    assert!(!bucket.0.join("calls").exists());
}
