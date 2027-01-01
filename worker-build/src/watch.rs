//! Watches one version. That nothing wrong is seen means something only as long as anything is seen, so each look ends with a
//! request of its own that must turn up.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::seen::{Request, Seen};

const ENDED: &str = "wrangler tail ended, or can't be read, so nothing more would be seen";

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

/// A question of its own.
pub(crate) struct Question<'a> {
    /// With a number, if clients ask for it too.
    pub(crate) path: String,
    pub(crate) token: Option<&'a str>,
    pub(crate) is_post: bool,
    /// The status that it must get.
    pub(crate) wanted: u16,
}

/// Sends a question and returns the status.
pub(crate) trait Ask {
    fn ask(&mut self, question: &Question) -> Result<u16, String>;
}

impl<F: FnMut(&Question) -> Result<u16, String>> Ask for F {
    fn ask(&mut self, question: &Question) -> Result<u16, String> {
        self(question)
    }
}

impl Watch {
    /// Waits until there was nothing wrong for a while, and so many requests of clients, and the question was seen after that.
    /// Returns how many of clients there were.
    pub(crate) fn clients(&self, enough: usize, last: &Question, ask: &mut impl Ask) -> Result<usize, String> {
        self.look(self.calm, enough, last, ask)
    }

    /// Waits until the version itself is seen to answer each of these. Cloudflare may give a question to the old one.
    pub(crate) fn answers(&self, questions: &[Question], ask: &mut impl Ask) -> Result<(), String> {
        questions.iter().try_for_each(|question| self.look(Duration::ZERO, 0, question, ask).map(drop))
    }

    fn look(&self, calm: Duration, enough: usize, last: &Question, ask: &mut impl Ask) -> Result<usize, String> {
        let (begun, mut since, mut clients, mut is_part) = (Instant::now(), Instant::now(), 0, false);
        // When the question was sent first, and last, and why it got no answer then.
        let (mut asked, mut unanswered): (Option<(Instant, Instant)>, _) = (None, String::new());
        loop {
            if begun.elapsed() > self.longest {
                return Err(format!("{clients} requests of clients in {:?}, and {enough} are needed, with all of them seen", self.longest));
            }
            if asked.is_some_and(|(first, _)| first.elapsed() > self.spread) {
                return Err(format!("{}: it wasn't seen in {:?} that this version answered it{unanswered}", last.path, self.spread));
            }
            let is_due = asked.is_none_or(|(_, last)| last.elapsed() > self.again);
            if !is_part && since.elapsed() >= calm && clients >= enough && is_due {
                match ask.ask(last) {
                    Ok(status) if status == last.wanted => unanswered.clear(),
                    Ok(status) => return Err(format!("{}: {status} and not {}", last.path, last.wanted)),
                    // One lost packet says nothing about the version.
                    Err(error) => unanswered = format!(": {error}"),
                }
                asked = Some((asked.map_or_else(Instant::now, |(first, _)| first), Instant::now()));
            }
            match self.next()? {
                Some(Seen::Request(one)) => {
                    if asked.is_some() && one.path == last.path && one.status == Some(last.wanted.into()) {
                        return Ok(clients);
                    }
                    clients += usize::from(one.is_client);
                }
                // Something wrong may have been left out.
                Some(what @ (Seen::Part | Seen::Whole | Seen::Gap)) => {
                    (since, asked, is_part) = (Instant::now(), None, what == Seen::Part);
                }
                Some(Seen::End) | None => {}
            }
        }
    }

    /// What it did next, if that is soon. Whatever is wrong is an error.
    fn next(&self) -> Result<Option<Seen>, String> {
        match self.events.recv_timeout(self.again / 2) {
            Ok(event) => match Seen::read(&event, &self.version) {
                Some(Seen::Request(Request { wrong: Some(wrong), .. })) => Err(wrong),
                Some(Seen::End) => Err(ENDED.to_owned()),
                seen => Ok(seen),
            },
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(ENDED.to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Sender, channel};

    use serde_json::json;

    use super::*;
    use crate::seen::tests::event;
    use crate::seen::{END, GAP};

    const SERDE: &str = "/cargo/index/se/rd/serde";

    fn watch() -> (Sender<Value>, Watch) {
        let (sender, events) = channel();
        let [calm, longest, spread, again] = [20, 400, 100, 4].map(Duration::from_millis);
        (sender, Watch { events, version: "new".to_owned(), calm, longest, spread, again })
    }

    fn question(path: &str, wanted: u16) -> Question<'static> {
        Question { path: path.to_owned(), token: None, is_post: false, wanted }
    }

    fn mark() -> Question<'static> {
        question("/healthz?deploy=1", 200)
    }

    fn by(version: &str, path: &str, status: u16) -> Value {
        let mut event = event(path, status);
        event["scriptVersion"]["id"] = json!(version);
        event
    }

    #[test]
    fn it_ends_with_a_request_that_is_seen() {
        let (sender, watch) = watch();
        for _ in 0..3 {
            sender.send(event(SERDE, 200)).unwrap();
        }
        let start = Instant::now();
        let mut asked = 0;
        let mut ask = |question: &Question| {
            asked += 1;
            match asked {
                // That the first got no answer, and that the second wasn't seen, says nothing.
                1 => return Err("no route".to_owned()),
                2 => {}
                _ => sender.send(event(&question.path, 200)).unwrap(),
            }
            Ok(200)
        };
        assert_eq!(watch.clients(3, &mark(), &mut ask), Ok(3));
        assert!(asked == 3 && start.elapsed() >= watch.calm, "{asked}");
    }

    #[test]
    fn silence_is_no_success() {
        let (_sender, watch) = watch();
        let why = watch.clients(0, &mark(), &mut |_: &Question| Ok(200)).unwrap_err();
        assert!(why.contains("wasn't seen"), "{why}");
        let why = watch.clients(0, &mark(), &mut |_: &Question| Err("no route".to_owned())).unwrap_err();
        assert!(why.ends_with("no route"), "{why}");
    }

    #[test]
    fn only_this_question_answered_by_this_version_ends_it() {
        for other in
            [by("old", "/healthz?deploy=1", 200), event("/healthz?deploy=0", 200), event(SERDE, 200), event("/healthz?deploy=1", 401)]
        {
            let (sender, watch) = watch();
            let mut ask = |_: &Question| {
                sender.send(other.clone()).unwrap();
                Ok(200)
            };
            assert!(watch.clients(0, &mark(), &mut ask).unwrap_err().contains("wasn't seen"), "{other}");
        }
    }

    #[test]
    fn all_questions_are_asked_until_the_version_itself_answers() {
        let questions = [mark(), question("/token?deploy=2", 401), question(SERDE, 200)];
        let (sender, watch) = watch();
        let mut asked = Vec::new();
        let mut ask = |question: &Question| {
            asked.push(question.path.clone());
            // Each goes to the old one first.
            let version = if asked.iter().filter(|path| **path == question.path).count() == 1 { "old" } else { "new" };
            sender.send(by(version, &question.path, question.wanted)).unwrap();
            Ok(question.wanted)
        };
        watch.answers(&questions, &mut ask).unwrap();
        assert_eq!(asked, [&questions[0].path, &questions[0].path, &questions[1].path, &questions[1].path, SERDE, SERDE]);
        // One that the old one answers each time isn't answered.
        let mut ask = |question: &Question| {
            sender.send(by(if question.wanted == 401 { "old" } else { "new" }, &question.path, question.wanted)).unwrap();
            Ok(question.wanted)
        };
        assert!(watch.answers(&questions, &mut ask).unwrap_err().starts_with("/token"));
        // And one that lets everybody in is found at once.
        let why = watch.answers(&questions[1..], &mut |_: &Question| Ok(200)).unwrap_err();
        assert_eq!(why, "/token?deploy=2: 200 and not 401");
    }

    #[test]
    fn without_enough_clients_it_gives_up() {
        let (sender, watch) = watch();
        sender.send(event(SERDE, 200)).unwrap();
        sender.send(event(SERDE, 401)).unwrap();
        let why = watch.clients(2, &mark(), &mut |_: &Question| panic!("too soon")).unwrap_err();
        assert!(why.starts_with("1 requests"), "{why}");
    }

    #[test]
    fn what_is_wrong_ends_it_also_in_the_last_moment() {
        let (sender, watch) = watch();
        let mut ask = |question: &Question| {
            sender.send(event(SERDE, 500)).unwrap();
            sender.send(event(&question.path, 200)).unwrap();
            Ok(200)
        };
        assert!(watch.clients(0, &mark(), &mut ask).unwrap_err().starts_with("answered 500"));
        // Whether that is said, or nobody is left to say it.
        sender.send(json!({"event": {"type": END}})).unwrap();
        watch.events.recv().unwrap();
        assert!(watch.clients(0, &mark(), &mut |_: &Question| Ok(200)).unwrap_err().contains("ended"));
        drop(sender);
        assert!(watch.clients(0, &mark(), &mut |_: &Question| Ok(200)).unwrap_err().contains("ended"));
    }

    #[test]
    fn after_a_gap_the_calm_begins_again() {
        for missed in [GAP, "overload-stop"] {
            let (sender, watch) = watch();
            let mut asked = Vec::new();
            let mut ask = |question: &Question| {
                asked.push(Instant::now());
                if asked.len() == 1 {
                    sender.send(json!({"event": {"type": missed}})).unwrap();
                }
                sender.send(event(&question.path, 200)).unwrap();
                Ok(200)
            };
            watch.clients(0, &mark(), &mut ask).unwrap();
            assert!(asked.len() == 2 && asked[1] - asked[0] >= watch.calm, "{missed}: {asked:?}");
        }
    }

    #[test]
    fn while_only_a_part_is_told_nothing_ends_well() {
        let (sender, watch) = watch();
        sender.send(json!({"event": {"type": "overload"}})).unwrap();
        let why = watch.clients(0, &mark(), &mut |_: &Question| panic!("only a part is seen")).unwrap_err();
        assert!(why.contains("with all of them seen"), "{why}");
        // Once more, and this time it stops.
        sender.send(json!({"event": {"type": "overload"}})).unwrap();
        sender.send(json!({"event": {"type": "overload-stop"}})).unwrap();
        let mut ask = |question: &Question| {
            sender.send(event(&question.path, 200)).unwrap();
            Ok(200)
        };
        assert_eq!(watch.clients(0, &mark(), &mut ask), Ok(0));
    }
}
