//! `cargo run -p muztazh-worker-build`: packs the Worker into `target/cloudflare/`, where `worker/wrangler.toml` looks.

use std::process::ExitCode;

fn main() -> ExitCode {
    let target = muztazh_worker_build::repository().join("target");
    let out = target.join("cloudflare");
    match muztazh_worker_build::build(&target, &out) {
        Ok(()) => {
            println!("{}", out.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("muztazh-worker-build: {error}");
            ExitCode::FAILURE
        }
    }
}
