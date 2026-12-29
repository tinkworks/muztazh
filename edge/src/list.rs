//! When the server is asked for its list of tokens again.

use std::rc::Rc;

use muztazh_tokens::Tokens;

/// Milliseconds since the server made a list that it is used without asking for a newer one.
const FRESH: f64 = 5_000.0;
/// And the most it is used while another request asks. Cloudflare's cache keeps a list for 5 seconds, and the server
/// looks at its file every 5: a withdrawal is known here after 15 seconds at most.
const WHILE_ASKED: f64 = 10_000.0;
/// The longest a list is used while the server gives no newer one. What is in the cache is served meanwhile; a
/// withdrawn token is good for that long too.
const OLD: f64 = 3_600_000.0;

/// The list this instance has. Times are JavaScript's: milliseconds since 1970.
pub(crate) struct List {
    /// With the time at which the server made it, so that neither a slow answer nor an old copy in the cache makes it
    /// any younger.
    kept: Option<(Rc<Tokens>, f64)>,
    asked: f64,
    /// When there was no newer one to be had, if there has been none since.
    failed: Option<f64>,
}

pub(crate) enum Next {
    Use(Rc<Tokens>),
    /// Ask the server, and if that fails, this one has to do.
    Ask(Option<Rc<Tokens>>),
}

impl List {
    pub(crate) const fn new() -> List {
        List { kept: None, asked: f64::NEG_INFINITY, failed: None }
    }

    /// One request can't wait for another's answer in a Worker. So of many at a time one asks, as long as the list is
    /// still good enough for the others, and else each of them does. While the server gives none, one is enough.
    pub(crate) fn next(&mut self, now: f64) -> Next {
        let kept = self.kept.as_ref().filter(|(_, made)| now - made < OLD);
        if let Some((tokens, made)) = kept {
            let (age, asking) = (now - made, now - self.asked < FRESH);
            // A failure from before a quiet time says nothing about the server now.
            let failed = self.failed.map_or(f64::INFINITY, |failed| now - failed);
            if age < FRESH || failed < FRESH || (asking && (age < WHILE_ASKED || failed < WHILE_ASKED)) {
                return Next::Use(Rc::clone(tokens));
            }
        }
        self.asked = now;
        Next::Ask(kept.map(|(tokens, _)| Rc::clone(tokens)))
    }

    /// Whether this list is good for anything: the cache may hand out an old copy for as long as the server is gone.
    /// `made` is the server's clock, and one that is ahead makes no list younger than its arrival.
    #[must_use]
    pub(crate) fn keep(&mut self, tokens: Rc<Tokens>, made: f64, now: f64) -> bool {
        let made = made.min(now);
        self.kept = Some((tokens, made));
        self.failed = (now - made >= WHILE_ASKED).then_some(now);
        now - made < OLD
    }

    /// The server gave none. It isn't asked again for 5 seconds, or each request would wait for it.
    pub(crate) fn failed(&mut self, now: f64) {
        self.failed = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(list: &mut List, now: f64) -> &'static str {
        match list.next(now) {
            Next::Use(_) => "use",
            Next::Ask(Some(_)) => "ask, or use",
            Next::Ask(None) => "ask",
        }
    }

    #[test]
    fn one_asks_while_the_list_is_good_enough_for_the_others() {
        let mut list = List::new();
        assert_eq!([next(&mut list, 0.0), next(&mut list, 1.0)], ["ask", "ask"]);
        assert!(list.keep(Rc::default(), 0.0, 10.0));
        assert_eq!([next(&mut list, 11.0), next(&mut list, 4_999.0)], ["use", "use"]);
        assert_eq!([next(&mut list, 5_001.0), next(&mut list, 5_002.0)], ["ask, or use", "use"]);
        // The answer takes long, and the list is too old for anyone by now.
        assert_eq!([next(&mut list, 9_999.0), next(&mut list, 10_000.0)], ["use", "ask, or use"]);
    }

    #[test]
    fn after_a_quiet_time_each_asks() {
        let mut list = List::new();
        assert!(list.keep(Rc::default(), 0.0, 0.0));
        assert_eq!([next(&mut list, 25_000.0), next(&mut list, 25_001.0)], ["ask, or use", "ask, or use"]);
    }

    #[test]
    fn without_the_server_a_list_does_for_an_hour() {
        let mut list = List::new();
        assert!(list.keep(Rc::default(), 0.0, 0.0));
        assert_eq!(next(&mut list, 20_000.0), "ask, or use");
        list.failed(20_100.0);
        assert_eq!([next(&mut list, 25_099.0), next(&mut list, 25_100.0)], ["use", "ask, or use"]);
        // One asks whether the server is back, and the others don't wait for it.
        assert_eq!([next(&mut list, 25_101.0), next(&mut list, 30_099.0)], ["use", "use"]);
        // The cache still has a copy, and gives it again and again. That isn't a newer list.
        for now in [1_000_000.0, 3_599_000.0] {
            assert!(list.keep(Rc::default(), 0.0, now));
            assert_eq!(next(&mut list, now + 1.0), "use");
        }
        for now in [3_600_000.0, 3_600_001.0, 7_200_000.0] {
            assert_eq!(next(&mut list, now), "ask");
            assert!(!list.keep(Rc::default(), 0.0, now), "the copy is good for nobody after an hour");
        }
        assert!(list.keep(Rc::default(), 7_200_001.0, 7_200_002.0));
        assert_eq!(next(&mut list, 7_200_003.0), "use");
    }

    #[test]
    fn a_failure_before_a_quiet_time_makes_no_old_list_good() {
        let mut list = List::new();
        assert!(list.keep(Rc::default(), 0.0, 0.0));
        assert_eq!(next(&mut list, 20_000.0), "ask, or use");
        list.failed(23_000.0);
        assert_eq!([next(&mut list, 60_000.0), next(&mut list, 60_001.0)], ["ask, or use", "ask, or use"]);
    }

    /// Every order of four requests, each some time after the one before, with every way its asking may end.
    #[test]
    fn an_old_list_is_used_only_within_10_seconds_of_a_failure() {
        const WAITS: [f64; 5] = [1.0, 3_000.0, 5_000.0, 11_000.0, 40_000.0];
        /// The request's asking has this end before the next request comes.
        const ENDS: [&str; 4] = ["never", "fails", "a new list", "a list from an hour ago"];
        let ways = WAITS.len() * ENDS.len();
        for mut order in 0..ways.pow(4) {
            let (mut list, mut now, mut made, mut failed) = (List::new(), 0.0, 0.0, f64::NEG_INFINITY);
            assert!(list.keep(Rc::default(), made, now));
            let mut story = Vec::new();
            for _ in 0..4 {
                let (wait, end) = (WAITS[order % WAITS.len()], ENDS[order / WAITS.len() % ENDS.len()]);
                order /= ways;
                now += wait;
                let asks = next(&mut list, now) != "use";
                story.push((wait, end, asks));
                assert!(asks || now - made < 10_000.0 || now - failed < 10_000.0, "{story:?}");
                // Not for longer than it is good, or new lists wouldn't be seen.
                assert!(!asks || now - made >= 5_000.0, "{story:?}");
                match end {
                    "fails" if asks => {
                        failed = now;
                        list.failed(now);
                    }
                    "a new list" if asks => {
                        made = now;
                        assert!(list.keep(Rc::default(), made, now));
                    }
                    "a list from an hour ago" if asks => {
                        (made, failed) = (now - 3_600_000.0, now);
                        assert!(!list.keep(Rc::default(), made, now));
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn a_server_whose_clock_is_ahead_makes_no_list_younger() {
        let mut list = List::new();
        assert!(list.keep(Rc::default(), 9e12, 1_000.0));
        assert_eq!([next(&mut list, 5_999.0), next(&mut list, 6_000.0)], ["use", "ask, or use"]);
    }
}
