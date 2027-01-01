//! Tokens, and the Worker in Cloudflare's own runtime, `workerd`, with an R2 on this machine. Only Cloudflare's cache is missing
//! here.

use std::fs::File;
use std::io::{BufRead as _, BufReader};
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::LazyLock;
use std::time::SystemTime;

use super::r2::R2;
use super::{Answer, Begun, Muztazh};

/// Around the Worker, to see what the cache between its two entry points would: which address `packages` was asked for,
/// with which headers, and for how long the answer may be kept.
const SEEN: &str = r#"
import main, { One, Packages as real } from "./worker.js";
export { One };
export const Packages = { async fetch(request, env, context) {
  const got = await real.fetch(request, env, context);
  const headers = new Headers(got.headers);
  headers.set("x-asked", [request.url, ...[...request.headers.keys()].sort()].join(" "));
  headers.set("x-keep", `${got.status} ${got.headers.get("cache-control")}`);
  return new Response(got.body, { status: got.status, headers });
} };
// The metrics, which workerd has no place for, in a header.
export default { async fetch(request, env, context) {
  if (!env.SHOW_METRICS) return main.fetch(request, env, context);
  const points = [];
  const METRICS = { writeDataPoint(point) {
    if (env.SHOW_METRICS === "broken") throw new Error("no metrics today");
    points.push(point);
  } };
  const got = await main.fetch(request, { ...env, METRICS }, context);
  const headers = new Headers(got.headers);
  headers.set("x-metrics", JSON.stringify(points));
  return new Response(got.body, { status: got.status, headers });
} };
"#;

/// `$WORKERD`, or the one on the `PATH`.
fn workerd() -> Command {
    Command::new(std::env::var_os("WORKERD").unwrap_or_else(|| "workerd".into()))
}

/// Puts the Worker into `dir`. It is packed once for all tests of a run, each of which is a process: cargo and wasm-bindgen
/// take most of a second even if nothing has changed.
fn built_into(dir: &Path) {
    /// Of nextest's run, or else of this process, whose number alone comes again.
    static RUN: LazyLock<String> = LazyLock::new(|| {
        let started = || format!("{} {:?}", std::process::id(), SystemTime::now());
        std::env::var("NEXTEST_RUN_ID").unwrap_or_else(|_| started())
    });
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let packed = tmp.join("worker-packed");
    std::fs::create_dir_all(&packed).unwrap();
    let lock = File::create(tmp.join("worker-packed.lock")).unwrap();
    lock.lock().unwrap();
    let of = packed.join("run");
    if std::fs::read_to_string(&of).unwrap_or_default() != *RUN {
        // First, as a build may fail halfway.
        std::fs::write(&of, "").unwrap();
        muztazh_worker_build::build(&tmp.join("worker-target"), &packed).expect("the Worker");
        // At the end, so that what is there is all of it.
        std::fs::write(&of, &*RUN).unwrap();
    }
    std::fs::create_dir_all(dir).unwrap();
    for file in muztazh_worker_build::FILES {
        std::fs::copy(packed.join(file), dir.join(file)).unwrap();
    }
    // Another run may pack its own now.
    drop(lock);
}

/// Starts the Worker, with its files in `dir` and these settings.
fn start(dir: &Path, r2: &R2, settings: &[(&str, &str)]) -> Muztazh {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = listener.local_addr().expect("its address");
    built_into(dir);
    let modules = muztazh_worker_build::FILES.map(|file| {
        let kind = if file.rsplit('.').next() == Some("wasm") { "wasm" } else { "esModule" };
        format!("(name = \"{file}\", {kind} = embed \"{file}\")")
    });
    let settings: Vec<_> = settings.iter().map(|(name, value)| format!("(name = \"{name}\", text = \"{value}\")")).collect();
    // On disk, as Cloudflare has them: a Durable Object that nobody asks for 10 seconds is gone from memory. New for each
    // Worker.
    let notes = dir.join(format!("notes-{}", address.port()));
    std::fs::create_dir_all(&notes).unwrap();
    let config = format!(
        "using Workerd = import \"/workerd/workerd.capnp\";\n\
         const config :Workerd.Config = (\n\
         services = [(name = \"muztazh\", worker = (modules = [(name = \"seen.js\", esModule = embed \"seen.js\"), {}], compatibilityDate = \"2026-12-01\",\n\
         bindings = [(name = \"FILES\", r2Bucket = \"r2\"), (name = \"ONE\", durableObjectNamespace = \"One\"), {}],\n\
         durableObjectNamespaces = [(className = \"One\", uniqueKey = \"one\", enableSql = true)],\n\
         durableObjectStorage = (localDisk = \"notes\"), globalOutbound = \"registries\")),\n\
         (name = \"r2\", external = (address = \"{}\", http = ())),\n\
         (name = \"notes\", disk = (path = \"{}\", writable = true)),\n\
         (name = \"registries\", network = (allow = [\"private\"]))],\n\
         sockets = [(name = \"http\", http = (), service = \"muztazh\")]);\n",
        modules.join(", "),
        settings.join(", "),
        r2.address,
        notes.display()
    );
    std::fs::write(dir.join("seen.js"), SEEN).unwrap();
    let path = dir.join("config.capnp");
    std::fs::write(&path, config).unwrap();
    // It gets the open port as its standard input, so that nobody else can take the port first.
    let mut child = workerd()
        .args(["serve", "--socket-fd=http=0", "--control-fd=1"])
        .arg(&path)
        .stdin(Stdio::from(OwnedFd::from(listener)))
        .stdout(Stdio::piped())
        .spawn()
        .expect("workerd on the PATH, or its path in $WORKERD");
    let mut line = String::new();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    out.read_line(&mut line).unwrap();
    assert!(line.contains("listen"), "{line}");
    // Read on, or its log fills the pipe and it stands still.
    std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
    Muztazh { child, address }
}

/// A running Worker, with an R2 of its own and one client.
pub(crate) struct Worker {
    pub(crate) muztazh: Muztazh,
    pub(crate) r2: R2,
    /// The client's token.
    pub(crate) token: String,
}

impl Worker {
    pub(crate) fn start(dir: &Path, settings: &[(&str, &str)]) -> Worker {
        std::fs::create_dir_all(dir).unwrap();
        let (r2, tokens) = (R2::start(), dir.join("tokens"));
        // Of a Worker that this test had before.
        let _ = std::fs::remove_file(&tokens);
        let token = add(&tokens, "ci");
        r2.put("tokens", std::fs::read(tokens).unwrap());
        Worker { muztazh: start(&dir.join("worker"), &r2, settings), r2, token }
    }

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

pub(crate) fn token(file: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_muztazh")).arg("token").args(args).arg("--tokens").arg(file).output().expect("run muztazh")
}

/// Makes a token that has to work.
pub(crate) fn add(file: &Path, name: &str) -> String {
    let out = token(file, &["add", name]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("text").trim().to_owned()
}

/// Sets a client up, as a user does.
pub(crate) fn setup(client: &str, home: &Path, url: &str, token: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_muztazh"));
    command.args(["setup", client, "--home"]).arg(home).env("MUZTAZH_URL", url).env("MUZTAZH_TOKEN", token);
    // Of the run that this test is in.
    command.env_remove("ACTIONS_ID_TOKEN_REQUEST_URL").env_remove("GITHUB_ACTIONS").output().expect("run muztazh")
}
