//! A registry of crates with one crate in it, muztazh as a Worker in front of it, cargo as its client, and tokens.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest as _, Sha256};

use crate::support::r2::R2;
use crate::support::{Answer, Begun, Muztazh, Registry, scratch, worker};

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

pub(crate) fn index(versions: &[(&str, &[u8])]) -> String {
    let line = |(version, file): &(&str, &[u8])| {
        format!(
            "{{\"name\":\"tiny-crate\",\"vers\":\"{version}\",\"deps\":[],\"cksum\":\"{}\",\"features\":{{}},\"yanked\":false}}\n",
            sha256(file)
        )
    };
    versions.iter().map(line).collect()
}

/// A running Worker, with an R2 of its own and one client.
pub(crate) struct Worker {
    pub(crate) muztazh: Muztazh,
    pub(crate) r2: R2,
    /// The client's token.
    pub(crate) token: String,
}

impl Worker {
    /// Asks with the client's token.
    pub(crate) fn begin(&self, method: &str, path: &str, headers: &[(&str, &str)]) -> Begun {
        self.muztazh.begin(method, path, &[&[("authorization", self.token.as_str())], headers].concat())
    }

    pub(crate) fn ask(&self, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
        self.begin(method, path, headers).end()
    }

    pub(crate) fn get(&self, path: &str) -> Answer {
        self.ask("GET", path, &[])
    }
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
        let mut all = vec![("CARGO_INDEX", index.as_str()), ("CARGO_FILES", files.as_str())];
        all.extend(settings);
        std::fs::create_dir_all(&self.dir).unwrap();
        let (r2, tokens) = (R2::start(), self.dir.join("tokens"));
        let token = add(&tokens, "ci");
        r2.put("tokens", std::fs::read(tokens).unwrap());
        Worker { muztazh: worker::start(&self.dir.join("worker"), &r2, &all), r2, token }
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

pub(crate) fn token(file: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_muztazh")).arg("token").args(args).arg("--tokens").arg(file).output().expect("run muztazh")
}

/// Makes a token that has to work.
pub(crate) fn add(file: &Path, name: &str) -> String {
    let out = token(file, &["add", name]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("text").trim().to_owned()
}
