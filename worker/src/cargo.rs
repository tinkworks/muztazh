//! Rust crates: the sparse index (<https://doc.rust-lang.org/cargo/reference/registry-index.html>) and the crate files.
//!
//! cargo names a file's SHA-256 in the address, from the index it has. So a file is fetched only for a hash that it then
//! has to have, and the address is good for ever. Others, like Bazel, name only the version, as `static.crates.io` does:
//! for them the hash is looked up in the index here.

use muztazh_tokens::is_sha256;
use serde::Deserialize;

use crate::hold::is_time;

/// What a path below `/cargo/` names. Its names and versions are such that they can be a part of an address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// `/cargo/index/se/rd/serde`: the index file of a crate, by its name in lowercase.
    Index(String),
    /// `/cargo/files/serde/1.0.0/SHA-256`.
    File { name: String, version: String, sha256: String },
    /// `/cargo/crates/serde/serde-1.0.0.crate`.
    Version { name: String, version: String },
}

/// A line of an index file, as far as it is read here.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub(crate) struct Line {
    pub(crate) name: String,
    pub(crate) vers: String,
    pub(crate) cksum: String,
    /// When it was published. Every line of crates.io has it, and not every one of others.
    pub(crate) pubtime: Option<String>,
}

/// Whether crates.io could have a crate of this name.
fn is_name(name: &str) -> bool {
    name.len() <= 64
        && name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A version in an address, where some clients escape the `+` of `1.0.0+abi.2`.
pub(crate) fn version(text: &str) -> Option<String> {
    let version = text.replace("%2B", "+").replace("%2b", "+");
    let fits = version.len() <= 128
        && version.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && version.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b));
    fits.then_some(version)
}

/// Where the index has a crate, for its name in lowercase.
pub(crate) fn index_path(name: &str) -> String {
    match name.len() {
        1 | 2 => format!("{}/{name}", name.len()),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    }
}

impl Asked {
    pub(crate) fn read(path: &str) -> Option<Asked> {
        let path = path.strip_prefix("/cargo/")?;
        if let Some(index) = path.strip_prefix("index/") {
            let name = index.rsplit('/').next()?;
            let fits = is_name(name) && !name.bytes().any(|b| b.is_ascii_uppercase()) && index_path(name) == index;
            return fits.then(|| Asked::Index(name.to_owned()));
        }
        let mut parts = path.split('/');
        let (kind, name) = (parts.next()?, parts.next().filter(|name| is_name(name))?);
        let asked = match kind {
            "files" => {
                let (version, sha256) = (version(parts.next()?)?, parts.next().filter(|sha256| is_sha256(sha256))?);
                Asked::File { name: name.to_owned(), version, sha256: sha256.to_owned() }
            }
            "crates" => {
                let file = parts.next()?.strip_prefix(name)?.strip_prefix('-')?.strip_suffix(".crate")?;
                Asked::Version { name: name.to_owned(), version: version(file)? }
            }
            _ => return None,
        };
        parts.next().is_none().then_some(asked)
    }

    /// The path that names it, always the same one.
    pub(crate) fn path(&self) -> String {
        match self {
            Asked::Index(name) => format!("/cargo/index/{}", index_path(name)),
            Asked::File { name, version, sha256 } => format!("/cargo/files/{name}/{version}/{sha256}"),
            Asked::Version { name, version } => format!("/cargo/crates/{name}/{name}-{version}.crate"),
        }
    }
}

/// The index's `config.json`: crate files come from here too, and cargo must send its token with every request.
pub(crate) fn config(origin: &str) -> String {
    let files = format!("{origin}/cargo/files/{{crate}}/{{version}}/{{sha256-checksum}}");
    serde_json::json!({ "dl": files, "auth-required": true }).to_string()
}

/// The lines of an index file, or why it isn't the one of `lower`: an error page must not become the index.
fn lines(text: &[u8], lower: &str) -> Result<Vec<Line>, String> {
    let mut lines = Vec::new();
    for line in text.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let line: Line = serde_json::from_slice(line).map_err(|error| error.to_string())?;
        if !line.name.eq_ignore_ascii_case(lower) {
            return Err(format!("it is about {:?}", line.name));
        }
        if !is_sha256(&line.cksum) {
            return Err(format!("{} has no SHA-256", line.vers));
        }
        lines.push(line);
    }
    if lines.is_empty() { Err("it is empty".to_owned()) } else { Ok(lines) }
}

/// Checks an index file. Returns when its newest version was published, or nothing if it doesn't say.
pub(crate) fn check(text: &[u8], lower: &str) -> Result<Option<String>, String> {
    let times = lines(text, lower)?.into_iter().filter_map(|line| line.pubtime.filter(|time| is_time(time)));
    Ok(Some(times.max().unwrap_or_default()))
}

/// The versions in an index file of which this is so.
pub(crate) fn which(text: &[u8], is_so: impl Fn(&Line) -> bool) -> Result<Vec<Line>, String> {
    let mut all = Vec::new();
    for line in text.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let line = serde_json::from_slice(line).map_err(|error| error.to_string())?;
        if is_so(&line) {
            all.push(line);
        }
    }
    Ok(all)
}

/// Marks the versions that are held as yanked, and returns which it marked. cargo doesn't pick a yanked version. It does
/// take one that a lock file names, and then asks for its file, which is where it is told why not. In place, because an
/// index can be a good part of the memory there is.
pub(crate) fn mark(text: &mut [u8], is_held: impl Fn(&Line) -> bool) -> Result<Vec<String>, String> {
    // In a string these quotes would have a `\` before them.
    const NOT: &[u8] = b"\"yanked\":false";
    const YES: &[u8] = b"\"yanked\":true";
    let mut marked = Vec::new();
    for line in text.split_mut(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let read: Line = serde_json::from_slice(line).map_err(|error| error.to_string())?;
        if is_held(&read) {
            if let Some(at) = line.windows(NOT.len()).position(|part| part == NOT) {
                line[at..at + NOT.len()].copy_from_slice(b"\"yanked\":true ");
            } else if line.windows(YES.len()).any(|part| part == YES) {
                continue;
            } else {
                // Written in another way. Without its line cargo doesn't know the version at all.
                line.fill(b'\n');
            }
            marked.push(read.vers);
        }
    }
    Ok(marked)
}

/// What an index file has about a version. By the exact name: `Serde` is no crate, though its index file is
/// found.
pub(crate) fn find(text: &[u8], name: &str, version: &str) -> Result<Option<Line>, String> {
    let lines = lines(text, &name.to_ascii_lowercase())?;
    Ok(lines.into_iter().find(|line| line.name == name && line.vers == version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_paths_are_cargos() {
        for (name, path) in [("a", "1/a"), ("ab", "2/ab"), ("abc", "3/a/abc"), ("abcd", "ab/cd/abcd"), ("serde", "se/rd/serde")] {
            assert_eq!(index_path(name), path);
            let path = format!("/cargo/index/{path}");
            assert_eq!(Asked::read(&path), Some(Asked::Index(name.to_owned())));
        }
    }

    #[test]
    fn every_path_that_is_read_has_one_spelling() {
        let sum = "0a".repeat(32);
        for (path, same) in [
            ("/cargo/index/se/rd/serde".to_owned(), None),
            (format!("/cargo/files/a-b/1.0.0-rc.1/{sum}"), None),
            (format!("/cargo/files/A_b/1.0.0%2B3/{sum}"), Some(format!("/cargo/files/A_b/1.0.0+3/{sum}"))),
            ("/cargo/crates/a/a-1.0.0%2b3.crate".to_owned(), Some("/cargo/crates/a/a-1.0.0+3.crate".to_owned())),
        ] {
            let asked = Asked::read(&path).expect(&path);
            assert_eq!(asked.path(), same.unwrap_or(path));
            assert_eq!(Asked::read(&asked.path()), Some(asked));
        }
    }

    #[test]
    fn only_names_and_versions_that_can_be() {
        assert!(is_name("serde") && is_name("a") && is_name("x-y_Z9"));
        for bad in ["", "..", "a/b", "a.b", "-a", "9a", "a%2f", "é", &"a".repeat(65)] {
            assert!(!is_name(bad), "{bad}");
        }
        let sum = "0a".repeat(32);
        for bad in [
            "/cargo/index/",
            "/cargo/index/Se/rd/Serde",
            "/cargo/index/xx/yy/serde",
            "/cargo/crates/a/b-1.0.0.crate",
            "/cargo/crates/a/a-1.0.0",
            "/cargo/crates/a/a-.crate",
            "/cargo/crates/a/a-1/../2.crate",
            "/cargo/crates/a/a-x.crate",
            "/cargo/crates/a/a-1%2f.crate",
            "/cargo/crates/a/a-1.crate/",
            "/cargo/files/a/1.0.0/0a",
            "/cargo/files/a/1.0.0/",
            &format!("/cargo/files/a/../{sum}"),
            &format!("/cargo/files/a.b/1.0.0/{sum}"),
            &format!("/cargo/files/a/1.0.0/{sum}/x"),
            &format!("/cargo/files/a/1.0.0/{}", sum.to_uppercase()),
            "/cargo/other/a",
            "/cargo",
            "/",
            "",
        ] {
            assert_eq!(Asked::read(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_error_page_or_another_crates_file_is_no_index() {
        let sum = "0".repeat(64);
        let line = |name: &str, sum: &str| format!("{{\"name\":\"{name}\",\"vers\":\"1.0.0\",\"cksum\":\"{sum}\",\"deps\":[]}}\n");
        let good = line("Ab", &sum);
        assert_eq!(check(good.as_bytes(), "ab"), Ok(Some(String::new())));
        assert_eq!(find(good.as_bytes(), "Ab", "1.0.0").unwrap().unwrap().cksum, sum);
        for (name, version) in [("ab", "1.0.0"), ("Ab", "1.0.1")] {
            assert_eq!(find(good.as_bytes(), name, version), Ok(None));
        }
        for bad in ["", "<html></html>", "{}", &line("cd", &sum), &line("ab", "short")] {
            assert!(check(bad.as_bytes(), "ab").is_err(), "{bad}");
        }
    }

    #[test]
    fn a_version_that_is_held_is_marked_as_yanked_and_the_other_lines_stay_as_they_are() {
        let line = |version: &str, time: &str, yanked: &str| {
            let sum = "0".repeat(64);
            format!("{{\"name\":\"a\",\"vers\":\"{version}\",\"cksum\":\"{sum}\",\"yanked\":{yanked},\"pubtime\":\"{time}\"}}\n")
        };
        let (old, new) = ("2026-01-01T00:00:00Z", "2026-02-01T00:00:00Z");
        let text = [line("1.0.0", old, "true"), line("1.0.1", new, "false"), line("1.0.2", old, " false")].concat();
        assert_eq!(check(text.as_bytes(), "a"), Ok(Some(new.to_owned())));
        let odd = [text.clone(), line("1.0.3", "unknown", "false"), line("1.0.4", "9999-99-99T00:00:00Z", "false")].concat();
        assert_eq!(check(odd.as_bytes(), "a"), Ok(Some(new.to_owned())));
        let marked = |version: &str| {
            let mut out = text.clone().into_bytes();
            let marked = mark(&mut out, |line| line.vers == version).unwrap();
            (marked.join(" "), String::from_utf8(out).unwrap())
        };
        assert_eq!(marked("2.0.0"), (String::new(), text.clone()));
        // Yanked already.
        assert_eq!(marked("1.0.0"), (String::new(), text.clone()));
        assert_eq!(marked("1.0.1"), ("1.0.1".to_owned(), text.replace("\"yanked\":false", "\"yanked\":true ")));
        let (gone, without) = marked("1.0.2");
        assert_eq!(
            (gone.as_str(), without.len(), without.trim_end()),
            ("1.0.2", text.len(), text[..text.find("1.0.2").unwrap()].rsplit_once('\n').unwrap().0)
        );
    }
}
