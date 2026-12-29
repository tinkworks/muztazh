//! `cargo run -p muztazh-edge-build`: packs the Worker into `target/edge-worker/`, where `edge/wrangler.toml` looks.

use std::process::ExitCode;

fn main() -> ExitCode {
    let out = muztazh_edge_build::repository().join("target/edge-worker");
    match muztazh_edge_build::build(&out) {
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
