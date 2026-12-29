//! The hold on new versions: most malicious releases are found within days, so one is let through only 3 days after it was
//! published. What is urgent, or our own, is on a list in R2 that lets it through at once.

use std::cell::RefCell;
use std::rc::Rc;

use js_sys::Date;
use muztazh_tokens::words;
<<<<<<< HEAD
use web_sys::{Response, console};

use crate::cloudflare::{Env, now, within};
use crate::fail::{Fail, said};
use crate::maven;
=======
use web_sys::console;

use crate::cloudflare::{Env, now, within};
use crate::fail::{Fail, said};
>>>>>>> origin/main

/// Where R2 has the list. No path that a client asks for is under this name.
const LIST: &str = "let-through";
/// Seconds a list is used without asking for a newer one, if an index isn't used for less; and the milliseconds R2 has to
/// give it.
const FRESH: f64 = 60.0;
const WAIT: u32 = 3_000;
/// Seconds a version is held.
const HOLD: f64 = 3.0 * 24.0 * 3600.0;

<<<<<<< HEAD
/// Lines `FORMAT NAME VERSION`, as `cargo serde 1.0.230` and `maven org.slf4j:slf4j-api 2.1.0`. A name may end with `*`, and a version may be `*`.
=======
/// Lines `FORMAT NAME VERSION`, as `cargo serde 1.0.230`. A name may end with `*`, and a version may be `*`.
>>>>>>> origin/main
#[derive(Default)]
struct Through(Vec<[String; 3]>);

impl Through {
    /// The list, and the numbers of the lines that can't be read. A slip in one must not hold what the others let through.
    fn read(text: &str) -> (Through, Vec<usize>) {
        let (mut all, mut bad) = (Vec::new(), Vec::new());
        for (at, line) in text.lines().enumerate() {
            match words(line)[..] {
                [] => {}
                // `*` alone would be every package there is.
<<<<<<< HEAD
                [format, name, version]
                    if matches!(format, "cargo" | "maven") && name != "*" && (version == "*" || !version.contains('*')) =>
                {
=======
                [format, name, version] if format == "cargo" && name != "*" && (version == "*" || !version.contains('*')) => {
>>>>>>> origin/main
                    all.push([format, name, version].map(str::to_owned));
                }
                _ => bad.push(at + 1),
            }
        }
        (Through(all), bad)
    }

    fn has(&self, format: &str, name: &str, version: &str) -> bool {
        self.0.iter().any(|[f, n, v]| {
            f == format && n.strip_suffix('*').map_or(n == name, |start| name.starts_with(start)) && (v == "*" || v == version)
        })
    }
}

thread_local! {
    /// With the time at which it was asked for.
    static THROUGH: RefCell<Option<(Rc<Through>, f64)>> = const { RefCell::new(None) };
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

    /// Whether something published then is so new that it may be held.
    pub(crate) fn is_new(&self, published: &str) -> bool {
        is_after(published, &self.after)
    }

    /// Whether a version is held.
    pub(crate) fn has(&self, format: &str, name: &str, version: &str, published: Option<&str>) -> bool {
        published.is_some_and(|published| self.is_new(published)) && !self.through.has(format, name, version)
    }

<<<<<<< HEAD
    /// Refuses a version of Maven's that was published then.
    pub(crate) fn check(&self, asked: &maven::Asked, published: Option<&str>) -> Result<(), Fail> {
        match (asked.package(), published) {
            (Some((name, version)), Some(at)) if self.has("maven", &name, version, published) => Err(self.refusal(&name, version, at)),
            _ => Ok(()),
        }
    }

=======
>>>>>>> origin/main
    pub(crate) fn refusal(&self, name: &str, version: &str, published: &str) -> Fail {
        let until = time(Date::parse(published) + self.milliseconds);
        Fail::Held(format!(
            "{name} {version} was published at {published}. muztazh holds new versions, and lets this one through at {until}"
        ))
    }
}

/// Whether this is a time in UTC, as `2026-12-08T22:29:31Z`: these sort as the times do.
pub(crate) fn is_time(text: &str) -> bool {
    let form = text.len() >= 20
        && text.bytes().zip(*b"0000-00-00T00:00:00").all(|(b, form)| if form == b'0' { b.is_ascii_digit() } else { b == form });
    let part = |from: usize| text.get(from..from + 2).and_then(|part| part.parse::<u8>().ok()).unwrap_or(u8::MAX);
    let more = text.get(19..).and_then(|end| end.strip_suffix('Z'));
    let fraction = |more: &str| more.is_empty() || more.strip_prefix('.').is_some_and(|more| !more.is_empty() && more.bytes().all(|b| b.is_ascii_digit()));
    form && more.is_some_and(fraction)
        && (1..=12).contains(&part(5))
        && (1..=31).contains(&part(8))
        && part(11) < 24
        && part(14) < 60
        && part(17) < 60
}

/// To the second. What isn't a time is after nothing.
fn is_after(published: &str, after: &str) -> bool {
    is_time(published) && published.get(..19) > after.get(..19)
}

<<<<<<< HEAD
/// When a file was published, by its registry's `Last-Modified`.
pub(crate) fn published(response: &Response) -> Result<Option<String>, Fail> {
    let at = response.headers().get("last-modified")?.map(|at| Date::parse(&at));
    Ok(at.filter(|at| at.is_finite()).map(time))
}

=======
>>>>>>> origin/main
fn time(milliseconds: f64) -> String {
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
<<<<<<< HEAD
                console::error_1(&format!("{LIST}: not `FORMAT NAME VERSION`: lines {bad:?}").into());
=======
                console::error_1(&format!("{LIST}: not `cargo NAME VERSION`: lines {bad:?}").into());
>>>>>>> origin/main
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
<<<<<<< HEAD
        let (list, bad) = Through::read(
            "# ours\ncargo our-* *\n\ncargo serde 1.0.2 # urgent\ncargo x\ncargo * *\nnpm a 1\ncargo x 1.0.*\nmaven org.ours:* *\n",
        );
        assert_eq!(bad, [5, 6, 7, 8]);
        assert!(list.has("maven", "org.ours:x", "1") && !list.has("maven", "org.ours.not:x", "1"));
=======
        let (list, bad) =
            Through::read("# ours\ncargo our-* *\n\ncargo serde 1.0.2 # urgent\ncargo x\ncargo * *\nnpm a 1\ncargo x 1.0.*\n");
        assert_eq!(bad, [5, 6, 7, 8]);
>>>>>>> origin/main
        for (name, version) in [("our-crate", "9.0.0"), ("our-", "1.0.0"), ("serde", "1.0.2")] {
            assert!(list.has("cargo", name, version), "{name}");
        }
        for (name, version) in [("our", "1.0.0"), ("serde", "1.0.3"), ("serde_json", "1.0.2"), ("x", "1.0.0")] {
            assert!(!list.has("cargo", name, version), "{name}");
        }
        assert!(!list.has("maven", "serde", "1.0.2"));
    }

    #[test]
    fn times_are_compared_to_the_second() {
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
