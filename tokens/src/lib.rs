//! Who may ask. Each package client sends its token in its own way: cargo as the whole header, npm as `Bearer`, the
//! rest as the password of `Basic`. Only the tokens' SHA-256 are kept. The Worker reads the list that
//! the command line writes.

pub mod date;

use std::collections::HashMap;

use sha2::{Digest as _, Sha256};

/// How a refusal asks for a token, in the way each client understands: cargo reads its own scheme, the rest `Basic`.
pub const ASK_FOR_TOKEN: [&str; 2] = ["Cargo", "Basic realm=\"muztazh\""];

/// The names of clients that only ask for the tokens of their own jobs begin with this: `issuer/mek`.
const ISSUER: &str = "issuer/";

struct Client {
    name: String,
    /// The last day its token is good, since 1970.
    until: u64,
}

/// Who may ask.
#[derive(Default)]
pub struct Tokens {
    /// By the SHA-256 of their token.
    clients: HashMap<String, Client>,
    repositories: Vec<Repository>,
}

/// One on GitHub, or all of an owner's: each job of their Actions gets a token of its own.
struct Repository {
    /// GitHub's number for the owner. A name that is given up can be somebody else's later.
    owner: u64,
    /// `tinkworks/mek`, or `tinkworks/*`.
    name: String,
}

/// Whose token a request has.
#[derive(Debug, PartialEq, Eq)]
pub enum Who<'a> {
    Client(&'a str),
    /// It was this one's, until that day.
    Ended(&'a str, u64),
    Unknown,
}

impl Tokens {
    /// A line for each client, `name sha256 last-day`, and for each repository whose jobs get tokens, `github owner's-number
    /// owner/name`; `#` starts a comment.
    pub fn parse(text: &str) -> Result<Tokens, String> {
        let mut tokens = Tokens::default();
        for (at, line) in text.lines().enumerate() {
            match words(line)[..] {
                [] => {}
                [name, sha256, until] if is_name(name) && is_sha256(sha256) => {
                    let until = date::read(until).ok_or_else(|| format!("line {}: its last word is no day, as 2027-03-31", at + 1))?;
                    if tokens.clients.insert(sha256.to_owned(), Client { name: name.to_owned(), until }).is_some() {
                        return Err(format!("line {}: the token of {name} is another's too", at + 1));
                    }
                }
                ["github", owner, name] if is_repository(name) => {
                    let owner = owner.parse().map_err(|_| format!("line {}: its second word is no owner's number", at + 1))?;
                    tokens.repositories.push(Repository { owner, name: name.to_owned() });
                }
                // Without the line: it may hold a token.
                _ => return Err(format!("line {}: neither `name sha256 last-day` nor `github number owner/name`", at + 1)),
            }
        }
        Ok(tokens)
    }

    /// Whose token has this SHA-256. Looked up by hash, so the time it takes says nothing about how much of a token was
    /// right.
    pub fn who(&self, sha256: &str, today: u64) -> Who<'_> {
        match self.clients.get(sha256) {
            Some(client) if today > client.until => Who::Ended(&client.name, client.until),
            Some(client) => Who::Client(&client.name),
            None => Who::Unknown,
        }
    }

    /// Whether this one, as `issuer` names it, may give its jobs tokens today.
    pub fn has_issuer(&self, name: &str, today: u64) -> bool {
        self.clients.values().any(|client| issuer(&client.name) == Some(name) && today <= client.until)
    }

    /// The last day of an issuer's own token.
    pub fn issuers_last_day(&self, name: &str) -> Option<u64> {
        self.clients.values().find(|client| issuer(&client.name) == Some(name)).map(|client| client.until)
    }

    /// Whether jobs of this repository on GitHub get a token. `owner`: if GitHub just said whose it is.
    pub fn has_repository(&self, name: &str, owner: Option<u64>) -> bool {
        self.repositories.iter().any(|known| owner.is_none_or(|owner| owner == known.owner) && known.covers(name))
    }

    /// The names of the repositories whose jobs get a token, as the file has them.
    pub fn repositories(&self) -> impl Iterator<Item = &str> {
        self.repositories.iter().map(|known| known.name.as_str())
    }

    /// Every client's name and last day.
    pub fn clients(&self) -> impl Iterator<Item = (&str, u64)> {
        self.clients.values().map(|client| (client.name.as_str(), client.until))
    }
}

impl Repository {
    /// GitHub doesn't tell capital letters from small ones.
    fn covers(&self, name: &str) -> bool {
        match (self.name.split_once('/'), name.split_once('/')) {
            (Some((owner, "*")), Some((of, _))) => owner.eq_ignore_ascii_case(of),
            _ => self.name.eq_ignore_ascii_case(name),
        }
    }
}

impl Who<'_> {
    /// What to tell who is refused. `None` when it isn't.
    pub fn refusal(&self) -> Option<String> {
        match self {
            Who::Client(_) => None,
            Who::Ended(name, until) => Some(format!("the token of {name} was good until {}\n", date::write(*until))),
            Who::Unknown => Some("a token is needed\n".to_owned()),
        }
    }
}

/// Who gives its own jobs tokens, if a client's name is of one that does: `mek` for `issuer/mek`. It can be empty:
/// that client gets no files either.
pub fn issuer(client: &str) -> Option<&str> {
    client.strip_prefix(ISSUER)
}

pub fn sha256(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

/// The token in an `Authorization` header.
pub fn token(header: &str) -> Option<String> {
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

pub fn words(line: &str) -> Vec<&str> {
    line.split('#').next().unwrap_or("").split_whitespace().collect()
}

/// Whether a name looks like an issuer's and isn't one, so that its client would get files: `Issuer/mek`. Or it has no name.
pub fn is_nearly_issuer(name: &str) -> bool {
    let first = name.split('/').next().unwrap_or_default();
    first.eq_ignore_ascii_case("issuer") && issuer(name).is_none_or(str::is_empty)
}

/// `tinkworks/muztazh`, `jasons-laptop`: nothing that a line of the file or of the log could be broken with.
pub fn is_name(name: &str) -> bool {
    (1..=100).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
}

/// `owner/name`, or `owner/*` for all of an owner's.
fn is_repository(name: &str) -> bool {
    name.split_once('/').is_some_and(|(owner, of)| is_name(owner) && (of == "*" || is_name(of) && !of.contains('/')))
}

/// Whether a line of the file is this client's.
pub fn is_line_of(line: &str, name: &str) -> bool {
    matches!(words(line)[..], [first, sha256, _] if first == name && is_sha256(sha256))
}

/// RFC 4648 base64, with its padding.
pub fn base64(text: &str) -> Option<Vec<u8>> {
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

pub fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut text, b| {
        let _ = write!(text, "{b:02x}");
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_issuer_is_a_client_with_such_a_name_until_its_last_day() {
        let list = format!("issuer/mek {} 1970-01-11\nmek {} 1970-01-31\nissuer/ {} 1970-01-31", sha256("a"), sha256("b"), sha256("c"));
        let tokens = Tokens::parse(&list).unwrap();
        assert_eq!([10, 11].map(|today| tokens.has_issuer("mek", today)), [true, false]);
        assert!(!tokens.has_issuer("issuer/mek", 1) && !tokens.has_issuer("cup", 1));
        assert_eq!(["issuer/mek", "mek", "issuer/", "an-issuer/mek"].map(issuer), [Some("mek"), None, Some(""), None]);
        let nearly = ["issuer/", "issuer", "Issuer/mek", "issuer/mek", "issuers/mek", "mek/issuer"].map(is_nearly_issuer);
        assert_eq!(nearly, [true, true, true, false, false, false]);
    }

    #[test]
    fn a_token_in_each_clients_way() {
        let sum = sha256("tea:pot");
        let tokens = Tokens::parse(&format!("# who\nci {sum} 1970-01-11 # CI\n\n")).unwrap();
        let who = |header: &str, today| token(header).map_or(Who::Unknown, |token| tokens.who(&sha256(&token), today));
        // `printf 'ci:tea:pot' | base64`
        for good in ["tea:pot", "Bearer tea:pot", "bearer tea:pot", "Basic Y2k6dGVhOnBvdA=="] {
            assert_eq!(who(good, 10), Who::Client("ci"), "{good}");
        }
        for bad in ["", "tea", "Bearer ", "Bearer tea", "Basic tea:pot", "Basic Y2k=", "Digest tea:pot", &sum] {
            assert_eq!(who(bad, 10), Who::Unknown, "{bad}");
        }
        assert_eq!(who("tea:pot", 11), Who::Ended("ci", 10));
    }

    #[test]
    fn a_broken_file_is_an_error_that_doesnt_show_the_line() {
        let sum = sha256("a");
        let twice = format!("a {sum} 2027-01-01\nb {sum} 2027-01-01");
        for bad in ["ci hunter2", "ci", &twice, &format!("a {sum}"), &format!("a {sum} hunter2"), &format!("a:b {sum} 2027-01-01")] {
            let error = Tokens::parse(bad).err().expect(bad);
            assert!(!error.contains("hunter2"), "{error}");
        }
    }

    #[test]
    fn jobs_of_these_repositories_get_a_token() {
        let tokens = Tokens::parse("github 7 tea/pot\ngithub 8 cups/* # all\n").unwrap();
        assert_eq!(tokens.repositories().collect::<Vec<_>>(), ["tea/pot", "cups/*"]);
        for (name, owner, want) in [
            ("tea/pot", 7, true),
            ("Tea/Pot", 7, true),
            ("cups/any", 8, true),
            // Whoever has the name now isn't who was meant.
            ("tea/pot", 9, false),
            ("cups/any", 7, false),
            ("tea/pots", 7, false),
            ("tea/*", 7, false),
            ("cupsx/any", 8, false),
            ("cups", 8, false),
        ] {
            assert_eq!(tokens.has_repository(name, Some(owner)), want, "{name} {owner}");
        }
        assert!(tokens.has_repository("tea/pot", None) && !tokens.has_repository("tea/cup", None));
        for bad in
            ["github tea/pot", "github x tea/pot", "github 7 tea", "github 7 */pot", "github 7 */*", "github 7 tea/p*", "github 7 a/b/c"]
        {
            assert!(Tokens::parse(bad).is_err(), "{bad}");
        }
        // A client may have that name.
        let line = format!("github {} 2027-01-01", sha256("a"));
        assert!(Tokens::parse(&line).is_ok() && is_line_of(&line, "github") && !is_line_of("github 7 tea/pot", "github"));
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
