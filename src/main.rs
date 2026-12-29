//! Fetches packages from public registries once, checks them, and serves them to every build.

mod answer;
mod arrival;
mod auth;
mod cargo;
mod fail;
mod flight;
mod maven;
mod rest;
mod serve;
mod setup;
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
    Serve(Box<Serve>),
    /// Make a client on this machine use muztazh
    #[command(subcommand)]
    Setup(Setup),
}

#[derive(Subcommand)]
enum Setup {
    /// Write an init script that sends Gradle to `$MUZTAZH_URL`, with `$MUZTAZH_TOKEN` if it is set
    Gradle {
        /// Gradle's directory [default: `$GRADLE_USER_HOME`, or `~/.gradle`]
        #[arg(long)]
        home: Option<PathBuf>,
    },
}

fn set_up(client: Setup) -> Result<(), String> {
    let Setup::Gradle { home } = client;
    let home = home.or_else(setup::gradle_home).ok_or("no home directory: name Gradle's with --home")?;
    let path = setup::gradle(&home).map_err(|error| format!("{}: {error}", home.display()))?;
    println!("wrote {}", path.display());
    Ok(())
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
    /// Maven Central
    #[arg(long, default_value = "https://repo.maven.apache.org/maven2")]
    maven_central: String,
    /// Google's Maven repository
    #[arg(long, default_value = "https://dl.google.com/dl/android/maven2")]
    maven_google: String,
    /// The Gradle plugin portal
    #[arg(long, default_value = "https://plugins.gradle.org/m2")]
    maven_plugins: String,
    /// Where the Gradle plugin portal keeps the files of plugins
    #[arg(long, default_value = "https://plugins-artifacts.gradle.org")]
    maven_plugin_files: String,
}

fn main() -> ExitCode {
    let args = match Cli::parse().command {
        Command::Serve(args) => args,
        Command::Setup(client) => return ended(set_up(client)),
    };
    let (ttl, stale) = (Duration::from_secs(args.index_ttl), Duration::from_secs(args.stale_limit));
    let config = serve::Config {
        listen: args.listen,
        dir: args.dir,
        url: args.url,
        tokens: args.tokens,
        cargo: cargo::Config { index: args.cargo_index, files: args.cargo_files, ttl, stale },
        maven: maven::Config {
            central: args.maven_central,
            google: args.maven_google,
            plugins: args.maven_plugins,
            plugin_files: args.maven_plugin_files,
            ttl,
            stale,
        },
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("muztazh: can't start: {error}");
            return ExitCode::FAILURE;
        }
    };
    ended(runtime.block_on(serve::run(config)))
}

fn ended(result: Result<(), String>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("muztazh: {error}");
            ExitCode::FAILURE
        }
    }
}
