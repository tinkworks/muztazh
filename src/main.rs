//! Fetches packages from public registries once, checks them, and serves them to every build.

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(name = "muztazh", version, about)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    ExitCode::SUCCESS
}
