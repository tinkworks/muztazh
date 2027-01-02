//! What a person does beside the Worker in `worker/`: gives out tokens, and sets up clients.

mod auth;
mod bucket;
mod file;
mod health;
mod job;
mod setup;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use bucket::Bucket;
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
    /// What Bazel runs for the token of an address: <https://github.com/EngFlow/credential-helper-spec>
    #[command(hide = true)]
    Get,
}

/// Where the list of tokens is.
#[derive(clap::Args)]
#[group(required = true, multiple = false)]
struct Place {
    /// The file with the list
    #[arg(long, value_name = "FILE")]
    tokens: Option<PathBuf>,
    /// The Worker's bucket, where the list is changed at once. wrangler has to be signed in
    #[arg(long)]
    bucket: Option<String>,
}

impl Place {
    fn look<T>(self, look: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
        match (self.tokens, self.bucket) {
            (Some(file), _) => look(&file),
            (None, bucket) => Bucket(bucket.unwrap_or_default()).look(look),
        }
    }

    fn edit<T>(self, put: &str, change: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
        match (self.tokens, self.bucket) {
            (Some(file), _) => change(&file),
            (None, bucket) => Bucket(bucket.unwrap_or_default()).edit(put, change),
        }
    }
}

#[derive(Subcommand)]
enum Token {
    /// Make a token and print it, this once: the list has only its SHA-256
    Add {
        /// Whose it is: one repository's CI, one builder or one machine
        name: String,
        #[command(flatten)]
        list: Place,
        /// How many days after today it is good
        #[arg(long, default_value_t = 90, value_parser = clap::value_parser!(u64).range(1..=3650))]
        days: u64,
        /// Don't print it: COMMAND gets `VARIABLE=token` as its input
        #[arg(long = "as", value_name = "VARIABLE", value_parser = variable, requires = "command", conflicts_with = "tokens")]
        variable: Option<String>,
        /// What takes the token, as `fly secrets import`. If it fails, the token is withdrawn
        #[arg(last = true, requires = "variable")]
        command: Vec<String>,
    },
    /// Withdraw a client's token
    Remove {
        name: String,
        #[command(flatten)]
        list: Place,
    },
    /// Show each client and its token's last day
    List {
        #[command(flatten)]
        list: Place,
    },
}

/// The name of a variable, as every shell and host takes it.
fn variable(name: &str) -> Result<String, String> {
    let good = |(at, one): (usize, char)| one == '_' || one.is_ascii_alphabetic() || (at > 0 && one.is_ascii_digit());
    if name.is_empty() || !name.chars().enumerate().all(good) {
        return Err("only letters, digits and _, and no digit first".to_owned());
    }
    Ok(name.to_owned())
}

/// What to do if the list was put with a new token, and then something failed.
fn unseen(name: &str, bucket: &str) -> String {
    format!(
        "\nNobody has seen the new token. If the list has {name} with the day of a token just made: \
         muztazh token remove {name} --bucket {bucket}"
    )
}

fn token(command: Token) -> Result<(), String> {
    match command {
        Token::Add { name, list, days, variable: Some(variable), command } => {
            let bucket = list.bucket.clone().unwrap_or_default();
            let (token, until) = list.edit(&unseen(&name, &bucket), |file| auth::add(file, &name, days))?;
            let program = command.join(" ");
            let remove = format!("muztazh token remove {name} --bucket {bucket}");
            eprintln!("{name}'s token is on the list, and {program} gets it now. If you stop this: {remove}");
            if let Err(why) = bucket::hand_over(&command, &variable, &token) {
                return Err(match Bucket(bucket).edit("", |file| auth::remove(file, &name)) {
                    Ok(()) => format!(
                        "{why}\n{name}'s token is withdrawn. {program} may have stored it all the same, in the place of an older one: \
                         then {name} has none that is good until this has succeeded"
                    ),
                    Err(still) => format!(
                        "{why}\n{name}'s token is maybe STILL GOOD, until {until}, and {program} may have it. It couldn't be withdrawn: \
                         {still}\nWithdraw it: {remove}"
                    ),
                });
            }
            println!("{program} was given {name}'s token as {variable}, and succeeded. It is good until {until}");
        }
        Token::Add { name, list, days, .. } => {
            let bucket = list.bucket.clone();
            let put = unseen(&name, bucket.as_deref().unwrap_or_default());
            let (token, until) = list.edit(&put, |file| auth::add(file, &name, days))?;
            // Not beside the token, so that only it goes into a pipe.
            eprintln!("{name}'s token, good until {until}. It is shown only now:");
            println!("{token}");
        }
        Token::Remove { name, list } => {
            list.edit("", |file| auth::remove(file, &name))?;
            println!("{name}'s token is withdrawn");
        }
        Token::List { list } => {
            for line in list.look(auth::list)? {
                println!("{line}");
            }
        }
    }
    Ok(())
}

#[derive(Subcommand)]
enum Setup {
    /// Write into `.bazelrc` that Bazel's downloads come from `$MUZTAZH_URL`, with `$MUZTAZH_TOKEN`. For Bazel 7 or later
    Bazel {
        /// The directory of `.bazelrc` [default: `~`]
        #[arg(long)]
        home: Option<PathBuf>,
    },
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
        Setup::Bazel { home } => (Client::Bazel, home),
        Setup::Cargo { home } => (Client::Cargo, home),
        Setup::Gradle { home } => (Client::Gradle, home),
    };
    let name = client.name();
    let home = home.or_else(|| client.home()).ok_or_else(|| format!("no home directory: name {name}'s with --home"))?;
    let set = |name| std::env::var(name).unwrap_or_default();
    let (url, mut token) = (set("MUZTAZH_URL"), set("MUZTAZH_TOKEN"));
    if token.is_empty() && !url.is_empty() && job::is_one() {
        token = match job::token(setup::address(&url)?)? {
            job::Got::Token(token) => token,
            job::Got::Down(why) => return do_without(client, &home, &why),
        };
    }
    // Before the address, which a stranger's pull request may not get either.
    if token.is_empty() {
        turn_off(client, &home, "no token in MUZTAZH_TOKEN")?;
        // In a job that is meant: a stranger's pull request gets no token. A person would take it for done.
        if !is_github_job() {
            eprintln!("muztazh: {name} isn't set up. Set MUZTAZH_URL and MUZTAZH_TOKEN, and run this again");
        }
        return Ok(());
    }
    let (url, token) = (setup::address(&url)?, setup::token(&token)?);
    match health::ask(url, token)? {
        Health::Well => println!("{name} uses {url} now: {}", client.turn_on(&home, url)?.display()),
        Health::Down(why) => do_without(client, &home, &why)?,
    }
    Ok(())
}

fn is_github_job() -> bool {
    std::env::var("GITHUB_ACTIONS").is_ok_and(|value| value == "true")
}

/// Because muztazh can't be used now, though it should be.
fn do_without(client: Client, home: &Path, why: &str) -> Result<(), String> {
    turn_off(client, home, why)?;
    // Or nobody sees that every job does without it, as with a wrong address.
    if is_github_job() {
        let why = why.replace(['\r', '\n'], " ");
        println!("::warning::{} uses the public registries, because muztazh can't be used: {why}", client.name());
    }
    Ok(())
}

fn turn_off(client: Client, home: &Path, why: &str) -> Result<(), String> {
    let changed = client.turn_off(home)?;
    let changed: Vec<_> = changed.iter().map(|path| path.display().to_string()).collect();
    let changed = if changed.is_empty() { String::new() } else { format!(" (changed {})", changed.join(", ")) };
    eprintln!("muztazh: {} uses the public registries{changed}: {why}", client.name());
    Ok(())
}

/// Bazel runs this only for the host in its configuration, which `setup` wrote, and says on its input what it asks for.
fn get() -> Result<(), String> {
    let token = std::env::var("MUZTAZH_TOKEN").unwrap_or_default();
    if token.is_empty() {
        return Err("no token in MUZTAZH_TOKEN".to_owned());
    }
    let token = setup::token(&token)?;
    println!("{}", serde_json::json!({ "headers": { "Authorization": [format!("Bearer {token}")] } }));
    Ok(())
}

fn main() -> ExitCode {
    ended(match Cli::parse().command {
        Command::Setup(client) => set_up(client),
        Command::Token(command) => token(command),
        Command::Get => get(),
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
