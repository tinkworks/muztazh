//! `cargo run -p muztazh-worker-build` packs the Worker into `target/cloudflare/`, where `worker/wrangler.toml` looks.
//! With `deploy ADDRESS` it puts it on Cloudflare too, and `back` puts the version before back: README.md, "On Cloudflare".

mod deploy;
mod seen;
mod watch;
mod wrangler;

use std::path::PathBuf;
use std::process::{Command, ExitCode};

use crate::wrangler::Wrangler;

const USAGE: &str = "\
usage: muztazh-worker-build                            pack the Worker into target/cloudflare/
       muztazh-worker-build deploy https://ADDRESS     pack it, and put it in the old one's place step by step
       muztazh-worker-build back [VERSION]             give all requests to the version before, or to this one

A first deploy is `wrangler deploy --domain ADDRESS`, in worker/, after packing. README.md, \"On Cloudflare\", has it all.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        [] => pack().map(|out| out.display().to_string()),
        ["deploy", address] => deploy(address),
        ["back"] => back(None),
        ["back", version] if !version.starts_with('-') => back(Some((*version).to_owned())),
        ["--help" | "-h" | "help"] => Ok(USAGE.to_owned()),
        ["deploy"] => Err(format!("deploy takes the Worker's address, as https://ADDRESS\n{USAGE}")),
        _ => Err(format!("`{}` isn't a command\n{USAGE}", args.join(" "))),
    };
    match done {
        Ok(said) => {
            deploy::say(&said);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("muztazh-worker-build: {error}");
            ExitCode::FAILURE
        }
    }
}

fn pack() -> Result<PathBuf, String> {
    let target = muztazh_worker_build::repository().join("target");
    let out = target.join("cloudflare");
    muztazh_worker_build::build(&target, &out)?;
    Ok(out)
}

fn deploy(address: &str) -> Result<String, String> {
    let address = address.trim_end_matches('/');
    if !address.starts_with("https://") {
        return Err(format!("deploy takes the Worker's address, as https://ADDRESS, and `{address}` isn't one"));
    }
    let token = std::env::var("MUZTAZH_TOKEN").ok().filter(|token| !token.is_empty());
    let mut cloudflare = Wrangler::new(worker(), address.to_owned(), token);
    let commit = commit_of_main()?;
    // Before the minutes that packing takes.
    deploy::say("asking wrangler who is signed in");
    cloudflare.can_deploy()?;
    pack()?;
    deploy::roll_out(&mut cloudflare, &format!("main {commit}")).map(|new| format!("{new}: deployed, from {commit}"))
}

fn back(version: Option<String>) -> Result<String, String> {
    let cloudflare = Wrangler::new(worker(), String::new(), None);
    deploy::back(&cloudflare, version).map(|to| format!("{to} has all requests"))
}

fn worker() -> PathBuf {
    muztazh_worker_build::repository().join("worker")
}

/// Only what is on `main`, so what was reviewed, is deployed.
fn commit_of_main() -> Result<String, String> {
    git(&["fetch", "--quiet", "origin", "main"])?;
    let (here, main) = (git(&["rev-parse", "HEAD"])?, git(&["rev-parse", "FETCH_HEAD"])?);
    if here != main {
        return Err(format!("this is {here}, and main is {main}"));
    }
    let changed = git(&["status", "--porcelain"])?;
    if changed.is_empty() { Ok(here) } else { Err(format!("these files aren't as on main:\n{changed}")) }
}

fn git(args: &[&str]) -> Result<String, String> {
    let out = Command::new("git").args(args).current_dir(muztazh_worker_build::repository()).output();
    let out = out.map_err(|error| format!("git: {error}"))?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}
