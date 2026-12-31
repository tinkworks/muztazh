//! A token for this job of GitHub Actions, so that its repository keeps none: GitHub gives a job that may ask for it a
//! proof of whose it is, and muztazh a token for that.

use std::io::Write as _;

use ureq::http::{Request, Response};
use ureq::{Agent, Body};

use crate::health::{agent, twice};
use crate::setup;

/// Where GitHub tells a job, and only one with `id-token: write`, where to ask for a proof, and with what.
const ASK: &str = "ACTIONS_ID_TOKEN_REQUEST_URL";
const WITH: &str = "ACTIONS_ID_TOKEN_REQUEST_TOKEN";
/// The file whose lines are in the environment of the job's next steps.
const NEXT_STEPS: &str = "GITHUB_ENV";

fn set(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// Whether this is a job that can get one.
pub(crate) fn is_one() -> bool {
    [ASK, WITH, NEXT_STEPS].iter().all(|name| set(name).is_some())
}

pub(crate) enum Got {
    Token(String),
    /// Why there is none now.
    Down(String),
}

/// Asks for a token, and gives it to the job's next steps. An error if muztazh gives this job none: that doesn't get
/// better by itself.
pub(crate) fn token(url: &str) -> Result<Got, String> {
    let (ask, with) = (set(ASK).unwrap_or_default(), set(WITH).unwrap_or_default());
    // Only for this muztazh: another one that got the proof couldn't use it here.
    let (and, here) = (if ask.contains('?') { '&' } else { '?' }, origin(url));
    let proof = match proof(&format!("{ask}{and}audience={here}"), &with) {
        Ok(proof) => proof,
        Err(why) => return Ok(Got::Down(format!("GitHub gives no proof of whose job this is: {why}"))),
    };
    let to = format!("{url}/token");
    let (status, text) = match twice(|| said(&agent(url), Request::post(&to), &proof)) {
        Ok(said) => said,
        Err(why) => return Ok(Got::Down(format!("{to}: {why}"))),
    };
    let text = text.trim();
    match status {
        200 if text.starts_with("mzj_") => {
            let token = setup::token(text).map_err(|_| format!("{to}: what it gave is no token"))?;
            // GitHub takes this line out of the log, and the token out of every later one.
            println!("::add-mask::{token}");
            let mut file = std::fs::OpenOptions::new().append(true).open(set(NEXT_STEPS).unwrap_or_default());
            let written = file.as_mut().map(|file| file.write_all(format!("MUZTAZH_TOKEN={token}\n").as_bytes()));
            if !matches!(written, Ok(Ok(()))) {
                return Err(format!("the file in {NEXT_STEPS} can't be written, so the next steps would have no token"));
            }
            Ok(Got::Token(token.to_owned()))
        }
        401 | 403 => {
            let why: String = text.chars().filter(|c| !c.is_control()).take(300).collect();
            Err(format!("{url} gives this job no token: {why}"))
        }
        503 if text.starts_with("muztazh") => Ok(Got::Down(format!("{url} can't check tokens now"))),
        status => Ok(Got::Down(format!("{to}: an answer {status} that is no token"))),
    }
}

/// The address as the Worker knows it: without a path, in small letters, and without the port that everybody uses.
fn origin(url: &str) -> String {
    let url = url.to_ascii_lowercase();
    let (scheme, rest) = url.split_once("://").unwrap_or(("https", &url));
    let host = rest.split('/').next().unwrap_or_default();
    let port = if scheme == "https" { ":443" } else { ":80" };
    format!("{scheme}://{}", host.strip_suffix(port).unwrap_or(host))
}

/// GitHub's answer is `{"value": "…"}`, among other things.
fn proof(url: &str, with: &str) -> Result<String, String> {
    let (status, text) = twice(|| said(&agent(url), Request::get(url), with))?;
    let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    match json["value"].as_str() {
        Some(proof) if status == 200 && setup::token(proof).is_ok() => Ok(proof.to_owned()),
        _ => Err(format!("an answer {status} without one")),
    }
}

/// The status and the text of an answer. An error names no address: GitHub's is the job's own.
fn said(agent: &Agent, request: ureq::http::request::Builder, token: &str) -> Result<(u16, String), String> {
    let request = request.header("authorization", format!("Bearer {token}")).body(()).map_err(|error| error.to_string())?;
    let mut response: Response<Body> = agent.run(request).map_err(|error| error.to_string())?;
    let text = response.body_mut().with_config().limit(100_000).read_to_string().unwrap_or_default();
    Ok((response.status().as_u16(), text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proof_is_for_the_address_as_the_worker_knows_it() {
        for (url, here) in [
            ("https://a.example.com", "https://a.example.com"),
            ("https://A.Example.com:443", "https://a.example.com"),
            ("https://a.example.com:8443/b", "https://a.example.com:8443"),
            ("http://127.0.0.1:80", "http://127.0.0.1"),
            ("http://[::1]:8080", "http://[::1]:8080"),
        ] {
            assert_eq!(origin(url), here);
        }
    }
}
