//! What a person does beside the Worker in `worker/`: gives out tokens, and sets up clients.

mod auth;
mod health;
mod setup;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use health::Health;
use setup::Client;

#[derive(Parser)]
#[command(name = "muztazh", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Make a client on this machine use muztazh, if it answers now. Run it again after an outage, or in one
    #[command(subcommand)]
    Setup(Setup),
    /// Give out and withdraw the tokens in a file, which the Worker reads from R2 within seconds
    #[command(subcommand)]
    Token(Token),
}

#[derive(Subcommand)]
enum Token {
    /// Make a token and print it, this once: the file has only its SHA-256
    Add {
        /// Whose it is: one repository's CI, one builder or one machine
        name: String,
        /// The file, made if there is none
        #[arg(long)]
        tokens: PathBuf,
        /// How many days after today it is good
        #[arg(long, default_value_t = 90, value_parser = clap::value_parser!(u64).range(1..=3650))]
        days: u64,
    },
    /// Withdraw a client's token
    Remove {
        name: String,
        #[arg(long)]
        tokens: PathBuf,
    },
    /// Show each client and its token's last day
    List {
        #[arg(long)]
        tokens: PathBuf,
    },
}

fn token(command: Token) -> Result<(), String> {
    match command {
        Token::Add { name, tokens, days } => {
            let (token, until) = auth::add(&tokens, &name, days)?;
            // Not beside the token, so that only it goes into a pipe.
            eprintln!("{name}'s token, good until {until}. It is shown only now:");
            println!("{token}");
        }
        Token::Remove { name, tokens } => {
            auth::remove(&tokens, &name)?;
            println!("{name}'s token is withdrawn");
        }
        Token::List { tokens } => {
            for (name, until, ended) in auth::list(&tokens)? {
                println!("{name} {until}{}", if ended { " ended" } else { "" });
            }
        }
    }
    Ok(())
}

#[derive(Subcommand)]
enum Setup {
    /// Write into cargo's configuration that crates come from muztazh, with `$MUZTAZH_TOKEN`
    Cargo {
        /// cargo's directory [default: `$CARGO_HOME`, or `~/.cargo`]
        #[arg(long)]
        home: Option<PathBuf>,
    },
    /// Write an init script that sends Gradle to `$MUZTAZH_URL`, with `$MUZTAZH_TOKEN`
    Gradle {
        /// Gradle's directory [default: `$GRADLE_USER_HOME`, or `~/.gradle`]
        #[arg(long)]
        home: Option<PathBuf>,
    },
}

/// Sets a client up if muztazh can be used now, and else puts it back on the public registries: a build must not fail
/// because muztazh is down, or because it is one for a stranger's pull request, which gets no token.
fn set_up(client: Setup) -> Result<(), String> {
    let (client, home) = match client {
        Setup::Cargo { home } => (Client::Cargo, home),
        Setup::Gradle { home } => (Client::Gradle, home),
    };
    let name = client.name();
    let home = home.or_else(|| client.home()).ok_or_else(|| format!("no home directory: name {name}'s with --home"))?;
    let set = |name| std::env::var(name).unwrap_or_default();
    let (url, token) = (set("MUZTAZH_URL"), set("MUZTAZH_TOKEN"));
    let url = setup::address(&url)?;
    let health = if token.is_empty() { Health::Down("no token in MUZTAZH_TOKEN".to_owned()) } else { health::ask(url, &token)? };
    match health {
        Health::Well => println!("{name} uses {url} now: {}", client.turn_on(&home, url)?.display()),
        Health::Down(why) => {
            let changed = client.turn_off(&home)?.map_or_default(|path| format!(" (changed {})", path.display()));
            eprintln!("muztazh: {name} uses the public registries{changed}: {why}");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    ended(match Cli::parse().command {
        Command::Setup(client) => set_up(client),
        Command::Token(command) => token(command),
    })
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
