//! Whether muztazh can be used: a client that is set up for it asks nobody else, so it must not be when muztazh is down.

use std::time::Duration;

use ureq::Agent;
use ureq::http::Response;

/// For one request, from the name's lookup to the last byte.
const WAIT: Duration = Duration::from_secs(5);
/// How often each is asked. One lost packet shouldn't send a build elsewhere.
const TRIES: usize = 2;

pub(crate) enum Health {
    Well,
    /// Why it can't be used now.
    Down(String),
}

/// What asks an address, for a short time only. It never goes where an answer sends it, or a token would go there too.
pub(crate) fn agent(url: &str) -> Agent {
    let mut config = Agent::config_builder().timeout_global(Some(WAIT)).max_redirects(0).http_status_as_error(false);
    if url.starts_with("http://") {
        // It is on this machine. A proxy would get the token in the clear.
        config = config.proxy(None);
    }
    config.build().new_agent()
}

/// What `once` ends with, tried again if that is an error.
pub(crate) fn twice<T>(once: impl Fn() -> Result<T, String>) -> Result<T, String> {
    (1..TRIES).fold(once(), |last, _| last.or_else(|_| once()))
}

/// Asks whether it is there, and then for something small that needs a token. An error if it doesn't take the token:
/// that doesn't get better by itself, as an outage does.
pub(crate) fn ask(url: &str, token: &str) -> Result<Health, String> {
    let agent = agent(url);
    // The page of a network that wants a login first is a 200 too.
    if let Err(why) = tried(&agent, &format!("{url}/healthz"), None, |status, body| status == 200 && body == "ok\n") {
        return Ok(Health::Down(why));
    }
    let is_answer = |status, body: &str| match status {
        200 => body.starts_with('{'),
        401 => true,
        // It has no list of tokens now.
        503 => body.starts_with("muztazh"),
        _ => false,
    };
    match tried(&agent, &format!("{url}/cargo/index/config.json"), Some(token), is_answer) {
        Ok(401) => Err(format!("{url} doesn't take the token in MUZTAZH_TOKEN")),
        Ok(503) => Ok(Health::Down(format!("{url} can't check tokens now"))),
        Ok(_) => Ok(Health::Well),
        Err(why) => Ok(Health::Down(why)),
    }
}

/// The status, if `is_good`.
fn tried(agent: &Agent, url: &str, token: Option<&str>, is_good: impl Fn(u16, &str) -> bool) -> Result<u16, String> {
    twice(|| {
        let mut request = agent.get(url);
        if let Some(token) = token {
            request = request.header("authorization", token);
        }
        let mut response: Response<_> = request.call().map_err(|error| format!("{url}: {error}"))?;
        let status = response.status().as_u16();
        let body = response.body_mut().with_config().limit(10_000).read_to_string().unwrap_or_default();
        if is_good(status, &body) { Ok(status) } else { Err(format!("{url}: an answer {status} that isn't muztazh's")) }
    })
}
