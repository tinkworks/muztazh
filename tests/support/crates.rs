//! A registry of crates with one crate in it, muztazh in front of it, and cargo as its client.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use muztazh_tokens::date;
use sha2::{Digest as _, Sha256};

use crate::support::worker::Worker;
use crate::support::{Muztazh, Registry, scratch};

pub(crate) const INDEX: &str = "/index/ti/ny/tiny-crate";
pub(crate) const FILE: &str = "/files/tiny-crate/tiny-crate-1.0.0.crate";
pub(crate) const ASK_INDEX: &str = "/cargo/index/ti/ny/tiny-crate";
/// As Bazel asks. cargo names the hash too: `World::ask_file`.
pub(crate) const ASK_VERSION: &str = "/cargo/crates/tiny-crate/tiny-crate-1.0.0.crate";
/// Where R2 has the index file.
pub(crate) const KEPT_INDEX: &str = "cargo/index/ti/ny/tiny-crate";

pub(crate) fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// `cargo` as a user has it, but for a home of its own: nothing it fetched before, and none of the test run's settings.
pub(crate) fn cargo(home: &Path, dir: &Path) -> Command {
    let mut command = Command::new("cargo");
    for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("CARGO")) {
        command.env_remove(name);
    }
    command.env("CARGO_HOME", home).env("CARGO_NET_RETRY", "0").current_dir(dir);
    command
}

pub(crate) fn passed(out: &Output) {
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

pub(crate) struct World {
    pub(crate) dir: PathBuf,
    pub(crate) registry: Registry,
    pub(crate) file: Vec<u8>,
}

/// A registry with one crate, packed by cargo itself.
pub(crate) fn world(name: &str) -> World {
    let dir = scratch(name);
    let source = dir.join("tiny-crate");
    std::fs::create_dir_all(source.join("src")).unwrap();
    std::fs::write(
        source.join("Cargo.toml"),
        "[package]\nname = \"tiny-crate\"\nversion = \"1.0.0\"\nedition = \"2021\"\ndescription = \"x\"\nlicense = \"MIT\"\n[workspace]\n",
    )
    .unwrap();
    std::fs::write(source.join("src/lib.rs"), "pub const ANSWER: u32 = 42;\n").unwrap();
    let args = ["package", "--offline", "--no-verify", "--allow-dirty", "--target-dir", "target"];
    passed(&cargo(&dir.join("packer"), &source).args(args).output().expect("run cargo"));
    let file = std::fs::read(source.join("target/package/tiny-crate-1.0.0.crate")).unwrap();
    let registry = Registry::start();
    registry.put(INDEX, index(&[("1.0.0", &file)]));
    registry.put(FILE, file.clone());
    World { dir, registry, file }
}

/// A day counted from today, as `2026-12-29`.
pub(crate) fn day_of(day: i64) -> String {
    let today = date::of(std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs());
    date::write(today.checked_add_signed(day).unwrap())
}

/// As `index`, with the day on which each version was published, counted from today.
pub(crate) fn index_of(versions: &[(&str, &[u8], i64)]) -> String {
    let line = |(version, file, day): &(&str, &[u8], i64)| {
        let day = day_of(*day);
        index(&[(version, file)]).replace("}\n", &format!(",\"pubtime\":\"{day}T00:00:00Z\"}}\n"))
    };
    versions.iter().map(line).collect()
}

pub(crate) fn index(versions: &[(&str, &[u8])]) -> String {
    let line = |(version, file): &(&str, &[u8])| {
        format!(
            "{{\"name\":\"tiny-crate\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\"yanked\":false}}\n",
            sha256(file)
        )
    };
    versions.iter().map(line).collect()
}

/// Where crates.io's API has these versions of a crate.
pub(crate) fn ask_who(name: &str, versions: &[&str]) -> String {
    let versions: Vec<_> = versions.iter().map(|version| format!("nums%5B%5D={version}")).collect();
    format!("/api/crates/{name}/versions?{}", versions.join("&"))
}

/// What it says of them: each file, and the repository it was published from, or the number of a user.
pub(crate) fn published_by(versions: &[(&[u8], &str)]) -> String {
    let version = |(file, by): &(&[u8], &str)| {
        let by = match by.parse::<u64>() {
            Ok(id) => format!("\"published_by\":{{\"id\":{id}}},\"trustpub_data\":null"),
            Err(_) => format!("\"published_by\":null,\"trustpub_data\":{{\"provider\":\"github\",\"repository\":\"{by}\"}}"),
        };
        format!("{{\"checksum\":\"{}\",{by}}}", sha256(file))
    };
    format!("{{\"versions\":[{}]}}", versions.iter().map(version).collect::<Vec<_>>().join(","))
}

/// Where a file of that crate is, for who has its hash from the index.
pub(crate) fn ask_file(version: &str, file: &[u8]) -> String {
    format!("/cargo/files/tiny-crate/{version}/{}", sha256(file))
}

impl World {
    pub(crate) fn ask_file(&self) -> String {
        ask_file("1.0.0", &self.file)
    }

    pub(crate) fn worker(&self, settings: &[(&str, &str)]) -> Worker {
        let (index, files) = (format!("{}/index", self.registry.url), format!("{}/files", self.registry.url));
        let api = format!("{}/api", self.registry.url);
        let mut all = vec![("CARGO_INDEX", index.as_str()), ("CARGO_FILES", files.as_str()), ("CARGO_API", api.as_str())];
        all.retain(|(name, _)| settings.iter().all(|(set, _)| set != name));
        all.extend(settings);
        Worker::start(&self.dir, &all)
    }

    /// A project that uses the crate, and a cargo home that knows only muztazh's address.
    pub(crate) fn project(&self, name: &str, muztazh: &Muztazh) -> (PathBuf, PathBuf) {
        let (home, app) = (self.dir.join(name).join("home"), self.dir.join(name).join("app"));
        std::fs::create_dir_all(app.join("src")).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let config = format!(
            "[source.crates-io]\nreplace-with = \"muztazh\"\n\
             [registries.muztazh]\nindex = \"sparse+http://{}/cargo/index/\"\ncredential-provider = \"cargo:token\"\n",
            muztazh.address
        );
        std::fs::write(home.join("config.toml"), config).unwrap();
        std::fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2021\"\n[dependencies]\ntiny-crate = \"1\"\n[workspace]\n",
        )
        .unwrap();
        std::fs::write(app.join("src/main.rs"), "fn main() { assert_eq!(tiny_crate::ANSWER, 42); }\n").unwrap();
        (home, app)
    }
}
