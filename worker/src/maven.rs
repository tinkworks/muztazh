//! Maven repositories: <https://maven.apache.org/repository/layout.html>. What a path names, which checksums there are,
//! and where the Gradle plugin portal sends on to.

use muztazh_tokens::is_sha256;

use crate::cloudflare::Env;
use crate::fail::Fail;
use crate::upstream;

/// The list of an artifact's versions. It changes, and nothing else does.
const METADATA: &str = "maven-metadata.xml";
/// The longest path. R2 takes names of 1,024 bytes.
const MAX_PATH: usize = 960;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sum {
    Sha1,
    Sha256,
    Sha512,
    /// Passed on, and never what a file is checked against.
    Md5,
}

impl Sum {
    const ALL: [Sum; 4] = [Sum::Sha1, Sum::Sha256, Sum::Sha512, Sum::Md5];

    pub(crate) fn suffix(self) -> &'static str {
        match self {
            Sum::Sha1 => ".sha1",
            Sum::Sha256 => ".sha256",
            Sum::Sha512 => ".sha512",
            Sum::Md5 => ".md5",
        }
    }

    /// Its name in R2.
    pub(crate) fn name(self) -> &'static str {
        &self.suffix()[1..]
    }

    /// Its name in JavaScript.
    pub(crate) fn algorithm(self) -> &'static str {
        match self {
            Sum::Sha1 => "SHA-1",
            Sum::Sha256 => "SHA-256",
            Sum::Sha512 => "SHA-512",
            Sum::Md5 => "MD5",
        }
    }

    fn digits(self) -> usize {
        match self {
            Sum::Sha1 => 40,
            Sum::Sha256 => 64,
            Sum::Sha512 => 128,
            Sum::Md5 => 32,
        }
    }

    /// The checksum in a checksum file. Some have only that, some a file's name before or after it.
    pub(crate) fn read(self, text: &[u8]) -> Option<String> {
        let words = std::str::from_utf8(text).ok()?.split(|c: char| c.is_whitespace() || c == '=');
        let mut sums = words.filter(|w| w.len() == self.digits() && w.bytes().all(|b| b.is_ascii_hexdigit()));
        sums.next().map(str::to_ascii_lowercase)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Metadata,
    /// The checksum of the metadata: worked out from the copy here, or it could be of another version of it.
    MetadataSum(Sum),
    Sum(Sum),
    File,
}

/// What a path names, or `None` if it can't be in a repository.
fn kind(path: &str) -> Option<Kind> {
    let good = |part: &str| {
        !part.is_empty() && part != "." && part != ".." && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-+~".contains(&b))
    };
    if path.len() > MAX_PATH || !path.split('/').all(good) {
        return None;
    }
    let (sum, plain) = match Sum::ALL.into_iter().find_map(|sum| Some((sum, path.strip_suffix(sum.suffix())?))) {
        Some((sum, plain)) => (Some(sum), plain),
        None => (None, path),
    };
    let (dir, file) = plain.rsplit_once('/')?;
    if file.is_empty() || Sum::ALL.iter().any(|sum| file.ends_with(sum.suffix())) {
        return None;
    }
    if file == METADATA {
        return Some(sum.map_or(Kind::Metadata, Kind::MetadataSum));
    }
    // GROUP/ARTIFACT/VERSION/FILE. Snapshots change under the same name, and none of these repositories has them.
    if dir.split('/').count() < 3 || dir.ends_with("-SNAPSHOT") {
        return None;
    }
    Some(sum.map_or(Kind::File, Kind::Sum))
}

pub(crate) fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "pom" | "xml" => "application/xml",
        "jar" => "application/java-archive",
        "module" => "application/json",
        "sha1" | "sha256" | "sha512" | "md5" | "asc" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// The repositories here. Each has its own path, and none is asked for what another doesn't have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Repo {
    Central,
    Google,
    Plugins,
}

impl Repo {
    pub(crate) const ALL: [Repo; 3] = [Repo::Central, Repo::Google, Repo::Plugins];

    /// Its part of the path here.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Repo::Central => "central",
            Repo::Google => "google",
            Repo::Plugins => "gradle-plugins",
        }
    }

    /// Its setting, and its address without one.
    pub(crate) fn setting(self) -> (&'static str, &'static str) {
        match self {
            Repo::Central => ("MAVEN_CENTRAL", "https://repo.maven.apache.org/maven2"),
            Repo::Google => ("MAVEN_GOOGLE", "https://dl.google.com/dl/android/maven2"),
            Repo::Plugins => ("MAVEN_PLUGINS", "https://plugins.gradle.org/m2"),
        }
    }
}

/// `/maven/REPOSITORY/PATH`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Asked {
    pub(crate) repo: Repo,
    pub(crate) path: String,
    pub(crate) kind: Kind,
}

impl Asked {
    pub(crate) fn read(path: &str) -> Option<Asked> {
        let (name, path) = path.strip_prefix("/maven/")?.split_once('/')?;
        let repo = Repo::ALL.into_iter().find(|repo| repo.name() == name)?;
        // Some clients escape these.
        let path = path.replace("%2B", "+").replace("%2b", "+").replace("%7E", "~").replace("%7e", "~");
        Some(Asked { repo, kind: kind(&path)?, path })
    }

    /// The path that names it, always the same one.
    pub(crate) fn path(&self) -> String {
        format!("/maven/{}/{}", self.repo.name(), self.path)
    }

    /// Where R2 has it.
    pub(crate) fn key(&self) -> String {
        format!("maven/{}/{}", self.repo.name(), self.path)
    }

    /// The package as `GROUP:ARTIFACT`, and its version if this is a file.
    pub(crate) fn package(&self) -> Option<(String, &str)> {
        let of = |path: &str| path.rsplit_once('/').map(|(group, artifact)| format!("{}:{artifact}", group.replace('/', ".")));
        let (dir, _) = self.path.rsplit_once('/')?;
        match self.kind {
            Kind::Metadata | Kind::MetadataSum(_) => Some((of(dir)?, "")),
            Kind::File | Kind::Sum(_) => dir.rsplit_once('/').and_then(|(dir, version)| Some((of(dir)?, version))),
        }
    }

    /// The file that every version in this list has, or `None` if it can't be in a repository.
    pub(crate) fn pom(&self, version: &str) -> Option<Asked> {
        let (dir, _) = self.path.rsplit_once('/')?;
        let artifact = dir.rsplit('/').next()?;
        let path = format!("{dir}/{version}/{artifact}-{version}.pom");
        (!version.contains('/') && kind(&path)? == Kind::File).then_some(Asked { repo: self.repo, path, kind: Kind::File })
    }

    /// What this is the checksum of.
    pub(crate) fn of(&self) -> Asked {
        let (path, kind) = match self.kind {
            Kind::Sum(sum) => (self.path.strip_suffix(sum.suffix()), Kind::File),
            Kind::MetadataSum(sum) => (self.path.strip_suffix(sum.suffix()), Kind::Metadata),
            kind => (None, kind),
        };
        Asked { repo: self.repo, path: path.unwrap_or(&self.path).to_owned(), kind }
    }

    pub(crate) fn url(&self, env: &Env) -> Result<String, Fail> {
        let (setting, otherwise) = self.repo.setting();
        Ok(format!("{}/{}", env.base(setting, otherwise)?, self.path.replace('+', "%2B")))
    }

    /// The repository that this one sends on to. Only to the same path of another one here: an answer doesn't pick the
    /// host that is asked.
    pub(crate) fn sent_on(&self, env: &Env, to: &str) -> Result<Repo, Fail> {
        for repo in Repo::ALL.into_iter().filter(|repo| *repo != self.repo) {
            if (Asked { repo, ..self.clone() }).url(env)? == to {
                return Ok(repo);
            }
        }
        Err(upstream::sent_on(&self.url(env)?, to))
    }
}

<<<<<<< HEAD
/// A list of versions as text, or why it is none: an error page must not become one.
pub(crate) fn check(text: &[u8]) -> Result<&str, String> {
    let text = std::str::from_utf8(text).ok().filter(|text| text.contains("<metadata") && text.contains("</metadata>"));
    text.ok_or_else(|| "not a list of versions".to_owned())
}

/// What is between `<NAME>` and `</NAME>`, and where that is.
fn between<'a>(text: &'a str, name: &str) -> Option<(std::ops::Range<usize>, &'a str)> {
    let (open, close) = (format!("<{name}>"), format!("</{name}>"));
    let start = text.find(&open)? + open.len();
    let end = start + text[start..].find(&close)?;
    Some((start..end, &text[start..end]))
}

/// The versions in a list.
pub(crate) fn versions(text: &str) -> Vec<&str> {
    let mut rest = between(text, "versions").map_or("", |(_, versions)| versions);
    let mut all = Vec::new();
    while let Some((at, version)) = between(rest, "version") {
        all.push(version.trim());
        rest = &rest[at.end..];
    }
    all
}

/// When a list says that it last changed, as `2026-12-08T17:04:58Z`. It has no time for each version.
pub(crate) fn updated(text: &str) -> Option<String> {
    let at = between(text, "lastUpdated")?.1.trim();
    let part = |from: usize, to: usize| &at[from..to];
    (at.len() == 14 && at.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("{}-{}-{}T{}:{}:{}Z", part(0, 4), part(4, 6), part(6, 8), part(8, 10), part(10, 12), part(12, 14)))
}

/// Which versions may be new: the last of each line of releases, as `7.0` and `7.1`. Lists are in the order of the versions
/// or of their release, and in both a new one ends its line.
pub(crate) fn ends(versions: &[&str]) -> Vec<usize> {
    let line = |version: &str| {
        let mut parts = version.split(|c: char| !c.is_ascii_digit());
        (parts.next().map(str::to_owned), parts.next().map(str::to_owned))
    };
    (0..versions.len()).filter(|at| versions.get(at + 1).is_none_or(|next| line(next) != line(versions[*at]))).collect()
}

/// A list without the versions that are held. Where it names the latest one, that is the last of the others.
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
    let last = versions(&out).last().map(|last| (*last).to_owned());
    for name in ["latest", "release"] {
        if let Some((at, _)) = between(&out, name).filter(|(_, version)| is_held(version.trim())) {
            match &last {
                Some(last) => out.replace_range(at, last),
                None => out.replace_range(at.start - name.len() - 2..at.end + name.len() + 3, ""),
            }
        }
    }
    out
=======
/// Whether this is a list of versions, or why not: an error page must not become one. It doesn't say when each version was
/// published.
pub(crate) fn check(text: &[u8]) -> Result<Option<String>, String> {
    let has = |part: &[u8]| text.windows(part.len()).any(|w| w == part);
    if has(b"<metadata") && has(b"</metadata>") { Ok(None) } else { Err("not a list of versions".to_owned()) }
>>>>>>> origin/main
}

/// The SHA-256 in an address where the plugin portal keeps `path`, or `None` if it isn't one:
/// `FILES/org.example/hello/1.0/SHA-256/hello-1.0.jar`.
pub(crate) fn plugin_file<'a>(files: &str, path: &str, to: &'a str) -> Option<&'a str> {
    let mut parts = path.rsplitn(4, '/');
    let (file, version, artifact, group) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let escaped = |part: &str| part.replace('+', "%2B");
    let before = format!("{files}/{}/{}/{}/", escaped(&group.replace('/', ".")), escaped(artifact), escaped(version));
    let sha256 = to.strip_prefix(&before)?.strip_suffix(&escaped(file))?.strip_suffix('/')?;
    is_sha256(sha256).then_some(sha256)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_path_names() {
        for (path, want) in [
            ("junit/junit/4.13.2/junit-4.13.2.jar", Kind::File),
            ("junit/junit/4.13.2/junit-4.13.2.jar.asc", Kind::File),
            ("junit/junit/4.13.2/junit-4.13.2.jar.sha1", Kind::Sum(Sum::Sha1)),
            ("junit/junit/4.13.2/junit-4.13.2.jar.asc.sha512", Kind::Sum(Sum::Sha512)),
            ("a/b/1.0+c~d/b-1.0+c~d.pom.md5", Kind::Sum(Sum::Md5)),
            ("junit/junit/maven-metadata.xml", Kind::Metadata),
            ("org/apache/maven/plugins/maven-metadata.xml", Kind::Metadata),
            ("junit/junit/maven-metadata.xml.sha256", Kind::MetadataSum(Sum::Sha256)),
        ] {
            assert_eq!(kind(path), Some(want), "{path}");
        }
        let long = format!("a/b/1/{}", "x".repeat(MAX_PATH));
        for bad in [
            "",
            "/",
            "a",
            "a/b/c.jar",
            "a/b/1/",
            "a//1/b.jar",
            "a/../1/b.jar",
            "a/b/./b.jar",
            "/a/b/1/b.jar",
            "a/b/1/b%2f.jar",
            "a/b/1/b.jar?x",
            "a/b/1/b.jar.sha1.sha1",
            "a/b/1/.sha1",
            "a/b/1-SNAPSHOT/b-1-SNAPSHOT.jar",
            &long,
        ] {
            assert_eq!(kind(bad), None, "{bad}");
        }
    }

    #[test]
    fn every_path_that_is_read_has_one_spelling() {
        let asked = Asked::read("/maven/gradle-plugins/a/b/1%2B2%7e3/b-1%2b2~3.jar").expect("a file");
        assert_eq!(asked.path(), "/maven/gradle-plugins/a/b/1+2~3/b-1+2~3.jar");
        assert_eq!(Asked::read(&asked.path()), Some(asked));
        for bad in ["/maven/", "/maven/central", "/maven/central/", "/maven/other/a/b/1/b.jar", "/central/a/b/1/b.jar", ""] {
            assert_eq!(Asked::read(bad), None, "{bad}");
        }
    }

    #[test]
    fn what_a_list_says() {
        let text = "<metadata>\n<version>9</version><versioning><latest>7.1.1</latest><release>7.1.1</release><versions>\n  \
                    <version>7.0.0-M1</version>\n  <version>7.0.0</version>\n  <version>7.0.12</version>\n  \
                    <version>7.1.0</version>\n  <version>7.1.1</version>\n</versions><lastUpdated>20261208170458</lastUpdated>\
                    </versioning></metadata>";
        let all = versions(text);
        assert_eq!(all, ["7.0.0-M1", "7.0.0", "7.0.12", "7.1.0", "7.1.1"]);
        assert_eq!(ends(&all), [2, 4]);
        assert_eq!(ends(&["1.9", "2.0", "1.10", "1.10-b", "x"]), [0, 1, 3, 4]);
        assert_eq!(updated(text).as_deref(), Some("2026-12-08T17:04:58Z"));
        for bad in ["", "<lastUpdated>2026</lastUpdated>", "<lastUpdated>2026120817045é</lastUpdated>"] {
            assert_eq!(updated(bad), None, "{bad}");
        }
        assert_eq!(without(text, |_| false), text);
        let less = without(text, |version| version == "7.1.1" || version == "7.0.12");
        assert_eq!(versions(&less), ["7.0.0-M1", "7.0.0", "7.1.0"]);
        assert!(
            less.contains("<latest>7.1.0</latest><release>7.1.0</release>")
                && less.ends_with("</versions><lastUpdated>20261208170458</lastUpdated></versioning></metadata>"),
            "{less}"
        );
        let nothing = without(text, |_| true);
        assert!(versions(&nothing).is_empty() && nothing.contains("<versioning><versions>"), "{nothing}");
        assert_eq!((versions("<metadata/>"), without("<metadata/>", |_| true)), (vec![], "<metadata/>".to_owned()));
    }

    #[test]
    fn whose_file_it_is() {
        let list = Asked::read("/maven/central/org/example/tiny/maven-metadata.xml").unwrap();
        assert_eq!(list.package(), Some(("org.example:tiny".to_owned(), "")));
        let pom = list.pom("1.0").unwrap();
        assert_eq!(pom.path(), "/maven/central/org/example/tiny/1.0/tiny-1.0.pom");
        assert_eq!(pom.package(), Some(("org.example:tiny".to_owned(), "1.0")));
        for bad in ["", "../1", "1/2", "a b", "1-SNAPSHOT"] {
            assert_eq!(list.pom(bad), None, "{bad}");
        }
    }

    #[test]
    fn where_the_portal_keeps_a_plugin() {
        let (sum, path) = ("0a".repeat(32), "org/example/hello/1.0+2/hello-1.0+2.jar");
        let to = |before: &str, after: &str| format!("{before}/{sum}/{after}");
        let good = to("https://f/org.example/hello/1.0%2B2", "hello-1.0%2B2.jar");
        assert_eq!(plugin_file("https://f", path, &good), Some(&sum[..]));
        for bad in [
            to("https://g/org.example/hello/1.0%2B2", "hello-1.0%2B2.jar"),
            to("https://f/org.example/hello/1.1", "hello-1.0%2B2.jar"),
            to("https://f/org.example/hello/1.0%2B2", "other-1.0%2B2.jar"),
            good.replace("0a0a", "0a"),
            good.replace("0a0a", "../a"),
            "https://f/org.example/hello/1.0%2B2/hello-1.0%2B2.jar".to_owned(),
        ] {
            assert_eq!(plugin_file("https://f", path, &bad), None, "{bad}");
        }
    }

    #[test]
    fn checksum_files_as_they_are_found() {
        let sum = "8ac9e16d933b6fb43bc7f576336b8f4d7eb5ba12";
        for text in [sum.to_owned(), format!("{sum}\n"), format!("{sum}  junit.jar"), format!("SHA1(junit.jar)= {sum}"), sum.to_uppercase()]
        {
            assert_eq!(Sum::Sha1.read(text.as_bytes()).as_deref(), Some(sum), "{text}");
        }
        for bad in ["", "<html>", &sum[1..], &format!("{sum}0")] {
            assert_eq!(Sum::Sha1.read(bad.as_bytes()), None, "{bad}");
        }
    }
}
