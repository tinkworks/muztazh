//! Files that something else reads while they are changed.

use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, fchown};
use std::path::Path;

/// Whom a file is for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum For {
    /// A new one is only its owner's, and one that can't stay whose it was isn't changed.
    Few,
    /// It has no secret. A new one is as any other of this user.
    All,
}

/// Replaces the file in one go, one program at a time: of two changes at once, one could bring back what the other took.
/// The new one has the old one's owner and mode, or another user who reads it couldn't any more.
pub(crate) fn edit(path: &Path, readers: For, change: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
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
    let (text, was) = (change(&text)?, text);
    if text == was {
        return Ok(());
    }
    let mut new = path.as_os_str().to_owned();
    // Beside other programs' files, the name says whose it is: what has it already is removed.
    new.push(if readers == For::Few { ".new" } else { ".muztazh-new" });
    let replaced = write_like(Path::new(&new), &text, old.as_ref(), readers).and_then(|()| std::fs::rename(&new, path));
    if let Err(error) = replaced {
        let _ = std::fs::remove_file(&new);
        return Err(format!("nothing is changed: {}", failed(error)));
    }
    // Or a power cut could bring the old one back.
    dir.sync_all().map_err(failed)
}

/// Opens the file, if there is one. A link is refused. Not followed, or who can change the directories on its way could
/// send what root writes elsewhere; and not replaced, because what it names may be read elsewhere.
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

/// The mode of a file that can't have the old one's group, because this user isn't in it. `None` if it must not be changed
/// then. Nobody gets more than before: the old group is now among all others, and the new one was.
fn without_its_group(readers: For, is_same_owner: bool, old: u32) -> Option<u32> {
    let all = (old >> 3) & old & 0o007;
    (readers == For::All && is_same_owner).then_some(old & 0o700 | all << 3 | all)
}

/// Writes a file that whoever can read `old` can read too, and nobody else.
fn write_like(path: &Path, text: &str, old: Option<&std::fs::Metadata>, readers: For) -> io::Result<()> {
    // What a stopped run left, or a link that someone put there to have another file overwritten, and given away.
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    // `create_new` follows no link.
    let mode = if old.is_none() && readers == For::All { 0o666 } else { 0o600 };
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(path)?;
    file.write_all(text.as_bytes())?;
    if let Some(old) = old {
        let (new, mut mode) = (file.metadata()?, old.mode() & 0o777);
        if (new.uid(), new.gid()) != (old.uid(), old.gid())
            && let Err(error) = fchown(&file, Some(old.uid()), Some(old.gid()))
        {
            mode = without_its_group(readers, new.uid() == old.uid(), mode).ok_or(error)?;
        }
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only an administrator can make such a file, so no test of the whole program has one.
    #[test]
    fn a_file_that_loses_its_group_gives_nobody_more() {
        for (old, new) in [(0o600, 0o600), (0o640, 0o600), (0o660, 0o600), (0o664, 0o644), (0o644, 0o644), (0o755, 0o755), (0o604, 0o600)] {
            assert_eq!(without_its_group(For::All, true, old), Some(new), "{old:o}");
            // One with secrets stays as it is, and so does another user's.
            assert_eq!((without_its_group(For::Few, true, old), without_its_group(For::All, false, old)), (None, None));
        }
    }
}
