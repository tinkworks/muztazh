//! Who may ask. Each package client sends its token in its own way: cargo as the whole header, npm as `Bearer`, the
//! rest as the password of `Basic`. Only the tokens' SHA-256 are kept. The server and the Worker in front of it both
//! read tokens with this, so that they never disagree about one.

pub mod date;

use std::collections::HashMap;

use sha2::{Digest as _, Sha256};

/// Where the Worker gets the list of tokens from the server.
pub const LIST: &str = "/tokens";
/// The header that says when the server made that list, in seconds since 1970. `Date` won't do: a cache may set its own.
pub const MADE: &str = "x-muztazh-made";
/// The header in which the Worker names whose request it passes on, by the SHA-256 of its token.
pub const ON_BEHALF: &str = "x-muztazh-token";
/// How a refusal asks for a token, in the way each client understands: cargo reads its own scheme, the rest `Basic`.
pub const ASK_FOR_TOKEN: [&str; 2] = ["Cargo", "Basic realm=\"muztazh\""];

struct Client {
    name: String,
    /// The last day its token is good, since 1970.
    until: u64,
}

/// Clients by the SHA-256 of their token.
#[derive(Default)]
pub struct Tokens(HashMap<String, Client>);

/// Whose token a request has.
#[derive(Debug, PartialEq, Eq)]
pub enum Who<'a> {
    Client(&'a str),
    /// It was this one's, until that day.
    Ended(&'a str, u64),
    Unknown,
}

impl Tokens {
    /// A line for each client, `name sha256 last-day`; `#` starts a comment.
    pub fn parse(text: &str) -> Result<Tokens, String> {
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

    /// Whose token has this SHA-256. Looked up by hash, so the time it takes says nothing about how much of a token was
    /// right.
    pub fn who(&self, sha256: &str, today: u64) -> Who<'_> {
        match self.0.get(sha256) {
            Some(client) if today > client.until => Who::Ended(&client.name, client.until),
            Some(client) => Who::Client(&client.name),
            None => Who::Unknown,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether this client has a token, ended or not.
    pub fn has(&self, name: &str) -> bool {
        self.0.values().any(|client| client.name == name)
    }

    /// Every client's name and last day.
    pub fn clients(&self) -> impl Iterator<Item = (&str, u64)> {
        self.0.values().map(|client| (client.name.as_str(), client.until))
    }

    /// The lines of all but one client, for `parse`, with `-` for every name.
    pub fn nameless_without(&self, name: &str) -> String {
        let others = self.0.iter().filter(|(_, client)| client.name != name);
        let mut lines: Vec<_> = others.map(|(sha256, client)| format!("- {sha256} {}\n", date::write(client.until))).collect();
        lines.sort();
        lines.concat()
    }
}

impl Who<'_> {
    /// What to tell who is refused. `None` when it isn't.
    pub fn refusal(&self) -> Option<String> {
        match self {
            Who::Client(_) => None,
            Who::Ended("-", until) => Some(format!("this token was good until {}\n", date::write(*until))),
            Who::Ended(name, until) => Some(format!("the token of {name} was good until {}\n", date::write(*until))),
            Who::Unknown => Some("a token is needed\n".to_owned()),
        }
    }
}

/// The SHA-256 of the token in an `Authorization` header.
pub fn asked_with(header: &str) -> Option<String> {
    token(header).map(|token| sha256(&token))
}

pub fn sha256(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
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

pub fn words(line: &str) -> Vec<&str> {
    line.split('#').next().unwrap_or("").split_whitespace().collect()
}

/// `tinkworks/muztazh`, `jasons-laptop`: nothing that a line of the file or of the log could be broken with.
pub fn is_name(name: &str) -> bool {
    (1..=100).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b))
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
    fn a_token_in_each_clients_way() {
        let sum = sha256("tea:pot");
        let tokens = Tokens::parse(&format!("# who\nci {sum} 1970-01-11 # CI\n\n")).unwrap();
        let who = |header: &str, today| asked_with(header).map_or(Who::Unknown, |sum| tokens.who(&sum, today));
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
    fn base64_of_rfc_4648() {
        for (text, want) in [("", ""), ("Zg==", "f"), ("Zm9v", "foo"), ("Zm9vYmFy", "foobar")] {
            assert_eq!(base64(text).as_deref(), Some(want.as_bytes()));
        }
        for bad in ["Z", "Zg", "Zg=", "Z===", "Zm9*"] {
            assert_eq!(base64(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_list_for_the_worker_names_nobody_and_leaves_its_own_token_out() {
        let line = |name: &str| format!("{name} {} 2027-01-01\n", sha256(name));
        let list = Tokens::parse(&["a/b", "edge", "c"].map(line).concat()).unwrap().nameless_without("edge");
        assert!(list.lines().all(|line| line.starts_with("- ")), "{list}");
        let list = Tokens::parse(&list).unwrap();
        assert_eq!(["a/b", "edge", "c"].map(|name| list.who(&sha256(name), 0)), [Who::Client("-"), Who::Unknown, Who::Client("-")]);
        let refusal = list.who(&sha256("c"), 99_999).refusal();
        assert_eq!(refusal.as_deref(), Some("this token was good until 2027-01-01\n"));
    }
}
