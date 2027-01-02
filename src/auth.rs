//! The file of tokens. It has only their SHA-256. The Worker reads it from R2; what is in it: the crate in `tokens/`.

use std::io::Read as _;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use muztazh_tokens::{Tokens, date, hex, is_line_of, is_name, is_nearly_issuer, sha256};

use crate::file::{self, For};

fn today() -> u64 {
    date::of(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs()))
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// 32 bytes that nobody can guess.
pub(crate) fn random() -> Result<String, String> {
    let mut random = [0; 32];
    let filled = std::fs::File::open("/dev/urandom").and_then(|mut system| system.read_exact(&mut random));
    filled.map_err(|error| format!("the system gives no random numbers: {error}"))?;
    Ok(hex(&random))
}

/// Makes a token for `name`, good for `days` after today, and notes its hash in the file. Returns it, and its last day.
pub(crate) fn add(path: &Path, name: &str, days: u64) -> Result<(String, String), String> {
    if !is_name(name) {
        return Err(format!("{name:?} is no name: up to 100 letters, digits, `-`, `_`, `.` and `/`"));
    }
    if is_nearly_issuer(name) {
        return Err(format!("{name:?} would be a client that gets files: one that asks for its jobs' tokens is `issuer/NAME`"));
    }
    // The first part is for programs that look for secrets in text.
    let (token, until) = (format!("mzt_{}", random()?), date::write(today().saturating_add(days.min(36_500))));
    edit(path, |text| {
        if text.lines().any(|line| is_line_of(line, name)) {
            return Err(format!("{name} has a token already: remove it, or give this one another name"));
        }
        let end = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
        Ok(format!("{text}{end}{name} {} {until}\n", sha256(&token)))
    })?;
    Ok((token, until))
}

pub(crate) fn remove(path: &Path, name: &str) -> Result<(), String> {
    edit(path, |text| {
        let kept: String = text.split_inclusive('\n').filter(|line| !is_line_of(line, name)).collect();
        if kept == text { Err(format!("{name} has no token")) } else { Ok(kept) }
    })
}

/// A line for each client, with its last day and whether that is over, and for each repository whose jobs get tokens.
pub(crate) fn list(path: &Path) -> Result<Vec<String>, String> {
    let tokens = Tokens::parse(&read(path)?).map_err(|error| format!("{}: {error}", path.display()))?;
    let line = |(name, until): (&str, u64)| format!("{name} {}{}", date::write(until), if today() > until { " ended" } else { "" });
    let mut all: Vec<_> = tokens.clients().map(line).collect();
    all.sort();
    all.extend(tokens.repositories().map(|name| format!("{name} on GitHub: a token for each job")));
    Ok(all)
}

fn edit(path: &Path, change: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
    file::edit(path, For::Few, |text| {
        // A broken file is mended by hand, not made longer.
        Tokens::parse(text).map_err(|error| format!("{}: {error}", path.display()))?;
        change(text)
    })
}
