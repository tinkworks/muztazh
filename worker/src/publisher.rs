//! Who published a version of a crate. crates.io's index doesn't say, and its API does: for a version that came from a
//! workflow (trusted publishing) which repository that was of, and for others whose token it was. It is asked only about
//! versions that are held, and only if the list of what is let through names a publisher.

use muztazh_tokens::is_sha256;
use serde::Deserialize;

use crate::cargo::{Line, version};

/// How a Durable Object is asked for the publishers of versions, for an index and for a file, and the header it names them in.
const QUERY: &str = "?by=";
const FIRST: &str = "?by-first=";
pub(crate) const BY: &str = "x-by";
/// Versions asked about in one request to crates.io.
pub(crate) const MOST: usize = 50;
/// Versions of a crate whose publisher is known. Older ones are forgotten: they aren't held any more.
pub(crate) const KEPT: usize = 100;
/// The publisher of a version for which crates.io names none that is known here.
const NOBODY: &str = "-";

/// Publishers by the SHA-256 of the version's file: a version that is deleted and published again is another one, maybe
/// of somebody else. They are `github:OWNER/REPOSITORY` or `user:NUMBER`. The newest are last.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Publishers(Vec<(String, String)>);

impl Publishers {
    pub(crate) fn read(text: &str) -> Publishers {
        let one = |one: &str| one.split_once(' ').map(|(sha256, by)| (sha256.to_owned(), by.to_owned()));
        Publishers(text.split(',').filter_map(one).collect())
    }

    /// Fits a header.
    pub(crate) fn write(&self) -> String {
        self.0.iter().map(|(sha256, by)| format!("{sha256} {by}")).collect::<Vec<_>>().join(",")
    }

    pub(crate) fn of(&self, sha256: &str) -> Option<&str> {
        self.0.iter().find(|(of, _)| of == sha256).map(|(_, by)| by.as_str())
    }

    pub(crate) fn all(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|(_, by)| by.as_str())
    }

    /// Adds those that aren't known yet.
    pub(crate) fn add(&mut self, more: Publishers) {
        for (sha256, by) in more.0 {
            if self.of(&sha256).is_none() {
                self.0.push((sha256, by));
            }
        }
        self.0.drain(..self.0.len().saturating_sub(KEPT));
    }
}

/// Asks for the publishers of these versions of an index, which nobody waits for.
pub(crate) fn query<'a>(lines: impl Iterator<Item = &'a Line>) -> String {
    format!("{QUERY}{}", named(lines))
}

/// Asks for the publisher of this version before others are asked about: its file is waited for.
pub(crate) fn query_first(line: &Line) -> String {
    format!("{FIRST}{}", named(std::iter::once(line)))
}

fn named<'a>(lines: impl Iterator<Item = &'a Line>) -> String {
    // Any other can't be a part of an address.
    let fit = lines.filter(|line| version(&line.vers).is_some_and(|version| version == line.vers));
    let all: Vec<_> = fit.take(KEPT).map(|line| format!("{}:{}", line.vers, line.cksum)).collect();
    all.join(",")
}

/// What `query` or `query_first` asks: versions and their SHA-256s, and whether a file is waited for.
pub(crate) fn wanted(query: &str) -> Option<(Vec<(String, String)>, bool)> {
    let of_index = query.strip_prefix(QUERY).map(|text| (text, false));
    let (text, is_first) = of_index.or_else(|| Some((query.strip_prefix(FIRST)?, true)))?;
    let one = |one: &str| {
        let (number, sha256) = one.split_once(':')?;
        Some((version(number)?, is_sha256(sha256).then(|| sha256.to_owned())?))
    };
    Some((text.split(',').filter_map(one).collect(), is_first))
}

/// Where crates.io's API says who published these versions.
pub(crate) fn address(api: &str, name: &str, wanted: &[(String, String)]) -> String {
    let versions: Vec<_> = wanted.iter().map(|(version, _)| format!("nums%5B%5D={}", version.replace('+', "%2B"))).collect();
    format!("{api}/crates/{name}/versions?{}", versions.join("&"))
}

#[derive(Deserialize)]
struct Answer {
    versions: Vec<Version>,
}

#[derive(Deserialize)]
struct Version {
    checksum: String,
    published_by: Option<User>,
    trustpub_data: Option<Trusted>,
}

#[derive(Deserialize)]
struct User {
    id: u64,
}

/// Of a version that a workflow published. Other providers than GitHub name other things.
#[derive(Deserialize)]
struct Trusted {
    provider: Option<String>,
    repository: Option<String>,
}

impl Version {
    fn by(&self) -> String {
        match (&self.trustpub_data, &self.published_by) {
            (Some(Trusted { provider: Some(provider), repository: Some(repository) }), _)
                if provider == "github" && is_repository(repository) =>
            {
                format!("github:{repository}")
            }
            (None, Some(User { id })) => format!("user:{id}"),
            _ => NOBODY.to_owned(),
        }
    }
}

/// What crates.io's API answered, which has the newest version first.
pub(crate) fn read(text: &[u8]) -> Result<Publishers, String> {
    let Answer { versions } = serde_json::from_slice(text).map_err(|error| error.to_string())?;
    Ok(Publishers(versions.iter().rev().filter(|version| is_sha256(&version.checksum)).map(|v| (v.checksum.clone(), v.by())).collect()))
}

fn is_part(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

fn is_repository(text: &str) -> bool {
    text.split_once('/').is_some_and(|(owner, name)| is_part(owner) && is_part(name))
}

/// A publisher as a line of the list names it: `github:OWNER`, `github:OWNER/REPOSITORY` or `user:NUMBER`. To GitHub names in
/// capitals are the same.
pub(crate) fn publisher(text: &str) -> Option<String> {
    let is_one = match text.split_once(':')? {
        ("github", of) => is_part(of) || is_repository(of),
        ("user", number) => number.parse::<u64>().is_ok_and(|id| id.to_string() == number),
        _ => false,
    };
    is_one.then(|| text.to_ascii_lowercase())
}

/// Whether the publisher that a line names is this one, or has its repository.
pub(crate) fn is_by(line: &str, by: &str) -> bool {
    let by = by.to_ascii_lowercase();
    by.strip_prefix(line).is_some_and(|rest| rest.is_empty() || line.starts_with("github:") && !line.contains('/') && rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sum(of: u8) -> String {
        format!("{of:02x}").repeat(32)
    }

    #[test]
    fn what_crates_io_says_is_read_and_written() {
        let version = |of: u8, more: &str| format!(r#"{{"num":"1.0.0","checksum":"{}",{more}}}"#, sum(of));
        let trusted = |provider: &str, what: &str| {
            format!(r#""published_by":null,"trustpub_data":{{"provider":"{provider}",{what},"run_id":"1","sha":"ab"}}"#)
        };
        let all = [
            version(1, &trusted("github", r#""repository":"Our-Org/a.b""#)),
            version(2, r#""published_by":{"id":42,"login":"x"},"trustpub_data":null"#),
            version(3, r#""published_by":null,"trustpub_data":null"#),
            version(4, &trusted("gitlab", r#""project_path":"our-org/x""#)),
            version(5, &trusted("gitlab", r#""repository":"our-org/x""#)),
            version(6, &trusted("github", r#""repository":"our-org/x,y z""#)),
            version(7, r#""published_by":{"id":42},"trustpub_data":{"provider":"new"}"#),
        ];
        let publishers = read(format!(r#"{{"versions":[{}],"meta":{{}}}}"#, all.join(",")).as_bytes()).unwrap();
        let said: Vec<_> = (1..=8).map(|of| publishers.of(&sum(of)).unwrap_or("unknown").to_owned()).collect();
        assert_eq!(said, ["github:Our-Org/a.b", "user:42", "-", "-", "-", "-", "-", "unknown"]);
        assert_eq!(Publishers::read(&publishers.write()), publishers);
        assert_eq!(Publishers::read(""), Publishers::default());
        assert!(read(b"<html>").is_err() && read(b"{}").is_err());
    }

    #[test]
    fn the_first_answer_stays_and_the_oldest_are_forgotten() {
        let one = |of: u8, by: &str| Publishers(vec![(sum(of), by.to_owned())]);
        let mut all = one(0, "user:1");
        all.add(one(0, "user:2"));
        assert_eq!(all.of(&sum(0)), Some("user:1"));
        for of in 1..=100 {
            all.add(one(of, "-"));
        }
        assert_eq!((all.0.len(), all.of(&sum(0)), all.of(&sum(1))), (KEPT, None, Some("-")));
    }

    #[test]
    fn of_too_many_the_newest_stay() {
        let said = |of: std::ops::Range<u8>| {
            let one = |of| format!(r#"{{"checksum":"{}","published_by":{{"id":{of}}}}}"#, sum(of));
            read(format!(r#"{{"versions":[{}]}}"#, of.rev().map(one).collect::<Vec<_>>().join(",")).as_bytes()).unwrap()
        };
        let mut all = said(0..50);
        all.add(said(50..100));
        all.add(said(100..103));
        assert!((0..3).all(|of| all.of(&sum(of)).is_none()) && (3..103).all(|of| all.of(&sum(of)).is_some()));
        assert_eq!(read(br#"{"versions":[{"checksum":"ab","published_by":{"id":1}}]}"#), Ok(Publishers::default()));
    }

    #[test]
    fn a_question_is_read_as_it_was_written() {
        let line = |version: &str| Line { vers: version.to_owned(), cksum: sum(1), ..Line::default() };
        let lines = [line("1.0.0+abi.2"), line("1.0.1,2"), line("1.0.1-rc.1"), line("../x")];
        let (wanted, is_first) = wanted(&query(lines.iter())).unwrap();
        assert!(!is_first);
        assert_eq!(super::wanted(&query_first(&lines[0])), Some((vec![("1.0.0+abi.2".to_owned(), sum(1))], true)));
        assert_eq!(super::wanted("?now"), None);
        assert_eq!(wanted, ["1.0.0+abi.2", "1.0.1-rc.1"].map(|version| (version.to_owned(), sum(1))));
        assert_eq!(address("https://x", "a", &wanted), "https://x/crates/a/versions?nums%5B%5D=1.0.0%2Babi.2&nums%5B%5D=1.0.1-rc.1");
    }

    #[test]
    fn a_line_names_an_owner_a_repository_or_a_user_and_nobody_else() {
        for bad in [
            "",
            "github:",
            "github:*",
            "github:a*",
            "github:a/",
            "github:a/b/c",
            "user:",
            "user:me",
            "user:+1",
            "user:01",
            "gitlab:a",
            "a",
            "-",
        ] {
            assert_eq!(publisher(bad), None, "{bad}");
        }
        for (line, by, is_it) in [
            ("github:Ours", "github:ours/x", true),
            ("github:ours", "github:Ours/x", true),
            ("github:ours", "github:ours-not/x", false),
            ("github:ours", "github:not/ours", false),
            ("github:ours/x", "github:ours/x", true),
            ("github:ours/x", "github:ours/x-not", false),
            ("user:42", "user:42", true),
            ("user:42", "user:421", false),
            ("user:42", "github:42/x", false),
            ("github:ours", "-", false),
        ] {
            assert_eq!(is_by(&publisher(line).unwrap(), by), is_it, "{line} {by}");
        }
    }
}
