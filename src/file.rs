//! Files that something else reads while they are changed.

use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, fchown};
use std::path::Path;

/// Replaces the file in one go, one program at a time: of two changes at once, one could bring back what the other took.
/// The new one has the old one's owner and mode, or another user who reads it couldn't any more.
pub(crate) fn edit(path: &Path, change: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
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
