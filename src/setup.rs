//! Making a client use muztazh.

use std::io;
use std::path::{Path, PathBuf};

/// Gradle takes the addresses of its repositories from nothing but a script of its own, so this is one.
const GRADLE: &str = r#"// Sends Gradle's requests for Maven Central, Google's repository and the plugin portal through muztazh.
//
// Written by `muztazh setup gradle`. It reads MUZTAZH_URL, and MUZTAZH_TOKEN if the server asks for a token. Without
// MUZTAZH_URL it does nothing. Builds, their lock files and their verification metadata don't change.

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

/// Writes the script into a Gradle home, where every build on this machine runs it. Returns where it is.
pub(crate) fn gradle(home: &Path) -> io::Result<PathBuf> {
    let dir = home.join("init.d");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("muztazh.init.gradle");
    std::fs::write(&path, GRADLE)?;
    Ok(path)
}

/// Where Gradle keeps what is one user's.
pub(crate) fn gradle_home() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    set("GRADLE_USER_HOME").or_else(|| Some(set("HOME")?.join(".gradle")))
}
