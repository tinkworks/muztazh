//! Puts a new version of the Worker on Cloudflare step by step, and the old one back when something is wrong.
//!
//! The new one is asked while no client gets it, then it has a tenth of the requests, then all. Whatever fails on the way, its
//! own errors among them, gives all requests to the old one again.

use std::io::Write as _;

/// Percent of the requests that the new version has first.
const SHARE: u8 = 10;
/// How many requests of clients it must have had then. Without any, nothing would be known about it.
const ENOUGH: usize = 20;
/// How the message of a deployment begins that puts a version back.
const BACK: &str = "back";

#[derive(Clone, Debug)]
pub(crate) struct Deployment {
    pub(crate) id: String,
    /// Versions, and how many percent of the requests each has.
    pub(crate) shares: Vec<(String, f64)>,
    pub(crate) message: String,
}

impl Deployment {
    /// The version that has all requests, and was found good if it was deployed here: until then the old one is beside it.
    pub(crate) fn alone(&self) -> Option<&str> {
        if let [(version, _)] = self.shares.as_slice() { Some(version) } else { None }
    }
}

/// What is done on Cloudflare.
pub(crate) trait Cloudflare {
    /// The newest last.
    fn deployments(&self) -> Result<Vec<Deployment>, String>;
    /// Uploads the packed Worker, and returns the name of this version. Nobody gets it yet.
    fn upload(&self, message: &str) -> Result<String, String>;
    fn split(&self, shares: &[(&str, u8)], message: &str) -> Result<(), String>;
    /// Gives all requests to this version, and doesn't wait for what the other one has begun.
    fn put_back(&self, version: &str, message: &str) -> Result<(), String>;
    /// Asks this version itself, whatever its share, and begins to watch it.
    fn try_out(&mut self, version: &str) -> Result<(), String>;
    /// Watches it for a while, and until it had so many requests of clients. Returns how many it had.
    fn watch(&mut self, version: &str, enough: usize) -> Result<usize, String>;
}

/// Says it if anybody listens. Who doesn't any more must not end a deploy in the middle.
pub(crate) fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

/// One deploy.
struct Run {
    old: String,
    new: String,
    /// The deployment that it found.
    found: String,
    /// Of each of its own deployments. Nobody else's has this one, as it names the new version.
    message: String,
}

enum Fail {
    /// Something is wrong with the new version, or it isn't known that nothing is.
    Bad(String),
    /// Somebody else has changed what is in use, and is to be left alone.
    Other(String),
}

impl From<String> for Fail {
    fn from(why: String) -> Fail {
        Fail::Bad(why)
    }
}

/// Returns the name of the new version, which has all requests then.
pub(crate) fn roll_out(cloudflare: &mut impl Cloudflare, message: &str) -> Result<String, String> {
    let now = cloudflare.deployments()?.pop().ok_or("there is no deployment yet: the first one is made with `wrangler deploy`")?;
    let old = now.alone().ok_or_else(|| {
        format!("two versions are in use, {:?}: another deploy is under way, or was broken off. `back` ends it", now.shares)
    })?;
    let new = cloudflare.upload(message)?;
    say(&format!("{new}: uploaded. {old} has all requests"));
    let run = Run { old: old.to_owned(), message: format!("{message}, {new}"), new, found: now.id };
    let Run { old, new, .. } = &run;
    let why = match run.steps(cloudflare) {
        Ok(()) => return Ok(run.new),
        Err(Fail::Other(why)) => return Err(format!("{new}: {why}")),
        // If that can't be told now, it is better put back.
        Err(Fail::Bad(why)) => match run.is_undisturbed(cloudflare) {
            Err(Fail::Other(other)) => return Err(format!("{new}: {why}\n{other}")),
            _ => why,
        },
    };
    Err(match cloudflare.put_back(old, &format!("{BACK} from {new}")) {
        Ok(()) => format!("{new}: {why}\n{old} has all requests again"),
        Err(error) => format!("{new}: {why}\nAND IT MAY STILL BE IN USE: {error}\nTry `back {old}`"),
    })
}

impl Run {
    fn steps(&self, cloudflare: &mut impl Cloudflare) -> Result<(), Fail> {
        let new = &self.new;
        self.split(cloudflare, 0)?;
        cloudflare.try_out(new)?;
        say(&format!("{new}: answers as it should"));
        self.split(cloudflare, SHARE)?;
        say(&format!("{new}: has {SHARE}% of the requests, and needs {ENOUGH} of clients"));
        say(&format!("{new}: {} requests of clients without an error", cloudflare.watch(new, ENOUGH)?));
        self.split(cloudflare, 100)?;
        say(&format!("{new}: has all requests"));
        say(&format!("{new}: {} more without an error", cloudflare.watch(new, 0)?));
        // Only now is it one that another deploy may go back to.
        self.is_undisturbed(cloudflare)?;
        Ok(cloudflare.split(&[(new, 100)], &self.message)?)
    }

    fn split(&self, cloudflare: &impl Cloudflare, share: u8) -> Result<(), Fail> {
        self.is_undisturbed(cloudflare)?;
        Ok(cloudflare.split(&[(&self.old, 100 - share), (&self.new, share)], &self.message)?)
    }

    /// Whether the newest deployment is the one that it found, or its own.
    fn is_undisturbed(&self, cloudflare: &impl Cloudflare) -> Result<(), Fail> {
        // There is one, so a list without any says nothing about who did what.
        let newest = cloudflare.deployments()?.pop().ok_or_else(|| "Cloudflare lists no deployment".to_owned())?;
        if newest.id == self.found || newest.message == self.message {
            return Ok(());
        }
        Err(Fail::Other(format!("somebody else has changed what is in use, and it was left like that: {newest:?}")))
    }
}

/// Gives all requests to this version, or else to the last one that had them all before. Returns its name.
pub(crate) fn back(cloudflare: &impl Cloudflare, version: Option<String>) -> Result<String, String> {
    let to = match version {
        Some(version) => version,
        None => before(&cloudflare.deployments()?)?,
    };
    cloudflare.put_back(&to, BACK)?;
    Ok(to)
}

fn before(deployments: &[Deployment]) -> Result<String, String> {
    let (now, earlier) = deployments.split_last().ok_or("there is no deployment")?;
    // The one before is the one that was left because something was wrong with it.
    if let Some(version) = now.alone().filter(|_| now.message.starts_with(BACK)) {
        return Err(format!("{version} was put back already, and has all requests. Name the version that should have them instead"));
    }
    let other = earlier.iter().rev().filter_map(Deployment::alone).find(|version| now.alone() != Some(version));
    other.map(str::to_owned).ok_or_else(|| "none of the last deployments had another version alone: name one".to_owned())
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    /// Notes what is done, and fails at the one that begins with `fails`.
    #[derive(Default)]
    struct Noted {
        /// After so many things done the deployments are listed like this.
        listed_after: Option<(usize, Result<(), String>)>,
        deployments: RefCell<Vec<Deployment>>,
        fails: Vec<&'static str>,
        done: RefCell<Vec<String>>,
        /// After so many things done somebody else does this.
        other_after: Cell<Option<usize>>,
        other: RefCell<Option<Deployment>>,
    }

    impl Noted {
        fn after(deployments: Vec<Deployment>) -> Noted {
            Noted { deployments: RefCell::new(deployments), ..Noted::default() }
        }
        fn note(&self, what: String) -> Result<(), String> {
            let fails = self.fails.iter().any(|one| what.starts_with(one));
            self.done.borrow_mut().push(what);
            if self.other_after.get() == Some(self.done.borrow().len()) {
                let other = self.other.borrow().clone();
                self.deployments.borrow_mut().extend(other);
            }
            if fails { Err("no".to_owned()) } else { Ok(()) }
        }
    }

    impl Cloudflare for Noted {
        fn deployments(&self) -> Result<Vec<Deployment>, String> {
            match &self.listed_after {
                Some((after, listed)) if self.done.borrow().len() >= *after => listed.clone().map(|()| Vec::new()),
                _ => Ok(self.deployments.borrow().clone()),
            }
        }
        fn upload(&self, message: &str) -> Result<String, String> {
            self.note(format!("upload {message}")).map(|()| "new".to_owned())
        }
        fn split(&self, shares: &[(&str, u8)], message: &str) -> Result<(), String> {
            let all = shares.iter().map(|(version, share)| ((*version).to_owned(), f64::from(*share))).collect();
            self.deployments.borrow_mut().push(Deployment { id: "its".to_owned(), shares: all, message: message.to_owned() });
            let shares: Vec<_> = shares.iter().map(|(version, share)| format!("{version}={share}")).collect();
            self.note(format!("split {}", shares.join(" ")))
        }
        fn put_back(&self, version: &str, message: &str) -> Result<(), String> {
            self.note(format!("back {version}"))?;
            self.deployments.borrow_mut().push(Deployment { message: message.to_owned(), ..alone(version) });
            Ok(())
        }
        fn try_out(&mut self, version: &str) -> Result<(), String> {
            self.note(format!("try {version}"))
        }
        fn watch(&mut self, version: &str, enough: usize) -> Result<usize, String> {
            self.note(format!("watch {version} {enough}")).map(|()| enough)
        }
    }

    const ALL: [&str; 8] = [
        "upload main",
        "split old=100 new=0",
        "try new",
        "split old=90 new=10",
        "watch new 20",
        "split old=0 new=100",
        "watch new 0",
        "split new=100",
    ];

    fn alone(version: &str) -> Deployment {
        Deployment { id: format!("{version} alone"), shares: vec![(version.to_owned(), 100.0)], message: "main".to_owned() }
    }

    fn shared(old: &str, new: &str, share: u8) -> Deployment {
        let shares = vec![(old.to_owned(), f64::from(100 - share)), (new.to_owned(), f64::from(share))];
        Deployment { id: format!("{old} {new} {share}"), shares, message: "main".to_owned() }
    }

    #[test]
    fn a_new_version_gets_its_requests_in_steps() {
        let mut cloudflare = Noted::after(vec![alone("older"), alone("old")]);
        assert_eq!(roll_out(&mut cloudflare, "main").unwrap(), "new");
        assert_eq!(*cloudflare.done.borrow(), ALL);
        assert_eq!(back(&cloudflare, None).unwrap(), "old");
    }

    #[test]
    fn whatever_fails_the_old_version_has_all_requests_again() {
        for at in 1..ALL.len() {
            let mut cloudflare = Noted { fails: vec![ALL[at]], ..Noted::after(vec![alone("older"), alone("old")]) };
            let why = roll_out(&mut cloudflare, "main").unwrap_err();
            assert!(why.ends_with("old has all requests again"), "{why}");
            let done = cloudflare.done.borrow().clone();
            assert_eq!(done[..=at], ALL[..=at]);
            assert_eq!(done[at + 1..], ["back old"]);
            // To be sure, and it must not bring the new one.
            assert!(back(&cloudflare, None).unwrap_err().starts_with("old was put back already"));
            assert_eq!(*cloudflare.done.borrow(), done);
        }
    }

    #[test]
    fn without_a_list_of_deployments_the_old_version_is_put_back() {
        for listed in [Ok(()), Err("no".to_owned())] {
            // Before a split, and when something was wrong already.
            for (after, fails) in [(3, vec![]), (5, vec!["watch"]), (7, vec![])] {
                let listed_after = Some((after, listed.clone()));
                let mut cloudflare = Noted { listed_after, fails, ..Noted::after(vec![alone("old")]) };
                let why = roll_out(&mut cloudflare, "main").unwrap_err();
                assert!(why.ends_with("old has all requests again"), "{why}");
                assert_eq!(cloudflare.done.borrow()[after..], ["back old"]);
            }
        }
    }

    #[test]
    fn who_cant_be_put_back_is_told_of() {
        let mut cloudflare = Noted { fails: vec!["watch", "back"], ..Noted::after(vec![alone("old")]) };
        let why = roll_out(&mut cloudflare, "main").unwrap_err();
        assert!(why.contains("STILL BE IN USE") && why.ends_with("`back old`"), "{why}");
    }

    #[test]
    fn nothing_is_done_without_an_upload_or_beside_another_deploy() {
        // The last step of the other one is no exception: nobody knows yet whether its version is good.
        let others = [shared("old", "other", 10), shared("old", "other", 100)].map(|other| (vec![alone("old"), other], 0));
        for (deployments, done) in [(vec![], 0), (vec![alone("old")], 1)].into_iter().chain(others) {
            let mut cloudflare = Noted { fails: vec!["upload"], ..Noted::after(deployments) };
            roll_out(&mut cloudflare, "main").unwrap_err();
            assert_eq!(cloudflare.done.borrow().len(), done);
        }
    }

    #[test]
    fn what_somebody_else_did_meanwhile_is_left_alone() {
        // Another deploy, and somebody who puts the old version back by hand.
        for other in [shared("old", "other", 0), Deployment { message: BACK.to_owned(), ..alone("old") }] {
            let other = Deployment { id: "others".to_owned(), ..other };
            // Before each split, and while it is watched with all requests.
            for after in [1, 3, 5, 7] {
                for fails in [vec![], vec![ALL[after - 1]]] {
                    if after == 1 && !fails.is_empty() {
                        continue;
                    }
                    let mut cloudflare = Noted { fails, ..Noted::after(vec![alone("old")]) };
                    (cloudflare.other_after, cloudflare.other) = (Cell::new(Some(after)), RefCell::new(Some(other.clone())));
                    let why = roll_out(&mut cloudflare, "main").unwrap_err();
                    assert!(why.contains("somebody else has changed"), "{why}");
                    assert_eq!(*cloudflare.done.borrow(), ALL[..after]);
                }
            }
        }
    }

    #[test]
    fn back_is_to_the_last_other_version_that_had_all_requests() {
        let steps = [0, 10, 100].map(|share| shared("old", "new", share));
        let rolled_out = [vec![alone("older"), alone("old")], steps.to_vec(), vec![alone("new")]].concat();
        for (until, to) in
            [(6, Some("old")), (5, Some("old")), (4, Some("old")), (3, Some("old")), (2, Some("older")), (1, None), (0, None)]
        {
            assert_eq!(before(&rolled_out[..until]).ok().as_deref(), to, "{until}");
        }
        let cloudflare = Noted::after(rolled_out.clone());
        assert_eq!(back(&cloudflare, None).unwrap(), "old");
        back(&cloudflare, None).unwrap_err();
        assert_eq!(back(&cloudflare, Some("oldest".to_owned())).unwrap(), "oldest");
        assert_eq!(*cloudflare.done.borrow(), ["back old", "back oldest"]);
    }
}
