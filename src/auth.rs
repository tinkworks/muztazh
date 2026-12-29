//! Who may ask. Each package client sends its token in its own way: cargo as the whole header, npm as `Bearer`, the
//! rest as the password of `Basic`. The server keeps only the tokens' SHA-256.

use std::collections::HashMap;
use std::path::Path;

use sha2::{Digest as _, Sha256};

use crate::store::{hex, is_sha256};

/// Clients by the SHA-256 of their token.
pub(crate) struct Tokens(HashMap<String, String>);

impl Tokens {
    pub(crate) fn read(path: &Path) -> Result<Tokens, String> {
        let text = std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
        Tokens::parse(&text).map_err(|error| format!("{}: {error}", path.display()))
    }

    /// A line for each client, `name sha256`; `#` starts a comment. No line at all is a mistake: nobody could ask.
    fn parse(text: &str) -> Result<Tokens, String> {
        let mut tokens = HashMap::new();
        for (at, line) in text.lines().enumerate() {
            let words: Vec<&str> = line.split('#').next().unwrap_or("").split_whitespace().collect();
            match words[..] {
                [] => {}
                [name, sha256] if is_sha256(sha256) => {
                    if tokens.insert(sha256.to_owned(), name.to_owned()).is_some() {
                        return Err(format!("line {}: the token of {name} is another's too", at + 1));
                    }
                }
                // Without the line: it may hold a token.
                _ => return Err(format!("line {}: not `name sha256`", at + 1)),
            }
        }
        if tokens.is_empty() { Err("no tokens".to_owned()) } else { Ok(Tokens(tokens)) }
    }

    /// The client whose token an `Authorization` header holds.
    pub(crate) fn client(&self, header: &str) -> Option<&str> {
        let token = match header.split_once(' ') {
            Some((scheme, token)) if scheme.eq_ignore_ascii_case("bearer") => token.trim().to_owned(),
            Some((scheme, both)) if scheme.eq_ignore_ascii_case("basic") => {
                let both = String::from_utf8(base64(both.trim())?).ok()?;
                both.split_once(':')?.1.to_owned()
            }
            Some(_) => return None,
            None => header.to_owned(),
        };
        // Looked up by hash, so the time it takes says nothing about how much of a token was right.
        self.0.get(&hex(&Sha256::digest(token.as_bytes()))).map(String::as_str)
    }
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
        let tokens = Tokens::parse(&format!("# who\nci {sum} # CI\n\n")).unwrap();
        // `printf 'ci:tea:pot' | base64`
        for good in ["tea:pot", "Bearer tea:pot", "bearer tea:pot", "Basic Y2k6dGVhOnBvdA=="] {
            assert_eq!(tokens.client(good), Some("ci"), "{good}");
        }
        for bad in ["", "tea", "Bearer ", "Bearer tea", "Basic tea:pot", "Basic Y2k=", "Digest tea:pot", &sum] {
            assert_eq!(tokens.client(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_broken_file_is_an_error_that_doesnt_show_the_line() {
        let sum = hex(&Sha256::digest(b"a"));
        for bad in ["", "# nobody\n", "ci hunter2", "ci", &format!("a {sum}\nb {sum}"), &format!("a {sum} b")] {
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
}
