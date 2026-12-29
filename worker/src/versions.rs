//! Maven's lists of versions: what one says, which of its versions may be new, and a list without some of them. A list has no
//! time for each version, only for itself.

use std::cmp::Ordering;
use std::ops::Range;

use crate::hold::seconds;

const DAY: f64 = 24.0 * 3600.0;
/// Seconds between a file's upload and the list's change that need no other reason than that a repository takes its time.
const SOON: f64 = DAY / 4.0;
/// Seconds before the newest upload in which others may have been uploaded for the same release.
pub(crate) const TOGETHER: f64 = 2.0 * DAY;
/// Seconds that a file may lie in Central before it is let out: Apache's projects vote on one for days. Older than this, a
/// file isn't new whatever its list says.
pub(crate) const STAGED: f64 = 30.0 * DAY;
/// How many lines of releases are looked at.
const MAX_LINES: usize = 40;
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

/// Which versions may be new, where nothing but the list is known: the last of each line of releases, as `7.0` and `7.1`,
/// the highest lines first.
pub(crate) fn ends(versions: &[&str]) -> Vec<usize> {
    let line = |version: &str| parts(version).into_iter().take(2).map(str::to_owned).collect::<Vec<_>>();
    let is_end = |at: &usize| versions.get(at + 1).is_none_or(|next| line(next) != line(versions[*at]));
    (0..versions.len()).rev().filter(is_end).take(MAX_LINES).collect()
}

/// When versions were published, by when their files were uploaded. A list that changed long after the newest upload changed
/// because of it.
pub(crate) fn published(uploads: &[(usize, String)], changed: Option<&str>) -> Vec<(usize, String)> {
    let newest = uploads.iter().filter_map(|(_, at)| seconds(at)).fold(f64::NEG_INFINITY, f64::max);
    let let_out = changed.filter(|at| seconds(at).is_some_and(|at| at - newest > SOON && at - newest < STAGED));
    let when = |at: &String| match let_out {
        Some(changed) if seconds(at).is_some_and(|at| newest - at < TOGETHER) => changed.to_owned(),
        _ => at.clone(),
    };
    uploads.iter().map(|(version, at)| (*version, when(at))).collect()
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
        assert_eq!(ends(&versions(LIST)), [4, 2]);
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
        assert_eq!(ends(&sorted), [10, 9, 8, 3]);
        for (low, high) in [("1.0-SNAPSHOT", "1.0"), ("1.0", "1.0.1"), ("1.0rc1", "1.0"), ("9", "010"), ("1", "1.0"), ("", "1"), ("x", "1")]
        {
            assert_eq!((order(low, high), order(high, low)), (Ordering::Less, Ordering::Greater), "{low} {high}");
        }
        let many: Vec<_> = (0..100).map(|line| format!("1.{line}")).collect();
        let ends = ends(&many.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!((ends.len(), ends[0]), (MAX_LINES, 99));
    }

    #[test]
    fn a_list_that_changed_long_after_an_upload_says_when_it_was_let_out() {
        let of = |uploads: &[&str], changed| {
            let uploads: Vec<_> = uploads.iter().map(|day| (0, format!("2026-12-{day}:00:00Z"))).collect();
            let days = published(&uploads, changed).into_iter().map(|(_, at)| at[8..13].to_owned());
            days.collect::<Vec<_>>().join(" ")
        };
        // Tomcat's three lines, voted on for days, and an older one.
        assert_eq!(of(&["03T10", "04T10", "03T22", "01T10"], Some("2026-12-09T20:18:00Z")), "09T20 09T20 09T20 01T10");
        // Within hours.
        assert_eq!(of(&["08T10", "09T19"], Some("2026-12-09T20:18:00Z")), "08T10 09T19");
        // A list can change for other reasons than a version.
        assert_eq!(of(&["03T10"], Some("2027-02-09T20:18:00Z")), "03T10");
        assert_eq!((of(&["03T10"], None), of(&[], Some("2026-12-09T20:18:00Z"))), ("03T10".to_owned(), String::new()));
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
