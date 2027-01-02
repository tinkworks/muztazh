//! The list of tokens where the Worker reads it: the object `tokens` in a bucket, which wrangler gets and puts.

use std::fs::{DirBuilder, Permissions, remove_dir_all};
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::auth;

/// A directory that only this user can read. It is gone at the end, but not if this program is killed: then a list of names and
/// hashes is left.
struct Private(PathBuf);

impl Private {
    fn new() -> Result<Private, String> {
        #[expect(clippy::disallowed_methods, reason = "this is no test, and one gives it a place with TMPDIR")]
        let dir = std::env::temp_dir().join(format!("muztazh-{}", auth::random()?));
        DirBuilder::new().mode(0o700).create(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        let dir = Private(dir);
        // wrangler looks for one in the folders above otherwise, where it may be somebody else's.
        let config = dir.0.join("wrangler.toml");
        std::fs::write(&config, "name = \"muztazh\"\n").map_err(|error| format!("{}: {error}", config.display()))?;
        Ok(dir)
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        let _ = remove_dir_all(&self.0);
    }
}

pub(crate) struct Bucket(pub(crate) String);

impl Bucket {
    fn wrangler(&self, what: &str, file: &Path) -> Result<(), String> {
        let object = format!("{}/tokens", self.0);
        let mut command = Command::new("wrangler");
        command.args(["r2", "object", what, &object, "--remote", "--file"]).arg(file).stdin(Stdio::null());
        command.env("WRANGLER_HIDE_BANNER", "true").env("NO_COLOR", "1");
        command.current_dir(file.parent().unwrap_or(Path::new("/")));
        let out = command.output().map_err(|error| format!("wrangler doesn't start: {error}"))?;
        if out.status.success() {
            return Ok(());
        }
        let said = [out.stderr, out.stdout].concat();
        Err(format!("wrangler r2 object {what} {object}: {}", String::from_utf8_lossy(&said).trim()))
    }

    fn get(&self, file: &Path) -> Result<String, String> {
        self.wrangler("get", file)?;
        // wrangler makes it as any other file.
        let text = std::fs::set_permissions(file, Permissions::from_mode(0o600)).and_then(|()| std::fs::read_to_string(file));
        match text {
            Ok(text) if text.trim().is_empty() => {
                Err(format!("{}/tokens is empty. Every client would lose its token: put a list there by hand first", self.0))
            }
            text => text.map_err(|error| format!("{}: {error}", file.display())),
        }
    }

    /// An error names the bucket, and not a file that is gone when somebody reads it.
    fn said(&self, file: &Path, why: &str) -> String {
        why.replace(&file.display().to_string(), &format!("{}/tokens", self.0))
    }

    /// What `look` says of the list as it is now.
    pub(crate) fn look<T>(&self, look: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
        let dir = Private::new()?;
        let file = dir.0.join("tokens");
        self.get(&file)?;
        look(&file).map_err(|why| self.said(&file, &why))
    }

    /// Changes the list. R2 takes whatever comes last, so it is read again just before, and after. That finds most
    /// changes of somebody else's, and not all: who reads the list before our change and puts theirs after our last look undoes ours,
    /// and nobody is told. wrangler can't put a file on a condition. So only one may change the list at a time.
    ///
    /// `put` ends an error if our list may be there all the same. Before that nothing is changed, and it isn't said.
    pub(crate) fn edit<T>(&self, put: &str, change: impl FnOnce(&Path) -> Result<T, String>) -> Result<T, String> {
        let dir = Private::new()?;
        let [file, again] = ["tokens", "again"].map(|name| dir.0.join(name));
        let was = self.get(&file)?;
        let changed = change(&file).map_err(|why| self.said(&file, &why))?;
        if self.get(&again)? != was {
            return Err("somebody else has just changed the list: nothing is changed here, so run this again".to_owned());
        }
        let list = || format!("look at the list: muztazh token list --bucket {}", self.0);
        self.wrangler("put", &file).map_err(|why| format!("{why}\nmaybe it is changed all the same: {}{put}", list()))?;
        let new = std::fs::read_to_string(&file).map_err(|error| format!("{}: {error}", file.display()))?;
        if self.get(&again).map_err(|why| format!("it was put, but {why}\n{}{put}", list()))? != new {
            return Err(format!("somebody else changed the list at the same moment, and one of the changes may be lost: {}{put}", list()));
        }
        Ok(changed)
    }
}

/// Runs a command that gets `variable=token` as its input, so that the token is on no screen and in no list of processes.
pub(crate) fn hand_over(command: &[String], variable: &str, token: &str) -> Result<(), String> {
    let (program, args) = command.split_first().ok_or("no command")?;
    let started = Command::new(program).args(args).stdin(Stdio::piped()).spawn();
    let mut child = started.map_err(|error| format!("{program} doesn't start: {error}"))?;
    let written = child.stdin.take().map(|mut input| input.write_all(format!("{variable}={token}\n").as_bytes()));
    let status = child.wait().map_err(|error| format!("{program}: {error}"))?;
    if !status.success() {
        return Err(format!("{program} failed: {status}"));
    }
    match written {
        Some(Ok(())) => Ok(()),
        _ => Err(format!("{program} ended without reading the token")),
    }
}
