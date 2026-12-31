//! Maven's lists of versions: what one says, which of its versions may be new, and a list without some of them. A list has no
//! time for each version, only for itself.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Range;

use crate::hold::seconds;

const DAY: f64 = 24.0 * 3600.0;
/// Seconds between a file's upload and the list's change that need no other reason than that a repository takes its time.
const SOON: f64 = DAY / 4.0;
/// Seconds before the newest upload in which others may have been uploaded for the same release.
const TOGETHER: f64 = 2.0 * DAY;
/// Seconds that a file may lie in Central before it is let out: Apache's projects vote on one for days. Older than this, a
/// file isn't new whatever its list says.
pub(crate) const STAGED: f64 = 30.0 * DAY;
/// How many lines of releases are looked at.
const MAX_LINES: usize = 40;
/// How many kinds of version in one line, but for releases.
const MAX_KINDS: usize = 4;
/// In how many of the highest lines more than one kind of early version is looked at. With this the first ends are 95 at
/// most, so that there are dates left to ask for.
const MANY_KINDS: usize = 5;
/// About how many versions' dates are asked for, for one list.
const MAX_ASKED: usize = 120;
/// How many at a time, where only a few of them are likely to be new.
const AT_ONCE: usize = 20;
/// Bytes of a note. R2 has a few KB for it.
const MAX_NOTE: usize = 4_000;

/// What is between `<NAME>` and `</NAME>`, and where that is.
fn between<'a>(text: &'a str, name: &str) -> Option<(Range<usize>, &'a str)> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&close)?;
    Some((start..end, &text[start..end]))
}

/// The versions in a list, the lowest first. Central's are in this order, or in that of their release, and the plugin
/// portal's in that of their letters.
pub(crate) fn versions(text: &str) -> Vec<&str> {
    let mut rest = between(text, "versions").map_or("", |(_, versions)| versions);
    let mut all = Vec::new();
    while let Some((at, version)) = between(rest, "version") {
        all.push(version.trim());
        rest = &rest[at.end..];
    }
    all.sort_by(|a, b| order(a, b));
    all.dedup();
    all
}

/// The numbers and the words of a version: `4`, `2`, `0`, `RC`, `1` in `4.2.0-RC1`.
fn parts(version: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    for part in version.split(|c: char| !c.is_ascii_alphanumeric()) {
        let mut rest = part;
        while let Some(first) = rest.bytes().next() {
            let end = rest.bytes().position(|b| b.is_ascii_digit() != first.is_ascii_digit()).unwrap_or(rest.len());
            parts.push(&rest[..end]);
            rest = &rest[end..];
        }
    }
    parts
}

/// Which version is higher, near enough to what clients say: `1.9` before `1.10-rc1` before `1.10` before `1.10.1`.
fn order(a: &str, b: &str) -> Ordering {
    let is_number = |part: &str| part.as_bytes()[0].is_ascii_digit();
    let (a_parts, b_parts) = (parts(a), parts(b));
    for at in 0..a_parts.len().max(b_parts.len()) {
        let by_part = match (a_parts.get(at), b_parts.get(at)) {
            (Some(a), Some(b)) if is_number(a) && is_number(b) => {
                let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
                a.len().cmp(&b.len()).then_with(|| a.cmp(b))
            }
            (Some(a), Some(b)) if is_number(a) == is_number(b) => a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()),
            // A number is more than nothing, and a word is less.
            (Some(a), _) => {
                if is_number(a) {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (_, Some(b)) => {
                if is_number(b) {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (None, None) => Ordering::Equal,
        };
        if by_part != Ordering::Equal {
            return by_part;
        }
    }
    a.cmp(b)
}

/// When a list says that it last changed, as `2026-12-08T17:04:58Z`.
pub(crate) fn updated(text: &str) -> Option<String> {
    let at = between(text, "lastUpdated")?.1.trim();
    let part = |from: usize, to: usize| &at[from..to];
    (at.len() == 14 && at.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("{}-{}-{}T{}:{}:{}Z", part(0, 4), part(4, 6), part(6, 8), part(8, 10), part(10, 12), part(12, 14)))
        .filter(|at| seconds(at).is_some())
}

/// The line of releases that a version is in, as `7.1`.
fn line(version: &str) -> Vec<&str> {
    parts(version).into_iter().take(2).collect()
}

/// What comes before a release says so: `rc` for `7.1-RC2`, and nothing for a release.
fn kind(version: &str) -> String {
    let word = parts(version).into_iter().find(|part| !part.as_bytes()[0].is_ascii_digit()).unwrap_or_default().to_ascii_lowercase();
    if matches!(&word[..], "final" | "ga" | "release") { String::new() } else { word }
}

/// The last version of each line of releases, and the last release in it: one may follow while there is an early version of
/// the one after it. In the highest lines, the last of each kind. The highest first.
fn ends(versions: &[&str]) -> Vec<usize> {
    let (mut ends, mut lines, mut kinds) = (Vec::new(), 0, Vec::new());
    let mut last = None;
    for (at, version) in versions.iter().enumerate().rev() {
        let line = Some(line(version));
        if line != last {
            (last, lines) = (line, lines + 1);
            kinds.clear();
        }
        if lines > MAX_LINES {
            break;
        }
        let kind = kind(version);
        let max = if lines > MANY_KINDS { 1 } else { MAX_KINDS };
        if !kinds.contains(&kind) && (kinds.len() < max || kind.is_empty()) {
            ends.push(at);
            kinds.push(kind);
        }
    }
    ends
}

/// Finds which versions of a list are new, where nothing but the list is known, by when files were uploaded.
pub(crate) struct Search<'a> {
    versions: &'a [&'a str],
    /// When the list changed.
    changed: Option<f64>,
    /// What was published after this is new.
    after: f64,
    /// When each version that was asked for was uploaded, if its registry says so.
    uploads: BTreeMap<usize, Option<f64>>,
}

impl<'a> Search<'a> {
    pub(crate) fn new(versions: &'a [&'a str], changed: Option<f64>, after: f64) -> Self {
        Search { versions, changed, after, uploads: BTreeMap::new() }
    }

    pub(crate) fn uploaded(&mut self, version: usize, at: Option<f64>) {
        self.uploads.insert(version, at);
    }

    fn newest(&self) -> f64 {
        self.uploads.values().flatten().copied().fold(f64::NEG_INFINITY, f64::max)
    }

    /// Whether the list changed long after the newest upload that was found.
    fn is_unexplained(&self) -> bool {
        self.changed.is_some_and(|changed| changed - self.newest() > SOON)
    }

    /// Which versions to ask for next: the ends, then what comes before those that are new or as new as the newest. If that
    /// doesn't say why the list changed, the others of the lines that were last added to.
    pub(crate) fn next(&self) -> Vec<usize> {
        if self.uploads.is_empty() {
            return ends(self.versions);
        }
        let left = MAX_ASKED.saturating_sub(self.uploads.len());
        let newest = self.newest();
        let near = |at: f64| at > self.after || newest - at < TOGETHER;
        let near = self.uploads.iter().filter(|(_, at)| at.is_some_and(near)).filter_map(|(version, _)| version.checked_sub(1));
        let mut next: Vec<_> = near.filter(|version| !self.uploads.contains_key(version)).take(left).collect();
        if next.is_empty() && self.is_unexplained() {
            let mut lines: Vec<(f64, Vec<&str>)> = Vec::new();
            for (version, at) in &self.uploads {
                let (line, at) = (line(self.versions[*version]), at.unwrap_or(f64::NEG_INFINITY));
                match lines.iter_mut().find(|(_, other)| *other == line) {
                    Some((last, _)) => *last = last.max(at),
                    None => lines.push((at, line)),
                }
            }
            lines.sort_by(|(a, _), (b, _)| b.total_cmp(a));
            let of = |line: Vec<&'a str>| (0..self.versions.len()).rev().filter(move |at| self::line(self.versions[*at]) == line);
            let others = lines.into_iter().flat_map(|(_, line)| of(line));
            next = others.filter(|version| !self.uploads.contains_key(version)).take(left.min(AT_ONCE)).collect();
        }
        next
    }

    /// The new versions, the highest first, and when each was published. Where files `wait` to be let out, a list that
    /// changed long after the newest upload changed because of it.
    pub(crate) fn new_ones(&self, wait: bool) -> Vec<(&'a str, f64)> {
        let newest = self.newest();
        let let_out = self.changed.filter(|changed| wait && self.is_unexplained() && changed - newest < STAGED);
        let uploads = self.uploads.iter().rev().filter_map(|(version, at)| Some((self.versions[*version], (*at)?)));
        let when = |at: f64| let_out.filter(|_| newest - at < TOGETHER).unwrap_or(at);
        uploads.map(|(version, at)| (version, when(at))).filter(|(_, at)| *at > self.after).collect()
    }
}

/// Versions with when they were published, as a note: `1.1=2026-12-28T10:00:00Z 1.2=…`. If there are too many, the first
/// are noted.
pub(crate) fn note<'a>(new: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut note = String::new();
    for (version, at) in new {
        let one = format!("{version}={at} ");
        if note.len() + one.len() <= MAX_NOTE {
            note.push_str(&one);
        }
    }
    note.truncate(note.trim_end().len());
    note
}

pub(crate) fn noted(note: &str) -> impl Iterator<Item = (&str, &str)> {
    note.split(' ').filter_map(|one| one.split_once('='))
}

/// A list without the versions that are held. Where it names one of them as the latest, that is the highest of the others,
/// and a release if there is one.
pub(crate) fn without(text: &str, is_held: impl Fn(&str) -> bool) -> String {
    let Some((at, _)) = between(text, "versions") else { return text.to_owned() };
    let (mut out, mut rest) = (text[..at.start].to_owned(), &text[at.clone()]);
    while let Some((version, name)) = between(rest, "version") {
        let end = version.end + "</version>".len();
        if !is_held(name.trim()) {
            out.push_str(&rest[..end]);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out.push_str(&text[at.end..]);
    let left: Vec<_> = versions(&out).into_iter().map(str::to_owned).collect();
    let is_release = |version: &&String| !version.bytes().any(|b| b.is_ascii_alphabetic());
    for name in ["latest", "release"] {
        if let Some((at, gone)) = between(&out, name).filter(|(_, version)| is_held(version.trim())) {
            let release = left.iter().rev().find(is_release).filter(|_| is_release(&&gone.to_owned()));
            match release.or(left.last()) {
                Some(last) => out.replace_range(at, last),
                None => out.replace_range(at.start - name.len() - 2..at.end + name.len() + 3, ""),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST: &str = "<metadata>\n<version>9</version><versioning><latest>7.1.1</latest><release>7.1.1</release><versions>\n  \
                        <version>7.0.0-M1</version>\n  <version>7.0.0</version>\n  <version>7.0.12</version>\n  \
                        <version>7.1.0</version>\n  <version>7.1.1</version>\n</versions><lastUpdated>20261208170458</lastUpdated>\
                        </versioning></metadata>";

    fn list(versions: &[&str]) -> String {
        format!("<versions><version>{}</version></versions>", versions.join("</version><version>"))
    }

    #[test]
    fn what_a_list_says() {
        assert_eq!(versions(LIST), ["7.0.0-M1", "7.0.0", "7.0.12", "7.1.0", "7.1.1"]);
        assert_eq!(ends(&versions(LIST)), [4, 2, 0]);
        assert_eq!(updated(LIST).as_deref(), Some("2026-12-08T17:04:58Z"));
        for bad in ["", "2026", "2026120817045é", "20269908170458"] {
            assert_eq!(updated(&format!("<lastUpdated>{bad}</lastUpdated>")), None, "{bad}");
        }
        assert_eq!(versions("<metadata/>"), [""; 0]);
    }

    #[test]
    fn versions_in_every_order_are_put_into_one() {
        // As the plugin portal has them, and quarkus in Central.
        let portal = ["4.0.1", "4.0.10", "4.0.2", "4.0.2.1", "4.2.0", "4.2.0-M1", "4.2.0-RC1", "4.2.0-RC2", "4.2.1", "4.10", "4.9"];
        let sorted = ["4.0.1", "4.0.2", "4.0.2.1", "4.0.10", "4.2.0-M1", "4.2.0-RC1", "4.2.0-RC2", "4.2.0", "4.2.1", "4.9", "4.10"];
        assert_eq!(versions(&list(&portal)), sorted);
        assert_eq!(ends(&sorted), [10, 9, 8, 6, 4, 3]);
        for (low, high) in [("1.0-SNAPSHOT", "1.0"), ("1.0", "1.0.1"), ("1.0rc1", "1.0"), ("9", "010"), ("1", "1.0"), ("", "1"), ("x", "1")]
        {
            assert_eq!((order(low, high), order(high, low)), (Ordering::Less, Ordering::Greater), "{low} {high}");
        }
        let many: Vec<_> = (0..100).map(|line| format!("1.{line}")).collect();
        let ends = ends(&many.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!((ends.len(), ends[0]), (MAX_LINES, 99));
        // Words that differ each time.
        assert_eq!(super::ends(&["1.0", "1.0.1-a", "1.0.1-b", "1.0.1-c", "1.0.1-d", "1.0.1-e"]), [5, 4, 3, 2, 0]);
    }

    /// What is found in a list with these versions and days of upload, on day 100 with 3 days of hold: the versions with their
    /// days, and how many were asked for.
    fn found(uploads: &[(&str, f64)], changed: f64, wait: bool) -> (String, usize) {
        let text = list(&uploads.iter().map(|(version, _)| *version).collect::<Vec<_>>());
        let all = versions(&text);
        let mut search = Search::new(&all, Some(changed * DAY), 97.0 * DAY);
        loop {
            let next = search.next();
            if next.is_empty() {
                break;
            }
            for at in next {
                let day = uploads.iter().find(|(version, _)| *version == all[at]).unwrap().1;
                assert!(!search.uploads.contains_key(&at), "{} was asked for before", all[at]);
                search.uploaded(at, Some(day * DAY));
            }
        }
        let new: Vec<_> = search.new_ones(wait).iter().map(|(version, at)| format!("{version}:{}", at / DAY)).collect();
        (new.join(" "), search.uploads.len())
    }

    #[test]
    fn a_list_that_changed_long_after_an_upload_says_when_it_was_let_out() {
        // Tomcat's lines, voted on for days, and what was there before.
        let tomcat = [("11.0.30", 93.2), ("11.0.29", 60.0), ("10.1.63", 93.0), ("10.1.62", 60.0), ("9.0.125", 92.5), ("9.0.124", 60.0)];
        assert_eq!(found(&tomcat, 99.0, true).0, "11.0.30:99 10.1.63:99 9.0.125:99");
        // Two uploaded for one release, the second after the first was looked at.
        assert_eq!(found(&[("1.1", 93.0), ("1.0", 92.0), ("0.9", 80.0)], 99.0, true).0, "1.1:99 1.0:99");
        // Also where the list is too long to look at all of it.
        let long: Vec<_> = (0..200).map(|at| format!("1.0.{at}")).collect();
        let mut long: Vec<_> = long.iter().map(|version| (&version[..], 60.0)).collect();
        long[199].1 = 93.1;
        long.extend([("2.0.1", 93.0), ("2.0.0", 92.0)]);
        assert_eq!(found(&long, 99.0, true), ("2.0.1:99 2.0.0:99 1.0.199:99".to_owned(), MAX_ASKED));
        // Elsewhere nothing waits, and a list can change for other reasons than a version.
        assert_eq!(found(&tomcat, 99.0, false).0, "");
        assert_eq!(found(&[("1.1", 60.0), ("1.0", 50.0)], 99.0, true).0, "");
        // Within hours.
        assert_eq!(found(&[("1.1", 98.9), ("1.0", 50.0)], 99.0, true), ("1.1:98.9".to_owned(), 2));
        // One after the other, without a gap.
        assert_eq!(found(&[("1.3", 99.0), ("1.2", 98.0), ("1.1", 97.5), ("1.0", 50.0)], 99.0, true).0, "1.3:99 1.2:98 1.1:97.5");
    }

    #[test]
    fn a_release_below_an_early_version_of_the_next_is_found() {
        // As Kotlin was on 2026-02-04, and Netty on 2025-04-03.
        let kotlin = [("2.3.20-Beta2", 94.0), ("2.3.20-Beta1", 80.0), ("2.3.10", 100.0), ("2.3.10-RC", 85.0), ("2.3.0", 50.0)];
        assert_eq!(found(&kotlin, 100.0, true).0, "2.3.10:100");
        assert_eq!(found(&[("4.2.0.RC4", 74.0), ("4.2.0.Final", 100.0), ("4.2.0.RC3", 60.0)], 100.0, true).0, "4.2.0.Final:100");
        // A candidate below a later one is no end. It is looked for because nothing else says why the list changed.
        let below = [("2.0.20-RC1", 90.0), ("2.0.20-Beta1", 80.0), ("2.0.10-RC2", 100.0), ("2.0.10-RC1", 70.0), ("2.0.0", 50.0)];
        assert_eq!(found(&below, 100.0, true).0, "2.0.10-RC2:100");
        // And not for ever.
        let many: Vec<_> = (0..500).map(|at| format!("1.0.{at}")).collect();
        let many: Vec<_> = many.iter().map(|version| (&version[..], 50.0)).collect();
        assert_eq!(found(&many, 100.0, true), (String::new(), MAX_ASKED));
        let many: Vec<_> = many.iter().map(|(version, _)| (*version, 100.0)).collect();
        assert_eq!(found(&many, 100.0, true).1, MAX_ASKED);
    }

    /// As the Android Gradle plugin's: over 40 lines, each with every kind.
    #[test]
    fn a_long_list_leaves_dates_to_ask_for() {
        let kinds = ["0-a1", "0-b1", "0-c1", "0-d1", "0-e1", "0", "1-a1"];
        let old: Vec<_> = (0..49).flat_map(|line| kinds.map(|kind| format!("1.{line}.{kind}"))).collect();
        let mut all: Vec<_> = old.iter().map(|version| (&version[..], 50.0)).collect();
        all.extend([("1.49.0-a1", 99.0), ("1.49.0-a2", 99.0)]);
        let names = list(&all.iter().map(|(version, _)| *version).collect::<Vec<_>>());
        assert_eq!(ends(&versions(&names)).len(), 1 + 4 * MAX_KINDS + 35 * 2);
        assert_eq!(found(&all, 99.0, false).0, "1.49.0-a2:99 1.49.0-a1:99");
    }

    #[test]
    fn a_note_is_read_as_it_was_written_and_never_too_long() {
        let new = [("1.1", "2026-12-28T10:00:00Z"), ("1.2", "2026-12-29T10:00:00Z")];
        assert_eq!(note(new), "1.1=2026-12-28T10:00:00Z 1.2=2026-12-29T10:00:00Z");
        assert_eq!(noted(&note(new)).collect::<Vec<_>>(), new);
        assert_eq!((note([]), noted("").count()), (String::new(), 0));
        let long = note([("1", "x"), (&"1".repeat(MAX_NOTE), "x"), ("2", "x")]);
        assert_eq!(long, "1=x 2=x");
    }

    #[test]
    fn a_list_without_what_is_held() {
        assert_eq!(without(LIST, |_| false), LIST);
        let less = without(LIST, |version| version == "7.1.1" || version == "7.0.12");
        assert_eq!(versions(&less), ["7.0.0-M1", "7.0.0", "7.1.0"]);
        assert!(less.contains("<latest>7.1.0</latest><release>7.1.0</release>"), "{less}");
        assert!(less.ends_with("</versions><lastUpdated>20261208170458</lastUpdated></versioning></metadata>"), "{less}");
        let less = without(LIST, |version| version != "7.0.0-M1" && version != "7.0.0");
        assert!(less.contains("<latest>7.0.0</latest>"), "{less}");
        // A release isn't replaced by what comes before one, if there is another.
        let text = format!("<release>8.12.0</release>{}", list(&["8.11.0", "8.12.0", "8.13.0-rc1", "8.9.0"]));
        assert!(without(&text, |version| version == "8.12.0").starts_with("<release>8.11.0<"));
        let nothing = without(LIST, |_| true);
        assert!(versions(&nothing).is_empty() && nothing.contains("<versioning><versions>"), "{nothing}");
        assert_eq!(without("<metadata/>", |_| true), "<metadata/>");
    }
}
