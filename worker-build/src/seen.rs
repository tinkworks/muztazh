//! What a version did, as `wrangler tail` tells it.

use serde_json::Value;

/// How a request may end: answered, or left by its client.
const FINE: [&str; 3] = ["ok", "canceled", "responseStreamDisconnected"];
/// What the Worker answers to somebody without a token: 401, and 405 to a method that it doesn't have.
const TO_ANYBODY: [u64; 2] = [401, 405];
/// Where anybody gets an answer, and where a job gets its token.
const HEALTH: &str = "/healthz";
const TOKEN: &str = "/token";

/// The types of events that `wrangler.rs` adds: when the connection was lost, and when nothing more comes.
pub(crate) const GAP: &str = "gap";
pub(crate) const END: &str = "end";

#[derive(Debug, PartialEq)]
pub(crate) enum Seen {
    /// One request, of a client or of the Worker to itself.
    Request(Request),
    /// From here on more happens than is told.
    Part,
    /// And from here on all is told again.
    Whole,
    /// For a while nothing was told.
    Gap,
    /// Nothing more will be told.
    End,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Request {
    /// As it was asked for, from the first `/` on.
    pub(crate) path: String,
    pub(crate) status: Option<u64>,
    /// Whether a client with a token asked. Anybody can send the others.
    pub(crate) is_client: bool,
    pub(crate) wrong: Option<String>,
}

impl Seen {
    /// Returns nothing for another version's.
    pub(crate) fn read(event: &Value, version: &str) -> Option<Seen> {
        match event["event"]["type"].as_str() {
            Some("overload") => return Some(Seen::Part),
            Some("overload-stop") => return Some(Seen::Whole),
            Some(GAP) => return Some(Seen::Gap),
            Some(END) => return Some(Seen::End),
            _ => {}
        }
        if event["scriptVersion"]["id"] != version {
            return None;
        }
        let (url, status) = (event["event"]["request"]["url"].as_str().unwrap_or_default(), event["event"]["response"]["status"].as_u64());
        let path = url.split_once("://").and_then(|(_, rest)| rest.find('/').map(|at| &rest[at..])).unwrap_or(url);
        let asked = path.split('?').next().unwrap_or_default();
        let is_outer = event["entrypoint"].is_null() && event["executionModel"] == "stateless";
        let is_client = is_outer && status.is_some_and(|status| !TO_ANYBODY.contains(&status)) && asked != HEALTH && asked != TOKEN;
        // Anybody can bring that about, with two made-up proofs: GitHub is asked for its keys once in a while only.
        let is_made_up = asked == TOKEN && status == Some(503);
        let wrong = wrong(event, status, is_made_up).map(|why| printable(&format!("{why} ({path})")));
        Some(Seen::Request(Request { path: path.to_owned(), status, is_client, wrong }))
    }
}

fn wrong(event: &Value, status: Option<u64>, is_made_up: bool) -> Option<String> {
    let list = |name: &str| event[name].as_array().cloned().unwrap_or_default();
    if let Some(one) = list("exceptions").first() {
        return Some(format!("{}: {}", one["name"], one["message"]));
    }
    let outcome = event["outcome"].as_str().unwrap_or("nothing about its end");
    if !FINE.contains(&outcome) {
        return Some(outcome.to_owned());
    }
    if is_made_up {
        return None;
    }
    if let Some(one) = list("logs").iter().find(|one| one["level"] == "error") {
        return Some(format!("said {}", one["message"]));
    }
    status.filter(|status| *status >= 500).map(|status| format!("answered {status}"))
}

/// It goes to a terminal, and a client chose some of it.
fn printable(text: &str) -> String {
    let one = |char: char| if matches!(char, '"' | '\'' | '\\') { char.to_string() } else { char.escape_debug().to_string() };
    text.chars().map(one).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;

    use super::*;

    pub(crate) fn event(path: &str, status: u16) -> Value {
        json!({
            "outcome": "ok", "scriptName": "muztazh", "exceptions": [], "logs": [{"level": "log", "message": ["GET"]}],
            "entrypoint": null, "executionModel": "stateless", "scriptVersion": {"id": "new"},
            "event": {"request": {"url": format!("https://muztazh.example{path}"), "method": "GET"}, "response": {"status": status}}
        })
    }

    fn with(name: &str, value: Value) -> Value {
        let mut event = event("/cargo/index/se/rd/serde", 200);
        event[name] = value;
        event
    }

    fn request(event: &Value) -> Request {
        match Seen::read(event, "new") {
            Some(Seen::Request(request)) => request,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_requests_with_a_token_count() {
        for (path, status) in [("/cargo/index/se/rd/serde", 200), ("/cargo/index/no/ne/none", 404), ("/", 404)] {
            assert!(request(&event(path, status)).is_client, "{path}");
        }
        for (path, status) in [("/cargo/index/se/rd/serde", 401), ("/x", 405), ("/healthz", 200), ("/healthz?x=/", 200), ("/token", 200)] {
            assert!(!request(&event(path, status)).is_client, "{path}");
        }
        assert!(!request(&with("entrypoint", json!("Packages"))).is_client);
        assert!(!request(&with("executionModel", json!("durableObject"))).is_client);
        assert_eq!(request(&event("/healthz?deploy=1", 200)).path, "/healthz?deploy=1");
    }

    #[test]
    fn another_version_isnt_seen_and_what_is_left_out_is() {
        assert_eq!(Seen::read(&event("/healthz", 200), "old"), None);
        assert_eq!(Seen::read(&json!({}), "new"), None);
        for (name, seen) in [("overload", Seen::Part), ("overload-stop", Seen::Whole), (GAP, Seen::Gap), (END, Seen::End)] {
            let event = json!({"event": {"type": name, "message": "Tail is currently in sampling mode"}});
            assert_eq!(Seen::read(&event, "new"), Some(seen));
        }
    }

    #[test]
    fn what_went_wrong_is_seen_wherever_it_did() {
        let wrong = |event: &Value| request(event).wrong;
        for fine in [200, 304, 401, 403, 404] {
            assert_eq!(wrong(&event("/x", fine)), None);
        }
        for outcome in ["canceled", "responseStreamDisconnected"] {
            assert_eq!(wrong(&with("outcome", json!(outcome))), None);
        }
        let all = [
            event("/x", 500),
            event("/x", 502),
            event("/token", 500),
            with("outcome", json!("exceededCpu")),
            with("outcome", json!("exception")),
            with("outcome", Value::Null),
            with("exceptions", json!([{"name": "Error", "message": "gone"}])),
            with("logs", json!([{"level": "log", "message": ["GET"]}, {"level": "error", "message": ["R2: no answer"]}])),
        ];
        for event in all {
            assert!(wrong(&event).is_some(), "{event}");
        }
    }

    #[test]
    fn made_up_proofs_end_no_deploy() {
        let mut keys = event("/token", 503);
        keys["logs"] = json!([{"level": "error", "message": ["GitHub's keys were asked for a moment ago"]}]);
        assert_eq!(request(&keys).wrong, None);
        keys["exceptions"] = json!([{"name": "Error", "message": "gone"}]);
        assert!(request(&keys).wrong.is_some());
    }

    #[test]
    fn what_a_client_chose_does_nothing_to_a_terminal() {
        let said = request(&with("logs", json!([{"level": "error", "message": ["a\u{9b}31m\u{202e}b \"c\""]}]))).wrong.unwrap();
        assert!(said.contains("\\u{9b}31m\\u{202e}b") && said.chars().all(|char| char.is_ascii_graphic() || char == ' '), "{said}");
    }
}
