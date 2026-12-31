//! Plain downloads, as Bazel's archives and tools: `/download/HOST/PATH`. What a path names on each host, and where each
//! host may send on to. Only these hosts are asked, whatever a client or an answer names.

use web_sys::Url;

use crate::cloudflare::Env;
use crate::fail::Fail;
use crate::upstream;

/// The longest path. R2 takes names of 1,024 bytes.
const MAX_PATH: usize = 900;
/// The endings of GitHub's archives of a repository.
const ARCHIVES: [&str; 2] = [".tar.gz", ".zip"];
/// Where Gradle's own releases are.
const GRADLE: &str = "gradle/gradle-distributions";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Host {
    /// Bazel's central registry of modules.
    Registry,
    Mirror,
    /// Bazel itself.
    Bazel,
    GitHub,
    Gradle,
}

impl Host {
    const ALL: [Host; 5] = [Host::Registry, Host::Mirror, Host::Bazel, Host::GitHub, Host::Gradle];

    /// Its part of the path here.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Host::Registry => "bcr.bazel.build",
            Host::Mirror => "mirror.bazel.build",
            Host::Bazel => "releases.bazel.build",
            Host::GitHub => "github.com",
            Host::Gradle => "services.gradle.org",
        }
    }

    fn base(self, env: &Env) -> Result<String, Fail> {
        let setting = match self {
            Host::Registry => "DOWNLOAD_REGISTRY",
            Host::Mirror => "DOWNLOAD_MIRROR",
            Host::Bazel => "DOWNLOAD_BAZEL",
            Host::GitHub => "DOWNLOAD_GITHUB",
            Host::Gradle => "DOWNLOAD_GRADLE",
        };
        env.base(setting, &format!("https://{}", self.name()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Asked {
    pub(crate) host: Host,
    pub(crate) path: String,
}

/// Where an answer sends on to.
pub(crate) enum To {
    /// Something that could be asked for here too.
    Other(Asked),
    /// The file itself, at an address that may be good only for minutes.
    File(String),
}

impl Asked {
    pub(crate) fn read(path: &str) -> Option<Asked> {
        let (name, path) = path.strip_prefix("/download/")?.split_once('/')?;
        let host = Host::ALL.into_iter().find(|host| host.name() == name)?;
        Asked::of(host, path)
    }

    fn of(host: Host, path: &str) -> Option<Asked> {
        // Some clients escape these.
        let mut path = path.to_owned();
        for (escaped, plain) in [("%2B", "+"), ("%2b", "+"), ("%7E", "~"), ("%7e", "~"), ("%40", "@")] {
            path = path.replace(escaped, plain);
        }
        // To GitHub a tag's slash is the same like this.
        if host == Host::GitHub {
            path = path.replace("%2F", "/").replace("%2f", "/");
        }
        let good = |part: &str| {
            !part.is_empty() && part != "." && part != ".." && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-+~@".contains(&b))
        };
        if path.len() > MAX_PATH || !path.split('/').all(good) {
            return None;
        }
        let names_a_file = match host {
            Host::Registry | Host::Mirror | Host::Bazel => true,
            Host::GitHub => is_on_github(&path),
            Host::Gradle => path.strip_prefix("distributions/").is_some_and(|file| !file.contains('/')),
        };
        names_a_file.then_some(Asked { host, path })
    }

    /// The path that names it, always the same one.
    pub(crate) fn path(&self) -> String {
        format!("/{}", self.key())
    }

    /// Where R2 has it.
    pub(crate) fn key(&self) -> String {
        format!("download/{}/{}", self.host.name(), self.path)
    }

    /// Whether it never changes. In Bazel's registry the versions of a module change, and now and then what is said of one.
    pub(crate) fn is_file(&self) -> bool {
        self.host != Host::Registry
    }

    /// Whether it is of one version of a module in Bazel's registry, which has it changed only now and then.
    pub(crate) fn is_of_a_version(&self) -> bool {
        self.host == Host::Registry && self.path.starts_with("modules/") && self.path.split('/').count() > 3
    }

    pub(crate) fn url(&self, env: &Env) -> Result<String, Fail> {
        Ok(format!("{}/{}", self.host.base(env)?, self.path.replace('+', "%2B")))
    }

    /// The repository, in small letters, and the tag, if this is a file of a release on GitHub. A tag may have slashes.
    pub(crate) fn release(&self) -> Option<(String, &str)> {
        if self.host != Host::GitHub {
            return None;
        }
        let mut parts = self.path.splitn(3, '/');
        let (owner, repo) = (parts.next()?, parts.next()?);
        let (tag, _) = parts.next()?.strip_prefix("releases/download/")?.rsplit_once('/')?;
        Some((format!("{owner}/{repo}").to_ascii_lowercase(), tag))
    }

    /// Where Gradle has the checksum of one of its files.
    pub(crate) fn gradle_sum(&self, env: &Env) -> Result<Option<String>, Fail> {
        if self.host != Host::Gradle || self.path.ends_with(".sha256") {
            return Ok(None);
        }
        Ok(Some(format!("{}/{}.sha256", gradle_files(env)?, self.path.replace('+', "%2B"))))
    }

    /// Reads where this one's host sends on to. An address elsewhere than each host is known to use is an error.
    pub(crate) fn sent_on(&self, env: &Env, to: &str) -> Result<To, Fail> {
        let from = self.url(env)?;
        // As it will be asked for: without `..`, and whole.
        let whole = Url::new_with_base(to, &from).map_err(|_| upstream::sent_on(&from, to))?.href();
        let below = |base: String| whole.strip_prefix(&base).and_then(|rest| rest.strip_prefix('/')).map(str::to_owned);
        let files = match self.host {
            Host::GitHub if self.release().is_some() => {
                Some(env.base("DOWNLOAD_GITHUB_RELEASES", "https://release-assets.githubusercontent.com")?)
            }
            Host::GitHub => Some(env.base("DOWNLOAD_GITHUB_ARCHIVES", "https://codeload.github.com")?),
            Host::Gradle => Some(gradle_files(env)?),
            Host::Registry | Host::Mirror | Host::Bazel => None,
        };
        if let Some(path) = files.and_then(below) {
            if self.host == Host::GitHub && self.release().is_none() {
                is_fixed(&self.path, &path)?;
            }
            return Ok(To::File(whole));
        }
        // A repository that was renamed, and Gradle's releases.
        let other = below(Host::GitHub.base(env)?).and_then(|path| Asked::of(Host::GitHub, &path));
        let other = other.filter(|other| match self.host {
            Host::GitHub => other != self && other.release().is_some() == self.release().is_some(),
            Host::Gradle => other.release().is_some_and(|(repo, _)| repo == GRADLE),
            Host::Registry | Host::Mirror | Host::Bazel => false,
        });
        other.map(To::Other).ok_or_else(|| upstream::sent_on(&from, to))
    }
}

fn gradle_files(env: &Env) -> Result<String, Fail> {
    env.base("DOWNLOAD_GRADLE_FILES", "https://downloads.gradle.org")
}

/// `OWNER/REPO/releases/download/TAG/FILE`, or `OWNER/REPO/archive/` and a tag or a commit. A branch looks the same: only
/// where GitHub sends on to says which it is.
fn is_on_github(path: &str) -> bool {
    let mut parts = path.splitn(4, '/');
    let (Some(_), Some(_), Some(kind), Some(rest)) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return false };
    match kind {
        "releases" => rest.strip_prefix("download/").is_some_and(|rest| rest.contains('/')),
        "archive" => ARCHIVES.iter().any(|ending| rest.strip_suffix(ending).is_some_and(|name| !name.is_empty())),
        _ => false,
    }
}

/// Whether an archive on GitHub is of what never changes. `asked` is `OWNER/REPO/archive/NAME.zip`, and `to` where GitHub
/// packs it: `OWNER/REPO/zip/`, and `refs/tags/TAG` or a whole commit's number. It has a commit's number for `HEAD` and
/// `BRANCH~1` too, so a commit counts only if `asked` names that one, in full or by its start.
fn is_fixed(asked: &str, to: &str) -> Result<(), Fail> {
    let last = |path: &str| path.splitn(4, '/').nth(3).unwrap_or_default().to_owned();
    let (file, to) = (last(asked), last(to).replace("%2B", "+").replace("%40", "@").replace("%7E", "~"));
    let name = ARCHIVES.iter().find_map(|ending| file.strip_suffix(ending)).unwrap_or(&file);
    let is_commit = to.len() == 40 && to.bytes().all(|b| b.is_ascii_hexdigit());
    if to.starts_with("refs/tags/") || to.starts_with("tags/") || is_commit && to.starts_with(&name.to_ascii_lowercase()) {
        Ok(())
    } else if is_commit || to != name || ["refs/", "heads/", "pull/"].iter().any(|kind| to.starts_with(kind)) {
        // Another name is that of a branch that was renamed.
        Err(Fail::Refused(format!("{name} changes, and a file here never does: name a tag or a commit")))
    } else {
        // A name that GitHub doesn't know. It says so only there.
        Err(Fail::Missing)
    }
}

pub(crate) fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map_or("", |(_, ending)| ending) {
        "json" => "application/json",
        "bazel" | "patch" | "sha256" => "text/plain",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_path_names() {
        for (path, is_file) in [
            ("bcr.bazel.build/bazel_registry.json", false),
            ("bcr.bazel.build/modules/rules_cc/metadata.json", false),
            ("bcr.bazel.build/modules/rules_cc/0.1.1/source.json", false),
            ("mirror.bazel.build/github.com/bazelbuild/platforms/releases/download/0.0.11/platforms-0.0.11.tar.gz", true),
            ("releases.bazel.build/8.0.0/release/bazel-8.0.0-linux-x86_64", true),
            ("github.com/o/r/releases/download/v1/f.zip", true),
            ("github.com/o/r/releases/download/@a/b@1+2/f.zip", true),
            ("github.com/o/r/archive/refs/tags/v1.tar.gz", true),
            ("github.com/o/r/archive/v1.zip", true),
            ("services.gradle.org/distributions/gradle-9.9.4-bin.zip", true),
        ] {
            let asked = Asked::read(&format!("/download/{path}")).expect(path);
            assert_eq!((asked.path(), asked.is_file()), (format!("/download/{path}"), is_file));
            assert_eq!(asked.is_of_a_version(), path.ends_with("source.json"), "{path}");
        }
        let long = format!("mirror.bazel.build/{}", "x".repeat(MAX_PATH + 1));
        for bad in [
            "",
            "github.com",
            "github.com/",
            "example.com/a",
            "mirror.bazel.build/a/../b",
            "mirror.bazel.build/a//b",
            "mirror.bazel.build/a%2fb",
            "github.com/o/r/archive/a%2F..%2Fb.zip",
            "github.com/o/r/archive/a%252Fb.zip",
            "mirror.bazel.build/a b",
            "github.com/o/r",
            "github.com/o/r/releases/latest/download/f.zip",
            "github.com/o/r/releases/download/f.zip",
            "github.com/o/r/archive/.zip",
            "github.com/o/r/archive/v1",
            "github.com/o/r/raw/v1/f.zip",
            "services.gradle.org/versions/current",
            "services.gradle.org/distributions/a/b.zip",
            &long,
        ] {
            assert_eq!(Asked::read(&format!("/download/{bad}")), None, "{bad}");
        }
    }

    #[test]
    fn a_release_is_known_by_its_repository_and_tag() {
        let of = |path: &str| Asked::read(&format!("/download/{path}")).unwrap().release().map(|(repo, tag)| format!("{repo} {tag}"));
        assert_eq!(of("github.com/o/r/releases/download/jdk-27%2B4/f.zip").as_deref(), Some("o/r jdk-27+4"));
        for tag in ["a/1", "a%2F1", "a%2f1"] {
            assert_eq!(of(&format!("github.com/O/r/releases/download/{tag}/f.zip")).as_deref(), Some("o/r a/1"));
        }
        assert_eq!(of("github.com/o/r/archive/v1.zip"), None);
        assert_eq!(of("mirror.bazel.build/o/r/releases/download/v1/f.zip"), None);
    }

    #[test]
    fn only_a_tag_and_a_commit_never_change() {
        let commit = "7fd1a60b01f91b314f59955a4e4d4e80d8edf11d";
        let fixed = |name: &str, to: &str| is_fixed(&format!("o/r/archive/{name}.tar.gz"), &format!("o/r/tar.gz/{to}"));
        for (name, to) in [
            ("v1", "refs/tags/v1"),
            ("refs/tags/a/v1", "refs/tags/a/v1"),
            ("tags/v1", "tags/v1"),
            (commit, commit),
            ("7fd1a60", commit),
            ("7FD1A60", commit),
        ] {
            assert_eq!(fixed(name, to), Ok(()), "{name}");
        }
        for (name, to) in [
            ("test", "refs/heads/test"),
            ("refs/tags/v1", "refs/heads/refs/tags/v1"),
            ("heads/test", "heads/test"),
            ("refs/pull/1/head", "refs/pull/1/head"),
            ("pull/1/head", "pull/1/head"),
            ("master", "main"),
            ("HEAD", commit),
            ("@", commit),
            ("test~1", commit),
            ("7fd1a60~1", commit),
            ("fd1a60", commit),
        ] {
            assert!(matches!(fixed(name, to), Err(Fail::Refused(why)) if why.starts_with(&format!("{name} changes"))), "{name}");
        }
        for (name, to) in [("none", "none"), ("v1+2", "v1%2B2"), ("a@1~2", "a%401%7E2"), (&commit[1..], &commit[1..])] {
            assert_eq!(fixed(name, to), Err(Fail::Missing), "{name}");
        }
    }
}
