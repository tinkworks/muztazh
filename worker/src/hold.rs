//! The hold on new versions: most malicious releases are found within days, so one is let through only 3 days after it was
//! published. What is urgent, or our own, is on a list in R2 that lets it through at once.

use std::cell::RefCell;
use std::rc::Rc;

use js_sys::Date;
use muztazh_tokens::{date, words};
use web_sys::{Response, console};

use crate::cloudflare::{Env, now, within};
use crate::fail::{Fail, said};
use crate::maven;
use crate::publisher::{is_by, publisher};

/// Where R2 has the list. No path that a client asks for is under this name.
const LIST: &str = "let-through";
/// Seconds a list is used without asking for a newer one, if an index isn't used for less; and the milliseconds R2 has to
/// give it.
const FRESH: f64 = 60.0;
const WAIT: u32 = 3_000;
/// Seconds an index is good for.
pub(crate) const INDEX: f64 = 300.0;
/// Seconds that a crate's index may still be given out after that, while the new one is asked for: a night, so that the first
/// build of a morning doesn't wait for hundreds of them.
const MEANWHILE: f64 = 12.0 * 3600.0;
/// The first word about a version that is held. Programs look for it, as mek does: it stays as it is.
pub(crate) const HELD: &str = "muztazh-held:";
/// Seconds a version is held.
const HOLD: f64 = 3.0 * 24.0 * 3600.0;

/// Lines `FORMAT NAME VERSION`, as `cargo serde 1.0.230`, `maven org.slf4j:slf4j-api 2.1.0` and
/// `github bazelbuild/rules_cc 0.1.1`. A name may end with `*`, and a version may be `*`. Or `FORMAT from PUBLISHER`, as
/// `cargo from github:tinkworks`, `cargo from user:42` and `maven from org.slf4j`.
#[derive(Default)]
struct Through {
    lines: Vec<[String; 3]>,
    /// Whose crates are let through.
    from: Vec<String>,
    /// Whether R2 gave the list, if only an empty one.
    is_known: bool,
}

impl Through {
    /// The list, and the numbers of the lines that can't be read. A slip in one must not hold what the others let through.
    fn read(text: &str) -> (Through, Vec<usize>) {
        let (mut all, mut from, mut bad) = (Vec::new(), Vec::new(), Vec::new());
        for (at, line) in text.lines().enumerate() {
            match words(line)[..] {
                [] => {}
                // There is a crate `from` too, with numbers for versions.
                ["cargo", "from", who] if who != "*" && !who.starts_with(|first: char| first.is_ascii_digit()) => match publisher(who) {
                    Some(who) => from.push(who),
                    None => bad.push(at + 1),
                },
                ["maven", "from", group] if is_group(group) => {
                    all.extend([":*", ".*"].map(|rest| ["maven".to_owned(), format!("{group}{rest}"), "*".to_owned()]));
                }
                ["maven", "from", _] => bad.push(at + 1),
                // `*` alone would be every package there is.
                [format, name, version]
                    if matches!(format, "cargo" | "maven" | "github") && name != "*" && (version == "*" || !version.contains('*')) =>
                {
                    // To GitHub names in capitals are the same.
                    let name = if format == "github" { name.to_ascii_lowercase() } else { name.to_owned() };
                    all.push([format.to_owned(), name, version.to_owned()]);
                }
                _ => bad.push(at + 1),
            }
        }
        (Through { lines: all, from, is_known: true }, bad)
    }

    fn has(&self, format: &str, name: &str, version: &str) -> bool {
        self.lines.iter().any(|[f, n, v]| f == format && is_it(n, name) && (v == "*" || v == version))
    }

    /// Whether there may be a line on a crate, for whichever version. In the address of an index its name has no capitals.
    fn names_crate(&self, name: &str) -> bool {
        !self.is_known || self.lines.iter().any(|[f, n, _]| f == "cargo" && is_it(&n.to_ascii_lowercase(), &name.to_ascii_lowercase()))
    }
}

/// Groups that are of everybody: Central gives out those below them.
const SHARED: [&str; 5] = ["com.github", "io.github", "io.gitlab", "io.bitbucket", "io.gitee"];

/// Whether a group of Maven's can be somebody's own, with all below it.
fn is_group(group: &str) -> bool {
    let is_part = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    group.contains('.') && group.split('.').all(is_part) && !SHARED.contains(&group)
}

/// Whether a line's name, which may end with `*`, is this one's.
fn is_it(line: &str, name: &str) -> bool {
    line.strip_suffix('*').map_or(line == name, |start| name.starts_with(start))
}

thread_local! {
    /// With the time at which it was asked for.
    static THROUGH: RefCell<Option<(Rc<Through>, f64)>> = const { RefCell::new(None) };
}

/// Milliseconds that an index is good for.
pub(crate) struct Good {
    pub(crate) index: f64,
    /// A crate's index, if the list of what is let through has no line on it. What is new in it is held for days, so it
    /// may be seen later. Never longer than the hold.
    pub(crate) held: f64,
}

impl Good {
    pub(crate) fn read(env: &Env) -> Result<Good, Fail> {
        Ok(Good::of(env.seconds("INDEX_SECONDS", INDEX)?, env.seconds("HOLD_SECONDS", HOLD)?))
    }

    fn of(index: f64, hold: f64) -> Good {
        Good { index, held: (12.0 * index).min(hold).max(index) }
    }

    /// Whether a crate's index that is good for so many seconds more was checked longer ago than one is good for that has a line
    /// on the list.
    pub(crate) fn is_due_soon(&self, seconds: f64) -> bool {
        self.held - seconds * 1000.0 >= self.index
    }

    /// Whether it was checked while it was asked for, or may have been: the time counts from the start of a check, which may
    /// take nearly a minute.
    pub(crate) fn is_just_checked(&self, seconds: f64) -> bool {
        self.held - seconds * 1000.0 <= 60_000.0
    }

    /// These seconds, or those of an index if they are fewer.
    pub(crate) fn at_most(&self, seconds: &str) -> String {
        at_most(seconds, self.index / 1000.0)
    }

    /// For how many seconds a crate's index is still good that has a line on the list, if it would be for so many without.
    pub(crate) fn less(&self, seconds: &str) -> String {
        let less = (self.held - self.index) / 1000.0;
        format!("{:.0}", (seconds.parse().unwrap_or(0.0_f64) - less).max(0.0))
    }
}

pub(crate) fn at_most(seconds: &str, most: f64) -> String {
    format!("{:.0}", seconds.parse().unwrap_or(0.0_f64).min(most))
}

/// For how many seconds more than it is good a crate's index may be given out, if versions are held for so many milliseconds.
fn meanwhile(hold: f64) -> f64 {
    MEANWHILE.min(hold / 1000.0)
}

/// The same in milliseconds, by the settings.
pub(crate) fn meanwhile_of(env: &Env) -> Result<f64, Fail> {
    Ok(meanwhile(env.seconds("HOLD_SECONDS", HOLD)?) * 1000.0)
}

pub(crate) struct Hold {
    /// What was published after this is held.
    after: String,
    milliseconds: f64,
    through: Rc<Through>,
}

impl Hold {
    /// `None` if the settings turn it off.
    pub(crate) async fn now(env: &Env) -> Result<Option<Hold>, Fail> {
        let milliseconds = env.seconds("HOLD_SECONDS", HOLD)?;
        if milliseconds <= 0.0 {
            return Ok(None);
        }
        let through = through(env).await;
        Ok(Some(Hold { after: time(now() - milliseconds), milliseconds, through }))
    }

    /// The time of `is_new` in seconds since 1970.
    pub(crate) fn after(&self) -> f64 {
        (now() - self.milliseconds) / 1000.0
    }

    /// For how many seconds an old index does while the new one is asked for, if nobody misses what is new in it: that would be
    /// held for longer.
    pub(crate) fn meanwhile(&self) -> f64 {
        meanwhile(self.milliseconds)
    }

    /// The same for the file of a crate's version that was published then: for as long as versions are held. Not if the list may
    /// have a line on the crate. A publisher on the list isn't looked for: one old file is given out then if theirs was deleted and
    /// published again, and who asked for it knows its hash.
    pub(crate) fn meanwhile_file(&self, name: &str, published: Option<&str>) -> f64 {
        let is_old = published.is_some_and(|published| !self.is_new(published));
        if is_old && !self.names_crate(name) { self.milliseconds / 1000.0 } else { 0.0 }
    }

    /// Whether something published then is so new that it may be held.
    pub(crate) fn is_new(&self, published: &str) -> bool {
        is_after(published, &self.after)
    }

    /// Whether a version is held.
    pub(crate) fn has(&self, format: &str, name: &str, version: &str, published: Option<&str>) -> bool {
        published.is_some_and(|published| self.is_new(published)) && !self.through.has(format, name, version)
    }

    /// Whether the list may have a line on a crate, for whichever version: nobody knows while it can't be read.
    pub(crate) fn names_crate(&self, name: &str) -> bool {
        self.through.names_crate(name)
    }

    /// Whether it matters who published a crate's version that is held by its name.
    pub(crate) fn asks_who(&self) -> bool {
        !self.through.from.is_empty()
    }

    /// Whether the list lets through what this one publishes.
    pub(crate) fn is_from(&self, by: &str) -> bool {
        self.through.from.iter().any(|line| is_by(line, by))
    }

    /// Whether the list lets a version of Maven's through.
    pub(crate) fn lets_through(&self, asked: &maven::Asked) -> bool {
        asked.package().is_some_and(|(name, version)| self.through.has("maven", &name, version))
    }

    /// Refuses a version of Maven's that was published then.
    pub(crate) fn check(&self, asked: &maven::Asked, published: Option<&str>) -> Result<(), Fail> {
        match (asked.package(), published) {
            (Some((name, version)), Some(at)) if self.has("maven", &name, version, published) => Err(self.refusal(&name, version, at)),
            _ => Ok(()),
        }
    }

    /// Whether something at this time was within the days that versions are held.
    pub(crate) fn is_recent(&self, milliseconds: f64) -> bool {
        now() - milliseconds < self.milliseconds
    }

    pub(crate) fn refusal(&self, name: &str, version: &str, published: &str) -> Fail {
        let until = time(Date::parse(published) + self.milliseconds);
        Fail::Refused(format!(
            "{HELD} {name} {version} was published at {published}. muztazh holds new versions, and lets this one through at {until}"
        ))
    }
}

/// Seconds since 1970, if this is a time in UTC, as `2026-12-08T22:29:31Z`: these sort as the times do.
#[expect(clippy::cast_precision_loss, reason = "a year has 4 digits")]
pub(crate) fn seconds(text: &str) -> Option<f64> {
    let form = text.bytes().zip(*b"0000-00-00T00:00:00").all(|(b, form)| if form == b'0' { b.is_ascii_digit() } else { b == form });
    let more = text.get(19..)?.strip_suffix('Z')?;
    let digits = |more: &str| !more.is_empty() && more.bytes().all(|b| b.is_ascii_digit());
    if !form || !(more.is_empty() || more.strip_prefix('.').is_some_and(digits)) {
        return None;
    }
    let part = |from: usize, max: u64| text[from..from + 2].parse::<u64>().ok().filter(|part| *part < max);
    let (hours, minutes, seconds) = (part(11, 24)?, part(14, 60)?, part(17, 60)?);
    Some((((date::read(&text[..10])? * 24 + hours) * 60 + minutes) * 60 + seconds) as f64)
}

pub(crate) fn is_time(text: &str) -> bool {
    seconds(text).is_some()
}

/// To the second. What isn't a time is after nothing.
fn is_after(published: &str, after: &str) -> bool {
    is_time(published) && published.get(..19) > after.get(..19)
}

/// When a file was published, by its registry's `Last-Modified`.
pub(crate) fn published(response: &Response) -> Result<Option<String>, Fail> {
    let at = response.headers().get("last-modified")?.map(|at| Date::parse(&at));
    Ok(at.filter(|at| at.is_finite()).map(time))
}

pub(crate) fn time(milliseconds: f64) -> String {
    let date = Date::new(&milliseconds.into());
    if date.get_time().is_nan() {
        // What JavaScript reads as no time would make it throw here.
        return "an unknown time".to_owned();
    }
    let text = String::from(date.to_iso_string());
    text.get(..19).map_or(text.clone(), |seconds| format!("{seconds}Z"))
}

/// The list in R2, or this instance's copy of a minute ago. Without either nothing is let through: that is said in the
/// log, and a version that is held can wait.
async fn through(env: &Env) -> Rc<Through> {
    let at = now();
    let old = THROUGH.with_borrow(Clone::clone);
    let fresh = env.seconds("INDEX_SECONDS", FRESH).unwrap_or_default().min(FRESH * 1000.0);
    if let Some((through, _)) = old.as_ref().filter(|(_, asked)| at - asked < fresh) {
        return Rc::clone(through);
    }
    let text = async {
        let Some(kept) = env.files().get(LIST).await? else { return Ok(String::new()) };
        Ok::<_, wasm_bindgen::JsValue>(kept.text().await?.as_string().unwrap_or_default())
    };
    let why = match within(WAIT, text).await {
        Ok(Some(Ok(text))) => {
            let (through, bad) = Through::read(&text);
            if !bad.is_empty() {
                console::error_1(&format!("{LIST}: not `FORMAT NAME VERSION`, nor `FORMAT from PUBLISHER`: lines {bad:?}").into());
            }
            let through = Rc::new(through);
            THROUGH.set(Some((Rc::clone(&through), at)));
            return through;
        }
        Ok(Some(Err(error))) | Err(error) => said(&error),
        Ok(None) => format!("no answer in {} s", WAIT / 1000),
    };
    console::error_1(&format!("{LIST}: {why}").into());
    let through = old.map_or_default(|(through, _)| through);
    THROUGH.set(Some((Rc::clone(&through), at)));
    through
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_lets_through_what_it_names_and_nothing_else() {
        let (list, bad) = Through::read(
            "# ours\ncargo our-* *\n\ncargo serde 1.0.2 # urgent\ncargo x\ncargo * *\nnpm a 1\ncargo x 1.0.*\nmaven org.ours:* *\n",
        );
        assert_eq!(bad, [5, 6, 7, 8]);
        assert!(list.has("maven", "org.ours:x", "1") && !list.has("maven", "org.ours.not:x", "1"));
        for (name, version) in [("our-crate", "9.0.0"), ("our-", "1.0.0"), ("serde", "1.0.2")] {
            assert!(list.has("cargo", name, version), "{name}");
        }
        for (name, version) in [("our", "1.0.0"), ("serde", "1.0.3"), ("serde_json", "1.0.2"), ("x", "1.0.0")] {
            assert!(!list.has("cargo", name, version), "{name}");
        }
        assert!(!list.has("maven", "serde", "1.0.2"));
    }

    #[test]
    fn how_long_ago_an_index_was_checked() {
        let good = Good::of(300_000.0, 259_200_000.0);
        let of = |seconds| (good.is_just_checked(seconds), good.is_due_soon(seconds));
        assert_eq!([of(3600.0), of(3540.0), of(3539.0)], [(true, false), (true, false), (false, false)]);
        assert_eq!([of(3301.0), of(3300.0), of(0.0)], [(false, false), (false, true), (false, true)]);
    }

    #[test]
    fn a_list_names_publishers() {
        let text = "cargo from github:Ours\ncargo from user:42\nmaven from org.ours\ncargo from 1.0.0\n\
                    cargo from ours\ncargo from user:me\ncargo from github:*\nmaven from org\nmaven from org.ours.*\nmaven from io.github\n\
                    maven from io.github.ours\nmaven from org:ours\n";
        let (list, bad) = Through::read(text);
        assert_eq!((bad, list.from.join(" ").as_str()), (vec![5, 6, 7, 8, 9, 10, 12], "github:ours user:42"));
        for (name, is_in) in [
            ("org.ours:x", true),
            ("org.ours.sub:x", true),
            ("org.oursnot:x", false),
            ("org:ours", false),
            ("io.github.ours:x", true),
            ("io.github.oursnot:x", false),
        ] {
            assert_eq!(list.has("maven", name, "1"), is_in, "{name}");
        }
        // The crate of that name, and only that version of it.
        assert!(list.has("cargo", "from", "1.0.0") && !list.has("cargo", "from", "1.0.1") && !list.has("cargo", "x", "1.0.0"));
    }

    #[test]
    fn a_crate_is_named_by_any_line_on_it_and_while_the_list_is_unknown() {
        let (list, _) = Through::read("cargo Our-* *\ncargo Serde 1.0.2\nmaven x *\n");
        assert_eq!(["our-crate", "serde", "serde_json", "x"].map(|name| list.names_crate(name)), [true, true, false, false]);
        assert!(!Through::read("").0.names_crate("serde") && Through::default().names_crate("serde"));
    }

    #[test]
    fn an_index_of_what_is_held_is_good_for_longer_but_not_than_the_hold() {
        let held = |index: f64, hold: f64| Good::of(index * 1000.0, hold * 1000.0).held / 1000.0;
        assert_eq!((held(300.0, 259_200.0), held(300.0, 600.0)), (3600.0, 600.0));
        // Without a hold, and with one that is over sooner than an index is checked.
        assert_eq!((held(300.0, 0.0), held(300.0, 2.0), held(0.0, 259_200.0)), (300.0, 300.0, 0.0));
        let good = Good::of(300_000.0, 259_200_000.0);
        assert_eq!(["3600", "3310", "3300", "12", ""].map(|left| good.less(left)), ["300", "10", "0", "0", "0"]);
        assert_eq!(["3600", "60"].map(|left| good.at_most(left)), ["300", "60"]);
    }

    #[test]
    fn times_are_compared_to_the_second() {
        assert_eq!((seconds("1970-01-01T00:00:00Z"), seconds("2026-12-29T13:02:03.9Z")), (Some(0.0), Some(1_798_549_323.0)));
        let after = "2026-12-26T10:00:00Z";
        for (published, new) in [
            ("2026-12-26T10:00:01Z", true),
            ("2027-01-01T00:00:00Z", true),
            ("2026-12-26T10:00:00Z", false),
            ("2026-12-26T09:59:59.999Z", false),
            ("2025-12-31T23:59:59Z", false),
            ("yesterday", false),
            ("unknown-but-as-long-Z", false),
            ("9999-99-99T00:00:00Z", false),
            ("2027-02-31T00:00:00Z", false),
            ("2027-01-01T24:00:00Z", false),
            ("2027-01-01T00:00:00+Z", false),
            ("2027-01-01T00:00:00.Z", false),
            ("2027-01-0éT00:00:00Z", false),
            ("2027-01-01T00:00:00.5Z", true),
            ("9999-12-31 00:00:00Z", false),
            ("", false),
        ] {
            assert_eq!(is_after(published, after), new, "{published}");
        }
    }
}
