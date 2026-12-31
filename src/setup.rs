//! Making a client use muztazh.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use ureq::http::Uri;

use crate::file::{self, For};

/// Gradle takes the addresses of its repositories from nothing but a script of its own, so this is one.
const GRADLE: &str = r#"// Sends Gradle's requests for Maven Central, Google's repository and the plugin portal through muztazh.
//
// Written by `muztazh setup gradle`. It reads MUZTAZH_URL and MUZTAZH_TOKEN. Without MUZTAZH_URL it does
// nothing. Builds, their lock files and their verification metadata don't change.

def base = System.getenv('MUZTAZH_URL')?.replaceAll('/+$', '')
def token = System.getenv('MUZTAZH_TOKEN')
if (!base) return

def here = [
    'https://repo.maven.apache.org/maven2': 'central',
    'https://repo1.maven.org/maven2': 'central',
    'https://dl.google.com/dl/android/maven2': 'google',
    'https://maven.google.com': 'google',
    'https://plugins.gradle.org/m2': 'gradle-plugins',
]

def swap = { repositories ->
    // `all` also sees the repositories a build adds later.
    repositories.withType(MavenArtifactRepository).all { repository ->
        def name = here[repository.url.toString().replaceAll('/+$', '')]
        if (!name) return
        repository.url = "$base/maven/$name/".toURI()
        repository.allowInsecureProtocol = base.startsWith('http://')
        if (token) {
            repository.credentials(PasswordCredentials) {
                username = 'muztazh'
                password = token
            }
            // Without this Gradle asks once without the token first.
            repository.authentication { basic(BasicAuthentication) }
        }
    }
}

beforeSettings { settings ->
    swap(settings.buildscript.repositories)
    swap(settings.pluginManagement.repositories)
    swap(settings.dependencyResolutionManagement.repositories)
}
settingsEvaluated { settings ->
    // With an empty list Gradle uses the plugin portal, which can't be seen, or swapped, here.
    if (settings.pluginManagement.repositories.isEmpty()) settings.pluginManagement.repositories.gradlePluginPortal()
}
allprojects { project ->
    swap(project.buildscript.repositories)
    swap(project.repositories)
}
"#;

/// Where Bazel's downloads are at muztazh. No second line for an address: with one Bazel would get from the public
/// registry what muztazh holds.
const BAZEL: &str = r"# Written by `muztazh setup bazel`.
rewrite bcr.bazel.build/(.*) URL/download/bcr.bazel.build/$1
rewrite (mirror|releases).bazel.build/(.*) URL/download/$1.bazel.build/$2
rewrite github.com/([^/]+/[^/]+/(?:releases/download|archive(?!/refs/heads))/.*) URL/download/github.com/$1
rewrite services.gradle.org/(distributions/.*) URL/download/services.gradle.org/$1
rewrite static.crates.io/crates/([^/]+)/([^/]+)/download URL/cargo/crates/$1/$1-$2.crate
rewrite static.crates.io/crates/([^/]+)/([^/]+\.crate) URL/cargo/crates/$1/$2
rewrite repo1?.maven(?:.apache)?.org/maven2/(.*) URL/maven/central/$1
rewrite maven.google.com/(.*) URL/maven/google/$1
rewrite dl.google.com/dl/android/maven2/(.*) URL/maven/google/$1
rewrite plugins.gradle.org/m2/(.*) URL/maven/gradle-plugins/$1
";

/// The first and the last line of what is written into cargo's or Bazel's configuration start with these.
const BEGIN: &str = "# muztazh begin";
const END: &str = "# muztazh end";

/// A client that can be set up. Each is left on the public registries, or put back on them, while muztazh is down.
#[derive(Clone, Copy)]
pub(crate) enum Client {
    Bazel,
    Cargo,
    Gradle,
}

impl Client {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Client::Bazel => "Bazel",
            Client::Cargo => "cargo",
            Client::Gradle => "Gradle",
        }
    }

    /// Where it keeps what is one user's.
    pub(crate) fn home(self) -> Option<PathBuf> {
        let set = |name| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        let (own, dir) = match self {
            Client::Bazel => return set("HOME"),
            Client::Cargo => ("CARGO_HOME", ".cargo"),
            Client::Gradle => ("GRADLE_USER_HOME", ".gradle"),
        };
        set(own).or_else(|| Some(set("HOME")?.join(dir)))
    }

    /// The files that may say that it uses muztazh. The first one that is there does, and if there is none, the last.
    fn files(self, home: &Path) -> Vec<PathBuf> {
        let names: &[&str] = match self {
            // cargo reads the old name if both are there.
            Client::Cargo => &["config", "config.toml"],
            Client::Gradle => &["init.d/muztazh.init.gradle"],
            Client::Bazel => &[".bazelrc"],
        };
        names.iter().map(|name| home.join(name)).collect()
    }

    /// Makes it use the muztazh at `url`. Returns the file that does it.
    pub(crate) fn turn_on(self, home: &Path, url: &str) -> Result<PathBuf, String> {
        let (files, last) = (self.files(home), home.to_owned());
        let path = files.iter().find(|path| path.is_file()).or(files.last()).cloned().unwrap_or(last);
        let dir = path.parent().unwrap_or(home);
        std::fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        // Bazel takes one that isn't absolute from the project. It is written before what names it.
        let rules = std::path::absolute(dir.join(".bazel-muztazh.cfg")).map_err(|error| format!("{}: {error}", dir.display()))?;
        if let Client::Bazel = self {
            change(&rules, |_| Ok(BAZEL.replace("URL", url)))?;
        }
        change(&path, |text| match self {
            Client::Bazel => Ok(bazel(url, &rules)? + &without(text)?),
            Client::Cargo => with(&without(text)?, url),
            Client::Gradle => Ok(GRADLE.to_owned()),
        })?;
        Ok(path)
    }

    /// Makes it use the public registries, if it was set up here before. Returns the files that were changed.
    pub(crate) fn turn_off(self, home: &Path) -> Result<Vec<PathBuf>, String> {
        let mut changed = Vec::new();
        for path in self.files(home).into_iter().filter(|path| path.exists()) {
            let mut is_changed = true;
            match self {
                Client::Bazel | Client::Cargo => change(&path, |text| {
                    let rest = without(text)?;
                    is_changed = rest != text;
                    Ok(rest)
                })?,
                Client::Gradle => std::fs::remove_file(&path).map_err(|error| format!("{}: {error}", path.display()))?,
            }
            if is_changed {
                changed.push(path);
            }
        }
        Ok(changed)
    }
}

/// Changes a user's own file, or makes it. If it is a link, what it names is changed.
fn change(path: &Path, how: impl FnOnce(&str) -> Result<String, String>) -> Result<(), String> {
    let failed = |why: String| format!("{}: {why}", path.display());
    let real = match std::fs::canonicalize(path) {
        Ok(real) => real,
        Err(error) if error.kind() == ErrorKind::NotFound && !path.is_symlink() => path.to_owned(),
        Err(error) => return Err(failed(error.to_string())),
    };
    let is_read_only = std::fs::metadata(&real).is_ok_and(|file| file.permissions().readonly());
    let mut why = None;
    let change = |text: &str| {
        let new = how(text).and_then(|new| if is_read_only && new != text { Err("it is read-only".to_owned()) } else { Ok(new) });
        new.inspect_err(|error| why = Some(failed(error.clone())))
    };
    file::edit(&real, For::All, change).map_err(|error| why.unwrap_or(error))
}

/// What sends cargo to muztazh. The token isn't in it: cargo asks for it each time, from the environment.
fn cargo(url: &str) -> String {
    format!(
        "{BEGIN}: written by `muztazh setup cargo`, which takes all of it out again\n\
         [source.crates-io]\n\
         replace-with = \"muztazh\"\n\
         [registries.muztazh]\n\
         index = \"sparse+{url}/cargo/index/\"\n\
         credential-provider = [\"cargo:token-from-stdout\", \"printenv\", \"MUZTAZH_TOKEN\"]\n\
         {END}\n"
    )
}

/// What sends Bazel to muztazh. It asks this program for the token, so that no file has it. This is at the start of the
/// file: of two lines that say the same, Bazel takes the last one, which is then the user's. Versions before 8.2 know only
/// the option's old name, stop at any that they don't know, and later ones know both.
fn bazel(url: &str, rules: &Path) -> Result<String, String> {
    let program = std::env::current_exe().map_err(|error| format!("where this program is: {error}"))?;
    let host = url.parse::<Uri>().ok().and_then(|url| url.host().map(ToOwned::to_owned)).unwrap_or_default();
    if host.starts_with('[') {
        return Err("Bazel gives no token to an address with a number in brackets: name 127.0.0.1".to_owned());
    }
    let quoted = |path: &Path| match path.to_str() {
        Some(text) if !text.contains(['"', '\\', '\n']) => Ok(text.to_owned()),
        _ => Err(format!("{}: Bazel's configuration can't name that", path.display())),
    };
    Ok(format!(
        "{BEGIN}: written by `muztazh setup bazel`, which takes all of it out again\n\
         common \"--experimental_downloader_config={}\"\n\
         common \"--credential_helper={host}={}\"\n\
         {END}\n",
        quoted(rules)?,
        quoted(&program)?
    ))
}

/// cargo's configuration, or what is wrong with it. Never a line of it: it may have a token.
fn parsed(text: &str) -> Result<toml::Table, String> {
    text.trim_start_matches('\u{feff}').parse().map_err(|error: toml::de::Error| {
        let line = error.span().and_then(|at| text.get(..at.start)).map(|before| before.matches('\n').count() + 1);
        line.map_or("it isn't valid TOML".to_owned(), |line| format!("line {line} isn't valid TOML"))
    })
}

/// A configuration with what sends cargo to muztazh at its end.
fn with(text: &str, url: &str) -> Result<String, String> {
    let now = parsed(text)?;
    for (table, name) in [("source", "crates-io"), ("source", "muztazh"), ("registries", "muztazh")] {
        if now.get(table).and_then(|table| table.get(name)).is_some() {
            return Err(format!("it sets {table}.{name} already: take that out first"));
        }
    }
    let gap = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
    let new = format!("{text}{gap}{}", cargo(url));
    // `source = { mine = … }` can't be added to further down.
    parsed(&new).map_err(|_| "nothing can be added to its `source` or `registries`: write them as [source.NAME]".to_owned())?;
    Ok(new)
}

/// A configuration without what was put there from here. An editor may have changed how its lines end.
fn without(text: &str) -> Result<String, String> {
    let (mut rest, mut is_ours) = (String::new(), false);
    for line in text.split_inclusive('\n') {
        if line.starts_with(BEGIN) {
            is_ours = true;
        } else if is_ours {
            is_ours = !line.starts_with(END);
        } else {
            rest.push_str(line);
        }
    }
    if is_ours { Err(format!("a line `{BEGIN}` has no `{END}` after it")) } else { Ok(rest) }
}

/// An address that can stand in a configuration, without a slash at its end. Tokens go there, so only this machine may be
/// asked in the clear. What is wrong is said without the address: somebody may have put a token into it.
pub(crate) fn address(url: &str) -> Result<&str, String> {
    if url.is_empty() {
        return Err("no address in MUZTAZH_URL".to_owned());
    }
    let url = url.trim_end_matches('/');
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b".-:/_[]".contains(&b);
    // Only in small letters: whether a proxy may be used goes by how it starts.
    let parsed = url.parse::<Uri>().ok().filter(|_| url.starts_with("http") && url.bytes().all(is_plain));
    let fits = parsed.is_some_and(|parsed| {
        let host = parsed.host().unwrap_or_default();
        // A port that is none is only missing in `port_u16`.
        let has_port = parsed.authority().is_some_and(|all| all.as_str() != host);
        !host.is_empty()
            && has_port == parsed.port_u16().is_some()
            && match parsed.scheme_str() {
                Some("https") => true,
                Some("http") => matches!(host, "127.0.0.1" | "localhost" | "[::1]"),
                _ => false,
            }
    });
    if fits { Ok(url) } else { Err("MUZTAZH_URL isn't an address like https://muztazh.example.com".to_owned()) }
}

/// A token as a client can send it. The clients read it from the same place, so nothing is cut off here.
pub(crate) fn token(token: &str) -> Result<&str, String> {
    if token.bytes().all(|b| b.is_ascii_graphic()) {
        Ok(token)
    } else {
        Err("the token in MUZTAZH_TOKEN has a space, a line end or another character that no token has".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_one_that_a_token_can_be_sent_to() {
        for good in ["https://a.example.com", "https://a.example.com/b/", "http://127.0.0.1:8787", "http://localhost", "http://[::1]:80/"] {
            assert_eq!(address(good), Ok(good.trim_end_matches('/')));
        }
        for bad in [
            "",
            "a.example.com",
            "https://",
            "http://a.example.com",
            "http://localhost.example.com",
            "http://localhost@example.com",
            "ftp://localhost",
            "https://a\"b",
            "https:///x",
            "HTTP://127.0.0.1",
            "https://a:b:c",
            "https://a:99999",
            "https://a:",
            "https://user:mzt_x@a.example.com",
            "mzt_x",
            "https://a\nb",
        ] {
            let why = address(bad).unwrap_err();
            assert!(why.contains("MUZTAZH_URL") && !why.contains("mzt_x"), "{bad}: {why}");
        }
    }

    #[test]
    fn a_token_is_one_that_can_be_sent() {
        assert_eq!(token("mzt_0a"), Ok("mzt_0a"));
        for bad in ["mzt_x\n", " mzt_x", "mzt_é", "a b"] {
            assert!(!token(bad).unwrap_err().contains("mzt_x"));
        }
    }

    #[test]
    fn what_is_put_into_a_configuration_can_be_taken_out() {
        let url = "https://a.example.com";
        for own in ["", "[build]\njobs = 2\n", "\u{feff}[build]\r\njobs = 2\r\n", "[registries.muztazh-old]\nindex = 'x'\n"] {
            let both = with(own, url).unwrap();
            assert_eq!(without(&both).unwrap(), own);
            assert_eq!(without(&format!("{both}[net]\n")).unwrap(), format!("{own}[net]\n"));
            // What an editor may do to it.
            assert_eq!(without(&both.replace('\n', "\r\n")).unwrap(), own.replace('\n', "\r\n"));
            assert_eq!(without(both.trim_end()).unwrap(), own);
        }
        assert!(without(&format!("{BEGIN}\n[net]\n")).is_err());
    }

    /// cargo couldn't read its configuration any more, and nothing would work.
    #[test]
    fn a_configuration_is_never_broken() {
        for taken in [
            "[source.crates-io]\nreplace-with = 'x'",
            " [ source.\"crates-io\" ] # x",
            "source.crates-io.replace-with = 'x'",
            "[source]\ncrates-io = { replace-with = 'x' }",
            "[source]\ncrates-io.replace-with = 'x'",
            "[source.muztazh]",
            "[registries.muztazh]",
            "[registries]\nmuztazh = { index = 'x' }",
            "[registries]\nmuztazh.index = 'x'",
        ] {
            assert!(with(taken, "https://a").unwrap_err().contains("already"), "{taken}");
        }
        for closed in ["source = { mine = { directory = '/x' } }", "registries = { corp = { index = 'x' } }"] {
            assert!(with(closed, "https://a").unwrap_err().contains("write them as"), "{closed}");
        }
        assert_eq!(with("[a]\ntoken = 'mzt_x' 'y'\n", "https://a").unwrap_err(), "line 2 isn't valid TOML");
        for fine in
            ["# [source.crates-io]", "[source.mine]\ndirectory = '/x'", "[registries.mine]", "[source]", "source.mine.directory = 'x'"]
        {
            assert!(with(fine, "https://a").is_ok(), "{fine}");
        }
    }
}
