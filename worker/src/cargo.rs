//! Rust crates: the sparse index (<https://doc.rust-lang.org/cargo/reference/registry-index.html>) and the crate files.
//!
//! cargo names a file's SHA-256 in the address, from the index it has. So a file is fetched only for a hash that it then
//! has to have, and the address is good for ever. Others, like Bazel, name only the version, as `static.crates.io` does:
//! for them the hash is looked up in the index here.

use muztazh_tokens::is_sha256;
use serde::Deserialize;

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
#[derive(Deserialize)]
struct Line {
    name: String,
    vers: String,
    cksum: String,
}

/// Whether crates.io could have a crate of this name.
fn is_name(name: &str) -> bool {
    name.len() <= 64
        && name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A version in an address, where some clients escape the `+` of `1.0.0+abi.2`.
fn version(text: &str) -> Option<String> {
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

pub(crate) fn check(text: &[u8], lower: &str) -> Result<(), String> {
    lines(text, lower).map(|_| ())
}

/// The SHA-256 that an index file has for a version. By the exact name: `Serde` is no crate, though its index file is
/// found.
pub(crate) fn sha256(text: &[u8], name: &str, version: &str) -> Result<Option<String>, String> {
    let lines = lines(text, &name.to_ascii_lowercase())?;
    Ok(lines.into_iter().find(|line| line.name == name && line.vers == version).map(|line| line.cksum))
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
        assert_eq!(check(good.as_bytes(), "ab"), Ok(()));
        assert_eq!(sha256(good.as_bytes(), "Ab", "1.0.0"), Ok(Some(sum.clone())));
        for (name, version) in [("ab", "1.0.0"), ("Ab", "1.0.1")] {
            assert_eq!(sha256(good.as_bytes(), name, version), Ok(None));
        }
        for bad in ["", "<html></html>", "{}", &line("cd", &sum), &line("ab", "short")] {
            assert!(check(bad.as_bytes(), "ab").is_err(), "{bad}");
        }
    }
}
