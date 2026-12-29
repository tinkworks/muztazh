//! When R2 is asked for the list of tokens again.

use std::rc::Rc;

use muztazh_tokens::Tokens;

/// Milliseconds a list is used without asking for a newer one.
const FRESH: f64 = 5_000.0;
/// And the most it is used while another request asks: a withdrawal counts after 10 seconds at most.
const WHILE_ASKED: f64 = 10_000.0;
/// The longest a list is used while R2 gives none. What is in Cloudflare's cache is served meanwhile; a withdrawn token
/// is good for that long too.
const OLD: f64 = 3_600_000.0;

/// The list this instance has. Times are JavaScript's: milliseconds since 1970.
pub(crate) struct List {
    /// With the time at which it was asked for, so that a slow answer doesn't make it any younger.
    kept: Option<(Rc<Tokens>, f64)>,
    asked: f64,
    /// When there was none to be had, if there has been none since.
    failed: Option<f64>,
}

pub(crate) enum Next {
    Use(Rc<Tokens>),
    /// Ask R2, and if that fails, this one has to do.
    Ask(Option<Rc<Tokens>>),
}

impl List {
    pub(crate) const fn new() -> List {
        List { kept: None, asked: f64::NEG_INFINITY, failed: None }
    }

    /// One request can't wait for another's answer in a Worker. So of many at a time one asks, as long as the list is
    /// still good enough for the others, and else each of them does. While R2 gives none, one is enough.
    pub(crate) fn next(&mut self, now: f64) -> Next {
        let kept = self.kept.as_ref().filter(|(_, at)| now - at < OLD);
        if let Some((tokens, at)) = kept {
            let (age, asking) = (now - at, now - self.asked < FRESH);
            // A failure from before a quiet time says nothing about now.
            let failed = self.failed.map_or(f64::INFINITY, |failed| now - failed);
            if age < FRESH || failed < FRESH || (asking && (age < WHILE_ASKED || failed < WHILE_ASKED)) {
                return Next::Use(Rc::clone(tokens));
            }
        }
        self.asked = now;
        Next::Ask(kept.map(|(tokens, _)| Rc::clone(tokens)))
    }

    /// `at`: when it was asked for. Of two answers that came the other way round, the newer one stays.
    pub(crate) fn keep(&mut self, tokens: Rc<Tokens>, at: f64) {
        if self.kept.as_ref().is_none_or(|(_, kept)| *kept <= at) {
            self.kept = Some((tokens, at));
        }
        self.failed = None;
    }

    /// There was none. R2 isn't asked again for 5 seconds, or each request would wait for it.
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
        list.keep(Rc::default(), 0.0);
        assert_eq!([next(&mut list, 11.0), next(&mut list, 4_999.0)], ["use", "use"]);
        assert_eq!([next(&mut list, 5_001.0), next(&mut list, 5_002.0)], ["ask, or use", "use"]);
        // The answer takes long, and the list is too old for anyone by now.
        assert_eq!([next(&mut list, 9_999.0), next(&mut list, 10_000.0)], ["use", "ask, or use"]);
    }

    #[test]
    fn after_a_quiet_time_each_asks() {
        let mut list = List::new();
        list.keep(Rc::default(), 0.0);
        assert_eq!([next(&mut list, 25_000.0), next(&mut list, 25_001.0)], ["ask, or use", "ask, or use"]);
    }

    #[test]
    fn an_answer_that_comes_late_replaces_no_newer_one() {
        let mut list = List::new();
        list.keep(Rc::default(), 6_000.0);
        list.keep(Rc::default(), 1_000.0);
        assert_eq!([next(&mut list, 10_999.0), next(&mut list, 11_000.0)], ["use", "ask, or use"]);
    }

    #[test]
    fn without_r2_a_list_does_for_an_hour() {
        let mut list = List::new();
        list.keep(Rc::default(), 0.0);
        assert_eq!(next(&mut list, 20_000.0), "ask, or use");
        list.failed(20_100.0);
        assert_eq!([next(&mut list, 25_099.0), next(&mut list, 25_100.0)], ["use", "ask, or use"]);
        // One asks whether R2 is back, and the others don't wait for it.
        assert_eq!([next(&mut list, 25_101.0), next(&mut list, 30_099.0)], ["use", "use"]);
        list.failed(3_599_000.0);
        assert_eq!([next(&mut list, 3_599_999.0), next(&mut list, 3_600_000.0)], ["use", "ask"]);
        list.failed(3_600_001.0);
        assert_eq!(next(&mut list, 3_600_002.0), "ask");
        list.keep(Rc::default(), 7_200_001.0);
        assert_eq!(next(&mut list, 7_200_003.0), "use");
    }

    #[test]
    fn a_failure_before_a_quiet_time_makes_no_old_list_good() {
        let mut list = List::new();
        list.keep(Rc::default(), 0.0);
        assert_eq!(next(&mut list, 20_000.0), "ask, or use");
        list.failed(23_000.0);
        assert_eq!([next(&mut list, 60_000.0), next(&mut list, 60_001.0)], ["ask, or use", "ask, or use"]);
    }

    /// Every order of four requests, each some time after the one before, with every way its asking may end.
    #[test]
    fn an_old_list_is_used_only_within_10_seconds_of_a_failure() {
        const WAITS: [f64; 5] = [1.0, 3_000.0, 5_000.0, 11_000.0, 40_000.0];
        /// The request's asking has this end before the next request comes.
        const ENDS: [&str; 3] = ["never", "fails", "a new list"];
        let ways = WAITS.len() * ENDS.len();
        for mut order in 0..ways.pow(4) {
            let (mut list, mut now, mut kept, mut failed) = (List::new(), 0.0, 0.0, f64::NEG_INFINITY);
            list.keep(Rc::default(), kept);
            let mut story = Vec::new();
            for _ in 0..4 {
                let (wait, end) = (WAITS[order % WAITS.len()], ENDS[order / WAITS.len() % ENDS.len()]);
                order /= ways;
                now += wait;
                let asks = next(&mut list, now) != "use";
                story.push((wait, end, asks));
                assert!(asks || now - kept < 10_000.0 || now - failed < 10_000.0, "{story:?}");
                // Not for longer than it is good, or new lists wouldn't be seen.
                assert!(!asks || now - kept >= 5_000.0, "{story:?}");
                match end {
                    "fails" if asks => {
                        failed = now;
                        list.failed(now);
                    }
                    "a new list" if asks => {
                        kept = now;
                        list.keep(Rc::default(), kept);
                    }
                    _ => {}
                }
            }
        }
    }
}
