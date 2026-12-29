//! Making a client use muztazh.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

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

const BEGIN: &str = "# muztazh begin: written by `muztazh setup cargo`, which also takes it out";
const END: &str = "# muztazh end";

/// A client that can be set up. Each is left on the public registries, or put back on them, while muztazh is down.
#[derive(Clone, Copy)]
pub(crate) enum Client {
    Cargo,
    Gradle,
}

impl Client {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Client::Cargo => "cargo",
            Client::Gradle => "Gradle",
        }
    }

    /// Where it keeps what is one user's.
    pub(crate) fn home(self) -> Option<PathBuf> {
        let (own, dir) = match self {
            Client::Cargo => ("CARGO_HOME", ".cargo"),
            Client::Gradle => ("GRADLE_USER_HOME", ".gradle"),
        };
        let set = |name| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        set(own).or_else(|| Some(set("HOME")?.join(dir)))
    }

    /// Makes it use the muztazh at `url`. Returns the file that does it.
    pub(crate) fn turn_on(self, home: &Path, url: &str) -> Result<PathBuf, String> {
        match self {
            Client::Cargo => {
                let path = home.join("config.toml");
                let rest = without(&read(&path)?, &path)?;
                if let Some(at) = rest.lines().position(is_in_the_way) {
                    return Err(format!("{}:{}: this replaces crates.io already: take it out first", path.display(), at + 1));
                }
                let gap = if rest.is_empty() || rest.ends_with('\n') { "" } else { "\n" };
                write(&path, &format!("{rest}{gap}{}", cargo(url)))?;
                Ok(path)
            }
            Client::Gradle => {
                let path = script(home);
                write(&path, GRADLE)?;
                Ok(path)
            }
        }
    }

    /// Makes it use the public registries, if it was set up here before. Returns the file that was changed.
    pub(crate) fn turn_off(self, home: &Path) -> Result<Option<PathBuf>, String> {
        match self {
            Client::Cargo => {
                let path = home.join("config.toml");
                let text = read(&path)?;
                let rest = without(&text, &path)?;
                if rest == text {
                    return Ok(None);
                }
                write(&path, &rest)?;
                Ok(Some(path))
            }
            Client::Gradle => {
                let path = script(home);
                match std::fs::remove_file(&path) {
                    Ok(()) => Ok(Some(path)),
                    Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(format!("{}: {error}", path.display())),
                }
            }
        }
    }
}

fn script(home: &Path) -> PathBuf {
    home.join("init.d/muztazh.init.gradle")
}

/// What sends cargo to muztazh. The token isn't in it: cargo asks for it each time, from the environment.
fn cargo(url: &str) -> String {
    format!(
        "{BEGIN}\n\
         [source.crates-io]\n\
         replace-with = \"muztazh\"\n\
         [registries.muztazh]\n\
         index = \"sparse+{url}/cargo/index/\"\n\
         credential-provider = [\"cargo:token-from-stdout\", \"printenv\", \"MUZTAZH_TOKEN\"]\n\
         {END}\n"
    )
}

/// Whether a line of cargo's configuration already says where crates.io's crates come from, or what muztazh is.
fn is_in_the_way(line: &str) -> bool {
    let line: String = line.chars().filter(|c| !c.is_whitespace() && !matches!(c, '"' | '\'')).collect();
    ["[source.crates-io", "source.crates-io.", "[registries.muztazh", "registries.muztazh.", "[source.muztazh"]
        .iter()
        .any(|start| line.starts_with(start))
}

/// A configuration without what was put there from here.
fn without(text: &str, path: &Path) -> Result<String, String> {
    let Some((before, rest)) = text.split_once(BEGIN) else { return Ok(text.to_owned()) };
    let Some((_, after)) = rest.split_once(&format!("{END}\n")) else {
        return Err(format!("{}: `{BEGIN}` has no `{END}` after it", path.display()));
    };
    Ok(format!("{before}{after}"))
}

fn read(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        read => read.map_err(|error| format!("{}: {error}", path.display())),
    }
}

/// Whole or not at all: a client may read the file now. A link stays one.
fn write(path: &Path, text: &str) -> Result<(), String> {
    let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    let new = path.with_added_extension(format!("muztazh-{}", std::process::id()));
    let done = (|| {
        std::fs::create_dir_all(path.parent().unwrap_or(path))?;
        std::fs::write(&new, text)?;
        if let Ok(old) = std::fs::metadata(path) {
            std::fs::set_permissions(&new, old.permissions())?;
        }
        std::fs::rename(&new, path)
    })();
    done.map_err(|error: std::io::Error| {
        // It may not be there.
        let _ = std::fs::remove_file(&new);
        format!("{}: {error}", path.display())
    })
}

/// An address that can stand in a configuration, without a slash at its end. Tokens go there, so only this machine may be
/// asked in the clear.
pub(crate) fn address(url: &str) -> Result<&str, String> {
    let url = url.trim_end_matches('/');
    let is_good = |rest: &str| {
        !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'/' | b'_' | b'[' | b']'))
    };
    let is_here = |rest: &str| {
        let host = rest.split('/').next().unwrap_or_default();
        let host = host.rsplit_once(':').filter(|(_, port)| !port.contains(']')).map_or(host, |(host, _)| host);
        matches!(host, "127.0.0.1" | "localhost" | "[::1]")
    };
    let fits = match url.split_once("://") {
        Some(("https", rest)) => is_good(rest),
        Some(("http", rest)) => is_good(rest) && is_here(rest),
        _ => false,
    };
    if fits { Ok(url) } else { Err(format!("MUZTAZH_URL is {url:?}, and has to be as https://muztazh.example.com")) }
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
            "https://a\nb",
        ] {
            assert!(address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn what_is_put_into_a_configuration_can_be_taken_out() {
        let path = Path::new("config.toml");
        for own in ["", "[build]\njobs = 2\n"] {
            let both = format!("{own}{}", cargo("https://a.example.com"));
            assert_eq!(without(&both, path).unwrap(), own);
            assert_eq!(without(&format!("{both}[net]\n"), path).unwrap(), format!("{own}[net]\n"));
        }
        assert!(without(&format!("{BEGIN}\n[net]\n"), path).is_err());
    }

    #[test]
    fn another_source_of_crates_is_in_the_way() {
        for line in ["[source.crates-io]", " [ source.\"crates-io\" ] # x", "source.crates-io.replace-with = 'x'", "[registries.muztazh]"] {
            assert!(is_in_the_way(line), "{line}");
        }
        for line in ["", "# [source.crates-io]", "[source.mine]", "[registries.mine]", "[source.crates]"] {
            assert!(!is_in_the_way(line), "{line}");
        }
    }
}
