//! `muztazh setup` against muztazh in Cloudflare's runtime, and with the real cargo after it.

#[expect(dead_code, reason = "some of it is for the formats' tests")]
mod support;

use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use support::Registry;
use support::worker::{Worker, setup};
use support::world::{INDEX, cargo, passed, world};

/// Its own port, with nobody there: a server that has just ended had it.
fn nobody() -> String {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", taken.local_addr().unwrap())
}

fn url(worker: &Worker) -> String {
    format!("http://{}", worker.muztazh.address)
}

fn said(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

fn config(home: &Path) -> String {
    std::fs::read_to_string(home.join("config.toml")).unwrap_or_default()
}

#[test]
fn cargo_builds_through_it_after_setup_and_nothing_else_of_its_configuration_changes() {
    let world = world("setup-cargo");
    let worker = world.worker(&[]);
    let (home, app) = world.project("app", &worker.muztazh);
    let own = "[build]\njobs = 2";
    std::fs::write(home.join("config.toml"), own).unwrap();
    // Twice, as on each start of a machine that is kept.
    for _ in 0..2 {
        let out = setup("cargo", &home, &format!("{}/", url(&worker)), &worker.token);
        passed(&out);
        assert!(said(&out).starts_with(&format!("cargo uses {} now", url(&worker))), "{}", said(&out));
    }
    let text = config(&home);
    assert!(text.starts_with(own) && text.matches("[source.crates-io]").count() == 1, "{text}");
    assert!(!text.contains(&worker.token), "a token isn't written into a file");
    passed(&cargo(&home, &app).env("MUZTAZH_TOKEN", &worker.token).args(["run", "--quiet"]).output().unwrap());
    assert_eq!(world.registry.asked(INDEX), 1);
    // In an outage the same command puts cargo back, and that isn't a failure.
    let out = setup("cargo", &home, &nobody(), &worker.token);
    passed(&out);
    assert!(said(&out).contains("cargo uses the public registries (changed "), "{}", said(&out));
    assert_eq!(config(&home), format!("{own}\n"));
}

#[test]
fn a_client_isnt_sent_to_what_doesnt_answer_as_muztazh_does() {
    let world = world("setup-down");
    let worker = world.worker(&[]);
    let home = world.dir.join("home");
    // A network that wants a login first.
    let portal = Registry::start();
    portal.put("/healthz", "<html>Log in</html>");
    // Muztazh, but without its list of tokens.
    let blind = Registry::start();
    blind.put("/healthz", "ok\n");
    for client in ["bazel", "cargo", "gradle"] {
        for (url, token) in [(&nobody(), "mzt_x"), (&portal.url, "mzt_x"), (&blind.url, "mzt_x"), (&url(&worker), "")] {
            let out = setup(client, &home, url, token);
            passed(&out);
            assert!(said(&out).contains(" uses the public registries: "), "{}", said(&out));
            // A person without a token isn't left to think that it is done.
            assert_eq!(said(&out).contains(" isn't set up. Set MUZTAZH_URL and MUZTAZH_TOKEN"), token.is_empty(), "{}", said(&out));
        }
        assert!(!home.exists(), "nothing was set up before, so nothing is written");
    }
    // Each is tried once more, before muztazh counts as down.
    assert_eq!((portal.asked("/healthz"), blind.asked("/healthz")), (6, 3));
    assert_eq!(blind.asked("/cargo/index/config.json"), 6);
    passed(&setup("gradle", &home, &url(&worker), &worker.token));
    assert!(home.join("init.d/muztazh.init.gradle").exists());
    passed(&setup("gradle", &home, &nobody(), &worker.token));
    assert!(!home.join("init.d/muztazh.init.gradle").exists());
}

/// A stranger's pull request gets neither of the two.
#[test]
fn without_a_token_a_client_is_put_back_whatever_the_address() {
    let world = world("setup-stranger");
    let worker = world.worker(&[]);
    for (client, file) in [("cargo", "config.toml"), ("gradle", "init.d/muztazh.init.gradle")] {
        let home = world.dir.join(client);
        for address in ["", "not an address"] {
            passed(&setup(client, &home, &url(&worker), &worker.token));
            assert_ne!(std::fs::read_to_string(home.join(file)).unwrap(), "");
            let out = setup(client, &home, address, "");
            passed(&out);
            assert!(said(&out).contains("no token in MUZTAZH_TOKEN"), "{}", said(&out));
            assert_eq!(std::fs::read_to_string(home.join(file)).unwrap_or_default(), "");
        }
    }
}

/// Each server is one that takes the place of muztazh, or of a part of it.
#[test]
fn the_token_goes_nowhere_else_and_nothing_waits_for_long() {
    let world = world("setup-elsewhere");
    let home = world.dir.join("home");
    let elsewhere = Registry::start();
    elsewhere.put("/healthz", "ok\n");
    elsewhere.put("/cargo/index/config.json", "{}");
    let to = |path: &str| format!("location: {}{path}\r\n", elsewhere.url);
    let (moved, half, login) = (Registry::start(), Registry::start(), Registry::start());
    moved.put_with("/healthz", "", &to("/healthz"));
    for server in [&half, &login] {
        server.put("/healthz", "ok\n");
    }
    half.put_with("/cargo/index/config.json", "", &to("/cargo/index/config.json"));
    login.put("/cargo/index/config.json", "<html>Log in</html>");
    let hangs = Registry::start();
    hangs.hold(true);
    for server in [&moved, &half, &login, &hangs] {
        let start = Instant::now();
        let out = setup("cargo", &home, &server.url, "mzt_x");
        passed(&out);
        assert!(said(&out).contains("uses the public registries: ") && !said(&out).contains("mzt_x"), "{}", said(&out));
        assert!(start.elapsed() < Duration::from_secs(15), "{:?}", start.elapsed());
    }
    hangs.hold(false);
    assert_eq!(elsewhere.asked_at_all(), 0);
}

/// Nobody reads a line on the standard error of a job that passes.
#[test]
fn github_shows_that_a_job_does_without_it() {
    let world = world("setup-github");
    let worker = world.worker(&[]);
    // It is there, but can't read its list.
    worker.r2.down(true);
    let run = |token: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_muztazh"));
        command.args(["setup", "cargo"]).env("CARGO_HOME", world.dir.join("cargo"));
        command
            .env("MUZTAZH_URL", url(&worker))
            .env("MUZTAZH_TOKEN", token)
            .env("GITHUB_ACTIONS", "true")
            .env_remove("ACTIONS_ID_TOKEN_REQUEST_URL")
            .output()
            .unwrap()
    };
    let out = String::from_utf8(run("mzt_x").stdout).unwrap();
    assert!(out.starts_with("::warning::cargo uses the public registries") && out.trim_end().ends_with("can't check tokens now"), "{out}");
    // For a stranger's pull request it is as it should be.
    assert_eq!(run("").stdout, b"");
}

#[test]
fn a_client_is_set_up_where_it_reads() {
    use std::os::unix::fs::PermissionsExt as _;
    let world = world("setup-homes");
    let worker = world.worker(&[]);
    // A proxy in the environment isn't asked for what is on this machine.
    let proxy = Registry::start();
    let run = |client: &str, homes: &[(&str, &Path)]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_muztazh"));
        command.args(["setup", client]).env_remove("CARGO_HOME").env_remove("GRADLE_USER_HOME").env("HOME", world.dir.join("nobody"));
        for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
            command.env(name, &proxy.url);
        }
        command.env("MUZTAZH_URL", url(&worker)).env("MUZTAZH_TOKEN", &worker.token).envs(homes.iter().copied());
        passed(&command.output().unwrap());
    };
    let (user, own) = (world.dir.join("user"), world.dir.join("own"));
    std::fs::create_dir_all(&user).unwrap();
    for (client, variable, by_default, file) in
        [("cargo", "CARGO_HOME", ".cargo", "config.toml"), ("gradle", "GRADLE_USER_HOME", ".gradle", "init.d/muztazh.init.gradle")]
    {
        run(client, &[("HOME", &user), (variable, Path::new(""))]);
        assert!(user.join(by_default).join(file).exists(), "{client}");
        run(client, &[("HOME", &user), (variable, &own)]);
        assert!(own.join(file).exists(), "{client}");
    }
    assert_eq!(proxy.asked_at_all(), 0);
    // Another user may read them, as those that a system's administrator sets up.
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    std::fs::write(own.join("other"), "").unwrap();
    for file in ["config.toml", "init.d/muztazh.init.gradle"] {
        assert_eq!(mode(&own.join(file)), mode(&own.join("other")), "{file}");
    }
    // cargo still reads the old name, and that one alone if both are there.
    let old = world.dir.join("old");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("config"), "[build]\n").unwrap();
    run("cargo", &[("CARGO_HOME", &old)]);
    assert!(std::fs::read_to_string(old.join("config")).unwrap().contains("[source.crates-io]") && !old.join("config.toml").exists());
    // One that came later doesn't hide what is to be taken out.
    std::fs::write(own.join("config"), "[build]\n").unwrap();
    passed(&setup("cargo", &own, "", ""));
    assert!(!std::fs::read_to_string(own.join("config.toml")).unwrap().contains("muztazh"));
    // A file of somebody else's beside it stays.
    std::fs::write(old.join("config.new"), "mine").unwrap();
    passed(&setup("cargo", &old, "", ""));
    assert_eq!(std::fs::read_to_string(old.join("config.new")).unwrap(), "mine");
}

#[test]
fn the_file_stays_what_it_was_but_for_its_text() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let world = world("setup-file");
    let worker = world.worker(&[]);
    let (home, dotfiles) = (world.dir.join("home"), world.dir.join("dotfiles"));
    for dir in [&home, &dotfiles] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let (link, file) = (home.join("config.toml"), dotfiles.join("cargo.toml"));
    symlink(&file, &link).unwrap();
    // What a link names may be about to come, as on a disk that isn't there yet.
    let out = setup("cargo", &home, &url(&worker), &worker.token);
    assert!(!out.status.success() && link.is_symlink() && !file.exists(), "{}", said(&out));
    std::fs::write(&file, "[build]\njobs = 2\n").unwrap();
    let mode = |mode: u32| std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    mode(0o400);
    let out = setup("cargo", &home, &url(&worker), &worker.token);
    assert!(!out.status.success() && said(&out).contains("read-only"), "{}", said(&out));
    // That matters only if there is something to change.
    passed(&setup("cargo", &home, "", ""));
    for own in [0o600, 0o644] {
        mode(own);
        for address in [url(&worker), nobody()] {
            passed(&setup("cargo", &home, &address, &worker.token));
            assert_eq!((link.is_symlink(), std::fs::metadata(&file).unwrap().permissions().mode() & 0o777), (true, own));
            assert_eq!(config(&home).contains("muztazh"), address == url(&worker));
        }
    }
}

/// These don't get better by themselves, as an outage does.
#[test]
fn what_is_wrong_is_an_error_and_changes_nothing() {
    let world = world("setup-wrong");
    let worker = world.worker(&[]);
    let home = world.dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let theirs = "[source.crates-io]\nreplace-with = \"mirror\"\n";
    std::fs::write(home.join("config.toml"), theirs).unwrap();
    let here = url(&worker);
    for (url, token, why) in [
        (here.as_str(), "mzt_wrong", "doesn't take the token"),
        (&here, "mzt_wrong\n", "that no token has"),
        (&here, &worker.token, "config.toml: it sets source.crates-io already"),
        ("http://muztazh.example.com", &worker.token, "isn't an address like https://"),
        ("https://user:mzt_x@muztazh.example.com", &worker.token, "isn't an address like https://"),
        ("", &worker.token, "no address in MUZTAZH_URL"),
    ] {
        let out = setup("cargo", &home, url, token);
        assert!(!out.status.success() && said(&out).contains(why), "{}", said(&out));
        assert!(!said(&out).contains(token) && !said(&out).contains("mzt_"), "a token is never printed: {}", said(&out));
        assert_eq!(config(&home), theirs);
    }
}

/// Bazel itself isn't here. docs/design.md says what was tried with it.
#[test]
fn bazel_gets_its_addresses_and_asks_this_program_for_the_token() {
    let world = world("setup-bazel");
    let worker = world.worker(&[]);
    let home = world.dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let (file, rules) = (home.join(".bazelrc"), home.join(".bazel-muztazh.cfg"));
    std::fs::write(&file, "build --jobs=2").unwrap();
    for _ in 0..2 {
        passed(&setup("bazel", &home, &url(&worker), &worker.token));
    }
    let (text, addresses) = (std::fs::read_to_string(&file).unwrap(), std::fs::read_to_string(&rules).unwrap());
    // First, so that a line of the user's own counts more.
    assert!(text.starts_with("# muztazh begin") && text.ends_with("# muztazh end\nbuild --jobs=2"), "{text}");
    assert_eq!(text.matches("downloader_config").count(), 1, "{text}");
    assert!(text.contains(&format!("\"--experimental_downloader_config={}\"", rules.display())), "{text}");
    assert!(!text.contains(&worker.token) && !addresses.contains(&worker.token), "a token isn't written into a file");
    assert!(addresses.contains(&format!(" {}/cargo/crates/$1/$2\n", url(&worker))) && !addresses.contains("URL"), "{addresses}");
    // What Bazel does with the two: it runs the program that is named, with `get`, and sends the header that it says.
    let helper = text.split("--credential_helper=127.0.0.1=").nth(1).and_then(|rest| rest.split('"').next()).expect(&text);
    let ask =
        |token: &str| Command::new(helper).arg("get").env("MUZTAZH_TOKEN", token).stdin(std::process::Stdio::null()).output().unwrap();
    let said: serde_json::Value = serde_json::from_slice(&ask(&worker.token).stdout).unwrap();
    let header = said["headers"]["Authorization"][0].as_str().unwrap();
    assert_eq!(worker.muztazh.get("/cargo/index/config.json", &[("authorization", header)]).status, 200);
    for bad in ["", "mzt_x\n"] {
        let out = ask(bad);
        assert!(!out.status.success() && out.stdout.is_empty() && !String::from_utf8_lossy(&out.stderr).contains("mzt_x"));
    }
    passed(&setup("bazel", &home, &nobody(), &worker.token));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "build --jobs=2");
}
