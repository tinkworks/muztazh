//! Runs the built binary the way CI does.

use std::path::Path;
use std::process::{Command, Output};

fn muztazh(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_muztazh")).args(args).output().expect("run muztazh")
}

#[test]
fn prints_its_version() {
    let out = muztazh(&["--version"]);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), concat!("muztazh ", env!("CARGO_PKG_VERSION")));
}

#[test]
fn wont_start_open_to_the_world_or_on_a_plain_upstream() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("wont-start");
    let dir = dir.to_str().unwrap();
    for (args, why) in [
        (vec!["--listen", "0.0.0.0:0"], "--tokens"),
        (vec!["--listen", "127.0.0.1:0", "--cargo-index", "http://example.com"], "https"),
        (vec!["--listen", "127.0.0.1:0", "--tokens", "/nowhere"], "/nowhere"),
    ] {
        let out = muztazh(&[&["serve", "--dir", dir][..], &args].concat());
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(why), "{args:?}: {out:?}");
    }
}

#[test]
fn an_address_no_client_can_use_needs_a_url() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-url");
    std::fs::create_dir_all(&dir).unwrap();
    let tokens = dir.join("tokens");
    std::fs::write(&tokens, format!("laptop {} 9999-12-31\n", "0".repeat(64))).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_muztazh"))
        .args(["serve", "--listen", "0.0.0.0:0", "--dir"])
        .arg(dir.join("store"))
        .arg("--tokens")
        .arg(&tokens)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--url"));
}
