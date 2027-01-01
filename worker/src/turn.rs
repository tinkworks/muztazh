//! Whose question crates.io's API gets next. It allows one request a second, for all crates together, so there is one line,
//! in one Durable Object. A file goes before the indexes: a build waits for it, and for what is new in an index nobody does.

/// The Durable Object that has the line.
pub(crate) const TURN: &str = "/crates-io-turn";
/// How it is asked for the turn of a crate: that of an index, and that of a file.
pub(crate) const LATER: &str = "?later=";
pub(crate) const FIRST: &str = "?first=";
/// And how it is told that a file waits by now for what an index asked.
pub(crate) const HURRY: &str = "?hurry=";
/// Milliseconds between two requests.
const APART: f64 = 1_100.0;
/// Seconds one may wait for its turn. That is enough for over 100.
pub(crate) const LONGEST: f64 = 120.0;
/// How many files may wait, so that the object that has the line can still answer: each that waits asks again every second,
/// and is looked for among all. For indexes it is as many as get their turn in time.
const MOST_FILES: usize = 1_000;
/// After this long without a word, whoever waited is gone. They ask again after `APART` at most.
const GONE: f64 = 5_000.0;
/// And after this at least: the one whose turn it is may not have been here yet.
const SOON: f64 = 100.0;

#[derive(Debug, PartialEq)]
pub(crate) enum Turn {
    Now,
    /// To be asked again after so many milliseconds.
    Wait(f64),
    TooLong,
}

struct Waiting {
    name: String,
    is_first: bool,
    since: f64,
    seen: f64,
}

#[derive(Default)]
pub(crate) struct Line {
    /// When crates.io may be asked next.
    next: f64,
    /// Who came first is first.
    waiting: Vec<Waiting>,
}

impl Line {
    /// Whether it is this crate's turn at this time, if it may wait for so many milliseconds.
    pub(crate) fn ask(&mut self, name: &str, is_first: bool, longest: f64, now: f64) -> Turn {
        // First, or a line full of those who are gone would let nobody in.
        self.waiting.retain(|one| one.name == name || now - one.seen <= GONE);
        #[expect(clippy::cast_precision_loss, reason = "never over a few thousand")]
        let is_long = !is_first && self.waiting.len() as f64 * APART > longest || self.waiting.len() >= MOST_FILES;
        match self.waiting.iter_mut().find(|one| one.name == name) {
            Some(one) => (one.seen, one.is_first) = (now, one.is_first || is_first),
            None if is_long => return Turn::TooLong,
            None => self.waiting.push(Waiting { name: name.to_owned(), is_first, since: now, seen: now }),
        }
        let next = self.waiting.iter().position(|one| one.is_first).unwrap_or(0);
        let Some(at) = self.waiting.iter().position(|one| one.name == name) else { return Turn::TooLong };
        if at == next && now >= self.next {
            self.next = now + APART;
            self.waiting.remove(at);
            return Turn::Now;
        }
        if now - self.waiting[at].since > longest {
            self.waiting.remove(at);
            return Turn::TooLong;
        }
        Turn::Wait((self.next - now).clamp(SOON, APART))
    }

    /// A file waits for this one now, if it is still in the line.
    pub(crate) fn hurry(&mut self, name: &str) {
        if let Some(one) = self.waiting.iter_mut().find(|one| one.name == name) {
            one.is_first = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: f64 = LONGEST * 1000.0;

    /// Has these wait, each asking again when it was told to, and returns who got a turn and when.
    fn run(line: &mut Line, names: &[(String, bool)], start: f64) -> Vec<(String, f64)> {
        let mut due: Vec<_> = names.iter().map(|(name, is_first)| (start, name.clone(), *is_first)).collect();
        let mut got = Vec::new();
        while !due.is_empty() {
            let soonest = (0..due.len()).min_by(|a, b| due[*a].0.total_cmp(&due[*b].0)).unwrap();
            let (now, name, is_first) = due.remove(soonest);
            match line.ask(&name, is_first, WAIT, now) {
                Turn::Now => got.push((name, now)),
                Turn::Wait(more) => due.push((now + more, name, is_first)),
                Turn::TooLong => got.push((format!("not {name}"), now)),
            }
        }
        got
    }

    fn names(what: &str, count: usize, is_first: bool) -> Vec<(String, bool)> {
        (0..count).map(|at| (format!("{what}{at}"), is_first)).collect()
    }

    #[test]
    fn a_hundred_get_their_turns_one_after_another() {
        let got = run(&mut Line::default(), &names("index", 100, false), 0.0);
        assert!(got.iter().map(|(name, _)| name.clone()).eq(names("index", 100, false).into_iter().map(|(name, _)| name)), "{got:?}");
        assert!(got.windows(2).all(|two| (APART..APART + 2.0 * SOON).contains(&(two[1].1 - two[0].1))), "{got:?}");
        assert!(got[99].1 < WAIT, "{got:?}");
    }

    #[test]
    fn files_go_first_however_many_indexes_wait() {
        let mut line = Line::default();
        let got = run(&mut line, &[names("index", 90, false), names("file", 20, true)].concat(), 0.0);
        // The very first index was there before the files.
        assert_eq!(got[0].0, "index0");
        assert!(got[1..21].iter().map(|(name, _)| name.clone()).eq(names("file", 20, true).into_iter().map(|(name, _)| name)), "{got:?}");
        assert!(got.len() == 110 && got.iter().all(|(name, _)| !name.starts_with("not ")), "{got:?}");
    }

    #[test]
    fn with_ten_thousand_new_crates_the_line_stays_short_and_files_get_in() {
        let mut line = Line::default();
        for (name, _) in names("index", 10_000, false) {
            line.ask(&name, false, WAIT, 0.0);
        }
        // All that get their turn in 2 minutes.
        assert_eq!(line.waiting.len(), 110);
        assert_eq!(line.ask("index9999", false, WAIT, 1.0), Turn::TooLong);
        for (name, _) in names("file", 10_000, true) {
            line.ask(&name, true, WAIT, 1.0);
        }
        assert_eq!(line.waiting.len(), MOST_FILES);
        assert_eq!(line.ask("file0", true, WAIT, APART), Turn::Now);
        assert_ne!(line.ask("file9999", true, WAIT, APART), Turn::TooLong);
    }

    #[test]
    fn a_line_full_of_those_who_are_gone_lets_others_in() {
        let mut line = Line::default();
        // The first has its turn at once.
        for (name, _) in names("file", MOST_FILES + 1, true) {
            line.ask(&name, true, WAIT, 0.0);
        }
        assert_eq!(line.ask("new", true, WAIT, 1.0), Turn::TooLong);
        assert_eq!(line.ask("new", true, WAIT, GONE + 1.0), Turn::Now);
        assert!(line.waiting.is_empty());
    }

    #[test]
    fn who_waits_too_long_is_told_and_the_others_go_on() {
        let got = run(&mut Line::default(), &names("file", 200, true), 0.0);
        let turned_away = got.iter().filter(|(name, _)| name.starts_with("not ")).count();
        assert!((80..100).contains(&turned_away) && got.len() == 200, "{turned_away}");
    }

    #[test]
    fn an_index_that_a_file_waits_for_goes_first_too() {
        let mut line = Line::default();
        assert_eq!(line.ask("a", false, WAIT, 0.0), Turn::Now);
        for name in ["b", "c", "d"] {
            assert_eq!(line.ask(name, false, WAIT, 0.0), Turn::Wait(APART));
        }
        line.hurry("d");
        line.hurry("unknown");
        assert_eq!(line.ask("b", false, WAIT, APART), Turn::Wait(SOON));
        assert_eq!(line.ask("d", false, WAIT, APART), Turn::Now);
        assert_eq!(line.ask("b", false, WAIT, 2.0 * APART), Turn::Now);
        assert_eq!(line.ask("c", false, WAIT, 3.0 * APART), Turn::Now);
        assert_eq!(line.waiting.len(), 0);
    }

    /// Cloudflare may end a request at any time, and it doesn't say goodbye.
    #[test]
    fn nobody_waits_for_one_that_is_gone() {
        let mut line = Line::default();
        assert_eq!(line.ask("a", false, WAIT, 0.0), Turn::Now);
        assert_eq!(line.ask("gone", true, WAIT, 0.0), Turn::Wait(APART));
        let (name, at) = run(&mut line, &names("b", 1, false), 0.0).remove(0);
        assert!(name == "b0" && at > GONE && at < GONE + 2.0 * APART, "{at}");
    }
}
