//! The Worker in Cloudflare's own runtime, `workerd`, with an R2 on this machine. Only Cloudflare's cache is missing
//! here.

use std::io::{BufRead as _, BufReader};
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Command, Stdio};

use super::Muztazh;
use super::r2::R2;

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
export default main;
"#;

/// `$WORKERD`, or the one on the `PATH`.
fn workerd() -> Command {
    Command::new(std::env::var_os("WORKERD").unwrap_or_else(|| "workerd".into()))
}

/// Starts the Worker, with its files in `dir` and these settings.
pub(crate) fn start(dir: &Path, r2: &R2, settings: &[(&str, &str)]) -> Muztazh {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = listener.local_addr().expect("its address");
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("worker-target");
    muztazh_worker_build::build(&target, dir).expect("the Worker");
    let modules = muztazh_worker_build::FILES.map(|file| {
        let kind = if file.rsplit('.').next() == Some("wasm") { "wasm" } else { "esModule" };
        format!("(name = \"{file}\", {kind} = embed \"{file}\")")
    });
    let settings: Vec<_> = settings.iter().map(|(name, value)| format!("(name = \"{name}\", text = \"{value}\")")).collect();
    let config = format!(
        "using Workerd = import \"/workerd/workerd.capnp\";\n\
         const config :Workerd.Config = (\n\
         services = [(name = \"muztazh\", worker = (modules = [(name = \"seen.js\", esModule = embed \"seen.js\"), {}], compatibilityDate = \"2026-12-01\",\n\
         bindings = [(name = \"FILES\", r2Bucket = \"r2\"), (name = \"ONE\", durableObjectNamespace = \"One\"), {}],\n\
         durableObjectNamespaces = [(className = \"One\", uniqueKey = \"one\", enableSql = true)],\n\
         durableObjectStorage = (inMemory = void), globalOutbound = \"registries\")),\n\
         (name = \"r2\", external = (address = \"{}\", http = ())),\n\
         (name = \"registries\", network = (allow = [\"private\"]))],\n\
         sockets = [(name = \"http\", http = (), service = \"muztazh\")]);\n",
        modules.join(", "),
        settings.join(", "),
        r2.address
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
