//! Fetches packages from public registries once, checks them, and serves them to every build.

mod answer;
mod auth;
mod cargo;
mod fail;
mod flight;
mod serve;
mod store;
mod upstream;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(name = "muztazh", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve packages until told to stop
    Serve(Serve),
}

#[derive(Args)]
struct Serve {
    /// The address to listen on; one that isn't loopback needs --tokens
    #[arg(long, default_value = "127.0.0.1:8080")]
    listen: SocketAddr,
    /// Where fetched files are kept
    #[arg(long)]
    dir: PathBuf,
    /// The address clients use, when it isn't the one listened on
    #[arg(long)]
    url: Option<String>,
    /// Who may ask: a file with a line `name sha256-of-the-token` for each client
    #[arg(long)]
    tokens: Option<PathBuf>,
    /// Seconds an index is served without asking upstream whether it changed
    #[arg(long, default_value_t = 300)]
    index_ttl: u64,
    /// Seconds an index is still served after its last check while upstream doesn't answer
    #[arg(long, default_value_t = 7 * 24 * 3600)]
    stale_limit: u64,
    /// The sparse index of crates
    #[arg(long, default_value = "https://index.crates.io")]
    cargo_index: String,
    /// The crate files, as `<this>/NAME/NAME-VERSION.crate`
    #[arg(long, default_value = "https://static.crates.io/crates")]
    cargo_files: String,
}

fn main() -> ExitCode {
    let Command::Serve(args) = Cli::parse().command;
    let config = serve::Config {
        listen: args.listen,
        dir: args.dir,
        url: args.url,
        tokens: args.tokens,
        cargo: cargo::Config {
            index: args.cargo_index,
            files: args.cargo_files,
            ttl: Duration::from_secs(args.index_ttl),
            stale: Duration::from_secs(args.stale_limit),
        },
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("muztazh: can't start: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(serve::run(config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("muztazh: {error}");
            ExitCode::FAILURE
        }
    }
}
