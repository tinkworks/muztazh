//! Watches one version. That nothing wrong is seen means something only as long as anything is seen, so each look ends with a
//! request of its own that must turn up.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::seen::{Request, Seen};

pub(crate) struct Watch {
    pub(crate) events: Receiver<Value>,
    pub(crate) version: String,
    /// How long there must be nothing wrong.
    pub(crate) calm: Duration,
    /// How long that, and its clients, are waited for.
    pub(crate) longest: Duration,
    /// How long it may take until a request of its own is seen.
    pub(crate) spread: Duration,
    /// After how long it asks again.
    pub(crate) again: Duration,
}

/// What is asked for to be seen. Each has another number.
pub(crate) struct Mark(pub(crate) String);

impl Watch {
    /// Waits until there was nothing wrong for a while, and so many requests of clients, and `ask` was seen after that. Returns
    /// how many of clients there were.
    pub(crate) fn clients(&self, enough: usize, mark: &Mark, ask: impl FnMut(&str) -> Result<(), String>) -> Result<usize, String> {
        self.look(self.calm, enough, mark, ask)
    }

    /// Waits until the version itself is seen to answer.
    pub(crate) fn answers(&self, mark: &Mark, ask: impl FnMut(&str) -> Result<(), String>) -> Result<(), String> {
        self.look(Duration::ZERO, 0, mark, ask).map(drop)
    }

    fn look(&self, calm: Duration, enough: usize, mark: &Mark, mut ask: impl FnMut(&str) -> Result<(), String>) -> Result<usize, String> {
        let (begun, mut since, mut clients) = (Instant::now(), Instant::now(), 0);
        // When its own request was sent first, and last.
        let mut asked: Option<(Instant, Instant)> = None;
        loop {
            if begun.elapsed() > self.longest {
                return Err(format!(
                    "{clients} requests of clients in {:?}, and {enough} are needed, without a gap in what is seen",
                    self.longest
                ));
            }
            if asked.is_some_and(|(first, _)| first.elapsed() > self.spread) {
                return Err(format!("no request of it was seen in {:?}, not even one that was sent to be", self.spread));
            }
            let is_due = asked.is_none_or(|(_, last)| last.elapsed() > self.again);
            if since.elapsed() >= calm && clients >= enough && is_due {
                ask(&mark.0)?;
                asked = Some((asked.map_or_else(Instant::now, |(first, _)| first), Instant::now()));
            }
            match self.next()? {
                Some(Seen::Request(one)) if one.path == mark.0 && asked.is_some() => return Ok(clients),
                Some(Seen::Request(one)) => clients += usize::from(one.is_client),
                // Something wrong may have been left out.
                Some(Seen::NotAll) => (since, asked) = (Instant::now(), None),
                None => {}
            }
        }
    }

    /// Waits until the version is seen to have answered this, and with this status.
    pub(crate) fn answered(&self, path: &str, status: u64) -> Result<(), String> {
        let start = Instant::now();
        while start.elapsed() < self.spread {
            match self.next()? {
                Some(Seen::Request(one)) if one.path == path && one.status == Some(status) => return Ok(()),
                _ => {}
            }
        }
        Err(format!("{path}: {status}, but it wasn't seen that this version answered"))
    }

    /// What it did next, if that is soon. Whatever is wrong is an error.
    fn next(&self) -> Result<Option<Seen>, String> {
        match self.events.recv_timeout(self.again / 2) {
            Ok(event) => match Seen::read(&event, &self.version) {
                Some(Seen::Request(Request { wrong: Some(wrong), .. })) => Err(wrong),
                seen => Ok(seen),
            },
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err("wrangler tail ended, so nothing more would be seen".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Sender, channel};

    use serde_json::json;

    use super::*;
    use crate::seen::tests::event;

    const MARK: &str = "/healthz?deploy=1";

    fn watch() -> (Sender<Value>, Watch) {
        let (sender, events) = channel();
        let [calm, longest, spread, again] = [20, 400, 100, 4].map(Duration::from_millis);
        (sender, Watch { events, version: "new".to_owned(), calm, longest, spread, again })
    }

    fn clients(watch: &Watch, enough: usize, ask: impl FnMut(&str) -> Result<(), String>) -> Result<usize, String> {
        watch.clients(enough, &Mark(MARK.to_owned()), ask)
    }

    #[test]
    fn it_ends_with_a_request_that_is_seen() {
        let (sender, watch) = watch();
        for _ in 0..3 {
            sender.send(event("/cargo/index/se/rd/serde", 200)).unwrap();
        }
        let start = Instant::now();
        let mut asked = 0;
        let ask = |path: &str| {
            asked += 1;
            // The first is lost.
            if asked == 2 { sender.send(event(path, 200)).map_err(|error| error.to_string()) } else { Ok(()) }
        };
        assert_eq!(clients(&watch, 3, ask), Ok(3));
        assert!(asked == 2 && start.elapsed() >= watch.calm, "{asked}");
    }

    #[test]
    fn silence_is_no_success() {
        let (_sender, watch) = watch();
        assert!(clients(&watch, 0, |_| Ok(())).unwrap_err().contains("not even one"));
        // Nor is another version that answers.
        let (sender, watch) = self::watch();
        let mut other = event(MARK, 200);
        other["scriptVersion"]["id"] = json!("old");
        assert!(clients(&watch, 0, |_| sender.send(other.clone()).map_err(|error| error.to_string())).is_err());
    }

    #[test]
    fn without_enough_clients_it_gives_up() {
        let (sender, watch) = watch();
        sender.send(event("/cargo/index/se/rd/serde", 200)).unwrap();
        sender.send(event("/cargo/index/se/rd/serde", 401)).unwrap();
        assert!(clients(&watch, 2, |_| panic!("too soon")).unwrap_err().starts_with("1 requests"));
    }

    #[test]
    fn what_is_wrong_ends_it_also_in_the_last_moment() {
        let (sender, watch) = watch();
        let ask = |path: &str| {
            sender.send(event("/cargo/index/se/rd/serde", 500)).unwrap();
            sender.send(event(path, 200)).map_err(|error| error.to_string())
        };
        assert!(clients(&watch, 0, ask).unwrap_err().starts_with("answered 500"));
        assert_eq!(clients(&watch, 0, |_| Err("no answer".to_owned())), Err("no answer".to_owned()));
        let (sender, watch) = self::watch();
        drop(sender);
        assert!(clients(&watch, 0, |_| Ok(())).unwrap_err().contains("ended"));
    }

    #[test]
    fn after_a_gap_the_calm_begins_again() {
        let (sender, watch) = watch();
        let mut asked = Vec::new();
        let ask = |path: &str| {
            asked.push(Instant::now());
            if asked.len() == 1 {
                sender.send(json!({"event": {"type": "overload"}})).unwrap();
            }
            sender.send(event(path, 200)).map_err(|error| error.to_string())
        };
        clients(&watch, 0, ask).unwrap();
        assert!(asked.len() == 2 && asked[1] - asked[0] >= watch.calm, "{asked:?}");
    }

    #[test]
    fn an_answer_counts_only_if_this_version_gave_it() {
        let (sender, watch) = watch();
        sender.send(event("/token?deploy=1", 200)).unwrap();
        sender.send(event("/token?deploy=1", 401)).unwrap();
        assert_eq!(watch.answered("/token?deploy=1", 401), Ok(()));
        assert!(watch.answered("/token?deploy=1", 401).is_err());
    }
}
