//! What a version did, as `wrangler tail` tells it.

use serde_json::Value;

/// How a request may end: answered, or left by its client.
const FINE: [&str; 3] = ["ok", "canceled", "responseStreamDisconnected"];

/// One request, of a client or of the Worker to itself.
#[derive(Debug, PartialEq)]
pub(crate) struct Seen {
    /// Whether a client with a token asked. Anybody can send the others.
    pub(crate) is_client: bool,
    pub(crate) wrong: Option<String>,
}

impl Seen {
    /// Returns nothing for another version's.
    pub(crate) fn read(event: &Value, version: &str) -> Option<Seen> {
        if event["scriptVersion"]["id"] != version {
            return None;
        }
        let (request, status) = (&event["event"]["request"], event["event"]["response"]["status"].as_u64());
        let url = request["url"].as_str().unwrap_or_default();
        let is_outer = event["entrypoint"].is_null() && event["executionModel"] == "stateless";
        let is_client = is_outer && status.is_some_and(|status| status != 401) && !url.ends_with("/healthz");
        Some(Seen { is_client, wrong: wrong(event, status).map(|why| format!("{why} ({url})")) })
    }
}

fn wrong(event: &Value, status: Option<u64>) -> Option<String> {
    let list = |name: &str| event[name].as_array().cloned().unwrap_or_default();
    if let Some(one) = list("exceptions").first() {
        return Some(format!("{}: {}", one["name"], one["message"]));
    }
    if let Some(one) = list("logs").iter().find(|one| one["level"] == "error") {
        return Some(format!("said {}", one["message"]));
    }
    let outcome = event["outcome"].as_str().unwrap_or("nothing about its end");
    if !FINE.contains(&outcome) {
        return Some(outcome.to_owned());
    }
    status.filter(|status| *status >= 500).map(|status| format!("answered {status}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn event(path: &str, status: u16) -> Value {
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

    #[test]
    fn only_requests_with_a_token_count() {
        let is_client = |event: &Value| Seen::read(event, "new").unwrap().is_client;
        assert!(is_client(&event("/cargo/index/se/rd/serde", 200)) && is_client(&event("/cargo/index/no/ne/none", 404)));
        assert!(!is_client(&event("/cargo/index/se/rd/serde", 401)) && !is_client(&event("/healthz", 200)));
        assert!(!is_client(&with("entrypoint", json!("Packages"))) && !is_client(&with("executionModel", json!("durableObject"))));
        assert_eq!(Seen::read(&event("/healthz", 200), "old"), None);
        assert_eq!(Seen::read(&json!({}), "new"), None);
    }

    #[test]
    fn what_went_wrong_is_seen_wherever_it_did() {
        let wrong = |event: &Value| Seen::read(event, "new").unwrap().wrong;
        for fine in [200, 304, 401, 403, 404] {
            assert_eq!(wrong(&event("/x", fine)), None);
        }
        for outcome in ["canceled", "responseStreamDisconnected"] {
            assert_eq!(wrong(&with("outcome", json!(outcome))), None);
        }
        let all = [
            event("/x", 500),
            event("/x", 502),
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
}
