//! Puts a new version of the Worker on Cloudflare step by step, and the old one back when something is wrong.
//!
//! The new one is asked while no client gets it, then it has a tenth of the requests, then all. Whatever fails on the way, its
//! own errors among them, gives all requests to the old one again.

/// Percent of the requests that the new version has first.
const SHARE: u8 = 10;
/// How many requests of clients it must have had then. Without any, nothing would be known about it.
const ENOUGH: usize = 20;

/// A version's name, and its share of the requests in percent.
pub(crate) type Share = (String, u8);

/// What is done on Cloudflare.
pub(crate) trait Cloudflare {
    /// The deployments, the newest last.
    fn deployments(&self) -> Result<Vec<Vec<Share>>, String>;
    /// Uploads the packed Worker, and returns the name of this version. Nobody gets it yet.
    fn upload(&self, message: &str) -> Result<String, String>;
    fn split(&self, shares: &[Share], message: &str) -> Result<(), String>;
    /// Gives all requests to this version, and doesn't wait for what the other one has begun.
    fn put_back(&self, version: &str, message: &str) -> Result<(), String>;
    /// Asks this version itself, whatever its share, and begins to watch it.
    fn try_out(&mut self, version: &str) -> Result<(), String>;
    /// Watches it for a while, and until it had so many requests of clients. Returns how many it had.
    fn watch(&mut self, version: &str, enough: usize) -> Result<usize, String>;
}

/// Returns the name of the new version, which has all requests then.
pub(crate) fn roll_out(cloudflare: &mut impl Cloudflare, message: &str) -> Result<String, String> {
    let now = cloudflare.deployments()?.pop().ok_or("there is no deployment yet: the first one is made with `wrangler deploy`")?;
    let [(old, 100)] = now.as_slice() else {
        return Err(format!("two versions are in use, {now:?}: another deploy is under way, or was broken off. `back` ends it"));
    };
    let new = cloudflare.upload(message)?;
    println!("{new}: uploaded. {old} has all requests");
    steps(cloudflare, old, &new, message).map_err(|why| match cloudflare.put_back(old, &format!("back from {new}")) {
        Ok(()) => format!("{new}: {why}\n{old} has all requests again"),
        Err(error) => format!("{new}: {why}\nAND IT IS STILL IN USE: {error}\nTry `back {old}`"),
    })?;
    Ok(new)
}

fn steps(cloudflare: &mut impl Cloudflare, old: &str, new: &str, message: &str) -> Result<(), String> {
    let shares = |share| [(old.to_owned(), 100 - share), (new.to_owned(), share)];
    cloudflare.split(&shares(0), message)?;
    cloudflare.try_out(new)?;
    println!("{new}: answers as it should");
    cloudflare.split(&shares(SHARE), message)?;
    println!("{new}: has {SHARE}% of the requests, and needs {ENOUGH} of clients");
    println!("{new}: {} requests of clients without an error", cloudflare.watch(new, ENOUGH)?);
    cloudflare.split(&[(new.to_owned(), 100)], message)?;
    println!("{new}: has all requests");
    println!("{new}: {} more without an error", cloudflare.watch(new, 0)?);
    Ok(())
}

/// Gives all requests to this version, or else to the last one that had them all before. Returns its name.
pub(crate) fn back(cloudflare: &impl Cloudflare, version: Option<String>) -> Result<String, String> {
    let to = match version {
        Some(version) => version,
        None => before(&cloudflare.deployments()?).ok_or("none of the last deployments had another version alone: name one")?,
    };
    cloudflare.put_back(&to, "back")?;
    Ok(to)
}

fn before(deployments: &[Vec<Share>]) -> Option<String> {
    let (now, earlier) = deployments.split_last()?;
    let alone = |shares: &[Share]| if let [(version, 100)] = shares { Some(version.clone()) } else { None };
    earlier.iter().rev().filter_map(|shares| alone(shares)).find(|version| alone(now).as_ref() != Some(version))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Notes what is done, and fails at the one that begins with `fails`.
    #[derive(Default)]
    struct Noted {
        deployments: Vec<Vec<Share>>,
        fails: Vec<&'static str>,
        done: RefCell<Vec<String>>,
    }

    impl Noted {
        fn note(&self, what: String) -> Result<(), String> {
            let fails = self.fails.iter().any(|one| what.starts_with(one));
            self.done.borrow_mut().push(what);
            if fails { Err("no".to_owned()) } else { Ok(()) }
        }
    }

    impl Cloudflare for Noted {
        fn deployments(&self) -> Result<Vec<Vec<Share>>, String> {
            Ok(self.deployments.clone())
        }
        fn upload(&self, message: &str) -> Result<String, String> {
            self.note(format!("upload {message}")).map(|()| "new".to_owned())
        }
        fn split(&self, shares: &[Share], _: &str) -> Result<(), String> {
            let shares: Vec<_> = shares.iter().map(|(version, share)| format!("{version}={share}")).collect();
            self.note(format!("split {}", shares.join(" ")))
        }
        fn put_back(&self, version: &str, _: &str) -> Result<(), String> {
            self.note(format!("back {version}"))
        }
        fn try_out(&mut self, version: &str) -> Result<(), String> {
            self.note(format!("try {version}"))
        }
        fn watch(&mut self, version: &str, enough: usize) -> Result<usize, String> {
            self.note(format!("watch {version} {enough}")).map(|()| enough)
        }
    }

    const ALL: [&str; 7] =
        ["upload main", "split old=100 new=0", "try new", "split old=90 new=10", "watch new 20", "split new=100", "watch new 0"];

    fn alone(version: &str) -> Vec<Share> {
        vec![(version.to_owned(), 100)]
    }

    fn shared(old: &str, new: &str, share: u8) -> Vec<Share> {
        vec![(old.to_owned(), 100 - share), (new.to_owned(), share)]
    }

    #[test]
    fn a_new_version_gets_its_requests_in_steps() {
        let mut cloudflare = Noted { deployments: vec![alone("older"), alone("old")], ..Noted::default() };
        assert_eq!(roll_out(&mut cloudflare, "main").unwrap(), "new");
        assert_eq!(*cloudflare.done.borrow(), ALL);
    }

    #[test]
    fn whatever_fails_the_old_version_has_all_requests_again() {
        for at in 1..ALL.len() {
            let mut cloudflare = Noted { deployments: vec![alone("old")], fails: vec![ALL[at]], ..Noted::default() };
            let why = roll_out(&mut cloudflare, "main").unwrap_err();
            assert!(why.ends_with("old has all requests again"), "{why}");
            let done = cloudflare.done.borrow();
            assert_eq!(done[..=at], ALL[..=at]);
            assert_eq!(done[at + 1..], ["back old"]);
        }
    }

    #[test]
    fn who_cant_be_put_back_is_told_of() {
        let mut cloudflare = Noted { deployments: vec![alone("old")], fails: vec!["watch", "back"], ..Noted::default() };
        let why = roll_out(&mut cloudflare, "main").unwrap_err();
        assert!(why.contains("STILL IN USE") && why.ends_with("`back old`"), "{why}");
    }

    #[test]
    fn nothing_is_done_without_an_upload_or_beside_another_deploy() {
        for (deployments, done) in [(vec![], 0), (vec![alone("old"), shared("old", "other", 10)], 0), (vec![alone("old")], 1)] {
            let mut cloudflare = Noted { deployments, fails: vec!["upload"], ..Noted::default() };
            roll_out(&mut cloudflare, "main").unwrap_err();
            assert_eq!(cloudflare.done.borrow().len(), done);
        }
    }

    #[test]
    fn back_is_to_the_last_other_version_that_had_all_requests() {
        let rolled_out = [alone("older"), alone("old"), shared("old", "new", 0), shared("old", "new", 10), alone("new")];
        for (until, to) in [(5, Some("old")), (4, Some("old")), (3, Some("old")), (2, Some("older")), (1, None), (0, None)] {
            assert_eq!(before(&rolled_out[..until]).as_deref(), to, "{until}");
        }
        let cloudflare = Noted { deployments: rolled_out.to_vec(), ..Noted::default() };
        assert_eq!(back(&cloudflare, None).unwrap(), "old");
        assert_eq!(back(&cloudflare, Some("oldest".to_owned())).unwrap(), "oldest");
        assert_eq!(*cloudflare.done.borrow(), ["back old", "back oldest"]);
    }
}
