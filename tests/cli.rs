//! Runs the built binary the way CI does.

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
