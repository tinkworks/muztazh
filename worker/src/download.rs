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

    pub(crate) fn url(&self, env: &Env) -> Result<String, Fail> {
        Ok(format!("{}/{}", self.host.base(env)?, self.path.replace('+', "%2B")))
    }

    /// The repository and the tag, if this is a file of a release on GitHub. A tag may have slashes.
    pub(crate) fn release(&self) -> Option<(String, &str)> {
        if self.host != Host::GitHub {
            return None;
        }
        let mut parts = self.path.splitn(3, '/');
        let (owner, repo) = (parts.next()?, parts.next()?);
        let (tag, _) = parts.next()?.strip_prefix("releases/download/")?.rsplit_once('/')?;
        Some((format!("{owner}/{repo}"), tag))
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
        if files.and_then(below).is_some() {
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

/// `OWNER/REPO/releases/download/TAG/FILE`, or `OWNER/REPO/archive/` and a tag or a commit. Not what is known to change: a
/// branch, by the names that most have.
fn is_on_github(path: &str) -> bool {
    let mut parts = path.splitn(4, '/');
    let (Some(_), Some(_), Some(kind), Some(rest)) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return false };
    match kind {
        "releases" => rest.strip_prefix("download/").is_some_and(|rest| rest.contains('/')),
        "archive" => {
            let name = ARCHIVES.into_iter().find_map(|ending| rest.strip_suffix(ending));
            name.is_some_and(|name| !name.is_empty() && !name.starts_with("refs/heads/") && !matches!(name, "main" | "master" | "HEAD"))
        }
        _ => false,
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
            "mirror.bazel.build/a b",
            "github.com/o/r",
            "github.com/o/r/releases/latest/download/f.zip",
            "github.com/o/r/releases/download/f.zip",
            "github.com/o/r/archive/main.tar.gz",
            "github.com/o/r/archive/refs/heads/x.zip",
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
        assert_eq!(of("github.com/o/r/releases/download/a/1/f.zip").as_deref(), Some("o/r a/1"));
        assert_eq!(of("github.com/o/r/archive/v1.zip"), None);
        assert_eq!(of("mirror.bazel.build/o/r/releases/download/v1/f.zip"), None);
    }
}
