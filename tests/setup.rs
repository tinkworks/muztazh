//! `muztazh setup` against muztazh in Cloudflare's runtime, and with the real cargo after it.

#[expect(dead_code, reason = "some of it is for the formats' tests")]
mod support;

use std::path::Path;
use std::process::Output;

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
    for client in ["cargo", "gradle"] {
        for (url, token) in [(&nobody(), "mzt_x"), (&portal.url, "mzt_x"), (&blind.url, "mzt_x"), (&url(&worker), "")] {
            let out = setup(client, &home, url, token);
            passed(&out);
            assert!(said(&out).contains(" uses the public registries: "), "{}", said(&out));
        }
        assert!(!home.exists(), "nothing was set up before, so nothing is written");
    }
    // Each is tried once more, before muztazh counts as down.
    assert_eq!((portal.asked("/healthz"), blind.asked("/healthz")), (4, 2));
    assert_eq!(blind.asked("/cargo/index/config.json"), 4);
    passed(&setup("gradle", &home, &url(&worker), &worker.token));
    assert!(home.join("init.d/muztazh.init.gradle").exists());
    passed(&setup("gradle", &home, &nobody(), &worker.token));
    assert!(!home.join("init.d/muztazh.init.gradle").exists());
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
        (&here, &worker.token, "config.toml:1: this replaces crates.io already"),
        ("http://muztazh.example.com", &worker.token, "has to be as https://"),
        ("", &worker.token, "has to be as https://"),
    ] {
        let out = setup("cargo", &home, url, token);
        assert!(!out.status.success() && said(&out).contains(why), "{}", said(&out));
        assert!(!said(&out).contains(token), "a token is never printed");
        assert_eq!(config(&home), theirs);
    }
}
