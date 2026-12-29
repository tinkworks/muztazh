//! The file of tokens. The server keeps only the tokens' SHA-256, in a file that is read again when it changes, so a
//! token is given out or withdrawn without a restart. What is in it: the crate in `tokens/`.

use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, fchown};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use muztazh_tokens::{Tokens, date, hex, is_name, sha256, words};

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
        if tokens.is_empty() {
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

pub(crate) fn today() -> u64 {
    date::of(crate::rest::now())
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// Makes a token for `name`, good for `days` after today, and notes its hash in the file. Returns it, and its last day.
pub(crate) fn add(path: &Path, name: &str, days: u64) -> Result<(String, String), String> {
    if !is_name(name) {
        return Err(format!("{name:?} is no name: up to 100 letters, digits, `-`, `_`, `.` and `/`"));
    }
    let mut random = [0; 32];
    crate::upstream::ring().secure_random.fill(&mut random).map_err(|_| "the system gives no random numbers".to_owned())?;
    // The first part is for programs that look for secrets in text.
    let (token, until) = (format!("mzt_{}", hex(&random)), date::write(today().saturating_add(days.min(36_500))));
    edit(path, |text| {
        if text.lines().any(|line| words(line).first() == Some(&name)) {
            return Err(format!("{name} has a token already: remove it, or give this one another name"));
        }
        let end = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
        Ok(format!("{text}{end}{name} {} {until}\n", sha256(&token)))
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
    let line = |(name, until): (&str, u64)| (name.to_owned(), date::write(until), today() > until);
    let mut all: Vec<_> = tokens.clients().map(line).collect();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slip_in_the_file_stops_nobody_and_an_empty_one_all() {
        let line = |name: &str| format!("{name} {} 2027-01-01\n", sha256(name));
        let tokens = Tokens::parse(&line("a")).unwrap();
        let (keys, mut last) = (Keys { path: PathBuf::new(), tokens: RwLock::new(Arc::new(tokens)) }, None);
        let mut now = |text: Option<String>| {
            keys.take(text.ok_or_else(|| "gone".to_owned()), &mut last);
            ["a", "b"].map(|token| keys.tokens().who(&sha256(token), 0).refusal().is_none())
        };
        assert_eq!(now(Some(line("a") + &line("b"))), [true, true]);
        assert_eq!(now(Some(line("a") + "oops\n")), [true, true]);
        assert_eq!(now(None), [true, true]);
        assert_eq!(now(Some(line("b"))), [false, true]);
        assert_eq!(now(Some(String::new())), [false, false]);
    }
}
