//! `cargo run -p muztazh-edge-build`: packs the Worker into `target/edge-worker/`, where `edge/wrangler.toml` looks.

use std::process::ExitCode;

fn main() -> ExitCode {
    let target = muztazh_edge_build::repository().join("target");
    let out = target.join("edge-worker");
    match muztazh_edge_build::build(&target, &out) {
        Ok(()) => {
            println!("{}", out.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("muztazh-edge-build: {error}");
            ExitCode::FAILURE
        }
    }
}
