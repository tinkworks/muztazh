//! What a person does beside the Worker in `worker/`: gives out tokens, and sets up clients.

mod auth;
mod setup;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "muztazh", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Make a client on this machine use muztazh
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
    /// Write an init script that sends Gradle to `$MUZTAZH_URL`, with `$MUZTAZH_TOKEN`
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
