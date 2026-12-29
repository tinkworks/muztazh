//! When the server is asked for its list of tokens again.

use std::rc::Rc;

use muztazh_tokens::Tokens;

/// Milliseconds a list is used without asking for a newer one. The server looks at its file every 5 seconds, and
/// Cloudflare's cache keeps the list for 5: a withdrawal is known here after 15 seconds at most.
const FRESH: f64 = 5_000.0;
/// The longest a list is used while the server gives none. What is in the cache is served meanwhile; a withdrawn token
/// is good for that long too.
const OLD: f64 = 3_600_000.0;

/// The list this instance has, and when it asked. Times are JavaScript's: milliseconds since 1970.
pub(crate) struct List {
    kept: Option<(Rc<Tokens>, f64)>,
    asked: f64,
}

pub(crate) enum Next {
    Use(Rc<Tokens>),
    /// Ask the server, and if that fails, this one has to do.
    Ask(Option<Rc<Tokens>>),
}

impl List {
    pub(crate) const fn new() -> List {
        List { kept: None, asked: f64::NEG_INFINITY }
    }

    /// Of many requests at a time one asks, and the others use the list there is. Without a list each has to ask: one
    /// request can't wait for another's answer in a Worker.
    pub(crate) fn next(&mut self, now: f64) -> Next {
        let kept = self.kept.as_ref().filter(|(_, read)| now - read < OLD);
        match kept {
            Some((tokens, read)) if now - read < FRESH || now - self.asked < FRESH => Next::Use(Rc::clone(tokens)),
            kept => {
                self.asked = now;
                Next::Ask(kept.map(|(tokens, _)| Rc::clone(tokens)))
            }
        }
    }

    pub(crate) fn keep(&mut self, tokens: Rc<Tokens>, now: f64) {
        self.kept = Some((tokens, now));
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
    fn one_asks_every_5_seconds_and_a_list_does_for_an_hour_without_the_server() {
        let mut list = List::new();
        assert_eq!([next(&mut list, 0.0), next(&mut list, 1.0)], ["ask", "ask"]);
        list.keep(Rc::default(), 10.0);
        assert_eq!([next(&mut list, 11.0), next(&mut list, 5_009.0)], ["use", "use"]);
        // The server doesn't answer: nothing newer is kept.
        assert_eq!([next(&mut list, 5_010.0), next(&mut list, 5_011.0)], ["ask, or use", "use"]);
        assert_eq!([next(&mut list, 3_600_009.0), next(&mut list, 3_600_010.0)], ["ask, or use", "ask"]);
    }
}
