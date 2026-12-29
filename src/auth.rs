//! Who may ask. Each package client sends its token in its own way: cargo as the whole header, npm as `Bearer`, the
//! rest as the password of `Basic`. The server keeps only the tokens' SHA-256, in a file that is read again when it
//! changes, so a token is given out or withdrawn without a restart.

use std::collections::HashMap;
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, fchown};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use sha2::{Digest as _, Sha256};

use crate::date;
use crate::store::{hex, is_sha256};

/// How often the file is looked at.
const LOOK: Duration = Duration::from_secs(5);

/// The file of tokens, as it was when it was last read.
pub(crate) struct Keys {
    path: PathBuf,
    tokens: RwLock<Arc<Tokens>>,
}

impl Keys {
    /// No token at all is a mistake here: nobody could ask.
    pub(crate) fn open(path: PathBuf) -> Result<Keys, String> {
        let tokens = Tokens::parse(&read(&path)?).map_err(|error| format!("{}: {error}", path.display()))?;
        if tokens.0.is_empty() {
            return Err(format!("{}: no tokens", path.display()));
        }
        Ok(Keys { path, tokens: RwLock::new(Arc::new(tokens)) })
    }

    pub(crate) fn tokens(&self) -> Arc<Tokens> {
        Arc::clone(&self.tokens.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Follows the file, for ever.
    pub(crate) async fn follow(&self) {
        let mut last = None;
        loop {
            self.take(read(&self.path), &mut last);
            tokio::time::sleep(LOOK).await;
        }
    }

    /// Takes the file's text, if it is another than `last`. While it is gone or broken the last tokens stay, and the log
    /// says so: one slip in it must not stop every build. A file without a line is no mistake here: the last one was
    /// withdrawn.
    fn take(&self, text: Result<String, String>, last: &mut Option<Result<String, String>>) {
        // Only once for each change.
        if last.as_ref() == Some(&text) {
            return;
        }
        match text.as_ref().map_err(Clone::clone).and_then(|text| Tokens::parse(text)) {
            Ok(tokens) => *self.tokens.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(tokens),
            // Not `eprintln!`, which panics when nobody reads the log: later withdrawals would go unseen.
            Err(error) => {
                let _ = writeln!(io::stderr(), "muztazh: {}: {error}; the tokens read before stay", self.path.display());
            }
        }
        *last = Some(text);
    }
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

struct Client {
    name: String,
    /// The last day its token is good, since 1970.
    until: u64,
}

/// Clients by the SHA-256 of their token.
pub(crate) struct Tokens(HashMap<String, Client>);

/// Whose token a request has.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Who<'a> {
    Client(&'a str),
    /// It was this one's, until that day.
    Ended(&'a str, u64),
    Unknown,
}

impl Tokens {
    /// A line for each client, `name sha256 last-day`; `#` starts a comment.
    fn parse(text: &str) -> Result<Tokens, String> {
        let mut tokens = HashMap::new();
        for (at, line) in text.lines().enumerate() {
            match words(line)[..] {
                [] => {}
                [name, sha256, until] if is_name(name) && is_sha256(sha256) => {
                    let until = date::read(until).ok_or_else(|| format!("line {}: its last word is no day, as 2027-03-31", at + 1))?;
                    if tokens.insert(sha256.to_owned(), Client { name: name.to_owned(), until }).is_some() {
                        return Err(format!("line {}: the token of {name} is another's too", at + 1));
                    }
                }
                // Without the line: it may hold a token.
                _ => return Err(format!("line {}: not `name sha256 last-day`", at + 1)),
            }
        }
        Ok(Tokens(tokens))
    }

    /// Whose token an `Authorization` header holds.
    pub(crate) fn who(&self, header: &str, today: u64) -> Who<'_> {
        // Looked up by hash, so the time it takes says nothing about how much of a token was right.
        match token(header).and_then(|token| self.0.get(&hex(&Sha256::digest(token.as_bytes())))) {
            Some(client) if today > client.until => Who::Ended(&client.name, client.until),
            Some(client) => Who::Client(&client.name),
            None => Who::Unknown,
        }
    }
}

fn token(header: &str) -> Option<String> {
    match header.split_once(' ') {
        Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => Some(token.trim().to_owned()),
        Some((scheme, both)) if scheme.eq_ignore_ascii_case("basic") => {
            let both = String::from_utf8(base64(both.trim())?).ok()?;
            Some(both.split_once(':')?.1.to_owned())
        }
        Some(_) => None,
        None => Some(header.to_owned()),
    }
}

fn words(line: &str) -> Vec<&str> {
    line.split('#').next().unwrap_or("").split_whitespace().collect()
}

/// `tinkworks/muztazh`, `jasons-laptop`: nothing that a line of the file or of the log could be broken with.
fn is_name(name: &str) -> bool {
    (1..=100).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
}

/// Makes a token for `name`, good for `days` after today, and notes its hash in the file. Returns it, and its last day.
pub(crate) fn add(path: &Path, name: &str, days: u64) -> Result<(String, String), String> {
    if !is_name(name) {
        return Err(format!("{name:?} is no name: up to 100 letters, digits, `-`, `_`, `.` and `/`"));
    }
    let mut random = [0; 32];
    crate::upstream::ring().secure_random.fill(&mut random).map_err(|_| "the system gives no random numbers".to_owned())?;
    // The first part is for programs that look for secrets in text.
    let (token, until) = (format!("mzt_{}", hex(&random)), date::write(date::today().saturating_add(days.min(36_500))));
    edit(path, |text| {
        if text.lines().any(|line| words(line).first() == Some(&name)) {
            return Err(format!("{name} has a token already: remove it, or give this one another name"));
        }
        let end = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
        Ok(format!("{text}{end}{name} {} {until}\n", hex(&Sha256::digest(token.as_bytes()))))
    })?;
    Ok((token, until))
}

pub(crate) fn remove(path: &Path, name: &str) -> Result<(), String> {
    edit(path, |text| {
        let kept: String = text.split_inclusive('\n').filter(|line| words(line).first() != Some(&name)).collect();
        if kept == text { Err(format!("{name} has no token")) } else { Ok(kept) }
    })
}

/// Every client, with its last day and whether that is over.
pub(crate) fn list(path: &Path) -> Result<Vec<(String, String, bool)>, String> {
    let tokens = Tokens::parse(&read(path)?).map_err(|error| format!("{}: {error}", path.display()))?;
    let line = |client: Client| (client.name, date::write(client.until), date::today() > client.until);
    let mut all: Vec<_> = tokens.0.into_values().map(line).collect();
    all.sort();
    Ok(all)
}

/// Replaces the file in one go, one program at a time: of two changes at once, one could bring back what the other took.
/// The new one has the old one's owner and mode, or a server that runs as another user couldn't read it, and would go on
/// with the tokens it had.
fn edit(path: &Path, change: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
    let failed = |error: io::Error| format!("{}: {error}", path.display());
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = std::fs::File::open(dir).map_err(failed)?;
    dir.lock().map_err(failed)?;
    let (text, old) = match open_itself(path)? {
        Some(mut file) => {
            let mut text = String::new();
            file.read_to_string(&mut text).map_err(failed)?;
            (text, Some(file.metadata().map_err(failed)?))
        }
        None => (String::new(), None),
    };
    // A broken file is mended by hand, not made longer.
    Tokens::parse(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    let text = change(&text)?;
    let mut new = path.as_os_str().to_owned();
    new.push(".new");
    let replaced = write_like(Path::new(&new), &text, old.as_ref()).and_then(|()| std::fs::rename(&new, path));
    if let Err(error) = replaced {
        let _ = std::fs::remove_file(&new);
        return Err(format!("nothing is changed: {}", failed(error)));
    }
    // Or a power cut could bring the old one back.
    dir.sync_all().map_err(failed)
}

/// Opens the file, if there is one. A link is refused. Not followed, or who can change the directories on its way could
/// send what root writes elsewhere; and not replaced, because the server may read what it names.
fn open_itself(path: &Path) -> Result<Option<std::fs::File>, String> {
    let failed = |error: io::Error| format!("{}: {error}", path.display());
    let there = match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        there => there.map_err(failed)?,
    };
    if there.is_symlink() {
        let to = std::fs::read_link(path).map_err(failed)?;
        return Err(format!("{} is a link: name the file itself, {}", path.display(), to.display()));
    }
    let file = std::fs::File::open(path).map_err(failed)?;
    let opened = file.metadata().map_err(failed)?;
    if (opened.dev(), opened.ino()) != (there.dev(), there.ino()) {
        return Err(format!("{} was replaced just now", path.display()));
    }
    Ok(Some(file))
}

/// Writes a file that whoever can read `old` can read too, and nobody else.
fn write_like(path: &Path, text: &str, old: Option<&std::fs::Metadata>) -> io::Result<()> {
    // What a stopped run left, or a link that someone put there to have another file overwritten, and given away.
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    // `create_new` follows no link.
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    file.write_all(text.as_bytes())?;
    if let Some(old) = old {
        let new = file.metadata()?;
        if (new.uid(), new.gid()) != (old.uid(), old.gid()) {
            fchown(&file, Some(old.uid()), Some(old.gid()))?;
        }
        file.set_permissions(std::fs::Permissions::from_mode(old.mode() & 0o777))?;
    }
    file.sync_all()
}

/// RFC 4648 base64, with its padding.
fn base64(text: &str) -> Option<Vec<u8>> {
    let body = text.trim_end_matches('=');
    if !text.len().is_multiple_of(4) || text.len() - body.len() > 2 {
        return None;
    }
    let (mut bits, mut held, mut out) = (0_u32, 0_u32, Vec::with_capacity(body.len()));
    for b in body.bytes() {
        let six = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(six);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push(u8::try_from((bits >> held) & 0xff).ok()?);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_in_each_clients_way() {
        let sum = hex(&Sha256::digest(b"tea:pot"));
        let tokens = Tokens::parse(&format!("# who\nci {sum} 1970-01-11 # CI\n\n")).unwrap();
        // `printf 'ci:tea:pot' | base64`
        for good in ["tea:pot", "Bearer tea:pot", "bearer tea:pot", "Basic Y2k6dGVhOnBvdA=="] {
            assert_eq!(tokens.who(good, 10), Who::Client("ci"), "{good}");
        }
        for bad in ["", "tea", "Bearer ", "Bearer tea", "Basic tea:pot", "Basic Y2k=", "Digest tea:pot", &sum] {
            assert_eq!(tokens.who(bad, 10), Who::Unknown, "{bad}");
        }
        assert_eq!(tokens.who("tea:pot", 11), Who::Ended("ci", 10));
    }

    #[test]
    fn a_broken_file_is_an_error_that_doesnt_show_the_line() {
        let sum = hex(&Sha256::digest(b"a"));
        let twice = format!("a {sum} 2027-01-01\nb {sum} 2027-01-01");
        for bad in ["ci hunter2", "ci", &twice, &format!("a {sum}"), &format!("a {sum} hunter2"), &format!("a:b {sum} 2027-01-01")] {
            let error = Tokens::parse(bad).err().expect(bad);
            assert!(!error.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn a_slip_in_the_file_stops_nobody_and_an_empty_one_all() {
        let line = |name: &str| format!("{name} {} 2027-01-01\n", hex(&Sha256::digest(name)));
        let tokens = Tokens::parse(&line("a")).unwrap();
        let (keys, mut last) = (Keys { path: PathBuf::new(), tokens: RwLock::new(Arc::new(tokens)) }, None);
        let mut now = |text: Option<String>| {
            keys.take(text.ok_or_else(|| "gone".to_owned()), &mut last);
            ["a", "b"].map(|token| matches!(keys.tokens().who(token, 0), Who::Client(_)))
        };
        assert_eq!(now(Some(line("a") + &line("b"))), [true, true]);
        assert_eq!(now(Some(line("a") + "oops\n")), [true, true]);
        assert_eq!(now(None), [true, true]);
        assert_eq!(now(Some(line("b"))), [false, true]);
        assert_eq!(now(Some(String::new())), [false, false]);
    }

    #[test]
    fn base64_of_rfc_4648() {
        for (text, want) in [("", ""), ("Zg==", "f"), ("Zm9v", "foo"), ("Zm9vYmFy", "foobar")] {
            assert_eq!(base64(text).as_deref(), Some(want.as_bytes()));
        }
        for bad in ["Z", "Zg", "Zg=", "Z===", "Zm9*"] {
            assert_eq!(base64(bad), None, "{bad}");
        }
    }
}
